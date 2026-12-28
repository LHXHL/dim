use super::*;

fn call(id: &str, name: &str) -> Value {
    let input = if name == "ask_user" {
        json!({"questions":[{"question":id,"options":[{"label":"yes"},{"label":"no"}]}]})
    } else {
        json!({})
    };
    json!({"id":id,"name":name,"input":input})
}

fn asked(id: &str, sequence: u64, name: &str) -> Value {
    json!({"id":id,"sequence":sequence,"create_at":1,"type":"step","name":"tool-call",
        "data":{"turn_id":"busy","request_id":id,"calls":[call(id,name)]}})
}

fn answered(id: &str, sequence: u64) -> Value {
    json!({"id":format!("result-{id}"),"sequence":sequence,"create_at":1,"type":"step","name":"tool-result",
        "data":{"turn_id":"busy","request_id":id,"call_event_id":id,
            "results":[{"call_id":id,"result":{"content":"ok"}}]}})
}

async fn questions() -> (Harness, Controls) {
    let (mut h, mut c) = initialized_with(Daemon::Questions).await;
    let page_request = begin(&mut h, &mut c, 2).await;
    c.ok(&page_request, page(8, json!([])));
    c.answer(
        "session.question.pending",
        json!({"branchId":"main","through":8,"batches":[]}),
    )
    .await;
    c.directory("main").await;
    update(&mut h, "replay_complete").await;
    h.state("idle").await;
    assert_eq!(h.frame().await["id"], 2);
    (h, c)
}

async fn snapshot(c: &mut Controls, pending: Option<&str>) -> Value {
    let read = c.call("session.turn.get").await;
    assert_eq!(read["params"]["branchId"], "child");
    c.ok(
        &read,
        json!({"branchId":"child","through":2,"turn":{"sequence":1,"turnId":"busy","ended":false}}),
    );
    let events: Vec<_> = pending
        .map(|id| asked(id, 2, "ask_user"))
        .into_iter()
        .collect();
    c.answer("session.history", page(2, json!(events))).await;
    let q = c.call("session.question.pending").await;
    assert_eq!(q["params"]["through"], 2);
    let batches: Vec<_> = pending
        .map(|id| {
            json!({"eventId":id,"sequence":2,"requestId":id,
        "calls":[call(id,"ask_user")]})
        })
        .into_iter()
        .collect();
    c.ok(
        &q,
        json!({"branchId":"child","through":2,"batches":batches}),
    );
    c.call("session.branches").await
}

async fn finish_switch(h: &mut Harness, c: &mut Controls, verify: &Value, pending: Option<&str>) {
    c.ok(verify, json!({"defaultBranchId":"child","branches":[]}));
    if let Some(id) = pending {
        let tool = update(h, "tool_call_update").await;
        assert_eq!(tool["toolCallId"], json!(["child", id, id]).to_string());
        assert_eq!(tool["name"], "ask_user");
    }
    tokio::select! {
        state=update(h,"state_update")=>assert_eq!(state["state"],"running"),
        call=c.native.recv()=>panic!("unexpected reread {call:?}"),
    }
}

async fn interaction(h: &mut Harness, tool_status: Option<&str>) -> Value {
    let first = tokio::time::timeout(Duration::from_secs(3), h.frame())
        .await
        .unwrap();
    let Some(status) = tool_status else {
        return first;
    };
    let second = h.frame().await;
    let (tool, interaction) = if first["method"] == "session/update" {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(
        tool["params"]["update"]["sessionUpdate"],
        "tool_call_update"
    );
    assert_eq!(tool["params"]["update"]["status"], status);
    interaction
}

async fn popup(h: &mut Harness, id: &str, tool_status: Option<&str>) -> Value {
    let f = interaction(h, tool_status).await;
    assert_eq!(f["method"], "elicitation/create", "{f}");
    assert_eq!(
        f["params"]["requestedSchema"]["properties"]["q0"]["title"],
        id
    );
    f["id"].clone()
}

async fn dismissed(h: &mut Harness, id: Value, tool_status: Option<&str>) {
    let f = interaction(h, tool_status).await;
    assert_eq!(f["method"], "$/cancel_request", "{f}");
    assert_eq!(f["params"]["requestId"], id);
}

async fn no_popup(mut h: Harness, mut c: Controls) {
    h.request(6, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    let reply = h.frame().await;
    assert_eq!(reply["id"], 6, "{reply}");
    h.shutdown().await;
    assert!(h.read_until_close().await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn ordinary_tool_traffic_does_not_delay_switch_cancel_or_prompt() {
    let (mut h, mut c) = open(false).await;
    c.event("main", changed("child", 9));
    let read = c.call("session.turn.get").await;
    assert_eq!(read["params"]["branchId"], "child");
    h.cancel().await;
    h.request(4, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    assert_eq!(h.frame().await["id"], 4);
    c.ok(
        &read,
        json!({"branchId":"child","through":1,
        "turn":{"sequence":1,"turnId":"busy","ended":false}}),
    );
    let verify = c.call("session.branches").await;
    for i in 0..10 {
        let id = format!("call-{i}");
        c.event("child", asked(&id, 2 + i * 2, "read"));
        c.event("child", answered(&id, 3 + i * 2));
    }
    c.frames
        .send(json!({"jsonrpc":"2.0","method":"session.notice","params":{
            "sessionId":"session","source":"SessionStore","kind":"title",
            "data":{"titleRevision":1,"title":"barrier"}
        }}))
        .unwrap();
    assert_eq!(
        update(&mut h, "session_info_update").await["title"],
        "barrier"
    );
    c.ok(&verify, json!({"defaultBranchId":"child","branches":[]}));
    assert_eq!(update(&mut h, "state_update").await["state"], "running");
    for i in 0..10 {
        let call = update(&mut h, "tool_call_update").await;
        let result = update(&mut h, "tool_call_update").await;
        let id = format!("call-{i}");
        assert_eq!(call["toolCallId"], json!(["child", id, id]).to_string());
        assert_eq!(call["name"], "read");
        assert_eq!(result["toolCallId"], call["toolCallId"]);
        assert_eq!(result["status"], "completed");
    }
    h.barrier(&mut c, 5).await;
    h.cancel().await;
    h.unkeyed(3, "queued").await;
    let stop = c.call("session.stop").await;
    assert_eq!(stop["params"]["branchId"], "child");
    c.ok(&stop, json!({}));
    c.event("child", turn("busy", 22, Some("cancelled")));
    assert_eq!(
        update(&mut h, "state_update").await["stopReason"],
        "cancelled"
    );
    let submit = c.call("session.submit").await;
    assert_eq!(submit["params"]["branchId"], "child");
    let queued = input(&submit, "queued", 23);
    c.event("child", queued.clone());
    c.event("child", terminal("queued", 24, "applied"));
    c.ok(&submit, inserted(&submit, queued));
    assert_eq!(h.answer(3).await["result"]["messageId"], "queued");
    h.finish().await;
}

#[tokio::test]
async fn answered_during_switch_is_not_reopened_by_an_older_snapshot() {
    let (mut h, mut c) = questions().await;
    c.event("main", changed("child", 9));
    let verify = snapshot(&mut c, Some("live")).await;
    c.event("child", asked("live", 2, "ask_user"));
    let id = popup(&mut h, "live", None).await;
    c.event("child", answered("live", 3));
    dismissed(&mut h, id, None).await;
    finish_switch(&mut h, &mut c, &verify, Some("live")).await;
    assert_eq!(
        update(&mut h, "tool_call_update").await["status"],
        "completed"
    );
    no_popup(h, c).await;
}

#[tokio::test]
async fn switching_to_a_pending_question_opens_it_once() {
    let (mut h, mut c) = questions().await;
    c.event("main", changed("child", 9));
    let verify = snapshot(&mut c, Some("pending")).await;
    finish_switch(&mut h, &mut c, &verify, Some("pending")).await;
    let id = popup(&mut h, "pending", None).await;
    c.event("child", asked("pending", 2, "ask_user"));
    c.event("child", answered("pending", 3));
    dismissed(&mut h, id, Some("completed")).await;
    no_popup(h, c).await;
}

#[tokio::test]
async fn another_branch_can_dismiss_its_question_after_a_switch() {
    let (mut h, mut c) = questions().await;
    c.event("member", asked("member", 1, "ask_user"));
    let id = popup(&mut h, "member", None).await;
    c.event("main", changed("child", 9));
    let verify = snapshot(&mut c, None).await;
    finish_switch(&mut h, &mut c, &verify, None).await;
    c.event("member", answered("member", 2));
    dismissed(&mut h, id, None).await;
    no_popup(h, c).await;
}

#[tokio::test]
async fn offline_answer_is_not_reopened_when_the_default_moves() {
    let (mut h, mut c) = questions().await;
    c.event("main", asked("old", 9, "ask_user"));
    let id = popup(&mut h, "old", Some("pending")).await;
    c.frames.send(json!("fixture")).unwrap();
    dismissed(&mut h, id, None).await;
    c.answer("session.attach", json!({"sequence":11})).await;
    c.directory("child").await;
    update(&mut h, "session_info_update").await;
    let verify = snapshot(&mut c, None).await;
    finish_switch(&mut h, &mut c, &verify, None).await;
    no_popup(h, c).await;
}

#[tokio::test]
async fn an_answer_already_in_the_resume_snapshot_closes_the_live_question() {
    let (mut h, mut c) = questions().await;
    c.event("main", asked("live", 9, "ask_user"));
    let id = popup(&mut h, "live", Some("pending")).await;
    let first = begin(&mut h, &mut c, 3).await;
    let answer = answered("live", 10);
    c.event("main", answer.clone());
    c.ok(
        &first,
        page(10, json!([asked("live", 9, "ask_user"), answer])),
    );
    c.answer(
        "session.question.pending",
        json!({"branchId":"main","through":10,"batches":[]}),
    )
    .await;
    c.directory("main").await;
    let replayed = update(&mut h, "tool_call_update").await;
    assert_eq!(replayed["name"], "ask_user");
    assert_eq!(replayed["status"], "completed");
    update(&mut h, "replay_complete").await;
    update(&mut h, "state_update").await;
    assert_eq!(h.frame().await["id"], 3);
    dismissed(&mut h, id, None).await;
    no_popup(h, c).await;
}
