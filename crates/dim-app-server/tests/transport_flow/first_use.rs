use super::deletion::Store;
use super::model_startup::reasoning_provider;
use super::*;
use dim_agent_runtime::{Session, Timeline, TimelineKey, testing::branch_events};
use dim_agent_types::{
    BranchCreateAt, BranchCreateData, BranchSource, BranchStartData, CollaborationMessageData,
    CollaborationPeerData, CollaborationRequestData, CollaborationTarget, ExtensionEvent,
    InputConsumedData, InputMessageData, InputMode,
};
use dim_app_server::storage::{SqliteStorage, SqliteTimelineStore};

pub(super) async fn seed(
    database: std::path::PathBuf,
    id: &str,
    idle: usize,
    work: Vec<(&str, EventKind)>,
) {
    let db = SqliteStorage::open(database).unwrap();
    let native = SqliteTimelineStore::new(db.clone());
    let key = |branch_id: String| TimelineKey {
        session_id: id.into(),
        branch_id,
    };
    let root = Timeline::restore(
        rutis::Ctx::root().unwrap(),
        key("main".into()),
        vec![],
        native.clone(),
    )
    .await
    .unwrap();
    for (name, task) in (0..idle).map(|i| (format!("idle-{i}"), None)).chain(
        work.into_iter()
            .map(|(name, kind)| (name.into(), Some(kind))),
    ) {
        let child = seed_child(
            &native,
            id,
            &root,
            name.clone(),
            BranchSource::User {
                operation_id: name.clone(),
            },
        )
        .await;
        if name == "paused" {
            let evaluator = seed_child(
                &native,
                id,
                &child,
                "evaluator".into(),
                BranchSource::Host {
                    operation_id: "goal:evaluate:3".into(),
                },
            )
            .await;
            evaluator.published(evaluator.committed()).await.unwrap();
        }
        if let Some(kind) = task {
            child.append(kind.into()).unwrap();
        }
        child.published(child.committed()).await.unwrap();
    }
    native.close().await.unwrap();
    db.close().await.unwrap();
}

async fn seed_child(
    native: &Arc<SqliteTimelineStore>,
    id: &str,
    parent: &Timeline,
    name: String,
    source: BranchSource,
) -> Timeline {
    let origin = if matches!(source, BranchSource::Host { .. }) {
        "host"
    } else {
        "user"
    };
    let create = parent
        .append(
            EventKind::BranchCreate(BranchCreateData {
                branch: name.clone(),
                title: None,
                prompt: name.clone(),
                at: BranchCreateAt::Create {},
                replace: false,
                creation_key: None,
                source,
            })
            .into(),
        )
        .unwrap();
    parent.published(create.sequence).await.unwrap();
    let mut ancestors = parent.ancestors();
    ancestors.push((parent.branch_id(), create.sequence));
    let child = Timeline::new(
        rutis::Ctx::root().unwrap(),
        TimelineKey {
            session_id: id.into(),
            branch_id: name.clone(),
        },
        ancestors,
        native.clone(),
    );
    child
        .append(
            EventKind::BranchStart(BranchStartData {
                parent: Some(parent.branch_id()),
                create_event: Some(create.sequence),
            })
            .into(),
        )
        .unwrap();
    let first = child
        .append(
            EventKind::InputMessage(InputMessageData {
                submission_id: (name == "idle-0")
                    .then(|| "53fd1f25-b946-4f15-91ed-9542c70a30e9".into()),
                blocks: vec![dim_agent_types::InputBlock::Raw {
                    text: format!(
                        r#"<dim-branch-line branch="{name}" parent="{}" source="{origin}">"#,
                        parent.branch_id()
                    ),
                    key: Some("branch:line".into()),
                    retire: false,
                }],
                ..InputMessageData::text(&name, Some(InputMode::Queue))
            })
            .into(),
        )
        .unwrap();
    child
        .append(
            EventKind::InputConsumed(InputConsumedData {
                input_id: first.id.clone(),
            })
            .into(),
        )
        .unwrap();
    child
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reload_paused_goal_finishes_its_evaluator() {
    let store = Store::new();
    let (id, _) = create_stored(&store).await;
    let paused = ExtensionEvent::new(
        "goal",
        "state",
        json!({
            "schema":"goal-state/v1", "operation":"pause", "objective":"finish",
            "state":{"kind":"paused","text":"user"}, "judge":"evaluator","input_id":null
        }),
    )
    .unwrap();
    seed(
        store.database(),
        &id,
        2,
        vec![("paused", EventKind::Extension(paused))],
    )
    .await;
    let (server, agent) = launch(&store).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    let loaded = agent.get_session(&id).unwrap();
    assert!(loaded.line("paused").is_ok());
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while loaded.ended_head("evaluator").is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    sleeping(&loaded, 2);
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

async fn launch(store: &Store) -> (RunningServer, dim_agent_runtime::Agent) {
    launch_with(
        Arc::new(MockTools),
        ServerConfig {
            product_home: Some(store.0.join("home")),
            ..store.config()
        },
        |builder| {
            dim_goal::install(builder);
            builder
                .require_part(dim_goal::SESSION_PART)
                .require_part(dim_goal::BRANCH_PART);
        },
    )
    .await
}

pub(super) async fn create_stored(store: &Store) -> (String, String) {
    let (server, _) = launch(store).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let provider = reasoning_provider(&mut client, "http://127.0.0.1:1/v1").await;
    assert_ok(
        &client
            .rpc(
                "provider.select",
                json!({"providerId":provider,"modelId":"alpha"}),
            )
            .await,
    );
    let opened = client
        .rpc("session.create", create(json!(["wait", "branch"])))
        .await;
    assert_ok(&opened);
    let id = opened["result"]["sessionId"].as_str().unwrap().to_owned();
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    (id, provider)
}

pub(super) fn sleeping(session: &Session, count: usize) {
    for i in 0..count {
        let id = format!("idle-{i}");
        assert!(
            matches!(
                session.line(&id),
                Err(dim_agent_runtime::AgentError::Reloading(_))
            ),
            "{id} should remain unstarted"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_leaves_a_stored_branch_at_its_original_head() {
    let store = Store::new();
    let (id, _) = create_stored(&store).await;
    seed(store.database(), &id, 1, vec![]).await;
    let (server, agent) = launch(&store).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    let session = agent.get_session(&id).unwrap();
    let mut target = json!({"sessionId":id,"branchId":"idle-0"});
    for result in [json!({"sequence":3}), json!({"stopped":false})] {
        let reply = client.rpc("session.stop", target.clone()).await;
        assert_eq!(reply["result"], result, "{reply}");
        sleeping(&session, 1);
        target["turnId"] = json!("no-such-turn");
    }
    let tree = dim_agent_capabilities::timeline_tree::session_tree(&session).unwrap();
    assert_eq!(tree.line("idle-0".into()).unwrap().head, 3);
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_waits_for_the_branch_already_resuming() {
    let store = Store::new();
    let (id, _) = create_stored(&store).await;
    seed(store.database(), &id, 1, vec![]).await;
    let (server, agent) = launch(&store).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    let session = agent.get_session(&id).unwrap();
    let mut held = dim_agent_capabilities::prompt::testing::hold_rebuild(&id, "idle-0");
    let start = tokio::spawn({
        let session = session.clone();
        async move { session.ensure_line("idle-0").await.unwrap() }
    });
    settled("stored branch rebuilding", held.arrived()).await;
    let stop = client.rpc("session.stop", json!({"sessionId":id,"branchId":"idle-0"}));
    tokio::pin!(stop);
    assert!(
        tokio::time::timeout(Duration::from_millis(150), &mut stop)
            .await
            .is_err()
    );
    held.release();
    let line = start.await.unwrap();
    let reply = stop.await;
    assert_eq!(reply["result"]["sequence"], line.sequence(), "{reply}");
    assert!(
        branch_events(&session, "idle-0", 4..)
            .await
            .unwrap()
            .iter()
            .any(|event| matches!(event.kind, EventKind::StopInterrupt(_)))
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reload_goal() {
    reload_work("goal").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reload_request() {
    reload_work("request").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reload_cancel() {
    reload_work("cancel").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reload_close() {
    reload_work("close").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reload_message() {
    reload_work("message").await;
}

async fn reload_work(branch: &str) {
    let store = Store::new();
    let (id, _) = create_stored(&store).await;
    let peer = CollaborationPeerData {
        turn_id: "turn".into(),
        request_id: "request".into(),
        call_id: "call".into(),
        agent_id: "agent".into(),
        session_id: "member".into(),
    };
    let goal = ExtensionEvent::new(
        "goal",
        "state",
        json!({
            "schema":"goal-state/v1", "operation":"set", "objective":"finish",
            "state":{"kind":"active"}, "judge":"model", "input_id":null
        }),
    )
    .unwrap();
    let request = CollaborationRequestData {
        turn_id: "turn".into(),
        request_id: "request".into(),
        call_id: "call".into(),
        target: CollaborationTarget::Agent {
            agent_id: "agent".into(),
        },
        prompt: "test".into(),
        title: None,
    };
    let message = CollaborationMessageData {
        turn_id: "turn".into(),
        request_id: "request".into(),
        call_id: "call".into(),
        agent_id: "agent".into(),
        session_id: "member".into(),
        mode: Default::default(),
        content: "hello".into(),
    };
    let kind = match branch {
        "goal" => EventKind::Extension(goal),
        "request" => EventKind::CollaborationRequest(request),
        "cancel" => EventKind::CollaborationCancel(peer),
        "close" => EventKind::CollaborationClose(peer),
        "message" => EventKind::CollaborationMessage(message),
        _ => unreachable!(),
    };
    seed(store.database(), &id, 3, vec![(branch, kind)]).await;
    let (server, agent) = launch(&store).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    let loaded = agent.get_session(&id).unwrap();
    sleeping(&loaded, 3);
    assert!(loaded.line(branch).is_ok(), "{branch} did not resume");
    if branch != "goal" {
        let events = branch_events(&loaded, branch, ..).await.unwrap();
        assert!(
            events
                .iter()
                .any(|e| e.kind.key() == "collaboration/delivered"),
            "{branch}"
        );
    } else {
        let goal = client
            .rpc(
                "session.goal.get",
                json!({"sessionId":id,"branchId":"goal"}),
            )
            .await;
        assert_ok(&goal);
        assert!(goal.to_string().contains("interrupted_reload"), "{goal}");
    }
    sleeping(&loaded, 3);
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reads_preserve_stored_heads_and_writes_start_only_their_target() {
    let store = Store::new();
    let (id, provider) = create_stored(&store).await;
    seed(store.database(), &id, 10, vec![]).await;
    let (server, agent) = launch(&store).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    let loaded = agent.get_session(&id).unwrap();
    let target = json!({"sessionId":id,"branchId":"idle-0"});
    let listed = client
        .rpc("session.branches", json!({"sessionId":id}))
        .await;
    assert_ok(&listed);
    let rows = listed["result"]["branches"].as_array().unwrap();
    let row = rows.iter().find(|r| r["branchId"] == "idle-0").unwrap();
    assert_eq!(row["state"], "open", "{row}");
    assert_eq!(row["head"], 3, "{row}");
    sleeping(&loaded, 10);
    for (method, args) in [
        ("session.branch.rename", json!({"title":"renamed"})),
        ("session.branch.get", json!({})),
        ("session.history", json!({"after":0,"limit":100})),
        ("session.keys", json!({})),
        ("session.model.get", json!({})),
        ("session.permission.get", json!({})),
        ("session.goal.get", json!({})),
        ("session.agent.get", json!({})),
        ("session.input.pending", json!({})),
        ("session.collaboration.finished", json!({})),
        ("session.exec.stop", json!({"all":true})),
        ("session.idle", json!({})),
    ] {
        let mut request = target.clone();
        request
            .as_object_mut()
            .unwrap()
            .extend(args.as_object().unwrap().clone());
        let reply = client.rpc(method, request).await;
        assert!(reply.get("error").is_none(), "{method}: {reply}");
        match method {
            "session.branch.get" => assert!(reply.to_string().contains("renamed"), "{reply}"),
            "session.history" => assert_eq!(reply["result"]["through"], 3),
            _ => {}
        }
        sleeping(&loaded, 10);
    }
    for (i, (method, args)) in [
        (
            "session.input_lookup",
            json!({"submissionId":"53fd1f25-b946-4f15-91ed-9542c70a30e9"}),
        ),
        ("session.submit", json!({"text":"message"})),
        (
            "session.model.update",
            json!({"providerId":provider,"modelId":"beta"}),
        ),
        (
            "session.permission.update",
            json!({"policy":{"preset":"read-only","allowedTools":[],"disallowedTools":[]}}),
        ),
        ("session.goal.set", json!({"objective":"finish"})),
        ("session.branch_create", json!({"prompt":"child","at":3})),
        ("session.branch_set_default", json!({})),
        (
            "session.stop",
            json!({"submissionId":uuid::Uuid::new_v4().to_string()}),
        ),
        ("session.input.withdraw", json!({"inputId":"consumed"})),
        (
            "session.branch_replace",
            json!({"at":2,"submissionId":uuid::Uuid::new_v4().to_string(),"text":"edited"}),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let branch = format!("idle-{i}");
        let mut request = json!({"sessionId":id,"branchId":branch});
        if method == "session.permission.update" {
            let current = client.rpc("session.permission.get", request.clone()).await;
            request["expectedVersion"] = current["result"]["version"].clone();
        }
        if matches!(method, "session.branch_create" | "session.branch_replace") {
            request = json!({"sessionId":id,"parentBranchId":branch});
        }
        request
            .as_object_mut()
            .unwrap()
            .extend(args.as_object().unwrap().clone());
        let reply = client.rpc(method, request).await;
        assert!(reply.get("error").is_none(), "{method}: {reply}");
        match method {
            "session.input_lookup" => assert!(
                reply
                    .to_string()
                    .contains("53fd1f25-b946-4f15-91ed-9542c70a30e9"),
                "{reply}"
            ),
            "session.input.withdraw" => assert_eq!(reply["result"]["status"], "notHeld"),
            _ => {}
        }
        assert!(loaded.line(&branch).is_ok(), "{method}");
        for j in i + 1..10 {
            assert!(
                loaded.line(&format!("idle-{j}")).is_err(),
                "{method} also started idle-{j}"
            );
        }
    }
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_before_submit_starts_the_branch_and_refuses_late_input() {
    let store = Store::new();
    let (id, _) = create_stored(&store).await;
    seed(store.database(), &id, 2, vec![]).await;
    let (server, agent) = launch(&store).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    let loaded = agent.get_session(&id).unwrap();
    sleeping(&loaded, 2);
    let mut request =
        json!({"sessionId":id,"branchId":"idle-0","submissionId":uuid::Uuid::new_v4().to_string()});
    let stopped = client.rpc("session.stop", request.clone()).await;
    assert_eq!(
        stopped["result"],
        json!({"stopped":true,"outcome":"refused"}),
        "{stopped}"
    );
    assert!(loaded.line("idle-0").is_ok());
    let head = loaded.sequence("idle-0").unwrap();
    request["text"] = json!("late");
    let reply = client.rpc("session.submit", request).await;
    assert_eq!(
        reply["error"]["data"]["appError"], "submission_cancelled",
        "{reply}"
    );
    assert_eq!(loaded.sequence("idle-0").unwrap(), head);
    assert!(matches!(
        loaded.line("idle-1"),
        Err(dim_agent_runtime::AgentError::Reloading(_))
    ));
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_a_stored_branch_during_a_default_retry() {
    use dim_agent_capabilities::timeline_tree::{lock_default, session_tree};
    let store = Store::new();
    let (id, _) = create_stored(&store).await;
    seed(store.database(), &id, 2, vec![]).await;
    let (server, agent) = launch(&store).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut stopper = Client::new_version(&server, false, 3).await;
    for peer in [&mut client, &mut stopper] {
        assert_ok(&peer.rpc("session.attach", json!({"sessionId":id})).await);
    }
    let session = agent.get_session(&id).unwrap();
    sleeping(&session, 2);
    let tree = session_tree(&session).unwrap();
    let guard = lock_default(&tree, "main").await.unwrap();
    let submission = uuid::Uuid::new_v4().to_string();
    let retry = client
        .send(
            "session.submit",
            json!({
                "sessionId":id, "branchId":"main", "submissionId":submission,
                "text":"retry", "requireDefault":true, "acrossBranches":true
            }),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let stop = stopper
        .send(
            "session.stop",
            json!({
                "sessionId":id, "branchId":"idle-0", "submissionId":submission,
            }),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    drop(guard);
    let (submitted, stopped) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(client.response(retry), stopper.response(stop))
    })
    .await
    .expect("retry and stop should both finish");
    assert_eq!(stopped["result"]["outcome"], "refused", "{stopped}");
    if submitted.get("error").is_some() {
        assert_eq!(
            submitted["error"]["data"]["appError"], "submission_cancelled",
            "{submitted}"
        );
    } else {
        assert_eq!(submitted["result"]["inserted"], true, "{submitted}");
    }
    assert!(session.line("idle-0").is_ok());
    drop((client, stopper));
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fork_into_another_directory_starts_an_unstarted_ancestor_branch() {
    let store = Store::new();
    let destination = store.0.join("destination");
    std::fs::create_dir_all(&destination).unwrap();
    let destination = destination.canonicalize().unwrap();
    let (id, _) = create_stored(&store).await;
    seed(store.database(), &id, 1, vec![]).await;
    let db = SqliteStorage::open(store.database()).unwrap();
    let native = SqliteTimelineStore::new(db.clone());
    let root = Timeline::restore(
        rutis::Ctx::root().unwrap(),
        TimelineKey {
            session_id: id.clone(),
            branch_id: "main".into(),
        },
        vec![],
        native.clone(),
    )
    .await
    .unwrap();
    let ancestor = seed_child(
        &native,
        &id,
        &root,
        "ancestor".into(),
        BranchSource::User {
            operation_id: "ancestor".into(),
        },
    )
    .await;
    let at = ancestor.committed();
    let leaf = seed_child(
        &native,
        &id,
        &ancestor,
        "leaf".into(),
        BranchSource::User {
            operation_id: "leaf".into(),
        },
    )
    .await;
    ancestor.published(ancestor.committed()).await.unwrap();
    leaf.published(leaf.committed()).await.unwrap();
    native.close().await.unwrap();
    db.close().await.unwrap();

    let (server, _) = launch(&store).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    assert_ok(
        &client
            .rpc(
                "session.branch_set_default",
                json!({"sessionId":id,"branchId":"leaf"}),
            )
            .await,
    );
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let (server, agent) = launch(&store).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    let loaded = agent.get_session(&id).unwrap();
    assert!(loaded.line("leaf").is_ok());
    assert!(matches!(
        loaded.line("ancestor"),
        Err(dim_agent_runtime::AgentError::Reloading(_))
    ));
    sleeping(&loaded, 1);

    let forked = client
        .rpc(
            "session.fork",
            json!({
                "sessionId":id,
                "branchId":"ancestor",
                "at":at,
                "cwd":destination
            }),
        )
        .await;
    assert_ok(&forked);
    let fork_id = forked["result"]["sessionId"].as_str().unwrap();
    assert!(loaded.line("ancestor").is_ok());
    sleeping(&loaded, 1);
    assert_ok(
        &client
            .rpc(
                "session.attach",
                json!({"sessionId":fork_id,"expectedCwd":destination}),
            )
            .await,
    );
    let history = client
        .rpc(
            "session.history",
            json!({"sessionId":fork_id,"branchId":"main"}),
        )
        .await;
    assert_ok(&history);
    assert!(history.to_string().contains("ancestor"), "{history}");
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}
