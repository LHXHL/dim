#![cfg(unix)]

mod support;

use dim_agent_types::ToolCall;
use dim_client::Message;
use dim_workflow::run_archive::{
    CallerRef, INDEX_FORMAT, ReportState, ReportTarget, ResultRecord, RunArchive, RunIndex,
    RunIndexEntry, RunRecord, RunSource, RunState, ScriptSnapshot, StartedBy,
};
use dim_workflow::script_definition::source_hash;
use serde_json::{Value, json};
use std::time::Duration;
use support::{connect, create_session, script, start, start_with, start_with_defaults};

fn home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        home.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    home
}

fn script_with(name: &str, body: &str) -> String {
    format!(
        "export const meta = {{\"schema\":\"dim.workflow/script/v1\",\"name\":\"{name}\",\"description\":\"A test script\"}};\n{body}"
    )
}

async fn submit(client: &mut dim_client::Client, home: &std::path::Path, body: &str) -> String {
    let submitted: Value = client
        .typed(
            "workflow.submit",
            json!({"script": script_with("review-changes", body), "cwd": home}),
        )
        .await
        .unwrap();
    submitted["run_id"].as_str().unwrap().to_string()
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
async fn a_submitted_script_runs_stages_and_reports_its_result() {
    let home = home();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path()).await;
    let body = "const first = await workflow.stage({ prompt: \"review a\", label: \"review:a\" });\n\
                const second = await workflow.stage({ prompt: \"review b\" });\n\
                return { first, second };";
    let submitted: Value = client
        .typed(
            "workflow.submit",
            json!({
                "script": script_with("review-changes", body),
                "cwd": home.path(),
                "report_to": {"session_id": session, "branch_id": "main"},
            }),
        )
        .await
        .unwrap();
    let run_id = submitted["run_id"].as_str().unwrap().to_string();

    let status = wait_for(&mut client, &run_id, |status| {
        status["run"]["state"] == json!("completed")
    })
    .await;
    assert_eq!(status["run"]["name"], json!("review-changes"));
    let activities = status["activities"]["items"].as_array().unwrap();
    assert_eq!(status["activities"]["total"], json!(2));
    assert_eq!(activities.len(), 2);
    assert!(
        activities
            .iter()
            .all(|activity| activity["state"] == json!("completed"))
    );
    assert_eq!(activities[0]["label"], json!("review:a"));
    assert_eq!(activities[0]["output_preview"], json!("done"));
    assert!(activities[0]["session_id"].is_string());
    let preview = status["run"]["result"]["preview"].as_str().unwrap();
    assert!(preview.contains("\"first\":\"done\""), "{preview}");
    assert_eq!(status["run"]["error"], Value::Null);

    let reported = wait_for(&mut client, &run_id, |status| {
        status["run"]["report"]["state"] == json!("delivered")
    })
    .await;
    assert_eq!(reported["run"]["report"]["state"], json!("delivered"));
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_terminal_run_deletes_its_stage_sessions() {
    let home = home();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let _session = create_session(&mut client, home.path()).await;
    let body = "const first = await workflow.stage({ prompt: \"review a\" });\nreturn { first };";
    let submitted: Value = client
        .typed(
            "workflow.submit",
            json!({"script": script_with("review-changes", body), "cwd": home.path()}),
        )
        .await
        .unwrap();
    let run_id = submitted["run_id"].as_str().unwrap().to_string();

    let status = wait_for(&mut client, &run_id, |status| {
        status["run"]["state"] == json!("completed")
    })
    .await;
    let stage_session = status["activities"]["items"][0]["session_id"]
        .as_str()
        .unwrap()
        .to_string();

    wait_for_stage_sessions_gone(&mut client, &stage_session).await;

    let stored = std::fs::read(
        home.path()
            .join("workflow/runs")
            .join(&run_id)
            .join("activities/000000-00.json"),
    )
    .unwrap();
    let stored: Value = serde_json::from_slice(&stored).unwrap();
    assert_eq!(
        stored["session_id"],
        json!(stage_session),
        "the activity keeps the id as history"
    );
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tool_reads_the_full_result_and_every_stage_output_after_the_sessions_are_gone() {
    let home = home();
    let model = script();
    let stages: Vec<String> = ["one", "two", "three", "four"]
        .into_iter()
        .map(|tail| format!("{}|{tail}", "一".repeat(1_600)))
        .collect();
    for (tail, text) in ["one", "two", "three", "four"].into_iter().zip(&stages) {
        model.answer(&format!("STAGE-PROMPT-{}", tail.to_uppercase()), text);
    }
    let payload = "z".repeat(30_000);
    let expected = json!({
        "stages": stages,
        "payload": payload,
    });

    let server = start_with(home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path()).await;
    let body = "const one = await workflow.stage({ prompt: \"STAGE-PROMPT-\" + \"ONE\", label: \"review:one\" });\n\
                const two = await workflow.stage({ prompt: \"STAGE-PROMPT-\" + \"TWO\", label: \"review:two\" });\n\
                const three = await workflow.stage({ prompt: \"STAGE-PROMPT-\" + \"THREE\" });\n\
                const four = await workflow.stage({ prompt: \"STAGE-PROMPT-\" + \"FOUR\" });\n\
                return { stages: [one, two, three, four], payload: args.payload };";

    model.push(vec![ToolCall {
        id: "call-submit".into(),
        name: "workflow".into(),
        input: json!({"action": "submit", "script": script_with("review-changes", body), "args": {"payload": payload}})
            .as_object()
            .unwrap()
            .clone(),
    }]);
    client
        .rpc(
            "session.submit",
            json!({"sessionId": session, "branchId": "main", "text": "run the review workflow"}),
        )
        .await
        .unwrap();
    let run_id = wait_for_run(home.path(), "tool").await;
    let status = wait_for(&mut client, &run_id, |status| {
        status["run"]["state"] == json!("completed")
    })
    .await;
    assert_eq!(status["activities"]["total"], json!(4), "{status}");
    let activities = status["activities"]["items"].as_array().unwrap();
    let stage_sessions: Vec<String> = (0..stages.len())
        .map(|index| {
            let item = activities
                .iter()
                .find(|item| item["call_index"] == json!(index))
                .unwrap_or_else(|| panic!("the status names stage {index}: {status}"));
            assert_eq!(item["attempt"], json!(0), "stage {index} attempt");
            item["session_id"].as_str().unwrap().to_string()
        })
        .collect();
    wait_for_report(&mut client, &session, &run_id).await;
    for stage_session in &stage_sessions {
        wait_for_stage_sessions_gone(&mut client, stage_session).await;
    }

    let (status_text, is_error) = tool(
        &mut client,
        &model,
        &session,
        "call-status",
        json!({"action": "status", "run_id": run_id}),
    )
    .await;
    assert!(!is_error, "{status_text}");
    assert!(
        status_text.contains("workflow \"review-changes\": completed"),
        "{status_text}"
    );
    assert!(status_text.contains("activities: 4/4"), "{status_text}");
    assert!(!status_text.contains("next_cursor"), "{status_text}");
    for (index, text) in stages.iter().enumerate() {
        assert!(
            status_text.contains(&format!("\n  stage {index} (attempt 0")),
            "the status names stage {index}: {status_text}"
        );
        assert!(
            status_text.contains(&format!(": completed, {} bytes", text.len())),
            "the status names the size of stage {index}: {status_text}"
        );
    }
    assert!(
        status_text.contains("label \"review:one\""),
        "{status_text}"
    );
    assert!(
        status_text.contains("label \"review:two\""),
        "{status_text}"
    );

    let pages = read_result_pages(&mut client, &run_id).await;
    assert!(pages.len() > 1, "the result is read in parts");
    let joined: String = pages.iter().map(|page| page.content.as_str()).collect();
    assert!(joined.len() > 32 * 1024, "{}", joined.len());
    assert!(joined.len() < 64 * 1024, "{}", joined.len());
    let archived = RunArchive::new(home.path()).read_result(&run_id).unwrap();
    assert_eq!(
        archived.value, expected,
        "the archive holds the script result"
    );
    let compact = serde_json::to_string(&archived.value).unwrap();
    assert_eq!(
        joined, compact,
        "the parts join back into the archived result byte for byte"
    );
    let head = pages[0].content.clone();
    assert_eq!(pages[0].total_bytes, joined.len() as u64);
    assert_eq!(pages[1].offset, head.len() as u64);

    let (head_text, is_error) = tool(
        &mut client,
        &model,
        &session,
        "call-read-head",
        json!({"action": "read", "run_id": run_id}),
    )
    .await;
    assert!(!is_error, "{head_text}");
    assert_eq!(
        head_text,
        format!(
            "workflow \"review-changes\" result\nrun: {run_id}\nbytes: 0..{} of {}\nnext: offset {}\n\n{head}",
            head.len(),
            joined.len(),
            head.len()
        )
    );

    let (tail_text, is_error) = tool(
        &mut client,
        &model,
        &session,
        "call-read-tail",
        json!({"action": "read", "run_id": run_id, "offset": head.len()}),
    )
    .await;
    assert!(!is_error, "{tail_text}");
    let tail = &joined[head.len()..];
    assert_eq!(
        tail_text,
        format!(
            "workflow \"review-changes\" result\nrun: {run_id}\nbytes: {}..{} of {} (complete)\n\n{tail}",
            head.len(),
            joined.len(),
            joined.len()
        )
    );

    for (index, text) in stages.iter().enumerate() {
        let (stage_text, is_error) = tool(
            &mut client,
            &model,
            &session,
            &format!("call-read-stage-{index}"),
            json!({"action": "read", "run_id": run_id, "call_index": index}),
        )
        .await;
        assert!(!is_error, "{stage_text}");
        assert_eq!(
            stage_text,
            format!(
                "workflow \"review-changes\" stage {index}, attempt 0\nrun: {run_id}\nbytes: 0..{} of {} (complete)\n\n{text}",
                text.len(),
                text.len()
            )
        );
    }

    let stage: Value = client
        .typed(
            "workflow.read",
            json!({"run_id": run_id, "call_index": 0, "attempt": 0}),
        )
        .await
        .unwrap();
    assert_eq!(stage["content"], json!(stages[0]));
    assert_eq!(stage["call_index"], json!(0));
    assert_eq!(stage["attempt"], json!(0));
    assert_eq!(stage["offset"], json!(0));
    assert!(stage["next_offset"].is_null());

    let other = create_session(&mut client, home.path()).await;
    let (hidden, hidden_error) = tool(
        &mut client,
        &model,
        &other,
        "call-hidden",
        json!({"action": "read", "run_id": run_id}),
    )
    .await;
    let (unknown, unknown_error) = tool(
        &mut client,
        &model,
        &other,
        "call-unknown",
        json!({"action": "read", "run_id": "run-missing"}),
    )
    .await;
    assert!(hidden_error, "{hidden}");
    assert!(unknown_error, "{unknown}");
    assert_eq!(hidden, unknown);
    assert!(hidden.contains("run_not_found"), "{hidden}");
    assert!(hidden.contains("the run was not found"), "{hidden}");
    server.shutdown();
}

struct ResultPage {
    offset: u64,
    total_bytes: u64,
    content: String,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_damaged_run_record_reads_as_a_missing_run_for_every_session() {
    let home = home();
    let model = script();
    let server = start_with(home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path()).await;
    let submitted: Value = client
        .typed(
            "workflow.submit",
            json!({
                "script": script_with("review-changes", "return 1;"),
                "cwd": home.path(),
                "report_to": {"session_id": session, "branch_id": "main"},
            }),
        )
        .await
        .unwrap();
    let run_id = submitted["run_id"].as_str().unwrap().to_string();
    wait_for(&mut client, &run_id, |status| {
        status["run"]["report"]["state"] == json!("delivered")
    })
    .await;
    let other = create_session(&mut client, home.path()).await;
    let archive = RunArchive::new(home.path());
    let run_file = archive.run_file(&run_id).unwrap();
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let cleaned = std::fs::read(&run_file).ok().and_then(|bytes| {
                serde_json::from_slice::<Value>(&bytes)
                    .ok()
                    .filter(|run| run["stage_sessions_cleaned"] == json!(true))
            });
            if cleaned.is_some() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the terminal run finishes its cleanup before the record is damaged");
    let stored = std::fs::read(&run_file).unwrap();
    let mut rejected: Value = serde_json::from_slice(&stored).unwrap();
    rejected["result_file"] = Value::Null;

    let damaged = [
        (b"{".to_vec(), "run record must be JSON"),
        (
            serde_json::to_vec(&rejected).unwrap(),
            "a completed run must have a result file",
        ),
    ];
    for (variant, (bytes, reason)) in damaged.into_iter().enumerate() {
        std::fs::write(&run_file, &bytes).unwrap();
        for input in [
            json!({"action": "status", "run_id": run_id}),
            json!({"action": "read", "run_id": run_id}),
            json!({"action": "control", "run_id": run_id, "control": "stop"}),
        ] {
            let action = input["action"].as_str().unwrap().to_string();
            let (starter, starter_error) = tool(
                &mut client,
                &model,
                &session,
                &format!("call-damaged-{variant}-{action}-starter"),
                input.clone(),
            )
            .await;
            let (outsider, outsider_error) = tool(
                &mut client,
                &model,
                &other,
                &format!("call-damaged-{variant}-{action}-outsider"),
                input.clone(),
            )
            .await;
            let mut missing_input = input;
            missing_input["run_id"] = json!("run-missing");
            let (missing, missing_error) = tool(
                &mut client,
                &model,
                &session,
                &format!("call-damaged-{variant}-{action}-missing"),
                missing_input,
            )
            .await;
            assert!(starter_error && outsider_error && missing_error);
            assert_eq!(starter, missing, "{reason}: {action}");
            assert_eq!(outsider, missing, "{reason}: {action}");
            assert!(starter.contains("run_not_found"), "{starter}");
            assert!(
                !starter.contains(reason) && !starter.contains(home.path().to_str().unwrap()),
                "{starter}"
            );
        }
        for (method, params) in [
            ("workflow.status", json!({"run_id": run_id})),
            ("workflow.read", json!({"run_id": run_id})),
            (
                "workflow.control",
                json!({"run_id": run_id, "action": "stop"}),
            ),
        ] {
            let error = client.rpc(method, params).await.unwrap_err();
            assert_eq!(
                dim_client::app_error(&error),
                Some("invalid_data"),
                "{error}"
            );
            assert!(error.to_string().contains(reason), "{method}: {error}");
            if method == "workflow.read" {
                assert!(
                    !error.to_string().contains(home.path().to_str().unwrap()),
                    "{error}"
                );
            }
        }
    }

    std::fs::write(&run_file, &stored).unwrap();
    for input in [
        json!({"action": "status", "run_id": "run/1"}),
        json!({"action": "read", "run_id": "run/1"}),
        json!({"action": "control", "run_id": "run/1", "control": "stop"}),
    ] {
        let action = input["action"].as_str().unwrap().to_string();
        let (text, is_error) = tool(
            &mut client,
            &model,
            &session,
            &format!("call-format-{action}"),
            input,
        )
        .await;
        assert!(is_error, "{text}");
        assert!(text.contains("invalid run id"), "{text}");
        assert!(!text.contains("run_not_found"), "{text}");
    }
    server.shutdown();
}

async fn read_result_pages(client: &mut dim_client::Client, run_id: &str) -> Vec<ResultPage> {
    let mut pages = Vec::new();
    let mut offset = 0;
    loop {
        let page: Value = client
            .typed("workflow.read", json!({"run_id": run_id, "offset": offset}))
            .await
            .unwrap();
        assert!(page["call_index"].is_null(), "{page}");
        assert!(page["attempt"].is_null(), "{page}");
        assert_eq!(page["offset"], json!(offset), "the page starts where asked");
        pages.push(ResultPage {
            offset,
            total_bytes: page["total_bytes"].as_u64().unwrap(),
            content: page["content"].as_str().unwrap().to_string(),
        });
        match page["next_offset"].as_u64() {
            Some(next) => offset = next,
            None => return pages,
        }
    }
}

async fn tool(
    client: &mut dim_client::Client,
    model: &std::sync::Arc<support::Script>,
    session: &str,
    id: &str,
    input: Value,
) -> (String, bool) {
    client
        .rpc(
            "session.idle",
            json!({"sessionId": session, "branchId": "main"}),
        )
        .await
        .unwrap();
    model.push(vec![ToolCall {
        id: id.into(),
        name: "workflow".into(),
        input: input.as_object().unwrap().clone(),
    }]);
    client
        .rpc(
            "session.submit",
            json!({"sessionId": session, "branchId": "main", "text": "call the workflow tool"}),
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            if let Some(result) = model.tool_result(id) {
                return result;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the tool call answers")
}

async fn wait_for_stage_sessions_gone(client: &mut dim_client::Client, stage_session: &str) {
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let read = client
                .rpc(
                    "session.history",
                    json!({"sessionId": stage_session, "branchId": "main", "after": 0, "limit": 16}),
                )
                .await;
            if read.is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the stage Sessions are deleted once the run ends");
}

async fn wait_for_report(client: &mut dim_client::Client, session: &str, run_id: &str) {
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let reported = input_blocks(client, session).await.iter().any(|block| {
                block.starts_with("<dim-workflow kind=\"report\"") && block.contains(run_id)
            });
            if reported {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the run reports to the Session that started it")
}

#[tokio::test(flavor = "multi_thread")]
async fn control_pauses_a_run_and_resume_replays_the_finished_stage() {
    let home = home();
    let model = script();
    model.hold("review a");
    let server = start_with(home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    let _session = create_session(&mut client, home.path()).await;
    let run_id = submit(
        &mut client,
        home.path(),
        "const first = await workflow.stage({ prompt: \"review a\" });\nreturn { first };",
    )
    .await;

    wait_for(&mut client, &run_id, |status| {
        status["activities"]["items"][0]["state"] == json!("running")
    })
    .await;
    let paused: Value = client
        .typed(
            "workflow.control",
            json!({"run_id": run_id, "action": "pause"}),
        )
        .await
        .unwrap();
    assert_eq!(paused["state"], json!("paused"));

    model.release();
    let resumed = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            if let Ok(resumed) = client
                .typed::<Value>(
                    "workflow.control",
                    json!({"run_id": run_id, "action": "resume"}),
                )
                .await
            {
                return resumed;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("a paused run resumes once its stages settle");
    assert_eq!(resumed["state"], json!("running"));
    assert_eq!(resumed["run_id"], json!(run_id));

    let status = wait_for(&mut client, &run_id, |status| {
        status["run"]["state"] == json!("completed")
    })
    .await;
    let activities = status["activities"]["items"].as_array().unwrap();
    assert_eq!(activities.len(), 1);
    assert_eq!(activities[0]["output_preview"], json!("done"));
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn control_stop_settles_the_run_without_a_report() {
    let home = home();
    let model = script();
    model.hold("review a");
    let server = start_with(home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    let _session = create_session(&mut client, home.path()).await;
    let run_id = submit(
        &mut client,
        home.path(),
        "const first = await workflow.stage({ prompt: \"review a\" });\nreturn { first };",
    )
    .await;
    wait_for(&mut client, &run_id, |status| {
        status["activities"]["items"][0]["state"] == json!("running")
    })
    .await;

    let stopped: Value = client
        .typed(
            "workflow.control",
            json!({"run_id": run_id, "action": "stop"}),
        )
        .await
        .unwrap();
    assert_eq!(stopped["state"], json!("stopping"));
    let status = wait_for(&mut client, &run_id, |status| {
        status["run"]["state"] == json!("stopped")
    })
    .await;
    assert_eq!(status["run"]["report"]["state"], json!("none"));
    assert!(status["run"]["result"].is_null());
    model.release();
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_accepted_while_a_paused_attempt_drains_settles_as_stopped() {
    let home = home();
    let model = script();
    model.hold("review a");
    let server = start_with(home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path()).await;
    client
        .rpc("session.attach", json!({"sessionId": session}))
        .await
        .unwrap();
    let submitted: Value = client
        .typed(
            "workflow.submit",
            json!({
                "script": script_with(
                    "review-changes",
                    "const first = await workflow.stage({ prompt: \"review a\" });\nreturn { first };"
                ),
                "cwd": home.path(),
                "report_to": {"session_id": session, "branch_id": "main"},
            }),
        )
        .await
        .unwrap();
    let run_id = submitted["run_id"].as_str().unwrap().to_string();
    wait_for(&mut client, &run_id, |status| {
        status["activities"]["items"][0]["state"] == json!("running")
    })
    .await;

    let paused: Value = client
        .typed(
            "workflow.control",
            json!({"run_id": run_id, "action": "pause"}),
        )
        .await
        .unwrap();
    assert_eq!(paused["state"], json!("paused"));
    let stopping: Value = client
        .typed(
            "workflow.control",
            json!({"run_id": run_id, "action": "stop"}),
        )
        .await
        .unwrap();
    assert_eq!(stopping["state"], json!("stopping"));

    model.release();
    let status = wait_for(&mut client, &run_id, |status| {
        status["run"]["state"] == json!("stopped")
    })
    .await;
    assert_eq!(status["run"]["state"], json!("stopped"));
    assert_eq!(status["run"]["report"]["state"], json!("none"));
    assert!(status["run"]["result"].is_null());

    let mut states = Vec::new();
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let Message::Notice { method, params } = client.next().await.unwrap() else {
                continue;
            };
            if method != "session.notice" || params["source"] != json!("workflow") {
                continue;
            }
            let event = params["data"].clone();
            if event["type"] != json!("run.changed") {
                continue;
            }
            states.push(event["state"].as_str().unwrap().to_string());
            if event["state"] == json!("stopped") {
                return;
            }
        }
    })
    .await
    .expect("the run announces its stop");
    assert_eq!(states, ["paused", "stopping", "stopped"]);
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn two_concurrent_resumes_admit_one_attempt() {
    let home = home();
    let model = script();
    model.hold("review a");
    let server = start_with(home.path(), model.clone()).await;
    let mut first = connect(&server).await;
    let mut second = connect(&server).await;
    let _session = create_session(&mut first, home.path()).await;
    let run_id = submit(
        &mut first,
        home.path(),
        "const first = await workflow.stage({ prompt: \"review a\" });\nreturn { first };",
    )
    .await;
    wait_for(&mut first, &run_id, |status| {
        status["activities"]["items"][0]["state"] == json!("running")
    })
    .await;
    let _paused: Value = first
        .typed(
            "workflow.control",
            json!({"run_id": run_id, "action": "pause"}),
        )
        .await
        .unwrap();
    model.release();

    let admitted = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let one = first.typed::<Value>(
                "workflow.control",
                json!({"run_id": run_id, "action": "resume"}),
            );
            let two = second.typed::<Value>(
                "workflow.control",
                json!({"run_id": run_id, "action": "resume"}),
            );
            match tokio::join!(one, two) {
                (Ok(run), Err(error)) | (Err(error), Ok(run)) => {
                    assert!(
                        error.to_string().contains("control_invalid"),
                        "the second resume is refused: {error}"
                    );
                    return run;
                }
                (Ok(_), Ok(_)) => panic!("two resumes admitted one run"),
                (Err(_), Err(_)) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
    })
    .await
    .expect("one resume is admitted once the paused attempt settled");
    assert_eq!(admitted["state"], json!("running"));

    let status = wait_for(&mut first, &run_id, |status| {
        status["run"]["state"] == json!("completed")
    })
    .await;
    assert_eq!(status["run"]["state"], json!("completed"));
    assert_eq!(status["activities"]["items"].as_array().unwrap().len(), 1);
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stage_carries_its_marker_and_the_options_it_asks_for() {
    let home = home();
    let model = script();
    model.hold("review a");
    let server = start_with(home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    let _session = create_session(&mut client, home.path()).await;
    let run_id = submit(
        &mut client,
        home.path(),
        "const first = await workflow.stage({\n\
         prompt: \"review a\", label: \"review:a\", phase: \"Review\", \
         tools: [\"echo\"], skills: [\"workflow-authoring\"] });\n\
         return { first };",
    )
    .await;

    let status = wait_for(&mut client, &run_id, |status| {
        status["activities"]["items"][0]["state"] == json!("running")
    })
    .await;
    let stage_session = status["activities"]["items"][0]["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    let marker = format!(
        "<dim-workflow kind=\"stage\" run=\"{run_id}\" call=\"0\" phase=\"Review\" label=\"review:a\"></dim-workflow>"
    );
    let blocks = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let blocks = input_blocks(&mut client, &stage_session).await;
            if blocks.iter().any(|text| text == &marker) {
                return blocks;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the stage input is published");
    assert!(
        blocks.iter().any(|text| text == &marker),
        "the stage input opens with its marker: {blocks:?}"
    );

    model.release();
    let status = wait_for(&mut client, &run_id, |status| {
        status["run"]["state"] == json!("completed") || status["run"]["state"] == json!("failed")
    })
    .await;
    assert_eq!(status["run"]["state"], json!("completed"), "{status}");
    let activity = &status["activities"]["items"][0];
    assert_eq!(activity["phase"], json!("Review"));
    assert_eq!(activity["label"], json!("review:a"));
    let recorded: Value = serde_json::from_slice(
        &std::fs::read(
            home.path()
                .join("workflow/runs")
                .join(&run_id)
                .join("activities/000000-00.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(recorded["tools"], json!(["echo"]));
    assert_eq!(recorded["skills"], json!(["workflow-authoring"]));
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stage_that_asks_for_an_unknown_tool_fails_with_a_code() {
    let home = home();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let _session = create_session(&mut client, home.path()).await;
    let run_id = submit(
        &mut client,
        home.path(),
        "await workflow.stage({ prompt: \"review a\", tools: [\"no-such-tool\"] });\nreturn { ok: true };",
    )
    .await;

    let status = wait_for(&mut client, &run_id, |status| {
        status["run"]["state"] == json!("failed")
    })
    .await;
    assert_eq!(status["run"]["error"]["code"], json!("stage_failed"));
    assert!(
        status["run"]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no-such-tool"),
        "{status}"
    );
    let activity = &status["activities"]["items"][0];
    assert_eq!(activity["state"], json!("failed"));
    assert_eq!(activity["error"]["code"], json!("stage_failed"));
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_authoring_skill_is_offered_on_demand_and_no_action_needs_it() {
    let home = home();
    let model = script();
    let server = start_with(home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    let _session = create_session(&mut client, home.path()).await;

    let skill = home
        .path()
        .join("workflow/skills/workflow-authoring/SKILL.md");
    tokio::time::timeout(Duration::from_secs(60), async {
        while !skill.exists() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the native owner offers its bundled Skill");
    let text = std::fs::read_to_string(&skill).unwrap();
    assert!(
        text.starts_with("---\nname: workflow-authoring\n"),
        "{text}"
    );
    let catalog: Value = client
        .typed("skills.catalog", json!({"cwd": home.path()}))
        .await
        .unwrap();
    assert!(
        catalog["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["name"] == json!("workflow-authoring")
                && entry["source"] == json!("plugin:workflow")),
        "the catalog offers the bundled Skill: {catalog}"
    );

    let saved: Value = client
        .typed(
            "workflow.save",
            json!({
                "source": "user",
                "name": "review-changes",
                "script": script_with(
                    "review-changes",
                    "return { first: await workflow.stage({ prompt: \"review a\" }) };"
                ),
            }),
        )
        .await
        .unwrap();
    assert!(saved["path"].is_string(), "{saved}");
    let started: Value = client
        .typed(
            "workflow.start",
            json!({"name": "review-changes", "cwd": home.path()}),
        )
        .await
        .unwrap();
    let run_id = started["run_id"].as_str().unwrap();
    let status = wait_for(&mut client, run_id, |status| {
        status["run"]["state"] == json!("completed")
    })
    .await;
    assert_eq!(
        status["run"]["result"]["preview"],
        json!("{\"first\":\"done\"}")
    );

    let texts = model.texts();
    assert!(
        !texts.contains("Anti-patterns"),
        "the guide's body stays on demand: {texts}"
    );
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_project_script_is_started_only_after_the_workspace_enables_it() {
    let home = home();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let _session = create_session(&mut client, home.path()).await;
    let saved: Value = client
        .typed(
            "workflow.save",
            json!({
                "source": "project",
                "cwd": home.path(),
                "name": "local-check",
                "script": script_with("local-check", "return { ok: true };"),
            }),
        )
        .await
        .unwrap();
    assert!(
        saved["path"]
            .as_str()
            .unwrap()
            .ends_with(".dimcode/workflows/local-check.js"),
        "{saved}"
    );

    let listed: Value = client
        .typed("workflow.list", json!({"cwd": home.path()}))
        .await
        .unwrap();
    let entry = listed["scripts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == json!("local-check"))
        .unwrap();
    assert_eq!(entry["source"], json!("project"));
    assert_eq!(entry["enabled"], json!(false));

    assert!(
        client
            .typed::<Value>(
                "workflow.start",
                json!({"name": "local-check", "cwd": home.path()}),
            )
            .await
            .is_err()
    );

    let enabled: Value = client
        .typed(
            "workflow.enable",
            json!({"cwd": home.path(), "name": "local-check", "enabled": true}),
        )
        .await
        .unwrap();
    assert_eq!(enabled["enabled"], json!(true));
    assert_eq!(enabled["revision"], json!(1));

    let started: Value = client
        .typed(
            "workflow.start",
            json!({"name": "local-check", "cwd": home.path()}),
        )
        .await
        .unwrap();
    let run_id = started["run_id"].as_str().unwrap();
    let status = wait_for(&mut client, run_id, |status| {
        status["run"]["state"] == json!("completed")
    })
    .await;
    assert_eq!(status["run"]["result"]["preview"], json!("{\"ok\":true}"));
    server.shutdown();
}

async fn input_blocks(client: &mut dim_client::Client, session: &str) -> Vec<String> {
    let page: Value = client
        .rpc(
            "session.history",
            json!({"sessionId": session, "branchId": "main", "after": 0, "limit": 256}),
        )
        .await
        .unwrap();
    page["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["type"] == json!("input") && event["name"] == json!("message"))
        .flat_map(|event| {
            event["data"]["blocks"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .filter(|block| block["type"] == json!("raw"))
        .filter_map(|block| block["text"].as_str().map(str::to_string))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_announces_every_change_on_the_session_that_started_it() {
    let home = home();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path()).await;
    client
        .rpc("session.attach", json!({"sessionId": session}))
        .await
        .unwrap();
    let body = "const first = await workflow.stage({ prompt: \"review a\", label: \"review:a\" });\n\
                workflow.log(\"reviewed a\");\n\
                return { first };";
    let submitted: Value = client
        .typed(
            "workflow.submit",
            json!({
                "script": script_with("review-changes", body),
                "cwd": home.path(),
                "report_to": {"session_id": session, "branch_id": "main"},
            }),
        )
        .await
        .unwrap();
    let run_id = submitted["run_id"].as_str().unwrap().to_string();

    let events = tokio::time::timeout(Duration::from_secs(60), async {
        let mut events: Vec<Value> = Vec::new();
        loop {
            let Message::Notice { method, params } = client.next().await.unwrap() else {
                continue;
            };
            if method != "session.notice" || params["source"] != json!("workflow") {
                continue;
            }
            assert_eq!(params["sessionId"], json!(session));
            assert_eq!(params["kind"], json!("event"));
            let event = params["data"].clone();
            assert_eq!(event["version"], json!(1));
            assert_eq!(event["run_id"], json!(run_id));
            assert!(event["at"].as_str().is_some(), "{event}");
            let settled =
                event["type"] == json!("report.changed") && event["state"] == json!("delivered");
            events.push(event);
            if settled {
                return events;
            }
        }
    })
    .await
    .expect("the run announces its delivered report");

    let seen: Vec<(String, String)> = events
        .iter()
        .map(|event| {
            (
                event["type"].as_str().unwrap().to_string(),
                event["state"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        vec![
            ("activity.changed".into(), "queued".into()),
            ("activity.changed".into(), "running".into()),
            ("activity.changed".into(), "completed".into()),
            ("progress.log".into(), "running".into()),
            ("run.changed".into(), "completed".into()),
            ("report.changed".into(), "pending".into()),
            ("report.changed".into(), "delivered".into()),
        ]
    );
    assert_eq!(
        events
            .iter()
            .map(|event| event["sequence"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        (1..=7).collect::<Vec<u64>>()
    );
    assert_eq!(events[2]["call_index"], json!(0));
    assert_eq!(events[2]["attempt"], json!(0));
    assert_eq!(events[2]["preview"], json!("review:a"));
    assert_eq!(events[3]["preview"], json!("reviewed a"));

    let status: Value = client
        .typed("workflow.status", json!({"run_id": run_id}))
        .await
        .unwrap();
    assert_eq!(status["run"]["state"], json!("completed"));
    assert_eq!(
        status["run"]["event_sequence"],
        json!(7),
        "a status read answers the last sequence the process published"
    );

    let marker = format!("<dim-workflow kind=\"report\" run=\"{run_id}\" status=\"completed\">");
    let reports: Vec<String> = input_blocks(&mut client, &session)
        .await
        .into_iter()
        .filter(|text| text.starts_with(&marker))
        .collect();
    assert_eq!(reports.len(), 1, "the run reports once: {reports:?}");
    assert!(
        reports[0].ends_with(&format!(
            "\nFull output is in the run archive; call workflow with action &quot;read&quot; and run_id {run_id} (add call_index for a stage, or use &quot;status&quot; to list stages).</dim-workflow>"
        )),
        "the report keeps its guidance as the last line: {}",
        reports[0]
    );
    assert!(reports[0].contains("review:a: completed"), "{}", reports[0]);
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_project_save_needs_a_workspace_and_enabling_guards_the_revision() {
    let home = home();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let _session = create_session(&mut client, home.path()).await;
    let script = script_with("local-check", "return { ok: true };");

    let saved: Value = client
        .typed(
            "workflow.save",
            json!({"source": "user", "name": "local-check", "script": script}),
        )
        .await
        .unwrap();
    assert!(
        saved["path"]
            .as_str()
            .unwrap()
            .ends_with("workflow/scripts/local-check.js"),
        "a user save needs no workspace: {saved}"
    );

    let error = client
        .rpc(
            "workflow.save",
            json!({"source": "project", "name": "local-check", "script": script}),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("cwd"), "{error}");

    let saved: Value = client
        .typed(
            "workflow.save",
            json!({"source": "project", "cwd": home.path(), "name": "local-check", "script": script}),
        )
        .await
        .unwrap();
    assert!(
        saved["path"]
            .as_str()
            .unwrap()
            .ends_with(".dimcode/workflows/local-check.js"),
        "{saved}"
    );

    let error = client
        .rpc(
            "workflow.enable",
            json!({"cwd": home.path(), "name": "local-check", "enabled": true, "expected_revision": 3}),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("conflict"), "{error}");

    let enabled: Value = client
        .typed(
            "workflow.enable",
            json!({"cwd": home.path(), "name": "local-check", "enabled": true, "expected_revision": 0}),
        )
        .await
        .unwrap();
    assert_eq!(enabled["enabled"], json!(true));
    assert_eq!(
        enabled["revision"],
        json!(1),
        "a missing enabled file is the empty configuration"
    );

    let broken = home.path().join("workflow/enabled.json");
    std::fs::write(&broken, b"not json").unwrap();
    let error = client
        .rpc(
            "workflow.enable",
            json!({"cwd": home.path(), "name": "local-check", "enabled": false}),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("invalid_data"), "{error}");
    assert_eq!(
        std::fs::read(&broken).unwrap(),
        b"not json",
        "a corrupt enabled file is refused, never replaced"
    );
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn colliding_management_writes_leave_exactly_one_change() {
    let home = home();
    let server = start(home.path()).await;
    let mut first = connect(&server).await;
    let mut second = connect(&server).await;

    for round in 0..8u64 {
        let name = format!("collide-{round}");
        let scripts = [
            script_with(&name, "return { owner: 1 };"),
            script_with(&name, "return { owner: 2 };"),
        ];
        let (one, two) = tokio::join!(
            first.rpc(
                "workflow.save",
                json!({"source": "project", "cwd": home.path(), "name": name, "script": scripts[0]}),
            ),
            second.rpc(
                "workflow.save",
                json!({"source": "project", "cwd": home.path(), "name": name, "script": scripts[1]}),
            ),
        );
        let results = [one, two];
        let winners: Vec<usize> = results
            .iter()
            .enumerate()
            .filter(|(_, result)| result.is_ok())
            .map(|(index, _)| index)
            .collect();
        assert_eq!(
            winners.len(),
            1,
            "round {round}: exactly one save of a missing name stores its script: {results:?}"
        );
        let stored =
            std::fs::read_to_string(home.path().join(format!(".dimcode/workflows/{name}.js")))
                .unwrap();
        assert_eq!(
            stored, scripts[winners[0]],
            "round {round}: the loser's save changed nothing"
        );
        let error = results[1 - winners[0]].as_ref().unwrap_err().to_string();
        assert!(
            error.contains("definition_exists"),
            "round {round}: {error}"
        );
    }

    let enabled = home.path().join("workflow/enabled.json");
    for round in 0..4u64 {
        let names = [format!("enable-a-{round}"), format!("enable-b-{round}")];
        for name in &names {
            first
                .rpc(
                    "workflow.save",
                    json!({"source": "project", "cwd": home.path(), "name": name,
                        "script": script_with(name, "return {};")}),
                )
                .await
                .unwrap();
        }
        let (one, two) = tokio::join!(
            first.rpc(
                "workflow.enable",
                json!({"cwd": home.path(), "name": names[0], "enabled": true, "expected_revision": round}),
            ),
            second.rpc(
                "workflow.enable",
                json!({"cwd": home.path(), "name": names[1], "enabled": true, "expected_revision": round}),
            ),
        );
        let results = [one, two];
        let winners: Vec<usize> = results
            .iter()
            .enumerate()
            .filter(|(_, result)| result.is_ok())
            .map(|(index, _)| index)
            .collect();
        assert_eq!(
            winners.len(),
            1,
            "round {round}: exactly one enable stores revision {}: {results:?}",
            round + 1
        );
        let error = results[1 - winners[0]].as_ref().unwrap_err().to_string();
        assert!(error.contains("conflict"), "round {round}: {error}");
        let config: Value =
            serde_json::from_str(&std::fs::read_to_string(&enabled).unwrap()).unwrap();
        assert_eq!(config["revision"], json!(round + 1), "round {round}");
        let listed = config["project"][home.path().to_str().unwrap()]
            .as_array()
            .unwrap();
        assert_eq!(
            listed.len() as u64,
            round + 1,
            "round {round}: the losing enable changed no name: {config}"
        );
    }
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stage_runs_under_the_policy_its_run_captured() {
    use dim_agent_types::{PermissionPolicy, PermissionPreset};

    let body = "const first = await workflow.stage({ prompt: \"review a\" });\n\
                const second = await workflow.stage({ prompt: \"review b\" });\n\
                return { first, second };";

    let tool_home = home();
    let model = script();
    model.hold("review a");
    let server = start_with(tool_home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, tool_home.path()).await;
    let mut input = serde_json::Map::new();
    input.insert("action".into(), json!("submit"));
    input.insert("script".into(), json!(script_with("review-changes", body)));
    model.push(vec![ToolCall {
        id: "call-1".into(),
        name: "workflow".into(),
        input,
    }]);
    client
        .rpc(
            "session.submit",
            json!({"sessionId": session, "branchId": "main", "text": "run the review workflow"}),
        )
        .await
        .unwrap();
    let run_id = wait_for_run(tool_home.path(), "tool").await;
    let status = wait_for(&mut client, &run_id, |status| {
        status["activities"]["items"][0]["state"] == json!("running")
    })
    .await;
    let stage_session = status["activities"]["items"][0]["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        stage_preset(&mut client, &stage_session).await,
        "full-access",
        "the stage keeps the policy the first launch captured"
    );
    model.release();
    let status = wait_for(&mut client, &run_id, |status| {
        status["run"]["state"] == json!("completed") || status["run"]["state"] == json!("failed")
    })
    .await;
    assert_eq!(status["run"]["state"], json!("completed"), "{status}");
    server.shutdown();

    let managed = home();
    let host_default = PermissionPolicy {
        preset: PermissionPreset::WorkspaceWrite,
        ..PermissionPolicy::default()
    };
    let model = script();
    model.hold("review a");
    let server = start_with_defaults(managed.path(), model.clone(), host_default).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, managed.path()).await;
    let submitted: Value = client
        .typed(
            "workflow.submit",
            json!({"script": script_with("review-changes", body), "cwd": managed.path()}),
        )
        .await
        .unwrap();
    let run_id = submitted["run_id"].as_str().unwrap().to_string();
    let status = wait_for(&mut client, &run_id, |status| {
        status["activities"]["items"][0]["state"] == json!("running")
    })
    .await;
    let stage_session = status["activities"]["items"][0]["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        stage_preset(&mut client, &stage_session).await,
        "workspace-write",
        "a management-started run runs under the host Session default it recorded"
    );
    client
        .rpc("session.close", json!({"sessionId": session}))
        .await
        .unwrap();
    model.release();
    let status = wait_for(&mut client, &run_id, |status| {
        status["run"]["state"] == json!("completed") || status["run"]["state"] == json!("failed")
    })
    .await;
    assert_eq!(status["run"]["state"], json!("completed"), "{status}");
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tool_run_stops_when_its_starting_session_closes_during_a_stage() {
    let tool_home = home();
    let model = script();
    model.hold("HELD-STAGE-ONE");
    let server = start_with(tool_home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, tool_home.path()).await;
    let mut input = serde_json::Map::new();
    input.insert("action".into(), json!("submit"));
    input.insert(
        "script".into(),
        json!(script_with(
            "review-changes",
            "return await workflow.stage({ prompt: \"HELD-STAGE-ONE\" });"
        )),
    );
    model.push(vec![ToolCall {
        id: "call-1".into(),
        name: "workflow".into(),
        input,
    }]);
    client
        .rpc(
            "session.submit",
            json!({"sessionId": session, "branchId": "main", "text": "run the review workflow"}),
        )
        .await
        .unwrap();
    let run_id = wait_for_run(tool_home.path(), "tool").await;
    wait_for(&mut client, &run_id, |status| {
        status["activities"]["items"][0]["state"] == json!("running")
    })
    .await;

    client
        .rpc("session.close", json!({"sessionId": session}))
        .await
        .unwrap();
    model.release();

    let status = wait_for(&mut client, &run_id, |status| {
        status["run"]["state"] == json!("stopped")
    })
    .await;
    assert_eq!(status["run"]["state"], json!("stopped"), "{status}");
    assert_eq!(status["run"]["report"]["state"], json!("none"));
    assert_eq!(status["run"]["result"], Value::Null);
    assert_eq!(
        status["activities"]["items"][0]["state"],
        json!("completed"),
        "the in-flight stage settles before the run stops"
    );
    server.shutdown();
}

async fn wait_for_run(home: &std::path::Path, started_by: &str) -> String {
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            if let Ok(entries) = std::fs::read_dir(home.join("workflow/runs")) {
                for entry in entries.flatten() {
                    let Ok(bytes) = std::fs::read(entry.path().join("run.json")) else {
                        continue;
                    };
                    let Ok(record) = serde_json::from_slice::<Value>(&bytes) else {
                        continue;
                    };
                    if record["started_by"] == json!(started_by) {
                        return entry.file_name().to_string_lossy().into_owned();
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the run archive holds the started run")
}

async fn stage_preset(client: &mut dim_client::Client, session: &str) -> String {
    let permission: Value = client
        .typed(
            "session.permission.get",
            json!({"sessionId": session, "branchId": "main"}),
        )
        .await
        .unwrap();
    permission["policy"]["preset"].as_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn startup_exposes_a_result_committed_before_the_terminal_record() {
    let home = home();
    let archive = RunArchive::new(home.path());
    let source = script_with("review-changes", "throw new Error(\"must not run\");");
    let run = RunRecord::new(
        "run-result",
        "review-changes",
        RunSource::Submit,
        StartedBy::Management,
        home.path().to_str().unwrap(),
        CallerRef {
            session_id: "management".into(),
            branch_id: "management".into(),
            call_id: "management".into(),
        },
        ScriptSnapshot::new(source_hash(source.as_bytes())),
    );
    archive.create_run(&run, &source, "{}").unwrap();
    archive
        .write_result(&ResultRecord::new("run-result", json!({"ok": true})).unwrap())
        .unwrap();

    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let status: Value = client
        .typed("workflow.status", json!({"run_id": "run-result"}))
        .await
        .unwrap();
    assert_eq!(status["run"]["state"], json!("completed"));
    assert_eq!(status["run"]["result"]["preview"], json!("{\"ok\":true}"));
    assert_eq!(
        status["activities"]["items"],
        json!([]),
        "startup recovery exposes the result without running the script"
    );
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_report_delivered_before_its_state_was_written_is_delivered_once() {
    let home = home();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path()).await;
    let submitted: Value = client
        .typed(
            "workflow.submit",
            json!({
                "script": script_with("review-changes", "return 1;"),
                "cwd": home.path(),
                "report_to": {"session_id": session, "branch_id": "main"},
            }),
        )
        .await
        .unwrap();
    let run_id = submitted["run_id"].as_str().unwrap().to_string();
    let reported = wait_for(&mut client, &run_id, |status| {
        status["run"]["report"]["state"] == json!("delivered")
    })
    .await;
    assert_eq!(reported["run"]["report"]["state"], json!("delivered"));
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let archive = RunArchive::new(home.path());
    let mut crashed = archive.read_run(&run_id).unwrap();
    crashed.report.state = ReportState::Pending;
    archive.write_run(&crashed).unwrap();

    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    wait_for(&mut client, &run_id, |status| {
        status["run"]["report"]["state"] == json!("delivered")
    })
    .await;
    let marker = format!("<dim-workflow kind=\"report\" run=\"{run_id}\"");
    let reports: Vec<String> = input_blocks(&mut client, &session)
        .await
        .into_iter()
        .filter(|text| text.starts_with(&marker))
        .collect();
    assert_eq!(
        reports.len(),
        1,
        "the submission id deduplicates the delivered report: {reports:?}"
    );
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_listing_reports_legacy_artifacts_without_reading_them() {
    let home = home();
    std::fs::create_dir_all(home.path().join("workflow")).unwrap();
    std::fs::write(home.path().join("workflow/runs.json"), "{}").unwrap();
    std::fs::write(home.path().join("workflow.json"), "{}").unwrap();
    let legacy = home.path().join(".dimcode/workflows");
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::write(legacy.join("review.yaml"), "name: review").unwrap();
    std::fs::write(legacy.join("kept.js"), "export const meta = {};").unwrap();

    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let listing: Value = client
        .typed("workflow.list", json!({"cwd": home.path()}))
        .await
        .unwrap();
    let ignored = listing["ignored"].as_array().unwrap();
    assert_eq!(ignored.len(), 3, "{listing}");
    assert_eq!(ignored[0]["kind"], json!("runs_file"));
    assert_eq!(
        ignored[0]["path"],
        json!(home.path().join("workflow/runs.json"))
    );
    assert_eq!(ignored[1]["kind"], json!("settings_file"));
    assert_eq!(ignored[2]["kind"], json!("project_scripts"));
    assert_eq!(ignored[2]["count"], json!(1));

    assert!(home.path().join("workflow/runs.json").is_file());
    assert!(legacy.join("review.yaml").is_file());
    let scripts = listing["scripts"].as_array().unwrap();
    assert_eq!(
        scripts.len(),
        1,
        "only kept.js is a saved script: {listing}"
    );
    assert_eq!(scripts[0]["name"], json!("kept"));
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn recent_runs_are_read_from_the_index_without_opening_run_records() {
    let home = home();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let archive = RunArchive::new(home.path());
    archive
        .write_index(&RunIndex {
            format: INDEX_FORMAT.into(),
            runs: vec![RunIndexEntry {
                run_id: "run-index-only".into(),
                name: "review-changes".into(),
                state: RunState::Completed,
                created_at: "2026-12-02T00:00:00.000Z".into(),
                ended_at: Some("2026-12-02T00:00:01.000Z".into()),
            }],
        })
        .unwrap();

    let recent: Value = client.typed("workflow.status", json!({})).await.unwrap();
    assert_eq!(recent["total"], json!(1));
    assert_eq!(recent["runs"][0]["run_id"], json!("run-index-only"));
    assert_eq!(recent["runs"][0]["state"], json!("completed"));
    assert!(
        !home.path().join("workflow/runs/run-index-only").exists(),
        "the read answered from the index alone"
    );
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_scoped_recent_read_returns_the_runs_that_report_to_it() {
    let home = home();
    let source = script_with("review-changes", "return { ok: true };");
    let archive = RunArchive::new(home.path());
    let mut run = RunRecord::new(
        "run-scoped",
        "review-changes",
        RunSource::User,
        StartedBy::Management,
        home.path().to_str().unwrap(),
        CallerRef {
            session_id: "management".into(),
            branch_id: "management".into(),
            call_id: "management".into(),
        },
        ScriptSnapshot::new(source_hash(source.as_bytes())),
    );
    run.state = RunState::Paused;
    run.report_to = Some(ReportTarget {
        session_id: "session-a".into(),
        branch_id: "main".into(),
    });
    archive.create_run(&run, &source, "{}").unwrap();
    archive.update_index(&run).unwrap();

    let server = start(home.path()).await;
    let mut client = connect(&server).await;

    let scoped: Value = client
        .typed("workflow.status", json!({"session_id": "session-a"}))
        .await
        .unwrap();
    assert_eq!(scoped["total"], json!(1));
    assert_eq!(scoped["runs"][0]["run_id"], json!("run-scoped"));
    assert!(
        scoped["runs"][0]["cwd"].is_string(),
        "the Session read opened the record: {scoped}"
    );

    let other: Value = client
        .typed("workflow.status", json!({"session_id": "session-b"}))
        .await
        .unwrap();
    assert_eq!(other["total"], json!(0), "another Session sees nothing");

    let all: Value = client.typed("workflow.status", json!({})).await.unwrap();
    assert_eq!(all["total"], json!(1));
    assert!(
        all["runs"][0]["cwd"].is_null(),
        "the unscoped read still answers from the index: {all}"
    );
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn startup_recovers_an_unfinished_run_as_paused() {
    let home = home();
    let source = script_with("review-changes", "return { ok: true };");
    let archive = RunArchive::new(home.path());
    let run = RunRecord::new(
        "run-recovered",
        "review-changes",
        RunSource::User,
        StartedBy::Management,
        home.path().to_str().unwrap(),
        CallerRef {
            session_id: "management".into(),
            branch_id: "management".into(),
            call_id: "management".into(),
        },
        ScriptSnapshot::new(source_hash(source.as_bytes())),
    );
    archive.create_run(&run, &source, "{}").unwrap();
    archive.update_index(&run).unwrap();

    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let _session = create_session(&mut client, home.path()).await;
    let status: Value = client
        .typed("workflow.status", json!({"run_id": "run-recovered"}))
        .await
        .unwrap();
    assert_eq!(status["run"]["state"], json!("paused"));
    assert_eq!(status["run"]["result"], Value::Null);
    assert_eq!(
        status["run"]["event_sequence"],
        json!(0),
        "a restarted process has announced nothing about this run"
    );
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_of_a_recovered_paused_run_announces_itself() {
    let home = home();
    let source = script_with("review-changes", "return { ok: true };");
    let first = start(home.path()).await;
    let mut client = connect(&first).await;
    let session = create_session(&mut client, home.path()).await;
    drop(client);
    first.shutdown();
    first.join().await.unwrap();

    let archive = RunArchive::new(home.path());
    let mut run = RunRecord::new(
        "run-recovered",
        "review-changes",
        RunSource::User,
        StartedBy::Management,
        home.path().to_str().unwrap(),
        CallerRef {
            session_id: "management".into(),
            branch_id: "management".into(),
            call_id: "management".into(),
        },
        ScriptSnapshot::new(source_hash(source.as_bytes())),
    );
    run.report_to = Some(ReportTarget {
        session_id: session.clone(),
        branch_id: "main".into(),
    });
    archive.create_run(&run, &source, "{}").unwrap();
    archive.update_index(&run).unwrap();

    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    client
        .rpc("session.attach", json!({"sessionId": session}))
        .await
        .unwrap();
    let stopped: Value = client
        .typed(
            "workflow.control",
            json!({"run_id": "run-recovered", "action": "stop"}),
        )
        .await
        .unwrap();
    assert_eq!(stopped["state"], json!("stopped"));

    let mut states = Vec::new();
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let Message::Notice { method, params } = client.next().await.unwrap() else {
                continue;
            };
            if method != "session.notice" || params["source"] != json!("workflow") {
                continue;
            }
            let event = params["data"].clone();
            if event["type"] != json!("run.changed") || event["run_id"] != json!("run-recovered") {
                continue;
            }
            states.push(event["state"].as_str().unwrap().to_string());
            if event["state"] == json!("stopped") {
                return;
            }
        }
    })
    .await
    .expect("the recovered run announces its stop");
    assert_eq!(states, ["stopping", "stopped"]);
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn status_exposes_derived_phases_metrics_and_paginates_recent_runs() {
    let home = home();
    let server = start(home.path()).await;
    let mut client = connect(&server).await;
    let _session = create_session(&mut client, home.path()).await;
    let script_source = r#"export const meta = {"schema":"dim.workflow/script/v1","name":"phased-review","description":"Phased","phases":[{"title":"Prepare"},{"title":"Unused"},{"title":"Review"}]};
const a = await workflow.stage({ prompt: "prepare", phase: "Prepare", label: "prepare:1" });
const b = await workflow.stage({ prompt: "review", phase: "Review", label: "review:1" });
return { a, b };"#;
    let first: Value = client
        .typed(
            "workflow.submit",
            json!({"script": script_source, "cwd": home.path()}),
        )
        .await
        .unwrap();
    let first_id = first["run_id"].as_str().unwrap().to_string();
    let status = wait_for(&mut client, &first_id, |status| {
        status["run"]["state"] == json!("completed")
    })
    .await;

    let phases = status["phases"].as_array().unwrap();
    assert_eq!(phases.len(), 2, "{status}");
    assert_eq!(phases[0]["title"], json!("Prepare"));
    assert_eq!(phases[0]["state"], json!("completed"));
    assert_eq!(phases[0]["total"], json!(1));
    assert_eq!(phases[0]["completed"], json!(1));
    assert_eq!(phases[1]["title"], json!("Review"));
    assert_eq!(phases[1]["state"], json!("completed"));

    assert_eq!(status["metrics"]["phase_count"], json!(2));
    assert_eq!(status["metrics"]["stage_count"], json!(2));
    assert_eq!(status["metrics"]["completed_stage_count"], json!(2));
    assert_eq!(status["metrics"]["failed_stage_count"], json!(0));
    assert_eq!(status["metrics"]["running_stage_count"], json!(0));
    assert_eq!(status["metrics"]["max_concurrent_stage_limit"], json!(8));
    assert!(status["metrics"]["duration_ms"].as_u64().is_some());

    let items = status["activities"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["output_bytes"], json!(4));
    assert_eq!(items[1]["output_bytes"], json!(4));

    let second_id = submit(&mut client, home.path(), "return { ok: true };").await;
    wait_for(&mut client, &second_id, |status| {
        status["run"]["state"] == json!("completed")
    })
    .await;

    let page1: Value = client
        .typed("workflow.status", json!({"limit": 1}))
        .await
        .unwrap();
    assert_eq!(page1["total"], json!(2));
    assert_eq!(page1["truncated"], json!(true));
    assert_eq!(page1["runs"].as_array().unwrap().len(), 1);
    let cursor = page1["next_cursor"].as_str().unwrap().to_string();

    let page2: Value = client
        .typed("workflow.status", json!({"limit": 1, "cursor": cursor}))
        .await
        .unwrap();
    assert_eq!(page2["total"], json!(2));
    assert_eq!(page2["truncated"], json!(false));
    assert!(page2["next_cursor"].is_null());
    assert_eq!(page2["runs"].as_array().unwrap().len(), 1);
    assert_ne!(page1["runs"][0]["run_id"], page2["runs"][0]["run_id"]);
    server.shutdown();
}
