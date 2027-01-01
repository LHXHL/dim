use super::*;

#[tokio::test]
async fn cancelled_replays_keep_the_original_silent_cut() {
    for count in [1, 2] {
        let (mut h, mut c, first) = cold_start().await;
        c.ok(
            &first,
            boundaries::prefix(
                member_page(2, json!([mail(1, "queue", "session", "past")])),
                1,
            ),
        );
        c.directory("main").await;
        let child = child_session_id("m");
        for f in resume_updates(&mut h, 2).await {
            if f["sessionId"] == child {
                assert_eq!(f["update"]["sessionUpdate"], "state_update");
            }
        }
        session_update(&mut h, "session", "subagent_update").await;
        for id in 3..3 + count {
            let old = c.call("session.history.static").await;
            assert_eq!(old["params"]["through"], 2);
            assert_eq!(old["params"]["after"], 1);
            h.request(id, "session/resume", replay()).await;
            let attach = c.call("session.attach").await;
            h.cancel_request(id).await;
            let reply = h.frame().await;
            assert_eq!(reply["error"]["code"], -32800);
            c.ok(&attach, json!({"sequence":10}));
            c.ok(&old, page(2, json!([turn("t", 2, None)])));
        }
        let tail = c.call("session.history.static").await;
        assert_eq!(tail["params"]["through"], 2);
        assert_eq!(tail["params"]["after"], 1);
        c.ok(&tail, page(2, json!([turn("t", 2, None)])));
        head(&mut c, 4, json!([])).await;
        let next = c.call("session.history.static").await;
        assert_eq!(next["params"]["after"], 2);
        assert_eq!(next["params"]["through"], 4);
        c.ok(
            &next,
            page(
                4,
                json!([delta(3, "text", "new"), turn("t", 4, Some("done"))]),
            ),
        );
        assert_eq!(
            session_update(&mut h, &child, "agent_message").await["content"][0]["text"],
            "new"
        );
        c.event(
            "main",
            collab_result(11, "r", "m", json!({"status":"completed"})),
        );
        session_update(&mut h, "session", "state_update").await;
        head(&mut c, 4, json!([])).await;
        assert_eq!(
            session_update(&mut h, &child, "state_update").await["state"],
            "idle"
        );
        assert_eq!(
            session_update(&mut h, "session", "subagent_update").await["state"]["state"],
            "idle"
        );
        h.finish().await;
    }
}

async fn team(n: u64) -> (Harness, Controls) {
    let (mut h, mut c) = initialized_with(Daemon::ChildHistory).await;
    let first = begin(&mut h, &mut c, 2).await;
    let mut events = vec![];
    for i in 0..n {
        let id = format!("worker-{i}");
        events.extend([
            collab_request(&id, 3 * i + 1, None),
            collab_delivered_ok(3 * i + 2, &id, &id),
            collab_result(3 * i + 3, &id, &id, json!({"status":"completed"})),
        ]);
    }
    c.ok(&first, page(3 * n, json!(events)));
    c.directory("main").await;
    (h, c)
}

#[tokio::test]
async fn ownership_checks_leave_room_for_another_session() {
    let (mut h, mut c) = team(64).await;
    for _ in 0..4 {
        c.call("session.catalog").await;
    }
    h.request(3, "session/new", json!({"cwd":"/tmp"})).await;
    c.answer("session.create", json!({"sessionId":"other"}))
        .await;
    c.attach("main").await;
    loop {
        let f = h.frame().await;
        if f["id"] == 3 {
            assert_eq!(f["result"]["sessionId"], "other");
            break;
        }
        assert_eq!(f["method"], "session/update");
    }
    assert!(c.native.try_recv().is_err());
    h.cancel_request(2).await;
    assert_eq!(h.reply(2).await["error"]["code"], -32800);
    h.finish().await;
}

#[tokio::test]
async fn ready_members_finish_before_an_unresponsive_head_times_out() {
    for reverse in [false, true] {
        let (mut h, mut c) = team(2).await;
        for i in 0..2 {
            c.answer("session.catalog", ownership(&format!("worker-{i}")))
                .await;
        }
        let ready = c.call("session.history.static").await;
        let stalled = c.call("session.history.static").await;
        let (ready, stalled) = if reverse {
            (stalled, ready)
        } else {
            (ready, stalled)
        };
        let child = child_session_id(ready["params"]["sessionId"].as_str().unwrap());
        let slow = child_session_id(stalled["params"]["sessionId"].as_str().unwrap());
        finish_ready_member(&mut h, &c, &ready, &child, &slow).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn a_stalled_continuation_does_not_block_another_members_history() {
    let (mut h, mut c) = team(2).await;
    for id in ["worker-0", "worker-1"] {
        c.answer("session.catalog", ownership(id)).await;
    }
    let a = c.call("session.history.static").await;
    let b = c.call("session.history.static").await;
    assert_eq!(a["params"]["sessionId"], "worker-0");
    assert_eq!(b["params"]["sessionId"], "worker-1");
    c.ok(
        &b,
        boundaries::prefix(member_page(2, json!([turn("t", 1, None)])), 1),
    );
    let tail = c.call("session.history.static").await;
    assert_eq!(tail["params"]["sessionId"], "worker-1");
    assert_eq!(tail["params"]["after"], 1);
    finish_ready_member(
        &mut h,
        &c,
        &a,
        &child_session_id("worker-0"),
        &child_session_id("worker-1"),
    )
    .await;
    h.finish().await;
}

async fn finish_ready_member(h: &mut Harness, c: &Controls, head: &Value, ready: &str, slow: &str) {
    c.ok(
        head,
        member_page(1, json!([mail(1, "queue", "session", "ready")])),
    );
    tokio::time::pause();
    let mut body = false;
    loop {
        let f = h.frame().await;
        let id = &f["params"]["sessionId"];
        assert_ne!(id, slow);
        if id == ready {
            let u = &f["params"]["update"];
            if u["sessionUpdate"] == "replay_complete" {
                assert!(body);
                break;
            }
            assert!(!body);
            assert_eq!(u["content"][0]["text"], "ready");
            body = true;
        }
    }
    tokio::time::advance(Duration::from_secs(16)).await;
    let mut marker = false;
    for f in resume_updates(h, 2).await {
        let kind = &f["update"]["sessionUpdate"];
        assert_ne!(kind, "notice");
        if f["sessionId"] == slow {
            if !marker {
                assert_eq!(kind, "replay_complete");
                marker = true;
            } else {
                assert_eq!(kind, "state_update");
            }
        }
        if f["sessionId"] == ready {
            assert_eq!(kind, "state_update");
        }
    }
    assert!(marker);
    tokio::time::resume();
    loop {
        let f = h.frame().await;
        let u = &f["params"]["update"];
        if u["sessionUpdate"] == "notice" {
            assert_eq!(f["params"]["sessionId"], slow);
            assert_eq!(u["severity"], "warning");
            break;
        }
        assert_ne!(u["sessionUpdate"], "session_message");
    }
}

#[tokio::test]
async fn head_reads_keep_progressing_while_a_member_needs_more_pages() {
    let (mut h, mut c) = team(9).await;
    let mut tails = 0;
    while tails < 9 {
        let req = timeout_at(c.deadline, c.native.recv())
            .await
            .unwrap()
            .unwrap();
        let p = &req["params"];
        match req["method"].as_str().unwrap() {
            "session.catalog" => c.ok(&req, ownership(p["sessionIds"][0].as_str().unwrap())),
            "session.history.static" if p["limit"] == 1 => {
                c.ok(
                    &req,
                    boundaries::prefix(
                        member_page(2, json!([mail(1, "queue", "session", "first")])),
                        1,
                    ),
                );
            }
            "session.history.static" => {
                assert_eq!(p["after"], 1);
                tails += 1;
                c.ok(
                    &req,
                    page(2, json!([mail(2, "queue", "session", "second")])),
                );
            }
            _ => panic!("{req}"),
        }
    }
    let mut counts = std::collections::HashMap::new();
    let mut marked = 0;
    for f in resume_updates(&mut h, 2).await {
        let u = &f["update"];
        assert_ne!(u["sessionUpdate"], "notice");
        if f["sessionId"] == "session" {
            continue;
        }
        let n = counts.entry(f["sessionId"].clone()).or_insert(0);
        match u["sessionUpdate"].as_str().unwrap() {
            "session_message" => {
                *n += 1;
                assert_eq!(u["messageId"], format!("mail-{n}"));
            }
            "replay_complete" => {
                assert_eq!(*n, 2);
                *n += 1;
                marked += 1;
            }
            _ => {}
        }
    }
    assert_eq!(marked, 9);
    h.finish().await;
}

#[tokio::test]
async fn four_stalled_bodies_leave_the_fifth_head_ready_until_the_shared_deadline() {
    let (mut h, mut c) = team(5).await;
    let mut heads = Vec::new();
    let fifth = loop {
        let req = timeout_at(c.deadline, c.native.recv())
            .await
            .unwrap()
            .unwrap();
        if req["method"] == "session.catalog" {
            c.ok(
                &req,
                ownership(req["params"]["sessionIds"][0].as_str().unwrap()),
            );
            continue;
        }
        assert_eq!(req["method"], "session.history.static");
        assert_eq!(req["params"]["limit"], 1);
        if heads.len() == 4 {
            break req;
        }
        heads.push(req);
        if heads.len() == 4 {
            for head in &heads {
                c.ok(
                    head,
                    boundaries::prefix(
                        member_page(2, json!([mail(1, "queue", "session", "first")])),
                        1,
                    ),
                );
            }
        }
    };
    let mut sending = std::collections::HashSet::new();
    while sending.len() < 4 {
        let f = h.frame().await;
        if f["params"]["update"]["sessionUpdate"] == "session_message" {
            assert!(sending.insert(f["params"]["sessionId"].clone()));
        }
    }
    let waiting = child_session_id(fifth["params"]["sessionId"].as_str().unwrap());
    assert!(!sending.contains(&json!(waiting)));
    c.ok(
        &fifth,
        member_page(1, json!([mail(1, "queue", "session", "waiting")])),
    );
    for _ in 0..4 {
        let tail = c.call("session.history.static").await;
        assert_eq!(tail["params"]["after"], 1);
    }
    tokio::time::pause();
    let mut marked = std::collections::HashSet::new();
    for f in resume_updates(&mut h, 2).await {
        if f["sessionId"] != "session" {
            match f["update"]["sessionUpdate"].as_str().unwrap() {
                "replay_complete" => assert!(marked.insert(f["sessionId"].clone())),
                "state_update" => assert!(marked.contains(&f["sessionId"])),
                _ => panic!("{f}"),
            }
        }
    }
    assert_eq!(marked.len(), 5);
    tokio::time::resume();
    while !marked.is_empty() {
        let f = h.frame().await;
        if f["params"]["update"]["sessionUpdate"] == "notice" {
            assert!(marked.remove(&f["params"]["sessionId"]));
        }
    }
    h.finish().await;
}

async fn goal_session() -> (Harness, Controls) {
    let (mut h, c) = start_with(Daemon::ChildGoal, true, 64 * 1024, String::new()).await;
    let init = json!({"protocolVersion":2,"info":{"name":"client","version":"1"},
        "capabilities":{"_meta":{"ai.lody/goal":{"version":1}}}});
    assert_eq!(h.initialize(1, init).await["result"]["protocolVersion"], 2);
    (h, c)
}

fn temporary_tool_replay() -> Value {
    let mut args = replay();
    args["mcpServers"] =
        json!([{"type":"http","name":"local","url":"http://127.0.0.1:1/mcp","headers":[]}]);
    args
}

async fn stall_child(h: &mut Harness, c: &mut Controls, args: Value) -> Value {
    let mut prepared = args.get("mcpServers").is_none();
    h.request(2, "session/resume", args).await;
    c.answer("session.attach", json!({"sequence":10})).await;
    c.directory("main").await;
    c.answer(
        "session.history",
        page(
            10,
            json!([
                collab_request("r", 9, None),
                collab_delivered_ok(10, "r", "m")
            ]),
        ),
    )
    .await;
    c.directory("main").await;
    c.answer("session.catalog", ownership("m")).await;
    let mut stalled = None;
    while stalled.is_none() || !prepared {
        let req = tokio::time::timeout(Duration::from_secs(5), c.native.recv())
            .await
            .expect("parent blocked on the child page")
            .unwrap();
        match req["method"].as_str().unwrap() {
            "session.history.static" if req["params"]["limit"] == 1 => {
                c.ok(
                    &req,
                    boundaries::prefix(
                        member_page(2, json!([mail(1, "queue", "session", "body")])),
                        1,
                    ),
                );
            }
            "session.history.static" => stalled = Some(req),
            "session.mcp_temporary.attach" => {
                assert!(!prepared);
                c.ok(&req, json!({}));
                prepared = true;
            }
            _ => panic!("unexpected parent request: {req}"),
        }
    }
    stalled.unwrap()
}

#[tokio::test]
async fn stalled_child_does_not_delay_temporary_tool_binding() {
    let (mut h, mut c) = initialized_with(Daemon::ChildHistory).await;
    stall_child(&mut h, &mut c, temporary_tool_replay()).await;
    c.event("main", turn("t", 11, None));
    for n in 0..17 {
        let letter = char::from(b'a' + n).to_string();
        c.event(
            "main",
            delta(12 + u64::from(n), "text", &letter.repeat(512 * 1024)),
        );
    }
    let mut count = 0;
    let mut success = false;
    let mut marker = false;
    let mut warning = false;
    while count < 17 || !success || !warning {
        let f = h.frame().await;
        if f["id"] == 2 {
            assert!(f["result"].is_object(), "{f}");
            assert!(marker);
            success = true;
        }
        let u = &f["params"]["update"];
        if f["params"]["sessionId"] == child_session_id("m") {
            match u["sessionUpdate"].as_str().unwrap() {
                "replay_complete" => marker = true,
                "notice" => {
                    assert!(marker && !warning);
                    warning = true;
                }
                _ => {}
            }
        } else if u["sessionUpdate"] == "agent_message_chunk" {
            let body = u["content"]["text"].as_str().unwrap();
            assert_eq!(body.len(), 512 * 1024);
            assert!(body.bytes().all(|b| b == b'a' + count));
            count += 1;
        }
    }
    assert_eq!(count, 17);
    h.finish().await;
}

async fn goal_during_replay(active: bool) {
    let (mut h, mut c) = goal_session().await;
    if active {
        let first = begin(&mut h, &mut c, 3).await;
        c.ok(&first, page(8, json!([])));
        c.directory("main").await;
        let old = json!({"branchId":"main","through":8,"goal":active_goal()});
        c.answer("session.goal.get", old.clone()).await;
        let updates = resume_updates(&mut h, 3).await;
        assert!(
            updates
                .iter()
                .any(|f| f["update"]["_meta"]["ai.lody/goal"]["objective"] == "Reach Venus")
        );
        c.answer("session.goal.get", old).await;
    }
    let stalled = stall_child(&mut h, &mut c, replay()).await;
    assert!(c.native.try_recv().is_err());
    let mut goal = queued_goal();
    goal["sequence"] = json!(11);
    c.event("main", goal);
    c.ok(&stalled, page(2, json!([])));
    let mut new = active_goal();
    new["objective"] = json!("Later objective");
    c.answer(
        "session.goal.get",
        json!({"branchId":"main","through":11,"goal":new}),
    )
    .await;
    let updates = resume_updates(&mut h, 2).await;
    let objectives: Vec<_> = updates
        .iter()
        .filter_map(|f| f["update"]["_meta"]["ai.lody/goal"]["objective"].as_str())
        .collect();
    assert_eq!(objectives, ["Later objective"]);
    h.finish().await;
}

#[tokio::test]
async fn cold_replay_reports_the_goal_changed_during_child_history_before_success() {
    goal_during_replay(false).await;
}

#[tokio::test]
async fn active_replay_reports_the_goal_changed_during_child_history_before_success() {
    goal_during_replay(true).await;
}

#[tokio::test]
async fn unrelated_deletion_during_binding_keeps_the_goal_in_a_member_free_replay() {
    let (mut h, mut c) = goal_session().await;
    let args = temporary_tool_replay();
    h.request(2, "session/resume", args).await;
    c.answer("session.attach", json!({"sequence":10})).await;
    c.directory("main").await;
    c.answer(
        "session.history",
        page(10, json!([message("ordinary", 10)])),
    )
    .await;
    c.directory("main").await;
    c.answer(
        "session.goal.get",
        json!({"branchId":"main","through":10,"goal":active_goal()}),
    )
    .await;
    let attach = c.call("session.mcp_temporary.attach").await;
    c.event("main", terminal("ordinary", 11, "deleted"));
    c.ok(&attach, json!({}));
    let updates = resume_updates(&mut h, 2).await;
    assert!(
        updates
            .iter()
            .any(|f| f["update"]["_meta"]["ai.lody/goal"]["objective"] == "Reach Venus")
    );
    h.finish().await;
}

#[tokio::test]
async fn prompt_change_precedes_replay_and_child_pages_require_ownership() {
    for own in [true, false] {
        let (mut h, mut c) = initialized_with(Daemon::ChildHistory).await;
        let mut args = replay();
        args["systemPrompt"] = json!({"mode":"append","content":[{"type":"text","text":"new"}]});
        h.request(2, "session/resume", args).await;
        c.answer("session.attach", json!({"sequence":10})).await;
        c.answer(
            "session.host_config.get",
            json!({"version":0,"appendSystemPrompt":"old"}),
        )
        .await;
        c.directory("main").await;
        let write = c.call("session.host_config.update").await;
        assert_eq!(write["params"]["appendSystemPrompt"], "new");
        assert_eq!(write["params"]["expectedVersion"], 0);
        c.ok(&write, json!({"version":1,"appendSystemPrompt":"new"}));
        c.answer(
            "session.history",
            page(
                10,
                json!([
                    collab_request("r", 9, None),
                    collab_delivered_ok(10, "r", "m")
                ]),
            ),
        )
        .await;
        let verify = c.call("session.branches").await;
        let mut row = ownership("m");
        if !own {
            row["sessions"][0]["parentSessionId"] = json!("source");
        }
        c.answer("session.catalog", row).await;
        if own {
            let request = c.call("session.history.static").await;
            assert_eq!(request["params"]["limit"], 1);
            c.ok(
                &request,
                member_page(1, json!([mail(1, "queue", "session", "body")])),
            );
        }
        let child = child_session_id("m");
        let mut bodies = 0;
        loop {
            let f = h.frame().await;
            assert_ne!(f["id"], 2);
            if f["params"]["sessionId"] != child {
                continue;
            }
            let u = &f["params"]["update"];
            match u["sessionUpdate"].as_str().unwrap() {
                "replay_complete" => break,
                "session_message" => {
                    assert_eq!(u["content"][0]["text"], "body");
                    bodies += 1;
                }
                unexpected => panic!("unexpected child update: {unexpected}"),
            }
        }
        assert_eq!(bodies, usize::from(own));
        assert!(c.native.try_recv().is_err());
        c.ok(
            &verify,
            json!({"defaultBranchId":"main",
            "branches":[{"branchId":"main","head":10,"state":"open"}]}),
        );
        let updates = resume_updates(&mut h, 2).await;
        assert!(
            updates.iter().any(|f| f["sessionId"] == "session"
                && f["update"]["sessionUpdate"] == "replay_complete")
        );
        if !own {
            assert!(c.native.try_recv().is_err());
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn unresolved_ownership_is_not_reissued_after_timeout_or_cancelled_replay() {
    let (mut h, mut c) = attached_parent().await;
    start_running_member(&mut h, &c).await;
    let lookup = c.call("session.catalog").await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(32)).await;
    let first = begin(&mut h, &mut c, 3).await;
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
    h.cancel_request(3).await;
    assert_eq!(h.reply(3).await["error"]["code"], -32800);
    for id in 4..8 {
        tokio::time::advance(Duration::from_secs(2)).await;
        h.request(id, "session/list", json!({})).await;
        c.answer("session.list", json!([])).await;
        assert!(h.reply(id).await["result"].is_object());
    }
    tokio::time::resume();
    c.ok(&lookup, ownership("m"));
    c.answer("session.catalog", ownership("m")).await;
    head(&mut c, 1, json!([mail(1, "queue", "session", "late")])).await;
    session_update(&mut h, "session", "subagent_update").await;
    let update = session_update(&mut h, &child_session_id("m"), "session_message").await;
    assert_eq!(update["content"][0]["text"], "late");
    h.finish().await;
}

#[tokio::test]
async fn unanswered_member_requests_leave_room_for_the_parent_and_expire_waiting_readers() {
    let (mut h, mut c) = attached_parent().await;
    fill_member_requests(&mut h, &mut c).await;
    h.request(3, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    assert!(h.reply(3).await["result"].is_object());
    tokio::time::resume();
    h.finish().await;
}

#[tokio::test]
async fn archive_rechecks_the_parent_with_all_32_member_requests_outstanding() {
    let (mut h, mut c) = archivable_parent().await;
    fill_member_requests(&mut h, &mut c).await;
    tokio::time::resume();
    archive_parent(&mut h, &mut c, "peer-0", "peer-0", 76).await;
    assert_eq!(h.answer(3).await["result"], json!({}));
    h.finish().await;
}

async fn fill_member_requests(h: &mut Harness, c: &mut Controls) {
    tokio::time::pause();
    h.deadline += Duration::from_secs(1500);
    c.deadline = h.deadline;
    for i in 0..=32 {
        let key = format!("peer-{i}");
        c.event("main", collab_request(&key, 9 + 2 * i, None));
        c.event("main", collab_delivered_ok(10 + 2 * i, &key, &key));
        if i == 32 {
            break;
        }
        let req = c.call("session.catalog").await;
        assert_eq!(req["params"]["sessionIds"], json!([key]));
        if i % 2 == 0 {
            c.ok(&req, ownership(&key));
            let page = c.call("session.history.static").await;
            assert_eq!(page["params"]["sessionId"], key);
        }
        if i % 4 == 3 {
            tokio::time::advance(Duration::from_secs(31)).await;
        }
    }
    c.event(
        "main",
        collab_result(75, "peer-32", "peer-32", json!({"status":"completed"})),
    );
    let child = child_session_id("peer-32");
    loop {
        let f = h.frame().await;
        if f["params"]["sessionId"] == child && f["params"]["update"]["state"] == "idle" {
            break;
        }
    }
}
