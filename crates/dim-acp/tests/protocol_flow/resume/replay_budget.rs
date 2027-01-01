use super::*;

const HISTORY_BYTES: usize = 12 * 1024 * 1024 - 4096;

fn history(bytes: usize) -> Value {
    let mut event = message("old", 1);
    event["data"]["user"]["content"][0]["text"] = Value::String("x".repeat(bytes));
    json!([event, terminal("old", 2, "applied")])
}

async fn backlog(h: &mut Harness, c: &mut Controls, session: &str, bytes: usize) -> Value {
    let mut args = replay();
    args["sessionId"] = json!(session);
    h.request(3, "session/resume", args).await;
    c.answer("session.attach", json!({"sequence":8})).await;
    c.directory("main").await;
    c.answer(
        "session.history",
        json!({
            "through":8,"nextAfter":2,"done":false,"events":history(bytes)
        }),
    )
    .await;
    let next = c.call("session.history").await;
    assert_eq!(next["params"]["after"], 2);
    next
}

fn chunk(seq: u64) -> String {
    seq.to_string().repeat(256 * 1024)
}

async fn live(c: &mut Controls, last: u64) {
    c.event("main", turn("t", 9, None));
    for seq in 10..last {
        c.event("main", delta(seq, "text", &chunk(seq)));
    }
    c.event("main", turn("t", last, Some("done")));
    c.frames.send(Value::Null).unwrap();
    assert_eq!(c.next_method().await, "read");
}

async fn blocked_writer(h: &mut Harness) {
    let bytes = timeout_at(h.deadline, h.peer.fill_buf())
        .await
        .unwrap()
        .unwrap();
    assert!(!bytes.is_empty() && !bytes.contains(&b'\n'));
}

async fn read_history(h: &mut Harness, session: &str, bytes: usize) {
    let f = h.frame().await;
    assert_eq!(f["params"]["sessionId"], session);
    let u = &f["params"]["update"];
    assert_eq!(u["messageId"], "old");
    assert_eq!(u["content"][0]["text"].as_str().unwrap().len(), bytes);
}

async fn read_live(h: &mut Harness, last: u64) {
    assert_eq!(update(h, "state_update").await["state"], "running");
    for seq in 10..last {
        let f = h.frame().await;
        assert_eq!(f["params"]["sessionId"], "session");
        let u = &f["params"]["update"];
        assert_eq!(u["sessionUpdate"], "agent_message_chunk");
        assert!(u["content"]["text"] == chunk(seq), "wrong chunk at {seq}");
    }
    assert_eq!(update(h, "state_update").await["stopReason"], "end_turn");
}

const PHOTO_BYTES: usize = 3584 * 1024;

pub(super) fn three_photos() -> Value {
    let mut photo = image("photo", 9);
    let content = &mut photo["data"]["user"]["content"];
    *content = json!(vec![content[0].clone(); 3]);
    photo
}

pub(super) async fn load_photos(c: &mut Controls) {
    let data = "AAAA".repeat(PHOTO_BYTES / 4);
    for _ in 0..3 {
        c.answer("attachment.read", json!({"data":data,"eof":false}))
            .await;
        c.answer("attachment.read", json!({"data":"","eof":true}))
            .await;
    }
}

pub(super) async fn read_photos(h: &mut Harness, session: &str) {
    let frame = h.frame().await;
    assert_eq!(frame["params"]["sessionId"], session);
    let photo = &frame["params"]["update"];
    assert_eq!(photo["messageId"], "photo");
    let content = photo["content"].as_array().unwrap();
    assert_eq!(content.len(), 3);
    for item in content {
        assert_eq!(item["data"].as_str().unwrap().len(), PHOTO_BYTES);
    }
}

#[tokio::test]
async fn cancel_with_another_sessions_image() {
    const HISTORY: usize = 3 * 1024 * 1024;
    let (mut h, mut c) = open(false).await;
    h.request(4, "session/new", json!({"cwd":"/tmp"})).await;
    c.answer("session.create", json!({"sessionId":"other"}))
        .await;
    c.attach("main").await;
    assert_eq!(h.reply(4).await["result"]["sessionId"], "other");
    backlog(&mut h, &mut c, "session", HISTORY).await;

    for event in [three_photos(), terminal("photo", 10, "applied")] {
        c.frames
            .send(json!({"jsonrpc":"2.0","method":"session.event","params":{
                "sessionId":"other","branchId":"main","event":event
            }}))
            .unwrap();
    }
    load_photos(&mut c).await;
    live(&mut c, 24).await;
    h.prompt(6, "queued").await;
    h.cancel_request(3).await;
    let lookup = tokio::select! {
        call = c.call("session.input_lookup") => call,
        result = &mut h.finished => panic!("gateway exited: {result:?}"),
    };
    read_history(&mut h, "session", HISTORY).await;
    let placeholder = h.frame().await;
    assert_eq!(placeholder["params"]["sessionId"], "other");
    assert_eq!(
        placeholder["params"]["update"]["content"][0]["text"],
        "[Loading image…]"
    );
    let reply = h.frame().await;
    assert_eq!(reply["id"], 3);
    assert_eq!(reply["error"]["code"], -32800);
    read_live(&mut h, 24).await;
    read_photos(&mut h, "other").await;
    finish(h, c, Some(lookup)).await;
}

enum Exit {
    Cancel,
    Fail,
    Close,
    Disconnect,
}

async fn interrupted(exit: Exit) {
    let (mut h, mut c) = open(false).await;
    let next = backlog(&mut h, &mut c, "session", HISTORY_BYTES).await;
    live(&mut c, 20).await;
    let mut lookup = None;
    let code = match exit {
        Exit::Cancel => {
            h.prompt(6, "queued").await;
            h.request(4, "session/new", json!({"cwd":"/tmp"})).await;
            let create = c.call("session.create").await;
            h.cancel_request(3).await;
            lookup = Some(c.call("session.input_lookup").await);
            c.ok(&create, json!({"sessionId":"other"}));
            c.attach("main").await;
            -32800
        }
        Exit::Fail => {
            h.prompt(6, "queued").await;
            c.reject(&next, "storage_failed");
            lookup = Some(c.call("session.input_lookup").await);
            -32001
        }
        Exit::Close => {
            c.frames
                .send(json!({
                    "jsonrpc":"2.0","method":"session.closed","params":{"sessionId":"session"}
                }))
                .unwrap();
            -32002
        }
        Exit::Disconnect => {
            c.frames.send(json!("fixture")).unwrap();
            assert_eq!(c.next_method().await, "reconnected");
            c.call("session.attach").await;
            -32001
        }
    };
    read_history(&mut h, "session", HISTORY_BYTES).await;
    let reply = h.frame().await;
    assert_eq!(reply["id"], 3);
    let error = &reply["error"];
    assert_eq!(error["code"], code, "{error}");
    match exit {
        Exit::Fail => assert_eq!(error["data"]["nativeAppError"], "storage_failed"),
        Exit::Disconnect => assert_eq!(error["data"]["code"], "daemon_unavailable"),
        _ => {}
    }
    read_live(&mut h, 20).await;
    if matches!(exit, Exit::Cancel) {
        let reply = h.frame().await;
        assert_eq!(reply["id"], 4);
        assert_eq!(reply["result"]["sessionId"], "other");
    }
    finish(h, c, lookup).await;
}

async fn finish(mut h: Harness, mut c: Controls, lookup: Option<Value>) {
    if let Some(lookup) = lookup {
        c.reject(&lookup, "lookup_failed");
        let reply = h.frame().await;
        assert_eq!(reply["id"], 6);
        assert_eq!(reply["error"]["data"]["nativeAppError"], "lookup_failed");
    }
    h.request(5, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    let reply = h.frame().await;
    assert_eq!(reply["id"], 5);
    assert!(reply["result"].is_object());
    h.finish().await;
}

#[tokio::test]
async fn cancel() {
    interrupted(Exit::Cancel).await;
}

#[tokio::test]
async fn failed_read() {
    interrupted(Exit::Fail).await;
}

#[tokio::test]
async fn closed_session() {
    interrupted(Exit::Close).await;
}

#[tokio::test]
async fn lost_server() {
    interrupted(Exit::Disconnect).await;
}

#[tokio::test]
async fn another_session_during_replay() {
    let (mut h, mut c) = open(false).await;
    let next = backlog(&mut h, &mut c, "archive", HISTORY_BYTES).await;
    live(&mut c, 20).await;
    h.request(4, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    read_history(&mut h, "archive", HISTORY_BYTES).await;
    read_live(&mut h, 20).await;
    assert!(h.answer(4).await["result"].is_object());
    c.ok(&next, page(8, json!([])));
    c.directory("main").await;
    update(&mut h, "replay_complete").await;
    assert!(h.answer(3).await["result"].is_object());
    h.finish().await;
}

#[tokio::test]
async fn unread_replay_hits_the_frame_write_timeout() {
    let (mut h, mut c) = open(false).await;
    backlog(&mut h, &mut c, "session", HISTORY_BYTES).await;
    blocked_writer(&mut h).await;
    tokio::time::pause();
    let error = timeout_at(h.deadline, &mut h.finished)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(
        error.to_string().contains("did not flush a frame"),
        "{error}"
    );
    h.dispose().await;
    h.root.shutdown().await.unwrap();
    h.server.await.unwrap();
}
