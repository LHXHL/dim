use super::*;

async fn until_turn(h: &mut Harness) -> Vec<Value> {
    let mut frames = vec![];
    loop {
        let f = h.frame().await;
        frames.push(f["params"].clone());
        if f["params"]["sessionId"] == "session" && f["params"]["update"]["state"] == "running" {
            return frames;
        }
    }
}

fn x_events() -> [Value; 3] {
    [
        requested_at(member_request("x", 9, "X"), 20),
        collab_delivered_ok(10, "x", "m"),
        failure(11),
    ]
}

fn failure(seq: u64) -> Value {
    collab_result(
        seq,
        "x",
        "m",
        json!({"status":"failed","reason":"X failed"}),
    )
}

fn assert_failure(frames: &[Value]) {
    assert_member_idle(post_replay_frames(frames), "error");
    assert_eq!(last_subagent_title(frames, "Y"), "X");
}

async fn resume_y(deliver_x: bool) -> (Harness, Controls) {
    let (mut h, mut c) = initialized_subagents().await;
    open_subagents_session(&mut h, &mut c).await;
    h.request(3, "session/resume", replay()).await;
    c.answer("session.attach", json!({"sequence":8})).await;
    c.answer("session.branches", tree_with_default(8, 10, "main"))
        .await;
    c.answer("session.history", page(8, json!([]))).await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId":"main","through":8,"requests":[]}),
    )
    .await;
    let y = requested_at(member_pending("y", 9, "Y", true), 10);
    c.answer(
        "session.collaboration.pending",
        json!({"branchId":"other","through":10,"requests":[y]}),
    )
    .await;
    let verify = c.call("session.branches").await;
    if deliver_x {
        let [x, dx, _] = x_events();
        c.event("main", x);
        c.event("main", dx);
        c.ok(&verify, tree_with_default(10, 11, "main"));
    } else {
        c.ok(&verify, tree_with_default(8, 10, "main"));
    }
    let frames = resume_updates(&mut h, 3).await;
    if !deliver_x {
        assert_resumed_member_active(&frames, &child_session_id("m"), "", "Y", true);
    }
    (h, c)
}

#[tokio::test]
async fn held_old_result_after_newer_terminal_history() {
    let (mut h, mut c) = resume_y(false).await;
    let events = x_events();
    h.request(4, "session/resume", replay()).await;
    let attach = c.call("session.attach").await;
    c.event(
        "other",
        collab_result(11, "y", "m", json!({"status":"completed"})),
    );
    for event in events.clone() {
        c.event("main", event);
    }
    c.ok(&attach, json!({"sequence":11}));
    c.answer("session.branches", tree_with_default(11, 11, "main"))
        .await;
    c.answer("session.history", page(11, json!(events))).await;
    for branch in ["main", "other"] {
        c.answer(
            "session.collaboration.pending",
            json!({"branchId":branch,"through":11,"requests":[]}),
        )
        .await;
    }
    c.answer("session.branches", tree_with_default(11, 11, "main"))
        .await;
    assert_failure(&resume_updates(&mut h, 4).await);
    for id in [5, 6] {
        assert_failure(
            &replay_main_with_open_other(&mut h, &mut c, id, 11, 11, json!(events)).await,
        );
    }
    h.finish().await;
}

#[tokio::test]
async fn reconnect_after_new_delivery_before_old_result() {
    let (mut h, mut c) = resume_y(true).await;
    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    c.answer("session.attach", json!({"sequence":10})).await;
    c.answer("session.branches", tree_with_default(10, 11, "main"))
        .await;
    let history = c.call("session.history").await;
    assert_eq!(history["params"]["after"], 10);
    c.ok(&history, page(10, json!([])));
    while h.frame().await["params"]["update"]["sessionUpdate"] != "config_option_update" {}
    let [x, dx, fx] = x_events();
    c.event("main", fx.clone());
    c.event("main", turn("barrier", 12, None));
    assert_live_failure(&until_turn(&mut h).await);
    for id in [4, 5] {
        let events = json!([x, dx, fx, turn("barrier", 12, None)]);
        assert_failure(&replay_main_with_open_other(&mut h, &mut c, id, 12, 11, events).await);
    }
    h.finish().await;
}

fn assert_live_failure(frames: &[Value]) {
    let child = child_session_id("m");
    assert!(
        frames
            .iter()
            .any(|f| f["sessionId"] == child && f["update"]["error"]["message"] == "X failed")
    );
}

async fn finish_switch(
    mut h: Harness,
    mut c: Controls,
    late_result: Option<Value>,
    mut history: Vec<Value>,
    through: u64,
) {
    let live = until_turn(&mut h).await;
    assert_eq!(
        live.last().unwrap()["update"]["background"],
        json!([{"type":"subagent","sessionId":child_session_id("m")} ])
    );
    if let Some(result) = late_result {
        c.event("other", result);
    }
    c.event("main", failure(12));
    for event in [
        turn("barrier", through - 1, Some("done")),
        turn("next", through, None),
    ] {
        c.event("other", event.clone());
        history.push(event);
    }
    assert_live_failure(&until_turn(&mut h).await);
    for replay_id in [4, 5] {
        h.request(replay_id, "session/resume", replay()).await;
        c.answer("session.attach", json!({"sequence":12})).await;
        c.answer("session.branches", cross_branch_tree(12, through))
            .await;
        c.answer("session.history", page(through, json!([]))).await;
        c.answer("session.history", page(5, json!([]))).await;
        c.answer("session.history", page(through, json!(history)))
            .await;
        for (branch, cut) in [("other", through), ("main", 12)] {
            c.answer(
                "session.collaboration.pending",
                json!({"branchId":branch,"through":cut,"requests":[]}),
            )
            .await;
        }
        c.answer("session.branches", cross_branch_tree(12, through))
            .await;
        assert_failure(&resume_updates(&mut h, replay_id).await);
    }
    h.finish().await;
}

#[tokio::test]
async fn switch_after_new_delivery_before_old_result() {
    let (h, mut c) = resume_y(true).await;
    let y = requested_at(member_request("y", 9, "Y"), 10);
    let dy = collab_delivered_ok(10, "y", "m");
    let fy = collab_result(11, "y", "m", json!({"status":"completed"}));
    c.event("main", changed("other", 11));
    let active = json!({"turnId":"barrier","sequence":6,"ended":false});
    c.answer(
        "session.turn.get",
        json!({"branchId":"other","through":11,"turn":active}),
    )
    .await;
    c.answer("session.history", page(11, json!([y, dy, fy])))
        .await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId":"other","through":11,"requests":[]}),
    )
    .await;
    c.answer("session.branches", cross_branch_tree(11, 11))
        .await;
    finish_switch(
        h,
        c,
        Some(fy.clone()),
        vec![turn("barrier", 6, None), y, dy, fy],
        14,
    )
    .await;
}

#[tokio::test]
async fn delivery_processed_during_branch_switch() {
    let (mut h, mut c) = initialized_subagents().await;
    open_subagents_session(&mut h, &mut c).await;
    let y = requested_at(member_request("y", 7, "Y"), 10);
    let dy = collab_delivered_ok(8, "y", "m");
    let fy = collab_result(9, "y", "m", json!({"status":"completed"}));
    c.event("other", y.clone());
    c.event("other", dy.clone());
    c.event("main", requested_at(member_request("x", 9, "X"), 20));
    c.event("main", changed("other", 10));
    c.answer(
        "session.turn.get",
        json!({"branchId":"other","through":8,"turn":null}),
    )
    .await;
    c.answer("session.history", page(8, json!([y, dy]))).await;
    let pending = requested_at(member_pending("y", 7, "Y", true), 10);
    c.answer(
        "session.collaboration.pending",
        json!({"branchId":"other","through":8,"requests":[pending]}),
    )
    .await;
    let verify = c.call("session.branches").await;
    c.event("other", fy.clone());
    c.event("main", collab_delivered_ok(11, "x", "m"));
    c.ok(&verify, cross_branch_tree(11, 9));
    let barrier = turn("barrier", 10, None);
    c.event("other", barrier.clone());
    finish_switch(h, c, None, vec![y, dy, fy, barrier], 12).await;
}

fn three_branches(main: u64, second: u64, third: u64) -> Value {
    let mut tree = tree_with_default(main, second, "main");
    let branch = json!({
        "branchId":"third","head":third,"parentBranchId":"main","branchPoint":5,"state":"open"
    });
    tree["branches"].as_array_mut().unwrap().push(branch);
    tree
}

#[tokio::test]
async fn three_branches_four_ops() {
    for late in [true, false] {
        let (mut h, mut c) = initialized_subagents().await;
        open_subagents_session(&mut h, &mut c).await;
        let child = child_session_id("m");
        h.request(3, "session/resume", replay()).await;
        c.answer("session.attach", json!({"sequence":8})).await;
        c.answer("session.branches", three_branches(8, 30, 8)).await;
        c.answer("session.history", page(8, json!([]))).await;
        c.answer(
            "session.collaboration.pending",
            json!({"branchId":"main","through":8,"requests":[]}),
        )
        .await;
        let b = requested_at(member_pending("b", 30, "B", false), 20);
        c.answer(
            "session.collaboration.pending",
            json!({"branchId":"other","through":30,"requests":[b]}),
        )
        .await;
        let read = c.call("session.collaboration.pending").await;
        assert_eq!(read["params"]["branchId"], "third");
        c.event("main", requested_at(member_request("a", 9, "A"), 10));
        c.event("main", collab_delivered_ok(10, "a", "m"));
        c.event(
            "main",
            collab_result(11, "a", "m", json!({"status":"completed"})),
        );
        c.event("other", collab_delivered_ok(31, "b", "m"));
        c.event(
            "other",
            collab_result(32, "b", "m", json!({"status":"completed"})),
        );
        c.event("third", requested_at(member_request("y", 9, "Y"), 30));
        c.event("third", collab_delivered_ok(10, "y", "m"));
        let y = requested_at(member_pending("y", 9, "Y", true), 30);
        c.ok(
            &read,
            json!({"branchId":"third","through":10,"requests":[y]}),
        );
        let verify = c.call("session.branches").await;
        let fail = collab_result(11, "y", "m", json!({"status":"failed","reason":"Y failed"}));
        if !late {
            c.event("third", fail.clone());
        }
        c.event("main", requested_at(member_request("z", 12, "Z"), 40));
        c.event("main", collab_delivered_ok(13, "z", "m"));
        if late {
            c.event("third", fail);
        }
        c.ok(&verify, three_branches(13, 32, 11));
        let frames = resume_updates(&mut h, 3).await;
        assert_eq!(last_subagent_title(&frames, ""), "Z");
        assert_eq!(
            frames
                .iter()
                .filter(|f| f["sessionId"] == child && f["update"]["state"] == "running")
                .count(),
            1
        );
        let failures = frames
            .iter()
            .filter(|f| f["sessionId"] == child && f["update"]["error"]["message"] == "Y failed")
            .count();
        assert_eq!(failures, usize::from(!late));
        let parent = frames
            .iter()
            .rev()
            .find(|f| f["sessionId"] == "session" && f["update"]["sessionUpdate"] == "state_update")
            .unwrap();
        assert_eq!(
            parent["update"]["background"],
            json!([{"type":"subagent","sessionId":child}])
        );
        c.event(
            "main",
            collab_result(14, "z", "m", json!({"status":"completed"})),
        );
        assert_member_completes_end_turn(&mut h, &child).await;
        h.finish().await;
    }
}
