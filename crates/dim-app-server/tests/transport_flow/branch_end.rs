use super::*;
use dim_agent_capabilities::timeline_tree::{SessionTreeExt, TreeTestExt};
use dim_agent_runtime::SessionLines;
use dim_agent_runtime::testing::branch_events;
use dim_agent_types::{BranchSource, InputMode};

fn error_name(value: &Value) -> &str {
    value["error"]["data"]["appError"].as_str().unwrap()
}

fn create_with_branch() -> Value {
    json!({
        "cwd": std::env::temp_dir(),
        "tools": ["branch"],
        "permissionPolicy": {"allowedTools": ["branch"]}
    })
}

async fn open_tool_line(
    client: &mut Client,
    session: &dim_agent_runtime::Session,
    id: &str,
) -> String {
    let text = format!(
        "tool:branch {}",
        json!({"action": "create", "prompt": "watch the tests"})
    );
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":text}),
        )
        .await;
    assert_ok(&submitted);
    session.idle("main").await.unwrap();
    let child = session
        .branches()
        .into_iter()
        .find(|info| info.parent.as_deref() == Some("main"))
        .expect("main opened a line")
        .id;
    session.idle(&child).await.unwrap();
    child
}

fn end(session: &str, branch: &str) -> Value {
    json!({"sessionId": session, "branchId": branch})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_user_ends_a_line_and_a_v3_client_reads_both_sides() {
    read_both_sides(ServerConfig::default()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_native_user_ends_a_line_and_a_v3_client_reads_both_sides() {
    let store = super::deletion::Store::new();
    read_both_sides(store.config()).await;
}

async fn read_both_sides(config: ServerConfig) {
    let native = config.database_path.is_some();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), config).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let child = open_tool_line(&mut client, &session, &id).await;
    let idle = client
        .rpc("session.idle", json!({"sessionId":id,"branchId":child}))
        .await;
    assert_ok(&idle);
    let cutoff = session.sequence(&child).unwrap();
    let mut reader = Client::new_version(&server, false, 3).await;
    let read = json!({"sessionId":id,"branchId":child,"after":0,"limit":256,"through":cutoff});
    let (racing, ended) = tokio::join!(
        reader.rpc("session.history", read),
        client.rpc("session.branch_end", end(&id, &child)),
    );
    assert_ok(&racing);
    assert_ok(&ended);
    assert_eq!(ended["result"], json!({}));
    let result = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let main = branch_events(&session, "main", ..).await.unwrap();
            if let Some(result) = main.iter().find_map(|event| match &event.kind {
                EventKind::BranchEnded(data) if data.branch == child => Some(data.clone()),
                _ => None,
            }) {
                break result;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("main recorded the end");
    assert!(matches!(result.source, BranchSource::Host { .. }));
    assert!(result.ancestor.is_none());
    let history = client
        .rpc(
            "session.history",
            json!({"sessionId":id,"branchId":"main","after":0,"limit":256}),
        )
        .await;
    assert_ok(&history);
    assert!(
        history["result"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["type"] == "branch"
                && event["name"] == "ended"
                && event["data"]["branch"] == child)
    );
    let line = client
        .rpc(
            "session.history",
            json!({"sessionId":id,"branchId":child,"after":0,"limit":256}),
        )
        .await;
    assert_ok(&line);
    assert_eq!(line["result"]["done"], true);
    let through = line["result"]["through"].as_u64().unwrap();
    let mut after = 0;
    let mut paged = Vec::new();
    while after < through {
        let page = client
            .rpc(
                "session.history",
                json!({"sessionId":id,
            "branchId":child,"after":after,"limit":1,"through":through}),
            )
            .await;
        assert_ok(&page);
        paged.extend(page["result"]["events"].as_array().unwrap().iter().cloned());
        let next = page["result"]["nextAfter"].as_u64().unwrap();
        assert!(next > after);
        after = next;
    }
    assert_eq!(paged, *line["result"]["events"].as_array().unwrap());
    let pinned = client
        .rpc(
            "session.history",
            json!({"sessionId":id,"branchId":child,
        "after":0,"limit":256,"through":cutoff}),
        )
        .await;
    assert_ok(&pinned);
    assert_eq!(pinned["result"]["nextAfter"], cutoff);
    assert_eq!(pinned["result"], racing["result"]);
    let tree = session
        .session_service::<dim_agent_capabilities::timeline_tree::TimelineTree>()
        .unwrap();
    let facts = tree
        .line_page(child.clone(), 0, 256, through)
        .await
        .unwrap();
    if native {
        assert!(
            facts.iter().any(|event| matches!(&event.kind,
            EventKind::ModelCall(data) if !data.request.messages.is_empty())),
            "ended history must rebuild stored request bodies"
        );
    }
    assert!(matches!(
        tree.line_page(child.clone(), 0, 256, through + 1).await,
        Err(dim_agent_runtime::AgentError::InvalidInput(_))
    ));
    assert!(
        line["result"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["type"] == "branch"
                && event["name"] == "end"
                && event["data"]["source"]["kind"] == "host")
    );
    let notice = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let events = branch_events(&session, "main", ..).await.unwrap();
            if let Some(text) = events.iter().find_map(|event| match &event.kind {
                EventKind::InputMessage(data) if data.effective_mode() == InputMode::Steer => {
                    data.blocks.iter().find_map(|block| match block {
                        dim_agent_types::InputBlock::Raw { text, .. }
                            if text
                                .starts_with(&format!("<dim-branch-ended branch=\"{child}\">")) =>
                        {
                            Some(text.clone())
                        }
                        _ => None,
                    })
                }
                _ => None,
            }) {
                break text;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("main heard the end");
    assert!(notice.contains("It no longer receives messages; read it if you need what it did."));
    let main_end = client.rpc("session.branch_end", end(&id, "main")).await;
    assert_eq!(error_name(&main_end), "session_invalid_input");
    let again = client.rpc("session.branch_end", end(&id, &child)).await;
    assert_eq!(error_name(&again), "branch_ended");
    let late = client
        .rpc(
            "session.submit",
            json!({"sessionId":id,"branchId":child,"text":"late"}),
        )
        .await;
    assert_eq!(error_name(&late), "branch_ended");
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.branch_end"))
    );
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.branch_set_default")),
        "the switch is advertised beside the end"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ending_the_default_branch_answers_the_tree_refusal() {
    let (server, agent) = launch_with_agent(Arc::new(MockTools), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let child = open_tool_line(&mut client, &session, &id).await;
    session
        .set_default_branch(
            &child,
            BranchSource::User {
                operation_id: "continue".into(),
            },
        )
        .await
        .unwrap();
    let refused = client.rpc("session.branch_end", end(&id, &child)).await;
    assert_eq!(error_name(&refused), "branch_cannot_end");
    assert_eq!(refused["error"]["code"], json!(-32000));
    let root = client.rpc("session.branch_end", end(&id, "main")).await;
    assert_eq!(error_name(&root), "session_invalid_input");
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_v2_client_never_sees_the_new_kinds() {
    let (server, agent) = launch_with_agent(Arc::new(MockTools), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 2).await;
    let created = client.rpc("session.create", create_with_branch()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    let attached = client.rpc("session.attach", json!({"sessionId":id})).await;
    assert_ok(&attached);
    let child = open_tool_line(&mut client, &session, &id).await;
    session.idle(&child).await.unwrap();
    let unknown = client.rpc("session.branch_end", end(&id, &child)).await;
    assert_eq!(error_name(&unknown), "unknown_method");
    session
        .end_branch(
            &child,
            BranchSource::Host {
                operation_id: "test-end".into(),
            },
        )
        .await
        .unwrap();
    let idle = client
        .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
        .await;
    assert_ok(&idle);
    let mut seen = std::mem::take(&mut client.notices);
    tokio::time::timeout(Duration::from_secs(10), async {
        while !seen.iter().any(|value| {
            let event = &value["params"]["event"];
            event["type"] == "input"
                && event["data"]["blocks"].as_array().is_some_and(|blocks| {
                    blocks.iter().any(|block| {
                        block["text"]
                            .as_str()
                            .is_some_and(|text| text.starts_with("<dim-branch-ended"))
                    })
                })
        }) {
            seen.push(client.notice("session.event").await);
        }
    })
    .await
    .expect("v2 client received the end notice");
    assert!(
        seen.iter().all(|value| {
            let event = &value["params"]["event"];
            !(event["type"] == "branch" && event["name"] == "ended")
                && !(event["type"] == "branch" && event["name"] == "end")
        }),
        "{seen:?}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ending_a_running_line_reports_it_stopped() {
    let mut stale = Vec::new();
    for round in 0..12 {
        let (server, agent) = launch_with_agent(Arc::new(MockTools), ServerConfig::default()).await;
        let mut client = Client::new_version(&server, false, 3).await;
        let created = client
            .rpc(
                "session.create",
                json!({
                    "cwd": std::env::temp_dir(),
                    "tools": ["branch", "wait"],
                    "permissionPolicy": {"allowedTools": ["branch", "wait"]}
                }),
            )
            .await;
        assert_ok(&created);
        let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
        let session = agent.get_session(&id).unwrap();
        assert_ok(&client.rpc("session.attach", json!({"sessionId": id})).await);
        let child = open_tool_line(&mut client, &session, &id).await;
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({"sessionId":id,"branchId":child,"text":"tool:wait {\"millis\":20000}"}),
                )
                .await,
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            while !session.state(&child).unwrap().running {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the line runs");
        client.notices.clear();
        assert_ok(&client.rpc("session.branch_end", end(&id, &child)).await);
        let stopped = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let notice = client.notice("session.state").await;
                if notice["params"]["branchId"] == child.as_str()
                    && notice["params"]["running"] == false
                {
                    return;
                }
            }
        })
        .await;
        if stopped.is_err() {
            stale.push(round);
        }
        server.shutdown();
        server.join().await.unwrap();
    }
    assert!(stale.is_empty(), "rounds left the line running: {stale:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn input_receipts_survive_branch_end() {
    let store = super::deletion::Store::new();
    let (server, agent) = launch_with_agent(Arc::new(MockTools), store.config()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.input_lookup.ended"))
    );
    let created = client.rpc("session.create", create_with_branch()).await;
    let id = created["result"]["sessionId"].as_str().unwrap();
    let session = agent.get_session(id).unwrap();
    let child = open_tool_line(&mut client, &session, id).await;
    let lookup = |key: &str| json!({"sessionId":id,"branchId":child,"submissionId":key});
    let key = uuid::Uuid::new_v4().to_string();
    let mut submit = lookup(&key);
    submit["text"] = json!("continue");
    let sent = client.rpc("session.submit", submit).await;
    assert_ok(&sent);
    session.idle(&child).await.unwrap();
    let before = client.rpc("session.input_lookup", lookup(&key)).await;
    assert_eq!(before["result"]["status"], "accepted");
    assert_ok(&client.rpc("session.branch_end", end(id, &child)).await);
    for opt in [None, Some(false)] {
        let mut request = lookup(&key);
        if let Some(value) = opt {
            request["includeEnded"] = json!(value);
        }
        let reply = client.rpc("session.input_lookup", request).await;
        assert_eq!(error_name(&reply), "branch_ended", "{reply}");
    }
    let lookup =
        |key: &str| json!({"sessionId":id,"branchId":child,"submissionId":key,"includeEnded":true});
    let after = client.rpc("session.input_lookup", lookup(&key)).await;
    assert_eq!(after["result"], before["result"]);
    assert_eq!(
        client
            .rpc(
                "session.input_lookup",
                lookup(&uuid::Uuid::new_v4().to_string())
            )
            .await["result"],
        json!({"status":"unknown"})
    );
    server.shutdown();
    server.join().await.unwrap();
}
