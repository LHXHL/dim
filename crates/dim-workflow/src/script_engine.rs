//! The in-process rquickjs script runtime and the run engine built on
//! [`crate::run_archive`].
//!
//! One run executes one immutable `script.js` snapshot with `args` and the
//! `workflow.stage`, `workflow.log` and `workflow.phase` entries only. The
//! engine owns `call_index` allocation, activity records, replay and control;
//! a [`StageRunner`] turns one stage request into one stage outcome, so the
//! real non-interactive Session launcher is plugged in without touching this
//! module.
//!
//! Pause terminates the script runtime and lets in-flight stages settle. Resume
//! starts a new runtime and replays from the snapshot: a completed activity
//! with the same [`stage_input_hash`] returns its recorded output, a different
//! hash re-runs that call and its suffix, and a non-terminal activity is
//! reconciled through the runner instead of creating a second Session. Stop
//! cancels in-flight stages and settles the run as `stopped`.
//!
//! rquickjs is not a security boundary. The runtime removes the clock, random,
//! timer, network and process entries from the script global object; the script
//! boundary is the absent host capability, not the removed names.
//!
//! Run state lives only in the run archive: this module keeps an in-memory
//! replay index of the records it read and writes every state change back
//! before it reports the outcome.

use crate::run_archive::{
    ACTIVITY_FORMAT, ActivityKind, ActivityRecord, ActivityState, ArchiveError, Failure,
    MAX_CONCURRENT_STAGES, MAX_FAILURE_MESSAGE_BYTES, RESULT_FILE, ResultRecord, RunArchive,
    RunLimits, RunRecord, RunState, StartedBy, now,
};
use crate::script_definition::ScriptDefinition;
use crate::script_definition::{MAX_PROMPT_BYTES, json_depth_within};
use dim_agent_types::{ModelId, PermissionPolicy};
use dim_app_server::SessionRef;
use rquickjs::{AsyncContext, AsyncRuntime, Ctx, Function, Object, Promise, prelude::*};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{Semaphore, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// The label bound of one stage call.
pub const MAX_STAGE_LABEL_CHARS: usize = 128;
/// The phase title bound of one stage call.
pub const MAX_STAGE_PHASE_CHARS: usize = 64;
/// The bound of one `tools` or `skills` name.
pub const MAX_STAGE_OPTION_CHARS: usize = 128;
/// How many `tools` or `skills` names one stage may list.
pub const MAX_STAGE_OPTIONS: usize = 256;
/// How many progress log entries one run may write.
pub const MAX_LOG_ENTRIES: usize = 1000;
/// The bound of one progress log entry.
pub const MAX_LOG_ENTRY_BYTES: usize = 512;
/// The byte bound of all progress log entries of one run.
pub const MAX_LOG_BYTES: usize = 256 * 1024;
/// The nesting bound of the final script result.
pub const MAX_RESULT_DEPTH: usize = 32;

const ATTEMPT: u32 = 0;
const MAX_MEMORY_BYTES: usize = 128 * 1024 * 1024;
const MAX_STACK_BYTES: usize = 1024 * 1024;
const MAX_ENVELOPE_BYTES: usize = 128 * 1024;

/// A failure that prevented a run from executing at all.
///
/// A run that starts always settles into a [`RunOutcome`]; this error only
/// reports a run that could not be read or that is already terminal.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("run {0} was not found")]
    RunNotFound(String),
    #[error("the run is {state:?} and cannot execute")]
    RunNotActive { state: RunState },
    #[error(transparent)]
    Archive(#[from] ArchiveError),
}

impl EngineError {
    /// The stable error code of the contract's error table.
    pub fn code(&self) -> &'static str {
        match self {
            Self::RunNotFound(_) => "run_not_found",
            Self::RunNotActive { .. } => "run_not_active",
            Self::Archive(_) => "storage_error",
        }
    }
}

/// How one execution attempt of a run ended.
///
/// The run record already carries the same state when this value is returned;
/// `Paused` is the only outcome that leaves the run resumable.
#[derive(Debug, Clone, PartialEq)]
pub enum RunOutcome {
    Completed { result: Value },
    Paused,
    Stopped,
    Failed { code: String, message: String },
}

/// The pause and stop signals of one run.
///
/// `pause` interrupts the current attempt; [`RunControl::resume`] installs a
/// fresh pause signal before the next attempt. `stop` is permanent.
#[derive(Debug, Clone, Default)]
pub struct RunControl {
    state: Arc<ControlState>,
}

#[derive(Debug, Default)]
struct ControlState {
    pause: Mutex<CancellationToken>,
    stop: CancellationToken,
}

impl RunControl {
    pub fn new() -> Self {
        Self::default()
    }

    /// Terminates the current script runtime; in-flight stages settle.
    pub fn pause(&self) {
        self.state.pause.lock().expect("run control").cancel();
    }

    /// Replaces the pause signal so the next attempt can run.
    pub fn resume(&self) {
        *self.state.pause.lock().expect("run control") = CancellationToken::new();
    }

    /// Cancels in-flight stages and settles the run as `stopped`.
    pub fn stop(&self) {
        self.state.stop.cancel();
    }

    pub fn is_pause_requested(&self) -> bool {
        self.state.pause.lock().expect("run control").is_cancelled()
    }

    pub fn is_stop_requested(&self) -> bool {
        self.state.stop.is_cancelled()
    }

    pub(crate) fn pause_token(&self) -> CancellationToken {
        self.state.pause.lock().expect("run control").clone()
    }

    pub(crate) fn stage_cancel(&self) -> CancellationToken {
        self.state.stop.child_token()
    }
}

/// One stage's prompt and options: the part of a request the input hash covers.
///
/// `label` and `phase` are display only and never invalidate a recorded stage.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StageInput {
    pub prompt: String,
    pub agent: Option<String>,
    pub model: Option<ModelId>,
    pub tools: Option<Vec<String>>,
    pub skills: Option<Vec<String>>,
}

/// The digest recorded on an activity and compared on replay.
///
/// It covers the prompt and the stage options; `tools` and `skills` are
/// sorted first so their declared order does not change the digest.
pub fn stage_input_hash(input: &StageInput) -> String {
    fn sorted(names: &Option<Vec<String>>) -> Option<Vec<&str>> {
        names.as_ref().map(|names| {
            let mut names: Vec<&str> = names.iter().map(String::as_str).collect();
            names.sort_unstable();
            names
        })
    }

    let digest = InputDigest {
        prompt: &input.prompt,
        agent: input.agent.as_deref(),
        model: input.model.as_ref(),
        tools: sorted(&input.tools),
        skills: sorted(&input.skills),
    };
    let bytes = serde_json::to_vec(&digest).expect("the stage input digest serializes");
    format!("{:x}", Sha256::digest(&bytes))
}

#[derive(Serialize)]
struct InputDigest<'a> {
    prompt: &'a str,
    agent: Option<&'a str>,
    model: Option<&'a ModelId>,
    tools: Option<Vec<&'a str>>,
    skills: Option<Vec<&'a str>>,
}

/// One stage the engine asks a [`StageRunner`] to execute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageRequest {
    pub run_id: String,
    pub call_index: u32,
    pub attempt: u32,
    pub submission_id: String,
    /// Display only; not part of [`stage_input_hash`].
    pub label: Option<String>,
    /// The resolved phase: the requested one or the current phase title.
    pub phase: Option<String>,
    pub input: StageInput,
}

/// The identity of one created stage Session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageSession {
    pub submission_id: String,
    pub session_id: String,
}

/// An earlier dispatch that a resumed call must reconcile instead of repeat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageReference {
    pub submission_id: String,
    pub session_id: Option<String>,
    /// The earlier launch created its child without a policy, before the run
    /// recorded one: a relaunch repeats that request shape so the Sessions
    /// face answers the child it already created under this submission id.
    pub reserved: bool,
}

/// What a [`StageRunner`] answers when one stage is launched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageLaunch {
    /// The stage Session exists, either created now or attached to, and its
    /// input has not been delivered. `policy` is the effective policy of a
    /// Session this call created.
    Session {
        session: StageSession,
        policy: Option<PermissionPolicy>,
    },
    /// The recorded Session of the reference no longer exists; no second
    /// Session may be created for it.
    Absent,
    /// The stage settled without a usable Session. `session` is the child
    /// this launch created or attached to, when one exists.
    Failed {
        error: StageError,
        /// The child this launch created or attached to, when one exists, so
        /// the engine keeps its identity through an interrupted handoff.
        session: Option<StageSession>,
    },
}

/// Why one stage did not return a result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageError {
    Failed {
        message: String,
    },
    Cancelled,
    Lost,
    /// The tool-started run's starting branch is gone, so its stage was not
    /// admitted and the run stops.
    StarterClosed,
    LimitExceeded {
        message: String,
    },
}

impl StageError {
    pub fn failed(message: impl Into<String>) -> Self {
        Self::Failed {
            message: message.into(),
        }
    }

    pub fn limit_exceeded(message: impl Into<String>) -> Self {
        Self::LimitExceeded {
            message: message.into(),
        }
    }

    /// The stable error code the script sees.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Failed { .. } => "stage_failed",
            Self::Cancelled => "stage_cancelled",
            Self::Lost => "stage_lost",
            Self::StarterClosed => "starter_closed",
            Self::LimitExceeded { .. } => "limit_exceeded",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Failed { message } | Self::LimitExceeded { message } => message,
            Self::Cancelled => "the stage was cancelled",
            Self::Lost => "the stage result is unknown",
            Self::StarterClosed => "the run's starting branch is closed",
        }
    }

    fn state(&self) -> ActivityState {
        match self {
            Self::Failed { .. } | Self::LimitExceeded { .. } => ActivityState::Failed,
            Self::Cancelled | Self::StarterClosed => ActivityState::Cancelled,
            Self::Lost => ActivityState::Lost,
        }
    }
}

/// The future a [`StageRunner`] returns.
pub type StageFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What a [`StageRunner`] can say about a tool-started run's starting branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StarterStatus {
    /// The branch is present and its Permission is readable.
    Present,
    /// The Session or branch is gone.
    Gone,
    /// The Session service could not be read; the next check tries again.
    Unknown,
}

/// Executes one stage of a run.
///
/// The engine owns dispatch, records, replay and cancellation. A runner creates
/// or attaches to one stage Session, delivers its input, waits for it, and
/// reports how it settled. The engine writes the launch identity and the run's
/// effective policy between [`StageRunner::launch`] and
/// [`StageRunner::deliver`], so neither call may deliver the input itself.
/// `cancel` is cancelled when the run stops, when the stage deadline passes, or
/// when the run's attempt is abandoned; a runner that observes it should cancel
/// its Session and answer [`StageError::Cancelled`], or [`StageError::Lost`]
/// when the owner cannot confirm the release.
pub trait StageRunner: Send + Sync {
    /// Creates or attaches to the stage Session, before its input is written.
    ///
    /// With a `prior` reference that recorded a Session the runner attaches to
    /// it and answers [`StageLaunch::Absent`] when it no longer exists; it must
    /// not create a second Session in that case. A prior without a Session is
    /// launched again under the same submission id, so the Sessions face
    /// answers the child it already created, if any.
    fn launch<'a>(
        &'a self,
        request: StageRequest,
        prior: Option<StageReference>,
        cancel: CancellationToken,
    ) -> StageFuture<'a, StageLaunch>;

    /// Writes the stage input to a launched or attached child and waits for the
    /// line to publish it.
    ///
    /// The engine calls this only after it recorded the child's identity and
    /// the run's effective policy, so a delivery that cannot be confirmed keeps
    /// the child for reconciliation instead of discarding it.
    fn deliver<'a>(
        &'a self,
        request: StageRequest,
        session: StageSession,
        cancel: CancellationToken,
    ) -> StageFuture<'a, Result<(), StageError>>;

    /// Releases a child this stage created or attached to, withdrawing its
    /// input and stopping its line; answers whether the owner confirmed both.
    ///
    /// The engine calls this when it cannot hand the input to the child. The
    /// default reports a runner that owns no child to release.
    fn release<'a>(&'a self, session: StageSession) -> StageFuture<'a, bool> {
        Box::pin(async move {
            let _ = session;
            true
        })
    }

    /// Waits for a launched or attached stage to settle.
    fn settle<'a>(
        &'a self,
        session: StageSession,
        cancel: CancellationToken,
    ) -> StageFuture<'a, Result<String, StageError>>;

    /// Whether a tool-started run's starting branch is still present and
    /// readable.
    ///
    /// The engine checks this before it admits a stage and before it writes a
    /// terminal record. The default reports a runner that keeps no such
    /// reference; the Session-backed runner reads the branch's Permission.
    fn starter<'a>(&'a self, _starter: &'a SessionRef) -> StageFuture<'a, StarterStatus> {
        Box::pin(async { StarterStatus::Present })
    }
}

/// A progress annotation: display only, never written to the run archive and
/// never replayed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProgressEvent {
    Log(String),
    Phase(String),
}

/// Display-only notifications for one run.
///
/// The archive is written before any of these are called. Every method has an
/// empty default so a run needs no observer.
pub trait RunObserver: Send + Sync {
    /// Amends the terminal run record before it is written.
    fn terminal(&self, _run: &mut RunRecord, _outcome: &RunOutcome) {}

    /// Called after an activity record is written.
    fn activity(&self, _activity: &ActivityRecord) {}

    /// Called for one progress annotation.
    fn progress(&self, _run_id: &str, _event: &ProgressEvent) {}

    /// Called after a run record whose state changed was written.
    fn run_changed(&self, _run: &RunRecord) {}
}

/// Executes scripts of one product directory's run archive.
pub struct RunEngine {
    archive: Arc<RunArchive>,
    runner: Arc<dyn StageRunner>,
    observers: Vec<Arc<dyn RunObserver>>,
}

impl RunEngine {
    pub fn new(product: impl Into<PathBuf>, runner: Arc<dyn StageRunner>) -> Self {
        Self::with_archive(Arc::new(RunArchive::new(product)), runner)
    }

    /// Runs scripts of the archive the owner already holds, so run-record
    /// writes and control requests share one set of locks.
    pub fn with_archive(archive: Arc<RunArchive>, runner: Arc<dyn StageRunner>) -> Self {
        Self {
            archive,
            runner,
            observers: Vec::new(),
        }
    }

    pub fn with_observer(mut self, observer: Arc<dyn RunObserver>) -> Self {
        self.observers.push(observer);
        self
    }

    pub fn archive(&self) -> &RunArchive {
        &self.archive
    }

    /// Whether a tool-started run's starting branch is gone.
    ///
    /// A management-started run names no starter and is never stopped by a
    /// branch close. An unreadable Sessions service answers unknown, so the
    /// caller keeps its current state and the next check tries again.
    pub async fn starter_gone(&self, run: &RunRecord) -> bool {
        let Some(starter) = starter_of(run) else {
            return false;
        };
        self.runner.starter(&starter).await == StarterStatus::Gone
    }

    /// Runs one attempt of `run_id` to settlement and returns how it ended.
    ///
    /// A `running` run is executed; a `paused` run is resumed by replaying its
    /// snapshot; a `stopping` run is settled as `stopped`. Every other state
    /// reports [`EngineError::RunNotActive`] without writing.
    pub async fn execute(
        &self,
        run_id: &str,
        control: &RunControl,
    ) -> Result<RunOutcome, EngineError> {
        let mut run = match self.archive.read_run(run_id) {
            Ok(run) => run,
            Err(ArchiveError::RunNotFound(id)) => return Err(EngineError::RunNotFound(id)),
            Err(error) => return Err(EngineError::Archive(error)),
        };
        match run.state {
            RunState::Running => {}
            RunState::Paused => {
                run.state = RunState::Running;
                run.updated_at = now();
                self.write_run(&run)?;
                self.publish(&run);
            }
            RunState::Stopping => return self.settle_stopped(run),
            state => return Err(EngineError::RunNotActive { state }),
        }
        if control.is_stop_requested() {
            run.state = RunState::Stopping;
            run.updated_at = now();
            self.write_run(&run)?;
            self.publish(&run);
            return self.settle_stopped(run);
        }
        let source = self.archive.read_script(run_id)?;
        let definition = match ScriptDefinition::parse(source.as_bytes()) {
            Ok(definition) if definition.source_hash == run.snapshot.source_hash => definition,
            Ok(_) => {
                return self
                    .fail_run(
                        run,
                        control,
                        "invalid_script",
                        "the script snapshot does not match its recorded hash",
                    )
                    .await;
            }
            Err(error) => {
                return self
                    .fail_run(run, control, "invalid_script", &error.to_string())
                    .await;
            }
        };
        let args = self.archive.read_args(run_id)?;
        if serde_json::from_str::<Value>(&args).is_err() {
            return self
                .fail_run(
                    run,
                    control,
                    "invalid_args",
                    "the args snapshot is not JSON",
                )
                .await;
        }
        let records = self.archive.list_activities(run_id)?;
        let attempt = Arc::new(Attempt::new(self, &run, &definition, records, control));
        let outcome = attempt.run(&definition, &args, control).await;
        let outcome = attempt.terminal_starter(outcome).await;
        self.settle(run, outcome, control)
    }

    /// Writes the attempt's outcome against the current record.
    ///
    /// The decision is taken under the run's own lock: a control accepted
    /// while the attempt settled its stages must decide the final state, so a
    /// pause cannot overwrite `stopping`, and one accepted stop settles once
    /// as `stopped`.
    fn settle(
        &self,
        run: RunRecord,
        outcome: AttemptOutcome,
        control: &RunControl,
    ) -> Result<RunOutcome, EngineError> {
        let run_id = run.run_id.clone();
        self.archive.with_run_lock(&run_id, || {
            let current = self.archive.read_run(&run_id)?;
            let settled = decide(outcome, &current, control);
            self.settle_locked(current, settled)
        })
    }

    /// Writes the outcome `outcome` that the run's lock decided.
    fn settle_locked(
        &self,
        mut run: RunRecord,
        outcome: AttemptOutcome,
    ) -> Result<RunOutcome, EngineError> {
        match outcome {
            AttemptOutcome::Completed(result) => {
                let record = match ResultRecord::new(&run.run_id, result.clone()) {
                    Ok(record) => record,
                    Err(ArchiveError::LimitExceeded { .. }) => {
                        let failure = Failure {
                            code: "limit_exceeded".to_string(),
                            message: bounded("the run result exceeds 64 KiB"),
                        };
                        return self.fail_locked(run, &failure);
                    }
                    Err(error) => return Err(EngineError::Archive(error)),
                };
                self.archive.write_result(&record)?;
                run.state = RunState::Completed;
                run.result_file = Some(RESULT_FILE.to_string());
                run.ended_at = Some(now());
                run.updated_at = now();
                self.commit(run, RunOutcome::Completed { result })
            }
            AttemptOutcome::Failed(failure) => self.fail_locked(run, &failure),
            AttemptOutcome::Paused => {
                run.state = RunState::Paused;
                run.updated_at = now();
                self.write_locked(&run)?;
                self.publish(&run);
                Ok(RunOutcome::Paused)
            }
            AttemptOutcome::Stopped => {
                if run.state == RunState::Stopped {
                    return Ok(RunOutcome::Stopped);
                }
                run.state = RunState::Stopped;
                run.ended_at = Some(now());
                run.updated_at = now();
                self.commit(run, RunOutcome::Stopped)
            }
        }
    }

    fn settle_stopped(&self, run: RunRecord) -> Result<RunOutcome, EngineError> {
        let run_id = run.run_id.clone();
        self.archive.with_run_lock(&run_id, || {
            let current = self.archive.read_run(&run_id)?;
            self.settle_locked(current, AttemptOutcome::Stopped)
        })
    }

    /// Fails a run that never started its attempt.
    ///
    /// A tool-started run whose starting branch is gone is stopped instead:
    /// no stage may run, and a stopped run writes no result and reports
    /// nothing.
    async fn fail_run(
        &self,
        run: RunRecord,
        control: &RunControl,
        code: &str,
        message: &str,
    ) -> Result<RunOutcome, EngineError> {
        if self.starter_gone(&run).await {
            control.stop();
            return self.settle_stopped(run);
        }
        let run_id = run.run_id.clone();
        self.archive.with_run_lock(&run_id, || {
            let current = self.archive.read_run(&run_id)?;
            let failure = Failure {
                code: code.to_string(),
                message: bounded(message),
            };
            let settled = decide(AttemptOutcome::Failed(failure), &current, control);
            self.settle_locked(current, settled)
        })
    }

    fn fail_locked(
        &self,
        mut run: RunRecord,
        failure: &Failure,
    ) -> Result<RunOutcome, EngineError> {
        run.state = RunState::Failed;
        run.error = Some(failure.clone());
        run.ended_at = Some(now());
        run.updated_at = now();
        self.commit(
            run,
            RunOutcome::Failed {
                code: failure.code.clone(),
                message: failure.message.clone(),
            },
        )
    }

    /// Writes and announces one settled run while its lock is held.
    fn commit(&self, mut run: RunRecord, outcome: RunOutcome) -> Result<RunOutcome, EngineError> {
        for observer in &self.observers {
            observer.terminal(&mut run, &outcome);
        }
        self.write_locked(&run)?;
        self.publish(&run);
        Ok(outcome)
    }

    /// Announces a written run record, so an observer never reads a state the
    /// archive does not hold yet.
    fn publish(&self, run: &RunRecord) {
        for observer in &self.observers {
            observer.run_changed(run);
        }
    }

    fn write_locked(&self, run: &RunRecord) -> Result<(), EngineError> {
        self.archive.write_run(run)?;
        let _ = self.archive.update_index(run);
        Ok(())
    }

    fn write_run(&self, run: &RunRecord) -> Result<(), EngineError> {
        self.archive
            .with_run_lock(&run.run_id, || self.write_locked(run))
    }
}

enum AttemptOutcome {
    Completed(Value),
    Paused,
    Stopped,
    Failed(Failure),
}

impl AttemptOutcome {
    fn failed(code: &str, message: &str) -> Self {
        Self::Failed(Failure {
            code: code.to_string(),
            message: bounded(message),
        })
    }
}

/// The outcome a settlement records once accepted control and the current
/// record have decided it.
///
/// An accepted stop is final, so it wins over a completion or pause that raced
/// it; a pause never overwrites a `stopping` or `stopped` record.
fn decide(outcome: AttemptOutcome, current: &RunRecord, control: &RunControl) -> AttemptOutcome {
    if control.is_stop_requested()
        || matches!(current.state, RunState::Stopping | RunState::Stopped)
    {
        return AttemptOutcome::Stopped;
    }
    if control.is_pause_requested() || current.state == RunState::Paused {
        return AttemptOutcome::Paused;
    }
    outcome
}

struct Replay {
    next_call: u32,
    /// The first call index this attempt must execute instead of reuse.
    live_from: u32,
    records: BTreeMap<u32, ActivityRecord>,
}

#[derive(Default)]
struct Progress {
    current_phase: Option<String>,
    logs: usize,
    log_bytes: usize,
}

/// The branch a tool-started run belongs to.
fn starter_of(run: &RunRecord) -> Option<SessionRef> {
    match run.started_by {
        StartedBy::Tool => Some(SessionRef {
            session_id: run.caller.session_id.clone(),
            branch_id: run.caller.branch_id.clone(),
        }),
        StartedBy::Management => None,
    }
}

struct Attempt {
    archive: Arc<RunArchive>,
    runner: Arc<dyn StageRunner>,
    observers: Vec<Arc<dyn RunObserver>>,
    run_id: String,
    limits: RunLimits,
    phases: Vec<String>,
    max_stage_output_bytes: usize,
    cancel: CancellationToken,
    pause: CancellationToken,
    deadline: Instant,
    slots: Arc<Semaphore>,
    replay: Mutex<Replay>,
    progress: Mutex<Progress>,
    stages: Mutex<Vec<JoinHandle<()>>>,
    /// Serializes activity writes with the notification of each write, so an
    /// announced order is the stored order.
    writes: Mutex<()>,
    /// Serializes the attempt's first stage launch until its effective policy
    /// is in the run record; siblings wait on it and then launch under the
    /// recorded policy.
    first_launch: tokio::sync::Mutex<()>,
    /// The starting branch of a tool-started run; a management-started run has
    /// none and outlives any branch.
    starter: Option<SessionRef>,
    /// The run's control, so a closed starter can stop the run permanently.
    control: RunControl,
    /// Set once the starting branch is gone; every later admission refuses.
    starter_closed: AtomicBool,
    fault: AtomicBool,
}

impl Attempt {
    fn new(
        engine: &RunEngine,
        run: &RunRecord,
        definition: &ScriptDefinition,
        records: Vec<ActivityRecord>,
        control: &RunControl,
    ) -> Self {
        let mut replay = BTreeMap::new();
        for record in records {
            replay.insert(record.call_index, record);
        }
        Self {
            archive: engine.archive.clone(),
            runner: engine.runner.clone(),
            observers: engine.observers.clone(),
            run_id: run.run_id.clone(),
            limits: run.limits.clone(),
            phases: definition
                .meta
                .phases
                .iter()
                .map(|phase| phase.title.clone())
                .collect(),
            max_stage_output_bytes: run.limits.max_stage_output_bytes as usize,
            cancel: control.stage_cancel(),
            pause: control.pause_token(),
            deadline: deadline_from(run),
            slots: Arc::new(Semaphore::new(
                run.limits
                    .max_concurrent_stages
                    .clamp(1, MAX_CONCURRENT_STAGES) as usize,
            )),
            replay: Mutex::new(Replay {
                next_call: 0,
                live_from: u32::MAX,
                records: replay,
            }),
            progress: Mutex::new(Progress {
                current_phase: definition
                    .meta
                    .phases
                    .first()
                    .map(|phase| phase.title.clone()),
                logs: 0,
                log_bytes: 0,
            }),
            stages: Mutex::new(Vec::new()),
            writes: Mutex::new(()),
            first_launch: tokio::sync::Mutex::new(()),
            starter: starter_of(run),
            control: control.clone(),
            starter_closed: AtomicBool::new(false),
            fault: AtomicBool::new(false),
        }
    }

    async fn run(
        self: &Arc<Self>,
        definition: &ScriptDefinition,
        args: &str,
        control: &RunControl,
    ) -> AttemptOutcome {
        let interrupt = Arc::new(Interrupt {
            pause: self.pause.clone(),
            stop: self.cancel.clone(),
            deadline: self.deadline,
        });
        let runtime = match AsyncRuntime::new() {
            Ok(runtime) => runtime,
            Err(error) => {
                return AttemptOutcome::failed(
                    "script_failed",
                    &format!("the script runtime could not start: {error}"),
                );
            }
        };
        runtime.set_memory_limit(MAX_MEMORY_BYTES).await;
        runtime.set_max_stack_size(MAX_STACK_BYTES).await;
        let handler = interrupt.clone();
        runtime
            .set_interrupt_handler(Some(Box::new(move || handler.hit())))
            .await;
        let context = match AsyncContext::full(&runtime).await {
            Ok(context) => context,
            Err(error) => {
                return AttemptOutcome::failed(
                    "script_failed",
                    &format!("the script context could not start: {error}"),
                );
            }
        };
        let program = program(definition.body());
        let args = args.to_string();
        let host = self.clone();
        let mut evaluation = Box::pin(context.async_with(async move |ctx| {
            ctx.eval::<(), _>(LOCKDOWN)
                .map_err(|error| caught(&ctx, "script_failed", error))?;
            let workflow = workflow_object(&ctx, host)?;
            let runner: Function = ctx
                .eval(program)
                .map_err(|error| caught(&ctx, "invalid_script", error))?;
            let promise: Promise = runner
                .call((args, workflow))
                .map_err(|error| caught(&ctx, "script_failed", error))?;
            promise
                .into_future::<String>()
                .await
                .map_err(|error| caught(&ctx, "script_failed", error))
        }));
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        let mut timer = Box::pin(tokio::time::sleep(remaining));
        let selected = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => None,
            _ = self.pause.cancelled() => None,
            _ = &mut timer => None,
            result = &mut evaluation => Some(result),
        };
        drop(evaluation);
        // The interrupt handler aborts a spinning script, so a cancelled signal
        // can arrive in the same poll that returned the evaluation error.
        let stopped = control.is_stop_requested();
        let paused = self.pause.is_cancelled();
        let expired = timer.is_elapsed() || Instant::now() >= self.deadline;
        if expired && !stopped && !paused {
            self.cancel.cancel();
        }
        self.settle_stages().await;
        // A control accepted while the stages drained decides this attempt; a
        // closed starting branch is a permanent stop of a tool-started run.
        if self.starter_closed.load(Ordering::Acquire) || control.is_stop_requested() {
            return AttemptOutcome::Stopped;
        }
        if self.pause.is_cancelled() {
            return AttemptOutcome::Paused;
        }
        if expired {
            return AttemptOutcome::failed("script_timeout", "the run exceeded its time limit");
        }
        let Some(evaluation) = selected else {
            return AttemptOutcome::failed("script_failed", "the script did not settle");
        };
        if self.faulted() {
            return AttemptOutcome::failed(
                "storage_error",
                "a workflow record could not be written",
            );
        }
        let envelope = match evaluation {
            Err(failure) => return AttemptOutcome::failed(failure.code, &failure.message),
            Ok(envelope) if envelope.len() > MAX_ENVELOPE_BYTES => {
                return AttemptOutcome::failed(
                    "limit_exceeded",
                    "the script envelope is too large",
                );
            }
            Ok(envelope) => envelope,
        };
        match serde_json::from_str::<Envelope>(&envelope) {
            Ok(envelope) if envelope.ok => match envelope.value {
                Some(text) => match serde_json::from_str::<Value>(&text) {
                    Ok(value) if json_depth_within(&value, MAX_RESULT_DEPTH) => {
                        AttemptOutcome::Completed(value)
                    }
                    Ok(_) => AttemptOutcome::failed(
                        "script_result_invalid",
                        "the script result is nested too deeply",
                    ),
                    Err(error) => {
                        AttemptOutcome::failed("script_result_invalid", &error.to_string())
                    }
                },
                None => {
                    AttemptOutcome::failed("script_result_invalid", "the script returned no result")
                }
            },
            Ok(envelope) => AttemptOutcome::failed(
                envelope.code.as_deref().unwrap_or("script_failed"),
                envelope.message.as_deref().unwrap_or("the script failed"),
            ),
            Err(error) => AttemptOutcome::failed("script_failed", &error.to_string()),
        }
    }

    async fn settle_stages(&self) {
        let handles = {
            let mut stages = self.stages.lock().expect("stage tasks");
            std::mem::take(&mut *stages)
        };
        for handle in handles {
            let _ = handle.await;
        }
    }

    fn faulted(&self) -> bool {
        self.fault.load(Ordering::Acquire)
    }

    fn write(&self, activity: &ActivityRecord) -> bool {
        self.store(activity, true)
    }

    /// Stores an activity update that changes no observable state, such as the
    /// reservation of a child before its running record.
    fn write_silent(&self, activity: &ActivityRecord) -> bool {
        self.store(activity, false)
    }

    fn store(&self, activity: &ActivityRecord, announce: bool) -> bool {
        let _order = self.writes.lock().expect("activity writes");
        match self.archive.write_activity(activity) {
            Ok(()) => {
                if announce {
                    for observer in &self.observers {
                        observer.activity(activity);
                    }
                }
                true
            }
            Err(_) => {
                self.fault.store(true, Ordering::Release);
                false
            }
        }
    }

    /// Records the effective policy of the first stage launch this run made.
    ///
    /// Every later stage is capped by it, so a change of the starting branch's
    /// policy cannot raise a stage. Answers whether the cap is durable: a run
    /// whose record already carries one, and a launch that reported no policy,
    /// both count as recorded; a failed archive write does not.
    ///
    /// A Pause or Stop accepted while the launch was in flight does not stop
    /// the write: the run keeps the state the control set, and the stage is not
    /// handed an input before its cap is durable.
    fn adopt_policy(&self, policy: Option<PermissionPolicy>) -> bool {
        if self.policy_recorded() {
            return true;
        }
        let Some(policy) = policy else {
            return true;
        };
        self.archive.with_run_lock(&self.run_id, || {
            let Ok(mut run) = self.archive.read_run(&self.run_id) else {
                return false;
            };
            if run.policy_cap.is_some() {
                return true;
            }
            run.policy_cap = Some(policy);
            run.updated_at = now();
            self.archive.write_run(&run).is_ok()
        })
    }

    /// Whether the run record already carries the cap, including one written
    /// by an earlier attempt of this run.
    fn policy_recorded(&self) -> bool {
        self.archive
            .read_run(&self.run_id)
            .ok()
            .and_then(|run| run.policy_cap)
            .is_some()
    }

    async fn stage(self: &Arc<Self>, request_json: &str) -> String {
        let options = match self.options(request_json) {
            Ok(options) => options,
            Err(error) => return error_reply(&error),
        };
        match self.begin(options) {
            Call::Reply(text) => ok_reply(&text),
            Call::Throw(error) => error_reply(&error),
            Call::Dispatch(dispatch) => {
                let (sender, receiver) = oneshot::channel();
                let attempt = self.clone();
                let handle = tokio::spawn(async move {
                    let reply = attempt.dispatch(*dispatch).await;
                    let _ = sender.send(reply);
                });
                self.stages.lock().expect("stage tasks").push(handle);
                match receiver.await {
                    Ok(reply) => reply,
                    Err(_) => error_reply(&ScriptError::new(
                        "stage_lost",
                        "the stage task ended without a result",
                    )),
                }
            }
        }
    }

    fn options(&self, request_json: &str) -> Result<StageOptions, ScriptError> {
        let call: StageCall = serde_json::from_str(request_json).map_err(|error| {
            ScriptError::new("stage_failed", format!("invalid stage request: {error}"))
        })?;
        if call.prompt.is_empty() {
            return Err(ScriptError::new(
                "stage_failed",
                "a stage prompt must not be empty",
            ));
        }
        if call.prompt.len() > MAX_PROMPT_BYTES {
            return Err(ScriptError::new(
                "limit_exceeded",
                "a stage prompt is at most 32 KiB",
            ));
        }
        if let Some(label) = &call.label
            && !in_chars(label, 1, MAX_STAGE_LABEL_CHARS)
        {
            return Err(ScriptError::new(
                "limit_exceeded",
                "a stage label is 1 to 128 characters",
            ));
        }
        let phase = match call.phase {
            Some(phase) => {
                self.accept_phase(&phase)?;
                Some(phase)
            }
            None => self
                .progress
                .lock()
                .expect("script progress")
                .current_phase
                .clone(),
        };
        if let Some(agent) = &call.agent
            && !in_chars(agent, 1, MAX_STAGE_OPTION_CHARS)
        {
            return Err(ScriptError::new(
                "limit_exceeded",
                "a stage agent is 1 to 128 characters",
            ));
        }
        let model = match call.model {
            Some(model) => Some(serde_json::from_value::<ModelId>(model).map_err(|error| {
                ScriptError::new("stage_failed", format!("invalid stage model: {error}"))
            })?),
            None => None,
        };
        Ok(StageOptions {
            prompt: call.prompt,
            label: call.label,
            phase,
            agent: call.agent,
            model,
            tools: stage_names(call.tools, "tools")?,
            skills: stage_names(call.skills, "skills")?,
        })
    }

    fn accept_phase(&self, title: &str) -> Result<(), ScriptError> {
        if !in_chars(title, 1, MAX_STAGE_PHASE_CHARS) {
            return Err(ScriptError::new(
                "limit_exceeded",
                "a phase title is 1 to 64 characters",
            ));
        }
        if !self.phases.is_empty() && !self.phases.iter().any(|phase| phase == title) {
            return Err(ScriptError::new(
                "stage_failed",
                format!("the phase {title:?} is not declared in the script meta"),
            ));
        }
        Ok(())
    }

    fn begin(&self, options: StageOptions) -> Call {
        let mut replay = self.replay.lock().expect("script replay");
        let call_index = replay.next_call;
        if call_index >= self.limits.max_activities {
            return Call::Throw(ScriptError::new(
                "limit_exceeded",
                format!(
                    "a run allows at most {} stage calls",
                    self.limits.max_activities
                ),
            ));
        }
        replay.next_call += 1;
        let input = StageInput {
            prompt: options.prompt,
            agent: options.agent,
            model: options.model,
            tools: options.tools,
            skills: options.skills,
        };
        let hash = stage_input_hash(&input);
        let request = StageRequest {
            run_id: self.run_id.clone(),
            call_index,
            attempt: ATTEMPT,
            submission_id: format!("{}:{}:{}", self.run_id, call_index, ATTEMPT),
            label: options.label,
            phase: options.phase,
            input,
        };
        let Some(record) = replay.records.remove(&call_index) else {
            return self.queue(request, hash);
        };
        if call_index >= replay.live_from {
            return self.queue(request, hash);
        }
        let same = record.input_hash == hash;
        match record.state {
            ActivityState::Completed if same => Call::Reply(record.output.unwrap_or_default()),
            ActivityState::Completed => {
                replay.live_from = call_index;
                self.queue(request, hash)
            }
            ActivityState::Failed | ActivityState::Cancelled if same => {
                let state = record.state;
                let error = record.error.unwrap_or_else(|| Failure {
                    code: if state == ActivityState::Cancelled {
                        "stage_cancelled"
                    } else {
                        "stage_failed"
                    }
                    .to_string(),
                    message: String::new(),
                });
                Call::Throw(ScriptError::new(error.code, error.message))
            }
            ActivityState::Failed | ActivityState::Cancelled => {
                replay.live_from = call_index;
                self.queue(request, hash)
            }
            ActivityState::Queued | ActivityState::Running | ActivityState::Lost => {
                let reference = StageReference {
                    submission_id: record.submission_id,
                    session_id: record.session_id,
                    reserved: record.launch_reserved,
                };
                self.reconcile(request, hash, reference)
            }
        }
    }

    fn queue(&self, request: StageRequest, hash: String) -> Call {
        let base = self.record(&request, &hash);
        if !self.write(&base) {
            return Call::Throw(ScriptError::new(
                "storage_error",
                "the activity record could not be written",
            ));
        }
        Call::Dispatch(Box::new(StageDispatch {
            request,
            base,
            prior: None,
            cancel: self.cancel.child_token(),
        }))
    }

    fn reconcile(&self, request: StageRequest, hash: String, prior: StageReference) -> Call {
        let base = self.record(&request, &hash);
        Call::Dispatch(Box::new(StageDispatch {
            request,
            base,
            prior: Some(prior),
            cancel: self.cancel.child_token(),
        }))
    }

    fn record(&self, request: &StageRequest, hash: &str) -> ActivityRecord {
        ActivityRecord {
            format: ACTIVITY_FORMAT.to_string(),
            run_id: self.run_id.clone(),
            call_index: request.call_index,
            attempt: request.attempt,
            kind: ActivityKind::Stage,
            label: request.label.clone(),
            phase: request.phase.clone(),
            agent: request.input.agent.clone(),
            model: request.input.model.clone(),
            tools: request.input.tools.clone(),
            skills: request.input.skills.clone(),
            input_hash: hash.to_string(),
            state: ActivityState::Queued,
            session_id: None,
            submission_id: request.submission_id.clone(),
            input_event_id: None,
            output: None,
            error: None,
            launch_reserved: false,
            created_at: now(),
            updated_at: now(),
        }
    }

    async fn dispatch(self: Arc<Self>, mut dispatch: StageDispatch) -> String {
        let permit = tokio::select! {
            _ = dispatch.cancel.cancelled() => {
                let prior = dispatch.prior.take();
                return self.cancel_prior(dispatch, prior).await;
            }
            permit = self.slots.clone().acquire_owned() => permit,
        };
        let _permit = match permit {
            Ok(permit) => permit,
            Err(_) => {
                let prior = dispatch.prior.take();
                return self.cancel_prior(dispatch, prior).await;
            }
        };
        let timed_out = Arc::new(AtomicBool::new(false));
        let timer = {
            let timed_out = timed_out.clone();
            let cancel = dispatch.cancel.clone();
            let limit = self.limits.max_stage_ms;
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(limit)).await;
                timed_out.store(true, Ordering::Release);
                cancel.cancel();
            })
        };
        let reply = self.resolve(dispatch, &timed_out).await;
        timer.abort();
        reply
    }

    async fn resolve(
        self: &Arc<Self>,
        mut dispatch: StageDispatch,
        timed_out: &AtomicBool,
    ) -> String {
        let cancel = dispatch.cancel.clone();
        let prior = dispatch.prior.take();
        let admission = if self.policy_recorded() {
            None
        } else {
            Some(tokio::select! {
                _ = cancel.cancelled() => {
                    return self.cancel_prior(dispatch, prior).await;
                }
                admission = self.first_launch.lock() => admission,
            })
        };
        if !self.admit_starter().await {
            // A recorded child outlives the admission check: release it and
            // keep its id instead of overwriting the `running` record with a
            // fresh one that names no Session.
            if prior
                .as_ref()
                .is_some_and(|prior| prior.session_id.is_some())
            {
                return self.cancel_prior(dispatch, prior).await;
            }
            return self.finish(dispatch, StageError::StarterClosed);
        }
        let child_known = prior
            .as_ref()
            .is_some_and(|prior| prior.session_id.is_some());
        let reserved = prior.as_ref().is_some_and(|prior| prior.reserved)
            || (!child_known && !self.policy_recorded());
        let launch = self
            .runner
            .launch(dispatch.request.clone(), prior.clone(), cancel.clone())
            .await;
        let (session, policy) = match launch {
            StageLaunch::Session { session, policy } => (session, policy),
            StageLaunch::Failed { error, session } => {
                if let Some(session) = session {
                    dispatch.base.session_id = Some(session.session_id);
                }
                return self.finish(dispatch, error);
            }
            StageLaunch::Absent => return self.lost(dispatch, prior.as_ref()),
        };
        if reserved && !child_known {
            dispatch.base.state = ActivityState::Queued;
            dispatch.base.session_id = None;
            dispatch.base.launch_reserved = true;
            dispatch.base.error = None;
            dispatch.base.updated_at = now();
            if !self.write_silent(&dispatch.base) {
                let error = self.abandon(&session).await;
                dispatch.base.session_id = Some(session.session_id);
                return self.finish(dispatch, error);
            }
        }
        if !self.adopt_policy(policy) {
            self.fault.store(true, Ordering::Release);
            let error = self.abandon(&session).await;
            dispatch.base.session_id = Some(session.session_id);
            return self.finish(dispatch, error);
        }
        if self.cancel.is_cancelled() {
            // Stop releases the child this attempt will not settle. Pause is
            // different: the admitted stage is allowed to receive its input and
            // drain, then the run settles paused with a reusable result.
            let error = self.abandon(&session).await;
            dispatch.base.session_id = Some(session.session_id);
            return self.finish(dispatch, error);
        }
        dispatch.base.state = ActivityState::Running;
        dispatch.base.session_id = Some(session.session_id.clone());
        dispatch.base.launch_reserved = reserved;
        dispatch.base.error = None;
        dispatch.base.updated_at = now();
        let recorded = self.write(&dispatch.base);
        drop(admission);
        if !recorded {
            let error = self.abandon(&session).await;
            dispatch.base.session_id = Some(session.session_id);
            return self.finish(dispatch, error);
        }
        match self
            .runner
            .deliver(dispatch.request.clone(), session.clone(), cancel)
            .await
        {
            Ok(()) => self.settle_stage(dispatch, session, timed_out).await,
            Err(error) => self.finish(dispatch, error),
        }
    }

    /// Releases a child the engine cannot hand its input to: a confirmed
    /// release is a cancellation, an unconfirmed one stays uncertain.
    async fn abandon(&self, session: &StageSession) -> StageError {
        if self.runner.release(session.clone()).await {
            StageError::Cancelled
        } else {
            StageError::Lost
        }
    }

    /// Finishes a stage that was cancelled before it launched or attached,
    /// keeping the child a previous attempt recorded.
    async fn cancel_prior(
        &self,
        mut dispatch: StageDispatch,
        prior: Option<StageReference>,
    ) -> String {
        let Some(session_id) = prior.and_then(|prior| prior.session_id) else {
            return self.finish(dispatch, StageError::Cancelled);
        };
        dispatch.base.session_id = Some(session_id.clone());
        let session = StageSession {
            submission_id: dispatch.base.submission_id.clone(),
            session_id,
        };
        let error = self.abandon(&session).await;
        self.finish(dispatch, error)
    }

    /// Records a recorded child the Sessions face confirmed absent: the stage
    /// is lost and is never dispatched again.
    fn lost(&self, mut dispatch: StageDispatch, prior: Option<&StageReference>) -> String {
        dispatch.base.state = ActivityState::Lost;
        dispatch.base.session_id = prior.and_then(|prior| prior.session_id.clone());
        dispatch.base.error = Some(Failure {
            code: StageError::Lost.code().to_string(),
            message: "the recorded stage Session does not exist".to_string(),
        });
        dispatch.base.updated_at = now();
        self.write(&dispatch.base);
        error_reply(&ScriptError::new(
            StageError::Lost.code(),
            StageError::Lost.message(),
        ))
    }

    /// Whether the attempt may admit a stage: a tool-started run needs its
    /// starting branch, and a gone branch stops the run for good.
    async fn admit_starter(&self) -> bool {
        let Some(starter) = &self.starter else {
            return true;
        };
        if self.starter_closed.load(Ordering::Acquire) {
            return false;
        }
        if self.runner.starter(starter).await == StarterStatus::Gone {
            self.close_starter();
            return false;
        }
        true
    }

    /// Stops the run because its starting branch is gone. The stop is
    /// permanent, so a pause that raced it cannot make the run resumable.
    fn close_starter(&self) {
        self.starter_closed.store(true, Ordering::Release);
        self.control.stop();
    }

    /// Applies the branch-owned lifetime rule at the terminal write: a
    /// tool-started run whose starting branch is gone settles `stopped`
    /// instead of completing, failing or pausing.
    async fn terminal_starter(self: &Arc<Self>, outcome: AttemptOutcome) -> AttemptOutcome {
        if matches!(outcome, AttemptOutcome::Stopped) {
            return outcome;
        }
        let Some(starter) = &self.starter else {
            return outcome;
        };
        if self.runner.starter(starter).await == StarterStatus::Gone {
            self.close_starter();
            AttemptOutcome::Stopped
        } else {
            outcome
        }
    }

    async fn settle_stage(
        self: &Arc<Self>,
        dispatch: StageDispatch,
        session: StageSession,
        timed_out: &AtomicBool,
    ) -> String {
        match self.runner.settle(session, dispatch.cancel.clone()).await {
            Ok(text) if text.len() > self.max_stage_output_bytes => {
                let error = StageError::limit_exceeded(format!(
                    "a stage result is at most {} bytes",
                    self.max_stage_output_bytes
                ));
                self.finish(dispatch, error)
            }
            Ok(text) => {
                let mut record = dispatch.base;
                record.state = ActivityState::Completed;
                record.output = Some(text.clone());
                record.updated_at = now();
                self.write(&record);
                ok_reply(&text)
            }
            Err(StageError::Cancelled) if timed_out.load(Ordering::Acquire) => {
                let error = StageError::limit_exceeded(format!(
                    "a stage runs at most {} ms",
                    self.limits.max_stage_ms
                ));
                self.finish(dispatch, error)
            }
            Err(error) => self.finish(dispatch, error),
        }
    }

    fn finish(&self, mut dispatch: StageDispatch, error: StageError) -> String {
        dispatch.base.state = error.state();
        dispatch.base.error = Some(Failure {
            code: error.code().to_string(),
            message: bounded(error.message()),
        });
        dispatch.base.updated_at = now();
        self.write(&dispatch.base);
        error_reply(&ScriptError::new(error.code(), error.message()))
    }

    fn log(&self, message: &str) -> String {
        if message.len() > MAX_LOG_ENTRY_BYTES {
            return error_reply(&ScriptError::new(
                "limit_exceeded",
                "a log message is at most 512 bytes",
            ));
        }
        {
            let mut progress = self.progress.lock().expect("script progress");
            if progress.logs >= MAX_LOG_ENTRIES {
                return error_reply(&ScriptError::new(
                    "limit_exceeded",
                    "a run allows at most 1000 log messages",
                ));
            }
            if progress.log_bytes.saturating_add(message.len()) > MAX_LOG_BYTES {
                return error_reply(&ScriptError::new(
                    "limit_exceeded",
                    "the run logs are at most 256 KiB",
                ));
            }
            progress.logs += 1;
            progress.log_bytes += message.len();
        }
        for observer in &self.observers {
            observer.progress(&self.run_id, &ProgressEvent::Log(message.to_string()));
        }
        ok_reply("")
    }

    fn phase(&self, title: &str) -> String {
        if let Err(error) = self.accept_phase(title) {
            return error_reply(&error);
        }
        self.progress.lock().expect("script progress").current_phase = Some(title.to_string());
        for observer in &self.observers {
            observer.progress(&self.run_id, &ProgressEvent::Phase(title.to_string()));
        }
        ok_reply("")
    }
}

struct StageOptions {
    prompt: String,
    label: Option<String>,
    phase: Option<String>,
    agent: Option<String>,
    model: Option<ModelId>,
    tools: Option<Vec<String>>,
    skills: Option<Vec<String>>,
}

struct StageDispatch {
    request: StageRequest,
    base: ActivityRecord,
    prior: Option<StageReference>,
    cancel: CancellationToken,
}

enum Call {
    Reply(String),
    Throw(ScriptError),
    Dispatch(Box<StageDispatch>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ScriptError {
    code: String,
    message: String,
}

impl ScriptError {
    fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

struct Interrupt {
    pause: CancellationToken,
    stop: CancellationToken,
    deadline: Instant,
}

impl Interrupt {
    fn hit(&self) -> bool {
        self.pause.is_cancelled() || self.stop.is_cancelled() || Instant::now() >= self.deadline
    }
}

struct ScriptFailure {
    code: &'static str,
    message: String,
}

fn caught(ctx: &Ctx<'_>, code: &'static str, error: rquickjs::Error) -> ScriptFailure {
    ScriptFailure {
        code,
        message: bounded(&rquickjs::CaughtError::from_error(ctx, error).to_string()),
    }
}

fn deadline_from(run: &RunRecord) -> Instant {
    let elapsed = run
        .created_at
        .parse::<jiff::Timestamp>()
        .map(|created| {
            jiff::Timestamp::now()
                .as_millisecond()
                .saturating_sub(created.as_millisecond())
                .max(0) as u64
        })
        .unwrap_or(0);
    Instant::now() + Duration::from_millis(run.limits.max_run_ms.saturating_sub(elapsed))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StageCall {
    prompt: String,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    phase: Option<String>,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    model: Option<Value>,
    #[serde(default)]
    tools: Option<Vec<String>>,
    #[serde(default)]
    skills: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct Envelope {
    ok: bool,
    #[serde(default)]
    value: Option<String>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

fn stage_names(names: Option<Vec<String>>, what: &str) -> Result<Option<Vec<String>>, ScriptError> {
    let Some(names) = names else {
        return Ok(None);
    };
    if names.len() > MAX_STAGE_OPTIONS {
        return Err(ScriptError::new(
            "limit_exceeded",
            format!("a stage lists at most {MAX_STAGE_OPTIONS} {what}"),
        ));
    }
    let mut seen = HashSet::new();
    for name in &names {
        if !in_chars(name, 1, MAX_STAGE_OPTION_CHARS) {
            return Err(ScriptError::new(
                "limit_exceeded",
                format!("a {what} name is 1 to {MAX_STAGE_OPTION_CHARS} characters"),
            ));
        }
        if !seen.insert(name.as_str()) {
            return Err(ScriptError::new(
                "stage_failed",
                format!("the {what} name {name:?} is listed twice"),
            ));
        }
    }
    Ok(Some(names))
}

fn in_chars(text: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&text.chars().count())
}

fn bounded(text: &str) -> String {
    if text.len() <= MAX_FAILURE_MESSAGE_BYTES {
        return text.to_string();
    }
    let mut end = MAX_FAILURE_MESSAGE_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

fn ok_reply(text: &str) -> String {
    serde_json::json!({ "ok": true, "value": text }).to_string()
}

fn error_reply(error: &ScriptError) -> String {
    serde_json::json!({
        "ok": false,
        "code": error.code,
        "message": bounded(&error.message),
    })
    .to_string()
}

fn workflow_object<'js>(ctx: &Ctx<'js>, host: Arc<Attempt>) -> Result<Object<'js>, ScriptFailure> {
    let object = Object::new(ctx.clone()).map_err(|error| ScriptFailure {
        code: "script_failed",
        message: error.to_string(),
    })?;
    let stage_host = host.clone();
    let stage = Function::new(
        ctx.clone(),
        Async(move |request: String| {
            let host = stage_host.clone();
            async move { Ok::<_, rquickjs::Error>(host.stage(&request).await) }
        }),
    )
    .map_err(|error| ScriptFailure {
        code: "script_failed",
        message: error.to_string(),
    })?;
    object.set("stage", stage).map_err(|error| ScriptFailure {
        code: "script_failed",
        message: error.to_string(),
    })?;
    let log_host = host.clone();
    let log = Function::new(ctx.clone(), move |message: String| log_host.log(&message)).map_err(
        |error| ScriptFailure {
            code: "script_failed",
            message: error.to_string(),
        },
    )?;
    object.set("log", log).map_err(|error| ScriptFailure {
        code: "script_failed",
        message: error.to_string(),
    })?;
    let phase_host = host;
    let phase = Function::new(ctx.clone(), move |title: String| phase_host.phase(&title)).map_err(
        |error| ScriptFailure {
            code: "script_failed",
            message: error.to_string(),
        },
    )?;
    object.set("phase", phase).map_err(|error| ScriptFailure {
        code: "script_failed",
        message: error.to_string(),
    })?;
    let factory: Function = ctx
        .eval(FACTORY)
        .map_err(|error| caught(ctx, "script_failed", error))?;
    factory
        .call((object,))
        .map_err(|error| caught(ctx, "script_failed", error))
}

fn program(body: &str) -> String {
    let mut program = String::with_capacity(body.len() + 2048);
    program.push_str(
        "(async function (argsJson, workflow) {\n\
         const args = JSON.parse(argsJson);\n\
         try {\n\
         let __value = await (async () => {\n",
    );
    program.push_str(body);
    program.push_str(
        "\n})();\n\
         if (__value === undefined) { __value = null; }\n\
         const __json = (value, depth) => {\n\
         if (depth > 32) { return false; }\n\
         if (value === null || typeof value === \"string\" || typeof value === \"boolean\") { return true; }\n\
         if (typeof value === \"number\") { return Number.isFinite(value); }\n\
         if (Array.isArray(value)) {\n\
         if (Object.keys(value).length !== value.length) { return false; }\n\
         for (let index = 0; index < value.length; index += 1) {\n\
         if (!__json(value[index], depth + 1)) { return false; }\n\
         }\n\
         return true;\n\
         }\n\
         if (typeof value === \"object\") {\n\
         const proto = Object.getPrototypeOf(value);\n\
         if (proto !== Object.prototype && proto !== null) { return false; }\n\
         const __keys = Object.keys(value);\n\
         for (const __key of __keys) {\n\
         if (!__json(value[__key], depth + 1)) { return false; }\n\
         }\n\
         return true;\n\
         }\n\
         return false;\n\
         };\n\
         if (!__json(__value, 0)) {\n\
         const __error = new Error(\"the script result is not JSON\");\n\
         __error.code = \"script_result_invalid\";\n\
         throw __error;\n\
         }\n\
         const __text = JSON.stringify(__value);\n\
         if (__text === undefined) {\n\
         const __error = new Error(\"the script result is not JSON\");\n\
         __error.code = \"script_result_invalid\";\n\
         throw __error;\n\
         }\n\
         if (__text.length > 64 * 1024) {\n\
         const __error = new Error(\"the script result exceeds 64 KiB\");\n\
         __error.code = \"limit_exceeded\";\n\
         throw __error;\n\
         }\n\
         return JSON.stringify({ ok: true, value: __text });\n\
         } catch (error) {\n\
         const __code = String((error && error.code) || \"script_failed\").slice(0, 64);\n\
         const __message = String((error && error.message) || error).slice(0, 4096);\n\
         return JSON.stringify({ ok: false, code: __code, message: __message });\n\
         }\n\
         })",
    );
    program
}

const LOCKDOWN: &str = r#"
(() => {
  const denied = [
    "Date", "performance", "setTimeout", "setInterval", "setImmediate",
    "clearTimeout", "clearInterval", "clearImmediate", "queueMicrotask",
    "fetch", "process", "require", "module", "exports", "global", "console"
  ];
  for (const name of denied) {
    try {
      globalThis[name] = undefined;
      delete globalThis[name];
    } catch (error) {
    }
  }
  try {
    Math.random = undefined;
    Object.freeze(Math);
  } catch (error) {
  }
})()
"#;

const FACTORY: &str = r#"
(function (host) {
  const accept = (text) => {
    const reply = JSON.parse(text);
    if (reply === null || typeof reply !== "object" || reply.ok !== true) {
      const error = new Error((reply && reply.message) || "the workflow call failed");
      error.code = (reply && reply.code) || "stage_failed";
      throw error;
    }
    return reply;
  };
  return {
    stage: async (request) => {
      const text = request === undefined ? "{}" : JSON.stringify(request);
      return accept(await host.stage(text)).value;
    },
    log: (message) => {
      accept(host.log(String(message)));
    },
    phase: (title) => {
      accept(host.phase(String(title)));
    }
  };
})
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_input_hash_covers_the_options_but_not_the_display_fields() {
        let input = StageInput {
            prompt: "Review a".into(),
            agent: Some("reviewer".into()),
            tools: Some(vec!["zeta".into(), "alpha".into()]),
            ..StageInput::default()
        };
        let mut reordered = input.clone();
        reordered.tools = Some(vec!["alpha".into(), "zeta".into()]);
        assert_eq!(stage_input_hash(&input), stage_input_hash(&reordered));

        let mut changed = input.clone();
        changed.prompt = "Review b".into();
        assert_ne!(stage_input_hash(&input), stage_input_hash(&changed));

        let mut dropped = input.clone();
        dropped.agent = None;
        assert_ne!(stage_input_hash(&input), stage_input_hash(&dropped));
    }

    #[test]
    fn the_program_wraps_the_body_and_guards_the_result() {
        let text = program("return { answer: 42 };");
        assert!(text.contains("return { answer: 42 };"));
        assert!(text.contains("script_result_invalid"));
        assert!(text.contains("const args = JSON.parse(argsJson);"));
    }
}
