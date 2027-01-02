use super::*;
use dim_agent_capabilities::{
    prompt::sources::{PROJECT_INSTRUCTIONS, USER_INSTRUCTIONS},
    prompt::testing::{HeldRead, hold_first_preparation, instruction_reads},
};

const FEATURE: &str = "session.host_config.instructions";
const UPDATE_FEATURE: &str = "session.host_config.update.instructions";
const REENABLE_FEATURE: &str = "session.host_config.update.instructions.reenable";

pub(super) async fn negotiated(server: &RunningServer, version: u32) -> Client {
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

pub(super) async fn instruction_updates(server: &RunningServer, version: u32) -> Client {
    let client = Client::new_version_offering(
        server,
        false,
        version,
        &[FEATURE, UPDATE_FEATURE, REENABLE_FEATURE],
    )
    .await;
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!(UPDATE_FEATURE))
    );
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!(REENABLE_FEATURE))
    );
    client
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn instruction_negotiation_covers_creation_queries_and_updates() {
    let home = private_temp_dir("di-");
    let (server, mut old, _) = product(home.path(), None).await;
    let id = create_host(&mut old, home.path()).await;
    let mut queries = negotiated(&server, 3).await;
    let mut updates = instruction_updates(&server, 4).await;
    let get = json!({"sessionId":id});
    let legacy = old.rpc(GET, get.clone()).await["result"].clone();
    let mut initial = legacy.clone();
    initial["projectInstructions"] = json!("auto");
    initial["userInstructions"] = json!("auto");
    assert_eq!(queries.rpc(GET, get.clone()).await["result"], initial);
    assert_eq!(updates.rpc(GET, get.clone()).await["result"], initial);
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
                let reply = queries.rpc(method, params).await;
                assert_eq!(reply["error"]["code"], -32602, "{reply}");
            }
        }
    }
    assert_eq!(
        legacy,
        json!({"version":0,"tools":["glob"],"appendSystemPrompt":"OLD_HOST"})
    );
    let auto_noop = updates
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"projectInstructions":"auto"}),
        )
        .await;
    assert_ok(&auto_noop);
    assert_eq!(
        auto_noop["result"],
        json!({
            "version":0,"tools":["glob"],"appendSystemPrompt":"OLD_HOST",
            "projectInstructions":"auto","userInstructions":"auto"
        })
    );
    let changed = queries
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
        updates
            .rpc(
                UPDATE,
                json!({"sessionId":id,"expectedVersion":0,"tools":[]})
            )
            .await["error"]["data"]["appError"],
        "host_config_conflict"
    );
    let mixed = queries
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,"expectedVersion":version,"tools":["glob"],
                "appendSystemPrompt":"mixed","userInstructions":"off"
            }),
        )
        .await;
    assert_ok(&mixed);
    let version = mixed["result"]["version"].as_u64().unwrap();
    assert!(version > 0);
    assert_eq!(
        mixed["result"],
        json!({"version":version,"tools":["glob"],"appendSystemPrompt":"mixed"})
    );
    assert_eq!(
        queries.rpc(GET, get.clone()).await["result"],
        json!({
            "version":version,"tools":["glob"],"appendSystemPrompt":"mixed",
            "projectInstructions":"auto","userInstructions":"off"
        })
    );
    let noop = queries
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,"userInstructions":"off"}),
        )
        .await;
    assert_ok(&noop);
    assert_eq!(noop["result"]["version"], version);
    let rejected = queries
        .rpc(UPDATE, json!({"sessionId":id,"expectedVersion":version}))
        .await;
    assert_eq!(rejected["error"]["code"], -32602);
    assert_eq!(rejected["error"]["data"]["appError"], "invalid_params");
    let stale = queries
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,"expectedVersion":0,"tools":["read"],"userInstructions":"auto"
            }),
        )
        .await;
    assert_eq!(stale["error"]["data"]["appError"], "host_config_conflict");
    assert_eq!(
        queries.rpc(GET, get.clone()).await["result"]["userInstructions"],
        "off"
    );
    let reenable_mixed = updates
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,"expectedVersion":version,"tools":["read"],
                "appendSystemPrompt":"reopened","userInstructions":"auto"
            }),
        )
        .await;
    assert_ok(&reenable_mixed);
    let version = reenable_mixed["result"]["version"].as_u64().unwrap();
    assert_eq!(
        reenable_mixed["result"],
        json!({
            "version":version,"tools":["read"],"appendSystemPrompt":"reopened",
            "projectInstructions":"auto","userInstructions":"auto"
        })
    );
    assert_eq!(
        updates.rpc(GET, get.clone()).await["result"],
        json!({
            "version":version,"tools":["read"],"appendSystemPrompt":"reopened",
            "projectInstructions":"auto","userInstructions":"auto"
        })
    );
    let disabled_project = updates
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,"expectedVersion":version,"projectInstructions":"off"
            }),
        )
        .await;
    assert_ok(&disabled_project);
    let version = disabled_project["result"]["version"].as_u64().unwrap();
    assert_eq!(
        disabled_project["result"],
        json!({
            "version":version,"tools":["read"],"appendSystemPrompt":"reopened",
            "projectInstructions":"off","userInstructions":"auto"
        })
    );
    let reenable_project = updates
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,"expectedVersion":version,"projectInstructions":"auto"
            }),
        )
        .await;
    assert_ok(&reenable_project);
    let version = reenable_project["result"]["version"].as_u64().unwrap();
    assert_eq!(
        reenable_project["result"],
        json!({
            "version":version,"tools":["read"],"appendSystemPrompt":"reopened",
            "projectInstructions":"auto","userInstructions":"auto"
        })
    );
    let old_update = old
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,"tools":["glob"]}),
        )
        .await;
    let version = old_update["result"]["version"].as_u64().unwrap();
    assert_eq!(
        old_update["result"],
        json!({"version":version,"tools":["glob"],"appendSystemPrompt":"reopened"})
    );
    assert_eq!(
        queries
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

pub(super) async fn turn_messages(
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

pub(super) fn files(home: &Path) -> (PathBuf, PathBuf) {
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
    let params = json!({"cwd":cwd,"launchId":uuid::Uuid::new_v4().to_string()});
    let unreadable = client.rpc("session.create", params.clone()).await;
    assert_ok(&unreadable);
    assert_eq!(reads().0, before.0 + 1);
    let unreadable_id = unreadable["result"]["sessionId"].as_str().unwrap();
    let unreadable_body =
        turn_messages(&mut client, &model, unreadable_id, "main", "unreadable").await;
    assert!(
        unreadable_body.contains("USER_RULE_2986"),
        "{unreadable_body}"
    );
    assert!(
        !unreadable_body.contains("PROJECT_RULE_2986"),
        "{unreadable_body}"
    );
    std::fs::remove_file(&project).unwrap();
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
        let prompt = session
            .ensure_line(branch)
            .await
            .unwrap()
            .service::<Prompt>()
            .unwrap();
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
async fn member_sessions_do_not_read_sources_their_parent_turned_off() {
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
    for request in requests.into_iter().skip(start) {
        member |= session_id(&request) == member_id;
        let body = serde_json::to_string(&request.messages).unwrap();
        assert!(!body.contains("PROJECT_RULE_2986"), "{body}");
        assert!(!body.contains("USER_RULE_2986"), "{body}");
    }
    assert!(member);
    assert_eq!(
        (instruction_reads(&project), instruction_reads(&user)),
        before,
        "a member of a fully switched-off parent reads neither source"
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

struct InstructionFifo {
    path: PathBuf,
    link: PathBuf,
}

struct InstructionWriter {
    file: std::fs::File,
    _fifo: InstructionFifo,
}

impl InstructionWriter {
    fn finish(mut self, bytes: &[u8]) -> std::io::Result<()> {
        use std::io::Write;
        self.file.write_all(bytes)
    }
}

impl InstructionFifo {
    fn replace(path: &Path) -> Self {
        let link = path.with_extension("fifo");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&link)
                .status()
                .unwrap()
                .success()
        );
        std::fs::remove_file(path).unwrap();
        std::fs::hard_link(&link, path).unwrap();
        Self {
            path: path.to_owned(),
            link,
        }
    }

    fn try_writer(&self) -> std::io::Result<Option<std::fs::File>> {
        use std::os::unix::fs::OpenOptionsExt;
        match std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&self.link)
        {
            Ok(file) => Ok(Some(file)),
            Err(e) if e.raw_os_error() == Some(libc::ENXIO) => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn writer(self) -> InstructionWriter {
        let file = settled("reader opens the actual FIFO", async {
            loop {
                if let Some(file) = self.try_writer().unwrap() {
                    break file;
                }
                tokio::task::yield_now().await;
            }
        })
        .await;
        InstructionWriter { file, _fifo: self }
    }

    fn release_readers(&self) -> std::io::Result<()> {
        let start = std::time::Instant::now();
        while self.try_writer()?.is_some() {
            if start.elapsed() >= FLOW_GUARD {
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            std::thread::yield_now();
        }
        Ok(())
    }
}

impl Drop for InstructionFifo {
    fn drop(&mut self) {
        use std::os::unix::fs::FileTypeExt;
        if self
            .path
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_fifo())
        {
            let _ = std::fs::remove_file(&self.path);
        }
        let released = self.release_readers();
        let _ = std::fs::remove_file(&self.link);
        if !std::thread::panicking() {
            released.expect("instruction FIFO readers must close");
        }
    }
}

pub(super) fn rule_revoked(body: &str, source: &str) -> bool {
    body.contains(&format!(
        "<dim-rule source=\\\"{source}\\\" scope=\\\"branch\\\" op=\\\"revoke\\\">"
    ))
}

fn instruction_revokes(events: &[Arc<dim_agent_types::AgentEvent>], source: &str) -> usize {
    events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::PromptChanged(data) => Some(
                data.changes
                    .iter()
                    .filter(|change| {
                        matches!(change, dim_agent_types::PromptChange::Revoke { source: s, .. } if s == source)
                    })
                    .count(),
            ),
            _ => None,
        })
        .sum()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn in_place_off_keeps_the_busy_turn_and_revokes_after_the_turn_boundary() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, user) = files(&root);
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let first = turn_messages(&mut client, &model, &id, "main", "first").await;
    assert!(first.contains("PROJECT_RULE_2986") && first.contains("USER_RULE_2986"));
    let reads = (instruction_reads(&project), instruction_reads(&user));
    let before = model.requests.lock().unwrap().len();

    model.hold.store(true, Ordering::SeqCst);
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId":id,"branchId":"main",
                    "text":"tool:glob {\"patterns\":[]}"
                }),
            )
            .await,
    );
    settled("the busy request is held", model.entered.notified()).await;
    let changed = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"projectInstructions":"off"}),
        )
        .await;
    assert_ok(&changed);
    assert_eq!(
        reads,
        (instruction_reads(&project), instruction_reads(&user))
    );
    std::fs::write(&user, "USER_REFRESH_B").unwrap();
    assert_ok(
        &client
            .rpc(
                "session.prompt.refresh",
                json!({"sessionId":id,"branchId":"main"}),
            )
            .await,
    );
    model.release.notify_one();
    session.idle("main").await.unwrap();
    let continuation = {
        let requests = model.requests.lock().unwrap();
        assert_eq!(
            requests.len(),
            before + 2,
            "the busy turn ran one tool continuation"
        );
        serde_json::to_string(&requests[before + 1].messages).unwrap()
    };
    assert!(
        continuation.contains("PROJECT_RULE_2986"),
        "the busy turn keeps its project rules: {continuation}"
    );
    assert!(continuation.contains("USER_RULE_2986"));
    assert!(
        !rule_revoked(&continuation, PROJECT_INSTRUCTIONS),
        "the busy turn's continuation must not see the revocation: {continuation}"
    );
    assert!(continuation.contains("USER_REFRESH_B"), "{continuation}");

    let after = turn_messages(&mut client, &model, &id, "main", "after off").await;
    assert!(rule_revoked(&after, PROJECT_INSTRUCTIONS), "{after}");
    assert!(after.contains("USER_REFRESH_B"), "{after}");
    assert!(!rule_revoked(&after, USER_INSTRUCTIONS), "{after}");
    let events = chain_events(&session, "main", ..).await.unwrap();
    assert_eq!(instruction_revokes(&events, PROJECT_INSTRUCTIONS), 1);
    assert_eq!(instruction_revokes(&events, USER_INSTRUCTIONS), 0);
    let before = instruction_reads(&project);
    assert_ok(
        &client
            .rpc(
                "session.prompt.refresh",
                json!({"sessionId":id,"branchId":"main"}),
            )
            .await,
    );
    assert_eq!(
        before,
        instruction_reads(&project),
        "a disabled source is never read again"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_instruction_refresh_reaches_continuation_while_switch_waits_for_next_turn() {
    use dim_agent_capabilities::prompt::testing::hold_first_preparation;
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, _user) = files(&root);
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let first = turn_messages(&mut client, &model, &id, "main", "first").await;
    assert!(first.contains("PROJECT_RULE_2986") && first.contains("USER_RULE_2986"));

    let before_busy = model.requests.lock().unwrap().len();
    model.hold.store(true, Ordering::SeqCst);
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId":id,"branchId":"main",
                    "text":"tool:glob {\"patterns\":[]}"
                }),
            )
            .await,
    );
    settled("the busy request is held", model.entered.notified()).await;
    std::fs::write(&project, "PROJECT_RULE_B").unwrap();
    assert_ok(
        &client
            .rpc(
                "session.prompt.refresh",
                json!({"sessionId":id,"branchId":"main"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                UPDATE,
                json!({"sessionId":id,"expectedVersion":0,"userInstructions":"off"}),
            )
            .await,
    );
    model.release.notify_one();
    session.idle("main").await.unwrap();
    let continuation = {
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), before_busy + 2);
        serde_json::to_string(&requests[before_busy + 1].messages).unwrap()
    };
    assert!(continuation.contains("PROJECT_RULE_B"), "{continuation}");
    assert!(
        !rule_revoked(&continuation, USER_INSTRUCTIONS),
        "{continuation}"
    );

    let before = model.requests.lock().unwrap().len();
    let mut hold = hold_first_preparation(&id, "main");
    let submit = client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":"second"}),
        )
        .await;
    settled("second turn preparation is held", hold.arrived()).await;
    std::fs::write(&project, "PROJECT_RULE_C").unwrap();
    assert_ok(
        &client
            .rpc(
                "session.prompt.refresh",
                json!({"sessionId":id,"branchId":"main"}),
            )
            .await,
    );
    assert!(
        active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS)
            .as_deref()
            .is_some_and(|v| v.contains("PROJECT_RULE_C"))
    );
    hold.release();
    assert_ok(&client.response(submit).await);
    session.idle("main").await.unwrap();
    let second = {
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), before + 1);
        serde_json::to_string(&requests[before].messages).unwrap()
    };
    assert!(second.contains("PROJECT_RULE_B"), "{second}");
    assert!(!second.contains("PROJECT_RULE_C"), "{second}");
    assert!(rule_revoked(&second, USER_INSTRUCTIONS), "{second}");

    let third = turn_messages(&mut client, &model, &id, "main", "third").await;
    assert!(third.contains("PROJECT_RULE_C"), "{third}");
    assert!(rule_revoked(&third, USER_INSTRUCTIONS), "{third}");
    let events = chain_events(&session, "main", ..).await.unwrap();
    assert_eq!(instruction_revokes(&events, USER_INSTRUCTIONS), 1);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_instruction_read_never_restores_a_disabled_source() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, _user) = files(&root);
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let first = turn_messages(&mut client, &model, &id, "main", "first").await;
    assert!(first.contains("PROJECT_RULE_2986") && first.contains("USER_RULE_2986"));
    let fifo = InstructionFifo::replace(&project);
    let refresh = client
        .send(
            "session.prompt.refresh",
            json!({"sessionId":id,"branchId":"main"}),
        )
        .await;
    let writer = fifo.writer().await;
    assert_ok(
        &client
            .rpc(
                UPDATE,
                json!({"sessionId":id,"expectedVersion":0,"projectInstructions":"off"}),
            )
            .await,
    );
    std::fs::remove_file(&project).unwrap();
    std::fs::write(&project, "CURRENT_RULE_AFTER_OFF").unwrap();
    writer.finish(b"LATE_PROJECT_RULE").unwrap();
    assert_ok(&client.response(refresh).await);
    let after = turn_messages(&mut client, &model, &id, "main", "after late read").await;
    assert!(rule_revoked(&after, PROJECT_INSTRUCTIONS), "{after}");
    assert!(!after.contains("LATE_PROJECT_RULE"), "{after}");
    assert!(after.contains("USER_RULE_2986"));
    assert!(!rule_revoked(&after, USER_INSTRUCTIONS), "{after}");
    let events = chain_events(&session, "main", ..).await.unwrap();
    assert_eq!(instruction_revokes(&events, PROJECT_INSTRUCTIONS), 1);
    let before = instruction_reads(&project);
    assert_ok(
        &client
            .rpc(
                "session.prompt.refresh",
                json!({"sessionId":id,"branchId":"main"}),
            )
            .await,
    );
    assert_eq!(
        before,
        instruction_reads(&project),
        "a disabled source is never read again"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stale_read_after_disable_is_dropped() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, _user) = files(&root);
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let first = turn_messages(&mut client, &model, &id, "main", "first").await;
    assert!(first.contains("PROJECT_RULE_2986"));
    let fifo = InstructionFifo::replace(&project);
    let refresh = client
        .send(
            "session.prompt.refresh",
            json!({"sessionId":id,"branchId":"main"}),
        )
        .await;
    let writer = fifo.writer().await;
    assert_ok(
        &client
            .rpc(
                UPDATE,
                json!({"sessionId":id,"expectedVersion":0,"projectInstructions":"off"}),
            )
            .await,
    );
    std::fs::remove_file(&project).unwrap();
    std::fs::write(&project, "CURRENT_RULE_AFTER_OFF").unwrap();
    let reads = instruction_reads(&project);
    let next = turn_messages(&mut client, &model, &id, "main", "after off").await;
    assert!(rule_revoked(&next, PROJECT_INSTRUCTIONS), "{next}");
    assert!(!next.contains("CURRENT_RULE_AFTER_OFF"), "{next}");
    writer.finish(b"STALE_RULE").unwrap();
    assert_ok(&client.response(refresh).await);
    let after = turn_messages(&mut client, &model, &id, "main", "after stale read").await;
    assert!(!after.contains("STALE_RULE"), "{after}");
    assert_eq!(instruction_reads(&project), reads);
    let entries = session
        .line("main")
        .unwrap()
        .get::<PromptSnapshot>()
        .unwrap();
    assert!(
        entries
            .entries
            .values()
            .all(|entry| entry.source != PROJECT_INSTRUCTIONS),
        "{entries:#?}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stale_instruction_batch_never_overrides_the_latest_adoption() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, user) = files(&root);
    let id = create_host(&mut client, &root).await;
    let first = turn_messages(&mut client, &model, &id, "main", "first").await;
    assert!(first.contains("PROJECT_RULE_2986") && first.contains("USER_RULE_2986"));
    std::fs::write(&project, "STALE_RULE").unwrap();
    let fifo = InstructionFifo::replace(&user);
    let refresh = client
        .send(
            "session.prompt.refresh",
            json!({"sessionId":id,"branchId":"main"}),
        )
        .await;
    let writer = fifo.writer().await;
    assert_ok(
        &client
            .rpc(
                UPDATE,
                json!({"sessionId":id,"expectedVersion":0,"projectInstructions":"off"}),
            )
            .await,
    );
    let next = turn_messages(&mut client, &model, &id, "main", "disabled").await;
    assert!(rule_revoked(&next, PROJECT_INSTRUCTIONS), "{next}");
    writer.finish(b"USER_RULE_2986").unwrap();
    assert_ok(&client.response(refresh).await);
    let after = turn_messages(&mut client, &model, &id, "main", "after stale batch").await;
    assert!(after.contains("USER_RULE_2986"), "{after}");
    assert!(!after.contains("STALE_RULE"), "{after}");
    assert_eq!(
        active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS),
        None
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn opening_a_child_branch_while_the_project_source_is_disabled_stays_valid() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, user) = files(&root);
    let id = create_host_with(&mut client, &root, &["glob", "branch"]).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let first = turn_messages(&mut client, &model, &id, "main", "first").await;
    assert!(first.contains("PROJECT_RULE_2986") && first.contains("USER_RULE_2986"));
    std::fs::write(&user, "USER_RULE_B").unwrap();
    let fifo = InstructionFifo::replace(&project);
    let at = session.line("main").unwrap().sequence();
    let create = client
        .send(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":at,"prompt":"child"}),
        )
        .await;
    let writer = fifo.writer().await;
    assert_ok(
        &client
            .rpc(
                UPDATE,
                json!({"sessionId":id,"expectedVersion":0,"projectInstructions":"off"}),
            )
            .await,
    );
    writer.finish(&[0xff]).unwrap();
    let opened = client.response(create).await;
    assert_ok(&opened);
    let child = opened["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&child).await.unwrap();
    let child_first = turn_messages(&mut client, &model, &id, &child, "child first").await;
    assert!(
        rule_revoked(&child_first, PROJECT_INSTRUCTIONS),
        "{child_first}"
    );
    assert!(!child_first.contains("LATE_PROJECT_RULE"), "{child_first}");
    assert!(child_first.contains("USER_RULE_B"), "{child_first}");
    let main_after = turn_messages(&mut client, &model, &id, "main", "main after child").await;
    assert!(
        rule_revoked(&main_after, PROJECT_INSTRUCTIONS),
        "{main_after}"
    );
    assert!(main_after.contains("USER_RULE_2986"), "{main_after}");
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn project_precedence_on_a_shared_path_follows_the_project_switch() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, user) = files(&root);
    std::fs::remove_file(&project).unwrap();
    std::os::unix::fs::symlink(&user, &project).unwrap();
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let first = turn_messages(&mut client, &model, &id, "main", "first").await;
    assert!(first.contains("USER_RULE_2986"), "{first}");
    let active = |root: &str| {
        session
            .line(root)
            .unwrap()
            .get::<PromptSnapshot>()
            .unwrap()
            .entries
            .into_values()
            .filter(|entry| entry.body.contains("USER_RULE_2986"))
            .map(|entry| entry.source.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(active("main"), vec![PROJECT_INSTRUCTIONS.to_string()]);
    let reads = (instruction_reads(&project), instruction_reads(&user));
    let changed = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"projectInstructions":"off"}),
        )
        .await;
    assert_ok(&changed);
    let after = turn_messages(&mut client, &model, &id, "main", "project off").await;
    assert!(rule_revoked(&after, PROJECT_INSTRUCTIONS), "{after}");
    assert!(active("main").is_empty());
    assert_eq!(
        (instruction_reads(&project), instruction_reads(&user)),
        reads,
        "disabling project must not read files at turn start"
    );
    refresh_main(&mut client, &id).await;
    assert_eq!(active("main"), vec![USER_INSTRUCTIONS.to_string()]);
    assert_eq!(
        (instruction_reads(&project), instruction_reads(&user)),
        (reads.0, reads.1 + 1),
        "explicit refresh reloads the shared file under user instructions"
    );
    let reloaded = turn_messages(&mut client, &model, &id, "main", "after refresh").await;
    assert!(reloaded.contains(USER_INSTRUCTIONS), "{reloaded}");
    assert!(reloaded.contains("USER_RULE_2986"), "{reloaded}");
    assert_eq!(
        (instruction_reads(&project), instruction_reads(&user)),
        (reads.0, reads.1 + 1)
    );
    let version = changed["result"]["version"].clone();
    let reenabled = client
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,"expectedVersion":version,"projectInstructions":"auto"
            }),
        )
        .await;
    assert_ok(&reenabled);
    let restored = turn_messages(&mut client, &model, &id, "main", "project back").await;
    assert!(rule_revoked(&restored, USER_INSTRUCTIONS), "{restored}");
    assert_eq!(active("main"), vec![PROJECT_INSTRUCTIONS.to_string()]);
    assert_eq!(
        (instruction_reads(&project), instruction_reads(&user)),
        (reads.0 + 1, reads.1 + 1),
        "reopening the project source reads the shared file once and revokes the user copy"
    );
    let settled = turn_messages(&mut client, &model, &id, "main", "settled").await;
    assert!(rule_revoked(&settled, USER_INSTRUCTIONS), "{settled}");
    assert_eq!(
        (instruction_reads(&project), instruction_reads(&user)),
        (reads.0 + 1, reads.1 + 1)
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn project_switches_do_not_extra_read_a_separate_user_source() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, user) = files(&root);
    let id = create_host(&mut client, &root).await;
    let first = turn_messages(&mut client, &model, &id, "main", "first").await;
    assert!(first.contains("PROJECT_RULE_2986") && first.contains("USER_RULE_2986"));
    let reads = (instruction_reads(&project), instruction_reads(&user));
    let changed = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"projectInstructions":"off"}),
        )
        .await;
    assert_ok(&changed);
    let after = turn_messages(&mut client, &model, &id, "main", "project off").await;
    assert!(rule_revoked(&after, PROJECT_INSTRUCTIONS), "{after}");
    assert!(after.contains("USER_RULE_2986"), "{after}");
    assert_eq!(
        (instruction_reads(&project), instruction_reads(&user)),
        reads,
        "separate user source must not be re-read when the project switches"
    );
    let version = changed["result"]["version"].clone();
    let reenabled = client
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,"expectedVersion":version,"projectInstructions":"auto"
            }),
        )
        .await;
    assert_ok(&reenabled);
    let restored = turn_messages(&mut client, &model, &id, "main", "project back").await;
    assert!(restored.contains("PROJECT_RULE_2986"), "{restored}");
    assert!(restored.contains("USER_RULE_2986"), "{restored}");
    assert_eq!(
        (instruction_reads(&project), instruction_reads(&user)),
        (reads.0 + 1, reads.1),
        "reopening the project source must not re-read a separate user source"
    );
    let settled = turn_messages(&mut client, &model, &id, "main", "settled").await;
    assert!(settled.contains("PROJECT_RULE_2986"), "{settled}");
    assert_eq!(
        (instruction_reads(&project), instruction_reads(&user)),
        (reads.0 + 1, reads.1)
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn re_enabling_a_disabled_source_while_busy_keeps_the_turn_and_reads_next() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, _user) = files(&root);
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let flip = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"projectInstructions":"off"}),
        )
        .await;
    assert_ok(&flip);
    let first = turn_messages(&mut client, &model, &id, "main", "first").await;
    assert!(rule_revoked(&first, PROJECT_INSTRUCTIONS), "{first}");
    let version = flip["result"]["version"].clone();
    let reads = instruction_reads(&project);
    std::fs::write(&project, "ONLY_AFTER_AUTO").unwrap();
    let before = model.requests.lock().unwrap().len();
    model.hold.store(true, Ordering::SeqCst);
    model.retry.store(true, Ordering::SeqCst);
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId":id,"branchId":"main",
                    "text":"tool:glob {\"patterns\":[]}"
                }),
            )
            .await,
    );
    settled("the busy request is held", model.entered.notified()).await;
    let reenabled = client
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,"expectedVersion":version,
                "projectInstructions":"auto"
            }),
        )
        .await;
    assert_ok(&reenabled);
    assert_ok(
        &client
            .rpc(
                "session.prompt.refresh",
                json!({"sessionId":id,"branchId":"main"}),
            )
            .await,
    );
    model.release.notify_one();
    session.idle("main").await.unwrap();
    let during = model.requests.lock().unwrap()[before..]
        .iter()
        .map(|request| {
            serde_json::to_string(&request.messages)
                .unwrap()
                .contains("ONLY_AFTER_AUTO")
        })
        .collect::<Vec<_>>();
    assert_eq!(during.len(), 3, "{during:?}");
    assert!(during.iter().all(|seen| !seen), "{during:?}");
    let next = turn_messages(&mut client, &model, &id, "main", "next").await;
    assert!(next.contains("ONLY_AFTER_AUTO"), "{next}");
    assert_eq!(instruction_reads(&project), reads + 1);
    let settled = turn_messages(&mut client, &model, &id, "main", "settled").await;
    assert!(settled.contains("ONLY_AFTER_AUTO"), "{settled}");
    assert_eq!(instruction_reads(&project), reads + 1);
    assert_eq!(
        client.rpc(GET, json!({"sessionId":id})).await["result"]["tools"],
        json!(["glob"])
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unrelated_updates_after_restart_do_not_read_instruction_files() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, user) = files(&root);
    let id = create_host(&mut client, &root).await;
    let change = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"userInstructions":"off"}),
        )
        .await;
    assert_ok(&change);
    let mut version = change["result"]["version"].clone();
    turn_messages(&mut client, &model, &id, "main", "off").await;
    let change = client
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,"expectedVersion":version,"appendSystemPrompt":"EDITED"
            }),
        )
        .await;
    assert_ok(&change);
    version = change["result"]["version"].clone();
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let (server, mut client, model) = product(&root, None).await;
    let reply = client.rpc(GET, json!({"sessionId":id})).await;
    assert_ok(&reply);
    let reads = || (instruction_reads(&project), instruction_reads(&user));
    let before = reads();
    std::fs::write(&user, "UNEXPECTED_USER_AFTER_RESTART").unwrap();
    std::fs::write(&project, "UNEXPECTED_PROJECT_AFTER_RESTART").unwrap();
    let append = turn_messages(&mut client, &model, &id, "main", "append").await;
    let mid = reads();
    let change = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,"tools":[]}),
        )
        .await;
    assert_ok(&change);
    let tools = turn_messages(&mut client, &model, &id, "main", "tools").await;
    let after = reads();
    assert_eq!(before, mid, "appending must not read instruction files");
    assert_eq!(
        before, after,
        "tool changes must not read instruction files"
    );
    assert!(!append.contains("UNEXPECTED_") && !tools.contains("UNEXPECTED_"));
    server.shutdown();
    server.join().await.unwrap();
}

async fn in_place_modes_survive_restart_and_reload(postgres: Option<PathBuf>) {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, postgres.clone()).await;
    let (project, user) = files(&root);
    let id = create_host(&mut client, &root).await;
    let first = turn_messages(&mut client, &model, &id, "main", "first").await;
    assert!(first.contains("PROJECT_RULE_2986") && first.contains("USER_RULE_2986"));
    let changed = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"projectInstructions":"off"}),
        )
        .await;
    assert_ok(&changed);
    let version = changed["result"]["version"].as_u64().unwrap();
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let project_reads_before_restart = instruction_reads(&project);
    let (server, mut client, model) = product(&root, postgres).await;
    let mut queries = negotiated(&server, 3).await;
    assert_eq!(
        queries.rpc(GET, json!({"sessionId":id})).await["result"]["projectInstructions"],
        "off"
    );
    assert_eq!(
        instruction_reads(&project),
        project_reads_before_restart,
        "restarting a session with projectInstructions off must not read the project file"
    );
    let reads = (instruction_reads(&project), instruction_reads(&user));
    let unrelated = client
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,"expectedVersion":version,"appendSystemPrompt":"restarted"
            }),
        )
        .await;
    assert_ok(&unrelated);
    let version = unrelated["result"]["version"].as_u64().unwrap();
    assert_eq!(
        (instruction_reads(&project), instruction_reads(&user)),
        reads,
        "an unrelated update must not read instruction files"
    );
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let request = {
        let before = model.requests.lock().unwrap().len();
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({"sessionId":id,"branchId":"main","text":"after restart"}),
                )
                .await,
        );
        session.idle("main").await.unwrap();
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), before + 1);
        let request = requests[before].clone();
        serde_json::to_string(&request.messages).unwrap()
    };
    assert!(!rule_revoked(&request, USER_INSTRUCTIONS), "{request}");
    assert!(request.contains("USER_RULE_2986"), "{request}");
    assert!(rule_revoked(&request, PROJECT_INSTRUCTIONS), "{request}");
    for (at, present) in [
        (0u64, true),
        (session.line("main").unwrap().sequence(), false),
    ] {
        let fork = client
            .rpc("session.fork", json!({"sessionId":id,"at":at}))
            .await;
        assert_ok(&fork);
        let fork = fork["result"]["sessionId"].as_str().unwrap().to_owned();
        let forked = turn_messages(&mut client, &model, &fork, "main", "forked").await;
        assert_eq!(
            rule_revoked(&forked, PROJECT_INSTRUCTIONS),
            !present,
            "fork at {at}"
        );
        assert!(forked.contains("USER_RULE_2986"), "fork at {at}");
    }
    let before = instruction_reads(&project);
    let reenabled = client
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,"expectedVersion":version,
                "tools":[],"projectInstructions":"auto"
            }),
        )
        .await;
    assert_ok(&reenabled);
    assert_eq!(
        queries.rpc(GET, json!({"sessionId":id})).await["result"]["projectInstructions"],
        "auto"
    );
    let after = turn_messages(&mut client, &model, &id, "main", "reopened").await;
    assert!(after.contains("PROJECT_RULE_2986"), "{after}");
    assert!(after.contains("USER_RULE_2986"), "{after}");
    assert_eq!(instruction_reads(&project), before + 1);
    let settled = turn_messages(&mut client, &model, &id, "main", "reopened settled").await;
    assert!(settled.contains("PROJECT_RULE_2986"), "{settled}");
    assert_eq!(instruction_reads(&project), before + 1);
    let at = session.line("main").unwrap().sequence();
    let fork = client
        .rpc("session.fork", json!({"sessionId":id,"at":at}))
        .await;
    assert_ok(&fork);
    let fork = fork["result"]["sessionId"].as_str().unwrap().to_owned();
    let forked = turn_messages(&mut client, &model, &fork, "main", "forked after reopen").await;
    assert!(forked.contains("PROJECT_RULE_2986"), "{forked}");
    assert!(forked.contains("USER_RULE_2986"), "{forked}");
    assert!(instruction_reads(&project) > before + 1);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_in_place_modes_survive_restart_and_reload() {
    in_place_modes_survive_restart_and_reload(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_POSTGRES_URL_FILE for a disposable PostgreSQL database"]
async fn postgres_in_place_modes_survive_restart_and_reload() {
    in_place_modes_survive_restart_and_reload(Some(
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE")
            .unwrap()
            .into(),
    ))
    .await;
}

pub(super) async fn set_project_mode(client: &mut Client, id: &str, mode: &str) {
    let version = client.rpc(GET, json!({"sessionId":id})).await["result"]["version"].clone();
    let change = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,"projectInstructions":mode}),
        )
        .await;
    assert_ok(&change);
}

pub(super) async fn refresh_main(client: &mut Client, id: &str) -> Value {
    let result = client
        .rpc(
            "session.prompt.refresh",
            json!({"sessionId":id,"branchId":"main"}),
        )
        .await;
    assert_ok(&result);
    result["result"].clone()
}

pub(super) fn active_instruction_body(
    server: &RunningServer,
    id: &str,
    source: &str,
) -> Option<String> {
    server
        .agent()
        .unwrap()
        .get_session(id)
        .unwrap()
        .line("main")
        .unwrap()
        .get::<PromptSnapshot>()
        .unwrap()
        .entries
        .into_values()
        .find(|entry| entry.source == source)
        .map(|entry| entry.body)
}

fn shared_project(root: &Path) -> (PathBuf, PathBuf) {
    let (project, user) = files(root);
    std::fs::remove_file(&project).unwrap();
    std::os::unix::fs::symlink(&user, &project).unwrap();
    (project, user)
}

struct SharedUserPoll {
    server: RunningServer,
    client: Client,
    model: Arc<Recorder>,
    id: String,
    user: PathBuf,
    ready: HeldRead,
    done: HeldRead,
}

async fn shared_user_poll(root: &Path) -> SharedUserPoll {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;

    let (server, mut client, model) = product_with_poll(root, Duration::from_secs(2)).await;
    let (_, user) = shared_project(root);
    let id = create_host(&mut client, root).await;
    set_project_mode(&mut client, &id, "off").await;
    refresh_main(&mut client, &id).await;
    let warm = turn_messages(&mut client, &model, &id, "main", "warm").await;
    assert!(warm.contains("USER_RULE_2986"), "{warm}");
    let ready = hold_read_after_check(&id, "periodic-ready:main");
    let done = hold_read_after_check(&id, "periodic-done:main");
    SharedUserPoll {
        server,
        client,
        model,
        id,
        user,
        ready,
        done,
    }
}

pub(super) async fn product_with_poll(
    home: &Path,
    every: Duration,
) -> (RunningServer, Client, Arc<Recorder>) {
    product_with_poll_and_clock(
        home,
        every,
        Arc::new(dim_agent_capabilities::prompt::sources::local_today),
    )
    .await
}

async fn product_with_poll_and_clock(
    home: &Path,
    every: Duration,
    today: dim_agent_capabilities::prompt::sources::Today,
) -> (RunningServer, Client, Arc<Recorder>) {
    let native = home.join("native");
    std::fs::create_dir_all(home.join("user")).unwrap();
    std::fs::create_dir_all(home.join("work")).unwrap();
    let model = Arc::new(Recorder::default());
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_local_execution(
        &mut builder,
        ModelProviderPlugin::new,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: native.join("outputs"),
        },
        Default::default(),
    );
    dim_agent_capabilities::prompt::sources::install_with_clock(&mut builder, today, every);
    dim_app_server::permissions::rules::install(&mut builder);
    dim_codemode::install(&mut builder);
    dim_agent_questions::install(&mut builder);
    dim_app_server::collaboration::install(&mut builder);
    defaults::mock_model_hosts_with_model(&mut builder, HistoryRenderer::default(), model.clone());
    let server = serve(
        builder,
        ServerConfig {
            product_home: Some(home.into()),
            platform_home: Some(home.join("user")),
            target_home: Some(native.clone()),
            unix_path: Some(native.join("daemon.sock")),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let client = Client::new_version(&server, false, 3).await;
    (server, client, model)
}

async fn product_with_compaction(
    home: &Path,
    postgres: Option<PathBuf>,
) -> (RunningServer, Client, Arc<Recorder>) {
    use dim_agent_capabilities::{
        context::methods::ContextMethodsPlugin,
        context::model::window_facts,
        defaults::adapters::DefaultPrepareModelPlugin,
        host::{
            CompactionInput, CompactionStrategy, CompactionStrategyHost, ContextModel,
            ContextModelHost, IdentityContext, ModelHost, PrepareContextHost, ResolveContextModel,
            StrategyDiagnostics, StrategyOutcome,
        },
    };
    struct Short;
    impl ResolveContextModel for Short {
        fn resolve(
            &self,
            request: Arc<ModelRequest>,
            _: CancellationToken,
        ) -> HostFuture<'_, Arc<dyn ContextModel>> {
            Box::pin(async move { Ok(window_facts(32000, 2048., &request)) })
        }
    }
    impl CompactionStrategy for Short {
        fn name(&self) -> &str {
            "short"
        }
        fn replacement_size(&self, _: &dyn ContextModel, _: f64) -> f64 {
            32.
        }
        fn compact(
            &self,
            input: CompactionInput,
            _: CancellationToken,
        ) -> HostFuture<'_, StrategyOutcome> {
            Box::pin(async move {
                let diagnostics = StrategyDiagnostics {
                    model_usage: None,
                    model_call_count: 0,
                    record: dim_agent_types::CompactionStrategyRecord {
                        kind: "short".into(),
                        details: Default::default(),
                    },
                };
                Ok(match input.cut() {
                    Some(cut) => StrategyOutcome::Completed {
                        retain_from: cut.retain_from.clone(),
                        replacement: vec![dim_agent_capabilities::history::summary_message(
                            "short",
                        )],
                        diagnostics,
                    },
                    None => StrategyOutcome::Skipped {
                        reason: "nothing_to_compact".into(),
                        diagnostics,
                    },
                })
            })
        }
    }

    let native = home.join("native");
    std::fs::create_dir_all(home.join("user")).unwrap();
    std::fs::create_dir_all(home.join("work")).unwrap();
    let model = Arc::new(Recorder::default());
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_local_execution(
        &mut builder,
        ModelProviderPlugin::new,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: native.join("outputs"),
        },
        Default::default(),
    );
    dim_app_server::permissions::rules::install(&mut builder);
    dim_codemode::install(&mut builder);
    dim_agent_questions::install(&mut builder);
    dim_app_server::collaboration::install(&mut builder);
    builder
        .session_value(Arc::new(HistoryRenderer::default()))
        .process_value(Arc::new(ModelHost(model.clone())))
        .session_value(Arc::new(PrepareContextHost(Arc::new(IdentityContext))))
        .session_value(Arc::new(ContextModelHost(Some(Arc::new(Short)))))
        .session_value(Arc::new(CompactionStrategyHost(Some(Arc::new(Short)))))
        .require_feature(
            Feature::new("PrepareModelHost").session("PrepareModelHost", |names| {
                Ok(Box::new(DefaultPrepareModelPlugin::new(names)?))
            }),
        )
        .require_feature(
            Feature::new("ContextMethods").session("ContextMethods", |names| {
                Ok(Box::new(ContextMethodsPlugin::new(names)?))
            }),
        );
    let server = serve(
        builder,
        ServerConfig {
            session_postgres_url_file: postgres,
            product_home: Some(home.into()),
            platform_home: Some(home.join("user")),
            target_home: Some(native.clone()),
            unix_path: Some(native.join("daemon.sock")),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let client = Client::new_version(&server, false, 3).await;
    (server, client, model)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn idle_refresh_revokes_a_disabled_instruction_source() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, _) = files(&root);
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    turn_messages(&mut client, &model, &id, "main", "prime").await;
    let reads_before = instruction_reads(&project);
    set_project_mode(&mut client, &id, "off").await;
    let refreshed = refresh_main(&mut client, &id).await;
    let active = active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS);
    let reads_after = instruction_reads(&project);
    let next = turn_messages(&mut client, &model, &id, "main", "next").await;
    let again = turn_messages(&mut client, &model, &id, "main", "again").await;
    let revokes = instruction_revokes(
        &chain_events(&session, "main", ..).await.unwrap(),
        PROJECT_INSTRUCTIONS,
    );
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(refreshed["outcome"], "adopted");
    assert_eq!(active, None);
    assert_eq!(reads_after, reads_before);
    assert!(rule_revoked(&next, PROJECT_INSTRUCTIONS));
    assert!(rule_revoked(&again, PROJECT_INSTRUCTIONS));
    assert_eq!(revokes, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_idle_refresh_supersedes_an_earlier_busy_refresh_for_the_next_turn() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, _) = files(&root);
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();

    model.hold.store(true, Ordering::SeqCst);
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"busy"}),
            )
            .await,
    );
    settled("the busy request is held", model.entered.notified()).await;
    std::fs::write(&project, "RULE_BUSY_B").unwrap();
    assert_eq!(refresh_main(&mut client, &id).await["outcome"], "adopted");
    model.release.notify_one();
    session.idle("main").await.unwrap();

    std::fs::write(&project, "RULE_IDLE_C").unwrap();
    assert_eq!(refresh_main(&mut client, &id).await["outcome"], "adopted");
    let before = active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS);
    let next = turn_messages(&mut client, &model, &id, "main", "next").await;
    let after = active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS);
    assert_eq!(before, after);
    assert!(after.as_deref().is_some_and(|v| v.contains("RULE_IDLE_C")));
    assert!(
        next.rfind("RULE_IDLE_C") > next.rfind("RULE_BUSY_B") && next.contains("RULE_BUSY_B"),
        "{next}"
    );

    model.hold.store(true, Ordering::SeqCst);
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"busy revert"}),
            )
            .await,
    );
    settled("second busy request is held", model.entered.notified()).await;
    std::fs::write(&project, "RULE_BUSY_D").unwrap();
    assert_eq!(refresh_main(&mut client, &id).await["outcome"], "adopted");
    model.release.notify_one();
    session.idle("main").await.unwrap();

    std::fs::write(&project, "RULE_IDLE_C").unwrap();
    refresh_main(&mut client, &id).await;
    let revert_next = turn_messages(&mut client, &model, &id, "main", "after revert").await;
    let after_revert = active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS);
    server.shutdown();
    server.join().await.unwrap();
    assert!(
        after_revert
            .as_deref()
            .is_some_and(|v| v.contains("RULE_IDLE_C"))
    );
    assert!(
        revert_next.rfind("RULE_IDLE_C") > revert_next.rfind("RULE_BUSY_D")
            && revert_next.contains("RULE_BUSY_D"),
        "{revert_next}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refresh_during_next_turn_preparation_does_not_drop_the_ready_update() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, _) = files(&root);
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();

    model.hold.store(true, Ordering::SeqCst);
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"busy"}),
            )
            .await,
    );
    settled("the busy request is held", model.entered.notified()).await;
    std::fs::write(&project, "BEFORE_NEXT_TURN").unwrap();
    assert_eq!(refresh_main(&mut client, &id).await["outcome"], "adopted");
    model.release.notify_one();
    session.idle("main").await.unwrap();

    let mut hold = hold_first_preparation(&id, "main");
    let submit = client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":"next"}),
        )
        .await;
    settled("next turn preparation is held", hold.arrived()).await;
    std::fs::write(&project, "PROJECT_RULE_2986").unwrap();
    assert_eq!(refresh_main(&mut client, &id).await["outcome"], "adopted");
    hold.release();
    assert_ok(&client.response(submit).await);
    session.idle("main").await.unwrap();

    let second = serde_json::to_string(&model.requests.lock().unwrap()[1].messages).unwrap();
    let after_second = active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS);
    let third = turn_messages(&mut client, &model, &id, "main", "third").await;
    let after_third = active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS);
    server.shutdown();
    server.join().await.unwrap();
    assert!(second.contains("BEFORE_NEXT_TURN"), "{second}");
    assert!(
        second.rfind("BEFORE_NEXT_TURN") > second.rfind("PROJECT_RULE_2986"),
        "{second}"
    );
    assert!(
        after_second
            .as_deref()
            .is_some_and(|v| v.contains("PROJECT_RULE_2986")),
        "{after_second:?}"
    );
    assert!(
        third.rfind("PROJECT_RULE_2986") > third.rfind("BEFORE_NEXT_TURN"),
        "{third}"
    );
    assert!(
        after_third
            .as_deref()
            .is_some_and(|v| v.contains("PROJECT_RULE_2986")),
        "{after_third:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn disabling_a_source_adopts_and_revokes_once_across_retries_and_tool_continuations() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, _) = files(&root);
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();

    turn_messages(&mut client, &model, &id, "main", "prime").await;
    set_project_mode(&mut client, &id, "off").await;
    std::fs::write(&project, "DURING_TURN_VERSION").unwrap();

    let starting_reads = instruction_reads(&project);
    let begin = session.line("main").unwrap().sequence();
    model.hold.store(true, Ordering::SeqCst);
    model.retry.store(true, Ordering::SeqCst);
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId":id,"branchId":"main",
                    "text":"tool:glob {\"pattern\":\"*\"}"
                }),
            )
            .await,
    );
    settled("the first request is held", model.entered.notified()).await;
    model.release.notify_one();
    session.idle("main").await.unwrap();

    let seen: Vec<_> = model
        .requests
        .lock()
        .unwrap()
        .iter()
        .skip(1)
        .map(|req| {
            let body = serde_json::to_string(&req.messages).unwrap();
            (
                rule_revoked(&body, PROJECT_INSTRUCTIONS),
                body.contains("DURING_TURN_VERSION"),
            )
        })
        .collect();
    let reads = instruction_reads(&project) - starting_reads;
    let events = chain_events(&session, "main", ..).await.unwrap();
    let adopts = events
        .iter()
        .filter(|e| e.sequence > begin && e.kind.key() == "host-config/adopted")
        .count();
    let revokes = instruction_revokes(&events, PROJECT_INSTRUCTIONS);
    let active = active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS);
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(seen, vec![(true, false); 3], "active={active:?}");
    assert_eq!(reads, 0);
    assert_eq!(adopts, 1);
    assert_eq!(revokes, 1);
    assert_eq!(active, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn periodic_checks_carry_stamps_and_never_restore_a_disabled_source() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product_with_poll(&root, Duration::from_secs(2)).await;
    let (project, user) = files(&root);
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    turn_messages(&mut client, &model, &id, "main", "prime").await;

    std::fs::write(&project, "POLL_OLD_PROJECT").unwrap();
    let fifo = InstructionFifo::replace(&user);
    let writer = fifo.writer().await;
    std::fs::remove_file(&user).unwrap();
    std::fs::write(&user, "POLL_USER_CHANGED").unwrap();

    set_project_mode(&mut client, &id, "off").await;
    let revoked = turn_messages(&mut client, &model, &id, "main", "after off").await;
    let after_off = active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS);
    writer.finish(b"POLL_USER_CHANGED").unwrap();

    settled("the periodic batch published user instructions", async {
        while !active_instruction_body(&server, &id, USER_INSTRUCTIONS)
            .is_some_and(|v| v.contains("POLL_USER_CHANGED"))
        {
            tokio::task::yield_now().await;
        }
    })
    .await;
    session.idle("main").await.unwrap();
    let after_poll = active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS);
    let next = turn_messages(&mut client, &model, &id, "main", "after patrol").await;
    let after_next = active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS);
    server.shutdown();
    server.join().await.unwrap();
    assert!(rule_revoked(&revoked, PROJECT_INSTRUCTIONS));
    assert_eq!((after_off, after_poll, after_next), (None, None, None));
    assert!(!next.contains("POLL_OLD_PROJECT"), "{next}");
    assert!(next.contains("POLL_USER_CHANGED"), "{next}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_shared_path_after_project_disable_does_not_reread_user_on_followup_turns() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, user) = files(&root);
    std::fs::remove_file(&project).unwrap();
    std::os::unix::fs::symlink(&user, &project).unwrap();
    let id = create_host(&mut client, &root).await;
    turn_messages(&mut client, &model, &id, "main", "prime").await;
    set_project_mode(&mut client, &id, "off").await;
    turn_messages(&mut client, &model, &id, "main", "off").await;
    let reads_before_refresh = (instruction_reads(&project), instruction_reads(&user));
    refresh_main(&mut client, &id).await;
    assert_eq!(
        (instruction_reads(&project), instruction_reads(&user)),
        (reads_before_refresh.0, reads_before_refresh.1 + 1)
    );
    assert!(
        active_instruction_body(&server, &id, USER_INSTRUCTIONS)
            .as_deref()
            .is_some_and(|v| v.contains("USER_RULE_2986"))
    );

    let reads_before = instruction_reads(&user);
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let begin = session.line("main").unwrap().sequence();
    std::fs::write(&user, "NOT_REFRESHED_USER").unwrap();
    let second = turn_messages(&mut client, &model, &id, "main", "second").await;
    let third = turn_messages(&mut client, &model, &id, "main", "third").await;
    let reads = instruction_reads(&user) - reads_before;
    let adopts = chain_events(&session, "main", ..)
        .await
        .unwrap()
        .into_iter()
        .filter(|e| e.sequence > begin && e.kind.key() == "host-config/adopted")
        .count();
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(reads, 0);
    assert_eq!(adopts, 0);
    assert!(!second.contains("NOT_REFRESHED_USER"), "{second}");
    assert!(!third.contains("NOT_REFRESHED_USER"), "{third}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelling_a_busy_turn_keeps_deferred_refresh_and_survives_unload() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, user) = files(&root);
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();

    model.hold.store(true, Ordering::SeqCst);
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"busy"}),
            )
            .await,
    );
    settled("the held request", model.entered.notified()).await;
    std::fs::write(&user, "REFRESHED_BEFORE_CANCEL").unwrap();
    refresh_main(&mut client, &id).await;
    set_project_mode(&mut client, &id, "off").await;
    assert_ok(
        &client
            .rpc("session.stop", json!({"sessionId":id,"branchId":"main"}))
            .await,
    );
    session.idle("main").await.unwrap();

    let reads_before = instruction_reads(&project);
    let next = turn_messages(&mut client, &model, &id, "main", "after cancel").await;
    assert!(rule_revoked(&next, PROJECT_INSTRUCTIONS));
    assert!(next.contains("REFRESHED_BEFORE_CANCEL"), "{next}");

    assert_ok(&client.rpc("session.detach", json!({"sessionId":id})).await);
    settled("unload", async {
        while !session.unload_if_idle().await.unwrap() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let mut updated = Client::new_version_offering(&server, false, 3, &[UPDATE_FEATURE]).await;
    let current = updated.rpc(GET, json!({"sessionId":id})).await;
    assert_eq!(current["result"]["projectInstructions"], "off");
    let same = updated
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,
                "expectedVersion":current["result"]["version"],
                "projectInstructions":"off"
            }),
        )
        .await;
    assert_eq!(current["result"], same["result"]);
    let resume = turn_messages(&mut updated, &model, &id, "main", "after unload").await;
    assert!(rule_revoked(&resume, PROJECT_INSTRUCTIONS));
    let reads = instruction_reads(&project) - reads_before;
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(reads, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_mixed_storage_write_leaves_previous_host_config_intact() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    files(&root);
    let id = create_host(&mut client, &root).await;
    turn_messages(&mut client, &model, &id, "main", "prime").await;
    let db = rusqlite::Connection::open(root.join("native/dimcode.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_host BEFORE INSERT ON timeline_events \
         WHEN NEW.kind='host-config/updated' \
         BEGIN SELECT RAISE(ABORT,'write failure'); END;",
    )
    .unwrap();
    let failed = client
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,
                "expectedVersion":0,
                "tools":[],
                "appendSystemPrompt":"FAILED",
                "projectInstructions":"off",
                "userInstructions":"off"
            }),
        )
        .await;
    assert!(failed.get("error").is_some(), "{failed}");
    let count: i64 = db
        .query_row(
            "SELECT count(*) FROM timeline_events WHERE session_id=?1 AND kind='host-config/updated'",
            [&id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
    server.shutdown();
    let _ = server.join().await;
    db.execute_batch("DROP TRIGGER reject_host").unwrap();
    drop(db);

    let (server, _, model) = product(&root, None).await;
    let mut client = Client::new_version_offering(&server, false, 3, &[UPDATE_FEATURE]).await;
    let get = client.rpc(GET, json!({"sessionId":id})).await;
    assert_eq!(
        get["result"],
        json!({
            "version":0,
            "tools":["glob"],
            "appendSystemPrompt":"OLD_HOST",
            "projectInstructions":"auto",
            "userInstructions":"auto"
        })
    );
    let next = turn_messages(&mut client, &model, &id, "main", "after write failure").await;
    assert!(!rule_revoked(&next, PROJECT_INSTRUCTIONS));
    assert!(!rule_revoked(&next, USER_INSTRUCTIONS));
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compaction_preserves_disabled_instructions_across_main_and_child_branches() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product_with_compaction(&root, None).await;
    let (project, _) = files(&root);
    let id = create_host_with(&mut client, &root, &["glob", "branch"]).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    for i in 0..4 {
        turn_messages(
            &mut client,
            &model,
            &id,
            "main",
            &format!("long {i} {}", "fixture ".repeat(400)),
        )
        .await;
    }
    let at = session.line("main").unwrap().sequence();
    let res = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":at,"prompt":"child"}),
        )
        .await;
    assert_ok(&res);
    let child = res["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();

    let reads = instruction_reads(&project);
    set_project_mode(&mut client, &id, "off").await;
    let compact = client
        .rpc(
            "session.context.compact",
            json!({"sessionId":id,"branchId":"main"}),
        )
        .await;
    assert_eq!(compact["result"]["status"], "completed", "{compact}");
    let rev = turn_messages(&mut client, &model, &id, "main", "compacted").await;
    assert!(rule_revoked(&rev, PROJECT_INSTRUCTIONS));
    let sub = turn_messages(&mut client, &model, &id, child, "child next").await;
    assert!(rule_revoked(&sub, PROJECT_INSTRUCTIONS));
    assert_eq!(instruction_reads(&project), reads);

    std::fs::write(&project, "NEW_AFTER_COMPACT").unwrap();
    let version = client.rpc(GET, json!({"sessionId":id})).await["result"]["version"].clone();
    let reenabled = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,"projectInstructions":"auto"}),
        )
        .await;
    assert_ok(&reenabled);
    for line in [child, "main"] {
        let next = turn_messages(&mut client, &model, &id, line, "after auto").await;
        assert!(next.contains("NEW_AFTER_COMPACT"), "{next}");
        assert_eq!(
            instruction_revokes(
                &chain_events(&session, line, ..).await.unwrap(),
                PROJECT_INSTRUCTIONS
            ),
            1
        );
    }
    let reads_after = instruction_reads(&project);
    assert_eq!(reads_after, reads + 2);
    for line in [child, "main"] {
        let settled = turn_messages(&mut client, &model, &id, line, "settled auto").await;
        assert!(settled.contains("NEW_AFTER_COMPACT"), "{settled}");
    }
    assert_eq!(instruction_reads(&project), reads_after);
    server.shutdown();
    server.join().await.unwrap();
}

async fn r3_mode(client: &mut Client, id: &str, key: &str, mode: &str) -> Value {
    let version = client.rpc(GET, json!({"sessionId":id})).await["result"]["version"].clone();
    let result = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,key:mode}),
        )
        .await;
    assert_ok(&result);
    result["result"].clone()
}

async fn r3_busy(client: &mut Client, model: &Recorder, id: &str, text: &str) {
    model.hold.store(true, Ordering::SeqCst);
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":text}),
            )
            .await,
    );
    settled("busy request", model.entered.notified()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_idle_legacy_refresh_user_then_both() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, user) = files(&root);
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let mut legacy = Client::new_version_without_features(&server, false, 4).await;
    let mut query = negotiated(&server, 3).await;
    let mut new = Client::new_version_offering(&server, false, 4, &[UPDATE_FEATURE]).await;
    let mut remote = Client::new_version_offering(&server, true, 4, &[UPDATE_FEATURE]).await;
    assert!(
        !remote
            .features
            .as_array()
            .unwrap()
            .contains(&json!(UPDATE_FEATURE))
    );
    let denied = remote
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"userInstructions":"off"}),
        )
        .await;
    assert!(denied.get("error").is_some(), "{denied}");
    let empty = legacy
        .rpc(UPDATE, json!({"sessionId":id,"expectedVersion":0}))
        .await;
    eprintln!("legacy empty update={empty}, remote denied={denied}");
    turn_messages(&mut legacy, &model, &id, "main", "first").await;
    for bad in [Value::Null, json!("bad"), json!(1)] {
        let result = legacy.rpc(UPDATE,json!({"sessionId":id,"expectedVersion":0,"tools":[],"userInstructions":"off","projectInstructions":bad})).await;
        assert_eq!(result["error"]["code"], -32602);
    }
    let n = instruction_reads(&user);
    let changed = r3_mode(&mut legacy, &id, "userInstructions", "off").await;
    assert_eq!(
        changed,
        json!({"version":changed["version"],"tools":["glob"],"appendSystemPrompt":"OLD_HOST"})
    );
    assert_eq!(
        legacy.rpc(GET, json!({"sessionId":id})).await["result"],
        changed
    );
    assert_eq!(
        query.rpc(GET, json!({"sessionId":id})).await["result"]["userInstructions"],
        "off"
    );
    assert_eq!(refresh_main(&mut legacy, &id).await["outcome"], "adopted");
    assert_eq!(
        active_instruction_body(&server, &id, USER_INSTRUCTIONS),
        None
    );
    assert!(active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS).is_some());
    let p = instruction_reads(&project);
    let changed = r3_mode(&mut new, &id, "projectInstructions", "off").await;
    assert_eq!(changed["userInstructions"], "off");
    assert_eq!(changed["projectInstructions"], "off");
    assert_eq!(refresh_main(&mut legacy, &id).await["outcome"], "adopted");
    assert_eq!(
        active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS),
        None
    );
    refresh_main(&mut legacy, &id).await;
    let next = turn_messages(&mut legacy, &model, &id, "main", "second").await;
    let events = chain_events(&session, "main", ..).await.unwrap();
    assert_eq!(
        (p, n),
        (instruction_reads(&project), instruction_reads(&user))
    );
    for source in [PROJECT_INSTRUCTIONS, USER_INSTRUCTIONS] {
        assert!(rule_revoked(&next, source));
        assert_eq!(instruction_revokes(&events, source), 1);
    }
    let choices = session.config().instructions;
    eprintln!(
        "alpha.39 query inputs={choices:?}, v4 current={changed}, historical project at {:?}, first revoke at {:?}",
        next.find("PROJECT_RULE_2986"),
        next.find("revoke")
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_two_busy_then_idle_missing() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, user) = files(&root);
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    r3_busy(&mut client, &model, &id, "busy").await;
    for value in ["FIRST_BUSY", "SECOND_BUSY"] {
        std::fs::write(&project, value).unwrap();
        std::fs::write(&user, value).unwrap();
        refresh_main(&mut client, &id).await;
    }
    model.release.notify_one();
    session.idle("main").await.unwrap();
    std::fs::remove_file(&user).unwrap();
    std::fs::write(&project, "IDLE_NEW").unwrap();
    refresh_main(&mut client, &id).await;
    let next = turn_messages(&mut client, &model, &id, "main", "next").await;
    let revoke_marker = format!(
        "<dim-rule source=\\\"{USER_INSTRUCTIONS}\\\" scope=\\\"branch\\\" op=\\\"revoke\\\">"
    );
    assert!(next.contains("IDLE_NEW") && rule_revoked(&next, USER_INSTRUCTIONS));
    assert!(next.rfind("IDLE_NEW") > next.rfind("SECOND_BUSY"), "{next}");
    assert!(
        next.rfind(&revoke_marker) > next.rfind("SECOND_BUSY"),
        "{next}"
    );
    assert_eq!(
        active_instruction_body(&server, &id, USER_INSTRUCTIONS),
        None
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_ready_user_off_after_turn_start() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, user) = files(&root);
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    r3_busy(&mut client, &model, &id, "busy").await;
    std::fs::write(&project, "P_READY").unwrap();
    std::fs::write(&user, "U_READY").unwrap();
    refresh_main(&mut client, &id).await;
    model.release.notify_one();
    session.idle("main").await.unwrap();
    let mut hold = hold_first_preparation(&id, "main");
    let submit = client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":"second"}),
        )
        .await;
    settled("second preparation", hold.arrived()).await;
    r3_mode(&mut client, &id, "userInstructions", "off").await;
    std::fs::write(&project, "PROJECT_RULE_2986").unwrap();
    refresh_main(&mut client, &id).await;
    hold.release();
    assert_ok(&client.response(submit).await);
    session.idle("main").await.unwrap();
    let second = serde_json::to_string(&model.requests.lock().unwrap()[1].messages).unwrap();
    let active = active_instruction_body(&server, &id, USER_INSTRUCTIONS);
    let third = turn_messages(&mut client, &model, &id, "main", "third").await;
    let final_project = active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS);
    server.shutdown();
    server.join().await.unwrap();
    assert!(second.contains("P_READY") && !rule_revoked(&second, USER_INSTRUCTIONS));
    assert!(
        rule_revoked(&third, USER_INSTRUCTIONS)
            && final_project.unwrap().contains("PROJECT_RULE_2986")
    );
    assert!(
        second.contains("U_READY"),
        "user at second={active:?}, second P_READY={}, third revoked={}",
        second.contains("P_READY"),
        rule_revoked(&third, USER_INSTRUCTIONS)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_creation_and_in_place_off_reopen_auto_single_and_mixed() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    create_host(&mut client, &root).await;
    let (project, user) = files(&root);
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":root.join("work"),"userInstructions":"off","tools":["glob"]}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let mut updates = instruction_updates(&server, 4).await;
    let reads = (instruction_reads(&project), instruction_reads(&user));
    let user_on = updates
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"userInstructions":"auto"}),
        )
        .await;
    assert_ok(&user_on);
    assert_eq!(user_on["result"]["userInstructions"], "auto");
    let version = user_on["result"]["version"].as_u64().unwrap();
    let body = turn_messages(&mut client, &model, &id, "main", "user back").await;
    assert!(body.contains("USER_RULE_2986"), "{body}");
    assert_eq!(instruction_reads(&user), reads.1 + 1);
    let disabled = updates
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,"projectInstructions":"off"}),
        )
        .await;
    assert_ok(&disabled);
    let version = disabled["result"]["version"].as_u64().unwrap();
    let reenabled = updates
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,"tools":[],"projectInstructions":"auto"}),
        )
        .await;
    assert_ok(&reenabled);
    assert_eq!(reenabled["result"]["projectInstructions"], "auto");
    assert_eq!(reenabled["result"]["tools"], json!([]));
    let body = turn_messages(&mut client, &model, &id, "main", "both back").await;
    assert!(body.contains("PROJECT_RULE_2986"), "{body}");
    assert!(body.contains("USER_RULE_2986"), "{body}");
    assert_eq!(
        (instruction_reads(&project), instruction_reads(&user)),
        (reads.0 + 1, reads.1 + 1)
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_idle_partial_project_reload_hands_over_shared_user_without_reread() {
    use dim_agent_capabilities::prompt::{Prompt, PromptConfigure};
    use dim_agent_runtime::PromptSourceTarget;
    use dim_agent_types::PromptScope;

    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, user) = files(&root);
    std::fs::remove_file(&project).unwrap();
    std::os::unix::fs::symlink(&user, &project).unwrap();
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    turn_messages(&mut client, &model, &id, "main", "prime").await;
    set_project_mode(&mut client, &id, "off").await;
    let reads = (instruction_reads(&project), instruction_reads(&user));
    let prompt = session.line("main").unwrap().service::<Prompt>().unwrap();
    prompt
        .configure(PromptConfigure {
            reload: vec![PromptSourceTarget {
                source: PROJECT_INSTRUCTIONS.into(),
                scope: PromptScope::Branch {
                    timeline: "main".into(),
                },
            }],
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS),
        None
    );
    assert_eq!(
        active_instruction_body(&server, &id, USER_INSTRUCTIONS),
        None
    );
    assert_eq!(
        (instruction_reads(&project), instruction_reads(&user)),
        reads
    );
    refresh_main(&mut client, &id).await;
    assert!(
        active_instruction_body(&server, &id, USER_INSTRUCTIONS)
            .as_deref()
            .is_some_and(|v| v.contains("USER_RULE_2986"))
    );
    assert_eq!(
        (instruction_reads(&project), instruction_reads(&user)),
        (reads.0, reads.1 + 1)
    );
    std::fs::write(&user, "NOT_LOADED").unwrap();
    let next = turn_messages(&mut client, &model, &id, "main", "after partial").await;
    assert!(rule_revoked(&next, PROJECT_INSTRUCTIONS), "{next}");
    assert!(next.contains("USER_RULE_2986"), "{next}");
    assert!(!next.contains("NOT_LOADED"), "{next}");
    assert_eq!(
        (instruction_reads(&project), instruction_reads(&user)),
        (reads.0, reads.1 + 1)
    );
    server.shutdown();
    server.join().await.unwrap();
}

async fn r3_park_poll(user: &Path) -> InstructionWriter {
    let fifo = InstructionFifo::replace(user);
    let writer = fifo.writer().await;
    std::fs::remove_file(user).unwrap();
    std::fs::write(user, "NEW_USER").unwrap();
    writer
}

async fn r3_late_poll(off: bool) {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product_with_poll(&root, Duration::from_secs(2)).await;
    let (project, user) = files(&root);
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    r3_busy(&mut client, &model, &id, "prime").await;
    std::fs::write(&project, "R3_EARLIER_PROJECT").unwrap();
    let writer = r3_park_poll(&user).await;
    std::fs::write(&project, "R3_LATER_PROJECT").unwrap();
    if off {
        set_project_mode(&mut client, &id, "off").await;
    }
    let outcome = refresh_main(&mut client, &id).await;
    model.release.notify_one();
    session.idle("main").await.unwrap();
    let before_release = instruction_reads(&user);
    writer.finish(b"OLDER_USER").unwrap();
    settled("late periodic batch settled", async {
        while instruction_reads(&user) == before_release {
            tokio::task::yield_now().await;
        }
    })
    .await;
    session.idle("main").await.unwrap();
    let before = active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS);
    let next = turn_messages(&mut client, &model, &id, "main", "after poll").await;
    let after = active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS);
    let current_user = active_instruction_body(&server, &id, USER_INSTRUCTIONS);
    server.shutdown();
    server.join().await.unwrap();
    eprintln!(
        "off={off}, busy refresh={outcome}, project before={before:?}, after={after:?}, user after={current_user:?}, sent old project={:?}, new project={:?}, old user={:?}, new user={:?}",
        next.find("R3_EARLIER_PROJECT"),
        next.find("R3_LATER_PROJECT"),
        next.find("OLDER_USER"),
        next.find("NEW_USER")
    );
    if off {
        assert!(
            rule_revoked(&next, PROJECT_INSTRUCTIONS)
                && after.is_none()
                && !next.contains("R3_EARLIER_PROJECT")
                && !next.contains("R3_LATER_PROJECT")
        );
    } else {
        assert!(after.unwrap().contains("R3_LATER_PROJECT"));
        assert!(!next.contains("R3_EARLIER_PROJECT"));
    }
    assert!(current_user.unwrap().contains("NEW_USER"));
    assert!(!next.contains("OLDER_USER"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_poll_off_before_idle_settlement() {
    r3_late_poll(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_poll_older_than_busy_refresh() {
    r3_late_poll(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_compact_after_revoke_then_restart_and_fork() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product_with_compaction(&root, None).await;
    let (project, user) = files(&root);
    let id = create_host_with(&mut client, &root, &["glob", "branch"]).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    turn_messages(&mut client, &model, &id, "main", "first").await;
    let at = session.line("main").unwrap().sequence();
    let created = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":at,"prompt":"child"}),
        )
        .await;
    assert_ok(&created);
    let child = created["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    let changed = r3_mode(&mut client, &id, "userInstructions", "off").await;
    let cut = changed["version"].as_u64().unwrap();
    let n = instruction_reads(&user);
    std::fs::write(&user, "NEVER_ACTIVE_AFTER_OFF").unwrap();
    for branch in [child, "main"] {
        let first = turn_messages(&mut client, &model, &id, branch, "revoked").await;
        assert!(rule_revoked(&first, USER_INSTRUCTIONS));
        for index in 0..4 {
            turn_messages(
                &mut client,
                &model,
                &id,
                branch,
                &format!("chunk {index} {}", "test ".repeat(600)),
            )
            .await;
        }
        let compact = client
            .rpc(
                "session.context.compact",
                json!({"sessionId":id,"branchId":branch}),
            )
            .await;
        assert_eq!(compact["result"]["status"], "completed", "{compact}");
        let next = turn_messages(&mut client, &model, &id, branch, "after compact").await;
        assert!(
            !next.contains("NEVER_ACTIVE_AFTER_OFF") && !next.contains("USER_RULE_2986"),
            "branch={branch}"
        );
        assert!(next.contains("PROJECT_RULE_2986"));
        assert_eq!(
            next.matches("dim/settings/execution").count(),
            1,
            "compaction keeps the current execution state: {next}"
        );
        assert_eq!(
            instruction_revokes(
                &chain_events(&session, branch, ..).await.unwrap(),
                USER_INSTRUCTIONS
            ),
            1
        );
    }
    let end = session.line("main").unwrap().sequence();
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    let (server, mut client, model) = product_with_compaction(&root, None).await;
    let mut new = Client::new_version_offering(&server, false, 4, &[UPDATE_FEATURE]).await;
    assert_eq!(
        new.rpc(GET, json!({"sessionId":id})).await["result"]["userInstructions"],
        "off"
    );
    for at in [cut, end] {
        let fork = client
            .rpc("session.fork", json!({"sessionId":id,"at":at}))
            .await;
        assert_ok(&fork);
        let fid = fork["result"]["sessionId"].as_str().unwrap();
        let body = turn_messages(&mut client, &model, fid, "main", "restored").await;
        assert!(body.contains("PROJECT_RULE_2986") && !body.contains("NEVER_ACTIVE_AFTER_OFF"));
        assert_eq!(
            new.rpc(GET, json!({"sessionId":fid})).await["result"]["userInstructions"],
            "off"
        );
        if at == cut {
            assert!(rule_revoked(&body, USER_INSTRUCTIONS));
        }
    }
    let p = instruction_reads(&project);
    let next = turn_messages(&mut client, &model, &id, "main", "original").await;
    assert!(!next.contains("NEVER_ACTIVE_AFTER_OFF"));
    assert_eq!(
        (instruction_reads(&user), instruction_reads(&project)),
        (n, p)
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_cancel_before_settlement_then_retry_and_tool() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (_, user) = files(&root);
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    r3_busy(&mut client, &model, &id, "prime").await;
    std::fs::write(&user, "READY_AFTER_STOP").unwrap();
    refresh_main(&mut client, &id).await;
    model.release.notify_one();
    session.idle("main").await.unwrap();
    set_project_mode(&mut client, &id, "off").await;
    let mut held = hold_first_preparation(&id, "main");
    let submit = client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":"cancelled"}),
        )
        .await;
    settled("held before adoption", held.arrived()).await;
    let stop = client
        .send("session.stop", json!({"sessionId":id,"branchId":"main"}))
        .await;
    let root_line = session.line("main").unwrap();
    settled("stop arrived", async {
        loop {
            if chain_events(&session, "main", ..)
                .await
                .unwrap()
                .iter()
                .any(|e| matches!(e.kind, EventKind::StopInterrupt(_)))
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    held.release();
    assert_ok(&client.response(submit).await);
    assert_ok(&client.response(stop).await);
    session.idle("main").await.unwrap();
    let seq = root_line.sequence();
    let before = model.requests.lock().unwrap().len();
    model.retry.store(true, Ordering::SeqCst);
    r3_busy(&mut client, &model, &id, "tool:glob {\"pattern\":\"*\"}").await;
    std::fs::write(&user, "DURING_TOOL").unwrap();
    refresh_main(&mut client, &id).await;
    model.release.notify_one();
    session.idle("main").await.unwrap();
    let seen: Vec<_> = model
        .requests
        .lock()
        .unwrap()
        .iter()
        .skip(before)
        .map(|r| {
            let body = serde_json::to_string(&r.messages).unwrap();
            (
                body.contains("READY_AFTER_STOP"),
                body.contains("DURING_TOOL"),
                rule_revoked(&body, PROJECT_INSTRUCTIONS),
            )
        })
        .collect();
    let events = chain_events(&session, "main", ..).await.unwrap();
    let adopts = events
        .iter()
        .filter(|e| e.sequence > seq && e.kind.key() == "host-config/adopted")
        .count();
    let next = turn_messages(&mut client, &model, &id, "main", "after").await;
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(
        seen,
        vec![(true, false, true), (true, false, true), (true, true, true)]
    );
    assert_eq!(adopts, 1);
    assert!(next.contains("DURING_TOOL"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_unchanged_newer_refresh_before_delayed_patrol() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product_with_poll(&root, Duration::from_secs(2)).await;
    let (project, user) = files(&root);
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    r3_busy(&mut client, &model, &id, "first").await;
    std::fs::write(&project, "OBSOLETE_PROJECT").unwrap();
    let writer = r3_park_poll(&user).await;
    std::fs::write(&project, "PROJECT_RULE_2986").unwrap();
    std::fs::write(&user, "USER_RULE_2986").unwrap();
    let refresh = refresh_main(&mut client, &id).await;
    model.release.notify_one();
    session.idle("main").await.unwrap();
    let second = turn_messages(&mut client, &model, &id, "main", "second").await;
    writer.finish(b"OBSOLETE_USER").unwrap();
    let n = instruction_reads(&project);
    settled("periodic result or next poll", async {
        while !active_instruction_body(&server, &id, USER_INSTRUCTIONS)
            .is_some_and(|v| v.contains("OBSOLETE_USER"))
            && instruction_reads(&project) == n
        {
            tokio::task::yield_now().await;
        }
    })
    .await;
    session.idle("main").await.unwrap();
    let third = turn_messages(&mut client, &model, &id, "main", "third").await;
    let active = (
        active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS),
        active_instruction_body(&server, &id, USER_INSTRUCTIONS),
    );
    server.shutdown();
    server.join().await.unwrap();
    assert!(!second.contains("OBSOLETE_"));
    assert!(
        !third.contains("OBSOLETE_"),
        "refresh={refresh}, active at third={active:?}, obsolete project and user in third request at {:?} {:?}",
        third.rfind("OBSOLETE_PROJECT"),
        third.rfind("OBSOLETE_USER")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_child_after_root_close() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    files(&root);
    let id = create_host_with(&mut client, &root, &["glob", "branch"]).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    turn_messages(&mut client, &model, &id, "main", "first").await;
    let root_line = session.line("main").unwrap();
    let branch = client.rpc("session.branch_create",json!({"sessionId":id,"parentBranchId":"main","at":root_line.sequence(),"prompt":"child"})).await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    let automatic =
        serde_json::to_string(&model.requests.lock().unwrap().last().unwrap().messages).unwrap();
    assert!(automatic.contains("PROJECT_RULE_2986") && automatic.contains("USER_RULE_2986"));
    set_project_mode(&mut client, &id, "off").await;
    root_line.close().await.unwrap();
    let after = turn_messages(&mut client, &model, &id, child, "after close").await;
    let refresh = client
        .rpc(
            "session.prompt.refresh",
            json!({"sessionId":id,"branchId":child}),
        )
        .await;
    let state = session
        .line(child)
        .unwrap()
        .get::<PromptSnapshot>()
        .unwrap();
    let sources: Vec<_> = state
        .entries
        .values()
        .filter(|entry| entry.source.starts_with("dim/instructions"))
        .map(|entry| entry.source.clone())
        .collect();
    server.shutdown();
    server.join().await.unwrap();
    assert!(rule_revoked(&after, PROJECT_INSTRUCTIONS));
    assert!(
        !rule_revoked(&after, USER_INSTRUCTIONS),
        "child user revoked, current={sources:?}, refresh={refresh}"
    );
    assert_ok(&refresh);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_unload_between_busy_refresh_and_turn() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, user) = files(&root);
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    r3_busy(&mut client, &model, &id, "prime").await;
    std::fs::write(&user, "USER_BEFORE_UNLOAD").unwrap();
    refresh_main(&mut client, &id).await;
    set_project_mode(&mut client, &id, "off").await;
    model.release.notify_one();
    session.idle("main").await.unwrap();
    let reads = instruction_reads(&project);
    assert_ok(&client.rpc("session.detach", json!({"sessionId":id})).await);
    settled("unload before next turn", async {
        while !session.unload_if_idle().await.unwrap() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let after = turn_messages(&mut client, &model, &id, "main", "after unloading").await;
    let user_active = active_instruction_body(&server, &id, USER_INSTRUCTIONS);
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(reads, instruction_reads(&project));
    assert!(rule_revoked(&after, PROJECT_INSTRUCTIONS));
    assert!(
        after.contains("USER_BEFORE_UNLOAD"),
        "user after reload={user_active:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_old_host_events_and_switch_back_to_creation() {
    use dim_agent_runtime::InstructionMode;
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, _) = product(&root, None).await;
    create_host(&mut client, &root).await;
    let (project, _) = files(&root);
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":root.join("work"),"projectInstructions":"off","tools":[]}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    let updated = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"appendSystemPrompt":"OLD_SHAPE"}),
        )
        .await;
    assert_ok(&updated);
    let session = server.agent().unwrap().get_session(id).unwrap();
    let events = chain_events(&session, "main", ..).await.unwrap();
    let recorded = events
        .iter()
        .find_map(|e| match &e.kind {
            EventKind::Extension(ext) if ext.key() == "host-config/updated" => Some(ext.data()),
            _ => None,
        })
        .unwrap();
    assert!(
        recorded.get("project_revision").is_none()
            && recorded["settings"].get("projectInstructions").is_none()
    );
    let n = instruction_reads(&project);
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = Client::new_version_offering(&server, false, 4, &[UPDATE_FEATURE]).await;
    let before = client.rpc(GET, json!({"sessionId":id})).await;
    assert_eq!(before["result"]["projectInstructions"], "off");
    assert!(
        !turn_messages(&mut client, &model, id, "main", "off restored")
            .await
            .contains("PROJECT_RULE_2986")
    );
    assert_eq!(n, instruction_reads(&project));
    let version = before["result"]["version"].clone();
    let reenabled = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,"projectInstructions":"auto"}),
        )
        .await;
    assert_ok(&reenabled);
    assert_eq!(reenabled["result"]["projectInstructions"], "auto");
    let restored = turn_messages(&mut client, &model, id, "main", "auto restored").await;
    assert!(restored.contains("PROJECT_RULE_2986"), "{restored}");
    assert_eq!(n + 1, instruction_reads(&project));
    let version = reenabled["result"]["version"].clone();
    let disabled = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,"projectInstructions":"off"}),
        )
        .await;
    assert_ok(&disabled);
    assert_eq!(disabled["result"]["projectInstructions"], "off");
    let version = disabled["result"]["version"].clone();
    let same = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,"projectInstructions":"off"}),
        )
        .await;
    assert_ok(&same);
    assert_eq!(same["result"]["version"], version);
    assert_eq!(n + 1, instruction_reads(&project));
    let session = server.agent().unwrap().get_session(id).unwrap();
    assert_eq!(
        session.config().instructions.project_instructions,
        InstructionMode::Off
    );
    assert_eq!(
        client.rpc(GET, json!({"sessionId":id})).await["result"]["projectInstructions"],
        "off"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_child_open_after_project_load_before_user_finishes() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, user) = files(&root);
    let id = create_host_with(&mut client, &root, &["branch", "glob"]).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    turn_messages(&mut client, &model, &id, "main", "first").await;
    let root_line = session.line("main").unwrap();
    let before = model.requests.lock().unwrap().len();
    let n = instruction_reads(&project);
    std::fs::write(&project, "LATE_OPEN_PROJECT").unwrap();
    let fifo = InstructionFifo::replace(&user);
    let pending = client.send("session.branch_create",json!({"sessionId":id,"parentBranchId":"main","at":root_line.sequence(),"prompt":"child"})).await;
    let writer = fifo.writer().await;
    assert_eq!(instruction_reads(&project), n + 1);
    set_project_mode(&mut client, &id, "off").await;
    std::fs::remove_file(&user).unwrap();
    std::fs::write(&user, "CHILD_USER").unwrap();
    writer.finish(b"CHILD_USER").unwrap();
    let branch = client.response(pending).await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    let auto = serde_json::to_string(&model.requests.lock().unwrap()[before].messages).unwrap();
    assert!(
        !auto.contains("LATE_OPEN_PROJECT")
            && auto.contains("CHILD_USER")
            && rule_revoked(&auto, PROJECT_INSTRUCTIONS)
    );
    assert_eq!(instruction_reads(&project), n + 1);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r3_child_refresh_no_switches_after_root_close() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (_, user) = files(&root);
    let id = create_host_with(&mut client, &root, &["glob", "branch"]).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    turn_messages(&mut client, &model, &id, "main", "first").await;
    let root_line = session.line("main").unwrap();
    let branch = client.rpc("session.branch_create",json!({"sessionId":id,"parentBranchId":"main","at":root_line.sequence(),"prompt":"child"})).await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    root_line.close().await.unwrap();
    std::fs::write(&user, "CHILD_STILL_LIVE").unwrap();
    let refresh = client
        .rpc(
            "session.prompt.refresh",
            json!({"sessionId":id,"branchId":child}),
        )
        .await;
    let next = turn_messages(&mut client, &model, &id, child, "after close").await;
    server.shutdown();
    server.join().await.unwrap();
    assert!(next.contains("CHILD_STILL_LIVE"), "refresh={refresh}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_disable_and_reenable_keeps_turn_and_reads_next() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, _) = files(&root);
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    turn_messages(&mut client, &model, &id, "main", "prime").await;

    let before = model.requests.lock().unwrap().len();
    r3_busy(&mut client, &model, &id, "tool:glob {\"pattern\":\"*\"}").await;
    std::fs::write(&project, "BEFORE_TOGGLE").unwrap();
    refresh_main(&mut client, &id).await;
    set_project_mode(&mut client, &id, "off").await;
    let version = client.rpc(GET, json!({"sessionId":id})).await["result"]["version"].clone();
    let reenabled = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,"projectInstructions":"auto"}),
        )
        .await;
    assert_ok(&reenabled);
    let reads = instruction_reads(&project);
    std::fs::write(&project, "AFTER_TOGGLE").unwrap();
    refresh_main(&mut client, &id).await;
    model.release.notify_one();
    session.idle("main").await.unwrap();

    let continuation = {
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), before + 2);
        serde_json::to_string(&requests[before + 1].messages).unwrap()
    };
    assert!(continuation.contains("BEFORE_TOGGLE"), "{continuation}");
    assert!(!continuation.contains("AFTER_TOGGLE"), "{continuation}");
    assert_eq!(instruction_reads(&project), reads);

    let next = turn_messages(&mut client, &model, &id, "main", "next").await;
    assert!(next.contains("AFTER_TOGGLE"), "{next}");
    assert_eq!(instruction_reads(&project), reads + 1);
    let settled = turn_messages(&mut client, &model, &id, "main", "settled").await;
    assert!(settled.contains("AFTER_TOGGLE"), "{settled}");
    assert_eq!(instruction_reads(&project), reads + 1);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_shared_path_project_off_and_refresh_avoids_duplicate_user() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, user) = files(&root);
    std::fs::remove_file(&project).unwrap();
    std::os::unix::fs::symlink(&user, &project).unwrap();
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    turn_messages(&mut client, &model, &id, "main", "prime").await;

    let before = model.requests.lock().unwrap().len();
    r3_busy(&mut client, &model, &id, "tool:glob {\"pattern\":\"*\"}").await;
    set_project_mode(&mut client, &id, "off").await;
    refresh_main(&mut client, &id).await;
    let during_user = active_instruction_body(&server, &id, USER_INSTRUCTIONS);
    model.release.notify_one();
    session.idle("main").await.unwrap();

    let continuation = {
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), before + 2);
        serde_json::to_string(&requests[before + 1].messages).unwrap()
    };
    assert_eq!(during_user, None);
    assert!(!rule_revoked(&continuation, PROJECT_INSTRUCTIONS));
    assert!(!continuation.contains(USER_INSTRUCTIONS), "{continuation}");

    let reads = (instruction_reads(&project), instruction_reads(&user));
    let next = turn_messages(&mut client, &model, &id, "main", "next").await;
    let after_project = active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS);
    let after_user = active_instruction_body(&server, &id, USER_INSTRUCTIONS);
    assert_eq!(
        (instruction_reads(&project), instruction_reads(&user)),
        reads
    );
    assert!(rule_revoked(&next, PROJECT_INSTRUCTIONS), "{next}");
    assert_eq!(after_project, None);
    assert_eq!(after_user, None);

    refresh_main(&mut client, &id).await;
    let reloaded_user = active_instruction_body(&server, &id, USER_INSTRUCTIONS);
    let reloaded = turn_messages(&mut client, &model, &id, "main", "after refresh").await;
    let final_reads = (instruction_reads(&project), instruction_reads(&user));
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(final_reads, (reads.0, reads.1 + 1));
    assert!(reloaded_user.is_some_and(|v| v.contains("USER_RULE_2986")));
    assert!(reloaded.contains(USER_INSTRUCTIONS), "{reloaded}");
    assert!(reloaded.contains("USER_RULE_2986"), "{reloaded}");
}

async fn r4_shared_preparation(refresh: bool) {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, user) = files(&root);
    std::fs::remove_file(&project).unwrap();
    std::os::unix::fs::symlink(&user, &project).unwrap();
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    turn_messages(&mut client, &model, &id, "main", "prime").await;
    set_project_mode(&mut client, &id, "off").await;
    let reads = (instruction_reads(&project), instruction_reads(&user));
    let mut held = hold_first_preparation(&id, "main");
    let before = model.requests.lock().unwrap().len();
    model.retry.store(true, Ordering::SeqCst);
    let submit = client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":"tool:glob {\"pattern\":\"*\"}"}),
        )
        .await;
    settled("turn pinned before first request", held.arrived()).await;
    if refresh {
        refresh_main(&mut client, &id).await;
    }
    held.release();
    assert_ok(&client.response(submit).await);
    session.idle("main").await.unwrap();
    let seen: Vec<_> = model.requests.lock().unwrap()[before..]
        .iter()
        .map(|r| {
            let body = serde_json::to_string(&r.messages).unwrap();
            let active = |source| {
                let set = body.rfind(&format!(
                    "source=\\\"{source}\\\" scope=\\\"branch\\\" op=\\\"set\\\""
                ));
                let revoke = body.rfind(&format!(
                    "source=\\\"{source}\\\" scope=\\\"branch\\\" op=\\\"revoke\\\""
                ));
                set > revoke
            };
            (active(PROJECT_INSTRUCTIONS), active(USER_INSTRUCTIONS))
        })
        .collect();
    let snapshot = (
        active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS).is_some(),
        active_instruction_body(&server, &id, USER_INSTRUCTIONS).is_some(),
    );
    let after_reads = (instruction_reads(&project), instruction_reads(&user));
    if refresh {
        assert_eq!(after_reads, (reads.0, reads.1 + 1));
        assert_eq!(snapshot, (false, true));
        assert_eq!(seen, vec![(false, false), (false, false), (false, true)]);
    } else {
        assert_eq!(after_reads, reads);
        assert_eq!(snapshot, (false, false));
        assert_eq!(seen, vec![(false, false); 3]);
        refresh_main(&mut client, &id).await;
        let reloaded = (
            active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS).is_some(),
            active_instruction_body(&server, &id, USER_INSTRUCTIONS).is_some(),
        );
        assert_eq!(reloaded, (false, true));
        assert_eq!(
            (instruction_reads(&project), instruction_reads(&user)),
            (reads.0, reads.1 + 1)
        );
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r4_shared_controls() {
    r4_shared_preparation(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r4_shared_disable_during_preparation_refresh() {
    r4_shared_preparation(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r4_task_scope_refresh_after_disable_keeps_branch_handover_intact() {
    use dim_agent_capabilities::prompt::{Prompt, PromptConfigure};
    use dim_agent_runtime::PromptSourceTarget;
    use dim_agent_types::{ContextScopeData, ContextScopeStatus, PromptScope};

    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, user) = files(&root);
    std::fs::remove_file(&project).unwrap();
    std::os::unix::fs::symlink(&user, &project).unwrap();
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    turn_messages(&mut client, &model, &id, "main", "prime").await;
    set_project_mode(&mut client, &id, "off").await;
    let version = client.rpc(GET, json!({"sessionId":id})).await["result"]["version"].clone();
    let rejected = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,"projectInstructions":"auto"}),
        )
        .await;
    assert_ok(&rejected);
    let line = session.line("main").unwrap();
    let prompt = line.service::<Prompt>().unwrap();
    let scope = PromptScope::Task {
        timeline: "main".into(),
        id: "r4".into(),
    };
    let transition = |status| {
        line.timeline()
            .append(
                EventKind::ContextScope(ContextScopeData {
                    scope: scope.clone(),
                    status,
                })
                .into(),
            )
            .unwrap()
            .sequence
    };
    line.reached(transition(ContextScopeStatus::Started))
        .await
        .unwrap();
    let reads = (instruction_reads(&project), instruction_reads(&user));
    prompt
        .configure(PromptConfigure {
            reload: vec![PromptSourceTarget {
                source: PROJECT_INSTRUCTIONS.into(),
                scope: scope.clone(),
            }],
            ..Default::default()
        })
        .await
        .unwrap();
    line.reached(transition(ContextScopeStatus::Ended))
        .await
        .unwrap();
    let next = turn_messages(&mut client, &model, &id, "main", "after task").await;
    let after_project = active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS);
    let after_user = active_instruction_body(&server, &id, USER_INSTRUCTIONS);
    let after_reads = (instruction_reads(&project), instruction_reads(&user));
    assert_eq!(after_reads, (reads.0 + 2, reads.1));
    assert!(
        after_project
            .as_deref()
            .is_some_and(|v| v.contains("USER_RULE_2986")),
        "{after_project:?}"
    );
    assert_eq!(after_user, None);
    assert!(!rule_revoked(&next, PROJECT_INSTRUCTIONS), "{next}");
    assert!(next.contains(PROJECT_INSTRUCTIONS) && next.contains("USER_RULE_2986"));

    refresh_main(&mut client, &id).await;
    let reloaded_user = active_instruction_body(&server, &id, USER_INSTRUCTIONS);
    let reloaded = turn_messages(&mut client, &model, &id, "main", "after refresh").await;
    let final_reads = (instruction_reads(&project), instruction_reads(&user));
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(final_reads, (reads.0 + 3, reads.1));
    assert_eq!(reloaded_user, None);
    assert!(reloaded.contains(PROJECT_INSTRUCTIONS) && reloaded.contains("USER_RULE_2986"));
    assert!(!reloaded.contains(USER_INSTRUCTIONS), "{reloaded}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r4_fork_during_idle_revoke() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, _) = files(&root);
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    turn_messages(&mut client, &model, &id, "main", "prime").await;
    set_project_mode(&mut client, &id, "off").await;
    let reads = instruction_reads(&project);
    let start = session.line("main").unwrap().sequence();
    refresh_main(&mut client, &id).await;
    session.idle("main").await.unwrap();
    let line = session.line("main").unwrap();
    let events = chain_events(&session, "main", ..).await.unwrap();
    let mut results = Vec::new();
    let mut rejected_batch_cuts = 0usize;
    let mut rejected_prompt_changed = false;
    for event in events.iter().filter(|e| e.sequence >= start) {
        let at = event.sequence;
        let kind = event.kind.key();
        let inside_batch = line.timeline().batch_end_at(at).await.unwrap() > at;
        let fork = client
            .rpc("session.fork", json!({"sessionId":id,"at":at}))
            .await;
        if inside_batch {
            assert_eq!(fork["error"]["code"], -32000, "cut={at}: {fork}");
            assert_eq!(
                fork["error"]["data"]["appError"], "session_invalid_input",
                "cut={at}: {fork}"
            );
            assert!(
                fork["error"]["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("inside an atomic batch")),
                "cut={at}: {fork}"
            );
            rejected_batch_cuts += 1;
            rejected_prompt_changed |= kind == "prompt/changed";
            continue;
        }
        assert_ok(&fork);
        let fid = fork["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("cut={at} ({kind}): {fork}"));
        let body = turn_messages(&mut client, &model, fid, "main", "first after fork").await;
        let revoked = rule_revoked(&body, PROJECT_INSTRUCTIONS);
        let old = body.contains("PROJECT_RULE_2986");
        let active = active_instruction_body(&server, fid, PROJECT_INSTRUCTIONS);
        let forked_events = chain_events(
            &server.agent().unwrap().get_session(fid).unwrap(),
            "main",
            ..,
        )
        .await
        .unwrap();
        results.push((
            kind.to_string(),
            at,
            old,
            revoked,
            active.is_some(),
            instruction_revokes(&forked_events, PROJECT_INSTRUCTIONS),
        ));
    }
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(instruction_reads(&project), reads);
    assert!(rejected_batch_cuts >= 1 && rejected_prompt_changed);
    assert!(results.len() >= 4, "{results:?}");
    assert!(
        results
            .iter()
            .all(|(_, _, old, revoked, active, revokes)| !active
                && (!old || *revoked)
                && *revokes == 1),
        "{results:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r4_idle_refresh_before_first_turn() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, _) = files(&root);
    let id = create_host(&mut client, &root).await;
    let reads = instruction_reads(&project);
    set_project_mode(&mut client, &id, "off").await;
    refresh_main(&mut client, &id).await;
    let first = turn_messages(&mut client, &model, &id, "main", "first after disable").await;
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(instruction_reads(&project), reads);
    assert!(rule_revoked(&first, PROJECT_INSTRUCTIONS) || !first.contains("PROJECT_RULE_2986"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r4_busy_refresh_switch_then_cancel_and_restart() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, user) = files(&root);
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    r3_busy(&mut client, &model, &id, "prime").await;
    std::fs::write(&project, "R4_UNCONSUMED_PROJECT").unwrap();
    std::fs::write(&user, "R4_UNCONSUMED_USER").unwrap();
    refresh_main(&mut client, &id).await;
    set_project_mode(&mut client, &id, "off").await;
    let reads = instruction_reads(&project);
    assert_ok(
        &client
            .rpc("session.stop", json!({"sessionId":id,"branchId":"main"}))
            .await,
    );
    session.idle("main").await.unwrap();
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let first = turn_messages(&mut client, &model, &id, "main", "next after restart").await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let revokes = instruction_revokes(
        &chain_events(&session, "main", ..).await.unwrap(),
        PROJECT_INSTRUCTIONS,
    );
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(instruction_reads(&project), reads);
    assert!(first.contains("R4_UNCONSUMED_USER") && rule_revoked(&first, PROJECT_INSTRUCTIONS));
    assert!(first.rfind("revoke") > first.rfind("R4_UNCONSUMED_PROJECT"));
    assert_eq!(revokes, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r4_env_switch_after_disable_reads_zero_project_and_keeps_shared_user() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, user) = files(&root);
    std::fs::remove_file(&project).unwrap();
    std::os::unix::fs::symlink(&user, &project).unwrap();
    let other = root.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let new_project = other.join("AGENTS.md");
    std::fs::write(&new_project, "R4_NEW_WORKSPACE").unwrap();
    let id = create_host(&mut client, &root).await;
    turn_messages(&mut client, &model, &id, "main", "prime").await;
    set_project_mode(&mut client, &id, "off").await;
    let version = client.rpc(GET, json!({"sessionId":id})).await["result"]["version"].clone();
    let reenabled = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,"projectInstructions":"auto"}),
        )
        .await;
    assert_ok(&reenabled);
    let mut env_client = Client::new_version(&server, false, 4).await;
    let project_reads = instruction_reads(&project);
    let new_reads = instruction_reads(&new_project);
    let switch = env_client
        .rpc(
            "session.env.attach",
            json!({"sessionId":id,"target":"local","cwd":other,"makeDefault":true}),
        )
        .await;
    assert_ok(&switch);
    let next = turn_messages(&mut client, &model, &id, "main", "after switch").await;
    let again = turn_messages(&mut client, &model, &id, "main", "another").await;
    let settled = turn_messages(&mut client, &model, &id, "main", "new directory settled").await;
    let active_project = active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS);
    let active_user = active_instruction_body(&server, &id, USER_INSTRUCTIONS);
    let after_project_reads = instruction_reads(&project);
    let after_new_reads = instruction_reads(&new_project);
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(after_project_reads, project_reads);
    assert!(after_new_reads > new_reads);
    assert!(settled.contains("R4_NEW_WORKSPACE"), "{settled}");
    assert_eq!(instruction_reads(&new_project), after_new_reads);
    assert!(
        active_project
            .as_deref()
            .is_some_and(|v| v.contains("R4_NEW_WORKSPACE")),
        "{active_project:?}"
    );
    assert!(
        active_user
            .as_deref()
            .is_some_and(|v| v.contains("USER_RULE_2986")),
        "{active_user:?}"
    );
    assert!(next.contains("R4_NEW_WORKSPACE") && again.contains("R4_NEW_WORKSPACE"));
    assert!(next.contains("USER_RULE_2986") && again.contains("USER_RULE_2986"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r5_separate_preparation_control() {
    r5_prepare(false, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r5_separate_preparation_project_off() {
    r5_prepare(true, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r5_shared_move_during_preparation() {
    r5_prepare(true, true).await;
}

async fn r5_prepare(disable: bool, switch: bool) {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, user) = files(&root);
    if switch {
        std::fs::remove_file(&project).unwrap();
        std::os::unix::fs::symlink(&user, &project).unwrap();
    }
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    turn_messages(&mut client, &model, &id, "main", "prime").await;
    if disable {
        set_project_mode(&mut client, &id, "off").await;
    }
    let mut env_client = Client::new_version(&server, false, 4).await;
    let mut held = hold_first_preparation(&id, "main");
    let before = model.requests.lock().unwrap().len();
    model.retry.store(true, Ordering::SeqCst);
    let submit = client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":"tool:glob {\"pattern\":\"*\"}"}),
        )
        .await;
    settled("first preparation", held.arrived()).await;
    let reads = (instruction_reads(&project), instruction_reads(&user));
    std::fs::write(&user, "R5_USER_CHANGED").unwrap();
    if switch {
        let other = root.join("other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("AGENTS.md"), "R5_OTHER_PROJECT").unwrap();
        let response = env_client
            .rpc(
                "session.env.attach",
                json!({
                    "sessionId":id,"target":"local","cwd":other,"makeDefault":true
                }),
            )
            .await;
        assert_ok(&response);
    } else {
        refresh_main(&mut client, &id).await;
    }
    held.release();
    assert_ok(&client.response(submit).await);
    session.idle("main").await.unwrap();
    let seen: Vec<_> = model.requests.lock().unwrap()[before..]
        .iter()
        .map(|req| {
            let body = serde_json::to_string(&req.messages).unwrap();
            (
                body.contains("R5_USER_CHANGED"),
                rule_revoked(&body, PROJECT_INSTRUCTIONS),
                body.contains(USER_INSTRUCTIONS),
                body.contains("R5_OTHER_PROJECT"),
            )
        })
        .collect();
    let next = turn_messages(&mut client, &model, &id, "main", "after").await;
    let current = active_instruction_body(&server, &id, USER_INSTRUCTIONS);
    let extra = (
        instruction_reads(&project) - reads.0,
        instruction_reads(&user) - reads.1,
    );
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(seen.len(), 3);
    assert!(!seen[0].0 && !seen[1].0);
    assert!(seen[2].0 && next.contains("R5_USER_CHANGED"));
    assert_eq!(seen[0].1, disable);
    assert!(seen.iter().all(|r| !r.3));
    assert!(current.is_some_and(|v| v.contains("R5_USER_CHANGED")));
    assert_eq!(extra.1, 1);
    if disable {
        assert_eq!(extra.0, 0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r5_late_link_must_not_reclassify_project_text() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, user) = files(&root);
    std::fs::remove_file(&user).unwrap();
    let id = create_host(&mut client, &root).await;
    turn_messages(&mut client, &model, &id, "main", "prime").await;
    assert!(active_instruction_body(&server, &id, USER_INSTRUCTIONS).is_none());
    std::fs::write(&user, "R5_ONLY_USER_TEXT").unwrap();
    std::fs::remove_file(&project).unwrap();
    std::os::unix::fs::symlink(&user, &project).unwrap();
    set_project_mode(&mut client, &id, "off").await;
    let reads = (instruction_reads(&project), instruction_reads(&user));
    let next = turn_messages(&mut client, &model, &id, "main", "after").await;
    let current = active_instruction_body(&server, &id, USER_INSTRUCTIONS);
    let extra = (
        instruction_reads(&project) - reads.0,
        instruction_reads(&user) - reads.1,
    );
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(extra, (0, 0));
    assert!(rule_revoked(&next, PROJECT_INSTRUCTIONS));
    assert!(!current.is_some_and(|s| s.contains("PROJECT_RULE_2986")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r6_empty_separate_user_refresh_survives_project_disable() {
    for disable in [false, true] {
        let home = private_temp_dir("di-");
        let root = home.path().canonicalize().unwrap();
        let (server, mut client, model) = product(&root, None).await;
        let (project, user) = files(&root);
        let id = create_host(&mut client, &root).await;
        let first = turn_messages(&mut client, &model, &id, "main", "prime").await;
        assert!(first.contains("USER_RULE_2986") && first.contains("PROJECT_RULE_2986"));
        let reads = instruction_reads(&user);
        let fifo = InstructionFifo::replace(&user);
        let refresh = client
            .send(
                "session.prompt.refresh",
                json!({"sessionId":id,"branchId":"main"}),
            )
            .await;
        let writer = fifo.writer().await;
        std::fs::remove_file(&user).unwrap();
        std::fs::write(&user, " \n").unwrap();
        if disable {
            set_project_mode(&mut client, &id, "off").await;
        }
        writer.finish(b" \n").unwrap();
        let reply = client.response(refresh).await;
        assert_ok(&reply);
        let after_refresh = active_instruction_body(&server, &id, USER_INSTRUCTIONS);
        let next = turn_messages(&mut client, &model, &id, "main", "after refresh").await;
        let after_turn = active_instruction_body(&server, &id, USER_INSTRUCTIONS);
        let project_active = active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS);
        server.shutdown();
        server.join().await.unwrap();
        assert_ne!(project, user);
        assert_eq!(instruction_reads(&user), reads + 1);
        assert_eq!(project_active.is_none(), disable);
        assert_eq!(rule_revoked(&next, PROJECT_INSTRUCTIONS), disable);
        assert_eq!(
            (
                after_refresh,
                after_turn,
                rule_revoked(&next, USER_INSTRUCTIONS)
            ),
            (None, None, true),
            "disable={disable}, refresh={reply}, request={next}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r6_project_off_between_refresh_checks_keeps_independent_user() {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, user) = files(&root);
    let id = create_host(&mut client, &root).await;
    turn_messages(&mut client, &model, &id, "main", "prime").await;
    std::fs::write(&project, "R6_REFRESH_PROJECT").unwrap();
    std::fs::write(&user, "R6_REFRESH_USER").unwrap();
    let mut hold = hold_read_after_check(&id, "r6-refresh");
    let refresh = client
        .send(
            "session.prompt.refresh",
            json!({"sessionId":id,"branchId":"main"}),
        )
        .await;
    settled("refresh collected both reads", hold.arrived()).await;
    settled(
        "disable project before commit",
        set_project_mode(&mut client, &id, "off"),
    )
    .await;
    hold.release();
    let reply = client.response(refresh).await;
    let active = active_instruction_body(&server, &id, USER_INSTRUCTIONS);
    let next = turn_messages(&mut client, &model, &id, "main", "after refresh").await;
    server.shutdown();
    server.join().await.unwrap();
    assert_ok(&reply);
    assert!(!next.contains("R6_REFRESH_PROJECT"), "{next}");
    assert!(rule_revoked(&next, PROJECT_INSTRUCTIONS), "{next}");
    assert!(
        active.is_some_and(|body| body.contains("R6_REFRESH_USER")),
        "{reply}"
    );
    assert!(next.contains("R6_REFRESH_USER"), "{next}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn host_config_negotiation_matrix_covers_skills_and_instruction_updates() {
    const SKILLS_FEATURE: &str = "session.host_config.skills";
    const SKILLS_UPDATE_FEATURE: &str = "session.host_config.update.skills";
    let home = private_temp_dir("di-matrix-");
    let (server, mut setup, _) = product(home.path(), None).await;
    let mut none = Client::new_version(&server, false, 4).await;
    let mut only_skills = Client::new_version_offering(&server, false, 4, &[SKILLS_FEATURE]).await;
    let mut only_skills_update =
        Client::new_version_offering(&server, false, 4, &[SKILLS_UPDATE_FEATURE]).await;
    let mut only_instr_query = Client::new_version_offering(&server, false, 4, &[FEATURE]).await;
    let mut only_instr_update =
        Client::new_version_offering(&server, false, 4, &[UPDATE_FEATURE]).await;
    let mut query_and_skills =
        Client::new_version_offering(&server, false, 4, &[FEATURE, SKILLS_FEATURE]).await;
    let mut update_and_skills =
        Client::new_version_offering(&server, false, 4, &[UPDATE_FEATURE, SKILLS_FEATURE]).await;
    let mut skills_update_and_instr_update =
        Client::new_version_offering(&server, false, 4, &[UPDATE_FEATURE, SKILLS_UPDATE_FEATURE])
            .await;

    for feature in [
        FEATURE,
        UPDATE_FEATURE,
        SKILLS_FEATURE,
        SKILLS_UPDATE_FEATURE,
    ] {
        assert!(
            update_and_skills
                .features
                .as_array()
                .unwrap()
                .contains(&json!(feature)),
            "missing advertised feature {feature}"
        );
    }

    let provider = uuid::Uuid::new_v4().to_string();
    assert_ok(
        &setup
            .rpc(
                "provider.create",
                json!({
                    "providerId": provider, "displayName": "Fixture",
                    "connection": {"driverKind": "openai-compatible", "baseUrl": "http://127.0.0.1:9/v1", "auth": {"type": "anonymous"}},
                    "models": [{"modelId": "alpha", "displayName": "alpha", "status": "active",
                        "capabilities": dim_agent_types::CatalogCapabilities::with_limits(32000, 2048)}],
                    "enabled": true
                }),
            )
            .await,
    );
    assert_ok(
        &setup
            .rpc(
                "provider.select",
                json!({"providerId": provider, "modelId": "alpha"}),
            )
            .await,
    );

    let created = update_and_skills
        .rpc(
            "session.create",
            json!({
                "cwd": home.path(),
                "tools": ["glob"],
                "appendSystemPrompt": "OLD_HOST",
                "skills": ["docs-style"],
                "projectInstructions": "auto",
                "userInstructions": "auto"
            }),
        )
        .await;
    assert_ok(&created);
    for field in ["skills", "projectInstructions", "userInstructions"] {
        assert!(
            created["result"].get(field).is_none(),
            "session.create must not add {field}: {created}"
        );
    }
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let get = json!({"sessionId": id});

    let assert_gets = |v: u64,
                       project: &str,
                       user: &str,
                       r_none: Value,
                       r_skills: Value,
                       r_skills_update: Value,
                       r_query: Value,
                       r_update: Value,
                       r_query_skills: Value,
                       r_update_skills: Value| {
        assert_eq!(
            r_none,
            json!({"version": v, "tools": ["glob"], "appendSystemPrompt": "OLD_HOST"})
        );
        assert_eq!(
            r_skills,
            json!({"version": v, "tools": ["glob"], "appendSystemPrompt": "OLD_HOST", "skills": ["docs-style"]})
        );
        assert_eq!(r_skills_update, r_skills);
        let instr = json!({
            "version": v, "tools": ["glob"], "appendSystemPrompt": "OLD_HOST",
            "projectInstructions": project, "userInstructions": user
        });
        assert_eq!(r_query, instr);
        assert_eq!(r_update, instr);
        let both = json!({
            "version": v, "tools": ["glob"], "appendSystemPrompt": "OLD_HOST",
            "projectInstructions": project, "userInstructions": user, "skills": ["docs-style"]
        });
        assert_eq!(r_query_skills, both);
        assert_eq!(r_update_skills, both);
    };

    assert_gets(
        0,
        "auto",
        "auto",
        none.rpc(GET, get.clone()).await["result"].clone(),
        only_skills.rpc(GET, get.clone()).await["result"].clone(),
        only_skills_update.rpc(GET, get.clone()).await["result"].clone(),
        only_instr_query.rpc(GET, get.clone()).await["result"].clone(),
        only_instr_update.rpc(GET, get.clone()).await["result"].clone(),
        query_and_skills.rpc(GET, get.clone()).await["result"].clone(),
        update_and_skills.rpc(GET, get.clone()).await["result"].clone(),
    );

    let skills_update = update_and_skills
        .rpc(
            UPDATE,
            json!({"sessionId": id, "expectedVersion": 0, "skills": []}),
        )
        .await;
    assert_ok(&skills_update);
    assert!(
        skills_update["result"].get("skills").is_none(),
        "a client without the update capability keeps the previous reply shape: {skills_update}"
    );
    let cleared = update_and_skills.rpc(GET, json!({"sessionId": id})).await;
    assert_ok(&cleared);
    assert_eq!(cleared["result"]["skills"], json!([]), "{cleared}");
    assert_eq!(
        cleared["result"]["version"], skills_update["result"]["version"],
        "{cleared}"
    );

    let skills_update = skills_update_and_instr_update
        .rpc(
            UPDATE,
            json!({"sessionId": id, "expectedVersion": skills_update["result"]["version"], "skills": ["docs-style"]}),
        )
        .await;
    assert_ok(&skills_update);
    assert_eq!(skills_update["result"]["skills"], json!(["docs-style"]));

    let empty = update_and_skills
        .rpc(UPDATE, json!({"sessionId": id, "expectedVersion": 0}))
        .await;
    assert_eq!(empty["error"]["code"], -32602, "{empty}");
    let empty_msg = empty["error"]["message"].as_str().unwrap();
    for field in [
        "tools",
        "appendSystemPrompt",
        "projectInstructions",
        "userInstructions",
        "skills",
    ] {
        assert!(empty_msg.contains(field), "{empty_msg}");
    }

    let disable_project = only_skills
        .rpc(
            UPDATE,
            json!({"sessionId": id, "expectedVersion": skills_update["result"]["version"], "projectInstructions": "off"}),
        )
        .await;
    assert_ok(&disable_project);
    let v1 = disable_project["result"]["version"].as_u64().unwrap();
    assert!(v1 > 0);
    assert_eq!(
        disable_project["result"],
        json!({"version": v1, "tools": ["glob"], "appendSystemPrompt": "OLD_HOST"})
    );

    assert_gets(
        v1,
        "off",
        "auto",
        none.rpc(GET, get.clone()).await["result"].clone(),
        only_skills.rpc(GET, get.clone()).await["result"].clone(),
        only_skills_update.rpc(GET, get.clone()).await["result"].clone(),
        only_instr_query.rpc(GET, get.clone()).await["result"].clone(),
        only_instr_update.rpc(GET, get.clone()).await["result"].clone(),
        query_and_skills.rpc(GET, get.clone()).await["result"].clone(),
        update_and_skills.rpc(GET, get.clone()).await["result"].clone(),
    );

    let disable_user = update_and_skills
        .rpc(
            UPDATE,
            json!({"sessionId": id, "expectedVersion": v1, "userInstructions": "off"}),
        )
        .await;
    assert_ok(&disable_user);
    let v2 = disable_user["result"]["version"].as_u64().unwrap();
    assert!(v2 > v1);
    assert_eq!(
        disable_user["result"],
        json!({
            "version": v2, "tools": ["glob"], "appendSystemPrompt": "OLD_HOST",
            "projectInstructions": "off", "userInstructions": "off"
        })
    );

    let legacy_v2 = json!({"version": v2, "tools": ["glob"], "appendSystemPrompt": "OLD_HOST"});
    assert_eq!(
        none.rpc(
            UPDATE,
            json!({"sessionId": id, "expectedVersion": v2, "tools": ["glob"]})
        )
        .await["result"],
        legacy_v2
    );
    assert_eq!(
        only_instr_query
            .rpc(
                UPDATE,
                json!({"sessionId": id, "expectedVersion": v2, "tools": ["glob"]})
            )
            .await["result"],
        legacy_v2
    );
    assert_eq!(
        query_and_skills
            .rpc(
                UPDATE,
                json!({"sessionId": id, "expectedVersion": v2, "tools": ["glob"]})
            )
            .await["result"],
        legacy_v2
    );
    assert_eq!(
        only_instr_update
            .rpc(
                UPDATE,
                json!({"sessionId": id, "expectedVersion": v2, "tools": ["glob"]})
            )
            .await["result"],
        json!({
            "version": v2, "tools": ["glob"], "appendSystemPrompt": "OLD_HOST",
            "projectInstructions": "off", "userInstructions": "off"
        })
    );

    let fork = update_and_skills
        .rpc("session.fork", json!({"sessionId": id, "at": v1}))
        .await;
    assert_ok(&fork);
    let fid = fork["result"]["sessionId"].as_str().unwrap();
    assert_eq!(
        update_and_skills.rpc(GET, json!({"sessionId": fid})).await["result"],
        json!({
            "version": v1, "tools": ["glob"], "appendSystemPrompt": "OLD_HOST",
            "projectInstructions": "off", "userInstructions": "auto", "skills": ["docs-style"]
        })
    );

    server.shutdown();
    server.join().await.unwrap();
}

async fn child_open_disable_after_collect_before_publish(disable_project: bool) {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;
    let home = private_temp_dir("di-open-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let mut updates = instruction_updates(&server, 4).await;
    let (project, user) = files(&root);
    let id = create_host_with(&mut client, &root, &["branch", "glob"]).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let first = turn_messages(&mut client, &model, &id, "main", "first").await;
    assert!(first.contains("PROJECT_RULE_2986") && first.contains("USER_RULE_2986"));
    let root_line = session.line("main").unwrap();
    let before = model.requests.lock().unwrap().len();
    std::fs::write(&project, "UNTRUSTED_POST_COLLECT_PROJECT").unwrap();
    std::fs::write(&user, "UNTRUSTED_POST_COLLECT_USER").unwrap();
    let reads_before = (instruction_reads(&project), instruction_reads(&user));
    let mut hold = hold_read_after_check(&id, "open-publish");
    let pending = client
        .send(
            "session.branch_create",
            json!({
                "sessionId": id,
                "parentBranchId": "main",
                "at": root_line.sequence(),
                "prompt": "child"
            }),
        )
        .await;
    settled(
        "child collected both initial instruction reads",
        hold.arrived(),
    )
    .await;
    assert_eq!(instruction_reads(&project), reads_before.0 + 1);
    assert_eq!(instruction_reads(&user), reads_before.1 + 1);
    let field = if disable_project {
        "projectInstructions"
    } else {
        "userInstructions"
    };
    let disabled = settled(
        "disable source before child open publication",
        r3_mode(&mut updates, &id, field, "off"),
    )
    .await;
    assert_ok(&disabled);
    hold.release();
    let branch = client.response(pending).await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    let first_req =
        serde_json::to_string(&model.requests.lock().unwrap()[before].messages).unwrap();
    if disable_project {
        assert!(
            !first_req.contains("UNTRUSTED_POST_COLLECT_PROJECT"),
            "{first_req}"
        );
        assert!(
            first_req.contains("UNTRUSTED_POST_COLLECT_USER"),
            "{first_req}"
        );
        assert!(first_req.contains("PROJECT_RULE_2986"), "{first_req}");
        assert!(
            rule_revoked(&first_req, PROJECT_INSTRUCTIONS),
            "{first_req}"
        );
        assert_eq!(instruction_reads(&project), reads_before.0 + 1);
    } else {
        assert!(
            !first_req.contains("UNTRUSTED_POST_COLLECT_USER"),
            "{first_req}"
        );
        assert!(
            first_req.contains("UNTRUSTED_POST_COLLECT_PROJECT"),
            "{first_req}"
        );
        assert!(first_req.contains("USER_RULE_2986"), "{first_req}");
        assert!(rule_revoked(&first_req, USER_INSTRUCTIONS), "{first_req}");
        assert_eq!(instruction_reads(&user), reads_before.1 + 1);
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn child_open_project_disable_after_collect_before_publish_excludes_body() {
    child_open_disable_after_collect_before_publish(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn child_open_user_disable_after_collect_before_publish_excludes_body() {
    child_open_disable_after_collect_before_publish(false).await;
}

struct WriteOrderGate {
    main_branch: bool,
    marker: &'static str,
    entered: tokio::sync::Notify,
    release: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

struct WriteOrderPlugin(
    rutis::host::Key<dim_agent_runtime::Timeline>,
    Arc<WriteOrderGate>,
);
impl rutis::host::DynPlugin for WriteOrderPlugin {
    fn name(&self) -> &str {
        "WriteOrderGate"
    }
    fn injects(&self) -> Vec<rutis::host::TypeKey> {
        vec![self.0.erase()]
    }
    fn apply<'a>(
        &'a self,
        ctx: &'a rutis::Ctx,
    ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
        Box::pin(async move {
            let timeline = ctx.require_at(&self.0)?;
            let matches_branch = (timeline.branch_id() == "main") == self.1.main_branch;
            if matches_branch {
                let gate = self.1.clone();
                dim_agent_runtime::testing::timeline_before(
                    &timeline,
                    ctx,
                    "instruction-write-order",
                    &["prompt/changed"],
                    move |draft| {
                        if !serde_json::to_string(&draft.kind)
                            .unwrap()
                            .contains(gate.marker)
                        {
                            return Ok(draft);
                        }
                        if let Some(rx) = gate.release.lock().unwrap().take() {
                            gate.entered.notify_one();
                            tokio::task::block_in_place(|| {
                                rx.recv_timeout(Duration::from_secs(20))
                            })
                            .unwrap();
                        }
                        Ok(draft)
                    },
                )?;
            }
            Ok(rutis::host::Effect::Done)
        })
    }
}

async fn product_with_write_gate(
    gate: Arc<WriteOrderGate>,
    home: &Path,
) -> (RunningServer, Client, Arc<Recorder>) {
    let native = home.join("native");
    std::fs::create_dir_all(home.join("user")).unwrap();
    std::fs::create_dir_all(home.join("work")).unwrap();
    let model = Arc::new(Recorder::default());
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_local_execution(
        &mut builder,
        ModelProviderPlugin::new,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: native.join("outputs"),
        },
        Default::default(),
    );
    dim_app_server::permissions::rules::install(&mut builder);
    dim_codemode::install(&mut builder);
    dim_agent_questions::install(&mut builder);
    dim_app_server::collaboration::install(&mut builder);
    defaults::mock_model_hosts_with_model(&mut builder, HistoryRenderer::default(), model.clone());
    builder.require_feature(
        Feature::new("WriteOrderGate").branch("WriteOrderGate", move |names| {
            Ok(Box::new(WriteOrderPlugin(names.key()?, gate.clone())))
        }),
    );
    let server = serve(
        builder,
        ServerConfig {
            product_home: Some(home.into()),
            platform_home: Some(home.join("user")),
            target_home: Some(native.clone()),
            unix_path: Some(native.join("daemon.sock")),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let client = Client::new_version(&server, false, 3).await;
    (server, client, model)
}

async fn child_open_write_serializes_with_disable(disable_project: bool) {
    use dim_agent_capabilities::prompt::testing::hold_read;
    let (tx, rx) = std::sync::mpsc::channel();
    let gate = Arc::new(WriteOrderGate {
        main_branch: false,
        marker: "SERIALIZED_PROJECT_NEW",
        entered: tokio::sync::Notify::new(),
        release: std::sync::Mutex::new(Some(rx)),
    });
    let home = private_temp_dir("di-order-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product_with_write_gate(gate.clone(), &root).await;
    let mut updates = instruction_updates(&server, 4).await;
    let (project, user) = files(&root);
    let id = create_host_with(&mut client, &root, &["branch", "glob"]).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let first = turn_messages(&mut client, &model, &id, "main", "first").await;
    assert!(first.contains("PROJECT_RULE_2986") && first.contains("USER_RULE_2986"));
    let before = model.requests.lock().unwrap().len();
    std::fs::write(&project, "SERIALIZED_PROJECT_NEW").unwrap();
    std::fs::write(&user, "SERIALIZED_USER_NEW").unwrap();
    let reads = (instruction_reads(&project), instruction_reads(&user));
    let pending = client
        .send(
            "session.branch_create",
            json!({
                "sessionId": id,
                "parentBranchId": "main",
                "at": session.line("main").unwrap().sequence(),
                "prompt": "child"
            }),
        )
        .await;
    settled("child entered timeline commit", gate.entered.notified()).await;
    assert_eq!(
        (instruction_reads(&project), instruction_reads(&user)),
        (reads.0 + 1, reads.1 + 1)
    );
    let (field, source, pre_disable, other) = if disable_project {
        (
            "projectInstructions",
            PROJECT_INSTRUCTIONS,
            "SERIALIZED_PROJECT_NEW",
            "SERIALIZED_USER_NEW",
        )
    } else {
        (
            "userInstructions",
            USER_INSTRUCTIONS,
            "SERIALIZED_USER_NEW",
            "SERIALIZED_PROJECT_NEW",
        )
    };
    let mut order_wait = hold_read(&id, "host-order");
    let disable = r3_mode(&mut updates, &id, field, "off");
    tokio::pin!(disable);
    tokio::select! {
        _ = order_wait.waiting() => {}
        reply = &mut disable => {
            panic!("disable must wait for in-flight child instruction write, got {reply}");
        }
    }
    assert!(futures_util::poll!(&mut disable).is_pending());
    assert_eq!(model.requests.lock().unwrap().len(), before);
    tx.send(()).unwrap();
    let (branch, disabled) = settled("both child open and disable complete", async {
        tokio::join!(client.response(pending), &mut disable)
    })
    .await;
    assert_ok(&branch);
    assert_eq!(disabled[field], "off");
    let child = branch["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    let body = serde_json::to_string(&model.requests.lock().unwrap()[before].messages).unwrap();
    let pre_pos = body
        .find(pre_disable)
        .expect("pre-disable write precedes disable");
    let revoke_pos = body
        .rfind("revoke")
        .expect("first turn revokes disabled source");
    assert!(pre_pos < revoke_pos, "{body}");
    assert_eq!(body.matches(other).count(), 1, "{body}");
    assert!(rule_revoked(&body, source), "{body}");
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn child_open_project_write_serializes_with_disable_and_revokes_on_first_turn() {
    child_open_write_serializes_with_disable(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn child_open_user_write_serializes_with_disable_and_revokes_on_first_turn() {
    child_open_write_serializes_with_disable(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refresh_write_serializes_with_disable_and_revokes_on_next_turn() {
    use dim_agent_capabilities::prompt::testing::hold_read;
    let (tx, rx) = std::sync::mpsc::channel();
    let gate = Arc::new(WriteOrderGate {
        main_branch: true,
        marker: "REFRESH_SERIALIZED_PROJECT",
        entered: tokio::sync::Notify::new(),
        release: std::sync::Mutex::new(Some(rx)),
    });
    let home = private_temp_dir("di-order-ref-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product_with_write_gate(gate.clone(), &root).await;
    let mut updates = instruction_updates(&server, 4).await;
    let (project, user) = files(&root);
    let id = create_host(&mut client, &root).await;
    let first = turn_messages(&mut client, &model, &id, "main", "first").await;
    assert!(first.contains("PROJECT_RULE_2986") && first.contains("USER_RULE_2986"));
    std::fs::write(&project, "REFRESH_SERIALIZED_PROJECT").unwrap();
    std::fs::write(&user, "REFRESH_SERIALIZED_USER").unwrap();
    let pending = client
        .send(
            "session.prompt.refresh",
            json!({"sessionId": id, "branchId": "main"}),
        )
        .await;
    settled("refresh entered timeline commit", gate.entered.notified()).await;
    let mut order_wait = hold_read(&id, "host-order");
    let disable = r3_mode(&mut updates, &id, "projectInstructions", "off");
    tokio::pin!(disable);
    tokio::select! {
        _ = order_wait.waiting() => {}
        reply = &mut disable => {
            panic!("disable must wait for in-flight refresh write, got {reply}");
        }
    }
    assert!(futures_util::poll!(&mut disable).is_pending());
    tx.send(()).unwrap();
    let (refreshed, disabled) = settled("both refresh and disable complete", async {
        tokio::join!(client.response(pending), &mut disable)
    })
    .await;
    assert_ok(&refreshed);
    assert_eq!(disabled["projectInstructions"], "off");
    let next = turn_messages(&mut client, &model, &id, "main", "after").await;
    let pre_pos = next
        .find("REFRESH_SERIALIZED_PROJECT")
        .expect("pre-disable refresh precedes disable");
    let revoke_pos = next
        .rfind("revoke")
        .expect("next turn revokes disabled project source");
    assert!(pre_pos < revoke_pos, "{next}");
    assert_eq!(next.matches("REFRESH_SERIALIZED_USER").count(), 1, "{next}");
    assert!(rule_revoked(&next, PROJECT_INSTRUCTIONS), "{next}");
    assert!(!rule_revoked(&next, USER_INSTRUCTIONS), "{next}");
    server.shutdown();
    server.join().await.unwrap();
}

async fn child_open_env_keep_case(attach: bool, move_cwd: bool, disable: bool) {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;
    let home = private_temp_dir("di-env-open-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let mut updates = instruction_updates(&server, 4).await;
    let (project, user) = files(&root);
    let skill = root.join("work/.agents/skills/docs-style");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: docs-style\ndescription: OPEN_ENV_SKILL_DESCRIPTION\n---\n\nFollow docs-style.\n",
    )
    .unwrap();
    super::skills::enable_project_skill_in_settings(&root, "docs-style");
    let id = create_host_with(&mut client, &root, &["branch", "glob"]).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let first = turn_messages(&mut client, &model, &id, "main", "first").await;
    assert!(first.contains("USER_RULE_2986") && !first.contains("OPEN_ENV_ALLOWED_USER"));
    let before = model.requests.lock().unwrap().len();
    std::fs::write(&user, "OPEN_ENV_ALLOWED_USER").unwrap();
    std::fs::write(&project, "OPEN_ENV_CANDIDATE_PROJECT").unwrap();
    let other = root.join(if move_cwd { "other" } else { "work" });
    std::fs::create_dir_all(&other).unwrap();
    let other_project = other.join("AGENTS.md");
    if move_cwd {
        std::fs::write(&other_project, "OPEN_ENV_OTHER_PROJECT").unwrap();
    }
    let mut held = hold_read_after_check(&id, "open-publish");
    let reads = (
        instruction_reads(&project),
        instruction_reads(&user),
        instruction_reads(&other_project),
    );
    let pending = client
        .send(
            "session.branch_create",
            json!({
                "sessionId": id,
                "parentBranchId": "main",
                "at": session.line("main").unwrap().sequence(),
                "prompt": "child"
            }),
        )
        .await;
    settled("child collected initial reads", held.arrived()).await;
    assert_eq!(instruction_reads(&project), reads.0 + 1);
    assert_eq!(instruction_reads(&user), reads.1 + 1);
    if disable {
        let reply = r3_mode(&mut updates, &id, "projectInstructions", "off").await;
        assert_eq!(reply["projectInstructions"], "off");
    }
    if attach {
        let result = settled(
            "attach environment during child open",
            updates.rpc(
                "session.env.attach",
                json!({"sessionId": id, "target": "local", "cwd": other, "makeDefault": true}),
            ),
        )
        .await;
        assert_ok(&result);
        assert!(
            active_instruction_body(&server, &id, USER_INSTRUCTIONS)
                .unwrap()
                .contains("OPEN_ENV_ALLOWED_USER")
        );
    }
    held.release();
    let branch = settled("child branch opens cleanly", client.response(pending)).await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    let req = model.requests.lock().unwrap()[before].clone();
    let body = serde_json::to_string(&req.messages).unwrap();
    let system = serde_json::to_string(&req.system).unwrap();
    let snapshot = session
        .line(child)
        .unwrap()
        .get::<PromptSnapshot>()
        .unwrap();
    let user_body = snapshot
        .entries
        .values()
        .find(|entry| entry.source == USER_INSTRUCTIONS)
        .map(|entry| entry.body.as_str())
        .unwrap_or_default();
    let second = turn_messages(&mut client, &model, &id, child, "next").await;
    server.shutdown();
    server.join().await.unwrap();
    if disable {
        assert_eq!(
            instruction_reads(&project),
            reads.0 + 1,
            "disabled project source must not be re-read on env change"
        );
        if move_cwd {
            assert_eq!(
                instruction_reads(&other_project),
                reads.2,
                "disabled project source must not read the new cwd AGENTS.md"
            );
        }
        assert!(
            !body.contains("OPEN_ENV_CANDIDATE_PROJECT")
                && !body.contains("OPEN_ENV_OTHER_PROJECT"),
            "{body}"
        );
        assert!(rule_revoked(&body, PROJECT_INSTRUCTIONS), "{body}");
    } else {
        assert_eq!(
            instruction_reads(&project),
            reads.0 + if attach && !move_cwd { 2 } else { 1 },
            "child open must keep its initial project read without re-reading"
        );
    }
    assert_eq!(
        instruction_reads(&user),
        reads.1 + if attach { 2 } else { 1 },
        "child open must keep its initial user read without re-reading"
    );
    assert_eq!(
        body.matches("OPEN_ENV_ALLOWED_USER").count(),
        1,
        "the separate user rule is still enabled: {body}"
    );
    assert!(user_body.contains("OPEN_ENV_ALLOWED_USER"), "{user_body}");
    assert!(second.contains("OPEN_ENV_ALLOWED_USER"), "{second}");
    assert_eq!(system.matches("BASE_HOST").count(), 1);
    assert_eq!(system.matches("OLD_HOST").count(), 1);
    assert_eq!(
        body.matches("OPEN_ENV_SKILL_DESCRIPTION").count(),
        first.matches("OPEN_ENV_SKILL_DESCRIPTION").count()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn child_open_keeps_eligible_user_when_project_disabled_without_env_change() {
    child_open_env_keep_case(false, false, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn child_open_keeps_eligible_user_when_env_changes_to_new_cwd() {
    child_open_env_keep_case(true, true, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn child_open_keeps_eligible_user_when_env_reattaches_same_cwd() {
    child_open_env_keep_case(true, false, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn child_open_keeps_eligible_instructions_on_env_reattach_without_disable() {
    child_open_env_keep_case(true, false, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn child_open_keeps_eligible_user_on_env_change_and_disable_during_initial_read() {
    let home = private_temp_dir("di-env-init-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let mut updates = instruction_updates(&server, 4).await;
    let (project, user) = files(&root);
    let id = create_host_with(&mut client, &root, &["branch", "glob"]).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let first = turn_messages(&mut client, &model, &id, "main", "first").await;
    assert!(first.contains("USER_RULE_2986") && !first.contains("R10_INIT_USER_NEW"));
    let other = root.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let other_project = other.join("AGENTS.md");
    std::fs::write(&other_project, "R10_INIT_OTHER_PROJECT").unwrap();
    std::fs::write(&project, "R10_INIT_OLD_PROJECT").unwrap();
    let fifo = InstructionFifo::replace(&user);
    let before = model.requests.lock().unwrap().len();
    let reads = (
        instruction_reads(&project),
        instruction_reads(&user),
        instruction_reads(&other_project),
    );
    let pending = client
        .send(
            "session.branch_create",
            json!({
                "sessionId": id,
                "parentBranchId": "main",
                "at": session.line("main").unwrap().sequence(),
                "prompt": "child"
            }),
        )
        .await;
    let writer = fifo.writer().await;
    assert_eq!(instruction_reads(&project), reads.0 + 1);
    assert_eq!(instruction_reads(&user), reads.1 + 1);
    std::fs::remove_file(&user).unwrap();
    std::fs::write(&user, "R10_INIT_USER_NEW").unwrap();
    let reply = r3_mode(&mut updates, &id, "projectInstructions", "off").await;
    assert_eq!(reply["projectInstructions"], "off");
    let attached = settled(
        "attach environment during child initial read",
        updates.rpc(
            "session.env.attach",
            json!({"sessionId": id, "target": "local", "cwd": other, "makeDefault": true}),
        ),
    )
    .await;
    assert_ok(&attached);
    writer.finish(b"R10_INIT_USER_NEW").unwrap();
    let branch = settled("child branch opens cleanly", client.response(pending)).await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    let body = serde_json::to_string(&model.requests.lock().unwrap()[before].messages).unwrap();
    let second = turn_messages(&mut client, &model, &id, child, "next").await;
    let branch_body = |branch_id: &str, source: &str| {
        session
            .line(branch_id)
            .unwrap()
            .get::<PromptSnapshot>()
            .unwrap()
            .entries
            .into_values()
            .find(|entry| entry.source == source)
            .map(|entry| entry.body)
    };
    let main_project = branch_body("main", PROJECT_INSTRUCTIONS);
    let child_project = branch_body(child, PROJECT_INSTRUCTIONS);
    let main_user = branch_body("main", USER_INSTRUCTIONS);
    let child_user = branch_body(child, USER_INSTRUCTIONS);
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(instruction_reads(&project), reads.0 + 1);
    assert_eq!(instruction_reads(&other_project), reads.2);
    assert_eq!(instruction_reads(&user), reads.1 + 2);
    assert!(
        !body.contains("R10_INIT_OLD_PROJECT") && !body.contains("R10_INIT_OTHER_PROJECT"),
        "{body}"
    );
    assert!(
        !second.contains("R10_INIT_OLD_PROJECT") && !second.contains("R10_INIT_OTHER_PROJECT"),
        "{second}"
    );
    assert!(rule_revoked(&body, PROJECT_INSTRUCTIONS), "{body}");
    assert_eq!(body.matches("R10_INIT_USER_NEW").count(), 1, "{body}");
    assert_eq!(second.matches("R10_INIT_USER_NEW").count(), 1, "{second}");
    assert_eq!(main_project, None);
    assert_eq!(child_project, None);
    assert_eq!(child_user, main_user);
    assert!(
        child_user
            .as_deref()
            .is_some_and(|v| v.contains("R10_INIT_USER_NEW")),
        "{child_user:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn child_open_keeps_eligible_user_on_disable_and_double_env_attach_before_publish() {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;
    let home = private_temp_dir("di-env-twice-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let mut updates = instruction_updates(&server, 4).await;
    let (project, user) = files(&root);
    let id = create_host_with(&mut client, &root, &["branch", "glob"]).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let first = turn_messages(&mut client, &model, &id, "main", "first").await;
    assert!(first.contains("USER_RULE_2986") && !first.contains("R10_TWICE_USER_NEW"));
    let other_a = root.join("other-a");
    let other_b = root.join("other-b");
    std::fs::create_dir_all(&other_a).unwrap();
    std::fs::create_dir_all(&other_b).unwrap();
    let project_a = other_a.join("AGENTS.md");
    let project_b = other_b.join("AGENTS.md");
    std::fs::write(&project_a, "R10_TWICE_PROJECT_A").unwrap();
    std::fs::write(&project_b, "R10_TWICE_PROJECT_B").unwrap();
    std::fs::write(&project, "R10_TWICE_OLD_PROJECT").unwrap();
    std::fs::write(&user, "R10_TWICE_USER_NEW").unwrap();
    let mut held = hold_read_after_check(&id, "open-publish");
    let before = model.requests.lock().unwrap().len();
    let reads = (
        instruction_reads(&project),
        instruction_reads(&user),
        instruction_reads(&project_a),
        instruction_reads(&project_b),
    );
    let pending = client
        .send(
            "session.branch_create",
            json!({
                "sessionId": id,
                "parentBranchId": "main",
                "at": session.line("main").unwrap().sequence(),
                "prompt": "child"
            }),
        )
        .await;
    settled("child collected initial reads", held.arrived()).await;
    assert_eq!(instruction_reads(&project), reads.0 + 1);
    assert_eq!(instruction_reads(&user), reads.1 + 1);
    let reply = r3_mode(&mut updates, &id, "projectInstructions", "off").await;
    assert_eq!(reply["projectInstructions"], "off");
    for cwd in [&other_a, &other_b] {
        let attached = settled(
            "attach environment before child publish",
            updates.rpc(
                "session.env.attach",
                json!({"sessionId": id, "target": "local", "cwd": cwd, "makeDefault": true}),
            ),
        )
        .await;
        assert_ok(&attached);
    }
    held.release();
    let branch = settled("child branch opens cleanly", client.response(pending)).await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    let body = serde_json::to_string(&model.requests.lock().unwrap()[before].messages).unwrap();
    let second = turn_messages(&mut client, &model, &id, child, "next").await;
    let branch_body = |branch_id: &str, source: &str| {
        session
            .line(branch_id)
            .unwrap()
            .get::<PromptSnapshot>()
            .unwrap()
            .entries
            .into_values()
            .find(|entry| entry.source == source)
            .map(|entry| entry.body)
    };
    let main_project = branch_body("main", PROJECT_INSTRUCTIONS);
    let child_project = branch_body(child, PROJECT_INSTRUCTIONS);
    let main_user = branch_body("main", USER_INSTRUCTIONS);
    let child_user = branch_body(child, USER_INSTRUCTIONS);
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(instruction_reads(&project), reads.0 + 1);
    assert_eq!(instruction_reads(&project_a), reads.2);
    assert_eq!(instruction_reads(&project_b), reads.3);
    assert_eq!(instruction_reads(&user), reads.1 + 3);
    assert!(
        !body.contains("R10_TWICE_OLD_PROJECT")
            && !body.contains("R10_TWICE_PROJECT_A")
            && !body.contains("R10_TWICE_PROJECT_B"),
        "{body}"
    );
    assert!(
        !second.contains("R10_TWICE_OLD_PROJECT")
            && !second.contains("R10_TWICE_PROJECT_A")
            && !second.contains("R10_TWICE_PROJECT_B"),
        "{second}"
    );
    assert!(rule_revoked(&body, PROJECT_INSTRUCTIONS), "{body}");
    assert_eq!(body.matches("R10_TWICE_USER_NEW").count(), 1, "{body}");
    assert_eq!(second.matches("R10_TWICE_USER_NEW").count(), 1, "{second}");
    assert_eq!(main_project, None);
    assert_eq!(child_project, None);
    assert_eq!(child_user, main_user);
    assert!(
        child_user
            .as_deref()
            .is_some_and(|v| v.contains("R10_TWICE_USER_NEW")),
        "{child_user:?}"
    );
}

async fn sequential_disables_and_fork_cuts(postgres: Option<PathBuf>) {
    let home = private_temp_dir("di-cuts-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, postgres.clone()).await;
    let (project, user) = files(&root);
    let id = create_host(&mut client, &root).await;
    turn_messages(&mut client, &model, &id, "main", "initial").await;
    let early = client
        .rpc(
            UPDATE,
            json!({"sessionId": id, "expectedVersion": 0, "tools": ["read"]}),
        )
        .await["result"]["version"]
        .as_u64()
        .unwrap();
    let between = r3_mode(&mut client, &id, "projectInstructions", "off").await["version"]
        .as_u64()
        .unwrap();
    let both = r3_mode(&mut client, &id, "userInstructions", "off").await["version"]
        .as_u64()
        .unwrap();
    let late = client
        .rpc(
            UPDATE,
            json!({"sessionId": id, "expectedVersion": both, "appendSystemPrompt": "updated"}),
        )
        .await["result"]["version"]
        .as_u64()
        .unwrap();
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::write(&project, "AFTER_RESTART_PROJECT").unwrap();
    std::fs::write(&user, "AFTER_RESTART_USER").unwrap();
    let reads = || (instruction_reads(&project), instruction_reads(&user));
    let start = reads();
    let (server, mut client, model) = product(&root, postgres).await;
    let mut queries = instruction_updates(&server, 4).await;
    let req = turn_messages(&mut client, &model, &id, "main", "restart").await;
    assert!(!req.contains("AFTER_RESTART_"));
    assert_eq!(reads(), start);
    for (cut, p, u) in [
        (early, true, true),
        (between, false, true),
        (both, false, false),
        (late, false, false),
    ] {
        let start = reads();
        let fork = client
            .rpc("session.fork", json!({"sessionId": id, "at": cut}))
            .await;
        assert_ok(&fork);
        let fid = fork["result"]["sessionId"].as_str().unwrap();
        let get = queries.rpc(GET, json!({"sessionId": fid})).await;
        let body = turn_messages(&mut client, &model, fid, "main", "fork").await;
        for (key, marker, enabled) in [
            ("projectInstructions", "AFTER_RESTART_PROJECT", p),
            ("userInstructions", "AFTER_RESTART_USER", u),
        ] {
            assert_eq!(get["result"][key], if enabled { "auto" } else { "off" });
            assert_eq!(body.contains(marker), enabled, "cut={cut}, key={key}");
        }
        let end = reads();
        assert_eq!((end.0 > start.0, end.1 > start.1), (p, u), "cut={cut}");
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_sequential_disables_and_fork_cuts_preserve_modes_and_reads() {
    sequential_disables_and_fork_cuts(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_POSTGRES_URL_FILE for a disposable PostgreSQL database"]
async fn postgres_sequential_disables_and_fork_cuts_preserve_modes_and_reads() {
    sequential_disables_and_fork_cuts(Some(
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE")
            .unwrap()
            .into(),
    ))
    .await;
}

async fn child_switch_during_periodic_check(open_user_fifo: bool) {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;
    let home = private_temp_dir("di-poll-child-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product_with_poll(&root, Duration::from_secs(2)).await;
    let (project, user) = files(&root);
    let id = create_host_with(&mut client, &root, &["branch", "glob"]).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    turn_messages(&mut client, &model, &id, "main", "first").await;
    let branch = client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId": id,
                "parentBranchId": "main",
                "at": session.line("main").unwrap().sequence(),
                "prompt": "child"
            }),
        )
        .await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&child).await.unwrap();
    let active = |line: &str, name: &str| {
        session
            .line(line)
            .unwrap()
            .get::<PromptSnapshot>()
            .unwrap()
            .entries
            .into_values()
            .find(|entry| entry.source == name)
            .map(|entry| entry.body)
    };
    assert!(
        active(&child, PROJECT_INSTRUCTIONS)
            .unwrap()
            .contains("PROJECT_RULE_2986")
    );
    let mut parent_ready = hold_read_after_check(&id, "periodic-ready:main");
    let mut child_ready = hold_read_after_check(&id, &format!("periodic-ready:{child}"));
    let mut between = hold_read_after_check(&id, &format!("load-user:{child}"));
    let other = root.join("other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("AGENTS.md"), "").unwrap();
    std::fs::write(&project, "").unwrap();
    std::fs::write(&user, "CHILD_SWITCH_USER_EDIT").unwrap();
    settled("parent periodic check ready", parent_ready.arrived()).await;
    settled("child periodic check ready", child_ready.arrived()).await;
    let switch = client
        .send(
            "session.env.attach",
            json!({"sessionId": id, "target": "local", "cwd": other, "makeDefault": true}),
        )
        .await;
    let mut switch_reply = tokio::spawn(async move {
        let reply = client.response(switch).await;
        (client, reply)
    });
    tokio::select! {
        _ = settled("child switch paused between files", between.arrived()) => {}
        reply = &mut switch_reply => {
            let (_, reply) = reply.unwrap();
            panic!("env attach finished before child paused between files: {reply}");
        }
    }
    let user_writer = if open_user_fifo {
        let fifo = InstructionFifo::replace(&user);
        between.release();
        let writer = tokio::select! {
            writer = fifo.writer() => writer,
            reply = &mut switch_reply => {
                let (_, reply) = reply.unwrap();
                panic!("env attach finished before child opened user FIFO: {reply}");
            }
        };
        std::fs::remove_file(&user).unwrap();
        std::fs::write(&user, "CHILD_SWITCH_USER_EDIT").unwrap();
        Some(writer)
    } else {
        None
    };
    let mut reconciled = hold_read_after_check(&id, &format!("periodic-reconciled:{child}"));
    child_ready.release();
    settled("child periodic check reconciled", reconciled.arrived()).await;
    if let Some(writer) = user_writer {
        let _ = writer.finish(b"CHILD_SWITCH_USER_EDIT");
    } else {
        between.release();
    }
    let (mut client, result) = settled("env attach completes", switch_reply).await.unwrap();
    assert_ok(&result);
    assert_eq!(result["result"]["outcome"], "adopted", "{result}");
    let parent_project = active("main", PROJECT_INSTRUCTIONS);
    let child_project = active(&child, PROJECT_INSTRUCTIONS);
    let child_user = active(&child, USER_INSTRUCTIONS);
    let next = turn_messages(&mut client, &model, &id, &child, "after switch").await;
    reconciled.release();
    parent_ready.release();
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(parent_project, None);
    assert_eq!(
        child_project, None,
        "stale project rule must be cleared after switching to empty project rules"
    );
    assert!(
        child_user
            .as_deref()
            .is_some_and(|v| v.contains("CHILD_SWITCH_USER_EDIT")),
        "{child_user:?}"
    );
    assert!(rule_revoked(&next, PROJECT_INSTRUCTIONS), "{next}");
    assert_eq!(next.matches("CHILD_SWITCH_USER_EDIT").count(), 1, "{next}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn periodic_check_during_child_env_switch_between_files_applies_revoke_and_user_update() {
    child_switch_during_periodic_check(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn periodic_check_during_child_env_switch_user_read_applies_revoke_and_user_update() {
    child_switch_during_periodic_check(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn periodic_check_applies_user_revoke_and_date_when_single_source_project_read_fails() {
    use dim_agent_capabilities::{
        prompt::sources::DATE,
        prompt::{Prompt, PromptConfigure, testing::hold_read_after_check},
    };
    use dim_agent_runtime::PromptSourceTarget;
    use dim_agent_types::PromptScope;
    let home = private_temp_dir("di-poll-bad-");
    let root = home.path().canonicalize().unwrap();
    let clock_file = root.join("clock");
    let today_path = clock_file.clone();
    let (server, mut client, model) = product_with_poll_and_clock(
        &root,
        Duration::from_secs(2),
        Arc::new(move || {
            std::fs::read_to_string(&today_path).unwrap_or_else(|_| "2026-12-24".to_owned())
        }),
    )
    .await;
    let (project, user) = files(&root);
    let id = create_host_with(&mut client, &root, &["branch", "glob"]).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    turn_messages(&mut client, &model, &id, "main", "first").await;
    let branch = client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId": id,
                "parentBranchId": "main",
                "at": session.line("main").unwrap().sequence(),
                "prompt": "child"
            }),
        )
        .await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&child).await.unwrap();
    let active = |line: &str, name: &str| {
        session
            .line(line)
            .unwrap()
            .get::<PromptSnapshot>()
            .unwrap()
            .entries
            .into_values()
            .find(|entry| entry.source == name)
            .map(|entry| entry.body)
    };
    assert!(
        active(&child, PROJECT_INSTRUCTIONS)
            .unwrap()
            .contains("PROJECT_RULE_2986")
    );
    let mut parent_ready = hold_read_after_check(&id, "periodic-ready:main");
    let mut child_ready = hold_read_after_check(&id, &format!("periodic-ready:{child}"));
    let mut child_done = hold_read_after_check(&id, &format!("periodic-done:{child}"));
    std::fs::write(&project, "VALID_POLL_PROJECT").unwrap();
    std::fs::write(&user, "").unwrap();
    std::fs::write(&clock_file, "2026-12-25").unwrap();
    settled("parent periodic check ready", parent_ready.arrived()).await;
    settled("child periodic check ready", child_ready.arrived()).await;
    let fifo = InstructionFifo::replace(&project);
    let prompt = session.line(&child).unwrap().service::<Prompt>().unwrap();
    let mut single = tokio::spawn(async move {
        prompt
            .configure(PromptConfigure {
                reload: vec![PromptSourceTarget {
                    source: PROJECT_INSTRUCTIONS.into(),
                    scope: PromptScope::Branch {
                        timeline: "main".into(),
                    },
                }],
                ..Default::default()
            })
            .await
    });
    let writer = tokio::select! {
        writer = fifo.writer() => writer,
        outcome = &mut single => {
            panic!(
                "single-source refresh finished before opening project FIFO: {:?}",
                outcome.unwrap()
            );
        }
    };
    std::fs::remove_file(&project).unwrap();
    std::fs::write(&project, "VALID_POLL_PROJECT").unwrap();
    child_ready.release();
    settled("child periodic check finished", child_done.arrived()).await;
    let _ = writer.finish(&[0xff]);
    let _ = settled("single-source refresh completes", single)
        .await
        .unwrap();
    let child_project = active(&child, PROJECT_INSTRUCTIONS);
    let child_user = active(&child, USER_INSTRUCTIONS);
    let child_date = active(&child, DATE);
    let next = turn_messages(&mut client, &model, &id, &child, "after failed read").await;
    child_done.release();
    parent_ready.release();
    server.shutdown();
    server.join().await.unwrap();
    assert!(
        child_project
            .as_deref()
            .is_some_and(|v| v.contains("VALID_POLL_PROJECT")),
        "{child_project:?}"
    );
    assert_eq!(child_user, None);
    assert!(
        child_date
            .as_deref()
            .is_some_and(|v| v.contains("2026-12-25")),
        "{child_date:?}"
    );
    assert!(rule_revoked(&next, USER_INSTRUCTIONS), "{next}");
    assert!(next.contains("2026-12-25"), "{next}");
    assert!(next.contains("VALID_POLL_PROJECT"), "{next}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_steer_after_a_disable_does_not_adopt_twice() {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;
    use dim_app_server::storage::timeline_testing::hold_publication;

    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (_project, _user) = files(&root);
    let id = create_host(&mut client, &root).await;
    turn_messages(&mut client, &model, &id, "main", "warm").await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    set_project_mode(&mut client, &id, "off").await;
    let events = chain_events(&session, "main", ..).await.unwrap();
    let count = |events: &[Arc<dim_agent_types::AgentEvent>], key: &str| {
        events
            .iter()
            .filter(|event| event.kind.key() == key)
            .count()
    };
    let turns_before = count(&events, "turn/start");
    let adopted_before = count(&events, "host-config/adopted");
    let requests_before = model.requests.lock().unwrap().len();

    let mut mounted = hold_read_after_check(&id, "host-mounted:main");
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"initial"}),
            )
            .await,
    );
    settled("after mount, before origin scan", mounted.arrived()).await;
    let mut cancelled = hold_publication(&id, "main", "step/model-output-end");
    let steer = client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","mode":"steer","text":"replacement"}),
        )
        .await;
    settled("steer cancelled preparation", cancelled.arrived()).await;
    mounted.release();
    cancelled.release();
    assert_ok(&client.response(steer).await);
    session.idle("main").await.unwrap();
    let events = chain_events(&session, "main", ..).await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(count(&events, "turn/start"), turns_before + 1);
    assert_eq!(model.requests.lock().unwrap().len(), requests_before + 1);
    assert_eq!(
        count(&events, "host-config/adopted"),
        adopted_before + 1,
        "same turn adopted twice"
    );
    assert_eq!(
        instruction_revokes(&events, PROJECT_INSTRUCTIONS),
        1,
        "same turn revoked twice"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_write_cannot_land_after_its_parent_disable_acknowledges() {
    use dim_agent_capabilities::prompt::testing::hold_read;
    let (tx, rx) = std::sync::mpsc::channel();
    let gate = Arc::new(WriteOrderGate {
        main_branch: true,
        marker: "MEMBER_LATE_PROJECT",
        entered: tokio::sync::Notify::new(),
        release: std::sync::Mutex::new(Some(rx)),
    });
    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product_with_write_gate(gate.clone(), &root).await;
    let mut client = instruction_updates(&server, 4).await;
    let mut updates = instruction_updates(&server, 4).await;
    let (project, _) = files(&root);
    let lead = super::members::create_leader(&mut client, &root.join("work"), None, None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, member) = super::members::delegate(&mut client, &server, &model, &lead, "hello").await;
    std::fs::write(project, gate.marker).unwrap();
    let refresh = client
        .send(
            "session.prompt.refresh",
            json!({"sessionId":member,"branchId":"main"}),
        )
        .await;
    settled("member entered timeline commit", gate.entered.notified()).await;
    let mut waiting = hold_read(&member, dim_agent_types::ROOT_BRANCH_ID);
    let disable = r3_mode(&mut updates, &lead, "projectInstructions", "off");
    tokio::pin!(disable);
    tokio::select! {
        result = &mut disable => panic!("parent returned before waiting for the member write: {result}"),
        _ = waiting.arrived() => {}
    }
    tx.send(()).unwrap();
    let disabled = disable.await;
    assert_eq!(disabled["projectInstructions"], "off");
    assert_ok(&client.response(refresh).await);
    let after = turn_messages(&mut client, &model, &member, "main", "after").await;
    server.shutdown();
    server.join().await.unwrap();
    let written = after
        .find(gate.marker)
        .expect("the write inside the gate is part of the member history");
    let revoked = after
        .rfind("revoke")
        .expect("the next turn revokes the disabled project source");
    assert!(written < revoked, "{after}");
    assert!(rule_revoked(&after, PROJECT_INSTRUCTIONS), "{after}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn get_returns_one_published_host_config() {
    use dim_app_server::storage::timeline_testing::hold_publication;
    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, _) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let mut reader = instruction_updates(&server, 4).await;
    files(&root);
    let id = create_host(&mut client, &root).await;
    let before = reader.rpc(GET, json!({"sessionId":id})).await;
    assert_ok(&before);
    let mut writing = hold_publication(&id, "main", "host-config/updated");
    let update = client
        .send(
            UPDATE,
            json!({
                "sessionId":id, "expectedVersion":before["result"]["version"],
                "tools":[], "projectInstructions":"off"
            }),
        )
        .await;
    settled(
        "the mixed update is awaiting publication",
        writing.arrived(),
    )
    .await;
    let during = reader.rpc(GET, json!({"sessionId":id})).await;
    writing.release();
    let after = client.response(update).await;
    assert_ok(&during);
    assert_ok(&after);
    server.shutdown();
    server.join().await.unwrap();
    for field in ["version", "tools", "projectInstructions"] {
        assert_eq!(during["result"][field], before["result"][field], "{during}");
    }
    assert_eq!(after["result"]["tools"], json!([]));
    assert_eq!(after["result"]["projectInstructions"], "off");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn a_second_member_cannot_restore_a_rule_after_its_revoke() {
    use dim_agent_capabilities::{
        environment::SessionEnvironmentResolver, prompt::testing::hold_read,
    };
    use dim_agent_types::ROOT_BRANCH_ID;

    let (release, blocked) = std::sync::mpsc::channel();
    let gate = Arc::new(WriteOrderGate {
        main_branch: true,
        marker: "AWAITING_WRITER_A",
        entered: tokio::sync::Notify::new(),
        release: std::sync::Mutex::new(Some(blocked)),
    });
    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product_with_write_gate(gate.clone(), &root).await;
    let mut first = instruction_updates(&server, 4).await;
    let mut second = instruction_updates(&server, 4).await;
    let mut parent = instruction_updates(&server, 4).await;
    let (project, _) = files(&root);
    let lead = super::members::create_leader(&mut first, &root.join("work"), None, None).await;
    turn_messages(&mut first, &model, &lead, "main", "warm").await;
    super::members::delegate(&mut first, &server, &model, &lead, "one").await;
    super::members::delegate(&mut first, &server, &model, &lead, "two").await;
    let family = server.service::<SessionEnvironmentResolver>().unwrap();
    let ids = family.members_of(&lead);
    let [writer, other] = ids.as_slice() else {
        panic!("{ids:?}")
    };
    std::fs::write(&project, gate.marker).unwrap();
    let refresh = first
        .send(
            "session.prompt.refresh",
            json!({"sessionId":writer,"branchId":"main"}),
        )
        .await;
    settled(
        "the first writer has passed validation",
        gate.entered.notified(),
    )
    .await;
    let mut waiting = hold_read(writer, ROOT_BRANCH_ID);
    let disable = r3_mode(&mut parent, &lead, "projectInstructions", "off");
    tokio::pin!(disable);
    tokio::select! {
        value = &mut disable => panic!("disable returned while the first writer was held: {value}"),
        _ = waiting.arrived() => {}
    }
    drop(waiting);
    let during = second.rpc(GET, json!({"sessionId":other})).await;
    assert_ok(&during);
    let during_turn = turn_messages(&mut second, &model, other, "main", "during").await;
    std::fs::write(&project, "AWAITING_RESTORED_RULE_B").unwrap();
    let reads = instruction_reads(&project);
    refresh_main(&mut second, other).await;
    let reread = instruction_reads(&project) > reads;
    release.send(()).unwrap();
    let ack = disable.await;
    assert_eq!(ack["projectInstructions"], "off");
    assert_ok(&first.response(refresh).await);
    let after = turn_messages(&mut second, &model, other, "main", "after").await;
    let now = second.rpc(GET, json!({"sessionId":other})).await;
    server.shutdown();
    server.join().await.unwrap();

    assert_eq!(now["result"]["projectInstructions"], "off");
    assert!(rule_revoked(&after, PROJECT_INSTRUCTIONS), "{after}");
    if let Some((_, later)) = after.rsplit_once("AWAITING_RESTORED_RULE_B") {
        assert!(
            rule_revoked(later, PROJECT_INSTRUCTIONS),
            "body remained active after success: during={during}, reread={reread}, turn={during_turn}, after={after}"
        );
    }
    assert!(
        !(during["result"]["projectInstructions"] == "off" && reread),
        "member GET reported off but a subsequent idle refresh still read that source"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeated_disable_waits_for_the_previous_propagation() {
    use dim_agent_capabilities::{
        host_config::{Patch, get_view, update_view},
        prompt::testing::hold_read,
    };
    use dim_agent_runtime::InstructionMode;
    use dim_agent_types::ROOT_BRANCH_ID;

    let (release, blocked) = std::sync::mpsc::channel();
    let gate = Arc::new(WriteOrderGate {
        main_branch: true,
        marker: "AWAITING_REPEAT_ORDER",
        entered: tokio::sync::Notify::new(),
        release: std::sync::Mutex::new(Some(blocked)),
    });
    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product_with_write_gate(gate.clone(), &root).await;
    let mut client = instruction_updates(&server, 4).await;
    let mut parent = instruction_updates(&server, 4).await;
    let (project, _) = files(&root);
    let lead = super::members::create_leader(&mut client, &root.join("work"), None, None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, member) = super::members::delegate(&mut client, &server, &model, &lead, "hello").await;
    let session = server.agent().unwrap().get_session(&lead).unwrap();
    std::fs::write(&project, gate.marker).unwrap();
    let refresh = client
        .send(
            "session.prompt.refresh",
            json!({"sessionId":member,"branchId":"main"}),
        )
        .await;
    settled("a member is inside commit", gate.entered.notified()).await;
    let mut waiting = hold_read(&member, ROOT_BRANCH_ID);
    let disable = r3_mode(&mut parent, &lead, "projectInstructions", "off");
    tokio::pin!(disable);
    tokio::select! {
        value = &mut disable => panic!("first disable returned too early: {value}"),
        _ = waiting.arrived() => {}
    }
    drop(waiting);
    let (view, _) = get_view(&session).unwrap();
    let version = view.version;
    let retry = update_view(
        &session,
        view,
        version,
        Patch {
            project_instructions: Some(InstructionMode::Off),
            ..Default::default()
        },
    );
    tokio::pin!(retry);
    let early = futures_util::poll!(&mut retry);
    assert!(
        early.is_pending(),
        "retry completed before the writer was released: {early:?}"
    );
    release.send(()).unwrap();
    let _ = disable.await;
    let (confirmed, modes) = retry.await.unwrap();
    assert_eq!(confirmed.version, version);
    assert_eq!(modes.project_instructions, InstructionMode::Off);
    assert_ok(&client.response(refresh).await);
    let history = super::members::history_text(&mut client, &member).await;
    server.shutdown();
    server.join().await.unwrap();
    assert!(history.contains(gate.marker), "{history}");
    assert!(
        !matches!(&early, std::task::Poll::Ready(Ok(_))),
        "an off reply escaped while the member was still before sequence allocation: {early:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn a_parent_disable_waits_for_a_reloaded_member_generation_before_acknowledging() {
    use dim_agent_capabilities::{
        prompt::testing::{hold_member_order, hold_read},
        tool_registry::ToolRegistry,
    };
    use dim_agent_types::ROOT_BRANCH_ID;

    let (release, blocked) = std::sync::mpsc::channel();
    let gate = Arc::new(WriteOrderGate {
        main_branch: true,
        marker: "RELOADED_MEMBER_PROJECT",
        entered: tokio::sync::Notify::new(),
        release: std::sync::Mutex::new(Some(blocked)),
    });
    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product_with_write_gate(gate.clone(), &root).await;
    let mut client = instruction_updates(&server, 4).await;
    let mut updates = instruction_updates(&server, 4).await;
    let (project, _) = files(&root);
    let lead = super::members::create_leader(&mut client, &root.join("work"), None, None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, member) =
        super::members::delegate_default(&mut client, &server, &model, &lead, "hello").await;
    let load = client
        .send(
            "session.prompt.refresh",
            json!({"sessionId":member,"branchId":"main"}),
        )
        .await;
    settled("the member is loaded for restart", async {
        loop {
            if server.agent().unwrap().get_session(&member).is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    let session = server.agent().unwrap().get_session(&member).unwrap();
    let old = session.session_service::<ToolRegistry>().unwrap();
    let part = session
        .diagnostics()
        .unwrap()
        .plugins
        .into_iter()
        .find(|part| part.name == "ToolRegistry")
        .unwrap()
        .id;
    let view = server.root().view(part).unwrap();
    assert_ok(&client.response(load).await);
    let mut held = hold_member_order(&member);
    let disable = r3_mode(&mut updates, &lead, "projectInstructions", "off");
    tokio::pin!(disable);
    tokio::select! {
        _ = held.arrived() => {}
        result = &mut disable => panic!("parent returned before the member order hook: {result:?}"),
    }
    settled("member registry restarted", view.restart())
        .await
        .unwrap();
    settled("the restarted member has a fresh registry", async {
        loop {
            if let Ok(fresh) = session.session_service::<ToolRegistry>()
                && !Arc::ptr_eq(&fresh, &old)
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;

    let params = json!({"sessionId":member,"branchId":"main"});
    let mut last_refresh = None;
    tokio::time::timeout(FLOW_GUARD, async {
        loop {
            let probe = client.send("session.prompt.refresh", params.clone()).await;
            let reply = client.response(probe).await;
            if reply.get("error").is_none() {
                break;
            }
            last_refresh = Some(reply);
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!("the restarted member never accepted a refresh; last reply: {last_refresh:?}")
    });
    std::fs::write(&project, gate.marker).unwrap();
    let refresh = client.send("session.prompt.refresh", params).await;
    settled(
        "the restarted generation reached its write",
        gate.entered.notified(),
    )
    .await;
    let mut waiting = hold_read(&member, ROOT_BRANCH_ID);
    held.release();
    tokio::select! {
        result = &mut disable => panic!("parent disable acknowledged before the restarted member write: {result}"),
        _ = waiting.arrived() => {}
    }
    assert!(
        futures_util::poll!(&mut disable).is_pending(),
        "parent disable acknowledged before the restarted member write"
    );
    release.send(()).unwrap();
    let disabled = disable.await;
    assert_eq!(disabled["projectInstructions"], "off");
    assert_ok(&client.response(refresh).await);
    let after = turn_messages(&mut client, &model, &member, "main", "after reload").await;
    server.shutdown();
    server.join().await.unwrap();
    let written = after
        .find(gate.marker)
        .expect("the restarted generation's write is part of the member history");
    let revoked = after
        .rfind("revoke")
        .expect("the next turn revokes the disabled project source");
    assert!(written < revoked, "{after}");
    assert!(rule_revoked(&after, PROJECT_INSTRUCTIONS), "{after}");
}

fn last_request_body(model: &Recorder, id: &str) -> String {
    let requests = model.requests.lock().unwrap();
    let request = requests
        .iter()
        .rev()
        .find(|request| {
            request
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.session_id.as_deref())
                == Some(id)
        })
        .expect("a model request for the session");
    serde_json::to_string(&request.messages).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_creation_off_and_an_in_place_off_source_reopen_on_the_next_turn() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let (project, _user) = files(&root);
    let work = root.join("work");

    let created_off = super::members::create_leader(&mut client, &work, Some("off"), None).await;
    let body = turn_messages(&mut client, &model, &created_off, "main", "created off").await;
    assert!(!body.contains("PROJECT_RULE_2986"), "{body}");
    let reads = instruction_reads(&project);
    set_project_mode(&mut client, &created_off, "auto").await;
    std::fs::write(&project, "PROJECT_RULE_REOPEN_CREATED").unwrap();
    let body = turn_messages(&mut client, &model, &created_off, "main", "created reopen").await;
    assert!(body.contains("PROJECT_RULE_REOPEN_CREATED"), "{body}");
    assert_eq!(instruction_reads(&project), reads + 1);
    let body = turn_messages(&mut client, &model, &created_off, "main", "created settled").await;
    assert!(body.contains("PROJECT_RULE_REOPEN_CREATED"), "{body}");
    assert_eq!(
        instruction_reads(&project),
        reads + 1,
        "the reopened source is read once"
    );
    server.shutdown();
    server.join().await.unwrap();

    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let (project, _user) = files(&root);
    let id = create_host(&mut client, &root).await;
    turn_messages(&mut client, &model, &id, "main", "warm").await;
    set_project_mode(&mut client, &id, "off").await;
    std::fs::write(&project, "PROJECT_RULE_BUSY_REOPEN").unwrap();
    model.hold.store(true, Ordering::SeqCst);
    let submit = client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":"busy off"}),
        )
        .await;
    settled(
        "the turn started while the source is off",
        model.entered.notified(),
    )
    .await;
    set_project_mode(&mut client, &id, "auto").await;
    model.release.notify_one();
    assert_ok(&client.response(submit).await);
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
            .await,
    );
    let busy = last_request_body(&model, &id);
    assert!(
        !busy.contains("PROJECT_RULE_BUSY_REOPEN"),
        "the running turn keeps the file it started without: {busy}"
    );
    let reads = instruction_reads(&project);
    let body = turn_messages(&mut client, &model, &id, "main", "after reopen").await;
    assert!(body.contains("PROJECT_RULE_BUSY_REOPEN"), "{body}");
    assert_eq!(instruction_reads(&project), reads + 1);
    let body = turn_messages(&mut client, &model, &id, "main", "settled reopen").await;
    assert!(body.contains("PROJECT_RULE_BUSY_REOPEN"), "{body}");
    assert_eq!(instruction_reads(&project), reads + 1);

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_idle_refresh_between_disable_and_reenable_keeps_the_rule() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let (project, _user) = files(&root);
    let id = create_host(&mut client, &root).await;
    turn_messages(&mut client, &model, &id, "main", "warm").await;
    set_project_mode(&mut client, &id, "off").await;
    std::fs::write(&project, "PROJECT_RULE_IDLE_REOPEN").unwrap();
    refresh_main(&mut client, &id).await;
    set_project_mode(&mut client, &id, "auto").await;
    let reads = instruction_reads(&project);
    let body = turn_messages(&mut client, &model, &id, "main", "idle reopen").await;
    assert!(body.contains("PROJECT_RULE_IDLE_REOPEN"), "{body}");
    assert_eq!(instruction_reads(&project), reads + 1);
    let body = turn_messages(&mut client, &model, &id, "main", "idle settled").await;
    assert!(body.contains("PROJECT_RULE_IDLE_REOPEN"), "{body}");
    assert_eq!(instruction_reads(&project), reads + 1);

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_parent_reenable_restores_only_members_that_never_disabled_the_source() {
    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let (project, _user) = files(&root);
    let work = root.join("work");
    let lead = super::members::create_leader(&mut client, &work, None, None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, follow) =
        super::members::delegate_default(&mut client, &server, &model, &lead, "follow").await;
    let (_, self_off) =
        super::members::delegate_default(&mut client, &server, &model, &lead, "self off").await;
    let (_, parent_off) =
        super::members::delegate_default(&mut client, &server, &model, &lead, "parent off").await;
    let version = client.rpc(GET, json!({"sessionId":follow})).await["result"]["version"].clone();
    assert_ok(
        &client
            .rpc(
                UPDATE,
                json!({"sessionId":follow,"expectedVersion":version,"tools":["agent","late_tool"]}),
            )
            .await,
    );
    turn_messages(&mut client, &model, &follow, "main", "settle follow tools").await;
    set_project_mode(&mut client, &self_off, "off").await;
    turn_messages(&mut client, &model, &self_off, "main", "self off turn").await;
    set_project_mode(&mut client, &lead, "off").await;
    set_project_mode(&mut client, &parent_off, "off").await;
    assert_eq!(
        super::members::effective(&mut client, &parent_off).await,
        ("off".into(), "auto".into())
    );
    std::fs::write(&project, "PROJECT_RULE_PARENT_REOPEN").unwrap();
    set_project_mode(&mut client, &lead, "auto").await;

    let reads = instruction_reads(&project);
    super::members::first_and_second_tool_requests(&mut client, &server, &model, &follow).await;
    let body = last_request_body(&model, &follow);
    assert!(body.contains("PROJECT_RULE_PARENT_REOPEN"), "{body}");
    assert_eq!(
        instruction_reads(&project),
        reads + 1,
        "the recovering member reads the reopened source once"
    );

    for member in [&self_off, &parent_off] {
        let reads = instruction_reads(&project);
        let body = turn_messages(&mut client, &model, member, "main", "still off").await;
        assert!(
            !body.contains("PROJECT_RULE_PARENT_REOPEN"),
            "a member that turned the source off stays off: {body}"
        );
        assert_eq!(instruction_reads(&project), reads);
        assert_eq!(
            super::members::effective(&mut client, member).await,
            ("off".into(), "auto".into())
        );
    }

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_parent_disable_around_the_turn_seed_read_keeps_the_rule_out() {
    use dim_agent_capabilities::prompt::testing::{
        hold_inheritance_blocked, hold_inheritance_read, hold_turn_fence,
    };

    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let mut other = instruction_updates(&server, 4).await;
    let (project, _user) = files(&root);
    let work = root.join("work");
    let lead = super::members::create_leader(&mut client, &work, None, None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, member) =
        super::members::delegate_default(&mut client, &server, &model, &lead, "seed window").await;
    turn_messages(&mut client, &model, &member, "main", "settle member").await;
    set_project_mode(&mut client, &lead, "off").await;
    std::fs::write(&project, "PROJECT_RULE_SEED_WINDOW").unwrap();
    set_project_mode(&mut client, &lead, "auto").await;

    let lead_version =
        client.rpc(GET, json!({"sessionId":lead})).await["result"]["version"].clone();
    let mut preparation = hold_first_preparation(&member, "main");
    let mut read = hold_inheritance_read(&member, "turn-start");
    let mut blocked = hold_inheritance_blocked(&member);
    let mut lead_blocked = hold_inheritance_blocked(&lead);
    let mut fence = hold_turn_fence(&member);
    let submit = client
        .send(
            "session.submit",
            json!({"sessionId":member,"branchId":"main","text":"seed window"}),
        )
        .await;
    settled(
        "the member is between the parent read and the token swap",
        read.arrived(),
    )
    .await;
    let reads = instruction_reads(&project);
    let disable = other
        .send(
            UPDATE,
            json!({"sessionId":lead,"expectedVersion":lead_version,"projectInstructions":"off"}),
        )
        .await;
    let disable = other.response(disable);
    tokio::pin!(disable);
    let returned = tokio::select! {
        _ = blocked.arrived() => false,
        _ = lead_blocked.arrived() => false,
        _ = fence.arrived() => false,
        result = &mut disable => {
            assert_ok(&result);
            true
        }
    };
    read.release();
    if !returned {
        assert_ok(&disable.await);
    }
    settled(
        "the member reached its first preparation",
        preparation.arrived(),
    )
    .await;
    preparation.release();
    assert_ok(&client.response(submit).await);
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":member,"branchId":"main"}),
            )
            .await,
    );
    let body = last_request_body(&model, &member);
    assert!(
        !body.contains("PROJECT_RULE_SEED_WINDOW"),
        "a parent disable around the seed read still keeps the reopened body out: {body}"
    );
    assert_eq!(instruction_reads(&project), reads);

    let after = turn_messages(&mut client, &model, &member, "main", "after disable").await;
    assert!(rule_revoked(&after, PROJECT_INSTRUCTIONS), "{after}");
    assert!(!after.contains("PROJECT_RULE_SEED_WINDOW"), "{after}");
    assert_eq!(instruction_reads(&project), reads);

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_parent_disable_around_a_member_consume_keeps_the_refreshed_body_out() {
    use dim_agent_capabilities::prompt::testing::{
        hold_inheritance_blocked, hold_inheritance_read, hold_turn_fence,
    };

    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let mut other = instruction_updates(&server, 4).await;
    let (project, _user) = files(&root);
    let work = root.join("work");
    let lead = super::members::create_leader(&mut client, &work, None, None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, member) =
        super::members::delegate_default(&mut client, &server, &model, &lead, "consume window")
            .await;
    turn_messages(&mut client, &model, &member, "main", "settle member").await;
    set_project_mode(&mut client, &lead, "off").await;
    std::fs::write(&project, "PROJECT_RULE_CONSUME_WINDOW").unwrap();
    set_project_mode(&mut client, &lead, "auto").await;

    let lead_version =
        client.rpc(GET, json!({"sessionId":lead})).await["result"]["version"].clone();
    let mut consume = hold_inheritance_read(&member, "consume");
    let mut blocked = hold_inheritance_blocked(&member);
    let mut lead_blocked = hold_inheritance_blocked(&lead);
    let mut fence = hold_turn_fence(&member);
    let member_version =
        client.rpc(GET, json!({"sessionId":member})).await["result"]["version"].clone();
    let update = client
        .send(
            UPDATE,
            json!({"sessionId":member,"expectedVersion":member_version,"tools":["agent","late_tool"]}),
        )
        .await;
    settled("the member is consuming its own update", consume.arrived()).await;
    let reads = instruction_reads(&project);
    let disable = other
        .send(
            UPDATE,
            json!({"sessionId":lead,"expectedVersion":lead_version,"projectInstructions":"off"}),
        )
        .await;
    let disable = other.response(disable);
    tokio::pin!(disable);
    let returned = tokio::select! {
        _ = blocked.arrived() => false,
        _ = lead_blocked.arrived() => false,
        _ = fence.arrived() => false,
        result = &mut disable => {
            assert_ok(&result);
            true
        }
    };
    consume.release();
    if !returned {
        assert_ok(&disable.await);
    }
    assert_ok(&client.response(update).await);
    refresh_main(&mut client, &member).await;
    let body = turn_messages(&mut client, &model, &member, "main", "after refresh").await;
    assert!(
        !body.contains("PROJECT_RULE_CONSUME_WINDOW"),
        "a parent disable around the consume still keeps the refreshed body out: {body}"
    );
    assert_eq!(instruction_reads(&project), reads);

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_disable_after_the_turn_read_drops_the_body() {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;

    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let (project, _user) = files(&root);
    let id = create_host(&mut client, &root).await;
    turn_messages(&mut client, &model, &id, "main", "warm").await;
    set_project_mode(&mut client, &id, "off").await;
    std::fs::write(&project, "PROJECT_RULE_AFTER_READ").unwrap();
    set_project_mode(&mut client, &id, "auto").await;

    let mut checked = hold_read_after_check(&id, "turn-adopt-checked:main");
    let submit = client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":"read before off"}),
        )
        .await;
    settled("the turn read the reopened source", checked.arrived()).await;
    set_project_mode(&mut client, &id, "off").await;
    checked.release();
    assert_ok(&client.response(submit).await);
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
            .await,
    );
    let body = last_request_body(&model, &id);
    assert!(
        !body.contains("PROJECT_RULE_AFTER_READ"),
        "a body read before the disable is not written after it: {body}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reopening_a_missing_empty_or_invalid_source_settles_without_extra_reads() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, _user) = files(&root);
    let id = create_host(&mut client, &root).await;
    turn_messages(&mut client, &model, &id, "main", "prime").await;

    std::fs::remove_file(&project).unwrap();
    set_project_mode(&mut client, &id, "off").await;
    set_project_mode(&mut client, &id, "auto").await;
    let reads = instruction_reads(&project);
    let missing = turn_messages(&mut client, &model, &id, "main", "missing").await;
    assert!(rule_revoked(&missing, PROJECT_INSTRUCTIONS), "{missing}");
    assert_eq!(instruction_reads(&project), reads);
    turn_messages(&mut client, &model, &id, "main", "missing settled").await;
    assert_eq!(instruction_reads(&project), reads);

    std::fs::write(&project, "").unwrap();
    set_project_mode(&mut client, &id, "off").await;
    set_project_mode(&mut client, &id, "auto").await;
    let reads = instruction_reads(&project);
    let empty = turn_messages(&mut client, &model, &id, "main", "empty").await;
    assert!(rule_revoked(&empty, PROJECT_INSTRUCTIONS), "{empty}");
    assert_eq!(instruction_reads(&project), reads + 1);
    turn_messages(&mut client, &model, &id, "main", "empty settled").await;
    assert_eq!(instruction_reads(&project), reads + 1);

    std::fs::write(&project, [0xff]).unwrap();
    set_project_mode(&mut client, &id, "off").await;
    set_project_mode(&mut client, &id, "auto").await;
    let reads = instruction_reads(&project);
    let invalid = turn_messages(&mut client, &model, &id, "main", "invalid").await;
    assert!(rule_revoked(&invalid, PROJECT_INSTRUCTIONS), "{invalid}");
    assert_eq!(instruction_reads(&project), reads + 1);
    turn_messages(&mut client, &model, &id, "main", "invalid settled").await;
    assert_eq!(instruction_reads(&project), reads + 1);

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r4_shared_reenable_during_first_preparation_keeps_one_copy() {
    use dim_agent_capabilities::prompt::testing::hold_first_preparation;

    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, user) = files(&root);
    std::fs::remove_file(&project).unwrap();
    std::os::unix::fs::symlink(&user, &project).unwrap();
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    turn_messages(&mut client, &model, &id, "main", "prime").await;
    set_project_mode(&mut client, &id, "off").await;
    let off = turn_messages(&mut client, &model, &id, "main", "project off").await;
    assert!(rule_revoked(&off, PROJECT_INSTRUCTIONS), "{off}");
    refresh_main(&mut client, &id).await;
    assert!(active_instruction_body(&server, &id, USER_INSTRUCTIONS).is_some());
    let reads = (instruction_reads(&project), instruction_reads(&user));
    set_project_mode(&mut client, &id, "auto").await;

    let mut held = hold_first_preparation(&id, "main");
    let before = model.requests.lock().unwrap().len();
    model.retry.store(true, Ordering::SeqCst);
    let submit = client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":"tool:glob {\"pattern\":\"*\"}"}),
        )
        .await;
    settled("turn pinned before first request", held.arrived()).await;
    refresh_main(&mut client, &id).await;
    held.release();
    assert_ok(&client.response(submit).await);
    session.idle("main").await.unwrap();
    let seen: Vec<(bool, bool)> = model.requests.lock().unwrap()[before..]
        .iter()
        .map(|request| {
            let body = serde_json::to_string(&request.messages).unwrap();
            let active = |source| {
                let set = body.rfind(&format!(
                    "<dim-rule source=\\\"{source}\\\" scope=\\\"branch\\\" op=\\\"set\\\">"
                ));
                let revoke = body.rfind(&format!(
                    "<dim-rule source=\\\"{source}\\\" scope=\\\"branch\\\" op=\\\"revoke\\\">"
                ));
                set > revoke
            };
            (active(PROJECT_INSTRUCTIONS), active(USER_INSTRUCTIONS))
        })
        .collect();
    let snapshot = (
        active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS).is_some(),
        active_instruction_body(&server, &id, USER_INSTRUCTIONS).is_some(),
    );
    let after_reads = (instruction_reads(&project), instruction_reads(&user));
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(seen.len(), 3);
    assert!(
        seen.iter().all(|(project, user)| *project && !*user),
        "the latest effective rule is the project copy only: {seen:?}"
    );
    assert_eq!(snapshot, (true, false));
    assert!(after_reads.0 > reads.0);
    assert_eq!(after_reads.1, reads.1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_parent_reenable_reaches_an_unloaded_member() {
    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let (project, _user) = files(&root);
    let work = root.join("work");
    let lead = super::members::create_leader(&mut client, &work, None, None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, member) =
        super::members::delegate_default(&mut client, &server, &model, &lead, "unloaded").await;
    set_project_mode(&mut client, &lead, "off").await;
    server.unload_idle_sessions().await;
    assert!(
        server.agent().unwrap().get_session(&member).is_none(),
        "the member is unloaded before the parent reopens"
    );
    std::fs::write(&project, "PROJECT_RULE_UNLOADED").unwrap();
    set_project_mode(&mut client, &lead, "auto").await;
    let reads = instruction_reads(&project);
    let restored = turn_messages(&mut client, &model, &member, "main", "unloaded reopen").await;
    assert!(restored.contains("PROJECT_RULE_UNLOADED"), "{restored}");
    let after_first = instruction_reads(&project);
    assert!(after_first > reads);
    server.unload_idle_sessions().await;
    let again = turn_messages(&mut client, &model, &member, "main", "unloaded settled").await;
    assert!(again.contains("PROJECT_RULE_UNLOADED"), "{again}");
    assert!(instruction_reads(&project) >= after_first);

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn re_enabling_into_an_environment_switch_still_loads_the_new_directory() {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;

    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, _user) = files(&root);
    std::fs::write(&project, "OLD_DIR_RULE").unwrap();
    let other = root.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let new_project = other.join("AGENTS.md");
    std::fs::write(&new_project, "NEW_DIR_RULE").unwrap();
    let id = create_host(&mut client, &root).await;
    turn_messages(&mut client, &model, &id, "main", "prime").await;
    set_project_mode(&mut client, &id, "off").await;
    set_project_mode(&mut client, &id, "auto").await;
    let mut checked = hold_read_after_check(&id, "turn-adopt-checked:main");
    let mut turn_client = instruction_updates(&server, 4).await;
    let submit = turn_client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":"old directory read"}),
        )
        .await;
    settled("the turn read the old directory", checked.arrived()).await;
    let mut env_client = Client::new_version(&server, false, 4).await;
    let attach = env_client
        .send(
            "session.env.attach",
            json!({"sessionId":id,"target":"local","cwd":other,"makeDefault":true}),
        )
        .await;
    checked.release();
    assert_ok(&turn_client.response(submit).await);
    let session = server.agent().unwrap().get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    assert_ok(&env_client.response(attach).await);
    let next = turn_messages(&mut client, &model, &id, "main", "new directory").await;
    let again = turn_messages(&mut client, &model, &id, "main", "new directory settled").await;
    let active = active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS);
    assert!(
        active
            .as_deref()
            .is_some_and(|body| body.contains("NEW_DIR_RULE")),
        "{active:?}"
    );
    assert!(next.contains("NEW_DIR_RULE"), "{next}");
    assert!(again.contains("NEW_DIR_RULE"), "{again}");
    let new_reads = instruction_reads(&new_project);
    let settled = turn_messages(&mut client, &model, &id, "main", "new directory third").await;
    assert!(settled.contains("NEW_DIR_RULE"), "{settled}");
    assert_eq!(instruction_reads(&new_project), new_reads);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_project_reopen_blocked_user_read_follows_a_new_environment_directory() {
    use dim_agent_capabilities::environment::{SessionEnvironments, wait_for_version_change};
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;

    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, user) = files(&root);
    std::fs::remove_file(&project).unwrap();
    std::os::unix::fs::symlink(&user, &project).unwrap();
    std::fs::write(&user, "USER_IN_OLD_HOME").unwrap();
    let other = root.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let new_project = other.join("AGENTS.md");
    std::fs::write(&new_project, "NEW_DIR_PROJECT").unwrap();
    let id = create_host(&mut client, &root).await;
    turn_messages(&mut client, &model, &id, "main", "prime").await;
    set_project_mode(&mut client, &id, "off").await;
    set_project_mode(&mut client, &id, "auto").await;
    let mut checked = hold_read_after_check(&id, "turn-adopt-checked:main");
    let mut turn_client = instruction_updates(&server, 4).await;
    let submit = turn_client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":"old shared directory read"}),
        )
        .await;
    settled(
        "the project reopen read the old directory",
        checked.arrived(),
    )
    .await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let environments = session
        .session_service::<SessionEnvironments>()
        .expect("the session environments");
    let before = environments.get().version;
    let mut env_client = Client::new_version(&server, false, 4).await;
    let attach = env_client
        .send(
            "session.env.attach",
            json!({"sessionId":id,"target":"local","cwd":other,"makeDefault":true}),
        )
        .await;
    wait_for_version_change(&environments, before).await;
    checked.release();
    assert_ok(&turn_client.response(submit).await);
    session.idle("main").await.unwrap();
    assert_ok(&env_client.response(attach).await);
    let body = turn_messages(&mut client, &model, &id, "main", "new directory").await;
    let active = (
        active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS),
        active_instruction_body(&server, &id, USER_INSTRUCTIONS),
    );
    server.shutdown();
    server.join().await.unwrap();
    assert!(body.contains("NEW_DIR_PROJECT"), "{body}");
    assert!(body.contains("USER_IN_OLD_HOME"), "{body}");
    assert!(
        active
            .0
            .as_deref()
            .is_some_and(|body| body.contains("NEW_DIR_PROJECT")),
        "{active:?}"
    );
    assert!(
        active
            .1
            .as_deref()
            .is_some_and(|body| body.contains("USER_IN_OLD_HOME")),
        "{active:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reopening_again_after_turn_start_defers_the_later_generation() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let mut updates = instruction_updates(&server, 4).await;
    let (project, _) = files(&root);
    let id =
        super::members::create_leader(&mut client, &root.join("work"), Some("off"), None).await;
    turn_messages(&mut client, &model, &id, "main", "warm").await;
    set_project_mode(&mut updates, &id, "auto").await;
    let mut held = hold_first_preparation(&id, "main");
    let submit = client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":"first generation"}),
        )
        .await;
    settled("turn pinned", held.arrived()).await;
    set_project_mode(&mut updates, &id, "off").await;
    std::fs::write(&project, "LATER_GENERATION_ONLY").unwrap();
    set_project_mode(&mut updates, &id, "auto").await;
    held.release();
    assert_ok(&client.response(submit).await);
    server
        .agent()
        .unwrap()
        .get_session(&id)
        .unwrap()
        .idle("main")
        .await
        .unwrap();
    let first = last_request_body(&model, &id);
    let next = turn_messages(&mut client, &model, &id, "main", "next generation").await;
    server.shutdown();
    server.join().await.unwrap();
    assert!(!first.contains("LATER_GENERATION_ONLY"), "{first}");
    assert!(next.contains("LATER_GENERATION_ONLY"), "{next}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn binding_restart_preserves_a_pending_reopen() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, _) = files(&root);
    let id = create_host(&mut client, &root).await;
    set_project_mode(&mut client, &id, "off").await;
    turn_messages(&mut client, &model, &id, "main", "settled off").await;
    assert!(active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS).is_none());
    std::fs::write(&project, "REOPEN_BEFORE_BINDING_RESTART").unwrap();
    set_project_mode(&mut client, &id, "auto").await;
    restart_binding(&server, &id).await;
    let next = turn_messages(&mut client, &model, &id, "main", "after restart").await;
    server.shutdown();
    server.join().await.unwrap();
    assert!(next.contains("REOPEN_BEFORE_BINDING_RESTART"), "{next}");
}

async fn restart_binding(server: &RunningServer, id: &str) {
    use dim_agent_capabilities::agent_loop::AgentLoop;
    use rutis::host::CtxHost;

    let session = server.agent().unwrap().get_session(id).unwrap();
    let line = session.line("main").unwrap();
    let old = line.service::<AgentLoop>().unwrap();
    let part = line
        .diagnostics()
        .plugins
        .into_iter()
        .find(|part| part.name == "ToolBinding")
        .unwrap()
        .id;
    let view = server.root().view(part).unwrap();
    settled("binding restarted", view.restart()).await.unwrap();
    settled("the new loop is ready", async {
        loop {
            if let Ok(fresh) = line.service::<AgentLoop>()
                && !Arc::ptr_eq(&fresh, &old)
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn binding_restart_preserves_a_pending_parent_disable() {
    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let _ = files(&root);
    let leader = super::members::create_leader(&mut client, &root.join("work"), None, None).await;
    turn_messages(&mut client, &model, &leader, "main", "warm").await;
    let (_, member) =
        super::members::delegate_default(&mut client, &server, &model, &leader, "member").await;
    let version = client.rpc(GET, json!({"sessionId":member})).await["result"]["version"].clone();
    assert_ok(
        &client
            .rpc(
                UPDATE,
                json!({"sessionId":member,"expectedVersion":version,"tools":["agent","late_tool"]}),
            )
            .await,
    );
    turn_messages(&mut client, &model, &member, "main", "settle tools").await;
    assert!(active_instruction_body(&server, &member, PROJECT_INSTRUCTIONS).is_some());
    set_project_mode(&mut client, &leader, "off").await;
    restart_binding(&server, &member).await;
    assert_eq!(
        super::members::effective(&mut client, &member).await.0,
        "off"
    );
    let next = turn_messages(&mut client, &model, &member, "main", "after restart").await;
    let active = active_instruction_body(&server, &member, PROJECT_INSTRUCTIONS);
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(active, None, "{next}");
    assert!(rule_revoked(&next, PROJECT_INSTRUCTIONS), "{next}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn member_revokes_an_idle_refresh_between_two_parent_disables() {
    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let (project, _) = files(&root);
    let leader = super::members::create_leader(&mut client, &root.join("work"), None, None).await;
    turn_messages(&mut client, &model, &leader, "main", "warm").await;
    let (_, member) =
        super::members::delegate_default(&mut client, &server, &model, &leader, "member").await;
    set_project_mode(&mut client, &leader, "off").await;
    turn_messages(&mut client, &model, &member, "main", "first disable").await;
    assert!(active_instruction_body(&server, &member, PROJECT_INSTRUCTIONS).is_none());
    std::fs::write(&project, "MEMBER_IN_BETWEEN").unwrap();
    set_project_mode(&mut client, &leader, "auto").await;
    refresh_main(&mut client, &member).await;
    assert!(
        active_instruction_body(&server, &member, PROJECT_INSTRUCTIONS)
            .is_some_and(|text| text.contains("MEMBER_IN_BETWEEN"))
    );
    set_project_mode(&mut client, &leader, "off").await;
    assert_eq!(
        super::members::effective(&mut client, &member).await.0,
        "off"
    );
    let body = turn_messages(&mut client, &model, &member, "main", "second disable").await;
    let active = active_instruction_body(&server, &member, PROJECT_INSTRUCTIONS);
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(active, None, "{body}");
    if let Some((_, tail)) = body.rsplit_once("MEMBER_IN_BETWEEN") {
        assert!(rule_revoked(tail, PROJECT_INSTRUCTIONS), "{body}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stale_read_still_writes_the_tool_change_from_the_same_update() {
    use dim_agent_capabilities::prompt::testing::hold_publish_selected;

    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let (project, _user) = files(&root);
    let id = create_host(&mut client, &root).await;
    turn_messages(&mut client, &model, &id, "main", "warm").await;
    set_project_mode(&mut client, &id, "off").await;
    std::fs::write(&project, "PROJECT_RULE_STALE_TOOLS").unwrap();
    let version = client.rpc(GET, json!({"sessionId":id})).await["result"]["version"].clone();
    assert_ok(
        &client
            .rpc(
                UPDATE,
                json!({
                    "sessionId":id,"expectedVersion":version,
                    "projectInstructions":"auto","tools":["glob","read"]
                }),
            )
            .await,
    );

    let mut selected = hold_publish_selected(&id, "main");
    let before = model.requests.lock().unwrap().len();
    let submit = client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":"stale read"}),
        )
        .await;
    settled("the turn selected its publish changes", selected.arrived()).await;
    set_project_mode(&mut client, &id, "off").await;
    selected.release();
    assert_ok(&client.response(submit).await);
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
            .await,
    );
    {
        let requests = model.requests.lock().unwrap();
        let turn = &requests[before..];
        assert_eq!(turn.len(), 1, "the stale turn is not retried");
        assert!(!turn.is_empty(), "the stale turn still calls the model");
        for request in turn {
            let mut tools: Vec<_> = request
                .tools
                .as_ref()
                .map(|tools| tools.iter().map(|tool| tool.name.clone()).collect())
                .unwrap_or_default();
            tools.sort();
            assert_eq!(
                tools,
                ["glob", "read"],
                "the tool change from the same update applies to every request of this turn"
            );
            let body = serde_json::to_string(&request.messages).unwrap();
            assert!(
                !body.contains("PROJECT_RULE_STALE_TOOLS"),
                "the stale instruction body is dropped: {body}"
            );
        }
    }

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_shared_user_refresh_rechecked_before_write_drops_when_project_reopens() {
    use dim_agent_capabilities::prompt::testing::{hold_first_preparation, hold_read_after_check};

    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product_with_poll(&root, Duration::from_secs(2)).await;
    let (project, user) = files(&root);
    std::fs::remove_file(&project).unwrap();
    std::os::unix::fs::symlink(&user, &project).unwrap();
    let id = create_host(&mut client, &root).await;
    turn_messages(&mut client, &model, &id, "main", "warm").await;
    set_project_mode(&mut client, &id, "off").await;
    refresh_main(&mut client, &id).await;
    assert!(active_instruction_body(&server, &id, USER_INSTRUCTIONS).is_some());

    let mut ready = hold_read_after_check(&id, "r6-refresh");
    let mut done = hold_read_after_check(&id, "periodic-done:main");
    std::fs::write(&user, "POLL_BEFORE_REOPEN").unwrap();
    settled("old user poll passed its checks", ready.arrived()).await;
    std::fs::write(&user, "NEW_PROJECT_BODY").unwrap();
    set_project_mode(&mut client, &id, "auto").await;
    let mut preparation = hold_first_preparation(&id, "main");
    let submit = client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":"after reopen"}),
        )
        .await;
    settled("turn claimed its inputs", preparation.arrived()).await;
    ready.release();
    settled("old user poll reached its write", done.arrived()).await;
    preparation.release();
    assert_ok(&client.response(submit).await);
    server
        .agent()
        .unwrap()
        .get_session(&id)
        .unwrap()
        .idle("main")
        .await
        .unwrap();
    let first = last_request_body(&model, &id);
    assert!(first.contains("NEW_PROJECT_BODY"), "{first}");
    assert!(!first.contains("POLL_BEFORE_REOPEN"), "{first}");
    assert!(active_instruction_body(&server, &id, USER_INSTRUCTIONS).is_none());
    let next = turn_messages(&mut client, &model, &id, "main", "after stale poll").await;
    assert!(!next.contains("POLL_BEFORE_REOPEN"), "{next}");
    let version = client.rpc(GET, json!({"sessionId":id})).await["result"]["version"].clone();
    let off = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,
                   "projectInstructions":"off","userInstructions":"off"}),
        )
        .await;
    assert_ok(&off);
    let after = turn_messages(&mut client, &model, &id, "main", "both disabled").await;
    done.release();
    server.shutdown();
    server.join().await.unwrap();
    if let Some((_, tail)) = after.rsplit_once("POLL_BEFORE_REOPEN") {
        assert!(rule_revoked(tail, USER_INSTRUCTIONS), "{after}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_project_reopen_orders_a_shared_user_poll() {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;

    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product_with_poll(&root, Duration::from_secs(2)).await;
    let (project, user) = files(&root);
    std::fs::remove_file(&project).unwrap();
    std::os::unix::fs::symlink(&user, &project).unwrap();
    let id =
        super::members::create_leader(&mut client, &root.join("work"), Some("off"), None).await;
    turn_messages(&mut client, &model, &id, "main", "warm").await;
    assert!(active_instruction_body(&server, &id, USER_INSTRUCTIONS).is_some());
    let mut ready = hold_read_after_check(&id, "periodic-ready:main");
    let mut done = hold_read_after_check(&id, "periodic-done:main");
    std::fs::write(&user, "OLDER_USER_POLL").unwrap();
    settled("old user result ready", ready.arrived()).await;
    std::fs::write(&user, "CURRENT_PROJECT_BODY").unwrap();
    set_project_mode(&mut client, &id, "auto").await;
    let first = turn_messages(&mut client, &model, &id, "main", "reopen project").await;
    assert!(first.contains("CURRENT_PROJECT_BODY"), "{first}");
    assert!(active_instruction_body(&server, &id, USER_INSTRUCTIONS).is_none());
    ready.release();
    settled("old user result processed", done.arrived()).await;
    let stale = active_instruction_body(&server, &id, USER_INSTRUCTIONS);
    let next = turn_messages(&mut client, &model, &id, "main", "after poll").await;
    done.release();
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(stale, None, "{next}");
    assert!(!next.contains("OLDER_USER_POLL"), "{next}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn user_poll_started_before_paths_merge_cannot_override_reopened_project() {
    user_poll_across_a_merged_path_reopen(false).await;
    user_poll_across_a_merged_path_reopen(true).await;
}

async fn user_poll_across_a_merged_path_reopen(release_during_preparation: bool) {
    use dim_agent_capabilities::prompt::testing::{hold_first_preparation, hold_read_after_check};

    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product_with_poll(&root, Duration::from_secs(2)).await;
    let (project, user) = files(&root);
    std::fs::write(&user, "USER_A_BODY").unwrap();
    let id =
        super::members::create_leader(&mut client, &root.join("work"), Some("off"), None).await;
    let warm = turn_messages(&mut client, &model, &id, "main", "warm").await;
    assert!(warm.contains("USER_A_BODY"), "{warm}");
    let mut ready = hold_read_after_check(&id, "periodic-ready:main");
    let mut done = hold_read_after_check(&id, "periodic-done:main");
    std::fs::write(&user, "STALE_BEFORE_MERGE").unwrap();
    settled("the old user poll passed its checks", ready.arrived()).await;
    std::fs::remove_file(&project).unwrap();
    std::os::unix::fs::symlink(&user, &project).unwrap();
    std::fs::write(&user, "MERGED_PROJECT_C").unwrap();
    set_project_mode(&mut client, &id, "auto").await;
    let first = if release_during_preparation {
        let mut preparation = hold_first_preparation(&id, "main");
        let submit = client
            .send(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"merged reopen"}),
            )
            .await;
        settled("the turn claimed its inputs", preparation.arrived()).await;
        ready.release();
        settled("the old user poll reached its write", done.arrived()).await;
        preparation.release();
        assert_ok(&client.response(submit).await);
        None
    } else {
        let first = turn_messages(&mut client, &model, &id, "main", "merged reopen").await;
        ready.release();
        settled("the old user poll reached its write", done.arrived()).await;
        Some(first)
    };
    let session = server.agent().unwrap().get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    let first = first.unwrap_or_else(|| last_request_body(&model, &id));
    let stale = active_instruction_body(&server, &id, USER_INSTRUCTIONS);
    if release_during_preparation {
        let version = client.rpc(GET, json!({"sessionId":id})).await["result"]["version"].clone();
        let off = client
            .rpc(
                UPDATE,
                json!({"sessionId":id,"expectedVersion":version,
                       "projectInstructions":"off","userInstructions":"off"}),
            )
            .await;
        assert_ok(&off);
        let cleared = turn_messages(&mut client, &model, &id, "main", "both disabled").await;
        assert!(!cleared.contains("STALE_BEFORE_MERGE"), "{cleared}");
    }
    let next = turn_messages(&mut client, &model, &id, "main", "after merged poll").await;
    done.release();
    server.shutdown();
    server.join().await.unwrap();
    assert!(first.contains("MERGED_PROJECT_C"), "{first}");
    assert!(!first.contains("STALE_BEFORE_MERGE"), "{first}");
    assert_eq!(stale, None);
    assert!(!next.contains("STALE_BEFORE_MERGE"), "{next}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shared_user_poll_cannot_return_after_project_reopens_settles_and_disables_again() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let SharedUserPoll {
        server,
        mut client,
        model,
        id,
        user,
        mut ready,
        mut done,
        ..
    } = shared_user_poll(&root).await;
    std::fs::write(&user, "ANCIENT_POLL_V1").unwrap();
    settled("the old user poll passed its checks", ready.arrived()).await;
    std::fs::write(&user, "REOPENED_V2").unwrap();
    set_project_mode(&mut client, &id, "auto").await;
    let reopened = turn_messages(&mut client, &model, &id, "main", "reopen").await;
    assert!(reopened.contains("REOPENED_V2"), "{reopened}");
    assert_eq!(
        active_instruction_body(&server, &id, USER_INSTRUCTIONS),
        None
    );
    std::fs::write(&user, "").unwrap();
    set_project_mode(&mut client, &id, "off").await;
    let disabled = turn_messages(&mut client, &model, &id, "main", "disable again").await;
    assert!(rule_revoked(&disabled, PROJECT_INSTRUCTIONS), "{disabled}");
    assert_eq!(
        active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS),
        None
    );
    assert_eq!(
        active_instruction_body(&server, &id, USER_INSTRUCTIONS),
        None
    );
    ready.release();
    settled("the old user poll processed", done.arrived()).await;
    let stale = active_instruction_body(&server, &id, USER_INSTRUCTIONS);
    let next = turn_messages(&mut client, &model, &id, "main", "after stale poll").await;
    done.release();
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(stale, None);
    assert!(!next.contains("ANCIENT_POLL_V1"), "{next}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_project_reopen_while_busy_keeps_the_shared_user_copy_for_the_turn() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let SharedUserPoll {
        server,
        mut client,
        model,
        id,
        ready,
        done,
        ..
    } = shared_user_poll(&root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let before = model.requests.lock().unwrap().len();
    r3_busy(&mut client, &model, &id, "tool:glob {\"pattern\":\"*\"}").await;
    set_project_mode(&mut client, &id, "auto").await;
    refresh_main(&mut client, &id).await;
    let during = (
        active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS),
        active_instruction_body(&server, &id, USER_INSTRUCTIONS),
    );
    model.release.notify_one();
    session.idle("main").await.unwrap();
    let continuation = {
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), before + 2);
        serde_json::to_string(&requests[before + 1].messages).unwrap()
    };
    assert_eq!(during.0, None, "{during:?}");
    assert!(
        during
            .1
            .as_deref()
            .is_some_and(|body| body.contains("USER_RULE_2986")),
        "{during:?}"
    );
    assert!(
        !rule_revoked(&continuation, USER_INSTRUCTIONS),
        "{continuation}"
    );
    assert!(continuation.contains("USER_RULE_2986"), "{continuation}");
    let next = turn_messages(&mut client, &model, &id, "main", "after reopen").await;
    assert!(next.contains("# Project instructions"), "{next}");
    assert!(rule_revoked(&next, USER_INSTRUCTIONS), "{next}");
    assert_eq!(
        active_instruction_body(&server, &id, USER_INSTRUCTIONS),
        None
    );
    assert!(active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS).is_some());
    ready.release();
    done.release();
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_user_poll_started_while_the_project_was_off_is_re_read_at_the_next_turn() {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;

    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product_with_poll(&root, Duration::from_secs(2)).await;
    let (project, user) = files(&root);
    assert_ne!(project, user);
    let id = create_host(&mut client, &root).await;
    turn_messages(&mut client, &model, &id, "main", "warm").await;
    set_project_mode(&mut client, &id, "off").await;
    let off = turn_messages(&mut client, &model, &id, "main", "project off").await;
    assert!(rule_revoked(&off, PROJECT_INSTRUCTIONS), "{off}");
    let mut ready = hold_read_after_check(&id, "periodic-ready:main");
    let mut done = hold_read_after_check(&id, "periodic-done:main");
    std::fs::write(&user, "POLL_WHILE_OFF").unwrap();
    settled("the user poll passed its checks", ready.arrived()).await;
    set_project_mode(&mut client, &id, "auto").await;
    ready.release();
    settled("the user poll reached its write", done.arrived()).await;
    let stale = active_instruction_body(&server, &id, USER_INSTRUCTIONS);
    let next = turn_messages(&mut client, &model, &id, "main", "after reopen").await;
    let reread = active_instruction_body(&server, &id, USER_INSTRUCTIONS);
    done.release();
    server.shutdown();
    server.join().await.unwrap();
    assert!(
        stale
            .as_deref()
            .is_none_or(|body| !body.contains("POLL_WHILE_OFF")),
        "{stale:?}"
    );
    assert!(next.contains("POLL_WHILE_OFF"), "{next}");
    assert!(
        reread
            .as_deref()
            .is_some_and(|body| body.contains("POLL_WHILE_OFF")),
        "{reread:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn env_attach_during_first_preparation_of_project_reopen_loads_independent_user() {
    use dim_agent_capabilities::prompt::testing::hold_first_preparation;

    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (_, user) = shared_project(&root);
    std::fs::write(&user, "HOME_USER_V1").unwrap();
    let other = root.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let new_project = other.join("AGENTS.md");
    std::fs::write(&new_project, "OTHER_PROJECT_BODY").unwrap();
    let id = create_host(&mut client, &root).await;
    let warm = turn_messages(&mut client, &model, &id, "main", "prime").await;
    assert!(warm.contains("HOME_USER_V1"), "{warm}");
    assert_eq!(
        active_instruction_body(&server, &id, USER_INSTRUCTIONS),
        None
    );
    set_project_mode(&mut client, &id, "off").await;
    let off = turn_messages(&mut client, &model, &id, "main", "project off").await;
    assert!(rule_revoked(&off, PROJECT_INSTRUCTIONS), "{off}");
    assert_eq!(
        active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS),
        None
    );
    assert_eq!(
        active_instruction_body(&server, &id, USER_INSTRUCTIONS),
        None
    );
    set_project_mode(&mut client, &id, "auto").await;
    let mut preparation = hold_first_preparation(&id, "main");
    let submit = client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":"reopen into a new directory"}),
        )
        .await;
    settled("the turn claimed its inputs", preparation.arrived()).await;
    let mut env_client = Client::new_version(&server, false, 4).await;
    let attach = env_client
        .rpc(
            "session.env.attach",
            json!({"sessionId":id,"target":"local","cwd":other,"makeDefault":true}),
        )
        .await;
    assert_ok(&attach);
    std::fs::write(&user, "HOME_USER_V2").unwrap();
    preparation.release();
    assert_ok(&client.response(submit).await);
    let session = server.agent().unwrap().get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    let first = last_request_body(&model, &id);
    let active = (
        active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS),
        active_instruction_body(&server, &id, USER_INSTRUCTIONS),
    );
    server.shutdown();
    server.join().await.unwrap();
    assert!(first.contains("OTHER_PROJECT_BODY"), "{first}");
    let user_set =
        format!(r#"<dim-rule source=\"{USER_INSTRUCTIONS}\" scope=\"branch\" op=\"set\">"#);
    assert!(first.contains("HOME_USER_V2"), "{first}");
    assert_eq!(first.matches(&user_set).count(), 1, "{first}");
    assert!(
        active
            .0
            .as_deref()
            .is_some_and(|body| body.contains("OTHER_PROJECT_BODY")),
        "{active:?}"
    );
    assert!(
        active
            .1
            .as_deref()
            .is_some_and(|body| body.contains("HOME_USER_V2")),
        "{active:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reopening_both_sources_on_a_shared_path_revokes_the_user_copy_once() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    shared_project(&root);
    let id =
        super::members::create_leader(&mut client, &root.join("work"), Some("off"), Some("off"))
            .await;
    let version = client.rpc(GET, json!({"sessionId":id})).await["result"]["version"].clone();
    let user_on = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,"userInstructions":"auto"}),
        )
        .await;
    assert_ok(&user_on);
    refresh_main(&mut client, &id).await;
    assert!(active_instruction_body(&server, &id, USER_INSTRUCTIONS).is_some());
    let version = client.rpc(GET, json!({"sessionId":id})).await["result"]["version"].clone();
    let project_on = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,"projectInstructions":"auto"}),
        )
        .await;
    assert_ok(&project_on);
    let body = turn_messages(&mut client, &model, &id, "main", "both reopened").await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let events = chain_events(&session, "main", ..).await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
    let marker =
        format!(r#"<dim-rule source=\"{USER_INSTRUCTIONS}\" scope=\"branch\" op=\"revoke\">"#);
    assert!(body.contains("USER_RULE_2986"), "{body}");
    assert_eq!(body.matches(&marker).count(), 1, "{body}");
    assert_eq!(instruction_revokes(&events, USER_INSTRUCTIONS), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_child_reopen_survives_root_publication_before_consumption() {
    use dim_agent_capabilities::prompt::testing::{hold_inheritance_read, hold_publish_selected};

    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let mut updates = instruction_updates(&server, 4).await;
    let (project, _) = files(&root);
    let id = create_host_with(&mut client, &root, &["glob", "branch"]).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    turn_messages(&mut client, &model, &id, "main", "warm").await;
    let main = session.line("main").unwrap();
    let branch = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":main.sequence(),"prompt":"child"}),
        )
        .await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    set_project_mode(&mut updates, &id, "off").await;
    let off = turn_messages(&mut client, &model, &id, child, "settle off").await;
    assert!(rule_revoked(&off, PROJECT_INSTRUCTIONS), "{off}");
    std::fs::write(&project, "PUBLISHED_REOPEN_CHILD").unwrap();
    let before = updates.rpc(GET, json!({"sessionId":id})).await;
    assert_ok(&before);
    let mut paused = hold_inheritance_read(&id, "root-publication-before-consume");
    let mut selected = hold_publish_selected(&id, child);
    let change = updates
        .send(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":before["result"]["version"],
                   "projectInstructions":"auto","appendSystemPrompt":"NEW_ROOT_APPEND"}),
        )
        .await;
    settled(
        "published without dispatching to HostConfig",
        paused.arrived(),
    )
    .await;
    let submit = client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":child,"text":"during root dispatch"}),
        )
        .await;
    settled("the child collected its changes", selected.arrived()).await;
    paused.release();
    assert_ok(&updates.response(change).await);
    selected.release();
    assert_ok(&client.response(submit).await);
    session.idle(child).await.unwrap();
    let first = {
        let requests = model.requests.lock().unwrap();
        let request = requests.last().unwrap();
        assert!(
            serde_json::to_string(&request.system)
                .unwrap()
                .contains("NEW_ROOT_APPEND")
        );
        serde_json::to_string(&request.messages).unwrap()
    };
    let after = turn_messages(&mut client, &model, &id, child, "after acknowledged reopen").await;
    server.shutdown();
    server.join().await.unwrap();
    assert!(after.contains("PUBLISHED_REOPEN_CHILD"), "{after}");
    assert!(first.contains("PUBLISHED_REOPEN_CHILD"), "{first}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_user_poll_delivered_after_a_revoke_does_not_restore_the_rule() {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;

    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product_with_poll(&root, Duration::from_secs(2)).await;
    let (project, user) = files(&root);
    std::fs::remove_file(&project).unwrap();
    std::os::unix::fs::symlink(&user, &project).unwrap();
    let id =
        super::members::create_leader(&mut client, &root.join("work"), Some("off"), None).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let warm = turn_messages(&mut client, &model, &id, "main", "warm").await;
    assert!(warm.contains("USER_RULE_2986"), "{warm}");
    let mut ready = hold_read_after_check(&id, "periodic-ready:main");
    let mut done = hold_read_after_check(&id, "periodic-done:main");
    std::fs::write(&user, "POLL_BEFORE_PROJECT").unwrap();
    settled("old user result ready", ready.arrived()).await;
    std::fs::write(&user, "NEW_PROJECT_VERSION").unwrap();
    set_project_mode(&mut client, &id, "auto").await;
    let mut preparation = hold_first_preparation(&id, "main");
    let submit = client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":"first after reopen"}),
        )
        .await;
    settled("turn has already claimed its inputs", preparation.arrived()).await;
    ready.release();
    settled("old poll handled before project adoption", done.arrived()).await;
    preparation.release();
    assert_ok(&client.response(submit).await);
    session.idle("main").await.unwrap();
    let first =
        serde_json::to_string(&model.requests.lock().unwrap().last().unwrap().messages).unwrap();
    assert!(first.contains("NEW_PROJECT_VERSION"), "{first}");
    assert!(!first.contains("POLL_BEFORE_PROJECT"), "{first}");
    assert!(active_instruction_body(&server, &id, USER_INSTRUCTIONS).is_none());
    let version = client.rpc(GET, json!({"sessionId":id})).await["result"]["version"].clone();
    let off = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,
                   "projectInstructions":"off","userInstructions":"off"}),
        )
        .await;
    assert_ok(&off);
    let after = turn_messages(&mut client, &model, &id, "main", "both disabled").await;
    done.release();
    server.shutdown();
    server.join().await.unwrap();
    if let Some((_, tail)) = after.rsplit_once("POLL_BEFORE_PROJECT") {
        assert!(rule_revoked(tail, USER_INSTRUCTIONS), "{after}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reselecting_a_shared_project_after_user_cancel_keeps_one_copy() {
    use dim_agent_capabilities::prompt::testing::hold_publish_selected;

    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let mut updates = instruction_updates(&server, 4).await;
    let (project, user) = files(&root);
    std::fs::remove_file(&project).unwrap();
    std::os::unix::fs::symlink(&user, &project).unwrap();
    let id =
        super::members::create_leader(&mut client, &root.join("work"), Some("off"), None).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let warm = turn_messages(&mut client, &model, &id, "main", "user only").await;
    assert!(warm.contains("USER_RULE_2986"), "{warm}");
    assert!(active_instruction_body(&server, &id, USER_INSTRUCTIONS).is_some());
    let disabled = r3_mode(&mut updates, &id, "userInstructions", "off").await;
    std::fs::write(&user, "BOTH_REOPENED_BODY").unwrap();
    let result = updates
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":disabled["version"],
                   "projectInstructions":"auto","userInstructions":"auto"}),
        )
        .await;
    assert_ok(&result);
    let mut selected = hold_publish_selected(&id, "main");
    let submit = client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":"reopen both"}),
        )
        .await;
    settled("picked project and user changes", selected.arrived()).await;
    r3_mode(&mut updates, &id, "userInstructions", "off").await;
    selected.release();
    assert_ok(&client.response(submit).await);
    session.idle("main").await.unwrap();
    let body =
        serde_json::to_string(&model.requests.lock().unwrap().last().unwrap().messages).unwrap();
    let previous = active_instruction_body(&server, &id, USER_INSTRUCTIONS);
    server.shutdown();
    server.join().await.unwrap();
    assert!(body.contains("BOTH_REOPENED_BODY"), "{body}");
    assert!(rule_revoked(&body, USER_INSTRUCTIONS), "{body}");
    assert_eq!(previous, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pending_disable_fences_the_child_before_acknowledgement() {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;
    use dim_app_server::storage::timeline_testing::hold_publication;

    let (tx, rx) = std::sync::mpsc::channel();
    let gate = Arc::new(WriteOrderGate {
        main_branch: false,
        marker: "CHILD_WRITE_AFTER_DISABLE_ACK",
        entered: tokio::sync::Notify::new(),
        release: std::sync::Mutex::new(Some(rx)),
    });
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product_with_write_gate(gate.clone(), &root).await;
    let mut updates = instruction_updates(&server, 4).await;
    let (project, _) = files(&root);
    let id = create_host_with(&mut client, &root, &["branch", "glob"]).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    turn_messages(&mut client, &model, &id, "main", "warm").await;
    let at = session.line("main").unwrap().sequence();
    let branch = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":at,"prompt":"child"}),
        )
        .await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    let version = updates.rpc(GET, json!({"sessionId":id})).await["result"]["version"].clone();
    std::fs::write(&project, gate.marker).unwrap();
    let mut checked = hold_read_after_check(&id, "r6-refresh");
    let refresh = client
        .send(
            "session.prompt.refresh",
            json!({"sessionId":id,"branchId":child}),
        )
        .await;
    settled("child refresh selected the new body", checked.arrived()).await;
    let mut publication = hold_publication(&id, "main", "host-config/updated");
    let disable = updates
        .send(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,"projectInstructions":"off"}),
        )
        .await;
    settled("disable queued but not published", publication.arrived()).await;
    checked.release();
    let reply = client.response(refresh);
    tokio::pin!(reply);
    let early = settled("child either skips the body or enters commit", async {
        tokio::select! {
            result = &mut reply => Some(result),
            _ = gate.entered.notified() => None,
        }
    })
    .await;
    publication.release();
    let disabled = settled("root consumes its own disable", updates.response(disable)).await;
    assert_ok(&disabled);
    assert_eq!(disabled["result"]["projectInstructions"], "off");
    if let Some(result) = early {
        assert_ok(&result);
    } else {
        tx.send(()).unwrap();
        assert_ok(&reply.await);
    }
    let snapshot = session
        .line(child)
        .unwrap()
        .get::<PromptSnapshot>()
        .unwrap();
    server.shutdown();
    server.join().await.unwrap();
    assert!(
        !snapshot
            .entries
            .values()
            .any(|entry| entry.body.contains(gate.marker)),
        "child allocated a new instruction body after off succeeded"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_child_opened_during_parent_reenable_observes_the_new_rules() {
    use dim_agent_capabilities::prompt::testing::{hold_inheritance_read, hold_read_after_check};

    let home = private_temp_dir("dm-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product(&root, None).await;
    let mut client = instruction_updates(&server, 4).await;
    let (project, _user) = files(&root);
    let work = root.join("work");
    let lead = super::members::create_leader(&mut client, &work, None, None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, follow) =
        super::members::delegate_default(&mut client, &server, &model, &lead, "follow").await;
    let version = client.rpc(GET, json!({"sessionId":follow})).await["result"]["version"].clone();
    assert_ok(
        &client
            .rpc(
                UPDATE,
                json!({"sessionId":follow,"expectedVersion":version,"tools":["agent","branch"]}),
            )
            .await,
    );
    turn_messages(&mut client, &model, &follow, "main", "settle follow tools").await;

    set_project_mode(&mut client, &lead, "off").await;
    let off = turn_messages(&mut client, &model, &follow, "main", "remove the rule").await;
    assert!(rule_revoked(&off, PROJECT_INSTRUCTIONS), "{off}");
    let session = server.agent().unwrap().get_session(&follow).unwrap();
    let cut = session.line("main").unwrap().sequence();
    std::fs::write(&project, "REOPEN_CHILD_RULE").unwrap();

    let mut updates = instruction_updates(&server, 4).await;
    let version = updates.rpc(GET, json!({"sessionId":lead})).await["result"]["version"].clone();
    let mut paused = hold_inheritance_read(&follow, "parent-seed-before-token-refresh");
    let mut opening = hold_read_after_check(&follow, "open-publish");
    let change = updates
        .send(
            UPDATE,
            json!({"sessionId":lead,"expectedVersion":version,"projectInstructions":"auto"}),
        )
        .await;
    settled("the member inherited the new generation", paused.arrived()).await;
    let pending = client
        .send(
            "session.branch_create",
            json!({"sessionId":follow,"parentBranchId":"main","at":cut,"prompt":"child"}),
        )
        .await;
    settled("the child selected its initial prompt", opening.arrived()).await;
    paused.release();
    assert_ok(&updates.response(change).await);
    opening.release();
    let branch = client.response(pending).await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    let next = turn_messages(&mut client, &model, &follow, child, "after reopen").await;
    server.shutdown();
    server.join().await.unwrap();
    assert!(next.contains("REOPEN_CHILD_RULE"), "{next}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_poll_reading_an_independent_user_file_after_project_reenable_is_delivered() {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;

    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product_with_poll(&root, Duration::from_secs(2)).await;
    let (_, user) = files(&root);
    let id =
        super::members::create_leader(&mut client, &root.join("work"), Some("off"), None).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let warm = turn_messages(&mut client, &model, &id, "main", "warm").await;
    assert!(warm.contains("USER_RULE_2986"), "{warm}");
    set_project_mode(&mut client, &id, "auto").await;
    let mut preparation = hold_first_preparation(&id, "main");
    let submit = client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":"first after reopen"}),
        )
        .await;
    settled("turn has already claimed its inputs", preparation.arrived()).await;
    let mut done = hold_read_after_check(&id, "periodic-done:main");
    let reads = instruction_reads(&user);
    std::fs::write(&user, "INDEPENDENT_POLL_NEW").unwrap();
    settled("the poll processed the independent edit", done.arrived()).await;
    assert!(instruction_reads(&user) > reads);
    preparation.release();
    assert_ok(&client.response(submit).await);
    session.idle("main").await.unwrap();
    let first = last_request_body(&model, &id);
    let next = turn_messages(&mut client, &model, &id, "main", "before another poll").await;
    done.release();
    server.shutdown();
    server.join().await.unwrap();
    assert!(
        first.contains("INDEPENDENT_POLL_NEW") && next.contains("INDEPENDENT_POLL_NEW"),
        "first={first} next={next}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stopping_after_env_attach_preserves_the_deferred_user_read() {
    use dim_agent_capabilities::prompt::testing::hold_first_preparation;

    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, user) = files(&root);
    std::fs::remove_file(&project).unwrap();
    std::os::unix::fs::symlink(&user, &project).unwrap();
    std::fs::write(&user, "HOME_USER_V1").unwrap();
    let other = root.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let new_project = other.join("AGENTS.md");
    std::fs::write(&new_project, "OTHER_PROJECT_BODY").unwrap();
    let id = create_host(&mut client, &root).await;
    let warm = turn_messages(&mut client, &model, &id, "main", "prime").await;
    assert!(warm.contains("HOME_USER_V1"), "{warm}");
    assert_eq!(
        active_instruction_body(&server, &id, USER_INSTRUCTIONS),
        None
    );
    set_project_mode(&mut client, &id, "off").await;
    let off = turn_messages(&mut client, &model, &id, "main", "project off").await;
    assert!(rule_revoked(&off, PROJECT_INSTRUCTIONS), "{off}");
    assert_eq!(
        active_instruction_body(&server, &id, PROJECT_INSTRUCTIONS),
        None
    );
    assert_eq!(
        active_instruction_body(&server, &id, USER_INSTRUCTIONS),
        None
    );
    set_project_mode(&mut client, &id, "auto").await;
    let mut preparation = hold_first_preparation(&id, "main");
    let submit = client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":"reopen into a new directory"}),
        )
        .await;
    settled("the turn claimed its inputs", preparation.arrived()).await;
    let mut env_client = Client::new_version(&server, false, 4).await;
    let attach = env_client
        .rpc(
            "session.env.attach",
            json!({"sessionId":id,"target":"local","cwd":other,"makeDefault":true}),
        )
        .await;
    assert_ok(&attach);
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let stop = env_client
        .send("session.stop", json!({"sessionId":id,"branchId":"main"}))
        .await;
    assert_ok(&env_client.response(stop).await);
    settled(
        "the interrupted turn ended before adoption",
        session.idle("main"),
    )
    .await
    .unwrap();
    preparation.release();
    assert_ok(&client.response(submit).await);
    let next = turn_messages(&mut client, &model, &id, "main", "after stop").await;
    let active = active_instruction_body(&server, &id, USER_INSTRUCTIONS);
    server.shutdown();
    server.join().await.unwrap();
    assert!(next.contains("OTHER_PROJECT_BODY"), "{next}");
    assert!(
        active
            .as_deref()
            .is_some_and(|body| body.contains("HOME_USER_V1")),
        "user={active:?} next={next}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn enabling_project_and_disabling_user_on_a_shared_path_revokes_once() {
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let (project, user) = files(&root);
    std::fs::remove_file(&project).unwrap();
    std::os::unix::fs::symlink(&user, &project).unwrap();
    let id =
        super::members::create_leader(&mut client, &root.join("work"), Some("off"), None).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let warm = turn_messages(&mut client, &model, &id, "main", "warm").await;
    assert!(warm.contains("USER_RULE_2986"), "{warm}");
    let version = client.rpc(GET, json!({"sessionId":id})).await["result"]["version"].clone();
    let update = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,
                   "projectInstructions":"auto","userInstructions":"off"}),
        )
        .await;
    assert_ok(&update);
    let next = turn_messages(&mut client, &model, &id, "main", "switch source").await;
    let events = chain_events(&session, "main", ..).await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
    assert!(rule_revoked(&next, USER_INSTRUCTIONS), "{next}");
    assert_eq!(instruction_revokes(&events, USER_INSTRUCTIONS), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_parent_reopen_waits_for_a_member_shared_user_write() {
    use dim_agent_capabilities::prompt::testing::hold_read;
    use dim_agent_types::ROOT_BRANCH_ID;

    let (tx, rx) = std::sync::mpsc::channel();
    let gate = Arc::new(WriteOrderGate {
        main_branch: true,
        marker: "MEMBER_REOPEN_SHARED_OLD",
        entered: tokio::sync::Notify::new(),
        release: std::sync::Mutex::new(Some(rx)),
    });
    let home = private_temp_dir("dm-reopen-shared-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product_with_write_gate(gate.clone(), &root).await;
    let mut updates = instruction_updates(&server, 4).await;
    let (project, user) = files(&root);
    std::fs::remove_file(&project).unwrap();
    std::os::unix::fs::symlink(&user, &project).unwrap();
    let lead =
        super::members::create_leader(&mut client, &root.join("work"), Some("off"), None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, member) = super::members::delegate(&mut client, &server, &model, &lead, "member").await;

    std::fs::write(&user, gate.marker).unwrap();
    let refresh = client
        .send(
            "session.prompt.refresh",
            json!({"sessionId":member,"branchId":"main"}),
        )
        .await;
    settled(
        "the member user write reached the timeline",
        gate.entered.notified(),
    )
    .await;
    std::fs::write(&user, "MEMBER_REOPEN_SHARED_NEW").unwrap();

    let reopen = r3_mode(&mut updates, &lead, "projectInstructions", "auto");
    tokio::pin!(reopen);
    let mut waiting = hold_read(&member, ROOT_BRANCH_ID);
    tokio::select! {
        value = &mut reopen => panic!("parent reopen returned before the member user write: {value}"),
        _ = waiting.arrived() => {}
    }
    assert!(
        futures_util::poll!(&mut reopen).is_pending(),
        "parent reopen returned before the member user write"
    );
    tx.send(()).unwrap();
    let (reopened, refreshed) = settled("the reopen and member refresh complete", async {
        tokio::join!(&mut reopen, client.response(refresh))
    })
    .await;
    assert_eq!(reopened["projectInstructions"], "auto");
    assert_ok(&refreshed);
    let next = turn_messages(&mut client, &model, &member, "main", "after reopen").await;
    server.shutdown();
    server.join().await.unwrap();
    assert!(next.contains("MEMBER_REOPEN_SHARED_NEW"), "{next}");
    assert!(rule_revoked(&next, USER_INSTRUCTIONS), "{next}");
    if let Some((_, after)) = next.rsplit_once(gate.marker) {
        assert!(rule_revoked(after, USER_INSTRUCTIONS), "{next}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_parent_reopen_waits_for_a_member_independent_user_write() {
    use dim_agent_capabilities::prompt::testing::hold_read;
    use dim_agent_types::ROOT_BRANCH_ID;

    let (tx, rx) = std::sync::mpsc::channel();
    let gate = Arc::new(WriteOrderGate {
        main_branch: true,
        marker: "MEMBER_REOPEN_INDEPENDENT_USER",
        entered: tokio::sync::Notify::new(),
        release: std::sync::Mutex::new(Some(rx)),
    });
    let home = private_temp_dir("dm-reopen-independent-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product_with_write_gate(gate.clone(), &root).await;
    let mut updates = instruction_updates(&server, 4).await;
    let (project, user) = files(&root);
    assert_ne!(project, user);
    let lead =
        super::members::create_leader(&mut client, &root.join("work"), Some("off"), None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, member) = super::members::delegate(&mut client, &server, &model, &lead, "member").await;

    std::fs::write(&user, gate.marker).unwrap();
    let refresh = client
        .send(
            "session.prompt.refresh",
            json!({"sessionId":member,"branchId":"main"}),
        )
        .await;
    settled(
        "the member user write reached the timeline",
        gate.entered.notified(),
    )
    .await;
    std::fs::write(&project, "MEMBER_REOPEN_INDEPENDENT_PROJECT").unwrap();

    let reopen = r3_mode(&mut updates, &lead, "projectInstructions", "auto");
    tokio::pin!(reopen);
    let mut waiting = hold_read(&member, ROOT_BRANCH_ID);
    tokio::select! {
        value = &mut reopen => panic!("parent reopen returned before the member user write: {value}"),
        _ = waiting.arrived() => {}
    }
    assert!(
        futures_util::poll!(&mut reopen).is_pending(),
        "parent reopen returned before the member user write"
    );
    tx.send(()).unwrap();
    let (reopened, refreshed) = settled("the reopen and member refresh complete", async {
        tokio::join!(&mut reopen, client.response(refresh))
    })
    .await;
    assert_eq!(reopened["projectInstructions"], "auto");
    assert_ok(&refreshed);
    let next = turn_messages(&mut client, &model, &member, "main", "after reopen").await;
    server.shutdown();
    server.join().await.unwrap();
    assert!(next.contains("MEMBER_REOPEN_INDEPENDENT_PROJECT"), "{next}");
    assert!(next.contains(gate.marker), "{next}");
    assert!(!rule_revoked(&next, USER_INSTRUCTIONS), "{next}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_parent_reopen_waits_for_a_member_read_between_seed_and_token() {
    use dim_agent_capabilities::prompt::testing::{hold_inheritance_read, hold_read};
    use dim_agent_types::ROOT_BRANCH_ID;

    let (tx, rx) = std::sync::mpsc::channel();
    let gate = Arc::new(WriteOrderGate {
        main_branch: true,
        marker: "MEMBER_GAP_USER",
        entered: tokio::sync::Notify::new(),
        release: std::sync::Mutex::new(Some(rx)),
    });
    let home = private_temp_dir("dm-reopen-gap-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product_with_write_gate(gate.clone(), &root).await;
    let mut updates = instruction_updates(&server, 4).await;
    let (project, user) = files(&root);
    let lead =
        super::members::create_leader(&mut client, &root.join("work"), Some("off"), None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, member) = super::members::delegate(&mut client, &server, &model, &lead, "member").await;

    let mut paused = hold_inheritance_read(&member, "parent-seed-before-token-refresh");
    let reopen = r3_mode(&mut updates, &lead, "projectInstructions", "auto");
    tokio::pin!(reopen);
    tokio::select! {
        _ = paused.arrived() => {}
        value = &mut reopen => panic!("parent reopen completed before the member seed hook: {value}"),
    }
    std::fs::write(&project, "MEMBER_GAP_PROJECT").unwrap();
    std::fs::write(&user, gate.marker).unwrap();
    let refresh = client
        .send(
            "session.prompt.refresh",
            json!({"sessionId":member,"branchId":"main"}),
        )
        .await;
    settled(
        "the member user write reached the timeline",
        gate.entered.notified(),
    )
    .await;
    let mut waiting = hold_read(&member, ROOT_BRANCH_ID);
    paused.release();
    tokio::select! {
        value = &mut reopen => panic!("parent reopen returned before the member user write: {value}"),
        _ = waiting.arrived() => {}
    }
    assert!(
        futures_util::poll!(&mut reopen).is_pending(),
        "parent reopen returned before the member user write"
    );
    tx.send(()).unwrap();
    let (reopened, refreshed) = settled("the reopen and member refresh complete", async {
        tokio::join!(&mut reopen, client.response(refresh))
    })
    .await;
    assert_eq!(reopened["projectInstructions"], "auto");
    assert_ok(&refreshed);
    let next = turn_messages(&mut client, &model, &member, "main", "after gap").await;
    server.shutdown();
    server.join().await.unwrap();
    assert!(next.contains("MEMBER_GAP_PROJECT"), "{next}");
    assert!(next.contains(gate.marker), "{next}");
    assert!(!rule_revoked(&next, USER_INSTRUCTIONS), "{next}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_poll_finishing_after_turn_selection_is_re_read_next_turn() {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;

    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product_with_poll(&root, Duration::from_secs(2)).await;
    let (project, user) = files(&root);
    assert_ne!(project, user);
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    set_project_mode(&mut client, &id, "off").await;
    turn_messages(&mut client, &model, &id, "main", "warm").await;
    let mut selected = hold_read_after_check(&id, "turn-adopt-checked:main");
    set_project_mode(&mut client, &id, "auto").await;
    let submit = client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":"after reopen"}),
        )
        .await;
    settled("the turn selected its targets", selected.arrived()).await;
    let mut done = hold_read_after_check(&id, "periodic-done:main");
    let reads = instruction_reads(&user);
    std::fs::write(&user, "POLL_AFTER_SELECTION").unwrap();
    settled("the poll processed the user edit", done.arrived()).await;
    assert!(instruction_reads(&user) > reads);
    selected.release();
    assert_ok(&client.response(submit).await);
    session.idle("main").await.unwrap();
    let next = turn_messages(&mut client, &model, &id, "main", "next").await;
    done.release();
    server.shutdown();
    server.join().await.unwrap();
    assert!(next.contains("POLL_AFTER_SELECTION"), "{next}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_newer_poll_after_a_reopened_batch_is_re_read_next_turn() {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;

    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product_with_poll(&root, Duration::from_secs(2)).await;
    let (_, user) = files(&root);
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let version = client.rpc(GET, json!({"sessionId":id})).await["result"]["version"].clone();
    assert_ok(
        &client
            .rpc(
                UPDATE,
                json!({"sessionId":id,"expectedVersion":version,
                       "projectInstructions":"off","userInstructions":"off"}),
            )
            .await,
    );
    turn_messages(&mut client, &model, &id, "main", "warm off").await;
    let version = client.rpc(GET, json!({"sessionId":id})).await["result"]["version"].clone();
    assert_ok(
        &client
            .rpc(
                UPDATE,
                json!({"sessionId":id,"expectedVersion":version,
                       "projectInstructions":"auto","userInstructions":"auto"}),
            )
            .await,
    );
    let mut selected = hold_read_after_check(&id, "turn-adopt-checked:main");
    let submit = client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":"after reopen"}),
        )
        .await;
    settled(
        "the turn selected both reopened sources",
        selected.arrived(),
    )
    .await;
    std::fs::write(&user, "NEWER_POLL_AFTER_BATCH").unwrap();
    let mut reconciled = hold_read_after_check(&id, "periodic-reconciled:main");
    settled(
        "the poll reconciled after the reopened batch",
        reconciled.arrived(),
    )
    .await;
    selected.release();
    assert_ok(&client.response(submit).await);
    session.idle("main").await.unwrap();
    let next = turn_messages(&mut client, &model, &id, "main", "next").await;
    let reads = instruction_reads(&user);
    let after = turn_messages(&mut client, &model, &id, "main", "after settled").await;
    assert_eq!(instruction_reads(&user), reads, "{after}");
    reconciled.release();
    server.shutdown();
    server.join().await.unwrap();
    assert!(next.contains("NEWER_POLL_AFTER_BATCH"), "{next}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_project_poll_after_a_reopened_batch_is_re_read_next_turn() {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;

    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product_with_poll(&root, Duration::from_secs(2)).await;
    let (project, _) = files(&root);
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let version = client.rpc(GET, json!({"sessionId":id})).await["result"]["version"].clone();
    assert_ok(
        &client
            .rpc(
                UPDATE,
                json!({"sessionId":id,"expectedVersion":version,
                       "projectInstructions":"off","userInstructions":"off"}),
            )
            .await,
    );
    turn_messages(&mut client, &model, &id, "main", "warm off").await;
    let version = client.rpc(GET, json!({"sessionId":id})).await["result"]["version"].clone();
    assert_ok(
        &client
            .rpc(
                UPDATE,
                json!({"sessionId":id,"expectedVersion":version,
                       "projectInstructions":"auto","userInstructions":"auto"}),
            )
            .await,
    );
    let mut selected = hold_read_after_check(&id, "turn-adopt-checked:main");
    let submit = client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":"after reopen"}),
        )
        .await;
    settled(
        "the turn selected both reopened sources",
        selected.arrived(),
    )
    .await;
    std::fs::write(&project, "NEWER_PROJECT_AFTER_BATCH").unwrap();
    let mut reconciled = hold_read_after_check(&id, "periodic-reconciled:main");
    settled(
        "the poll reconciled after the reopened batch",
        reconciled.arrived(),
    )
    .await;
    selected.release();
    assert_ok(&client.response(submit).await);
    session.idle("main").await.unwrap();
    let next = turn_messages(&mut client, &model, &id, "main", "next").await;
    reconciled.release();
    server.shutdown();
    server.join().await.unwrap();
    assert!(next.contains("NEWER_PROJECT_AFTER_BATCH"), "{next}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_parent_reopen_waits_for_a_reloaded_member_old_user_write() {
    use dim_agent_capabilities::{
        prompt::testing::{hold_member_order, hold_read},
        tool_registry::ToolRegistry,
    };
    use dim_agent_types::ROOT_BRANCH_ID;

    let (release, blocked) = std::sync::mpsc::channel();
    let gate = Arc::new(WriteOrderGate {
        main_branch: true,
        marker: "RELOADED_MEMBER_USER",
        entered: tokio::sync::Notify::new(),
        release: std::sync::Mutex::new(Some(blocked)),
    });
    let home = private_temp_dir("dm-reopen-reload-");
    let root = home.path().canonicalize().unwrap();
    let (server, _, model) = product_with_write_gate(gate.clone(), &root).await;
    let mut client = instruction_updates(&server, 4).await;
    let mut updates = instruction_updates(&server, 4).await;
    let (_, user) = files(&root);
    let lead =
        super::members::create_leader(&mut client, &root.join("work"), Some("off"), None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, member) =
        super::members::delegate_default(&mut client, &server, &model, &lead, "hello").await;
    let load = client
        .send(
            "session.prompt.refresh",
            json!({"sessionId":member,"branchId":"main"}),
        )
        .await;
    settled("the member is loaded for restart", async {
        loop {
            if server.agent().unwrap().get_session(&member).is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    let session = server.agent().unwrap().get_session(&member).unwrap();
    let old = session.session_service::<ToolRegistry>().unwrap();
    let part = session
        .diagnostics()
        .unwrap()
        .plugins
        .into_iter()
        .find(|part| part.name == "ToolRegistry")
        .unwrap()
        .id;
    let view = server.root().view(part).unwrap();
    assert_ok(&client.response(load).await);
    let mut held = hold_member_order(&member);
    let reopen = r3_mode(&mut updates, &lead, "projectInstructions", "auto");
    tokio::pin!(reopen);
    tokio::select! {
        _ = held.arrived() => {}
        result = &mut reopen => panic!("parent reopen returned before the member order hook: {result:?}"),
    }
    settled("member registry restarted", view.restart())
        .await
        .unwrap();
    settled("the restarted member has a fresh registry", async {
        loop {
            if let Ok(fresh) = session.session_service::<ToolRegistry>()
                && !Arc::ptr_eq(&fresh, &old)
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    let params = json!({"sessionId":member,"branchId":"main"});
    let mut last_refresh = None;
    tokio::time::timeout(FLOW_GUARD, async {
        loop {
            let probe = client.send("session.prompt.refresh", params.clone()).await;
            let reply = client.response(probe).await;
            if reply.get("error").is_none() {
                break;
            }
            last_refresh = Some(reply);
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!("the restarted member never accepted a refresh; last reply: {last_refresh:?}")
    });
    std::fs::write(&user, gate.marker).unwrap();
    let refresh = client.send("session.prompt.refresh", params).await;
    settled(
        "the restarted generation reached its user write",
        gate.entered.notified(),
    )
    .await;
    let mut waiting = hold_read(&member, ROOT_BRANCH_ID);
    held.release();
    tokio::select! {
        result = &mut reopen => panic!("parent reopen acknowledged before the restarted member user write: {result}"),
        _ = waiting.arrived() => {}
    }
    assert!(
        futures_util::poll!(&mut reopen).is_pending(),
        "parent reopen acknowledged before the restarted member user write"
    );
    release.send(()).unwrap();
    let reopened = reopen.await;
    assert_eq!(reopened["projectInstructions"], "auto");
    assert_ok(&client.response(refresh).await);
    let after = turn_messages(&mut client, &model, &member, "main", "after reload").await;
    server.shutdown();
    server.join().await.unwrap();
    assert!(after.contains(gate.marker), "{after}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_busy_turn_drops_a_reopened_user_read_and_re_reads_next_turn() {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;

    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product_with_poll(&root, Duration::from_secs(2)).await;
    let (project, user) = files(&root);
    assert_ne!(project, user);
    let mut updates = instruction_updates(&server, 4).await;
    let lead =
        super::members::create_leader(&mut client, &root.join("work"), Some("off"), None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, member) = super::members::delegate(&mut client, &server, &model, &lead, "member").await;
    let mut ready = hold_read_after_check(&member, "periodic-ready:main");
    let mut done = hold_read_after_check(&member, "periodic-done:main");
    std::fs::write(&user, "BUSY_MEMBER_B").unwrap();
    r3_busy(
        &mut client,
        &model,
        &member,
        "tool:glob {\"pattern\":\"*\"}",
    )
    .await;
    settled("the member poll read the user file", ready.arrived()).await;
    std::fs::write(&user, "BUSY_MEMBER_C").unwrap();
    let reopened = r3_mode(&mut updates, &lead, "projectInstructions", "auto").await;
    assert_eq!(reopened["projectInstructions"], "auto");
    ready.release();
    settled(
        "the member poll processed the old user read",
        done.arrived(),
    )
    .await;
    model.release.notify_one();
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":member,"branchId":"main"}),
            )
            .await,
    );
    let next = turn_messages(&mut client, &model, &member, "main", "after busy").await;
    done.release();
    server.shutdown();
    server.join().await.unwrap();
    assert!(next.contains("BUSY_MEMBER_C"), "{next}");
    assert!(!next.contains("BUSY_MEMBER_B"), "{next}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_busy_turn_on_a_shared_path_drops_a_reopened_user_read_and_re_reads_next_turn() {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;

    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product_with_poll(&root, Duration::from_secs(2)).await;
    let (project, user) = shared_project(&root);
    let mut updates = instruction_updates(&server, 4).await;
    let lead =
        super::members::create_leader(&mut client, &root.join("work"), Some("off"), None).await;
    turn_messages(&mut client, &model, &lead, "main", "warm").await;
    let (_, member) = super::members::delegate(&mut client, &server, &model, &lead, "member").await;
    let mut ready = hold_read_after_check(&member, "periodic-ready:main");
    let mut done = hold_read_after_check(&member, "periodic-done:main");
    std::fs::write(&user, "BUSY_SHARED_B").unwrap();
    r3_busy(
        &mut client,
        &model,
        &member,
        "tool:glob {\"pattern\":\"*\"}",
    )
    .await;
    settled("the member poll read the shared file", ready.arrived()).await;
    std::fs::write(&project, "BUSY_SHARED_C").unwrap();
    let reopened = r3_mode(&mut updates, &lead, "projectInstructions", "auto").await;
    assert_eq!(reopened["projectInstructions"], "auto");
    ready.release();
    settled(
        "the member poll processed the old shared read",
        done.arrived(),
    )
    .await;
    model.release.notify_one();
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":member,"branchId":"main"}),
            )
            .await,
    );
    let next = turn_messages(&mut client, &model, &member, "main", "after busy").await;
    done.release();
    server.shutdown();
    server.join().await.unwrap();
    assert!(next.contains("BUSY_SHARED_C"), "{next}");
    assert!(!next.contains("BUSY_SHARED_B"), "{next}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_busy_turn_drops_a_reopened_user_read_and_re_reads_next_turn() {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;

    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product_with_poll(&root, Duration::from_secs(2)).await;
    let (project, user) = files(&root);
    assert_ne!(project, user);
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    set_project_mode(&mut client, &id, "off").await;
    turn_messages(&mut client, &model, &id, "main", "warm").await;
    let mut ready = hold_read_after_check(&id, "periodic-ready:main");
    let mut done = hold_read_after_check(&id, "periodic-done:main");
    std::fs::write(&user, "BUSY_OWN_B").unwrap();
    r3_busy(&mut client, &model, &id, "tool:glob {\"pattern\":\"*\"}").await;
    settled("the poll read the user file", ready.arrived()).await;
    std::fs::write(&user, "BUSY_OWN_C").unwrap();
    set_project_mode(&mut client, &id, "auto").await;
    ready.release();
    settled("the poll processed the old user read", done.arrived()).await;
    model.release.notify_one();
    session.idle("main").await.unwrap();
    let next = turn_messages(&mut client, &model, &id, "main", "after busy").await;
    done.release();
    server.shutdown();
    server.join().await.unwrap();
    assert!(next.contains("BUSY_OWN_C"), "{next}");
    assert!(!next.contains("BUSY_OWN_B"), "{next}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unchanged_user_read_after_a_reopen_records_the_debt() {
    use dim_agent_capabilities::prompt::testing::{hold_first_preparation, hold_read_after_check};

    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product_with_poll(&root, Duration::from_secs(2)).await;
    let (project, user) = files(&root);
    assert_ne!(project, user);
    let id = create_host(&mut client, &root).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    set_project_mode(&mut client, &id, "off").await;
    turn_messages(&mut client, &model, &id, "main", "warm").await;
    std::fs::write(&user, "UNCHANGED_B").unwrap();
    set_project_mode(&mut client, &id, "auto").await;

    let mut preparation = hold_first_preparation(&id, "main");
    let submit = client
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","text":"after reopen"}),
        )
        .await;
    settled("the turn claimed its inputs", preparation.arrived()).await;
    refresh_main(&mut client, &id).await;
    let mut selected = hold_read_after_check(&id, "turn-adopt-checked:main");
    preparation.release();
    settled("the turn selected its targets", selected.arrived()).await;
    std::fs::write(&user, "USER_RULE_2986").unwrap();
    let mut reconciled = hold_read_after_check(&id, "periodic-reconciled:main");
    settled(
        "the poll reconciled the unchanged read",
        reconciled.arrived(),
    )
    .await;
    selected.release();
    assert_ok(&client.response(submit).await);
    session.idle("main").await.unwrap();
    let first = last_request_body(&model, &id);
    assert!(first.contains("UNCHANGED_B"), "{first}");
    let next = turn_messages(&mut client, &model, &id, "main", "after unchanged").await;
    reconciled.release();
    let active = active_instruction_body(&server, &id, USER_INSTRUCTIONS);
    server.shutdown();
    server.join().await.unwrap();
    assert!(
        active
            .as_deref()
            .is_some_and(|body| body.contains("USER_RULE_2986")),
        "{active:?} next={next}"
    );
    assert!(next.contains("USER_RULE_2986"), "{next}");
    assert!(
        next.rfind("USER_RULE_2986") > next.rfind("UNCHANGED_B"),
        "{next}"
    );
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_child_write_blocked_by_a_reopen_keeps_the_reopen_reply_waiting() {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;

    let (tx, rx) = std::sync::mpsc::channel();
    let gate = Arc::new(WriteOrderGate {
        main_branch: false,
        marker: "CHILD_WRITE_BEFORE_REOPEN_ACK",
        entered: tokio::sync::Notify::new(),
        release: std::sync::Mutex::new(Some(rx)),
    });
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product_with_write_gate(gate.clone(), &root).await;
    let mut updates = instruction_updates(&server, 4).await;
    let (_, user) = files(&root);
    let id = create_host_with(&mut client, &root, &["branch", "glob"]).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    set_project_mode(&mut client, &id, "off").await;
    turn_messages(&mut client, &model, &id, "main", "warm").await;
    let at = session.line("main").unwrap().sequence();
    let branch = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":at,"prompt":"child"}),
        )
        .await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&child).await.unwrap();
    std::fs::write(&user, gate.marker).unwrap();
    let mut checked = hold_read_after_check(&id, "r6-refresh");
    let refresh = client
        .send(
            "session.prompt.refresh",
            json!({"sessionId":id,"branchId":child}),
        )
        .await;
    settled("the child refresh selected the new body", checked.arrived()).await;
    let mut publication = dim_agent_capabilities::prompt::testing::hold_inheritance_read(
        &id,
        "root-publication-before-consume",
    );
    let version = updates.rpc(GET, json!({"sessionId":id})).await["result"]["version"].clone();
    let reopen = updates
        .send(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,"projectInstructions":"auto"}),
        )
        .await;
    settled(
        "the reopen queued before the consume",
        publication.arrived(),
    )
    .await;
    checked.release();
    settled(
        "the child write reached the timeline gate",
        gate.entered.notified(),
    )
    .await;
    let mut order_blocked = hold_read_after_check(&id, "host-order");
    publication.release();
    let mut reopen = Box::pin(updates.response(reopen));
    tokio::select! {
        result = &mut reopen => {
            panic!("the reopen reply returned before the child write finished: {result:?}")
        }
        _ = order_blocked.waiting() => {}
    }
    assert!(futures_util::poll!(&mut reopen).is_pending());
    tx.send(()).unwrap();
    let reopened = reopen.await;
    assert_ok(&reopened);
    assert_eq!(reopened["result"]["projectInstructions"], "auto");
    assert_ok(&client.response(refresh).await);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reopen_that_swaps_the_token_first_invalidates_the_child_write() {
    use dim_agent_capabilities::prompt::testing::hold_read_after_check;

    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let (server, mut client, model) = product(&root, None).await;
    let mut updates = instruction_updates(&server, 4).await;
    let (_, user) = files(&root);
    let id = create_host_with(&mut client, &root, &["branch", "glob"]).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    set_project_mode(&mut client, &id, "off").await;
    turn_messages(&mut client, &model, &id, "main", "warm").await;
    let at = session.line("main").unwrap().sequence();
    let branch = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":at,"prompt":"child"}),
        )
        .await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    session.idle(&child).await.unwrap();
    std::fs::write(&user, "CHILD_REOPEN_B").unwrap();
    let mut checked = hold_read_after_check(&id, "r6-refresh");
    let refresh = client
        .send(
            "session.prompt.refresh",
            json!({"sessionId":id,"branchId":child}),
        )
        .await;
    settled("the child refresh selected the old body", checked.arrived()).await;
    let mut publication = dim_agent_capabilities::prompt::testing::hold_inheritance_read(
        &id,
        "root-publication-before-consume",
    );
    let version = updates.rpc(GET, json!({"sessionId":id})).await["result"]["version"].clone();
    let reopen = updates
        .send(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":version,"projectInstructions":"auto"}),
        )
        .await;
    settled(
        "the reopen queued before the consume",
        publication.arrived(),
    )
    .await;
    publication.release();
    let reopened = updates.response(reopen).await;
    assert_ok(&reopened);
    checked.release();
    assert_ok(&client.response(refresh).await);
    std::fs::write(&user, "CHILD_REOPEN_C").unwrap();
    let next = turn_messages(&mut client, &model, &id, &child, "after reopen").await;
    server.shutdown();
    server.join().await.unwrap();
    assert!(next.contains("CHILD_REOPEN_C"), "{next}");
    assert!(!next.contains("CHILD_REOPEN_B"), "{next}");
}

async fn fork_in_another_directory(postgres: Option<PathBuf>) {
    let home = private_temp_dir("df-");
    let root = home.path().canonicalize().unwrap();
    let source = root.join("work");
    let destination = root.join("checkout");
    let empty = root.join("empty");
    let alias = root.join("alias");
    std::fs::create_dir(&destination).unwrap();
    std::fs::create_dir(&empty).unwrap();
    std::os::unix::fs::symlink(&destination, &alias).unwrap();
    let (server, mut client, model) = product_with_compaction(&root, postgres.clone()).await;
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.fork.cwd"))
    );
    files(&root);
    std::fs::write(destination.join("AGENTS.md"), "DESTINATION_RULE").unwrap();
    create_host(&mut client, &root).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd":source,"envs":["local"],"systemPrompt":"KEEP_THIS_PREFIX"
            }),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    let original = format!("Discuss {}/before", source.display());
    let first = turn_messages(&mut client, &model, id, "main", &original).await;
    assert!(first.contains("PROJECT_RULE_2986"));
    let turn = client
        .rpc(
            "session.turn.get",
            json!({"sessionId":id,"branchId":"main"}),
        )
        .await;
    let at = turn["result"]["turn"]["sequence"].as_u64().unwrap();
    turn_messages(&mut client, &model, id, "main", "AFTER_THE_CUT").await;
    let n = model.requests.lock().unwrap().len();
    let copy = client
        .rpc("session.fork", json!({"sessionId":id,"at":at,"cwd":alias}))
        .await;
    assert_ok(&copy);
    let fid = copy["result"]["sessionId"].as_str().unwrap();
    assert_eq!(model.requests.lock().unwrap().len(), n);
    std::fs::remove_file(alias).unwrap();
    let verify = |body: &str| {
        assert!(
            body.contains(&format!("<cwd>{}</cwd>", destination.display())),
            "{body}"
        );
        assert!(
            body.contains("DESTINATION_RULE") && body.contains("USER_RULE_2986"),
            "{body}"
        );
        assert!(!body.contains("AFTER_THE_CUT"));
    };
    let body = turn_messages(&mut client, &model, fid, "main", "continue").await;
    verify(&body);
    assert!(body.contains(&original));
    assert!(body.contains(r#"op=\"replace\""#), "{body}");
    {
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests[0].system, requests[n].system);
    }
    let current = turn_messages(&mut client, &model, id, "main", "source").await;
    assert!(current.contains("PROJECT_RULE_2986") && !current.contains("DESTINATION_RULE"));
    let mut same_directory = Vec::new();
    for mut params in [json!({}), json!({"cwd":source.join(".")})] {
        params["sessionId"] = json!(id);
        params["at"] = json!(at);
        let fork = client.rpc("session.fork", params).await;
        assert_ok(&fork);
        let copy = fork["result"]["sessionId"].as_str().unwrap();
        let body = turn_messages(&mut client, &model, copy, "main", "same").await;
        assert!(body.contains("PROJECT_RULE_2986") && !body.contains("DESTINATION_RULE"));
        let session = server.agent().unwrap().get_session(copy).unwrap();
        same_directory.push(session.config().clone());
    }
    assert_eq!(same_directory[0], same_directory[1]);
    let head = server
        .agent()
        .unwrap()
        .get_session(fid)
        .unwrap()
        .line("main")
        .unwrap()
        .sequence();
    for cut in [at, head] {
        let nested = client
            .rpc(
                "session.fork",
                json!({"sessionId":fid,"at":cut,"cwd":empty}),
            )
            .await;
        assert_ok(&nested);
        let child = nested["result"]["sessionId"].as_str().unwrap();
        let body = turn_messages(&mut client, &model, child, "main", "third").await;
        assert!(rule_revoked(&body, PROJECT_INSTRUCTIONS), "{body}");
        assert!(body.contains(&format!("<cwd>{}</cwd>", empty.display())));
        assert_eq!(body.contains("continue on main"), cut == head);
        assert_ok(
            &client
                .rpc("session.delete", json!({"sessionId":child}))
                .await,
        );
    }
    assert_ok(&client.rpc("session.delete", json!({"sessionId":id})).await);
    for i in 0..4 {
        turn_messages(
            &mut client,
            &model,
            fid,
            "main",
            &format!("{i} {}", "test ".repeat(600)),
        )
        .await;
    }
    let compact = client
        .rpc(
            "session.context.compact",
            json!({"sessionId":fid,"branchId":"main"}),
        )
        .await;
    assert_eq!(compact["result"]["status"], "completed", "{compact}");
    let body = turn_messages(&mut client, &model, fid, "main", "compacted").await;
    verify(&body);
    assert!(!body.contains("PROJECT_RULE_2986"));
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    let (server, mut client, model) = product(&root, postgres).await;
    let list = client
        .rpc("session.summaries", json!({"includeClosed":true}))
        .await;
    let row = list["result"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["sessionId"] == fid)
        .unwrap();
    assert_eq!(row["cwd"], json!(destination));
    let wrong = client
        .rpc(
            "session.attach",
            json!({"sessionId":fid,"expectedCwd":source}),
        )
        .await;
    assert!(wrong.get("error").is_some(), "{wrong}");
    assert_ok(
        &client
            .rpc(
                "session.attach",
                json!({"sessionId":fid,"expectedCwd":destination}),
            )
            .await,
    );
    let session = server.agent().unwrap().get_session(fid).unwrap();
    let config = session.config();
    assert_eq!(config.cwd, destination.to_str().unwrap());
    assert_eq!(
        config.environments.as_ref().unwrap().envs["local"].cwd,
        config.cwd
    );
    let body = turn_messages(&mut client, &model, fid, "main", "reopened").await;
    verify(&body);
    assert!(!body.contains("PROJECT_RULE_2986"));
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_fork_in_another_directory() {
    fork_in_another_directory(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires DIM_TEST_POSTGRES_URL_FILE for a disposable PostgreSQL database"]
async fn postgres_fork_in_another_directory() {
    fork_in_another_directory(Some(
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE")
            .unwrap()
            .into(),
    ))
    .await;
}
