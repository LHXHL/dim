use crate::support;
use dim_agent_runtime::SessionLines;
use dim_agent_scheduler::testing::retention;
use serde_json::{Value, json};
use std::sync::Arc;
use support::*;

async fn branch_events(client: &mut dim_client::Client, session_id: &str) -> Vec<Value> {
    branch_events_on(client, session_id, "main").await
}

async fn branch_events_on(
    client: &mut dim_client::Client,
    session_id: &str,
    branch_id: &str,
) -> Vec<Value> {
    let mut events = Vec::new();
    let mut after = 0;
    let mut through = None;
    loop {
        let mut params = json!({"sessionId": session_id, "branchId": branch_id, "after": after});
        if let Some(through) = through {
            params["through"] = json!(through);
        }
        let page: dim_client::wire::History =
            client.typed("session.history", params).await.unwrap();
        through = Some(page.through);
        let next = page.next(after, through).unwrap();
        events.extend(page.events);
        match next {
            Some(next) => after = next,
            None => break,
        }
    }
    events
}

async fn scheduled_inputs(client: &mut dim_client::Client, session_id: &str) -> Vec<Value> {
    branch_events(client, session_id)
        .await
        .into_iter()
        .filter(|event| {
            event["type"] == "input"
                && event["name"] == "message"
                && event["data"]["submission_id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("scheduler:"))
        })
        .collect()
}

const RUNTIME_CONTEXT: [&str; 2] = ["dim/environment/clients", "dim/settings/execution"];

async fn runtime_context_written(client: &mut dim_client::Client, session_id: &str) {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            let events = branch_events(client, session_id).await;
            let written = RUNTIME_CONTEXT.iter().all(|source| {
                let marker = format!("<dim-state source=\"{source}\"");
                events.iter().any(|event| {
                    event["type"] == "input"
                        && event["name"] == "message"
                        && event["data"]["blocks"].as_array().is_some_and(|blocks| {
                            blocks.iter().any(|block| {
                                block["text"]
                                    .as_str()
                                    .is_some_and(|text| text.starts_with(marker.as_str()))
                            })
                        })
                })
            });
            if written {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the branch writes its runtime context");
}

async fn save_session_job(
    client: &mut dim_client::Client,
    name: &str,
    session_id: &str,
    input_mode: Option<&str>,
    schedule: Value,
) -> String {
    let mut target = json!({"kind": "session", "session_id": session_id, "branch_id": "main"});
    if let Some(mode) = input_mode {
        target["input_mode"] = json!(mode);
    }
    let saved: Value = client
        .typed(
            "schedule.save",
            json!({"job": {"name": name, "schedule": schedule,
                "prompt": format!("Work on {name}."), "target": target}}),
        )
        .await
        .unwrap();
    saved["job"]["id"].as_str().unwrap().to_owned()
}

fn seeded_delivery(
    run_id: &str,
    job_id: &str,
    session_id: &str,
    submission_id: &str,
    attempts: Option<u32>,
) -> Value {
    let now = "2026-01-01T00:00:00.000Z";
    let mut record = json!({
        "run_id": run_id,
        "job_id": job_id,
        "window": "manual",
        "state": "delivering",
        "session_id": session_id,
        "branch_id": "main",
        "submission_id": submission_id,
        "created_at": now,
        "detail": "",
    });
    if let Some(attempts) = attempts {
        record["attempts"] = json!(attempts);
    }
    record
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_job_writes_one_input_to_its_branch_and_no_report() {
    let home = home();
    let model = Arc::new(Script::default());
    let server = start(home.path(), model.clone()).await;
    let mut client = support::connect(&server).await;
    let session = create_session(&mut client, home.path(), true).await;
    let other = create_session(&mut client, home.path(), true).await;

    let mut runs = Vec::new();
    for (name, mode) in [
        ("queued", None),
        ("steered", Some("steer")),
        ("appended", Some("append")),
    ] {
        let job_id = save_session_job(
            &mut client,
            name,
            &session,
            mode,
            json!({"at": "2030-01-01T00:00:00Z"}),
        )
        .await;
        let accepted: Value = client
            .typed("schedule.run_now", json!({"job_id": job_id}))
            .await
            .unwrap();
        assert_eq!(accepted["state"], "delivering", "{accepted}");
        let run = settled(&mut client, &job_id, accepted["run_id"].as_str().unwrap()).await;
        assert_eq!(run["state"], "delivered", "{run}");
        assert_eq!(run["session_id"], json!(session), "{run}");
        assert_eq!(run["branch_id"], "main", "{run}");
        assert_eq!(run["window"], "manual", "{run}");
        assert!(run["input_event_id"].is_string(), "{run}");
        assert!(run["session_origin"].is_null(), "{run}");
        assert!(run["policy"].is_null(), "{run}");
        assert!(run["report_to"].is_null(), "{run}");
        assert_eq!(run["detail"], "", "{run}");
        runs.push((job_id, run));
    }

    let inputs = scheduled_inputs(&mut client, &session).await;
    assert_eq!(inputs.len(), 3, "{inputs:?}");
    let modes: Vec<&str> = inputs
        .iter()
        .map(|input| input["data"]["mode"].as_str().unwrap())
        .collect();
    assert_eq!(modes, ["queue", "steer", "append"], "{inputs:?}");
    for (_, run) in &runs {
        let submission = run["submission_id"].as_str().unwrap();
        let matching: Vec<_> = inputs
            .iter()
            .filter(|input| input["data"]["submission_id"] == run["submission_id"])
            .collect();
        assert_eq!(matching.len(), 1, "one input for {submission}: {inputs:?}");
        assert_eq!(matching[0]["id"], run["input_event_id"], "{run}");
        assert!(
            matching[0]["data"]["blocks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|block| block["text"]
                    .as_str()
                    .is_some_and(|text| text.contains("dim-scheduler kind=\"scheduled-run\""))),
            "the marker is the first block: {matching:?}"
        );
    }
    assert!(
        !serde_json::to_string(&inputs)
            .unwrap()
            .contains("scheduler-report:"),
        "a session delivery sends no report"
    );
    let other_inputs = scheduled_inputs(&mut client, &other).await;
    assert!(
        other_inputs.is_empty(),
        "nothing is written to another Session: {other_inputs:?}"
    );
    wait_for("the saved prompt to reach the model", || {
        model.texts().contains("Work on queued.")
    })
    .await;

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restart_leaves_a_due_legacy_reminder_untouched() {
    let home = home();
    let model = Arc::new(Script::default());
    let server = start(home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    let session = create_session(&mut client, home.path(), true).await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let file = home.path().join("scheduler/wakeups.json");
    let due = clock(home.path())
        .now()
        .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    let legacy = json!({"version": 1, "wakeups": [{
        "wakeup_id": "pre-upgrade", "session_id": session, "branch_id": "main",
        "at": due, "created_at": due, "prompt": "Old reminder", "state": "scheduled"
    }]});
    let envelope = json!({"version": 1, "text": legacy.to_string()}).to_string();
    std::fs::write(&file, &envelope).unwrap();

    let server = start(home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    step(home.path(), 2).await;
    let events = branch_events(&mut client, &session).await;
    assert!(
        !events.iter().any(|event| {
            event["type"] == "input"
                && event["name"] == "message"
                && !event["data"]["user"].is_null()
        }),
        "a legacy reminder must not write an input: {events:?}"
    );
    assert_eq!(model.count(), 0, "a legacy reminder must not start a turn");
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), envelope.as_bytes());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pending_block_presence_distinguishes_a_delivery_without_changing_its_execution() {
    let home = home();
    let model = Arc::new(Script::default());
    model.hold("hold the current turn");
    let server = start(home.path(), model.clone()).await;
    let mut client = support::connect(&server).await;
    assert!(client.supports(&["session.input.pending.blockPresence"]));
    let session = create_session(&mut client, home.path(), true).await;
    runtime_context_written(&mut client, &session).await;
    client
        .rpc(
            "session.submit",
            json!({"sessionId": session, "branchId": "main", "text": "hold the current turn"}),
        )
        .await
        .unwrap();
    wait_for("the current turn to run", || model.count() == 1).await;
    let job = save_session_job(
        &mut client,
        "pending check",
        &session,
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;
    let run = client
        .rpc("schedule.run_now", json!({"job_id": job}))
        .await
        .unwrap();
    let run = settled(&mut client, &job, run["run_id"].as_str().unwrap()).await;
    let user = client
        .rpc(
            "session.submit",
            json!({"sessionId": session, "branchId": "main",
            "text": "<dim-scheduler kind=\"scheduled-run\">typed by the user</dim-scheduler>",
            "mode": "queue"}),
        )
        .await
        .unwrap();
    let legacy = client
        .rpc(
            "session.input.pending",
            json!({"sessionId": session, "branchId": "main"}),
        )
        .await
        .unwrap();
    let inputs = legacy["inputs"].as_array().unwrap();
    for input in inputs {
        assert!(input.get("hasRawBlocks").is_none(), "{input}");
        assert!(input.get("blocks").is_none(), "{input}");
    }
    let params = json!({"sessionId": session, "branchId": "main",
        "through": legacy["through"], "includeBlockPresence": true});
    let extended = client
        .rpc("session.input.pending", params.clone())
        .await
        .unwrap();
    let inputs: Vec<_> = extended["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|input| input["applied"] == false)
        .collect();
    assert_eq!(inputs.len(), 2, "{extended}");
    assert_eq!(inputs[0]["inputId"], run["input_event_id"]);
    assert_eq!(inputs[0]["hasRawBlocks"], true);
    assert_eq!(inputs[1]["inputId"], user["event"]["id"]);
    assert_eq!(inputs[1]["hasRawBlocks"], false);
    let mut without_presence = extended.clone();
    for input in without_presence["inputs"].as_array_mut().unwrap() {
        input.as_object_mut().unwrap().remove("hasRawBlocks");
    }
    assert_eq!(without_presence, legacy);
    drop(client);
    let mut client = support::connect(&server).await;
    assert_eq!(
        client
            .rpc("session.input.pending", params.clone())
            .await
            .unwrap(),
        extended
    );
    let stop = client
        .rpc(
            "session.stop",
            json!({"sessionId": session, "branchId": "main"}),
        )
        .await
        .unwrap();
    let stop_sequence = stop["sequence"].as_u64().unwrap();
    model.release();
    wait_for("all three inputs to reach the model", || model.count() >= 3).await;
    client
        .rpc(
            "session.idle",
            json!({"sessionId": session, "branchId": "main"}),
        )
        .await
        .unwrap();
    let events = branch_events(&mut client, &session).await;
    for id in [&run["input_event_id"], &user["event"]["id"]] {
        assert!(events.iter().any(|event| event["type"] == "input"
            && event["name"] == "consumed"
            && event["sequence"].as_u64().unwrap() > stop_sequence
            && &event["data"]["input_id"] == id));
    }
    assert_eq!(
        client.rpc("session.input.pending", params).await.unwrap(),
        extended
    );
    let empty = client
        .rpc(
            "session.input.pending",
            json!({"sessionId": session,
        "branchId": "main", "includeBlockPresence": true}),
        )
        .await
        .unwrap();
    assert_eq!(empty["inputs"], json!([]));
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_at_reminder_requires_approval_and_a_missed_window_writes_no_input() {
    let home = home();
    let model = Arc::new(Script::default());
    let server = start(home.path(), model.clone()).await;
    let mut client = connect(&server).await;
    let clock = clock(home.path());
    let at = clock.now() + jiff::SignedDuration::from_hours(3);
    let stamp = at.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    for preset in ["read-only", "workspace-write"] {
        let session = client
            .rpc(
                "session.create",
                json!({
                    "cwd": home.path(), "tools": ["schedule"], "interactive": true,
                    "permissionPolicy": {"preset": preset}
                }),
            )
            .await
            .unwrap()["sessionId"]
            .as_str()
            .unwrap()
            .to_owned();
        let request = json!({"action":"create", "job":{
            "name": "reminder", "schedule": {"at": stamp}, "prompt": "Check the build."
        }});
        client
            .rpc("session.attach", json!({"sessionId":session}))
            .await
            .unwrap();
        model.push(vec![call(preset, request)]);
        client.rpc("session.submit", json!({"sessionId": session, "branchId": "main", "text": "remind me in three hours"})).await.unwrap();
        if preset == "read-only" {
            wait_for("the read-only turn to receive the refusal", || {
                model.count() >= 2
            })
            .await;
            client
                .rpc(
                    "session.idle",
                    json!({"sessionId": session, "branchId": "main"}),
                )
                .await
                .unwrap();
            assert_eq!(
                client.rpc("schedule.list", json!({})).await.unwrap()["jobs"],
                json!([])
            );
            continue;
        }
        let approval = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                if let dim_client::Message::Notice { method, params } = client.next().await.unwrap()
                    && method == "approval.request"
                    && params["sessionId"] == session
                {
                    assert_eq!(params["call"]["name"], "schedule");
                    break params["requestId"].clone();
                }
            }
        })
        .await
        .expect("the schedule create call asks for approval");
        assert_eq!(
            client.rpc("schedule.list", json!({})).await.unwrap()["jobs"],
            json!([])
        );
        client.rpc("approval.respond", json!({"sessionId":session,"branchId":"main","requestId":approval,"decision":"allow"})).await.unwrap();
        client
            .rpc(
                "session.idle",
                json!({"sessionId": session, "branchId": "main"}),
            )
            .await
            .unwrap();
        let job = client.rpc("schedule.list", json!({})).await.unwrap()["jobs"][0].clone();
        assert_eq!(job["target"]["session_id"], session);
        assert_eq!(job["target"]["branch_id"], "main");
        clock.advance_to(at + jiff::SignedDuration::from_secs(60));
        step(home.path(), 2).await;
        let history = client
            .rpc("schedule.history", json!({"job_id":job["id"]}))
            .await
            .unwrap();
        assert_eq!(history["runs"][0]["state"], "missed", "{history}");
        assert_eq!(
            client.rpc("schedule.list", json!({})).await.unwrap()["jobs"][0]["enabled"],
            false
        );
        assert!(scheduled_inputs(&mut client, &session).await.is_empty());
    }
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_past_window_is_missed_and_a_gone_target_fails_and_disables() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let session = create_session(&mut client, home.path(), true).await;

    let late = save_session_job(
        &mut client,
        "late",
        &session,
        None,
        json!({"at": "2020-01-01T00:00:00Z"}),
    )
    .await;
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            let history: Value = client
                .typed("schedule.history", json!({"job_id": late}))
                .await
                .unwrap();
            if !history["runs"].as_array().unwrap().is_empty() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the past window is recorded");
    let history: Value = client
        .typed("schedule.history", json!({"job_id": late}))
        .await
        .unwrap();
    let run = &history["runs"][0];
    assert_eq!(run["state"], "missed", "{history}");
    assert_eq!(run["detail"], "missed", "{history}");
    assert_eq!(run["window"], "2020-01-01T00:00:00.000Z", "{history}");
    assert!(run["session_id"].is_null(), "{history}");
    assert!(
        scheduled_inputs(&mut client, &session).await.is_empty(),
        "a missed window writes no input"
    );

    let gone = save_session_job(
        &mut client,
        "gone",
        "no-such-session",
        None,
        json!({"every_minutes": 1}),
    )
    .await;
    let accepted: Value = client
        .typed("schedule.run_now", json!({"job_id": gone}))
        .await
        .unwrap();
    let run = settled(&mut client, &gone, accepted["run_id"].as_str().unwrap()).await;
    assert_eq!(run["state"], "failed", "{run}");
    assert_eq!(run["detail"], "session_closed", "{run}");
    let job = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            let listed: Value = client.typed("schedule.list", json!({})).await.unwrap();
            let job = listed["jobs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|job| job["id"] == gone.as_str())
                .unwrap()
                .clone();
            if job["enabled"] == json!(false) {
                return job;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the gone target disables the job");
    assert_eq!(job["enabled"], false, "{job}");
    assert_eq!(job["disabled_reason"]["code"], "session_closed", "{job}");
    assert!(job["disabled_reason"]["at"].is_string(), "{job}");

    clock(home.path()).advance(jiff::SignedDuration::from_secs(60));
    step(home.path(), 1).await;
    let history: Value = client
        .typed("schedule.history", json!({"job_id": gone}))
        .await
        .unwrap();
    assert_eq!(history["runs"].as_array().unwrap().len(), 1, "{history}");

    let renamed: Value = client
        .typed(
            "schedule.save",
            json!({"job": {"id": gone, "name": "gone again"}}),
        )
        .await
        .unwrap();
    assert!(renamed["job"]["disabled_reason"].is_null(), "{renamed}");

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_lost_reply_seam_passes_a_refusal_through() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let job = save_session_job(
        &mut client,
        "refused",
        "no-such-session",
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;
    support::holds(home.path()).lose_next_input_reply();
    let accepted: Value = client
        .typed("schedule.run_now", json!({"job_id": job}))
        .await
        .unwrap();
    let run = settled(&mut client, &job, accepted["run_id"].as_str().unwrap()).await;
    assert_eq!(run["state"], "failed", "{run}");
    assert_eq!(run["detail"], "session_closed", "{run}");
    assert!(
        run["attempts"].is_null(),
        "a refusal takes no lookup: {run}"
    );

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lookup_settles_a_delivering_delivery_at_any_attempt() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let session = create_session(&mut client, home.path(), true).await;
    let job_id = save_session_job(
        &mut client,
        "nightly",
        &session,
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;
    let accepted: Value = client
        .typed("schedule.run_now", json!({"job_id": job_id}))
        .await
        .unwrap();
    let delivered = settled(&mut client, &job_id, accepted["run_id"].as_str().unwrap()).await;
    assert_eq!(delivered["state"], "delivered", "{delivered}");
    let run_id = delivered["run_id"].as_str().unwrap().to_owned();
    let input_id = delivered["input_event_id"].as_str().unwrap().to_owned();
    let submission = delivered["submission_id"].as_str().unwrap().to_owned();

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    edit_runs(home.path(), |runs| {
        let run = runs
            .iter_mut()
            .find(|run| run["run_id"] == run_id.as_str())
            .unwrap();
        run["state"] = json!("delivering");
        run["attempts"] = json!(3);
        run.as_object_mut().unwrap().remove("ended_at");
        run.as_object_mut().unwrap().remove("input_event_id");
    });

    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let resumed = settled(&mut client, &job_id, &run_id).await;
    assert_eq!(resumed["state"], "delivered", "{resumed}");
    assert_eq!(resumed["input_event_id"], json!(input_id), "{resumed}");
    assert_eq!(resumed["attempts"], 4, "{resumed}");
    let inputs = scheduled_inputs(&mut client, &session).await;
    let matching: Vec<_> = inputs
        .iter()
        .filter(|input| input["data"]["submission_id"] == json!(submission))
        .collect();
    assert_eq!(matching.len(), 1, "no second input: {inputs:?}");

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_absent_attempts_field_reads_as_zero() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let session = create_session(&mut client, home.path(), true).await;
    let job_id = save_session_job(
        &mut client,
        "nightly",
        &session,
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;
    let accepted: Value = client
        .typed("schedule.run_now", json!({"job_id": job_id}))
        .await
        .unwrap();
    let delivered = settled(&mut client, &job_id, accepted["run_id"].as_str().unwrap()).await;
    let run_id = delivered["run_id"].as_str().unwrap().to_owned();
    let input_id = delivered["input_event_id"].as_str().unwrap().to_owned();

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    edit_runs(home.path(), |runs| {
        let run = runs
            .iter_mut()
            .find(|run| run["run_id"] == run_id.as_str())
            .unwrap();
        run["state"] = json!("delivering");
        run.as_object_mut().unwrap().remove("ended_at");
        run.as_object_mut().unwrap().remove("input_event_id");
        run.as_object_mut().unwrap().remove("attempts");
    });

    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let resumed = settled(&mut client, &job_id, &run_id).await;
    assert_eq!(resumed["state"], "delivered", "{resumed}");
    assert_eq!(resumed["input_event_id"], json!(input_id), "{resumed}");
    assert_eq!(resumed["attempts"], 1, "the first lookup is attempt one");

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unknown_keeps_the_delivery_unsettled_and_the_count_persists() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let session = create_session(&mut client, home.path(), true).await;
    let job_id = save_session_job(
        &mut client,
        "nightly",
        &session,
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;

    let run_id = "seed-unknown";
    let submission = format!("scheduler:{run_id}");
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    edit_runs(home.path(), |runs| {
        runs.push(seeded_delivery(
            run_id,
            &job_id,
            &session,
            &submission,
            None,
        ));
    });

    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let after_unknown = wait_attempts(home.path(), run_id, 1).await;
    assert_eq!(after_unknown["state"], "delivering", "{after_unknown}");
    assert_eq!(after_unknown["attempts"], 1, "{after_unknown}");
    assert!(
        scheduled_inputs(&mut client, &session).await.is_empty(),
        "the delivery wrote nothing"
    );
    client
        .rpc("plugin.disable", json!({"name": "Scheduler"}))
        .await
        .unwrap();
    let refused = client
        .rpc("daemon.shutdown", json!({"ifIdle": true}))
        .await
        .unwrap_err();
    assert_eq!(
        dim_client::app_error(&refused),
        Some("daemon_busy"),
        "{refused}"
    );
    client
        .rpc("plugin.enable", json!({"name": "Scheduler"}))
        .await
        .unwrap();
    wait_attempts(home.path(), run_id, 2).await;

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let client = support::connect(&server).await;
    let after_second = wait_attempts(home.path(), run_id, 3).await;
    assert_eq!(after_second["state"], "delivering", "{after_second}");
    assert_eq!(after_second["attempts"], 3, "{after_second}");

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reloading_after_publication_still_counts_against_the_bound() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let session = create_session(&mut client, home.path(), true).await;
    let job_id = save_session_job(
        &mut client,
        "reloading",
        &session,
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    edit_runs(home.path(), |runs| {
        runs.push(seeded_delivery(
            "seed-reloading",
            &job_id,
            &session,
            "scheduler:seed-reloading",
            Some(4),
        ));
    });

    let hold = Arc::new(dim_app_server::PublicationHold::default());
    let path = home.path().to_owned();
    let starting = {
        let hold = hold.clone();
        tokio::spawn(async move { start_held(&path, Arc::new(Script::default()), hold).await })
    };
    tokio::time::timeout(std::time::Duration::from_secs(30), hold.waiting.notified())
        .await
        .expect("the restarted host reaches publication");
    holds(home.path()).reloading_lookups(1);
    hold.release();
    let server = starting.await.unwrap();
    let mut client = support::connect(&server).await;
    let run = settled(&mut client, &job_id, "seed-reloading").await;
    assert_eq!(run["state"], "lost", "{run}");
    assert_eq!(run["detail"], "reloading", "{run}");
    assert_eq!(run["attempts"], 5, "{run}");
    assert!(
        scheduled_inputs(&mut client, &session).await.is_empty(),
        "the exhausted lookup wrote no duplicate input"
    );

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

async fn wait_attempts(home: &std::path::Path, run_id: &str, attempts: u32) -> Value {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            if let Some(run) = stored_runs(home)
                .into_iter()
                .find(|run| run["run_id"] == run_id)
                && run["attempts"] == json!(attempts)
            {
                return run;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the lookup pass persists the attempt")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_fifth_answer_settles_lost_and_an_exhausted_budget_needs_no_lookup() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let session = create_session(&mut client, home.path(), true).await;
    let fifth = save_session_job(
        &mut client,
        "fifth",
        &session,
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;
    let exhausted = save_session_job(
        &mut client,
        "exhausted",
        &session,
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    edit_runs(home.path(), |runs| {
        runs.push(seeded_delivery(
            "seed-fifth",
            &fifth,
            &session,
            "scheduler:seed-fifth",
            Some(4),
        ));
        runs.push(seeded_delivery(
            "seed-exhausted",
            &exhausted,
            &session,
            "scheduler:seed-exhausted",
            Some(5),
        ));
    });

    let retention_before = signals(home.path()).retention();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let run = settled(&mut client, &fifth, "seed-fifth").await;
    assert_eq!(run["state"], "lost", "{run}");
    assert_eq!(run["detail"], "unknown", "{run}");
    assert_eq!(run["attempts"], 5, "{run}");

    let run = settled(&mut client, &exhausted, "seed-exhausted").await;
    assert_eq!(run["state"], "lost", "{run}");
    assert_eq!(run["detail"], "lookup_budget_exhausted", "{run}");
    assert_eq!(run["attempts"], 5, "{run}");
    assert!(
        scheduled_inputs(&mut client, &session).await.is_empty(),
        "no window wrote an input"
    );

    let mut passes = signals(home.path()).retention();
    while passes < retention_before + 3 {
        retention(home.path(), passes).await;
        passes = signals(home.path()).retention();
    }

    client
        .rpc(
            "session.idle",
            json!({"sessionId": session, "branchId": "main"}),
        )
        .await
        .unwrap();
    wait_for_process_holds_to_clear(&server).await;
    client
        .rpc("daemon.shutdown", json!({"ifIdle": true}))
        .await
        .unwrap();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn startup_holds_recovery_until_the_host_publishes_the_process() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let session = create_session(&mut client, home.path(), true).await;
    let fourth = save_session_job(
        &mut client,
        "held-fourth",
        &session,
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;
    let exhausted = save_session_job(
        &mut client,
        "held-exhausted",
        &session,
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    edit_runs(home.path(), |runs| {
        runs.push(seeded_delivery(
            "held-fourth",
            &fourth,
            &session,
            "scheduler:held-fourth",
            Some(4),
        ));
        runs.push(seeded_delivery(
            "held-exhausted",
            &exhausted,
            &session,
            "scheduler:held-exhausted",
            Some(5),
        ));
    });
    let stored = stored_runs(home.path());

    let waits = startup_waits(home.path());
    let hold = Arc::new(dim_app_server::PublicationHold::default());
    let path = home.path().to_owned();
    let starting = {
        let hold = hold.clone();
        tokio::spawn(async move { start_held(&path, Arc::new(Script::default()), hold).await })
    };
    tokio::time::timeout(std::time::Duration::from_secs(30), hold.waiting.notified())
        .await
        .expect("the host reaches publication");
    startup_waiting(home.path(), waits).await;
    assert_eq!(
        stored_runs(home.path()),
        stored,
        "no lookup runs before publication"
    );
    hold.release();
    let server = starting.await.unwrap();
    let mut client = support::connect(&server).await;

    let run = settled(&mut client, &fourth, "held-fourth").await;
    assert_eq!(run["state"], "lost", "{run}");
    assert_eq!(run["detail"], "unknown", "{run}");
    assert_eq!(run["attempts"], 5, "one lookup after publication: {run}");
    let run = settled(&mut client, &exhausted, "held-exhausted").await;
    assert_eq!(run["state"], "lost", "{run}");
    assert_eq!(run["detail"], "lookup_budget_exhausted", "{run}");
    assert_eq!(run["attempts"], 5, "{run}");
    assert!(
        scheduled_inputs(&mut client, &session).await.is_empty(),
        "recovery wrote no input"
    );

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn host_shutdown_during_the_publication_wait_leaves_the_record_for_the_next_start() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let session = create_session(&mut client, home.path(), true).await;
    let job = save_session_job(
        &mut client,
        "cancelled-start",
        &session,
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    edit_runs(home.path(), |runs| {
        runs.push(seeded_delivery(
            "cancelled-start",
            &job,
            &session,
            "scheduler:cancelled-start",
            Some(4),
        ));
    });
    let stored = stored_runs(home.path());

    let waits = startup_waits(home.path());
    let hold = Arc::new(dim_app_server::PublicationHold::default());
    let shutdown = hold.shutdown.clone();
    let path = home.path().to_owned();
    let starting = {
        let hold = hold.clone();
        tokio::spawn(async move { start_held(&path, Arc::new(Script::default()), hold).await })
    };
    tokio::time::timeout(std::time::Duration::from_secs(30), hold.waiting.notified())
        .await
        .expect("the host reaches publication");
    startup_waiting(home.path(), waits).await;
    assert_eq!(stored_runs(home.path()), stored, "the wait spends nothing");
    shutdown.cancel();
    let server = starting.await.unwrap();
    server.join().await.unwrap();
    assert_eq!(
        stored_runs(home.path()),
        stored,
        "cancelled startup spends no attempt"
    );

    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let run = settled(&mut client, &job, "cancelled-start").await;
    assert_eq!(run["state"], "lost", "{run}");
    assert_eq!(run["detail"], "unknown", "{run}");
    assert_eq!(run["attempts"], 5, "{run}");

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unsettled_delivery_skips_later_windows_and_run_now_records_its_own() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let session = create_session(&mut client, home.path(), true).await;
    let job_id = save_session_job(
        &mut client,
        "inbox",
        &session,
        None,
        json!({"every_minutes": 1}),
    )
    .await;

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    edit_runs(home.path(), |runs| {
        runs.push(seeded_delivery(
            "seed-open",
            &job_id,
            &session,
            "scheduler:seed-open",
            None,
        ));
    });

    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let open = wait_attempts(home.path(), "seed-open", 1).await;
    assert_eq!(open["state"], "delivering", "{open}");

    let mut skipped = Vec::new();
    for _ in 0..2 {
        let run: Value = client
            .typed("schedule.run_now", json!({"job_id": job_id}))
            .await
            .unwrap();
        assert_eq!(run["state"], "missed", "{run}");
        assert_eq!(run["detail"], "previous_delivery_unsettled", "{run}");
        assert_ne!(
            run["run_id"], "seed-open",
            "run_now records its own delivery"
        );
        skipped.push(run);
    }
    assert_ne!(skipped[0]["run_id"], skipped[1]["run_id"], "{skipped:?}");
    let open = wait_attempts(home.path(), "seed-open", 1).await;
    assert_eq!(
        open["state"], "delivering",
        "the seed stays unsettled: {open}"
    );
    assert!(
        scheduled_inputs(&mut client, &session).await.is_empty(),
        "a skipped window writes no input"
    );

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retention_keeps_an_unsettled_delivery_and_the_newest_hundred_terminal_ones() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let session = create_session(&mut client, home.path(), true).await;
    let job_id = save_session_job(
        &mut client,
        "nightly",
        &session,
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    edit_runs(home.path(), |runs| {
        for index in 0..102 {
            let run_id = format!("old-{index:03}");
            let at = format!("2026-01-01T00:{:02}:{:02}.000Z", index / 60, index % 60);
            runs.push(json!({
                "run_id": run_id,
                "job_id": job_id,
                "window": "manual",
                "state": "delivered",
                "session_id": session,
                "branch_id": "main",
                "input_event_id": format!("input-{index}"),
                "submission_id": format!("scheduler:old-{index:03}"),
                "created_at": at,
                "ended_at": at,
                "detail": "",
            }));
        }
        runs.push(seeded_delivery(
            "seed-open",
            &job_id,
            &session,
            "scheduler:seed-open",
            None,
        ));
    });

    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    wait_attempts(home.path(), "seed-open", 1).await;
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            let stored = stored_runs(home.path());
            if stored
                .iter()
                .filter(|run| run["job_id"] == job_id.as_str())
                .count()
                == 101
            {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("retention leaves the newest hundred terminal deliveries and the unsettled one");
    let history: Value = client
        .typed("schedule.history", json!({"job_id": job_id, "limit": 50}))
        .await
        .unwrap();
    assert_eq!(history["runs"].as_array().unwrap().len(), 50, "{history}");
    let stored = stored_runs(home.path());
    assert!(
        stored.iter().any(|run| run["run_id"] == json!("seed-open")),
        "the delivering record is kept: {stored:?}"
    );
    let terminal = stored
        .iter()
        .filter(|run| run["job_id"] == job_id.as_str() && run["state"] == json!("delivered"))
        .count();
    assert_eq!(terminal, 100, "the newest hundred terminal deliveries stay");

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_jobs_map_to_their_targets_and_keep_their_bytes() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let first = create_session(&mut client, home.path(), true).await;
    let second = create_session(&mut client, home.path(), true).await;
    save_session_job(
        &mut client,
        "seed",
        &first,
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let policy_cap = json!({"preset": "read-only", "allowedTools": [], "disallowedTools": []});
    let job = |id: &str, created_by: Value, mode: &str, session: Option<&str>| {
        let mut job = json!({
            "id": id,
            "name": id,
            "schedule": {"at": "2030-01-01T00:00:00Z"},
            "prompt": format!("Work on {id}."),
            "cwd": home.path(),
            "mode": mode,
            "enabled": true,
            "enabled_at": "2026-01-01T00:00:00.000Z",
            "max_run_minutes": 60,
            "revision": 1,
            "created_by": created_by,
            "policy_cap": policy_cap.clone(),
        });
        if let Some(session) = session {
            job["session_id"] = json!(session);
        }
        job
    };
    let legacy = json!({"max_concurrent_runs": 4, "jobs": [
        job("tool-create", json!({"tool": {"session_id": first, "branch_id": "main"}}), "create", None),
        job("tool-reuse", json!({"tool": {"session_id": first, "branch_id": "main"}}), "reuse", None),
        job("user-create", json!("user"), "create", None),
        job("user-reuse", json!("user"), "reuse", Some(&second)),
        job("user-reuse-none", json!("user"), "reuse", None),
    ]});
    rusqlite::Connection::open(home.path().join("dimcode.sqlite"))
        .unwrap()
        .execute(
            "UPDATE settings_documents SET document = ?1 WHERE source = 'user/schedule'",
            [legacy.to_string()],
        )
        .unwrap();

    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let listed: Value = client.typed("schedule.list", json!({})).await.unwrap();
    let target = |id: &str| {
        listed["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|job| job["id"] == id)
            .unwrap()["target"]
            .clone()
    };
    assert_eq!(
        target("tool-create"),
        json!({"kind": "session", "session_id": first, "branch_id": "main",
            "input_mode": "queue"}),
        "{listed}"
    );
    assert_eq!(target("tool-reuse"), target("tool-create"), "{listed}");
    assert_eq!(target("user-create")["kind"], "launch", "{listed}");
    assert_eq!(
        target("user-reuse"),
        json!({"kind": "session", "session_id": second, "branch_id": "main",
            "input_mode": "queue"}),
        "{listed}"
    );
    assert_eq!(target("user-reuse-none")["kind"], "launch", "{listed}");

    for (id, session) in [("tool-create", &first), ("user-reuse", &second)] {
        let job_id = listed["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|job| job["id"] == id)
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let accepted: Value = client
            .typed("schedule.run_now", json!({"job_id": job_id}))
            .await
            .unwrap();
        let run = settled(&mut client, &job_id, accepted["run_id"].as_str().unwrap()).await;
        assert_eq!(run["state"], "delivered", "{id}: {run}");
        assert_eq!(run["session_id"], json!(session), "{id}: {run}");
        assert_eq!(run["branch_id"], "main", "{id}: {run}");
        let inputs = scheduled_inputs(&mut client, session).await;
        assert!(
            inputs
                .iter()
                .any(|input| input["data"]["submission_id"] == run["submission_id"]),
            "{id}: the delivery wrote its branch: {inputs:?}"
        );
    }
    let launch_id = listed["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|job| job["id"] == "user-create")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let accepted: Value = client
        .typed("schedule.run_now", json!({"job_id": launch_id}))
        .await
        .unwrap();
    let run = settled(
        &mut client,
        &launch_id,
        accepted["run_id"].as_str().unwrap(),
    )
    .await;
    assert_eq!(run["state"], "delivered", "{run}");
    assert_eq!(run["session_origin"], "launch", "{run}");

    let tool_id = listed["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|job| job["id"] == "tool-create")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    client
        .typed::<Value>(
            "schedule.save",
            json!({"job": {"id": tool_id, "name": "tool-create renamed"}}),
        )
        .await
        .unwrap();
    let document: String = rusqlite::Connection::open(home.path().join("dimcode.sqlite"))
        .unwrap()
        .query_row(
            "SELECT document FROM settings_documents WHERE source = 'user/schedule'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let document: Value = serde_json::from_str(&document).unwrap();
    let stored = document["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|job| job["id"] == tool_id.as_str())
        .unwrap();
    assert_eq!(stored["name"], "tool-create renamed", "{stored}");
    assert!(stored.get("target").is_none(), "{stored}");
    assert_eq!(stored["mode"], "create", "{stored}");
    assert_eq!(stored["cwd"], json!(home.path()), "{stored}");
    assert_eq!(stored["policy_cap"], policy_cap, "{stored}");

    let reused_job = listed["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|job| job["id"] == "user-reuse")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let before = signals(home.path()).retention();
    client
        .typed::<Value>("schedule.delete", json!({"job_id": reused_job}))
        .await
        .unwrap();
    retention(home.path(), before).await;
    let catalog = client
        .rpc(
            "session.catalog",
            json!({"withInternal": true, "limit": 100}),
        )
        .await
        .unwrap();
    assert!(
        catalog.to_string().contains(&second),
        "a Session the job only reused survives: {catalog}"
    );
    let launched = run["session_id"].as_str().unwrap().to_owned();
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    edit_runs(home.path(), |runs| {
        let run = runs
            .iter_mut()
            .find(|run| run["session_id"] == json!(launched))
            .unwrap();
        run["deadline_at"] = json!("2020-01-01T00:00:00.000Z");
    });
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let before = signals(home.path()).retention();
    client
        .typed::<Value>("schedule.delete", json!({"job_id": launch_id}))
        .await
        .unwrap();
    retention(home.path(), before).await;
    let catalog = client
        .rpc(
            "session.catalog",
            json!({"withInternal": true, "limit": 100}),
        )
        .await
        .unwrap();
    assert!(
        !catalog.to_string().contains(&launched),
        "a launched Session goes with its job: {catalog}"
    );

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

fn legacy_delivery_record(run_id: &str, job_id: &str, state: &str) -> Value {
    let at = "2026-01-01T00:00:00.000Z";
    let mut record = json!({
        "run_id": run_id,
        "job_id": job_id,
        "window": at,
        "state": state,
        "submission_id": format!("scheduler:{run_id}"),
        "created_at": at,
        "detail": "legacy",
    });
    if matches!(
        state,
        "skipped" | "completed" | "cancelled" | "timed_out" | "lost"
    ) {
        record["ended_at"] = json!(at);
    }
    if state != "skipped" {
        record["deadline_at"] = json!(at);
    }
    if matches!(
        state,
        "submitted" | "running" | "completed" | "cancelled" | "timed_out"
    ) {
        record["session_id"] = json!("legacy-session");
        record["session_origin"] = json!("reuse");
        record["policy"] =
            json!({"preset": "read-only", "allowedTools": [], "disallowedTools": []});
        record["input_event_id"] = json!(format!("{run_id}-input"));
    }
    record
}

const LEGACY_STATES: [&str; 8] = [
    "skipped",
    "submitted",
    "running",
    "completed",
    "cancelled",
    "timed_out",
    "lost",
    "launching",
];

fn runs_text(home: &std::path::Path) -> String {
    let envelope: Value =
        serde_json::from_slice(&std::fs::read(home.join("scheduler/runs.json")).unwrap()).unwrap();
    envelope["text"].as_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_deliveries_load_show_in_history_and_keep_their_bytes() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let job_id = save_session_job(
        &mut client,
        "legacy-deliveries",
        "00000000-0000-7000-8000-000000000001",
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;

    edit_runs(home.path(), |runs| {
        for state in LEGACY_STATES {
            runs.push(legacy_delivery_record(
                &format!("legacy-{state}"),
                &job_id,
                state,
            ));
        }
    });
    let seeded = runs_text(home.path());

    let history: Value = client
        .typed::<Value>("schedule.history", json!({"job_id": job_id, "limit": 50}))
        .await
        .unwrap();
    let shown = history["runs"].as_array().unwrap();
    for state in LEGACY_STATES {
        let run_id = format!("legacy-{state}");
        assert!(
            shown
                .iter()
                .any(|run| run["run_id"] == run_id.as_str() && run["state"] == state),
            "{state} is shown: {history}"
        );
    }
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(
        seeded,
        runs_text(home.path()),
        "the records keep their bytes"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_non_terminal_deliveries_survive_retention_as_written() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let job_id = save_session_job(
        &mut client,
        "legacy-retention",
        "00000000-0000-7000-8000-000000000002",
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;
    let dummy = save_session_job(
        &mut client,
        "legacy-retention-dummy",
        "00000000-0000-7000-8000-000000000003",
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;

    edit_runs(home.path(), |runs| {
        for state in LEGACY_STATES {
            runs.push(legacy_delivery_record(
                &format!("legacy-{state}"),
                &job_id,
                state,
            ));
        }
        for index in 0..100 {
            let ended = format!("2026-03-01T00:{:02}:{:02}.000Z", index / 60, index % 60);
            runs.push(json!({
                "run_id": format!("delivered-{index}"),
                "job_id": job_id,
                "window": "manual",
                "state": "delivered",
                "session_id": "legacy-session",
                "branch_id": "main",
                "input_event_id": format!("delivered-{index}-input"),
                "submission_id": format!("scheduler:delivered-{index}"),
                "created_at": ended,
                "ended_at": ended,
                "detail": "",
            }));
        }
    });

    client
        .typed::<Value>("schedule.delete", json!({"job_id": dummy}))
        .await
        .unwrap();
    wait_for("the retention pass", || {
        !stored_runs(home.path()).iter().any(|run| {
            matches!(
                run["state"].as_str(),
                Some("skipped" | "completed" | "cancelled" | "timed_out" | "lost")
            )
        })
    })
    .await;
    let runs = stored_runs(home.path());
    assert_eq!(
        runs.iter()
            .filter(|run| run["state"] == "delivered")
            .count(),
        100,
        "the newest hundred terminal deliveries are kept"
    );
    for state in ["submitted", "running", "launching"] {
        let run_id = format!("legacy-{state}");
        let run = runs
            .iter()
            .find(|run| run["run_id"] == run_id.as_str())
            .unwrap_or_else(|| panic!("{state} is never pruned: {runs:?}"));
        assert_eq!(
            run,
            &legacy_delivery_record(&run_id, &job_id, state),
            "{state} is retained as written"
        );
    }
    assert_eq!(runs.len(), 103, "{runs:?}");
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    client
        .rpc("plugin.disable", json!({"name": "Scheduler"}))
        .await
        .unwrap();
    wait_for_process_holds_to_clear(&server).await;
    client
        .rpc("daemon.shutdown", json!({"ifIdle": true}))
        .await
        .unwrap();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_explicit_target_ignores_the_legacy_top_level_fields() {
    use dim_agent_runtime::SessionConfig;
    use dim_agent_types::{PermissionPolicy, PermissionPreset};

    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let seed = create_session(&mut client, home.path(), true).await;
    save_session_job(
        &mut client,
        "seed",
        &seed,
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let policy_cap = json!({"preset": "full-access", "allowedTools": [], "disallowedTools": []});
    let job = |id: &str, agent: Option<&str>| {
        let mut job = json!({
            "id": id,
            "name": id,
            "schedule": {"at": "2030-01-01T00:00:00Z"},
            "prompt": format!("Work on {id}."),
            "cwd": home.path(),
            "mode": "create",
            "policy": "full-access",
            "enabled": true,
            "enabled_at": "2026-01-01T00:00:00.000Z",
            "max_run_minutes": 60,
            "revision": 1,
            "created_by": "user",
            "policy_cap": policy_cap.clone(),
        });
        if let Some(agent) = agent {
            job["agent_id"] = json!(agent);
        }
        job
    };
    let legacy = json!({"max_concurrent_runs": 4, "jobs": [
        job("policy-job", None),
        job("agent-job", Some("00000000-0000-7000-8000-0000000000ff")),
    ]});
    rusqlite::Connection::open(home.path().join("dimcode.sqlite"))
        .unwrap()
        .execute(
            "UPDATE settings_documents SET document = ?1 WHERE source = 'user/schedule'",
            [legacy.to_string()],
        )
        .unwrap();

    let server = start_with(
        home.path(),
        Arc::new(Script::default()),
        SessionConfig {
            permission_policy: PermissionPolicy {
                preset: PermissionPreset::FullAccess,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .await;
    let mut client = support::connect(&server).await;
    for id in ["policy-job", "agent-job"] {
        client
            .typed::<Value>(
                "schedule.save",
                json!({"job": {"id": id,
                    "target": {"kind": "launch", "cwd": home.path(), "max_run_minutes": 60}}}),
            )
            .await
            .unwrap();
    }
    for id in ["policy-job", "agent-job"] {
        let accepted: Value = client
            .typed("schedule.run_now", json!({"job_id": id}))
            .await
            .unwrap();
        let run = settled(&mut client, id, accepted["run_id"].as_str().unwrap()).await;
        assert_eq!(run["state"], "delivered", "{id}: {run}");
        assert_eq!(run["policy"]["preset"], "read-only", "{id}: {run}");
    }

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

fn seed_legacy_reuse_job(home: &std::path::Path, launched: &str) {
    let policy = json!({"preset": "read-only", "allowedTools": [], "disallowedTools": []});
    let legacy = json!({"max_concurrent_runs": 4, "jobs": [{
        "id": "reuse",
        "name": "reuse",
        "schedule": {"at": "2030-01-01T00:00:00Z"},
        "prompt": "Work.",
        "cwd": home,
        "mode": "reuse",
        "session_id": launched,
        "enabled": true,
        "enabled_at": "2026-01-01T00:00:00.000Z",
        "revision": 1,
        "created_by": "user",
        "policy_cap": policy.clone(),
    }]});
    rusqlite::Connection::open(home.join("dimcode.sqlite"))
        .unwrap()
        .execute(
            "UPDATE settings_documents SET document = ?1 WHERE source = 'user/schedule'",
            [legacy.to_string()],
        )
        .unwrap();
    edit_runs(home, |runs| {
        runs.push(json!({
            "run_id": "run-1",
            "job_id": "reuse",
            "window": "2026-01-01T00:00:00.000Z",
            "state": "completed",
            "deadline_at": "2026-01-01T01:00:00.000Z",
            "session_id": launched,
            "session_origin": "launch",
            "policy": policy,
            "input_event_id": "input-1",
            "submission_id": "scheduler:run-1",
            "report_to": null,
            "created_at": "2026-01-01T00:00:00.000Z",
            "ended_at": "2026-01-01T00:01:00.000Z",
            "detail": "",
            "attempts": null,
        }));
    });
}

fn shown_deliveries(history: &Value) -> Vec<(String, String)> {
    history["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|run| {
            (
                run["run_id"].as_str().unwrap().to_owned(),
                run["state"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_save_that_replaces_a_legacy_reuse_target_releases_its_session() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let launched = create_session(&mut client, home.path(), true).await;
    let retarget = create_session(&mut client, home.path(), true).await;
    save_session_job(
        &mut client,
        "seed",
        &launched,
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    seed_legacy_reuse_job(home.path(), &launched);

    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let before: Value = client
        .typed("schedule.history", json!({"job_id": "reuse", "limit": 50}))
        .await
        .unwrap();
    let deliveries = shown_deliveries(&before);
    assert_eq!(
        deliveries,
        vec![("run-1".to_owned(), "completed".to_owned())],
        "{before}"
    );
    client
        .typed::<Value>(
            "schedule.save",
            json!({"job": {"id": "reuse",
                "target": {"kind": "session", "session_id": retarget, "branch_id": "main"}}}),
        )
        .await
        .unwrap();
    let after: Value = client
        .typed("schedule.history", json!({"job_id": "reuse", "limit": 50}))
        .await
        .unwrap();
    assert_eq!(
        shown_deliveries(&after),
        deliveries,
        "the retarget keeps every delivery: {after}"
    );
    let shown = after["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|run| run["run_id"] == "run-1")
        .unwrap();
    assert_eq!(
        shown["session_origin"], "launch",
        "the record keeps the origin it recorded: {shown}"
    );
    assert_eq!(
        shown["released"], true,
        "the record is marked released: {shown}"
    );
    let runs = stored_runs(home.path());
    let released = runs.iter().find(|run| run["run_id"] == "run-1").unwrap();
    assert_eq!(
        released["session_origin"], "launch",
        "the origin stays as recorded: {released}"
    );
    assert_eq!(
        released["released"], true,
        "the stored record is marked released: {released}"
    );
    let document: String = rusqlite::Connection::open(home.path().join("dimcode.sqlite"))
        .unwrap()
        .query_row(
            "SELECT document FROM settings_documents WHERE source = 'user/schedule'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let document: Value = serde_json::from_str(&document).unwrap();
    let stored = &document["jobs"][0];
    assert_eq!(stored["mode"], "reuse", "{stored}");
    assert_eq!(stored["session_id"], json!(launched), "{stored}");
    assert_eq!(stored["target"]["kind"], "session", "{stored}");

    let before = signals(home.path()).retention();
    client
        .typed::<Value>("schedule.delete", json!({"job_id": "reuse"}))
        .await
        .unwrap();
    retention(home.path(), before).await;
    let catalog = client
        .rpc(
            "session.catalog",
            json!({"withInternal": true, "limit": 100}),
        )
        .await
        .unwrap();
    assert!(
        catalog.to_string().contains(&launched),
        "the released Session survives the job's deletion: {catalog}"
    );

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_release_heals_at_the_next_retention_pass() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let launched = create_session(&mut client, home.path(), true).await;
    let retarget = create_session(&mut client, home.path(), true).await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    seed_legacy_reuse_job(home.path(), &launched);

    let startup_retention = signals(home.path()).retention();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let dummy = save_session_job(
        &mut client,
        "dummy",
        "00000000-0000-7000-8000-0000000000ee",
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;
    retention(home.path(), startup_retention).await;
    let valid = std::fs::read(home.path().join("scheduler/runs.json")).unwrap();
    std::fs::write(
        home.path().join("scheduler/runs.json"),
        br#"{"version":1,"text":"not json"}"#,
    )
    .unwrap();
    let failed_save_retention = signals(home.path()).retention();
    client
        .typed::<Value>(
            "schedule.save",
            json!({"job": {"id": "reuse",
                "target": {"kind": "session", "session_id": retarget, "branch_id": "main"}}}),
        )
        .await
        .unwrap();
    retention(home.path(), failed_save_retention).await;
    std::fs::write(home.path().join("scheduler/runs.json"), &valid).unwrap();
    let runs = stored_runs(home.path());
    let still_owned = runs.iter().find(|run| run["run_id"] == "run-1").unwrap();
    assert_eq!(still_owned["session_origin"], "launch", "{still_owned}");
    assert!(
        still_owned.get("released").is_none(),
        "the failed release leaves the record unreleased: {still_owned}"
    );

    let before = signals(home.path()).retention();
    client
        .typed::<Value>("schedule.delete", json!({"job_id": dummy}))
        .await
        .unwrap();
    retention(home.path(), before).await;
    let released = stored_runs(home.path())
        .iter()
        .any(|run| run["run_id"] == "run-1" && run["released"] == true);
    assert!(
        released,
        "the retention pass re-derives the release the failed save could not write"
    );

    let before = signals(home.path()).retention();
    client
        .typed::<Value>("schedule.delete", json!({"job_id": "reuse"}))
        .await
        .unwrap();
    retention(home.path(), before).await;
    let catalog = client
        .rpc(
            "session.catalog",
            json!({"withInternal": true, "limit": 100}),
        )
        .await
        .unwrap();
    assert!(
        catalog.to_string().contains(&launched),
        "the released Session survives the job's deletion: {catalog}"
    );
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_target_writes_a_non_main_branch() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let session =
        create_session_with(&mut client, home.path(), &["schedule", "branch"], true).await;
    let agent = server.agent().expect("the default Agent");
    let at = agent
        .get_session(&session)
        .unwrap()
        .sequence("main")
        .unwrap();
    let branch = client
        .rpc(
            "session.branch_create",
            json!({"sessionId": session, "parentBranchId": "main", "at": at,
                "prompt": "Child work."}),
        )
        .await
        .unwrap()["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    let saved: Value = client
        .typed(
            "schedule.save",
            json!({"job": {"name": "side", "schedule": {"at": "2030-01-01T00:00:00Z"},
                "prompt": "Work on the side.",
                "target": {"kind": "session", "session_id": session, "branch_id": branch}}}),
        )
        .await
        .unwrap();
    let job_id = saved["job"]["id"].as_str().unwrap().to_owned();
    let accepted: Value = client
        .typed("schedule.run_now", json!({"job_id": job_id}))
        .await
        .unwrap();
    let run = settled(&mut client, &job_id, accepted["run_id"].as_str().unwrap()).await;
    assert_eq!(run["state"], "delivered", "{run}");
    assert_eq!(run["branch_id"], json!(branch), "{run}");
    let inputs = branch_events_on(&mut client, &session, &branch).await;
    assert!(
        inputs.iter().any(|event| {
            event["type"] == "input" && event["data"]["submission_id"] == run["submission_id"]
        }),
        "the target branch takes the delivery: {inputs:?}"
    );
    let main = scheduled_inputs(&mut client, &session).await;
    assert!(main.is_empty(), "main takes nothing: {main:?}");

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_target_gone_disable_is_retried() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let gone = "00000000-0000-7000-8000-0000000000aa";
    let first = client
        .typed::<Value>(
            "schedule.save",
            json!({"job": {"name": "gone", "schedule": {"at": "2030-01-01T00:00:00Z"},
                "prompt": "Work.", "target": {"kind": "session", "session_id": gone, "branch_id": "main"}}}),
        )
        .await
        .unwrap()["job"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let second = client
        .typed::<Value>(
            "schedule.save",
            json!({"job": {"name": "gone too", "schedule": {"at": "2030-01-01T00:00:00Z"},
                "prompt": "Work.", "target": {"kind": "session", "session_id": gone, "branch_id": "main"}}}),
        )
        .await
        .unwrap()["job"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let lock = rusqlite::Connection::open(home.path().join("dimcode.sqlite")).unwrap();
    lock.busy_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    lock.execute(
        "UPDATE settings_documents SET version = version + 1 WHERE source = 'user/schedule'",
        [],
    )
    .unwrap();
    let accepted: Value = client
        .typed("schedule.run_now", json!({"job_id": first}))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    lock.execute_batch("COMMIT").unwrap();
    drop(lock);
    let run = settled(&mut client, &first, accepted["run_id"].as_str().unwrap()).await;
    assert_eq!(run["state"], "failed", "{run}");
    let disabled = wait_for_job(&mut client, &first).await;
    assert_eq!(disabled["enabled"], false, "{disabled}");
    assert_eq!(
        disabled["disabled_reason"]["code"], "session_closed",
        "{disabled}"
    );

    let trigger = rusqlite::Connection::open(home.path().join("dimcode.sqlite")).unwrap();
    trigger
        .execute_batch(
            "CREATE TRIGGER \"fail-disable\" BEFORE UPDATE ON settings_documents \
             WHEN OLD.source = 'user/schedule' BEGIN SELECT RAISE(ABORT, 'injected'); END",
        )
        .unwrap();
    let accepted: Value = client
        .typed("schedule.run_now", json!({"job_id": second}))
        .await
        .unwrap();
    let run = settled(&mut client, &second, accepted["run_id"].as_str().unwrap()).await;
    assert_eq!(run["state"], "failed", "{run}");
    step(home.path(), 1).await;
    let listed: Value = client.typed("schedule.list", json!({})).await.unwrap();
    let still = &listed["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|job| job["id"] == second.as_str())
        .unwrap();
    assert_eq!(
        still["enabled"], true,
        "the refused write leaves the job enabled: {still}"
    );
    trigger
        .execute_batch("DROP TRIGGER \"fail-disable\"")
        .unwrap();
    let disabled = wait_for_job(&mut client, &second).await;
    assert_eq!(disabled["enabled"], false, "{disabled}");
    assert_eq!(
        disabled["disabled_reason"]["code"], "session_closed",
        "{disabled}"
    );

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

async fn wait_for_job(client: &mut dim_client::Client, job_id: &str) -> Value {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            let listed: Value = client.typed("schedule.list", json!({})).await.unwrap();
            let job = listed["jobs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|job| job["id"] == job_id)
                .unwrap()
                .clone();
            if job["enabled"] == json!(false) && !job["disabled_reason"].is_null() {
                return job;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the job is disabled with its reason")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_uncertain_write_looks_up_only_its_own_delivery() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let earlier = create_session(&mut client, home.path(), true).await;
    let other = create_session(&mut client, home.path(), true).await;
    let earlier_job = save_session_job(
        &mut client,
        "earlier",
        &earlier,
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;
    let other_job = save_session_job(
        &mut client,
        "other",
        &other,
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let mut observed = None;
    for _ in 0..4 {
        edit_runs(home.path(), |runs| {
            runs.retain(|run| run["run_id"] != "earlier-run");
            runs.push(json!({
                "run_id": "earlier-run",
                "job_id": earlier_job,
                "window": "manual",
                "state": "delivering",
                "session_id": earlier,
                "branch_id": "main",
                "submission_id": "scheduler:earlier-run",
                "created_at": "2026-01-01T00:00:00.000Z",
                "detail": "",
                "attempts": 0,
            }));
        });
        let server = start(home.path(), Arc::new(Script::default())).await;
        let mut client = support::connect(&server).await;
        wait_for("the startup settling pass", || {
            stored_runs(home.path())
                .iter()
                .any(|run| run["run_id"] == "earlier-run" && run["attempts"] == json!(1))
        })
        .await;
        let run: Value = client
            .typed("schedule.run_now", json!({"job_id": other_job}))
            .await
            .unwrap();
        let run_id = run["run_id"].as_str().unwrap().to_owned();
        server.shutdown();
        server.join().await.unwrap();
        let runs = stored_runs(home.path());
        let own = runs
            .iter()
            .find(|run| run["run_id"] == run_id.as_str())
            .expect("the manual window is recorded");
        if matches!(own["state"].as_str(), Some("delivering" | "delivered"))
            && own["attempts"] == json!(1)
        {
            let own = own.clone();
            observed = Some((runs, own));
            break;
        }
    }
    let (runs, own) = observed.expect("a write answered with the uncertain reply");
    println!("the uncertain delivery: {own}");
    let earlier = runs
        .iter()
        .find(|run| run["run_id"] == "earlier-run")
        .unwrap();
    assert_eq!(
        earlier["attempts"], 1,
        "the earlier delivery keeps its own budget: {earlier}"
    );
    assert_eq!(earlier["state"], "delivering", "{earlier}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_re_enable_does_not_replay_the_old_target_gone_claim() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let re_enabled = create_session(&mut client, home.path(), true).await;
    let saved = create_session(&mut client, home.path(), true).await;
    let re_enabled_job = save_session_job(
        &mut client,
        "re-enable",
        &re_enabled,
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;
    let saved_job = save_session_job(
        &mut client,
        "save-enable",
        &saved,
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;
    for session in [&re_enabled, &saved] {
        client
            .rpc("session.close", json!({"sessionId": session}))
            .await
            .unwrap();
    }
    for job in [&re_enabled_job, &saved_job] {
        let accepted: Value = client
            .typed("schedule.run_now", json!({"job_id": job}))
            .await
            .unwrap();
        let run = settled(&mut client, job, accepted["run_id"].as_str().unwrap()).await;
        assert_eq!(run["state"], "failed", "{run}");
        assert_eq!(run["detail"], "session_closed", "{run}");
        wait_for_job(&mut client, job).await;
    }
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let listed_job = |listed: &Value, id: &str| {
        listed["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|job| job["id"] == id)
            .unwrap()
            .clone()
    };
    client
        .typed::<Value>(
            "schedule.set_enabled",
            json!({"job_id": re_enabled_job, "enabled": true}),
        )
        .await
        .unwrap();
    step(home.path(), 2).await;
    let listed: Value = client.typed("schedule.list", json!({})).await.unwrap();
    let job = listed_job(&listed, &re_enabled_job);
    assert_eq!(job["enabled"], true, "{listed}");
    assert!(job["disabled_reason"].is_null(), "{listed}");
    let accepted: Value = client
        .typed("schedule.run_now", json!({"job_id": re_enabled_job}))
        .await
        .unwrap();
    let run = settled(
        &mut client,
        &re_enabled_job,
        accepted["run_id"].as_str().unwrap(),
    )
    .await;
    assert_eq!(run["state"], "delivered", "{run}");

    client
        .typed::<Value>(
            "schedule.save",
            json!({"job": {"id": saved_job, "enabled": true}}),
        )
        .await
        .unwrap();
    step(home.path(), 2).await;
    let listed: Value = client.typed("schedule.list", json!({})).await.unwrap();
    let job = listed_job(&listed, &saved_job);
    assert_eq!(job["enabled"], true, "{listed}");
    assert!(job["disabled_reason"].is_null(), "{listed}");
    let accepted: Value = client
        .typed("schedule.run_now", json!({"job_id": saved_job}))
        .await
        .unwrap();
    let run = settled(
        &mut client,
        &saved_job,
        accepted["run_id"].as_str().unwrap(),
    )
    .await;
    assert_eq!(run["state"], "delivered", "{run}");

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_target_gone_lookup_settles_failed_and_disables() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let missing = "00000000-0000-7000-8000-0000000000dd";
    let job = save_session_job(
        &mut client,
        "lookup-gone",
        missing,
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    edit_runs(home.path(), |runs| {
        let mut record = seeded_delivery("gone-run", &job, missing, "scheduler:gone-run", None);
        record["job_revision"] = json!(1);
        runs.push(record);
    });
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    wait_for("the lookup settles the delivery", || {
        stored_runs(home.path())
            .iter()
            .any(|run| run["run_id"] == "gone-run" && run["state"] == "failed")
    })
    .await;
    let runs = stored_runs(home.path());
    let run = runs.iter().find(|run| run["run_id"] == "gone-run").unwrap();
    assert_eq!(run["detail"], "session_closed", "{run}");
    let job = wait_for_job(&mut client, &job).await;
    assert_eq!(job["disabled_reason"]["code"], "session_closed", "{job}");
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

fn listed_job_value(listed: &Value, job_id: &str) -> Value {
    listed["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|job| job["id"] == job_id)
        .unwrap()
        .clone()
}

fn stored_document(home: &std::path::Path) -> Value {
    let document: String = rusqlite::Connection::open(home.join("dimcode.sqlite"))
        .unwrap()
        .query_row(
            "SELECT document FROM settings_documents WHERE source = 'user/schedule'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    serde_json::from_str(&document).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_same_target_save_supersedes_the_target_gone_claim() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let session = create_session(&mut client, home.path(), true).await;
    let job = save_session_job(
        &mut client,
        "same-target",
        &session,
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;
    client
        .rpc("session.close", json!({"sessionId": session}))
        .await
        .unwrap();
    let hold = support::holds(home.path()).hold_next_disable();
    let accepted: Value = client
        .typed("schedule.run_now", json!({"job_id": job}))
        .await
        .unwrap();
    let run = settled(&mut client, &job, accepted["run_id"].as_str().unwrap()).await;
    assert_eq!(run["state"], "failed", "{run}");
    assert_eq!(run["detail"], "session_closed", "{run}");
    hold.read.notified().await;
    client
        .typed::<Value>(
            "schedule.save",
            json!({"job": {"id": job, "prompt": "Work on it after the edit."}}),
        )
        .await
        .unwrap();
    hold.release();
    step(home.path(), 1).await;
    let listed: Value = client.typed("schedule.list", json!({})).await.unwrap();
    let listed = listed_job_value(&listed, &job);
    assert_eq!(listed["enabled"], true, "{listed}");
    assert!(listed["disabled_reason"].is_null(), "{listed}");
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let accepted: Value = client
        .typed("schedule.run_now", json!({"job_id": job}))
        .await
        .unwrap();
    let run = settled(&mut client, &job, accepted["run_id"].as_str().unwrap()).await;
    assert_eq!(run["state"], "delivered", "{run}");
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pause_and_resume_between_the_disable_read_and_write_supersedes_it() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let session = create_session(&mut client, home.path(), true).await;
    let job = save_session_job(
        &mut client,
        "pause-resume",
        &session,
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;
    client
        .rpc("session.close", json!({"sessionId": session}))
        .await
        .unwrap();
    let hold = support::holds(home.path()).hold_next_disable();
    let accepted: Value = client
        .typed("schedule.run_now", json!({"job_id": job}))
        .await
        .unwrap();
    let run = settled(&mut client, &job, accepted["run_id"].as_str().unwrap()).await;
    assert_eq!(run["state"], "failed", "{run}");
    hold.read.notified().await;
    for enabled in [false, true] {
        client
            .typed::<Value>(
                "schedule.set_enabled",
                json!({"job_id": job, "enabled": enabled}),
            )
            .await
            .unwrap();
    }
    hold.release();
    step(home.path(), 1).await;
    let listed: Value = client.typed("schedule.list", json!({})).await.unwrap();
    let listed = listed_job_value(&listed, &job);
    assert_eq!(listed["enabled"], true, "{listed}");
    assert!(listed["disabled_reason"].is_null(), "{listed}");
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_save_stores_a_policy_cap() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let session = create_session(&mut client, home.path(), true).await;
    save_session_job(
        &mut client,
        "session-target",
        &session,
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;
    client
        .typed::<Value>(
            "schedule.save",
            json!({"job": {"name": "launch-target",
                "schedule": {"at": "2030-01-01T00:00:00Z"},
                "prompt": "Work.",
                "target": {"kind": "launch", "cwd": home.path(),
                    "policy": "read-only"}}}),
        )
        .await
        .unwrap();
    let document = stored_document(home.path());
    for job in document["jobs"].as_array().unwrap() {
        assert!(
            job.get("policy_cap").is_none(),
            "no save captures authority: {job}"
        );
    }
    let launch = document["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|job| job["name"] == "launch-target")
        .unwrap();
    assert_eq!(
        launch["target"]["policy"], "read-only",
        "the job stores only the preset its target names: {launch}"
    );
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_explicitly_sent_equivalent_target_does_not_release_the_binding() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let launched = create_session(&mut client, home.path(), true).await;
    let dummy_session = create_session(&mut client, home.path(), true).await;
    save_session_job(
        &mut client,
        "seed",
        &launched,
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    seed_legacy_reuse_job(home.path(), &launched);

    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let dummy = save_session_job(
        &mut client,
        "dummy",
        &dummy_session,
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;
    client
        .typed::<Value>(
            "schedule.save",
            json!({"job": {"id": "reuse",
                "target": {"kind": "session", "session_id": launched, "branch_id": "main"}}}),
        )
        .await
        .unwrap();
    let runs = stored_runs(home.path());
    let run = runs.iter().find(|run| run["run_id"] == "run-1").unwrap();
    assert!(
        run.get("released").is_none(),
        "the equivalent target releases nothing: {run}"
    );
    let stored = stored_document(home.path())["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|job| job["id"] == "reuse")
        .unwrap()
        .clone();
    assert!(
        stored.get("policy_cap").is_some(),
        "an equivalent target keeps the legacy cap: {stored}"
    );
    let before = signals(home.path()).retention();
    client
        .typed::<Value>("schedule.delete", json!({"job_id": dummy}))
        .await
        .unwrap();
    retention(home.path(), before).await;
    let runs = stored_runs(home.path());
    let run = runs.iter().find(|run| run["run_id"] == "run-1").unwrap();
    assert_eq!(run["session_origin"], "launch", "{run}");
    assert!(
        run.get("released").is_none(),
        "the retention pass releases nothing: {run}"
    );
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_later_save_of_a_retargeted_job_releases_nothing_again() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let launched = create_session(&mut client, home.path(), true).await;
    let retarget = create_session(&mut client, home.path(), true).await;
    save_session_job(
        &mut client,
        "seed",
        &launched,
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    seed_legacy_reuse_job(home.path(), &launched);

    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    client
        .typed::<Value>(
            "schedule.save",
            json!({"job": {"id": "reuse",
                "target": {"kind": "session", "session_id": retarget, "branch_id": "main"}}}),
        )
        .await
        .unwrap();
    let path = home.path().join("scheduler/runs.json");
    let before = std::fs::read(&path).unwrap();
    let holds = support::holds(home.path());
    holds.fail_next_release();
    client
        .typed::<Value>(
            "schedule.save",
            json!({"job": {"id": "reuse", "name": "renamed"}}),
        )
        .await
        .unwrap();
    let after = std::fs::read(&path).unwrap();
    assert_eq!(before, after, "the ownership records are not rewritten");
    assert!(
        holds.release_failure_armed(),
        "the later save attempts no release"
    );
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_scheduled_job_records_the_default_branch_and_keeps_it_after_a_move() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let session =
        create_session_with(&mut client, home.path(), &["schedule", "branch"], true).await;
    let agent = server.agent().expect("the default Agent");
    let at = agent
        .get_session(&session)
        .unwrap()
        .sequence("main")
        .unwrap();
    let branch = client
        .rpc(
            "session.branch_create",
            json!({"sessionId": session, "parentBranchId": "main", "at": at,
                "prompt": "Child work."}),
        )
        .await
        .unwrap()["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    client
        .rpc(
            "session.branch_set_default",
            json!({"sessionId": session, "branchId": branch}),
        )
        .await
        .unwrap();

    let saved: Value = client
        .typed(
            "schedule.save",
            json!({"job": {"name": "follow", "schedule": {"at": "2030-01-01T00:00:00Z"},
                "prompt": "Follow the conversation.",
                "target": {"kind": "session", "session_id": session}}}),
        )
        .await
        .unwrap();
    let job_id = saved["job"]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        saved["job"]["target"],
        json!({"kind": "session", "session_id": session, "branch_id": branch,
            "input_mode": "queue"}),
        "the save records the default branch: {saved}"
    );

    client
        .rpc(
            "session.branch_set_default",
            json!({"sessionId": session, "branchId": "main"}),
        )
        .await
        .unwrap();
    let accepted: Value = client
        .typed("schedule.run_now", json!({"job_id": job_id}))
        .await
        .unwrap();
    let run = settled(&mut client, &job_id, accepted["run_id"].as_str().unwrap()).await;
    assert_eq!(run["state"], "delivered", "{run}");
    assert_eq!(run["branch_id"], json!(branch), "{run}");
    let events = branch_events_on(&mut client, &session, &branch).await;
    assert!(
        events.iter().any(|event| {
            event["type"] == "input" && event["data"]["submission_id"] == run["submission_id"]
        }),
        "the recorded branch takes the delivery: {events:?}"
    );
    let main = scheduled_inputs(&mut client, &session).await;
    assert!(main.is_empty(), "the root takes nothing: {main:?}");

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    let database = home.path().join("dimcode.sqlite");
    let document: String = rusqlite::Connection::open(&database)
        .unwrap()
        .query_row(
            "SELECT document FROM settings_documents WHERE source = 'user/schedule'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let mut document: Value = serde_json::from_str(&document).unwrap();
    document["jobs"].as_array_mut().unwrap().push(json!({
        "id": "stored-without-branch",
        "name": "stored",
        "schedule": {"at": "2030-01-01T00:00:00Z"},
        "prompt": "Work on the stored row.",
        "target": {"kind": "session", "session_id": session},
        "enabled": true,
        "enabled_at": "2026-01-01T00:00:00.000Z",
        "revision": 1,
        "created_by": "user",
    }));
    rusqlite::Connection::open(&database)
        .unwrap()
        .execute(
            "UPDATE settings_documents SET document = ?1 WHERE source = 'user/schedule'",
            [document.to_string()],
        )
        .unwrap();

    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let accepted: Value = client
        .typed(
            "schedule.run_now",
            json!({"job_id": "stored-without-branch"}),
        )
        .await
        .unwrap();
    let run = settled(
        &mut client,
        "stored-without-branch",
        accepted["run_id"].as_str().unwrap(),
    )
    .await;
    assert_eq!(run["state"], "delivered", "{run}");
    assert_eq!(run["branch_id"], "main", "{run}");
    let main = scheduled_inputs(&mut client, &session).await;
    assert!(
        main.iter()
            .any(|input| input["data"]["submission_id"] == run["submission_id"]),
        "a stored row without a branch delivers to the root: {main:?}"
    );
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

async fn job_row(client: &mut dim_client::Client, job_id: &str) -> Value {
    let listed: Value = client.typed("schedule.list", json!({})).await.unwrap();
    listed["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == json!(job_id))
        .unwrap_or_else(|| panic!("job {job_id} is listed: {listed}"))
        .clone()
}

fn stamp_of(row: &Value, field: &str) -> jiff::Timestamp {
    row[field]
        .as_str()
        .unwrap_or_else(|| panic!("{field} is set: {row}"))
        .parse()
        .unwrap()
}

fn window(at: jiff::Timestamp) -> String {
    at.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

async fn delivered_windows(
    client: &mut dim_client::Client,
    job_id: &str,
    count: usize,
) -> Vec<String> {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            let history: Value = client
                .typed("schedule.history", json!({"job_id": job_id, "limit": 50}))
                .await
                .unwrap();
            let mut windows: Vec<String> = history["runs"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|run| run["state"] == json!("delivered"))
                .filter_map(|run| run["window"].as_str().map(str::to_owned))
                .collect();
            windows.sort();
            if windows.len() >= count {
                return windows;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the job's deliveries settle")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_every_job_delivers_one_interval_after_it_is_saved() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let session = create_session(&mut client, home.path(), true).await;

    let job = save_session_job(
        &mut client,
        "inbox",
        &session,
        None,
        json!({"every_minutes": 30}),
    )
    .await;
    let row = job_row(&mut client, &job).await;
    let anchor = stamp_of(&row, "enabled_at");
    let first = stamp_of(&row, "next_window");
    let interval = jiff::SignedDuration::from_secs(30 * 60);
    assert_eq!(
        first.duration_since(anchor),
        interval,
        "the first window is one interval after the anchor: {row}"
    );

    let manual = clock(home.path());
    step(home.path(), 1).await;
    assert!(
        scheduled_inputs(&mut client, &session).await.is_empty(),
        "a saved job delivers nothing at its save"
    );
    manual.advance_to(first - jiff::SignedDuration::from_secs(2));
    step(home.path(), 1).await;
    assert!(
        scheduled_inputs(&mut client, &session).await.is_empty(),
        "nothing is delivered before the first window"
    );

    manual.advance_to(first);
    let windows = delivered_windows(&mut client, &job, 1).await;
    assert_eq!(
        windows,
        vec![window(first)],
        "the first window delivers at its instant"
    );

    let second = first + interval;
    manual.advance_to(second);
    let windows = delivered_windows(&mut client, &job, 2).await;
    assert_eq!(
        windows,
        vec![window(first), window(second)],
        "the second window is one interval after the first"
    );

    let run: Value = client
        .typed("schedule.run_now", json!({"job_id": job}))
        .await
        .unwrap();
    assert_eq!(run["window"], "manual");
    let run = settled(&mut client, &job, run["run_id"].as_str().unwrap()).await;
    assert_eq!(run["state"], "delivered", "{run}");
    assert_eq!(
        scheduled_inputs(&mut client, &session).await.len(),
        3,
        "the manual run wrote its own input"
    );

    client
        .typed::<Value>(
            "schedule.set_enabled",
            json!({"job_id": job, "enabled": false}),
        )
        .await
        .unwrap();
    manual.advance(jiff::SignedDuration::from_secs(5));
    client
        .typed::<Value>(
            "schedule.set_enabled",
            json!({"job_id": job, "enabled": true}),
        )
        .await
        .unwrap();
    let row = job_row(&mut client, &job).await;
    let anchor = stamp_of(&row, "enabled_at");
    let re_enabled = stamp_of(&row, "next_window");
    assert_eq!(
        re_enabled.duration_since(anchor),
        interval,
        "a re-enabled job waits one interval from its new anchor: {row}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_every_job_keeps_its_first_window_across_a_restart() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let session = create_session(&mut client, home.path(), true).await;

    let job = save_session_job(
        &mut client,
        "inbox",
        &session,
        None,
        json!({"every_minutes": 30}),
    )
    .await;
    let row = job_row(&mut client, &job).await;
    let anchor = stamp_of(&row, "enabled_at");
    let first = stamp_of(&row, "next_window");
    assert_eq!(
        first.duration_since(anchor),
        jiff::SignedDuration::from_secs(30 * 60),
        "the first window is one interval after the anchor: {row}"
    );
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client = support::connect(&server).await;
    let manual = clock(home.path());
    step(home.path(), 1).await;
    assert!(
        scheduled_inputs(&mut client, &session).await.is_empty(),
        "a restart before the first window writes nothing"
    );
    manual.advance_to(first - jiff::SignedDuration::from_secs(2));
    step(home.path(), 1).await;
    assert!(
        scheduled_inputs(&mut client, &session).await.is_empty(),
        "the restart does not fire the first window early"
    );

    manual.advance_to(first);
    let windows = delivered_windows(&mut client, &job, 1).await;
    assert_eq!(
        windows,
        vec![window(first)],
        "the restored job delivers its first window at the anchor + one interval"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn default_profile_with_prompt_sources_skills_and_scheduler_starts_and_recovers_cleanly() {
    use dim_agent_capabilities::{
        defaults, history::HistoryRenderer, prompt::sources as prompt_sources, skills,
    };
    use dim_agent_runtime::{AgentBuilder, AgentConfig};
    use dim_app_server::{ServerConfig, serve};

    let home = home();
    let launch = |home: &std::path::Path| {
        let mut builder = AgentBuilder::new(AgentConfig::default());
        defaults::install(&mut builder);
        prompt_sources::install(&mut builder);
        skills::install(&mut builder);
        defaults::mock_hosts_with_model(
            &mut builder,
            HistoryRenderer::default(),
            Arc::new(Script::default()),
        );
        dim_agent_scheduler::install_with_testing(
            &mut builder,
            dim_agent_scheduler::SchedulerTexts::default(),
            dim_agent_scheduler::testing::TestingOptions {
                holds: Arc::new(dim_agent_scheduler::testing::Holds::default()),
                clock: clock(home),
                signals: signals(home),
            },
        )
        .expect("the built-in texts are valid");
        let home = home.to_owned();
        async move {
            serve(
                builder,
                ServerConfig {
                    startup_timeout: std::time::Duration::from_secs(60),
                    database_path: Some(home.join("dimcode.sqlite")),
                    product_home: Some(home.clone()),
                    unix_path: Some(home.join("native.sock")),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
        }
    };

    let server = launch(home.path()).await;
    let mut client = support::connect(&server).await;
    let session = create_session(&mut client, home.path(), true).await;
    let live = server.agent().unwrap().get_session(&session).unwrap();
    let sources = live
        .session_service::<prompt_sources::PromptSources>()
        .unwrap();
    let source_names: Vec<String> = sources
        .initial()
        .expect("registry prompt sources return initial update")
        .sources
        .into_iter()
        .map(|target| target.source)
        .collect();
    assert!(
        source_names.iter().any(|name| name == "dim/skills/list"),
        "skills registered on the single registry PromptSources: {source_names:?}"
    );
    let job_id = save_session_job(
        &mut client,
        "skills-recovery",
        &session,
        None,
        json!({"at": "2030-01-01T00:00:00Z"}),
    )
    .await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let run_id = "seed-skills-recovery";
    let submission = format!("scheduler:{run_id}");
    edit_runs(home.path(), |runs| {
        runs.push(seeded_delivery(
            run_id,
            &job_id,
            &session,
            &submission,
            None,
        ));
    });

    let server = launch(home.path()).await;
    let mut client = support::connect(&server).await;
    wait_attempts(home.path(), run_id, 1).await;
    let _ = scheduled_inputs(&mut client, &session).await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_scheduled_prompt_keeps_its_source_only_during_its_turn() {
    scheduled_prompt(QueueChange::None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_scheduled_prompt_keeps_its_source_after_an_earlier_edit() {
    scheduled_prompt(QueueChange::EditEarlier).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_scheduled_prompt_keeps_its_source_when_promoted_to_steering() {
    scheduled_prompt(QueueChange::Promote).await;
}

enum QueueChange {
    None,
    EditEarlier,
    Promote,
}

async fn scheduled_prompt(change: QueueChange) {
    use dim_agent_capabilities::{
        defaults::{
            self,
            adapters::{DefaultPrepareModelPlugin, MockTools},
        },
        history::{HistoryRenderer, summary_message},
        host::*,
    };
    use dim_agent_runtime::{AgentBuilder, AgentConfig, Feature};
    use dim_agent_types::*;
    use tokio_util::sync::CancellationToken;
    struct Window;
    impl ResolveContextModel for Window {
        fn resolve(
            &self,
            request: Arc<ModelRequest>,
            _: CancellationToken,
        ) -> HostFuture<'_, Arc<dyn ContextModel>> {
            Box::pin(async move {
                Ok(dim_agent_capabilities::context::model::window_facts(
                    8000, 1000., &request,
                ))
            })
        }
    }
    impl CompactionStrategy for Window {
        fn name(&self) -> &str {
            "short"
        }
        fn replacement_size(&self, _: &dyn ContextModel, _: f64) -> f64 {
            100.
        }
        fn compact(
            &self,
            input: CompactionInput,
            _: CancellationToken,
        ) -> HostFuture<'_, StrategyOutcome> {
            Box::pin(async move {
                Ok(StrategyOutcome::Completed {
                    retain_from: input.cut().unwrap().retain_from.clone(),
                    replacement: vec![summary_message("done")],
                    diagnostics: StrategyDiagnostics {
                        model_call_count: 1,
                        model_usage: None,
                        record: CompactionStrategyRecord {
                            kind: "short".into(),
                            details: Default::default(),
                        },
                    },
                })
            })
        }
    }
    let model = Arc::new(Script::default());
    model.hold("hold the current turn");
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install(&mut builder);
    defaults::tool_host(&mut builder, Arc::new(MockTools));
    builder
        .session_value(Arc::new(HistoryRenderer::default()))
        .process_value(Arc::new(ModelHost(model.clone())))
        .session_value(Arc::new(PrepareContextHost(Arc::new(IdentityContext))))
        .session_value(Arc::new(ContextModelHost(Some(Arc::new(Window)))))
        .session_value(Arc::new(CompactionStrategyHost(Some(Arc::new(Window)))))
        .require_feature(
            Feature::new("PrepareModelHost").session("PrepareModelHost", |names| {
                Ok(Box::new(DefaultPrepareModelPlugin::new(names)?))
            }),
        );
    let home = home();
    let server = serve_scheduler(home.path(), builder, Default::default(), None).await;
    let mut client = connect(&server).await;
    let sid = create_session(&mut client, home.path(), true).await;
    let live = server.agent().unwrap().get_session(&sid).unwrap();
    if !matches!(change, QueueChange::None) {
        live.submit("hold the current turn".into(), InputMode::Queue, "main")
            .await
            .unwrap();
        wait_for("the current turn to run", || model.count() == 1).await;
    }
    let earlier = if matches!(change, QueueChange::EditEarlier) {
        let queued = client
            .rpc(
                "session.submit",
                json!({
                    "sessionId":sid, "branchId":"main", "mode":"queue", "text":"first"
                }),
            )
            .await
            .unwrap();
        Some(queued["event"]["id"].clone())
    } else {
        None
    };
    let saved: Value = client.typed("schedule.save", json!({
        "job": {
            "name":"handoff", "prompt":format!("scheduled-work{}finish", "x".repeat(24_000)),
            "schedule":{"at":"2030-01-01T00:00:00Z"},
            "target":{"kind":"session","session_id":sid,"branch_id":"main"}
        }
    })).await.unwrap();
    let job = saved["job"]["id"].as_str().unwrap();
    let accepted: Value = client
        .typed("schedule.run_now", json!({"job_id":job}))
        .await
        .unwrap();
    let run = settled(&mut client, job, accepted["run_id"].as_str().unwrap()).await;
    assert_eq!(run["state"], "delivered");
    if let Some(id) = earlier {
        let edit = client
            .rpc(
                "session.input.update",
                json!({
                    "sessionId":sid, "branchId":"main", "inputId":id,
                    "user":{"content":[{"type":"text","text":"edited first"}]}
                }),
            )
            .await
            .unwrap();
        assert_eq!(edit["status"], "updated", "{edit}");
    } else if matches!(change, QueueChange::Promote) {
        let events = branch_events(&mut client, &sid).await;
        let original = events
            .iter()
            .find(|e| e["id"] == run["input_event_id"])
            .unwrap();
        let reply = client
            .rpc(
                "session.input.withdraw",
                json!({
                    "sessionId":sid, "branchId":"main", "inputId":original["id"],
                    "steerSequence":original["sequence"]
                }),
            )
            .await
            .unwrap();
        assert_eq!(reply["status"], "deleted", "{reply}");
    }
    model.release();
    live.idle("main").await.unwrap();
    let mut operator = InputMessageData::text("operator request", Some(InputMode::Queue));
    operator
        .blocks
        .push(dim_agent_capabilities::context::block::raw(
            format!("<dim-hooks>{}</dim-hooks>", "z".repeat(24_000)),
            None,
        ));
    live.input(operator, "main").await.unwrap();
    live.idle("main").await.unwrap();
    let events = branch_events(&mut client, &sid).await;
    let replacements: Vec<_> = events
        .iter()
        .filter(|e| {
            e["type"] == "context"
                && e["name"] == "compaction"
                && e["data"]["status"] == "completed"
        })
        .map(|e| e["data"]["replacement"].to_string())
        .collect();
    assert_eq!(replacements.len(), 2);
    assert!(
        replacements[0].contains("scheduled-work") && replacements[0].contains("dim-scheduler")
    );
    assert!(
        !replacements[1].contains("scheduled-work") && !replacements[1].contains("dim-scheduler")
    );
    assert!(replacements[1].contains("operator request"));
    assert!(!replacements[1].contains("dim-hooks"));
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}
