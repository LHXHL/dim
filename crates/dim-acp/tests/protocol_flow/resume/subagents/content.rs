use super::*;

async fn attached_parent() -> (Harness, Controls) {
    let (mut h, mut c) = initialized_with(Daemon::ChildHistory).await;
    h.request(2, "session/new", json!({"cwd":"/tmp"})).await;
    c.answer("session.create", json!({"sessionId":"session"}))
        .await;
    c.attach("main").await;
    assert_eq!(h.reply(2).await["result"]["sessionId"], "session");
    (h, c)
}

async fn running(parent: &str) -> (Harness, Controls) {
    let (mut h, mut c) = attached_parent().await;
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

fn member_page(through: u64, events: Value) -> Value {
    let mut result = page(through, events);
    result["chain"] = json!([{"branchId":"main","through":through}]);
    result["cwd"] = json!("/member");
    result
}

fn conversation(from: u64, end: u64) -> Vec<Value> {
    let mut events = vec![];
    if from == 0 {
        events.push(turn("t", 6, None));
        events.extend(read_tool("done"));
    }
    for i in from..end {
        let id = format!("body{i}");
        let mut user = message(&id, 9 + 2 * i);
        user["data"]["user"]["content"][0]["text"] = json!("f".repeat(768 * 1024 - 1024));
        events.extend([user, terminal(&id, 10 + 2 * i, "applied")]);
    }
    if end == 20 {
        events.extend([delta(49, "text", "A"), delta(50, "text", "B")]);
    }
    events
}

fn fold_reply(text: &mut String, u: &Value) {
    match u["sessionUpdate"].as_str() {
        Some("agent_message") => {
            text.clear();
            for b in u["content"].as_array().unwrap() {
                text.push_str(b["text"].as_str().unwrap());
            }
        }
        Some("agent_message_chunk") => text.push_str(u["content"]["text"].as_str().unwrap()),
        _ => panic!("unexpected reply"),
    }
}

async fn pressure(n: u64) {
    let (mut h, mut c) = running("session").await;
    let child = child_session_id("m");
    let mut text = String::new();
    head(&mut c, 50, json!(conversation(0, 20))).await;
    session_update(&mut h, "session", "subagent_update").await;
    assert_eq!(
        session_update(&mut h, &child, "tool_call_update").await["status"],
        "completed"
    );
    for i in 0..20 {
        let u = session_update(&mut h, &child, "user_message").await;
        assert_eq!(u["messageId"], format!("body{i}"));
    }
    fold_reply(
        &mut text,
        &session_update(&mut h, &child, "agent_message").await,
    );
    assert_eq!(text, "AB");
    let first = begin(&mut h, &mut c, 3).await;
    c.ok(
        &first,
        page(
            10,
            json!([
                collab_request("r", 9, None),
                collab_delivered_ok(10, "r", "m")
            ]),
        ),
    );
    c.directory("main").await;
    let mut history = member_page(50, json!(conversation(0, 1)));
    history["done"] = json!(false);
    history["nextAfter"] = json!(10);
    c.answer("session.history.static", history).await;
    let next = c.call("session.history.static").await;
    assert_eq!(next["params"]["after"], 10);
    if n == 99 {
        tokio::time::pause();
    }
    if matches!(n, 10 | 16) {
        c.event("main", turn("t", 11, None));
        for seq in 12..12 + n {
            c.event(
                "main",
                delta(
                    seq,
                    "text",
                    &"p".repeat(512 * 1024 - if n == 16 { 1024 } else { 0 }),
                ),
            );
        }
    }
    c.ok(&next, page(50, json!(conversation(1, 20))));
    let cancel = matches!(n, 10 | 16);
    if cancel {
        h.request(4, "session/list", json!({})).await;
        c.answer("session.list", json!([])).await;
        h.cancel_request(3).await;
    }
    let serve = async {
        head(&mut c, 51, json!([])).await;
        let tail = c.call("session.history.static").await;
        assert_eq!(tail["params"]["after"], 50);
        c.ok(&tail, page(51, json!([delta(51, "text", "C")])));
    };
    let read = async {
        let (mut parent, mut tool, mut count, mut marker, mut notice, mut reply) =
            (0, 0, 0, false, false, false);
        while text != "ABC" {
            let frame = h.frame().await;
            if frame["id"] == 3 {
                if cancel {
                    assert_eq!(frame["error"]["code"], -32800);
                } else {
                    assert!(frame["result"].is_object(), "{frame}");
                }
                assert_eq!(marker, !cancel);
                reply = true;
                continue;
            }
            let u = &frame["params"]["update"];
            if frame["params"]["sessionId"] != child {
                if u["sessionUpdate"] == "agent_message_chunk" {
                    parent += 1;
                    assert_eq!(
                        u["content"]["text"].as_str().unwrap().len(),
                        512 * 1024 - if n == 16 { 1024 } else { 0 }
                    );
                }
                continue;
            }
            match u["sessionUpdate"].as_str().unwrap() {
                "agent_message" | "agent_message_chunk" => {
                    fold_reply(&mut text, u);
                    assert_eq!(text, if reply { "ABC" } else { "AB" });
                }
                "user_message" => {
                    assert!(!marker && !reply);
                    assert_eq!(u["messageId"], format!("body{count}"));
                    count += 1;
                    if n == 99 {
                        tokio::time::advance(Duration::from_secs(4)).await;
                    }
                }
                "tool_call_update" => {
                    assert_eq!(u["status"], "completed");
                    tool += 1;
                }
                "notice" => {
                    assert!(reply && !notice);
                    notice = true;
                }
                "replay_complete" => {
                    assert!(!marker && !reply);
                    marker = true;
                }
                _ => {}
            }
        }
        assert!(reply);
        assert_eq!(tool, 1);
        assert_eq!(notice, n == 99);
        if cancel {
            assert_eq!(parent, n);
            assert_eq!(count, 1);
        } else if n == 99 {
            assert!((1..20).contains(&count));
        } else {
            assert_eq!(count, 20);
        }
    };
    tokio::join!(serve, read);
    if n == 99 {
        tokio::time::resume();
    }
    h.finish().await;
}

#[tokio::test]
async fn child_replay_cancellation_preserves_held_parent_output() {
    pressure(10).await;
    pressure(16).await;
}

#[tokio::test]
async fn child_replay_drains_before_the_marker_or_warns_after_the_deadline() {
    pressure(0).await;
    pressure(99).await;
}

fn ownership(id: &str) -> Value {
    json!({"sessions":[{
        "sessionId":id, "origin":"internal", "parentSessionId":"session", "attachedClients":0
    }]})
}

#[tokio::test]
async fn reconnect_rechecks_ownership_and_resumes_after_the_accepted_prefix() {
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
    c.event("main", collab_request("also", 11, None));
    c.event("main", collab_delivered_ok(12, "also", "m"));
    let before = c.call("session.history.static").await;
    assert_eq!(before["params"]["limit"], 1);
    c.frames.send(json!("restarted")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    c.answer("session.attach", json!({"sequence":12})).await;
    c.directory("main").await;
    let catch_up = c.call("session.history").await;
    assert_eq!(catch_up["params"]["after"], 12);
    c.ok(&catch_up, page(12, json!([])));
    c.answer("session.catalog", ownership("m")).await;
    head(&mut c, 3, json!([])).await;
    let read = c.call("session.history.static").await;
    assert_eq!(read["params"]["after"], 2);
    c.ok(&read, page(3, json!([delta(3, "text", "B")])));
    let mut text = String::from("A");
    loop {
        let f = h.frame().await;
        let u = &f["params"]["update"];
        assert_ne!(u["sessionUpdate"], "notice");
        if f["params"]["sessionId"] == child && u["sessionUpdate"] != "state_update" {
            fold_reply(&mut text, u);
            assert_eq!(text, "AB");
            break;
        }
    }
    h.finish().await;
}

#[tokio::test]
async fn cold_resume_skips_old_member_history_without_a_replay_marker() {
    cold_resume(true).await;
}

#[tokio::test]
async fn cold_resume_fixes_the_member_cut_before_replying() {
    cold_resume(false).await;
}

async fn cold_start() -> (Harness, Controls, Value) {
    let (mut h, mut c) = initialized_with(Daemon::ChildPending).await;
    h.request(
        2,
        "session/resume",
        json!({"sessionId":"session","cwd":"/tmp"}),
    )
    .await;
    c.answer("session.attach", json!({"sequence":10})).await;
    c.directory("main").await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":10,"turn":null}),
    )
    .await;
    c.answer("session.history", page(10, json!([]))).await;
    c.answer(
        "session.collaboration.pending",
        json!({
            "branchId":"main","through":10,"requests":[pending_delegation("r",9,None,Some("m"))]
        }),
    )
    .await;
    c.answer("session.catalog", ownership("m")).await;
    let initial = c.call("session.history.static").await;
    assert_eq!(initial["params"]["limit"], 1);
    (h, c, initial)
}

async fn cold_resume(stall: bool) {
    let (mut h, mut c, initial) = cold_start().await;
    let child = child_session_id("m");
    let old = member_page(
        2,
        json!([mail(1, "queue", "session", "old"), delta(2, "text", "past")]),
    );
    if !stall {
        c.ok(&initial, old.clone());
    } else {
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(3)).await;
    }
    c.directory("main").await;
    for f in resume_updates(&mut h, 2).await {
        if f["sessionId"] == child {
            assert_eq!(f["update"]["sessionUpdate"], "state_update");
        }
    }
    if stall {
        tokio::time::resume();
        c.ok(&initial, old.clone());
        let retry = c.call("session.history.static").await;
        assert!(retry["params"].get("limit").is_none());
        c.ok(&retry, old);
    }
    session_update(&mut h, "session", "subagent_update").await;
    if stall {
        c.event(
            "main",
            collab_result(11, "r", "m", json!({"status":"completed"})),
        );
        session_update(&mut h, "session", "state_update").await;
    }
    let poll = c.call("session.history.static").await;
    assert_eq!(poll["params"]["limit"], 1);
    c.ok(&poll, member_page(3, json!([])));
    let tail = c.call("session.history.static").await;
    assert_eq!(tail["params"]["after"], 2);
    c.ok(&tail, page(3, json!([mail(3, "queue", "session", "new")])));
    assert_eq!(
        session_update(&mut h, &child, "session_message").await["content"][0]["text"],
        "new"
    );
    if !stall {
        c.event(
            "main",
            collab_result(11, "r", "m", json!({"status":"completed"})),
        );
        session_update(&mut h, "session", "state_update").await;
        head(&mut c, 3, json!([])).await;
    }
    assert_eq!(
        session_update(&mut h, &child, "state_update").await["state"],
        "idle"
    );
    h.finish().await;
}

#[tokio::test]
async fn all_active_members_get_pages_and_no_local_capacity_warning() {
    let (mut h, mut c) = running("session").await;
    let mut waiting = vec![c.call("session.history.static").await];
    for i in 1..7 {
        let key = format!("peer-{i}");
        c.event("main", collab_request(&key, 9 + 2 * i, None));
        c.event("main", collab_delivered_ok(10 + 2 * i, &key, &key));
        if i < 4 {
            c.answer("session.catalog", ownership(&key)).await;
            waiting.push(c.call("session.history.static").await);
        }
    }
    h.request(4, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    let mut expected = std::collections::HashSet::new();
    for _ in 0..7 {
        let call = if let Some(call) = waiting.pop() {
            call
        } else {
            loop {
                let call = timeout_at(c.deadline, c.native.recv())
                    .await
                    .unwrap()
                    .unwrap();
                if call["method"] == "session.history.static" {
                    break call;
                }
                assert_eq!(call["method"], "session.catalog");
                c.ok(
                    &call,
                    ownership(call["params"]["sessionIds"][0].as_str().unwrap()),
                );
            }
        };
        let member = call["params"]["sessionId"].as_str().unwrap();
        assert!(expected.insert(child_session_id(member)));
        c.ok(
            &call,
            member_page(1, json!([mail(1, "queue", "session", member)])),
        );
    }
    while !expected.is_empty() {
        let f = h.frame().await;
        let u = &f["params"]["update"];
        assert_ne!(u["sessionUpdate"], "notice");
        if u["sessionUpdate"] == "session_message" {
            let child = child_session_id(u["content"][0]["text"].as_str().unwrap());
            assert_eq!(f["params"]["sessionId"], child);
            assert!(expected.remove(&child));
        }
    }
    h.finish().await;
}

#[derive(Default, Debug, PartialEq, Clone)]
struct Transcript(Vec<(String, String)>);

impl Transcript {
    fn apply(&mut self, u: &Value) {
        let kind = u["sessionUpdate"].as_str().unwrap();
        let key = if kind == "tool_call_update" {
            u["toolCallId"].as_str().unwrap()
        } else {
            u["messageId"].as_str().unwrap()
        };
        let i = self
            .0
            .iter()
            .position(|(id, _)| id == key)
            .unwrap_or_else(|| {
                self.0.push((key.to_owned(), String::new()));
                self.0.len() - 1
            });
        let body = &mut self.0[i].1;
        if kind == "tool_call_update" {
            assert!(
                !matches!(body.as_str(), "completed" | "cancelled"),
                "a terminal tool was sent twice"
            );
            *body = u["status"].as_str().unwrap().to_owned();
        } else if kind.ends_with("_chunk") {
            body.push_str(u["content"]["text"].as_str().unwrap());
        } else if let Some(blocks) = u["content"].as_array() {
            *body = blocks.iter().map(|b| b["text"].as_str().unwrap()).collect();
        }
    }
}

struct BranchCase {
    root: Vec<Value>,
    leaf: Vec<Value>,
    expected: Transcript,
    branch: String,
}

impl BranchCase {
    fn generate(seed: u64, thought: bool, withdrawn: bool) -> Self {
        let branch = format!("choice-{seed}");
        let mut expected = Transcript(vec![
            ("mail-1".into(), format!("A <{seed}>")),
            ("mail-2".into(), "B".into()),
        ]);
        let root = vec![
            mail(1, "queue", "session", &format!("A &lt;{seed}&gt;")),
            mail(2, "queue", "session", "B"),
            mail(3, "queue", "session", "excluded"),
        ];
        let [mut call, result] = read_tool("done");
        let cancelled = seed & 32 != 0;
        if cancelled {
            call["data"]["calls"].as_array_mut().unwrap().extend([
                json!({"id":"d","name":"read","input":{"path":"d.rs"}}),
                json!({"id":"e","name":"read","input":{"path":"e.rs"}}),
            ]);
        }
        let mut direct = message("direct", 1);
        direct["data"]["user"]["content"] = json!([
            {"type":"text","text":"direct"},
            {"type":"text","text":seed.to_string()}
        ]);
        let mut leaf = vec![
            direct,
            terminal("direct", 2, "applied"),
            mail(3, "steer", "peer", "peer"),
            terminal("mail-3", 4, if withdrawn { "deleted" } else { "applied" }),
            mail(5, "queue", "session", "C"),
            turn("t", 6, None),
            call,
            result,
        ];
        expected.0.push(("direct".into(), format!("direct{seed}")));
        if !withdrawn {
            expected.0.push(("mail-3".into(), "peer".into()));
        }
        expected.0.push(("mail-5".into(), "C".into()));
        expected
            .0
            .push((json!([branch, "r", "c"]).to_string(), "completed".into()));
        if cancelled {
            for id in ["d", "e"] {
                expected
                    .0
                    .push((json!([branch, "r", id]).to_string(), "cancelled".into()));
            }
        }
        if thought {
            leaf.extend([delta(9, "thinking", "think"), delta(10, "thinking", "ing")]);
            expected.0.push(("thought:r".into(), "thinking".into()));
        }
        let suffix = seed.to_string();
        leaf.extend([
            delta(11, "text", "reply-"),
            delta(12, "text", &suffix),
            turn("t", 13, Some(if cancelled { "cancelled" } else { "done" })),
            mail(14, "append", "peer", "unapplied"),
            mail(15, "queue", "session", "end"),
        ]);
        expected.0.extend([
            ("r".into(), format!("reply-{suffix}")),
            ("mail-15".into(), "end".into()),
        ]);
        Self {
            root,
            leaf,
            expected,
            branch,
        }
    }
    async fn serve(&self, c: &mut Controls, width: u64) {
        let mut first = member_page(2, json!(&self.root[..2]));
        first["chain"] =
            json!([{"branchId":"main","through":2},{"branchId":self.branch,"through":15}]);
        c.answer("session.history.static", first).await;
        let mut after = 0;
        while after < 15 {
            let request = c.call("session.history.static").await;
            assert_eq!(request["params"]["branchId"], self.branch);
            assert_eq!(request["params"]["through"], 15);
            assert_eq!(request["params"]["after"], after);
            let next = (after + width).min(15);
            let events: Vec<_> = self
                .leaf
                .iter()
                .filter(|e| (after + 1..=next).contains(&e["sequence"].as_u64().unwrap()))
                .collect();
            let mut part = page(15, json!(events));
            part["done"] = json!(next == 15);
            part["nextAfter"] = json!(next);
            c.ok(&request, part);
            after = next;
        }
    }
}

#[tokio::test]
async fn seeded_member_transcripts_agree_across_live_and_replay_page_boundaries() {
    let mut seed = 0x5eeda1u64;
    let mut counts = [0usize; 10];
    for _ in 0..18 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let thought = seed & 8 != 0;
        let withdrawn = seed & 16 != 0;
        let width = 1 + (seed >> 20) % 5;
        counts[usize::from(thought)] += 1;
        counts[2 + usize::from(withdrawn)] += 1;
        counts[4 + usize::from(width == 1)] += 1;
        counts[6 + usize::from(seed & 32 != 0)] += 1;
        let fixture = BranchCase::generate(seed, thought, withdrawn);
        let (mut h, mut c) = running("session").await;
        let child = child_session_id("m");
        let mut live = Transcript::default();
        if seed & 1 != 0 {
            head(&mut c, 2, json!(&fixture.root[..2])).await;
            session_update(&mut h, "session", "subagent_update").await;
            for _ in 0..2 {
                live.apply(&session_update(&mut h, &child, "session_message").await);
            }
            boundaries::replay_one(&mut h, &mut c, 4).await;
            let start = boundaries::prefix(member_page(2, json!(&fixture.root[..1])), 1);
            c.answer("session.history.static", start).await;
            let stalled = c.call("session.history.static").await;
            loop {
                let f = h.frame().await;
                if f["params"]["sessionId"] == child {
                    let update = &f["params"]["update"];
                    assert_eq!(update["messageId"], "mail-1");
                    live.apply(update);
                    break;
                }
            }
            h.cancel_request(4).await;
            assert_eq!(h.frame().await["error"]["code"], -32800);
            c.ok(&stalled, page(2, json!(&fixture.root[1..2])));
            counts[8] += 1;
        }
        fixture.serve(&mut c, width).await;
        counts[9] += 1;
        if seed & 1 == 0 {
            session_update(&mut h, "session", "subagent_update").await;
        }
        loop {
            let f = h.frame().await;
            assert_eq!(f["params"]["sessionId"], child);
            let u = &f["params"]["update"];
            live.apply(u);
            if u["messageId"] == "mail-15" {
                break;
            }
        }
        assert_eq!(live, fixture.expected, "seed {seed}");
        let first = begin(&mut h, &mut c, 3).await;
        c.ok(
            &first,
            page(
                10,
                json!([
                    collab_request("r", 9, None),
                    collab_delivered_ok(10, "r", "m")
                ]),
            ),
        );
        c.directory("main").await;
        fixture.serve(&mut c, 6 - width).await;
        let frames = resume_updates(&mut h, 3).await;
        let mut blank = Transcript::default();
        let mut marked = false;
        let mut announced = false;
        for frame in frames {
            let u = &frame["update"];
            if frame["sessionId"] != child {
                if u["sessionUpdate"] == "subagent_update" {
                    announced = true;
                }
                if u["sessionUpdate"] == "replay_complete" {
                    assert!(marked);
                }
                continue;
            }
            assert!(announced);
            match u["sessionUpdate"].as_str().unwrap() {
                "replay_complete" => {
                    assert!(!marked);
                    marked = true;
                }
                "state_update" => assert!(marked),
                kind => {
                    assert!(!marked && !kind.ends_with("_chunk"));
                    if kind == "tool_call_update" {
                        assert!(matches!(
                            u["status"].as_str(),
                            Some("completed" | "cancelled")
                        ));
                        assert_eq!(u["name"], "read");
                    }
                    blank.apply(u);
                    if kind != "tool_call_update" {
                        live.apply(u);
                    }
                }
            }
        }
        assert!(marked);
        assert_eq!(blank, fixture.expected, "seed {seed}");
        assert_eq!(live, fixture.expected, "seed {seed}");
        h.finish().await;
    }
    eprintln!(
        "18 inherited paths with direct input and paired views. \
         No thoughts / thoughts, applied / deleted, wide / singleton pages, \
         completed / cancelled turns, cancelled replays, multi-page live reads {counts:?}"
    );
    assert!(counts.iter().all(|n| *n > 0));
}

async fn archivable_parent() -> (Harness, Controls) {
    let (mut h, mut c) = initialized_with(Daemon::Archive(ArchiveServer::ChildHistory)).await;
    resume_for_archive(&mut h, &mut c, 2).await;
    (h, c)
}

async fn archive_parent(
    h: &mut Harness,
    c: &mut Controls,
    request: &str,
    member: &str,
    sequence: u64,
) {
    h.request(3, "session/archive", json!({"sessionId":"session"}))
        .await;
    let clients = json!({"sessions":[{"sessionId":"session","attachedClients":1}]});
    c.answer("session.catalog", clients.clone()).await;
    c.directory("main").await;
    let through = sequence - 1;
    c.answer("session.loop.list", json!({"loops":[]})).await;
    c.answer(
        "session.input.pending",
        json!({"branchId":"main","through":through,"inputs":[]}),
    )
    .await;
    c.answer("session.stop", json!({})).await;
    c.answer("session.idle", json!({})).await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId":"main","through":through,
        "requests":[pending_delegation(request,9,None,Some(member))]}),
    )
    .await;
    let cancel = c.call("session.collaboration.cancel").await;
    assert_eq!(cancel["params"]["memberSessionId"], member);
    c.event(
        "main",
        collab_result(
            sequence,
            request,
            member,
            json!({"status":"cancelled","reason":"stopped"}),
        ),
    );
    c.ok(&cancel, json!({}));
    c.answer(
        "session.exec.pending",
        json!({"branchId":"main","through":through,"tasks":[]}),
    )
    .await;
    c.answer("session.idle", json!({})).await;
    assert_eq!(c.next_method().await, "session.detach");
    let write = c.call("session.archive").await;
    assert_eq!(write["params"], json!({"sessionId":"session"}));
    c.ok(&write, json!({"sessionId":"session","archivedAt":1}));
}

#[tokio::test]
async fn archive_cancels_the_member_without_repeating_content_or_publishing_a_late_tail() {
    let (mut h, mut c) = archivable_parent().await;
    start_running_member(&mut h, &c).await;
    c.answer("session.catalog", ownership("m")).await;
    head(
        &mut c,
        2,
        json!([turn("t", 1, None), delta(2, "text", "visible")]),
    )
    .await;
    session_update(&mut h, "session", "subagent_update").await;
    let child = child_session_id("m");
    assert_eq!(
        session_update(&mut h, &child, "agent_message").await["content"][0]["text"],
        "visible"
    );
    head(&mut c, 4, json!([])).await;
    let tail = c.call("session.history.static").await;
    assert_eq!(tail["params"]["after"], 2);
    archive_parent(&mut h, &mut c, "r", "m", 11).await;
    loop {
        let frame = h.frame().await;
        if frame["id"] == 3 {
            assert_eq!(frame["result"], json!({}), "{frame}");
            break;
        }
        assert_eq!(frame["params"]["sessionId"], "session", "{frame}");
        assert_eq!(
            frame["params"]["update"]["sessionUpdate"], "state_update",
            "{frame}"
        );
    }
    c.ok(
        &tail,
        page(
            4,
            json!([delta(3, "text", "late"), turn("t", 4, Some("cancelled"))]),
        ),
    );
    h.request(4, "session/list", json!({})).await;
    c.answer("session.summaries", json!([])).await;
    assert_eq!(h.frame().await["id"], 4);
    h.finish().await;
}

#[tokio::test]
async fn close_does_not_wait_for_a_member_page_or_publish_its_late_reply() {
    let (h, mut c) = running("session").await;
    let page = c.call("session.history.static").await;
    let late = member_page(1, json!([mail(1, "queue", "session", "late")]));
    close_with_pending_read(h, c, page, late).await;
}

#[tokio::test]
async fn close_does_not_wait_for_an_ownership_check_or_start_its_page() {
    let (mut h, mut c) = attached_parent().await;
    start_running_member(&mut h, &c).await;
    let lookup = c.call("session.catalog").await;
    close_with_pending_read(h, c, lookup, ownership("m")).await;
}

async fn close_with_pending_read(mut h: Harness, mut c: Controls, pending: Value, late: Value) {
    h.request(3, "session/close", json!({"sessionId":"session"}))
        .await;
    c.directory("main").await;
    for _ in 0..2 {
        c.answer(
            "session.catalog",
            json!({"sessions":[{"sessionId":"session","attachedClients":1}]}),
        )
        .await;
    }
    for method in ["session.stop", "session.idle", "session.idle"] {
        c.answer(method, json!({})).await;
    }
    assert_eq!(c.next_method().await, "session.detach");
    assert!(h.reply(3).await["result"].is_object());
    c.ok(&pending, late);
    h.request(4, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    assert_eq!(h.frame().await["id"], 4);
    h.finish().await;
}

#[tokio::test]
async fn live_frame_waiting_for_space_survives_a_cancelled_replay() {
    let (mut h, mut c) = running("session").await;
    let child = child_session_id("m");
    head(&mut c, 14, json!(conversation(0, 3))).await;
    session_update(&mut h, "session", "subagent_update").await;
    session_update(&mut h, &child, "tool_call_update").await;
    let first = begin(&mut h, &mut c, 3).await;
    h.cancel_request(3).await;
    let mut ids = Vec::new();
    let mut cancelled = false;
    while ids.len() < 3 || !cancelled {
        let f = h.frame().await;
        if f["id"] == 3 {
            assert_eq!(f["error"]["code"], -32800);
            cancelled = true;
            c.reject(&first, "session_busy");
            continue;
        }
        let u = &f["params"]["update"];
        assert_eq!(u["sessionUpdate"], "user_message");
        assert_eq!(u["messageId"], format!("body{}", ids.len()));
        ids.push(u["messageId"].clone());
        if ids.len() > 1 {
            assert!(cancelled);
        }
    }
    assert_eq!(ids, ["body0", "body1", "body2"]);
    h.finish().await;
}

#[tokio::test]
async fn progress_resets_the_member_retry_budget_but_persistent_errors_stop_once() {
    let (mut h, mut c) = running("session").await;
    let child = child_session_id("m");
    let mut initial = member_page(33, json!([]));
    initial["done"] = json!(false);
    initial["nextAfter"] = json!(1);
    c.answer("session.history.static", initial).await;
    session_update(&mut h, "session", "subagent_update").await;
    h.deadline += Duration::from_secs(180);
    c.deadline = h.deadline;
    tokio::time::pause();
    for i in 1..32 {
        let call = c.call("session.history.static").await;
        assert_eq!(call["params"]["after"], i);
        c.reject(&call, "session_busy");
        let call = c.call("session.history.static").await;
        assert_eq!(call["params"]["after"], i);
        let mut part = page(33, json!([mail(i + 1, "queue", "session", "next")]));
        part["nextAfter"] = json!(i + 1);
        part["done"] = json!(false);
        c.ok(&call, part);
        let u = session_update(&mut h, &child, "session_message").await;
        assert_eq!(u["messageId"], format!("mail-{}", i + 1));
    }
    for _ in 0..30 {
        let call = c.call("session.history.static").await;
        assert_eq!(call["params"]["after"], 32);
        c.reject(&call, "session_busy");
    }
    session_update(&mut h, &child, "notice").await;
    tokio::time::resume();
    c.event(
        "main",
        collab_result(11, "r", "m", json!({"status":"completed"})),
    );
    assert_eq!(
        session_update(&mut h, &child, "state_update").await["state"],
        "idle"
    );
    assert_eq!(
        session_update(&mut h, "session", "subagent_update").await["state"]["state"],
        "idle"
    );
    session_update(&mut h, "session", "state_update").await;
    h.finish().await;
}

#[tokio::test]
async fn failed_parent_after_member_marker_continues_the_new_reader() {
    let (mut h, mut c) = running("session").await;
    let child = child_session_id("m");
    head(
        &mut c,
        2,
        json!([turn("t", 1, None), delta(2, "text", "A")]),
    )
    .await;
    session_update(&mut h, "session", "subagent_update").await;
    let mut text = String::new();
    fold_reply(
        &mut text,
        &session_update(&mut h, &child, "agent_message").await,
    );
    let first = begin(&mut h, &mut c, 3).await;
    c.ok(
        &first,
        page(
            10,
            json!([
                collab_request("r", 9, None),
                collab_delivered_ok(10, "r", "m")
            ]),
        ),
    );
    let verify = c.call("session.branches").await;
    let busy = c.call("session.history.static").await;
    c.reject(&busy, "connection_busy");
    head(
        &mut c,
        3,
        json!([
            turn("t", 1, None),
            delta(2, "text", "A"),
            delta(3, "text", "B")
        ]),
    )
    .await;
    let mut marked = false;
    loop {
        let f = h.frame().await;
        if f["id"] == 3 {
            assert!(marked && f["error"].is_object());
            break;
        }
        if f["params"]["sessionId"] == child {
            let u = &f["params"]["update"];
            assert!(!marked);
            if u["sessionUpdate"] == "replay_complete" {
                assert_eq!(text, "AB");
                marked = true;
                c.reject(&verify, "fixture_error");
            } else {
                fold_reply(&mut text, u);
            }
        }
    }
    head(&mut c, 4, json!([])).await;
    let tail = c.call("session.history.static").await;
    assert_eq!(tail["params"]["after"], 3);
    c.ok(&tail, page(4, json!([delta(4, "text", "C")])));
    fold_reply(
        &mut text,
        &session_update(&mut h, &child, "agent_message_chunk").await,
    );
    assert_eq!(text, "ABC");
    h.finish().await;
}

#[tokio::test]
async fn background_exit_follows_member_idle_and_does_not_delay_it() {
    let (mut h, mut c) = running("session").await;
    let child = child_session_id("m");
    head(&mut c, 2, json!([turn("turn", 1, None), exec_started(2)])).await;
    session_update(&mut h, "session", "subagent_update").await;
    let tool = session_update(&mut h, &child, "tool_call_update").await;
    c.event(
        "main",
        collab_result(11, "r", "m", json!({"status":"completed"})),
    );
    session_update(&mut h, "session", "state_update").await;
    head(&mut c, 3, json!([])).await;
    c.answer(
        "session.history.static",
        page(3, json!([turn("turn", 3, Some("done"))])),
    )
    .await;
    assert_eq!(
        session_update(&mut h, &child, "state_update").await["state"],
        "idle"
    );
    assert_eq!(
        session_update(&mut h, "session", "subagent_update").await["state"]["state"],
        "idle"
    );
    head(&mut c, 4, json!([])).await;
    let exit = json!({"id":"exit","sequence":4,"create_at":1,"type":"exec","name":"ended","data":{
        "task_id":"job","status":"completed","result":{"content":"exit"}}});
    c.answer("session.history.static", page(4, json!([exit])))
        .await;
    let end = session_update(&mut h, &child, "tool_call_update").await;
    assert_eq!(end["toolCallId"], tool["toolCallId"]);
    assert_eq!(end["status"], "completed");
    h.finish().await;
}

#[tokio::test]
async fn missing_turn_end_or_permanent_read_failure_releases_both_idle_updates() {
    for missing_end in [false, true] {
        let (mut h, mut c) = running("session").await;
        let child = child_session_id("m");
        head(
            &mut c,
            2,
            json!([turn("t", 1, None), delta(2, "text", "body")]),
        )
        .await;
        session_update(&mut h, "session", "subagent_update").await;
        session_update(&mut h, &child, "agent_message").await;
        c.event(
            "main",
            collab_result(11, "r", "m", json!({"status":"completed"})),
        );
        session_update(&mut h, "session", "state_update").await;
        if missing_end {
            tokio::time::pause();
            for _ in 0..30 {
                head(&mut c, 2, json!([])).await;
            }
        } else {
            let call = c.call("session.history.static").await;
            c.reject(&call, "history_too_large");
        }
        session_update(&mut h, &child, "notice").await;
        assert_eq!(
            session_update(&mut h, &child, "state_update").await["state"],
            "idle"
        );
        assert_eq!(
            session_update(&mut h, "session", "subagent_update").await["state"]["state"],
            "idle"
        );
        if missing_end {
            tokio::time::resume();
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn replay_preserves_announcements_and_keeps_unverified_cards_empty() {
    let (mut h, mut c) = initialized_with(Daemon::ChildHistory).await;
    let first = begin(&mut h, &mut c, 2).await;
    let members = ["z", "a", "remote", "missing"];
    let mut events = Vec::new();
    for (i, m) in members.iter().enumerate() {
        let seq = i as u64 * 2 + 1;
        events.extend([
            collab_request(m, seq, None),
            collab_delivered_ok(seq + 1, m, m),
        ]);
    }
    for (seq, id) in [(9, "remote"), (10, "missing")] {
        events.push(collab_result(seq, id, id, json!({"status":"completed"})));
    }
    c.ok(&first, page(10, json!(events)));
    c.directory("main").await;
    for m in members {
        let lookup = c.call("session.catalog").await;
        assert_eq!(lookup["params"]["sessionIds"], json!([m]));
        let mut result = ownership(m);
        match m {
            "remote" => result["sessions"][0]["origin"] = json!("external"),
            "missing" => result["sessions"] = json!([]),
            _ => {}
        }
        c.ok(&lookup, result);
    }
    for m in ["z", "a"] {
        let call = c.call("session.history.static").await;
        assert_eq!(call["params"]["sessionId"], m);
        c.ok(
            &call,
            member_page(1, json!([mail(1, "queue", "session", m)])),
        );
    }
    let mut announced = Vec::new();
    let mut marked = Vec::new();
    let mut bodies = Vec::new();
    let mut idle = Vec::new();
    for f in resume_updates(&mut h, 2).await {
        let u = &f["update"];
        let id = &f["sessionId"];
        if id == "session" {
            if u["sessionUpdate"] == "subagent_update"
                && u.get("state").is_none()
                && u.get("cwd").is_none()
            {
                announced.push(u["sessionId"].clone());
            }
            if u["sessionUpdate"] == "replay_complete" {
                assert_eq!(marked.len(), 4);
            }
        } else {
            assert!(announced.contains(id));
            match u["sessionUpdate"].as_str().unwrap() {
                "replay_complete" => marked.push(id.clone()),
                "session_message" => {
                    assert_eq!(u["messageId"], "mail-1");
                    assert_eq!(
                        id,
                        &child_session_id(u["content"][0]["text"].as_str().unwrap())
                    );
                    assert!(!marked.contains(id));
                    bodies.push(id.clone());
                }
                "state_update" => {
                    assert!(marked.contains(id));
                    if u["state"] == "idle" {
                        idle.push(id.clone());
                    }
                }
                _ => panic!("{f}"),
            }
        }
    }
    assert_eq!(announced, members.map(child_session_id));
    assert_eq!(marked.len(), announced.len());
    assert!(announced.iter().all(|id| marked.contains(id)));
    assert_eq!(bodies.len(), 2);
    assert!(announced[..2].iter().all(|id| bodies.contains(id)));
    assert_eq!(idle.len(), 2);
    assert!(announced[2..].iter().all(|id| idle.contains(id)));
    h.finish().await;
}

#[tokio::test]
async fn cancellation_before_a_child_marker_releases_held_delivery_and_result_states() {
    for delivered in [false, true] {
        let child = child_session_id("m");
        let (mut h, mut c) = if delivered {
            let (mut h, mut c) = running("session").await;
            head(&mut c, 1, json!([mail(1, "queue", "session", "task")])).await;
            session_update(&mut h, "session", "subagent_update").await;
            session_update(&mut h, &child, "session_message").await;
            (h, c)
        } else {
            let (mut h, mut c) = initialized_with(Daemon::ChildHistory).await;
            h.request(2, "session/new", json!({"cwd":"/tmp"})).await;
            c.answer("session.create", json!({"sessionId":"session"}))
                .await;
            c.attach("main").await;
            h.reply(2).await;
            c.event("main", collab_request("r", 9, None));
            (h, c)
        };
        let first = begin(&mut h, &mut c, 3).await;
        let mut parent = vec![
            collab_request("r", 9, None),
            collab_delivered_ok(10, "r", "m"),
        ];
        if delivered {
            parent.push(collab_result(11, "r", "m", json!({"status":"completed"})));
        }
        c.event("main", parent.last().unwrap().clone());
        c.ok(&first, page(if delivered { 11 } else { 10 }, json!(parent)));
        c.directory("main").await;
        if !delivered {
            c.answer("session.catalog", ownership("m")).await;
        }
        let mut prefix = member_page(2, json!([mail(1, "queue", "session", "task")]));
        prefix["done"] = json!(false);
        prefix["nextAfter"] = json!(1);
        c.answer("session.history.static", prefix).await;
        let stalled = c.call("session.history.static").await;
        assert_eq!(stalled["params"]["after"], 1);
        loop {
            let f = h.frame().await;
            let u = &f["params"]["update"];
            assert_ne!(u["sessionUpdate"], "replay_complete");
            if f["params"]["sessionId"] == child {
                assert_eq!(u["messageId"], "mail-1");
                break;
            }
        }
        h.cancel_request(3).await;
        let error = h.frame().await;
        assert_eq!(error["id"], 3);
        assert_eq!(error["error"]["code"], -32800);
        c.ok(
            &stalled,
            page(2, json!([mail(2, "queue", "session", "stale")])),
        );
        let mut state = None;
        let mut mirror = None;
        let mut background = None;
        let mut body = None;
        let mut index = 0;
        let expected = if delivered { "idle" } else { "running" };
        let serve = async {
            if delivered {
                head(&mut c, 2, json!([])).await;
                let tail = c.call("session.history.static").await;
                assert_eq!(tail["params"]["after"], 1);
                c.ok(&tail, page(2, json!([mail(2, "queue", "session", "new")])));
            } else {
                head(
                    &mut c,
                    2,
                    json!([
                        mail(1, "queue", "session", "task"),
                        mail(2, "queue", "session", "new")
                    ]),
                )
                .await;
            }
        };
        let observe = async {
            while state.is_none() || mirror.is_none() || body.is_none() || background.is_none() {
                index += 1;
                let f = h.frame().await;
                let u = &f["params"]["update"];
                match u["sessionUpdate"].as_str().unwrap() {
                    "state_update" if f["params"]["sessionId"] == child => {
                        assert_eq!(u["state"], expected);
                        assert!(state.replace(index).is_none());
                    }
                    "state_update" => {
                        assert_eq!(u["background"].as_array().unwrap().is_empty(), delivered);
                        background = Some(index);
                    }
                    "subagent_update" if u["state"].is_object() => {
                        assert_eq!(u["state"]["state"], expected);
                        assert!(mirror.replace(index).is_none());
                    }
                    "subagent_update" => {}
                    "session_message" if u["messageId"] == "mail-1" => assert!(!delivered),
                    "session_message" => {
                        assert_eq!(u["content"][0]["text"], "new");
                        assert!(body.replace(index).is_none());
                    }
                    _ => panic!("{f}"),
                }
            }
        };
        tokio::join!(serve, observe);
        assert_eq!(state < body, !delivered);
        assert_eq!(mirror < body, !delivered);
        h.finish().await;
    }
}

#[path = "content/boundaries.rs"]
mod boundaries;

#[path = "content/progress.rs"]
mod progress;

fn check_child_directories(update: &Value, advertised: bool) {
    assert_eq!(update["sessionUpdate"], "subagent_update", "{update}");
    assert_eq!(update["sessionId"], child_session_id("m"));
    assert_eq!(
        update.get("additionalDirectories"),
        advertised.then(|| json!([])).as_ref(),
        "{update}"
    );
}

#[tokio::test]
async fn child_directories_stay_empty_across_live_output_restart_and_idle() {
    for advertised in [true, false] {
        let (mut h, mut c) = initialized_with(Daemon::ChildDirectories(advertised)).await;
        let extra = tempfile::tempdir().unwrap();
        let mut args = json!({"cwd":"/tmp"});
        if advertised {
            args["additionalDirectories"] = json!([extra.path()]);
        }
        h.request(2, "session/new", args.clone()).await;
        let create = c.call("session.create").await;
        assert_eq!(
            create["params"]["additionalDirectories"],
            args["additionalDirectories"]
        );
        c.ok(&create, json!({"sessionId":"session"}));
        c.attach("main").await;
        assert_eq!(h.reply(2).await["result"]["sessionId"], "session");
        let child = child_session_id("m");
        c.event("main", collab_request("r", 9, Some("Research")));
        c.event("main", collab_delivered_ok(10, "r", "m"));
        let announce = session_update(&mut h, "session", "subagent_update").await;
        assert_eq!(announce["title"], "Research");
        check_child_directories(&announce, advertised);
        session_update(&mut h, &child, "state_update").await;
        let running = session_update(&mut h, "session", "subagent_update").await;
        assert_eq!(running["state"]["state"], "running");
        check_child_directories(&running, advertised);
        session_update(&mut h, "session", "state_update").await;
        c.answer("session.catalog", ownership("m")).await;
        head(
            &mut c,
            2,
            json!([turn("t", 1, None), delta(2, "text", "A")]),
        )
        .await;
        let cwd = session_update(&mut h, "session", "subagent_update").await;
        assert_eq!(cwd["cwd"], "/member");
        check_child_directories(&cwd, advertised);
        let mut text = String::new();
        fold_reply(
            &mut text,
            &session_update(&mut h, &child, "agent_message").await,
        );
        assert_eq!(text, "A");
        let read = reconnect_read(&mut c, "replacement", 10).await;
        assert_eq!(read["params"]["after"], 10);
        c.ok(&read, page(10, json!([])));
        c.answer("session.catalog", ownership("m")).await;
        head(&mut c, 4, json!([])).await;
        let tail = c.call("session.history.static").await;
        assert_eq!(tail["params"]["after"], 2);
        assert!(tail["params"].get("additionalDirectories").is_none());
        c.ok(
            &tail,
            page(
                4,
                json!([delta(3, "text", "B"), turn("t", 4, Some("done"))]),
            ),
        );
        let mut warnings = 0;
        loop {
            let f = h.frame().await;
            let u = &f["params"]["update"];
            match u["sessionUpdate"].as_str().unwrap() {
                "subagent_update" => check_child_directories(u, advertised),
                "notice" => {
                    assert_eq!(f["params"]["sessionId"], "session");
                    assert_eq!(u["severity"], "warning");
                    assert!(
                        u["title"]
                            .as_str()
                            .unwrap()
                            .contains("Additional directories")
                    );
                    warnings += 1;
                }
                "agent_message" | "agent_message_chunk" => {
                    assert_eq!(f["params"]["sessionId"], child);
                    fold_reply(&mut text, u);
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(warnings, usize::from(advertised));
        assert_eq!(text, "AB");
        c.event(
            "main",
            collab_result(11, "r", "m", json!({"status":"completed"})),
        );
        session_update(&mut h, "session", "state_update").await;
        head(&mut c, 4, json!([])).await;
        session_update(&mut h, &child, "state_update").await;
        let idle = session_update(&mut h, "session", "subagent_update").await;
        assert_eq!(idle["state"]["state"], "idle");
        check_child_directories(&idle, advertised);
        h.request(3, "session/list", json!({})).await;
        c.answer("session.list", json!([])).await;
        assert_eq!(h.frame().await["id"], 3);
        h.finish().await;
    }
}

#[tokio::test]
async fn child_directories_cover_replay_and_pending_announcements() {
    for advertised in [true, false] {
        let (mut h, mut c) = initialized_with(Daemon::ChildDirectories(advertised)).await;
        for request in [2, 3] {
            h.request(request, "session/resume", replay()).await;
            c.answer("session.attach", json!({"sequence":11})).await;
            c.directory("main").await;
            if advertised {
                let set = c.call("session.additional_directories.set").await;
                assert_eq!(
                    set["params"],
                    json!({"sessionId":"session","directories":[]})
                );
                c.ok(&set, json!({}));
            }
            let events = if request == 2 {
                json!([
                    collab_request("r", 9, Some("Research")),
                    collab_delivered_ok(10, "r", "m"),
                    collab_result(11, "r", "m", json!({"status":"completed"}))
                ])
            } else {
                json!([])
            };
            c.answer("session.history", page(11, events)).await;
            c.directory("main").await;
            if request == 2 {
                c.answer("session.catalog", ownership("m")).await;
            }
            head(&mut c, 1, json!([mail(1, "queue", "session", "message")])).await;
            let mut order = vec![];
            for f in resume_updates(&mut h, request).await {
                let u = &f["update"];
                match u["sessionUpdate"].as_str().unwrap() {
                    "subagent_update" => {
                        check_child_directories(u, advertised);
                        if u["cwd"] == "/member" {
                            order.push("cwd");
                        } else if u.get("state").is_none() {
                            order.push("announce");
                        }
                    }
                    "session_message" => order.push("body"),
                    "replay_complete" if f["sessionId"] == "session" => order.push("parent"),
                    "replay_complete" => order.push("child"),
                    _ => {}
                }
            }
            assert_eq!(order, ["announce", "cwd", "body", "child", "parent"]);
            if request == 2 {
                head(&mut c, 1, json!([])).await;
                session_update(&mut h, &child_session_id("m"), "state_update").await;
                let idle = session_update(&mut h, "session", "subagent_update").await;
                assert_eq!(idle["state"]["state"], "idle");
                check_child_directories(&idle, advertised);
            }
        }
        h.finish().await;
    }
}
