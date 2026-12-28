use super::*;

fn started(seq: u64) -> Value {
    json!({"sequence":seq,"create_at":1,"type":"exec","name":"started","data":{
        "turn_id":"turn","request_id":"request","call_id":"a","task_id":"job","description":"build","output_path":""}})
}

fn ended(seq: u64, failed: bool) -> Value {
    json!({"sequence":seq,"create_at":1,"type":"exec","name":"ended","data":{
        "task_id":"job","status":if failed {"failed"} else {"completed"},"result":{"content":"exit"}}})
}

fn result(seq: u64, content: Value, failed: bool) -> Value {
    step(
        seq,
        "tool-result",
        json!({"call_event_id":"step-10","results":[
        {"call_id":"a","result":{"content":content,"isError":failed}}]}),
    )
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

async fn check(
    h: &mut Harness,
    c: &mut Controls,
    events: &[Value],
    mut listed: bool,
    mut reply: Option<i64>,
    image: bool,
) {
    let id = json!(["main", "request", "a"]).to_string();
    let (status, text) = outcome(events);
    let mut done = false;
    let mut running = listed;
    h.request(90, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    loop {
        let f = read(h).await;
        if f["id"] == 90 {
            break;
        }
        if f["id"] == 3 {
            assert_eq!(f["error"]["code"], reply.take().unwrap());
            continue;
        }
        let u = &f["params"]["update"];
        match u["sessionUpdate"].as_str().unwrap() {
            "tool_call_update" => {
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
                    if image {
                        let block = &u["content"][1]["content"];
                        assert!(
                            block["data"] == "AQID"
                                || block["text"]
                                    == "[Image omitted: the stored file could not be read.]"
                        );
                    }
                    done = true;
                }
            }
            "state_update" => {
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
            "session_info_update" | "config_option_update" => {}
            _ => panic!("unexpected update {u}"),
        }
    }
    assert!(done && !listed && reply.is_none());
}

async fn child_read(h: &mut Harness, c: &mut Controls) -> Value {
    h.request(3, "session/resume", replay()).await;
    c.answer("session.attach", json!({})).await;
    c.answer(
        "session.branches",
        json!({"defaultBranchId":"child","branches":[
            {"branchId":"main","state":"open","head":11},
            {"branchId":"child","state":"open","head":8,"parentBranchId":"main","branchPoint":8}
        ]}),
    )
    .await;
    c.call("session.history").await
}

async fn schedule(seed: u64, group: usize, bits: usize) {
    let mut rng = seed;
    let mut pick = |n: usize| {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng as usize % n
    };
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
    eprintln!("seed={seed} group={group} bits={bits} split={split} events={events:?}");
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
    }
    let mut reply = None;
    match group {
        0 | 2 | 6 => {
            let request = child_read(&mut h, &mut c).await;
            for e in &events {
                c.event("main", e.clone());
            }
            if group != 6 {
                c.event("main", turn("turn", 15, Some("done")));
                c.event("main", turn("hidden", 16, None));
                c.event(
                    "main",
                    step(
                        17,
                        "tool-use-start",
                        json!({"call_id":"hidden","name":"read","turn_id":"hidden"}),
                    ),
                );
            }
            if group == 2 && early {
                let image = c.call("attachment.read").await;
                if alternate {
                    c.ok(&image, json!({"data":"AQID","eof":true}));
                }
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
            let _read = c.call("session.turn.get").await;
            c.event("main", events[0].clone());
            if early {
                c.event("main", turn("turn", 14, Some("done")));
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
            c.ok(&fresh,json!({"branchId":"main","through":cut,"turn":{"turnId":"turn","sequence":9,"ended":false}}));
            let mut page_events = vec![command_call(), changed("child", 11), changed("main", 12)];
            if !early {
                page_events.extend(events.clone());
            }
            c.answer("session.history", page(cut, json!(page_events)))
                .await;
            let verify = c.call("session.branches").await;
            c.event("main", events[0].clone());
            c.ok(&verify,json!({"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":13}]}));
            c.reject(&stale, "service_reloading");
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
            if early {
                c.event("main", events[0].clone());
            }
            c.ok(&req, json!({"branchId":"child","through":0,"turn":null}));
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
            reply = Some(-32002);
        }
        7 => {
            let req = reconnect_read(&mut c, "fixture", 14).await;
            eprintln!("reconnect {req}, notify from {split}, cut 14");
            for e in &events[split..] {
                c.event("main", e.clone());
            }
            c.ok(&req, page(14, json!(events)));
            assert_eq!(
                read(&mut h).await["params"]["update"]["sessionUpdate"],
                "session_info_update"
            );
        }
        _ => unreachable!(),
    }
    check(&mut h, &mut c, &events, group == 4, reply, group == 2).await;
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
