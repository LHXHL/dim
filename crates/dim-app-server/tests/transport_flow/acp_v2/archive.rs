use super::*;

async fn connect(server: &RunningServer, v2: bool) -> Peer {
    let mut peer = Peer::connect(server).await;
    let capability = if v2 {
        peer.initialize().await["capabilities"]["session"]["archive"].clone()
    } else {
        let init = peer
            .ok(
                "initialize",
                json!({"protocolVersion":1,"clientCapabilities":{}}),
            )
            .await;
        init["agentCapabilities"]["sessionCapabilities"]["archive"].clone()
    };
    assert_eq!(capability, json!({}));
    peer
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archive_filters_and_history_survive_restart_in_both_versions() {
    for v2 in [false, true] {
        let store = crate::deletion::Store::new();
        let (server, _) = launch_with_model(
            Arc::new(MockTools),
            Arc::new(defaults::adapters::EchoModel),
            store.config(),
        )
        .await;
        let mut peer = connect(&server, v2).await;
        let new = json!({"cwd":store.0,"mcpServers":[]});
        let first = peer.ok("session/new", new.clone()).await;
        let id = &first["sessionId"];
        let session = json!({"sessionId":id});
        let content = "saved through restart";
        let result = peer
            .ok(
                "session/prompt",
                json!({"sessionId":id,"prompt":[{"type":"text","text":content}]}),
            )
            .await;
        if v2 {
            peer.ended(1).await;
        } else {
            assert_eq!(result["stopReason"], "end_turn");
        }
        let second = peer.ok("session/new", new).await;
        peer.finish().await;
        let key = id.as_str().unwrap();
        settled("idle Session unloaded after disconnect", async {
            while server.agent().unwrap().get_session(key).is_some() {
                server.unload_idle_sessions().await;
                tokio::task::yield_now().await;
            }
        })
        .await;
        let mut peer = connect(&server, v2).await;
        for _ in 0..2 {
            assert_eq!(peer.ok("session/archive", session.clone()).await, json!({}));
        }
        for filter in [
            json!({}),
            json!({"archived":null}),
            json!({"archived":"exclude"}),
        ] {
            let list = peer.ok("session/list", filter).await;
            let rows = list["sessions"].as_array().unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["sessionId"], second["sessionId"]);
            assert_eq!(rows[0]["archived"], false);
        }
        for invalid in [json!("unknown"), json!("_private"), json!(true), json!([])] {
            peer.error("session/list", json!({"archived":invalid}), -32602)
                .await;
        }
        let both = peer
            .ok("session/list", json!({"archived":"include","cwd":store.0}))
            .await;
        let rows = both["sessions"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        for row in rows {
            assert_eq!(row["archived"], row["sessionId"] == *id);
        }
        let other = temp_dir("archive-other-");
        assert_eq!(
            peer.ok(
                "session/list",
                json!({"archived":"only","cwd":other.path()})
            )
            .await["sessions"],
            json!([])
        );
        peer.finish().await;
        server.shutdown();
        server.join().await.unwrap();

        let (server, _) = launch_with_model(
            Arc::new(MockTools),
            Arc::new(defaults::adapters::EchoModel),
            store.config(),
        )
        .await;
        let mut peer = connect(&server, v2).await;
        let only = json!({"archived":"only","cwd":store.0});
        let listed = peer.ok("session/list", only.clone()).await;
        assert_eq!(listed["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(listed["sessions"][0]["sessionId"], *id);
        assert_eq!(listed["sessions"][0]["archived"], true);
        assert_eq!(
            peer.ok("session/unarchive", session.clone()).await,
            json!({})
        );
        assert_eq!(
            peer.ok("session/list", only.clone()).await["sessions"],
            json!([])
        );
        assert_eq!(peer.ok("session/archive", session.clone()).await, json!({}));
        assert!(server.agent().unwrap().get_session(key).is_none());
        let resume = json!({"sessionId":id,"cwd":store.0,"mcpServers":[]});
        if v2 {
            peer.ok(
                "session/resume",
                json!({"sessionId":id,"cwd":store.0,"replayFrom":{"type":"start"}}),
            )
            .await;
            assert!(history(&peer.updates).iter().any(
                |u| u["sessionUpdate"] == "user_message" && u["content"][0]["text"] == content
            ));
        } else {
            peer.ok("session/load", resume.clone()).await;
            assert!(
                peer.updates
                    .iter()
                    .any(|u| u["sessionUpdate"] == "user_message_chunk"
                        && u["content"]["text"] == content)
            );
            peer.ok("session/resume", resume.clone()).await;
        }
        assert_eq!(
            peer.ok("session/list", only.clone()).await["sessions"][0]["archived"],
            true
        );
        for _ in 0..2 {
            assert_eq!(
                peer.ok("session/unarchive", session.clone()).await,
                json!({})
            );
        }
        assert_eq!(peer.ok("session/list", only).await["sessions"], json!([]));
        assert_eq!(peer.ok("session/archive", session.clone()).await, json!({}));
        peer.ok("session/resume", resume).await;
        assert_eq!(peer.ok("session/delete", session.clone()).await, json!({}));
        for method in ["session/archive", "session/unarchive"] {
            peer.error(method, session.clone(), -32002).await;
            let child = json!(["subagent", id, "member"]).to_string();
            peer.error(method, json!({"sessionId":child}), -32602).await;
        }
        for filter in ["only", "include", "exclude"] {
            let list = peer.ok("session/list", json!({"archived":filter})).await;
            assert!(
                list["sessions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|row| row["sessionId"] != *id)
            );
        }
        peer.finish().await;
        server.shutdown();
        server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archive_rejects_shared_work_before_withdrawing_a_queued_prompt() {
    let mut f = Fixture::start().await;
    let mut first = f.hold().await;
    f.queue_behind_compaction("main").await;
    let queued = f.send("queued").await;
    let inputs = f.inputs("main", 2).await;
    let session = json!({"sessionId":f.id});
    let mut other = Client::new_version(&f.server, false, 3).await;
    assert_ok(&other.rpc("session.attach", session.clone()).await);
    f.peer
        .error("session/archive", session.clone(), -32001)
        .await;
    assert!(!first.is_closed());
    assert_eq!(
        f.peer.ok("session/list", json!({})).await["sessions"][0]["archived"],
        false
    );
    assert_ok(&other.rpc("session.detach", session.clone()).await);
    let archive = f.peer.send("session/archive", session).await;
    assert_eq!(f.peer.reply(queued).await["error"]["code"], -32800);
    assert_eq!(f.peer.reply(archive).await["result"], json!({}));
    settled("turn stopped", first.closed()).await;
    assert!(
        f.peer
            .updates
            .iter()
            .any(|u| u["stopReason"] == "cancelled")
    );
    f.peer.updates.clear();
    f.peer.ok("session/resume", f.replay_request()).await;
    let replay = history(&f.peer.updates);
    assert!(replay.iter().any(|u| u["messageId"] == inputs[0]));
    assert!(!replay.iter().any(|u| u["messageId"] == inputs[1]));
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archive_leaves_an_unattached_turn_running_until_v1_takes_over() {
    let mut f = Fixture::start().await;
    let mut first = f.hold().await;
    let session = json!({"sessionId":f.id});
    let mut peer = connect(&f.server, false).await;
    peer.error("session/archive", session.clone(), -32001).await;
    f.peer.wait_update(|u| u["state"] == "running").await;
    f.peer.finish().await;
    settled("no subscriptions", async {
        while f.server.uses(&f.id) != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    peer.error("session/archive", session.clone(), -32001).await;
    assert!(!first.is_closed());
    peer.ok(
        "session/resume",
        json!({"sessionId":f.id,"cwd":f.store.0,"mcpServers":[]}),
    )
    .await;
    assert_eq!(peer.ok("session/archive", session.clone()).await, json!({}));
    settled("old turn stopped", first.closed()).await;
    peer.ok(
        "session/load",
        json!({"sessionId":f.id,"cwd":f.store.0,"mcpServers":[]}),
    )
    .await;
    let sent = peer
        .send(
            "session/prompt",
            json!({"sessionId":f.id,"prompt":[{"type":"text","text":"next"}]}),
        )
        .await;
    let mut next = settled("new turn", f.calls.recv()).await.unwrap();
    let archive = peer.send("session/archive", session).await;
    assert_eq!(peer.reply(sent).await["result"]["stopReason"], "cancelled");
    assert_eq!(peer.reply(archive).await["result"], json!({}));
    settled("new turn stopped", next.closed()).await;
    f.peer = peer;
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archive_withdraws_approvals_only_after_the_other_client_detaches() {
    let mut pair = PendingPair::start().await;
    let session = json!({"sessionId":pair.id});
    pair.peer
        .error("session/archive", session.clone(), -32001)
        .await;
    assert_ok(&pair.native.rpc("session.detach", session.clone()).await);
    let request = pair.peer.send("session/archive", session).await;
    let mut ids = pair
        .requests
        .iter()
        .map(|r| r["id"].clone())
        .collect::<Vec<_>>();
    while !ids.is_empty() {
        let frame = pair.peer.read().await;
        if frame["method"] == "$/cancel_request" {
            let position = ids
                .iter()
                .position(|id| *id == frame["params"]["requestId"])
                .unwrap();
            ids.swap_remove(position);
        } else {
            pair.peer.update(frame);
        }
    }
    assert_eq!(pair.peer.reply(request).await["result"], json!({}));
    assert!(
        pair.peer
            .updates
            .iter()
            .any(|u| u["stopReason"] == "cancelled")
    );
    pair.finish().await;
}

async fn delegate_wait(client: &mut Client, cwd: &std::path::Path) -> (String, Value) {
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": cwd, "tools": ["echo","wait","agent"],
                "permissionPolicy":{"allowedTools":["echo","wait","agent"]}
            }),
        )
        .await;
    assert_ok(&created);
    let lead = created["result"]["sessionId"].as_str().unwrap();
    let agents = client.rpc("agent.list", json!({})).await;
    let request = json!({
        "action":"request","agentId":agents["result"][0]["agentId"],
        "prompt":r#"tool:wait {"millis":60000}"#
    });
    crate::deletion::turn(client, lead, &format!("tool:agent {request}")).await;
    let parent = json!({"sessionId":lead,"branchId":"main"});
    let pending = client.rpc("session.collaboration.pending", parent).await;
    assert_ok(&pending);
    (lead.to_owned(), pending["result"]["requests"][0].clone())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archive_rejects_native_members_without_interrupting_the_delegation() {
    let store = crate::deletion::Store::new();
    for config in [store.config(), ServerConfig::default()] {
        let stored = config.database_path.is_some();
        let server = launch(Arc::new(MockTools), config).await;
        let mut client = Client::new_version(&server, false, 3).await;
        let (lead, delegation) = delegate_wait(&mut client, &store.0).await;
        let parent = json!({"sessionId":lead,"branchId":"main"});
        let member = delegation["delivery"]["session_id"].as_str().unwrap();
        let target = json!({"sessionId":member,"branchId":"main"});
        let turn = settled("member running", async {
            loop {
                let current = client.rpc("session.turn.get", target.clone()).await;
                if current["result"]["turn"]["ended"] == false {
                    break current["result"]["turn"]["turnId"]
                        .as_str()
                        .unwrap()
                        .to_owned();
                }
                tokio::task::yield_now().await;
            }
        })
        .await;
        let mut peer = connect(&server, false).await;
        let listed = peer.ok("session/list", json!({})).await;
        let row = listed["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["sessionId"] == member)
            .unwrap();
        'versions: for v2 in [false, true] {
            if v2 {
                peer.finish().await;
                peer = connect(&server, true).await;
            }
            for open in [false, true] {
                if open {
                    peer.ok(
                        "session/resume",
                        json!({"sessionId":member,"cwd":row["cwd"],"mcpServers":[]}),
                    )
                    .await;
                }
                for method in ["session/archive", "session/unarchive"] {
                    peer.error(method, json!({"sessionId":member}), -32602)
                        .await;
                }
                let after = client.rpc("session.turn.get", target.clone()).await;
                assert_eq!(after["result"]["turn"]["ended"], false);
                assert_eq!(after["result"]["turn"]["turnId"], turn);
                let pending = client
                    .rpc("session.collaboration.pending", parent.clone())
                    .await;
                assert_eq!(pending["result"]["requests"][0], delegation);
                if !stored {
                    break 'versions;
                }
            }
        }
        peer.finish().await;
        drop(client);
        server.shutdown();
        server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archive_preserves_protocol_version_errors() {
    let store = crate::deletion::Store::new();
    let server = launch(Arc::new(MockTools), store.config()).await;
    let mut newer = Client::new_version(&server, false, 4).await;
    let created = newer.rpc("session.create", json!({"cwd":store.0})).await;
    assert_ok(&created);
    let session = json!({"sessionId":created["result"]["sessionId"]});
    for v2 in [false, true] {
        let mut peer = connect(&server, v2).await;
        for method in ["session/archive", "session/unarchive"] {
            let data = peer.error(method, session.clone(), -32001).await;
            assert_eq!(data["nativeAppError"], "session_protocol_version");
        }
        peer.finish().await;
    }
    drop(newer);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archive_reports_unreadable_loop_records_in_both_versions() {
    let store = crate::deletion::Store::new();
    let path = store.0.join(dim_agent_scheduler::LOOPS_FILE);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let server = launch_inner_with_model(
        Arc::new(MockTools),
        Some(Arc::new(defaults::adapters::EchoModel)),
        ServerConfig {
            product_home: Some(store.0.clone()),
            ..store.config()
        },
        dim_app_server::collaboration::install,
        dim_agent_scheduler::install,
    )
    .await
    .unwrap();
    let mut native = Client::new_version(&server, false, 4).await;
    add_plain_model(&mut native, "fixture").await;
    assert_ok(&native.rpc("loop.list", json!({})).await);
    let mut peer = connect(&server, true).await;
    let opened = peer.ok("session/new", json!({"cwd":store.0})).await;
    let id = opened["sessionId"].as_str().unwrap();
    peer.finish().await;
    settled("idle Session unloaded", async {
        while server.agent().unwrap().get_session(id).is_some() {
            server.unload_idle_sessions().await;
            tokio::task::yield_now().await;
        }
    })
    .await;
    std::fs::write(
        &path,
        json!({"version":1,"text":"private-invalid-record"}).to_string(),
    )
    .unwrap();
    let read = native.rpc("loop.list", json!({})).await;
    assert_eq!(read["error"]["data"]["appError"], "invalid_data", "{read}");
    drop(native);
    for v2 in [false, true] {
        let mut peer = connect(&server, v2).await;
        let request = peer.send("session/archive", json!({"sessionId":id})).await;
        let frame = peer.reply(request).await;
        let error = &frame["error"];
        assert_eq!(error["code"], -32001, "{frame}");
        assert_eq!(
            error["message"], "Could not read Session loop records",
            "{frame}"
        );
        assert_eq!(error["data"]["nativeAppError"], "invalid_data");
        assert!(!error.to_string().contains("private-invalid-record"));
        assert!(!error.to_string().contains(store.0.to_str().unwrap()));
        let list = peer.ok("session/list", json!({})).await;
        assert_eq!(list["sessions"][0]["sessionId"], id);
        assert_eq!(list["sessions"][0]["archived"], false);
        peer.finish().await;
    }
    let bad = json!({"version":1,"loops":"private-invalid-record"});
    let good = json!({"version":1,"loops":[]});
    let write = |records: &Value| {
        std::fs::write(
            &path,
            json!({"version":1,"text":records.to_string()}).to_string(),
        )
        .unwrap()
    };
    for v2 in [false, true] {
        write(&good);
        let mut peer = connect(&server, v2).await;
        let opened = peer
            .ok("session/new", json!({"cwd":store.0,"mcpServers":[]}))
            .await;
        let target = json!({"sessionId":opened["sessionId"]});
        write(&bad);
        let request = peer.send("session/archive", target.clone()).await;
        let frame = peer.reply(request).await;
        let error = &frame["error"];
        assert_eq!(error["code"], -32001, "{frame}");
        assert_eq!(error["data"]["nativeAppError"], "invalid_data");
        assert_eq!(
            error["message"], "Could not read Session loop records",
            "{frame}"
        );
        assert!(!error.to_string().contains("private-invalid-record"));
        assert!(!error.to_string().contains(store.0.to_str().unwrap()));
        let list = peer.ok("session/list", json!({})).await;
        assert!(
            list["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["sessionId"] == opened["sessionId"] && s["archived"] == false)
        );
        write(&good);
        assert_eq!(peer.ok("session/archive", target).await, json!({}));
        peer.finish().await;
    }
    server.shutdown();
    server.join().await.unwrap();
}

async fn archive_queued_goal(v2: bool) {
    let (mut f, native) = goal_fixture().await;
    drop(native);
    let first = f.hold().await;
    f.peer.wait_update(|u| u["state"] == "running").await;
    if !v2 {
        f.peer.finish().await;
        settled("previous connection detached", async {
            while f.server.uses(&f.id) != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await;
        f.peer = Peer::connect(&f.server).await;
        f.peer.ok("initialize", json!({
            "protocolVersion":1,"clientCapabilities":{"_meta":{"lody":{"goal":{"version":1}}}}
        })).await;
        f.peer
            .ok(
                "session/resume",
                json!({"sessionId":f.id,"cwd":f.store.0,"mcpServers":[]}),
            )
            .await;
    }
    let session = f.session();
    let mut dispatched = session.dispatch_watch("main").unwrap();
    let goal = f.peer.send("session/prompt", json!({
        "sessionId":f.id,"prompt":[],
        "_meta":{"lody":{"goalControl":{"version":1,"action":"set","objective":"Reach orbit"}}}
    })).await;
    if v2 {
        f.peer.accepted(goal).await;
    }
    let queued = settled("queued goal", async {
        loop {
            let events = branch_events(&session, "main", ..).await.unwrap();
            for event in events {
                if let EventKind::InputMessage(data) = &event.kind
                    && data.mode == Some(dim_agent_types::InputMode::Queue)
                    && data.user.is_none()
                {
                    return event.id.clone();
                }
            }
            tokio::select! {
                result = dispatched.changed() => result.unwrap(),
                frame = f.peer.reply(goal), if !v2 => panic!("goal failed before queueing: {frame}"),
            }
        }
    }).await;
    check_archive_queue(f, first, &queued, (!v2).then_some(goal)).await;
}

async fn check_archive_queue(mut f: Fixture, mut first: Reply, queued: &str, prompt: Option<u64>) {
    let session = f.session();
    let events = branch_events(&session, "main", ..).await.unwrap();
    assert!(
        !events
            .iter()
            .any(|e| matches!(&e.kind, EventKind::InputConsumed(d) if d.input_id == queued))
    );
    let archive = f
        .peer
        .send("session/archive", json!({"sessionId":f.id}))
        .await;
    tokio::select! {
        _ = f.calls.recv() => panic!("queued input started a new model call during archive"),
        () = async {
            if let Some(prompt) = prompt {
                assert_eq!(f.peer.reply(prompt).await["result"]["stopReason"], "cancelled");
            }
            let reply = f.peer.reply(archive).await;
            assert_eq!(reply["result"], json!({}), "{reply}");
        } => {}
    }
    settled("running turn stopped", first.closed()).await;
    let events = branch_events(&session, "main", ..).await.unwrap();
    assert!(
        !events
            .iter()
            .any(|e| matches!(&e.kind, EventKind::InputConsumed(d) if d.input_id == queued))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(&e.kind, EventKind::InputDeleted(d) if d.input_id == queued))
    );
    assert!(f.calls.try_recv().is_err());
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archive_v1_withdraws_a_goal_queued_behind_an_inherited_turn() {
    archive_queued_goal(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archive_v2_withdraws_a_goal_queued_behind_the_current_turn() {
    archive_queued_goal(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archive_withdraws_messages_left_by_a_detached_client() {
    let mut f = Fixture::start().await;
    let first = f.hold().await;
    let mut other = Client::new_version(&f.server, false, 3).await;
    let target = json!({"sessionId":f.id});
    assert_ok(&other.rpc("session.attach", target.clone()).await);
    let submit = other
        .rpc(
            "session.submit",
            json!({
                "sessionId":f.id,"branchId":"main","mode":"queue","text":"left behind"
            }),
        )
        .await;
    assert_ok(&submit);
    let queued = submit["result"]["event"]["id"].as_str().unwrap();
    assert_ok(&other.rpc("session.detach", target.clone()).await);
    drop(other);
    check_archive_queue(f, first, queued, None).await;
}

async fn archive_member_report(v2: bool) {
    let store = crate::deletion::Store::new();
    let (tx, mut calls) = mpsc::unbounded_channel();
    let model = Arc::new(Model(tx, AtomicBool::new(false)));
    let (server, agent) =
        launch_with_model(Arc::new(MockTools), model.clone(), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let (lead, delegation) = delegate_wait(&mut client, &store.0).await;
    let lead = lead.as_str();
    let parent = json!({"sessionId":lead,"branchId":"main"});
    let member = delegation["delivery"]["session_id"].as_str().unwrap();
    let child = agent.get_session(member).unwrap();
    settled("delivered member waiting", async {
        let mut dispatched = child.dispatch_watch("main").unwrap();
        loop {
            if branch_events(&child, "main", ..).await.unwrap().iter().any(
                |e| matches!(&e.kind, EventKind::ToolCall(data) if data.calls[0].name == "wait"),
            ) {
                break;
            }
            dispatched.changed().await.unwrap();
        }
    })
    .await;
    drop(client);
    settled("creator detached", async {
        while server.uses(lead) != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let mut peer = connect(&server, v2).await;
    let resume = json!({"sessionId":lead,"cwd":store.0,"mcpServers":[]});
    peer.ok("session/resume", resume.clone()).await;
    let session = agent.get_session(lead).unwrap();
    session.idle("main").await.unwrap();
    let before = session.sequence("main").unwrap();
    model.1.store(true, Ordering::SeqCst);
    let adopt = server
        .service::<dim_app_server::collaboration::Collaboration>()
        .unwrap()
        .hold_next_adopt_write();
    let archive = peer
        .send("session/archive", json!({"sessionId":lead}))
        .await;
    let (held, release) = settled("member cancellation report", adopt).await.unwrap();
    assert_eq!(held, lead);
    let events = branch_events(&session, "main", ..).await.unwrap();
    assert!(
        events
            .iter()
            .any(|e| e.sequence > before && matches!(e.kind, EventKind::StopInterrupt(_)))
    );
    release.send(()).unwrap();
    let call = settled("report wakes the leader", calls.recv())
        .await
        .unwrap();
    let reply = peer.reply(archive).await;
    assert_eq!(reply["result"], json!({}), "{reply}");
    assert!(call.is_closed());
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId":lead}))
            .await,
    );
    let pending = client
        .rpc("session.collaboration.pending", parent.clone())
        .await;
    assert_eq!(pending["result"]["requests"], json!([]), "{pending}");
    let pending = client.rpc("session.input.pending", parent).await;
    assert!(
        pending["result"]["inputs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["mode"] == "append"),
        "{pending}"
    );
    assert!(pending["result"]["next"].is_null());
    for reopen in [false, true] {
        if reopen {
            peer.ok("session/resume", resume.clone()).await;
        }
        let session = agent.get_session(lead).unwrap();
        assert!(!session.state("main").unwrap().running);
        let events = branch_events(&session, "main", ..).await.unwrap();
        assert!(!events.iter().any(|e| matches!(
            e.kind,
            EventKind::ExecStarted(_) | EventKind::ApprovalRequest(_)
        )));
        let results: Vec<_> = events
            .iter()
            .filter(|e| matches!(e.kind, EventKind::CollaborationResult(_)))
            .collect();
        assert_eq!(results.len(), 1);
        let EventKind::CollaborationResult(result) = &results[0].kind else {
            unreachable!()
        };
        assert_eq!(result.session_id, member);
        assert!(matches!(
            result.outcome,
            dim_agent_types::CollaborationOutcome::Cancelled { .. }
        ));
        let reports: Vec<_> = events
            .iter()
            .filter(|e| {
                let EventKind::InputMessage(d) = &e.kind else {
                    return false;
                };
                d.mode == Some(dim_agent_types::InputMode::Steer)
                    && matches!(
                        d.blocks.as_slice(), [dim_agent_types::InputBlock::Raw{text,..}]
                        if text.contains(&results[0].id)
                    )
            })
            .collect();
        assert_eq!(reports.len(), 1);
        assert!(events.iter().any(|e| e.sequence > reports[0].sequence
            && matches!(
                &e.kind, EventKind::TurnEnd(d)
                if matches!(d.outcome, dim_agent_types::TurnOutcome::Cancelled{..})
            )));
    }
    drop(client);
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn archive_v1_stops_the_turn_started_by_a_member_report() {
    archive_member_report(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn archive_v2_stops_the_turn_started_by_a_member_report() {
    archive_member_report(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archive_resume_returns_configuration_changed_while_detached() {
    let store = crate::deletion::Store::new();
    let server = start_configured(&store.0, false, ServerConfig::default()).await;
    let mut native = Client::new_version(&server, false, 3).await;
    let provider = reasoning_provider(&mut native, BASE).await;
    let mut peer = connect(&server, true).await;
    let opened = peer
        .ok(
            "session/new",
            json!({"cwd":store.0,"configOptions":[
                {"configId":"mode","type":"id","value":"workspace-write"},
                {"configId":"model","type":"id","value":format!("{provider}/alpha")}
            ]}),
        )
        .await;
    assert_eq!(option(&opened, "mode")["currentValue"], "workspace-write");
    let id = &opened["sessionId"];
    let session = json!({"sessionId":id});
    peer.ok("session/archive", session.clone()).await;
    let mut other = connect(&server, true).await;
    let changed = other
        .ok(
            "session/resume",
            json!({"sessionId":id,"cwd":store.0,
                "configOptions":[{"configId":"mode","type":"id","value":"read-only"}]
            }),
        )
        .await;
    assert_eq!(option(&changed, "mode")["currentValue"], "read-only");
    other.ok("session/close", session).await;
    other.finish().await;
    let resumed = peer
        .ok("session/resume", json!({"sessionId":id,"cwd":store.0}))
        .await;
    assert_eq!(resumed["configOptions"], changed["configOptions"]);
    peer.finish().await;
    drop(native);
    server.shutdown();
    server.join().await.unwrap();
}
