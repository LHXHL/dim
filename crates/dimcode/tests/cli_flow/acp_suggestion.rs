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

fn observe_requests(gateway: &mut Wire, mut server: UnixStream, replies: mpsc::Sender<Value>) {
    let mut output = gateway.0.get_ref().try_clone().unwrap();
    let incoming = BufReader::new(server.try_clone().unwrap());
    let pending = Arc::new(Mutex::new(std::collections::HashSet::new()));
    let waiting = pending.clone();
    let reader = thread::spawn(move || {
        for line in incoming.lines() {
            let line = line.unwrap();
            let frame: Value = serde_json::from_str(&line).unwrap();
            if let Some(id) = frame["id"].as_u64()
                && waiting.lock().unwrap().remove(&id)
            {
                replies.send(frame["result"].clone()).unwrap();
            }
            if writeln!(output, "{line}").is_err() {
                break;
            }
        }
    });
    while let Some(line) = gateway.trailing_request() {
        let frame: Value = serde_json::from_str(&line).unwrap();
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

#[test]
fn predictions_follow_the_user_setting_and_resume_after_raising_the_limit() {
    let home = Home::new();
    let model = Model::new(&home);
    let endpoint = home.0.join("rust/model.sock");
    let _server = model_server(&home, &endpoint);
    let mut native = Wire::new(UnixStream::connect(&endpoint).unwrap());
    native.0.get_ref().set_read_timeout(Some(PATIENCE)).unwrap();
    native.send(json!({"jsonrpc":"2.0","id":1,"method":"hello",
        "params":{"protocolVersion":4,"clientKind":"cli"}}));
    response(&mut native, 1);
    let (tx, rx) = mpsc::channel();
    let observer = home.daemon(move |wire| {
        observe_requests(wire, UnixStream::connect(endpoint).unwrap(), tx);
    });
    let mut peer = Peer::spawn(
        home.command()
            .arg("--model-config")
            .arg(home.0.join("model.json"))
            .arg("acp"),
    );
    initialize(&mut peer, Some(1));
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
