use super::*;
use dim_agent_capabilities::{
    host_platform::testing,
    workspace_tools::{self, WorkspaceToolsConfig},
};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupted_write_before_a_batched_turn_on_branch_return() {
    return_to_write(Return::Switch).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupted_write_before_a_batched_turn_on_reconnect() {
    return_to_write(Return::Reconnect).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn owning_history_recovers_a_write_after_its_turn_ends_on_another_branch() {
    return_to_write(Return::LateEnd).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn owning_history_cancels_a_resultless_write_only_after_return() {
    return_to_write(Return::NoResult).await;
}

enum Return {
    Switch,
    Reconnect,
    LateEnd,
    NoResult,
}

async fn start_unfinished_write(session: &Session) {
    let start = branch_events(session, "main", ..)
        .await
        .unwrap()
        .into_iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::ModelStart(start) => Some(start.clone()),
            _ => None,
        })
        .unwrap();
    session
        .line_of("main")
        .unwrap()
        .timeline()
        .append(
            EventKind::ToolUseStart(dim_agent_types::ToolUseStartData {
                turn_id: start.turn_id,
                request_id: start.request_id,
                call_id: "unfinished".into(),
                name: "write".into(),
            })
            .into(),
        )
        .unwrap();
}

async fn select_child(peer: &mut Peer, server: &RunningServer, relay: Relay) -> Relay {
    let relay = Relay::listen(server, relay._dir, relay.listener, false);
    peer.wait_update(|u| {
        u["sessionUpdate"] == "notice"
            && u["title"]
                .as_str()
                .is_some_and(|s| s.contains("Reload this session"))
    })
    .await;
    peer.ok("session/list", json!({})).await;
    relay
}

async fn return_to_write(path: Return) {
    let reconnect = matches!(path, Return::Reconnect);
    let partial = matches!(path, Return::NoResult);
    let late = partial || matches!(path, Return::LateEnd);
    let store = crate::deletion::Store::new();
    let work = store.0.join("work");
    std::fs::create_dir(&work).unwrap();
    let socket = private_temp_dir("acp-write-");
    let (tx, mut calls) = mpsc::unbounded_channel();
    let model = Arc::new(Model(tx, AtomicBool::new(false)));
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install(&mut builder);
    defaults::mock_model_hosts_with_model(&mut builder, HistoryRenderer::default(), model.clone());
    builder.process_value(Arc::new(testing::platform(&work)));
    workspace_tools::install(
        &mut builder,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: store.0.join("outputs"),
        },
    );
    let server = serve(
        builder,
        ServerConfig {
            unix_path: Some(socket.path().join("server.sock")),
            ..store.config()
        },
    )
    .await
    .unwrap();
    let mut native = Client::new_version(&server, true, 3).await;
    let created = native
        .rpc(
            "session.create",
            json!({"cwd":work,"tools":["write","branch"],
        "permissionPolicy":{"preset":"full-access"}}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    assert_ok(&native.rpc("session.attach", json!({"sessionId":id})).await);
    let session = server.agent().unwrap().get_session(id).unwrap();
    let created = native
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main",
        "at":session.sequence("main").unwrap(),"prompt":"branch"}),
        )
        .await;
    assert_ok(&created);
    let child = created["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    let (mut peer, mut relay) = Relay::open(&server, false).await;
    peer.ok("session/resume", json!({"sessionId":id,"cwd":work}))
        .await;
    let submit = |text: &str| json!({"sessionId":id,"branchId":"main","text":text});
    model.1.store(partial, Ordering::SeqCst);
    let mut gate =
        dim_app_server::storage::timeline_testing::hold_publication(id, "main", "step/tool-result");
    assert_ok(
        &native
            .rpc(
                "session.submit",
                submit(r#"tool:write {"path":"note","content":"saved\n"}"#),
            )
            .await,
    );
    let blocked = if partial {
        let reply = settled("open model request", calls.recv()).await.unwrap();
        start_unfinished_write(&session).await;
        Some(reply)
    } else {
        None
    };
    peer.wait_update(|u| u["name"] == "write").await;
    let card = peer.updates.last().unwrap()["toolCallId"].clone();
    if !partial {
        settled("write result", gate.arrived()).await;
    }
    relay.forward.abort();
    assert!((&mut relay.forward).await.unwrap_err().is_cancelled());
    model.1.store(late, Ordering::SeqCst);
    gate.release();
    if !late {
        session.idle("main").await.unwrap();
    }
    let target = |branch: &str| json!({"sessionId":id,"branchId":branch});
    assert_ok(
        &native
            .rpc("session.branch_set_default", target(child))
            .await,
    );
    if late {
        let reply = if partial {
            None
        } else {
            Some(settled("model after write", calls.recv()).await.unwrap())
        };
        relay = select_child(&mut peer, &server, relay).await;
        if let Some(reply) = reply {
            reply.send(Ok(())).unwrap();
        } else {
            let turn = session.state("main").unwrap().turn_id.unwrap();
            assert_ok(
                &native
                    .rpc(
                        "session.stop",
                        json!({"sessionId":id,"branchId":"main","turnId":turn,"reason":"stop"}),
                    )
                    .await,
            );
        }
        settled("old turn end", session.idle("main")).await.unwrap();
        if let Some(reply) = blocked {
            assert!(reply.is_closed());
        }
    }
    if partial {
        assert!(
            !branch_events(&session, "main", ..)
                .await
                .unwrap()
                .iter()
                .any(|event| matches!(event.kind, EventKind::ToolResult(_)))
        );
    } else {
        assert_eq!(
            std::fs::read_to_string(work.join("note")).unwrap(),
            "saved\n"
        );
    }
    let terminal = |u: &Value| {
        u["toolCallId"] == card
            && matches!(
                u["status"].as_str(),
                Some("failed" | "completed" | "cancelled")
            )
    };
    let next = if late {
        peer.ok("session/list", json!({})).await;
        assert!(!peer.updates.iter().any(terminal), "{:?}", peer.updates);
        None
    } else {
        model.1.store(true, Ordering::SeqCst);
        let through = session.idle("main").await.unwrap();
        assert!(crate::host_config::prepared(&session, "main", through).await);
        let next = settled("next model call", calls.recv()).await.unwrap();
        let current = native.rpc("session.turn.get", target("main")).await;
        assert_ok(&current);
        let start = &current["result"]["turn"]["sequence"];
        let rejected = native
            .rpc(
                "session.history",
                json!({"sessionId":id,"branchId":"main",
        "after":0,"through":start}),
            )
            .await;
        assert_eq!(rejected["error"]["code"], -32602, "{current} {rejected}");
        relay = select_child(&mut peer, &server, relay).await;
        Some(next)
    };
    peer.updates.retain(|u| u["toolCallId"] == card);
    if reconnect {
        relay.forward.abort();
        assert!((&mut relay.forward).await.unwrap_err().is_cancelled());
    }
    assert_ok(
        &native
            .rpc("session.branch_set_default", target("main"))
            .await,
    );
    if reconnect {
        relay = Relay::listen(&server, relay._dir, relay.listener, false);
    }
    if let Some(next) = next {
        peer.wait_update(|u| u["state"] == "running").await;
        next.send(Ok(())).unwrap();
        peer.ended(1).await;
    } else {
        peer.wait_update(terminal).await;
    }
    peer.ok("session/list", json!({})).await;
    let results: Vec<_> = peer.updates.iter().filter(|u| terminal(u)).collect();
    assert_eq!(results.len(), 1, "{:?}", peer.updates);
    if partial {
        assert_eq!(results[0]["status"], "cancelled");
    } else {
        assert_eq!(results[0]["status"], "completed");
        let diff = &results[0]["content"][1];
        assert_eq!(diff["type"], "diff");
        assert_eq!(
            diff["changes"],
            json!([{"path":work.join("note"),"operation":"add"}])
        );
        assert!(
            diff["patch"]["text"]
                .as_str()
                .unwrap()
                .ends_with("+saved\n")
        );
    }
    peer.finish().await;
    relay.forward.await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
}
