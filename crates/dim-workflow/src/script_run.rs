use crate::run_archive::{
    ActivityRecord, ActivityState, ArchiveError, CallerRef, Failure, MAX_ACTIVE_RUNS, MAX_ATTEMPT,
    MAX_CALL_INDEX, MAX_STAGE_OUTPUT_BYTES, ReportState, ReportTarget, RunArchive, RunIndexEntry,
    RunRecord, RunSource, RunState, ScriptSnapshot, StartedBy, now, valid_run_id,
};
use crate::script_definition::{self, ScriptDefinition, ScriptEntry};
use crate::script_engine::{EngineError, RunControl, RunOutcome};
use crate::script_events::Events;
use crate::script_owner::{Caller, RunControls, Shared, WorkflowError};
use crate::script_report::truncate;
use crate::script_stage::delete_stage_sessions;
use dim_agent_types::{ModelId, PermissionPolicy};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub const MAX_LIMIT: u32 = 50;
pub const DEFAULT_LIMIT: u32 = 50;
pub const RESULT_PREVIEW_BYTES: usize = 4 * 1024;
pub const OUTPUT_PREVIEW_BYTES: usize = 2 * 1024;

const MANAGEMENT_CALLER: &str = "management";

pub(crate) struct StartRun {
    pub name: String,
    pub source: Option<RunSource>,
    pub cwd: String,
    pub args: Value,
    pub report_to: Option<ReportTarget>,
    pub caller: CallerRef,
    pub started_by: StartedBy,
    pub policy_cap: Option<PermissionPolicy>,
    pub cancel: Option<CancellationToken>,
}

pub(crate) struct SubmitRun {
    pub script: String,
    pub args: Value,
    pub cwd: String,
    pub report_to: Option<ReportTarget>,
    pub caller: CallerRef,
    pub started_by: StartedBy,
    pub policy_cap: Option<PermissionPolicy>,
    pub cancel: Option<CancellationToken>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReadRun {
    pub run_id: String,
    #[serde(default)]
    pub call_index: Option<u32>,
    #[serde(default)]
    pub attempt: Option<u32>,
    #[serde(default)]
    pub offset: Option<u64>,
}

#[derive(Debug, Serialize)]
pub(crate) struct ReadOutput {
    #[serde(skip)]
    pub name: String,
    pub run_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_index: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u32>,
    pub content: String,
    pub offset: u64,
    pub total_bytes: u64,
    pub next_offset: Option<u64>,
}

pub(crate) fn visible(run: &RunRecord, session_id: &str) -> bool {
    (matches!(run.started_by, StartedBy::Tool) && run.caller.session_id == session_id)
        || run
            .report_to
            .as_ref()
            .is_some_and(|to| to.session_id == session_id)
}

fn read_for_viewer(
    archive: &RunArchive,
    run_id: &str,
    viewer: Option<&Caller>,
    map_error: impl FnOnce(ArchiveError) -> WorkflowError,
) -> Result<RunRecord, WorkflowError> {
    let Some(viewer) = viewer else {
        return archive.read_run(run_id).map_err(map_error);
    };
    match archive.read_run(run_id) {
        Ok(run) if visible(&run, &viewer.session_id) => Ok(run),
        Err(error @ ArchiveError::InvalidRunId(_)) => Err(map_error(error)),
        _ => Err(WorkflowError::run_not_found()),
    }
}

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
    if !spawn(shared, &run.run_id, Arc::new(RunControl::new())).await {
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

async fn spawn(shared: &Arc<Shared>, run_id: &str, control: Arc<RunControl>) -> bool {
    let Some(slot) = shared.reserve_spawn().await else {
        return false;
    };
    dispatch_reserved(shared, run_id, control, slot)
}

fn dispatch_reserved(
    shared: &Arc<Shared>,
    run_id: &str,
    control: Arc<RunControl>,
    slot: tokio::sync::oneshot::Sender<rutis::host::BoxFuture<'static, ()>>,
) -> bool {
    shared
        .runs
        .lock()
        .expect("workflow runs")
        .insert(run_id.to_string(), control.clone());
    let owner = shared.clone();
    let id = run_id.to_string();
    let sent = slot
        .send(Box::pin(async move {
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
        }))
        .is_ok();
    if !sent {
        shared.runs.lock().expect("workflow runs").remove(run_id);
    }
    sent
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Control {
    Pause,
    Resume,
    Stop,
}

pub(crate) async fn control(
    shared: &Arc<Shared>,
    run_id: &str,
    action: Control,
    viewer: Option<&Caller>,
) -> Result<RunRecord, WorkflowError> {
    shared.available()?;
    let seen = read_for_viewer(&shared.archive, run_id, viewer, WorkflowError::from)?;
    let _admission = match action {
        Control::Resume => Some(shared.admission.lock().await),
        _ => None,
    };
    if action == Control::Resume && shared.closing.is_cancelled() {
        return Err(WorkflowError::service_reloading());
    }
    let mut reserved = if action == Control::Resume {
        Some(
            shared
                .reserve_spawn()
                .await
                .ok_or_else(WorkflowError::service_reloading)?,
        )
    } else {
        None
    };
    let run = shared.archive.with_run_lock(run_id, || {
        let run = apply(
            &shared.archive,
            &shared.events,
            &shared.runs,
            run_id,
            seen.state,
            action,
        )?;
        if let Some(slot) = reserved.take()
            && !dispatch_reserved(shared, run_id, Arc::new(RunControl::new()), slot)
        {
            return Err(WorkflowError::service_reloading());
        }
        Ok(run)
    })?;
    if run.state.is_terminal() && !shared.closing.is_cancelled() {
        delete_stage_sessions(&shared.archive, shared.sessions.as_ref(), run_id).await;
    }
    Ok(run)
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum PhaseState {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize)]
struct PhaseSummary {
    title: String,
    state: PhaseState,
    total: usize,
    completed: usize,
    failed: usize,
    running: usize,
    started_at: String,
    ended_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct RunMetrics {
    phase_count: usize,
    stage_count: usize,
    completed_stage_count: usize,
    failed_stage_count: usize,
    running_stage_count: usize,
    max_concurrent_stage_limit: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_ms: Option<u64>,
}

#[derive(Serialize)]
struct ReportSummary {
    state: ReportState,
}

#[derive(Serialize)]
struct ResultSummary {
    preview: String,
    truncated: bool,
    bytes: u64,
}

#[derive(Serialize)]
struct RunSummary {
    run_id: String,
    name: String,
    state: RunState,
    cwd: String,
    created_at: String,
    updated_at: String,
    ended_at: Option<String>,
    event_sequence: u64,
    report: ReportSummary,
    result: Option<ResultSummary>,
    error: Option<Failure>,
}

#[derive(Serialize)]
struct IndexRunSummary {
    run_id: String,
    name: String,
    state: RunState,
    created_at: String,
    ended_at: Option<String>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum RecentRunItem {
    Full(Box<RunSummary>),
    Index(IndexRunSummary),
}

#[derive(Serialize)]
struct ActivityItem {
    call_index: u32,
    attempt: u32,
    label: Option<String>,
    phase: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<ModelId>,
    state: ActivityState,
    session_id: Option<String>,
    output_preview: String,
    output_truncated: bool,
    output_bytes: u64,
    error: Option<Failure>,
    started_at: String,
    ended_at: Option<String>,
}

#[derive(Serialize)]
struct ActivityPage {
    items: Vec<ActivityItem>,
    next_cursor: Option<String>,
    total: usize,
    truncated: bool,
}

#[derive(Serialize)]
struct StatusResponse {
    run: RunSummary,
    activities: ActivityPage,
    phases: Vec<PhaseSummary>,
    metrics: RunMetrics,
}

#[derive(Serialize)]
struct RecentResponse {
    runs: Vec<RecentRunItem>,
    next_cursor: Option<String>,
    total: usize,
    truncated: bool,
}

#[derive(Serialize)]
struct ListingResponse {
    scripts: Vec<ScriptEntry>,
    invalid: usize,
    ignored: Vec<script_definition::LegacyReport>,
}

pub(crate) fn to_value(response: impl Serialize) -> Value {
    serde_json::to_value(response).expect("workflow response serializes")
}

pub(crate) fn status(
    archive: &RunArchive,
    events: &Events,
    run_id: &str,
    cursor: Option<&str>,
    limit: Option<u32>,
    viewer: Option<&Caller>,
) -> Result<Value, WorkflowError> {
    let sequence = events.sequence(run_id);
    let run = read_for_viewer(archive, run_id, viewer, WorkflowError::from)?;
    let activities = archive.list_activities(run_id)?;
    let declared_phases = declared_phase_order(archive, run_id);
    let latest = latest_attempts(&activities);
    let phases = derive_phases(&activities, &latest, &declared_phases);
    let metrics = derive_metrics(&run, &latest, phases.len());
    Ok(to_value(StatusResponse {
        run: run_summary(archive, &run, sequence),
        activities: page(&activities, cursor, limit)?,
        phases,
        metrics,
    }))
}

pub(crate) fn read(
    archive: &RunArchive,
    request: ReadRun,
    viewer: Option<&Caller>,
) -> Result<ReadOutput, WorkflowError> {
    if request.call_index.is_none() && request.attempt.is_some() {
        return Err(WorkflowError::invalid_params("attempt needs a call index"));
    }
    if request
        .call_index
        .is_some_and(|index| index > MAX_CALL_INDEX)
        || request.attempt.is_some_and(|attempt| attempt > MAX_ATTEMPT)
    {
        return Err(WorkflowError::invalid_params(format!(
            "a call index is at most {MAX_CALL_INDEX} and an attempt at most {MAX_ATTEMPT}"
        )));
    }
    let run = read_for_viewer(archive, &request.run_id, viewer, read_error)?;
    let (text, call_index, attempt) = match request.call_index {
        Some(call_index) => {
            let activity = match request.attempt {
                Some(attempt) => archive
                    .read_activity(&run.run_id, call_index, attempt)
                    .map_err(read_error)?,
                None => archive
                    .latest_activity(&run.run_id, call_index)
                    .map_err(read_error)?
                    .ok_or_else(|| {
                        WorkflowError::new(
                            "activity_not_found",
                            format!("activity {call_index} was not found"),
                        )
                    })?,
            };
            let output = activity.output.clone().ok_or_else(|| {
                WorkflowError::new(
                    "output_unavailable",
                    format!(
                        "activity {}:{} is {} and has no output",
                        activity.call_index,
                        activity.attempt,
                        activity.state.name()
                    ),
                )
            })?;
            (output, Some(activity.call_index), Some(activity.attempt))
        }
        None => (final_result(archive, &run)?, None, None),
    };
    let offset = request.offset.unwrap_or_default();
    let (start, end) = offset_window(&text, offset)?;
    Ok(ReadOutput {
        name: run.name,
        run_id: run.run_id,
        call_index,
        attempt,
        content: text[start..end].to_string(),
        offset: start as u64,
        total_bytes: text.len() as u64,
        next_offset: (end < text.len()).then_some(end as u64),
    })
}

fn final_result(archive: &RunArchive, run: &RunRecord) -> Result<String, WorkflowError> {
    if run.state != RunState::Completed {
        return Err(WorkflowError::new(
            "output_unavailable",
            format!("the run is {} and has no final result", run.state.name()),
        ));
    }
    let result = match archive.read_result(&run.run_id) {
        Ok(result) => result,
        Err(ArchiveError::RunNotFound(_)) => {
            return Err(WorkflowError::new(
                "invalid_data",
                "the archived run result is missing",
            ));
        }
        Err(error) => return Err(read_error(error)),
    };
    Ok(serde_json::to_string(&result.value).unwrap_or_default())
}

fn offset_window(text: &str, offset: u64) -> Result<(usize, usize), WorkflowError> {
    let total = text.len();
    let offset = usize::try_from(offset)
        .ok()
        .filter(|&offset| offset <= total)
        .ok_or_else(|| {
            WorkflowError::invalid_params(format!(
                "offset {offset} is out of range for {total} bytes"
            ))
        })?;
    if !text.is_char_boundary(offset) {
        return Err(WorkflowError::invalid_params(format!(
            "offset {offset} is not a UTF-8 character boundary"
        )));
    }
    let mut end = (offset + MAX_STAGE_OUTPUT_BYTES).min(total);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    Ok((offset, end))
}

fn read_error(error: ArchiveError) -> WorkflowError {
    match error {
        ArchiveError::InvalidData { message, .. } => WorkflowError::new("invalid_data", message),
        ArchiveError::Io { source, .. } => WorkflowError::new("storage_error", source.to_string()),
        error => error.into(),
    }
}

pub(crate) fn recent(
    archive: &RunArchive,
    events: &Events,
    cursor: Option<&str>,
    limit: Option<u32>,
    viewer: Option<&str>,
) -> Result<Value, WorkflowError> {
    let limit = limit_value(limit)? as usize;
    let after = match cursor {
        Some(cursor) => Some(parse_recent_cursor(cursor)?),
        None => None,
    };
    let index = archive.read_index()?;
    let mut runs = Vec::new();
    let mut last_key: Option<(String, String)> = None;
    let mut total = 0usize;
    let mut truncated = false;
    for entry in &index.runs {
        let before_cursor = match &after {
            Some((cursor_created_at, cursor_run_id)) => {
                (entry.created_at.as_str(), entry.run_id.as_str())
                    < (cursor_created_at.as_str(), cursor_run_id.as_str())
            }
            None => true,
        };
        let item = match viewer {
            Some(session_id) => {
                let sequence = events.sequence(&entry.run_id);
                let Ok(run) = archive.read_run(&entry.run_id) else {
                    continue;
                };
                if !visible(&run, session_id) {
                    continue;
                }
                RecentRunItem::Full(Box::new(run_summary(archive, &run, sequence)))
            }
            None => RecentRunItem::Index(index_summary(entry)),
        };
        total += 1;
        if !before_cursor {
            continue;
        }
        if runs.len() < limit {
            last_key = Some((entry.created_at.clone(), entry.run_id.clone()));
            runs.push(item);
        } else {
            truncated = true;
        }
    }
    let next_cursor = truncated
        .then_some(last_key)
        .flatten()
        .map(|(created_at, run_id)| format!("{created_at}|{run_id}"));
    Ok(to_value(RecentResponse {
        runs,
        next_cursor,
        total,
        truncated,
    }))
}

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
    let ignored: Vec<script_definition::LegacyReport> = ignored
        .iter()
        .map(script_definition::LegacyArtifact::report)
        .collect();
    Ok(to_value(ListingResponse {
        scripts,
        invalid,
        ignored,
    }))
}

pub(crate) fn summary(archive: &RunArchive, run: &RunRecord, sequence: u64) -> Value {
    to_value(run_summary(archive, run, sequence))
}

fn run_summary(archive: &RunArchive, run: &RunRecord, sequence: u64) -> RunSummary {
    RunSummary {
        run_id: run.run_id.clone(),
        name: run.name.clone(),
        state: run.state,
        cwd: run.cwd.clone(),
        created_at: run.created_at.clone(),
        updated_at: run.updated_at.clone(),
        ended_at: run.ended_at.clone(),
        event_sequence: sequence,
        report: ReportSummary {
            state: run.report.state,
        },
        result: result_summary(archive, run),
        error: run.error.clone(),
    }
}

fn index_summary(entry: &RunIndexEntry) -> IndexRunSummary {
    IndexRunSummary {
        run_id: entry.run_id.clone(),
        name: entry.name.clone(),
        state: entry.state,
        created_at: entry.created_at.clone(),
        ended_at: entry.ended_at.clone(),
    }
}

fn result_summary(archive: &RunArchive, run: &RunRecord) -> Option<ResultSummary> {
    run.result_file.as_ref()?;
    let result = archive.read_result(&run.run_id).ok()?;
    let text = serde_json::to_string(&result.value).unwrap_or_default();
    Some(ResultSummary {
        preview: truncate(&text, RESULT_PREVIEW_BYTES),
        truncated: text.len() > RESULT_PREVIEW_BYTES,
        bytes: result.bytes,
    })
}

fn latest_attempts(activities: &[ActivityRecord]) -> BTreeMap<u32, &ActivityRecord> {
    let mut latest: BTreeMap<u32, &ActivityRecord> = BTreeMap::new();
    for activity in activities {
        match latest.get(&activity.call_index) {
            Some(existing) if existing.attempt > activity.attempt => {}
            _ => {
                latest.insert(activity.call_index, activity);
            }
        }
    }
    latest
}

fn declared_phase_order(archive: &RunArchive, run_id: &str) -> Vec<String> {
    let Ok(source) = archive.read_script(run_id) else {
        return Vec::new();
    };
    let Ok(definition) = ScriptDefinition::parse(source.as_bytes()) else {
        return Vec::new();
    };
    definition
        .meta
        .phases
        .into_iter()
        .map(|phase| phase.title)
        .collect()
}

fn derive_phases(
    activities: &[ActivityRecord],
    latest: &BTreeMap<u32, &ActivityRecord>,
    declared_order: &[String],
) -> Vec<PhaseSummary> {
    let mut by_phase: BTreeMap<&str, Vec<&ActivityRecord>> = BTreeMap::new();
    let mut seen_order: Vec<&str> = Vec::new();
    for activity in latest.values() {
        let Some(title) = activity.phase.as_deref() else {
            continue;
        };
        let entry = by_phase.entry(title).or_default();
        if entry.is_empty() {
            seen_order.push(title);
        }
        entry.push(*activity);
    }

    let mut earliest_start: BTreeMap<&str, &str> = BTreeMap::new();
    for activity in activities {
        let Some(title) = activity.phase.as_deref() else {
            continue;
        };
        earliest_start
            .entry(title)
            .and_modify(|current| {
                if activity.created_at.as_str() < *current {
                    *current = activity.created_at.as_str();
                }
            })
            .or_insert(activity.created_at.as_str());
    }

    let mut ordered: Vec<&str> = Vec::new();
    let mut emitted: BTreeSet<&str> = BTreeSet::new();
    for declared in declared_order {
        if by_phase.contains_key(declared.as_str()) && emitted.insert(declared.as_str()) {
            ordered.push(declared.as_str());
        }
    }
    for seen in seen_order {
        if emitted.insert(seen) {
            ordered.push(seen);
        }
    }

    ordered
        .into_iter()
        .map(|title| {
            let stages = &by_phase[title];
            let total = stages.len();
            let completed = stages
                .iter()
                .filter(|stage| stage.state == ActivityState::Completed)
                .count();
            let failed = stages
                .iter()
                .filter(|stage| matches!(stage.state, ActivityState::Failed | ActivityState::Lost))
                .count();
            let running = stages
                .iter()
                .filter(|stage| stage.state == ActivityState::Running)
                .count();
            let queued = stages
                .iter()
                .filter(|stage| stage.state == ActivityState::Queued)
                .count();
            let cancelled = stages
                .iter()
                .filter(|stage| stage.state == ActivityState::Cancelled)
                .count();
            let all_terminal = stages.iter().all(|stage| terminal(stage.state));
            let state = if running > 0 {
                PhaseState::Running
            } else if queued == total {
                PhaseState::Queued
            } else if queued > 0 {
                PhaseState::Running
            } else if failed > 0 {
                PhaseState::Failed
            } else if cancelled > 0 {
                PhaseState::Cancelled
            } else {
                PhaseState::Completed
            };
            let started_at = earliest_start
                .get(title)
                .copied()
                .or_else(|| stages.iter().map(|s| s.created_at.as_str()).min())
                .unwrap_or_default()
                .to_owned();
            let ended_at = all_terminal
                .then(|| stages.iter().map(|s| s.updated_at.as_str()).max())
                .flatten()
                .map(str::to_owned);
            PhaseSummary {
                title: title.to_owned(),
                state,
                total,
                completed,
                failed,
                running,
                started_at,
                ended_at,
            }
        })
        .collect()
}

fn derive_metrics(
    run: &RunRecord,
    latest: &BTreeMap<u32, &ActivityRecord>,
    phase_count: usize,
) -> RunMetrics {
    let stage_count = latest.len();
    let completed_stage_count = latest
        .values()
        .filter(|stage| stage.state == ActivityState::Completed)
        .count();
    let failed_stage_count = latest
        .values()
        .filter(|stage| matches!(stage.state, ActivityState::Failed | ActivityState::Lost))
        .count();
    let running_stage_count = latest
        .values()
        .filter(|stage| stage.state == ActivityState::Running)
        .count();
    let duration_ms = run
        .ended_at
        .as_deref()
        .and_then(|ended| duration_millis(&run.created_at, ended));
    RunMetrics {
        phase_count,
        stage_count,
        completed_stage_count,
        failed_stage_count,
        running_stage_count,
        max_concurrent_stage_limit: run.limits.max_concurrent_stages,
        duration_ms,
    }
}

fn duration_millis(created_at: &str, ended_at: &str) -> Option<u64> {
    let start: jiff::Timestamp = created_at.parse().ok()?;
    let end: jiff::Timestamp = ended_at.parse().ok()?;
    let millis = end.duration_since(start).as_millis();
    Some(u64::try_from(millis).unwrap_or(0))
}

fn page(
    activities: &[ActivityRecord],
    cursor: Option<&str>,
    limit: Option<u32>,
) -> Result<ActivityPage, WorkflowError> {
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
    let items: Vec<ActivityItem> = shown
        .iter()
        .map(|activity| activity_item(activity))
        .collect();
    let truncated = remaining.len() > shown.len();
    let next_cursor = truncated
        .then(|| shown.last())
        .flatten()
        .map(|activity| format!("{}:{}", activity.call_index, activity.attempt));
    Ok(ActivityPage {
        items,
        next_cursor,
        total: activities.len(),
        truncated,
    })
}

fn activity_item(activity: &ActivityRecord) -> ActivityItem {
    let output = activity.output.as_deref().unwrap_or_default();
    ActivityItem {
        call_index: activity.call_index,
        attempt: activity.attempt,
        label: activity.label.clone(),
        phase: activity.phase.clone(),
        agent: activity.agent.clone(),
        model: activity.model.clone(),
        state: activity.state,
        session_id: activity.session_id.clone(),
        output_preview: truncate(output, OUTPUT_PREVIEW_BYTES),
        output_truncated: output.len() > OUTPUT_PREVIEW_BYTES,
        output_bytes: output.len() as u64,
        error: activity.error.clone(),
        started_at: activity.created_at.clone(),
        ended_at: terminal(activity.state).then(|| activity.updated_at.clone()),
    }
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

fn parse_recent_cursor(cursor: &str) -> Result<(String, String), WorkflowError> {
    let (created_at, run_id) = cursor.split_once('|').ok_or_else(recent_cursor_error)?;
    if created_at.parse::<jiff::Timestamp>().is_err() || !valid_run_id(run_id) {
        return Err(recent_cursor_error());
    }
    Ok((created_at.to_owned(), run_id.to_owned()))
}

fn recent_cursor_error() -> WorkflowError {
    WorkflowError::invalid_params("the cursor must be <created_at>|<run_id>")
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

pub(crate) fn management_caller() -> CallerRef {
    CallerRef {
        session_id: MANAGEMENT_CALLER.into(),
        branch_id: MANAGEMENT_CALLER.into(),
        call_id: MANAGEMENT_CALLER.into(),
    }
}

impl From<ArchiveError> for WorkflowError {
    fn from(error: ArchiveError) -> Self {
        match error {
            ArchiveError::RunNotFound(_) => Self::run_not_found(),
            error => Self::new(error.code(), error.to_string()),
        }
    }
}

impl From<script_definition::ScriptDefinitionError> for WorkflowError {
    fn from(error: script_definition::ScriptDefinitionError) -> Self {
        Self::new(error.code(), error.to_string())
    }
}

impl From<EngineError> for WorkflowError {
    fn from(error: EngineError) -> Self {
        match error {
            EngineError::RunNotFound(_) => Self::run_not_found(),
            error => Self::new(error.code(), error.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run_archive::{
        ACTIVITY_FORMAT, ActivityKind, ActivityRecord, ActivityState, INDEX_FORMAT, RESULT_FILE,
        ReportRecord, ReportState, ResultRecord, RunIndex, RunIndexEntry,
    };
    use crate::script_definition::source_hash;
    use crate::script_events::{EventSink, Events, WorkflowEvent};
    use serde_json::json;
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

    #[test]
    fn status_derives_phases_metrics_and_activity_fields() {
        let product = tempfile::tempdir().unwrap();
        let archive = RunArchive::new(product.path());
        let events = events();
        let script = r#"export const meta = {"schema":"dim.workflow/script/v1","name":"review-changes","description":"Review","phases":[{"title":"Gather"},{"title":"Unused"},{"title":"Verify"}]};
return 1;"#;
        let mut run = RunRecord::new(
            "run-phases",
            "review-changes",
            RunSource::Submit,
            StartedBy::Tool,
            product.path().to_str().unwrap(),
            CallerRef {
                session_id: "session-1".into(),
                branch_id: "branch-1".into(),
                call_id: "call-1".into(),
            },
            ScriptSnapshot::new(source_hash(script.as_bytes())),
        );
        run.created_at = "2026-12-01T00:00:00.000Z".into();
        run.updated_at = "2026-12-01T00:00:06.000Z".into();
        archive.create_run(&run, script, "{}").unwrap();

        let mut verify_attempt_0 = queued_activity(&run.run_id, 0);
        verify_attempt_0.phase = Some("Verify".into());
        verify_attempt_0.state = ActivityState::Failed;
        verify_attempt_0.created_at = "2026-12-01T00:00:01.000Z".into();
        verify_attempt_0.updated_at = "2026-12-01T00:00:02.000Z".into();
        archive.write_activity(&verify_attempt_0).unwrap();

        let mut verify_attempt_1 = queued_activity(&run.run_id, 0);
        verify_attempt_1.attempt = 1;
        verify_attempt_1.submission_id = format!("{}:0:1", run.run_id);
        verify_attempt_1.phase = Some("Verify".into());
        verify_attempt_1.agent = Some("reviewer".into());
        verify_attempt_1.model = Some(ModelId {
            provider_id: "openai".into(),
            model_id: "gpt-5".into(),
        });
        verify_attempt_1.state = ActivityState::Completed;
        verify_attempt_1.output = Some("verified ok".into());
        verify_attempt_1.created_at = "2026-12-01T00:00:03.000Z".into();
        verify_attempt_1.updated_at = "2026-12-01T00:00:05.000Z".into();
        archive.write_activity(&verify_attempt_1).unwrap();

        let mut gather = queued_activity(&run.run_id, 1);
        gather.phase = Some("Gather".into());
        gather.state = ActivityState::Completed;
        gather.output = Some("gathered".into());
        gather.created_at = "2026-12-01T00:00:02.000Z".into();
        gather.updated_at = "2026-12-01T00:00:04.000Z".into();
        archive.write_activity(&gather).unwrap();

        let mut extra = queued_activity(&run.run_id, 2);
        extra.phase = Some("Extra".into());
        extra.state = ActivityState::Running;
        extra.session_id = Some("stage-session-2".into());
        extra.created_at = "2026-12-01T00:00:04.000Z".into();
        extra.updated_at = "2026-12-01T00:00:06.000Z".into();
        archive.write_activity(&extra).unwrap();

        let mut unphased = queued_activity(&run.run_id, 3);
        unphased.state = ActivityState::Completed;
        unphased.output = Some("unphased".into());
        unphased.created_at = "2026-12-01T00:00:04.500Z".into();
        unphased.updated_at = "2026-12-01T00:00:05.500Z".into();
        archive.write_activity(&unphased).unwrap();

        let running_status = status(&archive, &events, &run.run_id, None, None, None).unwrap();
        let phases = running_status["phases"].as_array().unwrap();
        let titles: Vec<&str> = phases
            .iter()
            .map(|phase| phase["title"].as_str().unwrap())
            .collect();
        assert_eq!(titles, vec!["Gather", "Verify", "Extra"]);
        assert_eq!(
            phases[0],
            json!({
                "title": "Gather",
                "state": "completed",
                "total": 1,
                "completed": 1,
                "failed": 0,
                "running": 0,
                "started_at": "2026-12-01T00:00:02.000Z",
                "ended_at": "2026-12-01T00:00:04.000Z"
            })
        );
        assert_eq!(
            phases[1],
            json!({
                "title": "Verify",
                "state": "completed",
                "total": 1,
                "completed": 1,
                "failed": 0,
                "running": 0,
                "started_at": "2026-12-01T00:00:01.000Z",
                "ended_at": "2026-12-01T00:00:05.000Z"
            })
        );
        assert_eq!(
            phases[2],
            json!({
                "title": "Extra",
                "state": "running",
                "total": 1,
                "completed": 0,
                "failed": 0,
                "running": 1,
                "started_at": "2026-12-01T00:00:04.000Z",
                "ended_at": Value::Null
            })
        );
        assert_eq!(
            running_status["metrics"],
            json!({
                "phase_count": 3,
                "stage_count": 4,
                "completed_stage_count": 3,
                "failed_stage_count": 0,
                "running_stage_count": 1,
                "max_concurrent_stage_limit": 8
            })
        );
        assert!(
            running_status["metrics"].get("duration_ms").is_none(),
            "running runs omit duration_ms"
        );

        let items = running_status["activities"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 5);
        assert!(items[0].get("agent").is_none());
        assert!(items[0].get("model").is_none());
        assert_eq!(items[0]["output_bytes"], json!(0));
        assert_eq!(items[1]["agent"], json!("reviewer"));
        assert_eq!(
            items[1]["model"],
            json!({"providerId": "openai", "modelId": "gpt-5"})
        );
        assert_eq!(items[1]["output_bytes"], json!("verified ok".len()));

        run.state = RunState::Completed;
        run.result_file = Some(RESULT_FILE.to_string());
        run.ended_at = Some("2026-12-01T00:00:12.500Z".into());
        run.updated_at = "2026-12-01T00:00:12.500Z".into();
        archive
            .write_result(&ResultRecord::new(&run.run_id, json!({"ok": true})).unwrap())
            .unwrap();
        archive.write_run(&run).unwrap();

        let completed_status = status(&archive, &events, &run.run_id, None, None, None).unwrap();
        assert_eq!(completed_status["metrics"]["duration_ms"], json!(12_500));
    }

    fn caller(session_id: &str) -> Caller {
        Caller {
            session_id: session_id.into(),
            branch_id: "branch-1".into(),
            call_id: "call-1".into(),
            cwd: "/workspace".into(),
        }
    }

    fn read_at(
        archive: &RunArchive,
        run_id: &str,
        call_index: Option<u32>,
        attempt: Option<u32>,
        offset: Option<u64>,
        viewer: &Caller,
    ) -> Result<ReadOutput, WorkflowError> {
        read(
            archive,
            ReadRun {
                run_id: run_id.into(),
                call_index,
                attempt,
                offset,
            },
            Some(viewer),
        )
    }

    #[test]
    fn a_read_slices_multi_byte_text_on_character_boundaries_and_joins_back() {
        let product = tempfile::tempdir().unwrap();
        let archive = RunArchive::new(product.path());
        let mut run = running_run(&archive, product.path());
        let mut stage = queued_activity(&run.run_id, 0);
        stage.state = ActivityState::Completed;
        stage.output = Some("é".repeat(3));
        archive.write_activity(&stage).unwrap();
        let mut retry = queued_activity(&run.run_id, 0);
        retry.attempt = 1;
        retry.submission_id = format!("{}:0:1", run.run_id);
        retry.state = ActivityState::Completed;
        retry.output = Some("最新".into());
        archive.write_activity(&retry).unwrap();
        let mut empty = queued_activity(&run.run_id, 1);
        empty.state = ActivityState::Completed;
        empty.output = Some(String::new());
        archive.write_activity(&empty).unwrap();
        let mut full = queued_activity(&run.run_id, 2);
        full.state = ActivityState::Completed;
        full.output = Some("a".repeat(MAX_STAGE_OUTPUT_BYTES));
        archive.write_activity(&full).unwrap();

        let viewer = caller("session-1");
        let latest = read_at(&archive, &run.run_id, Some(0), None, None, &viewer).unwrap();
        assert_eq!(latest.attempt, Some(1));
        assert_eq!(latest.content, "最新");
        assert_eq!(latest.offset, 0);
        assert_eq!(latest.total_bytes, "最新".len() as u64);
        assert_eq!(latest.next_offset, None);

        let first = read_at(&archive, &run.run_id, Some(0), Some(0), None, &viewer).unwrap();
        assert_eq!(first.content, "ééé");

        let empty_read = read_at(&archive, &run.run_id, Some(1), None, None, &viewer).unwrap();
        assert_eq!(empty_read.content, "");
        assert_eq!(empty_read.total_bytes, 0);
        assert_eq!(empty_read.next_offset, None);

        let full_read = read_at(&archive, &run.run_id, Some(2), None, None, &viewer).unwrap();
        assert_eq!(full_read.content.len(), MAX_STAGE_OUTPUT_BYTES);
        assert_eq!(full_read.next_offset, None);

        run.state = RunState::Completed;
        run.result_file = Some(RESULT_FILE.to_string());
        run.ended_at = Some(now());
        run.updated_at = now();
        let text = "中".repeat(12_000);
        archive
            .write_result(&ResultRecord::new(&run.run_id, json!(&text)).unwrap())
            .unwrap();
        archive.write_run(&run).unwrap();
        let joined = collect_reads(&archive, &run.run_id, &viewer);
        assert_eq!(joined, serde_json::to_string(&text).unwrap());
        assert!(joined.len() > MAX_STAGE_OUTPUT_BYTES);
        let tail = read_at(
            &archive,
            &run.run_id,
            None,
            None,
            Some(joined.len() as u64),
            &viewer,
        )
        .unwrap();
        assert_eq!(tail.content, "");
        assert_eq!(tail.offset, joined.len() as u64);
        assert_eq!(tail.next_offset, None);
    }

    fn collect_reads(archive: &RunArchive, run_id: &str, viewer: &Caller) -> String {
        let mut joined = String::new();
        let mut offset = 0;
        loop {
            let output = read_at(archive, run_id, None, None, Some(offset), viewer).unwrap();
            joined.push_str(&output.content);
            match output.next_offset {
                Some(next) => offset = next,
                None => return joined,
            }
        }
    }

    #[test]
    fn phase_states_distinguish_queued_failed_and_cancelled() {
        let product = tempfile::tempdir().unwrap();
        let archive = RunArchive::new(product.path());
        let events = events();
        let run = running_run(&archive, product.path());

        let mut queued = queued_activity(&run.run_id, 0);
        queued.phase = Some("Queued".into());
        archive.write_activity(&queued).unwrap();

        let mut failed = queued_activity(&run.run_id, 1);
        failed.phase = Some("Failed".into());
        failed.state = ActivityState::Failed;
        archive.write_activity(&failed).unwrap();

        let mut cancelled = queued_activity(&run.run_id, 2);
        cancelled.phase = Some("Cancelled".into());
        cancelled.state = ActivityState::Cancelled;
        archive.write_activity(&cancelled).unwrap();

        let value = status(&archive, &events, &run.run_id, None, None, None).unwrap();
        let phases = value["phases"].as_array().unwrap();
        assert_eq!(phases[0]["state"], json!("queued"));
        assert!(phases[0]["ended_at"].is_null());
        assert_eq!(phases[1]["state"], json!("failed"));
        assert_eq!(phases[1]["failed"], json!(1));
        assert!(phases[1]["ended_at"].is_string());
        assert_eq!(phases[2]["state"], json!("cancelled"));
        assert!(phases[2]["ended_at"].is_string());
    }

    #[test]
    fn a_read_names_unknown_and_invisible_runs_alike_and_explains_missing_output() {
        let product = tempfile::tempdir().unwrap();
        let archive = RunArchive::new(product.path());
        let mut run = running_run(&archive, product.path());
        let viewer = caller("session-1");
        let other = caller("session-2");
        let unknown = read_at(&archive, "run-missing", None, None, None, &viewer).unwrap_err();
        let invisible = read_at(&archive, &run.run_id, None, None, None, &other).unwrap_err();
        assert_eq!(unknown, WorkflowError::run_not_found());
        assert_eq!(invisible, unknown);

        let no_result = read_at(&archive, &run.run_id, None, None, None, &viewer).unwrap_err();
        assert_eq!(no_result.code, "output_unavailable");
        assert!(
            no_result.message.contains("running"),
            "{}",
            no_result.message
        );

        let mut stage = queued_activity(&run.run_id, 0);
        stage.state = ActivityState::Completed;
        stage.output = Some("finished".into());
        archive.write_activity(&stage).unwrap();
        let mut pending = queued_activity(&run.run_id, 1);
        pending.state = ActivityState::Running;
        pending.session_id = Some("stage-session".into());
        archive.write_activity(&pending).unwrap();
        let stage_read = read_at(&archive, &run.run_id, Some(0), None, None, &viewer).unwrap();
        assert_eq!(stage_read.content, "finished");
        let running = read_at(&archive, &run.run_id, Some(1), None, None, &viewer).unwrap_err();
        assert_eq!(running.code, "output_unavailable");
        let missing = read_at(&archive, &run.run_id, Some(9), None, None, &viewer).unwrap_err();
        assert_eq!(missing.code, "activity_not_found");

        run.state = RunState::Completed;
        run.result_file = Some(RESULT_FILE.to_string());
        run.ended_at = Some(now());
        run.updated_at = now();
        archive.write_run(&run).unwrap();
        let missing_result = read_at(&archive, &run.run_id, None, None, None, &viewer).unwrap_err();
        assert_eq!(missing_result.code, "invalid_data");
        let degraded = queued_activity(&run.run_id, 2);
        archive.write_activity(&degraded).unwrap();
        std::fs::write(
            archive.activity_file(&run.run_id, 2, 0).unwrap(),
            b"not json",
        )
        .unwrap();
        let broken = read_at(&archive, &run.run_id, Some(2), None, None, &viewer).unwrap_err();
        assert_eq!(broken.code, "invalid_data");
        let readable = read_at(&archive, &run.run_id, Some(0), None, None, &viewer).unwrap();
        assert_eq!(readable.content, "finished");
        for message in [&missing_result.message, &broken.message, &running.message] {
            assert!(!message.contains('/'), "{message}");
        }
    }

    #[test]
    fn a_damaged_run_record_reads_as_a_missing_run_for_a_session() {
        let product = tempfile::tempdir().unwrap();
        let archive = RunArchive::new(product.path());
        let events = events();
        let run = running_run(&archive, product.path());
        let starter = caller("session-1");
        let other = caller("session-2");
        let path = archive.run_file(&run.run_id).unwrap();
        let mut rejected = run.clone();
        rejected.state = RunState::Completed;
        rejected.ended_at = Some(now());
        rejected.updated_at = now();
        for (bytes, reason) in [
            (b"{".to_vec(), "run record must be JSON"),
            (
                serde_json::to_vec(&rejected).unwrap(),
                "a completed run must have a result file",
            ),
        ] {
            std::fs::write(&path, &bytes).unwrap();
            let missing = read_at(&archive, "run-missing", None, None, None, &starter).unwrap_err();
            assert_eq!(missing, WorkflowError::run_not_found());
            for viewer in [&starter, &other] {
                let status_error =
                    status(&archive, &events, &run.run_id, None, None, Some(viewer)).unwrap_err();
                assert_eq!(status_error, missing, "{reason}");
                let read_error =
                    read_at(&archive, &run.run_id, None, None, None, viewer).unwrap_err();
                assert_eq!(read_error, missing, "{reason}");
            }
            let status_error =
                status(&archive, &events, &run.run_id, None, None, None).unwrap_err();
            assert_eq!(status_error.code, "invalid_data", "{reason}");
            assert!(
                status_error.message.contains(reason),
                "{}",
                status_error.message
            );
            let read_error = read(
                &archive,
                ReadRun {
                    run_id: run.run_id.clone(),
                    call_index: None,
                    attempt: None,
                    offset: None,
                },
                None,
            )
            .unwrap_err();
            assert_eq!(read_error.code, "invalid_data", "{reason}");
            assert!(
                read_error.message.contains(reason),
                "{}",
                read_error.message
            );
            assert!(!read_error.message.contains('/'), "{}", read_error.message);
        }

        let malformed = read_at(&archive, "run/1", None, None, None, &starter).unwrap_err();
        assert_eq!(malformed.code, "invalid_data");
        assert!(
            malformed.message.contains("invalid run id"),
            "{}",
            malformed.message
        );
    }

    #[test]
    fn a_read_rejects_malformed_offsets_and_attempts_without_a_stage() {
        let product = tempfile::tempdir().unwrap();
        let archive = RunArchive::new(product.path());
        let mut run = running_run(&archive, product.path());
        run.state = RunState::Completed;
        run.result_file = Some(RESULT_FILE.to_string());
        run.ended_at = Some(now());
        run.updated_at = now();
        archive
            .write_result(&ResultRecord::new(&run.run_id, json!("é".repeat(10))).unwrap())
            .unwrap();
        archive.write_run(&run).unwrap();
        let viewer = caller("session-1");
        for (call_index, attempt, offset) in [
            (None, Some(0), None),
            (Some(MAX_CALL_INDEX + 1), None, None),
            (Some(0), Some(MAX_ATTEMPT + 1), None),
            (None, None, Some(2)),
            (None, None, Some(4)),
            (None, None, Some(23)),
            (None, None, Some(u64::MAX)),
        ] {
            let error =
                read_at(&archive, &run.run_id, call_index, attempt, offset, &viewer).unwrap_err();
            assert_eq!(
                error.code, "invalid_params",
                "{call_index:?} {attempt:?} {offset:?}"
            );
        }
    }

    #[test]
    fn recent_paginates_with_cursor_and_rejects_invalid_cursor() {
        let product = tempfile::tempdir().unwrap();
        let archive = RunArchive::new(product.path());
        let events = events();
        archive
            .write_index(&RunIndex {
                format: INDEX_FORMAT.into(),
                runs: vec![
                    RunIndexEntry {
                        run_id: "run-4".into(),
                        name: "review-changes".into(),
                        state: RunState::Completed,
                        created_at: "2026-12-02T00:00:03.000Z".into(),
                        ended_at: Some("2026-12-02T00:00:04.000Z".into()),
                    },
                    RunIndexEntry {
                        run_id: "run-3".into(),
                        name: "review-changes".into(),
                        state: RunState::Completed,
                        created_at: "2026-12-02T00:00:02.000Z".into(),
                        ended_at: Some("2026-12-02T00:00:03.000Z".into()),
                    },
                    RunIndexEntry {
                        run_id: "run-2".into(),
                        name: "review-changes".into(),
                        state: RunState::Completed,
                        created_at: "2026-12-02T00:00:02.000Z".into(),
                        ended_at: Some("2026-12-02T00:00:03.000Z".into()),
                    },
                    RunIndexEntry {
                        run_id: "run-1".into(),
                        name: "review-changes".into(),
                        state: RunState::Completed,
                        created_at: "2026-12-02T00:00:01.000Z".into(),
                        ended_at: Some("2026-12-02T00:00:02.000Z".into()),
                    },
                ],
            })
            .unwrap();

        let page1 = recent(&archive, &events, None, Some(2), None).unwrap();
        assert_eq!(page1["total"], json!(4));
        assert_eq!(page1["truncated"], json!(true));
        let ids1: Vec<&str> = page1["runs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["run_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids1, vec!["run-4", "run-3"]);
        let cursor1 = page1["next_cursor"].as_str().unwrap();

        let page2 = recent(&archive, &events, Some(cursor1), Some(2), None).unwrap();
        assert_eq!(page2["total"], json!(4));
        assert_eq!(page2["truncated"], json!(false));
        assert!(page2["next_cursor"].is_null());
        let ids2: Vec<&str> = page2["runs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["run_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids2, vec!["run-2", "run-1"]);

        for invalid in [
            "bad",
            "not-a-timestamp|run-1",
            "2026-12-02T00:00:01.000Z|../escape",
        ] {
            let error = recent(&archive, &events, Some(invalid), Some(2), None).unwrap_err();
            assert_eq!(error.code, "invalid_params", "{invalid}");
        }
    }
}
