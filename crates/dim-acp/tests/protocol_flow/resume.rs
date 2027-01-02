use super::*;
#[path = "resume/replay_budget.rs"]
mod replay_budget;
#[path = "resume/static_history.rs"]
mod static_history;

#[path = "resume/directories.rs"]
mod directories;
#[path = "resume/display.rs"]
mod display;
#[path = "resume/output_order.rs"]
mod output_order;
#[path = "resume/questions.rs"]
mod questions;
#[path = "resume/subagents.rs"]
mod subagents;
#[path = "resume/system_prompt.rs"]
mod system_prompt;

fn replay() -> Value {
    json!({"sessionId":"session","cwd":"/tmp","replayFrom":{"type":"start"}})
}

fn message(id: &str, seq: u64) -> Value {
    json!({"id":id,"sequence":seq,"create_at":1,"type":"input","name":"message","data":{"user":{"content":[{"type":"text","text":id}]}}})
}

fn model_start(turn: &str, seq: u64) -> Value {
    json!({"id":format!("model-{seq}"),"sequence":seq,"create_at":1,"type":"step","name":"model-start","data":{"turn_id":turn,"request_id":format!("r{seq}")}})
}

fn delta(seq: u64, name: &str, text: &str) -> Value {
    json!({"id":seq.to_string(),"sequence":seq,"create_at":1,"type":"step","name":name,"data":{"request_id":"r","turn_id":"t","delta":text}})
}

async fn initialized() -> (Harness, Controls) {
    initialized_with(Daemon::Script).await
}

async fn initialized_with(daemon: Daemon) -> (Harness, Controls) {
    let mut params = json!({"protocolVersion":2,"info":{"name":"client","version":"1"}});
    if matches!(daemon, Daemon::Questions) {
        params["capabilities"] = json!({"elicitation":{"form":{}}});
    }
    let (mut h, c) = start_with(daemon, true, 64 * 1024, String::new()).await;
    let init = h.initialize(1, params).await;
    assert_eq!(init["result"]["protocolVersion"], 2, "{init}");
    (h, c)
}

pub(super) async fn begin(h: &mut Harness, c: &mut Controls, id: u64) -> Value {
    h.request(id, "session/resume", replay()).await;
    c.answer("session.attach", json!({"sequence":1})).await;
    c.directory("main").await;
    let page = c.call("session.history").await;
    assert_eq!(page["params"]["after"], 0);
    assert!(page["params"].get("through").is_none());
    page
}

pub(super) async fn reload_warning(h: &mut Harness) {
    check_reload_warning(&update(h, "notice").await);
}

fn check_reload_warning(warning: &Value) {
    assert_eq!(warning["severity"], "warning");
    assert!(
        warning["title"]
            .as_str()
            .unwrap()
            .contains("Reload this session")
    );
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
        update(&mut h, "agent_message").await["content"][0]["text"],
        "abc"
    );
    assert_eq!(
        update(&mut h, "agent_thought").await["messageId"],
        "thought:r"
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
    let fence = c.call("session.history").await;
    assert_eq!(
        fence["params"],
        json!({"sessionId":"session","branchId":"child","after":3})
    );
    c.ok(&fence, page(3, json!([])));
    for after in (0..18).step_by(2) {
        let read = c.call("session.history").await;
        assert_eq!(
            read["params"],
            json!({"sessionId":"session","branchId":"main","after":after,"through":18})
        );
        if after == 2 {
            c.event("child", message("live", 4));
            c.event("child", terminal("live", 5, "applied"));
        }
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
    assert_eq!(child["params"]["through"], 3);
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
    let ended = update(&mut h, "tool_call_update").await;
    assert_eq!(
        ended["toolCallId"],
        json!(["main", "r", "call"]).to_string()
    );
    assert_eq!(ended["title"], "build");
    assert_eq!(ended["status"], "completed");
    for id in ["append", "child"] {
        assert_eq!(update(&mut h, "user_message").await["messageId"], id);
    }
    update(&mut h, "replay_complete").await;
    assert_eq!(update(&mut h, "user_message").await["messageId"], "live");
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
async fn external_close_during_replay_only_drains_an_active_session() {
    for active in [true, false] {
        for notice in [true, false] {
            let (mut h, mut c) = if active {
                open(false).await
            } else {
                initialized().await
            };
            if active {
                c.event("main", turn("t", 9, None));
                h.state("running").await;
            }
            let read = begin(&mut h, &mut c, 3).await;
            if !active {
                c.event("main", turn("t", 9, None));
            }
            c.event("main", delta(10, "text", "final"));
            c.event("main", turn("t", 11, Some("done")));
            h.barrier(&mut c, 4).await;
            if notice {
                c.frames
                    .send(json!({
                        "jsonrpc":"2.0","method":"session.closed","params":{"sessionId":"session"}
                    }))
                    .unwrap();
            } else {
                c.reject(&read, "session_closed");
            }
            let error = h.frame().await;
            assert_eq!(error["id"], 3, "{error}");
            assert_eq!(error["error"]["code"], -32002, "{error}");
            if active {
                assert_eq!(
                    update(&mut h, "agent_message_chunk").await["content"]["text"],
                    "final"
                );
                assert_eq!(
                    update(&mut h, "state_update").await["stopReason"],
                    "end_turn"
                );
            }
            h.prompt(5, "after").await;
            let after = h.frame().await;
            assert_eq!(after["id"], 5, "{after}");
            assert_eq!(after["error"]["code"], -32002);
            h.finish().await;
        }
    }
}

#[tokio::test]
async fn external_close_during_replay_settles_receipts_without_submitting_queued_messages() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "hello").await;
    let submit = c.call("session.submit").await;
    let read = begin(&mut h, &mut c, 4).await;
    h.unkeyed(5, "queued").await;
    c.ok(
        &submit,
        receipt("main", input(&submit, "released", 9), "released"),
    );
    assert_eq!(h.answer(3).await["result"]["messageId"], "released");
    h.barrier(&mut c, 6).await;
    c.reject(&read, "session_closed");
    let error = h.frame().await;
    assert_eq!(error["id"], 4, "{error}");
    assert_eq!(error["error"]["code"], -32002);
    assert_eq!(
        update(&mut h, "user_message").await["messageId"],
        "released"
    );
    assert_eq!(h.answer(5).await["error"]["code"], -32001);
    h.barrier(&mut c, 7).await;
    h.finish().await;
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

async fn held_detach(h: &mut Harness, c: &mut Controls, id: u64, session: &str) -> Value {
    let mut args = replay();
    args["sessionId"] = json!(session);
    h.request(id, "session/resume", args).await;
    c.answer("session.attach", json!({})).await;
    c.directory("main").await;
    let read = c.call("session.history").await;
    c.reject(&read, "failed");
    let detach = c.call("session.detach").await;
    assert_eq!(detach["params"]["sessionId"], session);
    detach
}

async fn held_release(h: &mut Harness, c: &mut Controls, session: &str) -> Value {
    let mut args = replay();
    args["sessionId"] = json!(session);
    for id in [3, 4] {
        if id == 4 {
            args["mcpServers"] =
                json!([{"type":"http","name":"broken","url":"http://127.0.0.1:1/mcp"}]);
        }
        h.request(id, "session/resume", args.clone()).await;
        c.answer("session.attach", json!({})).await;
        c.directory("main").await;
        c.answer("session.history", page(0, json!([]))).await;
        c.directory("main").await;
        if id == 3 {
            update(h, "replay_complete").await;
            update(h, "state_update").await;
            assert_eq!(h.frame().await["id"], id);
        }
    }
    let attach = c.call("session.mcp_temporary.attach").await;
    c.reject(&attach, "failed");
    let detach = c.call("session.mcp_temporary.detach").await;
    assert_eq!(detach["params"]["sessionId"], session);
    assert_eq!(detach["params"]["bindingId"], attach["params"]["bindingId"]);
    detach
}

async fn prompt_and_cancel(h: &mut Harness, c: &mut Controls) {
    h.prompt(6, "independent").await;
    c.unseen().await;
    let submit = c.call("session.submit").await;
    assert_eq!(submit["params"]["sessionId"], "session");
    let event = input(&submit, "accepted", 9);
    c.event("main", event.clone());
    c.event("main", terminal("accepted", 10, "applied"));
    c.ok(&submit, inserted(&submit, event));
    assert_eq!(update(h, "user_message").await["messageId"], "accepted");
    let reply = h.frame().await;
    assert_eq!(reply["id"], 6);
    assert_eq!(reply["result"]["messageId"], "accepted");
    c.event("main", turn("own", 11, None));
    assert_eq!(update(h, "state_update").await["state"], "running");
    h.cancel().await;
    let stop = c.call("session.stop").await;
    assert_eq!(stop["params"]["sessionId"], "session");
    c.ok(&stop, json!({}));
    c.event("main", turn("own", 12, Some("cancelled")));
    assert_eq!(update(h, "state_update").await["stopReason"], "cancelled");
}

#[tokio::test]
async fn a_stalled_resume_cleanup_allows_another_session_to_prompt_and_cancel() {
    for daemon in [Daemon::HoldFirstDetach, Daemon::Script] {
        let (mut h, mut c) = initialized_with(daemon).await;
        h.request(2, "session/new", json!({"cwd":"/tmp"})).await;
        c.answer("session.create", json!({"sessionId":"session"}))
            .await;
        c.attach("main").await;
        assert_eq!(h.reply(2).await["result"]["sessionId"], "session");
        let release = daemon == Daemon::Script;
        let stalled = if release {
            let call = held_release(&mut h, &mut c, "other").await;
            c.frames
                .send(json!({"jsonrpc":"2.0","method":"session.event","params":{
                    "sessionId":"other","branchId":"main","event":turn("held",1,None)
                }}))
                .unwrap();
            call
        } else {
            held_detach(&mut h, &mut c, 4, "other").await
        };
        tokio::time::timeout(Duration::from_secs(3), async {
            h.request(
                5,
                "session/resume",
                json!({"sessionId":"other","cwd":"/tmp"}),
            )
            .await;
            let busy = h.frame().await;
            assert_eq!(busy["id"], 5, "{busy}");
            assert_eq!(busy["error"]["data"]["code"], "session_busy");
            if release {
                h.request(
                    8,
                    "session/prompt",
                    json!({
                        "sessionId":"other","idempotencyKey":"pending",
                        "prompt":[{"type":"text","text":"check"}]
                    }),
                )
                .await;
            }
            prompt_and_cancel(&mut h, &mut c).await;
        })
        .await
        .expect("another session must make progress before the cleanup deadline");
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(if release { 6 } else { 31 })).await;
        tokio::time::resume();
        let failed = h.frame().await;
        assert_eq!(failed["id"], 4, "{failed}");
        assert_eq!(failed["error"]["data"]["nativeAppError"], "failed");
        if release {
            let running = h.frame().await;
            assert_eq!(running["params"]["sessionId"], "other");
            assert_eq!(running["params"]["update"]["state"], "running");
            let lookup = c.call("session.input_lookup").await;
            assert_eq!(lookup["params"]["sessionId"], "other");
            c.reject(&lookup, "lookup_failed");
            let action = h.frame().await;
            assert_eq!(action["id"], 8);
            assert_eq!(action["error"]["data"]["nativeAppError"], "lookup_failed");
        }
        c.ok(&stalled, json!({}));
        h.request(7, "session/list", json!({})).await;
        c.answer("session.list", json!([])).await;
        assert_eq!(h.frame().await["id"], 7);
        h.finish().await;
    }
}

#[tokio::test]
async fn disconnect_close_and_overflow_during_detach_answer_only_once() {
    for fault in ["lost", "closed", "overflow"] {
        let (mut h, mut c) = initialized_with(Daemon::HoldFirstDetach).await;
        let detach = held_detach(&mut h, &mut c, 2, "session").await;
        match fault {
            "lost" => c.frames.send(json!("fixture")).unwrap(),
            "closed" => c.frames.send(json!({"jsonrpc":"2.0","method":"session.closed","params":{"sessionId":"session"}})).unwrap(),
            _ => {
                for seq in 1..=2 {
                    c.event("main",message(&"x".repeat(3*1024*1024),seq));
                }
                c.ok(&detach,json!({}));
            }
        }
        let error = h.frame().await;
        assert_eq!(error["id"], 2, "{fault}: {error}");
        assert_eq!(
            error["error"]["code"],
            if fault == "closed" { -32002 } else { -32001 }
        );
        if fault == "lost" {
            assert_eq!(c.next_method().await, "reconnected");
        } else {
            if fault == "closed" {
                c.ok(&detach, json!({}));
            }
            h.prompt(3, "inactive").await;
            let reply = h.frame().await;
            assert_eq!(reply["id"], 3, "{fault}: {reply}");
            assert_eq!(reply["error"]["code"], -32002);
        }
        h.shutdown().await;
        assert!(h.read_until_close().await.is_empty());
        h.finish().await;
    }
}

#[tokio::test]
async fn active_cleanup_overflow_releases_the_buffer_and_the_triggering_notice_once() {
    let (mut h, mut c) = initialized().await;
    let stalled = held_release(&mut h, &mut c, "session").await;
    for (seq, reason) in [(1, None), (2, Some("done"))] {
        let mut event = turn("held", seq, reason);
        event["padding"] = json!("x".repeat(4 * 1024 * 1024));
        c.event("main", event);
    }
    let failure = h.frame().await;
    assert_eq!(failure["id"], 4);
    assert_eq!(failure["error"]["data"]["nativeAppError"], "failed");
    assert_eq!(update(&mut h, "state_update").await["state"], "running");
    assert_eq!(
        update(&mut h, "state_update").await["stopReason"],
        "end_turn"
    );
    let page_request = begin(&mut h, &mut c, 5).await;
    c.ok(&stalled, json!({}));
    c.ok(&page_request, page(2, json!([])));
    c.directory("main").await;
    update(&mut h, "replay_complete").await;
    update(&mut h, "state_update").await;
    assert_eq!(h.frame().await["id"], 5);
    h.finish().await;
}

#[tokio::test]
async fn close_aborts_replay_before_a_pipelined_resume() {
    let (mut h, mut c) = initialized().await;
    let first = begin(&mut h, &mut c, 2).await;
    h.request(3, "session/close", json!({"sessionId":"session"}))
        .await;
    h.request(4, "session/resume", replay()).await;
    assert_eq!(c.next_method().await, "session.detach");
    assert_eq!(h.frame().await["error"]["code"], -32800);
    assert_eq!(h.frame().await["id"], 3);
    c.ok(&first, page(1, json!([])));
    c.answer("session.attach", json!({"sequence":1})).await;
    c.directory("main").await;
    c.answer("session.history", page(1, json!([]))).await;
    c.directory("main").await;
    update(&mut h, "replay_complete").await;
    h.state("idle").await;
    assert_eq!(h.frame().await["id"], 4);
    h.finish().await;
}

fn tasks(branch: &str, through: u64) -> Value {
    json!({"branchId":branch,"through":through,"tasks":[{"eventId":"e","sequence":1,"startedAt":1,
        "taskId":"task","turnId":"t","requestId":"r","callId":"c","description":"blocked"}]})
}

#[tokio::test]
async fn failed_background_stop_keeps_the_session_attached_for_retry() {
    let (mut h, mut c) = initialized_with(Daemon::CloseCommands).await;
    let first = begin(&mut h, &mut c, 2).await;
    c.ok(&first, page(8, json!([])));
    c.answer("session.exec.pending", tasks("main", 8)).await;
    c.directory("main").await;
    update(&mut h, "replay_complete").await;
    update(&mut h, "tool_call_update").await;
    h.state("idle").await;
    h.answer(2).await;
    for id in [3, 4] {
        h.request(id, "session/close", json!({"sessionId":"session"}))
            .await;
        c.directory("main").await;
        c.clients(1).await;
        let goal = (id == 3)
            .then(|| json!({"objective":"finish","status":{"kind":"active"},"evaluator":false}));
        c.answer(
            "session.goal.get",
            json!({"branchId":"main","through":8,"goal":goal}),
        )
        .await;
        c.clients(1).await;
        if id == 3 {
            c.answer("session.goal.pause", json!({"sequence":9})).await;
        }
        c.answer("session.stop", json!({})).await;
        c.answer("session.idle", json!({})).await;
        c.answer("session.exec.pending", tasks("main", 10)).await;
        let stop = c.call("session.exec.stop").await;
        assert_eq!(
            stop["params"],
            json!({"sessionId":"session","branchId":"main","taskId":"task"})
        );
        if id == 3 {
            c.reject(&stop, "exec_task_running");
            assert_eq!(
                h.state("idle").await["background"]
                    .as_array()
                    .unwrap()
                    .len(),
                1
            );
            assert_eq!(h.frame().await["error"]["code"], -32001);
            c.event("main", message("attached", 11));
            c.event("main", terminal("attached", 12, "applied"));
            assert_eq!(
                update(&mut h, "user_message").await["messageId"],
                "attached"
            );
        } else {
            c.reject(&stop, "exec_task_unknown");
            c.answer("shell.list", json!({"runs":[{"runId":"shell"}]}))
                .await;
            let shell = c.call("shell.stop").await;
            assert_eq!(
                shell["params"],
                json!({"sessionId":"session","runId":"shell"})
            );
            c.ok(&shell, json!({"stopped":true}));
            c.answer("session.idle", json!({})).await;
            assert_eq!(c.next_method().await, "session.detach");
            assert_eq!(h.frame().await["result"], json!({}));
        }
    }
    h.finish().await;
}

async fn shared_close_history(
    h: &mut Harness,
    c: &mut Controls,
    id: u64,
    start: u64,
    through: u64,
    events: Value,
) {
    h.request(id, "session/close", json!({"sessionId":"session"}))
        .await;
    c.directory("main").await;
    c.clients(2).await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":through,
        "turn":{"turnId":"current","sequence":start,"ended":false}}),
    )
    .await;
    let read = c.call("session.history").await;
    assert_eq!(read["params"]["after"], start);
    assert_eq!(read["params"]["through"], through);
    c.ok(&read, page(through, events));
}

async fn finish_shared_close(mut h: Harness, mut c: Controls, id: u64, stop: bool) {
    if stop {
        let request = c.call("session.stop").await;
        assert_eq!(request["params"]["branchId"], "main");
        assert_eq!(request["params"]["turnId"], "current");
        c.ok(&request, json!({}));
    }
    timeout_at(c.deadline, async {
        tokio::select! {
            method=c.methods.recv()=>assert_eq!(method.as_deref(),Some("session.detach")),
            call=c.native.recv()=>panic!("unexpected request before detach: {call:?}"),
        }
    })
    .await
    .unwrap();
    assert_eq!(h.answer(id).await["result"], json!({}));
    h.finish().await;
}

#[tokio::test]
async fn shared_close_requires_exclusive_ownership_of_the_opening_inputs() {
    for mode in [Some("queue"), Some("steer"), Some("append"), None] {
        let (mut h, mut c) = open(false).await;
        h.unkeyed(3, "mine").await;
        c.queued("mine", 9).await;
        c.event("main", terminal("mine", 10, "applied"));
        assert_eq!(h.answer(3).await["result"]["messageId"], "mine");
        let seq = if mode == Some("append") {
            11
        } else {
            c.event("main", turn("cancelled", 11, None));
            c.event("main", turn("cancelled", 12, Some("cancelled")));
            13
        };
        let mut other = message("other", seq);
        other["data"]["mode"] = json!(mode.unwrap_or("queue"));
        c.event("main", other);
        c.event("main", terminal("other", seq + 1, "applied"));
        c.event("main", turn("current", seq + 2, None));
        shared_close_history(
            &mut h,
            &mut c,
            4,
            seq + 2,
            seq + 5,
            json!([
                terminal("mine", seq + 3, "consumed"),
                terminal("other", seq + 4, "consumed"),
                model_start("current", seq + 5)
            ]),
        )
        .await;
        let pending = c.call("session.input.pending").await;
        assert_eq!(pending["params"]["through"], seq + 2);
        if let Some(mode) = mode {
            c.ok(
                &pending,
                json!({"branchId":"main","through":seq+2,"inputs":[
                    {"inputId":"mine","mode":"queue","sequence":9,"applied":true},
                    {"inputId":"other","mode":mode,"sequence":seq,"applied":true}
                ]}),
            );
        } else {
            c.frames
                .send(json!({"jsonrpc":"2.0","id":pending["id"],
                "error":{"code":-32601,"message":"Method not found"}}))
                .unwrap();
        }
        finish_shared_close(h, c, 4, mode == Some("append")).await;
    }
}

#[tokio::test]
async fn shared_close_ignores_steering_after_the_first_model_request() {
    for mine_first in [false, true] {
        let (mut h, mut c) = open(false).await;
        let (first, later) = if mine_first {
            ("mine", "theirs")
        } else {
            ("theirs", "mine")
        };
        if !mine_first {
            c.event("main", message(first, 9));
            c.event("main", terminal(first, 10, "applied"));
            c.event("main", turn("current", 11, None));
            c.event("main", terminal(first, 12, "consumed"));
            c.event("main", model_start("current", 13));
            h.state("running").await;
        }
        h.unkeyed(3, "mine").await;
        let mine = c.queued("mine", if mine_first { 9 } else { 14 }).await;
        let mut steered = message("steered", 16);
        steered["data"]["mode"] = json!("steer");
        if mine_first {
            c.event("main", terminal("mine", 10, "applied"));
            c.event("main", turn("current", 11, None));
        } else {
            c.event("main", replaced("mine", "steered", 15));
            c.event("main", steered.clone());
            c.event("main", terminal("steered", 17, "applied"));
        }
        assert_eq!(
            h.answer(3).await["result"]["messageId"],
            if mine_first { "mine" } else { "steered" }
        );
        let queued = if mine_first { message(later, 14) } else { mine };
        shared_close_history(
            &mut h,
            &mut c,
            4,
            11,
            19,
            json!([
                terminal(first, 12, "consumed"),
                model_start("current", 13),
                queued,
                replaced(later, "steered", 15),
                steered,
                terminal("steered", 17, "applied"),
                terminal("steered", 18, "consumed"),
                model_start("current", 19)
            ]),
        )
        .await;
        finish_shared_close(h, c, 4, mine_first).await;
    }
}

#[tokio::test]
async fn failed_opening_input_lookup_keeps_the_shared_session_attached_for_retry() {
    let (mut h, mut c) = open(false).await;
    let mut note = message("note", 9);
    note["data"]["mode"] = json!("append");
    c.event("main", note);
    c.event("main", terminal("note", 10, "applied"));
    h.unkeyed(3, "mine").await;
    c.queued("mine", 11).await;
    c.event("main", terminal("mine", 12, "applied"));
    assert_eq!(h.answer(3).await["result"]["messageId"], "mine");
    c.event("main", turn("current", 13, None));
    h.state("running").await;
    let events = json!([
        terminal("note", 14, "consumed"),
        terminal("mine", 15, "consumed"),
        model_start("current", 16)
    ]);
    shared_close_history(&mut h, &mut c, 4, 13, 16, events.clone()).await;
    let pending = c.call("session.input.pending").await;
    c.reject(&pending, "unavailable");
    tokio::select! {
        answer=h.answer(4)=>assert_eq!(answer["error"]["code"],-32001,"{answer}"),
        method=c.methods.recv()=>panic!("detached after a failed lookup: {method:?}"),
        request=c.native.recv()=>panic!("unexpected request after a failed lookup: {request:?}"),
    }
    shared_close_history(&mut h, &mut c, 5, 13, 16, events).await;
    c.answer(
        "session.input.pending",
        json!({"branchId":"main","through":13,"inputs":[
            {"inputId":"note","mode":"append","sequence":9,"applied":true},
            {"inputId":"mine","mode":"queue","sequence":11,"applied":true}
        ]}),
    )
    .await;
    finish_shared_close(h, c, 5, true).await;
}

#[tokio::test]
async fn shared_close_ignores_earlier_inputs_and_filters_closed_sessions() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "earlier").await;
    let submit = c.call("session.submit").await;
    let earlier = input(&submit, "earlier", 9);
    c.event("main", earlier.clone());
    c.event("main", terminal("earlier", 10, "applied"));
    c.ok(&submit, inserted(&submit, earlier));
    assert_eq!(h.answer(3).await["result"]["messageId"], "earlier");
    c.event("main", turn("mine", 11, None));
    c.event("main", terminal("earlier", 12, "consumed"));
    c.event("main", turn("mine", 13, Some("done")));
    c.event("main", turn("other", 14, None));
    h.state("running").await;
    h.state("idle").await;
    h.state("running").await;
    h.request(4, "session/close", json!({"sessionId":"session"}))
        .await;
    c.directory("main").await;
    c.clients(2).await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":16,
        "turn":{"turnId":"other","ended":false,"sequence":14}}),
    )
    .await;
    let read = c.call("session.history").await;
    assert_eq!(read["params"]["after"], 14);
    c.ok(
        &read,
        page(
            16,
            json!([terminal("theirs", 15, "consumed"), model_start("other", 16)]),
        ),
    );
    timeout_at(c.deadline, async {
        tokio::select! {
            method=c.methods.recv()=>assert_eq!(method.as_deref(),Some("session.detach")),
            call=c.native.recv()=>panic!("unexpected stop {call:?}"),
        }
    })
    .await
    .unwrap();
    h.state("idle").await;
    assert_eq!(h.frame().await["result"], json!({}));
    h.request(5, "session/list", json!({})).await;
    let list = c.call("session.list").await;
    assert!(list["params"].get("includeClosed").is_none());
    c.ok(
        &list,
        json!([{"sessionId":"session","cwd":"/tmp","closed":false},
        {"sessionId":"gone","cwd":"/tmp","closed":true}]),
    );
    let listed = h.frame().await;
    assert_eq!(listed["result"]["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(listed["result"]["sessions"][0]["sessionId"], "session");
    h.finish().await;
}

#[tokio::test]
async fn shared_close_does_not_claim_an_existing_input() {
    for returned_by_submit in [false, true] {
        let (mut h, mut c) = open(true).await;
        h.prompt(3, "existing").await;
        if returned_by_submit {
            c.unseen().await;
            let submit = c.call("session.submit").await;
            c.ok(
                &submit,
                receipt("main", input(&submit, "old", 2), "released"),
            );
        } else {
            let lookup = c.call("session.input_lookup").await;
            c.ok(
                &lookup,
                accepted("main", input(&lookup, "old", 2), "released"),
            );
        }
        assert_eq!(h.answer(3).await["result"]["messageId"], "old");
        c.event("main", turn("other", 9, None));
        c.event("main", terminal("old", 10, "consumed"));
        h.state("running").await;
        h.request(4, "session/close", json!({"sessionId":"session"}))
            .await;
        c.directory("main").await;
        c.clients(2).await;
        timeout_at(c.deadline, async {
            tokio::select! {
                method=c.methods.recv()=>assert_eq!(method.as_deref(),Some("session.detach")),
                call=c.native.recv()=>panic!("unexpected ownership check {call:?}"),
            }
        })
        .await
        .unwrap();
        h.state("idle").await;
        assert_eq!(h.frame().await["result"], json!({}));
        h.finish().await;
    }
}

pub(super) fn changed(branch: &str, seq: u64) -> Value {
    json!({"id":format!("change-{seq}"),"sequence":seq,"create_at":1,"type":"branch","name":"default",
        "data":{"branch":branch,"source":{"kind":"user","operation_id":"op"}}})
}

#[tokio::test]
async fn overflowing_a_live_switch_refreshes_state_and_rechecks_queued_inputs() {
    let (mut h, mut c) = open(false).await;
    h.request(
        3,
        "session/resume",
        json!({"sessionId":"other","cwd":"/tmp"}),
    )
    .await;
    c.answer("session.attach", json!({"sequence":8})).await;
    c.directory("main").await;
    c.switched("main").await;
    h.state("idle").await;
    assert!(h.answer(3).await["result"].is_object());

    let frames = c.frames.clone();
    let notice = |branch: &str, event: Value| {
        frames
            .send(json!({"jsonrpc":"2.0","method":"session.event","params":{
                "sessionId":"other","branchId":branch,"event":event
            }}))
            .unwrap();
    };
    let mut queued = Vec::new();
    for (id, mid) in [(4, "released"), (5, "withdrawn")] {
        h.request(
            id,
            "session/prompt",
            json!({"sessionId":"other","prompt":[{"type":"text","text":mid}]}),
        )
        .await;
        let submit = c.call("session.submit").await;
        let event = input(&submit, mid, id + 5);
        notice("main", event.clone());
        queued.push((submit, event));
    }
    notice("main", changed("child", 11));
    let read = c.call("session.turn.get").await;
    assert_eq!(read["params"]["branchId"], "child");
    c.ok(
        &read,
        json!({"branchId":"child","through":8,"turn":{"sequence":8,"turnId":"old","ended":true}}),
    );
    let scan = c.latest_turn_scan(&read, 8).await;
    c.ok(&scan, page(8, json!([])));
    let stalled = c.call("session.branches").await;
    for (submit, event) in &queued {
        c.ok(submit, inserted(submit, event.clone()));
    }
    let released = terminal("released", 12, "applied");
    let withdrawn = terminal("withdrawn", 13, "deleted");
    notice("main", released);
    notice("main", withdrawn);
    for i in 0..64 {
        for n in 0..32 {
            let seq = 9 + i * 64 + n * 2;
            let mid = format!("past-{seq}");
            notice("child", message(&mid, seq));
            notice("child", terminal(&mid, seq + 1, "applied"));
        }
        let title = format!("title-{i}");
        let session = if i == 63 { "other" } else { "session" };
        c.frames
            .send(json!({"jsonrpc":"2.0","method":"session.notice","params":{
                "sessionId":session,"source":"SessionStore","kind":"title",
                "data":{"titleRevision":i+1,"title":title}
            }}))
            .unwrap();
        assert_eq!(update(&mut h, "session_info_update").await["title"], title);
    }
    prompt_and_cancel(&mut h, &mut c).await;
    c.ok(&stalled, json!({"defaultBranchId":"child","branches":[]}));
    let current = json!({"branchId":"child","through":4105,"turn":{"sequence":4105,"turnId":"live","ended":false}});
    let read = c.call("session.turn.get").await;
    assert_eq!(read["params"]["branchId"], "child");
    c.ok(&read, current.clone());
    let verify = c.call("session.branches").await;
    notice("child", message("live", 4106));
    notice("child", terminal("live", 4107, "applied"));
    c.ok(&verify, json!({"defaultBranchId":"child","branches":[]}));
    let running = update(&mut h, "state_update").await;
    assert_eq!(running["state"], "running");
    assert_eq!(update(&mut h, "user_message").await["messageId"], "live");
    reload_warning(&mut h).await;
    for _ in 0..2 {
        let check = c.call("session.input_lookup").await;
        let index = queued
            .iter()
            .position(|(_, event)| {
                event["data"]["submission_id"] == check["params"]["submissionId"]
            })
            .unwrap();
        let (_, event) = queued.remove(index);
        let released = event["id"] == "released";
        c.ok(
            &check,
            accepted("main", event, if released { "released" } else { "deleted" }),
        );
        let answer = h.frame().await;
        assert_eq!(answer["id"], if released { 4 } else { 5 }, "{answer}");
        if released {
            assert_eq!(answer["result"]["messageId"], "released");
        } else {
            assert_eq!(answer["error"]["code"], -32800);
        }
    }
    h.request(
        7,
        "session/resume",
        json!({"sessionId":"other","cwd":"/tmp"}),
    )
    .await;
    c.answer("session.attach", json!({"sequence":4107})).await;
    c.directory("child").await;
    assert_eq!(update(&mut h, "state_update").await, running);
    assert_eq!(h.frame().await["id"], 7);
    h.finish().await;
}

#[tokio::test]
async fn a_switch_over_the_byte_budget_uses_the_fresh_snapshot_cutoff() {
    let (mut h, mut c) = open(false).await;
    c.event("main", changed("child", 9));
    let read = c.call("session.turn.get").await;
    for mut event in [message("before", 1), terminal("before", 2, "applied")] {
        event["padding"] = json!("x".repeat(4 * 1024 * 1024));
        c.event("child", event);
    }
    c.ok(&read, json!({"branchId":"child","through":0,"turn":null}));
    c.directory("child").await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"child","through":3,"turn":{"sequence":3,"turnId":"new","ended":false}}),
    )
    .await;
    c.directory("child").await;
    assert_eq!(update(&mut h, "state_update").await["state"], "running");
    reload_warning(&mut h).await;
    h.cancel().await;
    let stop = c.call("session.stop").await;
    assert_eq!(stop["params"]["branchId"], "child");
    c.ok(&stop, json!({}));
    c.event("child", turn("new", 4, Some("cancelled")));
    assert_eq!(
        update(&mut h, "state_update").await["stopReason"],
        "cancelled"
    );
    h.finish().await;
}

async fn resume_after_ended_turn() -> (Harness, Controls, Value) {
    let (mut h, mut c) = initialized().await;
    h.request(
        2,
        "session/resume",
        json!({"sessionId":"session","cwd":"/tmp"}),
    )
    .await;
    c.answer("session.attach", json!({"sequence":14})).await;
    c.directory("main").await;
    let read = c.call("session.turn.get").await;
    c.ok(
        &read,
        json!({"branchId":"main","through":14,"turn":{"sequence":10,"turnId":"last","ended":true}}),
    );
    (h, c, read)
}

#[tokio::test]
async fn resume_discards_partial_compaction_when_the_previous_turn_is_too_large() {
    for partial in [
        None,
        Some(json!([compact_command(6)])),
        Some(json!([compact_command(6), compacting(7)])),
    ] {
        let (mut h, mut c, read) = resume_after_ended_turn().await;
        let failed = if let Some(events) = partial {
            let scan = c.latest_turn_scan(&read, 14).await;
            c.ok(
                &scan,
                json!({"through":14,"events":events,"nextAfter":7,"done":false}),
            );
            let next = c.call("session.history").await;
            assert_eq!(next["params"]["after"], 7);
            next
        } else {
            let latest = c.call("session.history").await;
            assert_eq!(latest["params"]["latestTurn"], true);
            latest
        };
        c.reject(&failed, "history_too_large");
        let tail = c.call("session.history").await;
        assert_eq!(
            tail["params"],
            json!({"sessionId":"session","branchId":"main","after":10,"through":14})
        );
        c.ok(&tail, page(14, json!([])));
        c.directory("main").await;
        assert!(h.state("idle").await.get("stopReason").is_none());
        assert!(h.answer(2).await["result"].is_object());

        h.unkeyed(3, "/compact").await;
        let compact = c.call("session.context.compact").await;
        h.answer(3).await;
        h.state("running").await;
        h.cancel().await;
        assert!(collect_stops(&mut h, &mut c, 4).await.is_empty());
        c.event("main", compact_command(15));
        assert_eq!(collect_stops(&mut h, &mut c, 6).await, ["main"]);
        c.event("main", cancelled_before_start(16, 15));
        c.reject(&compact, "compaction_cancelled");
        assert_eq!(h.state("idle").await["stopReason"], "cancelled");
        h.finish().await;
    }
}

#[tokio::test]
async fn resume_reports_other_history_errors_and_oversized_current_work() {
    for current in [false, true] {
        let (mut h, mut c, read) = resume_after_ended_turn().await;
        let scan = c.latest_turn_scan(&read, 14).await;
        let (request, error) = if current {
            c.ok(
                &scan,
                json!({"through":14,"events":[turn("last",10,Some("done"))],
                "nextAfter":10,"done":false}),
            );
            let tail = c.call("session.history").await;
            assert_eq!(tail["params"]["after"], 10);
            (tail, "history_too_large")
        } else {
            (scan, "storage_failed")
        };
        c.reject(&request, error);
        assert_eq!(c.next_method().await, "session.detach");
        assert_eq!(h.answer(2).await["error"]["data"]["nativeAppError"], error);
        h.finish().await;
    }
}

#[tokio::test]
async fn live_and_offline_switches_adopt_old_compaction_and_background_before_cancel() {
    for disconnected in [false, true] {
        let (mut h, mut c) = initialized_with(Daemon::CloseCommands).await;
        let first = begin(&mut h, &mut c, 2).await;
        c.ok(&first, page(8, json!([])));
        c.answer(
            "session.exec.pending",
            json!({"branchId":"main","through":8,"tasks":[]}),
        )
        .await;
        c.directory("main").await;
        update(&mut h, "replay_complete").await;
        h.state("idle").await;
        h.answer(2).await;
        c.event("main", turn("old", 9, None));
        h.state("running").await;
        let queued_sid = if disconnected {
            c.frames.send(json!("fixture")).unwrap();
            c.answer("session.attach", json!({"sequence":12})).await;
            c.directory("child").await;
            None
        } else {
            h.unkeyed(3, "queued").await;
            let submit = c.call("session.submit").await;
            let queued = input(&submit, "queued", 10);
            c.event("main", queued.clone());
            c.ok(&submit, inserted(&submit, queued));
            c.event("main", changed("middle", 11));
            c.answer(
                "session.turn.get",
                json!({"branchId":"middle","through":1,
                "turn":{"sequence":1,"turnId":"skipped","ended":false}}),
            )
            .await;
            c.answer("session.exec.pending", tasks("middle", 1)).await;
            let stale = c.call("session.branches").await;
            c.event("main", changed("child", 12));
            c.ok(&stale, json!({"defaultBranchId":"middle","branches":[]}));
            Some(submit["params"]["submissionId"].clone())
        };
        let current = c.call("session.turn.get").await;
        assert_eq!(current["params"]["branchId"], "child");
        c.ok(&current,json!({"branchId":"child","through":43,"turn":{"sequence":10,"turnId":"last","ended":true}}));
        let scan = c.latest_turn_scan(&current, 43).await;
        let start = if disconnected { 8 } else { 11 };
        let events = if disconnected {
            json!([
                compact_command(7),
                compacting(start),
                interrupt(9),
                turn("last", 10, Some("cancelled"))
            ])
        } else {
            json!([compacting(start)])
        };
        c.ok(
            &scan,
            json!({"through":43,"events":events,"nextAfter":12,"done":false}),
        );
        let last = c.call("session.history").await;
        assert_eq!(last["params"]["after"], 12);
        c.ok(&last, page(43, json!([])));
        let pending = c.call("session.exec.pending").await;
        assert_eq!(pending["params"]["through"], 43);
        c.ok(&pending, tasks("child", 43));
        let verify = c.call("session.branches").await;
        h.cancel().await;
        if let Some(sid) = queued_sid {
            let withdraw = c.stop_submission().await;
            assert_eq!(withdraw["params"]["submissionId"], sid);
            c.ok(&withdraw, withdrawn(13));
            assert_eq!(h.answer(3).await["error"]["code"], -32800);
        }
        h.barrier(&mut c, 5).await;
        c.event("child", message("held", 44));
        c.event("child", terminal("held", 45, "applied"));
        c.ok(&verify, json!({"defaultBranchId":"child","branches":[]}));
        let idle = h.state("idle").await;
        assert_eq!(idle["stopReason"], "error");
        let tool = update(&mut h, "tool_call_update").await;
        assert_eq!(tool["status"], "in_progress");
        let adopted = update(&mut h, "compaction_update").await;
        assert_eq!(adopted["status"], "in_progress");
        let running = update(&mut h, "state_update").await;
        assert_eq!(running["state"], "running");
        assert_eq!(running["background"][0]["toolCallId"], tool["toolCallId"]);
        let config = update(&mut h, "config_option_update").await;
        assert_eq!(config["configOptions"][0]["currentValue"], "full-access");
        assert_eq!(update(&mut h, "user_message").await["messageId"], "held");
        h.barrier(&mut c, 6).await;
        h.cancel().await;
        let stop = c.call("session.stop").await;
        assert_eq!(stop["params"]["branchId"], "child");
        c.event("child", compacted(46, start, "cancelled"));
        c.ok(&stop, json!({}));
        assert_eq!(h.state("idle").await["stopReason"], "cancelled");
        h.finish().await;
    }
}

#[tokio::test]
async fn reconnect_recovers_a_compaction_that_began_and_left_the_window_offline() {
    let (mut h, mut c) = open(false).await;
    c.frames.send(json!("fixture")).unwrap();
    c.answer("session.attach", json!({"sequence":60})).await;
    c.directory("main").await;
    let gap = c.call("session.history").await;
    assert_eq!(gap["params"]["after"], 8);
    c.ok(&gap, page(60, json!([compacting(9)])));
    h.state("running").await;
    h.cancel().await;
    c.answer("session.stop", json!({})).await;
    c.event("main", compacted(61, 9, "cancelled"));
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    h.finish().await;
}

#[tokio::test]
async fn close_rechecks_exclusivity_after_the_directory_and_before_stopping_work() {
    for late in [false, true] {
        let (mut h, mut c) = open(false).await;
        h.request(3, "session/close", json!({"sessionId":"session"}))
            .await;
        c.directory("main").await;
        if late {
            c.clients(1).await;
        }
        c.event("main", turn("other", 9, None));
        c.clients(2).await;
        tokio::select! {
            method=c.methods.recv()=>assert_eq!(method.as_deref(),Some("session.detach")),
            call=c.native.recv()=>panic!("unexpected stop {call:?}"),
        }
        assert_eq!(h.answer(3).await["result"], json!({}));
        h.finish().await;
    }
}

#[tokio::test]
async fn external_close_settles_waiting_and_sent_closes_before_queued_resume() {
    for sent in [false, true] {
        let (mut h, mut c) = open(false).await;
        let switch = if sent {
            None
        } else {
            c.event("main", changed("child", 9));
            Some(c.call("session.turn.get").await)
        };
        h.request(3, "session/close", json!({"sessionId":"session"}))
            .await;
        let directory = if sent {
            Some(c.call("session.branches").await)
        } else {
            None
        };
        h.request(4, "session/resume", replay()).await;
        h.barrier(&mut c, 5).await;
        c.frames
            .send(
                json!({"jsonrpc":"2.0","method":"session.closed","params":{"sessionId":"session"}}),
            )
            .unwrap();
        let close = h.frame().await;
        if let Some(directory) = directory {
            c.ok(&directory, json!({"branches":[]}));
        }
        assert_eq!(close["id"], 3);
        assert_eq!(close["result"], json!({}));
        let attach = c.call("session.attach").await;
        c.reject(&attach, "session_closed");
        let resume = h.frame().await;
        assert_eq!(resume["id"], 4);
        assert_eq!(resume["error"]["code"], -32002);
        if let Some(switch) = switch {
            c.reject(&switch, "session_closed");
        }
        h.barrier(&mut c, 6).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn failed_close_follows_the_last_default_announced_during_shutdown() {
    let (mut h, mut c) = open(false).await;
    h.request(3, "session/close", json!({"sessionId":"session"}))
        .await;
    c.directory("main").await;
    let count = c.call("session.list").await;
    c.event("main", changed("middle", 9));
    c.event("main", changed("child", 10));
    c.reject(&count, "busy");
    assert_eq!(h.answer(3).await["error"]["code"], -32001);
    c.directory("child").await;
    let read = c.call("session.turn.get").await;
    assert_eq!(read["params"]["branchId"], "child");
    c.ok(
        &read,
        json!({"branchId":"child","through":3,"turn":{"sequence":3,"turnId":"live","ended":false}}),
    );
    c.directory("child").await;
    h.state("running").await;
    reload_warning(&mut h).await;
    c.event("main", message("wrong", 11));
    c.event("main", terminal("wrong", 12, "applied"));
    c.event("child", message("right", 4));
    c.event("child", terminal("right", 5, "applied"));
    assert_eq!(update(&mut h, "user_message").await["messageId"], "right");
    h.finish().await;
}

#[tokio::test]
async fn reconnect_adopts_new_work_even_if_the_default_switches_back() {
    let (mut h, mut c) = open(false).await;
    c.frames.send(json!("fixture")).unwrap();
    c.answer("session.attach", json!({"sequence":9})).await;
    c.directory("child").await;
    let first = c.call("session.turn.get").await;
    assert_eq!(first["params"]["branchId"], "child");
    c.ok(&first, json!({"branchId":"child","through":0,"turn":null}));
    c.directory("main").await;
    let next = c.call("session.turn.get").await;
    assert_eq!(next["params"]["branchId"], "main");
    h.cancel().await;
    h.barrier(&mut c, 3).await;
    c.ok(&next,json!({"branchId":"main","through":12,"turn":{"sequence":12,"turnId":"offline","ended":false}}));
    c.directory("main").await;
    h.state("running").await;
    h.barrier(&mut c, 4).await;
    h.cancel().await;
    let stop = c.call("session.stop").await;
    assert_eq!(stop["params"]["branchId"], "main");
    c.ok(&stop, json!({}));
    c.event("main", turn("offline", 13, Some("cancelled")));
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    h.finish().await;
}

#[tokio::test]
async fn detach_can_outlive_shutdown_and_retry_after_the_last_client_is_gone() {
    for retry in [false, true] {
        let (mut h, mut c) = initialized_with(Daemon::HoldFirstDetach).await;
        h.request(2, "session/new", json!({"cwd":"/tmp"})).await;
        c.answer("session.create", json!({"sessionId":"session"}))
            .await;
        c.attach("main").await;
        h.reply(2).await;
        h.request(3, "session/close", json!({"sessionId":"session"}))
            .await;
        c.directory("main").await;
        c.clients(1).await;
        c.clients(1).await;
        for method in ["session.stop", "session.idle", "session.idle"] {
            c.answer(method, json!({})).await;
        }
        let detach = c.call("session.detach").await;
        h.request(4, "session/resume", replay()).await;
        h.barrier(&mut c, 5).await;
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(31)).await;
        tokio::time::resume();
        let mut timed_out = Vec::new();
        for _ in 0..2 {
            let f = h.frame().await;
            assert_eq!(f["error"]["code"], -32001, "{f}");
            timed_out.push(f["id"].as_u64().unwrap());
        }
        timed_out.sort();
        assert_eq!(timed_out, [3, 4]);
        h.request(6, "session/close", json!({"sessionId":"session"}))
            .await;
        h.barrier(&mut c, 7).await;
        if retry {
            c.reject(&detach, "failed");
            assert_eq!(h.answer(6).await["error"]["code"], -32001);
            h.request(8, "session/close", json!({"sessionId":"session"}))
                .await;
            c.directory("main").await;
            c.clients(0).await;
            assert_eq!(c.next_method().await, "session.detach");
            assert_eq!(h.answer(8).await["result"], json!({}));
        } else {
            c.ok(&detach, json!({}));
            assert_eq!(h.answer(6).await["result"], json!({}));
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn failed_replay_preserves_the_entire_message_and_appends_each_live_character_once() {
    for fail_after_message in [false, true] {
        let (mut h, mut c) = initialized_with(Daemon::CloseCommands).await;
        let first = begin(&mut h, &mut c, 2).await;
        c.ok(&first, page(8, json!([])));
        c.answer(
            "session.exec.pending",
            json!({"branchId":"main","through":8,"tasks":[]}),
        )
        .await;
        c.directory("main").await;
        update(&mut h, "replay_complete").await;
        h.state("idle").await;
        h.answer(2).await;
        c.event("main", delta(9, "text", "A"));
        c.event("main", delta(10, "text", "B"));
        for part in ["A", "B"] {
            assert_eq!(
                update(&mut h, "agent_message_chunk").await["content"]["text"],
                part
            );
        }
        let first = begin(&mut h, &mut c, 3).await;
        c.event("main", delta(11, "text", "C"));
        c.ok(
            &first,
            json!({"events":[delta(9,"text","A")],"through":11,"nextAfter":9,"done":false}),
        );
        let second = c.call("session.history").await;
        if fail_after_message {
            c.ok(
                &second,
                page(11, json!([delta(10, "text", "B"), delta(11, "text", "C")])),
            );
            let message = update(&mut h, "agent_message").await;
            assert_eq!(message["messageId"], "r");
            assert_eq!(message["content"][0]["text"], "ABC");
            let pending = c.call("session.exec.pending").await;
            c.reject(&pending, "failed");
        } else {
            c.reject(&second, "failed");
        }
        assert_eq!(h.frame().await["error"]["code"], -32001);
        if !fail_after_message {
            assert_eq!(
                update(&mut h, "agent_message_chunk").await["content"]["text"],
                "C"
            );
        }
        c.event("main", delta(12, "text", "D"));
        assert_eq!(
            update(&mut h, "agent_message_chunk").await["content"]["text"],
            "D"
        );
        h.finish().await;
    }
}

#[tokio::test]
async fn live_resume_without_history_keeps_input_and_refreshes_each_background_item() {
    let (mut h, mut c) = open(false).await;
    c.event("main",json!({"sequence":9,"create_at":1,"type":"exec","name":"started",
        "data":{"turn_id":"t","request_id":"r","call_id":"call","task_id":"task","description":"build","output_path":""}}));
    let task = update(&mut h, "tool_call_update").await;
    h.state("idle").await;
    for id in [3, 4] {
        h.request(
            id,
            "session/resume",
            json!({"sessionId":"session","cwd":"/tmp"}),
        )
        .await;
        c.answer("session.attach", json!({"sequence":9})).await;
        let tree = c.call("session.branches").await;
        if id == 3 {
            c.event("main", message("question", 10));
            c.event("main", terminal("question", 11, "applied"));
            c.event("main", turn("other", 12, None));
        }
        c.ok(&tree,json!({"defaultBranchId":"main","branches":[{"branchId":"main","head":12,"state":"open"}]}));
        assert_eq!(update(&mut h, "tool_call_update").await, task);
        if id == 3 {
            assert_eq!(
                update(&mut h, "user_message").await["messageId"],
                "question"
            );
        }
        let state = update(&mut h, "state_update").await;
        assert_eq!(state["state"], "running");
        assert_eq!(state["background"][0]["toolCallId"], task["toolCallId"]);
        assert_eq!(h.frame().await["id"], id);
    }
    h.finish().await;
}

fn policy(preset: &str) -> Value {
    json!({"version":1,"policy":{"preset":preset}})
}

fn permission(seq: u64, preset: &str) -> Value {
    json!({"id":format!("mode-{seq}"),"sequence":seq,"create_at":1,
        "type":"permission","name":"changed","data":{"policy":{"preset":preset}}})
}

async fn config_page(h: &mut Harness, c: &mut Controls, id: u64) -> Value {
    h.request(id, "session/resume", replay()).await;
    c.answer("session.attach", json!({"sequence":8})).await;
    c.directory("main").await;
    c.answer("session.permission.get", policy("read-only"))
        .await;
    c.call("session.history").await
}

async fn configured_session() -> (Harness, Controls) {
    let (mut h, mut c) = initialized_with(Daemon::ResumeConfig).await;
    let first = config_page(&mut h, &mut c, 2).await;
    c.event("main", permission(9, "full-access"));
    c.ok(&first, page(9, json!([permission(9, "full-access")])));
    c.answer("session.permission.get", policy("full-access"))
        .await;
    c.directory("main").await;
    update(&mut h, "replay_complete").await;
    update(&mut h, "state_update").await;
    let response = h.frame().await;
    assert_eq!(
        response["result"]["configOptions"][0]["currentValue"], "full-access",
        "{response}"
    );
    (h, c)
}

#[tokio::test]
async fn resume_applies_its_own_mode_after_older_held_permissions_without_skipping_input() {
    let (mut h, mut c) = configured_session().await;
    h.request(
        3,
        "session/resume",
        json!({"sessionId":"session","cwd":"/tmp",
        "configOptions":[{"configId":"mode","type":"id","value":"read-only"}]}),
    )
    .await;
    c.answer("session.attach", json!({"sequence":9})).await;
    c.directory("main").await;
    c.event("main", permission(10, "full-access"));
    c.event("main", message("kept", 11));
    c.event("main", terminal("kept", 12, "applied"));
    for _ in 0..2 {
        c.answer("session.permission.get", policy("full-access"))
            .await;
    }
    let change = c.call("session.permission.update").await;
    assert_eq!(change["params"]["policy"]["preset"], "read-only");
    c.ok(&change, json!({}));
    c.answer("session.permission.get", policy("read-only"))
        .await;
    c.answer(
        "session.branches",
        json!({"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":13}]}),
    )
    .await;
    c.answer("session.permission.get", policy("read-only"))
        .await;
    assert_eq!(update(&mut h, "user_message").await["messageId"], "kept");
    update(&mut h, "state_update").await;
    let response = h.frame().await;
    assert_eq!(
        response["result"]["configOptions"][0]["currentValue"], "read-only",
        "{response}"
    );
    h.finish().await;
}

#[tokio::test]
async fn concurrent_configuration_answers_immediately_and_notifies_once_after_replay_or_error() {
    for failed in [false, true] {
        let (mut h, mut c) = configured_session().await;
        let first = config_page(&mut h, &mut c, 3).await;
        h.request(
            4,
            "session/set_config_option",
            json!({"sessionId":"session","configId":"mode","type":"id","value":"read-only"}),
        )
        .await;
        c.answer("session.permission.get", policy("full-access"))
            .await;
        c.answer("session.permission.update", json!({})).await;
        c.answer("session.permission.get", policy("read-only"))
            .await;
        let reply = h.frame().await;
        assert_eq!(reply["id"], 4);
        assert_eq!(
            reply["result"]["configOptions"][0]["currentValue"],
            "read-only"
        );
        c.event("main", permission(10, "read-only"));
        c.event("main", permission(11, "workspace-write"));
        if failed {
            c.reject(&first, "failed");
            assert_eq!(h.frame().await["error"]["code"], -32001);
        } else {
            c.ok(&first, page(9, json!([])));
            c.answer("session.permission.get", policy("full-access"))
                .await;
            c.directory("main").await;
            update(&mut h, "replay_complete").await;
        }
        let options = update(&mut h, "config_option_update").await;
        assert_eq!(
            options["configOptions"][0]["currentValue"],
            "workspace-write"
        );
        if !failed {
            update(&mut h, "state_update").await;
            assert_eq!(
                h.frame().await["result"]["configOptions"],
                options["configOptions"]
            );
        }
        h.request(5, "session/list", json!({})).await;
        c.answer("session.list", json!([])).await;
        assert_eq!(h.frame().await["id"], 5);
        h.finish().await;
    }
}

async fn held_images(count: u64) -> (Harness, Controls) {
    let (mut h, mut c) = initialized().await;
    let first = begin(&mut h, &mut c, 2).await;
    for n in 0..count {
        let mid = format!("image-{n}");
        c.event("main", image(&mid, 1 + n * 2));
        c.event("main", terminal(&mid, 2 + n * 2, "applied"));
    }
    c.ok(&first, page(0, json!([])));
    c.directory("main").await;
    update(&mut h, "replay_complete").await;
    for n in 0..count {
        let message = update(&mut h, "user_message").await;
        assert_eq!(message["messageId"], format!("image-{n}"));
        assert_eq!(message["content"][0]["text"], "[Loading image…]");
    }
    update(&mut h, "state_update").await;
    assert_eq!(h.frame().await["id"], 2);
    (h, c)
}

#[tokio::test]
async fn external_close_during_replay_keeps_completed_image_updates_in_order() {
    let (mut h, mut c) = held_images(2).await;
    let image = c.call("attachment.read").await;
    let read = begin(&mut h, &mut c, 3).await;
    c.event("main", turn("t", 5, None));
    h.barrier(&mut c, 4).await;
    c.reject(&image, "storage_failed");
    let _unfinished = c.call("attachment.read").await;
    c.event("main", delta(6, "text", "last"));
    c.event("main", turn("t", 7, Some("done")));
    h.barrier(&mut c, 5).await;
    c.reject(&read, "session_closed");
    let error = h.frame().await;
    assert_eq!(error["id"], 3, "{error}");
    assert_eq!(error["error"]["code"], -32002);
    assert_eq!(update(&mut h, "state_update").await["state"], "running");
    let replacement = update(&mut h, "user_message").await;
    assert_eq!(replacement["messageId"], image["params"]["fileId"]);
    assert_eq!(
        update(&mut h, "agent_message_chunk").await["content"]["text"],
        "last"
    );
    assert_eq!(
        update(&mut h, "state_update").await["stopReason"],
        "end_turn"
    );
    h.finish().await;
}

#[tokio::test]
async fn live_image_reads_allow_listing_and_defer_replacements_until_replay_fails() {
    let (mut h, mut c) = held_images(2).await;
    let read = c.call("attachment.read").await;
    h.barrier(&mut c, 3).await;
    let first = begin(&mut h, &mut c, 4).await;
    c.reject(&read, "storage_failed");
    let second = c.call("attachment.read").await;
    c.reject(&second, "storage_failed");
    h.request(5, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    assert_eq!(h.frame().await["id"], 5);
    c.reject(&first, "failed");
    assert_eq!(h.frame().await["error"]["code"], -32001);
    let mut ids = std::collections::HashSet::from(["image-0", "image-1"]);
    for _ in 0..2 {
        let image = update(&mut h, "user_message").await;
        assert!(ids.remove(image["messageId"].as_str().unwrap()));
        assert_eq!(
            image["content"][0]["text"],
            "[Image omitted: the stored file could not be read.]"
        );
    }
    h.finish().await;
}

#[tokio::test]
async fn replayed_images_supersede_old_reads_even_if_the_next_page_fails() {
    for fail in [false, true] {
        let (mut h, mut c) = held_images(1).await;
        let old = c.call("attachment.read").await;
        let first = begin(&mut h, &mut c, 3).await;
        c.ok(&first, json!({"through":3,"events":[image("image-0",1),terminal("image-0",2,"applied")],"done":false,"nextAfter":2}));
        c.answer("attachment.read", json!({"data":"YWJj","eof":false}))
            .await;
        c.answer("attachment.read", json!({"data":"","eof":true}))
            .await;
        let hydrated = update(&mut h, "user_message").await;
        assert_eq!(hydrated["content"][0]["data"], "YWJj");
        let second = c.call("session.history").await;
        if fail {
            c.reject(&second, "failed");
            assert_eq!(h.frame().await["error"]["code"], -32001);
        } else {
            c.ok(&second, page(3, json!([])));
            c.directory("main").await;
            update(&mut h, "replay_complete").await;
            h.state("idle").await;
            assert_eq!(h.frame().await["id"], 3);
        }
        c.reject(&old, "storage_failed");
        c.event("main", image("latest", 4));
        c.event("main", terminal("latest", 5, "applied"));
        assert_eq!(update(&mut h, "user_message").await["messageId"], "latest");
        let next = c.call("attachment.read").await;
        assert_eq!(next["params"]["fileId"], "latest");
        c.reject(&next, "storage_failed");
        assert_eq!(update(&mut h, "user_message").await["messageId"], "latest");
        h.finish().await;
    }
}

#[tokio::test]
async fn switching_branches_discards_live_image_reads_from_the_previous_view() {
    let (mut h, mut c) = held_images(1).await;
    let old = c.call("attachment.read").await;
    c.event("main", changed("child", 9));
    c.answer(
        "session.turn.get",
        json!({"branchId":"child","through":3,"turn":{"turnId":"live","ended":false,"sequence":3}}),
    )
    .await;
    c.directory("child").await;
    h.state("running").await;
    reload_warning(&mut h).await;
    c.reject(&old, "storage_failed");
    c.event("child", image("child-image", 4));
    c.event("child", terminal("child-image", 5, "applied"));
    assert_eq!(
        update(&mut h, "user_message").await["messageId"],
        "child-image"
    );
    let read = c.call("attachment.read").await;
    assert_eq!(read["params"]["fileId"], "child-image");
    c.reject(&read, "storage_failed");
    assert_eq!(
        update(&mut h, "user_message").await["messageId"],
        "child-image"
    );
    h.finish().await;
}

#[tokio::test]
async fn a_detached_session_drops_image_replacements_even_after_reopening() {
    let (mut h, mut c) = held_images(1).await;
    let read = c.call("attachment.read").await;
    h.request(3, "session/close", json!({"sessionId":"session"}))
        .await;
    c.directory("main").await;
    c.clients(2).await;
    assert_eq!(c.next_method().await, "session.detach");
    assert_eq!(h.frame().await["id"], 3);
    let first = begin(&mut h, &mut c, 4).await;
    c.reject(&read, "storage_failed");
    c.ok(&first, page(2, json!([])));
    c.directory("main").await;
    update(&mut h, "replay_complete").await;
    update(&mut h, "state_update").await;
    assert_eq!(h.frame().await["id"], 4);
    h.request(5, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    assert_eq!(h.frame().await["id"], 5);
    h.finish().await;
}

#[tokio::test]
async fn live_images_wait_for_encoded_output_room_and_keep_oversized_placeholders() {
    let (mut h, mut c) = held_images(6).await;
    let data = "AAAA".repeat(1_100_000);
    let mut ids = std::collections::HashSet::new();
    let mut oversized = None;
    for i in 0..6 {
        let read = c.call("attachment.read").await;
        let id = read["params"]["fileId"].as_str().unwrap().to_owned();
        assert!(ids.insert(id.clone()));
        if i == 5 {
            c.reject(&read, "storage_failed");
            break;
        }
        let blocks = if i == 4 {
            oversized = Some(id);
            4
        } else {
            1
        };
        c.ok(&read, json!({"data":data,"eof":false}));
        for _ in 1..blocks {
            c.answer("attachment.read", json!({"data":data,"eof":false}))
                .await;
        }
        c.answer("attachment.read", json!({"data":"","eof":true}))
            .await;
        if i == 2 {
            for _ in 0..2 {
                let message = update(&mut h, "user_message").await;
                assert!(ids.remove(message["messageId"].as_str().unwrap()));
                assert_eq!(
                    message["content"][0]["data"].as_str().unwrap().len(),
                    data.len()
                );
            }
        }
    }
    for _ in 0..2 {
        let message = update(&mut h, "user_message").await;
        assert!(ids.remove(message["messageId"].as_str().unwrap()));
        assert_eq!(
            message["content"][0]["data"].as_str().unwrap().len(),
            data.len()
        );
    }
    let omitted = update(&mut h, "user_message").await;
    assert!(ids.remove(omitted["messageId"].as_str().unwrap()));
    assert!(
        omitted["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("omitted")
    );
    assert_eq!(ids.into_iter().next(), oversized);
    h.request(3, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    assert_eq!(h.frame().await["id"], 3);
    h.finish().await;
}

#[tokio::test]
async fn failed_close_rechecks_a_switch_that_started_before_shutdown() {
    for current in ["child", "main"] {
        let (mut h, mut c) = open(false).await;
        c.event("main", changed("child", 9));
        let switch = c.call("session.turn.get").await;
        h.request(3, "session/close", json!({"sessionId":"session"}))
            .await;
        h.barrier(&mut c, 4).await;
        c.reject(&switch, "busy");
        c.directory("child").await;
        let count = c.call("session.list").await;
        c.reject(&count, "busy");
        assert_eq!(h.frame().await["error"]["code"], -32001);
        c.event("main", message("wrong", 10));
        c.event("main", terminal("wrong", 11, "applied"));
        c.directory(current).await;
        let read = c.call("session.turn.get").await;
        assert_eq!(read["params"]["branchId"], current);
        c.ok(&read,json!({"branchId":current,"through":12,"turn":{"turnId":"live","sequence":12,"ended":false}}));
        c.directory(current).await;
        assert_eq!(update(&mut h, "state_update").await["state"], "running");
        reload_warning(&mut h).await;
        c.event(current, message("right", 13));
        c.event(current, terminal("right", 14, "applied"));
        assert_eq!(update(&mut h, "user_message").await["messageId"], "right");
        h.finish().await;
    }
}

#[tokio::test]
async fn live_resume_rejects_a_default_change_before_reporting_permissions() {
    let (mut h, mut c) = configured_session().await;
    h.request(3,"session/resume",json!({"sessionId":"session","cwd":"/tmp","configOptions":[{"configId":"mode","type":"id","value":"read-only"}]})).await;
    c.answer("session.attach", json!({"sequence":9})).await;
    c.directory("main").await;
    for _ in 0..2 {
        c.answer("session.permission.get", policy("full-access"))
            .await;
    }
    c.answer("session.permission.update", json!({})).await;
    c.answer("session.permission.get", policy("read-only"))
        .await;
    c.directory("main").await;
    let refresh = c.call("session.permission.get").await;
    c.event("main", changed("child", 12));
    h.barrier(&mut c, 4).await;
    c.ok(&refresh, policy("read-only"));
    let response = h.frame().await;
    assert_eq!(response["id"], 3, "{response}");
    assert_eq!(response["error"]["code"], -32001);
    c.answer("session.permission.get", policy("full-access"))
        .await;
    let read = c.call("session.turn.get").await;
    assert_eq!(read["params"]["branchId"], "child");
    c.ok(
        &read,
        json!({"branchId":"child","through":1,"turn":{"sequence":1,"turnId":"live","ended":false}}),
    );
    c.answer("session.permission.get", policy("full-access"))
        .await;
    c.directory("child").await;
    assert_eq!(update(&mut h, "state_update").await["state"], "running");
    h.finish().await;
}

#[tokio::test]
async fn replay_resets_progress_that_has_not_been_committed_yet() {
    let (mut h, mut c) = open(false).await;
    let progress = || {
        json!({"jsonrpc":"2.0","method":"session.model.progress","params":{
            "sessionId":"session","branchId":"main","requestId":"r","text":"A","textOffset":0,"thinking":"","thinkingOffset":0
        }})
    };
    c.event("main", turn("t", 9, None));
    h.state("running").await;
    c.frames.send(progress()).unwrap();
    let start = update(&mut h, "agent_message_chunk").await;
    assert_eq!(start["messageId"], "r");
    assert_eq!(start["content"]["text"], "A");
    let first = begin(&mut h, &mut c, 3).await;
    c.frames.send(progress()).unwrap();
    c.ok(&first, page(9, json!([turn("t", 9, None)])));
    c.directory("main").await;
    update(&mut h, "replay_complete").await;
    let reset = update(&mut h, "agent_message").await;
    assert_eq!(reset["messageId"], "r");
    assert_eq!(reset["content"], json!([]));
    assert_eq!(update(&mut h, "agent_message_chunk").await, start);
    h.state("running").await;
    assert!(h.frame().await["result"].is_object());
    c.event("main", delta(10, "text", "AB"));
    let end = update(&mut h, "agent_message_chunk").await;
    assert_eq!(end["messageId"], "r");
    assert_eq!(end["content"]["text"], "B");
    h.finish().await;
}

#[tokio::test]
async fn replay_keeps_the_first_appearance_of_each_message_across_pages() {
    let (mut h, mut c) = initialized().await;
    let first = begin(&mut h, &mut c, 2).await;
    let mut added = message("added", 3);
    added["data"]["mode"] = json!("append");
    let mut applied = terminal("added", 4, "applied");
    applied["data"]["mode"] = json!("append");
    c.ok(&first,json!({"events":[turn("t",1,None),delta(2,"text","First"),added,applied],"through":6,"nextAfter":4,"done":false}));
    c.answer(
        "session.history",
        page(
            6,
            json!([delta(5, "thinking", "why"), delta(6, "text", "Last")]),
        ),
    )
    .await;
    c.directory("main").await;
    let answer = update(&mut h, "agent_message").await;
    assert_eq!(answer["messageId"], "r");
    assert_eq!(answer["content"][0]["text"], "FirstLast");
    assert_eq!(update(&mut h, "user_message").await["messageId"], "added");
    assert_eq!(
        update(&mut h, "agent_thought").await["messageId"],
        "thought:r"
    );
    update(&mut h, "replay_complete").await;
    h.state("running").await;
    h.answer(2).await;
    h.finish().await;
}

#[tokio::test]
async fn replay_limits_the_combined_size_of_interleaved_messages() {
    let (mut h, mut c) = initialized().await;
    let mut read = begin(&mut h, &mut c, 2).await;
    let part = "a".repeat(3 * 1024 * 1024);
    for seq in 1..=6 {
        let name = if seq % 2 == 0 { "thinking" } else { "text" };
        c.ok(
            &read,
            json!({"through":6,"events":[delta(seq,name,&part)],"nextAfter":seq,"done":seq==6}),
        );
        if seq != 6 {
            read = c.call("session.history").await;
        }
    }
    let e = h.frame().await;
    assert_eq!(e["error"]["code"], -32001);
    assert_eq!(e["id"], 2);
    assert_eq!(c.next_method().await, "session.detach");
    h.barrier(&mut c, 3).await;
    h.finish().await;
}

#[tokio::test]
async fn buffered_images_share_the_live_notice_budget_without_losing_the_triggering_frame() {
    let (mut h, mut c) = held_images(1).await;
    let read = c.call("attachment.read").await;
    let first = begin(&mut h, &mut c, 3).await;
    let data = "AAAA".repeat(1_100_000);
    let mut notice = message("large", 3);
    notice["data"]["user"]["content"][0]["text"] = json!("x".repeat(4 * 1024 * 1024));
    c.event("main", notice);
    h.barrier(&mut c, 4).await;
    c.ok(&read, json!({"data":data,"eof":false}));
    c.answer("attachment.read", json!({"data":"","eof":true}))
        .await;
    let error = h.frame().await;
    assert_eq!(error["id"], 3);
    assert_eq!(error["error"]["code"], -32001);
    let image = update(&mut h, "user_message").await;
    assert_eq!(image["messageId"], "image-0");
    assert_eq!(
        image["content"][0]["data"].as_str().unwrap().len(),
        data.len()
    );
    c.reject(&first, "failed");
    h.request(5, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    assert_eq!(h.frame().await["id"], 5);
    h.finish().await;
}

#[tokio::test]
async fn shared_close_waits_for_the_receipt_and_tracks_edits() {
    for inserted_here in [true, false] {
        let (mut h, mut c) = open(false).await;
        h.prompt(3, "mine").await;
        c.unseen().await;
        let submit = c.call("session.submit").await;
        let e = input(&submit, "own", 9);
        c.event("main", e.clone());
        c.event("main", replaced("own", "edit", 10));
        c.event("main", message("edit", 11));
        c.event("main", terminal("edit", 12, "applied"));
        c.event("main", turn("mine", 13, None));
        c.event("main", terminal("edit", 14, "consumed"));
        c.event("main", model_start("mine", 15));
        assert_eq!(h.answer(3).await["result"]["messageId"], "edit");
        h.state("running").await;
        h.request(4, "session/close", json!({"sessionId":"session"}))
            .await;
        h.barrier(&mut c, 5).await;
        let mut result = inserted(&submit, e);
        result["inserted"] = json!(inserted_here);
        c.ok(&submit, result);
        c.directory("main").await;
        c.clients(2).await;
        if inserted_here {
            c.answer("session.turn.get",json!({"branchId":"main","through":15,"turn":{"turnId":"mine","sequence":13,"ended":false}})).await;
            c.answer(
                "session.history",
                page(
                    15,
                    json!([terminal("edit", 14, "consumed"), model_start("mine", 15)]),
                ),
            )
            .await;
            c.answer("session.stop", json!({})).await;
        }
        assert_eq!(c.next_method().await, "session.detach");
        h.state("idle").await;
        assert_eq!(h.answer(4).await["result"], json!({}));
        h.finish().await;
    }
}

async fn submit_then_cancel_or_close(mut h: Harness, mut c: Controls, seq: u64, close: bool) {
    assert!(collect_stops(&mut h, &mut c, 6).await.is_empty());
    h.unkeyed(8, "following").await;
    let next = c.queued("following", seq).await;
    h.barrier(&mut c, 9).await;
    if close {
        h.request(10, "session/close", json!({"sessionId":"session"}))
            .await;
    } else {
        h.cancel().await;
    }
    let stop = c.stop_submission().await;
    assert_eq!(
        stop["params"]["submissionId"],
        next["data"]["submission_id"]
    );
    c.event("main", terminal("following", seq + 1, "deleted"));
    c.ok(&stop, withdrawn(seq + 1));
    assert_eq!(h.answer(8).await["error"]["code"], -32800);
    if close {
        c.directory("main").await;
        c.clients(2).await;
        assert_eq!(c.next_method().await, "session.detach");
        assert_eq!(h.answer(10).await["result"], json!({}));
    } else {
        let compact = c.call("session.stop").await;
        assert_eq!(
            compact["params"],
            json!({"sessionId":"session","branchId":"main"})
        );
        c.ok(&compact, json!({}));
        assert!(collect_stops(&mut h, &mut c, 11).await.is_empty());
    }
    h.finish().await;
}

#[tokio::test]
async fn a_release_lookup_before_the_notice_leaves_compaction_for_a_second_cancel() {
    for close in [false, true] {
        let (mut h, mut c) = open(false).await;
        c.event("main", compact_command(9));
        c.event("main", compacting(10));
        h.state("running").await;
        h.unkeyed(3, "a").await;
        let a = c.queued("a", 11).await;
        c.event("main", message("a-steer", 12));
        c.event("main", replaced("a", "a-steer", 13));
        c.event("main", terminal("a-steer", 14, "applied"));
        assert_eq!(h.answer(3).await["result"]["messageId"], "a-steer");
        h.unkeyed(4, "b").await;
        let b = c.queued("b", 15).await;
        h.barrier(&mut c, 5).await;
        h.cancel().await;
        let b_stop = c.stop_submission().await;
        assert_eq!(b_stop["params"]["submissionId"], b["data"]["submission_id"]);
        c.ok(&b_stop, stop_none());
        let lookup = c.call("session.input_lookup").await;
        let mut release = accepted("main", b, "released");
        release["replacedBy"] = json!("b-steer");
        c.ok(&lookup, release);
        assert_eq!(h.answer(4).await["result"]["messageId"], "b-steer");
        let opener = c.stop_submission().await;
        assert_eq!(opener["params"]["submissionId"], a["data"]["submission_id"]);
        c.event("main", message("b-steer", 16));
        c.event("main", replaced("b", "b-steer", 17));
        c.event("main", terminal("b-steer", 18, "applied"));
        c.event("main", terminal("a-steer", 19, "deleted"));
        c.ok(&opener, turn_stopped(19));
        let retry = c.stop_submission().await;
        assert_eq!(retry["params"], b_stop["params"]);
        c.event("main", terminal("b-steer", 20, "deleted"));
        c.ok(&retry, turn_stopped(20));
        submit_then_cancel_or_close(h, c, 21, close).await;
    }
}

#[tokio::test]
async fn a_replayed_release_allows_the_next_prompt_and_shared_close() {
    let (mut earlier, mut old_control) = open(false).await;
    earlier.prompt(3, "old").await;
    let lookup = old_control.call("session.input_lookup").await;
    let old = input(&lookup, "old", 5);
    let mut receipt = accepted("main", old.clone(), "released");
    receipt["replacedBy"] = json!("old-steer");
    old_control.ok(&lookup, receipt.clone());
    assert_eq!(earlier.answer(3).await["result"]["messageId"], "old-steer");
    earlier.finish().await;
    let history = page(
        8,
        json!([
            compact_command(3),
            compacting(4),
            old,
            message("old-steer", 6),
            replaced("old", "old-steer", 7),
            terminal("old-steer", 8, "applied")
        ]),
    );
    for close in [false, true] {
        let (mut h, mut c) = open_with_history(true, "session", history.clone()).await;
        h.prompt(3, "delay-new-write").await;
        c.unseen().await;
        let write = c.call("session.submit").await;
        h.prompt(4, "old").await;
        h.cancel().await;
        let read = c.call("session.input_lookup").await;
        assert_eq!(read["params"], lookup["params"]);
        c.ok(&read, receipt.clone());
        assert_eq!(h.answer(4).await["result"]["messageId"], "old-steer");
        let new = input(&write, "new", 9);
        c.event("main", new.clone());
        c.ok(&write, inserted(&write, new));
        let stop = c.stop_submission().await;
        assert_eq!(
            stop["params"]["submissionId"],
            write["params"]["submissionId"]
        );
        c.event("main", terminal("new", 10, "deleted"));
        c.ok(&stop, withdrawn(10));
        assert_eq!(h.answer(3).await["error"]["code"], -32800);
        submit_then_cancel_or_close(h, c, 11, close).await;
    }
}

#[tokio::test]
async fn cancellation_backs_off_each_failed_lookup_after_an_unconfirmed_stop() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "delayed").await;
    let queued = c.queued("delayed", 9).await;
    h.barrier(&mut c, 4).await;
    h.cancel_request(3).await;
    let stop = c.stop_submission().await;
    c.ok(&stop, stop_none());
    let mut read = c.call("session.input_lookup").await;
    for _ in 0..5 {
        let start = Instant::now();
        c.reject(&read, "service_reloading");
        let retry = c.call("session.input_lookup").await;
        assert!(start.elapsed() >= Duration::from_millis(250));
        assert_eq!(retry["params"], read["params"]);
        read = retry;
    }
    c.event("main", terminal("delayed", 10, "applied"));
    c.ok(&read, accepted("main", queued, "released"));
    assert_eq!(h.answer(3).await["result"]["messageId"], "delayed");
    h.finish().await;
}

#[tokio::test]
async fn close_deadline_retries_an_unbound_submission_first_seen_in_replay() {
    let (mut h, mut c) = open(false).await;
    c.event("main", compact_command(9));
    c.event("main", compacting(10));
    h.state("running").await;
    c.event("main", message("opener", 11));
    c.event("main", terminal("opener", 12, "applied"));
    h.prompt(3, "delayed").await;
    c.unseen().await;
    let submit = c.call("session.submit").await;
    h.request(4, "session/close", json!({"sessionId":"session"}))
        .await;
    h.barrier(&mut c, 5).await;
    advance_close_clock(&mut h, &mut c, 31).await;
    let stop = c.stop_submission().await;
    assert_eq!(
        stop["params"]["submissionId"],
        submit["params"]["submissionId"]
    );
    check_close_deadline(&mut h, &mut c).await;
    c.ok(&stop, stop_none());
    h.barrier(&mut c, 8).await;
    let history = reconnect_read(&mut c, "fixture", 15).await;
    assert_eq!(history["params"]["after"], 12);
    c.ok(
        &history,
        page(
            15,
            json!([
                input(&submit, "delayed", 13),
                terminal("delayed", 14, "applied"),
                terminal("opener", 15, "deleted")
            ]),
        ),
    );
    let retry = c.stop_submission().await;
    assert_eq!(retry["params"], stop["params"]);
    c.event("main", terminal("delayed", 16, "deleted"));
    c.ok(&retry, turn_stopped(16));
    h.barrier(&mut c, 9).await;
    h.finish().await;
}

#[tokio::test]
async fn same_key_retry_waits_for_the_original_stop_when_deletion_arrives_first() {
    retry_during_withdrawal(false).await;
}

#[tokio::test]
async fn same_key_retry_cancelled_during_the_original_stop_is_not_resubmitted() {
    retry_during_withdrawal(true).await;
}

async fn retry_during_withdrawal(cancel: bool) {
    let (mut h, mut c) = open(false).await;
    c.event("main", message("opener", 9));
    c.event("main", terminal("opener", 10, "applied"));
    h.prompt(3, "delayed").await;
    c.unseen().await;
    let submit = c.call("session.submit").await;
    h.request(4, "session/close", json!({"sessionId":"session"}))
        .await;
    h.barrier(&mut c, 5).await;
    advance_close_clock(&mut h, &mut c, 31).await;
    let stop = c.stop_submission().await;
    assert_eq!(
        stop["params"]["submissionId"],
        submit["params"]["submissionId"]
    );
    check_close_deadline(&mut h, &mut c).await;
    c.ok(&stop, stop_none());
    let queued = input(&submit, "queued", 11);
    c.event("main", queued.clone());
    c.ok(&submit, inserted(&submit, queued.clone()));
    h.barrier(&mut c, 8).await;
    h.prompt(9, "delayed").await;
    let lookup = c.call("session.input_lookup").await;
    assert_eq!(
        lookup["params"]["submissionId"],
        stop["params"]["submissionId"]
    );
    c.ok(&lookup, accepted("main", queued.clone(), "queued"));
    h.barrier(&mut c, 10).await;
    c.event("main", terminal("opener", 12, "deleted"));
    let retry = c.stop_submission().await;
    assert_eq!(retry["params"], stop["params"]);
    if cancel {
        h.cancel_request(9).await;
    }
    c.event("main", terminal("queued", 13, "deleted"));
    h.barrier(&mut c, 11).await;
    h.barrier(&mut c, 12).await;
    c.ok(&retry, withdrawn(13));
    if cancel {
        assert_eq!(h.answer(9).await["error"]["code"], -32800);
    } else {
        let check = c.call("session.input_lookup").await;
        assert_eq!(check["params"], lookup["params"]);
        c.ok(&check, accepted("main", queued, "deleted"));
        let next = c.call("session.input_lookup").await;
        assert_ne!(
            next["params"]["submissionId"],
            stop["params"]["submissionId"]
        );
        c.ok(&next, json!({"status":"unknown"}));
        let new = c.call("session.submit").await;
        assert_eq!(
            new["params"]["submissionId"],
            next["params"]["submissionId"]
        );
        assert_eq!(new["params"]["user"], submit["params"]["user"]);
        c.ok(&new, inserted(&new, input(&new, "new", 14)));
        c.event("main", terminal("new", 15, "applied"));
        assert_eq!(h.answer(9).await["result"]["messageId"], "new");
    }
    h.barrier(&mut c, 13).await;
    h.finish().await;
}

#[tokio::test]
async fn failed_stop_before_an_unknown_private_write_allows_cancelling_its_late_release() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "delayed").await;
    let submit = c.call("session.submit").await;
    h.cancel_request(3).await;
    let stop = c.stop_submission().await;
    assert_eq!(
        stop["params"]["submissionId"],
        submit["params"]["submissionId"]
    );
    c.reject(&stop, "operation_interrupted");
    h.barrier(&mut c, 4).await;
    c.reject(&submit, "operation_interrupted");
    let read = c.call("session.input_lookup").await;
    c.reject(&read, "operation_interrupted");
    assert_eq!(
        h.answer(3).await["error"]["data"]["code"],
        "submission_unknown"
    );
    c.event("main", input(&submit, "late", 9));
    c.event("main", terminal("late", 10, "applied"));
    h.barrier(&mut c, 5).await;
    h.cancel().await;
    h.request(6, "session/list", json!({})).await;
    let retry = c.stop_submission().await;
    assert_eq!(retry["params"], stop["params"]);
    c.ok(&retry, turn_stopped(11));
    c.answer("session.list", json!([])).await;
    h.answer(6).await;
    h.barrier(&mut c, 7).await;
    h.finish().await;
}

#[tokio::test]
async fn same_key_retry_keeps_the_latest_edit_before_notices_arrive() {
    for timeout in [false, true] {
        let (mut h, mut c) = open(false).await;
        h.prompt(3, "delayed").await;
        c.unseen().await;
        let submit = c.call("session.submit").await;
        h.request(4, "session/close", json!({"sessionId":"session"}))
            .await;
        h.barrier(&mut c, 5).await;
        advance_close_clock(&mut h, &mut c, 31).await;
        let stop = c.stop_submission().await;
        check_close_deadline(&mut h, &mut c).await;
        if timeout {
            c.frames
                .send(json!({
                    "jsonrpc":"2.0", "id":stop["id"],
                    "error":{"code":-32001,"message":"Session stop timed out"}
                }))
                .unwrap();
        } else {
            c.reject(&stop, "operation_interrupted");
        }
        h.prompt(9, "delayed").await;
        let lookup = c.call("session.input_lookup").await;
        let original = input(&submit, "first", 9);
        let mut latest = accepted("main", original.clone(), "queued");
        latest["replacedBy"] = json!("last");
        c.ok(&lookup, latest.clone());
        h.barrier(&mut c, 10).await;
        let mut late = receipt("main", original.clone(), "queued");
        late["replacedBy"] = json!("middle");
        c.ok(&submit, late);
        let check = c.call("session.input_lookup").await;
        assert_eq!(
            check["params"]["submissionId"],
            submit["params"]["submissionId"]
        );
        c.ok(&check, latest);
        h.barrier(&mut c, 12).await;
        c.event("main", original);
        c.event("main", replaced("first", "middle", 10));
        c.event("main", replaced("middle", "last", 11));
        c.event("main", terminal("last", 12, "applied"));
        h.request(11, "session/list", json!({})).await;
        c.answer("session.list", json!([])).await;
        assert_eq!(h.answer(9).await["result"]["messageId"], "last");
        h.answer(11).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn same_key_retry_follows_edits_past_stale_receipts_and_lookups() {
    for (latest, late_edit) in [
        ("first", false),
        ("middle", false),
        ("newer", false),
        ("last", true),
    ] {
        let (mut h, mut c) = open(false).await;
        h.prompt(3, "delayed").await;
        c.unseen().await;
        let submit = c.call("session.submit").await;
        h.request(4, "session/close", json!({"sessionId":"session"}))
            .await;
        h.barrier(&mut c, 5).await;
        advance_close_clock(&mut h, &mut c, 31).await;
        let stop = c.stop_submission().await;
        check_close_deadline(&mut h, &mut c).await;
        c.reject(&stop, "operation_interrupted");
        let original = input(&submit, "first", 9);
        c.event("main", original.clone());
        c.event("main", replaced("first", "middle", 10));
        c.event("main", replaced("middle", "last", 11));
        if !late_edit {
            c.ok(&submit, inserted(&submit, original.clone()));
        }
        h.barrier(&mut c, 8).await;
        h.prompt(9, "delayed").await;
        let lookup = c.call("session.input_lookup").await;
        assert_eq!(
            lookup["params"]["submissionId"],
            stop["params"]["submissionId"]
        );
        let mut receipt = accepted("main", original.clone(), "queued");
        if latest != "first" {
            receipt["replacedBy"] = json!(latest);
        }
        c.ok(&lookup, receipt);
        if late_edit {
            h.barrier(&mut c, 11).await;
            let mut late = accepted("main", original, "queued");
            late["replacedBy"] = json!("newer");
            c.ok(&submit, late.clone());
            c.answer("session.input_lookup", late).await;
            h.barrier(&mut c, 12).await;
        }
        let expected = if late_edit || latest == "newer" {
            "newer"
        } else {
            "last"
        };
        c.event("main", terminal(expected, 12, "applied"));
        h.request(10, "session/list", json!({})).await;
        c.answer("session.list", json!([])).await;
        assert_eq!(h.answer(9).await["result"]["messageId"], expected);
        h.answer(10).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn same_key_retry_of_a_bound_input_sends_one_stop_after_reconnect() {
    retry_after_stop_deadline(true).await;
}

#[tokio::test]
async fn same_key_retry_repeats_one_unconfirmed_stop_when_the_opener_is_deleted() {
    retry_after_stop_deadline(false).await;
}

async fn retry_after_stop_deadline(bound: bool) {
    let (mut h, mut c) = open(false).await;
    c.event("main", compact_command(9));
    c.event("main", compacting(10));
    h.state("running").await;
    h.prompt(3, "delayed").await;
    c.unseen().await;
    let submit = c.call("session.submit").await;
    if bound {
        c.event("main", input(&submit, "queued", 11));
    } else {
        c.event("main", message("opener", 11));
        c.event("main", terminal("opener", 12, "applied"));
    }
    h.request(4, "session/close", json!({"sessionId":"session"}))
        .await;
    h.barrier(&mut c, 5).await;
    advance_close_clock(&mut h, &mut c, 31).await;
    let old = c.stop_submission().await;
    assert_eq!(
        old["params"]["submissionId"],
        submit["params"]["submissionId"]
    );
    check_close_deadline(&mut h, &mut c).await;
    c.frames
        .send(json!({"jsonrpc":"2.0","id":old["id"],
        "error":{"code":-32001,"message":"Session stop timed out"}}))
        .unwrap();
    h.barrier(&mut c, 8).await;
    let end = if bound { 11 } else { 12 };
    let history = reconnect_read(&mut c, "fixture", end).await;
    assert_eq!(history["params"]["after"], end);
    c.ok(&history, page(end, json!([])));
    h.prompt(9, "delayed").await;
    let lookup = c.call("session.input_lookup").await;
    assert_eq!(
        lookup["params"]["submissionId"],
        old["params"]["submissionId"]
    );
    let seq = if bound {
        c.ok(
            &lookup,
            accepted("main", input(&submit, "queued", 11), "queued"),
        );
        12
    } else {
        c.ok(&lookup, json!({"status":"unknown"}));
        let retry = c.call("session.submit").await;
        assert_eq!(
            retry["params"]["submissionId"],
            old["params"]["submissionId"]
        );
        let event = input(&retry, "queued", 13);
        c.event("main", event.clone());
        c.ok(&retry, inserted(&retry, event));
        14
    };
    h.barrier(&mut c, 10).await;
    c.event("main", message("steer", seq));
    c.event("main", replaced("queued", "steer", seq + 1));
    c.event("main", terminal("steer", seq + 2, "applied"));
    assert_eq!(h.answer(9).await["result"]["messageId"], "steer");
    h.cancel().await;
    let mut stop = c.stop_submission().await;
    assert_eq!(stop["params"], old["params"]);
    h.barrier(&mut c, 11).await;
    if !bound {
        c.ok(&stop, stop_none());
        let compact = c.call("session.stop").await;
        assert_eq!(
            compact["params"],
            json!({"sessionId":"session","branchId":"main"})
        );
        h.barrier(&mut c, 12).await;
        c.event("main", terminal("opener", 17, "deleted"));
        stop = c.stop_submission().await;
        assert_eq!(stop["params"], old["params"]);
        h.barrier(&mut c, 13).await;
        c.ok(&compact, json!({}));
    }
    let deleted = if bound { 15 } else { 18 };
    c.event("main", terminal("steer", deleted, "deleted"));
    c.ok(&stop, turn_stopped(deleted));
    if bound {
        let compact = c.call("session.stop").await;
        assert_eq!(
            compact["params"],
            json!({"sessionId":"session","branchId":"main"})
        );
        c.ok(&compact, json!({}));
    }
    h.barrier(&mut c, 14).await;
    h.finish().await;
}

#[tokio::test]
async fn close_deadline_preserves_an_unkeyed_stop_after_a_failed_lookup() {
    let (mut h, mut c) = open(false).await;
    c.event("main", message("opener", 9));
    c.event("main", terminal("opener", 10, "applied"));
    h.unkeyed(3, "delayed").await;
    let submit = c.call("session.submit").await;
    let queued = input(&submit, "queued", 11);
    c.event("main", queued.clone());
    h.barrier(&mut c, 5).await;
    h.request(4, "session/close", json!({"sessionId":"session"}))
        .await;
    let stop = c.stop_submission().await;
    assert_eq!(
        stop["params"]["submissionId"],
        submit["params"]["submissionId"]
    );
    c.ok(&stop, stop_none());
    let read = c.call("session.input_lookup").await;
    c.reject(&read, "service_reloading");
    h.barrier(&mut c, 6).await;
    advance_close_clock(&mut h, &mut c, 31).await;
    check_close_deadline(&mut h, &mut c).await;
    c.ok(&submit, inserted(&submit, queued));
    c.event("main", terminal("queued", 12, "applied"));
    c.event("main", terminal("opener", 13, "deleted"));
    let retry = c.stop_submission().await;
    assert_eq!(retry["params"], stop["params"]);
    c.event("main", terminal("queued", 14, "deleted"));
    c.ok(&retry, turn_stopped(14));
    h.barrier(&mut c, 8).await;
    h.finish().await;
}

#[tokio::test]
async fn close_deadline_answers_an_edited_prompt_still_waiting_for_its_receipt_once() {
    let (mut h, mut c) = open(false).await;
    c.event("main", turn("foreign", 9, None));
    h.state("running").await;
    h.prompt(3, "slow").await;
    c.unseen().await;
    let write = c.call("session.submit").await;
    let queued = input(&write, "queued", 10);
    c.event("main", queued.clone());
    c.event("main", message("edit", 11));
    c.event("main", replaced("queued", "edit", 12));
    h.barrier(&mut c, 5).await;
    h.request(4, "session/close", json!({"sessionId":"session"}))
        .await;
    h.barrier(&mut c, 6).await;
    advance_close_clock(&mut h, &mut c, 31).await;
    let stop = c.stop_submission().await;
    assert_eq!(
        stop["params"]["submissionId"],
        write["params"]["submissionId"]
    );
    check_close_deadline(&mut h, &mut c).await;
    c.event("main", terminal("edit", 13, "deleted"));
    c.ok(&stop, withdrawn(13));
    c.ok(&write, inserted(&write, queued));
    h.barrier(&mut c, 8).await;
    h.finish().await;
}

async fn check_close_deadline(h: &mut Harness, c: &mut Controls) {
    h.request(7, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    let mut prompt = None;
    let mut close = None;
    loop {
        let frame = h.frame().await;
        match frame["id"].as_u64() {
            Some(3) => assert!(prompt.replace(frame).is_none()),
            Some(4) => assert!(close.replace(frame).is_none()),
            Some(7) => break,
            _ => assert_eq!(frame["method"], "session/update", "{frame}"),
        }
    }
    assert_eq!(close.unwrap()["error"]["code"], -32001);
    assert_eq!(
        prompt.expect("missing prompt reply at close deadline")["error"]["data"]["code"],
        "submission_unknown"
    );
}

#[tokio::test]
async fn close_deadline_stops_a_promoted_keyed_prompt_already_answered_without_a_receipt() {
    let (mut h, mut c) = open(false).await;
    c.event("main", compact_command(9));
    c.event("main", compacting(10));
    h.state("running").await;
    h.prompt(3, "slow").await;
    c.unseen().await;
    let submit = c.call("session.submit").await;
    let original = input(&submit, "queued", 11);
    c.event("main", original.clone());
    c.event("main", message("steer", 12));
    c.event("main", replaced("queued", "steer", 13));
    c.event("main", terminal("steer", 14, "applied"));
    assert_eq!(h.answer(3).await["result"]["messageId"], "steer");
    h.request(4, "session/close", json!({"sessionId":"session"}))
        .await;
    h.barrier(&mut c, 5).await;
    advance_close_clock(&mut h, &mut c, 31).await;
    assert_eq!(h.answer(4).await["error"]["code"], -32001);
    h.unkeyed(6, "next").await;
    let stop = c.stop_submission().await;
    assert_eq!(
        stop["params"]["submissionId"],
        submit["params"]["submissionId"]
    );
    c.event("main", terminal("steer", 15, "deleted"));
    c.ok(&stop, turn_stopped(15));
    c.ok(&submit, inserted(&submit, original));
    let after = c.call("session.submit").await;
    c.reject(&after, "input_blocked");
    assert!(h.answer(6).await["error"].is_object());
    h.finish().await;
}

#[tokio::test]
async fn a_missing_submit_receipt_bounds_close_and_allows_retry() {
    for released in [false, true] {
        let (mut h, mut c) = open(false).await;
        h.unkeyed(3, "missing").await;
        let submit = c.call("session.submit").await;
        if released {
            c.event("main", input(&submit, "own", 9));
            c.event("main", terminal("own", 10, "applied"));
            assert_eq!(h.answer(3).await["result"]["messageId"], "own");
        }
        h.request(4, "session/close", json!({"sessionId":"session"}))
            .await;
        h.barrier(&mut c, 5).await;
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(30)).await;
        tokio::time::resume();
        h.deadline = Instant::now() + Duration::from_secs(3);
        if !released {
            let reply = h.answer(3).await;
            assert_eq!(reply["error"]["code"], -32001);
            assert_eq!(reply["error"]["data"]["code"], "submission_unknown");
        }
        let stop = c.stop_submission().await;
        assert_eq!(
            stop["params"]["submissionId"],
            submit["params"]["submissionId"]
        );
        c.ok(
            &stop,
            if released {
                turn_stopped(11)
            } else {
                refused()
            },
        );
        assert_eq!(h.answer(4).await["error"]["code"], -32001);
        h.unkeyed(6, "alive").await;
        let next = c.call("session.submit").await;
        c.ok(
            &next,
            receipt("main", input(&next, "alive", 12), "released"),
        );
        assert_eq!(h.answer(6).await["result"]["messageId"], "alive");
        h.request(7, "session/close", json!({"sessionId":"session"}))
            .await;
        c.close_alone().await;
        assert_eq!(h.answer(7).await["result"], json!({}));
        h.finish().await;
    }
}

#[tokio::test]
async fn a_keyed_lookup_after_submit_cannot_prove_shared_ownership() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "same").await;
    c.unseen().await;
    let submit = c.call("session.submit").await;
    h.request(4, "session/close", json!({"sessionId":"session"}))
        .await;
    h.barrier(&mut c, 5).await;
    c.reject(&submit, "operation_interrupted");
    c.answer(
        "session.input_lookup",
        accepted("main", input(&submit, "some", 9), "released"),
    )
    .await;
    assert_eq!(h.answer(3).await["result"]["messageId"], "some");
    assert_eq!(h.answer(4).await["error"]["code"], -32001);
    h.request(6, "session/close", json!({"sessionId":"session"}))
        .await;
    c.directory("main").await;
    c.clients(2).await;
    assert_eq!(c.next_method().await, "session.detach");
    assert_eq!(h.answer(6).await["result"], json!({}));
    h.finish().await;
}

#[tokio::test]
async fn a_late_stop_only_blocks_its_original_session() {
    for reopen in [true, false] {
        let (mut h, mut c) = open(false).await;
        c.event("main", turn("old", 9, None));
        h.state("running").await;
        h.cancel().await;
        let old = c.call("session.stop").await;
        c.event("main", turn("old", 10, Some("cancelled")));
        h.state("idle").await;
        if reopen {
            h.request(3, "session/close", json!({"sessionId":"session"}))
                .await;
            c.directory("main").await;
            c.clients(2).await;
            assert_eq!(c.next_method().await, "session.detach");
            assert_eq!(h.frame().await["id"], 3);
            h.request(
                4,
                "session/resume",
                json!({"sessionId":"session","cwd":"/tmp"}),
            )
            .await;
            c.answer("session.attach", json!({"sequence":12})).await;
            c.directory("main").await;
            c.answer("session.turn.get",json!({"branchId":"main","through":12,"turn":{"turnId":"next","sequence":12,"ended":false}})).await;
            c.directory("main").await;
            h.state("running").await;
            assert_eq!(h.frame().await["id"], 4);
            h.unkeyed(7, "unblocked").await;
            let prompt = c.call("session.submit").await;
            c.ok(
                &prompt,
                receipt("main", input(&prompt, "unblocked", 13), "released"),
            );
            assert_eq!(h.answer(7).await["result"]["messageId"], "unblocked");
            h.cancel().await;
            let current = c.call("session.stop").await;
            c.ok(&old, json!({}));
            h.unkeyed(6, "next").await;
            h.barrier(&mut c, 5).await;
            c.ok(&current, json!({}));
        } else {
            c.event("main", turn("next", 12, None));
            h.state("running").await;
            h.unkeyed(6, "next").await;
            h.barrier(&mut c, 5).await;
            c.ok(&old, json!({}));
        }
        let next = c.call("session.submit").await;
        c.ok(&next, receipt("main", input(&next, "next", 14), "released"));
        assert_eq!(h.answer(6).await["result"]["messageId"], "next");
        h.finish().await;
    }
}

#[tokio::test]
async fn cancellation_on_a_new_branch_is_independent_of_the_old_stop() {
    let (mut h, mut c) = open(false).await;
    c.event("main", turn("old", 9, None));
    h.state("running").await;
    h.cancel().await;
    let old = c.call("session.stop").await;
    c.event("main", changed("child", 10));
    let read = c.call("session.turn.get").await;
    h.cancel().await;
    h.barrier(&mut c, 3).await;
    c.ok(
        &read,
        json!({"branchId":"child","through":5,"turn":{"turnId":"new","sequence":5,"ended":false}}),
    );
    c.directory("child").await;
    h.state("idle").await;
    h.state("running").await;
    h.barrier(&mut c, 5).await;
    h.cancel().await;
    let next = c.call("session.stop").await;
    assert_eq!(next["params"]["branchId"], "child");
    c.ok(&old, json!({}));
    h.cancel().await;
    assert_eq!(next["params"]["turnId"], "new");
    h.barrier(&mut c, 6).await;
    c.ok(&next, json!({}));
    c.event("child", turn("new", 6, Some("cancelled")));
    h.state("idle").await;
    h.finish().await;
}

async fn reconnect_read(c: &mut Controls, instance: &str, end: u64) -> Value {
    c.frames.send(json!(instance)).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    c.answer("session.attach", json!({"sequence":end})).await;
    c.directory("main").await;
    c.call("session.history").await
}

#[tokio::test]
async fn reconnect_keeps_each_page_across_read_failure_and_another_disconnect() {
    for disconnect in [false, true] {
        let (mut h, mut c) = open(false).await;
        c.event("main", turn("a", 9, None));
        h.state("running").await;
        h.prompt(3, "held").await;
        c.unseen().await;
        c.queued("k", 10).await;
        h.barrier(&mut c, 4).await;
        let first = reconnect_read(&mut c, "fixture", 200).await;
        assert_eq!(first["params"]["after"], 10);
        c.ok(&first,json!({"through":200,"nextAfter":12,"done":false,"events":[replaced("k","edited",11),message("edited",12)]}));
        let second = c.call("session.history").await;
        assert_eq!(second["params"]["after"], 12);
        assert_eq!(second["params"]["through"], 200);
        let retry = if disconnect {
            reconnect_read(&mut c, "replacement", 200).await
        } else {
            c.reject(&second, "service_reloading");
            let retry = c.call("session.history").await;
            assert_eq!(retry["params"], second["params"]);
            retry
        };
        assert_eq!(retry["params"]["after"], 12);
        c.event("main", turn("b", 201, Some("done")));
        c.ok(&retry,json!({"through":200,"nextAfter":16,"done":false,"events":[turn("a",13,Some("done")), terminal("edited",14,"applied"),turn("b",15,None),terminal("edited",16,"consumed")]}));
        let last = c.call("session.history").await;
        assert_eq!(last["params"]["after"], 16);
        h.state("idle").await;
        let edit = update(&mut h, "user_message").await;
        assert_eq!(edit["messageId"], "edited");
        assert_eq!(edit["content"][0]["text"], "edited");
        assert_eq!(h.answer(3).await["result"]["messageId"], "edited");
        h.state("running").await;
        c.ok(&last, page(200, json!([delta(199, "text", "after")])));
        assert_eq!(
            update(&mut h, "agent_message_chunk").await["content"]["text"],
            "after"
        );
        assert_eq!(h.state("idle").await["stopReason"], "end_turn");
        h.barrier(&mut c, 5).await;
        h.finish().await;
    }
}

async fn cancel_offline_during_replay(h: &mut Harness, c: &mut Controls, active: Value) {
    let _read = begin(h, c, 5).await;
    c.event("main", active);
    h.barrier(c, 6).await;
    let clock = freeze_backlog_time();
    c.frames.send(json!("fixture")).unwrap();
    let failed = h.frame().await;
    assert_eq!(failed["id"], 5);
    assert_eq!(failed["error"]["data"]["code"], "daemon_unavailable");
    h.state("running").await;
    h.cancel().await;
    h.request(7, "session/list", json!({})).await;
    assert_eq!(
        h.answer(7).await["error"]["data"]["code"],
        "daemon_unavailable"
    );
    clock.abort();
    tokio::time::resume();
    assert_eq!(c.next_method().await, "reconnected");
    c.answer("session.attach", json!({"sequence":12})).await;
    c.directory("main").await;
}

#[tokio::test]
async fn offline_cancel_stops_the_visible_turn_once_after_withdrawal() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "held").await;
    let held = c.queued("held", 9).await;
    h.barrier(&mut c, 4).await;
    cancel_offline_during_replay(&mut h, &mut c, turn("active", 10, None)).await;
    let read = c.call("session.history").await;
    assert_eq!(read["params"]["after"], 10);
    c.ok(&read, page(12, json!([])));
    let withdraw = c.stop_submission().await;
    assert_eq!(
        withdraw["params"]["submissionId"],
        held["data"]["submission_id"]
    );
    h.barrier(&mut c, 8).await;
    c.ok(&withdraw, withdrawn(13));
    assert_eq!(h.answer(3).await["error"]["code"], -32800);
    let stop = c.call("session.stop").await;
    assert_eq!(
        stop["params"],
        json!({"sessionId":"session","branchId":"main","turnId":"active"})
    );
    c.event("main", interrupt(14));
    c.event("main", turn("active", 15, Some("cancelled")));
    c.ok(&stop, json!({"stopped":true,"sequence":14}));
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    assert!(collect_stops(&mut h, &mut c, 9).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn offline_cancel_cannot_follow_a_successor_found_during_recovery() {
    let (mut h, mut c) = open(false).await;
    cancel_offline_during_replay(&mut h, &mut c, turn("active", 10, None)).await;
    mark_history_end("session");
    c.answer(
        "session.history",
        page(
            12,
            json!([turn("active", 11, Some("done")), turn("new", 12, None)]),
        ),
    )
    .await;
    assert_eq!(h.state("idle").await["stopReason"], "end_turn");
    h.state("running").await;
    let stop = c.call("session.stop").await;
    assert_eq!(
        stop["params"],
        json!({"sessionId":"session","branchId":"main","turnId":"active"})
    );
    c.ok(&stop, json!({"stopped":false}));
    let mut output = delta(13, "text", "still running");
    output["data"]["turn_id"] = json!("new");
    c.event("main", output);
    h.history_complete().await;
    assert_eq!(
        update(&mut h, "agent_message_chunk").await["content"]["text"],
        "still running"
    );
    c.event("main", turn("new", 14, Some("done")));
    assert_eq!(h.state("idle").await["stopReason"], "end_turn");
    assert!(collect_stops(&mut h, &mut c, 8).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn offline_compaction_cancel_is_discarded_when_recovery_finds_a_running_turn() {
    let (mut h, mut c) = open(false).await;
    cancel_offline_during_replay(&mut h, &mut c, compacting(10)).await;
    let read = c.call("session.history").await;
    assert_eq!(read["params"]["after"], 10);
    c.ok(&read, page(12, json!([turn("other", 12, None)])));
    h.barrier(&mut c, 8).await;
    assert!(collect_stops(&mut h, &mut c, 9).await.is_empty());
    c.event("main", turn("other", 13, Some("done")));
    assert!(collect_stops(&mut h, &mut c, 11).await.is_empty());
    c.event("main", compacted(14, 10, "completed"));
    assert_eq!(h.state("idle").await["stopReason"], "end_turn");
    h.finish().await;
}

#[tokio::test]
async fn cancel_during_reconnect_waits_for_the_retried_page_before_stopping() {
    let (mut h, mut c) = open(false).await;
    c.event("main", turn("active", 9, None));
    h.state("running").await;
    let page = reconnect_read(&mut c, "fixture", 20).await;
    c.reject(&page, "service_reloading");
    let retry = c.call("session.history").await;
    assert_eq!(retry["params"], page["params"]);
    h.cancel().await;
    h.barrier(&mut c, 4).await;
    c.ok(&retry, super::page(20, json!([])));
    let stop = c.call("session.stop").await;
    assert_eq!(stop["params"]["turnId"], "active");
    c.ok(&stop, json!({"stopped":false}));
    h.barrier(&mut c, 5).await;
    h.request(3, "session/close", json!({"sessionId":"session"}))
        .await;
    c.close_alone().await;
    h.state("idle").await;
    assert_eq!(h.answer(3).await["result"], json!({}));
    h.finish().await;
}

#[tokio::test]
async fn only_confirmed_closure_retires_a_reconnecting_session() {
    let (mut h, mut c) = open(false).await;
    c.frames.send(json!("fixture")).unwrap();
    let first = c.call("session.attach").await;
    c.reject(&first, "service_reloading");
    let retry = c.call("session.attach").await;
    assert_eq!(first["params"], retry["params"]);
    c.reject(&retry, "session_closed");
    h.barrier(&mut c, 3).await;
    h.unkeyed(4, "missing").await;
    assert_eq!(h.answer(4).await["error"]["code"], -32002);
    h.finish().await;
}

#[tokio::test]
async fn a_private_input_is_still_owned_after_losing_its_submit_reply() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "private").await;
    let submit = c.call("session.submit").await;
    c.event("main", input(&submit, "mine", 9));
    c.event("main", terminal("mine", 10, "applied"));
    assert_eq!(h.answer(3).await["result"]["messageId"], "mine");
    let read = reconnect_read(&mut c, "fixture", 13).await;
    c.ok(
        &read,
        page(
            13,
            json!([
                turn("active", 11, None),
                terminal("mine", 12, "consumed"),
                model_start("active", 13)
            ]),
        ),
    );
    h.state("running").await;
    h.request(4, "session/close", json!({"sessionId":"session"}))
        .await;
    c.directory("main").await;
    c.clients(2).await;
    let current = tokio::select! {
        method=c.methods.recv()=>panic!("detached without checking the private input: {method:?}"),
        read=c.native.recv()=>read.unwrap(),
    };
    assert_eq!(current["method"], "session.turn.get");
    c.ok(&current,json!({"branchId":"main","through":13,"turn":{"turnId":"active","sequence":11,"ended":false}}));
    c.answer(
        "session.history",
        page(
            13,
            json!([terminal("mine", 12, "consumed"), model_start("active", 13)]),
        ),
    )
    .await;
    c.answer("session.stop", json!({})).await;
    assert_eq!(c.next_method().await, "session.detach");
    h.state("idle").await;
    assert_eq!(h.answer(4).await["result"], json!({}));
    h.finish().await;
}

#[tokio::test]
async fn close_waits_for_a_failed_reattach_to_succeed() {
    let (mut h, mut c) = open(false).await;
    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    let attach = c.call("session.attach").await;
    c.reject(&attach, "service_reloading");
    h.request(3, "session/close", json!({"sessionId":"session"}))
        .await;
    c.attach("main").await;
    c.directory("main").await;
    c.clients(2).await;
    assert_eq!(c.next_method().await, "session.detach");
    assert_eq!(h.answer(3).await["result"], json!({}));
    h.finish().await;
}

#[tokio::test]
async fn close_publishes_the_buffered_turn_end_after_a_retried_page() {
    let (mut h, mut c) = open(false).await;
    c.event("main", turn("t", 9, None));
    h.state("running").await;
    let first = reconnect_read(&mut c, "fixture", 10).await;
    c.reject(&first, "service_reloading");
    let retry = c.call("session.history").await;
    h.request(3, "session/close", json!({"sessionId":"session"}))
        .await;
    h.barrier(&mut c, 4).await;
    c.event("main", delta(11, "text", "last fragment"));
    c.event("main", turn("t", 12, Some("cancelled")));
    mark_history_end("session");
    c.ok(&retry, page(10, json!([])));
    c.close_alone().await;
    h.history_complete().await;
    assert_eq!(
        update(&mut h, "agent_message_chunk").await["content"]["text"],
        "last fragment"
    );
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    assert_eq!(h.frame().await["id"], 3);
    h.finish().await;
}

#[tokio::test]
async fn deletion_waits_for_subscription_and_bounds_the_closed_notice() {
    for notify in [true, false] {
        let (mut h, mut c) = open(false).await;
        c.frames.send(json!("fixture")).unwrap();
        assert_eq!(c.next_method().await, "reconnected");
        let attach = c.call("session.attach").await;
        h.request(3, "session/delete", json!({"sessionId":"session"}))
            .await;
        h.barrier(&mut c, 4).await;
        c.reject(&attach, "service_reloading");
        c.attach("main").await;
        c.answer("session.delete", json!({"deleted":true})).await;
        h.barrier(&mut c, 5).await;
        if notify {
            c.frames.send(json!({"jsonrpc":"2.0","method":"session.closed","params":{"sessionId":"session"}})).unwrap();
            assert_eq!(h.answer(3).await["result"], json!({}));
        } else {
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(31)).await;
            tokio::time::resume();
            assert_eq!(h.answer(3).await["error"]["code"], -32001);
        }
        h.finish().await;
    }
}

async fn fail_private_stop(c: &mut Controls, submit: &Value) {
    let stop = c.stop_submission().await;
    assert_eq!(
        stop["params"]["submissionId"],
        submit["params"]["submissionId"]
    );
    c.reject(&stop, "operation_interrupted");
}

#[tokio::test]
async fn late_private_receipt_is_counted_by_a_second_shared_close() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "hello").await;
    let submit = c.call("session.submit").await;
    h.request(4, "session/close", json!({"sessionId":"session"}))
        .await;
    h.barrier(&mut c, 5).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(31)).await;
    tokio::time::resume();
    assert_eq!(h.answer(3).await["error"]["code"], -32001);
    assert_eq!(h.answer(4).await["error"]["code"], -32001);
    fail_private_stop(&mut c, &submit).await;
    let e = input(&submit, "mine", 9);
    c.event("main", e.clone());
    c.event("main", terminal("mine", 10, "applied"));

    c.event("main", turn("active", 11, None));
    c.event("main", terminal("mine", 12, "consumed"));
    c.event("main", model_start("active", 13));
    c.ok(&submit, inserted(&submit, e));
    h.state("running").await;
    h.barrier(&mut c, 6).await;
    h.request(7, "session/close", json!({"sessionId":"session"}))
        .await;
    c.directory("main").await;
    c.clients(2).await;
    c.answer("session.turn.get",json!({"branchId":"main","through":13,"turn":{"turnId":"active","sequence":11,"ended":false}})).await;
    c.answer(
        "session.history",
        page(
            13,
            json!([terminal("mine", 12, "consumed"), model_start("active", 13)]),
        ),
    )
    .await;
    c.answer("session.stop", json!({})).await;
    assert_eq!(c.next_method().await, "session.detach");
    h.state("idle").await;
    assert_eq!(h.answer(7).await["result"], json!({}));
    h.finish().await;
}

#[tokio::test]
async fn old_branch_consumption_never_redirects_a_cancel() {
    let (mut h, mut c) = open(true).await;
    h.prompt(3, "same").await;
    let read = c.call("session.input_lookup").await;
    h.cancel().await;
    h.barrier(&mut c, 4).await;
    c.event("old", terminal("k", 11, "applied"));
    c.event("old", turn("b", 12, None));
    c.event("old", terminal("k", 13, "consumed"));
    h.barrier(&mut c, 5).await;
    c.ok(&read, accepted("old", input(&read, "k", 10), "released"));
    assert_eq!(h.answer(3).await["result"]["messageId"], "k");
    h.barrier(&mut c, 6).await;
    h.finish().await;
}

#[tokio::test]
async fn reconnect_releases_a_deferred_stop_without_cancelling_the_next_compaction() {
    for (instance, ended_live) in [
        ("fixture", true),
        ("fixture", false),
        ("replacement", false),
    ] {
        let (mut h, mut c) = open(false).await;
        c.event("main", compacting(9));
        h.state("running").await;
        h.unkeyed(3, "/compact").await;
        c.call("session.context.compact").await;
        h.answer(3).await;
        let end = compacted(10, 9, "completed");
        if ended_live {
            c.event("main", end.clone());
            h.barrier(&mut c, 4).await;
            h.cancel().await;
            assert!(collect_stops(&mut h, &mut c, 5).await.is_empty());
        }
        let read = reconnect_read(&mut c, instance, 12).await;
        if !ended_live {
            h.cancel().await;
            h.barrier(&mut c, 7).await;
        }
        let events = if !ended_live && instance == "fixture" {
            json!([end, compact_command(11), compacting(12)])
        } else {
            json!([compacting(12)])
        };
        c.ok(&read, page(12, events));
        h.unkeyed(8, "next").await;
        c.queued("next", 13).await;
        c.event("main", terminal("next", 14, "applied"));
        assert_eq!(h.answer(8).await["result"]["messageId"], "next");
        assert!(collect_stops(&mut h, &mut c, 9).await.is_empty());
        c.event("main", compacted(15, 12, "completed"));
        h.state("idle").await;
        h.finish().await;
    }
}

#[tokio::test]
async fn restart_retires_only_the_stop_for_the_old_manual_compaction() {
    for cancel_new in [false, true] {
        let (mut h, mut c) = open(false).await;
        c.event("main", compacting(9));
        h.state("running").await;
        let read = reconnect_read(&mut c, "replacement", 12).await;
        h.cancel().await;
        h.barrier(&mut c, 3).await;
        c.ok(
            &read,
            json!({"through":12,"nextAfter":11,"done":false,
            "events":[compact_command(10), compacting(11)]}),
        );
        let tail = c.call("session.history").await;
        if cancel_new {
            h.cancel().await;
        }
        assert!(collect_stops(&mut h, &mut c, 4).await.is_empty());
        mark_history_end("session");
        c.ok(&tail, page(12, json!([])));
        let retired = update(&mut h, "compaction_update").await;
        assert_eq!(retired["compactionId"], r#"["compaction",9]"#);
        assert_eq!(retired["status"], "cancelled");
        h.history_complete().await;
        let stops = collect_stops(&mut h, &mut c, 6).await;
        assert_eq!(stops, if cancel_new { vec!["main"] } else { vec![] });
        c.event("main", compacted(13, 11, "completed"));
        h.state("idle").await;
        h.finish().await;
    }
}

#[tokio::test]
async fn restart_preserves_compaction_started_in_the_gap() {
    let (mut h, mut c) = open(false).await;
    let first = reconnect_read(&mut c, "replacement", 10).await;
    mark_history_end("session");
    c.ok(&first, page(10, json!([compacting(10)])));
    h.state("running").await;
    h.history_complete().await;
    h.cancel().await;
    c.answer("session.stop", json!({})).await;
    c.event("main", compacted(11, 10, "cancelled"));
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    h.finish().await;
}

#[tokio::test]
async fn overflow_during_reconnect_continues_from_the_delivered_page() {
    let (mut h, mut c) = open(false).await;
    let first = reconnect_read(&mut c, "fixture", 11).await;
    let part = "z".repeat(65536);
    for seq in 12..=140 {
        c.event("main", delta(seq, "text", &part));
    }
    c.ok(
        &first,
        page(
            11,
            json!([
                message("offline", 9),
                terminal("offline", 10, "applied"),
                turn("t", 11, None)
            ]),
        ),
    );
    c.answer("session.attach", json!({"sequence":140})).await;
    c.directory("main").await;
    let follow = c.call("session.history").await;
    assert_eq!(follow["params"]["after"], 11);
    assert!(follow["params"]["through"].is_null());
    update(&mut h, "session_info_update").await;
    assert_eq!(update(&mut h, "user_message").await["messageId"], "offline");
    h.state("running").await;
    mark_history_end("session");
    for start in [12, 55, 98] {
        let current = if start == 12 {
            follow.clone()
        } else {
            c.call("session.history").await
        };
        let events = (start..start + 43)
            .map(|n| delta(n, "text", &part))
            .collect::<Vec<_>>();
        c.ok(
            &current,
            json!({"through":140,"nextAfter":start+42,"done":start==98,"events":events}),
        );
        for _ in 0..43 {
            assert_eq!(
                update(&mut h, "agent_message_chunk").await["content"]["text"],
                part
            );
        }
    }
    h.history_complete().await;
    h.finish().await;
}

#[tokio::test]
async fn reconnect_waits_for_output_space_without_losing_another_session() {
    let (mut h, mut c) = open(false).await;
    let mut read = reconnect_read(&mut c, "fixture", 296).await;
    h.request(
        3,
        "session/resume",
        json!({"sessionId":"other","cwd":"/tmp"}),
    )
    .await;
    c.answer("session.attach", json!({"sequence":0})).await;
    c.directory("main").await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":0,"turn":null}),
    )
    .await;
    c.directory("main").await;
    assert!(h.answer(3).await["result"].is_object());
    let part = "z".repeat(65536);
    for first in (9..185).step_by(16) {
        let events = (first..first + 16)
            .map(|n| delta(n, "text", &part))
            .collect::<Vec<_>>();
        c.ok(
            &read,
            json!({"through":296,"nextAfter":first+15,"done":false,"events":events}),
        );
        read = c.call("session.history").await;
    }
    let events = (185..=296)
        .map(|n| delta(n, "text", &part))
        .collect::<Vec<_>>();
    mark_history_end("session");
    c.ok(&read, page(296, json!(events)));
    for _ in 9..=296 {
        assert_eq!(
            update(&mut h, "agent_message_chunk").await["content"]["text"],
            part
        );
    }
    h.history_complete().await;
    h.request(4, "session/close", json!({"sessionId":"other"}))
        .await;
    c.directory("main").await;
    c.answer(
        "session.list",
        json!([{"sessionId":"other","attachedClients":2}]),
    )
    .await;
    assert_eq!(c.next_method().await, "session.detach");
    assert_eq!(h.answer(4).await["result"], json!({}));
    h.finish().await;
}

#[tokio::test]
async fn a_pending_image_is_retried_after_reconnect_even_if_consumed() {
    let (mut h, mut c) = held_images(1).await;
    let old = c.call("attachment.read").await;
    let gap = reconnect_read(&mut c, "fixture", 4).await;
    assert_eq!(gap["params"]["after"], 2);
    mark_history_end("session");
    c.ok(
        &gap,
        page(
            4,
            json!([turn("t", 3, None), terminal("image-0", 4, "consumed")]),
        ),
    );
    h.state("running").await;
    h.history_complete().await;
    let retry = c.call("attachment.read").await;
    assert_eq!(retry["params"], old["params"]);
    c.reject(&retry, "storage_failed");
    let image = update(&mut h, "user_message").await;
    assert_eq!(image["messageId"], "image-0");
    assert_eq!(
        image["content"][0]["text"],
        "[Image omitted: the stored file could not be read.]"
    );
    h.finish().await;
}

#[tokio::test]
async fn interrupted_stop_never_targets_a_successor_on_either_branch() {
    for moved in [false, true] {
        let (mut h, mut c) = open(false).await;
        c.event("main", turn("mine", 9, None));
        h.state("running").await;
        h.cancel().await;
        let old = c.call("session.stop").await;
        if moved {
            c.frames.send(json!("fixture")).unwrap();
            assert_eq!(c.next_method().await, "reconnected");
            c.answer("session.attach", json!({"sequence":11})).await;
            c.directory("child").await;
            c.answer("session.turn.get",json!({"branchId":"child","through":9,"turn":{"turnId":"theirs","sequence":9,"ended":false}})).await;
            c.directory("child").await;
        } else {
            let first = reconnect_read(&mut c, "fixture", 13).await;
            c.ok(
                &first,
                page(
                    13,
                    json!([
                        turn("mine", 10, Some("cancelled")),
                        message("theirs", 11),
                        terminal("theirs", 12, "applied"),
                        turn("theirs", 13, None)
                    ]),
                ),
            );
        }
        h.state("idle").await;
        h.state("running").await;
        if moved {
            let stops = stops_after_reload_warning(&mut h, &mut c).await;
            assert_eq!(stops, [old["params"].clone()]);
        }
        h.barrier(&mut c, 4).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn close_during_gap_then_default_change_keeps_final_text() {
    let (mut h, mut c) = open(false).await;
    c.event("main", turn("t", 9, None));
    h.state("running").await;
    let gap = reconnect_read(&mut c, "fixture", 10).await;
    h.request(3, "session/close", json!({"sessionId":"session"}))
        .await;
    h.barrier(&mut c, 4).await;
    c.event("main", delta(11, "text", "live"));
    c.event("main", changed("child", 12));
    h.barrier(&mut c, 5).await;
    c.ok(&gap, page(10, json!([delta(10, "text", "offline")])));
    c.answer("session.branches",json!({"defaultBranchId":"child","branches":[{"branchId":"main","head":12,"state":"open"},{"branchId":"child","head":1,"state":"open"}]})).await;
    c.clients(1).await;
    c.clients(1).await;
    let stop = c.call("session.stop").await;
    assert_eq!(stop["params"]["branchId"], "main");
    c.event("main", turn("t", 13, Some("cancelled")));
    c.ok(&stop, json!({}));
    c.answer("session.stop", json!({})).await;
    for _ in 0..4 {
        c.answer("session.idle", json!({})).await;
    }
    assert_eq!(c.next_method().await, "session.detach");
    let mut seen = Vec::new();
    loop {
        let f = h.frame().await;
        if f["id"] == 3 {
            assert_eq!(f["result"], json!({}));
            break;
        }
        let u = &f["params"]["update"];
        if u["sessionUpdate"] == "agent_message_chunk" {
            seen.push(u["content"]["text"].clone());
        }
        if u["state"] == "idle" {
            seen.push(u["stopReason"].clone());
        }
    }
    h.finish().await;
    assert_eq!(
        seen,
        vec![json!("offline"), json!("live"), json!("cancelled")]
    );
}

#[tokio::test]
async fn private_timeout_then_disconnect_recovers_input() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "hello").await;
    let submit = c.call("session.submit").await;
    h.request(4, "session/close", json!({"sessionId":"session"}))
        .await;
    h.barrier(&mut c, 5).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(31)).await;
    tokio::time::resume();
    for id in [3, 4] {
        assert_eq!(h.answer(id).await["error"]["code"], -32001);
    }
    fail_private_stop(&mut c, &submit).await;
    h.barrier(&mut c, 8).await;
    let gap = reconnect_read(&mut c, "fixture", 13).await;
    c.ok(
        &gap,
        page(
            13,
            json!([
                input(&submit, "mine", 9),
                terminal("mine", 10, "applied"),
                turn("active", 11, None),
                terminal("mine", 12, "consumed"),
                model_start("active", 13)
            ]),
        ),
    );
    h.state("running").await;
    h.request(6, "session/close", json!({"sessionId":"session"}))
        .await;
    c.directory("main").await;
    c.clients(2).await;
    c.answer("session.turn.get",json!({"branchId":"main","through":13,"turn":{"turnId":"active","sequence":11,"ended":false}})).await;
    c.answer(
        "session.history",
        page(
            13,
            json!([terminal("mine", 12, "consumed"), model_start("active", 13)]),
        ),
    )
    .await;
    let stop = c.call("session.stop").await;
    c.event("main", turn("active", 14, Some("cancelled")));
    c.ok(&stop, json!({}));
    assert_eq!(c.next_method().await, "session.detach");
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    assert_eq!(h.answer(6).await["result"], json!({}));
    h.finish().await;
}

fn freeze_backlog_time() -> tokio::task::JoinHandle<()> {
    tokio::time::pause();
    tokio::spawn(async {
        loop {
            tokio::task::yield_now().await;
        }
    })
}

async fn backlogged() -> (Harness, Controls) {
    let (mut h, mut c) = open(false).await;
    let mut req = reconnect_read(&mut c, "fixture", 216).await;
    h.request(
        3,
        "session/resume",
        json!({"sessionId":"other","cwd":"/tmp"}),
    )
    .await;
    c.answer("session.attach", json!({"sequence":8})).await;
    c.directory("main").await;
    c.answer("session.turn.get",json!({"branchId":"main","through":8,"turn":{"turnId":"other-live","sequence":8,"ended":false}})).await;
    c.directory("main").await;
    h.state("running").await;
    h.answer(3).await;
    h.request(4, "session/close", json!({"sessionId":"session"}))
        .await;
    h.barrier(&mut c, 5).await;
    let clock = freeze_backlog_time();
    let part = "z".repeat(65536);
    for first in (9..=185).step_by(16) {
        let events = (first..first + 16)
            .map(|n| delta(n, "text", &part))
            .collect::<Vec<_>>();
        c.ok(
            &req,
            json!({"through":216,"nextAfter":first+15,"done":false,"events":events}),
        );
        if first < 185 {
            req = c.call("session.history").await;
        }
    }
    for _ in 0..1500 {
        tokio::task::yield_now().await;
    }
    clock.abort();
    tokio::time::resume();
    assert!(c.native.is_empty(), "must be waiting for output space");
    (h, c)
}

#[tokio::test]
async fn slow_reader_other_session_and_deadline() {
    let (mut h, mut c) = backlogged().await;
    tokio::time::pause();
    send(
        &mut h.writer,
        json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"other"}}),
    )
    .await;
    h.request(6, "session/list", json!({})).await;
    for _ in 0..64 {
        tokio::time::advance(Duration::from_millis(500)).await;
        let u = update(&mut h, "agent_message_chunk").await;
        assert_eq!(u["content"]["text"].as_str().unwrap().len(), 65536);
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
    }
    tokio::time::resume();
    let early = c.native.len();
    for _ in 64..191 {
        update(&mut h, "agent_message_chunk").await;
    }
    let mut called = Vec::new();
    for _ in 0..3 {
        let r = c.native.recv().await.unwrap();
        called.push(r["method"].clone());
        match r["method"].as_str().unwrap() {
            "session.history" => c.ok(&r, page(216, json!([]))),
            "session.stop" => {
                assert_eq!(r["params"]["sessionId"], "other");
                c.ok(&r, json!({}));
            }
            "session.list" => c.ok(&r, json!([])),
            _ => panic!("{r}"),
        }
    }
    let mut responses = Vec::new();
    while responses.len() < 2 {
        let f = h.frame().await;
        if f["id"].is_number() {
            if f["id"] == 4 {
                assert_eq!(f["error"]["code"], -32001);
            }
            responses.push(f["id"].clone());
        }
    }
    h.finish().await;
    assert!(
        early >= 2,
        "after 32s only {early} calls; after draining: {called:?}, replies {responses:?}"
    );
}

#[tokio::test]
async fn cancel_unconfirmed_input_during_gap_never_stops_successor() {
    let (mut h, mut c) = open(false).await;
    c.event("main", terminal("internal", 9, "applied"));
    h.barrier(&mut c, 6).await;
    h.unkeyed(3, "hello").await;
    let submit = c.call("session.submit").await;
    let msg = input(&submit, "mine", 10);
    let gap = reconnect_read(&mut c, "fixture", 18).await;
    h.cancel().await;
    h.barrier(&mut c, 4).await;
    c.ok(
        &gap,
        page(
            18,
            json!([
                msg.clone(),
                terminal("mine", 11, "applied"),
                turn("a", 12, None),
                terminal("mine", 13, "consumed"),
                turn("a", 14, Some("done")),
                message("other", 15),
                terminal("other", 16, "applied"),
                turn("b", 17, None),
                terminal("other", 18, "consumed")
            ]),
        ),
    );
    h.state("running").await;
    assert_eq!(h.state("idle").await["stopReason"], "end_turn");
    h.state("running").await;
    let lookup = c.call("session.input_lookup").await;
    assert_eq!(
        submit["params"]["submissionId"],
        lookup["params"]["submissionId"]
    );
    c.ok(&lookup, accepted("main", msg, "released"));
    assert_eq!(h.answer(3).await["result"]["messageId"], "mine");
    h.barrier(&mut c, 5).await;
    h.finish().await;
}

#[tokio::test]
async fn snapshot_excludes_finished_inputs_but_keeps_a_submit_bound_during_the_read() {
    for written in [15, 18] {
        let (mut h, mut c) = initialized_with(Daemon::PendingInputs).await;
        h.request(2, "session/new", json!({"cwd":"/tmp"})).await;
        c.answer("session.create", json!({"sessionId":"session"}))
            .await;
        c.answer("session.attach", json!({"sequence":8})).await;
        c.directory("main").await;
        c.answer("session.history", page(8, json!([]))).await;
        c.answer(
            "session.input.pending",
            json!({"branchId":"main","through":8,"inputs":[]}),
        )
        .await;
        c.answer(
            "session.turn.get",
            json!({"branchId":"main","through":8,"turn":null}),
        )
        .await;
        assert_eq!(h.reply(2).await["result"]["sessionId"], "session");
        release_before_start(&mut h, &mut c).await;
        h.unkeyed(4, "late").await;
        let submit = c.call("session.submit").await;
        c.event("main", changed("child", 11));
        c.answer(
            "session.turn.get",
            json!({
                "branchId":"child", "through":8,
                "turn":{"turnId":"other","sequence":8,"ended":false}
            }),
        )
        .await;
        c.answer(
            "session.input.pending",
            json!({"branchId":"child","through":8,"inputs":[]}),
        )
        .await;
        c.directory("child").await;
        h.state("running").await;
        c.event("main", changed("main", 17));
        let turn = c.call("session.turn.get").await;
        c.ok(
            &turn,
            json!({
                "branchId":"main", "through":17,
                "turn":{"turnId":"past","sequence":16,"ended":true}
            }),
        );
        let scan = c.latest_turn_scan(&turn, 17).await;
        c.ok(&scan, page(17, json!([])));
        let pending = c.call("session.input.pending").await;
        assert_eq!(pending["params"]["through"], 17);
        c.ok(
            &submit,
            receipt("main", input(&submit, "late", written), "released"),
        );
        assert_eq!(h.answer(4).await["result"]["messageId"], "late");
        c.ok(
            &pending,
            json!({"branchId":"main","through":17,"inputs":[]}),
        );
        c.directory("main").await;
        h.state("idle").await;
        h.cancel().await;
        let stop = c.stop_submission().await;
        assert_eq!(
            stop["params"]["submissionId"],
            submit["params"]["submissionId"]
        );
        c.ok(&stop, turn_stopped(19));
        assert!(collect_stops(&mut h, &mut c, 5).await.is_empty());
        h.finish().await;
    }
}

#[tokio::test]
async fn switching_back_retires_inputs_consumed_live_or_found_in_history() {
    for live in [true, false] {
        let (mut h, mut c) = open(false).await;
        release_before_start(&mut h, &mut c).await;
        c.event("main", changed("child", 11));
        c.answer(
            "session.turn.get",
            json!({
                "branchId":"child", "through":8,
                "turn":{"turnId":"other","sequence":8,"ended":false}
            }),
        )
        .await;
        c.directory("child").await;
        h.state("running").await;
        let events = [
            turn("mine", 12, None),
            terminal("one", 13, "consumed"),
            turn("mine", 14, Some("done")),
        ];
        if live {
            for event in &events {
                c.event("main", event.clone());
            }
            c.event("main", changed("main", 15));
        } else {
            c.frames.send(json!("fixture")).unwrap();
            assert_eq!(c.next_method().await, "reconnected");
            c.answer("session.attach", json!({"sequence":15})).await;
            c.directory("main").await;
        }
        let read = c.call("session.turn.get").await;
        c.ok(
            &read,
            json!({
                "branchId":"main", "through":15,
                "turn":{"turnId":"mine","sequence":14,"ended":true}
            }),
        );
        let scan = c.latest_turn_scan(&read, 15).await;
        c.ok(
            &scan,
            page(15, if live { json!([]) } else { json!(events) }),
        );
        c.directory("main").await;
        h.state("idle").await;
        h.cancel().await;
        assert!(collect_stops(&mut h, &mut c, 4).await.is_empty());
        h.finish().await;
    }
}

#[tokio::test]
async fn cancel_only_targets_the_old_branch_until_the_new_default_is_known() {
    for reconnect in [false, true] {
        let (mut h, mut c) = open(false).await;
        c.event("main", turn("mine", 9, None));
        h.state("running").await;
        if reconnect {
            c.frames.send(json!("fixture")).unwrap();
            assert_eq!(c.next_method().await, "reconnected");
            c.answer("session.attach", json!({"sequence":10})).await;
            let directory = c.call("session.branches").await;
            h.cancel().await;
            h.barrier(&mut c, 5).await;
            c.ok(&directory,json!({"defaultBranchId":"child","branches":[{"branchId":"main","head":10,"state":"open"},{"branchId":"child","head":8,"state":"open"}]}));
        } else {
            c.event("main", changed("child", 10));
        }
        let read = c.call("session.turn.get").await;
        assert_eq!(read["params"]["branchId"], "child");
        h.cancel().await;
        h.barrier(&mut c, 3).await;
        c.ok(&read,json!({"branchId":"child","through":8,"turn":{"turnId":"other","sequence":8,"ended":false}}));
        c.directory("child").await;
        assert_eq!(h.state("idle").await["stopReason"], "error");
        h.state("running").await;
        if reconnect {
            let stop = c.call("session.stop").await;
            assert_eq!(stop["params"]["branchId"], "main");
            assert_eq!(stop["params"]["turnId"], "mine");
            c.ok(&stop, json!({"stopped":false}));
        }
        h.barrier(&mut c, 4).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn cancel_during_switch_leaves_the_original_compaction_running() {
    let (mut h, mut c) = open(false).await;
    c.event("main", compacting(9));
    h.state("running").await;
    c.event("main", changed("child", 10));
    let read = c.call("session.turn.get").await;
    h.cancel().await;
    h.barrier(&mut c, 3).await;
    c.ok(&read, json!({"branchId":"child","through":0,"turn":null}));
    c.directory("child").await;
    assert_eq!(h.state("idle").await["stopReason"], "error");
    h.barrier(&mut c, 4).await;
    h.finish().await;
}

#[tokio::test]
async fn change_after_directory_in_first_page() {
    for during_page in [false, true] {
        let (mut h, mut c) = open(false).await;
        c.event("main", turn("old", 9, None));
        h.state("running").await;
        let read = reconnect_read(&mut c, "fixture", 9).await;
        let change = changed("child", 10);
        c.event("main", change.clone());
        h.barrier(&mut c, 3).await;
        h.cancel().await;
        h.barrier(&mut c, 5).await;
        c.ok(
            &read,
            if during_page {
                page(10, json!([change]))
            } else {
                page(9, json!([]))
            },
        );
        let snapshot = c.call("session.turn.get").await;
        assert_eq!(snapshot["params"]["branchId"], "child");
        c.ok(&snapshot,json!({"branchId":"child","through":8,"turn":{"turnId":"child-run","sequence":8,"ended":false}}));
        c.directory("child").await;
        assert_eq!(h.state("idle").await["stopReason"], "error");
        h.state("running").await;
        reload_warning(&mut h).await;
        check_cancellation_warning(&[update(&mut h, "notice").await]);
        c.event("child", delta(9, "text", "from-child"));
        assert_eq!(
            update(&mut h, "agent_message_chunk").await["content"]["text"],
            "from-child"
        );
        h.barrier(&mut c, 4).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn continuous_low_backlog_allows_reconnect_to_progress() {
    let (mut h, mut c) = backlogged().await;
    for _ in 0..185 {
        update(&mut h, "agent_message_chunk").await;
    }
    for n in 0..32 {
        let mut event = delta(n + 9, "text", &"b".repeat(65536));
        event["data"]["turn_id"] = json!("other-live");
        event["data"]["request_id"] = json!("b");
        c.frames.send(json!({"jsonrpc":"2.0","method":"session.event","params":{"sessionId":"other","branchId":"main","event":event}})).unwrap();
        for _ in 0..32 {
            tokio::task::yield_now().await;
        }
        update(&mut h, "agent_message_chunk").await;
        if let Ok(read) = c.native.try_recv() {
            assert_eq!(read["method"], "session.history");
            assert_eq!(read["params"]["after"], 200);
            c.ok(&read, page(216, json!([])));
            c.directory("main").await;
            c.clients(2).await;
            assert_eq!(c.next_method().await, "session.detach");
            assert_eq!(h.answer(4).await["result"], json!({}));
            h.finish().await;
            return;
        }
    }
    panic!("reconnect stalled while another session kept the queue nonempty");
}

#[tokio::test]
async fn replay_recognizes_private_input_after_change_away_and_back() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "hello").await;
    let submit = c.call("session.submit").await;
    h.request(4, "session/close", json!({"sessionId":"session"}))
        .await;
    h.barrier(&mut c, 5).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(31)).await;
    tokio::time::resume();
    for id in [3, 4] {
        assert_eq!(h.answer(id).await["error"]["code"], -32001);
    }
    fail_private_stop(&mut c, &submit).await;
    h.barrier(&mut c, 10).await;
    let events = json!([
        input(&submit, "mine", 9),
        terminal("mine", 10, "applied"),
        turn("a", 11, None),
        terminal("mine", 12, "consumed"),
        model_start("a", 13),
        changed("child", 14),
        changed("main", 15)
    ]);
    let tree = |branch: &str, head: u64| {
        json!({"defaultBranchId":branch,"branches":[
        {"branchId":"main","state":"open","head":head},{"branchId":"child","state":"open","head":0}]})
    };
    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    c.answer("session.attach", json!({"sequence":14})).await;
    c.answer("session.branches", tree("child", 14)).await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"child","through":0,"turn":null}),
    )
    .await;
    c.answer("session.branches", tree("child", 14)).await;
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
    h.barrier(&mut c, 6).await;
    c.event("main", changed("main", 15));
    let active =
        json!({"branchId":"main","through":15,"turn":{"turnId":"a","sequence":11,"ended":false}});
    c.answer("session.turn.get", active.clone()).await;
    c.answer(
        "session.history",
        page(15, json!(events.as_array().unwrap()[3..])),
    )
    .await;
    c.answer("session.branches", tree("main", 15)).await;
    h.state("running").await;
    h.request(7, "session/resume", replay()).await;
    c.answer("session.attach", json!({"sequence":15})).await;
    c.answer("session.branches", tree("main", 15)).await;
    c.answer("session.history", page(15, events)).await;
    c.answer("session.branches", tree("main", 15)).await;
    assert_eq!(update(&mut h, "user_message").await["messageId"], "mine");
    update(&mut h, "replay_complete").await;
    h.state("running").await;
    assert!(h.answer(7).await["result"].is_object());
    h.request(8, "session/close", json!({"sessionId":"session"}))
        .await;
    c.answer("session.branches", tree("main", 15)).await;
    c.clients(2).await;
    let mut stopped = false;
    loop {
        tokio::select! {
            m=c.methods.recv()=>{assert_eq!(m.unwrap(),"session.detach");break;}
            req=c.native.recv()=>{
                let req=req.unwrap();
                match req["method"].as_str().unwrap(){
                    "session.turn.get" if req["params"]["branchId"]=="child"=>c.ok(&req,json!({"branchId":"child","through":0,"turn":null})),
                    "session.turn.get"=>c.ok(&req,active.clone()),
                    "session.history"=>c.ok(&req,page(15,json!([terminal("mine",12,"consumed"),model_start("a",13)]))),
                    "session.stop"=>{assert_eq!(req["params"]["branchId"],"main");assert_eq!(req["params"]["turnId"],"a");stopped=true;c.event("main",turn("a",16,Some("cancelled")));c.ok(&req,json!({}));}
                    _=>panic!("{req}"),
                }
            }
        }
    }
    h.state("idle").await;
    assert!(h.answer(8).await["result"].is_object());
    h.barrier(&mut c, 9).await;
    h.finish().await;

    assert!(stopped);
}

#[tokio::test]
async fn external_close_before_last_delivery() {
    for timeout in [false, true] {
        let (mut h, mut c) = open(false).await;
        c.event("main", turn("t", 9, None));
        h.state("running").await;
        let mut read = reconnect_read(&mut c, "fixture", 217).await;
        update(&mut h, "session_info_update").await;
        h.request(3, "session/close", json!({"sessionId":"session"}))
            .await;
        h.barrier(&mut c, 4).await;
        let clock = freeze_backlog_time();
        if timeout {
            tokio::time::advance(Duration::from_secs(28)).await;
        }
        let part = "a".repeat(65531);
        for first in (10..=186).step_by(16) {
            let events = (first..first + 16)
                .map(|n| delta(n, "text", &format!("{n:05}{part}")))
                .collect::<Vec<_>>();
            c.ok(
                &read,
                json!({"through":217,"nextAfter":first+15,"done":false,"events":events}),
            );
            if first != 186 {
                read = c.call("session.history").await;
            }
        }
        for _ in 0..1500 {
            tokio::task::yield_now().await;
        }
        assert!(c.native.is_empty());
        c.frames
            .send(
                json!({"jsonrpc":"2.0","method":"session.closed","params":{"sessionId":"session"}}),
            )
            .unwrap();
        for _ in 0..32 {
            tokio::task::yield_now().await;
        }
        if timeout {
            tokio::time::advance(Duration::from_secs(3)).await;
        }
        clock.abort();
        tokio::time::resume();
        if timeout {
            assert_eq!(h.answer(3).await["error"]["code"], -32001);
            h.request(5, "session/close", json!({"sessionId":"session"}))
                .await;
            assert_eq!(h.answer(5).await["result"], json!({}));
        } else {
            for n in 10..=201 {
                let u = update(&mut h, "agent_message_chunk").await;
                assert_eq!(
                    &u["content"]["text"].as_str().unwrap()[..5],
                    format!("{n:05}")
                );
            }
            assert_eq!(h.state("idle").await["stopReason"], "cancelled");
            assert_eq!(h.answer(3).await["result"], json!({}));
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn replay_reports_each_new_end_once_and_only_interrupts_explain_failure() {
    for (live, in_cut, interrupted) in [
        (true, false, true),
        (true, true, true),
        (true, true, false),
        (false, true, true),
    ] {
        let (mut h, mut c) = open(false).await;
        let start = turn("mine", 9, None);
        c.event("main", start.clone());
        h.state("running").await;
        let read = begin(&mut h, &mut c, 3).await;
        h.cancel().await;
        let stop = c.call("session.stop").await;
        assert_eq!(stop["params"]["turnId"], "mine");
        let mut end = turn("mine", 11, Some("failed"));
        end["data"] = json!({"turn_id":"mine","status":"failed","error":"stopping"});
        let mut tail = Vec::new();
        if interrupted {
            tail.push(interrupt(10));
        }
        tail.push(end);
        if live {
            for event in &tail {
                c.event("main", event.clone());
            }
            h.barrier(&mut c, 4).await;
        }
        let mut history = vec![start];
        if in_cut {
            history.extend(tail);
        }
        c.ok(&read, page(if in_cut { 11 } else { 9 }, json!(history)));
        c.directory("main").await;
        update(&mut h, "replay_complete").await;
        assert_eq!(
            h.state("idle").await["stopReason"],
            if interrupted { "cancelled" } else { "error" }
        );
        assert_eq!(h.frame().await["id"], 3);
        c.ok(&stop, json!({"stopped":interrupted}));
        h.barrier(&mut c, 5).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn replay_withdrawal_stops_the_turn_visible_at_keypress_before_releasing_updates() {
    for before in [true, false] {
        for fail in [true, false] {
            let (mut h, mut c) = open(false).await;
            c.event("main", turn("a", 9, None));
            h.state("running").await;
            h.unkeyed(3, "held").await;
            c.queued("held", 10).await;
            h.barrier(&mut c, 4).await;
            let read = begin(&mut h, &mut c, 5).await;
            let withdraw = if before {
                h.cancel().await;
                Some(c.stop_submission().await)
            } else {
                None
            };
            c.event("main", turn("a", 11, Some("done")));
            c.event("main", turn("b", 12, None));
            h.barrier(&mut c, 6).await;
            if let Some(withdraw) = withdraw {
                c.ok(&withdraw, withdrawn(13));
            } else {
                h.cancel().await;
                let _withdraw = c.stop_submission().await;
                c.event("main", terminal("held", 13, "deleted"));
            }
            let stop = c.call("session.stop").await;
            assert_eq!(stop["params"]["branchId"], "main");
            assert_eq!(stop["params"]["turnId"], if before { "a" } else { "b" });
            let reply = h.frame().await;
            assert_eq!(reply["id"], 3);
            assert_eq!(reply["error"]["code"], -32800);
            if fail {
                c.reject(&read, "failed");
                assert_eq!(h.frame().await["error"]["code"], -32001);
            } else {
                c.ok(&read, page(9, json!([turn("a", 9, None)])));
                c.directory("main").await;
                update(&mut h, "replay_complete").await;
            }
            assert_eq!(h.state("idle").await["stopReason"], "end_turn");
            h.state("running").await;
            if !fail {
                assert_eq!(h.frame().await["id"], 5);
            }
            h.cancel().await;
            if before {
                let next = c.call("session.stop").await;
                assert_eq!(next["params"]["turnId"], "b");
                c.ok(&next, json!({"stopped":false}));
            }
            h.barrier(&mut c, 7).await;
            c.ok(&stop, json!({"stopped":false}));
            h.finish().await;
        }
    }
}

#[tokio::test]
async fn replay_cannot_stop_an_unsent_compact() {
    let id = "replay-unsent";
    let (mut h, mut c) = open_session(false, id).await;
    let (paused, release) = dim_acp::lookup_gate::install(format!("compact:{id}"));
    h.request(
        3,
        "session/prompt",
        json!({"sessionId":id,"prompt":[{"type":"text","text":"/compact"}]}),
    )
    .await;
    h.answer(3).await;
    h.state("running").await;
    timeout_at(c.deadline, paused).await.unwrap().unwrap();
    let mut params = replay();
    params["sessionId"] = json!(id);
    h.request(4, "session/resume", params).await;
    c.answer("session.attach", json!({"sequence":1})).await;
    c.directory("main").await;
    let read = c.call("session.history").await;
    send(
        &mut h.writer,
        json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":id}}),
    )
    .await;
    assert!(collect_stops(&mut h, &mut c, 5).await.is_empty());
    c.ok(&read, page(8, json!([])));
    c.directory("main").await;
    update(&mut h, "replay_complete").await;
    h.state("running").await;
    assert!(h.answer(4).await["result"].is_object());
    release.send(()).unwrap();
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    assert!(collect_stops(&mut h, &mut c, 7).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn repeat_cancel_during_switch_waits_only_for_inputs_on_the_destination() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "old").await;
    let old_event = c.queued("old", 9).await;
    h.prompt(4, "first").await;
    let lookup = c.call("session.input_lookup").await;
    c.ok(
        &lookup,
        accepted("child", input(&lookup, "first", 4), "queued"),
    );
    h.prompt(5, "second").await;
    let late = c.call("session.input_lookup").await;
    c.event("main", changed("child", 10));
    let snapshot = c.call("session.turn.get").await;
    c.event("child", turn("other", 6, None));
    h.barrier(&mut c, 6).await;
    h.cancel().await;
    let mut first = c.stop_submission().await;
    let mut old = c.stop_submission().await;
    if first["params"]["submissionId"] == old_event["data"]["submission_id"] {
        std::mem::swap(&mut first, &mut old);
    }
    assert_eq!(
        first["params"]["submissionId"],
        lookup["params"]["submissionId"]
    );
    assert_eq!(
        old["params"]["submissionId"],
        old_event["data"]["submission_id"]
    );
    c.ok(
        &late,
        accepted("child", input(&late, "second", 5), "queued"),
    );
    let second = c.stop_submission().await;
    assert_eq!(
        second["params"]["submissionId"],
        late["params"]["submissionId"]
    );
    h.cancel().await;
    h.barrier(&mut c, 7).await;
    c.ok(&first, withdrawn(7));
    assert_eq!(h.answer(4).await["error"]["code"], -32800);
    assert!(collect_stops(&mut h, &mut c, 8).await.is_empty());
    c.ok(&second, withdrawn(8));
    assert_eq!(h.answer(5).await["error"]["code"], -32800);
    let stop = c.call("session.stop").await;
    assert_eq!(stop["params"]["branchId"], "child");
    assert_eq!(stop["params"]["turnId"], "other");
    c.ok(&stop, json!({"stopped":false}));
    c.ok(&old, withdrawn(11));
    assert_eq!(h.answer(3).await["error"]["code"], -32800);
    c.ok(
        &snapshot,
        json!({"branchId":"child","through":9,"turn":{"turnId":"other","sequence":9,"ended":true}}),
    );
    let scan = c.latest_turn_scan(&snapshot, 9).await;
    c.ok(&scan, page(9, json!([])));
    c.directory("child").await;
    assert!(collect_stops(&mut h, &mut c, 10).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn replay_cancellation_follows_announced_turns_on_the_new_default() {
    let (mut h, mut c) = open(false).await;
    c.event("main", turn("a", 9, None));
    h.state("running").await;
    let read = begin(&mut h, &mut c, 3).await;
    h.cancel().await;
    let first = c.call("session.stop").await;
    assert_eq!(first["params"]["turnId"], "a");
    c.event("main", changed("child", 10));
    h.barrier(&mut c, 4).await;
    h.cancel().await;
    h.barrier(&mut c, 5).await;
    c.event("child", turn("b", 8, None));
    c.event("main", changed("main", 9));
    h.barrier(&mut c, 6).await;
    h.cancel().await;
    let second = c.call("session.stop").await;
    assert_eq!(second["params"]["branchId"], "child");
    assert_eq!(second["params"]["turnId"], "b");
    c.ok(&first, json!({"stopped":false}));
    c.ok(&second, json!({"stopped":false}));
    c.ok(&read, page(9, json!([turn("a", 9, None)])));
    c.directory("child").await;
    assert_eq!(h.frame().await["error"]["code"], -32001);
    c.switched("child").await;
    h.state("idle").await;
    h.barrier(&mut c, 7).await;
    h.finish().await;
}

async fn defer_compaction_stop_during_replay() -> (Harness, Controls, Value, Value) {
    let (mut h, mut c) = open(false).await;
    c.event("main", compacting(9));
    h.state("running").await;
    h.unkeyed(3, "/compact").await;
    let compact = c.call("session.context.compact").await;
    h.answer(3).await;
    let read = begin(&mut h, &mut c, 4).await;
    c.event("main", compacted(10, 9, "completed"));
    h.barrier(&mut c, 5).await;
    h.cancel().await;
    assert!(collect_stops(&mut h, &mut c, 6).await.is_empty());
    (h, c, compact, read)
}

#[tokio::test]
async fn replay_discards_a_deferred_compaction_stop_when_another_turn_starts() {
    let (mut h, mut c, compact, read) = defer_compaction_stop_during_replay().await;
    c.event("main", turn("other", 11, None));
    let mut start = compacting(13);
    start["data"]["turn_id"] = json!("other");
    c.event("main", start);
    assert!(collect_stops(&mut h, &mut c, 8).await.is_empty());
    c.ok(&read, page(9, json!([compacting(9)])));
    c.directory("main").await;
    assert_eq!(
        update(&mut h, "compaction_update").await["status"],
        "in_progress"
    );
    update(&mut h, "replay_complete").await;
    h.state("running").await;
    assert!(h.answer(4).await["result"].is_object());
    h.unkeyed(10, "next").await;
    c.queued("next", 14).await;
    c.event("main", compacted(15, 13, "completed"));
    c.ok(&compact, json!({"status":"completed","sequence":15}));
    h.barrier(&mut c, 11).await;
    c.event("main", turn("other", 16, Some("done")));
    assert_eq!(h.state("idle").await["stopReason"], "end_turn");
    assert!(collect_stops(&mut h, &mut c, 12).await.is_empty());
    c.event("main", terminal("next", 17, "applied"));
    assert_eq!(h.answer(10).await["result"]["messageId"], "next");
    h.finish().await;
}

#[tokio::test]
async fn replay_defers_cancellation_until_the_new_manual_compaction_starts() {
    let (mut h, mut c, compact, read) = defer_compaction_stop_during_replay().await;
    c.event("main", compacting(12));
    let stop = c.call("session.stop").await;
    assert_eq!(
        stop["params"],
        json!({"sessionId":"session","branchId":"main"})
    );
    c.event("main", compacted(13, 12, "cancelled"));
    c.ok(&stop, json!({"sequence":13}));
    c.reject(&compact, "compaction_cancelled");
    h.barrier(&mut c, 8).await;
    c.ok(&read, page(9, json!([compacting(9)])));
    c.directory("main").await;
    assert_eq!(
        update(&mut h, "compaction_update").await["status"],
        "in_progress"
    );
    update(&mut h, "replay_complete").await;
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    assert!(h.answer(4).await["result"].is_object());
    assert!(collect_stops(&mut h, &mut c, 9).await.is_empty());
    h.finish().await;
}

fn cancelled_before_start(sequence: u64, command: u64) -> Value {
    json!({"id":"end","sequence":sequence,"create_at":1,"type":"context","name":"compaction",
        "data":{"command":command,"through":command,"status":"cancelled","reason":"stopped"}})
}

#[tokio::test]
async fn replay_tracks_manual_acceptance_across_the_history_cut() {
    let ended = cancelled_before_start(10, 9);
    for (live_end, history, pending) in [
        (true, page(9, json!([compact_command(9)])), false),
        (false, page(10, json!([compact_command(9), ended])), false),
        (false, page(10, json!([compact_command(9)])), true),
        (false, page(8, json!([])), true),
    ] {
        let (mut h, mut c) = open(false).await;
        h.unkeyed(3, "/compact").await;
        let compact = c.call("session.context.compact").await;
        h.answer(3).await;
        h.state("running").await;
        let read = begin(&mut h, &mut c, 4).await;
        c.event("main", compact_command(9));
        if live_end {
            c.event("main", ended.clone());
        }
        h.barrier(&mut c, 5).await;
        let replayed_end = !live_end && !pending;
        c.ok(&read, history);
        c.directory("main").await;
        if replayed_end {
            assert_eq!(
                update(&mut h, "compaction_update").await["status"],
                "cancelled"
            );
        }
        update(&mut h, "replay_complete").await;
        h.state("running").await;
        assert!(h.answer(4).await["result"].is_object());
        h.cancel().await;
        if !pending {
            assert!(collect_stops(&mut h, &mut c, 6).await.is_empty());
            c.event("main", compact_command(11));
        }
        assert_eq!(collect_stops(&mut h, &mut c, 8).await, ["main"]);
        c.reject(&compact, "compaction_cancelled");
        assert_eq!(h.state("idle").await["stopReason"], "cancelled");
        h.finish().await;
    }
}

#[tokio::test]
async fn reconnect_keeps_a_manual_acceptance_until_start_or_end() {
    for (events, pending) in [
        (json!([]), true),
        (json!([cancelled_before_start(10, 9)]), false),
        (
            json!([compacting(10), compacted(11, 10, "completed")]),
            false,
        ),
    ] {
        let (mut h, mut c) = open(false).await;
        c.event("main", compact_command(9));
        h.barrier(&mut c, 3).await;
        let read = reconnect_read(&mut c, "fixture", 11).await;
        c.ok(&read, page(11, events));
        h.unkeyed(4, "/compact").await;
        let compact = c.call("session.context.compact").await;
        h.answer(4).await;
        h.state("running").await;
        h.cancel().await;
        if !pending {
            assert!(collect_stops(&mut h, &mut c, 5).await.is_empty());
            c.event("main", compact_command(12));
        }
        assert_eq!(collect_stops(&mut h, &mut c, 7).await, ["main"]);
        c.reject(&compact, "compaction_cancelled");
        assert_eq!(h.state("idle").await["stopReason"], "cancelled");
        h.finish().await;
    }
}

#[tokio::test]
async fn recovery_does_not_reuse_an_old_compaction_acceptance() {
    for branch in ["main", "child"] {
        let (mut h, mut c) = open(false).await;
        c.event("main", compact_command(9));
        h.barrier(&mut c, 3).await;
        if branch == "main" {
            let read = reconnect_read(&mut c, "replacement", 10).await;
            c.ok(&read, page(10, json!([])));
        } else {
            c.event("main", changed("child", 10));
            c.switched("child").await;
            h.unkeyed(4, "/compact").await;
            h.changed(4).await;
            h.reload(&mut c, "child", 8).await;
        }
        h.unkeyed(4, "/compact").await;
        let compact = c.call("session.context.compact").await;
        assert_eq!(compact["params"]["branchId"], branch);
        h.answer(4).await;
        h.state("running").await;
        h.cancel().await;
        assert!(collect_stops(&mut h, &mut c, 5).await.is_empty());
        c.event(branch, compacting(12));
        assert_eq!(collect_stops(&mut h, &mut c, 7).await, [branch]);
        c.event(branch, compacted(13, 12, "cancelled"));
        c.reject(&compact, "compaction_cancelled");
        assert_eq!(h.state("idle").await["stopReason"], "cancelled");
        h.finish().await;
    }
}

#[tokio::test]
async fn replay_requires_a_fresh_cancel_after_a_compact_reply_without_a_sequence() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "/compact").await;
    let compact = c.call("session.context.compact").await;
    h.answer(3).await;
    h.state("running").await;
    let read = begin(&mut h, &mut c, 4).await;
    h.cancel().await;
    assert!(collect_stops(&mut h, &mut c, 14).await.is_empty());
    c.event("main", compact_command(9));
    let first = c.call("session.stop").await;
    c.event("main", compacting(11));
    h.barrier(&mut c, 5).await;
    h.cancel().await;
    assert!(collect_stops(&mut h, &mut c, 6).await.is_empty());
    c.ok(&read, page(8, json!([])));
    c.directory("main").await;
    update(&mut h, "replay_complete").await;
    h.state("running").await;
    assert!(h.answer(4).await["result"].is_object());
    assert!(collect_stops(&mut h, &mut c, 8).await.is_empty());
    c.reject(&compact, "compaction_cancelled");
    assert!(collect_stops(&mut h, &mut c, 10).await.is_empty());
    c.ok(&first, json!({}));
    assert!(collect_stops(&mut h, &mut c, 12).await.is_empty());
    h.cancel().await;
    assert_eq!(collect_stops(&mut h, &mut c, 16).await, ["main"]);
    c.event("main", compacted(12, 11, "cancelled"));
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    h.finish().await;
}

async fn cancel_while_withdrawing_edited_input(start: bool) -> (Harness, Controls, Value, Value) {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "/compact").await;
    let compact = c.call("session.context.compact").await;
    h.answer(3).await;
    h.state("running").await;
    c.event("main", compact_command(9));
    if start {
        c.event("main", compacting(10));
    }
    h.unkeyed(4, "held").await;
    let held = c.queued("held", 11).await;
    c.event(
        "main",
        json!({"id":"edited","sequence":12,"create_at":1,"type":"input","name":"message",
        "data":{"mode":"queue","user":{"content":[{"type":"text","text":"edited"}]}}}),
    );
    c.event("main", replaced("held", "edited", 13));
    h.barrier(&mut c, 5).await;
    h.cancel().await;
    let withdraw = c.stop_submission().await;
    assert_eq!(
        withdraw["params"]["submissionId"],
        held["data"]["submission_id"]
    );
    (h, c, compact, withdraw)
}

#[tokio::test]
async fn replay_blocks_a_stale_stop_before_final_branch_verification() {
    let (mut h, mut c, compact, withdraw) = cancel_while_withdrawing_edited_input(true).await;
    c.event("main", terminal("edited", 15, "deleted"));
    h.barrier(&mut c, 6).await;
    let read = begin(&mut h, &mut c, 7).await;
    c.ok(
        &read,
        page(
            18,
            json!([
                compact_command(9),
                compacting(10),
                compacted(16, 10, "completed"),
                compact_command(17),
                compacting(18)
            ]),
        ),
    );
    let verify = c.call("session.branches").await;
    c.ok(&withdraw, withdrawn(15));
    assert_eq!(h.answer(4).await["error"]["code"], -32800);
    assert!(collect_stops(&mut h, &mut c, 10).await.is_empty());
    c.ok(
        &verify,
        json!({"defaultBranchId":"main","branches":[{"branchId":"main","head":18,"state":"open"}]}),
    );
    assert!(h.answer(7).await["result"].is_object());
    c.ok(&compact, json!({"status":"completed","sequence":16}));
    assert!(collect_stops(&mut h, &mut c, 12).await.is_empty());
    h.cancel().await;
    assert_eq!(collect_stops(&mut h, &mut c, 14).await, ["main"]);
    c.event("main", compacted(19, 18, "cancelled"));
    h.finish().await;
}

#[tokio::test]
async fn failed_replay_observes_manual_ends_before_loading_images_but_not_the_page_cut() {
    let (mut h, mut c, compact, withdraw) = cancel_while_withdrawing_edited_input(true).await;
    c.event("main", terminal("edited", 15, "deleted"));
    h.barrier(&mut c, 6).await;
    let first = begin(&mut h, &mut c, 7).await;
    c.ok(
        &first,
        json!({"through":30, "done":false, "nextAfter":10,
        "events":[compact_command(9),compacting(10)]}),
    );
    c.answer(
        "session.history",
        page(
            30,
            json!([
                image("img", 11),
                terminal("img", 12, "applied"),
                compacted(16, 10, "completed")
            ]),
        ),
    )
    .await;
    let image_read = c.call("attachment.read").await;
    c.ok(&withdraw, withdrawn(15));
    assert_eq!(h.answer(4).await["error"]["code"], -32800);
    assert!(collect_stops(&mut h, &mut c, 8).await.is_empty());
    c.reject(&image_read, "storage_failed");
    assert_eq!(h.answer(7).await["error"]["code"], -32001);
    assert!(collect_stops(&mut h, &mut c, 10).await.is_empty());
    c.event("main", compacted(16, 10, "completed"));
    c.event("main", compact_command(17));
    c.event("main", compacting(18));
    c.ok(&compact, json!({"status":"completed","sequence":16}));
    assert!(collect_stops(&mut h, &mut c, 12).await.is_empty());
    h.cancel().await;
    assert_eq!(collect_stops(&mut h, &mut c, 14).await, ["main"]);
    c.event("main", compacted(19, 18, "cancelled"));
    h.finish().await;
}

#[tokio::test]
async fn reconnect_stops_the_same_compaction_accepted_before_disconnect() {
    for early in [true, false] {
        let (mut h, mut c, _, _) = cancel_while_withdrawing_edited_input(early).await;
        let read = reconnect_read(&mut c, "fixture", 17).await;
        assert_eq!(read["params"]["after"], 13);
        let mut start = compacting(17);
        start["data"]["command"] = json!(9);
        start["data"]["through"] = json!(9);
        c.ok(
            &read,
            page(17, if early { json!([]) } else { json!([start]) }),
        );
        let stop = c.stop_submission().await;
        c.ok(&stop, withdrawn(18));
        assert_eq!(h.answer(4).await["error"]["code"], -32800);
        assert_eq!(collect_stops(&mut h, &mut c, 8).await, ["main"]);
        c.event(
            "main",
            compacted(19, if early { 10 } else { 17 }, "cancelled"),
        );
        h.finish().await;
    }
}

#[tokio::test]
async fn refresh_after_switching_back_never_stops_a_later_compaction() {
    for turn_after in [false, true] {
        let (mut h, mut c, compact, withdraw) = cancel_while_withdrawing_edited_input(true).await;
        c.event("main", terminal("edited", 15, "deleted"));
        h.barrier(&mut c, 6).await;
        c.event("main", changed("child", 16));
        let child = c.call("session.turn.get").await;
        assert_eq!(child["params"]["branchId"], "child");
        c.event("main", compacted(17, 10, "completed"));
        c.event(
            "main",
            json!({"sequence":18,"create_at":1,"id":"config",
            "type":"context","name":"configured","data":{"provider_id":"test","model_id":"model"}}),
        );
        if turn_after {
            c.event("main", turn("intervening", 19, None));
            c.event("main", turn("intervening", 20, Some("done")));
        }
        c.event("main", compact_command(21));
        c.event("main", compacting(22));
        c.event("main", changed("main", 23));
        let current = c.call("session.turn.get").await;
        assert_eq!(current["params"]["branchId"], "main");
        assert!(collect_stops(&mut h, &mut c, 7).await.is_empty());
        let (start, end) = if turn_after { (19, 20) } else { (5, 8) };
        let last = if turn_after { "intervening" } else { "last" };
        c.ok(
            &current,
            json!({"branchId":"main","through":23,
            "turn":{"turnId":last,"sequence":end,"ended":true}}),
        );
        let latest = c.call("session.history").await;
        assert_eq!(latest["params"]["latestTurn"], true);
        c.ok(
            &latest,
            json!({"turnStart":start,"through":23,"events":[],"nextAfter":23,"done":false}),
        );
        let scan = c.call("session.history").await;
        assert_eq!(scan["params"]["after"], start);
        let mut events = if turn_after {
            vec![turn("intervening", 20, Some("done"))]
        } else {
            vec![
                turn("last", 8, Some("done")),
                compact_command(9),
                compacting(10),
                compacted(17, 10, "completed"),
            ]
        };
        events.extend([compact_command(21), compacting(22), changed("main", 23)]);
        c.ok(&scan, page(23, json!(events)));
        c.directory("main").await;
        h.barrier(&mut c, 9).await;
        c.ok(&withdraw, withdrawn(15));
        assert_eq!(h.answer(4).await["error"]["code"], -32800);
        let stops = collect_stops(&mut h, &mut c, 11).await;
        assert!(stops.is_empty());
        c.ok(&compact, json!({"status":"completed","sequence":17}));
        h.finish().await;
    }
}

async fn replay_with_compaction_and_queued_input() -> (Harness, Controls, Value, Value) {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "/compact").await;
    let compact = c.call("session.context.compact").await;
    h.answer(3).await;
    h.state("running").await;
    h.unkeyed(4, "held").await;
    c.queued("held", 9).await;
    h.barrier(&mut c, 5).await;
    let read = begin(&mut h, &mut c, 6).await;
    (h, c, compact, read)
}

async fn replay_ends_selected_compaction(visible: bool) {
    let (mut h, mut c, compact, read) = replay_with_compaction_and_queued_input().await;
    if visible {
        c.event("main", compact_command(10));
        c.event("main", compacting(11));
        h.barrier(&mut c, 7).await;
    }
    h.cancel().await;
    let withdraw = c.stop_submission().await;
    let end = compacted(12, 11, "completed");
    c.ok(
        &read,
        page(12, json!([compact_command(10), compacting(11), end])),
    );
    c.directory("main").await;
    assert_eq!(
        update(&mut h, "compaction_update").await["status"],
        "in_progress"
    );
    assert_eq!(
        update(&mut h, "compaction_update").await["status"],
        "completed"
    );
    update(&mut h, "replay_complete").await;
    assert!(h.answer(6).await["result"].is_object());
    c.event("main", end);
    c.event("main", compact_command(13));
    h.barrier(&mut c, 8).await;
    c.ok(&withdraw, withdrawn(14));
    assert_eq!(h.answer(4).await["error"]["code"], -32800);
    assert!(collect_stops(&mut h, &mut c, 9).await.is_empty());
    h.cancel().await;
    assert_eq!(collect_stops(&mut h, &mut c, 11).await, ["main"]);
    c.ok(&compact, json!({"status":"completed","sequence":12}));
    h.finish().await;
}

#[tokio::test]
async fn replay_expires_a_compaction_stop_when_history_precedes_the_live_end() {
    replay_ends_selected_compaction(true).await;
}

#[tokio::test]
async fn replay_expires_a_stop_for_the_first_compaction_seen_only_in_history() {
    replay_ends_selected_compaction(false).await;
}

#[tokio::test]
async fn replay_keeps_a_new_cancel_only_if_it_does_not_skip_live_events() {
    for skip in [false, true] {
        let (mut h, mut c, compact, read) = defer_compaction_stop_during_replay().await;
        let mut history = vec![compacting(9), compacted(10, 9, "completed")];
        if skip {
            history.extend([compact_command(11), compacting(12)]);
        }
        c.ok(&read, page(if skip { 12 } else { 10 }, json!(history)));
        c.directory("main").await;
        assert_eq!(
            update(&mut h, "compaction_update").await["status"],
            "in_progress"
        );
        assert_eq!(
            update(&mut h, "compaction_update").await["status"],
            "completed"
        );
        if skip {
            assert_eq!(
                update(&mut h, "compaction_update").await["status"],
                "in_progress"
            );
        }
        update(&mut h, "replay_complete").await;
        assert!(h.answer(4).await["result"].is_object());
        assert!(collect_stops(&mut h, &mut c, 7).await.is_empty());
        if skip {
            h.cancel().await;
        } else {
            c.event("main", compact_command(11));
            c.event("main", compacting(12));
        }
        assert_eq!(collect_stops(&mut h, &mut c, 9).await, ["main"]);
        c.event("main", compacted(13, 12, "cancelled"));
        c.reject(&compact, "compaction_cancelled");
        assert_eq!(h.state("idle").await["stopReason"], "cancelled");
        h.finish().await;
    }
}

#[tokio::test]
async fn replay_keeps_a_pending_stop_only_if_the_next_compaction_was_cancelled_too() {
    for cancel_again in [false, true] {
        let (mut h, mut c, compact, read) = replay_with_compaction_and_queued_input().await;
        c.event("main", compacting(11));
        h.barrier(&mut c, 7).await;
        h.cancel().await;
        let withdraw = c.stop_submission().await;
        c.event("main", compacted(12, 11, "completed"));
        c.event("main", compacting(14));
        h.barrier(&mut c, 8).await;
        if cancel_again {
            h.cancel().await;
            h.barrier(&mut c, 9).await;
        }
        c.ok(&compact, json!({"status":"completed","sequence":12}));
        h.barrier(&mut c, 10).await;
        c.ok(&withdraw, withdrawn(15));
        assert_eq!(h.answer(4).await["error"]["code"], -32800);
        let stops = collect_stops(&mut h, &mut c, 11).await;
        assert_eq!(stops, if cancel_again { vec!["main"] } else { vec![] });
        let (status, reason) = if cancel_again {
            ("cancelled", "cancelled")
        } else {
            ("completed", "end_turn")
        };
        c.event("main", compacted(16, 14, status));
        h.barrier(&mut c, 13).await;
        c.ok(&read, page(10, json!([])));
        c.directory("main").await;
        update(&mut h, "replay_complete").await;
        assert_eq!(h.state("idle").await["stopReason"], reason);
        assert!(h.answer(6).await["result"].is_object());
        assert!(collect_stops(&mut h, &mut c, 14).await.is_empty());
        h.finish().await;
    }
}

#[tokio::test]
async fn replay_stops_only_a_manual_compaction_still_running_after_withdrawal() {
    for ended in [true, false] {
        let (mut h, mut c) = open(false).await;
        h.unkeyed(3, "held").await;
        c.queued("held", 9).await;
        h.barrier(&mut c, 4).await;
        let read = begin(&mut h, &mut c, 5).await;
        c.event("main", compacting(10));
        h.barrier(&mut c, 6).await;
        h.cancel().await;
        let withdraw = c.stop_submission().await;
        if ended {
            c.event("main", compacted(11, 10, "completed"));
            h.barrier(&mut c, 7).await;
        }
        c.ok(&withdraw, withdrawn(12));
        assert_eq!(h.answer(3).await["error"]["code"], -32800);
        if !ended {
            let stop = c.call("session.stop").await;
            assert!(stop["params"].get("turnId").is_none());
            c.event("main", compacted(13, 10, "cancelled"));
            c.ok(&stop, json!({}));
        }
        h.barrier(&mut c, 8).await;
        c.ok(&read, page(9, json!([])));
        c.directory("main").await;
        update(&mut h, "replay_complete").await;
        h.state("running").await;
        assert_eq!(
            h.state("idle").await["stopReason"],
            if ended { "end_turn" } else { "cancelled" }
        );
        assert_eq!(h.frame().await["id"], 5);
        h.finish().await;
    }
}

#[tokio::test]
async fn withdrawal_during_a_branch_switch_cannot_stop_the_old_branch_successor() {
    for local in [false, true] {
        let (mut h, mut c) = open(false).await;
        let command = if local {
            h.unkeyed(3, "/compact").await;
            let command = c.call("session.context.compact").await;
            h.answer(3).await;
            Some(command)
        } else {
            c.event("main", compacting(9));
            None
        };
        h.state("running").await;
        h.unkeyed(4, "queued").await;
        c.queued("queued", 10).await;
        h.barrier(&mut c, 5).await;
        h.cancel().await;
        let withdraw = c.stop_submission().await;
        c.event("main", changed("child", 11));
        let snapshot = c.call("session.turn.get").await;
        assert_eq!(snapshot["params"]["branchId"], "child");
        c.event("main", compacted(12, 9, "completed"));
        c.event("main", turn("other", 13, None));
        h.barrier(&mut c, 6).await;
        c.ok(&withdraw, withdrawn(14));
        assert_eq!(h.answer(4).await["error"]["code"], -32800);
        assert!(collect_stops(&mut h, &mut c, 7).await.is_empty());
        c.ok(
            &snapshot,
            json!({"branchId":"child","through":0,"turn":null}),
        );
        c.directory("child").await;
        if let Some(command) = command {
            c.ok(&command, json!({"status":"completed","sequence":12}));
        }
        h.state("idle").await;
        assert!(collect_stops(&mut h, &mut c, 9).await.is_empty());
        h.finish().await;
    }
}

#[tokio::test]
async fn replay_delivers_background_updates_once_and_keeps_state_changes_across_the_cut() {
    let events = [
        json!({"id":"task","sequence":9,"create_at":1,"type":"exec","name":"started",
            "data":{"turn_id":"a","request_id":"r","call_id":"c","task_id":"job",
                "description":"command","output_path":"/tmp/out"}}),
        json!({"id":"end","sequence":10,"create_at":1,"type":"exec","name":"ended",
            "data":{"task_id":"job","status":"completed","result":{"content":"done"}}}),
    ];
    for (early, through) in [(2, 10), (1, 10), (0, 10), (2, 9)] {
        let (mut h, mut c) = open(false).await;
        let read = begin(&mut h, &mut c, 3).await;
        for event in &events[..early] {
            c.event("main", event.clone());
        }
        h.request(4, "session/list", json!({})).await;
        c.answer("session.list", json!([])).await;
        assert_eq!(h.frame().await["id"], 4);
        let history = if through == 10 {
            &events[..]
        } else {
            &events[..1]
        };
        c.ok(&read, page(through, json!(history)));
        c.directory("main").await;
        let replayed = update(&mut h, "tool_call_update").await;
        let id = json!(["main", "r", "c"]).to_string();
        assert_eq!(replayed["toolCallId"], id);
        assert_eq!(replayed["title"], "command");
        assert_eq!(
            replayed["status"],
            if through == 10 {
                "completed"
            } else {
                "in_progress"
            }
        );
        update(&mut h, "replay_complete").await;
        let end = if through == 10 {
            replayed
        } else {
            let state = update(&mut h, "state_update").await;
            assert_eq!(state["background"][0]["toolCallId"], id);
            update(&mut h, "tool_call_update").await
        };
        assert_eq!(end["toolCallId"], id);
        assert_eq!(end["status"], "completed");
        assert_eq!(end["content"][0]["content"]["text"], "done");
        assert_eq!(
            update(&mut h, "state_update").await["background"],
            json!([])
        );
        assert_eq!(h.frame().await["id"], 3);
        for event in &events[early..] {
            c.event("main", event.clone());
        }
        h.request(5, "session/list", json!({})).await;
        c.answer("session.list", json!([])).await;
        assert_eq!(h.frame().await["id"], 5);
        h.finish().await;
    }
}

async fn metered_session(new: bool) -> (Harness, Controls) {
    let (mut h, mut c) = start_with(Daemon::Script, true, 64 * 1024, String::new()).await;
    let init = h
        .initialize(
            1,
            json!({"protocolVersion":2,"info":{"name":"client","version":"1"},
        "capabilities":{"_meta":{"lody":{"usage":{"version":1}}}}}),
        )
        .await;
    assert_eq!(
        init["result"]["capabilities"]["_meta"]["ai.lody/usage"]["version"],
        1
    );
    if new {
        h.request(2, "session/new", json!({"cwd":"/tmp"})).await;
        c.answer("session.create", json!({"sessionId":"session"}))
            .await;
        c.attach("main").await;
    } else {
        let read = begin(&mut h, &mut c, 2).await;
        c.ok(&read, page(8, json!([])));
        c.directory("main").await;
        update(&mut h, "replay_complete").await;
    }
    assert!(h.answer(2).await["result"].is_object());
    (h, c)
}

fn metered_request(c: &Controls, branch: &str, seq: u64) -> [Value; 2] {
    let usage = json!({"id":format!("u{seq}"),"sequence":seq,"create_at":1,"type":"model","name":"usage",
        "data":{"turn_id":"t","request_id":seq.to_string(),
        "usage":{"promptTokens":7,"completionTokens":2,"totalTokens":9,"cacheReadTokens":1}}});
    let end = json!({"id":format!("e{seq}"),"sequence":seq+1,"create_at":1,"type":"step","name":"model-output-end",
        "data":{"turn_id":"t","request_id":seq.to_string(),"status":"completed","finish_reason":"end_turn"}});
    c.frames.send(json!({"jsonrpc":"2.0","method":"session.event","params":{"sessionId":"session",
        "branchId":branch,"event":usage,"usageSource":{"providerId":"p","modelId":"m","checked":true}}})).unwrap();
    c.event(branch, end.clone());
    [usage, end]
}

async fn usage_scope(h: &mut Harness, count: u64) -> String {
    let frame = h.frame().await;
    assert_eq!(frame["method"], "_lody/session/usage_update", "{frame}");
    let params = &frame["params"];
    assert_eq!(params["delta"]["modelUsage"]["p/m"]["inputTokens"], 6);
    assert_eq!(
        params["modelUsage"]["p/m"],
        json!({"inputTokens":6*count,
        "outputTokens":2*count,"cacheReadInputTokens":count})
    );
    params["_meta"]["ai.lody/usage_scope_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn replay_holds_live_usage_until_the_marker_and_counts_it_once() {
    let (mut h, mut c) = metered_session(false).await;
    let read = begin(&mut h, &mut c, 3).await;
    let events = metered_request(&c, "main", 9);
    h.request(4, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    assert_eq!(h.frame().await["id"], 4);
    c.ok(&read, page(10, json!(events)));
    c.directory("main").await;
    update(&mut h, "replay_complete").await;
    let scope = usage_scope(&mut h, 1).await;
    update(&mut h, "state_update").await;
    assert_eq!(h.frame().await["id"], 3);
    metered_request(&c, "main", 9);
    metered_request(&c, "main", 11);
    assert_eq!(usage_scope(&mut h, 2).await, scope);
    h.finish().await;
}

#[tokio::test]
async fn replay_and_default_branch_switch_preserve_the_usage_scope() {
    let (mut h, mut c) = metered_session(true).await;
    let events = metered_request(&c, "main", 9);
    let scope = usage_scope(&mut h, 1).await;
    let read = begin(&mut h, &mut c, 3).await;
    c.ok(&read, page(10, json!(events)));
    c.directory("main").await;
    update(&mut h, "replay_complete").await;
    update(&mut h, "state_update").await;
    assert_eq!(h.frame().await["id"], 3);
    metered_request(&c, "main", 11);
    assert_eq!(usage_scope(&mut h, 2).await, scope);
    c.event("main", changed("child", 13));
    c.switched("child").await;
    metered_request(&c, "child", 9);
    assert_eq!(usage_scope(&mut h, 3).await, scope);
    h.finish().await;
}

#[tokio::test]
async fn a_usage_correction_survives_switching_away_and_back_even_on_overflow() {
    for overflow in [false, true] {
        let (mut h, mut c) = metered_session(true).await;
        let usage = |c: &Controls, seq: u64, tokens: u64| {
            c.frames.send(json!({"jsonrpc":"2.0","method":"session.event","params":{
                "sessionId":"session","branchId":"main","usageSource":{"providerId":"p","modelId":"m","checked":true},
                "event":{"id":format!("u{seq}"),"sequence":seq,"create_at":1,"type":"model","name":"usage",
                    "data":{"turn_id":"t","request_id":"r","usage":{"promptTokens":tokens,
                        "completionTokens":0,"totalTokens":tokens,"cacheReadTokens":0}}}}})).unwrap();
        };
        usage(&c, 9, 5000);
        c.event("main", changed("child", 10));
        let child = c.call("session.turn.get").await;
        usage(&c, 11, 100);
        if overflow {
            for mut event in [message("before", 1), terminal("before", 2, "applied")] {
                event["padding"] = json!("x".repeat(4 * 1024 * 1024));
                c.event("child", event);
            }
        }
        c.event("main", changed("main", 12));
        let main = c.call("session.turn.get").await;
        c.event("main", json!({"id":"end","sequence":13,"create_at":1,"type":"step","name":"model-output-end",
            "data":{"turn_id":"t","request_id":"r","status":"completed","finish_reason":"end_turn"}}));
        let frame = h.frame().await;
        assert_eq!(frame["method"], "_lody/session/usage_update", "{frame}");
        assert_eq!(frame["params"]["modelUsage"]["p/m"]["inputTokens"], 100);
        for (read, branch) in [(child, "child"), (main, "main")] {
            assert_eq!(read["params"]["branchId"], branch);
            c.ok(&read,json!({"branchId":branch,"through":8,"turn":{"turnId":"last","sequence":8,"ended":true}}));
            let scan = c.latest_turn_scan(&read, 8).await;
            c.ok(&scan, page(8, json!([])));
            c.directory("main").await;
        }
        c.event("main", turn("next", 14, None));
        h.state("running").await;
        h.barrier(&mut c, 3).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn reconnect_skips_overlap_when_the_previous_batch_boundary_is_pages_away() {
    let (mut h, mut c) = open(false).await;
    c.event("main", turn("t", 9, None));
    h.state("running").await;
    c.event("main", delta(15, "text", "before"));
    assert_eq!(
        update(&mut h, "agent_message_chunk").await["content"]["text"],
        "before"
    );
    let mut read = reconnect_read(&mut c, "fixture", 17).await;
    for after in [15, 14, 12] {
        assert_eq!(read["params"]["after"], after);
        c.frames.send(json!({"jsonrpc":"2.0","id":read["id"],"error":{"code":-32602,
            "message":format!("sequence {after} is inside an atomic batch"),"data":{"appError":"invalid_params"}}})).unwrap();
        read = c.call("session.history").await;
    }
    assert_eq!(read["params"]["after"], 8);
    c.ok(
        &read,
        json!({"through":17,"nextAfter":11,"done":false,"events":[turn("t",9,None)]}),
    );
    let page_two = c.call("session.history").await;
    assert_eq!(page_two["params"]["after"], 11);
    assert_eq!(page_two["params"]["through"], 17);
    mark_history_end("session");
    c.ok(
        &page_two,
        page(
            17,
            json!([
                delta(15, "text", "before"),
                delta(16, "text", "after"),
                turn("t", 17, Some("done"))
            ]),
        ),
    );
    update(&mut h, "session_info_update").await;
    assert_eq!(
        update(&mut h, "agent_message_chunk").await["content"]["text"],
        "after"
    );
    assert_eq!(
        update(&mut h, "state_update").await["stopReason"],
        "end_turn"
    );
    h.history_complete().await;
    h.finish().await;
}

#[tokio::test]
async fn child_validation_defers_compaction_stop_only_for_observed_events() {
    for outcome in [None, Some("completed"), Some("failed")] {
        let (mut h, mut c) = open(false).await;
        c.event("main", changed("child", 29));
        c.switched("child").await;
        h.barrier(&mut c, 3).await;
        c.event("child", compact_command(9));
        c.event("child", compacting(10));
        h.state("running").await;
        h.request(4, "session/resume", replay()).await;
        c.answer("session.attach", json!({})).await;
        c.answer("session.branches", json!({"defaultBranchId":"child","branches":[
            {"branchId":"main","state":"open","head":29},
            {"branchId":"child","state":"open","head":10,"parentBranchId":"main","branchPoint":22}
        ]})).await;
        let fence = c.call("session.history").await;
        assert_eq!(fence["params"]["after"], 10);
        let events = outcome.map_or_else(Vec::new, |status| {
            vec![
                compacted(11, 10, status),
                compact_command(12),
                compacting(13),
            ]
        });
        c.ok(&fence, page(13, json!(events)));
        let parent = c.call("session.history").await;
        assert_eq!(parent["params"]["branchId"], "main");
        h.cancel().await;
        let stops = collect_stops(&mut h, &mut c, 5).await;
        assert_eq!(stops.len(), usize::from(outcome.is_none()));
        c.reject(&parent, "history_failed");
        assert!(h.answer(4).await["error"].is_object());
        c.event("child", compacted(11, 10, outcome.unwrap_or("cancelled")));
        h.state("idle").await;
        if outcome.is_some() {
            c.event("child", compact_command(12));
            c.event("child", compacting(13));
            h.state("running").await;
            assert!(collect_stops(&mut h, &mut c, 7).await.is_empty());
            h.cancel().await;
            assert_eq!(collect_stops(&mut h, &mut c, 9).await, ["child"]);
            c.event("child", compacted(14, 13, "cancelled"));
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn turn_completed_during_switch_discards_unbound_compaction_stop() {
    cancel_after_switch(18).await;
}

#[tokio::test]
async fn ownership_fresh_cancel_ignores_a_private_snapshot_tail() {
    cancel_after_switch(20).await;
}

async fn cancel_after_switch(through: u64) {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "/compact").await;
    let compact = c.call("session.context.compact").await;
    h.answer(3).await;
    h.state("running").await;
    c.event("main", compact_command(9));
    c.event("main", compacting(10));
    c.event("main", compacted(11, 10, "completed"));
    h.barrier(&mut c, 4).await;
    h.cancel().await;
    assert!(collect_stops(&mut h, &mut c, 5).await.is_empty());
    c.event("main", changed("child", 12));
    let child = c.call("session.turn.get").await;
    assert_eq!(child["params"]["branchId"], "child");
    c.event("main", turn("later", 14, None));
    c.event("main", turn("later", 15, Some("done")));
    c.event("main", compact_command(16));
    c.event("main", compacting(17));
    c.event("main", changed("main", 18));
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":through,
        "turn":{"turnId":"later","sequence":15,"ended":true}}),
    )
    .await;
    c.answer(
        "session.history",
        json!({"turnStart":14,"through":through,
        "events":[],"nextAfter":through,"done":false}),
    )
    .await;
    c.answer(
        "session.history",
        page(
            through,
            json!([
                turn("later", 15, Some("done")),
                compact_command(16),
                compacting(17),
                changed("main", 18)
            ]),
        ),
    )
    .await;
    c.directory("main").await;
    assert!(collect_stops(&mut h, &mut c, 7).await.is_empty());
    c.ok(&compact, json!({"sequence":11,"status":"completed"}));
    h.cancel().await;
    assert_eq!(collect_stops(&mut h, &mut c, 9).await, ["main"]);
    c.event("main", compacted(through + 1, 17, "cancelled"));
    h.finish().await;
}

fn compaction_history() -> Vec<Value> {
    vec![
        compacting(10),
        compacted(11, 10, "completed"),
        compacting(12),
        compacted(13, 12, "failed"),
        compacting(14),
        json!({
            "id": "skipped",
            "sequence": 15,
            "create_at": 1,
            "type": "context",
            "name": "compaction",
            "data": {
                "start": 14,
                "through": 13,
                "status": "skipped",
                "reason": "below_threshold",
                "diagnostics": {
                    "reason": "manual",
                    "trigger": "manual",
                    "estimatedInputTokens": 100,
                    "entriesReplaced": 0,
                    "modelCallCount": 0,
                    "durationMs": 5,
                    "strategy": {"kind": "summary"}
                }
            }
        }),
        compacting(16),
        compacted(17, 16, "cancelled"),
    ]
}

#[tokio::test]
async fn live_compaction_reports_completed_and_failed_before_idle() {
    let (mut h, mut c) = open(false).await;
    let events = compaction_history();
    let expected = [
        (r#"["compaction",10]"#, "completed", None, "end_turn"),
        (
            r#"["compaction",12]"#,
            "failed",
            Some("compaction failed"),
            "error",
        ),
        (r#"["compaction",14]"#, "completed", None, "end_turn"),
        (
            r#"["compaction",16]"#,
            "cancelled",
            Some("Cancelled: stopped"),
            "cancelled",
        ),
    ];
    for (pair, (id, status, error, stop_reason)) in events.as_chunks::<2>().0.iter().zip(expected) {
        c.event("main", pair[0].clone());
        let start = update(&mut h, "compaction_update").await;
        assert_eq!(start["compactionId"], id);
        assert_eq!(start["status"], "in_progress");
        assert!(start.get("error").is_none(), "{start}");
        assert_eq!(update(&mut h, "state_update").await["state"], "running");
        c.event("main", pair[1].clone());
        let end = update(&mut h, "compaction_update").await;
        assert_eq!(end["compactionId"], id);
        assert_eq!(end["status"], status);
        assert_eq!(end.get("error").and_then(Value::as_str), error, "{end}");
        let idle = update(&mut h, "state_update").await;
        assert_eq!(idle["state"], "idle");
        assert_eq!(idle["stopReason"], stop_reason);
    }
    c.event("main", compacted(18, 10, "completed"));
    h.request(4, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    assert_eq!(h.frame().await["id"], 4);
    h.finish().await;
}

#[tokio::test]
async fn replayed_compaction_matches_live_updates() {
    let (mut h, mut c) = initialized().await;
    let first = begin(&mut h, &mut c, 2).await;
    c.ok(&first, page(17, Value::Array(compaction_history())));
    c.directory("main").await;
    for (id, status, error) in [
        (r#"["compaction",10]"#, "completed", None),
        (r#"["compaction",12]"#, "failed", Some("compaction failed")),
        (r#"["compaction",14]"#, "completed", None),
        (
            r#"["compaction",16]"#,
            "cancelled",
            Some("Cancelled: stopped"),
        ),
    ] {
        let start = update(&mut h, "compaction_update").await;
        assert_eq!(start["compactionId"], id);
        assert_eq!(start["status"], "in_progress");
        assert!(start.get("error").is_none(), "{start}");
        let end = update(&mut h, "compaction_update").await;
        assert_eq!(end["compactionId"], id);
        assert_eq!(end["status"], status);
        assert_eq!(end.get("error").and_then(Value::as_str), error, "{end}");
    }
    update(&mut h, "replay_complete").await;
    assert_eq!(update(&mut h, "state_update").await["state"], "idle");
    assert_eq!(h.frame().await["id"], 2);
    h.finish().await;
}

#[tokio::test]
async fn branch_switch_cancels_open_compaction_and_announces_target_compaction() {
    let (mut h, mut c) = open(false).await;
    c.event("main", compacting(10));
    assert_eq!(
        update(&mut h, "compaction_update").await["compactionId"],
        r#"["compaction",10]"#
    );
    assert_eq!(update(&mut h, "state_update").await["state"], "running");
    c.event("main", changed("child", 11));
    c.answer(
        "session.turn.get",
        json!({"branchId":"child","through":5,"turn":null}),
    )
    .await;
    c.answer("session.history", page(5, json!([compacting(5)])))
        .await;
    c.directory("child").await;
    let cancelled = update(&mut h, "compaction_update").await;
    assert_eq!(cancelled["compactionId"], r#"["compaction",10]"#);
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(cancelled["error"], "Cancelled: default branch changed");
    assert_eq!(update(&mut h, "state_update").await["state"], "idle");
    let target = update(&mut h, "compaction_update").await;
    assert_eq!(target["compactionId"], r#"["compaction","child",5]"#);
    assert_eq!(target["status"], "in_progress");
    assert_eq!(update(&mut h, "state_update").await["state"], "running");
    reload_warning(&mut h).await;
    c.event("main", changed("main", 12));
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":12,"turn":null}),
    )
    .await;
    c.answer("session.history", page(12, json!([]))).await;
    c.directory("main").await;
    let child_end = update(&mut h, "compaction_update").await;
    assert_eq!(child_end["compactionId"], r#"["compaction","child",5]"#);
    assert_eq!(child_end["status"], "cancelled");
    assert_eq!(update(&mut h, "state_update").await["state"], "idle");
    c.event("main", compacted(13, 10, "completed"));
    h.request(4, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    assert_eq!(h.frame().await["id"], 4);
    h.finish().await;
}

#[tokio::test]
async fn returning_to_still_compacting_branch_does_not_reannounce_cancelled_compaction() {
    let (mut h, mut c) = open(false).await;
    c.event("main", compacting(10));
    let start = update(&mut h, "compaction_update").await;
    assert_eq!(start["status"], "in_progress");
    assert_eq!(update(&mut h, "state_update").await["state"], "running");

    c.event("main", changed("child", 11));
    c.switched("child").await;
    let cancelled = update(&mut h, "compaction_update").await;
    assert_eq!(cancelled["compactionId"], start["compactionId"]);
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(update(&mut h, "state_update").await["state"], "idle");

    reload_warning(&mut h).await;
    c.event("main", changed("main", 12));
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":12,"turn":null}),
    )
    .await;
    c.answer(
        "session.history",
        page(
            12,
            json!([compacting(10), changed("child", 11), changed("main", 12)]),
        ),
    )
    .await;
    c.directory("main").await;
    let running = h.frame().await["params"]["update"].clone();
    assert_eq!(running["sessionUpdate"], "state_update", "{running}");
    assert_eq!(running["state"], "running", "{running}");

    c.event("main", compacted(13, 10, "completed"));
    let idle = h.frame().await["params"]["update"].clone();
    assert_eq!(idle["sessionUpdate"], "state_update", "{idle}");
    assert_eq!(idle["state"], "idle", "{idle}");
    h.request(4, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    assert_eq!(h.frame().await["id"], 4);
    h.finish().await;
}

#[tokio::test]
async fn branch_switch_preserves_buffered_compaction_outcomes() {
    for (outcome, status, error, stop_reason) in [
        ("completed", "completed", None, "end_turn"),
        ("failed", "failed", Some("compaction failed"), "error"),
        (
            "cancelled",
            "cancelled",
            Some("Cancelled: stopped"),
            "cancelled",
        ),
    ] {
        let (mut h, mut c) = open(false).await;
        c.event("main", compacting(10));
        let start = update(&mut h, "compaction_update").await;
        assert_eq!(start["compactionId"], r#"["compaction",10]"#);
        assert_eq!(start["status"], "in_progress");
        assert_eq!(update(&mut h, "state_update").await["state"], "running");

        c.event("main", changed("child", 11));
        let turn_read = c.call("session.turn.get").await;
        c.event("main", compacted(12, 10, outcome));
        c.ok(
            &turn_read,
            json!({"branchId":"child","through":5,"turn":null}),
        );
        c.answer("session.history", page(5, json!([]))).await;
        c.directory("child").await;

        let end = update(&mut h, "compaction_update").await;
        assert_eq!(end["compactionId"], r#"["compaction",10]"#);
        assert_eq!(end["status"], status, "{end}");
        assert_eq!(end.get("error").and_then(Value::as_str), error, "{end}");
        let idle = update(&mut h, "state_update").await;
        assert_eq!(idle["state"], "idle", "{idle}");
        assert_eq!(idle["stopReason"], stop_reason, "{idle}");
        reload_warning(&mut h).await;
        h.request(4, "session/list", json!({})).await;
        c.answer("session.list", json!([])).await;
        assert_eq!(h.frame().await["id"], 4);
        h.finish().await;
    }
}

#[tokio::test]
async fn closing_session_cancels_open_compaction_before_idle() {
    let (mut h, c) = open(false).await;
    c.event("main", compacting(10));
    assert_eq!(
        update(&mut h, "compaction_update").await["status"],
        "in_progress"
    );
    assert_eq!(update(&mut h, "state_update").await["state"], "running");
    c.frames
        .send(json!({"jsonrpc":"2.0","method":"session.closed","params":{"sessionId":"session"}}))
        .unwrap();
    let ended = update(&mut h, "compaction_update").await;
    assert_eq!(ended["compactionId"], r#"["compaction",10]"#);
    assert_eq!(ended["status"], "cancelled");
    assert_eq!(ended["error"], "Cancelled: session closed");
    let idle = update(&mut h, "state_update").await;
    assert_eq!(idle["state"], "idle");
    assert_eq!(idle["stopReason"], "cancelled");
    h.finish().await;
}

#[tokio::test]
async fn reconnect_keeps_same_instance_compaction_and_cancels_restarted_compaction() {
    for same_instance in [true, false] {
        let (mut h, mut c) = open(false).await;
        c.event("main", compacting(10));
        assert_eq!(
            update(&mut h, "compaction_update").await["status"],
            "in_progress"
        );
        assert_eq!(update(&mut h, "state_update").await["state"], "running");
        let read = reconnect_read(
            &mut c,
            if same_instance {
                "fixture"
            } else {
                "replacement"
            },
            10,
        )
        .await;
        mark_history_end("session");
        c.ok(&read, page(10, json!([])));
        update(&mut h, "session_info_update").await;
        if same_instance {
            h.history_complete().await;
            c.event("main", compacted(11, 10, "completed"));
            let done = update(&mut h, "compaction_update").await;
            assert_eq!(done["compactionId"], r#"["compaction",10]"#);
            assert_eq!(done["status"], "completed");
            assert!(done.get("error").is_none(), "{done}");
            let idle = update(&mut h, "state_update").await;
            assert_eq!(idle["state"], "idle");
            assert_eq!(idle["stopReason"], "end_turn");
        } else {
            let ended = update(&mut h, "compaction_update").await;
            assert_eq!(ended["compactionId"], r#"["compaction",10]"#);
            assert_eq!(ended["status"], "cancelled");
            assert_eq!(ended["error"], "Cancelled: App Server restarted");
            let idle = update(&mut h, "state_update").await;
            assert_eq!(idle["state"], "idle");
            assert_eq!(idle["stopReason"], "cancelled");
            h.history_complete().await;
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn resume_without_replay_announces_running_compaction_before_reply() {
    let (mut h, mut c) = initialized().await;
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
    c.answer("session.history", page(10, json!([compacting(10)])))
        .await;
    c.directory("main").await;
    let active = update(&mut h, "compaction_update").await;
    assert_eq!(active["compactionId"], r#"["compaction",10]"#);
    assert_eq!(active["status"], "in_progress");
    assert!(active.get("error").is_none(), "{active}");
    assert_eq!(update(&mut h, "state_update").await["state"], "running");
    assert_eq!(h.frame().await["id"], 2);
    c.event("main", compacted(11, 10, "completed"));
    let done = update(&mut h, "compaction_update").await;
    assert_eq!(done["compactionId"], r#"["compaction",10]"#);
    assert_eq!(done["status"], "completed");
    let idle = update(&mut h, "state_update").await;
    assert_eq!(idle["state"], "idle");
    assert_eq!(idle["stopReason"], "end_turn");
    h.finish().await;
}

#[tokio::test]
async fn replay_cancels_unfinished_ancestor_compaction_and_keeps_current_running() {
    let (mut h, mut c) = initialized().await;
    h.request(2, "session/resume", replay()).await;
    c.answer("session.attach", json!({})).await;
    let tree = json!({"defaultBranchId":"child","branches":[
        {"branchId":"main","state":"ended","head":18},
        {"branchId":"child","state":"open","head":5,"parentBranchId":"main","branchPoint":15}
    ]});
    c.answer("session.branches", tree.clone()).await;
    let fence = c.call("session.history").await;
    c.ok(&fence, page(5, json!([])));
    let ancestor = c.call("session.history").await;
    assert_eq!(ancestor["params"]["branchId"], "main");
    c.ok(&ancestor, page(15, json!([compacting(10)])));
    let child = c.call("session.history").await;
    assert_eq!(child["params"]["branchId"], "child");
    c.ok(&child, page(5, json!([compacting(5)])));
    c.answer("session.branches", tree).await;
    let main_start = update(&mut h, "compaction_update").await;
    assert_eq!(main_start["compactionId"], r#"["compaction",10]"#);
    assert_eq!(main_start["status"], "in_progress");
    let main_end = update(&mut h, "compaction_update").await;
    assert_eq!(main_end["compactionId"], r#"["compaction",10]"#);
    assert_eq!(main_end["status"], "cancelled");
    assert_eq!(main_end["error"], "Cancelled: branch ended");
    let child_start = update(&mut h, "compaction_update").await;
    assert_eq!(child_start["compactionId"], r#"["compaction","child",5]"#);
    assert_eq!(child_start["status"], "in_progress");
    update(&mut h, "replay_complete").await;
    assert_eq!(update(&mut h, "state_update").await["state"], "running");
    assert_eq!(h.frame().await["id"], 2);
    c.event("child", compacted(6, 5, "completed"));
    let child_end = update(&mut h, "compaction_update").await;
    assert_eq!(child_end["compactionId"], r#"["compaction","child",5]"#);
    assert_eq!(child_end["status"], "completed");
    assert_eq!(update(&mut h, "state_update").await["state"], "idle");
    h.finish().await;
}

async fn parity_client(usage: bool) -> (Harness, Controls, Value) {
    let mut params = json!({"protocolVersion":2,"info":{"name":"client","version":"1"}});
    if usage {
        params["capabilities"] = json!({"_meta":{"lody":{"version":1,"usage":{"version":1}}}});
    }
    let (mut h, c) = start_with(
        Daemon::V2Parity {
            branch_forks: false,
        },
        true,
        64 * 1024,
        String::new(),
    )
    .await;
    let init = h.initialize(1, params).await;
    assert_eq!(init["result"]["protocolVersion"], 2, "{init}");
    (h, c, init)
}

#[tokio::test]
async fn v2_fork_validates_cursor_source_and_cwd() {
    let (mut h, mut c, init) = parity_client(false).await;
    assert_eq!(init["result"]["capabilities"]["session"]["fork"], json!({}));
    let cwd = std::fs::canonicalize("/tmp").unwrap();
    let other = h._home.path().canonicalize().unwrap();
    for (id, params) in [
        (2, json!({"sessionId":"src","cwd":cwd,"cursorId":"cur-1"})),
        (
            3,
            json!({"sessionId":"src","cwd":cwd,"additionalDirectories":[other]}),
        ),
        (
            4,
            json!({"sessionId":"src","cwd":cwd,"systemPrompt":{"mode":"append","content":[{"type":"text","text":"x"}]}}),
        ),
        (
            5,
            json!({"sessionId":"src","cwd":cwd,"configOptions":[
                {"configId":"mode","type":"id","value":"read-only"},
                {"configId":"mode","type":"id","value":"full-access"}
            ]}),
        ),
    ] {
        h.request(id, "session/fork", params).await;
        assert_eq!(h.answer(id).await["error"]["code"], -32602, "id={id}");
    }
    h.request(6, "session/fork", json!({"sessionId":"missing","cwd":cwd}))
        .await;
    c.answer(
        "session.summaries",
        json!([{"sessionId":"src","cwd":cwd,"createdAt":1,"updatedAt":1}]),
    )
    .await;
    let missing = h.answer(6).await;
    assert_eq!(missing["error"]["code"], -32002, "{missing}");
    assert_eq!(missing["error"]["data"]["sessionId"], "missing");

    h.request(7, "session/fork", json!({"sessionId":"src","cwd":other}))
        .await;
    c.answer(
        "session.summaries",
        json!([{"sessionId":"src","cwd":cwd,"createdAt":1,"updatedAt":1}]),
    )
    .await;
    assert_eq!(h.answer(7).await["error"]["code"], -32602);
    h.finish().await;
}

#[tokio::test]
async fn v2_fork_applies_options_mcp_skips_prior_usage_and_supports_prompt_and_replay() {
    let (mut h, mut c, _) = parity_client(true).await;
    let cwd = std::fs::canonicalize("/tmp")
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let models = json!({"models":[
        {"providerId":"quota","model":{"id":"alpha","name":"Alpha"}},
        {"providerId":"plain","model":{"id":"beta","name":"Beta"}}
    ]});
    h.request(
        2,
        "session/fork",
        json!({
            "sessionId":"src",
            "cwd":cwd,
            "cursorId":null,
            "mcpServers":[{"type":"http","name":"docs","url":"http://127.0.0.1:9/mcp","headers":[]}],
            "configOptions":[
                {"configId":"model","type":"id","value":"plain/beta"},
                {"configId":"unknown","type":"id","value":"x"},
                {"configId":"flag","type":"boolean","value":true},
                {"configId":"mode","type":"id","value":"not-a-mode"}
            ]
        }),
    )
    .await;
    c.answer(
        "session.summaries",
        json!([{"sessionId":"src","cwd":cwd,"createdAt":1,"updatedAt":1}]),
    )
    .await;
    c.directory("main").await;
    let turn_read = c.call("session.turn.get").await;
    assert_eq!(turn_read["params"]["sessionId"], "src");
    c.ok(
        &turn_read,
        json!({"branchId":"main","through":5,"turn":null}),
    );
    let fork_call = c.call("session.fork").await;
    assert_eq!(fork_call["params"], json!({"sessionId":"src","at":5}));
    c.ok(&fork_call, json!({"sessionId":"forked"}));
    let attach = c.call("session.attach").await;
    assert_eq!(attach["params"]["sessionId"], "forked");
    c.ok(
        &attach,
        json!({
            "sequence":5,
            "title":"Copied title",
            "titleRevision":2,
            "model":{"providerId":"quota","modelId":"alpha"}
        }),
    );
    let branches = c.call("session.branches").await;
    assert_eq!(branches["params"]["sessionId"], "forked");
    c.ok(
        &branches,
        json!({"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":5}]}),
    );
    c.answer(
        "session.permission.get",
        json!({"version":1,"policy":{"preset":"workspace-write"}}),
    )
    .await;
    c.answer("provider.models.query", models.clone()).await;
    c.answer("account.providers", json!([{"providerId":"quota"}]))
        .await;
    let model_update = c.call("session.model.update").await;
    assert_eq!(
        model_update["params"],
        json!({"sessionId":"forked","branchId":"main","providerId":"plain","modelId":"beta"})
    );
    c.ok(
        &model_update,
        json!({"outcome":"adopted","model":{"providerId":"plain","modelId":"beta"}}),
    );
    c.answer(
        "session.model.get",
        json!({"branchId":"main","through":6,"configuration":{"model":{"providerId":"plain","modelId":"beta"}}}),
    )
    .await;
    c.answer("provider.models.query", models).await;
    c.answer(
        "session.model.get",
        json!({"branchId":"main","through":6,"configuration":{"model":{"providerId":"plain","modelId":"beta"}}}),
    )
    .await;
    c.answer(
        "session.permission.get",
        json!({"version":1,"policy":{"preset":"workspace-write"}}),
    )
    .await;
    c.answer(
        "session.branches",
        json!({"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":6}]}),
    )
    .await;
    let mcp = c.call("session.mcp_temporary.attach").await;
    assert_eq!(mcp["params"]["sessionId"], "forked");
    assert_eq!(mcp["params"]["servers"]["docs"]["type"], "http");
    c.ok(&mcp, json!({}));

    let reply = h.frame().await;
    assert_eq!(reply["id"], 2, "no pre-reply updates expected: {reply}");
    assert_eq!(reply["result"]["sessionId"], "forked");
    let model_opt = reply["result"]["configOptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["configId"] == "model")
        .unwrap();
    assert_eq!(model_opt["currentValue"], "plain/beta");
    let commands: Vec<_> = reply["result"]["availableCommands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|cmd| cmd["name"].as_str().unwrap())
        .collect();
    assert!(commands.contains(&"compact"));
    assert!(!commands.contains(&"usage"));

    let catchup_attach = c.call("session.attach").await;
    assert_eq!(catchup_attach["params"]["sessionId"], "forked");
    c.ok(
        &catchup_attach,
        json!({
            "sequence":6,
            "title":"Copied title",
            "titleRevision":2,
            "model":{"providerId":"plain","modelId":"beta"}
        }),
    );
    c.answer(
        "session.branches",
        json!({"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":6}]}),
    )
    .await;
    c.answer("session.mcp_temporary.renew", json!({})).await;
    let catchup_history = c.call("session.history").await;
    assert_eq!(catchup_history["params"]["after"], 5);
    c.ok(
        &catchup_history,
        page(6, json!([configured_event(6, "plain", "beta")])),
    );

    let title = h.frame().await;
    assert_eq!(title["method"], "session/update", "{title}");
    assert_eq!(title["params"]["sessionId"], "forked");
    assert_eq!(
        title["params"]["update"],
        json!({"sessionUpdate":"session_info_update","title":"Copied title","_meta":{"ai.lody/title_source":null}})
    );

    c.frames
        .send(json!({"jsonrpc":"2.0","method":"session.event","params":{
            "sessionId":"forked","branchId":"main",
            "usageSource":{"checked":true,"providerId":"plain","modelId":"beta"},
            "event":{"id":"old-u","sequence":4,"create_at":1,"type":"model","name":"usage",
                "data":{"request_id":"r0","turn_id":"t0","usage":{"promptTokens":100,"completionTokens":50,"totalTokens":150,"cacheReadTokens":0}}}
        }}))
        .unwrap();
    c.frames
        .send(json!({"jsonrpc":"2.0","method":"session.event","params":{
            "sessionId":"forked","branchId":"main",
            "event":{"id":"old-end","sequence":5,"create_at":1,"type":"step","name":"model-output-end",
                "data":{"request_id":"r0","turn_id":"t0","status":"completed","finish_reason":"end_turn"}}
        }}))
        .unwrap();
    c.frames
        .send(json!({"jsonrpc":"2.0","method":"session.event","params":{
            "sessionId":"forked","branchId":"main",
            "usageSource":{"checked":true,"providerId":"plain","modelId":"beta"},
            "event":{"id":"new-u","sequence":7,"create_at":1,"type":"model","name":"usage",
                "data":{"request_id":"r1","turn_id":"t1","usage":{"promptTokens":7,"completionTokens":3,"totalTokens":10,"cacheReadTokens":0}}}
        }}))
        .unwrap();
    c.frames
        .send(json!({"jsonrpc":"2.0","method":"session.event","params":{
            "sessionId":"forked","branchId":"main",
            "event":{"id":"new-end","sequence":8,"create_at":1,"type":"step","name":"model-output-end",
                "data":{"request_id":"r1","turn_id":"t1","status":"completed","finish_reason":"end_turn"}}
        }}))
        .unwrap();
    let usage = h.frame().await;
    assert_eq!(usage["method"], "_lody/session/usage_update", "{usage}");
    assert_eq!(usage["params"]["sessionId"], "forked");
    assert_eq!(
        usage["params"]["modelUsage"]["plain/beta"]["inputTokens"],
        7
    );
    assert_eq!(
        usage["params"]["modelUsage"]["plain/beta"]["outputTokens"],
        3
    );

    h.request(
        3,
        "session/prompt",
        json!({"sessionId":"forked","prompt":[{"type":"text","text":"hello"}]}),
    )
    .await;
    let renew = c.call("session.mcp_temporary.renew").await;
    assert_eq!(renew["params"]["sessionId"], "forked");
    c.ok(&renew, json!({}));
    let submit = c.call("session.submit").await;
    assert_eq!(submit["params"]["sessionId"], "forked");
    c.ok(&submit, inserted(&submit, input(&submit, "m1", 9)));
    c.frames
        .send(json!({"jsonrpc":"2.0","method":"session.event","params":{
            "sessionId":"forked","branchId":"main","event":terminal("m1", 10, "applied")
        }}))
        .unwrap();
    assert_eq!(h.answer(3).await["result"]["messageId"], "m1");

    h.request(
        4,
        "session/resume",
        json!({"sessionId":"forked","cwd":cwd,"replayFrom":{"type":"start"}}),
    )
    .await;
    c.answer("session.attach", json!({"sequence":10})).await;
    c.answer(
        "session.branches",
        json!({"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":10}]}),
    )
    .await;
    c.answer(
        "session.permission.get",
        json!({"version":1,"policy":{"preset":"workspace-write"}}),
    )
    .await;
    c.answer(
        "provider.models.query",
        json!({"models":[{"providerId":"plain","model":{"id":"beta","name":"Beta"}}]}),
    )
    .await;
    c.answer("account.providers", json!([{"providerId":"quota"}]))
        .await;
    c.answer(
        "session.history",
        page(
            10,
            json!([message("prior", 1), terminal("prior", 2, "applied")]),
        ),
    )
    .await;
    c.answer(
        "session.model.get",
        json!({"branchId":"main","through":10,"configuration":{"model":{"providerId":"plain","modelId":"beta"}}}),
    )
    .await;
    c.answer(
        "session.permission.get",
        json!({"version":1,"policy":{"preset":"workspace-write"}}),
    )
    .await;
    c.answer(
        "session.branches",
        json!({"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":10}]}),
    )
    .await;
    assert_eq!(update(&mut h, "user_message").await["messageId"], "prior");
    update(&mut h, "replay_complete").await;
    assert_eq!(update(&mut h, "state_update").await["state"], "idle");
    assert_eq!(h.frame().await["id"], 4);
    h.finish().await;
}

fn command_names(update: &Value) -> Vec<&str> {
    update["availableCommands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|cmd| cmd["name"].as_str().unwrap())
        .collect()
}

fn configured_event(seq: u64, provider: &str, model: &str) -> Value {
    json!({
        "id": format!("cfg-{seq}"),
        "sequence": seq,
        "create_at": 1,
        "type": "context",
        "name": "configured",
        "data": {
            "provider_id": provider,
            "model_id": model
        }
    })
}

async fn open_quota_session() -> (Harness, Controls, String, Value) {
    let (mut h, mut c, _) = parity_client(false).await;
    let cwd = std::fs::canonicalize("/tmp")
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let models = json!({"models":[
        {"providerId":"quota","model":{"id":"alpha","name":"Alpha"}},
        {"providerId":"plain","model":{"id":"beta","name":"Beta"}},
        {"providerId":"plain","model":{"id":"gamma","name":"Gamma"}}
    ]});
    h.request(
        2,
        "session/resume",
        json!({"sessionId":"session","cwd":cwd}),
    )
    .await;
    c.answer(
        "session.attach",
        json!({"sequence":5,"model":{"providerId":"quota","modelId":"alpha"}}),
    )
    .await;
    c.directory("main").await;
    c.answer("session.permission.get", policy("workspace-write"))
        .await;
    c.answer("provider.models.query", models.clone()).await;
    c.answer("account.providers", json!([{"providerId":"quota"}]))
        .await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":5,"turn":null}),
    )
    .await;
    c.answer("session.history", page(5, json!([]))).await;
    c.answer(
        "session.model.get",
        json!({"branchId":"main","through":5,"configuration":{"model":{"providerId":"quota","modelId":"alpha"}}}),
    )
    .await;
    c.answer("session.permission.get", policy("workspace-write"))
        .await;
    c.directory("main").await;
    assert_eq!(update(&mut h, "state_update").await["state"], "idle");
    let reply = h.frame().await;
    assert_eq!(reply["id"], 2);
    assert!(command_names(&reply["result"]).contains(&"usage"));
    (h, c, cwd, models)
}

#[tokio::test]
async fn v2_config_updates_only_replace_changed_options_across_reconnect_and_restart() {
    for instance in ["fixture", "replacement"] {
        let (mut h, mut c) = configured_session().await;
        c.event("main", permission(10, "full-access"));
        c.event("main", permission(11, "read-only"));
        let live = update(&mut h, "config_option_update").await;
        assert_eq!(live["configOptions"][0]["currentValue"], "read-only");

        let read = reconnect_read(&mut c, instance, 14).await;
        mark_history_end("session");
        c.ok(
            &read,
            page(
                14,
                json!([
                    permission(12, "read-only"),
                    permission(13, "workspace-write"),
                    permission(14, "workspace-write")
                ]),
            ),
        );
        update(&mut h, "session_info_update").await;
        let recovered = update(&mut h, "config_option_update").await;
        assert_eq!(
            recovered["configOptions"][0]["currentValue"],
            "workspace-write"
        );
        h.history_complete().await;

        c.event("main", permission(15, "workspace-write"));
        c.event("main", permission(16, "read-only"));
        assert_eq!(update(&mut h, "config_option_update").await, live);
        h.request(3, "session/list", json!({})).await;
        c.answer("session.list", json!([])).await;
        assert_eq!(h.frame().await["id"], 3);
        h.finish().await;
    }
}

#[tokio::test]
async fn v2_available_commands_update_tracks_quota_provider_and_skips_unchanged() {
    let (mut h, mut c, _, models) = open_quota_session().await;

    h.request(
        3,
        "session/set_config_option",
        json!({"sessionId":"session","configId":"model","type":"id","value":"plain/beta"}),
    )
    .await;
    c.answer(
        "session.model.update",
        json!({"outcome":"adopted","model":{"providerId":"plain","modelId":"beta"}}),
    )
    .await;
    c.answer(
        "session.model.get",
        json!({"branchId":"main","through":6,"configuration":{"model":{"providerId":"plain","modelId":"beta"}}}),
    )
    .await;
    c.answer("provider.models.query", models.clone()).await;
    let reply = h.frame().await;
    assert_eq!(reply["id"], 3);
    assert_eq!(
        reply["result"]["configOptions"][1]["currentValue"],
        "plain/beta"
    );
    let dropped = update(&mut h, "available_commands_update").await;
    assert!(!command_names(&dropped).contains(&"usage"));

    c.event("main", configured_event(7, "plain", "beta"));
    c.event("main", configured_event(8, "plain", "gamma"));
    let changed = update(&mut h, "config_option_update").await;
    assert_eq!(changed["configOptions"][1]["currentValue"], "plain/gamma");
    h.request(4, "session/list", json!({})).await;
    c.answer("session.summaries", json!([])).await;
    assert_eq!(h.frame().await["id"], 4);

    c.event("main", configured_event(9, "quota", "alpha"));
    update(&mut h, "config_option_update").await;
    let restored = update(&mut h, "available_commands_update").await;
    assert!(command_names(&restored).contains(&"usage"));
    h.finish().await;
}

#[tokio::test]
async fn v2_available_commands_update_defers_during_replay_switch_and_reconnect() {
    let (mut h, mut c, cwd, models) = open_quota_session().await;

    h.request(
        3,
        "session/resume",
        json!({"sessionId":"session","cwd":cwd,"replayFrom":{"type":"start"}}),
    )
    .await;
    c.answer(
        "session.attach",
        json!({"sequence":5,"model":{"providerId":"quota","modelId":"alpha"}}),
    )
    .await;
    c.directory("main").await;
    c.answer("session.permission.get", policy("workspace-write"))
        .await;
    c.answer("provider.models.query", models.clone()).await;
    c.answer("account.providers", json!([{"providerId":"quota"}]))
        .await;
    let history = c.call("session.history").await;
    c.event("main", configured_event(6, "plain", "beta"));
    c.event("main", configured_event(7, "plain", "gamma"));
    c.ok(&history, page(5, json!([])));
    c.answer(
        "session.model.get",
        json!({"branchId":"main","through":5,"configuration":{"model":{"providerId":"quota","modelId":"alpha"}}}),
    )
    .await;
    c.answer("session.permission.get", policy("workspace-write"))
        .await;
    c.directory("main").await;
    update(&mut h, "replay_complete").await;
    update(&mut h, "config_option_update").await;
    let after_replay = update(&mut h, "available_commands_update").await;
    assert!(!command_names(&after_replay).contains(&"usage"));
    assert_eq!(update(&mut h, "state_update").await["state"], "idle");
    assert_eq!(h.frame().await["id"], 3);

    c.event("main", changed("child", 9));
    c.answer(
        "session.model.get",
        json!({"branchId":"child","through":3,"configuration":{"model":{"providerId":"quota","modelId":"alpha"}}}),
    )
    .await;
    h.request(5, "session/fork", json!({"sessionId":"session","cwd":cwd}))
        .await;
    let busy = h.frame().await;
    assert_eq!(busy["id"], 5, "{busy}");
    assert_eq!(busy["error"]["data"]["code"], "session_busy", "{busy}");
    c.answer("session.permission.get", policy("workspace-write"))
        .await;
    c.answer("provider.models.query", models.clone()).await;
    c.answer("account.providers", json!([{"providerId":"quota"}]))
        .await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"child","through":3,"turn":null}),
    )
    .await;
    c.answer("session.history", page(3, json!([]))).await;
    c.answer(
        "session.model.get",
        json!({"branchId":"child","through":3,"configuration":{"model":{"providerId":"quota","modelId":"alpha"}}}),
    )
    .await;
    c.answer("session.permission.get", policy("workspace-write"))
        .await;
    c.directory("child").await;
    update(&mut h, "config_option_update").await;
    reload_warning(&mut h).await;
    let after_switch = update(&mut h, "available_commands_update").await;
    assert!(command_names(&after_switch).contains(&"usage"));

    c.frames.send(json!("fixture")).unwrap();
    c.answer("session.attach", json!({"sequence":5})).await;
    c.answer(
        "session.branches",
        json!({"defaultBranchId":"child","branches":[{"branchId":"child","state":"open","head":5}]}),
    )
    .await;
    let catchup = c.call("session.history").await;
    c.ok(
        &catchup,
        page(
            5,
            json!([
                configured_event(4, "plain", "beta"),
                configured_event(5, "plain", "gamma")
            ]),
        ),
    );
    update(&mut h, "session_info_update").await;
    let first = update(&mut h, "config_option_update").await;
    assert_eq!(first["configOptions"][1]["currentValue"], "plain/beta");
    let second = update(&mut h, "config_option_update").await;
    assert_eq!(second["configOptions"][1]["currentValue"], "plain/gamma");
    let after_reconnect = update(&mut h, "available_commands_update").await;
    assert!(!command_names(&after_reconnect).contains(&"usage"));
    h.finish().await;
}

#[tokio::test]
async fn v2_resume_rebinds_expired_temporary_route_when_valid_model_supplied() {
    for reason in ["provider_route_unavailable", "provider_route_disabled"] {
        let (mut h, mut c, _) = parity_client(false).await;
        let cwd = std::fs::canonicalize("/tmp")
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let models = json!({"models":[
            {"providerId":"plain","model":{"id":"alpha","name":"Alpha"}}
        ]});

        h.request(
            2,
            "session/resume",
            json!({"sessionId":"expired","cwd":cwd}),
        )
        .await;
        let failed = c.call("session.attach").await;
        c.reject(&failed, reason);
        let reply = h.answer(2).await;
        assert_eq!(reply["error"]["data"]["nativeAppError"], reason, "{reply}");

        h.request(
            3,
            "session/resume",
            json!({
                "sessionId":"expired",
                "cwd":cwd,
                "configOptions":[{"configId":"model","type":"id","value":"plain/missing"}]
            }),
        )
        .await;
        let failed = c.call("session.attach").await;
        c.reject(&failed, reason);
        c.directory("main").await;
        c.answer("session.permission.get", policy("workspace-write"))
            .await;
        c.answer("provider.models.query", models.clone()).await;
        c.answer("account.providers", json!([])).await;
        let reply = h.answer(3).await;
        assert_eq!(reply["error"]["data"]["nativeAppError"], reason, "{reply}");

        h.request(
            4,
            "session/resume",
            json!({
                "sessionId":"expired",
                "cwd":cwd,
                "configOptions":[{"configId":"model","type":"id","value":"plain/alpha"}]
            }),
        )
        .await;
        let failed = c.call("session.attach").await;
        c.reject(&failed, reason);
        c.directory("main").await;
        c.answer("session.permission.get", policy("workspace-write"))
            .await;
        c.answer("provider.models.query", models.clone()).await;
        c.answer("account.providers", json!([])).await;
        let preview = c.call("session.model.preview").await;
        assert_eq!(
            preview["params"],
            json!({"cwd":cwd,"model":{"provider":"plain","modelId":"alpha"}})
        );
        c.ok(
            &preview,
            json!({"model":{"providerId":"plain","modelId":"alpha"}}),
        );
        let rebind = c.call("session.model.update").await;
        assert_eq!(
            rebind["params"],
            json!({
                "sessionId":"expired",
                "branchId":"main",
                "providerId":"plain",
                "modelId":"alpha",
                "requireExpiredRoute":true
            })
        );
        c.ok(
            &rebind,
            json!({"outcome":"adopted","model":{"providerId":"plain","modelId":"alpha"}}),
        );
        c.answer(
            "session.model.get",
            json!({"branchId":"main","through":5,"configuration":{"model":{"providerId":"plain","modelId":"alpha"}}}),
        )
        .await;
        let attached = c.call("session.attach").await;
        c.ok(
            &attached,
            json!({"sequence":5,"model":{"providerId":"plain","modelId":"alpha"}}),
        );
        c.directory("main").await;
        c.answer("session.permission.get", policy("workspace-write"))
            .await;
        c.answer("provider.models.query", models.clone()).await;
        c.answer("account.providers", json!([])).await;
        let set = c.call("session.model.update").await;
        assert!(set["params"].get("requireExpiredRoute").is_none());
        c.ok(
            &set,
            json!({"outcome":"unchanged","model":{"providerId":"plain","modelId":"alpha"}}),
        );
        c.answer(
            "session.model.get",
            json!({"branchId":"main","through":5,"configuration":{"model":{"providerId":"plain","modelId":"alpha"}}}),
        )
        .await;
        c.answer("provider.models.query", models).await;
        c.answer(
            "session.turn.get",
            json!({"branchId":"main","through":5,"turn":null}),
        )
        .await;
        c.answer("session.history", page(5, json!([]))).await;
        c.answer(
            "session.model.get",
            json!({"branchId":"main","through":5,"configuration":{"model":{"providerId":"plain","modelId":"alpha"}}}),
        )
        .await;
        c.answer("session.permission.get", policy("workspace-write"))
            .await;
        c.directory("main").await;
        assert_eq!(update(&mut h, "state_update").await["state"], "idle");
        let ok = h.frame().await;
        assert_eq!(ok["id"], 4, "{ok}");
        let model_opt = ok["result"]["configOptions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["configId"] == "model")
            .unwrap();
        assert_eq!(model_opt["currentValue"], "plain/alpha");
        h.finish().await;
    }
}

#[tokio::test]
async fn v2_resume_keeps_original_route_error_when_target_disabled_or_retry_attach_fails() {
    let (mut h, mut c, _) = parity_client(false).await;
    let cwd = std::fs::canonicalize("/tmp")
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let models = json!({"models":[
        {"providerId":"plain","model":{"id":"alpha","name":"Alpha"}}
    ]});
    let args = json!({
        "sessionId":"expired",
        "cwd":cwd,
        "configOptions":[{"configId":"model","type":"id","value":"plain/alpha"}]
    });

    h.request(2, "session/resume", args.clone()).await;
    let failed = c.call("session.attach").await;
    c.reject(&failed, "provider_route_unavailable");
    c.directory("main").await;
    c.answer("session.permission.get", policy("workspace-write"))
        .await;
    c.answer("provider.models.query", models.clone()).await;
    c.answer("account.providers", json!([])).await;
    let preview = c.call("session.model.preview").await;
    c.reject(&preview, "provider_route_disabled");
    let reply = h.answer(2).await;
    assert_eq!(
        reply["error"]["data"]["nativeAppError"], "provider_route_unavailable",
        "{reply}"
    );

    h.request(3, "session/resume", args).await;
    let failed = c.call("session.attach").await;
    c.reject(&failed, "provider_route_unavailable");
    c.directory("main").await;
    c.answer("session.permission.get", policy("workspace-write"))
        .await;
    c.answer("provider.models.query", models).await;
    c.answer("account.providers", json!([])).await;
    let preview = c.call("session.model.preview").await;
    c.ok(
        &preview,
        json!({"model":{"providerId":"plain","modelId":"alpha"}}),
    );
    let rebind = c.call("session.model.update").await;
    c.ok(
        &rebind,
        json!({"outcome":"adopted","model":{"providerId":"plain","modelId":"alpha"}}),
    );
    c.answer(
        "session.model.get",
        json!({"branchId":"main","through":5,"configuration":{"model":{"providerId":"plain","modelId":"alpha"}}}),
    )
    .await;
    let retry = c.call("session.attach").await;
    c.reject(&retry, "provider_route_disabled");
    let reply = h.answer(3).await;
    assert_eq!(
        reply["error"]["data"]["nativeAppError"], "provider_route_unavailable",
        "{reply}"
    );
    h.finish().await;
}

async fn fork_until_mcp() -> (Harness, Controls, Value) {
    let (mut h, mut c, _) = parity_client(false).await;
    let cwd = std::fs::canonicalize("/tmp").unwrap();
    h.request(
        2,
        "session/fork",
        json!({
            "sessionId":"src",
            "cwd":cwd,
            "mcpServers":[{"type":"http","name":"docs","url":"http://127.0.0.1:9/mcp","headers":[]}]
        }),
    )
    .await;
    c.answer("session.summaries", json!([{"sessionId":"src","cwd":cwd}]))
        .await;
    c.directory("main").await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":5,"turn":null}),
    )
    .await;
    c.answer("session.fork", json!({"sessionId":"forked"}))
        .await;
    c.answer(
        "session.attach",
        json!({"sequence":5,"model":{"providerId":"quota","modelId":"alpha"}}),
    )
    .await;
    let tree =
        json!({"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":5}]});
    c.answer("session.branches", tree.clone()).await;
    c.answer("session.permission.get", policy("workspace-write"))
        .await;
    c.answer(
        "provider.models.query",
        json!({"models":[
            {"providerId":"quota","model":{"id":"alpha","name":"Alpha"}},
            {"providerId":"plain","model":{"id":"beta","name":"Beta"}}
        ]}),
    )
    .await;
    c.answer("account.providers", json!([{"providerId":"quota"}]))
        .await;
    c.answer(
        "session.model.get",
        json!({"branchId":"main","through":5,"configuration":{"model":{"providerId":"quota","modelId":"alpha"}}}),
    )
    .await;
    c.answer("session.permission.get", policy("workspace-write"))
        .await;
    c.answer("session.branches", tree).await;
    let mcp = c.call("session.mcp_temporary.attach").await;
    (h, c, mcp)
}

#[tokio::test]
async fn v2_fork_refuses_an_unknown_default_or_an_unsupported_child() {
    let (mut h, mut c, _) = parity_client(false).await;
    let cwd = std::fs::canonicalize("/tmp").unwrap();
    h.request(2, "session/fork", json!({"sessionId":"src","cwd":cwd}))
        .await;
    c.answer("session.summaries", json!([{"sessionId":"src","cwd":cwd}]))
        .await;
    c.directory("child").await;
    let reply = h.answer(2).await;
    assert_eq!(reply["error"]["code"], -32001, "{reply}");
    assert!(
        reply["error"]["message"]
            .as_str()
            .unwrap()
            .contains("session.fork.branch")
    );
    h.request(3, "session/fork", json!({"sessionId":"src","cwd":cwd}))
        .await;
    c.answer("session.summaries", json!([{"sessionId":"src","cwd":cwd}]))
        .await;
    c.answer("session.branches", json!({"branches":[]})).await;
    let reply = h.answer(3).await;
    assert_eq!(reply["error"]["code"], -32001, "{reply}");
    assert!(
        reply["error"]["message"]
            .as_str()
            .unwrap()
            .contains("default branch")
    );
    h.finish().await;
}

#[tokio::test]
async fn v2_fork_searches_the_root_even_when_the_child_inherits_no_events() {
    let (mut h, mut c) = start_with(
        Daemon::V2Parity { branch_forks: true },
        true,
        64 * 1024,
        String::new(),
    )
    .await;
    let init = h
        .initialize(
            1,
            json!({
                "protocolVersion":2,"info":{"name":"client","version":"1"},
                "capabilities":{"_meta":{"ai.lody/fork_at_turn":{"version":1}}}
            }),
        )
        .await;
    assert_eq!(init["result"]["protocolVersion"], 2, "{init}");
    let cwd = std::fs::canonicalize("/tmp").unwrap();
    h.request(
        2,
        "session/fork",
        json!({
            "sessionId":"src","cwd":cwd,
            "_meta":{"ai.lody/fork_at_turn":{"version":1,"turnId":"t"}}
        }),
    )
    .await;
    c.answer("session.summaries", json!([{"sessionId":"src","cwd":cwd}]))
        .await;
    c.answer(
        "session.branches",
        json!({"defaultBranchId":"child","branches":[
            {"branchId":"main","head":9,"state":"open"},
            {"branchId":"child","parentBranchId":"main","branchPoint":0,"head":3,"state":"open"}
        ]}),
    )
    .await;
    let child = c.call("session.turn.get").await;
    assert_eq!(
        child["params"],
        json!({"sessionId":"src","branchId":"child","turnId":"t"})
    );
    c.ok(&child, json!({"branchId":"child","through":3,"turn":null}));
    let root = c.call("session.turn.get").await;
    assert_eq!(
        root["params"],
        json!({"sessionId":"src","branchId":"main","turnId":"t"})
    );
    c.ok(
        &root,
        json!({
            "branchId":"main","through":9,
            "turn":{"turnId":"t","sequence":7,"ended":true}
        }),
    );
    let fork = c.call("session.fork").await;
    assert_eq!(fork["params"], json!({"sessionId":"src","at":7}));
    c.reject(&fork, "session_invalid_input");
    assert_eq!(
        h.answer(2).await["error"]["data"]["nativeAppError"],
        "session_invalid_input"
    );
    h.finish().await;
}

#[tokio::test]
async fn v2_fork_post_creation_failures_include_created_session_id() {
    let (mut h, mut c, _) = parity_client(false).await;
    let cwd = std::fs::canonicalize("/tmp").unwrap();
    h.request(2, "session/fork", json!({"sessionId":"src","cwd":cwd}))
        .await;
    c.answer("session.summaries", json!([{"sessionId":"src","cwd":cwd}]))
        .await;
    c.directory("main").await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":5,"turn":null}),
    )
    .await;
    c.answer("session.fork", json!({"sessionId":"forked-attach"}))
        .await;
    let attach = c.call("session.attach").await;
    c.reject(&attach, "attach_failed");
    let failed = h.answer(2).await;
    assert_eq!(
        failed["error"]["data"]["sessionId"], "forked-attach",
        "{failed}"
    );
    assert_eq!(
        failed["error"]["data"]["nativeAppError"], "attach_failed",
        "{failed}"
    );
    h.finish().await;

    let (mut h, mut c, mcp) = fork_until_mcp().await;
    c.reject(&mcp, "mcp_binding_failed");
    let release = c.call("session.mcp_temporary.detach").await;
    assert_eq!(release["params"]["sessionId"], "forked");
    c.ok(&release, json!({}));
    assert_eq!(c.next_method().await, "session.detach");
    let failed = h.answer(2).await;
    assert_eq!(failed["error"]["data"]["sessionId"], "forked", "{failed}");
    assert_eq!(
        failed["error"]["data"]["nativeAppError"], "mcp_binding_failed",
        "{failed}"
    );
    h.finish().await;

    let (mut h, mut c, _mcp) = fork_until_mcp().await;
    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    let failed = h.answer(2).await;
    assert_eq!(failed["error"]["data"]["sessionId"], "forked", "{failed}");
    assert_eq!(
        failed["error"]["data"]["code"], "daemon_unavailable",
        "{failed}"
    );
    h.finish().await;
}

#[tokio::test]
async fn v2_fork_at_turn_capability_validation_and_legacy_fallback() {
    let cwd = std::fs::canonicalize("/tmp").unwrap();
    let models = json!({"models":[{"providerId":"plain","model":{"id":"beta","name":"Beta"}}]});

    let (mut h, mut c, init) = parity_client(false).await;
    assert!(
        init["result"]["capabilities"].get("_meta").is_none(),
        "{init}"
    );
    h.request(
        2,
        "session/fork",
        json!({
            "sessionId": "src",
            "cwd": cwd,
            "_meta": {"ai.lody/fork_at_turn": {"version": 1, "turnId": "t1"}}
        }),
    )
    .await;
    c.answer("session.summaries", json!([{"sessionId":"src","cwd":cwd}]))
        .await;
    c.directory("main").await;
    let turn_read = c.call("session.turn.get").await;
    assert!(
        turn_read["params"].get("turnId").is_none(),
        "undeclared client must ignore ai.lody/fork_at_turn: {turn_read}"
    );
    c.ok(
        &turn_read,
        json!({"branchId":"main","through":9,"turn":null}),
    );
    let fork_call = c.call("session.fork").await;
    assert_eq!(fork_call["params"], json!({"sessionId":"src","at":9}));
    c.ok(&fork_call, json!({"sessionId":"fork-undeclared"}));
    c.answer(
        "session.attach",
        json!({"sequence":9,"model":{"providerId":"plain","modelId":"beta"}}),
    )
    .await;
    let tree =
        json!({"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":9}]});
    c.answer("session.branches", tree.clone()).await;
    c.answer("session.permission.get", policy("workspace-write"))
        .await;
    c.answer("provider.models.query", models.clone()).await;
    c.answer("account.providers", json!([])).await;
    c.answer(
        "session.model.get",
        json!({"branchId":"main","through":9,"configuration":{"model":{"providerId":"plain","modelId":"beta"}}}),
    )
    .await;
    c.answer("session.permission.get", policy("workspace-write"))
        .await;
    c.answer("session.branches", tree).await;
    assert_eq!(h.answer(2).await["result"]["sessionId"], "fork-undeclared");
    h.finish().await;

    let (mut h, mut c, init) = parity_client(true).await;
    assert_eq!(
        init["result"]["capabilities"]["_meta"]["ai.lody/fork_at_turn"],
        json!({"version": 1}),
        "{init}"
    );

    for (id, meta) in [
        (
            2,
            json!({
                "ai.lody/fork_at_turn": null,
                "lody": {"forkAtTurn": {"version": 1, "turnId": "t1"}}
            }),
        ),
        (
            3,
            json!({
                "ai.lody/fork_at_turn": {"version": 2, "turnId": "t1"},
                "lody": {"forkAtTurn": {"version": 1, "turnId": "t1"}}
            }),
        ),
        (
            4,
            json!({"ai.lody/fork_at_turn": {"version": 1, "turnId": ""}}),
        ),
        (41, json!({"ai.lody/fork_at_turn": [1, "t1"]})),
        (42, json!({"lody": {"forkAtTurn": [1, "t1"]}})),
    ] {
        h.request(
            id,
            "session/fork",
            json!({"sessionId":"src","cwd":cwd,"_meta":meta}),
        )
        .await;
        assert_eq!(h.answer(id).await["error"]["code"], -32602, "id={id}");
    }

    for (id, turn_id, turn_state) in [
        (
            5,
            "t-open",
            json!({"turnId":"t-open","sequence":4,"ended":false}),
        ),
        (6, "t-missing", Value::Null),
    ] {
        h.request(
            id,
            "session/fork",
            json!({
                "sessionId":"src",
                "cwd":cwd,
                "_meta":{"ai.lody/fork_at_turn":{"version":1,"turnId":turn_id}}
            }),
        )
        .await;
        c.answer("session.summaries", json!([{"sessionId":"src","cwd":cwd}]))
            .await;
        c.directory("main").await;
        let turn_read = c.call("session.turn.get").await;
        assert_eq!(turn_read["params"]["turnId"], turn_id);
        c.ok(
            &turn_read,
            json!({"branchId":"main","through":10,"turn":turn_state}),
        );
        assert_eq!(h.answer(id).await["error"]["code"], -32602, "id={id}");
    }

    for (id, meta, turn_id, seq, forked_id) in [
        (
            7,
            json!({"ai.lody/fork_at_turn":{"version":1,"turnId":"t1"}}),
            "t1",
            5u64,
            "fork-middle",
        ),
        (
            8,
            json!({"lody":{"forkAtTurn":{"version":1,"turnId":"t2"}}}),
            "t2",
            10u64,
            "fork-last",
        ),
    ] {
        h.request(
            id,
            "session/fork",
            json!({"sessionId":"src","cwd":cwd,"_meta":meta}),
        )
        .await;
        c.answer("session.summaries", json!([{"sessionId":"src","cwd":cwd}]))
            .await;
        c.directory("main").await;
        let turn_read = c.call("session.turn.get").await;
        assert_eq!(turn_read["params"]["turnId"], turn_id);
        c.ok(
            &turn_read,
            json!({"branchId":"main","through":10,"turn":{"turnId":turn_id,"sequence":seq,"ended":true}}),
        );
        let fork_call = c.call("session.fork").await;
        assert_eq!(fork_call["params"], json!({"sessionId":"src","at":seq}));
        c.ok(&fork_call, json!({"sessionId":forked_id}));
        c.answer(
            "session.attach",
            json!({"sequence":seq,"model":{"providerId":"plain","modelId":"beta"}}),
        )
        .await;
        let tree = json!({"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":seq}]});
        c.answer("session.branches", tree.clone()).await;
        c.answer("session.permission.get", policy("workspace-write"))
            .await;
        c.answer("provider.models.query", models.clone()).await;
        c.answer("account.providers", json!([])).await;
        c.answer(
            "session.model.get",
            json!({"branchId":"main","through":seq,"configuration":{"model":{"providerId":"plain","modelId":"beta"}}}),
        )
        .await;
        c.answer("session.permission.get", policy("workspace-write"))
            .await;
        c.answer("session.branches", tree.clone()).await;
        assert_eq!(h.answer(id).await["result"]["sessionId"], forked_id);
        c.answer(
            "session.attach",
            json!({"sequence":seq,"model":{"providerId":"plain","modelId":"beta"}}),
        )
        .await;
        c.answer("session.branches", tree).await;
        c.answer("session.history", page(seq, json!([]))).await;
    }
    h.finish().await;
}

#[tokio::test]
async fn v2_fork_reconciles_model_change_during_mcp_bind() {
    let (mut h, mut c, mcp) = fork_until_mcp().await;
    c.frames
        .send(json!({"jsonrpc":"2.0","method":"session.event","params":{
            "sessionId":"forked","branchId":"main","event":configured_event(6, "plain", "beta")
        }}))
        .unwrap();
    c.ok(&mcp, json!({}));

    let reply = h.frame().await;
    assert_eq!(reply["id"], 2, "{reply}");
    assert!(command_names(&reply["result"]).contains(&"usage"));

    let attach = c.call("session.attach").await;
    assert_eq!(attach["params"]["sessionId"], "forked");
    c.ok(
        &attach,
        json!({"sequence":7,"model":{"providerId":"plain","modelId":"beta"}}),
    );
    let tree =
        json!({"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":7}]});
    c.answer("session.branches", tree).await;
    c.answer("session.mcp_temporary.renew", json!({})).await;
    let history = c.call("session.history").await;
    assert_eq!(history["params"]["after"], 5);
    c.ok(
        &history,
        page(
            7,
            json!([
                configured_event(6, "plain", "beta"),
                configured_event(7, "plain", "beta")
            ]),
        ),
    );

    let config = update(&mut h, "config_option_update").await;
    let model = config["configOptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["configId"] == "model")
        .unwrap();
    assert_eq!(model["currentValue"], "plain/beta");
    let commands = update(&mut h, "available_commands_update").await;
    assert!(!command_names(&commands).contains(&"usage"));

    h.request(3, "session/list", json!({})).await;
    c.answer("session.summaries", json!([])).await;
    assert_eq!(h.frame().await["id"], 3);
    h.finish().await;
}

#[tokio::test]
async fn v2_fork_reconciles_turn_approval_and_title_during_mcp_bind() {
    let (mut h, mut c, mcp) = fork_until_mcp().await;
    let approval = json!({
        "sessionId":"forked",
        "branchId":"main",
        "requestId":"approval-c1",
        "env":"local",
        "source":{"kind":"tool","turn_id":"t2","request_id":"r2","call_id":"c1"},
        "call":{"name":"confirm","input":{}},
        "reason":"Needs review"
    });
    c.frames
        .send(json!({"jsonrpc":"2.0","method":"approval.request","params":approval}))
        .unwrap();
    c.ok(&mcp, json!({}));

    let reply = h.frame().await;
    assert_eq!(reply["id"], 2, "{reply}");

    let attach = c.call("session.attach").await;
    assert_eq!(attach["params"]["sessionId"], "forked");
    c.ok(
        &attach,
        json!({
            "sequence":12,
            "title":"Renamed in window",
            "titleRevision":1,
            "model":{"providerId":"quota","modelId":"alpha"}
        }),
    );
    c.frames
        .send(json!({"jsonrpc":"2.0","method":"approval.request","params":approval}))
        .unwrap();
    c.answer(
        "session.branches",
        json!({"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":12}]}),
    )
    .await;
    c.answer("session.mcp_temporary.renew", json!({})).await;
    let history = c.call("session.history").await;
    assert_eq!(history["params"]["after"], 5);
    c.ok(
        &history,
        page(
            12,
            json!([
                message("other", 6),
                terminal("other", 7, "applied"),
                turn("t1", 8, None),
                {"id":"text-9","sequence":9,"create_at":1,"type":"step","name":"text",
                 "data":{"request_id":"r1","turn_id":"t1","delta":"done"}},
                turn("t1", 10, Some("end_turn")),
                turn("t2", 11, None),
                {"id":"calls-12","sequence":12,"create_at":1,"type":"step","name":"tool-call",
                 "data":{"request_id":"r2","turn_id":"t2","calls":[{"id":"c1","name":"confirm","input":{}}]}}
            ]),
        ),
    );

    let mut titles = Vec::new();
    let mut texts = Vec::new();
    let mut idle_count = 0;
    let mut permissions = Vec::new();
    let mut saw_requires_action = false;
    let mut saw_config = false;
    h.request(3, "session/list", json!({})).await;
    c.answer("session.summaries", json!([])).await;
    loop {
        let frame = h.frame().await;
        if frame["id"] == 3 {
            break;
        }
        if frame["method"] == "session/request_permission" {
            permissions.push(frame);
            continue;
        }
        let u = &frame["params"]["update"];
        match u["sessionUpdate"].as_str() {
            Some("session_info_update") => {
                if let Some(title) = u["title"].as_str() {
                    titles.push(title.to_owned());
                }
            }
            Some("agent_message_chunk") => {
                if let Some(text) = u["content"]["text"].as_str() {
                    texts.push(text.to_owned());
                }
            }
            Some("state_update") if u["state"] == "idle" => idle_count += 1,
            Some("state_update") if u["state"] == "requires_action" => saw_requires_action = true,
            Some("config_option_update") => saw_config = true,
            _ => {}
        }
    }
    assert_eq!(titles, ["Renamed in window"]);
    assert_eq!(texts, ["done"]);
    assert_eq!(idle_count, 1);
    assert_eq!(permissions.len(), 1, "{permissions:?}");
    assert!(saw_requires_action);
    assert!(!saw_config);
    h.finish().await;
}

#[tokio::test]
async fn v2_fork_reconciles_default_branch_switch_during_mcp_bind() {
    let (mut h, mut c, mcp) = fork_until_mcp().await;
    c.ok(&mcp, json!({}));

    let reply = h.frame().await;
    assert_eq!(reply["id"], 2, "{reply}");
    assert!(command_names(&reply["result"]).contains(&"usage"));

    let attach = c.call("session.attach").await;
    assert_eq!(attach["params"]["sessionId"], "forked");
    c.ok(
        &attach,
        json!({"sequence":5,"model":{"providerId":"quota","modelId":"alpha"}}),
    );
    let moved_tree = json!({
        "defaultBranchId":"child",
        "branches":[
            {"branchId":"main","state":"open","head":5},
            {"branchId":"child","state":"open","head":7}
        ]
    });
    c.answer("session.branches", moved_tree.clone()).await;
    c.answer("session.mcp_temporary.renew", json!({})).await;
    let models = json!({"models":[
        {"providerId":"quota","model":{"id":"alpha","name":"Alpha"}},
        {"providerId":"plain","model":{"id":"beta","name":"Beta"}}
    ]});
    c.answer(
        "session.model.get",
        json!({"branchId":"child","through":7,"configuration":{"model":{"providerId":"plain","modelId":"beta"}}}),
    )
    .await;
    c.answer("session.permission.get", policy("workspace-write"))
        .await;
    c.answer("provider.models.query", models).await;
    c.answer("account.providers", json!([{"providerId":"quota"}]))
        .await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"child","through":7,"turn":null}),
    )
    .await;
    c.answer("session.history", page(7, json!([]))).await;
    c.answer(
        "session.model.get",
        json!({"branchId":"child","through":7,"configuration":{"model":{"providerId":"plain","modelId":"beta"}}}),
    )
    .await;
    c.answer("session.permission.get", policy("workspace-write"))
        .await;
    c.answer("session.branches", moved_tree).await;

    let config = update(&mut h, "config_option_update").await;
    let model = config["configOptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["configId"] == "model")
        .unwrap();
    assert_eq!(model["currentValue"], "plain/beta");
    reload_warning(&mut h).await;
    let commands = update(&mut h, "available_commands_update").await;
    assert!(!command_names(&commands).contains(&"usage"));
    h.request(3, "session/list", json!({})).await;
    c.answer("session.summaries", json!([])).await;
    assert_eq!(h.frame().await["id"], 3);
    h.finish().await;
}

#[tokio::test]
async fn v2_fork_without_changes_emits_no_extra_updates_and_queues_prompt_during_catchup() {
    let (mut h, mut c, _) = parity_client(false).await;
    let cwd = std::fs::canonicalize("/tmp").unwrap();
    let models = json!({"models":[
        {"providerId":"quota","model":{"id":"alpha","name":"Alpha"}}
    ]});
    let tree =
        json!({"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":5}]});

    h.request(2, "session/fork", json!({"sessionId":"src","cwd":cwd}))
        .await;
    c.answer("session.summaries", json!([{"sessionId":"src","cwd":cwd}]))
        .await;
    c.directory("main").await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":5,"turn":null}),
    )
    .await;
    c.answer("session.fork", json!({"sessionId":"forked"}))
        .await;
    c.answer(
        "session.attach",
        json!({"sequence":5,"model":{"providerId":"quota","modelId":"alpha"}}),
    )
    .await;
    c.answer("session.branches", tree.clone()).await;
    c.answer("session.permission.get", policy("workspace-write"))
        .await;
    c.answer("provider.models.query", models).await;
    c.answer("account.providers", json!([{"providerId":"quota"}]))
        .await;
    c.answer(
        "session.model.get",
        json!({"branchId":"main","through":5,"configuration":{"model":{"providerId":"quota","modelId":"alpha"}}}),
    )
    .await;
    c.answer("session.permission.get", policy("workspace-write"))
        .await;
    c.answer("session.branches", tree.clone()).await;

    let reply = h.frame().await;
    assert_eq!(reply["id"], 2, "{reply}");

    let catchup_attach = c.call("session.attach").await;
    assert_eq!(catchup_attach["params"]["sessionId"], "forked");
    h.request(
        3,
        "session/prompt",
        json!({"sessionId":"forked","prompt":[{"type":"text","text":"queued"}]}),
    )
    .await;
    c.ok(
        &catchup_attach,
        json!({"sequence":5,"model":{"providerId":"quota","modelId":"alpha"}}),
    );
    c.answer("session.branches", tree).await;
    let history = c.call("session.history").await;
    assert_eq!(history["params"]["after"], 5);
    c.ok(&history, page(5, json!([])));

    let submit = c.call("session.submit").await;
    assert_eq!(submit["params"]["sessionId"], "forked");
    c.ok(&submit, inserted(&submit, input(&submit, "m1", 6)));
    c.frames
        .send(json!({"jsonrpc":"2.0","method":"session.event","params":{
            "sessionId":"forked","branchId":"main","event":terminal("m1", 7, "applied")
        }}))
        .unwrap();
    let accepted = h.frame().await;
    assert_eq!(accepted["id"], 3, "no extra updates expected: {accepted}");
    assert_eq!(accepted["result"]["messageId"], "m1");
    h.finish().await;
}

#[tokio::test]
async fn v2_turn_ids_emit_both_keys_on_live_and_replay_and_omit_when_undeclared() {
    let cwd = std::fs::canonicalize("/tmp").unwrap();
    let models = json!({"models":[{"providerId":"plain","model":{"id":"beta","name":"Beta"}}]});
    let meta = |turn: &str| json!({"ai.lody/turn_id": turn, "lody": {"turnId": turn}});

    let events = vec![
        json!({
            "id":"u1","sequence":1,"create_at":1,"type":"input","name":"message",
            "data":{"user":{"content":[{"type":"text","text":"ask one"}]}}
        }),
        terminal("u1", 2, "applied"),
        turn("t1", 3, None),
        json!({"id":"cons1","sequence":4,"create_at":1,"type":"input","name":"consumed","data":{"input_id":"u1"}}),
        json!({"id":"th1","sequence":5,"create_at":1,"type":"step","name":"thinking","data":{"turn_id":"t1","request_id":"r1","delta":"plan one"}}),
        json!({"id":"tx1","sequence":6,"create_at":1,"type":"step","name":"text","data":{"turn_id":"t1","request_id":"r1","delta":"answer one"}}),
        json!({"id":"tc1","sequence":7,"create_at":1,"type":"step","name":"tool-call","data":{"turn_id":"t1","request_id":"r1","calls":[{"id":"c1","name":"read","input":{"path":"a.rs"}}]}}),
        json!({"id":"tr1","sequence":8,"create_at":1,"type":"step","name":"tool-result","data":{"turn_id":"t1","request_id":"r1","results":[{"call_id":"c1","result":{"content":"ok"}}]}}),
        json!({"id":"me1","sequence":9,"create_at":1,"type":"step","name":"model-output-end","data":{"turn_id":"t1","request_id":"r1","status":"completed","finish_reason":"end_turn"}}),
        json!({"id":"cs1","sequence":10,"create_at":1,"type":"context","name":"compaction-start","data":{"trigger":"threshold","strategy":"summary","through":9,"turn_id":"t1"}}),
        compacted(11, 10, "completed"),
        turn("t1", 12, Some("done")),
        json!({
            "id":"u2","sequence":13,"create_at":1,"type":"input","name":"message",
            "data":{"user":{"content":[{"type":"text","text":"ask two"}]}}
        }),
        terminal("u2", 14, "applied"),
        turn("t2", 15, None),
        json!({"id":"cons2","sequence":16,"create_at":1,"type":"input","name":"consumed","data":{"input_id":"u2"}}),
        json!({"id":"th2","sequence":17,"create_at":1,"type":"step","name":"thinking","data":{"turn_id":"t2","request_id":"r2","delta":"plan two"}}),
        json!({"id":"tx2","sequence":18,"create_at":1,"type":"step","name":"text","data":{"turn_id":"t2","request_id":"r2","delta":"answer two"}}),
        json!({"id":"tc2","sequence":19,"create_at":1,"type":"step","name":"tool-call","data":{"turn_id":"t2","request_id":"r2","calls":[{"id":"c2","name":"read","input":{"path":"b.rs"}}]}}),
        json!({"id":"tr2","sequence":20,"create_at":1,"type":"step","name":"tool-result","data":{"turn_id":"t2","request_id":"r2","results":[{"call_id":"c2","result":{"content":"ok"}}]}}),
        json!({"id":"me2","sequence":21,"create_at":1,"type":"step","name":"model-output-end","data":{"turn_id":"t2","request_id":"r2","status":"completed","finish_reason":"end_turn"}}),
        json!({"id":"cs2","sequence":22,"create_at":1,"type":"context","name":"compaction-start","data":{"trigger":"threshold","strategy":"summary","through":21,"turn_id":"t2"}}),
        compacted(23, 22, "completed"),
        turn("t2", 24, Some("done")),
        compacting(25),
        compacted(26, 25, "completed"),
    ];

    let turns = [
        ("t1", "u1", "r1", "c1", r#"["compaction",10]"#),
        ("t2", "u2", "r2", "c2", r#"["compaction",22]"#),
    ];

    let (mut h, mut c, _) = parity_client(true).await;
    h.request(2, "session/new", json!({"cwd": cwd})).await;
    loop {
        tokio::select! {
            call = timeout_at(c.deadline, c.native.recv()) => {
                let call = call.unwrap().unwrap();
                match call["method"].as_str().unwrap_or_default() {
                    "session.create" => c.ok(&call, json!({"sessionId": "session"})),
                    "session.attach" => c.ok(&call, json!({"sequence":0,"model":{"providerId":"plain","modelId":"beta"}})),
                    "session.branches" => c.ok(&call, json!({"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":0}]})),
                    "session.permission.get" => c.ok(&call, policy("workspace-write")),
                    "provider.models.query" => c.ok(&call, models.clone()),
                    "account.providers" => c.ok(&call, json!([])),
                    "session.history" => c.ok(&call, page(0, json!([]))),
                    "session.turn.get" => c.ok(&call, json!({"branchId":"main","through":0,"turn":null})),
                    other => panic!("unexpected call {other}: {call}"),
                }
            }
            frame = h.frame() => {
                if frame.get("id") == Some(&json!(2)) {
                    assert_eq!(frame["result"]["sessionId"], "session");
                    break;
                }
            }
        }
    }

    for event in &events {
        c.event("main", event.clone());
    }
    let mut live_updates = Vec::new();
    loop {
        let frame = h.frame().await;
        if frame["method"] == "session/update" {
            let u = frame["params"]["update"].clone();
            let done = u["sessionUpdate"] == "compaction_update"
                && u["compactionId"] == r#"["compaction",25]"#
                && u["status"] == "completed";
            live_updates.push(u);
            if done {
                break;
            }
        }
    }
    for (turn_id, user_id, req_id, call_id, compact_id) in turns {
        let expected = meta(turn_id);
        let user_frames: Vec<_> = live_updates
            .iter()
            .filter(|u| u["sessionUpdate"] == "user_message" && u["messageId"] == user_id)
            .collect();
        assert_eq!(user_frames.len(), 2, "{turn_id}: {user_frames:?}");
        assert!(user_frames[0].get("_meta").is_none(), "{user_frames:?}");
        assert!(user_frames[1].get("content").is_none(), "{user_frames:?}");
        assert_eq!(user_frames[1]["_meta"], expected);
        assert!(
            live_updates.iter().any(|u| {
                u["sessionUpdate"] == "agent_thought_chunk"
                    && u["messageId"] == format!("thought:{req_id}")
                    && u["_meta"] == expected
            }),
            "missing thought turn_id for {turn_id}: {live_updates:?}"
        );
        assert!(
            live_updates.iter().any(|u| {
                u["sessionUpdate"] == "agent_message_chunk"
                    && u["messageId"] == req_id
                    && u["_meta"] == expected
            }),
            "missing message turn_id for {turn_id}: {live_updates:?}"
        );
        let tool_frames: Vec<_> = live_updates
            .iter()
            .filter(|u| {
                u["sessionUpdate"] == "tool_call_update"
                    && u["toolCallId"]
                        .as_str()
                        .is_some_and(|id| id.contains(call_id))
            })
            .collect();
        assert_eq!(tool_frames.len(), 2, "{turn_id}: {tool_frames:?}");
        assert_eq!(tool_frames[0]["status"], "pending");
        assert_eq!(tool_frames[0]["_meta"], expected);
        assert_eq!(tool_frames[1]["status"], "completed");
        assert_eq!(tool_frames[1]["_meta"], expected);
        let compact_frames: Vec<_> = live_updates
            .iter()
            .filter(|u| {
                u["sessionUpdate"] == "compaction_update" && u["compactionId"] == compact_id
            })
            .collect();
        assert_eq!(compact_frames.len(), 2, "{turn_id}: {compact_frames:?}");
        assert_eq!(compact_frames[0]["status"], "in_progress");
        assert_eq!(compact_frames[0]["_meta"], expected);
        assert_eq!(compact_frames[1]["status"], "completed");
        assert_eq!(compact_frames[1]["_meta"], expected);
    }
    let manual_live: Vec<_> = live_updates
        .iter()
        .filter(|u| {
            u["sessionUpdate"] == "compaction_update" && u["compactionId"] == r#"["compaction",25]"#
        })
        .collect();
    assert_eq!(manual_live.len(), 2, "{manual_live:?}");
    for u in manual_live {
        assert!(u.get("_meta").is_none(), "manual compaction has meta: {u}");
    }
    h.finish().await;

    for declared in [true, false] {
        let (mut h, mut c, _) = parity_client(declared).await;
        h.request(
            2,
            "session/resume",
            json!({"sessionId":"session","cwd":cwd,"replayFrom":{"type":"start"}}),
        )
        .await;
        c.answer(
            "session.attach",
            json!({"sequence":26,"model":{"providerId":"plain","modelId":"beta"}}),
        )
        .await;
        let tree = json!({"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":26}]});
        c.answer("session.branches", tree.clone()).await;
        c.answer("session.permission.get", policy("workspace-write"))
            .await;
        c.answer("provider.models.query", models.clone()).await;
        c.answer("account.providers", json!([])).await;
        let hist = c.call("session.history").await;
        c.ok(&hist, page(26, Value::Array(events.clone())));
        let mut replayed = Vec::new();
        loop {
            tokio::select! {
                call = timeout_at(c.deadline, c.native.recv()) => {
                    let call = call.unwrap().unwrap();
                    match call["method"].as_str().unwrap_or_default() {
                        "session.model.get" => c.ok(&call, json!({"branchId":"main","through":26,"configuration":{"model":{"providerId":"plain","modelId":"beta"}}})),
                        "session.permission.get" => c.ok(&call, policy("workspace-write")),
                        "session.branches" => c.ok(&call, tree.clone()),
                        other => panic!("unexpected call {other}: {call}"),
                    }
                }
                frame = h.frame() => {
                    if frame.get("id") == Some(&json!(2)) {
                        break;
                    }
                    if frame["method"] == "session/update" {
                        replayed.push(frame["params"]["update"].clone());
                    }
                }
            }
        }
        if declared {
            for (turn_id, user_id, req_id, call_id, compact_id) in turns {
                let expected = meta(turn_id);
                let user_frames: Vec<_> = replayed
                    .iter()
                    .filter(|u| u["sessionUpdate"] == "user_message" && u["messageId"] == user_id)
                    .collect();
                assert_eq!(user_frames.len(), 2, "replay {turn_id}: {user_frames:?}");
                assert!(user_frames[0].get("_meta").is_none(), "{user_frames:?}");
                assert!(user_frames[1].get("content").is_none(), "{user_frames:?}");
                assert_eq!(user_frames[1]["_meta"], expected);
                assert!(
                    replayed.iter().any(|u| {
                        u["sessionUpdate"] == "agent_thought"
                            && u["messageId"] == format!("thought:{req_id}")
                            && u["_meta"] == expected
                    }),
                    "missing replayed thought turn_id for {turn_id}: {replayed:?}"
                );
                assert!(
                    replayed.iter().any(|u| {
                        u["sessionUpdate"] == "agent_message"
                            && u["messageId"] == req_id
                            && u["_meta"] == expected
                    }),
                    "missing replayed message turn_id for {turn_id}: {replayed:?}"
                );
                let tool_frames: Vec<_> = replayed
                    .iter()
                    .filter(|u| {
                        u["sessionUpdate"] == "tool_call_update"
                            && u["toolCallId"]
                                .as_str()
                                .is_some_and(|id| id.contains(call_id))
                    })
                    .collect();
                assert!(
                    tool_frames
                        .iter()
                        .any(|u| u["status"] == "completed" && u["_meta"] == expected),
                    "missing replayed completed tool turn_id for {turn_id}: {tool_frames:?}"
                );
                for u in &tool_frames {
                    assert_eq!(
                        u["_meta"], expected,
                        "replay tool frame missing turn_id: {u}"
                    );
                }
                let compact_frames: Vec<_> = replayed
                    .iter()
                    .filter(|u| {
                        u["sessionUpdate"] == "compaction_update" && u["compactionId"] == compact_id
                    })
                    .collect();
                assert_eq!(
                    compact_frames.len(),
                    2,
                    "replay {turn_id}: {compact_frames:?}"
                );
                assert_eq!(compact_frames[0]["status"], "in_progress");
                assert_eq!(compact_frames[0]["_meta"], expected);
                assert_eq!(compact_frames[1]["status"], "completed");
                assert_eq!(compact_frames[1]["_meta"], expected);
            }
            let manual_replayed: Vec<_> = replayed
                .iter()
                .filter(|u| {
                    u["sessionUpdate"] == "compaction_update"
                        && u["compactionId"] == r#"["compaction",25]"#
                })
                .collect();
            assert_eq!(manual_replayed.len(), 2, "{manual_replayed:?}");
            for u in manual_replayed {
                assert!(
                    u.get("_meta").is_none(),
                    "replayed manual compaction has meta: {u}"
                );
            }
        } else {
            for u in &replayed {
                assert!(
                    u.get("_meta").is_none(),
                    "undeclared client must not receive turn_id metadata: {u}"
                );
            }
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn v2_fork_includes_archived_sources_in_summaries_lookup() {
    let (mut h, mut c, _) = parity_client(false).await;
    let cwd = std::fs::canonicalize("/tmp").unwrap();
    let other = std::env::current_dir().unwrap();
    let models = json!({"models":[
        {"providerId":"plain","model":{"id":"alpha","name":"Alpha"}}
    ]});
    let tree =
        json!({"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":5}]});

    h.request(
        2,
        "session/fork",
        json!({"sessionId":"archived-src","cwd":other}),
    )
    .await;
    let lookup = c.call("session.summaries").await;
    assert_eq!(lookup["params"], json!({"archived":"include"}), "{lookup}");
    c.ok(&lookup, json!([{"sessionId":"archived-src","cwd":cwd}]));
    assert_eq!(h.answer(2).await["error"]["code"], -32602);

    h.request(
        3,
        "session/fork",
        json!({"sessionId":"archived-src","cwd":cwd}),
    )
    .await;
    let lookup = c.call("session.summaries").await;
    assert_eq!(lookup["params"], json!({"archived":"include"}), "{lookup}");
    c.ok(&lookup, json!([{"sessionId":"archived-src","cwd":cwd}]));
    c.directory("main").await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":5,"turn":null}),
    )
    .await;
    let fork_call = c.call("session.fork").await;
    assert_eq!(
        fork_call["params"],
        json!({"sessionId":"archived-src","at":5})
    );
    c.ok(&fork_call, json!({"sessionId":"forked-archived"}));
    c.answer(
        "session.attach",
        json!({"sequence":5,"model":{"providerId":"plain","modelId":"alpha"}}),
    )
    .await;
    c.answer("session.branches", tree.clone()).await;
    c.answer("session.permission.get", policy("workspace-write"))
        .await;
    c.answer("provider.models.query", models).await;
    c.answer("account.providers", json!([])).await;
    c.answer(
        "session.model.get",
        json!({"branchId":"main","through":5,"configuration":{"model":{"providerId":"plain","modelId":"alpha"}}}),
    )
    .await;
    c.answer("session.permission.get", policy("workspace-write"))
        .await;
    c.answer("session.branches", tree.clone()).await;

    let reply = h.frame().await;
    assert_eq!(reply["id"], 3, "{reply}");
    assert_eq!(reply["result"]["sessionId"], "forked-archived");

    c.answer(
        "session.attach",
        json!({"sequence":5,"model":{"providerId":"plain","modelId":"alpha"}}),
    )
    .await;
    c.answer("session.branches", tree).await;
    c.answer("session.history", page(5, json!([]))).await;
    h.request(4, "session/list", json!({})).await;
    c.answer("session.summaries", json!([])).await;
    assert_eq!(h.frame().await["id"], 4);
    h.finish().await;
}

async fn fork_holding_catchup() -> (Harness, Controls, String, Value, Value, Value) {
    let (mut h, mut c, _) = parity_client(false).await;
    let cwd = std::fs::canonicalize("/tmp")
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let models = json!({"models":[
        {"providerId":"quota","model":{"id":"alpha","name":"Alpha"}},
        {"providerId":"plain","model":{"id":"beta","name":"Beta"}},
        {"providerId":"plain","model":{"id":"gamma","name":"Gamma"}}
    ]});
    let tree =
        json!({"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":5}]});

    h.request(2, "session/fork", json!({"sessionId":"src","cwd":cwd}))
        .await;
    c.answer("session.summaries", json!([{"sessionId":"src","cwd":cwd}]))
        .await;
    c.directory("main").await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":5,"turn":null}),
    )
    .await;
    c.answer("session.fork", json!({"sessionId":"forked"}))
        .await;
    c.answer(
        "session.attach",
        json!({"sequence":5,"model":{"providerId":"quota","modelId":"alpha"}}),
    )
    .await;
    c.answer("session.branches", tree.clone()).await;
    c.answer("session.permission.get", policy("workspace-write"))
        .await;
    c.answer("provider.models.query", models.clone()).await;
    c.answer("account.providers", json!([{"providerId":"quota"}]))
        .await;
    c.answer(
        "session.model.get",
        json!({"branchId":"main","through":5,"configuration":{"model":{"providerId":"quota","modelId":"alpha"}}}),
    )
    .await;
    c.answer("session.permission.get", policy("workspace-write"))
        .await;
    c.answer("session.branches", tree.clone()).await;

    let reply = h.frame().await;
    assert_eq!(reply["id"], 2, "{reply}");
    let catchup_attach = c.call("session.attach").await;
    assert_eq!(catchup_attach["params"]["sessionId"], "forked");
    (h, c, cwd, models, tree, catchup_attach)
}

#[tokio::test]
async fn v2_fork_queues_resume_and_config_until_catchup_settles() {
    let (mut h, mut c, cwd, models, tree, catchup_attach) = fork_holding_catchup().await;
    h.request(
        3,
        "session/resume",
        json!({"sessionId":"forked","cwd":cwd,"replayFrom":{"type":"start"}}),
    )
    .await;
    h.request(4, "session/list", json!({})).await;
    c.answer("session.summaries", json!([])).await;
    assert_eq!(
        h.frame().await["id"],
        4,
        "queued resume must not reply before catch-up settles"
    );

    c.ok(
        &catchup_attach,
        json!({"sequence":5,"model":{"providerId":"quota","modelId":"alpha"}}),
    );
    c.answer("session.branches", tree.clone()).await;
    c.answer("session.history", page(5, json!([]))).await;

    c.answer(
        "session.attach",
        json!({"sequence":5,"model":{"providerId":"quota","modelId":"alpha"}}),
    )
    .await;
    c.answer("session.branches", tree.clone()).await;
    c.answer("session.permission.get", policy("workspace-write"))
        .await;
    c.answer("provider.models.query", models).await;
    c.answer("account.providers", json!([{"providerId":"quota"}]))
        .await;
    c.answer(
        "session.history",
        page(
            5,
            json!([message("prior", 1), terminal("prior", 2, "applied")]),
        ),
    )
    .await;
    c.answer(
        "session.model.get",
        json!({"branchId":"main","through":5,"configuration":{"model":{"providerId":"quota","modelId":"alpha"}}}),
    )
    .await;
    c.answer("session.permission.get", policy("workspace-write"))
        .await;
    c.answer("session.branches", tree).await;

    assert_eq!(update(&mut h, "user_message").await["messageId"], "prior");
    update(&mut h, "replay_complete").await;
    assert_eq!(update(&mut h, "state_update").await["state"], "idle");
    let resumed = h.frame().await;
    assert_eq!(resumed["id"], 3, "{resumed}");
    assert!(resumed["result"].is_object(), "{resumed}");
    h.finish().await;

    let (mut h, mut c, _, models, tree, catchup_attach) = fork_holding_catchup().await;
    h.request(
        3,
        "session/set_config_option",
        json!({"sessionId":"forked","configId":"model","type":"id","value":"plain/beta"}),
    )
    .await;
    h.request(4, "session/list", json!({})).await;
    c.answer("session.summaries", json!([])).await;
    assert_eq!(
        h.frame().await["id"],
        4,
        "queued config must not reply before catch-up settles"
    );

    c.ok(
        &catchup_attach,
        json!({"sequence":5,"model":{"providerId":"quota","modelId":"alpha"}}),
    );
    c.answer("session.branches", tree).await;
    c.answer("session.history", page(5, json!([]))).await;

    let update_call = c.call("session.model.update").await;
    assert_eq!(update_call["params"]["modelId"], "beta");
    c.ok(
        &update_call,
        json!({"outcome":"adopted","model":{"providerId":"plain","modelId":"beta"}}),
    );
    c.answer(
        "session.model.get",
        json!({"branchId":"main","through":6,"configuration":{"model":{"providerId":"plain","modelId":"beta"}}}),
    )
    .await;
    c.answer("provider.models.query", models).await;

    let configured = h.frame().await;
    assert_eq!(configured["id"], 3, "{configured}");
    let model = configured["result"]["configOptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["configId"] == "model")
        .unwrap();
    assert_eq!(model["currentValue"], "plain/beta");
    let commands = update(&mut h, "available_commands_update").await;
    assert!(!command_names(&commands).contains(&"usage"));
    h.finish().await;
}

#[tokio::test]
async fn v2_fork_queued_config_runs_before_queued_prompt() {
    let (mut h, mut c, _, models, tree, catchup_attach) = fork_holding_catchup().await;

    h.request(
        3,
        "session/set_config_option",
        json!({"sessionId":"forked","configId":"model","type":"id","value":"plain/beta"}),
    )
    .await;
    h.request(
        4,
        "session/prompt",
        json!({"sessionId":"forked","prompt":[{"type":"text","text":"after model"}]}),
    )
    .await;

    c.ok(
        &catchup_attach,
        json!({"sequence":5,"model":{"providerId":"quota","modelId":"alpha"}}),
    );
    c.answer("session.branches", tree).await;
    c.answer("session.history", page(5, json!([]))).await;

    let update_call = c.call("session.model.update").await;
    assert_eq!(update_call["params"]["modelId"], "beta");
    c.ok(
        &update_call,
        json!({"outcome":"adopted","model":{"providerId":"plain","modelId":"beta"}}),
    );
    c.answer(
        "session.model.get",
        json!({"branchId":"main","through":6,"configuration":{"model":{"providerId":"plain","modelId":"beta"}}}),
    )
    .await;
    c.answer("provider.models.query", models).await;

    let submit = c.call("session.submit").await;
    assert_eq!(submit["params"]["sessionId"], "forked");
    c.ok(&submit, inserted(&submit, input(&submit, "m1", 7)));
    c.frames
        .send(json!({"jsonrpc":"2.0","method":"session.event","params":{
            "sessionId":"forked","branchId":"main","event":terminal("m1", 8, "applied")
        }}))
        .unwrap();

    assert!(h.answer(3).await["result"].is_object());
    assert_eq!(h.answer(4).await["result"]["messageId"], "m1");
    h.finish().await;
}

#[tokio::test]
async fn v2_fork_queued_requests_reply_on_cancel_and_close() {
    let (mut h, mut c, cwd, _, tree, catchup_attach) = fork_holding_catchup().await;
    h.request(
        3,
        "session/set_config_option",
        json!({"sessionId":"forked","configId":"model","type":"id","value":"plain/beta"}),
    )
    .await;
    h.request(
        4,
        "session/resume",
        json!({"sessionId":"forked","cwd":cwd,"replayFrom":{"type":"start"}}),
    )
    .await;
    h.cancel_request(3).await;
    h.cancel_request(4).await;
    c.ok(
        &catchup_attach,
        json!({"sequence":5,"model":{"providerId":"quota","modelId":"alpha"}}),
    );
    c.answer("session.branches", tree.clone()).await;
    c.answer("session.history", page(5, json!([]))).await;
    let mut cancelled = std::collections::HashMap::new();
    for _ in 0..2 {
        let frame = h.frame().await;
        cancelled.insert(
            frame["id"].as_u64().unwrap(),
            frame["error"]["code"].as_i64().unwrap(),
        );
    }
    assert_eq!(cancelled.get(&3), Some(&-32800));
    assert_eq!(cancelled.get(&4), Some(&-32800));
    h.request(5, "session/list", json!({})).await;
    c.answer("session.summaries", json!([])).await;
    assert_eq!(h.frame().await["id"], 5);
    h.finish().await;

    let (mut h, mut c, _, _, tree, catchup_attach) = fork_holding_catchup().await;
    h.request(
        3,
        "session/set_config_option",
        json!({"sessionId":"forked","configId":"model","type":"id","value":"plain/beta"}),
    )
    .await;
    h.request(4, "session/close", json!({"sessionId":"forked"}))
        .await;
    let rejected = h.answer(3).await;
    assert_eq!(rejected["error"]["code"], -32001, "{rejected}");
    c.ok(
        &catchup_attach,
        json!({"sequence":5,"model":{"providerId":"quota","modelId":"alpha"}}),
    );
    c.answer("session.branches", tree.clone()).await;
    c.answer("session.history", page(5, json!([]))).await;
    c.answer("session.branches", tree.clone()).await;
    c.answer(
        "session.summaries",
        json!([{"sessionId":"forked","attachedClients":2}]),
    )
    .await;
    assert_eq!(c.next_method().await, "session.detach");
    assert!(h.answer(4).await["result"].is_object());
    h.finish().await;

    let (mut h, c, cwd, _, _, catchup_attach) = fork_holding_catchup().await;
    h.request(
        3,
        "session/set_config_option",
        json!({"sessionId":"forked","configId":"model","type":"id","value":"plain/beta"}),
    )
    .await;
    h.request(
        4,
        "session/resume",
        json!({"sessionId":"forked","cwd":cwd,"replayFrom":{"type":"start"}}),
    )
    .await;
    c.reject(&catchup_attach, "session_closed");
    let mut closed = std::collections::HashMap::new();
    for _ in 0..2 {
        let frame = h.frame().await;
        closed.insert(
            frame["id"].as_u64().unwrap(),
            frame["error"]["code"].as_i64().unwrap(),
        );
    }
    assert_eq!(closed.get(&3), Some(&-32002));
    assert_eq!(closed.get(&4), Some(&-32002));
    h.finish().await;

    let (mut h, mut c, _, models, tree, _catchup_attach) = fork_holding_catchup().await;
    h.request(
        3,
        "session/set_config_option",
        json!({"sessionId":"forked","configId":"model","type":"id","value":"plain/beta"}),
    )
    .await;
    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    c.answer(
        "session.attach",
        json!({"sequence":5,"model":{"providerId":"quota","modelId":"alpha"}}),
    )
    .await;
    c.answer("session.branches", tree).await;
    mark_history_end("forked");
    c.answer("session.history", page(5, json!([]))).await;
    h.history_complete().await;
    let update_call = c.call("session.model.update").await;
    assert_eq!(update_call["params"]["modelId"], "beta");
    c.ok(
        &update_call,
        json!({"outcome":"adopted","model":{"providerId":"plain","modelId":"beta"}}),
    );
    c.answer(
        "session.model.get",
        json!({"branchId":"main","through":6,"configuration":{"model":{"providerId":"plain","modelId":"beta"}}}),
    )
    .await;
    c.answer("provider.models.query", models).await;
    assert!(h.answer(3).await["result"].is_object());
    h.finish().await;
}

#[tokio::test]
async fn v2_fork_close_rejects_queued_resume_without_reattaching() {
    let (mut h, mut c, cwd, _, tree, catchup_attach) = fork_holding_catchup().await;

    h.request(
        3,
        "session/resume",
        json!({"sessionId":"forked","cwd":cwd,"replayFrom":{"type":"start"}}),
    )
    .await;
    h.request(4, "session/close", json!({"sessionId":"forked"}))
        .await;

    let rejected = h.frame().await;
    assert_eq!(rejected["id"], 3, "{rejected}");
    assert_eq!(
        rejected["error"]["code"], -32800,
        "queued resume must fail with -32800 before catch-up settles: {rejected}"
    );

    c.ok(
        &catchup_attach,
        json!({"sequence":5,"model":{"providerId":"quota","modelId":"alpha"}}),
    );
    c.answer("session.branches", tree.clone()).await;
    c.answer("session.history", page(5, json!([]))).await;
    c.answer("session.branches", tree).await;
    c.answer(
        "session.summaries",
        json!([{"sessionId":"forked","attachedClients":2}]),
    )
    .await;
    assert_eq!(c.next_method().await, "session.detach");
    let closed = h.frame().await;
    assert_eq!(closed["id"], 4, "{closed}");
    assert!(closed["result"].is_object(), "close must succeed: {closed}");

    h.request(5, "session/list", json!({})).await;
    c.answer("session.summaries", json!([])).await;
    assert_eq!(h.frame().await["id"], 5);
    h.finish().await;
}

#[tokio::test]
async fn v2_fork_later_config_does_not_overtake_queued_config() {
    let (mut h, mut c, cwd, _, tree, catchup_attach) = fork_holding_catchup().await;
    let models = json!({"models":[
        {"providerId":"quota","model":{"id":"alpha","name":"Alpha"}},
        {"providerId":"plain","model":{"id":"beta","name":"Beta"}},
        {"providerId":"plain","model":{"id":"gamma","name":"Gamma"}}
    ]});

    h.request(
        3,
        "session/resume",
        json!({"sessionId":"forked","cwd":cwd,"replayFrom":{"type":"start"}}),
    )
    .await;
    h.request(
        4,
        "session/set_config_option",
        json!({"sessionId":"forked","configId":"model","type":"id","value":"plain/beta"}),
    )
    .await;

    c.ok(
        &catchup_attach,
        json!({"sequence":5,"model":{"providerId":"quota","modelId":"alpha"}}),
    );
    c.answer("session.branches", tree.clone()).await;
    c.answer("session.history", page(5, json!([]))).await;

    let mut resume_attach = None;
    let mut model_update = None;
    while resume_attach.is_none() {
        tokio::select! {
            call = c.native.recv() => {
                let call = call.expect("daemon call");
                match call["method"].as_str() {
                    Some("session.attach") => resume_attach = Some(call),
                    Some("session.model.update") => model_update = Some(call),
                    other => panic!("unexpected daemon call {other:?}: {call}"),
                }
            }
            frame = h.frame() => {
                panic!("unexpected early client frame before resume attach: {frame}");
            }
        }
    }
    h.request(
        5,
        "session/set_config_option",
        json!({"sessionId":"forked","configId":"model","type":"id","value":"plain/gamma"}),
    )
    .await;

    let mut late = None;
    while model_update.is_none() || late.is_none() {
        tokio::select! {
            call = c.native.recv(), if model_update.is_none() => {
                let call = call.expect("daemon call");
                assert_eq!(call["method"], "session.model.update", "{call}");
                model_update = Some(call);
            }
            frame = h.frame(), if late.is_none() => {
                assert_eq!(frame["id"], 5, "unexpected client frame while waiting for late config: {frame}");
                late = Some(frame);
            }
        }
    }
    let update_call = model_update.unwrap();
    assert_eq!(
        update_call["params"]["modelId"], "beta",
        "later C overtook queued B: {update_call}"
    );
    let late = late.unwrap();
    assert_eq!(late["error"]["code"], -32001, "{late}");

    c.ok(
        &update_call,
        json!({"outcome":"adopted","model":{"providerId":"plain","modelId":"beta"}}),
    );
    c.ok(
        &resume_attach.unwrap(),
        json!({"sequence":6,"model":{"providerId":"plain","modelId":"beta"}}),
    );

    let mut pending_replies = std::collections::HashMap::new();
    let mut pending_config_get = false;
    loop {
        tokio::select! {
            Some(call) = c.native.recv() => {
                match call["method"].as_str() {
                    Some("session.branches") => c.ok(&call, tree.clone()),
                    Some("session.permission.get") => c.ok(&call, policy("workspace-write")),
                    Some("provider.models.query") => c.ok(&call, models.clone()),
                    Some("account.providers") => c.ok(&call, json!([{"providerId":"quota"}])),
                    Some("session.history") => c.ok(&call, page(6, json!([]))),
                    Some("session.model.get") => {
                        pending_config_get = true;
                        c.ok(&call, json!({"branchId":"main","through":6,"configuration":{"model":{"providerId":"plain","modelId":"beta"}}}));
                    }
                    other => panic!("unexpected call {other:?}: {call}"),
                }
            }
            frame = h.frame() => {
                if let Some(id) = frame["id"].as_u64() {
                    pending_replies.insert(id, frame);
                    if pending_replies.contains_key(&3) && pending_replies.contains_key(&4) {
                        break;
                    }
                }
            }
        }
    }
    assert!(pending_config_get);
    let b_reply = &pending_replies[&4];
    let b_model = b_reply["result"]["configOptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["configId"] == "model")
        .unwrap();
    assert_eq!(b_model["currentValue"], "plain/beta", "{b_reply}");
    let r_reply = &pending_replies[&3];
    let r_model = r_reply["result"]["configOptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["configId"] == "model")
        .unwrap();
    assert_eq!(r_model["currentValue"], "plain/beta", "{r_reply}");
    h.finish().await;
}

#[tokio::test]
async fn ordinary_v2_config_update_does_not_block_following_prompt() {
    let (mut h, mut c, _, models) = open_quota_session().await;

    h.request(
        3,
        "session/set_config_option",
        json!({"sessionId":"session","configId":"model","type":"id","value":"plain/beta"}),
    )
    .await;
    let update_call = c.call("session.model.update").await;
    assert_eq!(update_call["params"]["modelId"], "beta");

    h.request(
        4,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"while configuring"}]}),
    )
    .await;
    let submit = c.call("session.submit").await;
    assert_eq!(submit["params"]["sessionId"], "session");
    c.ok(&submit, inserted(&submit, input(&submit, "m1", 6)));
    c.frames
        .send(json!({"jsonrpc":"2.0","method":"session.event","params":{
            "sessionId":"session","branchId":"main","event":terminal("m1", 7, "applied")
        }}))
        .unwrap();
    let accepted = h.answer(4).await;
    assert_eq!(accepted["result"]["messageId"], "m1", "{accepted}");

    c.ok(
        &update_call,
        json!({"outcome":"adopted","model":{"providerId":"plain","modelId":"beta"}}),
    );
    c.answer(
        "session.model.get",
        json!({"branchId":"main","through":8,"configuration":{"model":{"providerId":"plain","modelId":"beta"}}}),
    )
    .await;
    c.answer("provider.models.query", models).await;
    assert!(h.answer(3).await["result"].is_object());
    h.finish().await;
}

#[tokio::test]
async fn v2_fork_catchup_failure_replies_to_queued_requests_and_retries() {
    let (mut h, mut c, cwd, models, tree, catchup_attach) = fork_holding_catchup().await;

    h.request(
        3,
        "session/set_config_option",
        json!({"sessionId":"forked","configId":"model","type":"id","value":"plain/beta"}),
    )
    .await;
    h.request(
        4,
        "session/resume",
        json!({"sessionId":"forked","cwd":cwd,"replayFrom":{"type":"start"}}),
    )
    .await;
    h.request(
        5,
        "session/set_config_option",
        json!({"sessionId":"forked","configId":"model","type":"id","value":"plain/gamma"}),
    )
    .await;
    h.cancel_request(5).await;
    h.request(7, "session/list", json!({})).await;
    c.answer("session.summaries", json!([])).await;
    assert_eq!(h.frame().await["id"], 7);

    c.frames
        .send(json!({
            "jsonrpc":"2.0",
            "id":catchup_attach["id"],
            "error":{"code":-32602,"message":"Invalid cwd","data":{"appError":"invalid_params"}}
        }))
        .unwrap();

    let mut failed = std::collections::HashMap::new();
    for _ in 0..3 {
        let frame = h.frame().await;
        failed.insert(
            frame["id"].as_u64().unwrap(),
            frame["error"]["code"].as_i64().unwrap(),
        );
    }
    assert_eq!(failed.get(&3), Some(&-32602), "{failed:?}");
    assert_eq!(failed.get(&4), Some(&-32602), "{failed:?}");
    assert_eq!(failed.get(&5), Some(&-32800), "{failed:?}");

    let retry_attach = c.call("session.attach").await;
    assert_eq!(retry_attach["params"]["sessionId"], "forked");

    h.request(
        6,
        "session/set_config_option",
        json!({"sessionId":"forked","configId":"model","type":"id","value":"plain/beta"}),
    )
    .await;
    h.request(8, "session/list", json!({})).await;
    c.answer("session.summaries", json!([])).await;
    assert_eq!(h.frame().await["id"], 8);
    c.ok(
        &retry_attach,
        json!({"sequence":5,"model":{"providerId":"quota","modelId":"alpha"}}),
    );
    c.answer("session.branches", tree).await;
    c.answer("session.history", page(5, json!([]))).await;

    let update_call = c.call("session.model.update").await;
    assert_eq!(update_call["params"]["modelId"], "beta");
    c.ok(
        &update_call,
        json!({"outcome":"adopted","model":{"providerId":"plain","modelId":"beta"}}),
    );
    c.answer(
        "session.model.get",
        json!({"branchId":"main","through":6,"configuration":{"model":{"providerId":"plain","modelId":"beta"}}}),
    )
    .await;
    c.answer("provider.models.query", models).await;
    let configured = h.answer(6).await;
    let model = configured["result"]["configOptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["configId"] == "model")
        .unwrap();
    assert_eq!(model["currentValue"], "plain/beta", "{configured}");
    h.finish().await;
}

#[tokio::test]
async fn ownership_cancel_tracks_received_turns_while_the_destination_is_loading() {
    for moved in [false, true] {
        let (mut h, mut c) = open(false).await;
        c.event("main", turn("a", 9, None));
        h.state("running").await;
        let read = if moved {
            c.frames.send(json!("fixture")).unwrap();
            assert_eq!(c.next_method().await, "reconnected");
            c.answer("session.attach", json!({"sequence":10})).await;
            c.directory("child").await;
            c.call("session.turn.get").await
        } else {
            reconnect_read(&mut c, "fixture", 9).await
        };
        let branch = if moved { "child" } else { "main" };
        if !moved {
            c.event(branch, turn("a", 10, Some("done")));
            h.barrier(&mut c, 3).await;
            h.cancel().await;
            h.barrier(&mut c, 4).await;
        }
        c.event(branch, turn("b", 11, None));
        h.barrier(&mut c, 5).await;
        h.cancel().await;
        h.barrier(&mut c, 6).await;
        if moved {
            c.ok(&read, json!({"branchId":"child","through":8,"turn":null}));
            c.answer("session.history", page(8, json!([]))).await;
            c.directory("child").await;
        } else {
            c.ok(&read, page(9, json!([])));
        }
        let stop = c.call("session.stop").await;
        assert_eq!(
            stop["params"],
            json!({"sessionId":"session","branchId":branch,"turnId":"b"})
        );
        c.ok(&stop, turn_stopped(12));
        c.event(branch, turn("b", 13, Some("cancelled")));
        h.state("idle").await;
        h.state("running").await;
        assert_eq!(h.state("idle").await["stopReason"], "cancelled");
        h.barrier(&mut c, 7).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn ownership_rejection_allows_immediate_replay_after_a_switch() {
    let (mut h, mut c) = open(false).await;
    c.event("main", changed("child", 9));
    let read = c.call("session.turn.get").await;
    h.unkeyed(3, "follow up").await;
    h.barrier(&mut c, 4).await;
    h.unkeyed(6, "/goal").await;
    h.cancel_request(6).await;
    assert_eq!(h.answer(6).await["error"]["code"], -32800);
    c.ok(&read, json!({"branchId":"child","through":8,"turn":null}));
    c.answer("session.history", page(8, json!([]))).await;
    c.directory("child").await;
    reload_warning(&mut h).await;
    h.changed(3).await;
    h.reload(&mut c, "child", 8).await;
    h.unkeyed(7, "follow up").await;
    let submit = c.call("session.submit").await;
    assert_eq!(submit["params"]["branchId"], "child");
    c.ok(
        &submit,
        receipt("child", input(&submit, "accepted", 9), "released"),
    );
    assert_eq!(h.answer(7).await["result"]["messageId"], "accepted");
    h.finish().await;
}

#[tokio::test]
async fn recovery_target_cancels_a_released_input_once_without_new_events() {
    let (mut h, mut c) = open(false).await;
    let sid = release_before_start(&mut h, &mut c).await;
    let read = reconnect_read(&mut c, "fixture", 10).await;
    h.cancel().await;
    h.barrier(&mut c, 4).await;
    c.ok(&read, page(10, json!([])));
    let stop = c.stop_submission().await;
    assert_eq!(
        stop["params"],
        json!({"sessionId":"session","submissionId":sid})
    );
    c.ok(&stop, stop_none());
    h.barrier(&mut c, 5).await;
    h.finish().await;
}

#[tokio::test]
async fn recovery_target_keeps_a_new_compaction_stop_after_an_older_compaction() {
    cancel_buffered_compaction([
        compact_command(9),
        compacting(10),
        compacted(11, 10, "completed"),
    ])
    .await;
}

#[tokio::test]
async fn recovery_target_keeps_a_new_compaction_stop_after_an_older_turn() {
    cancel_buffered_compaction([turn("old", 10, None), turn("old", 11, Some("done"))]).await;
}

async fn cancel_buffered_compaction(previous: impl IntoIterator<Item = Value>) {
    let (mut h, mut c) = open(false).await;
    let read = reconnect_read(&mut c, "fixture", 8).await;
    for event in previous
        .into_iter()
        .chain([compact_command(12), compacting(13)])
    {
        c.event("main", event);
    }
    h.barrier(&mut c, 3).await;
    h.cancel().await;
    h.barrier(&mut c, 4).await;
    c.ok(&read, page(8, json!([])));
    loop {
        let frame = h.frame().await;
        assert_eq!(frame["method"], "session/update", "{frame}");
        let update = &frame["params"]["update"];
        if update["compactionId"] == r#"["compaction",13]"# {
            assert_eq!(update["status"], "in_progress");
            break;
        }
    }
    assert_eq!(collect_stops(&mut h, &mut c, 5).await, ["main"]);
    c.event("main", compacted(14, 13, "cancelled"));
    h.barrier(&mut c, 7).await;
    h.finish().await;
}

#[tokio::test]
async fn recovery_target_keeps_the_view_after_an_offline_round_trip() {
    let (mut h, mut c) = open(false).await;
    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    c.answer("session.attach", json!({"sequence":10})).await;
    c.answer(
        "session.branches",
        json!({"defaultBranchId":"main","branches":[
            {"branchId":"main","head":10,"state":"open"},
            {"branchId":"child","head":8,"state":"open"}
        ]}),
    )
    .await;
    c.answer(
        "session.history",
        page(10, json!([changed("child", 9), changed("main", 10)])),
    )
    .await;
    h.unkeyed(3, "follow up").await;
    let submit = c.call("session.submit").await;
    assert_eq!(submit["params"]["branchId"], "main");
    c.ok(
        &submit,
        receipt("main", input(&submit, "accepted", 11), "released"),
    );
    loop {
        let frame = h.frame().await;
        if frame["method"] != "session/update" {
            assert_eq!(frame["id"], 3, "{frame}");
            assert_eq!(frame["result"]["messageId"], "accepted");
            break;
        }
        assert_ne!(
            frame["params"]["update"]["sessionUpdate"], "notice",
            "{frame}"
        );
    }
    h.finish().await;
}

#[tokio::test]
async fn recovery_target_settles_a_rejected_write_while_directory_reads_fail() {
    let (mut h, mut c) = open(false).await;
    h.prompt(3, "retry").await;
    c.unseen().await;
    let submit = c.call("session.submit").await;
    c.reject(&submit, "branch_not_default");
    for _ in 0..2 {
        let read = c.call("session.branches").await;
        c.reject(&read, "storage_failed");
    }
    let retry = c.call("session.branches").await;
    h.request(4, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    let failed = h.answer(3).await;
    assert_eq!(
        failed["error"]["data"]["nativeAppError"], "storage_failed",
        "{failed}"
    );
    assert!(h.answer(4).await["result"].is_object());
    c.ok(
        &retry,
        json!({"defaultBranchId":"main","branches":[{"branchId":"main","head":8,"state":"open"}]}),
    );
    c.switched("main").await;
    reload_warning(&mut h).await;
    h.unkeyed(5, "still stale").await;
    let stale = h.frame().await;
    assert_eq!(stale["id"], 5, "{stale}");
    assert_eq!(stale["error"]["data"]["code"], "conversation_changed");
    h.reload(&mut c, "main", 8).await;
    h.prompt(6, "retry").await;
    c.unseen().await;
    let fresh = c.call("session.submit").await;
    assert_eq!(
        fresh["params"]["submissionId"],
        submit["params"]["submissionId"]
    );
    c.ok(
        &fresh,
        receipt("main", input(&fresh, "accepted", 9), "released"),
    );
    assert_eq!(h.answer(6).await["result"]["messageId"], "accepted");
    h.barrier(&mut c, 7).await;
    h.finish().await;
}

async fn cancellation_effects(h: &mut Harness, c: &mut Controls) -> (Vec<Value>, Vec<Value>) {
    let mut stops = Vec::new();
    let mut notices = Vec::new();
    for id in 20..22 {
        h.request(id, "session/list", json!({})).await;
        loop {
            let request = timeout_at(c.deadline, c.native.recv())
                .await
                .unwrap()
                .unwrap();
            if request["method"] == "session.list" {
                c.ok(&request, json!([]));
                break;
            }
            assert_eq!(request["method"], "session.stop", "{request}");
            stops.push(request["params"].clone());
            c.ok(&request, stop_none());
        }
        loop {
            let frame = h.frame().await;
            if frame["id"] == id {
                assert!(frame["result"].is_object(), "{frame}");
                break;
            }
            assert_eq!(frame["method"], "session/update", "{frame}");
            let update = &frame["params"]["update"];
            if update["sessionUpdate"] == "notice" {
                notices.push(update.clone());
            }
        }
    }
    (stops, notices)
}

async fn stops_after_reload_warning(h: &mut Harness, c: &mut Controls) -> Vec<Value> {
    loop {
        let frame = h.frame().await;
        assert_eq!(frame["method"], "session/update", "{frame}");
        let update = &frame["params"]["update"];
        if update["sessionUpdate"] == "notice" {
            check_reload_warning(update);
            break;
        }
    }
    let (stops, notices) = cancellation_effects(h, c).await;
    assert!(notices.is_empty(), "{notices:?}");
    stops
}

async fn interrupted_turn_stop() -> (Harness, Controls, Value) {
    let (mut h, mut c) = open(false).await;
    c.event("main", turn("mine", 9, None));
    h.state("running").await;
    h.cancel().await;
    let old = c.call("session.stop").await;
    assert_eq!(old["params"]["turnId"], "mine");
    let read = reconnect_read(&mut c, "fixture", 9).await;
    c.ok(&read, page(9, json!([])));
    let retry = c.call("session.stop").await;
    assert_eq!(retry["params"], old["params"]);
    (h, c, retry)
}

#[tokio::test]
async fn cancellation_warns_once_if_a_retried_turn_stop_fails() {
    let (mut h, mut c, retry) = interrupted_turn_stop().await;
    c.reject(&retry, "storage_failed");
    let (stops, notices) = cancellation_effects(&mut h, &mut c).await;
    assert!(stops.is_empty(), "{stops:?}");
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0]["severity"], "warning");
    let title = notices[0]["title"].as_str().unwrap().to_lowercase();
    assert!(
        title.contains("cancel") && title.contains("confirm"),
        "{title}"
    );
    h.cancel().await;
    let explicit = c.call("session.stop").await;
    assert_eq!(explicit["params"], retry["params"]);
    c.ok(&explicit, json!({"stopped":true,"sequence":10}));
    h.barrier(&mut c, 4).await;
    h.finish().await;
}

#[tokio::test]
async fn cancellation_retries_the_same_turn_after_a_second_disconnect() {
    let (mut h, mut c, retry) = interrupted_turn_stop().await;
    let read = reconnect_read(&mut c, "fixture", 9).await;
    c.ok(&read, page(9, json!([])));
    let again = c.call("session.stop").await;
    assert_eq!(again["params"], retry["params"]);
    c.ok(&again, json!({"stopped":true,"sequence":10}));
    assert_eq!(cancellation_effects(&mut h, &mut c).await, (vec![], vec![]));
    h.finish().await;
}

#[tokio::test]
async fn cancellation_survives_a_write_failure_before_disconnect() {
    let (mut h, mut c) = open(false).await;
    c.event("main", turn("lost-write", 9, None));
    h.state("running").await;
    let (writing, fail) = dim_acp::lookup_gate::install("fail-stop-write:lost-write".into());
    h.cancel().await;
    timeout_at(c.deadline, writing).await.unwrap().unwrap();
    fail.send(()).unwrap();
    assert_eq!(cancellation_effects(&mut h, &mut c).await, (vec![], vec![]));
    let read = reconnect_read(&mut c, "fixture", 9).await;
    mark_history_end("session");
    c.ok(&read, page(9, json!([])));
    update(&mut h, "session_info_update").await;
    h.history_complete().await;
    let (stops, notices) = cancellation_effects(&mut h, &mut c).await;
    assert!(notices.is_empty());
    assert_eq!(
        stops,
        [json!({"sessionId":"session","branchId":"main","turnId":"lost-write"})]
    );
    h.finish().await;
}

#[tokio::test]
async fn cancellation_warns_once_if_a_released_submission_stop_fails() {
    let (mut h, mut c) = open(false).await;
    let sid = release_before_start(&mut h, &mut c).await;
    h.cancel().await;
    let first = c.stop_submission().await;
    assert_eq!(first["params"]["submissionId"], sid);
    c.reject(&first, "storage_failed");
    let (stops, notices) = cancellation_effects(&mut h, &mut c).await;
    assert!(stops.is_empty());
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0]["severity"], "warning");
    assert!(notices[0]["title"].as_str().unwrap().contains("confirm"));
    h.cancel().await;
    let again = c.stop_submission().await;
    assert_eq!(again["params"], first["params"]);
    c.ok(&again, stop_none());
    h.finish().await;
}

#[tokio::test]
async fn cancellation_during_close_leaves_failure_reporting_to_close() {
    for failed in [false, true] {
        let (mut h, mut c) = open(false).await;
        c.event("main", turn("a", 9, None));
        h.state("running").await;
        h.request(3, "session/close", json!({"sessionId":"session"}))
            .await;
        c.directory("main").await;
        let clients = c.call("session.list").await;
        h.cancel().await;
        let stop = c.call("session.stop").await;
        assert_eq!(stop["params"]["turnId"], "a");
        c.reject(&stop, "storage_failed");
        assert_eq!(cancellation_effects(&mut h, &mut c).await, (vec![], vec![]));
        if failed {
            c.reject(&clients, "busy");
            assert_eq!(update(&mut h, "state_update").await["state"], "running");
            assert_eq!(h.frame().await["error"]["data"]["nativeAppError"], "busy");
        } else {
            c.ok(
                &clients,
                json!([{"sessionId":"session","attachedClients":2}]),
            );
            assert_eq!(c.next_method().await, "session.detach");
            assert_eq!(update(&mut h, "state_update").await["state"], "idle");
            assert_eq!(h.frame().await["result"], json!({}));
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn cancellation_delivers_the_warning_after_the_switch() {
    let (mut h, mut c) = open(false).await;
    c.event("main", turn("a", 9, None));
    h.state("running").await;
    h.cancel().await;
    let stop = c.call("session.stop").await;
    c.event("main", changed("child", 10));
    let snapshot = c.call("session.turn.get").await;
    c.reject(&stop, "storage_failed");
    assert_eq!(cancellation_effects(&mut h, &mut c).await, (vec![], vec![]));
    c.ok(
        &snapshot,
        json!({"branchId":"child","through":0,"turn":null}),
    );
    c.directory("child").await;
    h.state("idle").await;
    reload_warning(&mut h).await;
    let (stops, notices) = cancellation_effects(&mut h, &mut c).await;
    assert!(stops.is_empty());
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0]["severity"], "warning");
    assert!(notices[0]["title"].as_str().unwrap().contains("confirm"));
    h.finish().await;
}

#[tokio::test]
async fn cancellation_only_treats_an_ended_branch_as_proof_the_turn_is_gone() {
    for error in ["branch_ended", "session_closed", "session_not_found"] {
        let (mut h, mut c) = open(false).await;
        c.event("main", turn("a", 9, None));
        h.state("running").await;
        h.cancel().await;
        let stop = c.call("session.stop").await;
        c.reject(&stop, error);
        let (stops, notices) = cancellation_effects(&mut h, &mut c).await;
        assert!(stops.is_empty());
        assert_eq!(
            notices.len(),
            usize::from(error != "branch_ended"),
            "{error}"
        );
        h.finish().await;
    }
}

async fn cancel_while_loading(h: &mut Harness, c: &mut Controls) -> Vec<Value> {
    h.cancel().await;
    let (stops, notices) = cancellation_effects(h, c).await;
    assert!(notices.is_empty(), "{notices:?}");
    stops
}

#[tokio::test]
async fn cancellation_uses_a_start_received_before_the_default_during_catch_up() {
    cancel_after_buffered_start(false).await;
}

#[tokio::test]
async fn cancellation_ignores_a_turn_ended_before_the_default_during_catch_up() {
    cancel_after_buffered_start(true).await;
}

async fn cancel_after_buffered_start(ended: bool) {
    let (mut h, mut c) = open(false).await;
    let read = reconnect_read(&mut c, "fixture", 8).await;
    c.event("child", turn("b", 9, None));
    if ended {
        c.event("child", turn("b", 10, Some("done")));
    }
    c.event("main", changed("child", 9));
    h.barrier(&mut c, 3).await;
    h.cancel().await;
    h.barrier(&mut c, 4).await;
    c.ok(&read, page(8, json!([])));
    let snapshot = c.call("session.turn.get").await;
    assert_eq!(snapshot["params"]["branchId"], "child");
    c.ok(
        &snapshot,
        json!({"branchId":"child","through":9,"turn":{
        "turnId":"b","sequence":9,"ended":false}}),
    );
    c.directory("child").await;
    let stops = stops_after_reload_warning(&mut h, &mut c).await;
    if ended {
        assert!(stops.is_empty(), "{stops:?}");
    } else {
        assert_eq!(
            stops,
            [json!({"sessionId":"session","branchId":"child","turnId":"b"})]
        );
    }
    h.finish().await;
}

#[tokio::test]
async fn cancellation_uses_a_start_received_before_a_live_default_change() {
    let (mut h, mut c) = open(false).await;
    c.event("child", turn("b", 9, None));
    c.event("main", changed("child", 9));
    let snapshot = c.call("session.turn.get").await;
    let mut stops = cancel_while_loading(&mut h, &mut c).await;
    c.ok(
        &snapshot,
        json!({"branchId":"child","through":9,"turn":{
        "turnId":"b","sequence":9,"ended":false}}),
    );
    c.directory("child").await;
    stops.extend(stops_after_reload_warning(&mut h, &mut c).await);
    assert_eq!(
        stops,
        [json!({"sessionId":"session","branchId":"child","turnId":"b"})]
    );
    h.finish().await;
}

#[tokio::test]
async fn cancellation_uses_a_start_received_before_a_default_change_during_replay() {
    let (mut h, mut c) = open(false).await;
    let read = begin(&mut h, &mut c, 3).await;
    c.event("child", turn("b", 9, None));
    c.event("main", changed("child", 9));
    h.barrier(&mut c, 4).await;
    let mut stops = cancel_while_loading(&mut h, &mut c).await;
    c.ok(&read, page(8, json!([])));
    c.directory("child").await;
    assert_eq!(h.answer(3).await["error"]["code"], -32001);
    c.answer(
        "session.turn.get",
        json!({"branchId":"child","through":9,"turn":{
        "turnId":"b","sequence":9,"ended":false}}),
    )
    .await;
    c.directory("child").await;
    stops.extend(stops_after_reload_warning(&mut h, &mut c).await);
    assert_eq!(
        stops,
        [json!({"sessionId":"session","branchId":"child","turnId":"b"})]
    );
    h.finish().await;
}

#[tokio::test]
async fn cancellation_keeps_the_visible_turn_while_the_new_default_is_unknown() {
    let (mut h, mut c) = open(false).await;
    c.event("main", turn("a", 9, None));
    h.state("running").await;
    h.unkeyed(3, "next").await;
    let submit = c.call("session.submit").await;
    c.reject(&submit, "branch_not_default");
    let first = c.call("session.branches").await;
    c.reject(&first, "storage_failed");
    assert_eq!(
        h.answer(3).await["error"]["data"]["nativeAppError"],
        "storage_failed"
    );
    let directory = c.call("session.branches").await;
    let mut stops = cancel_while_loading(&mut h, &mut c).await;
    c.ok(
        &directory,
        json!({"defaultBranchId":"child","branches":[
            {"branchId":"main","head":10,"state":"open"},
            {"branchId":"child","head":8,"state":"open"}
        ]}),
    );
    c.switched("child").await;
    stops.extend(stops_after_reload_warning(&mut h, &mut c).await);
    assert_eq!(
        stops,
        [json!({"sessionId":"session","branchId":"main","turnId":"a"})]
    );
    h.finish().await;
}

#[tokio::test]
async fn cancel_during_switch_only_stops_the_selected_turn() {
    let (mut h, mut c) = open(false).await;
    c.event("main", turn("a", 9, None));
    h.state("running").await;
    c.event("main", changed("child", 10));
    let snapshot = c.call("session.turn.get").await;
    c.event("child", turn("b", 9, None));
    h.barrier(&mut c, 3).await;
    h.cancel().await;
    let stop = c.call("session.stop").await;
    assert_eq!(
        stop["params"],
        json!({"sessionId":"session","branchId":"child","turnId":"b"})
    );
    c.ok(&stop, turn_stopped(10));
    c.event("child", turn("b", 11, Some("cancelled")));
    c.event("main", turn("a", 11, Some("done")));
    assert_eq!(cancellation_effects(&mut h, &mut c).await, (vec![], vec![]));
    c.ok(
        &snapshot,
        json!({"branchId":"child","through":9,
        "turn":{"turnId":"b","sequence":9,"ended":false}}),
    );
    c.directory("child").await;
    h.state("idle").await;
    h.state("running").await;
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    assert!(stops_after_reload_warning(&mut h, &mut c).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn cancellation_keeps_the_visible_turn_while_an_idle_default_loads() {
    for ended in [false, true] {
        cancel_with_idle_default(false, ended).await;
    }
}

#[tokio::test]
async fn cancellation_keeps_the_released_input_while_an_idle_default_loads() {
    for ended in [false, true] {
        cancel_with_idle_default(true, ended).await;
    }
}

async fn cancel_with_idle_default(submission: bool, ended: bool) {
    let (mut h, mut c) = open(false).await;
    if submission {
        release_before_start(&mut h, &mut c).await;
    } else {
        c.event("main", turn("a", 9, None));
        h.state("running").await;
    }
    c.event("main", changed("child", 11));
    let snapshot = c.call("session.turn.get").await;
    h.cancel().await;
    h.cancel().await;
    assert_eq!(cancellation_effects(&mut h, &mut c).await, (vec![], vec![]));
    if ended {
        if submission {
            c.event("main", turn("a", 12, None));
            c.event("main", terminal("one", 13, "consumed"));
        }
        c.event("main", turn("a", 14, Some("done")));
        assert_eq!(cancellation_effects(&mut h, &mut c).await, (vec![], vec![]));
    }
    let snapshot = if ended {
        c.reject(&snapshot, "storage_failed");
        let directory = c.call("session.branches").await;
        assert_eq!(cancellation_effects(&mut h, &mut c).await, (vec![], vec![]));
        c.ok(&directory,json!({"defaultBranchId":"child","branches":[{"branchId":"child","head":0,"state":"open"}]}));
        c.call("session.turn.get").await
    } else {
        snapshot
    };
    c.ok(
        &snapshot,
        json!({"branchId":"child","through":0,"turn":null}),
    );
    c.directory("child").await;
    if !submission {
        h.state("idle").await;
    }
    reload_warning(&mut h).await;
    let (stops, notices) = cancellation_effects(&mut h, &mut c).await;
    assert!(stops.is_empty(), "{stops:?}");
    if ended {
        assert!(notices.is_empty(), "{notices:?}");
    } else {
        check_cancellation_warning(&notices);
    }
    h.finish().await;
}

#[tokio::test]
async fn cancel_during_switch_warns_once_when_the_idle_default_fails_to_load() {
    let (mut h, mut c) = open(false).await;
    c.event("main", turn("a", 9, None));
    h.state("running").await;
    c.event("main", changed("child", 10));
    let snapshot = c.call("session.turn.get").await;
    h.cancel().await;
    h.cancel().await;
    assert_eq!(cancellation_effects(&mut h, &mut c).await, (vec![], vec![]));
    c.reject(&snapshot, "storage_failed");
    let retry = c.call("session.branches").await;
    let (stops, notices) = cancellation_effects(&mut h, &mut c).await;
    assert!(stops.is_empty());
    check_cancellation_warning(&notices);
    c.ok(&retry,json!({"defaultBranchId":"child","branches":[{"branchId":"child","head":8,"state":"open"}]}));
    c.switched("child").await;
    assert!(stops_after_reload_warning(&mut h, &mut c).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn cancellation_keeps_a_newer_selection_when_an_older_directory_arrives() {
    let (mut h, mut c) = open(false).await;
    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    c.answer("session.attach", json!({"sequence":8})).await;
    let directory = c.call("session.branches").await;
    c.event("child", turn("b", 9, None));
    c.event("main", changed("child", 9));
    h.barrier(&mut c, 3).await;
    c.ok(
        &directory,
        json!({"defaultBranchId":"main","branches":[
            {"branchId":"main","head":8,"state":"open"},
            {"branchId":"child","head":8,"state":"open"}
        ]}),
    );
    let read = c.call("session.history").await;
    h.cancel().await;
    h.barrier(&mut c, 4).await;
    c.ok(&read, page(8, json!([])));
    c.answer(
        "session.turn.get",
        json!({"branchId":"child","through":9,
        "turn":{"turnId":"b","sequence":9,"ended":false}}),
    )
    .await;
    c.directory("child").await;
    assert_eq!(
        stops_after_reload_warning(&mut h, &mut c).await,
        [json!({"sessionId":"session","branchId":"child","turnId":"b"})]
    );
    h.finish().await;
}

fn check_cancellation_warning(notices: &[Value]) {
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0]["severity"], "warning");
    assert!(notices[0]["title"].as_str().unwrap().contains("confirm"));
}

#[tokio::test]
async fn named_cancel_reports_failed_switch_only_for_an_unfinished_turn() {
    for ended in [false, true] {
        let (mut h, mut c) = open(false).await;
        c.event("main", turn("a", 9, None));
        h.state("running").await;
        h.cancel().await;
        let stop = c.call("session.stop").await;
        c.event("main", changed("child", 10));
        let snapshot = c.call("session.turn.get").await;
        c.reject(&stop, "storage_failed");
        assert_eq!(cancellation_effects(&mut h, &mut c).await, (vec![], vec![]));
        if ended {
            c.event("main", turn("a", 11, Some("done")));
            assert_eq!(cancellation_effects(&mut h, &mut c).await, (vec![], vec![]));
        }
        c.reject(&snapshot, "storage_failed");
        let first = c.call("session.branches").await;
        c.reject(&first, "service_reloading");
        let retry = c.call("session.branches").await;
        let (stops, notices) = cancellation_effects(&mut h, &mut c).await;
        assert!(stops.is_empty());
        if ended {
            assert!(notices.is_empty());
        } else {
            check_cancellation_warning(&notices);
        }
        c.ok(&retry, json!({"defaultBranchId":"child","branches":[{"branchId":"child","head":8,"state":"open"}]}));
        c.switched("child").await;
        assert!(stops_after_reload_warning(&mut h, &mut c).await.is_empty());
        h.finish().await;
    }
}

#[tokio::test]
async fn named_cancel_warns_once_during_recovery_and_retries_the_original_stop() {
    for submission in [false, true] {
        let (mut h, mut c) = open(false).await;
        if submission {
            release_before_start(&mut h, &mut c).await;
        } else {
            c.event("main", turn("a", 9, None));
            h.state("running").await;
        }
        h.cancel().await;
        let stop = c.call("session.stop").await;
        let end = if submission { 10 } else { 9 };
        let read = reconnect_read(&mut c, "fixture", end).await;
        c.reject(&read, "service_reloading");
        let retry = c.call("session.history").await;
        c.reject(&retry, "storage_failed");
        let retry = c.call("session.history").await;
        let (stops, notices) = cancellation_effects(&mut h, &mut c).await;
        assert!(stops.is_empty());
        check_cancellation_warning(&notices);
        c.ok(&retry, page(end, json!([])));
        let again = c.call("session.stop").await;
        assert_eq!(again["params"], stop["params"]);
        c.reject(&again, "storage_failed");
        assert_eq!(cancellation_effects(&mut h, &mut c).await, (vec![], vec![]));
        h.finish().await;
    }
}

#[tokio::test]
async fn named_cancel_retries_if_disconnected_while_handling_an_error() {
    let id = "stop-error-disconnect";
    for submission in [false, true] {
        let (mut h, mut c) = open_session(false, id).await;
        if submission {
            h.request(
                3,
                "session/prompt",
                json!({"sessionId":id,"prompt":[{"type":"text","text":"first"}]}),
            )
            .await;
            let submit = c.call("session.submit").await;
            c.ok(
                &submit,
                receipt("main", input(&submit, "one", 9), "released"),
            );
            assert_eq!(h.answer(3).await["result"]["messageId"], "one");
        } else {
            c.frames.send(json!({"jsonrpc":"2.0","method":"session.event","params":{"sessionId":id,"branchId":"main","event":turn("a",9,None)}})).unwrap();
            h.state("running").await;
        }
        send(
            &mut h.writer,
            json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":id}}),
        )
        .await;
        let stop = c.call("session.stop").await;
        let (paused, resume) = dim_acp::lookup_gate::install(format!("stop-error:{id}"));
        c.reject(&stop, "storage_failed");
        timeout_at(c.deadline, paused).await.unwrap().unwrap();
        c.frames.send(json!("fixture")).unwrap();
        resume.send(()).unwrap();
        assert_eq!(c.next_method().await, "reconnected");
        mark_history_end(id);
        c.attach("main").await;
        update(&mut h, "session_info_update").await;
        h.history_complete().await;
        let (stops, notices) = cancellation_effects(&mut h, &mut c).await;
        assert!(notices.is_empty(), "{notices:?}");
        assert_eq!(stops, [stop["params"].clone()]);
        h.finish().await;
    }
}

#[tokio::test]
async fn named_cancel_includes_released_input_if_the_old_turn_is_unverified() {
    for offline in [false, true] {
        let (mut h, mut c) = open(false).await;
        c.event("main", turn("x", 9, None));
        h.state("running").await;
        h.unkeyed(3, "queued").await;
        let queued = c.queued("p", 10).await;
        let sid = queued["data"]["submission_id"].clone();
        h.barrier(&mut c, 4).await;
        if offline {
            c.frames.send(json!("fixture")).unwrap();
            assert_eq!(c.next_method().await, "reconnected");
            c.answer("session.attach", json!({"sequence":15})).await;
            c.answer("session.branches",json!({"defaultBranchId":"child","branches":[{"branchId":"child","head":8,"state":"open"},{"branchId":"main","head":15,"state":"open"}]})).await;
            c.switched("child").await;
            let lookup = c.call("session.input_lookup").await;
            assert_eq!(lookup["params"]["submissionId"], sid);
            c.ok(&lookup, accepted("main", queued, "released"));
            assert_eq!(h.answer(3).await["result"]["messageId"], "p");
        } else {
            c.event("main", terminal("p", 11, "applied"));
            assert_eq!(h.answer(3).await["result"]["messageId"], "p");
            c.event("main", changed("child", 15));
            c.switched("child").await;
            h.view_notice().await;
        }
        c.event("main", changed("main", 16));
        let read = c.call("session.turn.get").await;
        assert_eq!(read["params"]["branchId"], "main");
        let mut stops = cancel_while_loading(&mut h, &mut c).await;
        stops.sort_by_key(|s| s.get("submissionId").is_some());
        let mut expected = vec![json!({"sessionId":"session","branchId":"main","turnId":"x"})];
        if offline {
            expected.push(json!({"sessionId":"session","submissionId":sid}));
        }
        assert_eq!(stops, expected);
        let active = if offline { "y" } else { "x" };
        c.ok(&read, json!({"branchId":"main","through":16,"turn":{"turnId":active,"sequence":if offline {13} else {9},"ended":false}}));
        let events = if offline {
            json!([terminal("p", 14, "consumed")])
        } else {
            json!([])
        };
        c.answer("session.history", page(16, events)).await;
        c.directory("main").await;
        h.state("running").await;
        assert_eq!(cancellation_effects(&mut h, &mut c).await, (vec![], vec![]));
        h.finish().await;
    }
}

#[tokio::test]
async fn replay_and_cancel_show_a_released_prompt_once_per_replay() {
    for in_history in [true, false] {
        let (mut h, mut c) = open(false).await;
        let start = turn("one", 9, None);
        c.event("main", start.clone());
        h.state("running").await;
        h.unkeyed(3, "hello").await;
        let msg = c.queued("held", 10).await;
        h.barrier(&mut c, 4).await;
        let read = begin(&mut h, &mut c, 5).await;
        h.cancel().await;
        let withdraw = c.stop_submission().await;
        c.ok(&withdraw, stop_none());
        c.answer(
            "session.input_lookup",
            accepted("main", msg.clone(), "released"),
        )
        .await;
        let stop = c.call("session.stop").await;
        assert_eq!(stop["params"]["turnId"], "one");
        c.ok(&stop, stop_none());
        let applied = terminal("held", 11, "applied");
        let full = page(11, json!([start, msg, applied]));
        c.ok(
            &read,
            if in_history {
                full.clone()
            } else {
                page(10, json!([start, msg]))
            },
        );
        c.directory("main").await;
        let mut replayed = false;
        let mut accepted = false;
        let mut shown = Vec::new();
        loop {
            let frame = h.frame().await;
            let update = &frame["params"]["update"];
            match update["sessionUpdate"].as_str() {
                Some("user_message") => {
                    assert_eq!(update["messageId"], "held");
                    assert_eq!(update["content"][0]["text"], "hello");
                    shown.push(replayed);
                }
                Some("replay_complete") => replayed = true,
                _ if frame["id"] == 3 => {
                    assert_eq!(frame["result"]["messageId"], "held");
                    accepted = true;
                }
                _ if frame["id"] == 5 => {
                    assert!(frame["result"].is_object(), "{frame}");
                    assert!(replayed);
                    c.event("main", applied.clone());
                    h.request(6, "session/list", json!({})).await;
                    c.answer("session.list", json!([])).await;
                }
                _ if frame["id"] == 6 => break,
                _ => {}
            }
        }
        assert!(accepted);
        assert_eq!(shown, [!in_history]);
        let again = begin(&mut h, &mut c, 7).await;
        c.ok(&again, full);
        c.directory("main").await;
        assert_eq!(update(&mut h, "user_message").await["messageId"], "held");
        update(&mut h, "replay_complete").await;
        assert!(h.answer(7).await["result"].is_object());
        h.finish().await;
    }
}

#[tokio::test]
async fn turn_metadata_during_failed_resume_preserves_the_live_image_read() {
    for cancel in [false, true] {
        let (mut h, mut c) = start_with(Daemon::Script, true, 64 * 1024, String::new()).await;
        h.initialize(
            1,
            json!({"protocolVersion":2,"info":{"name":"client","version":"1"},
            "capabilities":{"_meta":{"ai.lody/fork_at_turn":{"version":1}}}}),
        )
        .await;
        let first = begin(&mut h, &mut c, 2).await;
        c.ok(&first, page(0, json!([])));
        c.directory("main").await;
        h.answer(2).await;
        c.event("main", image("photo", 1));
        c.event("main", terminal("photo", 2, "applied"));
        assert_eq!(
            update(&mut h, "user_message").await["content"][0]["text"],
            "[Loading image…]"
        );
        let read = c.call("attachment.read").await;
        h.request(
            3,
            "session/resume",
            json!({"sessionId":"session","cwd":"/tmp"}),
        )
        .await;
        let attach = c.call("session.attach").await;
        c.event("main", turn("t", 3, None));
        c.event("main", terminal("photo", 4, "consumed"));
        h.barrier(&mut c, 4).await;
        if cancel {
            h.cancel_request(3).await;
        } else {
            c.reject(&attach, "fixture_error");
        }
        assert!(h.answer(3).await["error"].is_object());
        h.state("running").await;
        let meta = update(&mut h, "user_message").await;
        assert_eq!(meta["messageId"], "photo");
        assert_eq!(meta["_meta"]["ai.lody/turn_id"], "t");
        assert!(meta.get("content").is_none());
        c.ok(&read, json!({"data":"YWJj","eof":false}));
        c.answer("attachment.read", json!({"data":"","eof":true}))
            .await;
        let loaded = update(&mut h, "user_message").await;
        assert_eq!(loaded["messageId"], "photo");
        assert_eq!(loaded["content"][0]["data"], "YWJj");
        h.finish().await;
    }
}

#[tokio::test]
async fn aborted_replay_delivers_one_compaction_outcome() {
    for cancel in [false, true] {
        let (mut h, mut c) = open(false).await;
        c.event("main", compacting(10));
        let start = update(&mut h, "compaction_update").await;
        h.state("running").await;
        let first = begin(&mut h, &mut c, 3).await;
        let completed = compacted(11, 10, "completed");
        c.event("main", completed.clone());
        c.ok(&first, page(11, json!([compacting(10), completed])));
        let verify = c.call("session.branches").await;
        assert_eq!(update(&mut h, "compaction_update").await, start);
        let end = update(&mut h, "compaction_update").await;
        assert_eq!(end["compactionId"], start["compactionId"]);
        assert_eq!(end["status"], "completed");
        if cancel {
            h.cancel_request(3).await;
        } else {
            c.reject(&verify, "fixture_error");
        }
        let reply = h.frame().await;
        assert_eq!(reply["id"], 3);
        assert_eq!(reply["error"]["code"], if cancel { -32800 } else { -32001 });
        assert_eq!(update(&mut h, "state_update").await["state"], "idle");
        h.request(4, "session/list", json!({})).await;
        c.answer("session.list", json!([])).await;
        assert_eq!(h.frame().await["id"], 4);
        h.finish().await;
    }
}

#[tokio::test]
async fn aborted_replay_compares_commands_after_the_branch_switch() {
    let (mut h, mut c, cwd, models) = open_quota_session().await;
    h.request(
        3,
        "session/resume",
        json!({"sessionId":"session","cwd":cwd,"replayFrom":{"type":"start"}}),
    )
    .await;
    let attach = c.call("session.attach").await;
    c.event("main", changed("child", 9));
    c.event("main", configured_event(10, "plain", "beta"));
    c.reject(&attach, "fixture_error");
    let response = h.frame().await;
    assert_eq!(response["id"], 3);
    assert!(response["error"].is_object(), "{response}");
    let child = json!({"branchId":"child","through":3,"configuration":{"model":{"providerId":"quota","modelId":"alpha"}}});
    c.answer("session.model.get", child.clone()).await;
    c.answer("session.permission.get", policy("workspace-write"))
        .await;
    c.answer("provider.models.query", models).await;
    c.answer("account.providers", json!([{"providerId":"quota"}]))
        .await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"child","through":3,"turn":null}),
    )
    .await;
    c.answer("session.history", page(3, json!([]))).await;
    c.answer("session.model.get", child).await;
    c.answer("session.permission.get", policy("workspace-write"))
        .await;
    c.directory("child").await;
    loop {
        let frame = h.frame().await;
        let u = &frame["params"]["update"];
        assert_ne!(u["sessionUpdate"], "available_commands_update", "{u}");
        if u["sessionUpdate"] == "notice" {
            check_reload_warning(u);
            break;
        }
    }
    c.event("child", configured_event(4, "plain", "beta"));
    update(&mut h, "config_option_update").await;
    let changed = update(&mut h, "available_commands_update").await;
    assert!(!command_names(&changed).contains(&"usage"));
    h.finish().await;
}

#[tokio::test]
async fn partial_replay_restores_known_compactions() {
    for cancel in [false, true] {
        for status in ["completed", "failed", "cancelled", "in_progress"] {
            let (mut h, mut c) = open(false).await;
            c.event("main", compacting(9));
            let start = update(&mut h, "compaction_update").await;
            h.state("running").await;
            let expected = if status == "in_progress" {
                start.clone()
            } else {
                c.event("main", compacted(10, 9, status));
                let end = update(&mut h, "compaction_update").await;
                assert_eq!(end["status"], status);
                h.state("idle").await;
                end
            };
            let first = begin(&mut h, &mut c, 3).await;
            let events = if status == "in_progress" {
                json!([message("early", 1), terminal("early", 2, "applied")])
            } else {
                json!([compacting(9)])
            };
            c.ok(
                &first,
                json!({"through":10,"nextAfter":9,"done":false,"events":events}),
            );
            if status == "in_progress" {
                update(&mut h, "user_message").await;
            } else {
                assert_eq!(update(&mut h, "compaction_update").await, start);
            }
            let tail = c.call("session.history").await;
            if cancel {
                h.cancel_request(3).await;
            } else {
                c.reject(&tail, "fixture_error");
            }
            assert!(h.answer(3).await["error"].is_object());
            h.request(4, "session/list", json!({})).await;
            c.answer("session.list", json!([])).await;
            assert_eq!(update(&mut h, "compaction_update").await, expected);
            assert_eq!(h.frame().await["id"], 4);
            h.finish().await;
        }
    }
}

#[tokio::test]
async fn failed_replay_keeps_the_compaction_error_for_a_cancelled_retry() {
    let (mut h, mut c) = open(true).await;
    let first = begin(&mut h, &mut c, 3).await;
    c.ok(
        &first,
        page(10, json!([compacting(9), compacted(10, 9, "failed")])),
    );
    let verify = c.call("session.branches").await;
    let start = update(&mut h, "compaction_update").await;
    let failed = update(&mut h, "compaction_update").await;
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["error"], "compaction failed");
    c.reject(&verify, "fixture_error");
    assert!(h.answer(3).await["error"].is_object());
    let retry = begin(&mut h, &mut c, 4).await;
    c.ok(
        &retry,
        json!({"through":10,"nextAfter":9,"done":false,"events":[compacting(9)]}),
    );
    assert_eq!(update(&mut h, "compaction_update").await, start);
    c.call("session.history").await;
    h.cancel_request(4).await;
    assert!(h.answer(4).await["error"].is_object());
    h.request(5, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    assert_eq!(update(&mut h, "compaction_update").await, failed);
    assert_eq!(h.frame().await["id"], 5);
    h.finish().await;
}

#[path = "resume/steering.rs"]
mod steering;

#[tokio::test]
async fn additional_directories_are_committed_once_after_admission_and_never_replayed() {
    let set = "session.additional_directories.set";
    for v2 in [false, true] {
        for cancel_before_write in [true, false] {
            let (mut h, mut c) = start_with(Daemon::Directories, v2, 65536, String::new()).await;
            let init = if v2 {
                json!({"protocolVersion":2,"info":{"name":"test","version":"1"}})
            } else {
                json!({"protocolVersion":1,"clientCapabilities":{}})
            };
            assert!(h.initialize(1, init).await["result"].is_object());
            let dir = tempfile::tempdir().unwrap();
            let mut args = json!({"sessionId":"session","cwd":"/tmp","mcpServers":[],
                "additionalDirectories":[dir.path()]});
            h.request(2, "session/resume", args.clone()).await;
            let attach = c.call("session.attach").await;
            args["additionalDirectories"] = json!([]);
            h.request(3, "session/resume", args).await;
            let busy = h.frame().await;
            assert_eq!(busy["id"], 3, "{busy}");
            assert_eq!(busy["error"]["code"], -32001, "{busy}");
            c.ok(&attach, json!({"sequence":8}));
            if cancel_before_write {
                let (pending, answer) = if v2 {
                    (
                        c.call("session.branches").await,
                        json!({"defaultBranchId":"main","branches":[{"branchId":"main","head":8,"state":"open"}]}),
                    )
                } else {
                    c.directory("main").await;
                    c.answer("session.history", page(8, json!([]))).await;
                    (
                        c.call("session.turn.get").await,
                        json!({"branchId":"main","through":8,"turn":null}),
                    )
                };
                h.cancel_request(2).await;
                assert_eq!(h.frame().await["error"]["code"], -32800);
                c.ok(&pending, answer);
                assert_eq!(c.next_method().await, "session.detach");
                assert!(c.native.try_recv().is_err());
                h.finish().await;
                continue;
            }
            c.directory("main").await;
            let idle = json!({"branchId":"main","through":8,"turn":null});
            if !v2 {
                c.answer("session.history", page(8, json!([]))).await;
                c.answer("session.turn.get", idle.clone()).await;
            }
            let write = c.call(set).await;
            assert_eq!(
                write["params"],
                json!({"sessionId":"session","directories":[dir.path()]})
            );
            c.ok(&write, json!({}));
            if v2 {
                c.answer("session.turn.get", idle.clone()).await;
                c.answer("session.history", page(8, json!([]))).await;
                c.directory("main").await;
            }
            assert!(h.reply(2).await["result"].is_object());
            let changed = tempfile::tempdir().unwrap();
            let replacement = json!({"sessionId":"session","cwd":"/tmp","mcpServers":[],
                "additionalDirectories":[changed.path()],
                "systemPrompt":{"mode":"append","content":[{"type":"text","text":"Updated"}]}});
            h.request(
                4,
                if v2 { "session/resume" } else { "session/load" },
                replacement,
            )
            .await;
            c.answer("session.attach", json!({"sequence":8})).await;
            if !v2 {
                c.directory("main").await;
            }
            c.answer(
                "session.host_config.get",
                json!({"version":0,"appendSystemPrompt":"old"}),
            )
            .await;
            if v2 {
                c.directory("main").await;
            } else {
                c.answer("session.history", page(8, json!([]))).await;
                c.answer("session.turn.get", idle).await;
            }
            let write = c.call(set).await;
            assert_eq!(
                write["params"],
                json!({"sessionId":"session","directories":[changed.path()]})
            );
            c.ok(&write, json!({}));
            let later = c.call("session.host_config.update").await;
            c.reject(&later, "host_config_failed");
            let failure = h.reply(4).await;
            assert_eq!(
                failure["error"]["data"]["nativeAppError"], "host_config_failed",
                "{failure}"
            );
            for instance in ["fixture", "replacement"] {
                c.frames.send(json!(instance)).unwrap();
                assert_eq!(c.next_method().await, "reconnected");
                c.answer("session.attach", json!({"sequence":8})).await;
                c.directory("main").await;
                c.answer("session.history", page(8, json!([]))).await;
                if !v2 {
                    c.answer(
                        "session.turn.get",
                        json!({"branchId":"main","through":8,"turn":null}),
                    )
                    .await;
                }
                loop {
                    h.request(5, "session/list", json!({})).await;
                    tokio::select! {
                        result = h.reply(5) => {
                            assert_eq!(result["error"]["data"]["code"], "daemon_unavailable", "{result}");
                        }
                        call = c.call("session.list") => {
                            c.ok(&call, json!([]));
                            assert!(h.reply(5).await["result"].is_object());
                            break;
                        }
                    }
                }
            }
            h.finish().await;
        }
    }
}

#[cfg(feature = "testing")]
#[tokio::test]
async fn additional_directories_never_cross_connections_after_fork_admission() {
    for v2 in [false, true] {
        let (mut h, mut c) = start_with(Daemon::Directories, v2, 65536, String::new()).await;
        let init = if v2 {
            json!({"protocolVersion":2,"info":{"name":"test","version":"1"}})
        } else {
            json!({"protocolVersion":1,"clientCapabilities":{}})
        };
        assert!(h.initialize(1, init).await["result"].is_object());
        let cwd = h._home.path().canonicalize().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (paused, release) = dim_acp::lookup_gate::install("cut:dirs-source".into());
        h.request(
            2,
            "session/fork",
            json!({"sessionId":"dirs-source","cwd":cwd,
          "mcpServers":[],"additionalDirectories":[dir.path()]}),
        )
        .await;
        c.answer(
            "session.list",
            json!([{"sessionId":"dirs-source","cwd":cwd}]),
        )
        .await;
        c.answer(
            "session.turn.get",
            json!({"branchId":"main","through":8,"turn":null}),
        )
        .await;
        timeout_at(c.deadline, paused).await.unwrap().unwrap();
        c.frames.send(json!("replacement")).unwrap();
        assert_eq!(c.next_method().await, "reconnected");
        release.send(()).unwrap();
        let frame = tokio::select! {
            reply = h.reply(2)=>reply,
            call = c.call("session.fork")=>panic!("fork forwarded after disconnect: {call}"),
        };
        assert_eq!(
            frame["error"]["data"]["code"], "daemon_unavailable",
            "{frame}"
        );
        h.finish().await;
        assert!(c.native.try_recv().is_err());
    }
}

#[tokio::test]
async fn fork_sends_only_a_changed_and_negotiated_directory_and_never_retries() {
    for v2 in [false, true] {
        for supported in [false, true] {
            let missing = if supported { "" } else { "session.fork.cwd" };
            let (mut h, mut c) =
                start_with(Daemon::SystemPrompt(missing), v2, 65536, String::new()).await;
            let args = if v2 {
                json!({"protocolVersion":2,"info":{"name":"test","version":"1"}})
            } else {
                json!({"protocolVersion":1,"clientCapabilities":{}})
            };
            assert!(h.initialize(1, args).await.get("result").is_some());
            let source = h._home.path().canonicalize().unwrap();
            let target = source.join("destination");
            std::fs::create_dir(&target).unwrap();
            let alias = source.join("link");
            std::os::unix::fs::symlink(&target, &alias).unwrap();
            h.request(
                2,
                "session/fork",
                json!({"sessionId":"source","cwd":".","mcpServers":[]}),
            )
            .await;
            assert_eq!(h.answer(2).await["error"]["code"], -32602);
            for (id, path, changed) in [(3, alias, true), (4, target.join(".."), false)] {
                h.request(
                    id,
                    "session/fork",
                    json!({"sessionId":"source","cwd":path,"mcpServers":[]}),
                )
                .await;
                c.answer(
                    "session.list",
                    json!([{"sessionId":"other","cwd":target},{"sessionId":"source","cwd":source}]),
                )
                .await;
                if supported || !changed {
                    c.answer(
                        "session.turn.get",
                        json!({"branchId":"main","through":8,"turn":null}),
                    )
                    .await;
                    let fork = c.call("session.fork").await;
                    let mut expected = json!({"sessionId":"source","at":8});
                    if changed {
                        expected["cwd"] = json!(target);
                    }
                    assert_eq!(fork["params"], expected);
                    c.reject(&fork, "destination_refused");
                    assert!(h.answer(id).await.get("error").is_some());
                } else {
                    assert_eq!(h.answer(id).await["error"]["code"], -32602);
                }
                assert!(c.native.try_recv().is_err());
            }
            h.finish().await;
        }
    }
}
