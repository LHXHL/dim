use super::*;

async fn hold_result(c: &mut Controls, large: bool) -> Value {
    let mut content = vec![stored_photo("photo")];
    if large {
        content.extend(vec![
            json!({"type":"text","text":"x".repeat(16 * 1024)});
            832
        ]);
    }
    c.event("main", result(11, Value::Array(content), false));
    c.call("attachment.read").await
}

fn ending(seq: u64, status: &str) -> Value {
    let mut end = turn("turn", seq, Some(status));
    if status == "failed" {
        end["data"] = json!({"turn_id":"turn","status":"failed","error":"turn failed"});
    }
    end
}

async fn read_result(h: &mut Harness, c: &mut Controls, read: &Value) {
    complete_image(c, read, "AQID").await;
    let card = update(h, "tool_call_update").await;
    assert_eq!(card["status"], "completed");
    assert_eq!(card["content"][0]["content"]["data"], "AQID");
}

async fn final_idle(mut h: Harness, mut c: Controls, reason: &str) {
    let idle = update(&mut h, "state_update").await;
    assert_eq!(idle["state"], "idle");
    assert_eq!(idle["stopReason"], reason, "{idle}");
    assert!(drain_updates(&mut h, &mut c).await.is_empty());
    h.finish().await;
}

async fn compact_and_image(status: &str, failed: bool, image_first: bool, large: bool) {
    let (mut h, mut c) = open(false).await;
    open_command(&mut h, &c).await;
    let compact = pending_compact(&mut h, &mut c).await;
    let clock = large.then(freeze_backlog_time);
    let read = hold_result(&mut c, large).await;
    c.event("main", ending(12, status));
    assert!(drain_updates(&mut h, &mut c).await.is_empty());
    if image_first {
        read_result(&mut h, &mut c, &read).await;
        assert!(drain_updates(&mut h, &mut c).await.is_empty());
    }
    if failed {
        c.reject(&compact, "compaction_failed");
    } else {
        c.ok(
            &compact,
            json!({"status":"skipped","reason":"below_threshold"}),
        );
    }
    if !image_first {
        assert!(drain_updates(&mut h, &mut c).await.is_empty());
        read_result(&mut h, &mut c, &read).await;
    }
    if let Some(clock) = clock {
        clock.abort();
        tokio::time::resume();
    }
    let reason = match (status, failed) {
        ("failed", _) | (_, true) => "error",
        ("cancelled", _) => "cancelled",
        _ => "end_turn",
    };
    final_idle(h, c, reason).await;
}

#[tokio::test]
async fn a_pending_compact_and_a_tool_image_share_one_ending() {
    for image_first in [true, false] {
        for status in ["done", "cancelled", "failed"] {
            for failed in [false, true] {
                compact_and_image(status, failed, image_first, false).await;
            }
        }
    }
}

#[tokio::test]
async fn a_large_result_precedes_idle_even_with_a_pending_compact() {
    for image_first in [true, false] {
        compact_and_image("cancelled", false, image_first, true).await;
    }
}

async fn assert_no_quota_updates(h: &mut Harness, c: &mut Controls) {
    h.request(90, "session/list", json!({})).await;
    c.answer("session.summaries", json!([])).await;
    assert_eq!(h.frame().await["id"], 90);
}

#[tokio::test]
async fn a_usage_request_can_span_another_clients_tool_result() {
    for image_first in [true, false] {
        let (mut h, mut c, _, _) = open_quota_session().await;
        h.unkeyed(3, "/usage").await;
        c.answer("account.status", json!({"account":{"id":"acct"}}))
            .await;
        let usage = c.call("account.usage").await;
        h.answer(3).await;
        h.state("running").await;
        c.event("main", turn("turn", 9, None));
        c.event("main", command_call());
        assert_eq!(
            update(&mut h, "tool_call_update").await["status"],
            "pending"
        );
        let read = hold_result(&mut c, false).await;
        c.event("main", ending(12, "done"));
        assert_no_quota_updates(&mut h, &mut c).await;
        if image_first {
            read_result(&mut h, &mut c, &read).await;
            assert_no_quota_updates(&mut h, &mut c).await;
        }
        c.ok(&usage, json!({"plan":{"name":"sample"}}));
        update(&mut h, "agent_message").await;
        if !image_first {
            assert_no_quota_updates(&mut h, &mut c).await;
            read_result(&mut h, &mut c, &read).await;
        }
        let idle = update(&mut h, "state_update").await;
        assert_eq!(idle["state"], "idle");
        assert_eq!(idle["stopReason"], "end_turn");
        assert_no_quota_updates(&mut h, &mut c).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn a_manual_compaction_can_start_on_either_side_of_turn_end() {
    for start_first in [true, false] {
        let (mut h, mut c) = open(false).await;
        open_command(&mut h, &c).await;
        let compact = pending_compact(&mut h, &mut c).await;
        let read = hold_result(&mut c, false).await;
        let start = if start_first { 13 } else { 14 };
        if !start_first {
            c.event("main", ending(12, "cancelled"));
        }
        c.event("main", compact_command(start - 1));
        c.event("main", compacting(start));
        assert_eq!(
            update(&mut h, "compaction_update").await["status"],
            "in_progress"
        );
        if start_first {
            c.event("main", ending(14, "cancelled"));
        }
        c.ok(&compact, json!({"status":"completed","sequence":15}));
        assert!(drain_updates(&mut h, &mut c).await.is_empty());
        c.event("main", compacted(15, start, "completed"));
        assert_eq!(
            update(&mut h, "compaction_update").await["status"],
            "completed"
        );
        assert!(drain_updates(&mut h, &mut c).await.is_empty());
        read_result(&mut h, &mut c, &read).await;
        final_idle(h, c, "cancelled").await;
    }

    for (outcome, command) in [
        ("completed", Some(12)),
        ("failed", Some(12)),
        ("completed", None),
    ] {
        let (mut h, mut c) = open(false).await;
        open_command(&mut h, &c).await;
        let compact = pending_compact(&mut h, &mut c).await;
        let read = hold_result(&mut c, false).await;
        c.event("main", compact_command(12));
        c.event("main", ending(13, "cancelled"));
        let reason = if outcome == "failed" {
            c.reject(&compact, "compaction_failed");
            "error"
        } else {
            c.ok(&compact, json!({"status":"completed","sequence":15}));
            "cancelled"
        };
        assert!(drain_updates(&mut h, &mut c).await.is_empty());
        let mut start = compacting(14);
        if let Some(command) = command {
            start["data"]["command"] = json!(command);
        } else {
            start["data"].as_object_mut().unwrap().remove("command");
        }
        c.event("main", start);
        assert_eq!(
            update(&mut h, "compaction_update").await["status"],
            "in_progress"
        );
        c.event("main", compacted(15, 14, outcome));
        assert_eq!(update(&mut h, "compaction_update").await["status"], outcome);
        assert!(drain_updates(&mut h, &mut c).await.is_empty());
        read_result(&mut h, &mut c, &read).await;
        final_idle(h, c, reason).await;
    }
}

#[tokio::test]
async fn a_manual_command_recorded_after_turn_end_releases_idle_before_starting() {
    let (mut h, mut c) = open(false).await;
    open_command(&mut h, &c).await;
    let read = hold_result(&mut c, false).await;
    c.event("main", ending(12, "cancelled"));
    c.event("main", compact_command(13));
    assert!(drain_updates(&mut h, &mut c).await.is_empty());
    let mut start = compacting(14);
    start["data"].as_object_mut().unwrap().remove("command");
    c.event("main", start);
    let idle = update(&mut h, "state_update").await;
    assert_eq!(idle["state"], "idle");
    assert_eq!(idle["stopReason"], "cancelled");
    assert_eq!(
        update(&mut h, "compaction_update").await["status"],
        "in_progress"
    );
    assert_eq!(update(&mut h, "state_update").await["state"], "running");
    read_result(&mut h, &mut c, &read).await;
    c.event("main", compacted(15, 14, "completed"));
    assert_eq!(
        update(&mut h, "compaction_update").await["status"],
        "completed"
    );
    final_idle(h, c, "end_turn").await;
}

#[tokio::test]
async fn a_command_spanning_two_turns_waits_for_both_turns_results() {
    for second_image in [false, true] {
        let (mut h, mut c) = open(false).await;
        open_command(&mut h, &c).await;
        let compact = pending_compact(&mut h, &mut c).await;
        let first = hold_result(&mut c, false).await;
        c.event("main", ending(12, "cancelled"));
        c.event("main", turn("next", 13, None));
        if second_image {
            let mut call = step(
                14,
                "tool-call",
                json!({"calls":[{"id":"b","name":"exec","input":{"command":"test"}}]}),
            );
            call["data"]["turn_id"] = json!("next");
            c.event("main", call);
            assert_eq!(
                update(&mut h, "tool_call_update").await["status"],
                "pending"
            );
            let mut next = result(15, json!([stored_photo("second")]), false);
            next["data"]["call_event_id"] = json!("step-14");
            next["data"]["turn_id"] = json!("next");
            next["data"]["results"][0]["call_id"] = json!("b");
            c.event("main", next);
        }
        c.event("main", turn("next", 16, Some("done")));
        assert!(drain_updates(&mut h, &mut c).await.is_empty());
        c.ok(
            &compact,
            json!({"status":"skipped","reason":"below_threshold"}),
        );
        assert!(drain_updates(&mut h, &mut c).await.is_empty());
        read_result(&mut h, &mut c, &first).await;
        if second_image {
            let second = c.call("attachment.read").await;
            assert_eq!(second["params"]["fileId"], "second");
            assert!(drain_updates(&mut h, &mut c).await.is_empty());
            read_result(&mut h, &mut c, &second).await;
        }
        final_idle(h, c, "cancelled").await;
    }
}

#[tokio::test]
async fn releasing_images_keeps_the_pending_commands_outcome() {
    for action in ["replay", "branch", "close", "disconnect"] {
        let (mut h, mut c) = open(false).await;
        open_command(&mut h, &c).await;
        let compact = pending_compact(&mut h, &mut c).await;
        let read = hold_result(&mut c, false).await;
        c.event("main", ending(12, "cancelled"));
        assert!(drain_updates(&mut h, &mut c).await.is_empty());
        match action {
            "replay" => {
                let history = begin(&mut h, &mut c, 4).await;
                c.reject(&history, "service_reloading");
                assert_eq!(h.frame().await["id"], 4);
            }
            "branch" => {
                c.event("main", changed("child", 13));
                c.switched("child").await;
                let updates = updates_until(&mut h, |u| u["sessionUpdate"] == "notice").await;
                assert!(updates.iter().all(|u| u["state"] != "idle"), "{updates:?}");
            }
            "close" => {
                close_externally(&c);
                assert_eq!(
                    update(&mut h, "tool_call_update").await["status"],
                    "completed"
                );
                final_idle(h, c, "cancelled").await;
                continue;
            }
            "disconnect" => {
                let gap = reconnect_read(&mut c, "fixture", 12).await;
                assert_eq!(update(&mut h, "state_update").await["stopReason"], "error");
                c.ok(&gap, page(12, json!([])));
                let updates =
                    updates_until(&mut h, |u| u["sessionUpdate"] == "config_option_update").await;
                assert!(updates.iter().all(|u| u["state"] != "idle"), "{updates:?}");
                let retry = c.call("attachment.read").await;
                read_result(&mut h, &mut c, &retry).await;
                assert!(drain_updates(&mut h, &mut c).await.is_empty());
                h.finish().await;
                continue;
            }
            _ => unreachable!(),
        }
        c.ok(
            &compact,
            json!({"status":"skipped","reason":"below_threshold"}),
        );
        let idle = update(&mut h, "state_update").await;
        assert_eq!(idle["state"], "idle");
        assert_eq!(
            idle["stopReason"],
            if action == "branch" {
                "end_turn"
            } else {
                "cancelled"
            }
        );
        read_result(&mut h, &mut c, &read).await;
        assert!(drain_updates(&mut h, &mut c).await.is_empty());
        h.finish().await;
    }
}
