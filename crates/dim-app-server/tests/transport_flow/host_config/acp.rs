use super::*;
use crate::acp_v2::Peer;

async fn connect(server: &RunningServer, v2: bool) -> Peer {
    let mut peer = Peer::connect(server).await;
    let session = if v2 {
        peer.ok(
            "initialize",
            json!({"protocolVersion":2,"info":{"name":"test","version":"1"},
            "capabilities":{"_meta":{"ai.lody/fork_at_turn":{"version":1}}}}),
        )
        .await["capabilities"]["session"]
            .clone()
    } else {
        peer.ok(
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":{}}),
        )
        .await["agentCapabilities"]["sessionCapabilities"]
            .clone()
    };
    assert_eq!(session["systemPrompt"], json!({}), "{session}");
    peer
}

fn setup(home: &Path, id: Option<&str>, text: Option<&str>) -> Value {
    let mut params = json!({"cwd":home.join("work"),"mcpServers":[]});
    if let Some(id) = id {
        params["sessionId"] = json!(id);
    }
    if let Some(text) = text {
        let (start, end) = text.split_at(text.len() / 2);
        params["systemPrompt"] = json!({"mode":"append","content":[
            {"type":"text","text":start},{"type":"text","text":end}
        ]});
    }
    params
}

async fn stored(client: &mut Client, id: &str) -> Value {
    let reply = client.rpc(GET, json!({"sessionId":id})).await;
    assert_ok(&reply);
    reply["result"].clone()
}

async fn sessions(client: &mut Client) -> Vec<String> {
    let reply = client
        .rpc(
            "session.summaries",
            json!({"includeClosed":true,"archived":"include"}),
        )
        .await;
    assert_ok(&reply);
    let mut ids: Vec<_> = reply["result"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["sessionId"].as_str().unwrap().to_owned())
        .collect();
    ids.sort();
    ids
}

fn check_request(request: &ModelRequest, id: &str, text: Option<&str>) {
    use dim_agent_types::{SystemPrompt, SystemPromptPart};
    assert_eq!(
        request.metadata.as_ref().unwrap().session_id.as_deref(),
        Some(id)
    );
    let system = match request.system.as_deref().unwrap() {
        SystemPrompt::Text(text) => text.clone(),
        SystemPrompt::Parts(parts) => parts
            .iter()
            .map(|SystemPromptPart::Text { text, .. }| text.as_str())
            .collect(),
    };
    assert!(system.contains("# How to read your input"));
    let prefix = system
        .find("You are DimAgent.")
        .or_else(|| system.find("BASE_HOST"))
        .expect("built-in or host base prompt");
    assert_eq!(
        system.matches("ACP_ROLE_").count(),
        usize::from(text.is_some())
    );
    if let Some(text) = text {
        assert!(
            system.find(text).is_some_and(|at| at > prefix),
            "missing {text:?} after instructions"
        );
    }
}

async fn run(client: &mut Client, model: &Recorder, id: &str, text: Option<&str>) {
    let before = model.requests.lock().unwrap().len();
    deletion::turn(client, id, "hello").await;
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), before + 1);
    check_request(&requests[before], id, text);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn setup_preserves_the_cache_and_replaces_instructions_after_restart() {
    for (v2, method) in [
        (false, "session/load"),
        (false, "session/resume"),
        (true, "session/resume"),
    ] {
        let home = private_temp_dir("dh-");
        let home = home.path();
        let (server, mut client, model) = product(home, None).await;
        create_host(&mut client, home).await;
        let mut peer = connect(&server, v2).await;
        let old = "  ACP_ROLE_one\n";
        let new = "ACP_ROLE_two";
        let created = peer.ok("session/new", setup(home, None, Some(old))).await;
        let id = created["sessionId"].as_str().unwrap();
        assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
        run(&mut client, &model, id, Some(old)).await;
        let latest = client
            .rpc(
                "session.turn.get",
                json!({"sessionId":id,"branchId":"main"}),
            )
            .await;
        let original = latest["result"]["turn"]["turnId"].as_str().unwrap();
        let initial = stored(&mut client, id).await;
        assert_eq!(initial["version"], 0);
        assert_eq!(initial["appendSystemPrompt"], old);
        peer.ok("session/list", json!({})).await;
        peer.finish().await;
        drop(client);
        server.shutdown();
        server.join().await.unwrap();

        let (server, mut client, model) = product(home, None).await;
        let mut peer = connect(&server, v2).await;
        assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
        let session = server.agent().unwrap().get_session(id).unwrap();
        let revision = || {
            session
                .line("main")
                .unwrap()
                .get::<PromptSnapshot>()
                .unwrap()
                .system_revision
        };
        let before = revision();
        for text in [None, Some(old), Some(new)] {
            peer.ok(method, setup(home, Some(id), text)).await;
            let config = stored(&mut client, id).await;
            if text == Some(new) {
                assert!(config["version"].as_u64().unwrap() > 0);
                assert_eq!(config["appendSystemPrompt"], new);
            } else {
                assert_eq!(config, initial);
            }
            run(&mut client, &model, id, text.or(Some(old))).await;
            assert_eq!(revision() == before, text != Some(new));
        }
        for (text, at_original) in [
            (None, false),
            (Some(new), false),
            (Some(old), false),
            (None, true),
            (Some(new), true),
        ] {
            let mut params = setup(home, Some(id), text);
            let destination = if at_original {
                home.join("user")
            } else {
                home.join("work")
            };
            params["cwd"] = json!(destination);
            if at_original {
                let anchor = json!({"version":1,"turnId":original});
                params["_meta"] = if v2 {
                    json!({"ai.lody/fork_at_turn":anchor})
                } else {
                    json!({"lody":{"forkAtTurn":anchor}})
                };
            }
            let copy = peer.ok("session/fork", params).await;
            let copy = copy["sessionId"].as_str().unwrap();
            assert_ok(
                &client
                    .rpc(
                        "session.attach",
                        json!({"sessionId":copy,"expectedCwd":destination}),
                    )
                    .await,
            );
            let inherited = if at_original { old } else { new };
            run(&mut client, &model, copy, text.or(Some(inherited))).await;
            assert_eq!(stored(&mut client, id).await["appendSystemPrompt"], new);
        }
        peer.ok("session/list", json!({})).await;
        peer.finish().await;
        server.shutdown();
        server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn running_turn_and_tool_continuation_keep_the_previous_host_prompt() {
    for v2 in [false, true] {
        let home = private_temp_dir("dh-");
        let (server, mut client, model) = product(home.path(), None).await;
        let id = create_host(&mut client, home.path()).await;
        let mut peer = connect(&server, v2).await;
        peer.ok("session/resume", setup(home.path(), Some(&id), None))
            .await;
        model.hold.store(true, Ordering::SeqCst);
        let request = peer
            .send(
                "session/prompt",
                json!({"sessionId":id,
            "prompt":[{"type":"text","text":r#"tool:glob {"pattern":"*"}"#}]}),
            )
            .await;
        settled("held model request", model.entered.notified()).await;
        if v2 {
            assert!(peer.reply(request).await["result"]["messageId"].is_string());
        }
        let mut other = connect(&server, v2).await;
        let initial = stored(&mut client, &id).await;
        for text in [None, Some("OLD_HOST"), Some("ACP_ROLE_next")] {
            let params = setup(home.path(), Some(&id), text);
            let data = peer.error("session/fork", params.clone(), -32001).await;
            assert_eq!(data["nativeAppError"], "session_invalid_input");
            if v2 {
                peer.ok("session/resume", params.clone()).await;
                other.ok("session/resume", params).await;
            } else {
                for method in ["session/load", "session/resume"] {
                    let data = peer.error(method, params.clone(), -32001).await;
                    assert_eq!(data["code"], "session_busy");
                }
                other.ok("session/load", params.clone()).await;
                other.ok("session/resume", params).await;
            }
            if text != Some("ACP_ROLE_next") {
                assert_eq!(stored(&mut client, &id).await, initial);
            }
        }
        assert_eq!(sessions(&mut client).await, std::slice::from_ref(&id));
        other.finish().await;
        model.release.notify_one();
        if !v2 {
            assert_eq!(
                peer.reply(request).await["result"]["stopReason"],
                "end_turn"
            );
        }
        assert_ok(
            &client
                .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
                .await,
        );
        {
            let requests = model.requests.lock().unwrap();
            assert_eq!(requests.len(), 2);
            for request in requests.iter() {
                assert_request(request, &id, &["glob"], "OLD_HOST", "ACP_ROLE_next");
            }
        }
        run(&mut client, &model, &id, Some("ACP_ROLE_next")).await;
        peer.ok("session/list", json!({})).await;
        peer.finish().await;
        server.shutdown();
        server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejected_setup_leaves_no_replay_or_fork_and_keeps_the_original_version() {
    let home = private_temp_dir("dh-");
    let home = home.path();
    let (server, mut client, _) = product(home, None).await;
    let legacy = create_host(&mut client, home).await;
    deletion::turn(&mut client, &legacy, "replay me").await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    recovery::old_creation(
        home,
        None,
        &legacy,
        Some("BASE_HOST"),
        Some("OLD_HOST"),
        true,
    )
    .await;
    let (server, mut client, model) = product(home, None).await;
    let leader = members::create_leader(&mut client, &home.join("work"), None, None).await;
    let (_, member) = members::delegate(&mut client, &server, &model, &leader, "hello").await;
    let original = sessions(&mut client).await;
    for id in [&legacy, &member, &leader] {
        assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
        let initial = stored(&mut client, id).await;
        for v2 in [false, true] {
            let mut peer = connect(&server, v2).await;
            for method in ["session/load", "session/resume", "session/fork"] {
                if v2 && method == "session/load" {
                    continue;
                }
                let mut params = setup(home, Some(id), Some("ACP_ROLE_rejected"));
                if v2 && method == "session/resume" {
                    params["replayFrom"] = json!({"type":"start"});
                }
                if id == &leader {
                    params["cwd"] = if method == "session/fork" {
                        json!(home.join("missing"))
                    } else {
                        json!(home)
                    };
                }
                let set_mode = id == &legacy && v2 && method == "session/resume";
                let policy = json!({"sessionId":id,"branchId":"main"});
                if set_mode {
                    params["configOptions"] =
                        json!([{"configId":"mode","type":"id","value":"workspace-write"}]);
                    let before = client.rpc("session.permission.get", policy.clone()).await;
                    assert_eq!(before["result"]["policy"]["preset"], "read-only");
                }
                let wrong_attachment = id == &leader && method != "session/fork";
                peer.reject_setup(method, params, wrong_attachment).await;
                if set_mode {
                    let after = client.rpc("session.permission.get", policy).await;
                    assert_eq!(after["result"]["policy"]["preset"], "read-only");
                }
                assert_eq!(stored(&mut client, id).await, initial);
                assert_eq!(sessions(&mut client).await, original);
            }
            if id == &legacy {
                peer.ok("session/resume", setup(home, Some(id), None)).await;
            }
            peer.finish().await;
        }
    }
    deletion::turn(&mut client, &legacy, "after rejection").await;
    assert_request(
        model.requests.lock().unwrap().last().unwrap(),
        &legacy,
        &["glob"],
        "OLD_HOST",
        "ACP_ROLE_rejected",
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[derive(Clone, Default)]
struct Reference {
    text: Option<String>,
    changes: usize,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn seeded_session_operations_match_the_recorded_system_requests() {
    let home = private_temp_dir("dh-");
    let home = home.path();
    let (mut server, mut client, mut model) = product(home, None).await;
    let provider =
        crate::model_startup::reasoning_provider(&mut client, "http://127.0.0.1:9/v1").await;
    assert_ok(
        &client
            .rpc(
                "provider.select",
                json!({"providerId":provider,"modelId":"alpha"}),
            )
            .await,
    );
    let mut expected: Vec<(String, Reference)> = Vec::new();
    let mut seed = 3628_u64;
    let mut next = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        (seed >> 32) as usize
    };
    for index in 0..38 {
        let op = if expected.is_empty() { 0 } else { next() % 8 };
        let target = next() % expected.len().max(1);
        if index >= 36 {
            use dim_app_server::storage::timeline_testing::hold_publication;
            let (id, state) = &mut expected[target];
            let mut peer = connect(&server, index == 37).await;
            let previous = stored(&mut client, id).await["version"].as_u64().unwrap();
            let mut held = hold_publication(id, "main", "host-config/updated");
            let text = format!("ACP_ROLE_{index}");
            let req = peer
                .send("session/resume", setup(home, Some(id), Some(&text)))
                .await;
            settled("configuration committed", held.arrived()).await;
            peer.notify("$/cancel_request", json!({"requestId":req}))
                .await;
            held.release();
            let frame = peer.reply(req).await;
            let success = frame["result"].is_object();
            assert!(success || frame["error"]["code"] == -32800, "{frame}");
            peer.finish().await;
            state.text = Some(text);
            state.changes += 1;
            run(&mut client, &model, id, state.text.as_deref()).await;
            let committed = stored(&mut client, id).await;
            assert!(committed["version"].as_u64().unwrap() > previous);
            assert_eq!(
                committed["appendSystemPrompt"],
                state.text.as_deref().unwrap()
            );
        } else if op == 7 {
            drop(client);
            server.shutdown();
            server.join().await.unwrap();
            (server, client, model) = product(home, None).await;
        } else if op >= 5 {
            let (id, state) = &expected[target];
            run(&mut client, &model, id, state.text.as_deref()).await;
        } else {
            let v2 = op != 1 && next() % 2 == 0;
            let mut peer = connect(&server, v2).await;
            let method = [
                "session/new",
                "session/load",
                "session/resume",
                "session/resume",
                "session/fork",
            ][op];
            let source = (op != 0).then(|| expected[target].0.as_str());
            let mut state = if op == 0 {
                Reference::default()
            } else {
                expected[target].1.clone()
            };
            let text = match next() % 4 {
                0 => None,
                1 => state.text.clone(),
                _ => Some(format!("ACP_ROLE_{index}")),
            };
            let mut params = setup(home, source, text.as_deref());
            if text.is_none() && index % 2 == 0 {
                params["systemPrompt"] = Value::Null;
            }
            let result = peer.ok(method, params).await;
            if text.is_some() && text != state.text {
                state.changes += usize::from(op != 0);
                state.text = text;
            }
            if op == 0 || op == 4 {
                expected.push((result["sessionId"].as_str().unwrap().to_owned(), state));
            } else {
                expected[target].1 = state;
            }
            peer.finish().await;
        }
        let mut ids: Vec<_> = expected.iter().map(|(id, _)| id.clone()).collect();
        ids.sort();
        assert_eq!(sessions(&mut client).await, ids, "step {index}");
        for (id, state) in &expected {
            assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
            let config = stored(&mut client, id).await;
            assert_eq!(
                config["appendSystemPrompt"],
                state.text.as_deref().unwrap_or(""),
                "step {index}"
            );
            let session = server.agent().unwrap().get_session(id).unwrap();
            let history = chain_events(&session, "main", ..).await.unwrap();
            let versions: Vec<_> = history
                .iter()
                .filter(|e| e.kind.key() == "host-config/updated")
                .map(|e| e.sequence)
                .collect();
            assert_eq!(versions.len(), state.changes, "step {index}");
            assert_eq!(config["version"], versions.last().copied().unwrap_or(0));
        }
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_invalid_binding_prevents_creation_with_instructions() {
    let home = private_temp_dir("dh-");
    let (server, mut client, _) = product(home.path(), None).await;
    let source = create_host(&mut client, home.path()).await;
    for v2 in [false, true] {
        let mut peer = connect(&server, v2).await;
        let mut args = setup(home.path(), None, Some("ACP_ROLE_failed"));
        args["mcpServers"] = json!([{"name":"broken","type":"http","url":"invalid","headers":[]}]);
        let data = peer.error("session/new", args, -32602).await;
        assert_eq!(sessions(&mut client).await, std::slice::from_ref(&source));
        assert!(data.get("sessionId").is_none(), "{data}");
        peer.finish().await;
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn binding_failure_after_creation_preserves_the_initialized_session() {
    let home = private_temp_dir("dh-");
    let (server, mut client, _) = product(home.path(), None).await;
    let source = create_host(&mut client, home.path()).await;
    for v2 in [true, false] {
        let mut peer = connect(&server, v2).await;
        for method in ["session/fork", "session/new"] {
            for other in [false, true] {
                let before = sessions(&mut client).await;
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let url = format!("http://{}/mcp", listener.local_addr().unwrap());
                let mut args = setup(
                    home.path(),
                    (method == "session/fork").then_some(&source),
                    Some("ACP_ROLE_copy"),
                );
                args["mcpServers"] = json!([{"name":"held","type":"http","url":url,"headers":[]}]);
                let req = peer.send(method, args).await;
                let (stream, _) = settled("binding started", listener.accept()).await.unwrap();
                let copy = sessions(&mut client)
                    .await
                    .into_iter()
                    .find(|id| !before.contains(id))
                    .unwrap();
                assert_eq!(
                    stored(&mut client, &copy).await["appendSystemPrompt"],
                    "ACP_ROLE_copy"
                );
                if other {
                    assert_ok(
                        &client
                            .rpc("session.attach", json!({"sessionId":copy}))
                            .await,
                    );
                }
                drop(listener);
                drop(stream);
                let frame = peer.reply(req).await;
                assert!(frame["error"].is_object(), "{frame}");
                assert_eq!(
                    frame["error"]["data"].get("sessionId"),
                    Some(&json!(copy)),
                    "{frame}"
                );
                let mut expected = before;
                expected.push(copy);
                expected.sort();
                assert_eq!(sessions(&mut client).await, expected);
            }
        }
        peer.finish().await;
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_mcp_cannot_change_permissions_instructions_or_history() {
    let home = private_temp_dir("dh-");
    let (server, mut client, _) = product(home.path(), None).await;
    let id = create_host(&mut client, home.path()).await;
    deletion::turn(&mut client, &id, "replay me").await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let initial = stored(&mut client, &id).await;
    let before = session.line("main").unwrap().sequence();
    let mut peer = connect(&server, true).await;
    let mut params = setup(home.path(), Some(&id), Some("ACP_ROLE_rejected"));
    params["replayFrom"] = json!({"type":"start"});
    params["configOptions"] = json!([{"configId":"mode","type":"id","value":"workspace-write"}]);
    params["mcpServers"] = json!([{"name":"broken","type":"http","url":"invalid","headers":[]}]);
    peer.reject_setup("session/resume", params, false).await;
    let policy = client
        .rpc(
            "session.permission.get",
            json!({"sessionId":id,"branchId":"main"}),
        )
        .await;
    assert_eq!(policy["result"]["policy"]["preset"], "read-only");
    assert_eq!(stored(&mut client, &id).await, initial);
    assert_eq!(session.line("main").unwrap().sequence(), before);
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_runtime_binding_failure_keeps_only_instructions_already_written() {
    let home = private_temp_dir("dh-");
    let (server, mut client, model) = product(home.path(), None).await;
    let id = create_host(&mut client, home.path()).await;
    for v2 in [false, true] {
        let initial = stored(&mut client, &id).await;
        let mut peer = connect(&server, v2).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let mut params = setup(home.path(), Some(&id), Some("ACP_ROLE_new"));
        params["mcpServers"] = json!([{"name":"held","type":"http","url":url,"headers":[]}]);
        let req = peer.send("session/resume", params).await;
        let (stream, _) = settled("binding started", listener.accept()).await.unwrap();
        let during = stored(&mut client, &id).await;
        if v2 {
            assert_eq!(during["appendSystemPrompt"], "ACP_ROLE_new");
            assert_ne!(during["version"], initial["version"]);
        } else {
            assert_eq!(during, initial);
        }
        drop(listener);
        drop(stream);
        let frame = peer.reply(req).await;
        assert!(frame["error"].is_object(), "{frame}");
        peer.finish().await;
        assert_eq!(stored(&mut client, &id).await, during);
        run(&mut client, &model, &id, v2.then_some("ACP_ROLE_new")).await;
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn temporary_servers_expand_variables_with_system_instructions() {
    use axum::{
        Json, Router,
        http::{HeaderMap, StatusCode},
        response::IntoResponse,
        routing::post,
    };
    async fn mcp(headers: HeaderMap, Json(body): Json<Value>) -> impl IntoResponse {
        assert_eq!(headers["x-check"], "expanded");
        let Some(id) = body.get("id") else {
            return StatusCode::ACCEPTED.into_response();
        };
        let result = match body["method"].as_str().unwrap() {
            "initialize" => json!({"protocolVersion":"2025-03-26","capabilities":{"tools":{}},
                "serverInfo":{"name":"fixture","version":"1"}}),
            "tools/list" => json!({"tools":[]}),
            _ => json!({}),
        };
        Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response()
    }
    let home = private_temp_dir("dh-");
    let (server, mut client, _) = product(home.path(), None).await;
    let id = create_host(&mut client, home.path()).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let url = format!("http://127.0.0.1:${{DIM_TEST_ACP_MCP_PORT:-{port}}}/mcp");
    let task =
        tokio::spawn(axum::serve(listener, Router::new().route("/mcp", post(mcp))).into_future());
    for v2 in [false, true] {
        let mut peer = connect(&server, v2).await;
        let text = if v2 { "ACP_ROLE_new" } else { "ACP_ROLE_first" };
        let mut params = setup(home.path(), Some(&id), Some(text));
        params["mcpServers"] = json!([{"name":"template","type":"http","url":url,
            "headers":[{"name":"X-Check","value":"${DIM_TEST_ACP_HEADER:-expanded}"}]}]);
        let resumed = peer.ok("session/resume", params).await;
        let at_resume = peer.config_updates();
        if v2 {
            assert!(at_resume <= 1, "{at_resume} updates before resume reply");
            if let Some(options) = peer.config_update_options().next() {
                assert_eq!(options, &resumed["configOptions"]);
            }
        }
        assert_eq!(stored(&mut client, &id).await["appendSystemPrompt"], text);
        peer.ok("session/list", json!({})).await;
        if v2 {
            assert_eq!(peer.config_updates(), at_resume);
        }
        peer.finish().await;
    }
    task.abort();
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fork_is_hidden_until_its_instructions_are_ready() {
    fork_visibility(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_POSTGRES_URL_FILE for a disposable PostgreSQL database"]
async fn postgres_fork_is_hidden_until_its_instructions_are_ready() {
    fork_visibility(Some(
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE")
            .unwrap()
            .into(),
    ))
    .await;
}

async fn fork_visibility(postgres: Option<PathBuf>) {
    let home = private_temp_dir("dh-");
    let home = home.path();
    let (server, mut client, model) = product(home, postgres.clone()).await;
    let other_home = private_temp_dir("dh-");
    let mut other = if let Some(path) = postgres {
        let url = std::fs::read_to_string(&path).unwrap();
        let (db, connection) = tokio_postgres::connect(url.trim(), tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(connection);
        let (server, observer, _) = product(other_home.path(), Some(path)).await;
        Some((server, observer, db))
    } else {
        None
    };
    let source = create_host(&mut client, home).await;
    for v2 in [false, true] {
        let before = sessions(&mut client).await;
        let mut peer = connect(&server, v2).await;
        let mut observer = Client::new_version(&server, false, 3).await;
        assert_ok(&observer.rpc("session.attention.watch", json!({})).await);
        let text = format!("ACP_ROLE_{}", uuid::Uuid::new_v4());
        let held = server.hold_next_fork_prompt().unwrap();
        let request = peer
            .send("session/fork", setup(home, Some(&source), Some(&text)))
            .await;
        settled("fork prompt write", held.wait_entered()).await;
        let listed = peer.ok("session/list", json!({})).await;
        let visible = sessions(&mut observer).await;
        let catalog = observer
            .rpc("session.catalog", json!({"limit":1,"includeClosed":true}))
            .await;
        let aggregate = observer.rpc("session.workspace.summaries", json!({})).await;
        let pending = if let Some((_, reader, db)) = &mut other {
            let id: String = db
                .query_one(
                    "SELECT session_id FROM agent_sessions WHERE session_id <> ALL($1)",
                    &[&before],
                )
                .await
                .unwrap()
                .get(0);
            let response = reader.rpc("session.export", json!({"sessionId":id})).await;
            Some((id, response))
        } else {
            None
        };
        held.release();
        if let Some((_, response)) = &pending {
            assert_eq!(
                response["error"]["data"]["appError"], "session_closed",
                "{response}"
            );
        }
        assert_ok(&catalog);
        assert_ok(&aggregate);
        let first = &catalog["result"]["sessions"][0]["sessionId"];
        assert!(before.iter().any(|id| first == id), "{catalog}");
        assert_eq!(
            aggregate["result"]["workspaces"][0]["sessionCount"],
            before.len()
        );
        assert_eq!(visible, before);
        let entries = listed["sessions"].as_array().unwrap();
        assert_eq!(entries.len(), before.len(), "{listed}");
        for entry in entries {
            assert!(
                before.iter().any(|id| entry["sessionId"] == *id),
                "{listed}"
            );
        }
        assert!(observer.notices.is_empty(), "{:?}", observer.notices);
        let frame = peer.reply(request).await;
        assert_ok(&frame);
        let id = frame["result"]["sessionId"].as_str().unwrap();
        if let Some((pending_id, _)) = pending {
            assert_eq!(pending_id, id);
            let (other, reader, _) = other.as_mut().unwrap();
            assert!(other.agent().unwrap().get_session(id).is_none());
            let exported = reader.rpc("session.export", json!({"sessionId":id})).await;
            assert_ok(&exported);
            assert_eq!(exported["result"]["archive"]["sourceSessionId"], id);
            assert!(other.agent().unwrap().get_session(id).is_none());
        }
        assert!(sessions(&mut observer).await.iter().any(|s| s == id));
        let listed = peer.ok("session/list", json!({})).await;
        assert!(
            listed["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["sessionId"] == id)
        );
        peer.ok("session/resume", setup(home, Some(id), None)).await;
        assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
        assert_eq!(stored(&mut client, id).await["appendSystemPrompt"], text);
        peer.finish().await;
        run(&mut client, &model, id, Some(&text)).await;
        assert_eq!(
            stored(&mut client, &source).await["appendSystemPrompt"],
            "OLD_HOST"
        );
    }
    if let Some((other, _, _)) = other {
        other.shutdown();
        other.join().await.unwrap();
    }
    server.shutdown();
    server.join().await.unwrap();
}
