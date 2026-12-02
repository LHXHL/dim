#![cfg(unix)]

mod support;

use serde_json::{Value, json};
use std::time::Duration;
use support::{connect, create_session, script, start, start_with};

fn home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        home.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    std::fs::create_dir_all(home.path().join("workflow")).unwrap();
    home
}

async fn wait_for(
    client: &mut dim_client::Client,
    run_id: &str,
    done: impl Fn(&Value) -> bool,
) -> Value {
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let status: Value = client
                .typed("workflow.status", json!({"run_id": run_id}))
                .await
                .unwrap();
            if done(&status) {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the run settles")
}

#[tokio::test(flavor = "multi_thread")]
async fn management_start_runs_one_declarative_stage() {
    let home = home();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let _session = create_session(&mut client, home.path()).await;

    let definition = json!({
        "schema": "dim.workflow/v1",
        "name": "review",
        "description": "Review",
        "parameters": [{"name": "task", "default": "the task"}],
        "steps": [{"stage": {"id": "analyze", "prompt": "Analyze {{params.task}}"}}]
    });
    let saved: Value = client
        .typed(
            "workflow.save",
            json!({"source": "user", "document": definition}),
        )
        .await
        .unwrap();
    assert_eq!(saved["name"], json!("review"));

    let started: Value = client
        .typed(
            "workflow.start",
            json!({"name": "review", "cwd": home.path(), "params": {}}),
        )
        .await
        .unwrap();
    let run_id = started["run_id"].as_str().unwrap();

    let waited = wait_for(&mut client, run_id, |status| {
        status["state"] == json!("completed")
    })
    .await;
    assert_eq!(waited["stages"][0]["id"], json!("analyze"));
    assert_eq!(waited["stages"][0]["state"], json!("completed"));
    assert_eq!(waited["stages"][0]["result_text"], json!("done"));

    let envelope: Value =
        serde_json::from_slice(&std::fs::read(home.path().join("workflow/runs.json")).unwrap())
            .unwrap();
    let inner: Value = serde_json::from_str(envelope["text"].as_str().unwrap()).unwrap();
    assert_eq!(inner["version"], json!(3));
    assert_eq!(inner["runs"][0]["run_id"], json!(run_id));

    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_workflow_settings_source_keeps_project_enablement() {
    let home = home();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let read: Value = client
        .rpc(
            "settings.read",
            json!({"source": "workflow", "scope": "user"}),
        )
        .await
        .unwrap();
    assert!(read["document"]["projectEnabled"].is_object(), "{read}");
    let project = home.path().to_string_lossy().to_string();
    let document = json!({
        "definitions": {},
        "projectEnabled": {project.clone(): {"review": true}},
        "max_concurrent_runs": 4,
        "max_concurrent_stages": 4
    });
    let updated: Value = client
        .rpc(
            "settings.update",
            json!({
                "source": "workflow",
                "scope": "user",
                "expectedRevision": read["revision"],
                "document": document
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        updated["document"]["projectEnabled"][&project]["review"],
        json!(true)
    );
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_parallel_step_uses_earlier_results() {
    let home = home();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let _ = create_session(&mut client, home.path()).await;
    let definition = json!({
        "schema": "dim.workflow/v1",
        "name": "review",
        "description": "Review",
        "steps": [
            {"stage": {"id": "analyze", "prompt": "Analyze"}},
            {"parallel": [
                {"id": "correctness", "prompt": "Review {{stages.analyze.result}}"},
                {"id": "security", "prompt": "Secure {{stages.analyze.result}}"}
            ]}
        ]
    });
    let _: Value = client
        .typed(
            "workflow.save",
            json!({"source": "user", "document": definition}),
        )
        .await
        .unwrap();
    let started: Value = client
        .typed(
            "workflow.start",
            json!({"name": "review", "cwd": home.path(), "params": {}}),
        )
        .await
        .unwrap();
    let run_id = started["run_id"].as_str().unwrap();
    let run = wait_for(&mut client, run_id, |status| {
        status["state"] == json!("completed")
    })
    .await;
    let stages = run["stages"].as_array().unwrap();
    assert_eq!(stages.len(), 3);
    assert!(
        stages
            .iter()
            .all(|stage| stage["state"] == json!("completed"))
    );
    assert!(
        stages
            .iter()
            .all(|stage| stage["result_text"] == json!("done"))
    );
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn two_sessions_each_keep_the_workflow_tool() {
    let home = home();
    let script = script();
    let server = start_with(home.path(), script.clone()).await;
    let mut client = connect(&server).await;
    let first = create_session(&mut client, home.path()).await;
    let second = create_session(&mut client, home.path()).await;
    client
        .rpc(
            "session.submit",
            json!({"sessionId": first, "branchId": "main", "text": "hello"}),
        )
        .await
        .unwrap();
    let _: Value = client
        .rpc(
            "session.idle",
            json!({"sessionId": first, "branchId": "main"}),
        )
        .await
        .unwrap();
    let definition = json!({
        "schema": "dim.workflow/v1",
        "name": "second",
        "description": "Second",
        "steps": [{"stage": {"id": "one", "prompt": "One"}}]
    });
    let _: Value = client
        .typed(
            "workflow.save",
            json!({"source": "user", "document": definition}),
        )
        .await
        .unwrap();
    script.push(vec![dim_agent_types::ToolCall {
        id: "c2".into(),
        name: "workflow".into(),
        input: json!({"action": "start", "name": "second", "params": {}})
            .as_object()
            .unwrap()
            .clone(),
    }]);
    client
        .rpc(
            "session.submit",
            json!({"sessionId": second, "branchId": "main", "text": "start it"}),
        )
        .await
        .unwrap();
    let run = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let runs: Value = client.typed("workflow.status", json!({})).await.unwrap();
            if let Some(run) = runs
                .as_array()
                .and_then(|runs| runs.first())
                .filter(|run| run["state"] == json!("completed"))
            {
                return run.clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the second Session starts a run");
    assert_eq!(run["started_by"]["kind"], json!("tool"));
    assert_eq!(run["started_by"]["session_id"], json!(second));
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_explicit_stop_of_a_steps_run_has_no_report() {
    let home = home();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path()).await;
    let definition = json!({
        "schema": "dim.workflow/v1",
        "name": "stop-report",
        "description": "Stop report",
        "steps": [{"stage": {"id": "one", "prompt": "One"}}]
    });
    let _: Value = client
        .typed(
            "workflow.save",
            json!({"source": "user", "document": definition}),
        )
        .await
        .unwrap();
    let started: Value = client
        .typed(
            "workflow.start",
            json!({
                "name": "stop-report",
                "cwd": home.path(),
                "params": {},
                "report_to": {"session_id": session, "branch_id": "main"}
            }),
        )
        .await
        .unwrap();
    let run_id = started["run_id"].as_str().unwrap();
    let stopped: Value = client
        .typed("workflow.stop", json!({"run_id": run_id}))
        .await
        .unwrap();
    assert_eq!(stopped["state"], json!("stopped"));
    assert_eq!(stopped["report"]["state"], json!("none"));
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_completed_run_reports_to_its_starter() {
    let home = home();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let session_id = create_session(&mut client, home.path()).await;
    let definition = json!({
        "schema": "dim.workflow/v1",
        "name": "review",
        "description": "Review",
        "steps": [{"stage": {"id": "analyze", "prompt": "Analyze"}}]
    });
    let _: Value = client
        .typed(
            "workflow.save",
            json!({"source": "user", "document": definition}),
        )
        .await
        .unwrap();
    let started: Value = client
        .typed(
            "workflow.start",
            json!({
                "name": "review",
                "cwd": home.path(),
                "params": {},
                "report_to": {"session_id": session_id, "branch_id": "main"}
            }),
        )
        .await
        .unwrap();
    let run_id = started["run_id"].as_str().unwrap();
    let run = wait_for(&mut client, run_id, |status| {
        status["state"] == json!("completed") && status["report"]["state"] == json!("delivered")
    })
    .await;
    assert_eq!(run["report"]["state"], json!("delivered"));

    let mut found = false;
    for _ in 0..100 {
        let page: Value = client
            .typed(
                "session.history",
                json!({"sessionId": session_id, "branchId": "main", "after": 0, "limit": 256}),
            )
            .await
            .unwrap();
        let text = page.to_string();
        if text.contains("dim-workflow kind=\\\"report\\\"") {
            found = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(found, "the starter received the report input");
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_session_tool_starts_a_run() {
    let home = home();
    let script = script();
    let server = start_with(home.path(), script.clone()).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path()).await;
    let definition = json!({
        "schema": "dim.workflow/v1",
        "name": "review",
        "description": "Review",
        "steps": [{"stage": {"id": "analyze", "prompt": "Analyze"}}]
    });
    let _: Value = client
        .typed(
            "workflow.save",
            json!({"source": "user", "document": definition}),
        )
        .await
        .unwrap();
    script.push(vec![dim_agent_types::ToolCall {
        id: "c1".into(),
        name: "workflow".into(),
        input: json!({"action": "start", "name": "review", "params": {}})
            .as_object()
            .unwrap()
            .clone(),
    }]);
    client
        .rpc(
            "session.submit",
            json!({"sessionId": session, "branchId": "main", "text": "start it"}),
        )
        .await
        .unwrap();

    let run = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let runs: Value = client.typed("workflow.status", json!({})).await.unwrap();
            if let Some(run) = runs
                .as_array()
                .and_then(|runs| runs.first())
                .filter(|run| run["state"] == json!("completed"))
            {
                return run.clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the tool-started run settles");
    assert_eq!(run["started_by"]["kind"], json!("tool"));
    assert_eq!(run["stages"][0]["state"], json!("completed"));
    assert!(
        script
            .texts()
            .contains("The result arrives as a report input.")
    );
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_target_is_rejected_before_persistence() {
    let home = home();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let _ = create_session(&mut client, home.path()).await;
    let definition = json!({
        "schema": "dim.workflow/v2",
        "name": "remote",
        "description": "Remote",
        "execution": {"kind": "steps", "steps": [{
            "stage": {"id": "analyze", "prompt": "Analyze", "target": {"kind": "member", "node": "peer"}}
        }]}
    });
    let _: Value = client
        .typed(
            "workflow.save",
            json!({"source": "user", "document": definition}),
        )
        .await
        .unwrap();
    let error = client
        .typed::<Value>(
            "workflow.start",
            json!({"name": "remote", "cwd": home.path(), "params": {}}),
        )
        .await
        .unwrap_err();
    assert!(
        format!("{error:?}").contains("member_target_unavailable"),
        "{error:?}"
    );
    let runs: Value = client.typed("workflow.status", json!({})).await.unwrap();
    assert_eq!(runs.as_array().unwrap().len(), 0);
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_uses_its_intermediate_results() {
    let home = home();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let _ = create_session(&mut client, home.path()).await;
    let source = r#"
const draft = await workflow.stage({id: "draft", prompt: "draft"});
const reviews = await Promise.all(
  [1, 2, 3].map((index) =>
    workflow.stage({id: `review-${index}`, prompt: draft.result})
  )
);
const joined = reviews.map((review) => review.result).join(",");
if (joined.length > 0) {
  const summary = await workflow.stage({id: "summary", prompt: joined});
  return {draft: draft.result, summary: summary.result};
}
return {draft: draft.result};
"#;
    let definition = json!({
        "schema": "dim.workflow/v2",
        "name": "dynamic",
        "description": "Dynamic",
        "execution": {"kind": "script", "language": "javascript", "source": source}
    });
    let _: Value = client
        .typed(
            "workflow.save",
            json!({"source": "user", "document": definition}),
        )
        .await
        .unwrap();
    let started: Value = client
        .typed(
            "workflow.start",
            json!({"name": "dynamic", "cwd": home.path(), "params": {}}),
        )
        .await
        .unwrap();
    let run_id = started["run_id"].as_str().unwrap();
    let run = wait_for(&mut client, run_id, |status| {
        status["state"] == json!("completed")
    })
    .await;
    let result: Value = serde_json::from_str(run["result_text"].as_str().unwrap()).unwrap();
    assert_eq!(result, json!({"draft": "done", "summary": "done"}));
    let stages = run["stages"].as_array().unwrap();
    assert_eq!(stages.len(), 5);
    assert!(stages.iter().all(|stage| stage["step"] == json!(0)));
    assert!(
        stages
            .iter()
            .all(|stage| stage["state"] == json!("completed"))
    );
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_sees_bounded_json_parameters() {
    let home = home();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let _ = create_session(&mut client, home.path()).await;
    let definition = json!({
        "schema": "dim.workflow/v2",
        "name": "params",
        "description": "Params",
        "parameters": [{"name": "task", "required": true}, {"name": "count", "required": true}],
        "execution": {"kind": "script", "language": "javascript", "source": "return {task: input.task, count: input.count}"}
    });
    let _: Value = client
        .typed(
            "workflow.save",
            json!({"source": "user", "document": definition}),
        )
        .await
        .unwrap();
    let started: Value = client
        .typed(
            "workflow.start",
            json!({"name": "params", "cwd": home.path(), "params": {"task": "x", "count": 2}}),
        )
        .await
        .unwrap();
    let run_id = started["run_id"].as_str().unwrap();
    let run = wait_for(&mut client, run_id, |status| {
        status["state"] == json!("completed")
    })
    .await;
    let result: Value = serde_json::from_str(run["result_text"].as_str().unwrap()).unwrap();
    assert_eq!(result, json!({"task": "x", "count": 2}));
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_can_catch_a_duplicate_stage_and_a_member_target() {
    let home = home();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let _ = create_session(&mut client, home.path()).await;
    let source = r#"
const first = await workflow.stage({id: "same", prompt: "one"});
let duplicate = "none";
try { await workflow.stage({id: "same", prompt: "two"}); } catch (error) { duplicate = error.code; }
let member = "none";
try { await workflow.stage({id: "remote", prompt: "x", target: {kind: "member", node: "peer"}}); } catch (error) { member = error.code; }
return {first: first.result, duplicate, member};
"#;
    let definition = json!({
        "schema": "dim.workflow/v2",
        "name": "errors",
        "description": "Errors",
        "execution": {"kind": "script", "language": "javascript", "source": source}
    });
    let _: Value = client
        .typed(
            "workflow.save",
            json!({"source": "user", "document": definition}),
        )
        .await
        .unwrap();
    let started: Value = client
        .typed(
            "workflow.start",
            json!({"name": "errors", "cwd": home.path(), "params": {}}),
        )
        .await
        .unwrap();
    let run_id = started["run_id"].as_str().unwrap();
    let run = wait_for(&mut client, run_id, |status| {
        status["state"] == json!("completed")
    })
    .await;
    let result: Value = serde_json::from_str(run["result_text"].as_str().unwrap()).unwrap();
    assert_eq!(
        result,
        json!({"first": "done", "duplicate": "stage_id_duplicate", "member": "member_target_unavailable"})
    );
    assert_eq!(run["stages"].as_array().unwrap().len(), 1);
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_that_returns_with_an_unsettled_call_fails() {
    let home = home();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let _ = create_session(&mut client, home.path()).await;
    let source = r#"
workflow.stage({id: "late", prompt: "late"});
return {ok: true};
"#;
    let definition = json!({
        "schema": "dim.workflow/v2",
        "name": "unsettled",
        "description": "Unsettled",
        "execution": {"kind": "script", "language": "javascript", "source": source}
    });
    let _: Value = client
        .typed(
            "workflow.save",
            json!({"source": "user", "document": definition}),
        )
        .await
        .unwrap();
    let started: Value = client
        .typed(
            "workflow.start",
            json!({"name": "unsettled", "cwd": home.path(), "params": {}}),
        )
        .await
        .unwrap();
    let run_id = started["run_id"].as_str().unwrap();
    let run = wait_for(&mut client, run_id, |status| {
        status["state"] == json!("failed")
    })
    .await;
    assert!(run["result_text"].is_null());
    assert!(run["log"].to_string().contains("unsettled_calls"));
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_throw_fails_the_run() {
    let home = home();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let _ = create_session(&mut client, home.path()).await;
    let definition = json!({
        "schema": "dim.workflow/v2",
        "name": "throw",
        "description": "Throw",
        "execution": {"kind": "script", "language": "javascript", "source": "throw new Error('boom')"}
    });
    let _: Value = client
        .typed(
            "workflow.save",
            json!({"source": "user", "document": definition}),
        )
        .await
        .unwrap();
    let started: Value = client
        .typed(
            "workflow.start",
            json!({"name": "throw", "cwd": home.path(), "params": {}}),
        )
        .await
        .unwrap();
    let run_id = started["run_id"].as_str().unwrap();
    let run = wait_for(&mut client, run_id, |status| {
        status["state"] == json!("failed")
    })
    .await;
    assert!(run["result_text"].is_null());
    let log = run["log"].to_string();
    assert!(log.contains("script_error"), "{log}");
    assert!(log.contains("boom"), "{log}");
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_suspended_script_is_stopped() {
    let home = home();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let _ = create_session(&mut client, home.path()).await;
    let definition = json!({
        "schema": "dim.workflow/v2",
        "name": "suspended",
        "description": "Suspended",
        "execution": {"kind": "script", "language": "javascript", "source": "await new Promise(() => {}); return 1"}
    });
    let _: Value = client
        .typed(
            "workflow.save",
            json!({"source": "user", "document": definition}),
        )
        .await
        .unwrap();
    let started: Value = client
        .typed(
            "workflow.start",
            json!({"name": "suspended", "cwd": home.path(), "params": {}}),
        )
        .await
        .unwrap();
    let run_id = started["run_id"].as_str().unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let stopped: Value = client
        .typed("workflow.stop", json!({"run_id": run_id}))
        .await
        .unwrap();
    assert_eq!(stopped["state"], json!("stopped"));
    assert!(stopped["result_text"].is_null());
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_non_json_script_result_fails() {
    let home = home();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let _ = create_session(&mut client, home.path()).await;
    let definition = json!({
        "schema": "dim.workflow/v2",
        "name": "nan",
        "description": "NaN",
        "execution": {"kind": "script", "language": "javascript", "source": "return {ratio: NaN}"}
    });
    let _: Value = client
        .typed(
            "workflow.save",
            json!({"source": "user", "document": definition}),
        )
        .await
        .unwrap();
    let started: Value = client
        .typed(
            "workflow.start",
            json!({"name": "nan", "cwd": home.path(), "params": {}}),
        )
        .await
        .unwrap();
    let run_id = started["run_id"].as_str().unwrap();
    let run = wait_for(&mut client, run_id, |status| {
        status["state"] == json!("failed")
    })
    .await;
    assert!(run["result_text"].is_null());
    assert!(run["log"].to_string().contains("not JSON"));
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_deadline_stops_a_held_stage() {
    let home = home();
    let script = script();
    script.hold("hold");
    let server = start_with(home.path(), script.clone()).await;
    let mut client = connect(&server).await;
    let _ = create_session(&mut client, home.path()).await;
    let read: Value = client
        .rpc(
            "settings.read",
            json!({"source": "workflow", "scope": "user"}),
        )
        .await
        .unwrap();
    client
        .rpc(
            "settings.update",
            json!({
                "source": "workflow",
                "scope": "user",
                "expectedRevision": read["revision"],
                "document": {
                    "definitions": {},
                    "projectEnabled": {},
                    "max_concurrent_runs": 4,
                    "max_concurrent_stages": 4,
                    "max_run_ms": 300,
                    "max_stage_ms": 7200000
                }
            }),
        )
        .await
        .unwrap();
    let definition = json!({
        "schema": "dim.workflow/v1",
        "name": "deadline",
        "description": "Deadline",
        "steps": [{"stage": {"id": "hold", "prompt": "hold"}}]
    });
    let _: Value = client
        .typed(
            "workflow.save",
            json!({"source": "user", "document": definition}),
        )
        .await
        .unwrap();
    let started: Value = client
        .typed(
            "workflow.start",
            json!({"name": "deadline", "cwd": home.path(), "params": {}}),
        )
        .await
        .unwrap();
    let run_id = started["run_id"].as_str().unwrap();
    let run = wait_for(&mut client, run_id, |status| {
        status["state"] == json!("failed")
    })
    .await;
    assert!(
        run["stages"][0]["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("max_run_ms"),
        "{run}"
    );
    script.release();
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_synchronous_script_stops_at_the_run_deadline() {
    let home = home();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let _ = create_session(&mut client, home.path()).await;
    let read: Value = client
        .rpc(
            "settings.read",
            json!({"source": "workflow", "scope": "user"}),
        )
        .await
        .unwrap();
    client
        .rpc(
            "settings.update",
            json!({
                "source": "workflow",
                "scope": "user",
                "expectedRevision": read["revision"],
                "document": {
                    "definitions": {},
                    "projectEnabled": {},
                    "max_concurrent_runs": 4,
                    "max_concurrent_stages": 4,
                    "max_run_ms": 300,
                    "max_stage_ms": 7200000
                }
            }),
        )
        .await
        .unwrap();
    let definition = json!({
        "schema": "dim.workflow/v2",
        "name": "loop",
        "description": "Loop",
        "execution": {"kind": "script", "language": "javascript", "source": "const end = Date.now() + 3000; while (Date.now() < end) {} return 1"}
    });
    let _: Value = client
        .typed(
            "workflow.save",
            json!({"source": "user", "document": definition}),
        )
        .await
        .unwrap();
    let started_at = std::time::Instant::now();
    let started: Value = client
        .typed(
            "workflow.start",
            json!({"name": "loop", "cwd": home.path(), "params": {}}),
        )
        .await
        .unwrap();
    let run_id = started["run_id"].as_str().unwrap();
    let run = wait_for(&mut client, run_id, |status| {
        status["state"] == json!("failed")
    })
    .await;
    assert!(started_at.elapsed() < Duration::from_secs(2));
    assert!(run["log"].to_string().contains("max_run_ms"));
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_synchronous_script_stops_on_owner_close() {
    let home = home();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let _ = create_session(&mut client, home.path()).await;
    let definition = json!({
        "schema": "dim.workflow/v2",
        "name": "close-loop",
        "description": "Close loop",
        "execution": {"kind": "script", "language": "javascript", "source": "const end = Date.now() + 3000; while (Date.now() < end) {} return 1"}
    });
    let _: Value = client
        .typed(
            "workflow.save",
            json!({"source": "user", "document": definition}),
        )
        .await
        .unwrap();
    let _: Value = client
        .typed(
            "workflow.start",
            json!({"name": "close-loop", "cwd": home.path(), "params": {}}),
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let started = std::time::Instant::now();
    server.shutdown();
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stage_prompt_at_the_limit_passes_the_json_bound() {
    let home = home();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let _ = create_session(&mut client, home.path()).await;
    let prompt = serde_json::to_string(&"x".repeat(32 * 1024)).unwrap();
    let source =
        format!("await workflow.stage({{id: 'q', prompt: {prompt}}}); return {{ok: true}}");
    let definition = json!({
        "schema": "dim.workflow/v2",
        "name": "prompt-limit",
        "description": "Prompt limit",
        "execution": {"kind": "script", "language": "javascript", "source": source}
    });
    let _: Value = client
        .typed(
            "workflow.save",
            json!({"source": "user", "document": definition}),
        )
        .await
        .unwrap();
    let started: Value = client
        .typed(
            "workflow.start",
            json!({"name": "prompt-limit", "cwd": home.path(), "params": {}}),
        )
        .await
        .unwrap();
    let run_id = started["run_id"].as_str().unwrap();
    let run = wait_for(&mut client, run_id, |status| {
        status["state"] != json!("running")
    })
    .await;
    assert_eq!(run["state"], json!("completed"), "{run}");
    assert_eq!(run["stages"][0]["state"], json!("completed"), "{run}");
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_result_over_the_bound_fails() {
    let home = home();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let _ = create_session(&mut client, home.path()).await;
    let definition = json!({
        "schema": "dim.workflow/v2",
        "name": "large",
        "description": "Large",
        "execution": {"kind": "script", "language": "javascript", "source": "return 'x'.repeat(70000)"}
    });
    let _: Value = client
        .typed(
            "workflow.save",
            json!({"source": "user", "document": definition}),
        )
        .await
        .unwrap();
    let started: Value = client
        .typed(
            "workflow.start",
            json!({"name": "large", "cwd": home.path(), "params": {}}),
        )
        .await
        .unwrap();
    let run_id = started["run_id"].as_str().unwrap();
    let run = wait_for(&mut client, run_id, |status| {
        status["state"] == json!("failed")
    })
    .await;
    assert!(run["result_text"].is_null());
    assert!(run["log"].to_string().contains("limit_exceeded"));
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_interrupts_a_running_script() {
    let home = home();
    let script = script();
    script.hold("hold");
    let server = start_with(home.path(), script.clone()).await;
    let mut client = connect(&server).await;
    let _ = create_session(&mut client, home.path()).await;
    let definition = json!({
        "schema": "dim.workflow/v2",
        "name": "stop-script",
        "description": "Stop",
        "execution": {"kind": "script", "language": "javascript", "source": "await workflow.stage({id: 'a', prompt: 'hold'}); return {done: true}"}
    });
    let _: Value = client
        .typed(
            "workflow.save",
            json!({"source": "user", "document": definition}),
        )
        .await
        .unwrap();
    let started: Value = client
        .typed(
            "workflow.start",
            json!({"name": "stop-script", "cwd": home.path(), "params": {}}),
        )
        .await
        .unwrap();
    let run_id = started["run_id"].as_str().unwrap();
    wait_for(&mut client, run_id, |status| {
        status["stages"][0]["state"] == json!("running")
    })
    .await;
    let stopped: Value = client
        .typed("workflow.stop", json!({"run_id": run_id}))
        .await
        .unwrap();
    assert_eq!(stopped["state"], json!("stopped"));
    assert!(stopped["result_text"].is_null());
    assert!(
        stopped["stages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|stage| { stage["state"] == json!("stopped") })
    );
    script.release();
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_result_reports_to_its_starter() {
    let home = home();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path()).await;
    let definition = json!({
        "schema": "dim.workflow/v2",
        "name": "report-script",
        "description": "Report",
        "execution": {"kind": "script", "language": "javascript", "source": "return {answer: 42}"}
    });
    let _: Value = client
        .typed(
            "workflow.save",
            json!({"source": "user", "document": definition}),
        )
        .await
        .unwrap();
    let started: Value = client
        .typed(
            "workflow.start",
            json!({
                "name": "report-script",
                "cwd": home.path(),
                "params": {},
                "report_to": {"session_id": session, "branch_id": "main"}
            }),
        )
        .await
        .unwrap();
    let run_id = started["run_id"].as_str().unwrap();
    wait_for(&mut client, run_id, |status| {
        status["report"]["state"] == json!("delivered")
    })
    .await;
    let page: Value = client
        .typed(
            "session.history",
            json!({"sessionId": session, "branchId": "main", "after": 0, "limit": 256}),
        )
        .await
        .unwrap();
    let text = page.to_string();
    assert!(text.contains("dim-workflow kind=\\\"report\\\""));
    assert!(text.contains("&quot;answer&quot;:42"));
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_interrupts_a_running_stage() {
    let home = home();
    let script = script();
    script.hold("hold");
    let server = start_with(home.path(), script.clone()).await;
    let mut client = connect(&server).await;
    let _ = create_session(&mut client, home.path()).await;
    let definition = json!({
        "schema": "dim.workflow/v1",
        "name": "review",
        "description": "Review",
        "steps": [{"stage": {"id": "analyze", "prompt": "hold"}}]
    });
    let _: Value = client
        .typed(
            "workflow.save",
            json!({"source": "user", "document": definition}),
        )
        .await
        .unwrap();
    let started: Value = client
        .typed(
            "workflow.start",
            json!({"name": "review", "cwd": home.path(), "params": {}}),
        )
        .await
        .unwrap();
    let run_id = started["run_id"].as_str().unwrap();
    wait_for(&mut client, run_id, |status| {
        status["stages"][0]["state"] == json!("running")
    })
    .await;

    let stopped: Value = client
        .typed("workflow.stop", json!({"run_id": run_id}))
        .await
        .unwrap();
    assert_eq!(stopped["state"], json!("stopped"));
    assert!(
        stopped["stages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|stage| { stage["state"] == json!("stopped") })
    );
    script.release();
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_settles_a_running_run_as_interrupted() {
    let home = home();
    let script = script();
    script.hold("hold");
    let server = start_with(home.path(), script.clone()).await;
    let mut client = connect(&server).await;
    let _ = create_session(&mut client, home.path()).await;
    let definition = json!({
        "schema": "dim.workflow/v1",
        "name": "review",
        "description": "Review",
        "steps": [{"stage": {"id": "analyze", "prompt": "hold"}}]
    });
    let _: Value = client
        .typed(
            "workflow.save",
            json!({"source": "user", "document": definition}),
        )
        .await
        .unwrap();
    let started: Value = client
        .typed(
            "workflow.start",
            json!({"name": "review", "cwd": home.path(), "params": {}}),
        )
        .await
        .unwrap();
    let run_id = started["run_id"].as_str().unwrap();
    wait_for(&mut client, run_id, |status| {
        status["stages"][0]["state"] == json!("running")
    })
    .await;
    script.release();
    drop(client);
    server.shutdown();
    let _ = server.join().await;

    let restarted = start(home.path()).await;
    let mut client = connect(&restarted).await;
    let status: Value = client
        .typed("workflow.status", json!({"run_id": run_id}))
        .await
        .unwrap();
    assert_eq!(status["state"], json!("interrupted"));
    assert!(
        status["stages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|stage| { matches!(stage["state"].as_str(), Some("lost" | "stopped")) }),
        "{status}"
    );
    restarted.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_symlinked_cwd_starts_a_run() {
    let home = home();
    let link_dir = tempfile::tempdir().unwrap();
    let link = link_dir.path().join("project");
    std::os::unix::fs::symlink(home.path(), &link).unwrap();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let _session = create_session(&mut client, &link).await;

    let canonical = std::fs::canonicalize(&link)
        .unwrap()
        .to_string_lossy()
        .to_string();
    let settings_document = json!({
        "definitions": {},
        "projectEnabled": {canonical.clone(): {"review": true}},
        "max_concurrent_runs": 4,
        "max_concurrent_stages": 4
    });
    let read: Value = client
        .rpc(
            "settings.read",
            json!({"source": "workflow", "scope": "user"}),
        )
        .await
        .unwrap();
    let _: Value = client
        .rpc(
            "settings.update",
            json!({
                "source": "workflow",
                "scope": "user",
                "expectedRevision": read["revision"],
                "document": settings_document
            }),
        )
        .await
        .unwrap();

    let definition = json!({
        "schema": "dim.workflow/v1",
        "name": "review",
        "description": "Review",
        "steps": [{"stage": {"id": "analyze", "prompt": "Analyze"}}]
    });
    let text = serde_json::to_string(&definition).unwrap();
    let saved: Value = client
        .typed(
            "workflow.save",
            json!({"source": "project", "cwd": &link, "document": text}),
        )
        .await
        .unwrap();
    assert_eq!(saved["name"], json!("review"));

    let listed: Value = client
        .typed("workflow.list", json!({"cwd": &link}))
        .await
        .unwrap();
    let entry = listed["definitions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == json!("review") && entry["source"] == json!("project"))
        .expect("the project definition lists");
    assert_eq!(entry["enabled"], json!(true));

    let started: Value = client
        .typed(
            "workflow.start",
            json!({"name": "review", "cwd": &link, "params": {}}),
        )
        .await
        .unwrap();
    let run_id = started["run_id"].as_str().unwrap();
    let waited = wait_for(&mut client, run_id, |status| {
        status["state"] == json!("completed")
    })
    .await;
    assert_eq!(waited["stages"][0]["state"], json!("completed"));
    assert_eq!(waited["stages"][0]["result_text"], json!("done"));
    assert_eq!(waited["cwd"], json!(canonical));

    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_relative_cwd_is_rejected_by_management_calls() {
    let home = home();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let _session = create_session(&mut client, home.path()).await;

    let ups = "../".repeat(
        std::env::current_dir()
            .unwrap()
            .components()
            .filter(|component| matches!(component, std::path::Component::Normal(_)))
            .count(),
    );
    let relative = std::path::PathBuf::from(ups).join(home.path().strip_prefix("/").unwrap());
    assert!(relative.is_relative(), "{relative:?} is a relative input");
    assert_eq!(
        std::fs::canonicalize(&relative).unwrap(),
        std::fs::canonicalize(home.path()).unwrap(),
        "{relative:?} resolves to the authorized project"
    );

    let definition = json!({
        "schema": "dim.workflow/v1",
        "name": "review",
        "description": "Review",
        "steps": [{"stage": {"id": "analyze", "prompt": "Analyze"}}]
    });
    let text = serde_json::to_string(&definition).unwrap();
    let saved: Value = client
        .typed(
            "workflow.save",
            json!({"source": "project", "cwd": home.path(), "document": text}),
        )
        .await
        .unwrap();
    assert_eq!(saved["name"], json!("review"));
    let written = home.path().join(".dimcode/workflows/review.yaml");
    assert!(written.exists());

    let assert_rejected = |error: dim_client::Error, method: &str| {
        assert_eq!(
            dim_client::app_error(&error),
            Some("definition_source_failed"),
            "{method}: {error:?}"
        );
        assert!(
            format!("{error:?}").contains("unauthorized project"),
            "{method}: {error:?}"
        );
    };

    let error = client
        .typed::<Value>("workflow.list", json!({"cwd": &relative}))
        .await
        .unwrap_err();
    assert_rejected(error, "workflow.list");

    let error = client
        .typed::<Value>(
            "workflow.save",
            json!({"source": "project", "cwd": &relative, "document": text}),
        )
        .await
        .unwrap_err();
    assert_rejected(error, "workflow.save");

    let error = client
        .typed::<Value>(
            "workflow.start",
            json!({"name": "review", "cwd": &relative, "params": {}}),
        )
        .await
        .unwrap_err();
    assert_rejected(error, "workflow.start");

    let statuses: Value = client.typed("workflow.status", json!({})).await.unwrap();
    assert_eq!(statuses, json!([]), "no run starts from a relative cwd");

    let listed: Value = client
        .typed("workflow.list", json!({"cwd": home.path()}))
        .await
        .unwrap();
    assert!(
        listed["definitions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["name"] == json!("review") && entry["source"] == json!("project")),
        "the authorized project itself stays intact and still lists through the absolute spelling"
    );

    server.shutdown();
}
