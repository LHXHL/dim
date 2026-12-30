use super::*;

const UPDATE: &str = "_lody/session/usage_update";

fn greeting(wire: &mut Wire, instance: &str) {
    let hello = wire.read("hello");
    assert!(
        hello["params"]["features"]
            .as_array()
            .unwrap()
            .contains(&json!("session.usage.source"))
    );
    assert!(
        hello["params"]["features"]
            .as_array()
            .unwrap()
            .contains(&json!("session.tool.live"))
    );
    wire.2 = true;
    let features = [
        METHODS,
        &[
            "session.create",
            "session.history",
            "session.history.latestTurn",
            "session.methods",
            "session.usage.source",
        ],
    ]
    .concat();
    wire.reply(&hello,json!({"instanceId":instance,"serverVersion":env!("CARGO_PKG_VERSION"),"protocolVersion":3,"daemonProfile":{"kind":"product"},"features":features}));
}

fn record(seq: u64, request: &str, counts: Value) -> Value {
    event(
        seq,
        &format!("usage-{seq}"),
        "model",
        "usage",
        json!({"turn_id":"turn","request_id":request,"usage":counts}),
    )
}

fn usage(wire: &mut Wire, seq: u64, request: &str, counts: Value, checked: bool) {
    wire.notice(
        "session.event",
        json!({"sessionId":"session","branchId":"main",
        "usageSource":{"providerId":"provider","modelId":"model","checked":checked},
        "event":record(seq,request,counts)}),
    );
}

fn end(wire: &mut Wire, seq: u64, request: &str) {
    wire.event(seq,"model-output-end",json!({"turn_id":"turn","request_id":request,"status":"completed","finish_reason":"end_turn"}));
}

fn wait_usage(peer: &mut Peer, start: usize) -> Value {
    update_after(peer, start, "live model usage", |frame| {
        frame["method"] == UPDATE
    })["params"]
        .clone()
}

#[test]
fn acp_usage_reconnect_skips_history_and_keeps_the_scope_and_last_checked_counts() {
    for instance in ["server", "restarted"] {
        let home = Home::new();
        let endpoint = home.0.join("rust/daemon.sock");
        let listener = UnixListener::bind(&endpoint).unwrap();
        fs::set_permissions(&endpoint, fs::Permissions::from_mode(0o600)).unwrap();
        let (disconnect, ready) = std::sync::mpsc::sync_channel(0);
        let daemon = thread::spawn(move || {
            let mut wire = accept_native(&listener);
            greeting(&mut wire, "server");
            wire.created();
            let attach = wire.read("session.attach");
            wire.reply(&attach, json!({}));
            let history = wire.read("session.history");
            wire.reply(
                &history,
                json!({"events":[],"through":8,"nextAfter":8,"done":true}),
            );
            let counts = json!({"promptTokens":12,"completionTokens":3,"totalTokens":15,"cacheReadTokens":2});
            let page = wire.read("session.history");
            wire.reply(&page,json!({"events":[record(5,"old",counts.clone())],"through":8,"nextAfter":8,"done":true}));
            let mut paid = counts.clone();
            paid["cost"] = json!(0.5);
            paid["currency"] = json!("USD");
            paid["cacheWriteTokens"] = json!(0);
            usage(&mut wire, 9, "rejected", paid.clone(), true);
            usage(&mut wire, 10, "rejected", counts.clone(), false);
            end(&mut wire, 11, "rejected");
            for (n, invalid) in [json!(-1), json!(1.5), json!(9007199254740992u64), json!(13)]
                .into_iter()
                .enumerate()
            {
                let seq = 12 + n as u64 * 2;
                let mut malformed = counts.clone();
                malformed["cacheReadTokens"] = invalid;
                usage(&mut wire, seq, "invalid", malformed, true);
                end(&mut wire, seq + 1, "invalid");
            }
            usage(&mut wire, 20, "retry", counts.clone(), true);
            usage(&mut wire, 21, "retry", paid.clone(), true);
            end(&mut wire, 22, "retry");
            usage(&mut wire, 23, "gap", paid.clone(), true);
            ready.recv_timeout(PATIENCE).unwrap();
            drop(wire);
            let mut wire = accept_native(&listener);
            greeting(&mut wire, instance);
            let attach = wire.read("session.attach");
            wire.reply(&attach, json!({}));
            let history = wire.read("session.history");
            let missed = event(
                24,
                "end",
                "step",
                "model-output-end",
                json!({"turn_id":"turn","request_id":"gap","status":"completed","finish_reason":"end_turn"}),
            );
            wire.reply(&history,json!({"events":[record(23,"gap",paid.clone()),missed],"through":24,"nextAfter":24,"done":true}));
            let turn = wire.read("session.turn.get");
            wire.reply(
                &turn,
                json!({"branchId":"main","through":24,"turn":null,"output":null}),
            );
            usage(&mut wire, 21, "retry", paid.clone(), true);
            end(&mut wire, 22, "retry");
            end(&mut wire, 24, "gap");
            let mut other = counts.clone();
            other["currency"] = json!("EUR");
            other["cost"] = json!(2);
            usage(&mut wire, 25, "new", other, true);
            end(&mut wire, 26, "new");
            usage(&mut wire, 27, "cancelled", paid, true);
            wire.notice("session.event",json!({"sessionId":"session","branchId":"main","event":event(28,"cancel","turn","end",json!({"turn_id":"turn","status":"cancelled","reason":"stop"}))}));
            detached_eof(&mut wire);
        });
        let mut peer = Peer::start(&home);
        peer.send(1,"initialize",json!({"protocolVersion":1,"clientCapabilities":{"_meta":{"lody":{"usage":{"version":1}}}}}));
        assert_eq!(
            peer.response(1)["result"]["agentCapabilities"]["_meta"]["lody"]["usage"],
            json!({"version":1})
        );
        peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
        assert!(peer.response(2).get("error").is_none());
        peer.send(
            3,
            "_lody/session/history/read",
            json!({"sessionId":"session","version":2,"through":8,"before":8,"limit":2}),
        );
        assert!(peer.response(3).get("error").is_none());
        let first = wait_usage(&mut peer, 0);
        let scope = first["_meta"]["lody"]["usageScopeId"].clone();
        let row = json!({"inputTokens":10,"outputTokens":3,"cacheReadInputTokens":2});
        let mut paid = row.clone();
        paid["cacheCreationInputTokens"] = json!(0);
        paid["costUSD"] = json!(0.5);
        assert_eq!(first["usage"], paid);
        assert_eq!(first["modelUsage"], json!({"provider/model":paid}));
        disconnect.send(()).unwrap();
        for (n, expected) in [(2, &row), (3, &paid)] {
            let start = peer.updates.len();
            let update = wait_usage(&mut peer, start);
            assert_eq!(update["_meta"]["lody"]["usageScopeId"], scope);
            assert_eq!(&update["usage"], expected);
            assert_eq!(
                update["delta"],
                json!({"usage":expected,"modelUsage":{"provider/model":expected}})
            );
            assert_eq!(
                update["modelUsage"],
                json!({"provider/model":{"inputTokens":10*n,"outputTokens":3*n,"cacheReadInputTokens":2*n,"cacheCreationInputTokens":0}})
            );
        }
        assert_eq!(
            peer.shutdown()
                .iter()
                .filter(|frame| frame["method"] == UPDATE)
                .count(),
            3
        );
        daemon.join().unwrap();
    }
}

#[test]
fn acp_usage_requires_a_supported_version_and_a_declaring_server() {
    for (server, meta, expected) in [
        (false, json!({"lody":{}}), false),
        (true, json!({}), false),
        (true, json!({"lody":{"usage":{"version":2}}}), false),
        (true, json!({"lody":{"usage":{"version":1}}}), true),
        (true, json!({"lody":{}}), true),
    ] {
        let home = Home::new();
        let daemon = home.daemon(move |wire| {
            if server {
                greeting(wire, "new");
            } else {
                wire.hello(METHODS);
            }
            detached_eof(wire);
        });
        let mut peer = Peer::start(&home);
        peer.send(
            1,
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":{"_meta":meta}}),
        );
        let reply = peer.response(1);
        let lody = &reply["result"]["agentCapabilities"]["_meta"]["lody"];
        assert!(lody.is_object(), "{reply}");
        assert_eq!(lody.get("usage"), expected.then_some(&json!({"version":1})));
        peer.close();
        daemon.join().unwrap();
    }
}

#[test]
fn reconnect_discards_pending_usage_superseded_while_the_request_was_active() {
    for latest in [
        json!({"promptTokens":17,"completionTokens":3,"totalTokens":20}),
        json!({"promptTokens":17,"completionTokens":3,"totalTokens":20,"cacheReadTokens":18}),
    ] {
        let home = Home::new();
        let endpoint = home.0.join("rust/daemon.sock");
        let listener = UnixListener::bind(&endpoint).unwrap();
        fs::set_permissions(&endpoint, fs::Permissions::from_mode(0o600)).unwrap();
        let (disconnect, ready) = std::sync::mpsc::sync_channel(0);
        let daemon = thread::spawn(move || {
            let mut wire = accept_native(&listener);
            greeting(&mut wire, "server");
            wire.created();
            let attach = wire.read("session.attach");
            wire.reply(&attach, json!({}));
            let history = wire.read("session.history");
            wire.reply(
                &history,
                json!({"events":[],"through":8,"nextAfter":8,"done":true}),
            );
            let initial = wire.read("session.turn.get");
            assert!(wire.empty_state(&initial));
            let counts = json!({"promptTokens":12,"completionTokens":3,"totalTokens":15,"cacheReadTokens":2});
            usage(&mut wire, 9, "first", counts.clone(), true);
            end(&mut wire, 10, "first");
            wire.event(
                11,
                "model-start",
                json!({"turn_id":"turn","request_id":"gap"}),
            );
            let old = json!({"promptTokens":10002,"completionTokens":3,"totalTokens":10005,"cacheReadTokens":2});
            usage(&mut wire, 12, "gap", old.clone(), true);
            ready.recv_timeout(PATIENCE).unwrap();
            drop(wire);
            let mut wire = accept_native(&listener);
            greeting(&mut wire, "server");
            let attach = wire.read("session.attach");
            wire.reply(&attach, json!({}));
            let history = wire.read("session.history");
            wire.reply(&history,json!({"events":[record(12,"gap",old),record(13,"gap",latest)],"through":13,"nextAfter":13,"done":true}));
            let turn = wire.read("session.turn.get");
            wire.reply(&turn,json!({"branchId":"main","through":13,"turn":{"turnId":"turn","sequence":8,"ended":false},"output":{"requestId":"gap","textCharacters":0,"thinkingCharacters":0}}));
            end(&mut wire, 14, "gap");
            usage(&mut wire, 15, "last", counts, true);
            end(&mut wire, 16, "last");
            detached_eof(&mut wire);
        });
        let mut peer = Peer::start(&home);
        peer.send(
            1,
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":{"_meta":{"lody":{}}}}),
        );
        assert_eq!(
            peer.response(1)["result"]["agentCapabilities"]["_meta"]["lody"]["usage"],
            json!({"version":1})
        );
        peer.send(2, "session/new", json!({"cwd":home.0,"mcpServers":[]}));
        assert!(peer.response(2).get("error").is_none());
        let first = wait_usage(&mut peer, 0);
        assert_eq!(first["usage"]["inputTokens"], 10);
        disconnect.send(()).unwrap();
        let start = peer.updates.len();
        let after = wait_usage(&mut peer, start);
        assert_eq!(
            after["_meta"]["lody"]["usageScopeId"],
            first["_meta"]["lody"]["usageScopeId"]
        );
        assert_eq!(
            after["modelUsage"],
            json!({"provider/model":{"inputTokens":20,"outputTokens":6,"cacheReadInputTokens":4}})
        );
        assert_eq!(after["delta"], first["delta"]);
        assert_eq!(
            peer.shutdown()
                .iter()
                .filter(|frame| frame["method"] == UPDATE)
                .count(),
            2
        );
        daemon.join().unwrap();
    }
}
