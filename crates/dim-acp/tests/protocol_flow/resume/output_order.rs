use super::*;

async fn session(v2: bool, agent: Option<&str>) -> (Harness, Controls) {
    let (mut h, mut c) = if v2 {
        initialized().await
    } else {
        let (mut h, c) = start(Daemon::Script).await;
        h.initialize(1, json!({"protocolVersion":1,"clientCapabilities":{}}))
            .await;
        (h, c)
    };
    let params = if v2 {
        json!({"cwd":"/tmp"})
    } else {
        json!({"cwd":"/tmp","mcpServers":[]})
    };
    h.request(2, "session/new", params).await;
    c.answer("session.create", json!({"sessionId":"session"}))
        .await;
    c.answer("session.attach", json!({"sequence":8,"agentId":agent}))
        .await;
    if v2 {
        c.directory("main").await;
        let read = c.call("session.history").await;
        c.ok(&read, page(8, json!([])));
        if read["params"]["after"].is_null() {
            c.answer(
                "session.turn.get",
                json!({"branchId":"main","through":8,"turn":null,"output":null}),
            )
            .await;
        }
    } else {
        v1_attach(&mut c, 8, false, &[]).await;
    }
    assert_eq!(h.reply(2).await["result"]["sessionId"], "session");
    (h, c)
}

fn start_request(c: &Controls) -> [Value; 2] {
    let mut start = model_start("t", 10);
    start["data"]["request_id"] = json!("r");
    let events = [turn("t", 9, None), start];
    for event in &events {
        c.event("main", event.clone());
    }
    events
}

fn progress(
    c: &Controls,
    text: &str,
    offset: usize,
    thinking: &str,
    published: usize,
    extra: Value,
) {
    let mut params = json!({
        "sessionId":"session","branchId":"main","requestId":"r",
        "text":text,"textOffset":offset,"thinking":thinking,"thinkingOffset":published
    });
    params
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    c.frames
        .send(json!({"jsonrpc":"2.0","method":"session.model.progress","params":params}))
        .unwrap();
}

async fn chunks(h: &mut Harness, c: &Controls, revision: u64) -> Vec<(bool, char)> {
    let title = format!("marker-{revision}");
    if revision != 0 {
        c.frames
            .send(json!({"jsonrpc":"2.0","method":"session.notice","params":{
                "sessionId":"session","source":"SessionStore","kind":"title",
                "data":{"titleRevision":revision,"title":title}
            }}))
            .unwrap();
    }
    read_chunks(h, |u| {
        (revision == 0 && u["sessionUpdate"] == "state_update" && u["state"] == "idle")
            || (u["sessionUpdate"] == "session_info_update" && u["title"] == title)
    })
    .await
}

async fn read_chunks(h: &mut Harness, done: impl Fn(&Value) -> bool) -> Vec<(bool, char)> {
    let mut output = Vec::new();
    loop {
        let frame = h.frame().await;
        let u = &frame["params"]["update"];
        match u["sessionUpdate"].as_str() {
            Some("tool_call" | "tool_call_update")
                if u["rawInput"]["text"] == "tool" && u["status"] == "pending" =>
            {
                output.push((false, '⚒'));
            }
            Some("agent_thought_chunk" | "agent_message_chunk") => {
                let thinking = u["sessionUpdate"] == "agent_thought_chunk";
                output.extend(
                    u["content"]["text"]
                        .as_str()
                        .unwrap()
                        .chars()
                        .map(|ch| (thinking, ch)),
                );
            }
            _ => {}
        }
        if done(u) {
            return output;
        }
    }
}

#[tokio::test]
async fn the_latest_preview_follows_received_thinking_across_offsets_and_deltas() {
    for v2 in [false, true] {
        let (mut h, c) = session(v2, None).await;
        start_request(&c);
        progress(&c, "a", 0, "", 0, json!({}));
        assert_eq!(chunks(&mut h, &c, 1).await, [(false, 'a')]);
        progress(&c, "ab", 0, "思", 0, json!({"textAfterSequence":12}));
        progress(
            &c,
            "abc",
            0,
            "",
            1,
            json!({"textAfterSequence":13,"thinkingBaseLength":2,"thinkingDelta":"🌳"}),
        );
        c.event("main", delta(11, "text", "a"));
        c.event("main", delta(12, "thinking", "思考"));
        assert_eq!(chunks(&mut h, &c, 2).await, [(true, '思'), (true, '考')]);
        c.event("main", delta(13, "thinking", "🌳"));
        assert_eq!(
            chunks(&mut h, &c, 3).await,
            [(true, '🌳'), (false, 'b'), (false, 'c')]
        );
        progress(&c, "d", 3, "", 4, json!({"textAfterSequence":15}));
        c.event("main", delta(14, "text", "bc"));
        c.event("main", delta(15, "thinking", "🌙"));
        assert_eq!(chunks(&mut h, &c, 4).await, [(true, '🌙'), (false, 'd')]);
        c.event("main", delta(16, "text", "d"));
        assert!(chunks(&mut h, &c, 5).await.is_empty());
        h.finish().await;
    }
}

#[tokio::test]
async fn external_sessions_keep_streaming_before_the_final_batch() {
    for v2 in [false, true] {
        let (mut h, c) = session(v2, Some("external:fixture")).await;
        start_request(&c);
        progress(&c, "a", 0, "b", 0, json!({}));
        assert_eq!(chunks(&mut h, &c, 1).await, [(false, 'a')]);
        h.finish().await;
    }
}

#[tokio::test]
async fn a_legacy_preview_with_thinking_streams_without_a_sequence() {
    for v2 in [false, true] {
        let (mut h, c) = session(v2, None).await;
        start_request(&c);
        progress(&c, "a", 0, "b", 0, json!({}));
        assert_eq!(chunks(&mut h, &c, 1).await, [(false, 'a')]);
        h.finish().await;
    }
}

#[tokio::test]
async fn a_preview_without_request_history_waits_for_the_branch_sequence() {
    for v2 in [false, true] {
        let (mut h, c) = session(v2, None).await;
        c.event("main", turn("t", 9, None));
        progress(&c, "a", 0, "", 0, json!({"textAfterSequence":10}));
        assert!(chunks(&mut h, &c, 1).await.is_empty());
        c.event("main", tool_use(10));
        assert_eq!(chunks(&mut h, &c, 2).await, [(false, '⚒'), (false, 'a')]);
        h.finish().await;
    }
}

#[tokio::test]
async fn an_interrupted_preview_cannot_escape_when_thinking_arrives() {
    for v2 in [false, true] {
        let (mut h, c) = session(v2, None).await;
        start_request(&c);
        progress(&c, "a", 0, "b", 0, json!({"textAfterSequence":12}));
        c.event("main", interrupt(11));
        c.event("main", delta(12, "thinking", "b"));
        assert_eq!(chunks(&mut h, &c, 1).await, [(true, 'b')]);
        c.event("main", delta(13, "text", "a"));
        c.event("main", turn("t", 14, Some("cancelled")));
        assert_eq!(chunks(&mut h, &c, 2).await, [(false, 'a')]);
        h.finish().await;
    }
}

fn tool_use(seq: u64) -> Value {
    json!({"id":seq.to_string(),"sequence":seq,"create_at":1,"type":"step","name":"tool-use",
        "data":{"request_id":"r","turn_id":"t","call":{"id":"c","name":"echo","input":{"text":"tool"}}}})
}

fn stored_order(events: &[Value]) -> Vec<(bool, char)> {
    events
        .iter()
        .flat_map(|event| {
            let thought = event["name"] == "thinking";
            let content = if event["name"] == "tool-use" {
                "⚒"
            } else {
                event["data"]["delta"].as_str().unwrap_or_default()
            };
            content.chars().map(move |ch| (thought, ch))
        })
        .collect()
}

async fn reconnect_v1(c: &mut Controls, window: &[Value], texts: usize, thoughts: usize) {
    let head = window.last().unwrap()["sequence"].as_u64().unwrap();
    c.frames.send(json!("fixture")).unwrap();
    c.answer("session.attach", json!({"sequence":head})).await;
    c.directory("main").await;
    c.answer(
        "session.history",
        json!({"events":window,"through":head,"nextBefore":window[0]["sequence"],
            "nextAfter":head,"done":window[0]["sequence"]==9}),
    )
    .await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":head,
            "turn":{"turnId":"t","sequence":9,"ended":false},
            "output":{"requestId":"r","textCharacters":texts,"thinkingCharacters":thoughts}}),
    )
    .await;
}

#[tokio::test]
async fn v1_reconnect_keeps_the_suffix_when_prior_text_is_outside_the_window() {
    let (mut h, mut c) = session(false, None).await;
    start_request(&c);
    c.event("main", delta(11, "text", "a"));
    progress(&c, "bc", 1, "", 0, json!({}));
    assert_eq!(
        chunks(&mut h, &c, 1).await,
        [(false, 'a'), (false, 'b'), (false, 'c')]
    );
    reconnect_v1(&mut c, &[delta(12, "text", "bcd")], 4, 0).await;
    assert_eq!(chunks(&mut h, &c, 2).await, [(false, 'd')]);
    progress(&c, "e", 4, "f", 0, json!({"textAfterSequence":13}));
    c.event("main", delta(13, "thinking", "f"));
    assert_eq!(chunks(&mut h, &c, 3).await, [(true, 'f'), (false, 'e')]);
    h.finish().await;
}

#[tokio::test]
async fn a_new_thinking_part_does_not_release_text_ahead_of_the_previous_one() {
    for v2 in [false, true] {
        let (mut h, c) = session(v2, None).await;
        start_request(&c);
        progress(
            &c,
            "b",
            0,
            "a",
            0,
            json!({"textAfterSequence":11,"textPartId":"answer"}),
        );
        progress(
            &c,
            "b",
            0,
            "ac",
            0,
            json!({"textAfterSequence":11,"thinkingPartId":"next"}),
        );
        assert!(chunks(&mut h, &c, 1).await.is_empty());
        let stored = [
            delta(11, "thinking", "a"),
            delta(12, "text", "b"),
            delta(13, "thinking", "c"),
        ];
        for event in &stored {
            c.event("main", event.clone());
        }
        assert_eq!(chunks(&mut h, &c, 2).await, stored_order(&stored));
        h.finish().await;
    }
}

#[tokio::test]
async fn seeded_text_and_thinking_schedules_match_stored_order() {
    for v2 in [false, true] {
        for seed in 0..40_u32 {
            let mut state = seed;
            let mut pick = |n| {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                (state >> 16) as usize % n
            };
            let (mut h, mut c) = session(v2, None).await;
            let mut stored = start_request(&c).to_vec();
            if seed & 1 != 0 {
                progress(&c, "discard", 0, "x", 0, json!({"textAfterSequence":11}));
                progress(
                    &c,
                    "",
                    0,
                    "",
                    0,
                    json!({"retry":{
                        "attempt":2,"maxAttempts":3,"retryAtMs":1,"kind":"server_error"
                    }}),
                );
            }
            let cancel = seed & 2 != 0;
            let disconnect = seed & 4 != 0;
            let mut sent = stored.len();
            let mut published = sent;
            let mut text = String::new();
            let mut thinking = String::new();
            let mut actual = Vec::new();
            let mut text_after = None;
            let parts = if cancel { 3 + pick(4) } else { 8 };
            let parts = if seed >= 24 { parts.max(4) } else { parts };
            let gap = 1 + pick(parts - 1);
            for i in 0..parts {
                let thought = (i + seed as usize / 8) % 2 == 1;
                let ch = char::from_u32(0x4e00 + i as u32).unwrap().to_string();
                let seq = 11 + i as u64;
                let event = if seed >= 24 && i == 2 {
                    tool_use(seq)
                } else if thought {
                    thinking.push_str(&ch);
                    delta(seq, "thinking", &ch)
                } else {
                    text.push_str(&ch);
                    text_after = stored
                        .iter()
                        .rev()
                        .find(|e| matches!(e["name"].as_str(), Some("thinking" | "tool-use")))
                        .map(|e| e["sequence"].clone());
                    delta(seq, "text", &ch)
                };
                stored.push(event);
                published += pick(stored.len() - published);
                if (16..24).contains(&seed) && i == 0 {
                    let open = char::from_u32(0x4e01).unwrap().to_string();
                    progress(&c, "", 0, &open, 0, json!({"thinkingPartId":"open"}));
                    progress(
                        &c,
                        &text,
                        0,
                        &open,
                        0,
                        json!({"thinkingPartId":"open","textPartId":"answer"}),
                    );
                    actual.extend(chunks(&mut h, &c, 1).await);
                    assert_eq!(actual, stored_order(&stored), "v2={v2} seed={seed}");
                } else if pick(4) != 0 {
                    let offset = stored[..published]
                        .iter()
                        .filter(|e| e["name"] == "text")
                        .count();
                    let thoughts = stored[..published]
                        .iter()
                        .filter(|e| e["name"] == "thinking")
                        .count();
                    let mut extra = json!({});
                    if let Some(seq) = &text_after {
                        extra["textAfterSequence"] = seq.clone();
                    }
                    progress(
                        &c,
                        &text.chars().skip(offset).collect::<String>(),
                        offset,
                        &thinking.chars().skip(thoughts).collect::<String>(),
                        thoughts,
                        extra,
                    );
                }
                let end = sent + pick(stored.len() - sent + 1);
                for event in &stored[sent..end] {
                    c.event("main", event.clone());
                }
                sent = end;
                published = published.max(sent);
                if disconnect && i == gap {
                    actual.extend(chunks(&mut h, &c, 2).await);
                    let head = 11 + i as u64;
                    if v2 {
                        let read = reconnect_read(&mut c, "fixture", head).await;
                        c.ok(&read, page(head, json!(&stored[sent..])));
                    } else {
                        reconnect_v1(
                            &mut c,
                            &stored,
                            text.chars().count(),
                            thinking.chars().count(),
                        )
                        .await;
                    }
                    sent = stored.len();
                    published = sent;
                }
            }
            let next_request = seed >= 32;
            if next_request {
                progress(
                    &c,
                    "γ",
                    0,
                    "",
                    0,
                    json!({"turnId":"t","requestId":"r21","textAfterSequence":21}),
                );
            }
            for event in &stored[sent..] {
                c.event("main", event.clone());
            }
            if next_request {
                c.event("main", model_start("t", 21));
                let mut direct = delta(22, "text", "γ");
                direct["data"]["request_id"] = json!("r21");
                stored.push(direct.clone());
                actual.extend(
                    read_chunks(&mut h, |u| {
                        u["sessionUpdate"] == "agent_message_chunk" && u["content"]["text"] == "γ"
                    })
                    .await,
                );
                assert_eq!(actual, stored_order(&stored), "v2={v2} seed={seed}");
                c.event("main", direct);
            }
            let next_turn = (24..32).contains(&seed);
            if next_turn {
                progress(
                    &c,
                    "β",
                    0,
                    "α",
                    0,
                    json!({
                        "turnId":"next","requestId":"r27","textAfterSequence":28
                    }),
                );
                if cancel {
                    c.event("main", interrupt(24));
                }
            }
            c.event(
                "main",
                turn("t", 25, Some(if cancel { "cancelled" } else { "done" })),
            );
            actual.extend(chunks(&mut h, &c, if v2 { 0 } else { 3 }).await);
            assert_eq!(actual, stored_order(&stored), "v2={v2} seed={seed}");
            if next_turn {
                c.event("main", turn("next", 26, None));
                c.event("main", model_start("next", 27));
                for (seq, name, text) in [(28, "thinking", "α"), (29, "text", "β")] {
                    let mut event = delta(seq, name, text);
                    event["data"]["turn_id"] = json!("next");
                    event["data"]["request_id"] = json!("r27");
                    stored.push(event);
                }
                c.event("main", stored[stored.len() - 2].clone());
                actual.extend(chunks(&mut h, &c, 4).await);
                assert_eq!(actual, stored_order(&stored), "v2={v2} seed={seed}");
                c.event("main", stored.last().unwrap().clone());
                assert!(chunks(&mut h, &c, 5).await.is_empty());
            }
            h.finish().await;
        }
    }
}

#[tokio::test]
async fn missing_request_history_does_not_block_text_and_closed_requests_ignore_previews() {
    for v2 in [false, true] {
        let (mut h, c) = session(v2, None).await;
        c.event("main", turn("t", 9, None));
        progress(&c, "x", 0, "", 12, json!({}));
        assert_eq!(chunks(&mut h, &c, 1).await, [(false, 'x')]);
        c.event("main", delta(10, "text", "x"));
        c.event(
            "main",
            json!({
                "id":"end","sequence":11,"create_at":1,"type":"step","name":"model-output-end",
                "data":{"turn_id":"t","request_id":"r","status":"completed",
                    "finish_reason":"end_turn"}
            }),
        );
        progress(&c, "xy", 0, "", 12, json!({}));
        assert!(chunks(&mut h, &c, 2).await.is_empty());
        h.finish().await;
    }
}

async fn consecutive_turns(v2: bool, end_first: bool) {
    let (mut h, c) = session(v2, None).await;
    c.event("main", turn("previous", 9, None));
    c.event("main", model_start("previous", 10));
    let end = turn("previous", 11, Some("done"));
    if end_first {
        c.event("main", end.clone());
    }
    progress(
        &c,
        "β",
        0,
        "α",
        0,
        json!({"turnId":"t","textAfterSequence":14}),
    );
    if !end_first {
        c.event("main", end);
    }
    c.event("main", turn("t", 12, None));
    let mut start = model_start("t", 13);
    start["data"]["request_id"] = json!("r");
    c.event("main", start);
    assert!(chunks(&mut h, &c, 1).await.is_empty());
    c.event("main", delta(14, "thinking", "α"));
    assert_eq!(chunks(&mut h, &c, 2).await, [(true, 'α'), (false, 'β')]);
    c.event("main", delta(15, "text", "β"));
    assert!(chunks(&mut h, &c, 3).await.is_empty());
    h.finish().await;
}

#[tokio::test]
async fn v1_keeps_the_next_preview_across_a_late_turn_end() {
    consecutive_turns(false, true).await;
    consecutive_turns(false, false).await;
}

#[tokio::test]
async fn v2_keeps_the_next_preview_across_a_late_turn_end() {
    consecutive_turns(true, true).await;
    consecutive_turns(true, false).await;
}

#[tokio::test]
async fn stale_progress_cannot_clear_the_next_preview() {
    for v2 in [false, true] {
        let (mut h, c) = session(v2, None).await;
        start_request(&c);
        progress(
            &c,
            "β",
            0,
            "α",
            0,
            json!({"turnId":"t","textAfterSequence":11}),
        );
        progress(
            &c,
            "",
            0,
            "",
            0,
            json!({"turnId":"t","requestId":"previous"}),
        );
        progress(
            &c,
            "",
            0,
            "",
            0,
            json!({
                "turnId":"t","requestId":"previous",
                "retry":{"attempt":2,"maxAttempts":3,"retryAtMs":1,"kind":"server_error"}
            }),
        );
        c.event("main", delta(11, "thinking", "α"));
        assert_eq!(chunks(&mut h, &c, 1).await, [(true, 'α'), (false, 'β')]);
        h.finish().await;
    }
}

#[tokio::test]
async fn the_current_turn_still_discards_its_own_preview() {
    for v2 in [false, true] {
        for stop in [interrupt(11), turn("t", 11, Some("done"))] {
            let (mut h, c) = session(v2, None).await;
            start_request(&c);
            progress(
                &c,
                "β",
                0,
                "α",
                0,
                json!({"turnId":"t","textAfterSequence":12}),
            );
            c.event("main", stop);
            c.event("main", delta(12, "thinking", "α"));
            assert_eq!(chunks(&mut h, &c, 1).await, [(true, 'α')]);
            h.finish().await;
        }
    }
}

#[tokio::test]
async fn steering_while_text_waits_for_thinking_releases_each_message_once() {
    let (mut h, mut c) = session(true, Some("native")).await;
    start_request(&c);
    h.state("running").await;
    h.unkeyed(3, "follow-up").await;
    let submit = c.call("session.submit").await;
    assert_eq!(submit["params"]["mode"], "steer");
    let mut msg = input(&submit, "follow", 11);
    msg["data"]["mode"] = json!("steer");
    msg["data"]["user"] = submit["params"]["user"].clone();
    let mut applied = terminal("follow", 12, "applied");
    applied["data"]["mode"] = json!("steer");
    progress(
        &c,
        "β",
        0,
        "α",
        0,
        json!({"turnId":"t","textAfterSequence":13}),
    );
    assert!(chunks(&mut h, &c, 1).await.is_empty());

    c.event("main", msg.clone());
    c.ok(&submit, inserted(&submit, msg));
    c.event("main", applied);
    let reply = h.frame().await;
    assert_eq!(reply["id"], 3, "{reply}");
    assert_eq!(reply["result"]["messageId"], "follow");

    c.event("main", delta(13, "thinking", "α"));
    for (kind, text) in [("agent_thought_chunk", "α"), ("agent_message_chunk", "β")] {
        let frame = h.frame().await;
        let u = &frame["params"]["update"];
        assert_eq!(u["sessionUpdate"], kind, "{frame}");
        assert_eq!(u["content"]["text"], text);
    }
    c.event("main", delta(14, "text", "β"));
    c.event("main", turn("t", 15, Some("done")));
    let frame = h.frame().await;
    let note = &frame["params"]["update"];
    assert_eq!(note["sessionUpdate"], "user_message", "{frame}");
    assert_eq!(note["messageId"], "follow");
    assert_eq!(note["content"][0]["text"], "follow-up");
    let frame = h.frame().await;
    assert_eq!(frame["params"]["update"]["state"], "idle", "{frame}");
    h.finish().await;
}
