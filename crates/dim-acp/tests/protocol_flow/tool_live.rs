use super::*;
use dim_agent_types::{TOOL_LIVE_FEATURE, TOOL_LIVE_NOTICE_KIND, TOOL_LIVE_NOTICE_SOURCE};

const FORM: &str = "elicitation/create";

fn ask(id: &str, question: &str) -> Value {
    json!({"id":id,"name":"ask_user","input":{"questions":[
        {"question":question,"options":[{"label":"Yes"},{"label":"No"}],"allowCustom":false}
    ]}})
}

fn batch_event(seq: u64, event_id: &str, request_id: &str, calls: Value) -> Value {
    json!({"id":event_id,"sequence":seq,"create_at":1,"type":"step","name":"tool-call",
        "data":{"turn_id":"turn","request_id":request_id,"calls":calls}})
}

fn batch_result(seq: u64, call_event_id: &str, request_id: &str, call_ids: &[&str]) -> Value {
    let results: Vec<_> = call_ids
        .iter()
        .map(|id| json!({"call_id":id,"result":{"content":"done"}}))
        .collect();
    json!({"id":format!("result-{seq}"),"sequence":seq,"create_at":1,"type":"step","name":"tool-result",
        "data":{"turn_id":"turn","request_id":request_id,"call_event_id":call_event_id,"results":results}})
}

type BatchSpec<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)]);

fn live_snapshot(
    branch: &str,
    revision: u64,
    waiting: &[(&str, &str)],
    batch: Option<BatchSpec<'_>>,
) -> Value {
    let waiting: Vec<_> = waiting
        .iter()
        .map(|(req, call)| json!({"requestId":req,"callId":call}))
        .collect();
    let batch = batch.map(|(req, event_id, calls)| {
        let calls: Vec<_> = calls
            .iter()
            .map(|(call, phase)| json!({"callId":call,"phase":phase}))
            .collect();
        json!({"requestId":req,"callEventId":event_id,"calls":calls})
    });
    json!({"branchId":branch,"revision":revision,"waiting":waiting,"batch":batch})
}

fn send_live(c: &Controls, snapshot: Value) {
    c.frames
        .send(json!({"jsonrpc":"2.0","method":"session.notice","params":{
            "sessionId":"session",
            "source":TOOL_LIVE_NOTICE_SOURCE,
            "kind":TOOL_LIVE_NOTICE_KIND,
            "data":snapshot,
        }}))
        .unwrap();
}

async fn start_live_session(daemon: Daemon) -> (Harness, Controls) {
    let (mut h, mut c) = start_with(daemon, true, 64 * 1024, String::new()).await;
    let init = h
        .initialize(
            1,
            json!({"protocolVersion":2,"info":{"name":"fixture","version":"1"},
                "capabilities":{"elicitation":{"form":{}}}}),
        )
        .await;
    assert_eq!(init["result"]["protocolVersion"], 2, "{init}");
    create_live_session(&mut h, &mut c, 2, "session").await;
    (h, c)
}

async fn create_live_session(h: &mut Harness, c: &mut Controls, request: u64, id: &str) {
    h.request(
        request,
        "session/new",
        json!({"cwd":"/tmp","mcpServers":[]}),
    )
    .await;
    c.answer("session.create", json!({"sessionId":id})).await;
    c.answer(
        "session.attach",
        json!({"sequence":8,"origin":"acp","model":{"providerId":"test","modelId":"model"}}),
    )
    .await;
    c.directory("main").await;
    c.answer("session.history", page(8, json!([]))).await;
    c.answer(
        "session.question.pending",
        json!({"branchId":"main","through":8,"batches":[]}),
    )
    .await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":8,"turn":null}),
    )
    .await;
}

async fn open_live() -> (Harness, Controls) {
    let (mut h, mut c) = start_live_session(Daemon::ToolLive).await;
    c.answer(TOOL_LIVE_FEATURE, live_snapshot("main", 0, &[], None))
        .await;
    assert_eq!(h.reply(2).await["result"]["sessionId"], "session");
    (h, c)
}

async fn expect_no_frames(h: &mut Harness, c: &mut Controls, id: u64) {
    h.request(id, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    let reply = h.frame().await;
    assert_eq!(reply["id"], id, "unexpected frame before barrier: {reply}");
}

#[tokio::test]
async fn rejected_detach_keeps_live_questions_available() {
    let (mut h, mut c) = start_live_session(Daemon::ToolLiveHoldDetach).await;
    c.answer(TOOL_LIVE_FEATURE, live_snapshot("main", 0, &[], None))
        .await;
    assert_eq!(h.reply(2).await["result"]["sessionId"], "session");
    h.request(3, "session/close", json!({"sessionId":"session"}))
        .await;
    c.directory("main").await;
    c.clients(2).await;
    let detach = c.call("session.detach").await;
    c.reject(&detach, "connection_busy");
    assert_eq!(h.answer(3).await["error"]["code"], -32001);
    open_waiting_question(&mut h, &mut c).await;
    expect_no_frames(&mut h, &mut c, 4).await;
    h.finish().await;
}

#[tokio::test]
async fn v1_reconnect_respects_the_question_snapshot_across_turns() {
    for cut in [10, 12, 9] {
        let (mut h, mut c) = start(Daemon::Questions).await;
        let init = h
            .initialize(
                1,
                json!({"protocolVersion":1,
            "clientCapabilities":{"elicitation":{"form":{}}}}),
            )
            .await;
        assert_eq!(init["result"]["protocolVersion"], 1);
        create_live_session(&mut h, &mut c, 2, "session").await;
        assert_eq!(h.reply(2).await["result"]["sessionId"], "session");
        let calls = json!([ask("q2", "Proceed?")]);
        let mut history = vec![
            turn("old", 9, None),
            turn("old", 10, Some("end_turn")),
            turn("turn", 11, None),
            batch_event(12, "b2", "r2", calls.clone()),
        ];
        for event in &history[..cut - 8] {
            c.event("main", event.clone());
        }
        let ended = cut == 12;
        if ended {
            loop {
                let frame = h.frame().await;
                if frame["method"] == FORM {
                    break;
                }
                assert_eq!(frame["method"], "session/update");
            }
            history.push(batch_result(13, "b2", "r2", &["q2"]));
            history.push(turn("turn", 14, Some("end_turn")));
        }
        h.barrier(&mut c, 3).await;
        c.frames.send(json!("missing-tool-live")).unwrap();
        let through = history.last().unwrap()["sequence"].as_u64().unwrap();
        c.answer("session.attach", json!({"sequence":through}))
            .await;
        c.answer(
            "session.branches",
            json!({"defaultBranchId":"main",
            "branches":[{"branchId":"main","head":through,"state":"open"}]}),
        )
        .await;
        history.insert(
            0,
            input(&json!({"params":{"submissionId":"first"}}), "message", 8),
        );
        let mut window = page(through, json!(history));
        window["nextBefore"] = json!(8);
        c.answer("session.history", window).await;
        let mut batches = Vec::new();
        if !ended {
            batches.push(json!({"eventId":"b2","sequence":12,"requestId":"r2","calls":calls}));
        }
        c.answer(
            "session.question.pending",
            json!({"branchId":"main","through":through,"batches":batches}),
        )
        .await;
        let current = (!ended).then(|| json!({"turnId":"turn","sequence":11,"ended":false}));
        c.answer(
            "session.turn.get",
            json!({"branchId":"main","through":through,"turn":current}),
        )
        .await;
        let mut form = None;
        loop {
            let frame = h.frame().await;
            if frame["method"] == FORM {
                assert!(form.replace(frame).is_none());
            } else if frame["params"]["update"]["_meta"]["dim/history"]["replace"] == true {
                h.request(4, "session/list", json!({})).await;
                c.answer("session.list", json!([])).await;
            } else if frame["id"] == 4 && frame["result"].is_object() {
                break;
            } else {
                assert!(
                    matches!(
                        frame["method"].as_str(),
                        Some("session/update" | "$/cancel_request")
                    ),
                    "{frame}"
                );
            }
        }
        assert_eq!(form.is_some(), !ended, "disconnected after {cut}");
        if let Some(form) = form {
            send(
                &mut h.writer,
                json!({"jsonrpc":"2.0","id":form["id"],
                "result":{"action":"accept","content":{"q0":"No"}}}),
            )
            .await;
            let answer = c.call("session.question.respond").await;
            assert_eq!(answer["params"]["requestId"], "r2");
            assert_eq!(answer["params"]["callId"], "q2");
            c.ok(&answer, json!({}));
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn v1_shutdown_detaches_after_session_closed() {
    let (mut h, mut c) = start(Daemon::ToolLive).await;
    let init = h
        .initialize(1, json!({"protocolVersion":1,"clientCapabilities":{}}))
        .await;
    assert_eq!(init["result"]["protocolVersion"], 1);
    create_live_session(&mut h, &mut c, 2, "session").await;
    assert_eq!(h.reply(2).await["result"]["sessionId"], "session");
    c.frames
        .send(json!({"jsonrpc":"2.0","method":"session.closed","params":{"sessionId":"session"}}))
        .unwrap();
    expect_no_frames(&mut h, &mut c, 5).await;
    h.finish().await;
    assert_eq!(c.methods.try_recv().as_deref(), Ok("session.detach"));
}

#[tokio::test]
async fn loading_coalesces_live_snapshots_without_losing_turn_or_question() {
    let (mut h, mut c) = start_live_session(Daemon::ToolLive).await;
    let read = c.call(TOOL_LIVE_FEATURE).await;
    c.event("main", turn("turn", 9, None));
    for revision in 1..=256 {
        send_live(&c, live_snapshot("main", revision, &[], None));
        if revision % 16 == 0 {
            expect_no_frames(&mut h, &mut c, 100 + revision).await;
        }
    }
    c.event(
        "main",
        batch_event(10, "b1", "r1", json!([ask("q1", "First?")])),
    );
    send_live(&c, live_snapshot("main", 258, &[("r1", "q1")], None));
    send_live(&c, live_snapshot("main", 257, &[], None));
    expect_no_frames(&mut h, &mut c, 400).await;
    c.ok(&read, live_snapshot("main", 0, &[], None));
    assert_eq!(h.reply(2).await["result"]["sessionId"], "session");
    h.state("running").await;
    h.state("requires_action").await;
    assert_eq!(h.frame().await["params"]["update"]["status"], "pending");
    assert_eq!(h.frame().await["method"], FORM);
    expect_no_frames(&mut h, &mut c, 401).await;
    h.finish().await;
}

#[tokio::test]
async fn question_before_live_snapshot_waits_for_waiting_membership() {
    let (mut h, mut c) = open_live().await;
    c.event("main", turn("turn", 9, None));
    h.state("running").await;
    c.event(
        "main",
        batch_event(10, "b1", "r1", json!([ask("q1", "First?")])),
    );
    let card = h.frame().await;
    assert_eq!(
        card["params"]["update"]["sessionUpdate"],
        "tool_call_update"
    );
    assert_eq!(card["params"]["update"]["status"], "pending");
    expect_no_frames(&mut h, &mut c, 10).await;

    send_live(&c, live_snapshot("main", 1, &[("r1", "q1")], None));
    h.state("requires_action").await;
    let form = h.frame().await;
    assert_eq!(form["method"], FORM, "{form}");
    assert_eq!(
        form["params"]["toolCallId"],
        json!(["main", "r1", "q1"]).to_string()
    );
    h.finish().await;
}

#[tokio::test]
async fn live_snapshot_before_question_opens_once_question_arrives() {
    let (mut h, mut c) = open_live().await;
    c.event("main", turn("turn", 9, None));
    h.state("running").await;
    send_live(
        &c,
        live_snapshot(
            "main",
            5,
            &[("r1", "q1")],
            Some(("r1", "b1", &[("read", "ended"), ("q1", "pending")])),
        ),
    );
    expect_no_frames(&mut h, &mut c, 10).await;

    c.event(
        "main",
        batch_event(
            10,
            "b1",
            "r1",
            json!([{"id":"read","name":"read","input":{}}, ask("q1", "First?")]),
        ),
    );
    h.state("requires_action").await;
    for call in ["read", "q1"] {
        let card = h.frame().await;
        assert_eq!(
            card["params"]["update"]["sessionUpdate"],
            "tool_call_update"
        );
        assert_eq!(
            card["params"]["update"]["toolCallId"],
            json!(["main", "r1", call]).to_string()
        );
        assert_eq!(card["params"]["update"]["status"], "pending");
    }
    let form = h.frame().await;
    assert_eq!(form["method"], FORM, "{form}");
    assert_eq!(
        form["params"]["toolCallId"],
        json!(["main", "r1", "q1"]).to_string()
    );
    h.finish().await;
}

#[tokio::test]
async fn higher_revision_wins_over_lower_and_equal_without_rereading_gaps() {
    let (mut h, mut c) = open_live().await;
    c.event("main", turn("turn", 9, None));
    h.state("running").await;
    c.event(
        "main",
        batch_event(
            10,
            "b1",
            "r1",
            json!([{"id":"read","name":"read","input":{}}, ask("q1", "First?")]),
        ),
    );
    let _ = h.frame().await;
    let _ = h.frame().await;

    send_live(
        &c,
        live_snapshot(
            "main",
            20,
            &[("r1", "q1")],
            Some(("r1", "b1", &[("read", "ended"), ("q1", "pending")])),
        ),
    );
    h.state("requires_action").await;
    let form = h.frame().await;
    assert_eq!(form["method"], FORM, "{form}");

    send_live(
        &c,
        live_snapshot(
            "main",
            19,
            &[],
            Some(("r1", "b1", &[("read", "active"), ("q1", "pending")])),
        ),
    );
    send_live(
        &c,
        live_snapshot(
            "main",
            20,
            &[],
            Some(("r1", "b1", &[("read", "active"), ("q1", "pending")])),
        ),
    );
    expect_no_frames(&mut h, &mut c, 11).await;

    send_live(
        &c,
        live_snapshot(
            "main",
            25,
            &[],
            Some(("r1", "b1", &[("read", "ended"), ("q1", "ended")])),
        ),
    );
    let cancelled = h.frame().await;
    assert_eq!(cancelled["method"], "$/cancel_request", "{cancelled}");
    assert_eq!(cancelled["params"]["requestId"], form["id"]);
    expect_no_frames(&mut h, &mut c, 12).await;

    send(
        &mut h.writer,
        json!({"jsonrpc":"2.0","id":form["id"],"result":{"action":"accept","content":{"q0":"Yes"}}}),
    )
    .await;
    expect_no_frames(&mut h, &mut c, 13).await;
    h.finish().await;
}

#[tokio::test]
async fn batch_result_and_turn_end_block_stale_snapshot_resurrection_and_leave_cards_unchanged() {
    let (mut h, mut c) = open_live().await;
    c.event("main", turn("turn", 9, None));
    h.state("running").await;
    c.event(
        "main",
        batch_event(
            10,
            "b1",
            "r1",
            json!([{"id":"read","name":"read","input":{}}, ask("q1", "First?")]),
        ),
    );
    let _ = h.frame().await;
    let _ = h.frame().await;

    send_live(
        &c,
        live_snapshot(
            "main",
            10,
            &[("r1", "q1")],
            Some(("r1", "b1", &[("read", "active"), ("q1", "pending")])),
        ),
    );
    let form = h.frame().await;
    assert_eq!(form["method"], FORM, "{form}");
    expect_no_frames(&mut h, &mut c, 10).await;

    c.event("main", batch_result(11, "b1", "r1", &["read", "q1"]));
    let cancelled = h.frame().await;
    assert_eq!(cancelled["method"], "$/cancel_request", "{cancelled}");
    assert_eq!(cancelled["params"]["requestId"], form["id"]);
    for call in ["read", "q1"] {
        let card = h.frame().await;
        assert_eq!(
            card["params"]["update"]["sessionUpdate"],
            "tool_call_update"
        );
        assert_eq!(
            card["params"]["update"]["toolCallId"],
            json!(["main", "r1", call]).to_string()
        );
        assert_eq!(card["params"]["update"]["status"], "completed");
    }

    send_live(
        &c,
        live_snapshot(
            "main",
            12,
            &[("r1", "q1")],
            Some(("r1", "b1", &[("read", "ended"), ("q1", "pending")])),
        ),
    );
    expect_no_frames(&mut h, &mut c, 11).await;

    c.event(
        "main",
        batch_event(12, "b2", "r2", json!([ask("q2", "Second?")])),
    );
    let _ = h.frame().await;
    c.event("main", turn("turn", 13, Some("cancelled")));
    assert_eq!(h.frame().await["params"]["update"]["status"], "cancelled");
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");

    send_live(&c, live_snapshot("main", 14, &[("r2", "q2")], None));
    expect_no_frames(&mut h, &mut c, 12).await;
    h.finish().await;
}

#[tokio::test]
async fn unsettled_resume_switch_and_reconnect_apply_highest_snapshot_first() {
    let (mut h, mut c) = start_with(Daemon::ToolLive, true, 64 * 1024, String::new()).await;
    let init = h
        .initialize(
            1,
            json!({"protocolVersion":2,"info":{"name":"fixture","version":"1"},
                "capabilities":{"elicitation":{"form":{}}}}),
        )
        .await;
    assert_eq!(init["result"]["protocolVersion"], 2, "{init}");

    h.request(
        2,
        "session/resume",
        json!({"sessionId":"session","cwd":"/tmp","replayFrom":{"type":"start"}}),
    )
    .await;
    c.answer("session.attach", json!({"sequence":10})).await;
    c.directory("main").await;
    c.answer(
        "session.history",
        page(
            10,
            json!([
                turn("turn", 9, None),
                batch_event(
                    10,
                    "b1",
                    "r1",
                    json!([
                        {"id":"read","name":"read","input":{}},
                        ask("q1", "First?"),
                        ask("q2", "Second?")
                    ])
                )
            ]),
        ),
    )
    .await;
    c.answer(
        "session.question.pending",
        json!({"branchId":"main","through":10,"batches":[{
            "eventId":"b1","sequence":10,"requestId":"r1",
            "calls":[ask("q1", "First?"), ask("q2", "Second?")]
        }]}),
    )
    .await;
    let live_read = c.call(TOOL_LIVE_FEATURE).await;
    assert_eq!(
        live_read["params"],
        json!({"sessionId":"session","branchId":"main"})
    );
    send_live(
        &c,
        live_snapshot(
            "main",
            15,
            &[("r1", "q2")],
            Some((
                "r1",
                "b1",
                &[("read", "ended"), ("q1", "ended"), ("q2", "pending")],
            )),
        ),
    );
    c.ok(
        &live_read,
        live_snapshot(
            "main",
            10,
            &[("r1", "q1"), ("r1", "q2")],
            Some((
                "r1",
                "b1",
                &[("read", "active"), ("q1", "pending"), ("q2", "pending")],
            )),
        ),
    );
    c.directory("main").await;

    for _ in 0..3 {
        let card = h.frame().await;
        assert_eq!(
            card["params"]["update"]["sessionUpdate"],
            "tool_call_update"
        );
    }
    assert_eq!(
        h.frame().await["params"]["update"]["sessionUpdate"],
        "replay_complete"
    );
    h.state("requires_action").await;
    assert_eq!(h.frame().await["id"], 2);
    let form = h.frame().await;
    assert_eq!(form["method"], FORM, "{form}");
    assert_eq!(
        form["params"]["toolCallId"],
        json!(["main", "r1", "q2"]).to_string()
    );
    expect_no_frames(&mut h, &mut c, 3).await;

    c.event("main", resume::changed("child", 11));
    let turn_read = c.call("session.turn.get").await;
    assert_eq!(turn_read["params"]["branchId"], "child");
    c.ok(
        &turn_read,
        json!({"branchId":"child","through":2,"turn":{"sequence":1,"turnId":"turn","ended":false}}),
    );
    c.answer(
        "session.history",
        page(
            2,
            json!([batch_event(
                2,
                "cb1",
                "cr1",
                json!([{"id":"read","name":"read","input":{}}, ask("cq1", "C1?"), ask("cq2", "C2?")])
            )]),
        ),
    )
    .await;
    c.answer(
        "session.question.pending",
        json!({"branchId":"child","through":2,"batches":[{
            "eventId":"cb1","sequence":2,"requestId":"cr1",
            "calls":[ask("cq1", "C1?"), ask("cq2", "C2?")]
        }]}),
    )
    .await;
    let child_live = c.call(TOOL_LIVE_FEATURE).await;
    assert_eq!(
        child_live["params"],
        json!({"sessionId":"session","branchId":"child"})
    );
    send_live(
        &c,
        live_snapshot(
            "child",
            22,
            &[("cr1", "cq2")],
            Some((
                "cr1",
                "cb1",
                &[("read", "ended"), ("cq1", "ended"), ("cq2", "pending")],
            )),
        ),
    );
    c.ok(
        &child_live,
        live_snapshot(
            "child",
            20,
            &[("cr1", "cq1"), ("cr1", "cq2")],
            Some((
                "cr1",
                "cb1",
                &[("read", "active"), ("cq1", "pending"), ("cq2", "pending")],
            )),
        ),
    );
    c.directory("child").await;
    assert_eq!(h.state("idle").await["stopReason"], "error");
    for _ in 0..3 {
        let card = h.frame().await;
        assert_eq!(
            card["params"]["update"]["sessionUpdate"],
            "tool_call_update"
        );
    }
    h.state("requires_action").await;
    resume::reload_warning(&mut h).await;
    let child_form = h.frame().await;
    assert_eq!(child_form["method"], FORM, "{child_form}");
    assert_eq!(
        child_form["params"]["toolCallId"],
        json!(["child", "cr1", "cq2"]).to_string()
    );
    expect_no_frames(&mut h, &mut c, 4).await;

    c.frames.send(json!("restarted")).unwrap();
    let mut cancelled_ids = Vec::new();
    for _ in 0..2 {
        let f = h.frame().await;
        assert_eq!(f["method"], "$/cancel_request", "{f}");
        cancelled_ids.push(f["params"]["requestId"].clone());
    }
    assert!(cancelled_ids.contains(&form["id"]));
    assert!(cancelled_ids.contains(&child_form["id"]));
    assert_eq!(c.next_method().await, "reconnected");
    c.answer("session.attach", json!({"sequence":2})).await;
    let tree = json!({"defaultBranchId":"child","branches":[
        {"branchId":"main","state":"open","head":11},
        {"branchId":"child","state":"open","head":2}]});
    c.answer("session.branches", tree).await;
    let main_pending = c.call("session.question.pending").await;
    assert_eq!(main_pending["params"]["branchId"], "main");
    c.ok(
        &main_pending,
        json!({"branchId":"main","through":11,"batches":[]}),
    );
    let reconnect_child_live = c.call(TOOL_LIVE_FEATURE).await;
    assert_eq!(reconnect_child_live["params"]["branchId"], "child");
    c.ok(
        &reconnect_child_live,
        live_snapshot(
            "child",
            1,
            &[("cr1", "cq2")],
            Some((
                "cr1",
                "cb1",
                &[("read", "ended"), ("cq1", "ended"), ("cq2", "pending")],
            )),
        ),
    );
    let reconnect_main_live = c.call(TOOL_LIVE_FEATURE).await;
    assert_eq!(reconnect_main_live["params"]["branchId"], "main");
    c.ok(&reconnect_main_live, live_snapshot("main", 1, &[], None));
    c.answer("session.history", page(2, json!([]))).await;
    assert_eq!(
        h.frame().await["params"]["update"]["sessionUpdate"],
        "session_info_update"
    );
    assert_eq!(
        h.frame().await["params"]["update"]["sessionUpdate"],
        "config_option_update"
    );
    let reissued = h.frame().await;
    assert_eq!(reissued["method"], FORM, "{reissued}");
    assert_eq!(
        reissued["params"]["toolCallId"],
        json!(["child", "cr1", "cq2"]).to_string()
    );
    expect_no_frames(&mut h, &mut c, 5).await;
    h.finish().await;
}

#[tokio::test]
async fn v1_offers_tool_live_on_initial_connection_and_reconnect() {
    let home = tempfile::tempdir().unwrap();
    let endpoint = home.path().join("hello-check.sock");
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let (hellos_tx, mut hellos_rx) = mpsc::unbounded_channel::<Value>();
    let server = tokio::spawn(async move {
        for attempt in 0..2 {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut read = BufReader::new(read);
            let hello = read_frame(&mut read, deadline).await.unwrap();
            hellos_tx.send(hello["params"].clone()).unwrap();
            let mut features = FEATURES.to_vec();
            features.retain(|name| name.starts_with("session."));
            features.extend(["session.branches", "session.turn.get", "session.methods"]);
            send(
                &mut write,
                json!({"jsonrpc":"2.0","id":hello["id"],"result":{
                    "instanceId":format!("inst-{attempt}"),"serverVersion":"fixture",
                    "protocolVersion":3,"daemonProfile":{"kind":"product"},"features":features}}),
            )
            .await;
            if attempt == 0 {
                let list = read_frame(&mut read, deadline).await.unwrap();
                assert_eq!(list["method"], "session.list");
                drop((read, write));
            } else {
                while let Some(frame) = read_frame(&mut read, deadline).await {
                    if frame["method"] == "session.list" {
                        send(
                            &mut write,
                            json!({"jsonrpc":"2.0","id":frame["id"],"result":[]}),
                        )
                        .await;
                    }
                }
            }
        }
    });
    let client = Client::connect_with_features(
        &ConnectionConfig {
            endpoint,
            server: Server {
                program: "unused".into(),
                embedded: false,
            },
            profile: Some(DaemonProfile::Product),
            client_kind: "other",
            client_name: "AcpGateway",
            protocol_version: 3,
        },
        &[dim_agent_types::USAGE_SOURCE_FEATURE, TOOL_LIVE_FEATURE],
    )
    .await
    .unwrap();
    let (peer, transport) = tokio::io::duplex(64 * 1024);
    let (reader, writer) = tokio::io::split(transport);
    let (gateway, finished) = AcpGateway::new(
        client,
        Io {
            reader: Box::new(reader),
            writer: Box::new(writer),
        },
        None,
        env!("CARGO_PKG_VERSION").to_owned(),
    );
    let root = rutis::Ctx::root().unwrap();
    let mounted = root.plugin(gateway);
    (&mounted).await.unwrap();
    let (reader, writer) = tokio::io::split(peer);
    let mut h = Harness {
        root,
        mounted: Some(mounted),
        peer: BufReader::new(reader),
        writer,
        finished,
        server,
        deadline,
        _home: home,
    };
    let init = h
        .initialize(1, json!({"protocolVersion":1,"clientCapabilities":{}}))
        .await;
    assert_eq!(init["result"]["protocolVersion"], 1);
    let first_hello = timeout_at(deadline, hellos_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        first_hello["features"]
            .as_array()
            .is_some_and(|list| list.iter().any(|item| item == TOOL_LIVE_FEATURE)),
        "v1-only initial hello must declare session.tool.live: {first_hello}"
    );
    h.request(2, "session/list", json!({})).await;
    assert_eq!(h.reply(2).await["error"]["code"], -32001);
    let reconnect_hello = timeout_at(deadline, hellos_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        reconnect_hello["features"]
            .as_array()
            .is_some_and(|list| list.iter().any(|item| item == TOOL_LIVE_FEATURE)),
        "v1-only reconnect hello must declare session.tool.live: {reconnect_hello}"
    );
    h.finish().await;
}

async fn open_v1(dual: bool) -> (Harness, Controls) {
    let (mut h, mut c) = start_with(Daemon::ToolLive, dual, 64 * 1024, String::new()).await;
    let init = h
        .initialize(
            1,
            json!({"protocolVersion":1,"clientCapabilities":{"elicitation":{"form":{}}}}),
        )
        .await;
    assert_eq!(init["result"]["protocolVersion"], 1, "{init}");
    create_live_session(&mut h, &mut c, 2, "session").await;
    assert_eq!(h.reply(2).await["result"]["sessionId"], "session");
    (h, c)
}

#[tokio::test]
async fn v1_load_without_forms_skips_live_reads_for_pending_questions() {
    let (mut h, mut c) = start(Daemon::ToolLive).await;
    let init = h.initialize(1, json!({"protocolVersion":1})).await;
    assert_eq!(init["result"]["protocolVersion"], 1, "{init}");
    h.request(
        2,
        "session/load",
        json!({"sessionId":"session","cwd":"/tmp","mcpServers":[]}),
    )
    .await;
    c.answer("session.attach", json!({"sequence":8})).await;
    c.directory("main").await;
    let calls = json!([ask("q1", "Proceed?")]);
    let mut history = page(
        8,
        json!([
            input(&json!({"params":{"submissionId":"first"}}), "message", 6),
            turn("turn", 7, None),
            batch_event(8, "b1", "r1", calls.clone())
        ]),
    );
    history["nextBefore"] = json!(6);
    c.answer("session.history", history).await;
    c.answer(
        "session.question.pending",
        json!({"branchId":"main","through":8,"batches":[{
            "eventId":"b1","sequence":8,"requestId":"r1","calls":calls
        }]}),
    )
    .await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":8,"turn":{"turnId":"turn","sequence":7,"ended":false}}),
    )
    .await;
    tokio::select! {
        call = c.native.recv() => panic!("unexpected native request during load: {call:?}"),
        reply = h.reply(2) => assert!(reply.get("result").is_some(), "{reply}"),
    }
    expect_no_frames(&mut h, &mut c, 3).await;
    h.finish().await;
}

#[tokio::test]
async fn dual_v1_uses_live_only_to_open_forms() {
    let (mut h, mut c) = open_v1(true).await;
    for revision in 1..=512 {
        send_live(&c, live_snapshot("main", revision, &[], None));
    }
    c.event(
        "main",
        batch_event(10, "b1", "r1", json!([ask("q1", "First?")])),
    );
    let card = h.frame().await;
    assert_eq!(card["params"]["update"]["sessionUpdate"], "tool_call");
    assert_eq!(card["params"]["update"]["status"], "pending");
    expect_no_frames(&mut h, &mut c, 4).await;
    send_live(&c, live_snapshot("main", 513, &[("r1", "q1")], None));
    let mut form = None;
    while form.is_none() {
        let frame = h.frame().await;
        if frame["method"] == FORM {
            form = Some(frame);
        } else {
            assert_eq!(frame["method"], "session/update", "{frame}");
            assert_ne!(frame["params"]["update"]["sessionUpdate"], "state_update");
        }
    }
    let form = form.unwrap();
    send_live(&c, live_snapshot("main", 514, &[], None));
    expect_no_frames(&mut h, &mut c, 3).await;
    send(
        &mut h.writer,
        json!({"jsonrpc":"2.0","id":form["id"],"result":{"action":"accept","content":{"q0":"Yes"}}}),
    )
    .await;
    let respond = c.call("session.question.respond").await;
    assert_eq!(respond["params"]["callId"], "q1");
    c.ok(&respond, json!({}));
    h.finish().await;
}

#[tokio::test]
async fn v1_questions_follow_branch_and_call_across_default_changes() {
    let (mut h, mut c) = open_v1(false).await;
    c.event("main", resume::changed("child", 9));
    c.event(
        "child",
        batch_event(
            2,
            "b",
            "r",
            json!([ask("a", "First?"), ask("b", "Second?")]),
        ),
    );
    send_live(&c, live_snapshot("main", 7, &[("r", "a")], None));
    h.barrier(&mut c, 3).await;
    send_live(
        &c,
        live_snapshot("child", 1, &[("r", "a"), ("r", "b")], None),
    );
    let mut forms = [h.frame().await, h.frame().await];
    forms.sort_by_key(|f| f["params"]["toolCallId"].as_str().unwrap().to_owned());
    for (form, call) in forms.iter().zip(["a", "b"]) {
        assert_eq!(form["method"], FORM);
        assert_eq!(
            form["params"]["toolCallId"],
            json!(["child", "r", call]).to_string()
        );
    }
    c.event("main", resume::changed("main", 10));
    send_live(
        &c,
        live_snapshot("child", 2, &[("r", "a"), ("r", "b")], None),
    );
    h.barrier(&mut c, 4).await;
    let reply =
        |form: &Value| json!({"jsonrpc":"2.0","id":form["id"],"result":{"action":"decline"}});
    send(&mut h.writer, reply(&forms[0])).await;
    let first = c.call("session.question.respond").await;
    assert_eq!(first["params"]["branchId"], "child");
    c.reject_answer(&first, "connection_busy").await;
    let retry = h.frame().await;
    assert_eq!(retry["method"], FORM);
    assert_ne!(retry["id"], forms[0]["id"]);
    assert_eq!(retry["params"], forms[0]["params"]);
    send(&mut h.writer, reply(&retry)).await;
    let second = c.call("session.question.respond").await;
    c.reject_answer(&second, "question_not_pending").await;
    send_live(
        &c,
        live_snapshot("child", 3, &[("r", "a"), ("r", "b")], None),
    );
    expect_no_frames(&mut h, &mut c, 5).await;
    h.finish().await;
}

#[tokio::test]
async fn v1_stopped_question_never_opens_on_a_delayed_snapshot() {
    let (mut h, mut c) = open_v1(false).await;
    c.event("main", turn("turn", 9, None));
    c.event(
        "main",
        batch_event(10, "b", "r", json!([ask("q", "Stop?")])),
    );
    h.barrier(&mut c, 3).await;
    v1_cancel(&mut h).await;
    let stop = c.call("session.stop").await;
    send_live(&c, live_snapshot("main", 1, &[("r", "q")], None));
    expect_no_frames(&mut h, &mut c, 4).await;
    c.event("main", batch_result(11, "b", "r", &["q"]));
    c.event("main", turn("turn", 12, Some("cancelled")));
    c.ok(&stop, json!({"stopped":true}));
    send_live(&c, live_snapshot("main", 2, &[("r", "q")], None));
    h.barrier(&mut c, 5).await;
    h.finish().await;
}

async fn open_waiting_question(h: &mut Harness, c: &mut Controls) -> Value {
    c.event("main", turn("turn", 9, None));
    h.state("running").await;
    c.event(
        "main",
        batch_event(10, "b1", "r1", json!([ask("q1", "First?")])),
    );
    assert_eq!(h.frame().await["params"]["update"]["status"], "pending");
    send_live(c, live_snapshot("main", 1, &[("r1", "q1")], None));
    h.state("requires_action").await;
    let form = h.frame().await;
    assert_eq!(form["method"], FORM);
    form
}

async fn open_pair(h: &mut Harness, c: &mut Controls) -> [Value; 2] {
    c.event("main", turn("turn", 9, None));
    h.state("running").await;
    c.event(
        "main",
        batch_event(
            10,
            "b1",
            "r1",
            json!([ask("q1", "First?"), ask("q2", "Second?")]),
        ),
    );
    for _ in 0..2 {
        assert_eq!(h.frame().await["params"]["update"]["status"], "pending");
    }
    send_live(
        c,
        live_snapshot("main", 2, &[("r1", "q1"), ("r1", "q2")], None),
    );
    h.state("requires_action").await;
    let mut forms = [h.frame().await, h.frame().await];
    forms.sort_by_key(|f| f["params"]["toolCallId"].as_str().unwrap().to_owned());
    for (form, call) in forms.iter().zip(["q1", "q2"]) {
        assert_eq!(form["method"], FORM);
        assert_eq!(
            form["params"]["toolCallId"],
            json!(["main", "r1", call]).to_string()
        );
    }
    forms
}

async fn withdraw_first(h: &mut Harness, c: &mut Controls, forms: [Value; 2]) {
    send_live(c, live_snapshot("main", 1, &[], None));
    expect_no_frames(h, c, 11).await;
    send_live(c, live_snapshot("main", 4, &[("r1", "q2")], None));
    assert_first_withdrawn(h, c, forms).await;
}

async fn assert_first_withdrawn(h: &mut Harness, c: &mut Controls, forms: [Value; 2]) {
    h.request(12, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    let cancelled = h.frame().await;
    assert_eq!(cancelled["method"], "$/cancel_request", "{cancelled}");
    assert_eq!(cancelled["params"]["requestId"], forms[0]["id"]);
    assert_eq!(h.frame().await["id"], 12);
    send_live(c, live_snapshot("main", 3, &[], None));
    let accept = |form: &Value| {
        json!({
            "jsonrpc":"2.0", "id":form["id"], "result":{"action":"accept","content":{"q0":"Yes"}}
        })
    };
    send(&mut h.writer, accept(&forms[0])).await;
    expect_no_frames(h, c, 13).await;
    send(&mut h.writer, accept(&forms[1])).await;
    let answer = c.call("session.question.respond").await;
    assert_eq!(answer["params"]["callId"], "q2");
    c.ok(&answer, json!({}));
    expect_no_frames(h, c, 14).await;
}

async fn attach_pair(c: &mut Controls) {
    c.answer("session.attach", json!({"sequence":10})).await;
    c.answer(
        "session.branches",
        json!({"defaultBranchId":"main","branches":[
        {"branchId":"main","head":10,"state":"open"},
        {"branchId":"child","head":2,"state":"open"}]}),
    )
    .await;
}

fn second_waiting() -> Value {
    live_snapshot(
        "main",
        4,
        &[("r1", "q2")],
        Some(("r1", "b1", &[("q1", "ended"), ("q2", "pending")])),
    )
}

async fn read_pair(c: &mut Controls, snapshot: Value) -> Value {
    let read = c.call(TOOL_LIVE_FEATURE).await;
    assert_eq!(read["params"]["branchId"], "main");
    c.ok(&read, snapshot);
    let child = c.call(TOOL_LIVE_FEATURE).await;
    assert_eq!(child["params"]["branchId"], "child");
    child
}

#[tokio::test]
async fn live_reads_during_resume_leave_room_for_cancel_while_gateway_is_busy() {
    let (mut h, mut c) = open_live().await;
    c.event("main", turn("turn", 9, None));
    h.state("running").await;
    let busy = "busy-live-resume";
    create_live_session(&mut h, &mut c, 3, busy).await;
    c.answer(TOOL_LIVE_FEATURE, live_snapshot("main", 0, &[], None))
        .await;
    assert_eq!(h.reply(3).await["result"]["sessionId"], busy);
    h.request(
        4,
        "session/prompt",
        json!({"sessionId":busy,"prompt":[{"type":"text","text":"/compact"}]}),
    )
    .await;
    let compact = c.call("session.context.compact").await;
    assert!(h.answer(4).await["result"]["messageId"].is_string());
    h.state("running").await;

    h.request(
        5,
        "session/resume",
        json!({"sessionId":"session","cwd":"/tmp"}),
    )
    .await;
    c.answer("session.attach", json!({"sequence":9})).await;
    let mut branches = vec![json!({"branchId":"main","head":9,"state":"open"})];
    branches.extend(
        (1..=129).map(|n| json!({"branchId":format!("child-{n}"),"head":2,"state":"open"})),
    );
    c.answer(
        "session.branches",
        json!({"defaultBranchId":"main","branches":branches}),
    )
    .await;
    let main = c.call(TOOL_LIVE_FEATURE).await;
    assert_eq!(main["params"]["branchId"], "main");
    let (paused, release) = dim_acp::lookup_gate::install(format!("command-reply:{busy}"));
    c.ok(&compact, json!({"status":"completed","sequence":10}));
    timeout_at(c.deadline, paused).await.unwrap().unwrap();
    c.ok(&main, live_snapshot("main", 1, &[], None));

    let quiet = Duration::from_millis(100);
    let mut children = 0;
    while let Ok(call) = tokio::time::timeout(quiet, c.call(TOOL_LIVE_FEATURE)).await {
        children += 1;
        let branch = format!("child-{children}");
        assert_eq!(call["params"]["branchId"], branch);
        c.ok(&call, live_snapshot(&branch, 1, &[], None));
    }
    h.cancel().await;
    h.request(6, "session/list", json!({})).await;
    let early = tokio::time::timeout(quiet, h.frame()).await;
    release.send(()).unwrap();
    assert!(
        early.is_err(),
        "reply while paused after {children} children: {early:?}"
    );
    assert_eq!(children, 0);

    let mut stopped = false;
    let mut listed = false;
    while children < 129 || !listed || !stopped {
        let call = timeout_at(c.deadline, c.native.recv())
            .await
            .unwrap()
            .unwrap();
        match call["method"].as_str().unwrap() {
            TOOL_LIVE_FEATURE => {
                children += 1;
                let branch = format!("child-{children}");
                assert_eq!(call["params"]["branchId"], branch);
                c.ok(&call, live_snapshot(&branch, 1, &[], None));
            }
            "session.list" => {
                assert!(!listed);
                listed = true;
                c.ok(&call, json!([]));
            }
            "session.stop" => {
                assert!(!stopped);
                stopped = true;
                assert_eq!(call["params"]["sessionId"], "session");
                assert_eq!(call["params"]["branchId"], "main");
                assert_eq!(call["params"]["turnId"], "turn");
                c.ok(&call, json!({}));
            }
            _ => panic!("unexpected {call}"),
        }
    }
    assert_eq!(h.answer(6).await["result"]["sessions"], json!([]));
    let resumed = h.answer(5).await;
    assert!(resumed["result"].is_object(), "{resumed}");
    assert!(collect_stops(&mut h, &mut c, 7).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn live_read_withdraws_before_resume_child_read_fails_or_is_cancelled() {
    for cancel in [false, true] {
        let (mut h, mut c) = open_live().await;
        let forms = open_pair(&mut h, &mut c).await;
        h.request(
            3,
            "session/resume",
            json!({"sessionId":"session","cwd":"/tmp"}),
        )
        .await;
        attach_pair(&mut c).await;
        let child = read_pair(&mut c, second_waiting()).await;
        assert_first_withdrawn(&mut h, &mut c, forms).await;
        if cancel {
            send(
                &mut h.writer,
                json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":3}}),
            )
            .await;
        } else {
            c.reject(&child, "connection_busy");
        }
        let failed = h.frame().await;
        assert_eq!(failed["id"], 3, "{failed}");
        assert_eq!(
            failed["error"]["code"],
            if cancel { -32800 } else { -32001 }
        );
        if cancel {
            c.ok(&child, live_snapshot("child", 1, &[], None));
        }
        expect_no_frames(&mut h, &mut c, 15).await;
        h.finish().await;
    }
}

async fn switch_back_to_pair(c: &mut Controls) -> Value {
    c.event("main", resume::changed("child", 11));
    let child = c.call("session.turn.get").await;
    assert_eq!(child["params"]["branchId"], "child");
    c.event("main", resume::changed("main", 12));
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":12,
        "turn":{"sequence":9,"turnId":"turn","ended":false}}),
    )
    .await;
    c.answer(
        "session.history",
        page(
            12,
            json!([batch_event(
                10,
                "b1",
                "r1",
                json!([ask("q1", "First?"), ask("q2", "Second?")])
            )]),
        ),
    )
    .await;
    c.answer(
        "session.question.pending",
        json!({"branchId":"main","through":12,"batches":[{
            "eventId":"b1","sequence":10,"requestId":"r1","calls":[ask("q2", "Second?")]
        }]}),
    )
    .await;
    c.reject(&child, "connection_busy");
    let read = c.call(TOOL_LIVE_FEATURE).await;
    assert_eq!(read["params"]["branchId"], "main");
    read
}

#[tokio::test]
async fn live_read_from_superseded_switch_cannot_withdraw_forms() {
    let (mut h, mut c) = open_live().await;
    let forms = open_pair(&mut h, &mut c).await;
    let old = switch_back_to_pair(&mut c).await;
    c.event("main", resume::changed("child", 13));
    let current = c.call("session.turn.get").await;
    assert_eq!(current["params"]["branchId"], "child");
    c.ok(&old, live_snapshot("main", 99, &[], None));
    let verify = c.call("session.branches").await;
    c.reject(&verify, "connection_busy");
    expect_no_frames(&mut h, &mut c, 10).await;
    withdraw_first(&mut h, &mut c, forms).await;
    finish_child_switch(h, c, current).await;
}

#[tokio::test]
async fn live_read_withdraws_before_switch_directory_verification() {
    let (mut h, mut c) = open_live().await;
    let forms = open_pair(&mut h, &mut c).await;
    let read = switch_back_to_pair(&mut c).await;
    c.ok(&read, second_waiting());
    let verify = c.call("session.branches").await;
    assert_first_withdrawn(&mut h, &mut c, forms).await;
    c.ok(
        &verify,
        json!({"defaultBranchId":"main","branches":[{"branchId":"main","head":12,"state":"open"}]}),
    );
    resume::reload_warning(&mut h).await;
    expect_no_frames(&mut h, &mut c, 15).await;
    h.finish().await;
}

#[tokio::test]
async fn live_read_survives_failed_reconnect_child_read_and_older_retry() {
    let (mut h, mut c) = open_live().await;
    let forms = open_pair(&mut h, &mut c).await;
    c.frames.send(json!("restarted")).unwrap();
    let mut cancelled = Vec::new();
    for _ in 0..2 {
        let frame = h.frame().await;
        assert_eq!(frame["method"], "$/cancel_request");
        cancelled.push(frame["params"]["requestId"].clone());
    }
    assert!(forms.iter().all(|form| cancelled.contains(&form["id"])));
    assert_eq!(c.next_method().await, "reconnected");
    for retry in [false, true] {
        attach_pair(&mut c).await;
        c.answer(
            "session.question.pending",
            json!({"branchId":"child","through":2,"batches":[]}),
        )
        .await;
        if retry {
            let older = live_snapshot("main", 3, &[("r1", "q1"), ("r1", "q2")], None);
            let child = read_pair(&mut c, older).await;
            c.ok(&child, live_snapshot("child", 1, &[], None));
        } else {
            let child = read_pair(&mut c, second_waiting()).await;
            c.reject(&child, "connection_busy");
        }
    }
    c.answer("session.history", page(10, json!([]))).await;
    for kind in ["session_info_update", "config_option_update"] {
        assert_eq!(h.frame().await["params"]["update"]["sessionUpdate"], kind);
    }
    let form = h.frame().await;
    assert_eq!(form["method"], FORM, "{form}");
    assert_eq!(
        form["params"]["toolCallId"],
        forms[1]["params"]["toolCallId"]
    );
    assert_ne!(form["id"], forms[1]["id"]);
    expect_no_frames(&mut h, &mut c, 15).await;
    h.finish().await;
}

#[tokio::test]
async fn held_withdrawal_cancels_only_the_missing_form_during_switch() {
    let (mut h, mut c) = open_live().await;
    let forms = open_pair(&mut h, &mut c).await;
    c.event("main", resume::changed("child", 11));
    let read = c.call("session.turn.get").await;
    withdraw_first(&mut h, &mut c, forms).await;
    finish_child_switch(h, c, read).await;
}

#[tokio::test]
async fn held_withdrawal_cancels_only_the_missing_form_during_resume() {
    let (mut h, mut c) = open_live().await;
    let forms = open_pair(&mut h, &mut c).await;
    let read = resume::begin(&mut h, &mut c, 3).await;
    withdraw_first(&mut h, &mut c, forms).await;
    send_live(&c, live_snapshot("main", 5, &[], None));
    expect_no_frames(&mut h, &mut c, 15).await;
    c.reject(&read, "failed");
    let error = h.frame().await;
    assert_eq!(error["id"], 3);
    assert_eq!(error["error"]["code"], -32001);
    h.state("running").await;
    expect_no_frames(&mut h, &mut c, 16).await;
    h.finish().await;
}

#[tokio::test]
async fn held_withdrawal_prevents_reopening_a_rejected_answer_during_switch() {
    let (mut h, mut c) = open_live().await;
    let form = open_waiting_question(&mut h, &mut c).await;
    send(
        &mut h.writer,
        json!({"jsonrpc":"2.0","id":form["id"],"result":{"action":"accept","content":{"q0":"Yes"}}}),
    )
    .await;
    let answer = c.call("session.question.respond").await;
    c.event("main", resume::changed("child", 11));
    let read = c.call("session.turn.get").await;
    send_live(&c, live_snapshot("main", 2, &[], None));
    expect_no_frames(&mut h, &mut c, 11).await;
    c.reject_answer(&answer, "question_not_pending").await;
    expect_no_frames(&mut h, &mut c, 12).await;
    finish_child_switch(h, c, read).await;
}

async fn finish_child_switch(mut h: Harness, mut c: Controls, read: Value) {
    c.ok(&read, json!({"branchId":"child","through":2,"turn":null}));
    c.answer("session.history", page(2, json!([]))).await;
    c.answer(
        "session.question.pending",
        json!({"branchId":"child","through":2,"batches":[]}),
    )
    .await;
    c.answer(TOOL_LIVE_FEATURE, live_snapshot("child", 0, &[], None))
        .await;
    c.directory("child").await;
    loop {
        let frame = h.frame().await;
        assert_ne!(frame["method"], FORM);
        if frame["params"]["update"]["state"] == "idle" {
            break;
        }
    }
    resume::reload_warning(&mut h).await;
    expect_no_frames(&mut h, &mut c, 17).await;
    h.finish().await;
}

#[tokio::test]
async fn rejected_v2_question_answer_reopens_form_while_still_waiting() {
    let (mut h, mut c) = open_live().await;
    let first = open_waiting_question(&mut h, &mut c).await;

    send(
        &mut h.writer,
        json!({"jsonrpc":"2.0","id":first["id"],"result":{"action":"accept","content":{"q0":"Yes"}}}),
    )
    .await;
    let first_answer = c.call("session.question.respond").await;
    assert_eq!(first_answer["params"]["callId"], "q1");
    c.reject(&first_answer, "connection_busy");

    let second = h.frame().await;
    assert_eq!(second["method"], FORM);
    assert_ne!(second["id"], first["id"]);
    expect_no_frames(&mut h, &mut c, 3).await;

    send(
        &mut h.writer,
        json!({"jsonrpc":"2.0","id":second["id"],"result":{"action":"accept","content":{"q0":"No"}}}),
    )
    .await;
    let second_answer = c.call("session.question.respond").await;
    assert_eq!(second_answer["params"]["callId"], "q1");
    c.ok(&second_answer, json!({}));

    send_live(&c, live_snapshot("main", 2, &[], None));
    c.event("main", batch_result(11, "b1", "r1", &["q1"]));
    h.state("running").await;
    assert_eq!(h.frame().await["params"]["update"]["status"], "completed");
    c.event("main", turn("turn", 12, Some("end_turn")));
    h.state("idle").await;
    h.finish().await;
}

#[tokio::test]
async fn rejected_v2_question_answer_does_not_reopen_after_withdrawal() {
    let (mut h, mut c) = open_live().await;
    let form = open_waiting_question(&mut h, &mut c).await;

    send(
        &mut h.writer,
        json!({"jsonrpc":"2.0","id":form["id"],"result":{"action":"accept","content":{"q0":"Yes"}}}),
    )
    .await;
    let answer = c.call("session.question.respond").await;
    assert_eq!(answer["params"]["callId"], "q1");

    send_live(&c, live_snapshot("main", 2, &[], None));
    expect_no_frames(&mut h, &mut c, 3).await;

    c.reject_answer(&answer, "connection_busy").await;
    expect_no_frames(&mut h, &mut c, 4).await;
    h.finish().await;
}

#[tokio::test]
async fn reconnect_to_server_missing_tool_live_fails_connection() {
    let (mut h, mut c) = open_live().await;
    let form = open_waiting_question(&mut h, &mut c).await;

    c.frames.send(json!("missing-tool-live")).unwrap();
    let withdrawn = h.frame().await;
    assert_eq!(withdrawn["method"], "$/cancel_request");
    assert_eq!(withdrawn["params"]["requestId"], form["id"]);
    assert_eq!(c.next_method().await, "reconnected");

    let error = timeout_at(h.deadline, &mut h.finished)
        .await
        .expect("gateway fails before deadline")
        .unwrap()
        .unwrap_err();
    assert!(error.to_string().contains("daemon_unavailable"), "{error}");
    let _ = h.read_until_close().await;
    assert!(
        c.methods.try_recv().is_err(),
        "gateway must not keep retrying attach after missing capability"
    );
    drop(c);
    h.dispose().await;
    h.root.shutdown().await.unwrap();
    timeout_at(h.deadline, h.server).await.unwrap().unwrap();
}

#[tokio::test]
async fn switch_snapshot_ignores_unrelated_other_branch_event() {
    let (mut h, mut c) = open_live().await;
    c.event("main", resume::changed("child", 9));
    c.answer(
        "session.turn.get",
        json!({"branchId":"child","through":2,"turn":{"sequence":1,"turnId":"turn","ended":false}}),
    )
    .await;
    c.answer(
        "session.history",
        page(
            2,
            json!([batch_event(
                2,
                "cb",
                "cr",
                json!([{"id":"read","name":"read","input":{}}, ask("cq", "Question?")])
            )]),
        ),
    )
    .await;
    c.answer(
        "session.question.pending",
        json!({"branchId":"child","through":2,"batches":[
            {"eventId":"cb","sequence":2,"requestId":"cr","calls":[ask("cq", "Question?")]}
        ]}),
    )
    .await;
    let read = c.call(TOOL_LIVE_FEATURE).await;
    c.event("main", turn("unrelated", 10, None));
    send_live(
        &c,
        live_snapshot(
            "child",
            7,
            &[("cr", "cq")],
            Some(("cr", "cb", &[("read", "ended"), ("cq", "pending")])),
        ),
    );
    c.ok(
        &read,
        live_snapshot(
            "child",
            6,
            &[("cr", "cq")],
            Some(("cr", "cb", &[("read", "active"), ("cq", "pending")])),
        ),
    );
    c.directory("child").await;

    let mut states = Vec::new();
    loop {
        let frame = h.frame().await;
        if frame["method"] == FORM {
            break;
        }
        if let Some(state) = frame["params"]["update"]["state"].as_str() {
            states.push(state.to_owned());
        }
    }
    assert_eq!(states, ["requires_action"]);
    h.finish().await;
}
