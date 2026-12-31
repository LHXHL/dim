use super::*;

enum Scenario {
    Interrupted,
    Live,
    StalledInput,
    Inherited(u64),
    Recover(u64),
    HeldResume(u64),
    SlowMcp,
    SlowQuestions,
    PendingResume,
    Applied(u64),
    PagedResume,
    StreamResume,
    GoalImage,
    GoalEdit,
    ResumeFault(bool),
    LargeInputs,
    CatchUp {
        first: u64,
        stall_load: bool,
        stall_recovery: bool,
    },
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
        let servers = if matches!(scenario, Scenario::SlowMcp) {
            json!([{"type":"http","name":"fixture","url":"http://127.0.0.1:9/mcp","headers":[]}])
        } else {
            json!([])
        };
        let goal = matches!(scenario, Scenario::GoalImage);
        let slow = matches!(scenario, Scenario::SlowQuestions);
        let server = tokio::spawn(async move {
            let _home = home;
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut read = BufReader::new(read);
            let hello = frame(&mut read).await;
            let mut features = DISPLAY_FEATURES.to_vec();
            if goal {
                features.extend([
                    "session.goal",
                    "session.goal.get.run",
                    "session.goal.pause.run",
                ]);
            }
            if matches!(scenario, Scenario::CatchUp { .. }) {
                features.push("session.turn.get.inputId");
                features.push("mcp.temporary.capabilities");
            } else if matches!(
                scenario,
                Scenario::PendingResume
                    | Scenario::GoalEdit
                    | Scenario::Applied(_)
                    | Scenario::PagedResume
                    | Scenario::StreamResume
                    | Scenario::ResumeFault(_)
                    | Scenario::McpResume(_)
                    | Scenario::HeldResume(_)
                    | Scenario::Recover(_)
                    | Scenario::SlowMcp
            ) {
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
            let mut recovered = false;
            let mut parent_failed = false;
            let mut stall = matches!(
                scenario,
                Scenario::StalledInput
                    | Scenario::CatchUp {
                        stall_load: true,
                        ..
                    }
            );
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
                            send(&mut write, hello_reply(&hello, &features)).await;
                            recovered = true;
                            continue;
                        }
                        if event["method"] == "session.model.progress" {
                            send(&mut write,event).await;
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
                    let first = match scenario {
                        Scenario::PagedResume if attaches == 2 => Some(10),
                        Scenario::GoalEdit if attaches == 2 && !recovered => Some(8),
                        Scenario::HeldResume(first) if attaches == 2 => {
                            requests.send(request.clone()).unwrap();
                            incoming.recv().await.unwrap();
                            stall = true;
                            Some(first)
                        }
                        Scenario::HeldResume(_) => {
                            stall = false;
                            None
                        }
                        Scenario::CatchUp {
                            first,
                            stall_recovery,
                            ..
                        } if attaches == 2 => {
                            stall = stall_recovery;
                            (!recovered).then_some(first)
                        }
                        _ => None,
                    };
                    if let Some(first) = first {
                        for event in items
                            .iter()
                            .filter(|e| e["sequence"].as_u64().unwrap() > first)
                        {
                            send(&mut write,json!({"jsonrpc":"2.0","method":"session.event","params":{"sessionId":"session","branchId":branch,"event":event}})).await;
                        }
                    }
                }
                let head = match scenario {
                    Scenario::PendingResume
                    | Scenario::PagedResume
                    | Scenario::StreamResume
                    | Scenario::ResumeFault(_)
                        if attaches == 1 =>
                    {
                        10
                    }
                    Scenario::GoalEdit | Scenario::GoalImage if attaches == 1 => 8,
                    Scenario::SlowMcp | Scenario::LargeInputs if attaches == 1 => 4,
                    Scenario::Applied(first)
                    | Scenario::Recover(first)
                    | Scenario::HeldResume(first)
                    | Scenario::CatchUp { first, .. }
                        if attaches == 1 =>
                    {
                        first
                    }
                    _ => head,
                };
                let (branch, cut, head, main_head) = match scenario {
                    Scenario::GoalEdit if branch == "child" => ("child", 2, head, 2),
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
                        if matches!(scenario, Scenario::StreamResume)
                            && through == 14
                            && args["before"] == 13
                            && !parent_failed
                        {
                            parent_failed = true;
                            continue;
                        }
                        if let Scenario::ResumeFault(timeout) = scenario
                            && args["before"] == 13
                            && !parent_failed
                        {
                            parent_failed = true;
                            if !timeout {
                                send(&mut write,json!({"jsonrpc":"2.0","id":id,"error":{"code":-32602,"message":"page unavailable"}})).await;
                            }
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
                        if args["before"].is_number()
                            && through == head
                            && std::mem::take(&mut stall)
                        {
                            continue;
                        }
                        if args["before"].is_null() && args["through"].is_null() {
                            args["limit"] = json!(cap);
                        }
                        if matches!(scenario, Scenario::LargeInputs) && args["before"].is_number() {
                            args["limit"] = json!(1);
                        }
                        if matches!(scenario, Scenario::Sparse)
                            || matches!(
                                scenario,
                                Scenario::PagedResume
                                    | Scenario::StreamResume
                                    | Scenario::ResumeFault(_)
                            ) && args["limit"] != 64
                        {
                            args["limit"] = json!(1);
                        }
                        if args["through"].is_null() && cut == 0 {
                            args["through"] = json!(head);
                        }
                        if matches!(scenario, Scenario::GoalEdit) {
                            args["through"] = json!(through);
                            timeline_page(&items, &args)
                        } else if cut > 0 && args["branchId"] == "child" {
                            timeline_page(&[note(1)], &args)
                        } else {
                            timeline_page(&items, &args)
                        }
                    }
                    "session.mcp_temporary.attach" => {
                        if recovered {
                            tokio::time::sleep(Duration::from_secs(3)).await;
                        }
                        json!({})
                    }
                    "session.mcp_temporary.renew" | "session.mcp_temporary.detach" => json!({}),
                    "session.turn.get" if recovered && matches!(scenario, Scenario::SlowMcp) => {
                        tokio::time::sleep(Duration::from_secs(24)).await;
                        stall = true;
                        requests.send(request.clone()).unwrap();
                        serve_empty(&mut write, method, &request).await;
                        continue;
                    }
                    "session.submit" => {
                        requests.send(args).unwrap();
                        json!({"event":items[1]})
                    }
                    "session.input_lookup" => json!({"status":"accepted","event":items[1]}),
                    "session.turn.get" if args["inputId"] == "B" => {
                        let end = items.iter().find(|e| e["id"] == "owned-end").unwrap();
                        let data: dim_agent_types::TurnEndData =
                            serde_json::from_value(end["data"].clone()).unwrap();
                        json!({"branchId":branch,"through":through,"turn":{"turnId":data.turn_id,"sequence":20,"ended":true,"outcome":data.outcome}})
                    }
                    "session.turn.get" if matches!(scenario, Scenario::StreamResume) => {
                        let count = if attaches == 1 { 0 } else { 6 };
                        json!({"branchId":branch,"through":through,"turn":{"turnId":"t","sequence":10,"ended":false},"output":{"requestId":"r","textCharacters":count,"thinkingCharacters":0}})
                    }
                    "session.turn.get" if matches!(scenario, Scenario::Live) => {
                        json!({"branchId":branch,"through":through,"turn":{"turnId":"t","sequence":1,"ended":false}})
                    }
                    "session.model.get" => json!({"branchId":branch,"through":through}),
                    "session.methods" if goal => {
                        let methods = [
                            "session.goal.get",
                            "session.goal.set",
                            "session.goal.pause",
                            "session.goal.resume",
                            "session.goal.clear",
                        ]
                        .map(|name| json!({"name":name,"mutating":name!="session.goal.get"}));
                        json!({"methods":methods})
                    }
                    "session.goal.set" => json!({"sequence":9}),
                    "session.goal.get" if args["run"] == 9 && !recovered => {
                        json!({"branchId":branch,"through":10,"goal":{"objective":"Test","status":{"kind":"active"},"evaluator":false},"run":{"status":"active"}})
                    }
                    "session.goal.get" if args["run"] == 9 => {
                        json!({"branchId":branch,"through":head,"goal":null,"run":{"status":"stopped","turnId":"t"}})
                    }
                    "session.goal.get" => json!({"branchId":branch,"through":head,"goal":null}),
                    "session.turn.get" if args["turnId"] == "t" => {
                        json!({"branchId":branch,"through":head,"turn":{"turnId":"t","sequence":10,"ended":true,"outcome":{"status":"failed","error":"fixture rate limit"}}})
                    }
                    "session.methods" => {
                        serve_methods(&mut write, &request).await;
                        continue;
                    }
                    "attachment.read" => {
                        requests.send(request.clone()).unwrap();
                        if args["offset"] == 0 {
                            json!({"data":"YWJj","eof":false})
                        } else {
                            json!({"data":"","eof":true})
                        }
                    }
                    "session.input.pending"
                        if matches!(scenario, Scenario::GoalEdit) && attaches == 1 =>
                    {
                        let edit = items.iter().find(|e| e["id"] == "edit").unwrap();
                        json!({"branchId":branch,"through":through,"inputs":[{
                            "inputId":"edit","sequence":edit["sequence"],"mode":"append","applied":true,"user":null
                        }],"next":null})
                    }
                    "session.input.pending"
                        if matches!(scenario, Scenario::Applied(_)) && attaches == 1 =>
                    {
                        let inputs: Vec<_> = items.iter().filter(|e|e["sequence"].as_u64().unwrap() <= through && e["name"]=="message").map(|e|
                            json!({"inputId":e["id"],"sequence":e["sequence"],"mode":"append","applied":true,"user":e["data"]["user"]})).collect();
                        json!({"branchId":branch,"through":through,"inputs":inputs,"next":null})
                    }
                    "session.input.pending"
                        if attaches == 2 && matches!(scenario, Scenario::PendingResume) =>
                    {
                        json!({"branchId":branch,"through":through,"inputs":[{
                            "inputId":"A","sequence":11,"mode":"queue","applied":false,
                            "user":queued(11,"A")["data"]["user"]
                        }],"next":null})
                    }
                    "session.question.pending" if slow && args["branchId"] == "main" => {
                        tokio::time::sleep(Duration::from_secs(31)).await;
                        serve_empty(&mut write, method, &request).await;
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
        let capabilities = if goal {
            json!({"_meta":{"lody":{"subagentEvents":{"version":1}}}})
        } else {
            json!({})
        };
        send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":capabilities}})).await;
        assert!(reply_long(&mut read, 1).await["error"].is_null());
        send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":method,"params":{"sessionId":"session","cwd":cwd,"mcpServers":servers}})).await;
        let mut loaded = Vec::new();
        let cursor = loop {
            let mut line = String::new();
            tokio::time::timeout(Duration::from_secs(45), read.read_line(&mut line))
                .await
                .unwrap()
                .unwrap();
            let message: Value = serde_json::from_str(&line).unwrap();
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

    async fn reconnect(&mut self) -> Vec<Value> {
        self.live.send(Value::Null).unwrap();
        let mut frames = Vec::new();
        loop {
            let msg = read_frame_long(&mut self.read).await.unwrap();
            let cursor = &msg["params"]["update"]["_meta"]["dim/history"];
            if cursor["replace"] == true {
                self.cursor = cursor.clone();
                return frames;
            }
            frames.push(msg);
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

fn queued(sequence: u64, id: &str) -> Value {
    item(
        sequence,
        id,
        "input",
        "message",
        json!({"mode":"queue","user":{"content":[{"type":"text","text":id}]}}),
    )
}

fn consumed(sequence: u64, id: &str) -> Value {
    item(
        sequence,
        &format!("consume-{id}"),
        "input",
        "consumed",
        json!({"input_id":id}),
    )
}

async fn retry_body(branch: &'static str) {
    for method in ["page", "reconnect", "resume"] {
        let mut events: Vec<_> = (1..=20).map(note).collect();
        events[1] = queued(2, "A");
        events.push(consumed(21, "A"));
        let scenario = Scenario::CatchUp {
            first: 21,
            stall_load: true,
            stall_recovery: false,
        };
        let mut history = History::load(branch, events, 16, scenario).await;
        assert_eq!(
            history.cursor,
            json!({"before":22,"through":21,"complete":false})
        );
        let mut frames = std::mem::take(&mut history.loaded);
        match method {
            "resume" => frames.extend(history.reopen(3, "session/resume").await),
            "reconnect" => {
                frames.extend(history.reconnect().await);
                assert_eq!(history.reads.len(), 3);
            }
            _ => {}
        }
        assert!(update_text(&frames, "user_message_chunk").is_empty());
        assert_eq!(history.cursor["before"], 22);
        assert_eq!(history.cursor["through"], 21);
        frames.extend(history.older(4).await);
        assert_eq!(update_text(&frames, "user_message_chunk"), ["A"]);
        history.close().await;
    }
}

#[tokio::test(start_paused = true)]
async fn root_retries_the_snapshot_edge_after_an_input_timeout() {
    retry_body("main").await;
}

#[tokio::test(start_paused = true)]
async fn child_retries_the_snapshot_edge_after_an_input_timeout() {
    retry_body("child").await;
}

#[tokio::test(start_paused = true)]
async fn reconnect_delivers_new_consumptions_or_keeps_them_reachable() {
    for stall_load in [false, true] {
        for stall_recovery in [false, true] {
            let mut events: Vec<_> = (1..=20).map(note).collect();
            events[1] = queued(2, "B");
            events[2] = queued(3, "A");
            if stall_load {
                events.push(consumed(21, "A"));
            }
            let first = events.len() as u64;
            events.push(consumed(first + 1, "B"));
            let scenario = Scenario::CatchUp {
                first,
                stall_load,
                stall_recovery,
            };
            let mut history = History::load("main", events, 16, scenario).await;
            let before = if stall_load { 22 } else { 5 };
            assert_eq!(history.cursor["before"], before);
            let mut frames = history.reconnect().await;
            assert_eq!(
                history.cursor["before"],
                if stall_recovery { first + 2 } else { before }
            );
            assert_eq!(
                update_text(&frames, "user_message_chunk").len(),
                usize::from(!stall_recovery)
            );
            frames.extend(history.older(3).await);
            let mut messages = update_text(&frames, "user_message_chunk");
            messages.sort();
            assert_eq!(
                messages,
                if stall_load {
                    vec!["A", "B"]
                } else {
                    vec!["B"]
                }
            );
            history.close().await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn clipped_consumption_still_settles_the_recovered_prompt() {
    for status in ["completed", "cancelled", "failed"] {
        let mut events: Vec<_> = (1..=19).map(note).collect();
        events[1] = queued(2, "B");
        events[2] = queued(3, "A");
        events.push(item(20, "turn", "turn", "start", json!({"turn_id":"t"})));
        events.push(consumed(21, "B"));
        let mut outcome = json!({"turn_id":"t","status":status});
        if status == "failed" {
            events.push(item(22,"limited","step","model-output-end",json!({
                "turn_id":"t","request_id":"model","status":"failed","error":"fixture rate limit",
                "failure":{"kind":"rate_limited","status":429,"attempts":2,"waitedMs":0,"retried":true}
            })));
            outcome["error"] = json!("fixture rate limit");
        } else {
            events.push(note(22));
            outcome["reason"] = json!(if status == "completed" {
                "end_turn"
            } else {
                "cancelled"
            });
        }
        events.push(item(23, "owned-end", "turn", "end", outcome.clone()));
        events.push(item(
            24,
            "next",
            "turn",
            "start",
            json!({"turn_id":"other"}),
        ));
        events.push(consumed(25, "A"));
        let scenario = Scenario::CatchUp {
            first: 1,
            stall_load: false,
            stall_recovery: true,
        };
        let mut history = History::load("main", events, 16, scenario).await;
        send(&mut history.write,json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"sessionId":"session","prompt":[{"type":"text","text":"B"}]}})).await;
        while history.reads.recv().await.unwrap()["submissionId"].is_null() {}
        let frames = history.reconnect().await;
        assert_eq!(history.cursor["before"], 26);
        assert!(update_text(&frames, "user_message_chunk").is_empty());
        let replies: Vec<_> = frames.iter().filter(|f| f["id"] == 3).collect();
        assert_eq!(replies.len(), 1, "{frames:?}");
        let reply = replies[0];
        if status == "failed" {
            assert_eq!(reply["error"]["code"], -32001);
            assert_eq!(reply["error"]["message"], "fixture rate limit");
            assert_eq!(
                reply["error"]["data"],
                json!({"code":"turn_failed","errorKind":"rate_limit"})
            );
        } else {
            assert_eq!(reply["result"]["stopReason"], outcome["reason"], "{reply}");
        }
        let retry = history.page(4, 26, 25, 1).await;
        assert_eq!(update_text(&retry, "user_message_chunk"), ["A"]);
        assert!(retry.iter().all(|f| f["id"] != 3));
        history.close().await;
    }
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
    let mut history = History::open(
        "child",
        events,
        16,
        Scenario::Inherited(10),
        "session/resume",
    )
    .await;
    let old = history.page(3, 5, 5, 1).await;
    let calls = tools(&old);
    assert_eq!(calls.len(), 1, "{old:?}");
    assert_eq!(calls[0]["name"], "read");
    assert_eq!(calls[0]["status"], "pending");
    let newer = history.page(4, 5, 10, 1).await;
    assert!(tools(&newer).is_empty());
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
        } else {
            assert_eq!(calls.len(), 1);
        }
        let mut delivered = std::mem::take(&mut history.loaded);
        delivered.extend(frames);
        delivered.extend(history.older(3).await);
        check_card(&delivered, "completed", Some("done"));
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
    let mut history = History::open("main", events, 5, Scenario::BatchEdge, "session/resume").await;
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
    assert!(tools(&page).is_empty());
    history.close().await;
}

#[tokio::test]
async fn rereads_repeat_messages_but_keep_the_delivered_result() {
    for method in ["session/load", "session/resume"] {
        let mut events = batch("read", &json!({"path":"one"}));
        events.extend([result(5), queued(6, "A"), consumed(7, "A")]);
        let mut history = History::open("main", events, 3, Scenario::Interrupted, method).await;
        let mut frames = std::mem::take(&mut history.loaded);
        for id in 3..=4 {
            let page = history.page(id, 0, 7, 3).await;
            assert_eq!(update_text(&page, "user_message_chunk"), ["A"]);
            if id == 4 || method == "session/load" {
                assert!(tools(&page).is_empty());
            }
            frames.extend(page);
            check_card(&frames, "completed", Some("done"));
        }
        for (id, through) in [(5, 7), (6, 7), (7, 5)] {
            assert!(tools(&history.page(id, 5, through, 64).await).is_empty());
        }
        history.close().await;
    }
}

#[tokio::test]
async fn resume_preserves_the_delivered_card_and_reload_replaces_it() {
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
async fn full_page_rereads_do_not_repeat_streamed_tool_updates() {
    let mut events = batch("read", &json!({"path":"one"}));
    events.push(result(5));
    let mut history = History::load("main", events, 5, Scenario::Interrupted).await;
    for id in [3, 4] {
        let page = history.page(id, 0, 5, 5).await;
        assert!(tools(&page).is_empty());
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
    let mut announced = std::collections::HashSet::new();
    for update in frames.iter().map(|frame| &frame["params"]["update"]) {
        if let Some(id) = update["toolCallId"].as_str() {
            assert_eq!(
                announced.insert(id),
                update["sessionUpdate"] == "tool_call",
                "{update}"
            );
        }
    }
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
        let mut frames = std::mem::take(&mut history.loaded);
        frames.extend(history.page(3, 0, 37, 32).await);
        assert_eq!(history.cursor["before"], 6);
        frames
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
async fn late_header_during_a_reread_keeps_the_intervening_result() {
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
async fn late_header_live_result_after_a_reread_never_returns_to_pending() {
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
    let mut delivered = std::mem::take(&mut history.loaded);
    delivered.extend(frames);
    delivered.extend(history.older(4).await);
    history.close().await;
    check_card(&delivered, "completed", Some("done"));
}

#[tokio::test]
async fn reconnect_and_resume_keep_the_delivered_page_boundary() {
    for resume in [true, false] {
        let mut events = batch("read", &json!({"path":"one"}));
        events.push(result(5));
        events.extend((6..=21).map(note));
        let mut history = History::load("main", events, 16, Scenario::McpResume(None)).await;
        let first = history.page(3, 6, 21, 1).await;
        check_card(&first, "completed", Some("done"));
        assert_eq!(history.cursor["before"], 5);
        let frames = if resume {
            history.reopen(4, "session/resume").await
        } else {
            history.reconnect().await
        };
        assert!(tools(&frames).is_empty());
        assert_eq!(history.cursor["before"], 5);
        assert_eq!(history.cursor["through"], 21);
        assert!(tools(&history.older(5).await).is_empty());
        assert!(tools(&history.page(6, 6, 21, 64).await).is_empty());
        history.close().await;
    }
}

#[tokio::test]
async fn a_replacement_cursor_never_reopens_a_finished_card() {
    for resume in [true, false] {
        for (failed, head) in [(false, 15), (true, 15), (false, 32), (true, 32)] {
            let mut events = batch("read", &json!({"path":"one"}));
            events.extend((5..=8).map(note));
            let mut end = result(9);
            end["data"]["results"][0]["result"]["isError"] = json!(failed);
            events.push(end);
            events.extend((10..=head).map(note));
            let scenario = Scenario::CatchUp {
                first: 12,
                stall_load: false,
                stall_recovery: false,
            };
            let mut history = History::load("main", events, 8, scenario).await;
            let mut frames = std::mem::take(&mut history.loaded);
            let status = if failed { "failed" } else { "completed" };
            check_card(&frames, status, Some("done"));
            assert_eq!(history.cursor["before"], 5);
            if resume {
                frames.extend(history.reopen(3, "session/resume").await);
            } else {
                frames.extend(history.reconnect().await);
            }
            let cursor = history.cursor.clone();
            frames.extend(history.older(4).await);
            check_card(&frames, status, Some("done"));
            assert_eq!(cursor["before"], if resume || head == 15 { 5 } else { 25 });
            if resume || head == 15 {
                assert!(tools(&history.page(5, 8, head, 64).await).is_empty());
            }
            history.close().await;
        }
    }
}

#[tokio::test]
async fn a_result_in_the_disconnect_gap_advances_the_existing_card() {
    let mut events = batch("read", &json!({"path":"one"}));
    events.push(item(
        5,
        "starting",
        "step",
        "tool-start",
        json!({"turn_id":"t","request_id":"r","call_event_id":"batch","call_id":"call_xyz"}),
    ));
    events.push(result(6));
    events.extend((7..=24).map(note));
    let mut history = History::load("main", events, 16, Scenario::Recover(5)).await;
    let mut frames = std::mem::take(&mut history.loaded);
    check_card(&frames, "in_progress", None);
    frames.extend(history.reconnect().await);
    assert_eq!(history.cursor["before"], 9);
    frames.extend(history.older(3).await);
    check_card(&frames, "completed", Some("done"));
    history.close().await;
}

#[tokio::test]
async fn same_connection_resume_delivers_the_new_suffix_after_reply_once() {
    let mut events = batch("read", &json!({"path":"one"}));
    events.extend([queued(5, "A"), result(6), consumed(7, "A")]);
    let scenario = Scenario::CatchUp {
        first: 5,
        stall_load: false,
        stall_recovery: false,
    };
    let mut history = History::load("main", events, 16, scenario).await;
    let mut frames = std::mem::take(&mut history.loaded);
    let before_reply = history.reopen(3, "session/resume").await;
    assert!(tools(&before_reply).is_empty());
    assert!(update_text(&before_reply, "user_message_chunk").is_empty());
    let suffix = history.page(4, 2, 7, 1).await;
    assert_eq!(tools(&suffix).len(), 1);
    assert_eq!(update_text(&suffix, "user_message_chunk"), ["A"]);
    frames.extend(suffix);
    check_card(&frames, "completed", Some("done"));
    let mut unchanged = history.reopen(5, "session/resume").await;
    unchanged.extend(history.page(6, 2, 7, 1).await);
    assert!(
        unchanged
            .iter()
            .all(|f| f["params"]["update"]["sessionUpdate"] == "available_commands_update"),
        "{unchanged:?}"
    );
    history.close().await;
}

#[tokio::test]
async fn resume_keeps_streamed_text_offsets() {
    for text in ["abc", "abcDEF"] {
        let events = vec![
            item(1, "start", "turn", "start", json!({"turn_id":"t"})),
            item(
                2,
                "text",
                "step",
                "text",
                json!({"turn_id":"t","request_id":"r","delta":text}),
            ),
        ];
        let mut history = History::load(
            "main",
            events,
            16,
            Scenario::CatchUp {
                first: 1,
                stall_load: false,
                stall_recovery: false,
            },
        )
        .await;
        history.live.send(json!({"jsonrpc":"2.0","method":"session.model.progress","params":{"sessionId":"session","branchId":"main","requestId":"r","text":"abc","textOffset":0,"thinking":"","thinkingOffset":0}})).unwrap();
        let mut frames = vec![frame(&mut history.read).await];
        assert_eq!(update_text(&frames, "agent_message_chunk"), ["abc"]);
        frames.extend(history.reopen(3, "session/resume").await);
        frames.extend(history.page(4, 2, 2, 1).await);
        assert_eq!(update_text(&frames, "agent_message_chunk").concat(), text);
        history.close().await;
    }
}

#[tokio::test]
async fn resume_finds_a_consumption_missing_from_both_subscriptions() {
    let mut history = History::load(
        "main",
        vec![note(1), queued(2, "A"), note(3), note(4), consumed(5, "A")],
        2,
        Scenario::Recover(3),
    )
    .await;
    let mut frames = history.reopen(3, "session/resume").await;
    assert_eq!(history.reads.len(), 2);
    frames.extend(history.older(4).await);
    assert_eq!(update_text(&frames, "user_message_chunk"), ["A"]);
    history.close().await;
}

#[tokio::test]
async fn resume_keeps_a_cursor_for_a_message_missing_from_both_windows() {
    let mut history = History::load(
        "main",
        vec![
            note(1),
            queued(2, "A"),
            note(3),
            note(4),
            note(5),
            consumed(6, "A"),
        ],
        2,
        Scenario::Recover(4),
    )
    .await;
    let mut frames = history.reopen(3, "session/resume").await;
    assert_eq!(history.reads.len(), 2);
    assert_eq!(history.cursor["before"], 7);
    frames.extend(history.older(4).await);
    assert_eq!(update_text(&frames, "user_message_chunk"), ["A"]);
    history.close().await;
}

#[tokio::test]
async fn a_load_joining_resume_still_replays_the_queued_input() {
    let mut history = History::load(
        "main",
        vec![
            note(1),
            queued(2, "A"),
            note(3),
            note(4),
            note(5),
            consumed(6, "A"),
        ],
        2,
        Scenario::HeldResume(4),
    )
    .await;
    send(&mut history.write,json!({"jsonrpc":"2.0","id":3,"method":"session/resume","params":{"sessionId":"session","cwd":history.cwd,"mcpServers":[]}})).await;
    while history.reads.recv().await.unwrap()["method"] != "session.attach" {}
    send(&mut history.write,json!({"jsonrpc":"2.0","id":4,"method":"session/load","params":{"sessionId":"session","cwd":history.cwd,"mcpServers":[]}})).await;
    send(&mut history.write,json!({"jsonrpc":"2.0","id":5,"method":"session/load","params":{"sessionId":"session","cwd":"/","mcpServers":[]}})).await;
    assert_eq!(reply(&mut history.read, 5).await["error"]["code"], -32602);
    history.live.send(Value::Null).unwrap();
    let mut frames = Vec::new();
    let mut replies = Vec::new();
    while replies.len() < 2 {
        let frame = frame(&mut history.read).await;
        if let Some(id) = frame["id"].as_u64() {
            assert!(frame["error"].is_null(), "{frame}");
            replies.push(id);
        }
        frames.push(frame);
    }
    replies.sort();
    assert_eq!(replies, [3, 4]);
    assert_eq!(update_text(&frames, "user_message_chunk"), ["A"]);
    history.close().await;
}

#[tokio::test(start_paused = true)]
async fn reconnect_restores_mcp_before_spending_the_remaining_time_on_input() {
    let mut history = History::load(
        "main",
        vec![
            note(1),
            queued(2, "A"),
            note(3),
            note(4),
            note(5),
            consumed(6, "A"),
        ],
        2,
        Scenario::SlowMcp,
    )
    .await;
    history.live.send(Value::Null).unwrap();
    while history.reads.recv().await.unwrap()["method"] != "session.turn.get" {}
    let cursor = loop {
        let f = read_frame_long(&mut history.read).await.unwrap();
        let cursor = &f["params"]["update"]["_meta"]["dim/history"];
        if cursor["replace"] == true {
            break cursor.clone();
        }
    };
    assert_eq!(cursor["before"], 7);
    history.cursor = cursor;
    assert_eq!(
        update_text(&history.older(3).await, "user_message_chunk"),
        ["A"]
    );
    history.close().await;
}

#[tokio::test]
async fn reconnect_keeps_large_inputs_reachable_when_the_reader_pauses() {
    for in_window in [false, true] {
        let (a, b) = large_parent_items();
        let mut events = (1..=4).map(note).collect::<Vec<_>>();
        events.extend([a, b, note(7), consumed(8, "a-body"), consumed(9, "b-body")]);
        let mut history = History::load(
            "main",
            events,
            if in_window { 4 } else { 3 },
            Scenario::LargeInputs,
        )
        .await;
        history.live.send(Value::Null).unwrap();
        while history.reads.recv().await.unwrap()["before"] != 6 {}
        let mut frames = Vec::new();
        loop {
            let f = read_frame_long(&mut history.read).await.unwrap();
            let cursor = &f["params"]["update"]["_meta"]["dim/history"];
            if cursor["replace"] == true {
                history.cursor = cursor.clone();
                break;
            }
            frames.push(f);
        }
        if !in_window {
            assert_eq!(history.cursor["before"], 9);
            frames.extend(history.older(3).await);
        }
        let texts = update_text(&frames, "user_message_chunk");
        assert_eq!(texts.len(), 2);
        let expected = if in_window { *b"ab" } else { *b"ba" };
        for (body, byte) in texts.iter().zip(expected) {
            assert_eq!(body.len(), 8 * 1024 * 1024);
            assert!(body.bytes().all(|b| b == byte));
        }
        history.close().await;
    }
}

#[tokio::test(start_paused = true)]
async fn cancelling_a_resume_does_not_cancel_the_open_subscription() {
    let events = vec![
        note(1),
        note(2),
        queued(3, "A"),
        note(4),
        note(5),
        consumed(6, "A"),
    ];
    let mut history = History::load("main", events, 2, Scenario::HeldResume(4)).await;
    assert_eq!(history.cursor["before"], 3);
    send(&mut history.write,json!({"jsonrpc":"2.0","id":3,"method":"session/resume","params":{"sessionId":"session","cwd":history.cwd,"mcpServers":[]}})).await;
    assert_eq!(history.reads.recv().await.unwrap()["branchId"], "main");
    assert_eq!(
        history.reads.recv().await.unwrap()["method"],
        "session.attach"
    );
    send(
        &mut history.write,
        json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":3}}),
    )
    .await;
    assert_eq!(reply(&mut history.read, 3).await["error"]["code"], -32800);
    history.live.send(Value::Null).unwrap();
    let mut frames = Vec::new();
    loop {
        let message = frame(&mut history.read).await;
        let arrived = message["params"]["update"]["sessionUpdate"] == "user_message_chunk";
        frames.push(message);
        if arrived {
            break;
        }
    }
    frames.extend(history.older(4).await);
    assert_eq!(history.cursor["through"], 4);
    assert_eq!(update_text(&frames, "user_message_chunk"), ["A"]);
    history.close().await;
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
        let mut history =
            History::open("main", events, cap, Scenario::Live, "session/resume").await;
        let mut frames = std::mem::take(&mut history.loaded);
        assert!(tools(&history.page(4, 0, 18, 16).await).is_empty());
        assert_eq!(history.cursor["before"], 3);
        let live = history.finish(19).await;
        let older = history.older(5).await;
        history.close().await;
        frames.extend(live);
        let calls = tools(&frames);
        assert_eq!(calls[0]["sessionUpdate"], "tool_call");
        assert_eq!(calls.last().unwrap()["status"], "completed");
        if cap == 16 {
            assert_eq!(calls[0]["name"], "call_xyz");
            assert_eq!(tools(&older)[0]["name"], "read");
        } else {
            assert_eq!(calls[0]["name"], "read");
            assert!(tools(&older).is_empty());
        }
    }
}

fn delta(n: u64, request: &str, text: &str) -> Value {
    item(
        n,
        &format!("text-{n}"),
        "step",
        "text",
        json!({"turn_id":"t","request_id":request,"delta":text}),
    )
}

async fn resume_queued_message(pending: bool) {
    let mut events: Vec<_> = (1..=10).map(note).collect();
    let scenario = if pending {
        Scenario::PendingResume
    } else {
        events.push(queued(11, "A"));
        Scenario::CatchUp {
            first: 10,
            stall_load: false,
            stall_recovery: false,
        }
    };
    events.extend([note(12), note(13)]);
    let mut history = History::load("main", events, 2, scenario).await;
    let mut frames = history.reopen(3, "session/resume").await;
    history.live.send(consumed(14, "A")).unwrap();
    history.live.send(delta(15, "r", "end")).unwrap();
    while update_text(&frames, "agent_message_chunk").is_empty() {
        frames.push(frame(&mut history.read).await);
    }
    assert_eq!(update_text(&frames, "user_message_chunk"), ["A"]);
    assert_eq!(history.cursor["before"], 9);
    assert_eq!(history.reads.len(), 3);
    history.close().await;
}

#[tokio::test]
async fn resume_keeps_a_queued_message_from_an_older_page() {
    resume_queued_message(false).await;
}

#[tokio::test]
async fn resume_keeps_a_queued_message_from_the_pending_snapshot() {
    resume_queued_message(true).await;
}

#[tokio::test]
async fn resume_aligns_a_streamed_prefix_on_the_second_page() {
    let events = vec![
        item(1, "start", "turn", "start", json!({"turn_id":"t"})),
        delta(2, "r", "abc"),
        note(3),
        delta(4, "r", "DEF"),
    ];
    let mut history = History::load(
        "main",
        events,
        2,
        Scenario::CatchUp {
            first: 1,
            stall_load: false,
            stall_recovery: false,
        },
    )
    .await;
    history.live.send(json!({"jsonrpc":"2.0","method":"session.model.progress","params":{"sessionId":"session","branchId":"main","requestId":"r","text":"abc","textOffset":0,"thinking":"","thinkingOffset":0}})).unwrap();
    let mut frames = vec![frame(&mut history.read).await];
    assert_eq!(update_text(&frames, "agent_message_chunk"), ["abc"]);
    frames.extend(history.reopen(3, "session/resume").await);
    frames.extend(history.page(4, 2, 4, 1).await);
    assert_eq!(update_text(&frames, "agent_message_chunk"), ["abc", "DEF"]);
    assert_eq!(history.reads.len(), 4);
    history.close().await;
}

#[tokio::test]
async fn resume_leaves_the_gap_before_eight_extra_pages_for_scrolling() {
    let mut events: Vec<_> = (1..=10).map(note).collect();
    events.extend((11..=21).map(|n| delta(n, &format!("r{n}"), &n.to_string())));
    let mut history = History::load("main", events, 1, Scenario::PagedResume).await;
    let mut frames = history.reopen(3, "session/resume").await;
    assert_eq!(history.cursor["before"], 13);
    assert_eq!(history.reads.len(), 10);
    frames.extend(history.page(4, 2, 21, 1).await);
    assert_eq!(
        update_text(&frames, "agent_message_chunk"),
        ["13", "14", "15", "16", "17", "18", "19", "20", "21"]
    );
    let older = history.page(5, 13, 21, 64).await;
    assert_eq!(update_text(&older, "agent_message_chunk"), ["11", "12"]);
    history.close().await;
}

#[tokio::test]
async fn resume_uses_the_page_boundary_across_hidden_events() {
    let mut events: Vec<_> = (1..=10).map(note).collect();
    events.extend([
        note(11),
        queued(13, "A"),
        consumed(15, "A"),
        delta(16, "r", "ok"),
    ]);
    let mut history = History::load(
        "main",
        events,
        4,
        Scenario::CatchUp {
            first: 10,
            stall_load: false,
            stall_recovery: false,
        },
    )
    .await;
    let mut frames = history.reopen(3, "session/resume").await;
    assert_eq!(history.cursor["before"], 7);
    assert_eq!(history.reads.len(), 2);
    frames.extend(history.older(4).await);
    assert_eq!(update_text(&frames, "user_message_chunk"), ["A"]);
    assert_eq!(update_text(&frames, "agent_message_chunk"), ["ok"]);
    history.close().await;
}

#[tokio::test]
async fn reconnect_defers_a_file_image_lookup_until_scrolling() {
    let mut image = queued(2, "A");
    image["data"]["user"]["content"][0] =
        json!({"type":"image","source":{"type":"file","fileId":"img","mediaType":"image/png"}});
    let mut history = History::load(
        "main",
        vec![note(1), image, note(3), note(4), note(5), consumed(6, "A")],
        2,
        Scenario::Recover(4),
    )
    .await;
    let frames = history.reconnect().await;
    assert!(
        frames
            .iter()
            .all(|f| f["params"]["update"]["sessionUpdate"] != "user_message_chunk")
    );
    assert_eq!(history.cursor["before"], 7);
    while let Ok(request) = history.reads.try_recv() {
        assert_ne!(request["method"], "attachment.read");
    }
    let older = history.older(3).await;
    let images: Vec<_> = older
        .iter()
        .filter(|f| f["params"]["update"]["sessionUpdate"] == "user_message_chunk")
        .collect();
    assert_eq!(images.len(), 1);
    assert_eq!(images[0]["params"]["update"]["content"]["data"], "YWJj");
    history.close().await;
}

#[tokio::test(start_paused = true)]
async fn opening_waits_for_a_slow_pending_questions_page() {
    let history = History::load("main", vec![note(1)], 2, Scenario::SlowQuestions).await;
    history.close().await;
}

#[tokio::test(start_paused = true)]
async fn resume_keeps_the_last_page_on_timeout_and_propagates_read_errors() {
    for timeout in [false, true] {
        let mut events: Vec<_> = (1..=10).map(note).collect();
        events.extend((11..=14).map(|n| delta(n, &format!("r{n}"), &n.to_string())));
        let mut history = History::load("main", events, 1, Scenario::ResumeFault(timeout)).await;
        send(&mut history.write,json!({"jsonrpc":"2.0","id":3,"method":"session/resume","params":{"sessionId":"session","cwd":history.cwd,"mcpServers":[]}})).await;
        let response = reply_long(&mut history.read, 3).await;
        if timeout {
            assert_eq!(response["result"]["_meta"]["dim/history"]["before"], 13);
            let frames = history.page(4, 2, 14, 1).await;
            assert_eq!(update_text(&frames, "agent_message_chunk"), ["13", "14"]);
            let older = history.page(5, 13, 14, 64).await;
            assert_eq!(update_text(&older, "agent_message_chunk"), ["11", "12"]);
        } else {
            assert!(response["error"].is_object(), "{response}");
        }
        history.close().await;
    }
}

fn applied_notes(count: u64) -> Vec<Value> {
    let mut events = Vec::new();
    for n in 1..=count {
        let sequence = 2 * n - 1;
        let mut message = note(sequence);
        message["data"]["user"]["content"][0]["text"] = message["id"].clone();
        let applied = item(
            sequence + 1,
            &format!("applied-{n}"),
            "input",
            "applied",
            json!({"input_id":message["id"]}),
        );
        events.extend([message, applied]);
    }
    events
}

#[tokio::test]
async fn resume_consumes_applied_inputs_across_both_windows_once() {
    let mut events = applied_notes(34);
    events.push(queued(69, "start"));
    events.push(item(70, "turn", "turn", "start", json!({"turn_id":"t"})));
    let mut expected: Vec<_> = (1..=68).step_by(2).map(|n| format!("note-{n}")).collect();
    expected.push("start".into());
    events.extend(expected.iter().zip(71..).map(|(id, n)| consumed(n, id)));
    let mut history = History::load("main", events, 33, Scenario::Applied(34)).await;
    assert_eq!(history.cursor["before"], 2);
    let mut frames = std::mem::take(&mut history.loaded);
    frames.extend(history.reopen(3, "session/resume").await);
    assert_eq!(history.cursor["before"], 2);
    frames.extend(history.older(4).await);
    assert_eq!(update_text(&frames, "user_message_chunk"), expected);
    history.close().await;
}

#[tokio::test]
async fn load_keeps_off_page_applied_messages_for_live_consumption() {
    for branch in ["main", "child"] {
        let mut history = History::load(branch, applied_notes(2), 2, Scenario::Applied(4)).await;
        assert_eq!(history.cursor["before"], 3);
        let mut frames = std::mem::take(&mut history.loaded);
        history.live.send(consumed(5, "note-1")).unwrap();
        history.live.send(delta(6, "r", "end")).unwrap();
        while update_text(&frames, "agent_message_chunk").is_empty() {
            frames.push(frame(&mut history.read).await);
        }
        assert_eq!(update_text(&frames, "user_message_chunk"), ["note-1"]);
        history.close().await;
    }
}

#[tokio::test]
async fn resume_uses_an_older_input_found_in_the_new_window() {
    let mut history = History::load(
        "main",
        vec![
            note(1),
            queued(2, "A"),
            note(3),
            note(4),
            note(5),
            note(6),
            consumed(7, "A"),
        ],
        2,
        Scenario::Recover(4),
    )
    .await;
    let mut frames = history.reopen(3, "session/resume").await;
    assert_eq!(history.cursor["before"], 3);
    frames.extend(history.older(4).await);
    assert_eq!(update_text(&frames, "user_message_chunk"), ["A"]);
    history.close().await;
}

async fn resume_stream(head: u64) {
    let mut events: Vec<_> = (1..10).map(note).collect();
    events.extend([
        item(10, "start", "turn", "start", json!({"turn_id":"t"})),
        delta(11, "r", "abc"),
    ]);
    events.extend((12..head).map(note));
    events.push(delta(head, "r", "DEF"));
    let mut history = History::load("main", events, 1, Scenario::StreamResume).await;
    let progress = |text: &str, offset: u64| json!({"jsonrpc":"2.0","method":"session.model.progress","params":{"sessionId":"session","branchId":"main","requestId":"r","text":text,"textOffset":offset,"thinking":"","thinkingOffset":0}});
    history.live.send(progress("abc", 0)).unwrap();
    let first = frame(&mut history.read).await;
    assert_eq!(update_text(&[first], "agent_message_chunk"), ["abc"]);
    send(&mut history.write,json!({"jsonrpc":"2.0","id":3,"method":"session/resume","params":{"sessionId":"session","cwd":history.cwd,"mcpServers":[]}})).await;
    let reply = reply_long(&mut history.read, 3).await;
    let before = reply["result"]["_meta"]["dim/history"]["before"]
        .as_u64()
        .unwrap();
    assert_eq!(before, if head == 12 { 9 } else { 13 });
    let suffix = history.page(4, 2, head, 1).await;
    assert_eq!(update_text(&suffix, "agent_message_chunk"), ["DEF"]);
    let older = history.page(5, before, head, 64).await;
    let prefix = update_text(&older, "agent_message_chunk");
    if head == 12 {
        assert!(prefix.is_empty());
    } else {
        assert_eq!(prefix, ["abc"]);
    }
    history.live.send(progress("ghi", 6)).unwrap();
    let mut frames = vec![frame(&mut history.read).await];
    assert_eq!(update_text(&frames, "agent_message_chunk"), ["ghi"]);
    history.live.send(delta(head + 1, "r", "ghi")).unwrap();
    history.live.send(delta(head + 2, "marker", "end")).unwrap();
    while !update_text(&frames, "agent_message_chunk")
        .iter()
        .any(|s| s == "end")
    {
        frames.push(frame(&mut history.read).await);
    }
    assert_eq!(update_text(&frames, "agent_message_chunk"), ["ghi", "end"]);
    history.close().await;
}

#[tokio::test(start_paused = true)]
async fn resume_stream_after_a_missing_page_times_out() {
    resume_stream(14).await;
}

#[tokio::test]
async fn resume_stream_after_exhausting_eight_pages() {
    resume_stream(21).await;
}

#[tokio::test]
async fn resume_stream_keeps_offsets_with_a_connected_window() {
    resume_stream(12).await;
}

#[tokio::test]
async fn deferred_image_keeps_the_previous_goal_failure_and_permission_change() {
    let mut events: Vec<_> = (1..=17).map(note).collect();
    events[1] = queued(2, "A");
    events[1]["data"]["user"]["content"][0] =
        json!({"type":"image","source":{"type":"file","fileId":"img","mediaType":"image/png"}});
    events[9] = item(10, "start", "turn", "start", json!({"turn_id":"t"}));
    events.extend([
        delta(18,"r","earlier"),
        item(19,"mode","permission","changed",json!({"policy":{"preset":"read-only"}})),
        item(20,"limited","step","model-output-end",json!({
            "turn_id":"t","request_id":"r","status":"failed","error":"fixture rate limit",
            "failure":{"kind":"rate_limited","status":429,"attempts":2,"waitedMs":0,"retried":true}
        })),
        item(21,"end","turn","end",json!({"turn_id":"t","status":"failed","error":"fixture rate limit"})),
        item(22,"next","turn","start",json!({"turn_id":"other"})),
        consumed(23,"A")
    ]);
    let mut history = History::load("main", events, 16, Scenario::GoalImage).await;
    send(&mut history.write,json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"sessionId":"session","prompt":[],"_meta":{"lody":{"goalControl":{"version":1,"action":"set","objective":"Test"}}}}})).await;
    loop {
        let msg = frame(&mut history.read).await;
        assert!(msg["error"].is_null(), "{msg}");
        if msg["params"]["update"]["_meta"]["lody"]["goal"]["status"] == "active" {
            break;
        }
    }
    let mut frames = history.reconnect().await;
    assert_eq!(history.cursor["before"], 24);
    while !frames.iter().any(|msg| msg["id"] == 3) {
        frames.push(frame(&mut history.read).await);
    }
    let reply = frames.iter().find(|msg| msg["id"] == 3).unwrap();
    assert_eq!(
        reply["error"]["data"],
        json!({"code":"turn_failed","errorKind":"rate_limit"}),
        "{reply}"
    );
    assert!(
        frames
            .iter()
            .any(|msg| msg["params"]["update"]["currentModeId"] == "read-only"),
        "{frames:?}"
    );
    assert!(update_text(&frames, "agent_message_chunk").is_empty());
    assert!(
        frames
            .iter()
            .all(|msg| msg["params"]["update"]["sessionUpdate"] != "user_message_chunk")
    );
    let older = history.older(4).await;
    assert_eq!(update_text(&older, "agent_message_chunk"), ["earlier"]);
    assert_eq!(
        older
            .iter()
            .filter(|msg| msg["params"]["update"]["content"]["data"] == "YWJj")
            .count(),
        1
    );
    frames.extend(older);
    assert_eq!(frames.iter().filter(|msg| msg["id"] == 3).count(), 1);
    history.close().await;
}

async fn internal_input(branch: &'static str, sequence: u64, reconnect: bool) {
    let mut events = vec![
        note(1),
        item(2, "start", "turn", "start", json!({"turn_id":"t"})),
        delta(3, "r", "before"),
        batch("read", &json!({"path":"one"})).pop().unwrap(),
        item(
            5,
            "running",
            "step",
            "tool-start",
            json!({"turn_id":"t","request_id":"r","call_event_id":"batch","call_id":"call_xyz"}),
        ),
        note(6),
        note(7),
        item(8, "applied", "input", "applied", json!({"input_id":"edit"})),
        result(9),
        consumed(10, "edit"),
        delta(12, "next", "after"),
    ];
    events[sequence as usize - 1] = item(
        sequence,
        "edit",
        "input",
        "message",
        json!({
            "mode":"append","blocks":[{"type":"raw","key":"goal:state","text":"state"}]
        }),
    );
    let mut history = History::load(branch, events, 6, Scenario::GoalEdit).await;
    let before = history.cursor["before"].clone();
    assert_eq!(before, if branch == "child" { 5 } else { 3 });
    assert_eq!(
        update_text(&history.loaded, "agent_message_chunk"),
        ["before"]
    );
    let id = json!([branch, "r", "call_xyz"]).to_string();
    let statuses = |frames: &[Value]| {
        frames
            .iter()
            .map(|f| &f["params"]["update"])
            .filter(|u| u["toolCallId"] == id)
            .map(|u| u["status"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(statuses(&history.loaded).last().unwrap(), "in_progress");
    let mut frames = if reconnect {
        history.reconnect().await
    } else {
        history.reopen(3, "session/resume").await
    };
    history.live.send(delta(13, "marker", "end")).unwrap();
    while !update_text(&frames, "agent_message_chunk")
        .iter()
        .any(|t| t == "end")
    {
        frames.push(frame(&mut history.read).await);
    }
    assert_eq!(statuses(&frames), [json!("completed")]);
    assert_eq!(
        update_text(&frames, "agent_message_chunk"),
        ["after", "end"]
    );
    assert!(update_text(&frames, "user_message_chunk").is_empty());
    assert_eq!(history.cursor["before"], before);
    assert_eq!(history.reads.len(), 2);
    let older = history.older(4).await;
    assert!(statuses(&older).is_empty());
    assert!(update_text(&older, "agent_message_chunk").is_empty());
    history.close().await;
}

#[tokio::test]
async fn resume_delivers_a_tool_result_before_a_bodyless_input() {
    internal_input("main", 7, false).await;
}

#[tokio::test]
async fn resume_recognizes_a_bodyless_input_only_in_the_pending_snapshot() {
    internal_input("main", 1, false).await;
}

#[tokio::test]
async fn child_resume_keeps_the_cursor_for_a_bodyless_input() {
    internal_input("child", 1, false).await;
}

#[tokio::test]
async fn reconnect_skips_lookup_for_a_known_bodyless_input() {
    internal_input("main", 1, true).await;
}
