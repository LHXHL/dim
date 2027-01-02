use super::*;

async fn connect(server: &RunningServer, v2: bool) -> Peer {
    initialize_archive(Peer::connect(server).await, v2).await
}

async fn initialize_archive(mut peer: Peer, v2: bool) -> Peer {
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
    std::fs::create_dir_all(store.0.join("scheduler")).unwrap();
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
    let write = |body: Option<&str>| {
        let mut db = store.connection();
        let tx = db.transaction().unwrap();
        tx.execute_batch(
            r#"INSERT OR IGNORE INTO plugin_records VALUES
                ('scheduler','',1,''),
                ('scheduler','config',1,'{"max_concurrent_runs":4,"order":[]}');
               UPDATE plugin_records SET revision=revision+1 WHERE store='scheduler' AND key='';
               DELETE FROM plugin_records WHERE store='scheduler' AND key='loop/broken';"#,
        )
        .unwrap();
        if let Some(body) = body {
            tx.execute(
                "INSERT INTO plugin_records SELECT store,'loop/broken',revision,?1
                 FROM plugin_records WHERE store='scheduler' AND key=''",
                [body],
            )
            .unwrap();
        }
        tx.commit().unwrap();
    };
    write(Some("private-invalid-record"));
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
    let bad = r#"{"record":"private-invalid-record","claim":null}"#;
    for v2 in [false, true] {
        write(None);
        let mut peer = connect(&server, v2).await;
        let opened = peer
            .ok("session/new", json!({"cwd":store.0,"mcpServers":[]}))
            .await;
        let target = json!({"sessionId":opened["sessionId"]});
        write(Some(bad));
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
        write(None);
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

async fn legacy_report_peer(server: &RunningServer, v2: bool) -> Peer {
    let socket = UnixStream::connect(server.unix_path.as_ref().unwrap())
        .await
        .unwrap();
    let (read, write) = socket.into_split();
    let mut native = dim_client::Client::from_io(
        read,
        write,
        dim_client::HandshakeConfig {
            profile: None,
            client_kind: "other",
            client_name: "AcpGateway",
            protocol_version: 3,
        },
    );
    let id = native
        .greet_with_features(dim_acp::NATIVE_FEATURES)
        .await
        .unwrap();
    let mut hello = native.response(id).await.unwrap();
    hello["features"]
        .as_array_mut()
        .unwrap()
        .retain(|f| f != "session.collaboration.cancel.appendReportFor");
    native.complete_hello(hello).unwrap();
    initialize_archive(Peer::mount(native, None).await, v2).await
}

async fn archive_member_report(v2: bool, mode: dim_agent_types::InputMode) {
    let append = mode == dim_agent_types::InputMode::Append;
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
    let mut peer = if append {
        connect(&server, v2).await
    } else {
        legacy_report_peer(&server, v2).await
    };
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
    if append {
        use crate::collaboration::{fact, report};
        let applied = fact(&session, "cancellation report appended", |events| {
            let input = events.iter().find(|e| {
                e.sequence > before
                    && matches!(&e.kind, EventKind::InputMessage(d) if report(d).is_some())
            })?;
            events
                .iter()
                .find(|e| matches!(&e.kind, EventKind::InputApplied(d) if d.input_id == input.id))
                .map(|e| e.sequence)
        })
        .await;
        let mut progress = session.dispatch_watch("main").unwrap();
        settled(
            "report dispatched",
            progress.wait_for(|d| d.sequence >= applied),
        )
        .await
        .unwrap();
        assert!(calls.try_recv().is_err());
    } else {
        let call = settled("report wakes the leader", calls.recv())
            .await
            .unwrap();
        call.send(Ok(())).unwrap();
    }
    session.idle("main").await.unwrap();
    let reply = peer.reply(archive).await;
    assert_eq!(reply["result"], json!({}), "{reply}");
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
                d.mode == Some(mode)
                    && matches!(
                        d.blocks.as_slice(), [dim_agent_types::InputBlock::Raw{text,..}]
                        if text.contains(&results[0].id)
                    )
            })
            .collect();
        assert_eq!(reports.len(), 1);
        if append {
            assert!(!events.iter().any(|e| e.sequence > before
                && matches!(e.kind, EventKind::TurnStart(_) | EventKind::ModelStart(_))));
            assert!(calls.try_recv().is_err());
        } else {
            assert!(events.iter().any(|e| e.sequence > reports[0].sequence
                && matches!(
                    &e.kind, EventKind::TurnEnd(d)
                    if matches!(d.outcome, dim_agent_types::TurnOutcome::Completed{..})
                )));
        }
    }
    drop(client);
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn archive_v1_allows_the_turn_started_by_a_member_report_to_finish() {
    archive_member_report(false, dim_agent_types::InputMode::Steer).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn archive_v2_allows_the_turn_started_by_a_member_report_to_finish() {
    archive_member_report(true, dim_agent_types::InputMode::Steer).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn archive_v2_appends_the_cancelled_member_report_without_starting_a_turn() {
    archive_member_report(true, dim_agent_types::InputMode::Append).await;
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

async fn waiting_loop(
    native: &mut Client,
    server: &RunningServer,
    cwd: &std::path::Path,
) -> String {
    let created = native
        .rpc(
            "session.create",
            json!({"cwd":cwd,"interactive":true,"origin":"acp",
        "tools":["exec","agent","loop"],"permissionPolicy":{"preset":"full-access"}}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    let sid = json!({"sessionId":id});
    let target = json!({"sessionId":id,"branchId":"main"});
    let session = server.agent().unwrap().get_session(id).unwrap();
    assert_ok(
        &native
            .rpc(
                "session.loop.start",
                json!({"sessionId":id,"branchId":"main","everySeconds":3600,"prompt":"round"}),
            )
            .await,
    );
    settled("next loop round scheduled", async {
        loop {
            let read = native.rpc("session.loop.list", target.clone()).await;
            assert_ok(&read);
            if read["result"]["loops"][0]["round"] == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    session.idle("main").await.unwrap();
    assert_ok(&native.rpc("session.detach", sid).await);
    settled("no subscribers", async {
        while server.uses(id) != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    id.to_owned()
}

async fn archive_server(store: &crate::deletion::Store) -> RunningServer {
    use dim_agent_capabilities::{
        model_provider::ModelProviderPlugin, workspace_tools::WorkspaceToolsConfig,
    };
    let socket = private_temp_dir("archive-");
    let home = store.0.join("home");
    std::fs::create_dir_all(home.join(dim_agent_scheduler::LOOPS_FILE).parent().unwrap()).unwrap();
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_local_execution(
        &mut builder,
        ModelProviderPlugin::new,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: store.0.join("outputs"),
        },
        Default::default(),
    );
    defaults::mock_model_hosts(&mut builder);
    dim_app_server::permissions::rules::install(&mut builder);
    dim_app_server::collaboration::install(&mut builder);
    dim_modality::install(&mut builder);
    dim_agent_scheduler::install(&mut builder);
    dim_goal::install(&mut builder);
    builder
        .require_part(dim_goal::SESSION_PART)
        .require_part(dim_goal::BRANCH_PART);
    let server = serve(
        builder,
        ServerConfig {
            product_home: Some(home),
            session_defaults: dim_agent_runtime::SessionConfig {
                tools: Some(vec!["exec".into()]),
                ..Default::default()
            },
            unix_path: Some(socket.path().join("server.sock")),
            ..store.config()
        },
    )
    .await
    .unwrap();
    hold_temp_dir(socket);
    server
}

async fn new_archive_server(store: &crate::deletion::Store) -> (RunningServer, Client) {
    let server = archive_server(store).await;
    let mut native = Client::new_version(&server, false, 3).await;
    let provider = add_plain_model(&mut native, "fixture").await;
    assert_ok(
        &native
            .rpc(
                "provider.select",
                json!({"providerId":provider,"modelId":"fixture"}),
            )
            .await,
    );
    assert_ok(&native.rpc("loop.list", json!({})).await);
    (server, native)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_use_output_reads_start_only_the_requested_branch() {
    let store = crate::deletion::Store::new();
    let (server, mut client) = new_archive_server(&store).await;
    let opened = client
        .rpc("session.create", json!({"cwd":store.0,"tools":[]}))
        .await;
    let id = opened["result"]["sessionId"].as_str().unwrap();
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    crate::first_use::seed(store.database(), id, 3, vec![]).await;
    let server = archive_server(&store).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    let session = server.agent().unwrap().get_session(id).unwrap();
    for (i, method) in [(2, "session.exec.output"), (1, "session.exec.output.page")] {
        crate::first_use::sleeping(&session, i + 1);
        let branch = format!("idle-{i}");
        let reply = client
            .rpc(
                method,
                json!({"sessionId":id,"branchId":branch,"taskId":"absent"}),
            )
            .await;
        assert_eq!(
            reply["error"]["data"]["appError"], "exec_task_unknown",
            "{reply}"
        );
        assert!(session.line(&branch).is_ok(), "{method}");
    }
    crate::first_use::sleeping(&session, 1);
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

async fn first_use_shutdown(v2: bool, method: &str, unreadable: bool) {
    use crate::first_use::{seed, sleeping};
    let store = crate::deletion::Store::new();
    let (server, native) = new_archive_server(&store).await;
    let mut peer = connect(&server, v2).await;
    let opened = peer
        .ok("session/new", json!({"cwd":store.0,"mcpServers":[]}))
        .await;
    let id = opened["sessionId"].as_str().unwrap();
    peer.finish().await;
    drop(native);
    server.shutdown();
    server.join().await.unwrap();
    let count = if unreadable { 1 } else { 80 };
    seed(store.database(), id, count, vec![]).await;
    let server = archive_server(&store).await;
    let mut peer = connect(&server, v2).await;
    let resume = if v2 {
        json!({"sessionId":id,"cwd":store.0,"replayFrom":{"type":"start"}})
    } else {
        json!({"sessionId":id,"cwd":store.0,"mcpServers":[]})
    };
    peer.ok("session/resume", resume).await;
    let loaded = server.agent().unwrap().get_session(id).unwrap();
    sleeping(&loaded, count);
    if unreadable {
        assert_eq!(store.connection().execute(
            "UPDATE timeline_events SET body='broken' WHERE session_id=?1 AND branch_id='idle-0' AND sequence=1",
            [id],
        ).unwrap(), 1);
        assert!(loaded.ensure_line("idle-0").await.is_err());
        sleeping(&loaded, count);
    }
    peer.ok(method, json!({"sessionId":id})).await;
    sleeping(&loaded, count);
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
    let unchanged: i64 = store.connection().query_row(
        "SELECT count(*) FROM timeline_branches WHERE session_id=?1 AND branch_id LIKE 'idle-%' AND sequence=3",
        [id],
        |row| row.get(0),
    ).unwrap();
    assert_eq!(unchanged, count as i64);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_use_close_v1() {
    first_use_shutdown(false, "session/close", false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_use_close_v2() {
    first_use_shutdown(true, "session/close", false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_use_close_unreadable() {
    first_use_shutdown(true, "session/close", true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_use_archive_v1() {
    first_use_shutdown(false, "session/archive", false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_use_archive_v2() {
    first_use_shutdown(true, "session/archive", false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_use_archive_unreadable() {
    first_use_shutdown(true, "session/archive", true).await;
}

async fn archive_workload(v2: bool) {
    use dim_agent_types::CollaborationOutcome;
    let store = crate::deletion::Store::new();
    let (server, mut native) = new_archive_server(&store).await;
    let mut peer = connect(&server, v2).await;
    let deleted = waiting_loop(&mut native, &server, &store.0).await;
    let removed = json!({"sessionId":deleted});
    let mut other = Client::new_version(&server, false, 3).await;
    assert_ok(&other.rpc("session.delete", removed.clone()).await);
    drop(other);
    let all = peer.ok("session/list", json!({"archived":"include"})).await;
    assert_eq!(all["sessions"], json!([]));
    for method in ["session/archive", "session/archive", "session/unarchive"] {
        peer.error(method, removed.clone(), -32002).await;
    }
    let id = waiting_loop(&mut native, &server, &store.0).await;
    let id = id.as_str();
    let sid = json!({"sessionId":id});
    let target = json!({"sessionId":id,"branchId":"main"});
    let session = server.agent().unwrap().get_session(id).unwrap();
    let busy = peer.error("session/archive", sid.clone(), -32001).await;
    assert_eq!(busy["nativeAppError"], "session_active");
    assert_ok(&native.rpc("session.attach", sid.clone()).await);
    crate::deletion::turn(
        &mut native,
        id,
        r#"tool:exec {"command":"mkfifo task && cat task","runInBackground":true,"timeoutMs":-1}"#,
    )
    .await;
    let tasks = native.rpc("session.exec.pending", target.clone()).await;
    assert!(tasks["result"]["tasks"][0]["taskId"].is_string(), "{tasks}");
    let agents = native.rpc("agent.list", json!({})).await;
    let delegate = json!({"action":"request","agentId":agents["result"][0]["agentId"],
        "prompt":r#"tool:exec {"command":"mkfifo member && cat member","timeoutMs":600000}"#});
    crate::deletion::turn(&mut native, id, &format!("tool:agent {delegate}")).await;
    let pending = native
        .rpc("session.collaboration.pending", target.clone())
        .await;
    let member = pending["result"]["requests"][0]["delivery"]["session_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{pending}"));
    let child = server.agent().unwrap().get_session(member).unwrap();
    let fifo = store.0.join("member");
    tokio::select! {
        () = settled("member command created its FIFO", async {
            while !fifo.exists() {
                tokio::task::yield_now().await;
            }
        }) => {}
        ended = child.idle("main") => {
            let events = branch_events(&child, "main", ..).await.unwrap();
            let result = events.iter().rev().find(|e| matches!(e.kind, EventKind::ToolResult(_)));
            panic!("member finished before creating its FIFO: {ended:?}, {result:?}");
        }
    }
    let policy = native.rpc("session.permission.get", target.clone()).await;
    assert_ok(
        &native
            .rpc(
                "session.permission.update",
                json!({"sessionId":id,"branchId":"main",
        "expectedVersion":policy["result"]["version"],"policy":{"preset":"workspace-write"}}),
            )
            .await,
    );
    peer.ok(
        "session/resume",
        json!({"sessionId":id,"cwd":store.0,"mcpServers":[]}),
    )
    .await;
    async fn interaction(peer: &mut Peer, method: &str) -> Value {
        loop {
            let frame = peer.read().await;
            if frame["method"] == method {
                return frame;
            }
            peer.update(frame);
        }
    }
    for shared in [true, false] {
        let text = format!("tool:exec {}", json!({"command":format!("echo {shared}")}));
        assert_ok(
            &native
                .rpc(
                    "session.submit",
                    json!({"sessionId":id,"branchId":"main","text":text}),
                )
                .await,
        );
        let approval = tokio::select! {
            request = native.notice("approval.request") => request,
            idle = session.idle("main") => panic!(
                "no approval for {text}: {idle:?}, {:?}, recent notices: {:?}",
                session.state("main"),
                &native.notices[native.notices.len().saturating_sub(4)..],
            ),
        };
        let permission = interaction(&mut peer, "session/request_permission").await;
        let queued = native
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","mode":"queue","text":"later"}),
            )
            .await;
        assert_ok(&queued);
        let input = &queued["result"]["event"]["id"];
        let archive = if shared {
            assert_ok(
                &native
                    .rpc(
                        "session.goal.set",
                        json!({"sessionId":id,"branchId":"main","objective":"keep going"}),
                    )
                    .await,
            );
            let before = session.sequence("main").unwrap();
            peer.error("session/archive", sid.clone(), -32001).await;
            assert!(session.state("main").unwrap().running);
            let events = branch_events(&session, "main", ..).await.unwrap();
            assert!(
                !events
                    .iter()
                    .any(|e| e.sequence > before && matches!(e.kind, EventKind::StopInterrupt(_)))
            );
            let goal = native.rpc("session.goal.get", target.clone()).await;
            assert_eq!(goal["result"]["goal"]["status"]["kind"], "active", "{goal}");
            let loops = native.rpc("session.loop.list", target.clone()).await;
            assert_eq!(loops["result"]["loops"][0]["state"], "running");
            let queue = native.rpc("session.input.pending", target.clone()).await;
            assert!(
                queue["result"]["inputs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|i| i["inputId"] == *input && i["applied"] == false),
                "{queue}"
            );
            assert_ok(&native.rpc("session.goal.pause", target.clone()).await);
            assert_ok(
                &native
                    .rpc(
                        "approval.respond",
                        json!({
                            "sessionId":id, "branchId":"main",
                            "requestId":approval["params"]["requestId"],"decision":"deny"
                        }),
                    )
                    .await,
            );
            session.idle("main").await.unwrap();
            None
        } else {
            assert_ok(&native.rpc("session.detach", sid.clone()).await);
            let events = branch_events(&child, "main", ..).await.unwrap();
            assert!(
                !events
                    .iter()
                    .any(|e| matches!(e.kind, EventKind::StopInterrupt(_))),
                "member interrupted before exclusive archive"
            );
            let state = child.state("main").unwrap();
            assert!(state.running && !state.stopping, "{state:?}");
            Some(peer.send("session/archive", sid.clone()).await)
        };
        let withdrawn = interaction(&mut peer, "$/cancel_request").await;
        assert_eq!(withdrawn["params"]["requestId"], permission["id"]);
        if let Some(archive) = archive {
            assert_eq!(peer.reply(archive).await["result"], json!({}));
            let events = branch_events(&session, "main", ..).await.unwrap();
            assert_eq!(
                events
                    .iter()
                    .filter(
                        |e| matches!(&e.kind,EventKind::InputDeleted(data) if data.input_id==*input)
                    )
                    .count(),
                1
            );
            assert_eq!(events.iter().filter(|e| matches!(&e.kind,EventKind::ApprovalCancelled(data) if data.approval_id==approval["params"]["requestId"])).count(),1);
            assert_eq!(events.iter().filter(|e| matches!(&e.kind,EventKind::TurnEnd(data) if matches!(data.outcome,dim_agent_types::TurnOutcome::Cancelled{..}))).count(),1);
            assert_ok(&native.rpc("session.attach", sid.clone()).await);
        }
    }
    let outcome = crate::collaboration::fact(&session, "member result", |events| {
        events.iter().find_map(|event| match &event.kind {
            EventKind::CollaborationResult(data) if data.session_id == member => {
                Some(data.outcome.clone())
            }
            _ => None,
        })
    })
    .await;
    assert!(
        matches!(outcome, CollaborationOutcome::Cancelled { .. }),
        "{outcome:?}"
    );
    let members = native
        .rpc("session.collaboration.pending", target.clone())
        .await;
    assert_eq!(members["result"]["requests"], json!([]));
    let tasks = native.rpc("session.exec.pending", target.clone()).await;
    assert_eq!(tasks["result"]["tasks"], json!([]));
    let loops = native.rpc("session.loop.list", target).await;
    assert_eq!(loops["result"]["loops"][0]["state"], "stopped");
    let list = peer.ok("session/list", json!({"archived":"only"})).await;
    assert_eq!(list["sessions"][0]["sessionId"], id);
    peer.finish().await;
    drop(native);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn archive_v1_checks_before_stopping_work() {
    archive_workload(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn archive_v2_checks_before_stopping_work() {
    archive_workload(true).await;
}
