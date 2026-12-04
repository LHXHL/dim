//! Run operations of the script Workflow owner: start, submit, control and
//! status.
//!
//! Every operation reads and writes the run archive; only the run's own task
//! writes an executing run's record. The owner's in-memory run table holds one
//! control per executing run, so a control request reaches the runtime that is
//! running it and never a second one.

use crate::run_archive::{
    ActivityRecord, ActivityState, ArchiveError, CallerRef, MAX_ACTIVE_RUNS, ReportTarget,
    RunArchive, RunIndexEntry, RunRecord, RunSource, RunState, ScriptSnapshot, StartedBy, now,
};
use crate::script_definition::{self, ScriptEntry};
use crate::script_engine::{EngineError, RunControl, RunOutcome};
use crate::script_events::Events;
use crate::script_owner::{Caller, RunControls, Shared, WorkflowError};
use crate::script_report::truncate;
use crate::script_stage::delete_stage_sessions;
use dim_agent_types::PermissionPolicy;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// The activity page and recent-run limit bound of one request.
pub const MAX_LIMIT: u32 = 50;
/// The default page size of one status read.
pub const DEFAULT_LIMIT: u32 = 50;
/// The result preview a status read carries.
pub const RESULT_PREVIEW_BYTES: usize = 4 * 1024;
/// The stage output preview an activity page carries.
pub const OUTPUT_PREVIEW_BYTES: usize = 2 * 1024;

/// The caller identity a management-started run records: no Session started it.
const MANAGEMENT_CALLER: &str = "management";

pub(crate) struct StartRun {
    pub name: String,
    pub source: Option<RunSource>,
    pub cwd: String,
    pub args: Value,
    pub report_to: Option<ReportTarget>,
    pub caller: CallerRef,
    pub started_by: StartedBy,
    /// The policy a management-started run runs under, read before its record
    /// exists; a tool-started run records the policy of its first launch.
    pub policy_cap: Option<PermissionPolicy>,
    /// Cancelled while the call is still pending: the run is not created.
    pub cancel: Option<CancellationToken>,
}

pub(crate) struct SubmitRun {
    pub script: String,
    pub args: Value,
    pub cwd: String,
    pub report_to: Option<ReportTarget>,
    pub caller: CallerRef,
    pub started_by: StartedBy,
    /// The policy a management-started run runs under, read before its record
    /// exists; a tool-started run records the policy of its first launch.
    pub policy_cap: Option<PermissionPolicy>,
    /// Cancelled while the call is still pending: the run is not created.
    pub cancel: Option<CancellationToken>,
}

/// Whether `caller` may read and control `run`.
///
/// A run started by a tool belongs to the Session that started it; any run
/// whose report target is the caller's Session is visible to that Session.
pub(crate) fn visible(run: &RunRecord, session_id: &str) -> bool {
    (matches!(run.started_by, StartedBy::Tool) && run.caller.session_id == session_id)
        || run
            .report_to
            .as_ref()
            .is_some_and(|to| to.session_id == session_id)
}

/// Starts one saved script.
pub(crate) async fn start(
    shared: &Arc<Shared>,
    request: StartRun,
) -> Result<RunRecord, WorkflowError> {
    shared.available()?;
    let workspace = workspace(&request.cwd)?;
    let saved = script_definition::resolve_script(
        shared.archive.product(),
        workspace,
        &request.name,
        request.source,
    )?;
    let args = script_definition::args_json(&request.args)?;
    let mut run = RunRecord::new(
        run_id(),
        saved.definition.meta.name.clone(),
        saved.source,
        request.started_by,
        request.cwd,
        request.caller,
        ScriptSnapshot::new(saved.definition.source_hash.clone()),
    );
    run.report_to = request.report_to;
    run.policy_cap = request.policy_cap;
    create_and_run(
        shared,
        run,
        &saved.definition.source,
        &args,
        request.cancel.as_ref(),
    )
    .await
}

/// Starts one submitted script.
pub(crate) async fn submit(
    shared: &Arc<Shared>,
    request: SubmitRun,
) -> Result<RunRecord, WorkflowError> {
    shared.available()?;
    workspace(&request.cwd)?;
    let definition = script_definition::ScriptDefinition::parse(request.script.as_bytes())?;
    let args = script_definition::args_json(&request.args)?;
    let mut run = RunRecord::new(
        run_id(),
        definition.meta.name.clone(),
        RunSource::Submit,
        request.started_by,
        request.cwd,
        request.caller,
        ScriptSnapshot::new(definition.source_hash.clone()),
    );
    run.report_to = request.report_to;
    run.policy_cap = request.policy_cap;
    create_and_run(
        shared,
        run,
        &definition.source,
        &args,
        request.cancel.as_ref(),
    )
    .await
}

async fn create_and_run(
    shared: &Arc<Shared>,
    run: RunRecord,
    script: &str,
    args: &str,
    cancel: Option<&CancellationToken>,
) -> Result<RunRecord, WorkflowError> {
    let _admission = shared.admission.lock().await;
    if shared.closing.is_cancelled() {
        return Err(WorkflowError::service_reloading());
    }
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(WorkflowError::new("cancelled", "the start was cancelled"));
    }
    let active = active_runs(&shared.archive, &shared.runs)?;
    if active >= MAX_ACTIVE_RUNS {
        return Err(WorkflowError::new(
            "limit_exceeded",
            format!("at most {MAX_ACTIVE_RUNS} runs may be running at once"),
        ));
    }
    shared.archive.create_run(&run, script, args)?;
    let _ = shared.archive.update_index(&run);
    shared.events.track(&run);
    if !spawn(shared, &run.run_id, Arc::new(RunControl::new())) {
        let mut failed = run.clone();
        failed.state = RunState::Failed;
        failed.error = Some(crate::run_archive::Failure {
            code: "service_reloading".into(),
            message: "the Workflow owner is unloading".into(),
        });
        failed.ended_at = Some(now());
        failed.updated_at = now();
        let _ = shared.archive.write_run(&failed);
        let _ = shared.archive.update_index(&failed);
        return Err(WorkflowError::service_reloading());
    }
    Ok(run)
}

/// Starts one run's task and registers its control.
fn spawn(shared: &Arc<Shared>, run_id: &str, control: Arc<RunControl>) -> bool {
    shared
        .runs
        .lock()
        .expect("workflow runs")
        .insert(run_id.to_string(), control.clone());
    let owner = shared.clone();
    let id = run_id.to_string();
    let spawned = shared.spawn(async move {
        let outcome = owner.engine.execute(&id, &control).await;
        retire(&owner.archive, &owner.events, &owner.runs, &id);
        match outcome {
            Ok(RunOutcome::Completed { .. }) | Ok(RunOutcome::Failed { .. }) => {
                if !owner.closing.is_cancelled() {
                    owner.reports.schedule(&id);
                }
            }
            Ok(_) => {}
            Err(EngineError::RunNotActive { .. }) => {}
            Err(error) => {
                tracing::warn!(run = %id, %error, "the workflow run did not execute");
            }
        }
        if !owner.closing.is_cancelled() {
            delete_stage_sessions(&owner.archive, owner.sessions.as_ref(), &id).await;
        }
    });
    if !spawned {
        shared.runs.lock().expect("workflow runs").remove(run_id);
    }
    spawned
}

/// Retires one run's control once its task has settled.
///
/// A Stop accepted after the engine's final write, but before this point, saw
/// the control and left the terminal write to this task. The run's own lock
/// decides that write here, so the run never stays `stopping`.
fn retire(archive: &RunArchive, events: &Events, runs: &RunControls, run_id: &str) {
    archive.with_run_lock(run_id, || {
        runs.lock().expect("workflow runs").remove(run_id);
        let Ok(mut run) = archive.read_run(run_id) else {
            return;
        };
        if run.state != RunState::Stopping {
            return;
        }
        run.state = RunState::Stopped;
        run.ended_at = Some(now());
        run.updated_at = now();
        if let Err(error) = write(archive, events, &run) {
            tracing::warn!(run = %run_id, %error, "the stopped run was not written");
        }
    });
}

/// The number of runs that count against admission.
fn active_runs(archive: &RunArchive, runs: &RunControls) -> Result<usize, WorkflowError> {
    let index = archive.read_index()?;
    let mut active: BTreeSet<String> = index
        .runs
        .iter()
        .filter(|entry| entry.state.is_active())
        .map(|entry| entry.run_id.clone())
        .collect();
    for run_id in runs.lock().expect("workflow runs").keys() {
        active.insert(run_id.clone());
    }
    Ok(active.len())
}

/// The control actions a run accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Control {
    Pause,
    Resume,
    Stop,
}

/// Applies one control action and answers the run after it.
///
/// The record is read once for visibility and the state the caller saw, then
/// re-read under the run's lock: a control that lost the race to the run's own
/// write is refused instead of overwriting the newer record.
pub(crate) async fn control(
    shared: &Arc<Shared>,
    run_id: &str,
    action: Control,
    viewer: Option<&Caller>,
) -> Result<RunRecord, WorkflowError> {
    shared.available()?;
    let seen = shared.archive.read_run(run_id)?;
    if let Some(viewer) = viewer
        && !visible(&seen, &viewer.session_id)
    {
        return Err(WorkflowError::run_not_found());
    }
    // Resume admits a new executing run, so admission is held across the
    // record's own lock.
    let _admission = match action {
        Control::Resume => Some(shared.admission.lock().await),
        _ => None,
    };
    if action == Control::Resume && shared.closing.is_cancelled() {
        return Err(WorkflowError::service_reloading());
    }
    let run = shared.archive.with_run_lock(run_id, || {
        let run = apply(
            &shared.archive,
            &shared.events,
            &shared.runs,
            run_id,
            seen.state,
            action,
        )?;
        if action == Control::Resume && !spawn(shared, run_id, Arc::new(RunControl::new())) {
            return Err(WorkflowError::service_reloading());
        }
        Ok(run)
    })?;
    // A stop of a run this process does not execute writes its terminal record
    // here, so its stage Sessions are removed without a run task.
    if run.state.is_terminal() && !shared.closing.is_cancelled() {
        delete_stage_sessions(&shared.archive, shared.sessions.as_ref(), run_id).await;
    }
    Ok(run)
}

/// Applies one control action to the current record, holding its lock.
///
/// The record is re-read here, so a control that lost the race to the run's own
/// write is refused instead of overwriting the newer record.
fn apply(
    archive: &RunArchive,
    events: &Events,
    runs: &RunControls,
    run_id: &str,
    seen: RunState,
    action: Control,
) -> Result<RunRecord, WorkflowError> {
    let mut run = archive.read_run(run_id)?;
    if run.state != seen {
        return Err(WorkflowError::new(
            "control_invalid",
            format!(
                "the run is {} now; the control was not applied",
                run.state.name()
            ),
        ));
    }
    match action {
        Control::Pause => {
            require_state(&run, RunState::Running, action)?;
            let control = runs
                .lock()
                .expect("workflow runs")
                .get(run_id)
                .cloned()
                .ok_or_else(|| {
                    WorkflowError::new(
                        "control_invalid",
                        "the run is not executing in this process",
                    )
                })?;
            control.pause();
            run.state = RunState::Paused;
            run.updated_at = now();
            write(archive, events, &run)?;
        }
        Control::Resume => {
            require_state(&run, RunState::Paused, action)?;
            if runs.lock().expect("workflow runs").contains_key(run_id) {
                return Err(WorkflowError::new(
                    "control_invalid",
                    "the paused run is still settling its stages",
                ));
            }
            if active_runs(archive, runs)? >= MAX_ACTIVE_RUNS {
                return Err(WorkflowError::new(
                    "limit_exceeded",
                    format!("at most {MAX_ACTIVE_RUNS} runs may be running at once"),
                ));
            }
            run.state = RunState::Running;
            run.updated_at = now();
            events.track(&run);
            write(archive, events, &run)?;
        }
        Control::Stop => {
            if !matches!(run.state, RunState::Running | RunState::Paused) {
                return Err(WorkflowError::new(
                    "control_invalid",
                    format!("a {} run cannot be stopped", run.state.name()),
                ));
            }
            if let Some(control) = runs.lock().expect("workflow runs").get(run_id) {
                control.stop();
            }
            run.state = RunState::Stopping;
            run.updated_at = now();
            write(archive, events, &run)?;
            if !runs.lock().expect("workflow runs").contains_key(run_id) {
                run.state = RunState::Stopped;
                run.ended_at = Some(now());
                run.updated_at = now();
                write(archive, events, &run)?;
            }
        }
    }
    Ok(run)
}

fn require_state(
    run: &RunRecord,
    expected: RunState,
    action: Control,
) -> Result<(), WorkflowError> {
    if run.state == expected {
        return Ok(());
    }
    Err(WorkflowError::new(
        "control_invalid",
        format!(
            "a {} run cannot be {}",
            run.state.name(),
            match action {
                Control::Pause => "paused",
                Control::Resume => "resumed",
                Control::Stop => "stopped",
            }
        ),
    ))
}

fn write(archive: &RunArchive, events: &Events, run: &RunRecord) -> Result<(), WorkflowError> {
    archive.write_run(run)?;
    let _ = archive.update_index(run);
    events.run_changed(run);
    Ok(())
}

/// One run's summary and one page of its activities.
///
/// The event sequence is captured before the record is read, so a change that
/// lands during the read cannot stamp the state that preceded it.
pub(crate) fn status(
    archive: &RunArchive,
    events: &Events,
    run_id: &str,
    cursor: Option<&str>,
    limit: Option<u32>,
    viewer: Option<&Caller>,
) -> Result<Value, WorkflowError> {
    let sequence = events.sequence(run_id);
    let run = archive.read_run(run_id)?;
    if let Some(viewer) = viewer
        && !visible(&run, &viewer.session_id)
    {
        return Err(WorkflowError::run_not_found());
    }
    let activities = archive.list_activities(run_id)?;
    Ok(json!({
        "run": summary(archive, &run, sequence),
        "activities": page(&activities, cursor, limit)?,
    }))
}

/// The recent runs a status read without a run id answers.
///
/// A read with no Session reads the index summaries only. A Session-scoped
/// read opens each record because visibility depends on who started the run.
pub(crate) fn recent(
    archive: &RunArchive,
    events: &Events,
    limit: Option<u32>,
    viewer: Option<&str>,
) -> Result<Value, WorkflowError> {
    let limit = limit_value(limit)? as usize;
    let index = archive.read_index()?;
    let mut runs = Vec::new();
    let mut total = 0usize;
    for entry in &index.runs {
        let summary = match viewer {
            Some(session_id) => {
                let sequence = events.sequence(&entry.run_id);
                let Ok(run) = archive.read_run(&entry.run_id) else {
                    continue;
                };
                if !visible(&run, session_id) {
                    continue;
                }
                summary(archive, &run, sequence)
            }
            None => index_summary(entry),
        };
        total += 1;
        if runs.len() < limit {
            runs.push(summary);
        }
    }
    Ok(json!({
        "runs": runs,
        "total": total,
        "truncated": total > runs.len(),
    }))
}

/// The saved scripts of one workspace.
pub(crate) fn listing(shared: &Shared, cwd: &str) -> Result<Value, WorkflowError> {
    let workspace = workspace(cwd)?;
    let scripts: Vec<ScriptEntry> =
        script_definition::list_scripts(shared.archive.product(), workspace)?;
    let invalid = scripts
        .iter()
        .filter(|entry| entry.problem.is_some())
        .count();
    let ignored = script_definition::legacy_artifacts(shared.archive.product(), workspace);
    shared.log_legacy(&ignored);
    let ignored: Vec<_> = ignored
        .iter()
        .map(script_definition::LegacyArtifact::report)
        .collect();
    Ok(json!({"scripts": scripts, "invalid": invalid, "ignored": ignored}))
}

/// One run's summary, without its activities, stamped with `sequence`.
pub(crate) fn summary(archive: &RunArchive, run: &RunRecord, sequence: u64) -> Value {
    json!({
        "run_id": run.run_id,
        "name": run.name,
        "state": run.state,
        "cwd": run.cwd,
        "created_at": run.created_at,
        "updated_at": run.updated_at,
        "ended_at": run.ended_at,
        "event_sequence": sequence,
        "report": {"state": run.report.state},
        "result": result(archive, run),
        "error": run.error,
    })
}

/// One run's index summary, for a read that must not open run records.
fn index_summary(entry: &RunIndexEntry) -> Value {
    json!({
        "run_id": entry.run_id,
        "name": entry.name,
        "state": entry.state,
        "created_at": entry.created_at,
        "ended_at": entry.ended_at,
    })
}

fn result(archive: &RunArchive, run: &RunRecord) -> Value {
    if run.result_file.is_none() {
        return Value::Null;
    }
    let Ok(result) = archive.read_result(&run.run_id) else {
        return Value::Null;
    };
    let text = serde_json::to_string(&result.value).unwrap_or_default();
    json!({
        "preview": truncate(&text, RESULT_PREVIEW_BYTES),
        "truncated": text.len() > RESULT_PREVIEW_BYTES,
        "bytes": result.bytes,
    })
}

fn page(
    activities: &[ActivityRecord],
    cursor: Option<&str>,
    limit: Option<u32>,
) -> Result<Value, WorkflowError> {
    let limit = limit_value(limit)? as usize;
    let after = match cursor {
        Some(cursor) => Some(parse_cursor(cursor)?),
        None => None,
    };
    let remaining: Vec<&ActivityRecord> = activities
        .iter()
        .filter(|activity| match after {
            Some((call_index, attempt)) => {
                (activity.call_index, activity.attempt) > (call_index, attempt)
            }
            None => true,
        })
        .collect();
    let shown = &remaining[..remaining.len().min(limit)];
    let items: Vec<Value> = shown
        .iter()
        .map(|activity| activity_value(activity))
        .collect();
    let truncated = remaining.len() > shown.len();
    let next_cursor = truncated
        .then(|| shown.last())
        .flatten()
        .map(|activity| format!("{}:{}", activity.call_index, activity.attempt));
    Ok(json!({
        "items": items,
        "next_cursor": next_cursor,
        "total": activities.len(),
        "truncated": truncated,
    }))
}

fn activity_value(activity: &ActivityRecord) -> Value {
    let output = activity.output.as_deref().unwrap_or_default();
    json!({
        "call_index": activity.call_index,
        "attempt": activity.attempt,
        "label": activity.label,
        "phase": activity.phase,
        "state": activity.state,
        "session_id": activity.session_id,
        "output_preview": truncate(output, OUTPUT_PREVIEW_BYTES),
        "output_truncated": output.len() > OUTPUT_PREVIEW_BYTES,
        "error": activity.error,
        "started_at": activity.created_at,
        "ended_at": terminal(activity.state).then(|| activity.updated_at.clone()),
    })
}

fn terminal(state: ActivityState) -> bool {
    matches!(
        state,
        ActivityState::Completed
            | ActivityState::Failed
            | ActivityState::Cancelled
            | ActivityState::Lost
    )
}

fn parse_cursor(cursor: &str) -> Result<(u32, u32), WorkflowError> {
    let (call_index, attempt) = cursor.split_once(':').ok_or_else(cursor_error)?;
    let call_index = call_index.parse().map_err(|_| cursor_error())?;
    let attempt = attempt.parse().map_err(|_| cursor_error())?;
    Ok((call_index, attempt))
}

fn cursor_error() -> WorkflowError {
    WorkflowError::invalid_params("the cursor must be <call_index>:<attempt>")
}

fn limit_value(limit: Option<u32>) -> Result<u32, WorkflowError> {
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(WorkflowError::invalid_params(format!(
            "limit must be 1 to {MAX_LIMIT}"
        )));
    }
    Ok(limit)
}

pub(crate) fn workspace(cwd: &str) -> Result<&Path, WorkflowError> {
    let path = Path::new(cwd);
    if !path.is_absolute() {
        return Err(WorkflowError::invalid_params(
            "cwd must be an absolute directory path",
        ));
    }
    Ok(path)
}

fn run_id() -> String {
    format!("run-{}", uuid::Uuid::new_v4())
}

/// The caller identity of a run that no Session started.
pub(crate) fn management_caller() -> CallerRef {
    CallerRef {
        session_id: MANAGEMENT_CALLER.into(),
        branch_id: MANAGEMENT_CALLER.into(),
        call_id: MANAGEMENT_CALLER.into(),
    }
}

impl From<ArchiveError> for WorkflowError {
    fn from(error: ArchiveError) -> Self {
        Self::new(error.code(), error.to_string())
    }
}

impl From<script_definition::ScriptDefinitionError> for WorkflowError {
    fn from(error: script_definition::ScriptDefinitionError) -> Self {
        Self::new(error.code(), error.to_string())
    }
}

impl From<EngineError> for WorkflowError {
    fn from(error: EngineError) -> Self {
        Self::new(error.code(), error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run_archive::{
        ACTIVITY_FORMAT, ActivityKind, ActivityRecord, ActivityState, RESULT_FILE, ReportRecord,
        ReportState,
    };
    use crate::script_definition::source_hash;
    use crate::script_events::{EventSink, Events, WorkflowEvent};
    use std::collections::BTreeMap;
    use std::io::Write;
    use std::time::Duration;

    const SCRIPT: &str = "export const meta = {\"schema\":\"dim.workflow/script/v1\",\"name\":\"review-changes\",\"description\":\"Review\"};\nreturn 1;";

    struct Silent;

    impl EventSink for Silent {
        fn emit(&self, _session_id: &str, _event: &WorkflowEvent) {}
    }

    fn running_run(archive: &RunArchive, product: &Path) -> RunRecord {
        let run = RunRecord::new(
            "run-1",
            "review-changes",
            RunSource::Submit,
            StartedBy::Tool,
            product.to_str().unwrap(),
            CallerRef {
                session_id: "session-1".into(),
                branch_id: "branch-1".into(),
                call_id: "call-1".into(),
            },
            ScriptSnapshot::new(source_hash(SCRIPT.as_bytes())),
        );
        archive.create_run(&run, SCRIPT, "{}").unwrap();
        run
    }

    fn events() -> Events {
        Events::new(Arc::new(Silent))
    }

    fn queued_activity(run_id: &str, call_index: u32) -> ActivityRecord {
        ActivityRecord {
            format: ACTIVITY_FORMAT.to_string(),
            run_id: run_id.to_string(),
            call_index,
            attempt: 0,
            kind: ActivityKind::Stage,
            label: None,
            phase: None,
            agent: None,
            model: None,
            tools: None,
            skills: None,
            input_hash: source_hash(b"queued"),
            state: ActivityState::Queued,
            session_id: None,
            submission_id: format!("{run_id}:{call_index}:0"),
            launch_reserved: false,
            input_event_id: None,
            output: None,
            error: None,
            created_at: now(),
            updated_at: now(),
        }
    }

    #[test]
    fn a_control_that_lost_the_race_never_overwrites_the_completed_record() {
        let product = tempfile::tempdir().unwrap();
        let archive = RunArchive::new(product.path());
        let events = events();
        let runs = RunControls::new(BTreeMap::new());
        let mut record = running_run(&archive, product.path());
        let seen = record.state;
        events.track(&record);

        record.state = RunState::Completed;
        record.result_file = Some(RESULT_FILE.to_string());
        record.ended_at = Some(now());
        record.updated_at = now();
        record.report = ReportRecord {
            state: ReportState::Pending,
            submission_id: Some(format!("workflow:{}", record.run_id)),
        };
        archive.write_run(&record).unwrap();

        let refused = archive
            .with_run_lock(&record.run_id, || {
                apply(
                    &archive,
                    &events,
                    &runs,
                    &record.run_id,
                    seen,
                    Control::Stop,
                )
            })
            .unwrap_err();
        assert_eq!(refused.code, "control_invalid");

        let refused = archive
            .with_run_lock(&record.run_id, || {
                apply(
                    &archive,
                    &events,
                    &runs,
                    &record.run_id,
                    seen,
                    Control::Pause,
                )
            })
            .unwrap_err();
        assert_eq!(refused.code, "control_invalid");

        let stored = archive.read_run(&record.run_id).unwrap();
        assert_eq!(stored.state, RunState::Completed);
        assert_eq!(stored.result_file.as_deref(), Some(RESULT_FILE));
        assert_eq!(stored.report.state, ReportState::Pending);
        assert!(stored.ended_at.is_some());
    }

    #[test]
    fn a_pause_applies_to_the_run_it_was_read_from_and_never_twice() {
        let product = tempfile::tempdir().unwrap();
        let archive = RunArchive::new(product.path());
        let events = events();
        let runs = RunControls::new(BTreeMap::new());
        let record = running_run(&archive, product.path());
        events.track(&record);
        let control = Arc::new(RunControl::new());
        runs.lock()
            .unwrap()
            .insert(record.run_id.clone(), control.clone());

        let paused = archive
            .with_run_lock(&record.run_id, || {
                apply(
                    &archive,
                    &events,
                    &runs,
                    &record.run_id,
                    RunState::Running,
                    Control::Pause,
                )
            })
            .unwrap();
        assert_eq!(paused.state, RunState::Paused);
        assert!(control.is_pause_requested());

        let refused = archive
            .with_run_lock(&record.run_id, || {
                apply(
                    &archive,
                    &events,
                    &runs,
                    &record.run_id,
                    RunState::Running,
                    Control::Pause,
                )
            })
            .unwrap_err();
        assert_eq!(refused.code, "control_invalid");
        assert!(refused.message.contains("paused"), "{}", refused.message);
    }

    /// The engine has written its final `paused` record and released the run
    /// lock, but its worker has not retired the control yet. A Stop accepted in
    /// that interval writes `stopping`; retiring the worker settles it.
    #[test]
    fn a_stop_after_the_paused_write_settles_as_stopped() {
        let product = tempfile::tempdir().unwrap();
        let archive = RunArchive::new(product.path());
        let events = events();
        let runs = RunControls::new(BTreeMap::new());
        let record = running_run(&archive, product.path());
        events.track(&record);
        let control = Arc::new(RunControl::new());
        runs.lock()
            .unwrap()
            .insert(record.run_id.clone(), control.clone());
        let mut paused = archive.read_run(&record.run_id).unwrap();
        paused.state = RunState::Paused;
        paused.updated_at = now();
        archive.write_run(&paused).unwrap();

        let stopping = archive
            .with_run_lock(&record.run_id, || {
                apply(
                    &archive,
                    &events,
                    &runs,
                    &record.run_id,
                    RunState::Paused,
                    Control::Stop,
                )
            })
            .unwrap();
        assert_eq!(stopping.state, RunState::Stopping);
        assert!(control.is_stop_requested());

        retire(&archive, &events, &runs, &record.run_id);

        assert!(!runs.lock().unwrap().contains_key(&record.run_id));
        let stored = archive.read_run(&record.run_id).unwrap();
        assert_eq!(stored.state, RunState::Stopped);
        assert!(stored.ended_at.is_some());
    }

    /// Opens `fifo` for writing once the status read has it open for reading.
    #[cfg(unix)]
    fn wait_for_reader(fifo: &Path) -> std::fs::File {
        let fifo = fifo.to_path_buf();
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = send.send(std::fs::OpenOptions::new().write(true).open(fifo));
        });
        receive
            .recv_timeout(Duration::from_secs(10))
            .expect("the status read opens the activities page")
            .expect("the activity file opens for writing")
    }

    /// A completion that lands while a status read lists its activities must
    /// not stamp the state read before it with the completion's sequence.
    #[cfg(unix)]
    #[test]
    fn a_status_read_never_stamps_older_state_with_a_newer_sequence() {
        let product = tempfile::tempdir().unwrap();
        let archive = Arc::new(RunArchive::new(product.path()));
        let events = Arc::new(events());
        let record = running_run(&archive, product.path());
        events.track(&record);
        archive
            .write_activity(&queued_activity(&record.run_id, 0))
            .unwrap();
        let fifo = archive.activity_file(&record.run_id, 9, 0).unwrap();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );

        let reader = {
            let archive = archive.clone();
            let events = events.clone();
            let run_id = record.run_id.clone();
            std::thread::spawn(move || status(&archive, &events, &run_id, None, None, None))
        };
        let mut writer = wait_for_reader(&fifo);
        std::fs::remove_file(&fifo).unwrap();

        let mut completed = record.clone();
        completed.state = RunState::Completed;
        completed.result_file = Some(RESULT_FILE.to_string());
        completed.ended_at = Some(now());
        completed.updated_at = now();
        archive.with_run_lock(&record.run_id, || {
            archive.write_run(&completed).unwrap();
            archive.update_index(&completed).unwrap();
            events.run_changed(&completed);
        });
        let completion = events.sequence(&record.run_id);
        assert_eq!(completion, 1, "the completion is the run's first event");

        let late = queued_activity(&record.run_id, 9);
        writer
            .write_all(serde_json::to_string(&late).unwrap().as_bytes())
            .unwrap();
        drop(writer);

        let value = reader.join().unwrap().unwrap();
        assert_eq!(value["run"]["state"], json!("running"));
        assert_eq!(value["run"]["event_sequence"], json!(0));
        assert!(
            value["run"]["event_sequence"].as_u64().unwrap() < completion,
            "the reply stamps the state it read: {value}"
        );
    }
}
