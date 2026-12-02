//! The loop file `scheduler/loops.json`: one inner v2 JSON document inside the
//! host's `{version, text}` envelope, kept by the same
//! [`FileScope`](dim_app_server::plugin_files::FileScope) withLock and replace transactions as the run
//! history (design §12). A loop is a session-scoped record
//! whose rounds are ordinary `input/message` inputs of one branch.
//!
//! A fixed cadence skips a due window while its previous round is still pending
//! in the target branch, which it reads through `inputQueue.pending`; a skipped
//! window writes nothing and the next one is computed again (design 12.2).
use crate::{
    document::{MAX_PROMPT_BYTES, Schedule, canonical_instant, format_instant},
    engine::sessions,
    methods::{PROMPT_PREVIEW_BYTES, Shared, face_arguments, face_call, face_failure, truncate},
    runs::SchedulerError,
    session::{
        LoopList, LoopListParams, LoopStartParams, LoopStopParams, LoopUpdateParams,
        loop_list_scope, loop_start_request, loop_stop_target, loop_update_request,
    },
};
use dim_agent_capabilities::session_broadcast::{SessionNotice, notify};
use dim_agent_types::markup::escaped;
use jiff::{SignedDuration, Timestamp};
use rutis_bridge::session::{Error as BridgeError, HostDispatch, Reply, Value as BridgeValue};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::HashSet,
    sync::{Arc, atomic::Ordering},
};

/// The file inside the host-authorized `scheduler/` directory.
pub const LOOPS_FILE: &str = "scheduler/loops.json";
const FORMAT_VERSION: u32 = 2;
/// At most this many live loops per Session (§12.5).
pub const MAX_LOOPS_PER_SESSION: usize = 8;
/// A fixed cadence: at least a minute, at most seven days (design 12.2).
pub const MIN_EVERY_SECONDS: u64 = 60;
pub const MAX_EVERY_SECONDS: u64 = 7 * 24 * 60 * 60;
/// How long a finished loop is kept for `list` (§12.5).
const RETENTION_AFTER_TERMINAL: SignedDuration = SignedDuration::from_hours(7 * 24);
/// Creation + this is a loop's `expires_at`.
const LIFETIME: SignedDuration = SignedDuration::from_hours(7 * 24);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoopState {
    /// A round is due, or delivered and the next one is armed.
    Running,
    /// The branch accepted the one-shot input.
    Done,
    /// The user or the model stopped it, or its target is gone.
    Stopped,
    /// `expires_at` passed.
    Expired,
}

impl LoopState {
    /// The wire name, as the file and `session.loop.list` spell it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Done => "done",
            Self::Stopped => "stopped",
            Self::Expired => "expired",
        }
    }

    /// A terminal state is never delivered again and carries `settled_at`.
    pub fn is_terminal(self) -> bool {
        self != Self::Running
    }

    /// A state that may still deliver a round.
    pub fn is_live(self) -> bool {
        !self.is_terminal()
    }
}

/// The two cadences. `Every` is rounded up to whole minutes and carries the
/// anchor its windows are counted from, so window `k` is
/// `anchor + k * every_seconds` (§12.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Cadence {
    Once {},
    Every { every_seconds: u64, anchor: String },
}

impl Cadence {
    pub fn every_seconds(&self) -> Option<u64> {
        match self {
            Self::Once {} => None,
            Self::Every { every_seconds, .. } => Some(*every_seconds),
        }
    }

    /// The first window strictly after `now`, for a fixed cadence: a stretch of
    /// missed windows is one round, never a burst (§12.2). Windows are counted
    /// in milliseconds, so a `now` a fraction of a second past a window is
    /// inside that window and the answer is the following one.
    pub fn next_window_at(&self, now: Timestamp) -> Option<Timestamp> {
        let Self::Every {
            every_seconds,
            anchor,
        } = self
        else {
            return None;
        };
        let anchor = canonical_instant(anchor)?;
        if now < anchor {
            return Some(anchor);
        }
        let step_ms = i64::try_from(*every_seconds).ok()?.checked_mul(1_000)?;
        let elapsed_ms = i64::try_from(now.duration_since(anchor).as_millis()).ok()?;
        let windows = elapsed_ms.checked_div(step_ms)?.checked_add(1)?;
        anchor
            .checked_add(SignedDuration::from_millis(step_ms.checked_mul(windows)?))
            .ok()
    }
}

/// The fixed interval a loop may carry, rounded up to whole minutes and inside
/// the allowed range; `Err` is the message a refusal carries.
pub fn fixed_seconds(seconds: u64) -> Result<u64, String> {
    if seconds == 0 || seconds > MAX_EVERY_SECONDS {
        return Err(format!(
            "every_seconds must be at least {MIN_EVERY_SECONDS} and at most {MAX_EVERY_SECONDS}"
        ));
    }
    Ok(seconds.div_ceil(60) * 60)
}

/// One loop record. `round` is the round the next delivery carries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Loop<C = Cadence, S = LoopState> {
    pub loop_id: String,
    pub session_id: String,
    pub branch_id: String,
    pub prompt: String,
    pub cadence: C,
    pub state: S,
    /// The next due instant while scheduled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_at: Option<String>,
    /// The round number the next delivery carries: rounds are 1-based.
    pub round: u64,
    /// The round whose input may be unsettled: written before any external
    /// effect and cleared once the delivery settles (A.5, §12.3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivering_round: Option<u64>,
    pub expires_at: String,
    pub created_at: String,
    /// The input id of the last delivered round, while it may still be
    /// pending in the target branch. Fixed cadence reads
    /// `inputQueue.pending` for it before a window delivers again (§12.5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_input_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_round_at: Option<String>,
    /// Why the loop stopped, when its target was gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<String>,
}

impl Loop {
    /// The record invariants. A violation makes the whole file invalid, so the
    /// bytes stay unchanged.
    pub fn validate(&self) -> Result<(), String> {
        let timestamp = |text: &str| canonical_instant(text).is_some();
        if self.loop_id.is_empty()
            || self.session_id.is_empty()
            || self.branch_id.is_empty()
            || self.prompt.is_empty()
            || self.prompt.len() > MAX_PROMPT_BYTES
        {
            return Err(format!(
                "loop {} has an empty field or an oversized prompt",
                self.loop_id
            ));
        }
        if !timestamp(&self.expires_at) || !timestamp(&self.created_at) {
            return Err(format!(
                "loop {} has a non-canonical timestamp",
                self.loop_id
            ));
        }
        if self.settled_at.is_some() != self.state.is_terminal() {
            return Err(format!("loop {} is inconsistent", self.loop_id));
        }
        if self.state.is_terminal() && self.next_at.is_some() {
            return Err(format!(
                "loop {} is terminal but holds a next_at",
                self.loop_id
            ));
        }
        // A running loop with a round outstanding may hold no `next_at`: the
        // round's input is unsettled, and the settle decides what follows.
        if self.state == LoopState::Running
            && self.next_at.is_none()
            && self.delivering_round.is_none()
        {
            return Err(format!("loop {} runs without a next_at", self.loop_id));
        }
        if self.round == 0 || self.delivering_round.is_some_and(|r| r != self.round) {
            return Err(format!("loop {} has an invalid round", self.loop_id));
        }
        if let Cadence::Every {
            every_seconds,
            anchor,
        } = &self.cadence
        {
            if !(MIN_EVERY_SECONDS..=MAX_EVERY_SECONDS).contains(every_seconds)
                || !every_seconds.is_multiple_of(60)
            {
                return Err(format!(
                    "loop {} has an out-of-range every_seconds",
                    self.loop_id
                ));
            }
            if !timestamp(anchor) {
                return Err(format!("loop {} has a non-canonical anchor", self.loop_id));
            }
        }
        for (name, text) in [
            ("next_at", self.next_at.as_deref()),
            ("last_round_at", self.last_round_at.as_deref()),
            ("settled_at", self.settled_at.as_deref()),
        ] {
            if let Some(text) = text
                && !timestamp(text)
            {
                return Err(format!("loop {} has a non-canonical {name}", self.loop_id));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LoopFile<T> {
    version: u32,
    loops: T,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum LegacyCadence {
    SelfPaced {},
    Every { every_seconds: u64, anchor: String },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum LegacyState {
    Running,
    Waiting,
    Stopped,
    Expired,
}

impl Loop<LegacyCadence, LegacyState> {
    fn migrate(self, now: Timestamp) -> Result<Loop, SchedulerError> {
        let cadence = match self.cadence {
            LegacyCadence::SelfPaced {} => Cadence::Once {},
            LegacyCadence::Every {
                every_seconds,
                anchor,
            } => Cadence::Every {
                every_seconds,
                anchor,
            },
        };
        let mut reason = self.stopped_reason;
        let mut settled_at = self.settled_at;
        let state = match self.state {
            LegacyState::Waiting => {
                if self.next_at.is_some()
                    || settled_at.is_some()
                    || !matches!(cadence, Cadence::Once {})
                {
                    return Err(SchedulerError::invalid_data("inconsistent waiting loop"));
                }
                reason = Some("self_paced_retired".to_owned());
                settled_at = Some(stamp(now));
                LoopState::Stopped
            }
            LegacyState::Running => LoopState::Running,
            LegacyState::Stopped => LoopState::Stopped,
            LegacyState::Expired => LoopState::Expired,
        };
        Ok(Loop {
            cadence,
            state,
            settled_at,
            stopped_reason: reason,
            loop_id: self.loop_id,
            session_id: self.session_id,
            branch_id: self.branch_id,
            prompt: self.prompt,
            next_at: self.next_at,
            round: self.round,
            delivering_round: self.delivering_round,
            expires_at: self.expires_at,
            created_at: self.created_at,
            last_input_id: self.last_input_id,
            last_round_at: self.last_round_at,
        })
    }
}

fn decode(text: Option<&str>, now: Timestamp) -> Result<(bool, Vec<Loop>), SchedulerError> {
    let Some(text) = text else {
        return Ok((false, Vec::new()));
    };
    let invalid =
        |error: serde_json::Error| SchedulerError::invalid_data(format!("loops.json: {error}"));
    let file: LoopFile<&serde_json::value::RawValue> =
        serde_json::from_str(text).map_err(invalid)?;
    let records: Vec<Loop> = match file.version {
        1 => serde_json::from_str::<Vec<Loop<LegacyCadence, LegacyState>>>(file.loops.get())
            .map_err(invalid)?
            .into_iter()
            .map(|record| record.migrate(now))
            .collect::<Result<_, _>>()?,
        FORMAT_VERSION => serde_json::from_str(file.loops.get()).map_err(invalid)?,
        other => {
            return Err(SchedulerError::invalid_data(format!(
                "loops.json has unknown version {other}"
            )));
        }
    };
    let mut seen = HashSet::new();
    for record in &records {
        if !seen.insert(record.loop_id.as_str()) {
            return Err(SchedulerError::invalid_data(format!(
                "loops.json repeats loop {}",
                record.loop_id
            )));
        }
        record.validate().map_err(SchedulerError::invalid_data)?;
    }
    Ok((file.version == 1, records))
}

fn encode(loops: &[Loop]) -> String {
    serde_json::to_string(&LoopFile {
        version: FORMAT_VERSION,
        loops,
    })
    .expect("loop records contain only serializable fields")
}

/// Reads the records and atomically upgrades a validated v1 document.
pub async fn read(
    files: &dim_app_server::plugin_files::FileScope,
    now: Timestamp,
) -> Result<Vec<Loop>, SchedulerError> {
    files
        .with_lock(LOOPS_FILE, move |current| match decode(current, now) {
            Ok((migrated, records)) => (migrated.then(|| encode(&records)), Ok(records)),
            Err(error) => (None, Err(error)),
        })
        .await?
}

/// Applies `change` to the records under the file lock. `change` returns
/// whether it modified them; an unmodified list is not written back.
async fn update<R: Send + 'static, F>(
    files: &dim_app_server::plugin_files::FileScope,
    instant: impl FnOnce() -> Timestamp + Send + 'static,
    change: F,
) -> Result<R, SchedulerError>
where
    F: FnOnce(&mut Vec<Loop>, Timestamp) -> Result<(bool, R), SchedulerError> + Send + 'static,
{
    files
        .with_lock(LOOPS_FILE, move |current| {
            let now = instant();
            let (migrated, mut loops) = match decode(current, now) {
                Ok(file) => file,
                Err(error) => return (None, Err(error)),
            };
            match change(&mut loops, now) {
                Ok((changed, value)) => ((migrated || changed).then(|| encode(&loops)), Ok(value)),
                Err(error) => (None, Err(error)),
            }
        })
        .await?
}

fn stamp(instant: Timestamp) -> String {
    format_instant(instant)
}

fn bounded_schedule(
    schedule: Schedule,
    now: Timestamp,
    expires_at: Timestamp,
    immediate: bool,
) -> Result<(Cadence, Timestamp), SchedulerError> {
    match schedule {
        Schedule::At(at)
            if at.at.as_millisecond() > now.as_millisecond()
                && at.at.as_millisecond() < expires_at.as_millisecond() =>
        {
            Ok((Cadence::Once {}, at.at))
        }
        Schedule::At(_) => Err(SchedulerError::new(
            "loop_invalid",
            "at must be in the future and before loop expiry; use persist: true for a later deadline",
        )),
        Schedule::Cron(_) => Err(SchedulerError::new(
            "loop_invalid",
            "bounded schedules accept after_minutes, at or every_minutes; use persist: true for cron",
        )),
        Schedule::Every(interval) => {
            let seconds = fixed_seconds(u64::from(interval.every_minutes) * 60)
                .map_err(|message| SchedulerError::new("loop_invalid", message))?;
            let first = if immediate {
                now
            } else {
                now + SignedDuration::from_secs(seconds as i64)
            };
            Ok((
                Cadence::Every {
                    every_seconds: seconds,
                    anchor: stamp(now),
                },
                first,
            ))
        }
    }
}

/// The marker text of round `round` (§12.3).
pub fn marker(loop_id: &str, round: u64) -> String {
    format!(
        "<dim-scheduler kind=\"loop\" loop=\"{}\" round=\"{round}\"></dim-scheduler>",
        escaped(loop_id)
    )
}

/// The record the Session part asks the process owner to store.
pub struct StartRequest {
    pub session_id: String,
    pub branch_id: String,
    pub prompt: String,
    pub schedule: Schedule,
    /// Client recurrence delivers round one immediately.
    pub immediate: bool,
}

/// `loop_not_found` names no loop of the calling Session.
const LOOP_NOT_FOUND: &str = "loop_not_found";
/// `loop_limit` is the per-Session bound (§12.5).
const LOOP_LIMIT: &str = "loop_limit";

/// Process owner of the loop records used by the Session tool and methods.
pub struct Loops {
    pub(crate) shared: Arc<Shared>,
}

impl Loops {
    /// Announces one committed record change on the target Session's channel
    /// (design §11). The notice reports that the record changed; `list` is its
    /// truth, and a Session that is not loaded or not observed drops it.
    fn notice(&self, record: &Loop) {
        notify(
            &self.shared.ctx,
            &record.session_id,
            SessionNotice {
                source: "Scheduler".into(),
                kind: "loop".into(),
                data: json!({
                    "branchId": record.branch_id,
                    "loopId": record.loop_id,
                    "state": record.state.name(),
                    "round": record.round,
                    "nextAt": record.next_at,
                }),
            },
        );
    }

    /// Records a bounded schedule for delivery on the creating branch (§12.2).
    pub async fn start(&self, request: StartRequest) -> Result<Loop, SchedulerError> {
        let _activity = self.shared.activity.take_hold().ok_or_else(|| {
            SchedulerError::new("service_reloading", "Process admission is paused")
        })?;
        #[cfg(feature = "testing")]
        if let Some(holds) = &self.shared.holds {
            holds.loop_start.notify_one();
        }
        let _hold = self.shared.loops.lock().await;
        let clock = self.shared.clock.clone();
        let stored = update(
            &self.shared.files,
            move || clock.now(),
            move |loops, now| {
                let (cadence, first_at) =
                    bounded_schedule(request.schedule, now, now + LIFETIME, request.immediate)?;
                let record = Loop {
                    loop_id: uuid::Uuid::new_v4().to_string(),
                    session_id: request.session_id,
                    branch_id: request.branch_id,
                    prompt: request.prompt,
                    cadence,
                    state: LoopState::Running,
                    next_at: Some(stamp(first_at)),
                    round: 1,
                    delivering_round: None,
                    expires_at: stamp(now + LIFETIME),
                    created_at: stamp(now),
                    last_round_at: None,
                    last_input_id: None,
                    stopped_reason: None,
                    settled_at: None,
                };
                record
                    .validate()
                    .map_err(|error| SchedulerError::new("loop_invalid", error))?;
                let live = loops
                    .iter()
                    .filter(|item| item.session_id == record.session_id && item.state.is_live())
                    .count();
                if live >= MAX_LOOPS_PER_SESSION {
                    return Err(SchedulerError::new(
                        LOOP_LIMIT,
                        format!("a Session holds at most {MAX_LOOPS_PER_SESSION} loops"),
                    ));
                }
                loops.push(record.clone());
                Ok((true, record))
            },
        )
        .await?;
        self.shared
            .loop_pass_after
            .store(i64::MIN, Ordering::Release);
        self.notice(&stored);
        Ok(stored)
    }

    /// Changes future handovers on the record's creating branch.
    pub async fn update(
        &self,
        session_id: &str,
        branch_id: &str,
        loop_id: &str,
        schedule: Option<Schedule>,
        prompt: Option<String>,
    ) -> Result<Loop, SchedulerError> {
        let branch_id = branch_id.to_owned();
        let (record, _) = self
            .change(session_id, loop_id, move |record, now| {
                if record.branch_id != branch_id {
                    return Err(SchedulerError::new(
                        LOOP_NOT_FOUND,
                        "no loop in this branch",
                    ));
                }
                let expiry = canonical_instant(&record.expires_at).expect("validated loop expiry");
                if record.state.is_terminal() || now >= expiry {
                    return Err(SchedulerError::new(
                        "loop_invalid",
                        "the loop has stopped or expired",
                    ));
                }
                if schedule.is_none() && prompt.is_none() {
                    return Err(SchedulerError::new(
                        "loop_invalid",
                        "update requires schedule or prompt",
                    ));
                }
                if let Some(schedule) = schedule {
                    if record.delivering_round.is_some() {
                        return Err(SchedulerError::new(
                            "service_reloading",
                            "the previous handover is being recovered",
                        ));
                    }
                    let (cadence, at) = bounded_schedule(schedule, now, expiry, false)?;
                    record.cadence = cadence;
                    record.next_at = Some(stamp(at));
                }
                if let Some(prompt) = prompt {
                    if prompt.is_empty() || prompt.len() > MAX_PROMPT_BYTES {
                        return Err(SchedulerError::new(
                            "loop_invalid",
                            "prompt must be non-empty and at most 32 KiB",
                        ));
                    }
                    record.prompt = prompt;
                }
                Ok(true)
            })
            .await?;
        Ok(record)
    }

    pub(crate) async fn lookup(
        &self,
        session_id: &str,
        loop_id: &str,
    ) -> Result<Option<Loop>, SchedulerError> {
        Ok(read(&self.shared.files, self.shared.now())
            .await?
            .into_iter()
            .find(|record| record.session_id == session_id && record.loop_id == loop_id))
    }

    /// Stops a loop. A record already terminal is returned unchanged, so a
    /// second stop is not an error (§12.5).
    pub async fn stop(
        &self,
        session_id: &str,
        loop_id: &str,
    ) -> Result<(Loop, bool), SchedulerError> {
        self.stop_on_branch(session_id, loop_id, None).await
    }

    /// An approved model stop must still name its authorized target at commit.
    pub(crate) async fn stop_on_branch(
        &self,
        session_id: &str,
        loop_id: &str,
        approved_branch: Option<&str>,
    ) -> Result<(Loop, bool), SchedulerError> {
        let branch = approved_branch.map(str::to_owned);
        self.change(session_id, loop_id, move |record, now| {
            if branch.is_some_and(|target| target != record.branch_id) {
                return Err(SchedulerError::new(
                    LOOP_NOT_FOUND,
                    "no loop in the approved branch",
                ));
            }
            if record.state.is_terminal() {
                return Ok(false);
            }
            record.state = LoopState::Stopped;
            record.next_at = None;
            record.settled_at = Some(stamp(now));
            Ok(true)
        })
        .await
    }

    /// The loops of one Session branch, newest first.
    pub async fn list(
        &self,
        session_id: &str,
        branch_id: &str,
    ) -> Result<Vec<Loop>, SchedulerError> {
        let mut own: Vec<Loop> = read(&self.shared.files, self.shared.now())
            .await?
            .into_iter()
            .filter(|record| record.session_id == session_id && record.branch_id == branch_id)
            .collect();
        own.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then(b.loop_id.cmp(&a.loop_id))
        });
        Ok(own)
    }

    /// Applies `change` to one record of the calling Session under the file
    /// lock and announces the result. A record that is absent, or belongs to
    /// another Session, is `loop_not_found`.
    ///
    /// Takes `shared.loops` for the whole read-modify-write, so a change and
    /// the delivery pass are one serial order at the record level: an update
    /// accepted while a pass holds the lock keeps its deadline, because the
    /// pass settles before this change runs. `sessions.input` in queue mode
    /// does not wait for the target's turn, so taking it here cannot deadlock.
    async fn change<F>(
        &self,
        session_id: &str,
        loop_id: &str,
        change: F,
    ) -> Result<(Loop, bool), SchedulerError>
    where
        F: FnOnce(&mut Loop, Timestamp) -> Result<bool, SchedulerError> + Send + 'static,
    {
        let _activity = self.shared.activity.take_hold().ok_or_else(|| {
            SchedulerError::new("service_reloading", "Process admission is paused")
        })?;
        let _hold = self.shared.loops.lock().await;
        let session_id = session_id.to_owned();
        let loop_id = loop_id.to_owned();
        let clock = self.shared.clock.clone();
        let (record, changed, next_pass) = update(
            &self.shared.files,
            move || clock.now(),
            move |loops, now| {
                let Some(record) = loops
                    .iter_mut()
                    .find(|record| record.loop_id == loop_id && record.session_id == session_id)
                else {
                    return Err(SchedulerError::new(
                        LOOP_NOT_FOUND,
                        format!("no loop {loop_id}"),
                    ));
                };
                let changed = change(record, now)?;
                Ok((changed, (record.clone(), changed, next_pass(loops))))
            },
        )
        .await?;
        if changed {
            self.shared
                .loop_pass_after
                .store(next_pass, Ordering::Release);
            self.notice(&record);
        }
        Ok((record, changed))
    }

    /// Arms the first delivery or retention pass after loading the file.
    pub(crate) fn note_live(&self, records: &[Loop]) {
        self.shared
            .loop_pass_after
            .store(next_pass(records), Ordering::Release);
    }
}

fn next_pass(records: &[Loop]) -> i64 {
    records
        .iter()
        .map(|record| {
            if record.state.is_live() || record.delivering_round.is_some() {
                i64::MIN
            } else {
                canonical_instant(
                    record
                        .settled_at
                        .as_deref()
                        .expect("terminal loop has settled_at"),
                )
                .expect("validated settlement")
                .as_millisecond()
                .saturating_add(RETENTION_AFTER_TERMINAL.as_millis() as i64)
            }
        })
        .min()
        .unwrap_or(i64::MAX)
}

impl Loop {
    fn terminal(mut self, state: LoopState, reason: Option<String>, now: Timestamp) -> Self {
        if self.state.is_live() {
            self.state = state;
            self.stopped_reason = reason;
            self.settled_at = Some(stamp(now));
        }
        self.delivering_round = None;
        self.next_at = None;
        self
    }

    fn delivered(mut self, round: u64, input_id: String, now: Timestamp) -> Self {
        self.delivering_round = None;
        self.round = round.saturating_add(1);
        self.last_round_at = Some(stamp(now));
        self.last_input_id = Some(input_id);
        if self.state.is_terminal() {
            return self;
        }
        if let Some(next) = self.cadence.next_window_at(now) {
            if self.expired(now) {
                return self.terminal(LoopState::Expired, None, now);
            }
            self.next_at = Some(stamp(next));
            self
        } else {
            self.terminal(LoopState::Done, None, now)
        }
    }

    fn expired(&self, now: Timestamp) -> bool {
        canonical_instant(&self.expires_at).expect("validated expiry") <= now
    }
}

/// What the target branch answered about a delivered round's input.
enum Pending {
    /// The branch still holds it: neither consumed nor deleted.
    Held,
    /// The branch no longer holds it, so the window may deliver.
    Consumed,
    /// The answer did not settle the question; the window is skipped.
    Unknown,
    /// The Session or branch is gone.
    Gone(String),
}

/// Asks the owner whether a round's input is still pending, through the
/// branch's own `inputQueue.pending` operation. Scheduler reads no Timeline
/// (design §5), so the branch's InputQueue answers (design 12.2).
async fn pending(service: &dyn HostDispatch, record: &Loop, input_id: &str) -> Pending {
    let request = json!({
        "sessionId": record.session_id,
        "lineId": record.branch_id,
        "service": "inputQueue",
        "method": "pending",
        "args": [{"inputId": input_id}],
    });
    match sessions(service, "call", request).await {
        Ok(Ok(Some(reply))) => match reply["pending"].as_bool() {
            Some(true) => Pending::Held,
            Some(false) => Pending::Consumed,
            None => Pending::Unknown,
        },
        Ok(Ok(None)) => Pending::Unknown,
        Ok(Err(refusal)) if crate::engine::target_gone(&refusal) => {
            Pending::Gone(refusal.recorded().to_owned())
        }
        Ok(Err(_)) | Err(_) => Pending::Unknown,
    }
}

/// A round's submission identity: the branch accepts each once (A.2).
fn submission(loop_id: &str, round: u64) -> String {
    format!("loop:{loop_id}:{round}")
}

/// What a lookup pass asks of the timer: the round waits for the next pass, and
/// how soon that pass is worth running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lookup {
    /// Every `delivering` round got a definite answer; nothing is pending.
    Settled,
    /// A round's answer says the service is not ready yet, so the timer runs the
    /// pass again on its next tick. A reloading index right after a start is the
    /// expected case.
    NextTick,
    /// A round whose answer does not clear by itself, so the timer waits for its
    /// minute pass instead of asking every tick.
    NextMinute,
}

/// How one lookup answer affects the timer's cadence. A lost reply is the case a
/// restart meets first, so it is worth the next tick; a code that
/// [`crate::engine::uncertain`] accepts says the service is not ready yet, so it
/// is too. A target that is gone is a definite answer, because the pass settles
/// the record `Stopped`. Any other code does not clear by itself and must not be
/// retried at the tick rate.
pub(crate) fn retry_for(
    answer: &Result<Result<Option<serde_json::Value>, crate::engine::Refusal>, String>,
) -> Lookup {
    match answer {
        Ok(Err(refusal)) if crate::engine::uncertain(refusal) => Lookup::NextTick,
        Ok(Err(refusal)) if crate::engine::target_gone(refusal) => Lookup::Settled,
        Ok(Err(_)) => Lookup::NextMinute,
        // A reply that never arrived says nothing about the service, so it
        // cannot be a lasting refusal; the pass asks again at the next tick.
        Err(_) | Ok(Ok(None)) => Lookup::NextTick,
        Ok(Ok(Some(_))) => Lookup::Settled,
    }
}

/// The cadence a pass settles on, once every round it looked up has answered: a
/// round that needs the next tick wins over one that can wait for the minute.
fn merge(left: Lookup, right: Lookup) -> Lookup {
    match (left, right) {
        (Lookup::NextTick, _) | (_, Lookup::NextTick) => Lookup::NextTick,
        (Lookup::NextMinute, _) | (_, Lookup::NextMinute) => Lookup::NextMinute,
        _ => Lookup::Settled,
    }
}

impl Loops {
    /// Evaluates loops on the same one-second timer as scheduled jobs (§12.3).
    /// A running loop whose `next_at` is due delivers its round, a loop past
    /// `expires_at` settles `expired`, and a settled record past the retention
    /// window is removed.
    ///
    /// Mark every dispatch before its external effect and settle the changed
    /// records in one batch. The owner lock serializes this pass with mutations.
    pub async fn evaluate(&self) -> Result<(), SchedulerError> {
        let after = self.shared.loop_pass_after.load(Ordering::Acquire);
        if after == i64::MAX || (after != i64::MIN && self.shared.now().as_millisecond() < after) {
            return Ok(());
        }
        let Some(_activity) = self.shared.activity.take_hold() else {
            return Ok(());
        };
        let _hold = self.shared.loops.lock().await;
        let now = self.shared.now();
        let snapshot = read(&self.shared.files, now).await?;
        let retention_cut = now - RETENTION_AFTER_TERMINAL;

        let mut changes = Vec::new();
        let mut due: Vec<Loop> = Vec::new();
        for record in &snapshot {
            if record.state.is_terminal() || record.delivering_round.is_some() {
                continue;
            }
            if record.expired(now) {
                changes.push(record.clone().terminal(LoopState::Expired, None, now));
                continue;
            }
            let Some(next_at) = record.next_at.as_deref().and_then(canonical_instant) else {
                continue;
            };
            if next_at <= now {
                due.push(record.clone());
            }
        }
        due.sort_by(|a, b| a.next_at.cmp(&b.next_at).then(a.loop_id.cmp(&b.loop_id)));

        let mut ready = Vec::new();
        for mut record in due {
            // A fixed cadence skips this window while the previous round is
            // still pending in the target branch: it writes nothing and the
            // next window is computed again (design 12.2). A loop with no
            // outstanding id never asks, so a quiet loop restores its Session
            // only for its own write.
            if record.cadence.every_seconds().is_some()
                && let Some(input_id) = record.last_input_id.clone()
            {
                match pending(self.shared.sessions.as_ref(), &record, &input_id).await {
                    Pending::Held | Pending::Unknown => {
                        record.next_at = record.cadence.next_window_at(now).map(stamp);
                        changes.push(record);
                        continue;
                    }
                    Pending::Gone(code) => {
                        changes.push(record.terminal(LoopState::Stopped, Some(code), now));
                        continue;
                    }
                    Pending::Consumed => {}
                }
            }
            ready.push(record);
        }
        if !ready.is_empty() {
            let marks: HashSet<_> = ready.iter().map(|record| record.loop_id.clone()).collect();
            update(
                &self.shared.files,
                move || now,
                move |records, _| {
                    for record in records
                        .iter_mut()
                        .filter(|record| marks.contains(&record.loop_id))
                    {
                        record.delivering_round = Some(record.round);
                    }
                    Ok((true, ()))
                },
            )
            .await?;
        }
        let dispatched = !ready.is_empty();
        for record in ready {
            let round = record.round;
            let input = json!({
                "submission_id": submission(&record.loop_id, round),
                "mode": "queue",
                "blocks": [{"type": "raw", "text": marker(&record.loop_id, round)}],
                "user": {"content": [{"type": "text", "text": record.prompt}]},
            });
            match crate::engine::write_published(
                self.shared.sessions.as_ref(),
                &record.session_id,
                &record.branch_id,
                input,
            )
            .await
            {
                Ok(Ok((input_id, _sequence))) => {
                    changes.push(record.delivered(round, input_id, now));
                }
                Ok(Err(refusal)) if crate::engine::target_gone(&refusal) => changes.push(
                    record.terminal(LoopState::Stopped, Some(refusal.recorded().to_owned()), now),
                ),
                // `reloading`, an uncertain reply and any other code leave the
                // round `delivering`; a later pass settles it by lookup with
                // the same submission id, which a branch accepts once.
                _ => {
                    self.shared.loop_lookup.store(true, Ordering::Release);
                }
            }
        }

        let prune: Vec<String> = snapshot
            .iter()
            .filter(|record| record.state.is_terminal() && record.delivering_round.is_none())
            .filter(|record| {
                record
                    .settled_at
                    .as_deref()
                    .and_then(canonical_instant)
                    .is_some_and(|at| at <= retention_cut)
            })
            .map(|record| record.loop_id.clone())
            .collect();
        let result = self.settle(changes, prune, now).await;
        if dispatched && result.is_err() {
            self.shared.loop_lookup.store(true, Ordering::Release);
        }
        result
    }

    /// Settles every round a previous process left `delivering`, by lookup with
    /// that round's submission id (A.5). A definite answer settles it and
    /// nothing is ever written a second time; an unresolved answer leaves the
    /// record for the next pass.
    ///
    /// The answer says how soon the timer asks again (§12.1): a reply that never
    /// arrived, or one that says the service is not ready yet, is worth the next
    /// tick; one that does not clear by itself waits for the minute pass. While a
    /// round stays `delivering` the loop writes no round, so the cadence decides
    /// how long that window stays shut. A daemon with no live loop answers
    /// `Settled`.
    pub(crate) async fn settle_delivering(&self) -> Result<Lookup, SchedulerError> {
        if self.shared.loop_pass_after.load(Ordering::Acquire) != i64::MIN {
            return Ok(Lookup::Settled);
        }
        let Some(_activity) = self.shared.activity.take_hold() else {
            // Paused admission is transient: the pass never ran, so this is not
            // an answer about any round.
            return Ok(Lookup::NextTick);
        };
        let _hold = self.shared.loops.lock().await;
        let now = self.shared.now();
        let snapshot = read(&self.shared.files, now).await?;
        let mut changes = Vec::new();
        let mut cadence = Lookup::Settled;
        for mut record in snapshot {
            let Some(round) = record.delivering_round else {
                continue;
            };
            let submission_id = submission(&record.loop_id, round);
            // The flow tests' seam: an armed failure makes this lookup the one
            // that answers nothing.
            #[cfg(feature = "testing")]
            let answer = if self
                .shared
                .holds
                .as_ref()
                .is_some_and(|holds| holds.take_lookup_failure())
            {
                Err("lookup reply lost".to_owned())
            } else {
                crate::engine::line(
                    self.shared.sessions.as_ref(),
                    &record.session_id,
                    &record.branch_id,
                    "lookup",
                    vec![json!(submission_id)],
                )
                .await
            };
            #[cfg(not(feature = "testing"))]
            let answer = crate::engine::line(
                self.shared.sessions.as_ref(),
                &record.session_id,
                &record.branch_id,
                "lookup",
                vec![json!(submission_id)],
            )
            .await;
            let retry = retry_for(&answer);
            if retry != Lookup::Settled {
                cadence = merge(cadence, retry);
            }
            match answer {
                Ok(Ok(Some(value))) if value.is_null() => {
                    record.delivering_round = None;
                    if record.state.is_live() {
                        if record.expired(now) {
                            record = record.terminal(LoopState::Expired, None, now);
                        } else if record.next_at.is_none() {
                            record.next_at = Some(stamp(now));
                        }
                    }
                    changes.push(record);
                }
                Ok(Ok(Some(event))) => {
                    let input_id = event["id"].as_str().ok_or_else(|| {
                        SchedulerError::invalid_data("lookup reply has no input id")
                    })?;
                    changes.push(record.delivered(round, input_id.to_owned(), now));
                }
                Ok(Err(refusal)) if crate::engine::target_gone(&refusal) => changes.push(
                    record.terminal(LoopState::Stopped, Some(refusal.recorded().to_owned()), now),
                ),
                Ok(Err(refusal)) => {
                    let code = refusal.recorded();
                    // The record stays `delivering` and a later pass asks again
                    // with the same submission id. A service that is not ready
                    // yet is worth the next tick and is only a debug line; any
                    // other code waits for the minute pass and is a warning, so
                    // a lasting failure does not log once a second.
                    if retry == Lookup::NextTick {
                        tracing::debug!(
                            loop_id = %record.loop_id,
                            round,
                            %code,
                            "scheduler loop lookup left the round unsettled"
                        );
                    } else {
                        tracing::warn!(
                            loop_id = %record.loop_id,
                            round,
                            %code,
                            "scheduler loop lookup left the round unsettled"
                        );
                    }
                }
                Ok(Ok(None)) => {
                    // A lookup that answered nothing leaves the record
                    // `delivering`: a later pass asks again.
                }
                Err(error) => {
                    // A reply that never arrived is what a restart meets first,
                    // so it is retried at the next tick like a not-ready code.
                    if retry == Lookup::NextTick {
                        tracing::debug!(
                            loop_id = %record.loop_id,
                            round,
                            %error,
                            "scheduler loop lookup left the round unsettled"
                        );
                    } else {
                        tracing::warn!(
                            loop_id = %record.loop_id,
                            round,
                            %error,
                            "scheduler loop lookup left the round unsettled"
                        );
                    }
                }
            }
        }
        self.settle(changes, Vec::new(), now).await?;
        Ok(cadence)
    }

    /// Applies the pass's changes in one write and announces each record.
    async fn settle(
        &self,
        changes: Vec<Loop>,
        prune: Vec<String>,
        now: Timestamp,
    ) -> Result<(), SchedulerError> {
        if changes.is_empty() && prune.is_empty() {
            return Ok(());
        }
        let (announced, next_pass) = update(
            &self.shared.files,
            move || now,
            move |loops, _| {
                for change in &changes {
                    let record = loops
                        .iter_mut()
                        .find(|record| record.loop_id == change.loop_id)
                        .ok_or_else(|| {
                            SchedulerError::invalid_data("loop disappeared during settlement")
                        })?;
                    *record = change.clone();
                }
                loops.retain(|record| !prune.contains(&record.loop_id));
                Ok((true, (changes, next_pass(loops))))
            },
        )
        .await?;
        self.shared
            .loop_pass_after
            .store(next_pass, Ordering::Release);
        for record in announced {
            self.notice(&record);
        }
        Ok(())
    }
}

/// The created record as the wire spells it (design §12.6), for the
/// `session.loop.*` methods and the `loops` data face alike.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireLoopReceipt<'a> {
    loop_id: &'a str,
    branch_id: &'a str,
    state: LoopState,
    round: u64,
    next_at: Option<&'a str>,
    last_round_at: Option<&'a str>,
    expires_at: &'a str,
    settled_at: Option<&'a str>,
}

pub(crate) fn wire_loop_receipt(record: &Loop) -> WireLoopReceipt<'_> {
    WireLoopReceipt {
        loop_id: &record.loop_id,
        branch_id: &record.branch_id,
        state: record.state,
        round: record.round,
        next_at: record.next_at.as_deref(),
        last_round_at: record.last_round_at.as_deref(),
        expires_at: &record.expires_at,
        settled_at: record.settled_at.as_deref(),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireLoop<'a> {
    #[serde(flatten)]
    receipt: WireLoopReceipt<'a>,
    prompt: &'a str,
    #[serde(rename = "prompt_truncated")]
    prompt_truncated: bool,
    cadence: &'a Cadence,
    stopped_reason: Option<&'a str>,
}

pub(crate) fn wire_loop(record: &Loop) -> WireLoop<'_> {
    let prompt = truncate(&record.prompt, PROMPT_PREVIEW_BYTES);
    WireLoop {
        receipt: wire_loop_receipt(record),
        prompt,
        prompt_truncated: prompt.len() < record.prompt.len(),
        cadence: &record.cadence,
        stopped_reason: record.stopped_reason.as_deref(),
    }
}

#[derive(Serialize)]
struct FaceLoopStop<'a> {
    #[serde(flatten)]
    receipt: WireLoopReceipt<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    settled: Option<bool>,
}

/// The `loops` data face: `start`, `update`, `list` and `stop`, the owner
/// operations the Session part calls on the native binding. The pass, recovery
/// and `settle_delivering` stay internal (design §12.6).
pub(crate) struct LoopsFace(pub(crate) Arc<Loops>);

impl HostDispatch for LoopsFace {
    fn methods(&self) -> Option<serde_json::Value> {
        Some(json!({ "start": "async", "update": "async", "list": "async", "stop": "async" }))
    }

    fn invoke(&self, method: &str, args: BridgeValue) -> Reply {
        let loops = self.0.clone();
        let shared = loops.shared.clone();
        let operation = match method {
            "start" => {
                let (request, cancelled) =
                    match face_arguments::<LoopStartParams>(args, "invalid_params") {
                        Ok(args) => args,
                        Err(error) => return face_failure(error),
                    };
                let resolving = shared.clone();
                face_call(&shared, cancelled, false, async move {
                    let request = loop_start_request(&resolving, request).await?;
                    let record = loops.start(request).await?;
                    Ok(serde_json::to_value(wire_loop(&record))
                        .expect("loop wire fields are serializable"))
                })
            }
            "update" => {
                let (request, cancelled) =
                    match face_arguments::<LoopUpdateParams>(args, "invalid_params") {
                        Ok(args) => args,
                        Err(error) => return face_failure(error),
                    };
                let resolving = shared.clone();
                face_call(&shared, cancelled, false, async move {
                    let (session, branch, id, schedule, prompt) =
                        loop_update_request(&resolving, request).await?;
                    let record = loops
                        .update(&session, &branch, &id, schedule, prompt)
                        .await?;
                    Ok(serde_json::to_value(wire_loop(&record))
                        .expect("loop wire fields are serializable"))
                })
            }
            "list" => {
                let (request, cancelled) =
                    match face_arguments::<LoopListParams>(args, "invalid_params") {
                        Ok(args) => args,
                        Err(error) => return face_failure(error),
                    };
                let resolving = shared.clone();
                face_call(&shared, cancelled, true, async move {
                    let (session_id, branch) = loop_list_scope(&resolving, request).await?;
                    let records = loops.list(&session_id, &branch).await?;
                    Ok(serde_json::to_value(LoopList {
                        loops: records.iter().map(wire_loop).collect(),
                    })
                    .expect("loop wire fields are serializable"))
                })
            }
            "stop" => {
                let (request, cancelled) =
                    match face_arguments::<LoopStopParams>(args, "invalid_params") {
                        Ok(args) => args,
                        Err(error) => return face_failure(error),
                    };
                let (session_id, loop_id) = match loop_stop_target(request) {
                    Ok(target) => target,
                    Err(error) => {
                        return face_failure(SchedulerError::new("invalid_params", error.message));
                    }
                };
                face_call(&shared, cancelled, false, async move {
                    let (record, settled) = loops.stop(&session_id, &loop_id).await?;
                    Ok(serde_json::to_value(FaceLoopStop {
                        receipt: wire_loop_receipt(&record),
                        settled: (!settled).then_some(false),
                    })
                    .expect("loop wire fields are serializable"))
                })
            }
            _ => {
                return Err(BridgeError::value(format!("unknown loops method {method}")));
            }
        };
        Ok(operation)
    }
}
