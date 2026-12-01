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
            .all(|stage| { stage["state"] == json!("lost") }),
        "{status}"
    );
    restarted.shutdown();
}
