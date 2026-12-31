use super::*;
use std::sync::mpsc::{self, Receiver};
use tokio::sync::oneshot;

pub(super) fn snapshot(frame: &Value) -> Option<&Value> {
    let update = &frame["params"]["update"];
    let goal = update["_meta"]["lody"].get("goal")?;
    assert_eq!(update["sessionUpdate"], "session_info_update");
    Some(goal)
}

fn latest(peer: &Peer) -> &Value {
    peer.updates
        .iter()
        .rev()
        .find_map(snapshot)
        .expect("a goal update")
}

pub(super) fn open(peer: &mut Peer, home: &Home) -> String {
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    let result = peer.response(2);
    result["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{result}"))
        .to_owned()
}

fn initialize(peer: &mut Peer, declared: bool, enabled: bool) {
    peer.send(1, "initialize", lody_initialize(declared, false));
    let response = peer.response(1);
    assert_eq!(response["result"]["protocolVersion"], 1, "{response}");
    let goal = response["result"]["agentCapabilities"]["_meta"]["lody"].get("goal");
    if enabled {
        let actions = ["set", "pause", "resume", "clear"];
        assert_eq!(
            goal,
            Some(
                &json!({"version":1,"actions":actions,"promptActions":actions,"controlActions":["pause","clear"]})
            )
        );
    } else {
        assert_eq!(goal, None);
    }
}

pub(super) fn prompt(peer: &mut Peer, id: i64, session: &str, action: &str) {
    let mut control = json!({"version":1,"action":action});
    if action == "set" {
        control["objective"] = json!("Reach Venus");
    }
    peer.send(id,"session/prompt",json!({
        "sessionId":session,
        "_meta":{"lody":{"goalControl":control}},
        "prompt":[{"type":"text","text":"FALLBACK_ONLY"},{"type":"image","mimeType":"image/png","data":"invalid"}]
    }));
}

pub(super) fn cancel(peer: &mut Peer, session: &str) {
    writeln!(
        peer.input,
        "{}",
        json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session}})
    )
    .unwrap();
    peer.input.flush().unwrap();
}

pub(super) fn expect_stop(peer: &mut Peer, id: i64, reason: &str) {
    let response = response_within(peer, id, PATIENCE);
    assert_eq!(response["result"]["stopReason"], reason, "{response}");
}

pub(super) fn wait_status(peer: &mut Peer, start: usize, status: &str) {
    peer.wait_update_after(start, status, &|frame| {
        snapshot(frame).is_some_and(|goal| goal["status"] == status)
    });
}

pub(super) fn close(peer: Peer) {
    peer.input.shutdown(Shutdown::Write).unwrap();
    let remaining = until_eof(peer.output);
    assert!(
        remaining.iter().all(|frame| frame.get("id").is_none()),
        "duplicate response: {remaining:?}"
    );
    assert!(wait(peer.child).status.success());
}

pub(super) struct Model {
    pub(super) requests: Receiver<(Value, oneshot::Sender<String>)>,
    _runtime: tokio::runtime::Runtime,
}

impl Model {
    pub(super) fn new(home: &Home) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let address = listener.local_addr().unwrap();
        let (tx, requests) = mpsc::channel();
        runtime.spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let tx = tx.clone();
                tokio::spawn(async move {
                    let Some((_, _, body)) = http_request(&mut stream).await else {
                        return;
                    };
                    let data = if body["messages"].as_array().is_some_and(|m| m.len() == 2)
                        && body["messages"][0]["content"]
                            .as_str()
                            .is_none_or(|text| !text.starts_with("You summarize a coding session"))
                        && title_request_input(&body).is_some()
                    {
                        model_frame(json!({"content":"Fixture title"}), json!("stop"))
                    } else {
                        let (reply, rx) = oneshot::channel();
                        if tx.send((body, reply)).is_err() {
                            return;
                        }
                        let Ok(data) = rx.await else {
                            return;
                        };
                        data
                    };
                    if data.starts_with('{') {
                        http_reply(
                            &mut stream,
                            "400 Bad Request",
                            "application/json",
                            &data,
                            false,
                        )
                        .await;
                        return;
                    }
                    http_reply(
                        &mut stream,
                        "200 OK",
                        "text/event-stream",
                        &format!("{data}data: [DONE]\n\n"),
                        false,
                    )
                    .await;
                });
            }
        });
        fs::write(home.0.join("model.json"),json!({"defaultModel":{"providerId":"local","modelId":"fixture-model"},"providers":[{"id":"local","kind":"openai-compatible","baseUrl":format!("http://{address}/v1"),"models":[{"id":"fixture-model","contextWindow":128000,"maxOutputTokens":4096,"config":{"maxTokens":256}}]}]}).to_string()).unwrap();
        Self {
            requests,
            _runtime: runtime,
        }
    }

    pub(super) fn next(&self, marker: &str) -> oneshot::Sender<String> {
        let (body, reply) = self.requests.recv_timeout(PATIENCE).expect("model request");
        let content = body["messages"].to_string();
        assert!(!content.contains("FALLBACK_ONLY"));
        assert!(content.contains(marker), "missing {marker}");
        reply
    }
}

fn real(home: &Home, declared: bool) -> Peer {
    let mut peer = Peer::spawn(
        home.command()
            .arg("--model-config")
            .arg(home.0.join("model.json"))
            .arg("acp"),
    );
    initialize(&mut peer, declared, declared);
    peer
}

pub(super) fn answer(reply: oneshot::Sender<String>, text: &str) {
    reply
        .send(
            model_frame(json!({"role":"assistant","content":text}), Value::Null)
                + &model_frame(json!({}), json!("stop")),
        )
        .unwrap();
}

#[test]
fn handshake_requires_both_declarations_and_the_plugin() {
    let home = Home::new();
    let _model = Model::new(&home);
    let mut peer = real(&home, false);
    let id = open(&mut peer, &home);
    assert!(peer.command(3, &id, "/goal").contains("No goal"));
    assert!(peer.command(4, &id, "/goal clear").contains("No goal"));
    prompt(&mut peer, 5, &id, "set");
    assert_eq!(
        peer.response(5)["error"]["data"]["code"],
        "unsupported_control"
    );
    assert!(!peer.updates.iter().any(|frame| snapshot(frame).is_some()));
    close(peer);
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(METHODS);
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    initialize(&mut peer, true, false);
    prompt(&mut peer, 2, "session", "set");
    assert_eq!(
        peer.response(2)["error"]["data"]["code"],
        "unsupported_control"
    );
    peer.send(
        3,
        "_lody/session/goal",
        json!({"sessionId":"session","action":"clear"}),
    );
    assert_eq!(peer.response(3)["error"]["code"], -32601);
    close(peer);
    daemon.join().unwrap();
}

fn finish_goal(continuation: oneshot::Sender<String>) {
    let arguments = json!({"status":"completed","summary":"all done"}).to_string();
    continuation.send(model_frame(json!({"role":"assistant","tool_calls":[{"index":0,"id":"goal-update","type":"function","function":{"name":"goal_update","arguments":arguments}}]}),Value::Null)+&model_frame(json!({}),json!("tool_calls"))).unwrap();
}

#[test]
fn one_prompt_owns_continuations_until_the_model_completes_the_goal() {
    let home = Home::new();
    let model = Model::new(&home);
    let mut peer = real(&home, true);
    let id = open(&mut peer, &home);
    assert!(latest(&peer).is_null());
    prompt(&mut peer, 3, &id, "resume");
    assert_eq!(peer.response(3)["error"]["code"], -32602);
    prompt(&mut peer, 4, &id, "set");
    wait_status(&mut peer, 0, "active");
    answer(model.next("Reach Venus"), "First orbit");
    let continuation = model.next("continuation");
    peer.send(
        5,
        "session/prompt",
        json!({"sessionId":id,"prompt":[{"type":"text","text":"more"}]}),
    );
    assert!(peer.response(5)["error"].is_object());
    finish_goal(continuation);
    answer(model.next("goal_update recorded"), "At Venus");
    expect_stop(&mut peer, 4, "end_turn");
    assert_eq!(
        latest(&peer),
        &json!({"status":"complete","objective":"Reach Venus"})
    );
    assert!(
        peer.updates
            .iter()
            .any(|frame| frame["params"]["update"]["content"]["text"] == "At Venus")
    );
    close(peer);
}

#[test]
fn running_controls_do_not_end_the_turn_and_cancel_stops_the_model() {
    let home = Home::new();
    let model = Model::new(&home);
    let mut peer = real(&home, true);
    let id = open(&mut peer, &home);
    for action in ["set", "resume", "invalid"] {
        peer.send(
            3,
            "_lody/session/goal",
            json!({"sessionId":id,"action":action}),
        );
        assert_eq!(peer.response(3)["error"]["code"], -32602);
    }
    for (i, action) in ["pause", "clear"].into_iter().enumerate() {
        let n = 10 + i as i64 * 2;
        prompt(&mut peer, n, &id, if i == 0 { "set" } else { "resume" });
        let held = model.next("Reach Venus");
        peer.send(
            n + 1,
            "_lody/session/goal",
            json!({"sessionId":id,"action":action}),
        );
        let result = peer.response(n + 1);
        assert_eq!(&result["result"]["goal"], latest(&peer));
        if i == 0 {
            assert_eq!(latest(&peer)["status"], "paused");
        } else {
            assert!(latest(&peer).is_null());
        }
        answer(held, "Done with this turn");
        expect_stop(&mut peer, n, "end_turn");
    }
    peer.send(
        14,
        "_lody/session/goal",
        json!({"sessionId":id,"action":"pause"}),
    );
    assert_eq!(peer.response(14)["result"], json!({"goal":null}));
    prompt(&mut peer, 15, &id, "set");
    let _held = model.next("Reach Venus");
    let start = peer.updates.len();
    cancel(&mut peer, &id);
    expect_stop(&mut peer, 15, "cancelled");
    wait_status(&mut peer, start, "paused");
    assert_eq!(latest(&peer)["lastReason"], "interrupted");
    close(peer);
}

#[test]
fn cancelling_a_held_goal_leaves_the_other_client_running() {
    let home = Home::new();
    let model = Model::new(&home);
    let mut other = real(&home, false);
    let id = open(&mut other, &home);
    other.send(
        3,
        "session/prompt",
        json!({"sessionId":id,"prompt":[{"type":"text","text":"Other client"}]}),
    );
    let held = model.next("Other client");
    let mut peer = real(&home, true);
    peer.send(
        2,
        "session/load",
        json!({"sessionId":id,"cwd":home.0,"mcpServers":[]}),
    );
    assert!(peer.response(2)["error"].is_null());
    prompt(&mut peer, 3, &id, "set");
    wait_status(&mut peer, 0, "active");
    cancel(&mut peer, &id);
    expect_stop(&mut peer, 3, "cancelled");
    wait_status(&mut peer, 0, "paused");
    answer(held, "Other reply");
    expect_stop(&mut other, 3, "end_turn");
    assert!(
        other
            .updates
            .iter()
            .any(|frame| frame["params"]["update"]["content"]["text"] == "Other reply")
    );
    assert!(peer.command(4, &id, "/goal").contains("paused"));
    assert!(model.requests.try_recv().is_err());
    close(peer);
    close(other);
}

pub(super) fn model_server(home: &Home, endpoint: &std::path::Path) -> OwnedChild {
    let mut server = OwnedChild::spawn(
        Command::new(env!("CARGO_BIN_EXE_dimcode"))
            .args(["app-server", "--unix"])
            .arg(endpoint)
            .args(["--no-ws", "--home"])
            .arg(home.0.join("rust"))
            .arg("--model-config")
            .arg(home.0.join("model.json"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped()),
    );
    let stdout = server.0.as_mut().unwrap().stdout.take().unwrap();
    let line = BufReader::new(stdout).lines().next().unwrap().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap()["unixPath"],
        json!(endpoint)
    );
    server
}

#[test]
fn new_load_and_resume_refresh_the_goal_after_daemon_restart() {
    let home = Home::new();
    let model = Model::new(&home);
    let endpoint = home.0.join("rust/daemon.sock");
    let server = model_server(&home, &endpoint);
    let mut peer = real(&home, true);
    let id = open(&mut peer, &home);
    assert!(latest(&peer).is_null());
    prompt(&mut peer, 3, &id, "set");
    let _held = model.next("Reach Venus");
    wait_status(&mut peer, 0, "active");
    peer.close();
    drop(server);
    let mut peer = real(&home, true);
    for (n, method) in [(2, "session/load"), (3, "session/resume")] {
        peer.updates.clear();
        peer.send(
            n,
            method,
            json!({"sessionId":id,"cwd":home.0,"mcpServers":[]}),
        );
        let response = peer.response(n);
        assert!(response["error"].is_null(), "{response}");
        assert_eq!(
            latest(&peer),
            &json!({"objective":"Reach Venus","status":"paused","lastReason":"interrupted_reload"})
        );
    }
    prompt(&mut peer, 4, &id, "clear");
    expect_stop(&mut peer, 4, "end_turn");
    assert!(latest(&peer).is_null());
    close(peer);
}

const GOALS: &[&str] = &[
    "session.goal.get",
    "session.goal.set",
    "session.goal.resume",
    "session.goal.clear",
    "session.goal.pause",
];

pub(super) fn view(status: &str) -> Value {
    if status == "clear" {
        return Value::Null;
    }
    let state = match status {
        "user" | "turn_failed" | "interrupted" => json!({"kind":"paused","reason":status}),
        _ => json!({"kind":status}),
    };
    json!({"objective":"Reach Venus","status":state,"evaluator":false})
}

pub(super) fn read(wire: &mut Wire, through: u64, goal: Value) {
    let get = wire.read("session.goal.get");
    wire.reply(
        &get,
        json!({"branchId":"main","through":through,"goal":goal}),
    );
}

fn hello(wire: &mut Wire) {
    wire.hello(&[METHODS, &["session.methods", "session.goal"]].concat());
}

fn begin(wire: &mut Wire, status: &str) {
    hello(wire);
    wire.created();
    command_session(wire, GOALS);
    read(wire, 8, view(status));
}

fn mock(home: &Home) -> Peer {
    let mut peer = Peer::start(home);
    initialize(&mut peer, true, true);
    assert_eq!(open(&mut peer, home), "session");
    peer
}

fn notify(wire: &mut Wire, evt: Value) {
    wire.notice(
        "session.event",
        json!({"sessionId":"session","branchId":"main","event":evt}),
    );
}

pub(super) fn marker(wire: &mut Wire, n: u64, mode: &str) {
    let block = if mode == "queue" {
        json!({"type":"raw","text":"<dim-goal kind=\"continuation\">"})
    } else {
        json!({"type":"raw","key":"goal:state","text":"state"})
    };
    notify(
        wire,
        event(
            n,
            &format!("goal-{n}"),
            "input",
            "message",
            json!({"mode":mode,"blocks":[block]}),
        ),
    );
}

fn change(wire: &mut Wire, method: &str, sequence: u64) {
    let request = wire.read(method);
    assert_eq!(request["params"]["branchId"], "main");
    if method == "session.goal.set" {
        assert_eq!(request["params"]["objective"], "Reach Venus");
    }
    wire.reply(&request, json!({"sequence":sequence}));
}

fn start(wire: &mut Wire) {
    begin(wire, "clear");
    change(wire, "session.goal.set", 9);
    read(wire, 9, view("active"));
}

fn turn(wire: &mut Wire, n: u64) {
    notify(
        wire,
        event(n, "open", "turn", "start", json!({"turn_id":"turn"})),
    );
    notify(
        wire,
        event(
            n + 1,
            "end",
            "turn",
            "end",
            json!({"turn_id":"turn","status":"completed","reason":"end_turn"}),
        ),
    );
    read(wire, n + 1, view("active"));
}

#[test]
fn changes_coalesce_and_late_reads_do_not_roll_back_a_control() {
    let home = Home::new();
    let (release, ready) = mpsc::sync_channel(0);
    let daemon = home.daemon(move |wire| {
        begin(wire, "clear");
        marker(wire, 9, "append");
        let first = wire.read("session.goal.get");
        marker(wire, 10, "append");
        marker(wire, 11, "append");
        wire.reply(
            &first,
            json!({"branchId":"main","through":9,"goal":view("active")}),
        );
        let follow = wire.read("session.goal.get");
        change(wire, "session.goal.pause", 12);
        read(wire, 12, view("user"));
        ready.recv_timeout(PATIENCE).unwrap();
        wire.reply(
            &follow,
            json!({"branchId":"main","through":11,"goal":view("blocked")}),
        );
        marker(wire, 13, "append");
        read(wire, 13, view("completed"));
        detached_eof(wire);
    });
    let mut peer = mock(&home);
    wait_status(&mut peer, 0, "active");
    peer.send(
        3,
        "_lody/session/goal",
        json!({"sessionId":"session","action":"pause"}),
    );
    assert_eq!(peer.response(3)["result"]["goal"]["lastReason"], "user");
    release.send(()).unwrap();
    wait_status(&mut peer, 0, "complete");
    let statuses: Vec<_> = peer
        .updates
        .iter()
        .filter_map(snapshot)
        .filter_map(|goal| goal["status"].as_str())
        .collect();
    assert_eq!(statuses, ["active", "paused", "complete"]);
    close(peer);
    daemon.join().unwrap();
}

#[test]
fn external_changes_project_every_status_and_explicit_null() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        begin(wire, "clear");
        for (n, status) in [
            "active",
            "turn_failed",
            "blocked",
            "completed",
            "none",
            "clear",
        ]
        .into_iter()
        .enumerate()
        {
            let n = n as u64 + 9;
            marker(wire, n, "append");
            read(wire, n, view(status));
        }
        detached_eof(wire);
    });
    let mut peer = mock(&home);
    for (index, status) in ["active", "paused", "blocked", "complete", "paused", "clear"]
        .into_iter()
        .enumerate()
    {
        while peer.updates.iter().filter_map(snapshot).count() < index + 2 {
            let from = peer.updates.len();
            peer.wait_update_after(from, "next goal", &|frame| snapshot(frame).is_some());
        }
        let goal = peer
            .updates
            .iter()
            .filter_map(snapshot)
            .nth(index + 1)
            .unwrap();
        if status == "clear" {
            assert!(goal.is_null());
        } else {
            assert_eq!(goal["status"], status);
        }
        if index == 1 {
            assert_eq!(goal["lastReason"], "turn_failed");
        }
    }
    close(peer);
    daemon.join().unwrap();
}

#[test]
fn resume_does_not_finish_from_the_old_paused_snapshot() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        begin(wire, "user");
        read(wire, 8, view("user"));
        change(wire, "session.goal.resume", 9);
        read(wire, 9, view("active"));
        marker(wire, 10, "append");
        read(wire, 10, view("completed"));
        detached_eof(wire);
    });
    let mut peer = mock(&home);
    prompt(&mut peer, 3, "session", "resume");
    expect_stop(&mut peer, 3, "end_turn");
    assert_eq!(latest(&peer)["status"], "complete");
    close(peer);
    daemon.join().unwrap();
}

#[test]
fn an_edit_between_turns_keeps_the_prompt_until_pause_or_clear() {
    for action in ["user", "clear"] {
        let home = Home::new();
        let (release, ready) = mpsc::sync_channel(0);
        let daemon = home.daemon(move |wire| {
            start(wire);
            turn(wire, 10);
            marker(wire, 12, "append");
            let mut edited = view("active");
            edited["objective"] = json!("Reach Mars");
            read(wire, 12, edited);
            ready.recv_timeout(PATIENCE).unwrap();
            marker(wire, 13, "append");
            read(wire, 13, view(action));
            detached_eof(wire);
        });
        let mut peer = mock(&home);
        prompt(&mut peer, 3, "session", "set");
        peer.wait_update("edited objective", &|frame| {
            snapshot(frame).is_some_and(|goal| goal["objective"] == "Reach Mars")
        });
        prompt(&mut peer, 4, "session", "set");
        assert_eq!(peer.response(4)["error"]["data"]["code"], "session_busy");
        release.send(()).unwrap();
        expect_stop(&mut peer, 3, "end_turn");
        if action == "clear" {
            assert!(latest(&peer).is_null());
        } else {
            assert_eq!(latest(&peer)["lastReason"], "user");
        }
        close(peer);
        daemon.join().unwrap();
    }
}

#[test]
fn cancellation_between_turns_settles_even_if_the_read_fails() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        start(wire);
        turn(wire, 10);
        let mut goal = view("active");
        goal["objective"] = json!("Next orbit");
        marker(wire, 12, "append");
        read(wire, 12, goal);
        change(wire, "session.goal.pause", 13);
        marker(wire, 13, "append");
        reject_read(wire);
        detached_eof(wire);
    });
    let mut peer = mock(&home);
    prompt(&mut peer, 3, "session", "set");
    peer.wait_update("between turns", &|frame| {
        snapshot(frame).is_some_and(|goal| goal["objective"] == "Next orbit")
    });
    cancel(&mut peer, "session");
    expect_stop(&mut peer, 3, "cancelled");
    close(peer);
    daemon.join().unwrap();
}

pub(super) fn reject_read(wire: &mut Wire) {
    let get = wire.read("session.goal.get");
    wire.send(json!({"jsonrpc":"2.0","id":get["id"],"error":{"code":-32000,"message":"Goal read failed"}}));
}

#[test]
fn a_failed_initial_read_is_unknown_and_a_prompt_read_retries_once() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        hello(wire);
        wire.created();
        command_session(wire, GOALS);
        reject_read(wire);
        change(wire, "session.goal.set", 9);
        reject_read(wire);
        reject_read(wire);
        detached_eof(wire);
    });
    let mut peer = mock(&home);
    assert!(!peer.updates.iter().any(|frame| snapshot(frame).is_some()));
    prompt(&mut peer, 3, "session", "set");
    assert!(
        peer.response(3)["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Goal read failed")
    );
    close(peer);
    daemon.join().unwrap();
}

#[test]
fn closing_stdin_between_turns_delivers_one_complete_reply() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        start(wire);
        turn(wire, 10);
        marker(wire, 12, "append");
        let mut edited = view("active");
        edited["objective"] = json!("At the gap");
        read(wire, 12, edited);
        detached_eof(wire);
    });
    let mut peer = mock(&home);
    prompt(&mut peer, 3, "session", "set");
    peer.wait_update("between turns", &|frame| {
        snapshot(frame).is_some_and(|goal| goal["objective"] == "At the gap")
    });
    peer.input.shutdown(Shutdown::Write).unwrap();
    let frames = until_eof(peer.output);
    let replies: Vec<_> = frames.iter().filter(|frame| frame["id"] == 3).collect();
    assert_eq!(replies.len(), 1, "{frames:?}");
    assert_eq!(replies[0]["error"]["data"]["code"], "connection_closing");
    assert!(wait(peer.child).status.success());
    daemon.join().unwrap();
}

fn pending_interruption(applied: bool, stop: bool) {
    let home = Home::new();
    let (tx, rx) = mpsc::sync_channel(0);
    let daemon=home.daemon(move|wire|{
        start(wire);
        turn(wire,10);
        marker(wire,12,"queue");
        read(wire,12,view("active"));
        if applied {
            notify(wire,event(13,"release","input","applied",json!({"input_id":"goal-12","mode":"queue"})));
        }
        if stop {
            notify(wire,event(14,"stop","stop","interrupt",json!({"reason":"stopped elsewhere","scope":"turn"})));
        }
        marker(wire,15,"append");
        read(wire,15,view(if stop{"interrupted"}else{"user"}));
        rx.recv_timeout(PATIENCE).unwrap();
        if applied {
            notify(wire,event(16,"late","turn","start",json!({"turn_id":"late"})));
            if !stop {
                wire.notice("session.model.progress",json!({"sessionId":"session","branchId":"main","requestId":"late","text":"Later content","textOffset":0,"thinking":"","thinkingOffset":0}));
            }
            notify(wire,event(17,"late-end","turn","end",json!({"turn_id":"late","status":if stop{"cancelled"}else{"completed"},"reason":"end_turn"})));
        }
        let submit=wire.read("session.submit");
        let input=event(18,"next","input","message",json!({"submission_id":submit["params"]["submissionId"],"mode":"queue","user":{"content":[{"type":"text","text":"Next message"}]}}));
        wire.reply(&submit,json!({"event":input}));
        notify(wire,input);
        notify(wire,event(19,"next-turn","turn","start",json!({"turn_id":"next-turn"})));
        notify(wire,event(20,"consumed","input","consumed",json!({"input_id":"next"})));
        notify(wire,event(21,"complete","turn","end",json!({"turn_id":"next-turn","status":"completed","reason":"end_turn"})));
        detached_eof(wire);
    });
    let mut peer = mock(&home);
    prompt(&mut peer, 3, "session", "set");
    expect_stop(&mut peer, 3, "end_turn");
    assert_eq!(
        latest(&peer)["lastReason"],
        if stop { "interrupted" } else { "user" }
    );
    tx.send(()).unwrap();
    if !stop {
        peer.wait_update("content after the goal reply", &|frame| {
            frame["params"]["update"]["content"]["text"] == "Later content"
        });
    }
    peer.send(
        4,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"Next message"}]}),
    );
    expect_stop(&mut peer, 4, "end_turn");
    close(peer);
    daemon.join().unwrap();
}

#[test]
fn external_stop_after_release_does_not_wait_for_a_cancelled_turn() {
    pending_interruption(true, true);
}

#[test]
fn pause_before_a_late_turn_replies_then_streams_and_accepts_new_work() {
    pending_interruption(true, false);
}

#[test]
fn an_unreleased_input_after_interrupted_compaction_does_not_hold_the_prompt() {
    pending_interruption(false, true);
}

#[test]
fn recovery_rechecks_both_active_and_paused_goals_without_replaying_the_mutation() {
    for paused in [true, false] {
        let home = Home::new();
        let endpoint = home.0.join("rust/daemon.sock");
        let listener = UnixListener::bind(&endpoint).unwrap();
        fs::set_permissions(&endpoint, fs::Permissions::from_mode(0o600)).unwrap();
        let (tx, rx) = mpsc::sync_channel(0);
        let daemon = thread::spawn(move || {
            let mut wire = accept_native(&listener);
            start(&mut wire);
            rx.recv_timeout(PATIENCE).unwrap();
            drop(wire);
            let mut wire = accept_native(&listener);
            hello(&mut wire);
            let attach = wire.read("session.attach");
            wire.reply(&attach, json!({}));
            let history = wire.read("session.history");
            wire.reply(
                &history,
                json!({"events":[],"through":10,"nextAfter":10,"done":true}),
            );
            command_methods(&mut wire, GOALS);
            read(&mut wire, 10, view(if paused { "user" } else { "active" }));
            if !paused {
                rx.recv_timeout(PATIENCE).unwrap();
                turn(&mut wire, 11);
                marker(&mut wire, 13, "append");
                read(&mut wire, 13, view("completed"));
            }
            detached_eof(&mut wire);
        });
        let mut peer = mock(&home);
        prompt(&mut peer, 3, "session", "set");
        wait_status(&mut peer, 0, "active");
        let start = peer.updates.len();
        tx.send(()).unwrap();
        if !paused {
            wait_status(&mut peer, start, "active");
            tx.send(()).unwrap();
        }
        expect_stop(&mut peer, 3, "end_turn");
        assert_eq!(
            latest(&peer)["status"],
            if paused { "paused" } else { "complete" }
        );
        close(peer);
        daemon.join().unwrap();
    }
}

#[test]
fn cancel_before_set_returns_pauses_then_withdraws_and_stops_if_already_released() {
    let home = Home::new();
    let (release, ready) = mpsc::sync_channel(0);
    let daemon = home.daemon(move |wire| {
        begin(wire, "clear");
        let set = wire.read("session.goal.set");
        marker(wire, 9, "queue");
        read(wire, 9, view("active"));
        ready.recv_timeout(PATIENCE).unwrap();
        wire.reply(&set, json!({"sequence":9}));
        change(wire, "session.goal.pause", 10);
        marker(wire, 10, "append");
        let withdraw = wire.read("session.input.withdraw");
        assert_eq!(withdraw["params"]["inputId"], "goal-9");
        wire.reply(&withdraw, json!({"status":"notHeld"}));
        notify(
            wire,
            event(
                11,
                "release",
                "input",
                "applied",
                json!({"input_id":"goal-9"}),
            ),
        );
        change(wire, "session.stop", 12);
        read(wire, 12, view("active"));
        detached_eof(wire);
    });
    let mut peer = mock(&home);
    prompt(&mut peer, 3, "session", "set");
    wait_status(&mut peer, 0, "active");
    cancel(&mut peer, "session");
    prompt(&mut peer, 4, "session", "set");
    assert_eq!(peer.response(4)["error"]["data"]["code"], "session_busy");
    release.send(()).unwrap();
    expect_stop(&mut peer, 3, "cancelled");
    close(peer);
    daemon.join().unwrap();
}

fn begin_with_replacements(wire: &mut Wire, status: &str) {
    let mut features = METHODS.to_vec();
    features.extend([
        "session.methods",
        "session.goal",
        "session.turn.get.inputId",
        "session.turn.get.replacedBy",
    ]);
    wire.hello(&features);
    wire.created();
    command_session(wire, GOALS);
    read(wire, 8, view(status));
}

pub(super) fn replace(wire: &mut Wire, old: &str, mode: &str) {
    notify(
        wire,
        event(
            11,
            "new",
            "input",
            "message",
            json!({"mode":mode,"user":{"content":[{"type":"text","text":"edited"}]}}),
        ),
    );
    let mut deleted = event(12, "deleted", "input", "deleted", json!({"input_id":old}));
    deleted["replacedBy"] = json!("new");
    notify(wire, deleted);
}

#[test]
fn queued_replacement_waits_for_its_own_turn_during_an_active_goal() {
    let home = Home::new();
    let daemon = home.daemon(move |wire| {
        begin_with_replacements(wire, "active");
        notify(
            wire,
            event(9, "start", "turn", "start", json!({"turn_id":"goal"})),
        );
        let submit = wire.read("session.submit");
        let input = event(
            10,
            "original",
            "input",
            "message",
            json!({
                "submission_id":submit["params"]["submissionId"],
                "user":submit["params"]["user"],"mode":"queue"
            }),
        );
        notify(wire, input.clone());
        replace(wire, "original", "queue");
        wire.reply(&submit, json!({"event":input}));
        notify(
            wire,
            event(
                13,
                "goal-end",
                "turn",
                "end",
                json!({"turn_id":"goal","status":"completed","reason":"end_turn"}),
            ),
        );
        notify(
            wire,
            event(14, "next", "turn", "start", json!({"turn_id":"own"})),
        );
        notify(
            wire,
            event(
                15,
                "consume",
                "input",
                "consumed",
                json!({"input_id":"new"}),
            ),
        );
        notify(
            wire,
            event(
                16,
                "end",
                "turn",
                "end",
                json!({"turn_id":"own","status":"completed","reason":"output_limit"}),
            ),
        );
        read(wire, 16, view("completed"));
        detached_eof(wire);
    });
    let mut peer = mock(&home);
    wait_status(&mut peer, 0, "active");
    peer.send(
        3,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"original"}]}),
    );
    expect_stop(&mut peer, 3, "max_tokens");
    wait_status(&mut peer, 0, "complete");
    assert!(
        replayed_text(&peer.updates)
            .iter()
            .all(|(role, _)| role != "user")
    );
    close(peer);
    daemon.join().unwrap();
}

#[test]
fn goal_cancel_stops_the_turn_that_consumed_a_steered_replacement() {
    let home = Home::new();
    let daemon = home.daemon(move |wire| {
        begin_with_replacements(wire, "clear");
        notify(
            wire,
            event(9, "start", "turn", "start", json!({"turn_id":"turn"})),
        );
        let set = wire.read("session.goal.set");
        marker(wire, 10, "queue");
        replace(wire, "goal-10", "steer");
        notify(
            wire,
            event(
                13,
                "apply",
                "input",
                "applied",
                json!({"input_id":"new","mode":"steer"}),
            ),
        );
        notify(
            wire,
            event(
                14,
                "consume",
                "input",
                "consumed",
                json!({"input_id":"new"}),
            ),
        );
        wire.reply(&set, json!({"sequence":10}));
        read(wire, 14, view("active"));
        notify(
            wire,
            event(
                15,
                "answer",
                "step",
                "text",
                json!({"turn_id":"turn","request_id":"model","delta":"ready"}),
            ),
        );
        change(wire, "session.stop", 16);
        notify(wire, ended(16, "turn"));
        read(wire, 16, view("interrupted"));
        detached_eof(wire);
    });
    let mut peer = mock(&home);
    prompt(&mut peer, 3, "session", "set");
    wait_status(&mut peer, 0, "active");
    peer.wait_update("text after consumption", &|frame| {
        frame["params"]["update"]["content"]["text"] == "ready"
    });
    cancel(&mut peer, "session");
    expect_stop(&mut peer, 3, "cancelled");
    wait_status(&mut peer, 0, "paused");
    close(peer);
    daemon.join().unwrap();
}

pub(super) fn barrier(peer: &mut Peer, id: i64) {
    peer.send(id, "session/list", json!({}));
    assert!(response_within(peer, id, PATIENCE)["error"].is_null());
}

pub(super) fn listed(wire: &mut Wire) {
    let list = wire.read("session.list");
    wire.reply(&list, json!([]));
}

#[test]
fn failed_load_restarts_the_displaced_read_before_the_next_goal() {
    let home = Home::new();
    let (signal, wait) = mpsc::sync_channel(0);
    let (release, ready) = mpsc::sync_channel(0);
    let daemon = home.daemon(move |wire| {
        begin(wire, "clear");
        marker(wire, 9, "append");
        let old = wire.read("session.goal.get");
        signal.send(()).unwrap();
        let load = wire.read("session.attach");
        wire.reply(
            &old,
            json!({"branchId":"main","through":9,"goal":view("blocked")}),
        );
        signal.send(()).unwrap();
        listed(wire);
        ready.recv_timeout(PATIENCE).unwrap();
        wire.send(json!({
            "jsonrpc":"2.0","id":load["id"],
            "error":{"code":-32602,"message":"Wrong directory"}
        }));
        read(wire, 9, view("user"));
        change(wire, "session.goal.set", 10);
        read(wire, 10, view("active"));
        turn(wire, 11);
        marker(wire, 13, "append");
        read(wire, 13, view("user"));
        detached_eof(wire);
    });
    let mut peer = mock(&home);
    wait.recv_timeout(PATIENCE).unwrap();
    peer.send(
        3,
        "session/load",
        json!({"sessionId":"session","cwd":home.0.join("other"),"mcpServers":[]}),
    );
    wait.recv_timeout(PATIENCE).unwrap();
    barrier(&mut peer, 4);
    release.send(()).unwrap();
    assert_eq!(peer.response(3)["error"]["code"], -32602);
    wait_status(&mut peer, 0, "paused");
    assert!(
        !peer
            .updates
            .iter()
            .filter_map(snapshot)
            .any(|s| s["status"] == "blocked")
    );
    prompt(&mut peer, 5, "session", "set");
    expect_stop(&mut peer, 5, "end_turn");
    assert_eq!(latest(&peer)["status"], "paused");
    close(peer);
    daemon.join().unwrap();
}

fn cancel_during_other_turn(clear: bool) {
    let home = Home::new();
    let model = Model::new(&home);
    let mut other = real(&home, false);
    let id = open(&mut other, &home);
    other.send(
        3,
        "session/prompt",
        json!({"sessionId":id,"prompt":[{"type":"text","text":"Other client"}]}),
    );
    let held = model.next("Other client");
    let mut peer = real(&home, true);
    peer.send(
        2,
        "session/load",
        json!({"sessionId":id,"cwd":home.0,"mcpServers":[]}),
    );
    assert!(peer.response(2)["error"].is_null());
    if clear {
        prompt(&mut peer, 3, &id, "clear");
        prompt(&mut peer, 4, &id, "set");
        assert_eq!(peer.response(4)["error"]["data"]["code"], "session_busy");
    } else {
        prompt(&mut peer, 3, &id, "set");
        wait_status(&mut peer, 0, "active");
        model._runtime.block_on(async {
            let mut third = dim_client::Client::connect(&dim_client::ConnectionConfig {
                endpoint: home.0.join("rust/daemon.sock"),
                server: dim_client::Server {
                    program: std::env::current_exe().unwrap(),
                    embedded: false,
                },
                profile: None,
                client_kind: "cli",
                client_name: "dim-acp-goal-test",
                protocol_version: 3,
            })
            .await
            .unwrap();
            let _: Value = third
                .typed("session.attach", json!({"sessionId":id}))
                .await
                .unwrap();
            let pending: Value = third
                .typed(
                    "session.input.pending",
                    json!({"sessionId":id,"branchId":"main"}),
                )
                .await
                .unwrap();
            let queue: Vec<_> = pending["inputs"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|v| v["mode"] == "queue")
                .collect();
            assert_eq!(queue.len(), 1, "{pending}");
            let withdrawn: Value = third
                .typed(
                    "session.input.withdraw",
                    json!({"sessionId":id,"branchId":"main","inputId":queue[0]["inputId"]}),
                )
                .await
                .unwrap();
            assert_eq!(withdrawn["status"], "deleted");
        });
    }
    cancel(&mut peer, &id);
    expect_stop(&mut peer, 3, "cancelled");
    answer(held, "Other reply");
    expect_stop(&mut other, 3, "end_turn");
    assert!(
        other
            .updates
            .iter()
            .any(|frame| frame["params"]["update"]["content"]["text"] == "Other reply")
    );
    assert!(model.requests.try_recv().is_err());
    close(peer);
    close(other);
}

#[test]
fn cancelling_a_goal_deleted_by_a_third_client_preserves_the_running_turn() {
    cancel_during_other_turn(false);
}

#[test]
fn cancelling_clear_does_not_stop_the_running_turn() {
    cancel_during_other_turn(true);
}

#[test]
fn wrong_branch_and_short_reads_each_fail_after_one_retry() {
    for (branch, through) in [("main", 8), ("other", 10)] {
        let home = Home::new();
        let daemon = home.daemon(move |wire| {
            begin(wire, "clear");
            change(wire, "session.goal.set", 9);
            for _ in 0..2 {
                let get = wire.read("session.goal.get");
                wire.reply(
                    &get,
                    json!({"branchId":branch,"through":through,"goal":view("user")}),
                );
            }
            listed(wire);
            detached_eof(wire);
        });
        let mut peer = mock(&home);
        prompt(&mut peer, 3, "session", "set");
        let response = response_within(&mut peer, 3, PATIENCE);
        assert_eq!(
            response["error"]["message"],
            "Invalid goal snapshot position"
        );
        assert!(latest(&peer).is_null());
        barrier(&mut peer, 4);
        close(peer);
        daemon.join().unwrap();
    }
}

#[test]
fn failed_refresh_cannot_republish_null_on_fast_resume() {
    for changed in [false, true] {
        let home = Home::new();
        let cwd = fs::canonicalize(&home.0).unwrap();
        let (signal, wait) = mpsc::sync_channel(0);
        let daemon = home.daemon(move |wire| {
            begin(wire, "clear");
            marker(wire, 9, "append");
            let first = wire.read("session.goal.get");
            if changed {
                marker(wire, 10, "append");
            }
            wire.send(json!({
                "jsonrpc":"2.0","id":first["id"],
                "error":{"code":-32000,"message":"Failed"}
            }));
            if changed {
                reject_read(wire);
            }
            signal.send(()).unwrap();
            listed(wire);
            read(wire, 10, view("active"));
            detached_eof(wire);
        });
        let mut peer = mock(&home);
        assert!(latest(&peer).is_null());
        wait.recv_timeout(PATIENCE).unwrap();
        barrier(&mut peer, 3);
        let from = peer.updates.len();
        peer.send(
            4,
            "session/resume",
            json!({"sessionId":"session","cwd":cwd,"mcpServers":[]}),
        );
        assert!(peer.response(4)["error"].is_null());
        assert!(
            peer.updates[from..]
                .iter()
                .filter_map(snapshot)
                .all(|goal| !goal.is_null()),
            "fast resume published the invalidated null snapshot"
        );
        wait_status(&mut peer, from, "active");
        let seen: Vec<_> = peer.updates[from..].iter().filter_map(snapshot).collect();
        assert_eq!(seen.len(), 1, "{seen:?}");
        close(peer);
        daemon.join().unwrap();
    }
}

#[derive(Clone, Copy, PartialEq)]
enum RecoveryCase {
    ShortBranch,
    OtherTurn,
    OwnedTurn,
    MissingStart,
    MissingTurn,
    Buffered,
    ConsumedBeforeLoss,
    Unconfirmed,
}

fn recovering_goal(case: RecoveryCase) {
    let home = Home::new();
    let endpoint = home.0.join("rust/daemon.sock");
    let listener = UnixListener::bind(&endpoint).unwrap();
    fs::set_permissions(&endpoint, fs::Permissions::from_mode(0o600)).unwrap();
    let (release, ready) = mpsc::sync_channel(0);
    let (restoring, wait) = mpsc::sync_channel(0);
    let daemon = thread::spawn(move || {
        let mut wire = accept_native(&listener);
        begin(&mut wire, "clear");
        if case == RecoveryCase::Unconfirmed {
            wire.read("session.goal.set");
            marker(&mut wire, 9, "queue");
        } else {
            change(&mut wire, "session.goal.set", 9);
        }
        read(&mut wire, 9, view("active"));
        if matches!(
            case,
            RecoveryCase::OwnedTurn
                | RecoveryCase::Buffered
                | RecoveryCase::MissingStart
                | RecoveryCase::MissingTurn
                | RecoveryCase::ConsumedBeforeLoss
        ) {
            marker(&mut wire, 9, "queue");
        }
        if matches!(
            case,
            RecoveryCase::ConsumedBeforeLoss
                | RecoveryCase::MissingStart
                | RecoveryCase::MissingTurn
        ) {
            notify(
                &mut wire,
                event(
                    10,
                    "open",
                    "turn",
                    "start",
                    json!({"turn_id":"active-turn"}),
                ),
            );
            if case == RecoveryCase::ConsumedBeforeLoss {
                notify(
                    &mut wire,
                    event(
                        11,
                        "consumed",
                        "input",
                        "consumed",
                        json!({"input_id":"goal-9"}),
                    ),
                );
            }
            marker(&mut wire, 12, "append");
            read(&mut wire, 12, view("active"));
        }
        ready.recv_timeout(PATIENCE).unwrap();
        drop(wire);
        let mut wire = accept_native(&listener);
        hello(&mut wire);
        let attach = wire.read("session.attach");
        restoring.send(()).unwrap();
        ready.recv_timeout(PATIENCE).unwrap();
        let (branch, through) = match case {
            RecoveryCase::ShortBranch => ("other", 3),
            RecoveryCase::OtherTurn => ("other", 16),
            RecoveryCase::OwnedTurn | RecoveryCase::Buffered | RecoveryCase::ConsumedBeforeLoss => {
                ("main", 12)
            }
            RecoveryCase::MissingStart | RecoveryCase::MissingTurn => ("main", 13),
            RecoveryCase::Unconfirmed => ("main", 9),
        };
        wire.reply(
            &attach,
            json!({"defaultBranch":{"branchId":branch,"sequence":through}}),
        );
        let history = wire.read("session.history");
        assert_eq!(history["params"]["branchId"], branch);
        let turn = event(
            through,
            "open",
            "turn",
            "start",
            json!({"turn_id":"active-turn"}),
        );
        let events = match case {
            RecoveryCase::OwnedTurn | RecoveryCase::Buffered => vec![
                event(
                    9,
                    "goal-9",
                    "input",
                    "message",
                    json!({"mode":"queue","blocks":[{"type":"raw","key":"goal:state","text":"state"}]}),
                ),
                event(
                    10,
                    "open",
                    "turn",
                    "start",
                    json!({"turn_id":"active-turn"}),
                ),
                event(
                    11,
                    "consumed",
                    "input",
                    "consumed",
                    json!({"input_id":"goal-9"}),
                ),
                event(
                    12,
                    "step",
                    "step",
                    "model-start",
                    json!({"turn_id":"active-turn","request_id":"request"}),
                ),
            ],
            RecoveryCase::MissingStart | RecoveryCase::MissingTurn => vec![event(
                13,
                "used",
                "input",
                "consumed",
                json!({"input_id":"goal-9"}),
            )],
            RecoveryCase::OtherTurn => vec![turn],
            _ => vec![],
        };
        wire.reply(
            &history,
            json!({"events":events,"through":through,"nextAfter":through,"done":true}),
        );
        command_methods(&mut wire, GOALS);
        let current = wire.read("session.turn.get");
        let running = matches!(
            case,
            RecoveryCase::OtherTurn
                | RecoveryCase::OwnedTurn
                | RecoveryCase::MissingStart
                | RecoveryCase::Buffered
                | RecoveryCase::ConsumedBeforeLoss
        );
        let active =
            running.then(|| json!({"turnId":"active-turn","sequence":through,"ended":false}));
        wire.reply(
            &current,
            json!({"branchId":branch,"through":through,"turn":active,"output":null}),
        );
        let get = wire.read("session.goal.get");
        assert_eq!(get["params"]["branchId"], branch);
        if case == RecoveryCase::Buffered {
            notify(
                &mut wire,
                event(
                    13,
                    "ordinary",
                    "input",
                    "message",
                    json!({"mode":"queue","user":{"content":[{"type":"text","text":"Later"}]}}),
                ),
            );
            notify(&mut wire, ended(14, "active-turn"));
            notify(
                &mut wire,
                event(15, "other", "turn", "start", json!({"turn_id":"other"})),
            );
            notify(
                &mut wire,
                event(
                    16,
                    "used",
                    "input",
                    "consumed",
                    json!({"input_id":"ordinary"}),
                ),
            );
        }
        let through = if case == RecoveryCase::Buffered {
            16
        } else {
            through
        };
        let goal = view(if branch == "main" { "active" } else { "clear" });
        wire.reply(
            &get,
            json!({"branchId":branch,"through":through,"goal":goal}),
        );
        if case == RecoveryCase::Buffered {
            change(&mut wire, "session.goal.pause", 17);
            marker(&mut wire, 17, "append");
            read(&mut wire, 17, view("user"));
        } else if case == RecoveryCase::MissingTurn {
            change(&mut wire, "session.goal.pause", 14);
        } else if matches!(
            case,
            RecoveryCase::OwnedTurn | RecoveryCase::ConsumedBeforeLoss | RecoveryCase::MissingStart
        ) {
            change(&mut wire, "session.stop", through + 1);
            notify(
                &mut wire,
                event(
                    through + 1,
                    "end",
                    "turn",
                    "end",
                    json!({"turn_id":"active-turn","status":"cancelled","reason":"stopped"}),
                ),
            );
            read(&mut wire, through + 1, view("interrupted"));
        }
        listed(&mut wire);
        detached_eof(&mut wire);
    });
    let mut peer = mock(&home);
    prompt(&mut peer, 3, "session", "set");
    wait_status(&mut peer, 0, "active");
    if case == RecoveryCase::Unconfirmed {
        cancel(&mut peer, "session");
        prompt(&mut peer, 4, "session", "set");
        assert_eq!(peer.response(4)["error"]["data"]["code"], "session_busy");
    }
    release.send(()).unwrap();
    wait.recv_timeout(PATIENCE).unwrap();
    if matches!(
        case,
        RecoveryCase::OtherTurn
            | RecoveryCase::OwnedTurn
            | RecoveryCase::MissingStart
            | RecoveryCase::MissingTurn
            | RecoveryCase::Buffered
            | RecoveryCase::ConsumedBeforeLoss
    ) {
        cancel(&mut peer, "session");
        peer.send(5, "session/list", json!({}));
        assert_eq!(
            peer.response(5)["error"]["data"]["code"],
            "daemon_unavailable"
        );
    }
    release.send(()).unwrap();
    let reply = response_within(&mut peer, 3, PATIENCE);
    if case == RecoveryCase::ShortBranch {
        assert_eq!(reply["error"]["data"]["code"], "submission_unknown");
    } else {
        assert_eq!(reply["result"]["stopReason"], "cancelled");
        let native = &reply["result"]["_meta"]["dim"]["nativeCancellation"];
        if matches!(
            case,
            RecoveryCase::OwnedTurn | RecoveryCase::MissingStart | RecoveryCase::ConsumedBeforeLoss
        ) {
            assert!(native.is_null(), "{reply}");
        } else {
            assert_eq!(native, "unconfirmed", "{reply}");
        }
    }
    if case == RecoveryCase::Buffered {
        wait_status(&mut peer, 0, "paused");
    }
    barrier(&mut peer, 6);
    if matches!(case, RecoveryCase::ShortBranch | RecoveryCase::OtherTurn) {
        assert!(latest(&peer).is_null());
    }
    close(peer);
    daemon.join().unwrap();
}

#[test]
fn replayed_consumption_identifies_the_running_turn_without_its_start() {
    recovering_goal(RecoveryCase::MissingStart);
    recovering_goal(RecoveryCase::MissingTurn);
}

#[test]
fn shorter_default_branch_never_inherits_the_old_read_position() {
    recovering_goal(RecoveryCase::ShortBranch);
}

#[test]
fn recovery_detaches_cancelled_goal_before_replaying_another_branch() {
    recovering_goal(RecoveryCase::OtherTurn);
}

#[test]
fn recovery_stops_the_consuming_turn_only_once() {
    recovering_goal(RecoveryCase::ConsumedBeforeLoss);
    recovering_goal(RecoveryCase::OwnedTurn);
}

#[test]
fn cancellation_of_a_sent_goal_with_lost_reply_is_unconfirmed() {
    recovering_goal(RecoveryCase::Unconfirmed);
}

#[test]
fn cancellation_checks_the_turn_at_the_read_position_after_a_missed_withdrawal() {
    let home = Home::new();
    let (miss, wait) = mpsc::sync_channel(0);
    let (resume, ready) = mpsc::sync_channel(0);
    let daemon = home.daemon(move |wire| {
        begin(wire, "clear");
        let set = wire.read("session.goal.set");
        marker(wire, 9, "queue");
        read(wire, 9, view("active"));
        wire.reply(&set, json!({"sequence":9}));
        change(wire, "session.goal.pause", 10);
        marker(wire, 10, "append");
        let withdraw = wire.read("session.input.withdraw");
        assert_eq!(withdraw["params"]["inputId"], "goal-9");
        wire.reply(&withdraw, json!({"status":"notHeld"}));
        miss.send(()).unwrap();
        listed(wire);
        ready.recv_timeout(PATIENCE).unwrap();
        notify(
            wire,
            event(
                11,
                "deleted",
                "input",
                "deleted",
                json!({"input_id":"goal-9"}),
            ),
        );
        notify(
            wire,
            event(12, "other", "turn", "start", json!({"turn_id":"other"})),
        );
        read(wire, 12, view("user"));
        detached_eof(wire);
    });
    let mut peer = mock(&home);
    prompt(&mut peer, 3, "session", "set");
    wait_status(&mut peer, 0, "active");
    cancel(&mut peer, "session");
    wait.recv_timeout(PATIENCE).unwrap();
    barrier(&mut peer, 4);
    resume.send(()).unwrap();
    expect_stop(&mut peer, 3, "cancelled");
    wait_status(&mut peer, 0, "paused");
    close(peer);
    daemon.join().unwrap();
}

pub(super) fn observer(home: &Home, model: &Model, id: &str) -> dim_client::Client {
    model._runtime.block_on(async {
        let mut client = dim_client::Client::connect(&dim_client::ConnectionConfig {
            endpoint: home.0.join("rust/daemon.sock"),
            server: dim_client::Server {
                program: std::env::current_exe().unwrap(),
                embedded: false,
            },
            profile: None,
            client_kind: "cli",
            client_name: "dim-acp-goal-test",
            protocol_version: 3,
        })
        .await
        .unwrap();
        let _: Value = client
            .typed("session.attach", json!({"sessionId":id}))
            .await
            .unwrap();
        client
    })
}

pub(super) fn native(
    model: &Model,
    client: &mut dim_client::Client,
    method: &str,
    id: &str,
    mut params: Value,
) -> Value {
    params["sessionId"] = json!(id);
    params["branchId"] = json!("main");
    model
        ._runtime
        .block_on(client.typed(method, params))
        .unwrap_or_else(|e| panic!("{method}: {e}"))
}

#[test]
fn revision_cancel_only_withdraws_the_original_goal() {
    cancel_queued_original(QueuedSuccessor::Withdraw);
}

#[test]
fn legacy_cancel_only_withdraws_the_original_goal() {
    cancel_queued_original(QueuedSuccessor::Legacy);
}

#[test]
fn cancelled_goal_leaves_its_successor_active_and_ready_to_run() {
    cancel_queued_original(QueuedSuccessor::Run);
}

enum QueuedSuccessor {
    Legacy,
    Withdraw,
    Run,
}

fn cancel_queued_original(successor: QueuedSuccessor) {
    let legacy = matches!(successor, QueuedSuccessor::Legacy);
    let home = Home::new();
    let model = Model::new(&home);
    let mut a = real(&home, false);
    let id = open(&mut a, &home);
    a.send(
        3,
        "session/prompt",
        json!({"sessionId":id,"prompt":[{"type":"text","text":"Other client"}]}),
    );
    let held = model.next("Other client");
    let proxy = Home::new();
    let daemon = legacy.then(|| {
        let listener = listen(&proxy);
        let endpoint = home.0.join("rust/daemon.sock");
        thread::spawn(move || goal_bridge(listener.accept().unwrap().0, &endpoint, true, None))
    });
    let mut b = if legacy {
        peer_via_proxy(&home, &proxy)
    } else {
        real(&home, true)
    };
    b.send(
        2,
        "session/load",
        json!({"sessionId":id,"cwd":home.0,"mcpServers":[]}),
    );
    assert!(b.response(2)["error"].is_null());
    let mut c = observer(&home, &model, &id);
    prompt(&mut b, 3, &id, "set");
    wait_status(&mut b, 0, "active");
    let queue = |c: &mut dim_client::Client| {
        native(&model, c, "session.input.pending", &id, json!({}))["inputs"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v["mode"] == "queue")
            .map(|v| v["inputId"].clone())
            .collect::<Vec<_>>()
    };
    let original = queue(&mut c);
    assert_eq!(original.len(), 1);
    native(
        &model,
        &mut c,
        "session.goal.set",
        &id,
        json!({"objective":"Reach Pluto"}),
    );
    b.wait_update("Pluto", &|f| {
        snapshot(f).is_some_and(|g| g["objective"] == "Reach Pluto")
    });
    let both = queue(&mut c);
    assert_eq!(both.len(), 2);
    assert_eq!(original, both[..1]);
    cancel(&mut b, &id);
    expect_stop(&mut b, 3, "cancelled");
    assert_eq!(
        queue(&mut c),
        both[1..],
        "the newer goal must remain queued"
    );
    if !legacy {
        let goal = native(&model, &mut c, "session.goal.get", &id, json!({}));
        assert_eq!(goal["goal"]["objective"], "Reach Pluto");
        assert_eq!(goal["goal"]["status"]["kind"], "active", "{goal}");
    }
    if !matches!(successor, QueuedSuccessor::Run) {
        native(
            &model,
            &mut c,
            "session.input.withdraw",
            &id,
            json!({"inputId":both[1]}),
        );
    }
    answer(held, "Other reply");
    expect_stop(&mut a, 3, "end_turn");
    if matches!(successor, QueuedSuccessor::Run) {
        let next = model.next("Reach Pluto");
        let turn = native(
            &model,
            &mut c,
            "session.turn.get",
            &id,
            json!({"inputId":both[1]}),
        );
        assert_eq!(turn["turn"]["ended"], false, "{turn}");
        finish_goal(next);
        answer(model.next("goal_update recorded"), "At Pluto");
        native(&model, &mut c, "session.idle", &id, json!({}));
    }
    close(b);
    if let Some(daemon) = daemon {
        daemon.join().unwrap();
    }
    close(a);
}

pub(super) fn listen(home: &Home) -> UnixListener {
    let endpoint = home.0.join("rust/daemon.sock");
    let listener = UnixListener::bind(&endpoint).unwrap();
    fs::set_permissions(endpoint, fs::Permissions::from_mode(0o600)).unwrap();
    listener
}

pub(super) fn bridge(stream: UnixStream, endpoint: &std::path::Path) {
    let mut server = UnixStream::connect(endpoint).unwrap();
    let mut client = stream.try_clone().unwrap();
    let mut replies = server.try_clone().unwrap();
    thread::scope(|scope| {
        scope.spawn(move || {
            let _ = std::io::copy(&mut replies, &mut client);
            let _ = client.shutdown(Shutdown::Both);
        });
        let _ = std::io::copy(&mut &stream, &mut server);
        let _ = server.shutdown(Shutdown::Both);
    });
}

fn peer_via_proxy(home: &Home, proxy: &Home) -> Peer {
    let mut b = Peer::spawn(
        proxy
            .command()
            .arg("--model-config")
            .arg(home.0.join("model.json"))
            .arg("acp"),
    );
    initialize(&mut b, true, true);
    b
}

pub(super) fn load_via_proxy(home: &Home, proxy: &Home, id: &str) -> Peer {
    let mut b = peer_via_proxy(home, proxy);
    b.send(
        2,
        "session/load",
        json!({"sessionId":id,"cwd":home.0,"mcpServers":[]}),
    );
    let loaded = b.response(2);
    assert!(loaded["error"].is_null(), "{loaded}");
    b
}

#[test]
fn recovered_goal_waits_for_a_buffered_continuation() {
    recover_with_newer_snapshot(false);
}

#[test]
fn recovered_goal_ends_before_a_buffered_resume_finishes() {
    recover_with_newer_snapshot(true);
}

fn recover_with_newer_snapshot(resume: bool) {
    let home = Home::new();
    let model = Model::new(&home);
    let mut host = real(&home, false);
    let id = open(&mut host, &home);
    let mut c = observer(&home, &model, &id);
    let proxy = Home::new();
    let listener = listen(&proxy);
    let endpoint = home.0.join("rust/daemon.sock");
    let (tx, rx) = mpsc::sync_channel(1);
    let (reading, held) = mpsc::sync_channel(0);
    let (release, ready) = mpsc::sync_channel(0);
    let (forwarded, events) = mpsc::channel();
    let daemon = thread::spawn(move || {
        let stream = listener.accept().unwrap().0;
        goal_bridge(stream, &endpoint, false, Some(tx));
        let stream = listener.accept().unwrap().0;
        let mut server = UnixStream::connect(endpoint).unwrap();
        let mut client = stream.try_clone().unwrap();
        let replies = server.try_clone().unwrap();
        thread::scope(|scope| {
            scope.spawn(move || {
                for line in BufReader::new(replies).lines().map_while(Result::ok) {
                    if writeln!(client, "{line}").is_err() {
                        break;
                    }
                    let msg: Value = serde_json::from_str(&line).unwrap();
                    let params = &msg["params"];
                    if let Some(seq) = params["event"]["sequence"]
                        .as_u64()
                        .or_else(|| params["item"]["sequence"].as_u64())
                    {
                        let _ = forwarded.send(seq);
                    }
                }
                let _ = client.shutdown(Shutdown::Both);
            });
            let mut requests = BufReader::new(stream);
            for line in requests.by_ref().lines().map_while(Result::ok) {
                let msg: Value = serde_json::from_str(&line).unwrap();
                if msg["method"] == "session.goal.get" {
                    reading.send(()).unwrap();
                    ready.recv_timeout(PATIENCE).unwrap();
                    writeln!(server, "{line}").unwrap();
                    break;
                }
                writeln!(server, "{line}").unwrap();
            }
            let _ = std::io::copy(&mut requests, &mut server);
            let _ = server.shutdown(Shutdown::Both);
        });
    });
    let mut b = load_via_proxy(&home, &proxy, &id);
    prompt(&mut b, 3, &id, "set");
    let first = model.next("Reach Venus");
    wait_status(&mut b, 0, "active");
    rx.recv_timeout(PATIENCE)
        .unwrap()
        .0
        .shutdown(Shutdown::Both)
        .unwrap();
    held.recv_timeout(PATIENCE).unwrap();
    if resume {
        native(&model, &mut c, "session.goal.pause", &id, json!({}));
    }
    answer(first, "First orbit");
    if resume {
        native(&model, &mut c, "session.idle", &id, json!({}));
        let turn = native(&model, &mut c, "session.turn.get", &id, json!({}));
        assert_eq!(turn["turn"]["ended"], true, "{turn}");
        native(&model, &mut c, "session.goal.resume", &id, json!({}));
    }
    let second = model.next(if resume {
        "Reach Venus"
    } else {
        "continuation"
    });
    let pause = native(&model, &mut c, "session.goal.pause", &id, json!({}));
    let through = pause["sequence"].as_u64().unwrap();
    let deadline = Instant::now() + PATIENCE;
    while events
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .unwrap()
        < through
    {}
    release.send(()).unwrap();
    wait_status(&mut b, 0, "paused");
    if resume {
        expect_stop(&mut b, 3, "end_turn");
    }
    barrier(&mut b, 4);
    let turn = native(&model, &mut c, "session.turn.get", &id, json!({}));
    assert_eq!(turn["turn"]["ended"], false, "{turn}");
    answer(second, "Second orbit");
    b.wait_update("second turn text before prompt reply", &|f| {
        f["params"]["update"]["content"]["text"] == "Second orbit"
    });
    if !resume {
        expect_stop(&mut b, 3, "end_turn");
    }
    close(b);
    daemon.join().unwrap();
    close(host);
}

#[test]
fn revision_recovery_gap_does_not_claim_the_continuation_stopped() {
    recovery_gap(false);
}

#[test]
fn recovery_reports_the_original_turn_before_the_replacement_continues() {
    recovery_gap(true);
}

pub(super) fn fail(request: oneshot::Sender<String>, message: &str) {
    request
        .send(json!({"error":{"type":"invalid_request_error","message":message}}).to_string())
        .unwrap();
}

fn goal_bridge(
    stream: UnixStream,
    endpoint: &std::path::Path,
    legacy: bool,
    receipt: Option<mpsc::SyncSender<(UnixStream, u64)>>,
) {
    let mut server = UnixStream::connect(endpoint).unwrap();
    let mut client = stream.try_clone().unwrap();
    let replies = server.try_clone().unwrap();
    let set = std::sync::Mutex::new(None);
    thread::scope(|scope| {
        let request = &set;
        scope.spawn(move || {
            for line in BufReader::new(replies).lines().map_while(Result::ok) {
                let mut frame: Value = serde_json::from_str(&line).unwrap();
                let line = if legacy
                    && let Some(Value::Array(features)) = frame.pointer_mut("/result/features")
                {
                    features
                        .retain(|f| f != "session.goal.get.run" && f != "session.goal.pause.run");
                    frame.to_string()
                } else {
                    line
                };
                if writeln!(client, "{line}").is_err() {
                    break;
                }
                if let Some(tx) = &receipt
                    && let Some(id) = frame["id"].as_u64()
                    && Some(id) == *request.lock().unwrap()
                {
                    let sequence = frame["result"]["sequence"].as_u64().unwrap();
                    tx.send((client.try_clone().unwrap(), sequence)).unwrap();
                }
            }
            let _ = client.shutdown(Shutdown::Both);
        });
        for line in BufReader::new(stream).lines().map_while(Result::ok) {
            let frame: Value = serde_json::from_str(&line).unwrap();
            if frame["method"] == "session.goal.set" {
                *set.lock().unwrap() = frame["id"].as_u64();
            }
            if legacy && frame["method"] == "session.goal.get" {
                assert!(frame["params"].get("run").is_none());
            }
            if writeln!(server, "{line}").is_err() {
                break;
            }
        }
        let _ = server.shutdown(Shutdown::Both);
    });
}

fn goal_proxy(
    home: &Home,
    proxy: &Home,
    legacy: bool,
) -> (
    Receiver<(UnixStream, u64)>,
    mpsc::SyncSender<()>,
    thread::JoinHandle<()>,
) {
    let listener = listen(proxy);
    let endpoint = home.0.join("rust/daemon.sock");
    let (tx, rx) = mpsc::sync_channel(1);
    let (go, ready) = mpsc::sync_channel(0);
    let daemon = thread::spawn(move || {
        goal_bridge(listener.accept().unwrap().0, &endpoint, legacy, Some(tx));
        let stream = listener.accept().unwrap().0;
        ready.recv_timeout(PATIENCE).unwrap();
        if legacy {
            goal_bridge(stream, &endpoint, true, None);
        } else {
            bridge(stream, &endpoint);
        }
    });
    (rx, go, daemon)
}

#[test]
fn legacy_recovery_cannot_stop_a_replacement_goals_continuation() {
    let home = Home::new();
    let model = Model::new(&home);
    let mut host = real(&home, false);
    let id = open(&mut host, &home);
    let mut c = observer(&home, &model, &id);
    let proxy = Home::new();
    let (rx, go, daemon) = goal_proxy(&home, &proxy, true);
    let mut b = load_via_proxy(&home, &proxy, &id);
    prompt(&mut b, 3, &id, "set");
    let first = model.next("Reach Venus");
    wait_status(&mut b, 0, "active");
    let (connection, original) = rx.recv_timeout(PATIENCE).unwrap();
    barrier(&mut b, 4);
    connection.shutdown(Shutdown::Both).unwrap();
    let replacement = native(
        &model,
        &mut c,
        "session.goal.set",
        &id,
        json!({"objective":"Reach Pluto"}),
    );
    assert!(replacement["sequence"].as_u64().unwrap() > original);
    answer(first, "At Venus");
    answer(model.next("Reach Pluto"), "First orbit");
    let continuation = model.next("continuation");
    let before = native(&model, &mut c, "session.turn.get", &id, json!({}));
    assert_eq!(before["turn"]["ended"], false);
    go.send(()).unwrap();
    b.wait_update("replacement", &|f| {
        snapshot(f).is_some_and(|g| g["objective"] == "Reach Pluto")
    });
    cancel(&mut b, &id);
    let reply = response_within(&mut b, 3, PATIENCE);
    assert_eq!(reply["result"]["stopReason"], "cancelled", "{reply}");
    assert_eq!(
        reply["result"]["_meta"]["dim"]["nativeCancellation"],
        "unconfirmed"
    );
    let paused = native(&model, &mut c, "session.goal.get", &id, json!({}));
    assert_eq!(paused["goal"]["status"]["reason"], "user", "{paused}");
    let running = native(&model, &mut c, "session.turn.get", &id, json!({}));
    assert_eq!(running["turn"]["turnId"], before["turn"]["turnId"]);
    assert_eq!(running["turn"]["ended"], false);
    answer(continuation, "Still running");
    native(&model, &mut c, "session.idle", &id, json!({}));
    let end = native(&model, &mut c, "session.turn.get", &id, json!({}));
    assert_eq!(end["turn"]["turnId"], before["turn"]["turnId"]);
    assert_eq!(end["turn"]["outcome"]["status"], "completed");
    close(b);
    daemon.join().unwrap();
    close(host);
}

enum AfterGoal {
    AppendNotes,
    AppendAfterStop,
    SuccessfulTurn,
    FailedTurn,
}

fn recover_goal_outcome(after: AfterGoal) {
    let home = Home::new();
    let model = Model::new(&home);
    let mut host = real(&home, true);
    let id = open(&mut host, &home);
    let mut c = observer(&home, &model, &id);
    let proxy = Home::new();
    let (rx, go, daemon) = goal_proxy(&home, &proxy, false);
    let mut b = load_via_proxy(&home, &proxy, &id);
    prompt(&mut b, 3, &id, "set");
    let running = model.next("Reach Venus");
    wait_status(&mut b, 0, "active");
    rx.recv_timeout(PATIENCE)
        .unwrap()
        .0
        .shutdown(Shutdown::Both)
        .unwrap();
    let success = matches!(after, AfterGoal::FailedTurn);
    if success {
        native(&model, &mut c, "session.goal.pause", &id, json!({}));
        answer(running, "At Venus");
    } else if matches!(after, AfterGoal::AppendAfterStop) {
        native(&model, &mut c, "session.stop", &id, json!({}));
        drop(running);
    } else {
        fail(running, "Orbit refused");
    }
    native(&model, &mut c, "session.idle", &id, json!({}));
    wait_status(&mut host, 0, "paused");
    let turn = native(&model, &mut c, "session.turn.get", &id, json!({}));
    assert_eq!(
        turn["turn"]["outcome"]["status"],
        match after {
            AfterGoal::FailedTurn => "completed",
            AfterGoal::AppendAfterStop => "cancelled",
            _ => "failed",
        },
        "{turn}"
    );
    let goal = native(&model, &mut c, "session.goal.get", &id, json!({}));
    assert_eq!(goal["goal"]["status"]["kind"], "paused", "{goal}");
    match after {
        AfterGoal::AppendNotes | AfterGoal::AppendAfterStop => {
            for i in 0..18 {
                native(
                    &model,
                    &mut c,
                    "session.submit",
                    &id,
                    json!({"mode":"append","text":format!("Note {i}")}),
                );
            }
        }
        AfterGoal::SuccessfulTurn | AfterGoal::FailedTurn => {
            host.send(
                3,
                "session/prompt",
                json!({"sessionId":id,"prompt":[{"type":"text","text":"Other turn"}]}),
            );
            let other = model.next("Other turn");
            if success {
                fail(other, "Other client error");
                let reply = host.response(3);
                assert_eq!(reply["error"]["data"]["code"], "turn_failed", "{reply}");
            } else {
                answer(other, "All done");
                expect_stop(&mut host, 3, "end_turn");
            }
        }
    }
    let page = native(
        &model,
        &mut c,
        "session.history.display",
        &id,
        json!({"tail":true,"transcript":true,"entries":16,"limit":128}),
    );
    let in_page = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["sequence"] == turn["turn"]["sequence"]);
    assert_eq!(
        in_page,
        matches!(after, AfterGoal::SuccessfulTurn | AfterGoal::FailedTurn)
    );
    go.send(()).unwrap();
    let reply = response_within(&mut b, 3, PATIENCE);
    close(b);
    daemon.join().unwrap();
    close(host);
    if success {
        assert_eq!(reply["result"]["stopReason"], "end_turn", "{reply}");
    } else if matches!(after, AfterGoal::AppendAfterStop) {
        assert_eq!(reply["result"]["stopReason"], "cancelled", "{reply}");
    } else {
        assert_eq!(reply["error"]["data"]["code"], "turn_failed", "{reply}");
    }
}

#[test]
fn recovered_goal_outcome_reports_failure_outside_replay() {
    recover_goal_outcome(AfterGoal::AppendNotes);
}

#[test]
fn recovered_goal_outcome_keeps_failure_across_another_clients_success() {
    recover_goal_outcome(AfterGoal::SuccessfulTurn);
}

#[test]
fn recovered_goal_outcome_ignores_another_clients_failure() {
    recover_goal_outcome(AfterGoal::FailedTurn);
}

#[test]
fn recovered_goal_outcome_reports_cancellation_outside_replay() {
    recover_goal_outcome(AfterGoal::AppendAfterStop);
}

fn recovery_gap(replaced: bool) {
    let home = Home::new();
    let model = Model::new(&home);
    let mut host = real(&home, false);
    let id = open(&mut host, &home);
    let mut c = observer(&home, &model, &id);
    let proxy = Home::new();
    let (rx, go, daemon) = goal_proxy(&home, &proxy, false);
    let mut b = load_via_proxy(&home, &proxy, &id);
    prompt(&mut b, 3, &id, "set");
    let first = model.next("Reach Venus");
    wait_status(&mut b, 0, "active");
    if replaced {
        native(
            &model,
            &mut c,
            "session.goal.edit",
            &id,
            json!({"objective":"Venus in progress"}),
        );
        b.wait_update("first turn", &|f| {
            snapshot(f).is_some_and(|g| g["objective"] == "Venus in progress")
        });
    }
    rx.recv_timeout(PATIENCE)
        .unwrap()
        .0
        .shutdown(Shutdown::Both)
        .unwrap();
    let mut request = first;
    if replaced {
        native(
            &model,
            &mut c,
            "session.goal.set",
            &id,
            json!({"objective":"Reach Pluto"}),
        );
    } else {
        answer(request, "First orbit");
        request = model.next("continuation");
    }
    for i in 0..10 {
        native(
            &model,
            &mut c,
            "session.goal.edit",
            &id,
            json!({"objective":format!("Orbit {i}")}),
        );
    }
    native(
        &model,
        &mut c,
        "session.submit",
        &id,
        json!({"text":"Later","mode":"queue"}),
    );
    let before = native(&model, &mut c, "session.turn.get", &id, json!({}));
    assert_eq!(before["turn"]["ended"], false, "{before}");
    go.send(()).unwrap();
    b.wait_update("recovered objective", &|f| {
        snapshot(f).is_some_and(|g| g["objective"] == "Orbit 9")
    });
    if replaced {
        barrier(&mut b, 4);
        let recovered = native(&model, &mut c, "session.turn.get", &id, json!({}));
        assert_eq!(recovered["turn"]["turnId"], before["turn"]["turnId"]);
        answer(request, "First orbit");
        request = model.next("Reach Pluto");
        expect_stop(&mut b, 3, "end_turn");
        let running = native(&model, &mut c, "session.turn.get", &id, json!({}));
        assert_ne!(running["turn"]["turnId"], before["turn"]["turnId"]);
        assert_eq!(running["turn"]["ended"], false);
        let goal = native(&model, &mut c, "session.goal.get", &id, json!({}));
        assert_eq!(goal["goal"]["status"]["kind"], "active");
        native(&model, &mut c, "session.stop", &id, json!({}));
    } else {
        cancel(&mut b, &id);
        let result = response_within(&mut b, 3, PATIENCE);
        assert_eq!(result["result"]["stopReason"], "cancelled", "{result}");
        let after = native(&model, &mut c, "session.turn.get", &id, json!({}));
        assert_eq!(after["turn"]["turnId"], before["turn"]["turnId"]);
        assert_eq!(after["turn"]["ended"], false);
        assert_eq!(
            result["result"]["_meta"]["dim"]["nativeCancellation"], "unconfirmed",
            "{result}"
        );
    }
    drop(request);
    close(b);
    daemon.join().unwrap();
    close(host);
}

fn ended(n: u64, turn: &str) -> Value {
    event(
        n,
        "end",
        "turn",
        "end",
        json!({"turn_id":turn,"status":"cancelled","reason":"stopped"}),
    )
}

#[test]
fn revision_cancel_after_release_checks_consumption_at_turn_end() {
    let home = Home::new();
    let (started, wait) = mpsc::sync_channel(0);
    let (resume, ready) = mpsc::sync_channel(0);
    let daemon = home.daemon(move |wire| {
        begin(wire, "clear");
        let set = wire.read("session.goal.set");
        marker(wire, 9, "queue");
        read(wire, 9, view("active"));
        wire.reply(&set, json!({"sequence":9}));
        let pause = wire.read("session.goal.pause");
        marker(wire, 10, "append");
        notify(
            wire,
            event(
                11,
                "apply",
                "input",
                "applied",
                json!({"input_id":"goal-9","mode":"queue"}),
            ),
        );
        notify(
            wire,
            event(
                12,
                "stop",
                "stop",
                "interrupt",
                json!({"reason":"stopped elsewhere","scope":"turn"}),
            ),
        );
        notify(
            wire,
            event(13, "start", "turn", "start", json!({"turn_id":"T"})),
        );
        started.send(()).unwrap();
        listed(wire);
        ready.recv_timeout(PATIENCE).unwrap();
        wire.reply(&pause, json!({"sequence":10}));
        change(wire, "session.stop", 14);
        notify(wire, ended(14, "T"));
        read(wire, 14, view("user"));
        let submit = wire.read("session.submit");
        let input = event(
            15,
            "new",
            "input",
            "message",
            json!({
                "submission_id":submit["params"]["submissionId"],
                "user":submit["params"]["user"],"mode":"queue"
            }),
        );
        wire.reply(&submit, json!({"event":input}));
        notify(wire, input);
        notify(
            wire,
            event(16, "start", "turn", "start", json!({"turn_id":"next"})),
        );
        for (n, id) in [(17, "goal-9"), (18, "new")] {
            notify(
                wire,
                event(n, id, "input", "consumed", json!({"input_id":id})),
            );
        }
        notify(
            wire,
            event(
                19,
                "done",
                "turn",
                "end",
                json!({
                    "turn_id":"next","status":"completed","reason":"end_turn"
                }),
            ),
        );
        detached_eof(wire);
    });
    let mut b = mock(&home);
    prompt(&mut b, 3, "session", "set");
    wait_status(&mut b, 0, "active");
    cancel(&mut b, "session");
    wait.recv_timeout(PATIENCE).unwrap();
    barrier(&mut b, 4);
    resume.send(()).unwrap();
    let reply = response_within(&mut b, 3, PATIENCE);
    assert_eq!(reply["result"]["stopReason"], "cancelled", "{reply}");
    assert_eq!(
        reply["result"]["_meta"]["dim"]["nativeCancellation"], "unconfirmed",
        "the released input survived T: {reply}"
    );
    wait_status(&mut b, 0, "paused");
    b.send(
        5,
        "session/prompt",
        json!({
            "sessionId":"session","prompt":[{"type":"text","text":"Next"}]
        }),
    );
    expect_stop(&mut b, 5, "end_turn");
    close(b);
    daemon.join().unwrap();
}

#[test]
fn revision_approval_does_not_block_cancel_after_withdrawal() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        begin(wire, "clear");
        notify(
            wire,
            event(9, "start", "turn", "start", json!({"turn_id":"A"})),
        );
        let set = wire.read("session.goal.set");
        marker(wire, 10, "queue");
        read(wire, 10, view("active"));
        wire.reply(&set, json!({"sequence":10}));
        change(wire, "session.goal.pause", 11);
        marker(wire, 11, "append");
        let withdraw = wire.read("session.input.withdraw");
        assert_eq!(withdraw["params"]["inputId"], "goal-10");
        notify(
            wire,
            event(
                12,
                "deleted",
                "input",
                "deleted",
                json!({"input_id":"goal-10"}),
            ),
        );
        wire.reply(&withdraw, json!({"status":"notHeld"}));
        wire.notice(
            "approval.request",
            json!({
                "sessionId":"session","branchId":"main","requestId":"approval",
                "call":{"name":"exec","input":{"command":"echo test"}},"reason":"Run command?"
            }),
        );
        read(wire, 13, view("user"));
        detached_eof(wire);
    });
    let mut b = mock(&home);
    prompt(&mut b, 3, "session", "set");
    wait_status(&mut b, 0, "active");
    cancel(&mut b, "session");
    let mut approval = false;
    let mut replied = false;
    let deadline = Instant::now() + PATIENCE;
    while !approval || !replied {
        let frame = b
            .frame_before(deadline)
            .expect("cancellation must not wait for the approval sequence");
        if frame["method"] == "session/request_permission" {
            approval = true;
        } else if frame["id"] == 3 {
            assert!(!replied);
            assert_eq!(frame["result"]["stopReason"], "cancelled");
            assert!(frame["result"]["_meta"]["dim"]["nativeCancellation"].is_null());
            replied = true;
        } else {
            b.updates.push(frame);
        }
    }
    wait_status(&mut b, 0, "paused");
    close(b);
    daemon.join().unwrap();
}

#[test]
fn revision_replay_includes_buffered_events_before_cancelling() {
    recovering_goal(RecoveryCase::Buffered);
}

fn restore_reads(wire: &mut Wire, count: usize, through: u64) -> Vec<Value> {
    let mut reads = Vec::new();
    while reads.len() < count {
        let request = wire.frame();
        match request["method"].as_str().unwrap() {
            "session.attach" => wire.reply(
                &request,
                json!({
                    "defaultBranch":{"branchId":"main","sequence":through}
                }),
            ),
            "session.history" => wire.reply(
                &request,
                json!({
                    "events":[],"through":through,"nextAfter":through,"done":true
                }),
            ),
            "session.methods" => {
                let methods = GOALS
                    .iter()
                    .map(|name| json!({"name":name,"mutating":!name.ends_with(".get")}))
                    .collect::<Vec<_>>();
                wire.reply(&request, json!({"methods":methods}));
            }
            "session.goal.get" => reads.push(request),
            _ => assert!(wire.empty_state(&request), "{request}"),
        }
    }
    reads
}

#[test]
fn revision_closing_last_recovering_session_preserves_other_cancellation() {
    let home = Home::new();
    let listener = listen(&home);
    let (go, ready) = mpsc::sync_channel(0);
    let (restored, wait) = mpsc::sync_channel(0);
    let daemon = thread::spawn(move || {
        let mut w = accept_native(&listener);
        start(&mut w);
        marker(&mut w, 9, "append");
        command_session(&mut w, GOALS);
        read(&mut w, 8, view("clear"));
        ready.recv_timeout(PATIENCE).unwrap();
        drop(w);
        let mut w = accept_native(&listener);
        hello(&mut w);
        let requests = restore_reads(&mut w, 2, 9);
        let a = requests
            .iter()
            .find(|r| r["params"]["sessionId"] == "session")
            .unwrap();
        let b = requests
            .iter()
            .find(|r| r["params"]["sessionId"] == "second")
            .unwrap();
        restored.send(()).unwrap();
        ready.recv_timeout(PATIENCE).unwrap();
        let mut goal = view("active");
        goal["objective"] = json!("Recovered");
        w.reply(a, json!({"branchId":"main","through":9,"goal":goal}));
        ready.recv_timeout(PATIENCE).unwrap();
        w.notice("session.closed", json!({"sessionId":"second"}));
        w.reply(b, json!({"branchId":"main","through":9,"goal":null}));
        change(&mut w, "session.goal.pause", 10);
        marker(&mut w, 10, "append");
        read(&mut w, 10, view("user"));
        detached_eof(&mut w);
    });
    let mut b = mock(&home);
    prompt(&mut b, 3, "session", "set");
    wait_status(&mut b, 0, "active");
    b.send(
        4,
        "session/load",
        json!({"sessionId":"second","cwd":home.0,"mcpServers":[]}),
    );
    assert!(b.response(4)["error"].is_null());
    go.send(()).unwrap();
    wait.recv_timeout(PATIENCE).unwrap();
    cancel(&mut b, "session");
    b.send(5, "session/list", json!({}));
    assert_eq!(b.response(5)["error"]["data"]["code"], "daemon_unavailable");
    go.send(()).unwrap();
    b.wait_update("first restored", &|f| {
        snapshot(f).is_some_and(|g| g["objective"] == "Recovered")
    });
    go.send(()).unwrap();
    expect_stop(&mut b, 3, "cancelled");
    wait_status(&mut b, 0, "paused");
    close(b);
    daemon.join().unwrap();
}

#[test]
fn revision_previous_owner_cannot_complete_a_recovered_read() {
    let home = Home::new();
    let listener = listen(&home);
    let (go, ready) = mpsc::sync_channel(0);
    let (resumed, wait) = mpsc::sync_channel(0);
    let daemon = thread::spawn(move || {
        let mut w = accept_native(&listener);
        begin(&mut w, "clear");
        ready.recv_timeout(PATIENCE).unwrap();
        drop(w);
        let mut w = accept_native(&listener);
        hello(&mut w);
        let first = restore_reads(&mut w, 1, 8);
        w.reply(
            &first[0],
            json!({"branchId":"main","through":8,"goal":view("active")}),
        );
        let attach = w.read("session.attach");
        w.reply(&attach, json!({}));
        let history = w.read("session.history");
        let images = ["one", "two"].map(|id| {
            json!({
                "type":"image","source":{"type":"file","mediaType":"image/png","fileId":id}
            })
        });
        w.reply(
            &history,
            json!({"events":[
            event(1,"media","input","message",json!({"user":{"content":images},"mode":"queue"})),
            event(2,"start","turn","start",json!({"turn_id":"old"})),
            event(3,"used","input","consumed",json!({"input_id":"media"})),
            ended(4,"old")
        ],"through":8,"nextAfter":8,"done":true}),
        );
        command_methods(&mut w, GOALS);
        read(&mut w, 8, view("clear"));
        for _ in 0..2 {
            let read = w.read("attachment.read");
            w.reply(&read, json!({"data":"A".repeat(7*1024*1024),"eof":false}));
            let read = w.read("attachment.read");
            w.reply(&read, json!({"data":"","eof":true}));
        }
        marker(&mut w, 9, "append");
        drop(w);
        let mut w = accept_native(&listener);
        hello(&mut w);
        resumed.send(()).unwrap();
        let mut reads = restore_reads(&mut w, 3, 9);
        let old = reads.remove(0);
        assert_eq!(old["params"]["sessionId"], "session");
        for r in reads {
            w.reply(
                &r,
                json!({"branchId":"main","through":9,"goal":view("user")}),
            );
        }
        listed(&mut w);
        w.reply(
            &old,
            json!({"branchId":"main","through":9,"goal":view("active")}),
        );
        listed(&mut w);
        marker(&mut w, 10, "append");
        read(&mut w, 10, view("completed"));
        detached_eof(&mut w);
    });
    let mut b = mock(&home);
    go.send(()).unwrap();
    wait_status(&mut b, 0, "active");
    b.send(
        3,
        "session/load",
        json!({"sessionId":"second","cwd":home.0,"mcpServers":[]}),
    );
    wait.recv_timeout(PATIENCE).unwrap();
    assert!(b.response(3)["error"].is_null());
    for id in ["session", "second"] {
        b.wait_update("restored", &|f| {
            f["params"]["sessionId"] == id && snapshot(f).is_some_and(|g| g["status"] == "paused")
        });
    }
    barrier(&mut b, 4);
    b.updates.clear();
    let from = b.updates.len();
    barrier(&mut b, 5);
    wait_status(&mut b, from, "complete");
    assert!(
        b.updates[from..]
            .iter()
            .filter_map(snapshot)
            .all(|g| g["status"] != "active")
    );
    close(b);
    daemon.join().unwrap();
}

#[test]
fn revision_late_clear_cannot_restore_a_snapshot_invalidated_by_failure() {
    let home = Home::new();
    let cwd = fs::canonicalize(&home.0).unwrap();
    let (resume, ready) = mpsc::sync_channel(0);
    let (sent, wait) = mpsc::sync_channel(0);
    let daemon = home.daemon(move |wire| {
        begin(wire, "active");
        change(wire, "session.goal.clear", 9);
        let control = wire.read("session.goal.get");
        marker(wire, 9, "append");
        read(wire, 9, Value::Null);
        marker(wire, 10, "append");
        reject_read(wire);
        sent.send(()).unwrap();
        listed(wire);
        ready.recv_timeout(PATIENCE).unwrap();
        wire.reply(&control, json!({"branchId":"main","through":9,"goal":null}));
        read(wire, 10, view("active"));
        detached_eof(wire);
    });
    let mut b = mock(&home);
    b.send(
        3,
        "_lody/session/goal",
        json!({"sessionId":"session","action":"clear"}),
    );
    wait.recv_timeout(PATIENCE).unwrap();
    barrier(&mut b, 4);
    resume.send(()).unwrap();
    assert_eq!(b.response(3)["result"].get("goal"), Some(&Value::Null));
    let from = b.updates.len();
    b.send(
        5,
        "session/resume",
        json!({"sessionId":"session","cwd":cwd,"mcpServers":[]}),
    );
    assert!(b.response(5)["error"].is_null());
    assert!(
        !b.updates[from..]
            .iter()
            .filter_map(snapshot)
            .any(Value::is_null),
        "late clear restored an invalidated snapshot"
    );
    wait_status(&mut b, from, "active");
    close(b);
    daemon.join().unwrap();
}

#[test]
fn background_errors_cannot_finish_a_resume_before_submission() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        begin(wire, "user");
        let preread = wire.read("session.goal.get");
        marker(wire, 9, "append");
        let first = wire.read("session.goal.get");
        marker(wire, 10, "append");
        wire.send(json!({
            "jsonrpc":"2.0","id":first["id"],
            "error":{"code":-32000,"message":"Goal read failed"}
        }));
        reject_read(wire);
        wire.reply(
            &preread,
            json!({"branchId":"main","through":10,"goal":view("user")}),
        );
        change(wire, "session.goal.resume", 11);
        read(wire, 11, view("completed"));
        detached_eof(wire);
    });
    let mut b = mock(&home);
    prompt(&mut b, 3, "session", "resume");
    expect_stop(&mut b, 3, "end_turn");
    assert_eq!(latest(&b)["status"], "complete");
    close(b);
    daemon.join().unwrap();
}

#[test]
fn cancel_during_resume_preread_prevents_the_write() {
    let home = Home::new();
    let (tx, rx) = mpsc::sync_channel(0);
    let (go, ready) = mpsc::sync_channel(0);
    let daemon = home.daemon(move |wire| {
        begin(wire, "user");
        let preread = wire.read("session.goal.get");
        tx.send(()).unwrap();
        ready.recv_timeout(PATIENCE).unwrap();
        wire.reply(
            &preread,
            json!({"branchId":"main","through":8,"goal":view("user")}),
        );
        detached_eof(wire);
    });
    let mut b = mock(&home);
    prompt(&mut b, 3, "session", "resume");
    rx.recv_timeout(PATIENCE).unwrap();
    cancel(&mut b, "session");
    prompt(&mut b, 4, "session", "set");
    assert_eq!(b.response(4)["error"]["data"]["code"], "session_busy");
    go.send(()).unwrap();
    let result = response_within(&mut b, 3, PATIENCE);
    assert_eq!(result["result"]["stopReason"], "cancelled", "{result}");
    assert!(
        result["result"]["_meta"]["dim"]["nativeCancellation"].is_null(),
        "{result}"
    );
    close(b);
    daemon.join().unwrap();
}

#[test]
fn interruption_after_consumption_is_an_unknown_outcome() {
    for (code, cancelled) in [
        ("operation_interrupted", true),
        ("operation_interrupted", false),
        ("publication_unknown", true),
        ("publication_unknown", false),
    ] {
        let home = Home::new();
        let (observed, wait) = mpsc::sync_channel(0);
        let (go, ready) = mpsc::sync_channel(0);
        let daemon = home.daemon(move |wire| {
            begin(wire, "clear");
            let set = wire.read("session.goal.set");
            marker(wire, 9, "queue");
            read(wire, 9, view("active"));
            notify(
                wire,
                event(10, "open", "turn", "start", json!({"turn_id":"turn"})),
            );
            notify(
                wire,
                event(
                    11,
                    "used",
                    "input",
                    "consumed",
                    json!({"input_id":"goal-9"}),
                ),
            );
            marker(wire, 12, "append");
            read(wire, 12, view("active"));
            observed.send(()).unwrap();
            ready.recv_timeout(PATIENCE).unwrap();
            wire.send(json!({
                "jsonrpc":"2.0","id":set["id"],
                "error":{"code":-32000,"message":"Interrupted","data":{"appError":code}}
            }));
            detached_eof(wire);
        });
        let mut b = mock(&home);
        prompt(&mut b, 3, "session", "set");
        wait_status(&mut b, 0, "active");
        wait.recv_timeout(PATIENCE).unwrap();
        if cancelled {
            cancel(&mut b, "session");
            cancel(&mut b, "session");
            prompt(&mut b, 4, "session", "set");
            assert_eq!(b.response(4)["error"]["data"]["code"], "session_busy");
        }
        go.send(()).unwrap();
        let result = response_within(&mut b, 3, PATIENCE);
        if cancelled {
            assert_eq!(result["result"]["stopReason"], "cancelled", "{result}");
            assert_eq!(
                result["result"]["_meta"]["dim"]["nativeCancellation"], "unconfirmed",
                "{result}"
            );
        } else {
            assert_eq!(
                result["error"]["data"]["code"], "submission_unknown",
                "{result}"
            );
        }
        close(b);
        daemon.join().unwrap();
    }
}

pub(super) fn waiting_question(home: &Home, model: &Model) -> (Peer, String, Value) {
    let mut a = Peer::spawn(
        home.command()
            .arg("--model-config")
            .arg(home.0.join("model.json"))
            .arg("acp"),
    );
    a.send(
        1,
        "initialize",
        json!({
            "protocolVersion":1,"clientCapabilities":{"elicitation":{"form":{}}}
        }),
    );
    assert!(a.response(1)["error"].is_null());
    let id = open(&mut a, home);
    a.send(
        3,
        "session/prompt",
        json!({
            "sessionId":id,"prompt":[{"type":"text","text":"Ask me"}]
        }),
    );
    let arguments = ask_user_input(&[(false, false)]).to_string();
    let call = json!({"index":0,"id":"choice","type":"function",
        "function":{"name":"ask_user","arguments":arguments}});
    model
        .next("Ask me")
        .send(
            model_frame(json!({"role":"assistant","tool_calls":[call]}), Value::Null)
                + &model_frame(json!({}), json!("tool_calls")),
        )
        .unwrap();
    let question = loop {
        let frame = a.frame();
        if frame["method"] == "elicitation/create" {
            break frame;
        }
        assert_eq!(frame["method"], "session/update", "{frame}");
    };
    (a, id, question)
}

pub(super) fn steer(model: &Model, c: &mut dim_client::Client, id: &str, input: &Value) -> Value {
    let result = native(
        model,
        c,
        "session.input.withdraw",
        id,
        json!({
            "inputId":input,"steer":{"content":[{"type":"text","text":"Steered answer"}]}
        }),
    );
    assert_eq!(result["status"], "deleted", "{result}");
    result["steer"]["inputId"].clone()
}

fn apply_steered_goal(model: &Model, c: &mut dim_client::Client, id: &str) {
    let queue = native(model, c, "session.input.pending", id, json!({}));
    let input = queue["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["mode"] == "queue")
        .unwrap();
    let new = steer(model, c, id, &input["inputId"]);
    model._runtime.block_on(async {
        tokio::time::timeout(PATIENCE, async {
            loop {
                if let dim_client::Message::Notice { method, params } = c.next().await.unwrap()
                    && method == "session.event"
                    && params["event"]["name"] == "applied"
                    && params["event"]["data"]["input_id"] == new
                {
                    return;
                }
            }
        })
        .await
        .expect("steered input applied");
    });
}

fn manual_compaction(
    home: &Home,
    model: &Model,
    peer: &mut Peer,
    id: &str,
) -> (dim_client::Client, oneshot::Sender<String>) {
    for n in 3..6 {
        peer.send(
            n,
            "session/prompt",
            json!({"sessionId":id,
            "prompt":[{"type":"text","text":"Some earlier work. ".repeat(40)}]}),
        );
        answer(model.next("Some earlier work"), "Finished");
        expect_stop(peer, n, "end_turn");
    }
    let mut c = observer(home, model, id);
    model
        ._runtime
        .block_on(c.send(
            "session.context.compact",
            json!({"sessionId":id,"branchId":"main"}),
        ))
        .unwrap();
    (c, model.next("summarize a coding session"))
}

fn goal_during_compaction(stop_first: bool) {
    let home = Home::new();
    let model = Model::new(&home);
    let mut peer = real(&home, true);
    let id = open(&mut peer, &home);
    let (mut c, _summary) = manual_compaction(&home, &model, &mut peer, &id);
    if stop_first {
        native(&model, &mut c, "session.stop", &id, json!({}));
    }
    prompt(&mut peer, 6, &id, "set");
    wait_status(&mut peer, 0, "active");
    if stop_first {
        fail(model.next("Reach Venus"), "failed after compaction");
    } else {
        apply_steered_goal(&model, &mut c, &id);
        native(&model, &mut c, "session.stop", &id, json!({}));
    }
    let reply = response_within(&mut peer, 6, PATIENCE);
    let code = if stop_first {
        "turn_failed"
    } else {
        "goal_outcome_unknown"
    };
    assert_eq!(reply["error"]["data"]["code"], code, "{reply}");
    close(peer);
}

#[test]
fn compaction_stop_after_goal_release_frees_the_prompt_without_a_turn() {
    goal_during_compaction(false);
}

#[test]
fn compaction_stop_before_goal_release_keeps_the_next_turn_outcome() {
    goal_during_compaction(true);
}

#[test]
fn interrupted_steered_goal_releases_the_prompt_after_tool_wait() {
    let home = Home::new();
    let model = Model::new(&home);
    let (mut a, id, _) = waiting_question(&home, &model);
    let mut c = observer(&home, &model, &id);
    let mut b = real(&home, true);
    b.send(
        2,
        "session/load",
        json!({"sessionId":id,"cwd":home.0,"mcpServers":[]}),
    );
    assert!(b.response(2)["error"].is_null());
    prompt(&mut b, 3, &id, "set");
    wait_status(&mut b, 0, "active");
    apply_steered_goal(&model, &mut c, &id);
    native(&model, &mut c, "session.stop", &id, json!({}));
    expect_stop(&mut a, 3, "cancelled");
    let reply = response_within(&mut b, 3, PATIENCE);
    assert_eq!(
        reply["error"]["data"]["code"], "goal_outcome_unknown",
        "{reply}"
    );
    b.send(
        4,
        "session/prompt",
        json!({"sessionId":id,"prompt":[{"type":"text","text":"Next message"}]}),
    );
    answer(model.next("Next message"), "Accepted");
    expect_stop(&mut b, 4, "end_turn");
    close(b);
    close(a);
}

fn race_withdrawal(reply_first: bool) {
    let home = Home::new();
    let model = Model::new(&home);
    let (mut a, id, question) = waiting_question(&home, &model);
    let mut c = observer(&home, &model, &id);
    let proxy = Home::new();
    let listener = listen(&proxy);
    let endpoint = home.0.join("rust/daemon.sock");
    let (withdraw, waiting) = mpsc::sync_channel(0);
    let (release, ready) = mpsc::sync_channel(0);
    let daemon = thread::spawn(move || {
        let mut client = listener.accept().unwrap().0;
        let mut server = UnixStream::connect(endpoint).unwrap();
        let requests = BufReader::new(client.try_clone().unwrap());
        let replies = BufReader::new(server.try_clone().unwrap());
        thread::scope(|scope| {
            scope.spawn(move || {
                let mut first = true;
                for line in requests.lines().map_while(Result::ok) {
                    let frame: Value = serde_json::from_str(&line).unwrap();
                    if first && frame["method"] == "session.input.withdraw" {
                        first = false;
                        withdraw.send(frame["params"]["inputId"].clone()).unwrap();
                        ready.recv_timeout(PATIENCE).unwrap();
                    }
                    if writeln!(server, "{line}").is_err() {
                        break;
                    }
                }
                let _ = server.shutdown(Shutdown::Both);
            });
            let mut held = Vec::new();
            let mut replaced = false;
            let mut answered = false;
            for line in replies.lines().map_while(Result::ok) {
                let frame: Value = serde_json::from_str(&line).unwrap();
                replaced |= frame["params"]["event"]["replacedBy"].is_string();
                answered |= frame["result"]["status"] == "notHeld";
                if (reply_first && replaced && !answered) || (!reply_first && answered && !replaced)
                {
                    held.push(line);
                    continue;
                }
                if writeln!(client, "{line}").is_err() {
                    break;
                }
                for line in held.drain(..) {
                    writeln!(client, "{line}").unwrap();
                }
            }
            assert!(replaced && answered && held.is_empty());
        });
    });
    let mut b = load_via_proxy(&home, &proxy, &id);
    prompt(&mut b, 3, &id, "set");
    wait_status(&mut b, 0, "active");
    cancel(&mut b, &id);
    let old = waiting.recv_timeout(PATIENCE).unwrap();
    steer(&model, &mut c, &id, &old);
    release.send(()).unwrap();
    let response = response_within(&mut b, 3, PATIENCE);
    assert_eq!(response["result"]["stopReason"], "cancelled", "{response}");
    assert_eq!(
        response["result"]["_meta"]["dim"]["nativeCancellation"], "unconfirmed",
        "{response}"
    );
    let pending = native(&model, &mut c, "session.question.pending", &id, json!({}));
    assert_eq!(pending["batches"].as_array().unwrap().len(), 1, "{pending}");
    a.answer(&question, json!({"action":"accept","content":{"q0":"A"}}));
    answer(model.next("Steered answer"), "Answered");
    expect_stop(&mut a, 3, "end_turn");
    close(b);
    daemon.join().unwrap();
    close(a);
}

#[test]
fn steered_goal_replacement_before_not_held_keeps_the_question_open() {
    race_withdrawal(false);
}

#[test]
fn steered_goal_not_held_before_replacement_keeps_the_question_open() {
    race_withdrawal(true);
}

pub(super) fn disconnect_proxy(
    home: &Home,
    proxy: &Home,
    reconnect: bool,
) -> (
    Receiver<UnixStream>,
    mpsc::SyncSender<()>,
    thread::JoinHandle<()>,
) {
    let listener = listen(proxy);
    let endpoint = home.0.join("rust/daemon.sock");
    let (tx, rx) = mpsc::sync_channel(1);
    let (go, ready) = mpsc::sync_channel(0);
    let daemon = thread::spawn(move || {
        let stream = listener.accept().unwrap().0;
        tx.send(stream.try_clone().unwrap()).unwrap();
        bridge(stream, &endpoint);
        if reconnect {
            let stream = listener.accept().unwrap().0;
            ready.recv_timeout(PATIENCE).unwrap();
            bridge(stream, &endpoint);
        }
    });
    (rx, go, daemon)
}

fn cancel_after_steer(reconnect: bool) {
    let home = Home::new();
    let model = Model::new(&home);
    let (mut a, id, question) = waiting_question(&home, &model);
    let mut c = observer(&home, &model, &id);
    let proxy = Home::new();
    let (rx, go, daemon) = disconnect_proxy(&home, &proxy, reconnect);
    let mut b = load_via_proxy(&home, &proxy, &id);
    prompt(&mut b, 3, &id, "set");
    wait_status(&mut b, 0, "active");
    let queue = native(&model, &mut c, "session.input.pending", &id, json!({}));
    let old = &queue["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["mode"] == "queue")
        .unwrap()["inputId"];
    if reconnect {
        native(
            &model,
            &mut c,
            "session.goal.edit",
            &id,
            json!({"objective":"Before disconnect"}),
        );
        b.wait_update("queued goal before disconnect", &|f| {
            snapshot(f).is_some_and(|g| g["objective"] == "Before disconnect")
        });
        rx.recv_timeout(PATIENCE)
            .unwrap()
            .shutdown(Shutdown::Both)
            .unwrap();
    }
    let new = steer(&model, &mut c, &id, old);
    a.answer(&question, json!({"action":"accept","content":{"q0":"A"}}));
    let running = model.next("Steered answer");
    let count = if reconnect { 12 } else { 1 };
    for i in 1..=count {
        native(
            &model,
            &mut c,
            "session.goal.edit",
            &id,
            json!({"objective":format!("Orbit {i}")}),
        );
    }
    if reconnect {
        native(
            &model,
            &mut c,
            "session.submit",
            &id,
            json!({"text":"Later","mode":"queue"}),
        );
        go.send(()).unwrap();
    }
    b.wait_update("goal after consumption", &|f| {
        snapshot(f).is_some_and(|g| g["objective"] == format!("Orbit {count}"))
    });
    let turn = |c: &mut dim_client::Client| {
        native(&model, c, "session.turn.get", &id, json!({"inputId":new}))["turn"].clone()
    };
    let before = turn(&mut c);
    assert_eq!(before["ended"], false, "{before}");
    cancel(&mut b, &id);
    expect_stop(&mut b, 3, "cancelled");
    let after = turn(&mut c);
    assert_eq!(after["turnId"], before["turnId"]);
    assert_eq!(after["ended"], true, "{after}");
    expect_stop(&mut a, 3, "cancelled");
    drop(running);
    close(b);
    daemon.join().unwrap();
    close(a);
}

#[test]
fn steered_goal_consumed_while_connected_stops_its_turn() {
    cancel_after_steer(false);
}

#[test]
fn steered_goal_consumed_outside_replay_stops_its_turn() {
    cancel_after_steer(true);
}

#[test]
fn goal_control_resume_cleared_after_preread_returns_invalid_params() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        begin(wire, "user");
        read(wire, 8, view("user"));
        let resume = wire.read("session.goal.resume");
        wire.send(json!({
            "jsonrpc":"2.0","id":resume["id"],
            "error":{"code":-32000,"message":"No goal on main.","data":{"appError":"no_goal"}}
        }));
        detached_eof(wire);
    });
    let mut b = mock(&home);
    prompt(&mut b, 3, "session", "resume");
    let response = response_within(&mut b, 3, PATIENCE);
    assert_eq!(response["error"]["code"], -32602, "{response}");
    assert_eq!(
        response["error"]["data"]["nativeAppError"], "no_goal",
        "{response}"
    );
    close(b);
    daemon.join().unwrap();
}

fn stop_model_server(model: &Model, mut client: dim_client::Client, server: OwnedChild) {
    let _: Value = model
        ._runtime
        .block_on(client.typed("daemon.shutdown", json!({})))
        .unwrap();
    assert!(server.wait().status.success());
}

#[test]
fn goal_run_turns_survive_a_daemon_restart_and_subsequent_changes() {
    let home = Home::new();
    let model = Model::new(&home);
    let endpoint = home.0.join("rust/daemon.sock");
    let server = model_server(&home, &endpoint);
    let mut host = real(&home, true);
    let id = open(&mut host, &home);
    let mut c = observer(&home, &model, &id);
    assert!(
        c.features()
            .iter()
            .any(|name| name == "session.goal.get.run")
    );
    assert!(
        c.features()
            .iter()
            .any(|name| name == "session.goal.pause.run")
    );
    let mut runs = Vec::new();
    let mut next = None;
    for action in ["pause", "complete", "replace", "clear"] {
        let run = next.take().unwrap_or_else(|| {
            let (method, params) = if action == "complete" {
                ("session.goal.resume", json!({}))
            } else {
                ("session.goal.set", json!({"objective":"Reach Venus"}))
            };
            native(&model, &mut c, method, &id, params)["sequence"].clone()
        });
        answer(model.next("Reach Venus"), "First orbit");
        let continuation = model.next("continuation");
        let turn = native(&model, &mut c, "session.turn.get", &id, json!({}));
        assert_eq!(turn["turn"]["ended"], false);
        runs.push((run, turn["turn"]["turnId"].clone()));
        match action {
            "complete" => {
                finish_goal(continuation);
                answer(model.next("goal_update recorded"), "At Venus");
            }
            "replace" => {
                let changed = native(
                    &model,
                    &mut c,
                    "session.goal.set",
                    &id,
                    json!({"objective":"Reach Venus again"}),
                );
                next = Some(changed["sequence"].clone());
                answer(continuation, "Changed course");
                continue;
            }
            _ => {
                native(
                    &model,
                    &mut c,
                    &format!("session.goal.{action}"),
                    &id,
                    json!({}),
                );
                answer(continuation, "Stopped");
            }
        }
        native(&model, &mut c, "session.idle", &id, json!({}));
    }
    close(host);
    stop_model_server(&model, c, server);
    let _restarted = model_server(&home, &endpoint);
    let mut c = observer(&home, &model, &id);
    let plain = native(&model, &mut c, "session.goal.get", &id, json!({}));
    let legacy: dim_agent_types::GoalRead = serde_json::from_value(plain.clone()).unwrap();
    assert_eq!(
        serde_json::to_vec(&plain).unwrap(),
        serde_json::to_vec(&serde_json::to_value(legacy).unwrap()).unwrap()
    );
    assert!(plain["goal"].is_null());
    for (run, turn_id) in runs {
        let error = model
            ._runtime
            .block_on(c.rpc(
                "session.goal.pause",
                json!({"sessionId":id,"branchId":"main","run":run}),
            ))
            .unwrap_err();
        assert_eq!(dim_client::app_error(&error), Some("goal_run_not_active"));
        let read = native(&model, &mut c, "session.goal.get", &id, json!({"run":run}));
        assert_eq!(
            read["run"],
            json!({"status":"stopped","turnId":turn_id}),
            "{read}"
        );
        assert!(read["goal"].is_null());
    }
}

#[test]
fn recovered_goal_outcome_survives_daemon_restart_after_a_failed_continuation() {
    let home = Home::new();
    let model = Model::new(&home);
    let endpoint = home.0.join("rust/daemon.sock");
    let server = model_server(&home, &endpoint);
    let mut host = real(&home, true);
    let id = open(&mut host, &home);
    let mut c = observer(&home, &model, &id);
    let proxy = Home::new();
    let (rx, go, daemon) = goal_proxy(&home, &proxy, false);
    let mut b = load_via_proxy(&home, &proxy, &id);
    prompt(&mut b, 3, &id, "set");
    answer(model.next("Reach Venus"), "First orbit");
    let continuation = model.next("continuation");
    wait_status(&mut b, 0, "active");
    rx.recv_timeout(PATIENCE)
        .unwrap()
        .0
        .shutdown(Shutdown::Both)
        .unwrap();
    fail(continuation, "Orbit refused");
    wait_status(&mut host, 0, "paused");
    native(&model, &mut c, "session.idle", &id, json!({}));
    native(&model, &mut c, "session.goal.clear", &id, json!({}));
    native(&model, &mut c, "session.idle", &id, json!({}));
    close(host);
    stop_model_server(&model, c, server);
    let _restarted = model_server(&home, &endpoint);
    let mut c = observer(&home, &model, &id);
    let goal = native(&model, &mut c, "session.goal.get", &id, json!({}));
    assert!(goal["goal"].is_null(), "{goal}");
    go.send(()).unwrap();
    let reply = response_within(&mut b, 3, PATIENCE);
    assert_eq!(reply["error"]["data"]["code"], "turn_failed", "{reply}");
    assert!(
        reply["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Orbit refused")
    );
    close(b);
    daemon.join().unwrap();
}

#[test]
fn disarmed_goal_cancel_allows_the_successor_to_finish_after_compaction() {
    let home = Home::new();
    let model = Model::new(&home);
    let mut host = real(&home, true);
    let id = open(&mut host, &home);
    let (mut c, _summary) = manual_compaction(&home, &model, &mut host, &id);
    let proxy = Home::new();
    let listener = listen(&proxy);
    let endpoint = home.0.join("rust/daemon.sock");
    let (held, reading) = mpsc::channel();
    let (start, started) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    let daemon = thread::spawn(move || {
        let mut client = listener.accept().unwrap().0;
        let mut server = UnixStream::connect(endpoint).unwrap();
        let requests = BufReader::new(client.try_clone().unwrap());
        let replies = BufReader::new(server.try_clone().unwrap());
        thread::scope(|scope| {
            scope.spawn(move || {
                for line in requests.lines().map_while(Result::ok) {
                    let frame: Value = serde_json::from_str(&line).unwrap();
                    assert_ne!(frame["method"], "session.stop", "{frame}");
                    if writeln!(server, "{line}").is_err() {
                        break;
                    }
                }
                let _ = server.shutdown(Shutdown::Both);
            });
            let mut pending = Vec::new();
            let mut running = false;
            let mut released = false;
            for line in replies.lines().map_while(Result::ok) {
                if resume.try_recv().is_ok() {
                    released = true;
                    for delayed in pending.drain(..) {
                        writeln!(client, "{delayed}").unwrap();
                    }
                }
                let frame: Value = serde_json::from_str(&line).unwrap();
                let event = &frame["params"]["event"];
                if !released && frame["result"].get("run").is_some() {
                    pending.push(line);
                    held.send(()).unwrap();
                    continue;
                }
                if !released && running && frame["method"] == "session.event" {
                    pending.push(line);
                    continue;
                }
                if writeln!(client, "{line}").is_err() {
                    break;
                }
                if event["type"] == "turn" && event["name"] == "start" {
                    running = true;
                    start.send(()).unwrap();
                }
            }
        });
    });
    let mut peer = load_via_proxy(&home, &proxy, &id);
    prompt(&mut peer, 3, &id, "set");
    reading.recv_timeout(PATIENCE).unwrap();
    apply_steered_goal(&model, &mut c, &id);
    native(&model, &mut c, "session.stop", &id, json!({}));
    native(
        &model,
        &mut c,
        "session.goal.set",
        &id,
        json!({"objective":"Reach Pluto"}),
    );
    started.recv_timeout(PATIENCE).unwrap();
    barrier(&mut peer, 4);
    cancel(&mut peer, &id);
    expect_stop(&mut peer, 3, "cancelled");
    release.send(()).unwrap();
    barrier(&mut peer, 5);
    finish_goal(model.next("Reach Pluto"));
    answer(model.next("goal_update recorded"), "At Pluto");
    native(&model, &mut c, "session.idle", &id, json!({}));
    let result = native(&model, &mut c, "session.goal.get", &id, json!({}));
    assert_eq!(result["goal"]["status"]["kind"], "completed", "{result}");
    barrier(&mut peer, 6);
    close(peer);
    daemon.join().unwrap();
    close(host);
}
