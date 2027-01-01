use super::*;

#[path = "subagents/content.rs"]
mod content;
#[path = "subagents/handoff.rs"]
mod handoff;

fn requested_at(mut value: Value, millis: u64) -> Value {
    let key = if value.get("startedAt").is_some() {
        "startedAt"
    } else {
        "create_at"
    };
    value[key] = json!(millis);
    value
}

fn child_session_id(member: &str) -> String {
    json!(["subagent", "session", member]).to_string()
}

pub(super) fn collab_request(id: &str, seq: u64, title: Option<&str>) -> Value {
    let mut data = json!({
        "turn_id": "turn",
        "request_id": "request",
        "call_id": id,
        "target": {"kind": "agent", "agent_id": "helper"},
        "prompt": "do work"
    });
    if let Some(title) = title {
        data["title"] = json!(title);
    }
    json!({
        "id": id,
        "sequence": seq,
        "create_at": seq,
        "type": "collaboration",
        "name": "request",
        "data": data
    })
}

pub(super) fn collab_delivered_ok(seq: u64, op_event_id: &str, member: &str) -> Value {
    json!({
        "id": format!("del-{seq}"),
        "sequence": seq,
        "create_at": seq,
        "type": "collaboration",
        "name": "delivered",
        "data": {
            "op_event_id": op_event_id,
            "status": "ok",
            "agent_id": "helper",
            "session_id": member
        }
    })
}

fn collab_delivered_err(seq: u64, op_event_id: &str) -> Value {
    json!({
        "id": format!("del-{seq}"),
        "sequence": seq,
        "create_at": seq,
        "type": "collaboration",
        "name": "delivered",
        "data": {
            "op_event_id": op_event_id,
            "status": "error",
            "error": "member_create_failed"
        }
    })
}

fn collab_result(seq: u64, request_event_id: &str, member: &str, outcome: Value) -> Value {
    let mut data = json!({
        "request_event_id": request_event_id,
        "agent_id": "helper",
        "session_id": member,
        "text": "summary"
    });
    for (k, v) in outcome.as_object().unwrap() {
        data[k] = v.clone();
    }
    json!({
        "id": format!("res-{seq}"),
        "sequence": seq,
        "create_at": seq,
        "type": "collaboration",
        "name": "result",
        "data": data
    })
}

fn exec_started(seq: u64) -> Value {
    json!({
        "id": format!("exec-{seq}"),
        "sequence": seq,
        "create_at": 1,
        "type": "exec",
        "name": "started",
        "data": {
            "turn_id": "turn",
            "request_id": "request",
            "call_id": "exec-call",
            "task_id": "job",
            "description": "build",
            "output_path": ""
        }
    })
}

async fn session_update(h: &mut Harness, expected_session: &str, kind: &str) -> Value {
    let f = h.frame().await;
    assert_eq!(f["method"], "session/update", "{f}");
    assert_eq!(f["params"]["sessionId"], expected_session, "{f}");
    assert_eq!(f["params"]["update"]["sessionUpdate"], kind, "{f}");
    f["params"]["update"].clone()
}

#[tokio::test]
async fn live_subagent_announces_runs_in_background_and_settles_in_order() {
    let (mut h, c) = open(false).await;
    let child = child_session_id("member-1");
    let exec_id = json!(["main", "request", "exec-call"]).to_string();

    c.event("main", turn("turn", 9, None));
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["state"],
        "running"
    );
    c.event("main", exec_started(10));
    session_update(&mut h, "session", "tool_call_update").await;
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["background"],
        json!([{"type": "tool_call", "toolCallId": exec_id}])
    );

    c.event("main", collab_request("req-1", 11, Some("Investigator")));
    c.event("main", collab_delivered_ok(12, "req-1", "member-1"));

    let announce = session_update(&mut h, "session", "subagent_update").await;
    assert_eq!(
        announce,
        json!({
            "sessionUpdate": "subagent_update",
            "sessionId": child,
            "title": "Investigator"
        })
    );
    let child_running = session_update(&mut h, &child, "state_update").await;
    assert_eq!(
        child_running,
        json!({"sessionUpdate": "state_update", "state": "running"})
    );
    let mirror_running = session_update(&mut h, "session", "subagent_update").await;
    assert_eq!(
        mirror_running,
        json!({
            "sessionUpdate": "subagent_update",
            "sessionId": child,
            "state": {"state": "running"}
        })
    );
    let parent_bg = session_update(&mut h, "session", "state_update").await;
    assert_eq!(parent_bg["state"], "running");
    assert_eq!(
        parent_bg["background"],
        json!([
            {"type": "tool_call", "toolCallId": exec_id},
            {"type": "subagent", "sessionId": child}
        ])
    );

    c.event("main", turn("turn", 13, Some("done")));
    let parent_idle = session_update(&mut h, "session", "state_update").await;
    assert_eq!(parent_idle["state"], "idle");
    assert_eq!(parent_idle["stopReason"], "end_turn");
    assert_eq!(
        parent_idle["background"],
        json!([
            {"type": "tool_call", "toolCallId": exec_id},
            {"type": "subagent", "sessionId": child}
        ])
    );

    c.event(
        "main",
        collab_result(14, "req-1", "member-1", json!({"status": "completed"})),
    );
    let child_idle = session_update(&mut h, &child, "state_update").await;
    assert_eq!(
        child_idle,
        json!({"sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn"})
    );
    let mirror_idle = session_update(&mut h, "session", "subagent_update").await;
    assert_eq!(
        mirror_idle,
        json!({
            "sessionUpdate": "subagent_update",
            "sessionId": child,
            "state": {"state": "idle", "stopReason": "end_turn"}
        })
    );
    let parent_after = session_update(&mut h, "session", "state_update").await;
    assert_eq!(parent_after["state"], "idle");
    assert_eq!(
        parent_after["background"],
        json!([{"type": "tool_call", "toolCallId": exec_id}])
    );

    c.event("main", collab_request("req-2", 15, None));
    c.event("main", collab_delivered_ok(16, "req-2", "member-1"));
    assert_eq!(
        session_update(&mut h, &child, "state_update").await["state"],
        "running"
    );
    assert_eq!(
        session_update(&mut h, "session", "subagent_update").await,
        json!({
            "sessionUpdate": "subagent_update",
            "sessionId": child,
            "state": {"state": "running"}
        })
    );
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["background"],
        json!([
            {"type": "tool_call", "toolCallId": exec_id},
            {"type": "subagent", "sessionId": child}
        ])
    );

    c.event(
        "main",
        collab_result(17, "req-1", "member-1", json!({"status": "completed"})),
    );
    c.event(
        "main",
        collab_result(
            18,
            "req-2",
            "member-1",
            json!({"status": "failed", "reason": "boom"}),
        ),
    );
    let child_failed = session_update(&mut h, &child, "state_update").await;
    assert_eq!(child_failed["state"], "idle");
    assert_eq!(child_failed["stopReason"], "error");
    assert_eq!(child_failed["error"]["message"], "boom");
    let mirror_failed = session_update(&mut h, "session", "subagent_update").await;
    assert_eq!(mirror_failed["sessionId"], child);
    assert_eq!(mirror_failed["state"]["state"], "idle");
    assert_eq!(mirror_failed["state"]["stopReason"], "error");
    assert_eq!(mirror_failed["state"]["error"]["message"], "boom");
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["background"],
        json!([{"type": "tool_call", "toolCallId": exec_id}])
    );

    c.event("main", collab_request("req-3", 19, None));
    c.event("main", collab_delivered_ok(20, "req-3", "member-1"));
    session_update(&mut h, &child, "state_update").await;
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, "session", "state_update").await;
    c.event(
        "main",
        collab_result(
            21,
            "req-3",
            "member-1",
            json!({"status": "cancelled", "reason": "stopped"}),
        ),
    );
    assert_eq!(
        session_update(&mut h, &child, "state_update").await,
        json!({"sessionUpdate": "state_update", "state": "idle", "stopReason": "cancelled"})
    );
    assert_eq!(
        session_update(&mut h, "session", "subagent_update").await,
        json!({
            "sessionUpdate": "subagent_update",
            "sessionId": child,
            "state": {"state": "idle", "stopReason": "cancelled"}
        })
    );
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["background"],
        json!([{"type": "tool_call", "toolCallId": exec_id}])
    );

    h.finish().await;
}

#[tokio::test]
async fn failed_or_non_request_delivery_emits_no_subagent_updates() {
    let (mut h, mut c) = open(false).await;
    c.event("main", collab_request("req-bad", 9, Some("Bad")));
    c.event("main", collab_delivered_err(10, "req-bad"));
    c.event("main", collab_delivered_ok(11, "msg-op", "member-msg"));

    h.request(3, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    assert_eq!(h.frame().await["id"], 3);
    h.finish().await;
}

const MEMBER_DETAIL: &str = "session.collaboration.approval.get";

fn member_approval_request(request_id: &str, route: &str, turn_id: &str, call_id: &str) -> Value {
    json!({
        "sessionId": "session",
        "branchId": "main",
        "requestId": request_id,
        "env": "local",
        "source": {"kind": "tool", "turn_id": turn_id, "request_id": "model", "call_id": call_id},
        "call": {"name": "member_approval_allow", "input": {"approvalId": route}},
        "reason": "Member needs approval"
    })
}

fn member_detail(delegation_id: &str, member: &str, route: &str) -> Value {
    json!({
        "state": "pending",
        "approvalId": route,
        "descriptor": {
            "delegationId": delegation_id,
            "member": {"agentId": "helper", "sessionId": member, "branchId": "main"},
            "requestId": "member-req",
            "call": {"name": "exec", "input": {"command": "cargo test"}},
            "reason": "Run tests"
        }
    })
}

async fn reply_permission(h: &mut Harness, request: &Value, option_id: &str) {
    send(
        &mut h.writer,
        json!({
            "jsonrpc": "2.0",
            "id": request["id"],
            "result": {"outcome": {"outcome": "selected", "optionId": option_id}}
        }),
    )
    .await;
}

#[tokio::test]
async fn member_approvals_route_to_child_sessions_while_parent_delegation_stays_on_root() {
    let (mut h, mut c) = open(false).await;
    let child_a = child_session_id("member-a");
    let child_b = child_session_id("member-b");

    c.frames
        .send(json!({
            "jsonrpc": "2.0",
            "method": "approval.request",
            "params": {
                "sessionId": "session",
                "branchId": "main",
                "requestId": "delegate-approval",
                "env": "local",
                "source": {"kind": "tool", "turn_id": "turn", "request_id": "model", "call_id": "agent-1"},
                "call": {"name": "agent", "input": {"prompt": "help"}},
                "reason": "Spawn subagent"
            }
        }))
        .unwrap();
    let parent_perm = h.frame().await;
    assert_eq!(parent_perm["method"], "session/request_permission");
    assert_eq!(parent_perm["params"]["sessionId"], "session");
    assert_eq!(parent_perm["params"]["subject"]["type"], "tool_call");
    reply_permission(&mut h, &parent_perm, "allow_once").await;
    let parent_ans = c.call("approval.respond").await;
    assert_eq!(parent_ans["params"]["sessionId"], "session");
    assert_eq!(parent_ans["params"]["requestId"], "delegate-approval");
    assert_eq!(parent_ans["params"]["decision"], "allow");
    c.ok(&parent_ans, json!({}));
    c.frames
        .send(json!({
            "jsonrpc": "2.0",
            "method": "approval.resolved",
            "params": {"sessionId": "session", "branchId": "main", "requestId": "delegate-approval", "decision": "allow"}
        }))
        .unwrap();

    c.event("main", collab_request("req-a", 9, Some("Worker A")));
    c.event("main", collab_delivered_ok(10, "req-a", "member-a"));
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, &child_a, "state_update").await;
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, "session", "state_update").await;

    c.event("main", collab_request("req-b", 11, Some("Worker B")));
    c.frames
        .send(json!({
            "jsonrpc": "2.0",
            "method": "approval.request",
            "params": member_approval_request("app-a", "route-a", "turn", "allow-a")
        }))
        .unwrap();
    c.frames
        .send(json!({
            "jsonrpc": "2.0",
            "method": "approval.request",
            "params": member_approval_request("app-b", "route-b", "turn", "allow-b")
        }))
        .unwrap();
    let d1 = c.call(MEMBER_DETAIL).await;
    let d2 = c.call(MEMBER_DETAIL).await;
    let (da, db) = if d1["params"]["requestId"] == "app-a" {
        (d1, d2)
    } else {
        (d2, d1)
    };
    let detail_a = member_detail("req-a", "member-a", "route-a");
    let detail_b = member_detail("req-b", "member-b", "route-b");
    c.ok(&da, detail_a.clone());
    let perm_a = h.frame().await;
    assert_eq!(perm_a["method"], "session/request_permission");
    assert_eq!(perm_a["params"]["sessionId"], child_a);
    assert!(perm_a["params"].get("subject").is_none(), "{perm_a}");

    c.ok(&db, detail_b.clone());
    let early_announce = session_update(&mut h, "session", "subagent_update").await;
    assert_eq!(
        early_announce,
        json!({
            "sessionUpdate": "subagent_update",
            "sessionId": child_b,
            "title": "Worker B"
        })
    );
    let perm_b = h.frame().await;
    assert_eq!(perm_b["method"], "session/request_permission");
    assert_eq!(perm_b["params"]["sessionId"], child_b);
    assert!(perm_b["params"].get("subject").is_none(), "{perm_b}");

    c.event("main", collab_delivered_ok(12, "req-b", "member-b"));
    assert_eq!(
        session_update(&mut h, &child_b, "state_update").await["state"],
        "running"
    );
    assert_eq!(
        session_update(&mut h, "session", "subagent_update").await["sessionId"],
        child_b
    );
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["background"],
        json!([
            {"type": "subagent", "sessionId": child_a},
            {"type": "subagent", "sessionId": child_b}
        ])
    );

    reply_permission(&mut h, &perm_b, "reject_once").await;
    let ans_b = c.call("approval.respond").await;
    assert_eq!(
        ans_b["params"],
        json!({"sessionId": "session", "branchId": "main", "requestId": "app-b", "decision": "deny"})
    );
    c.ok(&ans_b, json!({}));

    reply_permission(&mut h, &perm_a, "allow_once").await;
    c.answer(MEMBER_DETAIL, detail_a).await;
    let ans_a = c.call("approval.respond").await;
    assert_eq!(
        ans_a["params"],
        json!({"sessionId": "session", "branchId": "main", "requestId": "app-a", "decision": "allow"})
    );
    c.ok(&ans_a, json!({}));

    c.frames
        .send(json!({
            "jsonrpc": "2.0",
            "method": "approval.request",
            "params": member_approval_request("app-err", "route-err", "turn", "allow-err")
        }))
        .unwrap();
    let d_err = c.call(MEMBER_DETAIL).await;
    c.reject(&d_err, "unavailable");
    let fallback_perm = h.frame().await;
    assert_eq!(fallback_perm["method"], "session/request_permission");
    assert_eq!(fallback_perm["params"]["sessionId"], "session");
    assert_eq!(
        fallback_perm["params"]["options"],
        json!([{"optionId": "reject_once", "name": "Reject once", "kind": "reject_once"}])
    );
    reply_permission(&mut h, &fallback_perm, "reject_once").await;
    let ans_err = c.call("approval.respond").await;
    assert_eq!(ans_err["params"]["requestId"], "app-err");
    assert_eq!(ans_err["params"]["decision"], "deny");
    c.ok(&ans_err, json!({}));

    h.finish().await;
}

async fn next_request(h: &mut Harness, method: &str) -> Value {
    loop {
        let f = h.frame().await;
        if f["method"] == "session/update" {
            continue;
        }
        assert_eq!(f["method"], method, "{f}");
        return f;
    }
}

#[tokio::test]
async fn external_resolution_cancel_and_close_withdraw_child_permissions() {
    let (mut h, mut c) = open(false).await;
    let child = child_session_id("member-1");

    c.event("main", turn("turn", 9, None));
    session_update(&mut h, "session", "state_update").await;
    c.event("main", collab_request("req-1", 10, Some("Worker")));
    c.event("main", collab_delivered_ok(11, "req-1", "member-1"));
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, &child, "state_update").await;
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, "session", "state_update").await;

    c.frames
        .send(json!({
            "jsonrpc": "2.0",
            "method": "approval.request",
            "params": member_approval_request("app-resolved", "route-1", "turn", "c1")
        }))
        .unwrap();
    c.answer(MEMBER_DETAIL, member_detail("req-1", "member-1", "route-1"))
        .await;
    let p1 = next_request(&mut h, "session/request_permission").await;
    assert_eq!(p1["params"]["sessionId"], child);
    c.frames
        .send(json!({
            "jsonrpc": "2.0",
            "method": "approval.resolved",
            "params": {"sessionId": "session", "branchId": "main", "requestId": "app-resolved", "decision": "allow"}
        }))
        .unwrap();
    let w1 = next_request(&mut h, "$/cancel_request").await;
    assert_eq!(w1["params"]["requestId"], p1["id"]);

    c.frames
        .send(json!({
            "jsonrpc": "2.0",
            "method": "approval.request",
            "params": member_approval_request("app-ended", "route-ended", "turn", "c-end")
        }))
        .unwrap();
    c.answer(
        MEMBER_DETAIL,
        member_detail("req-1", "member-1", "route-ended"),
    )
    .await;
    let p_end = next_request(&mut h, "session/request_permission").await;
    assert_eq!(p_end["params"]["sessionId"], child);
    c.frames
        .send(json!({
            "jsonrpc": "2.0",
            "method": "session.notice",
            "params": {
                "sessionId": "session",
                "source": "Collaboration",
                "kind": "memberApprovalEnded",
                "data": {"branchId": "main", "approvalId": "route-ended"}
            }
        }))
        .unwrap();
    let w_end = next_request(&mut h, "$/cancel_request").await;
    assert_eq!(w_end["params"]["requestId"], p_end["id"]);
    let deny_end = c.call("approval.respond").await;
    assert_eq!(deny_end["params"]["requestId"], "app-ended");
    assert_eq!(deny_end["params"]["decision"], "deny");
    c.ok(&deny_end, json!({}));

    c.frames
        .send(json!({
            "jsonrpc": "2.0",
            "method": "approval.request",
            "params": member_approval_request("app-cancel", "route-2", "turn", "c2")
        }))
        .unwrap();
    c.answer(MEMBER_DETAIL, member_detail("req-1", "member-1", "route-2"))
        .await;
    let p2 = next_request(&mut h, "session/request_permission").await;
    assert_eq!(p2["params"]["sessionId"], child);
    send(
        &mut h.writer,
        json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": "session"}}),
    )
    .await;
    let stop = c.call("session.stop").await;
    let w2 = next_request(&mut h, "$/cancel_request").await;
    assert_eq!(w2["params"]["requestId"], p2["id"]);
    c.ok(&stop, json!({}));

    c.frames
        .send(json!({
            "jsonrpc": "2.0",
            "method": "approval.request",
            "params": member_approval_request("app-close", "route-3", "other-turn", "c3")
        }))
        .unwrap();
    c.answer(MEMBER_DETAIL, member_detail("req-1", "member-1", "route-3"))
        .await;
    let p3 = next_request(&mut h, "session/request_permission").await;
    assert_eq!(p3["params"]["sessionId"], child);
    h.request(7, "session/close", json!({"sessionId": "session"}))
        .await;
    let w3 = next_request(&mut h, "$/cancel_request").await;
    assert_eq!(w3["params"]["requestId"], p3["id"]);
    c.close_alone().await;
    let idle = session_update(&mut h, "session", "state_update").await;
    assert_eq!(idle["stopReason"], "cancelled");
    assert_eq!(h.frame().await["id"], 7);
    h.finish().await;
}

fn pending_delegation(
    event_id: &str,
    seq: u64,
    title: Option<&str>,
    member: Option<&str>,
) -> Value {
    let mut request = json!({
        "turn_id": "turn",
        "request_id": "request",
        "call_id": event_id,
        "target": {"kind": "agent", "agent_id": "helper"},
        "prompt": "work"
    });
    if let Some(title) = title {
        request["title"] = json!(title);
    }
    let delivery = member.map(|session_id| {
        json!({
            "status": "ok",
            "agent_id": "helper",
            "session_id": session_id
        })
    });
    json!({
        "eventId": event_id,
        "sequence": seq,
        "startedAt": seq,
        "request": request,
        "delivery": delivery
    })
}

async fn initialized_subagents() -> (Harness, Controls) {
    initialized_with(Daemon::Subagents(false)).await
}

#[tokio::test]
async fn replay_announces_children_sends_per_child_markers_and_matches_live_state() {
    let (mut h, mut c) = initialized_with(Daemon::Subagents(true)).await;
    let c1 = child_session_id("m1");
    let c2 = child_session_id("m2");
    let c3 = child_session_id("m3");

    let first = begin(&mut h, &mut c, 2).await;
    c.ok(
        &first,
        page(
            17,
            json!([
                collab_request("req-1", 10, Some("First")),
                collab_delivered_ok(11, "req-1", "m1"),
                collab_result(12, "req-1", "m1", json!({"status": "completed"})),
                collab_request("req-2", 13, Some("Second")),
                collab_delivered_ok(14, "req-2", "m2"),
                collab_result(
                    15,
                    "req-2",
                    "m2",
                    json!({"status": "failed", "reason": "oops"})
                ),
                collab_request("req-3", 16, Some("InFlight")),
                collab_delivered_ok(17, "req-3", "m3")
            ]),
        ),
    );
    let pending = c.call("session.collaboration.pending").await;
    assert_eq!(pending["params"]["through"], 17);
    c.ok(
        &pending,
        json!({
            "branchId": "main",
            "through": 17,
            "requests": [pending_delegation("req-3", 16, Some("InFlight"), Some("m3"))]
        }),
    );
    c.directory("main").await;

    let mut before_root_marker = Vec::new();
    loop {
        let f = h.frame().await;
        assert_eq!(f["method"], "session/update", "{f}");
        let u = &f["params"]["update"];
        if f["params"]["sessionId"] == "session" && u["sessionUpdate"] == "replay_complete" {
            break;
        }
        assert_ne!(
            u["sessionUpdate"], "state_update",
            "no state_update in replay: {f}"
        );
        assert!(
            u.get("state").is_none(),
            "historical announcement omits state: {f}"
        );
        assert!(
            u.get("capabilities").is_none(),
            "historical announcements omit capabilities: {f}"
        );
        before_root_marker.push((
            f["params"]["sessionId"].as_str().unwrap().to_owned(),
            u.clone(),
        ));
    }
    assert_eq!(
        before_root_marker,
        vec![
            (
                "session".to_owned(),
                json!({"sessionUpdate": "subagent_update", "sessionId": c1, "title": "First"})
            ),
            (
                "session".to_owned(),
                json!({"sessionUpdate": "subagent_update", "sessionId": c2, "title": "Second"})
            ),
            (
                "session".to_owned(),
                json!({"sessionUpdate": "subagent_update", "sessionId": c3, "title": "InFlight"})
            ),
        ]
    );

    assert_eq!(
        session_update(&mut h, &c1, "replay_complete").await,
        json!({"sessionUpdate": "replay_complete"})
    );
    assert_eq!(
        session_update(&mut h, &c2, "replay_complete").await,
        json!({"sessionUpdate": "replay_complete"})
    );
    assert_eq!(
        session_update(&mut h, &c3, "replay_complete").await,
        json!({"sessionUpdate": "replay_complete"})
    );

    assert_eq!(
        session_update(&mut h, &c1, "state_update").await,
        json!({"sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn"})
    );
    assert_eq!(
        session_update(&mut h, "session", "subagent_update").await,
        json!({
            "sessionUpdate": "subagent_update",
            "sessionId": c1,
            "state": {"state": "idle", "stopReason": "end_turn"}
        })
    );

    let c2_state = session_update(&mut h, &c2, "state_update").await;
    assert_eq!(c2_state["state"], "idle");
    assert_eq!(c2_state["stopReason"], "error");
    assert_eq!(c2_state["error"]["message"], "oops");
    let c2_mirror = session_update(&mut h, "session", "subagent_update").await;
    assert_eq!(c2_mirror["sessionId"], c2);
    assert_eq!(c2_mirror["state"]["stopReason"], "error");

    assert_eq!(
        session_update(&mut h, &c3, "state_update").await,
        json!({"sessionUpdate": "state_update", "state": "unknown"})
    );
    assert_eq!(
        session_update(&mut h, "session", "subagent_update").await,
        json!({
            "sessionUpdate": "subagent_update",
            "sessionId": c3,
            "state": {"state": "unknown"}
        })
    );
    assert_eq!(
        session_update(&mut h, "session", "subagent_update").await,
        json!({"sessionUpdate":"subagent_update","sessionId":c3,"capabilities":{"cancel":{}}})
    );

    let root_state = session_update(&mut h, "session", "state_update").await;
    assert_eq!(root_state["state"], "idle");
    assert_eq!(
        root_state["background"],
        json!([{"type": "subagent", "sessionId": c3}])
    );
    assert_eq!(h.frame().await["id"], 2);

    h.request(
        3,
        "session/resume",
        json!({"sessionId": "session", "cwd": "/tmp"}),
    )
    .await;
    c.answer("session.attach", json!({"sequence": 17})).await;
    c.directory("main").await;
    for (child, title) in [(&c1, "First"), (&c2, "Second"), (&c3, "InFlight")] {
        assert_eq!(
            session_update(&mut h, "session", "subagent_update").await,
            json!({"sessionUpdate": "subagent_update", "sessionId": child, "title": title})
        );
    }
    session_update(&mut h, &c1, "state_update").await;
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, &c2, "state_update").await;
    session_update(&mut h, "session", "subagent_update").await;
    assert_eq!(
        session_update(&mut h, &c3, "state_update").await,
        json!({"sessionUpdate": "state_update", "state": "unknown"})
    );
    session_update(&mut h, "session", "subagent_update").await;
    assert_eq!(
        session_update(&mut h, "session", "subagent_update").await["capabilities"],
        json!({"cancel":{}})
    );
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["background"],
        json!([{"type": "subagent", "sessionId": c3}])
    );
    assert_eq!(h.frame().await["id"], 3);
    h.finish().await;
}

#[tokio::test]
async fn resume_without_replay_restores_pending_delegations_as_unknown_without_markers() {
    let (mut h, mut c) = initialized_with(Daemon::Subagents(true)).await;
    let c_live = child_session_id("m-live");
    let c_later = child_session_id("m-later");

    h.request(
        2,
        "session/resume",
        json!({"sessionId": "session", "cwd": "/tmp"}),
    )
    .await;
    c.answer("session.attach", json!({"sequence": 10})).await;
    c.directory("main").await;
    c.answer(
        "session.turn.get",
        json!({"branchId": "main", "through": 10, "turn": null}),
    )
    .await;
    c.answer("session.history", page(10, json!([]))).await;
    c.answer(
        "session.collaboration.pending",
        json!({
            "branchId": "main",
            "through": 10,
            "requests": [
                pending_delegation("req-live", 8, Some("Active"), Some("m-live")),
                pending_delegation("req-undelivered", 9, Some("Queued"), None)
            ]
        }),
    )
    .await;
    c.directory("main").await;

    assert_eq!(
        session_update(&mut h, "session", "subagent_update").await,
        json!({"sessionUpdate": "subagent_update", "sessionId": c_live, "title": "Active"})
    );
    assert_eq!(
        session_update(&mut h, &c_live, "state_update").await,
        json!({"sessionUpdate": "state_update", "state": "unknown"})
    );
    assert_eq!(
        session_update(&mut h, "session", "subagent_update").await,
        json!({
            "sessionUpdate": "subagent_update",
            "sessionId": c_live,
            "state": {"state": "unknown"}
        })
    );
    assert_eq!(
        session_update(&mut h, "session", "subagent_update").await,
        json!({"sessionUpdate":"subagent_update","sessionId":c_live,"capabilities":{"cancel":{}}})
    );
    let root = session_update(&mut h, "session", "state_update").await;
    assert_eq!(
        root["background"],
        json!([{"type": "subagent", "sessionId": c_live}])
    );
    assert_eq!(h.frame().await["id"], 2);

    c.event(
        "main",
        collab_delivered_ok(11, "req-undelivered", "m-later"),
    );
    assert_eq!(
        session_update(&mut h, "session", "subagent_update").await,
        json!({"sessionUpdate": "subagent_update", "sessionId": c_later, "title": "Queued"})
    );
    assert_eq!(
        session_update(&mut h, &c_later, "state_update").await["state"],
        "running"
    );
    session_update(&mut h, "session", "subagent_update").await;
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["background"],
        json!([
            {"type": "subagent", "sessionId": c_later},
            {"type": "subagent", "sessionId": c_live}
        ])
    );

    c.event(
        "main",
        collab_result(12, "req-live", "m-live", json!({"status": "completed"})),
    );
    assert_eq!(
        session_update(&mut h, &c_live, "state_update").await,
        json!({"sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn"})
    );
    session_update(&mut h, "session", "subagent_update").await;
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["background"],
        json!([{"type": "subagent", "sessionId": c_later}])
    );
    h.finish().await;
}

#[tokio::test]
async fn live_child_announced_during_replay_gets_marker_before_response() {
    let (mut h, mut c) = open(false).await;
    let c_live = child_session_id("m-during");

    let first = begin(&mut h, &mut c, 3).await;
    c.event("main", collab_request("req-live", 9, Some("Late")));
    c.event("main", collab_delivered_ok(10, "req-live", "m-during"));
    c.ok(&first, page(8, json!([])));
    c.directory("main").await;

    assert_eq!(
        session_update(&mut h, "session", "replay_complete").await,
        json!({"sessionUpdate": "replay_complete"})
    );
    assert_eq!(
        session_update(&mut h, "session", "subagent_update").await,
        json!({"sessionUpdate": "subagent_update", "sessionId": c_live, "title": "Late"})
    );
    assert_eq!(
        session_update(&mut h, &c_live, "replay_complete").await,
        json!({"sessionUpdate": "replay_complete"})
    );
    assert_eq!(
        session_update(&mut h, &c_live, "state_update").await,
        json!({"sessionUpdate": "state_update", "state": "running"})
    );
    assert_eq!(
        session_update(&mut h, "session", "subagent_update").await,
        json!({
            "sessionUpdate": "subagent_update",
            "sessionId": c_live,
            "state": {"state": "running"}
        })
    );
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["background"],
        json!([{"type": "subagent", "sessionId": c_live}])
    );
    assert_eq!(h.frame().await["id"], 3);
    h.finish().await;
}

#[tokio::test]
async fn disconnect_marks_running_subagent_unknown_until_a_real_result_arrives() {
    let (mut h, mut c) = open(false).await;
    let child = child_session_id("m-disc");

    c.event("main", collab_request("req-1", 9, Some("Runner")));
    c.event("main", collab_delivered_ok(10, "req-1", "m-disc"));
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, &child, "state_update").await;
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, "session", "state_update").await;

    c.frames.send(json!("restarted")).unwrap();
    assert_eq!(
        session_update(&mut h, &child, "state_update").await,
        json!({"sessionUpdate": "state_update", "state": "unknown"})
    );
    assert_eq!(
        session_update(&mut h, "session", "subagent_update").await,
        json!({
            "sessionUpdate": "subagent_update",
            "sessionId": child,
            "state": {"state": "unknown"}
        })
    );
    assert_eq!(c.next_method().await, "reconnected");
    c.answer("session.attach", json!({"sequence": 11})).await;
    c.directory("main").await;
    session_update(&mut h, "session", "session_info_update").await;
    c.answer(
        "session.history",
        page(
            11,
            json!([collab_result(
                11,
                "req-1",
                "m-disc",
                json!({"status": "cancelled", "reason": "server restarted"})
            )]),
        ),
    )
    .await;
    assert_eq!(
        session_update(&mut h, &child, "state_update").await,
        json!({"sessionUpdate": "state_update", "state": "idle", "stopReason": "cancelled"})
    );
    assert_eq!(
        session_update(&mut h, "session", "subagent_update").await,
        json!({
            "sessionUpdate": "subagent_update",
            "sessionId": child,
            "state": {"state": "idle", "stopReason": "cancelled"}
        })
    );
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["background"],
        json!([])
    );
    h.finish().await;
}

#[tokio::test]
async fn client_operations_on_child_sessions_are_rejected_and_children_stay_out_of_list() {
    let (mut h, mut c) = initialized_subagents().await;
    h.request(2, "session/new", json!({"cwd": "/tmp", "mcpServers": []}))
        .await;
    c.answer("session.create", json!({"sessionId": "session"}))
        .await;
    c.answer(
        "session.attach",
        json!({"sequence": 8, "origin": "acp", "model": {"providerId": "test", "modelId": "model"}}),
    )
    .await;
    c.directory("main").await;
    c.answer("session.history", page(8, json!([]))).await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId": "main", "through": 8, "requests": []}),
    )
    .await;
    c.answer(
        "session.turn.get",
        json!({"branchId": "main", "through": 8, "turn": null}),
    )
    .await;
    assert_eq!(h.reply(2).await["result"]["sessionId"], "session");

    let child = child_session_id("member-1");
    c.event("main", collab_request("req-1", 9, Some("Locked")));
    c.event("main", collab_delivered_ok(10, "req-1", "member-1"));
    let announce = session_update(&mut h, "session", "subagent_update").await;
    assert!(announce.get("capabilities").is_none(), "{announce}");
    session_update(&mut h, &child, "state_update").await;
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, "session", "state_update").await;

    send(
        &mut h.writer,
        json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": child}}),
    )
    .await;

    let requests = [
        (
            10,
            "session/prompt",
            json!({"sessionId": child, "prompt": [{"type": "text", "text": "hi"}]}),
        ),
        (
            11,
            "session/resume",
            json!({"sessionId": child, "cwd": "/tmp"}),
        ),
        (12, "session/close", json!({"sessionId": child})),
        (13, "session/delete", json!({"sessionId": child})),
        (
            14,
            "session/set_config_option",
            json!({"sessionId": child, "configId": "model", "value": "test/model"}),
        ),
        (
            15,
            "session/set_title",
            json!({"sessionId": child, "title": "Nope"}),
        ),
        (
            16,
            "session/options",
            json!({"sessionId": child, "cwd": "/tmp"}),
        ),
    ];
    for (id, method, params) in requests {
        h.request(id, method, params).await;
        let reply = h.frame().await;
        assert_eq!(reply["id"], id, "{method}: {reply}");
        assert_eq!(reply["error"]["code"], -32602, "{method}: {reply}");
    }

    h.request(17, "session/list", json!({})).await;
    c.answer(
        "session.list",
        json!([
            {"sessionId": "session", "cwd": "/tmp"},
            {"sessionId": "member-1", "cwd": "/tmp", "parentSessionId": "session"},
            {"sessionId": child, "cwd": "/tmp"}
        ]),
    )
    .await;
    let listed = h.frame().await;
    assert_eq!(listed["id"], 17);
    assert_eq!(
        listed["result"]["sessions"],
        json!([{"sessionId": "session", "cwd": "/tmp"}])
    );

    h.finish().await;
}

#[tokio::test]
async fn failed_active_replay_releases_held_subagent_updates_after_the_error() {
    let (mut h, mut c) = open(false).await;
    let child = child_session_id("m-held");

    let first = begin(&mut h, &mut c, 3).await;
    c.event("main", collab_request("req-held", 9, Some("Held")));
    c.event("main", collab_delivered_ok(10, "req-held", "m-held"));
    c.reject(&first, "failed");

    let error = h.frame().await;
    assert_eq!(error["id"], 3);
    assert_eq!(error["error"]["code"], -32001);

    assert_eq!(
        session_update(&mut h, "session", "subagent_update").await,
        json!({"sessionUpdate": "subagent_update", "sessionId": child, "title": "Held"})
    );
    assert_eq!(
        session_update(&mut h, &child, "state_update").await,
        json!({"sessionUpdate": "state_update", "state": "running"})
    );
    assert_eq!(
        session_update(&mut h, "session", "subagent_update").await,
        json!({
            "sessionUpdate": "subagent_update",
            "sessionId": child,
            "state": {"state": "running"}
        })
    );
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["background"],
        json!([{"type": "subagent", "sessionId": child}])
    );
    h.finish().await;
}

#[tokio::test]
async fn tracked_subagent_settles_after_switching_default_branch() {
    let (mut h, mut c) = open(false).await;
    let child = child_session_id("m-branch");

    c.event("main", collab_request("req-1", 9, Some("BranchWorker")));
    c.event("main", collab_delivered_ok(10, "req-1", "m-branch"));
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, &child, "state_update").await;
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, "session", "state_update").await;

    c.event("main", changed("other", 11));
    c.switched("other").await;
    reload_warning(&mut h).await;

    c.event(
        "main",
        collab_result(12, "req-1", "m-branch", json!({"status": "completed"})),
    );
    assert_eq!(
        session_update(&mut h, &child, "state_update").await,
        json!({"sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn"})
    );
    assert_eq!(
        session_update(&mut h, "session", "subagent_update").await,
        json!({
            "sessionUpdate": "subagent_update",
            "sessionId": child,
            "state": {"state": "idle", "stopReason": "end_turn"}
        })
    );
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["background"],
        json!([])
    );
    h.finish().await;
}

async fn resume_updates(h: &mut Harness, id: u64) -> Vec<Value> {
    let mut updates = Vec::new();
    loop {
        let f = h.frame().await;
        if f["id"] == id {
            assert!(f["result"].is_object(), "{f}");
            return updates;
        }
        assert_eq!(f["method"], "session/update", "{f}");
        updates.push(f["params"].clone());
    }
}

async fn open_subagents_session(h: &mut Harness, c: &mut Controls) {
    let first = begin(h, c, 2).await;
    c.ok(&first, page(8, json!([])));
    c.answer(
        "session.collaboration.pending",
        json!({"branchId": "main", "through": 8, "requests": []}),
    )
    .await;
    c.directory("main").await;
    resume_updates(h, 2).await;
}

#[tokio::test]
async fn close_scopes_member_cancellation_only_when_the_current_connection_supports_it() {
    let (mut h, mut c) = initialized_subagents().await;
    for legacy in [false, true] {
        if legacy {
            c.frames.send(json!("legacy")).unwrap();
            assert_eq!(c.next_method().await, "reconnected");
            loop {
                h.request(4, "session/list", json!({})).await;
                tokio::select! {
                    list = c.call("session.list") => {
                        c.ok(&list, json!([]));
                        assert!(h.answer(4).await["result"].is_object());
                        break;
                    }
                    frame = h.answer(4) => {
                        assert_eq!(frame["error"]["data"]["code"], "daemon_unavailable");
                    }
                }
            }
        }
        open_subagents_session(&mut h, &mut c).await;
        h.request(3, "session/close", json!({"sessionId":"session"}))
            .await;
        c.directory("main").await;
        c.clients(1).await;
        c.clients(1).await;
        c.answer("session.stop", json!({})).await;
        c.answer("session.idle", json!({})).await;
        let request = pending_delegation("delegation", 8, None, Some("member"));
        c.answer(
            "session.collaboration.pending",
            json!({"branchId":"main","through":9,"requests":[request]}),
        )
        .await;
        let cancel = c.call("session.collaboration.cancel").await;
        let mut expected =
            json!({"sessionId":"session","branchId":"main","memberSessionId":"member"});
        if !legacy {
            expected["appendReportFor"] = json!("delegation");
        }
        assert_eq!(cancel["params"], expected);
        c.ok(&cancel, json!({"status":"cancelled"}));
        c.answer("session.idle", json!({})).await;
        assert_eq!(c.next_method().await, "session.detach");
        assert_eq!(h.answer(3).await["result"], json!({}));
    }
    h.finish().await;
}

pub(super) async fn start_running_member(h: &mut Harness, c: &Controls) {
    c.event("main", collab_request("r", 9, None));
    c.event("main", collab_delivered_ok(10, "r", "m"));
    session_update(h, "session", "subagent_update").await;
    session_update(h, &child_session_id("m"), "state_update").await;
    session_update(h, "session", "subagent_update").await;
    session_update(h, "session", "state_update").await;
}

#[tokio::test]
async fn cold_replay_sends_child_marker_for_delegation_held_as_notice() {
    let (mut h, mut c) = initialized_subagents().await;
    let first = begin(&mut h, &mut c, 2).await;
    c.ok(&first, page(8, json!([])));
    let cut = c.call("session.collaboration.pending").await;
    c.event("main", collab_request("new", 9, Some("Late")));
    c.event("main", collab_delivered_ok(10, "new", "m"));
    c.ok(
        &cut,
        json!({"branchId": "main", "through": 8, "requests": []}),
    );
    c.directory("main").await;
    let frames = resume_updates(&mut h, 2).await;
    h.finish().await;
    let child = child_session_id("m");
    let kinds: Vec<_> = frames
        .iter()
        .filter(|f| f["sessionId"] == child)
        .map(|f| f["update"]["sessionUpdate"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        ["replay_complete", "state_update"],
        "{}",
        json!(frames)
    );
}

#[tokio::test]
async fn replay_after_default_branch_change_preserves_other_branch_subagent() {
    let (mut h, mut c) = initialized_subagents().await;
    open_subagents_session(&mut h, &mut c).await;
    start_running_member(&mut h, &c).await;
    let child = child_session_id("m");
    let tree = json!({
        "defaultBranchId": "other",
        "branches": [
            {"branchId": "main", "head": 11, "state": "open"},
            {"branchId": "other", "head": 8, "parentBranchId": "main", "branchPoint": 5, "state": "open"}
        ]
    });
    c.event("main", changed("other", 11));
    c.answer(
        "session.turn.get",
        json!({"branchId": "other", "through": 8, "turn": null}),
    )
    .await;
    c.answer("session.history", page(8, json!([]))).await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId": "other", "through": 8, "requests": []}),
    )
    .await;
    c.answer("session.branches", tree.clone()).await;
    reload_warning(&mut h).await;
    c.event("other", turn("other-turn", 9, None));
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["background"][0]["sessionId"],
        child
    );
    let tree = json!({
        "defaultBranchId": "other",
        "branches": [
            {"branchId": "main", "head": 11, "state": "open"},
            {"branchId": "other", "head": 9, "parentBranchId": "main", "branchPoint": 5, "state": "open"}
        ]
    });
    h.request(3, "session/resume", replay()).await;
    c.answer("session.attach", json!({"sequence": 11})).await;
    c.answer("session.branches", tree.clone()).await;
    c.answer("session.history", page(9, json!([]))).await;
    c.answer("session.history", page(5, json!([]))).await;
    c.answer(
        "session.history",
        page(9, json!([turn("other-turn", 9, None)])),
    )
    .await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId": "other", "through": 9, "requests": []}),
    )
    .await;
    c.answer(
        "session.collaboration.pending",
        json!({
            "branchId": "main",
            "through": 11,
            "requests": [pending_delegation("r", 9, None, Some("m"))]
        }),
    )
    .await;
    c.answer("session.branches", tree).await;
    let frames = resume_updates(&mut h, 3).await;
    assert!(
        frames.iter().any(|f| {
            f["sessionId"] == "session"
                && f["update"]["sessionUpdate"] == "subagent_update"
                && f["update"]["sessionId"] == child
        }),
        "{}",
        json!(frames)
    );
    assert!(
        frames.iter().any(|f| {
            f["sessionId"] == child && f["update"]["sessionUpdate"] == "replay_complete"
        }),
        "{}",
        json!(frames)
    );
    let last_root = frames
        .iter()
        .rev()
        .find(|f| f["sessionId"] == "session" && f["update"]["sessionUpdate"] == "state_update")
        .unwrap();
    assert_eq!(
        last_root["update"]["background"],
        json!([{"type": "subagent", "sessionId": child}]),
        "{}",
        json!(frames)
    );
    c.event(
        "main",
        collab_result(12, "r", "m", json!({"status": "completed"})),
    );
    c.event("other", turn("other-turn", 10, Some("done")));
    let mut after = Vec::new();
    loop {
        let f = h.frame().await;
        after.push(f["params"].clone());
        if f["params"]["sessionId"] == "session" && f["params"]["update"]["state"] == "idle" {
            break;
        }
    }
    h.finish().await;
    assert!(
        after
            .iter()
            .any(|f| f["sessionId"] == child && f["update"]["state"] == "idle")
    );
    assert_eq!(after.last().unwrap()["update"]["background"], json!([]));
}

#[tokio::test]
async fn held_parent_state_updates_use_current_subagent_background() {
    let (mut h, mut c) = initialized_subagents().await;
    open_subagents_session(&mut h, &mut c).await;
    c.event("main", turn("turn", 9, None));
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["state"],
        "running"
    );
    let first = begin(&mut h, &mut c, 3).await;
    c.ok(&first, page(9, json!([turn("turn", 9, None)])));
    let cut = c.call("session.collaboration.pending").await;
    c.event("main", collab_request("new", 10, None));
    c.event("main", collab_delivered_ok(11, "new", "m"));
    c.event("main", turn("turn", 12, Some("done")));
    c.ok(
        &cut,
        json!({"branchId": "main", "through": 9, "requests": []}),
    );
    c.directory("main").await;
    let frames = resume_updates(&mut h, 3).await;
    let last = frames
        .iter()
        .rev()
        .find(|f| f["sessionId"] == "session" && f["update"]["sessionUpdate"] == "state_update")
        .unwrap();
    assert_eq!(
        last["update"]["background"],
        json!([{"sessionId": child_session_id("m"), "type": "subagent"}]),
        "{}",
        json!(frames)
    );

    let first = begin(&mut h, &mut c, 4).await;
    c.ok(
        &first,
        page(
            12,
            json!([
                collab_request("new", 10, None),
                collab_delivered_ok(11, "new", "m")
            ]),
        ),
    );
    let cut = c.call("session.collaboration.pending").await;
    c.event(
        "main",
        collab_result(13, "new", "m", json!({"status": "completed"})),
    );
    c.event("main", turn("parent", 14, None));
    c.ok(
        &cut,
        json!({
            "branchId": "main",
            "through": 12,
            "requests": [pending_delegation("new", 10, None, Some("m"))]
        }),
    );
    c.directory("main").await;
    let frames = resume_updates(&mut h, 4).await;
    h.finish().await;
    let last = frames
        .iter()
        .rev()
        .find(|f| f["sessionId"] == "session" && f["update"]["sessionUpdate"] == "state_update")
        .unwrap();
    assert_eq!(last["update"]["background"], json!([]), "{}", json!(frames));
}

#[tokio::test]
async fn reused_worker_on_new_branch_supersedes_offline_delegation() {
    let (mut h, mut c) = initialized_subagents().await;
    open_subagents_session(&mut h, &mut c).await;
    start_running_member(&mut h, &c).await;
    let child = child_session_id("m");
    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(
        session_update(&mut h, &child, "state_update").await["state"],
        "unknown"
    );
    session_update(&mut h, "session", "subagent_update").await;
    assert_eq!(c.next_method().await, "reconnected");
    c.answer("session.attach", json!({"sequence": 12})).await;
    let tree = json!({
        "defaultBranchId": "other",
        "branches": [
            {"branchId": "main", "head": 12, "state": "open"},
            {"branchId": "other", "head": 8, "parentBranchId": "main", "branchPoint": 5, "state": "open"}
        ]
    });
    c.answer("session.branches", tree.clone()).await;
    c.answer(
        "session.turn.get",
        json!({"branchId": "other", "through": 8, "turn": null}),
    )
    .await;
    c.answer(
        "session.history",
        page(
            8,
            json!([
                requested_at(collab_request("new", 7, Some("New task")), 20),
                requested_at(collab_delivered_ok(8, "new", "m"), 21)
            ]),
        ),
    )
    .await;
    c.answer(
        "session.collaboration.pending",
        json!({
            "branchId": "other",
            "through": 8,
            "requests": [requested_at(pending_delegation("new", 7, Some("New task"), Some("m")), 20)]
        }),
    )
    .await;
    c.answer("session.branches", tree).await;
    c.event(
        "other",
        collab_result(9, "new", "m", json!({"status": "completed"})),
    );
    c.event("other", turn("next", 10, None));
    let mut frames = Vec::new();
    loop {
        let f = h.frame().await;
        frames.push(f["params"].clone());
        if f["params"]["sessionId"] == "session" && f["params"]["update"]["state"] == "running" {
            break;
        }
    }
    h.finish().await;
    assert_eq!(
        frames.last().unwrap()["update"]["background"],
        json!([]),
        "{}",
        json!(frames)
    );
    assert!(
        frames
            .iter()
            .any(|f| f["sessionId"] == child && f["update"]["stopReason"] == "end_turn")
    );
}

fn assert_announced_before_parent_background(frames: &[Value]) {
    let mut announced = std::collections::HashSet::new();
    for frame in frames {
        let sid = frame["sessionId"].as_str().unwrap_or_default();
        let update = &frame["update"];
        if sid == "session"
            && update["sessionUpdate"] == "subagent_update"
            && update.get("state").is_none()
        {
            announced.insert(update["sessionId"].as_str().unwrap().to_owned());
        }
        if sid == "session"
            && update["sessionUpdate"] == "state_update"
            && let Some(items) = update["background"].as_array()
        {
            for item in items {
                if item["type"] == "subagent" {
                    let child = item["sessionId"].as_str().unwrap();
                    assert!(
                        announced.contains(child),
                        "parent state_update referenced {child} before announcement:\n{}",
                        json!(frames)
                    );
                }
            }
        }
    }
}

fn assert_state_reported_before_parent_background(frames: &[Value], with_replay: bool) {
    let start = if with_replay {
        frames
            .iter()
            .position(|f| {
                f["sessionId"] == "session" && f["update"]["sessionUpdate"] == "replay_complete"
            })
            .unwrap_or_else(|| panic!("missing parent replay_complete:\n{}", json!(frames)))
            + 1
    } else {
        0
    };
    let mut reported = std::collections::HashSet::new();
    for frame in &frames[start..] {
        let sid = frame["sessionId"].as_str().unwrap_or_default();
        let update = &frame["update"];
        if sid == "session"
            && update["sessionUpdate"] == "subagent_update"
            && update.get("state").is_some()
        {
            reported.insert(update["sessionId"].as_str().unwrap().to_owned());
        }
        if sid == "session"
            && update["sessionUpdate"] == "state_update"
            && let Some(items) = update["background"].as_array()
        {
            for item in items {
                if item["type"] == "subagent" {
                    let child = item["sessionId"].as_str().unwrap();
                    assert!(
                        reported.contains(child),
                        "parent state_update referenced {child} before stateful subagent_update:\n{}",
                        json!(frames)
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn same_branch_refresh_preserves_running_announces_new_and_idles_finished() {
    let (mut h, mut c) = initialized_subagents().await;
    open_subagents_session(&mut h, &mut c).await;

    let c_stay = child_session_id("m-stay");
    let c_done = child_session_id("m-done");
    let c_new = child_session_id("m-new");

    c.event("main", collab_request("req-stay", 9, Some("Stay")));
    c.event("main", collab_delivered_ok(10, "req-stay", "m-stay"));
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, &c_stay, "state_update").await;
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, "session", "state_update").await;

    c.event("main", collab_request("req-done", 11, Some("Done")));
    c.event("main", collab_delivered_ok(12, "req-done", "m-done"));
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, &c_done, "state_update").await;
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, "session", "state_update").await;

    c.frames.send(json!("fixture")).unwrap();
    for child in [&c_done, &c_stay] {
        assert_eq!(
            session_update(&mut h, child, "state_update").await["state"],
            "unknown"
        );
        session_update(&mut h, "session", "subagent_update").await;
    }
    assert_eq!(c.next_method().await, "reconnected");
    c.answer("session.attach", json!({"sequence": 14})).await;
    c.directory("child").await;

    let first = c.call("session.turn.get").await;
    assert_eq!(first["params"]["branchId"], "child");
    c.ok(
        &first,
        json!({"branchId": "child", "through": 0, "turn": null}),
    );
    c.answer(
        "session.collaboration.pending",
        json!({"branchId": "child", "through": 0, "requests": []}),
    )
    .await;
    c.directory("main").await;

    let next = c.call("session.turn.get").await;
    assert_eq!(next["params"]["branchId"], "main");
    c.ok(
        &next,
        json!({"branchId": "main", "through": 14, "turn": null}),
    );
    c.answer("session.history", page(14, json!([]))).await;
    c.answer(
        "session.collaboration.pending",
        json!({
            "branchId": "main",
            "through": 14,
            "requests": [
                pending_delegation("req-stay", 9, Some("Stay"), Some("m-stay")),
                pending_delegation("req-new", 13, Some("New"), Some("m-new"))
            ]
        }),
    )
    .await;
    c.directory("main").await;

    c.event("main", turn("after", 15, None));
    let mut frames = Vec::new();
    loop {
        let f = h.frame().await;
        assert_eq!(f["method"], "session/update", "{f}");
        frames.push(f["params"].clone());
        if f["params"]["sessionId"] == "session" && f["params"]["update"]["state"] == "running" {
            break;
        }
    }

    if let Some(frame) = frames
        .iter()
        .find(|frame| frame["update"]["sessionUpdate"] == "notice")
    {
        check_reload_warning(&frame["update"]);
    } else {
        reload_warning(&mut h).await;
    }
    assert!(
        !frames.iter().any(|f| {
            f["sessionId"] == "session"
                && f["update"]["sessionUpdate"] == "subagent_update"
                && f["update"]["sessionId"] == c_stay
                && f["update"].get("state").is_none()
        }),
        "already-announced member must not be re-announced:\n{}",
        json!(frames)
    );

    let done_idle = frames
        .iter()
        .find(|f| f["sessionId"] == c_done && f["update"]["sessionUpdate"] == "state_update")
        .unwrap_or_else(|| {
            panic!(
                "expected idle state_update for {c_done}:\n{}",
                json!(frames)
            )
        });
    assert_eq!(done_idle["update"]["state"], "idle");
    assert!(
        done_idle["update"].get("stopReason").is_none(),
        "unknown offline outcome must omit stopReason:\n{}",
        json!(frames)
    );

    let new_announce_pos = frames
        .iter()
        .position(|f| {
            f["sessionId"] == "session"
                && f["update"]["sessionUpdate"] == "subagent_update"
                && f["update"]["sessionId"] == c_new
                && f["update"]["title"] == "New"
                && f["update"].get("state").is_none()
        })
        .unwrap_or_else(|| panic!("expected announcement for {c_new}:\n{}", json!(frames)));
    let new_state_pos = frames
        .iter()
        .position(|f| f["sessionId"] == c_new && f["update"]["state"] == "unknown")
        .unwrap_or_else(|| panic!("expected unknown state for {c_new}:\n{}", json!(frames)));
    assert!(
        new_announce_pos < new_state_pos,
        "must announce {c_new} before state_update:\n{}",
        json!(frames)
    );

    let parent_states: Vec<_> = frames
        .iter()
        .filter(|f| f["sessionId"] == "session" && f["update"]["sessionUpdate"] == "state_update")
        .collect();
    assert!(
        parent_states.len() >= 2,
        "expected refresh snapshot and running turn:\n{}",
        json!(frames)
    );
    let expected_bg = json!([
        {"type": "subagent", "sessionId": c_new},
        {"type": "subagent", "sessionId": c_stay}
    ]);
    assert_eq!(
        parent_states[0]["update"]["background"],
        expected_bg,
        "refresh snapshot background mismatch:\n{}",
        json!(frames)
    );
    assert_eq!(
        parent_states.last().unwrap()["update"]["background"],
        expected_bg,
        "subsequent turn background mismatch:\n{}",
        json!(frames)
    );

    c.event(
        "main",
        collab_result(16, "req-stay", "m-stay", json!({"status": "completed"})),
    );
    assert_eq!(
        session_update(&mut h, &c_stay, "state_update").await,
        json!({"sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn"})
    );
    session_update(&mut h, "session", "subagent_update").await;
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["background"],
        json!([{"type": "subagent", "sessionId": c_new}])
    );
    h.finish().await;
}

#[tokio::test]
async fn cross_branch_replay_announces_before_parent_state_and_ends_with_target_background() {
    let (mut h, mut c) = initialized_subagents().await;
    open_subagents_session(&mut h, &mut c).await;

    let c_old = child_session_id("m-old");
    let c_new = child_session_id("m-new");

    c.event("main", turn("old-turn", 9, None));
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["state"],
        "running"
    );
    c.event("main", collab_request("req-old", 10, Some("Old")));
    c.event("main", collab_delivered_ok(11, "req-old", "m-old"));
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, &c_old, "state_update").await;
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, "session", "state_update").await;

    let tree = json!({
        "defaultBranchId": "other",
        "branches": [
            {"branchId": "main", "head": 12, "state": "open"},
            {"branchId": "other", "head": 9, "parentBranchId": "main", "branchPoint": 5, "state": "open"}
        ]
    });
    h.request(3, "session/resume", replay()).await;
    c.answer("session.attach", json!({"sequence": 12})).await;
    c.answer("session.branches", tree.clone()).await;
    c.answer("session.history", page(9, json!([]))).await;
    c.answer("session.history", page(5, json!([]))).await;
    c.answer(
        "session.history",
        page(
            9,
            json!([
                collab_request("req-new", 8, Some("New")),
                collab_delivered_ok(9, "req-new", "m-new")
            ]),
        ),
    )
    .await;
    let pending = c.call("session.collaboration.pending").await;
    c.event("main", exec_started(12));
    c.ok(
        &pending,
        json!({
            "branchId": "other",
            "through": 9,
            "requests": [pending_delegation("req-new", 8, Some("New"), Some("m-new"))]
        }),
    );
    c.answer(
        "session.collaboration.pending",
        json!({
            "branchId": "main",
            "through": 12,
            "requests": [pending_delegation("req-old", 10, Some("Old"), Some("m-old"))]
        }),
    )
    .await;
    c.answer("session.branches", tree).await;

    let frames = resume_updates(&mut h, 3).await;
    h.finish().await;

    assert_announced_before_parent_background(&frames);
    assert_state_reported_before_parent_background(&frames, true);
    for child in [&c_old, &c_new] {
        let marker = frames
            .iter()
            .position(|f| {
                f["sessionId"] == *child && f["update"]["sessionUpdate"] == "replay_complete"
            })
            .unwrap_or_else(|| panic!("missing replay_complete for {child}:\n{}", json!(frames)));
        let state = frames
            .iter()
            .position(|f| {
                f["sessionId"] == *child && f["update"]["sessionUpdate"] == "state_update"
            })
            .unwrap_or_else(|| panic!("missing state_update for {child}:\n{}", json!(frames)));
        assert!(
            marker < state,
            "replay_complete must precede state_update for {child}:\n{}",
            json!(frames)
        );
    }
    assert!(
        frames.iter().any(|f| {
            f["sessionId"] == "session"
                && f["update"]["sessionUpdate"] == "state_update"
                && f["update"]["stopReason"] == "error"
        }),
        "expected moved_idle frame:\n{}",
        json!(frames)
    );
    let last_root = frames
        .iter()
        .rev()
        .find(|f| f["sessionId"] == "session" && f["update"]["sessionUpdate"] == "state_update")
        .unwrap();
    let exec_id = json!(["main", "request", "exec-call"]).to_string();
    assert_eq!(last_root["update"]["state"], "idle", "{}", json!(frames));
    assert_eq!(
        last_root["update"]["background"],
        json!([
            {"type": "tool_call", "toolCallId": exec_id},
            {"type": "subagent", "sessionId": c_new},
            {"type": "subagent", "sessionId": c_old}
        ]),
        "{}",
        json!(frames)
    );
}

#[tokio::test]
async fn cross_branch_resume_announces_before_parent_state_and_ends_with_target_background() {
    let (mut h, mut c) = initialized_subagents().await;
    open_subagents_session(&mut h, &mut c).await;

    let c_old = child_session_id("m-old");
    let c_new = child_session_id("m-new");

    c.event("main", turn("old-turn", 9, None));
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["state"],
        "running"
    );
    c.event("main", collab_request("req-old", 10, Some("Old")));
    c.event("main", collab_delivered_ok(11, "req-old", "m-old"));
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, &c_old, "state_update").await;
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, "session", "state_update").await;

    let tree = json!({
        "defaultBranchId": "other",
        "branches": [
            {"branchId": "main", "head": 11, "state": "open"},
            {"branchId": "other", "head": 9, "parentBranchId": "main", "branchPoint": 5, "state": "open"}
        ]
    });
    h.request(
        3,
        "session/resume",
        json!({"sessionId": "session", "cwd": "/tmp"}),
    )
    .await;
    c.answer("session.attach", json!({"sequence": 11})).await;
    c.answer("session.branches", tree.clone()).await;
    c.answer(
        "session.turn.get",
        json!({"branchId": "other", "through": 9, "turn": null}),
    )
    .await;
    c.answer("session.history", page(9, json!([]))).await;
    c.answer(
        "session.collaboration.pending",
        json!({
            "branchId": "other",
            "through": 9,
            "requests": [pending_delegation("req-new", 8, Some("New"), Some("m-new"))]
        }),
    )
    .await;
    c.answer(
        "session.collaboration.pending",
        json!({
            "branchId": "main",
            "through": 11,
            "requests": [pending_delegation("req-old", 10, Some("Old"), Some("m-old"))]
        }),
    )
    .await;
    c.answer("session.branches", tree).await;

    let frames = resume_updates(&mut h, 3).await;
    h.finish().await;

    assert!(
        !frames
            .iter()
            .any(|f| f["update"]["sessionUpdate"] == "replay_complete"),
        "non-replay resume must not emit replay_complete:\n{}",
        json!(frames)
    );
    assert_announced_before_parent_background(&frames);
    assert_state_reported_before_parent_background(&frames, false);
    assert!(
        frames.iter().any(|f| {
            f["sessionId"] == "session"
                && f["update"]["sessionUpdate"] == "state_update"
                && f["update"]["stopReason"] == "error"
        }),
        "expected moved_idle frame:\n{}",
        json!(frames)
    );
    let last_root = frames
        .iter()
        .rev()
        .find(|f| f["sessionId"] == "session" && f["update"]["sessionUpdate"] == "state_update")
        .unwrap();
    assert_eq!(last_root["update"]["state"], "idle", "{}", json!(frames));
    assert_eq!(
        last_root["update"]["background"],
        json!([
            {"type": "subagent", "sessionId": c_new},
            {"type": "subagent", "sessionId": c_old}
        ]),
        "{}",
        json!(frames)
    );
}

#[tokio::test]
async fn cross_branch_resume_into_running_turn_ends_running_with_target_background() {
    for with_replay in [false, true] {
        let (mut h, mut c) = initialized_subagents().await;
        open_subagents_session(&mut h, &mut c).await;

        let c_old = child_session_id("m-old");
        let c_new = child_session_id("m-new");

        c.event("main", turn("old-turn", 9, None));
        assert_eq!(
            session_update(&mut h, "session", "state_update").await["state"],
            "running"
        );
        c.event("main", collab_request("req-old", 10, Some("Old")));
        c.event("main", collab_delivered_ok(11, "req-old", "m-old"));
        session_update(&mut h, "session", "subagent_update").await;
        session_update(&mut h, &c_old, "state_update").await;
        session_update(&mut h, "session", "subagent_update").await;
        session_update(&mut h, "session", "state_update").await;

        let tree = json!({
            "defaultBranchId": "other",
            "branches": [
                {"branchId": "main", "head": 11, "state": "open"},
                {"branchId": "other", "head": 10, "parentBranchId": "main", "branchPoint": 5, "state": "open"}
            ]
        });
        let req = if with_replay {
            replay()
        } else {
            json!({"sessionId": "session", "cwd": "/tmp"})
        };
        h.request(3, "session/resume", req).await;
        c.answer("session.attach", json!({"sequence": 11})).await;
        c.answer("session.branches", tree.clone()).await;
        if with_replay {
            c.answer("session.history", page(10, json!([]))).await;
            c.answer("session.history", page(5, json!([]))).await;
            c.answer(
                "session.history",
                page(
                    10,
                    json!([
                        collab_request("req-new", 8, Some("New")),
                        collab_delivered_ok(9, "req-new", "m-new"),
                        turn("new-turn", 10, None)
                    ]),
                ),
            )
            .await;
        } else {
            c.answer(
                "session.turn.get",
                json!({
                    "branchId": "other",
                    "through": 10,
                    "turn": {"sequence": 10, "turnId": "new-turn", "ended": false}
                }),
            )
            .await;
        }
        c.answer(
            "session.collaboration.pending",
            json!({
                "branchId": "other",
                "through": 10,
                "requests": [pending_delegation("req-new", 8, Some("New"), Some("m-new"))]
            }),
        )
        .await;
        c.answer(
            "session.collaboration.pending",
            json!({
                "branchId": "main",
                "through": 11,
                "requests": [pending_delegation("req-old", 10, Some("Old"), Some("m-old"))]
            }),
        )
        .await;
        c.answer("session.branches", tree).await;

        let frames = resume_updates(&mut h, 3).await;
        h.finish().await;

        assert_announced_before_parent_background(&frames);
        assert_state_reported_before_parent_background(&frames, with_replay);
        let last_root = frames
            .iter()
            .rev()
            .find(|f| f["sessionId"] == "session" && f["update"]["sessionUpdate"] == "state_update")
            .unwrap();
        assert_eq!(
            last_root["update"]["state"],
            "running",
            "with_replay={with_replay}:\n{}",
            json!(frames)
        );
        assert_eq!(
            last_root["update"]["background"],
            json!([
                {"type": "subagent", "sessionId": c_new},
                {"type": "subagent", "sessionId": c_old}
            ]),
            "with_replay={with_replay}:\n{}",
            json!(frames)
        );
    }
}

#[tokio::test]
async fn fresh_connection_resume_recovers_other_open_branch_subagent_with_replay() {
    let (mut h, mut c) = initialized_subagents().await;
    let c_main = child_session_id("m-main");
    let tree = json!({
        "defaultBranchId": "other",
        "branches": [
            {"branchId": "main", "head": 12, "state": "open"},
            {"branchId": "other", "head": 8, "parentBranchId": "main", "branchPoint": 5, "state": "open"}
        ]
    });

    h.request(2, "session/resume", replay()).await;
    c.answer("session.attach", json!({"sequence": 12})).await;
    c.answer("session.branches", tree.clone()).await;
    c.answer("session.history", page(8, json!([]))).await;
    c.answer("session.history", page(5, json!([]))).await;
    c.answer("session.history", page(8, json!([]))).await;
    let pending_other = c.call("session.collaboration.pending").await;
    assert_eq!(pending_other["params"]["branchId"], "other");
    c.ok(
        &pending_other,
        json!({"branchId": "other", "through": 8, "requests": []}),
    );
    let pending_main = c.call("session.collaboration.pending").await;
    assert_eq!(pending_main["params"]["branchId"], "main");
    c.ok(
        &pending_main,
        json!({
            "branchId": "main",
            "through": 12,
            "requests": [pending_delegation("req-main", 10, Some("MainWorker"), Some("m-main"))]
        }),
    );
    c.answer("session.branches", tree).await;

    let frames = resume_updates(&mut h, 2).await;
    assert_announced_before_parent_background(&frames);
    assert_state_reported_before_parent_background(&frames, true);
    let announce = frames
        .iter()
        .position(|f| {
            f["sessionId"] == "session"
                && f["update"]["sessionUpdate"] == "subagent_update"
                && f["update"]["sessionId"] == c_main
                && f["update"]["title"] == "MainWorker"
                && f["update"].get("state").is_none()
        })
        .unwrap_or_else(|| panic!("missing announcement for {c_main}:\n{}", json!(frames)));
    let marker = frames
        .iter()
        .position(|f| f["sessionId"] == c_main && f["update"]["sessionUpdate"] == "replay_complete")
        .unwrap_or_else(|| panic!("missing replay_complete for {c_main}:\n{}", json!(frames)));
    let unknown = frames
        .iter()
        .position(|f| f["sessionId"] == c_main && f["update"]["state"] == "unknown")
        .unwrap_or_else(|| panic!("missing unknown state for {c_main}:\n{}", json!(frames)));
    assert!(announce < marker && marker < unknown, "{}", json!(frames));
    let last_root = frames
        .iter()
        .rev()
        .find(|f| f["sessionId"] == "session" && f["update"]["sessionUpdate"] == "state_update")
        .unwrap();
    assert_eq!(
        last_root["update"]["background"],
        json!([{"type": "subagent", "sessionId": c_main}]),
        "{}",
        json!(frames)
    );

    c.event(
        "main",
        collab_result(13, "req-main", "m-main", json!({"status": "completed"})),
    );
    assert_eq!(
        session_update(&mut h, &c_main, "state_update").await,
        json!({"sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn"})
    );
    assert_eq!(
        session_update(&mut h, "session", "subagent_update").await,
        json!({
            "sessionUpdate": "subagent_update",
            "sessionId": c_main,
            "state": {"state": "idle", "stopReason": "end_turn"}
        })
    );
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["background"],
        json!([])
    );
    h.finish().await;
}

#[tokio::test]
async fn fresh_connection_resume_recovers_other_open_branch_subagent_without_replay() {
    let (mut h, mut c) = initialized_subagents().await;
    let c_main = child_session_id("m-main");
    let c_shared = child_session_id("m-shared");
    let c_queued = child_session_id("m-queued");
    let tree = json!({
        "defaultBranchId": "other",
        "branches": [
            {"branchId": "main", "head": 12, "state": "open"},
            {"branchId": "other", "head": 8, "parentBranchId": "main", "branchPoint": 5, "state": "open"}
        ]
    });

    h.request(
        2,
        "session/resume",
        json!({"sessionId": "session", "cwd": "/tmp"}),
    )
    .await;
    c.answer("session.attach", json!({"sequence": 12})).await;
    c.answer("session.branches", tree.clone()).await;
    c.answer(
        "session.turn.get",
        json!({"branchId": "other", "through": 8, "turn": null}),
    )
    .await;
    c.answer("session.history", page(8, json!([]))).await;
    let pending_other = c.call("session.collaboration.pending").await;
    assert_eq!(pending_other["params"]["branchId"], "other");
    c.ok(
        &pending_other,
        json!({
            "branchId": "other",
            "through": 8,
            "requests": [
                pending_delegation("req-shared-other", 7, Some("Current"), Some("m-shared"))
            ]
        }),
    );
    let pending_main = c.call("session.collaboration.pending").await;
    assert_eq!(pending_main["params"]["branchId"], "main");
    c.ok(
        &pending_main,
        json!({
            "branchId": "main",
            "through": 12,
            "requests": [
                pending_delegation("req-main", 10, Some("MainWorker"), Some("m-main")),
                pending_delegation("req-shared-main", 9, Some("Other"), Some("m-shared")),
                pending_delegation("req-queued", 11, Some("QueuedMain"), None)
            ]
        }),
    );
    c.answer("session.branches", tree).await;

    let frames = resume_updates(&mut h, 2).await;
    assert!(
        !frames
            .iter()
            .any(|f| f["update"]["sessionUpdate"] == "replay_complete"),
        "{}",
        json!(frames)
    );
    assert_announced_before_parent_background(&frames);
    assert_state_reported_before_parent_background(&frames, false);
    assert!(
        frames.iter().any(|f| {
            f["sessionId"] == "session"
                && f["update"]["sessionUpdate"] == "subagent_update"
                && f["update"]["sessionId"] == c_shared
                && f["update"]["title"] == "Other"
                && f["update"].get("state").is_none()
        }),
        "later-read branch delegation must win over earlier-read branch:\n{}",
        json!(frames)
    );
    let last_root = frames
        .iter()
        .rev()
        .find(|f| f["sessionId"] == "session" && f["update"]["sessionUpdate"] == "state_update")
        .unwrap();
    assert_eq!(
        last_root["update"]["background"],
        json!([
            {"type": "subagent", "sessionId": c_main},
            {"type": "subagent", "sessionId": c_shared}
        ]),
        "{}",
        json!(frames)
    );

    c.event(
        "main",
        collab_result(13, "req-main", "m-main", json!({"status": "completed"})),
    );
    assert_eq!(
        session_update(&mut h, &c_main, "state_update").await,
        json!({"sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn"})
    );
    session_update(&mut h, "session", "subagent_update").await;
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["background"],
        json!([{"type": "subagent", "sessionId": c_shared}])
    );

    c.event("main", collab_delivered_ok(14, "req-queued", "m-queued"));
    assert_eq!(
        session_update(&mut h, "session", "subagent_update").await,
        json!({"sessionUpdate": "subagent_update", "sessionId": c_queued, "title": "QueuedMain"})
    );
    assert_eq!(
        session_update(&mut h, &c_queued, "state_update").await["state"],
        "running"
    );
    session_update(&mut h, "session", "subagent_update").await;
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["background"],
        json!([
            {"type": "subagent", "sessionId": c_queued},
            {"type": "subagent", "sessionId": c_shared}
        ])
    );

    c.event(
        "main",
        collab_result(15, "req-queued", "m-queued", json!({"status": "completed"})),
    );
    assert_eq!(
        session_update(&mut h, &c_queued, "state_update").await["stopReason"],
        "end_turn"
    );
    session_update(&mut h, "session", "subagent_update").await;
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["background"],
        json!([{"type": "subagent", "sessionId": c_shared}])
    );

    c.event(
        "other",
        collab_result(
            9,
            "req-shared-other",
            "m-shared",
            json!({"status": "failed", "reason": "stale earlier delegation"}),
        ),
    );
    c.event(
        "main",
        collab_result(
            16,
            "req-shared-main",
            "m-shared",
            json!({"status": "completed"}),
        ),
    );
    assert_eq!(
        session_update(&mut h, &c_shared, "state_update").await["stopReason"],
        "end_turn"
    );
    session_update(&mut h, "session", "subagent_update").await;
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["background"],
        json!([])
    );
    h.finish().await;
}

#[tokio::test]
async fn resume_idles_other_open_branch_subagent_finished_offline() {
    let (mut h, mut c) = initialized_subagents().await;
    open_subagents_session(&mut h, &mut c).await;
    start_running_member(&mut h, &c).await;
    let child = child_session_id("m");
    let tree = json!({
        "defaultBranchId": "other",
        "branches": [
            {"branchId": "main", "head": 11, "state": "open"},
            {"branchId": "other", "head": 8, "parentBranchId": "main", "branchPoint": 5, "state": "open"}
        ]
    });
    c.event("main", changed("other", 11));
    c.answer(
        "session.turn.get",
        json!({"branchId": "other", "through": 8, "turn": null}),
    )
    .await;
    c.answer("session.history", page(8, json!([]))).await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId": "other", "through": 8, "requests": []}),
    )
    .await;
    c.answer("session.branches", tree.clone()).await;
    reload_warning(&mut h).await;
    c.event("other", turn("other-turn", 9, None));
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["background"][0]["sessionId"],
        child
    );
    let tree = json!({
        "defaultBranchId": "other",
        "branches": [
            {"branchId": "main", "head": 12, "state": "open"},
            {"branchId": "other", "head": 9, "parentBranchId": "main", "branchPoint": 5, "state": "open"}
        ]
    });

    h.request(3, "session/resume", replay()).await;
    c.answer("session.attach", json!({"sequence": 12})).await;
    c.answer("session.branches", tree.clone()).await;
    c.answer("session.history", page(9, json!([]))).await;
    c.answer("session.history", page(5, json!([]))).await;
    c.answer(
        "session.history",
        page(9, json!([turn("other-turn", 9, None)])),
    )
    .await;
    let pending_other = c.call("session.collaboration.pending").await;
    assert_eq!(pending_other["params"]["branchId"], "other");
    c.ok(
        &pending_other,
        json!({"branchId": "other", "through": 9, "requests": []}),
    );
    let pending_main = c.call("session.collaboration.pending").await;
    assert_eq!(pending_main["params"]["branchId"], "main");
    c.ok(
        &pending_main,
        json!({"branchId": "main", "through": 12, "requests": []}),
    );
    c.answer("session.branches", tree).await;

    let frames = resume_updates(&mut h, 3).await;
    h.finish().await;
    let child_state = frames
        .iter()
        .rev()
        .find(|f| f["sessionId"] == child && f["update"]["sessionUpdate"] == "state_update")
        .unwrap_or_else(|| panic!("expected idle state for {child}:\n{}", json!(frames)));
    assert_eq!(child_state["update"]["state"], "idle", "{}", json!(frames));
    assert!(
        child_state["update"].get("stopReason").is_none(),
        "{}",
        json!(frames)
    );
    let last_root = frames
        .iter()
        .rev()
        .find(|f| f["sessionId"] == "session" && f["update"]["sessionUpdate"] == "state_update")
        .unwrap();
    assert_eq!(
        last_root["update"]["background"],
        json!([]),
        "{}",
        json!(frames)
    );
}

#[tokio::test]
async fn cross_branch_resume_does_not_resurrect_subagent_settled_while_held() {
    let (mut h, mut c) = initialized_subagents().await;
    open_subagents_session(&mut h, &mut c).await;
    start_running_member(&mut h, &c).await;
    let child = child_session_id("m");
    let tree = json!({
        "defaultBranchId": "other",
        "branches": [
            {"branchId": "main", "head": 11, "state": "open"},
            {"branchId": "other", "head": 8, "parentBranchId": "main", "branchPoint": 5, "state": "open"}
        ]
    });

    h.request(3, "session/resume", replay()).await;
    c.answer("session.attach", json!({"sequence": 11})).await;
    c.answer("session.branches", tree.clone()).await;
    c.answer("session.history", page(8, json!([]))).await;
    c.answer("session.history", page(5, json!([]))).await;
    c.answer("session.history", page(8, json!([]))).await;
    let pending_other = c.call("session.collaboration.pending").await;
    assert_eq!(pending_other["params"]["branchId"], "other");
    c.ok(
        &pending_other,
        json!({"branchId": "other", "through": 8, "requests": []}),
    );
    let pending_main = c.call("session.collaboration.pending").await;
    assert_eq!(pending_main["params"]["branchId"], "main");
    c.ok(
        &pending_main,
        json!({
            "branchId": "main",
            "through": 10,
            "requests": [pending_delegation("r", 9, None, Some("m"))]
        }),
    );
    let verify = c.call("session.branches").await;
    c.event(
        "main",
        collab_result(11, "r", "m", json!({"status": "completed"})),
    );
    c.ok(&verify, tree);

    let frames = resume_updates(&mut h, 3).await;
    h.finish().await;
    assert_announced_before_parent_background(&frames);
    assert_state_reported_before_parent_background(&frames, true);
    assert!(
        !frames
            .iter()
            .any(|f| f["sessionId"] == child && f["update"]["state"] == "unknown"),
        "settled subagent must not be resurrected as unknown:\n{}",
        json!(frames)
    );
    let last_child = frames
        .iter()
        .rev()
        .find(|f| f["sessionId"] == child && f["update"]["sessionUpdate"] == "state_update")
        .unwrap();
    assert_eq!(last_child["update"]["state"], "idle", "{}", json!(frames));
    assert_eq!(
        last_child["update"]["stopReason"],
        "end_turn",
        "{}",
        json!(frames)
    );
    let last_root = frames
        .iter()
        .rev()
        .find(|f| f["sessionId"] == "session" && f["update"]["sessionUpdate"] == "state_update")
        .unwrap();
    assert_eq!(
        last_root["update"]["background"],
        json!([]),
        "{}",
        json!(frames)
    );
}

fn cross_branch_tree(main: u64, other: u64) -> Value {
    json!({
        "defaultBranchId": "other",
        "branches": [
            {"branchId": "main", "head": main, "state": "open"},
            {"branchId": "other", "head": other, "parentBranchId": "main", "branchPoint": 5, "state": "open"}
        ]
    })
}

fn assert_member_idle(frames: &[Value], reason: &str) {
    let child = child_session_id("m");
    let last = |session: &str, kind: &str| {
        &frames
            .iter()
            .rev()
            .find(|f| f["sessionId"] == session && f["update"]["sessionUpdate"] == kind)
            .unwrap()["update"]
    };
    let state = last(&child, "state_update");
    assert_eq!(state["state"], "idle", "{}", json!(frames));
    assert_eq!(state["stopReason"], reason, "{}", json!(frames));
    let mirror = last("session", "subagent_update");
    assert_eq!(mirror["sessionId"], child);
    assert_eq!(mirror["state"]["state"], "idle");
    assert_eq!(mirror["state"]["stopReason"], reason);
    assert_eq!(last("session", "state_update")["background"], json!([]));
}

#[tokio::test]
async fn resume_held_result_for_newly_discovered_member_survives_branch_change() {
    for branch in ["other", "third"] {
        let (mut h, mut c) = initialized_subagents().await;
        open_subagents_session(&mut h, &mut c).await;
        let tree = |head| {
            let mut tree = cross_branch_tree(11, if branch == "other" { head } else { 8 });
            if branch == "third" {
                tree["branches"].as_array_mut().unwrap().push(json!({"branchId": branch, "head": head, "parentBranchId":"main", "branchPoint":5, "state":"open"}));
            }
            tree
        };
        let done = collab_result(9, "y", "m", json!({"status":"completed"}));
        for id in [3, 4] {
            let head = if id == 3 { 8 } else { 9 };
            let through = if branch == "other" { head } else { 8 };
            h.request(id, "session/resume", replay()).await;
            c.answer("session.attach", json!({"sequence": 11})).await;
            c.answer("session.branches", tree(head)).await;
            c.answer("session.history", page(through, json!([]))).await;
            c.answer("session.history", page(5, json!([]))).await;
            let mut events = vec![];
            if branch == "other" {
                events.extend([
                    member_request("y", 7, "Y"),
                    collab_delivered_ok(8, "y", "m"),
                ]);
                if id == 4 {
                    events.push(done.clone());
                }
            }
            c.answer("session.history", page(through, json!(events)))
                .await;
            for name in ["other", "main", "third"] {
                if name == "third" && branch != name {
                    break;
                }
                let read = c.call("session.collaboration.pending").await;
                assert_eq!(read["params"]["branchId"], name);
                let requests = if name == branch && id == 3 {
                    json!([member_pending("y", 7, "Y", true)])
                } else {
                    json!([])
                };
                let cut = if name == "main" {
                    11
                } else if name == branch {
                    head
                } else {
                    8
                };
                c.ok(
                    &read,
                    json!({"branchId":name,"through":cut,"requests":requests}),
                );
            }
            let verify = c.call("session.branches").await;
            if id == 3 {
                c.event(branch, done.clone());
            }
            c.ok(&verify, tree(9));
            let frames = resume_updates(&mut h, id).await;
            assert_member_idle(post_replay_frames(&frames), "end_turn");
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn resume_held_result_supplies_failure_after_pending_read_omits_running_member() {
    for moved in [true, false] {
        let (mut h, mut c) = initialized_subagents().await;
        open_subagents_session(&mut h, &mut c).await;
        start_running_member(&mut h, &c).await;
        if !moved {
            let verify = resume_to_other_branch(
                &mut h,
                &mut c,
                true,
                json!([]),
                json!([pending_delegation("r", 9, None, Some("m"))]),
            )
            .await;
            c.ok(&verify, cross_branch_tree(11, 8));
            resume_updates(&mut h, 3).await;
        }
        h.request(4, "session/resume", replay()).await;
        c.answer("session.attach", json!({"sequence":11})).await;
        c.answer("session.branches", cross_branch_tree(11, 8)).await;
        for through in [8, 5, 8] {
            c.answer("session.history", page(through, json!([]))).await;
        }
        c.answer(
            "session.collaboration.pending",
            json!({"branchId":"other","through":8,"requests":[]}),
        )
        .await;
        let read = c.call("session.collaboration.pending").await;
        c.event(
            "main",
            collab_result(
                12,
                "r",
                "m",
                json!({"status":"failed","reason":"failed while resuming"}),
            ),
        );
        c.ok(&read, json!({"branchId":"main","through":12,"requests":[]}));
        c.answer("session.branches", cross_branch_tree(12, 8)).await;
        let frames = resume_updates(&mut h, 4).await;
        assert_member_idle(post_replay_frames(&frames), "error");
        h.finish().await;
    }
}

async fn resume_to_other_branch(
    h: &mut Harness,
    c: &mut Controls,
    with_replay: bool,
    other_events: Value,
    main_pending: Value,
) -> Value {
    let req = if with_replay {
        replay()
    } else {
        json!({"sessionId": "session", "cwd": "/tmp"})
    };
    h.request(3, "session/resume", req).await;
    c.answer("session.attach", json!({"sequence": 11})).await;
    c.answer("session.branches", cross_branch_tree(11, 8)).await;
    if with_replay {
        c.answer("session.history", page(8, json!([]))).await;
        c.answer("session.history", page(5, json!([]))).await;
    } else {
        c.answer(
            "session.turn.get",
            json!({"branchId": "other", "through": 8, "turn": null}),
        )
        .await;
    }
    c.answer("session.history", page(8, other_events)).await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId": "other", "through": 8, "requests": []}),
    )
    .await;
    let main_read = c.call("session.collaboration.pending").await;
    assert_eq!(main_read["params"]["branchId"], "main");
    c.ok(
        &main_read,
        json!({"branchId": "main", "through": 11, "requests": main_pending}),
    );
    c.call("session.branches").await
}

#[tokio::test]
async fn resume_handoff_keeps_work_delivered_after_old_branch_pending_read() {
    let (mut h, mut c) = initialized_subagents().await;
    let child = child_session_id("m");
    h.request(2, "session/resume", replay()).await;
    c.answer("session.attach", json!({"sequence": 10})).await;
    c.answer("session.branches", tree_with_default(10, 8, "main"))
        .await;
    c.answer(
        "session.history",
        page(
            10,
            json!([
                collab_request("old", 8, Some("First")),
                collab_delivered_ok(9, "old", "m"),
                collab_result(10, "old", "m", json!({"status": "completed"}))
            ]),
        ),
    )
    .await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId": "main", "through": 10, "requests": []}),
    )
    .await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId": "other", "through": 8, "requests": []}),
    )
    .await;
    c.answer("session.branches", tree_with_default(11, 8, "main"))
        .await;
    resume_updates(&mut h, 2).await;
    c.event("main", changed("other", 11));
    h.request(20, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    assert_eq!(h.frame().await["id"], 20);

    let verify = resume_to_other_branch(&mut h, &mut c, true, json!([]), json!([])).await;
    c.event("main", member_request("new", 12, "Late"));
    c.event("main", collab_delivered_ok(13, "new", "m"));
    c.ok(&verify, cross_branch_tree(13, 8));
    let assert_running = |frames: &[Value]| {
        let view = post_replay_frames(frames);
        let state = |session: &str| {
            view.iter()
                .rev()
                .find(|f| {
                    f["sessionId"] == session && f["update"]["sessionUpdate"] == "state_update"
                })
                .unwrap()
        };
        assert_eq!(
            state(&child)["update"]["state"],
            "running",
            "{}",
            json!(frames)
        );
        let mirror = view
            .iter()
            .rev()
            .find(|f| f["update"]["sessionId"] == child && f["update"].get("state").is_some())
            .unwrap();
        assert_eq!(mirror["update"]["state"]["state"], "running");
        assert_eq!(
            state("session")["update"]["background"],
            json!([{"type": "subagent", "sessionId": child}])
        );
    };
    assert_running(&resume_updates(&mut h, 3).await);

    h.request(4, "session/resume", replay()).await;
    c.answer("session.attach", json!({"sequence": 13})).await;
    c.answer("session.branches", cross_branch_tree(13, 8)).await;
    c.answer("session.history", page(8, json!([]))).await;
    c.answer("session.history", page(5, json!([]))).await;
    c.answer("session.history", page(8, json!([]))).await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId": "other", "through": 8, "requests": []}),
    )
    .await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId": "main", "through": 13,
            "requests": [member_pending("new", 12, "Late", true)]}),
    )
    .await;
    c.answer("session.branches", cross_branch_tree(13, 8)).await;
    assert_running(&resume_updates(&mut h, 4).await);
    c.event(
        "main",
        collab_result(14, "new", "m", json!({"status": "completed"})),
    );
    assert_member_completes_end_turn(&mut h, &child).await;
    h.finish().await;
}

#[tokio::test]
async fn cross_branch_resume_reports_child_state_before_parent_background() {
    for with_replay in [true, false] {
        let (mut h, mut c) = initialized_subagents().await;
        open_subagents_session(&mut h, &mut c).await;
        c.event("main", turn("turn", 9, None));
        session_update(&mut h, "session", "state_update").await;
        c.event("main", collab_request("r", 10, None));
        c.event("main", collab_delivered_ok(11, "r", "m"));
        for _ in 0..4 {
            h.frame().await;
        }
        let verify = resume_to_other_branch(
            &mut h,
            &mut c,
            with_replay,
            json!([]),
            json!([pending_delegation("r", 10, None, Some("m"))]),
        )
        .await;
        c.ok(&verify, cross_branch_tree(11, 8));
        let frames = resume_updates(&mut h, 3).await;
        h.finish().await;

        let child = child_session_id("m");
        assert_announced_before_parent_background(&frames);
        assert_state_reported_before_parent_background(&frames, with_replay);
        assert_eq!(
            frames
                .iter()
                .filter(|f| f["sessionId"] == child
                    && f["update"]["sessionUpdate"] == "replay_complete")
                .count(),
            usize::from(with_replay),
            "{}",
            json!(frames)
        );
        assert_eq!(
            frames
                .iter()
                .filter(|f| f["sessionId"] == child && f["update"]["state"] == "running")
                .count(),
            1,
            "running state must not be duplicated:\n{}",
            json!(frames)
        );
        assert_eq!(
            frames
                .iter()
                .filter(|f| {
                    f["sessionId"] == "session"
                        && f["update"]["sessionUpdate"] == "subagent_update"
                        && f["update"]["sessionId"] == child
                        && f["update"]["state"]["state"] == "running"
                })
                .count(),
            1,
            "stateful mirror must not be duplicated:\n{}",
            json!(frames)
        );
        let last_root = frames
            .iter()
            .rev()
            .find(|f| f["sessionId"] == "session" && f["update"]["sessionUpdate"] == "state_update")
            .unwrap();
        assert_eq!(
            last_root["update"]["background"],
            json!([{"type": "subagent", "sessionId": child}]),
            "{}",
            json!(frames)
        );
    }
}

#[tokio::test]
async fn cross_branch_resume_reports_current_state_after_history_only_announcement() {
    for with_replay in [true, false] {
        let (mut h, mut c) = initialized_subagents().await;
        open_subagents_session(&mut h, &mut c).await;
        c.event("main", turn("turn", 9, None));
        session_update(&mut h, "session", "state_update").await;
        let mut task = collab_request("r", 10, Some("Second"));
        task["data"]["target"] = json!({"kind": "member", "agent_id": "helper", "session_id": "m"});
        c.event("main", task.clone());
        c.event("main", collab_delivered_ok(11, "r", "m"));
        for _ in 0..4 {
            h.frame().await;
        }
        let old = json!([
            collab_request("old", 6, Some("First")),
            collab_delivered_ok(7, "old", "m"),
            collab_result(8, "old", "m", json!({"status": "completed"}))
        ]);
        let mut pending = pending_delegation("r", 10, Some("Second"), Some("m"));
        pending["request"]["target"] = task["data"]["target"].clone();
        let verify =
            resume_to_other_branch(&mut h, &mut c, with_replay, old, json!([pending])).await;
        c.ok(&verify, cross_branch_tree(11, 8));
        let frames = resume_updates(&mut h, 3).await;
        h.finish().await;

        let child = child_session_id("m");
        assert_announced_before_parent_background(&frames);
        assert_state_reported_before_parent_background(&frames, with_replay);
        assert_eq!(
            frames
                .iter()
                .filter(|f| f["sessionId"] == child
                    && f["update"]["sessionUpdate"] == "replay_complete")
                .count(),
            usize::from(with_replay),
            "{}",
            json!(frames)
        );
        assert_eq!(
            frames
                .iter()
                .filter(|f| f["sessionId"] == child && f["update"]["state"] == "running")
                .count(),
            1,
            "{}",
            json!(frames)
        );
        let last_root = frames
            .iter()
            .rev()
            .find(|f| f["sessionId"] == "session" && f["update"]["sessionUpdate"] == "state_update")
            .unwrap();
        assert_eq!(
            last_root["update"]["background"],
            json!([{"type": "subagent", "sessionId": child}]),
            "{}",
            json!(frames)
        );
    }
}

#[tokio::test]
async fn cross_branch_resume_held_result_idles_child_without_duplicate_state() {
    for with_replay in [true, false] {
        let (mut h, mut c) = initialized_subagents().await;
        open_subagents_session(&mut h, &mut c).await;
        c.event("main", turn("turn", 9, None));
        session_update(&mut h, "session", "state_update").await;
        c.event("main", collab_request("r", 10, None));
        c.event("main", collab_delivered_ok(11, "r", "m"));
        for _ in 0..4 {
            h.frame().await;
        }
        let verify = resume_to_other_branch(
            &mut h,
            &mut c,
            with_replay,
            json!([]),
            json!([pending_delegation("r", 10, None, Some("m"))]),
        )
        .await;
        c.event(
            "main",
            collab_result(12, "r", "m", json!({"status": "completed"})),
        );
        c.ok(&verify, cross_branch_tree(12, 8));
        let frames = resume_updates(&mut h, 3).await;
        h.finish().await;

        let child = child_session_id("m");
        assert_announced_before_parent_background(&frames);
        assert_state_reported_before_parent_background(&frames, with_replay);
        assert_eq!(
            frames
                .iter()
                .filter(|f| f["sessionId"] == child
                    && f["update"]["sessionUpdate"] == "replay_complete")
                .count(),
            usize::from(with_replay),
            "{}",
            json!(frames)
        );
        assert_eq!(
            frames
                .iter()
                .filter(|f| {
                    f["sessionId"] == child
                        && f["update"]["state"] == "idle"
                        && f["update"]["stopReason"] == "end_turn"
                })
                .count(),
            1,
            "held idle result must not be emitted twice:\n{}",
            json!(frames)
        );
        assert_eq!(
            frames
                .iter()
                .filter(|f| {
                    f["sessionId"] == "session"
                        && f["update"]["sessionUpdate"] == "subagent_update"
                        && f["update"]["sessionId"] == child
                        && f["update"]["state"]["state"] == "idle"
                        && f["update"]["state"]["stopReason"] == "end_turn"
                })
                .count(),
            1,
            "held idle mirror must not be emitted twice:\n{}",
            json!(frames)
        );
        let last_root = frames
            .iter()
            .rev()
            .find(|f| f["sessionId"] == "session" && f["update"]["sessionUpdate"] == "state_update")
            .unwrap();
        assert_eq!(
            last_root["update"]["background"],
            json!([]),
            "{}",
            json!(frames)
        );
    }
}

fn tree_with_default(main: u64, other: u64, default: &str) -> Value {
    json!({
        "defaultBranchId": default,
        "branches": [
            {"branchId": "main", "head": main, "state": "open"},
            {"branchId": "other", "head": other, "parentBranchId": "main", "branchPoint": 5, "state": "open"}
        ]
    })
}

async fn replay_main_with_open_other(
    h: &mut Harness,
    c: &mut Controls,
    id: u64,
    main_head: u64,
    other_head: u64,
    main_events: Value,
) -> Vec<Value> {
    let tree = tree_with_default(main_head, other_head, "main");
    h.request(id, "session/resume", replay()).await;
    c.answer("session.attach", json!({"sequence": main_head}))
        .await;
    c.answer("session.branches", tree.clone()).await;
    c.answer("session.history", page(main_head, main_events))
        .await;
    let p_main = c.call("session.collaboration.pending").await;
    assert_eq!(p_main["params"]["branchId"], "main");
    c.ok(
        &p_main,
        json!({"branchId": "main", "through": main_head, "requests": []}),
    );
    let p_other = c.call("session.collaboration.pending").await;
    assert_eq!(p_other["params"]["branchId"], "other");
    c.ok(
        &p_other,
        json!({"branchId": "other", "through": other_head, "requests": []}),
    );
    c.answer("session.branches", tree).await;
    resume_updates(h, id).await
}

fn post_replay_frames(frames: &[Value]) -> &[Value] {
    let root_marker = frames
        .iter()
        .position(|f| {
            f["sessionId"] == "session" && f["update"]["sessionUpdate"] == "replay_complete"
        })
        .unwrap_or_else(|| panic!("missing parent replay_complete:\n{}", json!(frames)));
    &frames[root_marker + 1..]
}

#[tokio::test]
async fn reused_member_offline_finish_on_other_branch_ignores_old_branch_failure() {
    let (mut h, mut c) = initialized_subagents().await;
    open_subagents_session(&mut h, &mut c).await;
    let child = child_session_id("m");

    let req_a = collab_request("req-a", 9, Some("OldA"));
    let del_a = collab_delivered_ok(10, "req-a", "m");
    let fail_a = collab_result(
        11,
        "req-a",
        "m",
        json!({"status": "failed", "reason": "old failure"}),
    );
    c.event("main", req_a.clone());
    c.event("main", del_a.clone());
    for _ in 0..4 {
        h.frame().await;
    }
    c.event("main", fail_a.clone());
    assert_eq!(
        session_update(&mut h, &child, "state_update").await["stopReason"],
        "error"
    );
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, "session", "state_update").await;

    let to_other = tree_with_default(12, 8, "other");
    c.event("main", changed("other", 12));
    c.answer(
        "session.turn.get",
        json!({"branchId": "other", "through": 8, "turn": null}),
    )
    .await;
    c.answer("session.history", page(8, json!([]))).await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId": "other", "through": 8, "requests": []}),
    )
    .await;
    c.answer("session.branches", to_other).await;
    reload_warning(&mut h).await;

    c.event(
        "other",
        requested_at(collab_request("req-b", 9, Some("NewB")), 20),
    );
    c.event(
        "other",
        requested_at(collab_delivered_ok(10, "req-b", "m"), 21),
    );
    assert_eq!(
        session_update(&mut h, &child, "state_update").await["state"],
        "running"
    );
    session_update(&mut h, "session", "subagent_update").await;
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["background"],
        json!([{"type": "subagent", "sessionId": child}])
    );

    let back_main = tree_with_default(13, 10, "main");
    c.event("main", changed("main", 13));
    c.answer(
        "session.turn.get",
        json!({"branchId": "main", "through": 13, "turn": null}),
    )
    .await;
    c.answer("session.history", page(13, json!([]))).await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId": "main", "through": 13, "requests": []}),
    )
    .await;
    c.answer("session.branches", back_main.clone()).await;
    c.event("main", turn("back", 14, None));
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["background"],
        json!([{"type": "subagent", "sessionId": child}])
    );

    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(
        session_update(&mut h, &child, "state_update").await["state"],
        "unknown"
    );
    session_update(&mut h, "session", "subagent_update").await;
    assert_eq!(c.next_method().await, "reconnected");
    c.answer("session.attach", json!({"sequence": 14})).await;
    c.answer("session.branches", tree_with_default(14, 10, "main"))
        .await;
    session_update(&mut h, "session", "session_info_update").await;
    mark_history_end("session");
    c.answer("session.history", page(14, json!([]))).await;
    let frame = h.frame().await;
    assert!(history_complete(&frame));
    assert_eq!(frame["params"]["sessionId"], "session");
    c.event("main", turn("back", 15, Some("done")));
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["background"],
        json!([{"type": "subagent", "sessionId": child}])
    );

    let frames = replay_main_with_open_other(
        &mut h,
        &mut c,
        3,
        15,
        11,
        json!([
            req_a,
            del_a,
            fail_a,
            turn("back", 14, None),
            turn("back", 15, Some("done"))
        ]),
    )
    .await;
    h.finish().await;

    let post = post_replay_frames(&frames);
    assert!(
        !post.iter().any(|f| f["update"]["stopReason"] == "error"
            || f["update"]["state"]["stopReason"] == "error"),
        "old failure must not be reported for finished other-branch work:\n{}",
        json!(frames)
    );
    let child_state = post
        .iter()
        .rev()
        .find(|f| f["sessionId"] == child && f["update"]["sessionUpdate"] == "state_update")
        .unwrap();
    assert_eq!(child_state["update"]["state"], "idle", "{}", json!(frames));
    assert!(
        child_state["update"].get("stopReason").is_none(),
        "{}",
        json!(frames)
    );
    let mirror = post
        .iter()
        .rev()
        .find(|f| {
            f["sessionId"] == "session"
                && f["update"]["sessionUpdate"] == "subagent_update"
                && f["update"]["sessionId"] == child
                && f["update"].get("state").is_some()
        })
        .unwrap();
    assert_eq!(
        mirror["update"]["state"]["state"],
        "idle",
        "{}",
        json!(frames)
    );
    assert!(
        mirror["update"]["state"].get("stopReason").is_none(),
        "{}",
        json!(frames)
    );
    let last_root = post
        .iter()
        .rev()
        .find(|f| f["sessionId"] == "session" && f["update"]["sessionUpdate"] == "state_update")
        .unwrap();
    assert_eq!(
        last_root["update"]["background"],
        json!([]),
        "{}",
        json!(frames)
    );
}

#[tokio::test]
async fn reused_member_completed_on_other_branch_ignores_old_branch_failure_on_replay() {
    let (mut h, mut c) = initialized_subagents().await;
    open_subagents_session(&mut h, &mut c).await;
    let child = child_session_id("m");

    let req_a = collab_request("req-a", 9, Some("OldA"));
    let del_a = collab_delivered_ok(10, "req-a", "m");
    let fail_a = collab_result(
        11,
        "req-a",
        "m",
        json!({"status": "failed", "reason": "old failure"}),
    );
    c.event("main", req_a.clone());
    c.event("main", del_a.clone());
    for _ in 0..4 {
        h.frame().await;
    }
    c.event("main", fail_a.clone());
    for _ in 0..3 {
        h.frame().await;
    }

    let to_other = tree_with_default(12, 8, "other");
    c.event("main", changed("other", 12));
    c.answer(
        "session.turn.get",
        json!({"branchId": "other", "through": 8, "turn": null}),
    )
    .await;
    c.answer("session.history", page(8, json!([]))).await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId": "other", "through": 8, "requests": []}),
    )
    .await;
    c.answer("session.branches", to_other).await;
    reload_warning(&mut h).await;

    c.event(
        "other",
        requested_at(collab_request("req-b", 9, Some("NewB")), 20),
    );
    c.event(
        "other",
        requested_at(collab_delivered_ok(10, "req-b", "m"), 21),
    );
    for _ in 0..3 {
        h.frame().await;
    }
    c.event(
        "other",
        requested_at(
            collab_result(11, "req-b", "m", json!({"status": "completed"})),
            22,
        ),
    );
    assert_eq!(
        session_update(&mut h, &child, "state_update").await["stopReason"],
        "end_turn"
    );
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, "session", "state_update").await;

    let frames =
        replay_main_with_open_other(&mut h, &mut c, 3, 12, 11, json!([req_a, del_a, fail_a])).await;
    h.finish().await;

    let post = post_replay_frames(&frames);
    let child_state = post
        .iter()
        .rev()
        .find(|f| f["sessionId"] == child && f["update"]["sessionUpdate"] == "state_update")
        .unwrap();
    assert_eq!(child_state["update"]["state"], "idle", "{}", json!(frames));
    assert_eq!(
        child_state["update"]["stopReason"],
        "end_turn",
        "{}",
        json!(frames)
    );
    let mirror = post
        .iter()
        .rev()
        .find(|f| {
            f["sessionId"] == "session"
                && f["update"]["sessionUpdate"] == "subagent_update"
                && f["update"]["sessionId"] == child
                && f["update"].get("state").is_some()
        })
        .unwrap();
    assert_eq!(
        mirror["update"]["state"]["stopReason"],
        "end_turn",
        "{}",
        json!(frames)
    );
}

#[tokio::test]
async fn same_branch_replay_adopts_newer_outcome_after_offline_completion() {
    let (mut h, mut c) = initialized_subagents().await;
    open_subagents_session(&mut h, &mut c).await;
    let child = child_session_id("m");

    let req_1 = collab_request("req-1", 9, Some("First"));
    let del_1 = collab_delivered_ok(10, "req-1", "m");
    c.event("main", req_1.clone());
    c.event("main", del_1.clone());
    for _ in 0..4 {
        h.frame().await;
    }

    let first = begin(&mut h, &mut c, 3).await;
    c.ok(
        &first,
        page(
            14,
            json!([
                req_1,
                del_1,
                collab_result(11, "req-1", "m", json!({"status": "completed"})),
                collab_request("req-2", 12, Some("Second")),
                collab_delivered_ok(13, "req-2", "m"),
                collab_result(
                    14,
                    "req-2",
                    "m",
                    json!({"status": "failed", "reason": "second failed"})
                )
            ]),
        ),
    );
    c.answer(
        "session.collaboration.pending",
        json!({"branchId": "main", "through": 14, "requests": []}),
    )
    .await;
    c.directory("main").await;

    let frames = resume_updates(&mut h, 3).await;
    h.finish().await;

    let post = post_replay_frames(&frames);
    let child_state = post
        .iter()
        .rev()
        .find(|f| f["sessionId"] == child && f["update"]["sessionUpdate"] == "state_update")
        .unwrap();
    assert_eq!(child_state["update"]["state"], "idle", "{}", json!(frames));
    assert_eq!(
        child_state["update"]["stopReason"],
        "error",
        "{}",
        json!(frames)
    );
    assert_eq!(
        child_state["update"]["error"]["message"],
        "second failed",
        "{}",
        json!(frames)
    );
    let last_root = post
        .iter()
        .rev()
        .find(|f| f["sessionId"] == "session" && f["update"]["sessionUpdate"] == "state_update")
        .unwrap();
    assert_eq!(
        last_root["update"]["background"],
        json!([]),
        "{}",
        json!(frames)
    );
}

#[tokio::test]
async fn cross_branch_replay_with_unseen_older_failure_keeps_newer_completion() {
    let (mut h, mut c) = initialized_subagents().await;
    let child = child_session_id("m");
    let open_other = tree_with_default(11, 8, "other");
    h.request(
        2,
        "session/resume",
        json!({"sessionId": "session", "cwd": "/tmp"}),
    )
    .await;
    c.answer("session.attach", json!({"sequence": 11})).await;
    c.answer("session.branches", open_other.clone()).await;
    c.answer(
        "session.turn.get",
        json!({"branchId": "other", "through": 8, "turn": null}),
    )
    .await;
    c.answer("session.history", page(8, json!([]))).await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId": "other", "through": 8, "requests": []}),
    )
    .await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId": "main", "through": 11, "requests": []}),
    )
    .await;
    c.answer("session.branches", open_other).await;
    resume_updates(&mut h, 2).await;

    c.event(
        "other",
        requested_at(collab_request("req-b", 9, Some("BranchB")), 20),
    );
    c.event(
        "other",
        requested_at(collab_delivered_ok(10, "req-b", "m"), 21),
    );
    for _ in 0..4 {
        h.frame().await;
    }
    c.event(
        "other",
        requested_at(
            collab_result(11, "req-b", "m", json!({"status": "completed"})),
            22,
        ),
    );
    for _ in 0..3 {
        h.frame().await;
    }

    let unseen_main = json!([
        collab_request("req-a", 9, Some("BranchA")),
        collab_delivered_ok(10, "req-a", "m"),
        collab_result(
            11,
            "req-a",
            "m",
            json!({"status": "failed", "reason": "unseen error"})
        )
    ]);
    for id in [3, 4] {
        let frames =
            replay_main_with_open_other(&mut h, &mut c, id, 11, 11, unseen_main.clone()).await;
        let post = post_replay_frames(&frames);
        let child_state = post
            .iter()
            .rev()
            .find(|f| f["sessionId"] == child && f["update"]["sessionUpdate"] == "state_update")
            .unwrap();
        assert_eq!(
            child_state["update"]["state"],
            "idle",
            "id={id}:\n{}",
            json!(frames)
        );
        assert!(
            child_state["update"]["stopReason"] == "end_turn",
            "id={id}:\n{}",
            json!(frames)
        );
        let mirror = post
            .iter()
            .rev()
            .find(|f| {
                f["sessionId"] == "session"
                    && f["update"]["sessionUpdate"] == "subagent_update"
                    && f["update"]["sessionId"] == child
                    && f["update"].get("state").is_some()
            })
            .unwrap();
        assert_eq!(
            mirror["update"]["state"]["state"],
            "idle",
            "id={id}:\n{}",
            json!(frames)
        );
        assert!(
            mirror["update"]["state"]["stopReason"] == "end_turn",
            "id={id}:\n{}",
            json!(frames)
        );
        let last_root = post
            .iter()
            .rev()
            .find(|f| f["sessionId"] == "session" && f["update"]["sessionUpdate"] == "state_update")
            .unwrap();
        assert_eq!(
            last_root["update"]["background"],
            json!([]),
            "id={id}:\n{}",
            json!(frames)
        );
    }
    h.finish().await;
}

fn member_collab_request(id: &str, seq: u64, title: &str) -> Value {
    let mut event = collab_request(id, seq, Some(title));
    event["data"]["target"] = json!({"kind": "member", "agent_id": "helper", "session_id": "m"});
    event
}

fn last_subagent_title<'a>(frames: &'a [Value], initial: &'a str) -> &'a str {
    let child = child_session_id("m");
    frames
        .iter()
        .filter(|f| {
            f["sessionId"] == "session"
                && f["update"]["sessionUpdate"] == "subagent_update"
                && f["update"]["sessionId"] == child
        })
        .filter_map(|f| f["update"].get("title"))
        .next_back()
        .map_or(initial, |v| v.as_str().unwrap_or(""))
}

fn assert_replayed_terminal_state(frames: &[Value], reason: Option<&str>) {
    let child = child_session_id("m");
    let post = post_replay_frames(frames);
    let children: Vec<_> = post
        .iter()
        .filter(|f| f["sessionId"] == child && f["update"]["sessionUpdate"] == "state_update")
        .collect();
    let mirrors: Vec<_> = post
        .iter()
        .filter(|f| {
            f["sessionId"] == "session"
                && f["update"]["sessionUpdate"] == "subagent_update"
                && f["update"]["sessionId"] == child
                && f["update"].get("state").is_some()
        })
        .collect();
    assert_eq!(mirrors.len(), children.len(), "{}", json!(frames));
    for (child_frame, parent_frame) in children.iter().zip(&mirrors) {
        let mut state = child_frame["update"].clone();
        state.as_object_mut().unwrap().remove("sessionUpdate");
        assert_eq!(state, parent_frame["update"]["state"], "{}", json!(frames));
    }
    let last = &children.last().unwrap()["update"];
    assert_eq!(last["state"], "idle", "{}", json!(frames));
    assert_eq!(last["stopReason"].as_str(), reason, "{}", json!(frames));
    let root = post
        .iter()
        .rev()
        .find(|f| f["sessionId"] == "session" && f["update"]["sessionUpdate"] == "state_update")
        .unwrap();
    assert_eq!(root["update"]["background"], json!([]), "{}", json!(frames));
}

#[tokio::test]
async fn reused_member_replay_keeps_newer_title_with_known_outcome() {
    let (mut h, mut c) = initialized_subagents().await;
    open_subagents_session(&mut h, &mut c).await;
    let a = [
        collab_request("Y", 9, Some("OldA")),
        collab_delivered_ok(10, "Y", "m"),
        collab_result(
            11,
            "Y",
            "m",
            json!({"status": "failed", "reason": "old failure"}),
        ),
    ];
    for event in &a {
        c.event("main", event.clone());
    }
    for _ in 0..7 {
        h.frame().await;
    }
    c.event("main", changed("other", 12));
    c.answer(
        "session.turn.get",
        json!({"branchId": "other", "through": 3, "turn": null}),
    )
    .await;
    c.answer("session.history", page(3, json!([]))).await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId": "other", "through": 3, "requests": []}),
    )
    .await;
    c.answer("session.branches", tree_with_default(12, 3, "other"))
        .await;
    reload_warning(&mut h).await;
    c.event(
        "other",
        requested_at(member_collab_request("X", 4, "NewB"), 20),
    );
    c.event("other", requested_at(collab_delivered_ok(5, "X", "m"), 21));
    c.event(
        "other",
        requested_at(
            collab_result(6, "X", "m", json!({"status": "completed"})),
            22,
        ),
    );
    let mut live = Vec::new();
    for _ in 0..6 {
        live.push(h.frame().await["params"].clone());
    }
    assert_eq!(last_subagent_title(&live, "OldA"), "NewB");
    c.event("main", changed("main", 13));
    c.answer(
        "session.turn.get",
        json!({"branchId": "main", "through": 13, "turn": null}),
    )
    .await;
    c.answer("session.history", page(13, json!([]))).await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId": "main", "through": 13, "requests": []}),
    )
    .await;
    c.answer("session.branches", tree_with_default(13, 6, "main"))
        .await;
    c.event("main", turn("back", 14, None));
    session_update(&mut h, "session", "state_update").await;
    c.event("main", turn("back", 15, Some("done")));
    session_update(&mut h, "session", "state_update").await;
    let frames = replay_main_with_open_other(
        &mut h,
        &mut c,
        3,
        15,
        6,
        json!([
            a[0],
            a[1],
            a[2],
            changed("other", 12),
            changed("main", 13),
            turn("back", 14, None),
            turn("back", 15, Some("done"))
        ]),
    )
    .await;
    h.finish().await;
    assert_replayed_terminal_state(&frames, Some("end_turn"));
    assert_eq!(
        last_subagent_title(&frames, "NewB"),
        "NewB",
        "{}",
        json!(frames)
    );
}

#[tokio::test]
async fn reused_member_replay_keeps_newer_title_after_offline_finish() {
    let (mut h, mut c) = initialized_subagents().await;
    open_subagents_session(&mut h, &mut c).await;
    let child = child_session_id("m");

    let req_a = collab_request("req-a", 9, Some("OldA"));
    let del_a = collab_delivered_ok(10, "req-a", "m");
    let fail_a = collab_result(
        11,
        "req-a",
        "m",
        json!({"status": "failed", "reason": "old failure"}),
    );
    c.event("main", req_a.clone());
    c.event("main", del_a.clone());
    for _ in 0..4 {
        h.frame().await;
    }
    c.event("main", fail_a.clone());
    assert_eq!(
        session_update(&mut h, &child, "state_update").await["stopReason"],
        "error"
    );
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, "session", "state_update").await;

    let to_other = tree_with_default(12, 8, "other");
    c.event("main", changed("other", 12));
    c.answer(
        "session.turn.get",
        json!({"branchId": "other", "through": 8, "turn": null}),
    )
    .await;
    c.answer("session.history", page(8, json!([]))).await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId": "other", "through": 8, "requests": []}),
    )
    .await;
    c.answer("session.branches", to_other).await;
    reload_warning(&mut h).await;

    c.event(
        "other",
        requested_at(member_collab_request("req-b", 9, "NewB"), 20),
    );
    let mut delivery = requested_at(collab_delivered_ok(10, "req-b", "m"), 21);
    delivery["id"] = json!("del-b");
    c.event("other", delivery);
    assert_eq!(
        session_update(&mut h, &child, "state_update").await["state"],
        "running"
    );
    session_update(&mut h, "session", "subagent_update").await;
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["background"],
        json!([{"type": "subagent", "sessionId": child}])
    );

    let back_main = tree_with_default(13, 10, "main");
    c.event("main", changed("main", 13));
    c.answer(
        "session.turn.get",
        json!({"branchId": "main", "through": 13, "turn": null}),
    )
    .await;
    c.answer("session.history", page(13, json!([]))).await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId": "main", "through": 13, "requests": []}),
    )
    .await;
    c.answer("session.branches", back_main).await;
    c.event("main", turn("back", 14, None));
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["background"],
        json!([{"type": "subagent", "sessionId": child}])
    );

    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(
        session_update(&mut h, &child, "state_update").await["state"],
        "unknown"
    );
    session_update(&mut h, "session", "subagent_update").await;
    assert_eq!(c.next_method().await, "reconnected");
    c.answer("session.attach", json!({"sequence": 14})).await;
    c.answer("session.branches", tree_with_default(14, 11, "main"))
        .await;
    session_update(&mut h, "session", "session_info_update").await;
    mark_history_end("session");
    c.answer("session.history", page(14, json!([]))).await;
    let frame = h.frame().await;
    assert!(history_complete(&frame));
    assert_eq!(frame["params"]["sessionId"], "session");
    c.event("main", turn("back", 15, Some("done")));
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["background"],
        json!([{"type": "subagent", "sessionId": child}])
    );

    let frames = replay_main_with_open_other(
        &mut h,
        &mut c,
        3,
        15,
        11,
        json!([
            req_a,
            del_a,
            fail_a,
            changed("other", 12),
            changed("main", 13),
            turn("back", 14, None),
            turn("back", 15, Some("done"))
        ]),
    )
    .await;
    h.finish().await;
    assert_replayed_terminal_state(&frames, None);
    assert_eq!(
        last_subagent_title(&frames, "NewB"),
        "NewB",
        "{}",
        json!(frames)
    );
}

#[tokio::test]
async fn resume_without_replay_does_not_repeat_unchanged_title() {
    let (mut h, mut c) = initialized_subagents().await;
    open_subagents_session(&mut h, &mut c).await;
    let child = child_session_id("m");

    c.event("main", collab_request("req-1", 9, Some("Worker")));
    c.event("main", collab_delivered_ok(10, "req-1", "m"));
    for _ in 0..4 {
        h.frame().await;
    }

    h.request(
        3,
        "session/resume",
        json!({"sessionId": "session", "cwd": "/tmp"}),
    )
    .await;
    c.answer("session.attach", json!({"sequence": 10})).await;
    c.directory("main").await;
    let same_frames = resume_updates(&mut h, 3).await;
    let sub_updates: Vec<_> = same_frames
        .iter()
        .filter(|f| {
            f["sessionId"] == "session"
                && f["update"]["sessionUpdate"] == "subagent_update"
                && f["update"]["sessionId"] == child
        })
        .collect();
    assert_eq!(sub_updates.len(), 2, "{}", json!(same_frames));
    assert_eq!(
        sub_updates[0]["update"],
        json!({"sessionUpdate": "subagent_update", "sessionId": child, "title": "Worker"})
    );
    assert_eq!(
        sub_updates[1]["update"],
        json!({
            "sessionUpdate": "subagent_update",
            "sessionId": child,
            "state": {"state": "running"}
        })
    );

    let verify = resume_to_other_branch(
        &mut h,
        &mut c,
        false,
        json!([]),
        json!([pending_delegation("req-1", 9, Some("Worker"), Some("m"))]),
    )
    .await;
    c.ok(&verify, cross_branch_tree(11, 8));
    let moved_frames = resume_updates(&mut h, 3).await;
    h.finish().await;
    let moved_sub_updates: Vec<_> = moved_frames
        .iter()
        .filter(|f| {
            f["sessionId"] == "session"
                && f["update"]["sessionUpdate"] == "subagent_update"
                && f["update"]["sessionId"] == child
        })
        .collect();
    assert_eq!(moved_sub_updates.len(), 2, "{}", json!(moved_frames));
    assert_eq!(
        moved_sub_updates[0]["update"],
        json!({"sessionUpdate": "subagent_update", "sessionId": child, "title": "Worker"})
    );
    assert_eq!(
        moved_sub_updates[1]["update"],
        json!({
            "sessionUpdate": "subagent_update",
            "sessionId": child,
            "state": {"state": "running"}
        })
    );
}

#[tokio::test]
async fn resume_handoff_between_branch_reads_reconciles_on_second_replay() {
    let child = child_session_id("m");
    for with_replay in [true, false] {
        let (mut h, mut c) = initialized_subagents().await;
        let old = json!([
            collab_request("req-x", 7, Some("First")),
            collab_delivered_ok(8, "req-x", "m")
        ]);
        let req = if with_replay {
            replay()
        } else {
            json!({"sessionId": "session", "cwd": "/tmp"})
        };
        h.request(2, "session/resume", req).await;
        c.answer("session.attach", json!({"sequence": 11})).await;
        c.answer("session.branches", tree_with_default(11, 8, "other"))
            .await;
        if with_replay {
            c.answer("session.history", page(8, json!([]))).await;
            c.answer("session.history", page(5, json!([]))).await;
        } else {
            c.answer(
                "session.turn.get",
                json!({"branchId": "other", "through": 8, "turn": null}),
            )
            .await;
        }
        c.answer("session.history", page(8, old.clone())).await;

        let pending_other = c.call("session.collaboration.pending").await;
        assert_eq!(pending_other["params"]["branchId"], "other");
        c.ok(
            &pending_other,
            json!({
                "branchId": "other",
                "through": 8,
                "requests": [pending_delegation("req-x", 7, Some("First"), Some("m"))]
            }),
        );

        let done_x = collab_result(9, "req-x", "m", json!({"status": "completed"}));
        let pending_main = c.call("session.collaboration.pending").await;
        assert_eq!(pending_main["params"]["branchId"], "main");
        c.event("other", done_x.clone());
        let mut second = pending_delegation("req-y", 12, Some("Second"), Some("m"));
        second["request"]["target"] =
            json!({"kind": "member", "agent_id": "helper", "session_id": "m"});
        c.ok(
            &pending_main,
            json!({
                "branchId": "main",
                "through": 13,
                "requests": [second.clone()]
            }),
        );
        c.answer("session.branches", tree_with_default(13, 9, "other"))
            .await;
        let first_frames = resume_updates(&mut h, 2).await;
        assert_announced_before_parent_background(&first_frames);
        assert_state_reported_before_parent_background(&first_frames, with_replay);
        assert_resumed_member_active(&first_frames, &child, "First", "Second", with_replay);

        h.request(3, "session/resume", replay()).await;
        c.answer("session.attach", json!({"sequence": 13})).await;
        c.answer("session.branches", tree_with_default(13, 9, "other"))
            .await;
        c.answer("session.history", page(9, json!([]))).await;
        c.answer("session.history", page(5, json!([]))).await;
        c.answer("session.history", page(9, json!([old[0], old[1], done_x])))
            .await;
        let p_other_2 = c.call("session.collaboration.pending").await;
        assert_eq!(p_other_2["params"]["branchId"], "other");
        c.ok(
            &p_other_2,
            json!({"branchId": "other", "through": 9, "requests": []}),
        );
        let p_main_2 = c.call("session.collaboration.pending").await;
        assert_eq!(p_main_2["params"]["branchId"], "main");
        c.ok(
            &p_main_2,
            json!({"branchId": "main", "through": 13, "requests": [second]}),
        );
        c.answer("session.branches", tree_with_default(13, 9, "other"))
            .await;
        let second_frames = resume_updates(&mut h, 3).await;

        assert_announced_before_parent_background(&second_frames);
        assert_state_reported_before_parent_background(&second_frames, true);
        let post = post_replay_frames(&second_frames);
        assert_eq!(
            post.iter()
                .filter(|f| f["sessionId"] == child
                    && f["update"]["sessionUpdate"] == "replay_complete")
                .count(),
            1,
            "with_replay={with_replay}:\n{}",
            json!(second_frames)
        );
        let child_state = post
            .iter()
            .rev()
            .find(|f| f["sessionId"] == child && f["update"]["sessionUpdate"] == "state_update")
            .unwrap();
        assert_eq!(
            child_state["update"]["state"],
            "unknown",
            "with_replay={with_replay}:\n{}",
            json!(second_frames)
        );
        assert_eq!(
            last_subagent_title(&second_frames, "First"),
            "Second",
            "with_replay={with_replay}:\n{}",
            json!(second_frames)
        );
        let last_root = post
            .iter()
            .rev()
            .find(|f| f["sessionId"] == "session" && f["update"]["sessionUpdate"] == "state_update")
            .unwrap();
        assert_eq!(
            last_root["update"]["background"],
            json!([{"type": "subagent", "sessionId": child}]),
            "with_replay={with_replay}:\n{}",
            json!(second_frames)
        );

        c.event(
            "main",
            collab_result(
                14,
                "req-y",
                "m",
                json!({"status": "failed", "reason": "Y failed"}),
            ),
        );
        let child_failed = session_update(&mut h, &child, "state_update").await;
        assert_eq!(child_failed["state"], "idle");
        assert_eq!(child_failed["stopReason"], "error");
        assert_eq!(child_failed["error"]["message"], "Y failed");
        let mirror_failed = session_update(&mut h, "session", "subagent_update").await;
        assert_eq!(mirror_failed["sessionId"], child);
        assert_eq!(mirror_failed["state"]["stopReason"], "error");
        assert_eq!(
            session_update(&mut h, "session", "state_update").await["background"],
            json!([])
        );
        h.finish().await;
    }
}

#[tokio::test]
async fn resume_handoff_between_branch_reads_delivers_live_result_without_replay() {
    let (mut h, mut c) = initialized_subagents().await;
    let child = child_session_id("m");
    h.request(
        2,
        "session/resume",
        json!({"sessionId": "session", "cwd": "/tmp"}),
    )
    .await;
    c.answer("session.attach", json!({"sequence": 11})).await;
    c.answer("session.branches", tree_with_default(11, 8, "other"))
        .await;
    c.answer(
        "session.turn.get",
        json!({"branchId": "other", "through": 8, "turn": null}),
    )
    .await;
    c.answer("session.history", page(8, json!([]))).await;

    let pending_other = c.call("session.collaboration.pending").await;
    assert_eq!(pending_other["params"]["branchId"], "other");
    c.ok(
        &pending_other,
        json!({
            "branchId": "other",
            "through": 8,
            "requests": [pending_delegation("req-x", 7, Some("First"), Some("m"))]
        }),
    );

    let pending_main = c.call("session.collaboration.pending").await;
    assert_eq!(pending_main["params"]["branchId"], "main");
    let mut second = pending_delegation("req-y", 12, Some("Second"), Some("m"));
    second["request"]["target"] =
        json!({"kind": "member", "agent_id": "helper", "session_id": "m"});
    c.ok(
        &pending_main,
        json!({
            "branchId": "main",
            "through": 13,
            "requests": [second]
        }),
    );
    c.answer("session.branches", tree_with_default(13, 9, "other"))
        .await;
    let first_frames = resume_updates(&mut h, 2).await;
    assert_announced_before_parent_background(&first_frames);
    assert_state_reported_before_parent_background(&first_frames, false);
    assert_resumed_member_active(&first_frames, &child, "First", "Second", false);

    c.event(
        "main",
        collab_result(
            14,
            "req-y",
            "m",
            json!({"status": "cancelled", "reason": "Y stopped"}),
        ),
    );
    c.event("other", turn("after", 9, None));
    let child_done = session_update(&mut h, &child, "state_update").await;
    assert_eq!(
        child_done,
        json!({"sessionUpdate": "state_update", "state": "idle", "stopReason": "cancelled"})
    );
    let mirror_done = session_update(&mut h, "session", "subagent_update").await;
    assert_eq!(
        mirror_done,
        json!({
            "sessionUpdate": "subagent_update",
            "sessionId": child,
            "state": {"state": "idle", "stopReason": "cancelled"}
        })
    );
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["background"],
        json!([])
    );
    let after = session_update(&mut h, "session", "state_update").await;
    assert_eq!(after["state"], "running");
    assert_eq!(after["background"], json!([]));

    c.event(
        "other",
        collab_result(10, "req-x", "m", json!({"status": "completed"})),
    );
    h.request(3, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    assert_eq!(h.frame().await["id"], 3);
    h.finish().await;
}

fn member_request(id: &str, seq: u64, title: &str) -> Value {
    let mut req = collab_request(id, seq, Some(title));
    req["data"]["target"] = json!({"kind": "member", "agent_id": "helper", "session_id": "m"});
    req
}

fn member_pending(id: &str, seq: u64, title: &str, delivered: bool) -> Value {
    let mut delegation = pending_delegation(id, seq, Some(title), delivered.then_some("m"));
    delegation["request"] = member_request(id, seq, title)["data"].clone();
    delegation
}

fn assert_resumed_member_active(
    frames: &[Value],
    child: &str,
    initial_title: &str,
    expected_title: &str,
    with_replay: bool,
) {
    assert_eq!(
        last_subagent_title(frames, initial_title),
        expected_title,
        "{}",
        json!(frames)
    );
    let view = if with_replay {
        post_replay_frames(frames)
    } else {
        frames
    };
    assert_eq!(
        view.iter()
            .rev()
            .find(|f| f["sessionId"] == child && f["update"]["sessionUpdate"] == "state_update")
            .unwrap_or_else(|| panic!("missing child state_update:\n{}", json!(frames)))["update"]
            ["state"],
        "unknown",
        "{}",
        json!(frames)
    );
    assert_eq!(
        view.iter()
            .rev()
            .find(|f| {
                f["sessionId"] == "session"
                    && f["update"]["sessionUpdate"] == "subagent_update"
                    && f["update"]["sessionId"] == child
                    && f["update"].get("state").is_some()
            })
            .unwrap_or_else(|| panic!("missing stateful subagent mirror:\n{}", json!(frames)))["update"]
            ["state"]["state"],
        "unknown",
        "{}",
        json!(frames)
    );
    assert_eq!(
        view.iter()
            .rev()
            .find(|f| f["sessionId"] == "session" && f["update"]["sessionUpdate"] == "state_update")
            .unwrap()["update"]["background"],
        json!([{"type": "subagent", "sessionId": child}]),
        "{}",
        json!(frames)
    );
}

async fn check_held_delivery(request_before_read: bool, x_is_new: bool) {
    let (mut h, mut c) = initialized_subagents().await;
    open_subagents_session(&mut h, &mut c).await;
    let child = child_session_id("m");
    let x_time = if x_is_new { 30 } else { 10 };
    let request = requested_at(member_request("x", 9, "X"), x_time);
    let delivered = requested_at(collab_delivered_ok(10, "x", "m"), x_time + 1);
    let done = requested_at(
        collab_result(11, "x", "m", json!({"status":"completed"})),
        x_time + 2,
    );
    let cut = if request_before_read { 9 } else { 8 };
    h.request(3, "session/resume", replay()).await;
    c.answer("session.attach", json!({"sequence":cut})).await;
    c.answer("session.branches", tree_with_default(cut, 8, "main"))
        .await;
    let (events, requests) = if request_before_read {
        (
            json!([request]),
            json!([requested_at(member_pending("x", 9, "X", false), x_time)]),
        )
    } else {
        (json!([]), json!([]))
    };
    c.answer("session.history", page(cut, events)).await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId":"main","through":cut,"requests":requests}),
    )
    .await;
    let read = c.call("session.collaboration.pending").await;
    assert_eq!(read["params"]["branchId"], "other");
    if !request_before_read {
        c.event("main", request.clone());
    }
    c.event("main", delivered.clone());
    if !x_is_new {
        c.event("main", done.clone());
    }
    c.ok(
        &read,
        json!({"branchId":"other","through":10,"requests":[requested_at(member_pending("y",9,"Y",true),20)]}),
    );
    c.answer(
        "session.branches",
        tree_with_default(if x_is_new { 10 } else { 11 }, 10, "main"),
    )
    .await;
    let frames = resume_updates(&mut h, 3).await;
    assert_resumed_member_active(&frames, &child, "", "Y", true);
    if !x_is_new {
        assert!(!frames.iter().any(|f| f["update"]["title"] == "X"
            || f["sessionId"] == child && f["update"]["state"] == "running"));
    }
    c.event(
        "other",
        requested_at(
            collab_result(11, "y", "m", json!({"status":"failed","reason":"Y failed"})),
            22,
        ),
    );
    if x_is_new {
        assert_eq!(
            session_update(&mut h, &child, "state_update").await["state"],
            "running"
        );
        let mirror = session_update(&mut h, "session", "subagent_update").await;
        assert_eq!(mirror["title"], "X");
        assert_eq!(mirror["sessionId"], child);
        assert_eq!(mirror["state"]["state"], "running");
        c.event("main", done);
        assert_member_completes_end_turn(&mut h, &child).await;
    } else {
        let failed = session_update(&mut h, &child, "state_update").await;
        assert_eq!(failed["stopReason"], "error");
        assert_eq!(failed["error"]["message"], "Y failed");
        let mirror = session_update(&mut h, "session", "subagent_update").await;
        assert_eq!(mirror["sessionId"], child);
        assert_eq!(mirror["state"]["stopReason"], "error");
        assert_eq!(
            session_update(&mut h, "session", "state_update").await["background"],
            json!([])
        );
        let again = replay_main_with_open_other(
            &mut h,
            &mut c,
            4,
            11,
            11,
            json!([request, delivered, done]),
        )
        .await;
        assert_member_idle(post_replay_frames(&again), "error");
        assert_eq!(last_subagent_title(&again, "Y"), "Y");
    }
    h.finish().await;
}

#[tokio::test]
async fn resume_held_delivery_of_pending_request_preserves_newer_failure() {
    check_held_delivery(true, false).await;
}

#[tokio::test]
async fn resume_held_delivery_requested_after_read_preserves_newer_failure() {
    check_held_delivery(false, false).await;
}

#[tokio::test]
async fn resume_held_delivery_resolved_by_late_result() {
    check_held_delivery(false, true).await;
}

#[tokio::test]
async fn resume_held_delivery_after_reconnect_supersedes_unchecked_work() {
    let (mut h, mut c) = initialized_subagents().await;
    let child = child_session_id("m");
    open_subagents_session(&mut h, &mut c).await;
    start_running_member(&mut h, &c).await;
    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(
        session_update(&mut h, &child, "state_update").await["state"],
        "unknown"
    );
    session_update(&mut h, "session", "subagent_update").await;
    assert_eq!(c.next_method().await, "reconnected");
    c.answer("session.attach", json!({"sequence":12})).await;
    c.answer("session.branches", cross_branch_tree(12, 8)).await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"other","through":8,"turn":null}),
    )
    .await;
    c.answer("session.history", page(8, json!([]))).await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId":"other","through":8,"requests":[]}),
    )
    .await;
    c.answer("session.branches", cross_branch_tree(12, 8)).await;
    c.event("other", requested_at(member_request("x", 9, "X"), 20));
    c.event("other", requested_at(collab_delivered_ok(10, "x", "m"), 21));
    c.event("other", turn("next", 11, None));
    let mut frames = vec![];
    loop {
        let frame = h.frame().await["params"].clone();
        if frame["sessionId"] == "session" && frame["update"]["state"] == "running" {
            assert_eq!(
                frame["update"]["background"],
                json!([{"type":"subagent","sessionId":child}])
            );
            break;
        }
        frames.push(frame);
    }
    if let Some(frame) = frames
        .iter()
        .find(|frame| frame["update"]["sessionUpdate"] == "notice")
    {
        check_reload_warning(&frame["update"]);
    } else {
        reload_warning(&mut h).await;
    }
    assert!(
        frames
            .iter()
            .any(|f| f["sessionId"] == child && f["update"]["state"] == "running")
    );
    assert!(frames.iter().any(|f| f["update"]["sessionId"] == child
        && f["update"]["title"] == "X"
        && f["update"]["state"]["state"] == "running"));
    c.event(
        "other",
        collab_result(12, "x", "m", json!({"status":"completed"})),
    );
    assert_member_completes_end_turn(&mut h, &child).await;
    h.finish().await;
}

async fn resume_handoff_x_to_y(
    h: &mut Harness,
    c: &mut Controls,
    replay_first: bool,
    y_delivered: bool,
) -> Vec<Value> {
    let req = if replay_first {
        replay()
    } else {
        json!({"sessionId": "session", "cwd": "/tmp"})
    };
    h.request(2, "session/resume", req).await;
    c.answer("session.attach", json!({"sequence": 11})).await;
    c.answer("session.branches", tree_with_default(11, 8, "other"))
        .await;
    if replay_first {
        c.answer("session.history", page(8, json!([]))).await;
        c.answer("session.history", page(5, json!([]))).await;
    } else {
        c.answer(
            "session.turn.get",
            json!({"branchId": "other", "through": 8, "turn": null}),
        )
        .await;
    }
    c.answer(
        "session.history",
        page(
            8,
            json!([
                collab_request("X", 7, Some("First")),
                collab_delivered_ok(8, "X", "m")
            ]),
        ),
    )
    .await;
    c.answer(
        "session.collaboration.pending",
        json!({
            "branchId": "other",
            "through": 8,
            "requests": [pending_delegation("X", 7, Some("First"), Some("m"))]
        }),
    )
    .await;
    let second = c.call("session.collaboration.pending").await;
    assert_eq!(second["params"]["branchId"], "main");
    c.event(
        "other",
        collab_result(9, "X", "m", json!({"status": "completed"})),
    );
    c.ok(
        &second,
        json!({
            "branchId": "main",
            "through": 13,
            "requests": [member_pending("Y", 12, "Second", y_delivered)]
        }),
    );
    c.answer("session.branches", tree_with_default(13, 9, "other"))
        .await;
    let frames = resume_updates(h, 2).await;
    assert_announced_before_parent_background(&frames);
    assert_state_reported_before_parent_background(&frames, replay_first);
    frames
}

async fn replay_other_with_active_z(
    h: &mut Harness,
    c: &mut Controls,
    id: u64,
    held_y_mode: Option<bool>,
) -> Vec<Value> {
    h.request(id, "session/resume", replay()).await;
    let attach = c.call("session.attach").await;
    if let Some(with_delivery) = held_y_mode {
        if with_delivery {
            c.event("main", member_request("Y", 12, "Second"));
            c.event("main", collab_delivered_ok(13, "Y", "m"));
        }
        c.event(
            "main",
            collab_result(
                14,
                "Y",
                "m",
                json!({"status": "failed", "reason": "Y failed"}),
            ),
        );
        c.event("other", requested_at(member_request("Z", 10, "Third"), 30));
        c.event("other", requested_at(collab_delivered_ok(11, "Z", "m"), 31));
    }
    c.ok(&attach, json!({"sequence": 14}));
    c.answer("session.branches", tree_with_default(14, 11, "other"))
        .await;
    c.answer("session.history", page(11, json!([]))).await;
    c.answer("session.history", page(5, json!([]))).await;
    c.answer(
        "session.history",
        page(
            11,
            json!([
                collab_request("X", 7, Some("First")),
                collab_delivered_ok(8, "X", "m"),
                collab_result(9, "X", "m", json!({"status": "completed"})),
                requested_at(member_request("Z", 10, "Third"), 30),
                requested_at(collab_delivered_ok(11, "Z", "m"), 31)
            ]),
        ),
    )
    .await;
    c.answer(
        "session.collaboration.pending",
        json!({
            "branchId": "other",
            "through": 11,
            "requests": [requested_at(member_pending("Z", 10, "Third", true), 30)]
        }),
    )
    .await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId": "main", "through": 14, "requests": []}),
    )
    .await;
    c.answer("session.branches", tree_with_default(14, 11, "other"))
        .await;
    resume_updates(h, id).await
}

async fn assert_member_completes_end_turn(h: &mut Harness, child: &str) {
    assert_eq!(
        session_update(h, child, "state_update").await["stopReason"],
        "end_turn"
    );
    assert_eq!(
        session_update(h, "session", "subagent_update").await["state"]["stopReason"],
        "end_turn"
    );
    assert_eq!(
        session_update(h, "session", "state_update").await["background"],
        json!([])
    );
}

async fn check_later_z_during_replay(with_delivery: bool) {
    let (mut h, mut c) = initialized_subagents().await;
    let child = child_session_id("m");
    let first = resume_handoff_x_to_y(&mut h, &mut c, !with_delivery, true).await;
    assert_resumed_member_active(&first, &child, "First", "Second", !with_delivery);

    let second = replay_other_with_active_z(&mut h, &mut c, 3, Some(with_delivery)).await;
    assert_announced_before_parent_background(&second);
    assert_state_reported_before_parent_background(&second, true);
    assert_resumed_member_active(&second, &child, "Second", "Third", true);

    let third = replay_other_with_active_z(&mut h, &mut c, 4, None).await;
    assert_announced_before_parent_background(&third);
    assert_state_reported_before_parent_background(&third, true);
    assert_resumed_member_active(&third, &child, "Second", "Third", true);

    c.event(
        "other",
        requested_at(
            collab_result(12, "Z", "m", json!({"status": "completed"})),
            32,
        ),
    );
    assert_member_completes_end_turn(&mut h, &child).await;
    h.finish().await;
}

#[tokio::test]
async fn resume_handoff_later_delegation_during_replay_is_not_overwritten_by_held_result() {
    check_later_z_during_replay(false).await;
}

#[tokio::test]
async fn resume_handoff_later_delegation_with_held_delivery_is_not_overwritten() {
    check_later_z_during_replay(true).await;
}

#[tokio::test]
async fn resume_handoff_switch_to_newer_branch_keeps_newer_delegation() {
    let (mut h, mut c) = initialized_subagents().await;
    let child = child_session_id("m");
    let first = resume_handoff_x_to_y(&mut h, &mut c, false, true).await;
    assert_resumed_member_active(&first, &child, "First", "Second", false);

    h.request(3, "session/resume", replay()).await;
    c.answer("session.attach", json!({"sequence": 14})).await;
    c.answer("session.branches", tree_with_default(14, 9, "main"))
        .await;
    c.answer(
        "session.history",
        page(
            14,
            json!([
                member_request("Y", 12, "Second"),
                collab_delivered_ok(13, "Y", "m"),
                changed("main", 14)
            ]),
        ),
    )
    .await;
    c.answer(
        "session.collaboration.pending",
        json!({
            "branchId": "main",
            "through": 14,
            "requests": [member_pending("Y", 12, "Second", true)]
        }),
    )
    .await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId": "other", "through": 9, "requests": []}),
    )
    .await;
    c.answer("session.branches", tree_with_default(14, 9, "main"))
        .await;
    let frames = resume_updates(&mut h, 3).await;
    assert_announced_before_parent_background(&frames);
    assert_state_reported_before_parent_background(&frames, true);
    assert_resumed_member_active(&frames, &child, "First", "Second", true);

    c.event(
        "main",
        collab_result(15, "Y", "m", json!({"status": "completed"})),
    );
    assert_member_completes_end_turn(&mut h, &child).await;
    h.finish().await;
}

#[tokio::test]
async fn resume_handoff_reconnect_then_replay_keeps_newer_delegation() {
    let (mut h, mut c) = initialized_subagents().await;
    let child = child_session_id("m");
    let first = resume_handoff_x_to_y(&mut h, &mut c, true, true).await;
    assert_resumed_member_active(&first, &child, "First", "Second", true);

    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    c.answer("session.attach", json!({"sequence": 13})).await;
    c.answer("session.branches", tree_with_default(13, 9, "other"))
        .await;
    session_update(&mut h, "session", "session_info_update").await;
    mark_history_end("session");
    c.answer("session.history", page(9, json!([]))).await;
    let frame = h.frame().await;
    assert!(history_complete(&frame));
    assert_eq!(frame["params"]["sessionId"], "session");

    h.request(3, "session/resume", replay()).await;
    c.answer("session.attach", json!({"sequence": 13})).await;
    c.answer("session.branches", tree_with_default(13, 9, "other"))
        .await;
    c.answer("session.history", page(9, json!([]))).await;
    c.answer("session.history", page(5, json!([]))).await;
    c.answer(
        "session.history",
        page(
            9,
            json!([
                collab_request("X", 7, Some("First")),
                collab_delivered_ok(8, "X", "m"),
                collab_result(9, "X", "m", json!({"status": "completed"}))
            ]),
        ),
    )
    .await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId": "other", "through": 9, "requests": []}),
    )
    .await;
    c.answer(
        "session.collaboration.pending",
        json!({
            "branchId": "main",
            "through": 13,
            "requests": [member_pending("Y", 12, "Second", true)]
        }),
    )
    .await;
    c.answer("session.branches", tree_with_default(13, 9, "other"))
        .await;
    let frames = resume_updates(&mut h, 3).await;
    assert_announced_before_parent_background(&frames);
    assert_state_reported_before_parent_background(&frames, true);
    assert_resumed_member_active(&frames, &child, "First", "Second", true);

    c.event(
        "main",
        collab_result(14, "Y", "m", json!({"status": "completed"})),
    );
    assert_member_completes_end_turn(&mut h, &child).await;
    h.finish().await;
}

#[tokio::test]
async fn undelivered_delegation_held_failure_reconciles_to_active_delegation_on_replay() {
    let (mut h, mut c) = initialized_subagents().await;
    let child = child_session_id("m");
    let _ = resume_handoff_x_to_y(&mut h, &mut c, true, false).await;

    let _second = replay_other_with_active_z(&mut h, &mut c, 3, Some(true)).await;

    let third = replay_other_with_active_z(&mut h, &mut c, 4, None).await;
    assert_announced_before_parent_background(&third);
    assert_state_reported_before_parent_background(&third, true);
    assert_resumed_member_active(&third, &child, "Second", "Third", true);

    c.event(
        "other",
        requested_at(
            collab_result(12, "Z", "m", json!({"status": "completed"})),
            32,
        ),
    );
    assert_member_completes_end_turn(&mut h, &child).await;
    h.finish().await;
}

#[tokio::test]
async fn failed_member_recheck_waits_for_the_child_and_replay_markers() {
    for outcome in ["complete", "failed", "cancelled", "settled"] {
        let (mut h, mut c) = open(false).await;
        start_running_member(&mut h, &c).await;
        c.frames
            .send(json!({"jsonrpc":"2.0","method":"approval.request","params":
        member_approval_request("a", "route", "turn", "a")}))
            .unwrap();
        c.answer(MEMBER_DETAIL, member_detail("r", "m", "route"))
            .await;
        let permission = h.frame().await;
        assert_eq!(permission["method"], "session/request_permission");
        reply_permission(&mut h, &permission, "allow_once").await;
        let recheck = c.call(MEMBER_DETAIL).await;
        let read = begin(&mut h, &mut c, 3).await;
        c.reject(&recheck, "unavailable");
        h.barrier(&mut c, 4).await;
        let child = child_session_id("m");
        match outcome {
            "failed" => {
                c.reject(&read, "failed");
                assert!(h.answer(3).await["error"].is_object());
            }
            "cancelled" => {
                send(
                    &mut h.writer,
                    json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":3}}),
                )
                .await;
                assert!(h.answer(3).await["error"].is_object());
            }
            _ => {
                if outcome == "settled" {
                    c.frames.send(json!({"jsonrpc":"2.0","method":"approval.resolved","params":{
                    "sessionId":"session","branchId":"main","requestId":"a","decision":"deny"
                }})).unwrap();
                }
                c.ok(
                    &read,
                    page(
                        10,
                        json!([
                            collab_request("r", 9, None),
                            collab_delivered_ok(10, "r", "m")
                        ]),
                    ),
                );
                c.directory("main").await;
                let frames = resume_updates(&mut h, 3).await;
                for session in ["session", &child] {
                    assert!(
                        frames.iter().any(|f| f["sessionId"] == session
                            && f["update"]["sessionUpdate"] == "replay_complete"),
                        "{frames:?}"
                    );
                }
            }
        }
        if outcome != "settled" {
            let retry = h.frame().await;
            assert_eq!(retry["method"], "session/request_permission", "{retry}");
            assert_eq!(retry["params"]["sessionId"], child);
            assert_eq!(retry["params"]["options"].as_array().unwrap().len(), 1);
            assert_eq!(retry["params"]["options"][0]["optionId"], "reject_once");
            reply_permission(&mut h, &retry, "reject_once").await;
            assert_eq!(
                c.call("approval.respond").await["params"]["decision"],
                "deny"
            );
        }
        h.barrier(&mut c, 5).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn failed_member_recheck_waits_for_the_switch_that_aborted_replay() {
    for settled in [false, true] {
        let (mut h, mut c) = open(false).await;
        start_running_member(&mut h, &c).await;
        c.frames
            .send(json!({"jsonrpc":"2.0","method":"approval.request","params":
                member_approval_request("a", "route", "turn", "a")}))
            .unwrap();
        c.answer(MEMBER_DETAIL, member_detail("r", "m", "route"))
            .await;
        let first = h.frame().await;
        assert_eq!(first["method"], "session/request_permission");
        reply_permission(&mut h, &first, "allow_once").await;
        let recheck = c.call(MEMBER_DETAIL).await;
        let read = begin(&mut h, &mut c, 3).await;
        c.reject(&recheck, "unavailable");
        h.barrier(&mut c, 4).await;
        c.event("main", changed("other", 11));
        c.ok(&read, page(10, json!([])));
        c.directory("main").await;
        assert!(h.answer(3).await["error"].is_object());
        let turn = c.call("session.turn.get").await;
        assert_eq!(turn["params"]["branchId"], "other");
        h.barrier(&mut c, 5).await;
        if settled {
            c.frames
                .send(
                    json!({"jsonrpc":"2.0","method":"approval.resolved","params":{
                        "sessionId":"session","branchId":"main","requestId":"a","decision":"deny"
                    }}),
                )
                .unwrap();
        }
        c.ok(&turn, json!({"branchId":"other","through":8,"turn":null}));
        c.answer("session.history", page(8, json!([]))).await;
        c.directory("other").await;
        reload_warning(&mut h).await;
        if !settled {
            let retry = h.frame().await;
            assert_eq!(retry["method"], "session/request_permission", "{retry}");
            assert_eq!(retry["params"]["sessionId"], child_session_id("m"));
            assert_eq!(retry["params"]["options"].as_array().unwrap().len(), 1);
            assert_eq!(retry["params"]["options"][0]["optionId"], "reject_once");
            reply_permission(&mut h, &retry, "reject_once").await;
            assert_eq!(
                c.call("approval.respond").await["params"]["decision"],
                "deny"
            );
        }
        h.barrier(&mut c, 6).await;
        h.finish().await;
    }
}

pub(super) async fn resume_for_archive(h: &mut Harness, c: &mut Controls, request: u64) {
    let first = begin(h, c, request).await;
    c.ok(&first, page(8, json!([])));
    c.answer(
        "session.exec.pending",
        json!({"branchId":"main","through":8,"tasks":[]}),
    )
    .await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId":"main","through":8,"requests":[]}),
    )
    .await;
    c.directory("main").await;
    update(h, "replay_complete").await;
    h.state("idle").await;
    assert!(h.answer(request).await["result"].is_object());
}

#[tokio::test]
async fn archive_check_cannot_stop_a_reopened_session() {
    let (mut h, mut c) = initialized_with(Daemon::Archive(ArchiveServer::Current)).await;
    resume_for_archive(&mut h, &mut c, 2).await;
    let session = json!({"sessionId":"session"});
    let clients = json!([{"sessionId":"session","attachedClients":1}]);
    h.request(3, "session/archive", session.clone()).await;
    let read = c.call("session.summaries").await;
    h.request(4, "session/close", session).await;
    c.directory("main").await;
    for _ in 0..2 {
        c.answer("session.summaries", clients.clone()).await;
    }
    c.answer("session.stop", json!({})).await;
    c.answer("session.idle", json!({})).await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId":"main","through":9,"requests":[]}),
    )
    .await;
    c.answer(
        "session.exec.pending",
        json!({"branchId":"main","through":9,"tasks":[]}),
    )
    .await;
    c.answer("session.idle", json!({})).await;
    assert_eq!(c.next_method().await, "session.detach");
    assert_eq!(h.answer(4).await["result"], json!({}));
    resume_for_archive(&mut h, &mut c, 5).await;
    c.ok(&read, clients);
    assert_eq!(h.answer(3).await["error"]["code"], -32001);
    h.finish().await;
}

#[tokio::test]
async fn archive_stops_each_kind_of_work_once_then_detaches_and_archives() {
    let (mut h, mut c) = initialized_with(Daemon::Archive(ArchiveServer::Current)).await;
    resume_for_archive(&mut h, &mut c, 2).await;
    let permission = archive_permission(&mut h, &c).await;
    h.request(3, "session/archive", json!({"sessionId":"session"}))
        .await;
    c.answer(
        "session.summaries",
        json!([{"sessionId":"session","attachedClients":1}]),
    )
    .await;
    let withdrawn = next_request(&mut h, "$/cancel_request").await;
    assert_eq!(withdrawn["params"]["requestId"], permission["id"]);
    c.directory("main").await;
    let list = c.call("session.loop.list").await;
    assert_eq!(
        list["params"],
        json!({"sessionId":"session","branchId":"main"})
    );
    let loops = ["running", "stopped", "waiting", "expired"]
        .map(|state| json!({"loopId":state,"state":state,"round":1}));
    c.ok(&list, json!({"loops":loops}));
    for id in ["running", "waiting"] {
        let stop = c.call("session.loop.stop").await;
        assert_eq!(stop["params"], json!({"sessionId":"session","loopId":id}));
        c.ok(&stop, json!({}));
    }
    let target = json!({"sessionId":"session","branchId":"main"});
    let read = c.call("session.input.pending").await;
    assert_eq!(read["params"], target);
    c.ok(
        &read,
        json!({"branchId":"main","through":12,"next":"more","inputs":[
            {"inputId":"report","mode":"steer","sequence":8,"applied":false},
            {"inputId":"record","mode":"append","sequence":9,"applied":false},
            {"inputId":"released","mode":"queue","sequence":10,"applied":true}
        ]}),
    );
    let page = c.call("session.input.pending").await;
    assert_eq!(page["params"]["through"], 12);
    assert_eq!(page["params"]["after"], "more");
    c.ok(
        &page,
        json!({"branchId":"main","through":12,"inputs":[
            {"inputId":"queued","mode":"queue","sequence":11,"applied":false},
            {"inputId":"other","mode":"queue","sequence":12,"applied":false}
        ]}),
    );

    for (input, sequence) in [("queued", 13), ("other", 14)] {
        let withdraw = c.call("session.input.withdraw").await;
        assert_eq!(
            withdraw["params"],
            json!({"sessionId":"session","branchId":"main","inputId":input})
        );
        c.ok(&withdraw, json!({"status":"deleted","sequence":sequence}));
    }
    let stop = c.call("session.stop").await;
    assert_eq!(stop["params"], target);
    c.ok(&stop, json!({}));
    c.answer("session.idle", json!({})).await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId":"main","through":17,
        "requests":[pending_delegation("request",8,None,Some("member"))]}),
    )
    .await;
    let cancel = c.call("session.collaboration.cancel").await;
    assert_eq!(cancel["params"]["memberSessionId"], "member");
    c.ok(&cancel, json!({}));
    c.answer("session.exec.pending", tasks("main", 17)).await;
    let stop = c.call("session.exec.stop").await;
    assert_eq!(stop["params"]["taskId"], "task");
    c.ok(&stop, json!({}));
    c.answer("session.idle", json!({})).await;
    assert_eq!(c.next_method().await, "session.detach");
    let write = c.call("session.archive").await;
    assert_eq!(write["params"], json!({"sessionId":"session"}));
    c.ok(&write, json!({"sessionId":"session","archivedAt":1}));
    assert_eq!(h.answer(3).await["result"], json!({}));
    h.request(4, "session/list", json!({})).await;
    c.answer("session.summaries", json!([])).await;
    assert!(h.answer(4).await["result"].is_object());
    h.finish().await;
}

#[tokio::test]
async fn archive_timeout_prevents_a_late_detach_from_reversing_unarchive() {
    let (mut h, mut c) = initialized_with(Daemon::Archive(ArchiveServer::HoldDetach)).await;
    resume_for_archive(&mut h, &mut c, 2).await;
    let session = json!({"sessionId":"session"});
    let clients = json!([{"sessionId":"session","attachedClients":1}]);
    h.request(3, "session/archive", session.clone()).await;
    c.answer("session.summaries", clients.clone()).await;
    c.directory("main").await;
    c.answer("session.loop.list", json!({"loops":[]})).await;
    let empty = json!({"branchId":"main","through":9,"inputs":[]});
    c.answer("session.input.pending", empty).await;
    c.answer("session.stop", json!({})).await;
    c.answer("session.idle", json!({})).await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId":"main","through":9,"requests":[]}),
    )
    .await;
    c.answer(
        "session.exec.pending",
        json!({"branchId":"main","through":9,"tasks":[]}),
    )
    .await;
    c.answer("session.idle", json!({})).await;
    let detach = c.call("session.detach").await;
    advance_close_clock(&mut h, &mut c, 31).await;
    let error = h.answer(3).await;
    assert_eq!(error["error"]["code"], -32001);
    assert_eq!(error["error"]["message"], "Session close timed out");
    h.request(4, "session/unarchive", session).await;
    c.answer("session.summaries", clients).await;
    c.answer("session.unarchive", json!({})).await;
    assert_eq!(h.answer(4).await["result"], json!({}));
    c.ok(&detach, json!({}));
    for id in [5, 6] {
        h.request(id, "session/list", json!({})).await;
        c.answer("session.summaries", json!([])).await;
        assert!(h.answer(id).await["result"].is_object());
    }
    resume_for_archive(&mut h, &mut c, 7).await;
    h.finish().await;
}

#[tokio::test]
async fn archive_requires_live_loop_protection_on_every_connection() {
    for v2 in [false, true] {
        for reconnect in [false, true] {
            let daemon = Daemon::Archive(if reconnect {
                ArchiveServer::Current
            } else {
                ArchiveServer::Legacy
            });
            let (mut h, mut c) = start_with(daemon, v2, 64 * 1024, String::new()).await;
            let session = if v2 {
                let init = h
                    .initialize(
                        1,
                        json!({"protocolVersion":2,"info":{"name":"client","version":"1"}}),
                    )
                    .await;
                init["result"]["capabilities"]["session"].clone()
            } else {
                let init = h
                    .initialize(1, json!({"protocolVersion":1,"clientCapabilities":{}}))
                    .await;
                init["result"]["agentCapabilities"]["sessionCapabilities"].clone()
            };
            assert!(session.is_object());
            if reconnect {
                assert_eq!(session["archive"], json!({}));
                c.frames.send(json!("legacy")).unwrap();
                assert_eq!(c.next_method().await, "reconnected");
                loop {
                    h.request(2, "session/list", json!({})).await;
                    tokio::select! {
                        frame = c.call("session.summaries") => {
                            c.ok(&frame, json!([]));
                            assert!(h.answer(2).await["result"].is_object());
                            break;
                        }
                        frame = h.answer(2) => assert_eq!(frame["error"]["data"]["code"], "daemon_unavailable", "{frame}"),
                    }
                }
            } else {
                assert!(session.get("archive").is_none(), "{session}");
            }
            for (id, method) in [(3, "session/archive"), (4, "session/unarchive")] {
                h.request(id, method, json!({"sessionId":"session"})).await;
                tokio::select! {
                    response = h.answer(id) => assert_eq!(response["error"]["code"], -32601, "{response}"),
                    request = c.native.recv() => panic!("unsupported archive request: {request:?}"),
                }
            }
            h.request(5, "session/list", json!({"archived":"include"}))
                .await;
            assert_eq!(h.answer(5).await["error"]["code"], -32602);
            h.finish().await;
        }
    }
}

#[tokio::test]
async fn archive_stop_failure_and_timeout_leave_the_session_unarchived() {
    for timeout in [false, true] {
        let (mut h, mut c) = initialized_with(Daemon::Archive(ArchiveServer::Current)).await;
        resume_for_archive(&mut h, &mut c, 2).await;
        h.request(3, "session/archive", json!({"sessionId":"session"}))
            .await;
        c.answer(
            "session.summaries",
            json!([{"sessionId":"session","attachedClients":1}]),
        )
        .await;
        c.directory("main").await;
        c.answer("session.loop.list", json!({"loops":[]})).await;
        c.answer(
            "session.input.pending",
            json!({"branchId":"main","through":9,"inputs":[]}),
        )
        .await;
        c.answer("session.stop", json!({})).await;
        c.answer("session.idle", json!({})).await;
        c.answer(
            "session.collaboration.pending",
            json!({"branchId":"main","through":9,
            "requests":[pending_delegation("request",8,None,Some("member"))]}),
        )
        .await;
        let cancel = c.call("session.collaboration.cancel").await;
        if timeout {
            advance_close_clock(&mut h, &mut c, 31).await;
        } else {
            c.reject(&cancel, "storage_failed");
        }
        let error = h.answer(3).await;
        assert_eq!(error["error"]["code"], -32001, "{error}");
        if timeout {
            assert_eq!(error["error"]["message"], "Session close timed out");
            c.ok(&cancel, json!({}));
        } else {
            assert_eq!(error["error"]["data"]["nativeAppError"], "storage_failed");
        }
        for id in [4, 5] {
            h.request(id, "session/list", json!({})).await;
            c.answer(
                "session.summaries",
                json!([{"sessionId":"session","cwd":"/tmp"}]),
            )
            .await;
            assert_eq!(
                h.answer(id).await["result"]["sessions"][0]["archived"],
                false
            );
        }
        h.finish().await;
    }
}

async fn archive_permission(h: &mut Harness, c: &Controls) -> Value {
    c.frames
        .send(json!({
            "jsonrpc":"2.0", "method":"approval.request",
            "params":{"sessionId":"session","branchId":"main","requestId":"confirm","env":"local",
            "source":{"kind":"tool","turn_id":"turn","request_id":"model","call_id":"agent-1"},
            "call":{"name":"agent","input":{"prompt":"help"}},"reason":"Spawn subagent"}
        }))
        .unwrap();
    next_request(h, "session/request_permission").await
}

async fn archive_uncertain_submission(queued: bool) {
    let (mut h, mut c) = initialized_with(Daemon::Archive(ArchiveServer::Current)).await;
    resume_for_archive(&mut h, &mut c, 2).await;
    let permission = archive_permission(&mut h, &c).await;
    h.prompt(3, "pending").await;
    c.unseen().await;
    let submit = c.call("session.submit").await;
    h.request(4, "session/archive", json!({"sessionId":"session"}))
        .await;
    c.answer(
        "session.summaries",
        json!([{"sessionId":"session","attachedClients":1}]),
    )
    .await;
    let withdrawn_request = next_request(&mut h, "$/cancel_request").await;
    assert_eq!(withdrawn_request["params"]["requestId"], permission["id"]);
    c.reject(&submit, "submission_unknown");
    let state = if queued { "queued" } else { "released" };
    c.answer(
        "session.input_lookup",
        accepted("main", input(&submit, "written", 9), state),
    )
    .await;
    if queued {
        let stop = c.stop_submission().await;
        assert_eq!(
            stop["params"]["submissionId"],
            submit["params"]["submissionId"]
        );
        c.ok(&stop, withdrawn(10));
        assert_eq!(h.answer(3).await["error"]["code"], -32800);
    } else {
        assert_eq!(h.answer(3).await["result"]["messageId"], "written");
    }
    let result = h.answer(4).await;
    assert_eq!(
        result["error"]["data"]["code"], "submission_unknown",
        "{result}"
    );
    assert_eq!(
        result["error"]["data"]["submissionId"],
        submit["params"]["submissionId"]
    );
    let reopened = next_request(&mut h, "session/request_permission").await;
    assert_ne!(reopened["id"], permission["id"]);
    advance_close_clock(&mut h, &mut c, 31).await;
    h.request(5, "session/list", json!({"archived":"only"}))
        .await;
    c.answer("session.summaries", json!([])).await;
    assert_eq!(h.answer(5).await["result"]["sessions"], json!([]));
    h.finish().await;
}

#[tokio::test]
async fn archive_uncertain_queued_input_is_withdrawn_before_reporting_failure() {
    archive_uncertain_submission(true).await;
}

#[tokio::test]
async fn archive_uncertain_released_input_keeps_its_message_id() {
    archive_uncertain_submission(false).await;
}

async fn cancel_child(h: &mut Harness, child: &str) {
    send(
        &mut h.writer,
        json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":child}}),
    )
    .await;
}

#[tokio::test]
async fn child_cancel_targets_one_assignment_and_waits_for_its_result() {
    let (mut h, mut c) = initialized_with(Daemon::Subagents(true)).await;
    open_subagents_session(&mut h, &mut c).await;
    c.event("main", turn("turn", 9, None));
    session_update(&mut h, "session", "state_update").await;
    let child = child_session_id("m");
    for (seq, member, request) in [(10, "other", "sibling"), (12, "m", "first")] {
        c.event("main", collab_request(request, seq, None));
        c.event("main", collab_delivered_ok(seq + 1, request, member));
        session_update(&mut h, "session", "subagent_update").await;
        session_update(&mut h, &child_session_id(member), "state_update").await;
        let state = session_update(&mut h, "session", "subagent_update").await;
        assert_eq!(state["capabilities"], json!({"cancel":{}}));
        session_update(&mut h, "session", "state_update").await;
    }
    cancel_child(&mut h, &child).await;
    let cancel = c.call("session.collaboration.cancel").await;
    assert_eq!(
        cancel["params"],
        json!({"sessionId":"session","branchId":"main",
        "memberSessionId":"m","requestEventId":"first"})
    );
    c.reject(&cancel, "unavailable");
    assert_eq!(
        session_update(&mut h, &child, "notice").await["severity"],
        "warning"
    );
    cancel_child(&mut h, &child).await;
    let retry = c.call("session.collaboration.cancel").await;
    assert_eq!(retry["params"], cancel["params"]);
    c.event(
        "main",
        collab_result(
            14,
            "first",
            "m",
            json!({"status":"cancelled","reason":"stop"}),
        ),
    );
    assert_eq!(
        session_update(&mut h, &child, "state_update").await["stopReason"],
        "cancelled"
    );
    let mirror = session_update(&mut h, "session", "subagent_update").await;
    assert_eq!(mirror["state"]["stopReason"], "cancelled");
    assert_eq!(mirror["capabilities"], json!({}));
    let parent = session_update(&mut h, "session", "state_update").await;
    assert_eq!(parent["state"], "running");
    assert_eq!(
        parent["background"],
        json!([{"type":"subagent","sessionId":child_session_id("other")}])
    );
    cancel_child(&mut h, &child).await;
    c.event("main", collab_request("again", 15, None));
    c.event("main", collab_delivered_ok(16, "again", "m"));
    session_update(&mut h, &child, "state_update").await;
    assert_eq!(
        session_update(&mut h, "session", "subagent_update").await["capabilities"],
        json!({"cancel":{}})
    );
    session_update(&mut h, "session", "state_update").await;
    c.reject(&retry, "late");
    cancel_child(&mut h, &child).await;
    let again = c.call("session.collaboration.cancel").await;
    assert_eq!(again["params"]["requestEventId"], "again");
    c.ok(&again, json!({"status":"idle"}));
    c.event(
        "main",
        collab_result(17, "again", "m", json!({"status":"completed"})),
    );
    assert_eq!(
        session_update(&mut h, &child, "state_update").await["stopReason"],
        "end_turn"
    );
    h.finish().await;
}

#[tokio::test]
async fn child_cancel_returns_after_catchup_even_when_state_stays_unknown() {
    let (mut h, mut c, child) = cancellable_member().await;
    for instance in ["fixture", "legacy"] {
        c.frames.send(json!(instance)).unwrap();
        if instance == "fixture" {
            assert_eq!(
                session_update(&mut h, &child, "state_update").await["state"],
                "unknown"
            );
        }
        let revoked = session_update(&mut h, "session", "subagent_update").await;
        assert_eq!(revoked["capabilities"], json!({}));
        assert_eq!(c.next_method().await, "reconnected");
        c.answer("session.attach", json!({"sequence":10})).await;
        c.directory("main").await;
        mark_history_end("session");
        cancel_child(&mut h, &child).await;
        c.answer("session.history", page(10, json!([]))).await;
        let updates = h.updates_before_history_end().await;
        assert!(
            updates.iter().all(|u| u.get("capabilities").is_none()),
            "{updates:?}"
        );
        if instance == "fixture" {
            let offer = session_update(&mut h, "session", "subagent_update").await;
            assert_eq!(offer["sessionId"], child);
            assert_eq!(offer["capabilities"], json!({"cancel":{}}));
            cancel_child(&mut h, &child).await;
            let cancel = c.call("session.collaboration.cancel").await;
            assert_eq!(cancel["params"]["requestEventId"], "r");
            c.ok(&cancel, json!({"status":"cancelled"}));
        }
    }
    c.event(
        "main",
        collab_result(11, "r", "m", json!({"status":"completed"})),
    );
    assert_eq!(
        session_update(&mut h, &child, "state_update").await["stopReason"],
        "end_turn"
    );
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, "session", "state_update").await;
    c.event("main", collab_request("later", 12, None));
    c.event("main", collab_delivered_ok(13, "later", "m"));
    session_update(&mut h, &child, "state_update").await;
    assert!(
        session_update(&mut h, "session", "subagent_update")
            .await
            .get("capabilities")
            .is_none()
    );
    session_update(&mut h, "session", "state_update").await;
    cancel_child(&mut h, &child).await;
    h.barrier(&mut c, 4).await;
    h.finish().await;
}

#[tokio::test]
async fn child_cancel_requires_a_unique_open_delivery_and_uses_its_own_branch() {
    let (mut h, mut c) = initialized_with(Daemon::Subagents(true)).await;
    h.request(2, "session/resume", replay()).await;
    c.answer("session.attach", json!({"sequence":11})).await;
    let tree = tree_with_default(11, 8, "main");
    c.answer("session.branches", tree.clone()).await;
    c.answer(
        "session.history",
        page(
            11,
            json!([
                collab_request("old", 9, None),
                collab_delivered_ok(10, "old", "history")
            ]),
        ),
    )
    .await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId":"main","through":11,
        "requests":[pending_delegation("a",8,None,Some("ambiguous"))]}),
    )
    .await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId":"other","through":8,
        "requests":[pending_delegation("b",8,None,Some("ambiguous")),
                    pending_delegation("target",7,None,Some("m"))]}),
    )
    .await;
    c.answer("session.branches", tree).await;
    let frames = resume_updates(&mut h, 2).await;
    let child = child_session_id("m");
    let offers: Vec<_> = frames
        .iter()
        .filter(|f| f["update"]["capabilities"]["cancel"].is_object())
        .collect();
    assert_eq!(offers.len(), 1, "{frames:?}");
    assert_eq!(offers[0]["update"]["sessionId"], child);
    for member in ["history", "ambiguous", "m"] {
        cancel_child(&mut h, &child_session_id(member)).await;
    }
    let cancel = c.call("session.collaboration.cancel").await;
    assert_eq!(
        cancel["params"],
        json!({"sessionId":"session","branchId":"other",
        "memberSessionId":"m","requestEventId":"target"})
    );
    c.ok(&cancel, json!({"status":"idle"}));
    h.barrier(&mut c, 3).await;
    h.finish().await;
}

#[tokio::test]
async fn child_cancel_ignores_archive_in_progress_and_works_after_rejection() {
    let (mut h, mut c) = initialized_with(Daemon::Archive(ArchiveServer::Current)).await;
    resume_for_archive(&mut h, &mut c, 2).await;
    start_running_member(&mut h, &c).await;
    let child = child_session_id("m");
    h.request(3, "session/archive", json!({"sessionId":"session"}))
        .await;
    let clients = c.call("session.summaries").await;
    cancel_child(&mut h, &child).await;
    h.request(4, "session/list", json!({})).await;
    c.answer("session.summaries", json!([])).await;
    assert!(h.answer(4).await["result"].is_object());
    c.ok(
        &clients,
        json!([{"sessionId":"session","attachedClients":1}]),
    );
    let branches = c.call("session.branches").await;
    cancel_child(&mut h, &child).await;
    h.request(5, "session/list", json!({})).await;
    c.answer("session.summaries", json!([])).await;
    assert!(h.answer(5).await["result"].is_object());
    c.reject(&branches, "busy");
    assert_eq!(h.answer(3).await["error"]["code"], -32001);
    cancel_child(&mut h, &child).await;
    let cancel = c.call("session.collaboration.cancel").await;
    assert_eq!(cancel["params"]["requestEventId"], "r");
    c.ok(&cancel, json!({"status":"cancelled"}));
    h.finish().await;
}

#[tokio::test]
async fn child_cancel_failure_does_not_follow_a_shared_session_through_close_and_reopen() {
    let (mut h, mut c, child) = cancellable_member().await;
    cancel_child(&mut h, &child).await;
    let first = c.call("session.collaboration.cancel").await;
    h.request(3, "session/close", json!({"sessionId":"session"}))
        .await;
    c.directory("main").await;
    cancel_child(&mut h, &child).await;
    c.clients(2).await;
    assert_eq!(c.next_method().await, "session.detach");
    assert_eq!(h.answer(3).await["result"], json!({}));
    let read = begin(&mut h, &mut c, 4).await;
    replay_cancellable_member(&mut c, &read).await;
    resume_updates(&mut h, 4).await;
    c.reject(&first, "old");
    cancel_child(&mut h, &child).await;
    let second = c.call("session.collaboration.cancel").await;
    assert_eq!(second["params"], first["params"]);
    c.reject(&second, "current");
    assert_eq!(
        session_update(&mut h, &child, "notice").await["severity"],
        "warning"
    );
    no_more_updates(&mut h, &mut c).await;
    h.finish().await;
}

async fn cancellable_member() -> (Harness, Controls, String) {
    let (mut h, mut c) = initialized_with(Daemon::Subagents(true)).await;
    open_subagents_session(&mut h, &mut c).await;
    start_running_member(&mut h, &c).await;
    (h, c, child_session_id("m"))
}

fn pending_member() -> Value {
    json!({"branchId":"main","through":10,
        "requests":[pending_delegation("r",9,None,Some("m"))]})
}

async fn replay_cancellable_member(c: &mut Controls, read: &Value) {
    c.ok(
        read,
        page(
            10,
            json!([
                collab_request("r", 9, None),
                collab_delivered_ok(10, "r", "m")
            ]),
        ),
    );
    c.answer("session.collaboration.pending", pending_member())
        .await;
    c.directory("main").await;
}

async fn no_more_updates(h: &mut Harness, c: &mut Controls) {
    h.request(5, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    assert_eq!(h.frame().await["id"], 5);
}

#[tokio::test]
async fn child_cancel_does_not_query_without_open_deliveries() {
    let (mut h, mut c) = initialized_with(Daemon::Subagents(true)).await;
    open_subagents_session(&mut h, &mut c).await;
    let read = reconnect_read(&mut c, "fixture", 9).await;
    c.event("main", turn("t", 10, Some("done")));
    c.ok(&read, page(9, json!([turn("t", 9, None)])));
    tokio::select! {
        call=c.native.recv()=>panic!("unexpected call {call:?}"),
        _=h.state("running")=>{}
    }
    h.state("idle").await;
    no_more_updates(&mut h, &mut c).await;
    h.finish().await;
}

#[tokio::test]
async fn child_cancel_survives_resume_immediately_after_reconnection() {
    let (mut h, mut c, child) = cancellable_member().await;
    let read = reconnect_read(&mut c, "fixture", 10).await;
    mark_history_end("session");
    c.ok(&read, page(10, json!([])));
    h.updates_before_history_end().await;
    h.request(
        3,
        "session/resume",
        json!({"sessionId":"session","cwd":"/tmp"}),
    )
    .await;
    c.answer("session.attach", json!({"sequence":10})).await;
    c.directory("main").await;
    let updates = resume_updates(&mut h, 3).await;
    assert!(
        updates.iter().any(|f| f["update"]["sessionId"] == child
            && f["update"]["capabilities"]["cancel"].is_object()),
        "{updates:?}"
    );
    cancel_child(&mut h, &child).await;
    let cancel = c.call("session.collaboration.cancel").await;
    assert_eq!(cancel["params"]["requestEventId"], "r");
    c.ok(&cancel, json!({"status":"cancelled"}));
    h.finish().await;
}

async fn reconnect_other(c: &mut Controls, completed: bool) {
    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    c.answer("session.attach", json!({"sequence":10})).await;
    let tree = tree_with_default(10, 8, "other");
    c.answer("session.branches", tree.clone()).await;
    switch_other(c, tree, completed).await;
}

async fn switch_other(c: &mut Controls, tree: Value, completed: bool) {
    c.answer(
        "session.turn.get",
        json!({"branchId":"other","through":8,"turn":null}),
    )
    .await;
    c.answer("session.history", page(8, json!([]))).await;
    let read = c.call("session.collaboration.pending").await;
    assert_eq!(read["params"]["branchId"], "other");
    let mut requests = Vec::new();
    if completed {
        c.event(
            "other",
            collab_result(9, "b", "worker", json!({"status":"completed"})),
        );
        requests.push(pending_delegation("b", 8, None, Some("worker")));
    }
    c.ok(
        &read,
        json!({"branchId":"other","through":8,"requests":requests}),
    );
    c.answer("session.branches", tree).await;
}

async fn until_reload(h: &mut Harness) {
    loop {
        let f = h.frame().await;
        let update = &f["params"]["update"];
        assert!(!update["capabilities"]["cancel"].is_object(), "{f}");
        if update["sessionUpdate"] == "notice" {
            check_reload_warning(update);
            break;
        }
    }
}

#[tokio::test]
async fn child_cancel_waits_for_the_new_default_after_failed_removal() {
    for (method, native) in [
        ("session/close", "session.branches"),
        ("session/delete", "session.delete"),
    ] {
        let (mut h, mut c, child) = cancellable_member().await;
        c.frames.send(json!("fixture")).unwrap();
        assert_eq!(c.next_method().await, "reconnected");
        c.answer("session.attach", json!({"sequence":12})).await;
        let tree = tree_with_default(12, 8, "other");
        c.answer("session.branches", tree.clone()).await;
        let turn = c.call("session.turn.get").await;
        h.request(3, method, json!({"sessionId":"session"})).await;
        h.barrier(&mut c, 4).await;
        c.ok(&turn, json!({"branchId":"other","through":8,"turn":null}));
        c.answer("session.history", page(8, json!([]))).await;
        c.answer(
            "session.collaboration.pending",
            json!({"branchId":"other","through":8,"requests":[]}),
        )
        .await;
        c.answer("session.branches", tree.clone()).await;
        let removal = c.call(native).await;
        c.reject(&removal, "busy");
        loop {
            let f = h.frame().await;
            if f["id"] == 3 {
                assert!(f["error"].is_object(), "{f}");
                break;
            }
            assert!(
                !f["params"]["update"]["capabilities"]["cancel"].is_object(),
                "{method}: {f}"
            );
        }
        c.answer("session.branches", tree.clone()).await;
        switch_other(&mut c, tree, false).await;
        until_reload(&mut h).await;
        cancel_child(&mut h, &child).await;
        no_more_updates(&mut h, &mut c).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn child_cancel_drops_a_queued_warning_when_replay_confirms_closure() {
    let (mut h, mut c, child) = cancellable_member().await;
    cancel_child(&mut h, &child).await;
    let cancel = c.call("session.collaboration.cancel").await;
    let read = begin(&mut h, &mut c, 3).await;
    c.reject(&cancel, "unavailable");
    no_more_updates(&mut h, &mut c).await;
    c.reject(&read, "session_closed");
    assert_eq!(h.answer(3).await["error"]["code"], -32002);
    h.request(4, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    let updates = resume_updates(&mut h, 4).await;
    assert!(
        updates
            .iter()
            .all(|f| f["sessionId"] != child || f["update"]["sessionUpdate"] != "notice"),
        "{updates:?}"
    );
    h.finish().await;
}

#[tokio::test]
async fn child_cancel_stays_available_across_an_online_switch() {
    let (mut h, mut c, child) = cancellable_member().await;
    c.event("main", changed("other", 11));
    switch_other(&mut c, cross_branch_tree(11, 8), false).await;
    reload_warning(&mut h).await;
    cancel_child(&mut h, &child).await;
    let cancel = c.call("session.collaboration.cancel").await;
    assert_eq!(cancel["params"]["branchId"], "main");
    assert_eq!(cancel["params"]["requestEventId"], "r");
    c.ok(&cancel, json!({"status":"cancelled"}));
    h.finish().await;
}

#[tokio::test]
async fn child_cancel_old_branch_waits_for_reload_after_offline_default_change() {
    let (mut h, mut c, child) = cancellable_member().await;
    reconnect_other(&mut c, false).await;
    until_reload(&mut h).await;
    cancel_child(&mut h, &child).await;
    no_more_updates(&mut h, &mut c).await;
    let tree = resume_to_other_branch(
        &mut h,
        &mut c,
        true,
        json!([]),
        json!([pending_delegation("r", 9, None, Some("m"))]),
    )
    .await;
    c.ok(&tree, cross_branch_tree(11, 8));
    let frames = resume_updates(&mut h, 3).await;
    assert!(
        frames.iter().any(|f| f["update"]["sessionId"] == child
            && f["update"]["capabilities"]["cancel"].is_object()),
        "{frames:?}"
    );
    cancel_child(&mut h, &child).await;
    let cancel = c.call("session.collaboration.cancel").await;
    assert_eq!(cancel["params"]["branchId"], "main");
    assert_eq!(cancel["params"]["requestEventId"], "r");
    c.ok(&cancel, json!({"status":"cancelled"}));
    h.finish().await;
}

async fn open_branches(c: &mut Controls, h: &mut Harness, count: usize) {
    let mut tree = tree_with_default(10, 8, "main");
    for i in 2..count {
        tree["branches"].as_array_mut().unwrap().push(json!({
            "branchId":format!("branch-{i}"), "head":8,"parentBranchId":"main","branchPoint":5,
            "state":"open"
        }));
    }
    h.request(2, "session/resume", replay()).await;
    c.answer("session.attach", json!({"sequence":10})).await;
    c.answer("session.branches", tree.clone()).await;
    c.answer("session.history", page(10, json!([]))).await;
    c.answer("session.collaboration.pending", pending_member())
        .await;
    for i in 1..count {
        let read = c.call("session.collaboration.pending").await;
        let request = if i == 1 {
            pending_delegation("b", 8, None, Some("worker"))
        } else {
            pending_delegation(&format!("req-{i}"), 8, None, Some(&format!("worker-{i}")))
        };
        c.ok(
            &read,
            json!({"branchId":read["params"]["branchId"],"through":8,"requests":[request]}),
        );
    }
    c.answer("session.branches", tree).await;
    let updates = resume_updates(h, 2).await;
    assert_eq!(
        updates
            .iter()
            .filter(|f| f["update"]["capabilities"]["cancel"].is_object())
            .count(),
        count
    );
}

#[tokio::test]
async fn child_cancel_does_not_offer_a_completed_assignment_on_the_new_default() {
    let (mut h, mut c) = initialized_with(Daemon::Subagents(true)).await;
    open_branches(&mut c, &mut h, 2).await;
    reconnect_other(&mut c, true).await;
    until_reload(&mut h).await;
    cancel_child(&mut h, &child_session_id("worker")).await;
    no_more_updates(&mut h, &mut c).await;
    h.finish().await;
}

#[tokio::test]
async fn child_cancel_catchup_does_not_query_any_of_64_branches() {
    let (mut h, mut c) = initialized_with(Daemon::Subagents(true)).await;
    open_branches(&mut c, &mut h, 64).await;
    let read = reconnect_read(&mut c, "fixture", 10).await;
    mark_history_end("session");
    c.ok(&read, page(10, json!([])));
    let updates = h.updates_before_history_end().await;
    assert_eq!(
        updates
            .iter()
            .filter(|u| u["capabilities"] == json!({}))
            .count(),
        64
    );
    tokio::select! {
        call=c.native.recv()=>panic!("unexpected call {call:?}"),
        offer=session_update(&mut h,"session","subagent_update")=>{
            assert_eq!(offer["sessionId"],child_session_id("m"));
            assert_eq!(offer["capabilities"],json!({"cancel":{}}));
        }
    }
    no_more_updates(&mut h, &mut c).await;
    h.finish().await;
}

#[tokio::test]
async fn child_cancel_does_not_offer_a_completion_in_catchup_history() {
    let (mut h, mut c, child) = cancellable_member().await;
    let read = reconnect_read(&mut c, "fixture", 11).await;
    mark_history_end("session");
    c.ok(
        &read,
        page(
            11,
            json!([collab_result(11, "r", "m", json!({"status":"completed"}))]),
        ),
    );
    let updates = h.updates_before_history_end().await;
    assert!(
        updates
            .iter()
            .all(|u| !u["capabilities"]["cancel"].is_object())
    );
    assert!(updates.iter().any(|u| u["stopReason"] == "end_turn"));
    cancel_child(&mut h, &child).await;
    no_more_updates(&mut h, &mut c).await;
    h.finish().await;
}

async fn rejected_cancel_while_closing(method: &str, native: &str) {
    let (mut h, mut c, child) = cancellable_member().await;
    cancel_child(&mut h, &child).await;
    let cancel = c.call("session.collaboration.cancel").await;
    h.request(3, method, json!({"sessionId":"session"})).await;
    let close = c.call(native).await;
    c.reject(&cancel, "unavailable");
    h.request(4, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    let mut frames = resume_updates(&mut h, 4).await;
    c.reject(&close, "busy");
    loop {
        let f = h.frame().await;
        if f["id"] == 3 {
            assert!(f["error"].is_object(), "{f}");
            break;
        }
        assert_eq!(f["method"], "session/update", "{f}");
        frames.push(f["params"].clone());
    }
    let warnings: Vec<_> = frames
        .iter()
        .filter(|f| f["update"]["sessionUpdate"] == "notice")
        .collect();
    assert_eq!(warnings.len(), 1, "{frames:?}");
    assert_eq!(warnings[0]["sessionId"], child);
    assert_eq!(warnings[0]["update"]["severity"], "warning");
    no_more_updates(&mut h, &mut c).await;
    h.finish().await;
}

#[tokio::test]
async fn child_cancel_rejection_survives_failed_close() {
    rejected_cancel_while_closing("session/close", "session.branches").await;
}

#[tokio::test]
async fn child_cancel_rejection_survives_failed_delete() {
    rejected_cancel_while_closing("session/delete", "session.delete").await;
}

async fn cancel_then_disconnect(answered: bool) {
    let (mut h, mut c, child) = cancellable_member().await;
    cancel_child(&mut h, &child).await;
    let cancel = c.call("session.collaboration.cancel").await;
    if answered {
        c.ok(&cancel, json!({"status":"cancelled"}));
    }
    c.event("main", turn("t", 11, None));
    let read = reconnect_read(&mut c, "fixture", 11).await;
    let mut warnings = 0;
    loop {
        let frame = h.frame().await;
        let params = &frame["params"];
        let u = &params["update"];
        if u["sessionUpdate"] == "session_info_update" {
            break;
        }
        if u["sessionUpdate"] == "notice" {
            assert_eq!(params["sessionId"], child);
            assert_eq!(u["severity"], "warning");
            warnings += 1;
        }
    }
    assert_eq!(warnings, usize::from(!answered));
    mark_history_end("session");
    c.ok(&read, page(11, json!([])));
    assert!(
        h.updates_before_history_end()
            .await
            .iter()
            .all(|u| u["sessionUpdate"] != "notice")
    );
    session_update(&mut h, "session", "subagent_update").await;
    no_more_updates(&mut h, &mut c).await;
    h.finish().await;
}

#[tokio::test]
async fn child_cancel_disconnect_warns_once_without_resending() {
    cancel_then_disconnect(false).await;
}

#[tokio::test]
async fn child_cancel_disconnect_after_success_does_not_warn() {
    cancel_then_disconnect(true).await;
}

#[tokio::test]
async fn child_cancel_timeout_warns_once_per_request_and_ignores_late_replies() {
    let (mut h, mut c, child) = cancellable_member().await;
    tokio::time::pause();
    cancel_child(&mut h, &child).await;
    let first = c.call("session.collaboration.cancel").await;
    cancel_child(&mut h, &child).await;
    let second = c.call("session.collaboration.cancel").await;
    tokio::time::advance(Duration::from_secs(30)).await;
    for _ in 0..2 {
        assert_eq!(
            session_update(&mut h, &child, "notice").await["severity"],
            "warning"
        );
    }
    c.reject(&first, "late");
    c.reject(&second, "late");
    no_more_updates(&mut h, &mut c).await;
    h.finish().await;
}

#[tokio::test]
async fn child_cancel_rejection_during_replay_waits_for_child_marker() {
    for completed in [false, true] {
        let (mut h, mut c, child) = cancellable_member().await;
        cancel_child(&mut h, &child).await;
        let cancel = c.call("session.collaboration.cancel").await;
        let read = begin(&mut h, &mut c, 3).await;
        c.reject(&cancel, "unavailable");
        no_more_updates(&mut h, &mut c).await;
        if completed {
            c.event(
                "main",
                collab_result(11, "r", "m", json!({"status":"completed"})),
            );
        }
        replay_cancellable_member(&mut c, &read).await;
        let frames = resume_updates(&mut h, 3).await;
        let child_updates: Vec<_> = frames
            .iter()
            .filter(|f| f["sessionId"] == child)
            .map(|f| &f["update"])
            .collect();
        let marker = child_updates
            .iter()
            .position(|u| u["sessionUpdate"] == "replay_complete")
            .unwrap();
        let warnings: Vec<_> = child_updates
            .iter()
            .enumerate()
            .filter(|(_, u)| u["severity"] == "warning")
            .collect();
        if completed {
            assert!(warnings.is_empty(), "{frames:?}");
            assert!(
                frames
                    .iter()
                    .all(|f| !f["update"]["capabilities"]["cancel"].is_object()),
                "{frames:?}"
            );
            assert!(child_updates.iter().any(|u| u["stopReason"] == "end_turn"));
        } else {
            assert_eq!(warnings.len(), 1);
            assert!(warnings[0].0 > marker);
        }
        h.finish().await;
    }
}
