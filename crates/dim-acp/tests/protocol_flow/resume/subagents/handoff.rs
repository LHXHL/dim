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

#[tokio::test]
async fn switch_keeps_target_result_at_read_boundary() {
    let (mut h, mut c) = resume_y(false).await;
    c.event("main", changed("other", 9));
    let read = c.call("session.turn.get").await;
    let y = requested_at(member_request("y", 9, "Y"), 10);
    let dy = requested_at(collab_delivered_ok(10, "y", "m"), 11);
    let fy = requested_at(
        collab_result(11, "y", "m", json!({"status":"failed","reason":"Y failed"})),
        12,
    );
    c.event("other", fy.clone());
    c.ok(&read, json!({"branchId":"other","through":11,"turn":null}));
    c.answer("session.history", page(11, json!([y, dy, fy])))
        .await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId":"other","through":11,"requests":[]}),
    )
    .await;
    c.answer("session.branches", cross_branch_tree(9, 11)).await;
    c.event("other", turn("barrier", 12, None));
    let live = until_turn(&mut h).await;
    assert_member_idle(&live, "error");
    assert_eq!(
        live.iter()
            .filter(|f| f["update"]["error"]["message"] == "Y failed")
            .count(),
        1
    );
    c.event("other", dy);
    c.event("other", fy);
    c.event("other", turn("barrier", 13, Some("done")));
    c.event("other", turn("next", 14, None));
    assert_no_member_update(&until_turn(&mut h).await);
    h.finish().await;
}

fn assert_no_member_update(frames: &[Value]) {
    let child = child_session_id("m");
    assert!(
        !frames
            .iter()
            .any(|f| f["sessionId"] == child || f["update"]["sessionId"] == child),
        "{frames:?}"
    );
}

#[tokio::test]
async fn duplicate_live_delivery_and_result_after_replay_and_reconnect() {
    for reconnect in [false, true] {
        for ended in [false, true] {
            let (mut h, mut c) = initialized_subagents().await;
            open_subagents_session(&mut h, &mut c).await;
            let [x, dx, fx] = x_events();
            let mut history = vec![x, dx];
            if ended {
                history.push(fx);
            }
            for event in &history {
                c.event("main", event.clone());
            }
            let cut = if ended { 11 } else { 10 };
            if reconnect {
                c.frames.send(json!("fixture")).unwrap();
                assert_eq!(c.next_method().await, "reconnected");
                c.answer("session.attach", json!({"sequence":cut})).await;
                c.answer("session.branches", tree_with_default(cut, 8, "main"))
                    .await;
                c.answer("session.history", page(cut, json!([]))).await;
                while h.frame().await["params"]["update"]["sessionUpdate"] != "config_option_update"
                {
                }
            } else {
                h.request(3, "session/resume", replay()).await;
                c.answer("session.attach", json!({"sequence":cut})).await;
                c.answer("session.branches", tree_with_default(cut, 8, "main"))
                    .await;
                c.answer("session.history", page(cut, json!(history))).await;
                let pending = if ended {
                    json!([])
                } else {
                    json!([requested_at(member_pending("x", 9, "X", true), 20)])
                };
                c.answer(
                    "session.collaboration.pending",
                    json!({"branchId":"main","through":cut,"requests":pending}),
                )
                .await;
                c.answer(
                    "session.collaboration.pending",
                    json!({"branchId":"other","through":8,"requests":[]}),
                )
                .await;
                c.answer("session.branches", tree_with_default(cut, 8, "main"))
                    .await;
                resume_updates(&mut h, 3).await;
            }
            for event in history {
                c.event("main", event);
            }
            c.event("main", turn("barrier", cut + 1, None));
            assert_no_member_update(&until_turn(&mut h).await);
            h.finish().await;
        }
    }
}

#[tokio::test]
async fn pending_before_delivery_after_approval() {
    let (mut h, mut c) = initialized_subagents().await;
    open_subagents_session(&mut h, &mut c).await;
    let child = child_session_id("m");
    let y = member_request("y", 9, "Y");
    let dy = collab_delivered_ok(10, "y", "m");
    c.event("main", y.clone());
    c.frames
        .send(json!({"jsonrpc":"2.0","method":"approval.request",
        "params":member_approval_request("p","route","t","call")}))
        .unwrap();
    c.answer(MEMBER_DETAIL, member_detail("y", "m", "route"))
        .await;
    assert_eq!(
        session_update(&mut h, "session", "subagent_update").await["sessionId"],
        child
    );
    let perm = next_request(&mut h, "session/request_permission").await;
    assert_eq!(perm["params"]["sessionId"], child);
    for (id, cut, delivered) in [(3, 9, false), (4, 10, true), (5, 10, true)] {
        h.request(id, "session/resume", replay()).await;
        c.answer("session.attach", json!({"sequence":cut})).await;
        c.answer("session.branches", tree_with_default(cut, 8, "main"))
            .await;
        let history = if delivered {
            json!([y, dy])
        } else {
            json!([y])
        };
        c.answer("session.history", page(cut, history)).await;
        c.answer(
            "session.collaboration.pending",
            json!({"branchId":"main","through":cut,
            "requests":[member_pending("y",9,"Y",delivered)]}),
        )
        .await;
        c.answer(
            "session.collaboration.pending",
            json!({"branchId":"other","through":8,"requests":[]}),
        )
        .await;
        let verify = c.call("session.branches").await;
        if !delivered {
            c.event("main", dy.clone());
        }
        c.ok(&verify, tree_with_default(10, 8, "main"));
        let frames = resume_updates(&mut h, id).await;
        assert_eq!(
            frames.last().unwrap()["update"]["background"],
            json!([{"type":"subagent","sessionId":child}])
        );
        assert!(
            !frames
                .iter()
                .any(|f| f["sessionId"] == child && f["update"]["state"] == "idle")
        );
    }
    reply_permission(&mut h, &perm, "reject_once").await;
    c.answer("approval.respond", json!({})).await;
    h.finish().await;
}

#[tokio::test]
async fn same_sibling_after_disconnect() {
    let (mut h, mut c) = resume_y(false).await;
    let child = child_session_id("m");
    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    c.answer("session.attach", json!({"sequence":8})).await;
    c.answer("session.branches", tree_with_default(8, 11, "main"))
        .await;
    c.answer("session.history", page(8, json!([]))).await;
    while h.frame().await["params"]["update"]["sessionUpdate"] != "config_option_update" {}
    c.event("other", requested_at(member_request("x", 12, "X"), 20));
    c.event("other", requested_at(collab_delivered_ok(13, "x", "m"), 21));
    let mut request = member_approval_request("p", "route", "t", "call");
    request["branchId"] = json!("other");
    c.frames
        .send(json!({"jsonrpc":"2.0","method":"approval.request","params":request}))
        .unwrap();
    let detail = member_detail("x", "m", "route");
    c.answer(MEMBER_DETAIL, detail.clone()).await;
    let permission = next_request(&mut h, "session/request_permission").await;
    assert_eq!(permission["params"]["sessionId"], child);
    reply_permission(&mut h, &permission, "allow_once").await;
    c.answer(MEMBER_DETAIL, detail).await;
    c.answer("approval.respond", json!({})).await;
    c.frames
        .send(
            json!({"jsonrpc":"2.0","method":"approval.resolved","params":{
                "sessionId":"session","branchId":"other","requestId":"p","decision":"allow"
            }}),
        )
        .unwrap();
    c.event("other", failure(22));
    c.event("main", turn("barrier", 9, None));
    let live = until_turn(&mut h).await;
    for id in [4, 5] {
        let frames = replay_main_with_open_other(
            &mut h,
            &mut c,
            id,
            9,
            22,
            json!([turn("barrier", 9, None)]),
        )
        .await;
        assert_member_idle(&frames, "error");
    }
    assert_live_failure(&live);
    h.finish().await;
}

#[tokio::test]
async fn admission_after_approval_only_completion() {
    check_admission(false).await;
}

#[tokio::test]
async fn admission_reverses_request_order() {
    check_admission(true).await;
}

#[tokio::test]
async fn held_completion_before_or_after_new_failure() {
    for cross in [false, true] {
        for late_x in [false, true] {
            let (mut h, mut c) = initialized_subagents().await;
            open_subagents_session(&mut h, &mut c).await;
            let child = child_session_id("m");
            let x = member_request("x", 9, "X");
            let dx = collab_delivered_ok(10, "x", "m");
            let fx = collab_result(11, "x", "m", json!({"status":"completed"}));
            let y = member_request("y", 12, "Y");
            let dy = collab_delivered_ok(13, "y", "m");
            let fy = collab_result(14, "y", "m", json!({"status":"failed","reason":"Y failed"}));
            let (cut, events, main_pending, other_pending) = if cross {
                (
                    9,
                    json!([x]),
                    json!([member_pending("x", 9, "X", false)]),
                    json!([member_pending("y", 12, "Y", true)]),
                )
            } else {
                (
                    13,
                    json!([x, dx, fx, y, dy]),
                    json!([member_pending("y", 12, "Y", true)]),
                    json!([]),
                )
            };
            let other = if cross { 13 } else { 8 };
            let branch = if cross { "other" } else { "main" };
            h.request(3, "session/resume", replay()).await;
            c.answer("session.attach", json!({"sequence":cut})).await;
            c.answer("session.branches", tree_with_default(cut, 8, "main"))
                .await;
            c.answer("session.history", page(cut, events)).await;
            c.answer(
                "session.collaboration.pending",
                json!({"branchId":"main","through":cut,"requests":main_pending}),
            )
            .await;
            let read = c.call("session.collaboration.pending").await;
            c.event("main", dx.clone());
            if !late_x {
                c.event("main", fx.clone());
            }
            c.ok(
                &read,
                json!({"branchId":"other","through":other,"requests":other_pending}),
            );
            let verify = c.call("session.branches").await;
            c.event(branch, fy.clone());
            if late_x {
                c.event("main", fx.clone());
            }
            let (mh, oh, history) = if cross {
                (11, 14, json!([x, dx, fx]))
            } else {
                (14, 8, json!([x, dx, fx, y, dy, fy]))
            };
            c.ok(&verify, tree_with_default(mh, oh, "main"));
            let first = resume_updates(&mut h, 3).await;
            for frames in [
                first,
                replay_main_with_open_other(&mut h, &mut c, 4, mh, oh, history.clone()).await,
                replay_main_with_open_other(&mut h, &mut c, 5, mh, oh, history).await,
            ] {
                let post = post_replay_frames(&frames);
                assert_member_idle(post, "error");
                assert_eq!(last_subagent_title(&frames, ""), "Y");
                assert_eq!(
                    post.iter()
                        .filter(|f| f["sessionId"] == child
                            && f["update"]["sessionUpdate"] == "replay_complete")
                        .count(),
                    1
                );
                assert_eq!(
                    post.iter()
                        .filter(|f| f["sessionId"] == child
                            && f["update"]["error"]["message"] == "Y failed")
                        .count(),
                    1
                );
                assert!(!post.iter().any(
                    |f| f["update"]["title"] == "X" || f["update"]["stopReason"] == "end_turn"
                ));
            }
            h.finish().await;
        }
    }
}

#[tokio::test]
async fn disconnected_member_on_ended_branch_is_retired_on_replay() {
    let (mut h, mut c) = resume_y(false).await;
    let mut tree = tree_with_default(8, 11, "main");
    tree["branches"][1]["state"] = json!("ended");
    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    c.answer("session.attach", json!({"sequence":8})).await;
    c.answer("session.branches", tree.clone()).await;
    c.answer("session.history", page(8, json!([]))).await;
    while h.frame().await["params"]["update"]["sessionUpdate"] != "config_option_update" {}
    h.request(4, "session/resume", replay()).await;
    c.answer("session.attach", json!({"sequence":8})).await;
    c.answer("session.branches", tree.clone()).await;
    c.answer("session.history", page(8, json!([]))).await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId":"main","through":8,"requests":[]}),
    )
    .await;
    c.answer("session.branches", tree).await;
    let frames = resume_updates(&mut h, 4).await;
    let child = child_session_id("m");
    let idle = json!({"state":"idle"});
    assert!(frames.iter().any(|f| f["sessionId"] == child
        && f["update"]["state"] == "idle"
        && f["update"].get("stopReason").is_none()));
    assert!(
        frames
            .iter()
            .any(|f| f["update"]["sessionId"] == child && f["update"]["state"] == idle)
    );
    assert_eq!(frames.last().unwrap()["update"]["background"], json!([]));
    h.finish().await;
}

async fn check_admission(reverse: bool) {
    let (mut h, mut c) = initialized_subagents().await;
    open_subagents_session(&mut h, &mut c).await;
    let child = child_session_id("m");
    let time = if reverse { 5 } else { 20 };
    let x = requested_at(member_request("x", 9, "X"), time);
    if reverse {
        c.event("main", x.clone());
        h.request(3, "session/resume", replay()).await;
        c.answer("session.attach", json!({"sequence":9})).await;
        c.answer("session.branches", tree_with_default(9, 10, "main"))
            .await;
        c.answer("session.history", page(9, json!([x]))).await;
        let pending = requested_at(member_pending("x", 9, "X", false), time);
        c.answer(
            "session.collaboration.pending",
            json!({
            "branchId":"main","through":9,"requests":[pending]}),
        )
        .await;
        c.answer(
            "session.collaboration.pending",
            json!({
            "branchId":"other","through":10,"requests":[member_pending("y",9,"Y",true)]}),
        )
        .await;
        c.answer("session.branches", tree_with_default(9, 10, "main"))
            .await;
        assert_resumed_member_active(&resume_updates(&mut h, 3).await, &child, "", "Y", true);
    } else {
        c.event("other", member_request("y", 9, "Y"));
        c.event("other", collab_delivered_ok(10, "y", "m"));
        let mut request = member_approval_request("p", "route", "t", "call");
        request["branchId"] = json!("other");
        c.frames
            .send(json!({"jsonrpc":"2.0","method":"approval.request","params":request}))
            .unwrap();
        let detail = member_detail("y", "m", "route");
        c.answer(MEMBER_DETAIL, detail.clone()).await;
        assert_eq!(
            session_update(&mut h, "session", "subagent_update").await["sessionId"],
            child
        );
        let permission = next_request(&mut h, "session/request_permission").await;
        assert_eq!(permission["params"]["sessionId"], child);
        reply_permission(&mut h, &permission, "allow_once").await;
        c.answer(MEMBER_DETAIL, detail).await;
        let answer = c.call("approval.respond").await;
        assert_eq!(answer["params"]["branchId"], "other");
        c.ok(&answer, json!({}));
        c.frames
            .send(
                json!({"jsonrpc":"2.0","method":"approval.resolved","params":{
                    "sessionId":"session","branchId":"other","requestId":"p","decision":"allow"
                }}),
            )
            .unwrap();
    }
    let fy = requested_at(
        collab_result(11, "y", "m", json!({"status":"completed"})),
        12,
    );
    c.event("other", fy.clone());
    loop {
        let f = h.frame().await;
        if f["params"]["sessionId"] == child && f["params"]["update"]["state"] == "idle" {
            assert_eq!(f["params"]["update"]["stopReason"], "end_turn");
            break;
        }
    }
    if !reverse {
        c.event("main", x.clone());
    }
    let dx = requested_at(collab_delivered_ok(10, "x", "m"), 21);
    let barrier = turn("barrier", 11, None);
    c.event("main", dx.clone());
    c.event("other", fy.clone());
    c.event("main", barrier.clone());
    let live = until_turn(&mut h).await;
    let background = json!([{"type":"subagent","sessionId":child}]);
    let check = |frames: &[Value]| {
        assert!(
            frames
                .iter()
                .any(|f| f["sessionId"] == child && f["update"]["state"] == "running"),
            "{frames:?}"
        );
        assert!(frames.iter().any(
            |f| f["update"]["sessionId"] == child && f["update"]["state"]["state"] == "running"
        ));
        assert_eq!(frames.last().unwrap()["update"]["background"], background);
    };
    check(&live);
    assert_eq!(last_subagent_title(&live, ""), "X");
    for id in [4, 5] {
        h.request(id, "session/resume", replay()).await;
        c.answer("session.attach", json!({"sequence":11})).await;
        c.answer("session.branches", tree_with_default(11, 11, "main"))
            .await;
        c.answer("session.history", page(11, json!([x, dx, barrier])))
            .await;
        let pending = requested_at(member_pending("x", 9, "X", true), time);
        c.answer(
            "session.collaboration.pending",
            json!({
            "branchId":"main","through":11,"requests":[pending]}),
        )
        .await;
        c.answer(
            "session.collaboration.pending",
            json!({
            "branchId":"other","through":11,"requests":[]}),
        )
        .await;
        c.answer("session.branches", tree_with_default(11, 11, "main"))
            .await;
        let frames = resume_updates(&mut h, id).await;
        assert_eq!(last_subagent_title(&frames, ""), "X");
        check(post_replay_frames(&frames));
    }
    let fx = requested_at(failure(12), 25);
    c.event("other", fy);
    c.event("main", fx.clone());
    assert_eq!(
        session_update(&mut h, &child, "state_update").await["error"]["message"],
        "X failed"
    );
    for id in [6, 7] {
        let history = json!([x, dx, barrier, fx]);
        assert_failure(&replay_main_with_open_other(&mut h, &mut c, id, 12, 11, history).await);
    }
    h.finish().await;
}

fn x_events() -> [Value; 3] {
    [
        requested_at(member_request("x", 9, "X"), 20),
        requested_at(collab_delivered_ok(10, "x", "m"), 21),
        failure(11),
    ]
}

fn failure(seq: u64) -> Value {
    requested_at(
        collab_result(
            seq,
            "x",
            "m",
            json!({"status":"failed","reason":"X failed"}),
        ),
        22,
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
    let dy = requested_at(collab_delivered_ok(8, "y", "m"), 11);
    let fy = requested_at(
        collab_result(9, "y", "m", json!({"status":"completed"})),
        12,
    );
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
    c.event("main", requested_at(collab_delivered_ok(11, "x", "m"), 21));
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
        c.event("other", requested_at(collab_delivered_ok(31, "b", "m"), 21));
        c.event(
            "other",
            requested_at(
                collab_result(32, "b", "m", json!({"status":"completed"})),
                22,
            ),
        );
        c.event("third", requested_at(member_request("y", 9, "Y"), 30));
        c.event("third", requested_at(collab_delivered_ok(10, "y", "m"), 31));
        let y = requested_at(member_pending("y", 9, "Y", true), 30);
        c.ok(
            &read,
            json!({"branchId":"third","through":10,"requests":[y]}),
        );
        let verify = c.call("session.branches").await;
        let fail = requested_at(
            collab_result(11, "y", "m", json!({"status":"failed","reason":"Y failed"})),
            32,
        );
        if !late {
            c.event("third", fail.clone());
        }
        c.event("main", requested_at(member_request("z", 12, "Z"), 40));
        c.event("main", requested_at(collab_delivered_ok(13, "z", "m"), 41));
        if late {
            c.event("third", fail);
        }
        c.ok(&verify, three_branches(13, 32, 11));
        let frames = resume_updates(&mut h, 3).await;
        assert_eq!(last_subagent_title(&frames, ""), "Z");
        let running: Vec<_> = frames
            .iter()
            .enumerate()
            .filter(|(_, f)| f["sessionId"] == child && f["update"]["state"] == "running")
            .map(|(i, _)| {
                let mirror = &frames[i + 1]["update"];
                assert_eq!(mirror["sessionId"], child);
                assert_eq!(mirror["state"]["state"], "running");
                last_subagent_title(&frames[..=i + 1], "")
            })
            .collect();
        assert_eq!(running, ["Y", "Z"]);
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
            requested_at(
                collab_result(14, "z", "m", json!({"status":"completed"})),
                42,
            ),
        );
        assert_member_completes_end_turn(&mut h, &child).await;
        h.finish().await;
    }
}
