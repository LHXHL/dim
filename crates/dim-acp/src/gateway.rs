mod close;
mod fork;
mod history_tools;
mod prompts;
mod resume;
mod static_history;
mod system_prompt;
use crate::outbox::{ClientRequest, Outbox, Reply as Responder};
use crate::{
    config::{Config, Initial, InitialPolicy, SelectedModel},
    goal::{self, Cancel, CancelScope},
    lody::{ActionName, GoalControl},
    projection::{Projection, StreamedText},
    rpc::{self, Native, Rpc},
};
use agent_client_protocol::{
    Client, ConnectionTo, Error, UntypedMessage, schema::MaybeUndefined, schema::ProtocolVersion,
    v1::schema as acp, v2::schema as v2,
};
use dim_agent_types::{
    GoalRead, GoalRun, GoalRunRead, ModelFailureKind, ModelOutputOutcome, ModelPreferenceUpdate,
    PreferenceUpdate, ROOT_BRANCH_ID, SessionConfigExpectation, ToolCallView, TurnOutcome,
    UserInput,
};
use dim_client::window::{
    DisplayMode, EARLIER_ENTRIES_LIMIT, INITIAL_ENTRIES_LIMIT, LOAD_ROW_IDENTITY_LIMIT, Window,
    ancestor_segments, count_row_identities, settle_inherited_events,
};
use dim_client::wire::{
    Attached, DisplayNotice, DisplayPage, Event, EventContent, EventNotice, HistoryWindow,
    PendingDelegations, PendingInputs, PendingQuestions, PendingTasks, Progress, TurnBoundary,
    TurnRead,
};
use history_tools::{Budget, Delivery, ShownTools, ToolSource};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};
use tokio::sync::{OwnedRwLockReadGuard, RwLock, mpsc};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

mod suggestion;
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionId<'a> {
    session_id: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Target<'a> {
    session_id: &'a str,
    branch_id: &'a str,
}

pub(crate) enum Incoming {
    Request(UntypedMessage, Box<Responder>),
    Notification(UntypedMessage),
    Work(u64, Box<Work>),
}

pub(crate) struct ConfigCursor {
    policy_revision: u64,
    model_through: u64,
    branch: String,
}

pub(crate) struct Refreshed {
    branch: String,
    model_through: Option<u64>,
    config: Config,
}

pub(crate) struct MemberApprovalReady {
    pub(super) stop: CancellationToken,
    pub(super) key: String,
    pub(super) approval: crate::interaction::Approval,
    pub(super) detail:
        Result<dim_agent_types::MemberApprovalDetail, crate::interaction::MemberLookupFailure>,
}

pub(crate) enum Work {
    PromptV2(String, prompts::Action),
    ChildCancel(String, String, std::sync::Weak<str>, Result<(), Error>),
    Frame(String, resume::Frame),
    Caught(String, String, resume::Signal, bool),
    HistoryUpdate(static_history::Update),
    ImageFailed(String, String, CancellationToken),
    LiveRead(
        String,
        u64,
        dim_agent_types::ToolLiveSnapshot,
        tokio::sync::oneshot::Sender<()>,
    ),
    Resumed(String, u64, Result<Box<resume::Ready>, Error>),
    CheckSetup {
        id: String,
        token: u64,
        changing_prompt: bool,
        ack: tokio::sync::oneshot::Sender<Result<(), Error>>,
    },
    ResumeCleaned(String, u64),
    Switched(String, u64, Result<resume::SyncResult, Error>),
    MemberApprovalDetail(Box<MemberApprovalReady>),
    Response {
        reply: Responder,
        result: Result<Value, Error>,
    },
    ArchiveChecked(String, u64, Responder, Result<Option<usize>, Error>),
    ArchiveChanged(String, Responder, bool, Result<Value, Error>),
    CloseDeadline(String, tokio::time::Instant),
    Closed {
        id: String,
        stop: CancellationToken,
        result: Result<Value, Error>,
    },
    Suggestion(suggestion::Request, bool),
    Providers {
        reply: Responder,
        mutating: bool,
        result: Result<(Value, bool), Error>,
    },
    Initialized {
        reply: Responder,
        session_title: bool,
        result: Result<Vec<crate::auth::Method>, Error>,
    },
    Authenticated {
        reply: Responder,
        provider: String,
    },
    LoggedOut {
        reply: Responder,
        providers: Vec<String>,
        result: Result<Value, Error>,
    },
    Created {
        reply: Responder,
        cwd: String,
        servers: crate::mcp::Servers,
        roots: Vec<PathBuf>,
        result: Result<(Created, OwnedRwLockReadGuard<()>), Error>,
    },
    Forked {
        reply: Responder,
        created: Option<String>,
        result: Result<resume::Forked, Error>,
    },
    History {
        id: String,
        reply: Responder,
        before: Option<u64>,
        snapshot: Arc<LoadedHistory>,
        result: Result<HistoryRead, Error>,
    },
    Prepared {
        id: String,
        preparation: u64,
        result: Result<Prepared, Error>,
    },
    Submitted {
        id: String,
        submission: String,
        result: Result<Submission, Error>,
        sent: bool,
    },
    Cancelled {
        cancel: Cancel,
        paused: Option<u64>,
        id: String,
        submission: Option<String>,
        result: Result<Value, Error>,
    },
    Removed {
        id: String,
        method: &'static str,
        reply: Responder,
        result: Result<Value, Error>,
    },
    Configured {
        id: String,
        reply: Responder,
        mode: bool,
        cursor: Option<ConfigCursor>,
        result: Result<crate::config::UpdatedConfig, Error>,
        refreshed: Option<Refreshed>,
    },
    Answer {
        stop: CancellationToken,
        key: String,
        method: &'static str,
        args: Option<Value>,
    },
    AnswerResult {
        stop: CancellationToken,
        key: String,
        result: Result<Value, Error>,
    },
    Usage {
        id: String,
        branch: String,
        token: u64,
        result: Result<Value, Error>,
    },
    Goal(String, u64, Responder, Result<GoalRead, Error>),
    GoalRefresh(String, u64, Result<GoalRunRead, Error>),
    GoalTurn(String, u64, goal::Observation),
    RateLimits {
        reply: Option<Responder>,
        result: Result<crate::lody::Snapshot, Error>,
    },
    Command {
        id: String,
        command_id: uuid::Uuid,
        result: Result<Option<String>, Error>,
    },
    Recovered {
        id: String,
        result: Result<Box<RecoveredSession>, Error>,
    },
    Listed {
        reply: Responder,
        result: Result<Vec<SessionInfo>, Error>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Created {
    session_id: String,
    sequence: Option<u64>,
}

pub(crate) enum Submission {
    Input(String),
    Goal(u64),
}
#[derive(Deserialize)]
pub(crate) struct Submitted {
    event: Event,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionInfo {
    agent_id: Option<String>,
    parent_session_id: Option<String>,
    session_id: String,
    cwd: String,
    title: Option<String>,
    updated_at: Option<u64>,
    archived_at: Option<u64>,
    branches: Option<BranchSummary>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BranchSummary {
    default_branch_id: String,
}

#[derive(serde::Serialize)]
pub(crate) struct HistoryPage {
    through: u64,
    before: Option<u64>,
    complete: bool,
}

const RETRY: std::time::Duration = std::time::Duration::from_millis(250);

const V2_REQUIRED_FEATURES: &[&str] = &[
    "session.create",
    "session.history",
    "session.attach.expectedCwd",
    "session.turn.get",
    "session.history.latestTurn",
    "session.input.acrossBranches",
    "session.stop.turnId",
    "session.stop.submissionId",
    dim_agent_types::APPROVAL_TURN_FEATURE,
    dim_agent_types::TOOL_LIVE_FEATURE,
    "session.submit.requireDefault",
    "session.branches",
];

pub(crate) struct RecoveredSession {
    prepared: Prepared,
    input: Option<String>,
    prompt_turn: Option<TurnRead>,
    goal_inputs: Vec<(String, String, TurnRead)>,
}

pub(crate) struct SegmentHistory {
    offset: u64,
    branch: String,
    events: Vec<Event>,
    inputs: HashMap<String, UserInput>,
}

pub(crate) struct Prepared {
    directory: Option<dim_client::wire::BranchDirectory>,
    goal: Option<GoalRead>,
    branch: String,
    grantable: bool,
    history: Vec<SegmentHistory>,
    chain: Chain,
    child_low: Option<u64>,
    before: Option<u64>,
    through: u64,
    config: Config,
    title: Option<String>,
    title_revision: u64,
    title_source: Option<String>,
    questions: Vec<PendingQuestions>,
    question_live: Vec<dim_agent_types::ToolLiveSnapshot>,
    tasks: Vec<dim_agent_types::PendingExec>,
    delegations: Vec<dim_agent_types::PendingDelegation>,
    inputs: Vec<dim_agent_types::PendingInput>,
    turn: Option<TurnBoundary>,
    output: Option<dim_agent_types::ActiveOutput>,
    model_through: u64,
    agent_id: Option<String>,
}

impl Prepared {
    fn continues(&self, previous: &Session) -> bool {
        previous.projection.branch == self.branch
            && previous
                .chain
                .as_ref()
                .is_some_and(|loaded| loaded.0.chain == self.chain)
            && self
                .child_low
                .is_none_or(|low| low <= previous.projection.through + 1)
    }

    fn cursor_through(&self) -> u64 {
        self.chain.offset(self.chain.current()) + self.through
    }
}

fn delivered(previous: Option<&Session>, prepared: &Prepared, replay: bool) -> Option<u64> {
    if replay {
        return prepared.before;
    }
    let current = prepared.chain.current();
    if let Some(previous) = previous.filter(|previous| prepared.continues(previous)) {
        return previous.before;
    }
    prepared.chain.encode(current, prepared.child_low)
}

pub(crate) struct LoadedHistory {
    chain: Chain,
    before: Option<u64>,
    through: u64,
}

pub(crate) struct HistoryRead {
    updates: Vec<(ToolSource, acp::SessionUpdate)>,
    through: u64,
    before: Option<u64>,
    complete: bool,
}

struct PageContext<'a> {
    rpc: &'a Rpc,
    session: &'a str,
    mode: DisplayMode,
    display: bool,
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
struct Ancestor {
    #[serde(rename = "branchId")]
    branch: String,
    #[serde(rename = "through")]
    cut: u64,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Chain {
    branch: String,
    ancestors: Vec<Ancestor>,
    reaches_root: bool,
}

impl Chain {
    fn new(directory: Option<&dim_client::wire::BranchDirectory>, branch: &str) -> Self {
        let mut chain = Self {
            branch: branch.to_owned(),
            ancestors: Vec::new(),
            reaches_root: branch == ROOT_BRANCH_ID,
        };
        let Some(directory) = directory.filter(|_| branch != ROOT_BRANCH_ID) else {
            return chain;
        };
        let (segments, reaches_root) = ancestor_segments(directory, branch);
        let mut total = 0u64;
        for spec in segments.into_iter().rev() {
            let Some(next) = total
                .checked_add(spec.cut)
                .filter(|next| *next <= dim_agent_types::JS_MAX_SAFE_INTEGER)
            else {
                return Self {
                    branch: branch.to_owned(),
                    ancestors: Vec::new(),
                    reaches_root: false,
                };
            };
            total = next;
            chain.ancestors.push(Ancestor {
                branch: spec.branch_id,
                cut: spec.cut,
            });
        }
        chain.reaches_root = reaches_root;
        chain
    }

    fn current(&self) -> usize {
        self.ancestors.len()
    }

    fn branch(&self, index: usize) -> &str {
        self.ancestors
            .get(index)
            .map_or(self.branch.as_str(), |ancestor| ancestor.branch.as_str())
    }

    fn cut(&self, index: usize) -> Option<u64> {
        self.ancestors.get(index).map(|ancestor| ancestor.cut)
    }

    fn offset(&self, len: usize) -> u64 {
        self.ancestors[..len]
            .iter()
            .map(|ancestor| ancestor.cut)
            .sum()
    }

    fn locate(&self, top: u64) -> Option<(usize, u64)> {
        let mut offset = 0;
        for (index, ancestor) in self.ancestors.iter().enumerate() {
            if top <= offset + ancestor.cut {
                return Some((index, top - offset));
            }
            offset += ancestor.cut;
        }
        (top > offset).then_some((self.current(), top - offset))
    }

    fn window(&self, before: Option<u64>, through: Option<u64>) -> Result<(usize, Window), Error> {
        if self.branch == ROOT_BRANCH_ID {
            return Ok((self.current(), Window::page(before, through)));
        }
        let current = self.current();
        let (index, local_top) = match before {
            Some(before) => {
                let top = before
                    .checked_sub(1)
                    .filter(|top| *top > 0)
                    .ok_or_else(invalid_cursor)?;
                self.locate(top).ok_or_else(invalid_cursor)?
            }
            None => (current, 0),
        };
        let offset = self.offset(index);
        let cut = self.cut(index);
        if let (Some(before), Some(through)) = (before, through)
            && before > through.saturating_add(1)
        {
            return Err(invalid_cursor());
        }
        let window = match cut {
            Some(cut) if local_top == cut => Window::through(cut),
            Some(cut) => Window::earlier(local_top + 1, cut),
            None => {
                let local = match through {
                    Some(through) => Some(
                        through
                            .checked_sub(offset)
                            .filter(|local| *local > 0)
                            .ok_or_else(invalid_cursor)?,
                    ),
                    None => None,
                };
                match local {
                    Some(local) if local_top == local => Window::through(local),
                    _ => Window::page(before.map(|_| local_top + 1), local),
                }
            }
        };
        Ok((index, window))
    }

    fn encode(&self, index: usize, before: Option<u64>) -> Option<u64> {
        let offset = self.offset(index);
        match before {
            Some(before) => offset.checked_add(before),
            None if offset > 0 => offset.checked_add(1),
            None => None,
        }
    }
}
struct Waiter {
    reply: Responder,
    kind: Preparation,
}
#[derive(Clone, Copy)]
enum Preparation {
    New,
    Load,
    Resume,
}
struct LiveReads {
    incoming: mpsc::Sender<Incoming>,
    generation: u64,
    token: u64,
}

#[derive(Clone, Copy)]
struct HistoryCapabilities {
    goals: bool,
    form: bool,
}

type Setup = (
    Option<SessionConfigExpectation>,
    Option<String>,
    Vec<PathBuf>,
    Rpc,
);
struct Loading {
    rpc: Rpc,
    roots: Vec<PathBuf>,
    system_prompt: Option<String>,
    preparation: u64,
    mcp_added: bool,
    cwd: String,
    expected_config: Option<SessionConfigExpectation>,
    waiters: Vec<Waiter>,
    buffered: Vec<(String, Value)>,
    live: prompts::Live,
    previous: Option<Box<Session>>,
}
type PromptResult = Result<acp::PromptResponse, Error>;
#[derive(Default)]
pub(crate) struct Mutation {
    sent: OnceLock<bool>,
    known: OnceLock<bool>,
}

impl Mutation {
    async fn dispatch<T>(
        &self,
        write: impl Future<Output = Result<T, Error>>,
        rejected: fn(&Error) -> bool,
    ) -> Result<T, Error> {
        self.sent
            .set(true)
            .map_err(|_| Error::request_cancelled())?;
        let result = write.await;
        self.known
            .set(match &result {
                Ok(_) => true,
                Err(error) => rejected(error),
            })
            .unwrap();
        result
    }

    pub(crate) async fn change<T>(
        &self,
        write: impl Future<Output = Result<T, Error>>,
    ) -> Result<T, Error> {
        self.dispatch(write, |error| {
            submission_rejected(error)
                || error.data.as_ref().is_some_and(|data| {
                    data["nativeAppError"].as_str().is_some_and(|code| {
                        !matches!(code, "operation_interrupted" | "publication_unknown")
                    })
                })
        })
        .await
    }

    fn outcome_known(&self) -> bool {
        self.known.get() == Some(&true)
    }
}

fn command_unknown() -> Error {
    Error::new(
        -32001,
        "Cannot archive Session while a command's outcome is unknown",
    )
}

#[derive(Clone, Default)]
struct Admission {
    write: Arc<Mutation>,
    finished: CancellationToken,
}

impl Admission {
    fn invalidate_or_wait(&self) -> Option<Self> {
        self.write.sent.get_or_init(|| false).then(|| self.clone())
    }
}

struct Prompt {
    generation: u64,
    goal: Option<goal::Run>,
    reply: Responder,
    submission: String,
    input: Option<String>,
    input_state: goal::Input,
    turn: Option<String>,
    cancelled: bool,
    cancelling: bool,
    stopped: bool,
    recovered: bool,
    terminal: Option<PromptResult>,
    uploading: CancellationToken,
    admission: Admission,
    cancel_uncertain: bool,
    applied: HashMap<String, goal::Input>,
    consumed: HashMap<String, String>,
    ended: HashMap<String, EndedTurn>,
    deleted: HashMap<String, Option<String>>,
    model: LastModel,
}
struct EndedTurn {
    outcome: TurnOutcome,
    failure: Option<FailureReason>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum FailureReason {
    RateLimit,
    AuthRejected,
}
#[derive(Default)]
struct LastModel {
    turn: Option<String>,
    error: Option<String>,
    failure: Option<FailureReason>,
}
impl LastModel {
    fn event(&mut self, content: &EventContent, turn: Option<&str>) {
        let (turn_id, failure) = match content {
            EventContent::ModelStart(data) => (Some(data.turn_id.clone()), None),
            EventContent::ModelEnd(data) => {
                (Some(data.turn_id.clone()), model_failure(&data.outcome))
            }
            _ => return,
        };
        if turn.is_some_and(|turn| Some(turn) != turn_id.as_deref()) {
            return;
        }
        self.turn = turn_id;
        self.error = failure.map(|(error, _)| error.to_owned());
        self.failure = failure.map(|(_, reason)| reason);
    }
    fn failure(&self, turn: &str, outcome: &TurnOutcome) -> Option<FailureReason> {
        let TurnOutcome::Failed { error } = outcome else {
            return None;
        };
        self.failure.filter(|_| {
            self.turn.as_deref() == Some(turn) && self.error.as_deref() == Some(error.as_str())
        })
    }
}
fn model_failure(outcome: &ModelOutputOutcome) -> Option<(&str, FailureReason)> {
    let ModelOutputOutcome::Failed { error, failure, .. } = outcome else {
        return None;
    };
    let failure = failure.as_deref()?;
    let reason = match failure.kind {
        ModelFailureKind::RateLimited => FailureReason::RateLimit,
        ModelFailureKind::AuthRejected => FailureReason::AuthRejected,
        _ => return None,
    };
    Some((error.as_str(), reason))
}
impl Prompt {
    fn tracks_goal_run(&self, rpc: &Rpc) -> bool {
        self.goal.as_ref().is_some_and(|run| run.driving) && rpc.supports("session.goal.get.run")
    }

    fn goal_lookup(&self, rpc: &Rpc) -> Option<u64> {
        self.goal
            .as_ref()?
            .sequence
            .filter(|_| self.tracks_goal_run(rpc))
    }

    fn accepted(&mut self, mut input: String, projection: &mut Projection) -> Option<PromptResult> {
        while let Some(replacement) = self.deleted.remove(&input) {
            let Some(next) = replacement else {
                return Some(Ok(cancelled_prompt(false)));
            };
            input = next;
        }
        self.deleted.clear();
        if self.input.as_ref() != Some(&input) {
            self.turn = self.consumed.remove(&input);
            self.input_state = if self.turn.is_some() {
                goal::Input::Consumed
            } else {
                self.applied.remove(&input).unwrap_or(goal::Input::Queued)
            };
        }
        if self.turn.is_none() {
            projection.silent_inputs.insert(input.clone());
        }
        self.input = Some(input);
        self.applied.clear();
        self.consumed.clear();
        let ended = self.turn.as_ref().and_then(|turn| self.ended.remove(turn));
        self.ended.clear();
        ended.map(|ended| prompt_outcome(self.cancelled, &ended.outcome, ended.failure))
    }

    fn cancel(&mut self, turn: Option<&str>) -> Option<Cancel> {
        let id = self.input.as_ref()?;
        if self.stopped {
            return None;
        }
        let starting = self.input_state == goal::Input::StartingTurn;
        if goal::stops_turn(self.turn.as_deref(), turn, starting) {
            self.stopped = true;
            return Some(Cancel::StopBranch);
        }
        match self.input_state {
            goal::Input::Queued => {
                self.input_state = goal::Input::Withdrawing;
                Some(Cancel::Withdraw(id.clone()))
            }
            goal::Input::Withdrawing => self.recovered.then_some(Cancel::Finish(true)),
            goal::Input::AppliedDuringTurn
            | goal::Input::Interrupting
            | goal::Input::Interrupted
            | goal::Input::InterruptedStart
            | goal::Input::StartingTurn
            | goal::Input::Consumed => Some(Cancel::Finish(true)),
        }
    }
}
fn prompt_outcome(
    cancelled: bool,
    outcome: &TurnOutcome,
    failure: Option<FailureReason>,
) -> PromptResult {
    if cancelled {
        return Ok(acp::PromptResponse::new(acp::StopReason::Cancelled));
    }
    match outcome {
        TurnOutcome::Completed { reason } if reason == "output_limit" => {
            Ok(acp::PromptResponse::new(acp::StopReason::MaxTokens))
        }
        TurnOutcome::Completed { .. } => Ok(acp::PromptResponse::new(acp::StopReason::EndTurn)),
        TurnOutcome::Cancelled { .. } => Ok(acp::PromptResponse::new(acp::StopReason::Cancelled)),
        TurnOutcome::Failed { error } => {
            let data = match failure {
                Some(FailureReason::RateLimit) => {
                    json!({"code":"turn_failed","errorKind":"rate_limit"})
                }
                None | Some(FailureReason::AuthRejected) => json!({"code":"turn_failed"}),
            };
            Err(Error::new(-32001, error.clone()).data(data))
        }
    }
}

fn cancelled_prompt(unconfirmed: bool) -> acp::PromptResponse {
    let response = acp::PromptResponse::new(acp::StopReason::Cancelled);
    if unconfirmed {
        let mut meta = acp::Meta::new();
        let mut dim = serde_json::Map::new();
        dim.insert("nativeCancellation".into(), json!("unconfirmed"));
        meta.insert("dim".into(), Value::Object(dim));
        response.meta(meta)
    } else {
        response
    }
}

fn submission_rejected(error: &Error) -> bool {
    error.data.as_ref().is_some_and(|data| {
        data["code"] == "request_too_large"
            || matches!(
                data["nativeAppError"].as_str(),
                Some(
                    "invalid_params"
                        | "session_invalid_input"
                        | "session_closed"
                        | "session_build_failed"
                        | "service_reloading"
                        | "unknown_method"
                        | "input_blocked"
                )
            )
    })
}

fn submission_unknown(session: &str, submission: &str) -> Error {
    Error::new(
        -32001,
        "Submission outcome is unknown; load this Session before sending again",
    )
    .data(json!({"code":"submission_unknown","sessionId":session,"submissionId":submission}))
}

struct Interaction {
    session: String,
    token: ClientRequest,
    branch: String,
    member: Option<MemberInteraction>,
    approval: Option<crate::interaction::Approval>,
    reopen: bool,
    question: Option<(String, String)>,
}
impl Interaction {
    fn foreground(&self, id: &str, branch: &str, turn: &str) -> bool {
        self.session == id
            && self.branch == branch
            && self
                .approval
                .as_ref()
                .and_then(|approval| approval.source.as_ref())
                .is_none_or(|source| source.turn_id() == Some(turn))
    }
}

struct MemberInteraction {
    branch: String,
    route: String,
    request: String,
}
struct Command {
    admission: Admission,
    id: uuid::Uuid,
    reply: Responder,
    compact: bool,
    cancelled: CancellationToken,
}
#[derive(Default)]
struct RateLimits {
    scheduled: bool,
    again: bool,
}
#[derive(PartialEq)]
enum Removal {
    Requested,
    Closed,
}

#[derive(Default)]
struct Session {
    followers: Option<HashMap<String, resume::Follower>>,
    v2: prompts::State,
    turn_ids: bool,
    suggestion: suggestion::State,
    goal: goal::State,
    cwd: String,
    grantable: bool,
    projection: Projection,
    prompt: Option<Prompt>,
    command: Option<Command>,
    config: Config,
    agent_id: Option<String>,
    configuring: bool,
    config_delivery: resume::ConfigDelivery,
    images: resume::Images,
    policy_revision: u64,
    model_through: u64,
    questions: dim_client::question::Pending,
    question_through: HashMap<String, u64>,
    usage_pending: Option<u64>,
    usage_again: bool,
    client_has_usage: bool,
    usage_scope: Option<crate::lody::UsageScope>,
    title_revision: Option<u64>,
    subagents: crate::lody::Subagents,
    stopping: bool,
    removal: Option<Removal>,
    archive_check: Option<u64>,
    pending_remove: Option<(&'static str, Responder)>,
    recovery: Option<Vec<(String, Value)>>,
    chain: Option<(Arc<LoadedHistory>, ShownTools)>,
    before: Option<u64>,
}
impl Session {
    fn config_reply_v2(&mut self) -> Vec<v2::SessionConfigOption> {
        self.v2.config_options = self.config.v2_options();
        self.v2.config_options.clone()
    }

    fn cancel_pending(&mut self, reason: Option<String>) -> Result<(), Error> {
        if let Some(command) = self.command.take() {
            command.cancelled.cancel();
            command
                .reply
                .respond(acp::PromptResponse::new(acp::StopReason::Cancelled))?;
        }
        if let Some(prompt) = self.prompt.take() {
            if !prompt.cancelled
                && let Some(reason) = reason
            {
                prompt.reply.respond_with_error(
                    Error::new(-32001, reason).data(json!({"code":"session_closed"})),
                )?;
            } else {
                prompt
                    .reply
                    .respond(acp::PromptResponse::new(acp::StopReason::Cancelled))?;
            }
        }
        Ok(())
    }
}

enum Slot {
    Loading(Box<Loading>),
    Ready(Box<Session>),
}

impl Slot {
    fn needs_cancellation(&self) -> bool {
        matches!(self, Self::Ready(session) if session.prompt.as_ref()
            .is_some_and(|p| p.cancelled && !p.cancel_uncertain))
    }
}

#[derive(PartialEq)]
enum CloseStage {
    Waiting,
    Sent,
    Acknowledged,
}
struct Closing {
    deadline: tokio::time::Instant,
    method: &'static str,
    replies: Vec<Responder>,
    stage: CloseStage,
    queued: Option<(resume::Request, Responder, tokio::time::Instant)>,
    stop: tokio_util::sync::DropGuard,
}

pub(crate) struct Gateway {
    closing: HashMap<String, Closing>,
    resumes: HashMap<String, resume::Pending>,
    history_reads: HashMap<String, crate::outbox::Stream>,
    rpc: Rpc,
    cx: ConnectionTo<Client>,
    protocol: ProtocolVersion,
    incoming: mpsc::Sender<Incoming>,
    tasks: TaskTracker,
    stop: CancellationToken,
    work_stop: CancellationToken,
    agent_id: Option<String>,
    version: String,
    initialized: bool,
    initializing: bool,
    provider_routes_used: bool,
    pending_provider_routes: usize,
    provider_route_admission: Arc<RwLock<()>>,
    creating: usize,
    sessions: HashMap<String, Slot>,
    interactions: HashMap<String, Interaction>,
    refused: HashMap<String, (String, String)>,
    replaying_notices: bool,
    form: bool,
    login: Option<crate::auth::Login>,
    auth_methods: Vec<crate::auth::Method>,
    authenticating: std::collections::HashSet<String>,
    declarations: crate::lody::Declarations,
    compaction_updates: bool,
    rate_limits: RateLimits,
    rate_limits_read: Arc<tokio::sync::Mutex<()>>,
    recovering: bool,
    restart_pending: bool,
    recovering_sessions: usize,
    outbox: Outbox,
    next_preparation: u64,
    mcp: crate::mcp::Bindings,
}

fn busy() -> Error {
    Error::new(-32001, "Session or gateway is busy").data(json!({"code":"session_busy"}))
}
pub(crate) fn params<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, Error> {
    serde_json::from_value(value).map_err(|_| Error::invalid_params())
}

fn history(through: u64, before: Option<u64>, complete: bool, replace: bool) -> acp::Meta {
    let mut history = serde_json::Map::new();
    history.insert("through".into(), json!(through));
    history.insert(
        "before".into(),
        before.map_or(Value::Null, |before| json!(before)),
    );
    history.insert("complete".into(), json!(before.is_none() && complete));
    if replace {
        history.insert("replace".into(), json!(true));
    }
    let mut meta = acp::Meta::new();
    meta.insert("dim/history".into(), Value::Object(history));
    meta
}

#[derive(Clone, Copy)]
struct ReplayReader<'a> {
    rpc: &'a Rpc,
    static_read: Option<(u64, &'a crate::outbox::Stream)>,
}

impl ReplayReader<'_> {
    async fn read<T: serde::de::DeserializeOwned>(
        &self,
        method: &'static str,
        params: Value,
    ) -> Result<T, Error> {
        match self.static_read {
            Some((_, stream)) if !stream.pending() => Err(Error::request_cancelled()),
            Some((generation, _)) => {
                decode_native(resume::step(self.rpc.call_at(generation, method, params)).await?)
            }
            None => self.rpc.typed(method, params).await,
        }
    }

    fn blocks(update: &mut acp::SessionUpdate) -> impl Iterator<Item = &mut acp::ContentBlock> {
        use acp::SessionUpdate::*;
        let (chunk, content) = match update {
            UserMessageChunk(chunk) | AgentMessageChunk(chunk) | AgentThoughtChunk(chunk) => {
                (Some(&mut chunk.content), None)
            }
            ToolCall(call) => (None, Some(&mut call.content)),
            ToolCallUpdate(call) => (None, call.fields.content.as_mut()),
            _ => (None, None),
        };
        chunk
            .into_iter()
            .chain(content.into_iter().flatten().filter_map(|item| match item {
                acp::ToolCallContent::Content(block) => Some(&mut block.content),
                _ => None,
            }))
    }

    async fn attach_update(
        &self,
        id: &str,
        mut update: acp::SessionUpdate,
    ) -> Result<acp::SessionUpdate, Error> {
        let mut remaining = None;
        if self.static_read.is_some()
            && Self::blocks(&mut update).any(|b| matches!(b, acp::ContentBlock::Image(_)))
        {
            let mut empty = update.clone();
            for block in Self::blocks(&mut empty) {
                if let acp::ContentBlock::Image(image) = block {
                    Self::take_file(image);
                }
            }
            let size = resume::update_size(&crate::projection::notification(id, empty))?;
            remaining = Some(crate::FRAME_LIMIT - size);
        }
        for block in Self::blocks(&mut update) {
            let acp::ContentBlock::Image(image) = block else {
                continue;
            };
            let Some(file_id) = Self::take_file(image) else {
                continue;
            };
            match self.read_image(id, &file_id, remaining).await {
                Ok(Some(data)) => {
                    if let Some(room) = &mut remaining {
                        *room -= data.len();
                    }
                    image.data = data;
                }
                Err(error) if self.static_read.is_some() || !is_native_error(&error) => {
                    return Err(error);
                }
                _ => {
                    let omitted = acp::ContentBlock::Text(acp::TextContent::new(UNAVAILABLE_IMAGE));
                    if let Some(room) = &mut remaining {
                        *room = (*room + resume::size(block)?)
                            .checked_sub(resume::size(&omitted)?)
                            .ok_or_else(resume::oversized_update)?;
                    }
                    *block = omitted;
                }
            }
        }
        Ok(update)
    }

    async fn data(&self, id: &str, file: &str) -> Result<Option<String>, Error> {
        self.read_image(id, file, None).await
    }

    async fn read_image(
        &self,
        id: &str,
        file: &str,
        remaining: Option<usize>,
    ) -> Result<Option<String>, Error> {
        match image_data(*self, id, file, remaining).await {
            Err(error)
                if self.static_read.is_some()
                    && error
                        .data
                        .as_ref()
                        .is_some_and(|d| d["nativeAppError"] == "session_closed") =>
            {
                static_history::page(*self, id, ROOT_BRANCH_ID, 0, 0, None).await?;
                Ok(None)
            }
            result => result.map(Some),
        }
    }

    fn take_file(image: &mut acp::ImageContent) -> Option<String> {
        let meta = image.meta.as_mut()?;
        let Value::String(file) = meta.remove("fileId")? else {
            return None;
        };
        if meta.is_empty() {
            image.meta = None;
        }
        Some(file)
    }
}

const UNAVAILABLE_IMAGE: &str = "[Image omitted: the stored file could not be read.]";

async fn image_data(
    files: ReplayReader<'_>,
    id: &str,
    file_id: &str,
    remaining: Option<usize>,
) -> Result<String, Error> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Read<'a> {
        session_id: &'a str,
        file_id: &'a str,
        offset: usize,
    }
    use base64::{Engine, engine::general_purpose::STANDARD};
    #[derive(Deserialize)]
    struct Chunk {
        data: String,
        eof: bool,
    }
    let mut bytes = Vec::new();
    loop {
        let chunk: Chunk = files
            .read(
                "attachment.read",
                encode_native(Read {
                    session_id: id,
                    file_id,
                    offset: bytes.len(),
                })?,
            )
            .await?;
        if chunk.eof {
            break;
        }
        let decoded = STANDARD
            .decode(chunk.data)
            .map_err(|_| Error::internal_error())?;
        if remaining.is_some_and(|room| (bytes.len() + decoded.len()).div_ceil(3) * 4 > room) {
            return Err(resume::oversized_update());
        }
        bytes.extend(decoded);
        if bytes.len() > 16 * 1024 * 1024 {
            return Err(Error::internal_error());
        }
    }
    Ok(STANDARD.encode(bytes))
}

fn is_native_error(error: &Error) -> bool {
    error
        .data
        .as_ref()
        .is_some_and(|data| data["code"] == "native_error")
}

fn context_not_configured(error: &Error) -> bool {
    error
        .data
        .as_ref()
        .is_some_and(|data| data["nativeAppError"] == "context_not_configured")
}

fn usage_totals(value: Value) -> Result<Option<(u64, u64)>, Error> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Usage {
        estimated_input_tokens: f64,
        context_window: f64,
    }
    let usage: Usage = decode_native(value)?;
    Ok((usage.estimated_input_tokens.is_finite()
        && usage.estimated_input_tokens >= 0.0
        && usage.context_window.is_finite()
        && usage.context_window > 0.0)
        .then(|| {
            (
                usage.estimated_input_tokens.ceil() as u64,
                usage.context_window.floor() as u64,
            )
        }))
}

async fn canonical(path: &Path) -> Result<String, Error> {
    tokio::fs::canonicalize(path)
        .await
        .map_err(|_| Error::invalid_params())?
        .into_os_string()
        .into_string()
        .map_err(|_| Error::invalid_params())
}

enum DirectoryNotice {
    Requested,
    Lost,
}

const SET_ROOTS: &str = "session.additional_directories.set";
const DIRECTORIES: &str = "session.additionalDirectories";

impl LiveReads {
    async fn check_setup(&self, session_id: &str, changing_prompt: bool) -> Result<(), Error> {
        let (ack, received) = tokio::sync::oneshot::channel();
        let work = Work::CheckSetup {
            id: session_id.to_owned(),
            token: self.token,
            changing_prompt,
            ack,
        };
        self.incoming
            .send(Incoming::Work(self.generation, Box::new(work)))
            .await
            .map_err(|_| rpc::unavailable())?;
        received.await.map_err(|_| rpc::unavailable())?
    }
}

async fn set_roots(rpc: &Rpc, session_id: &str, directories: &[PathBuf]) -> Result<(), Error> {
    if !rpc.supports(DIRECTORIES) {
        return Ok(());
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Replace<'a> {
        session_id: &'a str,
        directories: &'a [PathBuf],
    }
    rpc.call(
        SET_ROOTS,
        encode_native(Replace {
            session_id,
            directories,
        })?,
    )
    .await
    .map(drop)
}

fn v2_roots(paths: Vec<v2::AbsolutePath>) -> Vec<PathBuf> {
    paths.into_iter().map(|path| path.0).collect()
}

async fn check_roots(roots: &[impl AsRef<Path>]) -> Result<(), Error> {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        for root in roots {
            let root = root.as_ref();
            if !root.is_absolute() || !tokio::fs::metadata(root).await.is_ok_and(|m| m.is_dir()) {
                return Err(Error::invalid_params());
            }
        }
        Ok(())
    })
    .await
    .map_err(|_| Error::new(-32001, "Additional directory did not respond. Try again."))?
}

fn provider_changed(before: Option<&str>, after: &Config) -> bool {
    before != after.model.as_ref().map(|model| model.provider_id.as_str())
}

fn replace_config(session: &mut Session, config: Config) -> bool {
    let before = session
        .config
        .model
        .as_ref()
        .map(|model| model.provider_id.clone());
    session.config = config;
    provider_changed(before.as_deref(), &session.config)
}

impl Gateway {
    fn managed(&self) -> Vec<String> {
        self.auth_methods
            .iter()
            .map(|m| m.provider.clone())
            .collect()
    }

    fn supports_directories(&self, rpc: &Rpc) -> bool {
        rpc.supports(DIRECTORIES)
            && !self
                .agent_id
                .as_deref()
                .is_some_and(|id| id.starts_with("external:"))
    }

    fn establishment(
        &self,
        rpc: &Rpc,
        cwd: &Path,
        roots: &[impl AsRef<Path>],
    ) -> Result<(), Error> {
        if !cwd.is_absolute() {
            return Err(Error::invalid_params());
        }
        if !roots.is_empty() && !self.supports_directories(rpc) {
            return Err(
                Error::new(-32602, "Additional workspace directories are unsupported")
                    .data(json!({"code":"unsupported_additional_directories"})),
            );
        }
        Ok(())
    }

    fn options_supported(&self) -> bool {
        self.rpc.supports("session.model.preview")
            && (Config::mode_supported(&self.rpc) || Config::catalog_supported(&self.rpc))
    }

    fn initialize_v2(&mut self, session_title: bool) -> v2::InitializeResponse {
        let rpc = &self.rpc;
        let mcp = self.mcp.supported().then(|| {
            v2::McpCapabilities::new()
                .stdio(
                    rpc.supports("mcp.temporary.stdio")
                        .then(v2::McpStdioCapabilities::new),
                )
                .http(v2::McpHttpCapabilities::new())
        });
        let mut session = v2::SessionCapabilities::new().mcp(mcp).prompt(
            v2::PromptCapabilities::new()
                .image(v2::PromptImageCapabilities::new())
                .embedded_context(v2::PromptEmbeddedContextCapabilities::new()),
        );
        self.outbox.additional_directories = self.supports_directories(rpc);
        session.additional_directories = self
            .outbox
            .additional_directories
            .then(v2::SessionAdditionalDirectoriesCapabilities::new);
        session.system_prompt =
            system_prompt::supported(rpc).then(v2::SessionSystemPromptCapabilities::new);
        session.options = self
            .options_supported()
            .then(v2::SessionOptionsCapabilities::new);
        session.title = rpc
            .supports("session.rename")
            .then(v2::SessionTitleCapabilities::new);
        session.archive = self
            .rpc
            .archive_supported()
            .then(v2::SessionArchiveCapabilities::new);
        session.delete = rpc
            .supports("session.delete")
            .then(v2::SessionDeleteCapabilities::new);
        let fork = rpc.supports("session.fork") && rpc.supports("session.turn.get");
        session.fork = fork.then(v2::SessionForkCapabilities::new);
        v2::InitializeResponse::new(
            self.protocol,
            v2::Implementation::new("dimcode", &self.version),
        )
        .auth_methods(
            self.auth_methods
                .iter()
                .map(crate::auth::Method::v2_value)
                .collect(),
        )
        .capabilities(
            v2::AgentCapabilities::new()
                .meta(crate::lody::capabilities_v2(
                    fork,
                    &self.declarations,
                    session_title,
                    self.rate_limits_supported(),
                    self.goals(),
                ))
                .session(session)
                .providers(crate::providers::supported(rpc).then(v2::ProvidersCapabilities::new)),
        )
    }

    fn missing(&self, id: String) -> Error {
        if self.protocol == ProtocolVersion::V2 {
            v2::Error::session_not_found(id).into()
        } else {
            crate::protocol::session_not_found(id)
        }
    }

    fn capabilities(&self, session_title: bool) -> acp::AgentCapabilities {
        let fork = self.rpc.supports("session.fork") && self.rpc.supports("session.turn.get");
        acp::AgentCapabilities::new()
            .load_session(true)
            .prompt_capabilities(
                acp::PromptCapabilities::new()
                    .image(true)
                    .embedded_context(true),
            )
            .session_capabilities(
                acp::SessionCapabilities::new()
                    .additional_directories(
                        self.supports_directories(&self.rpc)
                            .then(acp::SessionAdditionalDirectoriesCapabilities::new),
                    )
                    .system_prompt(
                        system_prompt::supported(&self.rpc)
                            .then(acp::SessionSystemPromptCapabilities::new),
                    )
                    .resume(acp::SessionResumeCapabilities::default())
                    .list(acp::SessionListCapabilities::default())
                    .close(acp::SessionCloseCapabilities::default())
                    .fork(fork.then(acp::SessionForkCapabilities::default))
                    .archive(
                        self.rpc
                            .archive_supported()
                            .then(acp::SessionArchiveCapabilities::new),
                    )
                    .delete(
                        self.rpc
                            .supports("session.delete")
                            .then(acp::SessionDeleteCapabilities::default),
                    ),
            )
            .mcp_capabilities(
                acp::McpCapabilities::new()
                    .http(self.mcp.supported())
                    .sse(self.mcp.supported()),
            )
            .providers(crate::providers::supported(&self.rpc).then(acp::ProvidersCapabilities::new))
            .meta(crate::protocol::lody(crate::lody::capabilities(
                fork,
                &self.declarations,
                session_title,
                self.rate_limits_supported(),
                self.goals(),
            )))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "one parameter per handle the gateway is composed from"
    )]
    pub(crate) fn new(
        rpc: Rpc,
        cx: ConnectionTo<Client>,
        protocol: ProtocolVersion,
        incoming: mpsc::Sender<Incoming>,
        tasks: TaskTracker,
        stop: CancellationToken,
        work_stop: CancellationToken,
        agent_id: Option<String>,
        version: String,
        login: Option<crate::auth::Login>,
        outbox: Outbox,
        mcp: crate::mcp::Bindings,
    ) -> Self {
        Self {
            rpc,
            cx,
            protocol,
            incoming,
            tasks,
            stop,
            work_stop,
            agent_id,
            version,
            closing: HashMap::new(),
            resumes: HashMap::new(),
            history_reads: HashMap::new(),
            initialized: false,
            provider_routes_used: false,
            pending_provider_routes: 0,
            provider_route_admission: Arc::new(RwLock::new(())),
            initializing: false,
            creating: 0,
            sessions: HashMap::new(),
            interactions: HashMap::new(),
            refused: HashMap::new(),
            replaying_notices: false,
            form: false,
            login,
            auth_methods: Vec::new(),
            authenticating: std::collections::HashSet::new(),
            declarations: crate::lody::Declarations::default(),
            compaction_updates: false,
            rate_limits: RateLimits::default(),
            rate_limits_read: Arc::new(tokio::sync::Mutex::new(())),
            recovering: false,
            restart_pending: false,
            recovering_sessions: 0,
            outbox,
            next_preparation: 0,
            mcp,
        }
    }

    fn live_reads(&self, token: u64) -> LiveReads {
        LiveReads {
            incoming: self.incoming.clone(),
            generation: self.rpc.generation(),
            token,
        }
    }

    fn spawn(&self, future: impl Future<Output = Work> + Send + 'static) {
        self.spawn_generation(self.rpc.generation(), future);
    }

    fn spawn_generation(
        &self,
        generation: u64,
        future: impl Future<Output = Work> + Send + 'static,
    ) {
        let incoming = self.incoming.clone();
        let stop = self.work_stop.clone();
        self.tasks.spawn(async move {
            tokio::select! {
                () = stop.cancelled() => {},
                result = future => {
                    let work = Incoming::Work(generation, Box::new(result));
                    let _ = incoming.send(work).await;
                }
            }
        });
    }

    fn request_approval(&mut self, approval: crate::interaction::Approval) {
        if let Some(request) = self.prepare_approval(approval) {
            self.spawn(request);
        }
    }

    fn prepare_approval(
        &mut self,
        mut approval: crate::interaction::Approval,
    ) -> Option<impl Future<Output = Work> + use<>> {
        let Some(Slot::Ready(session)) = self.sessions.get_mut(&approval.session_id) else {
            return None;
        };
        if session.removal == Some(Removal::Closed) {
            return None;
        }
        let (cwd, grantable) = (session.cwd.clone(), session.grantable);
        let key = crate::interaction::approval_key(&approval);
        if self.interactions.contains_key(&key) {
            return None;
        }
        if let Some((_, error)) = self.refused.get(&key) {
            approval.retry = Some(error.clone());
        }
        let token = ClientRequest::new(self.work_stop.child_token());
        let member = (approval.call.name == dim_agent_types::MEMBER_APPROVAL_ALLOW)
            .then(|| {
                approval
                    .call
                    .input
                    .get("approvalId")
                    .and_then(Value::as_str)
                    .map(|route| MemberInteraction {
                        branch: approval.branch_id.clone(),
                        route: route.into(),
                        request: approval.request_id.clone(),
                    })
            })
            .flatten();
        let interaction = Interaction {
            session: approval.session_id.clone(),
            branch: approval.branch_id.clone(),
            token: token.clone(),
            member,
            approval: Some(approval.clone()),
            reopen: false,
            question: None,
        };
        let withdraw = self.closing.contains_key(&approval.session_id)
            || session
                .stopping_turns()
                .any(|(branch, turn)| interaction.foreground(&approval.session_id, branch, turn));
        self.interactions.insert(key.clone(), interaction);
        if withdraw {
            token.cancel();
            return None;
        }
        let v2_member = self.protocol == ProtocolVersion::V2
            && approval.call.name == dim_agent_types::MEMBER_APPROVAL_ALLOW;
        if self.protocol == ProtocolVersion::V2 && !v2_member {
            session
                .v2
                .tools
                .approval(&token, &approval, session.turn_ids);
        }
        let (cx, outbox, rpc) = (self.cx.clone(), self.outbox.clone(), self.rpc.clone());
        Some(async move {
            if v2_member {
                let detail = tokio::select! {
                    () = token.stop.cancelled() => return Work::Answer {
                        stop: token.stop.clone(),
                        key,
                        method: "approval.respond",
                        args: None,
                    },
                    detail = crate::interaction::member_approval_detail(&rpc, &approval) => detail,
                };
                if matches!(detail, Ok(dim_agent_types::MemberApprovalDetail::Ended)) {
                    return Work::Answer {
                        stop: token.stop.clone(),
                        key,
                        method: "approval.respond",
                        args: Some(json!({
                            "sessionId": approval.session_id,
                            "branchId": approval.branch_id,
                            "requestId": approval.request_id,
                            "decision": "deny",
                        })),
                    };
                }
                return Work::MemberApprovalDetail(Box::new(MemberApprovalReady {
                    stop: token.stop.clone(),
                    key,
                    approval,
                    detail: detail.map_err(|error| crate::interaction::MemberLookupFailure {
                        error,
                        previous: None,
                    }),
                }));
            }
            Work::Answer {
                stop: token.stop.clone(),
                key,
                method: "approval.respond",
                args: crate::interaction::approval(
                    cx, outbox, &token, approval, cwd, grantable, rpc,
                )
                .await,
            }
        })
    }

    fn dispatch_member_approval(
        &mut self,
        mut ready: Box<MemberApprovalReady>,
    ) -> Result<(), Error> {
        if ready.stop.is_cancelled() {
            return Ok(());
        }
        let Some(interaction) = self.interactions.get(&ready.key) else {
            return Ok(());
        };
        let token = interaction.token.clone();
        if token.stop.is_cancelled() {
            return Ok(());
        }
        let root = ready.approval.session_id.clone();
        if self.closing.contains_key(&root) {
            return Ok(());
        }
        if let Some(pending) = self.resumes.get_mut(&root) {
            pending.hold_member_approval(ready);
            return Ok(());
        }
        let Some(Slot::Ready(session)) = self.sessions.get_mut(&root) else {
            return Ok(());
        };
        if session.removal == Some(Removal::Closed) {
            return Ok(());
        }
        if session.v2.switch_pending || session.v2.switching.is_some() {
            session.v2.hold_switch_member_approval(ready);
            return Ok(());
        }
        let (target_session, include_subject) = match &ready.detail {
            Ok(dim_agent_types::MemberApprovalDetail::Pending { descriptor, .. })
            | Err(crate::interaction::MemberLookupFailure {
                previous: Some(descriptor),
                ..
            }) => {
                let mut sent = Vec::new();
                let before = session.v2.subagents.background();
                let child = session.v2.subagents.ensure_announced(
                    &root,
                    &descriptor.member.session_id,
                    &descriptor.delegation_id,
                    &ready.approval.branch_id,
                    &mut sent,
                );
                session.subagent_background(before, &mut sent);
                for item in sent {
                    session.send_subagent(&self.cx, &self.outbox, &root, item)?;
                }
                (child, false)
            }
            _ => {
                session
                    .v2
                    .tools
                    .approval(&token, &ready.approval, session.turn_ids);
                (root.clone(), true)
            }
        };
        let (cwd, grantable) = (session.cwd.clone(), session.grantable);
        let (cx, outbox, rpc) = (self.cx.clone(), self.outbox.clone(), self.rpc.clone());
        self.spawn(async move {
            let result = crate::interaction::approval_with_detail(
                cx,
                outbox,
                &token,
                &ready.approval,
                target_session,
                include_subject,
                Some(ready.detail.map_err(|failure| failure.error)),
                cwd,
                grantable,
                rpc,
            )
            .await;
            match result.transpose() {
                Ok(args) => Work::Answer {
                    stop: token.stop,
                    key: ready.key,
                    method: "approval.respond",
                    args,
                },
                Err(failure) => {
                    ready.detail = Err(failure);
                    Work::MemberApprovalDetail(ready)
                }
            }
        });
        Ok(())
    }

    async fn replay_notify(&self, method: &str, params: Value) -> Result<(), Error> {
        self.outbox.wait_for_room(method, &params).await?;
        self.outbox.notify(&self.cx, method, params)
    }

    fn is_child_session(&self, id: &str) -> bool {
        prompts::subagents::is_child_id(id)
            || self.sessions.values().any(
                |slot| matches!(slot, Slot::Ready(session) if session.v2.subagents.owns_child(id)),
            )
    }

    async fn update(&self, id: &str, update: acp::SessionUpdate) -> Result<(), Error> {
        let update = ReplayReader {
            rpc: &self.rpc,
            static_read: None,
        }
        .attach_update(id, update)
        .await?;
        self.outbox.notify(
            &self.cx,
            "session/update",
            crate::projection::notification(id, update),
        )
    }

    async fn update_configured(&mut self, id: &str) -> Result<(), Error> {
        let Some(Slot::Ready(session)) = self.sessions.get_mut(id) else {
            return Ok(());
        };
        if self.protocol == ProtocolVersion::V2 {
            if session.config_delivery != resume::ConfigDelivery::Live {
                session.config_delivery = resume::ConfigDelivery::Changed;
                return Ok(());
            }
            let options = session.config.v2_options();
            if session.v2.config_options != options {
                session.v2.config_options = options.clone();
                self.update_v2(
                    id,
                    v2::SessionUpdate::ConfigOptionUpdate(v2::ConfigOptionUpdate::new(options)),
                )?;
            }
            return self.commands(id);
        }
        let options = session.config.options();
        self.update(
            id,
            acp::SessionUpdate::ConfigOptionUpdate(acp::ConfigOptionUpdate::new(options)),
        )
        .await
    }

    fn prepare(
        &mut self,
        id: String,
        cwd: String,
        waiter: Waiter,
        mcp_added: bool,
        (expected_config, system_prompt, roots, rpc): Setup,
        route_admission: Option<OwnedRwLockReadGuard<()>>,
    ) {
        self.next_preparation += 1;
        let preparation = self.next_preparation;
        let previous = match self.sessions.remove(&id) {
            Some(Slot::Ready(session)) => Some(session),
            None => None,
            Some(Slot::Loading(_)) => unreachable!("preparations are coalesced at admission"),
        };
        self.prepare_history(
            id,
            Box::new(Loading {
                rpc,
                system_prompt,
                roots,
                preparation,
                mcp_added,
                cwd,
                expected_config,
                waiters: vec![waiter],
                buffered: Vec::new(),
                live: prompts::Live::default(),
                previous,
            }),
            route_admission,
        );
    }

    fn prepare_history(
        &mut self,
        id: String,
        loading: Box<Loading>,
        route_admission: Option<OwnedRwLockReadGuard<()>>,
    ) {
        let rpc = loading.rpc.clone();
        let capabilities = self.history_capabilities();
        let v2 = self.protocol == ProtocolVersion::V2;
        let preparation = loading.preparation;
        let kind = loading.waiters[0].kind;
        let expected_cwd = (!matches!(kind, Preparation::New)).then(|| loading.cwd.clone());
        let expected_config = loading.expected_config.clone();
        let opening = loading
            .previous
            .as_ref()
            .filter(|_| !v2 && matches!(kind, Preparation::Resume))
            .map(|s| Opening::Resume(s.projection.branch.clone(), s.projection.through))
            .unwrap_or(Opening::Load);
        let mcp = self.mcp.clone();
        let prompt = loading.system_prompt.clone();
        let roots = loading.roots.clone();
        self.sessions.insert(id.clone(), Slot::Loading(loading));
        let reads = LiveReads {
            generation: rpc.generation(),
            ..self.live_reads(preparation)
        };
        self.spawn_generation(reads.generation, async move {
            let result = async {
                if !matches!(kind, Preparation::New) {
                    check_roots(&roots).await?;
                }
                let (attached, directory) = attach_history(
                    &rpc,
                    &id,
                    expected_cwd,
                    expected_config.as_ref(),
                    route_admission,
                )
                .await?;
                let change =
                    system_prompt::Change::prepare(&rpc, &id, &attached, prompt, reads.generation)
                        .await?;
                let prepared = read_history(
                    &rpc,
                    &id,
                    attached,
                    directory,
                    opening,
                    capabilities,
                    v2.then_some(&reads),
                )
                .await?;
                mcp.ensure(&id).await?;
                if !matches!(kind, Preparation::New) && rpc.supports(DIRECTORIES) {
                    reads.check_setup(&id, change.is_some()).await?;
                    set_roots(&rpc, &id, &roots).await?;
                }
                if let Some(change) = change {
                    change.apply(&rpc, Some(&reads)).await?;
                }
                Ok(prepared)
            }
            .await;
            Work::Prepared {
                id,
                preparation,
                result,
            }
        });
    }

    fn missing_v2_features(&self) -> Vec<&'static str> {
        V2_REQUIRED_FEATURES
            .iter()
            .copied()
            .filter(|method| !self.rpc.supports(method))
            .collect()
    }

    fn request(&mut self, request: UntypedMessage, reply: Responder) -> Result<(), Error> {
        if self.recovering || !self.rpc.ready() {
            return reply.respond_with_error(rpc::unavailable());
        }
        let v2 = self.protocol == ProtocolVersion::V2;
        macro_rules! read {
            ($ty:ty) => {
                match params::<$ty>(request.params) {
                    Ok(value) => value,
                    Err(error) => return reply.respond_with_error(error),
                }
            };
        }
        if request.method == "initialize" {
            let (terminal, url) = if v2 {
                let init = read!(v2::InitializeRequest);
                self.declarations =
                    crate::lody::Declarations::read_v2(init.capabilities.meta.as_ref());
                let missing = self.missing_v2_features();
                if !missing.is_empty() {
                    return reply.respond_with_error(rpc::missing_features(&missing));
                }
                let elicitation = init.capabilities.elicitation.as_ref();
                self.form = elicitation.is_some_and(|support| support.form.is_some());
                (
                    init.capabilities
                        .auth
                        .is_some_and(|auth| auth.terminal.is_some()),
                    elicitation.is_some_and(|support| support.supports_url()),
                )
            } else {
                if self.initialized || self.initializing {
                    return reply.respond_with_error(Error::invalid_request());
                }
                let initialize = read!(acp::InitializeRequest);
                self.declarations =
                    crate::lody::Declarations::read(initialize.client_capabilities.meta.as_ref());
                self.form = initialize
                    .client_capabilities
                    .elicitation
                    .as_ref()
                    .is_some_and(|capabilities| capabilities.supports_form());
                self.compaction_updates = initialize
                    .client_capabilities
                    .session
                    .as_ref()
                    .is_some_and(|capabilities| capabilities.compaction.is_some());
                if ![
                    "session.create",
                    "session.attach",
                    "session.detach",
                    "session.submit",
                    "session.input_lookup",
                    "session.history",
                    "session.stop",
                ]
                .iter()
                .all(|method| self.rpc.supports(method))
                {
                    return reply.respond_with_error(Error::new(
                        -32001,
                        "App Server lacks required ACP session methods",
                    ));
                }
                (
                    crate::protocol::terminal_auth(&initialize.client_capabilities),
                    initialize
                        .client_capabilities
                        .elicitation
                        .as_ref()
                        .is_some_and(|support| support.supports_url()),
                )
            };
            self.declarations.static_history &= self.rpc.supports(static_history::METHOD);
            self.declarations.usage &= self.rpc.supports(dim_agent_types::USAGE_SOURCE_FEATURE);
            self.initializing = true;
            let rpc = self.rpc.clone();
            let login = self.login.clone();
            let declared = self.declarations.session_title;
            self.spawn(async move {
                let (session_title, result) = tokio::join!(
                    crate::lody::announces_session_title(&rpc, declared),
                    crate::auth::discover(&rpc, login.as_ref(), terminal, url, v2)
                );
                Work::Initialized {
                    reply,
                    session_title,
                    result,
                }
            });
            return Ok(());
        }
        if !self.initialized {
            return reply.respond_with_error(Error::invalid_request());
        }
        if request.method == "_lody/session/history/read" && self.declarations.static_history {
            let args = read!(static_history::Request);
            if args.session_id.trim().is_empty() || v2 && self.is_child_session(&args.session_id) {
                return reply.respond_with_error(Error::invalid_params());
            }
            return self.read_static_history(args.session_id, reply);
        }
        let mut rpc = self.rpc.clone();
        if (matches!(
            request.method.as_str(),
            "session/new" | "session/fork" | "session/load"
        ) || !v2 && request.method == "session/resume")
            && let Err(error) = rpc.pin_connection()
        {
            return reply.respond_with_error(error);
        }
        let controls = if v2 {
            match request.method.as_str() {
                "session/resume" => {
                    let mut args = read!(v2::ResumeSessionRequest);
                    let prompt = match system_prompt::v2(&self.rpc, args.system_prompt.take()) {
                        Ok(text) => text,
                        Err(error) => return reply.respond_with_error(error),
                    };
                    if self.is_child_session(args.session_id.0.as_ref()) {
                        return reply.respond_with_error(if prompt.is_some() {
                            Error::new(-32602, system_prompt::CHILD)
                        } else {
                            Error::invalid_params()
                        });
                    }
                    return self.resume_v2((args, prompt), reply);
                }
                "session/prompt" => {
                    let args = read!(v2::PromptRequest);
                    if self.is_child_session(args.session_id.0.as_ref()) {
                        return reply.respond_with_error(Error::invalid_params());
                    }
                    return self.prompt_v2(args, reply);
                }
                "session/set_title" if rpc.supports("session.rename") => {
                    let args = read!(v2::SetSessionTitleRequest);
                    if self.is_child_session(args.session_id.0.as_ref()) {
                        return reply.respond_with_error(Error::invalid_params());
                    }
                    self.spawn(async move {
                        let id = args.session_id;
                        let result = rpc
                            .typed::<v2::SetSessionTitleResponse>(
                                "session.rename",
                                json!({"sessionId": id,"title":args.title}),
                            )
                            .await
                            .map_err(|error| {
                                if error
                                    .data
                                    .as_ref()
                                    .is_some_and(|data| data["nativeAppError"] == "session_closed")
                                {
                                    v2::Error::session_not_found(id).into()
                                } else {
                                    error
                                }
                            })
                            .and_then(encode_native);
                        Work::Response { reply, result }
                    });
                    return Ok(());
                }
                "session/options" if self.options_supported() => {
                    let args = read!(v2::SessionOptionsRequest);
                    if args
                        .session_id
                        .as_ref()
                        .is_some_and(|id| self.is_child_session(id.0.as_ref()))
                    {
                        return reply.respond_with_error(Error::invalid_params());
                    }
                    let path = args.cwd.into_inner();
                    if let Err(error) =
                        self.establishment(&rpc, &path, &args.additional_directories)
                    {
                        return reply.respond_with_error(error);
                    }
                    let declared = self.declarations.model_capabilities;
                    let active = match args.session_id.as_ref() {
                        Some(id) => match self.sessions.get(id.0.as_ref()) {
                            Some(Slot::Ready(session)) => Some((
                                session.cwd.clone(),
                                session.config.v2_options(),
                                crate::lody::model_capabilities_v2(
                                    &session.config,
                                    session.agent_id.as_deref(),
                                    declared,
                                ),
                            )),
                            None if rpc.supports("session.model.preview.session")
                                && !self.resumes.contains_key(id.0.as_ref())
                                && !self.closing.contains_key(id.0.as_ref()) =>
                            {
                                None
                            }
                            _ => return reply.respond_with_error(self.missing(id.to_string())),
                        },
                        None => None,
                    };
                    let admission = self.provider_route_admission.clone();
                    let agent = self.agent_id.clone();
                    let managed = self.managed();
                    self.spawn(async move {
                        let result = async {
                            check_roots(&args.additional_directories).await?;
                            let cwd = canonical(&path).await?;
                            let (options, meta) = if let Some((expected, options, meta)) = active {
                                if cwd != expected {
                                    return Err(Error::invalid_params());
                                }
                                (options, meta)
                            } else {
                                let _guard = admission.read().await;
                                let (config, agent) = if let Some(id) = args.session_id {
                                    let (config, agent) =
                                        Config::saved(&rpc, &cwd, id.0.as_ref()).await?;
                                    (config, Some(agent))
                                } else {
                                    let (config, _) = Config::preview(
                                        &rpc,
                                        &cwd,
                                        agent.as_deref(),
                                        &managed,
                                        Vec::new(),
                                    )
                                    .await?;
                                    (config, agent)
                                };
                                let meta = crate::lody::model_capabilities_v2(
                                    &config,
                                    agent.as_deref(),
                                    declared,
                                );
                                (config.v2_options(), meta)
                            };
                            encode_native(
                                v2::SessionOptionsResponse::new()
                                    .config_options(options)
                                    .meta(meta),
                            )
                        }
                        .await;
                        Work::Response { reply, result }
                    });
                    return Ok(());
                }
                "session/delete" if !rpc.supports("session.delete") => {
                    return reply.respond_with_error(Error::method_not_found());
                }
                "session/fork"
                    if !rpc.supports("session.fork") || !rpc.supports("session.turn.get") =>
                {
                    return reply.respond_with_error(Error::method_not_found());
                }
                "_lody/rate_limits/get"
                    if self.declarations.rate_limits && self.rate_limits_supported() =>
                {
                    crate::lody::Controls::default()
                }
                "_lody/session/goal" if self.goals() => crate::lody::Controls::default(),
                "auth/login" | "auth/logout" if !self.auth_methods.is_empty() => {
                    crate::lody::Controls::default()
                }
                "providers/list"
                | "providers/set"
                | "providers/disable"
                | "session/new"
                | "session/fork"
                | "session/list"
                | "session/close"
                | "session/archive"
                | "session/unarchive"
                | "session/delete"
                | "session/set_config_option" => crate::lody::Controls::default(),
                _ => return reply.respond_with_error(Error::method_not_found()),
            }
        } else {
            match crate::lody::controls(&request.method, &request.params, self.goals()) {
                Ok(controls) => controls,
                Err(error) => return reply.respond_with_error(error),
            }
        };
        if request.method.starts_with("_lody/") {
            return self.extension(&request.method, request.params, reply);
        }
        match request.method.as_str() {
            "providers/list" | "providers/set" | "providers/disable"
                if crate::providers::supported(&rpc) =>
            {
                let method = request.method;
                let value = request.params;
                let mutating = method != "providers/list";
                self.pending_provider_routes += usize::from(mutating);
                let admission = self.provider_route_admission.clone();
                self.spawn(async move {
                    let _mutation = if mutating {
                        Some(admission.write().await)
                    } else {
                        None
                    };
                    let result = if v2 {
                        crate::providers::v2::request(&rpc, &method, value).await
                    } else {
                        crate::providers::v1::request(&rpc, &method, value).await
                    };
                    Work::Providers {
                        reply,
                        mutating,
                        result,
                    }
                });
            }
            "authenticate" | "auth/login" | "auth/logout"
                if v2 || request.method == "authenticate" =>
            {
                if request.method == "auth/logout" {
                    let _ = read!(v2::LogoutAuthRequest);
                    if !self.authenticating.is_empty() {
                        return reply.respond_with_error(busy());
                    }
                    self.authenticating.extend(self.managed());
                    let providers: Vec<_> = self.authenticating.iter().cloned().collect();
                    self.spawn(async move {
                        let result = async {
                            for provider in &providers {
                                rpc.call("account.logout", json!({"providerId":provider}))
                                    .await?;
                            }
                            encode_native(v2::LogoutAuthResponse::new())
                        }
                        .await;
                        Work::LoggedOut {
                            reply,
                            providers,
                            result,
                        }
                    });
                    return Ok(());
                }
                let id = if v2 {
                    read!(v2::LoginAuthRequest).method_id.to_string()
                } else {
                    read!(acp::AuthenticateRequest).method_id.to_string()
                };
                let Some(method) = self
                    .auth_methods
                    .iter()
                    .find(|m| m.id == id && m.terminal.is_none())
                    .cloned()
                else {
                    return reply.respond_with_error(Error::invalid_params());
                };
                if !self.authenticating.insert(method.provider.clone()) {
                    return reply.respond_with_error(busy());
                }
                let login = self.login.clone().expect("advertised login has a host");
                let cx = self.cx.clone();
                let stop = self.work_stop.clone();
                let incoming = self.incoming.clone();
                let generation = rpc.generation();
                let tasks = self.tasks.clone();
                self.tasks.spawn(async move {
                    let pending = crate::auth::SignIn {
                        rpc: &rpc,
                        method: &method,
                        reply: &reply,
                        generation,
                        stop: &stop,
                        tasks: &tasks,
                    }
                    .authenticate(&login, &cx)
                    .await;
                    let work = Work::Authenticated {
                        reply,
                        provider: method.provider,
                    };
                    let _ = incoming
                        .send(Incoming::Work(generation, Box::new(work)))
                        .await;
                    if let Some(attempt) = pending {
                        rpc.cancel_login(attempt).await;
                    }
                });
            }
            "session/new" => {
                let (path, roots, servers, initial, prompt) = if v2 {
                    let args = read!(v2::NewSessionRequest);
                    let mut ids = HashSet::new();
                    if !args.config_options.is_empty() && !self.options_supported()
                        || args.config_options.iter().any(|item| {
                            !ids.insert(&item.config_id)
                                || matches!(item.value, v2::SessionConfigOptionValue::Other(_))
                        })
                        || !args.mcp_servers.is_empty() && !self.mcp.supported()
                    {
                        return reply.respond_with_error(Error::invalid_params());
                    }
                    let strict =
                        args.system_prompt.is_some() || !args.additional_directories.is_empty();
                    (
                        args.cwd.into_inner(),
                        v2_roots(args.additional_directories),
                        crate::mcp::v2_servers(
                            args.mcp_servers,
                            strict,
                            rpc.supports("mcp.temporary.stdio"),
                        ),
                        args.config_options,
                        system_prompt::v2(&rpc, args.system_prompt),
                    )
                } else {
                    let args = read!(acp::NewSessionRequest);
                    let strict =
                        args.system_prompt.is_some() || !args.additional_directories.is_empty();
                    (
                        args.cwd,
                        args.additional_directories,
                        crate::mcp::servers(args.mcp_servers, strict),
                        Vec::new(),
                        system_prompt::v1(&rpc, args.system_prompt),
                    )
                };
                let append_system_prompt = match prompt {
                    Ok(text) => text,
                    Err(error) => return reply.respond_with_error(error),
                };
                if append_system_prompt.is_some()
                    && let Err(error) = system_prompt::target(self.agent_id.as_deref(), false)
                {
                    return reply.respond_with_error(error);
                }
                let servers = match servers
                    .and_then(|servers| self.establishment(&rpc, &path, &roots).map(|()| servers))
                {
                    Ok(value) => value,
                    Err(error) => return reply.respond_with_error(error),
                };
                let config = controls.configuration;
                if matches!(config.reasoning_effort, Some(PreferenceUpdate::Clear(_)))
                    && !rpc.supports("session.create.clearModelPreferences")
                {
                    return reply.respond_with_error(crate::lody::unsupported(
                        "sessionConfig.configOptionValues.effort",
                    ));
                }
                if self.sessions.len() + self.resumes.len() + self.creating >= 128 {
                    return reply.respond_with_error(busy());
                }
                self.creating += 1;
                let agent = self.agent_id.clone();
                let admission = self.provider_route_admission.clone();
                let managed = self.managed();
                self.spawn_generation(rpc.generation(), async move {
                    let mut cwd = path.to_string_lossy().into_owned();
                    let result = async {
                        check_roots(&roots).await?;
                        cwd = canonical(&path).await?;
                        let (guard, initial) = if !initial.is_empty() {
                            let guard = admission.clone().read_owned().await;
                            let (_, selected) =
                                Config::preview(&rpc, &cwd, agent.as_deref(), &managed, initial)
                                    .await?;
                            (Some(guard), selected)
                        } else {
                            let model = if let Some(model) = config.model_id {
                                if !rpc.supports("provider.models.query") {
                                    return Err(Error::invalid_params());
                                }
                                let choices = crate::config::models(&rpc).await?;
                                Some(
                                    SelectedModel::find(&choices, &model)
                                        .ok_or_else(Error::invalid_params)?,
                                )
                            } else {
                                None
                            };
                            if let Some(model) = &model {
                                crate::auth::ensure(&rpc, &model.provider, &managed).await?;
                            } else if !managed.is_empty() && rpc.supports("provider.selection") {
                                #[derive(Deserialize)]
                                struct Selection {
                                    selection: Option<Selected>,
                                }
                                #[derive(Deserialize)]
                                struct Selected {
                                    provider_id: String,
                                }
                                let selected: Selection =
                                    rpc.typed("provider.selection", json!({"cwd":cwd})).await?;
                                if let Some(selected) = selected.selection {
                                    crate::auth::ensure(&rpc, &selected.provider_id, &managed)
                                        .await?;
                                }
                            }
                            (
                                None,
                                Initial {
                                    model,
                                    permission_policy: config
                                        .permission_preset
                                        .map(|preset| InitialPolicy::Preset { preset }),
                                    model_preferences: ModelPreferenceUpdate {
                                        reasoning_effort: config.reasoning_effort,
                                        service_tier: None,
                                    },
                                },
                            )
                        };
                        #[derive(Serialize)]
                        #[serde(rename_all = "camelCase")]
                        struct Create<'a> {
                            cwd: &'a str,
                            #[serde(flatten)]
                            initial: Initial,
                            #[serde(skip_serializing_if = "Option::is_none")]
                            origin: Option<&'static str>,
                            #[serde(skip_serializing_if = "Option::is_none")]
                            agent_id: Option<String>,
                            #[serde(skip_serializing_if = "Option::is_none")]
                            append_system_prompt: Option<String>,
                            #[serde(skip_serializing_if = "<[PathBuf]>::is_empty")]
                            additional_directories: &'a [PathBuf],
                        }
                        let route_admission = match guard {
                            Some(guard) => guard,
                            None => admission.read_owned().await,
                        };
                        let created = rpc
                            .typed(
                                "session.create",
                                encode_native(Create {
                                    cwd: &cwd,
                                    initial,
                                    origin: rpc.supports("session.create.origin").then_some("acp"),
                                    agent_id: agent,
                                    append_system_prompt,
                                    additional_directories: &roots,
                                })?,
                            )
                            .await?;
                        Ok((created, route_admission))
                    }
                    .await;
                    Work::Created {
                        roots,
                        reply,
                        cwd,
                        servers,
                        result,
                    }
                });
            }
            "session/load" | "session/resume" => {
                let expected_config = (controls.configuration
                    != SessionConfigExpectation::default())
                .then_some(controls.configuration);
                if expected_config.is_some() && !rpc.supports("session.attach.expectedConfig") {
                    return reply.respond_with_error(crate::lody::unsupported("sessionConfig"));
                }
                let replay = request.method == "session/load";
                let kind = if replay {
                    Preparation::Load
                } else {
                    Preparation::Resume
                };
                let (session_id, cwd, roots, servers, prompt) = if replay {
                    let a = read!(acp::LoadSessionRequest);
                    (
                        a.session_id,
                        a.cwd,
                        a.additional_directories,
                        a.mcp_servers,
                        a.system_prompt,
                    )
                } else {
                    let a = read!(acp::ResumeSessionRequest);
                    (
                        a.session_id,
                        a.cwd,
                        a.additional_directories,
                        a.mcp_servers,
                        a.system_prompt,
                    )
                };
                let prompt = match system_prompt::v1(&rpc, prompt) {
                    Ok(text) => text,
                    Err(e) => return reply.respond_with_error(e),
                };
                let servers = match crate::mcp::servers(
                    servers,
                    prompt.is_some() || rpc.supports(DIRECTORIES),
                ) {
                    Ok(servers) => servers,
                    Err(e) => return reply.respond_with_error(e),
                };
                if let Err(error) = self.establishment(&rpc, &cwd, &roots) {
                    return reply.respond_with_error(error);
                }
                let id = session_id.to_string();
                if self.reading_history(&id) {
                    return reply.respond_with_error(busy());
                }
                if prompt.is_some() && self.is_child_session(&id) {
                    return reply.respond_with_error(Error::new(-32602, system_prompt::CHILD));
                }
                let cwd = cwd.to_string_lossy().into_owned();
                if self.closing.contains_key(&id) {
                    return reply.respond_with_error(busy());
                }
                match self.sessions.get_mut(&id) {
                    Some(Slot::Loading(loading)) => {
                        if loading.cwd != cwd {
                            return reply.respond_with_error(Error::invalid_params());
                        }
                        if loading.waiters.len() >= 128
                            || loading.system_prompt != prompt
                            || loading.roots != roots
                            || loading.expected_config != expected_config
                            || !self.mcp.can_coalesce(&id, &servers)
                        {
                            return reply.respond_with_error(busy());
                        }
                        loading.waiters.push(Waiter { reply, kind });
                        return Ok(());
                    }
                    Some(Slot::Ready(session)) => {
                        if session.prompt.is_some()
                            || session.command.is_some()
                            || session.removal.is_some()
                            || session.archive_check.is_some()
                            || session.stopping
                            || session.configuring
                        {
                            return reply.respond_with_error(busy());
                        }
                        if !replay
                            && !rpc.supports(DIRECTORIES)
                            && prompt.is_none()
                            && expected_config.is_none()
                            && session.cwd == cwd
                            && !self.mcp.supported()
                        {
                            let response = session.config.response();
                            let meta = self
                                .declarations
                                .model_capabilities
                                .then(|| {
                                    crate::lody::model_capabilities(
                                        &session.config,
                                        session.agent_id.as_deref(),
                                    )
                                })
                                .flatten()
                                .map(crate::protocol::lody);
                            if let Some(read) = &session.goal.read
                                && !session.goal.stale()
                            {
                                let update = crate::lody::goal_update(read);
                                let message = crate::projection::notification(&id, update);
                                self.outbox.notify(&self.cx, "session/update", message)?;
                            } else if session.goal.reading.is_none() {
                                session.goal.dirty = session.projection.through;
                                self.goal_read(&id, None)?;
                            }
                            self.commands(&id)?;
                            return reply.respond(
                                acp::ResumeSessionResponse::new()
                                    .modes(response.modes)
                                    .config_options(response.config_options)
                                    .meta(meta),
                            );
                        }
                    }
                    None => {
                        if self.sessions.len() >= 128 {
                            return reply.respond_with_error(busy());
                        }
                    }
                }
                let added = match self.mcp.plan(&id, servers) {
                    Ok(added) => added,
                    Err(error) => return reply.respond_with_error(error),
                };
                self.prepare(
                    id,
                    cwd,
                    Waiter { reply, kind },
                    added,
                    (expected_config, prompt, roots, rpc),
                    None,
                );
            }
            "session/fork" if rpc.supports("session.fork") => {
                if v2 {
                    return self.fork_v2(rpc, request.params, reply);
                }
                let expected_config = (controls.configuration
                    != SessionConfigExpectation::default())
                .then_some(controls.configuration);
                if expected_config.is_some() && !rpc.supports("session.fork.expectedConfig") {
                    return reply.respond_with_error(crate::lody::unsupported("sessionConfig"));
                }
                if !rpc.supports("session.turn.get") {
                    return reply.respond_with_error(Error::new(
                        -32001,
                        "App Server lacks session.turn.get required for ACP session/fork",
                    ));
                }
                let args = read!(acp::ForkSessionRequest);
                let fork_prompt = match system_prompt::v1(&rpc, args.system_prompt) {
                    Ok(prompt) => prompt,
                    Err(error) => return reply.respond_with_error(error),
                };
                if fork_prompt.is_some() && self.is_child_session(args.session_id.0.as_ref()) {
                    return reply.respond_with_error(Error::new(-32602, system_prompt::CHILD));
                }
                let servers = match crate::mcp::servers(
                    args.mcp_servers,
                    fork_prompt.is_some() || !args.additional_directories.is_empty(),
                ) {
                    Ok(value) => value,
                    Err(error) => return reply.respond_with_error(error),
                };
                if let Err(error) =
                    self.establishment(&rpc, &args.cwd, &args.additional_directories)
                {
                    return reply.respond_with_error(error);
                }
                if self.sessions.len() + self.creating >= 128 {
                    return reply.respond_with_error(busy());
                }
                self.creating += 1;
                let admission = self.provider_route_admission.clone();
                let source = args.session_id.to_string();
                let viewed = self.fork_branch(&rpc, &source);
                self.spawn_generation(rpc.generation(), async move {
                    let mut cwd = args.cwd.to_string_lossy().into_owned();
                    let result = async {
                        check_roots(&args.additional_directories).await?;
                        cwd = tokio::fs::canonicalize(&args.cwd)
                            .await
                            .map_err(|_| Error::invalid_params())?
                            .into_os_string()
                            .into_string()
                            .map_err(|_| Error::invalid_params())?;
                        let listed: Vec<SessionInfo> = rpc
                            .typed(
                                if rpc.supports("session.summaries") {
                                    "session.summaries"
                                } else {
                                    "session.list"
                                },
                                json!({}),
                            )
                            .await?;
                        let found = listed
                            .into_iter()
                            .find(|session| session.session_id == source && session.cwd == cwd)
                            .ok_or_else(Error::invalid_params)?;
                        fork::create(
                            &rpc,
                            found,
                            viewed,
                            controls.fork_turn.as_deref(),
                            expected_config,
                            admission,
                            (fork_prompt, &args.additional_directories),
                        )
                        .await
                    }
                    .await;
                    Work::Created {
                        roots: args.additional_directories,
                        reply,
                        cwd,
                        servers,
                        result,
                    }
                });
            }
            "session/prompt" => {
                let request = read!(acp::PromptRequest);
                let id = request.session_id.to_string();
                let Some(Slot::Ready(session)) = self.sessions.get_mut(&id) else {
                    return reply.respond_with_error(crate::protocol::session_not_found(id));
                };
                if session.prompt.is_some()
                    || session.command.is_some()
                    || session.removal.is_some()
                    || session.stopping
                {
                    return reply.respond_with_error(busy());
                }
                if let Some(turn) = session.suggestion.clear() {
                    self.outbox.suggestion(&self.cx, &id, &turn, None)?;
                }
                if let Some(control) = &controls.goal {
                    if !session.config.methods.contains(control.action.method())
                        || !session.config.methods.contains("session.goal.get")
                    {
                        return reply.respond_with_error(crate::lody::unsupported("goalControl"));
                    }
                } else if let Some((name, words)) = crate::commands::parse(&request.prompt) {
                    if session.configuring {
                        return reply.respond_with_error(busy());
                    }
                    let name = name.to_owned();
                    let words = words.to_owned();
                    let config = session.config.clone();
                    let conversation = session.projection.branch.clone();
                    let command_id = uuid::Uuid::new_v4();
                    let cancelled = CancellationToken::new();
                    let admission = Admission::default();
                    session.command = Some(Command {
                        admission: admission.clone(),
                        id: command_id,
                        reply,
                        compact: name == "compact"
                            && words.is_empty()
                            && config.methods.contains("session.context.compact"),
                        cancelled: cancelled.clone(),
                    });
                    self.spawn(async move {
                        let _finished = admission.finished.drop_guard();
                        let result = crate::commands::run(
                            &rpc,
                            &id,
                            &conversation,
                            &config,
                            &name,
                            &words,
                            crate::commands::Execution {
                                cancel: &cancelled,
                                write: &admission.write,
                            },
                        )
                        .await;
                        Work::Command {
                            id,
                            command_id,
                            result,
                        }
                    });
                    return Ok(());
                }
                let source_references = session.config.methods.contains("session.sources");
                let parts = if controls.goal.is_some() {
                    Vec::new()
                } else {
                    match crate::content::parse(
                        request.prompt,
                        session.config.methods.contains("attachment.put"),
                    ) {
                        Ok(parts) => parts,
                        Err(error) => return reply.respond_with_error(error),
                    }
                };
                let submission = uuid::Uuid::new_v4().to_string();
                let provider = session
                    .config
                    .model
                    .as_ref()
                    .map(|model| model.provider_id.clone());
                let managed: Vec<_> = self
                    .auth_methods
                    .iter()
                    .map(|method| method.provider.clone())
                    .collect();
                let uploading = CancellationToken::new();
                let admission = Admission::default();
                session.prompt = Some(Prompt {
                    admission: admission.clone(),
                    generation: rpc.generation(),
                    goal: controls
                        .goal
                        .as_ref()
                        .map(|c| goal::Run::new(c.action.driving())),
                    reply,
                    submission: submission.clone(),
                    input: None,
                    input_state: goal::Input::Queued,
                    turn: None,
                    cancelled: false,
                    cancelling: false,
                    stopped: false,
                    recovered: false,
                    terminal: None,
                    uploading: uploading.clone(),
                    cancel_uncertain: false,
                    applied: HashMap::new(),
                    consumed: HashMap::new(),
                    ended: HashMap::new(),
                    deleted: HashMap::new(),
                    model: LastModel::default(),
                });
                let conversation = session.projection.branch.clone();
                let mcp = self.mcp.clone();
                self.spawn(async move {
                    let _finished = admission.finished.drop_guard();
                    let result = async {
                        if controls.goal.as_ref().is_none_or(|c| c.action.driving()) {
                            mcp.ensure(&id).await?;
                            if let Some(provider) = provider {
                                crate::auth::ensure(&rpc, &provider, &managed).await?;
                            }
                        }
                        if let Some(control) = controls.goal {
                            let action = control.action;
                            if action == ActionName::Resume
                                && read_goal(&rpc, &id, &conversation, 0).await?.goal.is_none()
                            {
                                return Err(Error::invalid_params());
                            }
                            if action == ActionName::Resume && uploading.is_cancelled() {
                                return Err(Error::request_cancelled());
                            }
                            let change = change_goal(&rpc, &id, &conversation, action,
                                control.objective);
                            let result = admission.write.change(change).await;
                            return result.map(Submission::Goal).map_err(|mut error| {
                                if action == ActionName::Resume
                                    && error
                                        .data
                                        .as_ref()
                                        .is_some_and(|data| data["nativeAppError"] == "no_goal")
                                {
                                    error.code = agent_client_protocol::ErrorCode::INVALID_PARAMS;
                                }
                                error
                            });
                        }
                        let user = tokio::select! {
                            () = uploading.cancelled() => return Err(Error::new(-32800, "Request cancelled before submission")),
                            user = crate::content::upload(
                                &rpc, &id, parts, source_references,
                            ) => user?,
                        };
                        if uploading.is_cancelled() { return Err(Error::new(-32800, "Request cancelled before submission")); }
                        let params = json!({"sessionId":id,"branchId":conversation,"submissionId":submission,"user":user,"mode":"queue"});
                        let submitted: Submitted = admission.write.dispatch(
                            rpc.typed("session.submit", params), submission_rejected,
                        ).await?;
                        Ok(Submission::Input(submitted.event.id))
                    }.await;
                    let sent = admission.write.sent.get() == Some(&true);
                    Work::Submitted { id, submission, result, sent }
                });
            }
            "session/archive" | "session/unarchive" if self.rpc.archive_supported() => {
                let archive = request.method == "session/archive";
                let id = match (v2, archive) {
                    (true, true) => read!(v2::ArchiveSessionRequest).session_id.to_string(),
                    (true, false) => read!(v2::UnarchiveSessionRequest).session_id.to_string(),
                    (false, true) => read!(acp::ArchiveSessionRequest).session_id.to_string(),
                    (false, false) => read!(acp::UnarchiveSessionRequest).session_id.to_string(),
                };
                if self.is_child_session(&id) {
                    return reply.respond_with_error(Error::invalid_params());
                }
                if archive && let Some(slot) = self.sessions.get_mut(&id) {
                    let Slot::Ready(session) = slot else {
                        return reply.respond_with_error(busy());
                    };
                    if session.removal.is_some() || session.archive_check.is_some() {
                        return reply.respond_with_error(busy());
                    }
                    self.next_preparation += 1;
                    let check = self.next_preparation;
                    session.archive_check = Some(check);
                    self.spawn(async move {
                        let clients = close::archive_clients(&rpc, &id).await;
                        Work::ArchiveChecked(id, check, reply, clients)
                    });
                } else {
                    self.spawn(async move {
                        let result = async {
                            close::archive_clients(&rpc, &id).await?;
                            if archive {
                                Self::require_inactive(&rpc, "session.archive", &id).await
                            } else {
                                rpc.call(
                                    "session.unarchive",
                                    encode_native(SessionId { session_id: &id })?,
                                )
                                .await
                            }
                        }
                        .await;
                        Work::ArchiveChanged(id, reply, archive, result)
                    });
                }
            }
            "session/close" | "session/delete" => {
                let id = match (v2, request.method.as_str()) {
                    (true, "session/close") => {
                        read!(v2::CloseSessionRequest).session_id.to_string()
                    }
                    (true, _) => read!(v2::DeleteSessionRequest).session_id.to_string(),
                    (false, "session/close") => {
                        read!(acp::CloseSessionRequest).session_id.to_string()
                    }
                    (false, _) => read!(acp::DeleteSessionRequest).session_id.to_string(),
                };
                let method = if request.method == "session/close" {
                    "session.close"
                } else {
                    "session.delete"
                };
                if !self.rpc.supports(method) {
                    return reply.respond_with_error(Error::method_not_found());
                }
                if v2 && self.is_child_session(&id) {
                    return reply.respond_with_error(Error::invalid_params());
                }
                if v2 {
                    if let Some(pending) = self.closing.get_mut(&id) {
                        if pending.method != method {
                            return reply.respond_with_error(busy());
                        }
                        let restart =
                            pending.replies.is_empty() && pending.stage == CloseStage::Sent;
                        pending.replies.push(reply);
                        if restart {
                            let deadline = self.close_deadline(&id);
                            self.closing.get_mut(&id).unwrap().deadline = deadline;
                        }
                        return Ok(());
                    }
                    if matches!(self.sessions.get(&id), Some(Slot::Ready(_))) {
                        return self.close_open(id, method, reply);
                    }
                    if let Some(pending) = self.resumes.get(&id) {
                        pending.interrupt();
                    }
                    if self.sessions.contains_key(&id) || self.resumes.contains_key(&id) {
                        self.start_closing(&id, method, vec![reply]);
                        return self.drive_v2(id);
                    }
                    if method == "session.close" {
                        return reply.respond(v2::CloseSessionResponse::new());
                    }
                }
                if method == "session.delete" && !self.sessions.contains_key(&id) {
                    self.spawn(async move {
                        let result = Self::require_inactive(&rpc, "session.delete", &id)
                            .await
                            .and_then(|result| {
                                if !v2 && result["deleted"] == false {
                                    Err(crate::protocol::session_not_found(id.clone()))
                                } else {
                                    Ok(result)
                                }
                            });
                        Work::Removed {
                            id,
                            method,
                            reply,
                            result,
                        }
                    });
                    return Ok(());
                }
                let Some(Slot::Ready(session)) = self.sessions.get_mut(&id) else {
                    return reply.respond_with_error(crate::protocol::session_not_found(id));
                };
                if session.removal.is_some() || session.configuring {
                    return reply.respond_with_error(busy());
                }
                session.removal = Some(Removal::Requested);
                session.pending_remove = Some((method, reply));
                self.remove(&id);
            }
            "session/set_mode" | "session/set_config_option" => {
                let mode = request.method == "session/set_mode";
                let (id, key, value) = if mode {
                    let args = read!(acp::SetSessionModeRequest);
                    (
                        args.session_id.to_string(),
                        "mode".to_owned(),
                        args.mode_id.to_string(),
                    )
                } else if v2 {
                    let args = read!(v2::SetSessionConfigOptionRequest);
                    let Some(value) = args.value.as_id() else {
                        return reply.respond_with_error(Error::invalid_params());
                    };
                    (
                        args.session_id.to_string(),
                        args.config_id.to_string(),
                        value.to_string(),
                    )
                } else {
                    let args = read!(acp::SetSessionConfigOptionRequest);
                    let acp::SessionConfigOptionValue::ValueId { value } = args.value else {
                        return reply.respond_with_error(Error::invalid_params());
                    };
                    (
                        args.session_id.to_string(),
                        args.config_id.to_string(),
                        value.to_string(),
                    )
                };
                if v2 && self.is_child_session(&id) {
                    return reply.respond_with_error(Error::invalid_params());
                }
                if !v2
                    && key == "model"
                    && !self.sessions.contains_key(&id)
                    && rpc.supports("session.model.update.requireExpiredRoute")
                    && rpc.supports("session.model.get")
                {
                    self.spawn(async move {
                        let result = Config::recover_model(&rpc, &id, None, &value, false)
                            .await
                            .map(|config| crate::config::UpdatedConfig {
                                config,
                                model_through: None,
                            });
                        Work::Configured {
                            id,
                            reply,
                            mode: false,
                            cursor: None,
                            result,
                            refreshed: None,
                        }
                    });
                    return Ok(());
                }
                let Some(Slot::Ready(session)) = self.sessions.get_mut(&id) else {
                    return reply.respond_with_error(self.missing(id));
                };
                if session.configuring
                    || session.v2.switching.is_some()
                    || session.removal.is_some()
                    || session.stopping
                    || session.command.is_some()
                {
                    return reply.respond_with_error(busy());
                }
                session.configuring = true;
                let config = session.config.clone();
                let conversation = session.projection.branch.clone();
                let cursor = ConfigCursor {
                    policy_revision: session.policy_revision,
                    model_through: session.model_through,
                    branch: conversation.clone(),
                };
                self.spawn(async move {
                    let result = config
                        .clone()
                        .set(&rpc, &id, &conversation, &key, &value, v2)
                        .await;
                    let refreshed = if let Err(error) = &result {
                        match error
                            .data
                            .as_ref()
                            .and_then(|data| data["nativeAppError"].as_str())
                        {
                            Some("permission_conflict") => {
                                crate::config::permission(&rpc, &id, &conversation)
                                    .await
                                    .ok()
                                    .map(|policy| {
                                        let mut config = config;
                                        config.preset = Some(policy.policy.preset);
                                        Refreshed {
                                            branch: conversation.clone(),
                                            model_through: None,
                                            config,
                                        }
                                    })
                            }
                            Some("configuration_superseded") => async {
                                let attached: Attached = rpc
                                    .typed("session.attach", {
                                        let mut params = json!({"sessionId":id});
                                        if rpc.supports("session.history.display")
                                            && rpc.supports("session.history.detail")
                                        {
                                            params["display"] = json!(true);
                                        }
                                        params
                                    })
                                    .await?;
                                let (model, model_through) = if conversation == ROOT_BRANCH_ID
                                    || attached.default_branch.is_none()
                                {
                                    (attached.configuration(), Some(attached.sequence))
                                } else if rpc.supports("session.model.get") {
                                    let (cutoff, model) =
                                        crate::config::adopted(&rpc, &id, &conversation, None)
                                            .await?;
                                    (model, Some(cutoff))
                                } else {
                                    (None, None)
                                };
                                Config::read(&rpc, &id, &conversation, model)
                                    .await
                                    .map(|config| Refreshed {
                                        branch: conversation,
                                        model_through,
                                        config,
                                    })
                            }
                            .await
                            .ok(),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    Work::Configured {
                        id,
                        reply,
                        mode,
                        cursor: Some(cursor),
                        result,
                        refreshed,
                    }
                });
            }
            "session/list" if self.rpc.supports("session.list") => {
                let (cwd, invalid, archived) = if v2 {
                    let args = read!(v2::ListSessionsRequest);
                    (
                        args.cwd.map(v2::AbsolutePath::into_inner),
                        args.cursor.is_some(),
                        match args.archived {
                            None => None,
                            Some(v2::SessionArchiveFilter::Exclude) => Some("exclude"),
                            Some(v2::SessionArchiveFilter::Include) => Some("include"),
                            Some(v2::SessionArchiveFilter::Only) => Some("only"),
                            _ => return reply.respond_with_error(Error::invalid_params()),
                        },
                    )
                } else {
                    let args = read!(acp::ListSessionsRequest);
                    (
                        args.cwd,
                        args.cursor.is_some_and(|cursor| !cursor.is_empty()),
                        match args.archived {
                            None => None,
                            Some(acp::SessionArchiveFilter::Exclude) => Some("exclude"),
                            Some(acp::SessionArchiveFilter::Include) => Some("include"),
                            Some(acp::SessionArchiveFilter::Only) => Some("only"),
                            _ => return reply.respond_with_error(Error::invalid_params()),
                        },
                    )
                };
                if invalid
                    || archived.is_some() && !self.rpc.archive_supported()
                    || v2 && cwd.as_ref().is_some_and(|cwd| !cwd.is_absolute())
                {
                    return reply.respond_with_error(Error::invalid_params());
                }
                #[derive(Serialize)]
                #[serde(rename_all = "camelCase")]
                struct Filter {
                    #[serde(skip_serializing_if = "Option::is_none")]
                    agent_id: Option<String>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    archived: Option<&'static str>,
                }
                let args = encode_native(Filter {
                    agent_id: self.agent_id.clone(),
                    archived,
                })?;
                self.spawn(async move {
                    let result = async {
                        let method = if rpc.supports("session.summaries") {
                            "session.summaries"
                        } else {
                            "session.list"
                        };
                        let mut sessions: Vec<SessionInfo> = if v2 {
                            #[derive(Deserialize)]
                            #[serde(rename_all = "camelCase")]
                            struct Row {
                                #[serde(flatten)]
                                session: SessionInfo,
                                closed: Option<bool>,
                            }
                            rpc.typed::<Vec<Row>>(method, args)
                                .await?
                                .into_iter()
                                .filter(|r| {
                                    r.closed != Some(true)
                                        && r.session.parent_session_id.is_none()
                                        && !prompts::subagents::is_child_id(&r.session.session_id)
                                        && Path::new(&r.session.cwd).is_absolute()
                                })
                                .map(|r| r.session)
                                .collect()
                        } else {
                            rpc.typed(method, args).await?
                        };
                        if let Some(cwd) = cwd {
                            let canonical = if v2 {
                                tokio::fs::canonicalize(&cwd).await.ok()
                            } else {
                                None
                            };
                            sessions.retain(|session| {
                                Path::new(&session.cwd) == cwd
                                    || canonical.as_deref() == Some(Path::new(&session.cwd))
                            });
                        }
                        Ok(sessions)
                    }
                    .await;
                    Work::Listed { reply, result }
                });
            }
            _ => return reply.respond_with_error(Error::method_not_found()),
        }
        Ok(())
    }

    fn extension(&mut self, method: &str, value: Value, reply: Responder) -> Result<(), Error> {
        match method {
            "_lody/session/goal" if self.goals() => {
                let args: GoalControl = match params(value) {
                    Ok(args) => args,
                    Err(error) => return reply.respond_with_error(error),
                };
                let id = args.session_id;
                if id.trim().is_empty()
                    || args.action.driving()
                    || self.protocol == ProtocolVersion::V2 && self.is_child_session(&id)
                {
                    return reply.respond_with_error(Error::invalid_params());
                }
                let session = match self.sessions.get(&id) {
                    Some(Slot::Ready(session))
                        if session.removal.is_none()
                            && session.v2.switching.is_none()
                            && !self.resumes.contains_key(&id) =>
                    {
                        session
                    }
                    Some(_) => return reply.respond_with_error(busy()),
                    None => {
                        return reply.respond_with_error(self.missing(id));
                    }
                };
                if self.protocol == ProtocolVersion::V2 && session.v2.viewed().is_none() {
                    return reply.respond_with_error(prompts::conversation_changed(&id));
                }
                if !session.config.methods.contains(args.action.method())
                    || !session.config.methods.contains("session.goal.get")
                {
                    return reply.respond_with_error(Error::method_not_found());
                }
                let rpc = self.rpc.clone();
                let branch = session.projection.branch.clone();
                let owner = session.goal.owner;
                let v2 = self.protocol == ProtocolVersion::V2;
                self.spawn(async move {
                    let result = async {
                        let at = change_goal(&rpc, &id, &branch, args.action, None).await?;
                        read_goal_for(v2, &rpc, &id, &branch, at).await
                    }
                    .await;
                    Work::Goal(id, owner, reply, result)
                });
                Ok(())
            }
            "_lody/session/history/read" => self.history_read(value, reply),
            "_lody/rate_limits/get" => self.rate_limits_get(value, reply),
            _ => reply.respond_with_error(Error::method_not_found()),
        }
    }

    fn history_read(&mut self, value: Value, reply: Responder) -> Result<(), Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Request {
            session_id: String,
            version: Option<u32>,
            before: Option<u64>,
            through: Option<u64>,
            limit: Option<u64>,
        }
        let args: Request = match params(value) {
            Ok(args) => args,
            Err(error) => return reply.respond_with_error(error),
        };
        if args.version != Some(2) {
            return reply.respond_with_error(
                Error::new(-32602, "History requires paged version 2")
                    .data(json!({"code":"unsupported_history_version","version":2})),
            );
        }
        let mode = DisplayMode::negotiate(|feature| self.rpc.supports(feature));
        let default_limit = if mode == DisplayMode::Entries {
            if args.before.is_none() {
                INITIAL_ENTRIES_LIMIT as u64
            } else {
                EARLIER_ENTRIES_LIMIT as u64
            }
        } else {
            64
        };
        let limit = args.limit.unwrap_or(default_limit);
        if !(1..=256).contains(&limit) || args.before.is_some() && args.through.is_none() {
            return reply.respond_with_error(Error::invalid_params());
        }
        let Some(Slot::Ready(session)) = self.sessions.get_mut(&args.session_id) else {
            return reply.respond_with_error(crate::protocol::session_not_found(args.session_id));
        };
        if session.prompt.is_some()
            || session.configuring
            || session.removal.is_some()
            || session.stopping
        {
            return reply.respond_with_error(busy());
        }
        let rpc = self.rpc.clone();
        let Some((snapshot, _)) = &session.chain else {
            return reply.respond_with_error(busy());
        };
        let snapshot = snapshot.clone();
        if snapshot.chain.branch != ROOT_BRANCH_ID && args.before.is_some_and(|before| before <= 1)
        {
            return reply.respond_with_error(invalid_cursor());
        }
        let before = args.before.filter(|&before| {
            !(snapshot.chain.branch == ROOT_BRANCH_ID
                && Some(before) == snapshot.before
                && args.through == Some(snapshot.through)
                && before == snapshot.through + 1)
        });
        let cwd = session.cwd.clone();
        let compaction_updates = self.compaction_updates;
        let cancellation = reply.cancellation();
        self.spawn(async move {
            let context = PageContext::new(&rpc, &args.session_id);
            let result = tokio::select! {
                _ = cancellation.cancelled() => Err(Error::request_cancelled()),
                page = read_chain_page(
                    &context,
                    &snapshot.chain,
                    cwd,
                    compaction_updates,
                    before,
                    args.through,
                    limit as usize,
                ) => page,
            };
            Work::History {
                id: args.session_id,
                reply,
                before: args.before,
                snapshot,
                result,
            }
        });
        Ok(())
    }

    fn rate_limits_get(&mut self, value: Value, reply: Responder) -> Result<(), Error> {
        let value = if value.is_null() { json!({}) } else { value };
        if !self.rate_limits_supported() {
            return reply.respond_with_error(Error::method_not_found());
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Request {
            session_id: Option<String>,
            account_id: Option<String>,
            model_id: Option<String>,
        }
        let args: Request = match params(value) {
            Ok(args) => args,
            Err(error) => return reply.respond_with_error(error),
        };
        if args.account_id.is_some() {
            return reply.respond_with_error(crate::lody::unsupported("accountId"));
        }
        if args.model_id.is_some() {
            return reply.respond_with_error(crate::lody::unsupported("modelId"));
        }
        let provider = match args.session_id {
            Some(id) => match self.sessions.get(&id) {
                Some(Slot::Ready(session)) => match &session.config.model {
                    Some(model) => Some(model.provider_id.clone()),
                    None => return reply.respond(crate::lody::Snapshot::default()),
                },
                _ => {
                    return reply.respond_with_error(crate::protocol::session_not_found(id));
                }
            },
            None => None,
        };
        let rpc = self.rpc.clone();
        let reading = Arc::clone(&self.rate_limits_read);
        let cancelled = reply.cancellation();
        self.spawn(async move {
            let result = tokio::select! {
                biased;
                _ = cancelled.cancelled() => Err(Error::request_cancelled()),
                guard = reading.lock() => {
                    let _guard = guard;
                    tokio::select! {
                        biased;
                        _ = cancelled.cancelled() => Err(Error::request_cancelled()),
                        result = crate::lody::rate_limits(&rpc, provider.as_deref()) => result,
                    }
                }
            };
            Work::RateLimits {
                reply: Some(reply),
                result,
            }
        });
        Ok(())
    }

    fn cancel(&mut self, notification: UntypedMessage) -> Result<(), Error> {
        if notification.method != "session/cancel" {
            return Ok(());
        }
        if self.protocol == ProtocolVersion::V2 {
            if let Ok(request) = params::<v2::CancelSessionNotification>(notification.params) {
                let id = request.session_id.to_string();
                if let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) {
                    let archive = self
                        .closing
                        .get(&id)
                        .is_some_and(|close| close.method == "session.archive");
                    s.cancel_v2(archive);
                    for (branch, turn) in s.stopping_turns() {
                        for interaction in self.interactions.values() {
                            if interaction.foreground(&id, branch, turn) {
                                interaction.token.cancel();
                            }
                        }
                    }
                    return self.drive_v2(id);
                }
                return self.cancel_child(id);
            }
            return Ok(());
        }
        let Ok(request) = params::<acp::CancelNotification>(notification.params) else {
            return Ok(());
        };
        let id = request.session_id.to_string();
        let Some(Slot::Ready(session)) = self.sessions.get_mut(&id) else {
            return Ok(());
        };
        if session.removal.is_some() || session.stopping {
            return Ok(());
        }
        if let Some(command) = &mut session.command {
            command.cancelled.cancel();
            if !command.compact {
                return Ok(());
            }
        }
        if let Some(prompt) = &mut session.prompt {
            prompt.cancelled = true;
            prompt.uploading.cancel();
            if prompt.cancelling || prompt.input.is_none() && prompt.goal.is_none() {
                return Ok(());
            }
        }
        if self.recovering || !self.rpc.ready() {
            return Ok(());
        }
        self.cancel_input(id);
        Ok(())
    }

    fn cancel_input(&mut self, id: String) {
        if self
            .closing
            .get(&id)
            .is_some_and(|close| close.method == "session.archive")
        {
            return;
        }
        let Some(Slot::Ready(session)) = self.sessions.get_mut(&id) else {
            return;
        };
        if session.stopping {
            return;
        }
        let conversation = session.projection.branch.clone();
        let (submission, cancel) = match &mut session.prompt {
            Some(prompt) => {
                if prompt.cancelling {
                    return;
                }
                let state = &session.projection;
                let scope = if !prompt.tracks_goal_run(&self.rpc) {
                    CancelScope::Branch
                } else if self.rpc.supports("session.goal.pause.run") {
                    CancelScope::Run
                } else if self.rpc.supports("session.stop.turnId") {
                    CancelScope::Turn
                } else {
                    CancelScope::Branch
                };
                let step = match &mut prompt.goal {
                    Some(run) => run.cancel(state.through, state.turn.as_deref(), scope),
                    None => prompt.cancel(state.turn.as_deref()),
                };
                let Some(step) = step else {
                    return;
                };
                prompt.cancelling = true;
                (Some(prompt.submission.clone()), step)
            }
            None => (None, Cancel::StopBranch),
        };
        session.stopping = true;
        let rpc = self.rpc.clone();
        self.spawn(async move {
            let mut paused = None;
            let result = match &cancel {
                Cancel::Pause(run) => {
                    let query = GoalQuery {
                        session_id: &id,
                        branch_id: &conversation,
                        objective: None,
                        run: *run,
                    };
                    match query.change(&rpc, ActionName::Pause).await {
                        Ok(sequence) => {
                            paused = Some(sequence);
                            Ok(Value::Null)
                        }
                        Err(error)
                            if query.run.is_some()
                                && error.data.as_ref().is_some_and(|data| {
                                    data["nativeAppError"] == "goal_run_not_active"
                                }) =>
                        {
                            paused = query.run;
                            Ok(Value::Null)
                        }
                        Err(error) => Err(error),
                    }
                }
                Cancel::Finish(_) => Ok(Value::Null),
                Cancel::Withdraw(input) => {
                    rpc.call(
                        "session.input.withdraw",
                        json!({"sessionId":id,"branchId":conversation,"inputId":input}),
                    )
                    .await
                }
                Cancel::StopTurn(_) if !rpc.supports("session.stop.turnId") => {
                    Err(Error::method_not_found())
                }
                Cancel::StopBranch | Cancel::StopTurn(_) => {
                    let request = prompts::StopRequest {
                        target: Target {
                            session_id: &id,
                            branch_id: &conversation,
                        },
                        turn_id: match &cancel {
                            Cancel::StopTurn(turn) => Some(turn),
                            _ => None,
                        },
                    };
                    match encode_native(request) {
                        Ok(params) => rpc.call("session.stop", params).await,
                        Err(error) => Err(error),
                    }
                }
            };
            Work::Cancelled {
                cancel,
                paused,
                id,
                submission,
                result,
            }
        });
    }

    async fn work(&mut self, generation: u64, work: Work) -> Result<(), Error> {
        if let Work::LoggedOut { providers, .. } = &work {
            self.authenticating.retain(|id| !providers.contains(id));
        }
        if generation != self.rpc.generation() {
            match work {
                Work::ChildCancel(..)
                | Work::Submitted { .. }
                | Work::PromptV2(_, prompts::Action::Cancel(_)) => {}
                Work::Created { reply, result, .. } => {
                    self.creating -= 1;
                    let mut error = rpc::unavailable();
                    if let Ok((created, _)) = result {
                        error = error.data(
                            json!({"code":"daemon_unavailable","sessionId":created.session_id}),
                        );
                    }
                    return reply.respond_with_error(error);
                }
                Work::Forked { reply, created, .. } => {
                    self.creating -= 1;
                    return self.finish_fork_v2(reply, created, Err(rpc::unavailable()));
                }
                Work::Initialized { reply, .. } => {
                    self.initializing = false;
                    return reply.respond_with_error(rpc::unavailable());
                }
                Work::Authenticated { .. } => {}
                Work::LoggedOut { reply, .. }
                | Work::Goal(_, _, reply, _)
                | Work::Providers { reply, .. }
                | Work::Response { reply, .. }
                | Work::ArchiveChecked(_, _, reply, _)
                | Work::ArchiveChanged(_, reply, _, _)
                | Work::Listed { reply, .. }
                | Work::History { reply, .. }
                | Work::Removed { reply, .. }
                | Work::Configured { reply, .. }
                | Work::RateLimits {
                    reply: Some(reply), ..
                } => {
                    return reply.respond_with_error(rpc::unavailable());
                }
                _ => return Ok(()),
            }
        }
        match work {
            Work::ChildCancel(root, child, request, result) => {
                if result.is_err()
                    && request.upgrade().is_some()
                    && let Some(Slot::Ready(s)) = self.sessions.get_mut(&root)
                {
                    if let Some(pending) = self.resumes.get_mut(&root) {
                        pending.child_warning(child, request);
                        self.check_resume_buffer(&root).await?;
                    } else {
                        s.send_child_update(
                            &self.cx,
                            &self.outbox,
                            &child,
                            prompts::cancellation_warning(),
                        )?;
                    }
                }
            }
            Work::Caught(root, child, signal, stopped) => {
                return self.caught(root, child, signal, stopped);
            }
            Work::HistoryUpdate(update) => update.publish(self),
            Work::Frame(id, frame) => return self.deliver_frame(&id, frame).await,
            Work::ImageFailed(id, key, stop) => {
                if !stop.is_cancelled()
                    && let Some(Slot::Ready(s)) = self.sessions.get_mut(&id)
                {
                    s.finish_image(&self.cx, &self.outbox, &id, &key)?;
                }
            }
            Work::LiveRead(id, token, snapshot, ack) => {
                if self.current_live_read(&id, token) {
                    self.apply_tool_live(&id, snapshot)?;
                }
                let _ = ack.send(());
            }
            Work::Switched(id, token, result) => return self.switched(id, token, result).await,
            Work::MemberApprovalDetail(ready) => return self.dispatch_member_approval(ready),
            Work::Resumed(id, token, result) => return self.finish_resume(id, token, result).await,
            Work::ResumeCleaned(id, token) => return self.resume_cleaned(&id, token).await,
            Work::PromptV2(id, action) => {
                #[cfg(feature = "testing")]
                if matches!(action, prompts::Action::Command(..)) {
                    crate::lookup_gate::pause(&format!("command-reply:{id}")).await;
                }
                #[cfg(feature = "testing")]
                if matches!(
                    action,
                    prompts::Action::Stopped(_, Err(_)) | prompts::Action::Delivered(_, _, Err(_))
                ) && crate::lookup_gate::pause(&format!("stop-error:{id}")).await
                {
                    while self.rpc.generation() == generation {
                        tokio::task::yield_now().await;
                    }
                }
                self.action_v2(id.clone(), action)?;
                self.check_resume_buffer(&id).await?;
            }
            Work::Suggestion(request, accepted) => self.suggestion(
                &request.session_id,
                &request.turn_id,
                suggestion::Update::Reply(accepted),
            )?,
            Work::Goal(id, owner, reply, result) => {
                let response = result.as_ref().map(crate::lody::goal).map_err(Clone::clone);
                if let Ok(read) = result
                    && let Some(Slot::Ready(session)) = self.sessions.get(&id)
                    && session.goal.owner == owner
                {
                    self.goal_read(&id, Some(read))?;
                }
                return reply.respond_with_result(response);
            }
            Work::GoalTurn(id, token, observation) => {
                if let Some(Slot::Ready(session)) = self.sessions.get_mut(&id)
                    && let Some(reading) = session.goal.reading.take_if(|r| r.token == token)
                    && let Some(run) = session.prompt.as_mut().and_then(|p| p.goal.as_mut())
                    && run.sequence == reading.run
                {
                    run.retry = false;
                    run.observation = Some(observation);
                    self.goal_read(&id, None)?;
                }
            }
            Work::GoalRefresh(id, token, result) => {
                let Some(Slot::Ready(session)) = self.sessions.get_mut(&id) else {
                    return Ok(());
                };
                let state = &mut session.goal;
                let Some(reading) = state.reading.take_if(|read| read.token == token) else {
                    return Ok(());
                };
                let at = reading.at;
                if let Some(sequence) = reading.run {
                    let Some(prompt) = &mut session.prompt else {
                        return Ok(());
                    };
                    let Some(run) = prompt
                        .goal
                        .as_mut()
                        .filter(|run| run.sequence == Some(sequence))
                    else {
                        return Ok(());
                    };
                    match result {
                        Ok(read) => {
                            let mut observation = goal::Observation {
                                through: read.current.through,
                                status: read.run.unwrap_or(GoalRun::Unknown),
                                outcome: None,
                            };
                            if let GoalRun::Stopped {
                                turn_id: Some(turn),
                            } = &observation.status
                                && !prompt.ended.contains_key(turn)
                            {
                                let turn = turn.clone();
                                let rpc = self.rpc.clone();
                                let branch = read.current.branch_id.clone();
                                state.reading = Some(reading);
                                self.goal_read(&id, Some(read.current))?;
                                self.spawn(async move {
                                    match read_goal_turn(&rpc, &id, &branch, &turn).await {
                                        Ok(outcome) => {
                                            observation.outcome = outcome;
                                            Work::GoalTurn(id, token, observation)
                                        }
                                        Err(error) => Work::GoalRefresh(id, token, Err(error)),
                                    }
                                });
                                return Ok(());
                            }
                            if observation.status == GoalRun::Active
                                && state.dirty <= observation.through
                            {
                                prompt.ended.clear();
                            }
                            run.retry = false;
                            run.observation = Some(observation);
                            return self.goal_read(&id, Some(read.current));
                        }
                        Err(error) if !prompt.cancelled && run.retry => {
                            session
                                .prompt
                                .take()
                                .unwrap()
                                .reply
                                .respond_with_error(error)?;
                            return self.goal_read(&id, None);
                        }
                        Err(_) => {
                            run.retry = true;
                            return self.goal_read(&id, None);
                        }
                    }
                }
                let result = result.map(|read| read.current);
                if self.protocol == ProtocolVersion::V2 {
                    if session.v2.switching.is_none()
                        && !self.resumes.contains_key(&id)
                        && (result.is_ok() || state.dirty > at)
                    {
                        self.goal_read(&id, result.ok())?;
                    }
                    return Ok(());
                }
                if let Err(error) = &result
                    && (state.stale() || state.retry)
                {
                    state.floor = state.floor.max(state.dirty);
                    state.read = None;
                    let retried = std::mem::take(&mut state.retry);
                    if session.prompt.as_ref().is_some_and(|p| {
                        !p.cancelled && p.goal.as_ref().is_some_and(|run| run.sequence.is_some())
                    }) {
                        if retried {
                            let prompt = session.prompt.take().unwrap();
                            return prompt.reply.respond_with_error(error.clone());
                        }
                        state.retry = true;
                    } else if state.dirty <= at {
                        state.dirty = 0;
                    }
                }
                self.goal_read(&id, result.ok())?;
            }
            Work::Providers {
                reply,
                mutating,
                result,
            } => {
                self.pending_provider_routes -= usize::from(mutating);
                match result {
                    Ok((value, changed)) => {
                        self.provider_routes_used |= changed;
                        reply.respond_with_result(Ok(value))?;
                    }
                    Err(error) => reply.respond_with_error(error)?,
                }
            }
            Work::Initialized {
                reply,
                session_title,
                result,
            } => {
                self.initializing = false;
                match result {
                    Ok(methods) => {
                        self.auth_methods = methods;
                        self.initialized = true;
                        if self.protocol == ProtocolVersion::V2 {
                            return reply.respond(self.initialize_v2(session_title));
                        }
                        reply.respond(
                            acp::InitializeResponse::new(self.protocol)
                                .agent_info(acp::Implementation::new("dimcode", &self.version))
                                .auth_methods(
                                    self.auth_methods
                                        .iter()
                                        .map(|method| method.value())
                                        .collect(),
                                )
                                .agent_capabilities(self.capabilities(session_title)),
                        )?;
                    }
                    Err(error) => reply.respond_with_error(error)?,
                }
            }
            Work::Authenticated { reply, provider } => {
                self.authenticating.remove(&provider);
                reply.flush_decision()?;
            }
            Work::LoggedOut { reply, result, .. } => reply.respond_with_result(result)?,
            Work::CheckSetup {
                id,
                token,
                changing_prompt,
                ack,
            } => {
                let valid = matches!(self.sessions.get(&id), Some(Slot::Loading(slot))
                    if slot.preparation == token && !self.closing.contains_key(&id)
                        && slot.waiters.iter().any(|w| !w.reply.cancellation().is_cancelled())
                        && (!changing_prompt || !slot.buffered.iter()
                            .any(|(method, params)| resume::default_changed(method, params))));
                let _ = ack.send(valid.then_some(()).ok_or_else(busy));
            }
            Work::Created {
                roots,
                reply,
                cwd,
                servers,
                result,
            } => {
                self.creating -= 1;
                match result {
                    Ok((created, route_admission)) => {
                        let added = match self.mcp.plan(&created.session_id, servers) {
                            Ok(added) => added,
                            Err(error) => return reply.respond_with_error(error),
                        };
                        self.interrupt_history(&created.session_id)?;
                        self.prepare(
                            created.session_id,
                            cwd,
                            Waiter {
                                reply,
                                kind: Preparation::New,
                            },
                            added,
                            (None, None, roots, self.rpc.clone()),
                            Some(route_admission),
                        )
                    }
                    Err(error) => reply.respond_with_error(error)?,
                }
            }
            Work::Forked {
                reply,
                created,
                result,
            } => {
                self.creating -= 1;
                self.finish_fork_v2(reply, created, result)?;
            }
            Work::History {
                id,
                reply,
                before,
                snapshot,
                result,
            } => {
                if reply.cancellation().is_cancelled() {
                    return reply.respond_with_error(Error::request_cancelled());
                }
                let Some(Slot::Ready(session)) = self.sessions.get_mut(&id) else {
                    return reply.respond_with_error(crate::protocol::session_not_found(id));
                };
                match result {
                    Ok(page) => {
                        if !session
                            .chain
                            .as_ref()
                            .is_some_and(|(current, _)| Arc::ptr_eq(current, &snapshot))
                        {
                            return reply.respond_with_error(invalid_cursor());
                        }
                        let top = before
                            .map(|before| before.saturating_sub(1))
                            .unwrap_or(page.through);
                        let low = page.before.unwrap_or(1);
                        if let Some(current) = session.before
                            && top + 1 >= current
                            && low < current
                        {
                            session.before = page.before;
                        }
                        for (source, update) in page.updates {
                            self.send_step(&id, update, source, Delivery::Page).await?;
                        }
                        reply.respond(HistoryPage {
                            through: page.through,
                            before: page.before,
                            complete: page.complete,
                        })?;
                    }
                    Err(error) => reply.respond_with_error(error)?,
                }
            }
            Work::Prepared {
                id,
                preparation,
                result,
            } => {
                let current = matches!(
                    self.sessions.get(&id),
                    Some(Slot::Loading(loading)) if loading.preparation == preparation
                );
                if !current {
                    return Ok(());
                }
                let Some(Slot::Loading(mut loading)) = self.sessions.remove(&id) else {
                    return Ok(());
                };
                let result = if loading.waiters.iter().all(|waiter| {
                    !matches!(waiter.kind, Preparation::New)
                        && waiter.reply.cancellation().is_cancelled()
                }) {
                    Err(Error::request_cancelled())
                } else {
                    result
                };
                match result {
                    Ok(mut prepared) => {
                        let load = loading.waiters.iter().position(|w| {
                            matches!(w.kind, Preparation::Load)
                                && !w.reply.cancellation().is_cancelled()
                        });
                        let replay = load.is_some();
                        let previous = loading.previous.as_deref().filter(|old| {
                            self.protocol == ProtocolVersion::V1
                                && old.projection.branch == prepared.branch
                        });
                        if let Some(index) = load
                            && previous.is_some()
                            && matches!(loading.waiters[0].kind, Preparation::Resume)
                        {
                            loading.waiters.swap(0, index);
                            self.prepare_history(id, loading, None);
                            return Ok(());
                        }
                        let previous = previous.filter(|_| !replay);
                        let resume = previous.is_some();
                        let gap = previous.is_some_and(|old| {
                            prepared
                                .child_low
                                .is_some_and(|low| low > old.projection.through + 1)
                        });
                        if let Some(old) = previous {
                            let child = prepared.history.last().expect("a history window");
                            let mut missing = missing_inputs(&child.events, old.projection.through);
                            missing.retain(|id| {
                                !old.projection.inputs.contains_key(id)
                                    && !old.projection.silent_inputs.contains(id)
                            });
                            prepared.child_low = child.gap(&missing).or(prepared.child_low);
                        }
                        let provider_moved = loading.previous.as_ref().is_some_and(|previous| {
                            let model = previous.config.model.as_ref();
                            provider_changed(
                                model.map(|m| m.provider_id.as_str()),
                                &prepared.config,
                            )
                        });
                        let branch = prepared.branch.clone();
                        let before = delivered(loading.previous.as_deref(), &prepared, replay);
                        let complete = before.is_none() && prepared.chain.reaches_root;
                        let chain_through = prepared.cursor_through();
                        let chain = Arc::new(LoadedHistory {
                            chain: prepared.chain,
                            before,
                            through: chain_through,
                        });
                        let mut tools = ShownTools::default();
                        if let Some(previous) = &mut loading.previous
                            && let Some(turn) = previous.suggestion.clear()
                        {
                            self.outbox.suggestion(&self.cx, &id, &turn, None)?;
                        }
                        let mut session = Session {
                            goal: goal::State::new(preparation),
                            grantable: prepared.grantable,
                            agent_id: prepared.agent_id,
                            model_through: prepared.model_through,
                            usage_scope: self.declarations.usage.then(|| {
                                loading
                                    .previous
                                    .as_mut()
                                    .and_then(|s| s.usage_scope.take())
                                    .unwrap_or_else(|| {
                                        crate::lody::UsageScope::new(
                                            self.protocol == ProtocolVersion::V2,
                                        )
                                    })
                            }),
                            before,
                            subagents: loading
                                .previous
                                .as_mut()
                                .map(|previous| std::mem::take(&mut previous.subagents))
                                .unwrap_or_default(),
                            ..resume::replay_session(
                                &branch,
                                loading.cwd,
                                prepared.config,
                                self.declarations.fork_at_turn,
                                self.compaction_updates,
                            )
                        };
                        session.v2.subagents.cancel_supported =
                            self.rpc.supports(prompts::subagents::CANCEL);
                        session.v2.directories =
                            (!loading.roots.is_empty()).then_some(DirectoryNotice::Requested);
                        session.v2.activity.config_through = prepared.through;
                        if let Some(scope) = &mut session.usage_scope {
                            scope.resume(prepared.directory, &branch, prepared.through);
                        }
                        let mut segments = prepared.history;
                        if resume {
                            segments.drain(..segments.len() - 1);
                            let old = loading.previous.take().unwrap();
                            session.projection = old.projection;
                            session.projection.cwd = session.cwd.clone().into();
                            tools = old.chain.expect("v1 history").1;
                            if gap {
                                session
                                    .projection
                                    .restart_output(&segments[0].events, prepared.turn.as_ref());
                            }
                        }
                        let mut current_turn = prepared.turn.map(|turn| turn.turn_id);
                        let inherited = segments.len() > 1;
                        let mut entered = session.projection.branch.clone();
                        for segment in &mut segments {
                            if segment.branch != entered {
                                session.projection.enter_branch(segment.branch.clone());
                                if inherited {
                                    session.subagents.enter_branch();
                                }
                                entered = segment.branch.clone();
                            }
                            session.projection.inputs.extend(segment.inputs.drain());
                            for (index, event) in segment.events.iter().enumerate() {
                                if index % 32 == 0 {
                                    tokio::task::yield_now().await;
                                }
                                if segment.branch == branch && self.protocol == ProtocolVersion::V2
                                {
                                    session.v2.track_tools(
                                        &branch,
                                        current_turn.as_deref(),
                                        &event.id,
                                        &event.content,
                                    );
                                }
                                let snapshots =
                                    session.subagents.event(&id, &segment.branch, event);
                                if self.declarations.subagents {
                                    for snapshot in snapshots {
                                        self.replay_notify("_lody/subagents/event", snapshot)
                                            .await?;
                                    }
                                }
                                if resume {
                                    continue;
                                }
                                let updates = session.projection.event(event);
                                if replay
                                    && loading
                                        .waiters
                                        .iter()
                                        .any(|waiter| !waiter.reply.cancellation().is_cancelled())
                                {
                                    for update in updates {
                                        let source = ToolSource::of(event, segment.offset);
                                        let sink = Delivery::Load(&mut tools);
                                        self.send_step(&id, update, source, sink).await?;
                                    }
                                }
                            }
                        }
                        if !resume {
                            session.projection.turn = current_turn.take();
                            session.projection.through = prepared.through;
                            if let Some(output) = &prepared.output {
                                session.projection.active_output(output);
                            }
                            for task in prepared.tasks {
                                let update = session.projection.pending_exec(&task);
                                if replay {
                                    let sink = Delivery::Load(&mut tools);
                                    self.send_step(&id, update, ToolSource::Other, sink).await?;
                                }
                            }
                        }
                        for input in prepared.inputs {
                            if self.protocol == ProtocolVersion::V1 {
                                session
                                    .projection
                                    .remember_input(input.input_id, input.user);
                            } else {
                                session.projection.pending_input(input);
                            }
                        }
                        for request in prepared.delegations {
                            let snapshot = session.subagents.pending(&id, &branch, &request);
                            if self.declarations.subagents {
                                self.replay_notify("_lody/subagents/event", snapshot)
                                    .await?;
                            }
                        }
                        for snapshot in prepared.question_live {
                            session.v2.live.accept(snapshot);
                        }
                        session.merge_questions(prepared.questions);
                        session.chain = Some((chain, tools));
                        let opened = (self.protocol == ProtocolVersion::V2).then(|| {
                            let meta = crate::lody::model_capabilities_v2(
                                &session.config,
                                session.agent_id.as_deref(),
                                self.declarations.model_capabilities,
                            );
                            let commands = crate::commands::v2_commands(&session.config);
                            session.v2.adopt_progress(&session.projection);
                            session.v2.bind_view(&session.projection.branch);
                            session.v2.available_commands = commands.clone();
                            v2::NewSessionResponse::new(id.clone())
                                .config_options(session.config_reply_v2())
                                .available_commands(commands)
                                .meta(meta)
                        });
                        let state = if opened.is_some() {
                            Default::default()
                        } else {
                            session.config.response()
                        };
                        let lody = self
                            .declarations
                            .model_capabilities
                            .then(|| {
                                crate::lody::model_capabilities(
                                    &session.config,
                                    session.agent_id.as_deref(),
                                )
                            })
                            .flatten();
                        self.sessions
                            .insert(id.clone(), Slot::Ready(Box::new(session)));
                        if provider_moved {
                            self.rate_limits_refresh(&id);
                        }
                        self.commands(&id)?;
                        let v2_initial = if opened.is_some() {
                            Some((
                                prepared.goal,
                                prepared.title,
                                prepared.title_revision,
                                prepared.title_source,
                            ))
                        } else {
                            self.goal_read(&id, prepared.goal)?;
                            if prepared.title_revision > 0 {
                                self.title(
                                    &id,
                                    prepared.title,
                                    prepared.title_revision,
                                    prepared.title_source,
                                )
                                .await?;
                            }
                            None
                        };
                        let mut meta = if before.is_some() || !complete {
                            history(chain_through, before, complete, false)
                        } else {
                            acp::Meta::new()
                        };
                        if let Some(lody) = &lody {
                            meta.extend(crate::protocol::lody(lody.clone()));
                        }
                        let meta = (!meta.is_empty()).then_some(meta);
                        for waiter in loading.waiters {
                            if !matches!(waiter.kind, Preparation::New)
                                && waiter.reply.cancellation().is_cancelled()
                            {
                                waiter
                                    .reply
                                    .respond_with_error(Error::request_cancelled())?;
                                continue;
                            }
                            if let Some(opened) = &opened {
                                waiter.reply.respond(opened)?;
                                continue;
                            }
                            match waiter.kind {
                                Preparation::New => waiter.reply.respond(
                                    acp::NewSessionResponse::new(id.clone())
                                        .modes(state.modes.clone())
                                        .config_options(state.config_options.clone())
                                        .meta(meta.clone()),
                                )?,
                                Preparation::Load => waiter.reply.respond(
                                    acp::LoadSessionResponse::new()
                                        .modes(state.modes.clone())
                                        .config_options(state.config_options.clone())
                                        .meta(meta.clone()),
                                )?,
                                Preparation::Resume => waiter.reply.respond(
                                    acp::ResumeSessionResponse::new()
                                        .modes(state.modes.clone())
                                        .config_options(state.config_options.clone())
                                        .meta(meta.clone()),
                                )?,
                            }
                        }
                        if let Some((goal, title, title_revision, title_source)) = v2_initial {
                            if let Some(read) = goal {
                                if read.goal.is_some() {
                                    self.goal_read(&id, Some(read))?;
                                } else if let Some(Slot::Ready(session)) =
                                    self.sessions.get_mut(&id)
                                {
                                    session.goal.adopt(read);
                                }
                            } else {
                                self.goal_settle(&id, None)?;
                            }
                            if title_revision > 0 {
                                self.title(&id, title, title_revision, title_source).await?;
                            }
                        }
                        if resume {
                            self.catch_up(&id, segments.pop().unwrap(), None).await?;
                        }
                        if gap && let Some(Slot::Ready(session)) = self.sessions.get_mut(&id) {
                            session.projection.turn = current_turn;
                            session.projection.through = prepared.through;
                            if let Some(output) = prepared.output {
                                session.projection.active_output(&output);
                            }
                        }
                        self.apply_live_set(&id, loading.live);
                        self.replay_notices(loading.buffered).await?;
                        self.interaction_state(&id)?;
                        self.questions(&id);
                        self.usage(&id);
                    }
                    Err(mut error) => {
                        let buffered = loading.buffered;
                        if loading.mcp_added {
                            let released = self.mcp.release(&id);
                            self.tasks.spawn(released);
                            if let Some(Value::Object(data)) = &mut error.data {
                                data.insert("sessionId".into(), json!(id));
                            } else {
                                error.data = Some(json!({"sessionId":id}));
                            }
                        }
                        if let Some(mut previous) = loading.previous {
                            previous.goal.owner = preparation;
                            previous.goal.reading = None;
                            self.sessions.insert(id.clone(), Slot::Ready(previous));
                            self.apply_live_set(&id, loading.live);
                            self.goal_read(&id, None)?;
                        } else if error.code != agent_client_protocol::ErrorCode::RESOURCE_NOT_FOUND
                            && !error.data.as_ref().is_some_and(|data| {
                                matches!(
                                    data["nativeAppError"].as_str(),
                                    Some(
                                        "session_config_mismatch"
                                            | "provider_route_conflict"
                                            | "provider_route_unavailable"
                                            | "provider_route_disabled"
                                    )
                                )
                            })
                        {
                            let rpc = self.rpc.clone();
                            let detached = id.clone();
                            self.tasks.spawn(async move {
                                let _ = rpc
                                    .call("session.detach", json!({"sessionId":detached}))
                                    .await;
                            });
                        }
                        for waiter in loading.waiters {
                            waiter.reply.respond_with_error(error.clone())?;
                        }
                        self.replay_notices(buffered).await?;
                        self.questions(&id);
                    }
                }
            }
            Work::Submitted {
                id,
                submission,
                result,
                sent,
            } => {
                let Some(Slot::Ready(session)) = self.sessions.get_mut(&id) else {
                    return Ok(());
                };
                if session
                    .prompt
                    .as_ref()
                    .is_some_and(|prompt| prompt.submission == submission)
                {
                    match result {
                        Ok(Submission::Goal(sequence)) => {
                            let prompt = session.prompt.as_mut().unwrap();
                            prompt.goal.as_mut().unwrap().accept(sequence);
                            session.goal.dirty = session.goal.dirty.max(sequence);
                            self.goal_read(&id, None)?;
                        }
                        Ok(Submission::Input(input)) => {
                            let prompt = session.prompt.as_mut().unwrap();
                            if prompt.input.is_none()
                                && let Some(finish) =
                                    prompt.accepted(input, &mut session.projection)
                            {
                                if prompt.cancelling {
                                    prompt.terminal = Some(finish);
                                } else {
                                    let prompt = session.prompt.take().unwrap();
                                    return self.reply_prompt(&id, prompt, finish);
                                }
                            }
                            if !self.recovering
                                && self.rpc.ready()
                                && session
                                    .prompt
                                    .as_ref()
                                    .is_some_and(|prompt| prompt.cancelled && !prompt.cancelling)
                            {
                                self.cancel_input(id);
                            }
                        }
                        Err(error) => {
                            if sent
                                && error
                                    .data
                                    .as_ref()
                                    .is_some_and(|data| data["code"] == "daemon_unavailable")
                            {
                                return Ok(());
                            }
                            let prompt = session.prompt.take().unwrap();
                            let rejected = !sent || prompt.admission.write.outcome_known();
                            if prompt.cancelled {
                                prompt.reply.respond(cancelled_prompt(
                                    prompt.goal.is_some() && !rejected,
                                ))?;
                            } else if !rejected {
                                prompt.reply.respond_with_error(submission_unknown(
                                    &id,
                                    &prompt.submission,
                                ))?;
                            } else if error
                                .data
                                .as_ref()
                                .is_some_and(|data| data["nativeAppError"] == "input_blocked")
                            {
                                let message =
                                    crate::projection::notice_id("refusal", &prompt.submission);
                                let chunk = acp::ContentChunk::new(acp::ContentBlock::Text(
                                    acp::TextContent::new(error.message),
                                ))
                                .message_id(message.as_str());
                                self.update(&id, acp::SessionUpdate::AgentMessageChunk(chunk))
                                    .await?;
                                prompt
                                    .reply
                                    .respond(acp::PromptResponse::new(acp::StopReason::Refusal))?;
                            } else {
                                prompt.reply.respond_with_error(error)?;
                            }
                        }
                    }
                }
            }
            Work::Cancelled {
                cancel,
                paused,
                id,
                submission,
                result,
            } => {
                let Some(Slot::Ready(session)) = self.sessions.get_mut(&id) else {
                    return Ok(());
                };
                session.stopping = false;
                if let Some(prompt) = &mut session.prompt
                    && submission.as_ref() == Some(&prompt.submission)
                {
                    prompt.cancelling = false;
                    let deleted = result.as_ref().is_ok_and(|v| v["status"] == "deleted");
                    let finish = if let Some(run) = &mut prompt.goal {
                        run.paused = paused.or(run.paused);
                        if let (Cancel::Withdraw(id), true) = (&cancel, deleted) {
                            run.deleted(id, None);
                        }
                        matches!(cancel, Cancel::Finish(_))
                    } else {
                        deleted
                            || prompt.terminal.is_some()
                            || matches!(cancel, Cancel::Finish(_))
                            || matches!(cancel, Cancel::StopBranch) && prompt.turn.is_none()
                    };
                    if result.is_err() || finish {
                        let unknown = result.is_err() || matches!(cancel, Cancel::Finish(true));
                        let prompt = session.prompt.take().unwrap();
                        prompt.reply.respond(cancelled_prompt(unknown))?;
                    } else if prompt.goal.is_none()
                        && prompt.cancelled
                        && !self.recovering
                        && self.rpc.ready()
                    {
                        self.cancel_input(id.clone());
                    }
                    self.goal_read(&id, None)?;
                }
                self.remove(&id);
                self.questions(&id);
            }
            Work::ArchiveChanged(id, reply, archive, result) => {
                return match result {
                    Err(error) => reply.respond_with_error(self.archive_error(id, error)),
                    Ok(_) => self.archive_reply(reply, archive),
                };
            }
            Work::ArchiveChecked(id, check, reply, clients) => {
                let Some(Slot::Ready(session)) = self.sessions.get_mut(&id) else {
                    return reply.respond_with_error(busy());
                };
                if session.archive_check != Some(check) {
                    return reply.respond_with_error(busy());
                }
                session.archive_check = None;
                return match clients {
                    Ok(Some(1))
                        if !self.closing.contains_key(&id) && !self.resumes.contains_key(&id) =>
                    {
                        self.close_open(id, "session.archive", reply)
                    }
                    Ok(_) => reply.respond_with_error(busy()),
                    Err(e) => reply.respond_with_error(e),
                };
            }
            Work::CloseDeadline(id, deadline) => {
                let Some(close) = self.closing.get_mut(&id) else {
                    return Ok(());
                };
                let error = Error::new(-32001, "Session close timed out");
                if close
                    .queued
                    .as_ref()
                    .is_some_and(|(_, _, at)| *at == deadline)
                {
                    close.queued.take().unwrap().1.respond_with_error(busy())?;
                }
                if close.deadline == deadline {
                    if close.stage == CloseStage::Sent && close.method != "session.delete" {
                        for reply in close.replies.drain(..) {
                            reply.respond_with_error(error.clone())?;
                        }
                        return Ok(());
                    }
                    if let Some(Slot::Ready(s)) = self.sessions.get_mut(&id) {
                        s.v2.close_timeout(&id)?;
                        if s.v2.switching.as_ref().is_some_and(resume::Switch::closed) {
                            for update in s.closed_v2(&id)? {
                                self.update_v2(&id, update)?;
                            }
                            self.sessions.remove(&id);
                            self.mcp.forget(&id);
                        }
                    }
                    self.finish_close(&id, Err(error))?;
                    self.drive_v2(id)?;
                }
            }
            Work::Closed { id, stop, result } => {
                if stop.is_cancelled() {
                    return Ok(());
                }
                if let Some(close) = self.closing.get_mut(&id) {
                    close.stage = CloseStage::Acknowledged;
                    if close.method != "session.delete"
                        && result.is_ok()
                        && self.sessions.contains_key(&id)
                    {
                        let archive =
                            close.method == "session.archive" && !close.replies.is_empty();
                        let deadline = close.deadline;
                        self.release_interactions(&id);
                        let v2 = self.protocol == ProtocolVersion::V2;
                        if let Some(Slot::Ready(mut s)) = self.sessions.remove(&id) {
                            if v2 {
                                for update in s.closed_v2(&id)? {
                                    self.update_v2(&id, update)?;
                                }
                            } else {
                                s.cancel_pending(None)?;
                            }
                        }
                        if archive {
                            let args = encode_native(SessionId { session_id: &id })?;
                            let rpc = self.rpc.clone();
                            self.spawn(async move {
                                let result = tokio::select! {
                                    biased;
                                    () = stop.cancelled() => Err(busy()),
                                    () = tokio::time::sleep_until(deadline) => Err(Error::new(-32001, "Session close timed out")),
                                    result = rpc.call("session.archive", args) => result,
                                };
                                Work::Closed { id, stop, result }
                            });
                            return Ok(());
                        }
                    }
                    if result.is_err() || !self.sessions.contains_key(&id) {
                        self.finish_close(&id, result.map(|_| ()))?;
                    }
                }
            }
            Work::Removed {
                id,
                method,
                reply,
                result,
            } => match result {
                Ok(_) => {
                    if self.protocol == ProtocolVersion::V2 {
                        return reply.respond(v2::DeleteSessionResponse::new());
                    }
                    self.mcp.forget(&id);
                    self.release_interactions(&id);
                    if let Some(Slot::Ready(mut session)) = self.sessions.remove(&id) {
                        session.cancel_pending(None)?;
                    }
                    match method {
                        "session.close" => reply.respond(acp::CloseSessionResponse::new())?,
                        _ => reply.respond(acp::DeleteSessionResponse::new())?,
                    }
                }
                Err(error) => {
                    if let Some(Slot::Ready(session)) = self.sessions.get_mut(&id) {
                        session.removal = None;
                    }
                    reply.respond_with_error(error)?;
                }
            },
            Work::Configured {
                id,
                reply,
                mode,
                cursor,
                result,
                refreshed,
            } => {
                let Some(cursor) = cursor else {
                    return reply.respond_with_result(result.and_then(|updated| {
                        encode_native(acp::SetSessionConfigOptionResponse::new(
                            updated.config.options(),
                        ))
                    }));
                };
                let Some(Slot::Ready(session)) = self.sessions.get_mut(&id) else {
                    return reply.respond_with_error(self.missing(id));
                };
                session.configuring = false;
                let drive_after_fork = std::mem::take(&mut session.v2.after_fork_configuring);
                if self.protocol == ProtocolVersion::V2
                    && cursor.branch != session.projection.branch
                {
                    reply.respond_with_error(busy())?;
                    if drive_after_fork {
                        return self.drive_prompts_v2(id);
                    }
                    return Ok(());
                }
                let (mut config, through, error) = match result {
                    Ok(updated) => (updated.config, updated.model_through, None),
                    Err(error) => {
                        let Some(current) =
                            refreshed.filter(|r| r.branch == session.projection.branch)
                        else {
                            reply.respond_with_error(error)?;
                            self.commands(&id)?;
                            if drive_after_fork {
                                self.drive_prompts_v2(id)?;
                            }
                            return Ok(());
                        };
                        (current.config, current.model_through, Some(error))
                    }
                };
                if cursor.policy_revision != session.policy_revision
                    && config.preset.is_some()
                    && session.config.preset.is_some()
                {
                    config.preset = session.config.preset;
                }
                match through {
                    Some(sequence) if sequence >= session.model_through => {
                        session.model_through = sequence
                    }
                    None if error.is_none() && cursor.model_through == session.model_through => {}
                    _ => config.model.clone_from(&session.config.model),
                }
                let before_model = session
                    .config
                    .model
                    .as_ref()
                    .map(|model| (model.provider_id.clone(), model.model_id.clone()));
                let provider_moved = replace_config(session, config);
                let model_moved = session
                    .config
                    .model
                    .as_ref()
                    .map(|model| (&model.provider_id, &model.model_id))
                    != before_model.as_ref().map(|(provider, id)| (provider, id));
                let current_mode = session.config.preset.filter(|_| mode && error.is_none());
                if let Some(error) = error {
                    reply.respond_with_error(error)?;
                } else if self.protocol == ProtocolVersion::V2 {
                    reply.respond(v2::SetSessionConfigOptionResponse::new(
                        session.config_reply_v2(),
                    ))?;
                } else if mode {
                    reply.respond(acp::SetSessionModeResponse::new())?;
                } else {
                    reply.respond(acp::SetSessionConfigOptionResponse::new(
                        session.config.options(),
                    ))?;
                }
                self.update_configured(&id).await?;
                if let Some(mode) = current_mode {
                    self.update(
                        &id,
                        acp::SessionUpdate::CurrentModeUpdate(acp::CurrentModeUpdate::new(
                            crate::config::mode(mode),
                        )),
                    )
                    .await?;
                }
                if self.protocol == ProtocolVersion::V2 && model_moved {
                    self.usage(&id);
                }
                if provider_moved {
                    self.rate_limits_refresh(&id);
                }
                self.commands(&id)?;
                if drive_after_fork {
                    self.drive_prompts_v2(id)?;
                }
            }
            Work::Answer {
                stop,
                key,
                method,
                args,
            } => {
                if self.interactions.contains_key(&key)
                    && !stop.is_cancelled()
                    && let Some(args) = args
                {
                    let rpc = self.rpc.clone();
                    self.spawn_generation(generation, async move {
                        Work::AnswerResult {
                            stop,
                            key,
                            result: rpc.call(method, args).await,
                        }
                    });
                }
            }
            Work::AnswerResult { stop, key, result } => {
                let Err(error) = result else {
                    return Ok(());
                };
                #[cfg(feature = "testing")]
                let gate = format!("answer:{}", error.message);
                if !stop.is_cancelled()
                    && crate::interaction::retryable(&error)
                    && let Some(interaction) = self.interactions.get_mut(&key)
                    && interaction.token.sent.get() == Some(&true)
                {
                    let session = interaction.session.clone();
                    interaction.token.cancel();
                    if interaction.approval.is_some() {
                        interaction.reopen = true;
                        self.refused.insert(key, (session.clone(), error.message));
                    } else {
                        self.interactions.remove(&key);
                    }
                    self.questions(&session);
                }
                #[cfg(feature = "testing")]
                crate::lookup_gate::pause(&gate).await;
            }
            Work::Command {
                id,
                command_id,
                result,
            } => {
                let Some(Slot::Ready(session)) = self.sessions.get_mut(&id) else {
                    return Ok(());
                };
                if !session
                    .command
                    .as_ref()
                    .is_some_and(|command| command.id == command_id)
                {
                    return Ok(());
                }
                let command = session.command.take().unwrap();
                let mut cancelled = command.cancelled.is_cancelled();
                let text = match result {
                    Ok(text) => text,
                    Err(error)
                        if error.code == agent_client_protocol::ErrorCode::REQUEST_CANCELLED =>
                    {
                        cancelled = true;
                        None
                    }
                    Err(error) => match error
                        .data
                        .as_ref()
                        .and_then(|data| data["nativeAppError"].as_str())
                    {
                        Some("compaction_cancelled") => {
                            cancelled = true;
                            None
                        }
                        Some("compaction_failed") => None,
                        _ => Some(format!("Command failed: {}", error.message)),
                    },
                };
                if let Some(text) = text {
                    let message = crate::projection::notice_id("command", &command_id.to_string());
                    let chunk = acp::ContentChunk::new(acp::ContentBlock::Text(
                        acp::TextContent::new(text),
                    ))
                    .message_id(message.as_str());
                    self.update(&id, acp::SessionUpdate::AgentMessageChunk(chunk))
                        .await?;
                }
                command
                    .reply
                    .respond(acp::PromptResponse::new(if cancelled {
                        acp::StopReason::Cancelled
                    } else {
                        acp::StopReason::EndTurn
                    }))?;
            }
            Work::Usage {
                id,
                branch,
                token,
                result,
            } => {
                if self.protocol == ProtocolVersion::V2 {
                    return self.usage_v2(&id, &branch, token, result).await;
                }
                if let Some(Slot::Ready(session)) = self.sessions.get_mut(&id) {
                    session.usage_pending = None;
                }
                if let Ok(value) = result
                    && self.sessions.contains_key(&id)
                    && let Some((used, size)) = usage_totals(value)?
                {
                    self.update(
                        &id,
                        acp::SessionUpdate::UsageUpdate(acp::UsageUpdate::new(used, size)),
                    )
                    .await?;
                }
            }
            Work::RateLimits { reply, result } => match reply {
                Some(reply) => reply.respond_with_result(result)?,
                None => {
                    self.rate_limits.scheduled = false;
                    if let Ok(snapshot) = &result
                        && !snapshot.rate_limits.is_empty()
                    {
                        self.outbox.notify(
                            &self.cx,
                            "_lody/rate_limits/update",
                            serde_json::to_value(snapshot).map_err(|_| Error::internal_error())?,
                        )?;
                    }
                    if std::mem::take(&mut self.rate_limits.again) {
                        self.start_rate_limits_read();
                    }
                }
            },
            Work::Recovered { id, result } => {
                if let Err(error) = &result
                    && error
                        .data
                        .as_ref()
                        .is_some_and(|data| data["code"] == "daemon_unavailable")
                {
                    return self.fail_connection();
                }
                self.recovering_sessions -= 1;
                let Some(Slot::Ready(session)) = self.sessions.get_mut(&id) else {
                    self.finish_recovery();
                    return Ok(());
                };
                let buffered = std::mem::take(session.recovery.as_mut().unwrap());
                let goal = match result {
                    Ok(recovered) => {
                        let RecoveredSession {
                            prepared,
                            input,
                            prompt_turn,
                            goal_inputs,
                        } = *recovered;
                        let moved = session.projection.branch != prepared.branch;
                        if let Some(prompt) = session.prompt.take_if(|p| {
                            p.goal.as_ref().is_some_and(|run| {
                                moved || run.sequence.is_none() || p.cancel_uncertain
                            })
                        }) {
                            let unknown = submission_unknown(&id, &prompt.submission);
                            let result = prompt.cancelled.then(|| cancelled_prompt(true));
                            prompt.reply.respond_with_result(result.ok_or(unknown))?;
                        }
                        self.next_preparation += 1;
                        session.goal = goal::State::new(self.next_preparation);
                        session.grantable = prepared.grantable;
                        let streamed = if prepared.continues(session) {
                            session.projection.take_streamed_text()
                        } else {
                            None
                        };
                        let previous_through = session.projection.through;
                        let before = delivered(Some(&**session), &prepared, false);
                        let complete = before.is_none() && prepared.chain.reaches_root;
                        let chain_through = prepared.cursor_through();
                        let (snapshot, tools) = session.chain.as_mut().expect("v1 history");
                        if moved {
                            tools.clear();
                        }
                        *snapshot = Arc::new(LoadedHistory {
                            chain: prepared.chain,
                            before,
                            through: chain_through,
                        });
                        session.before = before;
                        let previous_through = if moved { 0 } else { previous_through };
                        let branch = prepared.branch.clone();
                        if let Some(scope) = &mut session.usage_scope {
                            scope.resume(prepared.directory, &branch, prepared.through);
                        }
                        session.projection = Projection::new(
                            branch.clone(),
                            session.cwd.clone(),
                            self.compaction_updates,
                        );
                        session.questions = dim_client::question::Pending::default();
                        session.question_through.clear();
                        let title = prepared.title;
                        let title_revision = prepared.title_revision;
                        let title_source = prepared.title_source;
                        let provider_moved = replace_config(session, prepared.config);
                        session.model_through = prepared.model_through;
                        let child = prepared
                            .history
                            .into_iter()
                            .next_back()
                            .expect("a history window");
                        for snapshot in prepared.question_live {
                            session.v2.live.accept(snapshot);
                        }
                        session.merge_questions(prepared.questions);
                        if let Some(prompt) = &mut session.prompt
                            && let Some(input) = input
                            && let Some(finish) = prompt.accepted(input, &mut session.projection)
                        {
                            prompt.terminal = Some(finish);
                        }
                        if let Some(prompt) = &mut session.prompt
                            && let Some(read) = prompt_turn
                        {
                            if read.input_deleted {
                                prompt.terminal = Some(Ok(cancelled_prompt(false)));
                            } else if let Some(turn) = read.turn {
                                prompt.turn = Some(turn.turn_id.clone());
                                prompt.input_state = goal::Input::Consumed;
                                let mut model = LastModel::default();
                                for event in &child.events {
                                    model.event(&event.content, Some(&turn.turn_id));
                                }
                                prompt.model = model;
                                if let Some(outcome) = turn.outcome {
                                    prompt.terminal = Some(prompt_outcome(
                                        prompt.cancelled,
                                        &outcome,
                                        prompt.model.failure(&turn.turn_id, &outcome),
                                    ));
                                } else if turn.ended {
                                    prompt.terminal = Some(Err(Error::new(-32001,"The accepted input's turn outcome is unavailable").data(json!({"code":"turn_outcome_unavailable","inputId":prompt.input,"turnId":turn.turn_id}))));
                                }
                            }
                        }
                        if moved
                            && let Some(prompt) = &mut session.prompt
                            && prompt.terminal.is_none()
                            && prompt.input.is_some()
                        {
                            prompt.terminal =
                                Some(Err(submission_unknown(&id, &prompt.submission)));
                        }
                        session.projection.enter_branch(branch.clone());
                        session
                            .projection
                            .restart_output(&child.events, prepared.turn.as_ref());
                        let current_turn = prepared.turn.map(|turn| turn.turn_id);
                        if let Some(prompt) = &mut session.prompt {
                            if let Some(run) = &mut prompt.goal {
                                run.recovered = true;
                                run.observation = None;
                                run.retry = false;
                                if run.turn != current_turn {
                                    run.turn = None;
                                }
                                session.projection.turn = current_turn.clone();
                                session.goal.dirty = run.sequence.unwrap_or_default();
                                session.goal.retry = prepared.goal.is_none()
                                    && !(run.driving && self.rpc.supports("session.goal.get.run"));
                            } else {
                                prompt.recovered = true;
                            }
                        }
                        session.projection.through = previous_through;
                        let mut snapshots = Vec::new();
                        for event in &child.events {
                            snapshots.extend(session.subagents.event(&id, &branch, event));
                        }
                        for request in prepared.delegations {
                            snapshots.push(session.subagents.pending(&id, &branch, &request));
                        }
                        if self.declarations.subagents {
                            for snapshot in snapshots {
                                self.outbox
                                    .notify(&self.cx, "_lody/subagents/event", snapshot)?;
                            }
                        }
                        self.catch_up(&id, child, streamed).await?;
                        if let Some(Slot::Ready(session)) = self.sessions.get_mut(&id) {
                            session.recovery = None;
                            if let Some(run) = session.prompt.as_mut().and_then(|p| p.goal.as_mut())
                            {
                                for (old, latest, read) in goal_inputs {
                                    run.restore_input(&old, latest, read, current_turn.as_deref());
                                }
                            }
                            session.projection.turn = current_turn;
                            if let Some(output) = prepared.output {
                                session.projection.active_output(&output);
                            }
                            for input in prepared.inputs {
                                session
                                    .projection
                                    .remember_input(input.input_id, input.user);
                            }
                            for task in prepared.tasks {
                                let update = session.projection.pending_exec(&task);
                                self.outbox.notify(
                                    &self.cx,
                                    "session/update",
                                    crate::projection::notification(&id, update),
                                )?;
                            }
                            session.projection.through = prepared.through;
                            if session.prompt.as_ref().is_some_and(|prompt| {
                                prompt.goal.is_none()
                                    && prompt.terminal.is_some()
                                    && !prompt.cancelling
                            }) {
                                let mut prompt = session.prompt.take().unwrap();
                                prompt
                                    .reply
                                    .respond_with_result(prompt.terminal.take().unwrap())?;
                            } else if session.prompt.as_ref().is_some_and(|prompt| {
                                prompt.input.is_none() && prompt.goal.is_none()
                            }) {
                                let prompt = session.prompt.take().unwrap();
                                if prompt.cancelled {
                                    prompt.reply.respond(cancelled_prompt(true))?;
                                } else {
                                    prompt.reply.respond_with_error(submission_unknown(
                                        &id,
                                        &prompt.submission,
                                    ))?;
                                }
                            } else if session
                                .prompt
                                .as_ref()
                                .is_some_and(|prompt| prompt.cancel_uncertain)
                            {
                                let prompt = session.prompt.take().unwrap();
                                prompt.reply.respond(cancelled_prompt(true))?;
                            }
                        }
                        self.title(&id, title, title_revision, title_source).await?;
                        self.commands(&id)?;
                        if let Some(Slot::Ready(session)) = self.sessions.get(&id) {
                            self.update(
                                &id,
                                acp::SessionUpdate::ConfigOptionUpdate(
                                    acp::ConfigOptionUpdate::new(session.config.options())
                                        .meta(history(chain_through, before, complete, true)),
                                ),
                            )
                            .await?;
                        }
                        if provider_moved {
                            self.rate_limits_refresh(&id);
                        }
                        prepared.goal
                    }
                    Err(error) => {
                        if let Some(prompt) = session.prompt.take() {
                            if prompt.cancelled {
                                prompt.reply.respond(cancelled_prompt(true))?;
                            } else {
                                prompt.reply.respond_with_error(error)?;
                            }
                        }
                        self.sessions.remove(&id);
                        self.release_interactions(&id);
                        None
                    }
                };
                self.replay_notices(buffered).await?;
                self.goal_read(&id, goal)?;
                self.questions(&id);
                self.finish_recovery();
            }
            Work::Response { reply, result } => reply.respond_with_result(result)?,
            Work::Listed { reply, result } => match result {
                Ok(sessions) => {
                    let mut v1_list = Vec::new();
                    let mut v2_list = Vec::new();
                    let archive = self.rpc.archive_supported();
                    for row in sessions {
                        let updated_at = row
                            .updated_at
                            .map(|timestamp| {
                                time::OffsetDateTime::from_unix_timestamp_nanos(
                                    i128::from(timestamp) * 1_000_000,
                                )
                                .map_err(|_| Error::internal_error())?
                                .format(&time::format_description::well_known::Rfc3339)
                                .map_err(|_| Error::internal_error())
                            })
                            .transpose()?;
                        if self.protocol == ProtocolVersion::V2 {
                            v2_list.push(
                                v2::SessionInfo::new(row.session_id, row.cwd)
                                    .title(row.title)
                                    .archived(archive.then_some(row.archived_at.is_some()))
                                    .updated_at(updated_at),
                            );
                        } else {
                            v1_list.push(
                                acp::SessionInfo::new(row.session_id, row.cwd)
                                    .title(row.title)
                                    .archived(archive.then_some(row.archived_at.is_some()))
                                    .updated_at(updated_at),
                            );
                        }
                    }
                    if self.protocol == ProtocolVersion::V2 {
                        return reply.respond(v2::ListSessionsResponse::new(v2_list));
                    }
                    reply.respond(acp::ListSessionsResponse::new(v1_list))?;
                }
                Err(error) => reply.respond_with_error(error)?,
            },
        }
        Ok(())
    }

    fn archive_error(&self, id: String, error: Error) -> Error {
        match error
            .data
            .as_ref()
            .and_then(|d| d["nativeAppError"].as_str())
        {
            Some("session_not_found") => self.missing(id),
            Some("session_invalid_input") => Error::invalid_params(),
            _ => error,
        }
    }

    fn archive_reply(&self, reply: Responder, archive: bool) -> Result<(), Error> {
        match (self.protocol == ProtocolVersion::V2, archive) {
            (true, true) => reply.respond(v2::ArchiveSessionResponse::new()),
            (false, true) => reply.respond(acp::ArchiveSessionResponse::new()),
            (true, false) => reply.respond(v2::UnarchiveSessionResponse::new()),
            (false, false) => reply.respond(acp::UnarchiveSessionResponse::new()),
        }
    }

    async fn require_inactive(rpc: &Rpc, method: &'static str, id: &str) -> Result<Value, Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Inactive<'a> {
            session_id: &'a str,
            require_inactive: bool,
        }
        rpc.call(
            method,
            encode_native(Inactive {
                session_id: id,
                require_inactive: true,
            })?,
        )
        .await
    }

    fn close_open(
        &mut self,
        id: String,
        method: &'static str,
        reply: Responder,
    ) -> Result<(), Error> {
        let Some(Slot::Ready(session)) = self.sessions.get_mut(&id) else {
            return reply.respond_with_error(busy());
        };
        if session.configuring
            || method == "session.archive" && (session.removal.is_some() || session.stopping)
        {
            return reply.respond_with_error(busy());
        }
        session.removal = Some(Removal::Requested);
        if self.protocol == ProtocolVersion::V2 {
            if let Some(idle) = session.stop_waiting_for_images() {
                session.send_update(&self.cx, &self.outbox, &id, idle)?;
            }
            session
                .v2
                .close(&session.projection, method == "session.archive");
            for (queued, reply) in session.v2.after_fork.drain(..) {
                let error = if reply.cancellation().is_cancelled() {
                    Error::request_cancelled()
                } else if method == "session.delete" {
                    v2::Error::session_not_found(id.clone()).into()
                } else if queued.method == "session/resume" {
                    Error::request_cancelled()
                } else {
                    busy()
                };
                reply.respond_with_error(error)?;
            }
        } else {
            if let Some(prompt) = &mut session.prompt {
                prompt.cancelled = true;
                prompt.uploading.cancel();
            }
            if let Some(command) = &session.command {
                command.cancelled.cancel();
            }
        }
        self.withdraw_interactions(&id);
        if let Some(pending) = self.resumes.get(&id) {
            pending.interrupt();
        }
        self.start_closing(&id, method, vec![reply]);
        if self.protocol == ProtocolVersion::V2 {
            self.drive_v2(id)
        } else {
            self.closing.get_mut(&id).unwrap().stage = CloseStage::Sent;
            self.close_v2(id)
        }
    }

    fn start_closing(&mut self, id: &str, method: &'static str, replies: Vec<Responder>) {
        self.closing.insert(
            id.to_owned(),
            Closing {
                deadline: self.close_deadline(id),
                method,
                replies,
                stage: CloseStage::Waiting,
                stop: CancellationToken::new().drop_guard(),
                queued: None,
            },
        );
    }

    fn reopen_interactions(&mut self, id: &str, matches: impl Fn(&Interaction) -> bool) {
        self.interactions.retain(|_, interaction| {
            if interaction.session != id || !matches(interaction) {
                return true;
            }
            interaction.reopen = interaction.approval.is_some();
            interaction.reopen
        });
        self.questions(id);
    }

    fn finish_close(&mut self, id: &str, result: Result<(), Error>) -> Result<(), Error> {
        if let Some(Slot::Ready(session)) = self.sessions.get_mut(id) {
            session.removal = None;
            if std::mem::take(&mut session.v2.switch_pending) && result.is_err() {
                session.v2.switching.get_or_insert_default().refresh = true;
                self.begin_switch(id.to_owned(), None);
            } else if self.protocol == ProtocolVersion::V2
                && let Some(update) = session.reopen_v2()
            {
                self.update_v2(id, update)?;
            }
        }
        if let Some(close) = self.closing.remove(id) {
            if result.is_err() && self.rpc.ready() {
                self.reopen_interactions(id, |_| true);
                self.interaction_state(id)?;
                if close.method == "session.archive"
                    && !self.recovering
                    && self.sessions.get(id).is_some_and(Slot::needs_cancellation)
                {
                    self.cancel_input(id.to_owned());
                }
            }
            for reply in close.replies {
                match &result {
                    Err(error) if close.method == "session.archive" => {
                        let error = if error
                            .data
                            .as_ref()
                            .is_some_and(|d| d["code"] == "session_busy")
                        {
                            Error::new(-32001, "Failed to stop Session work for archiving")
                        } else {
                            self.archive_error(id.to_owned(), error.clone())
                        };
                        reply.respond_with_error(error)?;
                    }
                    Err(error) => reply.respond_with_error(error.clone())?,
                    Ok(()) if close.method == "session.archive" => {
                        self.archive_reply(reply, true)?
                    }
                    Ok(()) if close.method == "session.close" => {
                        reply.respond(v2::CloseSessionResponse::new())?
                    }
                    Ok(()) => reply.respond(v2::DeleteSessionResponse::new())?,
                }
            }
            if let Some((args, reply, _)) = close.queued {
                return self.resume_v2(args, reply);
            }
        }
        Ok(())
    }

    fn finish_recovery(&mut self) {
        if self.recovering_sessions == 0 {
            self.recovering = false;
            let mut cancelled = Vec::new();
            for (id, slot) in &self.sessions {
                if slot.needs_cancellation() {
                    cancelled.push(id.clone());
                }
            }
            for id in cancelled {
                self.cancel_input(id);
            }
        }
    }

    async fn session_closed(&mut self, id: String, reason: Option<String>) -> Result<(), Error> {
        self.close_resume(&id).await?;
        self.release_interactions(&id);
        self.mcp.forget(&id);
        match self.sessions.remove(&id) {
            Some(Slot::Ready(mut session)) => {
                if self.protocol == ProtocolVersion::V2 {
                    for update in session.closed_v2(&id)? {
                        self.update_v2(&id, update)?;
                    }
                }
                session.cancel_pending(reason)?;
                if let Some((method, reply)) = session.pending_remove.take() {
                    if method == "session.close" {
                        reply.respond(acp::CloseSessionResponse::new())?;
                    } else {
                        reply.respond(acp::DeleteSessionResponse::new())?;
                    }
                }
            }
            Some(Slot::Loading(loading)) => {
                for waiter in loading.waiters {
                    waiter
                        .reply
                        .respond_with_error(crate::protocol::session_not_found(id.clone()))?;
                }
            }
            None => {}
        }
        if let Some(close) = self.closing.get_mut(&id) {
            match close.stage {
                _ if close.method == "session.archive" => {
                    self.finish_close(&id, Err(self.missing(id.clone())))?
                }
                CloseStage::Sent if close.method == "session.delete" => {}
                CloseStage::Waiting if close.method == "session.delete" => {
                    close.stage = CloseStage::Sent;
                    let stop = close.stop.token().clone();
                    let rpc = self.rpc.clone();
                    self.spawn(async move {
                        let result = Self::require_inactive(&rpc, "session.delete", &id).await;
                        Work::Closed { id, stop, result }
                    });
                }
                _ => self.finish_close(&id, Ok(()))?,
            }
        }
        Ok(())
    }

    async fn notice(&mut self, method: String, params: Value) -> Result<(), Error> {
        if method == "session.closed" {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Closed {
                session_id: String,
                reason: Option<String>,
            }
            if let Some(id) = params.get("sessionId").and_then(Value::as_str)
                && let Some(Slot::Ready(s)) = self.sessions.get_mut(id)
                && s.v2.hold_switch(&method, &params)?
            {
                s.removal = Some(Removal::Requested);
                self.release_interactions(id);
                if !self.closing.contains_key(id) {
                    self.start_closing(id, "session.close", Vec::new());
                }
                return Ok(());
            }
            let closed: Closed = decode_native(params)?;
            return self.session_closed(closed.session_id, closed.reason).await;
        }
        let id = params
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if let Some(id) = id
            && let Some(pending) = self.resumes.get_mut(&id)
        {
            if matches!(method.as_str(), "approval.resolved" | "approval.cancelled") {
                pending.held.settle(&params)?;
                return self.dispatch_notice(method, params).await;
            }
            let mut images = Vec::new();
            if let Some(Slot::Ready(s)) = self.sessions.get_mut(&id)
                && pending.live(s, &mut self.interactions, &method, &params, &mut images)?
            {
                for (input, read) in images {
                    self.load_image(id.clone(), input, read);
                }
                self.check_resume_buffer(&id).await?;
                return self.drive_v2(id);
            }
            if pending.held.push(&method, &params)? {
                return self.check_resume_buffer(&id).await;
            }
            let token = pending.token;
            self.finish_resume(id.clone(), token, Err(busy())).await?;
            if !self.sessions.contains_key(&id) {
                return Ok(());
            }
            self.resume_cleaned(&id, token).await?;
        }
        self.deliver_notice(method, params).await
    }

    async fn replay_notices(&mut self, buffered: Vec<(String, Value)>) -> Result<(), Error> {
        self.replaying_notices = true;
        for (method, params) in buffered {
            self.notice(method, params).await?;
        }
        self.replaying_notices = false;
        Ok(())
    }

    async fn deliver_notice(&mut self, method: String, params: Value) -> Result<(), Error> {
        let id = params.get("sessionId").and_then(Value::as_str);
        if let Some(Slot::Loading(loading)) = id.and_then(|id| self.sessions.get_mut(id)) {
            if loading.buffered.len() >= 256 {
                return Err(Error::new(-32001, "Native replay buffer overflow"));
            }
            loading.buffered.push((method, params));
            return Ok(());
        }
        if let Some(id) = id
            && let Some(Slot::Ready(session)) = self.sessions.get_mut(id)
        {
            if let Some(buffered) = &mut session.recovery {
                if buffered.len() >= 256 {
                    return Err(Error::new(-32001, "Native recovery buffer overflow"));
                }
                buffered.push((method, params));
                return Ok(());
            }
            if let Some(sw) = session.v2.switching.as_ref().filter(|sw| !sw.closed())
                && matches!(method.as_str(), "session.event" | "session.display")
            {
                let notice = resume::decode_event(&method, &params)?;
                if let Some(scope) = &mut session.usage_scope
                    && let Some(update) = scope.event(&notice)
                {
                    self.outbox
                        .notify(&self.cx, "_lody/session/usage_update", update)?;
                }
                let recovering = sw.reconnecting();
                if !recovering
                    && matches!(
                        notice.event.content,
                        EventContent::ToolCall(_)
                            | EventContent::ToolResult(_)
                            | EventContent::ToolCompleted(_)
                    )
                {
                    Self::observe_interactions(session, &mut self.interactions, &notice, true);
                }
                let view = if !recovering {
                    prompts::tools::View::Switching(&notice.branch_id)
                } else if notice.branch_id == session.projection.branch {
                    prompts::tools::View::Recovering
                } else {
                    prompts::tools::View::Tracked(&notice.branch_id)
                };
                let mut images = Vec::new();
                for update in session.tool_updates(&notice.event, view, &mut images) {
                    session.send_update(&self.cx, &self.outbox, &notice.session_id, update)?;
                }
                if !recovering && notice.branch_id == session.projection.branch {
                    session
                        .v2
                        .subagents
                        .remember_request(&notice.branch_id, &notice.event);
                }
                for (input, read) in images {
                    self.load_image(notice.session_id.clone(), input, read);
                }
            }
            if let Some(Slot::Ready(s)) = self.sessions.get_mut(id)
                && s.v2.hold_switch(&method, &params)?
            {
                #[cfg(feature = "testing")]
                if resume::notice_event(&method, &params)["name"] == "start" {
                    crate::lookup_gate::pause(&format!("held-start:{id}")).await;
                }
                self.questions(id);
                return Ok(());
            }
        }
        self.dispatch_notice(method, params).await
    }

    async fn dispatch_notice(&mut self, method: String, params: Value) -> Result<(), Error> {
        match method.as_str() {
            "session.event" => self.event_notice(decode_native(params)?).await?,
            "session.display" => {
                self.event_notice(decode_native::<DisplayNotice>(params)?.into())
                    .await?
            }
            "session.model.progress" => {
                let progress: Progress = decode_native(params)?;
                #[cfg(feature = "testing")]
                if !progress.text.is_empty() {
                    if crate::lookup_gate::pause(&format!(
                        "omit-text-progress:{}",
                        progress.session_id
                    ))
                    .await
                    {
                        return Ok(());
                    }
                    crate::lookup_gate::pause(&format!("text-progress:{}", progress.session_id))
                        .await;
                }
                let id = progress.session_id.clone();
                if let Some(Slot::Ready(session)) = self.sessions.get_mut(&id) {
                    if progress.branch_id != session.projection.branch {
                        return Ok(());
                    }
                    if self.protocol == ProtocolVersion::V2 {
                        if let Some(update) = session.progress_v2(progress) {
                            if session.v2.switching.is_some()
                                && let Some(state) = session.interaction_update(
                                    &id,
                                    &self.interactions,
                                    prompts::InteractionChange::Resumed,
                                )
                            {
                                session.send_update(&self.cx, &self.outbox, &id, state)?;
                            }
                            session.send_update(&self.cx, &self.outbox, &id, update)?;
                        }
                        return Ok(());
                    }
                    let updates = session.projection.progress(progress);
                    for update in updates {
                        self.update(&id, update).await?;
                    }
                }
            }
            "approval.request" => {
                let approval: crate::interaction::Approval = decode_native(params)?;
                let id = approval.session_id.clone();
                self.request_approval(approval);
                self.interaction_state(&id)?;
            }
            "approval.resolved" | "approval.cancelled" => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct Settled {
                    session_id: String,
                    branch_id: String,
                    request_id: String,
                }
                let (session_id, branch_id, request_id, decision) =
                    if self.protocol == ProtocolVersion::V2 && method == "approval.resolved" {
                        let resolved: dim_client::wire::ApprovalResolved = decode_native(params)?;
                        (
                            resolved.session_id,
                            resolved.branch_id,
                            resolved.request_id,
                            Some(resolved.decision),
                        )
                    } else {
                        let settled: Settled = decode_native(params)?;
                        (
                            settled.session_id,
                            settled.branch_id,
                            settled.request_id,
                            None,
                        )
                    };
                let key =
                    crate::interaction::key("approval", &session_id, &branch_id, &request_id, "");
                if let Some(interaction) = self.interactions.remove(&key) {
                    interaction.token.cancel();
                    if self.protocol == ProtocolVersion::V2
                        && let Some(approval) = &interaction.approval
                        && let Some(Slot::Ready(session)) = self.sessions.get_mut(&session_id)
                        && let Some(update) =
                            session.permission_ended(approval, decision, &self.interactions)
                    {
                        if let Some(pending) = self.resumes.get_mut(&session_id) {
                            pending.update(update, None)?;
                        } else {
                            session.send_update(&self.cx, &self.outbox, &session_id, update)?;
                        }
                    }
                }
                self.refused.remove(&key);
            }
            "session.notice" => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct Notice {
                    session_id: String,
                    source: String,
                    kind: String,
                    data: Value,
                }
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct Title {
                    title: Option<String>,
                    title_revision: u64,
                    title_source: Option<String>,
                }
                let notice: Notice = decode_native(params)?;
                if notice.source == "PromptSuggestion" && self.declarations.suggestions {
                    let Some(turn) = notice.data["turnId"].as_str() else {
                        return Ok(());
                    };
                    let update = match (notice.kind.as_str(), notice.data["text"].as_str()) {
                        ("offer", Some(text)) => suggestion::Update::Offer(text.to_owned()),
                        ("cleared", _) => suggestion::Update::Cleared,
                        _ => return Ok(()),
                    };
                    self.suggestion(&notice.session_id, turn, update)?;
                } else if notice.source == "Collaboration" && notice.kind == "memberApprovalEnded" {
                    let ended: dim_agent_types::MemberApprovalEnded = decode_native(notice.data)?;
                    let keys: Vec<_> = self
                        .interactions
                        .iter()
                        .filter(|(_, interaction)| {
                            interaction.session == notice.session_id
                                && interaction.member.as_ref().is_some_and(|member| {
                                    member.branch == ended.branch_id
                                        && member.route == ended.approval_id
                                })
                        })
                        .map(|(key, _)| key.clone())
                        .collect();
                    for key in keys {
                        if let Some(interaction) = self.interactions.remove(&key) {
                            interaction.token.cancel();
                            if let Some(member) = interaction.member {
                                let rpc = self.rpc.clone();
                                let session = notice.session_id.clone();
                                self.tasks.spawn(async move { let _ = rpc.call("approval.respond", json!({"sessionId":session,"branchId":member.branch,"requestId":member.request,"decision":"deny"})).await; });
                            }
                        }
                    }
                    self.interaction_state(&notice.session_id)?;
                } else if notice.source == "SessionStore" && notice.kind == "title" {
                    let title: Title = decode_native(notice.data)?;
                    self.title(
                        &notice.session_id,
                        title.title,
                        title.title_revision,
                        title.title_source,
                    )
                    .await?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn fail_connection(&mut self) -> Result<(), Error> {
        self.abort_resumes()?;
        self.outbox.fail(&rpc::unavailable());
        self.recovering = true;
        for (_, interaction) in self.interactions.drain() {
            interaction.token.cancel();
        }
        for (id, slot) in &mut self.sessions {
            match slot {
                Slot::Ready(session) => {
                    session.v2.abandon(rpc::unavailable())?;
                    if let Some(command) = session.command.take() {
                        command.cancelled.cancel();
                        command.reply.respond_with_error(rpc::unavailable())?;
                    }
                    if let Some(turn) = session.suggestion.clear() {
                        self.outbox.suggestion(&self.cx, id, &turn, None)?;
                    }
                    for snapshot in session.subagents.disconnected(id) {
                        if self.declarations.subagents {
                            self.outbox
                                .notify(&self.cx, "_lody/subagents/event", snapshot)?;
                        }
                    }
                    if let Some(prompt) = session.prompt.take() {
                        if prompt.cancelled {
                            prompt.reply.respond(cancelled_prompt(true))?;
                        } else {
                            prompt.reply.respond_with_error(rpc::unavailable())?;
                        }
                    }
                }
                Slot::Loading(loading) => {
                    if loading.mcp_added {
                        self.mcp.forget(id);
                    }
                    for waiter in std::mem::take(&mut loading.waiters) {
                        waiter.reply.respond_with_error(rpc::unavailable())?;
                    }
                }
            }
        }
        self.outbox.close_inflight();
        Err(rpc::unavailable())
    }

    async fn title(
        &mut self,
        id: &str,
        title: Option<String>,
        revision: u64,
        source: Option<String>,
    ) -> Result<(), Error> {
        let source = if self.declarations.session_title {
            crate::lody::title_source(source.as_deref())
        } else {
            None
        };
        if let Some(Slot::Ready(session)) = self.sessions.get_mut(id)
            && session.title_revision.is_none_or(|old| revision > old)
        {
            session.title_revision = Some(revision);
            if self.protocol == ProtocolVersion::V2 {
                let mut update = v2::SessionInfoUpdate::new().title(title);
                if self.declarations.session_title {
                    update = update.meta(crate::lody::title_source_meta(source));
                }
                return self.update_v2(id, v2::SessionUpdate::SessionInfoUpdate(update));
            }
            let mut update = acp::SessionInfoUpdate::new().title(title);
            if let Some(source) = source {
                update = update.meta(crate::protocol::lody(json!({"titleSource":source})));
            }
            self.update(id, acp::SessionUpdate::SessionInfoUpdate(update))
                .await?;
        }
        Ok(())
    }

    fn withdraw_interactions(&self, id: &str) {
        for interaction in self.interactions.values().filter(|i| i.session == id) {
            interaction.token.cancel();
        }
    }

    fn release_interactions(&mut self, id: &str) {
        self.interactions.retain(|_, interaction| {
            if interaction.session == id {
                interaction.token.cancel();
                false
            } else {
                true
            }
        });
        self.refused.retain(|_, (session, _)| session != id);
    }

    fn lost(&mut self) -> Result<(), Error> {
        self.recovering = true;
        self.recovering_sessions = 0;
        self.rate_limits = RateLimits::default();
        for token in self
            .interactions
            .drain()
            .map(|(_, interaction)| interaction.token)
        {
            token.cancel();
        }
        let slots = std::mem::take(&mut self.sessions);
        for (id, slot) in slots {
            let mut session = match slot {
                Slot::Ready(session) => session,
                Slot::Loading(loading) => {
                    if loading.mcp_added {
                        self.mcp.forget(&id);
                    }
                    for waiter in loading.waiters {
                        waiter.reply.respond_with_error(rpc::unavailable())?;
                    }
                    let Some(previous) = loading.previous else {
                        self.mcp.forget(&id);
                        continue;
                    };
                    previous
                }
            };
            session.projection.discard_preview();
            if let Some(prompt) = &mut session.prompt {
                prompt.cancel_uncertain |= prompt.cancelling;
                prompt.cancelling = false;
            }
            if let Some((_, reply)) = session.pending_remove.take() {
                reply.respond_with_error(rpc::unavailable())?;
            }
            if self.protocol == ProtocolVersion::V2 {
                if let Some(idle) = session.stop_waiting_for_images() {
                    session.send_update(&self.cx, &self.outbox, &id, idle)?;
                }
                for sent in session.v2.subagents.disconnected() {
                    session.send_subagent(&self.cx, &self.outbox, &id, sent)?;
                }
                if let Some(update) = session.disconnected_v2(session.removal.is_some()) {
                    session.send_update(&self.cx, &self.outbox, &id, update)?;
                }
            }
            session.archive_check = None;
            session.stopping = false;
            if self.protocol == ProtocolVersion::V2
                && session.removal.is_some()
                && let Some(update) = session.reopen_v2()
            {
                session.send_update(&self.cx, &self.outbox, &id, update)?;
            }
            session.removal = None;
            session.configuring = false;
            if let Some(command) = session.command.take() {
                command.cancelled.cancel();
                command.reply.respond_with_error(rpc::unavailable())?;
            }
            session.usage_pending = None;
            session.usage_again = false;
            if self.protocol == ProtocolVersion::V2 {
                session.goal.reading = None;
            }
            if let Some(turn) = session.suggestion.clear() {
                self.outbox.suggestion(&self.cx, &id, &turn, None)?;
            }
            if self.protocol != ProtocolVersion::V2 {
                session.v2.live.clear();
                session.recovery = Some(Vec::new());
            }
            for snapshot in session.subagents.disconnected(&id) {
                if self.declarations.subagents {
                    self.outbox
                        .notify(&self.cx, "_lody/subagents/event", snapshot)?;
                }
            }
            self.sessions.insert(id, Slot::Ready(session));
        }
        for (_, closing) in self.closing.drain() {
            for reply in closing
                .replies
                .into_iter()
                .chain(closing.queued.map(|(_, reply, _)| reply))
            {
                reply.respond_with_error(rpc::unavailable())?;
            }
        }

        Ok(())
    }

    fn restore(&mut self, same_instance: bool, generation: u64, deadline: tokio::time::Instant) {
        if !same_instance {
            rpc::report_new_instance();
        }
        if self.protocol == ProtocolVersion::V2 {
            self.recovering = false;
            for id in self.sessions.keys().cloned().collect::<Vec<_>>() {
                self.reconnect(id, same_instance);
            }
            return;
        }
        let sessions: Vec<_> = self
            .sessions
            .iter()
            .filter_map(|(id, slot)| match slot {
                Slot::Ready(session) => Some((
                    id.clone(),
                    session.cwd.clone(),
                    session.projection.branch.clone(),
                    session.projection.through,
                    session.projection.silent_inputs.clone(),
                    session
                        .prompt
                        .as_ref()
                        .filter(|prompt| prompt.input.is_none() && prompt.goal.is_none())
                        .map(|prompt| prompt.submission.clone()),
                    session
                        .prompt
                        .as_ref()
                        .and_then(|prompt| prompt.input.clone()),
                    session.prompt.as_ref().and_then(|p| p.turn.clone()),
                    session
                        .prompt
                        .as_ref()
                        .filter(|p| !p.cancel_uncertain)
                        .and_then(|p| p.goal.as_ref())
                        .filter(|run| run.sequence.is_some())
                        .map(goal::Run::unconsumed)
                        .unwrap_or_default(),
                )),
                _ => None,
            })
            .collect();
        self.recovering_sessions = sessions.len();
        if sessions.is_empty() {
            self.recovering = false;
        }
        let capabilities = self.history_capabilities();
        for (
            id,
            cwd,
            conversation,
            through,
            silent,
            submission,
            accepted_input,
            turn_id,
            pending,
        ) in sessions
        {
            let rpc = self.rpc.clone();
            let mcp = self.mcp.clone();
            self.spawn_generation(generation, async move {
                let result = tokio::time::timeout_at(deadline, async {
                    let mut input = accepted_input;
                    if let Some(submission) = submission {
                        #[derive(Deserialize)]
                        #[serde(tag = "status", rename_all = "lowercase")]
                        enum Lookup {
                            Accepted { event: Box<Event> },
                            Unknown,
                        }
                        loop {
                            let query = json!({
                                "sessionId":id,
                                "branchId":conversation,
                                "submissionId":submission,
                            });
                            match rpc.typed("session.input_lookup", query).await? {
                                Lookup::Accepted { event } => {
                                    input = Some(event.id);
                                    break;
                                }
                                Lookup::Unknown
                                    if tokio::time::Instant::now() + RETRY < deadline =>
                                {
                                    tokio::time::sleep(RETRY).await;
                                }
                                Lookup::Unknown => break,
                            }
                        }
                    }
                    let (attached, directory) =
                        attach_history(&rpc, &id, Some(cwd), None, None).await?;
                    let mut prepared = read_history(
                        &rpc,
                        &id,
                        attached,
                        directory,
                        Opening::Recover,
                        capabilities,
                        None,
                    )
                    .await?;
                    let kept = conversation == prepared.branch;
                    let prompt_turn = if !kept {
                        None
                    } else if let Some(turn) = turn_id {
                        let query = json!({
                            "sessionId":id,"branchId":prepared.branch,
                            "through":prepared.through,"turnId":turn
                        });
                        Some(rpc.typed("session.turn.get", query).await?)
                    } else if let Some(input) = &mut input {
                        Some(input_turn(&rpc, &id, &prepared, input).await?)
                    } else {
                        None
                    };
                    let mut goal_inputs = Vec::new();
                    if kept
                        && rpc.supports("session.turn.get.inputId")
                        && rpc.supports("session.turn.get.replacedBy")
                    {
                        for old in &pending {
                            let mut latest = old.clone();
                            let read = input_turn(&rpc, &id, &prepared, &mut latest).await?;
                            goal_inputs.push((old.clone(), latest, read));
                        }
                    }
                    mcp.ensure(&id).await?;
                    let child = prepared.history.last_mut().expect("a history window");
                    let mut missing = missing_inputs(&child.events, if kept { through } else { 0 });
                    if kept {
                        missing.retain(|id| !silent.contains(id));
                        if let Some(input) = &input {
                            missing.remove(input);
                        }
                        for id in pending
                            .iter()
                            .chain(goal_inputs.iter().map(|(_, latest, _)| latest))
                        {
                            missing.remove(id);
                        }
                    }
                    let now = tokio::time::Instant::now();
                    let limit = now
                        + deadline
                            .saturating_duration_since(now)
                            .saturating_sub(std::time::Duration::from_secs(2))
                            .min(ANCESTOR_TIMEOUT);
                    let mut remaining_bytes = crate::FRAME_LIMIT / 2;
                    restore_inputs(
                        &PageContext::new(&rpc, &id),
                        &prepared.chain,
                        child,
                        prepared.through,
                        prepared.child_low,
                        &mut missing,
                        limit,
                    )
                    .await?;
                    for event in child.events.iter().rev() {
                        if let EventContent::InputConsumed(data) = &event.content
                            && let Some(user) = child.inputs.get(&data.input_id)
                        {
                            let mut size = 0;
                            for block in &user.content {
                                if let dim_agent_types::ContentBlock::Image { source } = block
                                    && source.file_id.is_some()
                                {
                                    size = crate::FRAME_LIMIT;
                                    break;
                                }
                                size += match block.text() {
                                    Some(text) => serde_json::to_vec(text).map(|v| v.len() - 2),
                                    None => serde_json::to_vec(block).map(|v| v.len()),
                                }
                                .map_err(|_| Error::internal_error())?;
                            }
                            if size > remaining_bytes {
                                missing.insert(data.input_id.clone());
                                break;
                            }
                            remaining_bytes -= size;
                        }
                    }
                    prepared.child_low = child.gap(&missing).or(prepared.child_low);
                    Ok(Box::new(RecoveredSession {
                        prepared,
                        input,
                        prompt_turn,
                        goal_inputs,
                    }))
                })
                .await
                .unwrap_or_else(|_| Err(rpc::unavailable()));
                Work::Recovered { id, result }
            });
        }
    }

    async fn catch_up(
        &mut self,
        id: &str,
        child: SegmentHistory,
        streamed: Option<StreamedText>,
    ) -> Result<(), Error> {
        let Some(Slot::Ready(s)) = self.sessions.get_mut(id) else {
            unreachable!()
        };
        let through = s.projection.through;
        let recovering = s.recovery.is_some();
        s.projection.inputs.extend(child.inputs);
        let mut events = child.events.into_iter().peekable();
        while let Some(event) = events.next_if(|e| e.sequence <= through) {
            if recovering {
                s.projection.event(&event);
            } else {
                s.projection.track_input(&event);
            }
        }
        if let Some(text) = streamed {
            s.projection.restore_streamed_text(text);
        }
        for event in events {
            if recovering {
                self.event_notice(EventNotice {
                    usage_source: None,
                    session_id: id.to_owned(),
                    branch_id: child.branch.clone(),
                    event,
                })
                .await?;
            } else {
                self.project_messages(id, &event, true).await?;
            }
        }
        Ok(())
    }

    async fn project_messages(
        &mut self,
        id: &str,
        event: &Event,
        resume: bool,
    ) -> Result<(), Error> {
        let Some(Slot::Ready(s)) = self.sessions.get_mut(id) else {
            unreachable!()
        };
        let chain = &s.chain.as_ref().expect("v1 history").0.chain;
        let offset = chain.offset(chain.current());
        let catch_up = resume || s.recovery.is_some();
        let updates = s.projection.event(event);
        if catch_up
            && s.before
                .is_some_and(|before| offset + event.sequence < before)
        {
            return Ok(());
        }
        for update in updates {
            let sink = if catch_up {
                Delivery::CatchUp
            } else {
                Delivery::Live
            };
            self.send_step(id, update, ToolSource::of(event, offset), sink)
                .await?;
        }
        Ok(())
    }

    async fn event_notice(&mut self, notice: EventNotice) -> Result<(), Error> {
        if let Some(Slot::Ready(s)) = self.sessions.get_mut(&notice.session_id)
            && s.v2.switching.is_none()
            && let Some(scope) = &mut s.usage_scope
            && let Some(update) = scope.event(&notice)
        {
            self.outbox
                .notify(&self.cx, "_lody/session/usage_update", update)?;
        }
        self.project_event(notice).await
    }

    fn observe_interactions(
        session: &mut Session,
        interactions: &mut HashMap<String, Interaction>,
        notice: &EventNotice,
        v2: bool,
    ) {
        let mut completed = None;
        if v2 {
            match &notice.event.content {
                EventContent::TurnEnd(end)
                    if notice.event.sequence
                        > if notice.branch_id == session.projection.branch {
                            session.projection.through
                        } else {
                            session
                                .question_through
                                .get(&notice.branch_id)
                                .copied()
                                .unwrap_or(0)
                        } =>
                {
                    session.questions.clear_branch(&notice.branch_id);
                    interactions.retain(|_, interaction| {
                        if interaction.foreground(
                            &notice.session_id,
                            &notice.branch_id,
                            &end.turn_id,
                        ) {
                            interaction.token.cancel();
                            return false;
                        }
                        true
                    });
                }
                EventContent::ToolCompleted(data) => {
                    completed = session
                        .questions
                        .calls()
                        .find(|call| {
                            call.branch_id == notice.branch_id
                                && call.request_id == data.request_id
                                && call.call_id == data.call_id
                        })
                        .cloned();
                    if let Some(call) = &completed {
                        session.questions.remove(call);
                    }
                }
                _ => {}
            }
        }
        let settled = if notice.event.sequence
            > session
                .question_through
                .get(&notice.branch_id)
                .copied()
                .unwrap_or(0)
            || v2 && matches!(&notice.event.content, EventContent::ToolResult(_))
        {
            fold_questions(&mut session.questions, &notice.branch_id, &notice.event)
        } else {
            Vec::new()
        };
        for call in settled.into_iter().map(|s| s.call).chain(completed) {
            let key = crate::interaction::key(
                "question",
                &notice.session_id,
                &call.branch_id,
                &call.request_id,
                &call.call_id,
            );
            if let Some(interaction) = interactions.remove(&key) {
                interaction.token.cancel();
            }
        }
    }

    async fn project_event(&mut self, notice: EventNotice) -> Result<(), Error> {
        if let Some(Slot::Ready(session)) = self.sessions.get_mut(&notice.session_id) {
            Self::observe_interactions(
                session,
                &mut self.interactions,
                &notice,
                self.protocol == ProtocolVersion::V2,
            );
            if self.protocol != ProtocolVersion::V2 || notice.branch_id != session.projection.branch
            {
                self.questions(&notice.session_id);
            }
        }
        let Some(Slot::Ready(session)) = self.sessions.get_mut(&notice.session_id) else {
            return Ok(());
        };
        if self.protocol == ProtocolVersion::V2
            && notice.branch_id == ROOT_BRANCH_ID
            && let EventContent::BranchDefault(change) = &notice.event.content
        {
            if notice.event.sequence <= session.v2.default_through {
                return Ok(());
            }
            session.v2.default_through = notice.event.sequence;
            session.v2.observe_default(&change.branch);
            if session.removal.is_some()
                || session.projection.branch != change.branch
                || session.v2.switching.is_some()
            {
                session
                    .v2
                    .select_branch(&change.branch, notice.event.sequence);
                session.v2.switch_pending = true;
                if session.removal.is_none() {
                    if let Some(idle) = session.stop_waiting_for_images() {
                        session.send_update(&self.cx, &self.outbox, &notice.session_id, idle)?;
                    }
                    self.begin_switch(notice.session_id, Some(change.branch.clone()));
                }
            }
            return Ok(());
        }
        if self.protocol == ProtocolVersion::V2
            && notice.branch_id == session.projection.branch
            && matches!(
                &notice.event.content,
                EventContent::Configuration(_) | EventContent::PermissionChanged(_)
            )
        {
            let sequence = notice.event.sequence;
            if sequence <= session.v2.activity.config_through {
                return Ok(());
            }
            session.v2.activity.config_through = sequence;
            let configured = matches!(notice.event.content, EventContent::Configuration(_));
            let provider = configured
                .then(|| {
                    session
                        .config
                        .model
                        .as_ref()
                        .map(|model| model.provider_id.clone())
                })
                .flatten();
            if configured {
                if sequence <= session.model_through {
                    return Ok(());
                }
                session.model_through = sequence;
            } else {
                session.policy_revision += 1;
            }
            session.config.event(&notice.event);
            let provider_moved =
                configured && provider_changed(provider.as_deref(), &session.config);
            self.update_configured(&notice.session_id).await?;
            if configured {
                self.usage(&notice.session_id);
            }
            if provider_moved {
                self.rate_limits_refresh(&notice.session_id);
            }
            return Ok(());
        }
        if self.protocol == ProtocolVersion::V2
            && (notice.branch_id != session.projection.branch
                || notice.event.sequence <= session.projection.through)
        {
            session.v2.event(&notice)?;
            let mut images = Vec::new();
            for update in session.tool_updates(
                &notice.event,
                prompts::tools::View::Tracked(&notice.branch_id),
                &mut images,
            ) {
                session.send_update(&self.cx, &self.outbox, &notice.session_id, update)?;
            }
            for sent in
                session.subagent_updates(&notice.session_id, Some(&notice.branch_id), &notice.event)
            {
                session.send_subagent(&self.cx, &self.outbox, &notice.session_id, sent)?;
            }
            for (input, read) in images {
                self.load_image(notice.session_id.clone(), input, read);
            }
            return self.drive_v2(notice.session_id);
        }
        if notice.branch_id != session.projection.branch {
            return Ok(());
        }
        let provider = session
            .config
            .model
            .as_ref()
            .map(|model| model.provider_id.clone());
        if matches!(notice.event.content, EventContent::Configuration(_))
            && notice.event.sequence > session.model_through
        {
            session.config.event(&notice.event);
            session.model_through = notice.event.sequence;
        }
        let provider_changed = matches!(notice.event.content, EventContent::Configuration(_))
            && provider_changed(provider.as_deref(), &session.config);
        if notice.event.sequence <= session.projection.through {
            if provider_changed {
                self.rate_limits_refresh(&notice.session_id);
            }
            return Ok(());
        }
        if matches!(
            &notice.event.content,
            EventContent::Input(_) | EventContent::InputApplied(_) | EventContent::TurnStart(_)
        ) && let Some(turn) = session.suggestion.clear()
        {
            self.outbox
                .suggestion(&self.cx, &notice.session_id, &turn, None)?;
        }
        let run = session.prompt.as_mut().and_then(|p| p.goal.as_mut());
        session
            .goal
            .event(&notice.event, run, session.projection.turn.as_deref());
        let mut finish = None;
        if let Some(prompt) = &mut session.prompt {
            prompt.model.event(&notice.event.content, None);
            match &notice.event.content {
                EventContent::TurnEnd(data) if prompt.goal.is_some() => {
                    let failure = prompt.model.failure(&data.turn_id, &data.outcome);
                    if prompt.tracks_goal_run(&self.rpc) {
                        prompt.ended.insert(
                            data.turn_id.clone(),
                            EndedTurn {
                                outcome: data.outcome.clone(),
                                failure,
                            },
                        );
                    }
                    prompt.terminal = Some(prompt_outcome(false, &data.outcome, failure));
                }
                _ if prompt.goal.is_some() => {}
                EventContent::Input(data)
                    if prompt.input.is_none()
                        && data.submission_id.as_deref() == Some(&prompt.submission) =>
                {
                    finish = prompt.accepted(notice.event.id.clone(), &mut session.projection);
                }
                EventContent::InputApplied(data)
                    if prompt.turn.is_none() && prompt.input.as_deref() == Some(&data.input_id) =>
                {
                    prompt.input_state = goal::Input::applied(session.projection.turn.as_deref());
                }
                EventContent::InputApplied(data) if prompt.input.is_none() => {
                    prompt.applied.insert(
                        data.input_id.clone(),
                        goal::Input::applied(session.projection.turn.as_deref()),
                    );
                }
                EventContent::InputConsumed(data)
                    if prompt.turn.is_none() && prompt.input.as_deref() == Some(&data.input_id) =>
                {
                    prompt.turn.clone_from(&session.projection.turn);
                    if prompt.turn.is_some() {
                        prompt.input_state = goal::Input::Consumed;
                    }
                }
                EventContent::InputConsumed(data) if prompt.input.is_none() => {
                    if let Some(turn) = &session.projection.turn {
                        prompt.consumed.insert(data.input_id.clone(), turn.clone());
                    }
                }
                EventContent::InputDeleted(data)
                    if prompt.input.as_deref() == Some(&data.input_id) =>
                {
                    finish = match &data.replaced_by {
                        Some(next) => prompt.accepted(next.clone(), &mut session.projection),
                        None => Some(Ok(cancelled_prompt(false))),
                    };
                }
                EventContent::InputDeleted(data) if prompt.input.is_none() => {
                    prompt
                        .deleted
                        .insert(data.input_id.clone(), data.replaced_by.clone());
                }
                EventContent::TurnEnd(data) if prompt.turn.as_deref() == Some(&data.turn_id) => {
                    finish = Some(prompt_outcome(
                        prompt.cancelled,
                        &data.outcome,
                        prompt.model.failure(&data.turn_id, &data.outcome),
                    ));
                }
                EventContent::TurnEnd(data) if prompt.input.is_none() => {
                    prompt.ended.insert(
                        data.turn_id.clone(),
                        EndedTurn {
                            outcome: data.outcome.clone(),
                            failure: prompt.model.failure(&data.turn_id, &data.outcome),
                        },
                    );
                }
                _ => {}
            }
        }
        if matches!(&notice.event.content, EventContent::PermissionChanged(_)) {
            session.config.event(&notice.event);
            session.policy_revision += 1;
        }
        let config_update = matches!(
            &notice.event.content,
            EventContent::Configuration(_) | EventContent::PermissionChanged(_)
        );
        if self.protocol == ProtocolVersion::V2 {
            let mut images = session.live_images(&notice.event, session.projection.turn.as_deref());
            let updates = session.project_v2(&notice.event, &mut images);
            let subagents = session.subagent_updates(&notice.session_id, None, &notice.event);
            let state = session.interaction_update(
                &notice.session_id,
                &self.interactions,
                prompts::InteractionChange::Event(&notice.event.content),
            );
            let updates_first = matches!(
                &notice.event.content,
                EventContent::CompactionStart(_)
                    | EventContent::Compaction(_)
                    | EventContent::CompactionSummary(_)
            );
            if updates_first {
                for update in updates.into_iter().chain(state) {
                    session.send_update(&self.cx, &self.outbox, &notice.session_id, update)?;
                }
            } else {
                for update in state.into_iter().chain(updates) {
                    session.send_update(&self.cx, &self.outbox, &notice.session_id, update)?;
                }
            }
            for sent in subagents {
                session.send_subagent(&self.cx, &self.outbox, &notice.session_id, sent)?;
            }
            session.delivered_through(notice.event.sequence);
            session.v2.event(&notice)?;
            let suggested_turn = match &notice.event.content {
                EventContent::TurnStart(_) => {
                    session.v2.turn_inputs.clear();
                    session.v2.turn_opening = true;
                    None
                }
                EventContent::ModelStart(_) => {
                    session.v2.turn_opening = false;
                    None
                }
                EventContent::InputConsumed(data) => {
                    if session.v2.turn_opening
                        && session.v2.switching.is_none()
                        && !self.resumes.contains_key(&notice.session_id)
                        && session.config_delivery == resume::ConfigDelivery::Live
                    {
                        session.v2.turn_inputs.push(data.input_id.clone());
                    }
                    None
                }
                EventContent::TurnEnd(data) => {
                    session.v2.turn_opening = false;
                    let owned = std::mem::take(&mut session.v2.turn_inputs)
                        .iter()
                        .any(|input| session.v2.submitted.contains(input));
                    (owned
                        && matches!(
                            &data.outcome,
                            TurnOutcome::Completed { reason } if reason != "output_limit"
                        ))
                    .then(|| data.turn_id.clone())
                }
                _ => None,
            };
            self.questions(&notice.session_id);
            for (input, read) in images {
                self.load_image(notice.session_id.clone(), input, read);
            }
            self.goal_read(&notice.session_id, None)?;
            if matches!(&notice.event.content, EventContent::TurnEnd(_)) {
                self.usage(&notice.session_id);
                self.rate_limits_refresh(&notice.session_id);
            }
            if let Some(turn) = suggested_turn {
                self.suggest(&notice.session_id, turn, self.rpc.generation())?;
            }
            return self.drive_prompts_v2(notice.session_id);
        }
        let snapshots = session.subagents.event(
            &notice.session_id,
            &session.projection.branch,
            &notice.event,
        );
        let mode_update = match &notice.event.content {
            EventContent::PermissionChanged(data) => Some(data.policy.preset),
            _ => None,
        };
        if finish.is_some()
            && session
                .prompt
                .as_ref()
                .is_some_and(|prompt| prompt.cancelling)
        {
            session.prompt.as_mut().unwrap().terminal = finish.take();
        }
        let completed =
            finish.and_then(|result| session.prompt.take().map(|prompt| (prompt, result)));
        self.project_messages(&notice.session_id, &notice.event, false)
            .await?;
        if self.declarations.subagents {
            for snapshot in snapshots {
                self.outbox
                    .notify(&self.cx, "_lody/subagents/event", snapshot)?;
            }
        }
        if config_update {
            self.update_configured(&notice.session_id).await?;
            self.commands(&notice.session_id)?;
        }
        if let Some(mode) = mode_update {
            self.update(
                &notice.session_id,
                acp::SessionUpdate::CurrentModeUpdate(acp::CurrentModeUpdate::new(
                    crate::config::mode(mode),
                )),
            )
            .await?;
        }
        self.goal_read(&notice.session_id, None)?;
        if let Some((prompt, result)) = completed {
            self.reply_prompt(&notice.session_id, prompt, result)?;
        }
        if !self.recovering
            && self.rpc.ready()
            && self.sessions.get(&notice.session_id).is_some_and(|slot| {
                matches!(
                    slot,
                    Slot::Ready(session)
                        if session.prompt.as_ref().is_some_and(|prompt| {
                            prompt.goal.is_none() && prompt.cancelled && !prompt.cancelling
                        })
                )
            })
        {
            self.cancel_input(notice.session_id.clone());
        }
        if matches!(
            &notice.event.content,
            EventContent::TurnEnd(_) | EventContent::Configuration(_)
        ) {
            self.usage(&notice.session_id);
        }
        if matches!(&notice.event.content, EventContent::TurnEnd(_)) || provider_changed {
            self.rate_limits_refresh(&notice.session_id);
        }
        Ok(())
    }

    fn reply_prompt(
        &mut self,
        id: &str,
        prompt: Prompt,
        result: PromptResult,
    ) -> Result<(), Error> {
        let completed = matches!(&result, Ok(r) if r.stop_reason == acp::StopReason::EndTurn);
        prompt.reply.respond_with_result(result)?;
        if completed
            && let Some(turn) = prompt
                .turn
                .or_else(|| prompt.goal.and_then(goal::Run::suggestion_turn))
        {
            self.suggest(id, turn, prompt.generation)?;
        }
        Ok(())
    }

    fn remove(&mut self, id: &str) {
        let Some(Slot::Ready(session)) = self.sessions.get_mut(id) else {
            return;
        };
        if session.stopping {
            return;
        }
        let Some((method, reply)) = session.pending_remove.take() else {
            return;
        };
        let id = id.to_owned();
        let rpc = self.rpc.clone();
        self.spawn(async move {
            Work::Removed {
                result: rpc.call(method, json!({"sessionId":id})).await,
                id,
                method,
                reply,
            }
        });
    }

    fn apply_live_set(&mut self, id: &str, live: prompts::Live) {
        let Some(Slot::Ready(session)) = self.sessions.get_mut(id) else {
            return;
        };
        let mut changed = false;
        for snapshot in live.into_snapshots() {
            changed |= session.adopt_tool_live(snapshot);
        }
        if changed {
            self.revoke_withdrawn(id);
        }
    }

    fn revoke_withdrawn(&mut self, id: &str) {
        let (session, held) = match self.sessions.get_mut(id) {
            Some(Slot::Ready(s)) => (&mut **s, self.resumes.get(id).map(|p| &p.held.live)),
            Some(Slot::Loading(loading)) => {
                let Some(previous) = loading.previous.as_deref_mut() else {
                    return;
                };
                (previous, Some(&loading.live))
            }
            None => return,
        };
        if self.protocol != ProtocolVersion::V2
            || !session
                .config
                .methods
                .contains(dim_agent_types::TOOL_LIVE_FEATURE)
        {
            return;
        }
        let held = held.or_else(|| session.v2.switching.as_ref().map(|sw| &sw.held.live));
        self.interactions.retain(|_, interaction| {
            let Some((request, call)) = &interaction.question else {
                return true;
            };
            let branch = &interaction.branch;
            if interaction.session != id
                || session.v2.live.waiting_status(held, branch, request, call) != Some(false)
            {
                return true;
            }
            interaction.token.cancel();
            let pending = session
                .questions
                .calls()
                .find(|q| &q.branch_id == branch && &q.request_id == request && &q.call_id == call)
                .cloned();
            if let Some(pending) = pending {
                session.questions.remove(&pending);
            }
            false
        });
    }

    fn apply_tool_live(
        &mut self,
        id: &str,
        snapshot: dim_agent_types::ToolLiveSnapshot,
    ) -> Result<(), Error> {
        let held = match (self.resumes.get_mut(id), self.sessions.get_mut(id)) {
            (Some(pending), _) => &mut pending.held.live,
            (_, Some(Slot::Loading(loading))) => &mut loading.live,
            (_, Some(Slot::Ready(session))) => match &mut session.v2.switching {
                Some(switch) if switch.closed() => return Ok(()),
                Some(switch) => &mut switch.held.live,
                None if self.protocol == ProtocolVersion::V1 => {
                    if session.v2.live.accept(snapshot).is_some() {
                        self.ask_questions(id);
                    }
                    return Ok(());
                }
                None => {
                    if session.adopt_tool_live(snapshot) {
                        self.revoke_withdrawn(id);
                        self.interaction_state(id)?;
                        self.questions(id);
                    }
                    return Ok(());
                }
            },
            (_, None) => return Ok(()),
        };
        if held.accept(snapshot).is_some() {
            self.revoke_withdrawn(id);
        }
        Ok(())
    }

    fn interactions_paused(&self, id: &str, session: &Session) -> bool {
        self.replaying_notices
            || session.removal == Some(Removal::Closed)
            || self.closing.contains_key(id)
            || session.config_delivery != resume::ConfigDelivery::Live
            || session
                .v2
                .switching
                .as_ref()
                .is_some_and(|sw| sw.reconnecting())
    }

    fn questions(&mut self, id: &str) {
        let Some(Slot::Ready(session)) = self.sessions.get(id) else {
            return;
        };
        let mut approvals = Vec::new();
        if !self.interactions_paused(id, session) {
            let pending = self.interactions.extract_if(|_, interaction| {
                interaction.reopen
                    && interaction.session == id
                    && !(session.stopping && interaction.branch == session.projection.branch)
            });
            approvals.extend(pending.filter_map(|(_, interaction)| interaction.approval));
        }
        self.ask_questions(id);
        for approval in approvals {
            self.request_approval(approval);
        }
    }

    fn ask_questions(&mut self, id: &str) {
        let Some(Slot::Ready(session)) = self.sessions.get(id) else {
            return;
        };
        if !self.form
            || !session.config.methods.contains("session.question.respond")
            || self.interactions_paused(id, session)
        {
            return;
        }
        let live_questions = session
            .config
            .methods
            .contains(dim_agent_types::TOOL_LIVE_FEATURE);
        if live_questions && session.recovery.is_some() {
            return;
        }
        let held = session.v2.switching.as_ref().map(|sw| &sw.held.live);
        let calls: Vec<_> = session
            .questions
            .calls()
            .filter(|call| !live_questions || session.v2.live.is_waiting(call, held))
            .cloned()
            .collect();
        for call in calls {
            let key = crate::interaction::key(
                "question",
                id,
                &call.branch_id,
                &call.request_id,
                &call.call_id,
            );
            if self.interactions.contains_key(&key)
                || session.stopping && call.branch_id == session.projection.branch
                || session
                    .stopping_turns()
                    .any(|(branch, _)| branch == call.branch_id)
            {
                continue;
            }
            let token = ClientRequest::new(self.work_stop.child_token());
            self.interactions.insert(
                key.clone(),
                Interaction {
                    session: id.to_owned(),
                    branch: call.branch_id.clone(),
                    token: token.clone(),
                    member: None,
                    approval: None,
                    reopen: false,
                    question: Some((call.request_id.clone(), call.call_id.clone())),
                },
            );
            let cx = self.cx.clone();
            let outbox = self.outbox.clone();
            let id = id.to_owned();
            let lody_elicitation = self.declarations.elicitation;
            self.spawn(async move {
                Work::Answer {
                    stop: token.stop.clone(),
                    key,
                    method: "session.question.respond",
                    args: crate::interaction::question(
                        cx,
                        outbox,
                        &token,
                        &id,
                        &call,
                        lody_elicitation,
                    )
                    .await,
                }
            });
        }
    }

    fn commands(&mut self, id: &str) -> Result<(), Error> {
        let Some(Slot::Ready(session)) = self.sessions.get_mut(id) else {
            return Ok(());
        };
        if self.protocol == ProtocolVersion::V2 {
            if session.config_delivery != resume::ConfigDelivery::Live
                || session.v2.switching.is_some()
                || session.v2.switch_pending
            {
                return Ok(());
            }
            let commands = crate::commands::v2_commands(&session.config);
            if commands == session.v2.available_commands {
                return Ok(());
            }
            session.v2.available_commands = commands.clone();
            return self.update_v2(
                id,
                v2::SessionUpdate::AvailableCommandsUpdate(v2::AvailableCommandsUpdate::new(
                    commands,
                )),
            );
        }
        self.outbox.notify(
            &self.cx,
            "session/update",
            crate::projection::notification(
                id,
                acp::SessionUpdate::AvailableCommandsUpdate(acp::AvailableCommandsUpdate::new(
                    crate::commands::available(&session.config),
                )),
            ),
        )
    }

    fn goals(&self) -> bool {
        self.declarations.goal && self.rpc.supports("session.goal")
    }

    fn history_capabilities(&self) -> HistoryCapabilities {
        HistoryCapabilities {
            goals: self.goals(),
            form: self.form,
        }
    }

    fn goal_settle(&mut self, id: &str, read: Option<GoalRead>) -> Result<(), Error> {
        let goals = self.goals();
        let Some(Slot::Ready(session)) = self.sessions.get_mut(id) else {
            return Ok(());
        };
        if !goals || !session.config.methods.contains("session.goal.get") {
            return Ok(());
        }
        self.next_preparation += 1;
        session.goal.owner = self.next_preparation;
        session.goal.reading = None;
        session.goal.floor = 0;
        if read.is_some() {
            session.goal.retry = false;
        } else {
            session.goal.dirty = session.projection.through;
            session.goal.retry = true;
        }
        self.goal_read_at(id, read, true)
    }

    fn goal_read(&mut self, id: &str, read: Option<GoalRead>) -> Result<(), Error> {
        self.goal_read_at(id, read, false)
    }

    fn goal_read_at(
        &mut self,
        id: &str,
        read: Option<GoalRead>,
        settle: bool,
    ) -> Result<(), Error> {
        let goals = self.goals();
        let settled = settle && self.protocol == ProtocolVersion::V2;
        let Some(Slot::Ready(session)) = self.sessions.get_mut(id) else {
            return Ok(());
        };
        if session.recovery.is_some()
            || (self.protocol == ProtocolVersion::V2
                && (session.v2.switching.is_some()
                    || self.resumes.contains_key(id)
                    || session.config_delivery != resume::ConfigDelivery::Live
                    || session.removal.is_some()
                    || self.closing.contains_key(id)))
        {
            return Ok(());
        }
        if !goals || !session.config.methods.contains("session.goal.get") {
            if let Some(prompt) = session.prompt.take_if(|p| p.goal.is_some()) {
                return prompt.reply.respond_with_error(Error::method_not_found());
            }
            return Ok(());
        }
        if let Some(read) = read {
            let changed = session.goal.adopt(read);
            if changed || settled {
                if self.protocol == ProtocolVersion::V2 {
                    let update = crate::lody::goal_update_v2(session.goal.read.as_ref());
                    session.send_update(&self.cx, &self.outbox, id, update)?;
                } else if changed {
                    let update = crate::lody::goal_update(session.goal.read.as_ref().unwrap());
                    let message = crate::projection::notification(id, update);
                    self.outbox.notify(&self.cx, "session/update", message)?;
                }
            }
        }
        let mut lookup = None;
        if let Some(prompt) = &session.prompt
            && let Some(run) = &prompt.goal
        {
            if prompt.cancelled {
                if !self.recovering && self.rpc.ready() {
                    self.cancel_input(id.to_owned());
                }
                return Ok(());
            }
            if let Some(sequence) = prompt.goal_lookup(&self.rpc) {
                if let Some(observation) = &run.observation
                    && observation.through >= session.goal.dirty
                {
                    match &observation.status {
                        GoalRun::Active => return Ok(()),
                        GoalRun::Stopped {
                            turn_id: Some(turn),
                        } => {
                            let result = if let Some(end) = prompt.ended.get(turn) {
                                prompt_outcome(false, &end.outcome, end.failure)
                            } else if let Some(outcome) = &observation.outcome
                                && session.projection.turn.as_ref() != Some(turn)
                            {
                                prompt_outcome(false, outcome, prompt.model.failure(turn, outcome))
                            } else {
                                return Ok(());
                            };
                            let prompt = session.prompt.take().unwrap();
                            return self.reply_prompt(id, prompt, result);
                        }
                        GoalRun::Unknown | GoalRun::Stopped { turn_id: None } => {
                            if run.awaiting_input(session.projection.through) {
                                return Ok(());
                            }
                            let error = Error::new(-32001, "The goal run's outcome is unknown")
                                .data(json!({"code":"goal_outcome_unknown","sessionId":id,"run":sequence}));
                            return session
                                .prompt
                                .take()
                                .unwrap()
                                .reply
                                .respond_with_error(error);
                        }
                    }
                }
                lookup = Some(sequence);
            } else if session.projection.turn.is_none() && run.finished(&session.goal) {
                let mut prompt = session.prompt.take().unwrap();
                let end = acp::PromptResponse::new(acp::StopReason::EndTurn);
                let result = prompt.terminal.take().unwrap_or(Ok(end));
                return self.reply_prompt(id, prompt, result);
            }
        }
        if (lookup.is_some() || session.goal.stale() || session.goal.retry)
            && session
                .goal
                .reading
                .as_ref()
                .is_none_or(|read| read.run != lookup)
        {
            let at = session.goal.dirty;
            self.next_preparation += 1;
            let token = self.next_preparation;
            session.goal.reading = Some(goal::Reading {
                token,
                at,
                run: lookup,
            });
            let rpc = self.rpc.clone();
            let branch = session.projection.branch.clone();
            let id = id.to_owned();
            let v2 = self.protocol == ProtocolVersion::V2;
            self.spawn(async move {
                let result = if let Some(sequence) = lookup {
                    read_goal_run(&rpc, &id, &branch, at, sequence).await
                } else {
                    read_goal_for(v2, &rpc, &id, &branch, at)
                        .await
                        .map(|current| GoalRunRead { current, run: None })
                };
                Work::GoalRefresh(id, token, result)
            });
        }
        Ok(())
    }

    fn rate_limits_supported(&self) -> bool {
        self.rpc.supports("account.providers")
            && self.rpc.supports("account.status")
            && self.rpc.supports("account.usage")
    }

    fn rate_limits_eligible(&self, id: &str) -> bool {
        if !self.declarations.rate_limits || !self.rate_limits_supported() {
            return false;
        }
        let Some(Slot::Ready(session)) = self.sessions.get(id) else {
            return false;
        };
        if self.protocol == ProtocolVersion::V2
            && (session.v2.switching.is_some()
                || self.resumes.contains_key(id)
                || session.config_delivery != resume::ConfigDelivery::Live
                || session.removal.is_some()
                || self.closing.contains_key(id))
        {
            return false;
        }
        let Some(model) = session.config.model.as_ref() else {
            return false;
        };
        session.config.usage_providers.contains(&model.provider_id)
    }

    fn rate_limits_refresh(&mut self, id: &str) {
        if !self.rate_limits_eligible(id) {
            return;
        }
        if self.rate_limits.scheduled {
            self.rate_limits.again = true;
            return;
        }
        self.start_rate_limits_read();
    }

    fn start_rate_limits_read(&mut self) {
        self.rate_limits.scheduled = true;
        let rpc = self.rpc.clone();
        let reading = Arc::clone(&self.rate_limits_read);
        self.spawn(async move {
            let _reading = reading.lock().await;
            Work::RateLimits {
                reply: None,
                result: crate::lody::rate_limits(&rpc, None).await,
            }
        });
    }

    fn usage(&mut self, id: &str) {
        let Some(Slot::Ready(session)) = self.sessions.get_mut(id) else {
            return;
        };
        if !session.config.methods.contains("session.context.usage") {
            return;
        }
        if self.protocol == ProtocolVersion::V2
            && (session.v2.switching.is_some()
                || self.resumes.contains_key(id)
                || session.config_delivery != resume::ConfigDelivery::Live
                || session.removal.is_some()
                || self.closing.contains_key(id))
        {
            return;
        }
        if session.usage_pending.is_some() {
            if self.protocol == ProtocolVersion::V2 {
                session.usage_again = true;
            }
            return;
        }
        self.next_preparation += 1;
        let token = self.next_preparation;
        session.usage_pending = Some(token);
        let conversation = session.projection.branch.clone();
        let id = id.to_owned();
        let branch = conversation.clone();
        let rpc = self.rpc.clone();
        self.spawn(async move {
            Work::Usage {
                result: rpc
                    .call(
                        "session.context.usage",
                        json!({"sessionId":id,"branchId":conversation}),
                    )
                    .await,
                id,
                branch,
                token,
            }
        });
    }

    async fn usage_v2(
        &mut self,
        id: &str,
        branch: &str,
        token: u64,
        result: Result<Value, Error>,
    ) -> Result<(), Error> {
        let Some(Slot::Ready(session)) = self.sessions.get_mut(id) else {
            return Ok(());
        };
        if session.usage_pending != Some(token) {
            return Ok(());
        }
        session.usage_pending = None;
        let again = std::mem::take(&mut session.usage_again);
        let current = session.projection.branch == branch;
        let settled = session.v2.switching.is_none()
            && !self.resumes.contains_key(id)
            && session.removal.is_none()
            && !self.closing.contains_key(id);
        let client_has_usage = session.client_has_usage;
        if current && settled {
            match result {
                Ok(value) => {
                    if let Some((used, size)) = usage_totals(value)? {
                        self.update_v2(
                            id,
                            v2::SessionUpdate::UsageUpdate(
                                v2::UsageUpdate::new()
                                    .used(MaybeUndefined::Value(used))
                                    .size(MaybeUndefined::Value(size)),
                            ),
                        )?;
                        if let Some(Slot::Ready(session)) = self.sessions.get_mut(id) {
                            session.client_has_usage = true;
                        }
                    }
                }
                Err(error) if context_not_configured(&error) => {
                    if client_has_usage {
                        self.update_v2(
                            id,
                            v2::SessionUpdate::UsageUpdate(
                                v2::UsageUpdate::new()
                                    .used(MaybeUndefined::Null)
                                    .size(MaybeUndefined::Null),
                            ),
                        )?;
                        if let Some(Slot::Ready(session)) = self.sessions.get_mut(id) {
                            session.client_has_usage = false;
                        }
                    }
                }
                Err(_) => {}
            }
        }
        if again {
            self.usage(id);
        }
        Ok(())
    }

    pub(crate) async fn run(
        mut self,
        mut incoming: mpsc::Receiver<Incoming>,
        mut native: rpc::NativeReceiver,
    ) -> Result<(), Error> {
        let cx = self.cx.clone();
        let stop = self.stop.clone();
        let work_stop = self.work_stop.clone();
        let outbox = self.outbox.clone();
        let run = async {
            loop {
                self.follow_children();
                tokio::select! {
                    message = incoming.recv() => match message {
                        Some(Incoming::Request(request, reply)) => {
                            if self.protocol == ProtocolVersion::V2
                                && self.initialized
                                && self.rpc.ready()
                                && (matches!(
                                    request.method.as_str(),
                                    "session/resume" | "session/set_config_option"
                                ) || request.method == "_lody/session/goal" && self.goals())
                                && let Some(id) =
                                    request.params.get("sessionId").and_then(Value::as_str)
                                && let Some(Slot::Ready(s)) = self.sessions.get_mut(id)
                                && s.removal.is_none()
                                && (s
                                    .v2
                                    .switching
                                    .as_ref()
                                    .is_some_and(|switch| switch.post_fork)
                                    || !s.v2.after_fork.is_empty())
                            {
                                s.v2.after_fork.push_back((request, *reply));
                            } else {
                                self.request(request, *reply)?;
                            }
                        }
                        Some(Incoming::Notification(notification)) => self.cancel(notification)?,
                        Some(Incoming::Work(generation, work)) => {
                            for message in native.pending() {
                                self.handle_native(Some(message)).await?;
                            }
                            self.work(generation, *work).await?;
                        }
                        None => return Ok(()),
                    },
                    message = native.recv() => self.handle_native(message).await?,
                }
            }
        };
        let result = tokio::select! {
            biased;
            () = cx.incoming_closed() => {
                outbox.close_inflight();
                work_stop.cancel();
                Ok(())
            }
            () = stop.cancelled() => {
                outbox.close_inflight();
                work_stop.cancel();
                Ok(())
            }
            result = run => result,
        };
        if outbox.failure().is_some() {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), outbox.drained()).await;
        }
        result
    }

    async fn handle_native(&mut self, message: Option<Native>) -> Result<(), Error> {
        match message {
            Some(Native::Notice { method, params }) => self.notice(method, params).await?,
            Some(Native::ToolLive { session, snapshot }) => {
                self.apply_tool_live(&session, snapshot)?
            }
            Some(Native::Lost)
                if self.provider_routes_used || self.pending_provider_routes != 0 =>
            {
                return self.fail_connection();
            }
            Some(Native::Lost) => {
                for id in self.resumes.keys().cloned().collect::<Vec<_>>() {
                    self.disconnect_resume(&id).await?;
                }
                self.lost()?;
            }
            Some(Native::Restored {
                same_instance,
                generation,
                deadline,
            }) => {
                self.restart_pending |= !same_instance;
                if generation != self.rpc.generation() || !self.rpc.ready() {
                    return Ok(());
                }
                if self.protocol == ProtocolVersion::V2 && !self.missing_v2_features().is_empty() {
                    return self.fail_connection();
                }
                let restarted = std::mem::take(&mut self.restart_pending);
                self.restore(!restarted, generation, deadline)
            }
            Some(Native::Closed) | None => {
                return self.fail_connection();
            }
        }
        Ok(())
    }
}

fn fold_questions(
    pending: &mut dim_client::question::Pending,
    branch: &str,
    event: &Event,
) -> Vec<dim_client::question::Settled> {
    match &event.content {
        EventContent::ToolCall(data) => {
            pending.asked(branch, &event.id, &data.request_id, &data.calls);
            Vec::new()
        }
        EventContent::ToolResult(data) => pending.answered(branch, data),
        _ => Vec::new(),
    }
}

fn decode_native<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, Error> {
    serde_json::from_value(value).map_err(|error| {
        Error::internal_error()
            .data(json!({"code":"invalid_native_notification","detail":error.to_string()}))
    })
}

pub(crate) fn encode_native(value: impl Serialize) -> Result<Value, Error> {
    serde_json::to_value(value).map_err(|_| Error::internal_error())
}

const MAX_ANCESTOR_PAGES: usize = 8;
const ANCESTOR_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
fn degradable(error: &Error) -> bool {
    !error
        .data
        .as_ref()
        .is_some_and(|data| data["code"] == "daemon_unavailable")
}

fn cursor_error(error: dim_client::Error) -> Error {
    Error::internal_error()
        .data(json!({"code":"invalid_history_cursor","detail":error.to_string()}))
}

fn invalid_cursor() -> Error {
    Error::new(-32602, "Invalid history cursor").data(json!({"code":"invalid_history_cursor"}))
}

async fn history_page(
    context: &PageContext<'_>,
    branch: &str,
    window: &mut Window,
    done_ends_page: bool,
    limit: Option<usize>,
) -> Result<bool, Error> {
    let args = match limit {
        Some(limit) => context.mode.page_params(
            context.session,
            branch,
            window.before,
            window.through,
            limit,
        ),
        None => window.params_with_display(context.session, branch, context.mode),
    };
    if context.display {
        let page: DisplayPage = context.rpc.typed("session.history.display", args).await?;
        if done_ends_page {
            window.push_display(page, context.mode)
        } else {
            window.push(page.into())
        }
    } else {
        let page: HistoryWindow = context.rpc.typed("session.history", args).await?;
        window.push(page)
    }
    .map_err(cursor_error)
}

fn missing_inputs(events: &[Event], after: u64) -> HashSet<String> {
    let mut ids = HashSet::new();
    for event in events.iter().rev() {
        match &event.content {
            EventContent::InputConsumed(data) if event.sequence > after => {
                ids.insert(data.input_id.clone());
            }
            EventContent::Input(_) => {
                ids.remove(&event.id);
            }
            _ => {}
        }
    }
    ids
}

const BACKFILL_TURN_LIMIT: usize = 4096;

async fn resolve_inputs(
    context: &PageContext<'_>,
    chain: &Chain,
    segment: usize,
    before: u64,
    through: u64,
    missing: &mut HashSet<String>,
    found: &mut HashMap<String, UserInput>,
) -> Result<(), Error> {
    let limit = if context.mode.is_transcript() {
        EARLIER_ENTRIES_LIMIT
    } else {
        BACKFILL_TURN_LIMIT
    };
    let mut index = segment;
    let mut window = if before > 1 {
        Window::page(Some(before), Some(through))
    } else if index == 0 {
        missing.clear();
        return Ok(());
    } else {
        index -= 1;
        Window::through(chain.cut(index).expect("ancestor cut"))
    };
    loop {
        history_page(context, chain.branch(index), &mut window, true, Some(limit)).await?;
        for event in window.take() {
            if let EventContent::Input(data) = &event.content
                && missing.remove(&event.id)
                && let Some(user) = &data.user
            {
                found.insert(event.id.clone(), user.clone());
            }
        }
        if missing.is_empty() {
            return Ok(());
        }
        if let Some(low) = window.before {
            let through = window.through;
            window = Window::page(Some(low), through);
            continue;
        }
        if index == 0 {
            missing.clear();
            return Ok(());
        }
        index -= 1;
        window = Window::through(chain.cut(index).expect("ancestor cut"));
    }
}

struct ChainPage {
    offset: u64,
    branch: String,
    events: Vec<Event>,
    inputs: HashMap<String, UserInput>,
    before: Option<u64>,
    through: u64,
}

async fn read_page(
    context: &PageContext<'_>,
    chain: &Chain,
    before: Option<u64>,
    through: Option<u64>,
    limit: usize,
    budget: Option<&mut Budget>,
) -> Result<ChainPage, Error> {
    let (index, mut window) = chain.window(before, through)?;
    let offset = chain.offset(index);
    let branch = chain.branch(index);
    history_page(
        context,
        branch,
        &mut window,
        chain.branch != ROOT_BRANCH_ID,
        Some(limit),
    )
    .await?;
    let reply_through =
        through.unwrap_or_else(|| offset + window.through.expect("a read carries its cutoff"));
    let next = window.before;
    let low = next.unwrap_or(1);
    let through = window.through.expect("a read carries its cutoff");
    let mut events = window.take();
    if budget.is_some() && chain.cut(index).is_some() {
        events = settle_inherited_events(events);
    }
    let mut missing = missing_inputs(&events, 0);
    let mut inputs = HashMap::new();
    if !missing.is_empty() {
        resolve_inputs(
            context,
            chain,
            index,
            low,
            through,
            &mut missing,
            &mut inputs,
        )
        .await?;
    }
    if let Some(budget) = budget {
        history_tools::restore_calls(context, branch, low, through, &mut events, budget).await?;
    }
    Ok(ChainPage {
        offset,
        branch: branch.to_owned(),
        events,
        inputs,
        before: chain.encode(index, next),
        through: reply_through,
    })
}

async fn read_pages(
    context: &PageContext<'_>,
    chain: &Chain,
    cursor: &mut Option<u64>,
    through: Option<u64>,
    rows: &mut usize,
    pages: &mut usize,
    segments: &mut Vec<SegmentHistory>,
) -> Result<(), Error> {
    while let Some(before) = *cursor {
        if *rows >= LOAD_ROW_IDENTITY_LIMIT || *pages == MAX_ANCESTOR_PAGES {
            return Ok(());
        }
        let limit = match chain.locate(before - 1) {
            Some((index, local)) if chain.cut(index).is_some_and(|cut| cut == local) => {
                INITIAL_ENTRIES_LIMIT
            }
            _ => EARLIER_ENTRIES_LIMIT,
        };
        let page = read_page(context, chain, Some(before), through, limit, None).await?;
        *pages += 1;
        *rows += count_row_identities(&page.events);
        if let Some(last) = segments.last_mut()
            && last.branch == page.branch
        {
            let mut events = page.events;
            events.extend(std::mem::take(&mut last.events));
            last.events = events;
            last.inputs.extend(page.inputs);
        } else {
            segments.push(SegmentHistory {
                offset: page.offset,
                branch: page.branch,
                events: page.events,
                inputs: page.inputs,
            });
        }
        *cursor = page.before;
    }
    Ok(())
}

async fn read_chain_page(
    context: &PageContext<'_>,
    chain: &Chain,
    cwd: String,
    compaction_updates: bool,
    before: Option<u64>,
    through: Option<u64>,
    limit: usize,
) -> Result<HistoryRead, Error> {
    let mut pages = 0;
    let mut budget = Budget {
        deadline: tokio::time::Instant::now() + ANCESTOR_TIMEOUT,
        remaining: MAX_ANCESTOR_PAGES,
    };
    let mut pending = before;
    let mut snapshot = None;
    loop {
        let cutoff = through.or(snapshot);
        let page = read_page(context, chain, pending, cutoff, limit, Some(&mut budget)).await?;
        snapshot.get_or_insert(page.through);
        pages += 1;
        let encoded = page.before;
        let complete = encoded.is_none() && chain.reaches_root;
        let mut projection = Projection::new(page.branch, cwd.clone(), compaction_updates);
        projection.inputs = page.inputs;
        let mut updates = Vec::new();
        for event in &page.events {
            for update in projection.event(event) {
                updates.push((ToolSource::of(event, page.offset), update));
            }
        }
        if chain.branch != ROOT_BRANCH_ID
            && updates.is_empty()
            && encoded.is_some()
            && pages < MAX_ANCESTOR_PAGES
        {
            pending = encoded;
            continue;
        }
        return Ok(HistoryRead {
            updates,
            through: snapshot.unwrap(),
            before: encoded,
            complete,
        });
    }
}

pub(super) async fn change_goal(
    rpc: &Rpc,
    id: &str,
    branch: &str,
    action: ActionName,
    objective: Option<String>,
) -> Result<u64, Error> {
    GoalQuery {
        session_id: id,
        branch_id: branch,
        objective,
        run: None,
    }
    .change(rpc, action)
    .await
}

#[derive(Deserialize)]
pub(crate) struct GoalChanged {
    sequence: u64,
}

impl GoalQuery<'_> {
    async fn change(&self, rpc: &Rpc, action: ActionName) -> Result<u64, Error> {
        let result: GoalChanged = rpc.typed(action.method(), encode_native(self)?).await?;
        Ok(result.sequence)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GoalQuery<'a> {
    session_id: &'a str,
    branch_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    objective: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    run: Option<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TurnQuery<'a> {
    session_id: &'a str,
    branch_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    turn_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    through: Option<u64>,
}

async fn input_turn(
    rpc: &Rpc,
    id: &str,
    prepared: &Prepared,
    input: &mut String,
) -> Result<TurnRead, Error> {
    if !rpc.supports("session.turn.get.inputId") {
        return Err(
            Error::new(-32001, "App Server lacks selected input turn lookup")
                .data(json!({"code":"input_turn_lookup_unavailable"})),
        );
    }
    loop {
        let query = json!({
            "sessionId":id,"branchId":prepared.branch,"through":prepared.through,"inputId":input
        });
        let read: TurnRead = rpc.typed("session.turn.get", query).await?;
        if read.input_deleted
            && let Some(next) = read.replaced_by
        {
            *input = next;
        } else {
            return Ok(read);
        }
    }
}

const OPTIONAL_GOAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

pub(super) async fn read_goal(
    rpc: &Rpc,
    id: &str,
    branch: &str,
    at: u64,
) -> Result<GoalRead, Error> {
    let query = GoalQuery {
        session_id: id,
        branch_id: branch,
        objective: None,
        run: None,
    };
    let read: GoalRead = rpc.typed("session.goal.get", encode_native(query)?).await?;
    if read.branch_id != branch || read.through < at {
        return Err(Error::new(-32001, "Invalid goal snapshot position"));
    }
    Ok(read)
}

async fn read_goal_run(
    rpc: &Rpc,
    id: &str,
    branch: &str,
    at: u64,
    sequence: u64,
) -> Result<GoalRunRead, Error> {
    let query = GoalQuery {
        session_id: id,
        branch_id: branch,
        objective: None,
        run: Some(sequence),
    };
    let read: GoalRunRead = tokio::time::timeout(
        OPTIONAL_GOAL_TIMEOUT,
        rpc.typed("session.goal.get", encode_native(query)?),
    )
    .await
    .map_err(|_| Error::new(-32001, "Timed out reading goal run"))??;
    if read.current.branch_id != branch || read.current.through < at {
        return Err(Error::new(-32001, "Invalid goal snapshot position"));
    }
    Ok(read)
}

async fn read_goal_turn(
    rpc: &Rpc,
    id: &str,
    branch: &str,
    turn_id: &str,
) -> Result<Option<TurnOutcome>, Error> {
    let query = TurnQuery {
        session_id: id,
        branch_id: branch,
        turn_id: Some(turn_id),
        through: None,
    };
    let read: TurnRead = tokio::time::timeout(
        OPTIONAL_GOAL_TIMEOUT,
        rpc.typed("session.turn.get", encode_native(query)?),
    )
    .await
    .map_err(|_| Error::new(-32001, "Timed out reading goal turn"))??;
    let unavailable = || {
        Error::new(-32001, "The goal turn's outcome is unavailable")
            .data(json!({"code":"turn_outcome_unavailable","turnId":turn_id}))
    };
    let turn = read
        .turn
        .filter(|t| read.branch_id == branch && t.turn_id == turn_id)
        .ok_or_else(unavailable)?;
    turn.ended
        .then(|| turn.outcome.ok_or_else(unavailable))
        .transpose()
}

pub(super) async fn read_goal_for(
    v2: bool,
    rpc: &Rpc,
    id: &str,
    branch: &str,
    at: u64,
) -> Result<GoalRead, Error> {
    let read = read_goal(rpc, id, branch, at);
    if !v2 {
        return read.await;
    }
    tokio::time::timeout(OPTIONAL_GOAL_TIMEOUT, read)
        .await
        .map_err(|_| Error::new(-32001, "Timed out reading session goal"))?
}

pub(super) async fn read_goal_optional(
    rpc: &Rpc,
    id: &str,
    branch: &str,
    at: u64,
) -> Option<GoalRead> {
    read_goal_for(true, rpc, id, branch, at).await.ok()
}

async fn attach_session(
    rpc: &Rpc,
    id: &str,
    expected_cwd: Option<String>,
    expected_config: Option<&SessionConfigExpectation>,
) -> Result<Attached, Error> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Attach<'a> {
        session_id: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        expected_cwd: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        expected_config: Option<&'a SessionConfigExpectation>,
        #[serde(skip_serializing_if = "Option::is_none")]
        display: Option<bool>,
    }
    rpc.typed(
        "session.attach",
        encode_native(Attach {
            session_id: id,
            expected_cwd,
            expected_config,
            display: (rpc.supports("session.history.display")
                && rpc.supports("session.history.detail"))
            .then_some(true),
        })?,
    )
    .await
}

async fn attach_history(
    rpc: &Rpc,
    id: &str,
    expected_cwd: Option<String>,
    expected_config: Option<&SessionConfigExpectation>,
    route_admission: Option<OwnedRwLockReadGuard<()>>,
) -> Result<(Attached, Option<dim_client::wire::BranchDirectory>), Error> {
    if expected_cwd.is_some() && !rpc.supports("session.attach.expectedCwd") {
        return Err(
            Error::new(-32001, "App Server lacks checked Session attachment")
                .data(json!({"code":"checked_attach_unavailable"})),
        );
    }
    let attached = attach_session(rpc, id, expected_cwd, expected_config)
        .await
        .map_err(|error| {
            if error.data.as_ref().is_some_and(|data| {
                matches!(
                    data["nativeAppError"].as_str(),
                    Some("session_closed" | "session_not_found")
                )
            }) {
                crate::protocol::session_not_found(id)
            } else {
                error
            }
        })?;
    drop(route_admission);
    let directory: Option<dim_client::wire::BranchDirectory> = if rpc.supports("session.branches") {
        Some(
            rpc.typed("session.branches", json!({"sessionId":id}))
                .await?,
        )
    } else {
        None
    };
    Ok((attached, directory))
}

impl<'a> PageContext<'a> {
    fn new(rpc: &'a Rpc, session: &'a str) -> Self {
        Self {
            rpc,
            session,
            mode: DisplayMode::negotiate(|feature| rpc.supports(feature)),
            display: rpc.supports("session.history.display")
                && rpc.supports("session.history.detail"),
        }
    }
}

impl SegmentHistory {
    fn gap(&self, missing: &HashSet<String>) -> Option<u64> {
        self.events
            .iter()
            .rev()
            .find_map(|event| match &event.content {
                EventContent::InputConsumed(data) if missing.contains(&data.input_id) => {
                    Some(event.sequence + 1)
                }
                _ => None,
            })
    }
}
async fn restore_inputs(
    context: &PageContext<'_>,
    chain: &Chain,
    child: &mut SegmentHistory,
    through: u64,
    low: Option<u64>,
    missing: &mut HashSet<String>,
    deadline: tokio::time::Instant,
) -> Result<(), Error> {
    if missing.is_empty() || tokio::time::Instant::now() >= deadline {
        return Ok(());
    }
    let outcome = tokio::time::timeout_at(
        deadline,
        resolve_inputs(
            context,
            chain,
            chain.current(),
            low.unwrap_or(1),
            through,
            missing,
            &mut child.inputs,
        ),
    )
    .await;
    if let Ok(Err(error)) = outcome
        && !degradable(&error)
    {
        return Err(error);
    }
    Ok(())
}

enum Opening {
    Load,
    Resume(String, u64),
    Recover,
}

async fn read_history(
    rpc: &Rpc,
    id: &str,
    attached: Attached,
    directory: Option<dim_client::wire::BranchDirectory>,
    opening: Opening,
    capabilities: HistoryCapabilities,
    live_reads: Option<&LiveReads>,
) -> Result<Prepared, Error> {
    let grantable = attached
        .origin
        .as_deref()
        .is_some_and(|origin| origin != "internal")
        && attached.parent_session_id.is_none();
    let conversation = attached
        .default_branch
        .as_ref()
        .map(|cursor| cursor.branch_id.clone())
        .or_else(|| {
            directory
                .as_ref()
                .and_then(|directory| directory.default_branch_id.clone())
        })
        .unwrap_or_else(|| ROOT_BRANCH_ID.to_owned());
    let seeded = attached.default_branch.is_none() || conversation == ROOT_BRANCH_ID;
    let model = if seeded {
        attached.configuration()
    } else {
        None
    };

    let context = PageContext::new(rpc, id);
    if !rpc.supports("session.history.latestTurn") {
        return Err(Error::internal_error().data(json!({"code":"bounded_history_unavailable"})));
    }
    let mut window = Window::default();
    let done = conversation != ROOT_BRANCH_ID;
    while !history_page(&context, &conversation, &mut window, done, None).await? {}
    let mut history = window.take();
    let through = window.through.expect("window cutoff");
    let deadline = tokio::time::Instant::now() + ANCESTOR_TIMEOUT;
    let recovering = match opening {
        Opening::Resume(branch, after) if branch == conversation => {
            for _ in 0..MAX_ANCESTOR_PAGES {
                if window.before.is_none_or(|low| low <= after + 1) {
                    break;
                }
                let page = history_page(&context, &conversation, &mut window, done, None);
                let Ok(result) = tokio::time::timeout_at(deadline, page).await else {
                    break;
                };
                result?;
                let mut older = window.take();
                older.append(&mut history);
                history = older;
            }
            true
        }
        Opening::Recover => true,
        _ => false,
    };
    let before = window.before;
    let chain = Chain::new(directory.as_ref(), &conversation);
    let current = chain.current();
    let mut child_low = before;
    let mut child = SegmentHistory {
        offset: chain.offset(current),
        branch: conversation.clone(),
        events: history,
        inputs: HashMap::new(),
    };
    let mut replay_history = !recovering && live_reads.is_none();
    if !recovering && (conversation != ROOT_BRANCH_ID || replay_history) {
        let mut missing = missing_inputs(&child.events, 0);
        restore_inputs(
            &context,
            &chain,
            &mut child,
            through,
            before,
            &mut missing,
            deadline,
        )
        .await?;
        if let Some(low) = child.gap(&missing) {
            replay_history = false;
            child_low = Some(low);
            let cut = child.events.partition_point(|e| e.sequence < low);
            let retained = missing_inputs(&child.events[cut..], 0);
            for event in child.events.drain(..cut) {
                if retained.contains(&event.id)
                    && let EventContent::Input(data) = event.content
                    && let Some(user) = data.user
                {
                    child.inputs.insert(event.id, user);
                }
            }
        }
    }
    let mut segments = Vec::new();
    let mut before_cursor = chain.encode(current, child_low);
    if conversation != ROOT_BRANCH_ID && !recovering && before.is_none() && child_low.is_none() {
        let mut cursor = chain.encode(current, None);
        let mut rows = count_row_identities(&child.events);
        let mut pages = 0;
        let outcome = tokio::time::timeout_at(
            deadline,
            read_pages(
                &context,
                &chain,
                &mut cursor,
                chain.encode(current, Some(through)),
                &mut rows,
                &mut pages,
                &mut segments,
            ),
        )
        .await;
        replay_history &= matches!(outcome, Ok(Ok(())));
        if let Ok(Err(error)) = outcome
            && !degradable(&error)
        {
            return Err(error);
        }
        before_cursor = cursor;
    }
    for segment in &mut segments {
        if segment.branch != conversation {
            segment.events = settle_inherited_events(std::mem::take(&mut segment.events));
        }
    }
    segments.insert(0, child);
    segments.reverse();
    if replay_history
        && let Some(segment) = segments.first_mut()
        && let Some(cursor) = before_cursor
        && let Some((index, low)) = chain.locate(cursor)
    {
        history_tools::restore_calls(
            &context,
            &segment.branch,
            low,
            chain.cut(index).unwrap_or(through),
            &mut segment.events,
            &mut Budget {
                deadline,
                remaining: MAX_ANCESTOR_PAGES,
            },
        )
        .await?;
    }
    let mut config = Config::read(rpc, id, &conversation, model).await?;
    let mut model_through = if seeded {
        dim_client::wire::resume_cursor(
            attached.default_branch.as_ref(),
            attached.sequence,
            &conversation,
        )
        .unwrap_or(0)
    } else {
        0
    };
    if !seeded && rpc.supports("session.model.get") {
        let (cutoff, adopted) =
            crate::config::adopted(rpc, id, &conversation, Some(through)).await?;
        config.model = adopted;
        model_through = cutoff;
    }
    let mut read = resume::Read::opening(id, &conversation, Some(through));
    let mut questions = Vec::new();
    if config.methods.contains("session.question.pending") {
        if let Some(tree) = &directory {
            for branch in tree.branches.iter().filter(|b| b.state != "ended") {
                let cut = (branch.branch_id == conversation).then_some(through);
                let mut read = resume::Read::opening(id, &branch.branch_id, cut);
                read.questions(rpc, &mut questions).await?;
            }
        } else {
            read.questions(rpc, &mut questions).await?;
        }
    }
    let tasks = if config.methods.contains("session.exec.pending") {
        read.tasks(rpc).await?
    } else {
        Vec::new()
    };
    let delegations = if config.methods.contains("session.collaboration.pending") {
        read.delegations(rpc).await?
    } else {
        Vec::new()
    };
    let mut inputs = Vec::new();
    if config.methods.contains("session.input.pending") {
        loop {
            let page: PendingInputs = rpc
                .typed("session.input.pending", encode_native(&read)?)
                .await?;
            inputs.extend(page.inputs);
            if !read.advance(page.branch_id, page.through, page.next)? {
                break;
            }
        }
    }
    let turn: TurnRead = rpc
        .typed(
            "session.turn.get",
            json!({"sessionId":id,"branchId":conversation,"through":through}),
        )
        .await?;
    let output = turn.output;
    let turn = turn.turn.filter(|t| !t.ended);
    let goal = if capabilities.goals && config.methods.contains("session.goal.get") {
        if live_reads.is_some() {
            read_goal_optional(rpc, id, &conversation, through).await
        } else {
            read_goal(rpc, id, &conversation, through).await.ok()
        }
    } else {
        None
    };
    let mut question_live = Vec::new();
    if config.methods.contains(dim_agent_types::TOOL_LIVE_FEATURE) {
        if let Some(reads) = live_reads {
            resume::read_open_live(
                rpc,
                id,
                Some(&conversation),
                directory.as_ref(),
                config.methods.contains("session.question.pending"),
                reads,
            )
            .await?;
        } else if capabilities.form && config.methods.contains("session.question.respond") {
            let mut seen = HashSet::new();
            for page in &questions {
                if !page.batches.is_empty() && seen.insert(&page.branch_id) {
                    question_live.push(resume::read_live(rpc, id, &page.branch_id).await?);
                }
            }
        }
    }
    Ok(Prepared {
        question_live,
        directory,
        goal,
        branch: conversation,
        grantable,
        history: segments,
        chain,
        child_low,
        before: before_cursor,
        through,
        config,
        title: attached.title,
        title_revision: attached.title_revision,
        title_source: attached.title_source,
        questions,
        tasks,
        delegations,
        inputs,
        turn,
        output,
        model_through,
        agent_id: attached.agent_id,
    })
}
