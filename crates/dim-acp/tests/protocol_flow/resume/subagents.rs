use super::*;

fn child_session_id(member: &str) -> String {
    json!(["subagent", "session", member]).to_string()
}

fn collab_request(id: &str, seq: u64, title: Option<&str>) -> Value {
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
        "create_at": 1,
        "type": "collaboration",
        "name": "request",
        "data": data
    })
}

fn collab_delivered_ok(seq: u64, op_event_id: &str, member: &str) -> Value {
    json!({
        "id": format!("del-{seq}"),
        "sequence": seq,
        "create_at": 1,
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
        "create_at": 1,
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
        "create_at": 1,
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
