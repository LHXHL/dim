use super::deletion::{Store, session, turn};
use super::*;
use dim_agent_types::EventKind;

fn catalog_ids(reply: &Value) -> Vec<String> {
    reply["result"]["sessions"]
        .as_array()
        .unwrap_or_else(|| panic!("expected catalog sessions array: {reply}"))
        .iter()
        .map(|row| row["sessionId"].as_str().unwrap().to_owned())
        .collect()
}

fn summary_ids(reply: &Value) -> Vec<String> {
    reply["result"]
        .as_array()
        .unwrap_or_else(|| panic!("expected summaries array: {reply}"))
        .iter()
        .map(|row| row["sessionId"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn archive_and_unarchive_persist_lease_free_filter_listings_and_notify_clients() {
    let store = Store::new();
    let (server, _agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let features = client.features.as_array().unwrap();
    for feature in [
        "session.archive",
        "session.archive.liveLoops",
        "session.unarchive",
        "session.catalog.archived",
    ] {
        assert!(
            features.contains(&json!(feature)),
            "hello advertises {feature}: {features:?}"
        );
    }

    let mut v2 = Client::new_version(&server, false, 2).await;
    assert_eq!(
        v2.rpc("session.archive", json!({"sessionId": "missing"}))
            .await["error"]["data"]["appError"],
        "unknown_method"
    );
    assert_eq!(
        v2.rpc("session.unarchive", json!({"sessionId": "missing"}))
            .await["error"]["data"]["appError"],
        "unknown_method"
    );
    drop(v2);

    let ws_dir = store.0.join("ws-a");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let ws_a = ws_dir.canonicalize().unwrap().to_str().unwrap().to_owned();
    let mut active_params = create(json!(["wait"]));
    active_params["cwd"] = json!(ws_a);
    let created_active = client.rpc("session.create", active_params.clone()).await;
    assert_ok(&created_active);
    let active_id = created_active["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    turn(&mut client, &active_id, "keep active").await;

    let created_dormant = client.rpc("session.create", active_params).await;
    assert_ok(&created_dormant);
    let dormant_id = created_dormant["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    turn(&mut client, &dormant_id, "will archive while unloaded").await;
    server
        .service::<dim_app_server::storage::SessionStore>()
        .unwrap()
        .set_title(
            &dormant_id,
            0,
            Some(dim_app_server::storage::Title {
                text: "Preserved Archive Title".into(),
                source: dim_app_server::storage::TitleSource::Manual,
            }),
        )
        .await
        .unwrap();
    let file_id = store.own_file(&dormant_id);

    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut admin = Client::new_version(&server, false, 3).await;
    let mut watcher = Client::new_version(&server, false, 3).await;
    assert!(agent.get_session(&dormant_id).is_none());

    let missing = admin
        .rpc("session.archive", json!({"sessionId": "no-such-session"}))
        .await;
    assert_eq!(missing["error"]["data"]["appError"], "session_not_found");
    let missing_unarchive = admin
        .rpc("session.unarchive", json!({"sessionId": "no-such-session"}))
        .await;
    assert_eq!(
        missing_unarchive["error"]["data"]["appError"],
        "session_not_found"
    );

    let archived = admin
        .rpc("session.archive", json!({"sessionId": dormant_id}))
        .await;
    assert_ok(&archived);
    let archived_at = archived["result"]["archivedAt"].as_u64().unwrap();
    assert!(archived_at > 0);
    assert_eq!(archived["result"]["sessionId"], dormant_id);
    assert!(
        agent.get_session(&dormant_id).is_none(),
        "archiving an unloaded Session must remain lease-free"
    );

    let changed = watcher.notice("session.archive.changed").await;
    assert_eq!(changed["params"]["sessionId"], dormant_id);
    assert_eq!(changed["params"]["archivedAt"], archived_at);

    let repeat = admin
        .rpc("session.archive", json!({"sessionId": dormant_id}))
        .await;
    assert_ok(&repeat);
    assert_eq!(
        repeat["result"]["archivedAt"].as_u64().unwrap(),
        archived_at,
        "idempotent archive must preserve original archivedAt"
    );

    let default_catalog = admin.rpc("session.catalog", json!({})).await;
    assert_eq!(catalog_ids(&default_catalog), vec![active_id.clone()]);
    assert!(
        default_catalog["result"]["sessions"][0]
            .get("archivedAt")
            .is_none()
    );

    let included_catalog = admin
        .rpc("session.catalog", json!({"archived": "include"}))
        .await;
    let included_ids = catalog_ids(&included_catalog);
    assert_eq!(included_ids.len(), 2);
    assert!(included_ids.contains(&active_id));
    assert!(included_ids.contains(&dormant_id));

    let only_catalog = admin
        .rpc("session.catalog", json!({"archived": "only", "limit": 1}))
        .await;
    assert_eq!(catalog_ids(&only_catalog), vec![dormant_id.clone()]);
    assert_eq!(
        only_catalog["result"]["sessions"][0]["archivedAt"],
        archived_at
    );

    let paged_include = admin
        .rpc(
            "session.catalog",
            json!({"archived": "include", "limit": 1}),
        )
        .await;
    assert_ok(&paged_include);
    let cursor = paged_include["result"]["nextCursor"]
        .as_str()
        .unwrap()
        .to_owned();
    let mismatch = admin
        .rpc(
            "session.catalog",
            json!({"archived": "only", "limit": 1, "cursor": cursor}),
        )
        .await;
    assert_eq!(
        mismatch["error"]["code"], -32602,
        "cursor minted for archived=include must reject archived=only: {mismatch}"
    );
    let second_page = admin
        .rpc(
            "session.catalog",
            json!({"archived": "include", "limit": 1, "cursor": cursor}),
        )
        .await;
    assert_ok(&second_page);
    let mut combined = catalog_ids(&paged_include);
    combined.extend(catalog_ids(&second_page));
    assert_eq!(combined.len(), 2);
    assert!(combined.contains(&active_id));
    assert!(combined.contains(&dormant_id));

    assert_eq!(
        summary_ids(&admin.rpc("session.summaries", json!({})).await),
        vec![active_id.clone()]
    );
    assert_eq!(
        summary_ids(
            &admin
                .rpc("session.summaries", json!({"archived": "only"}))
                .await
        ),
        vec![dormant_id.clone()]
    );
    let all_summaries = summary_ids(
        &admin
            .rpc("session.summaries", json!({"archived": "include"}))
            .await,
    );
    assert_eq!(all_summaries.len(), 2);

    let ws_before = admin
        .rpc("session.workspace.summaries", json!({"cwds": [ws_a]}))
        .await;
    assert_ok(&ws_before);
    assert_eq!(ws_before["result"]["workspaces"][0]["sessionCount"], 1);

    let unarchived = admin
        .rpc("session.unarchive", json!({"sessionId": dormant_id}))
        .await;
    assert_eq!(unarchived["result"], json!({"sessionId": dormant_id}));
    let unarchive_notice = watcher.notice("session.archive.changed").await;
    assert_eq!(unarchive_notice["params"]["sessionId"], dormant_id);
    assert!(unarchive_notice["params"].get("archivedAt").is_none());

    let repeat_unarchive = admin
        .rpc("session.unarchive", json!({"sessionId": dormant_id}))
        .await;
    assert_eq!(repeat_unarchive["result"], json!({"sessionId": dormant_id}));

    let ws_after = admin
        .rpc("session.workspace.summaries", json!({"cwds": [ws_a]}))
        .await;
    assert_ok(&ws_after);
    assert_eq!(ws_after["result"]["workspaces"][0]["sessionCount"], 2);

    assert_ok(
        &admin
            .rpc("session.attach", json!({"sessionId": dormant_id}))
            .await,
    );
    let history = admin
        .rpc(
            "session.history",
            json!({"sessionId": dormant_id, "branchId": "main", "after": 0, "limit": 64}),
        )
        .await;
    assert_ok(&history);
    assert!(
        history["result"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["data"]["user"]["content"][0]["text"]
                == "will archive while unloaded"),
        "unarchive must preserve full timeline history: {history}"
    );
    let catalog_restored = admin
        .rpc(
            "session.catalog",
            json!({"query": "Preserved Archive Title"}),
        )
        .await;
    assert_eq!(catalog_ids(&catalog_restored), vec![dormant_id.clone()]);
    assert_eq!(store.file_rows(&file_id), 1);

    drop((admin, watcher, agent));
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn archive_respects_require_inactive_active_work_and_refuses_members() {
    let store = Store::new();
    let (server, agent) = launch_with_collaboration(
        Arc::new(MockTools),
        store.config(),
        dim_app_server::collaboration::CollaborationConfig::default(),
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut attached = Client::new_version(&server, false, 3).await;

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": std::env::temp_dir(),
                "tools": ["echo", "wait", "agent"],
                "permissionPolicy": {"allowedTools": ["echo", "wait", "agent"]}
            }),
        )
        .await;
    assert_ok(&created);
    let lead = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let agent_id = client.rpc("agent.list", json!({})).await["result"][0]["agentId"]
        .as_str()
        .unwrap()
        .to_owned();
    let request = json!({"action": "request", "agentId": agent_id, "prompt": "hi"});
    turn(&mut client, &lead, &format!("tool:agent {request}")).await;
    let member = chain_events(&agent.get_session(&lead).unwrap(), "main", ..)
        .await
        .unwrap()
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::CollaborationDelivered(data) => match &data.delivery {
                dim_agent_types::CollaborationDelivery::Ok { session_id, .. } => {
                    Some(session_id.clone())
                }
                _ => None,
            },
            _ => None,
        })
        .expect("member session was created");

    let member_archive = client
        .rpc("session.archive", json!({"sessionId": member}))
        .await;
    assert_eq!(
        member_archive["error"]["data"]["appError"], "session_invalid_input",
        "archiving a collaborative member Session must be refused: {member_archive}"
    );
    let member_unarchive = client
        .rpc("session.unarchive", json!({"sessionId": member}))
        .await;
    assert_eq!(
        member_unarchive["error"]["data"]["appError"], "session_invalid_input",
        "unarchiving a collaborative member Session must be refused: {member_unarchive}"
    );

    let busy = session(&mut client).await;
    assert_ok(
        &attached
            .rpc("session.attach", json!({"sessionId": busy}))
            .await,
    );
    let refused = client
        .rpc(
            "session.archive",
            json!({"sessionId": busy, "requireInactive": true}),
        )
        .await;
    assert_eq!(
        refused["error"]["data"]["appError"], "session_active",
        "requireInactive must refuse while another client is attached: {refused}"
    );

    let allowed = client
        .rpc(
            "session.archive",
            json!({"sessionId": busy, "requireInactive": false}),
        )
        .await;
    assert_ok(&allowed);
    let notice = attached.notice("session.notice").await;
    assert_eq!(notice["params"]["sessionId"], busy);
    assert_eq!(notice["params"]["source"], "SessionStore");
    assert_eq!(notice["params"]["kind"], "archive");
    assert_eq!(
        notice["params"]["data"]["archivedAt"],
        allowed["result"]["archivedAt"]
    );

    drop((client, attached, agent));
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archive_and_unarchive_enforce_session_protocol_version_and_filter_notices() {
    let store = Store::new();
    let server = launch(Arc::new(MockTools), store.config()).await;
    let mut v4_writer = Client::new_version(&server, false, 4).await;
    let mut v4_observer = Client::new_version(&server, false, 4).await;
    let mut v3_client = Client::new_version(&server, false, 3).await;

    let v4_sid = session(&mut v4_writer).await;
    let v3_sid = session(&mut v3_client).await;

    let v3_refused_archive = v3_client
        .rpc("session.archive", json!({"sessionId": v4_sid}))
        .await;
    assert_eq!(
        v3_refused_archive["error"]["data"]["appError"], "session_protocol_version",
        "v3 client must not archive a v4 Session: {v3_refused_archive}"
    );

    let archived_v4 = v4_writer
        .rpc("session.archive", json!({"sessionId": v4_sid}))
        .await;
    assert_ok(&archived_v4);
    let v4_notice = v4_observer.notice("session.archive.changed").await;
    assert_eq!(v4_notice["params"]["sessionId"], v4_sid);
    assert_eq!(
        v4_notice["params"]["archivedAt"],
        archived_v4["result"]["archivedAt"]
    );

    let v3_refused_unarchive = v3_client
        .rpc("session.unarchive", json!({"sessionId": v4_sid}))
        .await;
    assert_eq!(
        v3_refused_unarchive["error"]["data"]["appError"], "session_protocol_version",
        "v3 client must not unarchive a v4 Session: {v3_refused_unarchive}"
    );

    let archived_v3 = v4_writer
        .rpc("session.archive", json!({"sessionId": v3_sid}))
        .await;
    assert_ok(&archived_v3);
    let first_v3_notice = v3_client.notice("session.archive.changed").await;
    assert_eq!(
        first_v3_notice["params"]["sessionId"], v3_sid,
        "v3 client must not receive v4 archive notices: {first_v3_notice}"
    );

    drop((v4_writer, v4_observer, v3_client));
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closed_custom_agent_preserves_session_protocol_version_across_close_and_restart() {
    let store = Store::new();
    let server = launch(Arc::new(MockTools), store.config()).await;
    let mut v4_writer = Client::new_version(&server, false, 4).await;
    let mut v4_observer = Client::new_version(&server, false, 4).await;
    let mut v3_client = Client::new_version(&server, false, 3).await;

    let agent_created = v4_writer.rpc("agent.create", json!({})).await;
    assert_ok(&agent_created);
    let agent_id = agent_created["result"]["agentId"]
        .as_str()
        .unwrap()
        .to_owned();

    let mut params = create(json!([]));
    params["agentId"] = json!(agent_id);
    let created_v4 = v4_writer.rpc("session.create", params).await;
    assert_ok(&created_v4);
    let v4_sid = created_v4["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let v3_sid = session(&mut v3_client).await;

    let before_close = v3_client
        .rpc("session.archive", json!({"sessionId": v4_sid}))
        .await;
    assert_eq!(
        before_close["error"]["data"]["appError"], "session_protocol_version",
        "v3 client refused before agent.close: {before_close}"
    );

    assert_ok(
        &v4_writer
            .rpc("agent.close", json!({"agentId": agent_id}))
            .await,
    );

    let after_close_archive = v3_client
        .rpc("session.archive", json!({"sessionId": v4_sid}))
        .await;
    assert_eq!(
        after_close_archive["error"]["data"]["appError"], "session_protocol_version",
        "v3 client must stay refused after agent.close: {after_close_archive}"
    );

    let archived_v4 = v4_writer
        .rpc("session.archive", json!({"sessionId": v4_sid}))
        .await;
    assert_ok(&archived_v4);
    let v4_archive_notice = v4_observer.notice("session.archive.changed").await;
    assert_eq!(v4_archive_notice["params"]["sessionId"], v4_sid);
    assert_eq!(
        v4_archive_notice["params"]["archivedAt"],
        archived_v4["result"]["archivedAt"]
    );

    let after_close_unarchive = v3_client
        .rpc("session.unarchive", json!({"sessionId": v4_sid}))
        .await;
    assert_eq!(
        after_close_unarchive["error"]["data"]["appError"], "session_protocol_version",
        "v3 client must stay refused on unarchive after agent.close: {after_close_unarchive}"
    );

    let unarchived_v4 = v4_writer
        .rpc("session.unarchive", json!({"sessionId": v4_sid}))
        .await;
    assert_ok(&unarchived_v4);
    let v4_unarchive_notice = v4_observer.notice("session.archive.changed").await;
    assert_eq!(v4_unarchive_notice["params"]["sessionId"], v4_sid);
    assert!(v4_unarchive_notice["params"].get("archivedAt").is_none());

    assert_ok(
        &v4_writer
            .rpc("session.archive", json!({"sessionId": v3_sid}))
            .await,
    );
    let first_v3_notice = v3_client.notice("session.archive.changed").await;
    assert_eq!(
        first_v3_notice["params"]["sessionId"], v3_sid,
        "v3 client must not see closed-agent v4 notices: {first_v3_notice}"
    );
    let v4_v3_notice = v4_observer.notice("session.archive.changed").await;
    assert_eq!(v4_v3_notice["params"]["sessionId"], v3_sid);
    assert_ok(
        &v4_writer
            .rpc("session.unarchive", json!({"sessionId": v3_sid}))
            .await,
    );

    drop((v4_writer, v4_observer, v3_client));
    server.shutdown();
    server.join().await.unwrap();

    let restarted = launch(Arc::new(MockTools), store.config()).await;
    let mut v4_writer = Client::new_version(&restarted, false, 4).await;
    let mut v4_observer = Client::new_version(&restarted, false, 4).await;
    let mut v3_client = Client::new_version(&restarted, false, 3).await;

    let post_restart_v3_archive = v3_client
        .rpc("session.archive", json!({"sessionId": v4_sid}))
        .await;
    assert_eq!(
        post_restart_v3_archive["error"]["data"]["appError"], "session_protocol_version",
        "v3 client must stay refused after restart: {post_restart_v3_archive}"
    );

    let post_restart_archive = v4_writer
        .rpc("session.archive", json!({"sessionId": v4_sid}))
        .await;
    assert_ok(&post_restart_archive);
    let post_restart_notice = v4_observer.notice("session.archive.changed").await;
    assert_eq!(post_restart_notice["params"]["sessionId"], v4_sid);
    assert_eq!(
        post_restart_notice["params"]["archivedAt"],
        post_restart_archive["result"]["archivedAt"]
    );

    let post_restart_v3_unarchive = v3_client
        .rpc("session.unarchive", json!({"sessionId": v4_sid}))
        .await;
    assert_eq!(
        post_restart_v3_unarchive["error"]["data"]["appError"], "session_protocol_version",
        "v3 client must stay refused on unarchive after restart: {post_restart_v3_unarchive}"
    );

    assert_ok(
        &v4_writer
            .rpc("session.unarchive", json!({"sessionId": v4_sid}))
            .await,
    );
    let post_restart_unarchive = v4_observer.notice("session.archive.changed").await;
    assert_eq!(post_restart_unarchive["params"]["sessionId"], v4_sid);
    assert!(post_restart_unarchive["params"].get("archivedAt").is_none());

    let ping = v4_writer.rpc("daemon.ping", json!({})).await;
    assert_eq!(
        ping["result"]["sessions"], 0,
        "archiving and unarchiving a stored Session must not load it: {ping}"
    );

    assert_ok(
        &v4_writer
            .rpc("session.archive", json!({"sessionId": v3_sid}))
            .await,
    );
    let post_restart_first_v3 = v3_client.notice("session.archive.changed").await;
    assert_eq!(
        post_restart_first_v3["params"]["sessionId"], v3_sid,
        "v3 client must not see v4 notices after restart: {post_restart_first_v3}"
    );

    drop((v4_writer, v4_observer, v3_client));
    restarted.shutdown();
    restarted.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_archive_handles_stored_leader_without_collaboration_role_field() {
    let store = Store::new();
    let server = launch(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let sid = session(&mut client).await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let db_path = store.config().database_path.unwrap();
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let raw_config: String = conn
        .query_row(
            "SELECT config FROM agent_sessions WHERE session_id = ?1",
            [&sid],
            |row| row.get(0),
        )
        .unwrap();
    let mut parsed: Value = serde_json::from_str(&raw_config).unwrap();
    parsed.as_object_mut().unwrap().remove("collaborationRole");
    conn.execute(
        "UPDATE agent_sessions SET config = ?2 WHERE session_id = ?1",
        rusqlite::params![sid, serde_json::to_string(&parsed).unwrap()],
    )
    .unwrap();
    drop(conn);

    let server = launch(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;

    let archived = client
        .rpc("session.archive", json!({"sessionId": sid}))
        .await;
    assert_ok(&archived);
    assert!(archived["result"]["archivedAt"].as_u64().is_some());

    let unarchived = client
        .rpc("session.unarchive", json!({"sessionId": sid}))
        .await;
    assert_ok(&unarchived);

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn storeless_archive_and_unarchive_filter_in_memory_summaries() {
    let server = launch(Arc::new(MockTools), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;

    let kept = session(&mut client).await;
    let hidden = session(&mut client).await;

    let archived = client
        .rpc("session.archive", json!({"sessionId": hidden}))
        .await;
    assert_ok(&archived);
    let ts = archived["result"]["archivedAt"].as_u64().unwrap();
    let repeated = client
        .rpc("session.archive", json!({"sessionId": hidden}))
        .await;
    assert_ok(&repeated);
    assert_eq!(repeated["result"]["archivedAt"].as_u64().unwrap(), ts);

    let default_summaries = client.rpc("session.summaries", json!({})).await;
    assert_ok(&default_summaries);
    let default_ids: Vec<&str> = default_summaries["result"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["sessionId"].as_str().unwrap())
        .collect();
    assert!(default_ids.contains(&kept.as_str()));
    assert!(!default_ids.contains(&hidden.as_str()));

    let only_archived = client
        .rpc("session.summaries", json!({"archived": "only"}))
        .await;
    assert_ok(&only_archived);
    let only_rows = only_archived["result"].as_array().unwrap();
    assert_eq!(only_rows.len(), 1);
    assert_eq!(only_rows[0]["sessionId"], hidden);
    assert_eq!(only_rows[0]["archivedAt"], ts);

    let all_summaries = client
        .rpc("session.summaries", json!({"archived": "include"}))
        .await;
    assert_ok(&all_summaries);
    assert_eq!(all_summaries["result"].as_array().unwrap().len(), 2);

    assert_ok(
        &client
            .rpc("session.unarchive", json!({"sessionId": hidden}))
            .await,
    );
    let restored = client.rpc("session.summaries", json!({})).await;
    assert_ok(&restored);
    assert_eq!(restored["result"].as_array().unwrap().len(), 2);

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}
