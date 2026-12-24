use super::*;
use dim_agent_capabilities::host_config::{Patch, UpdateError, get, update};
use dim_app_server::storage::timeline_testing::hold_publication;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordinary_turns_follow_the_allocation_order_of_unpublished_root_writes() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd":store.0,"tools":["echo"],"systemPrompt":"BASE","appendSystemPrompt":"OLD"
            }),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    let session = agent.get_session(id).unwrap();
    let root = session.line("main").unwrap();
    let mut applied = hold_publication(id, "main", "input/applied");
    let mut writing = hold_publication(id, "main", "host-config/updated");
    let input = client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":"first"}),
        )
        .await;
    settled("the input is queued for publication", applied.arrived()).await;
    let initial = get(&session).unwrap();
    let patch = update(
        &session,
        initial.clone(),
        0,
        Patch {
            tools: Some(vec!["wait".into()]),
            append_system_prompt: Some("NEW".into()),
            ..Default::default()
        },
    );
    tokio::pin!(patch);
    assert!(futures_util::poll!(&mut patch).is_pending());
    let competing = update(
        &session,
        initial,
        0,
        Patch {
            tools: Some(vec![]),
            ..Default::default()
        },
    );
    tokio::pin!(competing);
    assert!(futures_util::poll!(&mut competing).is_pending());
    let allocated = root.timeline().committed();
    applied.release();
    settled(
        "the host change is waiting for publication",
        writing.arrived(),
    )
    .await;
    settled(
        "ordinary turn start was allocated behind the change",
        async {
            while root.timeline().committed() <= allocated {
                tokio::task::yield_now().await;
            }
        },
    )
    .await;
    assert_eq!(get(&session).unwrap().version, 0);
    writing.release();
    let next = settled("the update is consumed", patch).await.unwrap();
    assert_eq!(next.version, allocated);
    let loser = settled("the competing update sees the winner", competing).await;
    assert!(matches!(loser, Err(UpdateError::Conflict { current }) if current == next.version));
    assert_ok(&client.response(input).await);
    session.idle("main").await.unwrap();
    let state = root.get::<PromptSnapshot>().unwrap();
    assert_eq!(state.system, "BASE\n\nNEW");
    assert_eq!(state.configuration.unwrap().tools.unwrap()[0].name, "wait");
    let history = chain_events(&session, "main", ..).await.unwrap();
    let position = |name: &str| {
        history
            .iter()
            .find(|event| event.kind.key() == name)
            .unwrap()
            .sequence
    };
    assert!(position("host-config/updated") < position("turn/start"));
    assert!(position("turn/start") < position("host-config/adopted"));
    assert_eq!(
        history
            .iter()
            .filter(|e| e.kind.key() == "host-config/updated")
            .count(),
        1
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn closing_a_session_during_a_host_write_rejects_both_waiters() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let id = deletion::session(&mut client).await;
    let session = agent.get_session(&id).unwrap();
    let mut writing = hold_publication(&id, "main", "host-config/updated");
    let initial = get(&session).unwrap();
    let first = update(
        &session,
        initial.clone(),
        0,
        dim_agent_capabilities::host_config::Patch {
            tools: Some(vec!["echo".into()]),
            ..Default::default()
        },
    );
    tokio::pin!(first);
    assert!(futures_util::poll!(&mut first).is_pending());
    settled("the host write is blocked", writing.arrived()).await;
    let other = update(
        &session,
        initial,
        0,
        Patch {
            tools: Some(vec![]),
            ..Default::default()
        },
    );
    tokio::pin!(other);
    assert!(futures_util::poll!(&mut other).is_pending());
    let closing = tokio::spawn({
        let session = session.clone();
        async move { session.close().await }
    });
    settled("the session is closing", async {
        while !session.is_closing() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    writing.release();
    for result in [first.await, other.await] {
        assert!(
            matches!(
                result,
                Err(UpdateError::Runtime(
                    dim_agent_runtime::AgentError::Closed(_)
                        | dim_agent_runtime::AgentError::Reloading(_)
                ))
            ),
            "{result:?}"
        );
    }
    settled("the session closed", closing)
        .await
        .unwrap()
        .unwrap();
    assert!(get(&session).is_err());
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rebuilding_root_rejects_writes_until_the_previous_publication_is_consumed() {
    use dim_agent_capabilities::prompt::testing::hold_host_restore;

    let store = Store::new();
    let tools = ToolReload::default();
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    tools.install(&mut builder, Arc::new(MockTools));
    let socket = private_temp_dir("dh-");
    let server = serve(
        builder,
        ServerConfig {
            unix_path: Some(socket.path().join("ipc/server.sock")),
            ..store.config()
        },
    )
    .await
    .unwrap();
    let mut client = Client::new_version(&server, false, 3).await;
    let id = deletion::session(&mut client).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    let initial = get(&session).unwrap();
    let mut writing = hold_publication(&id, "main", "host-config/updated");
    let first = update(
        &session,
        initial.clone(),
        0,
        dim_agent_capabilities::host_config::Patch {
            tools: Some(vec!["echo".into()]),
            ..Default::default()
        },
    );
    tokio::pin!(first);
    assert!(futures_util::poll!(&mut first).is_pending());
    settled("the update is in storage", writing.arrived()).await;
    let gate = tools.hold_next();
    let restart = tokio::spawn(async move { tools.restart().await });
    settled("the binding generation ended", async {
        while get(&session).is_ok() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let mut held = hold_host_restore(&id, "main");
    writing.release();
    assert!(matches!(
        settled("the interrupted writer returned", first).await,
        Err(UpdateError::Runtime(_))
    ));
    gate.notify_one();
    settled(
        "the host configuration cutoff has been read",
        held.arrived(),
    )
    .await;
    assert!(get(&session).is_err());
    let rejected = update(
        &session,
        initial,
        0,
        dim_agent_capabilities::host_config::Patch {
            tools: Some(vec![]),
            ..Default::default()
        },
    )
    .await;
    assert!(
        matches!(rejected, Err(UpdateError::Runtime(_))),
        "{rejected:?}"
    );
    held.release();
    settled("the owner restarted", restart).await.unwrap();
    let restored = settled("the new binding is ready", async {
        loop {
            if let Ok(state) = get(&session) {
                break state;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(restored.version > 0);
    assert_eq!(restored.settings.tools.as_ref().unwrap(), &["echo"]);
    let version = restored.version;
    let changed = settled(
        "a later write can make progress",
        update(
            &session,
            restored,
            version,
            dim_agent_capabilities::host_config::Patch {
                tools: Some(vec![]),
                ..Default::default()
            },
        ),
    )
    .await
    .unwrap();
    assert!(changed.version > version);
    deletion::turn(&mut client, &id, "after reload").await;
    let history = chain_events(&session, "main", ..).await.unwrap();
    assert_eq!(
        history
            .iter()
            .filter(|event| event.kind.key() == "host-config/updated")
            .count(),
        2
    );
    assert_eq!(get(&session).unwrap().version, changed.version);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_binding_reload_rejects_instruction_changes_before_they_commit() {
    use dim_agent_capabilities::prompt::testing::hold_host_restore;
    use dim_agent_runtime::InstructionMode;

    let store = Store::new();
    let tools = ToolReload::default();
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    tools.install(&mut builder, Arc::new(MockTools));
    let socket = private_temp_dir("dh-");
    let server = serve(
        builder,
        ServerConfig {
            unix_path: Some(socket.path().join("ipc/server.sock")),
            ..store.config()
        },
    )
    .await
    .unwrap();
    let mut client = Client::new_version(&server, false, 3).await;
    let id = deletion::session(&mut client).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    let initial = get(&session).unwrap();
    let gate = tools.hold_next();
    let restart = tokio::spawn(async move { tools.restart().await });
    settled("the binding generation ended", async {
        while get(&session).is_ok() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let mut held = hold_host_restore(&id, "main");
    let rejected = update(
        &session,
        initial,
        0,
        dim_agent_capabilities::host_config::Patch {
            project_instructions: Some(InstructionMode::Off),
            ..Default::default()
        },
    )
    .await;
    assert!(
        matches!(rejected, Err(UpdateError::Runtime(_))),
        "{rejected:?}"
    );
    gate.notify_one();
    settled(
        "the host configuration cutoff has been read",
        held.arrived(),
    )
    .await;
    held.release();
    settled("the owner restarted", restart).await.unwrap();
    let restored = settled("the new binding is ready", async {
        loop {
            if let Ok(state) = get(&session) {
                break state;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert_eq!(restored.settings.project_instructions, None);
    assert_eq!(restored.version, 0);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_turn_pins_its_version_before_preparation_and_repairs_early_branches() {
    use dim_agent_capabilities::prompt::testing::hold_first_preparation;
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let reply = client.rpc("session.create", json!({
        "cwd":store.0,"tools":["branch","echo"],"systemPrompt":"BASE","appendSystemPrompt":"OLD"
    })).await;
    assert_ok(&reply);
    let id = reply["result"]["sessionId"].as_str().unwrap();
    let session = agent.get_session(id).unwrap();
    let root = session.line("main").unwrap();
    let history = chain_events(&session, "main", ..).await.unwrap();
    let boundary = history
        .iter()
        .find(|entry| entry.kind.key() == "host-config/created")
        .unwrap()
        .sequence;
    let first = update(
        &session,
        get(&session).unwrap(),
        0,
        Patch {
            append_system_prompt: Some("FIRST".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut held = hold_first_preparation(id, "main");
    let submit = client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":"pin"}),
        )
        .await;
    settled("the first preparation is held", held.arrived()).await;
    let version = first.version;
    let second = update(
        &session,
        first,
        version,
        Patch {
            append_system_prompt: Some("NEXT".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(root.get::<PromptSnapshot>().unwrap().system, "BASE\n\nOLD");
    held.release();
    assert_ok(&client.response(submit).await);
    session.idle("main").await.unwrap();
    assert_eq!(
        root.get::<PromptSnapshot>().unwrap().system,
        "BASE\n\nFIRST"
    );
    let mut branches = Vec::new();
    for at in [0, boundary - 1, boundary] {
        let reply = client
            .rpc(
                "session.branch_create",
                json!({
                    "sessionId":id,"parentBranchId":"main","at":at,"prompt":"early"
                }),
            )
            .await;
        assert_ok(&reply);
        let child = reply["result"]["branch"]["branchId"]
            .as_str()
            .unwrap()
            .to_owned();
        session.idle(&child).await.unwrap();
        assert_eq!(
            session
                .line(&child)
                .unwrap()
                .get::<PromptSnapshot>()
                .unwrap()
                .system,
            "BASE\n\nNEXT",
            "cut {at}"
        );
        branches.push(child);
    }
    let version = second.version;
    update(
        &session,
        second,
        version,
        Patch {
            append_system_prompt: Some(String::new()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    for branch in branches {
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({"sessionId":id,"branchId":branch,"text":"clear"}),
                )
                .await,
        );
        session.idle(&branch).await.unwrap();
        assert_eq!(
            session
                .line(&branch)
                .unwrap()
                .get::<PromptSnapshot>()
                .unwrap()
                .system,
            "BASE"
        );
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_child_adopts_the_last_publication_after_its_root_closes() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("session.create", create(json!(["branch", "wait"])))
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let root = session.line("main").unwrap();
    let branch = client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId":id,"parentBranchId":"main","at":root.sequence(),"prompt":"before"
            }),
        )
        .await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    update(
        &session,
        get(&session).unwrap(),
        0,
        Patch {
            tools: Some(vec!["echo".into()]),
            append_system_prompt: Some("FINAL_APPEND".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    root.close().await.unwrap();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId":id,"branchId":child,"text":"after"
                }),
            )
            .await,
    );
    session.idle(child).await.unwrap();
    let adopted = session
        .line(child)
        .unwrap()
        .get::<PromptSnapshot>()
        .unwrap();
    assert!(adopted.system.ends_with("FINAL_APPEND"));
    let tools = adopted.configuration.unwrap().tools.unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "echo");
    server.shutdown();
    server.join().await.unwrap();
}
