#![cfg(unix)]

use dim_workflow::run_archive::{
    ACTIVITY_FORMAT, ActivityKind, ActivityRecord, ActivityState, CallerRef, INDEX_FORMAT,
    MAX_INDEX_RUNS, RESULT_FILE, ReportRecord, ReportState, ReportTarget, ResultRecord, RunArchive,
    RunIndex, RunIndexEntry, RunLimits, RunRecord, RunSource, RunState, SCRIPT_FILE,
    ScriptSnapshot, StartedBy, activity_file_name, now, parse_activity_file_name, valid_run_id,
};
use dim_workflow::script_definition::{
    self, EnabledConfig, EnabledStore, LegacyArtifact, MAX_ARGS_BYTES, MAX_BODY_BYTES,
    MAX_META_BYTES, MAX_SOURCE_BYTES, ScriptDefinition, ScriptDefinitionError, project_script_path,
    source_hash, user_script_path,
};
use dim_workflow::script_engine::{
    RunEngine, StageError, StageFuture, StageLaunch, StageReference, StageRequest, StageRunner,
    StageSession,
};
use dim_workflow::script_events::{EventSink, EventType, Events, WorkflowEvent};
use dim_workflow::script_owner::recover_archive;
use dim_workflow::script_report::Reports;
use rutis_bridge::session::{HostDispatch, Reply as DispatchReply, Value as RpcValue};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const CREATED: &str = "2026-12-02T00:00:00.000Z";
const LATER: &str = "2026-12-02T00:00:01.000Z";

/// A runner whose starting branch is present; recovery never launches a stage.
struct RecoveryRunner;

impl StageRunner for RecoveryRunner {
    fn launch<'a>(
        &'a self,
        _request: StageRequest,
        _prior: Option<StageReference>,
        _cancel: CancellationToken,
    ) -> StageFuture<'a, StageLaunch> {
        Box::pin(async { unreachable!("recovery does not launch stages") })
    }

    fn deliver<'a>(
        &'a self,
        _request: StageRequest,
        _session: StageSession,
        _cancel: CancellationToken,
    ) -> StageFuture<'a, Result<(), StageError>> {
        Box::pin(async { unreachable!("recovery does not deliver stage input") })
    }

    fn settle<'a>(
        &'a self,
        _session: StageSession,
        _cancel: CancellationToken,
    ) -> StageFuture<'a, Result<String, StageError>> {
        Box::pin(async { unreachable!("recovery does not settle stages") })
    }
}

/// Keeps the events one process publishes, so recovery's tracking can be read.
#[derive(Default)]
struct Recorded {
    events: Mutex<Vec<WorkflowEvent>>,
}

impl Recorded {
    fn events(&self) -> Vec<WorkflowEvent> {
        self.events.lock().unwrap().clone()
    }
}

impl EventSink for Recorded {
    fn emit(&self, _session_id: &str, event: &WorkflowEvent) {
        self.events.lock().unwrap().push(event.clone());
    }
}

fn meta() -> Value {
    json!({
        "schema": "dim.workflow/script/v1",
        "name": "review-changes",
        "description": "Review changed files"
    })
}

fn source_with(meta: &Value, body: &str) -> Vec<u8> {
    format!(
        "export const meta = {};\n{body}",
        serde_json::to_string(meta).unwrap()
    )
    .into_bytes()
}

fn parse_error(bytes: &[u8]) -> ScriptDefinitionError {
    ScriptDefinition::parse(bytes).unwrap_err()
}

fn caller() -> CallerRef {
    CallerRef {
        session_id: "session-1".into(),
        branch_id: "branch-1".into(),
        call_id: "call-1".into(),
    }
}

fn record(run_id: &str, script: &str) -> RunRecord {
    let mut run = RunRecord::new(
        run_id,
        "review-changes",
        RunSource::Submit,
        StartedBy::Tool,
        "/workspace",
        caller(),
        ScriptSnapshot::new(source_hash(script.as_bytes())),
    );
    run.created_at = CREATED.into();
    run.updated_at = CREATED.into();
    run
}

fn activity(run_id: &str, call_index: u32, attempt: u32) -> ActivityRecord {
    ActivityRecord {
        format: ACTIVITY_FORMAT.into(),
        run_id: run_id.into(),
        call_index,
        attempt,
        kind: ActivityKind::Stage,
        label: Some(format!("review:{call_index}")),
        phase: Some("Review".into()),
        agent: None,
        model: None,
        tools: None,
        skills: None,
        input_hash: source_hash(format!("prompt-{call_index}").as_bytes()),
        state: ActivityState::Queued,
        session_id: None,
        submission_id: format!("{run_id}:{call_index}:{attempt}"),
        launch_reserved: false,
        input_event_id: None,
        output: None,
        error: None,
        created_at: now(),
        updated_at: now(),
    }
}

const SCRIPT: &str = "export const meta = {\"schema\":\"dim.workflow/script/v1\",\"name\":\"review-changes\",\"description\":\"Review\"};\nreturn 1;";

#[test]
fn script_meta_and_body_are_split_without_execution() {
    let meta = json!({
        "schema": "dim.workflow/script/v1",
        "name": "review-changes",
        "description": "Review changed files",
        "phases": [
            {"title": "Review"},
            {"title": "Verify", "detail": "Check the result"}
        ],
        "when_to_use": "Before a release"
    });
    let body = "const files = args.files;\nreturn { files };\n";
    let source = source_with(&meta, body);
    let script = ScriptDefinition::parse(&source).unwrap();

    assert_eq!(script.meta.name, "review-changes");
    assert_eq!(script.meta.description, "Review changed files");
    assert_eq!(script.meta.phases[0].title, "Review");
    assert_eq!(
        script.meta.phases[1].detail.as_deref(),
        Some("Check the result")
    );
    assert_eq!(script.meta.when_to_use.as_deref(), Some("Before a release"));
    assert_eq!(script.body(), body);
    assert_eq!(script.source, String::from_utf8(source.clone()).unwrap());
    assert_eq!(script.source_hash, source_hash(&source));

    let with_brace = json!({
        "schema": "dim.workflow/script/v1",
        "name": "review",
        "description": "Close } and open { here"
    });
    let parsed = ScriptDefinition::parse(&source_with(&with_brace, "return 2;")).unwrap();
    assert_eq!(parsed.body(), "return 2;");
}

#[test]
fn script_meta_must_be_the_first_statement_and_strict_json() {
    let meta = meta();
    let mut commented = b"// leading comment\n".to_vec();
    commented.extend_from_slice(&source_with(&meta, "return 1;"));
    assert_eq!(parse_error(&commented).code(), "invalid_meta");

    let single_quotes = b"export const meta = {'schema':'dim.workflow/script/v1'};\nreturn 1;";
    assert_eq!(parse_error(single_quotes).code(), "invalid_meta");

    let trailing_comma = b"export const meta = {\"schema\":\"dim.workflow/script/v1\",\"name\":\"review\",\"description\":\"Review\",};\nreturn 1;";
    assert_eq!(parse_error(trailing_comma).code(), "invalid_meta");

    let unclosed = b"export const meta = {\"schema\":\"dim.workflow/script/v1\"\nreturn 1;";
    assert_eq!(parse_error(unclosed).code(), "invalid_meta");

    let mut bom = b"\xEF\xBB\xBF".to_vec();
    bom.extend_from_slice(&source_with(&meta, "return 1;"));
    assert_eq!(parse_error(&bom).code(), "invalid_script");

    assert_eq!(
        parse_error(b"export const metadata = {};").code(),
        "invalid_meta"
    );
}

#[test]
fn script_meta_validation_rejects_bad_fields() {
    let mut wrong_schema = meta();
    wrong_schema["schema"] = json!("dim.workflow/script/v2");
    assert_eq!(
        parse_error(&source_with(&wrong_schema, "return 1;")).code(),
        "invalid_meta"
    );

    let mut upper_name = meta();
    upper_name["name"] = json!("Review");
    assert_eq!(
        parse_error(&source_with(&upper_name, "return 1;")).code(),
        "invalid_meta"
    );

    let mut empty_description = meta();
    empty_description["description"] = json!("");
    assert_eq!(
        parse_error(&source_with(&empty_description, "return 1;")).code(),
        "invalid_meta"
    );

    let mut duplicate_titles = meta();
    duplicate_titles["phases"] = json!([{"title": "Review"}, {"title": "Review"}]);
    assert_eq!(
        parse_error(&source_with(&duplicate_titles, "return 1;")).code(),
        "invalid_meta"
    );

    let mut too_many_phases = meta();
    too_many_phases["phases"] = Value::Array(
        (0..33)
            .map(|index| json!({"title": format!("phase-{index}")}))
            .collect(),
    );
    assert_eq!(
        parse_error(&source_with(&too_many_phases, "return 1;")).code(),
        "invalid_meta"
    );

    let mut long_title = meta();
    long_title["phases"] = json!([{"title": "a".repeat(65)}]);
    assert_eq!(
        parse_error(&source_with(&long_title, "return 1;")).code(),
        "invalid_meta"
    );

    let mut empty_when_to_use = meta();
    empty_when_to_use["when_to_use"] = json!("");
    assert_eq!(
        parse_error(&source_with(&empty_when_to_use, "return 1;")).code(),
        "invalid_meta"
    );

    let mut unknown_field = meta();
    unknown_field["extra"] = json!(true);
    assert_eq!(
        parse_error(&source_with(&unknown_field, "return 1;")).code(),
        "invalid_meta"
    );
}

#[test]
fn script_and_argument_limits_are_enforced() {
    let meta = meta();
    let long_body = "a".repeat(MAX_BODY_BYTES + 1);
    assert_eq!(
        parse_error(&source_with(&meta, &long_body)).code(),
        "limit_exceeded"
    );

    let mut huge_meta = meta.clone();
    huge_meta["extra"] = json!("a".repeat(MAX_META_BYTES));
    assert_eq!(
        parse_error(&source_with(&huge_meta, "return 1;")).code(),
        "limit_exceeded"
    );

    let mut huge_source = source_with(&meta, &"a".repeat(MAX_BODY_BYTES));
    huge_source.extend(vec![b' '; MAX_SOURCE_BYTES]);
    assert_eq!(parse_error(&huge_source).code(), "limit_exceeded");

    let accepted = source_with(&meta, &"a".repeat(MAX_BODY_BYTES));
    assert!(ScriptDefinition::parse(&accepted).is_ok());

    let large_args = json!({"files": "a".repeat(MAX_ARGS_BYTES)});
    assert_eq!(
        script_definition::args_json(&large_args)
            .unwrap_err()
            .code(),
        "limit_exceeded"
    );
    assert_eq!(
        script_definition::args_json(&json!({"files": ["src/a.ts"]})).unwrap(),
        "{\"files\":[\"src/a.ts\"]}"
    );
}

#[test]
fn saved_script_paths_are_resolved_per_source() {
    assert_eq!(
        user_script_path(Path::new("/product"), "review-changes").unwrap(),
        PathBuf::from("/product/workflow/scripts/review-changes.js")
    );
    assert_eq!(
        project_script_path(Path::new("/workspace"), "review-changes").unwrap(),
        PathBuf::from("/workspace/.dimcode/workflows/review-changes.js")
    );
    for name in ["", "../escape", "Uppercase", "trailing_"] {
        assert!(user_script_path(Path::new("/product"), name).is_err());
    }
    assert!(project_script_path(Path::new("relative"), "review").is_err());
    assert_eq!(
        user_script_path(Path::new("/product"), &"a".repeat(64))
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap(),
        format!("{}.js", "a".repeat(64))
    );
}

#[test]
fn enabled_config_round_trips_per_workspace() {
    let home = tempfile::tempdir().unwrap();
    let store = EnabledStore::new(home.path());
    let empty = store.read().unwrap();
    assert_eq!(empty, EnabledConfig::default());
    assert!(!empty.is_enabled("/workspace/a", "review"));

    let configured = store
        .set(Path::new("/workspace/a"), "review", true, None)
        .unwrap();
    assert_eq!(configured.revision, 1);
    assert!(configured.is_enabled("/workspace/a", "review"));
    assert!(store.read().unwrap().is_enabled("/workspace/a", "review"));

    let configured = store
        .set(Path::new("/workspace/a"), "lint", true, Some(1))
        .unwrap();
    assert_eq!(configured.revision, 2);
    assert_eq!(
        configured.project.get("/workspace/a").unwrap(),
        &vec!["lint".to_string(), "review".to_string()]
    );

    let unchanged = store
        .set(Path::new("/workspace/a"), "review", true, Some(2))
        .unwrap();
    assert_eq!(unchanged.revision, 2);

    let configured = store
        .set(Path::new("/workspace/b"), "review", true, Some(2))
        .unwrap();
    assert_eq!(configured.revision, 3);
    assert!(configured.is_enabled("/workspace/b", "review"));
    assert!(configured.is_enabled("/workspace/a", "review"));

    let configured = store
        .set(Path::new("/workspace/a"), "lint", false, Some(3))
        .unwrap();
    assert_eq!(configured.revision, 4);
    assert_eq!(
        configured.project.get("/workspace/a").unwrap(),
        &vec!["review".to_string()]
    );
    let configured = store
        .set(Path::new("/workspace/a"), "review", false, Some(4))
        .unwrap();
    assert!(!configured.project.contains_key("/workspace/a"));

    let written: Value =
        serde_json::from_str(&std::fs::read_to_string(store.path()).unwrap()).unwrap();
    assert_eq!(written["format"], json!("dim.workflow.enabled/v1"));
    assert_eq!(written["revision"], json!(5));
}

#[test]
fn enabled_config_reports_corruption_and_revision_conflicts() {
    let home = tempfile::tempdir().unwrap();
    let store = EnabledStore::new(home.path());
    store
        .set(Path::new("/workspace/a"), "review", true, None)
        .unwrap();

    assert_eq!(
        store
            .set(Path::new("/workspace/a"), "lint", true, Some(0))
            .unwrap_err()
            .code(),
        "conflict"
    );
    assert!(
        store
            .set(Path::new("relative"), "lint", true, None)
            .is_err()
    );
    assert!(
        store
            .set(Path::new("/workspace/a"), "../lint", true, None)
            .is_err()
    );

    std::fs::write(store.path(), b"{").unwrap();
    assert_eq!(store.read().unwrap_err().code(), "invalid_data");

    std::fs::write(
        store.path(),
        br#"{"format":"other","revision":1,"project":{}}"#,
    )
    .unwrap();
    assert_eq!(store.read().unwrap_err().code(), "invalid_data");

    std::fs::write(
        store.path(),
        br#"{"format":"dim.workflow.enabled/v1","revision":1,"project":{"relative":["review"]}}"#,
    )
    .unwrap();
    assert_eq!(store.read().unwrap_err().code(), "invalid_data");

    std::fs::write(
        store.path(),
        br#"{"format":"dim.workflow.enabled/v1","revision":1,"project":{"/workspace":["review","review"]}}"#,
    )
    .unwrap();
    assert_eq!(store.read().unwrap_err().code(), "invalid_data");
}

#[test]
fn run_directory_layout_and_snapshots() {
    let home = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(home.path());
    let run = record("run-1", SCRIPT);

    assert_eq!(
        archive.run_file("run-1").unwrap(),
        home.path().join("workflow/runs/run-1/run.json")
    );
    assert_eq!(
        archive.script_file("run-1").unwrap(),
        home.path().join("workflow/runs/run-1/script.js")
    );
    assert_eq!(
        archive.activity_file("run-1", 3, 0).unwrap(),
        home.path()
            .join("workflow/runs/run-1/activities/000003-00.json")
    );

    archive.create_run(&run, SCRIPT, "{}").unwrap();
    assert!(archive.run_file("run-1").unwrap().is_file());
    assert_eq!(archive.read_run("run-1").unwrap(), run);
    assert_eq!(archive.read_script("run-1").unwrap(), SCRIPT);
    assert_eq!(archive.read_args("run-1").unwrap(), "{}");

    assert_eq!(
        archive.create_run(&run, SCRIPT, "{}").unwrap_err().code(),
        "invalid_data"
    );

    let mut mismatched = record("run-2", SCRIPT);
    mismatched.snapshot.source_hash = source_hash(b"another script");
    assert_eq!(
        archive
            .create_run(&mismatched, SCRIPT, "{}")
            .unwrap_err()
            .code(),
        "invalid_data"
    );
    assert!(!archive.run_dir("run-2").unwrap().exists());

    assert_eq!(
        archive.read_run("../run").unwrap_err().code(),
        "invalid_data"
    );
    assert!(!valid_run_id("run/1"));
    assert!(valid_run_id("run_1-2"));
}

#[test]
fn run_records_are_validated_at_the_boundary() {
    let home = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(home.path());

    assert_eq!(
        archive.read_run("run-1").unwrap_err().code(),
        "run_not_found"
    );

    let run = record("run-1", SCRIPT);
    archive.create_run(&run, SCRIPT, "{}").unwrap();

    std::fs::write(archive.run_file("run-1").unwrap(), b"{").unwrap();
    assert_eq!(
        archive.read_run("run-1").unwrap_err().code(),
        "invalid_data"
    );

    let mut completed = record("run-1", SCRIPT);
    completed.state = RunState::Completed;
    assert_eq!(
        archive.write_run(&completed).unwrap_err().code(),
        "invalid_data"
    );

    completed.ended_at = Some(LATER.into());
    completed.result_file = Some(RESULT_FILE.into());
    archive.write_run(&completed).unwrap();
    assert_eq!(
        archive.read_run("run-1").unwrap().state,
        RunState::Completed
    );

    std::fs::remove_file(archive.script_file("run-1").unwrap()).unwrap();
    assert_eq!(
        archive.read_script("run-1").unwrap_err().code(),
        "invalid_data"
    );
}

#[test]
fn activities_are_written_and_listed_in_call_order() {
    let home = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(home.path());
    archive
        .create_run(&record("run-1", SCRIPT), SCRIPT, "{}")
        .unwrap();

    assert_eq!(activity_file_name(0, 0).unwrap(), "000000-00.json");
    assert_eq!(parse_activity_file_name("000123-00.json"), Some((123, 0)));
    assert_eq!(parse_activity_file_name("000123-0.json"), None);
    assert_eq!(parse_activity_file_name("000123-00.json.tmp"), None);
    assert_eq!(
        activity_file_name(1_000_000, 0).unwrap_err().code(),
        "invalid_data"
    );

    let second = activity("run-1", 1, 0);
    let first = activity("run-1", 0, 0);
    archive.write_activity(&second).unwrap();
    archive.write_activity(&first).unwrap();
    assert!(archive.activity_file("run-1", 1, 0).unwrap().is_file());
    assert_eq!(archive.read_activity("run-1", 0, 0).unwrap(), first);

    let listed = archive.list_activities("run-1").unwrap();
    assert_eq!(
        listed
            .iter()
            .map(|activity| activity.call_index)
            .collect::<Vec<_>>(),
        vec![0, 1]
    );

    std::fs::write(
        archive.activities_dir("run-1").unwrap().join("notes.txt"),
        b"x",
    )
    .unwrap();
    assert_eq!(archive.list_activities("run-1").unwrap().len(), 2);

    let mut running = activity("run-1", 2, 0);
    running.state = ActivityState::Running;
    assert_eq!(
        archive.write_activity(&running).unwrap_err().code(),
        "invalid_data"
    );
    running.session_id = Some("session-2".into());
    archive.write_activity(&running).unwrap();
    running.state = ActivityState::Completed;
    running.output = Some("done".into());
    archive.write_activity(&running).unwrap();
    assert_eq!(
        archive
            .read_activity("run-1", 2, 0)
            .unwrap()
            .output
            .as_deref(),
        Some("done")
    );

    running.submission_id = "run-1:2:1".into();
    assert_eq!(
        archive.write_activity(&running).unwrap_err().code(),
        "invalid_data"
    );

    let mut oversized = activity("run-1", 3, 0);
    oversized.output = Some("a".repeat(32 * 1024 + 1));
    assert_eq!(
        archive.write_activity(&oversized).unwrap_err().code(),
        "invalid_data"
    );

    let mut escaped = activity("run-1", 4, 0);
    escaped.output = Some("\"".repeat(32 * 1024));
    archive.write_activity(&escaped).unwrap();

    assert_eq!(
        archive.read_activity("run-1", 9, 0).unwrap_err().code(),
        "activity_not_found"
    );

    std::fs::write(archive.activity_file("run-1", 0, 0).unwrap(), b"not json").unwrap();
    assert_eq!(
        archive.read_activity("run-1", 0, 0).unwrap_err().code(),
        "invalid_data"
    );
}

#[test]
fn run_results_round_trip_and_are_bounded() {
    let home = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(home.path());
    archive
        .create_run(&record("run-1", SCRIPT), SCRIPT, "{}")
        .unwrap();

    let result = ResultRecord::new("run-1", json!({"reviews": ["ok"]})).unwrap();
    assert_eq!(result.bytes, b"{\"reviews\":[\"ok\"]}".len() as u64);
    archive.write_result(&result).unwrap();
    assert_eq!(archive.read_result("run-1").unwrap(), result);

    let oversized = json!("a".repeat(64 * 1024));
    assert_eq!(
        ResultRecord::new("run-1", oversized).unwrap_err().code(),
        "limit_exceeded"
    );

    std::fs::write(
        archive.result_file("run-1").unwrap(),
        br#"{"format":"dim.workflow.result/v1","run_id":"run-1","value":{},"bytes":5}"#,
    )
    .unwrap();
    assert_eq!(
        archive.read_result("run-1").unwrap_err().code(),
        "invalid_data"
    );

    assert_eq!(
        archive.read_result("run-2").unwrap_err().code(),
        "run_not_found"
    );
}

#[test]
fn run_index_updates_and_rebuilds() {
    let home = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(home.path());
    assert!(archive.read_index().unwrap().runs.is_empty());

    let older = record("run-1", SCRIPT);
    archive.create_run(&older, SCRIPT, "{}").unwrap();
    assert_eq!(archive.update_index(&older).unwrap().runs.len(), 1);

    let mut newer = record("run-2", SCRIPT);
    newer.created_at = LATER.into();
    newer.updated_at = LATER.into();
    archive.create_run(&newer, SCRIPT, "{}").unwrap();
    let index = archive.update_index(&newer).unwrap();
    assert_eq!(
        index
            .runs
            .iter()
            .map(|entry| entry.run_id.as_str())
            .collect::<Vec<_>>(),
        vec!["run-2", "run-1"]
    );
    assert_eq!(archive.read_index().unwrap(), index);

    let rebuilt = archive.rebuild_index().unwrap();
    assert!(rebuilt.orphans.is_empty());
    assert_eq!(rebuilt.index, index);

    let mut completed = newer.clone();
    completed.state = RunState::Completed;
    completed.ended_at = Some(LATER.into());
    completed.result_file = Some(RESULT_FILE.into());
    archive.write_run(&completed).unwrap();
    let index = archive.update_index(&completed).unwrap();
    assert_eq!(index.runs[0].state, RunState::Completed);
    assert_eq!(index.runs[0].ended_at.as_deref(), Some(LATER));

    assert!(!RunState::Paused.is_active());
    assert!(RunState::Stopping.is_active());
    assert!(RunState::Failed.reports());
    assert!(RunState::Stopped.is_terminal());
    assert_eq!(RunLimits::default().max_activities, 256);
}

#[test]
fn index_corruption_and_orphan_directories() {
    let home = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(home.path());
    let run = record("run-1", SCRIPT);
    archive.create_run(&run, SCRIPT, "{}").unwrap();

    std::fs::create_dir_all(archive.runs_dir().join("run_orphan")).unwrap();
    std::fs::write(archive.runs_dir().join("notes.txt"), b"x").unwrap();
    let rebuilt = archive.rebuild_index().unwrap();
    assert_eq!(
        rebuilt
            .index
            .runs
            .iter()
            .map(|entry| entry.run_id.as_str())
            .collect::<Vec<_>>(),
        vec!["run-1"]
    );
    assert_eq!(rebuilt.orphans, vec!["run_orphan".to_string()]);

    std::fs::create_dir_all(archive.runs_dir().join("run_broken")).unwrap();
    std::fs::write(archive.runs_dir().join("run_broken/run.json"), b"{").unwrap();
    let rebuilt = archive.rebuild_index().unwrap();
    assert_eq!(
        rebuilt
            .index
            .runs
            .iter()
            .map(|entry| entry.run_id.as_str())
            .collect::<Vec<_>>(),
        vec!["run-1"],
        "an unreadable record does not hide the runs beside it"
    );
    assert_eq!(
        rebuilt.orphans,
        vec!["run_broken".to_string(), "run_orphan".to_string()]
    );
    std::fs::remove_dir_all(archive.runs_dir().join("run_broken")).unwrap();

    std::fs::write(archive.index_path(), b"{").unwrap();
    assert_eq!(archive.read_index().unwrap_err().code(), "invalid_data");
    let recovered = archive.update_index(&run).unwrap();
    assert_eq!(recovered.runs.len(), 1);
    assert_eq!(recovered.runs[0].run_id, "run-1");

    std::fs::write(
        archive.index_path(),
        br#"{"format":"dim.workflow.index/v1","runs":[{"run_id":"run-1","name":"review","state":"running","created_at":"2026-12-02T00:00:00.000Z","ended_at":null},{"run_id":"run-1","name":"review","state":"running","created_at":"2026-12-02T00:00:00.000Z","ended_at":null}]}"#,
    )
    .unwrap();
    assert_eq!(archive.read_index().unwrap_err().code(), "invalid_data");
}

#[test]
fn simultaneous_index_updates_keep_every_run() {
    let home = tempfile::tempdir().unwrap();
    let archive = std::sync::Arc::new(RunArchive::new(home.path()));
    let runs = [record("run-a", SCRIPT), record("run-b", SCRIPT)];
    let barrier = std::sync::Barrier::new(runs.len());
    std::thread::scope(|scope| {
        for run in &runs {
            let archive = std::sync::Arc::clone(&archive);
            let barrier = &barrier;
            scope.spawn(move || {
                for _ in 0..25 {
                    barrier.wait();
                    archive.update_index(run).unwrap();
                }
            });
        }
    });

    let index = archive.read_index().unwrap();
    assert_eq!(
        index
            .runs
            .iter()
            .map(|entry| entry.run_id.as_str())
            .collect::<Vec<_>>(),
        vec!["run-b", "run-a"],
        "neither update may read an index the other one has not written yet"
    );
}

fn index_entry(run_id: &str, created_at: &str) -> RunIndexEntry {
    RunIndexEntry {
        run_id: run_id.into(),
        name: "review-changes".into(),
        state: RunState::Completed,
        created_at: created_at.into(),
        ended_at: Some(created_at.into()),
    }
}

#[test]
fn the_recent_index_keeps_the_newest_runs_up_to_its_bound() {
    let home = tempfile::tempdir().unwrap();
    let archive = RunArchive::new(home.path());

    let mut runs: Vec<RunIndexEntry> = (0..MAX_INDEX_RUNS - 4)
        .map(|index| index_entry(&format!("run-old-{index:05}"), CREATED))
        .collect();
    runs.extend((0..5).map(|index| index_entry(&format!("run-new-{index}"), LATER)));
    archive
        .write_index(&RunIndex {
            format: INDEX_FORMAT.into(),
            runs,
        })
        .unwrap();

    let index = archive.read_index().unwrap();
    assert_eq!(index.runs.len(), MAX_INDEX_RUNS, "the index is bounded");
    assert_eq!(index.runs[0].run_id, "run-new-4", "newest first");
    assert!(
        index
            .runs
            .iter()
            .any(|entry| entry.run_id == "run-old-00001"),
        "the newest entries survive"
    );
    assert!(
        index
            .runs
            .iter()
            .all(|entry| entry.run_id != "run-old-00000"),
        "the oldest entry is dropped from the index"
    );

    let mut newest = record("run-newest", SCRIPT);
    newest.created_at = "2026-12-03T00:00:00.000Z".into();
    newest.updated_at = newest.created_at.clone();
    let index = archive.update_index(&newest).unwrap();
    assert_eq!(index.runs.len(), MAX_INDEX_RUNS);
    assert_eq!(index.runs[0].run_id, "run-newest");
    assert!(
        index
            .runs
            .iter()
            .all(|entry| entry.run_id != "run-old-00001"),
        "an insert drops the oldest entry instead of growing the index"
    );
    assert_eq!(archive.read_index().unwrap(), index);
}

#[tokio::test]
async fn a_run_outside_the_recent_index_is_still_readable_and_recovered() {
    let home = tempfile::tempdir().unwrap();
    let engine = RunEngine::new(home.path(), Arc::new(RecoveryRunner));
    let archive = engine.archive();

    let mut old = record("run-old", SCRIPT);
    old.state = RunState::Completed;
    old.ended_at = Some(LATER.into());
    old.updated_at = LATER.into();
    old.result_file = Some(RESULT_FILE.into());
    archive.create_run(&old, SCRIPT, "{}").unwrap();
    archive
        .write_index(&RunIndex {
            format: INDEX_FORMAT.into(),
            runs: vec![index_entry("run-recent", LATER)],
        })
        .unwrap();

    assert!(
        archive
            .read_index()
            .unwrap()
            .runs
            .iter()
            .all(|entry| entry.run_id != "run-old"),
        "the index does not list the run"
    );
    assert_eq!(
        archive.read_run("run-old").unwrap().state,
        RunState::Completed,
        "a status read by id opens the run directory"
    );
    assert_eq!(archive.read_script("run-old").unwrap(), SCRIPT);

    recover_archive(
        &engine,
        &Reports::default(),
        &Events::new(Arc::new(Recorded::default())),
    )
    .await
    .unwrap();
    assert!(
        archive
            .read_index()
            .unwrap()
            .runs
            .iter()
            .any(|entry| entry.run_id == "run-old"),
        "recovery sees a run the index left out"
    );
}

/// Recovery restores the tracking a later change needs: a recovered paused run
/// still announces its stop, and a recovered pending report still announces
/// its delivery, to the Session they belong to.
#[tokio::test]
async fn startup_restores_tracking_for_recovered_runs_and_pending_reports() {
    let home = tempfile::tempdir().unwrap();
    let engine = RunEngine::new(home.path(), Arc::new(RecoveryRunner));
    let archive = engine.archive();

    let paused = record("run-paused", SCRIPT);
    archive.create_run(&paused, SCRIPT, "{}").unwrap();

    let mut completed = record("run-completed", SCRIPT);
    completed.state = RunState::Completed;
    completed.ended_at = Some(LATER.into());
    completed.updated_at = LATER.into();
    completed.result_file = Some(RESULT_FILE.into());
    completed.report = ReportRecord {
        state: ReportState::Pending,
        submission_id: Some("workflow:run-completed".into()),
    };
    archive.create_run(&completed, SCRIPT, "{}").unwrap();

    let sink = Arc::new(Recorded::default());
    let events = Events::new(sink.clone());
    recover_archive(&engine, &Reports::default(), &events)
        .await
        .unwrap();
    assert_eq!(
        archive.read_run("run-paused").unwrap().state,
        RunState::Paused
    );

    let mut stopped = archive.read_run("run-paused").unwrap();
    stopped.state = RunState::Stopped;
    stopped.ended_at = Some(LATER.into());
    stopped.updated_at = LATER.into();
    archive.write_run(&stopped).unwrap();
    events.run_changed(&stopped);

    let mut delivered = archive.read_run("run-completed").unwrap();
    delivered.report.state = ReportState::Delivered;
    delivered.updated_at = LATER.into();
    archive.write_run(&delivered).unwrap();
    events.report_changed(&delivered);

    let announced = sink.events();
    assert!(
        announced
            .iter()
            .any(|event| event.kind == EventType::RunChanged
                && event.run_id == "run-paused"
                && event.state == "stopped"),
        "the recovered run announces its stop: {announced:?}"
    );
    assert!(
        announced
            .iter()
            .any(|event| event.kind == EventType::ReportChanged
                && event.run_id == "run-completed"
                && event.state == "delivered"),
        "the recovered report announces its delivery: {announced:?}"
    );
}

/// The process `sessions` service of a recovery that records what it deletes.
#[derive(Default)]
struct Deletes {
    calls: Mutex<Vec<String>>,
    refuse: bool,
}

impl Deletes {
    fn refusing() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            refuse: true,
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl HostDispatch for Deletes {
    fn invoke(&self, method: &str, args: RpcValue) -> DispatchReply {
        assert_eq!(method, "delete");
        let call = args.json().unwrap_or_default();
        let session_id = call[0]["sessionId"].as_str().unwrap().to_string();
        self.calls.lock().unwrap().push(session_id);
        if self.refuse {
            return Ok(json!({
                "ok": false,
                "error": {"code": "rejected", "message": "refused", "retryable": false}
            })
            .into());
        }
        Ok(json!({"ok": true, "value": {}}).into())
    }
}

fn stage_session(run_id: &str, call_index: u32, session_id: &str) -> ActivityRecord {
    let mut activity = activity(run_id, call_index, 0);
    activity.state = ActivityState::Completed;
    activity.session_id = Some(session_id.into());
    activity
}

/// A terminal run's stage Sessions go at startup and the run is marked, so a
/// restart does not issue the same delete twice. A running or paused run keeps
/// its stages because they may still be running.
#[tokio::test]
async fn startup_cleanup_deletes_a_terminal_runs_stage_sessions_once() {
    let home = tempfile::tempdir().unwrap();
    let engine = RunEngine::new(home.path(), Arc::new(RecoveryRunner));
    let archive = engine.archive();

    let mut completed = record("run-completed", SCRIPT);
    completed.created_at = LATER.into();
    completed.updated_at = LATER.into();
    completed.state = RunState::Completed;
    completed.ended_at = Some(LATER.into());
    completed.result_file = Some(RESULT_FILE.into());
    archive.create_run(&completed, SCRIPT, "{}").unwrap();
    for (call_index, session_id) in [(0, "stage-a"), (1, "stage-a"), (2, "stage-b")] {
        archive
            .write_activity(&stage_session("run-completed", call_index, session_id))
            .unwrap();
    }

    let running = record("run-running", SCRIPT);
    archive.create_run(&running, SCRIPT, "{}").unwrap();
    archive
        .write_activity(&stage_session("run-running", 0, "stage-live"))
        .unwrap();

    let mut paused = record("run-paused", SCRIPT);
    paused.state = RunState::Paused;
    paused.updated_at = LATER.into();
    archive.create_run(&paused, SCRIPT, "{}").unwrap();
    archive
        .write_activity(&stage_session("run-paused", 0, "stage-held"))
        .unwrap();

    let sessions = Deletes::default();
    let pending = recover_archive(
        &engine,
        &Reports::default(),
        &Events::new(Arc::new(Recorded::default())),
    )
    .await
    .unwrap();
    assert_eq!(pending.runs(), ["run-completed".to_string()]);
    pending.run(engine.archive(), &sessions).await;

    assert_eq!(
        sessions.calls(),
        vec!["stage-a".to_string(), "stage-b".to_string()],
        "each stage Session of the terminal run once, and none of the others"
    );
    assert!(
        archive
            .read_run("run-completed")
            .unwrap()
            .stage_sessions_cleaned,
        "the marker is stored after a confirmed cleanup"
    );
    assert!(
        !archive
            .read_run("run-running")
            .unwrap()
            .stage_sessions_cleaned
    );
    assert!(
        !archive
            .read_run("run-paused")
            .unwrap()
            .stage_sessions_cleaned
    );

    let pending = recover_archive(
        &engine,
        &Reports::default(),
        &Events::new(Arc::new(Recorded::default())),
    )
    .await
    .unwrap();
    assert!(
        pending.is_empty(),
        "a marked run is skipped at the next start"
    );
    pending.run(engine.archive(), &sessions).await;
    assert_eq!(
        sessions.calls(),
        vec!["stage-a".to_string(), "stage-b".to_string()],
        "a restart does not issue the same delete again"
    );
}

#[tokio::test]
async fn a_refused_stage_session_delete_stays_pending_and_is_retried() {
    let home = tempfile::tempdir().unwrap();
    let engine = RunEngine::new(home.path(), Arc::new(RecoveryRunner));
    let archive = engine.archive();

    let mut completed = record("run-completed", SCRIPT);
    completed.state = RunState::Completed;
    completed.ended_at = Some(LATER.into());
    completed.updated_at = LATER.into();
    completed.result_file = Some(RESULT_FILE.into());
    completed.report_to = Some(ReportTarget {
        session_id: "session-1".into(),
        branch_id: "branch-1".into(),
    });
    completed.report = ReportRecord {
        state: ReportState::Pending,
        submission_id: Some("workflow:run-completed".into()),
    };
    archive.create_run(&completed, SCRIPT, "{}").unwrap();
    archive
        .write_activity(&stage_session("run-completed", 0, "stage-a"))
        .unwrap();

    let reports = Reports::default();
    let refusing = Deletes::refusing();
    let pending = recover_archive(
        &engine,
        &reports,
        &Events::new(Arc::new(Recorded::default())),
    )
    .await
    .unwrap();
    assert_eq!(pending.runs(), ["run-completed".to_string()]);
    let armed = tokio::time::timeout(Duration::from_secs(5), reports.next())
        .await
        .expect("the pending report is armed before cleanup runs");
    assert_eq!(
        armed.map(|(run_id, _)| run_id).as_deref(),
        Some("run-completed")
    );

    pending.run(engine.archive(), &refusing).await;
    assert_eq!(refusing.calls(), ["stage-a".to_string()]);
    let stored = archive.read_run("run-completed").unwrap();
    assert!(
        !stored.stage_sessions_cleaned,
        "a refused delete keeps the run pending"
    );
    assert_eq!(stored.state, RunState::Completed);
    assert_eq!(
        archive
            .read_activity("run-completed", 0, 0)
            .unwrap()
            .session_id,
        Some("stage-a".to_string()),
        "the activity keeps the id as history"
    );

    let sessions = Deletes::default();
    let pending = recover_archive(
        &engine,
        &Reports::default(),
        &Events::new(Arc::new(Recorded::default())),
    )
    .await
    .unwrap();
    assert_eq!(
        pending.runs(),
        ["run-completed".to_string()],
        "an unmarked terminal run is retried at the next start"
    );
    pending.run(engine.archive(), &sessions).await;
    assert_eq!(sessions.calls(), ["stage-a".to_string()]);
    assert!(
        archive
            .read_run("run-completed")
            .unwrap()
            .stage_sessions_cleaned,
        "a confirmed retry marks the run"
    );
}

#[tokio::test]
async fn startup_recovery_reconciles_a_stale_index() {
    let home = tempfile::tempdir().unwrap();
    let engine = RunEngine::new(home.path(), Arc::new(RecoveryRunner));
    let archive = engine.archive();

    let running = record("run-running", SCRIPT);
    archive.create_run(&running, SCRIPT, "{}").unwrap();

    let mut completed = record("run-completed", SCRIPT);
    completed.created_at = LATER.into();
    completed.updated_at = LATER.into();
    completed.state = RunState::Completed;
    completed.ended_at = Some(LATER.into());
    completed.result_file = Some(RESULT_FILE.into());
    completed.report_to = Some(ReportTarget {
        session_id: "session-1".into(),
        branch_id: "branch-1".into(),
    });
    completed.report = ReportRecord {
        state: ReportState::Pending,
        submission_id: Some("workflow:run-completed".into()),
    };
    archive.create_run(&completed, SCRIPT, "{}").unwrap();
    archive
        .write_result(&ResultRecord::new("run-completed", json!({ "ok": true })).unwrap())
        .unwrap();

    // A crash after both records committed but before either index update.
    archive.write_index(&RunIndex::empty()).unwrap();

    let reports = Reports::default();
    recover_archive(
        &engine,
        &reports,
        &Events::new(Arc::new(Recorded::default())),
    )
    .await
    .unwrap();

    assert_eq!(
        archive
            .read_index()
            .unwrap()
            .runs
            .iter()
            .map(|entry| entry.run_id.as_str())
            .collect::<Vec<_>>(),
        vec!["run-completed", "run-running"]
    );
    assert_eq!(
        archive.read_run("run-running").unwrap().state,
        RunState::Paused
    );
    assert_eq!(
        archive.read_run("run-completed").unwrap().report.state,
        ReportState::Pending
    );
    let armed = tokio::time::timeout(Duration::from_secs(5), reports.next())
        .await
        .expect("the pending report is armed");
    assert_eq!(
        armed.map(|(run_id, _)| run_id).as_deref(),
        Some("run-completed")
    );
}

#[tokio::test]
async fn startup_completes_a_run_whose_result_committed_before_its_terminal_record() {
    let home = tempfile::tempdir().unwrap();
    let engine = RunEngine::new(home.path(), Arc::new(RecoveryRunner));
    let archive = engine.archive();
    let mut running = record("run-result", SCRIPT);
    running.report_to = Some(ReportTarget {
        session_id: "session-1".into(),
        branch_id: "branch-1".into(),
    });
    archive.create_run(&running, SCRIPT, "{}").unwrap();
    archive
        .write_result(&ResultRecord::new("run-result", json!({ "ok": true })).unwrap())
        .unwrap();

    let reports = Reports::default();
    recover_archive(
        &engine,
        &reports,
        &Events::new(Arc::new(Recorded::default())),
    )
    .await
    .unwrap();

    let recovered = archive.read_run("run-result").unwrap();
    assert_eq!(recovered.state, RunState::Completed);
    assert_eq!(recovered.result_file.as_deref(), Some(RESULT_FILE));
    assert!(recovered.ended_at.is_some());
    assert_eq!(recovered.report.state, ReportState::Pending);
    assert_eq!(
        recovered.report.submission_id.as_deref(),
        Some("workflow:run-result")
    );
    assert_eq!(
        archive.read_index().unwrap().runs[0].state,
        RunState::Completed,
        "the index follows the completed record"
    );

    let armed = tokio::time::timeout(Duration::from_secs(5), reports.next())
        .await
        .expect("the pending report is armed");
    assert_eq!(
        armed.map(|(run_id, _)| run_id).as_deref(),
        Some("run-result")
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), reports.next())
            .await
            .is_err(),
        "the pending report is armed once"
    );
}

#[test]
fn legacy_artifacts_are_found_without_reading_them() {
    let product = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    assert!(
        script_definition::legacy_artifacts(product.path(), workspace.path()).is_empty(),
        "a fresh product reports no legacy data"
    );

    std::fs::create_dir_all(product.path().join("workflow")).unwrap();
    std::fs::write(product.path().join("workflow/runs.json"), "not json").unwrap();
    std::fs::write(product.path().join("workflow.json"), "not json").unwrap();
    let project = workspace.path().join(".dimcode/workflows");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("review.yaml"), "name: review").unwrap();
    std::fs::write(project.join("second.yaml"), "name: second").unwrap();
    std::fs::write(project.join("kept.js"), "export const meta = {};").unwrap();

    let found = script_definition::legacy_artifacts(product.path(), workspace.path());
    assert_eq!(found.len(), 3);
    assert!(matches!(found[0], LegacyArtifact::RunsFile { .. }));
    assert!(matches!(found[1], LegacyArtifact::SettingsFile { .. }));
    assert_eq!(
        found[2],
        LegacyArtifact::ProjectScripts {
            path: project,
            count: 2,
        },
        "only .yaml files are legacy project scripts"
    );
    assert_eq!(
        found[2].describe(),
        format!(
            "{} (2 old .yaml project scripts)",
            workspace.path().join(".dimcode/workflows").display()
        )
    );
}

#[test]
fn index_entries_are_derived_from_run_records() {
    let run = record("run-1", SCRIPT);
    let entry = RunIndexEntry::from_run(&run);
    assert_eq!(entry.run_id, "run-1");
    assert_eq!(entry.name, "review-changes");
    assert_eq!(entry.state, RunState::Running);
    assert_eq!(entry.created_at, CREATED);
    assert_eq!(entry.ended_at, None);
    assert_eq!(SCRIPT_FILE, "script.js");
}
