use super::*;

fn lody_0_125_1() -> Value {
    let extensions = json!({
        "elicitation":{"version":1,"answerNotes":true},
        "subagentEvents":{"version":1},"promptSuggestions":{"version":1}
    });
    json!({
        "protocolVersion":2,
        "info":{"name":"lody","title":"Lody","version":"2.0.0"},
        "capabilities":{
            "auth":{"terminal":{}},"elicitation":{"form":{}},
            "session":{"promptSuggestions":{},"commands":{"skill":{}}},
            "_meta":{
                "ai.lody/elicitation":{"version":1,"answerNotes":true},
                "ai.lody/prompt_suggestions":{"version":1},"lody":extensions
            }
        },
        "clientInfo":{"name":"lody","title":"Lody","version":"1"},
        "clientCapabilities":{
            "terminal":true,"plan":{},"auth":{"terminal":true},
            "session":{"configOptions":{"boolean":{}}},
            "fs":{"readTextFile":true,"writeTextFile":true},
            "elicitation":{"form":{}},"_meta":{"lody":extensions}
        }
    })
}

#[test]
fn acp_protocol_rejects_misplaced_duplicate_missing_and_unknown_values() {
    let home = Home::new();
    for (args, expected) in [
        ("--protocol auto", "--protocol requires acp"),
        (
            "acp --protocol v1 --protocol auto",
            "Supply --protocol only once",
        ),
        ("acp --protocol", "--protocol requires a value"),
        ("acp --protocol v2", "--protocol is v1 or auto, not v2"),
    ] {
        let output = home
            .command()
            .args(args.split_whitespace())
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && error.contains(expected),
            "{args}: {error}"
        );
    }
}

#[test]
fn acp_protocol_selects_the_reply_and_initial_native_features() {
    for (args, versions) in [
        ("acp", [1, 1, 1]),
        ("acp --protocol v1", [1, 1, 1]),
        ("acp --protocol auto", [1, 2, 2]),
    ] {
        let requests = [
            json!({"protocolVersion":1,"clientCapabilities":{}}),
            json!({"protocolVersion":2,"info":{"name":"test","version":"1"},"capabilities":{}}),
            lody_0_125_1(),
        ];
        let cases = requests.into_iter().zip(versions.map(Ok)).chain(
            ["session.stop.submissionId", "session.approval.turn"]
                .into_iter()
                .filter(|_| args == "acp --protocol auto")
                .map(|missing| (lody_0_125_1(), Err(missing))),
        );
        for (request, expected) in cases {
            let home = Home::new();
            let daemon =
                home.daemon(move |wire| {
                    let hello = wire.read("hello");
                    let offered = [
                        "session.mcp.identity",
                        "session.approval.tool",
                        "session.approval.grant",
                        "session.approval.turn",
                        "session.usage.source",
                        "session.tool.live",
                    ];
                    let mut features = METHODS.to_vec();
                    features.extend([
                        "session.create",
                        "session.history",
                        "session.history.latestTurn",
                    ]);
                    if args == "acp --protocol auto" {
                        features.extend([
                            "session.stop.submissionId",
                            "session.approval.turn",
                            "session.turn.get",
                            "session.additionalDirectories",
                            "session.collaboration.cancel.appendReportFor",
                            "session.collaboration.cancel.requestEventId",
                            "session.input.acrossBranches",
                            "session.stop.turnId",
                            "session.tool.live",
                            "session.submit.requireDefault",
                            "session.branches",
                        ]);
                        if let Err(missing) = expected {
                            features.retain(|feature| *feature != missing);
                        }
                    }
                    assert_eq!(hello["params"]["features"], json!(offered), "{args}");
                    wire.reply(&hello, json!({
                    "instanceId":"server","serverVersion":env!("CARGO_PKG_VERSION"),
                    "protocolVersion":3,"daemonProfile":{"kind":"product"},"features":features
                }));
                    detached_eof(wire);
                });
            let mut peer = Peer::spawn(home.command().args(args.split_whitespace()));
            peer.send(1, "initialize", request);
            let reply = peer.response(1);
            match expected {
                Ok(version) => {
                    let result = &reply["result"];
                    assert_eq!(result["protocolVersion"], version, "{args}: {reply}");
                    assert_eq!(result["agentInfo"].is_object(), version == 1);
                    assert_eq!(result["agentCapabilities"].is_object(), version == 1);
                    assert_eq!(result["info"].is_object(), version == 2);
                    assert_eq!(result["capabilities"].is_object(), version == 2);
                }
                Err(missing) => {
                    let error = &reply["error"];
                    assert_eq!(error["code"], -32001, "{reply}");
                    assert_eq!(error["data"]["code"], "daemon_unavailable");
                    let message = error["message"].as_str().unwrap();
                    assert!(message.contains(missing), "{reply}");
                    assert!(reply.get("result").is_none());
                }
            }
            peer.close();
            daemon.join().unwrap();
        }
    }
}

#[test]
fn acp_v2_text_goal_and_loop_commands_reply_locally_without_model_input() {
    let home = Home::new();
    let model = session_goal::Model::new(&home);
    let _daemon = OwnedDaemon(home.0.join("rust/daemon.sock"));
    let mut peer = Peer::spawn(
        home.command()
            .arg("--model-config")
            .arg(home.0.join("model.json"))
            .args(["acp", "--protocol", "auto"]),
    );
    peer.send(1, "initialize", lody_0_125_1());
    assert_eq!(peer.response(1)["result"]["protocolVersion"], 2);
    let id = session_goal::open(&mut peer, &home);
    for (number, text, expected) in [
        (3, "/goal clear", "No goal on main."),
        (4, "/loop stop", "No live loop on main."),
    ] {
        peer.updates.clear();
        peer.send(
            number,
            "session/prompt",
            json!({"sessionId":id,"prompt":[{"type":"text","text":text}]}),
        );
        assert!(peer.response(number)["result"]["messageId"].is_string());
        let reply = peer.wait_update(text, &|f| {
            f["params"]["update"]["sessionUpdate"] == "agent_message"
        });
        assert!(
            reply["params"]["update"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains(expected),
            "{reply}"
        );
        peer.wait_update(text, &|f| f["params"]["update"]["stopReason"] == "end_turn");
        assert!(matches!(
            model.requests.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
    }
    peer.close();
}

#[test]
fn acp_auto_lody_approves_answers_cancels_and_resumes_after_stdio_disconnect() {
    let home = Home::new();
    let _daemon = OwnedDaemon(home.0.join("rust/daemon.sock"));
    let outside = tempfile::tempdir().unwrap();
    let requested = fs::canonicalize(outside.path()).unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let model = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let address = model.local_addr().unwrap();
    runtime.spawn(serve_model(model, Some(requested.display().to_string())));
    let config = home.0.join("model.json");
    fs::write(
        &config,
        json!({
            "defaultModel":{"providerId":"local","modelId":"fixture-model"},
            "providers":[{"id":"local","kind":"openai-compatible",
                "baseUrl":format!("http://{address}/v1"),
                "models":[{"id":"fixture-model","contextWindow":128000,
                    "maxOutputTokens":4096,"config":{"maxTokens":256}}]}]
        })
        .to_string(),
    )
    .unwrap();
    let connect = || {
        let mut peer = Peer::spawn(
            home.command()
                .arg("--model-config")
                .arg(&config)
                .args(["acp", "--protocol", "auto"])
                .env_remove("RUST_LOG"),
        );
        peer.send(1, "initialize", lody_0_125_1());
        let reply = peer.response(1);
        assert_eq!(reply["result"]["protocolVersion"], 2, "{reply}");
        peer
    };
    let mut peer = connect();
    peer.send(2, "session/new", json!({"cwd":home.0}));
    let created = peer.response(2);
    let id = created["result"]["sessionId"].as_str().unwrap();
    peer.send(
        6,
        "session/set_config_option",
        json!({"sessionId":id,"configId":"mode","type":"id","value":"workspace-write"}),
    );
    let configured = peer.response(6);
    assert!(
        configured["result"]["configOptions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|option| {
                option["configId"] == "mode" && option["currentValue"] == "workspace-write"
            }),
        "{configured}"
    );
    let mut answered = Value::Null;
    for (number, text, method) in [
        (3, "ACP_GRANT_ACCESS", "session/request_permission"),
        (4, "ACP_QUESTION", "elicitation/create"),
        (5, "ACP_QUESTION_CANCEL", "elicitation/create"),
    ] {
        peer.updates.clear();
        peer.send(
            number,
            "session/prompt",
            json!({"sessionId":id,"prompt":[{"type":"text","text":text}]}),
        );
        let mut message = None;
        let mut request = None;
        while message.is_none() || request.is_none() {
            let frame = peer.frame();
            if frame["method"] == method {
                assert_eq!(frame["params"]["sessionId"], id);
                request = Some(frame);
            } else if frame.get("method").is_none() {
                assert_eq!(frame["id"], number);
                assert!(frame["result"]["messageId"].is_string(), "{frame}");
                message = Some(frame["result"]["messageId"].clone());
            } else {
                peer.updates.push(frame);
            }
        }
        let request = request.unwrap();
        peer.wait_update("blocked tool", &|f| {
            f["params"]["update"]["state"] == "requires_action"
        });
        if number == 5 {
            writeln!(
                peer.input,
                "{}",
                json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":id}})
            )
            .unwrap();
            peer.wait_update("cancelled turn", &|f| {
                f["params"]["update"]["stopReason"] == "cancelled"
            });
            break;
        }
        let (answer, expected) = if number == 3 {
            (
                json!({"outcome":{"outcome":"selected","optionId":"allow_session"}}),
                "GRANT_DONE",
            )
        } else {
            answered = message.unwrap();
            (json!({"action":"accept","content":{"q0":"B"}}), "-> B")
        };
        peer.answer(&request, answer);
        peer.wait_update("completed turn", &|f| {
            f["params"]["update"]["stopReason"] == "end_turn"
        });
        if number == 3 {
            assert!(completed_grant(&peer), "{:?}", peer.updates);
        }
        let output: String = peer
            .updates
            .iter()
            .map(|f| &f["params"]["update"])
            .filter(|u| u["sessionUpdate"] == "agent_message_chunk")
            .filter_map(|u| u["content"]["text"].as_str())
            .collect();
        assert!(output.contains(expected), "{output}");
    }
    peer.close();
    let mut peer = connect();
    peer.send(
        2,
        "session/resume",
        json!({"cwd":home.0,"sessionId":id,"replayFrom":{"type":"start"}}),
    );
    let resumed = peer.response(2);
    assert!(resumed["result"].is_object(), "{resumed}");
    peer.wait_update("replay complete", &|f| {
        f["params"]["update"]["sessionUpdate"] == "replay_complete"
    });
    assert!(peer.updates.iter().any(|f| {
        let update = &f["params"]["update"];
        update["sessionUpdate"] == "user_message" && update["messageId"] == answered
    }));
    peer.send(3, "session/close", json!({"sessionId":id}));
    assert_eq!(peer.response(3)["result"], json!({}));
    peer.close();
}
