use super::*;

impl Controls {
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
    let next = c.call("session.submit").await;
    let event = input(&next, "two", 11);
    c.ok(&next, json!({"event":event}));
    c.event("main", terminal("two", 12, "applied"));
    assert_eq!(h.answer(4).await["result"]["messageId"], "two");
    h.finish().await;
}

#[tokio::test]
async fn default_switch_retries_only_once_and_close_failure_unblocks_prompts() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "key").await;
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
    assert_eq!(h.answer(3).await["error"]["code"], -32001);
    h.request(4, "session/close", json!({"sessionId":"session"}))
        .await;
    let close = c.call("session.close").await;
    c.reject(&close, "busy");
    assert_eq!(h.answer(4).await["error"]["code"], -32001);
    h.prompt(5, "after").await;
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
