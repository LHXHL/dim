#![cfg(unix)]

use dim_agent_types::{PermissionPolicy, PermissionPreset};
use dim_workflow::run_archive::{
    ACTIVITY_FORMAT, ActivityKind, ActivityRecord, ActivityState, CallerRef, Failure, ReportState,
    ResultRecord, RunArchive, RunLimits, RunRecord, RunSource, RunState, ScriptSnapshot, StartedBy,
    now,
};
use dim_workflow::script_definition::source_hash;
use dim_workflow::script_engine::{
    EngineError, ProgressEvent, RunControl, RunEngine, RunObserver, RunOutcome, StageError,
    StageFuture, StageInput, StageLaunch, StageReference, StageRequest, StageRunner, StageSession,
    StarterStatus, stage_input_hash,
};
use dim_workflow::script_events::{EVENT_VERSION, EventSink, EventType, Events, WorkflowEvent};
use dim_workflow::script_owner::recover_archive;
use dim_workflow::script_report::Reports;
use dim_workflow::script_stage::SessionStages;
use rutis_bridge::session::{HostDispatch, Reply as DispatchReply, Value as RpcValue};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

const META: &str = "export const meta = {\"schema\":\"dim.workflow/script/v1\",\"name\":\"review-changes\",\"description\":\"Review\"};\n";

fn script(body: &str) -> String {
    format!("{META}{body}")
}

fn caller() -> CallerRef {
    CallerRef {
        session_id: "session-1".into(),
        branch_id: "branch-1".into(),
        call_id: "call-1".into(),
    }
}

fn create_run(
    archive: &RunArchive,
    run_id: &str,
    source: &str,
    args: &str,
    limits: Option<RunLimits>,
) -> RunRecord {
    let mut run = RunRecord::new(
        run_id,
        "review-changes",
        RunSource::Submit,
        StartedBy::Tool,
        "/workspace",
        caller(),
        ScriptSnapshot::new(source_hash(source.as_bytes())),
    );
    if let Some(limits) = limits {
        run.limits = limits;
    }
    archive.create_run(&run, source, args).unwrap();
    run
}

fn create_managed_run(archive: &RunArchive, run_id: &str, source: &str) -> RunRecord {
    let run = RunRecord::new(
        run_id,
        "review-changes",
        RunSource::Submit,
        StartedBy::Management,
        "/workspace",
        CallerRef {
            session_id: "management".into(),
            branch_id: "management".into(),
            call_id: "management".into(),
        },
        ScriptSnapshot::new(source_hash(source.as_bytes())),
    );
    archive.create_run(&run, source, "{}").unwrap();
    run
}

#[derive(Clone)]
enum Reply {
    Text(String),
    Failed(String),
}

#[derive(Default)]
struct FakeState {
    launches: Mutex<Vec<String>>,
    attached: Mutex<Vec<String>>,
    sessions: Mutex<BTreeMap<String, String>>,
    replies: Mutex<BTreeMap<String, Reply>>,
    active: Mutex<usize>,
    peak: Mutex<usize>,
    cancelled: Mutex<usize>,
    hold: Mutex<bool>,
    policies: Mutex<std::collections::VecDeque<PermissionPolicy>>,
    launch_hold: Mutex<bool>,
    launching: Mutex<usize>,
    launch_notify: Notify,
    observed: Mutex<Vec<Option<PermissionPolicy>>>,
    archive: Mutex<Option<Arc<RunArchive>>>,
    notify: Notify,
    settled: Mutex<Vec<String>>,
    deliveries: Mutex<Vec<Delivery>>,
    released: Mutex<Vec<String>>,
    priors: Mutex<Vec<bool>>,
    block_activity: Mutex<bool>,
    blocked: Mutex<Option<PathBuf>>,
    block_run: Mutex<bool>,
    blocked_run: Mutex<Option<(PathBuf, Vec<u8>)>>,
    fail_next: Mutex<usize>,
    starter: Mutex<std::collections::VecDeque<StarterStatus>>,
    starter_checks: Mutex<usize>,
}

/// What the fake runner saw when it was asked to deliver one stage input.
#[derive(Clone, Debug, PartialEq)]
struct Delivery {
    session_id: String,
    cap: Option<PermissionPolicy>,
    state: Option<ActivityState>,
    recorded_session: Option<String>,
    reserved: bool,
}

#[derive(Clone, Default)]
struct Fake {
    state: Arc<FakeState>,
}

impl Fake {
    fn reply(&self, submission: &str, reply: Reply) {
        self.state
            .replies
            .lock()
            .unwrap()
            .insert(submission.to_string(), reply);
    }

    fn register(&self, submission: &str, session_id: &str) {
        self.state
            .sessions
            .lock()
            .unwrap()
            .insert(submission.to_string(), session_id.to_string());
    }

    fn launches(&self) -> Vec<String> {
        self.state.launches.lock().unwrap().clone()
    }

    fn fail_next_launch(&self) {
        *self.state.fail_next.lock().unwrap() += 1;
    }

    /// The statuses the runner answers for successive starting-branch checks;
    /// absent: present.
    fn starter_statuses(&self, statuses: Vec<StarterStatus>) {
        let mut queue = self.state.starter.lock().unwrap();
        queue.clear();
        queue.extend(statuses);
    }

    fn starter_checks(&self) -> usize {
        *self.state.starter_checks.lock().unwrap()
    }

    fn attached(&self) -> Vec<String> {
        self.state.attached.lock().unwrap().clone()
    }

    fn peak(&self) -> usize {
        *self.state.peak.lock().unwrap()
    }

    fn cancelled(&self) -> usize {
        *self.state.cancelled.lock().unwrap()
    }

    fn hold(&self) {
        *self.state.hold.lock().unwrap() = true;
    }

    /// The effective policies created stage Sessions report back, one per
    /// launch.
    fn policies(&self, policies: [PermissionPolicy; 2]) {
        let mut queue = self.state.policies.lock().unwrap();
        queue.clear();
        queue.extend(policies);
    }

    /// Holds every launch until [`Fake::release_launch`], as a launch the
    /// Session service has not answered yet.
    fn hold_launch(&self) {
        *self.state.launch_hold.lock().unwrap() = true;
    }

    fn release_launch(&self) {
        *self.state.launch_hold.lock().unwrap() = false;
        self.state.launch_notify.notify_waiters();
    }

    async fn wait_launching(&self, count: usize) {
        for _ in 0..600 {
            if *self.state.launching.lock().unwrap() >= count {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the stage runner never reached {count} launching stages");
    }

    /// The run's recorded policy each launch read, in launch order.
    fn observed(&self) -> Vec<Option<PermissionPolicy>> {
        self.state.observed.lock().unwrap().clone()
    }

    fn launching(&self) -> usize {
        *self.state.launching.lock().unwrap()
    }

    fn watching(&self, archive: Arc<RunArchive>) {
        *self.state.archive.lock().unwrap() = Some(archive);
    }

    /// Makes the Running activity write fail by replacing its path with a
    /// directory, which the release next to the failure removes.
    fn block_activity_write(&self, archive: &Arc<RunArchive>) {
        self.watching(archive.clone());
        *self.state.block_activity.lock().unwrap() = true;
    }

    /// Makes the effective-policy write fail by replacing `run.json` with a
    /// directory until the runner releases the child.
    fn block_run_write(&self, archive: &Arc<RunArchive>) {
        self.watching(archive.clone());
        *self.state.block_run.lock().unwrap() = true;
    }

    fn deliveries(&self) -> Vec<Delivery> {
        self.state.deliveries.lock().unwrap().clone()
    }

    fn released(&self) -> Vec<String> {
        self.state.released.lock().unwrap().clone()
    }

    /// Whether each launch carried a reserved prior, in launch order.
    fn priors(&self) -> Vec<bool> {
        self.state.priors.lock().unwrap().clone()
    }

    fn settled(&self) -> Vec<String> {
        self.state.settled.lock().unwrap().clone()
    }

    async fn await_launch_hold(&self) {
        loop {
            let notified = self.state.launch_notify.notified();
            if !*self.state.launch_hold.lock().unwrap() {
                return;
            }
            notified.await;
        }
    }

    fn release(&self) {
        *self.state.hold.lock().unwrap() = false;
        self.state.notify.notify_waiters();
    }

    async fn wait_active(&self, count: usize) {
        for _ in 0..600 {
            if *self.state.active.lock().unwrap() >= count {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the stage runner never reached {count} started stages");
    }

    async fn wait_held(&self, cancel: &CancellationToken) {
        loop {
            let notified = self.state.notify.notified();
            if !*self.state.hold.lock().unwrap() {
                return;
            }
            tokio::select! {
                _ = notified => {}
                _ = cancel.cancelled() => return,
            }
        }
    }
}

impl StageRunner for Fake {
    fn launch<'a>(
        &'a self,
        request: StageRequest,
        prior: Option<StageReference>,
        _cancel: CancellationToken,
    ) -> StageFuture<'a, StageLaunch> {
        Box::pin(async move {
            *self.state.launching.lock().unwrap() += 1;
            self.await_launch_hold().await;
            if *self.state.fail_next.lock().unwrap() > 0 {
                *self.state.fail_next.lock().unwrap() -= 1;
                return StageLaunch::Failed {
                    error: StageError::failed("the first launch was refused"),
                    session: None,
                };
            }
            let mut sessions = self.state.sessions.lock().unwrap();
            if let Some(prior) = &prior
                && let Some(session_id) = &prior.session_id
            {
                let found = sessions
                    .values()
                    .any(|known| known == session_id)
                    .then(|| session_id.clone());
                let Some(session_id) = found else {
                    return StageLaunch::Absent;
                };
                self.state.attached.lock().unwrap().push(session_id.clone());
                return StageLaunch::Session {
                    session: StageSession {
                        submission_id: request.submission_id,
                        session_id,
                    },
                    policy: None,
                };
            }
            self.state
                .priors
                .lock()
                .unwrap()
                .push(prior.as_ref().is_some_and(|prior| prior.reserved));
            let session_id = format!("session-{}", sessions.len());
            sessions.insert(request.submission_id.clone(), session_id.clone());
            drop(sessions);
            self.state
                .launches
                .lock()
                .unwrap()
                .push(request.submission_id.clone());
            let recorded = self
                .state
                .archive
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|archive| archive.read_run(&request.run_id).ok())
                .and_then(|run| run.policy_cap);
            self.state.observed.lock().unwrap().push(recorded);
            if *self.state.block_activity.lock().unwrap()
                && let Some(archive) = self.state.archive.lock().unwrap().as_ref()
                && let Ok(path) =
                    archive.activity_file(&request.run_id, request.call_index, request.attempt)
            {
                let _ = std::fs::remove_file(&path);
                std::fs::create_dir(&path).unwrap();
                *self.state.blocked.lock().unwrap() = Some(path);
            }
            if *self.state.block_run.lock().unwrap()
                && let Some(archive) = self.state.archive.lock().unwrap().as_ref()
            {
                let path = archive.run_file(&request.run_id).unwrap();
                let bytes = std::fs::read(&path).unwrap();
                std::fs::remove_file(&path).unwrap();
                std::fs::create_dir(&path).unwrap();
                *self.state.blocked_run.lock().unwrap() = Some((path, bytes));
            }
            StageLaunch::Session {
                session: StageSession {
                    submission_id: request.submission_id,
                    session_id,
                },
                policy: self.state.policies.lock().unwrap().pop_front(),
            }
        })
    }

    fn deliver<'a>(
        &'a self,
        request: StageRequest,
        session: StageSession,
        cancel: CancellationToken,
    ) -> StageFuture<'a, Result<(), StageError>> {
        Box::pin(async move {
            let (cap, activity) = self
                .state
                .archive
                .lock()
                .unwrap()
                .as_ref()
                .map(|archive| {
                    let cap = archive
                        .read_run(&request.run_id)
                        .ok()
                        .and_then(|run| run.policy_cap);
                    let activity = archive
                        .read_activity(&request.run_id, request.call_index, request.attempt)
                        .ok();
                    (cap, activity)
                })
                .unwrap_or((None, None));
            self.state.deliveries.lock().unwrap().push(Delivery {
                session_id: session.session_id.clone(),
                cap,
                state: activity.as_ref().map(|activity| activity.state),
                recorded_session: activity
                    .as_ref()
                    .and_then(|activity| activity.session_id.clone()),
                reserved: activity
                    .as_ref()
                    .is_some_and(|activity| activity.launch_reserved),
            });
            if cancel.is_cancelled() {
                return Err(StageError::Cancelled);
            }
            Ok(())
        })
    }

    fn release<'a>(&'a self, session: StageSession) -> StageFuture<'a, bool> {
        Box::pin(async move {
            self.state.released.lock().unwrap().push(session.session_id);
            if let Some(path) = self.state.blocked.lock().unwrap().take() {
                let _ = std::fs::remove_dir(&path);
            }
            if let Some((path, bytes)) = self.state.blocked_run.lock().unwrap().take() {
                let _ = std::fs::remove_dir(&path);
                let _ = std::fs::write(&path, bytes);
            }
            true
        })
    }

    fn settle<'a>(
        &'a self,
        session: StageSession,
        cancel: CancellationToken,
    ) -> StageFuture<'a, Result<String, StageError>> {
        Box::pin(async move {
            self.state
                .settled
                .lock()
                .unwrap()
                .push(session.session_id.clone());
            if let Some(path) = self.state.blocked.lock().unwrap().take() {
                let _ = std::fs::remove_dir(&path);
            }
            {
                let mut active = self.state.active.lock().unwrap();
                *active += 1;
                let mut peak = self.state.peak.lock().unwrap();
                if *active > *peak {
                    *peak = *active;
                }
            }
            self.wait_held(&cancel).await;
            *self.state.active.lock().unwrap() -= 1;
            if cancel.is_cancelled() {
                *self.state.cancelled.lock().unwrap() += 1;
                return Err(StageError::Cancelled);
            }
            match self
                .state
                .replies
                .lock()
                .unwrap()
                .get(&session.submission_id)
                .cloned()
            {
                Some(Reply::Text(text)) => Ok(text),
                Some(Reply::Failed(message)) => Err(StageError::failed(message)),
                None => Ok("stage-output".to_string()),
            }
        })
    }

    fn starter<'a>(
        &'a self,
        _starter: &'a dim_app_server::SessionRef,
    ) -> StageFuture<'a, StarterStatus> {
        Box::pin(async move {
            *self.state.starter_checks.lock().unwrap() += 1;
            self.state
                .starter
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(StarterStatus::Present)
        })
    }
}

#[derive(Default)]
struct Recording {
    progress: Mutex<Vec<ProgressEvent>>,
    states: Mutex<Vec<(u32, ActivityState)>>,
    outcomes: Mutex<Vec<String>>,
    runs: Mutex<Vec<String>>,
}

impl RunObserver for Recording {
    fn terminal(&self, run: &mut RunRecord, outcome: &RunOutcome) {
        self.outcomes.lock().unwrap().push(format!("{outcome:?}"));
        run.cwd = "/amended".to_string();
    }

    fn activity(&self, activity: &ActivityRecord) {
        self.states
            .lock()
            .unwrap()
            .push((activity.call_index, activity.state));
    }

    fn progress(&self, _run_id: &str, event: &ProgressEvent) {
        self.progress.lock().unwrap().push(event.clone());
    }

    fn run_changed(&self, run: &RunRecord) {
        self.runs.lock().unwrap().push(run.state.name().to_string());
    }
}

#[tokio::test]
async fn a_script_runs_stages_and_returns_its_result() {
    let temp = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(temp.path());
    let source = script(
        "const first = await workflow.stage({ prompt: \"Review a\", label: \"review:a\", phase: \"Review\" });\n\
         workflow.log(\"reviewed a\");\n\
         workflow.phase(\"Verify\");\n\
         const second = await workflow.stage({ prompt: \"Verify b\", agent: \"reviewer\", tools: [\"zeta\", \"alpha\"] });\n\
         return { first, second };\n",
    );
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let fake = Fake::default();
    fake.reply("run-1:0:0", Reply::Text("a".to_string()));
    fake.reply("run-1:1:0", Reply::Text("b".to_string()));
    let recording = Arc::new(Recording::default());
    let engine =
        RunEngine::new(temp.path(), Arc::new(fake.clone())).with_observer(recording.clone());

    let outcome = engine
        .execute(&run.run_id, &RunControl::new())
        .await
        .unwrap();

    assert_eq!(
        outcome,
        RunOutcome::Completed {
            result: json!({"first": "a", "second": "b"})
        }
    );
    assert_eq!(fake.attached(), Vec::<String>::new());
    assert_eq!(fake.cancelled(), 0);

    let activities = archive.list_activities("run-1").unwrap();
    assert_eq!(activities.len(), 2);
    assert_eq!(activities[0].state, ActivityState::Completed);
    assert_eq!(activities[0].label.as_deref(), Some("review:a"));
    assert_eq!(activities[0].phase.as_deref(), Some("Review"));
    assert_eq!(activities[0].output.as_deref(), Some("a"));
    assert_eq!(activities[1].phase.as_deref(), Some("Verify"));
    assert_eq!(activities[1].agent.as_deref(), Some("reviewer"));
    assert_eq!(
        activities[1].input_hash,
        stage_input_hash(&StageInput {
            prompt: "Verify b".into(),
            agent: Some("reviewer".into()),
            tools: Some(vec!["zeta".into(), "alpha".into()]),
            ..StageInput::default()
        })
    );

    let stored = archive.read_run("run-1").unwrap();
    assert_eq!(stored.state, RunState::Completed);
    assert_eq!(stored.result_file.as_deref(), Some("result.json"));
    assert!(stored.ended_at.is_some());
    assert_eq!(stored.cwd, "/amended");
    assert_eq!(
        archive.read_result("run-1").unwrap().value,
        json!({"first": "a", "second": "b"})
    );

    assert_eq!(
        *recording.states.lock().unwrap(),
        vec![
            (0, ActivityState::Queued),
            (0, ActivityState::Running),
            (0, ActivityState::Completed),
            (1, ActivityState::Queued),
            (1, ActivityState::Running),
            (1, ActivityState::Completed),
        ]
    );
    assert_eq!(
        recording.progress.lock().unwrap().clone(),
        vec![
            ProgressEvent::Log("reviewed a".into()),
            ProgressEvent::Phase("Verify".into())
        ]
    );
    assert_eq!(recording.outcomes.lock().unwrap().len(), 1);

    assert!(matches!(
        engine.execute(&run.run_id, &RunControl::new()).await,
        Err(EngineError::RunNotActive {
            state: RunState::Completed
        })
    ));
}

/// Records what was announced and, for each announcement, the state the
/// archive already held when the sink saw it.
#[derive(Default)]
struct Announced {
    product: PathBuf,
    events: Mutex<Vec<WorkflowEvent>>,
    at_emit: Mutex<Vec<(EventType, String)>>,
}

impl Announced {
    fn new(product: &Path) -> Self {
        Self {
            product: product.to_path_buf(),
            ..Self::default()
        }
    }

    fn events(&self) -> Vec<WorkflowEvent> {
        self.events.lock().unwrap().clone()
    }

    fn at_emit(&self) -> Vec<(EventType, String)> {
        self.at_emit.lock().unwrap().clone()
    }
}

impl EventSink for Announced {
    fn emit(&self, session_id: &str, event: &WorkflowEvent) {
        assert_eq!(
            session_id, "session-1",
            "an event goes to the Session that started the run"
        );
        let archive = RunArchive::new(&self.product);
        let stored = match event.kind {
            EventType::ActivityChanged => archive
                .read_activity(
                    &event.run_id,
                    event.call_index.expect("an activity event names its call"),
                    event.attempt.expect("an activity event names its attempt"),
                )
                .ok()
                .map(|activity| activity.state.name().to_string()),
            EventType::RunChanged => archive
                .read_run(&event.run_id)
                .ok()
                .map(|run| run.state.name().to_string()),
            _ => None,
        };
        if let Some(stored) = stored {
            self.at_emit.lock().unwrap().push((event.kind, stored));
        }
        self.events.lock().unwrap().push(event.clone());
    }
}

#[tokio::test]
async fn every_change_is_announced_after_the_archive_holds_it() {
    let temp = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(temp.path());
    let source = script(
        "await workflow.stage({ prompt: \"Review a\", label: \"review:a\" });\n\
         workflow.log(\"reviewed a\");\n\
         return { ok: true };\n",
    );
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let announced = Arc::new(Announced::new(temp.path()));
    let events = Arc::new(Events::new(announced.clone()));
    events.track(&run);
    let engine =
        RunEngine::new(temp.path(), Arc::new(Fake::default())).with_observer(events.clone());

    engine
        .execute(&run.run_id, &RunControl::new())
        .await
        .unwrap();

    let announced_events = announced.events();
    assert_eq!(
        announced_events
            .iter()
            .map(|event| event.kind)
            .collect::<Vec<_>>(),
        vec![
            EventType::ActivityChanged,
            EventType::ActivityChanged,
            EventType::ActivityChanged,
            EventType::ProgressLog,
            EventType::RunChanged,
        ]
    );
    assert_eq!(
        announced_events
            .iter()
            .map(|event| event.sequence)
            .collect::<Vec<_>>(),
        vec![1, 2, 3, 4, 5]
    );
    assert!(
        announced_events
            .iter()
            .all(|event| event.version == EVENT_VERSION)
    );
    assert!(announced_events.iter().all(|event| event.run_id == "run-1"));
    assert_eq!(announced_events[0].state, "queued");
    assert_eq!(announced_events[1].state, "running");
    assert_eq!(announced_events[2].state, "completed");
    assert_eq!(announced_events[2].preview.as_deref(), Some("review:a"));
    assert_eq!(announced_events[3].preview.as_deref(), Some("reviewed a"));
    assert_eq!(announced_events[4].state, "completed");

    assert_eq!(
        announced.at_emit(),
        vec![
            (EventType::ActivityChanged, "queued".into()),
            (EventType::ActivityChanged, "running".into()),
            (EventType::ActivityChanged, "completed".into()),
            (EventType::RunChanged, "completed".into()),
        ],
        "an announced state is the state the archive already holds"
    );
    assert_eq!(events.sequence("run-1"), 5);
    assert_eq!(
        events.sequence("run-2"),
        0,
        "a run without events answers 0"
    );
}

#[tokio::test]
async fn the_first_stage_policy_is_recorded_and_later_stages_never_replace_it() {
    let temp = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(temp.path());
    let source = script(
        "await workflow.stage({ prompt: \"Review a\" });\n\
         await workflow.stage({ prompt: \"Review b\" });\n\
         return { ok: true };\n",
    );
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let fake = Fake::default();
    let first = PermissionPolicy {
        preset: PermissionPreset::FullAccess,
        ..PermissionPolicy::default()
    };
    let second = PermissionPolicy {
        preset: PermissionPreset::ReadOnly,
        ..PermissionPolicy::default()
    };
    fake.policies([first.clone(), second]);

    RunEngine::new(temp.path(), Arc::new(fake.clone()))
        .execute(&run.run_id, &RunControl::new())
        .await
        .unwrap();

    let stored = archive.read_run("run-1").unwrap();
    assert_eq!(stored.state, RunState::Completed);
    assert_eq!(fake.launches().len(), 2);
    assert_eq!(
        stored.policy_cap,
        Some(first),
        "the first launch's effective policy caps every later stage"
    );
}

#[tokio::test]
async fn the_first_launch_is_admitted_alone_so_siblings_carry_its_policy() {
    let temp = tempfile::tempdir().unwrap();
    let archive = Arc::new(RunArchive::new(temp.path()));
    let source = script(
        "const [a, b] = await Promise.all([\n\
           workflow.stage({ prompt: \"Review a\" }),\n\
           workflow.stage({ prompt: \"Review b\" })\n\
         ]);\n\
         return { a, b };\n",
    );
    let _run = create_run(&archive, "run-1", &source, "{}", None);
    let fake = Fake::default();
    fake.watching(archive.clone());
    let first = PermissionPolicy {
        preset: PermissionPreset::FullAccess,
        ..PermissionPolicy::default()
    };
    let second = PermissionPolicy {
        preset: PermissionPreset::ReadOnly,
        ..PermissionPolicy::default()
    };
    fake.policies([first.clone(), second]);
    fake.hold_launch();

    let engine = RunEngine::new(temp.path(), Arc::new(fake.clone()));
    let executing = tokio::spawn(async move { engine.execute("run-1", &RunControl::new()).await });
    fake.wait_launching(1).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        fake.launching(),
        1,
        "the sibling waits for the first launch acknowledgement"
    );
    assert!(
        fake.launches().is_empty(),
        "no sibling reaches the stage runner before the first policy is recorded"
    );
    fake.release_launch();
    executing.await.unwrap().unwrap();

    assert_eq!(
        fake.observed(),
        vec![None, Some(first.clone())],
        "the recorded policy caps every later launch"
    );
    assert_eq!(
        archive.read_run("run-1").unwrap().policy_cap,
        Some(first),
        "the first effective policy is the recorded cap"
    );
}

#[tokio::test]
async fn a_failed_first_launch_does_not_release_siblings_without_a_policy() {
    let temp = tempfile::tempdir().unwrap();
    let archive = Arc::new(RunArchive::new(temp.path()));
    let source = script(
        "try { await workflow.stage({ prompt: \"first\" }); } catch (error) {}\n\
         await workflow.stage({ prompt: \"second\" });\n\
         await workflow.stage({ prompt: \"third\" });\n\
         return {};\n",
    );
    let _run = create_run(&archive, "run-1", &source, "{}", None);
    let fake = Fake::default();
    fake.watching(archive.clone());
    let first = PermissionPolicy {
        preset: PermissionPreset::FullAccess,
        ..PermissionPolicy::default()
    };
    let second = PermissionPolicy {
        preset: PermissionPreset::ReadOnly,
        ..PermissionPolicy::default()
    };
    fake.fail_next_launch();
    fake.policies([first.clone(), second]);

    RunEngine::new(temp.path(), Arc::new(fake.clone()))
        .execute("run-1", &RunControl::new())
        .await
        .unwrap();

    assert_eq!(
        archive.read_run("run-1").unwrap().policy_cap,
        Some(first.clone()),
        "the first successful launch records the cap"
    );
    assert_eq!(
        fake.observed(),
        vec![None, Some(first)],
        "the stage after the successful launch carries the recorded cap"
    );
}

/// A queued record of the first stage, as a crash between its launch and its
/// running write leaves it.
fn queued_activity(prompt: &str, reserved: bool) -> ActivityRecord {
    ActivityRecord {
        format: ACTIVITY_FORMAT.to_string(),
        run_id: "run-1".into(),
        call_index: 0,
        attempt: 0,
        kind: ActivityKind::Stage,
        label: None,
        phase: None,
        agent: None,
        model: None,
        tools: None,
        skills: None,
        input_hash: stage_input_hash(&StageInput {
            prompt: prompt.into(),
            ..StageInput::default()
        }),
        state: ActivityState::Queued,
        session_id: None,
        submission_id: "run-1:0:0".into(),
        launch_reserved: reserved,
        input_event_id: None,
        output: None,
        error: None,
        created_at: now(),
        updated_at: now(),
    }
}

#[tokio::test]
async fn the_first_launch_records_its_cap_and_identity_before_the_input() {
    let temp = tempfile::tempdir().unwrap();
    let archive = Arc::new(RunArchive::new(temp.path()));
    let source = script(
        "const [a, b] = await Promise.all([\n\
           workflow.stage({ prompt: \"Review a\" }),\n\
           workflow.stage({ prompt: \"Review b\" })\n\
         ]);\n\
         return { a, b };\n",
    );
    let _run = create_run(&archive, "run-1", &source, "{}", None);
    let fake = Fake::default();
    fake.watching(archive.clone());
    let first = PermissionPolicy {
        preset: PermissionPreset::FullAccess,
        ..PermissionPolicy::default()
    };
    let second = PermissionPolicy {
        preset: PermissionPreset::ReadOnly,
        ..PermissionPolicy::default()
    };
    fake.policies([first.clone(), second]);
    fake.hold_launch();

    let engine = RunEngine::new(temp.path(), Arc::new(fake.clone()));
    let executing = tokio::spawn(async move { engine.execute("run-1", &RunControl::new()).await });
    fake.wait_launching(1).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        fake.launching(),
        1,
        "the sibling waits for the first launch acknowledgement"
    );
    assert!(
        fake.deliveries().is_empty(),
        "no input is handed over before the cap and the identity are recorded"
    );
    fake.release_launch();
    executing.await.unwrap().unwrap();

    let deliveries = fake.deliveries();
    assert_eq!(deliveries.len(), 2);
    assert_eq!(
        deliveries[0].cap,
        Some(first.clone()),
        "the first child's cap is in the run record when its input arrives"
    );
    assert_eq!(deliveries[0].state, Some(ActivityState::Running));
    assert_eq!(deliveries[0].recorded_session.as_deref(), Some("session-0"));
    assert!(deliveries[0].reserved, "the first launch was reserved");
    assert_eq!(
        deliveries[1].cap,
        Some(first),
        "the sibling runs under the recorded cap"
    );
    assert!(!deliveries[1].reserved);
}

#[tokio::test]
async fn a_pause_accepted_before_the_first_launch_answers_delivers_and_resumes() {
    let temp = tempfile::tempdir().unwrap();
    let archive = Arc::new(RunArchive::new(temp.path()));
    let source = script("return await workflow.stage({ prompt: \"first\" });\n");
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let fake = Fake::default();
    let cap = PermissionPolicy {
        preset: PermissionPreset::FullAccess,
        ..PermissionPolicy::default()
    };
    fake.policies([cap.clone(), cap.clone()]);
    fake.hold_launch();
    let engine = Arc::new(RunEngine::new(temp.path(), Arc::new(fake.clone())));
    let control = RunControl::new();
    let task = {
        let engine = engine.clone();
        let control = control.clone();
        let run_id = run.run_id.clone();
        tokio::spawn(async move { engine.execute(&run_id, &control).await })
    };
    fake.wait_launching(1).await;

    control.pause();
    let mut paused = archive.read_run("run-1").unwrap();
    paused.state = RunState::Paused;
    paused.updated_at = now();
    archive.write_run(&paused).unwrap();
    fake.release_launch();

    let outcome = tokio::time::timeout(Duration::from_secs(30), task)
        .await
        .expect("the held launch answers")
        .unwrap()
        .unwrap();
    assert_eq!(outcome, RunOutcome::Paused);
    let stored = archive.read_run("run-1").unwrap();
    assert_eq!(
        stored.state,
        RunState::Paused,
        "the accepted pause is not turned into a completion or a failure"
    );
    assert_eq!(
        stored.policy_cap,
        Some(cap),
        "the cap the launch answered is durable even when Pause won the race"
    );
    let deliveries = fake.deliveries();
    assert_eq!(
        deliveries.len(),
        1,
        "the admitted stage receives its input and drains before the pause settles"
    );
    assert_eq!(deliveries[0].session_id, "session-0");
    let activity = archive.read_activity("run-1", 0, 0).unwrap();
    assert_eq!(activity.state, ActivityState::Completed);
    assert_eq!(activity.session_id.as_deref(), Some("session-0"));

    control.resume();
    let outcome = engine.execute("run-1", &control).await.unwrap();
    assert_eq!(
        outcome,
        RunOutcome::Completed {
            result: json!("stage-output")
        },
        "resume reuses the completed stage instead of throwing stage_cancelled"
    );
}

#[tokio::test]
async fn a_failed_cap_write_releases_its_child_without_delivering_its_input() {
    let temp = tempfile::tempdir().unwrap();
    let archive = Arc::new(RunArchive::new(temp.path()));
    let source = script(
        "try {\n\
           await workflow.stage({ prompt: \"first\" });\n\
           return { code: null };\n\
         } catch (error) {\n\
           return { code: error.code };\n\
         }\n",
    );
    let _run = create_run(&archive, "run-1", &source, "{}", None);
    let fake = Fake::default();
    let cap = PermissionPolicy {
        preset: PermissionPreset::FullAccess,
        ..PermissionPolicy::default()
    };
    fake.policies([cap.clone(), cap]);
    fake.block_run_write(&archive);
    let engine = RunEngine::new(temp.path(), Arc::new(fake.clone()));

    let outcome = engine.execute("run-1", &RunControl::new()).await.unwrap();

    assert_eq!(
        outcome,
        RunOutcome::Failed {
            code: "storage_error".into(),
            message: "a workflow record could not be written".into()
        }
    );
    assert!(
        fake.deliveries().is_empty(),
        "a child whose cap cannot be recorded is not given its input"
    );
    assert_eq!(fake.released(), vec!["session-0".to_string()]);
    assert_eq!(
        archive.read_run("run-1").unwrap().policy_cap,
        None,
        "a cap whose write failed is not recorded"
    );
    let activity = archive.read_activity("run-1", 0, 0).unwrap();
    assert_eq!(activity.state, ActivityState::Cancelled);
    assert_eq!(activity.session_id.as_deref(), Some("session-0"));
}

#[tokio::test]
async fn a_reserved_queued_launch_repeats_its_original_shape() {
    let temp = tempfile::tempdir().unwrap();
    let archive = Arc::new(RunArchive::new(temp.path()));
    let source = script("return await workflow.stage({ prompt: \"first\" });\n");
    let cap = PermissionPolicy {
        preset: PermissionPreset::FullAccess,
        ..PermissionPolicy::default()
    };
    let mut run = create_run(&archive, "run-1", &source, "{}", None);
    run.policy_cap = Some(cap.clone());
    archive.write_run(&run).unwrap();
    archive
        .write_activity(&queued_activity("first", true))
        .unwrap();
    let fake = Fake::default();
    fake.watching(archive.clone());
    let engine = RunEngine::new(temp.path(), Arc::new(fake.clone()));

    let outcome = engine
        .execute(&run.run_id, &RunControl::new())
        .await
        .unwrap();

    assert_eq!(
        outcome,
        RunOutcome::Completed {
            result: json!("stage-output")
        }
    );
    assert_eq!(
        fake.priors(),
        vec![true],
        "a reserved launch repeats its original request shape"
    );
    let deliveries = fake.deliveries();
    assert_eq!(deliveries.len(), 1);
    assert!(deliveries[0].reserved);
    assert_eq!(deliveries[0].cap, Some(cap.clone()));
    assert_eq!(
        archive.read_run("run-1").unwrap().policy_cap,
        Some(cap),
        "the recorded cap is kept"
    );
}

#[tokio::test]
async fn a_queued_stage_without_a_reservation_uses_the_recorded_cap() {
    let temp = tempfile::tempdir().unwrap();
    let archive = Arc::new(RunArchive::new(temp.path()));
    let source = script("return await workflow.stage({ prompt: \"first\" });\n");
    let cap = PermissionPolicy {
        preset: PermissionPreset::FullAccess,
        ..PermissionPolicy::default()
    };
    let mut run = create_run(&archive, "run-1", &source, "{}", None);
    run.policy_cap = Some(cap.clone());
    archive.write_run(&run).unwrap();
    archive
        .write_activity(&queued_activity("first", false))
        .unwrap();
    let fake = Fake::default();
    fake.watching(archive.clone());
    let engine = RunEngine::new(temp.path(), Arc::new(fake.clone()));

    let outcome = engine
        .execute(&run.run_id, &RunControl::new())
        .await
        .unwrap();

    assert_eq!(
        outcome,
        RunOutcome::Completed {
            result: json!("stage-output")
        }
    );
    assert_eq!(fake.priors(), vec![false]);
    assert_eq!(
        fake.observed(),
        vec![Some(cap)],
        "a queued stage admitted for the first time reads the recorded cap"
    );
    let deliveries = fake.deliveries();
    assert_eq!(deliveries.len(), 1);
    assert!(!deliveries[0].reserved);
}

#[tokio::test]
async fn a_lost_delivery_is_reconciled_by_attaching_on_resume() {
    let temp = tempfile::tempdir().unwrap();
    let archive = Arc::new(RunArchive::new(temp.path()));
    let source = script("return { first: await workflow.stage({ prompt: \"first\" }) };\n");
    let cap = PermissionPolicy {
        preset: PermissionPreset::FullAccess,
        ..PermissionPolicy::default()
    };
    let mut run = create_run(&archive, "run-1", &source, "{}", None);
    run.policy_cap = Some(cap.clone());
    archive.write_run(&run).unwrap();
    let mut lost = queued_activity("first", false);
    lost.state = ActivityState::Lost;
    lost.session_id = Some("session-known".into());
    lost.error = Some(Failure {
        code: "stage_lost".into(),
        message: "the stage result is unknown".into(),
    });
    archive.write_activity(&lost).unwrap();
    let fake = Fake::default();
    fake.watching(archive.clone());
    fake.register("run-1:0:0", "session-known");
    fake.reply("run-1:0:0", Reply::Text("recorded".to_string()));
    let engine = RunEngine::new(temp.path(), Arc::new(fake.clone()));

    let outcome = engine
        .execute(&run.run_id, &RunControl::new())
        .await
        .unwrap();

    assert_eq!(
        outcome,
        RunOutcome::Completed {
            result: json!({"first": "recorded"})
        }
    );
    assert_eq!(fake.launches(), Vec::<String>::new());
    assert_eq!(fake.attached(), vec!["session-known".to_string()]);
    assert_eq!(fake.deliveries().len(), 1);
    assert_eq!(
        archive.read_run("run-1").unwrap().policy_cap,
        Some(cap),
        "the replay keeps the recorded cap instead of re-adjudicating it"
    );
    let settled = archive.read_activity("run-1", 0, 0).unwrap();
    assert_eq!(settled.state, ActivityState::Completed);
    assert_eq!(settled.output.as_deref(), Some("recorded"));
}

#[tokio::test]
async fn an_uncertain_delivery_is_recorded_as_lost_with_its_child() {
    let temp = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(temp.path());
    let source = script(
        "try {\n\
           await workflow.stage({ prompt: \"first\" });\n\
           return { code: null };\n\
         } catch (error) {\n\
           return { code: error.code };\n\
         }\n",
    );
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let runner = Arc::new(UncertainDelivery {
        session: StageSession {
            submission_id: "run-1:0:0".into(),
            session_id: "stage-1".into(),
        },
    });
    let engine = RunEngine::new(temp.path(), runner);

    let outcome = engine
        .execute(&run.run_id, &RunControl::new())
        .await
        .unwrap();

    assert_eq!(
        outcome,
        RunOutcome::Completed {
            result: json!({"code": "stage_lost"})
        }
    );
    let activity = archive.read_activity("run-1", 0, 0).unwrap();
    assert_eq!(activity.state, ActivityState::Lost);
    assert_eq!(activity.session_id.as_deref(), Some("stage-1"));
    assert_eq!(activity.error.unwrap().code, "stage_lost");
}

/// A runner whose child is created and whose input cannot be confirmed.
struct UncertainDelivery {
    session: StageSession,
}

impl StageRunner for UncertainDelivery {
    fn launch<'a>(
        &'a self,
        _request: StageRequest,
        _prior: Option<StageReference>,
        _cancel: CancellationToken,
    ) -> StageFuture<'a, StageLaunch> {
        Box::pin(async move {
            StageLaunch::Session {
                session: self.session.clone(),
                policy: None,
            }
        })
    }

    fn deliver<'a>(
        &'a self,
        _request: StageRequest,
        _session: StageSession,
        _cancel: CancellationToken,
    ) -> StageFuture<'a, Result<(), StageError>> {
        Box::pin(async { Err(StageError::Lost) })
    }

    fn settle<'a>(
        &'a self,
        _session: StageSession,
        _cancel: CancellationToken,
    ) -> StageFuture<'a, Result<String, StageError>> {
        Box::pin(async { panic!("an uncertain delivery is not settled") })
    }
}

#[tokio::test]
async fn a_failed_stage_reaches_the_script_as_a_coded_error() {
    let temp = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(temp.path());
    let source = script(
        "try {\n\
           await workflow.stage({ prompt: \"boom\" });\n\
           return { failed: false };\n\
         } catch (error) {\n\
           return { failed: true, code: error.code, message: error.message };\n\
         }\n",
    );
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let fake = Fake::default();
    fake.reply("run-1:0:0", Reply::Failed("the model refused".to_string()));
    let engine = RunEngine::new(temp.path(), Arc::new(fake));

    let outcome = engine
        .execute(&run.run_id, &RunControl::new())
        .await
        .unwrap();

    assert_eq!(
        outcome,
        RunOutcome::Completed {
            result: json!({
                "failed": true,
                "code": "stage_failed",
                "message": "the model refused"
            })
        }
    );
    let activity = archive.read_activity("run-1", 0, 0).unwrap();
    assert_eq!(activity.state, ActivityState::Failed);
    assert_eq!(activity.error.unwrap().code, "stage_failed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cpu_bound_script_is_interrupted_by_pause() {
    let temp = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(temp.path());
    let source = script(
        "let spins = 0;\n\
         while (true) { spins += 1; }\n\
         return { spins };\n",
    );
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let engine = Arc::new(RunEngine::new(temp.path(), Arc::new(Fake::default())));
    let control = RunControl::new();
    let task = {
        let engine = engine.clone();
        let control = control.clone();
        let run_id = run.run_id.clone();
        tokio::spawn(async move { engine.execute(&run_id, &control).await })
    };

    tokio::time::sleep(Duration::from_millis(50)).await;
    control.pause();
    let outcome = tokio::time::timeout(Duration::from_secs(30), task)
        .await
        .expect("the script runtime interrupts a spinning script")
        .unwrap()
        .unwrap();

    assert_eq!(outcome, RunOutcome::Paused);
    assert_eq!(archive.read_run("run-1").unwrap().state, RunState::Paused);
}

#[tokio::test]
async fn the_run_deadline_is_enforced() {
    let temp = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(temp.path());
    let source = script(
        "const first = await workflow.stage({ prompt: \"first\" });\n\
         return { first };\n",
    );
    let limits = RunLimits {
        max_run_ms: 300,
        ..RunLimits::default()
    };
    let run = create_run(&archive, "run-1", &source, "{}", Some(limits));
    let fake = Fake::default();
    fake.hold();
    let engine = RunEngine::new(temp.path(), Arc::new(fake));

    let outcome = engine
        .execute(&run.run_id, &RunControl::new())
        .await
        .unwrap();

    assert_eq!(
        outcome,
        RunOutcome::Failed {
            code: "script_timeout".into(),
            message: "the run exceeded its time limit".into()
        }
    );
    let stored = archive.read_run("run-1").unwrap();
    assert_eq!(stored.state, RunState::Failed);
    assert_eq!(stored.error.unwrap().code, "script_timeout");
}

#[tokio::test]
async fn the_stage_deadline_cancels_the_stage() {
    let temp = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(temp.path());
    let source = script(
        "try {\n\
           await workflow.stage({ prompt: \"first\" });\n\
           return { code: null };\n\
         } catch (error) {\n\
           return { code: error.code };\n\
         }\n",
    );
    let limits = RunLimits {
        max_stage_ms: 50,
        ..RunLimits::default()
    };
    let run = create_run(&archive, "run-1", &source, "{}", Some(limits));
    let fake = Fake::default();
    fake.hold();
    let engine = Arc::new(RunEngine::new(temp.path(), Arc::new(fake.clone())));
    let task = {
        let engine = engine.clone();
        let run_id = run.run_id.clone();
        tokio::spawn(async move { engine.execute(&run_id, &RunControl::new()).await })
    };

    fake.wait_active(1).await;
    let outcome = tokio::time::timeout(Duration::from_secs(30), task)
        .await
        .expect("the stage deadline settles the stage")
        .unwrap()
        .unwrap();

    assert_eq!(
        outcome,
        RunOutcome::Completed {
            result: json!({"code": "limit_exceeded"})
        }
    );
    assert_eq!(fake.cancelled(), 1);
    let activity = archive.read_activity("run-1", 0, 0).unwrap();
    assert_eq!(activity.state, ActivityState::Failed);
    assert_eq!(activity.error.unwrap().code, "limit_exceeded");
}

#[tokio::test]
async fn a_paused_run_resumes_by_replaying_recorded_stages() {
    let temp = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(temp.path());
    let source = script(
        "const [first, second] = await Promise.all([\n\
           workflow.stage({ prompt: \"first\" }),\n\
           workflow.stage({ prompt: \"second\" })\n\
         ]);\n\
         const third = await workflow.stage({ prompt: \"third\" });\n\
         return { first, second, third };\n",
    );
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let fake = Fake::default();
    fake.reply("run-1:0:0", Reply::Text("one".to_string()));
    fake.reply("run-1:1:0", Reply::Text("two".to_string()));
    fake.reply("run-1:2:0", Reply::Text("three".to_string()));
    fake.hold();
    let engine = Arc::new(RunEngine::new(temp.path(), Arc::new(fake.clone())));
    let control = RunControl::new();
    let task = {
        let engine = engine.clone();
        let control = control.clone();
        let run_id = run.run_id.clone();
        tokio::spawn(async move { engine.execute(&run_id, &control).await })
    };

    fake.wait_active(2).await;
    control.pause();
    fake.release();
    let outcome = task.await.unwrap().unwrap();

    assert_eq!(outcome, RunOutcome::Paused);
    assert_eq!(archive.read_run("run-1").unwrap().state, RunState::Paused);
    assert_eq!(fake.launches().len(), 2);
    assert_eq!(
        archive
            .read_activity("run-1", 0, 0)
            .unwrap()
            .output
            .as_deref(),
        Some("one")
    );
    assert_eq!(
        archive
            .read_activity("run-1", 1, 0)
            .unwrap()
            .output
            .as_deref(),
        Some("two")
    );

    control.resume();
    let outcome = engine.execute(&run.run_id, &control).await.unwrap();

    assert_eq!(
        outcome,
        RunOutcome::Completed {
            result: json!({"first": "one", "second": "two", "third": "three"})
        }
    );
    assert_eq!(
        fake.launches(),
        vec![
            "run-1:0:0".to_string(),
            "run-1:1:0".to_string(),
            "run-1:2:0".to_string()
        ]
    );
    assert_eq!(
        archive.read_run("run-1").unwrap().state,
        RunState::Completed
    );
}

#[tokio::test]
async fn a_stopped_run_cancels_its_stages_and_settles() {
    let temp = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(temp.path());
    let source = script(
        "const first = await workflow.stage({ prompt: \"hang\" });\n\
         return { first };\n",
    );
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let fake = Fake::default();
    fake.hold();
    let engine = Arc::new(RunEngine::new(temp.path(), Arc::new(fake.clone())));
    let control = RunControl::new();
    let task = {
        let engine = engine.clone();
        let control = control.clone();
        let run_id = run.run_id.clone();
        tokio::spawn(async move { engine.execute(&run_id, &control).await })
    };

    fake.wait_active(1).await;
    control.stop();
    let outcome = task.await.unwrap().unwrap();

    assert_eq!(outcome, RunOutcome::Stopped);
    assert_eq!(fake.cancelled(), 1);
    let stored = archive.read_run("run-1").unwrap();
    assert_eq!(stored.state, RunState::Stopped);
    assert!(stored.ended_at.is_some());
    assert!(stored.result_file.is_none());
    let activity = archive.read_activity("run-1", 0, 0).unwrap();
    assert_eq!(activity.state, ActivityState::Cancelled);
    assert_eq!(activity.error.unwrap().code, "stage_cancelled");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_accepted_while_a_paused_attempt_drains_settles_as_stopped() {
    let temp = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(temp.path());
    let source = script(
        "const first = await workflow.stage({ prompt: \"hang\" });\n\
         return { first };\n",
    );
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let fake = Fake::default();
    fake.hold();
    let recording = Arc::new(Recording::default());
    let engine = Arc::new(
        RunEngine::new(temp.path(), Arc::new(fake.clone())).with_observer(recording.clone()),
    );
    let control = RunControl::new();
    let task = {
        let engine = engine.clone();
        let control = control.clone();
        let run_id = run.run_id.clone();
        tokio::spawn(async move { engine.execute(&run_id, &control).await })
    };

    fake.wait_active(1).await;
    control.pause();
    tokio::time::sleep(Duration::from_millis(100)).await;
    control.stop();
    fake.release();
    let outcome = task.await.unwrap().unwrap();

    assert_eq!(outcome, RunOutcome::Stopped);
    assert_eq!(archive.read_run("run-1").unwrap().state, RunState::Stopped);
    assert_eq!(
        recording.runs.lock().unwrap().as_slice(),
        ["stopped"],
        "the announced outcome is the recorded one"
    );
}

#[tokio::test]
async fn a_failed_reservation_write_still_releases_its_child() {
    let temp = tempfile::tempdir().unwrap();
    let archive = Arc::new(RunArchive::new(temp.path()));
    let source = script(
        "try {\n\
           await workflow.stage({ prompt: \"first\" });\n\
           return { code: null };\n\
         } catch (error) {\n\
           return { code: error.code };\n\
         }\n",
    );
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let fake = Fake::default();
    fake.block_activity_write(&archive);
    let engine = RunEngine::new(temp.path(), Arc::new(fake.clone()));

    let outcome = engine
        .execute(&run.run_id, &RunControl::new())
        .await
        .unwrap();

    assert_eq!(
        outcome,
        RunOutcome::Failed {
            code: "storage_error".into(),
            message: "a workflow record could not be written".into()
        }
    );
    assert_eq!(fake.released(), vec!["session-0".to_string()]);
    assert!(
        fake.deliveries().is_empty(),
        "a child whose launch cannot be recorded is not given its input"
    );
    assert!(fake.settled().is_empty());
    let activity = archive.read_activity("run-1", 0, 0).unwrap();
    assert_eq!(activity.state, ActivityState::Cancelled);
    assert_eq!(activity.session_id.as_deref(), Some("session-0"));
}

/// A runner whose launch fails after it created the child.
struct LostLaunch {
    session: StageSession,
}

impl StageRunner for LostLaunch {
    fn launch<'a>(
        &'a self,
        _request: StageRequest,
        _prior: Option<StageReference>,
        _cancel: CancellationToken,
    ) -> StageFuture<'a, StageLaunch> {
        Box::pin(async move {
            StageLaunch::Failed {
                error: StageError::Lost,
                session: Some(self.session.clone()),
            }
        })
    }

    fn deliver<'a>(
        &'a self,
        _request: StageRequest,
        _session: StageSession,
        _cancel: CancellationToken,
    ) -> StageFuture<'a, Result<(), StageError>> {
        Box::pin(async { panic!("a failed launch delivers no input") })
    }

    fn settle<'a>(
        &'a self,
        _session: StageSession,
        _cancel: CancellationToken,
    ) -> StageFuture<'a, Result<String, StageError>> {
        Box::pin(async { panic!("a failed launch is not settled") })
    }
}

#[tokio::test]
async fn a_failed_launch_keeps_the_child_it_created() {
    let temp = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(temp.path());
    let source = script(
        "try {\n\
           await workflow.stage({ prompt: \"first\" });\n\
           return { code: null };\n\
         } catch (error) {\n\
           return { code: error.code };\n\
         }\n",
    );
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let runner = Arc::new(LostLaunch {
        session: StageSession {
            submission_id: "run-1:0:0".into(),
            session_id: "stage-1".into(),
        },
    });
    let engine = RunEngine::new(temp.path(), runner);

    let outcome = engine
        .execute(&run.run_id, &RunControl::new())
        .await
        .unwrap();

    assert_eq!(
        outcome,
        RunOutcome::Completed {
            result: json!({"code": "stage_lost"})
        }
    );
    let activity = archive.read_activity("run-1", 0, 0).unwrap();
    assert_eq!(activity.state, ActivityState::Lost);
    assert_eq!(activity.session_id.as_deref(), Some("stage-1"));
}

#[tokio::test]
async fn concurrent_stages_stay_within_the_concurrency_limit() {
    let temp = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(temp.path());
    let source = script(
        "const results = await Promise.all(\n\
           Array.from({ length: 12 }, (_, index) => workflow.stage({ prompt: \"stage \" + index }))\n\
         );\n\
         return { count: results.length };\n",
    );
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let fake = Fake::default();
    fake.hold();
    let engine = Arc::new(RunEngine::new(temp.path(), Arc::new(fake.clone())));
    let task = {
        let engine = engine.clone();
        let run_id = run.run_id.clone();
        tokio::spawn(async move { engine.execute(&run_id, &RunControl::new()).await })
    };

    fake.wait_active(8).await;
    assert_eq!(fake.launches().len(), 8);
    fake.release();
    let outcome = task.await.unwrap().unwrap();

    assert_eq!(
        outcome,
        RunOutcome::Completed {
            result: json!({"count": 12})
        }
    );
    assert_eq!(fake.peak(), 8);
    assert_eq!(fake.launches().len(), 12);
    assert_eq!(archive.list_activities("run-1").unwrap().len(), 12);
}

#[tokio::test]
async fn the_activity_limit_is_enforced() {
    let temp = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(temp.path());
    let source = script(
        "let ok = 0;\n\
         let code = null;\n\
         for (let index = 0; index < 6; index += 1) {\n\
           try {\n\
             await workflow.stage({ prompt: \"stage \" + index });\n\
             ok += 1;\n\
           } catch (error) {\n\
             code = error.code;\n\
           }\n\
         }\n\
         return { ok, code };\n",
    );
    let limits = RunLimits {
        max_activities: 4,
        ..RunLimits::default()
    };
    let run = create_run(&archive, "run-1", &source, "{}", Some(limits));
    let engine = RunEngine::new(temp.path(), Arc::new(Fake::default()));

    let outcome = engine
        .execute(&run.run_id, &RunControl::new())
        .await
        .unwrap();

    assert_eq!(
        outcome,
        RunOutcome::Completed {
            result: json!({"ok": 4, "code": "limit_exceeded"})
        }
    );
    assert_eq!(archive.list_activities("run-1").unwrap().len(), 4);
}

#[tokio::test]
async fn a_changed_input_stops_reuse_from_that_call() {
    let temp = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(temp.path());
    let source = script(
        "const first = await workflow.stage({ prompt: \"first\" });\n\
         const second = await workflow.stage({ prompt: \"second\" });\n\
         return { first, second };\n",
    );
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let stale = ActivityRecord {
        format: ACTIVITY_FORMAT.to_string(),
        run_id: "run-1".into(),
        call_index: 0,
        attempt: 0,
        kind: ActivityKind::Stage,
        label: None,
        phase: None,
        agent: None,
        model: None,
        tools: None,
        skills: None,
        input_hash: stage_input_hash(&StageInput {
            prompt: "an older prompt".into(),
            ..StageInput::default()
        }),
        state: ActivityState::Completed,
        session_id: Some("session-old".into()),
        submission_id: "run-1:0:0".into(),
        launch_reserved: false,
        input_event_id: None,
        output: Some("stale".into()),
        error: None,
        created_at: now(),
        updated_at: now(),
    };
    archive.write_activity(&stale).unwrap();
    let mut cached = stale.clone();
    cached.call_index = 1;
    cached.submission_id = "run-1:1:0".into();
    cached.input_hash = stage_input_hash(&StageInput {
        prompt: "second".into(),
        ..StageInput::default()
    });
    cached.output = Some("cached".into());
    archive.write_activity(&cached).unwrap();
    let fake = Fake::default();
    fake.reply("run-1:0:0", Reply::Text("fresh-first".to_string()));
    fake.reply("run-1:1:0", Reply::Text("fresh-second".to_string()));
    let engine = RunEngine::new(temp.path(), Arc::new(fake.clone()));

    let outcome = engine
        .execute(&run.run_id, &RunControl::new())
        .await
        .unwrap();

    assert_eq!(
        outcome,
        RunOutcome::Completed {
            result: json!({"first": "fresh-first", "second": "fresh-second"})
        }
    );
    assert_eq!(fake.launches().len(), 2);
    let first = archive.read_activity("run-1", 0, 0).unwrap();
    assert_eq!(
        first.input_hash,
        stage_input_hash(&StageInput {
            prompt: "first".into(),
            ..StageInput::default()
        })
    );
    assert_eq!(first.output.as_deref(), Some("fresh-first"));
    assert_eq!(
        archive
            .read_activity("run-1", 1, 0)
            .unwrap()
            .output
            .as_deref(),
        Some("fresh-second")
    );
}

#[tokio::test]
async fn a_recorded_failure_is_replayed_without_dispatch() {
    let temp = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(temp.path());
    let source = script(
        "try {\n\
           await workflow.stage({ prompt: \"first\" });\n\
           return { code: null };\n\
         } catch (error) {\n\
           return { code: error.code, message: error.message };\n\
         }\n",
    );
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let failed = ActivityRecord {
        format: ACTIVITY_FORMAT.to_string(),
        run_id: "run-1".into(),
        call_index: 0,
        attempt: 0,
        kind: ActivityKind::Stage,
        label: None,
        phase: None,
        agent: None,
        model: None,
        tools: None,
        skills: None,
        input_hash: stage_input_hash(&StageInput {
            prompt: "first".into(),
            ..StageInput::default()
        }),
        state: ActivityState::Failed,
        session_id: Some("session-old".into()),
        submission_id: "run-1:0:0".into(),
        launch_reserved: false,
        input_event_id: None,
        output: None,
        error: Some(Failure {
            code: "stage_failed".into(),
            message: "the session failed".into(),
        }),
        created_at: now(),
        updated_at: now(),
    };
    archive.write_activity(&failed).unwrap();
    let fake = Fake::default();
    let engine = RunEngine::new(temp.path(), Arc::new(fake.clone()));

    let outcome = engine
        .execute(&run.run_id, &RunControl::new())
        .await
        .unwrap();

    assert_eq!(
        outcome,
        RunOutcome::Completed {
            result: json!({"code": "stage_failed", "message": "the session failed"})
        }
    );
    assert_eq!(fake.launches(), Vec::<String>::new());
    assert_eq!(
        archive.read_activity("run-1", 0, 0).unwrap().state,
        ActivityState::Failed
    );
}

#[tokio::test]
async fn a_queued_call_without_a_session_is_dispatched_once() {
    let temp = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(temp.path());
    let source = script(
        "const first = await workflow.stage({ prompt: \"first\" });\n\
         return { first };\n",
    );
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let queued = ActivityRecord {
        format: ACTIVITY_FORMAT.to_string(),
        run_id: "run-1".into(),
        call_index: 0,
        attempt: 0,
        kind: ActivityKind::Stage,
        label: None,
        phase: None,
        agent: None,
        model: None,
        tools: None,
        skills: None,
        input_hash: stage_input_hash(&StageInput {
            prompt: "first".into(),
            ..StageInput::default()
        }),
        state: ActivityState::Queued,
        session_id: None,
        submission_id: "run-1:0:0".into(),
        launch_reserved: false,
        input_event_id: None,
        output: None,
        error: None,
        created_at: now(),
        updated_at: now(),
    };
    archive.write_activity(&queued).unwrap();
    let fake = Fake::default();
    fake.reply("run-1:0:0", Reply::Text("dispatched".to_string()));
    let engine = RunEngine::new(temp.path(), Arc::new(fake.clone()));

    let outcome = engine
        .execute(&run.run_id, &RunControl::new())
        .await
        .unwrap();

    assert_eq!(
        outcome,
        RunOutcome::Completed {
            result: json!({"first": "dispatched"})
        }
    );
    assert_eq!(fake.launches(), vec!["run-1:0:0".to_string()]);
    assert_eq!(
        archive.read_activity("run-1", 0, 0).unwrap().state,
        ActivityState::Completed
    );
}

#[tokio::test]
async fn a_recorded_session_is_attached_instead_of_launched_again() {
    let temp = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(temp.path());
    let source = script(
        "const first = await workflow.stage({ prompt: \"first\" });\n\
         return { first };\n",
    );
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let record = ActivityRecord {
        format: ACTIVITY_FORMAT.to_string(),
        run_id: "run-1".into(),
        call_index: 0,
        attempt: 0,
        kind: ActivityKind::Stage,
        label: None,
        phase: None,
        agent: None,
        model: None,
        tools: None,
        skills: None,
        input_hash: stage_input_hash(&StageInput {
            prompt: "first".into(),
            ..StageInput::default()
        }),
        state: ActivityState::Running,
        session_id: Some("session-known".into()),
        submission_id: "run-1:0:0".into(),
        launch_reserved: false,
        input_event_id: None,
        output: None,
        error: None,
        created_at: now(),
        updated_at: now(),
    };
    archive.write_activity(&record).unwrap();
    let fake = Fake::default();
    fake.register("run-1:0:0", "session-known");
    fake.reply("run-1:0:0", Reply::Text("recorded".to_string()));
    let engine = RunEngine::new(temp.path(), Arc::new(fake.clone()));

    let outcome = engine
        .execute(&run.run_id, &RunControl::new())
        .await
        .unwrap();

    assert_eq!(
        outcome,
        RunOutcome::Completed {
            result: json!({"first": "recorded"})
        }
    );
    assert_eq!(fake.launches(), Vec::<String>::new());
    assert_eq!(fake.attached(), vec!["session-known".to_string()]);
    let settled = archive.read_activity("run-1", 0, 0).unwrap();
    assert_eq!(settled.state, ActivityState::Completed);
    assert_eq!(settled.output.as_deref(), Some("recorded"));
}

#[tokio::test]
async fn a_lost_stage_session_is_recorded_and_not_dispatched_again() {
    let temp = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(temp.path());
    let source = script(
        "try {\n\
           await workflow.stage({ prompt: \"first\" });\n\
           return { code: null };\n\
         } catch (error) {\n\
           return { code: error.code };\n\
         }\n",
    );
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let record = ActivityRecord {
        format: ACTIVITY_FORMAT.to_string(),
        run_id: "run-1".into(),
        call_index: 0,
        attempt: 0,
        kind: ActivityKind::Stage,
        label: None,
        phase: None,
        agent: None,
        model: None,
        tools: None,
        skills: None,
        input_hash: stage_input_hash(&StageInput {
            prompt: "first".into(),
            ..StageInput::default()
        }),
        state: ActivityState::Running,
        session_id: Some("session-gone".into()),
        submission_id: "run-1:0:0".into(),
        launch_reserved: false,
        input_event_id: None,
        output: None,
        error: None,
        created_at: now(),
        updated_at: now(),
    };
    archive.write_activity(&record).unwrap();
    let fake = Fake::default();
    let engine = RunEngine::new(temp.path(), Arc::new(fake.clone()));

    let outcome = engine
        .execute(&run.run_id, &RunControl::new())
        .await
        .unwrap();

    assert_eq!(
        outcome,
        RunOutcome::Completed {
            result: json!({"code": "stage_lost"})
        }
    );
    assert_eq!(fake.launches(), Vec::<String>::new());
    assert_eq!(fake.attached(), Vec::<String>::new());
    let activities = archive.list_activities("run-1").unwrap();
    assert_eq!(activities.len(), 1, "the lost call is not dispatched again");
    assert_eq!(activities[0].state, ActivityState::Lost);
    assert_eq!(activities[0].session_id.as_deref(), Some("session-gone"));
    assert_eq!(activities[0].error.as_ref().unwrap().code, "stage_lost");
}

/// A resumed stage whose starting branch closed before it could reconcile
/// keeps the child Session its `running` record names and releases it, so no
/// Session outlives the record that points at it.
#[tokio::test]
async fn a_resumed_stage_keeps_its_child_when_the_starter_closed() {
    let temp = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(temp.path());
    let source = script("return await workflow.stage({ prompt: \"first\" });");
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let record = ActivityRecord {
        format: ACTIVITY_FORMAT.to_string(),
        run_id: "run-1".into(),
        call_index: 0,
        attempt: 0,
        kind: ActivityKind::Stage,
        label: None,
        phase: None,
        agent: None,
        model: None,
        tools: None,
        skills: None,
        input_hash: stage_input_hash(&StageInput {
            prompt: "first".into(),
            ..StageInput::default()
        }),
        state: ActivityState::Running,
        session_id: Some("session-kept".into()),
        submission_id: "run-1:0:0".into(),
        launch_reserved: false,
        input_event_id: None,
        output: None,
        error: None,
        created_at: now(),
        updated_at: now(),
    };
    archive.write_activity(&record).unwrap();
    let fake = Fake::default();
    fake.starter_statuses(vec![StarterStatus::Gone]);
    let engine = RunEngine::new(temp.path(), Arc::new(fake.clone()));

    let outcome = engine
        .execute(&run.run_id, &RunControl::new())
        .await
        .unwrap();

    assert_eq!(outcome, RunOutcome::Stopped);
    assert_eq!(fake.released(), vec!["session-kept".to_string()]);
    assert_eq!(fake.attached(), Vec::<String>::new());
    assert_eq!(fake.launches(), Vec::<String>::new());
    let activity = archive.read_activity("run-1", 0, 0).unwrap();
    assert_eq!(activity.state, ActivityState::Cancelled);
    assert_eq!(activity.session_id.as_deref(), Some("session-kept"));
    assert_eq!(
        activity.error.as_ref().map(|error| error.code.as_str()),
        Some("stage_cancelled")
    );
    let stored = archive.read_run("run-1").unwrap();
    assert_eq!(stored.state, RunState::Stopped);
    assert!(stored.result_file.is_none());
    assert_eq!(stored.report.state, ReportState::None);
}

/// A tool-started run that fails before its attempt starts is stopped when
/// its starting branch is already gone: the failure is not written and no
/// report is armed.
#[tokio::test]
async fn a_failing_tool_run_is_stopped_when_its_starter_is_gone() {
    let temp = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(temp.path());
    let source = script("return 1;");
    let run = create_run(&archive, "run-1", &source, "not json", None);
    let fake = Fake::default();
    fake.starter_statuses(vec![StarterStatus::Gone]);
    let engine = RunEngine::new(temp.path(), Arc::new(fake.clone()));

    let outcome = engine
        .execute(&run.run_id, &RunControl::new())
        .await
        .unwrap();

    assert_eq!(outcome, RunOutcome::Stopped);
    assert_eq!(fake.starter_checks(), 1);
    let stored = archive.read_run("run-1").unwrap();
    assert_eq!(stored.state, RunState::Stopped);
    assert!(stored.error.is_none(), "a gone starter wins: {stored:?}");
    assert!(stored.result_file.is_none());
    assert_eq!(stored.report.state, ReportState::None);
}

/// Startup recovery does not complete a tool-started run whose starting
/// branch is gone, even when its result committed before its terminal record.
#[tokio::test]
async fn startup_recovery_stops_a_tool_run_whose_starter_is_gone() {
    let temp = tempfile::tempdir().unwrap();
    let archive = Arc::new(RunArchive::new(temp.path()));
    let source = script("return 1;");
    create_run(&archive, "run-1", &source, "{}", None);
    archive
        .write_result(&ResultRecord::new("run-1", json!({"ok": true})).unwrap())
        .unwrap();
    let fake = Fake::default();
    fake.starter_statuses(vec![StarterStatus::Gone]);
    let engine = RunEngine::with_archive(archive.clone(), Arc::new(fake));
    let reports = Reports::default();

    recover_archive(
        &engine,
        &reports,
        &Events::new(Arc::new(Announced::new(temp.path()))),
    )
    .await
    .unwrap();

    let stored = archive.read_run("run-1").unwrap();
    assert_eq!(stored.state, RunState::Stopped);
    assert!(stored.result_file.is_none(), "{stored:?}");
    assert_eq!(stored.report.state, ReportState::None);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), reports.next())
            .await
            .is_err(),
        "a stopped run does not report"
    );
}

#[tokio::test]
async fn stage_output_is_bounded() {
    let temp = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(temp.path());
    let source = script(
        "try {\n\
           await workflow.stage({ prompt: \"large\" });\n\
           return { code: null };\n\
         } catch (error) {\n\
           return { code: error.code };\n\
         }\n",
    );
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let fake = Fake::default();
    fake.reply("run-1:0:0", Reply::Text("x".repeat(33 * 1024)));
    let engine = RunEngine::new(temp.path(), Arc::new(fake));

    let outcome = engine
        .execute(&run.run_id, &RunControl::new())
        .await
        .unwrap();

    assert_eq!(
        outcome,
        RunOutcome::Completed {
            result: json!({"code": "limit_exceeded"})
        }
    );
    let activity = archive.read_activity("run-1", 0, 0).unwrap();
    assert_eq!(activity.state, ActivityState::Failed);
    assert_eq!(activity.error.unwrap().code, "limit_exceeded");
}

async fn run_once(temp: &Path, run_id: &str, args: &str, body: &str) -> RunOutcome {
    let archive = RunArchive::new(temp);
    let source = script(body);
    let run = create_run(&archive, run_id, &source, args, None);
    let engine = RunEngine::new(temp, Arc::new(Fake::default()));
    engine
        .execute(&run.run_id, &RunControl::new())
        .await
        .unwrap()
}

#[track_caller]
fn denied(outcome: &RunOutcome) {
    match outcome {
        RunOutcome::Failed { code, message } => {
            assert_eq!(code, "script_failed");
            assert!(!message.is_empty(), "a denied entry reports a message");
        }
        other => panic!("a denied entry must fail the script, got {other:?}"),
    }
}

#[tokio::test]
async fn the_script_result_must_be_json() {
    let temp = tempfile::tempdir().unwrap();

    assert_eq!(
        run_once(temp.path(), "run-1", "{}", "return undefined;\n").await,
        RunOutcome::Completed {
            result: Value::Null
        }
    );
    assert_eq!(
        run_once(
            temp.path(),
            "run-2",
            "{\"answer\": 7}",
            "return { answer: args.answer };\n"
        )
        .await,
        RunOutcome::Completed {
            result: json!({"answer": 7})
        }
    );
    for (run_id, body) in [
        ("run-3", "return { fn: () => 1 };\n"),
        ("run-4", "return Number.NaN;\n"),
    ] {
        assert_eq!(
            run_once(temp.path(), run_id, "{}", body).await,
            RunOutcome::Failed {
                code: "script_result_invalid".into(),
                message: "the script result is not JSON".into()
            }
        );
    }
    assert_eq!(
        run_once(
            temp.path(),
            "run-5",
            "{}",
            "return \"x\".repeat(70 * 1024);\n"
        )
        .await,
        RunOutcome::Failed {
            code: "limit_exceeded".into(),
            message: "the script result exceeds 64 KiB".into()
        }
    );
    denied(&run_once(temp.path(), "run-6", "{}", "return new Date().getTime();\n").await);
    denied(&run_once(temp.path(), "run-7", "{}", "return Math.random();\n").await);
    denied(
        &run_once(
            temp.path(),
            "run-8",
            "{}",
            "return setTimeout(() => {}, 0);\n",
        )
        .await,
    );
    let archive = RunArchive::new(temp.path());
    assert_eq!(archive.read_run("run-6").unwrap().state, RunState::Failed);
    assert_eq!(
        archive.read_run("run-6").unwrap().error.unwrap().code,
        "script_failed"
    );
}

/// The process `sessions` service as a stage sees it while the line keeps
/// answering a reloading error: the input is written and publication never
/// completes.
#[derive(Default)]
struct Reloading {
    attempts: Mutex<usize>,
    stopped: Mutex<usize>,
    refuse_stop: bool,
}

impl HostDispatch for Reloading {
    fn invoke(&self, _method: &str, args: RpcValue) -> DispatchReply {
        let call = args.json().unwrap_or_default();
        let call = call
            .as_array()
            .and_then(|args| args.first())
            .cloned()
            .unwrap_or_default();
        let reply = match call["method"].as_str().unwrap_or("launch") {
            "launch" => json!({
                "ok": true,
                "value": {
                    "sessionId": "stage-1",
                    "policy": {
                        "preset": "full-access",
                        "allowedTools": [],
                        "disallowedTools": []
                    }
                }
            }),
            "lookup" => json!({"ok": true, "value": null}),
            "input" => json!({"ok": true, "value": {"event": {"sequence": 1}}}),
            "waitPublished" => {
                *self.attempts.lock().unwrap() += 1;
                json!({
                    "ok": false,
                    "error": {
                        "code": "reloading",
                        "message": "the line is reloading",
                        "retryable": true
                    }
                })
            }
            "withdraw" => json!({"ok": true, "value": {"status": "deleted"}}),
            "stop" => {
                if self.refuse_stop {
                    json!({
                        "ok": false,
                        "error": {
                            "code": "reloading",
                            "message": "the line is reloading",
                            "retryable": false
                        }
                    })
                } else {
                    *self.stopped.lock().unwrap() += 1;
                    json!({"ok": true, "value": 1})
                }
            }
            other => panic!("a stage launch does not call {other}"),
        };
        Ok(reply.into())
    }
}

#[tokio::test]
async fn a_cancelled_delivery_stops_retrying_publication() {
    let temp = tempfile::tempdir().unwrap();
    let archive = Arc::new(RunArchive::new(temp.path()));
    let source = script("return 1;\n");
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let service = Arc::new(Reloading::default());
    let runner = Arc::new(SessionStages::new(archive.clone(), service.clone(), None));
    let cancel = CancellationToken::new();
    let request = stage_request(&run.run_id);

    let session = match runner.launch(request.clone(), None, cancel.clone()).await {
        StageLaunch::Session { session, .. } => session,
        other => panic!("the stage Session is launched: {other:?}"),
    };
    let delivering = {
        let runner = runner.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move { runner.deliver(request, session, cancel).await })
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while *service.attempts.lock().unwrap() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the stage input waits for publication");

    let cancelled_at = Instant::now();
    cancel.cancel();
    let delivered = tokio::time::timeout(Duration::from_secs(5), delivering)
        .await
        .expect("the cancelled delivery settles")
        .unwrap();
    assert_eq!(delivered, Err(StageError::Cancelled));
    assert!(
        cancelled_at.elapsed() < Duration::from_secs(1),
        "cancelling breaks the retry wait instead of sleeping through it"
    );
    assert_eq!(
        *service.stopped.lock().unwrap(),
        1,
        "the child the launch created is stopped"
    );
}

/// The process `sessions` service while the first `lookup` never answers, so
/// the launch is cancelled while locating the input it accepted.
#[derive(Default)]
struct LookupHangs {
    lookups: Mutex<usize>,
    stopped: Mutex<usize>,
    methods: Mutex<Vec<String>>,
}

impl HostDispatch for LookupHangs {
    fn invoke(&self, _method: &str, args: RpcValue) -> DispatchReply {
        let call = args.json().unwrap_or_default();
        let call = call
            .as_array()
            .and_then(|args| args.first())
            .cloned()
            .unwrap_or_default();
        let method = call["method"].as_str().unwrap_or("launch").to_string();
        self.methods.lock().unwrap().push(method.clone());
        let reply = match method.as_str() {
            "launch" => json!({
                "ok": true,
                "value": {
                    "sessionId": "stage-1",
                    "policy": {
                        "preset": "full-access",
                        "allowedTools": [],
                        "disallowedTools": []
                    }
                }
            }),
            "lookup" => {
                let mut lookups = self.lookups.lock().unwrap();
                *lookups += 1;
                if *lookups == 1 {
                    return Ok(RpcValue::future(async {
                        std::future::pending::<()>().await;
                        unreachable!()
                    }));
                }
                json!({"ok": true, "value": {"id": "input-1"}})
            }
            "withdraw" => json!({"ok": true, "value": {"status": "deleted"}}),
            "stop" => {
                *self.stopped.lock().unwrap() += 1;
                json!({"ok": true, "value": 1})
            }
            other => panic!("a stage launch does not call {other}"),
        };
        Ok(reply.into())
    }
}

fn stage_request(run_id: &str) -> StageRequest {
    StageRequest {
        run_id: run_id.to_string(),
        call_index: 0,
        attempt: 0,
        submission_id: format!("{run_id}:0:0"),
        label: None,
        phase: None,
        input: StageInput {
            prompt: "first".into(),
            ..StageInput::default()
        },
    }
}

#[tokio::test]
async fn a_delivery_cancelled_while_locating_its_input_stops_the_child() {
    let temp = tempfile::tempdir().unwrap();
    let archive = Arc::new(RunArchive::new(temp.path()));
    let source = script("return 1;\n");
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let service = Arc::new(LookupHangs::default());
    let runner = Arc::new(SessionStages::new(archive.clone(), service.clone(), None));
    let cancel = CancellationToken::new();
    let request = stage_request(&run.run_id);
    let session = match runner.launch(request.clone(), None, cancel.clone()).await {
        StageLaunch::Session { session, .. } => session,
        other => panic!("the stage Session is launched: {other:?}"),
    };
    let delivering = {
        let runner = runner.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move { runner.deliver(request, session, cancel).await })
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while *service.lookups.lock().unwrap() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the delivery locates its input");

    cancel.cancel();
    let delivered = tokio::time::timeout(Duration::from_secs(5), delivering)
        .await
        .expect("the cancelled delivery settles")
        .unwrap();
    assert_eq!(delivered, Err(StageError::Cancelled));
    let methods = service.methods.lock().unwrap().clone();
    assert!(
        methods.iter().any(|method| method == "withdraw"),
        "{methods:?}"
    );
    assert_eq!(*service.stopped.lock().unwrap(), 1, "{methods:?}");
}

#[tokio::test]
async fn a_release_the_owner_cannot_confirm_is_recorded_as_lost() {
    let temp = tempfile::tempdir().unwrap();
    let archive = Arc::new(RunArchive::new(temp.path()));
    let source = script("return 1;\n");
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let service = Arc::new(Reloading {
        refuse_stop: true,
        ..Reloading::default()
    });
    let runner = Arc::new(SessionStages::new(archive.clone(), service.clone(), None));
    let cancel = CancellationToken::new();
    let request = stage_request(&run.run_id);
    let session = match runner.launch(request.clone(), None, cancel.clone()).await {
        StageLaunch::Session { session, .. } => session,
        other => panic!("the stage Session is launched: {other:?}"),
    };
    let delivering = {
        let runner = runner.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move { runner.deliver(request, session, cancel).await })
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while *service.attempts.lock().unwrap() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the stage input waits for publication");

    cancel.cancel();
    let delivered = tokio::time::timeout(Duration::from_secs(5), delivering)
        .await
        .expect("the cancelled delivery settles")
        .unwrap();
    assert_eq!(delivered, Err(StageError::Lost));
}

/// The existence answer of the process `sessions` service about one recorded
/// child.
#[derive(Clone, Copy)]
enum ChildAnswer {
    Present,
    Absent,
    Reloading,
    Missing,
}

struct Children {
    answer: ChildAnswer,
    launches: Mutex<usize>,
}

impl HostDispatch for Children {
    fn invoke(&self, method: &str, args: RpcValue) -> DispatchReply {
        let call = args.json().unwrap_or_default();
        let call = call
            .as_array()
            .and_then(|args| args.first())
            .cloned()
            .unwrap_or_default();
        let reply = match call["method"].as_str().unwrap_or(method) {
            "exists" => match self.answer {
                ChildAnswer::Present => json!({"ok": true, "value": {"exists": true}}),
                ChildAnswer::Absent => json!({"ok": true, "value": {"exists": false}}),
                ChildAnswer::Reloading => json!({
                    "ok": false,
                    "error": {
                        "code": "reloading",
                        "message": "the Session is reloading",
                        "retryable": true
                    }
                }),
                ChildAnswer::Missing => json!({"ok": true, "value": {}}),
            },
            "launch" => {
                *self.launches.lock().unwrap() += 1;
                json!({"ok": true, "value": {"sessionId": "stage-2"}})
            }
            other => panic!("the existence check does not call {other}"),
        };
        Ok(reply.into())
    }
}

fn recorded(session_id: &str) -> StageReference {
    StageReference {
        submission_id: "run-1:0:0".into(),
        session_id: Some(session_id.into()),
        reserved: false,
    }
}

#[tokio::test]
async fn a_present_child_is_attached_without_a_launch() {
    let temp = tempfile::tempdir().unwrap();
    let archive = Arc::new(RunArchive::new(temp.path()));
    let source = script("return 1;\n");
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let service = Arc::new(Children {
        answer: ChildAnswer::Present,
        launches: Mutex::new(0),
    });
    let runner = Arc::new(SessionStages::new(archive.clone(), service.clone(), None));
    let launch = runner
        .launch(
            stage_request(&run.run_id),
            Some(recorded("stage-1")),
            CancellationToken::new(),
        )
        .await;
    assert_eq!(
        launch,
        StageLaunch::Session {
            session: StageSession {
                submission_id: "run-1:0:0".into(),
                session_id: "stage-1".into(),
            },
            policy: None,
        }
    );
    assert_eq!(*service.launches.lock().unwrap(), 0);
}

#[tokio::test]
async fn an_inconclusive_existence_check_keeps_the_recorded_session() {
    let temp = tempfile::tempdir().unwrap();
    let archive = Arc::new(RunArchive::new(temp.path()));
    let source = script("return 1;\n");
    let run = create_run(&archive, "run-1", &source, "{}", None);
    for answer in [ChildAnswer::Reloading, ChildAnswer::Missing] {
        let service = Arc::new(Children {
            answer,
            launches: Mutex::new(0),
        });
        let runner = Arc::new(SessionStages::new(archive.clone(), service.clone(), None));
        let launch = runner
            .launch(
                stage_request(&run.run_id),
                Some(recorded("stage-1")),
                CancellationToken::new(),
            )
            .await;
        assert_eq!(
            launch,
            StageLaunch::Failed {
                error: StageError::Lost,
                session: Some(StageSession {
                    submission_id: "run-1:0:0".into(),
                    session_id: "stage-1".into(),
                }),
            },
            "an unreadable existence answer keeps the recorded child"
        );
        assert_eq!(*service.launches.lock().unwrap(), 0);
    }
}

#[tokio::test]
async fn a_confirmed_absent_child_answers_absent() {
    let temp = tempfile::tempdir().unwrap();
    let archive = Arc::new(RunArchive::new(temp.path()));
    let source = script("return 1;\n");
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let service = Arc::new(Children {
        answer: ChildAnswer::Absent,
        launches: Mutex::new(0),
    });
    let runner = Arc::new(SessionStages::new(archive.clone(), service.clone(), None));
    let launch = runner
        .launch(
            stage_request(&run.run_id),
            Some(recorded("stage-1")),
            CancellationToken::new(),
        )
        .await;
    assert_eq!(launch, StageLaunch::Absent);
    assert_eq!(*service.launches.lock().unwrap(), 0);
}

/// The process `sessions` service that accepted one input and then cannot say
/// whether the line published it.
#[derive(Default)]
struct UnknownPublication {
    launches: Mutex<usize>,
    reconciled: Mutex<bool>,
    stopped: Mutex<usize>,
    withdrawn: Mutex<usize>,
}

impl HostDispatch for UnknownPublication {
    fn invoke(&self, method: &str, args: RpcValue) -> DispatchReply {
        let call = args.json().unwrap_or_default();
        let call = call
            .as_array()
            .and_then(|args| args.first())
            .cloned()
            .unwrap_or_default();
        let reply = match call["method"].as_str().unwrap_or(method) {
            "launch" => {
                *self.launches.lock().unwrap() += 1;
                json!({
                    "ok": true,
                    "value": {
                        "sessionId": "stage-1",
                        "policy": {
                            "preset": "full-access",
                            "allowedTools": [],
                            "disallowedTools": []
                        }
                    }
                })
            }
            "exists" => json!({"ok": true, "value": {"exists": true}}),
            "lookup" => {
                if *self.reconciled.lock().unwrap() {
                    json!({"ok": true, "value": {"id": "input-1"}})
                } else {
                    json!({"ok": true, "value": null})
                }
            }
            "input" => json!({"ok": true, "value": {"event": {"sequence": 1}}}),
            "waitPublished" => json!({
                "ok": false,
                "error": {
                    "code": "failed",
                    "message": "the line failed before it published",
                    "retryable": false
                }
            }),
            "withdraw" => {
                *self.withdrawn.lock().unwrap() += 1;
                json!({"ok": true, "value": {"status": "deleted"}})
            }
            "stop" => {
                *self.stopped.lock().unwrap() += 1;
                json!({"ok": true, "value": 1})
            }
            other => panic!("a stage delivery does not call {other}"),
        };
        Ok(reply.into())
    }
}

#[tokio::test]
async fn an_accepted_input_with_unknown_publication_is_reconciled_not_failed() {
    let temp = tempfile::tempdir().unwrap();
    let archive = Arc::new(RunArchive::new(temp.path()));
    let source = script("return 1;\n");
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let service = Arc::new(UnknownPublication::default());
    let runner = Arc::new(SessionStages::new(archive.clone(), service.clone(), None));
    let cancel = CancellationToken::new();
    let request = stage_request(&run.run_id);

    let session = match runner.launch(request.clone(), None, cancel.clone()).await {
        StageLaunch::Session { session, .. } => session,
        other => panic!("the stage Session is launched: {other:?}"),
    };
    assert_eq!(
        runner
            .deliver(request.clone(), session.clone(), cancel.clone())
            .await,
        Err(StageError::Lost),
        "a publication that cannot be confirmed is uncertain, not failed"
    );
    assert_eq!(
        *service.stopped.lock().unwrap(),
        0,
        "an uncertain delivery is not released"
    );
    assert_eq!(*service.withdrawn.lock().unwrap(), 0);

    *service.reconciled.lock().unwrap() = true;
    let attached = match runner
        .launch(request.clone(), Some(recorded("stage-1")), cancel.clone())
        .await
    {
        StageLaunch::Session { session, .. } => session,
        other => panic!("the recorded child is attached: {other:?}"),
    };
    assert_eq!(attached, session);
    assert_eq!(runner.deliver(request, attached, cancel).await, Ok(()));
    assert_eq!(
        *service.launches.lock().unwrap(),
        1,
        "the replay reconciles the accepted input instead of launching again"
    );
}

/// The routed envelope the Sessions face answers for a target owner's failure:
/// the face's `routed` code beside the code the owner itself reports.
fn routed(owner_code: &str) -> Value {
    json!({
        "ok": false,
        "error": {
            "code": "routed",
            "name": "AgentError",
            "owner_code": owner_code,
            "message": format!("the line refused the call: {owner_code}"),
            "retryable": owner_code == "Reloading",
        }
    })
}

/// The process `sessions` service of a stage whose routed calls the target
/// owner refuses.
#[derive(Default)]
struct OwnerRefuses {
    lookup: Option<&'static str>,
    input: Option<&'static str>,
    stopped: Mutex<usize>,
    withdrawn: Mutex<usize>,
}

impl HostDispatch for OwnerRefuses {
    fn invoke(&self, method: &str, args: RpcValue) -> DispatchReply {
        let call = args.json().unwrap_or_default();
        let call = call
            .as_array()
            .and_then(|args| args.first())
            .cloned()
            .unwrap_or_default();
        let reply = match call["method"].as_str().unwrap_or(method) {
            "launch" => json!({
                "ok": true,
                "value": {
                    "sessionId": "stage-1",
                    "policy": {
                        "preset": "full-access",
                        "allowedTools": [],
                        "disallowedTools": []
                    }
                }
            }),
            "lookup" => match self.lookup {
                Some(code) => routed(code),
                None => json!({"ok": true, "value": null}),
            },
            "input" => match self.input {
                Some(code) => routed(code),
                None => json!({"ok": true, "value": {"event": {"sequence": 1}}}),
            },
            "waitPublished" => json!({"ok": true, "value": null}),
            "withdraw" => {
                *self.withdrawn.lock().unwrap() += 1;
                json!({"ok": true, "value": {"status": "deleted"}})
            }
            "stop" => {
                *self.stopped.lock().unwrap() += 1;
                json!({"ok": true, "value": 1})
            }
            other => panic!("a stage delivery does not call {other}"),
        };
        Ok(reply.into())
    }
}

#[tokio::test]
async fn a_routed_reloading_lookup_still_writes_the_stage_input() {
    let temp = tempfile::tempdir().unwrap();
    let archive = Arc::new(RunArchive::new(temp.path()));
    let source = script("return 1;\n");
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let service = Arc::new(OwnerRefuses {
        lookup: Some("Reloading"),
        ..OwnerRefuses::default()
    });
    let runner = Arc::new(SessionStages::new(archive.clone(), service.clone(), None));
    let cancel = CancellationToken::new();
    let request = stage_request(&run.run_id);
    let session = match runner.launch(request.clone(), None, cancel.clone()).await {
        StageLaunch::Session { session, .. } => session,
        other => panic!("the stage Session is launched: {other:?}"),
    };

    assert_eq!(
        runner.deliver(request, session, cancel).await,
        Ok(()),
        "a routed Reloading lookup is uncertain, not a failed stage"
    );
    assert_eq!(*service.stopped.lock().unwrap(), 0);
    assert_eq!(*service.withdrawn.lock().unwrap(), 0);
}

#[tokio::test]
async fn a_routed_owner_refusal_of_the_input_is_lost_with_its_child() {
    let temp = tempfile::tempdir().unwrap();
    let archive = Arc::new(RunArchive::new(temp.path()));
    let source = script("return 1;\n");
    let run = create_run(&archive, "run-1", &source, "{}", None);
    for code in [
        "PublicationUnknown",
        "Reloading",
        "AmbiguousSubmission",
        "PartialSubmission",
        "StorageBusy",
    ] {
        let service = Arc::new(OwnerRefuses {
            input: Some(code),
            ..OwnerRefuses::default()
        });
        let runner = Arc::new(SessionStages::new(archive.clone(), service.clone(), None));
        let cancel = CancellationToken::new();
        let request = stage_request(&run.run_id);
        let session = match runner.launch(request.clone(), None, cancel.clone()).await {
            StageLaunch::Session { session, .. } => session,
            other => panic!("the stage Session is launched: {other:?}"),
        };

        assert_eq!(
            runner.deliver(request, session, cancel).await,
            Err(StageError::Lost),
            "a routed {code} refusal leaves the input's outcome unknown"
        );
        assert_eq!(*service.stopped.lock().unwrap(), 0, "{code}");
        assert_eq!(*service.withdrawn.lock().unwrap(), 0, "{code}");
    }
}

/// A tool-started run belongs to the branch that started it: once that branch
/// is gone, the next stage is refused and the run stops without a result or a
/// report.
#[tokio::test]
async fn a_tool_run_stops_before_the_next_stage_when_its_starting_branch_closes() {
    let temp = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(temp.path());
    let source = script(
        "const first = await workflow.stage({ prompt: \"a\" });\n\
         const second = await workflow.stage({ prompt: \"b\" });\n\
         return { first, second };",
    );
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let fake = Fake::default();
    fake.starter_statuses(vec![StarterStatus::Present, StarterStatus::Gone]);
    fake.reply("run-1:0:0", Reply::Text("a".to_string()));
    let engine = RunEngine::new(temp.path(), Arc::new(fake.clone()));

    let outcome = engine
        .execute(&run.run_id, &RunControl::new())
        .await
        .unwrap();

    assert_eq!(outcome, RunOutcome::Stopped);
    let stored = archive.read_run("run-1").unwrap();
    assert_eq!(stored.state, RunState::Stopped);
    assert!(stored.result_file.is_none(), "{stored:?}");
    assert_eq!(stored.report.state, ReportState::None);
    let activities = archive.list_activities("run-1").unwrap();
    assert_eq!(activities[0].state, ActivityState::Completed);
    assert_eq!(activities[1].state, ActivityState::Cancelled);
    assert_eq!(
        activities[1]
            .error
            .as_ref()
            .map(|error| error.code.as_str()),
        Some("starter_closed")
    );
}

/// A stage already running when the starting branch closes settles first; the
/// run then stops instead of completing.
#[tokio::test]
async fn a_run_whose_starting_branch_closes_during_a_stage_settles_stopped_after_it() {
    let temp = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(temp.path());
    let source = script("return await workflow.stage({ prompt: \"a\" });");
    let run = create_run(&archive, "run-1", &source, "{}", None);
    let fake = Fake::default();
    fake.starter_statuses(vec![StarterStatus::Present, StarterStatus::Gone]);
    fake.reply("run-1:0:0", Reply::Text("a".to_string()));
    let engine = RunEngine::new(temp.path(), Arc::new(fake.clone()));

    let outcome = engine
        .execute(&run.run_id, &RunControl::new())
        .await
        .unwrap();

    assert_eq!(outcome, RunOutcome::Stopped);
    let stored = archive.read_run("run-1").unwrap();
    assert_eq!(stored.state, RunState::Stopped);
    assert!(stored.result_file.is_none(), "{stored:?}");
    assert_eq!(stored.report.state, ReportState::None);
    let activities = archive.list_activities("run-1").unwrap();
    assert_eq!(activities[0].state, ActivityState::Completed);
}

/// A management-started run has no starting branch, so it never consults one
/// and completes even when every branch the runner could name is gone.
#[tokio::test]
async fn a_management_run_is_not_stopped_by_a_branch_close() {
    let temp = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(temp.path());
    let source = script("return await workflow.stage({ prompt: \"a\" });");
    let run = create_managed_run(&archive, "run-1", &source);
    let fake = Fake::default();
    fake.starter_statuses(vec![StarterStatus::Gone, StarterStatus::Gone]);
    let engine = RunEngine::new(temp.path(), Arc::new(fake.clone()));

    let outcome = engine
        .execute(&run.run_id, &RunControl::new())
        .await
        .unwrap();

    assert_eq!(
        outcome,
        RunOutcome::Completed {
            result: json!("stage-output")
        }
    );
    assert_eq!(fake.starter_checks(), 0);
    assert_eq!(
        archive.read_run("run-1").unwrap().state,
        RunState::Completed
    );
}
