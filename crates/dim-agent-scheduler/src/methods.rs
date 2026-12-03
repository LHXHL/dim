//! The process owner: the `schedule` management namespace over the `schedule`
//! settings document and the delivery history file ([design §1.3, A.3](../../../docs/design/plugins/Scheduler.md)).
use crate::{
    clock::Clock,
    document::{Job, MAX_TOOL_JOBS_PER_SESSION, Mode, Origin, Schedule, Target, canonical_instant},
    loops::Lookup,
    runs::{self, Delivery, DeliveryState, SchedulerError, SessionOrigin, stamp},
};
use dim_agent_capabilities::{
    methods::{
        Caller as MethodCaller, Handler, Interruption, MethodCall, MethodDecl, Progress, RpcError,
        params,
    },
    settings::SettingsScope,
};
use dim_agent_runtime::{Names, PartRegistry, PartScope};
use dim_agent_types::{InputMode, PermissionPreset};
use dim_app_server::{
    ProcessActivity,
    methods::ManagementMethods,
    plugin_files::PluginFiles,
    settings::{BusinessDocument, Settings, SettingsError},
};
use jiff::{SignedDuration, Timestamp};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis_bridge::session::HostDispatch;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashSet, sync::Arc};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

const NAMESPACE: &str = "schedule";
const DEFAULT_HISTORY_LIMIT: u32 = 20;
const MAX_HISTORY_LIMIT: u32 = 50;

/// The admission ids of the deliveries that are not settled yet, by run: the
/// install keeps them across generations, and the generation that settles a
/// record releases its id (design §3.1, A.5).
pub(crate) type DeliveryHolds = Arc<std::sync::Mutex<std::collections::HashMap<String, u64>>>;

/// Process owner of the `schedule` namespace.
pub struct SchedulerPlugin {
    activity: Key<ProcessActivity>,
    pub(crate) deliveries: DeliveryHolds,
    settings: Key<Settings>,
    files: Key<dim_app_server::plugin_files::PluginFiles>,
    methods: Key<ManagementMethods>,
    sessions: Key<dyn HostDispatch>,
    parts: Key<PartRegistry>,
    texts: Arc<crate::SchedulerTexts>,
    clock: Arc<dyn Clock>,
    #[cfg(feature = "testing")]
    testing: Option<crate::testing::TestingOptions>,
}

impl SchedulerPlugin {
    pub fn new(names: &Names<'_>, texts: Arc<crate::SchedulerTexts>) -> rutis::Result<Self> {
        Ok(Self {
            activity: names.key()?,
            deliveries: Default::default(),
            settings: names.key()?,
            files: names.key()?,
            methods: names.key()?,
            sessions: host_key("sessions"),
            parts: names.key()?,
            texts,
            clock: Arc::new(crate::clock::SystemClock),
            #[cfg(feature = "testing")]
            testing: None,
        })
    }

    /// [`SchedulerPlugin::new`] with the flow tests' seams and clock (feature
    /// `testing`).
    #[cfg(feature = "testing")]
    pub fn new_with_testing(
        names: &Names<'_>,
        texts: Arc<crate::SchedulerTexts>,
        testing: crate::testing::TestingOptions,
    ) -> rutis::Result<Self> {
        Ok(Self {
            clock: testing.clock.clone(),
            testing: Some(testing),
            ..Self::new(names, texts)?
        })
    }
}

impl DynPlugin for SchedulerPlugin {
    fn name(&self) -> &str {
        "Scheduler"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.activity.erase(),
            self.settings.erase(),
            self.files.erase(),
            self.methods.erase(),
            self.sessions.erase(),
            self.parts.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let activity = ctx.require_at(&self.activity)?;
            let settings = ctx.require_at(&self.settings)?;
            let files = ctx.require_at(&self.files)?;
            let methods = ctx.require_at(&self.methods)?;
            let sessions = ctx.require_at(&self.sessions)?;
            dim_app_server::settings::register_typed::<crate::document::ScheduleDocument>(
                &settings, ctx,
            )?;
            let shared = Arc::new(Shared {
                ctx: ctx.clone(),
                activity,
                clock: self.clock.clone(),
                deliveries: self.deliveries.clone(),
                sessions,
                settings,
                files,
                pruning: tokio::sync::Mutex::new(()),
                settling: tokio::sync::Mutex::new(()),
                loops: tokio::sync::Mutex::new(()),
                live_loops: std::sync::atomic::AtomicBool::new(false),
                loop_lookup: std::sync::atomic::AtomicBool::new(false),
                stop: ctx.cancellation_token(),
                tasks: TaskTracker::new(),
                retention: Default::default(),
                #[cfg(feature = "testing")]
                holds: self.testing.as_ref().map(|testing| testing.holds.clone()),
                #[cfg(feature = "testing")]
                signals: self.testing.as_ref().map(|testing| testing.signals.clone()),
            });
            let cleanup = shared.clone();
            ctx.effect(move || async move {
                cleanup.stop.cancel();
                cleanup.tasks.close();
                cleanup.tasks.wait().await;
                Ok(())
            })?;
            let jobs = Arc::new(ScheduleJobs {
                shared: shared.clone(),
            });
            ctx.provide_as::<ScheduleJobs>(jobs.clone())?;
            // The loop records are this process owner's; the Session part is
            // handed the owner itself, so loops have no catalog name (§12.6).
            let loops = Arc::new(crate::loops::Loops {
                shared: shared.clone(),
            });
            // Rust readers get the owner by type; no catalog name, so no
            // other language reaches it (§12.6).
            ctx.provide_as::<crate::loops::Loops>(loops.clone())?;
            methods.register(
                ctx,
                NAMESPACE,
                vec![
                    MethodDecl::new("schedule.list", false, Interruption::Report),
                    MethodDecl::new("schedule.save", true, Interruption::Drain),
                    MethodDecl::new("schedule.delete", true, Interruption::Drain),
                    MethodDecl::new("schedule.set_enabled", true, Interruption::Drain),
                    MethodDecl::new("schedule.history", false, Interruption::Report),
                    MethodDecl::new("schedule.run_now", true, Interruption::Drain),
                ],
                handler(shared.clone()),
            )?;
            let active = runs::read(&shared.files).await.map_err(|error| {
                rutis::Error::from(rutis::host::ErrorKind::PluginFailed(
                    format!("scheduler delivery history: {error}").into(),
                ))
            })?;
            {
                let mut holds = shared.deliveries.lock().expect("delivery admission");
                holds.retain(|id, hold| {
                    let live = active
                        .iter()
                        .any(|run| run.run_id == *id && run.state == DeliveryState::Delivering);
                    if !live {
                        activity.release(*hold);
                    }
                    live
                });
                for run in active
                    .iter()
                    .filter(|run| run.state == DeliveryState::Delivering)
                {
                    if !holds.contains_key(&run.run_id) {
                        let Some(hold) = activity.hold() else {
                            break;
                        };
                        holds.insert(run.run_id.clone(), hold);
                    }
                }
            }
            // An invalid loop file fails the row and leaves its bytes unchanged.
            // A daemon whose file holds no live loop takes no loop work.
            let looped = crate::loops::read(&shared.files).await.map_err(|error| {
                rutis::Error::from(rutis::host::ErrorKind::PluginFailed(
                    format!("scheduler loops: {error}").into(),
                ))
            })?;
            loops.note_live(&looped);
            // A delivery still in flight when the previous process stopped
            // keeps its record; only a launch record this design wrote has a
            // stop timer to resume (§3.2). A record written by an earlier
            // build in `launching`, `submitted` or `running` is left as
            // written (A.7).
            crate::engine::recover(
                &shared,
                active
                    .iter()
                    .filter(|run| run.has_stop_timer())
                    .cloned()
                    .collect(),
            );
            // Every `delivering` record is settled by lookup at the next
            // start, before any window writes again (A.6). A lookup that
            // answers nothing leaves the round unsettled for as long as the
            // answer is missing, so the timer repeats the pass on its next
            // tick rather than waiting for the minute-long one (§12.1).
            {
                let startup = shared.clone();
                let loops_startup = loops.clone();
                shared.spawn(async move {
                    #[cfg(feature = "testing")]
                    if let Some(signals) = &startup.signals {
                        signals.startup_waiting();
                    }
                    if !startup.activated().await {
                        return;
                    }
                    crate::engine::settle_delivering(&startup).await;
                    note_loop_lookup(&startup, loops_startup.settle_delivering().await);
                });
            }
            {
                let owner = shared.clone();
                shared.spawn(async move {
                    if !owner.activated().await {
                        return;
                    }
                    crate::engine::prune(owner).await;
                });
            }
            let texts = self.texts.clone();
            ctx.require_at(&self.parts)?.register(
                ctx,
                PartScope::Session,
                "SchedulerSession",
                move |mount| {
                    Ok(Some(Box::new(crate::SchedulerSession::new(
                        mount.names,
                        loops.clone(),
                        texts.description.clone(),
                    )?)))
                },
            )?;
            let timer = shared.clone();
            shared.spawn(async move {
                if !timer.activated().await {
                    return;
                }
                let mut ticks = 0u32;
                loop {
                    let until = timer.now() + std::time::Duration::from_secs(1);
                    // A flow test's `step` advances the clock to the instant the
                    // timer is about to wait for, so the timer publishes that
                    // instant before it waits. Feature `testing` only.
                    #[cfg(feature = "testing")]
                    if let Some(signals) = &timer.signals {
                        signals.timer_wait(u64::from(ticks), until);
                    }
                    if !timer.pause_until(until).await {
                        break;
                    }
                    if let Err(error) = crate::engine::tick(&timer).await {
                        tracing::warn!(%error, "scheduler tick failed");
                    }
                    if let Err(error) = loops.evaluate().await {
                        tracing::warn!(%error, "scheduler loop pass failed");
                    }
                    ticks += 1;
                    let minute = ticks.is_multiple_of(60);
                    if minute {
                        crate::engine::settle_delivering(&timer).await;
                    }
                    if minute || timer.loop_lookup_pending() {
                        note_loop_lookup(&timer, loops.settle_delivering().await);
                    }
                    if minute && timer.retention_pending() {
                        crate::engine::prune(timer.clone()).await;
                    }
                    // A flow test that crosses a tick waits on the whole
                    // pass, not on the tick that started it. Feature
                    // `testing` only.
                    #[cfg(feature = "testing")]
                    if let Some(signals) = &timer.signals {
                        signals.tick();
                    }
                }
            });
            Ok(Effect::Done)
        })
    }
}

pub(crate) struct Shared {
    /// This generation's context, used to announce committed changes on a
    /// Session's channel (design §11).
    pub(crate) ctx: Ctx,
    pub(crate) activity: Arc<ProcessActivity>,
    /// The instant this generation reads and the waits it crosses (#1536).
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) deliveries: DeliveryHolds,
    pub(crate) sessions: Arc<dyn HostDispatch>,
    pub(crate) settings: Arc<Settings>,
    pub(crate) files: Arc<PluginFiles>,
    /// Serializes retention passes, so a pass never deletes what another reads.
    pub(crate) pruning: tokio::sync::Mutex<()>,
    /// Serializes lookup passes over `delivering` records (A.6).
    pub(crate) settling: tokio::sync::Mutex<()>,
    /// Serializes every read-modify-write of the loop records and every
    /// refresh of `live_loops`: the timer pass, recovery, `start` and `change`
    /// for `next` and `stop` hold it for the whole operation, so they are one
    /// serial order at the record level (design §12.3), and the flag can only
    /// ever store a snapshot no later write has superseded.
    ///
    /// A holder may await only these external calls, and none of them takes
    /// this lock: `inputQueue.pending` reads the branch's InputQueue,
    /// `timelineContext.lookup` reads the Timeline by submission id, and
    /// `timelineContext.input` in queue mode returns once the input is published.
    /// Reads and writes of the loop file through `pluginFiles` never take it
    /// either. A holder must never await a round's turn, or anything else
    /// that can take this lock; a new external call under it joins this list
    /// first.
    pub(crate) loops: tokio::sync::Mutex<()>,
    /// Whether any live loop exists. A daemon with none does no loop work, so
    /// the pass takes no process hold and reads no file (design 12.2). Every
    /// write under `loops` recomputes it.
    pub(crate) live_loops: std::sync::atomic::AtomicBool,
    /// Whether the last loop lookup pass left a round whose answer says the
    /// service is not ready yet. While it holds, the timer runs the pass again
    /// on its next tick instead of a minute later (§12.1).
    pub(crate) loop_lookup: std::sync::atomic::AtomicBool,
    /// Cancelled when this generation starts to unload.
    pub(crate) stop: CancellationToken,
    /// The timer, delivery tasks and retention passes; cleanup waits for them.
    pub(crate) tasks: TaskTracker,
    /// Whether the last retention pass left expired records or could not
    /// read; the timer retries it once a minute (A.7).
    pub(crate) retention: std::sync::atomic::AtomicBool,
    /// The flow tests' holds (feature `testing`).
    #[cfg(feature = "testing")]
    pub(crate) holds: Option<Arc<crate::testing::Holds>>,
    /// The flow tests' pass signals (feature `testing`).
    #[cfg(feature = "testing")]
    pub(crate) signals: Option<Arc<crate::testing::Signals>>,
}

impl Shared {
    /// Admits one operation against the host's admission: the id it answers
    /// is released when the returned value drops.
    pub(crate) fn admit(&self) -> Option<Admission> {
        let id = self.activity.hold()?;
        Some(Admission {
            activity: self.activity.clone(),
            id,
        })
    }

    /// Releases the admission a delivery holds while it is unsettled (design
    /// §3.1, A.5). A record with no hold, or one released already, is a no-op.
    pub(crate) fn release_delivery(&self, run_id: &str) {
        let held = self
            .deliveries
            .lock()
            .expect("delivery admission")
            .remove(run_id);
        if let Some(id) = held {
            self.activity.release(id);
        }
    }

    /// Starts owned background work, unless the owner is unloading.
    pub(crate) fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
        if !self.stop.is_cancelled() {
            self.tasks.spawn(task);
        }
    }

    pub(crate) fn retention_pending(&self) -> bool {
        self.retention.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Whether the last loop lookup pass settled on [`Lookup::NextTick`], so the
    /// timer repeats it on its next tick instead of a minute later.
    pub(crate) fn loop_lookup_pending(&self) -> bool {
        self.loop_lookup.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The branch a request that names none reaches: the line the Session's
    /// conversation is on, read once through the `sessions` data face
    /// (timeline branches §20.22).
    pub(crate) async fn default_branch(&self, session_id: &str) -> Result<String, SchedulerError> {
        let answer = crate::engine::sessions(
            self.sessions.as_ref(),
            "defaultBranchId",
            json!({ "sessionId": session_id }),
        )
        .await;
        let value = match answer {
            Ok(Ok(Some(value))) => value,
            Ok(Ok(None)) => {
                return Err(SchedulerError::new(
                    "service_unavailable",
                    "the sessions service answered no default branch",
                ));
            }
            Ok(Err(refusal)) => {
                let code = refusal.recorded();
                return Err(SchedulerError::new(
                    sessions_code(code),
                    format!("the Session's default branch was not read: {code}"),
                ));
            }
            Err(message) => return Err(SchedulerError::new("service_unavailable", message)),
        };
        value["defaultBranchId"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| {
                SchedulerError::new(
                    "service_unavailable",
                    "the sessions service answered no default branch",
                )
            })
    }

    /// Waits `delay`; `false` once the owner is unloading, when the caller
    /// stops and leaves an unsettled delivery to the next generation's
    /// recovery.
    pub(crate) async fn pause(&self, delay: std::time::Duration) -> bool {
        self.pause_until(self.now() + SignedDuration::try_from(delay).unwrap())
            .await
    }

    /// Waits until `until`, so a caller that holds a deadline waits for that
    /// deadline and no other; `false` once the owner is unloading.
    pub(crate) async fn pause_until(&self, until: Timestamp) -> bool {
        self.clock.wait_until(until, &self.stop).await
    }

    pub(crate) fn now(&self) -> Timestamp {
        self.clock.now()
    }

    /// True once the host has published the process; false when this
    /// generation unloads or the host shuts down before that observation.
    pub(crate) async fn activated(&self) -> bool {
        tokio::select! {
            biased;
            _ = self.stop.cancelled() => false,
            activated = self.activity.activated() => activated,
        }
    }
}

/// A `sessions` error as the Scheduler answers it: the Session lifecycle
/// codes keep their names, and a reload reads as this owner's
/// `service_reloading`.
fn sessions_code(code: &str) -> &'static str {
    match code {
        "session_closed" | "no_session" => "session_closed",
        "reloading" | "session_reloading" | "session_closing" => "service_reloading",
        _ => "service_unavailable",
    }
}

/// Records the cadence the loop lookup pass settled on: only a round whose
/// answer says the service is not ready yet keeps the retry pending, so the
/// timer runs the pass on its next tick instead of a minute later (§12.1). Any
/// other unresolved answer waits for the minute pass, and a pass that failed as
/// a whole does the same.
fn note_loop_lookup(shared: &Shared, answer: Result<Lookup, SchedulerError>) {
    let tick = match answer {
        Ok(Lookup::NextTick) => true,
        Ok(Lookup::Settled | Lookup::NextMinute) => false,
        Err(error) => {
            tracing::warn!(%error, "scheduler loop lookup pass failed");
            false
        }
    };
    shared
        .loop_lookup
        .store(tick, std::sync::atomic::Ordering::Release);
    #[cfg(feature = "testing")]
    if let Some(signals) = &shared.signals {
        signals.loop_lookup_done();
    }
}

fn handler(shared: Arc<Shared>) -> Handler {
    Arc::new(move |call, cancel, progress| {
        let MethodCall {
            method,
            params: value,
            origin,
        } = call;
        let shared = shared.clone();
        Box::pin(async move {
            dispatch(&shared, &method, value, origin.caller, progress, &cancel).await
        })
    })
}

impl From<SchedulerError> for RpcError {
    fn from(error: SchedulerError) -> Self {
        RpcError::service(error.code, error.message)
    }
}

/// A settings read failure. A document that does not validate is stored
/// data, so it is `invalid_data`.
fn read_failure(error: SettingsError) -> SchedulerError {
    match error {
        SettingsError::Invalid(_)
        | SettingsError::Document(_)
        | SettingsError::DocumentShape { .. } => SchedulerError::invalid_data(error.to_string()),
        error => SchedulerError::new("service_unavailable", error.to_string()),
    }
}

/// A settings write failure: a stale document is `schedule_conflict`, and a
/// rejected document is the request's own error.
fn write_failure(error: SettingsError) -> SchedulerError {
    match error {
        SettingsError::Conflict => SchedulerError::new("schedule_conflict", error.to_string()),
        SettingsError::Invalid(_)
        | SettingsError::Document(_)
        | SettingsError::DocumentShape { .. } => {
            SchedulerError::new("schedule_invalid", error.to_string())
        }
        error => SchedulerError::new("service_unavailable", error.to_string()),
    }
}

pub(crate) async fn read_document(
    shared: &Shared,
    cancel: &CancellationToken,
) -> Result<
    dim_app_server::settings::SettingsSnapshot<crate::document::ScheduleDocument>,
    SchedulerError,
> {
    dim_app_server::settings::read_typed::<crate::document::ScheduleDocument>(
        &shared.settings,
        SettingsScope::User,
        cancel,
    )
    .await
    .map_err(read_failure)
}

async fn dispatch(
    shared: &Arc<Shared>,
    method: &str,
    value: Value,
    caller: Option<MethodCaller>,
    _progress: Progress,
    cancel: &CancellationToken,
) -> Result<Value, RpcError> {
    let jobs = ScheduleJobs {
        shared: shared.clone(),
    };
    match method {
        "schedule.list" => {
            let _: ListParams = params(value)?;
            Ok(jobs.list(ListRequest::default()).await?)
        }
        "schedule.save" => {
            let input: SaveParams = params(value)?;
            let request = input.write_request();
            Ok(match request.job_id.clone() {
                Some(_) => jobs.update(request).await?,
                None => jobs.create(request).await?,
            })
        }
        "schedule.delete" => {
            let input: DeleteParams = params(value)?;
            Ok(jobs
                .delete(JobRequest {
                    job_id: input.job_id,
                })
                .await?)
        }
        "schedule.set_enabled" => {
            let input: SetEnabledParams = params(value)?;
            Ok(jobs
                .set_enabled(SetEnabledRequest {
                    job_id: input.job_id,
                    enabled: input.enabled,
                })
                .await?)
        }
        "schedule.history" => {
            let input: HistoryParams = params(value)?;
            Ok(jobs
                .history(HistoryRequest {
                    job_id: input.job_id,
                    limit: input.limit,
                })
                .await?)
        }
        "schedule.run_now" => {
            let input: RunNowParams = params(value)?;
            Ok(jobs
                .run_now(JobRequest {
                    job_id: input.job_id,
                })
                .await?)
        }
        _ => {
            let _ = (caller, cancel);
            Err(RpcError::unknown_method())
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListParams {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveParams {
    job: ManagementPatch,
    #[serde(default)]
    revision: Option<u64>,
}

impl SaveParams {
    /// The management call as the owner's write: no caller, the target the
    /// request names, and the revision it replaces.
    fn write_request(self) -> JobWriteRequest {
        let ManagementPatch {
            id,
            enabled,
            name,
            schedule,
            prompt,
            target,
        } = self.job;
        JobWriteRequest {
            caller: None,
            job_id: id,
            revision: self.revision,
            name,
            schedule,
            prompt,
            input_mode: None,
            target,
            enabled,
        }
    }
}

/// A management save: a partial job, with the `id` of the job it updates.
/// An omitted field keeps the stored value; a new job needs a name, schedule,
/// prompt and target (A.3). `target` replaces the stored target whole when
/// present.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagementPatch {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    schedule: Option<Schedule>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    target: Option<TargetInput>,
}

/// A management save's target (design §2.1): the stored shape, except that an
/// omitted session `branch_id` is resolved when the save commits.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum TargetInput {
    Session {
        session_id: String,
        #[serde(default)]
        branch_id: Option<String>,
        #[serde(default)]
        input_mode: InputMode,
    },
    Launch {
        cwd: String,
        #[serde(default)]
        agent_id: Option<String>,
        #[serde(default)]
        policy: Option<PermissionPreset>,
        #[serde(default = "crate::document::default_max_run_minutes")]
        max_run_minutes: u32,
    },
}

impl TargetInput {
    /// The stored target. A session target that omits `branch_id` records the
    /// Session's current default branch now (timeline branches §20.22); a
    /// stored row that omits it keeps meaning the root in
    /// [`Job::effective_target`].
    async fn resolve(self, shared: &Shared) -> Result<Target, SchedulerError> {
        Ok(match self {
            Self::Session {
                session_id,
                branch_id,
                input_mode,
            } => {
                if session_id.is_empty() {
                    return Err(invalid("a session target needs a Session and a branch"));
                }
                Target::Session {
                    branch_id: match branch_id {
                        Some(branch_id) => branch_id,
                        None => shared.default_branch(&session_id).await?,
                    },
                    session_id,
                    input_mode,
                }
            }
            Self::Launch {
                cwd,
                agent_id,
                policy,
                max_run_minutes,
            } => Target::Launch {
                cwd,
                agent_id,
                policy,
                max_run_minutes,
            },
        })
    }
}

/// The fields of a job a save writes. The server owns `created_by`,
/// `disabled_reason`, `enabled_at`, `revision` and the job id.
struct JobInput {
    name: String,
    schedule: Schedule,
    prompt: String,
    /// `None` keeps the stored target (a legacy job stays legacy).
    target: Option<Target>,
    enabled: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteParams {
    job_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetEnabledParams {
    job_id: String,
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunNowParams {
    job_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryParams {
    job_id: String,
    #[serde(default)]
    limit: Option<u32>,
}

fn not_found(job_id: &str) -> SchedulerError {
    SchedulerError::new("schedule_not_found", format!("no job {job_id}"))
}

/// The last window of a job's deliveries, or the enable anchor before its
/// first window: the first window after it is the job's next window. An `at`
/// job with no delivery has an open start, so a past instant is recorded
/// `missed`.
pub(crate) fn window_after(shared: &Shared, job: &Job, runs: &[Delivery]) -> Timestamp {
    let last = runs
        .iter()
        .filter(|run| run.job_id == job.id)
        .filter_map(|run| canonical_instant(&run.window))
        .max();
    if last.is_none() && matches!(job.schedule, Schedule::At(_)) {
        return Timestamp::MIN;
    }
    last.or_else(|| {
        job.enabled_at
            .as_deref()
            .and_then(canonical_instant)
            .map(|anchor| anchor - SignedDuration::from_millis(1))
    })
    .unwrap_or_else(|| shared.now())
}

async fn list(shared: &Shared, cancel: &CancellationToken) -> Result<Value, SchedulerError> {
    let document = read_document(shared, cancel).await?.document;
    let runs = runs::read(&shared.files).await?;
    let jobs = document
        .jobs
        .iter()
        .map(|job| {
            let mut own: Vec<&Delivery> = runs.iter().filter(|run| run.job_id == job.id).collect();
            own.sort_by(|a, b| {
                b.created_at
                    .cmp(&a.created_at)
                    .then(b.run_id.cmp(&a.run_id))
            });
            let (next, issue) = match job.next_window(window_after(shared, job, &runs)) {
                Ok(next) => (next.map(stamp), None),
                Err(error) => (None, Some(error)),
            };
            let mut value = job.reported();
            value["next_window"] = json!(next);
            if let Some(issue) = issue {
                value["schedule_error"] = json!(issue);
            }
            value["last_run"] = own
                .first()
                .map(|run| serde_json::to_value(run).expect("deliveries serialize"))
                .unwrap_or(Value::Null);
            value
        })
        .collect::<Vec<_>>();
    Ok(json!({ "jobs": jobs }))
}

/// Builds the job a save stores. The server sets the target, the origin and
/// the enable anchor; a save preserves the legacy fields of the job it
/// replaces and clears its disabled reason. No save captures authority.
fn build_job(
    input: JobInput,
    previous: Option<&Job>,
    origin: Origin,
    now: Timestamp,
) -> Result<Job, SchedulerError> {
    let target = input
        .target
        .or_else(|| previous.and_then(|before| before.target.clone()));
    // `policy_cap` is a legacy field no save writes: the launch route applies
    // the live host bound, so nothing is captured at save (§3.3, A.1).
    let policy_cap = previous.and_then(|before| before.policy_cap.clone());
    let enabled = input
        .enabled
        .unwrap_or_else(|| previous.is_none_or(|before| before.enabled));
    let enabled_at = match (enabled, previous) {
        (false, _) => None,
        (true, Some(before)) if before.enabled => before.enabled_at.clone(),
        (true, _) => Some(stamp(now)),
    };
    let job = Job {
        id: previous
            .map(|before| before.id.clone())
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
        name: input.name,
        schedule: input.schedule,
        prompt: input.prompt,
        target,
        disabled_reason: None,
        enabled,
        enabled_at,
        revision: previous.map_or(1, |before| before.revision + 1),
        created_by: previous
            .map(|before| before.created_by.clone())
            .unwrap_or(origin),
        mode: previous.and_then(|before| before.mode.clone()),
        session_id: previous.and_then(|before| before.session_id.clone()),
        cwd: previous.and_then(|before| before.cwd.clone()),
        model: previous.and_then(|before| before.model.clone()),
        agent_id: previous.and_then(|before| before.agent_id.clone()),
        policy: previous.and_then(|before| before.policy),
        policy_cap,
        max_run_minutes: previous.and_then(|before| before.max_run_minutes),
    };
    job.validate()
        .map_err(|error| SchedulerError::new("schedule_invalid", error.to_string()))?;
    Ok(job)
}

/// A save that replaces a legacy `reuse` job's target, or the deletion of a
/// job whose target replaced that binding, releases the Session the binding
/// launched (§2.3, A.7): the job's compatibility field keeps its bytes, and
/// every delivery record keeps its place, with only the launch ownership
/// retired so retention never deletes the released Session.
async fn release_owned_runs(shared: &Shared, job: &Job) -> Result<(), SchedulerError> {
    if job.mode != Some(Mode::Reuse) {
        return Ok(());
    }
    let Some(session_id) = job.session_id.clone() else {
        return Ok(());
    };
    #[cfg(feature = "testing")]
    if shared
        .holds
        .as_ref()
        .is_some_and(|holds| holds.take_release_failure())
    {
        return Err(SchedulerError::new("io", "injected release failure"));
    }
    let job_id = job.id.clone();
    runs::update(&shared.files, move |history| {
        let retire: HashSet<String> = history
            .iter()
            .filter(|run| {
                run.job_id == job_id
                    && run.session_origin == Some(SessionOrigin::Launch)
                    && run.session_id.as_deref() == Some(session_id.as_str())
            })
            .map(|run| run.run_id.clone())
            .collect();
        Ok((runs::retire_launch_ownership(history, &retire), ()))
    })
    .await?;
    Ok(())
}

/// Writes a job as one authorizing save. `admit` runs on the document the
/// write is based on, so an admission bound and the write share one read.
/// `make` builds the saved input from the job it replaces, if any. Returns
/// the saved job and the one it replaced.
async fn save_job(
    shared: &Shared,
    cancel: &CancellationToken,
    id: Option<&str>,
    expected: Option<u64>,
    origin: Origin,
    admit: impl FnOnce(&[Job]) -> Result<(), SchedulerError>,
    make: impl FnOnce(Option<&Job>) -> Result<JobInput, SchedulerError>,
) -> Result<(Job, Option<Job>), SchedulerError> {
    let snapshot = read_document(shared, cancel).await?;
    let mut document = snapshot.document;
    admit(&document.jobs)?;
    let position = id
        .map(|id| {
            document
                .jobs
                .iter()
                .position(|job| job.id == id)
                .ok_or_else(|| not_found(id))
        })
        .transpose()?;
    if let (Some(index), Some(expected)) = (position, expected)
        && document.jobs[index].revision != expected
    {
        return Err(SchedulerError::new(
            "schedule_conflict",
            format!("job revision is {}", document.jobs[index].revision),
        ));
    }
    let previous = position.map(|index| document.jobs[index].clone());
    let input = make(previous.as_ref())?;
    let job = build_job(input, previous.as_ref(), origin, shared.now())?;
    match position {
        Some(index) => document.jobs[index] = job.clone(),
        None => document.jobs.push(job.clone()),
    }
    dim_app_server::settings::replace_typed(
        &shared.settings,
        SettingsScope::User,
        &snapshot.revision,
        document,
        cancel,
    )
    .await
    .map_err(write_failure)?;
    Ok((job, previous))
}

/// The saved input of a write (A.2, A.3): an omitted field keeps the stored
/// value. A tool call saves from its caller, so a new job targets the calling
/// branch and an update may change a session target's `input_mode`; a
/// management call needs a name, schedule, prompt and target when it creates.
fn merge(
    previous: Option<&Job>,
    request: JobWriteRequest,
    target: Option<Target>,
    caller: Option<&Caller>,
) -> Result<JobInput, SchedulerError> {
    let JobWriteRequest {
        name,
        schedule,
        prompt,
        input_mode,
        enabled,
        ..
    } = request;
    match (previous, caller) {
        (None, Some(caller)) => {
            let (Some(name), Some(schedule), Some(prompt)) = (name, schedule, prompt) else {
                return Err(invalid("a new job needs a name, a schedule and a prompt"));
            };
            Ok(JobInput {
                name,
                schedule,
                prompt,
                target: Some(Target::Session {
                    session_id: caller.session_id.clone(),
                    branch_id: caller.branch_id.clone(),
                    input_mode: input_mode.unwrap_or_default(),
                }),
                enabled: Some(true),
            })
        }
        (None, None) => {
            let (Some(name), Some(schedule), Some(prompt), Some(target)) =
                (name, schedule, prompt, target)
            else {
                return Err(invalid(
                    "a new job needs a name, a schedule, a prompt and a target",
                ));
            };
            Ok(JobInput {
                name,
                schedule,
                prompt,
                target: Some(target),
                enabled,
            })
        }
        (Some(before), Some(_)) => {
            let target = match (input_mode, before.effective_target()) {
                (
                    Some(input_mode),
                    Some(Target::Session {
                        session_id,
                        branch_id,
                        ..
                    }),
                ) => Some(Target::Session {
                    session_id,
                    branch_id,
                    input_mode,
                }),
                _ => before.target.clone(),
            };
            Ok(JobInput {
                name: name.unwrap_or_else(|| before.name.clone()),
                schedule: schedule.unwrap_or_else(|| before.schedule.clone()),
                prompt: prompt.unwrap_or_else(|| before.prompt.clone()),
                target,
                enabled: Some(before.enabled),
            })
        }
        (Some(before), None) => Ok(JobInput {
            name: name.unwrap_or_else(|| before.name.clone()),
            schedule: schedule.unwrap_or_else(|| before.schedule.clone()),
            prompt: prompt.unwrap_or_else(|| before.prompt.clone()),
            target: target.or_else(|| before.target.clone()),
            enabled,
        }),
    }
}

/// Removes the job; its terminal history and owned Sessions are retired by
/// the retention pass that follows (A.7), which deletes an owned Session
/// before the last record naming it.
async fn delete(
    shared: &Arc<Shared>,
    input: DeleteParams,
    cancel: &CancellationToken,
) -> Result<Value, SchedulerError> {
    let snapshot = read_document(shared, cancel).await?;
    let mut document = snapshot.document;
    let index = document
        .jobs
        .iter()
        .position(|job| job.id == input.job_id)
        .ok_or_else(|| not_found(&input.job_id))?;
    let job = document.jobs[index].clone();
    // A job whose target replaced its legacy reuse binding no longer owns
    // the Session that binding launched; releasing before the document goes
    // is correct even when this delete fails, since the target already
    // released the binding.
    if job.replaced_reuse_binding() {
        release_owned_runs(shared, &job).await?;
    }
    document.jobs.remove(index);
    dim_app_server::settings::replace_typed(
        &shared.settings,
        SettingsScope::User,
        &snapshot.revision,
        document,
        cancel,
    )
    .await
    .map_err(write_failure)?;
    shared.spawn(crate::engine::prune(shared.clone()));
    Ok(json!({ "job_id": input.job_id }))
}

async fn set_enabled(
    shared: &Shared,
    input: SetEnabledParams,
    cancel: &CancellationToken,
) -> Result<Job, SchedulerError> {
    let snapshot = read_document(shared, cancel).await?;
    let mut document = snapshot.document;
    let index = document
        .jobs
        .iter()
        .position(|job| job.id == input.job_id)
        .ok_or_else(|| not_found(&input.job_id))?;
    let now = shared.now();
    let job = &mut document.jobs[index];
    job.enabled_at = match (input.enabled, job.enabled) {
        (false, _) => None,
        (true, true) => job.enabled_at.take(),
        (true, false) => Some(stamp(now)),
    };
    job.enabled = input.enabled;
    if input.enabled {
        job.disabled_reason = None;
    }
    job.revision += 1;
    let job = job.clone();
    dim_app_server::settings::replace_typed(
        &shared.settings,
        SettingsScope::User,
        &snapshot.revision,
        document,
        cancel,
    )
    .await
    .map_err(write_failure)?;
    Ok(job)
}

async fn history(shared: &Shared, input: HistoryParams) -> Result<Value, SchedulerError> {
    let limit = input.limit.unwrap_or(DEFAULT_HISTORY_LIMIT);
    if !(1..=MAX_HISTORY_LIMIT).contains(&limit) {
        return Err(SchedulerError::new(
            "schedule_invalid",
            format!("limit must be between 1 and {MAX_HISTORY_LIMIT}"),
        ));
    }
    let mut own: Vec<Delivery> = runs::read(&shared.files)
        .await?
        .into_iter()
        .filter(|run| run.job_id == input.job_id)
        .collect();
    own.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then(b.run_id.cmp(&a.run_id))
    });
    own.truncate(limit as usize);
    Ok(json!({ "runs": own }))
}

/// The `scheduleJobs` data face (design §1.1, A.2): the job operations, each
/// one call, for the `schedule` tool and for the `schedule` management
/// namespace that clients reach. A tool call names its caller, so the target
/// is the calling Session and branch; a management call omits it and gives the
/// target explicitly.
pub struct ScheduleJobs {
    pub(crate) shared: Arc<Shared>,
}

/// The Session a tool call saves from: the target of a job it creates
/// (design A.2).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Caller {
    pub session_id: String,
    pub branch_id: String,
}

/// `scheduleJobs.list` (design A.3).
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListRequest {}

/// `scheduleJobs.get`, `delete` and `runNow` (design A.3).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobRequest {
    pub job_id: String,
}

/// `scheduleJobs.setEnabled` (design A.3).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetEnabledRequest {
    pub job_id: String,
    pub enabled: bool,
}

/// `scheduleJobs.history` (design A.3).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HistoryRequest {
    pub job_id: String,
    #[serde(default)]
    pub limit: Option<u32>,
}

/// `scheduleJobs.create` and `scheduleJobs.update` (design A.2, A.3): the
/// fields a save writes, the revision it replaces, and the caller a tool call
/// names. A tool call leaves the target to its caller and may not launch; a
/// management call omits the caller and gives the target.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobWriteRequest {
    #[serde(default)]
    pub caller: Option<Caller>,
    #[serde(default)]
    pub job_id: Option<String>,
    #[serde(default)]
    pub revision: Option<u64>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub schedule: Option<Schedule>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub input_mode: Option<InputMode>,
    #[serde(default)]
    pub target: Option<TargetInput>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

#[rutis::service]
impl ScheduleJobs {
    /// The stored jobs with their next window and last run (design A.3).
    pub async fn list(&self, _request: ListRequest) -> Result<Value, SchedulerError> {
        let _admission = self.admit()?;
        list(&self.shared, &CancellationToken::new()).await
    }

    /// One stored job (design A.3).
    pub async fn get(&self, request: JobRequest) -> Result<Value, SchedulerError> {
        let _admission = self.admit()?;
        let document = read_document(&self.shared, &CancellationToken::new())
            .await?
            .document;
        let job = document
            .jobs
            .iter()
            .find(|job| job.id == request.job_id)
            .ok_or_else(|| not_found(&request.job_id))?;
        Ok(json!({ "job": job.reported() }))
    }

    /// Saves a new job (design A.2, A.3).
    pub async fn create(&self, request: JobWriteRequest) -> Result<Value, SchedulerError> {
        self.save(None, request).await
    }

    /// Replaces a stored job (design A.2, A.3).
    pub async fn update(&self, request: JobWriteRequest) -> Result<Value, SchedulerError> {
        let job_id = request
            .job_id
            .clone()
            .ok_or_else(|| invalid("update needs a jobId"))?;
        self.save(Some(job_id), request).await
    }

    /// Removes a job (design A.3).
    pub async fn delete(&self, request: JobRequest) -> Result<Value, SchedulerError> {
        let _admission = self.admit()?;
        delete(
            &self.shared,
            DeleteParams {
                job_id: request.job_id,
            },
            &CancellationToken::new(),
        )
        .await
    }

    /// Enables or disables a job (design A.3).
    pub async fn set_enabled(&self, request: SetEnabledRequest) -> Result<Value, SchedulerError> {
        let _admission = self.admit()?;
        let job = set_enabled(
            &self.shared,
            SetEnabledParams {
                job_id: request.job_id,
                enabled: request.enabled,
            },
            &CancellationToken::new(),
        )
        .await?;
        Ok(json!({ "job": job.reported() }))
    }

    /// Runs a job now, recording its own delivery (design A.3).
    pub async fn run_now(&self, request: JobRequest) -> Result<Value, SchedulerError> {
        let _admission = self.admit()?;
        let run = crate::engine::accept(self.shared.clone(), &request.job_id).await?;
        Ok(serde_json::to_value(run).expect("deliveries serialize"))
    }

    /// The newest deliveries of a job (design A.3).
    pub async fn history(&self, request: HistoryRequest) -> Result<Value, SchedulerError> {
        let _admission = self.admit()?;
        history(
            &self.shared,
            HistoryParams {
                job_id: request.job_id,
                limit: request.limit,
            },
        )
        .await
    }
}

impl ScheduleJobs {
    /// Admits one job operation against the host's admission.
    fn admit(&self) -> Result<Admission, SchedulerError> {
        self.shared
            .admit()
            .ok_or_else(|| SchedulerError::new("service_reloading", "Process admission is paused"))
    }

    /// The one save both writes take: a tool call saves from its caller, a
    /// management call from the target it names (design A.2, A.3).
    async fn save(
        &self,
        job_id: Option<String>,
        request: JobWriteRequest,
    ) -> Result<Value, SchedulerError> {
        let _admission = self.admit()?;
        let shared = &*self.shared;
        let cancel = CancellationToken::new();
        let caller = request.caller.clone();
        let origin = match &caller {
            Some(caller) => Origin::Tool {
                session_id: caller.session_id.clone(),
                branch_id: caller.branch_id.clone(),
            },
            None => Origin::User,
        };
        let target = match (&caller, request.target.clone()) {
            // A tool call's target is its own branch, never a launch.
            (Some(_), Some(TargetInput::Launch { .. })) => {
                return Err(invalid("a Session may not save a launching job"));
            }
            (Some(_), _) => None,
            (None, target) => match target {
                Some(target) => Some(target.resolve(shared).await?),
                None => None,
            },
        };
        let session_id = caller.as_ref().map(|caller| caller.session_id.clone());
        let create = job_id.is_none();
        let patch = request;
        let (job, previous) = save_job(
            shared,
            &cancel,
            job_id.as_deref(),
            patch.revision,
            origin,
            move |jobs| {
                if !create {
                    return Ok(());
                }
                let Some(session_id) = session_id else {
                    return Ok(());
                };
                let own = jobs
                    .iter()
                    .filter(|job| {
                        matches!(
                            &job.created_by,
                            Origin::Tool { session_id: saved, .. } if *saved == session_id
                        )
                    })
                    .count();
                if own >= MAX_TOOL_JOBS_PER_SESSION {
                    return Err(invalid("a Session may save at most 16 jobs"));
                }
                Ok(())
            },
            move |previous| merge(previous, patch, target, caller.as_ref()),
        )
        .await?;
        if job.replaced_reuse_binding()
            && previous
                .as_ref()
                .is_none_or(|before| before.target != job.target)
            && let Err(error) = release_owned_runs(shared, &job).await
        {
            tracing::warn!(%error, "scheduler ownership release failed");
            shared.spawn(crate::engine::prune(shared.clone()));
        }
        Ok(json!({ "job": job.reported() }))
    }
}

/// One admitted operation, released when it ends.
pub(crate) struct Admission {
    activity: Arc<ProcessActivity>,
    id: u64,
}

impl Drop for Admission {
    fn drop(&mut self) {
        self.activity.release(self.id);
    }
}
