use super::deletion::Store;
use super::*;
use dim_app_server::storage::{initialize_session_catalog, initialize_session_member_index};
use rusqlite::params;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_pages_and_searches_a_large_dormant_store_without_reading_history() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let seed = client.rpc("session.create", create(json!([]))).await;
    assert_ok(&seed);
    let seed = seed["result"]["sessionId"].as_str().unwrap().to_owned();
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
    let mut connection = store.connection();
    let tx = connection.transaction().unwrap();
    for index in 0..2300 {
        let id = format!("catalog-{index:04}");
        tx.execute("INSERT INTO agent_sessions (session_id, config, created_at_ms, leader_session_id) SELECT ?1, config, created_at_ms, leader_session_id FROM agent_sessions WHERE session_id=?2", params![id,seed]).unwrap();
        tx.execute("INSERT INTO session_owners SELECT ?1,agent_id,protocol_version FROM session_owners WHERE session_id=?2", params![id,seed]).unwrap();
        tx.execute(
            "INSERT INTO timeline_branches VALUES (?1,'main','{\"id\":\"main\"}',?2)",
            params![id, i64::from(index < 300)],
        )
        .unwrap();
        if index < 300 {
            let event = json!({"encoding":"event","record":{"event":{"id":format!("input-{index}"),"sequence":1,"create_at":1000+index,"type":"input","name":"message","data":{"user":{"content":[{"type":"text","text":format!("preview {index}")}]}}},"refs":null,"trace":null,"batch_end":1}});
            tx.execute(
                "INSERT INTO timeline_events VALUES (?1,'main',1,1,'input/message',?2,?3,0,0)",
                params![id, event.to_string(), format!("input-{index}")],
            )
            .unwrap();
        }
        initialize_session_catalog(&tx, &id).unwrap();
    }
    tx.execute(
        "UPDATE session_catalog SET updated_at_ms=900000 WHERE preview IS NULL",
        [],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO session_metadata VALUES ('catalog-0001',1,'Ä title %_','manual')",
        [],
    )
    .unwrap();
    tx.execute("UPDATE agent_sessions SET config=json_set(config,'$.model.providerId','unique-provider','$.model.modelId','unique-model','$.cwd','/Ä-workspace') WHERE session_id='catalog-0001'", []).unwrap();
    tx.execute(
        "UPDATE session_catalog SET cwd='/Ä-workspace' WHERE session_id='catalog-0001'",
        [],
    )
    .unwrap();
    tx.commit().unwrap();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.catalog"))
    );
    assert!(agent.sessions().is_empty());
    let start = std::time::Instant::now();
    let page = client
        .rpc("session.catalog", json!({"withPreview":true}))
        .await;
    eprintln!(
        "2300 dormant Sessions, first catalog page: {:?}",
        start.elapsed()
    );
    assert_ok(&page);
    let mut ids: Vec<String> = page["result"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["sessionId"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids.len(), 50);
    assert_eq!(ids[0], "catalog-0299");
    let dormant = &page["result"]["sessions"][0];
    assert_eq!(dormant["pendingApprovalCount"], 0);
    assert_eq!(dormant["pendingQuestionCount"], 0);
    assert!(dormant.get("lastAttentionAt").is_none());
    let cursor = page["result"]["nextCursor"].as_str().unwrap().to_owned();
    for params in [
        json!({"cursor":cursor}),
        json!({"cursor":cursor,"withPreview":true,"query":"changed"}),
        json!({"cursor":"not-a-cursor"}),
        json!({"limit":0}),
        json!({"limit":201}),
    ] {
        let reply = client.rpc("session.catalog", params).await;
        assert_eq!(reply["error"]["code"], -32602, "{reply}");
    }
    connection
        .execute(
            "UPDATE session_catalog SET updated_at_ms=500000 WHERE session_id='catalog-0000'",
            [],
        )
        .unwrap();
    let mut next = Some(cursor);
    while let Some(cursor) = next {
        let page = client
            .rpc(
                "session.catalog",
                json!({"withPreview":true,"cursor":cursor,"limit":47}),
            )
            .await;
        assert_ok(&page);
        ids.extend(
            page["result"]["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["sessionId"].as_str().unwrap().to_owned()),
        );
        next = page["result"]["nextCursor"].as_str().map(str::to_owned);
    }
    let expected: Vec<_> = (1..300)
        .rev()
        .map(|index| format!("catalog-{index:04}"))
        .collect();
    assert_eq!(
        ids, expected,
        "an updated row moves forward without losing any other row"
    );
    for query in [
        "ä TITLE",
        "%_",
        "preview 1",
        "CATALOG-0001",
        "UNIQUE-PROVIDER",
        "UNIQUE-MODEL",
        "/ä-workspace",
    ] {
        let page = client
            .rpc(
                "session.catalog",
                json!({"withPreview":true,"query":query,"limit":200}),
            )
            .await;
        assert_ok(&page);
        assert!(
            page["result"]["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["sessionId"] == "catalog-0001"),
            "{page}"
        );
    }
    connection
        .execute(
            "UPDATE session_catalog SET updated_at_ms=500000 WHERE preview IS NOT NULL",
            [],
        )
        .unwrap();
    let mut cursor = None;
    let mut tied = Vec::new();
    loop {
        let mut params = json!({"withPreview":true,"limit":37});
        if let Some(cursor) = cursor {
            params["cursor"] = cursor;
        }
        let page = client.rpc("session.catalog", params).await;
        assert_ok(&page);
        tied.extend(
            page["result"]["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["sessionId"].as_str().unwrap().to_owned()),
        );
        cursor = page["result"].get("nextCursor").cloned();
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(
        tied,
        (0..300)
            .map(|index| format!("catalog-{index:04}"))
            .collect::<Vec<_>>()
    );
    let no_match = client
        .rpc("session.catalog", json!({"cwd":"/absent-workspace"}))
        .await;
    assert_eq!(no_match["result"]["sessions"], json!([]));
    let all = client.rpc("session.summaries", json!({})).await;
    assert_ok(&all);
    assert_eq!(all["result"].as_array().unwrap().len(), 2301);
    assert!(
        all["result"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["running"] == false)
    );
    assert!(agent.sessions().is_empty());
    connection
        .execute(
            "UPDATE timeline_events SET body='{}' WHERE session_id='catalog-0001'",
            [],
        )
        .unwrap();
    let page = client
        .rpc("session.catalog", json!({"query":"ä title"}))
        .await;
    assert_ok(&page);
    assert_eq!(page["result"]["sessions"][0]["preview"], "preview 1");
    for version in [1, 2] {
        let mut old = Client::new_version(&server, false, version).await;
        let reply = old.rpc("session.catalog", json!({})).await;
        assert_eq!(reply["error"]["code"], -32601);
    }
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_is_not_advertised_without_native_storage() {
    let server = launch(Arc::new(MockTools), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert!(
        !client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.catalog"))
    );
    assert!(
        !client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.catalog.sessionIds")),
        "a daemon without a store advertises no id filter either"
    );
    assert_ok(&client.rpc("session.summaries", json!({})).await);
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

/// #1421: a launch declares the class of work it runs, so its Session lists
/// under `withAutomationSessions` alone — not under the default page, and not
/// under `withInternal`, which stays the members' and stages' class.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catalog_lists_an_automation_session_only_under_its_filter() {
    use super::sessions;
    let store = Store::new();
    let mut served = sessions::serve_sessions(Some(store.database())).await;
    assert!(
        served
            .client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.catalog.automation"))
    );
    let conversation = served.client.rpc("session.create", create(json!([]))).await;
    assert_ok(&conversation);
    let conversation = conversation["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let launched = served
        .sessions
        .ok(
            "launch",
            json!({"cwd":std::env::temp_dir(),"origin":"automation","title":"Nightly build"}),
        )
        .await;
    let automation = launched["sessionId"].as_str().unwrap().to_owned();
    let stage = served
        .sessions
        .ok("launch", json!({"cwd":std::env::temp_dir()}))
        .await;
    let internal = stage["sessionId"].as_str().unwrap().to_owned();

    let listed = |value: &Value| -> Vec<String> {
        value["result"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["sessionId"].as_str().unwrap().to_owned())
            .collect()
    };
    let row = |page: &Value, id: &str| -> Value {
        page["result"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["sessionId"] == id)
            .unwrap_or_else(|| panic!("{id} is missing from the catalog page: {page}"))
            .clone()
    };

    let default = served.client.rpc("session.catalog", json!({})).await;
    assert_ok(&default);
    let ids = listed(&default);
    assert!(ids.contains(&conversation), "{ids:?}");
    assert!(
        !ids.contains(&automation) && !ids.contains(&internal),
        "the default page lists neither launched class: {ids:?}"
    );

    let with_automation = served
        .client
        .rpc("session.catalog", json!({"withAutomationSessions":true}))
        .await;
    assert_ok(&with_automation);
    let ids = listed(&with_automation);
    assert!(
        ids.contains(&automation) && !ids.contains(&internal),
        "{ids:?}"
    );
    let announced = row(&with_automation, &automation);
    assert_eq!(announced["origin"], "automation");
    assert!(announced.get("parentSessionId").is_none(), "{announced}");

    let with_internal = served
        .client
        .rpc("session.catalog", json!({"withInternal":true}))
        .await;
    assert_ok(&with_internal);
    let ids = listed(&with_internal);
    assert!(
        ids.contains(&internal) && !ids.contains(&automation),
        "{ids:?}"
    );
    assert_eq!(row(&with_internal, &internal)["origin"], "internal");

    let both = served
        .client
        .rpc(
            "session.catalog",
            json!({"withInternal":true,"withAutomationSessions":true}),
        )
        .await;
    assert_ok(&both);
    let ids = listed(&both);
    assert!(
        ids.contains(&internal) && ids.contains(&automation),
        "{ids:?}"
    );

    let summaries = served.client.rpc("session.summaries", json!({})).await;
    assert_ok(&summaries);
    let found = summaries["result"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["sessionId"] == automation)
        .unwrap_or_else(|| panic!("session.summaries lists it: {summaries}"))
        .clone();
    assert_eq!(found["origin"], "automation");
    assert!(found.get("parentSessionId").is_none(), "{found}");

    let attached = served
        .client
        .rpc("session.attach", json!({"sessionId":automation}))
        .await;
    assert_ok(&attached);
    assert_eq!(attached["result"]["origin"], "automation");

    served.server.shutdown();
    served.server.join().await.unwrap();
}

/// #1421: the automation filter is part of the cursor's filter set, so a
/// cursor taken under one value is refused under the other and continues
/// under its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn automation_filter_cursor_belongs_to_one_filter_set() {
    use super::sessions;
    let store = Store::new();
    let mut served = sessions::serve_sessions(Some(store.database())).await;
    // The `sessions` consumer mounts with a Session of this test's own; it is
    // not a launch, so it stays out of the automation pages below.
    assert_ok(&served.client.rpc("session.create", create(json!([]))).await);
    for _ in 0..3 {
        served
            .sessions
            .ok(
                "launch",
                json!({"cwd":std::env::temp_dir(),"origin":"automation"}),
            )
            .await;
    }
    let first = served
        .client
        .rpc(
            "session.catalog",
            json!({"limit":1,"withAutomationSessions":true}),
        )
        .await;
    assert_ok(&first);
    let cursor = first["result"]["nextCursor"].as_str().unwrap().to_owned();
    for params in [
        json!({"limit":1,"cursor":cursor}),
        json!({"limit":1,"cursor":cursor,"withAutomationSessions":false}),
    ] {
        let reply = served.client.rpc("session.catalog", params).await;
        assert_eq!(reply["error"]["code"], -32602, "{reply}");
        assert_eq!(
            reply["error"]["data"]["appError"], "invalid_params",
            "{reply}"
        );
    }
    let automation_rows = |page: &Value| -> Vec<String> {
        page["result"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["origin"] == "automation")
            .map(|row| row["sessionId"].as_str().unwrap().to_owned())
            .collect()
    };
    let mut pages = automation_rows(&first);
    let mut next = Some(cursor);
    while let Some(cursor) = next {
        let page = served
            .client
            .rpc(
                "session.catalog",
                json!({"limit":1,"cursor":cursor,"withAutomationSessions":true}),
            )
            .await;
        assert_ok(&page);
        pages.extend(automation_rows(&page));
        next = page["result"]["nextCursor"].as_str().map(str::to_owned);
    }
    let mut unique = pages.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(
        unique.len(),
        3,
        "the pages hold every automation Session once: {pages:?}"
    );
    served.server.shutdown();
    served.server.join().await.unwrap();
}

/// #1421: the automation filter is one more condition of the same query, so a
/// page behind hidden rows still fills from the activity index.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_automation_filter_stops_in_index_order() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("session.create", create(json!([]))).await);
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
    let connection = store.connection();
    for (index, origin) in [(0, "automation"), (1, "client"), (2, "automation")] {
        connection
            .execute(
                "INSERT INTO agent_sessions (session_id, config, created_at_ms, origin) \
                 SELECT ?1, config, created_at_ms, ?2 FROM agent_sessions LIMIT 1",
                params![format!("plan-{index}"), origin],
            )
            .unwrap();
        initialize_session_catalog(&connection, &format!("plan-{index}")).unwrap();
    }
    let plan = |sql: &str| -> Vec<String> {
        connection
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap()
            .query_map([], |row| row.get(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    };
    for (index, extra) in [
        ("session_catalog_by_activity", ""),
        ("session_catalog_with_preview", "c.preview IS NOT NULL AND "),
    ] {
        let lines = plan(&format!(
            "SELECT c.session_id FROM session_catalog c INDEXED BY {index} \
             CROSS JOIN agent_sessions s ON s.session_id=c.session_id \
             WHERE {extra}s.origin != 'internal' AND s.origin != 'acp' AND s.origin != 'automation' \
             ORDER BY c.updated_at_ms DESC, c.session_id LIMIT 51"
        ));
        assert!(
            lines.iter().any(|line| line.contains(index)),
            "{index}: {lines:?}"
        );
        assert!(
            !lines.iter().any(|line| line.contains("TEMP B-TREE")),
            "{index}: a filtered page must stop in index order: {lines:?}"
        );
    }
}

/// #1421: a `sessions.launch` without `origin` stays `internal`, so a Workflow
/// stage keeps its default hiding. This is the executable form of the decision
/// that only Scheduler opts in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_flow_stage_keeps_its_default_hiding_without_a_declared_origin() {
    use super::sessions;
    let store = Store::new();
    let mut served = sessions::serve_sessions(Some(store.database())).await;
    // The `sessions` consumer mounts with the first Session; this one is not
    // a launch, so it stays out of the assertions below.
    assert_ok(&served.client.rpc("session.create", create(json!([]))).await);
    let stage = served
        .sessions
        .ok("launch", json!({"cwd":std::env::temp_dir()}))
        .await;
    let stage = stage["sessionId"].as_str().unwrap().to_owned();
    let listed = |value: &Value| -> Vec<String> {
        value["result"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["sessionId"].as_str().unwrap().to_owned())
            .collect()
    };
    for params in [json!({}), json!({"withAutomationSessions":true})] {
        let page = served.client.rpc("session.catalog", params.clone()).await;
        assert_ok(&page);
        assert!(
            !listed(&page).contains(&stage),
            "a stage is absent from {params}: {page}"
        );
    }
    let with_internal = served
        .client
        .rpc("session.catalog", json!({"withInternal":true}))
        .await;
    assert_ok(&with_internal);
    assert!(
        listed(&with_internal).contains(&stage),
        "withInternal lists the stage: {with_internal}"
    );
    let row = with_internal["result"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["sessionId"] == stage)
        .unwrap();
    assert_eq!(row["origin"], "internal");
    served.server.shutdown();
    served.server.join().await.unwrap();
}

/// #557: a Session's creation origin is reported by every read, the catalog
/// lists conversations by default, and both classes are opt-in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_reports_creation_origins_and_filters_the_hidden_classes() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.catalog.origins"))
    );
    let conversation = client.rpc("session.create", create(json!([]))).await;
    assert_ok(&conversation);
    let conversation = conversation["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let declared = client
        .rpc(
            "session.create",
            json!({"cwd":std::env::temp_dir(),"tools":[],"origin":"acp"}),
        )
        .await;
    assert_ok(&declared);
    let acp = declared["result"]["sessionId"].as_str().unwrap().to_owned();
    let forked = client
        .rpc("session.fork", json!({"sessionId":acp,"at":0}))
        .await;
    assert_ok(&forked);
    let forked = forked["result"]["sessionId"].as_str().unwrap().to_owned();
    for origin in ["internal", "unknown", "other"] {
        let refused = client
            .rpc(
                "session.create",
                json!({"cwd":std::env::temp_dir(),"tools":[],"origin":origin}),
            )
            .await;
        assert_eq!(refused["error"]["code"], -32602, "{origin}: {refused}");
    }
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
    let child = "internal-child".to_owned();
    let mut connection = store.connection();
    let tx = connection.transaction().unwrap();
    tx.execute(
        "INSERT INTO agent_sessions (session_id, config, created_at_ms, leader_session_id, origin) SELECT ?1, config, created_at_ms, session_id, 'internal' FROM agent_sessions WHERE session_id=?2",
        params![child, conversation],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO session_owners SELECT ?1, agent_id, protocol_version FROM session_owners WHERE session_id=?2",
        params![child, conversation],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO timeline_branches VALUES (?1,'main','{\"id\":\"main\"}',0)",
        [&child],
    )
    .unwrap();
    initialize_session_catalog(&tx, &child).unwrap();
    initialize_session_member_index(&tx, &child).unwrap();
    tx.commit().unwrap();

    let plan: Vec<String> = connection
        .prepare(
            "EXPLAIN QUERY PLAN SELECT c.session_id FROM session_catalog c \
             INDEXED BY session_catalog_by_activity \
             CROSS JOIN agent_sessions s ON s.session_id=c.session_id \
             WHERE s.origin != 'internal' AND s.origin != 'acp' \
             ORDER BY c.updated_at_ms DESC, c.session_id LIMIT 51",
        )
        .unwrap()
        .query_map([], |row| row.get(3))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert!(
        plan.iter()
            .any(|line| line.contains("session_catalog_by_activity")),
        "{plan:?}"
    );
    assert!(
        !plan.iter().any(|line| line.contains("TEMP B-TREE")),
        "a filtered page must stop in index order, not sort the store: {plan:?}"
    );

    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let listed = |value: &Value| -> Vec<String> {
        value["result"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["sessionId"].as_str().unwrap().to_owned())
            .collect()
    };
    let page = client.rpc("session.catalog", json!({})).await;
    assert_ok(&page);
    let ids = listed(&page);
    assert!(
        ids.contains(&conversation) && ids.contains(&forked),
        "{ids:?}"
    );
    assert!(!ids.contains(&acp) && !ids.contains(&child), "{ids:?}");
    let row = |page: &Value, id: &str| -> Value {
        page["result"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["sessionId"] == id)
            .unwrap_or_else(|| panic!("{id} is missing from the catalog page"))
            .clone()
    };
    assert_eq!(row(&page, &conversation)["origin"], "client");
    assert_eq!(row(&page, &forked)["origin"], "client");
    assert!(row(&page, &forked).get("parentSessionId").is_none());

    let with_acp = client
        .rpc("session.catalog", json!({"withAcpSessions":true}))
        .await;
    assert_ok(&with_acp);
    let ids = listed(&with_acp);
    assert!(ids.contains(&acp) && !ids.contains(&child), "{ids:?}");
    assert_eq!(row(&with_acp, &acp)["origin"], "acp");

    let with_internal = client
        .rpc("session.catalog", json!({"withInternal":true}))
        .await;
    assert_ok(&with_internal);
    let ids = listed(&with_internal);
    assert!(ids.contains(&child) && !ids.contains(&acp), "{ids:?}");
    let child_row = row(&with_internal, &child);
    assert_eq!(child_row["origin"], "internal");
    assert_eq!(child_row["parentSessionId"], conversation);

    let attached = client.rpc("session.attach", json!({"sessionId":acp})).await;
    assert_ok(&attached);
    assert_eq!(attached["result"]["origin"], "acp");
    assert!(attached["result"].get("parentSessionId").is_none());
    let attached = client
        .rpc("session.attach", json!({"sessionId":child}))
        .await;
    assert_ok(&attached);
    assert_eq!(attached["result"]["origin"], "internal");
    assert_eq!(attached["result"]["parentSessionId"], conversation);

    let summaries = client.rpc("session.summaries", json!({})).await;
    assert_ok(&summaries);
    let rows = summaries["result"].as_array().unwrap();
    let found = |id: &str| -> Value {
        rows.iter()
            .find(|row| row["sessionId"] == id)
            .unwrap_or_else(|| panic!("{id} is missing from session.summaries"))
            .clone()
    };
    assert_eq!(found(&child)["origin"], "internal");
    assert_eq!(found(&acp)["origin"], "acp");
    assert_eq!(found(&conversation)["origin"], "client");

    let cursor = client
        .rpc("session.catalog", json!({"limit":1,"withAcpSessions":true}))
        .await;
    assert_ok(&cursor);
    let cursor = cursor["result"]["nextCursor"].as_str().unwrap().to_owned();
    for params in [
        json!({"limit":1,"cursor":cursor}),
        json!({"limit":1,"cursor":cursor,"withAcpSessions":true,"withInternal":true}),
    ] {
        let reply = client.rpc("session.catalog", params).await;
        assert_eq!(reply["error"]["code"], -32602, "{reply}");
    }
    let continued = client
        .rpc(
            "session.catalog",
            json!({"limit":1,"cursor":cursor,"withAcpSessions":true}),
        )
        .await;
    assert_ok(&continued);
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

/// #557: both class filters are conditions of the catalog query, so a page
/// behind 2000 hidden Sessions still fills with the rows the client shows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_filters_creation_origin_before_the_page_boundary() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let seed = client.rpc("session.create", create(json!([]))).await;
    assert_ok(&seed);
    let seed = seed["result"]["sessionId"].as_str().unwrap().to_owned();
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
    let mut connection = store.connection();
    let tx = connection.transaction().unwrap();
    let seed_row = |tx: &rusqlite::Transaction<'_>,
                    id: &str,
                    created: i64,
                    origin: &str,
                    cwd: &str| {
        tx.execute(
            "INSERT INTO agent_sessions (session_id, config, created_at_ms, origin) SELECT ?1, config, ?3, ?4 FROM agent_sessions WHERE session_id=?2",
            params![id, seed, created, origin],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO session_owners SELECT ?1, agent_id, protocol_version FROM session_owners WHERE session_id=?2",
            params![id, seed],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO timeline_branches VALUES (?1,'main','{\"id\":\"main\"}',0)",
            [id],
        )
        .unwrap();
        initialize_session_catalog(tx, id).unwrap();
        tx.execute(
            "UPDATE session_catalog SET cwd=?2 WHERE session_id=?1",
            params![id, cwd],
        )
        .unwrap();
    };
    for index in 0..2000 {
        seed_row(
            &tx,
            &format!("internal-{index:04}"),
            9_000_000_000_000 + i64::from(index),
            "internal",
            &format!("/internal/{index}"),
        );
    }
    for index in 0..60 {
        seed_row(
            &tx,
            &format!("conversation-{index:02}"),
            8_000_000_000_000 + i64::from(index),
            "client",
            &format!("/conversation/{index}"),
        );
    }
    tx.commit().unwrap();

    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let start = std::time::Instant::now();
    let page = client.rpc("session.catalog", json!({"limit":50})).await;
    eprintln!(
        "2060 Sessions, 2000 internal in front: default first page {:?}",
        start.elapsed()
    );
    assert_ok(&page);
    let ids: Vec<String> = page["result"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["sessionId"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        ids.len(),
        50,
        "the page must be full of rows the client shows"
    );
    assert!(
        ids.iter().all(|id| id.starts_with("conversation-")),
        "{ids:?}"
    );
    let internal = client
        .rpc("session.catalog", json!({"limit":50,"withInternal":true}))
        .await;
    assert_ok(&internal);
    assert!(
        internal["result"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["sessionId"].as_str().unwrap().starts_with("internal-")),
        "{internal}"
    );
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

/// #920: `cwd` accepts a set of workspaces, and one page lists all of them in
/// activity order.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_lists_and_pages_a_set_of_workspaces() {
    let store = seeded_workspace_store(&[("/workspace/a", 1000), ("/workspace/b", 2000)]).await;
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.catalog.workspaces")),
        "a store-backed daemon advertises the set"
    );
    let listed = |value: &Value| -> Vec<String> {
        value["result"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["sessionId"].as_str().unwrap().to_owned())
            .collect()
    };
    let first = client
        .rpc(
            "session.catalog",
            json!({"cwd":["/workspace/a","/workspace/b"],"limit":4}),
        )
        .await;
    assert_ok(&first);
    assert_eq!(
        listed(&first),
        ["b-2", "b-1", "b-0", "a-2"],
        "the set lists both workspaces in activity order"
    );
    let cursor = first["result"]["nextCursor"].as_str().unwrap().to_owned();
    let second = client
        .rpc(
            "session.catalog",
            json!({"cwd":["/workspace/a","/workspace/b"],"limit":4,"cursor":cursor}),
        )
        .await;
    assert_ok(&second);
    assert_eq!(listed(&second), ["a-1", "a-0"]);
    assert!(second["result"].get("nextCursor").is_none());
    let one = client
        .rpc("session.catalog", json!({"cwd":"/workspace/a"}))
        .await;
    assert_ok(&one);
    assert_eq!(listed(&one), ["a-2", "a-1", "a-0"]);
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

/// A cursor continues under the set it was taken under and no other: the set
/// compares in canonical order, so a reordered set and a one-element list are
/// the same filter.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_cursor_belongs_to_one_set_of_workspaces() {
    let store = seeded_workspace_store(&[("/workspace/a", 1000), ("/workspace/b", 2000)]).await;
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let first = client
        .rpc(
            "session.catalog",
            json!({"cwd":["/workspace/a","/workspace/b"],"limit":2}),
        )
        .await;
    assert_ok(&first);
    let cursor = first["result"]["nextCursor"].as_str().unwrap().to_owned();
    for params in [
        json!({"cwd":["/workspace/a","/workspace/c"],"limit":2,"cursor":cursor}),
        json!({"cwd":"/workspace/a","limit":2,"cursor":cursor}),
    ] {
        let reply = client.rpc("session.catalog", params).await;
        assert_eq!(reply["error"]["code"], -32602, "{reply}");
    }
    let reordered = client
        .rpc(
            "session.catalog",
            json!({"cwd":["/workspace/b","/workspace/a"],"limit":2,"cursor":cursor}),
        )
        .await;
    assert_ok(&reordered);
    let single = client
        .rpc("session.catalog", json!({"cwd":"/workspace/a","limit":1}))
        .await;
    assert_ok(&single);
    let cursor = single["result"]["nextCursor"].as_str().unwrap().to_owned();
    let listed = client
        .rpc(
            "session.catalog",
            json!({"cwd":["/workspace/a"],"limit":1,"cursor":cursor}),
        )
        .await;
    assert_ok(&listed);
    assert_eq!(listed["result"]["sessions"][0]["sessionId"], "a-1");
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

/// A `cwd` the catalog cannot read as a set is refused as invalid parameters.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_refuses_a_cwd_that_is_not_a_set_of_workspaces() {
    let store = seeded_workspace_store(&[("/workspace/a", 1000)]).await;
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    for cwd in [json!([]), json!(["/workspace/a", 7])] {
        let reply = client.rpc("session.catalog", json!({"cwd":cwd})).await;
        assert_eq!(reply["error"]["code"], -32602, "{reply}");
        assert_eq!(reply["error"]["data"]["appError"], "invalid_params");
    }
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

/// A daemon without a native store has no catalog, so it lists no set of
/// workspaces either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_workspaces_is_not_advertised_without_native_storage() {
    let server = launch(Arc::new(MockTools), ServerConfig::default()).await;
    let client = Client::new_version(&server, false, 3).await;
    assert!(
        !client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.catalog.workspaces"))
    );
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

/// A store holding three Sessions in each of `workspaces`, in the activity
/// order `workspaces` gives: the later workspace's Sessions come first.
async fn seeded_workspace_store(workspaces: &[(&str, i64)]) -> Store {
    let rows = workspaces
        .iter()
        .flat_map(|(workspace, created)| {
            (0..3).map(move |index| {
                (
                    format!(
                        "{}-{index}",
                        workspace.rsplit('/').next().unwrap_or_default()
                    ),
                    (*workspace).to_owned(),
                    created + i64::from(index),
                )
            })
        })
        .collect::<Vec<_>>();
    seeded_store(&rows).await
}

/// A store holding one Session per `(id, workspace, activity)` row, in the
/// activity order the rows give: the later time lists first.
async fn seeded_store(rows: &[(String, String, i64)]) -> Store {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let seed = client.rpc("session.create", create(json!([]))).await;
    assert_ok(&seed);
    let seed = seed["result"]["sessionId"].as_str().unwrap().to_owned();
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
    let mut connection = store.connection();
    let tx = connection.transaction().unwrap();
    for (id, workspace, activity) in rows {
        tx.execute(
            "INSERT INTO agent_sessions (session_id, config, created_at_ms) SELECT ?1, config, ?3 FROM agent_sessions WHERE session_id=?2",
            params![id, seed, activity],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO session_owners SELECT ?1, agent_id, protocol_version FROM session_owners WHERE session_id=?2",
            params![id, seed],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO timeline_branches VALUES (?1,'main','{\"id\":\"main\"}',0)",
            [id],
        )
        .unwrap();
        initialize_session_catalog(&tx, id).unwrap();
        tx.execute(
            "UPDATE session_catalog SET cwd=?2 WHERE session_id=?1",
            params![id, workspace],
        )
        .unwrap();
    }
    tx.commit().unwrap();
    store
}

/// The `updatedAt` row of `id` in one listing method's reply.
async fn listed_updated_at(client: &mut Client, id: &str, method: &str) -> i64 {
    let reply = client.rpc(method, json!({})).await;
    let rows = match &reply["result"] {
        Value::Array(rows) => rows,
        Value::Object(_) => reply["result"]["sessions"]
            .as_array()
            .unwrap_or_else(|| panic!("{method} reply: {reply}")),
        _ => panic!("{method} reply: {reply}"),
    };
    rows.iter()
        .find(|entry| entry["sessionId"] == id)
        .unwrap_or_else(|| panic!("{id} is missing from {method}: {reply}"))["updatedAt"]
        .as_u64()
        .unwrap() as i64
}

/// #1099: a Session's activity time follows its own activity. A Session
/// created and never written to sits at its creation time; a user message
/// moves the row while its turn still runs, and the completed turn moves it
/// again; and both listings report the same value.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_activity_time_follows_user_activity_not_housekeeping() {
    use super::deletion::{eventually, turn};
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create(json!([]))).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();

    // The stored projection and the newest activity event on `main`.
    let row = || -> i64 {
        store
            .connection()
            .query_row(
                "SELECT updated_at_ms FROM session_catalog WHERE session_id=?1",
                [&id],
                |row| row.get(0),
            )
            .unwrap()
    };
    let activity = || -> i64 {
        store
            .connection()
            .query_row(
                "SELECT json_extract(body, '$.record.event.create_at') FROM timeline_events \
                 WHERE session_id=?1 AND branch_id='main' \
                   AND kind IN ('input/message','turn/end','branch/create','session/forked') \
                   AND NOT (kind='input/message' AND json_extract(body,'$.record.event.data.user') IS NULL) \
                 ORDER BY sequence DESC LIMIT 1",
                [&id],
                |row| row.get(0),
            )
            .unwrap()
    };

    // A Session created and never written to sits at its creation time, in
    // both listings.
    let creation_time = row();
    assert_eq!(
        listed_updated_at(&mut client, &id, "session.summaries").await,
        creation_time
    );
    assert_eq!(
        listed_updated_at(&mut client, &id, "session.catalog").await,
        creation_time
    );

    // A user message moves the row to its own time while the turn runs; the
    // value is the same in the projection and both listings. The turn's
    // `tool:wait` holds it 400 ms, so the row is read between the message's
    // commit and the turn's end.
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"tool:wait {\"millis\":400}"}),
            )
            .await,
    );
    eventually("the input message moves the activity row", || {
        row() > creation_time
    })
    .await;
    let message_time = activity();
    assert!(message_time > creation_time);
    assert_eq!(row(), message_time);
    assert_eq!(
        listed_updated_at(&mut client, &id, "session.summaries").await,
        message_time
    );
    assert_eq!(
        listed_updated_at(&mut client, &id, "session.catalog").await,
        message_time
    );
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
            .await,
    );

    // The completed turn moves it again.
    let end_time = activity();
    assert!(end_time > message_time);
    assert_eq!(row(), end_time);
    assert_eq!(
        listed_updated_at(&mut client, &id, "session.summaries").await,
        end_time
    );
    assert_eq!(
        listed_updated_at(&mut client, &id, "session.catalog").await,
        end_time
    );

    // Another full turn moves it the same way.
    turn(&mut client, &id, "second turn").await;
    let second = activity();
    assert!(second > end_time);
    assert_eq!(row(), second);
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_can_list_acp_history_independently_of_closed_and_preview_state() {
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let workspace = store.0.join("needle");
    std::fs::create_dir(&workspace).unwrap();
    let mut ids = std::collections::BTreeMap::new();
    for (name, origin, preview, closed) in [
        ("chat", "client", true, false),
        ("closed-chat", "client", true, true),
        ("empty-chat", "client", false, false),
        ("acp", "acp", true, false),
        ("closed-acp", "acp", true, true),
        ("empty-acp", "acp", false, false),
        ("closed-empty-acp", "acp", false, true),
        ("other-workspace", "acp", true, true),
    ] {
        let cwd = if name == "other-workspace" {
            &store.0
        } else {
            &workspace
        };
        let created = client
            .rpc(
                "session.create",
                json!({"cwd":cwd,"tools":[],"origin":origin}),
            )
            .await;
        assert_ok(&created);
        let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
        if preview {
            super::deletion::turn(&mut client, &id, name).await;
        }
        if closed {
            assert_ok(&client.rpc("session.close", json!({"sessionId":id})).await);
        }
        ids.insert(name, id);
    }
    for (history, acp, expected) in [
        (false, true, vec!["chat", "acp"]),
        (true, false, vec!["chat"]),
        (
            true,
            true,
            vec!["chat", "acp", "closed-acp", "empty-acp", "closed-empty-acp"],
        ),
    ] {
        let mut request = json!({"limit":1,"cwd":workspace,"query":"needle","withPreview":true,
            "withAcpSessions":acp,"withAcpHistory":history});
        let mut found = std::collections::BTreeSet::new();
        loop {
            let page = client.rpc("session.catalog", request.clone()).await;
            assert_ok(&page);
            let rows = page["result"]["sessions"].as_array().unwrap();
            assert_eq!(rows.len(), 1, "filters apply before each page: {page}");
            for row in rows {
                let id = row["sessionId"].as_str().unwrap();
                assert!(
                    found.insert(id.to_owned()),
                    "no duplicate across pages: {id}"
                );
                let name = ids
                    .iter()
                    .find(|(_, value)| value.as_str() == id)
                    .unwrap()
                    .0;
                assert_eq!(row["closed"], name.starts_with("closed-"));
            }
            let Some(cursor) = page["result"]["nextCursor"].as_str() else {
                break;
            };
            if history && acp {
                let mut changed = request.clone();
                changed["cursor"] = cursor.into();
                changed["withAcpHistory"] = json!(false);
                let refused = client.rpc("session.catalog", changed).await;
                assert_eq!(refused["error"]["code"], -32602, "{refused}");
            }
            request["cursor"] = cursor.into();
        }
        assert_eq!(
            found,
            expected.iter().map(|name| ids[name].clone()).collect()
        );
    }
    let summaries = client.rpc("session.summaries", json!({})).await;
    assert_ok(&summaries);
    assert!(
        !summaries["result"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["sessionId"] == ids["closed-acp"])
    );
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

/// #1171: a Session this daemon closed stays out of the catalog until the
/// read asks for it; `includeClosed` lists it marked `closed`, an unknown
/// parameter is still refused, and a restart forgets the close, so the
/// default read lists the Session again with no closed mark.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_lists_a_closed_session_only_when_asked() {
    use super::deletion;
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let open = deletion::session(&mut client).await;
    let closed = deletion::session(&mut client).await;
    assert_ok(
        &client
            .rpc("session.close", json!({"sessionId":closed}))
            .await,
    );
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.catalog.includeClosed")),
        "the feature is advertised: {:?}",
        client.features
    );

    let page = client.rpc("session.catalog", json!({})).await;
    assert_ok(&page);
    let rows = page["result"]["sessions"].as_array().unwrap();
    assert!(
        rows.iter().any(|row| row["sessionId"] == open),
        "the open Session is listed: {page}"
    );
    assert!(
        !rows.iter().any(|row| row["sessionId"] == closed),
        "the closed Session is not listed: {page}"
    );
    assert!(
        rows.iter().all(|row| row["closed"] == false),
        "every row carries closed: {page}"
    );

    let including = client
        .rpc("session.catalog", json!({"includeClosed":true}))
        .await;
    assert_ok(&including);
    let rows = including["result"]["sessions"].as_array().unwrap();
    let row = rows
        .iter()
        .find(|row| row["sessionId"] == closed)
        .unwrap_or_else(|| panic!("the closed Session is listed: {including}"));
    assert_eq!(row["closed"], true, "{including}");
    assert!(
        rows.iter()
            .filter(|row| row["sessionId"] != closed)
            .all(|row| row["closed"] == false),
        "{including}"
    );

    let refused = client
        .rpc("session.catalog", json!({"unknownField":true}))
        .await;
    assert_eq!(refused["error"]["code"], -32602, "{refused}");
    assert_eq!(
        refused["error"]["data"]["appError"], "invalid_params",
        "{refused}"
    );

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();

    // The closed flag is process-local: a daemon that restarts on the same
    // store lists the Session again, with no closed mark.
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let page = client.rpc("session.catalog", json!({})).await;
    assert_ok(&page);
    let rows = page["result"]["sessions"].as_array().unwrap();
    let row = rows
        .iter()
        .find(|row| row["sessionId"] == closed)
        .unwrap_or_else(|| panic!("the restarted daemon lists it: {page}"));
    assert_eq!(row["closed"], false, "{page}");
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

/// #1171: `includeClosed` is part of the cursor's filter set, so a cursor
/// taken under one filter is refused by the other and continues under its
/// own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_cursor_belongs_to_one_include_closed_filter() {
    use super::deletion;
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    for _ in 0..3 {
        deletion::session(&mut client).await;
    }
    let first = client.rpc("session.catalog", json!({"limit":1})).await;
    assert_ok(&first);
    let open_cursor = first["result"]["nextCursor"].as_str().unwrap().to_owned();
    let first_including = client
        .rpc("session.catalog", json!({"limit":1,"includeClosed":true}))
        .await;
    assert_ok(&first_including);
    let closed_cursor = first_including["result"]["nextCursor"]
        .as_str()
        .unwrap()
        .to_owned();
    for params in [
        json!({"limit":1,"cursor":open_cursor,"includeClosed":true}),
        json!({"limit":1,"cursor":closed_cursor}),
    ] {
        let reply = client.rpc("session.catalog", params).await;
        assert_eq!(reply["error"]["code"], -32602, "{reply}");
        assert_eq!(
            reply["error"]["data"]["appError"], "invalid_params",
            "{reply}"
        );
    }
    assert_ok(
        &client
            .rpc("session.catalog", json!({"limit":1,"cursor":open_cursor}))
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.catalog",
                json!({"limit":1,"cursor":closed_cursor,"includeClosed":true}),
            )
            .await,
    );
    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

/// #2246: `sessionIds` is one more condition of the catalog query, so a
/// client that knows the rows it needs reads them in one bounded read — in
/// the catalog's own order, with the ids it hides or the store does not hold
/// absent — instead of walking pages and indexing them itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_lists_named_session_ids_in_catalog_order() {
    let rows = (0..60)
        .map(|index| {
            (
                format!("s-{index:02}"),
                "/workspace/a".to_owned(),
                1000 + i64::from(index),
            )
        })
        .collect::<Vec<_>>();
    let store = seeded_store(&rows).await;
    store
        .connection()
        .execute(
            "UPDATE agent_sessions SET origin='internal' WHERE session_id='s-00'",
            [],
        )
        .unwrap();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.catalog.sessionIds")),
        "the feature is advertised: {:?}",
        client.features
    );
    let listed = |value: &Value| -> Vec<String> {
        value["result"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["sessionId"].as_str().unwrap().to_owned())
            .collect()
    };

    let page = client
        .rpc(
            "session.catalog",
            json!({"sessionIds":["s-01","s-00","s-58"]}),
        )
        .await;
    assert_ok(&page);
    assert_eq!(
        listed(&page),
        ["s-58", "s-01"],
        "the rows come in catalog order, past the first page of 50, and the internal id stays hidden: {page}"
    );

    let missing = client
        .rpc(
            "session.catalog",
            json!({"sessionIds":["s-58","absent","s-01"]}),
        )
        .await;
    assert_ok(&missing);
    assert_eq!(
        listed(&missing),
        ["s-58", "s-01"],
        "an id the store does not hold is absent: {missing}"
    );

    let hidden = client
        .rpc("session.catalog", json!({"sessionIds":["s-00"]}))
        .await;
    assert_ok(&hidden);
    assert!(
        listed(&hidden).is_empty(),
        "the default read hides the internal id: {hidden}"
    );
    let with_internal = client
        .rpc(
            "session.catalog",
            json!({"sessionIds":["s-00","s-01"],"withInternal":true}),
        )
        .await;
    assert_ok(&with_internal);
    assert_eq!(
        listed(&with_internal),
        ["s-01", "s-00"],
        "the ids it asks for join the filters it sends: {with_internal}"
    );

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

/// #2246: a named id this daemon closed stays out of a default read, and
/// `includeClosed` lists it beside the open ids.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_lists_a_named_closed_session_only_when_asked() {
    use super::deletion;
    let store = Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let open = deletion::session(&mut client).await;
    let closed = deletion::session(&mut client).await;
    assert_ok(
        &client
            .rpc("session.close", json!({"sessionId":closed}))
            .await,
    );

    let page = client
        .rpc("session.catalog", json!({"sessionIds":[&open, &closed]}))
        .await;
    assert_ok(&page);
    let rows = page["result"]["sessions"].as_array().unwrap();
    assert_eq!(
        rows.iter()
            .map(|row| row["sessionId"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [open.as_str()],
        "the closed id is absent unless the read asks for it: {page}"
    );

    let including = client
        .rpc(
            "session.catalog",
            json!({"sessionIds":[&open, &closed],"includeClosed":true}),
        )
        .await;
    assert_ok(&including);
    let rows = including["result"]["sessions"].as_array().unwrap();
    let row = rows
        .iter()
        .find(|row| row["sessionId"] == closed.as_str())
        .unwrap_or_else(|| panic!("the closed id is listed: {including}"));
    assert_eq!(row["closed"], true, "{including}");
    assert!(
        rows.iter()
            .any(|row| row["sessionId"] == open.as_str() && row["closed"] == false),
        "the open id is listed unclosed: {including}"
    );

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

/// #2246: the id set is bounded at the page limit's maximum and refused, not
/// clamped, above it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_refuses_an_unbounded_or_malformed_session_id_set() {
    let store = seeded_store(&[("s-00".to_owned(), "/workspace/a".to_owned(), 1000)]).await;
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let ids = |count: usize| -> Vec<String> {
        (0..count).map(|index| format!("cap-{index:03}")).collect()
    };

    let accepted = client
        .rpc("session.catalog", json!({"sessionIds":ids(200)}))
        .await;
    assert_ok(&accepted);
    assert!(
        accepted["result"]["sessions"]
            .as_array()
            .unwrap()
            .is_empty(),
        "ids the store does not hold answer no rows: {accepted}"
    );
    let repeated = client
        .rpc("session.catalog", json!({"sessionIds":["s-00","s-00"]}))
        .await;
    assert_ok(&repeated);
    assert_eq!(
        repeated["result"]["sessions"][0]["sessionId"], "s-00",
        "a repeated id is one filter entry: {repeated}"
    );

    let refused = client
        .rpc("session.catalog", json!({"sessionIds":ids(201)}))
        .await;
    assert_eq!(refused["error"]["code"], -32602, "{refused}");
    assert_eq!(
        refused["error"]["data"]["appError"], "invalid_params",
        "{refused}"
    );
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("200"),
        "the refusal names the bound: {refused}"
    );
    let duplicated = client
        .rpc("session.catalog", json!({"sessionIds":vec!["s-00"; 201]}))
        .await;
    assert_eq!(
        duplicated["error"]["code"], -32602,
        "the bound counts submitted entries before deduplication: {duplicated}"
    );
    assert_eq!(
        duplicated["error"]["data"]["appError"], "invalid_params",
        "{duplicated}"
    );

    for session_ids in [json!([]), json!(["s-00", 7]), json!("s-00")] {
        let reply = client
            .rpc("session.catalog", json!({"sessionIds":session_ids}))
            .await;
        assert_eq!(reply["error"]["code"], -32602, "{reply}");
        assert_eq!(
            reply["error"]["data"]["appError"], "invalid_params",
            "{reply}"
        );
    }

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

/// #2246: the id set is part of the cursor's filter set and compares as a
/// set, so a reordered or repeated list continues its page and another set
/// does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_cursor_belongs_to_one_set_of_session_ids() {
    let rows = (0..3)
        .map(|index| {
            (
                format!("s-{index:02}"),
                "/workspace/a".to_owned(),
                1000 + i64::from(index),
            )
        })
        .collect::<Vec<_>>();
    let store = seeded_store(&rows).await;
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let first = client
        .rpc(
            "session.catalog",
            json!({"sessionIds":["s-00","s-01","s-02"],"limit":1}),
        )
        .await;
    assert_ok(&first);
    let cursor = first["result"]["nextCursor"].as_str().unwrap().to_owned();

    for params in [
        json!({"sessionIds":["s-00","s-02"],"limit":1,"cursor":cursor}),
        json!({"limit":1,"cursor":cursor}),
    ] {
        let reply = client.rpc("session.catalog", params).await;
        assert_eq!(reply["error"]["code"], -32602, "{reply}");
        assert_eq!(
            reply["error"]["data"]["appError"], "invalid_params",
            "{reply}"
        );
    }

    let reordered = client
        .rpc(
            "session.catalog",
            json!({"sessionIds":["s-02","s-00","s-01","s-00"],"limit":1,"cursor":cursor}),
        )
        .await;
    assert_ok(&reordered);
    assert_eq!(
        reordered["result"]["sessions"][0]["sessionId"], "s-01",
        "the same set in another order continues the page: {reordered}"
    );

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

/// #2246: a read that names Session ids seeks the set by the catalog's
/// primary key and sorts only those rows, so its cost follows the set and the
/// page rather than the catalog's size. The activity index the unfiltered read
/// needs is what would scan the whole store for a named set, and the control
/// below shows that.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_session_id_filter_seeks_the_named_set_instead_of_scanning_the_catalog() {
    let store = seeded_store(&[
        ("s-00".to_owned(), "/workspace/a".to_owned(), 1000),
        ("s-01".to_owned(), "/workspace/a".to_owned(), 2000),
        ("s-02".to_owned(), "/workspace/a".to_owned(), 3000),
    ])
    .await;
    let connection = store.connection();
    let plan = |sql: &str| -> Vec<String> {
        connection
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap()
            .query_map([json!(["s-01"]).to_string()], |row| row.get(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    };
    let select = "SELECT c.session_id AS session_id, c.updated_at_ms AS updated_at_ms \
                  FROM session_catalog c \
                  CROSS JOIN agent_sessions s ON s.session_id=c.session_id \
                  WHERE c.session_id IN (SELECT value FROM json_each(?1))";
    let page = format!("{select} ORDER BY updated_at_ms DESC, session_id LIMIT 51");
    let continuation = format!(
        "{select} AND c.updated_at_ms=3000 AND c.session_id>'s-00' \
         UNION ALL {select} AND c.updated_at_ms<3000 \
         ORDER BY updated_at_ms DESC, session_id LIMIT 51"
    );
    let listed = plan(&page);
    assert!(
        listed.iter().any(|line| line.contains("SEARCH c")),
        "the named set is looked up: {listed:?}"
    );
    assert!(
        !listed.iter().any(|line| line.contains("SCAN c")),
        "the named set must not scan the catalog: {listed:?}"
    );
    assert!(
        !listed
            .iter()
            .any(|line| line.contains("session_catalog_by_activity")),
        "a named page seeks the set by the primary key: {listed:?}"
    );
    let continued = plan(&continuation);
    assert!(
        !continued.iter().any(|line| line.contains("SCAN c")),
        "a named set's continuation seeks, never scans the catalog: {continued:?}"
    );
    assert!(
        continued
            .iter()
            .filter(|line| line.contains("SEARCH c"))
            .count()
            >= 2,
        "both branches of the continuation seek: {continued:?}"
    );
    let forced = "SELECT c.session_id AS session_id, c.updated_at_ms AS updated_at_ms \
                  FROM session_catalog c INDEXED BY session_catalog_by_activity \
                  CROSS JOIN agent_sessions s ON s.session_id=c.session_id \
                  WHERE c.session_id IN (SELECT value FROM json_each(?1)) \
                  ORDER BY updated_at_ms DESC, session_id LIMIT 51";
    let lines = plan(forced);
    assert!(
        lines.iter().any(|line| line.contains("SCAN c")),
        "the control: the activity index scans the catalog for a named set: {lines:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_POSTGRES_URL_FILE for a disposable PostgreSQL database"]
async fn postgres_catalog_and_revisioned_titles_survive_restart() {
    use dim_app_server::storage::{MetadataError, SessionStore, Title, TitleSource};
    let store = Store::new();
    let config = || ServerConfig {
        session_postgres_url_file: Some(
            std::env::var_os("DIM_TEST_POSTGRES_URL_FILE")
                .unwrap()
                .into(),
        ),
        ..store.config()
    };
    let (server, agent) = launch_with_agent(Arc::new(MockTools), config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut ids = Vec::new();
    let mut cwds = Vec::new();
    for child in ["first", "second"] {
        let cwd = store.0.join(child);
        std::fs::create_dir(&cwd).unwrap();
        let mut params = create(json!([]));
        params["cwd"] = json!(cwd);
        params["systemPrompt"] = json!("Context\0boundary");
        let reply = client.rpc("session.create", params).await;
        assert_ok(&reply);
        let id = reply["result"]["sessionId"].as_str().unwrap().to_owned();
        ids.push(id);
        cwds.push(cwd);
    }
    let created = client
        .rpc("session.catalog", json!({"sessionIds":ids}))
        .await;
    assert_ok(&created);
    let initial = created["result"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["sessionId"] == ids[0])
        .unwrap();
    let preview = "Opening\0Ä preview";
    super::deletion::turn(&mut client, &ids[0], preview).await;
    let title = Title {
        text: "İΟΣ\0%_".into(),
        source: TitleSource::Manual,
    };
    let metadata = server.service::<SessionStore>().unwrap();
    assert_eq!(metadata.metadata(&ids[0]).await.unwrap().revision, 0);
    assert_eq!(
        metadata
            .set_title(&ids[0], 0, Some(title.clone()))
            .await
            .unwrap(),
        1
    );
    assert!(matches!(
        metadata.set_title(&ids[0], 0, None).await,
        Err(MetadataError::Conflict)
    ));
    for query in ["i\u{307}ος\0%_", "opening\0ä", "%_"] {
        let reply = client
            .rpc(
                "session.catalog",
                json!({"sessionIds":ids,"query":query,"withPreview":true}),
            )
            .await;
        assert_ok(&reply);
        let rows = reply["result"]["sessions"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{reply}");
        assert_eq!(rows[0]["sessionId"], ids[0]);
        assert_eq!(rows[0]["preview"], preview);
        assert_eq!(rows[0]["title"], title.text);
        assert!(rows[0]["updatedAt"].as_u64().unwrap() > initial["updatedAt"].as_u64().unwrap());
    }
    for (method, mut query, entries, field) in [
        (
            "session.catalog",
            json!({"sessionIds":ids, "limit":1}),
            "sessions",
            "sessionId",
        ),
        (
            "session.workspace.summaries",
            json!({"cwds":cwds, "limit":1}),
            "workspaces",
            "cwd",
        ),
    ] {
        let first = client.rpc(method, query.clone()).await;
        assert_ok(&first);
        assert_eq!(first["result"][entries].as_array().unwrap().len(), 1);
        query["cursor"] = json!(first["result"]["nextCursor"].as_str().unwrap());
        let second = client.rpc(method, query).await;
        assert_ok(&second);
        assert_eq!(second["result"][entries].as_array().unwrap().len(), 1);
        assert_ne!(
            first["result"][entries][0][field],
            second["result"][entries][0][field]
        );
        assert!(second["result"]["nextCursor"].is_null());
    }
    drop((metadata, client, agent));
    server.shutdown();
    server.join().await.unwrap();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let metadata = server.service::<SessionStore>().unwrap();
    let restored = metadata.metadata(&ids[0]).await.unwrap();
    assert_eq!(restored.revision, 1);
    assert_eq!(restored.title, Some(title));
    let restored = client
        .rpc(
            "session.catalog",
            json!({"sessionIds":ids,"withPreview":true}),
        )
        .await;
    assert_ok(&restored);
    assert_eq!(restored["result"]["sessions"][0]["preview"], preview);
    assert_eq!(metadata.set_title(&ids[0], 1, None).await.unwrap(), 2);
    assert_eq!(metadata.metadata(&ids[0]).await.unwrap().title, None);
    for id in &ids {
        assert_ok(&client.rpc("session.delete", json!({"sessionId":id})).await);
        assert!(matches!(
            metadata.metadata(id).await,
            Err(MetadataError::NotFound)
        ));
    }
    let empty = client
        .rpc("session.catalog", json!({"sessionIds":ids}))
        .await;
    assert_ok(&empty);
    assert!(empty["result"]["sessions"].as_array().unwrap().is_empty());
    drop((metadata, client, agent));
    server.shutdown();
    server.join().await.unwrap();
}

/// A PostgreSQL catalog read cancelled with `session.catalog.cancel` answers
/// `cancelled` only after its SQL left the server; one whose connection
/// closed stops its SQL too, and so does a cancelled `worktreeOrigins` read
/// (session catalog §3.6, #2606). A held table lock keeps each read waiting.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_POSTGRES_URL_FILE for a disposable PostgreSQL database"]
async fn postgres_cancelled_reads_stop_their_sql_before_answering() {
    use dim_app_server::storage::SessionStore;
    use tokio_util::sync::CancellationToken;
    /// Backends other than `locker`'s waiting on a lock in a query on `table`.
    async fn waiting(locker: &tokio_postgres::Client, table: &str) -> usize {
        locker
            .query(
                "SELECT pid FROM pg_stat_activity WHERE pid <> pg_backend_pid() \
                 AND state = 'active' AND wait_event_type = 'Lock' AND query LIKE $1",
                &[&format!("%{table}%")],
            )
            .await
            .unwrap()
            .len()
    }
    async fn until_waiting(locker: &tokio_postgres::Client, table: &str) {
        for _ in 0..600 {
            if waiting(locker, table).await > 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("no read waited on {table}");
    }
    let url_file = std::env::var_os("DIM_TEST_POSTGRES_URL_FILE").unwrap();
    let url = std::fs::read_to_string(&url_file).unwrap();
    let store = Store::new();
    let config = ServerConfig {
        session_postgres_url_file: Some(url_file.into()),
        ..store.config()
    };
    let (server, _agent) = launch_with_agent(Arc::new(MockTools), config).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let cwd = store.0.join("work");
    std::fs::create_dir(&cwd).unwrap();
    let mut params = create(json!([]));
    params["cwd"] = json!(cwd);
    let reply = client.rpc("session.create", params.clone()).await;
    assert_ok(&reply);
    let id = reply["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(&client.rpc("session.catalog", json!({})).await);

    let (locker, connection) = tokio_postgres::connect(url.trim(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    locker
        .batch_execute(
            "BEGIN; LOCK TABLE session_catalog, session_worktrees IN ACCESS EXCLUSIVE MODE",
        )
        .await
        .unwrap();

    // An explicit cancel answers after the SQL stopped.
    let read = client.send("session.catalog", json!({})).await;
    until_waiting(&locker, "session_catalog").await;
    assert_ok(
        &client
            .rpc("session.catalog.cancel", json!({"requestId": read}))
            .await,
    );
    let cancelled = client
        .response_with_timeout(read, Duration::from_secs(10))
        .await;
    assert_eq!(
        cancelled["error"]["data"]["appError"], "cancelled",
        "{cancelled}"
    );
    assert_eq!(
        waiting(&locker, "session_catalog").await,
        0,
        "the cancelled read's SQL ended before the answer"
    );

    // A closed connection stops its read's SQL.
    let mut leaving = Client::new_version(&server, false, 3).await;
    leaving.send("session.catalog", json!({})).await;
    until_waiting(&locker, "session_catalog").await;
    drop(leaving);
    let mut stopped = false;
    for _ in 0..200 {
        if waiting(&locker, "session_catalog").await == 0 {
            stopped = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(stopped, "the closed connection's read stopped its SQL");

    // A cancelled worktreeOrigins read answers after its SQL stopped.
    let sessions = server.service::<SessionStore>().unwrap();
    let token = CancellationToken::new();
    let origins = tokio::spawn({
        let sessions = sessions.clone();
        let id = id.clone();
        let token = token.clone();
        async move {
            sessions
                .worktree_origins(
                    &[id],
                    Arc::new(move || {
                        let token = token.clone();
                        Box::pin(async move {
                            token.cancelled().await;
                            Ok(())
                        })
                    }),
                )
                .await
        }
    });
    until_waiting(&locker, "session_worktrees").await;
    token.cancel();
    assert!(matches!(
        origins.await.unwrap(),
        Err(dim_agent_runtime::AgentError::Cancelled(_))
    ));
    assert_eq!(
        waiting(&locker, "session_worktrees").await,
        0,
        "the cancelled origins read's SQL ended before the answer"
    );

    // Reads and writes on the same server proceed once the lock is gone.
    locker.batch_execute("ROLLBACK").await.unwrap();
    assert_ok(&client.rpc("session.catalog", json!({})).await);
    assert_ok(&client.rpc("session.create", params).await);
    assert!(
        sessions
            .worktree_origins(&[id], Arc::new(|| Box::pin(std::future::pending())))
            .await
            .unwrap()
            .is_empty()
    );
    server.shutdown();
    server.join().await.unwrap();
}
