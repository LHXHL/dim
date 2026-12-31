use super::*;
use agent_client_protocol_schema::v1 as acp;
use dim_agent_capabilities::methods::RpcError;
use dim_agent_capabilities::permission::approval::DecideError;
use std::{net::Shutdown, os::fd::OwnedFd};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[path = "acp/history_v1.rs"]
mod history_v1;
#[path = "acp/protocol.rs"]
mod protocol;
#[path = "acp/usage.rs"]
mod usage;

const METHODS: &[&str] = &[
    "session.attach",
    "session.attach.expectedCwd",
    "session.detach",
    "session.submit",
    "session.input_lookup",
    "session.stop",
    "session.list",
];

const UNAVAILABLE_IMAGE: &str = "[Image omitted: the stored file could not be read.]";

fn event(sequence: u64, id: &str, kind: &str, name: &str, data: Value) -> Value {
    json!({"id":id,"sequence":sequence,"create_at":1,"type":kind,"name":name,"data":data})
}

fn detached_eof(wire: &mut Wire) {
    loop {
        let Some(line) = wire.trailing_request() else {
            return;
        };
        let request: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(
            request["method"], "session.detach",
            "EOF can only detach the native connection: {request}"
        );
        wire.reply(&request, json!({}));
    }
}

fn accept_native(listener: &UnixListener) -> Wire {
    let (stream, _) = listener.accept().unwrap();
    stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
    Wire::new(stream)
}

fn title_request_input(request: &Value) -> Option<String> {
    if request["tools"].as_array().map_or(0, Vec::len) != 0 {
        return None;
    }
    let messages = request["messages"].as_array().unwrap();
    assert_eq!(
        messages.len(),
        2,
        "a title request carries only its system text and the input: {request}"
    );
    assert_eq!(messages[0]["role"], "system", "{request}");
    assert_eq!(messages[1]["role"], "user", "{request}");
    Some(
        messages[1]["content"]
            .as_str()
            .expect("the title request's user message is the input text")
            .to_owned(),
    )
}

fn recovery_hello(wire: &mut Wire, instance: &str) {
    let hello = wire.read("hello");
    assert_eq!(hello["params"]["clientName"], "AcpGateway");
    wire.2 = true;
    wire.reply(&hello,json!({"instanceId":instance,"serverVersion":env!("CARGO_PKG_VERSION"),"protocolVersion":3,"daemonProfile":{"kind":"product"},"features":["session.create","session.history","session.history.latestTurn","session.input_lookup","session.methods","session.attach.expectedCwd","session.turn.get.inputId"]}));
}

#[test]
fn acp_session_new_declares_its_creation_origin_when_the_daemon_reports_one() {
    for (declared, expected) in [(true, Some("acp")), (false, None)] {
        let home = Home::new();
        let daemon = home.daemon(move |wire| {
            if declared {
                let mut features = METHODS.to_vec();
                features.push("session.create.origin");
                wire.hello(&features);
            } else {
                wire.hello(METHODS);
            }
            let created = wire.created();
            assert_eq!(
                created["params"].get("origin").and_then(Value::as_str),
                expected,
                "{created}"
            );
            let attach = wire.read("session.attach");
            wire.reply(&attach, json!({}));
            let history = wire.read("session.history");
            wire.reply(
                &history,
                json!({"events":[],"through":8,"nextAfter":8,"done":true}),
            );
            detached_eof(wire);
        });
        let mut peer = Peer::start(&home);
        peer.initialize();
        peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
        let created = peer.response(2);
        assert!(created.get("error").is_none(), "{created}");
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn acp_stdio_reports_the_version_the_cli_prints() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(METHODS);
        detached_eof(wire);
    });
    let printed = home.command().arg("--version").output().unwrap();
    assert!(
        printed.status.success(),
        "{}",
        String::from_utf8_lossy(&printed.stderr)
    );
    let version = String::from_utf8_lossy(&printed.stdout)
        .trim()
        .strip_prefix("dimcode ")
        .expect("--version prints `dimcode` and the build's version")
        .to_owned();
    let mut peer = Peer::start(&home);
    peer.send(
        1,
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{}}),
    );
    let initialized = peer.response(1);
    assert_eq!(
        initialized["result"]["agentInfo"]["version"],
        json!(version),
        "initialize must advertise the build identity --version prints"
    );
    peer.close();
    daemon.join().unwrap();
}

fn command_methods(wire: &mut Wire, names: &[&str]) {
    let methods = wire.read("session.methods");
    wire.reply(&methods, json!({"methods":names.iter().map(|name| json!({"name":name,"mutating":!name.ends_with(".get") && !name.ends_with(".list")})).collect::<Vec<_>>()}));
}

fn command_session(wire: &mut Wire, names: &[&str]) {
    let attach = wire.read("session.attach");
    wire.reply(&attach, json!({}));
    let history = wire.read("session.history");
    wire.reply(
        &history,
        json!({"events":[],"through":8,"nextAfter":8,"done":true}),
    );
    command_methods(wire, names);
}

impl Peer {
    fn command(&mut self, id: i64, session: &str, text: &str) -> String {
        self.updates.clear();
        self.send(
            id,
            "session/prompt",
            json!({"sessionId":session,"prompt":[{"type":"text","text":text}]}),
        );
        let response = self.response(id);
        assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
        self.updates
            .iter()
            .filter(|frame| frame["params"]["update"]["sessionUpdate"] == "agent_message_chunk")
            .map(|frame| {
                frame["params"]["update"]["content"]["text"]
                    .as_str()
                    .unwrap()
            })
            .collect()
    }

    fn commands(&self) -> Vec<String> {
        let update = self
            .updates
            .iter()
            .rev()
            .find(|frame| frame["params"]["update"]["sessionUpdate"] == "available_commands_update")
            .expect("commands are published on establishment and configuration changes");
        let _: acp::SessionNotification = serde_json::from_value(update["params"].clone()).unwrap();
        update["params"]["update"]["availableCommands"]
            .as_array()
            .unwrap()
            .iter()
            .map(|command| command["name"].as_str().unwrap().to_owned())
            .collect()
    }
}

#[test]
fn acp_cancelling_a_command_read_prevents_its_following_mutation() {
    for (command, read_method, methods, result) in [
        (
            "/goal set Cancelled objective",
            "session.goal.get",
            vec![
                "session.goal.get",
                "session.goal.set",
                "session.goal.edit",
                "session.goal.pause",
                "session.goal.resume",
                "session.goal.clear",
            ],
            json!({"branchId":"main","through":8,"goal":null}),
        ),
        (
            "/loop stop target",
            "session.loop.list",
            vec![
                "session.loop.list",
                "session.loop.start",
                "session.loop.stop",
            ],
            json!({"loops":[{"loopId":"target","state":"running","round":1}]}),
        ),
    ] {
        let home = Home::new();
        let (accepted, waiting) = std::sync::mpsc::sync_channel(0);
        let (release, delayed) = std::sync::mpsc::sync_channel(0);
        let daemon = home.daemon(move |wire| {
            wire.hello(&[METHODS, &["session.methods"]].concat());
            wire.created();
            command_session(wire, &methods);
            let read = wire.read(read_method);
            accepted.send(()).unwrap();
            delayed.recv_timeout(PATIENCE).unwrap();
            wire.reply(&read, result.clone());
            let read = wire.read(read_method);
            wire.reply(&read, result);
            detached_eof(wire);
        });
        let mut peer = Peer::start(&home);
        peer.initialize();
        peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
        assert!(peer.response(2).get("error").is_none());
        peer.send(
            3,
            "session/prompt",
            json!({"sessionId":"session","prompt":[{"type":"text","text":command}]}),
        );
        waiting.recv_timeout(PATIENCE).unwrap();
        writeln!(
            peer.input,
            "{}",
            json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"session"}})
        )
        .unwrap();
        peer.input.flush().unwrap();
        peer.send(
            4,
            "session/prompt",
            json!({"sessionId":"session","prompt":[{"type":"text","text":"busy probe"}]}),
        );
        assert_eq!(peer.response(4)["error"]["data"]["code"], "session_busy");
        release.send(()).unwrap();
        assert_eq!(peer.response(3)["result"]["stopReason"], "cancelled");
        let text = peer.command(5, "session", command.split_once(' ').unwrap().0);
        assert!(
            text.contains("No goal") || text.contains("target · running"),
            "{text}"
        );
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn acp_closing_a_session_settles_its_command_before_the_account_reply() {
    for notice in [false, true] {
        let home = Home::new();
        let (accepted, waiting) = std::sync::mpsc::sync_channel(0);
        let (release, delayed) = std::sync::mpsc::sync_channel(0);
        let daemon = home.daemon(move |wire| {
            wire.hello(
                &[
                    METHODS,
                    &[
                        "session.methods",
                        "account.providers",
                        "account.status",
                        "account.usage",
                    ],
                ]
                .concat(),
            );
            let providers = json!([{"providerId":"test","displayName":"Test","loginMethods":[]}]);
            let discovery = wire.read("account.providers");
            wire.reply(&discovery, providers.clone());
            let status = wire.read("account.status");
            wire.reply(&status, json!({"account":{}}));
            wire.created();
            let attach = wire.read("session.attach");
            wire.reply(
                &attach,
                json!({"model":{"providerId":"test","modelId":"model"}}),
            );
            let history = wire.read("session.history");
            wire.reply(
                &history,
                json!({"events":[],"through":8,"nextAfter":8,"done":true}),
            );
            command_methods(wire, &[]);
            let discovery = wire.read("account.providers");
            wire.reply(&discovery, providers);
            let status = wire.read("account.status");
            wire.reply(&status, json!({"account":{}}));
            let usage = wire.read("account.usage");
            accepted.send(()).unwrap();
            let close = wire.read("session.close");
            if notice {
                wire.notice("session.closed", json!({"sessionId":"session"}));
            }
            wire.reply(&close, json!({}));
            delayed.recv_timeout(PATIENCE).unwrap();
            wire.reply(
                &usage,
                json!({"plan":{"name":"late usage must not appear"}}),
            );
            let list = wire.read("session.list");
            wire.reply(&list, json!([]));
            detached_eof(wire);
        });
        let mut peer = Peer::start(&home);
        peer.initialize();
        peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
        assert!(peer.response(2).get("error").is_none());
        peer.updates.clear();
        peer.send(
            3,
            "session/prompt",
            json!({"sessionId":"session","prompt":[{"type":"text","text":"/usage"}]}),
        );
        waiting.recv_timeout(PATIENCE).unwrap();
        peer.send(4, "session/close", json!({"sessionId":"session"}));
        assert_eq!(peer.response(3)["result"]["stopReason"], "cancelled");
        assert!(peer.response(4).get("error").is_none());
        release.send(()).unwrap();
        peer.send(5, "session/list", json!({}));
        assert!(peer.response(5).get("error").is_none());
        assert!(
            !peer
                .updates
                .iter()
                .any(|frame| frame.to_string().contains("late usage"))
        );
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn acp_goal_commands_read_the_owner_and_preserve_paused_shorthand_across_load() {
    const GOAL_METHODS: &[&str] = &[
        "session.goal.get",
        "session.goal.set",
        "session.goal.edit",
        "session.goal.pause",
        "session.goal.resume",
        "session.goal.clear",
    ];
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&[METHODS, &["session.methods"]].concat());
        wire.created();
        command_session(wire, GOAL_METHODS);
        let mut goal = Value::Null;
        for (method, objective, status) in [
            ("session.goal.set", Some("Ship safely"), Some("active")),
            ("session.goal.pause", None, Some("paused")),
            ("session.goal.edit", Some("Ship after review"), Some("paused")),
            ("session.goal.resume", None, Some("active")),
            ("session.goal.edit", Some("Explicit edit"), Some("active")),
            ("session.goal.clear", None, None),
        ] {
            let read = wire.read("session.goal.get");
            assert_eq!(read["params"], json!({"sessionId":"session","branchId":"main"}));
            wire.reply(&read, json!({"branchId":"main","through":8,"goal":goal}));
            let write = wire.read(method);
            assert_eq!(write["params"]["branchId"], "main");
            assert_eq!(write["params"]["sessionId"], "session");
            assert_eq!(write["params"].get("objective"), objective.map(|text| json!(text)).as_ref());
            goal = match status {
                None => Value::Null,
                Some(status) => json!({"objective":objective.map(str::to_owned).unwrap_or_else(|| goal["objective"].as_str().unwrap().to_owned()),"status":{"kind":status,"reason":"user"},"evaluator":false}),
            };
            if status != Some("paused") && !goal.is_null() {
                goal["status"].as_object_mut().unwrap().remove("reason");
            }
            wire.reply(&write, json!({"sequence":8}));
            let read = wire.read("session.goal.get");
            wire.reply(&read, json!({"branchId":"main","through":8,"goal":goal}));
            if method == "session.goal.resume" {
                command_session(wire, GOAL_METHODS);
                let read = wire.read("session.goal.get");
                wire.reply(&read, json!({"branchId":"main","through":8,"goal":goal}));
            }
        }
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(2).get("error").is_none());
    assert_eq!(peer.commands(), ["goal"]);
    assert!(peer.command(3, "session", "/goal set").contains("Usage:"));
    assert!(
        peer.command(4, "session", "/goal Ship safely")
            .contains("active\nShip safely")
    );
    assert!(
        peer.command(5, "session", "/goal pause")
            .contains("paused (user)")
    );
    assert!(
        peer.command(6, "session", "/goal Ship after review")
            .contains("paused (user)\nShip after review")
    );
    assert!(
        peer.command(7, "session", "/goal resume")
            .contains("active\nShip after review")
    );
    peer.send(
        8,
        "session/load",
        json!({"sessionId":"session","cwd":home.0,"mcpServers":[]}),
    );
    assert!(peer.response(8).get("error").is_none());
    assert_eq!(peer.commands(), ["goal"]);
    assert!(
        peer.command(9, "session", "/goal")
            .contains("Ship after review")
    );
    assert!(
        peer.command(10, "session", "/goal edit Explicit edit")
            .contains("Explicit edit")
    );
    assert!(
        peer.command(11, "session", "/goal clear")
            .contains("No goal on main")
    );
    assert!(peer.command(12, "session", "/loop").contains("unavailable"));
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_goal_resume_without_a_goal_shows_no_goal() {
    const GOAL_METHODS: &[&str] = &[
        "session.goal.get",
        "session.goal.set",
        "session.goal.edit",
        "session.goal.pause",
        "session.goal.resume",
        "session.goal.clear",
    ];
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&[METHODS, &["session.methods"]].concat());
        wire.created();
        command_session(wire, GOAL_METHODS);
        let read = wire.read("session.goal.get");
        wire.reply(&read, json!({"branchId":"main","through":8,"goal":null}));
        let write = wire.read("session.goal.resume");
        wire.send(json!({
            "jsonrpc":"2.0","id":write["id"],
            "error":{"code":-32000,"message":"No goal on main.","data":{"appError":"no_goal"}}
        }));
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(2).get("error").is_none());
    let reply = peer.command(3, "session", "/goal resume");
    assert!(reply.contains("No goal on main."), "{reply}");
    assert!(!reply.contains("Command failed:"), "{reply}");
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_usage_commands_follow_the_selected_account_without_losing_units_or_zero() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&[METHODS, &["session.methods", "account.providers", "account.status", "account.usage"]].concat());
        let providers = json!([
            {"providerId":"first","displayName":"First","loginMethods":[]},
            {"providerId":"second","displayName":"Second","loginMethods":[]}
        ]);
        let discovery = wire.read("account.providers");
        wire.reply(&discovery, providers.clone());
        for _ in 0..2 {
            let status = wire.read("account.status");
            wire.reply(&status, json!({"account":{}}));
        }
        wire.created();
        let attach = wire.read("session.attach");
        wire.reply(&attach, json!({"model":{"providerId":"first","modelId":"model"}}));
        let history = wire.read("session.history");
        wire.reply(&history, json!({"events":[],"through":8,"nextAfter":8,"done":true}));
        command_methods(wire, &[]);
        let discovery = wire.read("account.providers");
        wire.reply(&discovery, providers);
        for (index, (provider, next, report)) in [
            ("first", "second", json!({
                "plan":{"name":"Pro","status":"active"},
                "credits":{"usedUnits":37,"totalUnits":100,"remainingUnits":63,"resetsAt":"2026-12-01T00:00:00Z"},
                "windows":[{"durationHours":5,"tokenUsed":0,"tokenCap":500,"expiresAt":"2026-11-16T02:00:00Z"},{"durationHours":168,"tokenUsed":200,"tokenCap":900,"expiresAt":"2026-11-20T00:00:00Z"}],
                "features":[{"key":"search","used":0,"allowance":10,"remaining":10,"unit":"requests"}],
                "subscriptionId":1234567
            })),
            ("second", "first", json!({"credits":{"usedUnits":0,"totalUnits":0,"remainingUnits":0,"unlimited":true},"features":[{"key":"images","used":3,"allowance":0,"unlimited":true,"unit":"images"}]})),
            ("first", "first", json!({"plan":{"status":"expired"},"credits":{"remainingUnits":0},"features":[{"key":"audio","used":7,"unit":"minutes","periodEnd":"2026-12-01T00:00:00Z"}]})),
            ("first", "second", json!({})),
        ].into_iter().enumerate() {
            let status = wire.read("account.status");
            assert_eq!(status["params"]["providerId"], provider);
            wire.reply(&status, json!({"account":{}}));
            let usage = wire.read("account.usage");
            assert_eq!(usage["params"], json!({"providerId":provider}));
            wire.notice("session.event", json!({"sessionId":"session","branchId":"main","event":event(9+index as u64,"configured","context","configured",json!({"provider_id":next,"model_id":"model"}))}));
            wire.reply(&usage, report);
        }
        let status = wire.read("account.status");
        assert_eq!(status["params"]["providerId"], "second");
        wire.notice("session.event", json!({"sessionId":"session","branchId":"main","event":event(13,"configured","context","configured",json!({"provider_id":"api-key","model_id":"model"}))}));
        wire.reply(&status, json!({}));
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(2).get("error").is_none());
    assert_eq!(peer.commands(), ["usage"]);
    assert!(
        peer.command(3, "session", "/usage other")
            .contains("Usage: /usage")
    );
    let report = peer.command(4, "session", "/usage");
    for expected in [
        "first",
        "Pro · active",
        "63 credits remaining",
        "37/100 credits used",
        "5 hour window: 0/500 tokens used",
        "168 hour window: 200/900 tokens used",
        "2026-11-16T02:00:00Z",
        "2026-11-20T00:00:00Z",
        "0/10 requests used",
    ] {
        assert!(report.contains(expected), "missing {expected}: {report}");
    }
    assert!(!report.contains("1234567"));
    let report = peer.command(5, "session", "/usage");
    assert!(
        report.contains("second")
            && report.contains("unlimited")
            && report.contains("3 images used"),
        "{report}"
    );
    assert!(!report.contains("0/0") && !report.contains("0 credits remaining"));
    let report = peer.command(6, "session", "/usage");
    assert!(
        report.contains("expired")
            && report.contains("0 credits remaining")
            && report.contains("7 minutes used"),
        "{report}"
    );
    assert!(
        peer.command(7, "session", "/usage")
            .contains("unavailable for first")
    );
    assert!(
        peer.command(8, "session", "/usage")
            .contains("Sign in to second")
    );
    assert!(peer.commands().is_empty());
    assert!(peer.command(9, "session", "/usage").contains("unavailable"));
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_loop_commands_keep_native_ids_and_require_an_unambiguous_branch_target() {
    let home = Home::new();
    let (accepted, waiting) = std::sync::mpsc::sync_channel(0);
    let (release, delayed) = std::sync::mpsc::sync_channel(0);
    let daemon = home.daemon(move |wire| {
        wire.hello(&[METHODS, &["session.methods"]].concat());
        wire.created();
        command_session(
            wire,
            &[
                "session.loop.start",
                "session.loop.list",
                "session.loop.stop",
            ],
        );
        let list = wire.read("session.loop.list");
        wire.reply(&list, json!({"loops":[]}));
        let mut records = Vec::new();
        for (id, prompt, interval) in [
            ("self-paced", "检查 deployment", None),
            ("fixed", "check again", Some(300)),
        ] {
            let start = wire.read("session.loop.start");
            assert_eq!(start["params"]["branchId"], "main");
            assert_eq!(start["params"]["prompt"], prompt);
            assert_eq!(
                start["params"].get("everySeconds"),
                interval.map(|value| json!(value)).as_ref()
            );
            let record = json!({"loopId":id,"branchId":"main","state":"running","round":1,"nextAt":null,"lastRoundAt":null,"expiresAt":"2026-11-18T00:00:00Z","stoppedReason":null,"settledAt":null});
            records.push(record.clone());
            if id == "fixed" {
                accepted.send(()).unwrap();
                delayed.recv_timeout(PATIENCE).unwrap();
            }
            wire.reply(&start, json!({"loop":record}));
        }
        for _ in 0..3 {
            let list = wire.read("session.loop.list");
            assert_eq!(
                list["params"],
                json!({"sessionId":"session","branchId":"main"})
            );
            wire.reply(&list, json!({"loops":records}));
        }
        let list = wire.read("session.loop.list");
        wire.reply(&list, json!({"loops":records}));
        let stop = wire.read("session.loop.stop");
        assert_eq!(
            stop["params"],
            json!({"sessionId":"session","loopId":"fixed"})
        );
        wire.reply(&stop, json!({"loop":records[1],"settled":false}));
        records[1]["state"] = json!("stopped");
        let list = wire.read("session.loop.list");
        wire.reply(&list, json!({"loops":records}));
        let stop = wire.read("session.loop.stop");
        assert_eq!(stop["params"]["loopId"], "self-paced");
        records[0]["state"] = json!("stopped");
        wire.reply(&stop, json!({"loop":records[0]}));
        let list = wire.read("session.loop.list");
        wire.reply(&list, json!({"loops":records}));
        let list = wire.read("session.loop.list");
        wire.reply(&list, json!({"loops":records}));
        let stop = wire.read("session.loop.stop");
        assert_eq!(stop["params"]["loopId"], "fixed");
        wire.reply(&stop, json!({"loop":records[1],"settled":false}));
        let start = wire.read("session.loop.start");
        let mut expiring = json!({"loopId":"expiring","branchId":"main","state":"running","round":1,"nextAt":null});
        wire.reply(&start, json!({"loop":expiring}));
        let list = wire.read("session.loop.list");
        records.push(expiring.clone());
        wire.reply(&list, json!({"loops":records}));
        let stop = wire.read("session.loop.stop");
        assert_eq!(stop["params"]["loopId"], "expiring");
        expiring["state"] = json!("expired");
        wire.reply(&stop, json!({"loop":expiring,"settled":false}));
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(2).get("error").is_none());
    assert_eq!(peer.commands(), ["loop"]);
    let empty = peer.command(30, "session", "/loop stop");
    assert!(
        peer.command(3, "session", "/loop 检查 deployment")
            .contains("self-paced started")
    );
    peer.send(
        4,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"/loop 5m check again"}]}),
    );
    waiting.recv_timeout(PATIENCE).unwrap();
    writeln!(
        peer.input,
        "{}",
        json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"session"}})
    )
    .unwrap();
    peer.input.flush().unwrap();
    peer.send(
        24,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"/loop"}]}),
    );
    assert_eq!(peer.response(24)["error"]["data"]["code"], "session_busy");
    release.send(()).unwrap();
    assert_eq!(peer.response(4)["result"]["stopReason"], "cancelled");
    assert!(
        peer.updates
            .iter()
            .any(|frame| frame["params"]["update"]["content"]["text"]
                .as_str()
                .is_some_and(
                    |text| text.contains("fixed started") && text.contains("every 300 seconds")
                )),
        "cancellation drains the accepted command without pretending the loop was undone"
    );
    let ambiguous = peer.command(5, "session", "/loop stop");
    assert!(ambiguous.contains("choose /loop stop ID"));
    assert!(ambiguous.contains("self-paced") && ambiguous.contains("fixed"));
    assert!(
        peer.command(6, "session", "/loop stop other-branch-id")
            .contains("not on main")
    );
    assert!(peer.command(7, "session", "/loop").contains("round 1"));
    assert!(
        peer.command(8, "session", "/loop stop fixed")
            .contains("still settling")
    );
    assert!(
        peer.command(9, "session", "/loop stop")
            .contains("self-paced stopped")
    );
    let no_live = peer.command(10, "session", "/loop stop");
    assert!(
        peer.command(11, "session", "/loop stop two ids")
            .contains("Usage:")
    );
    let stopped = peer.command(12, "session", "/loop stop fixed");
    assert!(
        peer.command(13, "session", "/loop expire soon")
            .contains("expiring started")
    );
    let expired = peer.command(14, "session", "/loop stop expiring");
    peer.close();
    daemon.join().unwrap();
    assert!(
        empty.contains("No live loop")
            && !empty.contains("choose")
            && no_live.contains("No live loop")
            && !no_live.contains("choose")
            && stopped.contains("fixed stopped")
            && !stopped.contains("still settling")
            && expired.contains("expiring expired")
            && !expired.contains("still settling"),
        "empty: {empty}\nno live: {no_live}\nstopped: {stopped}\nexpired after listing: {expired}"
    );
}

#[test]
fn acp_loop_list_shows_the_prompt_on_one_line() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&[METHODS, &["session.methods"]].concat());
        wire.created();
        let methods = [
            "session.loop.start",
            "session.loop.list",
            "session.loop.stop",
        ];
        let mut listed = 0;
        loop {
            let request = wire.frame();
            match request["method"].as_str() {
                Some("session.attach") => wire.reply(&request, json!({})),
                Some("session.history") => wire.reply(
                    &request,
                    json!({"events":[],"through":8,"nextAfter":8,"done":true}),
                ),
                Some("session.methods") => wire.reply(
                    &request,
                    json!({"methods":methods
                        .iter()
                        .map(|name| json!({"name":name,"mutating":!name.ends_with(".list")}))
                        .collect::<Vec<_>>()}),
                ),
                Some("session.turn.get") => wire.reply(
                    &request,
                    json!({"branchId":"main","through":8,"turn":null,"output":null}),
                ),
                Some("session.loop.list") => {
                    listed += 1;
                    let loops = if listed == 1 {
                        json!([
                            {"loopId":"paced","state":"running","round":2,"nextAt":"2026-11-13T09:41:00.000Z","prompt":"check\nthe deploy"},
                            {"loopId":"long","state":"waiting","round":1,"prompt":"z".repeat(150)},
                            {"loopId":"old","state":"stopped","round":4}
                        ])
                    } else {
                        json!([{"loopId":"old","state":"waiting","round":1}])
                    };
                    wire.reply(&request, json!({"loops": loops}));
                    if listed == 2 {
                        break;
                    }
                }
                other => panic!("unexpected request {other:?}"),
            }
        }
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(2).get("error").is_none());
    assert_eq!(peer.commands(), ["loop"]);

    let line = |shown: &str, id: &str| {
        shown
            .lines()
            .find(|line| line.contains(id))
            .unwrap_or_else(|| panic!("{id} is listed: {shown}"))
            .to_owned()
    };
    let shown = peer.command(3, "session", "/loop");
    assert_eq!(
        line(&shown, "paced"),
        "paced · running · round 2 · next 2026-11-13T09:41:00.000Z · check the deploy"
    );
    assert_eq!(
        line(&shown, "long"),
        format!("long · waiting · round 1 · {}", "z".repeat(120))
    );
    assert_eq!(line(&shown, "old"), "old · stopped · round 4");

    let shown = peer.command(4, "session", "/loop");
    assert_eq!(line(&shown, "old"), "old · waiting · round 1");
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_compact_commands_report_each_native_outcome_once_and_cancel_without_submission() {
    for outcome in ["completed", "skipped", "failed", "cancelled"] {
        let home = Home::new();
        let daemon = home.daemon(move |wire| {
            wire.hello(&[METHODS, &["session.methods"]].concat());
            wire.created();
            command_session(wire, &["session.context.compact"]);
            let compact = wire.read("session.context.compact");
            let expected = if outcome == "cancelled" {
                json!({"sessionId":"session","branchId":"main","focus":"API contracts"})
            } else {
                json!({"sessionId":"session","branchId":"main"})
            };
            assert_eq!(compact["params"], expected);
            wire.notice("session.event", json!({"sessionId":"session","branchId":"main","event":event(9,"start","context","compaction-start",json!({"through":8,"trigger":"manual","strategy":"summary"}))}));
            if outcome == "cancelled" {
                let stop = wire.read("session.stop");
                assert_eq!(stop["params"], json!({"sessionId":"session","branchId":"main"}));
                wire.reply(&stop, json!({}));
            }
            let mut terminal = match outcome {
                "completed" => event(10,"finished","display","compaction",json!({"start":9,"strategy":"summary"})),
                "skipped" => event(10,"finished","context","compaction",json!({"through":8,"start":9,"status":"skipped","reason":"insufficient history","diagnostics":{"reason":"manual","trigger":"manual","estimatedInputTokens":0.0,"entriesReplaced":0,"modelCallCount":0,"durationMs":0,"strategy":{"kind":"summary"}}})),
                "failed" => event(10,"finished","context","compaction",json!({"through":8,"start":9,"status":"failed","error":"summary unavailable"})),
                _ => event(10,"finished","context","compaction",json!({"through":8,"start":9,"status":"cancelled","reason":"Stopped by user"})),
            };
            if outcome == "completed" {
                terminal["missingSections"] = json!(["Next Step"]);
            }
            for _ in 0..2 {
                wire.notice("session.event", json!({"sessionId":"session","branchId":"main","event":terminal}));
            }
            if matches!(outcome, "completed" | "skipped") {
                wire.reply(&compact, json!({"status":outcome,"reason":"insufficient history","sequence":10}));
            } else {
                wire.send(json!({"jsonrpc":"2.0","id":compact["id"],"error":{"code":-32000,"message":"Native outcome","data":{"appError":format!("compaction_{outcome}")}}}));
            }
            let submit = wire.read("session.submit");
            assert_eq!(submit["params"]["sessionId"], "session");
            assert_eq!(submit["params"]["user"]["content"][0]["text"], "继续工作");
            wire.reply(&submit, json!({"event":event(11,"next","input","message",json!({"submission_id":submit["params"]["submissionId"],"user":submit["params"]["user"],"mode":"queue"}))}));
            wire.notice("session.event", json!({"sessionId":"session","branchId":"main","event":event(12,"deleted","input","deleted",json!({"input_id":"next"}))}));
            detached_eof(wire);
        });
        let mut peer = Peer::start(&home);
        peer.initialize();
        peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
        assert!(peer.response(2).get("error").is_none());
        assert_eq!(peer.commands(), ["compact"]);
        assert!(
            peer.command(3, "session", &format!("/compact {}", "界".repeat(683)))
                .contains("2048")
        );
        peer.updates.clear();
        peer.send(
            4,
            "session/prompt",
            json!({"sessionId":"session","prompt":[{"type":"text",
                "text":if outcome=="cancelled" {"/compact API contracts"} else {"/compact"}
            }]}),
        );
        if outcome == "cancelled" {
            let started = peer.frame();
            assert_eq!(
                started["params"]["update"]["status"], "in_progress",
                "{started}"
            );
            peer.updates.push(started);
            writeln!(
                peer.input,
                "{}",
                json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"session"}})
            )
            .unwrap();
            peer.input.flush().unwrap();
        }
        let response = peer.response(4);
        assert_eq!(
            response["result"]["stopReason"],
            if outcome == "cancelled" {
                "cancelled"
            } else {
                "end_turn"
            },
            "{response}"
        );
        let terminal: Vec<_> = peer
            .updates
            .iter()
            .map(|frame| &frame["params"]["update"])
            .filter(|update| matches!(update["status"].as_str(), Some("completed" | "failed")))
            .collect();
        assert_eq!(
            terminal.len(),
            1,
            "one terminal activity: {:?}",
            peer.updates
        );
        assert_eq!(terminal[0]["toolCallId"], r#"["compaction",9]"#);
        if outcome == "completed" {
            assert!(
                terminal[0]
                    .to_string()
                    .contains("Missing sections: Next Step")
            );
        }
        if outcome == "skipped" {
            assert!(terminal[0].to_string().contains("insufficient history"));
        }
        assert!(
            !peer
                .updates
                .iter()
                .any(|frame| frame["params"]["update"]["sessionUpdate"] == "agent_message_chunk")
        );
        peer.send(
            5,
            "session/prompt",
            json!({"sessionId":"session","prompt":[{"type":"text","text":"继续工作"}]}),
        );
        assert_eq!(peer.response(5)["result"]["stopReason"], "cancelled");
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn acp_stdio_names_the_message_of_a_failed_command_after_its_operation() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(&[METHODS, &["session.methods"]].concat());
        wire.created();
        command_session(
            wire,
            &[
                "session.goal.get",
                "session.goal.set",
                "session.goal.edit",
                "session.goal.pause",
                "session.goal.resume",
                "session.goal.clear",
            ],
        );
        for message in ["Goal storage is unavailable", "Goal storage is full"] {
            let read = wire.read("session.goal.get");
            wire.send(
                json!({"jsonrpc":"2.0","id":read["id"],"error":{"code":-32000,
                "message":message,"data":{"appError":"storage_failed"}}}),
            );
        }
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(2).get("error").is_none());
    let mut ids = Vec::new();
    for (request, message) in [
        (3, "Command failed: Goal storage is unavailable"),
        (4, "Command failed: Goal storage is full"),
    ] {
        peer.updates.clear();
        peer.send(
            request,
            "session/prompt",
            json!({"sessionId":"session","prompt":[{"type":"text","text":"/goal"}]}),
        );
        assert_eq!(
            peer.response(request)["result"]["stopReason"],
            "end_turn",
            "{updates:?}",
            updates = peer.updates
        );
        let chunk = peer
            .updates
            .iter()
            .map(|frame| frame["params"]["update"].clone())
            .find(|update| update["sessionUpdate"] == "agent_message_chunk")
            .expect("a failed command states why");
        assert_eq!(chunk["content"]["text"], message);
        let id = chunk["messageId"]
            .as_str()
            .unwrap_or_else(|| panic!("the failure names its message: {chunk}"));
        let parts: Vec<&str> = serde_json::from_str(id).unwrap();
        assert_eq!(&parts[..2], ["gateway", "command"]);
        assert!(uuid::Uuid::parse_str(parts[2]).is_ok(), "{id}");
        ids.push(id.to_owned());
    }
    assert_ne!(ids[0], ids[1], "one failure message per command");
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_distinguishes_rejected_and_uncertain_submissions_on_a_live_connection() {
    let cases = [
        Some("invalid_params"),
        Some("session_invalid_input"),
        Some("session_closed"),
        Some("session_build_failed"),
        Some("service_reloading"),
        Some("unknown_method"),
        Some("submission_unknown"),
        None,
        Some("storage_failed"),
    ];
    let home = Home::new();
    let (submitted, received) = std::sync::mpsc::channel();
    let daemon = home.daemon(move |wire| {
        wire.hello(METHODS);
        wire.created();
        let attach = wire.read("session.attach"); wire.reply(&attach, json!({}));
        let history = wire.read("session.history"); wire.reply(&history, json!({"events":[],"through":8,"nextAfter":8,"done":true}));
        for (index, app) in cases.into_iter().enumerate() {
            let submit = wire.read("session.submit");
            submitted.send(submit["params"]["submissionId"].clone()).unwrap();
            if index >= 6 {
                wire.notice("session.event", json!({"sessionId":"session","branchId":"main","event":event(9+index as u64,&format!("accepted-{index}"),"input","message",json!({"submission_id":submit["params"]["submissionId"],"user":submit["params"]["user"],"mode":"queue"}))}));
            }
            wire.send(json!({"jsonrpc":"2.0","id":submit["id"],"error":{"code":if app.is_some(){-32000}else{-32603},"message":"Submission failed","data":app.map(|app|json!({"appError":app}))}}));
        }
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(2).get("error").is_none());
    for (index, app) in cases.into_iter().enumerate() {
        let request = index as i64 + 3;
        peer.send(request, "session/prompt", json!({"sessionId":"session","prompt":[{"type":"text","text":format!("Prompt {index}")}]}));
        let response = peer.response(request);
        let submission = received.recv_timeout(PATIENCE).unwrap();
        let data = &response["error"]["data"];
        if index < 6 {
            assert_eq!(data["code"], "native_error", "{response}");
            assert_eq!(data["nativeAppError"], app.unwrap());
        } else {
            assert_eq!(data["code"], "submission_unknown", "{response}");
            assert_eq!(data["sessionId"], "session");
            assert_eq!(data["submissionId"], submission);
            assert!(
                response["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("before sending again")
            );
        }
    }
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_rejects_an_oversized_native_frame_without_interrupting_pending_calls() {
    let home = Home::new();
    let (pending, pending_read) = std::sync::mpsc::sync_channel(0);
    let (release, released) = std::sync::mpsc::sync_channel(0);
    let daemon = home.daemon(move |wire| {
        wire.hello(METHODS);
        wire.created();
        let attach = wire.read("session.attach"); wire.reply(&attach, json!({}));
        let history = wire.read("session.history"); wire.reply(&history, json!({"events":[],"through":8,"nextAfter":8,"done":true}));
        let list = wire.read("session.list");
        pending.send(()).unwrap();
        released.recv_timeout(PATIENCE).unwrap();
        wire.reply(&list, json!([]));
        let submit = wire.read("session.submit");
        assert_eq!(submit["params"]["user"]["content"][0]["text"], "Small prompt");
        wire.send(json!({"jsonrpc":"2.0","id":submit["id"],"error":{"code":-32602,"message":"Rejected","data":{"appError":"invalid_params"}}}));
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(2).get("error").is_none());
    peer.send(3, "session/list", json!({}));
    pending_read.recv_timeout(PATIENCE).unwrap();
    let mut frame = json!({"jsonrpc":"2.0","id":4,"method":"session/prompt","params":{"sessionId":"session","prompt":[{"type":"text","text":""}]}});
    let overhead = serde_json::to_vec(&frame).unwrap().len();
    frame["params"]["prompt"][0]["text"] = json!("x".repeat(16 * 1024 * 1024 - overhead - 1));
    writeln!(peer.input, "{frame}").unwrap();
    peer.input.flush().unwrap();
    let rejected = peer.response(4);
    assert_eq!(rejected["error"]["code"], -32602, "{rejected}");
    assert_eq!(rejected["error"]["data"]["code"], "request_too_large");
    release.send(()).unwrap();
    assert_eq!(peer.response(3)["result"]["sessions"], json!([]));
    peer.send(
        5,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"Small prompt"}]}),
    );
    assert_eq!(
        peer.response(5)["error"]["data"]["nativeAppError"],
        "invalid_params"
    );
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_context_usage_deserializes_as_protocol_integers() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        let mut methods = METHODS.to_vec();
        methods.push("session.methods");
        wire.hello(&methods);
        wire.created();
        let attach = wire.read("session.attach");
        wire.reply(&attach, json!({}));
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        let methods = wire.read("session.methods");
        wire.reply(
            &methods,
            json!({"methods":[{"name":"session.context.usage","mutating":false}]}),
        );
        let usage = wire.read("session.context.usage");
        wire.reply(
            &usage,
            json!({"estimatedInputTokens":53000.125,"contextWindow":128000.9}),
        );
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(2).get("error").is_none());
    let update = loop {
        if let Some(index) = peer
            .updates
            .iter()
            .position(|frame| frame["params"]["update"]["sessionUpdate"] == "usage_update")
        {
            break peer.updates.remove(index);
        }
        let frame = peer.frame();
        peer.updates.push(frame);
    };
    let notification: acp::SessionNotification =
        serde_json::from_value(update["params"].clone()).unwrap();
    let acp::SessionUpdate::UsageUpdate(usage) = notification.update else {
        panic!("Expected a usage update")
    };
    assert_eq!((usage.used, usage.size), (53001, 128000));
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_recovers_accepted_input_without_resubmitting_and_resets_subagent_observation() {
    for (restarted, limited) in [(false, false), (true, false), (false, true)] {
        let home = Home::new();
        let cwd = fs::canonicalize(&home.0).unwrap();
        let endpoint = home.0.join("rust/daemon.sock");
        let listener = UnixListener::bind(&endpoint).unwrap();
        fs::set_permissions(&endpoint, fs::Permissions::from_mode(0o600)).unwrap();
        let daemon = thread::spawn(move || {
            let mut wire = accept_native(&listener);
            recovery_hello(&mut wire, "first");
            wire.created();
            let attach = wire.read("session.attach");
            wire.reply(&attach, json!({}));
            let history = wire.read("session.history");
            wire.reply(
                &history,
                json!({"events":[],"through":7,"nextAfter":7,"done":true}),
            );
            let submit = wire.read("session.submit");
            let delegation = event(
                8,
                "delegation",
                "collaboration",
                "request",
                json!({"turn_id":"previous","request_id":"previous","call_id":"member","target":{"kind":"member","agent_id":"agent","session_id":"member"},"prompt":"Work"}),
            );
            wire.notice(
                "session.event",
                json!({"sessionId":"session","branchId":"main","event":delegation}),
            );
            let input = event(
                9,
                "accepted-input",
                "input",
                "message",
                json!({"submission_id":submit["params"]["submissionId"],"user":submit["params"]["user"],"mode":"queue"}),
            );
            drop(wire);
            let mut wire = accept_native(&listener);
            recovery_hello(&mut wire, if restarted { "second" } else { "first" });
            let lookup = wire.read("session.input_lookup");
            assert_eq!(
                lookup["params"]["submissionId"],
                submit["params"]["submissionId"]
            );
            wire.reply(&lookup, json!({"status":"accepted","event":input}));
            let attach = wire.read("session.attach");
            assert_eq!(attach["params"]["expectedCwd"], json!(cwd));
            wire.reply(&attach, json!({}));
            let history = wire.read("session.history");
            let facts = [
                delegation,
                input,
                event(10, "start", "turn", "start", json!({"turn_id":"owned"})),
                event(
                    11,
                    "consumed",
                    "input",
                    "consumed",
                    json!({"input_id":"accepted-input"}),
                ),
                event(
                    12,
                    "answer",
                    "step",
                    "text",
                    json!({"turn_id":"owned","request_id":"model","delta":"Recovered once"}),
                ),
                event(
                    13,
                    "end",
                    "turn",
                    "end",
                    json!({"turn_id":"owned","status":if restarted {"cancelled"} else {"completed"},"reason":if restarted {"server_restarted"} else {"end_turn"}}),
                ),
            ];
            let pending = json!({"eventId":"delegation","sequence":8,"startedAt":1,"request":facts[0]["data"],"delivery":null});
            assert_eq!(history["params"]["latestTurn"], true);
            assert_eq!(history["params"]["limit"], 64);
            assert!(history["params"].get("after").is_none());
            wire.reply(
                &history,
                json!({"events":[facts[4]],"through":13,"nextBefore":12,"nextAfter":12,"done":true}),
            );
            let methods = wire.read("session.methods");
            wire.reply(
                &methods,
                json!({"methods":[{"name":"session.collaboration.pending","mutating":false}]}),
            );
            let read = wire.read("session.collaboration.pending");
            wire.reply(
                &read,
                json!({"branchId":"main","through":13,"requests":[pending],"next":null}),
            );
            let current = wire.read("session.turn.get");
            assert!(current["params"].get("inputId").is_none());
            wire.reply(
                &current,
                json!({"branchId":"main","through":13,"turn":null,"output":null}),
            );
            let turn = wire.read("session.turn.get");
            assert_eq!(turn["params"]["inputId"], "accepted-input");
            let mut boundary = json!({"turnId":"owned","sequence":13,"ended":true,"outcome":{"status":if restarted {"cancelled"} else {"completed"},"reason":if restarted {"server_restarted"} else {"end_turn"}}});
            if limited {
                boundary["outcome"] = json!({"status":"completed","reason":"output_limit"});
            }
            wire.reply(
                &turn,
                json!({"branchId":"main","through":13,"turn":boundary,"output":null}),
            );
            detached_eof(&mut wire);
        });
        let mut peer = Peer::start(&home);
        peer.send(1,"initialize",json!({"protocolVersion":1,"clientCapabilities":{"_meta":{"lody":{"subagentEvents":{"version":1}}}}}));
        peer.response(1);
        peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
        peer.response(2);
        peer.send(
            3,
            "session/prompt",
            json!({"sessionId":"session","prompt":[{"type":"text","text":"Once"}]}),
        );
        let completed = peer.response(3);
        assert_eq!(
            completed["result"]["stopReason"],
            if restarted {
                "cancelled"
            } else if limited {
                "max_tokens"
            } else {
                "end_turn"
            },
            "{completed}"
        );
        let text: String = peer
            .updates
            .iter()
            .filter(|frame| frame["params"]["update"]["sessionUpdate"] == "agent_message_chunk")
            .map(|frame| {
                frame["params"]["update"]["content"]["text"]
                    .as_str()
                    .unwrap()
            })
            .collect();
        assert_eq!(text, "Recovered once");
        let snapshots: Vec<_> = peer
            .updates
            .iter()
            .filter(|frame| frame["method"] == "_lody/subagents/event")
            .collect();
        assert_eq!(snapshots.len(), 3, "{snapshots:?}");
        assert_eq!(snapshots[1]["params"]["snapshot"]["state"], "unknown");
        assert_eq!(snapshots[1]["params"]["snapshot"]["outputIncomplete"], true);
        assert_ne!(
            snapshots[0]["params"]["runId"],
            snapshots[2]["params"]["runId"]
        );
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn acp_stdio_does_not_repeat_creation_when_the_native_reply_is_lost() {
    let home = Home::new();
    let cwd = fs::canonicalize(&home.0).unwrap();
    let endpoint = home.0.join("rust/daemon.sock");
    let listener = UnixListener::bind(&endpoint).unwrap();
    fs::set_permissions(&endpoint, fs::Permissions::from_mode(0o600)).unwrap();
    let (restored, ready) = std::sync::mpsc::sync_channel(0);
    let daemon = thread::spawn(move || {
        let mut wire = accept_native(&listener);
        recovery_hello(&mut wire, "first");
        wire.read("session.create");
        drop(wire);
        let mut wire = accept_native(&listener);
        recovery_hello(&mut wire, "first");
        restored.send(()).unwrap();
        let list = wire.read("session.list");
        wire.reply(
            &list,
            json!([{"sessionId":"created-without-reply","cwd":cwd}]),
        );
        detached_eof(&mut wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert_eq!(
        peer.response(2)["error"]["data"]["code"],
        "daemon_unavailable"
    );
    ready.recv_timeout(PATIENCE).unwrap();
    let deadline = Instant::now() + PATIENCE;
    loop {
        assert!(
            Instant::now() < deadline,
            "Native restoration did not become ready"
        );
        peer.send(3, "session/list", json!({}));
        let list = peer.response(3);
        if list.get("error").is_none() {
            assert_eq!(
                list["result"]["sessions"][0]["sessionId"],
                "created-without-reply"
            );
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_reconnects_after_an_unchanged_provider_disable() {
    let home = Home::new();
    let endpoint = home.0.join("rust/daemon.sock");
    let listener = UnixListener::bind(&endpoint).unwrap();
    fs::set_permissions(&endpoint, fs::Permissions::from_mode(0o600)).unwrap();
    let (disconnect, acknowledged) = std::sync::mpsc::sync_channel(0);
    let daemon = thread::spawn(move || {
        let mut features = METHODS.to_vec();
        features.extend([
            "provider.routes.list",
            "provider.routes.set",
            "provider.routes.disable",
        ]);
        let mut wire = accept_native(&listener);
        wire.hello(&features);
        let disable = wire.read("provider.routes.disable");
        wire.reply(&disable, json!(false));
        acknowledged.recv_timeout(PATIENCE).unwrap();
        drop(wire);
        let mut wire = accept_native(&listener);
        wire.hello(&features);
        let list = wire.read("session.list");
        wire.reply(&list, json!([]));
        detached_eof(&mut wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "providers/disable", json!({"providerId":"unknown"}));
    assert_eq!(peer.response(2)["result"], json!({}));
    disconnect.send(()).unwrap();
    let deadline = Instant::now() + PATIENCE;
    loop {
        assert!(
            Instant::now() < deadline,
            "Native restoration did not become ready"
        );
        peer.send(3, "session/list", json!({}));
        let list = peer.response(3);
        if list.get("error").is_none() {
            assert_eq!(list["result"]["sessions"], json!([]));
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_temporary_mcp_rebinds_expired_resources_before_submission() {
    let home = Home::new();
    let (submitted, accepted) = std::sync::mpsc::sync_channel(0);
    let (release, released) = std::sync::mpsc::sync_channel(0);
    let daemon = home.daemon(move |wire| {
        wire.hello(&["session.input_lookup", "session.methods", "mcp.temporary.capabilities"]);
        wire.created();
        let attach = wire.read("session.attach"); wire.reply(&attach,json!({}));
        let history = wire.read("session.history"); wire.reply(&history,json!({"events":[],"through":8,"nextAfter":8,"done":true}));
        let methods = wire.read("session.methods"); wire.reply(&methods,json!({"methods":[]}));
        let bound = wire.read("session.mcp_temporary.attach");
        assert_eq!(bound["params"]["servers"]["client"]["headers"]["x-fixture"],"temporary");
        assert!(bound["params"]["bindingId"].as_str().is_some());
        wire.reply(&bound,json!({}));
        let renew = wire.read("session.mcp_temporary.renew");
        assert_eq!(renew["params"]["bindingId"],bound["params"]["bindingId"]);
        writeln!(wire.0.get_mut(),"{}",json!({"jsonrpc":"2.0","id":renew["id"],"error":{"code":-32000,"message":"Binding expired","data":{"appError":"mcp_binding_missing"}}})).unwrap();
        wire.0.get_mut().flush().unwrap();
        let rebound = wire.read("session.mcp_temporary.attach");
        assert_eq!(rebound["params"],bound["params"],"resource reattachment must retain the binding identity and configuration");
        wire.reply(&rebound,json!({}));
        let submit = wire.read("session.submit");
        wire.reply(&submit,json!({"event":event(9,"input","input","message",json!({"submission_id":submit["params"]["submissionId"],"user":submit["params"]["user"],"mode":"queue"}))}));
        submitted.send(()).unwrap();
        released.recv_timeout(PATIENCE).unwrap();
        for fact in [event(10,"turn","turn","start",json!({"turn_id":"turn"})),event(11,"consumed","input","consumed",json!({"input_id":"input"})),event(12,"end","turn","end",json!({"turn_id":"turn","status":"completed","reason":"end_turn"}))] { wire.notice("session.event",json!({"sessionId":"session","branchId":"main","event":fact})); }
        let detached = wire.read("session.mcp_temporary.detach");
        assert_eq!(detached["params"]["bindingId"],bound["params"]["bindingId"]);
        wire.reply(&detached,json!({}));
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.send(
        1,
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{}}),
    );
    assert_eq!(
        peer.response(1)["result"]["agentCapabilities"]["mcpCapabilities"],
        json!({"http":true,"sse":true})
    );
    peer.send(2,"session/new",json!({"cwd":home.0,"mcpServers":[{"name":"client","type":"http","url":"http://127.0.0.1:9/mcp","headers":[{"name":"X-Fixture","value":"temporary"}]}]}));
    let created = peer.response(2);
    assert!(created.get("error").is_none(), "{created}");
    peer.send(
        3,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"Use the bound tools"}]}),
    );
    accepted.recv_timeout(PATIENCE).unwrap();
    peer.send(4,"session/load",json!({"sessionId":"session","cwd":home.0,"mcpServers":[{"name":"other","type":"http","url":"http://127.0.0.1:9/other","headers":[]}]}));
    assert_eq!(peer.response(4)["error"]["data"]["code"], "session_busy");
    release.send(()).unwrap();
    assert_eq!(peer.response(3)["result"]["stopReason"], "end_turn");
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_recovery_deadline_settles_cancel_without_claiming_native_stop() {
    let home = Home::new();
    let endpoint = home.0.join("rust/daemon.sock");
    let listener = UnixListener::bind(&endpoint).unwrap();
    fs::set_permissions(&endpoint, fs::Permissions::from_mode(0o600)).unwrap();
    let (waiting, ready) = std::sync::mpsc::sync_channel(0);
    let daemon = thread::spawn(move || {
        let mut wire = accept_native(&listener);
        recovery_hello(&mut wire, "first");
        wire.created();
        let attach = wire.read("session.attach");
        wire.reply(&attach, json!({}));
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        wire.read("session.submit");
        drop(wire);
        let mut wire = accept_native(&listener);
        wire.0.get_ref().set_read_timeout(None).unwrap();
        recovery_hello(&mut wire, "first");
        wire.read("session.input_lookup");
        waiting.send(()).unwrap();
        detached_eof(&mut wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    peer.response(2);
    peer.send(
        3,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"Uncertain"}]}),
    );
    ready.recv_timeout(PATIENCE).unwrap();
    writeln!(
        peer.input,
        "{}",
        json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"session"}})
    )
    .unwrap();
    peer.input.flush().unwrap();
    let result = peer.response(3);
    assert_eq!(result["result"]["stopReason"], "cancelled");
    assert_eq!(
        result["result"]["_meta"]["dim"]["nativeCancellation"],
        "unconfirmed"
    );
    let Peer {
        child,
        input,
        output,
        ..
    } = peer;
    let _ = input.shutdown(Shutdown::Write);
    drop(input);
    let failed = wait(child);
    drop(output);
    assert!(!failed.status.success());
    assert!(
        String::from_utf8_lossy(&failed.stderr).contains("App Server connection is unavailable")
    );
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_a_closed_preparation_cannot_publish_over_a_later_load() {
    let home = Home::new();
    let cwd = home.0.clone();
    let daemon = home.daemon(move |wire| {
        wire.hello(METHODS);
        let attach = wire.read("session.attach"); assert_eq!(attach["params"]["expectedCwd"],json!(cwd)); wire.reply(&attach,json!({}));
        let old = wire.read("session.history");
        wire.notice("session.closed",json!({"sessionId":"saved"}));
        let attach = wire.read("session.attach");
        assert_eq!(attach["params"]["expectedCwd"],json!(cwd));
        wire.reply(&old,json!({"events":[event(8,"old","step","text",json!({"turn_id":"old","request_id":"old","delta":"must not leak"}))],"through":8,"nextAfter":8,"done":true}));
        wire.reply(&attach,json!({}));
        let fresh = wire.read("session.history");
        wire.reply(&fresh,json!({"events":[event(9,"fresh","step","text",json!({"turn_id":"fresh","request_id":"fresh","delta":"fresh runtime"}))],"through":9,"nextAfter":9,"done":true}));
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(
        2,
        "session/load",
        json!({"sessionId":"saved","cwd":home.0,"mcpServers":[]}),
    );
    assert!(peer.response(2).get("error").is_some());
    peer.send(
        3,
        "session/load",
        json!({"sessionId":"saved","cwd":home.0,"mcpServers":[]}),
    );
    assert!(peer.response(3).get("error").is_none());
    assert!(peer.commands().is_empty());
    assert_eq!(peer.updates.len(), 2);
    assert_eq!(
        peer.updates[0]["params"]["update"]["content"]["text"],
        "fresh runtime"
    );
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_cancelling_one_load_waiter_does_not_cancel_the_shared_preparation() {
    let home = Home::new();
    let cwd = home.0.clone();
    let (waiting, ready) = std::sync::mpsc::sync_channel(0);
    let (release, delayed) = std::sync::mpsc::sync_channel(0);
    let daemon = home.daemon(move |wire| {
        wire.hello(METHODS);
        let attach = wire.read("session.attach"); assert_eq!(attach["params"]["expectedCwd"],json!(cwd)); wire.reply(&attach,json!({}));
        let history = wire.read("session.history"); waiting.send(()).unwrap(); delayed.recv_timeout(PATIENCE).unwrap();
        wire.reply(&history,json!({"events":[event(8,"answer","step","text",json!({"turn_id":"turn","request_id":"model","delta":"one replay"}))],"through":8,"nextAfter":8,"done":true}));
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(
        2,
        "session/load",
        json!({"sessionId":"saved","cwd":home.0,"mcpServers":[]}),
    );
    ready.recv_timeout(PATIENCE).unwrap();
    peer.send(
        3,
        "session/load",
        json!({"sessionId":"saved","cwd":home.0,"mcpServers":[]}),
    );
    writeln!(
        peer.input,
        "{}",
        json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":2}})
    )
    .unwrap();
    peer.input.flush().unwrap();
    assert_eq!(peer.response(2)["error"]["code"], -32800);
    release.send(()).unwrap();
    assert!(peer.response(3).get("error").is_none());
    assert!(peer.commands().is_empty());
    assert_eq!(peer.updates.len(), 2);
    assert_eq!(
        peer.updates[0]["params"]["update"]["content"]["text"],
        "one replay"
    );
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_bounds_in_flight_reads_and_releases_completed_requests() {
    let home = Home::new();
    let (waiting, ready) = std::sync::mpsc::sync_channel(0);
    let (release, delayed) = std::sync::mpsc::sync_channel(0);
    let daemon = home.daemon(move |wire| {
        wire.hello(METHODS);
        let calls: Vec<_> = Vec::from_fn(128, |_| wire.read("session.list"));
        waiting.send(()).unwrap();
        delayed.recv_timeout(PATIENCE).unwrap();
        for call in calls {
            wire.reply(&call, json!([]));
        }
        let next = wire.read("session.list");
        wire.reply(&next, json!([]));
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    for id in 2..130 {
        peer.send(id, "session/list", json!({}));
    }
    ready.recv_timeout(PATIENCE).unwrap();
    peer.send(130, "session/list", json!({}));
    assert_eq!(peer.response(130)["error"]["code"], -32001);
    release.send(()).unwrap();
    let mut ids = std::collections::HashSet::new();
    for _ in 0..128 {
        let frame = peer.frame();
        assert_eq!(frame["result"]["sessions"], json!([]));
        assert!(ids.insert(frame["id"].as_i64().unwrap()));
    }
    peer.send(131, "session/list", json!({}));
    assert_eq!(peer.response(131)["result"]["sessions"], json!([]));
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_slow_output_fails_explicitly_without_stopping_native_execution() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(METHODS); wire.created();
        let attach = wire.read("session.attach"); wire.reply(&attach,json!({}));
        let history = wire.read("session.history"); wire.reply(&history,json!({"events":[],"through":8,"nextAfter":8,"done":true}));
        let submit = wire.read("session.submit"); wire.reply(&submit,json!({"event":event(9,"input","input","message",json!({"submission_id":submit["params"]["submissionId"],"user":submit["params"]["user"],"mode":"queue"}))}));
        wire.0.get_ref().set_write_timeout(Some(Duration::from_secs(2))).unwrap();
        let text = "x".repeat(1024*1024);
        for sequence in 10..30 {
            let frame = json!({"jsonrpc":"2.0","method":"session.event","params":{"sessionId":"session","branchId":"main","event":event(sequence,&format!("text-{sequence}"),"step","text",json!({"turn_id":"turn","request_id":"model","delta":text}))}});
            if writeln!(wire.0.get_mut(),"{frame}").is_err() { break; }
        }
        let mut line = String::new();
        while wire.0.read_line(&mut line).is_ok_and(|size|size > 0) {
            let frame: Value = serde_json::from_str(&line).unwrap(); assert_eq!(frame["method"],"session.detach");
            if writeln!(wire.0.get_mut(),"{}",json!({"jsonrpc":"2.0","id":frame["id"],"result":{}})).is_err() { break; }
            line.clear();
        }
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    peer.response(2);
    peer.send(
        3,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"Backpressure"}]}),
    );
    let Peer {
        child,
        input,
        output,
        ..
    } = peer;
    let failed = wait(child);
    drop(input);
    drop(output);
    assert!(!failed.status.success());
    let diagnostic = String::from_utf8_lossy(&failed.stderr);
    assert!(
        diagnostic.contains("reliable output exceeds")
            || diagnostic.contains("writer did not flush a frame"),
        "{diagnostic}"
    );
    daemon.join().unwrap();
}

struct Peer {
    child: Child,
    input: UnixStream,
    output: BufReader<std::process::ChildStdout>,
    updates: Vec<Value>,
    received: String,
}

impl Peer {
    fn start(home: &Home) -> Self {
        Self::spawn(home.command().arg("acp"))
    }

    fn spawn(command: &mut Command) -> Self {
        let (input, stdin) = UnixStream::pair().unwrap();
        let mut child = command
            .stdin(Stdio::from(OwnedFd::from(stdin)))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            input,
            output,
            updates: Vec::new(),
            received: String::new(),
        }
    }

    fn send(&mut self, id: i64, method: &str, params: Value) {
        writeln!(
            self.input,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        )
        .unwrap();
        self.input.flush().unwrap();
    }

    fn response(&mut self, id: i64) -> Value {
        loop {
            let frame = self.frame();
            if frame.get("id") == Some(&json!(id)) {
                return frame;
            }
            if frame["method"] == "$/cancel_request" {
                continue;
            }
            assert!(
                matches!(
                    frame["method"].as_str(),
                    Some(
                        "session/update"
                            | "_lody/subagents/event"
                            | "_lody/rate_limits/update"
                            | "_lody/session/usage_update"
                    )
                ),
                "{frame}"
            );
            self.updates.push(frame);
        }
    }

    fn frame(&mut self) -> Value {
        self.frame_before(Instant::now() + HANG_GUARD)
            .expect("ACP frame timed out")
    }

    fn frame_before(&mut self, deadline: Instant) -> Option<Value> {
        if Instant::now() >= deadline {
            return None;
        }
        if self.output.buffer().is_empty() {
            let mut fd = libc::pollfd {
                fd: self.output.get_ref().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return None;
                }
                match unsafe { libc::poll(&mut fd, 1, remaining.as_millis() as i32) } {
                    ready if ready > 0 => break,
                    0 => return None,
                    _ => {
                        let error = std::io::Error::last_os_error();
                        assert_eq!(
                            error.kind(),
                            std::io::ErrorKind::Interrupted,
                            "ACP poll failed: {error}"
                        );
                    }
                }
            }
        }
        let mut line = String::new();
        if self.output.read_line(&mut line).unwrap() == 0 {
            let mut stderr = String::new();
            self.child
                .stderr
                .as_mut()
                .unwrap()
                .read_to_string(&mut stderr)
                .unwrap();
            panic!("ACP closed before a frame: {stderr}");
        }
        self.received = line;
        Some(serde_json::from_str(&self.received).expect("stdout must contain only ACP"))
    }

    fn wait_update(&mut self, what: &str, predicate: &impl Fn(&Value) -> bool) -> Value {
        self.wait_update_after(0, what, predicate)
    }

    fn wait_update_after(
        &mut self,
        start: usize,
        what: &str,
        predicate: &impl Fn(&Value) -> bool,
    ) -> Value {
        if let Some(frame) = self.updates[start..].iter().find(|frame| predicate(frame)) {
            return frame.clone();
        }
        let deadline = Instant::now() + PATIENCE;
        loop {
            let Some(frame) = self.frame_before(deadline) else {
                panic!("timed out waiting for {what}; received: {:?}", self.updates);
            };
            match frame["method"].as_str() {
                Some(
                    "session/update"
                    | "_lody/subagents/event"
                    | "_lody/rate_limits/update"
                    | "_lody/session/usage_update",
                ) => {
                    let matched = predicate(&frame);
                    self.updates.push(frame.clone());
                    if matched {
                        return frame;
                    }
                }
                Some("$/cancel_request") => {}
                _ => panic!("unexpected frame while waiting for {what}: {frame}"),
            }
        }
    }

    fn answer(&mut self, request: &Value, result: Value) {
        writeln!(
            self.input,
            "{}",
            json!({"jsonrpc":"2.0","id":request["id"],"result":result})
        )
        .unwrap();
        self.input.flush().unwrap();
    }

    fn initialize(&mut self) {
        self.send(
            1,
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":{}}),
        );
        let response = self.response(1);
        assert_eq!(response["result"]["protocolVersion"], 1, "{response}");
    }

    fn shutdown(self) -> Vec<Value> {
        let _ = self.input.shutdown(Shutdown::Write);
        drop(self.input);
        let output = wait(self.child);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        self.updates
    }

    fn close(self) {
        let _ = self.shutdown();
    }
}

fn queued_replacement_submit(wire: &mut Wire, links: bool) -> (Value, Value) {
    let mut features = METHODS.to_vec();
    features.push("session.turn.get.inputId");
    if links {
        features.push("session.turn.get.replacedBy");
    }
    wire.hello(&features);
    wire.created();
    let attach = wire.read("session.attach");
    wire.reply(&attach, json!({}));
    let history = wire.read("session.history");
    wire.reply(
        &history,
        json!({"events":[],"through":8,"nextAfter":8,"done":true}),
    );
    let submit = wire.read("session.submit");
    let input = event(
        9,
        "original",
        "input",
        "message",
        json!({
            "submission_id":submit["params"]["submissionId"],
            "user":submit["params"]["user"],"mode":"queue"
        }),
    );
    (submit, input)
}

fn prompt_for_queued_replacement(home: &Home) -> Peer {
    let mut peer = approval_prompt(home);
    peer.send(
        3,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"original"}]}),
    );
    peer
}

#[test]
fn acp_queued_replacement_survives_late_submit_and_cancel_racing_another_edit() {
    let home = Home::new();
    let daemon = home.daemon(move |wire| {
        let (submit, input) = queued_replacement_submit(wire, true);
        session_event(wire, input.clone());
        for (seq, old, new) in [(10, "original", "second"), (12, "second", "third")] {
            session_event(
                wire,
                event(
                    seq,
                    new,
                    "input",
                    "message",
                    json!({"user":{"content":[{"type":"text","text":new}]},"mode":"queue"}),
                ),
            );
            let mut deleted = event(
                seq + 1,
                "deleted",
                "input",
                "deleted",
                json!({"input_id":old}),
            );
            deleted["replacedBy"] = json!(new);
            session_event(wire, deleted);
        }
        wire.reply(&submit, json!({"event":input}));
        session_event(
            wire,
            event(14, "start", "turn", "start", json!({"turn_id":"other"})),
        );
        session_event(
            wire,
            event(
                15,
                "text",
                "step",
                "text",
                json!({"turn_id":"other","request_id":"model","delta":"still running"}),
            ),
        );
        let withdraw = wire.read("session.input.withdraw");
        assert_eq!(withdraw["params"]["inputId"], "third");
        wire.reply(&withdraw, json!({"status":"notHeld"}));
        session_event(
            wire,
            event(
                16,
                "fourth",
                "input",
                "message",
                json!({"user":{"content":[{"type":"text","text":"fourth"}]},"mode":"queue"}),
            ),
        );
        let mut deleted = event(
            17,
            "deleted",
            "input",
            "deleted",
            json!({"input_id":"third"}),
        );
        deleted["replacedBy"] = json!("fourth");
        session_event(wire, deleted);
        let retry = wire.read("session.input.withdraw");
        assert_eq!(retry["params"]["inputId"], "fourth");
        wire.reply(&retry, json!({"status":"deleted","sequence":19}));
        detached_eof(wire);
    });
    let mut peer = prompt_for_queued_replacement(&home);
    peer.wait_update("edits before cancellation", &|frame| {
        frame["params"]["update"]["content"]["text"] == "still running"
    });
    writeln!(
        peer.input,
        "{}",
        json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"session"}})
    )
    .unwrap();
    peer.input.flush().unwrap();
    assert_eq!(peer.response(3)["result"]["stopReason"], "cancelled");
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_queued_replacement_absent_on_withdrawal_and_older_servers_still_cancels() {
    for links in [false, true] {
        let home = Home::new();
        let daemon = home.daemon(move |wire| {
            let (submit, input) = queued_replacement_submit(wire, links);
            wire.reply(&submit, json!({"event":input}));
            session_event(
                wire,
                event(
                    10,
                    "delete",
                    "input",
                    "deleted",
                    json!({"input_id":"original"}),
                ),
            );
            detached_eof(wire);
        });
        let mut peer = prompt_for_queued_replacement(&home);
        assert_eq!(peer.response(3)["result"]["stopReason"], "cancelled");
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn acp_queued_replacement_recovers_missed_edits_at_the_history_cut_without_resubmitting() {
    let home = Home::new();
    let endpoint = home.0.join("rust/daemon.sock");
    let listener = UnixListener::bind(&endpoint).unwrap();
    fs::set_permissions(&endpoint, fs::Permissions::from_mode(0o600)).unwrap();
    let daemon =
        thread::spawn(move || {
            let mut wire = accept_native(&listener);
            let (submit, input) = queued_replacement_submit(&mut wire, true);
            drop(wire);
            let mut wire = accept_native(&listener);
            let mut features = METHODS.to_vec();
            features.extend(["session.turn.get.inputId", "session.turn.get.replacedBy"]);
            wire.hello(&features);
            let lookup = wire.read("session.input_lookup");
            assert_eq!(
                lookup["params"]["submissionId"],
                submit["params"]["submissionId"]
            );
            wire.reply(&lookup, json!({"status":"accepted","event":input}));
            let attach = wire.read("session.attach");
            wire.reply(&attach, json!({}));
            let history = wire.read("session.history");
            wire.reply(
                &history,
                json!({"events":[],"through":20,"nextAfter":20,"done":true}),
            );
            let current = wire.read("session.turn.get");
            assert!(current["params"].get("inputId").is_none());
            wire.reply(
                &current,
                json!({"branchId":"main","through":20,"turn":null}),
            );
            for (old, new) in [("original", "second"), ("second", "third")] {
                let read = wire.read("session.turn.get");
                assert_eq!(read["params"]["inputId"], old);
                assert_eq!(read["params"]["through"], 20);
                wire.reply(&read,json!({
                "branchId":"main","through":20,"turn":null,"inputDeleted":true,"replacedBy":new
            }));
            }
            let turn = wire.read("session.turn.get");
            assert_eq!(turn["params"]["inputId"], "third");
            assert_eq!(turn["params"]["through"], 20);
            wire.reply(
                &turn,
                json!({"branchId":"main","through":20,"turn":{
                    "turnId":"owned","sequence":20,"ended":true,
                    "outcome":{"status":"completed","reason":"output_limit"}
                }}),
            );
            detached_eof(&mut wire);
        });
    let mut peer = prompt_for_queued_replacement(&home);
    let response = peer.response(3);
    assert_eq!(response["result"]["stopReason"], "max_tokens", "{response}");
    peer.close();
    daemon.join().unwrap();
}

fn recovered_queued_turn_without_start(replaced: bool) {
    let home = Home::new();
    let endpoint = home.0.join("rust/daemon.sock");
    let listener = UnixListener::bind(&endpoint).unwrap();
    fs::set_permissions(&endpoint, fs::Permissions::from_mode(0o600)).unwrap();
    let daemon = thread::spawn(move || {
        let mut wire = accept_native(&listener);
        let (submit, input) = queued_replacement_submit(&mut wire, true);
        drop(wire);
        let mut wire = accept_native(&listener);
        let mut features = METHODS.to_vec();
        features.extend(["session.turn.get.inputId", "session.turn.get.replacedBy"]);
        wire.hello(&features);
        let lookup = wire.read("session.input_lookup");
        assert_eq!(
            lookup["params"]["submissionId"],
            submit["params"]["submissionId"]
        );
        wire.reply(&lookup, json!({"status":"accepted","event":input}));
        let attach = wire.read("session.attach");
        wire.reply(&attach, json!({}));
        let history = wire.read("session.history");
        let id = if replaced { "replacement" } else { "original" };
        let text = event(
            19,
            "text",
            "step",
            "text",
            json!({"turn_id":"owned","request_id":"in-progress","delta":"still working"}),
        );
        let consumed = event(20, "consume", "input", "consumed", json!({"input_id":id}));
        wire.reply(
            &history,
            json!({
                "events":[text,consumed],"through":20,"nextBefore":19,"nextAfter":20,"done":true
            }),
        );
        let running = json!({
            "branchId":"main","through":20,"turn":{"turnId":"owned","sequence":7,"ended":false}
        });
        let current = wire.read("session.turn.get");
        assert!(current["params"].get("inputId").is_none());
        wire.reply(&current, running.clone());
        if replaced {
            let original = wire.read("session.turn.get");
            assert_eq!(original["params"]["inputId"], "original");
            wire.reply(
                &original,
                json!({
                    "branchId":"main","through":20,"inputDeleted":true,"replacedBy":id
                }),
            );
        }
        let selected = wire.read("session.turn.get");
        assert_eq!(selected["params"]["inputId"], id);
        wire.reply(&selected, running);
        finish_queued_turn(&mut wire, 21);
        detached_eof(&mut wire);
    });
    let mut peer = prompt_for_queued_replacement(&home);
    let mut replies = Vec::new();
    loop {
        let frame = peer.frame();
        if frame["id"] == 3 {
            replies.push(frame["result"]["stopReason"].clone());
        } else if frame["params"]["update"]["content"]["text"] == "next turn" {
            break;
        }
    }
    peer.close();
    daemon.join().unwrap();
    assert_eq!(
        replies,
        [json!("end_turn")],
        "prompt replies before the next turn"
    );
}

fn finish_queued_turn(wire: &mut Wire, sequence: u64) {
    session_event(
        wire,
        event(
            sequence,
            "end",
            "turn",
            "end",
            json!({"turn_id":"owned","status":"completed","reason":"end_turn"}),
        ),
    );
    session_event(
        wire,
        event(
            sequence + 1,
            "start-next",
            "turn",
            "start",
            json!({"turn_id":"other"}),
        ),
    );
    session_event(
        wire,
        event(
            sequence + 2,
            "next",
            "step",
            "text",
            json!({"turn_id":"other","request_id":"next","delta":"next turn"}),
        ),
    );
}

#[test]
fn acp_queued_turn_replays_consumption_without_start_after_replacement() {
    recovered_queued_turn_without_start(true);
}

#[test]
fn acp_queued_turn_replays_consumption_without_start_for_original_input() {
    recovered_queued_turn_without_start(false);
}

#[derive(Clone, Copy)]
enum CancelAt {
    ConsumedBeforeCancel,
    EndedDuringWithdraw,
    WithdrawFailure,
}

fn cancel_queued_turn(at: CancelAt) {
    let home = Home::new();
    let daemon = home.daemon(move |wire| {
        let (submit,input) = queued_replacement_submit(wire,true);
        wire.reply(&submit,json!({"event":input}));
        session_event(wire,input);
        session_event(wire,event(10,"edited","input","message",
            json!({"user":{"content":[{"type":"text","text":"edited"}]},"mode":"queue"})));
        let mut deleted = event(11,"delete","input","deleted",json!({"input_id":"original"}));
        deleted["replacedBy"] = json!("edited");
        session_event(wire,deleted);
        session_event(wire,event(12,"start","turn","start",json!({"turn_id":"owned"})));
        let consumed = |seq| event(seq,"consume","input","consumed",json!({"input_id":"edited"}));
        if matches!(at,CancelAt::ConsumedBeforeCancel) {
            session_event(wire,consumed(13));
        }
        session_event(wire,event(14,"text","step","text",
            json!({"turn_id":"owned","request_id":"first","delta":"before cancel"})));
        wire.2 = false;
        let mut calls = Vec::new();
        while let Some(line) = wire.trailing_request() {
            let request: Value = serde_json::from_str(&line).unwrap();
            let method = request["method"].as_str().unwrap();
            match method {
                "session.detach" => {
                    wire.reply(&request,json!({}));
                    continue;
                }
                "session.input.withdraw" => {
                    assert_eq!(request["params"]["inputId"],"edited");
                    match at {
                        CancelAt::EndedDuringWithdraw => {
                            session_event(wire,consumed(15));
                            finish_queued_turn(wire,16);
                            wire.reply(&request,json!({"status":"notHeld"}));
                        }
                        CancelAt::WithdrawFailure => wire.send(json!({
                            "jsonrpc":"2.0","id":request["id"],"error":{
                                "code":-32000,"message":"Reloading","data":{"appError":"service_reloading"}
                            }
                        })),
                        CancelAt::ConsumedBeforeCancel => panic!("unexpected withdrawal after consumption"),
                    }
                }
                "session.stop" => {
                    wire.reply(&request,json!({}));
                    if matches!(at,CancelAt::ConsumedBeforeCancel) {
                        session_event(wire,event(15,"end","turn","end",
                            json!({"turn_id":"owned","status":"cancelled","reason":"interrupted"})));
                    }
                }
                _ => panic!("unexpected request {request}"),
            }
            calls.push(method.to_owned());
        }
        let expected = match at {
            CancelAt::ConsumedBeforeCancel => "session.stop",
            CancelAt::EndedDuringWithdraw | CancelAt::WithdrawFailure => "session.input.withdraw",
        };
        assert_eq!(calls, [expected], "cancel requests");
    });
    let mut peer = prompt_for_queued_replacement(&home);
    peer.wait_update("before cancel", &|frame| {
        frame["params"]["update"]["content"]["text"] == "before cancel"
    });
    writeln!(
        peer.input,
        "{}",
        json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"session"}})
    )
    .unwrap();
    peer.input.flush().unwrap();
    let reply = response_within(&mut peer, 3, PATIENCE);
    assert_eq!(reply["result"]["stopReason"], "cancelled", "{reply}");
    if matches!(at, CancelAt::WithdrawFailure) {
        assert_eq!(
            reply["result"]["_meta"]["dim"]["nativeCancellation"],
            "unconfirmed"
        );
    }
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_queued_turn_cancel_stops_the_consuming_turn() {
    cancel_queued_turn(CancelAt::ConsumedBeforeCancel);
}

#[test]
fn acp_queued_turn_cancel_spares_the_next_turn_when_the_first_ends_during_withdrawal() {
    cancel_queued_turn(CancelAt::EndedDuringWithdraw);
}

#[test]
fn acp_queued_turn_cancel_reports_unconfirmed_on_withdrawal_error_without_stopping() {
    cancel_queued_turn(CancelAt::WithdrawFailure);
}

fn race_steered_prompt_withdrawal(reply_first: bool) {
    let home = Home::new();
    let model = session_goal::Model::new(&home);
    let (mut a, id, question) = session_goal::waiting_question(&home, &model);
    let mut c = session_goal::observer(&home, &model, &id);
    let proxy = Home::new();
    let listener = session_goal::listen(&proxy);
    let endpoint = home.0.join("rust/daemon.sock");
    let (withdraw, waiting) = std::sync::mpsc::sync_channel(0);
    let (release, ready) = std::sync::mpsc::sync_channel(0);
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
    let mut b = session_goal::load_via_proxy(&home, &proxy, &id);
    b.send(
        3,
        "session/prompt",
        json!({"sessionId":id,"prompt":[{"type":"text","text":"Queued prompt"}]}),
    );
    let mut queued = None;
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline {
        let queue = session_goal::native(&model, &mut c, "session.input.pending", &id, json!({}));
        if let Some(found) = queue["inputs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["mode"] == "queue")
        {
            queued = Some(found["inputId"].clone());
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(queued.is_some());
    session_goal::cancel(&mut b, &id);
    let old = waiting.recv_timeout(PATIENCE).unwrap();
    session_goal::steer(&model, &mut c, &id, &old);
    release.send(()).unwrap();
    let response = response_within(&mut b, 3, PATIENCE);
    assert_eq!(response["result"]["stopReason"], "cancelled", "{response}");
    assert_eq!(
        response["result"]["_meta"]["dim"]["nativeCancellation"], "unconfirmed",
        "{response}"
    );
    let pending = session_goal::native(&model, &mut c, "session.question.pending", &id, json!({}));
    assert_eq!(pending["batches"].as_array().unwrap().len(), 1, "{pending}");
    a.answer(&question, json!({"action":"accept","content":{"q0":"A"}}));
    session_goal::answer(model.next("Steered answer"), "Answered");
    session_goal::expect_stop(&mut a, 3, "end_turn");
    session_goal::close(b);
    daemon.join().unwrap();
    session_goal::close(a);
}

#[test]
fn acp_steered_prompt_replacement_before_not_held_keeps_the_question_open() {
    race_steered_prompt_withdrawal(false);
}

#[test]
fn acp_steered_prompt_not_held_before_replacement_keeps_the_question_open() {
    race_steered_prompt_withdrawal(true);
}

fn cancel_steered_prompt_after_consumption(reconnect: bool) {
    let home = Home::new();
    let model = session_goal::Model::new(&home);
    let (mut a, id, question) = session_goal::waiting_question(&home, &model);
    let mut c = session_goal::observer(&home, &model, &id);
    let proxy = Home::new();
    let listener = session_goal::listen(&proxy);
    let endpoint = home.0.join("rust/daemon.sock");
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let (go, ready) = std::sync::mpsc::sync_channel(0);
    let daemon = thread::spawn(move || {
        let stream = listener.accept().unwrap().0;
        tx.send(stream.try_clone().unwrap()).unwrap();
        session_goal::bridge(stream, &endpoint);
        if reconnect {
            let stream = listener.accept().unwrap().0;
            ready.recv_timeout(PATIENCE).unwrap();
            session_goal::bridge(stream, &endpoint);
        }
    });
    let mut b = session_goal::load_via_proxy(&home, &proxy, &id);
    b.send(
        3,
        "session/prompt",
        json!({"sessionId":id,"prompt":[{"type":"text","text":"Queued prompt"}]}),
    );
    let deadline = Instant::now() + PATIENCE;
    let old = loop {
        assert!(Instant::now() < deadline, "queued prompt never appeared");
        let queue = session_goal::native(&model, &mut c, "session.input.pending", &id, json!({}));
        if let Some(found) = queue["inputs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["mode"] == "queue")
        {
            break found["inputId"].clone();
        }
        thread::sleep(Duration::from_millis(20));
    };
    if reconnect {
        session_goal::native(
            &model,
            &mut c,
            "session.rename",
            &id,
            json!({"title":"Before disconnect"}),
        );
        b.wait_update("title before disconnect", &|f| {
            f["params"]["update"]["sessionUpdate"] == "session_info_update"
                && f["params"]["update"]["title"] == "Before disconnect"
        });
        rx.recv_timeout(PATIENCE)
            .unwrap()
            .shutdown(Shutdown::Both)
            .unwrap();
    }
    let new = session_goal::steer(&model, &mut c, &id, &old);
    a.answer(&question, json!({"action":"accept","content":{"q0":"A"}}));
    let running = model.next("Steered answer");
    let count = if reconnect { 12 } else { 1 };
    for i in 1..=count {
        session_goal::native(
            &model,
            &mut c,
            "session.rename",
            &id,
            json!({"title":format!("Orbit {i}")}),
        );
    }
    if reconnect {
        go.send(()).unwrap();
    }
    b.wait_update("title after consumption", &|f| {
        f["params"]["update"]["sessionUpdate"] == "session_info_update"
            && f["params"]["update"]["title"] == format!("Orbit {count}")
    });
    let turn = |c: &mut dim_client::Client| {
        session_goal::native(&model, c, "session.turn.get", &id, json!({"inputId":new}))["turn"]
            .clone()
    };
    let before = turn(&mut c);
    assert_eq!(before["ended"], false, "{before}");
    session_goal::cancel(&mut b, &id);
    let reply = response_within(&mut b, 3, PATIENCE);
    assert_eq!(reply["result"]["stopReason"], "cancelled", "{reply}");
    assert!(
        reply["result"]["_meta"]["dim"]["nativeCancellation"].is_null(),
        "{reply}"
    );
    let after = turn(&mut c);
    assert_eq!(after["turnId"], before["turnId"]);
    assert_eq!(after["ended"], true, "{after}");
    session_goal::expect_stop(&mut a, 3, "cancelled");
    drop(running);
    session_goal::close(b);
    daemon.join().unwrap();
    session_goal::close(a);
}

#[test]
fn acp_steered_prompt_consumed_while_connected_stops_its_turn() {
    cancel_steered_prompt_after_consumption(false);
}

#[test]
fn acp_steered_prompt_consumed_outside_replay_stops_its_turn() {
    cancel_steered_prompt_after_consumption(true);
}

#[test]
fn acp_stdio_cancels_a_held_input_after_a_late_submit_reply() {
    let home = Home::new();
    let (submitted, ready) = std::sync::mpsc::sync_channel(0);
    let (release, delayed) = std::sync::mpsc::sync_channel(0);
    let daemon = home.daemon(move |wire| {
        wire.hello(METHODS);
        wire.created();
        let attach = wire.read("session.attach"); wire.reply(&attach,json!({}));
        let history = wire.read("session.history"); wire.reply(&history,json!({"events":[],"through":8,"nextAfter":8,"done":true}));
        let submit = wire.read("session.submit");
        submitted.send(()).unwrap(); delayed.recv_timeout(PATIENCE).unwrap();
        wire.reply(&submit,json!({"event":event(9,"held","input","message",json!({"submission_id":submit["params"]["submissionId"],"user":{"content":[{"type":"text","text":"held"}]},"mode":"queue"}))}));
        let withdraw = wire.read("session.input.withdraw");
        assert_eq!(withdraw["params"]["inputId"],"held");
        wire.reply(&withdraw,json!({"status":"deleted","sequence":10}));
        let stop = wire.read("session.stop");
        wire.reply(&stop,json!({}));
        let close = wire.read("session.close");
        wire.reply(&close,json!({}));
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    peer.response(2);
    peer.send(
        3,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"held"}]}),
    );
    ready.recv_timeout(PATIENCE).unwrap();
    writeln!(
        peer.input,
        "{}",
        json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"session"}})
    )
    .unwrap();
    peer.input.flush().unwrap();
    release.send(()).unwrap();
    assert_eq!(peer.response(3)["result"]["stopReason"], "cancelled");
    writeln!(
        peer.input,
        "{}",
        json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"session"}})
    )
    .unwrap();
    peer.input.flush().unwrap();
    peer.send(4, "session/close", json!({"sessionId":"session"}));
    assert!(peer.response(4).get("error").is_none());
    peer.close();
    daemon.join().unwrap();
}

type Shape = (bool, bool);

fn ask_user_input(shapes: &[Shape]) -> Value {
    let questions: Vec<Value> = shapes
        .iter()
        .enumerate()
        .map(|(index, &(multi_select, allow_custom))| {
            json!({
                "id":format!("choice{index}"),
                "question":"Choose",
                "options":[{"label":"A"},{"label":"B"}],
                "multiSelect":multi_select,
                "allowCustom":allow_custom
            })
        })
        .collect();
    json!({"questions":questions})
}

fn flow_shapes(index: usize) -> Vec<Shape> {
    match index {
        9 => vec![(false, true), (false, true)],
        _ => vec![(index != 3 && index != 7, index != 6)],
    }
}

fn assert_property_order(line: &str, shapes: &[Shape]) {
    let expected: Vec<String> = shapes
        .iter()
        .enumerate()
        .flat_map(|(index, &(_, allow_custom))| {
            let mut names = vec![format!("q{index}")];
            names.extend(allow_custom.then(|| format!("custom{index}")));
            names
        })
        .collect();
    let mut listed: Vec<(usize, &str)> = expected
        .iter()
        .map(|name| {
            let key = format!("\"{name}\":");
            let at = line
                .find(&key)
                .unwrap_or_else(|| panic!("the form asks {name}: {line}"));
            (at, name.as_str())
        })
        .collect();
    listed.sort();
    let listed: Vec<&str> = listed.into_iter().map(|(_, name)| name).collect();
    let expected: Vec<&str> = expected.iter().map(String::as_str).collect();
    assert_eq!(
        listed, expected,
        "the form lists its fields in this order: {line}"
    );
}

fn question_form(request: &str, shapes: &[Shape]) -> Value {
    let choices = json!([
        {"const":"A","title":"A","description":null},
        {"const":"B","title":"B","description":null},
    ]);
    let mut properties = serde_json::Map::new();
    let mut required = Vec::new();
    for (index, &(multi_select, allow_custom)) in shapes.iter().enumerate() {
        let property = if multi_select {
            json!({"type":"array","title":"Choose","description":"Choose","minItems":1,"maxItems":2,"items":{"anyOf":choices}})
        } else {
            json!({"type":"string","title":"Choose","description":"Choose","oneOf":choices})
        };
        properties.insert(format!("q{index}"), property);
        if allow_custom {
            properties.insert(
                format!("custom{index}"),
                json!({"type":"string","title":"Custom answer: Choose"}),
            );
        } else {
            required.push(format!("q{index}"));
        }
    }
    json!({
        "mode":"form",
        "sessionId":"session",
        "toolCallId":format!("[\"main\",\"{request}\",\"question\"]"),
        "message":"Answer the agent's questions",
        "requestedSchema":{"type":"object","properties":properties,"required":required}
    })
}

fn lody_question_form(request: &str, shapes: &[Shape]) -> Value {
    let mut form = question_form(request, shapes);
    form["_meta"] = json!({"lody":{"elicitation":{"version":1}}});
    let properties = form["requestedSchema"]["properties"]
        .as_object_mut()
        .unwrap();
    for (index, &(_, allow_custom)) in shapes.iter().enumerate() {
        if allow_custom {
            properties[&format!("custom{index}")]["_meta"] =
                json!({"lody":{"elicitation":{"version":1,"customAnswerFor":format!("q{index}")}}});
        }
    }
    form
}

#[test]
fn acp_stdio_routes_modes_permissions_and_question_forms_through_native_owners() {
    let home = Home::new();
    let replies = [
        json!({"action":"cancel"}),
        json!({"action":"accept","content":{}}),
        json!({"action":"unknown"}),
        json!({"action":"accept","content":{"custom0":"Custom only"}}),
        json!({"action":"accept","content":{"q0":["A","A"]}}),
        json!({"action":"decline"}),
        json!({"action":"accept","content":{"q0":[]}}),
        json!({"action":"accept","content":{"q0":"A","custom0":"C"}}),
        json!({"error":{"code":-32601,"message":"Unsupported form"}}),
        json!({"action":"accept","content":{"q0":"A","custom1":"second"}}),
    ];
    let additional_questions = replies.len();
    let resource = "é".repeat(20_000);
    let uploaded = resource.clone();
    let daemon = home.daemon(move |wire| {
        wire.hello(&[METHODS, &["session.methods"]].concat());
        wire.created();
        let attach = wire.read("session.attach"); wire.reply(&attach,json!({}));
        let history = wire.read("session.history"); wire.reply(&history,json!({"events":[],"through":8,"nextAfter":8,"done":true}));
        let methods = wire.read("session.methods");
        wire.reply(&methods,json!({"methods":[{"name":"session.permission.get","mutating":false},{"name":"session.permission.update","mutating":true},{"name":"session.question.respond","mutating":true},{"name":"attachment.put","mutating":true},{"name":"session.sources","mutating":false}]}));
        let get = wire.read("session.permission.get");
        wire.reply(&get,json!({"version":4,"policy":{"preset":"read-only","allowedTools":["fixture"],"disallowedTools":["danger"]}}));
        let get = wire.read("session.permission.get");
        wire.reply(&get,json!({"version":4,"policy":{"preset":"read-only","allowedTools":["fixture"],"disallowedTools":["danger"]}}));
        let update = wire.read("session.permission.update");
        assert_eq!(update["params"]["expectedVersion"],4);
        assert_eq!(update["params"]["policy"],json!({"preset":"workspace-write","allowedTools":["fixture"],"disallowedTools":["danger"]}));
        wire.reply(&update,json!({"version":5,"policy":update["params"]["policy"]}));
        let get = wire.read("session.permission.get");
        wire.reply(&get,json!({"version":5,"policy":update["params"]["policy"]}));
        let get = wire.read("session.permission.get"); wire.reply(&get,json!({"version":5,"policy":update["params"]["policy"]}));
        let conflict = wire.read("session.permission.update"); assert_eq!(conflict["params"]["expectedVersion"],5);
        wire.send(json!({"jsonrpc":"2.0","id":conflict["id"],"error":{"code":-32000,"message":"Concurrent policy change","data":{"appError":"permission_conflict"}}}));
        let refresh = wire.read("session.permission.get"); wire.reply(&refresh,json!({"version":6,"policy":{"preset":"read-only","allowedTools":["fixture"],"disallowedTools":["danger"]}}));
        let import = wire.read("attachment.import");
        assert_eq!(std::fs::read(import["params"]["path"].as_str().unwrap()).unwrap(), b"image");
        assert_eq!(import["params"]["image"], true);
        wire.reply(&import, json!({"attachmentId":"image-id","path":"/files/image-id","bytes":5,"image":{"type":"file","mediaType":"image/png","fileId":"image-id"}}));
        let put = wire.read("attachment.put");
        assert_eq!(put["params"]["text"], uploaded);
        wire.reply(&put, json!({"attachmentId":"text-id","path":"/files/resource.txt","bytes":uploaded.len()}));
        let submit = wire.read("session.submit");
        assert_eq!(submit["params"]["user"]["content"][2], json!({"type":"attachment", "name":"paste.txt", "fileId":"text-id", "mediaType":"text/markdown", "bytes":uploaded.len(), "text":"test://notes.md\n@/files/resource.txt"}));
        assert_eq!(submit["params"]["user"]["content"][0]["source"]["fileId"], "image-id");
        assert!(submit["params"]["user"]["content"][0]["source"].get("data").is_none());
        assert_eq!(submit["params"]["user"]["content"][0]["source"]["mediaType"],"image/png");
        let input = event(9,"input","input","message",json!({"submission_id":submit["params"]["submissionId"],"user":submit["params"]["user"],"mode":"queue"}));
        wire.reply(&submit,json!({"event":input}));
        let fact = |wire: &mut Wire,value: Value|wire.notice("session.event",json!({"sessionId":"session","branchId":"main","event":value}));
        fact(wire,event(10,"start","turn","start",json!({"turn_id":"turn"})));
        fact(wire,event(11,"consumed","input","consumed",json!({"input_id":"input"})));
        wire.notice("approval.request",json!({"sessionId":"session","branchId":"child","requestId":"approval","call":{"name":"exec","input":{"command":"echo test"}},"reason":"Run command?"}));
        let approval = wire.read("approval.respond");
        assert_eq!(approval["params"]["branchId"],"child");
        assert_eq!(approval["params"]["decision"],"deny");
        wire.reply(&approval,json!({}));
        wire.notice("approval.resolved",json!({"sessionId":"session","branchId":"child","requestId":"approval","decision":"deny"}));
        fact(wire,event(12,"ask","step","tool-call",json!({"turn_id":"turn","request_id":"model","calls":[{"id":"question","name":"ask_user","input":ask_user_input(&[(true,true)])}]})));
        let answer = wire.read("session.question.respond");
        assert_eq!(answer["params"]["requestId"],"model");
        assert_eq!(answer["params"]["answers"],json!([{"questionId":"choice0","selected":["A","B"],"custom":"C"}]));
        wire.reply(&answer,json!({}));
        fact(wire,event(13,"result","step","tool-result",json!({"turn_id":"turn","request_id":"model","call_event_id":"ask","results":[{"call_id":"question","result":{"content":"answered"}}]})));
        for index in 0..additional_questions {
            let sequence = 14 + index as u64 * 2;
            let request = format!("model-{index}");
            let ask = format!("ask-{index}");
            fact(wire,event(sequence,&ask,"step","tool-call",json!({"turn_id":"turn","request_id":request,"calls":[{"id":"question","name":"ask_user","input":ask_user_input(&flow_shapes(index))}]})));
            let answer = wire.read("session.question.respond");
            assert_eq!(answer["params"]["requestId"], request);
            if index == 3 {
                assert_eq!(answer["params"]["answers"], json!([{"questionId":"choice0","selected":[],"custom":"Custom only"}]));
            } else if index == 9 {
                assert_eq!(answer["params"]["answers"], json!([
                    {"questionId":"choice0","selected":["A"]},
                    {"questionId":"choice1","selected":[],"custom":"second"}
                ]));
            } else {
                assert_eq!(answer["params"]["declined"], true);
                assert!(answer["params"].get("answers").is_none());
            }
            wire.reply(&answer, json!({}));
            fact(wire,event(sequence+1,&format!("result-{index}"),"step","tool-result",json!({"turn_id":"turn","request_id":request,"call_event_id":ask,"results":[{"call_id":"question","result":{"content":"settled"}}]})));
        }
        fact(wire,event(14+additional_questions as u64*2,"end","turn","end",json!({"turn_id":"turn","status":"completed","reason":"end_turn"})));
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.send(
        1,
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{"elicitation":{"form":{}}}}),
    );
    peer.response(1);
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert_eq!(
        peer.response(2)["result"]["modes"]["currentModeId"],
        "read-only"
    );
    peer.send(
        3,
        "session/set_mode",
        json!({"sessionId":"session","modeId":"workspace-write"}),
    );
    assert!(peer.response(3).get("error").is_none());
    peer.send(
        30,
        "session/set_config_option",
        json!({"sessionId":"session","configId":"mode","value":"full-access"}),
    );
    assert_eq!(
        peer.response(30)["error"]["data"]["nativeAppError"],
        "permission_conflict"
    );
    peer.send(4,"session/prompt",json!({"sessionId":"session","prompt":[{"type":"image","mimeType":"image/png","data":"aW1hZ2U="},{"type":"resource","resource":{"uri":"test://text","text":"inline"}},{"type":"resource","resource":{"uri":"test://notes.md","mimeType":"text/markdown","text":resource}}]}));
    let mut elicitation = 0;
    loop {
        let frame = peer.frame();
        match frame["method"].as_str() {
            Some("session/request_permission") => {
                assert_eq!(
                    frame["params"],
                    json!({
                        "sessionId":"session",
                        "toolCall":{
                            "toolCallId":"[\"approval\",\"session\",\"child\",\"approval\",\"\"]",
                            "title":"Run command?",
                            "kind":"execute",
                            "status":"pending",
                            "rawInput":{"command":"echo test"},
                            "_meta":{"dim":{"tool":{"name":"exec"}}}
                        },
                        "options":[
                            {"optionId":"allow_once","name":"Allow once","kind":"allow_once"},
                            {"optionId":"reject_once","name":"Reject once","kind":"reject_once"}
                        ]
                    }),
                    "{frame}"
                );
                peer.answer(
                    &frame,
                    json!({"outcome":{"outcome":"selected","optionId":"reject_once"}}),
                )
            }
            Some("elicitation/create") => {
                let _: acp::CreateElicitationRequest =
                    serde_json::from_value(frame["params"].clone()).unwrap();
                let (request, shapes) = match elicitation {
                    0 => ("model".to_owned(), flow_shapes(0)),
                    index => (format!("model-{}", index - 1), flow_shapes(index - 1)),
                };
                assert_property_order(&peer.received, &shapes);
                assert_eq!(frame["params"], question_form(&request, &shapes), "{frame}");
                if elicitation == 0 {
                    peer.answer(
                        &frame,
                        json!({"action":"accept","content":{"q0":["A","B"],"custom0":"C"}}),
                    );
                } else if let Some(error) = replies[elicitation - 1].get("error") {
                    writeln!(
                        peer.input,
                        "{}",
                        json!({"jsonrpc":"2.0","id":frame["id"],"error":error})
                    )
                    .unwrap();
                    peer.input.flush().unwrap();
                } else {
                    peer.answer(&frame, replies[elicitation - 1].clone());
                }
                elicitation += 1;
            }
            Some("session/update") => peer.updates.push(frame),
            Some("$/cancel_request") => {}
            _ => {
                assert_eq!(frame["id"], 4, "{frame}");
                assert_eq!(frame["result"]["stopReason"], "end_turn", "{frame}");
                break;
            }
        }
    }
    assert_eq!(elicitation, replies.len() + 1);
    assert!(
        peer.updates.iter().any(
            |frame| frame["params"]["update"]["configOptions"][0]["currentValue"] == "read-only"
        )
    );
    peer.close();
    daemon.join().unwrap();
}

#[derive(Clone)]
struct LodyCase {
    request: &'static str,
    shapes: Vec<Shape>,
    content: Option<Value>,
    answers: Option<Value>,
}

fn lody_cases() -> Vec<LodyCase> {
    vec![
        LodyCase {
            request: "pick",
            shapes: vec![(false, false)],
            content: Some(json!({"q0":"A"})),
            answers: Some(json!([{"questionId":"choice0","selected":["A"]}])),
        },
        LodyCase {
            request: "typed",
            shapes: vec![(false, true)],
            content: Some(json!({"custom0":"typed answer"})),
            answers: Some(json!([{"questionId":"choice0","selected":[],"custom":"typed answer"}])),
        },
        LodyCase {
            request: "multi",
            shapes: vec![(true, false)],
            content: Some(json!({"q0":["A","B"]})),
            answers: Some(json!([{"questionId":"choice0","selected":["A","B"]}])),
        },
        LodyCase {
            request: "multi-typed",
            shapes: vec![(true, true)],
            content: Some(json!({"custom0":"typed answer"})),
            answers: Some(json!([{"questionId":"choice0","selected":[],"custom":"typed answer"}])),
        },
        LodyCase {
            request: "multi-typed-same-as-option",
            shapes: vec![(true, true)],
            content: Some(json!({"q0":"A"})),
            answers: Some(json!([{"questionId":"choice0","selected":["A"]}])),
        },
        LodyCase {
            request: "single-custom",
            shapes: vec![(false, true)],
            content: Some(json!({"custom0":"one typed"})),
            answers: Some(json!([{"questionId":"choice0","selected":[],"custom":"one typed"}])),
        },
        LodyCase {
            request: "single-no-custom",
            shapes: vec![(false, false)],
            content: Some(json!({"q0":"B"})),
            answers: Some(json!([{"questionId":"choice0","selected":["B"]}])),
        },
        LodyCase {
            request: "mixed",
            shapes: vec![(false, true), (true, false), (false, false)],
            content: Some(json!({"custom0":"first typed","q1":["A","B"],"q2":"B"})),
            answers: Some(json!([
                {"questionId":"choice0","selected":[],"custom":"first typed"},
                {"questionId":"choice1","selected":["A","B"]},
                {"questionId":"choice2","selected":["B"]}
            ])),
        },
        LodyCase {
            request: "cancel",
            shapes: vec![(false, true)],
            content: None,
            answers: None,
        },
        LodyCase {
            request: "after-cancel",
            shapes: vec![(false, false)],
            content: Some(json!({"q0":"A"})),
            answers: Some(json!([{"questionId":"choice0","selected":["A"]}])),
        },
    ]
}

fn run_lody_handshake_question(name: &'static str, initialize: Value, lody: bool) {
    let home = Home::new();
    let shapes = vec![(false, true)];
    let daemon_shapes = shapes.clone();
    let daemon = home.daemon(move |wire| {
        wire.hello(&[METHODS, &["session.methods"]].concat());
        wire.created();
        let attach = wire.read("session.attach");
        wire.reply(&attach, json!({}));
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        let methods = wire.read("session.methods");
        wire.reply(
            &methods,
            json!({"methods":[{"name":"session.question.respond","mutating":true}]}),
        );
        let submit = wire.read("session.submit");
        wire.reply(
            &submit,
            json!({"event":event(9,"input","input","message",json!({"submission_id":submit["params"]["submissionId"],"user":submit["params"]["user"],"mode":"queue"}))}),
        );
        let fact = |wire: &mut Wire, value: Value| {
            wire.notice(
                "session.event",
                json!({"sessionId":"session","branchId":"main","event":value}),
            )
        };
        fact(
            wire,
            event(10, "start", "turn", "start", json!({"turn_id":"turn"})),
        );
        fact(
            wire,
            event(11, "consumed", "input", "consumed", json!({"input_id":"input"})),
        );
        fact(
            wire,
            event(
                12,
                "ask",
                "step",
                "tool-call",
                json!({"turn_id":"turn","request_id":"capability","calls":[{"id":"question","name":"ask_user","input":ask_user_input(&daemon_shapes)}]}),
            ),
        );
        let answer = wire.read("session.question.respond");
        assert_eq!(
            answer["params"]["answers"],
            json!([{"questionId":"choice0","selected":[],"custom":"typed answer"}]),
            "{name}"
        );
        wire.reply(&answer, json!({}));
        fact(
            wire,
            event(
                13,
                "result",
                "step",
                "tool-result",
                json!({"turn_id":"turn","request_id":"capability","call_event_id":"ask","results":[{"call_id":"question","result":{"content":"settled"}}]}),
            ),
        );
        fact(
            wire,
            event(
                14,
                "end",
                "turn",
                "end",
                json!({"turn_id":"turn","status":"completed","reason":"end_turn"}),
            ),
        );
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.send(1, "initialize", initialize);
    let initialized = peer.response(1);
    assert!(initialized.get("error").is_none(), "{name}: {initialized}");
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    peer.response(2);
    peer.send(
        3,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"ask"}]}),
    );
    loop {
        let frame = peer.frame();
        match frame["method"].as_str() {
            Some("elicitation/create") => {
                assert_property_order(&peer.received, &shapes);
                let expected = if lody {
                    lody_question_form("capability", &shapes)
                } else {
                    question_form("capability", &shapes)
                };
                assert_eq!(frame["params"], expected, "{name}: {frame}");
                peer.answer(
                    &frame,
                    json!({"action":"accept","content":{"custom0":"typed answer"}}),
                );
            }
            Some("session/update") => peer.updates.push(frame),
            Some("$/cancel_request") => {}
            _ => {
                assert_eq!(frame["id"], 3, "{name}: {frame}");
                assert_eq!(frame["result"]["stopReason"], "end_turn", "{name}: {frame}");
                break;
            }
        }
    }
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_reads_the_lody_elicitation_declaration_from_each_handshake_shape() {
    for (name, initialize, lody) in [
        (
            "a v2 handshake declares it at the top level",
            json!({
                "protocolVersion":2,
                "info":{"name":"Lody","version":"0.125.1"},
                "capabilities":{"elicitation":{"form":{}},"_meta":{"lody":{"elicitation":{"version":1}}}},
                "clientCapabilities":{"elicitation":{"form":{}}}
            }),
            true,
        ),
        (
            "a dotted key alone declares it",
            json!({
                "protocolVersion":1,
                "clientCapabilities":{"elicitation":{"form":{}},"_meta":{"ai.lody/elicitation":{"version":1}}}
            }),
            true,
        ),
        (
            "a plain form capability does not",
            json!({
                "protocolVersion":1,
                "clientCapabilities":{"elicitation":{"form":{}}}
            }),
            false,
        ),
    ] {
        run_lody_handshake_question(name, initialize, lody);
    }
}

#[test]
fn acp_stdio_links_lody_custom_answers_to_their_questions() {
    let home = Home::new();
    let cases = lody_cases();
    let daemon_cases = cases.clone();
    let daemon = home.daemon(move |wire| {
        wire.hello(&[METHODS, &["session.methods"]].concat());
        wire.created();
        let attach = wire.read("session.attach");
        wire.reply(&attach, json!({}));
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        let methods = wire.read("session.methods");
        wire.reply(
            &methods,
            json!({"methods":[{"name":"session.question.respond","mutating":true}]}),
        );
        let submit = wire.read("session.submit");
        wire.reply(
            &submit,
            json!({"event":event(9,"input","input","message",json!({"submission_id":submit["params"]["submissionId"],"user":submit["params"]["user"],"mode":"queue"}))}),
        );
        let fact = |wire: &mut Wire, value: Value| {
            wire.notice(
                "session.event",
                json!({"sessionId":"session","branchId":"main","event":value}),
            )
        };
        fact(
            wire,
            event(10, "start", "turn", "start", json!({"turn_id":"turn"})),
        );
        fact(
            wire,
            event(11, "consumed", "input", "consumed", json!({"input_id":"input"})),
        );
        for (index, case) in daemon_cases.iter().enumerate() {
            let sequence = 12 + index as u64 * 2;
            let ask = format!("ask-{index}");
            fact(
                wire,
                event(
                    sequence,
                    &ask,
                    "step",
                    "tool-call",
                    json!({"turn_id":"turn","request_id":case.request,"calls":[{"id":"question","name":"ask_user","input":ask_user_input(&case.shapes)}]}),
                ),
            );
            let answer = wire.read("session.question.respond");
            assert_eq!(answer["params"]["requestId"], case.request);
            match &case.answers {
                Some(answers) => assert_eq!(answer["params"]["answers"], *answers),
                None => assert_eq!(answer["params"]["declined"], true),
            }
            wire.reply(&answer, json!({}));
            fact(
                wire,
                event(
                    sequence + 1,
                    &format!("result-{index}"),
                    "step",
                    "tool-result",
                    json!({"turn_id":"turn","request_id":case.request,"call_event_id":ask,"results":[{"call_id":"question","result":{"content":"settled"}}]}),
                ),
            );
        }
        fact(
            wire,
            event(
                12 + daemon_cases.len() as u64 * 2,
                "end",
                "turn",
                "end",
                json!({"turn_id":"turn","status":"completed","reason":"end_turn"}),
            ),
        );
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.send(
        1,
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{"elicitation":{"form":{}},"_meta":{"lody":{"elicitation":{"version":1}}}}}),
    );
    peer.response(1);
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    peer.response(2);
    peer.send(
        3,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"ask"}]}),
    );
    let mut answered = 0;
    loop {
        let frame = peer.frame();
        match frame["method"].as_str() {
            Some("elicitation/create") => {
                let case = &cases[answered];
                assert_property_order(&peer.received, &case.shapes);
                assert_eq!(
                    frame["params"],
                    lody_question_form(case.request, &case.shapes),
                    "{frame}"
                );
                let result = match &case.content {
                    Some(content) => json!({"action":"accept","content":content}),
                    None => json!({"action":"cancel"}),
                };
                peer.answer(&frame, result);
                answered += 1;
            }
            Some("session/update") => peer.updates.push(frame),
            Some("$/cancel_request") => {}
            _ => {
                assert_eq!(frame["id"], 3, "{frame}");
                assert_eq!(frame["result"]["stopReason"], "end_turn", "{frame}");
                break;
            }
        }
    }
    assert_eq!(answered, cases.len());
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_creates_a_session_with_the_native_provider_selection() {
    let home = Home::new();
    let cwd = fs::canonicalize(&home.0).unwrap();
    let daemon = home.daemon(move |wire| {
        let mut methods = METHODS.to_vec();
        methods.extend(["account.providers", "provider.selection"]);
        wire.hello(&methods);
        let providers = wire.read("account.providers");
        wire.reply(&providers, json!([{"providerId":"selected-managed","displayName":"Selected","loginMethods":["browser"]}]));
        let status = wire.read("account.status");
        wire.reply(&status, json!({"account":null}));
        for authenticated in [false, true] {
            let selection = wire.read("provider.selection");
            assert_eq!(selection["params"], json!({"cwd":cwd}));
            wire.reply(&selection, json!({"selection":{"provider_id":"selected-managed","model_id":"selected-model","version":1}}));
            let status = wire.read("account.status");
            assert_eq!(status["params"]["providerId"], "selected-managed");
            wire.reply(&status, json!({"account":authenticated.then(|| json!({"displayName":"fixture"}))}));
        }
        let created = wire.created();
        assert_eq!(created["params"]["cwd"], json!(cwd));
        let attach = wire.read("session.attach");
        wire.reply(&attach, json!({}));
        let history = wire.read("session.history");
        wire.reply(&history, json!({"events":[],"through":8,"nextAfter":8,"done":true}));
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    let rejected = peer.response(2);
    assert_eq!(rejected["error"]["code"], -32000, "{rejected}");
    assert_eq!(
        rejected["error"]["message"],
        "Authentication required for the selected provider"
    );
    peer.send(3, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert_eq!(peer.response(3)["result"]["sessionId"], "session");
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_discovers_managed_auth_without_starting_an_existing_login() {
    for (capabilities, terminal_available) in [
        (json!({"auth":{"terminal":true}}), true),
        (json!({"_meta":{"terminal-auth":true}}), true),
        (
            json!({"auth":{"terminal":false},"_meta":{"terminal-auth":true}}),
            true,
        ),
        (json!({"auth":{"terminal":false}}), false),
        (json!({}), false),
        (json!({"terminal":true}), false),
        (json!({"_meta":{"terminal-auth":"true"}}), false),
    ] {
        let home = Home::new();
        let daemon = home.daemon(move |wire| {
        let mut methods = METHODS.to_vec(); methods.push("account.providers"); wire.hello(&methods);
        let providers = wire.read("account.providers");
        wire.reply(&providers,json!([{"providerId":"managed-fixture","displayName":"Fixture","loginMethods":["browser","device"]}]));
        let status = wire.read("account.status"); wire.reply(&status,json!({"account":{"displayName":"fixture"}}));
        if !terminal_available {
            let status = wire.read("account.status"); wire.reply(&status,json!({"account":{"displayName":"fixture"}}));
        }
        detached_eof(wire);
    });
        let mut peer = Peer::start(&home);
        peer.send(
            1,
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":capabilities}),
        );
        let initialized = peer.response(1);
        let methods = initialized["result"]["authMethods"].as_array().unwrap();
        assert_eq!(methods.len(), 1, "{initialized}");
        let method = &methods[0];
        let (flow, handler) = if terminal_available {
            ("device", "terminal")
        } else {
            ("browser", "agent")
        };
        let id: Value = serde_json::from_str(method["id"].as_str().unwrap()).unwrap();
        assert_eq!(id, json!(["dim", "managed-fixture", flow, handler]));
        if terminal_available {
            assert_eq!(method["type"], "terminal");
            let args = method["args"].as_array().unwrap();
            assert_eq!(
                &args[args.len() - 2..],
                &[json!("--auth-setup"), method["id"].clone()]
            );
        } else {
            assert!(method.get("type").is_none());
            assert!(method.get("args").is_none());
        }
        peer.send(2, "authenticate", json!({"methodId":method["id"]}));
        let response = peer.response(2);
        if terminal_available {
            assert_eq!(response["error"]["code"], -32602, "{response}");
        } else {
            assert_eq!(response["result"], json!({}), "{response}");
        }
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn acp_terminal_auth_helper_rediscovers_the_method_and_uses_the_same_home() {
    for directory in [Some("https://fixture.invalid/directory"), None] {
        let expected_directory = directory.unwrap_or("https://dimagent.com");
        let home = Home::new();
        let app_server = home.0.join("dim-app-server");
        fs::write(&app_server, "").unwrap();
        let endpoint = home.0.join("rust/daemon.sock");
        let listener = UnixListener::bind(&endpoint).unwrap();
        fs::set_permissions(&endpoint, fs::Permissions::from_mode(0o600)).unwrap();
        let daemon = thread::spawn(move || {
            let providers = |wire: &mut Wire| {
                let request = wire.read("account.providers");
                wire.reply(
                &request,
                json!([{"providerId":"fixture","displayName":"Fixture","loginMethods":["device"]}]),
            );
            };
            let mut wire = accept_native(&listener);
            let mut methods = METHODS.to_vec();
            methods.extend([
                "account.providers",
                "provider.management",
                "provider.management.list",
                "account.login.begin",
                "provider.refresh",
            ]);
            wire.hello(&methods);
            providers(&mut wire);
            let status = wire.read("account.status");
            wire.reply(&status, json!({"account":null}));
            detached_eof(&mut wire);
            drop(wire);
            let mut wire = accept_native(&listener);
            wire.hello(&methods);
            providers(&mut wire);
            let listed = wire.read("provider.management.list");
            wire.reply(
                &listed,
                json!({"providers":[{"providerId":"fixture","displayName":"Fixture","account":{"namespace":"account","loginMethods":["device"]}}]}),
            );
            let begin = wire.read("account.login.begin");
            assert_eq!(begin["params"]["providerId"], "fixture");
            assert_eq!(begin["params"]["directory"], expected_directory);
            wire.reply(&begin,json!({"attemptId":"terminal-attempt","verificationUri":"https://fixture.invalid/device","userCode":"FIXTURE-CODE"}));
            let status = wire.read("account.login.status");
            assert_eq!(status["params"]["attemptId"], "terminal-attempt");
            wire.reply(&status, json!({"status":"completed"}));
            let refresh = wire.read("provider.refresh");
            assert_eq!(refresh["params"], json!({"providerId":"fixture"}));
            wire.reply(&refresh, json!({"version":1,"models":[]}));
            detached_eof(&mut wire);
        });
        let mut command = home.command();
        command.env("DIMCODE_NPM_PACKAGE", "dimagent").args([
            "acp",
            "--redirect-uri",
            "http://localhost:54322/auth/callback",
            "--server",
            app_server.to_str().unwrap(),
        ]);
        if let Some(directory) = directory {
            command.args(["--directory", directory]);
        }
        let mut peer = Peer::spawn(&mut command);
        peer.send(
            1,
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":{"_meta":{"terminal-auth":true}}}),
        );
        let initialized = peer.response(1);
        let method = initialized["result"]["authMethods"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let args: Vec<String> =
            serde_json::from_value(initialized["result"]["authMethods"][0]["args"].clone())
                .unwrap();
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--directory", expected_directory])
        );
        assert_eq!(&args[args.len() - 2..], ["--auth-setup", &method]);
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--redirect-uri", "http://localhost:54322/auth/callback"])
        );
        let server = fs::canonicalize(&app_server).unwrap();
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--server", server.to_str().unwrap()])
        );
        peer.close();
        let result = Command::new(env!("CARGO_BIN_EXE_dimcode"))
            .env_remove("DIMCODE_HOME")
            .env("DIMCODE_NPM_PACKAGE", "dimcode")
            .current_dir(&home.0)
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(String::from_utf8_lossy(&result.stdout).contains("Signed in."));
        daemon.join().unwrap();
    }
}

fn effort(value: &Value) -> &Value {
    value["result"]["configOptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|option| option["id"] == "effort")
        .unwrap_or_else(|| panic!("no effort option: {value}"))
}

fn configured(id: &str, sequence: u64, preferences: Value) -> Value {
    let mut event = configured_event(sequence, "model", preferences);
    event["id"] = json!(id);
    event["data"]["capability_snapshot"] =
        declaration(json!({"supported":true,"effortOptions":["low","high"]}));
    event
}

fn declaration(reasoning: Value) -> Value {
    let mut capabilities = dim_agent_types::ModelCapabilities::with_limits(64_000, 2_048);
    capabilities.reasoning = !reasoning.is_null();
    let mut snapshot =
        json!({"target":{"providerId":"test","modelId":"model"},"capabilities":capabilities});
    if !reasoning.is_null() {
        snapshot["reasoning"] = reasoning;
    }
    snapshot
}

#[test]
fn acp_stdio_advertises_effort_from_the_adopted_configuration() {
    for (reasoning, preferences, expected) in [
        (
            json!({"supported":true,"effort":"medium","effortOptions":["low","medium","high"]}),
            json!({"reasoningEffort":"medium"}),
            Some(("medium", 4)),
        ),
        (
            json!({"supported":true,"effort":"xhigh","effortOptions":["low","medium","high"]}),
            json!({}),
            Some(("provider-default", 4)),
        ),
        (
            json!({"supported":true,"effortOptions":["low","medium","high"]}),
            json!({"reasoningEffort":"minimal"}),
            Some(("minimal", 5)),
        ),
        (json!(null), json!({}), None),
    ] {
        let home = Home::new();
        let declaration = declaration(reasoning);
        let daemon = home.daemon(move |wire| {
            let mut methods = METHODS.to_vec();
            methods.extend([
                "session.methods",
                "provider.models.query",
                "session.model.update",
            ]);
            wire.hello(&methods);
            wire.created();
            let attach = wire.read("session.attach");
            let mut record = attach_record(&attach);
            record["capabilitySnapshot"] = declaration;
            if !preferences
                .as_object()
                .is_some_and(|value| value.is_empty())
            {
                record["modelPreferences"] = preferences;
            }
            wire.reply(&attach, record);
            let history = wire.read("session.history");
            wire.reply(
                &history,
                json!({"events":[],"through":8,"nextAfter":8,"done":true}),
            );
            let methods = wire.read("session.methods");
            wire.reply(
                &methods,
                json!({"methods":[{"name":"session.model.update","mutating":true}]}),
            );

            let catalog = wire.read("provider.models.query");
            wire.reply(
                &catalog,
                json!({"models":[{"providerId":"test","model":{"id":"model","name":"Model"}}],"next":null}),
            );
            detached_eof(wire);
        });
        let mut peer = Peer::start(&home);
        peer.initialize();
        peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
        let created = peer.response(2);
        let option = created["result"]["configOptions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|option| option["id"] == "effort");
        let Some((current, count)) = expected else {
            assert!(option.is_none(), "{created}");
            peer.close();
            daemon.join().unwrap();
            continue;
        };
        let option = option.unwrap_or_else(|| panic!("no effort option: {created}"));
        assert_eq!(option["category"], "thought_level", "{option}");
        assert_eq!(option["currentValue"], current, "{option}");
        let values: Vec<&str> = option["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|choice| choice["value"].as_str().unwrap())
            .collect();
        assert_eq!(values.len(), count, "{option}");
        assert_eq!(values[0], "provider-default", "{option}");
        if current == "minimal" {
            assert!(values.contains(&"minimal"), "{option}");
            peer.send(
                3,
                "session/set_config_option",
                json!({"sessionId":"session","configId":"effort","value":"minimal"}),
            );
            let refused = peer.response(3);
            assert_eq!(refused["error"]["code"], -32602, "{refused}");
        }
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn acp_stdio_model_choices_keep_the_catalog_provider_and_adopted_result() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        let mut methods = METHODS.to_vec(); methods.extend(["session.methods","provider.models.query"]); wire.hello(&methods);
        wire.created();
        let attach = wire.read("session.attach"); wire.reply(&attach,json!({"sequence":8,"model":{"providerId":"provider/with/slashes","modelId":"native/model"}}));
        let history = wire.read("session.history");
        wire.reply(&history,json!({"events":[event(8,"configured","context","configured",json!({"provider_id":"provider/with/slashes","model_id":"native/model"}))],"through":8,"nextAfter":8,"done":true}));
        let methods = wire.read("session.methods"); wire.reply(&methods,json!({"methods":[{"name":"session.model.update","mutating":true}]}));
        let catalog = |wire: &mut Wire| {

            let read = wire.read("provider.models.query");
            assert_eq!(read["params"]["selectableOnly"],true);
            wire.reply(&read,json!({"models":[],"next":{"providerId":"provider/with/slashes","modelId":"hidden"}}));
            let read = wire.read("provider.models.query");
            assert_eq!(read["params"],json!({"selectableOnly":true,"limit":128,"after":{"providerId":"provider/with/slashes","modelId":"hidden"}}));
            wire.reply(&read,json!({"models":[{"providerId":"provider/with/slashes","model":{"id":"native/model","name":"First"}},{"providerId":"provider/with/slashes","model":{"id":"next/model","name":"Next"}}],"next":null}));
        };
        catalog(wire);
        let update = wire.read("session.model.update");
        assert_eq!(update["params"]["providerId"],"provider/with/slashes");
        assert_eq!(update["params"]["modelId"],"next/model");
        wire.reply(&update,json!({"outcome":"adopted","model":{"providerId":"provider/with/slashes","modelId":"next/model"}}));
        catalog(wire);
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    let created = peer.response(2);
    assert_eq!(
        created["result"]["configOptions"][0]["currentValue"], "native/model",
        "{created}"
    );
    peer.send(
        3,
        "session/set_config_option",
        json!({"sessionId":"session","configId":"model","value":"next/model"}),
    );
    assert_eq!(
        peer.response(3)["result"]["configOptions"][0]["currentValue"],
        "next/model"
    );
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_sets_effort_through_the_adopted_model_without_saving_a_preference() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        let mut methods = METHODS.to_vec();
        methods.extend([
            "session.methods",
            "provider.models.query",
            "session.model.update",
        ]);
        wire.hello(&methods);
        wire.created();
        let attach = wire.read("session.attach");
        let mut record = attach_record(&attach);
        record["capabilitySnapshot"] =
            declaration(json!({"supported":true,"effortOptions":["low","high"]}));
        wire.reply(&attach, record);
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        let methods = wire.read("session.methods");
        wire.reply(
            &methods,
            json!({"methods":[{"name":"session.model.update","mutating":true}]}),
        );

        let catalog = wire.read("provider.models.query");
        wire.reply(
            &catalog,
            json!({"models":[{"providerId":"test","model":{"id":"model","name":"Model"}}],"next":null}),
        );
        let update = wire.read("session.model.update");
        assert_eq!(
            update["params"],
            json!({"sessionId":"session","branchId":"main",
                "modelPreferences":{"reasoningEffort":"high"}})
        );
        wire.notice(
            "session.event",
            json!({"sessionId":"session","branchId":"main",
                "event":configured("configured-9", 9, json!({"reasoningEffort":"high"}))}),
        );
        wire.reply(
            &update,
            json!({"outcome":"adopted","model":{"providerId":"test","modelId":"model"}}),
        );
        let cleared = wire.read("session.model.update");
        assert_eq!(
            cleared["params"],
            json!({"sessionId":"session","branchId":"main",
                "modelPreferences":{"reasoningEffort":{"action":"clear"}}})
        );
        wire.notice(
            "session.event",
            json!({"sessionId":"session","branchId":"main",
                "event":configured("configured-10", 10, json!({}))}),
        );
        wire.reply(
            &cleared,
            json!({"outcome":"adopted","model":{"providerId":"test","modelId":"model"}}),
        );
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    peer.response(2);
    peer.send(
        3,
        "session/set_config_option",
        json!({"sessionId":"session","configId":"effort","value":"high"}),
    );
    let set = peer.response(3);
    assert_eq!(effort(&set)["currentValue"], "high", "{set}");
    peer.send(
        4,
        "session/set_config_option",
        json!({"sessionId":"session","configId":"effort","value":"provider-default"}),
    );
    let cleared = peer.response(4);
    assert_eq!(
        effort(&cleared)["currentValue"],
        "provider-default",
        "{cleared}"
    );
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_keeps_the_adopted_effort_when_a_clear_changes_nothing() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        let mut methods = METHODS.to_vec();
        methods.extend([
            "session.methods",
            "provider.models.query",
            "session.model.update",
        ]);
        wire.hello(&methods);
        wire.created();
        let attach = wire.read("session.attach");
        let mut record = attach_record(&attach);
        record["capabilitySnapshot"] = declaration(
            json!({"supported":true,"effort":"medium","effortOptions":["low","medium","high"]}),
        );
        record["modelPreferences"] = json!({"reasoningEffort":"medium"});
        wire.reply(&attach, record);
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        let methods = wire.read("session.methods");
        wire.reply(
            &methods,
            json!({"methods":[{"name":"session.model.update","mutating":true}]}),
        );

        let catalog = wire.read("provider.models.query");
        wire.reply(
            &catalog,
            json!({"models":[{"providerId":"test","model":{"id":"model","name":"Model"}}],"next":null}),
        );
        let cleared = wire.read("session.model.update");
        assert_eq!(
            cleared["params"],
            json!({"sessionId":"session","branchId":"main",
                "modelPreferences":{"reasoningEffort":{"action":"clear"}}})
        );
        wire.reply(
            &cleared,
            json!({"outcome":"unchanged","model":{"providerId":"test","modelId":"model"}}),
        );
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    peer.response(2);
    peer.send(
        3,
        "session/set_config_option",
        json!({"sessionId":"session","configId":"effort","value":"provider-default"}),
    );
    let cleared = peer.response(3);
    assert_eq!(effort(&cleared)["currentValue"], "medium", "{cleared}");
    let update = peer.frame();
    assert_eq!(update["method"], "session/update", "{update}");
    let option = update["params"]["update"]["configOptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|option| option["id"] == "effort")
        .unwrap();
    assert_eq!(option["currentValue"], "medium", "{option}");
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_reports_an_adopted_clear_from_the_fact_that_precedes_the_reply() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        let mut methods = METHODS.to_vec();
        methods.extend([
            "session.methods",
            "provider.models.query",
            "session.model.update",
        ]);
        wire.hello(&methods);
        wire.created();
        let attach = wire.read("session.attach");
        let mut record = attach_record(&attach);
        record["capabilitySnapshot"] =
            declaration(json!({"supported":true,"effortOptions":["low","medium","high"]}));
        wire.reply(&attach, record);
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        let methods = wire.read("session.methods");
        wire.reply(
            &methods,
            json!({"methods":[{"name":"session.model.update","mutating":true}]}),
        );

        let catalog = wire.read("provider.models.query");
        wire.reply(
            &catalog,
            json!({"models":[{"providerId":"test","model":{"id":"model","name":"Model"}}],"next":null}),
        );
        let cleared = wire.read("session.model.update");
        wire.notice(
            "session.event",
            json!({"sessionId":"session","branchId":"main",
                "event":configured("configured-9", 9, json!({"reasoningEffort":"medium"}))}),
        );
        wire.reply(
            &cleared,
            json!({"outcome":"adopted","model":{"providerId":"test","modelId":"model"}}),
        );
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    peer.response(2);
    peer.send(
        3,
        "session/set_config_option",
        json!({"sessionId":"session","configId":"effort","value":"provider-default"}),
    );
    let cleared = peer.response(3);
    assert_eq!(effort(&cleared)["currentValue"], "medium", "{cleared}");
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_model_switch_replaces_effort_choices_and_refuses_a_missing_value() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        let mut methods = METHODS.to_vec();
        methods.extend(["session.methods", "provider.models.query", "session.model.update"]);
        wire.hello(&methods);
        wire.created();
        let attach = wire.read("session.attach");
        let mut record = attach_record(&attach);
        record["capabilitySnapshot"] =
            declaration(json!({"supported":true,"effortOptions":["low","high"]}));
        record["modelPreferences"] = json!({"reasoningEffort":"high"});
        wire.reply(&attach, record);
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        let methods = wire.read("session.methods");
        wire.reply(
            &methods,
            json!({"methods":[{"name":"session.model.update","mutating":true}]}),
        );

        let catalog = wire.read("provider.models.query");
        wire.reply(&catalog,json!({"models":[{"providerId":"test","model":{"id":"model","name":"Model"}},{"providerId":"test","model":{"id":"other","name":"Other"}}],"next":null}));
        let update = wire.read("session.model.update");
        assert_eq!(update["params"]["modelId"], "other");
        wire.reply(
            &update,
            json!({"outcome":"adopted","model":{"providerId":"test","modelId":"other"}}),
        );
        let mut event = configured_event(9, "other", json!({}));
        event["data"]["capability_snapshot"] =
            declaration(json!({"supported":true,"effortOptions":["minimal","max"]}));
        wire.notice(
            "session.event",
            json!({"sessionId":"session","branchId":"main","event":event}),
        );

        let catalog = wire.read("provider.models.query");
        wire.reply(&catalog,json!({"models":[{"providerId":"test","model":{"id":"model","name":"Model"}},{"providerId":"test","model":{"id":"other","name":"Other"}}],"next":null}));
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    peer.response(2);
    peer.send(
        3,
        "session/set_config_option",
        json!({"sessionId":"session","configId":"model","value":"other"}),
    );
    peer.response(3);
    let update = peer
        .updates
        .iter()
        .find(|frame| {
            frame["params"]["update"]["configOptions"]
                .as_array()
                .is_some_and(|options| options.iter().any(|option| option["id"] == "effort"))
        })
        .unwrap_or_else(|| panic!("no effort option update: {}", peer.updates.len()));
    let option = update["params"]["update"]["configOptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|option| option["id"] == "effort")
        .unwrap();
    assert_eq!(option["currentValue"], "provider-default", "{option}");
    let choices: Vec<&str> = option["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|choice| choice["value"].as_str().unwrap())
        .collect();
    assert_eq!(choices, ["provider-default", "minimal", "max"], "{option}");
    peer.send(
        4,
        "session/set_config_option",
        json!({"sessionId":"session","configId":"effort","value":"high"}),
    );
    let refused = peer.response(4);
    assert_eq!(refused["error"]["code"], -32602, "{refused}");
    peer.close();
    daemon.join().unwrap();
}

fn catalog_model(provider: &str, id: &str, declared: bool, reasoning: Value) -> Value {
    let mut model = json!({
        "id": id,
        "name": format!("Model {id}"),
        "capabilities": {"reasoning": declared}
    });
    if !reasoning.is_null() {
        model["metadata"] = json!({"reasoning": reasoning});
    }
    json!({"providerId": provider, "model": model})
}

fn lody_catalog() -> Value {
    let mut undeclared = catalog_model(
        "test",
        "undeclared",
        true,
        json!({"supported":true,"effortOptions":["x"]}),
    );
    undeclared["model"]
        .as_object_mut()
        .unwrap()
        .remove("capabilities");
    json!({"models":[
        catalog_model("test","model",true,json!({"supported":true,"effortOptions":["low","high"],"off":{"kind":"thinking_type","value":"disabled"}})),
        catalog_model("test","other",true,json!({"supported":true,"effortOptions":["minimal","max"]})),
        catalog_model("test","plain",true,json!({"supported":false})),
        catalog_model("test","closed",false,json!({"supported":true,"effortOptions":["low"]})),
        catalog_model("test","quiet",true,Value::Null),
        catalog_model("test","bare",false,Value::Null),
        undeclared,
        catalog_model("alpha","shared",true,json!({"supported":true,"effortOptions":["a"]})),
        catalog_model("beta","shared",true,json!({"supported":true,"effortOptions":["b"]})),
    ],"next":null})
}

fn declaration_for(model: &str, reasoning: Value) -> Value {
    let mut snapshot = declaration(reasoning);
    snapshot["target"]["modelId"] = json!(model);
    snapshot
}

fn config_option<'a>(response: &'a Value, id: &str) -> Option<&'a Value> {
    response["result"]["configOptions"]
        .as_array()?
        .iter()
        .find(|option| option["id"] == id)
}

fn declared_efforts(created: &Value, model: &str) -> Vec<String> {
    created["result"]["_meta"]["lody"]["modelCapabilities"]["models"][model]["effortValues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap().to_owned())
        .collect()
}

fn lody_model_capabilities() -> Value {
    json!({"lody":{"modelCapabilities":{"version":1,"models":{
        "model":{"effortValues":["provider-default","low","high","none"]},
        "other":{"effortValues":["provider-default","minimal","max"]},
        "plain":{"effortValues":[]},
        "closed":{"effortValues":[]},
        "bare":{"effortValues":[]}
    }}}})
}

#[test]
fn acp_stdio_lody_reports_every_model_effort_before_the_switch() {
    let home = Home::new();
    let cwd = fs::canonicalize(&home.0).unwrap();
    let request_cwd = cwd.to_str().unwrap().to_owned();
    let daemon = home.daemon(move |wire| {
        let mut methods = METHODS.to_vec();
        methods.extend([
            "session.methods",
            "provider.models.query",
            "session.model.update",
        ]);
        wire.hello(&methods);
        wire.created();
        let attached = |wire: &mut Wire| {
            let attach = wire.read("session.attach");
            let mut record = attach_record(&attach);
            record["capabilitySnapshot"] = declaration_for(
                "model",
                json!({"supported":true,"effortOptions":["low","high"],"off":{"kind":"thinking_type","value":"disabled"}}),
            );
            wire.reply(&attach, record);
        };
        let methods = |wire: &mut Wire| {
            let methods = wire.read("session.methods");
            wire.reply(
                &methods,
                json!({"methods":[{"name":"session.model.update","mutating":true}]}),
            );
        };
        let catalog = |wire: &mut Wire| {
            let catalog = wire.read("provider.models.query");
            wire.reply(&catalog, lody_catalog());
        };
        attached(wire);
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        methods(wire);
        catalog(wire);

        attached(wire);
        let history = wire.read("session.history");
        wire.reply(&history,json!({"events":[event(900,"saved","step","text",json!({"turn_id":"turn","request_id":"reply","delta":"saved"}))],"through":1000,"nextBefore":900,"nextAfter":900,"done":true}));
        methods(wire);
        catalog(wire);

        for (sequence, model, reasoning) in [
            (
                9,
                "other",
                json!({"supported":true,"effortOptions":["minimal","max"]}),
            ),
            (10, "plain", json!({"supported":false})),
            (
                11,
                "model",
                json!({"supported":true,"effortOptions":["low","high"],"off":{"kind":"thinking_type","value":"disabled"}}),
            ),
        ] {
            let update = wire.read("session.model.update");
            assert_eq!(update["params"]["modelId"], model, "{update}");
            let mut event = configured_event(sequence, model, json!({}));
            event["data"]["capability_snapshot"] = declaration_for(model, reasoning);
            wire.notice(
                "session.event",
                json!({"sessionId":"session","branchId":"main","event":event}),
            );
            wire.reply(
                &update,
                json!({"outcome":"adopted","model":{"providerId":"test","modelId":model}}),
            );
            catalog(wire);
        }
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.send(
        1,
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{"_meta":{"lody":{}}}}),
    );
    assert_eq!(peer.response(1)["result"]["protocolVersion"], 1);
    peer.send(2, "session/new", json!({"cwd":request_cwd,"mcpServers":[]}));
    let created = peer.response(2);
    assert_eq!(
        created["result"]["_meta"],
        lody_model_capabilities(),
        "{created}"
    );
    peer.send(
        3,
        "session/load",
        json!({"sessionId":"session","cwd":request_cwd,"mcpServers":[]}),
    );
    let loaded = peer.response(3);
    assert_eq!(
        loaded["result"]["_meta"]["dim/history"],
        json!({"through":1000,"before":900,"complete":false}),
        "{loaded}"
    );
    assert_eq!(
        loaded["result"]["_meta"]["lody"], created["result"]["_meta"]["lody"],
        "{loaded}"
    );
    peer.send(
        4,
        "session/resume",
        json!({"sessionId":"session","cwd":request_cwd,"mcpServers":[]}),
    );
    let resumed = peer.response(4);
    assert_eq!(
        resumed["result"]["_meta"], created["result"]["_meta"],
        "{resumed}"
    );
    for (request, model) in [(5, "other"), (6, "plain"), (7, "model")] {
        peer.send(
            request,
            "session/set_config_option",
            json!({"sessionId":"session","configId":"model","value":model}),
        );
        let switched = peer.response(request);
        assert!(switched.get("error").is_none(), "{switched}");
        let current = config_option(&switched, "model")
            .unwrap_or_else(|| panic!("no model option after the switch: {switched}"));
        assert_eq!(current["currentValue"], model, "{switched}");
        let declared = declared_efforts(&created, model);
        let Some(option) = config_option(&switched, "effort") else {
            assert!(
                declared.is_empty(),
                "the switch to {model} lost its effort option: {switched}"
            );
            continue;
        };
        assert!(
            !declared.is_empty(),
            "the switch to {model} gained an effort option: {switched}"
        );
        let values: Vec<String> = option["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|choice| choice["value"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(values, declared, "{switched}");
    }
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_keeps_session_replies_unchanged_without_the_lody_declaration_or_catalog() {
    for (lody, catalog, external) in [
        (false, true, false),
        (true, false, false),
        (true, true, true),
    ] {
        let home = Home::new();
        let daemon = home.daemon(move |wire| {
            let mut methods = METHODS.to_vec();
            methods.push("session.methods");
            if catalog {
                methods.extend(["provider.models.query", "session.model.update"]);
            }
            wire.hello(&methods);
            wire.created();
            for _ in 0..if external { 2 } else { 1 } {
                let attach = wire.read("session.attach");
                let mut record = attach_record(&attach);
                if external {
                    record["agentId"] = json!("external:codex");
                }
                wire.reply(&attach, record);
                let history = wire.read("session.history");
                wire.reply(
                    &history,
                    json!({"events":[],"through":8,"nextAfter":8,"done":true}),
                );
                let methods = wire.read("session.methods");
                wire.reply(
                    &methods,
                    if catalog {
                        json!({"methods":[{"name":"session.model.update","mutating":true}]})
                    } else {
                        json!({"methods":[]})
                    },
                );
                if catalog {
                    let catalog = wire.read("provider.models.query");
                    wire.reply(&catalog, lody_catalog());
                }
            }
            detached_eof(wire);
        });
        let mut peer = Peer::start(&home);
        if lody {
            peer.send(
                1,
                "initialize",
                json!({"protocolVersion":1,"clientCapabilities":{"_meta":{"lody":{}}}}),
            );
            assert_eq!(peer.response(1)["result"]["protocolVersion"], 1);
        } else {
            peer.initialize();
        }
        peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
        let created = peer.response(2);
        assert!(created.get("error").is_none(), "{created}");
        assert!(
            created["result"].get("_meta").is_none(),
            "lody={lody} catalog={catalog} external={external}: {created}"
        );
        if catalog {
            assert!(
                config_option(&created, "model")
                    .is_some_and(|option| option["currentValue"] == "model"),
                "lody={lody} catalog={catalog} external={external}: {created}"
            );
        }
        if external {
            peer.send(
                3,
                "session/load",
                json!({"sessionId":"session","cwd":home.0,"mcpServers":[]}),
            );
            let loaded = peer.response(3);
            assert!(loaded.get("error").is_none(), "{loaded}");
            assert!(
                loaded["result"].get("_meta").is_none(),
                "an external driven Session must not report catalog efforts: {loaded}"
            );
            assert!(
                config_option(&loaded, "model")
                    .is_some_and(|option| option["currentValue"] == "model"),
                "{loaded}"
            );
        }
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn acp_stdio_reads_the_lody_declaration_from_a_version_two_initialize() {
    for declared in [true, false] {
        let home = Home::new();
        let daemon = home.daemon(|wire| {
            let mut methods = METHODS.to_vec();
            methods.extend([
                "session.methods",
                "provider.models.query",
                "session.model.update",
            ]);
            wire.hello(&methods);
            wire.created();
            let attach = wire.read("session.attach");
            let mut record = attach_record(&attach);
            record["capabilitySnapshot"] =
                declaration(json!({"supported":true,"effortOptions":["low"]}));
            wire.reply(&attach, record);
            let history = wire.read("session.history");
            wire.reply(
                &history,
                json!({"events":[],"through":8,"nextAfter":8,"done":true}),
            );
            let methods = wire.read("session.methods");
            wire.reply(
                &methods,
                json!({"methods":[{"name":"session.model.update","mutating":true}]}),
            );
            let catalog = wire.read("provider.models.query");
            wire.reply(
                &catalog,
                json!({"models":[catalog_model("test","model",true,json!({"supported":true,"effortOptions":["low"]}))],"next":null}),
            );
            detached_eof(wire);
        });
        let mut peer = Peer::start(&home);
        let capabilities = if declared {
            json!({"_meta":{"lody":{}}})
        } else {
            json!({})
        };
        peer.send(1,"initialize",json!({"protocolVersion":2,"info":{"name":"lody","version":"0.125.1"},"clientCapabilities":{"_meta":{"lody":{"subagentEvents":{"version":1}}}},"capabilities":capabilities}));
        assert_eq!(peer.response(1)["result"]["protocolVersion"], 1);
        peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
        let created = peer.response(2);
        assert!(created.get("error").is_none(), "{created}");
        if declared {
            assert_eq!(
                created["result"]["_meta"],
                json!({"lody":{"modelCapabilities":{"version":1,"models":{
                    "model":{"effortValues":["provider-default","low"]}
                }}}}),
                "{created}"
            );
        } else {
            assert!(
                created["result"].get("_meta").is_none(),
                "the version 2 client capabilities are the effective declaration: {created}"
            );
        }
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn acp_stdio_lody_snapshots_background_lifecycle_and_terminal_fork_use_real_facts() {
    for version in [0, 2, 1] {
        lody_projection(version);
    }
}

fn lody_projection(version: u32) {
    let home = Home::new();
    let cwd = fs::canonicalize(&home.0).unwrap();
    let daemon = home.daemon(move |wire| {
        let mut methods = METHODS.to_vec(); methods.extend(["session.fork", "session.turn.get"]); wire.hello(&methods); wire.created();
        let attach = wire.read("session.attach"); wire.reply(&attach,json!({}));
        let read = wire.read("session.history"); wire.reply(&read,json!({"events":[],"through":8,"nextAfter":8,"done":true}));
        let facts = vec![
            event(9,"start","turn","start",json!({"turn_id":"turn"})),
            event(10,"request-a","collaboration","request",json!({"turn_id":"turn","request_id":"model","call_id":"a","target":{"kind":"member","agent_id":"member-agent","session_id":"member-session"},"prompt":"A"})),
            event(11,"delivery-a","collaboration","delivered",json!({"op_event_id":"request-a","status":"ok","agent_id":"member-agent","session_id":"member-session","input_event_id":"a-input"})),
            event(12,"result-a","collaboration","result",json!({"request_event_id":"request-a","agent_id":"member-agent","session_id":"member-session","text":"A done","status":"completed"})),
            event(13,"request-b","collaboration","request",json!({"turn_id":"turn","request_id":"model","call_id":"b","target":{"kind":"member","agent_id":"member-agent","session_id":"member-session"},"prompt":"B"})),
            event(14,"delivery-b","collaboration","delivered",json!({"op_event_id":"request-b","status":"ok","agent_id":"member-agent","session_id":"member-session","input_event_id":"b-input"})),
            event(15,"end","turn","end",json!({"turn_id":"turn","status":"completed","reason":"end_turn"})),
            event(16,"background","exec","started",json!({"turn_id":"turn","request_id":"model","call_id":"exec","task_id":"background","description":"Detached command","output_path":"fixture-output"})),
            event(17,"compacting","context","compaction-start",json!({"through":16,"trigger":"manual","strategy":"fixture"})),
            event(18,"compact-cancelled","context","compaction",json!({"through":16,"start":17,"status":"cancelled","reason":"Stopped by owner"})),
            event(19,"background-ended","exec","ended",json!({"task_id":"background","status":"cancelled","result":{"content":"Native command was cancelled","isError":true}})),
        ];
        for fact in &facts { wire.notice("session.event",json!({"sessionId":"session","branchId":"main","event":fact})); }
        let history = wire.read("session.history");
        assert_eq!(history["params"]["latestTurn"],true);
        assert_eq!(history["params"]["limit"],64);
        assert!(history["params"].get("after").is_none());
        wire.reply(&history,json!({"events":[facts[9],facts[10]],"through":19,"nextBefore":18,"nextAfter":19,"done":true}));
        let earlier=wire.read("session.history");
        assert_eq!(earlier["params"],json!({"sessionId":"session","branchId":"main","through":19,"before":18,"limit":2}));
        wire.reply(&earlier,json!({"events":[facts[7],facts[8]],"through":19,"nextBefore":16,"nextAfter":17,"done":true}));
        let list = wire.read("session.list"); wire.reply(&list,json!([{"sessionId":"session","cwd":cwd}]));
        let turn = wire.read("session.turn.get");
        assert_eq!(turn["params"]["turnId"],"turn");
        wire.reply(&turn,json!({"branchId":"main","through":19,"turn":{"turnId":"turn","sequence":15,"ended":true},"output":null}));
        let fork = wire.read("session.fork"); assert_eq!(fork["params"]["at"],15); wire.reply(&fork,json!({"sessionId":"forked","sequence":15}));
        let attach = wire.read("session.attach"); assert_eq!(attach["params"]["sessionId"],"forked"); wire.reply(&attach,json!({}));
        let history = wire.read("session.history"); wire.reply(&history,json!({"events":[],"through":15,"nextAfter":15,"done":true}));
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    let capabilities = if version == 0 {
        json!({})
    } else {
        json!({"_meta":{"lody":{"subagentEvents":{"version":version}}}})
    };
    peer.send(
        1,
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":capabilities}),
    );
    let initialize = peer.response(1);
    assert_eq!(
        initialize["result"]["agentCapabilities"]["_meta"]["lody"]["tasks"]["background"],
        true
    );
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    peer.response(2);
    peer.send(
        3,
        "_lody/session/history/read",
        json!({"sessionId":"session","version":1}),
    );
    assert_eq!(
        peer.response(3)["error"]["data"]["code"],
        "unsupported_history_version"
    );
    peer.send(
        30,
        "_lody/session/history/read",
        json!({"sessionId":"session","version":2}),
    );
    assert_eq!(
        peer.response(30)["result"],
        json!({"through":19,"before":18,"complete":false})
    );
    peer.send(
        31,
        "_lody/session/history/read",
        json!({"sessionId":"session","version":2,"through":19,"before":18,"limit":2}),
    );
    assert_eq!(
        peer.response(31)["result"],
        json!({"through":19,"before":16,"complete":false})
    );
    let snapshots: Vec<_> = peer
        .updates
        .iter()
        .filter(|frame| frame["method"] == "_lody/subagents/event")
        .collect();
    assert_eq!(
        snapshots.len(),
        if version == 1 { 5 } else { 0 },
        "replay cannot duplicate observed delegation transitions: {snapshots:?}"
    );
    if version == 1 {
        assert_ne!(
            snapshots[0]["params"]["runId"],
            snapshots[3]["params"]["runId"]
        );
        assert_eq!(
            snapshots[0]["params"]["snapshot"]["support"],
            json!({"stream":[],"progress":false,"outputRead":"none","cancel":false})
        );
        assert_eq!(snapshots[2]["params"]["snapshot"]["state"], "completed");
    }
    let task = peer
        .updates
        .iter()
        .find(|frame| frame["params"]["update"]["_meta"]["lody"]["task"]["status"] == "in_progress")
        .unwrap();
    assert_ne!(
        task["params"]["update"]["toolCallId"],
        task["params"]["update"]["_meta"]["lody"]["task"]["parentToolCallId"]
    );
    assert!(peer.updates.iter().any(
        |frame| frame["params"]["update"]["_meta"]["lody"]["activity"]["failureReason"]
            == "Cancelled: Stopped by owner"
    ));
    peer.send(4,"session/fork",json!({"sessionId":"session","cwd":home.0,"mcpServers":[{"type":"http","name":"client","url":"http://127.0.0.1:9/mcp","headers":[]}],"_meta":{"lody":{"forkAtTurn":{"version":1,"turnId":"turn"}}}}));
    assert_eq!(peer.response(4)["result"]["sessionId"], "forked");
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_sends_context_compaction_as_the_protocol_entity_only_when_declared() {
    for declared in [true, false] {
        let home = Home::new();
        let cwd = home.0.clone();
        let daemon = home.daemon(move |wire| {
            wire.hello(METHODS);
            wire.created();
            let attach = wire.read("session.attach");
            wire.reply(&attach, json!({}));
            let history = wire.read("session.history");
            wire.reply(
                &history,
                json!({"events":[],"through":8,"nextAfter":8,"done":true}),
            );
            let fact = |wire: &mut Wire, value: Value| {
                wire.notice(
                    "session.event",
                    json!({"sessionId":"session","branchId":"main","event":value}),
                )
            };
            let submit = wire.read("session.submit");
            let input = event(
                9,
                "input",
                "input",
                "message",
                json!({"submission_id":submit["params"]["submissionId"],"user":submit["params"]["user"],"mode":"queue"}),
            );
            wire.reply(&submit, json!({"event":input}));
            fact(wire, input);
            fact(wire, event(10, "start", "turn", "start", json!({"turn_id":"turn"})));
            fact(wire, event(11, "consumed", "input", "consumed", json!({"input_id":"input"})));
            fact(wire, event(12, "compacting", "context", "compaction-start", json!({"turn_id":"turn","through":11,"trigger":"manual","strategy":"summary"})));
            fact(wire, event(13, "compacted", "context", "compaction", json!({"turn_id":"turn","through":11,"start":12,"status":"failed","error":"summary unavailable"})));
            fact(wire, event(20, "cancel-start", "context", "compaction-start", json!({"turn_id":"turn","through":11,"trigger":"manual","strategy":"summary"})));
            fact(wire, event(21, "cancelled", "context", "compaction", json!({"turn_id":"turn","through":11,"start":20,"status":"cancelled","reason":"Stopped by user"})));
            fact(wire, event(30, "skip-start", "context", "compaction-start", json!({"turn_id":"turn","through":11,"trigger":"threshold","strategy":"summary"})));
            fact(wire, event(31, "skipped", "context", "compaction", json!({"turn_id":"turn","through":11,"start":30,"status":"skipped","reason":"insufficient history","diagnostics":{"reason":"manual","trigger":"manual","estimatedInputTokens":0.0,"entriesReplaced":0,"modelCallCount":0,"durationMs":0,"strategy":{"kind":"summary"}}})));
            fact(wire, event(40, "summary-start", "context", "compaction-start", json!({"turn_id":"turn","through":11,"trigger":"manual","strategy":"summary"})));
            fact(wire, event(41, "display", "display", "compaction", json!({"start":40,"strategy":"summary"})));
            fact(wire, event(50, "end", "turn", "end", json!({"turn_id":"turn","status":"completed","reason":"end_turn"})));
            if declared {
                let attach = wire.read("session.attach");
                assert_eq!(attach["params"]["expectedCwd"], json!(cwd));
                wire.reply(&attach, json!({}));
                let history = wire.read("session.history");
                wire.reply(
                    &history,
                    json!({"events":[
                        event(60,"replayed-start","context","compaction-start",json!({"through":11,"trigger":"manual","strategy":"summary"})),
                        event(70,"replayed-display","display","compaction",json!({"start":71,"strategy":"summary"}))
                    ],"through":71,"nextAfter":71,"done":true}),
                );
                fact(wire, event(72, "live-terminal", "context", "compaction", json!({"through":11,"start":60,"status":"cancelled","reason":"Stopped by user"})));
                fact(wire, event(73, "after", "step", "text", json!({"turn_id":"turn","request_id":"later","delta":"after"})));
            }
            detached_eof(wire);
        });
        let mut peer = Peer::start(&home);
        let capabilities = if declared {
            json!({"session":{"compaction":{}}})
        } else {
            json!({})
        };
        peer.send(
            1,
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":capabilities}),
        );
        assert_eq!(peer.response(1)["result"]["protocolVersion"], 1);
        peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
        peer.response(2);
        peer.send(
            3,
            "session/prompt",
            json!({"sessionId":"session","prompt":[{"type":"text","text":"Compact this"}]}),
        );
        assert_eq!(peer.response(3)["result"]["stopReason"], "end_turn");
        let compactions: Vec<_> = peer
            .updates
            .iter()
            .map(|frame| &frame["params"]["update"])
            .filter(|update| {
                update["sessionUpdate"] == "compaction_update"
                    || update["_meta"]["lody"]["activity"]["kind"] == "context_compaction"
            })
            .collect();
        let id = |start: u64| json!(["compaction", start]).to_string();
        if declared {
            let entity = |update: &&Value| {
                (
                    update["sessionUpdate"].clone(),
                    update["compactionId"].clone(),
                    update["status"].clone(),
                )
            };
            assert_eq!(
                compactions.iter().map(entity).collect::<Vec<_>>(),
                vec![
                    (
                        json!("compaction_update"),
                        json!(id(12)),
                        json!("in_progress")
                    ),
                    (json!("compaction_update"), json!(id(12)), json!("failed")),
                    (
                        json!("compaction_update"),
                        json!(id(20)),
                        json!("in_progress")
                    ),
                    (
                        json!("compaction_update"),
                        json!(id(20)),
                        json!("cancelled")
                    ),
                    (
                        json!("compaction_update"),
                        json!(id(30)),
                        json!("in_progress")
                    ),
                    (
                        json!("compaction_update"),
                        json!(id(30)),
                        json!("completed")
                    ),
                    (
                        json!("compaction_update"),
                        json!(id(40)),
                        json!("in_progress")
                    ),
                    (
                        json!("compaction_update"),
                        json!(id(40)),
                        json!("completed")
                    ),
                ],
                "each compaction is one entity under its own start: {compactions:?}"
            );
            assert_eq!(
                compactions[1]["error"], "summary unavailable",
                "the protocol's own error field carries the failure"
            );
            assert_eq!(
                compactions[3]["error"], "Cancelled: Stopped by user",
                "a cancellation keeps its own status and its real reason"
            );
            assert!(
                compactions[5].get("error").is_none(),
                "a skipped compaction ends as completed and states no error: {:?}",
                compactions[5]
            );
            assert_eq!(
                compactions[7]["status"], "completed",
                "the display summary closes the compaction its start opened"
            );
            assert!(
                !peer
                    .updates
                    .iter()
                    .any(|frame| frame["params"]["update"]["title"] == "Context compaction"),
                "a client that asked for the entity gets no compaction tool call"
            );

            peer.updates.clear();
            peer.send(
                4,
                "session/load",
                json!({"sessionId":"session","cwd":home.0,"mcpServers":[]}),
            );
            let loaded = peer.response(4);
            assert!(loaded.get("error").is_none(), "{loaded}");
            let replayed: Vec<_> = peer
                .updates
                .iter()
                .map(|frame| &frame["params"]["update"])
                .filter(|update| update["sessionUpdate"] == "compaction_update")
                .collect();
            assert_eq!(
                replayed
                    .iter()
                    .map(|update| (update["compactionId"].clone(), update["status"].clone(),))
                    .collect::<Vec<_>>(),
                vec![
                    (json!(id(60)), json!("in_progress")),
                    (json!(id(71)), json!("completed")),
                ],
                "a loaded session replays the compaction it kept: {replayed:?}"
            );
            let mut after = Vec::new();
            loop {
                let update = peer.frame()["params"]["update"].clone();
                if update["sessionUpdate"] == "agent_message_chunk" {
                    break;
                }
                after.push(update);
            }
            assert_eq!(
                after
                    .iter()
                    .map(|update| (
                        update["sessionUpdate"].clone(),
                        update["compactionId"].clone(),
                        update["status"].clone(),
                    ))
                    .collect::<Vec<_>>(),
                vec![(
                    json!("compaction_update"),
                    json!(id(60)),
                    json!("cancelled"),
                )],
                "a terminal fact after the replay patches the replayed start's entity, once: {after:?}"
            );
            assert_eq!(
                after[0]["error"], "Cancelled: Stopped by user",
                "the live terminal keeps its reason"
            );
        } else {
            assert_eq!(
                compactions
                    .iter()
                    .map(|update| (update["toolCallId"].clone(), update["status"].clone(),))
                    .collect::<Vec<_>>(),
                vec![
                    (json!(id(12)), json!("in_progress")),
                    (json!(id(12)), json!("failed")),
                    (json!(id(20)), json!("in_progress")),
                    (json!(id(20)), json!("failed")),
                    (json!(id(30)), json!("in_progress")),
                    (json!(id(30)), json!("completed")),
                    (json!(id(40)), json!("in_progress")),
                    (json!(id(40)), json!("completed")),
                ],
                "without the capability every compaction stays the tool call it was: {compactions:?}"
            );
            assert!(
                compactions[1]["content"][0]["content"]["text"]
                    .as_str()
                    .unwrap()
                    .contains("summary unavailable")
            );
            assert_eq!(
                compactions[3]["content"][0]["content"]["text"], "Cancelled: Stopped by user",
                "a cancelled compaction keeps its own reason"
            );
            assert_eq!(
                compactions[5]["content"][0]["content"]["text"], "Skipped: insufficient history",
                "the skipped reason is the text an undeclared client reads"
            );
            let automatic =
                |index: usize| compactions[index]["_meta"]["lody"]["activity"]["automatic"].clone();
            assert_eq!(
                (automatic(0), automatic(1)),
                (json!(false), json!(false)),
                "a manual compaction reports automatic false at its start and at its terminal"
            );
            assert_eq!(
                (automatic(4), automatic(5)),
                (json!(true), json!(true)),
                "a threshold compaction reports automatic true at its start and at its terminal"
            );
            assert!(
                !peer
                    .updates
                    .iter()
                    .any(|frame| frame["params"]["update"]["sessionUpdate"] == "compaction_update"),
                "a client that declared nothing must not receive the entity"
            );
        }
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn acp_stdio_initialize_names_every_capability_it_reports() {
    for mcp in [false, true] {
        let home = Home::new();
        let daemon = home.daemon(move |wire| {
            let mut methods = METHODS.to_vec();
            if mcp {
                methods.push("mcp.temporary.capabilities");
            }
            wire.hello(&methods);
            detached_eof(wire);
        });
        let mut peer = Peer::start(&home);
        peer.send(
            1,
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":{}}),
        );
        let result = peer.response(1)["result"].clone();
        let version = result["agentInfo"]["version"].as_str().unwrap().to_owned();
        assert!(
            version.starts_with(env!("CARGO_PKG_VERSION")),
            "the build reports its own version: {version}"
        );
        assert_eq!(
            result,
            json!({
                "protocolVersion":1,
                "agentInfo":{"name":"dimcode","version":version},
                "authMethods":[],
                "agentCapabilities":{
                    "loadSession":true,
                    "promptCapabilities":{"image":true,"audio":false,"embeddedContext":true},
                    "mcpCapabilities":{"http":mcp,"sse":mcp},
                    "sessionCapabilities":{"resume":{},"list":{},"close":{}},
                    "auth":{},
                    "_meta":{"lody":{
                        "compaction":{"version":1},
                        "tasks":{"version":1,"background":true},
                        "subagentEvents":{"version":1}
                    }}
                }
            }),
            "mcp={mcp}: the whole initialize result, field presence included"
        );
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn acp_stdio_lody_session_history_follows_the_client_declaration() {
    fn initialize(params: Value) -> Value {
        let home = Home::new();
        let daemon = home.daemon(|wire| {
            let mut methods = METHODS.to_vec();
            methods.extend(["session.fork", "session.turn.get"]);
            wire.hello(&methods);
            detached_eof(wire);
        });
        let mut peer = Peer::start(&home);
        peer.send(1, "initialize", params);
        let result = peer.response(1)["result"].clone();
        peer.close();
        daemon.join().unwrap();
        result
    }

    fn expected(result: &Value, history: bool, suggestions: bool) -> Value {
        let version = result["agentInfo"]["version"].as_str().unwrap();
        let mut lody = json!({
            "compaction":{"version":1},
            "tasks":{"version":1,"background":true},
            "subagentEvents":{"version":1},
            "forkAtTurn":{"version":1}
        });
        if suggestions {
            lody["promptSuggestions"] = json!({"version":1});
        }
        if history {
            lody["sessionHistory"] = json!({"version":2});
        }
        json!({
            "protocolVersion":1,
            "agentInfo":{"name":"dimcode","version":version},
            "authMethods":[],
            "agentCapabilities":{
                "loadSession":true,
                "promptCapabilities":{"image":true,"audio":false,"embeddedContext":true},
                "mcpCapabilities":{"http":false,"sse":false},
                "sessionCapabilities":{"resume":{},"list":{},"close":{},"fork":{}},
                "auth":{},
                "_meta":{"lody":lody}
            }
        })
    }

    let client = json!({
        "terminal":true,
        "plan":{},
        "auth":{"terminal":true},
        "session":{"configOptions":{"boolean":{}}},
        "fs":{"readTextFile":true,"writeTextFile":true},
        "elicitation":{"form":{}},
        "_meta":{"lody":{"elicitation":{"version":1,"answerNotes":true},"subagentEvents":{"version":1},"promptSuggestions":{"version":1}}}
    });
    let asking_client = {
        let mut client = client.clone();
        client["_meta"]["lody"]["sessionHistory"] = json!({"version":2});
        client
    };
    let capabilities = json!({
        "auth":{"terminal":{}},
        "elicitation":{"form":{}},
        "session":{"promptSuggestions":{},"commands":{"skill":{}}},
        "_meta":{
            "ai.lody/elicitation":{"version":1,"answerNotes":true},
            "ai.lody/prompt_suggestions":{"version":1},
            "lody":{"elicitation":{"version":1,"answerNotes":true},"subagentEvents":{"version":1},"promptSuggestions":{"version":1}}
        }
    });
    let asking_capabilities = {
        let mut capabilities = capabilities.clone();
        capabilities["_meta"]["lody"]["sessionHistory"] = json!({"version":2});
        capabilities
    };
    let mixed = |capabilities: Value, client: Value| {
        json!({
            "protocolVersion":2,
            "info":{"name":"lody","title":"Lody","version":"2.0.0"},
            "capabilities":capabilities,
            "clientCapabilities":client,
            "clientInfo":{"name":"lody","title":"Lody","version":"1"}
        })
    };
    for (case, params, history, suggestions) in [
        (
            "the released Lody session handshake",
            mixed(capabilities.clone(), client.clone()),
            false,
            true,
        ),
        (
            "the released Lody short-lived connection",
            json!({
                "protocolVersion":2,
                "info":{"name":"lody-session-archive","title":"Lody","version":"2.0.0"},
                "capabilities":{},
                "clientCapabilities":{"terminal":false,"fs":{"readTextFile":false,"writeTextFile":false}}
            }),
            false,
            false,
        ),
        (
            "a mixed handshake that asks in the v2 capabilities",
            mixed(asking_capabilities, client),
            true,
            true,
        ),
        (
            "a mixed handshake that asks only in the dropped v1 capabilities",
            mixed(capabilities, asking_client),
            false,
            true,
        ),
        (
            "a version one handshake that asks in its client capabilities",
            json!({
                "protocolVersion":1,
                "clientCapabilities":{"_meta":{"lody":{"subagentEvents":{"version":1},"sessionHistory":{"version":2}}}}
            }),
            true,
            false,
        ),
        (
            "a version one handshake that declares version one",
            json!({
                "protocolVersion":1,
                "clientCapabilities":{"_meta":{"lody":{"sessionHistory":{"version":1}}}}
            }),
            false,
            false,
        ),
    ] {
        let result = initialize(params);
        assert_eq!(
            result,
            expected(&result, history, suggestions),
            "{case}: the whole initialize result"
        );
    }
}

#[test]
fn acp_stdio_lody_startup_config_is_applied_before_creation_without_shared_writes() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        let mut methods = METHODS.to_vec();
        methods.extend(["provider.models.query", "session.fork", "session.turn.get"]);
        wire.hello(&methods);

        let catalog = wire.read("provider.models.query");
        wire.reply(
            &catalog,
            json!({"models":[{"providerId":"native-provider","model":{"id":"chosen","name":"Chosen"}}],"next":null}),
        );
        let create = wire.created();
        assert_eq!(
            create["params"]["model"],
            json!({"provider":"native-provider","modelId":"chosen"})
        );
        assert_eq!(
            create["params"]["permissionPolicy"],
            json!({"preset":"workspace-write"})
        );
        assert_eq!(create["params"]["modelPreferences"], json!({"reasoningEffort":"high"}));
        let attach = wire.read("session.attach");
        wire.reply(&attach, json!({}));
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2,"session/new",json!({"cwd":home.0,"mcpServers":[],"_meta":{"lody":{"sessionConfig":{"version":1,"modelId":"chosen","configOptionValues":{"model":"ignored","mode":"workspace-write","effort":"high"}}}}}));
    assert_eq!(peer.response(2)["result"]["sessionId"], "session");
    peer.send(3,"session/resume",json!({"sessionId":"session","cwd":home.0,"_meta":{"lody":{"sessionConfig":{"version":1,"configOptionValues":{"model":"chosen"}}}}}));
    assert_eq!(
        peer.response(3)["error"]["data"]["code"],
        "unsupported_control"
    );
    peer.send(4,"session/new",json!({"cwd":home.0,"mcpServers":[],"_meta":{"lody":{"sessionConfig":{"version":2,"configOptionValues":{}}}}}));
    assert!(peer.response(4).get("error").is_some());
    for (index, mode) in [json!(true), json!("unknown"), Value::Null]
        .into_iter()
        .enumerate()
    {
        let id = index as i64 + 5;
        peer.send(id,"session/new",json!({"cwd":home.0,"mcpServers":[],"_meta":{"lody":{"sessionConfig":{"version":1,"configOptionValues":{"mode":mode}}}}}));
        assert_eq!(peer.response(id)["error"]["code"], -32602);
    }
    for (index, method) in ["session/load", "session/resume", "session/fork"]
        .into_iter()
        .enumerate()
    {
        let id = index as i64 + 8;
        peer.send(id,method,json!({"sessionId":"session","cwd":home.0,"mcpServers":[],"_meta":{"lody":{"sessionConfig":{"version":1,"configOptionValues":{"mode":"workspace-write"}}}}}));
        let response = peer.response(id);
        assert_eq!(response["error"]["code"], -32602);
        assert_eq!(response["error"]["data"]["code"], "unsupported_control");
    }
    peer.send(11,"session/new",json!({"cwd":home.0,"mcpServers":[],"_meta":{"lody":{"sessionConfig":{"version":1,"configOptionValues":{"reasoning_effort":"high"}}}}}));
    let response = peer.response(11);
    assert_eq!(response["error"]["code"], -32602);
    assert_eq!(
        response["error"]["data"]["field"],
        "sessionConfig.configOptionValues.reasoning_effort"
    );
    assert!(
        response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("reasoning_effort")
    );
    for (index, field) in ["steer", "goalControl", "worktreeProject"]
        .into_iter()
        .enumerate()
    {
        let id = index as i64 + 12;
        peer.send(
            id,
            "session/new",
            json!({"cwd":home.0,"mcpServers":[],"_meta":{"lody":{field:{"version":1}}}}),
        );
        let response = peer.response(id);
        assert_eq!(response["error"]["code"], -32602);
        assert_eq!(response["error"]["data"]["field"], field);
    }
    peer.close();
    daemon.join().unwrap();
    for mode in ["read-only", "workspace-write", "full-access"] {
        let home = Home::new();
        let daemon = home.daemon(move |wire| {
            let mut methods = METHODS.to_vec();
            methods.extend(["session.permission.get", "session.permission.update"]);
            wire.hello(&methods);
            let create = wire.created();
            assert_eq!(create["params"]["permissionPolicy"], json!({"preset":mode}));
            assert!(create["params"].get("model").is_none());
            let attach = wire.read("session.attach");
            wire.reply(&attach, json!({}));
            let history = wire.read("session.history");
            wire.reply(
                &history,
                json!({"events":[],"through":8,"nextAfter":8,"done":true}),
            );
            let policy = wire.read("session.permission.get");
            wire.reply(
                &policy,
                json!({"version":1,"policy":create["params"]["permissionPolicy"]}),
            );
            detached_eof(wire);
        });
        let mut peer = Peer::start(&home);
        peer.initialize();
        peer.send(2,"session/new",json!({"cwd":home.0,"mcpServers":[],"_meta":{"lody":{"sessionConfig":{"version":1,"configOptionValues":{"mode":mode}}}}}));
        let response = peer.response(2);
        assert_eq!(response["result"]["sessionId"], "session", "{response}");
        assert_eq!(response["result"]["modes"]["currentModeId"], mode);
        let option = response["result"]["configOptions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|option| option["id"] == "mode")
            .unwrap();
        assert_eq!(option["currentValue"], mode);
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn acp_stdio_lody_config_round_trips_with_the_product_daemon() {
    let home = Home::new();
    let socket = home.0.join("rust/daemon.sock");
    let _daemon = OwnedDaemon(socket.clone());
    let ready = home.command().args(["mcp", "list"]).output().unwrap();
    assert!(
        ready.status.success(),
        "{}",
        String::from_utf8_lossy(&ready.stderr)
    );
    let stream = UnixStream::connect(socket).unwrap();
    stream.set_read_timeout(Some(PATIENCE)).unwrap();
    let mut native = Wire::new(stream);
    let mut next = 0;
    let mut call = |method: &str, params: Value| {
        next += 1;
        native.send(json!({"jsonrpc":"2.0","id":next,"method":method,"params":params}));
        loop {
            let mut line = String::new();
            assert_ne!(native.0.read_line(&mut line).unwrap(), 0);
            let reply: Value = serde_json::from_str(&line).unwrap();
            if reply["id"] == next {
                assert!(reply.get("result").is_some(), "{method}: {reply}");
                break reply["result"].clone();
            }
        }
    };
    call("hello", json!({"protocolVersion":4,"clientKind":"cli"}));
    let settings = call(
        "settings.read",
        json!({"source":"session-title","scope":"user"}),
    );
    call(
        "settings.update",
        json!({"source":"session-title","scope":"user","expectedRevision":settings["revision"],"document":{"enabled":false}}),
    );

    let endpoint = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = endpoint.local_addr().unwrap();
    let provider = "018ec73f-0000-7000-8000-000000000092";
    let mut capabilities = dim_agent_types::CatalogCapabilities::with_limits(32_000, 1024);
    capabilities.reasoning = true;
    let created_provider = call(
        "provider.create",
        json!({"providerId":provider,"displayName":"ACP effort fixture", "enabled":true,
        "connection":{"driverKind":"openai-compatible","baseUrl":format!("http://{address}/v1"),"auth":{"type":"anonymous"}},
        "models":[{"modelId":"acp-effort","displayName":"ACP effort","status":"active","capabilities":capabilities,
            "metadata":{"reasoning":{"supported":true,"effort":"medium","effortOptions":["low","medium","high"]}}}]}),
    );
    call(
        "provider.preferences.update",
        json!({"providerId":provider,"expectedVersion":created_provider["version"],"modelId":"acp-effort",
        "patch":{"reasoningEffort":{"action":"set","value":"low"}}}),
    );
    call(
        "provider.select",
        json!({"providerId":provider,"modelId":"acp-effort"}),
    );

    let mut peer = Peer::start(&home);
    peer.initialize();
    let config = |mode: &str, effort: &str| json!({"lody":{"sessionConfig":{"version":1,"modelId":"acp-effort","configOptionValues":{"mode":mode,"effort":effort}}}});
    let selected = config("workspace-write", "high");
    peer.send(
        2,
        "session/new",
        json!({"cwd":home.0,"mcpServers":[],"_meta":selected}),
    );
    let response = peer.response(2);
    assert_eq!(effort(&response)["currentValue"], "high");
    let source = response["result"]["sessionId"].as_str().unwrap();

    endpoint.set_nonblocking(true).unwrap();
    let model = thread::spawn(move || {
        let deadline = Instant::now() + PATIENCE;
        let stream = accepted(&endpoint, deadline).expect("no model request");
        stream.set_nonblocking(false).unwrap();
        let mut request = BufReader::new(stream);
        request.get_ref().set_read_timeout(Some(PATIENCE)).unwrap();
        let mut length = 0;
        loop {
            let mut line = String::new();
            assert_ne!(request.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; length];
        request.read_exact(&mut body).unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        let data = "data: {\"id\":\"fixture\",\"object\":\"chat.completion.chunk\",\"model\":\"acp-effort\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ACP_EFFORT_OK\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        write!(request.get_mut(), "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}", data.len()).unwrap();
        body
    });
    peer.send(
        3,
        "session/prompt",
        json!({"sessionId":source,"prompt":[{"type":"text","text":"check startup effort"}]}),
    );
    let reply = peer.response(3);
    assert_eq!(reply["result"]["stopReason"], "end_turn", "{reply}");
    let request = model.join().unwrap();
    assert_eq!(request["reasoning_effort"], "high", "{request}");
    let anchor = peer
        .updates
        .iter()
        .find_map(|frame| frame.pointer("/params/update/_meta/lody/turnId"))
        .unwrap()
        .clone();

    let mut reopen = Peer::start(&home);
    reopen.initialize();
    for (id, method) in [(2, "session/load"), (3, "session/resume")] {
        reopen.send(
            id,
            method,
            json!({"sessionId":source,"cwd":home.0,"mcpServers":[],"_meta":selected}),
        );
        let reply = reopen.response(id);
        assert_eq!(effort(&reply)["currentValue"], "high");
        assert_eq!(reply["result"]["modes"]["currentModeId"], "workspace-write");
    }
    call(
        "session.model.update",
        json!({"sessionId":source,"modelPreferences":{"reasoningEffort":"low"}}),
    );
    reopen.send(
        4,
        "session/resume",
        json!({"sessionId":source,"cwd":home.0,"_meta":selected}),
    );
    assert_eq!(
        reopen.response(4)["error"]["data"]["nativeAppError"],
        "session_config_mismatch"
    );
    reopen.send(
        9,
        "session/load",
        json!({"sessionId":source,"cwd":home.0,"mcpServers":[],"_meta":config("full-access", "low")}),
    );
    let mismatch = reopen.response(9);
    assert_eq!(
        mismatch["error"]["data"]["nativeAppError"], "session_config_mismatch",
        "{mismatch}"
    );
    assert_eq!(
        mismatch["error"]["message"],
        "Session configuration differs: permissionPreset"
    );

    let mut fork_from = selected.clone();
    fork_from["lody"]["forkAtTurn"] = json!({"version":1,"turnId":anchor});
    reopen.send(
        5,
        "session/fork",
        json!({"sessionId":source,"cwd":home.0,"mcpServers":[],"_meta":fork_from}),
    );
    let forked = reopen.response(5);
    assert_eq!(effort(&forked)["currentValue"], "high");
    assert_ne!(forked["result"]["sessionId"], source);
    reopen.send(
        6,
        "session/fork",
        json!({"sessionId":source,"cwd":home.0,"mcpServers":[],"_meta":selected}),
    );
    let mismatch = reopen.response(6);
    assert_eq!(
        mismatch["error"]["data"]["nativeAppError"], "session_config_mismatch",
        "{mismatch}"
    );
    let catalog = call("session.summaries", json!({}));
    assert_eq!(catalog.as_array().unwrap().len(), 2, "{catalog}");

    reopen.send(
        7,
        "session/new",
        json!({"cwd":home.0,"mcpServers":[],"_meta":config("read-only", "provider-default")}),
    );
    let cleared = reopen.response(7);
    assert_eq!(effort(&cleared)["currentValue"], "medium");
    reopen.send(10, "session/resume", json!({"sessionId":cleared["result"]["sessionId"],"cwd":home.0,"_meta":config("read-only", "provider-default")}));
    assert_eq!(effort(&reopen.response(10))["currentValue"], "medium");
    reopen.send(8, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert_eq!(effort(&reopen.response(8))["currentValue"], "low");
    reopen.close();
    peer.close();
}

#[test]
fn acp_provider_routes_are_isolated_between_processes_sharing_a_daemon() {
    let home = Home::new();
    let socket = home.0.join("rust/daemon.sock");
    let _daemon = OwnedDaemon(socket.clone());
    let ready = home.command().args(["mcp", "list"]).output().unwrap();
    assert!(
        ready.status.success(),
        "{}",
        String::from_utf8_lossy(&ready.stderr)
    );
    let mut native = BufReader::new(UnixStream::connect(&socket).unwrap());
    native.get_ref().set_read_timeout(Some(PATIENCE)).unwrap();
    let mut id = 0;
    let mut native_call = |method: &str, params: Value| {
        id += 1;
        writeln!(
            native.get_mut(),
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        )
        .unwrap();
        loop {
            let mut line = String::new();
            assert_ne!(native.read_line(&mut line).unwrap(), 0);
            let response: Value = serde_json::from_str(&line).unwrap();
            if response["id"] == id {
                assert!(response.get("result").is_some(), "{method}: {response}");
                break response["result"].clone();
            }
        }
    };
    native_call("hello", json!({"protocolVersion":3,"clientKind":"cli"}));
    let settings = native_call(
        "settings.read",
        json!({"source":"session-title","scope":"user"}),
    );
    native_call(
        "settings.update",
        json!({"source":"session-title","scope":"user",
        "expectedRevision":settings["revision"],"document":{"enabled":false}}),
    );

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let shared = format!("http://{address}/shared/v1");
    let first = format!("http://{address}/first/v1");
    let second = format!("http://{address}/second/v1");
    let provider = "018ec73f-0000-7000-8000-000000000093";
    let record = native_call(
        "provider.create",
        json!({"providerId":provider,"displayName":"ACP routing fixture","enabled":true,
        "connection":{"driverKind":"openai-compatible","baseUrl":shared,"auth":{"type":"bearer"},
            "credential":{"action":"set","value":"fixture-shared-only"},"headers":{"X-Route-Marker":"shared"}},
        "models":[{"modelId":"acp-route-fixture","displayName":"Routing fixture","status":"active",
            "capabilities":dim_agent_types::CatalogCapabilities::with_limits(32_000,1024)}]}),
    );
    native_call(
        "provider.select",
        json!({"providerId":provider,"modelId":"acp-route-fixture"}),
    );
    let stored = native_call("session.create", json!({"cwd":home.0}))["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();

    listener.set_nonblocking(true).unwrap();
    let model = thread::spawn(move || {
        let (completed, observations) = std::sync::mpsc::channel();
        let mut seen = Vec::new();
        let mut deadline = Instant::now() + PATIENCE;
        while seen.len() < 6 {
            if let Ok(observation) = observations.try_recv() {
                seen.push(observation);
                deadline = Instant::now() + PATIENCE;
                continue;
            }
            assert!(
                Instant::now() < deadline,
                "missing model call after {seen:?}"
            );
            let (stream, _) = match listener.accept() {
                Ok(connection) => connection,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                }
                Err(error) => panic!("accept model call: {error}"),
            };
            let completed = completed.clone();
            thread::spawn(move || {
                stream.set_read_timeout(Some(PATIENCE)).unwrap();
                let mut request = BufReader::new(stream);
                let mut line = String::new();
                if !matches!(request.read_line(&mut line), Ok(size) if size != 0) {
                    return;
                }
                let path = line.split_whitespace().nth(1).unwrap().to_owned();
                let mut headers = std::collections::HashMap::new();
                loop {
                    line.clear();
                    assert_ne!(request.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    let (name, value) = line.split_once(':').unwrap();
                    headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
                }
                let mut bytes = vec![0; headers["content-length"].parse().unwrap()];
                request.read_exact(&mut bytes).unwrap();
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(body["model"], "acp-route-fixture");
                let data = "data: {\"id\":\"fixture\",\"object\":\"chat.completion.chunk\",\"model\":\"acp-route-fixture\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ROUTE_OK\"},\"finish_reason\":\"stop\"}]}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":4500,\"completion_tokens\":45,\"total_tokens\":4545,\"prompt_tokens_details\":{\"cached_tokens\":4000}}}\n\ndata: [DONE]\n\n";
                completed
                    .send((
                        path,
                        headers.remove("authorization"),
                        headers.remove("x-route-marker"),
                    ))
                    .unwrap();
                write!(request.get_mut(), "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}", data.len()).unwrap();
            });
        }
        seen
    });

    let mut a = Peer::start(&home);
    let mut b = Peer::start(&home);
    let mut acp_id = 0;
    let mut call = |peer: &mut Peer, method: &str, params: Value| {
        acp_id += 1;
        peer.send(acp_id, method, params);
        peer.response(acp_id)
    };
    let provider_row = |listed: Value| {
        listed["result"]["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["providerId"] == provider)
            .unwrap()
            .clone()
    };
    let create = json!({"cwd":home.0,"mcpServers":[]});
    for (peer, declared) in [(&mut a, true), (&mut b, false)] {
        let capabilities = if declared {
            json!({"_meta":{"lody":{}}})
        } else {
            json!({})
        };
        let initialized = call(
            peer,
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":capabilities}),
        );
        assert_eq!(
            initialized["result"]["agentCapabilities"]["_meta"]["lody"].get("usage"),
            declared.then_some(&json!({"version":1}))
        );
        assert_eq!(
            initialized["result"]["agentCapabilities"]["providers"],
            json!({})
        );
    }
    let jointly_attached = call(&mut b, "session/new", create.clone());
    let jointly_attached = &jointly_attached["result"]["sessionId"];
    let loaded = call(
        &mut a,
        "session/load",
        json!({"sessionId":jointly_attached,"cwd":home.0,"mcpServers":[]}),
    );
    assert!(loaded.get("result").is_some(), "{loaded}");
    let current = provider_row(call(&mut a, "providers/list", json!({})));
    assert_eq!(
        current["current"],
        json!({"apiType":"openai","baseUrl":shared})
    );
    let invalid = call(
        &mut a,
        "providers/set",
        json!({"providerId":provider,"apiType":"openai",
        "baseUrl":format!("{first}?key=fixture-invalid")}),
    );
    assert_eq!(invalid["error"]["code"], -32602);
    assert!(!invalid.to_string().contains("fixture-invalid"));
    let changed = call(
        &mut a,
        "providers/set",
        json!({"providerId":provider,"apiType":"openai","baseUrl":first,
        "headers":{"Authorization":"Bearer fixture-acp-only","X-Route-Marker":"first"}}),
    );
    assert_eq!(changed["result"], json!({}), "{changed}");
    let a_row = provider_row(call(&mut a, "providers/list", json!({})));
    assert_eq!(
        a_row["current"],
        json!({"apiType":"openai","baseUrl":first})
    );
    assert_eq!(
        provider_row(call(&mut b, "providers/list", json!({}))),
        current
    );
    let selected = call(
        &mut a,
        "session/set_config_option",
        json!({"sessionId":jointly_attached,"configId":"model","value":"acp-route-fixture"}),
    );
    assert_eq!(
        selected["error"]["data"]["nativeAppError"], "provider_route_conflict",
        "{selected}"
    );

    let a_new = call(&mut a, "session/new", create.clone());
    assert!(
        a_new["result"]["configOptions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|option| option["id"] == "model" && option["currentValue"] == "acp-route-fixture"),
        "{a_new}"
    );
    let a_id = a_new["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{a_new}"));
    let foreign = call(
        &mut b,
        "session/resume",
        json!({"sessionId":a_id,"cwd":home.0}),
    );
    assert_eq!(
        foreign["error"]["data"]["nativeAppError"], "provider_route_conflict",
        "{foreign}"
    );
    let b_new = call(&mut b, "session/new", create.clone());
    let b_id = b_new["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{b_new}"));
    let in_use = call(
        &mut a,
        "session/load",
        json!({"sessionId":b_id,"cwd":home.0,"mcpServers":[]}),
    );
    assert_eq!(
        in_use["error"]["data"]["nativeAppError"], "provider_route_conflict",
        "{in_use}"
    );
    for (peer, session_id) in [(&mut a, a_id), (&mut b, b_id)] {
        let reply = call(
            peer,
            "session/prompt",
            json!({"sessionId":session_id,"prompt":[{"type":"text","text":"Check route"}]}),
        );
        assert_eq!(reply["result"]["stopReason"], "end_turn", "{reply}");
    }
    let loaded = call(
        &mut a,
        "session/load",
        json!({"sessionId":stored,"cwd":home.0,"mcpServers":[]}),
    );
    assert!(loaded.get("result").is_some(), "{loaded}");
    let reply = call(
        &mut a,
        "session/prompt",
        json!({"sessionId":stored,"prompt":[{"type":"text","text":"Check loaded route"}]}),
    );
    assert_eq!(reply["result"]["stopReason"], "end_turn", "{reply}");

    let replaced = call(
        &mut a,
        "providers/set",
        json!({"providerId":provider,"apiType":"openai","baseUrl":second}),
    );
    assert_eq!(replaced["result"], json!({}), "{replaced}");
    let inherited = call(
        &mut a,
        "session/fork",
        json!({"sessionId":a_id,"cwd":home.0,"mcpServers":[]}),
    );
    assert_eq!(
        inherited["error"]["data"]["nativeAppError"], "provider_route_conflict",
        "{inherited}"
    );
    let replaced_session = call(&mut a, "session/new", create.clone());
    let replacement = replaced_session["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{replaced_session}"));
    let reply = call(
        &mut a,
        "session/prompt",
        json!({"sessionId":replacement,"prompt":[{"type":"text","text":"Check replaced route"}]}),
    );
    assert_eq!(reply["result"]["stopReason"], "end_turn", "{reply}");

    let disabled = call(&mut a, "providers/disable", json!({"providerId":provider}));
    assert_eq!(disabled["result"], json!({}), "{disabled}");
    let unknown = call(
        &mut a,
        "providers/disable",
        json!({"providerId":"not-a-provider"}),
    );
    assert_eq!(unknown["result"], json!({}), "{unknown}");
    assert!(provider_row(call(&mut a, "providers/list", json!({})))["current"].is_null());
    assert_eq!(
        provider_row(call(&mut b, "providers/list", json!({}))),
        current
    );
    let rejected = call(&mut a, "session/new", create.clone());
    assert_eq!(
        rejected["error"]["data"]["nativeAppError"], "provider_route_disabled",
        "{rejected}"
    );
    let before_forks = native_call("session.summaries", json!({}))
        .as_array()
        .unwrap()
        .len();
    for session in [a_id, b_id] {
        let refused = call(
            &mut a,
            "session/fork",
            json!({"sessionId":session,"cwd":home.0,"mcpServers":[]}),
        );
        assert_eq!(
            refused["error"]["data"]["nativeAppError"], "provider_route_disabled",
            "{refused}"
        );
    }
    assert_eq!(
        native_call("session.summaries", json!({}))
            .as_array()
            .unwrap()
            .len(),
        before_forks
    );
    let another_b = call(&mut b, "session/new", create);
    for (peer, session_id) in [
        (&mut a, a_id),
        (&mut b, another_b["result"]["sessionId"].as_str().unwrap()),
    ] {
        let reply = call(
            peer,
            "session/prompt",
            json!({"sessionId":session_id,"prompt":[{"type":"text","text":"Check route after disable"}]}),
        );
        assert_eq!(reply["result"]["stopReason"], "end_turn", "{reply}");
    }
    let usage = |peer: &Peer| {
        peer.updates
            .iter()
            .filter(|frame| frame["method"] == "_lody/session/usage_update")
            .map(|frame| frame["params"].clone())
            .collect::<Vec<_>>()
    };
    assert!(usage(&b).is_empty());
    let updates = usage(&a);
    assert_eq!(updates.len(), 4, "{updates:?}");
    let key = format!("{provider}/acp-route-fixture");
    let row = json!({"inputTokens":500,"outputTokens":45,"cacheReadInputTokens":4000});
    for ((update, id), n) in updates
        .iter()
        .zip([a_id, stored.as_str(), replacement, a_id])
        .zip([1, 1, 1, 2])
    {
        assert_eq!(update["sessionId"], id);
        assert_eq!(update["usage"], row);
        assert_eq!(
            update["delta"],
            json!({"usage":row,"modelUsage":{(&key):row}})
        );
        assert_eq!(
            update["modelUsage"],
            json!({(&key):{"inputTokens":500*n,"outputTokens":45*n,"cacheReadInputTokens":4000*n}})
        );
    }
    let observed = model.join().unwrap();
    assert_eq!(
        observed,
        [
            (
                "/first/v1/chat/completions".into(),
                Some("Bearer fixture-acp-only".into()),
                Some("first".into())
            ),
            (
                "/shared/v1/chat/completions".into(),
                Some("Bearer fixture-shared-only".into()),
                Some("shared".into())
            ),
            (
                "/first/v1/chat/completions".into(),
                Some("Bearer fixture-acp-only".into()),
                Some("first".into())
            ),
            ("/second/v1/chat/completions".into(), None, None),
            (
                "/first/v1/chat/completions".into(),
                Some("Bearer fixture-acp-only".into()),
                Some("first".into())
            ),
            (
                "/shared/v1/chat/completions".into(),
                Some("Bearer fixture-shared-only".into()),
                Some("shared".into())
            ),
        ]
    );

    let proxy_home = Home::new();
    let (persisted, fork_committed) = std::sync::mpsc::sync_channel(1);
    let proxy = proxy_home.daemon(move |wire| {
        let mut native = UnixStream::connect(socket).unwrap();
        native.set_read_timeout(Some(HANG_GUARD)).unwrap();
        let mut gateway = wire.0.get_ref().try_clone().unwrap();
        let responses = BufReader::new(native.try_clone().unwrap());
        let order = Mutex::new((None, None, false));
        thread::scope(|scope| {
            scope.spawn(|| {
                let mut held = None;
                for line in responses.lines() {
                    let line = line.unwrap();
                    let response: Value = serde_json::from_str(&line).unwrap();
                    let (fork, list, _) = order.lock().unwrap().clone();
                    if response
                        .get("id")
                        .is_some_and(|id| Some(id) == fork.as_ref())
                    {
                        assert!(response.get("result").is_some(), "{response}");
                        held = Some(line);
                        persisted.send(()).unwrap();
                        continue;
                    }
                    writeln!(gateway, "{line}").unwrap();
                    if response
                        .get("id")
                        .is_some_and(|id| Some(id) == list.as_ref())
                    {
                        writeln!(gateway, "{}", held.take().unwrap()).unwrap();
                    }
                }
            });
            for line in (&mut wire.0).lines() {
                let line = line.unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                let mut order = order.lock().unwrap();
                match request["method"].as_str() {
                    Some("session.fork") => order.0 = request.get("id").cloned(),
                    Some("provider.routes.list") => order.1 = request.get("id").cloned(),
                    Some("session.attach") => order.2 = true,
                    Some("provider.routes.disable") => assert!(order.2, "{request}"),
                    _ => {}
                }
                drop(order);
                writeln!(native, "{line}").unwrap();
            }
            native.shutdown(std::net::Shutdown::Both).unwrap();
        });
    });
    let mut concurrent = Peer::start(&proxy_home);
    concurrent.initialize();
    let database = rusqlite::Connection::open_with_flags(
        home.0.join("rust/dimcode.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let child_count = || {
        database
            .query_row("SELECT count(*) FROM agent_sessions", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
    };
    let before = child_count();
    concurrent.send(
        2,
        "session/fork",
        json!({"sessionId":b_id,"cwd":home.0,"mcpServers":[]}),
    );
    fork_committed.recv_timeout(PATIENCE).unwrap();
    assert_eq!(child_count(), before + 1);
    concurrent.send(3, "providers/disable", json!({"providerId":provider}));
    concurrent.send(4, "providers/list", json!({}));
    let mut replies = std::collections::HashMap::new();
    while replies.len() < 3 {
        let frame = concurrent.frame();
        if let Some(id) = frame["id"].as_i64() {
            assert!(matches!(id, 2..=4), "{frame}");
            assert!(replies.insert(id, frame).is_none());
        }
    }
    let fork = &replies[&2];
    assert!(fork["result"]["sessionId"].is_string(), "{fork}");
    assert_eq!(replies[&3]["result"], json!({}));
    assert_eq!(
        provider_row(replies.remove(&4).unwrap())["current"]["baseUrl"],
        shared
    );
    assert_eq!(child_count(), before + 1);
    concurrent.close();
    proxy.join().unwrap();

    const DETACHED: &str = concat!(
        "<dim-state source=\"dim/environment/clients\">",
        "No client connection is attached.</dim-state>"
    );
    let attached_through = native_call(
        "session.history",
        json!({"sessionId":a_id,"branchId":"main"}),
    )["through"]
        .as_u64()
        .unwrap();
    a.close();
    let detach_deadline = Instant::now() + PATIENCE;
    loop {
        let history = native_call(
            "session.history",
            json!({"sessionId":a_id,"branchId":"main","after":attached_through}),
        );
        if history["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["data"]["blocks"][0]["text"].as_str() == Some(DETACHED))
        {
            break;
        }
        assert!(Instant::now() < detach_deadline, "{history}");
        thread::sleep(Duration::from_millis(10));
    }
    native_call("session.idle", json!({"sessionId":a_id}));
    let mut restarted = Peer::start(&home);
    restarted.initialize();
    let deadline = Instant::now() + PATIENCE;
    loop {
        let expired = call(
            &mut restarted,
            "session/resume",
            json!({"sessionId":a_id,"cwd":home.0}),
        );
        let code = &expired["error"]["data"]["nativeAppError"];
        if code == "provider_route_unavailable" {
            break;
        }
        assert!(
            code == "provider_route_conflict" && Instant::now() < deadline,
            "{expired}"
        );
        thread::sleep(Duration::from_millis(10));
    }
    let refused = call(
        &mut restarted,
        "session/set_config_option",
        json!({"sessionId":b_id,"configId":"model","value":"acp-route-fixture"}),
    );
    assert_eq!(
        refused["error"]["data"]["nativeAppError"], "provider_route_not_expired",
        "{refused}"
    );
    let restored = call(
        &mut restarted,
        "session/set_config_option",
        json!({"sessionId":a_id,"configId":"model","value":"acp-route-fixture"}),
    );
    assert!(
        restored["result"]["configOptions"]
            .as_array()
            .unwrap_or_else(|| panic!("{restored}"))
            .iter()
            .any(|option| option["id"] == "model" && option["currentValue"] == "acp-route-fixture")
    );
    let resumed = call(
        &mut restarted,
        "session/resume",
        json!({"sessionId":a_id,"cwd":home.0}),
    );
    assert!(
        resumed["result"]["configOptions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|option| option["id"] == "model" && option["currentValue"] == "acp-route-fixture"),
        "{resumed}"
    );
    assert_eq!(
        native_call("provider.management", json!({"providerId":provider}))["providers"][0],
        record
    );
    let stored_config: String = database
        .query_row(
            "SELECT config FROM agent_sessions WHERE session_id = ?1",
            [a_id],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!stored_config.contains("fixture-acp-only"));
    restarted.close();

    let changed = call(
        &mut b,
        "providers/set",
        json!({"providerId":provider,"apiType":"openai","baseUrl":second}),
    );
    assert_eq!(changed["result"], json!({}), "{changed}");
    let disabled = native_call(
        "provider.update",
        json!({"providerId":provider,"expectedVersion":record["version"],"patch":{"enabled":false}}),
    );
    let cleared = call(&mut b, "providers/disable", json!({"providerId":provider}));
    assert_eq!(cleared["result"], json!({}), "{cleared}");
    native_call(
        "provider.update",
        json!({"providerId":provider,"expectedVersion":disabled["version"],"patch":{"enabled":true}}),
    );
    assert!(provider_row(call(&mut b, "providers/list", json!({})))["current"].is_null());
    b.close();
}

async fn http_request(stream: &mut tokio::net::TcpStream) -> Option<(String, String, Value)> {
    let mut bytes = Vec::new();
    let end = loop {
        let mut chunk = [0_u8; 4096];
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        bytes.extend_from_slice(&chunk[..read]);
        if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            break end + 4;
        }
    };
    let head = String::from_utf8_lossy(&bytes[..end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut request_line = lines.next()?.split_whitespace();
    let method = request_line.next()?.to_owned();
    let path = request_line.next()?.to_owned();
    let mut length = 0;
    for line in lines {
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().ok()?;
        }
    }
    while bytes.len() < end + length {
        let mut chunk = [0_u8; 4096];
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
    let body = if length == 0 {
        Value::Null
    } else {
        serde_json::from_slice(&bytes[end..end + length]).ok()?
    };
    Some((method, path, body))
}

async fn http_reply(
    stream: &mut tokio::net::TcpStream,
    status: &str,
    content_type: &str,
    body: &str,
    mcp_session: bool,
) {
    let session = if mcp_session {
        "mcp-session-id: fixture-session\r\n"
    } else {
        ""
    };
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\n{session}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();
}

async fn mcp_connection(mut stream: tokio::net::TcpStream, listed: mpsc::Sender<String>) {
    let Some((method, path, request)) = http_request(&mut stream).await else {
        return;
    };
    let path = path.split('?').next().unwrap_or(&path);
    match method.as_str() {
        "GET" => {
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nmcp-session-id: fixture-session\r\n\r\n")
                .await
                .unwrap();
            stream.flush().await.unwrap();
            std::future::pending::<()>().await;
        }
        "DELETE" => http_reply(&mut stream, "204 No Content", "text/plain", "", true).await,
        "POST" if request.get("id").is_none() => {
            http_reply(&mut stream, "202 Accepted", "text/plain", "", true).await
        }
        "POST" => {
            let id = request["id"].clone();
            let result = match request["method"].as_str().unwrap_or_default() {
                "initialize" => {
                    json!({ "protocolVersion": "2025-03-26", "capabilities": { "tools": { "listChanged": false } }, "serverInfo": { "name": "fixture", "version": "1" } })
                }
                "ping" => json!({}),
                "tools/list" => {
                    let _ = listed.send(path.to_owned());
                    match path {
                        "/ops" => {
                            json!({ "tools": [{ "name": "disk_usage", "description": "ops temporary tool", "inputSchema": {"type":"object","properties":{}} }] })
                        }
                        "/docs" => {
                            json!({ "tools": [{ "name": "lookup/item", "description": "docs configured tool", "inputSchema": {"type":"object","properties":{}} }] })
                        }
                        other => panic!("unexpected MCP path {other}"),
                    }
                }
                other => panic!("unexpected MCP method {other}"),
            };
            let body = json!({"jsonrpc":"2.0","id":id,"result":result}).to_string();
            http_reply(&mut stream, "200 OK", "application/json", &body, true).await;
        }
        other => panic!("unexpected HTTP method {other}"),
    }
}

async fn serve_mcp(listener: tokio::net::TcpListener, listed: mpsc::Sender<String>) {
    loop {
        let (stream, _) = listener.accept().await.unwrap();
        tokio::spawn(mcp_connection(stream, listed.clone()));
    }
}

fn model_frame(delta: Value, finish: Value) -> String {
    format!(
        "data: {}\n\n",
        json!({ "id": "fixture-response", "object": "chat.completion.chunk", "model": "fixture-model", "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }] })
    )
}

fn model_tools(request: &Value) -> Option<(String, String, String)> {
    let tools = request["tools"].as_array()?;
    let named = |description: &str| {
        tools
            .iter()
            .find(|tool| tool["function"]["description"] == description)
            .and_then(|tool| tool["function"]["name"].as_str())
            .map(str::to_owned)
    };
    let temporary = named("ops temporary tool")?;
    let user = named("docs configured tool")?;
    let exec = tools
        .iter()
        .find(|tool| tool["function"]["name"] == "exec")?;
    Some((
        temporary,
        user,
        exec["function"]["name"].as_str()?.to_owned(),
    ))
}

async fn model_connection(mut stream: tokio::net::TcpStream, grant: Option<String>) {
    let Some((method, _, request)) = http_request(&mut stream).await else {
        return;
    };
    assert_eq!(method, "POST");
    let messages = request["messages"].as_array().cloned().unwrap_or_default();
    let last = messages.last().cloned().unwrap_or(Value::Null);
    let prompt = messages
        .iter()
        .rev()
        .find(|message| message["role"] == "user")
        .map(Value::to_string)
        .unwrap_or_default();
    let data = if let Some(outside) = grant {
        if title_request_input(&request).is_some() {
            model_frame(
                json!({"role":"assistant","content":"Grant title"}),
                Value::Null,
            ) + &model_frame(json!({}), json!("stop"))
        } else if last["role"] == "tool" {
            let content = if last["tool_call_id"] == "call-question" {
                last["content"].to_string()
            } else {
                "GRANT_DONE".to_owned()
            };
            model_frame(json!({"role":"assistant","content":content}), Value::Null)
                + &model_frame(json!({}), json!("stop"))
        } else if prompt.contains("ACP_QUESTION") {
            let arguments = ask_user_input(&[(false, false)]).to_string();
            model_frame(
                json!({"role":"assistant","tool_calls":[{"index":0,"id":"call-question",
                    "type":"function","function":{"name":"ask_user","arguments":arguments}}]}),
                Value::Null,
            ) + &model_frame(json!({}), json!("tool_calls"))
        } else if prompt.contains("ACP_GRANT_ACCESS")
            || prompt.contains("ACP_GRANT_OUTSIDE")
            || prompt.contains("ACP_GRANT_THIRD")
            || prompt.contains("ACP_GRANT_READ")
        {
            let paths: Vec<&str> = outside.split('\0').collect();
            let path = if prompt.contains("ACP_GRANT_READ") {
                paths.get(3).or(paths.first()).copied().unwrap_or_default()
            } else if prompt.contains("ACP_GRANT_THIRD") {
                paths.get(2).or(paths.first()).copied().unwrap_or_default()
            } else if prompt.contains("ACP_GRANT_OUTSIDE") {
                paths.get(1).or(paths.first()).copied().unwrap_or_default()
            } else {
                paths.first().copied().unwrap_or_default()
            };
            let (name, arguments) = if prompt.contains("ACP_GRANT_READ") {
                ("read", json!({"path":path}).to_string())
            } else {
                (
                    "request_resource_access",
                    json!({"path":path,"kind":"dir","mode":"read","reason":"Read the fixture directory"}).to_string(),
                )
            };
            model_frame(
                json!({"role":"assistant","tool_calls":[{"index":0,"id":"call-grant","type":"function","function":{"name":name,"arguments":arguments}}]}),
                Value::Null,
            ) + &model_frame(json!({}), json!("tool_calls"))
        } else {
            model_frame(
                json!({"role":"assistant","content":"GRANT_OTHER"}),
                Value::Null,
            ) + &model_frame(json!({}), json!("stop"))
        }
    } else if title_request_input(&request).is_some() {
        model_frame(
            json!({"role":"assistant","content":"Fixture title"}),
            Value::Null,
        ) + &model_frame(json!({}), json!("stop"))
    } else if last["role"] == "tool" || !prompt.contains("Run the tools") {
        model_frame(
            json!({"role":"assistant","content":"fixture text"}),
            Value::Null,
        ) + &model_frame(json!({}), json!("stop"))
    } else if let Some((temporary, user, exec)) = model_tools(&request) {
        model_frame(
            json!({"role":"assistant","tool_calls":[{"index":0,"id":"call-temporary","type":"function","function":{"name":temporary,"arguments":"{}"}}]}),
            Value::Null,
        ) + &model_frame(
            json!({"tool_calls":[{"index":1,"id":"call-user","type":"function","function":{"name":user,"arguments":"{}"}}]}),
            Value::Null,
        ) + &model_frame(
            json!({"tool_calls":[{"index":2,"id":"call-exec","type":"function","function":{"name":exec,"arguments":"{\"command\":\"echo fixture\"}"}}]}),
            Value::Null,
        ) + &model_frame(json!({}), json!("tool_calls"))
    } else {
        model_frame(
            json!({"role":"assistant","content":"fixture text"}),
            Value::Null,
        ) + &model_frame(json!({}), json!("stop"))
    };
    let body = format!("{data}data: [DONE]\n\n");
    http_reply(&mut stream, "200 OK", "text/event-stream", &body, false).await;
}

async fn serve_model(listener: tokio::net::TcpListener, grant: Option<String>) {
    loop {
        let (stream, _) = listener.accept().await.unwrap();
        tokio::spawn(model_connection(stream, grant.clone()));
    }
}

#[test]
fn acp_stdio_approvals_name_mcp_sources_and_builtin_tools() {
    let home = Home::new();
    let _daemon = OwnedDaemon(home.0.join("rust/daemon.sock"));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let mcp = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let mcp_address = mcp.local_addr().unwrap();
    let model = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let model_address = model.local_addr().unwrap();
    let (listed, listed_rx) = mpsc::channel();
    runtime.spawn(serve_mcp(mcp, listed));
    runtime.spawn(serve_model(model, None));
    let document =
        json!({"mcpServers":{"docs":{"type":"http","url":format!("http://{mcp_address}/docs")}}})
            .to_string();
    fs::write(home.0.join("rust/mcp.json"), &document).unwrap();
    let config = home.0.join("model.json");
    fs::write(&config, json!({"defaultModel":{"providerId":"local","modelId":"fixture-model"},"providers":[{"id":"local","kind":"openai-compatible","baseUrl":format!("http://{model_address}/v1"),"models":[{"id":"fixture-model","contextWindow":128000,"maxOutputTokens":4096,"config":{"maxTokens":256}}]}]}).to_string()).unwrap();
    let mut command = home.command();
    command
        .args(["acp", "--model-config", config.to_str().unwrap()])
        .env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1")
        .env_remove("RUST_LOG");
    let mut peer = Peer::spawn(&mut command);
    peer.initialize();
    peer.send(2,"session/new",json!({"cwd":home.0,"mcpServers":[{"name":"ops","type":"http","url":format!("http://{mcp_address}/ops"),"headers":[]}]}));
    let created = peer.response(2);
    assert!(created.get("error").is_none(), "{created}");
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let mut listed = Vec::new();
    while !(listed.iter().any(|path| path == "/ops") && listed.iter().any(|path| path == "/docs")) {
        listed.push(listed_rx.recv_timeout(PATIENCE).unwrap());
    }
    peer.send(
        3,
        "session/set_mode",
        json!({"sessionId":id,"modeId":"workspace-write"}),
    );
    let mode = peer.response(3);
    assert!(mode.get("error").is_none(), "{mode}");
    peer.send(
        4,
        "session/prompt",
        json!({"sessionId":id,"prompt":[{"type":"text","text":"Warm up"}]}),
    );
    assert_eq!(peer.response(4)["result"]["stopReason"], "end_turn");
    peer.send(
        5,
        "session/prompt",
        json!({"sessionId":id,"prompt":[{"type":"text","text":"Run the tools"}]}),
    );
    let mut approvals = Vec::new();
    loop {
        let frame = peer.frame();
        match frame["method"].as_str() {
            Some("session/request_permission") => {
                approvals.push(frame.clone());
                peer.answer(
                    &frame,
                    json!({"outcome":{"outcome":"selected","optionId":"reject_once"}}),
                );
            }
            Some("session/update") => peer.updates.push(frame),
            Some("$/cancel_request") => {}
            _ => {
                assert_eq!(frame["id"], 5, "{frame}");
                assert_eq!(frame["result"]["stopReason"], "end_turn", "{frame}");
                break;
            }
        }
    }
    assert_eq!(approvals.len(), 3, "{approvals:?}");
    for frame in &approvals {
        let kind = if frame["params"]["toolCall"]["_meta"]["dim"]["tool"]["name"] == "exec" {
            "execute"
        } else {
            "other"
        };
        assert_eq!(frame["params"]["toolCall"]["kind"], kind);
        assert_eq!(frame["params"]["toolCall"]["status"], "pending");
        assert_eq!(frame["params"]["options"].as_array().unwrap().len(), 2);
    }
    let tool = |frame: &Value| frame["params"]["toolCall"]["_meta"]["dim"]["tool"].clone();
    let temporary = approvals
        .iter()
        .find(|frame| tool(frame)["mcp"]["source"] == "temporary")
        .expect("the temporary MCP tool asks");
    assert!(
        tool(temporary)["name"]
            .as_str()
            .is_some_and(|name| name.starts_with("mcp_ops_disk_usage_h")),
        "{temporary}"
    );
    assert_eq!(tool(temporary)["risk"], "unclassified", "{temporary}");
    assert_eq!(
        tool(temporary)["mcp"],
        json!({"source":"temporary","server":"ops","tool":"disk_usage","owner":"self"}),
        "{temporary}"
    );
    let user = approvals
        .iter()
        .find(|frame| tool(frame)["mcp"]["source"] == "user")
        .expect("the configured MCP tool asks");
    assert!(
        tool(user)["name"]
            .as_str()
            .is_some_and(|name| name.starts_with("mcp_docs_")),
        "{user}"
    );
    assert_eq!(tool(user)["risk"], "unclassified", "{user}");
    assert_eq!(
        tool(user)["mcp"],
        json!({"source":"user","server":"docs","tool":"lookup/item"}),
        "{user}"
    );
    let exec = approvals
        .iter()
        .find(|frame| tool(frame)["name"] == "exec")
        .expect("the builtin exec tool asks");
    assert_eq!(tool(exec)["risk"], "execute_process", "{exec}");
    assert!(tool(exec).get("mcp").is_none(), "{exec}");
    peer.close();
}

#[test]
#[ignore = "requires Node and the workspace MCP SDK"]
fn acp_stdio_temporary_mcp_calls_tools_and_settles_the_child_on_eof() {
    let home = Home::new();
    let _daemon = OwnedDaemon(home.0.join("rust/daemon.sock"));
    let node = Command::new("node")
        .args(["-p", "process.execPath"])
        .output()
        .unwrap();
    assert!(node.status.success());
    let node = String::from_utf8(node.stdout).unwrap().trim().to_owned();
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../dim-app-server/tests/fixtures/mcp-stdio.cjs")
        .canonicalize()
        .unwrap();
    let pid_file = home.0.join("mcp.pid");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let model = thread::spawn(move || {
        let first_inputs = ["Call inspect"];
        let mut next = 0;
        let mut titles = Vec::new();
        while next < 3 || titles.len() < first_inputs.len() {
            let deadline = Instant::now() + PATIENCE;
            let stream = accepted(&listener, deadline).unwrap_or_else(|| {
                panic!(
                    "{}",
                    if next == 3 {
                        "every new Session's first input must be titled"
                    } else {
                        "The model request did not arrive"
                    }
                )
            });
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(PATIENCE)).unwrap();
            let mut wire = BufReader::new(stream);
            let mut line = String::new();
            wire.read_line(&mut line).unwrap();
            assert!(line.starts_with("POST /v1/chat/completions "));
            let mut length = 0;
            loop {
                line.clear();
                wire.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                let (name, value) = line.split_once(':').unwrap();
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            wire.read_exact(&mut body).unwrap();
            let request: Value = serde_json::from_slice(&body).unwrap();
            let (delta, finish) = if let Some(input) = title_request_input(&request) {
                titles.push(input);
                (json!({"role":"assistant","content":"ACP_TITLE"}), "stop")
            } else {
                let index = next;
                next += 1;
                if index == 1 {
                    let messages = request["messages"].to_string();
                    assert!(
                        messages.contains("1709") && messages.contains("fixture-env"),
                        "The actual MCP result must reach the model"
                    );
                    (json!({"role":"assistant","content":"ACP_MCP_OK"}), "stop")
                } else {
                    let tool = request["tools"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|tool| {
                            let function = &tool["function"];
                            function["name"]
                                .as_str()
                                .is_some_and(|name| name.starts_with("mcp_client_"))
                                && function["parameters"]["properties"].get("a").is_some()
                                    == (index == 0)
                        })
                        .expect("Temporary MCP tools must be present in the first model request");
                    (
                        json!({"role":"assistant","tool_calls":[{"index":0,"id":format!("call-{index}"),"type":"function","function":{"name":tool["function"]["name"],"arguments":if index==0 {"{\"a\":17,\"b\":9}"}else{"{}"}}}]}),
                        "tool_calls",
                    )
                }
            };
            let chunk = |delta: Value, finish: Value| {
                json!({"id":"mcp-model","object":"chat.completion.chunk","model":"fixture-model","choices":[{"index":0,"delta":delta,"finish_reason":finish}]}).to_string()
            };
            let data = format!(
                "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                chunk(delta, Value::Null),
                chunk(json!({}), json!(finish))
            );
            write!(wire.get_mut(),"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",data.len()).unwrap();
            wire.get_mut().flush().unwrap();
        }
        titles.sort();
        assert_eq!(
            titles, first_inputs,
            "each new Session's first input is titled with the configured model"
        );
    });
    let config = home.0.join("model.json");
    fs::write(&config,json!({"defaultModel":{"providerId":"local","modelId":"fixture-model"},"providers":[{"id":"local","kind":"openai-compatible","baseUrl":format!("http://{address}/v1"),"models":[{"id":"fixture-model","contextWindow":128000,"maxOutputTokens":4096,"config":{"maxTokens":256}}]}]}).to_string()).unwrap();
    let mut command = home.command();
    command.args(["acp", "--model-config", config.to_str().unwrap()]);
    let mut peer = Peer::spawn(&mut command);
    peer.initialize();
    peer.send(2,"session/new",json!({"cwd":home.0,"mcpServers":[{"name":"client","command":node,"args":[fixture,"normal","fixture-argument"],"env":[{"name":"MCP_PID_FILE","value":pid_file},{"name":"MCP_TEST_VALUE","value":"fixture-env"}]}]}));
    let created = peer.response(2);
    assert!(created.get("error").is_none(), "{created}");
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    peer.send(
        3,
        "session/set_mode",
        json!({"sessionId":id,"modeId":"full-access"}),
    );
    let mode = peer.response(3);
    assert!(mode.get("error").is_none(), "{mode}");
    peer.send(
        4,
        "session/prompt",
        json!({"sessionId":id,"prompt":[{"type":"text","text":"Call inspect"}]}),
    );
    let response = peer.response(4);
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
    assert!(
        peer.updates
            .iter()
            .any(|update| update["params"]["update"]["content"]["text"] == "ACP_MCP_OK")
    );
    peer.send(
        5,
        "session/prompt",
        json!({"sessionId":id,"prompt":[{"type":"text","text":"Call slow"}]}),
    );
    let deadline = Instant::now() + PATIENCE;
    while !pid_file.with_extension("pid.called").exists() {
        assert!(Instant::now() < deadline, "The slow MCP call did not start");
        thread::sleep(Duration::from_millis(10));
    }
    peer.close();
    model.join().unwrap();
    let deadline = Instant::now() + PATIENCE;
    while !pid_file.with_extension("pid.cancelled").exists() {
        assert!(
            Instant::now() < deadline,
            "EOF must cancel the accepted MCP call before closing its server"
        );
        thread::sleep(Duration::from_millis(10));
    }
    let pid: i32 = fs::read_to_string(&pid_file).unwrap().parse().unwrap();
    let deadline = Instant::now() + PATIENCE;
    while unsafe { libc::kill(pid, 0) } == 0 {
        assert!(
            Instant::now() < deadline,
            "Temporary MCP child outlived Gateway EOF"
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert!(!home.0.join("mcp.json").exists());
    assert!(!home.0.join(".mcp.json").exists());
}

#[test]
fn acp_stdio_runs_against_the_production_daemon_and_a_local_model() {
    let home = Home::new();
    let _daemon = OwnedDaemon(home.0.join("rust/daemon.sock"));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let model = thread::spawn(move || {
        let expected = [
            ("ACP_REAL_LIMIT", "ACP_PARTIAL"),
            ("ACP_REAL_REQUEST", "ACP_REAL_OK"),
            ("ACP_REAL_FOLLOWUP", "ACP_REAL_FOLLOWUP_OK"),
            ("ACP_NEW_REQUEST", "ACP_NEW_OK"),
            ("CLI_REAL_LIMIT", "CLI_PARTIAL"),
        ];
        let first_inputs = ["ACP_NEW_REQUEST", "ACP_REAL_LIMIT", "CLI_REAL_LIMIT"];
        let mut next = 0;
        let mut titles = Vec::new();
        while next < expected.len() || titles.len() < first_inputs.len() {
            let deadline = Instant::now() + PATIENCE;
            let stream = accepted(&listener, deadline).unwrap_or_else(|| {
                panic!(
                    "{}",
                    if next == expected.len() {
                        "every new Session's first input must be titled"
                    } else {
                        "The production daemon did not request the model"
                    }
                )
            });
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(PATIENCE)).unwrap();
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            stream.read_line(&mut line).unwrap();
            assert!(line.starts_with("POST /v1/chat/completions "), "{line}");
            let mut length = 0;
            loop {
                line.clear();
                stream.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                let (name, value) = line.split_once(':').unwrap();
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut bytes = vec![0; length];
            stream.read_exact(&mut bytes).unwrap();
            let request: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(request["model"], "fixture-model");
            let messages = request["messages"].as_array().unwrap();
            let (response, finish) = if let Some(input) = title_request_input(&request) {
                titles.push(input);
                ("ACP_TITLE", "stop")
            } else {
                let (prompt, response) = expected[next];
                assert!(messages.iter().any(|message| message["role"] == "user"
                    && message["content"].to_string().contains(prompt)));
                if prompt == "ACP_REAL_FOLLOWUP" {
                    assert!(
                        messages.iter().any(|message| message["role"] == "assistant"
                            && message["content"].to_string().contains("ACP_REAL_OK")),
                        "A follow-up must retain the Session's earlier reply"
                    );
                    assert!(request["messages"].to_string().contains("ACP_REAL_REQUEST"));
                } else if prompt == "ACP_NEW_REQUEST" {
                    let context = request["messages"].to_string();
                    assert!(
                        !context.contains("ACP_REAL_REQUEST")
                            && !context.contains("ACP_REAL_FOLLOWUP")
                            && !context.contains("ACP_REAL_OK"),
                        "A new Session must not inherit the other Session's context"
                    );
                }
                next += 1;
                (
                    response,
                    if prompt.ends_with("_LIMIT") {
                        "length"
                    } else {
                        "stop"
                    },
                )
            };
            let chunk = |delta: Value, finish: Value| {
                json!({"id":"fixture-response","object":"chat.completion.chunk","model":"fixture-model","choices":[{"index":0,"delta":delta,"finish_reason":finish}]}).to_string()
            };
            let data = format!(
                "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                chunk(json!({"role":"assistant","content":response}), Value::Null),
                chunk(json!({}), json!(finish))
            );
            write!(stream.get_mut(), "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}", data.len()).unwrap();
            stream.get_mut().flush().unwrap();
        }
        titles.sort();
        assert_eq!(
            titles, first_inputs,
            "each new Session's first input is titled with the configured model"
        );
    });
    let config = home.0.join("model.json");
    fs::write(&config, json!({"defaultModel":{"providerId":"local","modelId":"fixture-model"},"providers":[{"id":"local","kind":"openai-compatible","baseUrl":format!("http://{address}/v1"),"models":[{"id":"fixture-model","contextWindow":128000,"maxOutputTokens":4096,"config":{"maxTokens":256}}]}]}).to_string()).unwrap();
    let mut command = home.command();
    command
        .args(["--model-config", config.to_str().unwrap(), "acp"])
        .env("ACP_STICKY_SESSION", "true")
        .env_remove("RUST_LOG");
    let mut peer = Peer::spawn(&mut command);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    let created = peer.response(2);
    assert!(created.get("error").is_none(), "{created}");
    let default_mode = created["result"]["modes"]["currentModeId"].clone();
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_eq!(peer.commands(), ["compact", "goal", "loop"]);
    assert!(peer.command(40, &id, "/goal").contains("No goal on main"));
    assert!(peer.command(41, &id, "/loop").contains("No loop on main"));
    assert!(peer.command(42, &id, "/compact").is_empty());
    let skipped = |frame: &Value| {
        let update = &frame["params"]["update"];
        update["_meta"]["lody"]["activity"]["kind"] == "context_compaction"
            && update["status"] == "completed"
            && update.to_string().contains("Skipped:")
    };
    peer.wait_update("a native skipped compaction", &skipped);
    peer.send(
        30,
        "session/prompt",
        json!({"sessionId":id,"prompt":[{"type":"text","text":"ACP_REAL_LIMIT"}]}),
    );
    let limited = peer.response(30);
    assert_eq!(limited["result"]["stopReason"], "max_tokens", "{limited}");
    assert_eq!(
        peer.updates.iter().filter(|frame| skipped(frame)).count(),
        1,
        "an empty conversation reports one native skipped compaction"
    );
    peer.updates.clear();
    peer.send(
        3,
        "session/prompt",
        json!({"sessionId":id,"prompt":[{"type":"text","text":"ACP_REAL_REQUEST"}]}),
    );
    let response = peer.response(3);
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
    let text: String = peer
        .updates
        .iter()
        .filter(|frame| frame["params"]["update"]["sessionUpdate"] == "agent_message_chunk")
        .map(|frame| {
            frame["params"]["update"]["content"]["text"]
                .as_str()
                .unwrap()
        })
        .collect();
    assert_eq!(text, "ACP_REAL_OK");
    peer.updates.clear();
    peer.send(
        4,
        "session/prompt",
        json!({"sessionId":id,"prompt":[{"type":"text","text":"ACP_REAL_FOLLOWUP"}]}),
    );
    assert_eq!(peer.response(4)["result"]["stopReason"], "end_turn");
    assert!(
        peer.updates
            .iter()
            .any(|frame| frame["params"]["update"]["content"]["text"] == "ACP_REAL_FOLLOWUP_OK")
    );
    let mut options: serde_json::Map<String, Value> = created["result"]["configOptions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|option| {
            (
                option["id"].as_str().unwrap().to_owned(),
                option["currentValue"].clone(),
            )
        })
        .collect();
    let startup_mode = created["result"]["modes"]["availableModes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|mode| mode["id"] != default_mode)
        .unwrap()["id"]
        .clone();
    options.insert("mode".into(), startup_mode.clone());
    peer.send(5,"session/new",json!({"cwd":home.0,"mcpServers":[],"_meta":{"lody":{"sessionConfig":{"version":1,"configOptionValues":options}}}}));
    let other = peer.response(5);
    assert!(other.get("error").is_none(), "{other}");
    assert_eq!(other["result"]["modes"]["currentModeId"], startup_mode);
    let other_id = other["result"]["sessionId"].as_str().unwrap();
    assert_ne!(other_id, id);
    peer.send(
        6,
        "session/prompt",
        json!({"sessionId":other_id,"prompt":[{"type":"text","text":"ACP_NEW_REQUEST"}]}),
    );
    assert_eq!(peer.response(6)["result"]["stopReason"], "end_turn");
    assert!(
        peer.updates
            .iter()
            .any(|frame| frame["params"]["update"]["content"]["text"] == "ACP_NEW_OK")
    );
    peer.updates.clear();
    peer.send(7, "session/resume", json!({"sessionId":id,"cwd":home.0}));
    assert_eq!(
        peer.response(7)["result"]["modes"]["currentModeId"],
        default_mode
    );
    assert!(
        !peer.updates.iter().any(|frame| matches!(
            frame["params"]["update"]["sessionUpdate"].as_str(),
            Some("agent_message_chunk" | "agent_thought_chunk" | "user_message_chunk")
        )),
        "resume may refresh metadata but cannot replay old messages"
    );
    peer.send(8, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert_eq!(
        peer.response(8)["result"]["modes"]["currentModeId"],
        default_mode,
        "Startup mode must not change the shared default"
    );
    let mut manager = Peer::spawn(&mut command);
    manager.initialize();
    manager.send(2, "session/delete", json!({"sessionId":id}));
    let active = manager.response(2);
    assert_eq!(
        active["error"]["data"]["nativeAppError"], "session_active",
        "another connection must not delete an attached Session: {active}"
    );
    manager.close();
    peer.close();
    let mut manager = Peer::spawn(&mut command);
    manager.send(
        1,
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{}}),
    );
    let initialized = manager.response(1);
    assert!(
        initialized["result"]["agentCapabilities"]["sessionCapabilities"]
            .get("delete")
            .is_some(),
        "{initialized}"
    );
    manager.send(2, "session/list", json!({}));
    let listed = manager.response(2);
    assert!(
        listed["result"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|session| session["sessionId"] == id),
        "{listed}"
    );
    let tail = || -> rusqlite::Result<Vec<(i64, i64, String, String)>> {
        let database = rusqlite::Connection::open_with_flags(
            home.0.join("rust/dimcode.sqlite"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        database.busy_timeout(Duration::ZERO)?;
        let mut statement = database.prepare(
            "SELECT sequence, last_sequence, kind, body FROM timeline_events \
             WHERE session_id=?1 AND branch_id='main' ORDER BY sequence DESC LIMIT 32",
        )?;
        statement
            .query_map([&id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?
            .collect()
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut delete_id = 6;
    let deleted = loop {
        manager.send(delete_id, "session/delete", json!({"sessionId":id}));
        let deleted = manager.response(delete_id);
        if deleted.get("error").is_none() {
            break deleted;
        }
        assert_eq!(
            deleted["error"]["data"]["nativeAppError"],
            "session_active",
            "a delete may only be refused as session_active and must eventually succeed: {deleted}; \
             persisted main tail read after delete rejection: {:?}",
            tail()
        );
        assert!(
            Instant::now() < deadline,
            "session/delete never stopped answering session_active within 10 seconds: {deleted}; \
             persisted main tail read after delete rejection: {:?}",
            tail()
        );
        delete_id += 1;
        thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(
        deleted["result"],
        json!({}),
        "{deleted}; persisted main tail read after delete rejection: {:?}",
        tail()
    );
    manager.send(4, "session/list", json!({}));
    let listed = manager.response(4);
    let sessions = listed["result"]["sessions"].as_array().unwrap();
    assert!(sessions.iter().all(|session| session["sessionId"] != id));
    assert!(
        sessions
            .iter()
            .any(|session| session["sessionId"] == other_id)
    );
    manager.send(5, "session/delete", json!({"sessionId":id}));
    let missing = manager.response(5);
    assert_eq!(missing["error"]["code"], -32002, "{missing}");
    manager.close();
    let limited = home
        .command()
        .env_remove("RUST_LOG")
        .args([
            "--model-config",
            config.to_str().unwrap(),
            "exec",
            "-p",
            "CLI_REAL_LIMIT",
        ])
        .output()
        .unwrap();
    assert_eq!(limited.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&limited.stderr);
    assert!(
        stderr.contains("local/fixture-model stopped at max_tokens"),
        "{stderr}"
    );
    assert!(
        stderr.contains("Increase the output token limit and retry"),
        "{stderr}"
    );
    assert_eq!(stderr.matches("[failed]").count(), 1, "{stderr}");
    let log = fs::read_to_string(home.0.join("rust/daemon.log")).unwrap();
    assert!(
        log.contains("Model request failed")
            && log.contains("max_tokens")
            && log.contains("fixture-model"),
        "{log}"
    );
    model.join().unwrap();
    let shutdown = home.command().args(["daemon", "stop"]).output().unwrap();
    assert!(
        shutdown.status.success(),
        "{}",
        String::from_utf8_lossy(&shutdown.stderr)
    );
}

#[test]
fn acp_stdio_session_grant_covers_later_calls_and_stays_in_its_session() {
    let home = Home::new();
    let _daemon = OwnedDaemon(home.0.join("rust/daemon.sock"));
    let outside = tempfile::tempdir().unwrap();
    let resolved = fs::canonicalize(outside.path()).unwrap();
    let requested = resolved.to_string_lossy().into_owned();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let model = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let address = model.local_addr().unwrap();
    runtime.spawn(serve_model(model, Some(requested.clone())));
    let config = home.0.join("model.json");
    fs::write(
        &config,
        json!({"defaultModel":{"providerId":"local","modelId":"fixture-model"},"providers":[{"id":"local","kind":"openai-compatible","baseUrl":format!("http://{address}/v1"),"models":[{"id":"fixture-model","contextWindow":128000,"maxOutputTokens":4096,"config":{"maxTokens":256}}]}]}).to_string(),
    )
    .unwrap();
    let mut command = home.command();
    command
        .args(["--model-config", config.to_str().unwrap(), "acp"])
        .env_remove("RUST_LOG");
    let mut peer = Peer::spawn(&mut command);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    let created = peer.response(2);
    assert!(created.get("error").is_none(), "{created}");
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    peer.send(
        3,
        "session/set_mode",
        json!({"sessionId":id,"modeId":"workspace-write"}),
    );
    assert!(peer.response(3).get("error").is_none());

    let permissions = run_approval_prompt(&mut peer, &id, 4, "ACP_GRANT_ACCESS", |peer, frame| {
        peer.answer(
            frame,
            json!({"outcome":{"outcome":"selected","optionId":"allow_session"}}),
        );
    });
    assert_eq!(permissions.len(), 1, "{permissions:?}");
    let approval = &permissions[0];
    assert_eq!(
        approval["params"]["toolCall"]["title"],
        json!(format!(
            "read dir {}: Grant read access to directory {}: Read the fixture directory",
            resolved.display(),
            resolved.display()
        ))
    );
    assert!(
        approval["params"]["toolCall"].get("locations").is_none(),
        "a resource request must not carry a location that hides its title: {approval}"
    );
    assert_eq!(approval["params"]["options"], resource_options());
    assert!(
        completed_grant(&peer),
        "the granted request must succeed: {:?}",
        peer.updates
    );

    peer.updates.clear();
    let permissions =
        run_approval_prompt(&mut peer, &id, 5, "ACP_GRANT_ACCESS_AGAIN", |_, frame| {
            panic!("the grant must not ask again: {frame}");
        });
    assert!(permissions.is_empty());
    assert!(
        completed_grant(&peer),
        "the second request must reuse the grant without asking: {:?}",
        peer.updates
    );

    peer.send(6, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    let other = peer.response(6);
    assert!(other.get("error").is_none(), "{other}");
    let other_id = other["result"]["sessionId"].as_str().unwrap().to_owned();
    peer.updates.clear();
    let permissions = run_approval_prompt(
        &mut peer,
        &other_id,
        7,
        "ACP_GRANT_ACCESS_OTHER",
        |peer, frame| {
            assert_eq!(frame["params"]["options"], resource_options());
            peer.answer(
                frame,
                json!({"outcome":{"outcome":"selected","optionId":"reject_once"}}),
            );
        },
    );
    assert_eq!(permissions.len(), 1, "another Session must ask again");
    assert!(
        peer.updates.iter().any(|frame| {
            frame["params"]["update"]["sessionUpdate"] == "tool_call_update"
                && frame["params"]["update"]["status"] == "failed"
                && frame["params"]["update"]["toolCallId"]
                    .as_str()
                    .is_some_and(|id| id.contains("call-grant"))
        }),
        "a rejected request must fail: {:?}",
        peer.updates
    );
    peer.close();
}

#[test]
fn acp_stdio_bound_grant_names_the_real_target_after_a_hook_rewrite() {
    let home = Home::new();
    let outside = tempfile::tempdir().unwrap();
    let third = tempfile::tempdir().unwrap();
    let link = home.0.join("current");
    std::os::unix::fs::symlink(outside.path(), &link).unwrap();
    let resolved = fs::canonicalize(outside.path()).unwrap();
    let third_resolved = fs::canonicalize(third.path()).unwrap();
    let read_target = third.path().join("secret.txt");
    fs::write(&read_target, "secret").unwrap();
    let read_link = home.0.join("secret-link");
    std::os::unix::fs::symlink(&read_target, &read_link).unwrap();
    let resolved_file = fs::canonicalize(&read_target).unwrap();
    let hook = home.0.join("hook.sh");
    let marker = home.0.join("hook-once");
    fs::write(
        &hook,
        format!(
            "#!/bin/sh\nif [ ! -e '{}' ]; then touch '{}'; printf '%s' '{{\"hookSpecificOutput\":{{\"permissionDecision\":\"ask\",\"permissionDecisionReason\":\"Please confirm\"}}}}'; fi\n",
            marker.display(),
            marker.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    let hooks = json!({"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":hook.to_str().unwrap()}]}]}}).to_string();
    fs::write(home.0.join("hooks.json"), &hooks).unwrap();
    fs::write(home.0.join("rust/hooks.json"), hooks).unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let model = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let address = model.local_addr().unwrap();
    let paths = format!(
        "{}\0{}\0{}\0{}",
        link.display(),
        resolved.display(),
        third_resolved.display(),
        read_link.display()
    );
    runtime.spawn(serve_model(model, Some(paths)));
    let config = home.0.join("model.json");
    fs::write(
        &config,
        json!({"defaultModel":{"providerId":"local","modelId":"fixture-model"},"providers":[{"id":"local","kind":"openai-compatible","baseUrl":format!("http://{address}/v1"),"models":[{"id":"fixture-model","contextWindow":128000,"maxOutputTokens":4096,"config":{"maxTokens":256}}]}]}).to_string(),
    )
    .unwrap();
    let mut command = home.command();
    command
        .args(["--model-config", config.to_str().unwrap(), "acp"])
        .env_remove("RUST_LOG");
    let mut peer = Peer::spawn(&mut command);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    let created = peer.response(2);
    assert!(created.get("error").is_none(), "{created}");
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    peer.send(
        3,
        "session/set_mode",
        json!({"sessionId":id,"modeId":"workspace-write"}),
    );
    assert!(peer.response(3).get("error").is_none());

    let permissions = run_approval_prompt(&mut peer, &id, 4, "ACP_GRANT_ACCESS", |peer, frame| {
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(third.path(), &link).unwrap();
        peer.answer(
            frame,
            json!({"outcome":{"outcome":"selected","optionId":"allow_session"}}),
        );
    });
    assert_eq!(permissions.len(), 1, "{permissions:?}");
    let approval = &permissions[0];
    assert_eq!(approval["params"]["options"], resource_options());
    let title = approval["params"]["toolCall"]["title"].as_str().unwrap();
    assert!(
        title.starts_with(&format!("read dir {}: ", resolved.display())),
        "{title}"
    );
    assert!(
        title.contains(&format!("(requested {})", link.display())),
        "{title}"
    );
    assert!(title.contains("Hook user: Please confirm"), "{title}");
    assert!(
        approval["params"]["toolCall"].get("locations").is_none(),
        "{approval}"
    );
    fs::remove_file(&link).unwrap();

    peer.updates.clear();
    let permissions = run_approval_prompt(&mut peer, &id, 5, "ACP_GRANT_OUTSIDE", |_, frame| {
        panic!("the bound grant must cover the real target without the link: {frame}");
    });
    assert!(permissions.is_empty());
    assert!(completed_grant(&peer), "{:?}", peer.updates);

    peer.updates.clear();
    let permissions = run_approval_prompt(&mut peer, &id, 6, "ACP_GRANT_THIRD", |peer, frame| {
        assert_eq!(frame["params"]["options"], resource_options());
        peer.answer(
            frame,
            json!({"outcome":{"outcome":"selected","optionId":"reject_once"}}),
        );
    });
    assert_eq!(permissions.len(), 1);
    assert!(
        permissions[0]["params"]["toolCall"]["title"]
            .as_str()
            .unwrap()
            .starts_with(&format!("read dir {}: ", third_resolved.display()))
    );

    peer.updates.clear();
    let permissions = run_approval_prompt(&mut peer, &id, 7, "ACP_GRANT_READ", |peer, frame| {
        assert_eq!(frame["params"]["options"], file_options(3));
        assert_eq!(
            frame["params"]["toolCall"]["title"],
            json!(format!(
                "Read {} (resolves to {})",
                read_link.display(),
                resolved_file.display()
            ))
        );
        assert_eq!(
            frame["params"]["toolCall"]["locations"][0]["path"],
            json!(resolved_file)
        );
        peer.answer(
            frame,
            json!({"outcome":{"outcome":"selected","optionId":"allow_once"}}),
        );
    });
    assert_eq!(permissions.len(), 1, "{permissions:?}");
    peer.close();
}

#[test]
fn acp_stdio_recognizes_max_tokens_before_a_late_submit_reply() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(METHODS);
        wire.created();
        let attach = wire.read("session.attach");
        wire.reply(&attach, json!({}));
        let history = wire.read("session.history");
        wire.reply(&history, json!({"events":[],"through":8,"nextAfter":8,"done":true}));
        let submit = wire.read("session.submit");
        let input = event(9, "limited-input", "input", "message", json!({"submission_id":submit["params"]["submissionId"],"user":{"content":[{"type":"text","text":"Hello"}]},"mode":"queue"}));
        let notice = |wire: &mut Wire, value: Value| wire.notice("session.event", json!({"sessionId":"session","branchId":"main","event":value}));
        notice(wire, event(10,"start","turn","start",json!({"turn_id":"limited"})));
        notice(wire, event(11,"consumed","input","consumed",json!({"input_id":"limited-input"})));
        notice(wire, event(12,"model-end","step","model-output-end",json!({"turn_id":"limited","request_id":"model","status":"failed","error":"opaque internal detail","presentation":{"source":"fixture","reason":"max_tokens","action":"Increase the output token limit and retry."}})));
        notice(wire, event(13,"end","turn","end",json!({"turn_id":"limited","status":"completed","reason":"output_limit"})));
        wire.reply(&submit, json!({"event":input}));
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert_eq!(peer.response(2)["result"]["sessionId"], "session");
    peer.send(
        3,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"Hello"}]}),
    );
    let limited = peer.response(3);
    assert_eq!(limited["result"]["stopReason"], "max_tokens", "{limited}");
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_marks_a_rate_limited_turn_before_a_late_submit_reply() {
    for (failure, model_error, turn_error, restarted, next, expected) in [
        (
            Some(
                json!({"kind":"rate_limited","status":429,"attempts":2,"waitedMs":0,"retried":true}),
            ),
            "fixture rate limit",
            "fixture rate limit",
            false,
            false,
            Some("rate_limit"),
        ),
        (
            Some(json!({"kind":"quota_exhausted","status":402,"attempts":1,"waitedMs":0})),
            "fixture quota",
            "fixture quota",
            false,
            false,
            None,
        ),
        (
            None,
            "fixture turn failure",
            "fixture turn failure",
            false,
            false,
            None,
        ),
        (
            Some(
                json!({"kind":"rate_limited","status":429,"attempts":2,"waitedMs":0,"retried":true}),
            ),
            "fixture rate limit",
            "fixture rate limit",
            true,
            false,
            None,
        ),
        (
            Some(
                json!({"kind":"rate_limited","status":429,"attempts":2,"waitedMs":0,"retried":true}),
            ),
            "fixture rate limit",
            "fixture rate limit",
            false,
            true,
            Some("rate_limit"),
        ),
        (
            Some(
                json!({"kind":"rate_limited","status":429,"attempts":2,"waitedMs":0,"retried":true}),
            ),
            "fixture rate limit",
            "capability reloading",
            false,
            false,
            None,
        ),
    ] {
        let home = Home::new();
        let daemon = home.daemon(move |wire| {
            wire.hello(METHODS);
            wire.created();
            let attach = wire.read("session.attach");
            wire.reply(&attach, json!({}));
            let history = wire.read("session.history");
            wire.reply(
                &history,
                json!({"events":[],"through":8,"nextAfter":8,"done":true}),
            );
            let submit = wire.read("session.submit");
            let input = event(
                9,
                "limited-input",
                "input",
                "message",
                json!({"submission_id":submit["params"]["submissionId"],"user":{"content":[{"type":"text","text":"Hello"}]},"mode":"queue"}),
            );
            let notice = |wire: &mut Wire, value: Value| {
                wire.notice(
                    "session.event",
                    json!({"sessionId":"session","branchId":"main","event":value}),
                )
            };
            notice(
                wire,
                event(10, "start", "turn", "start", json!({"turn_id":"limited"})),
            );
            notice(
                wire,
                event(
                    11,
                    "consumed",
                    "input",
                    "consumed",
                    json!({"input_id":"limited-input"}),
                ),
            );
            let mut model = json!({"turn_id":"limited","request_id":"model","status":"failed","error":model_error});
            if let Some(failure) = failure {
                model["failure"] = failure;
            }
            notice(
                wire,
                event(12, "limited", "step", "model-output-end", model),
            );
            let ended = if restarted {
                notice(
                    wire,
                    event(
                        13,
                        "next",
                        "step",
                        "model-start",
                        json!({"turn_id":"limited","request_id":"next"}),
                    ),
                );
                14
            } else {
                13
            };
            notice(
                wire,
                event(
                    ended,
                    "end",
                    "turn",
                    "end",
                    json!({"turn_id":"limited","status":"failed","error":turn_error}),
                ),
            );
            if next {
                notice(
                    wire,
                    event(
                        ended + 1,
                        "later",
                        "step",
                        "model-start",
                        json!({"turn_id":"later","request_id":"later"}),
                    ),
                );
            }
            wire.reply(&submit, json!({"event":input}));
            detached_eof(wire);
        });
        let mut peer = Peer::start(&home);
        peer.initialize();
        peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
        assert_eq!(peer.response(2)["result"]["sessionId"], "session");
        peer.send(
            3,
            "session/prompt",
            json!({"sessionId":"session","prompt":[{"type":"text","text":"Hello"}]}),
        );
        let limited = peer.response(3);
        assert_eq!(limited["error"]["code"], -32001, "{limited}");
        assert_eq!(limited["error"]["message"], turn_error, "{limited}");
        let mut data = json!({"code":"turn_failed"});
        if let Some(kind) = expected {
            data["errorKind"] = json!(kind);
        }
        assert_eq!(limited["error"]["data"], data, "{limited}");
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn acp_stdio_marks_a_recovered_rate_limited_turn() {
    for (turn_error, expected) in [
        ("fixture rate limit", Some("rate_limit")),
        ("capability reloading", None),
    ] {
        let home = Home::new();
        let cwd = fs::canonicalize(&home.0).unwrap();
        let endpoint = home.0.join("rust/daemon.sock");
        let listener = UnixListener::bind(&endpoint).unwrap();
        fs::set_permissions(&endpoint, fs::Permissions::from_mode(0o600)).unwrap();
        let daemon = thread::spawn(move || {
            let mut wire = accept_native(&listener);
            recovery_hello(&mut wire, "first");
            wire.created();
            let attach = wire.read("session.attach");
            wire.reply(&attach, json!({}));
            let history = wire.read("session.history");
            wire.reply(
                &history,
                json!({"events":[],"through":7,"nextAfter":7,"done":true}),
            );
            let submit = wire.read("session.submit");
            let submission = submit["params"]["submissionId"].clone();
            let input = event(
                9,
                "accepted-input",
                "input",
                "message",
                json!({"submission_id":submission.clone(),"user":submit["params"]["user"],"mode":"queue"}),
            );
            let lookup = input.clone();
            wire.reply(&submit, json!({"event":input.clone()}));
            let notice = |wire: &mut Wire, value: Value| {
                wire.notice(
                    "session.event",
                    json!({"sessionId":"session","branchId":"main","event":value}),
                )
            };
            notice(&mut wire, input);
            notice(
                &mut wire,
                event(10, "start", "turn", "start", json!({"turn_id":"owned"})),
            );
            notice(
                &mut wire,
                event(
                    11,
                    "consumed",
                    "input",
                    "consumed",
                    json!({"input_id":"accepted-input"}),
                ),
            );
            drop(wire);

            let end = event(
                13,
                "limited",
                "step",
                "model-output-end",
                json!({"turn_id":"owned","request_id":"model","status":"failed","error":"fixture rate limit","failure":{"kind":"rate_limited","status":429,"attempts":2,"waitedMs":0,"retried":true}}),
            );

            let mut wire = accept_native(&listener);
            recovery_hello(&mut wire, "first");
            wire.2 = false;
            let attach = loop {
                let request = wire.read_any();
                match request["method"].as_str().unwrap_or_default() {
                    "session.input_lookup" => {
                        assert_eq!(request["params"]["submissionId"], submission);
                        wire.reply(
                            &request,
                            json!({"status":"accepted","event":lookup.clone()}),
                        );
                    }
                    "session.attach" => break request,
                    other => panic!("unexpected {other}: {request}"),
                }
            };
            assert_eq!(attach["params"]["expectedCwd"], json!(cwd));
            wire.reply(&attach, json!({}));
            let mut pages = 0;
            let mut reads = 0;
            loop {
                let request = wire.read_any();
                match request["method"].as_str().unwrap_or_default() {
                    "session.history" => {
                        pages += 1;
                        if pages == 1 {
                            wire.reply(
                                &request,
                                json!({"events":[end],"through":14,"nextBefore":13,"nextAfter":13,"done":true}),
                            );
                        } else {
                            wire.reply(
                                &request,
                                json!({"events":[],"through":14,"nextBefore":null,"nextAfter":14,"done":true}),
                            );
                        }
                    }
                    "session.methods" => {
                        wire.reply(&request, json!({"methods":[]}));
                    }
                    "session.turn.get" => {
                        reads += 1;
                        if reads == 1 {
                            assert!(request["params"].get("turnId").is_none());
                            wire.reply(
                                &request,
                                json!({"branchId":"main","through":14,"turn":null,"output":null}),
                            );
                        } else {
                            assert!(
                                request["params"].get("turnId").is_some()
                                    || request["params"].get("inputId").is_some(),
                                "{request}"
                            );
                            wire.reply(
                                &request,
                                json!({"branchId":"main","through":14,"turn":{"turnId":"owned","sequence":14,"ended":true,"outcome":{"status":"failed","error":turn_error}},"output":null}),
                            );
                            break;
                        }
                    }
                    other => panic!("unexpected {other}: {request}"),
                }
            }
            detached_eof(&mut wire);
        });
        let mut peer = Peer::start(&home);
        peer.initialize();
        peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
        peer.response(2);
        peer.send(
            3,
            "session/prompt",
            json!({"sessionId":"session","prompt":[{"type":"text","text":"Once"}]}),
        );
        let failed = peer.response(3);
        assert_eq!(failed["error"]["code"], -32001, "{failed}");
        assert_eq!(failed["error"]["message"], turn_error, "{failed}");
        let mut data = json!({"code":"turn_failed"});
        if let Some(kind) = expected {
            data["errorKind"] = json!(kind);
        }
        assert_eq!(failed["error"]["data"], data, "{failed}");
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn acp_stdio_answers_end_turn_after_a_recovered_output_limit() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        wire.hello(METHODS);
        wire.created();
        let attach = wire.read("session.attach");
        wire.reply(&attach, json!({}));
        let history = wire.read("session.history");
        wire.reply(&history, json!({"events":[],"through":8,"nextAfter":8,"done":true}));
        let submit = wire.read("session.submit");
        let input = event(9, "recovered-input", "input", "message", json!({"submission_id":submit["params"]["submissionId"],"user":{"content":[{"type":"text","text":"Hello"}]},"mode":"queue"}));
        let notice = |wire: &mut Wire, value: Value| wire.notice("session.event", json!({"sessionId":"session","branchId":"main","event":value}));
        notice(wire, event(10,"start","turn","start",json!({"turn_id":"recovered"})));
        notice(wire, event(11,"consumed","input","consumed",json!({"input_id":"recovered-input"})));
        notice(wire, event(12,"limited","step","model-output-end",json!({"turn_id":"recovered","request_id":"first","status":"failed","error":"opaque internal detail","failure":{"kind":"output_limit","attempts":1,"waitedMs":0}})));
        notice(wire, event(13,"continued","step","model-output-end",json!({"turn_id":"recovered","request_id":"second","status":"completed","finish_reason":"end_turn"})));
        notice(wire, event(14,"end","turn","end",json!({"turn_id":"recovered","status":"completed","reason":"end_turn"})));
        wire.reply(&submit, json!({"event":input}));
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert_eq!(peer.response(2)["result"]["sessionId"], "session");
    peer.send(
        3,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"Hello"}]}),
    );
    let recovered = peer.response(3);
    assert_eq!(recovered["result"]["stopReason"], "end_turn", "{recovered}");
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_correlates_the_consumed_input_and_deduplicates_unicode_progress() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        let hello = wire.read("hello");
        assert_eq!(hello["params"]["clientKind"], "other");
        assert_eq!(hello["params"]["clientName"], "AcpGateway");
        wire.2 = true;
        let mut methods = vec!["session.create", "session.history", "session.history.latestTurn"];
        methods.extend_from_slice(METHODS);
        wire.reply(&hello, json!({"instanceId":"fixture","serverVersion":env!("CARGO_PKG_VERSION"),"protocolVersion":3,"daemonProfile":{"kind":"product"},"features":methods}));
        let create = wire.read("session.create");
        wire.reply(&create, json!({"sessionId":"session","sequence":7,"model":{"providerId":"fixture","modelId":"fixture"}}));
        let attach = wire.read("session.attach");
        wire.reply(&attach, json!({}));
        let history = wire.read("session.history");
        wire.reply(&history, json!({"events":[],"through":7,"nextAfter":7,"done":true}));
        let submit = wire.read("session.submit");
        assert_eq!(submit["params"]["mode"], "queue");
        let input = event(9, "owned-input", "input", "message", json!({"submission_id":submit["params"]["submissionId"],"user":{"content":[{"type":"text","text":"Hello"}]},"blocks":[],"mode":"queue"}));
        let notice = |wire: &mut Wire, value: Value| wire.notice("session.event", json!({"sessionId":"session","branchId":"main","event":value}));
        notice(wire, event(8,"other-start","turn","start",json!({"turn_id":"other"})));
        notice(wire, input.clone());
        notice(wire, event(10,"other-end","turn","end",json!({"turn_id":"other","status":"completed","reason":"end_turn"})));
        wire.reply(&submit, json!({"session_id":"session","event":input}));
        notice(wire, event(11,"owned-start","turn","start",json!({"turn_id":"owned"})));
        notice(wire, event(12,"consumed","input","consumed",json!({"input_id":"owned-input"})));
        notice(wire, event(13,"model-start","step","model-start",json!({"turn_id":"owned","request_id":"model"})));
        wire.notice("session.model.progress", json!({"sessionId":"session","branchId":"main","requestId":"model","text":"A🦀","textOffset":0,"thinking":"","thinkingOffset":0}));
        notice(wire, event(14,"text-a","step","text",json!({"turn_id":"owned","request_id":"model","delta":"A"})));
        wire.notice("session.model.progress", json!({"sessionId":"session","branchId":"main","requestId":"model","text":"🦀B","textOffset":1,"thinking":"","thinkingOffset":0}));
        notice(wire, event(15,"text-b","step","text",json!({"turn_id":"owned","request_id":"model","delta":"🦀B"})));
        notice(wire, event(16,"owned-end","turn","end",json!({"turn_id":"owned","status":"completed","reason":"end_turn"})));
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert_eq!(peer.response(2)["result"]["sessionId"], "session");
    peer.send(
        3,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"Hello"}]}),
    );
    let response = peer.response(3);
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
    let chunks: Vec<&Value> = peer
        .updates
        .iter()
        .map(|frame| &frame["params"]["update"])
        .filter(|update| update["sessionUpdate"] == "agent_message_chunk")
        .collect();
    let text: String = chunks
        .iter()
        .map(|update| update["content"]["text"].as_str().unwrap())
        .collect();
    assert_eq!(text, "A🦀B");
    assert_eq!(
        chunks
            .iter()
            .map(|update| update["messageId"].clone())
            .collect::<Vec<_>>(),
        vec![json!("model"); chunks.len()],
        "a committed delta and a replacing progress preview name the same message"
    );
    assert!(
        !peer
            .updates
            .iter()
            .any(|frame| frame["params"]["update"]["sessionUpdate"] == "user_message_chunk")
    );
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_load_coalesces_fixed_head_replay_and_rejects_unsupported_inputs() {
    for display in [false, true] {
        let home = Home::new();
        let cwd = home.0.clone();
        let (release_history, requests_handled) = mpsc::channel();
        let daemon = home.daemon(move |wire| {
        let mut methods = METHODS.to_vec();
        if display { methods.extend(["session.history.display", "session.history.detail", "session.history.display.tail", "session.history.display.transcript"]); }
        wire.hello(&methods);
        let method = if display { "session.history.display" } else { "session.history" };
        let field = if display { "items" } else { "events" };
        let attach = wire.read("session.attach");
        assert_eq!(attach["params"]["expectedCwd"],json!(cwd));
        assert_eq!(attach["params"].get("display"), display.then_some(&json!(true)));
        wire.reply(&attach, json!({"title":"Saved title","titleRevision":2}));
        let first = wire.read(method);
        assert_eq!(first["params"].get("tail"),display.then_some(&json!(true)));
        assert_eq!(first["params"].get("transcript"), display.then_some(&json!(true)));
        assert_eq!(first["params"]["limit"], if display { 32 } else { 64 });
        assert!(first["params"].get("through").is_none());
        requests_handled.recv_timeout(PATIENCE).unwrap();
        wire.reply(
            &first,
            json!({(field):[],"through":9,"nextBefore":9,"nextAfter":9,"done":false}),
        );
        let second = wire.read(method);
        assert_eq!(second["params"]["limit"], 64);
        assert_eq!(second["params"]["through"], 9);
        assert_eq!(second["params"]["before"], 9);
        let text = event(
            3,
            "answer",
            "step",
            "text",
            json!({"turn_id":"turn","request_id":"request","delta":"saved answer"}),
        );
        wire.notice(
            "session.event",
            json!({"sessionId":"saved","branchId":"main","event":text}),
        );
        if display {
            wire.notice("session.event", json!({"sessionId":"saved","branchId":"main","event":event(6,"compact-6","context","compaction-start",json!({"through":5,"trigger":"manual","strategy":"summary"}))}));
            wire.notice("session.display", json!({"sessionId":"saved","branchId":"main","item":event(7,"compact-7","display","compaction",json!({"start":6,"strategy":"summary"}))}));
            wire.notice("session.event", json!({"sessionId":"saved","branchId":"main","event":event(10,"compact-10","context","compaction-start",json!({"through":9,"trigger":"manual","strategy":"summary"}))}));
            for _ in 0..2 {
                wire.notice("session.display", json!({"sessionId":"saved","branchId":"main","item":event(11,"compact-11","display","compaction",json!({"start":10,"strategy":"summary"}))}));
            }
        }
        wire.reply(
            &second,
            json!({(field):if display { vec![text,
                event(6,"compact-6","context","compaction-start",json!({"through":5,"trigger":"manual","strategy":"summary"})),
                event(7,"compact-7","display","compaction",json!({"start":6,"strategy":"summary"})),
                event(8,"compact-8","display","compaction",json!({"strategy":"summary"}))
            ] } else { vec![text] },"through":9,"nextBefore":1,"nextAfter":8,"done":true}),
        );
        detached_eof(wire);
    });
        let mut peer = Peer::start(&home);
        peer.initialize();
        peer.send(
            2,
            "session/load",
            json!({"sessionId":"saved","cwd":home.0,"mcpServers":[
                {"type":"http","name":"client","url":"http://127.0.0.1:9/mcp","headers":[]}
            ]}),
        );
        peer.send(
            3,
            "session/resume",
            json!({"sessionId":"saved","cwd":home.0,"mcpServers":[
                {"name":"client","command":"unused-client-mcp","args":[],"env":[]}
            ]}),
        );
        peer.send(
            4,
            "session/new",
            json!({"cwd":home.0,"mcpServers":[],"additionalDirectories":[home.0]}),
        );
        assert_eq!(
            peer.response(4)["error"]["data"]["code"],
            "unsupported_additional_directories"
        );
        release_history.send(()).unwrap();
        assert!(peer.response(2).get("error").is_none());
        assert!(peer.response(3).get("error").is_none());
        peer.send(5, "session/prompt", json!({"sessionId":"saved","prompt":[{"type":"audio","data":"AA==","mimeType":"audio/wav"}]}));
        assert!(peer.response(5).get("error").is_some());
        assert!(peer.commands().is_empty());
        assert_eq!(
            peer.updates.len(),
            if display { 8 } else { 3 },
            "live copy of replayed fact must be suppressed"
        );
        assert_eq!(
            peer.updates[0]["params"]["update"]["content"]["text"],
            "saved answer"
        );
        assert!(
            peer.updates
                .iter()
                .any(|update| update["params"]["update"]["title"] == "Saved title")
        );
        if display {
            let activities: Vec<_> = peer
                .updates
                .iter()
                .map(|update| &update["params"]["update"])
                .filter(|update| {
                    update["_meta"]["lody"]["activity"]["kind"] == "context_compaction"
                })
                .collect();
            assert_eq!(
                activities.len(),
                5,
                "replay/live duplicates do not repeat activities: {activities:?}"
            );
            for start in [6, 10] {
                let id = json!(["compaction", start]).to_string();
                let pair: Vec<_> = activities
                    .iter()
                    .filter(|update| update["toolCallId"] == id)
                    .collect();
                assert_eq!(pair.len(), 2, "{pair:?}");
                assert_eq!(pair[0]["status"], "in_progress");
                assert_eq!(pair[1]["status"], "completed");
                assert_eq!(pair[1]["_meta"]["lody"]["activity"]["automatic"], false);
                assert!(
                    pair[1].get("rawOutput").is_none(),
                    "summary has no full diagnostics"
                );
            }
            assert!(
                activities
                    .iter()
                    .any(|update| update["toolCallId"] == r#"["compaction",8]"#
                        && update["status"] == "completed")
            );
        }
        peer.close();
        daemon.join().unwrap();
    }
}

#[derive(Clone, Copy, PartialEq)]
enum TitleSetting {
    Enabled,
    Disabled,
    Unreadable,
    Unsupported,
}

fn lody_initialize(declared: bool, mixed: bool) -> Value {
    if !declared {
        return json!({"protocolVersion":1,"clientCapabilities":{}});
    }
    if mixed {
        json!({
            "protocolVersion":2,
            "info":{"name":"lody","title":"Lody","version":"2.0.0"},
            "capabilities":{"_meta":{"lody":{"elicitation":{"version":1}}}},
            "clientCapabilities":{"terminal":false,"fs":{"readTextFile":false,"writeTextFile":false}},
            "clientInfo":{"name":"lody","title":"Lody","version":"1"}
        })
    } else {
        json!({"protocolVersion":1,"clientCapabilities":{"_meta":{"lody":{"subagentEvents":{"version":1}}}}})
    }
}

fn title_update(peer: &mut Peer, session: &str, title: &str) -> Value {
    peer.wait_update("a title update", &|frame| {
        let update = &frame["params"]["update"];
        frame["params"]["sessionId"] == json!(session)
            && update["sessionUpdate"] == "session_info_update"
            && update["title"] == json!(title)
    })
}

fn assert_title_update(
    peer: &mut Peer,
    session: &str,
    title: &str,
    source: Option<&str>,
    case: &str,
) {
    let update = title_update(peer, session, title);
    let update = &update["params"]["update"];
    match source {
        Some(source) => assert_eq!(
            update["_meta"]["lody"]["titleSource"],
            json!(source),
            "{case}: {update}"
        ),
        None => assert!(
            update.get("_meta").is_none(),
            "{case}: a title of unknown provenance carries no source: {update}"
        ),
    }
}

fn response_within(peer: &mut Peer, id: i64, limit: Duration) -> Value {
    let deadline = Instant::now() + limit;
    loop {
        let Some(frame) = peer.frame_before(deadline) else {
            panic!("the reply to request {id} did not arrive within {limit:?}");
        };
        if frame.get("id") == Some(&json!(id)) {
            return frame;
        }
        if frame["method"] == "$/cancel_request" {
            continue;
        }
        assert!(
            matches!(
                frame["method"].as_str(),
                Some("session/update" | "_lody/subagents/event")
            ),
            "{frame}"
        );
        peer.updates.push(frame);
    }
}

#[test]
fn acp_stdio_lody_titles_carry_their_source_and_the_handshake_announces_it() {
    for (case, declared, mixed, setting, announces) in [
        (
            "an enabled automatic title",
            true,
            false,
            TitleSetting::Enabled,
            true,
        ),
        (
            "automatic titles turned off",
            true,
            false,
            TitleSetting::Disabled,
            false,
        ),
        (
            "an unreadable automatic title setting",
            true,
            false,
            TitleSetting::Unreadable,
            false,
        ),
        (
            "an App Server without settings",
            true,
            false,
            TitleSetting::Unsupported,
            false,
        ),
        (
            "a version two first packet",
            true,
            true,
            TitleSetting::Enabled,
            true,
        ),
        (
            "a client without the extension",
            false,
            false,
            TitleSetting::Enabled,
            false,
        ),
    ] {
        let home = Home::new();
        let daemon = home.daemon(move |wire| {
            let mut features = METHODS.to_vec();
            if setting != TitleSetting::Unsupported {
                features.push("settings.read");
            }
            wire.hello(&features);
            if declared && setting != TitleSetting::Unsupported {
                let read = wire.read("settings.read");
                assert_eq!(
                    read["params"],
                    json!({"source":"session-title","scope":"user"}),
                    "{case}"
                );
                match setting {
                    TitleSetting::Enabled => wire.reply(
                        &read,
                        json!({"revision":"one","document":{"enabled":true,"maxLength":80,"model":null}}),
                    ),
                    TitleSetting::Disabled => wire.reply(
                        &read,
                        json!({"revision":"one","document":{"enabled":false,"maxLength":80,"model":null}}),
                    ),
                    _ => wire.send(json!({"jsonrpc":"2.0","id":read["id"],"error":{"code":-32602,"message":"Unknown settings source","data":{"appError":"unknown_settings_source"}}})),
                }
            }
            let create = wire.read("session.create");
            wire.reply(
                &create,
                json!({"sessionId":"session","sequence":8,"model":{"providerId":"test","modelId":"model"}}),
            );
            for (id, title, source) in [
                ("session", "Automatic", Some("auto")),
                ("loaded-auto", "Loaded automatic", Some("auto")),
                ("loaded-manual", "Loaded typed", Some("manual")),
                ("unknown-source", "Unknown", Some("fallback")),
                ("missing-source", "Untagged", None),
            ] {
                let attach = wire.read("session.attach");
                assert_eq!(attach["params"]["sessionId"], json!(id), "{case}");
                let mut reply = json!({"title":title,"titleRevision":2});
                if let Some(source) = source {
                    reply["titleSource"] = json!(source);
                }
                wire.reply(&attach, reply);
                let history = wire.read("session.history");
                assert_eq!(history["params"]["sessionId"], json!(id), "{case}");
                wire.reply(
                    &history,
                    json!({"events":[],"through":8,"nextAfter":8,"done":true}),
                );
                if id == "loaded-auto" {
                    wire.notice("session.notice", json!({"sessionId":"session","source":"SessionStore","kind":"title","data":{"title":"Typed","titleRevision":3,"titleSource":"manual"}}));
                }
                if id == "missing-source" {
                    wire.notice("session.notice", json!({"sessionId":"session","source":"SessionStore","kind":"title","data":{"title":"Mystery","titleRevision":4,"titleSource":"fallback"}}));
                    wire.notice("session.notice", json!({"sessionId":"session","source":"SessionStore","kind":"title","data":{"title":"Final","titleRevision":5}}));
                }
            }
            detached_eof(wire);
        });
        let mut peer = Peer::start(&home);
        peer.send(1, "initialize", lody_initialize(declared, mixed));
        let initialize = peer.response(1);
        assert!(initialize.get("error").is_none(), "{case}: {initialize}");
        let announced = announces.then(|| json!({"version":1}));
        assert_eq!(
            initialize["result"]["agentCapabilities"]["_meta"]["lody"].get("sessionTitle"),
            announced.as_ref(),
            "{case}: {initialize}"
        );
        peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
        let created = peer.response(2);
        assert!(created.get("error").is_none(), "{case}: {created}");
        let generated = declared.then_some("generated");
        assert_title_update(&mut peer, "session", "Automatic", generated, case);
        peer.send(
            3,
            "session/load",
            json!({"sessionId":"loaded-auto","cwd":home.0,"mcpServers":[]}),
        );
        let loaded = peer.response(3);
        assert!(loaded.get("error").is_none(), "{case}: {loaded}");
        assert_title_update(
            &mut peer,
            "loaded-auto",
            "Loaded automatic",
            generated,
            case,
        );
        assert_title_update(
            &mut peer,
            "session",
            "Typed",
            declared.then_some("explicit"),
            case,
        );
        peer.send(
            4,
            "session/resume",
            json!({"sessionId":"loaded-manual","cwd":home.0,"mcpServers":[]}),
        );
        let resumed = peer.response(4);
        assert!(resumed.get("error").is_none(), "{case}: {resumed}");
        assert_title_update(
            &mut peer,
            "loaded-manual",
            "Loaded typed",
            declared.then_some("explicit"),
            case,
        );
        peer.send(
            5,
            "session/load",
            json!({"sessionId":"unknown-source","cwd":home.0,"mcpServers":[]}),
        );
        let unknown = peer.response(5);
        assert!(unknown.get("error").is_none(), "{case}: {unknown}");
        assert_title_update(&mut peer, "unknown-source", "Unknown", None, case);
        peer.send(
            6,
            "session/resume",
            json!({"sessionId":"missing-source","cwd":home.0,"mcpServers":[]}),
        );
        let missing = peer.response(6);
        assert!(missing.get("error").is_none(), "{case}: {missing}");
        assert_title_update(&mut peer, "missing-source", "Untagged", None, case);
        assert_title_update(&mut peer, "session", "Mystery", None, case);
        assert_title_update(&mut peer, "session", "Final", None, case);
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn acp_stdio_lody_reads_a_generated_title_from_the_product_daemon() {
    let home = Home::new();
    let _daemon = OwnedDaemon(home.0.join("rust/daemon.sock"));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let model = thread::spawn(move || {
        let mut titles = 0;
        let mut turns = 0;
        while titles < 1 || turns < 1 {
            let deadline = Instant::now() + PATIENCE;
            let stream = accepted(&listener, deadline)
                .expect("the production daemon did not request the model");
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(PATIENCE)).unwrap();
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            stream.read_line(&mut line).unwrap();
            assert!(line.starts_with("POST /v1/chat/completions "), "{line}");
            let mut length = 0;
            loop {
                line.clear();
                stream.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                let (name, value) = line.split_once(':').unwrap();
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut bytes = vec![0; length];
            stream.read_exact(&mut bytes).unwrap();
            let request: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(request["model"], "fixture-model");
            let (response, finish) = if title_request_input(&request).is_some() {
                titles += 1;
                ("ACP_TITLE_FROM_DIM", "stop")
            } else {
                assert!(
                    request["messages"]
                        .to_string()
                        .contains("ACP_TITLE_REQUEST"),
                    "{request}"
                );
                turns += 1;
                ("ACP_TITLE_OK", "stop")
            };
            let chunk = |delta: Value, finish: Value| {
                json!({"id":"fixture-response","object":"chat.completion.chunk","model":"fixture-model","choices":[{"index":0,"delta":delta,"finish_reason":finish}]}).to_string()
            };
            let data = format!(
                "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                chunk(json!({"role":"assistant","content":response}), Value::Null),
                chunk(json!({}), json!(finish))
            );
            write!(
                stream.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",
                data.len()
            )
            .unwrap();
            stream.get_mut().flush().unwrap();
        }
    });
    let config = home.0.join("model.json");
    fs::write(&config, json!({"defaultModel":{"providerId":"local","modelId":"fixture-model"},"providers":[{"id":"local","kind":"openai-compatible","baseUrl":format!("http://{address}/v1"),"models":[{"id":"fixture-model","contextWindow":128000,"maxOutputTokens":4096,"config":{"maxTokens":256}}]}]}).to_string()).unwrap();
    let connect = || {
        let mut command = home.command();
        command
            .args(["--model-config", config.to_str().unwrap(), "acp"])
            .env_remove("RUST_LOG");
        Peer::spawn(&mut command)
    };
    let lody = json!({"protocolVersion":1,"clientCapabilities":{"_meta":{"lody":{}}}});
    let mut peer = connect();
    peer.send(1, "initialize", lody.clone());
    let initialize = peer.response(1);
    assert!(initialize.get("error").is_none(), "{initialize}");
    assert_eq!(
        initialize["result"]["agentCapabilities"]["_meta"]["lody"]["sessionTitle"],
        json!({"version":1}),
        "{initialize}"
    );
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    let created = peer.response(2);
    assert!(created.get("error").is_none(), "{created}");
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    peer.send(
        3,
        "session/prompt",
        json!({"sessionId":id,"prompt":[{"type":"text","text":"ACP_TITLE_REQUEST"}]}),
    );
    let reply = peer.response(3);
    assert_eq!(reply["result"]["stopReason"], "end_turn", "{reply}");
    let update = title_update(&mut peer, &id, "ACP_TITLE_FROM_DIM");
    assert_eq!(
        update["params"]["update"]["_meta"]["lody"]["titleSource"], "generated",
        "{update}"
    );
    peer.close();
    model.join().unwrap();

    for (request, method) in [(2, "session/load"), (3, "session/resume")] {
        let mut peer = connect();
        peer.send(1, "initialize", lody.clone());
        assert!(peer.response(1).get("error").is_none());
        peer.send(
            request,
            method,
            json!({"sessionId":id,"cwd":home.0,"mcpServers":[]}),
        );
        let attached = peer.response(request);
        assert!(attached.get("error").is_none(), "{method}: {attached}");
        let update = title_update(&mut peer, &id, "ACP_TITLE_FROM_DIM");
        assert_eq!(
            update["params"]["update"]["_meta"]["lody"]["titleSource"], "generated",
            "{method}: {update}"
        );
        peer.close();
    }

    let mut peer = connect();
    peer.send(1, "initialize", lody.clone());
    assert!(peer.response(1).get("error").is_none());
    peer.send(
        2,
        "session/resume",
        json!({"sessionId":id,"cwd":home.0,"mcpServers":[]}),
    );
    assert!(peer.response(2).get("error").is_none());
    let mut native = BufReader::new(UnixStream::connect(home.0.join("rust/daemon.sock")).unwrap());
    native.get_ref().set_read_timeout(Some(PATIENCE)).unwrap();
    let mut next = 0;
    let mut call = |method: &str, params: Value| {
        next += 1;
        writeln!(
            native.get_mut(),
            "{}",
            json!({"jsonrpc":"2.0","id":next,"method":method,"params":params})
        )
        .unwrap();
        loop {
            let mut line = String::new();
            assert_ne!(native.read_line(&mut line).unwrap(), 0);
            let reply: Value = serde_json::from_str(&line).unwrap();
            if reply["id"] == next {
                assert!(reply.get("result").is_some(), "{method}: {reply}");
                break reply["result"].clone();
            }
        }
    };
    call("hello", json!({"protocolVersion":4,"clientKind":"cli"}));
    let renamed = call(
        "session.rename",
        json!({"sessionId":id,"title":"Typed name"}),
    );
    assert_eq!(renamed["titleSource"], "manual", "{renamed}");
    let update = title_update(&mut peer, &id, "Typed name");
    assert_eq!(
        update["params"]["update"]["_meta"]["lody"]["titleSource"], "explicit",
        "{update}"
    );
    peer.close();

    let mut peer = connect();
    peer.send(1, "initialize", lody);
    assert!(peer.response(1).get("error").is_none());
    peer.send(
        2,
        "session/load",
        json!({"sessionId":id,"cwd":home.0,"mcpServers":[]}),
    );
    let loaded = peer.response(2);
    assert!(loaded.get("error").is_none(), "{loaded}");
    let update = title_update(&mut peer, &id, "Typed name");
    assert_eq!(
        update["params"]["update"]["_meta"]["lody"]["titleSource"], "explicit",
        "{update}"
    );
    peer.close();
}

#[test]
fn acp_stdio_lody_handshake_does_not_wait_for_an_optional_title_setting() {
    let home = Home::new();
    let (asking, asked) = std::sync::mpsc::sync_channel(0);
    let (release, released) = std::sync::mpsc::sync_channel(0);
    let daemon = home.daemon(move |wire| {
        let mut features = METHODS.to_vec();
        features.push("settings.read");
        wire.hello(&features);
        let read = wire.read("settings.read");
        assert_eq!(
            read["params"],
            json!({"source":"session-title","scope":"user"})
        );
        asking.send(()).unwrap();
        released.recv_timeout(PATIENCE).unwrap();
        wire.reply(
            &read,
            json!({"revision":"one","document":{"enabled":true,"maxLength":80,"model":null}}),
        );
        let create = wire.read("session.create");
        wire.reply(
            &create,
            json!({"sessionId":"session","sequence":8,"model":{"providerId":"test","modelId":"model"}}),
        );
        let attach = wire.read("session.attach");
        wire.reply(&attach, json!({}));
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.send(1, "initialize", lody_initialize(true, false));
    asked.recv_timeout(PATIENCE).unwrap();
    let initialize = response_within(&mut peer, 1, Duration::from_secs(5));
    assert!(initialize.get("error").is_none(), "{initialize}");
    assert!(
        initialize["result"]["agentCapabilities"]["_meta"]["lody"]
            .get("sessionTitle")
            .is_none(),
        "{initialize}"
    );
    release.send(()).unwrap();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    let created = peer.response(2);
    assert!(created.get("error").is_none(), "{created}");
    assert_eq!(created["result"]["sessionId"], "session");
    peer.send(3, "initialize", lody_initialize(true, false));
    let again = peer.response(3);
    assert_eq!(again["error"]["code"], json!(-32600), "{again}");
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_lody_recovery_reports_the_latest_title_source() {
    let home = Home::new();
    let cwd = fs::canonicalize(&home.0).unwrap();
    let endpoint = home.0.join("rust/daemon.sock");
    let listener = UnixListener::bind(&endpoint).unwrap();
    fs::set_permissions(&endpoint, fs::Permissions::from_mode(0o600)).unwrap();
    let (restored, wait_restored) = std::sync::mpsc::sync_channel(0);
    let (drop_connection, drop_requested) = std::sync::mpsc::sync_channel(0);
    let daemon = thread::spawn(move || {
        let mut wire = accept_native(&listener);
        recovery_hello(&mut wire, "first");
        wire.created();
        let attach = wire.read("session.attach");
        assert_eq!(attach["params"]["sessionId"], "session");
        assert!(attach["params"].get("expectedCwd").is_none());
        wire.reply(&attach, json!({}));
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        let methods = wire.read("session.methods");
        wire.reply(&methods, json!({"methods":[]}));
        let turn = wire.read("session.turn.get");
        wire.reply(
            &turn,
            json!({"branchId":"main","through":8,"turn":null,"output":null}),
        );
        drop_requested.recv_timeout(PATIENCE).unwrap();
        drop(wire);
        let mut wire = accept_native(&listener);
        recovery_hello(&mut wire, "first");
        restored.send(()).unwrap();
        let attach = wire.read("session.attach");
        assert_eq!(attach["params"]["sessionId"], "session");
        assert_eq!(attach["params"]["expectedCwd"], json!(cwd));
        wire.reply(
            &attach,
            json!({"title":"Recovered typed","titleRevision":3,"titleSource":"manual"}),
        );
        wire.notice("session.notice", json!({"sessionId":"session","source":"SessionStore","kind":"title","data":{"title":"Recovered auto","titleRevision":4,"titleSource":"auto"}}));
        let history = wire.read("session.history");
        assert_eq!(history["params"]["latestTurn"], true);
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        let methods = wire.read("session.methods");
        wire.reply(&methods, json!({"methods":[]}));
        let turn = wire.read("session.turn.get");
        wire.reply(
            &turn,
            json!({"branchId":"main","through":8,"turn":null,"output":null}),
        );
        detached_eof(&mut wire);
    });
    let mut peer = Peer::start(&home);
    peer.send(1, "initialize", lody_initialize(true, false));
    assert!(peer.response(1).get("error").is_none());
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    let created = peer.response(2);
    assert!(created.get("error").is_none(), "{created}");
    drop_connection.send(()).unwrap();
    wait_restored.recv_timeout(PATIENCE).unwrap();
    let typed = title_update(&mut peer, "session", "Recovered typed");
    assert_eq!(
        typed["params"]["update"]["_meta"]["lody"]["titleSource"], "explicit",
        "{typed}"
    );
    let generated = title_update(&mut peer, "session", "Recovered auto");
    assert_eq!(
        generated["params"]["update"]["_meta"]["lody"]["titleSource"], "generated",
        "{generated}"
    );
    let titles: Vec<_> = peer
        .updates
        .iter()
        .filter(|frame| {
            frame["params"]["sessionId"] == json!("session")
                && frame["params"]["update"]["sessionUpdate"] == "session_info_update"
        })
        .collect();
    assert_eq!(
        titles
            .iter()
            .map(|frame| frame["params"]["update"]["title"].clone())
            .collect::<Vec<_>>(),
        vec![json!("Recovered typed"), json!("Recovered auto")],
        "one snapshot title, then the buffered notice: {titles:?}"
    );
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn tui_reports_max_tokens_action_and_accepts_the_next_prompt() {
    for same_failure in [true, false] {
        let home = Home::new();
        let daemon = home.daemon(move |wire| {
        wire.hello(&[]);
        let attach = wire.read("session.attach");
        wire.reply(&attach, attach_record(&attach));
        let history = wire.read("session.history");
        wire.reply(&history, json!({"events":[
            {"id":"limited-model","sequence":9,"create_at":1,"type":"step","name":"model-output-end","data":{"turn_id":"limited","request_id":"limited-request","status":"failed","error":"private model detail","presentation":{"source":"local","reason":"max_tokens","serverMessage":"local/model stopped at max_tokens","action":"Increase the output token limit and retry"}}},
            {"id":"limited-turn","sequence":10,"create_at":1,"type":"turn","name":"end","data":{"turn_id":"limited","status":"failed","error":if same_failure { "private model detail" } else { "independent turn failure" }}}
        ],"through":10,"nextAfter":10,"done":true}));
        for _ in 0..2 {
            let request = wire.read_any();
            match request["method"].as_str() {
                Some("account.providers") => wire.reply(&request, json!([])),
                Some("session.context.usage") => wire.reply(&request, Value::Null),
                method => panic!("unexpected request {method:?}"),
            }
        }
        let submit = wire.read("session.submit");
        assert_eq!(submit["params"]["text"], "try again");
        wire.reply(&submit, json!({"event":{}}));
        wire.event(11, "text", json!({"turn_id":"next","request_id":"next-request","delta":"the next turn answers"}));
        wire.end(json!({"turn_id":"next","status":"completed","reason":"fixture"}));
        let mut line = String::new();
        while wire.0.read_line(&mut line).is_ok_and(|read| read > 0) {
            line.clear();
        }
    });
        let mut terminal = Terminal::resume_tui(home.command());
        terminal.until("Increase the output token");
        terminal.until("limit and retry");
        assert!(!terminal.transcript.contains("private model detail"));
        if !same_failure {
            terminal.until("independent turn failure");
        }
        terminal.write(b"try again\r");
        terminal.until("the next turn answers");
        terminal.write(b"/exit\r");
        terminal.until("Bye!");
        assert!(terminal.wait().success());
        daemon.join().unwrap();
        if same_failure {
            assert!(!terminal.transcript.contains("turn failed:"));
        }
        assert!(!terminal.transcript.contains("private model detail"));
    }
}

#[test]
fn acp_stdio_member_approval_shows_the_original_action_and_rechecks_before_allowing() {
    for (failure, recheck) in [
        (None, false),
        (Some(-32601), false),
        (Some(-32000), false),
        (Some(-32000), true),
    ] {
        let home = Home::new();
        let daemon = home.daemon(move |wire| {
        let mut methods = METHODS.to_vec(); methods.push("session.collaboration.approval.get"); wire.hello(&methods);
        wire.created();
        let attach = wire.read("session.attach"); wire.reply(&attach, json!({}));
        let history = wire.read("session.history"); wire.reply(&history, json!({"events":[],"through":8,"nextAfter":8,"done":true}));
        let submit = wire.read("session.submit");
        let input = event(9,"input","input","message",json!({"submission_id":submit["params"]["submissionId"],"user":submit["params"]["user"],"mode":"queue"}));
        wire.reply(&submit,json!({"event":input}));
        wire.notice("session.event", json!({"sessionId":"session","branchId":"main","event":event(10,"start","turn","start",json!({"turn_id":"turn"}))}));
        wire.notice("session.event", json!({"sessionId":"session","branchId":"main","event":event(11,"consumed","input","consumed",json!({"input_id":"input"}))}));
        wire.notice("approval.request", json!({"sessionId":"session","branchId":"review","requestId":"outer","call":{"name":"member_approval_allow","input":{"approvalId":"route"}},"reason":"Leader admission"}));
        let detail = wire.read("session.collaboration.approval.get");
        assert_eq!(detail["params"], json!({"sessionId":"session","branchId":"review","requestId":"outer"}));
        if let Some(code) = failure.filter(|_| !recheck) {
            wire.send(json!({"jsonrpc":"2.0","id":detail["id"],"error":{"code":code,"message":"Details unavailable","data":{"appError":"service_reloading"}}}));
        } else {
        wire.reply(&detail, json!({"state":"pending","approvalId":"route","descriptor":{"delegationId":"delegation","member":{"agentId":"reviewer","sessionId":"member","branchId":"main"},"requestId":"original","call":{"name":"exec","input":{"command":"cargo test original action"}},"reason":"Member process request"}}));
        let detail = wire.read("session.collaboration.approval.get");
        if let Some(code) = failure {
            wire.send(json!({"jsonrpc":"2.0","id":detail["id"],"error":{"code":code,"message":"Details unavailable","data":{"appError":"service_reloading"}}}));
        } else {
            wire.reply(&detail, json!({"state":"ended"}));
        }
        }
        let response = wire.read("approval.respond");
        assert_eq!(response["params"], json!({"sessionId":"session","branchId":"review","requestId":"outer","decision":"deny"}));
        wire.reply(&response, json!({}));
        wire.notice("approval.resolved", json!({"sessionId":"session","branchId":"review","requestId":"outer","decision":"deny"}));
        wire.notice("session.event", json!({"sessionId":"session","branchId":"main","event":event(12,"end","turn","end",json!({"turn_id":"turn","status":"completed","reason":"end_turn"}))}));
        detached_eof(wire);
    });
        let mut peer = Peer::start(&home);
        peer.initialize();
        peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
        assert!(peer.response(2).get("error").is_none());
        peer.send(
            3,
            "session/prompt",
            json!({"sessionId":"session","prompt":[{"type":"text","text":"work"}]}),
        );
        loop {
            let frame = peer.frame();
            if frame["method"] != "session/request_permission" {
                continue;
            }
            let _: acp::RequestPermissionRequest =
                serde_json::from_value(frame["params"].clone()).unwrap();
            if failure.is_some() && frame["params"]["options"].as_array().unwrap().len() == 1 {
                assert!(
                    frame["params"]["toolCall"]["title"]
                        .as_str()
                        .unwrap()
                        .contains("Cannot review")
                );
                assert_eq!(
                    frame["params"]["options"],
                    json!([{"optionId":"reject_once","name":"Reject once","kind":"reject_once"}])
                );
                peer.answer(
                    &frame,
                    json!({"outcome":{"outcome":"selected","optionId":"reject_once"}}),
                );
                break;
            }
            assert_eq!(
                frame["params"]["toolCall"]["rawInput"]["member"]["sessionId"],
                "member"
            );
            assert!(
                frame["params"]["toolCall"]["content"][0]["content"]["text"]
                    .as_str()
                    .unwrap()
                    .contains("cargo test original action")
            );
            assert_eq!(frame["params"]["options"].as_array().unwrap().len(), 2);
            peer.answer(
                &frame,
                json!({"outcome":{"outcome":"selected","optionId":"allow_once"}}),
            );
            if !recheck {
                break;
            }
        }
        assert_eq!(peer.response(3)["result"]["stopReason"], "end_turn");
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn acp_stdio_member_approval_shows_target_environment() {
    let home = Home::new();
    let daemon = home.daemon(move |wire| {
        let mut methods = METHODS.to_vec();
        methods.push("session.collaboration.approval.get");
        wire.hello(&methods);
        wire.created();
        let attach = wire.read("session.attach");
        wire.reply(&attach, json!({}));
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        let submit = wire.read("session.submit");
        let input = event(
            9,
            "input",
            "input",
            "message",
            json!({"submission_id":submit["params"]["submissionId"],"user":submit["params"]["user"],"mode":"queue"}),
        );
        wire.reply(&submit, json!({"event":input}));
        wire.notice(
            "session.event",
            json!({"sessionId":"session","branchId":"main","event":event(10,"start","turn","start",json!({"turn_id":"turn"}))}),
        );
        wire.notice(
            "session.event",
            json!({"sessionId":"session","branchId":"main","event":event(11,"consumed","input","consumed",json!({"input_id":"input"}))}),
        );
        wire.notice(
            "approval.request",
            json!({
                "sessionId": "session",
                "branchId": "review",
                "requestId": "outer",
                "call": {"name": "member_approval_allow", "input": {"approvalId": "route"}},
                "reason": "Leader admission",
                "env": "worker-a"
            }),
        );
        let detail = wire.read("session.collaboration.approval.get");
        let original = json!({
            "state": "pending",
            "approvalId": "route",
            "descriptor": {
                "delegationId": "delegation",
                "member": {"agentId": "reviewer", "sessionId": "member", "branchId": "main"},
                "requestId": "original",
                "call": {"name": "exec", "input": {"command": "cargo test target action"}},
                "reason": "Member process request"
            }
        });
        wire.reply(&detail, original.clone());
        let recheck = wire.read("session.collaboration.approval.get");
        wire.reply(&recheck, original);
        let response = wire.read("approval.respond");
        assert_eq!(
            response["params"],
            json!({"sessionId":"session","branchId":"review","requestId":"outer","decision":"allow"})
        );
        wire.reply(&response, json!({}));
        wire.notice(
            "approval.resolved",
            json!({"sessionId":"session","branchId":"review","requestId":"outer","decision":"allow"}),
        );
        wire.notice(
            "session.event",
            json!({"sessionId":"session","branchId":"main","event":event(12,"end","turn","end",json!({"turn_id":"turn","status":"completed","reason":"end_turn"}))}),
        );
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(2).get("error").is_none());
    peer.send(
        3,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"work"}]}),
    );
    loop {
        let frame = peer.frame();
        if frame["method"] != "session/request_permission" {
            continue;
        }
        let _: acp::RequestPermissionRequest =
            serde_json::from_value(frame["params"].clone()).unwrap();
        let title = frame["params"]["toolCall"]["title"].as_str().unwrap();
        assert!(
            title.contains("[worker-a]"),
            "ACP title must include target environment: {title}"
        );
        let content = frame["params"]["toolCall"]["content"][0]["content"]["text"]
            .as_str()
            .unwrap();
        assert!(
            content.starts_with("Target environment: worker-a\n"),
            "ACP content must begin with target environment: {content}"
        );
        assert!(content.contains("cargo test target action"), "{content}");
        assert_eq!(
            frame["params"]["toolCall"]["rawInput"]["member"]["sessionId"],
            "member"
        );
        peer.answer(
            &frame,
            json!({"outcome":{"outcome":"selected","optionId":"allow_once"}}),
        );
        break;
    }
    assert_eq!(peer.response(3)["result"]["stopReason"], "end_turn");
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_reports_a_blocked_prompt_as_refusal_with_the_reason() {
    let home = Home::new();
    let (submitted, received) = std::sync::mpsc::channel();
    let daemon = home.daemon(move |wire| {
        wire.hello(METHODS);
        wire.created();
        let attach = wire.read("session.attach");
        wire.reply(&attach, json!({}));
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        let fact = |wire: &mut Wire, value: Value| {
            wire.notice(
                "session.event",
                json!({"sessionId":"session","branchId":"main","event":value}),
            )
        };
        let submit = wire.read("session.submit");
        let input = event(9, "input-1", "input", "message", json!({"submission_id":submit["params"]["submissionId"],"user":submit["params"]["user"],"mode":"queue"}));
        wire.reply(&submit, json!({"event":input}));
        fact(wire, input);
        fact(wire, event(10, "turn-start", "turn", "start", json!({"turn_id":"turn"})));
        fact(wire, event(11, "consumed", "input", "consumed", json!({"input_id":"input-1"})));
        fact(wire, event(12, "model-start", "step", "model-start", json!({"turn_id":"turn","request_id":"model"})));
        fact(wire, event(13, "text", "step", "text", json!({"turn_id":"turn","request_id":"model","delta":"Answer"})));
        fact(wire, event(14, "turn-end", "turn", "end", json!({"turn_id":"turn","status":"completed","reason":"end_turn"})));
        for message in ["Hook user: no prompts today", "Hook user: still no"] {
            let submit = wire.read("session.submit");
            submitted.send(submit["params"]["submissionId"].clone()).unwrap();
            wire.send(
                json!({"jsonrpc":"2.0","id":submit["id"],"error":{"code":-32000,
                "message":message,"data":{"appError":"input_blocked"}}}),
            );
        }
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(2).get("error").is_none());
    peer.send(
        3,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"Prompt"}]}),
    );
    assert_eq!(peer.response(3)["result"]["stopReason"], "end_turn");
    let answer = peer
        .updates
        .iter()
        .map(|frame| frame["params"]["update"].clone())
        .find(|update| update["sessionUpdate"] == "agent_message_chunk")
        .unwrap();
    assert_eq!(answer["messageId"], "model");
    let mut refusals = Vec::new();
    for (request, prompt) in [(4, "Prompt"), (5, "Another prompt")] {
        peer.updates.clear();
        peer.send(
            request,
            "session/prompt",
            json!({"sessionId":"session","prompt":[{"type":"text","text":prompt}]}),
        );
        let response = peer.response(request);
        assert_eq!(
            response["result"]["stopReason"],
            "refusal",
            "{response}: {updates:?}",
            updates = peer.updates
        );
        let submission = received.recv_timeout(PATIENCE).unwrap();
        let chunk = peer
            .updates
            .iter()
            .map(|frame| frame["params"]["update"].clone())
            .find(|update| update["sessionUpdate"] == "agent_message_chunk")
            .expect("the block's message is text");
        assert_eq!(
            chunk["messageId"],
            json!(["gateway", "refusal", submission]).to_string(),
            "the refusal is the message of the submission it refused"
        );
        assert_ne!(chunk["messageId"], answer["messageId"]);
        assert_ne!(chunk["messageId"], "input-1");
        assert!(
            chunk["content"]["text"]
                .as_str()
                .unwrap()
                .starts_with("Hook user:"),
            "the refusal carries the block's message: {chunk}"
        );
        refusals.push(chunk["messageId"].clone());
    }
    assert_ne!(
        refusals[0], refusals[1],
        "one refusal per refused operation"
    );
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_load_bounds_a_long_turn_and_marks_the_omitted_prefix() {
    let home = Home::new();
    let cwd = home.0.clone();
    let daemon = home.daemon(move |wire| {
        wire.hello(METHODS);
        let attach = wire.read("session.attach");
        assert_eq!(attach["params"]["expectedCwd"],json!(cwd));
        wire.reply(&attach, json!({"sequence":1000}));
        for page in 0..1_u64 {
            let read = wire.read("session.history");
            assert_eq!(read["params"]["limit"], 64);
            if page == 0 {
                assert_eq!(read["params"]["latestTurn"], true);
                wire.notice("session.event", json!({"sessionId":"saved","branchId":"main","event":event(1001,"live","step","text",json!({"turn_id":"turn","request_id":"reply","delta":"live"}))}));
            } else {
                assert_eq!(read["params"]["before"], 1000-page*100);
                assert_eq!(read["params"]["through"], 1000);
                assert!(read["params"].get("latestTurn").is_none());
            }
            let sequence = 900-page*100;
            wire.reply(&read, json!({"events":[event(sequence,&format!("e{sequence}"),"step","text",json!({"turn_id":"turn","request_id":"reply","delta":format!("p{page}")}))],"through":1000,"nextBefore":sequence,"nextAfter":sequence,"done":true}));
        }
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(
        2,
        "session/load",
        json!({"sessionId":"saved","cwd":home.0,"mcpServers":[]}),
    );
    let loaded = peer.response(2);
    assert_eq!(
        loaded["result"]["_meta"]["dim/history"],
        json!({"through":1000,"before":900,"complete":false}),
        "{loaded}"
    );
    let text: String = peer
        .updates
        .iter()
        .filter_map(|frame| frame["params"]["update"]["content"]["text"].as_str())
        .collect();
    assert_eq!(text, "p0");
    let live = peer.frame();
    assert_eq!(live["params"]["update"]["content"]["text"], "live");
    peer.close();
    daemon.join().unwrap();
}

fn replayed_text(updates: &[Value]) -> Vec<(String, String)> {
    updates
        .iter()
        .filter_map(|frame| {
            let update = &frame["params"]["update"];
            let kind = match update["sessionUpdate"].as_str()? {
                "user_message_chunk" => "user",
                "agent_message_chunk" => "agent",
                _ => return None,
            };
            let text = update["content"]["text"].as_str()?.to_owned();
            Some((kind.to_owned(), text))
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_acp_prompt_waits_for_its_turn_after_an_earlier_queued_message_is_edited() {
    use dim_agent_capabilities::{defaults, prompt::testing::hold_first_preparation};
    use dim_agent_runtime::{AgentBuilder, AgentConfig};
    use dim_agent_types::ROOT_BRANCH_ID;
    use dim_app_server::{ServerConfig, serve};

    async fn next_tests_input(client: &mut dim_client::Client) -> String {
        tokio::time::timeout(HANG_GUARD, async {
            loop {
                if let dim_client::Message::Notice { method, params } = client.next().await.unwrap()
                    && method == "session.event"
                {
                    let event = &params["event"];
                    if event["type"] == "input"
                        && event["name"] == "message"
                        && event["data"]["user"]["content"][0]["text"] == "run tests"
                    {
                        return event["id"].as_str().unwrap().to_owned();
                    }
                }
            }
        })
        .await
        .expect("the other client sees the queued run tests message")
    }

    let home = Home::new();
    let project = home.0.join("work");
    fs::create_dir(&project).unwrap();
    let project = fs::canonicalize(project).unwrap();
    let socket = home.0.join("rust/daemon.sock");
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::mock_hosts(&mut builder);
    defaults::install(&mut builder);
    let server = serve(
        builder,
        ServerConfig {
            unix_path: Some(socket.clone()),
            database_path: Some(home.0.join("rust/dimcode.sqlite")),
            daemon_profile: dim_app_server::protocol::DaemonProfile::Product,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut client = dim_client::Client::connect(&dim_client::ConnectionConfig {
        endpoint: socket,
        server: dim_client::Server {
            program: std::env::current_exe().unwrap(),
            embedded: false,
        },
        profile: None,
        client_kind: "cli",
        client_name: "dim-acp-queue-test",
        protocol_version: 3,
    })
    .await
    .unwrap();
    let created = client
        .rpc("session.create", json!({"cwd":project}))
        .await
        .unwrap();
    let sid = created["sessionId"].as_str().unwrap();
    client
        .rpc("session.attach", json!({"sessionId":sid}))
        .await
        .unwrap();
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(
        2,
        "session/load",
        json!({"sessionId":sid,"cwd":project,"mcpServers":[]}),
    );
    let loaded = peer.response(2);
    assert!(loaded.get("error").is_none(), "{loaded}");

    let queued =
        |text: &str| json!({"sessionId":sid,"branchId":ROOT_BRANCH_ID,"mode":"queue","text":text});
    let mut running = hold_first_preparation(sid, ROOT_BRANCH_ID);
    client
        .rpc("session.submit", queued("in progress"))
        .await
        .unwrap();
    tokio::time::timeout(HANG_GUARD, running.arrived())
        .await
        .unwrap();
    let first = client.rpc("session.submit", queued("first")).await.unwrap();
    peer.send(
        3,
        "session/prompt",
        json!({
            "sessionId":sid,"prompt":[{"type":"text","text":"run tests"}]
        }),
    );
    let old = next_tests_input(&mut client).await;
    let edit = client
        .rpc(
            "session.input.update",
            json!({
                "sessionId":sid,"branchId":ROOT_BRANCH_ID,"inputId":first["event"]["id"],
                "user":{"content":[{"type":"text","text":"edited first"}]}
            }),
        )
        .await
        .unwrap();
    assert_eq!(edit["status"], "updated", "{edit}");
    let replacement = next_tests_input(&mut client).await;
    assert_ne!(old, replacement);
    running.release();
    client
        .rpc(
            "session.idle",
            json!({"sessionId":sid,"branchId":ROOT_BRANCH_ID}),
        )
        .await
        .unwrap();
    let executed = client
        .rpc(
            "session.turn.get",
            json!({
                "sessionId":sid,"branchId":ROOT_BRANCH_ID,"inputId":replacement
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        executed["turn"]["outcome"]["status"], "completed",
        "{executed}"
    );
    let reply = peer.response(3);
    let before_reply = replayed_text(&peer.updates);
    peer.close();
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(
        reply["result"]["stopReason"], "end_turn",
        "the replacement ran in {executed}, but ACP replied {reply} after {before_reply:?}"
    );
    assert!(
        before_reply
            .iter()
            .any(|(role, text)| role == "agent" && text == "Echo: run tests"),
        "the prompt must wait for its own response: {before_reply:?}"
    );
    assert!(
        !before_reply
            .iter()
            .any(|(role, text)| role == "user" && text == "run tests"),
        "the replacement must stay silent for its sender: {before_reply:?}"
    );
}

#[test]
fn real_acp_load_replays_the_turns_before_an_edited_default_branch() {
    use dim_agent_capabilities::defaults;
    use dim_agent_runtime::{AgentBuilder, AgentConfig, SessionLines};
    use dim_agent_types::{InputMode, ROOT_BRANCH_ID};
    use dim_app_server::{ServerConfig, serve};

    let home = Home::new();
    let project = home.0.join("work");
    fs::create_dir(&project).unwrap();
    let project = fs::canonicalize(&project).unwrap();
    let socket = home.0.join("rust/daemon.sock");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let (server, session_id) = runtime.block_on(async {
        let mut builder = AgentBuilder::new(AgentConfig::default());
        defaults::mock_hosts(&mut builder);
        defaults::install(&mut builder);
        let server = serve(
            builder,
            ServerConfig {
                unix_path: Some(socket.clone()),
                database_path: Some(home.0.join("rust/dimcode.sqlite")),
                daemon_profile: dim_app_server::protocol::DaemonProfile::Product,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut client = dim_client::Client::connect(&dim_client::ConnectionConfig {
            endpoint: socket.clone(),
            server: dim_client::Server {
                program: std::env::current_exe().unwrap(),
                embedded: false,
            },
            profile: None,
            client_kind: "cli",
            client_name: "dim-acp-replay-test",
            protocol_version: 3,
        })
        .await
        .unwrap();
        let created: Value = client
            .typed("session.create", json!({"cwd": project}))
            .await
            .unwrap();
        let session_id = created["sessionId"].as_str().unwrap().to_owned();
        let session = server.agent().unwrap().get_session(&session_id).unwrap();
        session
            .submit("first question".into(), InputMode::Queue, ROOT_BRANCH_ID)
            .await
            .unwrap();
        session.idle(ROOT_BRANCH_ID).await.unwrap();
        session
            .submit("second question".into(), InputMode::Queue, ROOT_BRANCH_ID)
            .await
            .unwrap();
        session.idle(ROOT_BRANCH_ID).await.unwrap();
        let history: Value = client
            .typed(
                "session.history",
                json!({"sessionId":session_id,"branchId":ROOT_BRANCH_ID}),
            )
            .await
            .unwrap();
        let second = history["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|event| {
                event["type"] == "input"
                    && event["name"] == "message"
                    && event["data"]["user"]["content"][0]["text"] == json!("second question")
            })
            .map(|event| event["sequence"].as_u64().unwrap())
            .expect("the second message is on the root branch");
        let replaced: Value = client
            .typed(
                "session.branch_replace",
                json!({
                    "sessionId": session_id,
                    "parentBranchId": ROOT_BRANCH_ID,
                    "at": second,
                    "submissionId": uuid::Uuid::new_v4().to_string(),
                    "text": "edited question",
                }),
            )
            .await
            .unwrap();
        assert_eq!(
            replaced["defaultBranchId"], replaced["branch"]["branchId"],
            "editing the default line moves the default onto the edit: {replaced}"
        );
        let edited = replaced["branch"]["branchId"].as_str().unwrap().to_owned();
        session.idle(&edited).await.unwrap();
        let directory: Value = client
            .typed("session.branches", json!({"sessionId":session_id}))
            .await
            .unwrap();
        assert_eq!(directory["defaultBranchId"], json!(edited));
        let entry = directory["branches"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["branchId"] == json!(edited))
            .expect("the edit is in the directory");
        assert_eq!(entry["parentBranchId"], json!(ROOT_BRANCH_ID));
        assert!(entry["branchPoint"].as_u64().unwrap() > 0);
        (server, session_id)
    });

    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(
        2,
        "session/load",
        json!({"sessionId":session_id,"cwd":project,"mcpServers":[]}),
    );
    let loaded = peer.response(2);
    assert!(loaded["error"].is_null(), "{loaded}");
    assert_eq!(
        replayed_text(&peer.updates),
        vec![
            ("user".into(), "first question".into()),
            ("agent".into(), "Echo: first question".into()),
            ("user".into(), "edited question".into()),
            ("agent".into(), "Echo: edited question".into()),
        ],
        "the load replays the root turn the edit kept: {loaded}"
    );
    peer.close();
    drop(server);
}

#[test]
fn real_acp_scrollback_crosses_a_child_page_into_the_root() {
    use dim_agent_capabilities::defaults;
    use dim_agent_runtime::{AgentBuilder, AgentConfig, SessionLines};
    use dim_agent_types::{InputMode, ROOT_BRANCH_ID};
    use dim_app_server::{ServerConfig, serve};

    let home = Home::new();
    let project = home.0.join("work");
    fs::create_dir(&project).unwrap();
    let project = fs::canonicalize(&project).unwrap();
    let socket = home.0.join("rust/daemon.sock");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let (server, session_id) = runtime.block_on(async {
        let mut builder = AgentBuilder::new(AgentConfig::default());
        defaults::mock_hosts(&mut builder);
        defaults::install(&mut builder);
        let server = serve(
            builder,
            ServerConfig {
                unix_path: Some(socket.clone()),
                database_path: Some(home.0.join("rust/dimcode.sqlite")),
                daemon_profile: dim_app_server::protocol::DaemonProfile::Product,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut client = dim_client::Client::connect(&dim_client::ConnectionConfig {
            endpoint: socket.clone(),
            server: dim_client::Server {
                program: std::env::current_exe().unwrap(),
                embedded: false,
            },
            profile: None,
            client_kind: "cli",
            client_name: "dim-acp-scrollback-test",
            protocol_version: 3,
        })
        .await
        .unwrap();
        let created: Value = client
            .typed("session.create", json!({"cwd": project}))
            .await
            .unwrap();
        let session_id = created["sessionId"].as_str().unwrap().to_owned();
        let session = server.agent().unwrap().get_session(&session_id).unwrap();
        session
            .submit("first question".into(), InputMode::Queue, ROOT_BRANCH_ID)
            .await
            .unwrap();
        session.idle(ROOT_BRANCH_ID).await.unwrap();
        session
            .submit("second question".into(), InputMode::Queue, ROOT_BRANCH_ID)
            .await
            .unwrap();
        session.idle(ROOT_BRANCH_ID).await.unwrap();
        let history: Value = client
            .typed(
                "session.history",
                json!({"sessionId":session_id,"branchId":ROOT_BRANCH_ID}),
            )
            .await
            .unwrap();
        let second = history["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|event| {
                event["type"] == "input"
                    && event["name"] == "message"
                    && event["data"]["user"]["content"][0]["text"] == json!("second question")
            })
            .map(|event| event["sequence"].as_u64().unwrap())
            .expect("the second message is on the root branch");
        let replaced: Value = client
            .typed(
                "session.branch_replace",
                json!({
                    "sessionId": session_id,
                    "parentBranchId": ROOT_BRANCH_ID,
                    "at": second,
                    "submissionId": uuid::Uuid::new_v4().to_string(),
                    "text": "edited question",
                }),
            )
            .await
            .unwrap();
        let edited = replaced["branch"]["branchId"].as_str().unwrap().to_owned();
        assert_eq!(replaced["defaultBranchId"], json!(edited));
        session.idle(&edited).await.unwrap();
        for index in 1..=10 {
            session
                .submit(format!("follow up {index}"), InputMode::Queue, &edited)
                .await
                .unwrap();
            session.idle(&edited).await.unwrap();
        }
        (server, session_id)
    });

    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(
        2,
        "session/load",
        json!({"sessionId":session_id,"cwd":project,"mcpServers":[]}),
    );
    let loaded = peer.response(2);
    assert!(loaded["error"].is_null(), "{loaded}");
    let meta = &loaded["result"]["_meta"]["dim/history"];
    assert_eq!(
        meta["complete"],
        json!(false),
        "the child spans more than its first page: {loaded}"
    );
    let through = meta["through"].as_u64().unwrap();
    let mut before = meta["before"]
        .as_u64()
        .expect("a multi-page child leaves a cursor");
    let mut transcript = replayed_text(&peer.updates);
    let mut id = 3;
    loop {
        peer.updates.clear();
        peer.send(
            id,
            "_lody/session/history/read",
            json!({"sessionId":session_id,"version":2,"before":before,"through":through}),
        );
        let page = peer.response(id);
        assert!(page["error"].is_null(), "{page}");
        assert_eq!(page["result"]["through"], json!(through), "{page}");
        let page_text = replayed_text(&peer.updates);
        match page["result"]["before"].as_u64() {
            Some(next) => {
                assert!(
                    !page_text.is_empty(),
                    "no empty page while more remains: {page}"
                );
                assert!(next < before, "the cursor strictly decreases: {page}");
                assert_eq!(page["result"]["complete"], json!(false), "{page}");
                before = next;
                let mut older = page_text;
                older.extend(transcript);
                transcript = older;
            }
            None => {
                assert_eq!(
                    page["result"]["complete"],
                    json!(true),
                    "the chain head is complete: {page}"
                );
                let mut older = page_text;
                older.extend(transcript);
                transcript = older;
                break;
            }
        }
        id += 1;
    }
    let mut expected = vec![
        ("user".to_owned(), "first question".to_owned()),
        ("agent".to_owned(), "Echo: first question".to_owned()),
        ("user".to_owned(), "edited question".to_owned()),
        ("agent".to_owned(), "Echo: edited question".to_owned()),
    ];
    for index in 1..=10 {
        expected.push(("user".to_owned(), format!("follow up {index}")));
        expected.push(("agent".to_owned(), format!("Echo: follow up {index}")));
    }
    assert_eq!(
        transcript, expected,
        "scrolling back reaches the root turn the edit kept: {loaded}"
    );
    peer.close();
    drop(server);
}

#[test]
fn acp_load_gives_a_message_the_same_id_on_replay_and_live_streaming() {
    let home = Home::new();
    let cwd = home.0.clone();
    let daemon = home.daemon(move |wire| {
        wire.hello(METHODS);
        let attach = wire.read("session.attach");
        assert_eq!(attach["params"]["expectedCwd"], json!(cwd));
        wire.reply(&attach, json!({"sequence":1000}));
        let read = wire.read("session.history");
        assert_eq!(read["params"]["latestTurn"], true);
        wire.notice("session.event", json!({"sessionId":"saved","branchId":"main","event":event(1001,"live","step","text",json!({"turn_id":"turn","request_id":"reply","delta":" live"}))}));
        wire.reply(&read,json!({"events":[
            event(1,"input","input","message",json!({"user":{"content":[{"type":"text","text":"question"}]},"mode":"queue"})),
            event(2,"start","turn","start",json!({"turn_id":"turn"})),
            event(3,"consumed","input","consumed",json!({"input_id":"input"})),
            event(4,"thought","step","thinking",json!({"turn_id":"turn","request_id":"reply","delta":"replayed thought"})),
            event(5,"text","step","text",json!({"turn_id":"turn","request_id":"reply","delta":"replayed answer"}))
        ],"through":1000,"nextAfter":5,"done":true}));
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(
        2,
        "session/load",
        json!({"sessionId":"saved","cwd":home.0,"mcpServers":[]}),
    );
    let loaded = peer.response(2);
    assert!(loaded.get("error").is_none(), "{loaded}");
    let update = |kind: &str| {
        peer.updates
            .iter()
            .map(|frame| frame["params"]["update"].clone())
            .filter(|update| update["sessionUpdate"] == kind)
            .collect::<Vec<_>>()
    };
    let user = update("user_message_chunk");
    assert_eq!(user.len(), 1, "{user:?}");
    assert_eq!(
        user[0]["messageId"], "input",
        "the operator's message is the input it came from"
    );
    let text = update("agent_message_chunk");
    assert_eq!(text.len(), 1, "{text:?}");
    assert_eq!(text[0]["content"]["text"], "replayed answer");
    assert_eq!(
        text[0]["messageId"], "reply",
        "the answer is the request that produced it"
    );
    let thought = update("agent_thought_chunk");
    assert_eq!(thought.len(), 1, "{thought:?}");
    assert_eq!(
        thought[0]["messageId"], "reply",
        "reasoning belongs to the message it reasoned for"
    );
    let live = peer.frame();
    assert_eq!(live["params"]["update"]["content"]["text"], " live");
    assert_eq!(
        live["params"]["update"]["messageId"], text[0]["messageId"],
        "the live continuation of a replayed message keeps that message's id"
    );
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_load_keeps_an_orphan_result_when_earlier_history_has_no_call() {
    let home = Home::new();
    let cwd = home.0.clone();
    let daemon=home.daemon(move |wire| {
        let mut methods=METHODS.to_vec(); methods.push("session.methods"); wire.hello(&methods);
        let attach=wire.read("session.attach"); assert_eq!(attach["params"]["expectedCwd"],json!(cwd)); wire.reply(&attach,json!({"sequence":1000}));
        let history=wire.read("session.history"); assert_eq!(history["params"]["latestTurn"],true);
        let mut events:Vec<_>=(900..999).map(|sequence|event(sequence,&format!("text-{sequence}"),"step","text",json!({"turn_id":"turn","request_id":format!("r-{sequence}"),"delta":"text"}))).collect();
        events.push(event(999,"result","step","tool-result",json!({"turn_id":"turn","request_id":"old-request","results":[{"call_id":"old-call","result":{"content":"saved result"}}]})));
        wire.reply(&history,json!({"events":events,"through":1000,"nextBefore":900,"nextAfter":999,"done":true}));
        let older=wire.read("session.history");
        assert_eq!(older["params"]["before"],900);
        assert_eq!(older["params"]["through"],1000);
        wire.reply(&older,json!({"events":[],"through":1000,"nextBefore":null,"nextAfter":899,"done":true}));
        let methods=wire.read("session.methods");
        wire.reply(&methods,json!({"methods":[{"name":"session.tool.get","mutating":false}]}));
        wire.2=true;
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(
        2,
        "session/load",
        json!({"sessionId":"saved","cwd":home.0,"mcpServers":[]}),
    );
    let loaded = peer.response(2);
    assert!(loaded.get("error").is_none(), "{loaded}");
    let updates: Vec<_> = peer
        .updates
        .iter()
        .map(|frame| &frame["params"]["update"])
        .filter(|update| {
            update["toolCallId"].as_str() == Some(r#"["main","old-request","old-call"]"#)
        })
        .collect();
    assert_eq!(updates.len(), 2, "{updates:?}");
    assert_eq!(updates[0]["sessionUpdate"], "tool_call");
    assert_eq!(updates[0]["rawInput"], Value::Null);
    assert_eq!(updates[0]["title"], "old-call");
    assert_eq!(updates[1]["status"], "completed");
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_does_not_offer_fork_without_the_native_turn_read() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        let mut methods = METHODS.to_vec();
        methods.push("session.fork");
        wire.hello(&methods);
        wire.hold();
    });
    let mut peer = Peer::start(&home);
    peer.send(
        1,
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{}}),
    );
    let initialized = peer.response(1);
    assert!(
        initialized["result"]["agentCapabilities"]["sessionCapabilities"]
            .get("fork")
            .is_none(),
        "{initialized}"
    );
    peer.send(
        2,
        "session/fork",
        json!({"sessionId":"source","cwd":home.0,"mcpServers":[]}),
    );
    let refused = peer.response(2);
    assert_eq!(refused["error"]["code"], -32001);
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("session.turn.get"),
        "{refused}"
    );
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_load_and_resume_report_unavailable_sessions_without_listing_history() {
    let home = Home::new();
    let cwd = home.0.clone();
    let daemon = home.daemon(move |wire| {
        wire.hello(METHODS);
        for _ in 0..2 {
            let attach = wire.read("session.attach");
            assert_eq!(attach["params"]["expectedCwd"], json!(cwd));
            wire.send(json!({"jsonrpc":"2.0","id":attach["id"],"error":{"code":-32001,"message":"missing is closed","data":{"appError":"session_closed"}}}));
        }
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    for (id, method) in [(2, "session/load"), (3, "session/resume")] {
        peer.send(
            id,
            method,
            json!({"sessionId":"missing","cwd":home.0,"mcpServers":[]}),
        );
        let response = peer.response(id);
        let expected =
            serde_json::to_value(acp::Error::resource_not_found(Some("missing".into()))).unwrap();
        assert_eq!(response["error"], expected);
    }
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_load_materializes_user_and_tool_file_images_in_order() {
    let home = Home::new();
    let daemon = home.daemon(move |wire| {
        wire.hello(METHODS);
        let attach = wire.read("session.attach");
        wire.reply(&attach, json!({}));
        let history = wire.read("session.history");
        let source = |id| json!({"type":"file","mediaType":"image/png","fileId":id});
        wire.reply(&history, json!({"events":[
            event(1,"input","input","message",json!({"user":{"content":[{"type":"text","text":"before"},{"type":"image","source":source("user-image")},{"type":"text","text":"<dim-skill name=\"commit\">\n# Commit\n</dim-skill>"},{"type":"text","text":"after"}]},"mode":"queue"})),
            event(2,"start","turn","start",json!({"turn_id":"turn"})),
            event(3,"consumed","input","consumed",json!({"input_id":"input"})),
            event(4,"result","step","tool-result",json!({"turn_id":"turn","request_id":"request","results":[{"call_id":"call","result":{"content":[{"type":"text","text":"caption"},{"type":"image","source":source("tool-image")}]}}]}))
        ],"through":4,"nextAfter":4,"done":true}));
        for file in ["user-image", "tool-image"] {
            for (offset, data) in [(0, "aW1hZ2U="), (5, "")] {
                let read = wire.read("attachment.read");
                assert_eq!(read["params"], json!({"sessionId":"saved","fileId":file,"offset":offset}));
                wire.reply(&read, json!({"data":data,"eof":data.is_empty()}));
            }
        }
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(
        2,
        "session/load",
        json!({"sessionId":"saved","cwd":home.0,"mcpServers":[]}),
    );
    let loaded = peer.response(2);
    assert!(loaded.get("error").is_none(), "{loaded}");
    let updates: Vec<_> = peer
        .updates
        .iter()
        .map(|frame| &frame["params"]["update"])
        .collect();
    let user: Vec<_> = updates
        .iter()
        .filter(|update| update["sessionUpdate"] == "user_message_chunk")
        .collect();
    assert_eq!(user.len(), 4);
    assert_eq!(user[0]["content"]["text"], "before");
    assert_eq!(
        user[1]["content"],
        json!({"type":"image","mimeType":"image/png","data":"aW1hZ2U="})
    );
    assert_eq!(
        user[2]["content"]["text"], "\nSkill loaded: commit",
        "a loaded Skill replays as one line of the operator's message"
    );
    assert_eq!(user[3]["content"]["text"], "after");
    assert_eq!(
        user.iter()
            .map(|update| update["messageId"].clone())
            .collect::<Vec<_>>(),
        vec![json!("input"); 4],
        "every block of the message, its image and its Skill line included, \
         names the input it belongs to"
    );
    let tool = updates
        .iter()
        .find(|update| update["sessionUpdate"] == "tool_call_update")
        .unwrap();
    assert_eq!(tool["content"][0]["content"]["text"], "caption");
    assert_eq!(tool["content"][1]["content"], user[1]["content"]);
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_load_replaces_an_unreadable_image_and_replays_the_rest() {
    let home = Home::new();
    let cwd = home.0.clone();
    let daemon = home.daemon(move |wire| {
        wire.hello(METHODS);
        let attach = wire.read("session.attach");
        assert_eq!(attach["params"]["sessionId"], "saved");
        wire.reply(&attach, json!({}));
        let history = wire.read("session.history");
        let source = |id| json!({"type":"file","mediaType":"image/png","fileId":id});
        wire.reply(&history, json!({"events":[
            event(1,"input","input","message",json!({"user":{"content":[{"type":"text","text":"before"},{"type":"image","source":source("lost-image")},{"type":"text","text":"after"}]},"mode":"queue"})),
            event(2,"start","turn","start",json!({"turn_id":"turn"})),
            event(3,"consumed","input","consumed",json!({"input_id":"input"})),
            event(4,"result","step","tool-result",json!({"turn_id":"turn","request_id":"request","results":[
                {"call_id":"call","result":{"content":[
                    {"type":"text","text":"caption"},
                    {"type":"image","source":source("tool-image")},
                    {"type":"image","source":source("closing-image")},
                    {"type":"text","text":"after close"}
                ]}}
            ]}))
        ],"through":4,"nextAfter":4,"done":true}));
        let lost = wire.read("attachment.read");
        assert_eq!(
            lost["params"],
            json!({"sessionId":"saved","fileId":"lost-image","offset":0})
        );
        wire.send(json!({"jsonrpc":"2.0","id":lost["id"],"error":{"code":-32000,"message":"Session file is missing: /private/dim-home/files/lost-image","data":{"appError":"storage_failed"}}}));
        for (offset, data) in [(0, "aW1hZ2U="), (5, "")] {
            let read = wire.read("attachment.read");
            assert_eq!(
                read["params"],
                json!({"sessionId":"saved","fileId":"tool-image","offset":offset})
            );
            wire.reply(&read, json!({"data":data,"eof":data.is_empty()}));
        }
        let closing = wire.read("attachment.read");
        assert_eq!(closing["params"], json!({"sessionId":"saved","fileId":"closing-image","offset":0}));
        wire.notice("session.closed", json!({"sessionId":"saved"}));
        wire.send(json!({"jsonrpc":"2.0","id":closing["id"],"error":RpcError::closed()}));
        let attach = wire.read("session.attach");
        assert_eq!(attach["params"]["sessionId"], "other");
        wire.reply(&attach, json!({}));
        let history = wire.read("session.history");
        wire.reply(&history, json!({"events":[
            event(1,"other","input","message",json!({"user":{"content":[{"type":"text","text":"elsewhere"}]},"mode":"queue"})),
            event(2,"other-consumed","input","consumed",json!({"input_id":"other"}))
        ],"through":2,"nextAfter":2,"done":true}));
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(
        2,
        "session/load",
        json!({"sessionId":"saved","cwd":cwd,"mcpServers":[]}),
    );
    let loaded = peer.response(2);
    assert!(loaded["result"].is_object(), "{loaded}");
    let updates: Vec<_> = peer
        .updates
        .iter()
        .map(|frame| frame["params"]["update"].clone())
        .collect();
    let user: Vec<_> = updates
        .iter()
        .filter(|update| update["sessionUpdate"] == "user_message_chunk")
        .collect();
    assert_eq!(user.len(), 3, "{user:?}");
    assert_eq!(user[0]["content"]["text"], "before");
    assert_eq!(user[1]["content"]["text"], UNAVAILABLE_IMAGE);
    assert_eq!(user[2]["content"]["text"], "after");
    assert_eq!(
        user.iter()
            .map(|update| update["messageId"].clone())
            .collect::<Vec<_>>(),
        vec![json!("input"); 3],
        "every block of the message, an unreadable image included, keeps its input: {user:?}"
    );
    assert!(
        user.iter()
            .all(|update| !update.to_string().contains("/private/dim-home")),
        "no storage detail from the failed read reaches the client: {user:?}"
    );
    let tool = updates
        .iter()
        .find(|update| update["sessionUpdate"] == "tool_call_update")
        .expect("the tool result after the unreadable image is still replayed");
    assert_eq!(tool["content"][0]["content"]["text"], "caption");
    assert_eq!(
        tool["content"][1]["content"],
        json!({"type":"image","mimeType":"image/png","data":"aW1hZ2U="}),
        "a readable image is sent unchanged, as inline data without its file id"
    );
    assert_eq!(tool["content"][2]["content"]["text"], UNAVAILABLE_IMAGE);
    assert_eq!(tool["content"][3]["content"]["text"], "after close");
    peer.send(
        3,
        "session/load",
        json!({"sessionId":"other","cwd":cwd,"mcpServers":[]}),
    );
    let other = peer.response(3);
    assert!(other.get("error").is_none(), "{other}");
    assert!(
        peer.updates.iter().any(|frame| {
            let update = &frame["params"]["update"];
            update["sessionUpdate"] == "user_message_chunk"
                && update["content"]["text"] == "elsewhere"
        }),
        "another Session on the same connection still loads: {:?}",
        peer.updates
    );
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_history_paging_replaces_an_unreadable_image() {
    let home = Home::new();
    let cwd = home.0.clone();
    let daemon = home.daemon(move |wire| {
        wire.hello(METHODS);
        wire.created();
        let attach = wire.read("session.attach");
        wire.reply(&attach, json!({}));
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        let earlier = wire.read("session.history");
        assert_eq!(
            earlier["params"],
            json!({"sessionId":"session","branchId":"main","limit":2,"through":8,"before":8})
        );
        wire.reply(&earlier, json!({"events":[
            event(6,"older","input","message",json!({"user":{"content":[{"type":"text","text":"older"},{"type":"image","source":{"type":"file","mediaType":"image/png","fileId":"lost-image"}}]},"mode":"queue"})),
            event(7,"older-consumed","input","consumed",json!({"input_id":"older"}))
        ],"through":8,"nextBefore":3,"nextAfter":8,"done":true}));
        let lost = wire.read("attachment.read");
        assert_eq!(
            lost["params"],
            json!({"sessionId":"session","fileId":"lost-image","offset":0})
        );
        wire.send(json!({"jsonrpc":"2.0","id":lost["id"],"error":{"code":-32000,"message":"Session file is missing","data":{"appError":"storage_failed"}}}));
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":cwd,"mcpServers":[]}));
    peer.response(2);
    peer.send(
        3,
        "_lody/session/history/read",
        json!({"sessionId":"session","version":2,"through":8,"before":8,"limit":2}),
    );
    let page = peer.response(3);
    assert!(page.get("error").is_none(), "{page}");
    assert_eq!(
        page["result"],
        json!({"through":8,"before":3,"complete":false})
    );
    assert!(
        peer.updates.iter().any(|frame| {
            let update = &frame["params"]["update"];
            update["sessionUpdate"] == "user_message_chunk"
                && update["content"]["text"] == UNAVAILABLE_IMAGE
        }),
        "the unreadable image in an older page becomes a note: {:?}",
        peer.updates
    );
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_live_updates_replace_an_unreadable_image() {
    let home = Home::new();
    let cwd = home.0.clone();
    let daemon = home.daemon(move |wire| {
        wire.hello(METHODS);
        wire.created();
        let attach = wire.read("session.attach");
        wire.reply(&attach, json!({}));
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        let fact = |wire: &mut Wire, value: Value| {
            wire.notice(
                "session.event",
                json!({"sessionId":"session","branchId":"main","event":value}),
            )
        };
        fact(
            wire,
            event(9, "start", "turn", "start", json!({"turn_id":"turn"})),
        );
        fact(
            wire,
            event(10, "input", "input", "message", json!({"user":{"content":[
                {"type":"text","text":"look"},
                {"type":"image","source":{"type":"file","mediaType":"image/png","fileId":"lost-image"}}
            ]},"mode":"queue"})),
        );
        fact(
            wire,
            event(
                11,
                "input-consumed",
                "input",
                "consumed",
                json!({"input_id":"input"}),
            ),
        );
        let lost = wire.read("attachment.read");
        assert_eq!(
            lost["params"],
            json!({"sessionId":"session","fileId":"lost-image","offset":0})
        );
        wire.send(json!({"jsonrpc":"2.0","id":lost["id"],"error":{"code":-32000,"message":"Session file is missing","data":{"appError":"storage_failed"}}}));
        fact(
            wire,
            event(
                12,
                "after",
                "step",
                "text",
                json!({"turn_id":"turn","request_id":"model","delta":"still here"}),
            ),
        );
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":cwd,"mcpServers":[]}));
    peer.response(2);
    let note = peer.wait_update("the note for the unreadable image", &|frame| {
        let update = &frame["params"]["update"];
        update["sessionUpdate"] == "user_message_chunk"
            && update["content"]["text"] == UNAVAILABLE_IMAGE
    });
    assert_eq!(
        note["params"]["update"]["content"]["text"],
        UNAVAILABLE_IMAGE
    );
    let after = peer.wait_update("the update after the note", &|frame| {
        let update = &frame["params"]["update"];
        update["sessionUpdate"] == "agent_message_chunk"
            && update["content"]["text"] == "still here"
    });
    assert_eq!(after["params"]["update"]["content"]["text"], "still here");
    peer.close();
    daemon.join().unwrap();
}

fn until_eof(mut output: BufReader<std::process::ChildStdout>) -> Vec<Value> {
    let deadline = Instant::now() + PATIENCE;
    let mut frames = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "the ACP connection outlived the image read failure: {frames:?}"
        );
        let mut fd = libc::pollfd {
            fd: output.get_ref().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut fd, 1, remaining.as_millis() as i32) };
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            assert_eq!(
                error.kind(),
                std::io::ErrorKind::Interrupted,
                "ACP poll failed: {error}"
            );
            continue;
        }
        assert!(
            ready > 0,
            "the ACP connection stayed open after a lost image read"
        );
        let mut line = String::new();
        if output.read_line(&mut line).unwrap() == 0 {
            return frames;
        }
        frames.push(serde_json::from_str(&line).expect("stdout must contain only ACP"));
    }
}

fn prompt_during_image_read(
    home: &Home,
    on_read: impl FnOnce(&mut Wire, &Value) + Send + 'static,
) -> (Peer, thread::JoinHandle<()>) {
    let cwd = home.0.clone();
    let daemon = home.daemon(move |wire| {
        wire.hello(METHODS);
        wire.created();
        let attach = wire.read("session.attach");
        wire.reply(&attach, json!({}));
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        let submit = wire.read("session.submit");
        assert_eq!(submit["params"]["sessionId"], "session");
        session_event(
            wire,
            event(
                9,
                "input",
                "input",
                "message",
                json!({"user":{"content":[
                {"type":"text","text":"look"},
                {"type":"image","source":{"type":"file","mediaType":"image/png","fileId":"image"}},
                {"type":"text","text":"after image"}
            ]},"mode":"queue"}),
            ),
        );
        session_event(
            wire,
            event(
                10,
                "consumed",
                "input",
                "consumed",
                json!({"input_id":"input"}),
            ),
        );
        let read = wire.read("attachment.read");
        assert_eq!(
            read["params"],
            json!({"sessionId":"session","fileId":"image","offset":0})
        );
        on_read(wire, &read);
    });
    let mut peer = Peer::start(home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":cwd,"mcpServers":[]}));
    peer.response(2);
    peer.send(
        3,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"look"}]}),
    );
    (peer, daemon)
}

#[test]
fn acp_image_read_errors_keep_the_other_session_usable() {
    for error in [
        RpcError::reloading(),
        RpcError::interrupted(),
        RpcError::closed(),
    ] {
        let home = Home::new();
        let (mut peer, daemon) = prompt_during_image_read(&home, move |wire, read| {
            wire.send(json!({"jsonrpc":"2.0","id":read["id"],"error":error}));
            wire.notice("session.closed", json!({"sessionId":"session"}));
            attached_session(wire, "other", "test", "model");
            account_turn_on(wire, "other", 9);
            detached_eof(wire);
        });
        let closed = peer.response(3);
        assert_eq!(closed["result"]["stopReason"], "cancelled", "{closed}");
        let chunks: Vec<_> = peer
            .updates
            .iter()
            .map(|frame| &frame["params"]["update"])
            .filter(|update| update["sessionUpdate"] == "user_message_chunk")
            .map(|update| update["content"]["text"].as_str().unwrap())
            .collect();
        assert_eq!(chunks, ["look", UNAVAILABLE_IMAGE, "after image"]);
        peer.send(
            4,
            "session/load",
            json!({"sessionId":"other","cwd":home.0,"mcpServers":[]}),
        );
        let loaded = peer.response(4);
        assert!(loaded["result"].is_object(), "{loaded}");
        peer.send(
            5,
            "session/prompt",
            json!({"sessionId":"other","prompt":[{"type":"text","text":"continue"}]}),
        );
        let reply = peer.response(5);
        assert_eq!(reply["result"]["stopReason"], "end_turn", "{reply}");
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn acp_disconnect_during_image_read_ends_the_connection() {
    let home = Home::new();
    let failure = "App Server connection is unavailable";
    let (peer, daemon) = prompt_during_image_read(&home, |_, _| {});
    let Peer {
        child,
        input,
        output,
        updates,
        ..
    } = peer;
    let frames = until_eof(output);
    let failed = wait(child);
    drop(input);
    let note = |frames: &[Value]| {
        frames
            .iter()
            .any(|frame| frame.to_string().contains("Image omitted"))
    };
    assert!(
        !note(&frames) && !note(&updates),
        "a lost App Server must not produce an image omission note: {frames:?} {updates:?}"
    );
    let stderr = String::from_utf8_lossy(&failed.stderr).into_owned();
    assert!(
        !failed.status.success(),
        "the connection ends as it does today: {stderr}"
    );
    assert!(stderr.contains(failure), "{stderr}");
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_names_each_tool_call_with_its_object_kind_and_location() {
    let home = Home::new();
    let cwd = fs::canonicalize(&home.0).unwrap();
    let daemon = home.daemon(move |wire| {
        wire.hello(METHODS);
        wire.created();
        let attach = wire.read("session.attach");
        wire.reply(&attach, json!({}));
        let history = wire.read("session.history");
        wire.reply(&history, json!({"events":[],"through":8,"nextAfter":8,"done":true}));
        let fact = |wire: &mut Wire, value: Value| {
            wire.notice(
                "session.event",
                json!({"sessionId":"session","branchId":"main","event":value}),
            )
        };
        let submit = wire.read("session.submit");
        let input = event(
            9,
            "input",
            "input",
            "message",
            json!({"submission_id":submit["params"]["submissionId"],"user":submit["params"]["user"],"mode":"queue"}),
        );
        wire.reply(&submit, json!({"event":input}));
        fact(wire, input);
        fact(wire, event(10, "start", "turn", "start", json!({"turn_id":"turn"})));
        fact(wire, event(11, "consumed", "input", "consumed", json!({"input_id":"input"})));
        fact(wire, event(12, "read-start", "step", "tool-use-start", json!({"turn_id":"turn","request_id":"model","call_id":"read","name":"read"})));
        fact(wire, event(13, "read-use", "step", "tool-use", json!({"turn_id":"turn","request_id":"model","call":{"id":"read","name":"read","input":{"path":"src/parser.rs","offset":42,"limit":20}}})));
        fact(wire, event(14, "edit", "step", "tool-use", json!({"turn_id":"turn","request_id":"model","call":{"id":"edit","name":"edit","input":{"path":"src/parser.rs","edits":[{"oldText":"let a = 1;","newText":"let a = 2;"},{"oldText":"let b = 3;","newText":"let b = 4;"}]}}})));
        fact(wire, event(15, "edit-done", "step", "tool-result", json!({"turn_id":"turn","request_id":"model","call_event_id":"edit","results":[{"call_id":"edit","result":{"content":"Edited src/parser.rs"}}]})));
        fact(wire, event(29, "write", "step", "tool-use", json!({"turn_id":"turn","request_id":"model","call":{"id":"write","name":"write","input":{"path":"notes.md","content":"new file\n"}}})));
        fact(wire, event(30, "write-done", "step", "tool-result", json!({"turn_id":"turn","request_id":"model","call_event_id":"write","results":[{"call_id":"write","result":{"content":"Wrote notes.md","structuredContent":{"path":"notes.md","bytesWritten":9,"revision":"r1","diff":"--- /dev/null\n+++ notes.md\n@@ -0,0 +1 @@\n+new file\n"}}}]})));
        fact(wire, event(31, "exec", "step", "tool-use", json!({"turn_id":"turn","request_id":"model","call":{"id":"exec","name":"exec","input":{"command":"cargo test --locked\n  -p dim-acp","title":"Run dim-acp tests"}}})));
        fact(wire, event(32, "grep", "step", "tool-use", json!({"turn_id":"turn","request_id":"model","call":{"id":"grep","name":"grep","input":{"pattern":"Projection","path":"crates/dim-acp"}}})));
        fact(wire, event(33, "fetch", "step", "tool-use", json!({"turn_id":"turn","request_id":"model","call":{"id":"fetch","name":"web_fetch","input":{"url":"https://example.com/doc"}}})));
        fact(wire, event(34, "unknown", "step", "tool-use", json!({"turn_id":"turn","request_id":"model","call":{"id":"unknown","name":"image_understand","input":{"image":"x"}}})));
        fact(wire, event(35, "rewrite", "step", "tool-use", json!({"turn_id":"turn","request_id":"model","call":{"id":"rewrite","name":"write","input":{"path":"notes.md","content":"newer text\n"}}})));
        fact(wire, event(36, "rewrite-done", "step", "tool-result", json!({"turn_id":"turn","request_id":"model","call_event_id":"rewrite","results":[{"call_id":"rewrite","result":{"content":"Wrote notes.md","structuredContent":{"path":"notes.md","bytesWritten":11,"revision":"r2","diff":"--- notes.md\n+++ notes.md\n@@ -1 +1 @@\n-new file\n+newer text\n"}}}]})));
        fact(wire, event(37, "huge", "step", "tool-use", json!({"turn_id":"turn","request_id":"model","call":{"id":"huge","name":"read","input":{"path":"src/parser.rs","offset":4294967296u64}}})));
        fact(wire, event(38, "overflow", "step", "tool-use", json!({"turn_id":"turn","request_id":"model","call":{"id":"overflow","name":"read","input":{"path":"src/parser.rs","offset":u64::MAX,"limit":2}}})));
        fact(wire, event(39, "after", "step", "text", json!({"turn_id":"turn","request_id":"model","delta":"still here"})));
        fact(wire, event(40, "end", "turn", "end", json!({"turn_id":"turn","status":"completed","reason":"end_turn"})));
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    peer.response(2);
    peer.send(
        3,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"Read the parser"}]}),
    );
    let response = peer.response(3);
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
    let updates: Vec<_> = peer
        .updates
        .iter()
        .map(|frame| &frame["params"]["update"])
        .filter(|update| update["toolCallId"].is_string())
        .collect();
    let id = |name: &str| json!(["main", "model", name]).to_string();
    let announced = |name: &str| {
        updates
            .iter()
            .find(|update| {
                update["toolCallId"] == json!(id(name)) && update["rawInput"].is_object()
            })
            .unwrap_or_else(|| panic!("no announced call for {name}: {updates:?}"))
    };
    let result = |name: &str| {
        updates
            .iter()
            .find(|update| {
                update["toolCallId"] == json!(id(name))
                    && matches!(update["status"].as_str(), Some("completed" | "failed"))
            })
            .unwrap_or_else(|| panic!("no result for {name}: {updates:?}"))
    };
    let path = cwd.join("src/parser.rs").to_str().unwrap().to_owned();

    let first = updates
        .iter()
        .find(|update| update["toolCallId"] == json!(id("read")))
        .unwrap();
    assert_eq!(
        first["title"], "read",
        "no call has its object yet: the arguments are still streaming"
    );
    let with_arguments = announced("read");
    assert_eq!(with_arguments["title"], "Read src/parser.rs:42-61");
    assert_eq!(with_arguments["kind"], "read");
    assert_eq!(
        with_arguments["locations"],
        json!([{"path":path,"line":42}]),
        "a line range names the file at its first line"
    );
    assert_eq!(with_arguments["rawInput"]["offset"], 42);

    assert_eq!(announced("edit")["title"], "Edit src/parser.rs");
    assert_eq!(announced("edit")["kind"], "edit");
    assert_eq!(announced("edit")["locations"], json!([{"path":path}]));
    let edited = result("edit");
    assert_eq!(
        edited["content"],
        json!([
            {"type":"diff","path":path,"oldText":"let a = 1;","newText":"let a = 2;"},
            {"type":"diff","path":path,"oldText":"let b = 3;","newText":"let b = 4;"},
            {"type":"content","content":{"type":"text","text":"Edited src/parser.rs"}}
        ]),
        "each replacement is its own diff, before the tool's own output"
    );
    assert_eq!(announced("write")["title"], "Write notes.md");
    assert_eq!(announced("write")["kind"], "edit");
    let written = cwd.join("notes.md").to_str().unwrap().to_owned();
    assert_eq!(
        result("write")["content"],
        json!([
            {"type":"diff","path":written,"newText":"new file\n"},
            {"type":"content","content":{"type":"text","text":"Wrote notes.md"}}
        ]),
        "a created file is a diff with no old text, as ACP defines a new file"
    );
    assert_eq!(
        result("rewrite")["content"],
        json!([{"type":"content","content":{"type":"text","text":"Wrote notes.md"}}]),
        "an overwrite states no old text, so it must not read as a new file"
    );
    assert_eq!(
        announced("huge")["locations"],
        json!([{"path":path}]),
        "a line ACP cannot carry as a u32 is left out, not truncated to another line"
    );
    let overflow = announced("overflow");
    assert_eq!(
        overflow["title"],
        format!("Read src/parser.rs:{}", u64::MAX),
        "an end past the largest offset is left out, not wrapped"
    );
    assert_eq!(overflow["locations"], json!([{"path":path}]));
    assert!(
        peer.updates.iter().any(|frame| {
            let update = &frame["params"]["update"];
            update["sessionUpdate"] == "agent_message_chunk"
                && update["content"]["text"] == "still here"
        }),
        "a read at the largest offset leaves the projection answering: {:?}",
        peer.updates
    );
    assert_eq!(announced("exec")["title"], "Run dim-acp tests");
    assert_eq!(announced("exec")["kind"], "execute");
    assert_eq!(
        announced("grep")["title"],
        "Search Projection in crates/dim-acp",
        "a search names its pattern and the place it searches"
    );
    assert_eq!(announced("grep")["kind"], "search");
    assert_eq!(
        announced("grep")["locations"],
        json!([{"path":cwd.join("crates/dim-acp").to_str().unwrap()}])
    );
    assert_eq!(announced("fetch")["title"], "https://example.com/doc");
    assert_eq!(announced("fetch")["kind"], "fetch");
    assert_eq!(announced("unknown")["title"], "image_understand");
    assert_eq!(announced("unknown")["kind"], "other");
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_keeps_a_diff_for_whitespace_only_writes() {
    let home = Home::new();
    let cwd = fs::canonicalize(&home.0).unwrap();
    let daemon = home.daemon(move |wire| {
        wire.hello(METHODS);
        wire.created();
        let attach = wire.read("session.attach");
        wire.reply(&attach, json!({}));
        let history = wire.read("session.history");
        wire.reply(&history, json!({"events":[],"through":8,"nextAfter":8,"done":true}));
        let submit = wire.read("session.submit");
        let input = event(9,"input","input","message",json!({"submission_id":submit["params"]["submissionId"],"user":submit["params"]["user"],"mode":"queue"}));
        wire.reply(&submit, json!({"event":input}));
        let fact = |wire: &mut Wire, value: Value| wire.notice("session.event", json!({"sessionId":"session","branchId":"main","event":value}));
        fact(wire, event(10,"start","turn","start",json!({"turn_id":"turn"})));
        fact(wire, event(11,"consumed","input","consumed",json!({"input_id":"input"})));
        fact(wire, event(12,"newline","step","tool-use",json!({"turn_id":"turn","request_id":"model","call":{"id":"newline","name":"write","input":{"path":"newline.txt","content":"\n"}}})));
        fact(wire, event(13,"newline-done","step","tool-result",json!({"turn_id":"turn","request_id":"model","call_event_id":"newline","results":[{"call_id":"newline","result":{"content":"Wrote newline.txt","structuredContent":{"path":"newline.txt","bytesWritten":1,"revision":"r1","diff":"--- /dev/null\n+++ newline.txt\n@@ -0,0 +1 @@\n+\n"}}}]})));
        fact(wire, event(14,"spaces","step","tool-use",json!({"turn_id":"turn","request_id":"model","call":{"id":"spaces","name":"write","input":{"path":"spaces.txt","content":"   "}}})));
        fact(wire, event(15,"spaces-done","step","tool-result",json!({"turn_id":"turn","request_id":"model","call_event_id":"spaces","results":[{"call_id":"spaces","result":{"content":"Wrote spaces.txt","structuredContent":{"path":"spaces.txt","bytesWritten":3,"revision":"r1","diff":"--- /dev/null\n+++ spaces.txt\n@@ -0,0 +1 @@\n+   \n"}}}]})));
        fact(wire, event(16,"end","turn","end",json!({"turn_id":"turn","status":"completed","reason":"end_turn"})));
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    peer.response(2);
    peer.send(
        3,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"write blank files"}]}),
    );
    let response = peer.response(3);
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
    let updates: Vec<_> = peer
        .updates
        .iter()
        .map(|frame| &frame["params"]["update"])
        .filter(|update| update["toolCallId"].is_string())
        .collect();
    let id = |name: &str| json!(["main", "model", name]).to_string();
    let result = |name: &str| {
        updates
            .iter()
            .find(|update| {
                update["toolCallId"] == json!(id(name)) && update["status"] == "completed"
            })
            .unwrap_or_else(|| panic!("no result for {name}: {updates:?}"))
    };
    assert_eq!(
        result("newline")["content"],
        json!([
            {"type":"diff","path":cwd.join("newline.txt").to_str().unwrap(),"newText":"\n"},
            {"type":"content","content":{"type":"text","text":"Wrote newline.txt"}}
        ]),
        "a newline-only write keeps its diff"
    );
    assert_eq!(
        result("spaces")["content"],
        json!([
            {"type":"diff","path":cwd.join("spaces.txt").to_str().unwrap(),"newText":"   "},
            {"type":"content","content":{"type":"text","text":"Wrote spaces.txt"}}
        ]),
        "a space-only write keeps its diff"
    );
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_titles_builtin_and_mcp_tools_and_trims_blank_titles() {
    let home = Home::new();
    let daemon = home.daemon(move |wire| {
        wire.hello(METHODS);
        wire.created();
        let attach = wire.read("session.attach");
        wire.reply(&attach, json!({}));
        let history = wire.read("session.history");
        wire.reply(&history, json!({"events":[],"through":8,"nextAfter":8,"done":true}));
        let submit = wire.read("session.submit");
        let input = event(9,"input","input","message",json!({"submission_id":submit["params"]["submissionId"],"user":submit["params"]["user"],"mode":"queue"}));
        wire.reply(&submit, json!({"event":input}));
        let fact = |wire: &mut Wire, value: Value| wire.notice("session.event", json!({"sessionId":"session","branchId":"main","event":value}));
        fact(wire, event(10,"start","turn","start",json!({"turn_id":"turn"})));
        fact(wire, event(11,"consumed","input","consumed",json!({"input_id":"input"})));
        let calls = [
            ("agent", "agent", json!({"action":"request","title":"Review parser","prompt":"Review the parser","agentId":"reviewer"}), Value::Null),
            ("skill", "skill", json!({"skill_name":"test-audit"}), Value::Null),
            ("skill-multiline", "skill", json!({"skill_name":"test-audit\nreview"}), Value::Null),
            ("codemode", "run_js", json!({"title":"Check the CLI","code":"return 1"}), Value::Null),
            ("wait", "wait", json!({"taskId":"task-1"}), Value::Null),
            ("exec_stop", "exec_stop", json!({"taskId":"task-2"}), Value::Null),
            ("schedule", "schedule", json!({"action":"create","job":{"name":"nightly","schedule":{"every_minutes":30}}}), Value::Null),
            ("goal_update", "goal_update", json!({"status":"completed","summary":"done"}), Value::Null),
            ("recall", "recall", json!({"about":"parser"}), Value::Null),
            ("recall-multiline", "recall", json!({"about":"parser\ntypes"}), Value::Null),
            ("mcp_ops_disk_usage_h0123456789ab", "mcp_ops_disk_usage_h0123456789ab", json!({}), json!({"serverId":"ops","toolName":"disk_usage"})),
            ("mcp_docs_lookup_item_hfedcba987654", "mcp_docs_lookup_item_hfedcba987654", json!({}), json!({"serverId":"docs","toolName":"lookup/item"})),
            ("mcp_offline_tool_habcdef123456", "mcp_offline_tool_habcdef123456", json!({}), Value::Null),
            ("mcp_colon_my_server_tool_h000000000001", "mcp_colon_my_server_tool_h000000000001", json!({}), json!({"serverId":"temporary:aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa:my:server","toolName":"disk_usage"})),
            ("mcp_temporary_like_server_tool_h000000000002", "mcp_temporary_like_server_tool_h000000000002", json!({}), json!({"serverId":"temporary:a:b","toolName":"disk_usage"})),
            ("exec", "exec", json!({"command":"echo blank","title":"   "}), Value::Null),
            ("codemode-blank", "run_js", json!({"title":" \n ","code":"return 1"}), Value::Null),
            ("agent-blank", "agent", json!({"action":"request","title":" \n ","prompt":"Review"}), Value::Null),
            ("read-spaces", "read", json!({"path":" src/parser.rs "}), Value::Null),
            ("read-blank-path", "read", json!({"path":"   "}), Value::Null),
            ("web-fetch-spaces", "web_fetch", json!({"url":" https://example.com/page "}), Value::Null),
            ("exec-spaces", "exec", json!({"command":"  echo spaced  ","title":"   "}), Value::Null),
            ("exec-blank-command", "exec", json!({"command":"   "}), Value::Null),
        ];
        for (index, (id, name, input, mcp)) in calls.iter().enumerate() {
            let sequence = 12 + index as u64;
            let mut call = json!({"id":id,"name":name,"input":input});
            if !mcp.is_null() {
                call["mcp"] = mcp.clone();
            }
            fact(wire, event(sequence, id, "step", "tool-use", json!({"turn_id":"turn","request_id":"model","call":call})));
        }
        let end = 12 + calls.len() as u64;
        fact(wire, event(end, "end", "turn", "end", json!({"turn_id":"turn","status":"completed","reason":"end_turn"})));
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    peer.response(2);
    peer.send(
        3,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"title every tool"}]}),
    );
    let response = peer.response(3);
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
    let updates: Vec<_> = peer
        .updates
        .iter()
        .map(|frame| &frame["params"]["update"])
        .filter(|update| update["toolCallId"].is_string())
        .collect();
    let id = |name: &str| json!(["main", "model", name]).to_string();
    let announced = |name: &str| {
        updates
            .iter()
            .find(|update| {
                update["toolCallId"] == json!(id(name)) && update["rawInput"].is_object()
            })
            .unwrap_or_else(|| panic!("no announced call for {name}: {updates:?}"))
    };
    assert_eq!(announced("agent")["title"], "Review parser · reviewer");
    assert_eq!(announced("skill")["title"], "Skill: test-audit");
    assert_eq!(
        announced("skill-multiline")["title"],
        "Skill: test-audit review",
        "a skill name with a newline stays on one line"
    );
    assert_eq!(announced("codemode")["title"], "Check the CLI");
    assert_eq!(announced("codemode")["kind"], "execute");
    assert_eq!(announced("wait")["title"], "Wait for task task-1");
    assert_eq!(announced("exec_stop")["title"], "Stop task task-2");
    assert_eq!(announced("schedule")["title"], "Create schedule nightly");
    assert_eq!(
        announced("goal_update")["title"],
        "Update goal to completed"
    );
    assert_eq!(announced("recall")["title"], "Recall parser");
    assert_eq!(
        announced("recall-multiline")["title"],
        "Recall parser types",
        "a recall topic with a newline stays on one line"
    );
    assert_eq!(
        announced("mcp_ops_disk_usage_h0123456789ab")["title"],
        "ops/disk_usage"
    );
    assert_eq!(
        announced("mcp_ops_disk_usage_h0123456789ab")["kind"],
        "other"
    );
    assert_eq!(
        announced("mcp_docs_lookup_item_hfedcba987654")["title"],
        "docs/lookup/item"
    );
    assert_eq!(
        announced("mcp_docs_lookup_item_hfedcba987654")["kind"],
        "other"
    );
    assert_eq!(
        announced("mcp_offline_tool_habcdef123456")["title"],
        "mcp_offline_tool_habcdef123456",
        "a call without MCP identity keeps the name it was announced with"
    );
    assert_eq!(
        announced("mcp_colon_my_server_tool_h000000000001")["title"],
        "my:server/disk_usage"
    );
    assert_eq!(
        announced("mcp_temporary_like_server_tool_h000000000002")["title"],
        "temporary:a:b/disk_usage"
    );
    assert_eq!(announced("exec")["title"], "echo blank");
    assert_eq!(announced("exec")["kind"], "execute");
    assert_eq!(announced("codemode-blank")["title"], "Run code");
    assert_eq!(announced("agent-blank")["title"], "request");
    assert_eq!(
        announced("read-spaces")["title"],
        "Read  src/parser.rs ",
        "a read path keeps its surrounding spaces"
    );
    assert_eq!(
        announced("read-blank-path")["title"],
        "read",
        "a blank read path is absent"
    );
    assert_eq!(
        announced("web-fetch-spaces")["title"],
        " https://example.com/page ",
        "a fetch URL keeps its surrounding spaces"
    );
    assert_eq!(
        announced("exec-spaces")["title"],
        "echo spaced",
        "a blank exec title falls back to the command"
    );
    assert_eq!(
        announced("exec-blank-command")["title"],
        "exec",
        "a blank command is absent, so the exec title falls back to the name"
    );
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_permission_requests_name_the_tool_title_kind_and_location() {
    let home = Home::new();
    let cwd = fs::canonicalize(&home.0).unwrap();
    let daemon = home.daemon(move |wire| {
        let mut methods = METHODS.to_vec();
        methods.push("session.collaboration.approval.get");
        wire.hello(&methods);
        wire.created();
        let attach = wire.read("session.attach");
        wire.reply(&attach, json!({}));
        let history = wire.read("session.history");
        wire.reply(&history, json!({"events":[],"through":8,"nextAfter":8,"done":true}));
        let submit = wire.read("session.submit");
        let input = event(9,"input","input","message",json!({"submission_id":submit["params"]["submissionId"],"user":submit["params"]["user"],"mode":"queue"}));
        wire.reply(&submit, json!({"event":input}));
        let fact = |wire: &mut Wire, value: Value| wire.notice("session.event", json!({"sessionId":"session","branchId":"main","event":value}));
        fact(wire, event(10,"start","turn","start",json!({"turn_id":"turn"})));
        fact(wire, event(11,"consumed","input","consumed",json!({"input_id":"input"})));
        let approval = |wire: &mut Wire, request: &str, call: Value, reason: &str| {
            wire.notice("approval.request", json!({"sessionId":"session","branchId":"main","requestId":request,"call":call,"reason":reason}));
            let response = wire.read("approval.respond");
            assert_eq!(response["params"]["decision"], "deny");
            wire.reply(&response, json!({}));
            wire.notice("approval.resolved", json!({"sessionId":"session","branchId":"main","requestId":request,"decision":"deny"}));
        };
        approval(wire, "exec-title", json!({"name":"exec","input":{"command":"echo test","title":"Run tests"}}), "Run command?");
        approval(wire, "read", json!({"name":"read","input":{"path":"src/parser.rs","offset":42,"limit":20}}), "Read file?");
        approval(wire, "edit", json!({"name":"edit","input":{"path":"src/parser.rs"}}), "Edit file?");
        approval(wire, "exec-reason", json!({"name":"exec","input":{"command":"echo test"}}), "Run command?");
        wire.notice("approval.request", json!({"sessionId":"session","branchId":"review","requestId":"member","call":{"name":"member_approval_allow","input":{"approvalId":"route"}},"reason":"Leader admission"}));
        let detail = wire.read("session.collaboration.approval.get");
        assert_eq!(detail["params"], json!({"sessionId":"session","branchId":"review","requestId":"member"}));
        wire.reply(&detail, json!({"state":"pending","approvalId":"route","descriptor":{"delegationId":"delegation","member":{"agentId":"reviewer","sessionId":"member","branchId":"main"},"requestId":"original","call":{"name":"exec","input":{"command":"cargo test original action"}},"reason":"Member process request"}}));
        let response = wire.read("approval.respond");
        assert_eq!(response["params"]["decision"], "deny");
        wire.reply(&response, json!({}));
        wire.notice("approval.resolved", json!({"sessionId":"session","branchId":"review","requestId":"member","decision":"deny"}));
        wire.notice("approval.request", json!({"sessionId":"session","branchId":"review","requestId":"member-error","call":{"name":"member_approval_allow","input":{"approvalId":"route"}},"reason":"Leader admission"}));
        let detail = wire.read("session.collaboration.approval.get");
        wire.send(json!({"jsonrpc":"2.0","id":detail["id"],"error":{"code":-32000,"message":"Details unavailable","data":{"appError":"service_reloading"}}}));
        let response = wire.read("approval.respond");
        assert_eq!(response["params"]["decision"], "deny");
        wire.reply(&response, json!({}));
        wire.notice("approval.resolved", json!({"sessionId":"session","branchId":"review","requestId":"member-error","decision":"deny"}));
        fact(wire, event(12,"end","turn","end",json!({"turn_id":"turn","status":"completed","reason":"end_turn"})));
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    peer.response(2);
    peer.send(
        3,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"ask for approval"}]}),
    );
    let mut approvals = Vec::new();
    loop {
        let frame = peer.frame();
        match frame["method"].as_str() {
            Some("session/request_permission") => {
                approvals.push(frame.clone());
                peer.answer(
                    &frame,
                    json!({"outcome":{"outcome":"selected","optionId":"reject_once"}}),
                );
            }
            Some("session/update") => peer.updates.push(frame),
            Some("$/cancel_request") => {}
            _ => {
                assert_eq!(frame["id"], 3, "{frame}");
                assert_eq!(frame["result"]["stopReason"], "end_turn", "{frame}");
                break;
            }
        }
    }
    assert_eq!(approvals.len(), 6, "{approvals:?}");
    let titled = approvals
        .iter()
        .find(|frame| frame["params"]["toolCall"]["title"] == "Run tests")
        .expect("the titled exec approval");
    assert_eq!(titled["params"]["toolCall"]["kind"], "execute");
    assert!(
        titled["params"]["toolCall"].get("locations").is_none()
            || titled["params"]["toolCall"]["locations"] == json!([])
    );
    let path = cwd.join("src/parser.rs").to_str().unwrap().to_owned();
    let read = approvals
        .iter()
        .find(|frame| frame["params"]["toolCall"]["title"] == "Read src/parser.rs:42-61")
        .expect("the read approval");
    assert_eq!(read["params"]["toolCall"]["kind"], "read");
    assert_eq!(
        read["params"]["toolCall"]["locations"],
        json!([{"path":path,"line":42}])
    );
    let edit = approvals
        .iter()
        .find(|frame| frame["params"]["toolCall"]["title"] == "Edit src/parser.rs")
        .expect("the edit approval");
    assert_eq!(edit["params"]["toolCall"]["kind"], "edit");
    assert_eq!(
        edit["params"]["toolCall"]["locations"],
        json!([{"path":path}])
    );
    let reason = approvals
        .iter()
        .find(|frame| frame["params"]["toolCall"]["title"] == "Run command?")
        .expect("the untitled exec approval");
    assert_eq!(reason["params"]["toolCall"]["kind"], "execute");
    let member = approvals
        .iter()
        .find(|frame| {
            frame["params"]["toolCall"]["rawInput"]
                .get("member")
                .is_some()
        })
        .expect("the member approval");
    assert!(
        member["params"]["toolCall"]["title"]
            .as_str()
            .unwrap()
            .contains("review / reviewer / main: exec")
    );
    assert_eq!(member["params"]["toolCall"]["kind"], "execute");
    let failed = approvals
        .iter()
        .find(|frame| {
            frame["params"]["toolCall"]["title"]
                .as_str()
                .is_some_and(|title| title.contains("Cannot review"))
        })
        .expect("the failed member approval");
    assert_eq!(failed["params"]["toolCall"]["kind"], "other");
    assert_eq!(failed["params"]["options"].as_array().unwrap().len(), 1);
    peer.close();
    daemon.join().unwrap();
}

fn approval_prompt(home: &Home) -> Peer {
    let mut peer = Peer::start(home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(2).get("error").is_none());
    peer
}

fn run_approval_prompt(
    peer: &mut Peer,
    session: &str,
    id: i64,
    text: &str,
    mut answer: impl FnMut(&mut Peer, &Value),
) -> Vec<Value> {
    peer.send(
        id,
        "session/prompt",
        json!({"sessionId":session,"prompt":[{"type":"text","text":text}]}),
    );
    let mut permissions = Vec::new();
    loop {
        let frame = peer.frame();
        match frame["method"].as_str() {
            Some("session/request_permission") => {
                answer(peer, &frame);
                permissions.push(frame);
            }
            Some("session/update") => peer.updates.push(frame),
            Some("$/cancel_request") => {}
            _ => {
                assert_eq!(frame["id"], id, "{frame}");
                assert_eq!(frame["result"]["stopReason"], "end_turn", "{frame}");
                break;
            }
        }
    }
    permissions
}

fn approval_frame(peer: &mut Peer, wait: Duration) -> Value {
    let deadline = Instant::now() + wait;
    loop {
        let Some(frame) = peer.frame_before(deadline) else {
            panic!("the retried approval did not arrive within {wait:?}");
        };
        match frame["method"].as_str() {
            Some("session/request_permission") => return frame,
            Some("session/update") => peer.updates.push(frame),
            Some("$/cancel_request") => {}
            other => panic!("unexpected {other:?}: {frame}"),
        }
    }
}

fn response_with_permissions(peer: &mut Peer, id: i64) -> (Value, Vec<Value>) {
    let mut permissions = Vec::new();
    loop {
        let frame = peer.frame();
        if frame.get("id") == Some(&json!(id)) {
            return (frame, permissions);
        }
        match frame["method"].as_str() {
            Some("session/request_permission") => permissions.push(frame),
            Some("session/update") => peer.updates.push(frame),
            Some("$/cancel_request") => {}
            _ => panic!("unexpected frame while loading: {frame}"),
        }
    }
}

fn finish_prompt(peer: &mut Peer, id: i64) {
    loop {
        let frame = peer.frame();
        match frame["method"].as_str() {
            Some("session/update") => peer.updates.push(frame),
            Some("$/cancel_request") => {}
            _ => {
                assert_eq!(frame["id"], id, "{frame}");
                assert_eq!(frame["result"]["stopReason"], "end_turn", "{frame}");
                break;
            }
        }
    }
}

fn ordinary_round_trip(peer: &mut Peer, ids: &[i64], prompt: Option<i64>) -> Option<Value> {
    for id in ids {
        peer.send(*id, "session/list", json!({}));
    }
    let mut listed = vec![false; ids.len()];
    let mut ended = None;
    while !listed.iter().all(|seen| *seen) || (prompt.is_some() && ended.is_none()) {
        let frame = peer.frame();
        match frame["method"].as_str() {
            Some("session/request_permission") => {
                panic!("a finished approval asked again: {frame}");
            }
            Some("session/update") => peer.updates.push(frame),
            Some("$/cancel_request") => {}
            _ => {
                if let Some(index) = ids.iter().position(|id| frame["id"] == json!(id)) {
                    assert!(frame.get("error").is_none(), "{frame}");
                    listed[index] = true;
                } else if Some(frame["id"].clone()) == prompt.map(Value::from) {
                    assert!(frame.get("error").is_none(), "{frame}");
                    assert_eq!(frame["result"]["stopReason"], "end_turn", "{frame}");
                    ended = Some(frame);
                } else {
                    panic!("unexpected frame while listing: {frame}");
                }
            }
        }
    }
    ended
}

fn session_event(wire: &mut Wire, event: Value) {
    wire.notice(
        "session.event",
        json!({"sessionId":"session","branchId":"main","event":event}),
    );
}

fn start_approval_session(wire: &mut Wire, features: &[&str], attach: Value) {
    wire.hello(features);
    wire.created();
    let request = wire.read("session.attach");
    wire.reply(&request, attach);
    let history = wire.read("session.history");
    wire.reply(
        &history,
        json!({"events":[],"through":8,"nextAfter":8,"done":true}),
    );
    let submit = wire.read("session.submit");
    let input = event(
        9,
        "input",
        "input",
        "message",
        json!({"submission_id":submit["params"]["submissionId"],"user":submit["params"]["user"],"mode":"queue"}),
    );
    wire.reply(&submit, json!({"event":input}));
    session_event(
        wire,
        event(10, "start", "turn", "start", json!({"turn_id":"turn"})),
    );
    session_event(
        wire,
        event(
            11,
            "consumed",
            "input",
            "consumed",
            json!({"input_id":"input"}),
        ),
    );
}

fn finish_approval_session(wire: &mut Wire) {
    session_event(
        wire,
        event(
            12,
            "end",
            "turn",
            "end",
            json!({"turn_id":"turn","status":"completed","reason":"end_turn"}),
        ),
    );
    detached_eof(wire);
}

fn approval_daemon(
    home: &Home,
    features: Vec<&'static str>,
    flow: impl FnOnce(&mut Wire) + Send + 'static,
) -> thread::JoinHandle<()> {
    approval_daemon_with_attach(home, features, json!({"origin":"acp"}), flow)
}

fn approval_daemon_with_attach(
    home: &Home,
    features: Vec<&'static str>,
    attach: Value,
    flow: impl FnOnce(&mut Wire) + Send + 'static,
) -> thread::JoinHandle<()> {
    home.daemon(move |wire| {
        start_approval_session(wire, &features, attach);
        flow(wire);
        finish_approval_session(wire);
    })
}

fn approval_params(request: &str, call: Value, env: Option<&str>, reason: &str) -> Value {
    let grant = match call["name"].as_str() {
        Some("request_resource_access") => Some(json!({
            "path": call["input"]["path"],
            "kind": call["input"]["kind"],
            "mode": call["input"]["mode"],
        })),
        Some(name @ ("read" | "write" | "edit")) => call["input"]["path"]
            .as_str()
            .filter(|path| !path.is_empty())
            .map(|path| json!({"path":path,"kind":"file","mode":if name == "read" { "read" } else { "write" }})),
        _ => None,
    };
    let mut params = json!({"sessionId":"session","branchId":"main","requestId":request,"call":call,"reason":reason});
    if let Some(env) = env {
        params["env"] = json!(env);
    }
    if let Some(grant) = grant {
        params["grant"] = grant;
    }
    params
}

fn ask_approval(wire: &mut Wire, request: &str, call: Value, env: Option<&str>, reason: &str) {
    wire.notice(
        "approval.request",
        approval_params(request, call, env, reason),
    );
}

fn expected_approval(request: &str, decision: &str, grant: bool) -> Value {
    let mut expected =
        json!({"sessionId":"session","branchId":"main","requestId":request,"decision":decision});
    if grant {
        expected["grantScope"] = json!("session");
    }
    expected
}

fn settle_approval(wire: &mut Wire, response: &Value, decision: &str) {
    wire.reply(response, json!({}));
    wire.notice(
        "approval.resolved",
        json!({"sessionId":"session","branchId":"main","requestId":response["params"]["requestId"],"decision":decision}),
    );
}

fn resolve_approval(wire: &mut Wire, request: &str, decision: &str) {
    wire.notice(
        "approval.resolved",
        json!({"sessionId":"session","branchId":"main","requestId":request,"decision":decision}),
    );
}

fn reject_grant(wire: &mut Wire, response: &Value, code: i32, app: &str, message: &str) {
    wire.send(json!({"jsonrpc":"2.0","id":response["id"],"error":{"code":code,"message":message,"data":{"appError":app}}}));
}

fn reject_shutdown(wire: &mut Wire, response: &Value) {
    wire.send(
        json!({"jsonrpc":"2.0","id":response["id"],"error":{"code":-32603,"message":"Server is shutting down"}}),
    );
}

fn resource_options() -> Value {
    json!([
        {"optionId":"allow_session","name":"Allow for this session","kind":"allow_always"},
        {"optionId":"reject_once","name":"Reject once","kind":"reject_once"}
    ])
}

fn completed_grant(peer: &Peer) -> bool {
    peer.updates.iter().any(|frame| {
        frame["params"]["update"]["sessionUpdate"] == "tool_call_update"
            && frame["params"]["update"]["status"] == "completed"
            && frame["params"]["update"]["toolCallId"]
                .as_str()
                .is_some_and(|id| id.contains("call-grant"))
            && frame.to_string().contains("Granted read access to dir")
    })
}

#[test]
fn acp_stdio_resource_access_offers_only_a_session_grant() {
    let home = Home::new();
    let outside = tempfile::tempdir().unwrap();
    let path = outside.path().to_str().unwrap().to_owned();
    let daemon_path = path.clone();
    let (cancel_reply, cancel_answered) = mpsc::channel();
    let (unknown_reply, unknown_answered) = mpsc::channel();
    let daemon = home.daemon(move |wire| {
        start_approval_session(wire, METHODS, json!({"origin":"acp"}));
        let ask = |wire: &mut Wire, request: &str, mode: &str, reason: &str| {
            ask_approval(
                wire,
                request,
                json!({"name":"request_resource_access","input":{"path":daemon_path,"kind":"dir","mode":mode,"reason":"Read fixture logs"}}),
                None,
                reason,
            )
        };

        ask(
            wire,
            "resource-allow",
            "read",
            &format!("Grant read access to directory {daemon_path}: Read fixture logs"),
        );
        let response = wire.read("approval.respond");
        assert_eq!(
            response["params"],
            expected_approval("resource-allow", "allow", true)
        );
        settle_approval(wire, &response, "allow");

        ask(
            wire,
            "resource-reject",
            "read",
            &format!("Grant read access to directory {daemon_path}: Reject this"),
        );
        let response = wire.read("approval.respond");
        assert_eq!(
            response["params"],
            expected_approval("resource-reject", "deny", false)
        );
        settle_approval(wire, &response, "deny");

        ask(
            wire,
            "resource-cancel",
            "read",
            &format!("Grant read access to directory {daemon_path}: Cancel this"),
        );
        ask(
            wire,
            "resource-unknown",
            "read",
            &format!("Grant read access to directory {daemon_path}: Unknown this"),
        );
        ask(
            wire,
            "resource-final",
            "write",
            "Please review this request",
        );
        let response = wire.read("approval.respond");
        assert_eq!(
            response["params"],
            expected_approval("resource-final", "deny", false),
            "a cancelled or unoffered reply must not answer its approval"
        );
        settle_approval(wire, &response, "deny");
        cancel_answered.recv_timeout(PATIENCE).unwrap();
        unknown_answered.recv_timeout(PATIENCE).unwrap();
        for request in ["resource-cancel", "resource-unknown"] {
            wire.notice(
                "approval.cancelled",
                json!({"sessionId":"session","branchId":"main","requestId":request}),
            );
        }
        ask(wire, "resource-disconnect", "read", "Disconnect this");
        detached_eof(wire);
    });
    let mut peer = approval_prompt(&home);
    peer.send(
        3,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"grant access"}]}),
    );
    let mut titles = Vec::new();
    let disconnect = loop {
        let frame = peer.frame();
        if frame["method"] == "session/update" {
            peer.updates.push(frame);
            continue;
        }
        if frame["method"] == "$/cancel_request" {
            continue;
        }
        assert_eq!(frame["method"], "session/request_permission", "{frame}");
        assert_eq!(frame["params"]["toolCall"]["kind"], "other");
        assert!(
            frame["params"]["toolCall"].get("locations").is_none(),
            "a resource request must not carry a location that hides its title: {frame}"
        );
        assert_eq!(frame["params"]["options"], resource_options());
        let title = frame["params"]["toolCall"]["title"]
            .as_str()
            .unwrap()
            .to_owned();
        let (mode, reason) = if title.contains("Please review this request") {
            ("write", "Please review this request")
        } else {
            ("read", title.rsplit(": ").next().unwrap())
        };
        assert!(
            title.starts_with(&format!("{mode} dir {path}: ")),
            "the title must keep the mode, kind and requested path when the reason changes: {title}"
        );
        match reason {
            "Read fixture logs" => peer.answer(
                &frame,
                json!({"outcome":{"outcome":"selected","optionId":"allow_session"}}),
            ),
            "Reject this" => peer.answer(
                &frame,
                json!({"outcome":{"outcome":"selected","optionId":"reject_once"}}),
            ),
            "Cancel this" => {
                writeln!(peer.input, "{}", json!({"jsonrpc":"2.0","id":frame["id"],"error":{"code":-32800,"message":"cancelled"}})).unwrap();
                peer.input.flush().unwrap();
                cancel_reply.send(()).unwrap();
            }
            "Unknown this" => {
                peer.answer(
                    &frame,
                    json!({"outcome":{"outcome":"selected","optionId":"allow_once"}}),
                );
                unknown_reply.send(()).unwrap();
            }
            "Please review this request" => peer.answer(
                &frame,
                json!({"outcome":{"outcome":"selected","optionId":"reject_once"}}),
            ),
            "Disconnect this" => break frame,
            other => panic!("unexpected approval reason {other}"),
        }
        titles.push(title);
    };
    assert_eq!(titles.len(), 5, "{titles:?}");
    assert_eq!(disconnect["params"]["options"], resource_options());
    let title = disconnect["params"]["toolCall"]["title"].as_str().unwrap();
    assert!(title.starts_with(&format!("read dir {path}: ")), "{title}");
    assert!(
        disconnect["params"]["toolCall"].get("locations").is_none(),
        "{disconnect}"
    );
    peer.close();
    daemon.join().unwrap();
}

struct FileApprovalCase {
    request: &'static str,
    call: Value,
    env: Option<&'static str>,
    title: &'static str,
    reason: &'static str,
    options: usize,
    choice: &'static str,
}

fn file_approval_cases(envs_supported: bool) -> Vec<FileApprovalCase> {
    let (unknown_options, unknown_choice) = if envs_supported {
        (2, "reject_once")
    } else {
        (3, "allow_session")
    };
    let mut cases = vec![
        FileApprovalCase {
            request: "read-once",
            call: json!({"name":"read","input":{"path":"read-local.txt"}}),
            env: Some("local"),
            title: "Read read-local.txt",
            reason: "Read read-local.txt",
            options: 3,
            choice: "allow_once",
        },
        FileApprovalCase {
            request: "read-offset",
            call: json!({"name":"read","input":{"path":"read-offset.txt","offset":42,"limit":20}}),
            env: Some("local"),
            title: "Read read-offset.txt:42-61",
            reason: "Read read-offset.txt",
            options: 3,
            choice: "allow_once",
        },
        FileApprovalCase {
            request: "read-symlink",
            call: json!({"name":"read","input":{"path":"docs/latest.txt"}}),
            env: Some("local"),
            title: "Read docs/latest.txt",
            reason: "Grant read access to file /shared/archive/report.txt: docs/latest.txt is a symbolic link",
            options: 3,
            choice: "allow_once",
        },
        FileApprovalCase {
            request: "write-session",
            call: json!({"name":"write","input":{"path":"write-local.txt"}}),
            env: Some("local"),
            title: "Write write-local.txt",
            reason: "Write write-local.txt",
            options: 3,
            choice: "allow_session",
        },
        FileApprovalCase {
            request: "edit-reject",
            call: json!({"name":"edit","input":{"path":"edit-local.txt"}}),
            env: Some("local"),
            title: "Edit edit-local.txt",
            reason: "Edit edit-local.txt",
            options: 3,
            choice: "reject_once",
        },
        FileApprovalCase {
            request: "read-remote",
            call: json!({"name":"read","input":{"path":"read-remote.txt"}}),
            env: Some("worker-a"),
            title: "Read read-remote.txt",
            reason: "Read file?",
            options: 2,
            choice: "allow_once",
        },
        FileApprovalCase {
            request: "read-unknown",
            call: json!({"name":"read","input":{"path":"read-unknown.txt"}}),
            env: None,
            title: "Read read-unknown.txt",
            reason: "Read read-unknown.txt",
            options: unknown_options,
            choice: unknown_choice,
        },
        FileApprovalCase {
            request: "exec-once",
            call: json!({"name":"exec","input":{"command":"echo local"}}),
            env: Some("local"),
            title: "Run a local command",
            reason: "Run a local command",
            options: 2,
            choice: "allow_once",
        },
        FileApprovalCase {
            request: "glob-reject",
            call: json!({"name":"glob","input":{"pattern":"*.rs","path":"src"}}),
            env: Some("local"),
            title: "Search *.rs in src",
            reason: "Search files",
            options: 2,
            choice: "reject_once",
        },
    ];
    for (request, input) in [
        ("write-missing-path", json!({})),
        ("write-numeric-path", json!({"path":42})),
        ("write-empty-path", json!({"path":""})),
    ] {
        cases.push(FileApprovalCase {
            request,
            call: json!({"name":"write","input":input}),
            env: Some("local"),
            title: "write",
            reason: "Write file?",
            options: 2,
            choice: "allow_once",
        });
    }
    cases
}

fn file_options(options: usize) -> Value {
    if options == 3 {
        json!([
            {"optionId":"allow_once","name":"Allow once","kind":"allow_once"},
            {"optionId":"allow_session","name":"Allow for this session","kind":"allow_always"},
            {"optionId":"reject_once","name":"Reject once","kind":"reject_once"}
        ])
    } else {
        json!([
            {"optionId":"allow_once","name":"Allow once","kind":"allow_once"},
            {"optionId":"reject_once","name":"Reject once","kind":"reject_once"}
        ])
    }
}

#[test]
fn acp_stdio_without_a_bound_grant_offers_only_single_use_options() {
    let home = Home::new();
    let outside = tempfile::tempdir().unwrap();
    let path = outside.path().to_str().unwrap().to_owned();
    let daemon_path = path.clone();
    let daemon = approval_daemon(&home, METHODS.to_vec(), move |wire| {
        let mut resource = approval_params(
            "resource-no-grant",
            json!({"name":"request_resource_access","input":{"path":daemon_path,"kind":"dir","mode":"read","reason":"Read the fixture directory"}}),
            None,
            "Read the fixture directory",
        );
        resource.as_object_mut().unwrap().remove("grant");
        wire.notice("approval.request", resource);
        let response = wire.read("approval.respond");
        assert_eq!(
            response["params"],
            expected_approval("resource-no-grant", "deny", false)
        );
        settle_approval(wire, &response, "deny");
        let mut file = approval_params(
            "file-no-grant",
            json!({"name":"read","input":{"path":"read-none.txt"}}),
            Some("local"),
            "Read read-none.txt",
        );
        file.as_object_mut().unwrap().remove("grant");
        wire.notice("approval.request", file);
        let response = wire.read("approval.respond");
        assert_eq!(
            response["params"],
            expected_approval("file-no-grant", "allow", false)
        );
        settle_approval(wire, &response, "allow");
    });
    let mut peer = approval_prompt(&home);
    let permissions =
        run_approval_prompt(&mut peer, "session", 3, "without grant", |peer, frame| {
            let title = frame["params"]["toolCall"]["title"].as_str().unwrap();
            if title.starts_with("read dir ") {
                assert_eq!(
                    frame["params"]["options"],
                    json!([{"optionId":"reject_once","name":"Reject once","kind":"reject_once"}]),
                    "{frame}"
                );
                peer.answer(
                    frame,
                    json!({"outcome":{"outcome":"selected","optionId":"reject_once"}}),
                );
            } else {
                assert_eq!(frame["params"]["options"], file_options(2), "{frame}");
                peer.answer(
                    frame,
                    json!({"outcome":{"outcome":"selected","optionId":"allow_once"}}),
                );
            }
        });
    assert_eq!(permissions.len(), 2, "{permissions:?}");
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_file_approvals_offer_a_session_grant_only_when_verified_local() {
    for envs_supported in [true, false] {
        let home = Home::new();
        let (unoffered_reply, unoffered_answered) = mpsc::channel();
        let mut features = METHODS.to_vec();
        if envs_supported {
            features.push("session.create.envs");
        }
        let daemon = approval_daemon(&home, features, move |wire| {
            for case in file_approval_cases(envs_supported) {
                ask_approval(wire, case.request, case.call, case.env, case.reason);
                let (decision, grant) = match case.choice {
                    "allow_session" => ("allow", true),
                    "allow_once" => ("allow", false),
                    _ => ("deny", false),
                };
                let response = wire.read("approval.respond");
                assert_eq!(
                    response["params"],
                    expected_approval(case.request, decision, grant),
                    "{}",
                    case.request
                );
                settle_approval(wire, &response, decision);
            }
            for request in ["remote-unoffered", "remote-final"] {
                ask_approval(
                    wire,
                    request,
                    json!({"name":"read","input":{"path":format!("{request}.txt")}}),
                    Some("worker-a"),
                    "Read file?",
                );
            }
            let response = wire.read("approval.respond");
            assert_eq!(
                response["params"],
                expected_approval("remote-final", "deny", false),
                "an unoffered session option must not answer its approval"
            );
            settle_approval(wire, &response, "deny");
            unoffered_answered.recv_timeout(PATIENCE).unwrap();
            wire.notice(
                "approval.cancelled",
                json!({"sessionId":"session","branchId":"main","requestId":"remote-unoffered"}),
            );
        });
        let mut peer = approval_prompt(&home);
        let cases = file_approval_cases(envs_supported);
        let mut index = 0;
        let permissions =
            run_approval_prompt(&mut peer, "session", 3, "file approvals", |peer, frame| {
                if index == cases.len() {
                    assert_eq!(frame["params"]["options"], file_options(2), "{frame}");
                    let title = frame["params"]["toolCall"]["title"].as_str().unwrap();
                    let unoffered = title.contains("unoffered");
                    let choice = if unoffered {
                        "allow_session"
                    } else {
                        "reject_once"
                    };
                    peer.answer(
                        frame,
                        json!({"outcome":{"outcome":"selected","optionId":choice}}),
                    );
                    if unoffered {
                        unoffered_reply.send(()).unwrap();
                    }
                    return;
                }
                let case = &cases[index];
                index += 1;
                assert_eq!(frame["params"]["toolCall"]["title"], case.title, "{frame}");
                if case.request == "read-offset" {
                    assert_eq!(
                        frame["params"]["toolCall"]["locations"],
                        json!([{"path":"read-offset.txt","line":42}]),
                        "{frame}"
                    );
                }
                assert_eq!(
                    frame["params"]["options"],
                    file_options(case.options),
                    "{frame}"
                );
                if case.options == 3 {
                    assert_eq!(
                        frame["params"]["toolCall"]["content"][0]["content"]["text"], case.reason,
                        "{frame}"
                    );
                } else {
                    assert!(
                        frame["params"]["toolCall"].get("content").is_none(),
                        "{frame}"
                    );
                }
                peer.answer(
                    frame,
                    json!({"outcome":{"outcome":"selected","optionId":case.choice}}),
                );
            });
        assert_eq!(index, cases.len(), "{permissions:?}");
        assert_eq!(permissions.len(), cases.len() + 2, "{permissions:?}");
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn acp_stdio_file_session_grants_require_a_known_nonmember_origin() {
    for (attach, grantable, resource) in [
        (
            json!({"origin":"client","parentSessionId":"leader"}),
            false,
            false,
        ),
        (json!({"origin":"internal"}), false, true),
        (json!({}), false, false),
        (json!({"origin":"acp"}), true, false),
    ] {
        let home = Home::new();
        let (unoffered_reply, unoffered_answered) = mpsc::channel();
        let daemon = approval_daemon_with_attach(&home, METHODS.to_vec(), attach, move |wire| {
            for request in ["member-unoffered", "member-final"] {
                ask_approval(
                    wire,
                    request,
                    json!({"name":"read","input":{"path":format!("{request}.txt")}}),
                    Some("local"),
                    "Read member.txt",
                );
            }
            if resource {
                ask_approval(
                    wire,
                    "member-resource",
                    json!({"name":"request_resource_access","input":{"path":"member-dir","kind":"dir","mode":"read","reason":"Read member dir"}}),
                    None,
                    "Grant read access to directory member-dir: Read member dir",
                );
            }
            let expected = if !grantable && !resource { 1 } else { 2 };
            let responses: Vec<Value> = (0..expected)
                .map(|_| wire.read("approval.respond"))
                .collect();
            for response in &responses {
                let request = response["params"]["requestId"].as_str().unwrap();
                let (decision, grant) = match request {
                    "member-resource" => {
                        assert!(resource);
                        ("allow", true)
                    }
                    "member-unoffered" => {
                        assert!(grantable);
                        ("allow", true)
                    }
                    "member-final" => ("deny", false),
                    other => panic!("unexpected approval {other}"),
                };
                assert_eq!(
                    response["params"],
                    expected_approval(request, decision, grant)
                );
                settle_approval(wire, response, decision);
            }
            unoffered_answered.recv_timeout(PATIENCE).unwrap();
            wire.notice(
                "approval.cancelled",
                json!({"sessionId":"session","branchId":"main","requestId":"member-unoffered"}),
            );
        });
        let mut peer = approval_prompt(&home);
        let permissions = run_approval_prompt(
            &mut peer,
            "session",
            3,
            "member approvals",
            |peer, frame| {
                let title = frame["params"]["toolCall"]["title"].as_str().unwrap();
                if title.starts_with("read dir ") {
                    assert!(resource);
                    assert_eq!(frame["params"]["options"], resource_options(), "{frame}");
                    peer.answer(
                        frame,
                        json!({"outcome":{"outcome":"selected","optionId":"allow_session"}}),
                    );
                    return;
                }
                assert_eq!(
                    frame["params"]["options"],
                    file_options(if grantable { 3 } else { 2 }),
                    "{frame}"
                );
                let unoffered = title.contains("unoffered");
                let choice = if unoffered {
                    "allow_session"
                } else {
                    "reject_once"
                };
                peer.answer(
                    frame,
                    json!({"outcome":{"outcome":"selected","optionId":choice}}),
                );
                if unoffered {
                    unoffered_reply.send(()).unwrap();
                }
            },
        );
        assert_eq!(permissions.len(), if resource { 3 } else { 2 });
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn acp_stdio_a_rejected_grant_reasks_once_without_the_session_option() {
    struct RetryCase {
        request: &'static str,
        call: Value,
        env: Option<&'static str>,
        reason: &'static str,
        first: Value,
        second: Value,
        choice: &'static str,
        decision: &'static str,
        code: i32,
        app: &'static str,
        error: String,
    }
    let path = DecideError::InvalidGrant {
        reason: "Write grants cannot target Dim's product home directory".into(),
    }
    .to_string();
    let storage = DecideError::GrantFailed {
        reason: "Session grants storage is unavailable".into(),
    }
    .to_string();
    let retry_target = std::env::temp_dir()
        .join("retry.txt")
        .to_string_lossy()
        .into_owned();
    for case in [
        RetryCase {
            request: "retry-file",
            call: json!({"name":"read","input":{"path":"retry.txt"}}),
            env: Some("local"),
            reason: "Read retry.txt",
            first: file_options(3),
            second: file_options(2),
            choice: "allow_once",
            decision: "allow",
            code: -32602,
            app: "invalid_params",
            error: path.clone(),
        },
        RetryCase {
            request: "retry-resource",
            call: json!({"name":"request_resource_access","input":{"path":"retry-dir","kind":"dir","mode":"read","reason":"Read retry dir"}}),
            env: None,
            reason: "Grant read access to directory retry-dir: Read retry dir",
            first: resource_options(),
            second: json!([{"optionId":"reject_once","name":"Reject once","kind":"reject_once"}]),
            choice: "reject_once",
            decision: "deny",
            code: -32602,
            app: "invalid_params",
            error: path.clone(),
        },
        RetryCase {
            request: "retry-storage",
            call: json!({"name":"read","input":{"path":"retry-storage.txt"}}),
            env: Some("local"),
            reason: "Read retry-storage.txt",
            first: file_options(3),
            second: file_options(2),
            choice: "allow_once",
            decision: "allow",
            code: -32000,
            app: "session_grants_failed",
            error: storage,
        },
    ] {
        let RetryCase {
            request,
            call,
            env,
            reason,
            first,
            second,
            choice,
            decision,
            code,
            app,
            error,
        } = case;
        let daemon_error = error.clone();
        let daemon_target = retry_target.clone();
        let home = Home::new();
        let daemon = approval_daemon(&home, METHODS.to_vec(), move |wire| {
            let mut params = approval_params(request, call, env, reason);
            if request == "retry-file" {
                params["grant"]["path"] = json!(daemon_target);
            }
            wire.notice("approval.request", params);
            let granted = wire.read("approval.respond");
            assert_eq!(granted["params"], expected_approval(request, "allow", true));
            reject_grant(wire, &granted, code, app, &daemon_error);
            let retried = wire.read("approval.respond");
            assert_eq!(
                retried["params"],
                expected_approval(request, decision, false)
            );
            settle_approval(wire, &retried, decision);
        });
        let mut peer = approval_prompt(&home);
        peer.send(
            3,
            "session/prompt",
            json!({"sessionId":"session","prompt":[{"type":"text","text":"retry"}]}),
        );
        let granted = approval_frame(&mut peer, PATIENCE);
        assert_eq!(granted["params"]["options"], first, "{granted}");
        let first_id = granted["params"]["toolCall"]["toolCallId"]
            .as_str()
            .expect("a non-empty toolCallId");
        assert!(!first_id.is_empty());
        peer.answer(
            &granted,
            json!({"outcome":{"outcome":"selected","optionId":"allow_session"}}),
        );
        let retried = approval_frame(&mut peer, Duration::from_secs(5));
        let retry_id = retried["params"]["toolCall"]["toolCallId"]
            .as_str()
            .expect("a non-empty toolCallId");
        assert!(!retry_id.is_empty());
        assert_ne!(retry_id, first_id, "{retried}");
        assert_eq!(retried["params"]["options"], second, "{retried}");
        if request == "retry-file" {
            assert!(
                retried["params"]["toolCall"]["title"]
                    .as_str()
                    .unwrap()
                    .contains(&format!("(resolves to {retry_target})")),
                "{retried}"
            );
        }
        assert_eq!(
            retried["params"]["toolCall"]["content"][0]["content"]["text"], error,
            "{retried}"
        );
        peer.answer(
            &retried,
            json!({"outcome":{"outcome":"selected","optionId":choice}}),
        );
        finish_prompt(&mut peer, 3);
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn acp_stdio_finished_approvals_do_not_ask_again() {
    #[derive(Clone, Copy)]
    enum Ending {
        Unknown,
        Cancelled,
        SettledThenFailure,
        FailureThenSettled,
        ShuttingDown,
    }
    let unknown = DecideError::Unknown.to_string();
    let cancelled = DecideError::Cancelled.to_string();
    let invalid = DecideError::InvalidGrant {
        reason: "Write grants cannot target Dim's product home directory".into(),
    }
    .to_string();
    let failed = DecideError::GrantFailed {
        reason: "Session grants write failed".into(),
    }
    .to_string();
    for (ending, round_trips) in [
        (Ending::Unknown, 1),
        (Ending::Cancelled, 1),
        (Ending::SettledThenFailure, 2),
        (Ending::FailureThenSettled, 1),
        (Ending::ShuttingDown, 1),
    ] {
        let home = Home::new();
        let unknown = unknown.clone();
        let cancelled = cancelled.clone();
        let invalid = invalid.clone();
        let failed = failed.clone();
        let (seen, answered) = std::sync::mpsc::sync_channel::<()>(0);
        let daemon = approval_daemon(&home, METHODS.to_vec(), move |wire| {
            ask_approval(
                wire,
                "ended",
                json!({"name":"read","input":{"path":"ended.txt"}}),
                Some("local"),
                "Read ended.txt",
            );
            let response = wire.read("approval.respond");
            assert_eq!(
                response["params"],
                expected_approval("ended", "allow", true)
            );
            seen.send(()).unwrap();
            let round_trip = |wire: &mut Wire| {
                let list = wire.read("session.list");
                wire.reply(&list, json!([]));
            };
            match ending {
                Ending::Unknown | Ending::Cancelled => {
                    let reason = if matches!(ending, Ending::Cancelled) {
                        &cancelled
                    } else {
                        &unknown
                    };
                    reject_grant(wire, &response, -32602, "invalid_params", reason);
                    round_trip(wire);
                    resolve_approval(wire, "ended", "allow");
                }
                Ending::SettledThenFailure => {
                    resolve_approval(wire, "ended", "allow");
                    round_trip(wire);
                    reject_grant(wire, &response, -32602, "invalid_params", &invalid);
                    round_trip(wire);
                }
                Ending::FailureThenSettled => {
                    reject_grant(wire, &response, -32000, "session_grants_failed", &failed);
                    round_trip(wire);
                    resolve_approval(wire, "ended", "allow");
                }
                Ending::ShuttingDown => {
                    reject_shutdown(wire, &response);
                    round_trip(wire);
                    resolve_approval(wire, "ended", "allow");
                }
            }
        });
        let mut peer = approval_prompt(&home);
        peer.send(
            3,
            "session/prompt",
            json!({"sessionId":"session","prompt":[{"type":"text","text":"ended"}]}),
        );
        let granted = approval_frame(&mut peer, PATIENCE);
        assert_eq!(granted["params"]["options"], file_options(3), "{granted}");
        let id = granted["params"]["toolCall"]["toolCallId"]
            .as_str()
            .expect("a non-empty toolCallId");
        assert!(!id.is_empty());
        peer.answer(
            &granted,
            json!({"outcome":{"outcome":"selected","optionId":"allow_session"}}),
        );
        answered.recv_timeout(PATIENCE).unwrap();
        let ids: Vec<i64> = (0..round_trips).map(|round| 4 + round).collect();
        let ended = ordinary_round_trip(&mut peer, &ids, Some(3));
        if let Some(frame) = ended {
            assert_eq!(frame["result"]["stopReason"], "end_turn", "{frame}");
        } else {
            finish_prompt(&mut peer, 3);
        }
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn acp_stdio_loading_refusal_reasks_after_history() {
    for resend in [false, true] {
        let home = Home::new();
        let error = DecideError::InvalidGrant {
            reason: "Write grants cannot target Dim's product home directory".into(),
        }
        .to_string();
        let daemon_error = error.clone();
        let (held_signal, held_seen) = std::sync::mpsc::sync_channel::<()>(0);
        let (refused, refused_seen) = std::sync::mpsc::sync_channel::<()>(0);
        let (listed, listed_seen) = std::sync::mpsc::sync_channel::<()>(0);
        let (settled, settled_seen) = std::sync::mpsc::sync_channel::<()>(0);
        let (done, done_seen) = std::sync::mpsc::sync_channel::<()>(0);
        let daemon = home.daemon(move |wire| {
            wire.hello(METHODS);
            wire.created();
            let attach = wire.read("session.attach");
            wire.reply(&attach, json!({"origin":"acp"}));
            let history = wire.read("session.history");
            wire.reply(
                &history,
                json!({"events":[],"through":8,"nextAfter":8,"done":true}),
            );
            let request = approval_params(
                "loading",
                json!({"name":"read","input":{"path":"loading.txt"}}),
                Some("local"),
                "Read loading.txt",
            );
            wire.notice("approval.request", request.clone());
            let attach = wire.read("session.attach");
            wire.reply(&attach, json!({"origin":"acp"}));
            let held = wire.read("session.history");
            if resend {
                wire.notice("approval.request", request);
            }
            held_signal.send(()).unwrap();
            let response = wire.read("approval.respond");
            assert_eq!(
                response["params"],
                expected_approval("loading", "allow", true)
            );
            reject_grant(wire, &response, -32602, "invalid_params", &daemon_error);
            if resend {
                resolve_approval(wire, "loading", "allow");
            }
            refused.send(()).unwrap();
            let list = wire.read("session.list");
            wire.reply(&list, json!([]));
            listed_seen.recv_timeout(PATIENCE).unwrap();
            wire.reply(
                &held,
                json!({"events":[],"through":8,"nextAfter":8,"done":true}),
            );
            if !resend {
                let retry = wire.read("approval.respond");
                assert_eq!(
                    retry["params"],
                    expected_approval("loading", "allow", false)
                );
                settle_approval(wire, &retry, "allow");
                settled.send(()).unwrap();
            }
            let list = wire.read("session.list");
            wire.reply(&list, json!([]));
            done.send(()).unwrap();
            detached_eof(wire);
        });
        let mut peer = approval_prompt(&home);
        let first = approval_frame(&mut peer, PATIENCE);
        assert_eq!(first["params"]["options"], file_options(3), "{first}");
        let first_id = first["params"]["toolCall"]["toolCallId"]
            .as_str()
            .expect("a non-empty toolCallId")
            .to_owned();
        assert!(!first_id.is_empty());
        peer.send(
            4,
            "session/load",
            json!({"sessionId":"session","cwd":home.0,"mcpServers":[]}),
        );
        held_seen.recv_timeout(PATIENCE).unwrap();
        peer.answer(
            &first,
            json!({"outcome":{"outcome":"selected","optionId":"allow_session"}}),
        );
        refused_seen.recv_timeout(PATIENCE).unwrap();
        ordinary_round_trip(&mut peer, &[5], None);
        listed.send(()).unwrap();
        let (loaded, mut permissions) = response_with_permissions(&mut peer, 4);
        assert!(loaded.get("error").is_none(), "{loaded}");
        if resend {
            assert!(permissions.is_empty(), "{permissions:?}");
            ordinary_round_trip(&mut peer, &[6], None);
        } else {
            if permissions.is_empty() {
                permissions.push(approval_frame(&mut peer, PATIENCE));
            }
            assert_eq!(permissions.len(), 1, "{permissions:?}");
            let retry = &permissions[0];
            assert_eq!(retry["params"]["options"], file_options(2), "{retry}");
            assert_eq!(
                retry["params"]["toolCall"]["content"][0]["content"]["text"], error,
                "{retry}"
            );
            let retry_id = retry["params"]["toolCall"]["toolCallId"]
                .as_str()
                .expect("a non-empty toolCallId");
            assert!(!retry_id.is_empty());
            assert_ne!(retry_id, first_id, "{retry}");
            peer.answer(
                retry,
                json!({"outcome":{"outcome":"selected","optionId":"allow_once"}}),
            );
            settled_seen.recv_timeout(PATIENCE).unwrap();
            ordinary_round_trip(&mut peer, &[6], None);
        }
        done_seen.recv_timeout(PATIENCE).unwrap();
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn acp_stdio_a_settled_retry_is_withdrawn_without_an_answer() {
    let home = Home::new();
    let error = DecideError::InvalidGrant {
        reason: "Write grants cannot target Dim's product home directory".into(),
    }
    .to_string();
    let daemon_error = error.clone();
    let (retry_seen, retry_ready) = std::sync::mpsc::sync_channel(0);
    let (cancel_seen, cancel_ready) = std::sync::mpsc::sync_channel(0);
    let daemon = approval_daemon(&home, METHODS.to_vec(), move |wire| {
        ask_approval(
            wire,
            "settled-retry",
            json!({"name":"read","input":{"path":"settled.txt"}}),
            Some("local"),
            "Read settled.txt",
        );
        let first = wire.read("approval.respond");
        assert_eq!(
            first["params"],
            expected_approval("settled-retry", "allow", true)
        );
        reject_grant(wire, &first, -32602, "invalid_params", &daemon_error);
        retry_ready.recv_timeout(PATIENCE).unwrap();
        wire.notice(
            "approval.resolved",
            json!({"sessionId":"session","branchId":"main","requestId":"settled-retry"}),
        );
        cancel_ready.recv_timeout(PATIENCE).unwrap();
        let list = wire.read("session.list");
        wire.reply(&list, json!([]));
    });
    let mut peer = approval_prompt(&home);
    peer.send(
        3,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"retry settled"}]}),
    );
    let first = approval_frame(&mut peer, PATIENCE);
    assert_eq!(first["params"]["options"], file_options(3), "{first}");
    let first_id = first["params"]["toolCall"]["toolCallId"]
        .as_str()
        .expect("a non-empty toolCallId")
        .to_owned();
    assert!(!first_id.is_empty());
    peer.answer(
        &first,
        json!({"outcome":{"outcome":"selected","optionId":"allow_session"}}),
    );
    let retry = approval_frame(&mut peer, Duration::from_secs(5));
    let retry_id = retry["params"]["toolCall"]["toolCallId"]
        .as_str()
        .expect("a non-empty toolCallId");
    assert!(!retry_id.is_empty());
    assert_ne!(retry_id, first_id, "{retry}");
    assert_eq!(retry["params"]["options"], file_options(2), "{retry}");
    assert_eq!(
        retry["params"]["toolCall"]["content"][0]["content"]["text"], error,
        "{retry}"
    );
    let retry_request = retry["id"].clone();
    retry_seen.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Some(frame) = peer.frame_before(deadline) else {
            panic!("the retry was not withdrawn");
        };
        match frame["method"].as_str() {
            Some("$/cancel_request") => {
                assert_eq!(&frame["params"]["requestId"], &retry_request, "{frame}");
                peer.answer(
                    &retry,
                    json!({"outcome":{"outcome":"selected","optionId":"allow_once"}}),
                );
                cancel_seen.send(()).unwrap();
                break;
            }
            Some("session/update") => peer.updates.push(frame),
            other => panic!("unexpected {other:?}: {frame}"),
        }
    }
    if ordinary_round_trip(&mut peer, &[4], Some(3)).is_none() {
        finish_prompt(&mut peer, 3);
    }
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_a_native_reconnect_without_origin_changes_the_card() {
    let error = DecideError::InvalidGrant {
        reason: "Write grants cannot target Dim's product home directory".into(),
    }
    .to_string();
    for (refused, origin, options, choice) in [
        (false, true, 3, "allow_once"),
        (false, false, 2, "reject_once"),
        (true, true, 2, "allow_session"),
    ] {
        let home = Home::new();
        let endpoint = home.0.join("rust/daemon.sock");
        let listener = UnixListener::bind(&endpoint).unwrap();
        fs::set_permissions(&endpoint, fs::Permissions::from_mode(0o600)).unwrap();
        let (card, card_seen) = std::sync::mpsc::sync_channel::<()>(0);
        let (done, done_seen) = std::sync::mpsc::sync_channel::<()>(0);
        let daemon_error = error.clone();
        let daemon = thread::spawn(move || {
            let mut wire = accept_native(&listener);
            wire.hello(METHODS);
            wire.created();
            let attach = wire.read("session.attach");
            wire.reply(&attach, json!({"origin":"acp"}));
            wire.notice(
                "approval.request",
                approval_params(
                    "reconnect",
                    json!({"name":"read","input":{"path":"reconnect.txt"}}),
                    Some("local"),
                    "Read reconnect.txt",
                ),
            );
            let history = wire.read("session.history");
            wire.reply(
                &history,
                json!({"events":[],"through":8,"nextAfter":8,"done":true}),
            );
            let first = wire.read("approval.respond");
            assert_eq!(
                first["params"],
                expected_approval("reconnect", "allow", true)
            );
            if refused {
                reject_grant(&mut wire, &first, -32602, "invalid_params", &daemon_error);
                card_seen.recv_timeout(PATIENCE).unwrap();
            }
            drop(wire);

            let mut wire = accept_native(&listener);
            recovery_hello(&mut wire, "server");
            let attach = wire.read("session.attach");
            wire.reply(
                &attach,
                if origin {
                    json!({"origin":"acp"})
                } else {
                    json!({})
                },
            );
            wire.notice(
                "approval.request",
                approval_params(
                    "reconnect",
                    json!({"name":"read","input":{"path":"reconnect.txt"}}),
                    Some("local"),
                    "Read reconnect.txt",
                ),
            );
            let history = wire.read("session.history");
            wire.reply(
                &history,
                json!({"events":[],"through":8,"nextAfter":8,"done":true}),
            );
            if refused {
                let list = wire.read("session.list");
                wire.reply(&list, json!([]));
            } else {
                let second = wire.read("approval.respond");
                let expected = if options == 3 {
                    expected_approval("reconnect", "allow", false)
                } else {
                    expected_approval("reconnect", "deny", false)
                };
                assert_eq!(second["params"], expected);
                settle_approval(
                    &mut wire,
                    &second,
                    if options == 3 { "allow" } else { "deny" },
                );
            }
            done.send(()).unwrap();
            detached_eof(&mut wire);
        });
        let mut peer = approval_prompt(&home);
        let first = approval_frame(&mut peer, PATIENCE);
        assert_eq!(first["params"]["options"], file_options(3), "{first}");
        let first_id = first["params"]["toolCall"]["toolCallId"]
            .as_str()
            .expect("a non-empty toolCallId")
            .to_owned();
        assert!(!first_id.is_empty());
        peer.answer(
            &first,
            json!({"outcome":{"outcome":"selected","optionId":"allow_session"}}),
        );
        let previous = if refused {
            let retry = approval_frame(&mut peer, PATIENCE);
            assert_eq!(retry["params"]["options"], file_options(2), "{retry}");
            assert_eq!(
                retry["params"]["toolCall"]["content"][0]["content"]["text"], error,
                "{retry}"
            );
            let retry_id = retry["params"]["toolCall"]["toolCallId"]
                .as_str()
                .expect("a non-empty toolCallId")
                .to_owned();
            assert!(!retry_id.is_empty());
            assert_ne!(retry_id, first_id, "{retry}");
            card.send(()).unwrap();
            retry_id
        } else {
            first_id.clone()
        };
        let second = approval_frame(&mut peer, PATIENCE);
        assert_eq!(
            second["params"]["options"],
            file_options(options),
            "{second}"
        );
        if refused {
            assert_eq!(
                second["params"]["toolCall"]["content"][0]["content"]["text"], error,
                "{second}"
            );
        }
        let second_id = second["params"]["toolCall"]["toolCallId"]
            .as_str()
            .expect("a non-empty toolCallId")
            .to_owned();
        assert!(!second_id.is_empty());
        assert_ne!(second_id, previous, "{second}");
        if refused {
            assert_ne!(second_id, first_id, "{second}");
        }
        peer.answer(
            &second,
            json!({"outcome":{"outcome":"selected","optionId":choice}}),
        );
        if refused {
            ordinary_round_trip(&mut peer, &[5], None);
        }
        done_seen.recv_timeout(PATIENCE).unwrap();
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn acp_stdio_names_its_own_temporary_mcp_approval() {
    let home = Home::new();
    let _daemon = OwnedDaemon(home.0.join("rust/daemon.sock"));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let mcp = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let mcp_address = mcp.local_addr().unwrap();
    let model = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let model_address = model.local_addr().unwrap();
    let (listed, listed_rx) = mpsc::channel();
    runtime.spawn(serve_mcp(mcp, listed));
    runtime.spawn(serve_model(model, None));
    let document =
        json!({"mcpServers":{"docs":{"type":"http","url":format!("http://{mcp_address}/docs")}}})
            .to_string();
    fs::write(home.0.join("rust/mcp.json"), &document).unwrap();
    let config = home.0.join("model.json");
    fs::write(&config, json!({"defaultModel":{"providerId":"local","modelId":"fixture-model"},"providers":[{"id":"local","kind":"openai-compatible","baseUrl":format!("http://{model_address}/v1"),"models":[{"id":"fixture-model","contextWindow":128000,"maxOutputTokens":4096,"config":{"maxTokens":256}}]}]}).to_string()).unwrap();
    let mut command = home.command();
    command
        .args(["acp", "--model-config", config.to_str().unwrap()])
        .env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1")
        .env_remove("RUST_LOG");
    let mut peer = Peer::spawn(&mut command);
    peer.initialize();
    peer.send(2,"session/new",json!({"cwd":home.0,"mcpServers":[{"name":"ops","type":"http","url":format!("http://{mcp_address}/ops"),"headers":[]}]}));
    let created = peer.response(2);
    assert!(created.get("error").is_none(), "{created}");
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let mut listed = Vec::new();
    while !(listed.iter().any(|path| path == "/ops") && listed.iter().any(|path| path == "/docs")) {
        listed.push(listed_rx.recv_timeout(PATIENCE).unwrap());
    }
    peer.send(
        3,
        "session/set_mode",
        json!({"sessionId":id,"modeId":"workspace-write"}),
    );
    let mode = peer.response(3);
    assert!(mode.get("error").is_none(), "{mode}");
    peer.send(
        4,
        "session/prompt",
        json!({"sessionId":id,"prompt":[{"type":"text","text":"Warm up"}]}),
    );
    assert_eq!(peer.response(4)["result"]["stopReason"], "end_turn");
    peer.send(
        5,
        "session/prompt",
        json!({"sessionId":id,"prompt":[{"type":"text","text":"Run the tools"}]}),
    );
    let mut approvals = Vec::new();
    loop {
        let frame = peer.frame();
        match frame["method"].as_str() {
            Some("session/request_permission") => {
                approvals.push(frame.clone());
                peer.answer(
                    &frame,
                    json!({"outcome":{"outcome":"selected","optionId":"reject_once"}}),
                );
            }
            Some("session/update") => peer.updates.push(frame),
            Some("$/cancel_request") => {}
            _ => {
                assert_eq!(frame["id"], 5, "{frame}");
                assert_eq!(frame["result"]["stopReason"], "end_turn", "{frame}");
                break;
            }
        }
    }
    assert_eq!(approvals.len(), 3, "{approvals:?}");
    let tool = |frame: &Value| frame["params"]["toolCall"]["_meta"]["dim"]["tool"].clone();
    let temporary = approvals
        .iter()
        .find(|frame| tool(frame)["mcp"]["source"] == "temporary")
        .expect("the temporary MCP tool asks");
    assert_eq!(
        tool(temporary)["mcp"],
        json!({"source":"temporary","server":"ops","tool":"disk_usage","owner":"self"}),
        "{temporary}"
    );
    let user = approvals
        .iter()
        .find(|frame| tool(frame)["mcp"]["source"] == "user")
        .expect("the configured MCP tool asks");
    assert_eq!(
        tool(user)["mcp"],
        json!({"source":"user","server":"docs","tool":"lookup/item"}),
        "{user}"
    );
    assert!(
        tool(user)["mcp"].get("owner").is_none(),
        "a configured entry carries no owner: {user}"
    );
    peer.close();
}

#[test]
fn acp_stdio_titles_keep_the_real_mcp_server_and_tool_names() {
    let home = Home::new();
    let _daemon = OwnedDaemon(home.0.join("rust/daemon.sock"));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let mcp = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let mcp_address = mcp.local_addr().unwrap();
    let model = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let model_address = model.local_addr().unwrap();
    let (listed, listed_rx) = mpsc::channel();
    runtime.spawn(serve_mcp(mcp, listed));
    runtime.spawn(serve_model(model, None));
    let document =
        json!({"mcpServers":{"docs":{"type":"http","url":format!("http://{mcp_address}/docs")}}})
            .to_string();
    fs::write(home.0.join("rust/mcp.json"), &document).unwrap();
    let config = home.0.join("model.json");
    fs::write(&config, json!({"defaultModel":{"providerId":"local","modelId":"fixture-model"},"providers":[{"id":"local","kind":"openai-compatible","baseUrl":format!("http://{model_address}/v1"),"models":[{"id":"fixture-model","contextWindow":128000,"maxOutputTokens":4096,"config":{"maxTokens":256}}]}]}).to_string()).unwrap();
    let mut command = home.command();
    command
        .args(["acp", "--model-config", config.to_str().unwrap()])
        .env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1")
        .env_remove("RUST_LOG");
    let mut peer = Peer::spawn(&mut command);
    peer.initialize();
    peer.send(2,"session/new",json!({"cwd":home.0,"mcpServers":[{"name":"ops","type":"http","url":format!("http://{mcp_address}/ops"),"headers":[]}]}));
    let created = peer.response(2);
    assert!(created.get("error").is_none(), "{created}");
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let mut listed = Vec::new();
    while !(listed.iter().any(|path| path == "/ops") && listed.iter().any(|path| path == "/docs")) {
        listed.push(listed_rx.recv_timeout(PATIENCE).unwrap());
    }
    peer.send(
        3,
        "session/set_mode",
        json!({"sessionId":id,"modeId":"workspace-write"}),
    );
    let mode = peer.response(3);
    assert!(mode.get("error").is_none(), "{mode}");
    peer.send(
        4,
        "session/prompt",
        json!({"sessionId":id,"prompt":[{"type":"text","text":"Warm up"}]}),
    );
    assert_eq!(peer.response(4)["result"]["stopReason"], "end_turn");
    peer.send(
        5,
        "session/prompt",
        json!({"sessionId":id,"prompt":[{"type":"text","text":"Run the tools"}]}),
    );
    let mut approvals = Vec::new();
    loop {
        let frame = peer.frame();
        match frame["method"].as_str() {
            Some("session/request_permission") => {
                approvals.push(frame.clone());
                peer.answer(
                    &frame,
                    json!({"outcome":{"outcome":"selected","optionId":"reject_once"}}),
                );
            }
            Some("session/update") => peer.updates.push(frame),
            Some("$/cancel_request") => {}
            _ => {
                assert_eq!(frame["id"], 5, "{frame}");
                assert_eq!(frame["result"]["stopReason"], "end_turn", "{frame}");
                break;
            }
        }
    }
    assert_eq!(approvals.len(), 3, "{approvals:?}");
    let tool = |frame: &Value| frame["params"]["toolCall"]["_meta"]["dim"]["tool"].clone();
    let temporary = approvals
        .iter()
        .find(|frame| tool(frame)["mcp"]["source"] == "temporary")
        .expect("the temporary MCP tool asks");
    assert_eq!(
        temporary["params"]["toolCall"]["title"], "ops/disk_usage",
        "{temporary}"
    );
    let user = approvals
        .iter()
        .find(|frame| tool(frame)["mcp"]["source"] == "user")
        .expect("the configured MCP tool asks");
    assert_eq!(
        user["params"]["toolCall"]["title"], "docs/lookup/item",
        "{user}"
    );
    let announced = |title: &str| {
        peer.updates
            .iter()
            .any(|frame| frame["params"]["update"]["title"] == title)
    };
    assert!(
        announced("ops/disk_usage"),
        "the transcript names the temporary MCP tool: {:?}",
        peer.updates
    );
    assert!(
        announced("docs/lookup/item"),
        "the transcript keeps the slash in the configured MCP tool name: {:?}",
        peer.updates
    );
    peer.close();
}

#[test]
fn real_acp_long_parent_pages_a_late_append_once() {
    use dim_agent_capabilities::defaults;
    use dim_agent_runtime::{AgentBuilder, AgentConfig, SessionLines};
    use dim_agent_types::{InputMode, ROOT_BRANCH_ID};
    use dim_app_server::{ServerConfig, serve};

    let home = Home::new();
    let project = home.0.join("work");
    fs::create_dir(&project).unwrap();
    let project = fs::canonicalize(&project).unwrap();
    let socket = home.0.join("rust/daemon.sock");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let (server, session_id) = runtime.block_on(async {
        let mut builder = AgentBuilder::new(AgentConfig::default());
        defaults::mock_hosts(&mut builder);
        defaults::install(&mut builder);
        let server = serve(
            builder,
            ServerConfig {
                unix_path: Some(socket.clone()),
                database_path: Some(home.0.join("rust/dimcode.sqlite")),
                daemon_profile: dim_app_server::protocol::DaemonProfile::Product,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut client = dim_client::Client::connect(&dim_client::ConnectionConfig {
            endpoint: socket.clone(),
            server: dim_client::Server {
                program: std::env::current_exe().unwrap(),
                embedded: false,
            },
            profile: None,
            client_kind: "cli",
            client_name: "dim-acp-long-parent-test",
            protocol_version: 3,
        })
        .await
        .unwrap();
        let created: Value = client
            .typed("session.create", json!({"cwd": project}))
            .await
            .unwrap();
        let session_id = created["sessionId"].as_str().unwrap().to_owned();
        let session = server.agent().unwrap().get_session(&session_id).unwrap();
        let large = "x".repeat(2 * 1024 * 1024);
        for index in 1..=3 {
            session
                .submit(format!("{index} {large}"), InputMode::Queue, ROOT_BRANCH_ID)
                .await
                .unwrap();
            session.idle(ROOT_BRANCH_ID).await.unwrap();
        }
        let appended: Value = client
            .typed(
                "session.submit",
                json!({"sessionId":session_id,"branchId":ROOT_BRANCH_ID,"mode":"append","text":"late append"}),
            )
            .await
            .unwrap();
        assert!(
            appended["event"]["sequence"].as_u64().is_some(),
            "{appended}"
        );
        let dummy: Value = client
            .typed(
                "session.submit",
                json!({"sessionId":session_id,"branchId":ROOT_BRANCH_ID,"mode":"queue","text":"dummy question"}),
            )
            .await
            .unwrap();
        let dummy = dummy["event"]["sequence"].as_u64().unwrap();
        session.idle(ROOT_BRANCH_ID).await.unwrap();
        let replaced: Value = client
            .typed(
                "session.branch_replace",
                json!({
                    "sessionId": session_id,
                    "parentBranchId": ROOT_BRANCH_ID,
                    "at": dummy,
                    "submissionId": uuid::Uuid::new_v4().to_string(),
                    "text": "edited question",
                }),
            )
            .await
            .unwrap();
        let child = replaced["branch"]["branchId"].as_str().unwrap().to_owned();
        assert_eq!(replaced["defaultBranchId"], json!(child), "{replaced}");
        let attached: Value = client
            .typed("session.attach", json!({"sessionId":session_id}))
            .await
            .unwrap();
        assert_eq!(
            attached["defaultBranch"]["branchId"],
            json!(child),
            "{attached}"
        );
        session.idle(&child).await.unwrap();
        for index in 1..=10 {
            session
                .submit(format!("follow up {index}"), InputMode::Queue, &child)
                .await
                .unwrap();
            session.idle(&child).await.unwrap();
        }
        (server, session_id)
    });

    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(
        2,
        "session/load",
        json!({"sessionId":session_id,"cwd":project,"mcpServers":[]}),
    );
    let loaded = peer.response(2);
    assert!(loaded["error"].is_null(), "{loaded}");
    assert!(
        loaded["result"]["_meta"]["dim/history"].is_object(),
        "the load carries a history cursor: {loaded}"
    );
    let meta = &loaded["result"]["_meta"]["dim/history"];
    let through = meta["through"].as_u64().unwrap();
    let mut before = meta["before"].as_u64();
    let mut appended = replayed_text(&peer.updates)
        .iter()
        .filter(|(kind, text)| kind == "user" && text == "late append")
        .count();
    let mut id = 3;
    while let Some(cursor) = before {
        peer.updates.clear();
        peer.send(
            id,
            "_lody/session/history/read",
            json!({"sessionId":session_id,"version":2,"before":cursor,"through":through}),
        );
        let page = peer.response(id);
        assert!(page["error"].is_null(), "{page}");
        appended += replayed_text(&peer.updates)
            .iter()
            .filter(|(kind, text)| kind == "user" && text == "late append")
            .count();
        before = page["result"]["before"].as_u64();
        if before.is_none() {
            assert_eq!(page["result"]["complete"], json!(true), "{page}");
        }
        id += 1;
    }
    assert_eq!(appended, 1, "the inherited append is delivered once");
    peer.close();
    drop(server);
}

#[test]
fn real_acp_pages_two_large_opening_appends_to_a_reading_peer() {
    use dim_agent_capabilities::defaults;
    use dim_agent_runtime::{AgentBuilder, AgentConfig, SessionLines};
    use dim_agent_types::{InputMode, ROOT_BRANCH_ID};
    use dim_app_server::{ServerConfig, serve};

    let home = Home::new();
    let project = home.0.join("work");
    fs::create_dir(&project).unwrap();
    let project = fs::canonicalize(&project).unwrap();
    let socket = home.0.join("rust/daemon.sock");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let (server, session_id) = runtime.block_on(async {
        let mut builder = AgentBuilder::new(AgentConfig::default());
        defaults::mock_hosts(&mut builder);
        defaults::install(&mut builder);
        let server = serve(
            builder,
            ServerConfig {
                unix_path: Some(socket.clone()),
                database_path: Some(home.0.join("rust/dimcode.sqlite")),
                daemon_profile: dim_app_server::protocol::DaemonProfile::Product,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut client = dim_client::Client::connect(&dim_client::ConnectionConfig {
            endpoint: socket.clone(),
            server: dim_client::Server {
                program: std::env::current_exe().unwrap(),
                embedded: false,
            },
            profile: None,
            client_kind: "cli",
            client_name: "dim-acp-large-append-test",
            protocol_version: 3,
        })
        .await
        .unwrap();
        let created: Value = client
            .typed("session.create", json!({"cwd": project}))
            .await
            .unwrap();
        let session_id = created["sessionId"].as_str().unwrap().to_owned();
        let session = server.agent().unwrap().get_session(&session_id).unwrap();
        for letter in ["a", "b"] {
            session
                .submit(letter.repeat(8 * 1024 * 1024), InputMode::Append, ROOT_BRANCH_ID)
                .await
                .unwrap();
        }
        let dummy: Value = client
            .typed(
                "session.submit",
                json!({"sessionId":session_id,"branchId":ROOT_BRANCH_ID,"mode":"queue","text":"dummy question"}),
            )
            .await
            .unwrap();
        let dummy = dummy["event"]["sequence"].as_u64().unwrap();
        session.idle(ROOT_BRANCH_ID).await.unwrap();
        let replaced: Value = client
            .typed(
                "session.branch_replace",
                json!({
                    "sessionId": session_id,
                    "parentBranchId": ROOT_BRANCH_ID,
                    "at": dummy,
                    "submissionId": uuid::Uuid::new_v4().to_string(),
                    "text": "edited question",
                }),
            )
            .await
            .unwrap();
        let child = replaced["branch"]["branchId"].as_str().unwrap().to_owned();
        assert_eq!(replaced["defaultBranchId"], json!(child), "{replaced}");
        session.idle(&child).await.unwrap();
        for index in 1..=10 {
            session
                .submit(format!("follow up {index}"), InputMode::Queue, &child)
                .await
                .unwrap();
            session.idle(&child).await.unwrap();
        }
        (server, session_id)
    });

    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(
        2,
        "session/load",
        json!({"sessionId":session_id,"cwd":project,"mcpServers":[]}),
    );
    let loaded = peer.response(2);
    assert!(loaded["error"].is_null(), "{loaded}");
    let mut meta = loaded["result"]["_meta"]["dim/history"].clone();
    let mut seen = Vec::new();
    let mut id = 3;
    loop {
        let mut older: Vec<_> = peer
            .updates
            .iter()
            .map(|frame| &frame["params"]["update"])
            .filter(|update| update["sessionUpdate"] == "user_message_chunk")
            .filter_map(|update| update["content"]["text"].as_str())
            .filter(|text| text.len() == 8 * 1024 * 1024)
            .map(|text| text.as_bytes()[0])
            .collect();
        if id == 3 {
            assert!(
                older.is_empty(),
                "the child window starts after the appends: {meta}"
            );
            assert!(meta["before"].is_u64(), "{meta}");
        }
        older.extend(seen);
        seen = older;
        let Some(cursor) = meta["before"].as_u64() else {
            assert!(meta.is_null() || meta["complete"] == true);
            break;
        };
        peer.updates.clear();
        peer.send(
            id,
            "_lody/session/history/read",
            json!({"sessionId":session_id,"version":2,"before":cursor,"through":meta["through"]}),
        );
        let page = peer.response(id);
        assert!(page["error"].is_null(), "{page}");
        meta = page["result"].clone();
        assert!(meta["before"].as_u64().is_none_or(|next| next < cursor));
        id += 1;
    }
    assert_eq!(seen, [b'a', b'b']);
    peer.close();
    drop(server);
}

fn fixture_model_error(
    stream: &mut std::net::TcpStream,
    status: &str,
    retry_after: Option<&str>,
    body: &Value,
) {
    let body = body.to_string();
    let retry = retry_after
        .map(|value| format!("Retry-After: {value}\r\n"))
        .unwrap_or_default();
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{retry}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    stream.flush().unwrap();
}

fn fixture_model_text(stream: &mut std::net::TcpStream, text: &str) {
    let chunk = |delta: Value, finish: Value| {
        json!({"id":"fixture","object":"chat.completion.chunk","model":"fixture-model","choices":[{"index":0,"delta":delta,"finish_reason":finish}]}).to_string()
    };
    let data = format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        chunk(json!({"role":"assistant","content":text}), Value::Null),
        chunk(json!({}), json!("stop"))
    );
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",
        data.len()
    )
    .unwrap();
    stream.flush().unwrap();
}

fn serve_failure_model(
    listener: std::net::TcpListener,
    case: &'static str,
    retrying: std::sync::mpsc::SyncSender<()>,
    stopping: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> usize {
    let mut seen = 0usize;
    while !stopping.load(std::sync::atomic::Ordering::SeqCst) {
        let Some(stream) = accepted(&listener, Instant::now() + Duration::from_millis(50)) else {
            continue;
        };
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        let mut stream = BufReader::new(stream);
        let mut line = String::new();
        stream.read_line(&mut line).unwrap();
        assert!(line.starts_with("POST /v1/chat/completions "), "{line}");
        let mut length = 0;
        loop {
            line.clear();
            stream.read_line(&mut line).unwrap();
            if line == "\r\n" {
                break;
            }
            let (name, value) = line.split_once(':').unwrap();
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap();
            }
        }
        let mut bytes = vec![0; length];
        stream.read_exact(&mut bytes).unwrap();
        let request: Value = serde_json::from_slice(&bytes).unwrap();
        if title_request_input(&request).is_some() {
            fixture_model_text(stream.get_mut(), "Fixture title");
            continue;
        }
        let rate_limit =
            json!({"error":{"message":"fixture rate limit","code":"rate_limit_exceeded"}});
        match (case, seen) {
            ("rate_limit", _) => fixture_model_error(
                stream.get_mut(),
                "429 Too Many Requests",
                Some("0"),
                &rate_limit,
            ),
            ("quota", _) => fixture_model_error(
                stream.get_mut(),
                "402 Payment Required",
                None,
                &json!({"error":{"message":"fixture quota","code":"insufficient_quota"}}),
            ),
            ("auth", _) => fixture_model_error(
                stream.get_mut(),
                "401 Unauthorized",
                None,
                &json!({"error":{"message":"fixture key","code":"invalid_api_key"}}),
            ),
            ("server", _) => fixture_model_error(
                stream.get_mut(),
                "500 Internal Server Error",
                Some("0"),
                &json!({"error":{"message":"fixture server"}}),
            ),
            ("retry_other", 0) | ("retry_succeeds", 0) => fixture_model_error(
                stream.get_mut(),
                "429 Too Many Requests",
                Some("0"),
                &rate_limit,
            ),
            ("retry_other", _) => fixture_model_error(
                stream.get_mut(),
                "401 Unauthorized",
                None,
                &json!({"error":{"message":"fixture key","code":"invalid_api_key"}}),
            ),
            ("retry_succeeds", _) => fixture_model_text(stream.get_mut(), "fixture answer"),
            ("cancel", 0) => fixture_model_error(
                stream.get_mut(),
                "429 Too Many Requests",
                Some("0"),
                &rate_limit,
            ),
            ("cancel", _) => {
                retrying.send(()).unwrap();
                let mut byte = [0u8; 1];
                let _ = stream.read(&mut byte);
            }
            _ => panic!("unexpected model case"),
        }
        seen += 1;
    }
    seen
}

#[test]
fn acp_stdio_marks_rate_limits_and_leaves_other_model_failures_unchanged() {
    for (case, attempts) in [
        ("rate_limit", 8),
        ("quota", 1),
        ("auth", 1),
        ("server", 8),
        ("retry_succeeds", 2),
        ("retry_other", 2),
        ("cancel", 2),
    ] {
        let home = Home::new();
        let _daemon = OwnedDaemon(home.0.join("rust/daemon.sock"));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopping = stop.clone();
        let (retrying, seen_retrying) = std::sync::mpsc::sync_channel(0);
        let model = thread::spawn(move || serve_failure_model(listener, case, retrying, stopping));
        let config = home.0.join("model.json");
        fs::write(&config, json!({"defaultModel":{"providerId":"local","modelId":"fixture-model"},"providers":[{"id":"local","kind":"openai-compatible","baseUrl":format!("http://{address}/v1"),"models":[{"id":"fixture-model","contextWindow":128000,"maxOutputTokens":4096,"config":{"maxTokens":256}}]}]}).to_string()).unwrap();
        let mut command = home.command();
        command
            .args(["--model-config", config.to_str().unwrap(), "acp"])
            .env("NO_PROXY", "127.0.0.1")
            .env("no_proxy", "127.0.0.1")
            .env_remove("RUST_LOG");
        let mut peer = Peer::spawn(&mut command);
        peer.initialize();
        peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
        let created = peer.response(2);
        assert!(created.get("error").is_none(), "{created}");
        let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
        peer.send(
            3,
            "session/prompt",
            json!({"sessionId":id,"prompt":[{"type":"text","text":"Rate limit fixture"}]}),
        );
        if case == "cancel" {
            seen_retrying.recv_timeout(PATIENCE).unwrap();
            writeln!(
                peer.input,
                "{}",
                json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":id}})
            )
            .unwrap();
            peer.input.flush().unwrap();
        }
        let reply = peer.response(3);
        match case {
            "rate_limit" => {
                assert_eq!(reply["error"]["code"], -32001, "{reply}");
                assert!(
                    reply["error"]["message"]
                        .as_str()
                        .is_some_and(|message| message.contains("fixture rate limit")),
                    "{reply}"
                );
                assert_eq!(
                    reply["error"]["data"],
                    json!({"code":"turn_failed","errorKind":"rate_limit"}),
                    "{reply}"
                );
            }
            "quota" => {
                assert_eq!(reply["error"]["code"], -32001, "{reply}");
                assert!(
                    reply["error"]["message"]
                        .as_str()
                        .is_some_and(|message| message.contains("fixture quota")),
                    "{reply}"
                );
                assert_eq!(
                    reply["error"]["data"],
                    json!({"code":"turn_failed"}),
                    "{reply}"
                );
            }
            "auth" => {
                assert_eq!(reply["error"]["code"], -32001, "{reply}");
                assert!(
                    reply["error"]["message"]
                        .as_str()
                        .is_some_and(|message| message.contains("fixture key")),
                    "{reply}"
                );
                assert_eq!(
                    reply["error"]["data"],
                    json!({"code":"turn_failed"}),
                    "{reply}"
                );
            }
            "server" => {
                assert_eq!(reply["error"]["code"], -32001, "{reply}");
                assert!(
                    reply["error"]["message"]
                        .as_str()
                        .is_some_and(|message| message.contains("fixture server")),
                    "{reply}"
                );
                assert_eq!(
                    reply["error"]["data"],
                    json!({"code":"turn_failed"}),
                    "{reply}"
                );
            }
            "retry_succeeds" => {
                assert_eq!(reply["result"]["stopReason"], "end_turn", "{reply}");
                assert!(reply.get("error").is_none(), "{reply}");
            }
            "retry_other" => {
                assert_eq!(reply["error"]["code"], -32001, "{reply}");
                assert!(
                    reply["error"]["message"]
                        .as_str()
                        .is_some_and(|message| message.contains("fixture key")),
                    "{reply}"
                );
                assert_eq!(
                    reply["error"]["data"],
                    json!({"code":"turn_failed"}),
                    "{reply}"
                );
            }
            "cancel" => {
                assert_eq!(reply["result"]["stopReason"], "cancelled", "{reply}");
                assert!(reply.get("error").is_none(), "{reply}");
            }
            _ => unreachable!(),
        }
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(model.join().unwrap(), attempts, "{case}");
        peer.close();
    }
}

fn account_provider(id: &str) -> Value {
    json!({"providerId":id,"displayName":id,"loginMethods":[]})
}

fn account_signed_in(signed_in: bool) -> Value {
    if signed_in {
        json!({"account":{}})
    } else {
        json!({"account":null})
    }
}

fn account_turn(wire: &mut Wire, sequence: u64) {
    account_turn_on(wire, "session", sequence);
}

fn account_turn_on(wire: &mut Wire, session: &str, sequence: u64) {
    let submit = wire.read("session.submit");
    assert_eq!(submit["params"]["sessionId"], session);
    let input = event(
        sequence,
        &format!("input-{sequence}"),
        "input",
        "message",
        json!({"submission_id":submit["params"]["submissionId"],"user":submit["params"]["user"],"mode":"queue"}),
    );
    wire.reply(&submit, json!({"event":input}));
    let turn = format!("turn-{session}-{sequence}");
    for fact in [
        input,
        event(
            sequence + 1,
            &format!("start-{sequence}"),
            "turn",
            "start",
            json!({"turn_id":turn}),
        ),
        event(
            sequence + 2,
            &format!("consumed-{sequence}"),
            "input",
            "consumed",
            json!({"input_id":format!("input-{sequence}")}),
        ),
        event(
            sequence + 3,
            &format!("end-{sequence}"),
            "turn",
            "end",
            json!({"turn_id":turn,"status":"completed","reason":"end_turn"}),
        ),
    ] {
        wire.notice(
            "session.event",
            json!({"sessionId":session,"branchId":"main","event":fact}),
        );
    }
}

fn created_session(wire: &mut Wire, id: &str, provider: &str, model: &str) {
    let create = wire.read("session.create");
    wire.reply(
        &create,
        json!({"sessionId":id,"sequence":8,"model":{"providerId":provider,"modelId":model}}),
    );
}

fn attached_session(wire: &mut Wire, id: &str, provider: &str, model: &str) {
    let attach = wire.read("session.attach");
    assert_eq!(attach["params"]["sessionId"], id);
    wire.reply(
        &attach,
        json!({"sequence":8,"model":{"providerId":provider,"modelId":model}}),
    );
    let history = wire.read("session.history");
    assert_eq!(history["params"]["sessionId"], id);
    wire.reply(
        &history,
        json!({"events":[],"through":8,"nextAfter":8,"done":true}),
    );
}

fn session_methods(wire: &mut Wire, names: &[&str]) {
    let methods = wire.read("session.methods");
    wire.reply(
        &methods,
        json!({"methods":names.iter().map(|name| json!({"name":name,"mutating":true})).collect::<Vec<_>>()}),
    );
}

fn model_catalog(wire: &mut Wire, models: Value) {
    let catalog = wire.read("provider.models.query");
    wire.reply(&catalog, json!({"models":models,"next":null}));
}

fn rate_limits_read(wire: &mut Wire, provider: &str, windows: Value) {
    let providers = wire.read("account.providers");
    rate_limits_reply(wire, &providers, provider, windows);
}

fn rate_limits_reply(wire: &mut Wire, providers: &Value, provider: &str, windows: Value) {
    wire.reply(providers, json!([account_provider(provider)]));
    let status = wire.read("account.status");
    assert_eq!(status["params"]["providerId"], provider);
    wire.reply(&status, account_signed_in(true));
    let usage = wire.read("account.usage");
    assert_eq!(usage["params"]["providerId"], provider);
    wire.reply(&usage, json!({"windows":windows}));
}

fn serve_until_eof(
    wire: &mut Wire,
    providers: Value,
    windows: Vec<Value>,
    through: u64,
    notice: Option<Value>,
) -> usize {
    let mut reads = 0;
    loop {
        let Some(line) = wire.trailing_request() else {
            return reads;
        };
        let frame: Value = serde_json::from_str(&line).unwrap();
        match frame["method"].as_str() {
            Some("account.providers") => {
                reads += 1;
                wire.reply(&frame, providers.clone());
            }
            Some("account.status") => {
                wire.reply(&frame, account_signed_in(true));
            }
            Some("account.usage") => {
                let windows = windows
                    .get(reads.saturating_sub(1))
                    .or_else(|| windows.last())
                    .cloned()
                    .unwrap_or_else(|| json!([]));
                wire.reply(&frame, json!({"windows":windows}));
            }
            Some("provider.models.query") => {
                wire.reply(&frame, json!({"models":model_rows(),"next":null}));
            }
            Some("session.methods") => {
                wire.reply(
                    &frame,
                    json!({"methods":[{"name":"session.model.update","mutating":true}]}),
                );
            }
            Some("session.exec.pending") => {
                wire.reply(
                    &frame,
                    json!({"branchId":"main","through":through,"tasks":[],"next":null}),
                );
            }
            Some("session.input.pending") => {
                wire.reply(
                    &frame,
                    json!({"branchId":"main","through":through,"inputs":[],"next":null}),
                );
            }
            Some("session.question.pending") => {
                wire.reply(
                    &frame,
                    json!({"branchId":"main","through":through,"batches":[],"next":null}),
                );
            }
            Some("session.turn.get") => {
                wire.reply(
                    &frame,
                    json!({"branchId":"main","through":through,"turn":null,"output":null}),
                );
            }
            Some("session.history") => {
                if let Some(event) = notice.clone() {
                    wire.notice(
                        "session.event",
                        json!({"sessionId":"session","branchId":"main","event":event}),
                    );
                }
                wire.reply(
                    &frame,
                    json!({"events":[],"through":through,"nextAfter":through,"done":true}),
                );
            }
            Some("session.detach") => {
                wire.reply(&frame, json!({}));
            }
            other => panic!("unexpected native method {other:?}: {frame}"),
        }
    }
}

fn rate_limits_providers(wire: &mut Wire, providers: Value) {
    let request = wire.read("account.providers");
    wire.reply(&request, providers);
}

fn rate_limits_initialize(declared: bool) -> Value {
    if declared {
        json!({"protocolVersion":1,"clientCapabilities":{"_meta":{"lody":{}}}})
    } else {
        json!({"protocolVersion":1,"clientCapabilities":{}})
    }
}

fn rate_limits_notification(frame: &Value) -> bool {
    frame["method"] == "_lody/rate_limits/update"
}

fn update_after(
    peer: &mut Peer,
    start: usize,
    label: &str,
    predicate: impl Fn(&Value) -> bool,
) -> Value {
    peer.wait_update_after(start, label, &predicate)
}

#[test]
fn acp_stdio_rate_limits_report_windows_without_a_session() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        let mut methods = METHODS.to_vec();
        methods.extend(["account.providers", "account.status", "account.usage"]);
        wire.hello(&methods);
        let discovery = json!([
            account_provider("alpha"),
            account_provider("beta"),
            account_provider("signed-out"),
            account_provider("gamma"),
        ]);
        rate_limits_providers(wire, discovery.clone());
        for (provider, signed_in) in [
            ("alpha", true),
            ("beta", true),
            ("signed-out", false),
            ("gamma", true),
        ] {
            let status = wire.read("account.status");
            assert_eq!(status["params"]["providerId"], provider);
            wire.reply(&status, account_signed_in(signed_in));
        }
        rate_limits_providers(wire, discovery);
        let status = wire.read("account.status");
        assert_eq!(status["params"]["providerId"], "alpha");
        wire.reply(&status, account_signed_in(true));
        let usage = wire.read("account.usage");
        wire.reply(
            &usage,
            json!({"windows":[
                {"durationHours":5,"tokenUsed":250,"tokenCap":1000,"expiresAt":"2026-11-16T02:00:00Z"},
                {"durationHours":5,"tokenUsed":10,"tokenCap":100},
                {"durationHours":2,"tokenUsed":1500,"tokenCap":1000,"expiresAt":"not-a-time"},
                {"durationHours":168,"tokenUsed":50,"tokenCap":100,"expiresAt":"1969-12-31T23:59:59Z"},
                {"durationHours":2,"tokenUsed":0,"tokenCap":0},
            ]}),
        );
        let status = wire.read("account.status");
        assert_eq!(status["params"]["providerId"], "beta");
        wire.reply(&status, account_signed_in(true));
        let usage = wire.read("account.usage");
        wire.reply(
            &usage,
            json!({"windows":[{"durationHours":2,"tokenUsed":0,"tokenCap":500}]}),
        );
        let status = wire.read("account.status");
        assert_eq!(status["params"]["providerId"], "signed-out");
        wire.reply(&status, account_signed_in(false));
        let status = wire.read("account.status");
        assert_eq!(status["params"]["providerId"], "gamma");
        wire.reply(&status, account_signed_in(true));
        let usage = wire.read("account.usage");
        wire.reply(
            &usage,
            json!({"windows":[{"durationHours":3,"tokenUsed":5,"tokenCap":0}]}),
        );
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.send(1, "initialize", rate_limits_initialize(false));
    let initialized = peer.response(1);
    assert_eq!(
        initialized["result"]["agentCapabilities"]["_meta"]["lody"]["rateLimits"],
        json!({"version":1,"query":true}),
        "{initialized}"
    );
    peer.send(2, "_lody/rate_limits/get", json!({}));
    let reply = peer.response(2);
    assert_eq!(
        reply["result"],
        json!({"rateLimits":[
            {"limitId":"alpha","scope":{"providerId":"alpha"},"windows":[
                {"usedPercent":25.0,"windowDurationSeconds":18000,"resetsAtEpochSeconds":1794794400u64},
                {"usedPercent":10.0,"windowDurationSeconds":18000,"resetsAtEpochSeconds":null},
                {"usedPercent":100.0,"windowDurationSeconds":7200,"resetsAtEpochSeconds":null},
                {"usedPercent":50.0,"windowDurationSeconds":604800,"resetsAtEpochSeconds":null},
            ]},
            {"limitId":"beta","scope":{"providerId":"beta"},"windows":[
                {"usedPercent":0.0,"windowDurationSeconds":7200,"resetsAtEpochSeconds":null},
            ]},
        ]}),
        "{reply}"
    );
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_rate_limits_report_failed_reads_as_errors_and_keep_the_connection() {
    for failed in ["status", "usage"] {
        let home = Home::new();
        let daemon = home.daemon(move |wire| {
            let mut methods = METHODS.to_vec();
            methods.extend(["account.providers", "account.status", "account.usage"]);
            wire.hello(&methods);
            let providers = json!([account_provider("alpha"), account_provider("beta")]);
            rate_limits_providers(wire, providers.clone());
            for provider in ["alpha", "beta"] {
                let status = wire.read("account.status");
                assert_eq!(status["params"]["providerId"], provider);
                wire.reply(&status, account_signed_in(true));
            }
            rate_limits_providers(wire, providers.clone());
            let status = wire.read("account.status");
            assert_eq!(status["params"]["providerId"], "alpha");
            wire.reply(&status, account_signed_in(true));
            let usage = wire.read("account.usage");
            assert_eq!(usage["params"]["providerId"], "alpha");
            wire.reply(
                &usage,
                json!({"windows":[{"durationHours":4,"tokenUsed":1,"tokenCap":4}]}),
            );
            let status = wire.read("account.status");
            assert_eq!(status["params"]["providerId"], "beta");
            if failed == "status" {
                wire.send(json!({"jsonrpc":"2.0","id":status["id"],"error":{"code":-32000,"message":"fixture failure","data":{"appError":"fixture_failure"}}}));
            } else {
                wire.reply(&status, account_signed_in(true));
                let usage = wire.read("account.usage");
                assert_eq!(usage["params"]["providerId"], "beta");
                wire.send(json!({"jsonrpc":"2.0","id":usage["id"],"error":{"code":-32000,"message":"fixture failure","data":{"appError":"fixture_failure"}}}));
            }
            rate_limits_providers(wire, providers.clone());
            for (provider, used) in [("alpha", 1), ("beta", 2)] {
                let status = wire.read("account.status");
                assert_eq!(status["params"]["providerId"], provider);
                wire.reply(&status, account_signed_in(true));
                let usage = wire.read("account.usage");
                assert_eq!(usage["params"]["providerId"], provider);
                wire.reply(
                    &usage,
                    json!({"windows":[{"durationHours":4,"tokenUsed":used,"tokenCap":8}]}),
                );
            }
            detached_eof(wire);
        });
        let mut peer = Peer::start(&home);
        peer.initialize();
        peer.send(2, "_lody/rate_limits/get", json!({}));
        let reply = peer.response(2);
        assert_eq!(
            reply["error"]["data"]["nativeAppError"], "fixture_failure",
            "{reply}"
        );
        peer.send(3, "_lody/rate_limits/get", json!({}));
        let reply = peer.response(3);
        assert_eq!(
            reply["result"],
            json!({"rateLimits":[
                {"limitId":"alpha","scope":{"providerId":"alpha"},"windows":[
                    {"usedPercent":12.5,"windowDurationSeconds":14400,"resetsAtEpochSeconds":null},
                ]},
                {"limitId":"beta","scope":{"providerId":"beta"},"windows":[
                    {"usedPercent":25.0,"windowDurationSeconds":14400,"resetsAtEpochSeconds":null},
                ]},
            ]}),
            "{reply}"
        );
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn acp_stdio_rate_limits_take_a_session_filter_and_reject_unusable_filters() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        let mut methods = METHODS.to_vec();
        methods.extend(["account.providers", "account.status", "account.usage"]);
        wire.hello(&methods);
        let providers = json!([account_provider("alpha"), account_provider("beta")]);
        rate_limits_providers(wire, providers.clone());
        for provider in ["alpha", "beta"] {
            let status = wire.read("account.status");
            assert_eq!(status["params"]["providerId"], provider);
            wire.reply(&status, account_signed_in(true));
        }
        wire.created();
        let attach = wire.read("session.attach");
        wire.reply(
            &attach,
            json!({"model":{"providerId":"beta","modelId":"model"}}),
        );
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        rate_limits_providers(wire, providers.clone());
        let read = wire.read("account.providers");
        wire.reply(&read, providers);
        let status = wire.read("account.status");
        assert_eq!(status["params"]["providerId"], "beta");
        wire.reply(&status, account_signed_in(true));
        let usage = wire.read("account.usage");
        assert_eq!(usage["params"]["providerId"], "beta");
        wire.reply(
            &usage,
            json!({"windows":[{"durationHours":6,"tokenUsed":2,"tokenCap":8}]}),
        );
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(2).get("error").is_none());
    peer.send(3, "_lody/rate_limits/get", json!({"sessionId":"missing"}));
    assert_eq!(
        peer.response(3)["error"],
        serde_json::to_value(acp::Error::resource_not_found(Some("missing".into()))).unwrap()
    );
    peer.send(4, "_lody/rate_limits/get", json!({"accountId":"account"}));
    let reply = peer.response(4);
    assert_eq!(
        reply["error"]["data"],
        json!({"code":"unsupported_control","field":"accountId"}),
        "{reply}"
    );
    peer.send(5, "_lody/rate_limits/get", json!({"modelId":"model"}));
    let reply = peer.response(5);
    assert_eq!(
        reply["error"]["data"],
        json!({"code":"unsupported_control","field":"modelId"}),
        "{reply}"
    );
    peer.send(6, "_lody/rate_limits/get", json!({"sessionId":5}));
    assert_eq!(peer.response(6)["error"]["code"], -32602);
    peer.send(7, "_lody/rate_limits/get", json!({"sessionId":"session"}));
    let reply = peer.response(7);
    assert_eq!(
        reply["result"],
        json!({"rateLimits":[{"limitId":"beta","scope":{"providerId":"beta"},"windows":[
            {"usedPercent":25.0,"windowDurationSeconds":21600,"resetsAtEpochSeconds":null},
        ]}]}),
        "{reply}"
    );
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_rate_limits_need_all_three_account_methods() {
    for missing in ["account.providers", "account.status", "account.usage"] {
        let home = Home::new();
        let daemon = home.daemon(move |wire| {
            let mut methods = METHODS.to_vec();
            for method in ["account.providers", "account.status", "account.usage"] {
                if method != missing {
                    methods.push(method);
                }
            }
            wire.hello(&methods);
            if missing != "account.providers" {
                rate_limits_providers(wire, json!([]));
            }
            detached_eof(wire);
        });
        let mut peer = Peer::start(&home);
        peer.send(1, "initialize", rate_limits_initialize(false));
        let initialized = peer.response(1);
        assert!(
            initialized["result"]["agentCapabilities"]["_meta"]["lody"]
                .get("rateLimits")
                .is_none(),
            "missing {missing}: {initialized}"
        );
        peer.send(2, "_lody/rate_limits/get", json!({}));
        let reply = peer.response(2);
        assert_eq!(reply["error"]["code"], -32601, "missing {missing}: {reply}");
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn acp_stdio_rate_limits_update_after_a_turn_without_delaying_its_reply() {
    let home = Home::new();
    let (held, waiting) = std::sync::mpsc::sync_channel(0);
    let (release, released) = std::sync::mpsc::sync_channel(0);
    let daemon = home.daemon(move |wire| {
        let mut methods = METHODS.to_vec();
        methods.extend(["account.providers", "account.status", "account.usage"]);
        wire.hello(&methods);
        let providers = json!([account_provider("dim")]);
        rate_limits_providers(wire, providers.clone());
        let status = wire.read("account.status");
        wire.reply(&status, account_signed_in(true));
        wire.created();
        let attach = wire.read("session.attach");
        wire.reply(
            &attach,
            json!({"model":{"providerId":"dim","modelId":"model"}}),
        );
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        rate_limits_providers(wire, providers.clone());
        account_turn(wire, 9);
        rate_limits_providers(wire, providers.clone());
        let status = wire.read("account.status");
        wire.reply(&status, account_signed_in(true));
        let usage = wire.read("account.usage");
        held.send(()).unwrap();
        released.recv_timeout(PATIENCE).unwrap();
        wire.reply(
            &usage,
            json!({"windows":[{"durationHours":5,"tokenUsed":1250,"tokenCap":10000,"expiresAt":"2027-01-01T00:00:00Z"}]}),
        );
        rate_limits_read(
            wire,
            "dim",
            json!([{"durationHours":5,"tokenUsed":1250,"tokenCap":10000,"expiresAt":"2027-01-01T00:00:00Z"}]),
        );
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.send(1, "initialize", rate_limits_initialize(true));
    let initialized = peer.response(1);
    assert_eq!(
        initialized["result"]["agentCapabilities"]["_meta"]["lody"]["rateLimits"],
        json!({"version":1,"query":true}),
        "{initialized}"
    );
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(2).get("error").is_none());
    peer.send(
        3,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"One"}]}),
    );
    waiting.recv_timeout(PATIENCE).unwrap();
    assert_eq!(peer.response(3)["result"]["stopReason"], "end_turn");
    assert!(
        !peer.updates.iter().any(rate_limits_notification),
        "the turn reply goes before the update: {:?}",
        peer.updates
    );
    release.send(()).unwrap();
    let update = peer.wait_update("a rate limit update", &rate_limits_notification);
    let expected = json!({"rateLimits":[{"limitId":"dim","scope":{"providerId":"dim"},"windows":[
        {"usedPercent":12.5,"windowDurationSeconds":18000,"resetsAtEpochSeconds":1798761600u64},
    ]}]});
    assert_eq!(update["params"], expected, "{update}");
    peer.send(4, "_lody/rate_limits/get", json!({}));
    let reply = peer.response(4);
    assert_eq!(reply["result"], expected, "{reply}");
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_rate_limits_stay_quiet_without_the_lody_declaration() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        let mut methods = METHODS.to_vec();
        methods.extend(["account.providers", "account.status", "account.usage"]);
        wire.hello(&methods);
        let providers = json!([account_provider("dim")]);
        rate_limits_providers(wire, providers.clone());
        let status = wire.read("account.status");
        wire.reply(&status, account_signed_in(true));
        wire.created();
        let attach = wire.read("session.attach");
        wire.reply(
            &attach,
            json!({"model":{"providerId":"dim","modelId":"model"}}),
        );
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        rate_limits_providers(wire, providers);
        account_turn(wire, 9);
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.send(1, "initialize", rate_limits_initialize(false));
    assert!(peer.response(1).get("error").is_none());
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(2).get("error").is_none());
    peer.send(
        3,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"One"}]}),
    );
    assert_eq!(peer.response(3)["result"]["stopReason"], "end_turn");
    peer.send(
        4,
        "_lody/session/history/read",
        json!({"sessionId":"session","version":2}),
    );
    assert!(peer.response(4).get("error").is_none());
    assert!(
        !peer.updates.iter().any(rate_limits_notification),
        "{:?}",
        peer.updates
    );
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_rate_limits_coalesce_turn_ends_while_a_read_is_running() {
    let home = Home::new();
    let (held, waiting) = std::sync::mpsc::sync_channel(0);
    let (release, released) = std::sync::mpsc::sync_channel(0);
    let daemon = home.daemon(move |wire| {
        let mut methods = METHODS.to_vec();
        methods.extend(["account.providers", "account.status", "account.usage"]);
        wire.hello(&methods);
        let providers = json!([account_provider("dim")]);
        rate_limits_providers(wire, providers.clone());
        let status = wire.read("account.status");
        wire.reply(&status, account_signed_in(true));
        wire.created();
        let attach = wire.read("session.attach");
        wire.reply(
            &attach,
            json!({"model":{"providerId":"dim","modelId":"model"}}),
        );
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        rate_limits_providers(wire, providers.clone());
        account_turn(wire, 9);
        rate_limits_providers(wire, providers.clone());
        let status = wire.read("account.status");
        wire.reply(&status, account_signed_in(true));
        let usage = wire.read("account.usage");
        held.send(()).unwrap();
        account_turn(wire, 13);
        account_turn(wire, 17);
        released.recv_timeout(PATIENCE).unwrap();
        wire.reply(
            &usage,
            json!({"windows":[{"durationHours":5,"tokenUsed":1,"tokenCap":10}]}),
        );
        rate_limits_providers(wire, providers.clone());
        let status = wire.read("account.status");
        wire.reply(&status, account_signed_in(true));
        let usage = wire.read("account.usage");
        wire.reply(
            &usage,
            json!({"windows":[{"durationHours":5,"tokenUsed":2,"tokenCap":10}]}),
        );
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.send(1, "initialize", rate_limits_initialize(true));
    assert!(peer.response(1).get("error").is_none());
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(2).get("error").is_none());
    for (id, text) in [(3, "One"), (4, "Two"), (5, "Three")] {
        peer.send(
            id,
            "session/prompt",
            json!({"sessionId":"session","prompt":[{"type":"text","text":text}]}),
        );
        if id == 3 {
            waiting.recv_timeout(PATIENCE).unwrap();
        }
        assert_eq!(peer.response(id)["result"]["stopReason"], "end_turn");
        assert!(!peer.updates.iter().any(rate_limits_notification), "{id}");
    }
    release.send(()).unwrap();
    let update = peer.wait_update("the first rate limit update", &|frame| {
        rate_limits_notification(frame)
            && frame["params"]["rateLimits"][0]["windows"][0]["usedPercent"].as_f64() == Some(10.0)
    });
    assert_eq!(
        update["params"]["rateLimits"][0]["windows"][0]["usedPercent"],
        10.0
    );
    peer.wait_update("the second rate limit update", &|frame| {
        rate_limits_notification(frame)
            && frame["params"]["rateLimits"][0]["windows"][0]["usedPercent"].as_f64() == Some(20.0)
    });
    assert_eq!(
        peer.updates
            .iter()
            .filter(|frame| rate_limits_notification(frame))
            .count(),
        2,
        "{:?}",
        peer.updates
    );
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_rate_limits_skip_api_key_providers() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        let mut methods = METHODS.to_vec();
        methods.extend(["account.providers", "account.status", "account.usage"]);
        wire.hello(&methods);
        let providers = json!([account_provider("dim")]);
        rate_limits_providers(wire, providers.clone());
        let status = wire.read("account.status");
        wire.reply(&status, account_signed_in(true));
        wire.created();
        let attach = wire.read("session.attach");
        wire.reply(
            &attach,
            json!({"model":{"providerId":"api-key","modelId":"model"}}),
        );
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        rate_limits_providers(wire, providers);
        account_turn(wire, 9);
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.send(1, "initialize", rate_limits_initialize(true));
    assert!(peer.response(1).get("error").is_none());
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(2).get("error").is_none());
    peer.send(
        3,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"One"}]}),
    );
    assert_eq!(peer.response(3)["result"]["stopReason"], "end_turn");
    peer.send(
        4,
        "_lody/session/history/read",
        json!({"sessionId":"session","version":2}),
    );
    assert!(peer.response(4).get("error").is_none());
    assert!(
        !peer.updates.iter().any(rate_limits_notification),
        "{:?}",
        peer.updates
    );
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_rate_limits_survive_an_empty_read_and_push_on_the_next_turn() {
    for empty in [false, true] {
        let home = Home::new();
        let (held, waiting) = std::sync::mpsc::sync_channel(0);
        let (release, released) = std::sync::mpsc::sync_channel(0);
        let daemon = home.daemon(move |wire| {
        let mut methods = METHODS.to_vec();
        methods.extend(["account.providers", "account.status", "account.usage"]);
        wire.hello(&methods);
        let providers = json!([account_provider("dim")]);
        rate_limits_providers(wire, providers.clone());
        let status = wire.read("account.status");
        wire.reply(&status, account_signed_in(true));
        wire.created();
        let attach = wire.read("session.attach");
        wire.reply(
            &attach,
            json!({"model":{"providerId":"dim","modelId":"model"}}),
        );
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        rate_limits_providers(wire, providers.clone());
        account_turn(wire, 9);
        rate_limits_providers(wire, providers.clone());
        let status = wire.read("account.status");
        wire.reply(&status, account_signed_in(true));
        let usage = wire.read("account.usage");
        held.send(()).unwrap();
        account_turn(wire, 13);
        released.recv_timeout(PATIENCE).unwrap();
        if empty {
            wire.reply(
                &usage,
                json!({"windows":[{"durationHours":1,"tokenUsed":0,"tokenCap":0}]}),
            );
        } else {
            wire.send(json!({"jsonrpc":"2.0","id":usage["id"],"error":{"code":-32000,"message":"fixture failure","data":{"appError":"fixture_failure"}}}));
        }
        rate_limits_read(
            wire,
            "dim",
            json!([{"durationHours":2,"tokenUsed":1,"tokenCap":2}]),
        );
        detached_eof(wire);
    });
        let mut peer = Peer::start(&home);
        peer.send(1, "initialize", rate_limits_initialize(true));
        assert!(peer.response(1).get("error").is_none());
        peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
        assert!(peer.response(2).get("error").is_none());
        for (id, text) in [(3, "One"), (4, "Two")] {
            peer.send(
                id,
                "session/prompt",
                json!({"sessionId":"session","prompt":[{"type":"text","text":text}]}),
            );
            if id == 3 {
                waiting.recv_timeout(PATIENCE).unwrap();
            }
            assert_eq!(peer.response(id)["result"]["stopReason"], "end_turn");
            assert!(!peer.updates.iter().any(rate_limits_notification), "{id}");
        }
        release.send(()).unwrap();
        let update = peer.wait_update("the rate limit update", &rate_limits_notification);
        assert_eq!(
            update["params"]["rateLimits"][0]["windows"][0]["usedPercent"], 50.0,
            "{update}"
        );
        assert_eq!(
            peer.updates
                .iter()
                .filter(|frame| rate_limits_notification(frame))
                .count(),
            1,
            "{:?}",
            peer.updates
        );
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn acp_stdio_rate_limits_push_again_after_a_reconnect() {
    let home = Home::new();
    let endpoint = home.0.join("rust/daemon.sock");
    let listener = UnixListener::bind(&endpoint).unwrap();
    fs::set_permissions(&endpoint, fs::Permissions::from_mode(0o600)).unwrap();
    let daemon = thread::spawn(move || {
        let mut methods = METHODS.to_vec();
        methods.extend(["account.providers", "account.status", "account.usage"]);
        let mut wire = accept_native(&listener);
        wire.hello(&methods);
        let providers = json!([account_provider("dim")]);
        rate_limits_providers(&mut wire, providers.clone());
        let status = wire.read("account.status");
        wire.reply(&status, account_signed_in(true));
        wire.created();
        let attach = wire.read("session.attach");
        wire.reply(
            &attach,
            json!({"model":{"providerId":"dim","modelId":"model"}}),
        );
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        rate_limits_providers(&mut wire, providers.clone());
        account_turn(&mut wire, 9);
        rate_limits_providers(&mut wire, providers.clone());
        drop(wire);

        let mut wire = accept_native(&listener);
        wire.hello(&methods);
        let attach = wire.read("session.attach");
        wire.reply(
            &attach,
            json!({"model":{"providerId":"dim","modelId":"model"}}),
        );
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[
                event(9,"input-9","input","message",json!({"submission_id":"submission","user":{"content":[{"type":"text","text":"One"}]},"mode":"queue"})),
                event(10,"start-9","turn","start",json!({"turn_id":"turn-9"})),
                event(11,"consumed-9","input","consumed",json!({"input_id":"input-9"})),
                event(12,"end-9","turn","end",json!({"turn_id":"turn-9","status":"completed","reason":"end_turn"})),
            ],"through":12,"nextAfter":12,"done":true}),
        );
        rate_limits_providers(&mut wire, providers.clone());
        let turn = wire.read("session.turn.get");
        wire.reply(
            &turn,
            json!({"branchId":"main","through":12,"turn":null,"output":null}),
        );
        wire.notice(
            "session.event",
            json!({"sessionId":"session","branchId":"main","event":event(13,"end-13","turn","end",json!({"turn_id":"turn-13","status":"completed","reason":"end_turn"}))}),
        );
        rate_limits_read(
            &mut wire,
            "dim",
            json!([{"durationHours":3,"tokenUsed":1,"tokenCap":4}]),
        );
        detached_eof(&mut wire);
    });
    let mut peer = Peer::start(&home);
    peer.send(1, "initialize", rate_limits_initialize(true));
    assert!(peer.response(1).get("error").is_none());
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(2).get("error").is_none());
    peer.send(
        3,
        "session/prompt",
        json!({"sessionId":"session","prompt":[{"type":"text","text":"One"}]}),
    );
    assert_eq!(peer.response(3)["result"]["stopReason"], "end_turn");
    let update = peer.wait_update(
        "the rate limit update after reconnecting",
        &rate_limits_notification,
    );
    assert_eq!(
        update["params"]["rateLimits"][0]["windows"][0]["usedPercent"], 25.0,
        "{update}"
    );
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_rate_limits_cancel_a_held_query_and_stay_usable() {
    let home = Home::new();
    let (held, waiting) = std::sync::mpsc::sync_channel(0);
    let (release, released) = std::sync::mpsc::sync_channel(0);
    let daemon = home.daemon(move |wire| {
        let mut methods = METHODS.to_vec();
        methods.extend(["account.providers", "account.status", "account.usage"]);
        wire.hello(&methods);
        let providers = json!([account_provider("dim")]);
        rate_limits_providers(wire, providers.clone());
        let status = wire.read("account.status");
        wire.reply(&status, account_signed_in(true));
        rate_limits_providers(wire, providers.clone());
        let status = wire.read("account.status");
        wire.reply(&status, account_signed_in(true));
        let usage = wire.read("account.usage");
        held.send(()).unwrap();
        released.recv_timeout(PATIENCE).unwrap();
        wire.reply(
            &usage,
            json!({"windows":[{"durationHours":1,"tokenUsed":1,"tokenCap":10}]}),
        );
        rate_limits_read(
            wire,
            "dim",
            json!([{"durationHours":1,"tokenUsed":2,"tokenCap":10}]),
        );
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    peer.send(2, "_lody/rate_limits/get", json!({}));
    waiting.recv_timeout(PATIENCE).unwrap();
    writeln!(
        peer.input,
        "{}",
        json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":2}})
    )
    .unwrap();
    peer.input.flush().unwrap();
    assert_eq!(peer.response(2)["error"]["code"], -32800);
    release.send(()).unwrap();
    peer.send(3, "_lody/rate_limits/get", json!({}));
    let reply = peer.response(3);
    assert_eq!(
        reply["result"]["rateLimits"][0]["windows"][0]["usedPercent"], 20.0,
        "{reply}"
    );
    peer.close();
    daemon.join().unwrap();
}

fn provider_event(sequence: u64, provider: &str, model: &str) -> Value {
    event(
        sequence,
        &format!("configured-{sequence}"),
        "context",
        "configured",
        json!({"timeline":"main","revision":"revision-1","provider_id":provider,"model_id":model}),
    )
}

fn model_rows() -> Value {
    json!([
        {"providerId":"api-key","model":{"id":"api-model","name":"API"}},
        {"providerId":"dim","model":{"id":"api-model","name":"API"}},
        {"providerId":"dim","model":{"id":"model","name":"Dim"}},
    ])
}

#[test]
fn acp_stdio_rate_limits_push_when_the_configuration_notice_arrives_first() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        let mut methods = METHODS.to_vec();
        methods.extend([
            "account.providers",
            "account.status",
            "account.usage",
            "session.model.update",
        ]);
        wire.hello(&methods);
        let providers = json!([account_provider("dim")]);
        rate_limits_providers(wire, providers.clone());
        let status = wire.read("account.status");
        wire.reply(&status, account_signed_in(true));
        created_session(wire, "session", "api-key", "api-model");
        attached_session(wire, "session", "api-key", "api-model");
        session_methods(wire, &["session.model.update"]);
        model_catalog(wire, model_rows());
        rate_limits_providers(wire, providers.clone());
        let update = wire.read("session.model.update");
        assert_eq!(
            update["params"],
            json!({"sessionId":"session","branchId":"main","providerId":"dim","modelId":"model"})
        );
        wire.notice(
            "session.event",
            json!({"sessionId":"session","branchId":"main","event":provider_event(9,"dim","model")}),
        );
        wire.reply(
            &update,
            json!({"outcome":"adopted","model":{"providerId":"dim","modelId":"model"}}),
        );
        let windows = json!([{"durationHours":1,"tokenUsed":1,"tokenCap":4}]);
        let reads = serve_until_eof(wire, providers, vec![windows], 8, None);
        assert_eq!(reads, 1);
    });
    let mut peer = Peer::start(&home);
    peer.send(1, "initialize", rate_limits_initialize(true));
    assert!(peer.response(1).get("error").is_none());
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(2).get("error").is_none());
    peer.send(
        3,
        "session/set_config_option",
        json!({"sessionId":"session","configId":"model","value":"model"}),
    );
    assert!(peer.response(3).get("error").is_none());
    peer.send(
        4,
        "_lody/session/history/read",
        json!({"sessionId":"session","version":2}),
    );
    assert!(peer.response(4).get("error").is_none());
    let update = update_after(
        &mut peer,
        0,
        "the provider change update",
        rate_limits_notification,
    );
    assert_eq!(
        update["params"]["rateLimits"][0]["windows"][0]["usedPercent"], 25.0,
        "{update}"
    );
    assert_eq!(
        peer.updates
            .iter()
            .filter(|frame| rate_limits_notification(frame))
            .count(),
        1,
        "{:?}",
        peer.updates
    );
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_rate_limits_push_when_the_configuration_result_arrives_first() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        let mut methods = METHODS.to_vec();
        methods.extend([
            "account.providers",
            "account.status",
            "account.usage",
            "session.model.update",
        ]);
        wire.hello(&methods);
        let providers = json!([account_provider("dim")]);
        rate_limits_providers(wire, providers.clone());
        let status = wire.read("account.status");
        wire.reply(&status, account_signed_in(true));
        created_session(wire, "session", "api-key", "api-model");
        attached_session(wire, "session", "api-key", "api-model");
        session_methods(wire, &["session.model.update"]);
        model_catalog(wire, model_rows());
        rate_limits_providers(wire, providers.clone());
        let update = wire.read("session.model.update");
        assert_eq!(
            update["params"],
            json!({"sessionId":"session","branchId":"main","providerId":"dim","modelId":"model"})
        );
        wire.reply(
            &update,
            json!({"outcome":"adopted","model":{"providerId":"dim","modelId":"model"}}),
        );
        let windows = json!([{"durationHours":1,"tokenUsed":1,"tokenCap":4}]);
        let extra = json!([{"durationHours":1,"tokenUsed":2,"tokenCap":4}]);
        let reads = serve_until_eof(
            wire,
            providers,
            vec![windows, extra],
            8,
            Some(provider_event(9, "dim", "model")),
        );
        assert_eq!(reads, 1);
    });
    let mut peer = Peer::start(&home);
    peer.send(1, "initialize", rate_limits_initialize(true));
    assert!(peer.response(1).get("error").is_none());
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(2).get("error").is_none());
    peer.send(
        3,
        "session/set_config_option",
        json!({"sessionId":"session","configId":"model","value":"model"}),
    );
    assert!(peer.response(3).get("error").is_none());
    let first = update_after(&mut peer, 0, "the first rate limit update", |frame| {
        rate_limits_notification(frame)
            && frame["params"]["rateLimits"][0]["windows"][0]["usedPercent"].as_f64() == Some(25.0)
    });
    assert_eq!(
        first["params"]["rateLimits"][0]["windows"][0]["usedPercent"],
        25.0
    );
    let baseline = peer.updates.len();
    peer.send(
        4,
        "_lody/session/history/read",
        json!({"sessionId":"session","version":2}),
    );
    assert!(peer.response(4).get("error").is_none());
    update_after(
        &mut peer,
        baseline,
        "the provider configuration update",
        |frame| frame["params"]["update"]["sessionUpdate"] == "config_option_update",
    );
    assert_eq!(
        peer.updates
            .iter()
            .filter(|frame| rate_limits_notification(frame))
            .count(),
        1,
        "{:?}",
        peer.updates
    );
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_rate_limits_stay_quiet_when_only_the_model_changes() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        let mut methods = METHODS.to_vec();
        methods.extend([
            "account.providers",
            "account.status",
            "account.usage",
            "session.model.update",
        ]);
        wire.hello(&methods);
        let providers = json!([account_provider("dim")]);
        rate_limits_providers(wire, providers.clone());
        let status = wire.read("account.status");
        wire.reply(&status, account_signed_in(true));
        created_session(wire, "session", "dim", "api-model");
        attached_session(wire, "session", "dim", "api-model");
        session_methods(wire, &["session.model.update"]);
        model_catalog(wire, model_rows());
        rate_limits_providers(wire, providers.clone());
        let update = wire.read("session.model.update");
        assert_eq!(
            update["params"],
            json!({"sessionId":"session","branchId":"main","providerId":"dim","modelId":"model"})
        );
        wire.reply(
            &update,
            json!({"outcome":"adopted","model":{"providerId":"dim","modelId":"model"}}),
        );
        wire.notice(
            "session.event",
            json!({"sessionId":"session","branchId":"main","event":provider_event(9,"dim","model")}),
        );
        let reads = serve_until_eof(wire, providers, Vec::new(), 8, None);
        assert_eq!(reads, 0);
    });
    let mut peer = Peer::start(&home);
    peer.send(1, "initialize", rate_limits_initialize(true));
    assert!(peer.response(1).get("error").is_none());
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(2).get("error").is_none());
    peer.send(
        3,
        "session/set_config_option",
        json!({"sessionId":"session","configId":"model","value":"model"}),
    );
    assert!(peer.response(3).get("error").is_none());
    peer.send(
        4,
        "_lody/session/history/read",
        json!({"sessionId":"session","version":2}),
    );
    assert!(peer.response(4).get("error").is_none());
    assert!(
        !peer.updates.iter().any(rate_limits_notification),
        "{:?}",
        peer.updates
    );
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_rate_limits_push_when_recovery_changes_the_provider() {
    let home = Home::new();
    let (disconnect, disconnected) = std::sync::mpsc::sync_channel(0);
    let endpoint = home.0.join("rust/daemon.sock");
    let listener = UnixListener::bind(&endpoint).unwrap();
    fs::set_permissions(&endpoint, fs::Permissions::from_mode(0o600)).unwrap();
    let daemon = thread::spawn(move || {
        let mut methods = METHODS.to_vec();
        methods.extend(["account.providers", "account.status", "account.usage"]);
        let providers = json!([account_provider("dim")]);
        let mut wire = accept_native(&listener);
        wire.hello(&methods);
        rate_limits_providers(&mut wire, providers.clone());
        let status = wire.read("account.status");
        wire.reply(&status, account_signed_in(true));
        created_session(&mut wire, "session", "api-key", "model");
        attached_session(&mut wire, "session", "api-key", "model");
        rate_limits_providers(&mut wire, providers.clone());
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        disconnected.recv_timeout(PATIENCE).unwrap();
        drop(wire);

        let mut wire = accept_native(&listener);
        wire.hello(&methods);
        let attach = wire.read("session.attach");
        wire.reply(
            &attach,
            json!({"sequence":8,"model":{"providerId":"api-key","modelId":"model"}}),
        );
        let history = wire.read("session.history");
        wire.notice(
            "session.event",
            json!({"sessionId":"session","branchId":"main","event":provider_event(9,"dim","model")}),
        );
        wire.reply(
            &history,
            json!({"events":[],"through":9,"nextAfter":9,"done":true}),
        );
        session_methods(&mut wire, &["session.model.update"]);
        model_catalog(&mut wire, model_rows());
        rate_limits_providers(&mut wire, providers.clone());
        let windows = json!([{"durationHours":1,"tokenUsed":1,"tokenCap":4}]);
        let reads = serve_until_eof(&mut wire, providers, vec![windows], 9, None);
        assert_eq!(reads, 1);
    });
    let mut peer = Peer::start(&home);
    peer.send(1, "initialize", rate_limits_initialize(true));
    assert!(peer.response(1).get("error").is_none());
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(2).get("error").is_none());
    peer.send(
        3,
        "_lody/session/history/read",
        json!({"sessionId":"session","version":2}),
    );
    assert!(peer.response(3).get("error").is_none());
    disconnect.send(()).unwrap();
    update_after(&mut peer, 0, "the recovery config update", |frame| {
        frame["params"]["update"]["sessionUpdate"] == "config_option_update"
            && frame["params"]["update"]["_meta"]["dim/history"].is_object()
    });
    let update = update_after(
        &mut peer,
        0,
        "the recovery rate limit update",
        rate_limits_notification,
    );
    assert_eq!(
        update["params"]["rateLimits"][0]["windows"][0]["usedPercent"], 25.0,
        "{update}"
    );
    peer.send(
        4,
        "_lody/session/history/read",
        json!({"sessionId":"session","version":2}),
    );
    assert!(peer.response(4).get("error").is_none());
    let updates = peer.shutdown();
    daemon.join().unwrap();
    assert_eq!(
        updates
            .iter()
            .filter(|frame| rate_limits_notification(frame))
            .count(),
        1,
        "{updates:?}"
    );
}

#[test]
fn acp_stdio_rate_limits_push_when_recovery_snapshot_changes_the_provider() {
    let home = Home::new();
    let (disconnect, disconnected) = std::sync::mpsc::sync_channel(0);
    let endpoint = home.0.join("rust/daemon.sock");
    let listener = UnixListener::bind(&endpoint).unwrap();
    fs::set_permissions(&endpoint, fs::Permissions::from_mode(0o600)).unwrap();
    let daemon = thread::spawn(move || {
        let mut methods = METHODS.to_vec();
        methods.extend(["account.providers", "account.status", "account.usage"]);
        let providers = json!([account_provider("dim")]);
        let mut wire = accept_native(&listener);
        wire.hello(&methods);
        rate_limits_providers(&mut wire, providers.clone());
        let status = wire.read("account.status");
        wire.reply(&status, account_signed_in(true));
        created_session(&mut wire, "session", "api-key", "model");
        attached_session(&mut wire, "session", "api-key", "model");
        rate_limits_providers(&mut wire, providers.clone());
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        disconnected.recv_timeout(PATIENCE).unwrap();
        drop(wire);

        let mut wire = accept_native(&listener);
        wire.hello(&methods);
        let attach = wire.read("session.attach");
        wire.reply(
            &attach,
            json!({"sequence":8,"model":{"providerId":"dim","modelId":"model"}}),
        );
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        session_methods(&mut wire, &["session.model.update"]);
        model_catalog(&mut wire, model_rows());
        rate_limits_providers(&mut wire, providers.clone());
        let windows = json!([{"durationHours":1,"tokenUsed":1,"tokenCap":4}]);
        let reads = serve_until_eof(&mut wire, providers, vec![windows], 8, None);
        assert_eq!(reads, 1);
    });
    let mut peer = Peer::start(&home);
    peer.send(1, "initialize", rate_limits_initialize(true));
    assert!(peer.response(1).get("error").is_none());
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(2).get("error").is_none());
    peer.send(
        3,
        "_lody/session/history/read",
        json!({"sessionId":"session","version":2}),
    );
    assert!(peer.response(3).get("error").is_none());
    disconnect.send(()).unwrap();
    update_after(&mut peer, 0, "the recovery config update", |frame| {
        frame["params"]["update"]["sessionUpdate"] == "config_option_update"
            && frame["params"]["update"]["_meta"]["dim/history"].is_object()
    });
    let update = update_after(
        &mut peer,
        0,
        "the recovery rate limit update",
        rate_limits_notification,
    );
    assert_eq!(
        update["params"]["rateLimits"][0]["windows"][0]["usedPercent"], 25.0,
        "{update}"
    );
    peer.send(
        4,
        "_lody/session/history/read",
        json!({"sessionId":"session","version":2}),
    );
    assert!(peer.response(4).get("error").is_none());
    let updates = peer.shutdown();
    daemon.join().unwrap();
    assert_eq!(
        updates
            .iter()
            .filter(|frame| rate_limits_notification(frame))
            .count(),
        1,
        "{updates:?}"
    );
}

#[test]
fn acp_stdio_rate_limits_stay_quiet_when_recovery_keeps_the_provider() {
    let home = Home::new();
    let (disconnect, disconnected) = std::sync::mpsc::sync_channel(0);
    let endpoint = home.0.join("rust/daemon.sock");
    let listener = UnixListener::bind(&endpoint).unwrap();
    fs::set_permissions(&endpoint, fs::Permissions::from_mode(0o600)).unwrap();
    let daemon = thread::spawn(move || {
        let mut methods = METHODS.to_vec();
        methods.extend(["account.providers", "account.status", "account.usage"]);
        let providers = json!([account_provider("dim")]);
        let mut wire = accept_native(&listener);
        wire.hello(&methods);
        rate_limits_providers(&mut wire, providers.clone());
        let status = wire.read("account.status");
        wire.reply(&status, account_signed_in(true));
        created_session(&mut wire, "session", "dim", "model");
        attached_session(&mut wire, "session", "dim", "model");
        rate_limits_providers(&mut wire, providers.clone());
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        disconnected.recv_timeout(PATIENCE).unwrap();
        drop(wire);

        let mut wire = accept_native(&listener);
        wire.hello(&methods);
        let attach = wire.read("session.attach");
        wire.reply(
            &attach,
            json!({"sequence":8,"model":{"providerId":"dim","modelId":"model"}}),
        );
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        session_methods(&mut wire, &["session.model.update"]);
        model_catalog(&mut wire, model_rows());
        rate_limits_providers(&mut wire, providers.clone());
        let reads = serve_until_eof(&mut wire, providers, Vec::new(), 8, None);
        assert_eq!(reads, 0);
    });
    let mut peer = Peer::start(&home);
    peer.send(1, "initialize", rate_limits_initialize(true));
    assert!(peer.response(1).get("error").is_none());
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(2).get("error").is_none());
    peer.send(
        3,
        "_lody/session/history/read",
        json!({"sessionId":"session","version":2}),
    );
    assert!(peer.response(3).get("error").is_none());
    disconnect.send(()).unwrap();
    update_after(&mut peer, 0, "the recovery config update", |frame| {
        frame["params"]["update"]["sessionUpdate"] == "config_option_update"
            && frame["params"]["update"]["_meta"]["dim/history"].is_object()
    });
    peer.send(
        4,
        "_lody/session/history/read",
        json!({"sessionId":"session","version":2}),
    );
    assert!(peer.response(4).get("error").is_none());
    let updates = peer.shutdown();
    daemon.join().unwrap();
    assert!(!updates.iter().any(rate_limits_notification), "{updates:?}");
}

#[test]
fn acp_stdio_rate_limits_push_when_a_rejected_configuration_refreshes_to_a_new_provider() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        let mut methods = METHODS.to_vec();
        methods.extend([
            "account.providers",
            "account.status",
            "account.usage",
            "session.model.update",
        ]);
        wire.hello(&methods);
        let providers = json!([account_provider("dim")]);
        rate_limits_providers(wire, providers.clone());
        let status = wire.read("account.status");
        wire.reply(&status, account_signed_in(true));
        created_session(wire, "session", "api-key", "api-model");
        attached_session(wire, "session", "api-key", "api-model");
        session_methods(wire, &["session.model.update"]);
        model_catalog(wire, model_rows());
        rate_limits_providers(wire, providers.clone());
        let update = wire.read("session.model.update");
        assert_eq!(
            update["params"],
            json!({"sessionId":"session","branchId":"main","providerId":"dim","modelId":"model"})
        );
        wire.send(json!({"jsonrpc":"2.0","id":update["id"],"error":{"code":-32000,"message":"configuration superseded","data":{"appError":"configuration_superseded"}}}));
        let attach = wire.read("session.attach");
        assert_eq!(attach["params"]["sessionId"], "session");
        wire.reply(
            &attach,
            json!({"sequence":8,"model":{"providerId":"dim","modelId":"model"}}),
        );
        session_methods(wire, &["session.model.update"]);
        model_catalog(wire, model_rows());
        rate_limits_providers(wire, providers.clone());
        let windows = json!([{"durationHours":1,"tokenUsed":1,"tokenCap":4}]);
        let reads = serve_until_eof(wire, providers, vec![windows], 8, None);
        assert_eq!(reads, 1);
    });
    let mut peer = Peer::start(&home);
    peer.send(1, "initialize", rate_limits_initialize(true));
    assert!(peer.response(1).get("error").is_none());
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(2).get("error").is_none());
    peer.send(
        3,
        "session/set_config_option",
        json!({"sessionId":"session","configId":"model","value":"model"}),
    );
    let refused = peer.response(3);
    assert_eq!(
        refused["error"]["data"]["nativeAppError"], "configuration_superseded",
        "{refused}"
    );
    peer.send(
        4,
        "_lody/session/history/read",
        json!({"sessionId":"session","version":2}),
    );
    assert!(peer.response(4).get("error").is_none());
    let update = peer.wait_update("the refreshed provider update", &rate_limits_notification);
    assert_eq!(
        update["params"]["rateLimits"][0]["windows"][0]["usedPercent"], 25.0,
        "{update}"
    );
    assert_eq!(
        peer.updates
            .iter()
            .filter(|frame| rate_limits_notification(frame))
            .count(),
        1,
        "{:?}",
        peer.updates
    );
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_rate_limits_follow_up_after_the_triggering_session_closes() {
    let home = Home::new();
    let (held, waiting) = std::sync::mpsc::sync_channel(0);
    let (release, released) = std::sync::mpsc::sync_channel(0);
    let daemon = home.daemon(move |wire| {
        let mut methods = METHODS.to_vec();
        methods.extend([
            "account.providers",
            "account.status",
            "account.usage",
            "session.close",
        ]);
        wire.hello(&methods);
        let providers = json!([account_provider("dim")]);
        rate_limits_providers(wire, providers.clone());
        let status = wire.read("account.status");
        wire.reply(&status, account_signed_in(true));
        for id in ["a", "b"] {
            created_session(wire, id, "dim", "model");
            attached_session(wire, id, "dim", "model");
            rate_limits_providers(wire, providers.clone());
        }
        account_turn_on(wire, "a", 9);
        rate_limits_providers(wire, providers.clone());
        let status = wire.read("account.status");
        wire.reply(&status, account_signed_in(true));
        let usage = wire.read("account.usage");
        held.send(()).unwrap();
        account_turn_on(wire, "b", 9);
        account_turn_on(wire, "a", 13);
        let close = wire.read("session.close");
        assert_eq!(close["params"]["sessionId"], "a");
        wire.reply(&close, json!({}));
        released.recv_timeout(PATIENCE).unwrap();
        wire.reply(
            &usage,
            json!({"windows":[{"durationHours":1,"tokenUsed":1,"tokenCap":10}]}),
        );
        rate_limits_read(
            wire,
            "dim",
            json!([{"durationHours":1,"tokenUsed":2,"tokenCap":10}]),
        );
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.send(1, "initialize", rate_limits_initialize(true));
    assert!(peer.response(1).get("error").is_none());
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(2).get("error").is_none());
    peer.send(3, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(3).get("error").is_none());
    peer.send(
        4,
        "session/prompt",
        json!({"sessionId":"a","prompt":[{"type":"text","text":"One"}]}),
    );
    waiting.recv_timeout(PATIENCE).unwrap();
    assert_eq!(peer.response(4)["result"]["stopReason"], "end_turn");
    peer.send(
        5,
        "session/prompt",
        json!({"sessionId":"b","prompt":[{"type":"text","text":"Two"}]}),
    );
    assert_eq!(peer.response(5)["result"]["stopReason"], "end_turn");
    peer.send(
        6,
        "session/prompt",
        json!({"sessionId":"a","prompt":[{"type":"text","text":"Three"}]}),
    );
    assert_eq!(peer.response(6)["result"]["stopReason"], "end_turn");
    peer.send(7, "session/close", json!({"sessionId":"a"}));
    assert!(peer.response(7).get("error").is_none());
    release.send(()).unwrap();
    let first = peer.wait_update("the first rate limit update", &rate_limits_notification);
    assert_eq!(
        first["params"]["rateLimits"][0]["windows"][0]["usedPercent"], 10.0,
        "{first}"
    );
    let second = peer.wait_update("the follow-up rate limit update", &|frame| {
        rate_limits_notification(frame)
            && frame["params"]["rateLimits"][0]["windows"][0]["usedPercent"].as_f64() == Some(20.0)
    });
    assert_eq!(
        second["params"]["rateLimits"][0]["windows"][0]["usedPercent"],
        20.0
    );
    assert_eq!(
        peer.updates
            .iter()
            .filter(|frame| rate_limits_notification(frame))
            .count(),
        2,
        "{:?}",
        peer.updates
    );
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_rate_limits_query_without_params_lists_every_provider() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        let mut methods = METHODS.to_vec();
        methods.extend(["account.providers", "account.status", "account.usage"]);
        wire.hello(&methods);
        let providers = json!([account_provider("alpha"), account_provider("beta")]);
        rate_limits_providers(wire, providers.clone());
        for _ in 0..2 {
            let status = wire.read("account.status");
            wire.reply(&status, account_signed_in(true));
        }
        for _ in 0..2 {
            rate_limits_providers(wire, providers.clone());
            for (provider, used) in [("alpha", 1), ("beta", 2)] {
                let status = wire.read("account.status");
                assert_eq!(status["params"]["providerId"], provider);
                wire.reply(&status, account_signed_in(true));
                let usage = wire.read("account.usage");
                assert_eq!(usage["params"]["providerId"], provider);
                wire.reply(
                    &usage,
                    json!({"windows":[{"durationHours":1,"tokenUsed":used,"tokenCap":10}]}),
                );
            }
        }
        detached_eof(wire);
    });
    let mut peer = Peer::start(&home);
    peer.initialize();
    let expected = json!({"rateLimits":[
        {"limitId":"alpha","scope":{"providerId":"alpha"},"windows":[
            {"usedPercent":10.0,"windowDurationSeconds":3600,"resetsAtEpochSeconds":null},
        ]},
        {"limitId":"beta","scope":{"providerId":"beta"},"windows":[
            {"usedPercent":20.0,"windowDurationSeconds":3600,"resetsAtEpochSeconds":null},
        ]},
    ]});
    writeln!(
        peer.input,
        "{}",
        json!({"jsonrpc":"2.0","id":2,"method":"_lody/rate_limits/get"})
    )
    .unwrap();
    peer.input.flush().unwrap();
    let omitted = peer.response(2);
    assert_eq!(omitted["result"], expected, "{omitted}");
    writeln!(
        peer.input,
        "{}",
        json!({"jsonrpc":"2.0","id":3,"method":"_lody/rate_limits/get","params":null})
    )
    .unwrap();
    peer.input.flush().unwrap();
    let null = peer.response(3);
    assert_eq!(null["result"], expected, "{null}");
    peer.close();
    daemon.join().unwrap();
}

#[test]
fn acp_stdio_rate_limits_report_no_windows_as_an_empty_list() {
    for case in ["signed-out", "empty", "plan"] {
        let home = Home::new();
        let daemon = home.daemon(move |wire| {
            let mut methods = METHODS.to_vec();
            methods.extend(["account.providers", "account.status", "account.usage"]);
            wire.hello(&methods);
            let providers = json!([account_provider("dim")]);
            rate_limits_providers(wire, providers.clone());
            let status = wire.read("account.status");
            assert_eq!(status["params"]["providerId"], "dim");
            wire.reply(&status, account_signed_in(case != "signed-out"));
            rate_limits_providers(wire, providers);
            let status = wire.read("account.status");
            assert_eq!(status["params"]["providerId"], "dim");
            wire.reply(&status, account_signed_in(case != "signed-out"));
            if case != "signed-out" {
                let usage = wire.read("account.usage");
                if case == "empty" {
                    wire.reply(&usage, json!({"windows":[]}));
                } else {
                    wire.reply(
                        &usage,
                        json!({
                            "plan":{"name":"Plan","status":"active"},
                            "credits":{"usedUnits":1,"totalUnits":10,"remainingUnits":9},
                            "windows":[],
                        }),
                    );
                }
            }
            detached_eof(wire);
        });
        let mut peer = Peer::start(&home);
        peer.initialize();
        peer.send(2, "_lody/rate_limits/get", json!({}));
        assert_eq!(peer.response(2)["result"], json!({"rateLimits":[]}));
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn acp_stdio_rate_limits_push_when_reload_changes_the_provider() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        let mut methods = METHODS.to_vec();
        methods.extend([
            "account.providers",
            "account.status",
            "account.usage",
            "session.model.update",
        ]);
        wire.hello(&methods);
        let providers = json!([account_provider("dim")]);
        rate_limits_providers(wire, providers.clone());
        let status = wire.read("account.status");
        wire.reply(&status, account_signed_in(true));
        created_session(wire, "session", "api-key", "model");
        attached_session(wire, "session", "api-key", "model");
        session_methods(wire, &["session.model.update"]);
        model_catalog(wire, model_rows());
        rate_limits_providers(wire, providers.clone());
        let attach = wire.read("session.attach");
        assert_eq!(attach["params"]["sessionId"], "session");
        wire.reply(
            &attach,
            json!({"sequence":8,"model":{"providerId":"dim","modelId":"model"}}),
        );
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        session_methods(wire, &["session.model.update"]);
        model_catalog(wire, model_rows());
        rate_limits_providers(wire, providers.clone());
        let windows = json!([{"durationHours":1,"tokenUsed":1,"tokenCap":4}]);
        let reads = serve_until_eof(wire, providers, vec![windows], 8, None);
        assert_eq!(reads, 1);
    });
    let mut peer = Peer::start(&home);
    peer.send(1, "initialize", rate_limits_initialize(true));
    assert!(peer.response(1).get("error").is_none());
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(2).get("error").is_none());
    peer.send(
        3,
        "session/load",
        json!({"sessionId":"session","cwd":home.0,"mcpServers":[]}),
    );
    assert!(peer.response(3).get("error").is_none());
    let update = update_after(
        &mut peer,
        0,
        "the reload rate limit update",
        rate_limits_notification,
    );
    assert_eq!(
        update["params"]["rateLimits"][0]["windows"][0]["usedPercent"], 25.0,
        "{update}"
    );
    peer.send(
        4,
        "_lody/session/history/read",
        json!({"sessionId":"session","version":2}),
    );
    assert!(peer.response(4).get("error").is_none());
    let updates = peer.shutdown();
    daemon.join().unwrap();
    assert_eq!(
        updates
            .iter()
            .filter(|frame| rate_limits_notification(frame))
            .count(),
        1,
        "{updates:?}"
    );
}

#[test]
fn acp_stdio_rate_limits_stay_quiet_when_reload_keeps_the_provider() {
    let home = Home::new();
    let daemon = home.daemon(|wire| {
        let mut methods = METHODS.to_vec();
        methods.extend([
            "account.providers",
            "account.status",
            "account.usage",
            "session.model.update",
        ]);
        wire.hello(&methods);
        let providers = json!([account_provider("dim")]);
        rate_limits_providers(wire, providers.clone());
        let status = wire.read("account.status");
        wire.reply(&status, account_signed_in(true));
        created_session(wire, "session", "dim", "model");
        attached_session(wire, "session", "dim", "model");
        session_methods(wire, &["session.model.update"]);
        model_catalog(wire, model_rows());
        rate_limits_providers(wire, providers.clone());
        let attach = wire.read("session.attach");
        assert_eq!(attach["params"]["sessionId"], "session");
        wire.reply(
            &attach,
            json!({"sequence":8,"model":{"providerId":"dim","modelId":"model"}}),
        );
        let history = wire.read("session.history");
        wire.reply(
            &history,
            json!({"events":[],"through":8,"nextAfter":8,"done":true}),
        );
        session_methods(wire, &["session.model.update"]);
        model_catalog(wire, model_rows());
        rate_limits_providers(wire, providers.clone());
        let reads = serve_until_eof(wire, providers, Vec::new(), 8, None);
        assert_eq!(reads, 0);
    });
    let mut peer = Peer::start(&home);
    peer.send(1, "initialize", rate_limits_initialize(true));
    assert!(peer.response(1).get("error").is_none());
    peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
    assert!(peer.response(2).get("error").is_none());
    peer.send(
        3,
        "session/load",
        json!({"sessionId":"session","cwd":home.0,"mcpServers":[]}),
    );
    assert!(peer.response(3).get("error").is_none());
    peer.send(
        4,
        "_lody/session/history/read",
        json!({"sessionId":"session","version":2}),
    );
    assert!(peer.response(4).get("error").is_none());
    let updates = peer.shutdown();
    daemon.join().unwrap();
    assert!(!updates.iter().any(rate_limits_notification), "{updates:?}");
}

#[path = "acp_goal.rs"]
mod session_goal;

#[path = "acp_suggestion.rs"]
mod prompt_suggestion;
