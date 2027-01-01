use super::*;

#[path = "schedules/images.rs"]
mod images;

fn started(seq: u64) -> Value {
    json!({"sequence":seq,"create_at":1,"type":"exec","name":"started","data":{
        "turn_id":"turn","request_id":"request","call_id":"a",
        "task_id":"job","description":"build","output_path":""}})
}

fn ended(seq: u64, failed: bool) -> Value {
    json!({"sequence":seq,"create_at":1,"type":"exec","name":"ended","data":{
        "task_id":"job","status":if failed {"failed"} else {"completed"},
        "result":{"content":"exit"}}})
}

fn result(seq: u64, content: Value, failed: bool) -> Value {
    step(
        seq,
        "tool-result",
        json!({"call_event_id":"step-10","results":[
        {"call_id":"a","result":{"content":content,"isError":failed}}]}),
    )
}

#[tokio::test]
async fn replay_keeps_a_detached_command_until_its_exit_on_a_later_page() {
    let (mut h, mut c) = initialized().await;
    let first = begin(&mut h, &mut c, 2).await;
    c.ok(
        &first,
        json!({"through":16,"nextAfter":11,"done":false,
        "events":[turn("turn",9,None),command_call(),started(11)]}),
    );
    let other = step(
        13,
        "tool-call",
        json!({"calls":[
            {"id":"b","name":"exec","input":{"command":"other"}}
        ]}),
    );
    c.answer(
        "session.history",
        json!({"through":16,"nextAfter":13,"done":false,
        "events":[result(12,json!("detached"),false),other]}),
    )
    .await;
    c.answer(
        "session.history",
        json!({"through":16,"nextAfter":14,"done":false,
        "events":[ended(14,true)]}),
    )
    .await;
    let exit = update(&mut h, "tool_call_update").await;
    assert_eq!(
        exit["toolCallId"],
        json!(["main", "request", "a"]).to_string()
    );
    assert_eq!(exit["rawInput"]["command"], "build");
    assert_eq!(exit["status"], "failed");
    assert_eq!(exit["content"][0]["content"]["text"], "exit");
    c.answer(
        "session.history",
        page(
            16,
            json!([ended(15, true), turn("turn", 16, Some("cancelled"))]),
        ),
    )
    .await;
    let cancelled = update(&mut h, "tool_call_update").await;
    assert_eq!(
        cancelled["toolCallId"],
        json!(["main", "request", "b"]).to_string()
    );
    assert_eq!(cancelled["status"], "cancelled");
    c.directory("main").await;
    update(&mut h, "replay_complete").await;
    assert_eq!(
        update(&mut h, "state_update").await["background"],
        json!([])
    );
    assert_eq!(h.frame().await["id"], 2);
    h.finish().await;
}

fn outcome(events: &[Value]) -> (&str, Option<&str>) {
    for e in events {
        let d = &e["data"];
        if e["type"] == "exec" && e["name"] == "ended" {
            return (
                d["status"].as_str().unwrap(),
                d["result"]["content"].as_str(),
            );
        }
        if e["name"] == "tool-result" && !events.iter().any(|x| x["type"] == "exec") {
            let r = &d["results"][0]["result"];
            return (
                if r["isError"] == true {
                    "failed"
                } else {
                    "completed"
                },
                r["content"]
                    .as_str()
                    .or_else(|| r["content"][0]["text"].as_str()),
            );
        }
        if e["type"] == "turn" && e["name"] == "end" && d["status"] != "completed" {
            return (d["status"].as_str().unwrap(), None);
        }
    }
    panic!("no result in {events:?}")
}

async fn read(h: &mut Harness) -> Value {
    let f = h.frame().await;
    eprintln!("received {f}");
    f
}

async fn check(h: &mut Harness, c: &mut Controls, events: &[Value], group: usize, loaded: bool) {
    let id = json!(["main", "request", "a"]).to_string();
    let (status, text) = outcome(events);
    let sentinel_id = json!(["child", "request", "sentinel"]).to_string();
    let mut sentinel = false;
    let mut listed = group == 4;
    let mut reply = (group == 5).then_some(-32002);
    let mut barrier = false;
    let mut waiting = matches!(group, 3 | 5 | 7);
    let mut warnings = if group == 0 {
        vec![
            "An attachment was omitted.",
            "A referenced thread is unavailable.",
        ]
    } else {
        Vec::new()
    };
    let mut done = false;
    let mut running = listed;
    h.request(90, "session/list", json!({})).await;
    loop {
        let request = timeout_at(c.deadline, c.native.recv())
            .await
            .unwrap()
            .unwrap();
        eprintln!("barrier request {request}");
        if group == 2 && request["method"] == "attachment.read" {
            continue;
        }
        assert_eq!(request["method"], "session.list");
        c.ok(&request, json!([]));
        break;
    }
    while !barrier || waiting {
        let f = read(h).await;
        if f["id"] == 90 {
            barrier = true;
            continue;
        }
        if f["id"] == 3 {
            assert!(done);
            assert_eq!(f["error"]["code"], reply.take().unwrap());
            continue;
        }
        if group == 7 && history_complete(&f) {
            waiting = false;
            continue;
        }
        let u = &f["params"]["update"];
        match u["sessionUpdate"].as_str().unwrap() {
            "tool_call_update" => {
                if loaded && u["toolCallId"] == sentinel_id {
                    assert!(done && !sentinel);
                    assert_eq!(u["status"], "completed");
                    sentinel = true;
                    continue;
                }
                assert_eq!(u["toolCallId"], id);
                assert!(!done, "reopened {u}");
                if u["status"] == "in_progress" {
                    running = true;
                }
                if matches!(
                    u["status"].as_str(),
                    Some("completed" | "cancelled" | "failed")
                ) {
                    assert_eq!(u["status"], status);
                    assert_eq!(u["content"][0]["content"]["text"].as_str(), text);
                    if group == 2 {
                        let block = &u["content"][1]["content"];
                        if loaded {
                            assert_eq!(block["data"], "AQID");
                        } else {
                            assert_eq!(
                                block["text"],
                                "[Image omitted: the stored file could not be read.]"
                            );
                        }
                    }
                    done = true;
                }
            }
            "state_update" => {
                if matches!(group, 3 | 5) && u["state"] == "idle" {
                    assert!(done && reply.is_none());
                    waiting = false;
                }
                let items = u["background"].as_array().unwrap();
                assert!(items.len() <= 1);
                if !items.is_empty() {
                    assert_eq!(items[0]["toolCallId"], id);
                    assert!(running && !done);
                } else if listed {
                    assert!(done);
                }
                listed = !items.is_empty();
            }
            "notice" if matches!(group, 3 | 4) => {
                assert_eq!(u["severity"], "warning");
                assert!(u["title"].as_str().unwrap().contains("Reload this session"));
            }
            "notice" => {
                assert_eq!(u["severity"], "warning");
                assert_eq!(u["description"], warnings.pop().unwrap());
            }
            "agent_message_chunk" if matches!(group, 0 | 2 | 6) => {
                assert_eq!(u["content"]["text"], "other")
            }
            _ => panic!("unexpected update {u}"),
        }
    }
    assert_eq!(sentinel, loaded);
    assert!(done && !listed && reply.is_none() && warnings.is_empty());
}

async fn child_read(h: &mut Harness, c: &mut Controls, head: u64) -> Value {
    h.request(3, "session/resume", replay()).await;
    c.answer("session.attach", json!({})).await;
    c.answer(
        "session.branches",
        json!({"defaultBranchId":"child","branches":[
            {"branchId":"main","state":"open","head":11},
            {"branchId":"child","state":"open","head":head,"parentBranchId":"main","branchPoint":8}
        ]}),
    )
    .await;
    c.call("session.history").await
}

async fn schedule(seed: u64, group: usize, bits: usize) {
    let mut pick = choices(seed);
    let failed = bits & 1 != 0;
    let early = bits & 2 != 0;
    let alternate = bits & 4 != 0;
    let events = match group {
        0 | 7 => {
            let mut log = vec![
                started(12),
                result(13, json!("detached"), false),
                ended(14, failed),
            ];
            if early {
                log.swap(1, 2);
                log[1]["sequence"] = json!(13);
                log[2]["sequence"] = json!(14);
            }
            log
        }
        2 => vec![result(
            13,
            json!([{"type":"text","text":"photo"},{"type":"image","source":{
            "type":"file","fileId":"photo","mediaType":"image/png"}}]),
            failed,
        )],
        4 => vec![ended(16, failed)],
        6 => {
            let mut end = turn("turn", 13, Some("cancelled"));
            if failed {
                end["data"] = json!({"turn_id":"turn","status":"failed","error":"interrupted"});
            }
            vec![end]
        }
        _ => vec![result(13, json!("built"), failed)],
    };
    let split = pick(events.len() + 1);
    let overlap = pick(3);
    let hidden = |c: &Controls, seq| {
        let mut event = step(
            seq,
            "tool-use-start",
            json!({"call_id":"hidden","name":"read"}),
        );
        event["data"]["turn_id"] = json!("hidden");
        event["data"]["request_id"] = json!("other");
        eprintln!("main hidden {event}");
        c.event("main", event);
    };
    eprintln!(
        "seed={seed} group={group} bits={bits} split={split} overlap={overlap} events={events:?}"
    );
    let (mut h, mut c) = open(false).await;
    c.event("main", turn("turn", 9, None));
    assert_eq!(read(&mut h).await["params"]["update"]["state"], "running");
    if group != 5 {
        c.event(
            "main",
            if group == 6 {
                step(10, "tool-use-start", json!({"call_id":"a","name":"exec"}))
            } else {
                command_call()
            },
        );
        let f = read(&mut h).await;
        assert_eq!(f["params"]["update"]["status"], "pending");
        assert_eq!(
            f["params"]["update"]["toolCallId"],
            json!(["main", "request", "a"]).to_string()
        );
    }
    if matches!(group, 0 | 1 | 2 | 6) {
        c.event("main", changed("child", 11));
        c.switched("child").await;
        assert_eq!(
            read(&mut h).await["params"]["update"]["stopReason"],
            "error"
        );
        reload_warning(&mut h).await;
    }

    match group {
        0 | 2 | 6 => {
            let receipt = if group == 0 {
                h.prompt(7, "key").await;
                c.unseen().await;
                h.changed(7).await;
                h.reload(&mut c, "child", 8).await;
                h.prompt(7, "key").await;
                c.unseen().await;
                let submit = c.call("session.submit").await;
                let message = input(&submit, "message", 9);
                c.event("child", message.clone());
                c.event("child", terminal("message", 10, "applied"));
                assert_eq!(
                    read(&mut h).await["params"]["update"]["sessionUpdate"],
                    "user_message"
                );
                assert_eq!(read(&mut h).await["result"]["messageId"], "message");
                Some((submit, message))
            } else {
                None
            };
            let head = if receipt.is_some() { 10 } else { 8 };
            let request = child_read(&mut h, &mut c, head).await;
            eprintln!("held history {request}, child head {head}");
            c.event("child", turn("t", head + 1, None));
            let other = |c: &Controls| {
                if let Some((submit, message)) = &receipt {
                    c.ok(submit, warned(inserted(submit, message.clone())));
                }
                c.event("child", delta(head + 2, "text", "other"));
            };
            for (i, e) in events.iter().enumerate() {
                if i == split {
                    other(&c);
                }
                eprintln!("main notice {e}");
                c.event("main", e.clone());
            }
            if split == events.len() {
                other(&c);
            }
            if group != 6 {
                c.event("main", turn("turn", 15, Some("done")));
            }
            c.event("main", turn("hidden", 16, None));
            hidden(&c, 17);
            if group == 2 && early {
                let image = c.call("attachment.read").await;
                if alternate {
                    complete_image(&mut c, &image, "AQID").await;
                    let mut sentinel = result(
                        head + 3,
                        json!([{"type":"image","source":{
                        "type":"file","fileId":"second","mediaType":"image/png"}}]),
                        false,
                    );
                    sentinel["data"]["turn_id"] = json!("t");
                    sentinel["data"]["results"][0]["call_id"] = json!("sentinel");
                    c.event("child", sentinel);
                    let next = c.call("attachment.read").await;
                    assert_eq!(next["params"]["fileId"], "second");
                }
            }
            if group == 0 {
                h.request(88, "session/list", json!({})).await;
                c.answer("session.list", json!([])).await;
                assert_eq!(read(&mut h).await["id"], 88);
            }
            if group == 2 || alternate {
                close_externally(&c);
                assert_eq!(read(&mut h).await["error"]["code"], -32002);
            } else {
                c.reject(&request, "service_reloading");
                assert_eq!(read(&mut h).await["error"]["code"], -32001);
            }
        }
        1 => {
            c.event("main", changed("main", 12));
            let read_back = c.call("session.turn.get").await;
            if alternate {
                c.ok(
                    &read_back,
                    json!({"branchId":"main","through":12,
            "turn":{"turnId":"turn","sequence":9,"ended":false}}),
                );
                c.call("session.history").await;
            }
            if overlap == 0 {
                c.event("child", turn("other", 9, None));
            }
            c.event("main", events[0].clone());
            if overlap == 1 {
                c.event("child", turn("other", 9, None));
            }
            if early {
                c.event("main", turn("turn", 14, Some("done")));
                c.event("main", turn("hidden", 15, None));
                hidden(&c, 16);
            }
            close_externally(&c);
        }
        3 => {
            c.event("main", changed("child", 11));
            let stale = c.call("session.turn.get").await;
            c.event("child", permission(9, "full-access"));
            c.event("main", changed("main", 12));
            let fresh = c.call("session.turn.get").await;
            let cut = if early { 12 } else { 13 };
            eprintln!("snapshot through {cut}");
            c.ok(
                &fresh,
                json!({"branchId":"main","through":cut,
            "turn":{"turnId":"turn","sequence":9,"ended":false}}),
            );
            let mut page_events = vec![command_call(), changed("child", 11), changed("main", 12)];
            if !early {
                page_events.extend(events.clone());
            }
            if alternate {
                c.event("main", events[0].clone());
            }
            if overlap == 0 {
                c.reject(&stale, "service_reloading");
            }
            c.answer("session.history", page(cut, json!(page_events)))
                .await;
            let verify = c.call("session.branches").await;
            if !alternate {
                c.event("main", events[0].clone());
            }
            if overlap == 1 {
                c.reject(&stale, "service_reloading");
            }
            c.ok(
                &verify,
                json!({"defaultBranchId":"main",
                "branches":[{"branchId":"main","state":"open","head":13}]}),
            );
            if overlap == 2 {
                c.reject(&stale, "service_reloading");
            }
            c.event("main", turn("turn", 14, Some("done")));
        }
        4 => {
            c.event("main", started(11));
            c.event("main", result(12, json!("detached"), false));
            c.event("main", turn("turn", 13, Some("done")));
            assert_eq!(
                read(&mut h).await["params"]["update"]["status"],
                "in_progress"
            );
            assert_eq!(
                read(&mut h).await["params"]["update"]["background"]
                    .as_array()
                    .unwrap()
                    .len(),
                1
            );
            assert_eq!(
                read(&mut h).await["params"]["update"]["content"][0]["content"]["text"],
                "detached"
            );
            assert_eq!(read(&mut h).await["params"]["update"]["state"], "idle");
            c.event("main", changed("child", 15));
            let req = c.call("session.turn.get").await;
            if early && alternate {
                c.event("main", events[0].clone());
            }
            c.ok(&req, json!({"branchId":"child","through":0,"turn":null}));
            if early && !alternate {
                c.event("main", events[0].clone());
            }
            c.directory("child").await;
            if !early {
                c.event("main", events[0].clone());
            }
        }
        5 => {
            let read_page = begin(&mut h, &mut c, 3).await;
            if early {
                c.event("main", command_call());
            }
            c.ok(
                &read_page,
                page(
                    13,
                    json!([turn("turn", 9, None), command_call(), events[0]]),
                ),
            );
            let verify = c.call("session.branches").await;
            if !early {
                c.event("main", command_call());
            }
            if alternate {
                c.event("main", events[0].clone());
            }
            c.reject(&verify, "session_closed");
        }
        7 => {
            let cut = if alternate { 13 } else { 14 };
            let req = reconnect_read(&mut c, "fixture", cut).await;
            eprintln!("reconnect {req}, notify from {split}, cut {cut}");
            for e in &events[split.min((cut - 11) as usize)..] {
                c.event("main", e.clone());
            }
            mark_history_end("session");
            c.ok(&req, page(cut, json!(events[..(cut - 11) as usize])));
            assert_eq!(
                read(&mut h).await["params"]["update"]["sessionUpdate"],
                "session_info_update"
            );
        }
        _ => unreachable!(),
    }
    check(
        &mut h,
        &mut c,
        &events,
        group,
        group == 2 && early && alternate,
    )
    .await;
    h.finish().await;
}

#[tokio::test]
async fn tool_notification_schedules() {
    let count = if std::env::var_os("DIM_ACP_EXTENDED_SCHEDULES").is_some() {
        512
    } else {
        64
    };
    let mut seen = [0u8; 8];
    for i in 0..count {
        let group = i % 8;
        let bits = (i / 8) % 8;
        seen[group] |= 1 << bits;
        schedule(3278001 + i as u64, group, bits).await;
    }
    assert_eq!(seen, [255; 8]);
}

async fn close_in_gap(failed: bool, end: bool) {
    let (mut h, mut c) = open(false).await;
    let id = open_command(&mut h, &c).await;
    let _gap = reconnect_read(&mut c, "fixture", 10).await;
    update(&mut h, "session_info_update").await;
    c.event("main", result(13, json!("finished"), failed));
    if end {
        c.event("main", turn("turn", 14, Some("done")));
    }
    close_externally(&c);
    let call = update(&mut h, "tool_call_update").await;
    assert_eq!(call["toolCallId"], id);
    assert_eq!(call["status"], if failed { "failed" } else { "completed" });
    assert_eq!(call["content"][0]["content"]["text"], "finished");
    assert_eq!(update(&mut h, "state_update").await["state"], "idle");
    h.barrier(&mut c, 4).await;
    h.finish().await;
}

#[tokio::test]
async fn reconnect_close_keeps_results_before_history_arrives() {
    close_in_gap(false, false).await;
}

async fn file_result_during_recovery(tracked: bool, image: bool) {
    let (mut h, mut c) = open(false).await;
    c.event("main", turn("turn", 9, None));
    h.state("running").await;
    c.event(
        "main",
        step(
            10,
            "tool-call",
            json!({"calls":[{"id":"a","name":"edit","input":{}}]}),
        ),
    );
    let pending = update(&mut h, "tool_call_update").await;
    let gap = if tracked {
        c.event("main", changed("child", 11));
        c.switched("child").await;
        h.state("idle").await;
        reload_warning(&mut h).await;
        c.frames.send(json!("fixture")).unwrap();
        assert_eq!(c.next_method().await, "reconnected");
        c.answer("session.attach", json!({"sequence":8})).await;
        c.directory("child").await;
        c.call("session.history").await
    } else {
        reconnect_read(&mut c, "fixture", 11).await
    };
    update(&mut h, "session_info_update").await;
    let mut content = vec![json!({"type":"text","text":"edited"})];
    if image {
        content.push(json!({"type":"image","source":{
            "type":"file","fileId":"photo","mediaType":"image/png"
        }}));
    }
    let hunks = "@@ -1 +1 @@\n-old\n+new\n";
    let mut end = result(if tracked { 12 } else { 11 }, json!(content), false);
    end["data"]["results"][0]["result"]["structuredContent"] =
        json!({"fileChange":{"path":"/note","operation":"modify","hunks":hunks}});
    c.event("main", end.clone());
    if image {
        assert!(drain_updates(&mut h, &mut c).await.is_empty());
        close_externally(&c);
    }
    let done = update(&mut h, "tool_call_update").await;
    assert_eq!(done["toolCallId"], pending["toolCallId"]);
    assert_eq!(done["status"], "completed");
    assert_eq!(done["content"][0]["content"]["text"], "edited");
    if image {
        assert_eq!(
            done["content"][1]["content"]["text"],
            "[Image omitted: the stored file could not be read.]"
        );
    }
    let diff = &done["content"][content.len()];
    assert_eq!(diff["type"], "diff");
    assert_eq!(diff["patch"]["format"], "git_patch");
    assert_eq!(
        diff["changes"],
        json!([{"path":"/note","operation":"modify"}])
    );
    assert_eq!(
        diff["patch"]["text"],
        format!("diff --git /note /note\n--- /note\n+++ /note\n{hunks}")
    );
    if !image {
        mark_history_end("session");
        if tracked {
            c.ok(&gap, page(8, json!([])));
        } else {
            c.ok(&gap, page(11, json!([end])));
        }
        h.history_complete().await;
        close_externally(&c);
    }
    let remaining = drain_updates(&mut h, &mut c).await;
    assert!(
        remaining
            .iter()
            .all(|u| u["sessionUpdate"] != "tool_call_update"),
        "{remaining:?}"
    );
    h.finish().await;
}

#[tokio::test]
async fn recovery_sends_the_file_patch_once_before_history_returns() {
    for tracked in [false, true] {
        file_result_during_recovery(tracked, false).await;
    }
}

#[tokio::test]
async fn closing_during_recovery_keeps_the_file_patch_without_the_pending_image() {
    for tracked in [false, true] {
        file_result_during_recovery(tracked, true).await;
    }
}

async fn missed_handoff(failed: bool, during_gap: bool) {
    let (mut h, mut c) = open(false).await;
    c.event("main", turn("turn", 9, None));
    update(&mut h, "state_update").await;
    let mut calls = command_call();
    calls["data"]["calls"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"b","name":"read","input":{"path":"notes"}}));
    c.event("main", calls);
    let id = update(&mut h, "tool_call_update").await["toolCallId"].clone();
    let other = update(&mut h, "tool_call_update").await["toolCallId"].clone();
    c.event("main", changed("child", 11));
    c.switched("child").await;
    update(&mut h, "state_update").await;
    reload_warning(&mut h).await;
    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    c.answer("session.attach", json!({"sequence":8})).await;
    c.directory("child").await;
    let gap = c.call("session.history").await;
    update(&mut h, "session_info_update").await;
    let metadata = json!({"type":"running","taskId":"job"});
    let batch = step(
        13,
        "tool-result",
        json!({"call_event_id":"step-10","results":[
            {"call_id":"a","result":{"content":"background","structuredContent":metadata}},
            {"call_id":"b","result":{"content":"notes","structuredContent":metadata}}
        ]}),
    );
    if during_gap {
        c.event("main", batch.clone());
    }
    mark_history_end("session");
    c.ok(&gap, page(8, json!([])));
    if !during_gap {
        h.history_complete().await;
        c.event("main", batch);
    }
    let handoff = update(&mut h, "tool_call_update").await;
    assert_eq!(handoff["toolCallId"], id);
    assert_eq!(handoff["status"], "in_progress");
    assert_eq!(handoff["content"][0]["content"]["text"], "background");
    let read = update(&mut h, "tool_call_update").await;
    assert_eq!(read["toolCallId"], other);
    assert_eq!(read["status"], "completed");
    let list = update(&mut h, "state_update").await;
    assert_eq!(list["background"].as_array().unwrap().len(), 1);
    assert_eq!(list["background"][0]["toolCallId"], id);
    if during_gap {
        h.history_complete().await;
    }
    c.event("main", ended(14, failed));
    let exit = update(&mut h, "tool_call_update").await;
    assert_eq!(exit["toolCallId"], id);
    assert_eq!(exit["status"], if failed { "failed" } else { "completed" });
    assert_eq!(exit["content"][0]["content"]["text"], "exit");
    assert_eq!(
        update(&mut h, "state_update").await["background"],
        json!([])
    );
    h.barrier(&mut c, 4).await;
    h.finish().await;
}

#[tokio::test]
async fn reconnect_recovers_only_the_exec_handoff_on_another_branch() {
    missed_handoff(true, false).await;
}

async fn complete_image(c: &mut Controls, image: &Value, data: &str) -> Value {
    c.ok(image, json!({"data":data,"eof":false}));
    c.answer("attachment.read", json!({"data":"","eof":true}))
        .await;
    image["params"]["fileId"].clone()
}

async fn release_large_images(cancel: bool, size: usize, early: usize) {
    let (mut h, mut c) = held_images(3).await;
    let mut image = c.call("attachment.read").await;
    images::add_other(&mut h, &mut c).await;
    let history = begin(&mut h, &mut c, 3).await;
    let data = "A".repeat(size);
    let mut events = Vec::new();
    for n in 0..3 {
        let id = format!("old-{n}");
        let mut input = message(&id, 2 * n + 1);
        input["data"]["user"]["content"][0]["text"] = json!(data);
        events.extend([input, terminal(&id, 2 * n + 2, "applied")]);
    }
    let mut ids = Vec::new();
    for _ in 0..early {
        ids.push(complete_image(&mut c, &image, &data).await);
        image = c.call("attachment.read").await;
    }
    c.ok(
        &history,
        json!({"through":8,"events":events,"nextAfter":6,"done":false}),
    );
    for n in 0..2 {
        let old = update(&mut h, "user_message").await;
        assert_eq!(old["messageId"], format!("old-{n}"));
    }
    let next = c.call("session.history").await;
    for seq in 9..12 {
        images::other_event(&c, delta(seq, "text", &data));
    }
    c.frames.send(Value::Null).unwrap();
    assert_eq!(c.next_method().await, "read");
    for _ in early..2 {
        ids.push(complete_image(&mut c, &image, &data).await);
        image = c.call("attachment.read").await;
    }
    if cancel {
        h.cancel_request(3).await;
    } else {
        c.reject(&next, "service_reloading");
    }
    assert_eq!(update(&mut h, "user_message").await["messageId"], "old-2");
    for _ in 9..12 {
        let live = update(&mut h, "agent_message_chunk").await;
        assert_eq!(live["content"]["text"].as_str().unwrap().len(), size);
    }
    let error = h.frame().await;
    assert_eq!(error["id"], 3);
    assert_eq!(error["error"]["code"], if cancel { -32800 } else { -32001 });
    for id in ids {
        let result = update(&mut h, "user_message").await;
        assert_eq!(result["messageId"], id);
        assert_eq!(result["content"][0]["data"].as_str().unwrap().len(), size);
    }
    h.barrier(&mut c, 4).await;
    h.finish().await;
}

#[tokio::test]
async fn cancelled_replay_waits_for_image_capacity() {
    release_large_images(true, 3584 * 1024, 0).await;
}

async fn close_at_handoff(shared: Option<bool>, handoff: bool) {
    let (mut h, mut c) = open(false).await;
    let id = open_command(&mut h, &c).await;
    c.event("main", changed("child", 11));
    let switch = c.call("session.turn.get").await;
    c.event("main", started(12));
    if handoff {
        c.event("main", result(13, json!("background"), false));
    }
    if let Some(shared) = shared {
        h.request(3, "session/close", json!({"sessionId":"session"}))
            .await;
        h.barrier(&mut c, 4).await;
        c.reject(&switch, "busy");
        c.directory("child").await;
        if shared {
            c.clients(2).await;
        } else {
            c.clients(1).await;
            c.clients(1).await;
            for method in ["session.stop", "session.idle", "session.idle"] {
                c.answer(method, json!({})).await;
            }
        }
        assert_eq!(c.next_method().await, "session.detach");
    } else {
        close_externally(&c);
    }
    let command = update(&mut h, "tool_call_update").await;
    assert_eq!(command["toolCallId"], id);
    assert_eq!(command["status"], "in_progress");
    if handoff {
        assert_eq!(command["content"][0]["content"]["text"], "background");
    }
    let idle = update(&mut h, "state_update").await;
    assert_eq!(idle["state"], "idle");
    assert_eq!(idle["background"][0]["toolCallId"], id);
    if shared.is_some() {
        assert_eq!(h.frame().await["id"], 3);
    }
    h.barrier(&mut c, 5).await;
    h.finish().await;
}

#[tokio::test]
async fn close_during_switch_reports_deferred_background_calls() {
    close_at_handoff(Some(true), true).await;
}

fn choices(mut seed: u64) -> impl FnMut(usize) -> usize {
    move |n| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed as usize % n
    }
}

#[tokio::test]
async fn recovery_schedules_close_before_catch_up() {
    for seed in 3278001..3278005 {
        let mut pick = choices(seed);
        let fail = pick(2) == 1;
        let end = pick(2) == 1;
        eprintln!("seed={seed} reconnect, result failed={fail}, turn end={end}, external close");
        close_in_gap(fail, end).await;
    }
}

#[tokio::test]
async fn recovery_schedules_missing_exec_started() {
    for seed in 3278005..3278009 {
        let mut pick = choices(seed);
        let fail = pick(2) == 1;
        let early = pick(2) == 1;
        eprintln!(
            "seed={seed} reconnect on child, handoff during history={early}, exit failed={fail}"
        );
        missed_handoff(fail, early).await;
    }
}

#[tokio::test]
async fn recovery_schedules_image_pressure() {
    let seed = 3278009;
    let mut pick = choices(seed);
    let size = (3420 + pick(500)) * 1024;
    let early = 1 + pick(2);
    eprintln!(
        "seed={seed} hold {early} of two before replaying three frames of {size} bytes, reject page"
    );
    release_large_images(false, size, early).await;
}

#[tokio::test]
async fn recovery_schedules_close_before_switch() {
    for seed in 3278010..3278016 {
        let mut pick = choices(seed);
        let shared = [None, Some(false), Some(true)][pick(3)];
        let handoff = pick(2) == 1;
        eprintln!("seed={seed} switch, exec started, handoff={handoff}, local shared={shared:?}");
        close_at_handoff(shared, handoff).await;
    }
}

async fn drain_updates(h: &mut Harness, c: &mut Controls) -> Vec<Value> {
    h.request(90, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    let mut updates = Vec::new();
    loop {
        let frame = h.frame().await;
        if frame["id"] == 90 {
            return updates;
        }
        assert_eq!(frame["method"], "session/update", "{frame}");
        updates.push(frame["params"]["update"].clone());
    }
}

fn check_outcome(updates: &[Value], id: &Value, events: &[Value]) {
    let (status, text) = outcome(events);
    let results: Vec<_> = updates
        .iter()
        .filter(|u| {
            u["toolCallId"] == *id
                && matches!(
                    u["status"].as_str(),
                    Some("completed" | "failed" | "cancelled")
                )
        })
        .collect();
    assert_eq!(results.len(), 1, "{updates:?}");
    assert_eq!(results[0]["status"], status, "{updates:?}");
    assert_eq!(results[0]["content"][0]["content"]["text"].as_str(), text);
    assert!(
        updates
            .iter()
            .rev()
            .find_map(|u| u["background"].as_array())
            .is_none_or(|tasks| tasks.iter().all(|task| task["toolCallId"] != *id)),
        "{updates:?}"
    );
}

#[derive(Debug, Clone, Copy)]
enum Finish {
    Local,
    External,
    Switch,
    Disconnect,
    Overflow,
    Timeout,
}

fn facts(seed: u64) -> Vec<Value> {
    let mut pick = choices(seed);
    let failed = pick(2) == 0;
    let mut events = vec![turn("turn", 16, Some("done"))];
    if pick(2) == 0 {
        events.insert(0, result(13, json!("built"), failed));
    } else {
        let mut batch = result(14, json!("background"), false);
        batch["data"]["results"][0]["result"]["structuredContent"] =
            json!({"type":"running","taskId":"job"});
        events.insert(0, batch);
        events.insert(pick(3), ended(15, failed));
        events.insert(0, started(12));
    }
    for (i, event) in events.iter_mut().enumerate() {
        event["sequence"] = json!(12 + i);
    }
    events
}

async fn recovery_order(finish: Finish, events: &[Value], split: usize) {
    eprintln!("{finish:?} split={split} events={events:?}");
    if matches!(finish, Finish::Timeout) {
        return close_under_pressure(events).await;
    }
    let switching = matches!(finish, Finish::Switch | Finish::External);
    let (mut h, mut c, id) = if switching {
        let (mut h, c) = open(false).await;
        let id = open_command(&mut h, &c).await;
        (h, c, id)
    } else {
        command_on_previous_branch().await
    };
    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    c.answer(
        "session.attach",
        json!({"sequence":if switching {11} else {8}}),
    )
    .await;
    let directory = c.call("session.branches").await;
    for event in &events[..split] {
        c.event("main", event.clone());
    }
    c.ok(
        &directory,
        json!({"defaultBranchId":"child","branches":[
            {"branchId":"main","state":"open","head":11+split},
            {"branchId":"child","state":"open","head":8}
        ]}),
    );
    let read = c
        .call(if switching {
            "session.turn.get"
        } else {
            "session.history"
        })
        .await;
    assert_eq!(read["params"]["branchId"], "child");
    for event in &events[split..] {
        c.event("main", event.clone());
    }
    let mut updates = drain_updates(&mut h, &mut c).await;
    assert_eq!(
        updates
            .iter()
            .filter(|u| u["sessionUpdate"] == "session_info_update")
            .count(),
        1
    );
    match finish {
        Finish::Switch => {
            c.ok(&read,json!({"branchId":"child","through":8,"turn":{"turnId":"last","sequence":8,"ended":true}}));
            let scan = c.latest_turn_scan(&read, 8).await;
            c.ok(&scan, page(8, json!([])));
            c.directory("child").await;
        }
        Finish::Local => {
            h.request(3, "session/close", json!({"sessionId":"session"}))
                .await;
            updates.extend(drain_updates(&mut h, &mut c).await);
            c.ok(&read, page(8, json!([])));
            c.directory("child").await;
            c.clients(2).await;
            assert_eq!(c.next_method().await, "session.detach");
            loop {
                let f = h.frame().await;
                if f["id"] == 3 {
                    assert!(f["result"].is_object(), "{f}");
                    break;
                }
                updates.push(f["params"]["update"].clone());
            }
        }
        Finish::Disconnect => {
            c.frames.send(json!("fixture")).unwrap();
            assert_eq!(c.next_method().await, "reconnected");
            c.answer("session.attach", json!({"sequence":8})).await;
            c.directory("child").await;
            let retry = c.call("session.history").await;
            assert_eq!(retry["params"]["branchId"], "child");
            c.ok(&retry, page(8, json!([])));
            close_externally(&c);
        }
        Finish::Overflow => {
            c.event("child", turn("t", 9, None));
            let part = "z".repeat(65536);
            for n in 10..=138 {
                c.event("child", delta(n, "text", &part));
            }
            close_externally(&c);
        }
        Finish::External => close_externally(&c),
        Finish::Timeout => unreachable!(),
    }
    updates.extend(drain_updates(&mut h, &mut c).await);
    h.finish().await;
    check_outcome(&updates, &id, events);
}

async fn close_under_pressure(events: &[Value]) {
    let (mut h, mut c, id) = command_on_previous_branch().await;
    c.event("child", turn("t", 9, None));
    h.state("running").await;
    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    c.answer("session.attach", json!({"sequence":217})).await;
    c.directory("child").await;
    let mut read = c.call("session.history").await;
    update(&mut h, "session_info_update").await;
    h.request(3, "session/close", json!({"sessionId":"session"}))
        .await;
    h.barrier(&mut c, 4).await;
    let clock = freeze_backlog_time();
    tokio::time::advance(Duration::from_secs(28)).await;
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
    for event in events {
        c.event("main", event.clone());
    }
    close_externally(&c);
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
    tokio::time::advance(Duration::from_secs(3)).await;
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
    clock.abort();
    tokio::time::resume();
    let mut updates = Vec::new();
    loop {
        let f = h.frame().await;
        if f["id"] == 3 {
            assert_eq!(f["error"]["code"], -32001);
            break;
        }
        if f["params"]["update"]["sessionUpdate"] != "agent_message_chunk" {
            updates.push(f["params"]["update"].clone());
        }
    }
    h.finish().await;
    check_outcome(&updates, &id, events);
    assert_eq!(updates.last().unwrap()["state"], "idle");
}

#[tokio::test]
async fn recovery_history_result_precedes_live_turn_end() {
    let (mut h, mut c) = open(false).await;
    let id = open_command(&mut h, &c).await;
    let gap = reconnect_read(&mut c, "fixture", 11).await;
    update(&mut h, "session_info_update").await;
    c.event("main", turn("turn", 12, Some("done")));
    assert!(drain_updates(&mut h, &mut c).await.is_empty());
    let events = [result(11, json!("built"), false)];
    mark_history_end("session");
    c.ok(&gap, page(11, json!(events)));
    expect_built(&mut h, &id).await;
    h.history_complete().await;
    assert_eq!(h.state("idle").await["stopReason"], "end_turn");
    assert!(drain_updates(&mut h, &mut c).await.is_empty());
    h.finish().await;
}

fn finished_command() -> [Value; 2] {
    [
        result(13, json!("built"), false),
        turn("turn", 14, Some("done")),
    ]
}

#[tokio::test]
async fn recovery_switch_before_turn_end() {
    recovery_order(Finish::Switch, &finished_command(), 1).await;
}

#[tokio::test]
async fn recovery_close_after_default_change() {
    recovery_order(Finish::External, &finished_command(), 2).await;
}

#[tokio::test]
async fn recovery_second_disconnect() {
    recovery_order(Finish::Disconnect, &finished_command(), 0).await;
}

#[tokio::test]
async fn recovery_held_notice_overflow() {
    recovery_order(Finish::Overflow, &finished_command(), 0).await;
}

#[tokio::test]
async fn recovery_external_close_while_waiting_for_capacity() {
    close_under_pressure(&finished_command()[..1]).await;
}

async fn random_recovery(seeds: std::ops::Range<u64>, endings: [Finish; 2]) {
    for seed in seeds {
        let mut pick = choices(seed * 17);
        let finish = endings[pick(2)];
        let events = facts(seed);
        let split = pick(events.len() + 1);
        eprintln!("seed={seed}");
        recovery_order(finish, &events, split).await;
    }
}

#[tokio::test]
async fn recovery_random_switch() {
    random_recovery(3278020..3278028, [Finish::Switch, Finish::External]).await;
}

#[tokio::test]
async fn recovery_random_disconnect() {
    random_recovery(3278028..3278032, [Finish::Disconnect, Finish::Overflow]).await;
}

#[tokio::test]
async fn recovery_random_timeout() {
    random_recovery(3278036..3278038, [Finish::Timeout, Finish::Local]).await;
}

async fn exit_before_batch(failed: bool, during_gap: bool) {
    let (mut h, mut c) = open(false).await;
    c.event("main", turn("turn", 9, None));
    update(&mut h, "state_update").await;
    let mut calls = command_call();
    calls["data"]["calls"][0]["input"]["runInBackground"] = json!(true);
    calls["data"]["calls"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"b","name":"read","input":{"path":"notes"}}));
    c.event("main", calls);
    let id = update(&mut h, "tool_call_update").await["toolCallId"].clone();
    update(&mut h, "tool_call_update").await;
    c.event("main", changed("child", 11));
    c.switched("child").await;
    update(&mut h, "state_update").await;
    reload_warning(&mut h).await;
    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    c.answer("session.attach", json!({"sequence":15})).await;
    c.directory("child").await;
    let gap = c.call("session.history").await;
    update(&mut h, "session_info_update").await;
    if !during_gap {
        mark_history_end("session");
        c.ok(&gap, page(8, json!([])));
        h.history_complete().await;
    }
    let exit = ended(16, failed);
    c.event("main", exit.clone());
    c.event(
        "main",
        step(
            17,
            "tool-completed",
            json!({
                "call_event_id":"step-10","call_id":"b","result":{"content":"notes"}
            }),
        ),
    );
    c.event(
        "main",
        step(
            18,
            "tool-result",
            json!({
                "call_event_id":"step-10","results":[
                    {"call_id":"a","result":{"content":"background","structuredContent":{
                        "type":"running","status":"running","taskId":"job"}}},
                    {"call_id":"b","result":{"content":"notes"}}
                ]
            }),
        ),
    );
    c.event("main", turn("turn", 19, Some("done")));
    if during_gap {
        c.ok(&gap, page(8, json!([])));
    }
    let updates = drain_updates(&mut h, &mut c).await;
    h.finish().await;
    check_outcome(&updates, &id, &[exit]);
    assert!(
        updates
            .iter()
            .all(|u| u["background"].as_array().is_none_or(Vec::is_empty))
    );
}

#[tokio::test]
async fn recovery_exit_before_batch_after_missed_handoff() {
    exit_before_batch(true, false).await;
}

#[tokio::test]
async fn recovery_random_exit_before_batch() {
    for seed in 3278051..3278055 {
        let mut pick = choices(seed);
        eprintln!("seed={seed}");
        exit_before_batch(pick(2) == 0, pick(2) == 0).await;
    }
}

#[tokio::test]
async fn recovery_matches_an_exit_with_the_handoff_found_in_history() {
    for from_history in [true, false] {
        let (mut h, mut c) = open(false).await;
        let id = open_command(&mut h, &c).await;
        let gap = reconnect_read(&mut c, "fixture", 12).await;
        update(&mut h, "session_info_update").await;
        let exit = ended(13, true);
        c.event("main", exit.clone());
        assert!(drain_updates(&mut h, &mut c).await.is_empty());
        if !from_history {
            c.event("main", started(12));
        }
        mark_history_end("session");
        c.ok(&gap, page(12, json!([started(12)])));
        let mut updates = h.updates_before_history_end().await;
        updates.extend(drain_updates(&mut h, &mut c).await);
        h.finish().await;
        check_outcome(&updates, &id, &[exit]);
        assert_eq!(updates.len(), 1, "{updates:?}");
    }
}

#[tokio::test]
async fn discarded_compaction_stop_preserves_the_background_tool_on_disconnect() {
    let (mut h, mut c) = open(false).await;
    c.event("main", compacting(9));
    h.state("running").await;
    h.unkeyed(3, "/compact").await;
    c.call("session.context.compact").await;
    assert!(h.answer(3).await["result"].is_object());
    c.event("main", compacted(10, 9, "completed"));
    h.barrier(&mut c, 4).await;
    h.cancel().await;
    assert!(collect_stops(&mut h, &mut c, 5).await.is_empty());

    c.event("main", turn("turn", 11, None));
    c.event(
        "main",
        step(12, "tool-call", command_call()["data"].clone()),
    );
    let tool = update(&mut h, "tool_call_update").await;
    assert_eq!(tool["status"], "pending");
    let id = &tool["toolCallId"];
    c.event("main", started(13));
    let handoff = update(&mut h, "tool_call_update").await;
    assert_eq!(handoff["toolCallId"], *id);
    assert_eq!(handoff["status"], "in_progress");
    let running = h.state("running").await;
    assert_eq!(running["background"][0]["toolCallId"], *id);

    let gap = reconnect_read(&mut c, "fixture", 14).await;
    update(&mut h, "session_info_update").await;
    mark_history_end("session");
    c.ok(&gap, page(14, json!([turn("turn", 14, Some("done"))])));
    let idle = update(&mut h, "state_update").await;
    assert_eq!(idle["state"], "idle");
    assert_eq!(idle["stopReason"], "error");
    assert_eq!(idle["error"]["message"], "App Server disconnected");
    assert_eq!(idle["background"], running["background"]);
    h.history_complete().await;
    let exit = ended(15, true);
    c.event("main", exit.clone());
    let updates = drain_updates(&mut h, &mut c).await;
    check_outcome(&updates, id, &[exit]);
    assert_eq!(updates.len(), 2);
    assert_eq!(updates[1]["background"], json!([]));
    h.finish().await;
}

#[tokio::test]
async fn switch_back_waits_for_write_history_before_closing_the_turn() {
    for (completed, ended, end_first) in [
        (true, false, false),
        (false, false, false),
        (true, true, false),
        (false, true, false),
        (true, true, true),
        (false, true, true),
    ] {
        let (mut h, mut c) = open(false).await;
        c.event("main", turn("turn", 9, None));
        h.state("running").await;
        let write = step(
            10,
            "tool-call",
            json!({"calls":[{"id":"a","name":"write","input":{}}]}),
        );
        c.event("main", write.clone());
        let pending = update(&mut h, "tool_call_update").await;
        c.frames.send(json!("fixture")).unwrap();
        assert_eq!(c.next_method().await, "reconnected");
        c.answer("session.attach", json!({"sequence":12})).await;
        c.directory("child").await;
        let child = c.call("session.turn.get").await;
        let end_sequence = if end_first { 13 } else { 14 };
        let end = turn("turn", end_sequence, Some("done"));
        let switch = changed("main", if end_first { 14 } else { 13 });
        if end_first {
            c.event("main", end.clone());
        }
        c.event("main", switch.clone());
        let read = c.call("session.turn.get").await;
        assert_eq!(read["params"]["branchId"], "main");
        if !end_first {
            c.event("main", end.clone());
        }
        let before = drain_updates(&mut h, &mut c).await;
        assert!(
            before
                .iter()
                .all(|u| u["toolCallId"] != pending["toolCallId"]),
            "{before:?}"
        );
        let through = if ended { 14 } else { 13 };
        c.ok(
            &read,
            json!({"branchId":"main","through":through,
            "turn":{"sequence":if ended {end_sequence} else {9},"turnId":"turn","ended":ended}}),
        );
        let mut events = vec![write];
        let hunks = "@@ -0,0 +1 @@\n+foreign\n";
        if completed {
            let mut done = result(11, json!("written"), false);
            done["data"]["results"][0]["result"]["structuredContent"] = json!({
                "fileChange":{"path":"/remote/note","operation":"add","hunks":hunks}
            });
            events.push(done);
        }
        events.push(changed("child", 12));
        if ended {
            c.answer("session.history", json!({"turnStart":9})).await;
            events.push(end);
        }
        events.push(switch);
        events.sort_by_key(|event| event["sequence"].as_u64().unwrap());
        c.answer("session.history", page(through, json!(events)))
            .await;
        c.directory("main").await;
        c.ok(&child, json!({"branchId":"child","through":0,"turn":null}));
        c.directory("main").await;
        let mut updates = updates_until(&mut h, |u| u["toolCallId"] == pending["toolCallId"]).await;
        updates.extend(drain_updates(&mut h, &mut c).await);
        let ends: Vec<_> = updates
            .iter()
            .filter(|u| {
                u["toolCallId"] == pending["toolCallId"]
                    && matches!(
                        u["status"].as_str(),
                        Some("completed" | "cancelled" | "failed")
                    )
            })
            .collect();
        assert_eq!(ends.len(), 1, "{updates:?}");
        if completed {
            assert_eq!(ends[0]["status"], "completed");
            let diff = &ends[0]["content"][1];
            assert_eq!(diff["type"], "diff");
            assert!(diff["patch"]["text"].as_str().unwrap().ends_with(hunks));
        } else {
            assert_eq!(ends[0]["status"], "cancelled");
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn owning_history_survives_a_second_disconnect_and_a_third_branch() {
    let (mut h, mut c) = open(false).await;
    let id = open_command(&mut h, &c).await;
    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    c.attach("child").await;
    let child = updates_until(&mut h, |u| u["sessionUpdate"] == "notice").await;
    assert!(
        child.iter().any(|u| u["sessionUpdate"] == "notice"),
        "{child:?}"
    );
    assert!(child.iter().all(|u| u["toolCallId"] != id), "{child:?}");
    c.event("main", changed("main", 12));
    let _read = c.call("session.turn.get").await;
    c.event("main", turn("turn", 13, Some("done")));
    let before = drain_updates(&mut h, &mut c).await;
    assert!(before.iter().all(|u| u["toolCallId"] != id), "{before:?}");
    c.frames.send(json!("replacement")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    c.attach("third").await;
    c.event("third", turn("other", 9, None));
    let third = updates_until(&mut h, |u| u["state"] == "running").await;
    assert!(third.iter().all(|u| u["toolCallId"] != id), "{third:?}");
    c.event("main", changed("main", 15));
    let read = c.call("session.turn.get").await;
    c.ok(
        &read,
        json!({"branchId":"main","through":15,
        "turn":{"turnId":"turn","sequence":13,"ended":true}}),
    );
    c.answer("session.history", json!({"turnStart":9})).await;
    let scan = lookup_page(&mut c, 15).await;
    let before = drain_updates(&mut h, &mut c).await;
    assert!(before.iter().all(|u| u["toolCallId"] != id), "{before:?}");
    c.ok(
        &scan,
        page(
            15,
            json!([
                command_call(),
                turn("turn", 13, Some("done")),
                changed("main", 15)
            ]),
        ),
    );
    c.directory("main").await;
    let mut updates = updates_until(&mut h, |u| u["toolCallId"] == id).await;
    updates.extend(drain_updates(&mut h, &mut c).await);
    let cards: Vec<_> = updates.iter().filter(|u| u["toolCallId"] == id).collect();
    assert_eq!(cards.len(), 1, "{updates:?}");
    assert_eq!(cards[0]["status"], "cancelled");
    h.finish().await;
}

#[tokio::test]
async fn uninterrupted_turn_end_closes_the_tool_before_the_switch_finishes() {
    let (mut h, mut c) = open(false).await;
    let id = open_command(&mut h, &c).await;
    c.event("main", changed("child", 11));
    c.switched("child").await;
    h.state("idle").await;
    reload_warning(&mut h).await;
    c.event("main", changed("main", 12));
    let _read = c.call("session.turn.get").await;
    c.event("main", turn("turn", 13, Some("done")));
    let updates = drain_updates(&mut h, &mut c).await;
    assert_eq!(updates.len(), 1, "{updates:?}");
    assert_eq!(updates[0]["toolCallId"], id);
    assert_eq!(updates[0]["status"], "cancelled");
    h.finish().await;
}

async fn with_command_query() -> (Harness, Controls) {
    let (mut h, mut c) = initialized_with(Daemon::CloseCommands).await;
    let first = begin(&mut h, &mut c, 2).await;
    c.ok(&first, page(8, json!([])));
    c.answer(
        "session.exec.pending",
        json!({"branchId":"main","through":8,"tasks":[]}),
    )
    .await;
    c.directory("main").await;
    h.answer(2).await;
    (h, c)
}

async fn detached_command(query: bool) -> (Harness, Controls, Value) {
    let (mut h, c) = if query {
        with_command_query().await
    } else {
        open(false).await
    };
    let id = open_command(&mut h, &c).await;
    c.event("main", started(11));
    c.event("main", result(12, json!("detached"), false));
    c.event("main", turn("turn", 13, Some("done")));
    assert_eq!(h.state("running").await["background"][0]["toolCallId"], id);
    assert_eq!(h.state("idle").await["background"][0]["toolCallId"], id);
    (h, c, id)
}

async fn replay_child(query: bool) -> (Harness, Controls, Value) {
    let (mut h, mut c, id) = detached_command(query).await;
    c.event("main", changed("child", 14));
    if query {
        c.answer(
            "session.turn.get",
            json!({"branchId":"child","through":8,"turn":null}),
        )
        .await;
        c.answer("session.history", page(8, json!([]))).await;
        c.answer(
            "session.exec.pending",
            json!({"branchId":"child","through":8,"tasks":[]}),
        )
        .await;
        c.directory("child").await;
        update(&mut h, "config_option_update").await;
    } else {
        c.switched("child").await;
    }
    reload_warning(&mut h).await;
    c.event("child", turn("next", 9, None));
    assert_eq!(h.state("running").await["background"][0]["toolCallId"], id);

    h.request(3, "session/resume", replay()).await;
    c.answer("session.attach", json!({})).await;
    c.answer(
        "session.branches",
        json!({"defaultBranchId":"child","branches":[
            {"branchId":"main","state":"open","head":14},
            {"branchId":"child","state":"open","head":9,"parentBranchId":"main","branchPoint":8}
        ]}),
    )
    .await;
    c.answer("session.history", page(9, json!([]))).await;
    let ancestor = c.call("session.history").await;
    assert_eq!(ancestor["params"]["through"], 8);
    c.ok(&ancestor, page(8, json!([])));
    c.answer("session.history", page(9, json!([turn("next", 9, None)])))
        .await;
    if query {
        c.answer(
            "session.exec.pending",
            json!({"branchId":"child","through":9,"tasks":[]}),
        )
        .await;
    }
    c.directory("child").await;
    update(&mut h, "replay_complete").await;
    assert_eq!(
        update(&mut h, "state_update").await["background"],
        json!([])
    );
    assert_eq!(h.frame().await["id"], 3);
    c.event("child", turn("next", 10, Some("done")));
    assert_eq!(
        update(&mut h, "state_update").await["background"],
        json!([])
    );

    (h, c, id)
}

#[tokio::test]
async fn child_replay_hides_later_parent_work_until_its_card_returns() {
    let (mut h, mut c, id) = replay_child(false).await;
    c.event("main", changed("main", 15));
    let read = c.call("session.turn.get").await;
    c.ok(
        &read,
        json!({"branchId":"main","through":15,"turn":{"turnId":"turn","sequence":13,"ended":true}}),
    );
    let scan = c.latest_turn_scan(&read, 15).await;
    c.ok(
        &scan,
        page(15, json!([changed("child", 14), changed("main", 15)])),
    );
    c.directory("main").await;
    let call = update(&mut h, "tool_call_update").await;
    assert_eq!(call["toolCallId"], id);
    assert_eq!(call["status"], "in_progress");
    assert_eq!(call["rawInput"]["command"], "build");
    assert_eq!(
        update(&mut h, "state_update").await["background"][0]["toolCallId"],
        id
    );
    reload_warning(&mut h).await;
    c.event("main", ended(16, false));
    check_outcome(
        &drain_updates(&mut h, &mut c).await,
        &id,
        &[ended(16, false)],
    );
    h.finish().await;
}

#[tokio::test]
async fn return_to_parent_checks_history_for_an_exit_without_a_start() {
    return_after_exit(false).await;
}

#[tokio::test]
async fn return_to_parent_trusts_an_empty_pending_command_list() {
    return_after_exit(true).await;
}

async fn return_after_exit(query: bool) {
    let (mut h, mut c, id) = replay_child(query).await;
    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    c.answer("session.attach", json!({"sequence":18})).await;
    c.directory("main").await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":18,
        "turn":{"turnId":"second","sequence":17,"ended":true}}),
    )
    .await;
    c.answer("session.history", json!({"turnStart":15})).await;
    let mut events = Vec::new();
    if !query {
        events.push(ended(16, false));
    }
    events.extend([turn("second", 17, Some("done")), changed("main", 18)]);
    c.answer("session.history", page(18, json!(events))).await;
    if query {
        c.answer(
            "session.exec.pending",
            json!({"branchId":"main","through":18,"tasks":[]}),
        )
        .await;
    }
    c.directory("main").await;
    let mut updates = updates_until(&mut h, |u| u["sessionUpdate"] == "notice").await;
    c.event("main", turn("third", 19, None));
    updates.extend(drain_updates(&mut h, &mut c).await);
    assert!(
        updates.iter().any(|u| u["state"] == "running"),
        "{updates:?}"
    );
    if query {
        assert!(
            updates
                .iter()
                .all(|u| u["toolCallId"] != id
                    && u["background"].as_array().is_none_or(Vec::is_empty)),
            "{updates:?}"
        );
    } else {
        assert!(
            updates
                .iter()
                .all(|u| u["background"].as_array().is_none_or(Vec::is_empty)),
            "{updates:?}"
        );
        let cards: Vec<_> = updates.iter().filter(|u| u["toolCallId"] == id).collect();
        assert_eq!(cards.len(), 1, "{cards:?}");
        assert_eq!(cards[0]["name"], "exec");
        assert_eq!(cards[0]["rawInput"]["command"], "build");
        check_outcome(&updates, &id, &[ended(16, false)]);
    }
    h.finish().await;
}

#[tokio::test]
async fn aborted_replay_preserves_the_last_background_until_exit() {
    for (partial, exits_during) in [(false, false), (true, false), (true, true)] {
        for cancel in [false, true] {
            let (mut h, mut c, id) = detached_command(false).await;
            let request = if partial {
                let first = begin(&mut h, &mut c, 3).await;
                c.ok(
                    &first,
                    json!({"through":13,"nextAfter":2,"done":false,
                    "events":[message("early",1),terminal("early",2,"applied")]}),
                );
                assert_eq!(update(&mut h, "user_message").await["messageId"], "early");
                c.call("session.history").await
            } else {
                h.request(3, "session/resume", replay()).await;
                c.call("session.attach").await
            };
            let exit = ended(14, false);
            if exits_during {
                c.event("main", exit.clone());
                h.barrier(&mut c, 4).await;
            }
            if cancel {
                h.cancel_request(3).await;
            } else {
                c.reject(&request, "fixture_error");
            }
            assert!(h.answer(3).await["error"].is_object());
            if !exits_during {
                let updates = drain_updates(&mut h, &mut c).await;
                if partial {
                    assert_eq!(updates.len(), 1, "{updates:?}");
                    assert_eq!(updates[0]["toolCallId"], id);
                    assert_eq!(updates[0]["status"], "in_progress");
                    assert_eq!(updates[0]["rawInput"]["command"], "build");
                } else {
                    assert!(updates.is_empty(), "{updates:?}");
                }
                c.event("main", exit.clone());
            }
            let updates = drain_updates(&mut h, &mut c).await;
            assert_eq!(updates.len(), 2, "{updates:?}");
            check_outcome(&updates, &id, &[exit]);
            assert_eq!(
                updates.last().unwrap()["background"],
                json!([]),
                "{updates:?}"
            );
            h.finish().await;
        }
    }
}

#[tokio::test]
async fn partial_replay_failure_respects_the_initial_background() {
    for background in [true, false] {
        let (mut h, mut c) = if background {
            let (mut h, mut c) = initialized().await;
            let first = begin(&mut h, &mut c, 2).await;
            c.ok(
                &first,
                page(
                    13,
                    json!([
                        turn("turn", 9, None),
                        command_call(),
                        started(11),
                        result(12, json!("detached"), false),
                        turn("turn", 13, Some("done"))
                    ]),
                ),
            );
            c.directory("main").await;
            let card = update(&mut h, "tool_call_update").await;
            update(&mut h, "replay_complete").await;
            let idle = update(&mut h, "state_update").await;
            assert_eq!(idle["background"][0]["toolCallId"], card["toolCallId"]);
            assert_eq!(h.frame().await["id"], 2);
            (h, c)
        } else {
            open(false).await
        };
        let first = begin(&mut h, &mut c, 3).await;
        c.ok(
            &first,
            json!({"through":13,"nextAfter":2,"done":false,
            "events":[message("early",1),terminal("early",2,"applied")]}),
        );
        assert_eq!(update(&mut h, "user_message").await["messageId"], "early");
        let tail = c.call("session.history").await;
        c.reject(&tail, "fixture_error");
        assert!(h.answer(3).await["error"].is_object());
        let updates = drain_updates(&mut h, &mut c).await;
        if background {
            assert_eq!(updates.len(), 1, "{updates:?}");
            assert_eq!(updates[0]["status"], "in_progress");
            assert_eq!(
                updates[0]["toolCallId"],
                json!(["main", "request", "a"]).to_string()
            );
        } else {
            assert!(updates.is_empty(), "{updates:?}");
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn close_keeps_the_interrupted_turn_failure() {
    let (mut h, mut c) = open(false).await;
    let id = open_command(&mut h, &c).await;
    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    c.answer("session.attach", json!({"sequence":12})).await;
    c.directory("child").await;
    let _blocked = c.call("session.turn.get").await;
    let mut end = turn("turn", 13, Some("done"));
    end["data"] = json!({"turn_id":"turn","status":"failed","error":"model failed"});
    c.event("main", end);
    c.frames
        .send(json!({"jsonrpc":"2.0","method":"session.closed","params":{"sessionId":"session"}}))
        .unwrap();
    let updates = drain_updates(&mut h, &mut c).await;
    let cards: Vec<_> = updates.iter().filter(|u| u["toolCallId"] == id).collect();
    assert_eq!(cards.len(), 1, "{updates:?}");
    assert_eq!(cards[0]["status"], "failed");
    h.finish().await;
}

#[tokio::test]
async fn empty_pending_snapshot_keeps_a_late_exit_linked() {
    let (mut h, mut c, id) = detached_command(true).await;
    c.event("main", changed("child", 14));
    c.answer(
        "session.turn.get",
        json!({"branchId":"child","through":8,"turn":null}),
    )
    .await;
    c.answer("session.history", page(8, json!([]))).await;
    c.answer(
        "session.exec.pending",
        json!({"branchId":"child","through":8,"tasks":[]}),
    )
    .await;
    c.directory("child").await;
    update(&mut h, "config_option_update").await;
    reload_warning(&mut h).await;
    h.request(
        3,
        "session/resume",
        json!({"sessionId":"session","cwd":"/tmp"}),
    )
    .await;
    c.answer("session.attach", json!({"sequence":17})).await;
    c.directory("main").await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":17,
        "turn":{"sequence":17,"turnId":"next","ended":false}}),
    )
    .await;
    c.answer(
        "session.exec.pending",
        json!({"branchId":"main","through":17,"tasks":[]}),
    )
    .await;
    c.directory("main").await;
    assert_eq!(h.state("running").await["background"], json!([]));
    assert!(h.answer(3).await["result"].is_object());
    let exit = ended(15, true);
    c.event("main", exit.clone());
    let updates = drain_updates(&mut h, &mut c).await;
    check_outcome(&updates, &id, &[exit]);
    assert_eq!(updates.len(), 1, "{updates:?}");
    h.finish().await;
}

async fn lookup_page(c: &mut Controls, through: u64) -> Value {
    let request = c.call("session.history").await;
    if request["params"]["through"] != through {
        c.frames.send(json!({"jsonrpc":"2.0","id":request["id"],"error":{
            "code":-32602,"message":"through is inside an atomic batch","data":{"appError":"invalid_params"}
        }})).unwrap();
    }
    assert_eq!(request["params"]["through"], through, "{request}");
    request
}

#[tokio::test]
async fn cross_turn_recovery_scans_from_the_interrupted_write() {
    for (completed, received_end, resume, oversized) in [
        (true, None, false, false),
        (true, Some("done"), false, false),
        (false, None, false, false),
        (false, Some("done"), false, false),
        (false, None, true, false),
        (true, None, true, false),
        (true, Some("done"), true, false),
        (false, Some("done"), true, false),
        (true, Some("failed"), true, false),
        (false, Some("failed"), true, false),
        (false, None, false, true),
    ] {
        let (mut h, mut c) = open(false).await;
        c.event("main", turn("turn", 9, None));
        h.state("running").await;
        let write = step(
            10,
            "tool-call",
            json!({"calls":[{"id":"a","name":"write","input":{}}]}),
        );
        c.event("main", write.clone());
        let id = update(&mut h, "tool_call_update").await["toolCallId"].clone();
        c.frames.send(json!("fixture")).unwrap();
        assert_eq!(c.next_method().await, "reconnected");
        c.attach("child").await;
        let initial = updates_until(&mut h, |u| u["sessionUpdate"] == "notice").await;
        assert!(initial.iter().all(|u| u["toolCallId"] != id), "{initial:?}");
        if resume {
            h.request(
                3,
                "session/resume",
                json!({"sessionId":"session","cwd":"/tmp"}),
            )
            .await;
            c.answer("session.attach", json!({"sequence":16})).await;
            c.directory("main").await;
        } else {
            c.event("main", changed("main", 14));
        }
        let request = c.call("session.turn.get").await;
        let mut end = turn("turn", 13, Some("done"));
        if received_end == Some("failed") {
            end["data"] = json!({"turn_id":"turn","status":"failed","error":"model failed"});
        }
        if received_end.is_some() {
            c.event("main", end.clone());
        }
        c.ok(&request,json!({"branchId":"main","through":16,"turn":{"turnId":"next","sequence":15,"ended":false}}));
        let retry = c.call("session.history").await;
        assert_eq!(retry["params"]["after"], 15);
        c.ok(&retry, page(16, json!([])));
        let scan = lookup_page(&mut c, 16).await;
        assert_eq!(scan["params"]["after"], 9);
        let hunks = "@@ -0,0 +1 @@\n+saved\n";
        let mut events = vec![write];
        if completed {
            let mut result = result(11, json!("saved"), false);
            result["data"]["results"][0]["result"]["structuredContent"] = json!({
                "fileChange":{"path":"/remote/note","operation":"add","hunks":hunks}});
            events.push(result);
        }
        events.extend([
            changed("child", 12),
            end,
            changed("main", 14),
            turn("next", 15, None),
        ]);
        if oversized {
            c.reject(&scan, "history_too_large");
        } else {
            c.ok(&scan, page(16, json!(events)));
        }
        c.directory("main").await;
        let mut cards = Vec::new();
        if resume {
            loop {
                let frame = h.frame().await;
                if frame["id"] == 3 {
                    assert!(frame["result"].is_object(), "{frame}");
                    break;
                }
                let update = &frame["params"]["update"];
                if update["toolCallId"] == id {
                    cards.push(update.clone());
                }
            }
        } else {
            cards.extend(
                updates_until(&mut h, |u| u["toolCallId"] == id)
                    .await
                    .into_iter()
                    .filter(|u| u["toolCallId"] == id),
            );
        }
        cards.extend(
            drain_updates(&mut h, &mut c)
                .await
                .into_iter()
                .filter(|u| u["toolCallId"] == id),
        );
        assert_eq!(cards.len(), 1, "{cards:?}");
        if completed {
            assert_eq!(cards[0]["status"], "completed");
            assert!(
                cards[0]["content"][1]["patch"]["text"]
                    .as_str()
                    .unwrap()
                    .ends_with(hunks)
            );
        } else if received_end == Some("failed") {
            assert_eq!(cards[0]["status"], "failed");
        } else {
            assert_eq!(cards[0]["status"], "cancelled");
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn partial_replay_recovers_complete_cards_after_a_live_handoff() {
    for cancel in [false, true] {
        let (mut h, mut c) = open(false).await;
        let id = open_command(&mut h, &c).await;
        c.event("main", started(11));
        h.state("running").await;
        c.event(
            "main",
            step(
                12,
                "tool-call",
                json!({"calls":[{"id":"b","name":"read","input":{"path":"notes"}}]}),
            ),
        );
        let foreground = update(&mut h, "tool_call_update").await;
        let first = begin(&mut h, &mut c, 3).await;
        c.ok(
            &first,
            json!({"through":12,"nextAfter":2,"done":false,
            "events":[message("early",1),terminal("early",2,"applied")]}),
        );
        update(&mut h, "user_message").await;
        let tail = c.call("session.history").await;
        c.event("main", result(13, json!("detached"), false));
        h.barrier(&mut c, 4).await;
        if cancel {
            h.cancel_request(3).await;
        } else {
            c.reject(&tail, "fixture_error");
        }
        assert!(h.answer(3).await["error"].is_object());
        let updates = drain_updates(&mut h, &mut c).await;
        let cards: Vec<_> = updates.iter().filter(|u| u["toolCallId"] == id).collect();
        assert_eq!(cards.len(), 1, "{updates:?}");
        assert_eq!(cards[0]["status"], "in_progress");
        assert_eq!(cards[0]["name"], "exec");
        assert_eq!(cards[0]["rawInput"]["command"], "build");
        assert_eq!(cards[0]["content"][0]["content"]["text"], "detached");
        assert!(updates.contains(&foreground), "{updates:?}");
        assert_eq!(updates.len(), 2, "{updates:?}");
        h.finish().await;
    }
}

#[tokio::test]
async fn child_live_resume_and_late_exit_keep_hidden_parent_work_off_screen() {
    for resume in [false, true] {
        let (mut h, mut c, id) = replay_child(false).await;
        if resume {
            h.request(
                4,
                "session/resume",
                json!({"sessionId":"session","cwd":"/tmp"}),
            )
            .await;
            c.answer("session.attach", json!({})).await;
            c.directory("child").await;
            let state = update(&mut h, "state_update").await;
            assert_eq!(state["background"], json!([]));
            assert_eq!(h.frame().await["id"], 4);
        }
        c.event("main", result(15, json!("still detached"), false));
        assert!(drain_updates(&mut h, &mut c).await.is_empty());
        let exit = ended(16, true);
        c.event("main", exit.clone());
        c.event("main", exit.clone());
        let updates = drain_updates(&mut h, &mut c).await;
        check_outcome(&updates, &id, &[exit]);
        assert_eq!(updates.len(), 1, "{updates:?}");
        assert_eq!(updates[0]["name"], "exec");
        assert_eq!(updates[0]["rawInput"]["command"], "build");
        h.finish().await;
    }
}

#[tokio::test]
async fn owning_history_defers_a_missed_turn_boundary_through_child_replay_until_close() {
    let (mut h, mut c) = open(false).await;
    let id = open_command(&mut h, &c).await;
    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    c.attach("child").await;
    let initial = updates_until(&mut h, |u| u["sessionUpdate"] == "notice").await;
    assert!(initial.iter().all(|u| u["toolCallId"] != id), "{initial:?}");
    c.event("main", turn("next", 15, None));
    let updates = drain_updates(&mut h, &mut c).await;
    assert!(updates.iter().all(|u| u["toolCallId"] != id), "{updates:?}");
    h.reload(&mut c, "child", 8).await;
    close_externally(&c);
    let updates = drain_updates(&mut h, &mut c).await;
    let cards: Vec<_> = updates.iter().filter(|u| u["toolCallId"] == id).collect();
    assert_eq!(cards.len(), 1, "{updates:?}");
    assert_eq!(cards[0]["status"], "cancelled");
    h.finish().await;
}

#[tokio::test]
async fn hidden_foreground_result_delivers_only_the_complete_outcome() {
    let (mut h, mut c) = open(false).await;
    let id = open_command(&mut h, &c).await;
    c.event("main", changed("child", 11));
    c.switched("child").await;
    h.state("idle").await;
    reload_warning(&mut h).await;
    h.reload(&mut c, "child", 8).await;
    c.event(
        "main",
        step(
            12,
            "tool-start",
            json!({"call_event_id":"step-10","call_id":"a"}),
        ),
    );
    assert!(drain_updates(&mut h, &mut c).await.is_empty());
    let done = result(13, json!("built"), false);
    c.event("main", done.clone());
    c.event("main", done.clone());
    let updates = drain_updates(&mut h, &mut c).await;
    check_outcome(&updates, &id, &[done]);
    assert_eq!(updates.len(), 1, "{updates:?}");
    assert_eq!(updates[0]["name"], "exec");
    assert_eq!(updates[0]["rawInput"]["command"], "build");
    h.finish().await;
}

#[tokio::test]
async fn reconnect_defers_a_new_turn_until_the_target_history_arrives() {
    let (mut h, mut c) = open(false).await;
    c.event("main", turn("turn", 9, None));
    h.state("running").await;
    let write = step(
        10,
        "tool-call",
        json!({"calls":[{"id":"a","name":"write","input":{}}]}),
    );
    c.event("main", write.clone());
    let id = update(&mut h, "tool_call_update").await["toolCallId"].clone();
    c.event("main", changed("child", 11));
    c.switched("child").await;
    h.state("idle").await;
    reload_warning(&mut h).await;
    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    c.answer("session.attach", json!({"sequence":14})).await;
    let tree = c.call("session.branches").await;
    c.event("main", turn("next", 15, None));
    c.ok(
        &tree,
        json!({"defaultBranchId":"main","branches":[{"branchId":"main","head":16,"state":"open"}]}),
    );
    recovered_write(&mut h, &mut c, &id, write, Recovery::Switch).await;
    h.finish().await;
}

#[tokio::test]
async fn ancestor_display_completion_does_not_finish_a_pending_command() {
    let (mut h, mut c) = initialized_with(Daemon::CloseCommands).await;
    let tree = json!({"defaultBranchId":"child","branches":[
        {"branchId":"main","state":"open","head":14},
        {"branchId":"child","state":"open","head":8,"parentBranchId":"main","branchPoint":13}
    ]});
    let empty = json!({"branchId":"child","through":8,"tasks":[]});
    h.request(
        2,
        "session/resume",
        json!({"sessionId":"session","cwd":"/tmp"}),
    )
    .await;
    c.answer("session.attach", json!({"sequence":8})).await;
    c.answer("session.branches", tree.clone()).await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"child","through":8,"turn":null}),
    )
    .await;
    c.answer("session.history", page(8, json!([]))).await;
    c.answer("session.exec.pending", empty.clone()).await;
    c.answer("session.branches", tree.clone()).await;
    h.state("idle").await;
    assert!(h.answer(2).await["result"].is_object());
    h.request(3, "session/resume", replay()).await;
    c.answer("session.attach", json!({"sequence":8})).await;
    c.answer("session.branches", tree.clone()).await;
    c.answer("session.history", page(8, json!([]))).await;
    let events = [
        turn("turn", 9, None),
        command_call(),
        started(11),
        result(12, json!("detached"), false),
        turn("turn", 13, Some("done")),
    ];
    c.answer("session.history", page(13, json!(events))).await;
    c.answer("session.history", page(8, json!([]))).await;
    c.answer("session.exec.pending", empty).await;
    c.answer("session.branches", tree).await;
    let ancestor = update(&mut h, "tool_call_update").await;
    let id = &ancestor["toolCallId"];
    assert_eq!(ancestor["status"], "completed");
    update(&mut h, "replay_complete").await;
    assert_eq!(h.state("idle").await["background"], json!([]));
    assert!(h.answer(3).await["result"].is_object());
    c.event("main", changed("main", 15));
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":15,"turn":{"turnId":"turn","sequence":13,"ended":true}}),
    )
    .await;
    c.answer("session.history", json!({"turnStart":9})).await;
    c.answer("session.history", page(15, json!(events[1..])))
        .await;
    c.answer(
        "session.exec.pending",
        json!({"branchId":"main","through":15,
        "tasks":[{"eventId":"exec","sequence":11,"startedAt":1,"taskId":"job",
        "turnId":"turn","requestId":"request","callId":"a","description":"build"}]}),
    )
    .await;
    c.directory("main").await;
    let restored = updates_until(&mut h, |u| u["sessionUpdate"] == "notice").await;
    assert!(
        restored
            .iter()
            .any(|u| u["toolCallId"] == *id && u["status"] == "in_progress"),
        "{restored:?}"
    );
    assert!(
        restored
            .iter()
            .any(|u| u["background"][0]["toolCallId"] == *id),
        "{restored:?}"
    );
    c.event("main", ended(16, true));
    check_outcome(&drain_updates(&mut h, &mut c).await, id, &[ended(16, true)]);
    h.finish().await;
}

#[tokio::test]
async fn child_replay_ignores_parent_progress_held_during_history() {
    let (mut h, mut c) = open(false).await;
    let id = open_command(&mut h, &c).await;
    c.event("main", started(11));
    assert_eq!(h.state("running").await["background"][0]["toolCallId"], id);
    c.event("main", changed("child", 12));
    c.switched("child").await;
    assert_eq!(h.state("idle").await["background"][0]["toolCallId"], id);
    reload_warning(&mut h).await;
    h.request(3, "session/resume", replay()).await;
    c.answer("session.attach", json!({})).await;
    c.answer(
        "session.branches",
        json!({"defaultBranchId":"child","branches":[
            {"branchId":"main","state":"open","head":12},
            {"branchId":"child","state":"open","head":8,"parentBranchId":"main","branchPoint":8}
        ]}),
    )
    .await;
    c.answer("session.history", page(8, json!([]))).await;
    c.answer("session.history", page(8, json!([]))).await;
    let child = c.call("session.history").await;
    c.event("main", result(13, json!("detached"), false));
    c.ok(&child, page(8, json!([])));
    c.directory("child").await;
    update(&mut h, "replay_complete").await;
    assert_eq!(
        update(&mut h, "state_update").await["background"],
        json!([])
    );
    assert_eq!(h.frame().await["id"], 3);
    assert!(drain_updates(&mut h, &mut c).await.is_empty());
    h.finish().await;
}

async fn updates_until(h: &mut Harness, done: impl Fn(&Value) -> bool) -> Vec<Value> {
    let mut updates = Vec::new();
    loop {
        let frame = h.frame().await;
        assert_eq!(frame["method"], "session/update", "{frame}");
        let update = &frame["params"]["update"];
        updates.push(update.clone());
        if done(update) {
            return updates;
        }
    }
}

async fn interrupted_write(pair: bool) -> (Harness, Controls, Value, Value) {
    let (mut h, mut c) = open(false).await;
    c.event("main", turn("turn", 9, None));
    h.state("running").await;
    let mut write = step(
        10,
        "tool-call",
        json!({"calls":[{"id":"a","name":"write","input":{}}]}),
    );
    if pair {
        write["data"]["calls"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"c","name":"write","input":{}}));
    }
    c.event("main", write.clone());
    let id = update(&mut h, "tool_call_update").await["toolCallId"].clone();
    if pair {
        assert_eq!(
            update(&mut h, "tool_call_update").await["toolCallId"],
            json!(["main", "request", "c"]).to_string()
        );
    }
    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    c.attach("child").await;
    let initial = updates_until(&mut h, |u| u["sessionUpdate"] == "notice").await;
    assert!(initial.iter().all(|u| u["toolCallId"] != id), "{initial:?}");
    (h, c, id, write)
}

enum Recovery {
    Switch,
    Resume,
    Reconnect,
}

async fn recovered_write(
    h: &mut Harness,
    c: &mut Controls,
    id: &Value,
    write: Value,
    recovery: Recovery,
) {
    if matches!(recovery, Recovery::Switch) {
        c.answer(
            "session.turn.get",
            json!({"branchId":"main","through":16,
        "turn":{"turnId":"next","sequence":15,"ended":false}}),
        )
        .await;
        c.answer("session.history", page(16, json!([]))).await;
    }
    let scan = lookup_page(c, 16).await;
    assert_eq!(scan["params"]["after"], 9);
    let hunks = "@@ -0,0 +1 @@\n+saved\n";
    let mut saved = result(12, json!("saved"), false);
    saved["data"]["results"][0]["result"]["structuredContent"] =
        json!({"fileChange":{"path":"/remote/note","operation":"add","hunks":hunks}});
    c.ok(
        &scan,
        page(
            16,
            json!([
                write,
                changed("child", 11),
                saved,
                changed("main", 13),
                turn("turn", 14, Some("done")),
                turn("next", 15, None)
            ]),
        ),
    );
    if matches!(recovery, Recovery::Switch) {
        c.directory("main").await;
    }
    let mut updates = updates_until(h, |u| u["toolCallId"] == *id).await;
    if matches!(recovery, Recovery::Resume) {
        updates.extend(updates_until(h, |u| u["state"] == "running").await);
        let reply = h.frame().await;
        assert_eq!(reply["id"], 4, "{reply}");
        assert!(reply["result"].is_object());
    }
    updates.extend(drain_updates(h, c).await);
    let cards: Vec<_> = updates.iter().filter(|u| u["toolCallId"] == *id).collect();
    assert_eq!(cards.len(), 1, "{updates:?}");
    assert_eq!(cards[0]["status"], "completed");
    assert!(
        cards[0]["content"][1]["patch"]["text"]
            .as_str()
            .unwrap()
            .ends_with(hunks)
    );
}

#[tokio::test]
async fn failed_resume_waits_for_the_pending_switch_before_settling_the_write() {
    for cancel in [false, true] {
        let (mut h, mut c, id, write) = interrupted_write(false).await;
        h.request(
            3,
            "session/resume",
            json!({"sessionId":"session","cwd":"/tmp"}),
        )
        .await;
        c.answer("session.attach", json!({"sequence":8})).await;
        let tree = c.call("session.branches").await;
        c.event("main", changed("main", 13));
        c.event("main", turn("turn", 14, Some("done")));
        if cancel {
            h.cancel_request(3).await;
        } else {
            c.ok(
                &tree,
                json!({"defaultBranchId":"child",
                "branches":[{"branchId":"child","head":8,"state":"open"}]}),
            );
        }
        assert!(h.answer(3).await["error"].is_object());
        recovered_write(&mut h, &mut c, &id, write, Recovery::Switch).await;
        h.finish().await;
    }
}

#[tokio::test]
async fn unavailable_older_history_releases_prompts_and_retries_on_resume() {
    for resume in [true, false] {
        let (mut h, mut c, id, write) = interrupted_write(false).await;
        c.event("main", changed("main", 13));
        c.answer(
            "session.turn.get",
            json!({"branchId":"main","through":16,
        "turn":{"turnId":"next","sequence":15,"ended":false}}),
        )
        .await;
        let retry = c.call("session.history").await;
        assert_eq!(retry["params"]["after"], 15);
        c.ok(&retry, page(16, json!([])));
        let old = lookup_page(&mut c, 16).await;
        assert_eq!(old["params"]["after"], 9);
        h.unkeyed(3, "queued").await;
        c.event("main", turn("next", 15, None));
        c.reject(&old, "storage_failed");
        c.directory("main").await;
        let updates = updates_until(&mut h, |u| u["state"] == "running").await;
        assert!(updates.iter().all(|u| u["toolCallId"] != id), "{updates:?}");
        let reply = h.frame().await;
        assert_eq!(reply["id"], 3, "{reply}");
        assert_eq!(
            reply["error"]["data"]["code"], "conversation_changed",
            "{reply}"
        );
        assert!(
            drain_updates(&mut h, &mut c)
                .await
                .iter()
                .all(|u| u["toolCallId"] != id)
        );
        if resume {
            h.request(
                4,
                "session/resume",
                json!({"sessionId":"session","cwd":"/tmp"}),
            )
            .await;
        } else {
            c.frames.send(json!("again")).unwrap();
            assert_eq!(c.next_method().await, "reconnected");
        }
        c.answer("session.attach", json!({"sequence":16})).await;
        c.directory("main").await;
        if !resume {
            let gap = c.call("session.history").await;
            assert_eq!(gap["params"]["after"], 16);
            c.ok(&gap, page(16, json!([])));
        }
        recovered_write(
            &mut h,
            &mut c,
            &id,
            write,
            if resume {
                Recovery::Resume
            } else {
                Recovery::Reconnect
            },
        )
        .await;
        h.finish().await;
    }
}

#[tokio::test]
async fn live_tool_image_sends_only_the_result_patch_for_a_visible_card() {
    let (mut h, mut c) = open(false).await;
    let id = open_command(&mut h, &c).await;
    c.event(
        "main",
        result(
            11,
            json!([{"type":"image",
        "source":{"type":"file","fileId":"photo","mediaType":"image/png"}}]),
            false,
        ),
    );
    c.answer("attachment.read", json!({"data":"AQID","eof":false}))
        .await;
    c.answer("attachment.read", json!({"data":"","eof":true}))
        .await;
    let patch = update(&mut h, "tool_call_update").await;
    assert_eq!(
        patch,
        json!({"sessionUpdate":"tool_call_update","toolCallId":id,"status":"completed",
        "content":[{"type":"content","content":{"type":"image","data":"AQID","mimeType":"image/png"}}]})
    );
    h.finish().await;
}

#[tokio::test]
async fn hidden_tool_image_restores_the_card_when_the_read_finishes() {
    let (mut h, mut c) = open(false).await;
    let id = open_command(&mut h, &c).await;
    c.event("main", changed("child", 11));
    c.switched("child").await;
    h.state("idle").await;
    reload_warning(&mut h).await;
    h.reload(&mut c, "child", 8).await;
    c.event(
        "main",
        result(
            12,
            json!([{"type":"image",
            "source":{"type":"file","fileId":"photo","mediaType":"image/png"}}]),
            false,
        ),
    );
    c.answer("attachment.read", json!({"data":"AQID","eof":false}))
        .await;
    c.answer("attachment.read", json!({"data":"","eof":true}))
        .await;
    let card = update(&mut h, "tool_call_update").await;
    assert_eq!(card["toolCallId"], id);
    assert_eq!(card["name"], "exec");
    assert_eq!(card["rawInput"]["command"], "build");
    assert_eq!(card["status"], "completed");
    assert_eq!(card["content"][0]["content"]["data"], "AQID");
    assert!(drain_updates(&mut h, &mut c).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn partial_child_replay_restores_the_parent_before_held_state() {
    for cancel in [false, true] {
        let (mut h, mut c, id) = detached_command(false).await;
        c.event("main", changed("child", 14));
        c.switched("child").await;
        reload_warning(&mut h).await;
        h.request(3, "session/resume", replay()).await;
        c.answer("session.attach", json!({})).await;
        c.answer(
            "session.branches",
            json!({"defaultBranchId":"child","branches":[
                {"branchId":"main","state":"open","head":14},
                {"branchId":"child","state":"open","head":8,"parentBranchId":"main","branchPoint":8}
            ]}),
        )
        .await;
        c.answer("session.history", page(8, json!([]))).await;
        c.answer("session.history", page(8, json!([]))).await;
        c.answer(
            "session.history",
            json!({"through":8,"nextAfter":2,"done":false,
            "events":[message("early",1),terminal("early",2,"applied")]}),
        )
        .await;
        update(&mut h, "user_message").await;
        let tail = c.call("session.history").await;
        c.event("child", turn("next", 9, None));
        h.barrier(&mut c, 4).await;
        if cancel {
            h.cancel_request(3).await;
        } else {
            c.reject(&tail, "storage_failed");
        }
        assert!(h.answer(3).await["error"].is_object());
        let card = update(&mut h, "tool_call_update").await;
        assert_eq!(card["toolCallId"], id);
        assert_eq!(card["status"], "in_progress");
        assert_eq!(card["rawInput"]["command"], "build");
        let running = update(&mut h, "state_update").await;
        assert_eq!(running["state"], "running");
        assert_eq!(running["background"][0]["toolCallId"], id);
        c.event("child", turn("next", 10, Some("done")));
        let idle = update(&mut h, "state_update").await;
        assert_eq!(idle["state"], "idle");
        assert_eq!(idle["background"], running["background"]);
        h.finish().await;
    }
}

async fn switch_with_old_page(partial: bool) -> (Harness, Controls, Value) {
    let (mut h, mut c, id, write) = interrupted_write(partial).await;
    c.event("main", changed("main", 14));
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":16,
        "turn":{"turnId":"next","sequence":15,"ended":false}}),
    )
    .await;
    c.answer("session.history", page(16, json!([]))).await;
    if partial {
        let first = lookup_page(&mut c, 16).await;
        c.ok(
            &first,
            json!({"through":16,"nextAfter":12,"done":false,
            "events":[write,result(11,json!("saved"),false),step(12,"tool-call",
            json!({"calls":[{"id":"b","name":"read","input":{"path":"other"}}]}))]}),
        );
    }
    let failed = lookup_page(&mut c, 16).await;
    assert_eq!(failed["params"]["after"], if partial { 12 } else { 9 });
    c.reject(&failed, "storage_failed");
    c.directory("main").await;
    let mut updates = updates_until(&mut h, |u| u["state"] == "running").await;
    updates.extend(drain_updates(&mut h, &mut c).await);
    let cards: Vec<_> = updates
        .iter()
        .filter(|u| u["sessionUpdate"] == "tool_call_update")
        .collect();
    assert_eq!(cards.len(), usize::from(partial), "{updates:?}");
    if partial {
        assert_eq!(cards[0]["toolCallId"], id);
        assert_eq!(cards[0]["status"], "completed");
        assert_eq!(cards[0]["content"][0]["content"]["text"], "saved");
    }
    (h, c, id)
}

#[tokio::test]
async fn interrupted_lookup_keeps_only_known_outcomes_from_a_partial_page() {
    let (mut h, mut c, _) = switch_with_old_page(true).await;
    h.request(
        4,
        "session/resume",
        json!({"sessionId":"session","cwd":"/tmp"}),
    )
    .await;
    c.answer("session.attach", json!({"sequence":16})).await;
    c.directory("main").await;
    let scan = c.call("session.history").await;
    assert_eq!(scan["params"]["after"], 9);
    let mut done = result(13, json!("retried"), false);
    done["data"]["results"][0]["call_id"] = json!("c");
    c.ok(
        &scan,
        page(
            16,
            json!([
                result(11, json!("saved"), false),
                step(
                    12,
                    "tool-call",
                    json!({"calls":[{"id":"b","name":"read","input":{"path":"other"}}]})
                ),
                done
            ]),
        ),
    );
    let card = update(&mut h, "tool_call_update").await;
    assert_eq!(
        card["toolCallId"],
        json!(["main", "request", "c"]).to_string()
    );
    assert_eq!(card["status"], "completed");
    assert_eq!(card["content"][0]["content"]["text"], "retried");
    assert_eq!(update(&mut h, "state_update").await["state"], "running");
    assert_eq!(h.frame().await["id"], 4);
    assert!(drain_updates(&mut h, &mut c).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn interrupted_lookup_preserves_live_resume_messages_and_turn_end() {
    enum Lookup {
        None,
        Unavailable,
        Recovered,
    }
    for end in [false, true] {
        let mut baseline = None;
        for lookup in [Lookup::None, Lookup::Unavailable, Lookup::Recovered] {
            let retry = !matches!(lookup, Lookup::None);
            let (mut h, mut c, id) = if retry {
                switch_with_old_page(false).await
            } else {
                let (mut h, c) = open(false).await;
                c.event("main", turn("next", 15, None));
                h.state("running").await;
                (h, c, Value::Null)
            };
            h.request(
                4,
                "session/resume",
                json!({"sessionId":"session","cwd":"/tmp"}),
            )
            .await;
            c.answer("session.attach", json!({"sequence":16})).await;
            let tree = c.call("session.branches").await;
            let messages = [
                message("remote", 17),
                terminal("remote", 18, "applied"),
                terminal("remote", 19, "consumed"),
            ];
            for event in &messages {
                c.event("main", event.clone());
            }
            if end {
                c.event("main", turn("next", 20, Some("done")));
            }
            h.barrier(&mut c, 5).await;
            c.ok(&tree,json!({"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":19}]}));
            if retry {
                let old = c.call("session.history").await;
                assert_eq!(old["params"]["after"], 9);
                assert_eq!(old["params"]["through"], 16);
                if matches!(lookup, Lookup::Unavailable) {
                    c.reject(&old, "storage_failed");
                } else {
                    c.ok(&old, page(16, json!([result(11, json!("saved"), false)])));
                }
            }
            let mut updates = Vec::new();
            loop {
                let frame = h.frame().await;
                if frame["id"] == 4 {
                    assert!(frame["result"].is_object(), "{frame}");
                    break;
                }
                updates.push(frame["params"]["update"].clone());
            }
            if matches!(lookup, Lookup::Recovered) {
                assert_eq!(
                    updates
                        .iter()
                        .filter(|u| u["toolCallId"] == id && u["status"] == "completed")
                        .count(),
                    1,
                    "{updates:?}"
                );
                updates.retain(|u| u["toolCallId"] != id);
            }
            assert_eq!(
                updates
                    .iter()
                    .filter(|u| u["messageId"] == "remote" && u.get("content").is_some())
                    .count(),
                1,
                "{updates:?}"
            );
            assert_eq!(
                updates.last().unwrap()["state"],
                if end { "idle" } else { "running" },
                "{updates:?}"
            );
            if let Some(expected) = &baseline {
                assert_eq!(&updates, expected);
            } else {
                baseline = Some(updates);
            }
            h.finish().await;
        }
    }
}

#[tokio::test]
async fn interrupted_lookup_runs_after_the_last_reconnect_page() {
    let (mut h, mut c, id) = switch_with_old_page(false).await;
    c.frames.send(json!("again")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    c.answer("session.attach", json!({"sequence":18})).await;
    c.directory("main").await;
    let first = c.call("session.history").await;
    assert_eq!(first["params"]["after"], 16);
    c.ok(
        &first,
        json!({"through":18,"nextAfter":17,"done":false,"events":[message("new",17)]}),
    );
    let last = c.call("session.history").await;
    assert_eq!(last["params"]["after"], 17);
    assert_eq!(last["params"]["through"], 18);
    c.ok(&last, page(18, json!([terminal("new", 18, "applied")])));
    let old = lookup_page(&mut c, 18).await;
    assert_eq!(old["params"]["after"], 9);
    c.ok(&old, page(18, json!([result(11, json!("saved"), false)])));
    let mut updates = updates_until(&mut h, |u| u["toolCallId"] == id).await;
    updates.extend(drain_updates(&mut h, &mut c).await);
    let mut cards = updates.iter().filter(|u| u["toolCallId"] == id);
    assert_eq!(cards.next().unwrap()["status"], "completed");
    assert!(cards.next().is_none(), "{updates:?}");
    h.finish().await;
}

#[tokio::test]
async fn interrupted_lookup_drops_stale_results_during_live_resume() {
    enum Race {
        Terminal,
        Switch,
        Disconnect,
    }
    for race in [Race::Terminal, Race::Switch, Race::Disconnect] {
        let (mut h, mut c, id) = switch_with_old_page(false).await;
        h.request(
            4,
            "session/resume",
            json!({"sessionId":"session","cwd":"/tmp"}),
        )
        .await;
        c.answer("session.attach", json!({"sequence":16})).await;
        c.directory("main").await;
        let old = lookup_page(&mut c, 16).await;
        assert_eq!(old["params"]["after"], 9);
        if matches!(race, Race::Disconnect) {
            c.frames.send(json!("lost")).unwrap();
            assert_eq!(c.next_method().await, "reconnected");
        } else {
            c.event(
                "main",
                if matches!(race, Race::Switch) {
                    changed("child", 17)
                } else {
                    result(17, json!("live"), true)
                },
            );
            h.barrier(&mut c, 5).await;
            c.ok(&old, page(16, json!([result(11, json!("stale"), false)])));
        }
        let mut updates = Vec::new();
        loop {
            let frame = h.frame().await;
            if frame["id"] == 4 {
                assert_eq!(
                    frame["result"].is_object(),
                    matches!(race, Race::Terminal),
                    "{frame}"
                );
                break;
            }
            updates.push(frame["params"]["update"].clone());
        }
        if !matches!(race, Race::Terminal) {
            if matches!(race, Race::Switch) {
                c.switched("child").await;
            } else {
                c.attach("child").await;
            }
            c.event("child", turn("child-turn", 9, None));
            updates.extend(updates_until(&mut h, |u| u["state"] == "running").await);
            assert!(updates.iter().all(|u| u["toolCallId"] != id), "{updates:?}");
            c.event("main", result(18, json!("live"), true));
            updates.extend(updates_until(&mut h, |u| u["toolCallId"] == id).await);
        }
        updates.extend(drain_updates(&mut h, &mut c).await);
        let cards: Vec<_> = updates.iter().filter(|u| u["toolCallId"] == id).collect();
        assert_eq!(cards.len(), 1, "{updates:?}");
        assert_eq!(cards[0]["status"], "failed", "{updates:?}");
        assert_eq!(cards[0]["content"][0]["content"]["text"], "live");
        h.finish().await;
    }
}

#[tokio::test]
async fn interrupted_lookup_stops_inside_a_batch_on_live_resume() {
    let (mut h, mut c, id) = switch_with_old_page(false).await;
    h.request(
        4,
        "session/resume",
        json!({"sessionId":"session","cwd":"/tmp"}),
    )
    .await;
    c.answer("session.attach", json!({"sequence":20})).await;
    c.answer(
        "session.branches",
        json!({"defaultBranchId":"main","branches":[{"branchId":"main","head":20,"state":"open"}]}),
    )
    .await;
    let old = lookup_page(&mut c, 20).await;
    assert_eq!(old["params"]["after"], 9);
    c.ok(
        &old,
        json!({"through":20,"nextAfter":19,"done":false,"events":[
            turn("next",15,None),message("other",16),terminal("other",17,"applied"),
            result(19,json!("past the delivered position"),false)
        ]}),
    );
    let mut updates = updates_until(&mut h, |u| u["state"] == "running").await;
    let reply = h.frame().await;
    assert_eq!(reply["id"], 4, "{reply}");
    assert!(reply["result"].is_object());
    updates.extend(drain_updates(&mut h, &mut c).await);
    assert!(
        updates
            .iter()
            .all(|u| u["toolCallId"] != id || u["status"] != "completed"),
        "{updates:?}"
    );
    h.finish().await;
}

enum AfterHandoff {
    Exit,
    NoQuery,
    Empty,
    Retry,
    ExitDuringRetry,
}

async fn recover_handoff(outcome: AfterHandoff) {
    let query = matches!(outcome, AfterHandoff::Exit | AfterHandoff::Empty);
    let (mut h, mut c) = if query {
        with_command_query().await
    } else {
        open(false).await
    };
    let id = open_command(&mut h, &c).await;
    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    c.answer("session.attach", json!({"sequence":14})).await;
    c.directory("child").await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"child","through":8,"turn":null}),
    )
    .await;
    c.answer("session.history", page(8, json!([]))).await;
    if query {
        c.answer(
            "session.exec.pending",
            json!({"branchId":"child","through":8,"tasks":[]}),
        )
        .await;
    }
    c.directory("child").await;
    let initial = updates_until(&mut h, |u| u["sessionUpdate"] == "notice").await;
    assert!(initial.iter().all(|u| u["toolCallId"] != id), "{initial:?}");
    c.event("main", changed("main", 17));
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":17,
        "turn":{"turnId":"new","sequence":15,"ended":false}}),
    )
    .await;
    let mut current = vec![changed("main", 17)];
    if matches!(outcome, AfterHandoff::Exit) {
        current.insert(0, ended(16, false));
    }
    c.answer("session.history", page(17, json!(current))).await;
    let mut batch = result(12, json!("detached"), false);
    batch["data"]["results"][0]["result"]["structuredContent"] =
        json!({"type":"running","taskId":"job"});
    let first = lookup_page(&mut c, 17).await;
    assert_eq!(first["params"]["after"], 9);
    let events = json!([
        command_call(),
        started(11),
        batch,
        turn("turn", 13, Some("done")),
        changed("child", 14),
        turn("new", 15, None)
    ]);
    if matches!(outcome, AfterHandoff::Retry | AfterHandoff::ExitDuringRetry) {
        let partial = &events.as_array().unwrap()[..3];
        c.ok(
            &first,
            json!({"through":17,"nextAfter":12,"done":false,"events":partial}),
        );
        let rest = lookup_page(&mut c, 17).await;
        c.reject(&rest, "storage_failed");
    } else {
        c.ok(&first, page(17, events.clone()));
    }
    if query {
        c.answer(
            "session.exec.pending",
            json!({"branchId":"main","through":17,"tasks":[]}),
        )
        .await;
    }
    c.directory("main").await;
    let mut updates = updates_until(&mut h, |u| u["state"] == "running").await;
    updates.extend(drain_updates(&mut h, &mut c).await);
    match outcome {
        AfterHandoff::Exit => check_outcome(&updates, &id, &[ended(16, false)]),
        AfterHandoff::NoQuery => {
            assert!(
                updates
                    .iter()
                    .any(|u| u["toolCallId"] == id && u["status"] == "in_progress"),
                "{updates:?}"
            );
            assert!(
                updates
                    .iter()
                    .any(|u| u["state"] == "running" && u["background"][0]["toolCallId"] == id),
                "{updates:?}"
            );
        }
        AfterHandoff::Empty | AfterHandoff::Retry | AfterHandoff::ExitDuringRetry => {
            assert!(
                updates.iter().all(|u| u["toolCallId"] != id
                    && u["background"].as_array().is_none_or(Vec::is_empty)),
                "{updates:?}"
            );
            if matches!(outcome, AfterHandoff::Retry | AfterHandoff::ExitDuringRetry) {
                h.request(
                    3,
                    "session/resume",
                    json!({"sessionId":"session","cwd":"/tmp"}),
                )
                .await;
                c.answer("session.attach", json!({"sequence":17})).await;
                c.directory("main").await;
                let again = lookup_page(&mut c, 17).await;
                assert_eq!(again["params"]["after"], 9);
                if matches!(outcome, AfterHandoff::ExitDuringRetry) {
                    c.event("main", ended(18, false));
                    h.barrier(&mut c, 5).await;
                }
                c.ok(&again, page(17, events));
                let retry = updates_until(&mut h, |u| u["state"] == "running").await;
                if matches!(outcome, AfterHandoff::ExitDuringRetry) {
                    check_outcome(&retry, &id, &[ended(18, false)]);
                } else {
                    assert_eq!(retry[0]["toolCallId"], id);
                    assert_eq!(retry[0]["status"], "in_progress");
                    assert_eq!(retry.last().unwrap()["background"][0]["toolCallId"], id);
                }
                assert!(h.answer(3).await["result"].is_object());
            }
        }
    }
    if !matches!(outcome, AfterHandoff::Exit | AfterHandoff::ExitDuringRetry) {
        c.event("main", ended(18, false));
        updates.extend(drain_updates(&mut h, &mut c).await);
        check_outcome(&updates, &id, &[ended(18, false)]);
    }
    h.finish().await;
}

#[tokio::test]
async fn recovered_handoff_matches_an_exit_in_the_new_turn() {
    recover_handoff(AfterHandoff::Exit).await;
}

#[tokio::test]
async fn recovered_handoff_stays_running_without_a_pending_query() {
    recover_handoff(AfterHandoff::NoQuery).await;
}

#[tokio::test]
async fn recovered_handoff_keeps_a_late_exit_after_an_empty_pending_query() {
    recover_handoff(AfterHandoff::Empty).await;
}

#[tokio::test]
async fn recovered_handoff_waits_for_a_complete_read_before_listing() {
    recover_handoff(AfterHandoff::Retry).await;
    recover_handoff(AfterHandoff::ExitDuringRetry).await;
}

async fn pending_card_before_held_turn(reconnect: bool) {
    let (mut h, mut c) = if reconnect {
        with_command_query().await
    } else {
        initialized_with(Daemon::CloseCommands).await
    };
    let branch = if reconnect {
        c.frames.send(json!("fixture")).unwrap();
        assert_eq!(c.next_method().await, "reconnected");
        "child"
    } else {
        h.request(
            2,
            "session/resume",
            json!({"sessionId":"session","cwd":"/tmp"}),
        )
        .await;
        "main"
    };
    c.answer("session.attach", json!({"sequence":20})).await;
    c.directory(branch).await;
    c.answer(
        "session.turn.get",
        json!({"branchId":branch,"through":20,"turn":{"turnId":"old","sequence":20,"ended":true}}),
    )
    .await;
    c.answer("session.history", json!({"turnStart":15})).await;
    c.answer(
        "session.history",
        page(20, json!([turn("old", 20, Some("done"))])),
    )
    .await;
    c.answer("session.exec.pending", tasks(branch, 20)).await;
    let verify = c.call("session.branches").await;
    c.event(branch, turn("next", 21, None));
    h.barrier(&mut c, 4).await;
    c.ok(
        &verify,
        json!({"defaultBranchId":branch,"branches":[{"branchId":branch,"head":21,"state":"open"}]}),
    );
    let mut updates = updates_until(&mut h, |u| u["state"] == "running").await;
    if !reconnect {
        let reply = h.frame().await;
        assert_eq!(reply["id"], 2, "{updates:?} {reply}");
        assert!(reply["result"].is_object());
        assert_eq!(updates.len(), 2, "{updates:?}");
    }
    updates.extend(drain_updates(&mut h, &mut c).await);
    let id = json!([branch, "r", "c"]).to_string();
    assert!(
        updates
            .iter()
            .any(|u| u["state"] == "running" && u["background"][0]["toolCallId"] == id),
        "{updates:?}"
    );
    let mut cards = 0;
    for u in &updates {
        if u["toolCallId"] == id {
            assert_eq!(u["status"], "in_progress");
            cards += 1;
        }
        if let Some(list) = u["background"].as_array() {
            assert_eq!(cards, 1, "{updates:?}");
            assert_eq!(list[0]["toolCallId"], id, "{updates:?}");
        }
    }
    assert_eq!(cards, 1, "{updates:?}");
    h.finish().await;
}

#[tokio::test]
async fn pending_card_precedes_held_state_on_first_attach() {
    pending_card_before_held_turn(false).await;
}

#[tokio::test]
async fn pending_card_precedes_held_state_on_reconnect() {
    pending_card_before_held_turn(true).await;
}

#[tokio::test]
async fn stale_attach_cursor_uses_the_directory_for_interrupted_calls() {
    for attached in [json!({}), json!({"sequence":8})] {
        let (mut h, mut c, id) = switch_with_old_page(false).await;
        h.request(
            4,
            "session/resume",
            json!({"sessionId":"session","cwd":"/tmp"}),
        )
        .await;
        c.answer("session.attach", attached).await;
        c.answer(
            "session.branches",
            json!({"defaultBranchId":"main","branches":[{"branchId":"main","head":18,"state":"open"}]}),
        )
        .await;
        let read = lookup_page(&mut c, 18).await;
        c.ok(&read, page(18, json!([result(11, json!("saved"), false)])));
        let card = update(&mut h, "tool_call_update").await;
        assert_eq!(card["toolCallId"], id);
        assert_eq!(card["status"], "completed");
        assert_eq!(card["content"][0]["content"]["text"], "saved");
        assert!(h.answer(4).await["result"].is_object());
        h.finish().await;
    }
}

#[tokio::test]
async fn owning_history_waits_for_main_after_a_buffered_end() {
    for during_switch in [false, true] {
        let (mut h, mut c) = open(false).await;
        c.event("main", turn("turn", 9, None));
        h.state("running").await;
        let write = step(
            10,
            "tool-call",
            json!({"calls":[{"id":"a","name":"write","input":{}}]}),
        );
        c.event("main", write.clone());
        let id = update(&mut h, "tool_call_update").await["toolCallId"].clone();
        c.frames.send(json!("fixture")).unwrap();
        assert_eq!(c.next_method().await, "reconnected");
        c.answer("session.attach", json!({"sequence":12})).await;
        c.directory("child").await;
        let read = c.call("session.turn.get").await;
        let end = turn("turn", 13, Some("done"));
        if during_switch {
            c.event("main", end.clone());
        }
        c.ok(&read, json!({"branchId":"child","through":8,"turn":null}));
        c.answer("session.history", page(8, json!([]))).await;
        c.directory("child").await;
        let mut prior = updates_until(&mut h, |u| u["sessionUpdate"] == "notice").await;
        if !during_switch {
            c.event("main", end.clone());
        }
        prior.extend(drain_updates(&mut h, &mut c).await);
        assert!(prior.iter().all(|u| u["toolCallId"] != id), "{prior:?}");
        c.event("main", changed("main", 14));
        c.answer(
            "session.turn.get",
            json!({"branchId":"main","through":14,
                "turn":{"turnId":"turn","sequence":13,"ended":true}}),
        )
        .await;
        c.answer("session.history", json!({"turnStart":9})).await;
        let scan = lookup_page(&mut c, 14).await;
        assert_eq!(scan["params"]["after"], 9);
        assert!(
            drain_updates(&mut h, &mut c)
                .await
                .iter()
                .all(|u| u["toolCallId"] != id)
        );
        let mut saved = result(11, json!("saved"), false);
        let hunks = "@@ -0,0 +1 @@\n+saved\n";
        saved["data"]["results"][0]["result"]["structuredContent"] =
            json!({"fileChange":{"path":"/remote/note","operation":"add","hunks":hunks}});
        c.ok(
            &scan,
            page(
                14,
                json!([write, saved, changed("child", 12), end, changed("main", 14)]),
            ),
        );
        c.directory("main").await;
        let mut updates = updates_until(&mut h, |u| u["toolCallId"] == id).await;
        updates.extend(drain_updates(&mut h, &mut c).await);
        let mut cards = updates.iter().filter(|u| u["toolCallId"] == id);
        let done = cards.next().unwrap();
        assert_eq!(done["status"], "completed");
        assert!(
            done["content"][1]["patch"]["text"]
                .as_str()
                .unwrap()
                .ends_with(hunks)
        );
        assert!(cards.next().is_none(), "{updates:?}");
        h.finish().await;
    }
}

#[tokio::test]
async fn owning_history_keeps_uninterrupted_off_branch_ends_immediate() {
    let (mut h, mut c) = open(false).await;
    let id = open_command(&mut h, &c).await;
    c.event("main", changed("child", 11));
    c.switched("child").await;
    h.state("idle").await;
    reload_warning(&mut h).await;
    c.event("main", turn("turn", 12, Some("done")));
    assert_eq!(
        drain_updates(&mut h, &mut c).await,
        [json!({
            "sessionUpdate":"tool_call_update","toolCallId":id,"status":"cancelled"
        })]
    );
    h.finish().await;
}

async fn refresh_compaction(after_replay: bool, outcome: Option<&str>) {
    let (mut h, mut c) = open(false).await;
    c.event("main", compacting(10));
    let start = update(&mut h, "compaction_update").await;
    h.state("running").await;
    if after_replay {
        let read = begin(&mut h, &mut c, 3).await;
        c.event("main", changed("child", 11));
        c.reject(&read, "fixture_error");
        let reply = h.frame().await;
        assert_eq!(reply["id"], 3, "{reply}");
        assert!(reply["error"].is_object());
    } else {
        c.event("main", changed("child", 11));
    }
    let child = c.call("session.turn.get").await;
    assert_eq!(child["params"]["branchId"], "child");
    c.event(
        "main",
        json!({"sequence":12,"create_at":1,"id":"config",
        "type":"context","name":"configured","data":{"provider_id":"test","model_id":"model"}}),
    );
    c.event("main", changed("main", 14));
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":14,"turn":null}),
    )
    .await;
    let mut events = Vec::new();
    if let Some(status) = outcome {
        events.extend([compacting(10), compacted(13, 10, status)]);
    }
    events.push(changed("main", 14));
    c.answer("session.history", page(14, json!(events))).await;
    c.directory("main").await;
    c.ok(&child, json!({"branchId":"child","through":0,"turn":null}));
    c.directory("main").await;
    let mut updates = updates_until(&mut h, |u| u["sessionUpdate"] == "compaction_update").await;
    updates.extend(drain_updates(&mut h, &mut c).await);
    let mut ends = updates
        .iter()
        .filter(|u| u["compactionId"] == start["compactionId"]);
    let end = ends.next().unwrap();
    assert_eq!(end["status"], outcome.unwrap_or("cancelled"), "{updates:?}");
    if outcome == Some("failed") {
        assert_eq!(end["error"], "compaction failed");
    }
    assert!(ends.next().is_none(), "{updates:?}");
    h.finish().await;
}

#[tokio::test]
async fn same_branch_refresh_prefers_a_recorded_compaction_outcome() {
    for status in ["completed", "failed"] {
        refresh_compaction(false, Some(status)).await;
    }
}

#[tokio::test]
async fn same_branch_refresh_cancels_a_missing_compaction() {
    refresh_compaction(false, None).await;
}

#[tokio::test]
async fn same_branch_refresh_after_failed_replay_uses_the_known_outcome() {
    refresh_compaction(true, Some("completed")).await;
}

#[tokio::test]
async fn same_branch_refresh_after_failed_replay_cancels_a_missing_compaction() {
    refresh_compaction(true, None).await;
}

async fn pending_compact(h: &mut Harness, c: &mut Controls) -> Value {
    h.unkeyed(3, "/compact").await;
    let compact = c.call("session.context.compact").await;
    assert!(h.answer(3).await["result"]["messageId"].is_string());
    compact
}

async fn replay_during_compact(h: &mut Harness, c: &mut Controls, read: &Value, history: Value) {
    c.ok(read, history);
    c.directory("main").await;
    update(h, "replay_complete").await;
    assert_eq!(update(h, "state_update").await["state"], "running");
    assert_eq!(h.frame().await["id"], 4);
}

async fn finish_compact(mut h: Harness, mut c: Controls, compact: Value, reason: &str) {
    c.ok(
        &compact,
        json!({"status":"skipped","reason":"below_threshold"}),
    );
    assert_eq!(update(&mut h, "state_update").await["stopReason"], reason);
    assert!(drain_updates(&mut h, &mut c).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn replay_waits_for_compact_before_reporting_the_turn_outcome() {
    for (status, reason, live) in [
        ("cancelled", "cancelled", false),
        ("cancelled", "cancelled", true),
        ("done", "end_turn", false),
    ] {
        let (mut h, mut c) = open(false).await;
        let start = turn("a", 9, None);
        c.event("main", start.clone());
        h.state("running").await;
        let compact = pending_compact(&mut h, &mut c).await;
        let read = begin(&mut h, &mut c, 4).await;
        let end = turn("a", 11, Some(status));
        if live {
            c.event("main", interrupt(10));
            c.event("main", end.clone());
            h.barrier(&mut c, 6).await;
        }
        replay_during_compact(
            &mut h,
            &mut c,
            &read,
            page(12, json!([start, interrupt(10), end])),
        )
        .await;
        c.event("main", end);
        finish_compact(h, c, compact, reason).await;
    }
}

#[tokio::test]
async fn same_branch_refresh_keeps_the_turn_outcome_until_compact_answers() {
    for replayed in [false, true] {
        let (mut h, mut c) = open(false).await;
        let start = turn("a", 9, None);
        c.event("main", start.clone());
        h.state("running").await;
        let compact = pending_compact(&mut h, &mut c).await;
        let end = turn("a", 10, Some("cancelled"));
        if replayed {
            let read = begin(&mut h, &mut c, 4).await;
            replay_during_compact(&mut h, &mut c, &read, page(10, json!([start, end]))).await;
        } else {
            c.event("main", end);
            assert!(drain_updates(&mut h, &mut c).await.is_empty());
        }
        c.event("main", changed("child", 12));
        let child = c.call("session.turn.get").await;
        c.event("main", configured_event(13, "test", "model"));
        c.event("main", changed("main", 14));
        c.answer(
            "session.turn.get",
            json!({"branchId":"main","through":14,"turn":null}),
        )
        .await;
        c.answer("session.history", page(14, json!([changed("main", 14)])))
            .await;
        c.directory("main").await;
        c.ok(&child, json!({"branchId":"child","through":0,"turn":null}));
        c.directory("main").await;
        let updates = updates_until(&mut h, |u| u["sessionUpdate"] == "notice").await;
        assert!(updates.iter().all(|u| u["state"] != "idle"), "{updates:?}");
        finish_compact(h, c, compact, "cancelled").await;
    }
}

#[tokio::test]
async fn replay_excludes_cancellation_reported_before_compact() {
    let (mut h, mut c) = open(false).await;
    let events = [turn("a", 9, None), turn("a", 10, Some("cancelled"))];
    for event in &events {
        c.event("main", event.clone());
    }
    h.state("running").await;
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    let compact = pending_compact(&mut h, &mut c).await;
    h.state("running").await;
    let read = begin(&mut h, &mut c, 4).await;
    replay_during_compact(&mut h, &mut c, &read, page(11, json!(events))).await;
    finish_compact(h, c, compact, "end_turn").await;
}

#[tokio::test]
async fn replay_combines_turns_until_compact_and_the_last_turn_finish() {
    for running in [false, true] {
        let (mut h, mut c) = open(false).await;
        let start = turn("a", 9, None);
        c.event("main", start.clone());
        h.state("running").await;
        let compact = pending_compact(&mut h, &mut c).await;
        let read = begin(&mut h, &mut c, 4).await;
        let mut events = vec![start, turn("a", 10, Some("cancelled")), turn("b", 11, None)];
        let end = turn("b", 12, Some("done"));
        if !running {
            events.push(end.clone());
        }
        replay_during_compact(
            &mut h,
            &mut c,
            &read,
            page(if running { 11 } else { 12 }, json!(events)),
        )
        .await;
        if running {
            c.ok(
                &compact,
                json!({"status":"skipped","reason":"below_threshold"}),
            );
            assert!(drain_updates(&mut h, &mut c).await.is_empty());
            c.event("main", end);
            assert_eq!(h.state("idle").await["stopReason"], "cancelled");
            assert!(drain_updates(&mut h, &mut c).await.is_empty());
            h.finish().await;
        } else {
            finish_compact(h, c, compact, "cancelled").await;
        }
    }
}

#[tokio::test]
async fn interrupted_replay_keeps_cancellation_while_compact_is_pending() {
    for cancel in [false, true] {
        let (mut h, mut c) = open(false).await;
        c.event("main", turn("a", 9, None));
        h.state("running").await;
        let compact = pending_compact(&mut h, &mut c).await;
        c.event("main", turn("a", 10, Some("cancelled")));
        assert!(drain_updates(&mut h, &mut c).await.is_empty());
        let read = begin(&mut h, &mut c, 4).await;
        if cancel {
            h.cancel_request(4).await;
        } else {
            c.reject(&read, "failed");
        }
        let reply = h.frame().await;
        assert_eq!(reply["id"], 4);
        assert!(reply["error"].is_object());
        finish_compact(h, c, compact, "cancelled").await;
    }
}

#[tokio::test]
async fn live_foreground_compact_overlaps_one_or_two_turns() {
    for spans_two in [false, true] {
        let (mut h, mut c) = open(false).await;
        c.event("main", turn("a", 9, None));
        h.state("running").await;
        let compact = pending_compact(&mut h, &mut c).await;
        if spans_two {
            c.event("main", turn("a", 10, Some("cancelled")));
            c.event("main", turn("b", 11, None));
            assert!(drain_updates(&mut h, &mut c).await.is_empty());
        }
        c.ok(
            &compact,
            json!({"status":"skipped","reason":"below_threshold"}),
        );
        assert!(drain_updates(&mut h, &mut c).await.is_empty());
        c.event(
            "main",
            if spans_two {
                turn("b", 13, Some("done"))
            } else {
                turn("a", 13, Some("cancelled"))
            },
        );
        assert_eq!(h.state("idle").await["stopReason"], "cancelled");
        assert!(drain_updates(&mut h, &mut c).await.is_empty());
        h.finish().await;
    }
}

async fn replay_after_compact_reply(ended_in_history: bool) {
    let (mut h, mut c) = open(false).await;
    let start = turn("a", 9, None);
    c.event("main", start.clone());
    h.state("running").await;
    let compact = pending_compact(&mut h, &mut c).await;
    let read = begin(&mut h, &mut c, 4).await;
    let mut events = vec![start, turn("a", 10, Some("cancelled")), turn("b", 11, None)];
    replay_during_compact(&mut h, &mut c, &read, page(11, json!(events))).await;
    c.ok(
        &compact,
        json!({"status":"skipped","reason":"below_threshold"}),
    );
    assert!(drain_updates(&mut h, &mut c).await.is_empty());

    let read = begin(&mut h, &mut c, 5).await;
    events.push(model_start("b", 12));
    let end = turn("b", 13, Some("done"));
    if ended_in_history {
        events.push(end.clone());
    }
    c.ok(
        &read,
        page(if ended_in_history { 13 } else { 12 }, json!(events)),
    );
    c.directory("main").await;
    update(&mut h, "replay_complete").await;
    if !ended_in_history {
        assert_eq!(update(&mut h, "state_update").await["state"], "running");
        assert_eq!(h.frame().await["id"], 5);
        c.event("main", end);
    }
    let idle = update(&mut h, "state_update").await;
    assert_eq!(idle["state"], "idle");
    assert_eq!(idle["stopReason"], "cancelled");
    if ended_in_history {
        assert_eq!(h.frame().await["id"], 5);
    }
    assert!(drain_updates(&mut h, &mut c).await.is_empty());

    c.event("main", turn("c", 14, None));
    assert_eq!(update(&mut h, "state_update").await["state"], "running");
    c.event("main", turn("c", 15, Some("done")));
    assert_eq!(
        update(&mut h, "state_update").await["stopReason"],
        "end_turn"
    );
    assert!(drain_updates(&mut h, &mut c).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn second_replay_reports_deferred_cancellation_when_the_next_turn_ended() {
    replay_after_compact_reply(true).await;
}

#[tokio::test]
async fn second_replay_preserves_deferred_cancellation_until_the_next_turn_ends() {
    replay_after_compact_reply(false).await;
}

#[tokio::test]
async fn compact_cancelled_during_replay_only_affects_the_first_idle() {
    let (mut h, mut c) = open(false).await;
    let start = turn("a", 9, None);
    c.event("main", start.clone());
    h.state("running").await;
    let compact = pending_compact(&mut h, &mut c).await;
    let read = begin(&mut h, &mut c, 4).await;
    c.reject(&compact, "compaction_cancelled");
    assert!(drain_updates(&mut h, &mut c).await.is_empty());

    let mut failure = turn("b", 12, Some("failed"));
    failure["data"] = json!({"turn_id":"b","status":"failed","error":"failed b"});
    let history = [
        start,
        turn("a", 10, Some("done")),
        turn("b", 11, None),
        failure,
    ];
    c.ok(&read, page(13, json!(history)));
    c.directory("main").await;
    update(&mut h, "replay_complete").await;
    assert_eq!(
        update(&mut h, "state_update").await["stopReason"],
        "cancelled"
    );
    assert_eq!(update(&mut h, "state_update").await["state"], "running");
    let idle = update(&mut h, "state_update").await;
    assert_eq!(idle["stopReason"], "error");
    assert_eq!(idle["error"]["message"], "failed b");
    assert_eq!(h.frame().await["id"], 4);
    assert!(drain_updates(&mut h, &mut c).await.is_empty());
    h.finish().await;
}
