use super::*;

fn replay() -> Value {
    json!({"sessionId":"session","cwd":"/tmp","replayFrom":{"type":"start"}})
}

fn message(id: &str, seq: u64) -> Value {
    json!({"id":id,"sequence":seq,"create_at":1,"type":"input","name":"message","data":{"user":{"content":[{"type":"text","text":id}]}}})
}

fn delta(seq: u64, name: &str, text: &str) -> Value {
    json!({"id":seq.to_string(),"sequence":seq,"create_at":1,"type":"step","name":name,"data":{"request_id":"r","turn_id":"t","delta":text}})
}

async fn initialized() -> (Harness, Controls) {
    let (mut h, c) = start_with(Daemon::Script, true, 64 * 1024, String::new()).await;
    let init = h
        .initialize(
            1,
            json!({"protocolVersion":2,"info":{"name":"client","version":"1"}}),
        )
        .await;
    assert_eq!(init["result"]["protocolVersion"], 2, "{init}");
    (h, c)
}

async fn begin(h: &mut Harness, c: &mut Controls, id: u64) -> Value {
    h.request(id, "session/resume", replay()).await;
    c.answer("session.attach", json!({"sequence":1})).await;
    c.directory("main").await;
    let page = c.call("session.history").await;
    assert_eq!(page["params"]["after"], 0);
    assert!(page["params"].get("through").is_none());
    page
}

async fn update(h: &mut Harness, kind: &str) -> Value {
    let f = h.frame().await;
    assert_eq!(f["params"]["update"]["sessionUpdate"], kind, "{f}");
    f["params"]["update"].clone()
}

#[tokio::test]
async fn replay_pins_the_first_page_then_joins_progress_and_commits_once() {
    let (mut h, mut c) = initialized().await;
    let first = begin(&mut h, &mut c, 2).await;
    h.request(3, "session/resume", replay()).await;
    assert_eq!(h.frame().await["error"]["code"], -32600);
    h.prompt(4, "early").await;
    assert_eq!(h.frame().await["error"]["code"], -32002);
    c.event("main", message("early", 2));
    c.event("main", terminal("early", 3, "applied"));
    c.ok(&first,json!({"events":[message("early",2),terminal("early",3,"applied"),turn("t",4,None),delta(5,"text","ab")],"through":7,"nextAfter":5,"done":false}));
    assert_eq!(update(&mut h, "user_message").await["messageId"], "early");
    assert_eq!(
        update(&mut h, "agent_message").await["content"][0]["text"],
        "ab"
    );
    let second = c.call("session.history").await;
    assert_eq!(
        second["params"],
        json!({"sessionId":"session","branchId":"main","after":5,"through":7})
    );
    for text in ["abc", "abcd"] {
        c.frames.send(json!({"jsonrpc":"2.0","method":"session.model.progress","params":{
            "sessionId":"session","branchId":"main","requestId":"r","text":text,"textOffset":0,"thinking":"","thinkingOffset":0
        }})).unwrap();
    }
    c.event("main", delta(8, "text", "de"));
    c.event("main", message("late", 9));
    c.event("main", terminal("late", 10, "applied"));
    c.event("main", turn("t", 11, Some("done")));
    c.ok(
        &second,
        page(
            7,
            json!([delta(6, "thinking", "why"), delta(7, "text", "c")]),
        ),
    );
    c.directory("main").await;
    assert_eq!(
        update(&mut h, "agent_thought").await["messageId"],
        "thought:r"
    );
    assert_eq!(
        update(&mut h, "agent_message_chunk").await["content"]["text"],
        "c"
    );
    update(&mut h, "replay_complete").await;
    for part in ["d", "e"] {
        let u = update(&mut h, "agent_message_chunk").await;
        assert_eq!(u["messageId"], "r");
        assert_eq!(u["content"]["text"], part);
    }
    assert_eq!(update(&mut h, "user_message").await["messageId"], "late");
    assert_eq!(
        update(&mut h, "state_update").await["stopReason"],
        "end_turn"
    );
    assert_eq!(h.frame().await["id"], 2);
    h.finish().await;
}

#[tokio::test]
async fn replay_walks_an_ended_parent_to_its_cut_and_settles_inherited_work() {
    let (mut h, mut c) = initialized().await;
    h.request(2, "session/resume", replay()).await;
    c.answer("session.attach", json!({})).await;
    let tree = json!({"defaultBranchId":"child","branches":[
        {"branchId":"main","state":"ended","head":22},
        {"branchId":"child","state":"open","head":3,"parentBranchId":"main","branchPoint":18}
    ]});
    c.answer("session.branches", tree.clone()).await;
    for after in (0..18).step_by(2) {
        let read = c.call("session.history").await;
        assert_eq!(
            read["params"],
            json!({"sessionId":"session","branchId":"main","after":after,"through":18})
        );
        let events = match after {
            0 => json!([message("root", 1), terminal("root", 2, "applied")]),
            2 => json!([terminal("root", 3, "consumed"), message("queue", 4)]),
            4 => json!([terminal("queue", 5, "applied"), message("append", 6)]),
            6 => {
                json!([terminal("append",7,"applied"),{"sequence":8,"create_at":1,"type":"exec","name":"started",
                "data":{"turn_id":"t","request_id":"r","call_id":"call","task_id":"task","description":"build","output_path":""}}])
            }
            _ => json!([]),
        };
        c.ok(
            &read,
            json!({"through":18,"nextAfter":after+2,"done":after==16,"events":events}),
        );
    }
    let child = c.call("session.history").await;
    assert_eq!(child["params"]["branchId"], "child");
    assert_eq!(child["params"]["after"], 0);
    c.ok(
        &child,
        page(
            3,
            json!([
                terminal("append", 1, "consumed"),
                message("child", 2),
                terminal("child", 3, "applied")
            ]),
        ),
    );
    c.answer("session.branches", tree).await;
    assert_eq!(update(&mut h, "user_message").await["messageId"], "root");
    let started = update(&mut h, "tool_call_update").await;
    assert_eq!(started["status"], "in_progress");
    let ended = update(&mut h, "tool_call_update").await;
    assert_eq!(ended["toolCallId"], started["toolCallId"]);
    assert_eq!(ended["status"], "cancelled");
    for id in ["append", "child"] {
        assert_eq!(update(&mut h, "user_message").await["messageId"], id);
    }
    update(&mut h, "replay_complete").await;
    assert_eq!(
        update(&mut h, "state_update").await["background"],
        json!([])
    );
    assert_eq!(h.frame().await["id"], 2);
    h.finish().await;
}

#[tokio::test]
async fn incomplete_replays_fail_without_a_marker_or_a_leaked_activation() {
    for fault in [
        "page", "cursor", "timeout", "cancel", "overflow", "lost", "switched", "notice", "deleted",
        "image",
    ] {
        let (mut h, mut c) = initialized().await;
        let first = begin(&mut h, &mut c, 2).await;
        c.ok(&first,json!({"through":4,"nextAfter":2,"done":false,"events":[message("old",1),terminal("old",2,"applied")]}));
        update(&mut h, "user_message").await;
        let second = c.call("session.history").await;
        let code = match fault {
            "page" => {
                c.reject(&second, "failed");
                -32001
            }
            "cursor" => {
                c.ok(&second, page(3, json!([])));
                -32603
            }
            "timeout" => {
                tokio::time::pause();
                tokio::time::advance(Duration::from_secs(31)).await;
                tokio::time::resume();
                -32001
            }
            "cancel" => {
                send(
                    &mut h.writer,
                    json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":2}}),
                )
                .await;
                -32800
            }
            "overflow" => {
                c.event("main", message(&"x".repeat(3 * 1024 * 1024), 5));
                c.event("main", message(&"x".repeat(3 * 1024 * 1024), 6));
                -32001
            }
            "lost" => {
                c.frames.send(json!("fixture")).unwrap();
                -32001
            }
            "switched" => {
                c.ok(&second, page(4, json!([])));
                c.directory("other").await;
                -32001
            }
            "notice" => {
                c.event("main",json!({"sequence":5,"create_at":1,"type":"branch","name":"default","data":{"branch":"child","source":{"kind":"user","operation_id":"op"}}}));
                c.ok(&second, page(4, json!([])));
                c.directory("main").await;
                -32001
            }
            "deleted" => {
                c.frames.send(json!({"jsonrpc":"2.0","method":"session.closed","params":{"sessionId":"session"}})).unwrap();
                -32002
            }
            "image" => {
                c.ok(
                    &second,
                    page(
                        4,
                        json!([image("missing", 3), terminal("missing", 4, "applied")]),
                    ),
                );
                let read = c.call("attachment.read").await;
                c.reject(&read, "storage_failed");
                -32001
            }
            _ => unreachable!(),
        };
        let error = h.frame().await;
        assert_eq!(error["id"], 2, "{fault}: {error}");
        assert_eq!(error["error"]["code"], code, "{fault}: {error}");
        if fault == "lost" {
            assert_eq!(c.next_method().await, "reconnected");
            h.finish().await;
            continue;
        }
        if fault != "deleted" {
            assert_eq!(c.next_method().await, "session.detach");
        }
        if matches!(fault, "cancel" | "timeout" | "overflow" | "deleted") {
            c.ok(&second, page(4, json!([])));
        }
        h.prompt(3, "after").await;
        let after = h.frame().await;
        assert_eq!(after["error"]["code"], -32002, "{fault}: {after}");
        h.finish().await;
    }
}

#[tokio::test]
async fn failed_active_resume_releases_held_output_only_after_the_error() {
    let (mut h, mut c) = open(false).await;
    let first = begin(&mut h, &mut c, 3).await;
    c.event("main", turn("running", 9, None));
    c.reject(&first, "failed");
    assert_eq!(h.frame().await["error"]["code"], -32001);
    assert_eq!(update(&mut h, "state_update").await["state"], "running");
    h.cancel().await;
    c.answer("session.stop", json!({})).await;
    c.event("main", turn("running", 10, Some("cancelled")));
    assert_eq!(
        update(&mut h, "state_update").await["stopReason"],
        "cancelled"
    );
    h.finish().await;
}

fn image(id: &str, seq: u64) -> Value {
    let mut data = message(id, seq);
    data["data"]["user"]["content"] =
        json!([{"type":"image","source":{"type":"file","fileId":id,"mediaType":"image/png"}}]);
    data
}

#[tokio::test]
async fn hydrated_images_share_a_page_but_wait_for_output_room_individually() {
    let (mut h, mut c) = initialized().await;
    let first = begin(&mut h, &mut c, 2).await;
    c.ok(
        &first,
        page(
            4,
            json!([
                image("a", 1),
                terminal("a", 2, "applied"),
                image("b", 3),
                terminal("b", 4, "applied")
            ]),
        ),
    );
    let data = "AAAA".repeat(2200000);
    for id in ["a", "b"] {
        let first = c.call("attachment.read").await;
        assert_eq!(first["params"]["fileId"], id);
        c.ok(&first, json!({"data":data,"eof":false}));
        c.answer("attachment.read", json!({"data":"","eof":true}))
            .await;
    }
    for id in ["a", "b"] {
        let image = update(&mut h, "user_message").await;
        assert_eq!(image["messageId"], id);
        assert_eq!(
            image["content"][0]["data"].as_str().unwrap().len(),
            data.len()
        );
    }
    c.directory("main").await;
    update(&mut h, "replay_complete").await;
    update(&mut h, "state_update").await;
    assert_eq!(h.frame().await["id"], 2);
    h.finish().await;
}

#[tokio::test]
async fn replay_requires_the_whole_ancestor_chain() {
    let (mut h, mut c) = initialized().await;
    h.request(2, "session/resume", replay()).await;
    c.answer("session.attach", json!({})).await;
    c.answer(
        "session.branches",
        json!({"defaultBranchId":"child","branches":[
            {"branchId":"child","state":"open","head":8,"parentBranchId":"missing","branchPoint":7}
        ]}),
    )
    .await;
    assert_eq!(h.frame().await["error"]["code"], -32603);
    assert_eq!(c.next_method().await, "session.detach");
    h.finish().await;
}

#[tokio::test]
async fn active_resume_commits_replacements_only_after_the_new_binding_succeeds() {
    let (mut h, mut c) = initialized().await;
    let mut active = None;
    for (id, name) in [(2, "first"), (3, "broken"), (4, "replacement"), (5, "")] {
        let mut args = replay();
        args["mcpServers"] = if name.is_empty() {
            json!([])
        } else {
            json!([{"type":"http","name":name,"url":"http://127.0.0.1:1/mcp"}])
        };
        h.request(id, "session/resume", args).await;
        c.answer("session.attach", json!({})).await;
        c.directory("main").await;
        c.answer("session.history", page(0, json!([]))).await;
        c.directory("main").await;
        let retired = if name.is_empty() {
            active.take()
        } else {
            let binding = c.call("session.mcp_temporary.attach").await;
            assert!(binding["params"]["servers"][name].is_object());
            let next = binding["params"]["bindingId"].clone();
            assert!(next.is_string());
            if name == "broken" {
                c.reject(&binding, "failed");
                Some(next)
            } else {
                c.ok(&binding, json!({}));
                active.replace(next)
            }
        };
        if let Some(old) = retired {
            let detach = c.call("session.mcp_temporary.detach").await;
            assert_eq!(detach["params"]["bindingId"], old);
            c.ok(&detach, json!({}));
        }
        if name == "broken" {
            assert_eq!(h.frame().await["error"]["code"], -32001);
        } else {
            update(&mut h, "replay_complete").await;
            update(&mut h, "state_update").await;
            assert_eq!(h.frame().await["id"], id);
        }
    }
    h.finish().await;
}
