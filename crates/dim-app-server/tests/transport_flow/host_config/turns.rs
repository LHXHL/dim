use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_running_turn_keeps_its_retry_and_tool_continuation_before_queued_input() {
    let home = private_temp_dir("dh-");
    let (server, mut client, model) = product(home.path(), None).await;
    let id = create_host(&mut client, home.path()).await;
    let submit = |text| json!({"sessionId":id,"branchId":"main","text":text});
    let mut first = dim_agent_capabilities::prompt::testing::hold_first_preparation(&id, "main");
    model.hold.store(true, Ordering::SeqCst);
    model.retry.store(true, Ordering::SeqCst);
    assert_ok(
        &client
            .rpc("session.submit", submit(r#"tool:glob {"pattern":"*"}"#))
            .await,
    );
    settled("the first preparation is held", first.arrived()).await;
    let change=client.rpc(UPDATE,json!({"sessionId":id,"expectedVersion":0,"tools":["read"],"appendSystemPrompt":"NEW_HOST"})).await;
    assert_ok(&change);
    assert!(model.requests.lock().unwrap().is_empty());
    first.release();
    settled("the old model request started", model.entered.notified()).await;
    assert_ok(
        &client
            .rpc("session.submit", submit("queued-after-change"))
            .await,
    );
    model.release.notify_one();
    let line = json!({"sessionId":id,"branchId":"main"});
    assert_ok(&client.rpc("session.idle", line.clone()).await);
    {
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), 4);
        for request in &requests[..3] {
            assert_request(request, &id, &["glob"], "OLD_HOST", "NEW_HOST");
        }
        assert_request(&requests[3], &id, &["read"], "NEW_HOST", "OLD_HOST");
        assert!(
            serde_json::to_string(&requests[3].messages)
                .unwrap()
                .contains("queued-after-change")
        );
    }
    model.hold.store(true, Ordering::SeqCst);
    assert_ok(&client.rpc("session.submit", submit("cancel-this")).await);
    settled(
        "the cancellable model request started",
        model.entered.notified(),
    )
    .await;
    assert_ok(
        &client
            .rpc(
                UPDATE,
                json!({"sessionId":id,"expectedVersion":change["result"]["version"],
        "tools":[],"appendSystemPrompt":"NEXT_HOST"}),
            )
            .await,
    );
    assert_ok(&client.rpc("session.stop", line.clone()).await);
    assert_ok(&client.rpc("session.idle", line).await);
    deletion::turn(&mut client, &id, "after-cancel").await;
    {
        let requests = model.requests.lock().unwrap();
        assert_request(&requests[4], &id, &["read"], "NEW_HOST", "NEXT_HOST");
        assert_request(&requests[5], &id, &[], "NEXT_HOST", "NEW_HOST");
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn host_tools_preserve_permissions_interactivity_and_mode_projections() {
    let home = private_temp_dir("dh-");
    let (server, mut client, model) = product(home.path(), None).await;
    let id = create_host(&mut client, home.path()).await;
    let line = json!({"sessionId":id,"branchId":"main"});
    let policy = client.rpc("session.permission.get", line).await;
    assert_ok(&policy);
    assert_ok(
        &client
            .rpc(
                "session.permission.update",
                json!({
                    "sessionId":id,"branchId":"main","expectedVersion":policy["result"]["version"],
                    "policy":{"preset":"read-only","disallowedTools":["read"]}
                }),
            )
            .await,
    );
    std::fs::write(home.path().join("work/note.txt"), "MUST_NOT_READ").unwrap();
    assert_ok(
        &client
            .rpc(
                UPDATE,
                json!({
                    "sessionId":id,"expectedVersion":0,"tools":["read","run_js"]
                }),
            )
            .await,
    );
    deletion::turn(&mut client, &id, r#"tool:read {"path":"note.txt"}"#).await;
    {
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_request(&requests[0], &id, &["read"], "OLD_HOST", "NEW_HOST");
        let messages = serde_json::to_string(&requests[1].messages).unwrap();
        assert!(!messages.contains("MUST_NOT_READ"));
        assert!(
            messages.contains("denied") || messages.contains("disallowed"),
            "{messages}"
        );
    }

    let mut client = Client::new_version(&server, false, 4).await;
    for (mode, entry) in [("codemode", "run_js"), ("shell", "execute")] {
        let created = client
            .rpc(
                "session.create",
                json!({
                    "cwd":home.path().join("work"),"tools":["read"],"toolMode":mode,
                    "systemPrompt":"BASE_HOST","interactive":false,
                    "permissionPolicy":{"allowedTools":["ask_user"]}
                }),
            )
            .await;
        assert_ok(&created);
        let id = created["result"]["sessionId"].as_str().unwrap();
        let mut version = json!(0);
        for (names, visible, effective) in [
            (json!(["read", "ask_user", entry]), vec![entry], mode),
            (json!(["read", "ask_user"]), vec!["read"], "normal"),
        ] {
            let updated = client
                .rpc(
                    UPDATE,
                    json!({
                        "sessionId":id,"expectedVersion":version,"tools":names
                    }),
                )
                .await;
            assert_ok(&updated);
            version = updated["result"]["version"].clone();
            let session = server.agent().unwrap().get_session(id).unwrap();
            let registry = session
                .session_service::<dim_agent_capabilities::tool_registry::ToolRegistry>()
                .unwrap();
            let delegated = registry.delegated_declarations();
            assert!(!delegated.iter().any(|tool| tool.name == "ask_user"));
            assert_eq!(
                delegated.iter().any(|tool| tool.name == "read"),
                effective == "codemode"
            );
            let text = if effective == "normal" {
                r#"tool:ask_user {"questions":[{"question":"Which?","options":[{"label":"A"},{"label":"B"}]}]}"#
            } else {
                "check mode"
            };
            deletion::turn(&mut client, id, text).await;
            let reply = client
                .rpc("session.tool_mode.get", json!({"sessionId":id}))
                .await;
            assert_eq!(reply["result"]["effective"], effective, "{reply}");
            let requests = model.requests.lock().unwrap();
            let request = requests.last().unwrap();
            assert_request(request, id, &visible, "BASE_HOST", "OLD_HOST");
            if effective == "normal" {
                let messages = serde_json::to_string(&request.messages).unwrap();
                assert!(messages.contains("Unknown tool"), "{messages}");
            }
        }
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_keeps_its_own_mount_and_cannot_gain_leader_actions() {
    use dim_agent_capabilities::host_config::{get, update};
    use dim_agent_types::ToolContent;
    let home = private_temp_dir("dh-");
    let (server, mut client, _) = product(home.path(), None).await;
    let _ = create_host(&mut client, home.path()).await;
    let agent = server.agent().unwrap();
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd":home.path().join("work"),"tools":["agent"],"permissionPolicy":{"allowedTools":["agent","echo"]}
            }),
        )
        .await;
    assert_ok(&created);
    let lead = created["result"]["sessionId"].as_str().unwrap();
    let leader = agent.get_session(lead).unwrap();
    let listed = client.rpc("agent.list", json!({})).await;
    let request = json!({
        "action":"request","agentId":listed["result"][0]["agentId"],"prompt":"hello"
    });
    deletion::turn(&mut client, lead, &format!("tool:agent {request}")).await;
    let events = chain_events(&leader, "main", ..).await.unwrap();
    let member = events
        .iter()
        .find_map(|event| {
            let EventKind::ToolResult(data) = &event.kind else {
                return None;
            };
            let ToolContent::Text(body) = &data.results.first()?.result.content else {
                return None;
            };
            let reply: Value = serde_json::from_str(body).ok()?;
            reply["sessionId"].as_str().map(str::to_owned)
        })
        .expect("agent request created a member");
    let session = agent.get_session(&member).unwrap();
    session.idle("main").await.unwrap();
    register_role_tools(&server, &session);
    let initial = get(&session).unwrap();
    update(
        &leader,
        get(&leader).unwrap(),
        0,
        dim_agent_capabilities::host_config::Patch {
            tools: Some(vec![]),
            append_system_prompt: Some("lead only".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(get(&session).unwrap().settings, initial.settings);
    assert_eq!(get(&session).unwrap().version, 0);
    let member_update = client
        .rpc(
            UPDATE,
            json!({
                "sessionId":member,"expectedVersion":initial.version,
                "tools":["agent","ask_user","member_approval_allow","member_approval_reject",
                         "schedule","loop","goal_update","events"]
            }),
        )
        .await;
    assert_ok(&member_update);
    deletion::turn(&mut client, &member, "tool:ask_user {}").await;
    let history = chain_events(&session, "main", ..).await.unwrap();
    let calls: Vec<_> = history
        .iter()
        .rev()
        .filter_map(|event| match &event.kind {
            EventKind::ModelCall(data) => Some(data),
            _ => None,
        })
        .take(2)
        .collect();
    assert_eq!(calls.len(), 2);
    for call in &calls {
        let tools = call.request.tools.as_ref().unwrap();
        assert_eq!(
            tools
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            ["agent"]
        );
    }
    assert!(
        serde_json::to_string(&calls[0].request.messages)
            .unwrap()
            .contains("Unknown tool")
    );
    assert!(get(&leader).unwrap().settings.tools.unwrap().is_empty());
    let denied = client
        .rpc(
            "session.collaboration.cancel",
            json!({
                "sessionId":member,"memberSessionId":member
            }),
        )
        .await;
    assert_eq!(
        denied["error"]["message"], "members can only message, read and list",
        "{denied}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unavailable_tools_still_advance_the_branch_adoption_once() {
    let home = private_temp_dir("dh-");
    let (server, mut client, _) = product(home.path(), None).await;
    let id = create_host(&mut client, home.path()).await;
    deletion::turn(&mut client, &id, "start").await;
    let update = client
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,"expectedVersion":0,"tools":["glob","not_registered"]
            }),
        )
        .await;
    assert_ok(&update);
    for text in ["adopt", "unchanged"] {
        deletion::turn(&mut client, &id, text).await;
    }
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let events = chain_events(&session, "main", ..).await.unwrap();
    let versions: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::Extension(data) if data.key() == "host-config/adopted" => {
                Some(&data.data()["version"])
            }
            _ => None,
        })
        .collect();
    assert_eq!(versions, [&update["result"]["version"]]);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_prompt_preconditions_always_report_the_host_conflict() {
    let home = private_temp_dir("dh-");
    let (server, mut client, _) = product(home.path(), None).await;
    let id = create_host(&mut client, home.path()).await;
    let mut patch = json!({"sessionId":id,"expectedVersion":0,
        "previousAppendSystemPrompt":"OLD_HOST","appendSystemPrompt":"replacement"});
    let changed = client.rpc(UPDATE, patch.clone()).await;
    assert_ok(&changed);
    patch["tools"] = json!([]);
    let stale = client.rpc(UPDATE, patch.clone()).await;
    assert_eq!(
        stale["error"]["data"]["appError"], "host_config_conflict",
        "{stale}"
    );
    patch["expectedVersion"] = changed["result"]["version"].clone();
    let wrong = client.rpc(UPDATE, patch).await;
    assert_eq!(wrong["error"]["code"], -32602);
    assert_eq!(
        client.rpc(GET, json!({"sessionId":id})).await["result"],
        changed["result"]
    );
    server.shutdown();
    server.join().await.unwrap();
}

async fn creation_cuts(session: &dim_agent_runtime::Session) -> [u64; 4] {
    let events = chain_events(session, "main", ..).await.unwrap();
    let split = events
        .iter()
        .find(|event| {
            matches!(&event.kind,
                EventKind::PromptChanged(data) if data.changes.iter().any(|change|matches!(change,
                    dim_agent_types::PromptChange::Set{entry} if entry.source=="dim/host-append"
                ))
            )
        })
        .unwrap()
        .sequence;
    let line = session.line("main").unwrap();
    let after = line.timeline().batch_end_at(split).await.unwrap();
    [0, split - 1, after, line.sequence()]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_zero_cut_fork_recovers_the_creation_boundary() {
    let home = private_temp_dir("dh-");
    let (server, mut client, _) = product(home.path(), None).await;
    let id = create_host(&mut client, home.path()).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let mut forks = Vec::new();
    for at in creation_cuts(&session).await {
        let reply = client
            .rpc("session.fork", json!({"sessionId":id,"at":at}))
            .await;
        assert_ok(&reply);
        let fork = reply["result"]["sessionId"].as_str().unwrap().to_owned();
        let read = client.rpc(GET, json!({"sessionId":fork})).await;
        assert_eq!(
            read["result"]["appendSystemPrompt"], "OLD_HOST",
            "cut {at}: {read}"
        );
        assert_ok(
            &client
                .rpc(
                    UPDATE,
                    json!({
                        "sessionId":fork,"expectedVersion":0,"appendSystemPrompt":"NEW_HOST"
                    }),
                )
                .await,
        );
        forks.push(fork);
    }
    server.shutdown();
    server.join().await.unwrap();
    for _ in 0..2 {
        let (server, mut client, model) = product(home.path(), None).await;
        let source = client.rpc(GET, json!({"sessionId":id})).await;
        assert_eq!(
            source["result"],
            json!({"version":0,"tools":["glob"],"appendSystemPrompt":"OLD_HOST"})
        );
        for fork in &forks {
            deletion::turn(&mut client, fork, "fork restored").await;
            assert_request(
                model.requests.lock().unwrap().last().unwrap(),
                fork,
                &["glob"],
                "NEW_HOST",
                "OLD_HOST",
            );
        }
        server.shutdown();
        server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn branch_creation_follows_the_host_list_in_both_directions() {
    let home = private_temp_dir("dh-");
    let (server, mut client, _) = product(home.path(), None).await;
    let id = create_host(&mut client, home.path()).await;
    let open = json!({"sessionId":id,"parentBranchId":"main","at":0,"prompt":"child"});
    let added = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,"tools":["branch"]}),
        )
        .await;
    assert_ok(&added);
    deletion::turn(&mut client, &id, "enable").await;
    let child = client.rpc("session.branch_create", open.clone()).await;
    assert_ok(&child);
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":id,"branchId":child["result"]["branch"]["branchId"]}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                UPDATE,
                json!({"sessionId":id,"expectedVersion":added["result"]["version"],"tools":[]}),
            )
            .await,
    );
    deletion::turn(&mut client, &id, "disable").await;
    assert_eq!(
        client.rpc("session.branch_create", open).await["error"]["code"],
        -32602
    );
    server.shutdown();
    server.join().await.unwrap();
}

pub(crate) async fn prepared(
    session: &dim_agent_runtime::Session,
    branch: &str,
    through: u64,
) -> bool {
    use dim_agent_capabilities::{agent_loop::submit_prepared, host::ResolvedModelConnection};
    use dim_agent_types::{InputMessageData, ModelId};
    let identity = &session.config().model;
    submit_prepared(
        &session.line(branch).unwrap(),
        through,
        InputMessageData {
            submission_id: Some(uuid::Uuid::new_v4().to_string()),
            ..InputMessageData::text("prepared", None)
        },
        ModelId {
            provider_id: identity.provider_id.clone(),
            model_id: identity.model_id.clone(),
        },
        ResolvedModelConnection {
            connection: ModelConnection::Local,
            failure_policy: None,
            recovery: None,
        },
    )
    .await
    .unwrap()
    .is_some_and(|write| write.written)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prepared_turns_reject_stale_cuts_and_pin_the_accepted_version() {
    let home = private_temp_dir("dh-");
    let (server, mut client, model) = product(home.path(), None).await;
    let id = create_host(&mut client, home.path()).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let root = session.line("main").unwrap();
    let stale = root.sequence();
    let first = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":0,
        "tools":["read"],"appendSystemPrompt":"FIRST_HOST"}),
        )
        .await;
    assert_ok(&first);
    assert!(!prepared(&session, "main", stale).await);
    let mut held = dim_agent_capabilities::prompt::testing::hold_first_preparation(&id, "main");
    let through = root.sequence();
    root.reached(through).await.unwrap();
    assert!(prepared(&session, "main", through).await);
    settled("the prepared turn opens", held.arrived()).await;
    let second = client
        .rpc(
            UPDATE,
            json!({"sessionId":id,"expectedVersion":first["result"]["version"],
        "tools":["glob"],"appendSystemPrompt":"NEXT_HOST"}),
        )
        .await;
    assert_ok(&second);
    held.release();
    session.idle("main").await.unwrap();
    deletion::turn(&mut client, &id, "next turn").await;
    let history = chain_events(&session, "main", ..).await.unwrap();
    let calls: Vec<_> = history
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ModelCall(call) => Some((event.sequence, call)),
            _ => None,
        })
        .collect();
    assert_eq!(calls.len(), 2);
    for ((sequence, call), expected) in calls.into_iter().zip([&first, &second]) {
        let turn = history
            .iter()
            .find(|event| {
                matches!(&event.kind,
                    EventKind::TurnStart(start) if start.turn_id == call.turn_id
                )
            })
            .unwrap();
        let config = call.configuration.as_ref().unwrap();
        let prompt = call.prompt.as_ref().unwrap();
        let changed = history
            .iter()
            .find(|event| {
                matches!(&event.kind,
                    EventKind::PromptChanged(data) if data.revision == prompt.revision
                        && data.timeline == prompt.timeline
                )
            })
            .unwrap();
        let configured = history
            .iter()
            .find(|event| {
                matches!(&event.kind,
                    EventKind::ContextConfigured(data) if data.revision == config.revision
                        && data.timeline == config.timeline && data.prompt.as_ref() == Some(prompt)
                )
            })
            .unwrap();
        let adopted = history
            .iter()
            .find(|event| {
                matches!(&event.kind,
                    EventKind::Extension(data) if data.key() == "host-config/adopted"
                        && data.data()["version"] == expected["result"]["version"]
                )
            })
            .unwrap();
        assert!(expected["result"]["version"].as_u64().unwrap() < turn.sequence);
        assert!(turn.sequence < changed.sequence && changed.sequence < configured.sequence);
        assert!(configured.sequence < adopted.sequence && adopted.sequence < sequence);
    }
    {
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_request(&requests[0], &id, &["read"], "FIRST_HOST", "NEXT_HOST");
        assert_request(&requests[1], &id, &["glob"], "NEXT_HOST", "FIRST_HOST");
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_prepared_child_does_not_see_an_unpublished_root_change() {
    use dim_agent_capabilities::host_config::{get, update};
    use dim_agent_capabilities::timeline_tree::SessionTreeExt;
    use dim_app_server::storage::timeline_testing::hold_publication;
    let home = private_temp_dir("dh-");
    let (server, mut client, model) = product(home.path(), None).await;
    let id = create_host(&mut client, home.path()).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let child = session
        .branch(
            "main".into(),
            0,
            dim_agent_runtime::BranchOptions {
                prompt: "child".into(),
                title: None,
                source: dim_agent_types::BranchSource::Host {
                    operation_id: "host-test".into(),
                },
            },
        )
        .await
        .unwrap();
    session.idle(&child).await.unwrap();
    let line = session.line(&child).unwrap();
    let through = line.sequence();
    line.reached(through).await.unwrap();
    let mut held = hold_publication(&id, "main", "host-config/updated");
    let write = update(
        &session,
        get(&session).unwrap(),
        0,
        dim_agent_capabilities::host_config::Patch {
            tools: Some(vec!["read".into()]),
            append_system_prompt: Some("NEXT_HOST".into()),
            ..Default::default()
        },
    );
    tokio::pin!(write);
    assert!(futures_util::poll!(&mut write).is_pending());
    settled("the root update is unpublished", held.arrived()).await;
    assert!(
        settled(
            "the child opens independently",
            prepared(&session, &child, through)
        )
        .await
    );
    held.release();
    write.await.unwrap();
    session.idle(&child).await.unwrap();
    assert_request(
        model.requests.lock().unwrap().last().unwrap(),
        &id,
        &["glob"],
        "OLD_HOST",
        "NEXT_HOST",
    );
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId":id,"branchId":child,"text":"next child turn"
                }),
            )
            .await,
    );
    session.idle(&child).await.unwrap();
    assert_request(
        model.requests.lock().unwrap().last().unwrap(),
        &id,
        &["read"],
        "NEXT_HOST",
        "OLD_HOST",
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_startup_connection_keeps_the_append_boundary_after_the_first_turn() {
    let home = private_temp_dir("dh-");
    let (server, mut client, model) = product(home.path(), None).await;
    let reply=client.rpc("session.create",json!({
        "cwd":home.path().join("work"),"tools":["glob"],
        "systemPrompt":"BASE_HOST","appendSystemPrompt":"OLD_HOST",
        "model":{"modelId":"startup-fixture"},
        "startup":{"connection":{"apiFormat":"openai-chat","baseUrl":"http://127.0.0.1:9/v1"},
            "contextWindow":64000,"maxOutputTokens":2048,"autoCompactWindow":48000}
    })).await;
    assert_ok(&reply);
    let id = reply["result"]["sessionId"].as_str().unwrap();
    let config = client.rpc(GET, json!({"sessionId":id})).await;
    assert_eq!(config["result"]["appendSystemPrompt"], "OLD_HOST");
    deletion::turn(&mut client, id, "startup").await;
    assert_ok(
        &client
            .rpc(
                UPDATE,
                json!({
                    "sessionId":id,"expectedVersion":0,"appendSystemPrompt":"NEW_HOST"
                }),
            )
            .await,
    );
    deletion::turn(&mut client, id, "change").await;
    {
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_request(&requests[0], id, &["glob"], "OLD_HOST", "NEW_HOST");
        assert_request(&requests[1], id, &["glob"], "NEW_HOST", "OLD_HOST");
    }
    server.shutdown();
    server.join().await.unwrap();
}

async fn child_with_profile(
    server: &RunningServer,
    client: &mut Client,
    id: &str,
    at: u64,
    profile: &Value,
) -> String {
    use dim_agent_capabilities::prompt::{Prompt, PromptConfigure, PromptSourceAdoption};
    use dim_agent_runtime::PromptSourceTarget;
    use dim_agent_types::{PromptDelivery, PromptEntry, PromptScope};
    let branch = client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId":id,"parentBranchId":"main","at":at,"prompt":"early"
            }),
        )
        .await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    let session = server.agent().unwrap().get_session(id).unwrap();
    session.idle(&child).await.unwrap();
    assert_ok(
        &client
            .rpc(
                "session.agent.update",
                json!({
                    "sessionId":id,"branchId":child,"agentId":profile
                }),
            )
            .await,
    );
    let scope = PromptScope::Branch {
        timeline: child.clone(),
    };
    let target = PromptSourceTarget {
        source: "extra-rule".into(),
        scope,
    };
    session
        .line(&child)
        .unwrap()
        .service::<Prompt>()
        .unwrap()
        .configure(PromptConfigure {
            sources: vec![PromptSourceAdoption {
                entry: Some(PromptEntry {
                    source: target.source.clone(),
                    scope: target.scope.clone(),
                    version: "one".into(),
                    body: "OTHER_SOURCE".into(),
                    delivery: PromptDelivery::System,
                    order: 55,
                }),
                target,
                version: None,
            }],
            ..Default::default()
        })
        .await
        .unwrap();
    child
}

async fn profile_turn(
    client: &mut Client,
    model: &Recorder,
    id: &str,
    child: &str,
    counts: [usize; 2],
) {
    let count = model.requests.lock().unwrap().len();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId":id,"branchId":child,"text":"check the current prompt"
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":child}))
            .await,
    );
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), count + 1);
    let request = requests.last().unwrap();
    let system = serde_json::to_string(&request.system).unwrap();
    assert_eq!(
        ["OLD_HOST", "NEW_HOST"].map(|text| system.matches(text).count()),
        counts,
        "{system}"
    );
    for text in [
        "BASE_HOST",
        "CHILD_PROFILE",
        "OTHER_SOURCE",
        "# How to read your input",
    ] {
        assert_eq!(system.matches(text).count(), 1, "{system}");
    }
}

async fn child_profile(client: &mut Client) -> Value {
    let profile = client.rpc("agent.create",json!({
        "profile":{"name":"child","description":"","systemPrompt":"CHILD_PROFILE","tools":[]}
    })).await;
    assert_ok(&profile);
    profile["result"]["agentId"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_profile_on_a_zero_cut_child_keeps_the_root_prompt_replaceable() {
    let home = private_temp_dir("dh-");
    let (server, mut client, model) = product(home.path(), None).await;
    let _ = create_host(&mut client, home.path()).await;
    let profile = child_profile(&mut client).await;
    let mut sessions = Vec::new();
    for replacement in ["NEW_HOST", ""] {
        let created = client
            .rpc(
                "session.create",
                json!({
                    "cwd":home.path().join("work"),"tools":["branch"],
                    "systemPrompt":"BASE_HOST","appendSystemPrompt":"OLD_HOST"
                }),
            )
            .await;
        assert_ok(&created);
        let id = created["result"]["sessionId"].as_str().unwrap();
        let session = server.agent().unwrap().get_session(id).unwrap();
        let mut children = Vec::new();
        for at in creation_cuts(&session).await {
            let child = child_with_profile(&server, &mut client, id, at, &profile).await;
            profile_turn(&mut client, &model, id, &child, [1, 0]).await;
            children.push(child);
        }
        let changed = client
            .rpc(
                UPDATE,
                json!({
                    "sessionId":id,"expectedVersion":0,"appendSystemPrompt":replacement
                }),
            )
            .await;
        assert_ok(&changed);
        let counts = [0, usize::from(!replacement.is_empty())];
        for child in &children {
            profile_turn(&mut client, &model, id, child, counts).await;
        }
        sessions.push((
            id.to_owned(),
            children,
            changed["result"]["version"].clone(),
            counts,
        ));
    }
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    let (server, mut client, model) = product(home.path(), None).await;
    for (id, children, version, counts) in &sessions {
        for child in children {
            profile_turn(&mut client, &model, id, child, *counts).await;
        }
        assert_ok(&client.rpc(UPDATE,json!({
            "sessionId":id,"expectedVersion":version,"appendSystemPrompt":"","tools":["read"]
        })).await);
        for child in children {
            profile_turn(&mut client, &model, id, child, [0, 0]).await;
        }
    }
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    let (server, mut client, model) = product(home.path(), None).await;
    for (id, children, _, _) in sessions {
        for child in children {
            profile_turn(&mut client, &model, &id, &child, [0, 0]).await;
        }
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_children_respect_the_root_profile_visible_at_their_own_cut() {
    let home = private_temp_dir("dh-");
    let (server, mut client, _) = product(home.path(), None).await;
    let _ = create_host(&mut client, home.path()).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd":home.path().join("work"),"tools":["branch"],
                "launchId":uuid::Uuid::new_v4().to_string(),"systemPrompt":"BASE_HOST\n\nOLD_HOST"
            }),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    super::recovery::old_creation(
        home.path(),
        None,
        id,
        Some("BASE_HOST"),
        Some("OLD_HOST"),
        false,
    )
    .await;
    let (server, mut client, model) = product(home.path(), None).await;
    let profile = child_profile(&mut client).await;
    let line = json!({"sessionId":id,"branchId":"main"});
    let early = client.rpc("session.idle", line.clone()).await["result"]["sequence"]
        .as_u64()
        .unwrap();
    let matching = client.rpc("agent.create",json!({
        "profile":{"name":"matching","description":"","systemPrompt":"BASE_HOST\n\nOLD_HOST","tools":[]}
    })).await;
    assert_ok(&matching);
    assert_ok(
        &client
            .rpc(
                "session.agent.update",
                json!({
                    "sessionId":id,"branchId":"main","agentId":matching["result"]["agentId"]
                }),
            )
            .await,
    );
    let late = client.rpc("session.idle", line).await["result"]["sequence"]
        .as_u64()
        .unwrap();
    assert!(late > early);
    let old = child_with_profile(&server, &mut client, id, early, &profile).await;
    let new = child_with_profile(&server, &mut client, id, late, &profile).await;
    for branch in [&old, &new] {
        profile_turn(&mut client, &model, id, branch, [1, 0]).await;
    }
    let patch = client
        .rpc(
            UPDATE,
            json!({
                "sessionId":id,"expectedVersion":0,"appendSystemPrompt":"NEW_HOST"
            }),
        )
        .await;
    assert_ok(&patch);
    profile_turn(&mut client, &model, id, &old, [0, 1]).await;
    profile_turn(&mut client, &model, id, &new, [1, 1]).await;
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    let (server, mut client, model) = product(home.path(), None).await;
    assert_ok(&client.rpc(UPDATE,json!({
        "sessionId":id,"expectedVersion":patch["result"]["version"],"appendSystemPrompt":""
    })).await);
    profile_turn(&mut client, &model, id, &old, [0, 0]).await;
    profile_turn(&mut client, &model, id, &new, [1, 0]).await;
    server.shutdown();
    server.join().await.unwrap();
}

const ROLE_TOOLS: [&str; 4] = ["events", "goal_update", "loop", "schedule"];

fn register_role_tools(server: &RunningServer, session: &dim_agent_runtime::Session) {
    use dim_agent_capabilities::tool_registry::{ToolRegistry, definition};
    let registry = session.session_service::<ToolRegistry>().unwrap();
    for name in ROLE_TOOLS {
        let mut tool = definition(name, name, json!({"type":"object"}));
        tool.risk = Some("read".into());
        registry
            .register(
                server.root(),
                tool,
                move |_, _| {
                    Box::pin(async move { Ok(ToolResult::text(format!("handled {name}"))) })
                },
                None,
            )
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn leaders_can_only_adopt_registered_tools_eligible_for_their_interactivity() {
    let home = private_temp_dir("dh-");
    let (server, mut client, model) = product(home.path(), None).await;
    let _ = create_host(&mut client, home.path()).await;
    for interactive in [true, false] {
        let created = client
            .rpc(
                "session.create",
                json!({
                    "cwd":home.path().join("work"),"tools":["read"],"interactive":interactive,
                    "permissionPolicy":{"allowedTools":ROLE_TOOLS}
                }),
            )
            .await;
        assert_ok(&created);
        let id = created["result"]["sessionId"].as_str().unwrap();
        let session = server.agent().unwrap().get_session(id).unwrap();
        register_role_tools(&server, &session);
        assert_ok(
            &client
                .rpc(
                    UPDATE,
                    json!({
                        "sessionId":id,"expectedVersion":0,"tools":ROLE_TOOLS
                    }),
                )
                .await,
        );
        let eligible = if interactive {
            &ROLE_TOOLS[..]
        } else {
            &ROLE_TOOLS[..2]
        };
        for name in ROLE_TOOLS {
            let start = model.requests.lock().unwrap().len();
            deletion::turn(&mut client, id, &format!("tool:{name} {{}}")).await;
            let requests = model.requests.lock().unwrap();
            assert_eq!(requests.len(), start + 2);
            let mut declared: Vec<_> = requests[start]
                .tools
                .as_ref()
                .unwrap()
                .iter()
                .map(|tool| tool.name.as_str())
                .collect();
            declared.sort_unstable();
            assert_eq!(declared, eligible);
            let messages = serde_json::to_string(&requests[start + 1].messages).unwrap();
            if eligible.contains(&name) {
                assert!(messages.contains(&format!("handled {name}")), "{messages}");
            } else {
                assert!(messages.contains("Unknown tool"), "{messages}");
                assert!(!messages.contains(&format!("handled {name}")), "{messages}");
            }
        }
    }
    server.shutdown();
    server.join().await.unwrap();
}
