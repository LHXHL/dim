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
        ("acp --protocol v1 --protocol auto", "Supply --protocol only once"),
        ("acp --protocol", "--protocol requires a value"),
        ("acp --protocol v2", "--protocol is v1 or auto, not v2"),
    ] {
        let output = home.command().args(args.split_whitespace()).output().unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success() && error.contains(expected), "{args}: {error}");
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
        for (request, version) in requests.into_iter().zip(versions) {
            let home = Home::new();
            let daemon = home.daemon(move |wire| {
                let hello = wire.read("hello");
                let mut offered = vec![
                    "session.mcp.identity",
                    "session.approval.tool",
                    "session.approval.grant",
                    "session.usage.source",
                ];
                let mut features = METHODS.to_vec();
                features.extend(["session.create", "session.history", "session.history.latestTurn"]);
                if args == "acp --protocol auto" {
                    offered.push("session.tool.live");
                    features.extend([
                        "session.turn.get",
                        "session.input.acrossBranches",
                        "session.stop.turnId",
                        "session.tool.live",
                        "session.submit.requireDefault",
                        "session.branches",
                    ]);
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
            let result = &reply["result"];
            assert_eq!(result["protocolVersion"], version, "{args}: {reply}");
            assert_eq!(result["agentInfo"].is_object(), version == 1);
            assert_eq!(result["agentCapabilities"].is_object(), version == 1);
            assert_eq!(result["info"].is_object(), version == 2);
            assert_eq!(result["capabilities"].is_object(), version == 2);
            peer.close();
            daemon.join().unwrap();
        }
    }
}
