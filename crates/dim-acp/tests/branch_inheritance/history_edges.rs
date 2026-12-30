use super::*;

enum Scenario {
    Interrupted,
    Live,
    StalledInput,
    Inherited(u64),
    Recover(u64),
    McpResume(Option<u64>),
    BatchEdge,
    ParentFault(bool),
    Sparse,
}

struct History {
    cwd: String,
    write: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    read: BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
    loaded: Vec<Value>,
    cursor: Value,
    reads: tokio::sync::mpsc::UnboundedReceiver<Value>,
    live: tokio::sync::mpsc::UnboundedSender<Value>,
    stop: oneshot::Sender<()>,
    server: tokio::task::JoinHandle<()>,
}

impl History {
    async fn load(branch: &'static str, items: Vec<Value>, cap: u64, scenario: Scenario) -> Self {
        Self::open(branch, items, cap, scenario, "session/load").await
    }

    async fn open(
        branch: &'static str,
        items: Vec<Value>,
        cap: u64,
        scenario: Scenario,
        method: &str,
    ) -> Self {
        let home = tempfile::tempdir_in("/tmp").unwrap();
        let endpoint = home.path().join("daemon.sock");
        let cwd = home.path().to_str().unwrap().to_owned();
        let listener = UnixListener::bind(&endpoint).unwrap();
        std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
        let daemon_cwd = cwd.clone();
        let (requests, reads) = tokio::sync::mpsc::unbounded_channel();
        let (live, mut incoming) = tokio::sync::mpsc::unbounded_channel::<Value>();
        let server = tokio::spawn(async move {
            let _home = home;
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut read = BufReader::new(read);
            let hello = frame(&mut read).await;
            let mut features = DISPLAY_FEATURES.to_vec();
            if matches!(scenario, Scenario::McpResume(_)) {
                features.push("mcp.temporary.capabilities");
            }
            send(&mut write, hello_reply(&hello, &features)).await;
            let mut attaches = 0;
            let cut = match scenario {
                Scenario::Inherited(cut) => cut,
                Scenario::ParentFault(_) => 6,
                _ => 0,
            };
            let mut head = if cut == 0 {
                items.last().unwrap()["sequence"].as_u64().unwrap()
            } else {
                1
            };
            let mut recovered = !matches!(scenario, Scenario::Recover(_));
            let mut parent_failed = false;
            let mut stall = matches!(scenario, Scenario::StalledInput);
            loop {
                let request = tokio::select! {
                    Some(event) = incoming.recv() => {
                        if event.is_null() {
                            drop((read, write));
                            let (stream, _) = listener.accept().await.unwrap();
                            let (reader, writer) = stream.into_split();
                            read = BufReader::new(reader);
                            write = writer;
                            let hello = frame(&mut read).await;
                            send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
                            recovered = true;
                            continue;
                        }
                        head = event["sequence"].as_u64().unwrap();
                        send(&mut write,json!({"jsonrpc":"2.0","method":"session.event","params":{"sessionId":"session","branchId":branch,"event":event}})).await;
                        continue;
                    }
                    request = read_frame_long(&mut read) => {
                        let Some(request) = request else {break};
                        request
                    }
                };
                let method = request["method"].as_str().unwrap();
                let id = &request["id"];
                let mut args = request["params"].clone();
                if method == "session.attach" {
                    attaches += 1;
                }
                let head = match scenario {
                    Scenario::Recover(first) if !recovered => first,
                    _ => head,
                };
                let (branch, cut, head, main_head) = match scenario {
                    Scenario::McpResume(Some(point)) if attaches > 1 => ("child", point, 1, head),
                    _ => (branch, cut, head, cut.max(head)),
                };
                let through = args["through"].as_u64().unwrap_or(head);
                let result = match method {
                    "session.attach" => {
                        json!({"sequence":head,"cwd":daemon_cwd,"defaultBranch":{"branchId":branch,"sequence":head}})
                    }
                    "session.branches" => json!({"defaultBranchId":branch,"branches":[
                        {"branchId":"main","state":"open","head":main_head},
                        {"branchId":"child","parentBranchId":"main","branchPoint":cut,"state":"open","head":head}
                    ]}),
                    "session.history.display" => {
                        requests.send(args.clone()).unwrap();
                        if args["before"]
                            .as_u64()
                            .is_some_and(|before| before > through)
                        {
                            send(&mut write,json!({"jsonrpc":"2.0","id":id,"error":{"code":-32602,"message":"History cursor exceeds fixed position"}})).await;
                            continue;
                        }
                        if matches!(scenario, Scenario::BatchEdge)
                            && through == 4
                            && args["after"].is_number()
                        {
                            send(&mut write,json!({"jsonrpc":"2.0","id":id,"error":{"code":-32602,"message":"not a batch boundary"}})).await;
                            continue;
                        }
                        if let Scenario::ParentFault(timeout) = scenario
                            && args["branchId"] == "main"
                        {
                            if args["before"].is_null() {
                                args["limit"] = json!(2);
                            } else if !parent_failed {
                                parent_failed = true;
                                if !timeout {
                                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"error":{"code":-32602,"message":"page unavailable"}})).await;
                                }
                                continue;
                            }
                        }
                        if args["before"].is_number() && std::mem::take(&mut stall) {
                            continue;
                        }
                        if args["before"].is_null() && args["through"].is_null() {
                            args["limit"] = json!(cap);
                        }
                        if matches!(scenario, Scenario::Sparse) {
                            args["limit"] = json!(1);
                        }
                        if !recovered {
                            args["through"] = json!(head);
                        }
                        if cut > 0 && args["branchId"] == "child" {
                            timeline_page(&[note(1)], &args)
                        } else {
                            timeline_page(&items, &args)
                        }
                    }
                    "session.turn.get" if matches!(scenario, Scenario::Live) => {
                        json!({"branchId":branch,"through":through,"turn":{"turnId":"t","sequence":1,"ended":false}})
                    }
                    "session.model.get" => json!({"branchId":branch,"through":through}),
                    "session.methods" => {
                        serve_methods(&mut write, &request).await;
                        continue;
                    }
                    "session.question.pending"
                    | "session.input.pending"
                    | "session.exec.pending"
                    | "session.turn.get" => {
                        serve_empty(&mut write, method, &request).await;
                        continue;
                    }
                    "session.detach" => {
                        send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                        break;
                    }
                    other => panic!("unexpected {other}: {request}"),
                };
                send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":result})).await;
            }
        });
        let (stream, stop) = start_gateway(endpoint).await;
        let (reader, mut write) = tokio::io::split(stream);
        let mut read = BufReader::new(reader);
        send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
        assert!(reply_long(&mut read, 1).await["error"].is_null());
        send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":method,"params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
        let mut loaded = Vec::new();
        let cursor = loop {
            let message = read_frame_long(&mut read).await.unwrap();
            if message["id"] == 2 {
                assert!(message["error"].is_null(), "{message}");
                break message["result"]["_meta"]["dim/history"].clone();
            }
            loaded.push(message);
        };
        Self {
            cwd,
            write,
            read,
            loaded,
            cursor,
            reads,
            live,
            stop,
            server,
        }
    }

    async fn page(&mut self, id: u64, before: u64, through: u64, limit: u64) -> Vec<Value> {
        let mut request = scroll_request(id, before, through, limit);
        if before == 0 {
            request["params"].as_object_mut().unwrap().remove("before");
        }
        send(&mut self.write, request).await;
        let mut frames = Vec::new();
        loop {
            let msg = frame(&mut self.read).await;
            if msg["id"] == id {
                assert_eq!(msg["result"]["through"], through, "{msg}");
                self.cursor = msg["result"].clone();
                return frames;
            }
            frames.push(msg);
        }
    }

    async fn reopen(&mut self, id: u64, method: &str) -> Vec<Value> {
        send(&mut self.write,json!({"jsonrpc":"2.0","id":id,"method":method,"params":{"sessionId":"session","cwd":self.cwd,"mcpServers":[]}})).await;
        let mut frames = Vec::new();
        loop {
            let message = frame(&mut self.read).await;
            if message["id"] == id {
                assert!(message["error"].is_null(), "{message}");
                self.cursor = message["result"]["_meta"]["dim/history"].clone();
                return frames;
            }
            frames.push(message);
        }
    }

    async fn older(&mut self, id: u64) -> Vec<Value> {
        self.page(
            id,
            self.cursor["before"].as_u64().unwrap(),
            self.cursor["through"].as_u64().unwrap(),
            64,
        )
        .await
    }

    async fn finish(&mut self, n: u64) -> Vec<Value> {
        self.live.send(result(n)).unwrap();
        let mut frames = Vec::new();
        loop {
            let msg = frame(&mut self.read).await;
            let done = msg["params"]["update"]["status"] == "completed";
            frames.push(msg);
            if done {
                return frames;
            }
        }
    }

    async fn close(mut self) {
        drop(self.read);
        let _ = self.write.shutdown().await;
        self.stop.send(()).unwrap();
        self.server.await.unwrap();
    }
}

fn note(n: u64) -> Value {
    item(
        n,
        &format!("note-{n}"),
        "input",
        "message",
        json!({"mode":"append","user":{"content":[{"type":"text","text":"note"}]}}),
    )
}

fn start(name: &str) -> Vec<Value> {
    vec![
        item(1, "start", "turn", "start", json!({"turn_id":"t"})),
        item(
            2,
            "tool",
            "step",
            "tool-use-start",
            json!({"turn_id":"t","request_id":"r","call_id":"call_xyz","name":name}),
        ),
    ]
}

fn tools(frames: &[Value]) -> Vec<&Value> {
    frames
        .iter()
        .map(|f| &f["params"]["update"])
        .filter(|u| u["toolCallId"] == r#"["main","r","call_xyz"]"#)
        .collect()
}

async fn interrupted_tool(same_page: bool) {
    let mut events = start("read");
    events.extend([
        note(3),
        item(4,"result","step","tool-result",json!({"turn_id":"t","request_id":"r","results":[{"call_id":"call_xyz","result":{"content":"interrupted","isError":true}}]})),
        item(5,"output","step","model-output-end",json!({"turn_id":"t","request_id":"r","status":"failed","error":"interrupted"})),
        item(6,"end","turn","end",json!({"turn_id":"t","status":"completed","reason":"end_turn"})),
    ]);
    events.extend((7..=19).map(note));
    let before = if same_page { 2 } else { 4 };
    let mut history = History::load("main", events, 20 - before, Scenario::Interrupted).await;
    assert_eq!(history.cursor["before"], before);
    let updates = tools(&history.loaded);
    assert_eq!(updates.len(), 2, "{updates:?}");
    assert_eq!(updates[0]["name"], "read", "{updates:?}");
    assert!(updates[0]["rawInput"].is_null());
    assert_eq!(updates[1]["status"], "failed");
    assert_eq!(history.reads.len(), if same_page { 1 } else { 2 });
    let older = history.page(3, before, 19, 64).await;
    assert!(tools(&older).is_empty(), "{older:?}");
    history.close().await;
}

#[tokio::test]
async fn interrupted_tool_keeps_the_streamed_name_across_pages() {
    interrupted_tool(false).await;
}

#[tokio::test]
async fn interrupted_tool_on_one_page_needs_no_extra_read() {
    interrupted_tool(true).await;
}

async fn retry_body(branch: &'static str) {
    let mut events: Vec<_> = (1..=20).map(note).collect();
    events[1] = item(
        2,
        "queued",
        "input",
        "message",
        json!({"mode":"queue","user":{"content":[{"type":"text","text":"late body"}]}}),
    );
    events.push(item(
        21,
        "consumed",
        "input",
        "consumed",
        json!({"input_id":"queued"}),
    ));
    let mut history = History::load(branch, events, 16, Scenario::StalledInput).await;
    assert_eq!(
        history.cursor,
        json!({"before":22,"through":21,"complete":false})
    );
    assert!(update_text(&history.loaded, "user_message_chunk").is_empty());
    let frames = history
        .page(
            3,
            history.cursor["before"].as_u64().unwrap(),
            history.cursor["through"].as_u64().unwrap(),
            16,
        )
        .await;
    assert_eq!(update_text(&frames, "user_message_chunk"), ["late body"]);
    history.close().await;
}

#[tokio::test(start_paused = true)]
async fn root_retries_the_snapshot_edge_after_an_input_timeout() {
    retry_body("main").await;
}

#[tokio::test(start_paused = true)]
async fn child_retries_the_snapshot_edge_after_an_input_timeout() {
    retry_body("child").await;
}

fn batch(name: &str, input: &Value) -> Vec<Value> {
    let call = json!({"id":"call_xyz","name":name,"input":input});
    let mut events = start(name);
    events.push(item(
        3,
        "use",
        "step",
        "tool-use",
        json!({"turn_id":"t","request_id":"r","call":call}),
    ));
    events.push(item(
        4,
        "batch",
        "step",
        "tool-call",
        json!({"turn_id":"t","request_id":"r","calls":[call]}),
    ));
    events
}

fn result(n: u64) -> Value {
    item(
        n,
        "result",
        "step",
        "tool-result",
        json!({"turn_id":"t","request_id":"r","call_event_id":"batch","results":[{"call_id":"call_xyz","result":{"content":"done"}}]}),
    )
}

#[tokio::test]
async fn inherited_call_is_not_hidden_by_a_result_after_the_requested_snapshot() {
    let mut events = batch("read", &json!({"path":"one"}));
    events.extend([note(5), result(6)]);
    events.extend((7..=10).map(note));
    let mut history = History::load("child", events, 16, Scenario::Inherited(10)).await;
    let old = history.page(3, 5, 5, 1).await;
    let calls = tools(&old);
    assert_eq!(calls.len(), 1, "{old:?}");
    assert_eq!(calls[0]["name"], "read");
    assert_eq!(calls[0]["status"], "pending");
    let newer = history.page(4, 5, 10, 1).await;
    assert_eq!(tools(&newer), calls);
    history.close().await;
}

async fn live_completion(name: &str, input: Value) {
    let mut events = batch(name, &input);
    for _ in 0..17 {
        let n = events.len() as u64 + 1;
        events.push(note(n));
        if name == "ask_user" {
            events.push(item(
                n + 1,
                &format!("applied-{n}"),
                "input",
                "applied",
                json!({"input_id":format!("note-{n}"),"mode":"append"}),
            ));
        }
    }
    if name == "ask_user" {
        events.push(note(39));
    }
    let through = events.len() as u64;
    let before = if name == "ask_user" { 7 } else { 6 };
    let mut history = History::load("main", events, through - before + 1, Scenario::Live).await;
    assert_eq!(
        history.cursor,
        json!({"before":before,"through":through,"complete":false})
    );
    assert!(tools(&history.loaded).is_empty());
    check_live(&mut history, through + 1, name, input, name == "ask_user").await;
    history.close().await;
}

fn corrected(frames: &[Value], name: &str, input: &Value) {
    let calls = tools(frames);
    let correction = calls
        .iter()
        .find(|u| u["rawInput"] == *input)
        .unwrap_or_else(|| panic!("{calls:?}"));
    assert_eq!(correction["sessionUpdate"], "tool_call_update");
    assert!(calls.iter().any(|u| u["name"] == name));
    for call in calls {
        assert_eq!(call["sessionUpdate"], "tool_call_update");
        for key in ["status", "content", "rawOutput"] {
            assert!(call.get(key).is_none(), "{call}");
        }
    }
}

async fn check_live(history: &mut History, next: u64, name: &str, input: Value, page_first: bool) {
    if page_first {
        let older = history.older(3).await;
        let calls = tools(&older);
        assert_eq!(calls[0]["name"], name);
        assert!(calls.iter().any(|u| u["rawInput"] == input));
        let live = history.finish(next).await;
        let calls = tools(&live);
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0]["status"], "completed");
    } else {
        let live = history.finish(next).await;
        let calls = tools(&live);
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert_eq!(calls[0]["name"], "call_xyz");
        assert_eq!(calls[1]["status"], "completed");
        corrected(&history.older(3).await, name, &input);
    }
}

#[tokio::test]
async fn live_result_settles_an_off_page_read_once() {
    live_completion("read", json!({"path":"one"})).await;
}

#[tokio::test]
async fn live_result_settles_an_off_page_question_once() {
    live_completion(
        "ask_user",
        json!({"questions":[{"question":"Choose","options":["A","B"]}]}),
    )
    .await;
}

#[tokio::test]
async fn recovering_before_and_after_a_result_preserves_the_announced_card() {
    for (first, live) in [(1, false), (1, true), (4, false), (4, true)] {
        let input = json!({"path":"one"});
        let mut events = batch("read", &input);
        events.extend((5..=21).map(note));
        if !live {
            events.push(result(22));
        }
        let mut history = History::load("main", events, 16, Scenario::Recover(first)).await;
        assert_eq!(tools(&history.loaded).is_empty(), first == 1);
        history.live.send(Value::Null).unwrap();
        let mut frames = recovered_frames(&mut history.read).await;
        history.cursor = frames.last().unwrap()["params"]["update"]["_meta"]["dim/history"].clone();
        if live {
            frames.extend(history.finish(22).await);
        }
        let calls = tools(&frames);
        assert_eq!(calls.last().unwrap()["status"], "completed");
        if first == 1 {
            assert_eq!(calls[0]["name"], "call_xyz");
            assert_eq!(calls[0]["sessionUpdate"], "tool_call");
        } else {
            assert_eq!(calls.len(), 1, "{calls:?}");
            let mut delivered = std::mem::take(&mut history.loaded);
            delivered.extend(frames);
            check_card(&delivered, "completed", Some("done"));
        }
        let older = history.older(3).await;
        check_card(&older, "pending", None);
        history.close().await;
    }
}

#[tokio::test]
async fn resume_does_not_count_unpublished_questions_or_inherited_calls() {
    let input = json!({"questions":[{"question":"Choose","options":["A","B"]}]});
    let mut events = batch("ask_user", &input);
    events.extend((5..=21).map(note));
    let mut history = History::open("main", events, 16, Scenario::Live, "session/resume").await;
    assert!(tools(&history.loaded).is_empty());
    check_live(&mut history, 22, "ask_user", input, true).await;
    history.close().await;

    let mut events = batch("read", &json!({"path":"one"}));
    events.push(result(5));
    let mut history = History::open(
        "child",
        events,
        16,
        Scenario::Inherited(5),
        "session/resume",
    )
    .await;
    assert!(tools(&history.loaded).is_empty());
    let page = history.older(3).await;
    let calls = tools(&page);
    assert_eq!(calls[0]["sessionUpdate"], "tool_call");
    assert_eq!(calls[0]["name"], "read");
    assert!(calls.iter().any(|u| u["rawInput"]["path"] == "one"));
    assert_eq!(calls.last().unwrap()["status"], "completed");
    history.close().await;
}

#[tokio::test]
async fn partial_batch_keeps_the_other_call_in_both_delivery_orders() {
    for page_first in [true, false] {
        let input = json!({"path":"one"});
        let mut events = batch("read", &input);
        events[3]["data"]["calls"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"other","name":"read","input":{"path":"two"}}));
        let mut other = result(5);
        other["data"]["results"][0]["call_id"] = json!("other");
        other["id"] = json!("other-result");
        events.push(other);
        let mut history = History::load("main", events, 1, Scenario::Live).await;
        assert!(
            history
                .loaded
                .iter()
                .any(|f| f["params"]["update"]["rawInput"]["path"] == "two")
        );
        check_live(&mut history, 6, "read", input, page_first).await;
        history.close().await;
    }
}

#[tokio::test]
async fn off_page_progress_preserves_partial_content() {
    let mut events = batch("read", &json!({"path":"one"}));
    events.push(item(
        5,
        "starting",
        "step",
        "tool-start",
        json!({"turn_id":"t","request_id":"r","call_event_id":"batch","call_id":"call_xyz"}),
    ));
    events.push(item(6,"partial","step","tool-completed",json!({"turn_id":"t","request_id":"r","call_event_id":"batch","call_id":"call_xyz","result":{"content":"early"}})));
    events.extend((7..=22).map(note));
    let mut history = History::load("main", events, 16, Scenario::Live).await;
    let page = history.older(3).await;
    assert!(
        tools(&page)
            .iter()
            .any(|u| u["status"] == "in_progress" && u["content"][0]["content"]["text"] == "early"),
        "{page:?}"
    );
    history.close().await;
}

#[tokio::test]
async fn page_at_an_intra_batch_cutoff_needs_no_forward_read() {
    let mut events = start("read");
    events.extend([note(3),item(4,"failed","step","tool-result",json!({"turn_id":"t","request_id":"r","results":[{"call_id":"call_xyz","result":{"content":"interrupted","isError":true}}]})),item(5,"end","step","model-output-end",json!({"turn_id":"t","request_id":"r","status":"failed","error":"interrupted"}))]);
    let mut history = History::load("main", events, 5, Scenario::BatchEdge).await;
    let first = history.page(3, 0, 4, 1).await;
    assert_eq!(tools(&first)[0]["name"], "read");
    assert_eq!(tools(&first)[1]["status"], "failed");
    let older = history.page(4, 4, 4, 2).await;
    assert!(tools(&older).is_empty());
    history.close().await;
}

#[tokio::test(start_paused = true)]
async fn degraded_parent_does_not_retry_until_scrolling() {
    for timeout in [false, true] {
        let input = json!({"path":"one"});
        let mut events = batch("read", &input);
        events.extend([result(5), note(6)]);
        let mut history = History::load("child", events, 16, Scenario::ParentFault(timeout)).await;
        assert_eq!(history.reads.len(), 3);
        assert_eq!(tools(&history.loaded)[0]["name"], "call_xyz");
        assert_eq!(tools(&history.loaded)[1]["status"], "completed");
        corrected(&history.older(3).await, "read", &input);
        history.close().await;
    }
}

#[tokio::test]
async fn active_text_without_results_needs_no_lookup() {
    let history = History::load("main", (1..=128).map(note).collect(), 16, Scenario::Live).await;
    assert_eq!(history.reads.len(), 1);
    history.close().await;
}

#[tokio::test]
async fn lookup_stops_after_eight_pages_on_load_and_explicit_reads() {
    let mut events = batch("read", &json!({"path":"one"}));
    events.extend((5..=13).map(note));
    events.push(result(14));
    let mut history = History::load("main", events, 1, Scenario::Sparse).await;
    assert_eq!(history.reads.len(), 9);
    assert_eq!(tools(&history.loaded)[0]["name"], "call_xyz");
    let page = history.page(3, 0, 14, 1).await;
    assert_eq!(history.reads.len(), 18);
    assert_eq!(tools(&page)[0]["name"], "call_xyz");
    history.close().await;
}

#[tokio::test]
async fn reading_from_the_head_restarts_replay_after_load_or_resume() {
    for method in ["session/load", "session/resume"] {
        let mut events = batch("read", &json!({"path":"one"}));
        events.push(result(5));
        let mut history = History::open("main", events, 1, Scenario::Interrupted, method).await;
        let first = history.page(3, 0, 5, 1).await;
        assert_eq!(tools(&first)[0]["rawInput"]["path"], "one");
        assert_eq!(tools(&first)[1]["status"], "completed");
        assert_eq!(history.page(4, 0, 5, 1).await, first);
        assert!(tools(&history.older(5).await).is_empty());
        let replay = history.page(6, 5, 5, 64).await;
        assert_eq!(tools(&replay)[0]["name"], "read");
        assert_eq!(tools(&replay)[0]["status"], "pending");
        assert_eq!(history.page(7, 5, 5, 64).await, replay);
        history.close().await;
    }
}

#[tokio::test]
async fn resume_preserves_the_open_traversal_and_reload_replaces_it() {
    let mut events = batch("read", &json!({"path":"one"}));
    events.push(result(5));
    let mut history = History::load("main", events, 1, Scenario::Interrupted).await;
    for (id, method) in [(3, "session/resume"), (5, "session/load")] {
        let frames = history.reopen(id, method).await;
        if method == "session/load" {
            assert_eq!(tools(&frames), tools(&history.loaded));
        } else {
            assert!(tools(&frames).is_empty());
        }
        assert!(tools(&history.page(id + 1, 5, 5, 64).await).is_empty());
    }
    history.close().await;
}

#[tokio::test(start_paused = true)]
async fn tool_lookup_timeout_yields_a_repairable_placeholder() {
    let input = json!({"path":"one"});
    let mut events = batch("read", &input);
    events.push(result(5));
    let mut history = History::load("main", events, 1, Scenario::StalledInput).await;
    let calls = tools(&history.loaded);
    assert_eq!(calls[0]["name"], "call_xyz");
    assert_eq!(calls[1]["status"], "completed");
    corrected(&history.older(3).await, "read", &input);
    history.close().await;
}

#[tokio::test]
async fn full_page_restarts_preserve_the_original_streamed_updates() {
    let mut events = batch("read", &json!({"path":"one"}));
    events.push(result(5));
    let mut history = History::load("main", events, 5, Scenario::Interrupted).await;
    for id in [3, 4] {
        let page = history.page(id, 0, 5, 5).await;
        assert_eq!(tools(&page), tools(&history.loaded));
    }
    history.close().await;
}

fn output_end(n: u64) -> Value {
    item(
        n,
        "output",
        "step",
        "model-output-end",
        json!({"turn_id":"t","request_id":"r","status":"completed","finish_reason":"tool_use"}),
    )
}

fn check_card(frames: &[Value], status: &str, content: Option<&str>) {
    let calls = tools(frames);
    let (head, updates) = calls.split_first().expect("missing tool card");
    assert_eq!(head["sessionUpdate"], "tool_call", "{calls:?}");
    let mut card = (*head).clone();
    for update in updates {
        assert_eq!(update["sessionUpdate"], "tool_call_update", "{calls:?}");
        let previous = card.clone();
        for (field, value) in update.as_object().unwrap() {
            card[field] = value.clone();
        }
        if previous["rawInput"].is_object() {
            assert_eq!(card["rawInput"], previous["rawInput"]);
            assert_eq!(card["title"], previous["title"]);
        }
        if previous["name"] == "read" {
            assert_eq!(card["name"], "read");
        }
        if previous["status"] == "in_progress" {
            assert_ne!(card["status"], "pending");
            if card["status"] == "in_progress" && previous["content"].is_array() {
                assert_eq!(card["content"], previous["content"]);
            }
        }
        if previous["status"] == "completed" || previous["status"] == "failed" {
            assert_eq!(card["status"], previous["status"]);
            assert_eq!(card["content"], previous["content"]);
        }
    }
    assert_eq!(card["name"], "read", "{calls:?}");
    assert_eq!(card["rawInput"], json!({"path":"one"}));
    assert_eq!(card["title"], "Read one");
    assert_eq!(card["status"], status);
    assert_eq!(card["content"][0]["content"]["text"].as_str(), content);
}

async fn check_late_header(
    mut history: History,
    mut frames: Vec<Value>,
    sequence: u64,
    failed: bool,
) {
    let status = if failed { "failed" } else { "completed" };
    let mut end = result(sequence);
    end["data"]["results"][0]["result"]["isError"] = json!(failed);
    history.live.send(end).unwrap();
    loop {
        let frame = frame(&mut history.read).await;
        let done = frame["params"]["update"]["status"] == status;
        frames.push(frame);
        if done {
            break;
        }
    }
    check_card(&frames, status, Some("done"));
    frames.extend(history.older(4).await);
    assert_eq!(history.cursor["complete"], true);
    history.close().await;
    check_card(&frames, status, Some("done"));
}

async fn delayed_read(method: &str, failed: bool) {
    let mut events = batch("read", &json!({"path":"one"}));
    events[3]["sequence"] = json!(5);
    events.insert(3, output_end(4));
    for n in (6..=36).step_by(2) {
        events.push(note(n));
        events.push(item(
            n + 1,
            &format!("applied-{n}"),
            "input",
            "applied",
            json!({"input_id":format!("note-{n}"),"mode":"append"}),
        ));
    }
    let mut history = History::open("main", events, 33, Scenario::Live, method).await;
    assert_eq!(history.cursor["before"], 5);
    assert_eq!(history.cursor["through"], 37);
    let frames = if method == "session/load" {
        assert_eq!(tools(&history.loaded)[0]["rawInput"]["path"], "one");
        let page = history.page(3, 0, 37, 32).await;
        assert_eq!(history.cursor["before"], 6);
        page
    } else {
        assert!(tools(&history.loaded).is_empty());
        Vec::new()
    };
    check_late_header(history, frames, 38, failed).await;
}

#[tokio::test]
async fn late_header_after_silent_resume_keeps_success() {
    delayed_read("session/resume", false).await;
}

#[tokio::test]
async fn late_header_after_silent_resume_keeps_failure() {
    delayed_read("session/resume", true).await;
}

#[tokio::test]
async fn late_header_in_a_new_traversal_keeps_the_intervening_result() {
    delayed_read("session/load", false).await;
}

async fn parallel_resume() -> History {
    let mut events = batch("read", &json!({"path":"one"}));
    let mut batch = events.pop().unwrap();
    for i in 1..64 {
        let id = format!("other-{i}");
        let call = json!({"id":id,"name":"read","input":{"path":id}});
        events.push(item(
            2 * i + 2,
            &format!("start-{i}"),
            "step",
            "tool-use-start",
            json!({"turn_id":"t","request_id":"r","call_id":id,"name":"read"}),
        ));
        events.push(item(
            2 * i + 3,
            &format!("use-{i}"),
            "step",
            "tool-use",
            json!({"turn_id":"t","request_id":"r","call":call}),
        ));
        batch["data"]["calls"].as_array_mut().unwrap().push(call);
    }
    events.push(output_end(130));
    batch["sequence"] = json!(131);
    let history = History::open("main", events, 128, Scenario::Live, "session/resume").await;
    assert_eq!(history.cursor["before"], 3);
    assert_eq!(history.cursor["through"], 130);
    assert!(tools(&history.loaded).is_empty());
    history.live.send(batch).unwrap();
    history
}

#[tokio::test]
async fn late_header_after_a_parallel_batch_update_is_still_announced() {
    check_late_header(parallel_resume().await, Vec::new(), 132, false).await;
}

#[tokio::test]
async fn late_header_older_name_cannot_clear_parallel_arguments() {
    let mut history = parallel_resume().await;
    let mut frames = history.finish(132).await;
    frames.extend(history.older(3).await);
    assert_eq!(history.cursor["complete"], true);
    history.close().await;
    let calls = tools(&frames);
    let last_input = calls.iter().rev().find_map(|u| u.get("rawInput")).unwrap();
    assert_eq!(last_input["path"], "one", "{calls:?}");
    check_card(&frames, "completed", Some("done"));
}

#[tokio::test]
async fn late_header_live_result_after_a_restart_never_returns_to_pending() {
    let mut events = batch("read", &json!({"path":"one"}));
    events.push(item(5,"partial","step","tool-completed",json!({"turn_id":"t","request_id":"r","call_event_id":"batch","call_id":"call_xyz","result":{"content":"early"}})));
    events.extend((6..=21).map(note));
    let mut history = History::load("main", events, 17, Scenario::Live).await;
    assert_eq!(history.cursor["before"], 5);
    let loaded = tools(&history.loaded);
    assert_eq!(loaded[0]["status"], "in_progress");
    assert_eq!(loaded[0]["content"][0]["content"]["text"], "early");
    let mut frames = history.page(3, 0, 21, 1).await;
    assert!(tools(&frames).is_empty());
    frames.extend(history.finish(22).await);
    assert!(
        tools(&frames).iter().all(|u| u["status"] != "pending"),
        "{frames:?}"
    );
    assert_eq!(tools(&history.loaded)[0]["sessionUpdate"], "tool_call");
    frames.extend(history.older(4).await);
    history.close().await;
    check_card(&frames, "completed", Some("done"));
}

#[tokio::test]
async fn late_header_reconnect_resends_an_already_read_page() {
    let mut events = batch("read", &json!({"path":"one"}));
    events.push(result(5));
    events.extend((6..=21).map(note));
    let mut history = History::load("main", events, 16, Scenario::Recover(21)).await;
    assert_eq!(history.cursor["before"], 6);
    let first = history.older(3).await;
    check_card(&first, "completed", Some("done"));
    history.live.send(Value::Null).unwrap();
    let frames = recovered_frames(&mut history.read).await;
    history.cursor = frames.last().unwrap()["params"]["update"]["_meta"]["dim/history"].clone();
    assert_eq!(history.cursor["before"], 6);
    assert_eq!(history.cursor["through"], 21);
    let second = history.older(4).await;
    history.close().await;
    assert_eq!(tools(&second), tools(&first));
    check_card(&second, "completed", Some("done"));
}

async fn reread_after_mcp_resume(pending: bool) {
    let mut events = batch("read", &json!({"path":"one"}));
    events.push(result(5));
    events.extend((6..=21).map(note));
    let mut history = History::load("main", events, 16, Scenario::McpResume(None)).await;
    assert_eq!(history.cursor["before"], 6);
    check_card(&history.page(3, 6, 21, 1).await, "completed", Some("done"));
    assert_eq!(history.cursor["before"], 5);
    assert!(tools(&history.older(4).await).is_empty());
    if pending {
        check_card(&history.page(5, 5, 21, 64).await, "pending", None);
    }
    assert!(tools(&history.reopen(6, "session/resume").await).is_empty());
    assert_eq!(history.cursor["before"], 6);
    assert_eq!(history.cursor["through"], 21);
    let page = history.older(7).await;
    history.close().await;
    check_card(&page, "completed", Some("done"));
    assert_eq!(tools(&page).len(), 4);
}

#[tokio::test]
async fn mcp_resume_replays_the_full_page_at_the_replacement_cursor() {
    reread_after_mcp_resume(false).await;
}

#[tokio::test]
async fn mcp_resume_restores_the_result_after_rereading_only_the_declaration() {
    reread_after_mcp_resume(true).await;
}

#[tokio::test]
async fn mcp_resume_on_another_default_branch_shows_the_shared_card() {
    let mut events = batch("read", &json!({"path":"one"}));
    events.push(result(5));
    events.extend((6..=20).map(note));
    let mut history = History::load("main", events, 16, Scenario::McpResume(Some(4))).await;
    assert_eq!(history.cursor["before"], 5);
    check_card(&history.loaded, "completed", Some("done"));
    assert!(tools(&history.reopen(3, "session/resume").await).is_empty());
    assert_eq!(history.cursor["before"], 5);
    assert_eq!(history.cursor["through"], 5);
    let page = history.older(4).await;
    history.close().await;
    check_card(&page, "pending", None);
}

#[tokio::test]
async fn only_a_projected_placeholder_needs_the_older_name() {
    for cap in [16, 17] {
        let mut events = start("read");
        events.extend((3..=18).map(note));
        let mut history = History::load("main", events, cap, Scenario::Live).await;
        if cap == 16 {
            assert_eq!(tools(&history.older(3).await)[0]["name"], "read");
        }
        assert!(tools(&history.page(4, 0, 18, 16).await).is_empty());
        assert_eq!(history.cursor["before"], 3);
        let live = history.finish(19).await;
        let older = history.older(5).await;
        history.close().await;
        let calls = tools(&live);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["sessionUpdate"], "tool_call");
        assert_eq!(calls[0]["status"], "completed");
        if cap == 16 {
            assert_eq!(calls[0]["name"], "call_xyz");
            assert_eq!(tools(&older)[0]["name"], "read");
        } else {
            assert_eq!(calls[0]["name"], "read");
            assert!(tools(&older).is_empty());
        }
    }
}
