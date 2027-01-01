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

fn open_branches(default: &str, main: u64, child: u64) -> Value {
    json!({"defaultBranchId":default,"branches":[
        {"branchId":"main","state":"open","head":main},
        {"branchId":"child","state":"open","head":child}]})
}

async fn pending_on(c: &mut Controls, branch: &str, through: u64, question: Option<(&str, u64)>) {
    let pending = c.call("session.question.pending").await;
    assert_eq!(pending["params"]["branchId"], branch);
    assert!(pending["params"].get("through").is_none());
    let batches: Vec<_> = question
        .map(|(id, sequence)| {
            json!({
                "eventId":id,"sequence":sequence,"requestId":id,"calls":[call(id,"ask_user")]
            })
        })
        .into_iter()
        .collect();
    c.ok(
        &pending,
        json!({"branchId":branch,"through":through,"batches":batches}),
    );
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

async fn finish_switch(
    h: &mut Harness,
    c: &mut Controls,
    verify: &Value,
    expected: &str,
    pending: Option<&str>,
) {
    c.ok(verify, json!({"defaultBranchId":"child","branches":[]}));
    if let Some(id) = pending {
        let tool = update(h, "tool_call_update").await;
        assert_eq!(tool["toolCallId"], json!(["child", id, id]).to_string());
        assert_eq!(tool["name"], "ask_user");
    }
    tokio::select! {
        state=update(h,"state_update")=>assert_eq!(state["state"],expected),
        call=c.native.recv()=>panic!("unexpected reread {call:?}"),
    }
}

async fn tool(h: &mut Harness, branch: &str, id: &str, status: &str) {
    let u = update(h, "tool_call_update").await;
    assert_eq!(u["toolCallId"], json!([branch, id, id]).to_string());
    assert_eq!(u["status"], status);
}

async fn popup(h: &mut Harness, branch: &str, id: &str) -> Value {
    let f = tokio::time::timeout(Duration::from_secs(3), h.frame())
        .await
        .unwrap();
    assert_eq!(f["method"], "elicitation/create", "{f}");
    assert_eq!(
        f["params"]["toolCallId"],
        json!([branch, id, id]).to_string()
    );
    assert_eq!(
        f["params"]["requestedSchema"]["properties"]["q0"]["title"],
        id
    );
    f["id"].clone()
}

async fn dismissed(h: &mut Harness, id: Value) {
    let f = tokio::time::timeout(Duration::from_secs(3), h.frame())
        .await
        .unwrap();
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
async fn resume_without_replay_ignores_tools_and_questions_in_the_last_ended_turn() {
    let (mut h, mut c) = initialized_with(Daemon::Questions).await;
    h.request(
        2,
        "session/resume",
        json!({"sessionId":"session","cwd":"/tmp"}),
    )
    .await;
    c.answer("session.attach", json!({"sequence":8})).await;
    c.directory("main").await;
    let read = c.call("session.turn.get").await;
    c.ok(
        &read,
        json!({"branchId":"main","through":8,
        "turn":{"sequence":8,"turnId":"busy","ended":true}}),
    );
    let scan = c.latest_turn_scan(&read, 8).await;
    c.ok(
        &scan,
        page(
            8,
            json!([
                asked("tool", 6, "confirm"),
                asked("question", 7, "ask_user"),
                turn("busy", 8, Some("cancelled"))
            ]),
        ),
    );
    c.answer(
        "session.question.pending",
        json!({"branchId":"main","through":8,"batches":[]}),
    )
    .await;
    c.directory("main").await;
    assert_eq!(update(&mut h, "state_update").await["state"], "idle");
    let reply = h.frame().await;
    assert_eq!(reply["id"], 2, "{reply}");
    assert!(reply["result"].is_object());
    h.request(3, "session/close", json!({"sessionId":"session"}))
        .await;
    c.close_alone().await;
    let closed = h.frame().await;
    assert_eq!(closed["id"], 3, "{closed}");
    assert!(closed["result"].is_object());
    no_popup(h, c).await;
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
    h.changed(3).await;
    c.ok(&stop, json!({}));
    c.event("child", turn("busy", 22, Some("cancelled")));
    assert_eq!(
        update(&mut h, "state_update").await["stopReason"],
        "cancelled"
    );
    h.reload(&mut c, "child", 22).await;
    h.unkeyed(3, "queued").await;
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
    let id = popup(&mut h, "child", "live").await;
    c.event("child", answered("live", 3));
    dismissed(&mut h, id).await;
    finish_switch(&mut h, &mut c, &verify, "running", Some("live")).await;
    tool(&mut h, "child", "live", "completed").await;
    reload_warning(&mut h).await;
    no_popup(h, c).await;
}

#[tokio::test]
async fn switching_to_a_pending_question_opens_it_once() {
    let (mut h, mut c) = questions().await;
    c.event("main", changed("child", 9));
    let verify = snapshot(&mut c, Some("pending")).await;
    finish_switch(&mut h, &mut c, &verify, "requires_action", Some("pending")).await;
    reload_warning(&mut h).await;
    let id = popup(&mut h, "child", "pending").await;
    c.event("child", asked("pending", 2, "ask_user"));
    c.event("child", answered("pending", 3));
    dismissed(&mut h, id).await;
    h.state("running").await;
    tool(&mut h, "child", "pending", "completed").await;
    no_popup(h, c).await;
}

#[tokio::test]
async fn another_branch_can_dismiss_its_question_after_a_switch() {
    let (mut h, mut c) = questions().await;
    c.event("member", asked("member", 1, "ask_user"));
    let id = popup(&mut h, "member", "member").await;
    c.event("main", changed("child", 9));
    let verify = snapshot(&mut c, None).await;
    finish_switch(&mut h, &mut c, &verify, "running", None).await;
    reload_warning(&mut h).await;
    c.event("member", answered("member", 2));
    dismissed(&mut h, id).await;
    no_popup(h, c).await;
}

#[tokio::test]
async fn offline_answer_is_not_reopened_when_the_default_moves() {
    let (mut h, mut c) = questions().await;
    c.event("main", asked("old", 9, "ask_user"));
    tool(&mut h, "main", "old", "pending").await;
    let id = popup(&mut h, "main", "old").await;
    c.frames.send(json!("fixture")).unwrap();
    dismissed(&mut h, id).await;
    c.answer("session.attach", json!({"sequence":11})).await;
    c.directory("child").await;
    pending_on(&mut c, "child", 2, None).await;
    update(&mut h, "session_info_update").await;
    let verify = snapshot(&mut c, None).await;
    finish_switch(&mut h, &mut c, &verify, "running", None).await;
    reload_warning(&mut h).await;
    no_popup(h, c).await;
}

#[tokio::test]
async fn an_answer_already_in_the_resume_snapshot_closes_the_live_question() {
    let (mut h, mut c) = questions().await;
    c.event("main", asked("live", 9, "ask_user"));
    tool(&mut h, "main", "live", "pending").await;
    let id = popup(&mut h, "main", "live").await;
    let first = begin(&mut h, &mut c, 3).await;
    let answer = answered("live", 10);
    c.event("main", answer.clone());
    dismissed(&mut h, id).await;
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
    no_popup(h, c).await;
}

#[tokio::test]
async fn resume_reads_questions_on_other_open_branches_without_blocking_the_default() {
    let (mut h, mut c) = initialized_with(Daemon::Questions).await;
    h.request(2, "session/resume", replay()).await;
    c.answer("session.attach", json!({"sequence":8})).await;
    let tree = json!({"defaultBranchId":"main","branches":[
        {"branchId":"main","state":"open","head":8},
        {"branchId":"member","state":"open","head":3},
        {"branchId":"old","state":"ended","head":5}]});
    c.answer("session.branches", tree.clone()).await;
    c.answer("session.history", page(8, json!([]))).await;
    c.answer(
        "session.question.pending",
        json!({"branchId":"main","through":8,"batches":[]}),
    )
    .await;
    let q = c.call("session.question.pending").await;
    assert_eq!(q["params"]["branchId"], "member");
    assert!(q["params"].get("through").is_none());
    c.ok(&q,json!({"branchId":"member","through":3,"batches":[
        {"eventId":"pending","sequence":2,"requestId":"pending","calls":[call("pending","ask_user")]}]}));
    c.answer("session.branches", tree).await;
    update(&mut h, "replay_complete").await;
    assert_eq!(update(&mut h, "state_update").await["state"], "idle");
    assert_eq!(h.frame().await["id"], 2);
    let id = popup(&mut h, "member", "pending").await;
    c.event("member", answered("pending", 4));
    dismissed(&mut h, id).await;
    no_popup(h, c).await;
}

#[tokio::test]
async fn switching_with_a_live_tool_keeps_the_new_branch_running_until_it_finishes() {
    let (mut h, mut c) = questions().await;
    c.event("main", changed("child", 9));
    let verify = snapshot(&mut c, Some("pending")).await;
    c.event("child", asked("read", 3, "read"));
    finish_switch(&mut h, &mut c, &verify, "running", Some("pending")).await;
    tool(&mut h, "child", "read", "pending").await;
    reload_warning(&mut h).await;
    let id = popup(&mut h, "child", "pending").await;
    c.event("child", answered("read", 4));
    h.state("requires_action").await;
    tool(&mut h, "child", "read", "completed").await;
    c.event("child", answered("pending", 5));
    dismissed(&mut h, id).await;
    h.state("running").await;
    tool(&mut h, "child", "pending", "completed").await;
    no_popup(h, c).await;
}

#[tokio::test]
async fn a_new_question_waits_for_the_replay_marker_or_error_on_a_live_session() {
    for fail in [false, true] {
        let (mut h, mut c) = questions().await;
        let start = turn("busy", 9, None);
        c.event("main", start.clone());
        h.state("running").await;
        let read = begin(&mut h, &mut c, 3).await;
        let question = asked("live", 10, "ask_user");
        c.event("main", question.clone());
        if fail {
            c.reject(&read, "failed");
            let error = h.frame().await;
            assert_eq!(error["id"], 3);
            assert_eq!(error["error"]["code"], -32001);
            tool(&mut h, "main", "live", "pending").await;
        } else {
            c.ok(&read, page(10, json!([start, question])));
            c.answer(
                "session.question.pending",
                json!({"branchId":"main","through":10,
                "batches":[{"eventId":"live","sequence":10,"requestId":"live",
                "calls":[call("live","ask_user")]}]}),
            )
            .await;
            c.directory("main").await;
            tool(&mut h, "main", "live", "pending").await;
            update(&mut h, "replay_complete").await;
        }
        h.state("requires_action").await;
        if !fail {
            assert_eq!(h.frame().await["id"], 3);
        }
        let id = popup(&mut h, "main", "live").await;
        c.event("main", answered("live", 11));
        dismissed(&mut h, id).await;
        h.state("running").await;
        tool(&mut h, "main", "live", "completed").await;
        no_popup(h, c).await;
    }
}

#[tokio::test]
async fn reconnect_across_turns_keeps_the_new_question_until_it_is_answered() {
    for instance in ["fixture", "replacement"] {
        let (mut h, mut c) = questions().await;
        c.event("main", turn("previous", 9, None));
        h.state("running").await;
        let read = reconnect_read(&mut c, instance, 12).await;
        assert_eq!(read["params"]["after"], 9);
        c.ok(
            &read,
            json!({"through":12,"nextAfter":10,"done":false,
            "events":[turn("previous",10,Some("done"))]}),
        );
        let next = c.call("session.history").await;
        assert_eq!(next["params"]["after"], 10);
        assert_eq!(next["params"]["through"], 12);
        c.ok(
            &next,
            page(
                12,
                json!([turn("busy", 11, None), asked("new", 12, "ask_user")]),
            ),
        );
        h.state("idle").await;
        h.state("running").await;
        tool(&mut h, "main", "new", "pending").await;
        h.state("requires_action").await;
        let id = popup(&mut h, "main", "new").await;
        send(
            &mut h.writer,
            json!({"jsonrpc":"2.0","id":id,"result":{
            "action":"accept","content":{"q0":"yes"}}}),
        )
        .await;
        let answer = c.call("session.question.respond").await;
        assert_eq!(
            answer["params"],
            json!({"sessionId":"session","branchId":"main",
            "requestId":"new","callId":"new","answers":[{"questionId":"1","selected":["yes"]}]})
        );
        c.ok(&answer, json!({}));
        c.event("main", answered("new", 13));
        h.state("running").await;
        tool(&mut h, "main", "new", "completed").await;
        no_popup(h, c).await;
    }
}

#[tokio::test]
async fn reconnect_to_a_new_default_keeps_questions_newer_than_a_buffered_turn_end() {
    let (mut h, mut c) = questions().await;
    c.frames.send(json!("replacement")).unwrap();
    c.answer("session.attach", json!({"sequence":12})).await;
    c.directory("child").await;
    pending_on(&mut c, "child", 9, None).await;
    update(&mut h, "session_info_update").await;
    let read = c.call("session.turn.get").await;
    assert_eq!(read["params"]["branchId"], "child");
    c.event("child", turn("previous", 10, Some("done")));
    c.ok(
        &read,
        json!({"branchId":"child","through":12,
        "turn":{"sequence":11,"turnId":"busy","ended":false}}),
    );
    c.answer(
        "session.history",
        page(12, json!([asked("new", 12, "ask_user")])),
    )
    .await;
    let pending = c.call("session.question.pending").await;
    assert_eq!(pending["params"]["through"], 12);
    c.ok(
        &pending,
        json!({"branchId":"child","through":12,"batches":[
        {"eventId":"new","sequence":12,"requestId":"new","calls":[call("new","ask_user")]}]}),
    );
    let verify = c.call("session.branches").await;
    finish_switch(&mut h, &mut c, &verify, "requires_action", Some("new")).await;
    reload_warning(&mut h).await;
    let id = popup(&mut h, "child", "new").await;
    c.event("child", turn("busy", 13, Some("cancelled")));
    dismissed(&mut h, id).await;
    tool(&mut h, "child", "new", "cancelled").await;
    h.state("idle").await;
    no_popup(h, c).await;
}

#[tokio::test]
async fn reconnect_keeps_an_open_question_on_the_previous_default_branch() {
    let (mut h, mut c) = questions().await;
    c.event("main", turn("busy", 9, None));
    h.state("running").await;
    c.event("main", asked("still-open", 10, "ask_user"));
    h.state("requires_action").await;
    tool(&mut h, "main", "still-open", "pending").await;
    let original = popup(&mut h, "main", "still-open").await;
    c.frames.send(json!("fixture")).unwrap();
    dismissed(&mut h, original.clone()).await;
    c.answer("session.attach", json!({"sequence":11})).await;
    let tree = open_branches("child", 11, 2);
    c.answer("session.branches", tree.clone()).await;
    pending_on(&mut c, "main", 11, Some(("still-open", 10))).await;
    pending_on(&mut c, "child", 2, None).await;
    update(&mut h, "session_info_update").await;
    let verify = snapshot(&mut c, None).await;
    c.ok(&verify, tree);
    h.state("idle").await;
    h.state("running").await;
    reload_warning(&mut h).await;
    let id = popup(&mut h, "main", "still-open").await;
    assert_ne!(original, id);
    send(
        &mut h.writer,
        json!({"jsonrpc":"2.0","id":id,"result":{"action":"accept","content":{"q0":"yes"}}}),
    )
    .await;
    let answer = c.call("session.question.respond").await;
    assert_eq!(answer["params"]["branchId"], "main");
    c.ok(&answer, json!({}));
    h.finish().await;
}

#[tokio::test]
async fn reconnect_replaces_other_branch_questions_with_the_pending_pages() {
    let (mut h, mut c) = questions().await;
    c.event("child", turn("busy", 1, None));
    c.event("child", asked("answered-offline", 2, "ask_user"));
    let original = popup(&mut h, "child", "answered-offline").await;
    c.frames.send(json!("fixture")).unwrap();
    dismissed(&mut h, original).await;
    c.answer("session.attach", json!({"sequence":8})).await;
    c.answer("session.branches", open_branches("main", 8, 4))
        .await;
    let pending = c.call("session.question.pending").await;
    assert_eq!(pending["params"]["branchId"], "child");
    let cursor = json!({"sequence":3});
    c.ok(
        &pending,
        json!({"branchId":"child","through":4,"batches":[],"next":cursor}),
    );
    let next = c.call("session.question.pending").await;
    assert_eq!(next["params"]["branchId"], "child");
    assert_eq!(next["params"]["through"], 4);
    assert_eq!(next["params"]["after"], cursor);
    c.ok(
        &next,
        json!({"branchId":"child","through":4,"batches":[
        {"eventId":"asked-offline","sequence":4,"requestId":"asked-offline",
        "calls":[call("asked-offline","ask_user")]}]}),
    );
    let history = c.call("session.history").await;
    assert_eq!(history["params"]["branchId"], "main");
    mark_history_end("session");
    c.ok(&history, page(8, json!([])));
    update(&mut h, "session_info_update").await;
    h.history_complete().await;
    let id = popup(&mut h, "child", "asked-offline").await;
    c.event("child", answered("asked-offline", 5));
    dismissed(&mut h, id).await;
    c.event("main", turn("barrier", 9, None));
    h.state("running").await;
    no_popup(h, c).await;
}

#[tokio::test]
async fn switching_back_before_adopting_a_snapshot_keeps_the_other_branch_question() {
    let (mut h, mut c) = questions().await;
    c.event("child", turn("busy", 1, None));
    c.event("child", asked("waiting", 2, "ask_user"));
    let original = popup(&mut h, "child", "waiting").await;
    c.frames.send(json!("fixture")).unwrap();
    dismissed(&mut h, original.clone()).await;
    c.answer("session.attach", json!({"sequence":9})).await;
    c.answer("session.branches", open_branches("child", 9, 2))
        .await;
    pending_on(&mut c, "main", 9, None).await;
    pending_on(&mut c, "child", 2, Some(("waiting", 2))).await;
    update(&mut h, "session_info_update").await;
    let verify = snapshot(&mut c, Some("waiting")).await;
    c.event("main", changed("main", 10));
    let next = c.call("session.turn.get").await;
    assert_eq!(next["params"]["branchId"], "main");
    c.ok(&verify, open_branches("main", 10, 2));
    c.ok(&next, json!({"branchId":"main","through":10,"turn":null}));
    c.answer(
        "session.history",
        page(10, json!([changed("child", 9), changed("main", 10)])),
    )
    .await;
    c.answer(
        "session.question.pending",
        json!({"branchId":"main","through":10,"batches":[]}),
    )
    .await;
    c.answer("session.branches", open_branches("main", 10, 2))
        .await;
    reload_warning(&mut h).await;
    let retry = popup(&mut h, "child", "waiting").await;
    assert_ne!(retry, original);
    c.event("main", turn("barrier", 11, None));
    h.state("running").await;
    c.event("child", answered("waiting", 3));
    dismissed(&mut h, retry).await;
    no_popup(h, c).await;
}

#[tokio::test]
async fn reconnect_overflow_refreshes_other_branches_and_retires_only_old_compaction() {
    for during_attach in [true, false] {
        let (mut h, mut c) = questions().await;
        c.event("main", compacting(9));
        h.state("running").await;
        c.frames.send(json!("replacement")).unwrap();
        c.answer("session.attach", json!({"sequence":9})).await;
        let mut tree = open_branches("main", 9, 1);
        tree["branches"]
            .as_array_mut()
            .unwrap()
            .push(json!({"branchId":"writer","state":"open","head":1}));
        c.answer("session.branches", tree.clone()).await;
        pending_on(&mut c, "child", 1, None).await;
        let writer = c.call("session.question.pending").await;
        assert_eq!(writer["params"]["branchId"], "writer");
        let empty = json!({"branchId":"writer","through":1,"batches":[]});
        let history = if during_attach {
            None
        } else {
            c.ok(&writer, empty.clone());
            Some(c.call("session.history").await)
        };
        c.event("child", asked("missed", 2, "ask_user"));
        let text = "x".repeat(65536);
        for seq in 2..=130 {
            c.event("writer", delta(seq, "text", &text));
        }
        let through = if let Some(history) = history {
            c.ok(&history, page(10, json!([compacting(10)])));
            10
        } else {
            c.ok(&writer, empty);
            9
        };
        c.answer("session.attach", json!({"sequence":through}))
            .await;
        tree["branches"][0]["head"] = json!(through);
        tree["branches"][1]["head"] = json!(2);
        tree["branches"][2]["head"] = json!(130);
        c.answer("session.branches", tree).await;
        pending_on(&mut c, "child", 2, Some(("missed", 2))).await;
        pending_on(&mut c, "writer", 130, None).await;
        let follow = c.call("session.history").await;
        assert_eq!(follow["params"]["branchId"], "main");
        assert_eq!(follow["params"]["after"], through);
        mark_history_end("session");
        c.ok(&follow, page(through, json!([])));
        update(&mut h, "session_info_update").await;
        if during_attach {
            assert_eq!(h.state("idle").await["stopReason"], "cancelled");
        } else {
            assert_eq!(
                update(&mut h, "compaction_update").await["status"],
                "in_progress"
            );
            let retired = update(&mut h, "compaction_update").await;
            assert_eq!(retired["compactionId"], r#"["compaction",9]"#);
            assert_eq!(retired["status"], "cancelled");
        }
        h.history_complete().await;
        let id = popup(&mut h, "child", "missed").await;
        c.event("child", answered("missed", 3));
        dismissed(&mut h, id).await;
        if !during_attach {
            c.event("main", compacted(11, 10, "completed"));
            assert_eq!(h.state("idle").await["stopReason"], "end_turn");
        }
        c.event("main", turn("barrier", 12, None));
        h.state("running").await;
        no_popup(h, c).await;
    }
}
