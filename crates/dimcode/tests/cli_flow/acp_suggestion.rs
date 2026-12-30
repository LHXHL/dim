use super::session_goal::{Model, answer, model_server, open};
use super::*;

const REQUEST: &str = "session.suggestion.request";
const NOTIFICATION: &str = "_lody/session/prompt_suggestion";

fn initialize(peer: &mut Peer, version: Option<u64>) {
    let mut params = lody_initialize(true, false);
    if let Some(version) = version {
        params["clientCapabilities"]["_meta"]["lody"]["promptSuggestions"] =
            json!({"version":version});
    }
    peer.send(1, "initialize", params);
    let reply = peer.response(1);
    assert_eq!(reply["result"]["protocolVersion"], 1, "{reply}");
    assert_eq!(
        reply["result"]["agentCapabilities"]["_meta"]["lody"].get("promptSuggestions"),
        (version == Some(1)).then(|| json!({"version":1})).as_ref()
    );
}

fn prompt(peer: &mut Peer, id: i64, session: &str) {
    peer.send(
        id,
        "session/prompt",
        json!({"sessionId":session,"prompt":[{"type":"text","text":format!("message {id}")}]}),
    );
}

fn completed(peer: &mut Peer, id: i64) {
    let response = response_within(peer, id, PATIENCE);
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
}

fn suggestion(peer: &mut Peer, session: &str, text: Option<&str>) -> String {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let frame = peer
            .frame_before(deadline)
            .expect("a suggestion notification");
        if frame["method"] == "session/update" {
            continue;
        }
        let turn = frame["params"]["sourceTurnId"]
            .as_str()
            .expect("source turn");
        assert!(!turn.is_empty());
        assert_eq!(
            frame,
            json!({"jsonrpc":"2.0","method":NOTIFICATION,"params":{
                "sessionId":session,"sourceTurnId":turn,"result":{"type":"completed","text":text}
            }})
        );
        return turn.to_owned();
    }
}

fn response(native: &mut Wire, id: u64) -> Value {
    loop {
        let reply = native.frame();
        if reply["id"] == id {
            assert!(reply.get("result").is_some(), "{reply}");
            return reply["result"].clone();
        }
    }
}

fn configure(native: &mut Wire, enabled: bool, limit: u32) {
    native.send(json!({"jsonrpc":"2.0","id":2,"method":"settings.read",
        "params":{"scope":"user","source":"prompt-suggestion"}}));
    let read = response(native, 2);
    native.send(
        json!({"jsonrpc":"2.0","id":3,"method":"settings.update","params":{
            "scope":"user","source":"prompt-suggestion","expectedRevision":read["revision"],
            "document":{"enabled":enabled,"maxUnused":limit}
        }}),
    );
    response(native, 3);
}

fn observe_requests(gateway: &mut Wire, server: UnixStream, replies: mpsc::Sender<Value>) {
    relay(gateway, server, replies, false);
}

fn relay(
    gateway: &mut Wire,
    mut server: UnixStream,
    replies: mpsc::Sender<Value>,
    defer_goal: bool,
) {
    let set = Arc::new(Mutex::new(None));
    let delayed = set.clone();
    let mut output = gateway.0.get_ref().try_clone().unwrap();
    let incoming = BufReader::new(server.try_clone().unwrap());
    let pending = Arc::new(Mutex::new(std::collections::HashSet::new()));
    let waiting = pending.clone();
    let reader = thread::spawn(move || {
        let mut held = None;
        let mut ends = 0;
        for line in incoming.lines() {
            let line = line.unwrap();
            let frame: Value = serde_json::from_str(&line).unwrap();
            if let Some(id) = frame["id"].as_u64()
                && *delayed.lock().unwrap() == Some(id)
            {
                held = Some(line);
                continue;
            }
            if let Some(id) = frame["id"].as_u64()
                && waiting.lock().unwrap().remove(&id)
            {
                replies.send(frame["result"].clone()).unwrap();
            }
            if writeln!(output, "{line}").is_err() {
                break;
            }
            let event = &frame["params"]["event"];
            if defer_goal && event["type"] == "turn" && event["name"] == "end" {
                ends += 1;
                if ends == 2 {
                    writeln!(output, "{}", held.take().expect("held goal receipt")).unwrap();
                }
            }
        }
    });
    while let Some(line) = gateway.trailing_request() {
        let frame: Value = serde_json::from_str(&line).unwrap();
        if defer_goal && frame["method"] == "session.goal.set" {
            *set.lock().unwrap() = frame["id"].as_u64();
        }
        if frame["method"] == REQUEST {
            pending
                .lock()
                .unwrap()
                .insert(frame["id"].as_u64().unwrap());
        }
        server.write_all(line.as_bytes()).unwrap();
    }
    server.shutdown(Shutdown::Write).unwrap();
    reader.join().unwrap();
    assert!(pending.lock().unwrap().is_empty());
}

fn native_client(endpoint: &std::path::Path) -> Wire {
    let mut native = Wire::new(UnixStream::connect(endpoint).unwrap());
    native.0.get_ref().set_read_timeout(Some(PATIENCE)).unwrap();
    native.send(json!({"jsonrpc":"2.0","id":1,"method":"hello",
        "params":{"protocolVersion":4,"clientKind":"cli"}}));
    response(&mut native, 1);
    native
}

fn suggestion_peer(home: &Home) -> Peer {
    let mut peer = Peer::spawn(
        home.command()
            .arg("--model-config")
            .arg(home.0.join("model.json"))
            .arg("acp"),
    );
    initialize(&mut peer, Some(1));
    peer
}

fn connect(
    home: &Home,
    endpoint: std::path::PathBuf,
) -> (Wire, Peer, mpsc::Receiver<Value>, thread::JoinHandle<()>) {
    let native = native_client(&endpoint);
    let (tx, rx) = mpsc::channel();
    let observer = home.daemon(move |wire| {
        observe_requests(wire, UnixStream::connect(endpoint).unwrap(), tx);
    });
    let peer = suggestion_peer(home);
    (native, peer, rx, observer)
}

#[test]
fn predictions_follow_the_user_setting_and_resume_after_raising_the_limit() {
    let home = Home::new();
    let model = Model::new(&home);
    let endpoint = home.0.join("rust/model.sock");
    let _server = model_server(&home, &endpoint);
    let (mut native, mut peer, rx, observer) = connect(&home, endpoint);
    let session = open(&mut peer, &home);
    let turn = |peer: &mut Peer, id: i64| {
        answer(model.next(&format!("message {id}")), "Done");
        completed(peer, id);
        rx.recv_timeout(PATIENCE).expect("native suggestion reply")
    };
    prompt(&mut peer, 3, &session);
    assert_eq!(
        turn(&mut peer, 3),
        json!({"accepted":false,"reason":"disabled"})
    );
    assert!(model.requests.try_recv().is_err());

    configure(&mut native, true, 1);
    prompt(&mut peer, 4, &session);
    assert_eq!(turn(&mut peer, 4), json!({"accepted":true}));
    answer(model.next("You predict the next message"), "Run the tests");
    let first = suggestion(&mut peer, &session, Some("Run the tests"));
    prompt(&mut peer, 5, &session);
    assert_eq!(suggestion(&mut peer, &session, None), first);
    assert_eq!(
        turn(&mut peer, 5),
        json!({"accepted":false,"reason":"throttled"})
    );
    assert!(model.requests.try_recv().is_err());

    configure(&mut native, true, 2);
    prompt(&mut peer, 6, &session);
    assert_eq!(turn(&mut peer, 6), json!({"accepted":true}));
    answer(model.next("You predict the next message"), "Show the diff");
    let second = suggestion(&mut peer, &session, Some("Show the diff"));
    assert_ne!(first, second);
    configure(&mut native, false, 2);
    assert_eq!(suggestion(&mut peer, &session, None), second);
    peer.close();
    observer.join().unwrap();
    assert!(rx.try_recv().is_err());
    assert!(model.requests.try_recv().is_err());
}

enum Withdrawal {
    Disable,
    Branch,
    Input,
}

fn repeated_offer(withdrawal: Withdrawal) {
    for limit in [2, 1] {
        let home = Home::new();
        let model = Model::new(&home);
        let endpoint = home.0.join("rust/model.sock");
        let _server = model_server(&home, &endpoint);
        let (mut native, mut peer, rx, observer) = connect(&home, endpoint);
        let session = open(&mut peer, &home);
        native.send(json!({"jsonrpc":"2.0","id":4,"method":"session.attach","params":{"sessionId":session}}));
        response(&mut native, 4);
        let branch = if matches!(withdrawal, Withdrawal::Branch) {
            native.send(json!({"jsonrpc":"2.0","id":5,"method":"session.history",
                "params":{"sessionId":session,"branchId":"main","after":0,"limit":256}}));
            let cut = response(&mut native, 5)["through"].clone();
            native.send(json!({"jsonrpc":"2.0","id":6,"method":"session.branch_create",
                "params":{"sessionId":session,"parentBranchId":"main","at":cut,"prompt":"Branch work"}}));
            let branch = response(&mut native, 6)["branch"]["branchId"].clone();
            answer(model.next("Branch work"), "Branch reply");
            native.send(json!({"jsonrpc":"2.0","id":7,"method":"session.idle",
                "params":{"sessionId":session,"branchId":branch}}));
            response(&mut native, 7);
            Some(branch)
        } else {
            None
        };
        configure(&mut native, true, limit);
        prompt(&mut peer, 3, &session);
        answer(model.next("message 3"), "Done");
        completed(&mut peer, 3);
        assert_eq!(rx.recv_timeout(PATIENCE).unwrap(), json!({"accepted":true}));
        answer(model.next("You predict the next message"), "Show the diff");
        let turn = suggestion(&mut peer, &session, Some("Show the diff"));
        native.send(json!({"jsonrpc":"2.0","id":8,"method":REQUEST,
            "params":{"sessionId":session,"turnId":turn}}));
        let repeat = response(&mut native, 8);
        if limit == 1 {
            assert_eq!(repeat, json!({"accepted":false,"reason":"throttled"}));
        } else {
            assert_eq!(repeat, json!({"accepted":true}));
            answer(model.next("You predict the next message"), "Run the tests");
            loop {
                let frame = native.frame();
                if frame["params"]["source"] == "PromptSuggestion"
                    && frame["params"]["kind"] == "offer"
                {
                    assert_eq!(frame["params"]["data"]["text"], "Run the tests");
                    break;
                }
            }
        }
        if let Some(branch) = branch {
            native.send(
                json!({"jsonrpc":"2.0","id":9,"method":"session.branch_set_default",
                "params":{"sessionId":session,"branchId":branch}}),
            );
            response(&mut native, 9);
        } else if matches!(withdrawal, Withdrawal::Input) {
            native.send(json!({"jsonrpc":"2.0","id":10,"method":"session.submit",
                "params":{"sessionId":session,"branchId":"main","text":"Another message"}}));
            response(&mut native, 10);
            answer(model.next("Another message"), "Another reply");
            native.send(json!({"jsonrpc":"2.0","id":11,"method":"session.idle",
                "params":{"sessionId":session,"branchId":"main"}}));
            response(&mut native, 11);
        } else {
            configure(&mut native, false, limit);
        }
        assert_eq!(suggestion(&mut peer, &session, None), turn);
        session_goal::barrier(&mut peer, 4);
        peer.close();
        observer.join().unwrap();
        assert!(rx.try_recv().is_err());
        assert!(model.requests.try_recv().is_err());
    }
}

#[test]
fn repeated_requests_still_withdraw_once_when_disabled() {
    repeated_offer(Withdrawal::Disable);
}

#[test]
fn repeated_requests_still_withdraw_once_when_switching_branches() {
    repeated_offer(Withdrawal::Branch);
}

#[test]
fn repeated_requests_still_withdraw_once_on_new_input() {
    repeated_offer(Withdrawal::Input);
}

enum GoalOrder {
    GoalOnly,
    GoalThenOther,
    OtherThenWithdrawnGoal,
}

fn paused_goal(order: GoalOrder) {
    let home = Home::new();
    let model = Model::new(&home);
    let endpoint = home.0.join("rust/model.sock");
    let _server = model_server(&home, &endpoint);
    let (mut native, mut peer, rx, observer) = connect(&home, endpoint);
    configure(&mut native, true, 20);
    let session = open(&mut peer, &home);
    let mut call = |id: u64, method: &str, params: Value| {
        native.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
        response(&mut native, id)
    };
    call(4, "session.attach", json!({"sessionId":session}));
    let mut queue = || {
        call(
            5,
            "session.submit",
            json!({
                "sessionId":session,"branchId":"main","text":"Other client","mode":"queue"
            }),
        );
    };
    let held = match order {
        GoalOrder::OtherThenWithdrawnGoal => {
            queue();
            let held = model.next("Other client");
            session_goal::prompt(&mut peer, 3, &session, "set");
            session_goal::wait_status(&mut peer, 0, "active");
            held
        }
        GoalOrder::GoalOnly | GoalOrder::GoalThenOther => {
            session_goal::prompt(&mut peer, 3, &session, "set");
            let held = model.next("Reach Venus");
            if matches!(order, GoalOrder::GoalThenOther) {
                queue();
                answer(held, "First reply");
                model.next("Other client")
            } else {
                held
            }
        }
    };
    if !matches!(order, GoalOrder::GoalOnly) {
        peer.wait_update("other client's consumed input", &|frame| {
            frame["params"]["update"]["content"]["text"] == "Other client"
        });
    }
    peer.send(
        4,
        "_lody/session/goal",
        json!({"sessionId":session,"action":"pause"}),
    );
    if matches!(order, GoalOrder::GoalThenOther) {
        let deadline = Instant::now() + PATIENCE;
        let mut paused = false;
        let mut finished = false;
        while !paused || !finished {
            let frame = peer.frame_before(deadline).expect("pause and goal replies");
            match frame["id"].as_u64() {
                Some(3) if !finished => {
                    assert_eq!(frame["result"]["stopReason"], "end_turn", "{frame}");
                    finished = true;
                }
                Some(4) if !paused => {
                    assert_eq!(frame["result"]["goal"]["status"], "paused", "{frame}");
                    paused = true;
                }
                None if frame["method"] == "session/update" => peer.updates.push(frame),
                _ => panic!("unexpected frame: {frame}"),
            }
        }
        assert!(
            peer.updates
                .iter()
                .any(|frame| { frame["params"]["update"]["content"]["text"] == "First reply" })
        );
    } else {
        assert_eq!(peer.response(4)["result"]["goal"]["status"], "paused");
    }
    let branch = json!({"sessionId":session,"branchId":"main"});
    if matches!(order, GoalOrder::OtherThenWithdrawnGoal) {
        let pending = call(6, "session.input.pending", branch.clone());
        let queued: Vec<_> = pending["inputs"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|input| input["mode"] == "queue")
            .collect();
        assert_eq!(queued.len(), 1, "{pending}");
        let withdrawn = call(
            7,
            "session.input.withdraw",
            json!({
                "sessionId":session,"branchId":"main","inputId":queued[0]["inputId"]
            }),
        );
        assert_eq!(withdrawn["status"], "deleted");
        let reply = response_within(&mut peer, 3, PATIENCE);
        assert_eq!(reply["error"]["code"], -32001, "{reply}");
        assert_eq!(reply["error"]["data"]["code"], "goal_outcome_unknown");
    }
    if !matches!(order, GoalOrder::GoalOnly) {
        answer(held, "Final reply");
        peer.wait_update("other client's reply", &|frame| {
            frame["params"]["update"]["content"]["text"] == "Final reply"
        });
    } else {
        answer(held, "Final reply");
        completed(&mut peer, 3);
        assert!(
            peer.updates
                .iter()
                .any(|frame| frame["params"]["update"]["content"]["text"] == "Final reply")
        );
    }
    if matches!(order, GoalOrder::GoalOnly) {
        assert_eq!(rx.recv_timeout(PATIENCE).unwrap(), json!({"accepted":true}));
        answer(model.next("You predict the next message"), "Show the diff");
        let source = suggestion(&mut peer, &session, Some("Show the diff"));
        let latest = call(8, "session.turn.get", branch);
        assert_eq!(latest["turn"]["turnId"], source);
    }
    session_goal::barrier(&mut peer, 5);
    peer.input.shutdown(Shutdown::Write).unwrap();
    let remaining = until_eof(peer.output);
    assert!(
        remaining
            .iter()
            .all(|frame| frame["method"] != NOTIFICATION),
        "{remaining:?}"
    );
    assert!(wait(peer.child).status.success());
    observer.join().unwrap();
    assert!(rx.try_recv().is_err(), "unexpected suggestion request");
    assert!(model.requests.try_recv().is_err(), "unexpected model call");
}

#[test]
fn a_paused_goal_does_not_predict_for_another_clients_queued_turn() {
    paused_goal(GoalOrder::GoalThenOther);
}

#[test]
fn a_withdrawn_goal_does_not_predict_for_another_clients_running_turn() {
    paused_goal(GoalOrder::OtherThenWithdrawnGoal);
}

#[test]
fn a_paused_goal_predicts_once_for_its_own_completed_turn() {
    paused_goal(GoalOrder::GoalOnly);
}

#[test]
fn a_goal_continuation_started_during_disconnect_does_not_request_a_prediction() {
    let home = Home::new();
    let model = Model::new(&home);
    let endpoint = home.0.join("rust/model.sock");
    let _server = model_server(&home, &endpoint);
    let mut native = native_client(&endpoint);
    configure(&mut native, true, 20);
    let socket = home.0.join("rust/daemon.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
    let (connection, disconnect) = mpsc::channel();
    let (closed, lost) = mpsc::channel();
    let (resume, ready) = mpsc::channel();
    let (tx, rx) = mpsc::channel();
    let observer = thread::spawn(move || {
        let mut wire = accept_native(&listener);
        connection
            .send(wire.0.get_ref().try_clone().unwrap())
            .unwrap();
        observe_requests(
            &mut wire,
            UnixStream::connect(&endpoint).unwrap(),
            tx.clone(),
        );
        closed.send(()).unwrap();
        ready.recv_timeout(PATIENCE).unwrap();
        let mut wire = accept_native(&listener);
        observe_requests(&mut wire, UnixStream::connect(&endpoint).unwrap(), tx);
    });
    let mut peer = suggestion_peer(&home);
    let session = open(&mut peer, &home);
    native.send(json!({"jsonrpc":"2.0","id":4,"method":"session.attach",
        "params":{"sessionId":session}}));
    response(&mut native, 4);
    session_goal::prompt(&mut peer, 3, &session, "set");
    let first = model.next("Reach Venus");
    session_goal::wait_status(&mut peer, 0, "active");
    session_goal::barrier(&mut peer, 4);
    let start = peer.updates.len();
    disconnect
        .recv_timeout(PATIENCE)
        .unwrap()
        .shutdown(Shutdown::Both)
        .unwrap();
    lost.recv_timeout(PATIENCE).unwrap();
    answer(first, "First orbit");
    let continuation = model.next("continuation");
    resume.send(()).unwrap();
    peer.wait_update_after(start, "recovered history", &|frame| {
        frame["params"]["update"]["_meta"]["dim/history"]["replace"] == true
    });
    session_goal::wait_status(&mut peer, start, "active");
    peer.send(
        5,
        "_lody/session/goal",
        json!({"sessionId":session,"action":"pause"}),
    );
    assert_eq!(peer.response(5)["result"]["goal"]["status"], "paused");
    answer(continuation, "Final orbit");
    completed(&mut peer, 3);
    assert!(
        peer.updates[start..]
            .iter()
            .any(|frame| frame["params"]["update"]["content"]["text"] == "Final orbit")
    );
    session_goal::barrier(&mut peer, 6);
    peer.close();
    observer.join().unwrap();
    assert!(rx.try_recv().is_err(), "unexpected suggestion request");
    assert!(model.requests.try_recv().is_err(), "unexpected model call");
}

#[test]
fn goal_receipt_after_a_replacement_finishes_cannot_claim_its_turn() {
    let home = Home::new();
    let model = Model::new(&home);
    let endpoint = home.0.join("rust/model.sock");
    let _server = model_server(&home, &endpoint);
    let mut native = native_client(&endpoint);
    configure(&mut native, true, 20);
    let (tx, rx) = mpsc::channel();
    let observer = home.daemon(move |wire| {
        relay(wire, UnixStream::connect(endpoint).unwrap(), tx, true);
    });
    let mut peer = suggestion_peer(&home);
    let session = open(&mut peer, &home);
    native.send(
        json!({"jsonrpc":"2.0","id":4,"method":"session.attach","params":{"sessionId":session}}),
    );
    response(&mut native, 4);
    session_goal::prompt(&mut peer, 3, &session, "set");
    let first = model.next("Reach Venus");
    native.send(json!({"jsonrpc":"2.0","id":5,"method":"session.goal.set",
        "params":{"sessionId":session,"branchId":"main","objective":"Reach Pluto"}}));
    response(&mut native, 5);
    peer.wait_update("replacement goal", &|f| {
        session_goal::snapshot(f).is_some_and(|goal| goal["objective"] == "Reach Pluto")
    });
    answer(first, "At Venus");
    let second = model.next("Reach Pluto");
    native.send(json!({"jsonrpc":"2.0","id":6,"method":"session.goal.pause",
        "params":{"sessionId":session,"branchId":"main"}}));
    response(&mut native, 6);
    session_goal::wait_status(&mut peer, 0, "paused");
    answer(second, "At Pluto");
    peer.wait_update("replacement reply", &|f| {
        f["params"]["update"]["content"]["text"] == "At Pluto"
    });
    completed(&mut peer, 3);
    session_goal::barrier(&mut peer, 4);
    peer.close();
    observer.join().unwrap();
    assert!(rx.try_recv().is_err(), "unexpected prediction request");
    assert!(model.requests.try_recv().is_err(), "unexpected model call");
}

#[derive(Clone, Copy, PartialEq)]
enum FinalGoal {
    Original,
    Continuation,
    Replacement,
}

fn goal_events(first: u64, last: FinalGoal) -> Vec<Value> {
    let mut events = Vec::new();
    let mut push = |kind, name, data| {
        let n = first + events.len() as u64;
        let id = format!("event-{n}");
        events.push(event(n, &id, kind, name, data));
        id
    };
    let goal = |kind: &str| {
        json!({"mode":"queue","blocks":[
            {"type":"raw","text":format!("<dim-goal kind=\"{kind}\">")}
        ]})
    };
    let mut input = push("input", "message", goal("goal"));
    let turns = if last == FinalGoal::Original { 1 } else { 2 };
    for i in 0..turns {
        if i == 1 && last == FinalGoal::Continuation {
            input = push("input", "message", goal("continuation"));
        }
        let turn = format!("turn-{first}-{i}");
        push("input", "applied", json!({"input_id":input,"mode":"queue"}));
        push("turn", "start", json!({"turn_id":turn}));
        push("input", "consumed", json!({"input_id":input}));
        if i == 0 && last == FinalGoal::Replacement {
            input = push("input", "message", goal("goal"));
        }
        if i + 1 == turns {
            push(
                "input",
                "message",
                json!({"mode":"append","blocks":[
                    {"type":"raw","key":"goal:state","text":"paused"}
                ]}),
            );
        }
        push(
            "turn",
            "end",
            json!({"turn_id":turn,"status":"completed","reason":"end_turn"}),
        );
    }
    events
}

#[test]
fn goal_receipt_at_every_event_boundary_only_predicts_for_the_matching_goal() {
    let home = Home::new();
    let cases: Vec<_> = [
        FinalGoal::Original,
        FinalGoal::Continuation,
        FinalGoal::Replacement,
    ]
    .into_iter()
    .flat_map(|last| (0..=goal_events(0, last).len()).map(move |split| (last, split)))
    .collect();
    let count = cases.len();
    let (sent, received) = mpsc::channel();
    let (release, ready) = mpsc::channel();
    let daemon = home.daemon(move |wire| {
        wire.hello(&[METHODS, &["session.goal"]].concat());
        wire.created();
        command_session(wire, &[REQUEST, "session.goal.get", "session.goal.set"]);
        session_goal::read(wire, 8, Value::Null);
        let mut first = 9;
        for (last, split) in cases {
            let events = goal_events(first, last);
            let set = wire.read("session.goal.set");
            for fact in &events[..split] {
                session_event(wire, fact.clone());
            }
            wire.reply(&set, json!({"sequence":first}));
            let get = wire.read("session.goal.get");
            sent.send(()).unwrap();
            session_goal::listed(wire);
            for fact in &events[split..] {
                session_event(wire, fact.clone());
            }
            session_goal::listed(wire);
            ready.recv_timeout(PATIENCE).unwrap();
            let end = events.last().unwrap();
            wire.reply(
                &get,
                json!({"branchId":"main","through":end["sequence"],
                    "goal":session_goal::view("user")}),
            );
            if last != FinalGoal::Replacement {
                let req = wire.read(REQUEST);
                assert_eq!(
                    req["params"]["turnId"], end["data"]["turn_id"],
                    "split {split}"
                );
                wire.reply(&req, json!({"accepted":false,"reason":"disabled"}));
            }
            sent.send(()).unwrap();
            session_goal::listed(wire);
            first += events.len() as u64;
        }
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    initialize(&mut peer, Some(1));
    let session = open(&mut peer, &home);
    for id in 0..count {
        let n = 3 + 4 * id as i64;
        session_goal::prompt(&mut peer, n, &session, "set");
        received.recv_timeout(PATIENCE).unwrap();
        session_goal::barrier(&mut peer, n + 1);
        session_goal::barrier(&mut peer, n + 2);
        release.send(()).unwrap();
        completed(&mut peer, n);
        received.recv_timeout(PATIENCE).unwrap();
        session_goal::barrier(&mut peer, n + 3);
    }
    peer.close();
    daemon.join().unwrap();
}

fn notice(wire: &mut Wire, turn: &str, kind: &str, detail: &str) {
    let mut data = json!({"turnId":turn});
    data[if kind == "offer" { "text" } else { "reason" }] = json!(detail);
    wire.notice(
        "session.notice",
        json!({
            "sessionId":"session","source":"PromptSuggestion","kind":kind,"data":data
        }),
    );
}

fn request(wire: &mut Wire, sequence: u64) -> Value {
    let request = wire.read(REQUEST);
    assert_eq!(
        request["params"],
        json!({"sessionId":"session","turnId":format!("turn-session-{sequence}")})
    );
    request
}

#[test]
fn a_replaced_queued_prompt_requests_one_suggestion_for_its_consuming_turn() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(
            &[
                METHODS,
                &["session.turn.get.inputId", "session.turn.get.replacedBy"],
            ]
            .concat(),
        );
        wire.created();
        command_session(wire, &[REQUEST]);
        let submit = wire.read("session.submit");
        let original = event(
            10,
            "queued",
            "input",
            "message",
            json!({
                "submission_id":submit["params"]["submissionId"],
                "user":submit["params"]["user"],"mode":"queue"
            }),
        );
        session_event(
            wire,
            event(9, "open", "turn", "start", json!({"turn_id":"other"})),
        );
        session_event(wire, original.clone());
        session_goal::replace(wire, "queued", "queue");
        let turn = "turn-session-14";
        for fact in [
            event(
                13,
                "other-end",
                "turn",
                "end",
                json!({
                    "turn_id":"other","status":"completed","reason":"end_turn"
                }),
            ),
            event(14, "start", "turn", "start", json!({"turn_id":turn})),
            event(
                15,
                "consume",
                "input",
                "consumed",
                json!({"input_id":"new"}),
            ),
            event(
                16,
                "end",
                "turn",
                "end",
                json!({
                    "turn_id":turn,"status":"completed","reason":"end_turn"
                }),
            ),
        ] {
            session_event(wire, fact);
        }
        wire.reply(&submit, json!({"event":original}));
        let prediction = request(wire, 14);
        wire.reply(&prediction, json!({"accepted":true}));
        notice(wire, turn, "offer", "Follow up");
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    initialize(&mut peer, Some(1));
    let session = open(&mut peer, &home);
    prompt(&mut peer, 3, &session);
    completed(&mut peer, 3);
    assert_eq!(
        suggestion(&mut peer, &session, Some("Follow up")),
        "turn-session-14"
    );
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn only_the_requesting_session_gets_one_offer_and_one_branch_withdrawal() {
    let home = Home::new();
    let (release, ready) = mpsc::channel();
    let (processed, done) = mpsc::channel();
    let daemon = home.daemon(move |wire| {
        wire.hello(METHODS);
        wire.created();
        command_session(wire, &[REQUEST]);
        created_session(wire, "other", "test", "model");
        command_session(wire, &[]);
        account_turn_on(wire, "other", 9);
        notice(wire, "turn-session-9", "offer", "another client");
        account_turn(wire, 9);
        let first = request(wire, 9);
        ready.recv_timeout(PATIENCE).unwrap();
        notice(wire, "turn-session-9", "offer", "before acceptance");
        wire.reply(&first, json!({"accepted":true}));
        notice(wire, "turn-session-9", "offer", "duplicate");
        ready.recv_timeout(PATIENCE).unwrap();
        notice(wire, "turn-session-9", "cleared", "branch_changed");
        notice(wire, "turn-session-9", "offer", "stale");
        account_turn(wire, 13);
        let second = request(wire, 13);
        wire.reply(&second, json!({"accepted":true}));
        notice(wire, "turn-session-13", "cleared", "invalid");
        notice(wire, "turn-session-13", "offer", "after clear");
        processed.send(()).unwrap();
        account_turn(wire, 17);
        let third = request(wire, 17);
        notice(wire, "turn-session-17", "offer", "other connection");
        wire.reply(&third, json!({"accepted":false,"reason":"not_latest_turn"}));
        processed.send(()).unwrap();
        account_turn(wire, 21);
        let fourth = request(wire, 21);
        wire.reply(&fourth, json!({"accepted":true}));
        notice(wire, "turn-session-17", "offer", "late");
        notice(wire, "turn-session-21", "offer", "latest");
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    initialize(&mut peer, Some(1));
    assert_eq!(open(&mut peer, &home), "session");
    assert_eq!(open(&mut peer, &home), "other");
    prompt(&mut peer, 3, "other");
    completed(&mut peer, 3);
    prompt(&mut peer, 4, "session");
    completed(&mut peer, 4);
    release.send(()).unwrap();
    assert_eq!(
        suggestion(&mut peer, "session", Some("before acceptance")),
        "turn-session-9"
    );
    release.send(()).unwrap();
    assert_eq!(suggestion(&mut peer, "session", None), "turn-session-9");
    for id in 5..=7 {
        prompt(&mut peer, id, "session");
        completed(&mut peer, id);
        if id < 7 {
            done.recv_timeout(PATIENCE).unwrap();
        }
    }
    assert_eq!(
        suggestion(&mut peer, "session", Some("latest")),
        "turn-session-21"
    );
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn missing_or_unknown_versions_active_goals_and_questions_skip_predictions() {
    for (version, goal, question) in [
        (None, "clear", false),
        (Some(2), "clear", false),
        (Some(1), "active", false),
        (Some(1), "clear", true),
    ] {
        let home = Home::new();
        let daemon = home.daemon(move |wire| {
            wire.hello(&[METHODS, &["session.goal"]].concat());
            wire.created();
            command_session(wire, &[REQUEST, "session.goal.get"]);
            session_goal::read(wire, 8, session_goal::view(goal));
            if question {
                session_event(wire,event(9,"ask","step","tool-call",json!({
                    "turn_id":"other","request_id":"model",
                    "calls":[{"id":"q","name":"ask_user","input":ask_user_input(&[(true,true)])}]
                })));
            }
            account_turn(wire, 10);
            notice(wire, "turn-session-10", "offer", "from the terminal");
            account_turn(wire, 14);
            detached_eof(wire);
        });
        let mut peer = Peer::start(&home);
        initialize(&mut peer, version);
        let session = open(&mut peer, &home);
        for id in 3..=4 {
            prompt(&mut peer, id, &session);
            completed(&mut peer, id);
        }
        peer.close();
        daemon.join().unwrap();
    }
}

fn failed_goal_read(refresh: bool) {
    let home = Home::new();
    let (failed, failure) = mpsc::channel();
    let (release, ready) = mpsc::channel();
    let daemon = home.daemon(move |wire| {
        wire.hello(&[METHODS, &["session.goal"]].concat());
        wire.created();
        command_session(wire, &[REQUEST, "session.goal.get"]);
        if refresh {
            session_goal::read(wire, 8, Value::Null);
            session_goal::marker(wire, 9, "append");
        }
        session_goal::reject_read(wire);
        failed.send(()).unwrap();
        session_goal::listed(wire);
        account_turn(wire, 10);
        ready.recv_timeout(PATIENCE).unwrap();
        let status = if refresh { "active" } else { "clear" };
        session_goal::read(wire, 13, session_goal::view(status));
        account_turn(wire, 14);
        if !refresh {
            let next = request(wire, 14);
            wire.reply(&next, json!({"accepted":true}));
            notice(wire, "turn-session-14", "offer", "next turn");
        }
        session_goal::listed(wire);
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    initialize(&mut peer, Some(1));
    let session = open(&mut peer, &home);
    failure.recv_timeout(PATIENCE).unwrap();
    session_goal::barrier(&mut peer, 3);
    prompt(&mut peer, 4, &session);
    completed(&mut peer, 4);
    let start = peer.updates.len();
    release.send(()).unwrap();
    if refresh {
        session_goal::wait_status(&mut peer, start, "active");
    } else {
        peer.wait_update_after(start, "confirmed absence of a goal", &|frame| {
            session_goal::snapshot(frame).is_some_and(Value::is_null)
        });
    }
    prompt(&mut peer, 5, &session);
    completed(&mut peer, 5);
    if !refresh {
        assert_eq!(
            suggestion(&mut peer, &session, Some("next turn")),
            "turn-session-14"
        );
    }
    session_goal::barrier(&mut peer, 6);
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn a_failed_goal_refresh_cannot_reuse_the_old_absence_of_a_goal() {
    failed_goal_read(true);
}

#[test]
fn a_failed_initial_goal_read_recovers_for_the_next_prompt_only() {
    failed_goal_read(false);
}

#[test]
fn prompt_completion_shares_a_pending_goal_read_and_never_retries_in_a_loop() {
    let home = Home::new();
    let (started, pending) = mpsc::channel();
    let (release, ready) = mpsc::channel();
    let (failed, failure) = mpsc::channel();
    let daemon = home.daemon(move |wire| {
        wire.hello(&[METHODS, &["session.goal"]].concat());
        wire.created();
        command_session(wire, &[REQUEST, "session.goal.get"]);
        session_goal::read(wire, 8, Value::Null);
        session_goal::marker(wire, 9, "append");
        let get = wire.read("session.goal.get");
        started.send(()).unwrap();
        account_turn(wire, 10);
        ready.recv_timeout(PATIENCE).unwrap();
        wire.send(json!({"jsonrpc":"2.0","id":get["id"],
            "error":{"code":-32000,"message":"Goal read failed"}}));
        failed.send(()).unwrap();
        session_goal::listed(wire);
        account_turn(wire, 14);
        session_goal::reject_read(wire);
        failed.send(()).unwrap();
        session_goal::listed(wire);
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    initialize(&mut peer, Some(1));
    let session = open(&mut peer, &home);
    pending.recv_timeout(PATIENCE).unwrap();
    prompt(&mut peer, 3, &session);
    completed(&mut peer, 3);
    release.send(()).unwrap();
    failure.recv_timeout(PATIENCE).unwrap();
    session_goal::barrier(&mut peer, 4);
    prompt(&mut peer, 5, &session);
    completed(&mut peer, 5);
    failure.recv_timeout(PATIENCE).unwrap();
    session_goal::barrier(&mut peer, 6);
    peer.close();
    daemon.join().unwrap();
}

fn load_history(wire: &mut Wire, through: u64) {
    let attach = wire.read("session.attach");
    wire.reply(&attach, json!({}));
    let history = wire.read("session.history");
    let end = event(
        through,
        "end",
        "turn",
        "end",
        json!({
            "turn_id":format!("history-{through}"),"status":"completed","reason":"end_turn"
        }),
    );
    wire.reply(
        &history,
        json!({"events":[end],"through":through,"nextAfter":through,"done":true}),
    );
    command_methods(wire, &[REQUEST]);
    let turn = wire.read("session.turn.get");
    assert!(wire.empty_state(&turn));
}

#[test]
fn load_and_reconnect_ignore_replayed_turns_and_withdraw_the_previous_offer() {
    let home = Home::new();
    let endpoint = home.0.join("rust/daemon.sock");
    let listener = UnixListener::bind(&endpoint).unwrap();
    fs::set_permissions(&endpoint, fs::Permissions::from_mode(0o600)).unwrap();
    let (release, ready) = mpsc::channel();
    let daemon = thread::spawn(move || {
        let mut wire = accept_native(&listener);
        wire.hello(METHODS);
        load_history(&mut wire, 8);
        notice(&mut wire, "history-8", "offer", "replayed");
        account_turn(&mut wire, 9);
        let first = request(&mut wire, 9);
        wire.reply(&first, json!({"accepted":true}));
        notice(&mut wire, "turn-session-9", "offer", "live");
        ready.recv_timeout(PATIENCE).unwrap();
        drop(wire);

        let mut wire = accept_native(&listener);
        wire.hello(METHODS);
        load_history(&mut wire, 13);
        notice(&mut wire, "turn-session-9", "offer", "late");
        notice(&mut wire, "history-13", "offer", "during recovery");
        account_turn(&mut wire, 14);
        let next = request(&mut wire, 14);
        wire.reply(&next, json!({"accepted":true}));
        notice(&mut wire, "turn-session-14", "offer", "after reconnect");
        detached_eof(&mut wire);
    });
    let mut peer = Peer::start(&home);
    initialize(&mut peer, Some(1));
    peer.send(
        2,
        "session/load",
        json!({"sessionId":"session","cwd":home.0,"mcpServers":[]}),
    );
    assert!(peer.response(2).get("result").is_some());
    prompt(&mut peer, 3, "session");
    completed(&mut peer, 3);
    assert_eq!(
        suggestion(&mut peer, "session", Some("live")),
        "turn-session-9"
    );
    release.send(()).unwrap();
    assert_eq!(suggestion(&mut peer, "session", None), "turn-session-9");
    peer.wait_update("recovered history", &|frame| {
        frame["params"]["update"]["_meta"]["dim/history"]["replace"] == true
    });
    prompt(&mut peer, 4, "session");
    completed(&mut peer, 4);
    assert_eq!(
        suggestion(&mut peer, "session", Some("after reconnect")),
        "turn-session-14"
    );
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn an_unanswered_approval_blocks_prediction_without_holding_the_prompt_reply() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(METHODS);
        wire.created();
        command_session(wire, &[REQUEST]);
        let turn = wire.read("session.turn.get");
        assert!(wire.empty_state(&turn));
        ask_approval(
            wire,
            "pending",
            json!({"name":"read","input":{"path":"pending.txt"}}),
            Some("local"),
            "Read pending.txt",
        );
        account_turn(wire, 9);
        let list = wire.read("session.list");
        wire.reply(&list, json!([]));
        resolve_approval(wire, "pending", "allow");
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    initialize(&mut peer, Some(1));
    let session = open(&mut peer, &home);
    approval_frame(&mut peer, PATIENCE);
    prompt(&mut peer, 3, &session);
    completed(&mut peer, 3);
    peer.send(4, "session/list", json!({}));
    assert!(peer.response(4).get("result").is_some());
    peer.close();
    daemon.join().unwrap();
}
