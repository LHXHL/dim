use crate::support;
use dim_client::Message;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use support::*;

async fn next_schedule_changed(client: &mut dim_client::Client) -> Value {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match client.next().await.expect("client stream open") {
                Message::Notice { method, params } if method == "schedule.changed" => {
                    return params;
                }
                Message::Notice { .. } | Message::Response { .. } => {}
            }
        }
    })
    .await
    .expect("schedule.changed notification arrives")
}

async fn assert_no_schedule_changed(client: &mut dim_client::Client, label: &str) {
    let arrived = tokio::time::timeout(Duration::from_millis(250), async {
        loop {
            match client.next().await {
                Ok(Message::Notice { method, params }) if method == "schedule.changed" => {
                    return Some(params);
                }
                Ok(Message::Notice { .. } | Message::Response { .. }) => {}
                Err(_) => return None,
            }
        }
    })
    .await;
    if let Ok(Some(unexpected)) = arrived {
        panic!("unexpected schedule.changed for {label}: {unexpected}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unsubscribed_receives_zero_traffic_and_unsubscribe_and_resubscribe_are_idempotent() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut observer = connect(&server).await;
    let mut watcher = connect(&server).await;
    let mut controller = connect(&server).await;

    assert!(
        watcher.offers("schedule.subscribe"),
        "hello.features advertises schedule.subscribe"
    );
    assert!(
        watcher.offers("schedule.unsubscribe"),
        "hello.features advertises schedule.unsubscribe"
    );

    let watch_err = watcher.rpc("schedule.watch", json!({})).await.unwrap_err();
    assert_eq!(
        dim_client::app_error(&watch_err),
        Some("unknown_method"),
        "schedule.watch stays retired: {watch_err}"
    );

    for (method, params) in [
        ("schedule.subscribe", json!({"extra": true})),
        ("schedule.unsubscribe", json!({"extra": true})),
    ] {
        let error = watcher.rpc(method, params).await.unwrap_err();
        assert_eq!(
            dim_client::app_error(&error),
            Some("invalid_params"),
            "{method} rejects unknown fields: {error}"
        );
    }

    let before: Value = watcher
        .typed("schedule.unsubscribe", json!({}))
        .await
        .unwrap();
    assert_eq!(before, json!({"unsubscribed": false}));

    let sub1: Value = watcher
        .typed("schedule.subscribe", json!({}))
        .await
        .unwrap();
    let sub2: Value = watcher
        .typed("schedule.subscribe", json!({}))
        .await
        .unwrap();
    let baseline = sub1["seq"].as_u64().unwrap();
    assert_eq!(sub2["seq"].as_u64().unwrap(), baseline);

    let saved: Value = controller
        .typed(
            "schedule.save",
            json!({"job": {
                "name": "daily",
                "schedule": {"at": "2030-01-01T00:00:00Z"},
                "prompt": "Check status.",
                "target": {"kind": "launch", "cwd": home.path()}
            }}),
        )
        .await
        .unwrap();
    let job_id = saved["job"]["id"].as_str().unwrap().to_owned();

    let first = next_schedule_changed(&mut watcher).await;
    assert_eq!(first["kind"], json!("jobs"));
    assert!(first["seq"].as_u64().unwrap() > baseline, "{first}");
    assert_no_schedule_changed(&mut watcher, "deduplicated resubscribe").await;
    assert_no_schedule_changed(&mut observer, "unsubscribed observer").await;

    let unsub1: Value = watcher
        .typed("schedule.unsubscribe", json!({}))
        .await
        .unwrap();
    assert_eq!(unsub1, json!({"unsubscribed": true}));
    let unsub2: Value = watcher
        .typed("schedule.unsubscribe", json!({}))
        .await
        .unwrap();
    assert_eq!(unsub2, json!({"unsubscribed": false}));

    controller
        .typed::<Value>(
            "schedule.set_enabled",
            json!({"job_id": job_id, "enabled": false}),
        )
        .await
        .unwrap();
    assert_no_schedule_changed(&mut watcher, "unsubscribed watcher").await;
    assert_no_schedule_changed(&mut observer, "unsubscribed observer after toggle").await;

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn baseline_ordering_and_strictly_increasing_seq_across_job_and_run_transitions() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut watcher = connect(&server).await;
    let mut controller = connect(&server).await;

    let subscribed: Value = watcher
        .typed("schedule.subscribe", json!({}))
        .await
        .unwrap();
    let baseline = subscribed["seq"].as_u64().unwrap();

    let saved: Value = controller
        .typed(
            "schedule.save",
            json!({"job": {
                "name": "run-transitions",
                "schedule": {"at": "2030-01-01T00:00:00Z"},
                "prompt": "Execute work.",
                "target": {"kind": "launch", "cwd": home.path()}
            }}),
        )
        .await
        .unwrap();
    let job_id = saved["job"]["id"].as_str().unwrap().to_owned();

    let accepted: Value = controller
        .typed("schedule.run_now", json!({"job_id": job_id}))
        .await
        .unwrap();
    let run_id = accepted["run_id"].as_str().unwrap().to_owned();

    let done = settled(&mut controller, &job_id, &run_id).await;
    assert_eq!(done["state"], "delivered", "{done}");

    let mut frames = Vec::new();
    let mut last_seq = baseline;
    loop {
        let notice = next_schedule_changed(&mut watcher).await;
        let seq = notice["seq"].as_u64().unwrap();
        assert!(
            seq > last_seq,
            "seq must strictly increase: previous={last_seq}, notice={notice}"
        );
        last_seq = seq;
        let reached_terminal =
            notice["kind"] == "run" && notice["run_id"] == run_id && notice["state"] == "delivered";
        frames.push(notice);
        if reached_terminal {
            break;
        }
    }

    assert!(
        frames.iter().any(|frame| frame["kind"] == "jobs"),
        "expected a jobs notification: {frames:?}"
    );
    let run_frames: Vec<&Value> = frames
        .iter()
        .filter(|frame| frame["kind"] == "run" && frame["run_id"] == run_id)
        .collect();
    assert_eq!(
        run_frames.len(),
        2,
        "expected delivering and delivered run transitions: {frames:?}"
    );
    assert_eq!(run_frames[0]["job_id"], json!(job_id));
    assert_eq!(run_frames[0]["run_id"], json!(run_id));
    assert_eq!(run_frames[0]["state"], json!("delivering"));
    assert_eq!(run_frames[0]["terminal"], json!(false));
    assert!(run_frames[0].get("session_id").is_none());
    assert!(run_frames[0].get("sessionId").is_none());

    assert_eq!(run_frames[1]["job_id"], json!(job_id));
    assert_eq!(run_frames[1]["run_id"], json!(run_id));
    assert_eq!(run_frames[1]["state"], json!("delivered"));
    assert_eq!(run_frames[1]["terminal"], json!(true));
    assert!(run_frames[1].get("session_id").is_none());

    controller
        .typed::<Value>("schedule.delete", json!({"job_id": job_id}))
        .await
        .unwrap();
    let deleted = next_schedule_changed(&mut watcher).await;
    assert_eq!(deleted["kind"], json!("jobs"));
    assert!(deleted["seq"].as_u64().unwrap() > last_seq);

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_isolation_on_disconnect_and_reconnect_recovery() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut client_a = connect(&server).await;
    let mut client_b = connect(&server).await;
    let mut controller = connect(&server).await;

    client_a
        .typed::<Value>("schedule.subscribe", json!({}))
        .await
        .unwrap();
    client_b
        .typed::<Value>("schedule.subscribe", json!({}))
        .await
        .unwrap();

    let saved: Value = controller
        .typed(
            "schedule.save",
            json!({"job": {
                "name": "isolated",
                "schedule": {"at": "2030-01-01T00:00:00Z"},
                "prompt": "Check isolation.",
                "target": {"kind": "launch", "cwd": home.path()}
            }}),
        )
        .await
        .unwrap();
    let job_id = saved["job"]["id"].as_str().unwrap().to_owned();

    let a_first = next_schedule_changed(&mut client_a).await;
    let b_first = next_schedule_changed(&mut client_b).await;
    assert_eq!(a_first, b_first);
    let seq1 = b_first["seq"].as_u64().unwrap();

    drop(client_a);

    controller
        .typed::<Value>(
            "schedule.set_enabled",
            json!({"job_id": job_id, "enabled": false}),
        )
        .await
        .unwrap();
    let b_second = next_schedule_changed(&mut client_b).await;
    assert_eq!(b_second["kind"], json!("jobs"));
    let seq2 = b_second["seq"].as_u64().unwrap();
    assert!(seq2 > seq1);

    let mut reconnected = connect(&server).await;
    let sub: Value = reconnected
        .typed("schedule.subscribe", json!({}))
        .await
        .unwrap();
    let baseline = sub["seq"].as_u64().unwrap();
    assert!(baseline >= seq2);
    let listed: Value = reconnected.typed("schedule.list", json!({})).await.unwrap();
    assert_eq!(listed["jobs"].as_array().unwrap().len(), 1);
    assert_eq!(listed["jobs"][0]["enabled"], json!(false));

    controller
        .typed::<Value>(
            "schedule.set_enabled",
            json!({"job_id": job_id, "enabled": true}),
        )
        .await
        .unwrap();
    let b_third = next_schedule_changed(&mut client_b).await;
    let c_third = next_schedule_changed(&mut reconnected).await;
    assert_eq!(b_third, c_third);
    assert!(c_third["seq"].as_u64().unwrap() > baseline);

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plugin_disable_and_enable_emits_reset_and_allows_recovery_on_long_lived_connection() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut watcher = connect(&server).await;
    let mut controller = connect(&server).await;

    let sub: Value = watcher
        .typed("schedule.subscribe", json!({}))
        .await
        .unwrap();
    let baseline = sub["seq"].as_u64().unwrap();

    let saved: Value = controller
        .typed(
            "schedule.save",
            json!({"job": {
                "name": "reload-recovery",
                "schedule": {"at": "2030-01-01T00:00:00Z"},
                "prompt": "Survive reload.",
                "target": {"kind": "launch", "cwd": home.path()}
            }}),
        )
        .await
        .unwrap();
    let job_id = saved["job"]["id"].as_str().unwrap().to_owned();

    let changed = next_schedule_changed(&mut watcher).await;
    assert_eq!(changed["kind"], json!("jobs"));
    let seq_before_reload = changed["seq"].as_u64().unwrap();
    assert!(seq_before_reload > baseline);

    controller
        .rpc("plugin.disable", json!({"name": "Scheduler"}))
        .await
        .unwrap();

    let reset = next_schedule_changed(&mut watcher).await;
    assert_eq!(reset["kind"], json!("reset"), "{reset}");
    assert!(
        reset["seq"].as_u64().unwrap() > seq_before_reload,
        "reset advances seq before unload: {reset}"
    );

    let disabled_err = watcher
        .rpc("schedule.subscribe", json!({}))
        .await
        .unwrap_err();
    assert_eq!(
        dim_client::app_error(&disabled_err),
        Some("unknown_method"),
        "disabled Scheduler stops client retry with unknown_method: {disabled_err}"
    );

    controller
        .rpc("plugin.enable", json!({"name": "Scheduler"}))
        .await
        .unwrap();

    let resub: Value = watcher
        .typed("schedule.subscribe", json!({}))
        .await
        .unwrap();
    let new_baseline = resub["seq"].as_u64().unwrap();
    let listed: Value = watcher.typed("schedule.list", json!({})).await.unwrap();
    assert_eq!(listed["jobs"].as_array().unwrap().len(), 1);

    controller
        .typed::<Value>(
            "schedule.set_enabled",
            json!({"job_id": job_id, "enabled": false}),
        )
        .await
        .unwrap();
    let after_reload = next_schedule_changed(&mut watcher).await;
    assert_eq!(after_reload["kind"], json!("jobs"));
    assert!(after_reload["seq"].as_u64().unwrap() > new_baseline);

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn overlapping_subscriptions_on_one_connection_preserve_monotonic_ordering() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut watcher = connect(&server).await;
    let mut controller = connect(&server).await;

    let first_id = watcher.send("schedule.subscribe", json!({})).await.unwrap();
    let second_id = watcher.send("schedule.subscribe", json!({})).await.unwrap();
    let third_id = watcher.send("schedule.subscribe", json!({})).await.unwrap();

    let saved: Value = controller
        .typed(
            "schedule.save",
            json!({"job": {
                "name": "overlap",
                "schedule": {"at": "2030-01-01T00:00:00Z"},
                "prompt": "Overlap check.",
                "target": {"kind": "launch", "cwd": home.path()}
            }}),
        )
        .await
        .unwrap();
    let job_id = saved["job"]["id"].as_str().unwrap().to_owned();

    let mut baselines = Vec::new();
    let mut seen_seqs = Vec::new();
    let mut last_notice_seq = 0u64;
    let mut pending_ids = vec![first_id, second_id, third_id];
    tokio::time::timeout(Duration::from_secs(30), async {
        while !pending_ids.is_empty() {
            match watcher.next().await.expect("watcher stream open") {
                Message::Response { id, result } => {
                    let pos = pending_ids
                        .iter()
                        .position(|pending| *pending == id)
                        .unwrap_or_else(|| panic!("unexpected response id {id}"));
                    pending_ids.remove(pos);
                    let reply = result.expect("overlapping subscribe succeeds");
                    let baseline = reply["seq"].as_u64().unwrap();
                    assert!(
                        baseline >= last_notice_seq,
                        "notice seq {last_notice_seq} arrived before overlapping subscribe baseline {baseline}"
                    );
                    baselines.push(baseline);
                }
                Message::Notice { method, params } if method == "schedule.changed" => {
                    let seq = params["seq"].as_u64().unwrap();
                    assert!(
                        seq > last_notice_seq,
                        "notices during overlapping subscribe must strictly increase: prev={last_notice_seq}, notice={params}"
                    );
                    last_notice_seq = seq;
                    seen_seqs.push(seq);
                }
                Message::Notice { .. } => {}
            }
        }
    })
    .await
    .expect("all overlapping subscribe replies arrive");

    assert_eq!(baselines.len(), 3);
    assert!(
        baselines.windows(2).all(|pair| pair[0] <= pair[1]),
        "overlapping subscribe baselines must be non-decreasing: {baselines:?}"
    );
    assert!(
        seen_seqs.windows(2).all(|pair| pair[0] < pair[1]),
        "notices during overlapping subscribe must strictly increase: {seen_seqs:?}"
    );

    controller
        .typed::<Value>(
            "schedule.set_enabled",
            json!({"job_id": job_id, "enabled": false}),
        )
        .await
        .unwrap();

    let mut last_seq = seen_seqs.last().copied().unwrap_or(0);
    tokio::time::timeout(Duration::from_secs(30), async {
        while last_seq < 2 {
            let notice = next_schedule_changed(&mut watcher).await;
            assert_eq!(notice["kind"], json!("jobs"), "{notice}");
            let seq = notice["seq"].as_u64().unwrap();
            assert!(
                seq > last_seq,
                "post-overlap notices must strictly increase: prev={last_seq}, notice={notice}"
            );
            last_seq = seq;
        }
    })
    .await
    .expect("post-overlap mutation delivers notification");
    assert_eq!(last_seq, 2);
    assert_no_schedule_changed(&mut watcher, "overlapping subscribes stay deduplicated").await;

    let unsub: Value = watcher
        .typed("schedule.unsubscribe", json!({}))
        .await
        .unwrap();
    assert_eq!(unsub, json!({"unsubscribed": true}));
    controller
        .typed::<Value>(
            "schedule.set_enabled",
            json!({"job_id": job_id, "enabled": true}),
        )
        .await
        .unwrap();
    assert_no_schedule_changed(&mut watcher, "single unsubscribe clears overlapped sub").await;

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repeat_subscription_under_concurrent_writes_keeps_reply_ahead_of_newer_notices() {
    let home = home();
    let server = start(home.path(), Arc::new(Script::default())).await;
    let mut watcher = connect(&server).await;
    let mut controller = connect(&server).await;

    let saved: Value = controller
        .typed(
            "schedule.save",
            json!({"job": {
                "name": "repeat-order",
                "schedule": {"at": "2030-01-01T00:00:00Z"},
                "prompt": "Check repeat subscribe ordering.",
                "target": {"kind": "launch", "cwd": home.path()}
            }}),
        )
        .await
        .unwrap();
    let job_id = saved["job"]["id"].as_str().unwrap().to_owned();

    let initial: Value = watcher
        .typed("schedule.subscribe", json!({}))
        .await
        .unwrap();
    let mut last_notice_seq = 0u64;
    let mut last_baseline = initial["seq"].as_u64().unwrap();

    let mutations = 24usize;
    let writer_job_id = job_id.clone();
    let writer = tokio::spawn(async move {
        for step in 0..mutations {
            controller
                .typed::<Value>(
                    "schedule.set_enabled",
                    json!({"job_id": writer_job_id, "enabled": step % 2 == 1}),
                )
                .await
                .unwrap();
        }
        controller
    });

    for round in 0..12usize {
        let mut subscribe_ids = Vec::new();
        let mut unsubscribe_ids = Vec::new();
        subscribe_ids.push(watcher.send("schedule.subscribe", json!({})).await.unwrap());
        if round % 3 == 0 {
            unsubscribe_ids.push(
                watcher
                    .send("schedule.unsubscribe", json!({}))
                    .await
                    .unwrap(),
            );
        }
        subscribe_ids.push(watcher.send("schedule.subscribe", json!({})).await.unwrap());

        tokio::time::timeout(Duration::from_secs(30), async {
            while !subscribe_ids.is_empty() || !unsubscribe_ids.is_empty() {
                match watcher.next().await.expect("watcher stream open") {
                    Message::Response { id, result } => {
                        let reply = result.expect("subscribe/unsubscribe succeeds");
                        if let Some(pos) = subscribe_ids.iter().position(|pending| *pending == id) {
                            subscribe_ids.remove(pos);
                            let baseline = reply["seq"].as_u64().unwrap();
                            assert!(
                                baseline >= last_notice_seq,
                                "round {round}: notice seq {last_notice_seq} overtook repeat subscribe reply baseline {baseline}"
                            );
                            assert!(
                                baseline >= last_baseline,
                                "round {round}: baseline regressed from {last_baseline} to {baseline}"
                            );
                            last_baseline = baseline;
                        } else if let Some(pos) =
                            unsubscribe_ids.iter().position(|pending| *pending == id)
                        {
                            unsubscribe_ids.remove(pos);
                        } else {
                            panic!("unexpected response id {id}");
                        }
                    }
                    Message::Notice { method, params } if method == "schedule.changed" => {
                        let seq = params["seq"].as_u64().unwrap();
                        assert!(
                            seq > last_notice_seq,
                            "round {round}: notices must strictly increase: prev={last_notice_seq}, notice={params}"
                        );
                        last_notice_seq = seq;
                    }
                    Message::Notice { .. } => {}
                }
            }
        })
        .await
        .expect("repeat subscribe round settles");
    }

    let mut controller = writer.await.unwrap();
    let final_sub_id = watcher.send("schedule.subscribe", json!({})).await.unwrap();
    let final_baseline = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match watcher.next().await.expect("watcher stream open") {
                Message::Response { id, result } if id == final_sub_id => {
                    let reply = result.expect("final subscribe succeeds");
                    let baseline = reply["seq"].as_u64().unwrap();
                    assert!(
                        baseline >= last_notice_seq,
                        "final subscribe: notice seq {last_notice_seq} overtook baseline {baseline}"
                    );
                    assert!(baseline >= last_baseline);
                    break baseline;
                }
                Message::Notice { method, params } if method == "schedule.changed" => {
                    let seq = params["seq"].as_u64().unwrap();
                    assert!(
                        seq > last_notice_seq,
                        "drain before final subscribe: notices must strictly increase: prev={last_notice_seq}, notice={params}"
                    );
                    last_notice_seq = seq;
                }
                Message::Notice { .. } | Message::Response { .. } => {}
            }
        }
    })
    .await
    .expect("final subscribe reply arrives");

    controller
        .typed::<Value>(
            "schedule.set_enabled",
            json!({"job_id": job_id, "enabled": false}),
        )
        .await
        .unwrap();
    let after_stress = next_schedule_changed(&mut watcher).await;
    let after_seq = after_stress["seq"].as_u64().unwrap();
    assert!(
        after_seq > final_baseline && after_seq > last_notice_seq,
        "post-stress notice must follow final baseline {final_baseline} and last notice {last_notice_seq}: {after_stress}"
    );
    assert_no_schedule_changed(&mut watcher, "single active subscription after stress").await;

    server.shutdown();
    server.join().await.unwrap();
}
