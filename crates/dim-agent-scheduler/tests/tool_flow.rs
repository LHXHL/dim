//! The model's `loop` declaration, receipts, scope and permission rules through
//! the App Server. Operator RPCs independently observe both record owners.
use crate::support::*;
use dim_agent_capabilities::{defaults, history::HistoryRenderer};
use dim_agent_runtime::{
    AgentBuilder, AgentConfig, CollaborationRole, SessionConfig, SessionLines,
};
use dim_agent_types::{
    AgentEvent, EventKind, MessageContent, MessagePart, Role, ToolContent, ToolResult,
};
use dim_app_server::{ServerConfig, serve};
use dim_client::{Client, Message};
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

/// The sequence bounds the history read to this call, even when the branch
/// has inherited earlier tool results or the same script ID is used again.
async fn submit(
    client: &mut Client,
    model: &Script,
    session: &str,
    branch: &str,
    id: &str,
    input: Value,
) -> u64 {
    model.push(vec![call(id, input)]);
    client
        .rpc(
            "session.submit",
            json!({"sessionId":session,"branchId":branch,"text":id}),
        )
        .await
        .unwrap()["event"]["sequence"]
        .as_u64()
        .unwrap()
}

async fn result_after(
    client: &mut Client,
    session: &str,
    branch: &str,
    id: &str,
    after: u64,
) -> ToolResult {
    client
        .rpc(
            "session.idle",
            json!({"sessionId":session,"branchId":branch}),
        )
        .await
        .unwrap();
    let page: dim_client::wire::History = client
        .typed(
            "session.history",
            json!({"sessionId":session,"branchId":branch,"after":after,"limit":256}),
        )
        .await
        .unwrap();
    for raw in page.events {
        let event: AgentEvent = serde_json::from_value(raw).unwrap();
        if let EventKind::ToolResult(batch) = event.kind
            && let Some(call) = batch.results.into_iter().find(|call| call.call_id == id)
        {
            return call.result;
        }
    }
    panic!("missing terminal tool result for {id}")
}

async fn invoke(
    client: &mut Client,
    model: &Script,
    session: &str,
    branch: &str,
    id: &str,
    input: Value,
) -> ToolResult {
    let after = submit(client, model, session, branch, id, input).await;
    result_after(client, session, branch, id, after).await
}

fn text(result: &ToolResult) -> &str {
    let ToolContent::Text(text) = &result.content else {
        panic!("expected text: {result:?}")
    };
    text
}

fn receipt(result: &ToolResult) -> Value {
    assert_ne!(result.is_error, Some(true), "{result:?}");
    serde_json::from_str(text(result)).unwrap()
}

fn refused(result: &ToolResult) -> &str {
    assert_eq!(result.is_error, Some(true), "{result:?}");
    text(result)
}

fn start_input(persistent: bool, prompt: &str) -> Value {
    let mut input = json!({"action":"start","schedule":{"every_minutes":10},"prompt":prompt});
    if persistent {
        input["persist"] = json!(true);
    }
    input
}

async fn change_policy(
    client: &mut Client,
    session: &str,
    preset: &str,
    allows: &[&str],
    denies: &[&str],
) {
    let target = json!({"sessionId":session,"branchId":"main"});
    let current = client.rpc("session.permission.get", target).await.unwrap();
    client
        .rpc(
            "session.permission.update",
            json!({
                "sessionId":session, "branchId":"main", "expectedVersion":current["version"],
                "policy":{"preset":preset,"allowedTools":allows,"disallowedTools":denies}
            }),
        )
        .await
        .unwrap();
}

const GUIDE_ENTRY: &str = "a scheduled job's saved prompt, delivered when the job runs";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_declared_loop_saves_a_job_and_delivers_its_prompt() {
    let home = home();
    let model = Arc::new(Script::default());
    let server = start(home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    // Request both names to catch a host that still contributes the retired declaration.
    let session = create_session_with(&mut client, home.path(), &["loop", "schedule"], true).await;
    let prompt = "Summarize the day.";
    let created = invoke(
        &mut client,
        &model,
        &session,
        "main",
        "save-job",
        start_input(true, prompt),
    )
    .await;
    let row = &receipt(&created)["loop"];
    assert_eq!(row["kind"], "persistent");
    assert_eq!(row["prompt"], prompt);
    assert_eq!(row["prompt_truncated"], false);
    assert!(row["next_at"].is_string());
    let id = row["loop_id"].as_str().unwrap();
    {
        let requests = model.requests.lock().unwrap();
        let tools = requests[0].tools.as_ref().unwrap();
        assert!(!tools.iter().any(|tool| tool.name == "schedule"));
        let tool = tools.iter().find(|tool| tool.name == "loop").unwrap();
        assert_eq!(tool.risk.as_deref(), Some("persistent_configuration"));
        let schema = serde_json::to_value(&tool.input_schema).unwrap();
        let actions = schema["properties"]["action"]["enum"].as_array().unwrap();
        assert_eq!(actions.len(), 4);
        for action in ["start", "list", "update", "stop"] {
            assert!(actions.contains(&json!(action)));
        }
        for field in ["loop_id", "schedule", "persist", "prompt"] {
            assert!(schema["properties"].get(field).is_some(), "{schema}");
        }
        for form in ["at", "after_minutes", "every_minutes", "cron", "tz"] {
            assert!(
                schema["properties"]["schedule"]
                    .to_string()
                    .contains(&format!("\"{form}\"")),
                "{schema}"
            );
        }
        let delivered = requests
            .iter()
            .flat_map(|request| &request.messages)
            .any(|message| {
                let MessageContent::Parts(parts) = &message.content else {
                    return false;
                };
                parts.iter().any(|part| {
                    matches!(part,
                        MessagePart::ToolResult { tool_use_id, content, .. }
                            if tool_use_id == "save-job" && content == &created.content
                    )
                })
            });
        assert!(
            delivered,
            "the next model request carries the saved job receipt"
        );
    }
    let texts = model.texts();
    assert!(texts.contains(GUIDE_ENTRY));
    assert!(texts.contains("delivered when the loop is due"));
    let saved = &client.rpc("schedule.list", json!({})).await.unwrap()["jobs"][0];
    assert_eq!(saved["id"], id);
    assert_eq!(saved["prompt"], prompt);
    assert_eq!(saved["schedule"], json!({"every_minutes":10}));
    assert!(
        saved["name"]
            .as_str()
            .is_some_and(|name| !name.is_empty() && name.len() <= 256)
    );
    assert_eq!(
        saved["created_by"],
        json!({"tool":{"session_id":session,"branch_id":"main"}})
    );
    assert_eq!(
        saved["target"],
        json!({"kind":"session","session_id":session,"branch_id":"main","input_mode":"queue"})
    );
    assert!(saved["policy_cap"].is_null());
    assert!(saved["cwd"].is_null());

    let requested = client
        .rpc("schedule.run_now", json!({"job_id":id}))
        .await
        .unwrap();
    assert_eq!(requested["state"], "delivering");
    let run_id = requested["run_id"].as_str().unwrap();
    let run = settled(&mut client, id, run_id).await;
    assert_eq!(run["state"], "delivered");
    assert_eq!(run["session_id"], session);
    assert_eq!(run["branch_id"], "main");
    let marker = format!("<dim-scheduler kind=\"scheduled-run\" job=\"{id}\" run=\"{run_id}\">");
    wait_for(
        "the saved prompt and this run's marker in the delivered model turn",
        || {
            model.requests.lock().unwrap().iter().any(|request| {
                let mut marker_seen = false;
                for message in &request.messages {
                    if message.role != Role::User {
                        continue;
                    }
                    match &message.content {
                        MessageContent::Text(s) => {
                            if marker_seen && s == prompt {
                                return true;
                            }
                            marker_seen |= s.contains(&marker);
                        }
                        MessageContent::Parts(parts) => {
                            for part in parts {
                                if let MessagePart::Text { text, .. } = part {
                                    if marker_seen && text == prompt {
                                        return true;
                                    }
                                    marker_seen |= text.contains(&marker);
                                }
                            }
                        }
                    }
                }
                false
            })
        },
    )
    .await;
    let listed = invoke(
        &mut client,
        &model,
        &session,
        "main",
        "list-after-delivery",
        json!({"action":"list"}),
    )
    .await;
    let job = &receipt(&listed)["loops"][0];
    assert_eq!(job["loop_id"], id);
    assert_eq!(job["last_run"]["run_id"], run_id);
    assert_eq!(job["last_run"]["state"], "delivered");
    assert!(!serde_json::to_string(&listed).unwrap().contains(prompt));
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn model_changes_check_the_schedule_and_retain_unedited_job_fields() {
    let home = home();
    let model = Arc::new(Script::default());
    let server = start(home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path(), true).await;
    let created = invoke(
        &mut client,
        &model,
        &session,
        "main",
        "start-job",
        start_input(true, "Weekly report"),
    )
    .await;
    let id = &receipt(&created)["loop"]["loop_id"];
    let before = client.rpc("schedule.list", json!({})).await.unwrap()["jobs"][0].clone();
    for (schedule, expected) in [
        (json!({"cron":"0 9 * * 1-5"}), json!({"cron":"0 9 * * 1-5"})),
        (
            json!({"cron":"0 9 * * 1-5","tz":"Asia/Shanghai"}),
            json!({"cron":"0 9 * * 1-5","tz":"Asia/Shanghai"}),
        ),
        (
            json!({"at":"2030-01-01T15:00:00+08:00"}),
            json!({"at":"2030-01-01T07:00:00Z"}),
        ),
        (json!({"every_minutes":30}), json!({"every_minutes":30})),
    ] {
        let edited = invoke(
            &mut client,
            &model,
            &session,
            "main",
            "edit-schedule",
            json!({"action":"update","loop_id":id,"schedule":schedule}),
        )
        .await;
        assert_eq!(receipt(&edited)["loop"]["loop_id"], *id);
        let after = &client.rpc("schedule.list", json!({})).await.unwrap()["jobs"][0];
        assert_eq!(after["schedule"], expected);
        for field in ["prompt", "target", "created_by", "name", "enabled_at"] {
            assert_eq!(after[field], before[field], "{field}");
        }
    }
    let stored = stored_job_document(home.path());
    for (schedule, field) in [
        (json!("every day"), "schedule"),
        (json!({"every_minutes":30,"extra":true}), "schedule"),
        (
            json!({"every_minutes":30,"at":"2030-01-01T15:00:00Z"}),
            "schedule",
        ),
        (json!({"every_minutes":0}), "every_minutes"),
        (json!({"every_minutes":1.5}), "every_minutes"),
        (json!({"after_minutes":u64::MAX}), "after_minutes"),
        (json!({"at":"2000-01-01T00:00:00Z"}), "at"),
        (json!({"cron":"0 0 */30 * * *"}), "cron"),
        (json!({"cron":"0 9 * * 1-5","tz":"Asia/Shanghia"}), "tz"),
        (json!({"at":"2030-01-01T15:00:00"}), "at"),
    ] {
        for mut input in [
            json!({"action":"start","persist":true,"prompt":"Invalid"}),
            json!({"action":"update","loop_id":id}),
        ] {
            input["schedule"] = schedule.clone();
            let error = invoke(
                &mut client,
                &model,
                &session,
                "main",
                "invalid-persistent",
                input,
            )
            .await;
            let reason = refused(&error);
            assert!(reason.contains("schedule_invalid"), "{reason}");
            assert!(
                reason.lines().skip(1).any(|line| line.contains(field)),
                "{reason}"
            );
        }
    }
    let retarget = invoke(
        &mut client, &model, &session, "main", "retarget",
        json!({"action":"update","loop_id":id,"prompt":"Retarget","target":{"kind":"launch","cwd":home.path()}}),
    ).await;
    refused(&retarget);
    assert_eq!(stored_job_document(home.path()), stored);

    let past = json!({"at":"2000-01-01T00:00:00Z"});
    let too_late = json!({"after_minutes":7 * 24 * 60 + 1});
    let cron = json!({"cron":"0 9 * * 1-5"});
    for schedule in [
        json!({"after_minutes":0}),
        json!({"after_minutes":u64::MAX}),
        past,
        too_late.clone(),
        cron.clone(),
    ] {
        let invalid = invoke(
            &mut client,
            &model,
            &session,
            "main",
            "invalid-bounded",
            json!({"action":"start","prompt":"Keep checking","schedule":schedule}),
        )
        .await;
        let reason = refused(&invalid);
        assert!(reason.contains("loop_invalid"), "{reason}");
        if schedule == too_late || schedule == cron {
            assert!(reason.contains("persist"), "{reason}");
        }
    }
    assert_eq!(
        client
            .rpc(
                "session.loop.list",
                json!({"sessionId":session,"branchId":"main"})
            )
            .await
            .unwrap()["loops"],
        json!([])
    );
    // A readable Settings diagnostic belongs to the operator. The model may
    // encounter that same damaged document while starting a persistent job.
    let sentinel = "synthetic-stored-job-marker-2388";
    let mut damaged: Value = serde_json::from_str(&stored.1).unwrap();
    damaged["jobs"][0]["prompt"] = json!(sentinel);
    damaged["max_concurrent_runs"] = json!(0);
    let raw = serde_json::to_string_pretty(&damaged).unwrap();
    assert_eq!(
        rusqlite::Connection::open(home.path().join("dimcode.sqlite"))
            .unwrap()
            .execute(
                "UPDATE settings_documents SET document = ?1 WHERE source = 'user/schedule'",
                [&raw]
            )
            .unwrap(),
        1
    );
    let rejected = invoke(
        &mut client,
        &model,
        &session,
        "main",
        "damaged-settings",
        start_input(true, "Create a reminder."),
    )
    .await;
    assert_eq!(refused(&rejected), "loop: invalid_data");
    assert!(!serde_json::to_string(&rejected).unwrap().contains(sentinel));
    let diagnostic = client.rpc("schedule.list", json!({})).await.unwrap_err();
    assert_eq!(dim_client::app_error(&diagnostic), Some("invalid_data"));
    assert!(
        diagnostic.to_string().contains("max_concurrent_runs"),
        "{diagnostic}"
    );
    assert_eq!(stored_job_document(home.path()), (stored.0, raw));

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn old_allow_and_deny_rules_apply_to_each_owner_on_every_action() {
    let home = home();
    let model = Arc::new(Script::default());
    let server = start(home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    for (allow, deny, persistent) in [("schedule", "loop", true), ("loop", "schedule", false)] {
        let session = create_session(&mut client, home.path(), true).await;
        let seed = invoke(
            &mut client,
            &model,
            &session,
            "main",
            "seed-denied",
            start_input(!persistent, "hidden owner's prompt"),
        )
        .await;
        let hidden = receipt(&seed)["loop"]["loop_id"].clone();
        change_policy(&mut client, &session, "workspace-write", &[allow], &[deny]).await;
        let denied = invoke(
            &mut client,
            &model,
            &session,
            "main",
            "deny-start",
            start_input(!persistent, "should never be saved"),
        )
        .await;
        refused(&denied);
        let allowed = invoke(
            &mut client,
            &model,
            &session,
            "main",
            "allow-start",
            start_input(persistent, "visible owner's prompt"),
        )
        .await;
        let visible = receipt(&allowed)["loop"]["loop_id"].clone();
        let listed = invoke(
            &mut client,
            &model,
            &session,
            "main",
            "list-filtered",
            json!({"action":"list"}),
        )
        .await;
        let rows = receipt(&listed)["loops"].as_array().unwrap().clone();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["loop_id"], visible);
        let serialized = serde_json::to_string(&listed).unwrap();
        assert!(
            !serialized.contains(hidden.as_str().unwrap())
                && !serialized.contains("owner's prompt"),
            "{serialized}"
        );
        let preview = "新".repeat(1365);
        let edited_prompt = format!("{preview}界 user-only tail");
        for action in ["update", "stop"] {
            let mut input = json!({"action":action,"loop_id":hidden});
            if action == "update" {
                input["prompt"] = json!("edited");
            }
            refused(
                &invoke(
                    &mut client,
                    &model,
                    &session,
                    "main",
                    "deny-edit",
                    input.clone(),
                )
                .await,
            );
            // A model-supplied kind must never elevate the addressed record.
            input["persist"] = json!(persistent);
            refused(&invoke(&mut client, &model, &session, "main", "spoof-kind", input).await);
            let mut input = json!({"action":action,"loop_id":visible});
            if action == "update" {
                input["prompt"] = json!(edited_prompt);
            }
            let changed = invoke(&mut client, &model, &session, "main", "allow-edit", input).await;
            let row = &receipt(&changed)["loop"];
            assert_eq!(row["loop_id"], visible);
            assert_eq!(row["prompt"], preview);
            assert_eq!(row["prompt_truncated"], true);
            assert!(
                !serde_json::to_string(&changed)
                    .unwrap()
                    .contains("user-only tail")
            );
        }
        let stored = if persistent {
            client
                .rpc(
                    "session.loop.list",
                    json!({"sessionId":session,"branchId":"main"}),
                )
                .await
                .unwrap()["loops"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["loopId"] == hidden)
                .unwrap()
                .clone()
        } else {
            client.rpc("schedule.list", json!({})).await.unwrap()["jobs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|job| job["id"] == hidden)
                .unwrap()
                .clone()
        };
        assert_eq!(stored["prompt"], "hidden owner's prompt");
        if persistent {
            assert_eq!(stored["state"], "running");
        }
    }
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn branch_scope_limits_list_update_stop_and_retained_receipts() {
    let home = home();
    let model = Arc::new(Script::default());
    let server = start(home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    let session = create_session_with(&mut client, home.path(), &["loop", "branch"], true).await;
    let other = create_session(&mut client, home.path(), true).await;
    let at = server
        .agent()
        .unwrap()
        .get_session(&session)
        .unwrap()
        .sequence("main")
        .unwrap();
    let side = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":session,"parentBranchId":"main","at":at,"prompt":"Side branch."}),
        )
        .await
        .unwrap()["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    client
        .rpc("session.idle", json!({"sessionId":session,"branchId":side}))
        .await
        .unwrap();
    let prompt = format!("{}界 private tail", "x".repeat(4095));
    for persistent in [false, true] {
        let source = invoke(
            &mut client,
            &model,
            &session,
            &side,
            "side-start",
            start_input(persistent, &prompt),
        )
        .await;
        let row = &receipt(&source)["loop"];
        let id = row["loop_id"].clone();
        assert_eq!(
            row["kind"],
            if persistent { "persistent" } else { "bounded" }
        );
        assert_eq!(row["prompt"], "x".repeat(4095));
        assert_eq!(row["prompt_truncated"], true);
        assert!(
            !serde_json::to_string(&source)
                .unwrap()
                .contains("private tail")
        );
        let own = invoke(
            &mut client,
            &model,
            &session,
            &side,
            "side-list",
            json!({"action":"list"}),
        )
        .await;
        assert!(
            receipt(&own)["loops"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["loop_id"] == id)
        );
        assert!(!serde_json::to_string(&own).unwrap().contains("xxxxxxxx"));
        for (caller, branch) in [(&session, "main"), (&other, "main")] {
            let listed = invoke(
                &mut client,
                &model,
                caller,
                branch,
                "foreign-list",
                json!({"action":"list"}),
            )
            .await;
            assert!(receipt(&listed)["loops"].as_array().unwrap().is_empty());
            assert!(
                !serde_json::to_string(&listed)
                    .unwrap()
                    .contains(id.as_str().unwrap())
            );
            let edit = invoke(
                &mut client,
                &model,
                caller,
                branch,
                "foreign-update",
                json!({"action":"update","loop_id":id,"prompt":"replacement"}),
            )
            .await;
            refused(&edit);
            assert!(!serde_json::to_string(&edit).unwrap().contains("xxxxxxxx"));
        }
        let denied = invoke(
            &mut client,
            &model,
            &other,
            "main",
            "foreign-stop",
            json!({"action":"stop","loop_id":id}),
        )
        .await;
        refused(&denied);
        assert!(!serde_json::to_string(&denied).unwrap().contains("xxxxxxxx"));
        let sibling = invoke(
            &mut client,
            &model,
            &session,
            "main",
            "sibling-stop",
            json!({"action":"stop","loop_id":id}),
        )
        .await;
        let expected = json!({"loop":{
            "loop_id":id, "branch_id":side, "kind":if persistent {"persistent"} else {"bounded"},
            "state":"stopped", "next_at":null
        }});
        assert_eq!(receipt(&sibling), expected);
        assert_eq!(sibling.structured_content.as_ref(), expected.as_object());
    }
    let launch = client.rpc("schedule.save", json!({"job":{
        "name":"launch job", "prompt":"operator-only body", "schedule":{"at":"2030-01-01T15:00:00Z"},
        "target":{"kind":"launch","cwd":home.path()}
    }})).await.unwrap();
    let job = &launch["job"]["id"];
    for input in [
        json!({"action":"list"}),
        json!({"action":"update","loop_id":job,"prompt":"changed"}),
        json!({"action":"stop","loop_id":job}),
    ] {
        let result = invoke(
            &mut client,
            &model,
            &session,
            "main",
            "launch-scope",
            input.clone(),
        )
        .await;
        if input["action"] == "list" {
            assert!(receipt(&result)["loops"].as_array().unwrap().is_empty());
        } else {
            refused(&result);
        }
        assert!(
            !serde_json::to_string(&result)
                .unwrap()
                .contains("operator-only body")
        );
    }
    let operator = client.rpc("schedule.list", json!({})).await.unwrap();
    assert_eq!(operator["jobs"].as_array().unwrap().len(), 1);
    assert_eq!(operator["jobs"][0]["prompt"], "operator-only body");
    let accepted = client
        .rpc("schedule.run_now", json!({"job_id":job}))
        .await
        .unwrap();
    let run = settled(
        &mut client,
        job.as_str().unwrap(),
        accepted["run_id"].as_str().unwrap(),
    )
    .await;
    assert_eq!(run["state"], "delivered");
    assert_eq!(run["session_origin"], "launch");
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn approval_cannot_edit_a_job_after_management_retargets_it() {
    let home = home();
    let model = Arc::new(Script::default());
    let server = start(home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path(), true).await;
    let other = create_session(&mut client, home.path(), true).await;
    let created = invoke(
        &mut client,
        &model,
        &session,
        "main",
        "start",
        start_input(true, "original prompt"),
    )
    .await;
    let job = receipt(&created)["loop"]["loop_id"].clone();
    let detail = "A private failure reason from the original branch.";
    // Restore a prior failure with free text that belongs to the original target.
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    let at = clock(home.path())
        .now()
        .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    edit_runs(home.path(), |runs| {
        runs.push(json!({
            "run_id":"old-failure", "job_id":job, "submission_id":"scheduler:old-failure",
            "window":"manual", "state":"failed", "created_at":at, "ended_at":at,
            "session_id":session, "branch_id":"main", "detail":detail,
        }))
    });
    let server = start(home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    let before = invoke(
        &mut client,
        &model,
        &session,
        "main",
        "list-original",
        json!({"action":"list"}),
    )
    .await;
    assert_eq!(receipt(&before)["loops"][0]["last_run"]["detail"], detail);
    client
        .rpc("session.attach", json!({"sessionId":session}))
        .await
        .unwrap();
    change_policy(&mut client, &session, "workspace-write", &[], &[]).await;
    let after = submit(
        &mut client,
        &model,
        &session,
        "main",
        "pending-update",
        json!({"action":"update","loop_id":job,"prompt":"from old scope"}),
    )
    .await;
    let request = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Message::Notice { method, params } = client.next().await.unwrap()
                && method == "approval.request"
                && params["sessionId"] == session
            {
                assert_eq!(params["call"]["name"], "schedule");
                assert_eq!(
                    params["call"]["input"],
                    json!({
                        "action":"update", "loop_id":job, "session_id":session, "branch_id":"main"
                    })
                );
                break params["requestId"].clone();
            }
        }
    })
    .await
    .expect("approval for the stored persistent record");
    let retargeted = client
        .rpc(
            "schedule.save",
            json!({"job":{
                "id":job, "target":{"kind":"session","session_id":other,"branch_id":"main"},
                "prompt":"new owner private text"
            }}),
        )
        .await
        .unwrap();
    client
        .rpc(
            "approval.respond",
            json!({"sessionId":session,"branchId":"main","requestId":request,"decision":"allow"}),
        )
        .await
        .unwrap();
    let result = result_after(&mut client, &session, "main", "pending-update", after).await;
    refused(&result);
    assert!(
        !serde_json::to_string(&result)
            .unwrap()
            .contains("new owner private text")
    );
    let current = &client.rpc("schedule.list", json!({})).await.unwrap()["jobs"][0];
    for field in ["prompt", "target", "revision"] {
        assert_eq!(current[field], retargeted["job"][field]);
    }
    let after_move = invoke(
        &mut client,
        &model,
        &other,
        "main",
        "list-moved",
        json!({"action":"list"}),
    )
    .await;
    let row = &receipt(&after_move)["loops"][0];
    assert_eq!(row["loop_id"], job);
    assert_eq!(row["last_run"]["run_id"], "old-failure");
    assert!(row["last_run"].get("detail").is_none());
    assert!(!serde_json::to_string(&after_move).unwrap().contains(detail));
    let history = client
        .rpc("schedule.history", json!({"job_id":job}))
        .await
        .unwrap();
    assert_eq!(history["runs"][0]["detail"], detail);
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_ambiguous_saved_id_cannot_mutate_either_owner() {
    let home = home();
    let model = Arc::new(Script::default());
    let server = start(home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path(), true).await;
    let bounded = invoke(
        &mut client,
        &model,
        &session,
        "main",
        "bounded",
        start_input(false, "bounded original"),
    )
    .await;
    let id = receipt(&bounded)["loop"]["loop_id"].clone();
    let persistent = invoke(
        &mut client,
        &model,
        &session,
        "main",
        "persistent",
        start_input(true, "persistent original"),
    )
    .await;
    receipt(&persistent);
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    // Management allocates new IDs. Restore a valid older user configuration
    // that happens to name a job with the same ID as a bounded record.
    {
        let db = rusqlite::Connection::open(home.path().join("dimcode.sqlite")).unwrap();
        let document: String = db
            .query_row(
                "SELECT document FROM settings_documents WHERE source = 'user/schedule'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let mut document: Value = serde_json::from_str(&document).unwrap();
        document["jobs"][0]["id"] = id.clone();
        db.execute(
            "UPDATE settings_documents SET document = ?1 WHERE source = 'user/schedule'",
            [document.to_string()],
        )
        .unwrap();
    }
    let server = start(home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    for input in [
        json!({"action":"stop","loop_id":id}),
        json!({"action":"update","loop_id":id,"prompt":"overwrite"}),
    ] {
        refused(&invoke(&mut client, &model, &session, "main", "ambiguous", input).await);
    }
    let job = &client.rpc("schedule.list", json!({})).await.unwrap()["jobs"][0];
    assert_eq!(job["id"], id);
    assert_eq!(job["prompt"], "persistent original");
    let bounded = &client
        .rpc(
            "session.loop.list",
            json!({"sessionId":session,"branchId":"main"}),
        )
        .await
        .unwrap()["loops"][0];
    assert_eq!(bounded["loopId"], id);
    assert_eq!(bounded["prompt"], "bounded original");
    assert_eq!(bounded["state"], "running");
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stopping_a_disabled_legacy_tool_job_releases_its_slot() {
    let home = home();
    let model = Arc::new(Script::default());
    let server = start(home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path(), true).await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    let jobs = (0..16).map(|i| json!({
        "id":format!("seed-{i}"), "name":format!("seed {i}"), "schedule":{"at":"2030-01-01T00:00:00Z"},
        "prompt":"Seed.", "enabled":false, "revision":1, "created_by":{"tool":{"session_id":session,"branch_id":"main"}}
    })).collect::<Vec<_>>();
    rusqlite::Connection::open(home.path().join("dimcode.sqlite"))
        .unwrap()
        .execute(
            "UPDATE settings_documents SET document = ?1 WHERE source = 'user/schedule'",
            [json!({"jobs":jobs,"max_concurrent_runs":4}).to_string()],
        )
        .unwrap();
    let server = start(home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    let input = json!({"action":"start","schedule":{"after_minutes":3},"persist":true,"prompt":"One more."});
    let full = invoke(
        &mut client,
        &model,
        &session,
        "main",
        "pool-full",
        input.clone(),
    )
    .await;
    assert!(refused(&full).contains("16"));
    assert_eq!(
        client.rpc("schedule.list", json!({})).await.unwrap()["jobs"]
            .as_array()
            .unwrap()
            .len(),
        16
    );
    let stopped = invoke(
        &mut client,
        &model,
        &session,
        "main",
        "free-slot",
        json!({"action":"stop","loop_id":"seed-0"}),
    )
    .await;
    assert_eq!(receipt(&stopped)["loop"]["state"], "stopped");
    let clock = clock(home.path());
    let delay = SignedDuration::from_mins(3);
    let earliest_due = clock.now() + delay;
    let started = invoke(&mut client, &model, &session, "main", "one-shot", input).await;
    let latest_due = clock.now() + delay;
    let row = &receipt(&started)["loop"];
    let id = row["loop_id"].as_str().unwrap();
    let next: Timestamp = row["next_at"].as_str().unwrap().parse().unwrap();
    let listed = client.rpc("schedule.list", json!({})).await.unwrap();
    assert_eq!(listed["jobs"].as_array().unwrap().len(), 16);
    let job = listed["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|job| job["id"] == id)
        .unwrap();
    let at: Timestamp = job["schedule"]["at"].as_str().unwrap().parse().unwrap();
    assert!((earliest_due..=latest_due).contains(&at));
    assert_eq!(
        next,
        Timestamp::from_millisecond(at.as_millisecond()).unwrap()
    );
    clock.advance_to(at + SignedDuration::from_secs(1));
    step(home.path(), 2).await;
    let history = client
        .rpc("schedule.history", json!({"job_id":id}))
        .await
        .unwrap();
    let runs = history["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1);
    let run = settled(&mut client, id, runs[0]["run_id"].as_str().unwrap()).await;
    assert_eq!(run["state"], "delivered");
    assert_eq!(run["session_id"], session);
    assert_eq!(run["branch_id"], "main");
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_interactive_leaders_can_use_loop() {
    for (role, interactive) in [
        (CollaborationRole::Leader, false),
        (CollaborationRole::Member, true),
    ] {
        let home = home();
        let model = Arc::new(Script::default());
        let server = start_with(
            home.path(),
            model.clone(),
            SessionConfig {
                collaboration_role: role,
                ..Default::default()
            },
        )
        .await;
        let mut client = connect(&server).await;
        let session = create_session(&mut client, home.path(), interactive).await;
        for persist in [false, true] {
            let result = invoke(
                &mut client,
                &model,
                &session,
                "main",
                "refused-start",
                start_input(persist, "Restricted."),
            )
            .await;
            assert!(
                refused(&result).contains("interactive leader"),
                "{result:?}"
            );
        }
        assert_eq!(
            client.rpc("schedule.list", json!({})).await.unwrap()["jobs"],
            json!([])
        );
        drop(client);
        server.shutdown();
        server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_factory_description_replaces_the_loop_declaration() {
    let home = home();
    let model = Arc::new(Script::default());
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install(&mut builder);
    defaults::mock_hosts_with_model(&mut builder, HistoryRenderer::default(), model.clone());
    let candidate = "Candidate loop tool description.";
    dim_agent_scheduler::install_with(
        &mut builder,
        dim_agent_scheduler::SchedulerTexts {
            description: candidate.into(),
        },
    )
    .unwrap();
    let server = serve(
        builder,
        ServerConfig {
            database_path: Some(home.path().join("dimcode.sqlite")),
            product_home: Some(home.path().to_owned()),
            unix_path: Some(home.path().join("native.sock")),
            startup_timeout: Duration::from_secs(60),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path(), true).await;
    let result = invoke(
        &mut client,
        &model,
        &session,
        "main",
        "list",
        json!({"action":"list"}),
    )
    .await;
    assert_eq!(receipt(&result)["loops"], json!([]));
    let definition = model.requests.lock().unwrap()[0]
        .tools
        .as_ref()
        .unwrap()
        .iter()
        .find(|tool| tool.name == "loop")
        .unwrap()
        .clone();
    assert_eq!(definition.description, candidate);
    assert!(model.texts().contains(GUIDE_ENTRY));
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}
