use super::*;

#[path = "images/overlap.rs"]
mod overlap;

const MISSING_IMAGE: &str = "[Image omitted: the stored file could not be read.]";

async fn advance_clock(seconds: u64) {
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(seconds)).await;
    tokio::time::resume();
}

fn stored_photo(id: &str) -> Value {
    json!({"type":"image","source":{"type":"file","fileId":id,"mediaType":"image/png"}})
}

#[tokio::test]
async fn tool_images_share_one_deadline_before_idle_without_blocking_other_sessions() {
    for outcome in ["success", "timeout", "failure"] {
        let (mut h, mut c) = open(false).await;
        add_other(&mut h, &mut c).await;
        let id = open_command(&mut h, &c).await;
        let content = json!([stored_photo("one"), stored_photo("two"),
            {"type":"text","text":"caption"}]);
        c.event("main", result(13, content, false));
        let first = c.call("attachment.read").await;
        c.event("main", turn("turn", 14, Some("done")));
        other_event(&c, turn("other", 9, None));
        let other = h.frame().await;
        assert_eq!(other["params"]["sessionId"], "other", "{other}");
        assert_eq!(other["params"]["update"]["state"], "running");
        advance_clock(6).await;
        c.ok(&first, json!({"data":"AQID","eof":false}));
        c.answer("attachment.read", json!({"data":"","eof":true}))
            .await;
        let second = c.call("attachment.read").await;
        assert_eq!(second["params"]["fileId"], "two");
        if outcome == "timeout" {
            advance_clock(5).await;
        } else if outcome == "failure" {
            c.reject(&second, "missing");
        } else {
            c.ok(&second, json!({"data":"BAUG","eof":false}));
            c.answer("attachment.read", json!({"data":"","eof":true}))
                .await;
        }
        let call = tokio::time::timeout(Duration::from_secs(2), update(&mut h, "tool_call_update"))
            .await
            .unwrap();
        assert_eq!(call["toolCallId"], id);
        assert_eq!(call["status"], "completed");
        assert_eq!(call["content"][0]["content"]["data"], "AQID");
        if outcome != "success" {
            assert_eq!(call["content"][1]["content"]["text"], MISSING_IMAGE);
        } else {
            assert_eq!(call["content"][1]["content"]["data"], "BAUG");
        }
        assert_eq!(call["content"][2]["content"]["text"], "caption");
        assert_eq!(
            update(&mut h, "state_update").await["stopReason"],
            "end_turn"
        );
        h.finish().await;
    }
}

#[tokio::test]
async fn queued_tool_photo_uses_the_time_spent_behind_another_result() {
    let (mut h, mut c) = open(false).await;
    open_command(&mut h, &c).await;
    c.event("main", result(11, json!([stored_photo("one")]), false));
    let read = c.call("attachment.read").await;
    let mut next = result(12, json!([stored_photo("two")]), false);
    next["data"]["results"][0]["call_id"] = json!("b");
    c.event("main", next);
    c.event("main", turn("turn", 13, Some("done")));
    assert!(drain_updates(&mut h, &mut c).await.is_empty());
    advance_clock(6).await;
    complete_image(&mut c, &read, "AQID").await;
    let first = update(&mut h, "tool_call_update").await;
    assert_eq!(first["content"][0]["content"]["data"], "AQID");
    assert_eq!(c.call("attachment.read").await["params"]["fileId"], "two");
    advance_clock(5).await;
    let card = tokio::time::timeout(Duration::from_secs(2), update(&mut h, "tool_call_update"))
        .await
        .unwrap();
    assert_eq!(card["content"][0]["content"]["text"], MISSING_IMAGE);
    assert_eq!(h.state("idle").await["stopReason"], "end_turn");
    h.finish().await;
}

#[tokio::test]
async fn background_task_image_does_not_hold_the_foreground_turn() {
    let (mut h, mut c) = open(false).await;
    let id = open_command(&mut h, &c).await;
    c.event("main", started(11));
    h.state("running").await;
    let mut exit = ended(12, false);
    exit["data"]["result"]["content"] = json!([stored_photo("background")]);
    c.event("main", exit);
    let read = c.call("attachment.read").await;
    c.event("main", turn("turn", 13, Some("cancelled")));
    let states = drain_updates(&mut h, &mut c).await;
    let reasons: Vec<_> = states
        .iter()
        .filter(|u| u["state"] == "idle")
        .map(|u| u["stopReason"].clone())
        .collect();
    assert_eq!(reasons, [json!("cancelled")], "{states:?}");
    complete_image(&mut c, &read, "AQID").await;
    let card = update(&mut h, "tool_call_update").await;
    assert_eq!(card["toolCallId"], id);
    assert_eq!(card["content"][0]["content"]["data"], "AQID");
    assert!(
        drain_updates(&mut h, &mut c)
            .await
            .iter()
            .all(|u| u["stopReason"].is_null())
    );
    h.finish().await;
}

#[tokio::test]
async fn online_refresh_restarts_the_whole_tool_image_budget() {
    let (mut h, mut c) = open(false).await;
    let id = open_command(&mut h, &c).await;
    c.event(
        "main",
        result(11, json!([stored_photo("one"), stored_photo("two")]), false),
    );
    let read = c.call("attachment.read").await;
    assert_eq!(complete_image(&mut c, &read, "AQID").await, "one");
    assert_eq!(c.call("attachment.read").await["params"]["fileId"], "two");
    advance_clock(6).await;
    c.event("main", changed("child", 14));
    c.event("child", configured_event(8, "test", "model"));
    c.switched("child").await;
    c.switched("child").await;
    updates_until(&mut h, |u| u["sessionUpdate"] == "notice").await;
    let retry = c.call("attachment.read").await;
    assert_eq!(retry["params"], read["params"]);
    advance_clock(5).await;
    let second = tokio::select! {
        read = async {
            complete_image(&mut c, &retry, "AQID").await;
            c.call("attachment.read").await
        } => read,
        early = h.frame() => panic!("expected a second image read, got {early}"),
    };
    assert_eq!(second["params"]["fileId"], "two");
    c.reject(&second, "missing");
    let card = update(&mut h, "tool_call_update").await;
    assert_eq!(card["toolCallId"], id);
    assert_eq!(card["content"][0]["content"]["data"], "AQID");
    assert_eq!(card["content"][1]["content"]["text"], MISSING_IMAGE);
    h.finish().await;
}

#[tokio::test]
async fn reconnect_restarts_the_whole_tool_image_budget() {
    let (mut h, mut c) = open(false).await;
    let id = open_command(&mut h, &c).await;
    c.event(
        "main",
        result(13, json!([stored_photo("one"), stored_photo("two")]), false),
    );
    let first = c.call("attachment.read").await;
    assert_eq!(complete_image(&mut c, &first, "AQID").await, "one");
    assert_eq!(c.call("attachment.read").await["params"]["fileId"], "two");
    let gap = reconnect_read(&mut c, "fixture", 13).await;
    advance_clock(11).await;
    mark_history_end("session");
    c.ok(&gap, page(13, json!([])));
    update(&mut h, "session_info_update").await;
    h.history_complete().await;
    for (file, data) in [("one", "AQID"), ("two", "BAUG")] {
        let read = tokio::select! {
            read = c.call("attachment.read") => read,
            early = h.frame() => panic!("expected a fresh read for {file}, got {early}"),
        };
        assert_eq!(complete_image(&mut c, &read, data).await, file);
    }
    let card = update(&mut h, "tool_call_update").await;
    assert_eq!(card["toolCallId"], id);
    assert_eq!(card["content"][0]["content"]["data"], "AQID");
    assert_eq!(card["content"][1]["content"]["data"], "BAUG");
    h.finish().await;
}

#[tokio::test]
async fn interrupted_image_wait_preserves_the_reason_before_other_work() {
    for interruption in [
        "turn",
        "compaction",
        "command",
        "branch",
        "refresh",
        "replay",
        "disconnect",
        "close",
        "closed",
    ] {
        let (mut h, mut c) = open(false).await;
        let id = open_command(&mut h, &c).await;
        c.event("main", result(11, json!([stored_photo("photo")]), false));
        let mut read = c.call("attachment.read").await;
        c.event("main", turn("turn", 12, Some("cancelled")));
        assert!(drain_updates(&mut h, &mut c).await.is_empty());
        match interruption {
            "turn" => c.event("main", turn("second", 13, None)),
            "compaction" => {
                c.event("main", compact_command(13));
                c.event("main", compacting(14));
            }
            "command" => h.unkeyed(3, "/compact").await,
            "branch" | "refresh" => c.event("main", changed("child", 13)),
            "replay" => h.request(3, "session/resume", replay()).await,
            "disconnect" => {
                let gap = reconnect_read(&mut c, "fixture", 12).await;
                mark_history_end("session");
                c.ok(&gap, page(12, json!([])));
            }
            "close" => {
                h.request(3, "session/close", json!({"sessionId":"session"}))
                    .await
            }
            "closed" => close_externally(&c),
            _ => unreachable!(),
        }
        assert_eq!(
            update(&mut h, "state_update").await["stopReason"],
            "cancelled",
            "{interruption}"
        );
        match interruption {
            "turn" | "compaction" | "command" => {
                let command = if interruption == "command" {
                    let call = c.call("session.context.compact").await;
                    h.answer(3).await;
                    Some(call)
                } else {
                    None
                };
                h.state("running").await;
                if let Some(call) = command {
                    c.ok(
                        &call,
                        json!({"status":"skipped","reason":"below_threshold"}),
                    );
                } else if interruption == "turn" {
                    c.event("main", turn("second", 14, Some("done")));
                } else {
                    c.event("main", compacted(15, 14, "completed"));
                }
                assert_eq!(h.state("idle").await["stopReason"], "end_turn");
            }
            "branch" | "refresh" => {
                if interruption == "refresh" {
                    c.event("child", configured_event(8, "test", "model"));
                    c.switched("child").await;
                }
                c.switched("child").await;
                updates_until(&mut h, |u| u["sessionUpdate"] == "notice").await;
            }
            "replay" => {
                c.answer("session.attach", json!({"sequence":12})).await;
                c.directory("main").await;
                let history = c.call("session.history").await;
                complete_image(&mut c, &read, "AQID").await;
                c.reject(&history, "service_reloading");
                assert!(h.frame().await["error"].is_object());
            }
            "disconnect" => {
                h.updates_before_history_end().await;
                read = c.call("attachment.read").await;
            }
            "close" => {
                c.directory("main").await;
                c.clients(2).await;
                assert_eq!(c.next_method().await, "session.detach");
            }
            _ => {}
        }
        if interruption == "refresh" {
            read = c.call("attachment.read").await;
        }
        if !matches!(interruption, "close" | "closed" | "replay") {
            complete_image(&mut c, &read, "AQID").await;
        }
        let card = update(&mut h, "tool_call_update").await;
        assert_eq!(card["toolCallId"], id);
        assert_eq!(card["status"], "completed");
        if interruption == "close" {
            assert_eq!(h.frame().await["id"], 3);
        }
        assert!(
            drain_updates(&mut h, &mut c).await.is_empty(),
            "{interruption}"
        );
        h.finish().await;
    }
}

#[tokio::test]
async fn a_stalled_user_image_cannot_extend_a_tool_deadline() {
    let (mut h, mut c) = held_images(1).await;
    let user = c.call("attachment.read").await;
    let id = open_command(&mut h, &c).await;
    c.event("main", result(11, json!([stored_photo("tool")]), true));
    c.event("main", turn("turn", 12, Some("cancelled")));
    assert!(drain_updates(&mut h, &mut c).await.is_empty());
    advance_clock(11).await;
    let card = update(&mut h, "tool_call_update").await;
    assert_eq!(card["toolCallId"], id);
    assert_eq!(card["status"], "failed");
    assert_eq!(card["content"][0]["content"]["text"], MISSING_IMAGE);
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    complete_image(&mut c, &user, "AQID").await;
    update(&mut h, "user_message").await;
    h.finish().await;
}

#[tokio::test]
async fn a_tool_result_that_needs_the_whole_queue_precedes_idle() {
    for (success, early_end) in [(false, true), (true, true), (false, false)] {
        let (mut h, mut c) = open(false).await;
        let id = open_command(&mut h, &c).await;
        let count = if success { 511 } else { 1020 };
        let mut blocks = vec![json!({"type":"text","text":"x".repeat(16 * 1024)}); count];
        let mut end = turn("turn", 12, Some("done"));
        if success {
            end["data"] = json!({"turn_id":"turn","status":"failed","error":"e".repeat(1024)});
        } else {
            blocks.push(json!({"type":"text","text":"x".repeat(8975)}));
        }
        let photo = blocks.len();
        blocks.push(stored_photo("photo"));
        let clock = freeze_backlog_time();
        c.event("main", result(11, Value::Array(blocks), false));
        let mut read = c.call("attachment.read").await;
        if early_end {
            c.event("main", end.clone());
            assert!(drain_updates(&mut h, &mut c).await.is_empty());
        }
        let encoded_len = 6_282_216 / 3 * 4;
        if success {
            for chunk in "A".repeat(encoded_len).as_bytes().chunks(64 * 1024) {
                c.ok(
                    &read,
                    json!({"data":str::from_utf8(chunk).unwrap(),"eof":false}),
                );
                read = c.call("attachment.read").await;
            }
            c.ok(&read, json!({"data":"","eof":true}));
        } else {
            c.reject(&read, "missing");
        }
        let start = timeout_at(h.deadline, h.peer.fill_buf())
            .await
            .unwrap()
            .unwrap();
        assert!(!start.is_empty());
        let barrier = if early_end {
            None
        } else {
            c.event("main", end);
            h.request(3, "session/list", json!({})).await;
            Some(c.call("session.list").await)
        };
        let card = update(&mut h, "tool_call_update").await;
        clock.abort();
        tokio::time::resume();
        assert_eq!(card["toolCallId"], id);
        assert_eq!(card["status"], "completed");
        let image = &card["content"][photo]["content"];
        if success {
            assert_eq!(image["data"].as_str().unwrap().len(), encoded_len);
        } else {
            assert_eq!(image["text"], MISSING_IMAGE);
        }
        let idle = update(&mut h, "state_update").await;
        assert_eq!(idle["state"], "idle");
        assert_eq!(
            idle["stopReason"],
            if success { "error" } else { "end_turn" }
        );
        if let Some(list) = barrier {
            c.ok(&list, json!([]));
            assert_eq!(h.frame().await["id"], 3);
        }
        assert!(drain_updates(&mut h, &mut c).await.is_empty());
        h.finish().await;
    }
}

pub(super) async fn add_other(h: &mut Harness, c: &mut Controls) {
    h.request(3, "session/new", json!({"cwd":"/tmp"})).await;
    c.answer("session.create", json!({"sessionId":"other"}))
        .await;
    c.attach("main").await;
    assert_eq!(h.reply(3).await["result"]["sessionId"], "other");
}

pub(super) fn other_event(c: &Controls, event: Value) {
    c.frames
        .send(json!({"jsonrpc":"2.0","method":"session.event","params":{
            "sessionId":"other","branchId":"main","event":event
        }}))
        .unwrap();
}

async fn stall_card(h: &mut Harness, c: &mut Controls) {
    open_command(h, c).await;
    let mut blocks = vec![json!({"type":"text","text":"x".repeat(16 * 1024)}); 1020];
    blocks.push(json!({"type":"text","text":"x".repeat(8975)}));
    blocks.push(stored_photo("photo"));
    c.event("main", result(11, Value::Array(blocks), false));
    let read = c.call("attachment.read").await;
    c.event("main", turn("turn", 12, Some("cancelled")));
    assert!(drain_updates(h, c).await.is_empty());
    c.reject(&read, "missing");
    let start = timeout_at(h.deadline, h.peer.fill_buf())
        .await
        .unwrap()
        .unwrap();
    assert!(!start.is_empty());
}

async fn read_cancelled_card(h: &mut Harness) {
    let card = update(h, "tool_call_update").await;
    assert_eq!(card["status"], "completed");
    assert_eq!(card["content"][1021]["content"]["text"], MISSING_IMAGE);
    let frame = h.frame().await;
    assert_eq!(frame["params"]["sessionId"], "session");
    let idle = &frame["params"]["update"];
    assert_eq!(idle["sessionUpdate"], "state_update");
    assert_eq!(idle["state"], "idle");
    assert_eq!(idle["stopReason"], "cancelled");
}

#[tokio::test]
async fn a_large_card_preserves_local_command_order() {
    let (mut h, mut c) = open(false).await;
    let clock = freeze_backlog_time();
    stall_card(&mut h, &mut c).await;
    h.unkeyed(3, "/compact").await;
    c.answer(
        "session.context.compact",
        json!({"status":"skipped","reason":"below_threshold"}),
    )
    .await;
    h.request(4, "session/list", json!({})).await;
    let list = c.call("session.list").await;
    read_cancelled_card(&mut h).await;
    clock.abort();
    tokio::time::resume();
    assert!(h.answer(3).await["result"]["messageId"].is_string());
    assert_eq!(update(&mut h, "state_update").await["state"], "running");
    assert_eq!(
        update(&mut h, "state_update").await["stopReason"],
        "end_turn"
    );
    c.ok(&list, json!([]));
    assert_eq!(h.frame().await["id"], 4);
    assert!(drain_updates(&mut h, &mut c).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn a_large_card_leaves_room_for_another_session() {
    let (mut h, mut c) = open(false).await;
    add_other(&mut h, &mut c).await;
    let clock = freeze_backlog_time();
    stall_card(&mut h, &mut c).await;
    c.event("main", turn("next", 13, None));
    other_event(&c, turn("other", 9, None));
    let mut next = result(14, json!([stored_photo("second")]), false);
    next["data"]["turn_id"] = json!("next");
    next["data"]["results"][0]["call_id"] = json!("b");
    c.event("main", next);
    let second = c.call("attachment.read").await;
    assert_eq!(second["params"]["fileId"], "second");
    c.event("main", turn("next", 15, Some("done")));
    h.request(4, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    complete_image(&mut c, &second, "AQID").await;
    read_cancelled_card(&mut h).await;
    clock.abort();
    tokio::time::resume();
    for id in ["session", "other"] {
        let frame = h.frame().await;
        assert_eq!(frame["params"]["sessionId"], id);
        assert_eq!(frame["params"]["update"]["state"], "running");
    }
    assert_eq!(h.frame().await["id"], 4);
    let card = update(&mut h, "tool_call_update").await;
    assert_eq!(card["content"][0]["content"]["data"], "AQID");
    assert_eq!(
        update(&mut h, "state_update").await["stopReason"],
        "end_turn"
    );
    assert!(drain_updates(&mut h, &mut c).await.is_empty());
    h.finish().await;
}

async fn close_with_large_card(external: bool) {
    let (mut h, mut c) = open(false).await;
    let clock = freeze_backlog_time();
    stall_card(&mut h, &mut c).await;
    if external {
        h.request(3, "session/list", json!({})).await;
        let list = c.call("session.list").await;
        close_externally(&c);
        c.ok(&list, json!([]));
    } else {
        h.request(3, "session/close", json!({"sessionId":"session"}))
            .await;
        c.directory("main").await;
        c.clients(2).await;
        assert_eq!(c.next_method().await, "session.detach");
    }
    h.request(4, "session/list", json!({})).await;
    let list = c.call("session.list").await;
    read_cancelled_card(&mut h).await;
    clock.abort();
    tokio::time::resume();
    let reply = h.frame().await;
    assert_eq!(reply["id"], 3);
    assert!(reply["error"].is_null(), "{reply}");
    c.ok(&list, json!([]));
    assert_eq!(h.frame().await["id"], 4);
    assert!(drain_updates(&mut h, &mut c).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn a_shared_session_close_preserves_the_large_card_ending() {
    close_with_large_card(false).await;
}

#[tokio::test]
async fn an_external_close_preserves_the_large_card_ending() {
    close_with_large_card(true).await;
}

#[tokio::test]
async fn a_failed_replay_after_a_large_card_keeps_live_images() {
    let (mut h, mut c) = open(false).await;
    let clock = freeze_backlog_time();
    stall_card(&mut h, &mut c).await;
    let history = begin(&mut h, &mut c, 3).await;
    let mut input = message("live", 13);
    input["data"]["user"]["content"] =
        json!([{"type":"text","text":"caption"},stored_photo("live")]);
    c.event("main", input);
    c.event("main", terminal("live", 14, "applied"));
    h.request(4, "session/list", json!({})).await;
    let list = c.call("session.list").await;
    c.ok(&list, json!([]));
    c.reject(&history, "service_reloading");
    let image = c.call("attachment.read").await;
    complete_image(&mut c, &image, "AQID").await;
    read_cancelled_card(&mut h).await;
    clock.abort();
    tokio::time::resume();
    assert_eq!(h.frame().await["id"], 4);
    assert_eq!(h.frame().await["error"]["code"], -32001);
    let initial = update(&mut h, "user_message").await;
    assert_eq!(initial["content"][0]["text"], "caption");
    let live = update(&mut h, "user_message").await;
    assert_eq!(live["messageId"], "live");
    assert_eq!(live["content"][0]["text"], "caption");
    assert_eq!(live["content"][1]["data"], "AQID");
    assert!(drain_updates(&mut h, &mut c).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn an_unencodable_tool_result_releases_idle() {
    let (mut h, mut c) = open(false).await;
    open_command(&mut h, &c).await;
    let mut blocks = vec![json!({"type":"text","text":"x".repeat(16 * 1024)}); 1021];
    blocks.push(stored_photo("photo"));
    c.event("main", result(11, Value::Array(blocks), false));
    let read = c.call("attachment.read").await;
    c.event("main", turn("turn", 12, Some("cancelled")));
    assert!(drain_updates(&mut h, &mut c).await.is_empty());
    c.reject(&read, "missing");
    assert_eq!(
        update(&mut h, "state_update").await["stopReason"],
        "cancelled"
    );
    assert!(drain_updates(&mut h, &mut c).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn replay_replaces_a_pending_image_without_repeating_the_ending() {
    let (mut h, mut c) = open(false).await;
    let id = open_command(&mut h, &c).await;
    let photo = result(11, json!([stored_photo("photo")]), false);
    let end = turn("turn", 12, Some("cancelled"));
    c.event("main", photo.clone());
    let live = c.call("attachment.read").await;
    c.event("main", end.clone());
    assert!(drain_updates(&mut h, &mut c).await.is_empty());
    let history = begin(&mut h, &mut c, 3).await;
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    c.ok(
        &history,
        page(
            12,
            json!([turn("turn", 9, None), command_call(), photo, end]),
        ),
    );
    let replay = c.call("attachment.read").await;
    complete_image(&mut c, &replay, "AQID").await;
    c.directory("main").await;
    let card = update(&mut h, "tool_call_update").await;
    assert_eq!(card["toolCallId"], id);
    assert_eq!(card["content"][0]["content"]["data"], "AQID");
    update(&mut h, "replay_complete").await;
    assert!(h.state("idle").await["stopReason"].is_null());
    assert_eq!(h.frame().await["id"], 3);
    c.reject(&live, "missing");
    assert!(drain_updates(&mut h, &mut c).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn idle_follows_both_tool_results_when_output_is_backed_up() {
    let (mut h, mut c) = open(false).await;
    open_command(&mut h, &c).await;
    let clock = freeze_backlog_time();
    c.event("main", result(11, json!([stored_photo("first")]), false));
    let first = c.call("attachment.read").await;
    let mut next = result(12, json!([stored_photo("second")]), false);
    next["data"]["results"][0]["call_id"] = json!("b");
    c.event("main", next);
    c.event("main", turn("turn", 13, Some("done")));
    assert!(drain_updates(&mut h, &mut c).await.is_empty());
    let data = "A".repeat(7 * 1024 * 1024);
    complete_image(&mut c, &first, &data).await;
    let second = c.call("attachment.read").await;
    complete_image(&mut c, &second, &data).await;
    for _ in 0..2 {
        let card = update(&mut h, "tool_call_update").await;
        assert_eq!(
            card["content"][0]["content"]["data"]
                .as_str()
                .unwrap()
                .len(),
            data.len()
        );
    }
    clock.abort();
    tokio::time::resume();
    assert_eq!(h.state("idle").await["stopReason"], "end_turn");
    h.finish().await;
}

#[tokio::test]
async fn a_pending_tool_image_does_not_mask_a_turn_permission() {
    let (mut h, mut c) = open(false).await;
    open_command(&mut h, &c).await;
    c.event("main", result(11, json!([stored_photo("photo")]), false));
    let read = c.call("attachment.read").await;
    c.frames
        .send(
            json!({"jsonrpc":"2.0","method":"approval.request","params":{
                "sessionId":"session","branchId":"main","requestId":"approval","env":"local",
                "source":{"kind":"turn","turn_id":"turn"},"call":{"name":"shell","input":{}},
                "reason":"Needs review"
            }}),
        )
        .unwrap();
    let mut frames = [h.frame().await, h.frame().await];
    frames.sort_by_key(|f| f["method"] == "session/update");
    assert_eq!(frames[0]["method"], "session/request_permission");
    assert_eq!(frames[1]["params"]["update"]["state"], "requires_action");
    c.event("main", turn("turn", 12, Some("cancelled")));
    assert_eq!(h.frame().await["method"], "$/cancel_request");
    advance_clock(5).await;
    let updates = drain_updates(&mut h, &mut c).await;
    assert_eq!(updates.len(), 1, "{updates:?}");
    assert_eq!(updates[0]["state"], "running");
    c.reject(&read, "missing");
    update(&mut h, "tool_call_update").await;
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    h.finish().await;
}

async fn deferred_ending_behind_another_card(resume: bool) {
    let (mut h, mut c) = open(false).await;
    add_other(&mut h, &mut c).await;
    other_event(&c, turn("turn", 9, None));
    h.state("running").await;
    other_event(&c, command_call());
    let pending = update(&mut h, "tool_call_update").await;
    assert_eq!(pending["status"], "pending");
    let clock = freeze_backlog_time();
    other_event(&c, result(11, json!([stored_photo("small")]), false));
    let small = c.call("attachment.read").await;
    other_event(&c, turn("turn", 12, Some("cancelled")));
    assert!(drain_updates(&mut h, &mut c).await.is_empty());

    stall_card(&mut h, &mut c).await;
    if resume {
        let mut request = replay();
        request["sessionId"] = json!("other");
        h.request(4, "session/resume", request).await;
        c.answer("session.attach", json!({"sequence":12})).await;
        c.directory("main").await;
        let history = c.call("session.history").await;
        c.reject(&history, "service_reloading");
    } else {
        other_event(&c, turn("next", 13, None));
    }
    h.request(5, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    complete_image(&mut c, &small, "AQID").await;
    read_cancelled_card(&mut h).await;
    clock.abort();
    tokio::time::resume();
    let ending = h.frame().await;
    assert_eq!(ending["params"]["sessionId"], "other");
    assert_eq!(ending["params"]["update"]["state"], "idle");
    assert_eq!(ending["params"]["update"]["stopReason"], "cancelled");
    let frame = h.frame().await;
    if resume {
        assert_eq!(frame["id"], 4);
        assert_eq!(frame["error"]["code"], -32001);
    } else {
        assert_eq!(frame["params"]["sessionId"], "other");
        assert_eq!(frame["params"]["update"]["state"], "running");
    }
    assert_eq!(h.frame().await["id"], 5);
    let card = update(&mut h, "tool_call_update").await;
    assert_eq!(card["toolCallId"], pending["toolCallId"]);
    assert_eq!(card["content"][0]["content"]["data"], "AQID");
    assert!(drain_updates(&mut h, &mut c).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn another_session_can_release_its_ending_on_turn_start() {
    deferred_ending_behind_another_card(false).await;
}

#[tokio::test]
async fn another_session_can_release_its_ending_on_replay() {
    deferred_ending_behind_another_card(true).await;
}

#[tokio::test]
async fn a_large_card_still_bounds_subsequent_output() {
    let (mut h, mut c) = open(false).await;
    let clock = freeze_backlog_time();
    stall_card(&mut h, &mut c).await;
    let text = "x".repeat(1024 * 1024);
    for seq in 13..16 {
        c.event("main", delta(seq, "text", &text));
    }
    h.request(3, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    c.event("main", delta(16, "text", &text));
    clock.abort();
    tokio::time::resume();
    let error = timeout_at(h.deadline, &mut h.finished)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    let error = error
        .downcast_ref::<agent_client_protocol::Error>()
        .unwrap();
    assert_eq!(json!(error.code), -32001);
    assert!(error.message.contains("reliable output exceeds"), "{error}");
    h.dispose().await;
    h.root.shutdown().await.unwrap();
    timeout_at(h.deadline, h.server).await.unwrap().unwrap();
}
