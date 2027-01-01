use super::*;

const READ: &str = "_lody/session/history/read";
const STATIC: &str = "session.history.static";

async fn handshake(v2: bool, daemon: Daemon, meta: Value) -> (Harness, Controls, Value) {
    let (mut h, c) = start_with(daemon, v2, 65536, String::new()).await;
    let params = if v2 {
        json!({"protocolVersion":2,"info":{"name":"client","version":"1"},"capabilities":{"_meta":meta}})
    } else {
        json!({"protocolVersion":1,"clientCapabilities":{"_meta":meta}})
    };
    let reply = h.initialize(1, params).await;
    let result = &reply["result"];
    assert!(result.is_object(), "{reply}");
    let history = if v2 {
        &result["capabilities"]["_meta"]["ai.lody/session_history"]
    } else {
        &result["agentCapabilities"]["_meta"]["lody"]["sessionHistory"]
    };
    (h, c, history.clone())
}

async fn client(v2: bool) -> (Harness, Controls) {
    history_client(v2, Daemon::Script).await
}

async fn history_client(v2: bool, daemon: Daemon) -> (Harness, Controls) {
    let meta = if v2 {
        json!({"ai.lody/session_history":{"version":1}})
    } else {
        json!({"lody":{"sessionHistory":{"version":1}}})
    };
    let (h, c, history) = handshake(v2, daemon, meta).await;
    assert_eq!(history, json!({"version":1}));
    (h, c)
}

fn first(through: u64, events: Value) -> Value {
    let mut result = page(through, events);
    result["cwd"] = json!(std::env::temp_dir());
    result["defaultBranchId"] = json!("main");
    result["chain"] = json!([{"branchId":"main","through":through}]);
    result["branchId"] = json!("main");
    result
}

async fn read(h: &mut Harness, c: &mut Controls, id: u64, first: Value) {
    h.request(id, READ, json!({"sessionId":"session"})).await;
    let call = c.call(STATIC).await;
    assert_eq!(
        call["params"],
        json!({"sessionId":"session","display":true})
    );
    c.ok(&call, first);
}

async fn complete(h: &mut Harness, id: u64) -> Vec<Value> {
    let mut updates = Vec::new();
    loop {
        let frame = h.frame().await;
        if frame["id"] == id {
            assert_eq!(frame["result"], json!({}), "{frame}");
            return updates;
        }
        assert_eq!(frame["method"], "session/update", "{frame}");
        assert_eq!(frame["params"]["sessionId"], "session");
        updates.push(frame["params"]["update"].clone());
    }
}

#[tokio::test]
async fn only_negotiated_whole_reads_accept_a_bare_session() {
    for v2 in [false, true] {
        for version in [
            json!(2),
            json!("1"),
            json!(0),
            json!(3),
            Value::Null,
            json!({}),
        ] {
            let meta = json!({"lody":{"sessionHistory":{"version":version}}});
            let (mut h, _c, history) = handshake(v2, Daemon::Script, meta).await;
            assert_eq!(
                history,
                if !v2 && version == 2 {
                    json!({"version":2})
                } else {
                    Value::Null
                }
            );
            h.request(2, READ, json!({"sessionId":"session"})).await;
            assert_eq!(
                h.frame().await["error"]["code"],
                if v2 { -32601 } else { -32602 }
            );
            h.finish().await;
        }
        let (mut h, mut c) = client(v2).await;
        for bad in [
            json!({}),
            json!({"sessionId":" "}),
            json!({"sessionId":"session","version":1}),
            json!({"sessionId":"session","limit":5}),
            json!({"sessionId":"session","branchId":"main"}),
        ] {
            h.request(2, READ, bad).await;
            assert_eq!(h.frame().await["error"]["code"], -32602);
        }
        read(&mut h, &mut c, 3, first(0, json!([]))).await;
        assert!(complete(&mut h, 3).await.is_empty());
        h.finish().await;
    }
    let meta = json!({"lody":{"sessionHistory":{"version":1}},"ai.lody/session_history":null});
    let (h, _c, history) = handshake(true, Daemon::Script, meta).await;
    assert!(history.is_null());
    h.finish().await;
    let (h, _c, history) = handshake(
        true,
        Daemon::Subagents(false),
        json!({"ai.lody/session_history":{"version":1}}),
    )
    .await;
    assert!(history.is_null());
    h.finish().await;
}

#[tokio::test]
async fn an_interrupted_or_inconsistent_page_never_finishes_the_read() {
    for v2 in [false, true] {
        let (mut h, mut c) = client(v2).await;
        for (i, bad) in [
            json!({"branchId":"main","through":4,"nextAfter":4,"done":true}),
            json!({"branchId":"main","through":3,"nextAfter":2,"done":true}),
            json!({"branchId":"main","through":3,"nextAfter":1,"done":false}),
            json!({"branchId":"main","through":3,"nextAfter":3,"done":false}),
            json!({"branchId":"other","through":3,"nextAfter":3,"done":true}),
            json!("session_closed"),
            json!("cancel"),
            json!("disconnect"),
        ]
        .into_iter()
        .enumerate()
        {
            let id = 10 + i as u64;
            let mut start = first(3, json!([delta(1, "text", "one")]));
            start["nextAfter"] = json!(1);
            start["done"] = json!(false);
            read(&mut h, &mut c, id, start).await;
            if !v2 {
                update(&mut h, "agent_message_chunk").await;
            }
            let next = c.call(STATIC).await;
            assert_eq!(
                next["params"],
                json!({"sessionId":"session","branchId":"main","after":1,"through":3,"display":true})
            );
            match bad.as_str() {
                Some("cancel") => h.cancel_request(id).await,
                Some("disconnect") => c.frames.send(json!(1)).unwrap(),
                Some(code) => c.reject(&next, code),
                None => {
                    let mut page = bad.clone();
                    page["events"] = json!([]);
                    c.ok(&next, page);
                }
            }
            let reply = h.frame().await;
            assert_eq!(reply["id"], id, "{reply}");
            assert!(reply["error"].is_object(), "{reply}");
            if bad == "session_closed" {
                assert_eq!(reply["error"]["code"], -32002);
            }
            if bad == "cancel" {
                assert_eq!(reply["error"]["code"], -32800);
                let mut late = page(3, json!([delta(3, "text", "late")]));
                late["branchId"] = json!("main");
                c.ok(&next, late);
            }
            if bad == "disconnect" {
                assert_eq!(c.next_method().await, "reconnected");
            }
        }
        h.finish().await;
    }
}

fn photos(ids: &[&str]) -> Value {
    let mut events = Vec::new();
    for id in ids {
        let seq = events.len() as u64 + 1;
        events.extend([image(id, seq), terminal(id, seq + 1, "consumed")]);
    }
    first(events.len() as u64, json!(events))
}

#[tokio::test]
async fn only_permanently_missing_images_get_placeholders() {
    for v2 in [false, true] {
        let (mut h, mut c) = client(v2).await;
        for (i, reason) in [
            "storage_failed",
            "node_unavailable",
            "session_closed",
            "removed",
        ]
        .into_iter()
        .enumerate()
        {
            let id = 2 + i as u64;
            read(&mut h, &mut c, id, photos(&["photo"])).await;
            let image = c.call("attachment.read").await;
            c.reject(
                &image,
                if reason == "removed" {
                    "session_closed"
                } else {
                    reason
                },
            );
            if matches!(reason, "session_closed" | "removed") {
                let probe = c.call(STATIC).await;
                assert_eq!(probe["params"]["through"], 0);
                if reason == "removed" {
                    c.ok(&probe, first(0, json!([])));
                    let updates = complete(&mut h, id).await;
                    assert_eq!(updates.len(), 1);
                    assert!(updates[0].to_string().contains("Image omitted"));
                    continue;
                }
                c.reject(&probe, "session_closed");
            }
            assert!(h.frame().await["error"].is_object());
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn slow_readers_receive_large_images_before_success() {
    let data = "AAAA".repeat(1_700_000);
    for v2 in [false, true] {
        let (mut h, mut c) = client(v2).await;
        read(&mut h, &mut c, 2, photos(&["first", "second", "third"])).await;
        for file in ["first", "second", "third"] {
            let call = c.call("attachment.read").await;
            assert_eq!(call["params"]["fileId"], file);
            c.ok(&call, json!({"data":data,"eof":false}));
            c.answer("attachment.read", json!({"data":"","eof":true}))
                .await;
            if file != "first" {
                let frame = h.frame().await;
                let content = &frame["params"]["update"]["content"];
                let block = if v2 { &content[0] } else { content };
                assert!(block["data"] == data);
            }
        }
        assert_eq!(complete(&mut h, 2).await.len(), 1);
        h.finish().await;
    }
}

#[tokio::test]
async fn cancelling_a_blocked_read_stops_images_before_the_next_read() {
    let data = "AAAA".repeat(1_700_000);
    for v2 in [false, true] {
        let (mut h, mut c) = client(v2).await;
        read(&mut h, &mut c, 2, photos(&["first", "blocked", "never"])).await;
        for file in ["first", "blocked"] {
            let call = c.call("attachment.read").await;
            assert_eq!(call["params"]["fileId"], file);
            c.ok(&call, json!({"data":data,"eof":false}));
            c.answer("attachment.read", json!({"data":"","eof":true}))
                .await;
        }
        h.cancel_request(2).await;
        h.request(4, READ, json!({"sessionId":"other"})).await;
        let other = c.call(STATIC).await;
        assert_eq!(other["params"]["sessionId"], "other");
        let frame = h.frame().await;
        assert_eq!(frame["method"], "session/update");
        let reply = h.frame().await;
        assert_eq!(reply["id"], 2);
        assert_eq!(reply["error"]["code"], -32800);
        h.request(3, READ, json!({"sessionId":"session"})).await;
        let next = c.call(STATIC).await;
        assert_eq!(next["params"]["sessionId"], "session");
        c.ok(&next, first(0, json!([])));
        assert!(complete(&mut h, 3).await.is_empty());
        c.ok(&other, first(0, json!([])));
        assert!(complete(&mut h, 4).await.is_empty());
        h.finish().await;
    }
}

#[tokio::test]
async fn tool_images_follow_the_same_missing_file_rule() {
    let events = json!([
        {"id":"call","sequence":1,"create_at":1,"type":"step","name":"tool-call","data":{
            "turn_id":"t","request_id":"r","calls":[{"id":"a","name":"read","input":{"path":"photo"}}]
        }},
        {"id":"results","sequence":2,"create_at":1,"type":"step","name":"tool-result","data":{
            "turn_id":"t","request_id":"r","call_event_id":"call","results":[{"call_id":"a","result":{
                "content":[{"type":"image","source":{"type":"file","fileId":"photo","mediaType":"image/png"}}]
            }}]
        }}
    ]);
    for v2 in [false, true] {
        let (mut h, mut c) = client(v2).await;
        for id in [2, 3] {
            read(&mut h, &mut c, id, first(2, events.clone())).await;
            let call = c.call("attachment.read").await;
            if id == 2 {
                c.reject(&call, "session_closed");
                c.answer(STATIC, first(0, json!([]))).await;
                let updates = complete(&mut h, id).await;
                assert!(json!(updates).to_string().contains("Image omitted"));
            } else {
                c.reject(&call, "storage_failed");
                assert!(h.reply(id).await["error"].is_object());
            }
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn updates_match_open_replay_across_page_boundaries() {
    let events = vec![
        message("withdrawn", 1),
        terminal("withdrawn", 2, "deleted"),
        message("replacement", 3),
        turn("t", 4, None),
        terminal("replacement", 5, "consumed"),
        delta(6, "thinking", "first"),
        delta(7, "text", "part"),
        delta(8, "text", " two"),
        json!({"id":"call","sequence":9,"create_at":1,"type":"step","name":"tool-call","data":{
            "turn_id":"t","request_id":"r","calls":[
                {"id":"plan","name":"update_plan","input":{"plan":[{"step":"read","status":"completed"}]}},
                {"id":"edit","name":"write","input":{"path":"file","content":"hello"}}
            ]
        }}),
        json!({"id":"results","sequence":10,"create_at":1,"type":"step","name":"tool-result","data":{
            "turn_id":"t","request_id":"r","call_event_id":"call","results":[
                {"call_id":"plan","result":{"content":"saved"}},
                {"call_id":"edit","result":{"content":"written","structuredContent":{"diff":"--- /dev/null\n"}}}
            ]
        }}),
        json!({"id":"ended","sequence":11,"create_at":1,"type":"step","name":"model-output-end","data":{"turn_id":"t","request_id":"r","status":"completed","finish_reason":"end_turn"}}),
        json!({"id":"start","sequence":12,"create_at":1,"type":"context","name":"compaction-start","data":{"trigger":"threshold","strategy":"summary","through":11,"turn_id":"t"}}),
        compacted(13, 12, "completed"),
        turn("t", 14, Some("done")),
        image("photo", 15),
        terminal("photo", 16, "consumed"),
    ];
    for v2 in [false, true] {
        let (mut h, mut c) = client(v2).await;
        let cwd = std::fs::canonicalize(replay()["cwd"].as_str().unwrap()).unwrap();
        let mut start = first(16, json!(&events[..7]));
        start["cwd"] = json!(cwd);
        start["done"] = json!(false);
        start["nextAfter"] = json!(7);
        read(&mut h, &mut c, 2, start).await;
        c.answer(STATIC,json!({"branchId":"main","through":16,"done":true,"nextAfter":16,"events":&events[7..]})).await;
        let photo = async |c: &mut Controls| {
            c.answer("attachment.read", json!({"data":"AQID","eof":false}))
                .await;
            c.answer("attachment.read", json!({"data":"","eof":true}))
                .await;
        };
        photo(&mut c).await;
        let expected = complete(&mut h, 2).await;
        assert!(expected.len() >= 7);
        let transcript = json!(expected).to_string();
        assert!(!transcript.contains("withdrawn"));
        for part in ["replacement", "update_plan", "written", "AQID"] {
            assert!(
                transcript.contains(part),
                "{part} missing from {transcript}"
            );
        }
        let mut history = page(16, json!(events));
        if v2 {
            let req = begin(&mut h, &mut c, 3).await;
            c.ok(&req, history);
        } else {
            h.request(
                3,
                "session/load",
                json!({"sessionId":"session","cwd":cwd,"mcpServers":[]}),
            )
            .await;
            c.answer("session.attach", json!({"sequence":16})).await;
            c.answer("session.branches",json!({"defaultBranchId":"main","branches":[{"branchId":"main","head":16,"state":"open"}]})).await;
            history["nextBefore"] = json!(1);
            c.answer("session.history", history).await;
            c.answer(
                "session.turn.get",
                json!({"branchId":"main","through":16,"turn":null}),
            )
            .await;
        }
        photo(&mut c).await;
        if v2 {
            c.directory("main").await;
        }
        let mut actual = Vec::new();
        loop {
            let frame = h.frame().await;
            if frame["id"] == 3 {
                assert!(frame["result"].is_object(), "{frame}");
                break;
            }
            let u = &frame["params"]["update"];
            match u["sessionUpdate"].as_str() {
                Some(
                    "available_commands_update"
                    | "session_info_update"
                    | "state_update"
                    | "replay_complete",
                ) => (),
                _ => actual.push(u.clone()),
            }
        }
        assert_eq!(expected, actual);
        h.finish().await;
    }
}

#[tokio::test]
async fn each_branch_stops_at_its_original_cut_and_inherits_only_settled_work() {
    for v2 in [false, true] {
        let (mut h, mut c) = client(v2).await;
        let start_event = |seq| json!({"id":format!("start-{seq}"),"sequence":seq,"create_at":1,"type":"context","name":"compaction-start","data":{"trigger":"threshold","strategy":"summary","through":1}});
        let mut start = first(4, json!([delta(1, "text", "ancestor"), start_event(2)]));
        start["nextAfter"] = json!(2);
        start["done"] = json!(false);
        start["defaultBranchId"] = json!("leaf");
        start["chain"] = json!([{"branchId":"main","through":4},{"branchId":"middle","through":0},{"branchId":"leaf","through":1}]);
        read(&mut h, &mut c, 2, start.clone()).await;
        for pass in 0..if v2 { 1 } else { 2 } {
            if pass == 1 {
                let again = c.call(STATIC).await;
                assert_eq!(again["params"]["after"], 0);
                c.ok(&again, start.clone());
            }
            let end = c.call(STATIC).await;
            assert_eq!(
                end["params"],
                json!({"sessionId":"session","branchId":"main","after":2,"through":4,"display":true})
            );
            c.ok(&end,json!({"branchId":"main","through":4,"nextAfter":4,"done":true,"events":[compacted(3,2,"completed"),start_event(4)]}));
        }
        for (branch, cut, events) in [
            ("middle", 0, json!([])),
            ("leaf", 1, json!([delta(1, "text", "child")])),
        ] {
            let next = c.call(STATIC).await;
            assert_eq!(
                next["params"],
                json!({"sessionId":"session","branchId":branch,"after":0,"through":cut,"display":true})
            );
            c.ok(&next,json!({"branchId":branch,"through":cut,"nextAfter":cut,"done":true,"events":events}));
        }
        let updates = complete(&mut h, 2).await;
        assert!(updates[0].to_string().contains("ancestor"));
        assert!(updates.last().unwrap().to_string().contains("child"));
        assert_eq!(updates.len(), if v2 { 6 } else { 4 }, "{updates:?}");
        h.finish().await;
    }
}

#[tokio::test]
async fn reconnect_without_static_history_rejects_reads_locally() {
    for v2 in [false, true] {
        let (mut h, mut c) = client(v2).await;
        c.frames.send(json!("without-static-history")).unwrap();
        assert_eq!(c.next_method().await, "reconnected");
        loop {
            h.request(2, "session/list", json!({})).await;
            tokio::select! {
                call = c.call("session.list") => {
                    c.ok(&call,json!([]));
                    assert!(h.reply(2).await["result"].is_object());
                    break;
                }
                reply = h.frame() => assert_eq!(reply["error"]["code"],-32001,"{reply}"),
            }
        }
        h.request(3, READ, json!({"sessionId":"session"})).await;
        tokio::select! {
            call = c.native.recv() => panic!("unexpected request after downgrade: {call:?}"),
            reply = h.frame() => assert_eq!(reply["error"]["code"], -32601, "{reply}"),
        }
        h.request(4, "session/list", json!({})).await;
        c.answer("session.list", json!([])).await;
        assert!(h.reply(4).await["result"].is_object());
        h.finish().await;
    }
}

#[tokio::test]
async fn each_page_and_attachment_read_has_its_own_deadline() {
    for v2 in [false, true] {
        for stalled in ["first", "next", "image"] {
            let (mut h, mut c) = client(v2).await;
            h.request(2, READ, json!({"sessionId":"session"})).await;
            let call = c.call(STATIC).await;
            match stalled {
                "next" => {
                    let mut start = first(2, json!([message("pending", 1)]));
                    start["done"] = json!(false);
                    start["nextAfter"] = json!(1);
                    c.ok(&call, start);
                    c.call(STATIC).await;
                }
                "image" => {
                    c.ok(&call, photos(&["file"]));
                    c.call("attachment.read").await;
                }
                _ => (),
            }
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(31)).await;
            tokio::time::resume();
            let reply = tokio::time::timeout(Duration::from_secs(2), h.frame())
                .await
                .expect("a stalled read must time out");
            assert_eq!(reply["error"]["code"], -32001, "{stalled} {reply}");
            h.finish().await;
        }
    }
}

#[tokio::test]
async fn tool_images_stream_in_result_order_before_the_batch_finishes() {
    let (mut h, mut c) = client(true).await;
    let calls: Vec<_> = (0..9)
        .map(|i| json!({"id":i.to_string(),"name":"read","input":{"path":"photo"}}))
        .collect();
    let results:Vec<_>=(0..9).map(|i|json!({"call_id":i.to_string(),"result":{"content":[
        {"type":"image","source":{"type":"file","fileId":i.to_string(),"mediaType":"image/png"}}
    ]}})).collect();
    let events = json!([
        {"id":"call","sequence":1,"create_at":1,"type":"step","name":"tool-call","data":{"turn_id":"t","request_id":"r","calls":calls}},
        {"id":"results","sequence":2,"create_at":1,"type":"step","name":"tool-result","data":{"turn_id":"t","request_id":"r","call_event_id":"call","results":results}}
    ]);
    read(&mut h, &mut c, 2, first(2, events)).await;
    for i in 0..9 {
        let call = c.call("attachment.read").await;
        assert_eq!(call["params"]["fileId"], i.to_string());
        c.ok(&call, json!({"data":"AQID","eof":false}));
        c.answer("attachment.read", json!({"data":"","eof":true}))
            .await;
        let card = tokio::time::timeout(Duration::from_secs(2), update(&mut h, "tool_call_update"))
            .await
            .expect("publish the image before waiting on the next file");
        assert!(card.to_string().contains("AQID"), "{card}");
    }
    assert!(complete(&mut h, 2).await.is_empty());
    h.finish().await;
}

async fn live_client(v2: bool) -> (Harness, Controls) {
    let (mut h, mut c) = client(v2).await;
    open_live(&mut h, &mut c, v2).await;
    (h, c)
}

async fn archive(h: &mut Harness, c: &mut Controls, mut start: Value) {
    let end = start["through"].as_u64().unwrap() + 1;
    start["through"] = json!(end);
    start["chain"][0]["through"] = json!(end);
    start["done"] = json!(false);
    h.request(3, READ, json!({"sessionId":"archive"})).await;
    c.answer(STATIC, start).await;
}

fn finish_archive(c: &Controls, next: Value) {
    let end = next["params"]["through"].as_u64().unwrap();
    assert_eq!(next["params"]["after"], end - 1);
    c.ok(
        &next,
        json!({"branchId":"main","through":end,"nextAfter":end,"done":true,"events":[]}),
    );
}

async fn answer_image(c: &mut Controls, file: &str, chunks: usize) -> usize {
    let data = "AAAA".repeat((chunks * 65536).div_ceil(3));
    let call = c.call("attachment.read").await;
    assert_eq!(call["params"]["fileId"], file);
    c.ok(&call, json!({"data":data,"eof":false}));
    c.answer("attachment.read", json!({"data":"","eof":true}))
        .await;
    data.len()
}

#[tokio::test]
async fn live_images_survive_a_backlog_from_another_session() {
    let (mut h, mut c) = live_client(false).await;
    h.request(4, READ, json!({"sessionId":"held"})).await;
    c.call(STATIC).await;
    h.request(3, READ, json!({"sessionId":"archive"})).await;
    c.answer(STATIC, photos(&["first", "second", "third"]))
        .await;
    let archive_size = answer_image(&mut c, "first", 47).await;
    answer_image(&mut c, "second", 47).await;
    c.event("main", image("live", 9));
    c.event("main", terminal("live", 10, "consumed"));
    let live_size = answer_image(&mut c, "live", 55).await;
    c.frames.send(Value::Null).unwrap();
    assert_eq!(c.next_method().await, "read");
    h.cancel_request(4).await;
    let remaining = answer_image(&mut c, "third", 47);
    let drain = async {
        let mut archive = 0;
        let mut live = 0;
        let mut done = false;
        let mut cancelled = false;
        while !done || live == 0 || !cancelled {
            let frame = h.frame().await;
            if frame["id"] == 4 {
                assert_eq!(frame["error"]["code"], -32800);
                cancelled = true;
                continue;
            }
            if frame["id"] == 3 {
                assert_eq!(archive, 3);
                assert!(frame["result"].is_object());
                done = true;
                continue;
            }
            let params = &frame["params"];
            let content = &params["update"]["content"];
            assert_eq!(content["type"], "image");
            if params["sessionId"] == "session" {
                assert_eq!(content["data"].as_str().unwrap().len(), live_size);
                live += 1;
            } else {
                assert_eq!(params["sessionId"], "archive");
                assert_eq!(content["data"].as_str().unwrap().len(), archive_size);
                archive += 1;
            }
        }
        assert_eq!((archive, live), (3, 1));
    };
    tokio::join!(remaining, drain);
    h.finish().await;
}

#[tokio::test]
async fn live_cancellation_and_updates_do_not_wait_for_history_to_drain() {
    let (mut h, mut c) = live_client(false).await;
    archive(&mut h, &mut c, photos(&["old"])).await;
    let old = answer_image(&mut c, "old", 47).await;
    let next = c.call(STATIC).await;
    let mut sizes = vec![old];
    for (seq, file) in [(9, "one"), (11, "two"), (13, "three")] {
        c.event("main", image(file, seq));
        c.event("main", terminal(file, seq + 1, "consumed"));
        sizes.push(answer_image(&mut c, file, 54).await);
    }
    c.frames.send(Value::Null).unwrap();
    assert_eq!(c.next_method().await, "read");
    h.cancel().await;
    let stop = tokio::time::timeout(Duration::from_secs(2), c.call("session.stop"))
        .await
        .expect("cancel must reach the server before the client reads output");
    assert_eq!(stop["params"]["sessionId"], "session");
    c.ok(&stop, stop_none());
    for seq in 15..275 {
        c.event("main", delta(seq, "text", &seq.to_string()));
        if seq % 64 == 0 {
            c.frames.send(Value::Null).unwrap();
            assert_eq!(c.next_method().await, "read");
        }
    }
    for (i, size) in sizes.into_iter().enumerate() {
        let frame = h.frame().await;
        let params = &frame["params"];
        assert_eq!(
            params["sessionId"],
            if i == 0 { "archive" } else { "session" }
        );
        assert_eq!(
            params["update"]["content"]["data"].as_str().unwrap().len(),
            size
        );
    }
    for seq in 15..275 {
        let frame = h.frame().await;
        assert_eq!(frame["params"]["sessionId"], "session");
        assert_eq!(
            frame["params"]["update"]["content"]["text"],
            seq.to_string()
        );
    }
    finish_archive(&c, next);
    assert_eq!(h.frame().await["result"], json!({}));
    h.finish().await;
}

#[tokio::test]
async fn a_large_history_message_leaves_room_for_a_live_prompt_echo() {
    let (mut h, mut c) = live_client(true).await;
    let mut old = image("old", 1);
    old["data"]["user"]["content"] = json!(vec![old["data"]["user"]["content"][0].clone(); 3]);
    archive(
        &mut h,
        &mut c,
        first(2, json!([old, terminal("old", 2, "applied")])),
    )
    .await;
    for _ in 0..3 {
        answer_image(&mut c, "old", 47).await;
    }
    let next = c.call(STATIC).await;
    let data = "AQID".repeat(54 * 65536 / 3);
    h.request(
        4,
        "session/prompt",
        json!({"sessionId":"session","idempotencyKey":"live",
        "prompt":[{"type":"image","mimeType":"image/png","data":data}]}),
    )
    .await;
    c.unseen().await;
    c.answer(
        "attachment.import",
        json!({"image":{"type":"file","fileId":"mine","mediaType":"image/png"}}),
    )
    .await;
    let submit = c.call("session.submit").await;
    let mut event = image("mine", 9);
    event["data"]["submission_id"] = submit["params"]["submissionId"].clone();
    c.event("main", event.clone());
    c.ok(&submit, inserted(&submit, event));
    c.event("main", terminal("mine", 10, "applied"));
    c.frames.send(Value::Null).unwrap();
    assert_eq!(c.next_method().await, "read");
    let history = update(&mut h, "user_message").await;
    assert_eq!(history["messageId"], "old");
    assert_eq!(history["content"].as_array().unwrap().len(), 3);
    for block in history["content"].as_array().unwrap() {
        assert_eq!(
            block["data"].as_str().unwrap().len(),
            (47usize * 65536).div_ceil(3) * 4
        );
    }
    let echo = update(&mut h, "user_message").await;
    assert_eq!(echo["messageId"], "mine");
    assert!(echo["content"][0]["data"] == data);
    assert_eq!(h.frame().await["result"]["messageId"], "mine");
    finish_archive(&c, next);
    assert_eq!(h.frame().await["result"], json!({}));
    h.finish().await;
}

#[tokio::test]
async fn large_history_updates_progress_while_live_updates_are_still_queued() {
    let (mut h, mut c) = live_client(false).await;
    archive(&mut h, &mut c, photos(&["first", "second"])).await;
    let size = answer_image(&mut c, "first", 54).await;
    let second = c.call("attachment.read").await;
    assert_eq!(second["params"]["fileId"], "second");
    let text = "x".repeat(16384);
    for seq in 9..41 {
        c.event("main", delta(seq, "text", &text));
    }
    c.event("main", image("live", 41));
    c.event("main", terminal("live", 42, "consumed"));
    let live = answer_image(&mut c, "live", 54).await;
    c.ok(&second, json!({"data":"AAAA".repeat(size/4),"eof":false}));
    c.answer("attachment.read", json!({"data":"","eof":true}))
        .await;
    let first = h.frame().await;
    assert_eq!(first["params"]["sessionId"], "archive");
    assert_eq!(
        first["params"]["update"]["content"]["data"]
            .as_str()
            .unwrap()
            .len(),
        size
    );
    let next = tokio::time::timeout(Duration::from_secs(2), c.call(STATIC))
        .await
        .expect("the next page cannot depend on draining live updates");
    finish_archive(&c, next);
    for _ in 9..41 {
        let frame = h.frame().await;
        assert_eq!(frame["params"]["sessionId"], "session");
        assert!(frame["params"]["update"]["content"]["text"] == text);
    }
    for (id, len) in [("session", live), ("archive", size)] {
        let frame = h.frame().await;
        assert_eq!(frame["params"]["sessionId"], id);
        assert_eq!(
            frame["params"]["update"]["content"]["data"]
                .as_str()
                .unwrap()
                .len(),
            len
        );
    }
    assert_eq!(h.frame().await["result"], json!({}));
    h.finish().await;
}

async fn expect_busy(h: &mut Harness, c: &mut Controls, id: u64, method: &str, args: Value) {
    h.request(id, method, args).await;
    tokio::select! {
        call = c.native.recv() => panic!("overlapping {method} reached the server: {call:?}"),
        reply = h.frame() => {
            assert_eq!(reply["id"], id, "{reply}");
            assert_eq!(reply["error"]["code"], -32001, "{reply}");
            assert_eq!(reply["error"]["data"]["code"], "session_busy", "{reply}");
        }
    }
}

fn open_args(v2: bool) -> Value {
    if v2 {
        replay()
    } else {
        json!({"sessionId":"session","cwd":replay()["cwd"],"mcpServers":[]})
    }
}

async fn open_live(h: &mut Harness, c: &mut Controls, v2: bool) {
    if v2 {
        h.reload(c, "main", 8).await;
    } else {
        h.request(99, "session/load", open_args(false)).await;
        c.attach("main").await;
        assert!(h.reply(99).await["result"].is_object());
    }
}

async fn receive_live(h: &mut Harness, c: &Controls, v2: bool, seq: u64) {
    let text = format!("live-{seq}");
    c.event("main", message(&text, seq));
    c.event(
        "main",
        terminal(&text, seq + 1, if v2 { "applied" } else { "consumed" }),
    );
    let frame = h.frame().await;
    assert_eq!(frame["params"]["sessionId"], "session");
    let content = &frame["params"]["update"]["content"];
    let block = if v2 { &content[0] } else { content };
    assert_eq!(block["text"], text, "{frame}");
}

#[tokio::test]
async fn admission_keeps_an_opening_or_live_session_subscribed() {
    for v2 in [false, true] {
        let (mut h, mut c) = client(v2).await;
        h.request(
            2,
            if v2 { "session/resume" } else { "session/load" },
            open_args(v2),
        )
        .await;
        c.answer("session.attach", json!({"sequence":8})).await;
        c.directory("main").await;
        let history = c.call("session.history").await;
        expect_busy(&mut h, &mut c, 3, READ, json!({"sessionId":"session"})).await;
        c.ok(&history, page(8, json!([])));
        if v2 {
            c.directory("main").await;
        } else {
            c.answer(
                "session.turn.get",
                json!({"branchId":"main","through":8,"turn":null}),
            )
            .await;
        }
        assert!(h.reply(2).await["result"].is_object());
        receive_live(&mut h, &c, v2, 9).await;
        expect_busy(&mut h, &mut c, 4, READ, json!({"sessionId":"session"})).await;
        receive_live(&mut h, &c, v2, 11).await;
        h.request(5, "session/close", json!({"sessionId":"session"}))
            .await;
        let close = c
            .call(if v2 {
                "session.branches"
            } else {
                "session.close"
            })
            .await;
        expect_busy(&mut h, &mut c, 6, READ, json!({"sessionId":"session"})).await;
        c.reject(&close, "storage_failed");
        assert!(h.reply(5).await["error"].is_object());
        h.finish().await;
    }
}

#[tokio::test]
async fn admission_rejects_duplicate_reads_and_open_until_success() {
    for v2 in [false, true] {
        let (mut h, mut c) = client(v2).await;
        h.request(2, READ, json!({"sessionId":"session"})).await;
        let pending = c.call(STATIC).await;
        expect_busy(&mut h, &mut c, 3, READ, json!({"sessionId":"session"})).await;
        expect_busy(&mut h, &mut c, 4, "session/resume", open_args(v2)).await;
        if !v2 {
            expect_busy(&mut h, &mut c, 5, "session/load", open_args(false)).await;
        }
        c.ok(
            &pending,
            first(
                2,
                json!([message("saved", 1), terminal("saved", 2, "consumed")]),
            ),
        );
        let updates = complete(&mut h, 2).await;
        assert_eq!(updates.len(), 1);
        assert!(updates[0].to_string().contains("saved"));
        open_live(&mut h, &mut c, v2).await;
        receive_live(&mut h, &c, v2, 9).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn admission_is_released_by_error_cancellation_and_reconnect() {
    for v2 in [false, true] {
        let (mut h, mut c) = client(v2).await;
        for id in 2..=4 {
            h.request(id, READ, json!({"sessionId":"session"})).await;
            let pending = c.call(STATIC).await;
            match id {
                2 => c.reject(&pending, "storage_failed"),
                3 => h.cancel_request(id).await,
                _ => c.frames.send(json!(1)).unwrap(),
            }
            let reply = h.frame().await;
            assert_eq!(reply["id"], id);
            assert!(reply["error"].is_object());
            if id == 3 {
                assert_eq!(reply["error"]["code"], -32800);
            }
        }
        assert_eq!(c.next_method().await, "reconnected");
        loop {
            h.request(5, READ, json!({"sessionId":"session"})).await;
            tokio::select! {
                call = c.call(STATIC) => {
                    c.ok(&call, first(0, json!([])));
                    assert!(complete(&mut h, 5).await.is_empty());
                    break;
                }
                reply = h.frame() => assert_eq!(reply["error"]["data"]["code"], "daemon_unavailable", "{reply}"),
            }
        }
        h.request(6, READ, json!({"sessionId":"session"})).await;
        c.call(STATIC).await;
        h.cancel_request(6).await;
        assert_eq!(h.frame().await["error"]["code"], -32800);
        open_live(&mut h, &mut c, v2).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn admission_is_local_to_the_connection_and_session() {
    for v2 in [false, true] {
        let (mut h, mut c) = client(v2).await;
        let (mut other, mut native) = client(v2).await;
        open_live(&mut other, &mut native, v2).await;
        h.request(2, READ, json!({"sessionId":"session"})).await;
        let pending = c.call(STATIC).await;
        receive_live(&mut other, &native, v2, 9).await;
        c.ok(&pending, first(0, json!([])));
        assert!(complete(&mut h, 2).await.is_empty());
        h.request(3, READ, json!({"sessionId":"archive"})).await;
        let pending = c.call(STATIC).await;
        open_live(&mut h, &mut c, v2).await;
        receive_live(&mut h, &c, v2, 9).await;
        c.ok(&pending, first(0, json!([])));
        assert!(complete(&mut h, 3).await.is_empty());
        h.finish().await;
        other.finish().await;
    }
}

async fn tool_photos(h: &mut Harness, c: &mut Controls, id: u64, count: usize) {
    let content: Vec<_> = (0..count).map(|n| json!({
        "type":"image","source":{"type":"file","fileId":n.to_string(),"mediaType":"image/png"}
    })).collect();
    let events = json!([
        {"id":"call","sequence":1,"create_at":1,"type":"step","name":"tool-call","data":{
            "turn_id":"t","request_id":"r","calls":[{"id":"a","name":"read","input":{"path":"photo"}}]
        }},
        {"id":"results","sequence":2,"create_at":1,"type":"step","name":"tool-result","data":{
            "turn_id":"t","request_id":"r","call_event_id":"call","results":[{"call_id":"a","result":{"content":content}}]
        }}
    ]);
    h.request(id, READ, json!({"sessionId":"archive"})).await;
    c.answer(STATIC, first(2, events)).await;
    let frame = h.frame().await;
    assert_eq!(frame["params"]["sessionId"], "archive");
    assert_eq!(frame["params"]["update"]["sessionUpdate"], "tool_call");
}

#[tokio::test]
async fn image_budget_stops_a_tool_result_in_the_first_oversized_chunk() {
    let (mut h, mut c) = live_client(false).await;
    tool_photos(&mut h, &mut c, 3, 5).await;
    for file in ["0", "1"] {
        assert_eq!(answer_image(&mut c, file, 72).await, 6 * 1024 * 1024);
    }
    for offset in [0, 3 * 512 * 1024] {
        let call = c.call("attachment.read").await;
        assert_eq!(call["params"]["fileId"], "2");
        assert_eq!(call["params"]["offset"], offset);
        c.ok(&call, json!({"data":"AAAA".repeat(512 * 1024),"eof":false}));
    }
    tokio::select! {
        call = c.native.recv() => panic!("unexpected file read after exceeding the frame limit: {call:?}"),
        reply = h.frame() => {
            assert_eq!(reply["id"], 3);
            assert_eq!(reply["error"]["code"], -32001);
            assert_eq!(reply["error"]["message"], "Session update exceeds the output frame limit");
        }
    }
    receive_live(&mut h, &c, false, 9).await;
    h.request(4, READ, json!({"sessionId":"archive"})).await;
    c.answer(STATIC, first(0, json!([]))).await;
    assert!(complete(&mut h, 4).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn image_budget_accepts_the_last_base64_group_that_fits() {
    let (mut h, mut c) = client(false).await;
    tool_photos(&mut h, &mut c, 2, 2).await;
    for _ in 0..2 {
        c.answer("attachment.read", json!({"data":"","eof":true}))
            .await;
    }
    let empty = h.frame().await;
    assert_eq!(
        empty["params"]["update"]["sessionUpdate"],
        "tool_call_update"
    );
    assert_eq!(h.frame().await["result"], json!({}));
    let available = 16 * 1024 * 1024 - 128 - serde_json::to_vec(&empty["params"]).unwrap().len();
    tool_photos(&mut h, &mut c, 3, 2).await;
    let first = answer_image(&mut c, "0", 72).await;
    let second = (available - first) / 4 * 4;
    let call = c.call("attachment.read").await;
    assert_eq!(call["params"]["fileId"], "1");
    c.ok(
        &call,
        json!({"data":"AAAA".repeat(second / 4 - 1),"eof":false}),
    );
    for _ in 0..3 {
        c.answer("attachment.read", json!({"data":"AA==","eof":false}))
            .await;
    }
    c.answer("attachment.read", json!({"data":"","eof":true}))
        .await;
    let frame = h.frame().await;
    let blocks = &frame["params"]["update"]["content"];
    assert_eq!(blocks[0]["content"]["data"].as_str().unwrap().len(), first);
    assert_eq!(blocks[1]["content"]["data"].as_str().unwrap().len(), second);
    assert_eq!(h.frame().await["result"], json!({}));
    h.finish().await;
}

async fn generated_read(v2: bool, fork: bool) -> (Harness, Controls, Value, Value) {
    let (mut h, mut c) = history_client(v2, Daemon::SystemPrompt("")).await;
    let cwd = h._home.path().canonicalize().unwrap();
    let create = system_prompt::begin_creation(&mut h, &mut c, &cwd, fork).await;
    let opening = if v2 && fork {
        c.ok(&create, json!({"sessionId":"session"}));
        c.call("session.attach").await
    } else {
        create
    };
    h.request(3, "session/list", json!({})).await;
    c.answer("session.list", json!([{"sessionId":"session","cwd":cwd}]))
        .await;
    let listed = h.frame().await;
    assert_eq!(
        listed["result"]["sessions"][0]["sessionId"], "session",
        "{listed}"
    );
    let mut start = first(
        4,
        json!([message("saved", 1), terminal("saved", 2, "consumed")]),
    );
    start["nextAfter"] = json!(2);
    start["done"] = json!(false);
    read(&mut h, &mut c, 4, start).await;
    let next = c.call(STATIC).await;
    let update = h.frame().await;
    assert_eq!(update["method"], "session/update", "{update}");
    assert!(
        update["params"]["update"].to_string().contains("saved"),
        "{update}"
    );
    (h, c, opening, next)
}

fn last_page(c: &Controls, next: &Value) {
    c.ok(
        next,
        json!({"branchId":"main","through":4,"nextAfter":4,"done":true,
        "events":[message("late",3),terminal("late",4,"consumed")]}),
    );
}

async fn finish_generated(h: &mut Harness, c: &mut Controls, opening: &Value, pending: bool) {
    let attaching = opening["method"] == "session.attach";
    if attaching {
        c.ok(opening, json!({"sequence":8}));
        for _ in 0..3 {
            c.directory("main").await;
        }
    } else {
        c.ok(opening, json!({"sessionId":"session"}));
        c.attach("main").await;
    }
    if pending {
        let reply = h.frame().await;
        assert_eq!(reply["id"], 4, "{reply}");
        assert_eq!(reply["error"]["code"], -32001, "{reply}");
        assert_eq!(reply["error"]["data"]["code"], "session_busy", "{reply}");
    }
    let reply = h.reply(2).await;
    assert_eq!(reply["result"]["sessionId"], "session", "{reply}");
    if attaching {
        c.attach("main").await;
    }
}

async fn generated_open_interrupts_read(v2: bool, fork: bool) {
    let (mut h, mut c, opening, next) = generated_read(v2, fork).await;
    finish_generated(&mut h, &mut c, &opening, true).await;
    last_page(&c, &next);
    receive_live(&mut h, &c, v2, 9).await;
    expect_busy(&mut h, &mut c, 5, READ, json!({"sessionId":"session"})).await;
    h.shutdown().await;
    assert!(h.read_until_close().await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn generated_v1_new_interrupts_pending_history_before_success() {
    generated_open_interrupts_read(false, false).await;
}

#[tokio::test]
async fn generated_v1_fork_interrupts_pending_history_before_success() {
    generated_open_interrupts_read(false, true).await;
}

#[tokio::test]
async fn generated_v2_new_interrupts_pending_history_before_success() {
    generated_open_interrupts_read(true, false).await;
}

#[tokio::test]
async fn generated_v2_fork_interrupts_pending_history_before_success() {
    generated_open_interrupts_read(true, true).await;
}

#[tokio::test]
async fn generated_sessions_leave_completed_reads_and_failed_openings_independent() {
    for v2 in [false, true] {
        for fork in [false, true] {
            for failed in [false, true] {
                let (mut h, mut c, opening, next) = generated_read(v2, fork).await;
                if failed {
                    c.reject(&opening, "storage_failed");
                    let reply = h.frame().await;
                    assert_eq!(reply["id"], 2, "{reply}");
                    assert!(reply["error"].is_object(), "{reply}");
                }
                last_page(&c, &next);
                let updates = complete(&mut h, 4).await;
                assert_eq!(updates.len(), 1);
                assert!(updates[0].to_string().contains("late"));
                if !failed {
                    finish_generated(&mut h, &mut c, &opening, false).await;
                }
                h.finish().await;
            }
        }
    }
}

#[tokio::test]
async fn generated_sessions_allow_unrelated_reads_and_opens() {
    for v2 in [false, true] {
        for fork in [false, true] {
            let (mut h, mut c, opening, next) = generated_read(v2, fork).await;
            h.request(5, READ, json!({"sessionId":"other"})).await;
            c.answer(STATIC, first(0, json!([]))).await;
            assert!(complete(&mut h, 5).await.is_empty());
            let mut args = open_args(v2);
            args["sessionId"] = json!("other");
            h.request(6, if v2 { "session/resume" } else { "session/load" }, args)
                .await;
            c.attach("main").await;
            if v2 {
                c.directory("main").await;
            }
            assert!(h.reply(6).await["result"].is_object());
            finish_generated(&mut h, &mut c, &opening, true).await;
            c.ok(
                &next,
                json!({"branchId":"main","through":4,"nextAfter":3,"done":false,"events":[]}),
            );
            receive_live(&mut h, &c, v2, 9).await;
            expect_busy(&mut h, &mut c, 7, READ, json!({"sessionId":"session"})).await;
            h.finish().await;
        }
    }
}

#[tokio::test]
async fn archive_leaves_a_detached_history_read_running() {
    for v2 in [false, true] {
        let (mut h, mut c) = history_client(v2, Daemon::Archive(ArchiveServer::Current)).await;
        let session = json!({"sessionId":"session"});
        h.request(2, READ, session.clone()).await;
        let pending = c.call(STATIC).await;
        h.request(3, "session/archive", session.clone()).await;
        c.answer(
            "session.summaries",
            json!([{"sessionId":"session","attachedClients":0}]),
        )
        .await;
        let write = c.call("session.archive").await;
        assert_eq!(
            write["params"],
            json!({"sessionId":"session","requireInactive":true})
        );
        c.ok(&write, json!({"sessionId":"session","archivedAt":1}));
        assert_eq!(h.answer(3).await["result"], json!({}));
        c.ok(
            &pending,
            first(
                2,
                json!([message("saved", 1), terminal("saved", 2, "consumed")]),
            ),
        );
        let updates = complete(&mut h, 2).await;
        assert_eq!(updates.len(), 1);
        assert!(updates[0].to_string().contains("saved"));
        if v2 {
            super::subagents::resume_for_archive(&mut h, &mut c, 4).await;
            h.request(5, "session/archive", session.clone()).await;
            c.answer(
                "session.summaries",
                json!([{"sessionId":"session","attachedClients":1}]),
            )
            .await;
            let branches = c.call("session.branches").await;
            expect_busy(&mut h, &mut c, 6, READ, session).await;
            c.reject(&branches, "storage_failed");
            assert!(h.answer(5).await["error"].is_object());
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn saved_delegations_only_announce_members_without_starting_live_reads() {
    use super::subagents::{collab_delivered_ok, collab_request};
    for v2 in [false, true] {
        let (mut h, mut c) = history_client(v2, Daemon::ChildHistory).await;
        let mut start = first(
            4,
            json!([
                message("note", 1),
                terminal("note", 2, "consumed"),
                collab_request("assignment", 3, Some("Research"))
            ]),
        );
        start["nextAfter"] = json!(3);
        start["done"] = json!(false);
        read(&mut h, &mut c, 2, start).await;
        let mut end = page(4, json!([collab_delivered_ok(4, "assignment", "worker")]));
        end["branchId"] = json!("main");
        c.answer(STATIC, end).await;
        let updates = tokio::select! {
            call = c.native.recv() => panic!("unexpected member request: {call:?}"),
            updates = complete(&mut h, 2) => updates,
        };
        assert_eq!(updates.len(), if v2 { 2 } else { 1 });
        assert_eq!(updates[0]["messageId"], "note");
        if v2 {
            assert_eq!(
                updates[1],
                json!({
                    "sessionUpdate":"subagent_update",
                    "sessionId":json!(["subagent", "session", "worker"]).to_string(),
                    "title":"Research"
                })
            );
        }
        h.request(3, "session/list", json!({})).await;
        c.answer("session.list", json!([])).await;
        assert_eq!(h.frame().await["id"], 3);
        h.finish().await;
    }
}

#[tokio::test]
async fn a_live_member_advances_before_archived_output_drains() {
    let (mut h, mut c) = history_client(true, Daemon::ChildHistory).await;
    open_live(&mut h, &mut c, true).await;
    subagents::start_running_member(&mut h, &c).await;
    let lookup = c.call("session.catalog").await;
    let mut old = message("old", 1);
    old["data"]["user"]["content"][0]["text"] = json!("x".repeat(2 * 1024 * 1024));
    archive(
        &mut h,
        &mut c,
        first(2, json!([old, terminal("old", 2, "consumed")])),
    )
    .await;
    let saved = c.call(STATIC).await;
    assert_eq!(saved["params"]["sessionId"], "archive");
    c.ok(
        &lookup,
        json!({"sessions":[{
            "sessionId":"m","origin":"internal","parentSessionId":"session","attachedClients":0
        }]}),
    );
    let mut live = first(
        3,
        json!([message("live", 1), terminal("live", 2, "consumed")]),
    );
    live["cwd"] = json!(std::fs::canonicalize(replay()["cwd"].as_str().unwrap()).unwrap());
    live["done"] = json!(false);
    live["nextAfter"] = json!(2);
    c.answer(STATIC, live).await;
    let next = c.call(STATIC).await;
    assert_eq!(next["params"]["sessionId"], "m");
    assert_eq!(next["params"]["after"], 2);
    let history = h.frame().await;
    assert_eq!(history["params"]["sessionId"], "archive");
    assert_eq!(history["params"]["update"]["messageId"], "old");
    let text = &history["params"]["update"]["content"][0]["text"];
    assert_eq!(text.as_str().unwrap().len(), 2 * 1024 * 1024);
    let frame = h.frame().await;
    assert_eq!(
        frame["params"]["sessionId"],
        json!(["subagent", "session", "m"]).to_string()
    );
    assert_eq!(frame["params"]["update"]["messageId"], "live");
    assert_eq!(frame["params"]["update"]["content"][0]["text"], "live");
    c.ok(&next, page(3, json!([])));
    finish_archive(&c, saved);
    assert_eq!(h.frame().await["id"], 3);
    h.finish().await;
}

async fn archive_session(v2: bool) -> (Harness, Controls) {
    let (mut h, mut c) = history_client(v2, Daemon::Archive(ArchiveServer::Current)).await;
    if v2 {
        super::subagents::resume_for_archive(&mut h, &mut c, 2).await;
    } else {
        h.request(2, "session/load", open_args(false)).await;
        c.answer("session.attach", json!({"sequence":8})).await;
        c.directory("main").await;
        c.answer("session.history", page(8, json!([]))).await;
        c.answer(
            "session.exec.pending",
            json!({"branchId":"main","through":8,"tasks":[]}),
        )
        .await;
        c.answer(
            "session.collaboration.pending",
            json!({"branchId":"main","through":8,"requests":[]}),
        )
        .await;
        c.answer(
            "session.turn.get",
            json!({"branchId":"main","through":8,"turn":null,"output":null}),
        )
        .await;
        assert!(h.reply(2).await["result"].is_object());
    }
    (h, c)
}

#[tokio::test]
async fn archive_shared_sessions_never_send_a_stop_request() {
    for v2 in [false, true] {
        let (mut h, mut c) = archive_session(v2).await;
        h.request(3, "session/archive", json!({"sessionId":"session"}))
            .await;
        c.answer(
            "session.summaries",
            json!([{"sessionId":"session","attachedClients":2}]),
        )
        .await;
        assert_eq!(h.answer(3).await["error"]["code"], -32001);
        h.request(4, "session/list", json!({})).await;
        c.answer("session.summaries", json!([])).await;
        assert!(h.answer(4).await["result"].is_object());
        h.finish().await;
    }
}

#[tokio::test]
async fn child_directories_in_read_only_history_follow_the_advertised_capability() {
    use super::subagents::{collab_delivered_ok, collab_request};
    let (mut h, mut c) = history_client(true, Daemon::ChildDirectories(true)).await;
    let events = json!([
        collab_request("r", 1, None),
        collab_delivered_ok(2, "r", "m")
    ]);
    read(&mut h, &mut c, 2, first(2, events)).await;
    let frames = tokio::select! {
        call=c.native.recv()=>panic!("unexpected member request: {call:?}"),
        frames=complete(&mut h,2)=>frames,
    };
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0]["sessionUpdate"], "subagent_update");
    assert_eq!(frames[0]["additionalDirectories"], json!([]));
    h.finish().await;
}

#[tokio::test]
async fn replay_budget_is_independent_of_static_history() {
    let (mut h, mut c) = client(true).await;
    let mut old = message("old", 1);
    old["data"]["user"]["content"][0]["text"] = Value::String("s".repeat(3 * 1024 * 1024));
    archive(
        &mut h,
        &mut c,
        first(2, json!([old, terminal("old", 2, "applied")])),
    )
    .await;
    let saved = c.call(STATIC).await;
    let page_request = begin(&mut h, &mut c, 4).await;
    let mut current = message("current", 1);
    current["data"]["user"]["content"][0]["text"] = Value::String("r".repeat(3 * 1024 * 1024));
    c.ok(&page_request,json!({
        "through":3,"nextAfter":2,"done":false,"events":[current, terminal("current", 2, "applied")]
    }));
    let next = c.call("session.history").await;
    assert_eq!(next["params"]["after"], 2);
    assert_eq!(update(&mut h, "user_message").await["messageId"], "old");
    assert_eq!(update(&mut h, "user_message").await["messageId"], "current");
    finish_archive(&c, saved);
    assert_eq!(h.frame().await["id"], 3);
    c.ok(&next, page(3, json!([])));
    c.directory("main").await;
    update(&mut h, "replay_complete").await;
    assert!(h.answer(4).await["result"].is_object());
    h.finish().await;
}

#[tokio::test]
async fn replay_budget_keeps_live_images_ahead_of_new_static_pages() {
    let (mut h, mut c) = live_client(true).await;
    h.request(3, READ, json!({"sessionId":"archive"})).await;
    let mut call = c.call(STATIC).await;
    for n in 0..8 {
        if n == 4 {
            c.event("main", replay_budget::three_photos());
            c.event("main", terminal("photo", 10, "applied"));
            replay_budget::load_photos(&mut c).await;
            c.frames.send(Value::Null).unwrap();
            assert_eq!(c.next_method().await, "read");
        }
        if n >= 4 {
            let old = update(&mut h, "user_message").await;
            assert_eq!(old["messageId"], format!("old-{}", n - 4));
        }
        let id = format!("old-{n}");
        let mut event = message(&id, 2 * n + 1);
        event["data"]["user"]["content"][0]["text"] = Value::String("x".repeat(900 * 1024));
        let mut p = first(17, json!([event, terminal(&id, 2 * n + 2, "applied")]));
        p["done"] = json!(false);
        p["nextAfter"] = json!(2 * n + 2);
        c.ok(&call, p);
        call = c.call(STATIC).await;
        assert_eq!(call["params"]["after"], 2 * n + 2);
    }
    let placeholder = update(&mut h, "user_message").await;
    assert_eq!(placeholder["content"][0]["text"], "[Loading image…]");
    replay_budget::read_photos(&mut h, "session").await;
    for n in 4..8 {
        let old = update(&mut h, "user_message").await;
        assert_eq!(old["messageId"], format!("old-{n}"));
    }
    finish_archive(&c, call);
    assert_eq!(h.frame().await["id"], 3);
    h.finish().await;
}

async fn pending_loop(v2: bool, start: bool) -> (Harness, Controls, Value) {
    let (mut h, mut c) = archive_session(v2).await;
    h.unkeyed(
        10,
        if start {
            "/loop 5m check again"
        } else {
            "/loop"
        },
    )
    .await;
    let pending = c
        .call(if start {
            "session.loop.start"
        } else {
            "session.loop.list"
        })
        .await;
    if v2 {
        assert!(h.answer(10).await["result"].is_object());
        h.state("running").await;
    }
    (h, c, pending)
}

async fn archive_loop(h: &mut Harness, c: &mut Controls, v2: bool) {
    h.request(3, "session/archive", json!({"sessionId":"session"}))
        .await;
    c.answer(
        "session.summaries",
        json!([{"sessionId":"session","attachedClients":1}]),
    )
    .await;
    if v2 {
        for id in 20.. {
            h.request(
                id,
                "session/prompt",
                json!({"sessionId":"session","prompt":[]}),
            )
            .await;
            let response = h.answer(id).await;
            if response["error"]["code"] == -32002 {
                break;
            }
            assert_eq!(response["error"]["code"], -32602, "{response}");
        }
        h.cancel().await;
    }
    for id in [11, 12] {
        h.request(id, "session/list", json!({})).await;
        c.answer("session.summaries", json!([])).await;
        assert!(h.answer(id).await["result"].is_object());
    }
}

async fn finish_loop_shutdown(c: &mut Controls, active: bool) {
    c.directory("main").await;
    let loops = if active {
        json!([{"loopId":"running","state":"running","round":1}])
    } else {
        json!([])
    };
    c.answer("session.loop.list", json!({"loops":loops})).await;
    if active {
        let stop = c.call("session.loop.stop").await;
        assert_eq!(
            stop["params"],
            json!({"sessionId":"session","loopId":"running"})
        );
        c.ok(&stop, json!({}));
    }
    c.answer(
        "session.input.pending",
        json!({"branchId":"main","through":9,"inputs":[]}),
    )
    .await;
    finish_stop(c).await;
    c.answer(
        "session.archive",
        json!({"sessionId":"session","archivedAt":1}),
    )
    .await;
}

async fn finish_stop(c: &mut Controls) {
    c.answer("session.stop", json!({})).await;
    c.answer("session.idle", json!({})).await;
    c.answer(
        "session.collaboration.pending",
        json!({"branchId":"main","through":9,"requests":[]}),
    )
    .await;
    c.answer(
        "session.exec.pending",
        json!({"branchId":"main","through":9,"tasks":[]}),
    )
    .await;
    c.answer("session.idle", json!({})).await;
    assert_eq!(c.next_method().await, "session.detach");
}

#[tokio::test]
async fn archive_keeps_waiting_for_loop_start_after_cancel() {
    for v2 in [true, false] {
        let (mut h, mut c, start) = pending_loop(v2, true).await;
        archive_loop(&mut h, &mut c, v2).await;
        c.ok(
            &start,
            json!({"loop":{"loopId":"running","state":"running","round":1}}),
        );
        finish_loop_shutdown(&mut c, true).await;
        if !v2 {
            assert_eq!(h.answer(10).await["result"]["stopReason"], "cancelled");
        }
        assert_eq!(h.answer(3).await["result"], json!({}));
        h.finish().await;
    }
}

#[tokio::test]
async fn archive_write_loop_missing_receipt_after_cancel() {
    for v2 in [false, true] {
        let (mut h, mut c, start) = pending_loop(v2, true).await;
        archive_loop(&mut h, &mut c, v2).await;
        c.ok(&start, json!({}));
        if !v2 {
            assert_eq!(h.answer(10).await["result"]["stopReason"], "cancelled");
        }
        tokio::select! {
            reply = h.answer(3) => assert_eq!(reply["error"]["code"], -32001, "{reply}"),
            call = c.native.recv() => panic!("unexpected shutdown: {call:?}"),
        }
        h.request(4, "session/archive", json!({"sessionId":"session"}))
            .await;
        c.answer(
            "session.summaries",
            json!([{"sessionId":"session","attachedClients":1}]),
        )
        .await;
        finish_loop_shutdown(&mut c, false).await;
        assert_eq!(h.answer(4).await["result"], json!({}));
        h.finish().await;
    }
}

#[tokio::test]
async fn archive_loop_write_timeout_keeps_session_open() {
    for v2 in [false, true] {
        let (mut h, mut c, start) = pending_loop(v2, true).await;
        archive_loop(&mut h, &mut c, v2).await;
        advance_close_clock(&mut h, &mut c, 31).await;
        let reply = h.answer(3).await;
        assert_eq!(
            reply["error"]["message"], "Session close timed out",
            "{reply}"
        );
        c.ok(
            &start,
            json!({"loop":{"loopId":"running","state":"running","round":1}}),
        );
        if !v2 {
            assert_eq!(h.answer(10).await["result"]["stopReason"], "cancelled");
        }
        h.unkeyed(4, "/loop").await;
        c.answer("session.loop.list", json!({"loops":[]})).await;
        assert!(h.answer(4).await["result"].is_object());
        h.finish().await;
    }
}

#[tokio::test]
async fn archive_does_not_wait_for_loop_status() {
    for v2 in [false, true] {
        let (mut h, mut c, read) = pending_loop(v2, false).await;
        h.request(3, "session/archive", json!({"sessionId":"session"}))
            .await;
        c.answer(
            "session.summaries",
            json!([{"sessionId":"session","attachedClients":1}]),
        )
        .await;
        finish_loop_shutdown(&mut c, false).await;
        if !v2 {
            assert_eq!(h.answer(10).await["result"]["stopReason"], "cancelled");
        }
        assert_eq!(h.answer(3).await["result"], json!({}));
        c.ok(&read, json!({"loops":[]}));
        h.finish().await;
    }
}

#[tokio::test]
async fn close_does_not_wait_for_loop_start() {
    let (mut h, mut c, start) = pending_loop(true, true).await;
    h.request(3, "session/close", json!({"sessionId":"session"}))
        .await;
    c.directory("main").await;
    for _ in 0..2 {
        c.answer(
            "session.summaries",
            json!([{"sessionId":"session","attachedClients":1}]),
        )
        .await;
    }
    finish_stop(&mut c).await;
    assert_eq!(h.answer(3).await["result"], json!({}));
    c.ok(
        &start,
        json!({"loop":{"loopId":"running","state":"running","round":1}}),
    );
    h.finish().await;
}
