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
