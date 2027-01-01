use super::*;

async fn running(parent: &str) -> (Harness, Controls) {
    let (mut h, mut c) = initialized_with(Daemon::ChildHistory).await;
    h.request(2, "session/new", json!({"cwd":"/tmp"})).await;
    c.answer("session.create", json!({"sessionId":"session"}))
        .await;
    c.attach("main").await;
    assert_eq!(h.reply(2).await["result"]["sessionId"], "session");
    start_running_member(&mut h, &c).await;
    let lookup = c.call("session.catalog").await;
    assert_eq!(lookup["params"]["sessionIds"], json!(["m"]));
    assert_eq!(lookup["params"]["archived"], "include");
    assert_eq!(lookup["params"]["withInternal"], true);
    c.ok(
        &lookup,
        json!({"sessions":[{
            "sessionId":"m","origin":"internal","parentSessionId":parent,"attachedClients":0
        }]}),
    );
    (h, c)
}

async fn head(c: &mut Controls, through: u64, events: Value) {
    let call = c.call("session.history.static").await;
    assert_eq!(call["params"]["sessionId"], "m");
    assert!(call["params"].get("after").is_none());
    let mut result = page(through, events);
    result["chain"] = json!([{"branchId":"main","through":through}]);
    result["cwd"] = json!("/member");
    c.ok(&call, result);
}

#[tokio::test]
async fn member_tail_arrives_before_idle_even_across_immediate_reuse() {
    let (mut h, mut c) = running("session").await;
    let child = child_session_id("m");
    head(
        &mut c,
        3,
        json!([
            turn("t", 1, None),
            delta(2, "thinking", "why"),
            delta(3, "text", "A")
        ]),
    )
    .await;
    assert_eq!(
        session_update(&mut h, "session", "subagent_update").await["cwd"],
        "/member"
    );
    assert_eq!(
        session_update(&mut h, &child, "agent_thought").await["content"][0]["text"],
        "why"
    );
    assert_eq!(
        session_update(&mut h, &child, "agent_message").await["content"][0]["text"],
        "A"
    );
    c.event(
        "main",
        collab_result(11, "r", "m", json!({"status":"completed"})),
    );
    assert_eq!(
        session_update(&mut h, "session", "state_update").await["background"],
        json!([])
    );
    head(&mut c, 3, json!([])).await;
    c.event("main", collab_request("next", 12, None));
    c.event("main", collab_delivered_ok(13, "next", "m"));
    assert_eq!(
        session_update(&mut h, &child, "state_update").await["state"],
        "running"
    );
    assert_eq!(
        session_update(&mut h, "session", "subagent_update").await["state"]["state"],
        "running"
    );
    session_update(&mut h, "session", "state_update").await;
    head(&mut c, 3, json!([])).await;
    c.event(
        "main",
        collab_result(14, "next", "m", json!({"status":"completed"})),
    );
    session_update(&mut h, "session", "state_update").await;
    head(&mut c, 5, json!([])).await;
    let tail = c.call("session.history.static").await;
    assert_eq!(tail["params"]["after"], 3);
    assert_eq!(tail["params"]["through"], 5);
    c.ok(
        &tail,
        page(
            5,
            json!([delta(4, "text", "B"), turn("t", 5, Some("done"))]),
        ),
    );
    assert_eq!(
        session_update(&mut h, &child, "agent_message_chunk").await["content"]["text"],
        "B"
    );
    assert_eq!(
        session_update(&mut h, &child, "state_update").await["state"],
        "idle"
    );
    assert_eq!(
        session_update(&mut h, "session", "subagent_update").await["state"]["state"],
        "idle"
    );
    h.finish().await;
}

#[tokio::test]
async fn inherited_member_does_not_read_the_source_teams_history() {
    let (mut h, mut c) = running("source").await;
    c.event(
        "main",
        collab_result(11, "r", "m", json!({"status":"completed"})),
    );
    let mut idle = 0;
    for _ in 0..3 {
        let frame = h.frame().await;
        let update = &frame["params"]["update"];
        match update["sessionUpdate"].as_str() {
            Some("state_update") if frame["params"]["sessionId"] == child_session_id("m") => {
                assert_eq!(update["state"], "idle");
                idle += 1;
            }
            Some("state_update") => assert_eq!(update["background"], json!([])),
            Some("subagent_update") => {
                assert_eq!(update["state"]["state"], "idle");
                idle += 1;
            }
            _ => panic!("{frame}"),
        }
    }
    assert_eq!(idle, 2);
    assert!(c.native.try_recv().is_err());
    h.finish().await;
}

fn mail(seq: u64, mode: &str, sender: &str, text: &str) -> Value {
    let mut event = message(&format!("mail-{seq}"), seq);
    let raw = format!(
        "<dim-agent-message agent=\"leader\" session=\"{sender}\">\
         \nAgent Leader, sender:\n{text}\n</dim-agent-message>"
    );
    event["data"] = json!({"mode":mode,"blocks":[{"type":"raw","text":raw}]});
    event
}

fn read_tool(result: &str) -> [Value; 2] {
    [
        json!({"id":"call","sequence":7,"create_at":1,"type":"step","name":"tool-call",
            "data":{"turn_id":"t","request_id":"r",
                    "calls":[{"id":"c","name":"read","input":{"path":"a.rs"}}]}}),
        json!({"id":"result","sequence":8,"create_at":1,"type":"step","name":"tool-result",
            "data":{"turn_id":"t","request_id":"r",
                    "results":[{"call_id":"c","result":{"content":result}}]}}),
    ]
}

#[tokio::test]
async fn member_mail_direct_input_and_tool_results_keep_their_order() {
    let (mut h, mut c) = running("session").await;
    let child = child_session_id("m");
    let [call, result] = read_tool("done");
    head(
        &mut c,
        8,
        json!([
            mail(1, "queue", "session", "task &amp; &lt;detail&gt;"),
            mail(2, "append", "peer", "peer message"),
            image("picture", 3),
            terminal("picture", 4, "applied"),
            terminal("mail-2", 5, "applied"),
            turn("t", 6, None),
            call,
            result
        ]),
    )
    .await;
    session_update(&mut h, "session", "subagent_update").await;
    let task = session_update(&mut h, &child, "session_message").await;
    assert_eq!(task["senderSessionId"], "session");
    assert_eq!(task["recipientSessionId"], child);
    assert_eq!(task["messageId"], "mail-1");
    assert_eq!(task["content"][0]["text"], "task & <detail>");
    let user = session_update(&mut h, &child, "user_message").await;
    assert!(
        user["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Image omitted")
    );
    let peer = session_update(&mut h, &child, "session_message").await;
    assert!(peer.get("senderSessionId").is_none());
    assert_eq!(peer["content"][0]["text"], "peer message");
    let tool = session_update(&mut h, &child, "tool_call_update").await;
    assert_eq!(tool["status"], "completed");
    assert_eq!(tool["name"], "read");
    assert!(tool.to_string().contains("done"));
    h.finish().await;
}

#[tokio::test]
async fn oversized_member_frames_keep_message_and_tool_identity() {
    let (mut h, mut c) = running("session").await;
    let child = child_session_id("m");
    let long = "葉\"".repeat(300_000);
    let [mut call, result] = read_tool(&long);
    call["data"]["calls"][0]["input"]["data"] = json!(long);
    head(
        &mut c,
        8,
        json!([turn("t", 1, None), delta(2, "text", &long), call, result]),
    )
    .await;
    session_update(&mut h, "session", "subagent_update").await;
    for kind in ["agent_message", "tool_call_update"] {
        let frame = h.frame().await;
        assert!(frame.to_string().len() <= 1024 * 1024);
        assert_eq!(frame["params"]["sessionId"], child);
        let update = &frame["params"]["update"];
        assert_eq!(update["sessionUpdate"], kind);
        assert!(update.to_string().contains("Content omitted"), "{kind}");
        if kind == "agent_message" {
            assert_eq!(update["messageId"], "r");
            assert!(
                update["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .starts_with("葉\"")
            );
        } else {
            assert_eq!(update["status"], "completed");
            assert_eq!(update["toolCallId"], json!(["main", "r", "c"]).to_string());
        }
    }
    h.finish().await;
}

#[tokio::test]
async fn member_branch_change_extends_the_prefix_or_stops_with_a_warning() {
    let (mut h, mut c) = running("session").await;
    let child = child_session_id("m");
    head(
        &mut c,
        2,
        json!([turn("t", 1, None), delta(2, "text", "A")]),
    )
    .await;
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, &child, "agent_message").await;
    c.event(
        "main",
        collab_result(11, "r", "m", json!({"status":"completed"})),
    );
    session_update(&mut h, "session", "state_update").await;
    let mut path = page(4, json!([]));
    path["cwd"] = json!("/member");
    path["chain"] = json!([{"branchId":"main","through":4},{"branchId":"leaf","through":2}]);
    c.answer("session.history.static", path).await;
    let inherited = c.call("session.history.static").await;
    assert_eq!(inherited["params"]["branchId"], "main");
    assert_eq!(inherited["params"]["after"], 2);
    c.ok(
        &inherited,
        page(
            4,
            json!([delta(3, "text", "B"), turn("t", 4, Some("done"))]),
        ),
    );
    assert_eq!(
        session_update(&mut h, &child, "agent_message_chunk").await["content"]["text"],
        "B"
    );
    let leaf = c.call("session.history.static").await;
    assert_eq!(leaf["params"]["branchId"], "leaf");
    assert_eq!(leaf["params"]["after"], 0);
    c.ok(
        &leaf,
        page(
            2,
            json!([message("direct", 1), terminal("direct", 2, "applied")]),
        ),
    );
    assert_eq!(
        session_update(&mut h, &child, "user_message").await["messageId"],
        "direct"
    );
    session_update(&mut h, &child, "state_update").await;
    session_update(&mut h, "session", "subagent_update").await;
    c.event("main", collab_request("next", 12, None));
    c.event("main", collab_delivered_ok(13, "next", "m"));
    session_update(&mut h, &child, "state_update").await;
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, "session", "state_update").await;
    head(&mut c, 5, json!([])).await;
    assert!(
        session_update(&mut h, &child, "notice")
            .await
            .to_string()
            .contains("Reopen")
    );
    h.finish().await;
}
