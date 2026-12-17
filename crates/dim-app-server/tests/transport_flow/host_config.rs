use super::{deletion::Store, *};
use dim_agent_capabilities::prompt_state::PromptSnapshot;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_append_survives_profile_changes_and_create_replay() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let params = json!({
        "cwd":store.0, "systemPrompt":"custom\n\nbase", "appendSystemPrompt":"宿主",
        "launchId":uuid::Uuid::new_v4().to_string()
    });
    let created = client.rpc("session.create", params.clone()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    let session = agent.get_session(id).unwrap();
    let system = || {
        session
            .line("main")
            .unwrap()
            .get::<PromptSnapshot>()
            .unwrap()
            .system
    };
    assert_eq!(system(), "custom\n\nbase\n\n宿主");
    let end = session.line("main").unwrap().sequence();
    for at in [0, end] {
        let reply = client
            .rpc("session.fork", json!({"sessionId":id,"at":at}))
            .await;
        assert_ok(&reply);
        let fork = agent
            .get_session(reply["result"]["sessionId"].as_str().unwrap())
            .unwrap();
        let history = chain_events(&fork, "main", ..).await.unwrap();
        assert_eq!(
            history
                .iter()
                .filter(|event| event.kind.key() == "host-config/created")
                .count(),
            1
        );
        assert_eq!(
            fork.line("main")
                .unwrap()
                .get::<PromptSnapshot>()
                .unwrap()
                .system,
            "custom\n\nbase\n\n宿主"
        );
    }
    let profile = client
        .rpc(
            "agent.create",
            json!({"profile":{
                "name":"editor","description":"","systemPrompt":"editor","tools":[],
                "model":{"providerId":"mock","modelId":"deterministic"}
            }}),
        )
        .await;
    assert_ok(&profile);
    assert_ok(
        &client
            .rpc(
                "session.agent.update",
                json!({
                    "sessionId":id,"branchId":"main","agentId":profile["result"]["agentId"]
                }),
            )
            .await,
    );
    let replay = client.rpc("session.create", params).await;
    assert_ok(&replay);
    assert_eq!(replay["result"]["sessionId"], id);
    assert_eq!(system(), "editor\n\n宿主");
    assert_eq!(session.config().system_prompt, "custom\n\nbase\n\n宿主");
    server.shutdown();
    server.join().await.unwrap();
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_config_is_adopted_once_per_version_by_each_branch() {
    use dim_agent_capabilities::host_config::{UpdateError, get, update};
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd":store.0, "tools":["branch","echo"],"systemPrompt":"original",
                "appendSystemPrompt":"old"
            }),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    let session = agent.get_session(id).unwrap();
    let open = |at| json!({"sessionId":id,"parentBranchId":"main","at":at,"prompt":"child"});
    let branch = client
        .rpc(
            "session.branch_create",
            open(session.line("main").unwrap().sequence()),
        )
        .await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    let initial = get(&session).unwrap();
    assert_eq!(initial.version, 0);
    let next = update(
        &session,
        initial.clone(),
        0,
        Some(vec!["wait".into(), "branch".into()]),
        Some("new".into()),
    )
    .await
    .unwrap();
    assert!(next.version > 0);
    assert!(matches!(
        update(&session, initial, 0, Some(vec![]), None).await,
        Err(UpdateError::Conflict { .. })
    ));
    let noop = update(
        &session,
        next.clone(),
        next.version,
        None,
        Some("new".into()),
    )
    .await
    .unwrap();
    assert_eq!(noop.version, next.version);
    let fresh = client
        .rpc(
            "session.branch_create",
            open(session.line("main").unwrap().sequence()),
        )
        .await;
    assert_ok(&fresh);
    let fresh = fresh["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(fresh).await.unwrap();
    for line in ["main", child, fresh] {
        let state = || session.line(line).unwrap().get::<PromptSnapshot>().unwrap();
        assert_eq!(
            state().system,
            if line == fresh {
                "original\n\nnew"
            } else {
                "original\n\nold"
            }
        );
        for text in ["apply", "keep"] {
            assert_ok(
                &client
                    .rpc(
                        "session.submit",
                        json!({"sessionId":id,"branchId":line,"text":text}),
                    )
                    .await,
            );
            session.idle(line).await.unwrap();
            assert_eq!(state().system, "original\n\nnew");
            let tools = state().configuration.unwrap().tools.unwrap();
            assert_eq!(
                tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
                ["wait", "branch"]
            );
        }
        let history = chain_events(&session, line, ..).await.unwrap();
        assert_eq!(
            history
                .iter()
                .filter(|event| event.kind.key() == "host-config/adopted")
                .count(),
            1
        );
    }
    assert_eq!(
        session.config().tools.as_ref().unwrap(),
        &["branch", "echo"]
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[path = "host_config/ordering.rs"]
mod ordering;

async fn only_source_remains(store: &Store, client: &mut Client, id: &str) {
    for table in [
        "agent_sessions",
        "session_owners",
        "timeline_branches",
        "timeline_events",
        "session_catalog",
    ] {
        let count: i64 = store
            .connection()
            .query_row(
                &format!("SELECT count(*) FROM {table} WHERE session_id<>?1"),
                [id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 0, "{table} retained a failed fork");
    }
    let page = client
        .rpc("session.catalog", json!({"includeClosed":true}))
        .await;
    assert_ok(&page);
    let listed = page["result"]["sessions"].as_array().unwrap();
    assert_eq!(listed.len(), 1, "{page}");
    assert_eq!(listed[0]["sessionId"], id);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_early_fork_rolls_back_when_its_boundary_cannot_be_published() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd":store.0,"systemPrompt":"BASE","appendSystemPrompt":"OLD","tools":["echo"]
            }),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    let source = agent.get_session(id).unwrap();
    source.idle("main").await.unwrap();
    let before = chain_events(&source, "main", ..).await.unwrap();
    only_source_remains(&store, &mut client, id).await;
    store
        .connection()
        .execute_batch(
            "CREATE TRIGGER reject_fork_boundary BEFORE INSERT ON timeline_events
         WHEN NEW.kind='host-config/created' BEGIN SELECT RAISE(ABORT,'reject boundary'); END;",
        )
        .unwrap();
    let params = json!({"sessionId":id,"at":0});
    let failed = client.rpc("session.fork", params.clone()).await;
    assert!(failed.get("error").is_some(), "{failed}");
    only_source_remains(&store, &mut client, id).await;
    assert_eq!(agent.sessions().len(), 1);
    assert_eq!(before, chain_events(&source, "main", ..).await.unwrap());
    store
        .connection()
        .execute_batch("DROP TRIGGER reject_fork_boundary")
        .unwrap();
    drop(client);
    server.shutdown();
    let _ = server.join().await;
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    only_source_remains(&store, &mut client, id).await;
    let reply = client.rpc("session.fork", params).await;
    assert_ok(&reply);
    let fork = reply["result"]["sessionId"].as_str().unwrap();
    assert_ne!(fork, id);
    for key in [id, fork] {
        let session = agent.get_session(key).unwrap();
        assert_eq!(
            session
                .line("main")
                .unwrap()
                .get::<PromptSnapshot>()
                .unwrap()
                .system,
            "BASE\n\nOLD"
        );
    }
    server.shutdown();
    server.join().await.unwrap();
}
