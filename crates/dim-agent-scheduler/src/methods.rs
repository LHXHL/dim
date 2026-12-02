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
    settings::{SettingsChanged, SettingsScope, settings_changes},
};
use dim_agent_runtime::{Names, PartRegistry, PartScope};
use dim_agent_types::{InputMode, PermissionPreset};
use dim_app_server::{
    ProcessActivity,
    methods::ManagementMethods,
    plugin_files::FileScope,
    settings::{BusinessDocument, SettingsError, SettingsService},
};
use jiff::{SignedDuration, Timestamp};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis_bridge::session::{
    Error as BridgeError, HostDispatch, Reference, Reply, Value as BridgeValue, host_key,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{collections::HashSet, sync::Arc};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

const NAMESPACE: &str = "schedule";
const DEFAULT_HISTORY_LIMIT: u32 = 20;
const MAX_HISTORY_LIMIT: u32 = 50;

pub(crate) type DeliveryHolds =
    Arc<std::sync::Mutex<std::collections::HashMap<String, Arc<dim_app_server::ProcessHold>>>>;

/// Process owner of the `schedule` namespace.
pub struct SchedulerPlugin {
    activity: Key<ProcessActivity>,
    pub(crate) deliveries: DeliveryHolds,
    settings: Key<SettingsService>,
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
            let startup = Arc::new(activity.take_hold().ok_or_else(|| {
                rutis::Error::from(rutis::host::ErrorKind::PluginFailed(
                    "Process admission is paused".into(),
                ))
            })?);
            let settings = ctx.require_at(&self.settings)?;
            let files = ctx.require_at(&self.files)?.open(ctx)?;
            let methods = ctx.require_at(&self.methods)?;
            let sessions = ctx.require_at(&self.sessions)?;
            settings.register::<crate::document::ScheduleDocument>(ctx)?;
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
                loop_pass_after: std::sync::atomic::AtomicI64::new(i64::MAX),
                loop_lookup: std::sync::atomic::AtomicBool::new(false),
                stop: ctx.cancellation_token(),
                tasks: TaskTracker::new(),
                retention: Default::default(),
                watch: crate::watch::Watchers::default(),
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
            // A committed `schedule` settings write is the jobs source
            // (design §11.2). The listener is withdrawn with this generation,
            // like every registration made from its apply.
            {
                let shared = shared.clone();
                ctx.listen::<SettingsChanged>()
                    .name(settings_changes(
                        crate::document::ScheduleDocument::NAMESPACE,
                    ))
                    .on(move |_, _| {
                        let shared = shared.clone();
                        async move {
                            shared.watch.jobs();
                            Ok(None)
                        }
                    })?;
            }
            let jobs = Arc::new(ScheduleJobs {
                shared: shared.clone(),
            });
            ctx.provide_as::<ScheduleJobs>(jobs.clone())?;
            ctx.provide_at(host_key("scheduleJobs"), Arc::new(ScheduleJobsFace(jobs)))?;
            let loops = Arc::new(crate::loops::Loops {
                shared: shared.clone(),
            });
            ctx.provide_as::<crate::loops::Loops>(loops.clone())?;
            ctx.provide_at(
                host_key("loops"),
                Arc::new(crate::loops::LoopsFace(loops.clone())),
            )?;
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
                    MethodDecl {
                        progress: true,
                        ..MethodDecl::new("schedule.watch", false, Interruption::Report)
                    },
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
                holds.retain(|id, _| {
                    active
                        .iter()
                        .any(|run| run.run_id == *id && run.state == DeliveryState::Delivering)
                });
                for run in active
                    .iter()
                    .filter(|run| run.state == DeliveryState::Delivering)
                {
                    holds
                        .entry(run.run_id.clone())
                        .or_insert_with(|| startup.clone());
                }
            }
            // An invalid loop file fails the row and leaves its bytes unchanged.
            let looped = crate::loops::read(&shared.files, shared.now())
                .await
                .map_err(|error| {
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
    pub(crate) settings: Arc<SettingsService>,
    pub(crate) files: Arc<FileScope>,
    /// Serializes retention passes, so a pass never deletes what another reads.
    pub(crate) pruning: tokio::sync::Mutex<()>,
    /// Serializes lookup passes over `delivering` records (A.6).
    pub(crate) settling: tokio::sync::Mutex<()>,
    /// Serializes every read-modify-write of the loop records and every
    /// refresh of `loop_pass_after`. Mutations, recovery and the timer pass
    /// hold it until they publish the deadline for the committed snapshot.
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
    /// Earliest time the pass has delivery or retention work. An empty file
    /// needs no pass. Every write under `loops` recomputes the deadline.
    pub(crate) loop_pass_after: std::sync::atomic::AtomicI64,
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
    /// The open `schedule.watch` calls of this generation (design §11.2).
    pub(crate) watch: crate::watch::Watchers,
    /// The flow tests' holds (feature `testing`).
    #[cfg(feature = "testing")]
    pub(crate) holds: Option<Arc<crate::testing::Holds>>,
    /// The flow tests' pass signals (feature `testing`).
    #[cfg(feature = "testing")]
    pub(crate) signals: Option<Arc<crate::testing::Signals>>,
}

impl Shared {
    /// Registers before testing unload, so every accepted operation is in the
    /// generation's drain even if cleanup starts just after this check.
    pub(crate) async fn handover<T: Send + 'static>(
        &self,
        operation: impl Future<Output = Result<T, SchedulerError>> + Send + 'static,
    ) -> Result<T, SchedulerError> {
        let task = self.tasks.track_future(operation);
        if self.stop.is_cancelled() {
            return Err(SchedulerError::new(
                "service_reloading",
                "Scheduler is unloading",
            ));
        }
        tokio::spawn(task)
            .await
            .map_err(|error| SchedulerError::new("service_unavailable", error.to_string()))?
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

/// Settings rereads the stored document before comparing revisions. A failure
/// to decode that snapshot has the same scope as a read failure.
fn write_failure(error: SettingsError) -> SchedulerError {
    match error {
        SettingsError::Conflict => SchedulerError::new("schedule_conflict", error.to_string()),
        error => read_failure(error),
    }
}

pub(crate) async fn read_document(
    shared: &Shared,
    cancel: &CancellationToken,
) -> Result<
    dim_app_server::settings::SettingsSnapshot<crate::document::ScheduleDocument>,
    SchedulerError,
> {
    shared
        .settings
        .read::<crate::document::ScheduleDocument>(SettingsScope::User, cancel)
        .await
        .map_err(read_failure)
}

async fn dispatch(
    shared: &Arc<Shared>,
    method: &str,
    value: Value,
    caller: Option<MethodCaller>,
    progress: Progress,
    cancel: &CancellationToken,
) -> Result<Value, RpcError> {
    match method {
        "schedule.watch" => {
            let _: ListParams = params(value)?;
            if let Some(caller) = caller {
                shared.watch.watch(caller, progress, cancel).await;
            }
            Ok(json!({}))
        }
        "schedule.list" => {
            let _: ListParams = params(value)?;
            Ok(list(shared, cancel).await?)
        }
        "schedule.save" => {
            let input: SaveParams = params(value)?;
            Ok(save(shared, input, cancel).await?)
        }
        "schedule.delete" => {
            let input: DeleteParams = params(value)?;
            delete(shared, &input.job_id, None, cancel).await?;
            Ok(json!({ "job_id": input.job_id }))
        }
        "schedule.set_enabled" => {
            let input: SetEnabledParams = params(value)?;
            Ok(json!({ "job": set_enabled(shared, input, cancel).await?.reported() }))
        }
        "schedule.history" => {
            let input: HistoryParams = params(value)?;
            Ok(history(shared, input).await?)
        }
        "schedule.run_now" => {
            let input: RunNowParams = params(value)?;
            let run = crate::engine::accept(shared.clone(), &input.job_id).await?;
            Ok(serde_json::to_value(run).expect("deliveries serialize"))
        }
        _ => Err(RpcError::unknown_method()),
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
#[derive(Clone, Deserialize)]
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
            let (next, issue) = match job.next_window(window_after(shared, job, &runs)) {
                Ok(next) => (next.map(stamp), None),
                Err(error) => (None, Some(error)),
            };
            let mut value = job.reported();
            value["next_window"] = json!(next);
            if let Some(issue) = issue {
                value["schedule_error"] = json!(issue);
            }
            value["last_run"] = json!(latest_run(&job.id, &runs));
            value
        })
        .collect::<Vec<_>>();
    Ok(json!({ "jobs": jobs }))
}

fn latest_run<'a>(id: &str, runs: &'a [Delivery]) -> Option<&'a Delivery> {
    runs.iter()
        .filter(|run| run.job_id == id)
        .max_by_key(|run| (&run.created_at, &run.run_id))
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

/// The writer checks scope, limits and edits on the document its CAS commits.
/// The receipt describes that same snapshot and is returned after the commit.
async fn save_job<R>(
    shared: &Shared,
    cancel: &CancellationToken,
    id: Option<&str>,
    expected: Option<u64>,
    make: impl FnOnce(Option<&Job>, &[Job], Timestamp) -> Result<(Job, R), SchedulerError>,
) -> Result<R, SchedulerError> {
    let snapshot = read_document(shared, cancel).await?;
    let mut document = snapshot.document;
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
    let previous = position.map(|index| &document.jobs[index]);
    let (job, receipt) = make(previous, &document.jobs, shared.now())?;
    match position {
        Some(index) => document.jobs[index] = job,
        None => document.jobs.push(job),
    }
    shared
        .settings
        .update(SettingsScope::User, &snapshot.revision, document, cancel)
        .await
        .map_err(write_failure)?;
    Ok(receipt)
}

async fn save(
    shared: &Arc<Shared>,
    input: SaveParams,
    cancel: &CancellationToken,
) -> Result<Value, SchedulerError> {
    let id = input.job.id.clone();
    let target = match &input.job.target {
        Some(target) => Some(target.clone().resolve(shared).await?),
        None => None,
    };
    let (job, release) = save_job(
        shared,
        cancel,
        id.as_deref(),
        input.revision,
        |previous, _, now| {
            let job = build_job(
                merge(previous, input.job, target)?,
                previous,
                Origin::User,
                now,
            )?;
            let release = job.replaced_reuse_binding()
                && previous.is_none_or(|before| before.target != job.target);
            Ok((job.clone(), (job, release)))
        },
    )
    .await?;
    // Only the save that replaced the binding releases it: a later save that
    // keeps the stored target has nothing to retire, so it does not read the
    // delivery file or risk a release failure (A.7). A release that fails on
    // the replacing save still wakes a retention pass, which re-derives it
    // from the saved document. The settings write has committed, so the reply
    // reports that save even when the release fails.
    if release && let Err(error) = release_owned_runs(shared, &job).await {
        tracing::warn!(%error, "scheduler ownership release failed");
        shared.spawn(crate::engine::prune(shared.clone()));
    }
    Ok(json!({ "job": job.reported() }))
}

/// The saved input of a management save: an omitted field keeps the stored
/// value, and a new job needs a name, schedule, prompt and target (A.3).
/// `target` is the patch's target with any omitted session branch resolved.
fn merge(
    previous: Option<&Job>,
    patch: ManagementPatch,
    target: Option<Target>,
) -> Result<JobInput, SchedulerError> {
    let ManagementPatch {
        name,
        schedule,
        prompt,
        enabled,
        ..
    } = patch;
    match previous {
        None => {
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
        Some(before) => Ok(JobInput {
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
    id: &str,
    target: Option<(&str, &str)>,
    cancel: &CancellationToken,
) -> Result<Job, SchedulerError> {
    let snapshot = read_document(shared, cancel).await?;
    let mut document = snapshot.document;
    let index = document
        .jobs
        .iter()
        .position(|job| job.id == id)
        .ok_or_else(|| not_found(id))?;
    let job = document.jobs.remove(index);
    if let Some((session_id, branch_id)) = target {
        require_target(&job, session_id, branch_id)?;
    }
    // A job whose target replaced its legacy reuse binding no longer owns
    // the Session that binding launched; releasing before the document goes
    // is correct even when this delete fails, since the target already
    // released the binding.
    if job.replaced_reuse_binding() {
        release_owned_runs(shared, &job).await?;
    }
    shared
        .settings
        .update(SettingsScope::User, &snapshot.revision, document, cancel)
        .await
        .map_err(write_failure)?;
    // A committed delete owns its retention pass through a reload as well.
    // Hand it off before the deleting call releases process admission.
    let activity = shared.activity.take_hold();
    let prune = crate::engine::prune(shared.clone());
    shared.tasks.spawn(async move {
        let _activity = activity;
        prune.await;
    });
    Ok(job)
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
    shared
        .settings
        .update(SettingsScope::User, &snapshot.revision, document, cancel)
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

/// The `scheduleJobs` service the Session tool calls (design §1.1, A.2).
pub struct ScheduleJobs {
    shared: Arc<Shared>,
}

/// The Session tool's arguments, as the model writes them.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolRequest {
    action: ToolAction,
    #[serde(default)]
    job_id: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    limit: Option<u32>,
    #[serde(default)]
    job: Option<JobPatch>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ToolAction {
    List,
    Get,
    Create,
    Update,
    Delete,
    SetEnabled,
    RunNow,
    History,
}

/// The fields a tool `create` or `update` may write (A.2): no target, cwd,
/// model, Agent or policy. A create fills the target from the calling
/// Session and branch.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct JobPatch {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    schedule: Option<Schedule>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    input_mode: Option<InputMode>,
}

/// The saving branch: the target a tool create saves (A.2, §2.1).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Caller {
    pub session_id: String,
    pub branch_id: String,
    pub cwd: String,
}

/// What the model reads (`content`) and what the Session keeps (`records`).
pub struct JobReply {
    pub content: String,
    pub records: Value,
}

pub(crate) const PROMPT_PREVIEW_BYTES: usize = 4 * 1024;
const NAME_PREVIEW_BYTES: usize = 256;
const DETAIL_PREVIEW_BYTES: usize = 512;

fn invalid(message: &str) -> SchedulerError {
    SchedulerError::new("schedule_invalid", message)
}

/// The saved input of a tool create or update: a create targets the calling
/// Session and branch; an update keeps the stored target and may change a
/// session target's `input_mode` (A.2).
fn tool_merge(
    previous: Option<&Job>,
    patch: JobPatch,
    caller: &Caller,
) -> Result<JobInput, SchedulerError> {
    let JobPatch {
        name,
        schedule,
        prompt,
        input_mode,
    } = patch;
    match previous {
        None => {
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
        Some(before) => {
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
    }
}

/// Tool creates, including the compatibility face, share one Session quota.
fn tool_job(
    previous: Option<&Job>,
    jobs: &[Job],
    patch: JobPatch,
    caller: &Caller,
    now: Timestamp,
) -> Result<Job, SchedulerError> {
    if previous.is_none() {
        let own = jobs.iter().filter(|job| {
            matches!(
                &job.created_by,
                Origin::Tool { session_id, .. } if session_id == &caller.session_id
            )
        });
        if own.count() >= MAX_TOOL_JOBS_PER_SESSION {
            return Err(invalid("a Session may save at most 16 jobs"));
        }
    }
    let origin = Origin::Tool {
        session_id: caller.session_id.clone(),
        branch_id: caller.branch_id.clone(),
    };
    build_job(tool_merge(previous, patch, caller)?, previous, origin, now)
}

fn target_branch(job: &Job, session_id: &str) -> Option<String> {
    match job.effective_target()? {
        Target::Session {
            session_id: target,
            branch_id,
            ..
        } if target == session_id => Some(branch_id),
        _ => None,
    }
}

fn require_target(job: &Job, session_id: &str, branch_id: &str) -> Result<(), SchedulerError> {
    if target_branch(job, session_id).as_deref() != Some(branch_id) {
        return Err(not_found(&job.id));
    }
    Ok(())
}

/// Only newly supplied model deadlines must be in the future. A prompt-only
/// edit of a paused one-shot keeps its original schedule.
fn validate_model_edit(
    schedule: Option<&Schedule>,
    prompt: Option<&str>,
    now: Timestamp,
) -> Result<(), SchedulerError> {
    if schedule.is_none() && prompt.is_none() {
        return Err(invalid("update requires schedule or prompt"));
    }
    if matches!(schedule, Some(Schedule::At(at)) if at.at <= now) {
        return Err(invalid("schedule.at must be a future instant"));
    }
    if prompt.is_some_and(|text| text.trim().is_empty()) {
        return Err(invalid("prompt must not be empty"));
    }
    Ok(())
}

#[derive(Serialize)]
pub(crate) struct StoppedReceipt<'a, S> {
    pub loop_id: &'a str,
    pub branch_id: &'a str,
    pub kind: &'static str,
    pub state: S,
    pub next_at: Option<&'a str>,
}

#[derive(Serialize)]
struct PersistentRow<'a> {
    loop_id: &'a str,
    kind: &'static str,
    state: &'static str,
    schedule: &'a Schedule,
    next_at: Option<String>,
}

impl<'a> PersistentRow<'a> {
    fn new(job: &'a Job, next: Option<Timestamp>) -> Self {
        Self {
            loop_id: &job.id,
            kind: "persistent",
            state: if job.enabled { "enabled" } else { "disabled" },
            schedule: &job.schedule,
            next_at: next.map(stamp),
        }
    }
}

#[derive(Serialize)]
struct ListedJob<'a> {
    #[serde(flatten)]
    row: PersistentRow<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    schedule_error: Option<&'a str>,
    last_run: Option<ListedDelivery<'a>>,
}

#[derive(Serialize)]
struct ListedDelivery<'a> {
    run_id: &'a str,
    window: &'a str,
    state: DeliveryState,
    created_at: &'a str,
    ended_at: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<&'a str>,
}

#[derive(Serialize)]
struct JobPreview<'a> {
    name: &'a str,
    prompt: &'a str,
    prompt_truncated: bool,
}

impl<'a> JobPreview<'a> {
    fn new(job: &'a Job) -> Self {
        let prompt = truncate(&job.prompt, PROMPT_PREVIEW_BYTES);
        Self {
            name: truncate(&job.name, NAME_PREVIEW_BYTES),
            prompt,
            prompt_truncated: prompt.len() < job.prompt.len(),
        }
    }
}

#[derive(Serialize)]
struct JobReceipt<'a, T> {
    #[serde(flatten)]
    row: T,
    #[serde(flatten)]
    preview: Option<JobPreview<'a>>,
}

fn model_receipt(shared: &Shared, job: &Job, runs: &[Delivery]) -> Result<Value, SchedulerError> {
    let next = job
        .next_window(window_after(shared, job, runs))
        .map_err(|error| invalid(&format!("schedule: {error}")))?;
    Ok(serde_json::to_value(JobReceipt {
        row: PersistentRow::new(job, next),
        preview: Some(JobPreview::new(job)),
    })
    .expect("job receipts serialize"))
}

/// A delivery as the model reads it: the reason bounded (A.2).
fn run_preview(run: &Value) -> Value {
    let mut run = run.clone();
    if let Some(detail) = run["detail"].as_str() {
        run["detail"] = json!(truncate(detail, DETAIL_PREVIEW_BYTES));
    }
    run
}

fn job_preview(job: &Job) -> Value {
    let mut value = job.reported();
    let preview = JobPreview::new(job);
    value["name"] = preview.name.into();
    value["prompt"] = preview.prompt.into();
    value["prompt_truncated"] = preview.prompt_truncated.into();
    value
}

impl ScheduleJobs {
    pub(crate) async fn lookup_target(
        &self,
        session_id: &str,
        id: &str,
    ) -> Result<Option<String>, SchedulerError> {
        let snapshot = read_document(&self.shared, &self.shared.stop).await?;
        Ok(snapshot
            .document
            .jobs
            .iter()
            .find(|job| job.id == id)
            .and_then(|job| target_branch(job, session_id)))
    }

    pub(crate) async fn model_list(&self, caller: &Caller) -> Result<Vec<Value>, SchedulerError> {
        let document = read_document(&self.shared, &self.shared.stop)
            .await?
            .document;
        let runs = runs::read(&self.shared.files).await?;
        Ok(document
            .jobs
            .iter()
            .filter(|job| {
                target_branch(job, &caller.session_id).as_deref() == Some(&caller.branch_id)
            })
            .map(|job| {
                let next = job.next_window(window_after(&self.shared, job, &runs));
                let (next, schedule_error) = match &next {
                    Ok(next) => (*next, None),
                    Err(error) => (None, Some(truncate(error, DETAIL_PREVIEW_BYTES))),
                };
                let last_run = latest_run(&job.id, &runs).map(|run| {
                    // A management save may have moved the job since this delivery.
                    let same_target = run.session_id.as_deref() == Some(caller.session_id.as_str())
                        && run.branch_id.as_deref() == Some(caller.branch_id.as_str());
                    ListedDelivery {
                        run_id: &run.run_id,
                        window: &run.window,
                        state: run.state,
                        created_at: &run.created_at,
                        ended_at: run.ended_at.as_deref(),
                        detail: same_target.then(|| truncate(&run.detail, DETAIL_PREVIEW_BYTES)),
                    }
                });
                serde_json::to_value(ListedJob {
                    row: PersistentRow::new(job, next),
                    schedule_error,
                    last_run,
                })
                .expect("listed jobs serialize")
            })
            .collect())
    }

    /// Once handed over by the Session tool, even a dropped call completes
    /// the Settings CAS and its retention work under the process owner.
    async fn mutate<Fut>(
        &self,
        operation: impl FnOnce(Arc<Shared>) -> Fut,
    ) -> Result<Value, SchedulerError>
    where
        Fut: Future<Output = Result<Value, SchedulerError>> + Send + 'static,
    {
        let activity = self.shared.activity.take_hold().ok_or_else(|| {
            SchedulerError::new("service_reloading", "Process admission is paused")
        })?;
        let future = operation(self.shared.clone());
        #[cfg(feature = "testing")]
        let holds = self.shared.holds.clone();
        self.shared
            .handover(async move {
                let _activity = activity;
                #[cfg(feature = "testing")]
                if let Some(holds) = holds {
                    holds.job_write.notify_one();
                }
                future.await
            })
            .await
    }

    pub(crate) async fn model_start(
        &self,
        caller: Caller,
        schedule: Schedule,
        prompt: String,
    ) -> Result<Value, SchedulerError> {
        self.mutate(|shared| async move {
            save_job(
                &shared,
                &CancellationToken::new(),
                None,
                None,
                |previous, jobs, now| {
                    validate_model_edit(Some(&schedule), Some(&prompt), now)?;
                    let first_line = prompt.trim().lines().next().expect("non-empty prompt");
                    let patch = JobPatch {
                        name: Some(truncate(first_line, NAME_PREVIEW_BYTES).to_owned()),
                        schedule: Some(schedule),
                        prompt: Some(prompt),
                        input_mode: Some(InputMode::Queue),
                    };
                    let job = tool_job(previous, jobs, patch, &caller, now)?;
                    let receipt = model_receipt(&shared, &job, &[])?;
                    Ok((job, receipt))
                },
            )
            .await
        })
        .await
    }

    pub(crate) async fn model_update(
        &self,
        caller: &Caller,
        id: &str,
        schedule: Option<Schedule>,
        prompt: Option<String>,
    ) -> Result<Value, SchedulerError> {
        let session_id = caller.session_id.clone();
        let branch_id = caller.branch_id.clone();
        let id = id.to_owned();
        self.mutate(|shared| async move {
            let runs = runs::read(&shared.files).await?;
            save_job(
                &shared,
                &CancellationToken::new(),
                Some(&id),
                None,
                |previous, _, now| {
                    let before = previous.expect("an update has a stored job");
                    require_target(before, &session_id, &branch_id)?;
                    validate_model_edit(schedule.as_ref(), prompt.as_deref(), now)?;
                    let mut job = before.clone();
                    if let Some(schedule) = schedule {
                        job.schedule = schedule;
                    }
                    if let Some(prompt) = prompt {
                        job.prompt = prompt;
                    }
                    job.revision = job.revision.checked_add(1).ok_or_else(|| {
                        SchedulerError::new("schedule_conflict", "job revision is exhausted")
                    })?;
                    job.validate().map_err(|error| {
                        SchedulerError::new("schedule_invalid", error.to_string())
                    })?;
                    let receipt = model_receipt(&shared, &job, &runs)?;
                    Ok((job, receipt))
                },
            )
            .await
        })
        .await
    }

    pub(crate) async fn model_stop(
        &self,
        caller: &Caller,
        id: &str,
        target_branch: &str,
    ) -> Result<Value, SchedulerError> {
        let session_id = caller.session_id.clone();
        let same_branch = target_branch == caller.branch_id;
        let branch_id = target_branch.to_owned();
        let id = id.to_owned();
        self.mutate(|shared| async move {
            let job = delete(
                &shared,
                &id,
                Some((&session_id, &branch_id)),
                &CancellationToken::new(),
            )
            .await?;
            Ok(serde_json::to_value(JobReceipt {
                row: StoppedReceipt {
                    loop_id: &job.id,
                    branch_id: &branch_id,
                    kind: "persistent",
                    state: "stopped",
                    next_at: None,
                },
                preview: same_branch.then(|| JobPreview::new(&job)),
            })
            .expect("stop receipts serialize"))
        })
        .await
    }

    /// Serves a call on the `scheduleJobs.call` compatibility face.
    pub async fn call(
        &self,
        request: ToolRequest,
        caller: Caller,
    ) -> Result<JobReply, SchedulerError> {
        let shared = &*self.shared;
        let _activity = shared.activity.take_hold().ok_or_else(|| {
            SchedulerError::new("service_reloading", "Process admission is paused")
        })?;
        let cancel = CancellationToken::new();
        match request.action {
            ToolAction::Create | ToolAction::Update => {
                let patch = request.job.ok_or_else(|| invalid("job is required"))?;
                let id = match request.action {
                    ToolAction::Update => Some(
                        request
                            .job_id
                            .clone()
                            .ok_or_else(|| invalid("job_id is required"))?,
                    ),
                    _ => None,
                };
                save_job(
                    shared,
                    &cancel,
                    id.as_deref(),
                    None,
                    |previous, jobs, now| {
                        let job = tool_job(previous, jobs, patch, &caller, now)?;
                        let reply = JobReply {
                            content: json!({ "job": job_preview(&job) }).to_string(),
                            records: json!({ "job": job.reported() }),
                        };
                        Ok((job, reply))
                    },
                )
                .await
            }
            ToolAction::Get => {
                let job_id = request
                    .job_id
                    .ok_or_else(|| invalid("job_id is required"))?;
                let document = read_document(shared, &cancel).await?.document;
                let job = document
                    .jobs
                    .iter()
                    .find(|job| job.id == job_id)
                    .ok_or_else(|| not_found(&job_id))?;
                Ok(JobReply {
                    content: json!({ "job": job_preview(job) }).to_string(),
                    records: json!({ "job": job.reported() }),
                })
            }
            ToolAction::List => {
                let value = list(shared, &cancel).await?;
                let jobs = value["jobs"].as_array().into_iter().flatten().map(|job| {
                    let mut job = job.clone();
                    if let Some(object) = job.as_object_mut() {
                        object.remove("prompt");
                    }
                    if let Some(name) = job["name"].as_str() {
                        job["name"] = json!(truncate(name, NAME_PREVIEW_BYTES));
                    }
                    if let Some(issue) = job["schedule_error"].as_str() {
                        job["schedule_error"] = json!(truncate(issue, DETAIL_PREVIEW_BYTES));
                    }
                    if !job["last_run"].is_null() {
                        job["last_run"] = run_preview(&job["last_run"]);
                    }
                    job
                });
                Ok(JobReply {
                    content: json!({ "jobs": jobs.collect::<Vec<_>>() }).to_string(),
                    records: value,
                })
            }
            ToolAction::Delete => {
                let job_id = request
                    .job_id
                    .ok_or_else(|| invalid("job_id is required"))?;
                delete(&self.shared, &job_id, None, &cancel).await?;
                let value = json!({ "job_id": job_id });
                Ok(JobReply {
                    content: value.to_string(),
                    records: value,
                })
            }
            ToolAction::SetEnabled => {
                let job_id = request
                    .job_id
                    .ok_or_else(|| invalid("job_id is required"))?;
                let enabled = request
                    .enabled
                    .ok_or_else(|| invalid("enabled is required"))?;
                let job =
                    set_enabled(shared, SetEnabledParams { job_id, enabled }, &cancel).await?;
                Ok(JobReply {
                    content: json!({ "job": job_preview(&job) }).to_string(),
                    records: json!({ "job": job.reported() }),
                })
            }
            ToolAction::History => {
                let job_id = request
                    .job_id
                    .ok_or_else(|| invalid("job_id is required"))?;
                let value = history(
                    shared,
                    HistoryParams {
                        job_id,
                        limit: request.limit,
                    },
                )
                .await?;
                let runs = value["runs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(run_preview);
                Ok(JobReply {
                    content: json!({ "runs": runs.collect::<Vec<_>>() }).to_string(),
                    records: value,
                })
            }
            ToolAction::RunNow => {
                let job_id = request
                    .job_id
                    .ok_or_else(|| invalid("job_id is required"))?;
                let run = crate::engine::accept(self.shared.clone(), &job_id).await?;
                let value = serde_json::to_value(&run).expect("deliveries serialize");
                Ok(JobReply {
                    content: run_preview(&value).to_string(),
                    records: value,
                })
            }
        }
    }
}

pub(crate) fn truncate(text: &str, limit: usize) -> &str {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

pub(crate) struct ScheduleJobsFace(Arc<ScheduleJobs>);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct JobRequestWire {
    action: ToolAction,
    #[serde(default, rename = "job_id")]
    job_id: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    limit: Option<u32>,
    #[serde(default)]
    job: Option<JobPatch>,
    caller: Caller,
}

impl HostDispatch for ScheduleJobsFace {
    fn methods(&self) -> Option<Value> {
        Some(json!({ "call": "async" }))
    }

    fn invoke(&self, method: &str, args: BridgeValue) -> Reply {
        if method != "call" {
            return Err(BridgeError::value(format!(
                "unknown scheduleJobs method {method}"
            )));
        }
        let (request, cancelled) = match face_arguments::<JobRequestWire>(args, "schedule_invalid")
        {
            Ok(args) => args,
            Err(error) => return face_failure(error),
        };
        let jobs = self.0.clone();
        let interruptible = matches!(
            request.action,
            ToolAction::List | ToolAction::Get | ToolAction::History
        );
        Ok(face_call(
            &jobs.shared.clone(),
            cancelled,
            interruptible,
            async move {
                let reply = jobs
                    .call(
                        ToolRequest {
                            action: request.action,
                            job_id: request.job_id,
                            enabled: request.enabled,
                            limit: request.limit,
                            job: request.job,
                        },
                        request.caller,
                    )
                    .await?;
                Ok(json!({ "content": reply.content, "records": reply.records }))
            },
        ))
    }
}

pub(crate) fn face_arguments<T: DeserializeOwned>(
    args: BridgeValue,
    code: &'static str,
) -> Result<(T, Option<Reference>), SchedulerError> {
    let invalid = |error: String| SchedulerError::new(code, error);
    let mut args = args
        .list()
        .map_err(|error| invalid(error.to_string()))?
        .into_iter();
    let request = args
        .next()
        .ok_or_else(|| invalid("request is required".into()))?;
    let cancelled = match args.next() {
        None | Some(BridgeValue::Signal) => None,
        Some(BridgeValue::Reference(reference)) if reference.is_future() => Some(reference),
        Some(_) => return Err(invalid("expected a cancellation signal or promise".into())),
    };
    if args.next().is_some() {
        return Err(invalid("too many arguments".into()));
    }
    let request = request.json().map_err(|error| invalid(error.to_string()))?;
    Ok((
        serde_json::from_value(request).map_err(|error| invalid(error.to_string()))?,
        cancelled,
    ))
}

pub(crate) fn face_failure(error: SchedulerError) -> Reply {
    Ok(json!({"code": error.code, "message": error.message}).into())
}

pub(crate) fn face_call(
    shared: &Arc<Shared>,
    cancelled: Option<Reference>,
    interruptible: bool,
    operation: impl Future<Output = Result<serde_json::Value, SchedulerError>> + Send + 'static,
) -> BridgeValue {
    let cancel = shared.stop.child_token();
    let guard = cancel.clone().drop_guard();
    let stopped = cancel.clone();
    let shared = shared.clone();
    BridgeValue::cancellable_future(async move {
        let _guard = guard;
        let signal = async {
            match cancelled {
                Some(reference) => {
                    let _ = reference.wait_async().await;
                }
                None => std::future::pending::<()>().await,
            }
        };
        let task = async move {
            let task = shared.tasks.spawn(async move {
                if stopped.is_cancelled() {
                    return Err(SchedulerError::new("cancelled", "call cancelled before handover"));
                }
                if interruptible {
                    tokio::select! {
                        biased;
                        _ = stopped.cancelled() => Err(SchedulerError::new("cancelled", "call cancelled")),
                        result = operation => result,
                    }
                } else {
                    operation.await
                }
            });
            task.await
        };
        let mut task = std::pin::pin!(task);
        let result = tokio::select! {
            biased;
            _ = signal => {
                cancel.cancel();
                task.await
            }
            result = &mut task => result,
        };
        match result {
            Ok(Ok(reply)) => Ok(reply.into()),
            Ok(Err(error)) => face_failure(error),
            Err(error) => Err(BridgeError::value(error.to_string())),
        }
    })
}
