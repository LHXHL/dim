use super::deletion::Store;
use super::*;
use rusqlite::params;

fn seed(store: &Store, sessions: &[(&'static str, &'static str, u64, u64)]) {
    let mut connection = store.connection();
    let agent: String = connection
        .query_row(
            "SELECT agent_id FROM agents ORDER BY agent_id LIMIT 1",
            [],
            |row| row.get(0),
        )
        .expect("a store holds its default Agent");
    let tx = connection.transaction().unwrap();
    for (index, (workspace, origin, created, updated)) in sessions.iter().enumerate() {
        let id = format!("workspace-{index:04}");
        tx.execute(
            "INSERT INTO agent_sessions (session_id, config, created_at_ms, origin) VALUES (?1, '{\"cwd\":\"/seeded\",\"model\":{\"providerId\":\"mock\",\"modelId\":\"mock\"}}', ?2, ?3)",
            params![id, *created as i64, origin],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO session_owners VALUES (?1, ?2, 3)",
            params![id, agent],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO timeline_branches VALUES (?1,'main','{\"id\":\"main\"}',0)",
            [&id],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO session_catalog VALUES (?1, ?2, NULL, ?3)",
            params![id, *updated as i64, workspace],
        )
        .unwrap();
    }
    tx.commit().unwrap();
}

async fn seedable_store() -> Store {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
    store
}

async fn seeded_store(sessions: &[(&'static str, &'static str, u64, u64)]) -> Store {
    let store = seedable_store().await;
    seed(&store, sessions);
    store
}

async fn create_in(client: &mut Client, cwd: &str) -> String {
    let mut params = create(json!(["wait"]));
    params["cwd"] = json!(cwd);
    let created = client.rpc("session.create", params).await;
    assert_ok(&created);
    created["result"]["sessionId"].as_str().unwrap().to_owned()
}

fn workspaces(reply: &Value) -> Vec<Value> {
    reply["result"]["workspaces"]
        .as_array()
        .unwrap_or_else(|| panic!("workspace summaries reply: {reply}"))
        .clone()
}

fn row(page: &Value, cwd: &str) -> Value {
    workspaces(page)
        .into_iter()
        .find(|row| row["cwd"] == cwd)
        .unwrap_or_else(|| panic!("{cwd} is missing from the workspace page: {page}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workspace_summaries_count_each_origin_and_agree_with_the_catalog() {
    let store = seeded_store(&[
        ("/workspace/mixed", "client", 1_000, 5_000),
        ("/workspace/mixed", "client", 2_000, 4_000),
        ("/workspace/mixed", "unknown", 3_000, 6_000),
        ("/workspace/mixed", "acp", 500, 7_000),
        ("/workspace/mixed", "acp", 600, 7_000),
        ("/workspace/mixed", "automation", 800, 6_500),
        ("/workspace/mixed", "internal", 100, 9_000),
        ("/workspace/internal-only", "internal", 100, 9_500),
        ("/workspace/other", "client", 1_500, 3_000),
    ])
    .await;
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.workspace.summaries")),
        "a store-backed daemon advertises the aggregate: {:?}",
        client.features
    );

    let reply = client
        .rpc(
            "session.workspace.summaries",
            json!({"cwds":["/workspace/mixed"]}),
        )
        .await;
    assert_ok(&reply);
    let mixed = row(&reply, "/workspace/mixed");
    assert_eq!(mixed["sessionCount"], 6, "{mixed}");
    assert_eq!(mixed["nonAcpSessionCount"], 4, "{mixed}");
    assert_eq!(mixed["createdAt"], 500, "{mixed}");
    assert_eq!(mixed["latestUpdatedAt"], 7_000, "{mixed}");
    assert!(
        !mixed.as_object().unwrap().contains_key("internal"),
        "an internal Session is not counted: {mixed}"
    );

    let both = client
        .rpc(
            "session.workspace.summaries",
            json!({"cwds":["/workspace/other","/workspace/mixed"]}),
        )
        .await;
    assert_ok(&both);
    let internal_only = client
        .rpc(
            "session.workspace.summaries",
            json!({"cwds":["/workspace/internal-only"]}),
        )
        .await;
    assert_ok(&internal_only);
    assert_eq!(
        internal_only["result"]["workspaces"],
        json!([]),
        "a workspace of internal members alone has no counted Session: {internal_only}"
    );
    let listed: Vec<String> = workspaces(&both)
        .into_iter()
        .map(|row| row["cwd"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        listed,
        ["/workspace/mixed", "/workspace/other"],
        "newest activity first"
    );

    let catalog = client
        .rpc(
            "session.catalog",
            json!({"cwd":"/workspace/mixed","withAcpSessions":true,"withAutomationSessions":true,"limit":200}),
        )
        .await;
    assert_ok(&catalog);
    let rows = catalog["result"]["sessions"].as_array().unwrap();
    assert_eq!(rows.len() as u64, mixed["sessionCount"]);
    assert_eq!(
        rows.iter().filter(|row| row["origin"] != "acp").count() as u64,
        mixed["nonAcpSessionCount"]
    );
    assert_eq!(
        rows.iter()
            .map(|row| row["createdAt"].as_u64().unwrap())
            .min()
            .unwrap(),
        mixed["createdAt"]
    );
    assert_eq!(
        rows.iter()
            .map(|row| row["updatedAt"].as_u64().unwrap())
            .max()
            .unwrap(),
        mixed["latestUpdatedAt"]
    );
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workspace_summaries_leave_out_a_session_the_catalog_cannot_decode() {
    let store = seeded_store(&[
        ("/workspace/kept", "client", 1_000, 5_000),
        ("/workspace/kept", "client", 2_000, 6_000),
        ("/workspace/kept", "client", 100, 9_000),
        ("/workspace/other", "client", 1_500, 7_000),
        ("/workspace/skipped-only", "client", 200, 9_500),
    ])
    .await;
    let connection = store.connection();
    connection
        .execute_batch(
            "UPDATE agent_sessions SET config='{\"cwd\":\"/seeded\"}' WHERE created_at_ms IN (100, 200)",
        )
        .unwrap();
    drop(connection);
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let reply = client
        .rpc(
            "session.workspace.summaries",
            json!({"cwds":["/workspace/skipped-only","/workspace/kept","/workspace/other"]}),
        )
        .await;
    assert_ok(&reply);
    let listed: Vec<String> = workspaces(&reply)
        .into_iter()
        .map(|row| row["cwd"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        listed,
        ["/workspace/other", "/workspace/kept"],
        "a skipped workspace has no row and a skipped Session does not move one: {reply}"
    );
    let kept = row(&reply, "/workspace/kept");
    assert_eq!(kept["sessionCount"], 2, "{kept}");
    assert_eq!(kept["createdAt"], 1_000, "{kept}");
    assert_eq!(
        kept["latestUpdatedAt"], 6_000,
        "the skipped row's newer time does not move the workspace: {kept}"
    );
    let catalog = client
        .rpc(
            "session.catalog",
            json!({"cwd":["/workspace/skipped-only","/workspace/kept","/workspace/other"],"limit":200}),
        )
        .await;
    assert_ok(&catalog);
    let rows = catalog["result"]["sessions"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "the catalog skips the same rows: {catalog}");
    assert!(
        rows.iter()
            .all(|row| row["cwd"] != "/workspace/skipped-only"),
        "{catalog}"
    );
    assert_eq!(
        rows.iter()
            .filter(|row| row["cwd"] == "/workspace/kept")
            .count() as u64,
        kept["sessionCount"]
    );
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workspace_summaries_invalidate_a_cursor_when_a_returned_workspace_falls_behind() {
    let store = Store::new();
    let workspace_a = store.0.join("workspace-a");
    let workspace_b = store.0.join("workspace-b");
    std::fs::create_dir(&workspace_a).unwrap();
    std::fs::create_dir(&workspace_b).unwrap();
    let workspace_a = workspace_a.canonicalize().unwrap();
    let workspace_b = workspace_b.canonicalize().unwrap();
    let workspace_a = workspace_a.to_str().unwrap();
    let workspace_b = workspace_b.to_str().unwrap();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let older = create_in(&mut client, workspace_a).await;
    let newest = create_in(&mut client, workspace_a).await;
    let other = create_in(&mut client, workspace_b).await;
    let connection = store.connection();
    for (session, updated) in [(&older, 1_000), (&newest, 2_000), (&other, 900)] {
        connection
            .execute(
                "UPDATE session_catalog SET updated_at_ms=?2 WHERE session_id=?1",
                params![session, updated],
            )
            .unwrap();
    }
    drop(connection);
    let first = client
        .rpc("session.workspace.summaries", json!({"limit":1}))
        .await;
    assert_ok(&first);
    assert_eq!(workspaces(&first)[0]["cwd"], workspace_a);
    let cursor = first["result"]["nextCursor"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc("session.close", json!({"sessionId":newest}))
            .await,
    );
    let second = client
        .rpc(
            "session.workspace.summaries",
            json!({"limit":1,"cursor":cursor}),
        )
        .await;
    assert_eq!(second["error"]["code"], -32602, "{second}");
    assert_eq!(second["error"]["data"]["appError"], "invalid_params");
    assert!(
        second["error"]["message"]
            .as_str()
            .unwrap()
            .contains("restart from the first page"),
        "the refusal tells the client to restart: {second}"
    );
    let restarted = client
        .rpc("session.workspace.summaries", json!({"limit":1}))
        .await;
    assert_ok(&restarted);
    assert_eq!(
        workspaces(&restarted)[0]["cwd"],
        workspace_a,
        "a fresh read starts from the new first page: {restarted}"
    );
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workspace_summaries_continue_through_tied_activity_times() {
    let store = seeded_store(&[
        ("/workspace/a", "client", 1_000, 4_000),
        ("/workspace/b", "client", 1_000, 4_000),
        ("/workspace/c", "client", 1_000, 4_000),
        ("/workspace/d", "client", 1_000, 4_000),
    ])
    .await;
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let first = client
        .rpc("session.workspace.summaries", json!({"limit":3}))
        .await;
    assert_ok(&first);
    let listed: Vec<String> = workspaces(&first)
        .into_iter()
        .map(|row| row["cwd"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(listed, ["/workspace/a", "/workspace/b", "/workspace/c"]);
    let cursor = first["result"]["nextCursor"].as_str().unwrap().to_owned();
    let second = client
        .rpc(
            "session.workspace.summaries",
            json!({"limit":3,"cursor":cursor}),
        )
        .await;
    assert_ok(&second);
    let listed: Vec<String> = workspaces(&second)
        .into_iter()
        .map(|row| row["cwd"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        listed,
        ["/workspace/d"],
        "the tie continues in path order: {second}"
    );
    assert!(second["result"].get("nextCursor").is_none());
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workspace_summaries_invalidate_a_cursor_when_a_close_and_a_rise_cancel() {
    let store = Store::new();
    let workspace_a = store.0.join("cancel-a");
    let workspace_b = store.0.join("cancel-b");
    std::fs::create_dir(&workspace_a).unwrap();
    std::fs::create_dir(&workspace_b).unwrap();
    let workspace_a = workspace_a.canonicalize().unwrap();
    let workspace_b = workspace_b.canonicalize().unwrap();
    let workspace_a = workspace_a.to_str().unwrap();
    let workspace_b = workspace_b.to_str().unwrap();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let older = create_in(&mut client, workspace_a).await;
    let newest = create_in(&mut client, workspace_a).await;
    let other = create_in(&mut client, workspace_b).await;
    let set = |session: &str, updated: i64| {
        store
            .connection()
            .execute(
                "UPDATE session_catalog SET updated_at_ms=?2 WHERE session_id=?1",
                params![session, updated],
            )
            .unwrap();
    };
    set(&older, 1_000);
    set(&newest, 2_000);
    set(&other, 900);
    let first = client
        .rpc("session.workspace.summaries", json!({"limit":1}))
        .await;
    assert_ok(&first);
    assert_eq!(workspaces(&first)[0]["cwd"], workspace_a);
    let cursor = first["result"]["nextCursor"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc("session.close", json!({"sessionId":newest}))
            .await,
    );
    set(&other, 6_000);
    let second = client
        .rpc(
            "session.workspace.summaries",
            json!({"limit":1,"cursor":cursor}),
        )
        .await;
    assert_eq!(second["error"]["code"], -32602, "{second}");
    assert_eq!(second["error"]["data"]["appError"], "invalid_params");
    assert!(
        second["error"]["message"]
            .as_str()
            .unwrap()
            .contains("restart from the first page"),
        "the cancellation does not hide the changed membership: {second}"
    );
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workspace_summaries_page_in_activity_order_with_a_path_tie_break() {
    let store = seeded_store(&[
        ("/workspace/five", "client", 1_000, 5_000),
        ("/workspace/b-tie", "client", 1_000, 4_000),
        ("/workspace/a-tie", "client", 1_000, 4_000),
        ("/workspace/three", "client", 1_000, 3_000),
        ("/workspace/two", "client", 1_000, 2_000),
    ])
    .await;
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let first = client
        .rpc("session.workspace.summaries", json!({"limit":2}))
        .await;
    assert_ok(&first);
    let listed: Vec<String> = workspaces(&first)
        .into_iter()
        .map(|row| row["cwd"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(listed, ["/workspace/five", "/workspace/a-tie"]);
    let cursor = first["result"]["nextCursor"].as_str().unwrap().to_owned();

    let connection = store.connection();
    connection
        .execute(
            "UPDATE session_catalog SET updated_at_ms=6000 WHERE cwd='/workspace/two'",
            [],
        )
        .unwrap();

    let stale = client
        .rpc(
            "session.workspace.summaries",
            json!({"limit":2,"cursor":cursor}),
        )
        .await;
    assert_eq!(stale["error"]["code"], -32602, "{stale}");
    assert_eq!(stale["error"]["data"]["appError"], "invalid_params");
    assert!(
        stale["error"]["message"]
            .as_str()
            .unwrap()
            .contains("restart from the first page"),
        "a changed ordering asks the client to restart: {stale}"
    );
    let refreshed = client
        .rpc("session.workspace.summaries", json!({"limit":2}))
        .await;
    assert_ok(&refreshed);
    let listed: Vec<String> = workspaces(&refreshed)
        .into_iter()
        .map(|row| row["cwd"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        listed,
        ["/workspace/two", "/workspace/five"],
        "the fresh read starts from the new first page: {refreshed}"
    );
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workspace_summaries_invalidate_a_cursor_when_a_workspace_activity_falls() {
    let store = seeded_store(&[
        ("/workspace/a", "client", 1_000, 5_000),
        ("/workspace/b", "client", 1_000, 4_000),
    ])
    .await;
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let first = client
        .rpc("session.workspace.summaries", json!({"limit":1}))
        .await;
    assert_ok(&first);
    assert_eq!(workspaces(&first)[0]["cwd"], "/workspace/a");
    let cursor = first["result"]["nextCursor"].as_str().unwrap().to_owned();
    let connection = store.connection();
    connection
        .execute(
            "UPDATE session_catalog SET updated_at_ms=500 WHERE cwd='/workspace/a'",
            [],
        )
        .unwrap();
    let stale = client
        .rpc(
            "session.workspace.summaries",
            json!({"limit":1,"cursor":cursor}),
        )
        .await;
    assert_eq!(stale["error"]["code"], -32602, "{stale}");
    assert_eq!(stale["error"]["data"]["appError"], "invalid_params");
    assert!(
        stale["error"]["message"]
            .as_str()
            .unwrap()
            .contains("restart from the first page"),
        "a lowered activity restarts instead of repeating the workspace: {stale}"
    );
    let refreshed = client
        .rpc("session.workspace.summaries", json!({"limit":1}))
        .await;
    assert_ok(&refreshed);
    assert_eq!(
        workspaces(&refreshed)[0]["cwd"],
        "/workspace/b",
        "the fresh read reflects the new order: {refreshed}"
    );
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workspace_summaries_cursor_and_limits_belong_to_one_request() {
    let store = seeded_store(&[
        ("/workspace/a", "client", 1_000, 2_000),
        ("/workspace/b", "client", 1_000, 1_000),
    ])
    .await;
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let first = client
        .rpc(
            "session.workspace.summaries",
            json!({"cwds":["/workspace/a","/workspace/b"],"limit":1}),
        )
        .await;
    assert_ok(&first);
    let cursor = first["result"]["nextCursor"].as_str().unwrap().to_owned();
    for params in [
        json!({"cwds":["/workspace/a","/workspace/c"],"limit":1,"cursor":cursor}),
        json!({"cwds":"/workspace/a","limit":1,"cursor":cursor}),
    ] {
        let reply = client.rpc("session.workspace.summaries", params).await;
        assert_eq!(reply["error"]["code"], -32602, "{reply}");
        assert_eq!(reply["error"]["data"]["appError"], "invalid_params");
    }
    let reordered = client
        .rpc(
            "session.workspace.summaries",
            json!({"cwds":["/workspace/b","/workspace/a"],"limit":1,"cursor":cursor}),
        )
        .await;
    assert_ok(&reordered);
    assert_eq!(workspaces(&reordered)[0]["cwd"], "/workspace/b");
    let single = client
        .rpc(
            "session.workspace.summaries",
            json!({"cwds":"/workspace/a","limit":1}),
        )
        .await;
    assert_ok(&single);
    assert!(single["result"].get("nextCursor").is_none());
    for params in [
        json!({"limit":0}),
        json!({"limit":201}),
        json!({"cwds":[]}),
        json!({"cwds":["/workspace/a",7]}),
        json!({"cursor":"not-a-cursor"}),
    ] {
        let shown = params.clone();
        let reply = client.rpc("session.workspace.summaries", params).await;
        assert_eq!(reply["error"]["code"], -32602, "{shown}: {reply}");
        assert_eq!(reply["error"]["data"]["appError"], "invalid_params");
    }
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workspace_summaries_of_an_empty_catalog_are_empty() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    for params in [json!({}), json!({"cwds":["/workspace/missing"]})] {
        let reply = client.rpc("session.workspace.summaries", params).await;
        assert_ok(&reply);
        assert_eq!(reply["result"]["workspaces"], json!([]));
        assert!(reply["result"].get("nextCursor").is_none(), "{reply}");
    }
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workspace_summaries_leave_out_a_closed_session() {
    let store = Store::new();
    let workspace = store.0.join("closed-workspace");
    std::fs::create_dir(&workspace).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    let workspace = workspace.to_str().unwrap();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut open_params = create(json!(["wait"]));
    open_params["cwd"] = json!(workspace);
    let open = client.rpc("session.create", open_params).await;
    assert_ok(&open);
    let open = open["result"]["sessionId"].as_str().unwrap().to_owned();
    let mut closed_params = create(json!(["wait"]));
    closed_params["cwd"] = json!(workspace);
    let closed = client.rpc("session.create", closed_params).await;
    assert_ok(&closed);
    let closed = closed["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc("session.close", json!({"sessionId":closed}))
            .await,
    );
    let reply = client
        .rpc("session.workspace.summaries", json!({"cwds":workspace}))
        .await;
    assert_ok(&reply);
    let summary = row(&reply, workspace);
    assert_eq!(summary["sessionCount"], 1, "{summary}");
    let catalog = client
        .rpc("session.catalog", json!({"cwd":workspace}))
        .await;
    assert_ok(&catalog);
    let rows = catalog["result"]["sessions"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["sessionId"], open);
    assert_eq!(summary["latestUpdatedAt"], rows[0]["updatedAt"]);
    assert_eq!(summary["createdAt"], rows[0]["createdAt"]);
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();

    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let reply = client
        .rpc("session.workspace.summaries", json!({"cwds":workspace}))
        .await;
    assert_ok(&reply);
    assert_eq!(
        row(&reply, workspace)["sessionCount"],
        2,
        "a restart forgets the process-local close: {reply}"
    );
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workspace_summaries_need_the_native_store_and_protocol_v3() {
    let server = launch(Arc::new(MockTools), ServerConfig::default()).await;
    let client = Client::new_version(&server, false, 3).await;
    assert!(
        !client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.workspace.summaries")),
        "without a native store there is no projection: {:?}",
        client.features
    );
    let old = Client::new_version(&server, false, 2).await;
    assert!(
        old.features
            .as_array()
            .is_none_or(|features| !features.contains(&json!("session.workspace.summaries"))),
        "protocol v2 does not see the method: {}",
        old.features
    );
    let mut client = client;
    let reply = client.rpc("session.workspace.summaries", json!({})).await;
    assert_eq!(reply["error"]["code"], -32602, "{reply}");
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "measurement, not an assertion"]
async fn workspace_summaries_cost() {
    const WORKSPACES: usize = 50;
    const PER_WORKSPACE: usize = 200;
    const PAGE: usize = 40;
    let store = seedable_store().await;
    let mut names = Vec::new();
    let mut sessions = Vec::new();
    let origins = ["client", "client", "client", "acp", "automation"];
    for workspace in 0..WORKSPACES {
        let name: &'static str =
            Box::leak(format!("/measured/workspace-{workspace:02}").into_boxed_str());
        names.push(name);
        for index in 0..PER_WORKSPACE {
            let origin = origins[(workspace + index) % origins.len()];
            sessions.push((
                name,
                origin,
                1_000 + index as u64,
                (workspace * PER_WORKSPACE + index) as u64,
            ));
        }
    }
    seed(&store, &sessions);
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;

    let started = std::time::Instant::now();
    let mut ids = Vec::new();
    let mut walked_bytes = 0usize;
    let mut next: Option<String> = None;
    loop {
        let mut params = json!({
            "cwd": names,
            "limit": PAGE,
            "withAcpSessions": true,
            "withAutomationSessions": true,
        });
        if let Some(cursor) = &next {
            params["cursor"] = json!(cursor);
        }
        let page = client.rpc("session.catalog", params).await;
        assert_ok(&page);
        walked_bytes += page.to_string().len();
        ids.extend(
            page["result"]["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["sessionId"].as_str().unwrap().to_owned()),
        );
        next = page["result"]["nextCursor"].as_str().map(str::to_owned);
        if next.is_none() {
            break;
        }
    }
    let walked = started.elapsed();
    assert_eq!(ids.len(), WORKSPACES * PER_WORKSPACE);

    let started = std::time::Instant::now();
    let mut summaries = 0usize;
    let mut summary_bytes = 0usize;
    let mut next: Option<String> = None;
    loop {
        let mut params = json!({"cwds":names,"limit":PAGE});
        if let Some(cursor) = &next {
            params["cursor"] = json!(cursor);
        }
        let page = client.rpc("session.workspace.summaries", params).await;
        assert_ok(&page);
        summary_bytes += page.to_string().len();
        summaries += page["result"]["workspaces"].as_array().unwrap().len();
        next = page["result"]["nextCursor"].as_str().map(str::to_owned);
        if next.is_none() {
            break;
        }
    }
    let summarized = started.elapsed();
    assert_eq!(summaries, WORKSPACES);
    eprintln!(
        "fixture: {WORKSPACES} workspaces, {} counted Sessions (60% client, 20% acp, 20% automation), page {PAGE}",
        ids.len()
    );
    eprintln!(
        "session.catalog walk: {} pages, {} Session rows, {walked:?}, {walked_bytes} reply bytes",
        ids.len().div_ceil(PAGE),
        ids.len(),
    );
    eprintln!(
        "session.workspace.summaries: {} pages, {summaries} workspace rows, {summarized:?}, {summary_bytes} reply bytes",
        summaries.div_ceil(PAGE),
    );
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}
