mod compact_order;
use super::*;

#[path = "extensions.rs"]
mod extensions;
#[path = "resume.rs"]
mod resume;

impl Controls {
    async fn clients(&mut self, count: usize) {
        self.answer(
            "session.list",
            json!([{"sessionId":"session","attachedClients":count}]),
        )
        .await;
    }
    async fn close_alone(&mut self) {
        self.directory("main").await;
        self.clients(1).await;
        self.clients(1).await;
        for method in ["session.stop", "session.idle", "session.idle"] {
            self.answer(method, json!({})).await;
        }
        assert_eq!(self.next_method().await, "session.detach");
    }
    async fn unseen(&mut self) {
        let lookup = self.call("session.input_lookup").await;
        assert!(lookup["params"].get("branchId").is_none());
        self.ok(&lookup, json!({"status":"unknown"}));
    }

    async fn stop_submission(&mut self) -> Value {
        let f = self.call("session.stop").await;
        assert!(f["params"]["submissionId"].is_string(), "{f}");
        assert!(f["params"].get("branchId").is_none(), "{f}");
        assert!(f["params"].get("turnId").is_none(), "{f}");
        f
    }
    pub(super) async fn call(&mut self, method: &str) -> Value {
        let f = timeout_at(self.deadline, self.native.recv())
            .await
            .unwrap_or_else(|_| panic!("waiting for {method}"))
            .unwrap();
        assert_eq!(f["method"], method, "{f}");
        if matches!(method, "session.submit" | "session.input_lookup") {
            assert_eq!(f["params"]["acrossBranches"], true);
        }
        f
    }
    pub(super) fn ok(&self, f: &Value, result: Value) {
        self.frames
            .send(json!({"jsonrpc":"2.0","id":f["id"],"result":result}))
            .unwrap();
    }
    pub(super) fn reject(&self, f: &Value, reason: &str) {
        self.frames.send(json!({"jsonrpc":"2.0","id":f["id"],"error":{"code":-32000,"message":reason,"data":{"appError":reason}}})).unwrap();
    }
    fn event(&self, branch: &str, event: Value) {
        self.frames.send(json!({"jsonrpc":"2.0","method":"session.event","params":{"sessionId":"session","branchId":branch,"event":event}})).unwrap();
    }
    pub(super) async fn answer(&mut self, method: &str, result: Value) {
        let call = self.call(method).await;
        self.ok(&call, result);
    }
    async fn directory(&mut self, branch: &str) {
        self.answer("session.branches",json!({"defaultBranchId":branch,"branches":[{"branchId":branch,"head":8,"state":"open"}]})).await;
    }
    async fn latest_turn_scan(&mut self, turn: &Value, through: u64) -> Value {
        let id = &turn["params"]["sessionId"];
        let branch = &turn["params"]["branchId"];
        let latest = self.call("session.history").await;
        assert_eq!(
            latest["params"],
            json!({"sessionId":id,"branchId":branch,
            "latestTurn":true,"limit":1,"through":through})
        );
        self.ok(
            &latest,
            json!({"turnStart":5,"through":through,"events":[],"nextAfter":through,"done":false}),
        );
        let scan = self.call("session.history").await;
        assert_eq!(
            scan["params"],
            json!({"sessionId":id,"branchId":branch,"after":5,"through":through})
        );
        scan
    }
    async fn switched(&mut self, branch: &str) {
        let read = self.call("session.turn.get").await;
        assert_eq!(read["params"]["branchId"], branch);
        self.ok(&read,json!({"branchId":branch,"through":8,"turn":{"turnId":"last","sequence":8,"ended":true}}));
        let scan = self.latest_turn_scan(&read, 8).await;
        self.ok(&scan, page(8, json!([])));
        self.directory(branch).await;
    }
    async fn attach(&mut self, branch: &str) {
        self.answer(
            "session.attach",
            json!({"sequence":8,"model":{"providerId":"test","modelId":"model"}}),
        )
        .await;
        self.directory(branch).await;
        if branch != "main" {
            self.switched(branch).await;
            return;
        }
        let read = self.call("session.history").await;
        let through = read["params"]["after"].as_u64().unwrap_or(8);
        self.ok(&read, page(through, json!([])));
        if read["params"]["after"].is_null() {
            self.answer(
                "session.turn.get",
                json!({"branchId":branch,"through":8,"turn":null,"output":null}),
            )
            .await;
        }
    }
}

fn withdrawn(sequence: u64) -> Value {
    json!({"stopped":true,"outcome":"withdrawn","sequence":sequence})
}
fn refused() -> Value {
    json!({"stopped":true,"outcome":"refused"})
}
fn turn_stopped(sequence: u64) -> Value {
    json!({"stopped":true,"outcome":"turnStopped","sequence":sequence})
}
fn stop_none() -> Value {
    json!({"stopped":false,"outcome":"none"})
}
fn receipt(branch: &str, event: Value, state: &str) -> Value {
    json!({"branchId":branch,"event":event,"inserted":false,"state":state})
}
fn accepted(branch: &str, event: Value, state: &str) -> Value {
    let mut value = receipt(branch, event, state);
    value["status"] = json!("accepted");
    value
}
fn inserted(call: &Value, event: Value) -> Value {
    json!({"branchId":call["params"]["branchId"],"event":event,"inserted":true})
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
    open_session(restored, "session").await
}
async fn open_session(restored: bool, id: &str) -> (Harness, Controls) {
    open_with_history(restored, id, page(8, json!([]))).await
}
async fn open_with_history(restored: bool, id: &str, history: Value) -> (Harness, Controls) {
    let (mut h, mut c) = start_with(Daemon::Script, true, 64 * 1024, String::new()).await;
    let init = h
        .initialize(
            1,
            json!({"protocolVersion":2,"info":{"name":"client","version":"1"}}),
        )
        .await;
    assert_eq!(init["result"]["protocolVersion"], 2, "{init}");
    if restored {
        h.request(2, "session/resume", json!({"sessionId":id,"cwd":"/tmp"}))
            .await;
    } else {
        h.request(2, "session/new", json!({"cwd":"/tmp"})).await;
        c.answer("session.create", json!({"sessionId":id})).await;
    }
    if restored {
        c.answer("session.attach", json!({"sequence":5})).await;
        c.directory("main").await;
        let active = !history["events"].as_array().unwrap().is_empty();
        c.answer(
            "session.turn.get",
            json!({"branchId":"main","through":8,"turn":null}),
        )
        .await;
        c.answer("session.history", history).await;
        c.directory("main").await;
        h.state(if active { "running" } else { "idle" }).await;
        let opened = h.answer(2).await;
        assert!(
            opened["result"].is_object() && opened["result"].get("sessionId").is_none(),
            "{opened}"
        );
    } else {
        c.attach("main").await;
        let opened = h.reply(2).await;
        assert_eq!(opened["result"]["sessionId"], id, "{opened}");
    }
    (h, c)
}
impl Harness {
    async fn view_notice(&mut self) {
        loop {
            let frame = self.frame().await;
            assert_eq!(frame["method"], "session/update", "{frame}");
            if frame["params"]["update"]["sessionUpdate"] == "notice" {
                assert_eq!(frame["params"]["update"]["severity"], "warning");
                break;
            }
        }
    }

    async fn changed(&mut self, id: u64) {
        let reply = self.answer(id).await;
        assert_eq!(reply["error"]["code"], -32001, "{reply}");
        assert_eq!(
            reply["error"]["data"],
            json!({"code":"conversation_changed","sessionId":"session"})
        );
    }

    async fn reload(&mut self, c: &mut Controls, branch: &str, through: u64) {
        self.request(
            99,
            "session/resume",
            json!({"sessionId":"session","cwd":"/tmp","replayFrom":{"type":"start"}}),
        )
        .await;
        c.answer("session.attach", json!({"sequence":through}))
            .await;
        let mut tree = json!({"defaultBranchId":branch,"branches":[
            {"branchId":"main","head":through,"state":"open"}
        ]});
        if branch != "main" {
            tree["branches"].as_array_mut().unwrap().push(json!({
                "branchId":branch,"head":through,"state":"open","parentBranchId":"main","branchPoint":1
            }));
        }
        c.answer("session.branches", tree.clone()).await;
        if branch != "main" {
            c.answer("session.history", page(through, json!([]))).await;
            c.answer("session.history", page(1, json!([]))).await;
        }
        c.answer("session.history", page(through, json!([]))).await;
        c.answer("session.branches", tree).await;
        assert!(self.answer(99).await["result"].is_object());
    }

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
async fn unsupported_prompt_blocks_return_version_specific_errors() {
    for version in [1, 2] {
        let (mut h, _controls) = if version == 1 {
            let (mut h, mut c) = start(Daemon::Script).await;
            h.initialize(1, json!({"protocolVersion":1,"clientCapabilities":{}}))
                .await;
            h.request(2, "session/new", json!({"cwd":"/tmp","mcpServers":[]}))
                .await;
            c.answer("session.create", json!({"sessionId":"session"}))
                .await;
            v1_attach(&mut c, 8, false, &[]).await;
            assert_eq!(h.reply(2).await["result"]["sessionId"], "session");
            (h, c)
        } else {
            open(false).await
        };
        let audio = json!({"type":"audio","data":"AA==","mimeType":"audio/wav"});
        let unknown = json!({"type":"_tck_unknown","payload":"tck"});
        let unsupported = json!({"code":"unsupported_content"});
        let cases = if version == 1 {
            [
                (3, audio, -32001, unsupported),
                (4, unknown, -32602, Value::Null),
            ]
        } else {
            [
                (3, audio, -32602, unsupported.clone()),
                (4, unknown, -32602, unsupported),
            ]
        };
        for (id, block, code, data) in cases {
            h.request(
                id,
                "session/prompt",
                json!({"sessionId":"session","prompt":[block]}),
            )
            .await;
            let reply = h.answer(id).await;
            assert_eq!(reply["error"]["code"], code, "v{version} {block}: {reply}");
            assert_eq!(reply["error"]["data"], data, "v{version} {block}: {reply}");
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn release_before_submit_reply_wins_request_cancellation_and_stop_without_a_turn() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "key").await;
    c.unseen().await;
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
    c.ok(&submit, inserted(&submit, event));
    h.cancel().await;
    let stop = c.stop_submission().await;
    assert_eq!(
        stop["params"]["submissionId"],
        submit["params"]["submissionId"]
    );
    c.ok(&stop, turn_stopped(10));
    h.prompt(4, "next").await;
    c.unseen().await;
    let next = c.call("session.submit").await;
    let event = input(&next, "two", 11);
    c.ok(&next, inserted(&next, event));
    c.event("main", terminal("two", 12, "applied"));
    assert_eq!(h.answer(4).await["result"]["messageId"], "two");
    h.shutdown().await;
    for frame in h.read_until_close().await {
        assert_eq!(frame["method"], "session/update", "{frame}");
    }
    h.finish().await;
}

#[tokio::test]
async fn default_switch_requires_replay_and_close_failure_unblocks_prompts() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "key").await;
    c.unseen().await;
    let submit = c.call("session.submit").await;
    c.reject(&submit, "branch_not_default");
    c.directory("other").await;
    c.switched("other").await;
    h.view_notice().await;
    h.changed(3).await;
    h.reload(&mut c, "other", 8).await;
    h.prompt(3, "key").await;
    c.unseen().await;
    let retry = c.call("session.submit").await;
    assert_eq!(retry["params"]["branchId"], "other");
    assert_eq!(
        retry["params"]["submissionId"],
        submit["params"]["submissionId"]
    );
    c.reject(&retry, "input_blocked");
    assert_eq!(h.answer(3).await["error"]["code"], -32001);
    h.request(4, "session/close", json!({"sessionId":"session"}))
        .await;
    c.directory("other").await;
    let close = c.call("session.list").await;
    c.reject(&close, "busy");
    assert_eq!(h.answer(4).await["error"]["code"], -32001);
    h.prompt(5, "after").await;
    c.unseen().await;
    let after = c.call("session.submit").await;
    c.event("other", input(&after, "new", 9));
    c.event("other", terminal("new", 10, "applied"));
    assert_eq!(h.answer(5).await["result"]["messageId"], "new");
    c.ok(&after, inserted(&after, input(&after, "new", 9)));
    h.finish().await;
}

#[tokio::test]
async fn failed_lookup_is_not_cached_and_old_branch_notifications_release_the_queue() {
    let (mut h, mut c) = open(true).await;
    h.prompt(3, "key").await;
    let lookup = c.call("session.input_lookup").await;
    c.reject(&lookup, "busy");
    assert_eq!(h.answer(3).await["error"]["code"], -32001);
    h.prompt(4, "key").await;
    let retry = c.call("session.input_lookup").await;
    assert_eq!(
        lookup["params"]["submissionId"],
        retry["params"]["submissionId"]
    );
    c.ok(
        &retry,
        accepted("old", input(&retry, "old-msg", 9), "queued"),
    );
    c.event("old", terminal("old-msg", 10, "applied"));
    assert_eq!(h.answer(4).await["result"]["messageId"], "old-msg");
    h.prompt(5, "key").await;
    assert_eq!(h.answer(5).await["result"]["messageId"], "old-msg");
    h.finish().await;
}

fn interrupt(sequence: u64) -> Value {
    json!({
        "id":format!("stop-{sequence}"), "sequence":sequence,"create_at":1,
        "type":"stop","name":"interrupt","data":{"scope":"turn","reason":"interrupted"}
    })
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
            h.barrier(&mut c, 4).await;
        }
        c.ok(&stop, json!({}));
        c.unseen().await;
        if !end_first {
            c.event("main", turn("a", 10, Some("cancelled")));
            assert_eq!(h.state("idle").await["stopReason"], "cancelled");
        }
        let submit = c.call("session.submit").await;
        let event = input(&submit, "next", 11);
        c.event("main", event.clone());
        c.event("main", terminal("next", 12, "applied"));
        c.ok(&submit, inserted(&submit, event));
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
        c.unseen().await;
        let first = c.call("session.submit").await;
        let event = input(&first, "original", 9);
        if held {
            c.event("main", event.clone());
            c.ok(&first, inserted(&first, event.clone()));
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
            c.answer(
                "session.history",
                page(11, json!([turn("prior", 11, Some("done"))])),
            )
            .await;
            assert_eq!(h.state("idle").await["stopReason"], "end_turn");
        } else {
            c.attach(branch).await;
        }
        let lookup = c.call("session.input_lookup").await;
        assert_eq!(
            lookup["params"]["submissionId"],
            first["params"]["submissionId"]
        );
        if branch == "other" {
            c.ok(&lookup, accepted("main", event, "queued"));
            c.event("main", terminal("original", 11, "applied"));
        } else {
            c.ok(&lookup, accepted("main", event, "released"));
        }
        assert_eq!(h.answer(3).await["result"]["messageId"], "original");
        h.prompt(4, "key").await;
        assert_eq!(h.answer(4).await["result"]["messageId"], "original");
        h.finish().await;
    }
}

#[tokio::test]
async fn unknown_submission_reuses_the_same_identity_across_both_kinds_of_reconnect() {
    for instance in ["fixture", "replacement"] {
        let (mut h, mut c) = open(false).await;
        h.prompt(3, "key").await;
        c.unseen().await;
        let first = c.call("session.submit").await;
        c.frames.send(json!(instance)).unwrap();
        c.attach("main").await;
        c.answer("session.input_lookup", json!({"status":"unknown"}))
            .await;
        let retry = c.call("session.submit").await;
        if instance == "fixture" {
            assert_eq!(
                retry["params"]["submissionId"],
                first["params"]["submissionId"]
            );
            c.ok(&retry, receipt("main", input(&first, "one", 9), "released"));
        } else {
            assert_eq!(
                retry["params"]["submissionId"],
                first["params"]["submissionId"]
            );
            let event = input(&retry, "one", 9);
            c.ok(&retry, inserted(&retry, event));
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
        c.unseen().await;
        let first = c.call("session.submit").await;
        let event = input(&first, "old", 9);
        c.event("main", event.clone());
        c.ok(&first, inserted(&first, event.clone()));
        send(
            &mut h.writer,
            json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":3}}),
        )
        .await;
        c.stop_submission().await;
        c.frames.send(json!("fixture")).unwrap();
        c.attach("main").await;
        let stop = c.stop_submission().await;
        c.ok(&stop, stop_none());
        c.answer(
            "session.input_lookup",
            accepted(
                "main",
                event.clone(),
                if applied { "released" } else { "deleted" },
            ),
        )
        .await;
        if applied {
            assert_eq!(h.answer(3).await["result"]["messageId"], "old");
        } else {
            assert_eq!(h.answer(3).await["error"]["code"], -32800);
            h.prompt(4, "key").await;
            c.answer(
                "session.input_lookup",
                accepted("main", input(&first, "old", 9), "deleted"),
            )
            .await;
            c.unseen().await;
            let retry = c.call("session.submit").await;
            assert_ne!(
                retry["params"]["submissionId"],
                first["params"]["submissionId"]
            );
            c.ok(&retry, inserted(&retry, input(&retry, "new", 11)));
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
    c.unseen().await;
    let first = c.call("session.submit").await;
    c.event("main", input(&first, "old", 9));
    c.ok(&first, inserted(&first, input(&first, "old", 9)));
    send(
        &mut h.writer,
        json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":3}}),
    )
    .await;
    h.prompt(4, "key").await;
    let withdraw = c.stop_submission().await;
    assert_eq!(
        withdraw["params"]["submissionId"],
        first["params"]["submissionId"]
    );
    c.ok(&withdraw, withdrawn(10));
    assert_eq!(h.answer(3).await["error"]["code"], -32800);
    c.answer(
        "session.input_lookup",
        accepted("main", input(&first, "old", 9), "deleted"),
    )
    .await;
    c.unseen().await;
    let retry = c.call("session.submit").await;
    assert_ne!(
        retry["params"]["submissionId"],
        first["params"]["submissionId"]
    );
    c.reject(&retry, "input_blocked");
    assert_eq!(h.answer(4).await["error"]["code"], -32001);
    h.prompt(5, "key").await;
    c.answer(
        "session.input_lookup",
        accepted("main", input(&first, "old", 9), "deleted"),
    )
    .await;
    c.unseen().await;
    let again = c.call("session.submit").await;
    assert_eq!(
        again["params"]["submissionId"],
        retry["params"]["submissionId"]
    );
    c.event("main", input(&again, "new", 11));
    c.event("main", terminal("new", 12, "applied"));
    c.ok(&again, inserted(&again, input(&again, "new", 11)));
    assert_eq!(h.answer(5).await["result"]["messageId"], "new");
    h.finish().await;
}

#[tokio::test]
async fn only_v2_requires_cross_branch_receipts_and_targeted_stops() {
    for feature in [
        "session.input.acrossBranches",
        "session.stop.turnId",
        "session.stop.submissionId",
        dim_agent_types::APPROVAL_TURN_FEATURE,
        dim_agent_types::TOOL_LIVE_FEATURE,
    ] {
        for v2 in [false, true] {
            let (mut h, _controls) =
                start_with(Daemon::Missing(feature), v2, 64 * 1024, String::new()).await;
            let frame = h
                .initialize(
                    1,
                    json!({"protocolVersion":2,"info":{"name":"client","version":"1"}}),
                )
                .await;
            if v2 {
                assert_eq!(frame["error"]["code"], -32001, "{frame}");
                assert_eq!(
                    frame["error"]["data"]["code"], "daemon_unavailable",
                    "{frame}"
                );
                let message = frame["error"]["message"].as_str().unwrap_or_default();
                assert!(message.contains(feature), "{frame}");
                assert!(!message.contains("may have been accepted"), "{frame}");
            } else {
                assert_eq!(frame["result"]["protocolVersion"], 1, "{frame}");
            }
            h.finish().await;
        }
    }
}

#[tokio::test]
async fn release_while_checking_a_withdrawal_does_not_wait_for_an_absent_turn() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "key").await;
    c.unseen().await;
    let submitted = c.call("session.submit").await;
    c.event("main", input(&submitted, "one", 9));
    c.ok(
        &submitted,
        inserted(&submitted, input(&submitted, "one", 9)),
    );
    h.unkeyed(5, "/usage").await;
    h.answer(5).await;
    h.state("running").await;
    h.state("idle").await;
    h.cancel().await;
    let stop = c.stop_submission().await;
    c.ok(&stop, stop_none());
    c.answer(
        "session.input_lookup",
        accepted("main", input(&submitted, "one", 9), "released"),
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
    c.unseen().await;
    let next = c.call("session.submit").await;
    c.event("main", input(&submitted, "one", 9));
    c.event("main", terminal("one", 10, "applied"));
    c.event("main", input(&next, "later", 11));
    c.event("main", terminal("later", 12, "applied"));
    c.ok(&next, inserted(&next, input(&next, "later", 11)));
    let frame = h.frame().await;
    assert_eq!(frame["params"]["update"]["messageId"], "later", "{frame}");
    assert_eq!(h.answer(4).await["result"]["messageId"], "later");
    h.finish().await;
}

#[tokio::test]
async fn old_branch_withdrawal_does_not_delay_the_current_stop() {
    let (mut h, mut c) = open(true).await;
    c.event("main", turn("running", 9, None));
    h.state("running").await;
    h.prompt(3, "old").await;
    let lookup = c.call("session.input_lookup").await;
    c.ok(
        &lookup,
        accepted("old", input(&lookup, "held", 9), "queued"),
    );
    h.unkeyed(5, "/usage").await;
    h.answer(5).await;
    h.cancel().await;
    let mut first = c.call("session.stop").await;
    let mut second = c.call("session.stop").await;
    if first["params"].get("submissionId").is_none() {
        std::mem::swap(&mut first, &mut second);
    }
    let withdraw = first;
    let stop = second;
    assert_eq!(
        withdraw["params"]["submissionId"],
        lookup["params"]["submissionId"]
    );
    assert_eq!(stop["params"]["branchId"], "main");
    h.request(
        4,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"hello"}]}),
    )
    .await;
    c.event("old", terminal("held", 10, "deleted"));
    c.ok(&withdraw, stop_none());
    c.answer(
        "session.input_lookup",
        accepted("old", input(&lookup, "held", 9), "deleted"),
    )
    .await;
    assert_eq!(h.answer(3).await["error"]["code"], -32800);
    c.ok(&stop, json!({}));
    c.event("main", turn("running", 10, Some("cancelled")));
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    let next = c.call("session.submit").await;
    c.ok(&next, inserted(&next, input(&next, "after", 11)));
    c.event("main", terminal("after", 12, "applied"));
    assert_eq!(h.answer(4).await["result"]["messageId"], "after");
    h.finish().await;
}

#[tokio::test]
async fn interrupted_submission_checks_the_receipt_before_answering() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "interrupted").await;
    c.unseen().await;
    let submit = c.call("session.submit").await;
    c.reject(&submit, "operation_interrupted");
    let lookup = tokio::select! {
        frame=h.frame()=>panic!("answered before confirming submission: {frame}"),
        lookup=c.call("session.input_lookup")=>lookup,
    };
    assert_eq!(
        lookup["params"]["submissionId"],
        submit["params"]["submissionId"]
    );
    c.ok(
        &lookup,
        accepted("main", input(&submit, "written", 9), "released"),
    );
    assert_eq!(h.answer(3).await["result"]["messageId"], "written");
    h.prompt(4, "blocked").await;
    c.unseen().await;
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
    c.unseen().await;
    let submit = c.call("session.submit").await;
    c.reject(&submit, "submission_unknown");
    c.answer("session.input_lookup", json!({"status":"unknown"}))
        .await;
    assert_eq!(
        h.answer(3).await["error"]["data"]["code"],
        "submission_unknown"
    );
    h.prompt(4, "uncertain").await;
    let lookup = c.call("session.input_lookup").await;
    assert_eq!(
        lookup["params"]["submissionId"],
        submit["params"]["submissionId"]
    );
    c.ok(
        &lookup,
        accepted("main", input(&submit, "released", 9), "released"),
    );
    assert_eq!(h.answer(4).await["result"]["messageId"], "released");
    h.prompt(5, "fresh").await;
    c.unseen().await;
    let fresh = c.call("session.submit").await;
    c.reject(&fresh, "session_invalid_input");
    assert_eq!(
        h.answer(5).await["error"]["data"]["nativeAppError"],
        "session_invalid_input"
    );
    h.finish().await;
}

fn compact_command(seq: u64) -> Value {
    json!({"id":"command","sequence":seq,"create_at":1,"type":"context","name":"compact","data":{}})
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
        ("replacement", Some("failed")),
        ("replacement", Some("completed")),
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
        assert_eq!(
            h.frame().await["params"]["update"]["sessionUpdate"],
            "session_info_update"
        );
        let history = tokio::select! {
            frame=h.frame()=>panic!("recovered without checking the omitted compaction: {frame}"),
            history=c.call("session.history")=>history,
        };
        assert_eq!(history["params"]["after"], 9);
        assert!(history["params"]["through"].is_null());
        c.ok(
            &history,
            json!({"through":20,"nextAfter":12,"done":false,"events":[]}),
        );
        let history = c.call("session.history").await;
        assert_eq!(history["params"]["after"], 12);
        assert_eq!(history["params"]["through"], 20);
        let events: Vec<_> = outcome
            .map(|status| compacted(14, 9, status))
            .into_iter()
            .collect();
        if ongoing {
            mark_history_end("session");
        }
        c.ok(&history, page(20, json!(events)));
        if ongoing {
            loop {
                let frame = h.frame().await;
                let update = &frame["params"]["update"]["sessionUpdate"];
                assert_ne!(update, "state_update", "{frame}");
                if history_complete(&frame) {
                    break;
                }
            }
            c.event("main", compacted(21, 9, "cancelled"));
        }
        let idle = h.state("idle").await;
        assert_eq!(
            idle["stopReason"],
            match outcome {
                Some("failed") => "error",
                Some("completed") => "end_turn",
                _ => "cancelled",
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
        c.ok(&next, inserted(&next, input(&next, "next", 22)));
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
        self.ok(&submit, inserted(&submit, e.clone()));
        e
    }
    async fn interrupted(&mut self, h: &mut Harness, e: Value) {
        let w = self.stop_submission().await;
        assert_eq!(w["params"]["submissionId"], e["data"]["submission_id"]);
        self.reject(&w, "operation_interrupted");
        let read = tokio::select! {
            f=h.frame()=>panic!("answered before checking withdrawal: {f}"),
            read=self.call("session.input_lookup")=>read,
        };
        self.ok(&read, accepted("main", e, "queued"));
    }
}

#[tokio::test]
async fn withdrawal_failure_keeps_the_prompt_live_without_a_second_stop() {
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
        let retry = c.stop_submission().await;
        if failed_twice {
            c.reject(&retry, "service_reloading");
        } else {
            c.ok(&retry, withdrawn(11));
            assert_eq!(h.answer(3).await["error"]["code"], -32800);
        }
        c.answer("session.stop", json!({})).await;
        c.event("main", turn("a", 12, Some("cancelled")));
        assert_eq!(h.state("idle").await["stopReason"], "cancelled");
        if failed_twice {
            c.event("main", terminal("queued", 13, "applied"));
            assert_eq!(h.answer(3).await["result"]["messageId"], "queued");
            h.barrier(&mut c, 6).await;
        }
        h.finish().await;
    }
}
#[tokio::test]
async fn close_attempts_every_withdrawal_before_reporting_failure() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "a").await;
    let ea = c.queued("a", 9).await;
    h.unkeyed(4, "b").await;
    let e = c.queued("b", 10).await;
    h.request(7, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    h.answer(7).await;
    h.request(5, "session/close", json!({"sessionId":"session"}))
        .await;
    let x = c.stop_submission().await;
    let y = c.stop_submission().await;
    let (a, b) = if x["params"]["submissionId"] == ea["data"]["submission_id"] {
        (x, y)
    } else {
        (y, x)
    };
    assert_eq!(b["params"]["submissionId"], e["data"]["submission_id"]);
    c.reject(&b, "operation_interrupted");
    let read = tokio::select! {
        f=h.frame()=>panic!("answered before checking withdrawal: {f}"),
        read=c.call("session.input_lookup")=>read,
    };
    c.ok(&read, accepted("main", e.clone(), "queued"));
    let retry = c.stop_submission().await;
    assert_eq!(retry["params"]["submissionId"], e["data"]["submission_id"]);
    c.reject(&retry, "service_reloading");
    assert_eq!(a["params"]["submissionId"], ea["data"]["submission_id"]);
    c.ok(&a, withdrawn(12));
    assert_eq!(h.answer(3).await["error"]["code"], -32800);
    assert_eq!(h.answer(5).await["error"]["code"], -32001);
    c.event("main", terminal("b", 13, "applied"));
    assert_eq!(h.answer(4).await["result"]["messageId"], "b");
    h.request(6, "session/close", json!({"sessionId":"session"}))
        .await;
    c.close_alone().await;
    assert_eq!(h.answer(6).await["result"], json!({}));
    h.finish().await;
}
#[tokio::test]
async fn switching_away_from_running_work_explains_the_idle_before_the_next_reply() {
    for (refused, interrupted) in [(true, false), (false, false), (false, true)] {
        let (mut h, mut c) = open(false).await;
        c.event("main", turn("old", 9, None));
        h.state("running").await;
        if interrupted {
            c.event("main", interrupt(10));
        }
        h.unkeyed(3, "new").await;
        let submit = c.call("session.submit").await;
        c.reject(&submit, "branch_not_default");
        c.directory("other").await;
        c.switched("other").await;
        let idle = h.state("idle").await;
        if interrupted {
            assert_eq!(idle["stopReason"], "cancelled");
        } else {
            assert_eq!(idle["stopReason"], "error");
            assert!(
                idle["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("default branch")
            );
        }
        h.view_notice().await;
        h.changed(3).await;
        h.reload(&mut c, "other", 8).await;
        h.unkeyed(3, "new").await;
        let retry = c.call("session.submit").await;
        if refused {
            c.reject(&retry, "input_blocked");
        } else {
            c.event("other", input(&retry, "new", 9));
            c.event("other", terminal("new", 10, "applied"));
            c.ok(&retry, inserted(&retry, input(&retry, "new", 9)));
            c.event("other", turn("new", 11, None));
        }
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
    c.answer("session.input_lookup", json!({"status":"unknown"}))
        .await;
    let retry = c.call("session.submit").await;
    assert_eq!(
        first["params"]["submissionId"],
        retry["params"]["submissionId"]
    );
    c.event("main", input(&retry, "one", 9));
    c.event("main", terminal("one", 10, "applied"));
    c.ok(&retry, inserted(&retry, input(&retry, "one", 9)));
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
    c.event("main", compact_command(9));
    h.cancel().await;
    let stop = c.call("session.stop").await;
    assert!(stop["params"].get("turnId").is_none());
    h.unkeyed(4, "/usage").await;
    c.event("main", compacting(10));
    c.event("main", compacted(11, 10, "cancelled"));
    c.reject(&compact, "compaction_cancelled");
    assert_eq!(
        h.frame().await["params"]["update"]["sessionUpdate"],
        "compaction_update"
    );
    assert_eq!(h.frame().await["params"]["update"]["status"], "cancelled");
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
    let gap = c.call("session.history").await;
    assert_eq!(gap["params"]["after"], 8);
    c.ok(&gap, page(80, json!(events)));
    c.answer(
        "session.input_lookup",
        accepted("main", input(&first, "one", 9), "released"),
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
        c.unseen().await;
        let submit = c.call("session.submit").await;
        let old = input(&submit, "old", 9);
        if outcome == "past" {
            c.ok(&submit, receipt("main", old, "released"));
        } else {
            c.event("main", terminal("old", 13, outcome));
            c.ok(&submit, receipt("main", old.clone(), "queued"));
            if outcome == "deleted" {
                c.answer("session.input_lookup", accepted("main", old, "deleted"))
                    .await;
            }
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
    let lookup = c.call("session.input_lookup").await;
    assert!(lookup["params"].get("branchId").is_none());
    c.ok(&lookup, json!({"status":"unknown"}));
    h.changed(3).await;
    h.reload(&mut c, "other", 8).await;
    h.unkeyed(3, "first").await;
    let retry = c.call("session.submit").await;
    assert_eq!(retry["params"]["branchId"], "other");
    assert_ne!(
        retry["params"]["submissionId"],
        first["params"]["submissionId"]
    );
    c.ok(&retry, inserted(&retry, input(&retry, "new", 9)));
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
        let event = input(&first, "one", 9);
        c.event("main", event.clone());
        c.ok(&first, inserted(&first, event.clone()));
        c.event("main", turn("active", 10, None));
        h.state("running").await;
        c.frames.send(json!("fixture")).unwrap();
        c.attach("main").await;
        let read = c.call("session.input_lookup").await;
        if released {
            c.ok(&read, accepted("main", event, "released"));
            assert_eq!(h.answer(3).await["result"]["messageId"], "one");
        } else {
            c.reject(&read, "operation_interrupted");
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
    let first = c.call("session.input_lookup").await;
    h.request(5, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    h.answer(5).await;
    c.ok(&first, json!({"status":"unknown"}));
    c.unseen().await;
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
        let lookup = c.call("session.input_lookup").await;
        let blocked = if submitting {
            c.ok(&lookup, json!({"status":"unknown"}));
            c.call("session.submit").await
        } else {
            lookup
        };
        h.cancel().await;
        let stop = c.call("session.stop").await;
        assert_eq!(stop["params"]["turnId"], "active");
        c.ok(&stop, json!({}));
        c.event("main", turn("active", 10, Some("cancelled")));
        assert_eq!(h.state("idle").await["stopReason"], "cancelled");
        if submitting {
            let e = input(&blocked, "later", 11);
            c.event("main", e.clone());
            c.event("main", terminal("later", 12, "applied"));
            assert_eq!(h.answer(3).await["result"]["messageId"], "later");
            h.barrier(&mut c, 6).await;
            c.ok(&blocked, inserted(&blocked, e));
            let submission = c.stop_submission().await;
            assert_eq!(
                submission["params"]["submissionId"],
                blocked["params"]["submissionId"]
            );
            c.ok(&submission, turn_stopped(13));
            h.request(5, "session/list", json!({})).await;
            let next = c.call("session.list").await;
            c.ok(&next, json!([]));
            h.answer(5).await;
        } else {
            c.reject(&blocked, "operation_interrupted");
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
        let held = c.queued("held", 9).await;
        h.prompt(4, "key").await;
        let lookup = c.call("session.input_lookup").await;
        let blocked = if submitting {
            c.ok(&lookup, json!({"status":"unknown"}));
            c.call("session.submit").await
        } else {
            lookup
        };
        h.request(5, "session/close", json!({"sessionId":"session"}))
            .await;
        let w = c.stop_submission().await;
        assert_eq!(w["params"]["submissionId"], held["data"]["submission_id"]);
        c.ok(&w, withdrawn(10));
        assert_eq!(h.answer(3).await["error"]["code"], -32800);
        c.reject(&blocked, "operation_interrupted");
        if submitting {
            let read = c.call("session.input_lookup").await;
            assert!(read["params"].get("branchId").is_none());
            c.ok(&read, json!({"status":"unknown"}));
        }
        assert!(h.answer(4).await["error"].is_object());
        assert_eq!(h.answer(5).await["error"]["code"], -32001);
        h.request(6, "session/close", json!({"sessionId":"session"}))
            .await;
        c.close_alone().await;
        assert_eq!(h.answer(6).await["result"], json!({}));
        h.finish().await;
    }
}

#[tokio::test]
async fn unkeyed_command_cannot_pass_an_earlier_lookup() {
    for text in ["hello", "/usage"] {
        let (mut h, mut c) = open(false).await;
        h.request(3,"session/prompt",json!({"sessionId":"session","idempotencyKey":"key","prompt":[{"type":"text","text":text}]})).await;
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
        let mut gap = c.call("session.history").await;
        assert_eq!(gap["params"]["after"], 10);
        if !end_visible {
            c.ok(
                &gap,
                json!({"through":80,"nextAfter":78,"done":false,"events":[]}),
            );
            gap = c.call("session.history").await;
            assert_eq!(gap["params"]["after"], 78);
        }
        c.ok(&gap, page(80, json!([end])));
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
        let read = c.call("session.history").await;
        let events = if pass == 0 {
            json!([
                e,
                terminal("one", 10, "applied"),
                turn("t", 11, None),
                turn("t", 12, Some("done"))
            ])
        } else {
            json!([])
        };
        assert_eq!(read["params"]["after"], if pass == 0 { 8 } else { 12 });
        c.ok(&read, page(12, events));
        if pass == 0 {
            h.state("running").await;
            assert_eq!(h.state("idle").await["stopReason"], "end_turn");
        }
        let read = c.call("session.input_lookup").await;
        if pass == 1 {
            c.ok(&read, accepted("main", e.clone(), "released"));
            loop {
                let frame = h.frame().await;
                assert_ne!(
                    frame["params"]["update"]["sessionUpdate"], "state_update",
                    "{frame}"
                );
                if frame["id"] == 3 {
                    assert_eq!(frame["result"]["messageId"], "one");
                    break;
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
            c.unseen().await;
            let first = c.call("session.submit").await;
            h.cancel().await;
            h.request(4, "session/list", json!({})).await;
            c.answer("session.list", json!([])).await;
            h.answer(4).await;
            c.frames.send(json!(instance)).unwrap();
            c.attach("main").await;
            let read = c.call("session.input_lookup").await;
            assert_eq!(
                read["params"]["submissionId"],
                first["params"]["submissionId"]
            );
            if held {
                c.ok(&read, accepted("main", input(&first, "held", 9), "queued"));
                let w = c.stop_submission().await;
                assert_eq!(w["params"]["submissionId"], first["params"]["submissionId"]);
                c.ok(&w, withdrawn(10));
                assert_eq!(h.answer(3).await["error"]["code"], -32800);
            } else {
                c.ok(&read, json!({"status":"unknown"}));
                assert_eq!(
                    h.answer(3).await["error"]["data"]["code"],
                    "submission_unknown"
                );
                let retry = c.stop_submission().await;
                assert_eq!(
                    retry["params"]["submissionId"],
                    first["params"]["submissionId"]
                );
                c.ok(&retry, stop_none());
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
    c.close_alone().await;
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
        let q = c.call("session.input_lookup").await;
        assert_eq!(first["params"]["submissionId"], q["params"]["submissionId"]);
    }
    c.frames.send(json!("replacement")).unwrap();
    c.attach("main").await;
    let q = c.call("session.input_lookup").await;
    assert_eq!(first["params"]["submissionId"], q["params"]["submissionId"]);
    c.ok(&q, accepted("main", input(&first, "one", 9), "released"));
    assert_eq!(h.answer(3).await["result"]["messageId"], "one");
    h.request(4, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    h.answer(4).await;
    h.finish().await;
}

#[tokio::test]
async fn reconnect_replays_text_and_every_end_across_pages() {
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
    let first = c.call("session.history").await;
    assert_eq!(first["params"]["after"], 9);
    assert!(first["params"]["through"].is_null());
    c.ok(
        &first,
        json!({"through":80,"nextAfter":40,"done":false,"events":[
        turn("a",10,Some("done")),turn("b",11,None),
        {"id":"text","sequence":12,"create_at":1,"type":"step","name":"text",
         "data":{"turn_id":"b","request_id":"model","delta":"gap text"}}]}),
    );
    let next = c.call("session.history").await;
    assert_eq!(next["params"]["after"], 40);
    assert_eq!(next["params"]["through"], 80);
    let mut failed = turn("b", 70, Some("failed"));
    failed["data"] = json!({"turn_id":"b","status":"failed","error":"middle failure"});
    let model_end = json!({"id":"model-end","sequence":69,"create_at":1,
        "type":"step","name":"model-output-end","data":{"turn_id":"b","request_id":"model",
        "status":"failed","error":"middle failure","failure":{"kind":"auth_rejected",
        "attempts":1,"waitedMs":0}}});
    c.ok(
        &next,
        page(
            80,
            json!([
                model_end,
                failed,
                turn("c", 79, None),
                turn("c", 80, Some("done"))
            ]),
        ),
    );
    assert_eq!(
        h.frame().await["params"]["update"]["sessionUpdate"],
        "session_info_update"
    );
    for reason in ["end_turn", "", "text", "error", "", "end_turn"] {
        let expected = if reason.is_empty() { "running" } else { "idle" };
        let f = h.frame().await;
        let update = &f["params"]["update"];
        if reason == "text" {
            assert_eq!(update["sessionUpdate"], "agent_message_chunk");
            assert_eq!(update["content"]["text"], "gap text");
            continue;
        }
        assert_eq!(update["state"], expected, "{f}");
        if expected == "idle" {
            assert_eq!(update["stopReason"], reason);
        }
        if reason == "error" {
            assert_eq!(update["error"]["message"], "middle failure");
            assert_eq!(update["error"]["code"], -32000);
        }
    }
    h.finish().await;
}

#[tokio::test]
async fn unsent_compact_cannot_stop_the_branch() {
    cancel_before_compact_dispatch("unsent", false).await;
}

#[tokio::test]
async fn queued_unsent_compact_cannot_stop_the_branch_again() {
    cancel_before_compact_dispatch("backlog", true).await;
}

async fn cancel_before_compact_dispatch(id: &str, queued: bool) {
    let (mut h, mut c) = open_session(false, id).await;
    let prompt = json!({"sessionId":id,"prompt":[{"type":"text","text":"/compact"}]});
    let cancel = json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":id}});
    let first = if queued {
        h.request(3, "session/prompt", prompt.clone()).await;
        let call = c.call("session.context.compact").await;
        h.answer(3).await;
        h.state("running").await;
        Some(call)
    } else {
        None
    };
    let (paused, release) = dim_acp::lookup_gate::install(format!("compact:{id}"));
    h.request(4, "session/prompt", prompt).await;
    assert!(h.answer(4).await["result"]["messageId"].is_string());
    let stop = if let Some(first) = first {
        c.frames
            .send(json!({"jsonrpc":"2.0","method":"session.event",
            "params":{"sessionId":id,"branchId":"main","event":compact_command(9)}}))
            .unwrap();
        send(&mut h.writer, cancel.clone()).await;
        let stop = c.call("session.stop").await;
        c.reject(&first, "compaction_cancelled");
        Some(stop)
    } else {
        h.state("running").await;
        None
    };
    timeout_at(c.deadline, paused).await.unwrap().unwrap();
    send(&mut h.writer, cancel).await;
    assert!(collect_stops(&mut h, &mut c, 5).await.is_empty());
    release.send(()).unwrap();
    tokio::select! {
        frame = c.native.recv() => panic!("cancelled command sent {frame:?}"),
        idle = h.state("idle") => assert_eq!(idle["stopReason"], "cancelled"),
    }
    if let Some(stop) = stop {
        c.ok(&stop, json!({}));
    }
    assert!(collect_stops(&mut h, &mut c, 7).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn repeat_cancel_waits_for_newly_queued_inputs_before_stopping_a_turn() {
    cancel_after_second_submission(true).await;
}

#[tokio::test]
async fn repeat_cancel_waits_for_newly_queued_inputs_before_stopping_compaction() {
    cancel_after_second_submission(false).await;
}

async fn cancel_after_second_submission(named: bool) {
    let (mut h, mut c) = open(false).await;
    let compact = if named {
        c.event("main", turn("active", 9, None));
        None
    } else {
        h.unkeyed(3, "/compact").await;
        let call = c.call("session.context.compact").await;
        h.answer(3).await;
        Some(call)
    };
    h.state("running").await;
    h.unkeyed(4, "first").await;
    let first_ev = c.queued("first", 10).await;
    h.barrier(&mut c, 5).await;
    h.unkeyed(6, "second").await;
    let submit = c.call("session.submit").await;
    h.cancel().await;
    let mut a = c.stop_submission().await;
    let mut b = c.stop_submission().await;
    if a["params"]["submissionId"] != first_ev["data"]["submission_id"] {
        std::mem::swap(&mut a, &mut b);
    }
    let first = a;
    let second = b;
    assert_eq!(
        first["params"]["submissionId"],
        first_ev["data"]["submission_id"]
    );
    assert_eq!(
        second["params"]["submissionId"],
        submit["params"]["submissionId"]
    );
    let event = input(&submit, "second", 11);
    c.event("main", event.clone());
    c.ok(&submit, inserted(&submit, event));
    if !named {
        c.event("main", compacting(12));
    }
    h.barrier(&mut c, 7).await;
    h.cancel().await;
    h.barrier(&mut c, 8).await;
    c.ok(&first, withdrawn(13));
    assert_eq!(h.answer(4).await["error"]["code"], -32800);
    assert!(collect_stops(&mut h, &mut c, 9).await.is_empty());
    c.ok(&second, withdrawn(14));
    assert_eq!(h.answer(6).await["error"]["code"], -32800);
    let stop = c.call("session.stop").await;
    assert_eq!(stop["params"]["turnId"].as_str(), named.then_some("active"));
    if let Some(compact) = compact {
        c.event("main", compacted(15, 12, "cancelled"));
        c.reject(&compact, "compaction_cancelled");
    } else {
        c.event("main", turn("active", 15, Some("cancelled")));
    }
    c.ok(&stop, json!({"sequence":15}));
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    assert!(collect_stops(&mut h, &mut c, 11).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn stop_waits_for_server_acceptance_of_the_compact_command() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "/compact").await;
    let compact = c.call("session.context.compact").await;
    h.answer(3).await;
    h.state("running").await;
    h.cancel().await;
    assert!(collect_stops(&mut h, &mut c, 4).await.is_empty());
    c.event("main", compact_command(9));
    let stop = c.call("session.stop").await;
    assert_eq!(
        stop["params"],
        json!({"sessionId":"session","branchId":"main"})
    );
    c.event(
        "main",
        json!({"id":"end","sequence":11,"create_at":1,"type":"context","name":"compaction",
            "data":{"command":9,"through":9,"status":"cancelled","reason":"stopped"}}),
    );
    c.ok(&stop, json!({"sequence":10}));
    h.barrier(&mut c, 6).await;
    h.cancel().await;
    assert!(collect_stops(&mut h, &mut c, 7).await.is_empty());
    c.reject(&compact, "compaction_cancelled");
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    assert!(collect_stops(&mut h, &mut c, 9).await.is_empty());
    h.finish().await;
}

async fn cancel_before_manual_start() -> (Harness, Controls, Value, Value) {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "/compact").await;
    let compact = c.call("session.context.compact").await;
    assert!(h.answer(3).await["result"]["messageId"].is_string());
    h.state("running").await;
    c.event("main", compact_command(9));
    h.cancel().await;
    let first = c.call("session.stop").await;
    assert_eq!(first["params"]["branchId"], "main");
    (h, c, compact, first)
}

#[tokio::test]
async fn later_compaction_can_be_stopped_before_the_previous_stop_replies() {
    let (mut h, mut c, compact, first) = cancel_before_manual_start().await;
    c.reject(&compact, "compaction_cancelled");
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    c.event("main", compacting(11));
    h.state("running").await;
    h.cancel().await;
    assert_eq!(collect_stops(&mut h, &mut c, 5).await, ["main"]);
    c.ok(&first, json!({}));
    assert!(collect_stops(&mut h, &mut c, 7).await.is_empty());
    c.event("main", compacted(12, 11, "cancelled"));
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    h.finish().await;
}

#[tokio::test]
async fn later_compaction_cancellation_expires_on_an_unsequenced_reply_or_its_end() {
    for (command_first, end_first) in [(false, false), (true, false), (false, true)] {
        let (mut h, mut c, compact, first) = cancel_before_manual_start().await;
        c.event("main", compacting(11));
        h.barrier(&mut c, 4).await;
        h.cancel().await;
        assert!(collect_stops(&mut h, &mut c, 5).await.is_empty());
        if end_first {
            c.event("main", compacted(12, 11, "cancelled"));
            c.event("main", compacting(14));
            h.barrier(&mut c, 7).await;
        }
        if command_first {
            c.reject(&compact, "compaction_cancelled");
        } else {
            c.ok(&first, json!({}));
        }
        let stops = collect_stops(&mut h, &mut c, 8).await;
        if end_first {
            assert!(stops.is_empty());
            c.event("main", compacted(15, 14, "completed"));
        } else {
            if command_first {
                assert!(stops.is_empty());
                h.cancel().await;
                assert_eq!(collect_stops(&mut h, &mut c, 12).await, ["main"]);
            } else {
                assert_eq!(stops, ["main"]);
            }
            c.event("main", compacted(12, 11, "cancelled"));
        }
        if command_first {
            c.ok(&first, json!({}));
        } else {
            c.reject(&compact, "compaction_cancelled");
        }
        assert_eq!(h.state("idle").await["stopReason"], "cancelled");
        assert!(collect_stops(&mut h, &mut c, 10).await.is_empty());
        h.finish().await;
    }
}

#[tokio::test]
async fn manual_compaction_starting_after_cancel_does_not_trigger_another_stop() {
    let (mut h, mut c, compact, first) = cancel_before_manual_start().await;
    c.ok(&first, json!({}));
    c.event("main", compacting(11));
    assert!(collect_stops(&mut h, &mut c, 20).await.is_empty());
    c.event("main", compacted(12, 11, "cancelled"));
    c.reject(&compact, "compaction_cancelled");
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
        let mut finished = compacted(11, 10, "completed");
        finished["missingSections"] = json!(["Next Step"]);
        c.event("main", finished);
        if let Some(call) = compact {
            c.ok(&call, json!({"status":"completed"}));
        }
        let mut frame = h.frame().await;
        if frame["params"]["update"]["status"] == "in_progress" {
            frame = h.frame().await;
        }
        let update = &frame["params"]["update"];
        assert_eq!(update["status"], "completed", "{frame}");
        assert_eq!(
            update["_meta"]["lody"]["missingSections"],
            json!(["Next Step"]),
            "{frame}"
        );
        assert_eq!(h.state("idle").await["stopReason"], "end_turn");
        h.request(4, "session/list", json!({})).await;
        c.answer("session.list", json!([])).await;
        assert_eq!(h.frame().await["id"], 4);
        h.finish().await;
    }
}

impl Harness {
    async fn cancel_request(&mut self, id: u64) {
        send(
            &mut self.writer,
            json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":id}}),
        )
        .await;
    }

    async fn barrier(&mut self, c: &mut Controls, id: u64) {
        self.request(id, "session/list", json!({})).await;
        c.answer("session.list", json!([])).await;
        assert!(self.answer(id).await["result"].is_object());
    }
}

#[tokio::test]
async fn closing_and_losing_the_daemon_cannot_reverse_a_session_cancellation() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "pending").await;
    let first = c.call("session.submit").await;
    h.cancel().await;
    let stop = c.stop_submission().await;
    assert_eq!(
        stop["params"]["submissionId"],
        first["params"]["submissionId"]
    );
    h.barrier(&mut c, 4).await;
    h.request(5, "session/close", json!({"sessionId":"session"}))
        .await;
    h.barrier(&mut c, 6).await;
    c.frames.send(json!("replacement")).unwrap();
    assert_eq!(
        h.answer(5).await["error"]["data"]["code"],
        "daemon_unavailable"
    );
    c.attach("main").await;
    let read = c.call("session.input_lookup").await;
    assert_eq!(
        read["params"]["submissionId"],
        first["params"]["submissionId"]
    );
    c.ok(&read, json!({"status":"unknown"}));
    let result = h.answer(3).await;
    assert_eq!(result["error"]["data"]["code"], "submission_unknown");
    assert_eq!(
        result["error"]["data"]["submissionId"],
        first["params"]["submissionId"]
    );
    let retry = c.stop_submission().await;
    assert_eq!(retry["params"], stop["params"]);
    c.ok(&retry, stop_none());
    h.barrier(&mut c, 7).await;
    h.finish().await;
}

async fn reconnect_queued(h: &mut Harness, c: &mut Controls) -> (Value, Value) {
    c.event("main", turn("active", 9, None));
    h.state("running").await;
    h.prompt(3, "queued").await;
    c.unseen().await;
    let event = c.queued("held", 10).await;
    h.unkeyed(4, "/usage").await;
    h.answer(4).await;
    assert_eq!(
        h.frame().await["params"]["update"]["sessionUpdate"],
        "agent_message"
    );
    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    c.answer(
        "session.attach",
        json!({"sequence":10,"model":{"providerId":"test","modelId":"model"}}),
    )
    .await;
    c.directory("main").await;
    c.answer("session.history", page(10, json!([]))).await;
    (event, c.call("session.input_lookup").await)
}

#[tokio::test]
async fn a_failed_reconnect_read_does_not_replace_withdrawal_on_cancel_or_close() {
    for close in [false, true] {
        let (mut h, mut c) = open(false).await;
        let (event, read) = reconnect_queued(&mut h, &mut c).await;
        if close {
            h.request(5, "session/close", json!({"sessionId":"session"}))
                .await;
        } else {
            h.cancel().await;
        }
        h.barrier(&mut c, 6).await;
        c.reject(&read, "service_reloading");
        let w = c.stop_submission().await;
        assert_eq!(w["params"]["submissionId"], event["data"]["submission_id"]);
        c.ok(&w, withdrawn(11));
        assert_eq!(h.answer(3).await["error"]["code"], -32800);
        if close {
            c.close_alone().await;
            assert_eq!(h.answer(5).await["result"], json!({}));
        } else {
            c.answer("session.stop", json!({})).await;
            c.event("main", turn("active", 12, Some("cancelled")));
            assert_eq!(h.state("idle").await["stopReason"], "cancelled");
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn an_unchecked_input_retries_on_a_timer_or_when_the_same_key_arrives() {
    for retry in [true, false] {
        let (mut h, mut c) = open(false).await;
        let (event, read) = reconnect_queued(&mut h, &mut c).await;
        c.reject(&read, "service_reloading");
        h.barrier(&mut c, 5).await;
        if retry {
            h.prompt(6, "queued").await;
        }
        let again = c.call("session.input_lookup").await;
        assert_eq!(
            read["params"]["submissionId"],
            again["params"]["submissionId"]
        );
        c.ok(&again, accepted("main", event, "released"));
        assert_eq!(h.answer(3).await["result"]["messageId"], "held");
        if retry {
            assert_eq!(h.answer(6).await["result"]["messageId"], "held");
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn cached_retries_bypass_a_slow_lookup_even_when_cancelled_or_closed() {
    for cancel in ["request", "session", "close"] {
        let (mut h, mut c) = open(false).await;
        h.prompt(3, "done").await;
        c.unseen().await;
        c.queued("original", 9).await;
        c.event("main", terminal("original", 10, "applied"));
        assert_eq!(h.answer(3).await["result"]["messageId"], "original");
        c.event("main", turn("a", 11, None));
        h.state("running").await;
        c.event("main", terminal("original", 12, "consumed"));
        c.event("main", turn("a", 13, Some("done")));
        h.state("idle").await;
        h.prompt(4, "slow").await;
        let blocked = c.call("session.input_lookup").await;
        h.prompt(5, "done").await;
        match cancel {
            "request" => h.cancel_request(5).await,
            "session" => {
                h.cancel().await;
            }
            _ => {
                h.request(6, "session/close", json!({"sessionId":"session"}))
                    .await
            }
        }
        assert_eq!(h.answer(5).await["result"]["messageId"], "original");
        c.reject(&blocked, "operation_interrupted");
        assert_eq!(
            h.answer(4).await["error"]["data"]["nativeAppError"],
            "operation_interrupted"
        );
        if cancel == "close" {
            assert_eq!(h.answer(6).await["error"]["code"], -32001);
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn cancelling_a_key_before_it_reaches_the_front_checks_every_deleted_slot() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "first").await;
    let first = c.call("session.submit").await;
    h.prompt(4, "other").await;
    h.cancel_request(4).await;
    let old = c.call("session.input_lookup").await;
    c.ok(
        &old,
        accepted("main", input(&old, "withdrawn", 1), "deleted"),
    );
    let latest = c.call("session.input_lookup").await;
    assert_ne!(
        old["params"]["submissionId"],
        latest["params"]["submissionId"]
    );
    c.ok(
        &latest,
        accepted("main", input(&latest, "original", 2), "released"),
    );
    assert_eq!(h.answer(4).await["result"]["messageId"], "original");
    c.reject(&first, "input_blocked");
    assert_eq!(h.answer(3).await["error"]["code"], -32001);
    h.finish().await;
}

#[tokio::test]
async fn failed_reads_after_an_uncertain_submit_preserve_the_submission_identity() {
    for lost in [false, true] {
        let (mut h, mut c) = open(false).await;
        h.unkeyed(3, "unconfirmed").await;
        let first = c.call("session.submit").await;
        if lost {
            h.cancel().await;
            let stop = c.stop_submission().await;
            assert_eq!(
                stop["params"]["submissionId"],
                first["params"]["submissionId"]
            );
            h.barrier(&mut c, 4).await;
            c.frames.send(json!("fixture")).unwrap();
            c.attach("main").await;
        } else {
            c.reject(&first, "submission_unknown");
        }
        let read = c.call("session.input_lookup").await;
        c.reject(&read, "operation_interrupted");
        let answer = h.answer(3).await;
        let data = &answer["error"]["data"];
        assert_eq!(data["code"], "submission_unknown");
        assert_eq!(data["submissionId"], first["params"]["submissionId"]);
        h.finish().await;
    }
}

fn replaced(old: &str, new: &str, seq: u64) -> Value {
    let mut event = terminal(old, seq, "deleted");
    event["replacedBy"] = json!(new);
    event
}

#[tokio::test]
async fn a_live_edit_follows_the_new_identity_even_when_its_release_arrives_first() {
    for early in [true, false] {
        let (mut h, mut c) = open(false).await;
        h.prompt(3, "edited").await;
        c.unseen().await;
        c.queued("old", 9).await;
        if early {
            c.event("main", terminal("new", 10, "applied"));
        }
        c.event("main", replaced("old", "new", 11));
        if !early {
            c.event("main", terminal("new", 12, "applied"));
        }
        assert_eq!(h.answer(3).await["result"]["messageId"], "new");
        h.prompt(4, "edited").await;
        assert_eq!(h.answer(4).await["result"]["messageId"], "new");
        h.finish().await;
    }
}

#[tokio::test]
async fn a_stale_withdraw_reply_cannot_cancel_the_replacement() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "edited").await;
    c.unseen().await;
    let old_ev = c.queued("old", 9).await;
    h.barrier(&mut c, 5).await;
    h.cancel_request(3).await;
    let stop = c.stop_submission().await;
    assert_eq!(
        stop["params"]["submissionId"],
        old_ev["data"]["submission_id"]
    );
    c.event("main", replaced("old", "new", 10));
    h.barrier(&mut c, 4).await;
    c.ok(&stop, withdrawn(11));
    assert_eq!(h.answer(3).await["error"]["code"], -32800);
    h.finish().await;
}

#[tokio::test]
async fn receipt_retries_follow_the_latest_edit_and_only_reinsert_after_actual_deletion() {
    for submit in [false, true] {
        for state in ["released", "queued", "deleted"] {
            let (mut h, mut c) = open(true).await;
            h.prompt(3, "edited").await;
            let query = c.call("session.input_lookup").await;
            let call = if submit {
                c.ok(&query, json!({"status":"unknown"}));
                c.call("session.submit").await
            } else {
                query.clone()
            };
            let mut reply = accepted("old", input(&query, "old", 1), state);
            if submit {
                reply.as_object_mut().unwrap().remove("status");
            }
            reply["replacedBy"] = json!("latest");
            c.ok(&call, reply);
            let expected = match state {
                "queued" => {
                    c.event("old", terminal("latest", 2, "applied"));
                    "latest"
                }
                "deleted" => {
                    c.unseen().await;
                    let retry = c.call("session.submit").await;
                    assert_ne!(
                        retry["params"]["submissionId"],
                        query["params"]["submissionId"]
                    );
                    c.ok(&retry, inserted(&retry, input(&retry, "new", 9)));
                    c.event("main", terminal("new", 10, "applied"));
                    "new"
                }
                _ => "latest",
            };
            assert_eq!(h.answer(3).await["result"]["messageId"], expected);
            h.prompt(4, "edited").await;
            assert_eq!(h.answer(4).await["result"]["messageId"], expected);
            h.finish().await;
        }
    }
}

#[tokio::test]
async fn ending_a_branch_after_release_before_consumption_preserves_the_receipt() {
    let (mut h, mut c) = open(true).await;
    h.prompt(3, "interrupted").await;
    let query = c.call("session.input_lookup").await;
    let original = input(&query, "released", 3);
    c.ok(&query, accepted("old", original.clone(), "queued"));
    c.event("old", terminal("released", 7, "deleted"));
    let check = c.call("session.input_lookup").await;
    assert_eq!(
        check["params"]["submissionId"],
        query["params"]["submissionId"]
    );
    c.ok(&check, accepted("old", original.clone(), "released"));
    assert_eq!(h.answer(3).await["result"]["messageId"], "released");
    h.prompt(4, "interrupted").await;
    assert_eq!(h.answer(4).await["result"]["messageId"], "released");
    h.finish().await;

    let (mut h, mut c) = open(true).await;
    h.prompt(3, "interrupted").await;
    let retry = c.call("session.input_lookup").await;
    assert_eq!(
        retry["params"]["submissionId"],
        query["params"]["submissionId"]
    );
    c.ok(&retry, accepted("old", original, "released"));
    assert_eq!(h.answer(3).await["result"]["messageId"], "released");
    h.barrier(&mut c, 4).await;
    h.finish().await;
}

#[tokio::test]
async fn a_failed_read_between_withdrawals_keeps_reconciliation_live_after_close_fails() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "queued").await;
    let held = c.queued("held", 9).await;
    h.barrier(&mut c, 6).await;
    h.request(4, "session/close", json!({"sessionId":"session"}))
        .await;
    let first = c.stop_submission().await;
    assert_eq!(
        first["params"]["submissionId"],
        held["data"]["submission_id"]
    );
    c.reject(&first, "operation_interrupted");
    let read = c.call("session.input_lookup").await;
    c.reject(&read, "service_reloading");
    let retry = c.stop_submission().await;
    assert_eq!(
        retry["params"]["submissionId"],
        held["data"]["submission_id"]
    );
    c.reject(&retry, "operation_interrupted");
    assert_eq!(
        h.answer(4).await["error"]["data"]["nativeAppError"],
        "operation_interrupted"
    );
    let check = c.call("session.input_lookup").await;
    assert_eq!(
        check["params"]["submissionId"],
        read["params"]["submissionId"]
    );
    c.ok(&check, accepted("main", held, "released"));
    assert_eq!(h.answer(3).await["result"]["messageId"], "held");
    h.barrier(&mut c, 5).await;
    h.finish().await;
}

async fn expect_receipt_retry(h: &mut Harness, c: &mut Controls, initial: &Value) {
    let retry = tokio::select! {
        retry = c.call("session.input_lookup") => retry,
        reply = h.answer(3) => panic!("prompt settled before receipt retry: {reply}"),
    };
    assert_eq!(
        retry["params"]["submissionId"],
        initial["params"]["submissionId"]
    );
    c.ok(
        &retry,
        accepted("main", input(initial, "original", 9), "released"),
    );
    assert_eq!(h.answer(3).await["result"]["messageId"], "original");
}

#[tokio::test]
async fn reload_during_first_key_lookup_rechecks_before_replying() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "known").await;
    let first = c.call("session.input_lookup").await;
    c.reject(&first, "service_reloading");
    expect_receipt_retry(&mut h, &mut c, &first).await;
    h.finish().await;
}

#[tokio::test]
async fn reload_during_submit_rechecks_before_replying() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "known").await;
    c.unseen().await;
    let first = c.call("session.submit").await;
    c.reject(&first, "submission_unknown");
    expect_receipt_retry(&mut h, &mut c, &first).await;
    h.finish().await;
}

#[tokio::test]
async fn reload_during_submit_and_lookup_rechecks_before_replying() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "known").await;
    c.unseen().await;
    let first = c.call("session.submit").await;
    c.reject(&first, "submission_unknown");
    let read = c.call("session.input_lookup").await;
    c.reject(&read, "service_reloading");
    expect_receipt_retry(&mut h, &mut c, &first).await;
    h.finish().await;
}

#[tokio::test]
async fn reload_during_request_cancellation_never_submits_a_missing_key() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "cancel").await;
    let first = c.call("session.input_lookup").await;
    c.reject(&first, "service_reloading");
    h.cancel_request(3).await;
    h.barrier(&mut c, 4).await;
    let retry = c.call("session.input_lookup").await;
    assert_eq!(retry["params"], first["params"]);
    c.ok(&retry, json!({"status":"unknown"}));
    assert_eq!(h.answer(3).await["error"]["code"], -32800);
    h.barrier(&mut c, 5).await;
    h.finish().await;
}

#[tokio::test]
async fn reload_during_session_cancel_withdraws_the_recovered_input() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "queued").await;
    let first = c.call("session.submit").await;
    c.reject(&first, "submission_unknown");
    let read = c.call("session.input_lookup").await;
    c.reject(&read, "service_reloading");
    h.cancel().await;
    let stop = c.stop_submission().await;
    assert_eq!(
        stop["params"]["submissionId"],
        first["params"]["submissionId"]
    );
    c.ok(&stop, stop_none());
    h.barrier(&mut c, 4).await;
    let retry = c.call("session.input_lookup").await;
    assert_eq!(retry["params"], read["params"]);
    c.ok(&retry, accepted("main", input(&first, "held", 9), "queued"));
    let withdraw = c.stop_submission().await;
    assert_eq!(
        withdraw["params"]["submissionId"],
        first["params"]["submissionId"]
    );
    c.ok(&withdraw, withdrawn(10));
    assert_eq!(h.answer(3).await["error"]["code"], -32800);
    h.finish().await;
}

#[tokio::test]
async fn reload_during_close_keeps_a_released_receipt() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "done").await;
    let first = c.call("session.input_lookup").await;
    c.reject(&first, "service_reloading");
    h.request(4, "session/close", json!({"sessionId":"session"}))
        .await;
    h.barrier(&mut c, 5).await;
    expect_receipt_retry(&mut h, &mut c, &first).await;
    c.close_alone().await;
    assert_eq!(h.answer(4).await["result"], json!({}));
    h.finish().await;
}

#[tokio::test]
async fn reload_during_disconnect_retires_the_old_lookup() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "reload-disconnect").await;
    let first = c.call("session.input_lookup").await;
    let sid = first["params"]["submissionId"].as_str().unwrap();
    let (paused, release) = dim_acp::lookup_gate::install(sid.to_owned());
    c.reject(&first, "service_reloading");
    tokio::select! {
        ready = timeout_at(c.deadline, paused) => ready.unwrap().unwrap(),
        reply = h.answer(3) => panic!("prompt settled before disconnect: {reply}"),
    }
    c.frames.send(json!("fixture")).unwrap();
    c.attach("main").await;
    let current = c.call("session.input_lookup").await;
    assert_eq!(current["params"], first["params"]);
    release.send(()).unwrap();
    h.barrier(&mut c, 5).await;
    c.ok(
        &current,
        accepted("main", input(&first, "original", 9), "released"),
    );
    assert_eq!(h.answer(3).await["result"]["messageId"], "original");
    h.barrier(&mut c, 6).await;
    h.finish().await;
}

async fn persistent_reload(sent: bool) {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "known").await;
    if sent {
        c.unseen().await;
        let submit = c.call("session.submit").await;
        c.reject(&submit, "submission_unknown");
    }
    let first = c.call("session.input_lookup").await;
    let start = Instant::now();
    c.reject(&first, "service_reloading");
    let answer = loop {
        tokio::select! {
            retry = c.call("session.input_lookup") => {
                assert_eq!(retry["params"], first["params"]);
                c.reject(&retry, "service_reloading");
            }
            reply = h.answer(3) => break reply,
        }
    };
    assert!(start.elapsed() >= Duration::from_millis(4750), "{answer}");
    let data = &answer["error"]["data"];
    if sent {
        assert_eq!(data["code"], "submission_unknown");
        assert_eq!(data["submissionId"], first["params"]["submissionId"]);
    } else {
        assert_eq!(data["nativeAppError"], "service_reloading");
    }
    h.finish().await;
}

#[tokio::test]
async fn persistent_reload_before_submission_returns_the_read_error() {
    persistent_reload(false).await;
}

#[tokio::test]
async fn persistent_reload_after_submission_preserves_its_identity() {
    persistent_reload(true).await;
}

#[tokio::test]
async fn reload_during_submit_refusal_returns_the_original_error() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "refused").await;
    let submit = c.call("session.submit").await;
    c.reject(&submit, "service_reloading");
    tokio::select! {
        reply = h.answer(3) => assert_eq!(reply["error"]["data"]["nativeAppError"], "service_reloading"),
        call = c.native.recv() => panic!("unexpected call after a definitive refusal: {call:?}"),
    }
    h.finish().await;
}

#[tokio::test]
async fn close_reports_failed_withdrawal_even_with_a_blocked_retry() {
    let (mut h, mut c) = open(false).await;
    c.event("main", turn("active", 9, None));
    h.state("running").await;
    h.prompt(3, "duplicate").await;
    c.unseen().await;
    let queued = c.queued("held", 10).await;
    h.unkeyed(4, "/usage").await;
    h.answer(4).await;
    h.cancel_request(3).await;
    let withdraw = c.stop_submission().await;
    h.prompt(5, "duplicate").await;
    h.request(6, "session/close", json!({"sessionId":"session"}))
        .await;
    h.barrier(&mut c, 7).await;
    c.reject(&withdraw, "operation_interrupted");
    c.answer("session.input_lookup", accepted("main", queued, "queued"))
        .await;
    let second = c.stop_submission().await;
    c.reject(&second, "service_reloading");
    let close = tokio::time::timeout(Duration::from_secs(3), h.answer(6))
        .await
        .unwrap();
    assert_eq!(
        close["error"]["data"]["nativeAppError"],
        "service_reloading"
    );
    h.unkeyed(8, "/usage").await;
    assert!(h.answer(8).await["result"]["messageId"].is_string());
    h.unkeyed(9, "new").await;
    c.queued("new", 11).await;
    for (mid, seq) in [("held", 12), ("new", 13)] {
        c.event("main", terminal(mid, seq, "applied"));
    }
    for id in [3, 5, 9] {
        assert_eq!(
            h.answer(id).await["result"]["messageId"],
            if id == 9 { "new" } else { "held" }
        );
    }
    h.request(10, "session/close", json!({"sessionId":"session"}))
        .await;
    c.close_alone().await;
    assert_eq!(h.answer(10).await["result"], json!({}));
    h.finish().await;
}

#[tokio::test]
async fn external_close_settles_all_waiters_even_after_shutdown_starts() {
    for sent in [false, true] {
        let (mut h, mut c) = open(false).await;
        let lookup = if sent {
            None
        } else {
            h.prompt(3, "pending").await;
            Some(c.call("session.input_lookup").await)
        };
        h.request(4, "session/close", json!({"sessionId":"session"}))
            .await;
        let close = if sent {
            Some(c.call("session.branches").await)
        } else {
            None
        };
        h.request(5, "session/close", json!({"sessionId":"session"}))
            .await;
        h.barrier(&mut c, 6).await;
        c.frames
            .send(
                json!({"jsonrpc":"2.0","method":"session.closed","params":{"sessionId":"session"}}),
            )
            .unwrap();
        if let Some(call) = lookup {
            assert_eq!(h.answer(3).await["error"]["code"], -32001);
            c.ok(&call, json!({"status":"unknown"}));
        }
        for id in [4, 5] {
            assert_eq!(h.answer(id).await["result"], json!({}));
        }
        if let Some(call) = close {
            c.reject(&call, "operation_interrupted");
            h.barrier(&mut c, 7).await;
        }
        h.request(8, "session/close", json!({"sessionId":"session"}))
            .await;
        assert_eq!(h.answer(8).await["result"], json!({}));
        h.barrier(&mut c, 9).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn waiting_delete_requires_its_own_result_after_external_close() {
    for succeeds in [false, true] {
        let (mut h, mut c) = open(false).await;
        h.prompt(3, "pending").await;
        let lookup = c.call("session.input_lookup").await;
        for id in [4, 5] {
            h.request(id, "session/delete", json!({"sessionId":"session"}))
                .await;
        }
        h.barrier(&mut c, 6).await;
        c.frames
            .send(
                json!({"jsonrpc":"2.0","method":"session.closed","params":{"sessionId":"session"}}),
            )
            .unwrap();
        assert_eq!(h.answer(3).await["error"]["code"], -32001);
        c.ok(&lookup, json!({"status":"unknown"}));
        let delete = tokio::select! {
            call = c.call("session.delete") => call,
            frame = h.frame() => panic!("delete replied before deletion: {frame}"),
        };
        assert_eq!(
            delete["params"],
            json!({"sessionId":"session","requireInactive":true})
        );
        if succeeds {
            c.ok(&delete, json!({"deleted":true}));
        } else {
            c.reject(&delete, "session_active");
        }
        for id in [4, 5] {
            let answer = h.answer(id).await;
            if succeeds {
                assert_eq!(answer["result"], json!({}));
            } else {
                assert_eq!(answer["error"]["data"]["nativeAppError"], "session_active");
            }
        }
        h.barrier(&mut c, 7).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn compact_reply_settles_without_a_start_notification() {
    for error in ["compaction_cancelled", "session_closed"] {
        let (mut h, mut c) = open(false).await;
        h.unkeyed(3, "/compact").await;
        let compact = c.call("session.context.compact").await;
        h.answer(3).await;
        h.state("running").await;
        c.reject(&compact, error);
        let idle = tokio::time::timeout(Duration::from_secs(3), h.state("idle"))
            .await
            .unwrap();
        assert_eq!(idle["stopReason"], "cancelled");
        h.finish().await;
    }
}

#[tokio::test]
async fn cancellation_waits_for_a_new_manual_compaction_after_the_previous_one_ends() {
    cancel_after_compaction_end(false).await;
    cancel_after_compaction_end(true).await;
}

async fn cancel_after_compaction_end(intervening_turn: bool) {
    let (mut h, mut c) = open(false).await;
    c.event("main", compact_command(9));
    c.event("main", compacting(10));
    h.state("running").await;
    h.unkeyed(3, "/compact").await;
    let compact = c.call("session.context.compact").await;
    h.answer(3).await;
    c.event("main", compacted(12, 10, "completed"));
    h.barrier(&mut c, 6).await;
    h.cancel().await;
    assert!(collect_stops(&mut h, &mut c, 7).await.is_empty());
    if intervening_turn {
        c.event("main", turn("other", 13, None));
        c.event("main", turn("other", 14, Some("done")));
        h.barrier(&mut c, 13).await;
        h.cancel().await;
        assert!(collect_stops(&mut h, &mut c, 14).await.is_empty());
    }
    c.event("main", compacting(15));
    let stop = c.call("session.stop").await;
    assert_eq!(
        stop["params"],
        json!({"sessionId":"session","branchId":"main"})
    );
    h.cancel().await;
    assert!(collect_stops(&mut h, &mut c, 11).await.is_empty());
    c.event("main", compacted(17, 15, "cancelled"));
    c.ok(&stop, json!({"sequence":17}));
    c.reject(&compact, "compaction_cancelled");
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    assert!(collect_stops(&mut h, &mut c, 9).await.is_empty());
    h.finish().await;
}

async fn cancel_during_withdrawal(
    before: Vec<Value>,
    during: Vec<Value>,
) -> (Harness, Controls, Value) {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "/compact").await;
    let compact = c.call("session.context.compact").await;
    h.answer(3).await;
    h.state("running").await;
    h.unkeyed(4, "held").await;
    c.queued("held", 9).await;
    for event in before {
        c.event("main", event);
    }
    h.barrier(&mut c, 5).await;
    h.cancel().await;
    let withdraw = c.stop_submission().await;
    for event in during {
        c.event("main", event);
    }
    h.barrier(&mut c, 6).await;
    c.ok(&withdraw, withdrawn(15));
    assert_eq!(h.answer(4).await["error"]["code"], -32800);
    (h, c, compact)
}

async fn require_fresh_cancel(before: Vec<Value>, mut during: Vec<Value>, started: bool) {
    if started {
        during.extend([compact_command(13), compacting(14)]);
    }
    let (mut h, mut c, compact) = cancel_during_withdrawal(before, during).await;
    assert!(collect_stops(&mut h, &mut c, 7).await.is_empty());
    if !started {
        c.event("main", compact_command(16));
        assert!(collect_stops(&mut h, &mut c, 9).await.is_empty());
    }
    h.cancel().await;
    let stop = c.call("session.stop").await;
    assert_eq!(
        stop["params"],
        json!({"sessionId":"session","branchId":"main"})
    );
    if !started {
        c.event("main", compacting(17));
    }
    c.event(
        "main",
        compacted(19, if started { 14 } else { 17 }, "cancelled"),
    );
    c.ok(&stop, json!({"sequence":18}));
    c.ok(&compact, json!({"status":"completed","sequence":12}));
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    assert!(collect_stops(&mut h, &mut c, 11).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn compaction_ending_during_withdrawal_does_not_stop_the_next_accepted_command() {
    require_fresh_cancel(
        vec![compact_command(10), compacting(11)],
        vec![compacted(12, 11, "completed")],
        false,
    )
    .await;
}

#[tokio::test]
async fn compaction_ending_during_withdrawal_does_not_stop_the_next_running_compaction() {
    require_fresh_cancel(
        vec![compact_command(10), compacting(11)],
        vec![compacted(12, 11, "completed")],
        true,
    )
    .await;
}

#[tokio::test]
async fn first_compaction_seen_during_withdrawal_expires_the_stop_at_its_end() {
    require_fresh_cancel(
        vec![],
        vec![
            compact_command(10),
            compacting(11),
            compacted(12, 11, "completed"),
        ],
        false,
    )
    .await;
}

#[tokio::test]
async fn unstarted_compaction_ending_during_withdrawal_expires_the_stop() {
    let end = json!({"id":"end","sequence":12,"create_at":1,"type":"context","name":"compaction",
        "data":{"command":10,"through":10,"status":"cancelled","reason":"stopped"}});
    let (mut h, mut c, compact) =
        cancel_during_withdrawal(vec![], vec![compact_command(10), end]).await;
    c.event("main", compact_command(16));
    assert!(collect_stops(&mut h, &mut c, 7).await.is_empty());
    h.cancel().await;
    assert_eq!(collect_stops(&mut h, &mut c, 9).await, ["main"]);
    c.reject(&compact, "compaction_cancelled");
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    h.finish().await;
}

#[tokio::test]
async fn automatic_compaction_ending_during_withdrawal_keeps_the_manual_stop() {
    let mut automatic = compacting(11);
    automatic["data"] = json!({"trigger":"threshold","strategy":"summary","through":10});
    let (mut h, mut c, compact) =
        cancel_during_withdrawal(vec![], vec![automatic, compacted(12, 11, "completed")]).await;
    c.event("main", compact_command(16));
    assert_eq!(collect_stops(&mut h, &mut c, 7).await, ["main"]);
    c.reject(&compact, "compaction_cancelled");
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    h.finish().await;
}

#[tokio::test]
async fn compaction_expiry_releases_new_prompts_and_preserves_normal_completion() {
    let (mut h, mut c, compact) = cancel_during_withdrawal(
        vec![compact_command(10), compacting(11)],
        vec![compacted(12, 11, "completed")],
    )
    .await;
    h.unkeyed(7, "next").await;
    c.queued("next", 16).await;
    c.event("main", terminal("next", 17, "applied"));
    assert_eq!(h.answer(7).await["result"]["messageId"], "next");
    c.ok(&compact, json!({"status":"completed","sequence":12}));
    assert_eq!(h.state("idle").await["stopReason"], "end_turn");
    assert!(collect_stops(&mut h, &mut c, 8).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn a_new_turn_discards_the_stop_waiting_for_a_manual_compaction_start() {
    for reply_first in [true, false] {
        let (mut h, mut c) = open(false).await;
        c.event("main", compacting(10));
        h.state("running").await;
        h.unkeyed(3, "/compact").await;
        let compact = c.call("session.context.compact").await;
        h.answer(3).await;
        c.event("main", compacted(11, 10, "completed"));
        h.barrier(&mut c, 4).await;
        h.cancel().await;
        assert!(collect_stops(&mut h, &mut c, 5).await.is_empty());
        c.event("main", turn("later", 12, None));
        let mut start = compacting(14);
        start["data"]["turn_id"] = json!("later");
        c.event("main", start);
        assert!(collect_stops(&mut h, &mut c, 7).await.is_empty());
        c.event("main", compacted(15, 14, "completed"));
        let reply = json!({"status":"completed","sequence":15});
        let end = turn("later", 16, Some("done"));
        if reply_first {
            c.ok(&compact, reply);
            h.barrier(&mut c, 9).await;
            c.event("main", end);
        } else {
            c.event("main", end);
            h.barrier(&mut c, 9).await;
            c.ok(&compact, reply);
        }
        assert_eq!(h.state("idle").await["stopReason"], "end_turn");
        assert!(collect_stops(&mut h, &mut c, 10).await.is_empty());
        h.finish().await;
    }
}

#[tokio::test]
async fn a_new_turn_discards_the_compaction_stop_waiting_for_withdrawal() {
    let (mut h, mut c) = open(false).await;
    c.event("main", compacting(10));
    h.state("running").await;
    h.unkeyed(3, "held").await;
    c.queued("held", 11).await;
    h.barrier(&mut c, 4).await;
    h.cancel().await;
    let withdraw = c.stop_submission().await;
    c.event("main", turn("later", 12, None));
    h.barrier(&mut c, 5).await;
    c.ok(&withdraw, withdrawn(13));
    assert_eq!(h.answer(3).await["error"]["code"], -32800);
    assert!(collect_stops(&mut h, &mut c, 6).await.is_empty());
    h.unkeyed(8, "next").await;
    c.queued("next", 14).await;
    c.event("main", turn("later", 15, Some("done")));
    assert!(collect_stops(&mut h, &mut c, 9).await.is_empty());
    c.event("main", compacted(16, 10, "completed"));
    assert_eq!(h.state("idle").await["stopReason"], "end_turn");
    c.event("main", terminal("next", 17, "applied"));
    assert_eq!(h.answer(8).await["result"]["messageId"], "next");
    h.finish().await;
}

#[tokio::test]
async fn deferred_compaction_cancellation_does_not_block_a_named_turn_stop() {
    let (mut h, mut c) = open(false).await;
    c.event("main", compacting(10));
    h.state("running").await;
    h.unkeyed(3, "/compact").await;
    let compact = c.call("session.context.compact").await;
    h.answer(3).await;
    c.event("main", compacted(11, 10, "completed"));
    h.barrier(&mut c, 4).await;
    h.cancel().await;
    assert!(collect_stops(&mut h, &mut c, 5).await.is_empty());
    c.event("main", turn("later", 12, None));
    h.barrier(&mut c, 7).await;
    h.cancel().await;
    let stop = c.call("session.stop").await;
    assert_eq!(stop["params"]["turnId"], "later");
    c.event("main", turn("later", 13, Some("cancelled")));
    c.ok(&stop, json!({"stopped":true,"sequence":13}));
    c.event("main", compacting(14));
    assert!(collect_stops(&mut h, &mut c, 8).await.is_empty());
    c.event("main", compacted(15, 14, "completed"));
    c.ok(&compact, json!({"status":"completed","sequence":15}));
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    assert!(collect_stops(&mut h, &mut c, 10).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn cancellation_after_compaction_does_not_stop_the_branch_while_awaiting_the_reply() {
    for shared in [false, true] {
        let (mut h, mut c) = open(false).await;
        if shared {
            c.event("main", compacting(10));
            h.state("running").await;
        }
        h.unkeyed(3, "/compact").await;
        let compact = c.call("session.context.compact").await;
        h.answer(3).await;
        if shared {
            h.cancel().await;
            assert_eq!(collect_stops(&mut h, &mut c, 7).await, ["main"]);
        } else {
            h.state("running").await;
            c.event("main", compacting(10));
        }
        c.event("main", compacted(11, 10, "completed"));
        h.barrier(&mut c, 4).await;
        h.cancel().await;
        assert!(collect_stops(&mut h, &mut c, 5).await.is_empty());
        c.ok(&compact, json!({"status":"completed","sequence":11}));
        assert_eq!(h.state("idle").await["stopReason"], "end_turn");
        c.event("main", turn("another-client", 12, None));
        h.state("running").await;
        assert!(collect_stops(&mut h, &mut c, 9).await.is_empty());
        c.event("main", turn("another-client", 13, Some("done")));
        assert_eq!(h.state("idle").await["stopReason"], "end_turn");
        c.event("main", compacting(15));
        h.state("running").await;
        assert!(collect_stops(&mut h, &mut c, 11).await.is_empty());
        c.event("main", compacted(16, 15, "completed"));
        assert_eq!(h.state("idle").await["stopReason"], "end_turn");
        h.finish().await;
    }
}

#[tokio::test]
async fn shared_compaction_finishes_with_either_reply_order() {
    for first in [true, false] {
        let (mut h, mut c) = open(false).await;
        c.event("main", compacting(10));
        h.state("running").await;
        h.unkeyed(3, "/compact").await;
        let compact = c.call("session.context.compact").await;
        h.answer(3).await;
        let result = json!({"status":"completed","sequence":11});
        if first {
            c.ok(&compact, result.clone());
        }
        c.frames.send(json!({"jsonrpc":"2.0","method":"session.display","params":{"sessionId":"session","branchId":"main","item":compacted(11,10,"completed")}})).unwrap();
        if !first {
            assert_eq!(
                h.frame().await["params"]["update"]["sessionUpdate"],
                "compaction_update"
            );
            h.request(4, "session/list", json!({})).await;
            c.answer("session.list", json!([])).await;
            assert_eq!(h.frame().await["id"], 4);
            c.ok(&compact, result);
        }
        let idle = tokio::time::timeout(Duration::from_secs(3), h.state("idle"))
            .await
            .unwrap();
        assert_eq!(idle["stopReason"], "end_turn");
        h.request(5, "session/list", json!({})).await;
        c.answer("session.list", json!([])).await;
        assert_eq!(h.frame().await["id"], 5);
        h.finish().await;
    }
}

#[tokio::test]
async fn closing_filters_new_work_until_the_native_result() {
    for failure in [false, true] {
        let (mut h, mut c) = open(false).await;
        h.unkeyed(3, "/compact").await;
        let compact = c.call("session.context.compact").await;
        h.answer(3).await;
        h.state("running").await;
        h.request(4, "session/close", json!({"sessionId":"session"}))
            .await;
        let close = c.call("session.branches").await;
        c.reject(&compact, "operation_interrupted");
        assert_eq!(h.state("idle").await["stopReason"], "cancelled");
        c.event("main", compacting(10));
        c.event("main", compacted(11, 10, "cancelled"));
        c.event("main", turn("late", 12, None));
        assert_eq!(h.frame().await["params"]["update"]["status"], "in_progress");
        assert_eq!(h.frame().await["params"]["update"]["status"], "cancelled");
        h.request(5, "session/list", json!({})).await;
        c.answer("session.list", json!([])).await;
        let next = h.frame().await;
        assert_eq!(next["id"], 5, "{next}");
        if failure {
            c.reject(&close, "busy");
            h.state("running").await;
            assert_eq!(h.answer(4).await["error"]["data"]["nativeAppError"], "busy");
            c.event("main", turn("late", 13, Some("done")));
            assert_eq!(h.state("idle").await["stopReason"], "end_turn");
        } else {
            c.frames.send(json!({"jsonrpc":"2.0","method":"session.closed","params":{"sessionId":"session"}})).unwrap();
            let frame = h.frame().await;
            c.ok(&close, json!({"branches":[]}));
            h.barrier(&mut c, 6).await;
            assert_eq!(frame["id"], 4, "{frame}");
            assert_eq!(frame["result"], json!({}));
        }
        h.finish().await;
    }
}

async fn pause_after_lookup(
    h: &mut Harness,
    c: &mut Controls,
    id: &str,
) -> (Value, oneshot::Sender<()>) {
    let (paused, release) = dim_acp::lookup_gate::install(id.to_owned());
    h.request(
        3,
        "session/prompt",
        json!({"sessionId":id,"idempotencyKey":"new","prompt":[{"type":"text","text":"hello"}]}),
    )
    .await;
    let lookup = c.call("session.input_lookup").await;
    c.ok(&lookup, json!({"status":"unknown"}));
    timeout_at(c.deadline, paused).await.unwrap().unwrap();
    (lookup, release)
}

async fn recheck(
    h: &mut Harness,
    c: &mut Controls,
    lookup: Value,
    release: oneshot::Sender<()>,
) -> Value {
    h.barrier(c, 5).await;
    release.send(()).unwrap();
    let check = tokio::select! {
        call = c.call("session.input_lookup") => call,
        reply = h.answer(3) => panic!("answered before checking the key again: {reply}"),
    };
    assert_eq!(check["params"], lookup["params"]);
    check
}

#[tokio::test]
async fn cancellation_rechecks_a_missing_key_unless_the_session_is_already_closed() {
    for action in ["session/close", "session/cancel", "external"] {
        let id = "preparing";
        let (mut h, mut c) = open_session(false, id).await;
        let (lookup, release) = pause_after_lookup(&mut h, &mut c, id).await;
        let params = json!({"sessionId":id});
        let closed = json!({"jsonrpc":"2.0","method":"session.closed","params":params});
        if action == "external" {
            c.frames.send(closed).unwrap();
            let reply = h.answer(3).await;
            assert_eq!(reply["error"]["code"], -32001);
            assert_eq!(reply["error"]["data"]["code"], "daemon_unavailable");
            release.send(()).unwrap();
        } else {
            if action == "session/close" {
                h.request(4, action, params).await;
            } else {
                send(
                    &mut h.writer,
                    json!({"jsonrpc":"2.0","method":action,"params":params}),
                )
                .await;
            }
            let check = recheck(&mut h, &mut c, lookup, release).await;
            c.ok(&check, json!({"status":"unknown"}));
            assert_eq!(h.answer(3).await["error"]["code"], -32800);
            if action == "session/close" {
                c.directory("main").await;
                c.answer(
                    "session.list",
                    json!([{"sessionId":id,"attachedClients":2}]),
                )
                .await;
                assert_eq!(c.next_method().await, "session.detach");
                assert_eq!(h.answer(4).await["result"], json!({}));
            }
        }
        h.barrier(&mut c, 6).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn cancellation_rechecks_a_key_claimed_by_another_client() {
    for state in ["queued", "released"] {
        let id = "shared";
        let (mut h, mut c) = open_session(false, id).await;
        let (lookup, release) = pause_after_lookup(&mut h, &mut c, id).await;
        h.cancel_request(3).await;
        let check = recheck(&mut h, &mut c, lookup, release).await;
        c.ok(&check, accepted("main", input(&check, "other", 9), state));
        if state == "queued" {
            let withdraw = c.stop_submission().await;
            assert_eq!(
                withdraw["params"]["submissionId"],
                check["params"]["submissionId"]
            );
            c.ok(&withdraw, withdrawn(10));
            assert_eq!(h.answer(3).await["error"]["code"], -32800);
        } else {
            assert_eq!(h.answer(3).await["result"]["messageId"], "other");
        }
        h.barrier(&mut c, 6).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn old_release_after_cancellation_never_stops_a_later_turn() {
    for state in ["released", "queued", "held"] {
        let (mut h, mut c) = open(false).await;
        h.prompt(3, "previous").await;
        let lookup = c.call("session.input_lookup").await;
        if state == "held" {
            c.ok(
                &lookup,
                accepted("old", input(&lookup, "held", 9), "queued"),
            );
            h.unkeyed(7, "/usage").await;
            h.answer(7).await;
            h.state("running").await;
            h.state("idle").await;
        }
        h.cancel().await;
        let withdrawal = if state == "held" {
            Some(c.stop_submission().await)
        } else {
            None
        };
        if let Some(withdraw) = withdrawal {
            assert_eq!(
                withdraw["params"]["submissionId"],
                lookup["params"]["submissionId"]
            );
            c.ok(&withdraw, stop_none());
            c.answer(
                "session.input_lookup",
                accepted("old", input(&lookup, "held", 9), "released"),
            )
            .await;
            assert_eq!(h.answer(3).await["result"]["messageId"], "held");
        }
        h.barrier(&mut c, 4).await;
        c.event("main", turn("other", 9, None));
        h.state("running").await;
        if state != "released" {
            c.event("old", terminal("held", 10, "applied"));
        }
        if state != "held" {
            c.ok(&lookup, accepted("old", input(&lookup, "held", 9), state));
            assert_eq!(h.answer(3).await["result"]["messageId"], "held");
        }
        if state == "released" {
            h.barrier(&mut c, 8).await;
            c.event("old", terminal("held", 10, "applied"));
        }
        c.event("old", terminal("held", 11, "consumed"));
        h.barrier(&mut c, 5).await;
        c.event("main", turn("other", 10, Some("done")));
        assert_eq!(h.state("idle").await["stopReason"], "end_turn");
        h.barrier(&mut c, 6).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn close_failure_refreshes_background_work_even_when_still_idle() {
    let (mut h, mut c) = open(false).await;
    c.event("main", turn("a", 9, None));
    h.state("running").await;
    c.event("main",json!({"id":"task","sequence":10,"create_at":1,"type":"exec","name":"started","data":{"turn_id":"a","request_id":"r","call_id":"c","task_id":"job","description":"command","output_path":"/tmp/out"}}));
    h.state("running").await;
    c.event("main", turn("a", 11, Some("done")));
    assert_eq!(
        h.state("idle").await["background"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    h.request(3, "session/close", json!({"sessionId":"session"}))
        .await;
    let closing = c.call("session.branches").await;
    c.event("main",json!({"id":"end","sequence":12,"create_at":1,"type":"exec","name":"ended","data":{"task_id":"job","status":"completed","result":{"content":"done"}}}));
    assert_eq!(h.frame().await["params"]["update"]["status"], "completed");
    c.reject(&closing, "busy");
    assert_eq!(h.state("idle").await["background"], json!([]));
    let reply = h.frame().await;
    assert_eq!(reply["id"], 3);
    assert_eq!(reply["error"]["data"]["nativeAppError"], "busy");
    h.finish().await;
}

#[tokio::test]
async fn late_cancel_recheck_leaves_another_clients_later_turn_running() {
    let id = "late-retry";
    let (mut h, mut c) = open_session(false, id).await;
    let (lookup, release) = pause_after_lookup(&mut h, &mut c, id).await;
    let event = |e: Value| json!({"jsonrpc":"2.0","method":"session.event","params":{"sessionId":id,"branchId":"main","event":e}});
    let original = input(&lookup, "shared", 9);
    for e in [
        original.clone(),
        terminal("shared", 10, "applied"),
        turn("first", 11, None),
        terminal("shared", 12, "consumed"),
        turn("first", 13, Some("end_turn")),
    ] {
        c.frames.send(event(e)).unwrap();
    }
    h.state("running").await;
    h.state("idle").await;
    send(
        &mut h.writer,
        json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":id}}),
    )
    .await;
    h.barrier(&mut c, 4).await;
    c.frames.send(event(turn("later", 14, None))).unwrap();
    h.state("running").await;
    let check = recheck(&mut h, &mut c, lookup, release).await;
    c.ok(&check, accepted("main", original, "released"));
    assert_eq!(h.answer(3).await["result"]["messageId"], "shared");
    h.barrier(&mut c, 5).await;
    c.frames
        .send(event(turn("later", 15, Some("end_turn"))))
        .unwrap();
    assert_eq!(h.state("idle").await["stopReason"], "end_turn");
    h.barrier(&mut c, 6).await;
    h.finish().await;
}

#[tokio::test]
async fn late_cancel_does_not_follow_a_release_across_a_default_branch_change() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "shared").await;
    let lookup = c.call("session.input_lookup").await;
    h.cancel().await;
    h.barrier(&mut c, 4).await;
    c.ok(
        &lookup,
        accepted("main", input(&lookup, "one", 9), "released"),
    );
    assert_eq!(h.answer(3).await["result"]["messageId"], "one");
    h.unkeyed(5, "next").await;
    let first = c.call("session.submit").await;
    c.reject(&first, "branch_not_default");
    c.directory("other").await;
    c.switched("other").await;
    h.view_notice().await;
    h.changed(5).await;
    h.reload(&mut c, "other", 8).await;
    h.unkeyed(5, "next").await;
    let retry = c.call("session.submit").await;
    let next = input(&retry, "next", 9);
    c.ok(&retry, inserted(&retry, next.clone()));
    c.event("other", next);
    c.event("other", terminal("next", 10, "applied"));
    assert_eq!(h.answer(5).await["result"]["messageId"], "next");
    c.event("other", turn("new", 11, None));
    h.state("running").await;
    c.event("main", terminal("one", 10, "applied"));
    h.barrier(&mut c, 7).await;
    c.event("main", turn("old", 11, None));
    c.event("main", terminal("one", 12, "consumed"));
    c.event("other", turn("new", 12, Some("done")));
    assert_eq!(h.state("idle").await["stopReason"], "end_turn");
    h.barrier(&mut c, 6).await;
    h.finish().await;
}

#[tokio::test]
async fn late_cancel_ignores_releases_on_other_branches() {
    for ended in [false, true] {
        let (mut h, mut c) = open(false).await;
        h.prompt(3, "shared").await;
        let lookup = c.call("session.input_lookup").await;
        h.cancel().await;
        h.barrier(&mut c, 4).await;
        c.event("old", turn("prior", 9, None));
        c.event("old", terminal("one", 11, "applied"));
        c.event("main", turn("independent", 9, None));
        h.state("running").await;
        c.event("main", turn("independent", 10, Some("done")));
        h.state("idle").await;
        if ended {
            c.event("old", turn("prior", 12, Some("cancelled")));
        }
        h.barrier(&mut c, 5).await;
        c.ok(
            &lookup,
            accepted("old", input(&lookup, "one", 10), "released"),
        );
        assert_eq!(h.answer(3).await["result"]["messageId"], "one");
        if !ended {
            h.barrier(&mut c, 7).await;
            c.event("old", turn("prior", 12, Some("cancelled")));
        }
        c.event("old", turn("later", 13, None));
        c.event("old", terminal("one", 14, "consumed"));
        h.barrier(&mut c, 6).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn late_cancel_skips_a_missed_release_after_withdrawal_or_reconnect() {
    for reconnect in [false, true] {
        let (mut h, mut c) = open(false).await;
        h.unkeyed(3, "hello").await;
        let submit = c.call("session.submit").await;
        let e = input(&submit, "one", 9);
        if !reconnect {
            c.ok(&submit, inserted(&submit, e.clone()));
            h.barrier(&mut c, 4).await;
        }
        h.cancel().await;
        if reconnect {
            let stop = c.stop_submission().await;
            assert_eq!(
                stop["params"]["submissionId"],
                submit["params"]["submissionId"]
            );
            h.barrier(&mut c, 5).await;
            c.frames.send(json!("fixture")).unwrap();
            c.attach("main").await;
        } else {
            let stop = c.stop_submission().await;
            c.ok(&stop, stop_none());
        }
        let lookup = c.call("session.input_lookup").await;
        c.event("main", turn("later", 14, None));
        h.state("running").await;
        c.ok(&lookup, accepted("main", e, "released"));
        assert_eq!(h.answer(3).await["result"]["messageId"], "one");
        if reconnect {
            let retry = c.stop_submission().await;
            assert_eq!(
                retry["params"],
                json!({"sessionId":"session","submissionId":submit["params"]["submissionId"]})
            );
            c.ok(&retry, stop_none());
        }
        assert!(collect_stops(&mut h, &mut c, 20).await.is_empty());
        c.event("main", terminal("one", 15, "consumed"));
        h.barrier(&mut c, 6).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn lost_turn_stop_retries_once_only_if_the_same_turn_is_still_running() {
    for same in [false, true] {
        let (mut h, mut c) = open(false).await;
        c.event("main", turn("old", 9, None));
        h.state("running").await;
        h.cancel().await;
        let stop = c.call("session.stop").await;
        c.frames.send(json!("fixture")).unwrap();
        c.answer(
            "session.attach",
            json!({"sequence":14,"model":{"providerId":"test","modelId":"model"}}),
        )
        .await;
        c.directory("main").await;
        let events = if same {
            vec![]
        } else {
            vec![
                turn("old", 10, Some("cancelled")),
                input(&json!({"params":{"submissionId":"other"}}), "fresh", 11),
                terminal("fresh", 12, "applied"),
                turn("new", 13, None),
                terminal("fresh", 14, "consumed"),
            ]
        };
        let read = c.call("session.history").await;
        assert_eq!(read["params"]["after"], 9);
        if same {
            mark_history_end("session");
        }
        c.ok(&read, page(14, json!(events)));
        if same {
            while !history_complete(&h.frame().await) {}
            let retry = c.call("session.stop").await;
            assert_eq!(retry["params"], stop["params"]);
            c.ok(&retry, json!({"stopped":false}));
            assert!(collect_stops(&mut h, &mut c, 20).await.is_empty());
            h.cancel().await;
            let next = c.call("session.stop").await;
            assert_eq!(next["params"], stop["params"]);
            c.ok(&next, json!({}));
        } else {
            assert_eq!(h.state("idle").await["stopReason"], "cancelled");
            h.state("running").await;
        }
        h.barrier(&mut c, 3).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn each_cancel_reaches_the_current_turn_despite_older_stop_replies() {
    let (mut h, mut c) = open(false).await;
    c.event("main", turn("old", 9, None));
    h.state("running").await;
    h.cancel().await;
    let stop = c.call("session.stop").await;
    h.cancel().await;
    assert_eq!(stop["params"]["turnId"], "old");
    h.barrier(&mut c, 3).await;
    c.event("main", turn("old", 10, Some("cancelled")));
    h.state("idle").await;
    c.event("main", turn("new", 13, None));
    c.event("main", terminal("fresh", 14, "consumed"));
    h.state("running").await;
    h.cancel().await;
    h.request(4, "session/list", json!({})).await;
    let next = c.call("session.stop").await;
    c.answer("session.list", json!([])).await;
    h.answer(4).await;
    c.ok(&stop, json!({"sequence":10}));
    h.cancel().await;
    assert_eq!(next["params"]["turnId"], "new");
    h.barrier(&mut c, 5).await;
    c.ok(&next, json!({"sequence":15}));
    c.event("main", turn("new", 15, Some("cancelled")));
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    h.finish().await;
}

async fn collect_stops(h: &mut Harness, c: &mut Controls, base: u64) -> Vec<String> {
    let mut stops = Vec::new();
    for id in base..base + 2 {
        h.request(id, "session/list", json!({})).await;
        loop {
            let f = timeout_at(c.deadline, c.native.recv())
                .await
                .unwrap()
                .unwrap();
            match f["method"].as_str().unwrap() {
                "session.stop" => {
                    let branch = f["params"]["branchId"]
                        .as_str()
                        .unwrap_or_else(|| panic!("unexpected submission stop: {f}"));
                    stops.push(branch.to_owned());
                    c.ok(&f, json!({}));
                }
                "session.list" => {
                    c.ok(&f, json!([]));
                    h.answer(id).await;
                    break;
                }
                _ => panic!("unexpected {f}"),
            }
        }
    }
    stops
}

async fn release_before_start(h: &mut Harness, c: &mut Controls) -> String {
    h.unkeyed(3, "first").await;
    let e = c.queued("one", 9).await;
    c.event("main", terminal("one", 10, "applied"));
    assert_eq!(h.answer(3).await["result"]["messageId"], "one");
    e["data"]["submission_id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn interrupted_close_restores_stop_retries_on_branch_progress() {
    let (mut h, mut c) = open(false).await;
    let sid = release_before_start(&mut h, &mut c).await;
    h.cancel().await;
    let first = c.stop_submission().await;
    assert_eq!(first["params"]["submissionId"], sid);
    h.request(4, "session/close", json!({"sessionId":"session"}))
        .await;
    h.barrier(&mut c, 5).await;
    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(
        h.answer(4).await["error"]["data"]["code"],
        "daemon_unavailable"
    );
    c.attach("main").await;
    let retry = c.stop_submission().await;
    assert_eq!(retry["params"], first["params"]);
    c.ok(&retry, stop_none());
    h.barrier(&mut c, 6).await;
    c.event("main", terminal("before", 11, "deleted"));
    let unblocked = c.stop_submission().await;
    assert_eq!(unblocked["params"], first["params"]);
    c.ok(&unblocked, turn_stopped(12));
    h.finish().await;
}

#[tokio::test]
async fn close_counts_a_withdrawal_and_its_late_deletion_only_once() {
    let (mut h, mut c) = open(false).await;
    let sid = release_before_start(&mut h, &mut c).await;
    h.cancel().await;
    let first = c.stop_submission().await;
    assert_eq!(first["params"]["submissionId"], sid);
    c.ok(&first, stop_none());
    h.unkeyed(4, "new").await;
    let new = c.queued("new", 11).await;
    h.barrier(&mut c, 5).await;
    h.request(6, "session/close", json!({"sessionId":"session"}))
        .await;
    let withdraw = c.stop_submission().await;
    assert_eq!(
        withdraw["params"]["submissionId"],
        new["data"]["submission_id"]
    );
    c.ok(&withdraw, withdrawn(12));
    assert_eq!(h.answer(4).await["error"]["code"], -32800);
    let retry = c.stop_submission().await;
    assert_eq!(retry["params"], first["params"]);
    c.event("main", terminal("new", 12, "deleted"));
    h.barrier(&mut c, 7).await;
    c.ok(&retry, stop_none());
    c.close_alone().await;
    assert_eq!(h.answer(6).await["result"], json!({}));
    h.finish().await;
}

#[tokio::test]
async fn unconfirmed_stop_retries_on_old_branch_progress_only() {
    let (mut h, mut c) = open(false).await;
    let sid = release_before_start(&mut h, &mut c).await;
    h.cancel().await;
    let stop = c.stop_submission().await;
    assert_eq!(stop["params"]["submissionId"], sid);
    c.ok(&stop, stop_none());
    h.unkeyed(4, "new").await;
    let redirect = c.call("session.submit").await;
    c.reject(&redirect, "branch_not_default");
    c.directory("new").await;
    c.switched("new").await;
    h.view_notice().await;
    h.changed(4).await;
    h.reload(&mut c, "new", 8).await;
    h.unkeyed(4, "new").await;
    let submit = c.call("session.submit").await;
    c.reject(&submit, "input_blocked");
    assert!(h.answer(4).await["error"].is_object());
    c.event("new", terminal("other", 9, "deleted"));
    h.barrier(&mut c, 5).await;
    c.event("main", terminal("before", 11, "deleted"));
    let retry = c.stop_submission().await;
    assert_eq!(retry["params"], stop["params"]);
    c.event("main", terminal("one", 12, "deleted"));
    c.ok(&retry, stop_none());
    c.event("main", terminal("after", 13, "deleted"));
    assert!(collect_stops(&mut h, &mut c, 6).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn a_late_unkeyed_receipt_keeps_the_cancel_until_the_opener_is_deleted() {
    let (mut h, mut c) = open(false).await;
    let first = release_before_start(&mut h, &mut c).await;
    h.unkeyed(4, "second").await;
    let submit = c.call("session.submit").await;
    h.cancel_request(4).await;
    let stop = c.stop_submission().await;
    assert_eq!(
        stop["params"]["submissionId"],
        submit["params"]["submissionId"]
    );
    c.ok(&stop, stop_none());
    h.barrier(&mut c, 5).await;
    let mut result = inserted(&submit, input(&submit, "two", 11));
    result["state"] = json!("released");
    c.ok(&submit, result);
    assert_eq!(h.answer(4).await["result"]["messageId"], "two");
    h.cancel().await;
    let opener = c.stop_submission().await;
    assert_eq!(opener["params"]["submissionId"], first);
    c.ok(&opener, turn_stopped(13));
    let retry = c.stop_submission().await;
    assert_eq!(retry["params"], stop["params"]);
    c.ok(&retry, turn_stopped(14));
    assert!(collect_stops(&mut h, &mut c, 6).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn a_stale_release_lookup_cannot_revive_a_deleted_or_consumed_prompt() {
    for deleted in [true, false] {
        let (mut h, mut c) = open(false).await;
        h.unkeyed(3, "mine").await;
        let input = c.queued("mine", 9).await;
        h.barrier(&mut c, 4).await;
        h.cancel_request(3).await;
        let stop = c.stop_submission().await;
        c.ok(&stop, stop_none());
        let read = c.call("session.input_lookup").await;
        c.event("main", terminal("mine", 10, "applied"));
        assert_eq!(h.answer(3).await["result"]["messageId"], "mine");
        if deleted {
            c.event("main", terminal("mine", 11, "deleted"));
        } else {
            c.event("main", turn("running", 11, None));
            c.event("main", terminal("mine", 12, "consumed"));
            h.state("running").await;
        }
        h.barrier(&mut c, 5).await;
        c.ok(&read, accepted("main", input, "released"));
        c.event("main", terminal("other", 13, "deleted"));
        assert!(collect_stops(&mut h, &mut c, 6).await.is_empty());
        if !deleted {
            c.event("main", turn("running", 14, Some("completed")));
            h.state("idle").await;
        }
        h.cancel().await;
        assert!(collect_stops(&mut h, &mut c, 8).await.is_empty());
        h.finish().await;
    }
}

#[tokio::test]
async fn released_stops_retry_on_progress_before_or_after_none_without_a_delete_notice() {
    for none_first in [true, false] {
        let (mut h, mut c) = open(false).await;
        let first = release_before_start(&mut h, &mut c).await;
        h.unkeyed(4, "second").await;
        let second = c.queued("two", 11).await;
        c.event("main", terminal("two", 12, "applied"));
        assert_eq!(h.answer(4).await["result"]["messageId"], "two");
        h.cancel().await;
        let mut a = c.stop_submission().await;
        let mut b = c.stop_submission().await;
        if a["params"]["submissionId"] != first {
            std::mem::swap(&mut a, &mut b);
        }
        assert_eq!(a["params"]["submissionId"], first);
        assert_eq!(b["params"]["submissionId"], second["data"]["submission_id"]);
        if none_first {
            c.ok(&b, stop_none());
            h.barrier(&mut c, 5).await;
            c.ok(&a, turn_stopped(13));
        } else {
            c.ok(&a, turn_stopped(13));
            h.barrier(&mut c, 5).await;
            c.ok(&b, stop_none());
        }
        let retry = c.stop_submission().await;
        assert_eq!(retry["params"], b["params"]);
        c.ok(&retry, turn_stopped(14));
        assert!(collect_stops(&mut h, &mut c, 6).await.is_empty());
        h.finish().await;
    }
}

#[tokio::test]
async fn natural_completion_expires_compaction_stop_while_released_stop_is_in_flight() {
    let (mut h, mut c) = open(false).await;
    c.event("main", compact_command(9));
    c.event("main", compacting(10));
    h.state("running").await;
    h.unkeyed(3, "mine").await;
    c.queued("mine", 11).await;
    c.event("main", terminal("mine", 12, "applied"));
    assert_eq!(h.answer(3).await["result"]["messageId"], "mine");
    h.cancel().await;
    let stop = c.stop_submission().await;
    h.barrier(&mut c, 4).await;
    c.event("main", terminal("mine", 13, "deleted"));
    c.event("main", compacted(14, 10, "completed"));
    h.state("idle").await;
    c.event("main", turn("other", 15, None));
    h.state("running").await;
    c.ok(&stop, turn_stopped(13));
    assert!(collect_stops(&mut h, &mut c, 5).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn a_replayed_turn_end_retires_the_consumed_opener_before_its_successor() {
    let (mut h, mut c) = open(false).await;
    c.event("main", compact_command(9));
    c.event("main", compacting(10));
    h.state("running").await;
    h.unkeyed(3, "mine").await;
    let item = c.queued("mine", 11).await;
    c.event("main", terminal("mine", 12, "applied"));
    assert_eq!(h.answer(3).await["result"]["messageId"], "mine");
    h.cancel().await;
    let stop = c.stop_submission().await;
    assert_eq!(
        stop["params"]["submissionId"],
        item["data"]["submission_id"]
    );
    c.event("main", compacted(13, 10, "completed"));
    h.state("idle").await;
    c.event("main", turn("opener", 14, None));
    h.state("running").await;
    c.event("main", terminal("mine", 15, "consumed"));
    h.barrier(&mut c, 4).await;
    c.frames.send(json!("fixture")).unwrap();
    c.answer(
        "session.attach",
        json!({"sequence":17,"model":{"providerId":"test","modelId":"model"}}),
    )
    .await;
    c.directory("main").await;
    c.answer(
        "session.history",
        page(
            17,
            json!([
                turn("opener", 16, Some("completed")),
                turn("other", 17, None)
            ]),
        ),
    )
    .await;
    h.state("idle").await;
    h.state("running").await;
    assert!(collect_stops(&mut h, &mut c, 5).await.is_empty());
    h.finish().await;
}

async fn start_another_turn(h: &mut Harness, c: &mut Controls) {
    c.event("main", turn("first", 11, None));
    h.state("running").await;
    c.event("main", terminal("one", 12, "consumed"));
    c.event("main", turn("first", 14, Some("cancelled")));
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    c.event(
        "main",
        input(&json!({"params":{"submissionId":"other"}}), "fresh", 15),
    );
    c.event("main", terminal("fresh", 16, "applied"));
    c.event("main", turn("other", 17, None));
    c.event("main", terminal("fresh", 18, "consumed"));
    h.state("running").await;
}

#[tokio::test]
async fn prestart_cancel_reports_one_cancelled_end_after_the_server_starts_the_turn() {
    let (mut h, mut c) = open(false).await;
    let sid = release_before_start(&mut h, &mut c).await;
    h.cancel().await;
    let stop = c.stop_submission().await;
    assert_eq!(stop["params"]["submissionId"], sid);
    c.event("main", interrupt(11));
    c.event("main", turn("first", 12, None));
    c.event("main", turn("first", 13, Some("cancelled")));
    c.ok(&stop, turn_stopped(13));

    h.state("running").await;
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    h.request(4, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    assert_eq!(h.frame().await["id"], 4);
    h.finish().await;
}

#[tokio::test]
async fn prestart_cancel_is_not_retried_after_reconnect() {
    let (mut h, mut c) = open(false).await;
    let sid = release_before_start(&mut h, &mut c).await;
    h.cancel().await;
    let stop = c.stop_submission().await;
    assert_eq!(stop["params"]["submissionId"], sid);
    c.event("main", turn("first", 11, None));
    h.state("running").await;
    c.event("main", terminal("one", 12, "consumed"));
    c.event("main", turn("first", 14, Some("cancelled")));
    h.state("idle").await;
    c.frames.send(json!("fixture")).unwrap();
    c.answer(
        "session.attach",
        json!({"sequence":18,"model":{"providerId":"test","modelId":"model"}}),
    )
    .await;
    c.directory("main").await;
    let events = json!([
        input(&json!({"params":{"submissionId":"other"}}), "fresh", 15),
        terminal("fresh", 16, "applied"),
        turn("other", 17, None),
        terminal("fresh", 18, "consumed")
    ]);
    c.answer("session.history", page(18, events)).await;
    h.state("running").await;
    let stops = collect_stops(&mut h, &mut c, 20).await;
    h.finish().await;
    assert!(
        stops.is_empty(),
        "stale stop after a confirmed end: {stops:?}"
    );
}

#[tokio::test]
async fn prestart_cancel_allows_another_stop_on_a_new_turn() {
    let (mut h, mut c) = open(false).await;
    let sid = release_before_start(&mut h, &mut c).await;
    h.cancel().await;
    let stop = c.stop_submission().await;
    assert_eq!(stop["params"]["submissionId"], sid);
    c.ok(&stop, turn_stopped(14));
    assert!(collect_stops(&mut h, &mut c, 18).await.is_empty());
    start_another_turn(&mut h, &mut c).await;
    h.cancel().await;
    let mut stops = collect_stops(&mut h, &mut c, 20).await;
    stops.extend(collect_stops(&mut h, &mut c, 22).await);
    h.finish().await;
    assert_eq!(
        stops,
        ["main"],
        "second cancellation must reach the new turn"
    );
}

#[tokio::test]
async fn prestart_cancel_does_not_mask_a_later_failure() {
    let (mut h, mut c) = open(false).await;
    let sid = release_before_start(&mut h, &mut c).await;
    h.cancel().await;
    let stop = c.stop_submission().await;
    assert_eq!(stop["params"]["submissionId"], sid);
    c.ok(&stop, turn_stopped(14));
    h.barrier(&mut c, 8).await;
    start_another_turn(&mut h, &mut c).await;
    let mut end = turn("other", 19, Some("failed"));
    end["data"] = json!({"turn_id":"other","status":"failed","error":"other model failed"});
    c.event("main", end);
    let idle = h.state("idle").await;
    h.finish().await;
    assert_eq!(idle["stopReason"], "error", "{idle}");
    assert_eq!(idle["error"]["message"], "other model failed", "{idle}");
}

#[tokio::test]
async fn prestart_cancel_does_not_wait_for_another_branch() {
    let (mut h, mut c) = open(false).await;
    h.prompt(4, "held-in-old").await;
    let read = c.call("session.input_lookup").await;
    c.ok(&read, accepted("old", input(&read, "queued", 9), "queued"));
    let sid = release_before_start(&mut h, &mut c).await;
    h.cancel().await;
    let mut a = c.stop_submission().await;
    let mut b = c.stop_submission().await;
    if a["params"]["submissionId"] != read["params"]["submissionId"] {
        std::mem::swap(&mut a, &mut b);
    }
    let withdraw = a;
    let opening = b;
    assert_eq!(
        withdraw["params"]["submissionId"],
        read["params"]["submissionId"]
    );
    assert_eq!(opening["params"]["submissionId"], sid);
    c.ok(&opening, turn_stopped(14));
    let first = collect_stops(&mut h, &mut c, 20).await;
    assert!(first.is_empty());
    start_another_turn(&mut h, &mut c).await;
    c.ok(&withdraw, withdrawn(10));
    assert_eq!(h.answer(4).await["error"]["code"], -32800);
    let later = collect_stops(&mut h, &mut c, 22).await;
    h.finish().await;
    assert!(
        later.is_empty(),
        "stop while old withdrawal pending {first:?}, after next start {later:?}"
    );
}

#[tokio::test]
async fn late_release_before_reconnect_gets_its_id_without_a_stop() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "shared").await;
    let read = c.call("session.input_lookup").await;
    h.cancel().await;
    assert!(collect_stops(&mut h, &mut c, 30).await.is_empty());
    h.barrier(&mut c, 4).await;
    let message = input(&read, "shared", 9);
    c.event("main", message.clone());
    c.event("main", terminal("shared", 10, "applied"));
    c.event("main", turn("original", 11, None));
    c.event("main", terminal("shared", 12, "consumed"));
    assert_eq!(h.frame().await["params"]["update"]["messageId"], "shared");
    h.state("running").await;
    h.barrier(&mut c, 5).await;
    c.frames.send(json!("fixture")).unwrap();
    c.answer(
        "session.attach",
        json!({"sequence":12,"model":{"providerId":"test","modelId":"model"}}),
    )
    .await;
    c.directory("main").await;
    let history = c.call("session.history").await;
    assert_eq!(history["params"]["after"], 12);
    c.ok(&history, page(12, json!([])));
    let retry = c.call("session.input_lookup").await;
    assert_eq!(
        retry["params"]["submissionId"],
        read["params"]["submissionId"]
    );
    c.ok(&retry, accepted("main", message, "released"));
    assert_eq!(h.answer(3).await["result"]["messageId"], "shared");
    let mut stops = collect_stops(&mut h, &mut c, 20).await;
    stops.extend(collect_stops(&mut h, &mut c, 22).await);
    h.finish().await;
    assert!(
        stops.is_empty(),
        "recovery stopped a late release: {stops:?}"
    );
}

#[tokio::test]
async fn cancel_between_receipt_and_release_does_not_stop_a_future_turn() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "shared").await;
    let read = c.call("session.input_lookup").await;
    let message = input(&read, "shared", 9);
    c.ok(&read, accepted("main", message.clone(), "released"));
    assert_eq!(h.answer(3).await["result"]["messageId"], "shared");
    h.cancel().await;
    let mut stops = collect_stops(&mut h, &mut c, 20).await;
    c.event("main", message);
    c.event("main", terminal("shared", 10, "applied"));
    c.event("main", turn("original", 11, None));
    c.event("main", terminal("shared", 12, "consumed"));
    h.state("running").await;
    stops.extend(collect_stops(&mut h, &mut c, 22).await);
    let mut end = turn("original", 13, Some("failed"));
    end["data"] = json!({"turn_id":"original","status":"failed","error":"failure after cancel"});
    c.event("main", end);
    let idle = h.state("idle").await;
    assert_eq!(
        idle["stopReason"], "error",
        "no turn was visible at cancellation"
    );
    assert_eq!(idle["error"]["message"], "failure after cancel");
    h.finish().await;
    assert!(stops.is_empty(), "{stops:?}");
}

#[tokio::test]
async fn repeated_cancel_only_stops_the_current_branch() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "shared").await;
    let read = c.call("session.input_lookup").await;
    h.cancel().await;
    assert!(collect_stops(&mut h, &mut c, 30).await.is_empty());
    h.barrier(&mut c, 4).await;
    let message = input(&read, "shared", 9);
    c.event("old", message.clone());
    c.event("old", terminal("shared", 10, "applied"));
    c.event("old", turn("original", 11, None));
    c.event("old", terminal("shared", 12, "consumed"));
    c.event("main", turn("independent", 9, None));
    h.state("running").await;
    h.cancel().await;
    let second = c.call("session.stop").await;
    assert_eq!(second["params"]["branchId"], "main");
    c.ok(&second, json!({}));
    c.event("main", turn("independent", 11, Some("cancelled")));
    h.state("idle").await;
    c.ok(&read, accepted("old", message, "released"));
    assert_eq!(h.answer(3).await["result"]["messageId"], "shared");
    let stops = collect_stops(&mut h, &mut c, 20).await;
    h.finish().await;
    assert!(stops.is_empty(), "main cancellation stopped old: {stops:?}");
}

#[tokio::test]
async fn prestart_cancel_allows_the_next_prompt() {
    let (mut h, mut c) = open(false).await;
    let sid = release_before_start(&mut h, &mut c).await;
    h.cancel().await;
    let stop = c.stop_submission().await;
    assert_eq!(stop["params"]["submissionId"], sid);
    c.ok(&stop, turn_stopped(14));
    start_another_turn(&mut h, &mut c).await;
    h.barrier(&mut c, 20).await;
    h.unkeyed(4, "next").await;
    let mut sent = false;
    for id in 21..24 {
        h.request(id, "session/list", json!({})).await;
        loop {
            let f = timeout_at(c.deadline, c.native.recv())
                .await
                .unwrap()
                .unwrap();
            match f["method"].as_str().unwrap() {
                "session.submit" => {
                    sent = true;
                    c.ok(&f, inserted(&f, input(&f, "next", 19)));
                }
                "session.list" => {
                    c.ok(&f, json!([]));
                    h.answer(id).await;
                    break;
                }
                _ => panic!("{f}"),
            }
        }
    }
    c.event("main", turn("other", 20, Some("done")));
    h.state("idle").await;
    if !sent {
        c.queued("next", 21).await;
    }
    c.event("main", terminal("next", 22, "applied"));
    assert_eq!(h.answer(4).await["result"]["messageId"], "next");
    h.finish().await;
    assert!(
        sent,
        "new prompt stayed local until an unrelated turn ended"
    );
}

#[tokio::test]
async fn failure_after_reload_requires_an_interrupt_on_that_branch() {
    for reject in [true, false] {
        let (mut h, mut c) = open(false).await;
        h.unkeyed(3, "first").await;
        let redirect = c.call("session.submit").await;
        c.reject(&redirect, "branch_not_default");
        c.directory("new").await;
        c.switched("new").await;
        h.view_notice().await;
        h.changed(3).await;
        h.reload(&mut c, "new", 8).await;
        h.unkeyed(3, "first").await;
        let submit = c.call("session.submit").await;
        let event = input(&submit, "original", 9);
        c.ok(&submit, inserted(&submit, event.clone()));
        c.event("new", event);
        c.event("new", terminal("original", 10, "applied"));
        assert_eq!(h.answer(3).await["result"]["messageId"], "original");
        c.event("new", turn("mine", 11, None));
        h.state("running").await;
        c.event("new", terminal("original", 12, "consumed"));
        h.cancel().await;
        let first = c.call("session.stop").await;
        assert_eq!(first["params"]["branchId"], "new");
        assert_eq!(first["params"]["turnId"], "mine");
        if reject {
            c.reject(&first, "service_reloading");
            h.barrier(&mut c, 4).await;
            h.cancel().await;
            let retry = c.call("session.stop").await;
            assert_eq!(retry["params"]["branchId"], "new");
            c.event("new", interrupt(13));
            c.ok(&retry, json!({"stopped":true,"sequence":14}));
            h.barrier(&mut c, 5).await;
        } else {
            c.event("main", interrupt(13));
        }
        let mut failed = turn("mine", 14, Some("failed"));
        failed["data"] = json!({"turn_id":"mine","status":"failed","error":"stopping"});
        c.event("new", failed);
        assert_eq!(
            h.state("idle").await["stopReason"],
            if reject { "cancelled" } else { "error" }
        );
        c.event("new", turn("another", 16, None));
        h.state("running").await;
        let mut failed = turn("another", 17, Some("failed"));
        failed["data"] = json!({"turn_id":"another","status":"failed","error":"unrelated"});
        c.event("new", failed);
        assert_eq!(h.state("idle").await["stopReason"], "error");
        if !reject {
            c.ok(&first, json!({"stopped":false}));
        }
        h.barrier(&mut c, 6).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn idle_cancel_sends_no_stop_or_state_update_and_preserves_future_errors() {
    let (mut h, mut c) = open(false).await;
    h.cancel().await;
    h.request(3, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    assert_eq!(h.frame().await["id"], 3);
    c.event("main", turn("later", 10, None));
    h.state("running").await;
    let mut failed = turn("later", 11, Some("failed"));
    failed["data"] = json!({"turn_id":"later","status":"failed","error":"model failed"});
    c.event("main", failed);
    assert_eq!(h.state("idle").await["stopReason"], "error");
    h.finish().await;
}

#[tokio::test]
async fn prestart_cancel_preserves_failures_without_a_known_turn() {
    let (mut h, mut c) = open(false).await;
    release_before_start(&mut h, &mut c).await;
    h.cancel().await;
    for (id, n) in [("first", 11), ("second", 13)] {
        c.event("main", turn(id, n, None));
        h.state("running").await;
        let mut end = turn(id, n + 1, Some("failed"));
        end["data"] = json!({"turn_id":id,"status":"failed","error":"failure"});
        c.event("main", end);
        assert_eq!(h.state("idle").await["stopReason"], "error");
    }
    h.finish().await;
}

#[tokio::test]
async fn new_prompt_waits_for_both_stop_replies_even_if_one_fails() {
    let (mut h, mut c) = open(false).await;
    c.event("main", turn("running", 9, None));
    h.state("running").await;
    h.cancel().await;
    let first = c.call("session.stop").await;
    c.event("main", turn("running", 10, Some("done")));
    h.state("idle").await;
    c.event("main", turn("second", 11, None));
    h.state("running").await;
    h.cancel().await;
    let second = c.call("session.stop").await;
    h.unkeyed(3, "next").await;
    h.barrier(&mut c, 4).await;
    assert_eq!(first["params"]["turnId"], "running");
    assert_eq!(second["params"]["turnId"], "second");
    c.ok(&second, json!({"stopped":false}));
    for id in 5..9 {
        h.barrier(&mut c, id).await;
    }
    c.reject(&first, "service_reloading");
    c.queued("next", 12).await;
    c.event("main", terminal("next", 13, "applied"));
    assert_eq!(h.answer(3).await["result"]["messageId"], "next");
    c.event("main", turn("second", 14, Some("done")));
    h.state("idle").await;
    h.finish().await;
}

#[tokio::test]
async fn withdrawal_preserves_a_named_turn_but_skips_finished_manual_compactions() {
    let mut automatic = compacting(11);
    automatic["data"] =
        json!({"trigger":"threshold","strategy":"summary","through":10,"turn_id":"t"});
    let unstarted = json!({
        "id":"cancelled", "sequence":11, "create_at":1, "type":"context", "name":"compaction",
        "data":{"command":9,"through":10,"status":"cancelled","reason":"stopped"}
    });
    for (before, during, expected) in [
        (vec![turn("t", 9, None)], vec![], vec!["main"]),
        (vec![], vec![turn("t", 11, None)], vec![]),
        (
            vec![turn("t", 9, None)],
            vec![turn("t", 11, Some("done"))],
            vec!["main"],
        ),
        (vec![turn("t", 9, None)], vec![compacting(11)], vec!["main"]),
        (vec![], vec![unstarted], vec![]),
        (vec![], vec![compacted(11, 8, "failed")], vec![]),
        (
            vec![compacting(9)],
            vec![compacted(11, 9, "completed")],
            vec![],
        ),
        (
            vec![compacting(9)],
            vec![compacted(11, 9, "cancelled")],
            vec![],
        ),
        (
            vec![turn("t", 9, None)],
            vec![automatic, compacted(12, 11, "completed")],
            vec!["main"],
        ),
    ] {
        let (mut h, mut c) = open(false).await;
        for event in before {
            c.event("main", event);
        }
        h.unkeyed(3, "held").await;
        c.queued("held", 10).await;
        h.barrier(&mut c, 4).await;
        h.cancel().await;
        let w = c.stop_submission().await;
        h.cancel().await;
        h.barrier(&mut c, 5).await;
        for event in &during {
            c.event("main", event.clone());
        }
        assert!(collect_stops(&mut h, &mut c, 20).await.is_empty());
        c.ok(&w, withdrawn(13));
        assert_eq!(h.answer(3).await["error"]["code"], -32800);
        assert_eq!(
            collect_stops(&mut h, &mut c, 22).await,
            expected,
            "{during:?}"
        );
        h.finish().await;
    }
}

#[tokio::test]
async fn recovery_retries_withdrawal_before_sending_the_original_stop() {
    let (mut h, mut c) = open(false).await;
    c.event("main", turn("active", 9, None));
    h.state("running").await;
    h.unkeyed(3, "held").await;
    c.queued("held", 10).await;
    h.barrier(&mut c, 4).await;
    h.cancel().await;
    let first = c.stop_submission().await;
    c.frames.send(json!("fixture")).unwrap();
    c.answer(
        "session.attach",
        json!({"sequence":10,"model":{"providerId":"test","modelId":"model"}}),
    )
    .await;
    c.directory("main").await;
    let read = c.call("session.history").await;
    h.cancel().await;
    h.barrier(&mut c, 5).await;
    c.ok(&read, page(10, json!([])));
    let retry = c.stop_submission().await;
    assert_eq!(retry["params"], first["params"]);
    c.ok(&retry, withdrawn(11));
    assert_eq!(h.answer(3).await["error"]["code"], -32800);
    let stop = c.call("session.stop").await;
    assert_eq!(stop["params"]["turnId"], "active");
    c.ok(&stop, json!({"stopped":false}));
    assert!(collect_stops(&mut h, &mut c, 20).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn compaction_end_after_attach_expires_the_pending_stop() {
    for known in [false, true] {
        let history = if known {
            page(8, json!([compacting(8)]))
        } else {
            page(8, json!([]))
        };
        let (mut h, mut c) = open_with_history(true, "session", history).await;
        h.unkeyed(3, "held").await;
        let held = c.queued("held", 10).await;
        h.barrier(&mut c, 4).await;
        h.cancel().await;
        let withdraw = c.stop_submission().await;
        assert_eq!(
            withdraw["params"]["submissionId"],
            held["data"]["submission_id"]
        );
        c.event("main", compacted(11, 8, "completed"));
        if known {
            assert_eq!(h.state("idle").await["stopReason"], "end_turn");
        } else {
            assert_eq!(
                h.frame().await["params"]["update"]["sessionUpdate"],
                "compaction_update"
            );
        }
        h.request(5, "session/list", json!({})).await;
        c.answer("session.list", json!([])).await;
        assert_eq!(h.frame().await["id"], 5);
        c.event("main", terminal("held", 12, "applied"));
        assert_eq!(h.answer(3).await["result"]["messageId"], "held");
        c.ok(&withdraw, stop_none());
        assert!(collect_stops(&mut h, &mut c, 20).await.is_empty());
        h.finish().await;
    }
}

#[tokio::test]
async fn compaction_end_after_reload_expires_the_pending_stop() {
    let (mut h, mut c) = open(false).await;
    c.event("child", compacting(9));
    h.barrier(&mut c, 4).await;
    h.unkeyed(3, "held").await;
    let first = c.call("session.submit").await;
    c.reject(&first, "branch_not_default");
    c.directory("child").await;
    c.switched("child").await;
    h.view_notice().await;
    h.changed(3).await;
    h.reload(&mut c, "child", 8).await;
    h.unkeyed(3, "held").await;
    let submit = c.call("session.submit").await;
    assert_eq!(submit["params"]["branchId"], "child");
    let other = json!({"params":{"submissionId":"other"}});
    c.event("child", input(&other, "ahead", 10));
    let held = input(&submit, "held", 11);
    c.event("child", held.clone());
    c.ok(&submit, inserted(&submit, held));
    h.barrier(&mut c, 5).await;
    h.cancel().await;
    let withdraw = c.stop_submission().await;
    assert_eq!(
        withdraw["params"]["submissionId"],
        submit["params"]["submissionId"]
    );
    c.event("child", compacted(12, 9, "completed"));
    c.event("child", terminal("ahead", 13, "applied"));
    assert_eq!(
        h.frame().await["params"]["update"]["sessionUpdate"],
        "compaction_update"
    );
    assert_eq!(h.frame().await["params"]["update"]["messageId"], "ahead");
    c.ok(&withdraw, withdrawn(14));
    assert_eq!(h.answer(3).await["error"]["code"], -32800);
    assert!(collect_stops(&mut h, &mut c, 20).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn compact_reply_before_notifications_expires_the_pending_stop() {
    for success in [true, false] {
        compact_reply_during_withdrawal(success, None).await;
    }
}

#[tokio::test]
async fn compact_reply_drops_only_its_own_stop_after_another_start() {
    for success in [true, false] {
        for cancel_again in [false, true] {
            compact_reply_during_withdrawal(success, Some(cancel_again)).await;
        }
    }
}

async fn compact_reply_during_withdrawal(success: bool, next: Option<bool>) {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "/compact").await;
    let compact = c.call("session.context.compact").await;
    h.answer(3).await;
    h.state("running").await;
    h.unkeyed(4, "held").await;
    let held = c.queued("held", 10).await;
    h.barrier(&mut c, 5).await;
    h.cancel().await;
    let withdraw = c.stop_submission().await;
    if let Some(cancel_again) = next {
        c.event("main", compacting(11));
        let status = if success { "completed" } else { "cancelled" };
        c.event("main", compacted(12, 11, status));
        c.event("main", compacting(14));
        h.barrier(&mut c, 6).await;
        if cancel_again {
            h.cancel().await;
            h.barrier(&mut c, 7).await;
        }
    }
    if success {
        c.ok(&compact, json!({"status":"completed","sequence":12}));
    } else {
        c.reject(&compact, "compaction_cancelled");
    }
    if next.is_none() {
        let expected = if success { "end_turn" } else { "cancelled" };
        assert_eq!(h.state("idle").await["stopReason"], expected);
    } else {
        h.barrier(&mut c, 8).await;
    }
    if next.is_some() {
        c.ok(&withdraw, withdrawn(15));
        assert_eq!(h.answer(4).await["error"]["code"], -32800);
    } else {
        c.ok(&withdraw, stop_none());
        c.answer("session.input_lookup", accepted("main", held, "released"))
            .await;
        assert_eq!(h.answer(4).await["result"]["messageId"], "held");
    }
    if let Some(cancel_again) = next {
        let stops = collect_stops(&mut h, &mut c, 18).await;
        if cancel_again && success {
            assert_eq!(stops, ["main"]);
        } else {
            assert!(stops.is_empty());
            if cancel_again {
                h.cancel().await;
                assert_eq!(collect_stops(&mut h, &mut c, 22).await, ["main"]);
            }
        }
        let status = if cancel_again {
            "cancelled"
        } else {
            "completed"
        };
        c.event("main", compacted(16, 14, status));
        let reason = if success && !cancel_again {
            "end_turn"
        } else {
            "cancelled"
        };
        assert_eq!(h.state("idle").await["stopReason"], reason);
    }
    assert!(collect_stops(&mut h, &mut c, 20).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn reconnect_keeps_a_live_interrupt_through_the_first_failure() {
    let (mut h, mut c) = open(false).await;
    c.event("main", turn("first", 9, None));
    h.state("running").await;
    c.event("main", interrupt(10));
    h.barrier(&mut c, 3).await;
    c.frames.send(json!("fixture")).unwrap();
    c.answer(
        "session.attach",
        json!({"sequence":14,"model":{"providerId":"test","modelId":"model"}}),
    )
    .await;
    c.directory("main").await;
    let mut end = turn("first", 11, Some("failed"));
    end["data"] = json!({"turn_id":"first","status":"failed","error":"late failure"});
    let read = c.call("session.history").await;
    assert_eq!(read["params"]["after"], 10);
    c.ok(
        &read,
        page(
            14,
            json!([
                end,
                turn("second", 12, None),
                turn("second", 14, Some("done"))
            ]),
        ),
    );
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    h.state("running").await;
    assert_eq!(h.state("idle").await["stopReason"], "end_turn");
    h.finish().await;
}

#[tokio::test]
async fn cancelling_an_unannounced_compaction_skips_the_old_branch_after_reload() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "/compact").await;
    let compact = c.call("session.context.compact").await;
    cancel_after_reload(h, c, compact, false).await;
}

#[tokio::test]
async fn cancellation_after_compaction_leaves_a_new_turn_on_the_old_branch_running() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "/compact").await;
    let compact = c.call("session.context.compact").await;
    cancel_after_reload(h, c, compact, true).await;
}

#[tokio::test]
async fn cancellation_after_compaction_does_not_follow_a_branch_switch() {
    let (mut h, mut c) = open(false).await;
    c.event("main", compacting(10));
    h.state("running").await;
    h.unkeyed(3, "/compact").await;
    let compact = c.call("session.context.compact").await;
    h.answer(3).await;
    c.event("main", compacted(11, 10, "completed"));
    h.barrier(&mut c, 5).await;
    let retry = reload_during_compaction(&mut h, &mut c).await;
    h.cancel().await;
    let stop = c.stop_submission().await;
    assert_eq!(
        stop["params"]["submissionId"],
        retry["params"]["submissionId"]
    );
    c.ok(&stop, refused());
    assert!(collect_stops(&mut h, &mut c, 6).await.is_empty());
    c.event("main", compacting(13));
    c.event("other", compacting(10));
    assert!(collect_stops(&mut h, &mut c, 8).await.is_empty());
    c.event("other", compacted(11, 10, "completed"));
    c.ok(&compact, json!({"status":"completed","sequence":11}));
    assert_eq!(h.state("idle").await["stopReason"], "end_turn");
    c.reject(&retry, "input_blocked");
    assert!(h.answer(4).await["error"].is_object());
    h.finish().await;
}

async fn reload_during_compaction(h: &mut Harness, c: &mut Controls) -> Value {
    h.unkeyed(4, "next").await;
    let redirect = c.call("session.submit").await;
    c.reject(&redirect, "branch_not_default");
    c.directory("other").await;
    c.switched("other").await;
    h.view_notice().await;
    h.changed(4).await;
    h.reload(c, "other", 8).await;
    h.unkeyed(4, "next").await;
    let retry = c.call("session.submit").await;
    assert_eq!(retry["params"]["branchId"], "other");
    retry
}

async fn cancel_after_reload(mut h: Harness, mut c: Controls, compact: Value, completed: bool) {
    h.answer(3).await;
    h.state("running").await;
    let retry = reload_during_compaction(&mut h, &mut c).await;
    if completed {
        c.event("main", compacting(10));
        c.event("main", compacted(11, 10, "completed"));
        c.event("main", turn("another-client", 12, None));
        h.barrier(&mut c, 5).await;
        c.reject(&retry, "input_blocked");
        assert!(h.answer(4).await["error"].is_object());
        h.cancel().await;
        assert!(collect_stops(&mut h, &mut c, 6).await.is_empty());
        c.ok(&compact, json!({"status":"completed","sequence":11}));
        assert_eq!(h.state("idle").await["stopReason"], "end_turn");
        h.finish().await;
        return;
    }
    h.cancel().await;
    let stop = c.stop_submission().await;
    assert_eq!(
        stop["params"]["submissionId"],
        retry["params"]["submissionId"]
    );
    c.ok(&stop, refused());
    assert!(collect_stops(&mut h, &mut c, 5).await.is_empty());
    c.reject(&compact, "compaction_cancelled");
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    c.reject(&retry, "input_blocked");
    assert!(h.answer(4).await["error"].is_object());
    h.finish().await;
}

#[tokio::test]
async fn lost_cancelled_submit_refusal_does_not_advance_the_key() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "reuse").await;
    c.unseen().await;
    let first = c.call("session.submit").await;
    h.cancel_request(3).await;
    h.barrier(&mut c, 6).await;
    c.frames.send(json!("fixture")).unwrap();
    c.attach("main").await;
    c.unseen().await;
    let stop = c.stop_submission().await;
    assert_eq!(
        stop["params"]["submissionId"],
        first["params"]["submissionId"]
    );
    c.ok(&stop, refused());
    assert_eq!(
        h.answer(3).await["error"]["data"]["code"],
        "submission_unknown"
    );

    h.prompt(4, "reuse").await;
    let lookup = c.call("session.input_lookup").await;
    assert_eq!(
        lookup["params"]["submissionId"],
        first["params"]["submissionId"]
    );
    c.ok(&lookup, json!({"status":"unknown"}));
    let stale = c.call("session.submit").await;
    assert_eq!(
        stale["params"]["submissionId"],
        first["params"]["submissionId"]
    );
    c.reject(&stale, "submission_cancelled");

    assert_eq!(
        h.answer(4).await["error"]["data"]["nativeAppError"],
        "submission_cancelled"
    );
    c.frames.send(json!("fixture")).unwrap();
    c.attach("main").await;
    h.prompt(5, "reuse").await;
    c.unseen().await;
    let retry = c.call("session.submit").await;
    assert_eq!(
        retry["params"]["submissionId"],
        first["params"]["submissionId"]
    );
    let event = input(&retry, "fresh", 9);
    c.event("main", event.clone());
    c.event("main", terminal("fresh", 10, "applied"));
    c.ok(&retry, inserted(&retry, event));
    assert_eq!(h.answer(5).await["result"]["messageId"], "fresh");
    h.finish().await;
}

#[tokio::test]
async fn queued_submission_stop_outcomes_follow_contract_and_ignore_stopped_false() {
    for (outcome, reply) in [
        ("withdrawn", withdrawn(10)),
        ("refused", refused()),
        ("turnStopped", turn_stopped(10)),
    ] {
        let (mut h, mut c) = open(false).await;
        h.unkeyed(3, outcome).await;
        let held = c.queued("held", 9).await;
        h.barrier(&mut c, 4).await;
        h.cancel_request(3).await;
        let stop = c.stop_submission().await;
        assert_eq!(
            stop["params"]["submissionId"],
            held["data"]["submission_id"]
        );
        c.ok(&stop, reply);
        assert_eq!(h.answer(3).await["error"]["code"], -32800);
        h.barrier(&mut c, 5).await;
        h.finish().await;
    }

    for reply in [
        stop_none(),
        json!({"stopped":false,"outcome":"withdrawn","sequence":10}),
    ] {
        let (mut h, mut c) = open(false).await;
        h.unkeyed(3, "false-stop").await;
        let held = c.queued("held", 9).await;
        h.barrier(&mut c, 4).await;
        h.cancel_request(3).await;
        let stop = c.stop_submission().await;
        assert_eq!(
            stop["params"]["submissionId"],
            held["data"]["submission_id"]
        );
        c.ok(&stop, reply);
        let lookup = c.call("session.input_lookup").await;
        assert_eq!(
            lookup["params"]["submissionId"],
            held["data"]["submission_id"]
        );
        c.ok(&lookup, accepted("main", held, "released"));
        assert_eq!(h.answer(3).await["result"]["messageId"], "held");
        h.barrier(&mut c, 5).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn opening_submission_clears_on_definite_reply_consumed_and_branch_switch() {
    let (mut h, mut c) = open(false).await;
    let sid = release_before_start(&mut h, &mut c).await;
    h.cancel().await;
    let first = c.stop_submission().await;
    assert_eq!(first["params"]["submissionId"], sid);
    c.ok(&first, stop_none());
    h.barrier(&mut c, 10).await;

    h.cancel().await;
    assert!(collect_stops(&mut h, &mut c, 12).await.is_empty());

    h.unkeyed(4, "turned").await;
    c.queued("two", 12).await;
    c.event("main", terminal("two", 13, "applied"));
    assert_eq!(h.answer(4).await["result"]["messageId"], "two");
    c.event("main", turn("t2", 14, None));
    c.event("main", terminal("two", 15, "consumed"));
    h.state("running").await;
    h.cancel().await;
    let turn_stop = c.call("session.stop").await;
    assert_eq!(
        turn_stop["params"],
        json!({"sessionId":"session","branchId":"main","turnId":"t2"})
    );
    c.ok(&turn_stop, json!({"stopped":true,"sequence":16}));
    c.event("main", turn("t2", 16, Some("cancelled")));
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    h.cancel().await;
    assert!(collect_stops(&mut h, &mut c, 14).await.is_empty());

    h.unkeyed(5, "switch-clears").await;
    c.queued("three", 17).await;
    c.event("main", terminal("three", 18, "applied"));
    assert_eq!(h.answer(5).await["result"]["messageId"], "three");
    c.event("main", resume::changed("other", 19));
    c.switched("other").await;
    h.view_notice().await;
    h.cancel().await;
    assert!(collect_stops(&mut h, &mut c, 16).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn cancellation_during_lookup_follows_deletions_to_the_queued_input() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "queued").await;
    let first = c.call("session.input_lookup").await;
    h.cancel_request(3).await;
    h.barrier(&mut c, 5).await;
    c.ok(
        &first,
        accepted("main", input(&first, "gone", 1), "deleted"),
    );
    let second = c.call("session.input_lookup").await;
    assert_ne!(
        second["params"]["submissionId"],
        first["params"]["submissionId"]
    );
    c.ok(
        &second,
        accepted("main", input(&second, "held", 7), "queued"),
    );
    let stop = c.stop_submission().await;
    assert_eq!(
        stop["params"]["submissionId"],
        second["params"]["submissionId"]
    );
    c.ok(&stop, withdrawn(9));
    assert_eq!(h.answer(3).await["error"]["code"], -32800);
    h.barrier(&mut c, 4).await;
    h.finish().await;
}

#[tokio::test]
async fn repeated_in_flight_cancellations_leave_a_discoverable_key() {
    let mut history: Vec<(Value, Value)> = Vec::new();
    let (mut h, mut c) = open(false).await;
    for request in 3..=5 {
        h.prompt(request, "key").await;
        for (sid, event) in &history {
            let lookup = c.call("session.input_lookup").await;
            assert_eq!(&lookup["params"]["submissionId"], sid);
            c.ok(&lookup, accepted("main", event.clone(), "deleted"));
        }
        let lookup = c.call("session.input_lookup").await;
        assert!(lookup["params"].get("branchId").is_none());
        c.ok(&lookup, json!({"status":"unknown"}));
        let submit = c.call("session.submit").await;
        let sid = submit["params"]["submissionId"].clone();
        assert_eq!(sid, lookup["params"]["submissionId"]);
        assert!(history.iter().all(|(old, _)| *old != sid));
        let event = input(&submit, &format!("m{request}"), request * 2 + 3);
        if request < 5 {
            h.cancel().await;
            h.barrier(&mut c, request + 10).await;
            c.ok(&submit, inserted(&submit, event.clone()));
            let stop = c.stop_submission().await;
            assert_eq!(stop["params"]["submissionId"], sid);
            c.ok(&stop, withdrawn(request * 2 + 4));
            assert_eq!(h.answer(request).await["error"]["code"], -32800);
        } else {
            c.ok(&submit, receipt("main", event.clone(), "released"));
            assert_eq!(h.answer(request).await["result"]["messageId"], "m5");
        }
        history.push((sid, event));
    }
    h.finish().await;
    let (mut h, mut c) = open(false).await;
    h.prompt(6, "key").await;
    for (sid, event) in &history {
        let lookup = c.call("session.input_lookup").await;
        assert_eq!(&lookup["params"]["submissionId"], sid);
        let state = if event["id"] == "m5" {
            "released"
        } else {
            "deleted"
        };
        c.ok(&lookup, accepted("main", event.clone(), state));
    }
    assert_eq!(h.answer(6).await["result"]["messageId"], "m5");
    h.barrier(&mut c, 7).await;
    h.finish().await;
}

#[tokio::test]
async fn lost_stop_reply_unblocks_next_prompt_after_timeout() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "first").await;
    let submit = c.call("session.submit").await;
    h.cancel().await;
    let lost_stop = c.stop_submission().await;
    assert_eq!(
        lost_stop["params"]["submissionId"],
        submit["params"]["submissionId"]
    );
    c.reject(&submit, "submission_cancelled");
    assert_eq!(h.answer(3).await["error"]["code"], -32800);
    h.unkeyed(4, "next").await;
    h.barrier(&mut c, 5).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(31)).await;
    tokio::time::resume();
    h.deadline = Instant::now() + Duration::from_secs(3);
    c.deadline = h.deadline;
    let next = c.call("session.submit").await;
    c.ok(&next, receipt("main", input(&next, "next", 9), "released"));
    assert_eq!(h.answer(4).await["result"]["messageId"], "next");
    h.finish().await;

    let (mut h, mut c) = open(false).await;
    let sid = release_before_start(&mut h, &mut c).await;
    h.cancel().await;
    let stop = c.stop_submission().await;
    assert_eq!(stop["params"]["submissionId"], sid);
    h.unkeyed(4, "after-timeout").await;
    h.barrier(&mut c, 5).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(31)).await;
    tokio::time::resume();
    h.deadline = Instant::now() + Duration::from_secs(3);
    c.deadline = h.deadline;
    let next = c.call("session.submit").await;
    c.ok(
        &next,
        receipt("main", input(&next, "after", 11), "released"),
    );
    assert_eq!(h.answer(4).await["result"]["messageId"], "after");
    h.finish().await;
}

async fn advance_close_clock(h: &mut Harness, c: &mut Controls, seconds: u64) {
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(seconds)).await;
    tokio::time::resume();
    h.deadline = Instant::now() + Duration::from_secs(5);
    c.deadline = h.deadline;
}

#[tokio::test]
async fn close_deadline_stops_the_original_key_before_a_late_refusal() {
    for cancel in [true, false] {
        let (mut h, mut c) = open(false).await;
        h.prompt(3, "blocked").await;
        c.unseen().await;
        let first = c.call("session.submit").await;
        let sid = &first["params"]["submissionId"];
        if cancel {
            h.cancel().await;
        }
        h.request(4, "session/close", json!({"sessionId":"session"}))
            .await;
        h.barrier(&mut c, 5).await;
        advance_close_clock(&mut h, &mut c, 31).await;
        assert_eq!(
            h.answer(3).await["error"]["data"]["code"],
            "submission_unknown"
        );
        assert_eq!(h.answer(4).await["error"]["code"], -32001);
        let stop = c.stop_submission().await;
        assert_eq!(&stop["params"]["submissionId"], sid);
        h.prompt(6, "blocked").await;
        h.barrier(&mut c, 7).await;
        c.ok(&stop, refused());
        c.reject(&first, "submission_cancelled");
        c.unseen().await;
        let retry = c.call("session.submit").await;
        assert_eq!(&retry["params"]["submissionId"], sid);
        c.reject(&retry, "submission_cancelled");
        assert_eq!(
            h.answer(6).await["error"]["data"]["nativeAppError"],
            "submission_cancelled"
        );
        h.unkeyed(8, "after").await;
        let after = c.call("session.submit").await;
        c.ok(
            &after,
            receipt("main", input(&after, "after", 9), "released"),
        );
        assert_eq!(h.answer(8).await["result"]["messageId"], "after");
        h.request(9, "session/close", json!({"sessionId":"session"}))
            .await;
        c.close_alone().await;
        assert_eq!(h.answer(9).await["result"], json!({}));
        h.finish().await;
    }
}

#[tokio::test]
async fn close_deadline_does_not_erase_an_unanswered_stop_waiting_for_reconnect_lookup() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "delayed").await;
    let submit = c.call("session.submit").await;
    h.cancel_request(3).await;
    let first = c.stop_submission().await;
    assert_eq!(
        first["params"]["submissionId"],
        submit["params"]["submissionId"]
    );
    c.frames.send(json!("fixture")).unwrap();
    c.attach("main").await;
    let read = c.call("session.input_lookup").await;
    assert_eq!(
        read["params"]["submissionId"],
        submit["params"]["submissionId"]
    );
    h.request(4, "session/close", json!({"sessionId":"session"}))
        .await;
    h.barrier(&mut c, 5).await;
    advance_close_clock(&mut h, &mut c, 31).await;
    assert_eq!(
        h.answer(3).await["error"]["data"]["code"],
        "submission_unknown"
    );
    assert_eq!(h.answer(4).await["error"]["code"], -32001);
    let item = input(&submit, "mine", 9);
    c.ok(&read, accepted("main", item.clone(), "queued"));
    c.event("main", item);
    c.event("main", terminal("mine", 10, "applied"));
    c.event("main", turn("mine-turn", 11, None));
    c.event("main", terminal("mine", 12, "consumed"));
    h.state("running").await;
    h.unkeyed(6, "after").await;
    let retry = c.stop_submission().await;
    assert_eq!(retry["params"], first["params"]);
    c.ok(&retry, turn_stopped(13));
    c.event("main", turn("mine-turn", 13, Some("cancelled")));
    let next = c.call("session.submit").await;
    c.ok(
        &next,
        receipt("main", input(&next, "after", 14), "released"),
    );
    assert_eq!(h.answer(6).await["result"]["messageId"], "after");
    h.finish().await;
}

#[tokio::test]
async fn close_deadline_preserves_cancel_of_held_input_while_rechecking() {
    let (mut h, mut c) = open(false).await;
    let (held, read) = reconnect_queued(&mut h, &mut c).await;
    h.cancel_request(3).await;
    h.barrier(&mut c, 5).await;
    h.request(6, "session/close", json!({"sessionId":"session"}))
        .await;
    h.barrier(&mut c, 7).await;
    advance_close_clock(&mut h, &mut c, 31).await;
    assert_eq!(
        h.answer(3).await["error"]["data"]["code"],
        "submission_unknown"
    );
    assert_eq!(h.answer(6).await["error"]["code"], -32001);
    c.ok(&read, accepted("main", held.clone(), "queued"));
    h.unkeyed(8, "after").await;
    let stop = c.stop_submission().await;
    assert_eq!(
        stop["params"]["submissionId"],
        held["data"]["submission_id"]
    );
    c.ok(&stop, withdrawn(11));
    let next = c.call("session.submit").await;
    c.ok(&next, inserted(&next, input(&next, "after", 12)));
    c.event("main", turn("active", 13, Some("done")));
    c.event("main", terminal("after", 14, "applied"));
    assert_eq!(h.answer(8).await["result"]["messageId"], "after");
    h.finish().await;
}

async fn close_after_slow_receipt(h: &mut Harness, c: &mut Controls) -> Value {
    h.prompt(3, "key").await;
    c.unseen().await;
    let first = c.call("session.submit").await;
    h.request(4, "session/close", json!({"sessionId":"session"}))
        .await;
    h.barrier(c, 5).await;
    advance_close_clock(h, c, 20).await;
    let held = input(&first, "held", 9);
    c.event("main", held.clone());
    c.ok(&first, inserted(&first, held));
    let stop = c.stop_submission().await;
    assert_eq!(
        stop["params"]["submissionId"],
        first["params"]["submissionId"]
    );
    h.barrier(c, 6).await;
    advance_close_clock(h, c, 11).await;
    assert_eq!(h.answer(4).await["error"]["code"], -32001);
    stop
}

#[tokio::test]
async fn retrying_close_cannot_duplicate_a_stop_started_after_a_slow_receipt() {
    let (mut h, mut c) = open(false).await;
    let stop = close_after_slow_receipt(&mut h, &mut c).await;
    h.request(7, "session/close", json!({"sessionId":"session"}))
        .await;
    assert!(collect_stops(&mut h, &mut c, 8).await.is_empty());
    c.ok(&stop, withdrawn(10));
    assert_eq!(h.answer(3).await["error"]["code"], -32800);
    c.close_alone().await;
    assert_eq!(h.answer(7).await["result"], json!({}));
    h.finish().await;
}

#[tokio::test]
async fn close_timeout_waits_for_hung_stop_deadline_before_sending_next_prompt() {
    let (mut h, mut c) = open(false).await;
    close_after_slow_receipt(&mut h, &mut c).await;
    c.event("main", terminal("held", 10, "deleted"));
    assert_eq!(h.answer(3).await["error"]["code"], -32800);
    h.unkeyed(7, "alive").await;
    h.barrier(&mut c, 8).await;
    advance_close_clock(&mut h, &mut c, 20).await;
    let next = c.call("session.submit").await;
    c.ok(
        &next,
        receipt("main", input(&next, "alive", 11), "released"),
    );
    assert_eq!(h.answer(7).await["result"]["messageId"], "alive");
    h.finish().await;
}

#[tokio::test]
async fn cancel_during_reconnect_lookup_stops_submission_after_release() {
    let (mut h, mut c) = open(false).await;
    let (held, lookup) = reconnect_queued(&mut h, &mut c).await;
    h.cancel().await;
    h.barrier(&mut c, 6).await;
    c.event("main", turn("active", 11, Some("done")));
    h.state("idle").await;
    c.event("main", terminal("held", 12, "applied"));
    assert_eq!(h.answer(3).await["result"]["messageId"], "held");
    c.event("main", turn("mine", 13, None));
    h.state("running").await;
    c.ok(&lookup, accepted("main", held.clone(), "queued"));
    let mut a = c.call("session.stop").await;
    let mut b = c.call("session.stop").await;
    if a["params"].get("submissionId").is_none() {
        std::mem::swap(&mut a, &mut b);
    }
    assert_eq!(
        a["params"],
        json!({"sessionId":"session","submissionId":held["data"]["submission_id"]})
    );
    assert_eq!(
        b["params"],
        json!({"sessionId":"session","branchId":"main","turnId":"active"})
    );
    c.ok(&a, turn_stopped(14));
    c.ok(&b, json!({"stopped":false}));
    c.event("main", turn("mine", 14, Some("cancelled")));
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    assert!(collect_stops(&mut h, &mut c, 20).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn waiting_released_submission_stop_survives_reconnect() {
    let (mut h, mut c) = open(false).await;
    let sid = release_before_start(&mut h, &mut c).await;
    h.unkeyed(4, "queue").await;
    let b = c.queued("b", 11).await;
    h.barrier(&mut c, 5).await;
    h.cancel().await;
    let stop_b = c.stop_submission().await;
    assert_eq!(stop_b["params"]["submissionId"], b["data"]["submission_id"]);
    assert!(collect_stops(&mut h, &mut c, 10).await.is_empty());
    c.frames.send(json!("fixture")).unwrap();
    c.answer(
        "session.attach",
        json!({"sequence":12,"model":{"providerId":"test","modelId":"model"}}),
    )
    .await;
    c.directory("main").await;
    c.answer("session.history", page(12, json!([turn("a", 12, None)])))
        .await;
    h.state("running").await;
    let again = c.stop_submission().await;
    assert_eq!(again["params"], stop_b["params"]);
    c.ok(&again, withdrawn(13));
    assert_eq!(h.answer(4).await["error"]["code"], -32800);
    let stop_a = c.stop_submission().await;
    assert_eq!(
        stop_a["params"],
        json!({"sessionId":"session","submissionId":sid})
    );
    c.ok(&stop_a, turn_stopped(14));
    c.event("main", turn("a", 14, Some("cancelled")));
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    assert!(collect_stops(&mut h, &mut c, 20).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn same_branch_resume_preserves_released_submission_for_cancel() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "first").await;
    let own = c.queued("one", 9).await;
    let release = terminal("one", 10, "applied");
    c.event("main", release.clone());
    assert_eq!(h.answer(3).await["result"]["messageId"], "one");
    let read = resume::begin(&mut h, &mut c, 4).await;
    let other = input(
        &json!({"params":{"submissionId":"other"}}),
        "other-input",
        11,
    );
    c.ok(&read, page(11, json!([own, release, other])));
    c.directory("main").await;
    assert!(h.answer(4).await["result"].is_object());
    h.cancel().await;
    let stop = c.stop_submission().await;
    assert_eq!(
        stop["params"],
        json!({"sessionId":"session","submissionId":own["data"]["submission_id"]})
    );
    c.ok(&stop, turn_stopped(12));
    assert!(collect_stops(&mut h, &mut c, 20).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn released_submission_skipped_by_another_turn_remains_cancellable_after_turn_end() {
    let (mut h, mut c) = open(false).await;
    let sid = release_before_start(&mut h, &mut c).await;
    c.event(
        "main",
        input(&json!({"params":{"submissionId":"other"}}), "other", 11),
    );
    c.event("main", terminal("other", 12, "applied"));
    c.event("main", turn("other-turn", 13, None));
    c.event("main", terminal("other", 14, "consumed"));
    h.state("running").await;
    c.event("main", turn("other-turn", 15, Some("done")));
    assert_eq!(h.state("idle").await["stopReason"], "end_turn");
    h.cancel().await;
    let stop = c.stop_submission().await;
    assert_eq!(
        stop["params"],
        json!({"sessionId":"session","submissionId":sid})
    );
    c.ok(&stop, turn_stopped(16));
    assert!(collect_stops(&mut h, &mut c, 20).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn lost_released_stop_reply_retries_once_after_reconnect_and_settles_on_none() {
    let (mut h, mut c) = open(false).await;
    let sid = release_before_start(&mut h, &mut c).await;
    h.cancel().await;
    let first = c.stop_submission().await;
    assert_eq!(first["params"]["submissionId"], sid);
    h.barrier(&mut c, 4).await;
    c.frames.send(json!("fixture")).unwrap();
    c.attach("main").await;
    let retry = c.stop_submission().await;
    assert_eq!(retry["params"], first["params"]);
    c.ok(&retry, stop_none());
    assert!(collect_stops(&mut h, &mut c, 10).await.is_empty());
    h.unkeyed(5, "after-reconnect").await;
    let next = c.call("session.submit").await;
    c.ok(&next, receipt("main", input(&next, "next", 11), "released"));
    assert_eq!(h.answer(5).await["result"]["messageId"], "next");
    h.finish().await;
}

#[tokio::test]
async fn wanted_released_submission_survives_consumed_until_queued_stop_replies() {
    let (mut h, mut c) = open(false).await;
    let sid = release_before_start(&mut h, &mut c).await;
    h.unkeyed(4, "later").await;
    let later = c.queued("b", 11).await;
    h.barrier(&mut c, 5).await;
    h.cancel().await;
    let stop_b = c.stop_submission().await;
    assert_eq!(
        stop_b["params"]["submissionId"],
        later["data"]["submission_id"]
    );
    c.event("main", turn("a", 12, None));
    h.state("running").await;
    c.event("main", terminal("one", 13, "consumed"));
    assert!(collect_stops(&mut h, &mut c, 10).await.is_empty());
    c.event("main", terminal("b", 14, "deleted"));
    c.ok(&stop_b, withdrawn(14));
    assert_eq!(h.answer(4).await["error"]["code"], -32800);
    let stop_a = c.stop_submission().await;
    assert_eq!(
        stop_a["params"],
        json!({"sessionId":"session","submissionId":sid})
    );
    c.ok(&stop_a, turn_stopped(15));
    c.event("main", turn("a", 15, Some("cancelled")));
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    assert!(collect_stops(&mut h, &mut c, 20).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn none_after_in_flight_binding_recovers_on_disconnect_and_repeat_cancel() {
    for state in ["deleted", "queued"] {
        let (mut h, mut c) = open(false).await;
        h.unkeyed(3, "queued").await;
        let submit = c.call("session.submit").await;
        let sid = submit["params"]["submissionId"].clone();
        h.cancel_request(3).await;
        let stop = c.stop_submission().await;
        assert_eq!(stop["params"]["submissionId"], sid);
        let item = input(&submit, "held", 9);
        c.event("main", item.clone());
        c.ok(&submit, inserted(&submit, item.clone()));
        h.barrier(&mut c, 4).await;
        c.ok(&stop, stop_none());
        let read = c.call("session.input_lookup").await;
        assert_eq!(read["params"]["submissionId"], sid);
        c.frames.send(json!("fixture")).unwrap();
        c.attach("other").await;
        let again = c.call("session.input_lookup").await;
        assert_eq!(again["params"]["submissionId"], sid);
        c.ok(&again, accepted("main", item, state));
        if state == "queued" {
            let retry = c.stop_submission().await;
            assert_eq!(
                retry["params"],
                json!({"sessionId":"session","submissionId":sid})
            );
            c.ok(&retry, withdrawn(10));
        }
        assert_eq!(h.answer(3).await["error"]["code"], -32800);
        h.finish().await;
    }

    let (mut h, mut c) = open(false).await;
    c.event("main", turn("active", 9, None));
    h.state("running").await;
    h.unkeyed(3, "queued").await;
    let submit = c.call("session.submit").await;
    let sid = submit["params"]["submissionId"].clone();
    h.cancel_request(3).await;
    let stop = c.stop_submission().await;
    assert_eq!(stop["params"]["submissionId"], sid);
    let queued = input(&submit, "held", 10);
    c.event("main", queued.clone());
    c.ok(&submit, inserted(&submit, queued.clone()));
    h.barrier(&mut c, 4).await;
    tokio::time::pause();
    c.ok(&stop, stop_none());
    h.barrier(&mut c, 5).await;
    h.cancel().await;
    h.barrier(&mut c, 6).await;
    tokio::time::resume();
    c.event("main", terminal("held", 11, "deleted"));
    let lookup = c.call("session.input_lookup").await;
    assert_eq!(lookup["params"]["submissionId"], sid);
    c.ok(&lookup, accepted("main", queued, "deleted"));
    assert_eq!(h.answer(3).await["error"]["code"], -32800);
    let turn_stop = c.call("session.stop").await;
    assert_eq!(
        turn_stop["params"],
        json!({"sessionId":"session","branchId":"main","turnId":"active"})
    );
    c.ok(&turn_stop, json!({"stopped":true,"sequence":12}));
    c.event("main", turn("active", 12, Some("cancelled")));
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    h.finish().await;
}

#[tokio::test]
async fn cancelled_switch_reuses_the_unwritten_key_without_stopping() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "redirect-key").await;
    c.unseen().await;
    let first = c.call("session.submit").await;
    let sid = first["params"]["submissionId"].clone();
    h.cancel_request(3).await;
    h.barrier(&mut c, 5).await;
    c.reject(&first, "branch_not_default");
    c.answer(
        "session.branches",
        json!({"defaultBranchId":"child","branches":[]}),
    )
    .await;
    c.switched("child").await;
    assert_eq!(h.answer(3).await["error"]["code"], -32800);

    h.view_notice().await;
    h.reload(&mut c, "child", 8).await;
    h.prompt(4, "redirect-key").await;
    c.unseen().await;
    let fresh = c.call("session.submit").await;
    assert_eq!(fresh["params"]["submissionId"], sid);
    let event = input(&fresh, "resent", 9);
    c.ok(&fresh, receipt("child", event, "released"));
    assert_eq!(h.answer(4).await["result"]["messageId"], "resent");
    h.finish().await;
}

#[tokio::test]
async fn consumed_submission_still_stops_after_reconnect_while_turn_is_open() {
    let (mut h, mut c) = open(false).await;
    let sid = release_before_start(&mut h, &mut c).await;
    h.cancel().await;
    let first = c.stop_submission().await;
    assert_eq!(
        first["params"],
        json!({"sessionId":"session","submissionId":sid})
    );
    c.event("main", turn("first", 11, None));
    h.state("running").await;
    c.event("main", terminal("one", 12, "consumed"));
    c.event("other", turn("other-turn", 12, Some("done")));
    h.barrier(&mut c, 4).await;
    c.frames.send(json!("fixture")).unwrap();
    c.answer(
        "session.attach",
        json!({"sequence":12,"model":{"providerId":"test","modelId":"model"}}),
    )
    .await;
    c.directory("main").await;
    c.answer("session.history", page(12, json!([]))).await;
    let retry = c.stop_submission().await;
    assert_eq!(
        retry["params"],
        json!({"sessionId":"session","submissionId":sid})
    );
    c.ok(&retry, turn_stopped(13));
    c.event("main", turn("first", 13, Some("cancelled")));
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    assert!(collect_stops(&mut h, &mut c, 10).await.is_empty());
    h.finish().await;

    let (mut h, mut c) = open(false).await;
    let sid = release_before_start(&mut h, &mut c).await;
    h.unkeyed(4, "later").await;
    let later = c.queued("b", 11).await;
    h.barrier(&mut c, 5).await;
    h.cancel().await;
    let stop_b = c.stop_submission().await;
    assert_eq!(
        stop_b["params"]["submissionId"],
        later["data"]["submission_id"]
    );
    c.event("main", turn("first", 12, None));
    h.state("running").await;
    c.event("main", terminal("one", 13, "consumed"));
    c.event("other", turn("other-turn", 13, Some("done")));
    h.barrier(&mut c, 6).await;
    c.frames.send(json!("fixture")).unwrap();
    c.answer(
        "session.attach",
        json!({"sequence":13,"model":{"providerId":"test","modelId":"model"}}),
    )
    .await;
    c.directory("main").await;
    c.answer("session.history", page(13, json!([]))).await;
    let again_b = c.stop_submission().await;
    assert_eq!(again_b["params"], stop_b["params"]);
    c.ok(&again_b, withdrawn(14));
    assert_eq!(h.answer(4).await["error"]["code"], -32800);
    let stop_a = c.stop_submission().await;
    assert_eq!(
        stop_a["params"],
        json!({"sessionId":"session","submissionId":sid})
    );
    c.ok(&stop_a, turn_stopped(15));
    c.event("main", turn("first", 15, Some("cancelled")));
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    assert!(collect_stops(&mut h, &mut c, 20).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn lost_stop_retries_when_lookup_precedes_the_original_write() {
    retry_lost_stop(false).await;
}

#[tokio::test]
async fn lost_stop_retries_when_history_shows_consumption_but_lookup_fails() {
    retry_lost_stop(true).await;
}

async fn retry_lost_stop(consumed: bool) {
    let (mut h, mut c) = open(false).await;
    h.deadline = Instant::now() + Duration::from_secs(30);
    c.deadline = h.deadline;
    h.unkeyed(3, "cancel-me").await;
    let submit = c.call("session.submit").await;
    let sid = &submit["params"]["submissionId"];
    h.cancel_request(3).await;
    let stop = c.stop_submission().await;
    assert_eq!(&stop["params"]["submissionId"], sid);
    c.frames.send(json!("fixture")).unwrap();
    let events = [
        input(&submit, "own", 9),
        terminal("own", 10, "applied"),
        turn("own_turn", 11, None),
        terminal("own", 12, "consumed"),
    ];
    if consumed {
        c.answer(
            "session.attach",
            json!({"sequence":12,"model":{"providerId":"test","modelId":"model"}}),
        )
        .await;
        c.directory("main").await;
        c.answer("session.history", page(12, json!(events))).await;
        h.state("running").await;
    } else {
        c.attach("main").await;
    }
    let read = c.call("session.input_lookup").await;
    assert_eq!(&read["params"]["submissionId"], sid);
    if consumed {
        c.reject(&read, "operation_interrupted");
    } else {
        c.ok(&read, json!({"status":"unknown"}));
    }
    let reply = h.answer(3).await;
    assert_eq!(reply["error"]["data"]["code"], "submission_unknown");
    assert_eq!(&reply["error"]["data"]["submissionId"], sid);
    if !consumed {
        for event in events {
            c.event("main", event);
        }
        h.state("running").await;
    }
    let retry = c.stop_submission().await;
    assert_eq!(retry["params"], stop["params"]);
    c.ok(&retry, turn_stopped(13));
    c.event("main", turn("own_turn", 13, Some("cancelled")));
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    assert!(collect_stops(&mut h, &mut c, 10).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn definitive_submit_rejection_does_not_trigger_another_stop() {
    let (mut h, mut c) = open(false).await;
    h.deadline = Instant::now() + Duration::from_secs(30);
    c.deadline = h.deadline;
    h.unkeyed(3, "blocked").await;
    let submit = c.call("session.submit").await;
    h.cancel_request(3).await;
    let stop = c.stop_submission().await;
    assert_eq!(
        stop["params"]["submissionId"],
        submit["params"]["submissionId"]
    );
    c.reject(&submit, "input_blocked");
    assert_eq!(
        h.answer(3).await["error"]["data"]["nativeAppError"],
        "input_blocked"
    );
    c.reject(&stop, "operation_interrupted");
    assert!(collect_stops(&mut h, &mut c, 10).await.is_empty());
    h.finish().await;
}

mod interactions;
mod tool_live;

fn active_goal() -> Value {
    json!({"objective":"Reach Venus","status":{"kind":"active"},"evaluator":false})
}

async fn v1_goal_session(runs: bool, busy: bool) -> (Harness, Controls) {
    goal_session_with(Daemon::GoalRuns(runs), busy).await
}

async fn goal_session_with(daemon: Daemon, busy: bool) -> (Harness, Controls) {
    let (mut h, mut c) = start(daemon).await;
    h.initialize(1, json!({"protocolVersion":1,"clientCapabilities":{"_meta":{"lody":{"subagentEvents":{"version":1}}}}})).await;
    h.request(2, "session/new", json!({"cwd":"/tmp","mcpServers":[]}))
        .await;
    c.answer("session.create", json!({"sessionId":"session"}))
        .await;
    v1_attach(&mut c, 8, busy, &[]).await;
    let plain = c.call("session.goal.get").await;
    assert_eq!(
        plain["params"],
        json!({"sessionId":"session","branchId":"main"})
    );
    c.ok(
        &plain,
        json!({"branchId":"main","through":8,"goal":busy.then(active_goal)}),
    );
    assert_eq!(h.reply(2).await["result"]["sessionId"], "session");
    (h, c)
}

async fn submit_goal(h: &mut Harness) {
    h.request(
        3,
        "session/prompt",
        json!({"sessionId":"session","prompt":[],
            "_meta":{"lody":{"goalControl":{"version":1,"action":"set","objective":"Reach Venus"}}}
        }),
    )
    .await;
}

fn queued_goal() -> Value {
    json!({"id":"goal","sequence":9,"create_at":1,"type":"input","name":"message","data":{"mode":"queue","blocks":[{"type":"raw","key":"goal:state","text":"state"}]}})
}

async fn v1_goal_running(runs: bool) -> (Harness, Controls) {
    let (mut h, mut c) = v1_goal_session(runs, false).await;
    start_goal(&mut h, &mut c, runs).await;
    (h, c)
}

async fn start_goal(h: &mut Harness, c: &mut Controls, runs: bool) {
    submit_goal(h).await;
    c.answer("session.goal.set", json!({"sequence":9})).await;
    let mut params = json!({"sessionId":"session","branchId":"main"});
    let mut snapshot = json!({"branchId":"main","through":10,
            "goal":active_goal()});
    if runs {
        params["run"] = json!(9);
        snapshot["run"] = json!({"status":"active"});
    }
    let get = c.call("session.goal.get").await;
    assert_eq!(get["params"], params);
    c.ok(&get, snapshot.clone());
    loop {
        let frame = h.frame().await;
        assert_eq!(frame["method"], "session/update", "{frame}");
        if frame["params"]["update"]["_meta"]["lody"]["goal"]["status"] == "active" {
            break;
        }
    }
}

#[tokio::test]
async fn v1_reconnected_goal_distinguishes_unknown_outcomes_from_legacy_recovery() {
    for result in [
        Some(json!(null)),
        Some(json!({"status":"unknown"})),
        Some(json!({"status":"stopped","turnId":null})),
        None,
    ] {
        let (mut h, mut c) = v1_goal_running(result.is_some()).await;
        c.frames.send(json!("fixture")).unwrap();
        v1_attach(&mut c, 20, false, &[]).await;
        let plain = c.call("session.goal.get").await;
        assert_eq!(
            plain["params"],
            json!({"sessionId":"session","branchId":"main"})
        );
        let mut snapshot = json!({"branchId":"main","through":20,"goal":null});
        c.ok(&plain, snapshot.clone());
        if let Some(run) = &result {
            let get = c.call("session.goal.get").await;
            assert_eq!(get["params"]["run"], 9);
            snapshot["run"] = run.clone();
            c.ok(&get, snapshot);
        }
        let reply = h.reply(3).await;
        if result.is_some() {
            assert_eq!(reply["error"]["code"], -32001, "{reply}");
            assert_eq!(
                reply["error"]["data"],
                json!({"code":"goal_outcome_unknown","sessionId":"session","run":9})
            );
        } else {
            assert_eq!(reply["result"]["stopReason"], "end_turn", "{reply}");
        }
        h.finish().await;
    }
}

async fn stalled_goal_lookup(stall_turn: bool) {
    let (mut h, mut c) = v1_goal_running(true).await;
    c.frames.send(json!("fixture")).unwrap();
    v1_attach(&mut c, 20, false, &[]).await;
    let mut get = c.call("session.goal.get").await;
    if get["params"].get("run").is_none() {
        c.ok(&get, json!({"branchId":"main","through":20,"goal":null}));
        get = c.call("session.goal.get").await;
    }
    for attempt in 0..2 {
        if attempt == 1 {
            get = c.call("session.goal.get").await;
        }
        assert_eq!(get["params"]["run"], 9);
        if stall_turn {
            c.ok(
                &get,
                json!({"branchId":"main","through":20,"goal":null,
                "run":{"status":"stopped","turnId":"mine"}}),
            );
            let read = c.call("session.turn.get").await;
            assert_eq!(read["params"]["turnId"], "mine");
        }
        advance_close_clock(&mut h, &mut c, 3).await;
    }
    let result = h.reply(3).await;
    assert_eq!(result["error"]["code"], -32001, "{result}");
    assert!(
        result["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Timed out")
    );
    h.request(
        4,
        "session/prompt",
        json!({"sessionId":"session","prompt":[],
        "_meta":{"lody":{"goalControl":{"version":1,"action":"set","objective":"Next"}}}}),
    )
    .await;
    let next = c.call("session.goal.set").await;
    c.reject(&next, "cancelled");
    h.reply(4).await;
    h.finish().await;
}

#[tokio::test]
async fn v1_reconnected_goal_times_out_a_stalled_run_read() {
    stalled_goal_lookup(false).await;
}

#[tokio::test]
async fn v1_reconnected_goal_times_out_a_stalled_turn_read() {
    stalled_goal_lookup(true).await;
}

#[tokio::test]
async fn v1_reconnected_goal_clears_the_snapshot_on_a_default_branch_switch() {
    let (mut h, mut c) = v1_goal_running(true).await;
    c.frames.send(json!("fixture")).unwrap();
    c.answer(
        "session.attach",
        json!({"defaultBranch":{"branchId":"other","sequence":8}}),
    )
    .await;
    c.directory("other").await;
    c.answer(
        "session.history",
        json!({"through":8,"events":[],"nextAfter":8,"done":true}),
    )
    .await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"other","through":8,"turn":null,"output":null}),
    )
    .await;
    c.deadline = Instant::now() + Duration::from_secs(5);
    let get = c.call("session.goal.get").await;
    assert_eq!(
        get["params"],
        json!({"sessionId":"session","branchId":"other"})
    );
    c.ok(&get, json!({"branchId":"other","through":8,"goal":null}));
    let mut cleared = false;
    let mut unknown = false;
    while !cleared || !unknown {
        let frame = h.frame().await;
        if frame["id"] == 3 {
            assert_eq!(frame["error"]["data"]["code"], "submission_unknown");
            unknown = true;
        }
        cleared |= frame["params"]["update"]["_meta"]["lody"].get("goal") == Some(&Value::Null);
    }
    h.finish().await;
}

#[tokio::test]
async fn v1_reconnected_goal_legacy_keeps_the_replayed_continuation_failure() {
    let (mut h, mut c) = v1_goal_running(false).await;
    c.event("main", queued_goal());
    c.event("main", turn("first", 10, None));
    c.event("main", terminal("goal", 11, "consumed"));
    c.event("main", turn("first", 12, Some("end_turn")));
    c.answer(
        "session.goal.get",
        json!({"branchId":"main","through":12,"goal":active_goal()}),
    )
    .await;
    h.request(4, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    h.reply(4).await;
    c.frames.send(json!("fixture")).unwrap();
    let mut failure = turn("second", 16, Some("stop"));
    failure["data"] = json!({"turn_id":"second","status":"failed","error":"offline failure"});
    let continuation = json!({"id":"next","sequence":13,"create_at":1,"type":"input","name":"message","data":{"mode":"queue","blocks":[{"type":"raw","text":"<dim-goal kind=\"continuation\">"}]}});
    c.deadline = Instant::now() + Duration::from_secs(6);
    c.answer("session.attach", json!({"sequence":16})).await;
    c.directory("main").await;
    let events = json!([
        continuation,
        turn("second", 14, None),
        terminal("next", 15, "consumed"),
        failure
    ]);
    c.answer(
        "session.history",
        json!({"through":16,"events":events,"nextBefore":1,"nextAfter":16,"done":true}),
    )
    .await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":16,"turn":null,"output":null}),
    )
    .await;
    let read = c.call("session.goal.get").await;
    assert!(read["params"].get("run").is_none());
    let mut paused = active_goal();
    paused["status"] = json!({"kind":"paused","reason":"turn_failed"});
    c.ok(&read, json!({"branchId":"main","through":16,"goal":paused}));
    let result = h.reply(3).await;
    assert_eq!(result["error"]["data"]["code"], "turn_failed", "{result}");
    h.finish().await;
}

#[tokio::test]
async fn v1_reconnected_goal_capability_does_not_change_pause_or_clear() {
    for action in ["pause", "clear"] {
        let (mut h, mut c) = v1_goal_session(true, true).await;
        h.request(
            3,
            "session/prompt",
            json!({"sessionId":"session","prompt":[],
            "_meta":{"lody":{"goalControl":{"version":1,"action":action}}}}),
        )
        .await;
        c.answer(&format!("session.goal.{action}"), json!({"sequence":9}))
            .await;
        let get = c.call("session.goal.get").await;
        assert!(get["params"].get("run").is_none());
        c.event("main", turn("other", 10, Some("cancelled")));
        c.ok(&get, json!({"branchId":"main","through":10,"goal":null}));
        let result = h.reply(3).await;
        assert_eq!(result["result"]["stopReason"], "cancelled", "{result}");
        h.finish().await;
    }
}

async fn goal_still_pending(h: &mut Harness, c: &mut Controls, id: u64) {
    h.request(id, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    loop {
        let frame = h.frame().await;
        if frame["id"] == id {
            return;
        }
        assert_eq!(frame["method"], "session/update", "{frame}");
    }
}

#[tokio::test]
async fn v1_goal_outcome_waits_for_its_marker_then_withdrawal_or_consumption() {
    for withdraw in [true, false] {
        let (mut h, mut c) = v1_goal_session(true, true).await;
        submit_goal(&mut h).await;
        c.answer("session.goal.set", json!({"sequence":9})).await;
        let get = c.call("session.goal.get").await;
        assert_eq!(get["params"]["run"], 9);
        let mut paused = active_goal();
        paused["status"] = json!({"kind":"paused","reason":"user"});
        c.ok(&get,json!({"branchId":"main","through":14,"goal":paused,"run":{"status":"stopped","turnId":null}}));
        loop {
            let frame = h.frame().await;
            assert_eq!(frame["method"], "session/update", "{frame}");
            if frame["params"]["update"]["_meta"]["lody"]["goal"]["status"] == "paused" {
                break;
            }
        }
        goal_still_pending(&mut h, &mut c, 4).await;
        c.event("main", queued_goal());
        goal_still_pending(&mut h, &mut c, 5).await;
        if withdraw {
            c.event("main", terminal("goal", 11, "deleted"));
        } else {
            c.event("main", turn("other", 11, Some("end_turn")));
            c.event("main", terminal("goal", 12, "applied"));
            c.event("main", turn("mine", 13, None));
            c.event("main", terminal("goal", 14, "consumed"));
        }
        let reply = h.reply(3).await;
        assert_eq!(
            reply["error"]["data"]["code"], "goal_outcome_unknown",
            "{reply}"
        );
        h.finish().await;
    }
}

#[tokio::test]
async fn v1_goal_outcome_waits_for_the_next_turn_after_a_normal_end() {
    let (mut h, mut c) = v1_goal_session(true, true).await;
    submit_goal(&mut h).await;
    c.answer("session.goal.set", json!({"sequence":9})).await;
    let get = c.call("session.goal.get").await;
    c.event("main", queued_goal());
    c.event("main", terminal("goal", 10, "applied"));
    c.event("main", turn("other", 11, Some("end_turn")));
    c.ok(&get,json!({"branchId":"main","through":13,"goal":null,"run":{"status":"stopped","turnId":null}}));
    goal_still_pending(&mut h, &mut c, 4).await;
    c.event("main", turn("next", 12, None));
    c.event("main", terminal("goal", 13, "consumed"));
    let reply = h.reply(3).await;
    assert_eq!(
        reply["error"]["data"]["code"], "goal_outcome_unknown",
        "{reply}"
    );
    h.finish().await;
}

#[tokio::test]
async fn v1_goal_outcome_uses_the_last_received_end_after_downgrade() {
    for reason in ["failed", "end_turn", "output_limit"] {
        let (mut h, mut c) = v1_goal_running(true).await;
        c.event("main", queued_goal());
        c.event("main", turn("mine", 10, None));
        c.event("main", terminal("goal", 11, "consumed"));
        let mut end = turn("mine", 12, Some(reason));
        if reason == "failed" {
            end["data"] = json!({"turn_id":"mine","status":"failed","error":"lost link"});
        }
        c.event("main", end);
        let held = c.call("session.goal.get").await;
        assert_eq!(held["params"]["run"], 9);
        c.frames.send(json!("legacy")).unwrap();
        v1_attach(&mut c, 15, false, &[]).await;
        let get = c.call("session.goal.get").await;
        assert!(get["params"].get("run").is_none());
        c.ok(&get, json!({"branchId":"main","through":15,"goal":null}));
        let reply = h.reply(3).await;
        if reason == "failed" {
            assert_eq!(reply["error"]["data"]["code"], "turn_failed", "{reply}");
        } else {
            let expected = if reason == "output_limit" {
                "max_tokens"
            } else {
                "end_turn"
            };
            assert_eq!(reply["result"]["stopReason"], expected, "{reply}");
        }
        h.finish().await;
    }
}

async fn goal_read_overtakes_refresh(busy: bool) {
    let (mut h, mut c) = v1_goal_session(true, false).await;
    submit_goal(&mut h).await;
    let set = c.call("session.goal.set").await;
    c.event("main", queued_goal());
    let plain = c.call("session.goal.get").await;
    assert!(plain["params"].get("run").is_none());
    c.event("main", turn("mine", 10, None));
    c.event("main", terminal("goal", 11, "consumed"));
    c.event("main", turn("mine", 12, Some("end_turn")));
    c.ok(&set, json!({"sequence":9}));
    if busy {
        c.reject(&plain, "busy");
    }
    c.deadline = Instant::now() + Duration::from_secs(5);
    let mut read = c.call("session.goal.get").await;
    assert_eq!(read["params"]["run"], 9);
    if busy {
        c.reject(&read, "busy");
        read = c.call("session.goal.get").await;
        assert_eq!(read["params"]["run"], 9);
    }
    c.ok(&read,json!({"branchId":"main","through":12,"goal":null,"run":{"status":"stopped","turnId":"mine"}}));
    h.deadline = Instant::now() + Duration::from_secs(5);
    let reply = h.reply(3).await;
    assert_eq!(reply["result"]["stopReason"], "end_turn", "{reply}");
    h.finish().await;
}

#[tokio::test]
async fn v1_goal_outcome_is_not_blocked_by_a_stalled_refresh() {
    goal_read_overtakes_refresh(false).await;
}

#[tokio::test]
async fn v1_goal_outcome_retries_even_if_the_superseded_refresh_fails() {
    goal_read_overtakes_refresh(true).await;
}

async fn expect_completed_goal(h: &mut Harness) {
    loop {
        let frame = h.frame().await;
        assert_eq!(frame["method"], "session/update", "{frame}");
        if frame["params"]["update"]["_meta"]["lody"]["goal"]["status"] == "complete" {
            return;
        }
    }
}

async fn final_goal_read_errors(turn_error: bool) {
    let (mut h, mut c) = v1_goal_running(true).await;
    c.event("main", queued_goal());
    c.event("main", turn("mine", 10, None));
    c.event("main", terminal("goal", 11, "consumed"));
    c.event("main", turn("mine", 12, Some("end_turn")));
    let active = c.call("session.goal.get").await;
    assert_eq!(active["params"]["run"], 9);
    c.ok(
        &active,
        json!({"branchId":"main","through":12,"goal":active_goal(),"run":{"status":"active"}}),
    );
    goal_still_pending(&mut h, &mut c, 4).await;
    let mut marker = queued_goal();
    marker["id"] = json!("done");
    marker["sequence"] = json!(13);
    marker["data"]["mode"] = json!("append");
    c.event("main", marker);
    let mut completed = active_goal();
    completed["status"] = json!({"kind":"completed"});
    for attempt in 0..2 {
        let read = c.call("session.goal.get").await;
        assert_eq!(read["params"]["run"], 9);
        if turn_error {
            c.ok(&read, json!({"branchId":"main","through":13,"goal":completed,"run":{"status":"stopped","turnId":"mine"}}));
            let turn = c.call("session.turn.get").await;
            assert_eq!(turn["params"]["turnId"], "mine");
            if attempt == 0 {
                expect_completed_goal(&mut h).await;
            }
            c.reject(&turn, "busy");
        } else {
            c.reject(&read, "busy");
        }
    }
    let reply = h.reply(3).await;
    assert_eq!(reply["error"]["message"], "busy", "{reply}");
    if !turn_error {
        let plain = c.call("session.goal.get").await;
        assert!(plain["params"].get("run").is_none());
        c.ok(
            &plain,
            json!({"branchId":"main","through":13,"goal":completed}),
        );
        expect_completed_goal(&mut h).await;
    }
    goal_still_pending(&mut h, &mut c, 5).await;
    h.finish().await;
}

#[tokio::test]
async fn v1_goal_display_updates_before_the_turn_lookup_can_fail() {
    final_goal_read_errors(true).await;
}

#[tokio::test]
async fn v1_goal_display_recovers_after_both_run_reads_fail() {
    final_goal_read_errors(false).await;
}

#[tokio::test]
async fn v1_goal_cancel_withdraws_its_input_after_an_inactive_pause() {
    for scoped in [true, false] {
        let (mut h, mut c) = v1_goal_running(scoped).await;
        c.event("main", queued_goal());
        goal_still_pending(&mut h, &mut c, 4).await;
        h.cancel().await;
        let pause = c.call("session.goal.pause").await;
        let mut target = json!({"sessionId":"session","branchId":"main"});
        if scoped {
            target["run"] = json!(9);
        }
        assert_eq!(pause["params"], target);
        if scoped {
            c.reject(&pause, "goal_run_not_active");
        } else {
            c.ok(&pause, json!({"sequence":9}));
        }
        let withdraw = c.call("session.input.withdraw").await;
        assert_eq!(withdraw["params"]["inputId"], "goal");
        c.ok(&withdraw, json!({"status":"deleted"}));
        let reply = h.reply(3).await;
        assert_eq!(reply["result"]["stopReason"], "cancelled", "{reply}");
        assert!(reply["result"]["_meta"]["dim"]["nativeCancellation"].is_null());
        goal_still_pending(&mut h, &mut c, 5).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn v1_goal_cancel_waits_for_its_named_turn_even_if_stop_misses() {
    for (during_pause, end_first) in [(false, false), (false, true), (true, true)] {
        let (mut h, mut c) = v1_goal_running(true).await;
        c.event("main", queued_goal());
        let pause = if during_pause {
            goal_still_pending(&mut h, &mut c, 4).await;
            h.cancel().await;
            let pause = c.call("session.goal.pause").await;
            assert_eq!(pause["params"]["run"], 9);
            Some(pause)
        } else {
            None
        };
        c.event("main", turn("mine", 10, None));
        c.event("main", terminal("goal", 11, "consumed"));
        goal_still_pending(&mut h, &mut c, 5).await;
        if let Some(pause) = pause {
            c.reject(&pause, "goal_run_not_active");
        } else {
            h.cancel().await;
        }
        let stop = c.call("session.stop").await;
        assert_eq!(
            stop["params"],
            json!({"sessionId":"session","branchId":"main","turnId":"mine"})
        );
        if !end_first {
            c.ok(&stop, json!({"stopped":false}));
            goal_still_pending(&mut h, &mut c, 6).await;
        }
        c.event("main", turn("mine", 12, Some("end_turn")));
        if end_first {
            c.event("main", turn("other", 13, None));
            goal_still_pending(&mut h, &mut c, 7).await;
            c.ok(&stop, json!({"stopped":false}));
        }
        let reply = h.reply(3).await;
        assert_eq!(reply["result"]["stopReason"], "cancelled", "{reply}");
        c.answer(
            "session.goal.get",
            json!({"branchId":"main","through":13,"goal":active_goal()}),
        )
        .await;
        goal_still_pending(&mut h, &mut c, 8).await;
        h.finish().await;
    }
}

async fn released_goal_during_compaction() -> (Harness, Controls, Value) {
    let (mut h, mut c) = v1_goal_session(true, false).await;
    c.event("main", compact_command(9));
    c.event("main", compacting(10));
    submit_goal(&mut h).await;
    c.answer("session.goal.set", json!({"sequence":11})).await;
    let get = c.call("session.goal.get").await;
    assert_eq!(get["params"]["run"], 11);
    let mut input = queued_goal();
    input["sequence"] = json!(11);
    c.event("main", input);
    c.event("main", terminal("goal", 12, "applied"));
    (h, c, get)
}

async fn check_cancelled_goal(h: &mut Harness, unconfirmed: bool) {
    let reply = h.reply(3).await;
    assert_eq!(reply["result"]["stopReason"], "cancelled", "{reply}");
    assert_eq!(
        reply["result"]["_meta"]["dim"]["nativeCancellation"],
        if unconfirmed {
            json!("unconfirmed")
        } else {
            Value::Null
        }
    );
}

async fn finish_cancelled_goal(mut h: Harness, mut c: Controls, get: Value) {
    let refresh = c.call("session.goal.get").await;
    assert!(refresh["params"].get("run").is_none());
    c.ok(
        &refresh,
        json!({"branchId":"main","through":19,"goal":null}),
    );
    c.ok(&get, json!({"branchId":"main","through":19,"goal":null,"run":{"status":"stopped","turnId":null}}));
    goal_still_pending(&mut h, &mut c, 8).await;
    h.finish().await;
}

#[tokio::test]
async fn v1_goal_cancel_after_disarmed_start_leaves_successor_running() {
    let (mut h, mut c, get) = released_goal_during_compaction().await;
    c.event("main", interrupt(13));
    c.event("main", compacted(14, 10, "cancelled"));
    let mut next = queued_goal();
    next["id"] = json!("next");
    next["sequence"] = json!(15);
    c.event("main", next);
    c.event("main", terminal("next", 16, "applied"));
    c.event("main", turn("successor", 17, None));
    goal_still_pending(&mut h, &mut c, 4).await;
    h.cancel().await;
    let pause = c.call("session.goal.pause").await;
    assert_eq!(pause["params"]["run"], 11);
    c.reject(&pause, "goal_run_not_active");
    check_cancelled_goal(&mut h, true).await;
    c.event("main", terminal("next", 18, "consumed"));
    c.event("main", turn("successor", 19, Some("end_turn")));
    finish_cancelled_goal(h, c, get).await;
}

#[tokio::test]
async fn v1_goal_cancel_during_start_waits_for_consumption_or_disarm() {
    for (event, delayed_pause) in [
        ("consumed", false),
        ("interrupt", false),
        ("end", false),
        ("deleted", false),
        ("end", true),
        ("deleted", true),
    ] {
        let (mut h, mut c, get) = released_goal_during_compaction().await;
        goal_still_pending(&mut h, &mut c, 4).await;
        h.cancel().await;
        let pause = c.call("session.goal.pause").await;
        assert_eq!(pause["params"]["run"], 11);
        if !delayed_pause {
            c.ok(&pause, json!({"sequence":12}));
        }
        goal_still_pending(&mut h, &mut c, 5).await;
        match event {
            "interrupt" => c.event("main", interrupt(13)),
            "deleted" => c.event("main", terminal("goal", 13, "deleted")),
            _ => {
                c.event("main", compacted(13, 10, "completed"));
                c.event("main", turn("mine", 14, None));
                goal_still_pending(&mut h, &mut c, 6).await;
                if event == "consumed" {
                    c.event("main", terminal("goal", 15, "consumed"));
                    let stop = c.call("session.stop").await;
                    assert_eq!(stop["params"]["turnId"], "mine");
                    c.ok(&stop, json!({"stopped":true}));
                }
                c.event("main", turn("mine", 16, Some("cancelled")));
            }
        }
        if delayed_pause {
            goal_still_pending(&mut h, &mut c, 7).await;
            c.reject(&pause, "goal_run_not_active");
        }
        check_cancelled_goal(&mut h, event != "consumed").await;
        finish_cancelled_goal(h, c, get).await;
    }
}

#[tokio::test]
async fn fallback_compaction_reports_that_no_new_summary_was_written() {
    let (mut h, c) = open(false).await;
    let mut start = compacting(10);
    start["data"]["trigger"] = json!("provider_output_budget_exhausted");
    start["data"].as_object_mut().unwrap().remove("command");
    c.event("main", start);
    h.state("running").await;
    let mut finished = compacted(11, 10, "completed");
    finished["data"]["strategy"] = json!("fallback");
    c.event("main", finished);
    let mut frame = h.frame().await;
    if frame["params"]["update"]["status"] == "in_progress" {
        frame = h.frame().await;
    }
    let update = &frame["params"]["update"];
    assert_eq!(update["status"], "completed", "{frame}");
    assert_eq!(update["_meta"]["lody"]["fallback"], true, "{frame}");
    assert_eq!(h.state("idle").await["stopReason"], "end_turn");
    h.finish().await;
}

async fn v1_submit(h: &mut Harness, c: &mut Controls, id: u64, text: &str) -> Value {
    h.unkeyed(id, text).await;
    let submit = timeout_at(c.deadline, c.native.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(submit["method"], "session.submit", "{submit}");
    submit
}

async fn archive_running_prompt(goal: bool, timeout: bool) {
    let (mut h, mut c) = goal_session_with(Daemon::Archive(ArchiveServer::Goals), false).await;
    if goal {
        start_goal(&mut h, &mut c, true).await;
        c.event("main", queued_goal());
    } else {
        let submit = v1_submit(&mut h, &mut c, 3, "hello").await;
        let event = input(&submit, "goal", 9);
        c.ok(&submit, json!({"event":event}));
        c.event("main", event);
    }
    c.event("main", turn("mine", 10, None));
    c.event("main", terminal("goal", 11, "consumed"));
    h.request(4, "session/archive", json!({"sessionId":"session"}))
        .await;
    c.answer(
        "session.summaries",
        json!([{"sessionId":"session","attachedClients":1}]),
    )
    .await;
    c.directory("main").await;
    c.answer(
        "session.goal.get",
        json!({"branchId":"main","through":11,"goal":goal.then(active_goal)}),
    )
    .await;
    if goal {
        c.answer("session.goal.pause", json!({"sequence":12})).await;
    }
    c.answer(
        "session.input.pending",
        json!({"branchId":"main","through":11,"inputs":[]}),
    )
    .await;
    let stop = c.call("session.stop").await;
    if goal {
        c.ok(&stop, json!({"stopped":true}));
        let idle = c.call("session.idle").await;
        c.event("main", turn("mine", 12, Some("cancelled")));
        if timeout {
            h.cancel().await;
            h.request(6, "session/list", json!({})).await;
            c.answer("session.summaries", json!([])).await;
            assert!(h.answer(6).await["result"].is_object());
            advance_close_clock(&mut h, &mut c, 61).await;
            let error = h.answer(4).await;
            assert!(
                error["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("timed out"),
                "{error}"
            );
            c.ok(&idle, json!({}));
        } else {
            c.reject(&idle, "storage_failed");
        }
    } else {
        c.reject(&stop, "storage_failed");
    }
    if !timeout {
        let error = h.answer(4).await;
        assert_eq!(
            error["error"]["data"]["nativeAppError"], "storage_failed",
            "{error}"
        );
    }
    c.deadline = Instant::now() + Duration::from_secs(5);
    if goal {
        let pause = c.call("session.goal.pause").await;
        assert_eq!(pause["params"]["run"], 9);
        c.reject(&pause, "goal_run_not_active");
    } else {
        c.answer("session.stop", json!({"stopped":true})).await;
        c.event("main", turn("mine", 12, Some("cancelled")));
    }
    assert_eq!(h.answer(3).await["result"]["stopReason"], "cancelled");
    if goal {
        let mut paused = active_goal();
        paused["status"] = json!({"kind":"paused","reason":"user"});
        c.answer(
            "session.goal.get",
            json!({"branchId":"main","through":12,"goal":paused}),
        )
        .await;
    }
    let next = v1_submit(&mut h, &mut c, 5, "next").await;
    c.reject(&next, "input_blocked");
    assert_eq!(h.answer(5).await["result"]["stopReason"], "refusal");
    h.finish().await;
}

#[tokio::test]
async fn archive_running_goal_recovers_cancellation_after_idle_error() {
    archive_running_prompt(true, false).await;
}

#[tokio::test]
async fn archive_running_goal_recovers_explicit_cancel_after_idle_timeout() {
    archive_running_prompt(true, true).await;
}

#[tokio::test]
async fn archive_running_input_recovers_cancellation_after_stop_error() {
    archive_running_prompt(false, false).await;
}

#[tokio::test]
async fn archive_v1_invalidates_goal_during_mcp_preparation() {
    let (mut h, mut c) = start(Daemon::Archive(ArchiveServer::Goals)).await;
    h.initialize(
        1,
        json!({"protocolVersion":1,"clientCapabilities":{"_meta":{"lody":{"goal":{"version":1}}}}}),
    )
    .await;
    let session = json!({"sessionId":"session"});
    let goal = json!({"branchId":"main","through":8,"goal":null});
    let past = [
        input(&json!({"params":{"submissionId":"old"}}), "past", 1),
        terminal("past", 2, "consumed"),
    ];
    let mut open = json!({
        "sessionId":"session","cwd":std::env::temp_dir(),
        "mcpServers":[{"type":"http","name":"pending","url":"http://127.0.0.1:1/mcp","headers":[]}]
    });
    h.request(2, "session/load", open.clone()).await;
    v1_attach(&mut c, 8, false, &past).await;
    c.answer("session.goal.get", goal.clone()).await;
    c.answer("session.mcp_temporary.attach", json!({})).await;
    assert!(h.reply(2).await["result"].is_object());
    submit_goal(&mut h).await;
    let renew = c.call("session.mcp_temporary.renew").await;
    h.request(4, "session/archive", session).await;
    c.answer(
        "session.summaries",
        json!([{"sessionId":"session","attachedClients":1}]),
    )
    .await;
    c.directory("main").await;
    c.answer("session.goal.get", goal.clone()).await;
    c.answer(
        "session.input.pending",
        json!({"branchId":"main","through":8,"inputs":[]}),
    )
    .await;
    c.answer("session.stop", json!({})).await;
    c.ok(&renew, json!({}));
    for _ in 0..2 {
        c.answer("session.idle", json!({})).await;
    }
    c.answer("session.mcp_temporary.detach", json!({})).await;
    assert_eq!(c.next_method().await, "session.detach");
    c.answer(
        "session.archive",
        json!({"sessionId":"session","archivedAt":1}),
    )
    .await;
    assert_eq!(h.answer(3).await["result"]["stopReason"], "cancelled");
    assert_eq!(h.answer(4).await["result"], json!({}));
    open["mcpServers"] = json!([]);
    h.request(5, "session/load", open).await;
    v1_attach(&mut c, 8, false, &past).await;
    c.answer("session.goal.get", goal).await;
    let mut replayed = false;
    loop {
        let frame = h.frame().await;
        if frame["method"] == "session/update" {
            let update = &frame["params"]["update"];
            replayed |= update["sessionUpdate"] == "user_message_chunk"
                && update["content"]["text"] == "hello";
        } else {
            assert_eq!(frame["id"], 5, "{frame}");
            assert!(frame["result"].is_object());
            break;
        }
    }
    assert!(replayed);
    h.finish().await;
}

#[derive(Clone, Copy, Debug)]
enum ArchiveWrite {
    Input,
    Goal,
    Slash,
}

#[derive(Clone, Copy, Debug)]
enum WriteReply {
    Interrupted,
    PublicationUnknown,
    NoCode,
    Malformed,
    Rejected,
    FailedRefresh,
}

async fn archive_write_reply(v2: bool, kind: ArchiveWrite, reply: WriteReply) {
    let daemon = Daemon::Archive(ArchiveServer::Goals);
    let empty = json!({"branchId":"main","through":8,"goal":null});
    let (mut h, mut c) = if v2 {
        let (mut h, mut c) = start_with(daemon, true, 64 * 1024, String::new()).await;
        h.initialize(
            1,
            json!({
                "protocolVersion":2,"info":{"name":"client","version":"1"},
                "capabilities":{"_meta":{"ai.lody/goal":{"version":1}}}
            }),
        )
        .await;
        h.request(2, "session/new", json!({"cwd":"/tmp"})).await;
        c.answer("session.create", json!({"sessionId":"session"}))
            .await;
        c.attach("main").await;
        c.answer("session.goal.get", empty.clone()).await;
        assert_eq!(h.answer(2).await["result"]["sessionId"], "session");
        (h, c)
    } else {
        goal_session_with(daemon, false).await
    };
    let write = match kind {
        ArchiveWrite::Input => v1_submit(&mut h, &mut c, 3, "hello").await,
        ArchiveWrite::Goal => {
            submit_goal(&mut h).await;
            c.call("session.goal.set").await
        }
        ArchiveWrite::Slash => {
            h.unkeyed(3, "/goal set Reach Venus").await;
            c.answer("session.goal.get", empty.clone()).await;
            c.call("session.goal.set").await
        }
    };
    if v2 {
        assert!(h.answer(3).await["result"]["messageId"].is_string());
    }
    let session = json!({"sessionId":"session"});
    let clients = json!([{"sessionId":"session","attachedClients":1}]);
    h.request(4, "session/archive", session.clone()).await;
    c.answer("session.summaries", clients.clone()).await;
    for id in [10, 11] {
        h.request(id, "session/list", json!({})).await;
        c.answer("session.summaries", json!([])).await;
        assert!(h.answer(id).await["result"].is_object());
    }
    match reply {
        WriteReply::Interrupted => c.reject(&write, "operation_interrupted"),
        WriteReply::PublicationUnknown => c.reject(&write, "publication_unknown"),
        WriteReply::NoCode => c
            .frames
            .send(json!({
                "jsonrpc":"2.0","id":write["id"],"error":{"code":-32603,"message":"interrupted"}
            }))
            .unwrap(),
        WriteReply::Malformed => c.ok(&write, json!({})),
        WriteReply::Rejected => c.reject(&write, "input_blocked"),
        WriteReply::FailedRefresh => {
            c.ok(&write, json!({"sequence":9}));
            let refresh = c.call("session.goal.get").await;
            c.reject(&refresh, "operation_interrupted");
        }
    }
    if !v2 {
        let response = h.answer(3).await;
        assert_eq!(response["result"]["stopReason"], "cancelled", "{response}");
    }
    let archive = if matches!(reply, WriteReply::Rejected | WriteReply::FailedRefresh) {
        4
    } else {
        let failure = tokio::select! {
            response = h.answer(4) => response,
            call = c.native.recv() => panic!("v2={v2} {kind:?} {reply:?}: {call:?}"),
        };
        assert_eq!(failure["error"]["code"], -32001, "{failure}");
        if matches!(kind, ArchiveWrite::Input) {
            assert_eq!(failure["error"]["data"]["code"], "submission_unknown");
            assert_eq!(
                failure["error"]["data"]["submissionId"],
                write["params"]["submissionId"]
            );
        }
        h.unkeyed(5, "/goal").await;
        c.answer("session.goal.get", empty.clone()).await;
        assert!(h.answer(5).await["result"].is_object());
        h.request(6, "session/archive", session).await;
        c.answer("session.summaries", clients).await;
        6
    };
    c.directory("main").await;
    c.answer("session.goal.get", empty).await;
    c.answer(
        "session.input.pending",
        json!({"branchId":"main","through":9,"inputs":[]}),
    )
    .await;
    c.answer("session.stop", json!({})).await;
    for _ in 0..2 {
        c.answer("session.idle", json!({})).await;
    }
    assert_eq!(c.next_method().await, "session.detach");
    c.answer(
        "session.archive",
        json!({"sessionId":"session","archivedAt":1}),
    )
    .await;
    assert_eq!(h.answer(archive).await["result"], json!({}));
    h.finish().await;
}

#[tokio::test]
async fn archive_write_v1_goal_interrupted() {
    archive_write_reply(false, ArchiveWrite::Goal, WriteReply::Interrupted).await;
}

#[tokio::test]
async fn archive_write_v1_slash_interrupted() {
    archive_write_reply(false, ArchiveWrite::Slash, WriteReply::Interrupted).await;
}

#[tokio::test]
async fn archive_write_v2_goal_interrupted() {
    archive_write_reply(true, ArchiveWrite::Goal, WriteReply::Interrupted).await;
}

#[tokio::test]
async fn archive_write_v1_input_unknown() {
    archive_write_reply(false, ArchiveWrite::Input, WriteReply::PublicationUnknown).await;
}

#[tokio::test]
async fn archive_write_outcome_is_independent_of_command_result() {
    use ArchiveWrite::*;
    use WriteReply::*;
    for (v2, kind, reply) in [
        (false, Input, Rejected),
        (false, Goal, Rejected),
        (true, Goal, Rejected),
        (false, Slash, FailedRefresh),
        (true, Slash, FailedRefresh),
        (true, Slash, PublicationUnknown),
        (false, Goal, Malformed),
        (true, Goal, Malformed),
        (false, Input, Malformed),
        (false, Slash, Malformed),
        (true, Slash, Malformed),
        (false, Goal, NoCode),
        (true, Goal, NoCode),
    ] {
        archive_write_reply(v2, kind, reply).await;
    }
}

async fn reconnect_with_running_turn(c: &mut Controls, goal: bool) -> Value {
    c.answer("session.attach", json!({"sequence":12})).await;
    c.directory("main").await;
    c.answer("session.history", page(12, json!([]))).await;
    let running = json!({"branchId":"main","through":12,
        "turn":{"turnId":"mine","sequence":10,"ended":false},"output":null});
    c.answer("session.turn.get", running.clone()).await;
    c.answer(
        "session.goal.get",
        json!({"branchId":"main","through":12,"goal":goal.then(active_goal)}),
    )
    .await;
    running
}

async fn archive_reconnected_turn(mut h: Harness, mut c: Controls, goal: bool, pending: bool) {
    loop {
        let frame = h.frame().await;
        assert_eq!(frame["method"], "session/update", "{frame}");
        if frame["params"]["update"]["_meta"]["dim/history"]["replace"] == true {
            break;
        }
    }
    h.request(4, "session/archive", json!({"sessionId":"session"}))
        .await;
    c.answer(
        "session.summaries",
        json!([{"sessionId":"session","attachedClients":1}]),
    )
    .await;
    tokio::select! {
        () = c.directory("main") => {},
        reply = h.answer(4) => panic!("archive skipped the running turn: {reply}"),
    }
    c.answer(
        "session.goal.get",
        json!({"branchId":"main","through":12,"goal":goal.then(active_goal)}),
    )
    .await;
    if goal {
        c.answer("session.goal.pause", json!({"sequence":13})).await;
    }
    c.answer(
        "session.input.pending",
        json!({"branchId":"main","through":13,"inputs":[]}),
    )
    .await;
    let stop = c.call("session.stop").await;
    assert_eq!(
        stop["params"],
        json!({"sessionId":"session","branchId":"main"})
    );
    c.ok(&stop, json!({"stopped":true}));
    for _ in 0..2 {
        c.answer("session.idle", json!({})).await;
    }
    assert_eq!(c.next_method().await, "session.detach");
    c.answer(
        "session.archive",
        json!({"sessionId":"session","archivedAt":1}),
    )
    .await;
    if pending {
        assert_eq!(h.answer(3).await["result"]["stopReason"], "cancelled");
    }
    assert_eq!(h.answer(4).await["result"], json!({}));
    h.request(5, "session/list", json!({"archived":"only"}))
        .await;
    c.answer("session.summaries", json!([])).await;
    assert!(h.answer(5).await["result"].is_object());
    h.finish().await;
}

#[tokio::test]
async fn archive_reconnected_v1_prompt_recognized_by_submission_id() {
    let (mut h, mut c) = goal_session_with(Daemon::Archive(ArchiveServer::Goals), false).await;
    let submit = v1_submit(&mut h, &mut c, 3, "hello").await;
    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    let lookup = timeout_at(c.deadline, c.native.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(lookup["method"], "session.input_lookup");
    assert_eq!(
        lookup["params"]["submissionId"],
        submit["params"]["submissionId"]
    );
    c.ok(
        &lookup,
        json!({"status":"accepted","event":input(&submit,"accepted",9)}),
    );
    let running = reconnect_with_running_turn(&mut c, false).await;
    let turn = c.call("session.turn.get").await;
    assert_eq!(turn["params"]["inputId"], "accepted");
    c.ok(&turn, running);
    archive_reconnected_turn(h, c, false, true).await;
}

#[tokio::test]
async fn archive_reconnected_v1_goal_requires_its_own_sequence() {
    for confirmed in [true, false] {
        let (mut h, mut c) = goal_session_with(Daemon::Archive(ArchiveServer::Goals), false).await;
        if confirmed {
            start_goal(&mut h, &mut c, true).await;
        } else {
            submit_goal(&mut h).await;
            c.call("session.goal.set").await;
        }
        c.frames.send(json!("fixture")).unwrap();
        assert_eq!(c.next_method().await, "reconnected");
        reconnect_with_running_turn(&mut c, true).await;
        if confirmed {
            let read = c.call("session.goal.get").await;
            assert_eq!(read["params"]["run"], 9);
            c.ok(
                &read,
                json!({"branchId":"main","through":12,"goal":active_goal(),
                "run":{"status":"active"}}),
            );
        } else {
            let reply = h.answer(3).await;
            assert_eq!(
                reply["error"]["data"]["code"], "submission_unknown",
                "{reply}"
            );
        }
        archive_reconnected_turn(h, c, true, confirmed).await;
    }
}
