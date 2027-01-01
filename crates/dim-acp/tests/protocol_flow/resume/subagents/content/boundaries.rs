use super::*;

pub(super) fn prefix(mut page: Value, next: u64) -> Value {
    page["nextAfter"] = json!(next);
    page["done"] = json!(false);
    page
}

pub(super) async fn replay_one(h: &mut Harness, c: &mut Controls, id: u64) {
    let first = begin(h, c, id).await;
    c.ok(
        &first,
        page(
            10,
            json!([
                collab_request("r", 9, None),
                collab_delivered_ok(10, "r", "m")
            ]),
        ),
    );
    c.directory("main").await;
    if id == 2 {
        c.answer("session.catalog", ownership("m")).await;
    }
}

#[tokio::test]
async fn replay_includes_a_completed_member_from_the_previous_branch() {
    let (mut h, mut c) = running("session").await;
    let child = child_session_id("m");
    let task = mail(1, "queue", "session", "old task");
    head(&mut c, 1, json!([task])).await;
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, &child, "session_message").await;
    c.event(
        "main",
        collab_result(11, "r", "m", json!({"status":"completed"})),
    );
    session_update(&mut h, "session", "state_update").await;
    head(&mut c, 1, json!([])).await;
    session_update(&mut h, &child, "state_update").await;
    session_update(&mut h, "session", "subagent_update").await;
    let tree = tree_with_default(11, 8, "other");
    h.request(3, "session/resume", replay()).await;
    c.answer("session.attach", json!({"sequence":8})).await;
    c.answer("session.branches", tree.clone()).await;
    for cut in [8, 5, 8] {
        c.answer("session.history", page(cut, json!([]))).await;
    }
    c.answer("session.branches", tree).await;
    head(&mut c, 1, json!([task])).await;
    let frames = resume_updates(&mut h, 3).await;
    let mut announced = false;
    let mut seen = false;
    let mut marked = false;
    for f in frames {
        let u = &f["update"];
        if u["sessionId"] == child {
            announced = true;
        }
        if f["sessionId"] == child {
            match u["sessionUpdate"].as_str().unwrap() {
                "session_message" => {
                    assert!(announced && !seen && !marked);
                    assert_eq!(u["content"][0]["text"], "old task");
                    seen = true;
                }
                "replay_complete" => {
                    assert!(seen && !marked);
                    marked = true;
                }
                _ => assert!(marked),
            }
        }
    }
    assert!(marked);
    h.finish().await;
}

#[tokio::test]
async fn failed_replay_page_warns_after_the_child_marker() {
    let (mut h, mut c) = initialized_with(Daemon::ChildHistory).await;
    replay_one(&mut h, &mut c, 2).await;
    let child = child_session_id("m");
    c.answer(
        "session.history.static",
        prefix(
            member_page(2, json!([mail(1, "queue", "session", "first")])),
            1,
        ),
    )
    .await;
    let second = c.call("session.history.static").await;
    c.reject(&second, "history_too_large");
    let mut marked = false;
    let mut shown = false;
    let mut warned = false;
    let mut answered = false;
    while !answered || !warned {
        let f = h.frame().await;
        if f["id"] == 2 {
            assert!(marked && f["result"].is_object());
            answered = true;
        }
        if f["params"]["sessionId"] == child {
            match f["params"]["update"]["sessionUpdate"].as_str().unwrap() {
                "session_message" => shown = true,
                "replay_complete" => {
                    assert!(shown && !marked);
                    marked = true;
                }
                "notice" => {
                    assert!(marked && !warned, "gap notice preceded the member marker");
                    warned = true;
                }
                _ => assert!(marked),
            }
        }
    }
    h.finish().await;
}

#[tokio::test]
async fn cancelled_replay_does_not_reopen_a_completed_tool_across_live_pages() {
    let (mut h, mut c) = running("session").await;
    let child = child_session_id("m");
    head(&mut c, 1, json!([turn("t", 1, None)])).await;
    session_update(&mut h, "session", "subagent_update").await;
    replay_one(&mut h, &mut c, 3).await;
    let [call, result] = read_tool("done");
    c.answer(
        "session.history.static",
        prefix(member_page(9, json!([turn("t", 1, None), call])), 7),
    )
    .await;
    c.answer(
        "session.history.static",
        prefix(page(9, json!([result])), 8),
    )
    .await;
    let stalled = c.call("session.history.static").await;
    loop {
        let f = h.frame().await;
        if f["params"]["sessionId"] == child {
            assert_eq!(f["params"]["update"]["status"], "completed");
            break;
        }
    }
    h.cancel_request(3).await;
    assert_eq!(h.frame().await["error"]["code"], -32800);
    c.ok(&stalled, page(9, json!([])));
    head(&mut c, 9, json!([])).await;
    c.answer("session.history.static", prefix(page(9, json!([call])), 7))
        .await;
    c.answer(
        "session.history.static",
        page(9, json!([result, mail(9, "queue", "session", "done")])),
    )
    .await;
    loop {
        let f = h.frame().await;
        let u = &f["params"]["update"];
        if u["sessionUpdate"] == "session_message" {
            assert_eq!(u["messageId"], "mail-9");
            break;
        }
        assert_eq!(u["status"], "completed", "completed tool regressed");
    }
    h.finish().await;
}

#[tokio::test]
async fn lost_member_page_releases_idle_within_the_retry_budget() {
    let (mut h, mut c) = running("session").await;
    let child = child_session_id("m");
    head(&mut c, 1, json!([mail(1, "queue", "session", "first")])).await;
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, &child, "session_message").await;
    c.event(
        "main",
        collab_result(11, "r", "m", json!({"status":"completed"})),
    );
    session_update(&mut h, "session", "state_update").await;
    let _lost = c.call("session.history.static").await;
    tokio::time::pause();
    h.deadline = Instant::now() + Duration::from_secs(80);
    session_update(&mut h, &child, "notice").await;
    assert_eq!(
        session_update(&mut h, &child, "state_update").await["state"],
        "idle"
    );
    assert_eq!(
        session_update(&mut h, "session", "subagent_update").await["state"]["state"],
        "idle"
    );
    tokio::time::resume();
    h.finish().await;
}

#[tokio::test]
async fn unfinished_tool_releases_buffered_content_before_the_next_page() {
    let (mut h, mut c) = initialized_with(Daemon::ChildHistory).await;
    replay_one(&mut h, &mut c, 2).await;
    let child = child_session_id("m");
    let [call, mut result] = read_tool("done");
    let mut events = vec![turn("t", 1, None), call];
    events.extend(conversation(1, 8));
    result["sequence"] = json!(26);
    c.answer(
        "session.history.static",
        prefix(member_page(26, json!(events)), 25),
    )
    .await;
    let mut count = 0;
    let mut started = false;
    while count < 7 {
        let f = tokio::time::timeout(Duration::from_secs(4), h.frame())
            .await
            .expect("buffer exceeded 4 MiB without emitting a frame");
        if f["params"]["sessionId"] == child {
            let u = &f["params"]["update"];
            if !started {
                assert_eq!(u["status"], "pending");
                started = true;
            } else {
                count += 1;
                assert_eq!(u["messageId"], format!("body{count}"));
            }
        }
    }
    c.answer("session.history.static", page(26, json!([result])))
        .await;
    let mut terminal = false;
    for f in resume_updates(&mut h, 2).await {
        if f["sessionId"] == child {
            let u = &f["update"];
            match u["sessionUpdate"].as_str().unwrap() {
                "tool_call_update" => {
                    assert_eq!(u["status"], "completed");
                    terminal = true;
                }
                "user_message" => {
                    count += 1;
                    assert_eq!(u["messageId"], format!("body{count}"));
                }
                "notice" => panic!("unexpected gap"),
                "replay_complete" => assert!(terminal),
                _ => {}
            }
        }
    }
    assert!(terminal);
    assert_eq!(count, 7);
    h.finish().await;
}

#[tokio::test]
async fn replay_merges_direct_input_with_its_turn_metadata() {
    let (mut h, mut c) = start_with(Daemon::ChildHistory, true, 64 * 1024, String::new()).await;
    let init = h
        .initialize(
            1,
            json!({"protocolVersion":2,"info":{"name":"client","version":"1"},
        "capabilities":{"_meta":{"ai.lody/fork_at_turn":{"version":1}}}}),
        )
        .await;
    assert_eq!(init["result"]["protocolVersion"], 2);
    replay_one(&mut h, &mut c, 2).await;
    head(
        &mut c,
        4,
        json!([
            message("direct", 1),
            terminal("direct", 2, "applied"),
            turn("t", 3, None),
            terminal("direct", 4, "consumed")
        ]),
    )
    .await;
    let frames = resume_updates(&mut h, 2).await;
    let users: Vec<_> = frames
        .iter()
        .filter(|f| f["update"]["messageId"] == "direct")
        .collect();
    assert_eq!(
        users.len(),
        1,
        "direct message must include its turn in one frame"
    );
    assert_eq!(users[0]["update"]["content"][0]["text"], "direct");
    assert_eq!(users[0]["update"]["_meta"]["lody"]["turnId"], "t");
    h.finish().await;
}

#[tokio::test]
async fn four_lost_pages_do_not_starve_a_fifth_member() {
    let (mut h, mut c) = running("session").await;
    c.call("session.history.static").await;
    for i in 1..=4 {
        let key = format!("peer-{i}");
        c.event("main", collab_request(&key, 9 + 2 * i, None));
        c.event("main", collab_delivered_ok(10 + 2 * i, &key, &key));
        if i < 4 {
            c.answer("session.catalog", ownership(&key)).await;
            c.call("session.history.static").await;
        }
    }
    tokio::time::pause();
    let next = tokio::time::timeout(Duration::from_secs(35), async {
        c.answer("session.catalog", ownership("peer-4")).await;
        c.call("session.history.static").await
    })
    .await
    .expect("fifth member starved by lost pages");
    assert_eq!(next["params"]["sessionId"], "peer-4");
    c.ok(
        &next,
        member_page(1, json!([mail(1, "queue", "session", "fifth")])),
    );
    tokio::time::resume();
    loop {
        let f = h.frame().await;
        if f["params"]["update"]["sessionUpdate"] == "session_message" {
            assert_eq!(f["params"]["sessionId"], child_session_id("peer-4"));
            break;
        }
    }
    h.finish().await;
}

#[tokio::test]
async fn stalled_child_replay_yields_to_parent_output_before_overflow() {
    let (mut h, mut c) = running("session").await;
    let first = mail(1, "queue", "session", "first");
    head(&mut c, 1, json!([first])).await;
    let child = child_session_id("m");
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, &child, "session_message").await;
    replay_one(&mut h, &mut c, 3).await;
    c.answer(
        "session.history.static",
        prefix(member_page(2, json!([first])), 1),
    )
    .await;
    let _lost = c.call("session.history.static").await;
    c.event("main", turn("t", 11, None));
    for n in 0..17 {
        c.event("main", delta(12 + n, "text", &"p".repeat(512 * 1024)));
    }
    let (mut count, mut marked, mut warned, mut success) = (0, false, false, false);
    while count < 17 || !success || !warned {
        let f = h.frame().await;
        if f["id"] == 3 {
            assert!(f["result"].is_object(), "parent resume failed: {f}");
            assert!(marked);
            success = true;
        }
        let u = &f["params"]["update"];
        if f["params"]["sessionId"] == child {
            match u["sessionUpdate"].as_str().unwrap() {
                "replay_complete" => marked = true,
                "notice" => {
                    assert!(marked && !warned);
                    warned = true;
                }
                _ => {}
            }
        } else if u["sessionUpdate"] == "agent_message_chunk" {
            assert_eq!(u["content"]["text"].as_str().unwrap().len(), 512 * 1024);
            count += 1;
        }
    }
    assert_eq!(count, 17);

    h.finish().await;
}

#[tokio::test]
async fn replay_fixes_every_cut_before_one_members_continuation_stalls() {
    let (mut h, mut c) = initialized_with(Daemon::ChildHistory).await;
    let first = begin(&mut h, &mut c, 2).await;
    c.ok(
        &first,
        page(
            12,
            json!([
                collab_request("r", 9, None),
                collab_delivered_ok(10, "r", "m"),
                collab_request("s", 11, None),
                collab_delivered_ok(12, "s", "n")
            ]),
        ),
    );
    c.directory("main").await;
    for id in ["m", "n"] {
        c.answer("session.catalog", ownership(id)).await;
    }
    for id in ["m", "n"] {
        let start = c.call("session.history.static").await;
        assert_eq!(start["params"]["sessionId"], id);
        assert_eq!(start["params"]["limit"], 1);
        let old = member_page(2, json!([mail(1, "queue", "session", "old")]));
        c.ok(&start, prefix(old, 1));
    }
    let lost = c.call("session.history.static").await;
    assert_eq!(lost["params"]["sessionId"], "m");
    let pending = c.call("session.history.static").await;
    assert_eq!(pending["params"]["sessionId"], "n");
    assert_eq!(pending["params"]["through"], 2);
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(16)).await;
    let child = child_session_id("n");
    let frames = resume_updates(&mut h, 2).await;
    assert!(
        frames
            .iter()
            .any(|f| f["sessionId"] == child && f["update"]["sessionUpdate"] == "replay_complete")
    );
    tokio::time::resume();
    c.ok(
        &pending,
        page(2, json!([mail(2, "queue", "session", "old tail")])),
    );
    let tail = c.call("session.history.static").await;
    assert_eq!(tail["params"]["sessionId"], "n");
    assert_eq!(tail["params"]["through"], 2);
    c.ok(
        &tail,
        page(2, json!([mail(2, "queue", "session", "old tail")])),
    );
    c.answer("session.history.static", member_page(3, json!([])))
        .await;
    let new = c.call("session.history.static").await;
    assert_eq!(new["params"]["after"], 2);
    c.ok(&new, page(3, json!([mail(3, "queue", "session", "new")])));
    let mut warned = false;
    loop {
        let f = h.frame().await;
        if f["params"]["sessionId"] == child {
            let u = &f["params"]["update"];
            if u["sessionUpdate"] == "notice" {
                assert!(!warned);
                warned = true;
            }
            if u["sessionUpdate"] == "session_message" {
                assert!(warned);
                assert_eq!(u["messageId"], "mail-3");
                break;
            }
        }
    }
    h.finish().await;
}
