use super::*;
use dim_agent_capabilities::{
    prompt::testing::instruction_reads,
    prompt_sources::{PROJECT_INSTRUCTIONS, USER_INSTRUCTIONS},
};

const FEATURE: &str = "session.host_config.instructions";

async fn negotiated(server: &RunningServer, version: u32) -> Client {
    let client = Client::new_version_offering(server, false, version, &[FEATURE]).await;
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!(FEATURE))
    );
    client
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn instruction_negotiation_only_extends_creation_and_queries() {
    let home = private_temp_dir("di-");
    let (server, mut old, _) = product(home.path(), None).await;
    let id = create_host(&mut old, home.path()).await;
    let mut client = negotiated(&server, 3).await;
    let mut other = negotiated(&server, 4).await;
    let get = json!({"sessionId":id});
    let legacy = old.rpc(GET, get.clone()).await["result"].clone();
    let mut initial = legacy.clone();
    initial["projectInstructions"] = json!("auto");
    initial["userInstructions"] = json!("auto");
    assert_eq!(client.rpc(GET, get.clone()).await["result"], initial);
    for field in [
        "projectInstructions",
        "userInstructions",
        "wrongInstructions",
    ] {
        for value in [
            json!(null),
            json!(false),
            json!(1),
            json!("enabled"),
            json!({}),
            json!({"off":null}),
            json!(["off"]),
        ] {
            for (method, params) in [
                ("session.create", json!({"cwd":home.path(),field:value})),
                (
                    UPDATE,
                    json!({"sessionId":id,"expectedVersion":0,"tools":[],field:value}),
                ),
            ] {
                let reply = client.rpc(method, params).await;
                assert_eq!(reply["error"]["code"], -32602, "{reply}");
            }
        }
    }
    assert_eq!(
        legacy,
        json!({"version":0,"tools":["glob"],"appendSystemPrompt":"OLD_HOST"})
    );
    for field in ["projectInstructions", "userInstructions"] {
        for mode in ["auto", "off"] {
            for params in [
                json!({"sessionId":id,"expectedVersion":0,field:mode}),
                json!({"sessionId":id,"expectedVersion":0,field:mode,"tools":[],"appendSystemPrompt":"bad"}),
            ] {
                let rejected = client.rpc(UPDATE, params).await;
                assert_eq!(
                    rejected["error"],
                    json!({"code":-32602,"message":"Invalid request parameters","data":{"appError":"invalid_params"}})
                );
            }
        }
    }
    let mixed = client
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,"expectedVersion":0,"tools":[],
                "projectInstructions":"off","userInstructions":"off"
            }),
        )
        .await;
    assert_eq!(mixed["error"]["code"], -32602);
    assert_eq!(other.rpc(GET, get.clone()).await["result"], initial);
    let changed = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"tools":[],"appendSystemPrompt":"new"}),
        )
        .await;
    assert_ok(&changed);
    let version = changed["result"]["version"].as_u64().unwrap();
    assert!(version > 0);
    let expected = json!({"version":version,"tools":[],"appendSystemPrompt":"new"});
    assert_eq!(changed["result"], expected);
    assert_eq!(old.rpc(GET, get.clone()).await["result"], expected);
    assert_eq!(
        old.rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,"tools":[]})
        )
        .await["result"],
        expected
    );
    assert_eq!(
        other
            .rpc(
                UPDATE,
                json!({"sessionId":id,"expectedVersion":0,"tools":[]})
            )
            .await["error"]["data"]["appError"],
        "host_config_conflict"
    );
    let mut remote = Client::new_version_offering(&server, true, 3, &[FEATURE]).await;
    assert!(
        !remote
            .features
            .as_array()
            .unwrap()
            .contains(&json!(FEATURE))
    );
    assert_eq!(
        remote
            .rpc(
                "session.create",
                json!({"cwd":home.path(),"projectInstructions":"off"})
            )
            .await["error"]["data"]["appError"],
        "local_transport_required"
    );
    let mut v2 = Client::new_version(&server, false, 2).await;
    assert_eq!(
        v2.rpc(
            "session.create",
            json!({"cwd":home.path(),"userInstructions":"off"})
        )
        .await["error"]["code"],
        -32601
    );
    server.shutdown();
    server.join().await.unwrap();
}

async fn turn_messages(
    client: &mut Client,
    model: &Recorder,
    id: &str,
    branch: &str,
    text: &str,
) -> String {
    let before = model.requests.lock().unwrap().len();
    let input = format!("{text} on {branch}");
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":branch,"text":input}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":branch}))
            .await,
    );
    let requests = model.requests.lock().unwrap();
    assert_eq!(
        requests.len(),
        before + 1,
        "missing or extra request for {id} {input}"
    );
    let request = &requests[before];
    assert_eq!(
        request.metadata.as_ref().unwrap().session_id.as_deref(),
        Some(id)
    );
    let body = serde_json::to_string(&request.messages).unwrap();
    assert!(body.contains(&input), "missing {input} in {body}");
    body
}

fn files(home: &Path) -> (PathBuf, PathBuf) {
    let project = home.join("work/AGENTS.md");
    let user = home.join("user/AGENTS.md");
    std::fs::write(&project, "PROJECT_RULE_2986").unwrap();
    std::fs::write(&user, "USER_RULE_2986").unwrap();
    (project, user)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn creation_filters_reads_before_startup_and_replays_only_equivalent_sources() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut old, model) = product(&root, None).await;
    let first = create_host(&mut old, &root).await;
    let mut legacy_client = Client::new_version_without_features(&server, false, 4).await;
    let mut client = negotiated(&server, 4).await;
    let (project, user) = files(&root);
    let cwd = root.join("work/child");
    std::fs::create_dir(&cwd).unwrap();
    let reads = || (instruction_reads(&project), instruction_reads(&user));
    for (p, u) in [
        ("auto", "auto"),
        ("auto", "off"),
        ("off", "auto"),
        ("off", "off"),
    ] {
        let before = reads();
        let mut params = json!({"cwd":cwd,"tools":[],"launchId":uuid::Uuid::new_v4().to_string()});
        if p == "off" {
            params["projectInstructions"] = json!(p);
        }
        if u == "off" {
            params["userInstructions"] = json!(u);
        }
        if p == "off" && u == "off" {
            params["model"] = json!({"modelId":"startup-fixture"});
            params["startup"] = json!({
                "connection":{"apiFormat":"openai-chat","baseUrl":"http://127.0.0.1:9/v1"},
                "contextWindow":64000,"maxOutputTokens":2048,"autoCompactWindow":48000});
        }
        let created = client.rpc("session.create", params.clone()).await;
        assert_ok(&created);
        let id = created["result"]["sessionId"].as_str().unwrap();
        assert!(created["result"].get("projectInstructions").is_none());
        assert!(created["result"].get("userInstructions").is_none());
        let session = server.agent().unwrap().get_session(id).unwrap();
        let legacy = legacy_client.rpc(GET, json!({"sessionId":id})).await;
        assert_ok(&legacy);
        assert_eq!(
            legacy["result"],
            json!({"version":0,"tools":[],"appendSystemPrompt":""})
        );
        let events = chain_events(&session, "main", ..).await.unwrap();
        let host_events = events
            .iter()
            .filter_map(|event| match &event.kind {
                EventKind::Extension(ext) if ext.domain() == "host-config" => Some(ext),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(host_events.len(), 1);
        assert_eq!(host_events[0].key(), "host-config/created");
        assert_eq!(host_events[0].data(), &json!({"appendBytes":null}));
        let config = serde_json::to_value(session.config()).unwrap();
        for (field, mode) in [("projectInstructions", p), ("userInstructions", u)] {
            assert_eq!(config.get(field), (mode == "off").then_some(&json!("off")));
        }
        let state = client.rpc(GET, json!({"sessionId":id})).await;
        assert_eq!(state["result"]["projectInstructions"], p);
        assert_eq!(state["result"]["userInstructions"], u);
        params["projectInstructions"] = json!(p);
        params["userInstructions"] = json!(u);
        let replay = client.rpc("session.create", params.clone()).await;
        assert_eq!(replay["result"]["sessionId"], id, "{replay}");
        for (field, mode) in [("projectInstructions", p), ("userInstructions", u)] {
            let mut changed = params.clone();
            changed[field] = json!(if mode == "off" { "auto" } else { "off" });
            let conflict = client.rpc("session.create", changed).await;
            assert_eq!(
                conflict["error"]["data"]["appError"], "session_launch_conflict",
                "{conflict}"
            );
        }
        let body = turn_messages(&mut client, &model, id, "main", "first request").await;
        assert_eq!(body.contains("PROJECT_RULE_2986"), p == "auto");
        assert_eq!(body.contains("USER_RULE_2986"), u == "auto");
        assert_eq!(
            reads(),
            (
                before.0 + usize::from(p == "auto"),
                before.1 + usize::from(u == "auto")
            )
        );
    }
    let before = reads();
    std::fs::write(&project, [0xff]).unwrap();
    let disabled = client
        .rpc(
            "session.create",
            json!({"cwd":cwd,"projectInstructions":"off"}),
        )
        .await;
    assert_ok(&disabled);
    assert_eq!(reads().0, before.0);
    let count = server.agent().unwrap().sessions().len();
    let params = json!({"cwd":cwd,"launchId":uuid::Uuid::new_v4().to_string()});
    let failed = client.rpc("session.create", params.clone()).await;
    assert!(failed.get("error").is_some(), "{failed}");
    assert_eq!(server.agent().unwrap().sessions().len(), count);
    std::fs::remove_file(&project).unwrap();
    assert_ok(&client.rpc("session.create", params).await);
    std::os::unix::fs::symlink(&user, &project).unwrap();
    for (project_mode, user_mode, visible, project_reads, user_reads) in [
        ("auto", "off", true, 1, 0),
        ("off", "auto", true, 0, 1),
        ("auto", "auto", true, 1, 0),
    ] {
        let before = reads();
        let mut params = json!({"cwd":cwd});
        if project_mode == "off" {
            params["projectInstructions"] = json!(project_mode);
        }
        if user_mode == "off" {
            params["userInstructions"] = json!(user_mode);
        }
        let created = client.rpc("session.create", params).await;
        assert_ok(&created);
        let id = created["result"]["sessionId"].as_str().unwrap();
        let body = turn_messages(&mut client, &model, id, "main", "alias").await;
        assert_eq!(
            body.contains("USER_RULE_2986"),
            visible,
            "{project_mode}/{user_mode}"
        );
        assert_eq!(
            reads(),
            (before.0 + project_reads, before.1 + user_reads),
            "{project_mode}/{user_mode}"
        );
    }
    assert_ok(
        &old.rpc(
            "session.prompt.refresh",
            json!({"sessionId":first,"branchId":"main"}),
        )
        .await,
    );
    let body = turn_messages(&mut old, &model, &first, "main", "independent").await;
    assert!(body.contains("USER_RULE_2986"));
    server.shutdown();
    server.join().await.unwrap();
}

async fn instruction_recovery(postgres: Option<PathBuf>) {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut old, _) = product(&root, postgres.clone()).await;
    let legacy = create_host(&mut old, &root).await;
    let mut client = negotiated(&server, 3).await;
    let (project, user) = files(&root);
    let before = (instruction_reads(&project), instruction_reads(&user));
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd":root.join("work"), "tools":["branch"],
                "projectInstructions":"off","userInstructions":"off"
            }),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    let session = server.agent().unwrap().get_session(id).unwrap();
    let open = |at| json!({"sessionId":id,"parentBranchId":"main","at":at,"prompt":"child"});
    let child = client
        .rpc(
            "session.branch_create",
            open(session.line("main").unwrap().sequence()),
        )
        .await;
    assert_ok(&child);
    let child = child["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    let updated = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"appendSystemPrompt":"updated"}),
        )
        .await;
    assert_ok(&updated);
    deletion::turn(&mut client, id, "before fork").await;
    let end = session.line("main").unwrap().sequence();
    let mut copies = Vec::new();
    for at in [0, end] {
        let reply = client
            .rpc("session.fork", json!({"sessionId":id,"at":at}))
            .await;
        assert_ok(&reply);
        copies.push(reply["result"]["sessionId"].as_str().unwrap().to_owned());
    }
    assert_eq!(
        (instruction_reads(&project), instruction_reads(&user)),
        before
    );
    drop(session);
    drop(client);
    drop(old);
    server.shutdown();
    server.join().await.unwrap();
    recovery::old_creation(&root, postgres.as_deref(), &legacy, None, None, true).await;
    let (server, _, model) = product(&root, postgres).await;
    let mut client = negotiated(&server, 3).await;
    for key in [id, &copies[0], &copies[1]] {
        let reply = client.rpc(GET, json!({"sessionId":key})).await;
        assert_ok(&reply);
        assert_eq!(reply["result"]["projectInstructions"], "off");
        assert_eq!(reply["result"]["userInstructions"], "off");
        assert_ok(
            &client
                .rpc(
                    "session.prompt.refresh",
                    json!({"sessionId":key,"branchId":"main"}),
                )
                .await,
        );
        let body = turn_messages(&mut client, &model, key, "main", "after restart").await;
        assert!(!body.contains("PROJECT_RULE_2986") && !body.contains("USER_RULE_2986"));
    }
    let session = server.agent().unwrap().get_session(id).unwrap();
    let fresh = client
        .rpc(
            "session.branch_create",
            open(session.line("main").unwrap().sequence()),
        )
        .await;
    assert_ok(&fresh);
    let fresh = fresh["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(fresh).await.unwrap();
    for branch in [child, fresh] {
        use dim_agent_capabilities::prompt::{Prompt, PromptConfigure};
        use dim_agent_runtime::PromptSourceTarget;
        use dim_agent_types::PromptScope;
        let line = json!({"sessionId":id,"branchId":branch});
        assert_ok(&client.rpc("session.idle", line.clone()).await);
        let prompt = session.line(branch).unwrap().service::<Prompt>().unwrap();
        let reload = [PROJECT_INSTRUCTIONS, USER_INSTRUCTIONS]
            .map(|source| PromptSourceTarget {
                source: source.into(),
                scope: PromptScope::Branch {
                    timeline: branch.into(),
                },
            })
            .to_vec();
        prompt
            .configure(PromptConfigure {
                reload,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_ok(&client.rpc("session.prompt.refresh", line).await);
        let body = turn_messages(&mut client, &model, id, branch, "after reload").await;
        assert!(!body.contains("PROJECT_RULE_2986") && !body.contains("USER_RULE_2986"));
    }
    assert_eq!(
        (instruction_reads(&project), instruction_reads(&user)),
        before
    );
    let legacy_state = client.rpc(GET, json!({"sessionId":legacy})).await;
    assert_eq!(
        legacy_state["result"],
        json!({"version":0,"tools":["glob"],"projectInstructions":"auto","userInstructions":"auto"})
    );
    let denied = client
        .rpc(
            UPDATE,
            json!({"sessionId":legacy,"expectedVersion":0,"appendSystemPrompt":"unsafe"}),
        )
        .await;
    assert_eq!(denied["error"]["code"], -32602);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_instruction_fork_cuts_and_legacy_boundaries() {
    instruction_recovery(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_POSTGRES_URL_FILE for a disposable PostgreSQL database"]
async fn postgres_instruction_fork_cuts_and_legacy_boundaries() {
    instruction_recovery(Some(
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE")
            .unwrap()
            .into(),
    ))
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn member_sessions_load_their_own_instruction_sources() {
    use dim_agent_types::{CollaborationDeliveredData, CollaborationDelivery};

    fn session_id(request: &ModelRequest) -> &str {
        request
            .metadata
            .as_ref()
            .unwrap()
            .session_id
            .as_deref()
            .unwrap()
    }

    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    create_host(&mut client, &root).await;
    let (project, user) = files(&root);
    let before = (instruction_reads(&project), instruction_reads(&user));
    let created = client.rpc("session.create",json!({
        "cwd":root.join("work"),"tools":["agent"],"permissionPolicy":{"allowedTools":["agent"]},
        "projectInstructions":"off","userInstructions":"off"
    })).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    let request = json!({
        "action":"request","prompt":"hello",
        "profile":{"name":"worker","description":"fixture","systemPrompt":"work","tools":["agent"]}
    });
    let start = model.requests.lock().unwrap().len();
    deletion::turn(&mut client, id, &format!("tool:agent {request}")).await;
    let leader_session = server.agent().unwrap().get_session(id).unwrap();
    let events = chain_events(&leader_session, "main", ..).await.unwrap();
    let member_id = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::CollaborationDelivered(CollaborationDeliveredData {
                delivery: CollaborationDelivery::Ok { session_id, .. },
                ..
            }) => Some(session_id.as_str()),
            _ => None,
        })
        .expect("the leader delivered the request to a member");
    assert_ne!(member_id, id);
    deletion::eventually("the member made a model request", || {
        model.requests.lock().unwrap()[start..]
            .iter()
            .any(|request| session_id(request) == member_id)
    })
    .await;
    let requests = model.requests.lock().unwrap().clone();
    let mut member = false;
    for request in requests {
        let sender = session_id(&request);
        let leader = sender == id;
        member |= sender == member_id;
        let body = serde_json::to_string(&request.messages).unwrap();
        assert_eq!(body.contains("PROJECT_RULE_2986"), !leader);
        assert_eq!(body.contains("USER_RULE_2986"), !leader);
    }
    assert!(member);
    assert_eq!(
        (instruction_reads(&project), instruction_reads(&user)),
        (before.0 + 1, before.1 + 1)
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn instruction_refresh_preserves_version_800_and_supersedes_revocation_799() {
    use dim_agent_capabilities::prompt::{Prompt, PromptConfigure, PromptSourceAdoption};
    use dim_agent_runtime::{ConfigureOutcome, PromptSourceTarget};

    let home = private_temp_dir("di-");
    let (server, mut client, _) = product(home.path(), None).await;
    files(home.path());
    let id = create_host(&mut client, home.path()).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let line = session.line("main").unwrap();
    let prompt = line.service::<Prompt>().unwrap();
    let entry = line
        .get::<PromptSnapshot>()
        .unwrap()
        .entries
        .into_values()
        .find(|entry| entry.source == PROJECT_INSTRUCTIONS)
        .unwrap();
    let target = PromptSourceTarget {
        source: entry.source.clone(),
        scope: entry.scope.clone(),
    };
    let configure = |version, entry| PromptConfigure {
        sources: vec![PromptSourceAdoption {
            target: target.clone(),
            version: Some(version),
            entry,
        }],
        ..Default::default()
    };
    prompt
        .configure(configure(800, Some(entry.clone())))
        .await
        .unwrap();
    assert_eq!(prompt.adopted_version(target.clone()), Some(800));
    assert_ok(
        &client
            .rpc(
                "session.prompt.refresh",
                json!({"sessionId":id,"branchId":"main"}),
            )
            .await,
    );
    assert_eq!(prompt.adopted_version(target.clone()), Some(800));
    assert_eq!(
        prompt.configure(configure(799, None)).await.unwrap(),
        ConfigureOutcome::Superseded
    );
    assert!(
        line.get::<PromptSnapshot>()
            .unwrap()
            .entries
            .values()
            .any(|current| current == &entry)
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_instruction_reload_on_expiring_turn_keeps_three_requests() {
    reload_while_busy(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_instruction_reload_on_expiring_task_keeps_three_requests() {
    reload_while_busy(true).await;
}

async fn reload_while_busy(task: bool) {
    use dim_agent_capabilities::prompt::{Prompt, PromptConfigure};
    use dim_agent_runtime::{ConfigureOutcome, PromptSourceTarget};
    use dim_agent_types::{ContextScopeData, ContextScopeStatus, PromptScope};

    let home = private_temp_dir("di-");
    let (server, mut client, model) = product(home.path(), None).await;
    files(home.path());
    let id = create_host(&mut client, home.path()).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let prompt = session.line("main").unwrap().service::<Prompt>().unwrap();
    model.hold.store(true, Ordering::SeqCst);
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"first"}),
            )
            .await,
    );
    settled("first request held", model.entered.notified()).await;
    let scope = if task {
        PromptScope::Task {
            timeline: "main".into(),
            id: "test".into(),
        }
    } else {
        let turn_id = chain_events(&session, "main", ..)
            .await
            .unwrap()
            .iter()
            .rev()
            .find_map(|event| match &event.kind {
                EventKind::TurnStart(data) => Some(data.turn_id.clone()),
                _ => None,
            })
            .unwrap();
        PromptScope::Turn {
            timeline: "main".into(),
            id: turn_id,
        }
    };
    let transition = |status| {
        session
            .line_of("main")
            .unwrap()
            .timeline()
            .append(
                EventKind::ContextScope(ContextScopeData {
                    scope: scope.clone(),
                    status,
                })
                .into(),
            )
            .unwrap();
    };
    if task {
        transition(ContextScopeStatus::Started);
    }
    let outcome = prompt
        .configure(PromptConfigure {
            reload: vec![PromptSourceTarget {
                source: PROJECT_INSTRUCTIONS.into(),
                scope: scope.clone(),
            }],
            ..Default::default()
        })
        .await
        .unwrap();
    if task {
        transition(ContextScopeStatus::Ended);
    }
    model.release.notify_one();
    session.idle("main").await.unwrap();
    assert_eq!(outcome, ConfigureOutcome::Adopted);
    assert_eq!(model.requests.lock().unwrap().len(), 1);
    deletion::turn(&mut client, &id, "second").await;
    assert_eq!(model.requests.lock().unwrap().len(), 2);
    deletion::turn(&mut client, &id, "third").await;
    assert_eq!(model.requests.lock().unwrap().len(), 3);
    server.shutdown();
    server.join().await.unwrap();
}
