use super::*;

fn prompt(text: &str) -> Value {
    json!({"mode":"append","content":[{"type":"text","text":text}]})
}

async fn connect(v2: bool, missing: &'static str) -> (Harness, Controls) {
    let (mut h, c) = start_with(Daemon::SystemPrompt(missing), v2, 65536, String::new()).await;
    let init = if v2 {
        json!({"protocolVersion":2,"info":{"name":"test","version":"1"}})
    } else {
        json!({"protocolVersion":1,"clientCapabilities":{}})
    };
    let frame = h.initialize(1, init).await;
    let result = &frame["result"];
    assert_eq!(result["protocolVersion"], if v2 { 2 } else { 1 }, "{frame}");
    let caps = if v2 {
        &result["capabilities"]["session"]
    } else {
        &result["agentCapabilities"]["sessionCapabilities"]
    };
    let advertised = matches!(missing, "" | "session.fork" | "session.delete");
    assert_eq!(
        caps.get("systemPrompt"),
        advertised.then_some(&json!({})),
        "{caps}"
    );
    (h, c)
}

#[tokio::test]
async fn only_advertised_text_is_accepted_before_session_setup() {
    for v2 in [false, true] {
        for missing in [
            "session.host_config.get",
            "session.host_config.update",
            "session.delete",
            "session.fork.appendSystemPrompt",
            "",
            "session.fork",
        ] {
            let (mut h, mut c) = connect(v2, missing).await;
            let mut invalid = vec![
                prompt(""),
                prompt(" \t\n"),
                json!({"content":[],"mode":"append"}),
                json!({"content":[{"type":"text","text":"no mode"}]}),
            ];
            for mode in ["override", "_vendor", "future"] {
                let mut value = prompt("x");
                value["mode"] = json!(mode);
                invalid.push(value);
            }
            for block in [
                json!({"type":"image","mimeType":"image/png","data":"AAAA"}),
                json!({"type":"resource_link","name":"resource","uri":"file:///example"}),
                json!({"type":"resource","resource":{"text":"x","uri":"file:///example"}}),
                json!({"type":"_vendor"}),
            ] {
                invalid.push(json!({"mode":"append","content":[{"type":"text","text":"x"},block]}));
            }
            if !matches!(missing, "" | "session.fork" | "session.delete") {
                invalid = vec![prompt("valid")];
            }
            let mut id = 1;
            for method in [
                "session/new",
                "session/load",
                "session/resume",
                "session/fork",
            ] {
                if v2 && method == "session/load"
                    || method == "session/fork" && missing == "session.fork"
                {
                    continue;
                }
                for value in &invalid {
                    id += 1;
                    let mut args =
                        json!({"cwd":h._home.path(),"mcpServers":[],"systemPrompt":value});
                    if method != "session/new" {
                        args["sessionId"] = json!("session");
                    }
                    h.request(id, method, args).await;
                    let frame = h.frame().await;
                    assert_eq!(frame["error"]["code"], -32602, "{method} {value}: {frame}");
                }
            }
            if missing.is_empty() {
                for method in ["session/resume", "session/fork"] {
                    id += 1;
                    h.request(
                        id,
                        method,
                        json!({"sessionId":json!(["subagent","root","child"]).to_string(),
                        "cwd":h._home.path(),"mcpServers":[],"systemPrompt":prompt("valid")}),
                    )
                    .await;
                    let frame = h.frame().await;
                    assert_eq!(frame["error"]["code"], -32602, "{frame}");
                    assert!(
                        frame["error"]["message"]
                            .as_str()
                            .unwrap()
                            .contains("child")
                    );
                }
            }
            assert!(c.native.try_recv().is_err());
            h.finish().await;
        }
    }
}

async fn preflight(c: &mut Controls, v2: bool, text: &str) {
    if !v2 {
        c.directory("main").await;
    }
    c.answer(
        "session.host_config.get",
        json!({"version":0,"appendSystemPrompt":text}),
    )
    .await;
    if v2 {
        c.directory("main").await;
    }
}

async fn replay_history(h: &mut Harness, c: &mut Controls, v2: bool) {
    let terminal_name = if v2 { "applied" } else { "consumed" };
    let mut history = page(
        8,
        json!([message("input", 1), terminal("input", 2, terminal_name)]),
    );
    if !v2 {
        history["nextBefore"] = json!(1);
    }
    c.answer("session.history", history).await;
    if !v2 {
        c.answer(
            "session.turn.get",
            json!({"branchId":"main","through":8,"turn":null}),
        )
        .await;
    }
    if v2 {
        c.directory("main").await;
        update(h, "user_message").await;
    }
}

async fn commit(c: &mut Controls, text: &str) {
    let write = c.call("session.host_config.update").await;
    assert_eq!(write["params"]["appendSystemPrompt"], text);
    c.ok(&write, json!({"version":9,"appendSystemPrompt":text}));
}

#[tokio::test]
async fn loading_rejects_a_different_prompt_and_retries_only_version_conflicts() {
    for v2 in [false, true] {
        for conflicts in [0, 2, 4] {
            let (mut h, mut c) = connect(v2, "").await;
            let method = if v2 { "session/resume" } else { "session/load" };
            let mut args = if v2 {
                replay()
            } else {
                json!({"sessionId":"session","cwd":"/tmp","mcpServers":[]})
            };
            args["systemPrompt"] = prompt("new");
            h.request(2, method, args.clone()).await;
            let attach = c.call("session.attach").await;
            args["systemPrompt"] = prompt("other");
            h.request(3, method, args).await;
            let busy = h.frame().await;
            assert_eq!(busy["id"], 3);
            assert_eq!(busy["error"]["code"], -32001);
            c.ok(&attach, json!({"sequence":8}));
            preflight(&mut c, v2, if conflicts == 0 { "new" } else { "old" }).await;
            if !v2 {
                replay_history(&mut h, &mut c, false).await;
            }
            for version in 0..=conflicts.min(3) {
                if conflicts == 0 {
                    break;
                }
                if version > 0 {
                    c.answer(
                        "session.host_config.get",
                        json!({"version":version,"appendSystemPrompt":"old"}),
                    )
                    .await;
                }
                let update = c.call("session.host_config.update").await;
                assert_eq!(
                    update["params"],
                    json!({"sessionId":"session","expectedVersion":version,
                        "appendSystemPrompt":"new"})
                );
                if version < conflicts {
                    c.reject(&update, "host_config_conflict");
                } else {
                    c.ok(&update, json!({"version":9,"appendSystemPrompt":"new"}));
                }
            }
            if v2 && conflicts != 4 {
                replay_history(&mut h, &mut c, true).await;
            }
            if conflicts == 4 {
                let frame = h.frame().await;
                assert_eq!(frame["id"], 2, "{frame}");
                assert_eq!(
                    frame["error"]["data"]["nativeAppError"],
                    "host_config_conflict"
                );
            } else {
                if !v2 {
                    let message = h.frame().await;
                    assert_eq!(
                        message["params"]["update"]["sessionUpdate"],
                        "user_message_chunk"
                    );
                }
                assert!(h.reply(2).await["result"].is_object());
            }
            h.finish().await;
        }
    }
}

#[tokio::test]
async fn fork_sends_instructions_once_and_propagates_rejection_without_cleanup() {
    for v2 in [false, true] {
        let (mut h, mut c) = connect(v2, "session.delete").await;
        let cwd = h._home.path().canonicalize().unwrap();
        let create = begin_creation(&mut h, &mut c, &cwd, true).await;
        assert_eq!(
            create["params"],
            json!({"sessionId":"source","at":8,
            "appendSystemPrompt":"new"})
        );
        c.frames
            .send(json!({"jsonrpc":"2.0","id":create["id"],
            "error":{"code":-32602,"message":"Cannot verify instructions"}}))
            .unwrap();
        let frame = h.reply(2).await;
        assert_eq!(frame["error"]["code"], -32602, "{frame}");
        assert!(frame["error"]["data"].get("sessionId").is_none());
        assert!(c.native.try_recv().is_err());
        h.finish().await;
    }
}

#[tokio::test]
async fn temporary_binding_follows_replay_in_v2_and_precedes_the_write_in_v1() {
    for v2 in [false, true] {
        let (mut h, mut c) = connect(v2, "").await;
        let mut args = json!({"sessionId":"session","cwd":"/tmp","systemPrompt":prompt("new"),
            "mcpServers":[{"type":"http","name":"broken",
                "url":"http://127.0.0.1:1/mcp","headers":[]}]});
        let method = if v2 {
            args["replayFrom"] = json!({"type":"start"});
            "session/resume"
        } else {
            "session/load"
        };
        h.request(2, method, args).await;
        c.answer("session.attach", json!({"sequence":8})).await;
        preflight(&mut c, v2, "old").await;
        if v2 {
            commit(&mut c, "new").await;
        }
        c.answer("session.history", page(8, json!([]))).await;
        if v2 {
            c.directory("main").await;
        } else {
            c.answer(
                "session.turn.get",
                json!({"branchId":"main","through":8,"turn":null}),
            )
            .await;
        }
        let attach = c.call("session.mcp_temporary.attach").await;
        c.reject(&attach, "binding_failed");
        c.answer("session.mcp_temporary.detach", json!({})).await;
        let frame = h.frame().await;
        assert_eq!(frame["id"], 2);
        assert_eq!(
            frame["error"]["data"]["nativeAppError"], "binding_failed",
            "{frame}"
        );
        assert!(c.native.try_recv().is_err());
        h.finish().await;
    }
}

#[tokio::test]
async fn confirmed_write_survives_later_replay_and_connection_errors() {
    for fault in ["history", "image", "overflow", "move", "lost", "cancel"] {
        let (mut h, mut c) = connect(true, "").await;
        let mut args = replay();
        args["systemPrompt"] = prompt("new");
        h.request(2, "session/resume", args).await;
        c.answer("session.attach", json!({"sequence":4})).await;
        preflight(&mut c, true, "old").await;
        commit(&mut c, "new").await;
        c.answer(
            "session.history",
            json!({"through":4,"nextAfter":2,"done":false,
            "events":[message("old",1),terminal("old",2,"applied")]}),
        )
        .await;
        let second = c.call("session.history").await;
        update(&mut h, "user_message").await;
        match fault {
            "history" => c.reject(&second, "failed"),
            "image" => {
                c.ok(
                    &second,
                    page(
                        4,
                        json!([image("missing", 3), terminal("missing", 4, "applied")]),
                    ),
                );
                let read = c.call("attachment.read").await;
                c.reject(&read, "storage_failed");
            }
            "overflow" => {
                for (id, seq) in [("first", 5), ("second", 7)] {
                    let mut event = message(id, seq);
                    event["data"]["user"]["content"][0]["text"] =
                        json!("x".repeat(4 * 1024 * 1024));
                    c.event("main", event);
                    c.event("main", terminal(id, seq + 1, "applied"));
                }
            }
            "move" => {
                c.event("main", changed("child", 5));
                c.ok(&second, page(4, json!([])));
                c.directory("main").await;
            }
            "lost" => c.frames.send(json!("fixture")).unwrap(),
            "cancel" => h.cancel_request(2).await,
            _ => unreachable!(),
        }
        let frame = h.frame().await;
        assert_eq!(frame["id"], 2, "{fault}: {frame}");
        assert_eq!(
            frame["error"]["code"],
            if fault == "cancel" { -32800 } else { -32001 },
            "{fault}: {frame}"
        );
        if fault == "lost" {
            assert_eq!(frame["error"]["data"]["code"], "daemon_unavailable");
            assert_eq!(c.next_method().await, "reconnected");
        } else {
            assert_eq!(c.next_method().await, "session.detach");
        }
        if matches!(fault, "overflow" | "cancel") {
            c.ok(&second, page(4, json!([])));
        }
        h.shutdown().await;
        assert!(h.read_until_close().await.is_empty());
        assert!(c.native.try_recv().is_err());
        h.finish().await;
    }
}

#[tokio::test]
async fn writing_requires_a_live_waiter_and_never_retries_on_reconnect() {
    for v2 in [false, true] {
        for fault in ["cancel", "move", "lost", "lost_write", "one_waiter"] {
            if v2 && matches!(fault, "one_waiter" | "move") {
                continue;
            }
            let (mut h, mut c) = connect(v2, "").await;
            let args = json!({"sessionId":"session","cwd":"/tmp",
                "mcpServers":[],"systemPrompt":prompt("new")});
            h.request(2, "session/resume", args.clone()).await;
            let attach = c.call("session.attach").await;
            if fault == "one_waiter" {
                h.request(3, "session/resume", args).await;
                h.cancel_request(2).await;
                assert_eq!(h.frame().await["error"]["code"], -32800);
            }
            c.ok(&attach, json!({"sequence":8}));
            if !v2 {
                c.directory("main").await;
            }
            c.answer(
                "session.host_config.get",
                json!({"version":0,"appendSystemPrompt":"old"}),
            )
            .await;
            let (pending, answer) = if v2 {
                (
                    c.call("session.branches").await,
                    json!({"defaultBranchId":"main",
                    "branches":[{"branchId":"main","head":8,"state":"open"}]}),
                )
            } else {
                c.answer("session.history", page(8, json!([]))).await;
                (
                    c.call("session.turn.get").await,
                    json!({"branchId":"main","through":8,"turn":null}),
                )
            };
            if fault == "move" {
                c.event("main", changed("child", 9));
                h.barrier(&mut c, 4).await;
                c.ok(&pending, answer);
                assert_eq!(h.frame().await["error"]["code"], -32001);
            } else if fault == "cancel" {
                h.cancel_request(2).await;
                assert_eq!(h.frame().await["error"]["code"], -32800);
                c.ok(&pending, answer);
                assert_eq!(c.next_method().await, "session.detach");
            } else if fault == "one_waiter" {
                c.ok(&pending, answer);
                commit(&mut c, "new").await;
                assert!(h.reply(3).await["result"].is_object());
            } else {
                if fault == "lost_write" {
                    c.ok(&pending, answer);
                    let write = c.call("session.host_config.update").await;
                    assert_eq!(write["params"]["appendSystemPrompt"], "new");
                }
                c.frames.send(json!("fixture")).unwrap();
                let frame = h.frame().await;
                assert_eq!(
                    frame["error"]["data"]["code"], "daemon_unavailable",
                    "{frame}"
                );
                assert_eq!(c.next_method().await, "reconnected");
                h.shutdown().await;
                assert!(h.read_until_close().await.is_empty());
            }
            assert!(c.native.try_recv().is_err());
            h.finish().await;
        }
    }
}

#[tokio::test]
async fn v1_attachment_disconnect_after_commit_ends_the_stream() {
    let (mut h, mut c) = connect(false, "").await;
    h.request(
        2,
        "session/load",
        json!({"sessionId":"session","cwd":"/tmp",
        "mcpServers":[],"systemPrompt":prompt("new")}),
    )
    .await;
    c.answer("session.attach", json!({"sequence":8})).await;
    preflight(&mut c, false, "old").await;
    let mut history = page(
        8,
        json!([image("missing", 1), terminal("missing", 2, "consumed")]),
    );
    history["nextBefore"] = json!(1);
    c.answer("session.history", history).await;
    c.answer(
        "session.turn.get",
        json!({"branchId":"main","through":8,"turn":null}),
    )
    .await;
    commit(&mut c, "new").await;
    let read = tokio::select! {
        read=c.call("attachment.read")=>read,
        frame=h.frame()=>panic!("unexpected frame before attachment read {frame}"),
    };
    assert_eq!(read["params"]["fileId"], "missing");
    drop(c.frames);
    assert!(h.read_until_close().await.is_empty());
    let error = timeout_at(h.deadline, &mut h.finished)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    let error = error
        .downcast_ref::<agent_client_protocol::Error>()
        .unwrap();
    assert_eq!(error.data.as_ref().unwrap()["code"], "daemon_unavailable");
    assert!(c.native.try_recv().is_err());
    h.dispose().await;
    h.root.shutdown().await.unwrap();
    timeout_at(h.deadline, h.server).await.unwrap().unwrap();
}

pub(super) async fn begin_creation(
    h: &mut Harness,
    c: &mut Controls,
    cwd: &std::path::Path,
    fork: bool,
) -> Value {
    let mut args = json!({"cwd":cwd,"mcpServers":[],"systemPrompt":prompt("new")});
    if fork {
        args["sessionId"] = json!("source");
        h.request(2, "session/fork", args).await;
        c.answer("session.list", json!([{"sessionId":"source","cwd":cwd}]))
            .await;
        c.answer(
            "session.turn.get",
            json!({"branchId":"main","through":8,"turn":null}),
        )
        .await;
        c.call("session.fork").await
    } else {
        h.request(2, "session/new", args).await;
        c.call("session.create").await
    }
}

#[tokio::test]
async fn disconnect_during_fork_does_not_repeat_the_write() {
    for v2 in [false, true] {
        let (mut h, mut c) = connect(v2, "").await;
        let cwd = h._home.path().canonicalize().unwrap();
        let create = begin_creation(&mut h, &mut c, &cwd, true).await;
        assert_eq!(create["params"]["appendSystemPrompt"], "new");
        c.frames.send(json!("fixture")).unwrap();
        let frame = h.frame().await;
        assert_eq!(frame["id"], 2);
        let data = &frame["error"]["data"];
        assert_eq!(data["code"], "daemon_unavailable", "{frame}");
        assert!(data.get("sessionId").is_none(), "{frame}");
        assert_eq!(c.next_method().await, "reconnected");
        h.shutdown().await;
        assert!(h.read_until_close().await.is_empty());
        assert!(c.native.try_recv().is_err());
        h.finish().await;
    }
}

#[tokio::test]
async fn v1_delete_before_attachment_does_not_block_later_resumes() {
    let (mut h, mut c) = connect(false, "").await;
    let cwd = h._home.path().canonicalize().unwrap();
    let create = begin_creation(&mut h, &mut c, &cwd, false).await;
    assert_eq!(create["params"]["appendSystemPrompt"], "new");
    h.request(3, "session/delete", json!({"sessionId":"copy"}))
        .await;
    let delete = c.call("session.delete").await;
    c.ok(&create, json!({"sessionId":"copy"}));
    let attach = c.call("session.attach").await;
    c.ok(&delete, json!({"deleted":true}));
    let mut frames = [h.frame().await, h.frame().await];
    frames.sort_by_key(|frame| frame["id"].as_u64());
    assert_eq!(frames[0]["id"], 2);
    assert_eq!(frames[0]["error"]["code"], -32603);
    assert_eq!(frames[1]["id"], 3);
    assert!(frames[1]["result"].is_object());
    c.reject(&attach, "session_closed");
    for id in [4, 5] {
        h.request(
            id,
            "session/resume",
            json!({"sessionId":"copy","cwd":cwd,"mcpServers":[]}),
        )
        .await;
        let attach = c.call("session.attach").await;
        c.reject(&attach, "session_closed");
        let frame = h.frame().await;
        assert_eq!(frame["error"]["code"], -32002, "{frame}");
    }
    h.finish().await;
}

#[tokio::test]
async fn deletion_does_not_hide_an_invalid_prompt() {
    let (mut h, mut c) = connect(true, "").await;
    h.request(2, "session/new", json!({"cwd":"/tmp"})).await;
    c.answer("session.create", json!({"sessionId":"session"}))
        .await;
    c.attach("main").await;
    assert_eq!(h.reply(2).await["result"]["sessionId"], "session");
    h.request(3, "session/delete", json!({"sessionId":"session"}))
        .await;
    let delete = c.call("session.delete").await;
    let mut args = replay();
    args["systemPrompt"] = prompt("no");
    args["systemPrompt"]["mode"] = json!("override");
    h.request(4, "session/resume", args).await;
    let frame = h.reply(4).await;
    assert_eq!(frame["error"]["code"], -32602, "{frame}");
    c.ok(&delete, json!({"deleted":true}));
    c.frames
        .send(json!({"jsonrpc":"2.0","method":"session.closed",
        "params":{"sessionId":"session"}}))
        .unwrap();
    assert_eq!(h.reply(3).await["result"], json!({}));
    h.finish().await;
}

#[tokio::test]
async fn cancellation_during_a_conflict_reread_stops_the_retry() {
    for v2 in [false, true] {
        let (mut h, mut c) = connect(v2, "").await;
        h.request(
            2,
            "session/resume",
            json!({"sessionId":"session","cwd":"/tmp",
            "mcpServers":[],"systemPrompt":prompt("new")}),
        )
        .await;
        c.answer("session.attach", json!({"sequence":8})).await;
        preflight(&mut c, v2, "old").await;
        if !v2 {
            replay_history(&mut h, &mut c, false).await;
        }
        let update = c.call("session.host_config.update").await;
        c.reject(&update, "host_config_conflict");
        let get = c.call("session.host_config.get").await;
        h.cancel_request(2).await;
        assert_eq!(h.frame().await["error"]["code"], -32800);
        c.ok(&get, json!({"version":1,"appendSystemPrompt":"concurrent"}));
        assert_eq!(c.next_method().await, "session.detach");
        assert!(c.native.try_recv().is_err());
        h.finish().await;
    }
}

#[tokio::test]
async fn malformed_temporary_servers_are_rejected_before_creating_or_attaching() {
    for v2 in [false, true] {
        let (mut h, mut c) = connect(v2, "").await;
        let mut id = 1;
        let mut invalid = vec![];
        for url in [
            "invalid",
            "file:///tmp",
            "https://user@example.org",
            "http://example.org/#a",
        ] {
            invalid.push(json!({"type":"http","url":url,"headers":[],"name":"bad"}));
        }
        for (name, value) in [
            ("Accept", "text/plain"),
            ("bad header", "x"),
            ("x-test", "a\nb"),
        ] {
            invalid.push(
                json!({"type":"http","url":"https://example.org","name":"bad",
                "headers":[{"name":name,"value":value}]}),
            );
        }
        if !v2 {
            invalid.push(json!({"type":"sse","name":"bad","url":"invalid","headers":[]}));
            invalid.push(json!({"name":"bad","command":" ","args":[],"env":[]}));
            invalid.push(json!({"name":"bad","command":"test","args":[],
                "env":[{"name":"a=b","value":"c"}]}));
        }
        for method in [
            "session/new",
            "session/load",
            "session/resume",
            "session/fork",
        ] {
            if v2 && method == "session/load" {
                continue;
            }
            for server in &invalid {
                id += 1;
                let mut args = json!({"cwd":h._home.path(),"mcpServers":[server],
                    "systemPrompt":prompt("new")});
                if method != "session/new" {
                    args["sessionId"] = json!("session");
                }
                h.request(id, method, args).await;
                let frame = h.frame().await;
                assert_eq!(frame["id"], id, "{frame}");
                assert_eq!(frame["error"]["code"], -32602, "{method}: {frame}");
            }
        }
        let template = "${DIM_TEST_VALUE:-\0}";
        let mut server = json!({"name":"template","command":"/bin/echo","args":[template],
            "env":[{"name":"CHECK","value":template}]});
        if v2 {
            server["type"] = json!("stdio");
        }
        h.request(
            id + 1,
            "session/new",
            json!({
                "cwd":h._home.path(),"mcpServers":[server],"systemPrompt":prompt("new")
            }),
        )
        .await;
        let create = c.call("session.create").await;
        c.reject(&create, "creation_failed");
        assert_eq!(
            h.reply(id + 1).await["error"]["data"]["nativeAppError"],
            "creation_failed"
        );
        assert!(c.native.try_recv().is_err());
        h.finish().await;
    }
}

#[cfg(feature = "testing")]
#[tokio::test]
async fn a_stale_fork_lookup_does_not_report_a_missing_source() {
    let (mut h, mut c) = connect(true, "").await;
    let cwd = h._home.path().canonicalize().unwrap();
    let (paused, release) = dim_acp::lookup_gate::install("fork:stale-source".into());
    h.request(
        2,
        "session/fork",
        json!({"sessionId":"stale-source","cwd":cwd}),
    )
    .await;
    c.answer("session.list", json!([])).await;
    timeout_at(c.deadline, paused).await.unwrap().unwrap();
    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(c.next_method().await, "reconnected");
    release.send(()).unwrap();
    let frame = h.reply(2).await;
    assert_eq!(frame["error"]["code"], -32001, "{frame}");
    assert_eq!(frame["error"]["data"]["code"], "daemon_unavailable");
    assert!(c.native.try_recv().is_err());
    h.finish().await;
}

#[cfg(feature = "testing")]
#[tokio::test]
async fn fork_instructions_never_cross_connections_after_the_cut() {
    let mut forwarded = Vec::new();
    for v2 in [false, true] {
        let (mut h, mut c) = connect(v2, "").await;
        let cwd = h._home.path().canonicalize().unwrap();
        let (paused, release) = dim_acp::lookup_gate::install("cut:fork-source".into());
        h.request(
            2,
            "session/fork",
            json!({"sessionId":"fork-source","cwd":cwd,"mcpServers":[],"systemPrompt":prompt("new")}),
        )
        .await;
        c.answer(
            "session.list",
            json!([{"sessionId":"fork-source","cwd":cwd}]),
        )
        .await;
        c.answer(
            "session.turn.get",
            json!({"branchId":"main","through":8,"turn":null}),
        )
        .await;
        timeout_at(c.deadline, paused).await.unwrap().unwrap();
        c.frames
            .send(json!(if v2 { "legacy" } else { "replacement" }))
            .unwrap();
        assert_eq!(c.next_method().await, "reconnected");
        loop {
            h.request(3, "session/list", json!({})).await;
            tokio::select! {
                frame = h.reply(3) => assert_eq!(frame["error"]["data"]["code"], "daemon_unavailable", "{frame}"),
                call = c.call("session.list") => {
                    c.ok(&call, json!([]));
                    assert!(h.reply(3).await["result"].is_object());
                    break;
                }
            }
        }
        release.send(()).unwrap();
        let frame = tokio::select! {
            frame = h.reply(2) => frame,
            call = c.call("session.fork") => {
                forwarded.push((v2,call["params"].clone()));
                c.reject(&call,"unexpected_fork");
                h.reply(2).await
            }
        };
        assert_eq!(frame["error"]["code"], -32001, "{frame}");
        assert_eq!(frame["error"]["data"]["code"], "daemon_unavailable");
        h.finish().await;
        assert!(c.native.try_recv().is_err());
    }
    assert!(forwarded.is_empty(), "{forwarded:?}");
}
