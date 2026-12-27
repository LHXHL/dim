use super::*;
use dim_agent_runtime::testing::chain_events;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn execution_settings_decide_the_next_process_boundary() {
    use dim_agent_capabilities::model_provider::ModelProviderPlugin;
    use dim_agent_capabilities::timeline_tree::BranchToolConfig;
    use dim_agent_capabilities::workspace_tools::WorkspaceToolsConfig;
    use dim_agent_runtime::SessionConfig;
    use dim_agent_types::{PermissionPolicy, PermissionPreset};
    use std::os::unix::fs::DirBuilderExt;

    let temp_root = {
        let var_tmp = std::path::Path::new("/var/tmp");
        let sys_tmp = std::env::temp_dir();
        if var_tmp.is_dir()
            && std::fs::canonicalize(var_tmp).ok() != std::fs::canonicalize("/tmp").ok()
        {
            var_tmp.to_path_buf()
        } else {
            sys_tmp
        }
    };
    let root = temp_root.join(format!(
        "ex-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    ));
    let home = root.join("dimcode");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&home)
        .unwrap();
    let unreadable = home.join("execution.json");
    std::fs::create_dir(&unreadable).unwrap();
    let native = home.join("rust");
    let work = root.join("work");
    std::fs::create_dir_all(work.join(".dimcode")).unwrap();
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_local_execution(
        &mut builder,
        ModelProviderPlugin::new,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: native.join("outputs"),
        },
        BranchToolConfig::default(),
    );
    dim_app_server::permissions::rules::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    let server = serve(
        builder,
        ServerConfig {
            product_home: Some(home.clone()),
            target_home: Some(native.clone()),
            unix_path: Some(native.join("daemon.sock")),
            websocket_address: Some(([127, 0, 0, 1], 0).into()),
            session_defaults: SessionConfig {
                tools: Some(vec!["exec".into()]),
                permission_policy: PermissionPolicy {
                    preset: PermissionPreset::WorkspaceWrite,
                    allowed_tools: vec!["exec".into()],
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut client = Client::new_version(&server, false, 3).await;
    for method in ["settings.read", "settings.update"] {
        assert!(
            client.features.as_array().unwrap().contains(&json!(method)),
            "{method} is not offered"
        );
    }
    let caps = dim_agent_types::CatalogCapabilities::with_limits(32000, 2048);
    let entry =
        json!({"modelId":"alpha","displayName":"alpha","status":"active","capabilities":caps});
    let provider = json!({
        "providerId": "018ec73f-0000-7000-8000-000000000002",
        "displayName": "Fixture",
        "connection": {
            "driverKind": "openai-compatible",
            "baseUrl": "https://model.example/v1",
            "auth": {"type": "bearer"},
            "credential": {"action": "set", "value": "fixture-access"}
        },
        "models": [entry],
        "enabled": true
    });
    assert_ok(&client.rpc("provider.create", provider).await);
    assert_ok(
        &client
            .rpc(
                "provider.select",
                json!({"providerId":"018ec73f-0000-7000-8000-000000000002","modelId":"alpha"}),
            )
            .await,
    );
    let created = client.rpc("session.create", json!({"cwd":work})).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = server.agent().unwrap().get_session(&sid).unwrap();
    assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);

    let branch = json!({"sessionId":sid,"branchId":"main"});
    let outside = root.join("outside.txt");
    macro_rules! run {
        ($input:expr) => {{
            assert_ok(
                &client
                    .rpc(
                        "session.submit",
                        json!({"sessionId":sid,"branchId":"main","text":format!("tool:exec {}", $input)}),
                    )
                    .await,
            );
            assert_ok(&client.rpc("session.idle", branch.clone()).await);
            chain_events(&session, "main", ..)
                .await
                .unwrap()
                .iter()
                .rev()
                .find_map(|event| match &event.kind {
                    EventKind::ToolResult(data) => Some(data.results[0].result.clone()),
                    _ => None,
                })
                .unwrap()
        }};
    }

    macro_rules! sandbox_state {
        ($expected:expr) => {{
            let marker = "<dim-state source=\"dim/settings/execution\">";
            let mut latest = None;
            for _ in 0..200 {
                latest = chain_events(&session, "main", ..)
                    .await
                    .unwrap()
                    .iter()
                    .rev()
                    .find_map(|event| match &event.kind {
                        EventKind::InputMessage(data) => data.blocks.iter().find_map(|block| {
                            matches!(block, dim_agent_types::InputBlock::Raw { text, .. }
                                if text.starts_with(marker))
                            .then(|| format!("{block:?}"))
                        }),
                        _ => None,
                    });
                if latest.as_ref().is_some_and(|text| text.contains($expected)) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            assert!(
                latest.as_ref().is_some_and(|text| text.contains($expected)),
                "expected {:?} in {latest:?}",
                $expected
            );
        }};
    }

    let unconfigured = run!(json!({"command":"printf x"}));
    assert_eq!(unconfigured.is_error, Some(true));
    assert_eq!(
        unconfigured
            .structured_content
            .as_ref()
            .and_then(|content| content.get("code"))
            .and_then(Value::as_str),
        Some("isolation_config_invalid"),
        "{unconfigured:?}"
    );
    std::fs::remove_dir(&unreadable).unwrap();

    let backend = client.rpc("host.execution.backend", json!({})).await;
    assert_ok(&backend);
    let available = backend["result"]["available"].as_bool().unwrap();
    assert_eq!(backend["result"]["strictWorkspace"], false, "{backend}");
    #[cfg(target_os = "macos")]
    let bwrap_present = false;
    #[cfg(target_os = "macos")]
    assert!(available, "macOS has the seatbelt backend: {backend}");
    #[cfg(all(unix, not(target_os = "macos")))]
    let bwrap_present = {
        use std::os::unix::fs::PermissionsExt;
        let bwrap = std::env::var_os("PATH").and_then(|path| {
            std::env::split_paths(&path)
                .map(|directory| directory.join("bwrap"))
                .find(|candidate| {
                    std::fs::metadata(candidate).is_ok_and(|metadata| {
                        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
                    })
                })
        });
        let expected = bwrap.as_ref().is_some_and(|executable| {
            std::process::Command::new(executable)
                .args([
                    "--unshare-user",
                    "--unshare-pid",
                    "--unshare-ipc",
                    "--unshare-uts",
                    "--die-with-parent",
                    "--cap-drop",
                    "ALL",
                    "--ro-bind",
                    "/",
                    "/",
                    "--proc",
                    "/proc",
                    "--dev",
                    "/dev",
                    "--tmpfs",
                    "/tmp",
                    "--",
                    "/bin/sh",
                    "-c",
                    "",
                ])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        });
        assert_eq!(available, expected, "{backend}");
        bwrap.is_some()
    };
    #[cfg(windows)]
    let bwrap_present = false;
    if !available {
        assert!(
            backend["result"]["reason"]
                .as_str()
                .is_some_and(|reason| !reason.is_empty()),
            "{backend}"
        );
    }

    let initial = client
        .rpc(
            "settings.read",
            json!({"source":"execution","scope":"user"}),
        )
        .await;
    assert_ok(&initial);
    assert_eq!(
        initial["result"]["document"],
        json!({"sandbox": true, "network": true, "strict": false})
    );
    let first = initial["result"]["revision"].clone();
    let sandboxed = client
        .rpc(
            "settings.update",
            json!({"source":"execution","scope":"user","expectedRevision":first,"document":{"sandbox":true,"network":false}}),
        )
        .await;
    assert_ok(&sandboxed);
    assert_eq!(
        sandboxed["result"]["document"],
        json!({"sandbox": true, "network": false, "strict": false})
    );
    assert_ne!(sandboxed["result"]["revision"], first);
    assert_eq!(
        client
            .rpc(
                "settings.update",
                json!({"source":"execution","scope":"user","expectedRevision":first,"document":{"sandbox":false,"network":false}}),
            )
            .await["error"]["data"]["appError"],
        "settings_conflict"
    );

    let rejected = run!(json!({"command":"printf x","sandbox":"host"}));
    assert_eq!(rejected.is_error, Some(true));
    assert!(
        matches!(
            &rejected.content,
            dim_agent_types::ToolContent::Text(text) if text.contains("exec accepts command")
        ),
        "{:?}",
        rejected.content
    );

    let mut revision = sandboxed["result"]["revision"].clone();
    if available {
        sandbox_state!("Network: off");
        let denied = run!(json!({"command": format!(
            "printf hidden > {} && printf inside > inside.txt",
            outside.display()
        )}));
        assert_eq!(denied.is_error, Some(true));
        assert!(!outside.exists(), "the sandbox let a write out");
        assert!(!work.join("inside.txt").exists());
        assert!(
            !format!("{:?}", denied.content).contains("sandbox"),
            "command output is not annotated: {:?}",
            denied.content
        );

        let allowed = run!(json!({"command":"printf inside > inside.txt"}));
        assert_eq!(allowed.is_error, None);
        assert_eq!(
            std::fs::read_to_string(work.join("inside.txt")).unwrap(),
            "inside"
        );

        let networked = client
            .rpc(
                "settings.update",
                json!({"source":"execution","scope":"user","expectedRevision":revision,"document":{"sandbox":true,"network":true}}),
            )
            .await;
        assert_ok(&networked);
        assert_eq!(
            networked["result"]["document"],
            json!({"sandbox": true, "network": true, "strict": false})
        );
        revision = networked["result"]["revision"].clone();
        sandbox_state!("Network: on");
        let denied = run!(json!({"command": format!(
            "printf hidden > {} && printf inside > networked.txt",
            outside.display()
        )}));
        assert_eq!(denied.is_error, Some(true), "Network widened file access");
        assert!(!outside.exists(), "the sandbox let a write out");
        assert!(!work.join("networked.txt").exists());
        let allowed = run!(json!({"command":"printf inside > networked.txt"}));
        assert_eq!(allowed.is_error, None);

        let other = client.rpc("session.create", json!({"cwd":work})).await;
        assert_ok(&other);
        let mut attached = Vec::new();
        for (session, text) in [
            (&json!(sid), "own-file"),
            (&other["result"]["sessionId"], "other-file"),
        ] {
            let put = client
                .rpc("attachment.put", json!({"sessionId":session,"text":text}))
                .await;
            assert_ok(&put);
            attached.push(put["result"]["path"].as_str().unwrap().to_owned());
        }
        let [own, foreign] = attached.try_into().unwrap();
        assert!(
            std::path::Path::new(&own).starts_with(home.canonicalize().unwrap()),
            "{own}"
        );
        let read = run!(json!({"command": format!("cat '{own}'")}));
        assert_eq!(read.is_error, None, "{read:?}");
        assert!(
            format!("{:?}", read.content).contains("own-file"),
            "{read:?}"
        );
        let secret = home.join("auth.json");
        std::fs::write(&secret, "secret").unwrap();
        for command in [
            format!("cat '{foreign}'"),
            format!("cat '{}'", secret.display()),
            format!("chmod u+w '{own}' && printf changed > '{own}'"),
        ] {
            let denied = run!(json!({"command": command}));
            assert_eq!(denied.is_error, Some(true), "{command}: {denied:?}");
            assert!(!format!("{:?}", denied.content).contains("other-file"));
        }
        assert_eq!(std::fs::read_to_string(&own).unwrap(), "own-file");
        let long = run!(json!({"command":"seq 1 100000"}));
        assert_eq!(long.is_error, None, "{long:?}");
        let saved = std::fs::read_dir(native.join("outputs").join(&sid))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.extension().is_some_and(|extension| extension == "log"))
            .expect("a long output is saved to a file");
        let read = run!(json!({"command": format!("tail -n 1 '{}'", saved.display())}));
        assert_eq!(read.is_error, None, "{read:?}");
        let forked = client
            .rpc(
                "session.fork",
                json!({"sessionId":sid,"at":session.sequence("main").unwrap()}),
            )
            .await;
        assert_ok(&forked);
        let fork_id = forked["result"]["sessionId"].as_str().unwrap().to_owned();
        assert_ok(
            &client
                .rpc("session.attach", json!({"sessionId":fork_id}))
                .await,
        );
        let fork = server.agent().unwrap().get_session(&fork_id).unwrap();
        macro_rules! run_in_fork {
            ($command:expr) => {{
                let before = fork.sequence("main").unwrap();
                let input = json!({"command": $command});
                assert_ok(
                    &client
                        .rpc(
                            "session.submit",
                            json!({"sessionId":fork_id,"branchId":"main","text":format!("tool:exec {input}")}),
                        )
                        .await,
                );
                assert_ok(
                    &client
                        .rpc("session.idle", json!({"sessionId":fork_id,"branchId":"main"}))
                        .await,
                );
                chain_events(&fork, "main", before + 1..)
                    .await
                    .unwrap()
                    .iter()
                    .find_map(|event| match &event.kind {
                        EventKind::ToolResult(data) => Some(data.results[0].result.clone()),
                        _ => None,
                    })
                    .expect("the fork ran the command")
            }};
        }
        let inherited = run_in_fork!(format!("tail -n 1 '{}'", saved.display()));
        assert_eq!(inherited.is_error, None, "{inherited:?}");
        assert!(format!("{:?}", inherited.content).contains("100000"));
        let changed = run_in_fork!(format!("printf x >> '{}'", saved.display()));
        assert_eq!(changed.is_error, Some(true), "{changed:?}");

        std::fs::remove_file(&saved).unwrap();
        std::os::unix::fs::symlink(&secret, &saved).unwrap();
        let read_link = format!("cat '{}'", saved.display());
        for denied in [run!(json!({"command": read_link})), run_in_fork!(read_link)] {
            assert_eq!(
                denied.is_error,
                Some(true),
                "a link in saved output opened a credential: {denied:?}"
            );
        }

        let current_perm = client.rpc("session.permission.get", branch.clone()).await;
        assert_ok(&current_perm);
        let perm_v = current_perm["result"]["version"].as_u64().unwrap();
        assert_ok(
            &client
                .rpc(
                    "session.permission.update",
                    json!({
                        "sessionId": sid,
                        "branchId": "main",
                        "expectedVersion": perm_v,
                        "policy": {"preset": "full-access"}
                    }),
                )
                .await,
        );
        sandbox_state!("run without a sandbox");
        let full_outside = root.join("full-access-outside.txt");
        let full_written =
            run!(json!({"command": format!("printf full > {}", full_outside.display())}));
        assert_eq!(full_written.is_error, None, "{full_written:?}");
        assert_eq!(std::fs::read_to_string(&full_outside).unwrap(), "full");
        let current_perm = client.rpc("session.permission.get", branch.clone()).await;
        assert_ok(&current_perm);
        let perm_v = current_perm["result"]["version"].as_u64().unwrap();
        assert_ok(
            &client
                .rpc(
                    "session.permission.update",
                    json!({
                        "sessionId": sid,
                        "branchId": "main",
                        "expectedVersion": perm_v,
                        "policy": {"preset": "workspace-write", "allowedTools": ["exec"]}
                    }),
                )
                .await,
        );
    } else if bwrap_present {
        let refused = run!(json!({"command":"printf x"}));
        assert_eq!(refused.is_error, Some(true), "{refused:?}");
        assert_eq!(
            refused
                .structured_content
                .as_ref()
                .and_then(|content| content.get("code"))
                .and_then(Value::as_str),
            Some("isolation_unavailable"),
            "{refused:?}"
        );
    } else {
        let degraded = run!(json!({"command":"printf x"}));
        assert_eq!(degraded.is_error, None, "{degraded:?}");
        let strict_doc = client
            .rpc(
                "settings.update",
                json!({"source":"execution","scope":"user","expectedRevision":revision,"document":{"sandbox":true,"network":false,"strict":true}}),
            )
            .await;
        assert_ok(&strict_doc);
        revision = strict_doc["result"]["revision"].clone();
        let unavailable = run!(json!({"command":"printf x"}));
        assert_eq!(
            unavailable
                .structured_content
                .as_ref()
                .and_then(|content| content.get("code"))
                .and_then(Value::as_str),
            Some("isolation_unavailable"),
            "{unavailable:?}"
        );
    }

    let unsandboxed = client
        .rpc(
            "settings.update",
            json!({"source":"execution","scope":"user","expectedRevision":revision,"document":{"sandbox":false,"network":false}}),
        )
        .await;
    assert_ok(&unsandboxed);
    let written = run!(json!({"command": format!("printf visible > {}", outside.display())}));
    assert_eq!(written.is_error, None);
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "visible");

    let opted_in = client
        .rpc(
            "settings.update",
            json!({
                "source": "execution",
                "scope": "user",
                "expectedRevision": unsandboxed["result"]["revision"],
                "document": {"sandbox": false, "network": false, "env": ["DIM_OPTIN_VAR"]}
            }),
        )
        .await;
    assert_ok(&opted_in);
    assert_eq!(
        opted_in["result"]["document"],
        json!({"sandbox": false, "network": false, "strict": false, "env": ["DIM_OPTIN_VAR"]})
    );
    let invalid_env = client
        .rpc(
            "settings.update",
            json!({
                "source": "execution",
                "scope": "user",
                "expectedRevision": opted_in["result"]["revision"],
                "document": {"sandbox": false, "network": false, "env": ["BAD=VALUE"]}
            }),
        )
        .await;
    assert!(invalid_env.get("error").is_some(), "{invalid_env}");

    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approval_review_settings_and_decision_model_query_flow() {
    use dim_agent_capabilities::model_provider::ModelProviderPlugin;
    use dim_agent_capabilities::timeline_tree::BranchToolConfig;
    use dim_agent_capabilities::workspace_tools::WorkspaceToolsConfig;
    use std::os::unix::fs::DirBuilderExt;

    let root = std::path::PathBuf::from("/tmp").join(format!(
        "ar-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    ));
    let home = root.join("dimcode");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&home)
        .unwrap();
    let native = home.join("rust");
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_local_execution(
        &mut builder,
        ModelProviderPlugin::new,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: native.join("outputs"),
        },
        BranchToolConfig::default(),
    );
    dim_app_server::permissions::rules::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    let server = serve(
        builder,
        ServerConfig {
            product_home: Some(home.clone()),
            target_home: Some(native.clone()),
            unix_path: Some(native.join("daemon.sock")),
            websocket_address: Some(([127, 0, 0, 1], 0).into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut client = Client::new_version(&server, false, 3).await;

    let initial_rules = client.rpc("permission.rules", json!({})).await;
    assert_ok(&initial_rules);

    let review_read = client
        .rpc(
            "settings.read",
            json!({"source": "approval-review", "scope": "user"}),
        )
        .await;
    assert_ok(&review_read);
    let revision = review_read["result"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    let updated = client
        .rpc(
            "settings.update",
            json!({
                "source": "approval-review",
                "scope": "user",
                "expectedRevision": revision,
                "document": {
                    "model": {"providerId": "openai-fix", "modelId": "gpt-mini"},
                    "decisionModel": {"providerId": "jev-fix", "modelId": "jev-fast"}
                }
            }),
        )
        .await;
    assert_ok(&updated);
    let review_after = client
        .rpc(
            "settings.read",
            json!({"source": "approval-review", "scope": "user"}),
        )
        .await;
    assert_ok(&review_after);
    assert_eq!(
        review_after["result"]["document"],
        json!({
            "model": {"providerId": "openai-fix", "modelId": "gpt-mini"},
            "decisionModel": {"providerId": "jev-fix", "modelId": "jev-fast"}
        })
    );
    assert_ne!(review_after["result"]["revision"], revision);
    let rules_after = client.rpc("permission.rules", json!({})).await;
    assert_ok(&rules_after);
    assert_eq!(
        rules_after["result"]["revision"], initial_rules["result"]["revision"],
        "approval-review.json updates must stay decoupled from permission.json"
    );

    let caps = dim_agent_types::CatalogCapabilities::with_limits(32000, 2048);
    assert_ok(
        &client
            .rpc(
                "provider.create",
                json!({
                    "providerId": "018ec73f-0000-7000-8000-000000000010",
                    "displayName": "Jev Decision",
                    "connection": {
                        "driverKind": "jev",
                        "baseUrl": "https://jev.example/v1",
                        "auth": {"type": "bearer"},
                        "credential": {"action": "set", "value": "jev-key"}
                    },
                    "models": [{
                        "modelId": "jev-fast",
                        "displayName": "Jev Fast",
                        "status": "active",
                        "capabilities": caps
                    }],
                    "enabled": true
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "provider.create",
                json!({
                    "providerId": "018ec73f-0000-7000-8000-000000000011",
                    "displayName": "OpenAI Chat",
                    "connection": {
                        "driverKind": "openai-responses",
                        "baseUrl": "https://openai.example/v1",
                        "auth": {"type": "bearer"},
                        "credential": {"action": "set", "value": "oa-key"}
                    },
                    "models": [{
                        "modelId": "gpt-mini",
                        "displayName": "GPT Mini",
                        "status": "active",
                        "capabilities": caps
                    }],
                    "enabled": true
                }),
            )
            .await,
    );

    let chat_page = client
        .rpc("provider.models.query", json!({"selectableOnly": true}))
        .await;
    assert_ok(&chat_page);
    let chat_ids: Vec<&str> = chat_page["result"]["models"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["model"]["id"].as_str())
        .collect();
    assert!(chat_ids.contains(&"gpt-mini"), "{chat_ids:?}");
    assert!(
        !chat_ids.contains(&"jev-fast"),
        "decision-only jev model must not appear in chat selectableOnly picker: {chat_ids:?}"
    );

    let decision_page = client
        .rpc("provider.models.query", json!({"decisionOnly": true}))
        .await;
    assert_ok(&decision_page);
    let decision_ids: Vec<&str> = decision_page["result"]["models"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["model"]["id"].as_str())
        .collect();
    assert!(
        decision_ids.contains(&"jev-fast"),
        "jev decision model must appear in decisionOnly query: {decision_ids:?}"
    );
    assert!(
        decision_ids.contains(&"gpt-mini"),
        "openai decision-capable model must appear in decisionOnly query: {decision_ids:?}"
    );

    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&root);
}
