use super::*;

#[derive(Default, Debug, PartialEq)]
struct Transcript {
    entities: Vec<(String, Option<String>)>,
    idle: Vec<usize>,
}

impl Transcript {
    fn observe(&mut self, frame: &Value) {
        assert_eq!(frame["method"], "session/update", "{frame}");
        let u = &frame["params"]["update"];
        if u["state"] == "idle" && u.get("stopReason").is_some() {
            self.idle.push(self.entities.len());
        }
        let Some(id) = u["messageId"].as_str().or(u["toolCallId"].as_str()) else {
            return;
        };
        let turn = u["_meta"]["ai.lody/turn_id"].as_str().map(str::to_owned);
        if let Some((_, link)) = self.entities.iter_mut().find(|(key, _)| key == id) {
            if u["sessionUpdate"] == "user_message" {
                assert!(u.get("content").is_none() && link.is_none(), "{frame}");
                *link = turn;
            }
        } else {
            if u["sessionUpdate"] == "user_message" {
                assert!(
                    u["content"]
                        .as_array()
                        .is_some_and(|blocks| !blocks.is_empty()),
                    "{frame}"
                );
            }
            self.entities.push((id.to_owned(), turn));
        }
    }

    async fn reply(&mut self, h: &mut Harness, id: u64) -> Value {
        loop {
            let frame = h.frame().await;
            if frame["method"] == "session/update" {
                self.observe(&frame);
            } else {
                assert_eq!(frame["id"], id, "{frame}");
                return frame;
            }
        }
    }
}

enum Outcome {
    Queued,
    Deleted,
    Released(String),
}

struct Attempt {
    submission: String,
    outcome: Outcome,
}

enum Opener {
    Local,
    Shared,
}

#[derive(Default)]
struct Conversation {
    events: Vec<Value>,
    opener: Option<Opener>,
    attempts: std::collections::HashMap<(String, u64), Attempt>,
    compact: bool,
    unread: Vec<String>,
    expected: Transcript,
}

impl Conversation {
    fn next(&self) -> u64 {
        self.events.len() as u64 + 9
    }

    fn event(&mut self, c: &Controls, event: Value) {
        assert_eq!(event["sequence"], self.next());
        c.event("main", event.clone());
        self.events.push(event);
    }

    fn mode(&self) -> &'static str {
        if self.opener.is_some() && !self.compact {
            "steer"
        } else {
            "queue"
        }
    }

    fn submit(&mut self, call: &Value, key: &str, attempt: u64, id: &str) -> Value {
        assert_eq!(call["params"]["mode"], self.mode());
        let submission = call["params"]["submissionId"].as_str().unwrap().to_owned();
        assert!(self.attempts.values().all(|a| a.submission != submission));
        let outcome = if self.mode() == "queue" && (self.compact || self.opener.is_some()) {
            Outcome::Queued
        } else {
            Outcome::Released(id.to_owned())
        };
        assert!(
            self.attempts
                .insert(
                    (key.into(), attempt),
                    Attempt {
                        submission,
                        outcome
                    }
                )
                .is_none()
        );
        let mut msg = input(call, id, self.next());
        msg["data"]["mode"] = json!(self.mode());
        msg["data"]["user"] = call["params"]["user"].clone();
        msg
    }

    fn check_reply(&self, key: &str, attempt: u64, reply: Value) {
        match &self.attempts[&(key.into(), attempt)].outcome {
            Outcome::Queued => panic!("unexpected reply to queued message: {reply}"),
            Outcome::Deleted => assert_eq!(reply["error"]["code"], -32800),
            Outcome::Released(id) => assert_eq!(reply["result"], json!({"messageId":id})),
        }
    }

    fn release(&mut self, c: &Controls, id: &str) {
        let mut e = terminal(id, self.next(), "applied");
        e["data"]["mode"] = json!(self.mode());
        self.event(c, e);
        if self.opener.is_some() {
            self.unread.push(id.into())
        } else {
            self.expected.entities.push((id.into(), None))
        }
    }

    fn consume(&mut self, c: &Controls) {
        for id in std::mem::take(&mut self.unread) {
            self.event(c, terminal(&id, self.next(), "consumed"));
            self.expected.entities.push((id, Some("current".into())));
        }
    }

    fn step(&mut self, c: &Controls, request: &str, name: &str, mut data: Value) {
        data["turn_id"] = json!("current");
        data["request_id"] = json!(request);
        self.event(
            c,
            json!({"id":format!("step-{}",self.next()),"sequence":self.next(),"create_at":1,
            "type":"step","name":name,"data":data}),
        );
    }

    async fn withdraw(&mut self, h: &mut Harness, c: &mut Controls, live: &mut Transcript) {
        h.unkeyed(40, "/compact").await;
        let compact = c.call("session.context.compact").await;
        assert!(h.answer(40).await["result"]["messageId"].is_string());
        self.compact = true;
        self.event(c, compact_command(self.next()));
        let start = self.next();
        self.event(c, compacting(start));
        let mut prior = None;
        for attempt in 0..2 {
            let req = 41 + attempt;
            h.prompt(req, "queued").await;
            if let Some(old) = prior {
                c.answer("session.input_lookup", accepted("main", old, "deleted"))
                    .await;
            }
            c.unseen().await;
            let call = c.call("session.submit").await;
            let id = format!("queued-{attempt}");
            let msg = self.submit(&call, "queued", attempt, &id);
            self.event(c, msg.clone());
            c.ok(&call, inserted(&call, msg.clone()));
            h.cancel_request(req).await;
            let stop = c.stop_submission().await;
            let previous = self.attempts.get_mut(&("queued".into(), attempt)).unwrap();
            assert_eq!(stop["params"]["submissionId"], previous.submission);
            assert!(matches!(previous.outcome, Outcome::Queued));
            previous.outcome = Outcome::Deleted;
            c.ok(&stop, withdrawn(self.next()));
            self.event(c, terminal(&id, self.next(), "deleted"));
            self.check_reply("queued", attempt, live.reply(h, req).await);
            prior = Some(msg);
        }
        self.compact = false;
        self.event(c, compacted(self.next(), start, "completed"));
        c.ok(
            &compact,
            json!({"sequence":self.next()-1,"status":"completed"}),
        );
    }

    async fn compare(&self, h: &mut Harness, c: &mut Controls, actual: &mut Transcript, seed: u64) {
        while actual.entities.len() < self.expected.entities.len() {
            actual.observe(&h.frame().await);
        }
        h.request(500, "session/list", json!({})).await;
        c.answer("session.list", json!([])).await;
        assert!(actual.reply(h, 500).await["result"].is_object());
        assert_eq!(*actual, self.expected, "live seed {seed}");
        let read = begin(h, c, 501).await;
        c.ok(&read, page(self.next() - 1, json!(self.events)));
        c.directory("main").await;
        let mut replay = Transcript::default();
        assert!(replay.reply(h, 501).await["result"].is_object());
        assert_eq!(
            replay.entities, self.expected.entities,
            "replay seed {seed}"
        );
        assert!(replay.idle.is_empty());
    }
}

async fn attach_native(c: &mut Controls, sequence: u64) -> Value {
    c.answer("session.attach", json!({"sequence":sequence,"agentId":"native","model":{"providerId":"test","modelId":"model"}})).await;
    c.directory("main").await;
    c.call("session.history").await
}

async fn native_session() -> (Harness, Controls) {
    let (mut h, mut c) = start_with(Daemon::Script, true, 64 * 1024, String::new()).await;
    h.initialize(1,json!({"protocolVersion":2,"info":{"name":"test","version":"1"},
            "capabilities":{"elicitation":{"form":{}},"_meta":{"ai.lody/fork_at_turn":{"version":1}}}})).await;
    h.request(2, "session/new", json!({"cwd":"/tmp"})).await;
    c.answer("session.create", json!({"sessionId":"session"}))
        .await;
    let read = attach_native(&mut c, 8).await;
    c.ok(&read, page(8, json!([])));
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":8,"turn":null}),
    )
    .await;
    assert_eq!(h.reply(2).await["result"]["sessionId"], "session");
    (h, c)
}

#[tokio::test]
async fn steering_matches_seeded_conversation_history() {
    for seed in 0_u64..512 {
        let mut random = seed + 1;
        let mut pick = |n: u64| {
            random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
            (random >> 32) % n
        };
        let (mut h, mut c) = native_session().await;
        let mut model = Conversation::default();
        let mut live = Transcript::default();
        let own = pick(2) == 0;
        if own {
            h.unkeyed(3, "hello").await;
            let call = c.call("session.submit").await;
            let first = model.submit(&call, "opening", 0, "first");
            model.event(&c, first.clone());
            c.ok(&call, inserted(&call, first));
        } else {
            model.event(&c, message("first", model.next()));
        }
        model.release(&c, "first");
        if own {
            model.check_reply("opening", 0, live.reply(&mut h, 3).await);
        }
        model.opener = Some(if own { Opener::Local } else { Opener::Shared });
        model.event(&c, turn("current", model.next(), None));
        model.event(&c, terminal("first", model.next(), "consumed"));
        model.expected.entities[0].1 = Some("current".into());

        loop {
            let frame = h.frame().await;
            live.observe(&frame);
            if frame["params"]["update"]["state"] == "running" {
                break;
            }
        }
        let count = pick(4) + 1;
        let replay_at = pick(count + 1);
        let mut keys = Vec::new();
        let reconnect_at = pick(count + 2);
        for n in 0..count {
            if n == replay_at {
                model.compare(&mut h, &mut c, &mut live, seed).await;
            }
            let request = format!("request-{n}");
            model.step(&c, &request, "model-start", json!({}));
            let kind = if pick(2) == 0 { "thinking" } else { "text" };
            let interaction = pick(5);
            let tool = interaction < 2;
            let question = interaction == 0;
            let approval = interaction == 2;
            let progress = interaction == 3;
            if progress {
                c.frames.send(json!({"jsonrpc":"2.0","method":"session.model.progress","params":{
                    "sessionId":"session","branchId":"main","requestId":request,"text":"part","textOffset":0,"thinking":"","thinkingOffset":0
                }})).unwrap();
                model
                    .expected
                    .entities
                    .push((request.clone(), Some("current".into())));
                while live.entities.len() < model.expected.entities.len() {
                    live.observe(&h.frame().await);
                }
            }
            let tool_id = format!("call-{n}");
            let call_event = format!("step-{}", model.next());
            if tool {
                let spec = if question {
                    json!({"id":tool_id,"name":"ask_user","input":{"questions":[{"question":"Choose","options":[{"label":"A"},{"label":"B"}]}]}})
                } else {
                    json!({"id":tool_id,"name":"read","input":{"path":"a.rs"}})
                };
                model.step(&c, &request, "tool-call", json!({"calls":[spec]}));
                model.expected.entities.push((
                    json!(["main", request, tool_id]).to_string(),
                    Some("current".into()),
                ));
            } else if approval {
                c.frames.send(json!({"jsonrpc":"2.0","method":"approval.request","params":{"sessionId":"session","branchId":"main","requestId":tool_id,"env":"local","source":{"kind":"turn","turn_id":"current"},"call":{"name":"shell","input":{"command":"echo"}},"reason":"Needs review"}})).unwrap();
            }
            let mut popup = None;
            if question || approval {
                let mut blocked = false;
                while popup.is_none() || !blocked {
                    let f = h.frame().await;
                    if f["method"] == "session/update" {
                        live.observe(&f);
                        blocked |= f["params"]["update"]["state"] == "requires_action";
                    } else {
                        assert_eq!(
                            f["method"],
                            if question {
                                "elicitation/create"
                            } else {
                                "session/request_permission"
                            }
                        );
                        assert!(popup.replace(f["id"].clone()).is_none());
                    }
                }
            }
            let req = 10 + n * 2;
            let id = format!("follow-{n}");
            let key = format!("key-{n}");
            let keyed = pick(2) == 0;
            let image = pick(4) == 0;
            let mut params =
                json!({"sessionId":"session","prompt":[{"type":"text","text":"hello"}]});
            if image {
                params["prompt"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"type":"image","mimeType":"image/png","data":"AQID"}));
            }
            if keyed {
                params["idempotencyKey"] = json!(key);
            }
            h.request(req, "session/prompt", params).await;
            if keyed {
                c.unseen().await;
                keys.push(key.clone());
            }
            if image {
                c.answer(
                    "attachment.import",
                    json!({"image":{"type":"base64","mediaType":"image/png","data":"AQID"}}),
                )
                .await;
            }
            let call = c.call("session.submit").await;
            let msg = model.submit(&call, &key, 0, &id);
            let reconnect = seed.is_multiple_of(8) && n == reconnect_at;
            let cancel_in_flight = n + 1 == count && !reconnect && pick(3) == 0;
            if cancel_in_flight {
                model.event(&c, msg.clone());
                c.ok(&call, inserted(&call, msg));
                h.cancel_request(req).await;
                let stop = c.stop_submission().await;
                assert_eq!(
                    stop["params"]["submissionId"],
                    call["params"]["submissionId"]
                );
                model.release(&c, &id);
                model.check_reply(&key, 0, live.reply(&mut h, req).await);
                c.ok(&stop, stop_none());
            } else if pick(2) == 0 {
                let mut receipt = inserted(&call, msg.clone());
                receipt["state"] = json!("released");
                c.ok(&call, receipt);
                model.check_reply(&key, 0, live.reply(&mut h, req).await);
                model.event(&c, msg);
                model.release(&c, &id);
            } else {
                model.event(&c, msg.clone());
                model.release(&c, &id);
                c.ok(&call, inserted(&call, msg));
                model.check_reply(&key, 0, live.reply(&mut h, req).await);
            }
            if pick(2) == 0 {
                h.cancel_request(req).await;
            }
            if !keys.is_empty() && pick(2) == 0 {
                let retry = &keys[pick(keys.len() as u64) as usize];
                h.prompt(req + 1, retry).await;
                model.check_reply(retry, 0, live.reply(&mut h, req + 1).await);
            }
            if question {
                send(
                    &mut h.writer,
                    json!({"jsonrpc":"2.0","id":popup,"result":{"action":"decline"}}),
                )
                .await;
                c.answer("session.question.respond", json!({})).await;
            } else if approval {
                c.frames.send(json!({"jsonrpc":"2.0","method":"approval.resolved","params":{"sessionId":"session","branchId":"main","requestId":tool_id,"decision":"allow"}})).unwrap();
                let closed = h.frame().await;
                assert_eq!(closed["method"], "$/cancel_request", "{closed}");
                assert_eq!(closed["params"]["requestId"], popup.unwrap());
            }
            if tool {
                model.step(&c,&request,"tool-result",json!({"call_event_id":call_event,"results":[{"call_id":tool_id,"result":{"content":"ok"}}]}));
            } else {
                model.step(
                    &c,
                    &request,
                    if progress { "text" } else { kind },
                    json!({"delta":"part"}),
                );
                if !progress {
                    model.expected.entities.push((
                        if kind == "text" {
                            request.clone()
                        } else {
                            format!("thought:{request}")
                        },
                        Some("current".into()),
                    ));
                }
            }
            model.step(
                &c,
                &request,
                "model-output-end",
                json!({"status":"completed","finish_reason":"end_turn"}),
            );
            if reconnect {
                c.frames.send(json!("fixture")).unwrap();
                assert_eq!(c.next_method().await, "reconnected");
                let read = attach_native(&mut c, model.next() - 1).await;
                let after = read["params"]["after"].as_u64().unwrap();
                let missing: Vec<_> = model
                    .events
                    .iter()
                    .filter(|e| e["sequence"].as_u64().unwrap() > after)
                    .collect();
                mark_history_end("session");
                c.ok(&read, page(model.next() - 1, json!(missing)));
                loop {
                    let frame = h.frame().await;
                    if history_complete(&frame) {
                        break;
                    }
                    live.observe(&frame);
                }
            }
            if cancel_in_flight || pick(2) == 0 {
                model.consume(&c);
            }
        }
        if replay_at == count {
            model.compare(&mut h, &mut c, &mut live, seed).await;
        }
        if pick(5) == 0 {
            model.compare(&mut h, &mut c, &mut live, seed).await;
            shared_close_history(
                &mut h,
                &mut c,
                80,
                11,
                model.next() - 1,
                json!(&model.events[3..]),
            )
            .await;
            finish_shared_close(h, c, 80, matches!(model.opener, Some(Opener::Local))).await;
            continue;
        }
        let cancelled = pick(2) == 0;
        if cancelled {
            h.cancel().await;
            let stop = c.call("session.stop").await;
            assert_eq!(stop["params"]["turnId"], "current");
            c.ok(&stop, json!({}));
        } else if pick(2) == 0 {
            model.consume(&c);
        }
        model.event(
            &c,
            turn(
                "current",
                model.next(),
                Some(if cancelled { "cancelled" } else { "done" }),
            ),
        );
        model.opener = None;
        model
            .expected
            .entities
            .extend(model.unread.drain(..).map(|id| (id, None)));
        model.expected.idle.push(model.expected.entities.len());
        while live.idle.is_empty() {
            live.observe(&h.frame().await);
        }
        model.compare(&mut h, &mut c, &mut live, seed).await;
        if pick(3) == 0 {
            model.withdraw(&mut h, &mut c, &mut live).await;
            while live.idle.len() < 2 {
                live.observe(&h.frame().await);
            }
            model.expected.idle.push(model.expected.entities.len());
            assert_eq!(live, model.expected, "withdraw seed {seed}");
        }
        h.finish().await;
    }
}

#[tokio::test]
async fn steering_at_the_replay_cut_is_shown_before_idle() {
    for ended in [false, true] {
        let (mut h, mut c) = native_session().await;
        let started = turn("current", 9, None);
        c.event("main", started.clone());
        h.state("running").await;
        let read = begin(&mut h, &mut c, 3).await;
        let mut input = message("unread", 10);
        input["data"]["mode"] = json!("steer");
        let mut applied = terminal("unread", 11, "applied");
        applied["data"]["mode"] = json!("steer");
        c.event("main", input.clone());
        c.event("main", applied.clone());
        let mut history = vec![started, input, applied];
        let end = turn("current", 12, Some("cancelled"));
        if ended {
            c.event("main", end.clone());
            history.push(end.clone());
        }
        h.barrier(&mut c, 4).await;
        c.ok(&read, page(if ended { 12 } else { 11 }, json!(history)));
        c.directory("main").await;
        let mut live = Transcript::default();
        assert!(live.reply(&mut h, 3).await["result"].is_object());
        if !ended {
            assert!(live.entities.is_empty());
            c.event("main", end);
            while live.idle.is_empty() {
                live.observe(&h.frame().await);
            }
        }
        assert_eq!(live.entities, [("unread".into(), None)]);
        c.event("main", turn("next", 13, None));
        c.event("main", terminal("unread", 14, "consumed"));
        c.event("main", turn("next", 15, Some("done")));
        h.request(5, "session/list", json!({})).await;
        c.answer("session.list", json!([])).await;
        assert!(live.reply(&mut h, 5).await["result"].is_object());
        assert_eq!(live.entities, [("unread".into(), Some("next".into()))]);
        h.finish().await;
    }
}

#[tokio::test]
async fn steering_deleted_after_release_is_shown_once_live_and_on_replay() {
    let (mut h, mut c) = native_session().await;
    let started = turn("current", 9, None);
    c.event("main", started.clone());
    h.state("running").await;
    h.prompt(3, "key").await;
    c.unseen().await;
    let submit = c.call("session.submit").await;
    assert_eq!(submit["params"]["mode"], "steer");
    let mut msg = input(&submit, "confirmed", 10);
    msg["data"]["mode"] = json!("steer");
    let mut applied = terminal("confirmed", 11, "applied");
    applied["data"]["mode"] = json!("steer");
    c.event("main", msg.clone());
    c.ok(&submit, inserted(&submit, msg.clone()));
    c.event("main", applied.clone());
    let mut live = Transcript::default();
    assert_eq!(
        live.reply(&mut h, 3).await["result"]["messageId"],
        "confirmed"
    );
    assert!(live.entities.is_empty());
    let deleted = terminal("confirmed", 12, "deleted");
    c.event("main", deleted.clone());
    h.request(4, "session/list", json!({})).await;
    c.answer("session.list", json!([])).await;
    assert!(live.reply(&mut h, 4).await["result"].is_object());
    assert_eq!(live.entities, [("confirmed".into(), None)]);
    let end = turn("current", 13, Some("cancelled"));
    c.event("main", end.clone());
    while live.idle.is_empty() {
        live.observe(&h.frame().await);
    }
    let read = begin(&mut h, &mut c, 5).await;
    c.ok(
        &read,
        page(13, json!([started, msg, applied, deleted, end])),
    );
    c.directory("main").await;
    let mut history = Transcript::default();
    assert!(history.reply(&mut h, 5).await["result"].is_object());
    assert_eq!(history.entities, live.entities);
    h.finish().await;
}

#[tokio::test]
async fn steering_requires_a_known_session_agent() {
    let (mut h, mut c) = open(false).await;
    c.event("main", turn("current", 9, None));
    h.state("running").await;
    h.unkeyed(3, "queued").await;
    let submit = c.call("session.submit").await;
    assert_eq!(submit["params"]["mode"], "queue");
    let msg = input(&submit, "waiting", 10);
    c.event("main", msg.clone());
    c.ok(&submit, inserted(&submit, msg));
    h.cancel_request(3).await;
    let stop = c.stop_submission().await;
    c.ok(&stop, withdrawn(11));
    c.event("main", terminal("waiting", 11, "deleted"));
    assert_eq!(h.answer(3).await["error"]["code"], -32800);
    c.event("main", turn("current", 12, Some("done")));
    h.state("idle").await;
    h.finish().await;
}
