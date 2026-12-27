use super::*;

impl Controls {
    async fn unseen(&mut self, branch: &str) {
        self.directory(branch).await;
        let lookup = self.call("session.input_lookup").await;
        assert_eq!(lookup["params"]["includeEnded"], true);
        self.ok(&lookup, json!({"status":"unknown"}));
    }

    async fn call(&mut self, method: &str) -> Value {
        let f = timeout_at(self.deadline, self.native.recv())
            .await
            .unwrap_or_else(|_| panic!("waiting for {method}"))
            .unwrap();
        assert_eq!(f["method"], method, "{f}");
        f
    }
    fn ok(&self, f: &Value, result: Value) {
        self.frames
            .send(json!({"jsonrpc":"2.0","id":f["id"],"result":result}))
            .unwrap();
    }
    fn reject(&self, f: &Value, reason: &str) {
        self.frames.send(json!({"jsonrpc":"2.0","id":f["id"],"error":{"code":-32000,"message":reason,"data":{"appError":reason}}})).unwrap();
    }
    fn event(&self, branch: &str, event: Value) {
        self.frames.send(json!({"jsonrpc":"2.0","method":"session.event","params":{"sessionId":"session","branchId":branch,"event":event}})).unwrap();
    }
    async fn answer(&mut self, method: &str, result: Value) {
        let call = self.call(method).await;
        self.ok(&call, result);
    }
    async fn directory(&mut self, branch: &str) {
        self.answer("session.branches",json!({"defaultBranchId":branch,"branches":[{"branchId":branch,"head":8,"state":"open"}]})).await;
    }
    async fn attach(&mut self, branch: &str) {
        self.answer(
            "session.attach",
            json!({"sequence":8,"model":{"providerId":"test","modelId":"model"}}),
        )
        .await;
        self.directory(branch).await;
        self.answer("session.history", page(8, json!([]))).await;
        self.answer(
            "session.turn.get",
            json!({"branchId":branch,"through":8,"turn":null,"output":null}),
        )
        .await;
    }
}

fn page(through: u64, events: Value) -> Value {
    json!({"events":events,"through":through,"nextAfter":through,"done":true})
}
fn input(call: &Value, id: &str, seq: u64) -> Value {
    json!({"id":id,"sequence":seq,"create_at":1,"type":"input","name":"message","data":{"submission_id":call["params"]["submissionId"],"user":{"content":[{"type":"text","text":"hello"}]}}})
}
fn terminal(id: &str, seq: u64, name: &str) -> Value {
    json!({"id":format!("event-{seq}"),"sequence":seq,"create_at":1,"type":"input","name":name,"data":{"input_id":id}})
}
async fn open(restored: bool) -> (Harness, Controls) {
    let (mut h, mut c) = start_with(Daemon::Script, true, 64 * 1024, String::new()).await;
    let init = h
        .initialize(
            1,
            json!({"protocolVersion":2,"info":{"name":"client","version":"1"}}),
        )
        .await;
    assert_eq!(init["result"]["protocolVersion"], 2, "{init}");
    if restored {
        h.request(
            2,
            "_test/attach",
            json!({"sessionId":"session","cwd":"/tmp"}),
        )
        .await;
    } else {
        h.request(2, "session/new", json!({"cwd":"/tmp"})).await;
        c.answer("session.create", json!({"sessionId":"session"}))
            .await;
    }
    c.attach("main").await;
    let opened = h.reply(2).await;
    assert_eq!(opened["result"]["sessionId"], "session", "{opened}");
    (h, c)
}
impl Harness {
    async fn prompt(&mut self, id: u64, key: &str) {
        self.request(id,"session/prompt",json!({"sessionId":"session","idempotencyKey":key,"prompt":[{"type":"text","text":"hello"}]})).await;
    }
    async fn cancel(&mut self) {
        send(
            &mut self.writer,
            json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"session"}}),
        )
        .await;
    }
    async fn answer(&mut self, id: u64) -> Value {
        loop {
            let f = self.frame().await;
            if f["method"] == "session/update" {
                continue;
            }
            assert_eq!(f["id"], id, "{f}");
            return f;
        }
    }
}

#[tokio::test]
async fn release_before_submit_reply_wins_request_cancellation_and_stop_without_a_turn() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "key").await;
    c.unseen("main").await;
    let submit = c.call("session.submit").await;
    assert_eq!(submit["params"]["requireDefault"], true);
    let event = input(&submit, "one", 9);
    c.event("main", event.clone());
    c.event("main", terminal("one", 10, "applied"));
    send(
        &mut h.writer,
        json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":3}}),
    )
    .await;
    assert_eq!(h.answer(3).await["result"]["messageId"], "one");
    c.ok(&submit, json!({"event":event}));
    h.cancel().await;
    h.prompt(4, "next").await;
    let mut stop = timeout_at(c.deadline, c.native.recv())
        .await
        .unwrap()
        .unwrap();
    if stop["method"] == "session.input.withdraw" {
        c.ok(&stop, json!({"status":"notHeld"}));
        stop = c.call("session.stop").await;
    }
    assert_eq!(stop["method"], "session.stop");
    c.ok(&stop, json!({}));
    c.unseen("main").await;
    let next = c.call("session.submit").await;
    let event = input(&next, "two", 11);
    c.ok(&next, json!({"event":event}));
    c.event("main", terminal("two", 12, "applied"));
    assert_eq!(h.answer(4).await["result"]["messageId"], "two");
    h.shutdown().await;
    for frame in h.read_until_close().await {
        assert_eq!(frame["method"], "session/update", "{frame}");
    }
    h.finish().await;
}

#[tokio::test]
async fn default_switch_retries_only_once_and_close_failure_unblocks_prompts() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "key").await;
    c.unseen("main").await;
    let submit = c.call("session.submit").await;
    c.reject(&submit, "branch_not_default");
    c.directory("other").await;
    c.answer("session.input_lookup", json!({"status":"unknown"}))
        .await;
    let retry = c.call("session.submit").await;
    assert_eq!(retry["params"]["branchId"], "other");
    assert_eq!(
        retry["params"]["submissionId"],
        submit["params"]["submissionId"]
    );
    c.reject(&retry, "branch_not_default");
    c.directory("main").await;
    c.answer("session.input_lookup", json!({"status":"unknown"}))
        .await;
    assert_eq!(h.answer(3).await["error"]["code"], -32001);
    h.request(4, "session/close", json!({"sessionId":"session"}))
        .await;
    let close = c.call("session.close").await;
    c.reject(&close, "busy");
    assert_eq!(h.answer(4).await["error"]["code"], -32001);
    h.prompt(5, "after").await;
    c.unseen("other").await;
    let after = c.call("session.submit").await;
    c.event("other", input(&after, "new", 9));
    c.event("other", terminal("new", 10, "applied"));
    assert_eq!(h.answer(5).await["result"]["messageId"], "new");
    c.ok(&after, json!({"event":input(&after,"new",9)}));
    h.finish().await;
}

#[tokio::test]
async fn failed_lookup_is_not_cached_and_old_branch_notifications_release_the_queue() {
    let (mut h, mut c) = open(true).await;
    h.prompt(3, "key").await;
    c.directory("main").await;
    let lookup = c.call("session.input_lookup").await;
    c.reject(&lookup, "busy");
    assert_eq!(h.answer(3).await["error"]["code"], -32001);
    h.prompt(4, "key").await;
    c.answer(
        "session.branches",
        json!({"defaultBranchId":"main","branches":[{"branchId":"old","state":"open","head":10}]}),
    )
    .await;
    let retry = c.call("session.input_lookup").await;
    assert_eq!(
        lookup["params"]["submissionId"],
        retry["params"]["submissionId"]
    );
    c.ok(
        &retry,
        json!({"status":"accepted","event":input(&retry,"old-msg",9)}),
    );
    let history = c.call("session.history").await;
    c.event("old", terminal("old-msg", 10, "applied"));
    c.ok(&history, page(9, json!([])));
    assert_eq!(h.answer(4).await["result"]["messageId"], "old-msg");
    h.prompt(5, "key").await;
    assert_eq!(h.answer(5).await["result"]["messageId"], "old-msg");
    h.finish().await;
}

fn turn(id: &str, seq: u64, reason: Option<&str>) -> Value {
    let (name, data) = match reason {
        None => ("start", json!({"turn_id":id})),
        Some(reason) => (
            "end",
            json!({"turn_id":id,"status":if reason=="cancelled"{"cancelled"}else{"completed"},"reason":reason}),
        ),
    };
    json!({"id":format!("{id}-{seq}"),"sequence":seq,"create_at":1,"type":"turn","name":name,"data":data})
}

impl Harness {
    async fn state(&mut self, state: &str) -> Value {
        loop {
            let frame = self.frame().await;
            assert_eq!(frame["method"], "session/update", "{frame}");
            let update = &frame["params"]["update"];
            if update["sessionUpdate"] == "state_update" {
                assert_eq!(update["state"], state, "{update}");
                return update.clone();
            }
        }
    }
}

#[tokio::test]
async fn late_stop_and_old_end_do_not_finish_the_following_turn() {
    for end_first in [true, false] {
        let (mut h, mut c) = open(false).await;
        c.event("main", turn("a", 9, None));
        h.state("running").await;
        h.cancel().await;
        let stop = c.call("session.stop").await;
        h.prompt(3, "next").await;
        if end_first {
            c.event("main", turn("a", 10, Some("cancelled")));
            assert_eq!(h.state("idle").await["stopReason"], "cancelled");
        } else {
            c.ok(&stop, json!({}));
        }
        h.request(4, "session/list", json!({})).await;
        c.answer("session.list", json!([])).await;
        h.answer(4).await;
        if end_first {
            c.ok(&stop, json!({}));
        } else {
            c.event("main", turn("a", 10, Some("cancelled")));
            assert_eq!(h.state("idle").await["stopReason"], "cancelled");
        }
        c.unseen("main").await;
        let submit = c.call("session.submit").await;
        let event = input(&submit, "next", 11);
        c.event("main", event.clone());
        c.event("main", terminal("next", 12, "applied"));
        c.ok(&submit, json!({"event":event}));
        assert_eq!(h.answer(3).await["result"]["messageId"], "next");
        c.event("main", turn("b", 13, None));
        h.state("running").await;
        c.event("main", turn("a", 10, Some("cancelled")));
        c.event("main", turn("b", 15, Some("output_limit")));
        assert_eq!(h.state("idle").await["stopReason"], "max_tokens");
        h.finish().await;
    }
}

#[tokio::test]
async fn submitted_or_held_prompts_reconcile_on_the_original_branch() {
    for (instance, branch, held) in [
        ("fixture", "main", false),
        ("fixture", "other", true),
        ("replacement", "main", true),
        ("replacement", "other", false),
    ] {
        let (mut h, mut c) = open(false).await;
        h.prompt(3, "key").await;
        c.unseen("main").await;
        let first = c.call("session.submit").await;
        let event = input(&first, "original", 9);
        if held {
            c.event("main", event.clone());
            c.ok(&first, json!({"event":event}));
            c.event("main", turn("prior", 10, None));
            h.state("running").await;
        }
        c.frames.send(json!(instance)).unwrap();
        if held && branch == "main" {
            c.answer(
                "session.attach",
                json!({"sequence":11,"model":{"providerId":"test","modelId":"model"}}),
            )
            .await;
            c.directory(branch).await;
            c.answer("session.history",json!({"through":11,"nextBefore":1,"nextAfter":11,"events":[turn("prior",11,Some("done"))]})).await;
            c.answer(
                "session.turn.get",
                json!({"branchId":branch,"through":11,"turn":null}),
            )
            .await;
            assert_eq!(h.state("idle").await["stopReason"], "end_turn");
        } else {
            c.attach(branch).await;
        }
        if branch == "other" {
            c.answer("session.branches",json!({"defaultBranchId":"other","branches":[{"branchId":"other","state":"open","head":8},{"branchId":"main","state":"open","head":11}]})).await;
            c.answer("session.input_lookup", json!({"status":"unknown"}))
                .await;
        } else {
            c.directory("main").await;
        }
        let lookup = c.call("session.input_lookup").await;
        assert_eq!(lookup["params"]["branchId"], "main");
        assert_eq!(
            lookup["params"]["submissionId"],
            first["params"]["submissionId"]
        );
        c.ok(&lookup, json!({"status":"accepted","event":event}));
        let history = c.call("session.history").await;
        assert_eq!(history["params"]["after"], 9);
        if branch == "other" {
            c.ok(&history, page(10, json!([])));
            c.event("main", terminal("original", 11, "applied"));
        } else {
            c.ok(
                &history,
                page(11, json!([terminal("original", 11, "applied")])),
            );
        }
        assert_eq!(h.answer(3).await["result"]["messageId"], "original");
        h.prompt(4, "key").await;
        assert_eq!(h.answer(4).await["result"]["messageId"], "original");
        h.finish().await;
    }
}

#[tokio::test]
async fn unknown_submission_waits_for_the_same_instance_and_resubmits_only_on_replacement() {
    for instance in ["fixture", "replacement"] {
        let (mut h, mut c) = open(false).await;
        h.prompt(3, "key").await;
        c.unseen("main").await;
        let first = c.call("session.submit").await;
        c.frames.send(json!(instance)).unwrap();
        c.attach("main").await;
        c.directory("main").await;
        c.answer("session.input_lookup", json!({"status":"unknown"}))
            .await;
        if instance == "fixture" {
            c.directory("main").await;
            c.answer(
                "session.input_lookup",
                json!({"status":"accepted","event":input(&first,"one",9)}),
            )
            .await;
            c.answer(
                "session.history",
                page(10, json!([terminal("one", 10, "applied")])),
            )
            .await;
        } else {
            let retry = c.call("session.submit").await;
            assert_eq!(
                retry["params"]["submissionId"],
                first["params"]["submissionId"]
            );
            let event = input(&retry, "one", 9);
            c.ok(&retry, json!({"event":event}));
            c.event("main", terminal("one", 10, "applied"));
        }
        assert_eq!(h.answer(3).await["result"]["messageId"], "one");
        h.finish().await;
    }
}

#[tokio::test]
async fn interrupted_withdrawal_distinguishes_deletion_from_release_before_deletion() {
    for applied in [false, true] {
        let (mut h, mut c) = open(false).await;
        h.prompt(3, "key").await;
        c.unseen("main").await;
        let first = c.call("session.submit").await;
        let event = input(&first, "old", 9);
        c.event("main", event.clone());
        c.ok(&first, json!({"event":event}));
        send(
            &mut h.writer,
            json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":3}}),
        )
        .await;
        c.call("session.input.withdraw").await;
        c.frames.send(json!("fixture")).unwrap();
        c.attach("main").await;
        c.directory("main").await;
        c.answer(
            "session.input_lookup",
            json!({"status":"accepted","event":event}),
        )
        .await;
        let history = c.call("session.history").await;
        if applied {
            c.ok(
                &history,
                page(
                    11,
                    json!([
                        terminal("old", 10, "applied"),
                        terminal("old", 11, "deleted")
                    ]),
                ),
            );
            assert_eq!(h.answer(3).await["result"]["messageId"], "old");
        } else {
            c.ok(&history, page(10, json!([terminal("old", 10, "deleted")])));
            assert_eq!(h.answer(3).await["error"]["code"], -32800);
            h.prompt(4, "key").await;
            c.unseen("main").await;
            let retry = c.call("session.submit").await;
            assert_ne!(
                retry["params"]["submissionId"],
                first["params"]["submissionId"]
            );
            c.ok(&retry, json!({"event":input(&retry,"new",11)}));
            c.event("main", terminal("new", 12, "applied"));
            assert_eq!(h.answer(4).await["result"]["messageId"], "new");
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn retry_during_withdrawal_keeps_the_next_slot_after_a_rejection() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "key").await;
    c.unseen("main").await;
    let first = c.call("session.submit").await;
    c.event("main", input(&first, "old", 9));
    c.ok(&first, json!({"event":input(&first,"old",9)}));
    send(
        &mut h.writer,
        json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":3}}),
    )
    .await;
    h.prompt(4, "key").await;
    let withdraw = c.call("session.input.withdraw").await;
    assert_eq!(withdraw["params"]["inputId"], "old");
    c.ok(&withdraw, json!({"status":"deleted","sequence":10}));
    assert_eq!(h.answer(3).await["error"]["code"], -32800);
    c.unseen("main").await;
    let retry = c.call("session.submit").await;
    assert_ne!(
        retry["params"]["submissionId"],
        first["params"]["submissionId"]
    );
    c.reject(&retry, "input_blocked");
    assert_eq!(h.answer(4).await["error"]["code"], -32001);
    h.prompt(5, "key").await;
    c.unseen("main").await;
    let again = c.call("session.submit").await;
    assert_eq!(
        again["params"]["submissionId"],
        retry["params"]["submissionId"]
    );
    c.event("main", input(&again, "new", 11));
    c.event("main", terminal("new", 12, "applied"));
    c.ok(&again, json!({"event":input(&again,"new",11)}));
    assert_eq!(h.answer(5).await["result"]["messageId"], "new");
    h.finish().await;
}

#[tokio::test]
async fn only_v2_requires_receipts_for_ended_branches() {
    for v2 in [false, true] {
        let (mut h, _controls) =
            start_with(Daemon::NoEndedLookup, v2, 64 * 1024, String::new()).await;
        let frame = h
            .initialize(
                1,
                json!({"protocolVersion":2,"info":{"name":"client","version":"1"}}),
            )
            .await;
        if v2 {
            assert_eq!(frame["error"]["code"], -32001, "{frame}");
        } else {
            assert_eq!(frame["result"]["protocolVersion"], 1, "{frame}");
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn release_while_checking_a_withdrawal_does_not_wait_for_an_absent_turn() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "key").await;
    c.unseen("main").await;
    let submitted = c.call("session.submit").await;
    c.event("main", input(&submitted, "one", 9));
    c.ok(&submitted, json!({"event":input(&submitted,"one",9)}));
    h.cancel().await;
    c.answer("session.input.withdraw", json!({"status":"notHeld"}))
        .await;
    c.directory("main").await;
    c.answer(
        "session.input_lookup",
        json!({"status":"accepted","event":input(&submitted,"one",9)}),
    )
    .await;
    c.answer(
        "session.history",
        page(10, json!([terminal("one", 10, "applied")])),
    )
    .await;
    let frame = h.frame().await;
    assert_eq!(
        frame["params"]["update"]["sessionUpdate"], "user_message",
        "{frame}"
    );
    assert_eq!(frame["params"]["update"]["messageId"], "one");
    assert_eq!(h.answer(3).await["result"]["messageId"], "one");
    h.prompt(4, "later").await;
    c.answer("session.stop", json!({})).await;
    c.unseen("main").await;
    let next = c.call("session.submit").await;
    c.event("main", input(&submitted, "one", 9));
    c.event("main", terminal("one", 10, "applied"));
    c.event("main", input(&next, "later", 11));
    c.event("main", terminal("later", 12, "applied"));
    c.ok(&next, json!({"event":input(&next,"later",11)}));
    let frame = h.frame().await;
    assert_eq!(frame["params"]["update"]["messageId"], "later", "{frame}");
    assert_eq!(h.answer(4).await["result"]["messageId"], "later");
    h.finish().await;
}

#[tokio::test]
async fn old_branch_deletion_wakes_stop_before_withdraw_reply() {
    let (mut h, mut c) = open(true).await;
    c.event("main", turn("running", 9, None));
    h.state("running").await;
    h.prompt(3, "old").await;
    c.answer(
        "session.branches",
        json!({"defaultBranchId":"main","branches":[{"branchId":"old","state":"open","head":9}]}),
    )
    .await;
    let lookup = c.call("session.input_lookup").await;
    c.ok(
        &lookup,
        json!({"status":"accepted","event":input(&lookup,"held",9)}),
    );
    c.answer("session.history", page(9, json!([]))).await;
    h.unkeyed(5, "/usage").await;
    h.answer(5).await;
    h.cancel().await;
    let withdraw = c.call("session.input.withdraw").await;
    assert_eq!(withdraw["params"]["branchId"], "old");
    h.request(
        4,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"hello"}]}),
    )
    .await;
    c.event("old", terminal("held", 10, "deleted"));
    assert_eq!(h.answer(3).await["error"]["code"], -32800);
    let stop = c.call("session.stop").await;
    assert_eq!(stop["params"]["branchId"], "main");
    c.ok(&withdraw, json!({"status":"deleted","sequence":10}));
    c.ok(&stop, json!({}));
    c.event("main", turn("running", 10, Some("cancelled")));
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    let next = c.call("session.submit").await;
    c.ok(&next, json!({"event":input(&next,"after",11)}));
    c.event("main", terminal("after", 12, "applied"));
    assert_eq!(h.answer(4).await["result"]["messageId"], "after");
    h.finish().await;
}

#[tokio::test]
async fn interrupted_submission_checks_the_receipt_before_answering() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "interrupted").await;
    c.unseen("main").await;
    let submit = c.call("session.submit").await;
    c.reject(&submit, "operation_interrupted");
    tokio::select! {
        frame=h.frame()=>panic!("answered before confirming submission: {frame}"),
        ()=c.directory("main")=>{}
    }
    let lookup = c.call("session.input_lookup").await;
    assert_eq!(
        lookup["params"]["submissionId"],
        submit["params"]["submissionId"]
    );
    c.ok(
        &lookup,
        json!({"status":"accepted","event":input(&submit,"written",9)}),
    );
    c.answer(
        "session.history",
        page(10, json!([terminal("written", 10, "applied")])),
    )
    .await;
    assert_eq!(h.answer(3).await["result"]["messageId"], "written");
    h.prompt(4, "blocked").await;
    c.unseen("main").await;
    let blocked = c.call("session.submit").await;
    c.reject(&blocked, "input_blocked");
    assert_eq!(
        h.answer(4).await["error"]["data"]["nativeAppError"],
        "input_blocked"
    );
    h.finish().await;
}

#[tokio::test]
async fn new_session_rechecks_an_uncertain_key_before_retrying() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "uncertain").await;
    c.unseen("main").await;
    let submit = c.call("session.submit").await;
    c.reject(&submit, "submission_unknown");
    c.directory("main").await;
    c.answer("session.input_lookup", json!({"status":"unknown"}))
        .await;
    assert_eq!(
        h.answer(3).await["error"]["data"]["code"],
        "submission_unknown"
    );
    h.prompt(4, "uncertain").await;
    c.directory("main").await;
    let lookup = c.call("session.input_lookup").await;
    assert_eq!(
        lookup["params"]["submissionId"],
        submit["params"]["submissionId"]
    );
    c.ok(
        &lookup,
        json!({"status":"accepted","event":input(&submit,"released",9)}),
    );
    c.answer(
        "session.history",
        page(10, json!([terminal("released", 10, "applied")])),
    )
    .await;
    assert_eq!(h.answer(4).await["result"]["messageId"], "released");
    h.prompt(5, "fresh").await;
    c.unseen("main").await;
    let fresh = c.call("session.submit").await;
    c.reject(&fresh, "session_invalid_input");
    assert_eq!(
        h.answer(5).await["error"]["data"]["nativeAppError"],
        "session_invalid_input"
    );
    h.finish().await;
}

fn compacting(seq: u64) -> Value {
    json!({"id":"compact","sequence":seq,"create_at":1,"type":"context","name":"compaction-start",
        "data":{"trigger":"manual","strategy":"summary","through":seq-1,"command":seq-1}})
}

fn compacted(seq: u64, start: u64, status: &str) -> Value {
    let (kind, data) = match status {
        "completed" => ("display", json!({"start":start,"strategy":"summary"})),
        "failed" => (
            "context",
            json!({"start":start,"through":start-1,"status":"failed","error":"compaction failed"}),
        ),
        "cancelled" => (
            "context",
            json!({"start":start,"through":start-1,"status":"cancelled","reason":"stopped"}),
        ),
        _ => unreachable!(),
    };
    json!({"id":"settled","sequence":seq,"create_at":1,"type":kind,"name":"compaction","data":data})
}

#[tokio::test]
async fn overlapping_work_reports_the_strongest_reason_once_then_resets() {
    for (turn_result, compact_result, compact_first, expected) in [
        ("failed", "completed", false, "error"),
        ("failed", "cancelled", false, "error"),
        ("cancelled", "completed", false, "cancelled"),
        ("cancelled", "failed", true, "error"),
        ("done", "cancelled", true, "cancelled"),
    ] {
        let (mut h, c) = open(false).await;
        c.event("main", turn("a", 9, None));
        h.state("running").await;
        c.event("main", compacting(10));
        let mut end = turn("a", if compact_first { 12 } else { 11 }, Some(turn_result));
        if turn_result == "failed" {
            end["data"] = json!({"turn_id":"a","status":"failed","error":"turn failed"});
        }
        if compact_first {
            c.event("main", compacted(11, 10, compact_result));
            c.event("main", end);
        } else {
            c.event("main", end);
            c.event("main", compacted(12, 10, compact_result));
        }
        let idle = h.state("idle").await;
        assert_eq!(idle["stopReason"], expected, "{idle}");
        if expected == "error" {
            assert_eq!(
                idle["error"]["message"],
                if turn_result == "failed" {
                    "turn failed"
                } else {
                    "compaction failed"
                }
            );
        }
        c.event("main", turn("b", 13, None));
        c.event("main", turn("b", 14, Some("done")));
        h.state("running").await;
        assert_eq!(h.state("idle").await["stopReason"], "end_turn");
        h.finish().await;
    }
}

#[tokio::test]
async fn reconnect_finds_compaction_outside_the_window_and_releases_stop() {
    for (instance, outcome) in [
        ("fixture", Some("failed")),
        ("replacement", None),
        ("fixture", None),
    ] {
        let (mut h, mut c) = open(false).await;
        c.event("main", compacting(9));
        h.state("running").await;
        let ongoing = instance == "fixture" && outcome.is_none();
        if !ongoing {
            h.cancel().await;
            c.answer("session.stop", json!({})).await;
            h.request(3, "session/list", json!({})).await;
            c.answer("session.list", json!([])).await;
            h.answer(3).await;
        }
        c.frames.send(json!(instance)).unwrap();
        c.answer(
            "session.attach",
            json!({"sequence":20,"model":{"providerId":"test","modelId":"model"}}),
        )
        .await;
        c.directory("main").await;
        c.answer("session.history", page(20, json!([]))).await;
        c.answer(
            "session.turn.get",
            json!({"branchId":"main","through":20,"turn":null,"output":null}),
        )
        .await;
        let history = tokio::select! {
            frame=h.frame()=>panic!("recovered without checking the omitted compaction: {frame}"),
            history=c.call("session.history")=>history,
        };
        assert_eq!(history["params"]["after"], 9);
        assert_eq!(history["params"]["through"], 20);
        let events: Vec<_> = outcome
            .map(|status| compacted(10, 9, status))
            .into_iter()
            .collect();
        c.ok(&history, page(20, json!(events)));
        if ongoing {
            loop {
                let frame = h.frame().await;
                let update = &frame["params"]["update"]["sessionUpdate"];
                assert_ne!(update, "state_update", "{frame}");
                if update == "config_option_update" {
                    break;
                }
            }
            c.event("main", compacted(21, 9, "cancelled"));
        }
        let idle = h.state("idle").await;
        assert_eq!(
            idle["stopReason"],
            if outcome.is_some() {
                "error"
            } else {
                "cancelled"
            }
        );
        h.request(
            4,
            "session/prompt",
            json!({"sessionId":"session","prompt":[{"type":"text","text":"next"}]}),
        )
        .await;
        let next = c.call("session.submit").await;
        c.event("main", input(&next, "next", 22));
        c.event("main", terminal("next", 23, "applied"));
        c.ok(&next, json!({"event":input(&next,"next",22)}));
        assert_eq!(h.answer(4).await["result"]["messageId"], "next");
        h.finish().await;
    }
}

impl Harness {
    async fn unkeyed(&mut self, id: u64, text: &str) {
        self.request(
            id,
            "session/prompt",
            json!({"sessionId":"session","prompt":[{"type":"text","text":text}]}),
        )
        .await;
    }
}
impl Controls {
    async fn queued(&mut self, mid: &str, seq: u64) -> Value {
        let submit = self.call("session.submit").await;
        let e = input(&submit, mid, seq);
        self.event("main", e.clone());
        self.ok(&submit, json!({"event":e}));
        e
    }
    async fn interrupted(&mut self, h: &mut Harness, e: Value) {
        let w = self.call("session.input.withdraw").await;
        assert_eq!(w["params"]["inputId"], e["id"]);
        self.reject(&w, "operation_interrupted");
        tokio::select! {
            f=h.frame()=>panic!("answered before checking withdrawal: {f}"),
            ()=self.directory("main")=>{}
        }
        self.answer(
            "session.input_lookup",
            json!({"status":"accepted","event":e}),
        )
        .await;
        self.answer("session.history", page(11, json!([]))).await;
    }
}

#[tokio::test]
async fn withdrawal_failure_keeps_the_prompt_live_and_stops_a_late_release() {
    for failed_twice in [false, true] {
        let (mut h, mut c) = open(false).await;
        c.event("main", turn("a", 9, None));
        h.state("running").await;
        h.unkeyed(3, "queued").await;
        let e = c.queued("queued", 10).await;
        h.unkeyed(5, "/usage").await;
        h.answer(5).await;
        assert_eq!(
            h.frame().await["params"]["update"]["sessionUpdate"],
            "agent_message"
        );
        h.cancel().await;
        c.interrupted(&mut h, e).await;
        let retry = c.call("session.input.withdraw").await;
        if failed_twice {
            c.reject(&retry, "service_reloading");
        } else {
            c.ok(&retry, json!({"status":"deleted","sequence":11}));
            assert_eq!(h.answer(3).await["error"]["code"], -32800);
        }
        c.answer("session.stop", json!({})).await;
        c.event("main", turn("a", 12, Some("cancelled")));
        assert_eq!(h.state("idle").await["stopReason"], "cancelled");
        if failed_twice {
            c.event("main", terminal("queued", 13, "applied"));
            assert_eq!(h.answer(3).await["result"]["messageId"], "queued");
            c.answer("session.stop", json!({})).await;
        }
        h.finish().await;
    }
}
#[tokio::test]
async fn close_attempts_every_withdrawal_before_reporting_failure() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "a").await;
    c.queued("a", 9).await;
    h.unkeyed(4, "b").await;
    let e = c.queued("b", 10).await;
    h.request(7, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    h.answer(7).await;
    h.request(5, "session/close", json!({"sessionId":"session"}))
        .await;
    c.interrupted(&mut h, e).await;
    let retry = c.call("session.input.withdraw").await;
    assert_eq!(retry["params"]["inputId"], "b");
    c.reject(&retry, "service_reloading");
    let a = c.call("session.input.withdraw").await;
    assert_eq!(a["params"]["inputId"], "a");
    c.ok(&a, json!({"status":"deleted","sequence":12}));
    assert_eq!(h.answer(3).await["error"]["code"], -32800);
    assert_eq!(h.answer(5).await["error"]["code"], -32001);
    c.event("main", terminal("b", 13, "applied"));
    assert_eq!(h.answer(4).await["result"]["messageId"], "b");
    h.request(6, "session/close", json!({"sessionId":"session"}))
        .await;
    c.answer("session.close", json!({})).await;
    c.frames
        .send(json!({"jsonrpc":"2.0","method":"session.closed","params":{"sessionId":"session"}}))
        .unwrap();
    assert_eq!(h.answer(6).await["result"], json!({}));
    h.finish().await;
}
#[tokio::test]
async fn switching_away_from_running_work_explains_the_idle_before_the_next_reply() {
    for refused in [true, false] {
        let (mut h, mut c) = open(false).await;
        c.event("main", turn("old", 9, None));
        h.state("running").await;
        h.unkeyed(3, "new").await;
        let submit = c.call("session.submit").await;
        c.reject(&submit, "branch_not_default");
        c.directory("other").await;
        c.answer("session.input_lookup", json!({"status":"unknown"}))
            .await;
        let retry = c.call("session.submit").await;
        if refused {
            c.reject(&retry, "input_blocked");
        } else {
            c.event("other", input(&retry, "new", 9));
            c.event("other", terminal("new", 10, "applied"));
            c.ok(&retry, json!({"event":input(&retry,"new",9)}));
            c.event("other", turn("new", 11, None));
        }
        let idle = h.state("idle").await;
        assert_eq!(idle["stopReason"], "error");
        assert!(
            idle["error"]["message"]
                .as_str()
                .unwrap()
                .contains("default branch")
        );
        if refused {
            assert_eq!(h.answer(3).await["error"]["code"], -32001);
        } else {
            assert_eq!(h.answer(3).await["result"]["messageId"], "new");
            h.state("running").await;
        }
        h.finish().await;
    }
}
#[tokio::test]
async fn interrupted_restore_keeps_the_original_submission_instance() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "first").await;
    let first = c.call("session.submit").await;
    c.frames.send(json!("replacement")).unwrap();
    c.call("session.attach").await;
    c.frames.send(json!("replacement")).unwrap();
    c.attach("main").await;
    c.directory("main").await;
    c.answer("session.input_lookup", json!({"status":"unknown"}))
        .await;
    let retry = c.call("session.submit").await;
    assert_eq!(
        first["params"]["submissionId"],
        retry["params"]["submissionId"]
    );
    c.event("main", input(&retry, "one", 9));
    c.event("main", terminal("one", 10, "applied"));
    c.ok(&retry, json!({"event":input(&retry,"one",9)}));
    assert_eq!(h.answer(3).await["result"]["messageId"], "one");
    h.finish().await;
}
#[tokio::test]
async fn cancelled_command_settles_before_the_next_command() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "/compact").await;
    let compact = c.call("session.context.compact").await;
    h.answer(3).await;
    h.state("running").await;
    h.cancel().await;
    let stop = c.call("session.stop").await;
    h.unkeyed(4, "/usage").await;
    c.event("main", compacting(10));
    c.event("main", compacted(11, 10, "cancelled"));
    c.reject(&compact, "compaction_cancelled");
    let first = h.frame().await;
    assert_eq!(
        first["params"]["update"]["stopReason"], "cancelled",
        "{first}"
    );
    c.ok(&stop, json!({}));
    h.answer(4).await;
    h.state("running").await;
    assert_eq!(h.state("idle").await["stopReason"], "end_turn");
    h.request(5, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    h.answer(5).await;
    h.finish().await;
}
#[tokio::test]
async fn offline_release_recovers_failure_without_a_turn_start() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "offline").await;
    let first = c.call("session.submit").await;
    c.frames.send(json!("fixture")).unwrap();
    c.answer(
        "session.attach",
        json!({"sequence":80,"model":{"providerId":"test","modelId":"model"}}),
    )
    .await;
    c.directory("main").await;
    let mut end = turn("offline", 80, Some("failed"));
    end["data"] = json!({"turn_id":"offline","status":"failed","error":"offline failure"});
    let mut events:Vec<_>=(17..80).map(|n|json!({"id":format!("text-{n}"),"sequence":n,"create_at":1,"type":"step","name":"text","data":{"turn_id":"offline","request_id":"model","delta":"output"}})).collect();
    events.push(end);
    c.answer(
        "session.history",
        json!({"through":80,"events":events,"nextBefore":17,"nextAfter":80}),
    )
    .await;
    let result = json!({"branchId":"main","through":80,"turn":{"turnId":"offline","sequence":80,"ended":true,"outcome":{"status":"failed","error":"offline failure"}}});
    c.answer("session.turn.get", result.clone()).await;
    c.answer("session.history", page(16, json!([]))).await;
    c.directory("main").await;
    c.answer(
        "session.input_lookup",
        json!({"status":"accepted","event":input(&first,"one",9)}),
    )
    .await;
    c.answer(
        "session.history",
        page(80, json!([terminal("one", 10, "applied")])),
    )
    .await;
    let mut running = false;
    let mut idle = false;
    let mut answered = false;
    while !idle || !answered {
        let f = h.frame().await;
        if f["id"] == 3 {
            assert_eq!(f["result"]["messageId"], "one");
            assert!(!answered);
            answered = true;
        }
        let update = &f["params"]["update"];
        if update["state"] == "running" {
            assert!(!running);
            running = true;
        }
        if update["state"] == "idle" {
            assert!(running);
            assert!(!idle);
            assert_eq!(update["error"]["message"], "offline failure");
            idle = true;
        }
    }
    h.finish().await;
}

#[tokio::test]
async fn old_submit_receipts_include_terminal_events_during_the_read() {
    for outcome in ["past", "applied", "deleted"] {
        let (mut h, mut c) = open(false).await;
        c.event("main", turn("busy", 12, None));
        h.state("running").await;
        h.prompt(3, "same").await;
        c.unseen("main").await;
        let submit = c.call("session.submit").await;
        let old = input(&submit, "old", 9);
        c.ok(&submit, json!({"event":old}));
        c.directory("main").await;
        c.answer(
            "session.input_lookup",
            json!({"status":"accepted","event":old}),
        )
        .await;
        let history = c.call("session.history").await;
        if outcome == "past" {
            c.ok(&history, page(12, json!([terminal("old", 10, "applied")])));
        } else {
            c.event("main", terminal("old", 13, outcome));
            c.ok(&history, page(12, json!([])));
        }
        let response = h.answer(3).await;
        if outcome == "deleted" {
            assert_eq!(response["error"]["code"], -32800);
        } else {
            assert_eq!(response["result"]["messageId"], "old");
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn ended_destination_rules_out_a_late_write_on_the_same_instance() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "first").await;
    let first = c.call("session.submit").await;
    c.frames.send(json!("fixture")).unwrap();
    c.attach("other").await;
    c.answer("session.branches",json!({"defaultBranchId":"other","branches":[{"branchId":"other","state":"open","head":8},{"branchId":"main","state":"ended","head":8}]})).await;
    for branch in ["other", "main"] {
        let lookup = c.call("session.input_lookup").await;
        assert_eq!(lookup["params"]["branchId"], branch);
        assert_eq!(lookup["params"]["includeEnded"], true);
        c.ok(&lookup, json!({"status":"unknown"}));
    }
    let retry = c.call("session.submit").await;
    assert_eq!(retry["params"]["branchId"], "other");
    assert_eq!(
        retry["params"]["submissionId"],
        first["params"]["submissionId"]
    );
    c.ok(&retry, json!({"event":input(&retry,"new",9)}));
    c.event("other", terminal("new", 10, "applied"));
    assert_eq!(h.answer(3).await["result"]["messageId"], "new");
    h.finish().await;
}

#[tokio::test]
async fn receipt_read_failures_do_not_reject_an_accepted_input() {
    for released in [false, true] {
        let (mut h, mut c) = open(false).await;
        h.unkeyed(3, "pending").await;
        let first = c.call("session.submit").await;
        c.frames.send(json!("fixture")).unwrap();
        c.attach("main").await;
        c.directory("main").await;
        c.answer(
            "session.input_lookup",
            json!({"status":"accepted","event":input(&first,"one",9)}),
        )
        .await;
        let history = c.call("session.history").await;
        if released {
            c.ok(&history, page(10, json!([terminal("one", 10, "applied")])));
            assert_eq!(h.answer(3).await["result"]["messageId"], "one");
        } else {
            c.reject(&history, "operation_interrupted");
            h.request(4, "session/list", json!({})).await;
            c.answer("session.list", json!([])).await;
            h.answer(4).await;
            c.event("main", terminal("one", 10, "applied"));
            assert_eq!(h.answer(3).await["result"]["messageId"], "one");
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn keyed_commands_keep_their_order_while_the_first_lookup_is_pending() {
    let (mut h, mut c) = open(false).await;
    for id in [3, 4] {
        h.request(id,"session/prompt",json!({"sessionId":"session","idempotencyKey":format!("key-{id}"),"prompt":[{"type":"text","text":"/usage"}]})).await;
    }
    let first = c.call("session.branches").await;
    h.request(5, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    h.answer(5).await;
    c.ok(
        &first,
        json!({"defaultBranchId":"main","branches":[{"branchId":"main","head":8,"state":"open"}]}),
    );
    c.answer("session.input_lookup", json!({"status":"unknown"}))
        .await;
    c.unseen("main").await;
    let a = h.answer(3).await;
    let b = h.answer(4).await;
    assert_ne!(a["result"]["messageId"], b["result"]["messageId"]);
    h.finish().await;
}

#[tokio::test]
async fn cancel_stops_while_lookup_or_submit_is_in_flight() {
    for submitting in [false, true] {
        let (mut h, mut c) = open(false).await;
        c.event("main", turn("active", 9, None));
        h.state("running").await;
        h.prompt(3, "key").await;
        c.directory("main").await;
        let lookup = c.call("session.input_lookup").await;
        let blocked = if submitting {
            c.ok(&lookup, json!({"status":"unknown"}));
            c.call("session.submit").await
        } else {
            lookup
        };
        h.cancel().await;
        c.answer("session.stop", json!({})).await;
        c.event("main", turn("active", 10, Some("cancelled")));
        assert_eq!(h.state("idle").await["stopReason"], "cancelled");
        if submitting {
            let e = input(&blocked, "later", 11);
            c.event("main", e.clone());
            c.event("main", terminal("later", 12, "applied"));
            c.ok(&blocked, json!({"event":e}));
            assert_eq!(h.answer(3).await["result"]["messageId"], "later");
            let mut stop = timeout_at(c.deadline, c.native.recv())
                .await
                .unwrap()
                .unwrap();
            if stop["method"] == "session.input.withdraw" {
                c.ok(&stop, json!({"status":"notHeld"}));
                stop = c.call("session.stop").await;
            }
            assert_eq!(stop["method"], "session.stop");
            c.ok(&stop, json!({}));
        } else {
            c.reject(&blocked, "service_reloading");
            assert!(h.answer(3).await["error"].is_object());
        }
        h.unkeyed(4, "new").await;
        c.queued("new", 13).await;
        c.event("main", terminal("new", 14, "applied"));
        assert_eq!(h.answer(4).await["result"]["messageId"], "new");
        h.finish().await;
    }
}

#[tokio::test]
async fn close_drains_older_inputs_despite_a_late_lookup_or_submit_error() {
    for submitting in [false, true] {
        let (mut h, mut c) = open(false).await;
        h.unkeyed(3, "held").await;
        c.queued("held", 9).await;
        h.prompt(4, "key").await;
        c.directory("main").await;
        let lookup = c.call("session.input_lookup").await;
        let blocked = if submitting {
            c.ok(&lookup, json!({"status":"unknown"}));
            c.call("session.submit").await
        } else {
            lookup
        };
        h.request(5, "session/close", json!({"sessionId":"session"}))
            .await;
        let w = c.call("session.input.withdraw").await;
        assert_eq!(w["params"]["inputId"], "held");
        c.ok(&w, json!({"status":"deleted","sequence":10}));
        assert_eq!(h.answer(3).await["error"]["code"], -32800);
        c.reject(&blocked, "operation_interrupted");
        if submitting {
            c.unseen("main").await;
        }
        assert!(h.answer(4).await["error"].is_object());
        assert_eq!(h.answer(5).await["error"]["code"], -32001);
        h.request(6, "session/close", json!({"sessionId":"session"}))
            .await;
        c.answer("session.close", json!({})).await;
        c.frames
            .send(
                json!({"jsonrpc":"2.0","method":"session.closed","params":{"sessionId":"session"}}),
            )
            .unwrap();
        assert_eq!(h.answer(6).await["result"], json!({}));
        h.finish().await;
    }
}

#[tokio::test]
async fn unkeyed_command_cannot_pass_an_earlier_lookup() {
    for text in ["hello", "/usage"] {
        let (mut h, mut c) = open(false).await;
        h.request(3,"session/prompt",json!({"sessionId":"session","idempotencyKey":"key","prompt":[{"type":"text","text":text}]})).await;
        c.directory("main").await;
        let lookup = c.call("session.input_lookup").await;
        h.unkeyed(4, "/usage").await;
        h.request(5, "session/list", json!({})).await;
        c.answer("session.list", json!([])).await;
        let barrier = h.frame().await;
        assert_eq!(barrier["id"], 5, "{barrier}");
        c.reject(&lookup, "busy");
        assert!(h.answer(3).await["error"].is_object());
        assert!(h.answer(4).await["result"]["messageId"].is_string());
        h.finish().await;
    }
}

#[tokio::test]
async fn released_before_disconnect_reports_a_missing_start_or_a_whole_gap() {
    for end_visible in [true, false] {
        let (mut h, mut c) = open(false).await;
        h.unkeyed(3, "offline").await;
        c.queued("one", 9).await;
        c.event("main", terminal("one", 10, "applied"));
        h.answer(3).await;
        c.frames.send(json!("fixture")).unwrap();
        c.answer(
            "session.attach",
            json!({"sequence":80,"model":{"providerId":"test","modelId":"model"}}),
        )
        .await;
        c.directory("main").await;
        let mut end = turn("offline", 79, Some("failed"));
        end["data"] = json!({"turn_id":"offline","status":"failed","error":"offline failure"});
        let events = if end_visible {
            vec![end.clone()]
        } else {
            vec![]
        };
        c.answer(
            "session.history",
            json!({"through":80,"nextBefore":1,"nextAfter":80,"events":events}),
        )
        .await;
        c.answer("session.turn.get",json!({"branchId":"main","through":80,"turn":{"turnId":"offline","sequence":79,"ended":true,"outcome":{"status":"failed","error":"offline failure"}}})).await;
        let gap = c.call("session.history").await;
        assert_eq!(gap["params"]["after"], 10);
        let through = if end_visible { 78 } else { 80 };
        assert_eq!(gap["params"]["through"], through);
        c.ok(
            &gap,
            page(through, if end_visible { json!([]) } else { json!([end]) }),
        );
        h.state("running").await;
        assert_eq!(h.state("idle").await["error"]["message"], "offline failure");
        h.finish().await;
    }
}

#[tokio::test]
async fn replayed_end_is_not_reported_again_after_a_second_disconnect() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "offline").await;
    let submit = c.call("session.submit").await;
    let e = input(&submit, "one", 9);
    for pass in 0..2 {
        c.frames.send(json!("fixture")).unwrap();
        c.answer(
            "session.attach",
            json!({"sequence":12,"model":{"providerId":"test","modelId":"model"}}),
        )
        .await;
        c.directory("main").await;
        c.answer(
            "session.history",
            json!({"through":12,"nextBefore":1,"nextAfter":12,"events":[e,terminal("one",10,"applied"),turn("t",11,None),turn("t",12,Some("done"))]}),
        )
        .await;
        let result = json!({"branchId":"main","through":12,"turn":{"turnId":"t","sequence":12,"ended":true,"outcome":{"status":"completed","reason":"done"}}});
        c.answer("session.turn.get", result.clone()).await;
        if pass == 0 {
            h.state("running").await;
            assert_eq!(h.state("idle").await["stopReason"], "end_turn");
        }
        c.directory("main").await;
        c.answer(
            "session.input_lookup",
            json!({"status":"accepted","event":e}),
        )
        .await;
        let history = c.call("session.history").await;
        if pass == 1 {
            c.ok(&history, page(12, json!([terminal("one", 10, "applied")])));
            loop {
                tokio::select! {
                    frame=h.frame()=>{
                        assert_ne!(frame["params"]["update"]["sessionUpdate"],"state_update","{frame}");
                        if frame["id"]==3 {assert_eq!(frame["result"]["messageId"],"one");break;}
                    }
                    q=c.call("session.turn.get")=>c.ok(&q,result.clone())
                }
            }
        }
    }
    h.request(4, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    let f = h.frame().await;
    assert_eq!(f["id"], 4, "{f}");
    h.finish().await;
}

#[tokio::test]
async fn cancelled_delivery_is_checked_once_without_resubmission_after_disconnect() {
    for instance in ["fixture", "replacement"] {
        for held in [false, true] {
            let (mut h, mut c) = open(false).await;
            h.prompt(3, "key").await;
            c.unseen("main").await;
            let first = c.call("session.submit").await;
            h.cancel().await;
            h.request(4, "session/list", json!({})).await;
            c.answer("session.list", json!([])).await;
            h.answer(4).await;
            c.frames.send(json!(instance)).unwrap();
            c.attach("main").await;
            c.directory("main").await;
            let read = c.call("session.input_lookup").await;
            assert_eq!(
                read["params"]["submissionId"],
                first["params"]["submissionId"]
            );
            if held {
                c.ok(
                    &read,
                    json!({"status":"accepted","event":input(&first,"held",9)}),
                );
                c.answer("session.history", page(9, json!([]))).await;
                let w = c.call("session.input.withdraw").await;
                assert_eq!(w["params"]["inputId"], "held");
                c.ok(&w, json!({"status":"deleted","sequence":10}));
                assert_eq!(h.answer(3).await["error"]["code"], -32800);
            } else {
                c.ok(&read, json!({"status":"unknown"}));
                assert_eq!(
                    h.answer(3).await["error"]["data"]["code"],
                    "submission_unknown"
                );
            }
            h.request(5, "session/list", json!({})).await;
            c.answer("session.list", json!([])).await;
            h.answer(5).await;
            h.finish().await;
        }
    }
}

#[tokio::test]
async fn close_can_finish_after_definitive_submit_rejection() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "request").await;
    let submit = c.call("session.submit").await;
    h.request(4, "session/close", json!({"sessionId":"session"}))
        .await;
    h.request(5, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    h.answer(5).await;
    c.reject(&submit, "input_blocked");
    assert_eq!(
        h.answer(3).await["error"]["data"]["nativeAppError"],
        "input_blocked"
    );
    c.answer("session.close", json!({})).await;
    c.frames
        .send(json!({"jsonrpc":"2.0","method":"session.closed","params":{"sessionId":"session"}}))
        .unwrap();
    assert_eq!(h.answer(4).await["result"], json!({}));
    h.finish().await;
}

#[tokio::test]
async fn second_disconnect_retires_the_previous_receipt_poll() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "first").await;
    let first = c.call("session.submit").await;
    for _ in 0..2 {
        c.frames.send(json!("fixture")).unwrap();
        c.attach("main").await;
        c.unseen("main").await;
    }
    c.directory("main").await;
    let q = c.call("session.input_lookup").await;
    assert_eq!(first["params"]["submissionId"], q["params"]["submissionId"]);
    c.ok(
        &q,
        json!({"status":"accepted","event":input(&first,"one",9)}),
    );
    c.answer(
        "session.history",
        page(10, json!([terminal("one", 10, "applied")])),
    )
    .await;
    assert_eq!(h.answer(3).await["result"]["messageId"], "one");
    h.request(4, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    h.answer(4).await;
    h.finish().await;
}

#[tokio::test]
async fn reconnect_replays_every_end_across_pages_without_replaying_gap_text() {
    let (mut h, mut c) = open(false).await;
    c.event("main", turn("a", 9, None));
    h.state("running").await;
    c.frames.send(json!("fixture")).unwrap();
    c.answer(
        "session.attach",
        json!({"sequence":80,"model":{"providerId":"test","modelId":"model"}}),
    )
    .await;
    c.directory("main").await;
    c.answer(
        "session.history",
        json!({"through":80,"nextBefore":1,"nextAfter":80,
        "events":[turn("c",79,None),turn("c",80,Some("done"))]}),
    )
    .await;
    c.answer("session.turn.get",json!({"branchId":"main","through":80,"turn":{"turnId":"c","sequence":80,"ended":true,"outcome":{"status":"completed","reason":"done"}}})).await;
    let first = c.call("session.history").await;
    assert_eq!(first["params"]["after"], 9);
    assert_eq!(first["params"]["through"], 78);
    c.ok(
        &first,
        json!({"through":78,"nextAfter":40,"done":false,"events":[
        turn("a",10,Some("done")),turn("b",11,None),
        {"id":"text","sequence":12,"create_at":1,"type":"step","name":"text",
         "data":{"turn_id":"b","request_id":"model","delta":"gap text"}}]}),
    );
    let next = c.call("session.history").await;
    assert_eq!(next["params"]["after"], 40);
    assert_eq!(next["params"]["through"], 78);
    let mut failed = turn("b", 70, Some("failed"));
    failed["data"] = json!({"turn_id":"b","status":"failed","error":"middle failure"});
    c.ok(&next, page(78, json!([failed])));
    for reason in ["end_turn", "", "error", "", "end_turn"] {
        let expected = if reason.is_empty() { "running" } else { "idle" };
        let f = h.frame().await;
        let update = &f["params"]["update"];
        assert_eq!(update["state"], expected, "{f}");
        if expected == "idle" {
            assert_eq!(update["stopReason"], reason);
        }
        if reason == "error" {
            assert_eq!(update["error"]["message"], "middle failure");
        }
    }
    h.finish().await;
}
#[tokio::test]
async fn cancelling_manual_compaction_when_stop_reaches_the_idle_branch_first() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "/compact").await;
    let compact = c.call("session.context.compact").await;
    assert!(h.answer(3).await["result"]["messageId"].is_string());
    h.state("running").await;
    h.cancel().await;
    let first = c.call("session.stop").await;
    assert_eq!(first["params"]["branchId"], "main");
    c.ok(&first, json!({}));
    c.event("main", compacting(11));
    let repeat = c.call("session.stop").await;
    assert_eq!(repeat["params"]["branchId"], "main");
    c.event("main", compacted(12, 11, "cancelled"));
    c.reject(&compact, "compaction_cancelled");
    c.ok(&repeat, json!({}));
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    h.unkeyed(4, "/usage").await;
    let echo = h.frame().await;
    assert_eq!(echo["params"]["update"]["sessionUpdate"], "user_message");
    assert!(h.answer(4).await["result"]["messageId"].is_string());
    h.state("running").await;
    assert_eq!(h.state("idle").await["stopReason"], "end_turn");
    h.finish().await;
}

#[tokio::test]
async fn manual_compactions_without_session_cancellation_do_not_stop_the_branch() {
    for own in [true, false] {
        let (mut h, mut c) = open(false).await;
        let compact = if own {
            h.unkeyed(3, "/compact").await;
            let call = c.call("session.context.compact").await;
            h.answer(3).await;
            Some(call)
        } else {
            None
        };
        c.event("main", compacting(10));
        h.state("running").await;
        c.event("main", compacted(11, 10, "completed"));
        if let Some(call) = compact {
            c.ok(&call, json!({"status":"completed"}));
        }
        assert_eq!(h.state("idle").await["stopReason"], "end_turn");
        h.request(4, "session/list", json!({})).await;
        c.answer("session.list", json!([])).await;
        assert_eq!(h.frame().await["id"], 4);
        h.finish().await;
    }
}
