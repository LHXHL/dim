use super::*;
use dim_agent_runtime::testing::{branch_events, chain_events};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_grant_admits_the_next_write_until_it_is_removed() {
    use dim_agent_capabilities::{
        model_provider::ModelProviderPlugin, workspace_tools::WorkspaceToolsConfig,
    };
    use dim_agent_runtime::SessionConfig;
    use dim_agent_types::{PermissionPolicy, PermissionPreset};
    use std::os::unix::fs::DirBuilderExt;

    let home = std::path::PathBuf::from("/tmp").join(format!("dg-{}", uuid::Uuid::new_v4()));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&home)
        .unwrap();
    let home = home.canonicalize().unwrap();
    let product_home = home.join("dimcode");
    let native = product_home.join("rust");
    let work = home.join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(&product_home).unwrap();
    let outside = home.join("outside.txt");
    let read_outside = home.join("read-outside.txt");
    std::fs::write(&read_outside, "read grant target").unwrap();
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_local_execution(
        &mut builder,
        ModelProviderPlugin::new,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: native.join("outputs"),
        },
        dim_agent_capabilities::timeline_tree::BranchToolConfig::default(),
    );
    dim_app_server::permissions::rules::install(&mut builder);
    dim_app_server::permissions::session_grants::install(&mut builder);
    dim_agent_capabilities::permission::file_access::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    let server = serve(
        builder,
        ServerConfig {
            product_home: Some(product_home),
            target_home: Some(native.clone()),
            managed_provider: Some(managed_provider::approval_provider()),
            unix_path: Some(native.join("daemon.sock")),
            websocket_address: Some(([127, 0, 0, 1], 0).into()),
            session_defaults: SessionConfig {
                tools: Some(vec!["read".into(), "write".into()]),
                permission_policy: PermissionPolicy {
                    preset: PermissionPreset::WorkspaceWrite,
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
    let caps = dim_agent_types::CatalogCapabilities::with_limits(32000, 2048);
    let entry =
        json!({"modelId":"alpha","displayName":"alpha","status":"active","capabilities":caps});
    assert_ok(&client.rpc("provider.create",json!({"providerId":"018ec73f-0000-7000-8000-000000000001","displayName":"Fixture","connection":{"driverKind":"openai-compatible","baseUrl":"https://model.example/v1","auth":{"type":"bearer"},"credential":{"action":"set","value":"fixture-access"}},"models":[entry],"enabled":true})).await);
    assert_ok(
        &client
            .rpc(
                "provider.select",
                json!({"providerId":"018ec73f-0000-7000-8000-000000000001","modelId":"alpha"}),
            )
            .await,
    );
    let created = client.rpc("session.create", json!({"cwd":work})).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = server.agent().unwrap().get_session(&sid).unwrap();
    let branch = json!({"sessionId":sid,"branchId":"main"});
    assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);

    for method in ["session.grants.list", "session.grants.lookup"] {
        let reply = client.rpc(method, json!({"sessionId":sid})).await;
        assert_eq!(
            reply["error"]["data"]["appError"], "unknown_method",
            "{reply}"
        );
    }

    assert_ok(
        &client
            .rpc(
                "session.grants.add",
                json!({"sessionId":sid,"path":"../outside.txt","kind":"file","mode":"write"}),
            )
            .await,
    );
    let write = json!({
        "sessionId":sid,"branchId":"main",
        "text":format!("tool:write {}", json!({"path":outside,"content":"granted"}))
    });
    assert_ok(&client.rpc("session.submit", write).await);
    assert_ok(&client.rpc("session.idle", branch.clone()).await);
    let result = chain_events(&session, "main", ..)
        .await
        .unwrap()
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::ToolResult(data) => Some(data.results[0].result.clone()),
            _ => None,
        })
        .unwrap();
    assert_ne!(result.is_error, Some(true), "{result:?}");
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "granted");
    assert_eq!(approval_requests(&session).await, 0);

    assert_ok(
        &client
            .rpc(
                "session.grants.remove",
                json!({"sessionId":sid,"path":"../outside.txt"}),
            )
            .await,
    );
    let write = json!({
        "sessionId":sid,"branchId":"main",
        "text":format!("tool:write {}", json!({"path":outside,"content":"again"}))
    });
    assert_ok(&client.rpc("session.submit", write).await);
    let approval = client.notice("approval.request").await;
    let mut bound = managed_provider::bound_client(&server).await;
    assert_ok(&bound.rpc("session.attach", json!({"sessionId":sid})).await);
    let replay = bound.notice("approval.request").await;
    assert_eq!(
        replay["params"]["requestId"],
        approval["params"]["requestId"]
    );
    assert_ok(
        &bound
            .rpc(
                "approval.respond",
                json!({"sessionId":sid,"branchId":"main","requestId":approval["params"]["requestId"],"decision":"deny"}),
            )
            .await,
    );
    assert_ok(&client.rpc("session.idle", branch.clone()).await);
    assert_eq!(approval_requests(&session).await, 1);
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "granted");

    let read = json!({
        "sessionId":sid,"branchId":"main",
        "text":format!("tool:read {}", json!({"path":read_outside}))
    });
    assert_ok(&client.rpc("session.submit", read.clone()).await);
    let approval = client.notice("approval.request").await;
    assert_eq!(approval["params"]["call"]["name"], "read");
    assert!(
        approval["params"]["reason"]
            .as_str()
            .unwrap()
            .contains(&read_outside.to_string_lossy().to_string()),
        "{}",
        approval["params"]["reason"]
    );
    assert_ok(
        &client
            .rpc(
                "session.grants.add",
                json!({"sessionId":sid,"path":read_outside,"kind":"file","mode":"read"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "approval.respond",
                json!({"sessionId":sid,"branchId":"main","requestId":approval["params"]["requestId"],"decision":"allow"}),
            )
            .await,
    );
    assert_ok(&client.rpc("session.idle", branch.clone()).await);
    let result = chain_events(&session, "main", ..)
        .await
        .unwrap()
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::ToolResult(data) => Some(data.results[0].result.clone()),
            _ => None,
        })
        .unwrap();
    assert_ne!(result.is_error, Some(true), "{result:?}");
    let dim_agent_types::ToolContent::Text(read_content) = &result.content else {
        panic!("text result expected: {result:?}");
    };
    assert!(read_content.contains("read grant target"), "{read_content}");

    let before = approval_requests(&session).await;
    assert_ok(&client.rpc("session.submit", read).await);
    assert_ok(&client.rpc("session.idle", branch).await);
    assert_eq!(approval_requests(&session).await, before);

    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&home);
}

async fn approval_requests(session: &dim_agent_runtime::Session) -> usize {
    branch_events(session, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter(|event| matches!(event.kind, EventKind::ApprovalRequest(_)))
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workspace_grants_dimcode_home_protection_request_resource_access_and_no_auto_rerun() {
    use dim_agent_capabilities::{
        model_provider::ModelProviderPlugin,
        permission::approval::{Approval, DecideError, DecideRequest},
        permission::{Decision, DecisionRequest, Permission},
        workspace_tools::{REQUEST_RESOURCE_ACCESS_TOOL, WorkspaceToolsConfig},
    };
    use dim_agent_runtime::SessionConfig;
    use dim_agent_types::{ApprovalCallData, ApprovalDecision, PermissionPolicy, PermissionPreset};
    use std::{
        os::unix::fs::DirBuilderExt,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let root = std::path::PathBuf::from("/var/tmp").join(format!(
        "wg-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    ));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&root)
        .unwrap();
    let root = root.canonicalize().unwrap();
    let product_home = root.join("dimcode");
    let native = product_home.join("rust");
    let work = root.join("work");
    let worktree = product_home.join("worktrees/t1/repo");
    let outside_dir = root.join("outside");
    let late_dir = root.join("late-cancel");
    for dir in [&product_home, &work, &worktree, &outside_dir, &late_dir] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_local_execution(
        &mut builder,
        ModelProviderPlugin::new,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: native.join("outputs"),
        },
        dim_agent_capabilities::timeline_tree::BranchToolConfig::default(),
    );
    dim_app_server::permissions::rules::install(&mut builder);
    dim_app_server::permissions::session_grants::install(&mut builder);
    dim_agent_capabilities::permission::file_access::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    let server = serve(
        builder,
        ServerConfig {
            product_home: Some(product_home.clone()),
            target_home: Some(native.clone()),
            managed_provider: Some(managed_provider::approval_provider()),
            unix_path: Some(native.join("daemon.sock")),
            websocket_address: Some(([127, 0, 0, 1], 0).into()),
            session_defaults: SessionConfig {
                tools: Some(vec![
                    "read".into(),
                    "write".into(),
                    "exec".into(),
                    REQUEST_RESOURCE_ACCESS_TOOL.into(),
                ]),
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
    let mut client = Client::new_version(&server, false, 4).await;
    let caps = dim_agent_types::CatalogCapabilities::with_limits(32000, 2048);
    let entry =
        json!({"modelId":"alpha","displayName":"alpha","status":"active","capabilities":caps});
    assert_ok(&client.rpc("provider.create",json!({"providerId":"018ec73f-0000-7000-8000-000000000099","displayName":"Fixture","connection":{"driverKind":"openai-compatible","baseUrl":"https://model.example/v1","auth":{"type":"bearer"},"credential":{"action":"set","value":"fixture-access"}},"models":[entry],"enabled":true})).await);
    assert_ok(
        &client
            .rpc(
                "provider.select",
                json!({"providerId":"018ec73f-0000-7000-8000-000000000099","modelId":"alpha"}),
            )
            .await,
    );

    let created = client.rpc("session.create", json!({"cwd":work})).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = server.agent().unwrap().get_session(&sid).unwrap();
    let branch = json!({"sessionId":sid,"branchId":"main"});
    assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);

    let latest_tool_result = |session: &dim_agent_runtime::Session| {
        let session = session.clone();
        async move {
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
        }
    };

    for bad_path in [
        product_home.join("hooks.json"),
        product_home.clone(),
        root.clone(),
    ] {
        let session_reject = client
            .rpc(
                "session.grants.add",
                json!({"sessionId":sid,"path":bad_path,"kind":"dir","mode":"write"}),
            )
            .await;
        assert!(session_reject.get("error").is_some(), "{session_reject}");
        let ws_reject = client
            .rpc(
                "workspace.grants.add",
                json!({"workspaceRoot":work,"path":bad_path,"kind":"dir","mode":"write"}),
            )
            .await;
        assert!(ws_reject.get("error").is_some(), "{ws_reject}");
    }

    let dim_hooks = product_home.join("hooks.json");
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":sid,"branchId":"main","text":format!("tool:write {}", json!({"path":dim_hooks,"content":"pwn"}))}),
            )
            .await,
    );
    assert_ok(&client.rpc("session.idle", branch.clone()).await);
    let denied_dim_write = latest_tool_result(&session).await;
    assert_eq!(
        denied_dim_write.is_error,
        Some(true),
        "{denied_dim_write:?}"
    );
    assert!(
        !dim_hooks.exists(),
        "DIMCODE_HOME write must be hard-denied under WorkspaceWrite"
    );

    let wt_created = client.rpc("session.create", json!({"cwd":worktree})).await;
    assert_ok(&wt_created);
    let wt_sid = wt_created["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let wt_session = server.agent().unwrap().get_session(&wt_sid).unwrap();
    let wt_file = worktree.join("allowed.txt");
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":wt_sid,"branchId":"main","text":format!("tool:write {}", json!({"path":wt_file,"content":"wt-ok"}))}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId":wt_sid,"branchId":"main"}),
            )
            .await,
    );
    let wt_res = latest_tool_result(&wt_session).await;
    assert_ne!(wt_res.is_error, Some(true), "{wt_res:?}");
    assert_eq!(std::fs::read_to_string(&wt_file).unwrap(), "wt-ok");

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": sid,
                    "branchId": "main",
                    "text": format!("tool:{REQUEST_RESOURCE_ACCESS_TOOL} {}", json!({
                        "path": dim_hooks,
                        "kind": "file",
                        "mode": "write",
                        "reason": "attempt product home write"
                    }))
                }),
            )
            .await,
    );
    assert_ok(&client.rpc("session.idle", branch.clone()).await);
    let denied_req = latest_tool_result(&session).await;
    assert_eq!(denied_req.is_error, Some(true), "{denied_req:?}");
    assert_eq!(approval_requests(&session).await, 0);

    let non_interactive = client
        .rpc("session.create", json!({"cwd":work,"interactive":false}))
        .await;
    assert_ok(&non_interactive);
    let ni_sid = non_interactive["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let ni_session = server.agent().unwrap().get_session(&ni_sid).unwrap();
    let ni_perm = ni_session
        .line("main")
        .unwrap()
        .service::<Permission>()
        .unwrap();
    let ni_decision = ni_perm
        .decide(
            DecisionRequest {
                call: ApprovalCallData {
                    name: REQUEST_RESOURCE_ACCESS_TOOL.into(),
                    input: serde_json::from_value(json!({
                        "path": outside_dir,
                        "kind": "dir",
                        "mode": "read",
                        "reason": "headless request"
                    }))
                    .unwrap(),
                },
                risk: None,
            },
            Arc::new(|| Box::pin(std::future::pending())),
        )
        .await
        .unwrap();
    assert!(
        matches!(ni_decision, Decision::Deny { .. }),
        "{ni_decision:?}"
    );

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": sid,
                    "branchId": "main",
                    "text": format!("tool:{REQUEST_RESOURCE_ACCESS_TOOL} {}", json!({
                        "path": outside_dir,
                        "kind": "dir",
                        "mode": "write",
                        "reason": "write test output"
                    }))
                }),
            )
            .await,
    );
    let approval = client.notice("approval.request").await;
    assert_eq!(
        approval["params"]["call"]["name"],
        REQUEST_RESOURCE_ACCESS_TOOL
    );
    let req_id = approval["params"]["requestId"].as_str().unwrap().to_owned();

    let branch_approval = session.line("main").unwrap().service::<Approval>().unwrap();
    let mut bound = managed_provider::bound_client(&server).await;
    assert_ok(&bound.rpc("session.attach", json!({"sessionId":sid})).await);
    let grants = || {
        rusqlite::Connection::open_with_flags(
            native.join("dimcode.sqlite"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
        .query_row(
            "SELECT (SELECT count(*) FROM session_grants), (SELECT count(*) FROM workspace_grants)",
            [],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )
        .unwrap()
    };
    assert_eq!(grants(), (0, 0));
    for scope in ["session", "workspace"] {
        let rejected=bound.rpc("approval.respond",json!({"sessionId":sid,"branchId":"main","requestId":req_id,"decision":"allow","grantScope":scope})).await;
        assert_eq!(
            rejected["error"]["data"]["appError"], "invalid_params",
            "{rejected}"
        );
        assert!(
            branch_approval
                .pending()
                .iter()
                .any(|item| item.approval_id == req_id)
        );
        assert_eq!(grants(), (0, 0));
    }
    drop(bound);
    let delegated_err = branch_approval
        .decide(DecideRequest::delegated(
            req_id.clone(),
            ApprovalDecision::Allow,
        ))
        .await;
    assert_eq!(delegated_err, Err(DecideError::HumanRequired));

    let current_perm = client.rpc("session.permission.get", branch.clone()).await;
    assert_ok(&current_perm);
    let perm_v = current_perm["result"]["version"].as_u64().unwrap();
    let to_full = client
        .rpc(
            "session.permission.update",
            json!({
                "sessionId": sid,
                "branchId": "main",
                "expectedVersion": perm_v,
                "policy": {"preset": "full-access"}
            }),
        )
        .await;
    assert_ok(&to_full);
    assert!(
        branch_approval
            .pending()
            .iter()
            .any(|item| item.approval_id == req_id),
        "switching permission preset to full-access while pending must never auto-allow request_resource_access"
    );

    assert_ok(
        &client
            .rpc(
                "approval.respond",
                json!({
                    "sessionId": sid,
                    "branchId": "main",
                    "requestId": req_id,
                    "decision": "allow"
                }),
            )
            .await,
    );
    assert_ok(&client.rpc("session.idle", branch.clone()).await);
    let unpersisted = latest_tool_result(&session).await;
    assert_eq!(
        unpersisted.is_error,
        Some(true),
        "allow without persisted grant must return explicit error: {unpersisted:?}"
    );

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": sid,
                    "branchId": "main",
                    "text": format!("tool:{REQUEST_RESOURCE_ACCESS_TOOL} {}", json!({
                        "path": late_dir,
                        "kind": "dir",
                        "mode": "write",
                        "reason": "cancelled request"
                    }))
                }),
            )
            .await,
    );
    let cancel_approval = client.notice("approval.request").await;
    let cancel_req_id = cancel_approval["params"]["requestId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(&client.rpc("session.stop", branch.clone()).await);
    assert_ok(&client.rpc("session.idle", branch.clone()).await);
    let late_reply = client
        .rpc(
            "approval.respond",
            json!({
                "sessionId": sid,
                "branchId": "main",
                "requestId": cancel_req_id,
                "decision": "allow",
                "grantScope": "workspace"
            }),
        )
        .await;
    assert!(late_reply.get("error").is_some(), "{late_reply}");
    let listed_after_late = client
        .rpc("workspace.grants.list", json!({"workspaceRoot": work}))
        .await;
    assert_ok(&listed_after_late);
    assert_eq!(listed_after_late["result"]["grants"], json!([]));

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

    let backend = client.rpc("host.execution.backend", json!({})).await;
    assert_ok(&backend);
    if backend["result"]["available"].as_bool() == Some(true) {
        let hits = Arc::new(AtomicUsize::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let counter = hits.clone();
        let server_task = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                counter.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 512];
                let _ = socket.read(&mut buf).await;
                let _ = socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await;
            }
        });
        let probe_file = outside_dir.join("probe.txt");
        let cmd = format!(
            "python3 -c \"import urllib.request; urllib.request.urlopen('http://127.0.0.1:{}').read()\" && printf side-effect > '{}'",
            addr.port(),
            probe_file.display()
        );
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({"sessionId":sid,"branchId":"main","text":format!("tool:exec {}", json!({"command":cmd,"title":"Counter probe"}))}),
                )
                .await,
        );
        assert_ok(&client.rpc("session.idle", branch.clone()).await);
        let failed_exec = latest_tool_result(&session).await;
        assert_eq!(failed_exec.is_error, Some(true), "{failed_exec:?}");
        assert!(!probe_file.exists());
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "sandboxed command must never auto-rerun after denial"
        );

        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({
                        "sessionId": sid,
                        "branchId": "main",
                        "text": format!("tool:{REQUEST_RESOURCE_ACCESS_TOOL} {}", json!({
                            "path": outside_dir,
                            "kind": "dir",
                            "mode": "write",
                            "reason": "allow outside output"
                        }))
                    }),
                )
                .await,
        );
        let grant_approval = client.notice("approval.request").await;
        assert_ok(
            &client
                .rpc(
                    "approval.respond",
                    json!({
                        "sessionId": sid,
                        "branchId": "main",
                        "requestId": grant_approval["params"]["requestId"],
                        "decision": "allow",
                        "grantScope": "workspace"
                    }),
                )
                .await,
        );
        assert_ok(&client.rpc("session.idle", branch.clone()).await);
        let granted_res = latest_tool_result(&session).await;
        assert_ne!(granted_res.is_error, Some(true), "{granted_res:?}");
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "granting access must not automatically rerun the prior command"
        );

        let listed = client
            .rpc("workspace.grants.list", json!({"workspaceRoot": work}))
            .await;
        assert_ok(&listed);
        assert_eq!(
            listed["result"]["grants"],
            json!([{
                "workspaceRoot": work,
                "path": outside_dir,
                "kind": "dir",
                "mode": "write"
            }])
        );

        assert_ok(
            &client
                .rpc(
                    "workspace.grants.add",
                    json!({"workspaceRoot": work, "path": outside_dir, "kind": "dir", "mode": "read"}),
                )
                .await,
        );
        let listed_no_downgrade = client
            .rpc("workspace.grants.list", json!({"workspaceRoot": work}))
            .await;
        assert_ok(&listed_no_downgrade);
        assert_eq!(
            listed_no_downgrade["result"]["grants"][0]["mode"],
            json!("write"),
            "workspace.grants.add must not downgrade write to read"
        );

        let before_repeat = approval_requests(&session).await;
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({
                        "sessionId": sid,
                        "branchId": "main",
                        "text": format!("tool:{REQUEST_RESOURCE_ACCESS_TOOL} {}", json!({
                            "path": outside_dir,
                            "kind": "dir",
                            "mode": "write",
                            "reason": "already granted"
                        }))
                    }),
                )
                .await,
        );
        assert_ok(&client.rpc("session.idle", branch.clone()).await);
        assert_eq!(approval_requests(&session).await, before_repeat);
        let repeat_res = latest_tool_result(&session).await;
        assert_ne!(repeat_res.is_error, Some(true), "{repeat_res:?}");

        let second_created = client.rpc("session.create", json!({"cwd":work})).await;
        assert_ok(&second_created);
        let sid2 = second_created["result"]["sessionId"]
            .as_str()
            .unwrap()
            .to_owned();
        let session2 = server.agent().unwrap().get_session(&sid2).unwrap();
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({"sessionId":sid2,"branchId":"main","text":format!("tool:exec {}", json!({"command":cmd,"title":"Counter rerun"}))}),
                )
                .await,
        );
        assert_ok(
            &client
                .rpc("session.idle", json!({"sessionId":sid2,"branchId":"main"}))
                .await,
        );
        let ok_exec = latest_tool_result(&session2).await;
        assert_ne!(ok_exec.is_error, Some(true), "{ok_exec:?}");
        assert_eq!(std::fs::read_to_string(&probe_file).unwrap(), "side-effect");
        assert_eq!(hits.load(Ordering::SeqCst), 2);

        let shell_session = session2
            .line("main")
            .unwrap()
            .service::<dim_agent_capabilities::shell::session::ShellSession>()
            .unwrap();
        let shell_file = outside_dir.join("shell-granted.txt");
        let shell_revoked = outside_dir.join("shell-revoked.txt");
        let shell_ok = shell_session
            .run_command(
                dim_agent_capabilities::shell::session::ShellCommandRequest {
                    command: format!("printf shell-ok > '{}'", shell_file.display()),
                    title: Some("Shell write granted".into()),
                    context: dim_agent_capabilities::shell::session::CallContext {
                        turn_id: "t-shell-1".into(),
                        request_id: "r-shell-1".into(),
                        call_id: "c-shell-1".into(),
                    },
                    timeout_ms: 15_000,
                    run_in_background: false,
                    env: None,
                    expected_cwd: None,
                },
            )
            .await
            .unwrap();
        assert_ne!(shell_ok.is_error, Some(true), "{shell_ok:?}");
        assert_eq!(std::fs::read_to_string(&shell_file).unwrap(), "shell-ok");

        assert_ok(
            &client
                .rpc(
                    "workspace.grants.remove",
                    json!({"workspaceRoot": work, "path": outside_dir}),
                )
                .await,
        );
        let listed_empty = client
            .rpc("workspace.grants.list", json!({"workspaceRoot": work}))
            .await;
        assert_ok(&listed_empty);
        assert_eq!(listed_empty["result"]["grants"], json!([]));

        let shell_denied = shell_session
            .run_command(
                dim_agent_capabilities::shell::session::ShellCommandRequest {
                    command: format!("printf nope > '{}'", shell_revoked.display()),
                    title: Some("Shell write revoked".into()),
                    context: dim_agent_capabilities::shell::session::CallContext {
                        turn_id: "t-shell-2".into(),
                        request_id: "r-shell-2".into(),
                        call_id: "c-shell-2".into(),
                    },
                    timeout_ms: 15_000,
                    run_in_background: false,
                    env: None,
                    expected_cwd: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            shell_denied.is_error,
            Some(true),
            "removing a workspace grant must refresh the idle persistent shell: {shell_denied:?}"
        );
        assert!(!shell_revoked.exists());

        let branch2 = json!({"sessionId": sid2, "branchId": "main"});
        let perm2 = client.rpc("session.permission.get", branch2.clone()).await;
        assert_ok(&perm2);
        let perm2_v = perm2["result"]["version"].as_u64().unwrap();
        assert_ok(
            &client
                .rpc(
                    "session.permission.update",
                    json!({
                        "sessionId": sid2,
                        "branchId": "main",
                        "expectedVersion": perm2_v,
                        "policy": {"preset": "full-access"}
                    }),
                )
                .await,
        );
        let shell_full_file = outside_dir.join("shell-full-access.txt");
        let shell_full = shell_session
            .run_command(
                dim_agent_capabilities::shell::session::ShellCommandRequest {
                    command: format!("printf full-shell > '{}'", shell_full_file.display()),
                    title: Some("Shell write under FullAccess".into()),
                    context: dim_agent_capabilities::shell::session::CallContext {
                        turn_id: "t-shell-3".into(),
                        request_id: "r-shell-3".into(),
                        call_id: "c-shell-3".into(),
                    },
                    timeout_ms: 15_000,
                    run_in_background: false,
                    env: None,
                    expected_cwd: None,
                },
            )
            .await
            .unwrap();
        assert_ne!(
            shell_full.is_error,
            Some(true),
            "switching to FullAccess must refresh idle persistent shell out of sandbox: {shell_full:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&shell_full_file).unwrap(),
            "full-shell"
        );
        let full_dim_file = product_home.join("full-access-direct.txt");
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({"sessionId":sid2,"branchId":"main","text":format!("tool:write {}", json!({"path":full_dim_file,"content":"full-dim-ok"}))}),
                )
                .await,
        );
        assert_ok(&client.rpc("session.idle", branch2.clone()).await);
        let full_dim_res = latest_tool_result(&session2).await;
        assert_ne!(full_dim_res.is_error, Some(true), "{full_dim_res:?}");
        assert_eq!(
            std::fs::read_to_string(&full_dim_file).unwrap(),
            "full-dim-ok"
        );

        let perm2 = client.rpc("session.permission.get", branch2.clone()).await;
        assert_ok(&perm2);
        let perm2_v = perm2["result"]["version"].as_u64().unwrap();
        assert_ok(
            &client
                .rpc(
                    "session.permission.update",
                    json!({
                        "sessionId": sid2,
                        "branchId": "main",
                        "expectedVersion": perm2_v,
                        "policy": {"preset": "workspace-write", "allowedTools": ["exec"]}
                    }),
                )
                .await,
        );
        let shell_back_file = outside_dir.join("shell-back-sandboxed.txt");
        let shell_back = shell_session
            .run_command(
                dim_agent_capabilities::shell::session::ShellCommandRequest {
                    command: format!("printf nope > '{}'", shell_back_file.display()),
                    title: Some("Shell write after returning to WorkspaceWrite".into()),
                    context: dim_agent_capabilities::shell::session::CallContext {
                        turn_id: "t-shell-4".into(),
                        request_id: "r-shell-4".into(),
                        call_id: "c-shell-4".into(),
                    },
                    timeout_ms: 15_000,
                    run_in_background: false,
                    env: None,
                    expected_cwd: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            shell_back.is_error,
            Some(true),
            "switching back to WorkspaceWrite must refresh idle persistent shell into sandbox: {shell_back:?}"
        );
        assert!(!shell_back_file.exists());
        server_task.abort();
    }

    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn review_regressions_atomic_settlement_pair_preservation_shell_scope_and_overlap_protection()
{
    use dim_agent_capabilities::{
        model_provider::ModelProviderPlugin,
        permission::{Decision, DecisionRequest, Permission},
        shell::session::{CallContext, ShellCommandRequest, ShellSession},
        workspace_tools::{REQUEST_RESOURCE_ACCESS_TOOL, WorkspaceToolsConfig},
    };
    use dim_agent_runtime::SessionConfig;
    use dim_agent_types::{ApprovalCallData, PermissionPolicy, PermissionPreset, ToolContent};
    use std::os::unix::fs::DirBuilderExt;

    let root = std::path::PathBuf::from("/var/tmp").join(format!(
        "rv-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    ));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&root)
        .unwrap();
    let root = root.canonicalize().unwrap();
    let fake_home = root.join("home");
    let product_home = fake_home.join(".dimcode");
    let native = product_home.join("rust");
    let work = root.join("work");
    let work_sub = work.join("subdir");
    let shared_dir = root.join("shared");
    let private_dir = root.join("private");
    let race_dir = root.join("race");
    let cancel_ws_dir = root.join("cancel-ws");
    let target_a = root.join("sym-target-a");
    let target_b = root.join("sym-target-b");
    let mixed_same_session = root.join("mixed-session");
    let mixed_cross_scope = root.join("mixed-cross");
    let mixed_same_workspace = root.join("mixed-workspace");
    let missing_parent_root = root.join("missing-parent-root");
    for dir in [
        &product_home,
        &work,
        &work_sub,
        &shared_dir,
        &private_dir,
        &race_dir,
        &cancel_ws_dir,
        &target_a,
        &target_b,
        &mixed_same_session,
        &mixed_cross_scope,
        &mixed_same_workspace,
        &missing_parent_root,
    ] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let sym_link = root.join("sym-grant");
    std::os::unix::fs::symlink(&target_a, &sym_link).unwrap();
    std::fs::write(product_home.join("config.json"), "dim-config-secret").unwrap();
    std::fs::write(mixed_same_session.join("child.txt"), "s-read").unwrap();
    std::fs::write(mixed_cross_scope.join("child.txt"), "c-read").unwrap();
    std::fs::write(mixed_same_workspace.join("child.txt"), "w-read").unwrap();

    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_local_execution(
        &mut builder,
        ModelProviderPlugin::new,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: native.join("outputs"),
        },
        dim_agent_capabilities::timeline_tree::BranchToolConfig::default(),
    );
    dim_app_server::permissions::rules::install(&mut builder);
    dim_app_server::permissions::session_grants::install(&mut builder);
    dim_agent_capabilities::permission::file_access::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    let server = serve(
        builder,
        ServerConfig {
            product_home: Some(product_home.clone()),
            target_home: Some(native.clone()),
            unix_path: Some(native.join("daemon.sock")),
            websocket_address: Some(([127, 0, 0, 1], 0).into()),
            session_defaults: SessionConfig {
                tools: Some(vec![
                    "read".into(),
                    "write".into(),
                    "exec".into(),
                    REQUEST_RESOURCE_ACCESS_TOOL.into(),
                ]),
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
    let mut client_a = Client::new_version(&server, false, 4).await;
    let mut client_b = Client::new_version(&server, false, 4).await;
    let caps = dim_agent_types::CatalogCapabilities::with_limits(32000, 2048);
    let entry =
        json!({"modelId":"alpha","displayName":"alpha","status":"active","capabilities":caps});
    assert_ok(&client_a.rpc("provider.create",json!({"providerId":"018ec73f-0000-7000-8000-000000000097","displayName":"Fixture","connection":{"driverKind":"openai-compatible","baseUrl":"https://model.example/v1","auth":{"type":"bearer"},"credential":{"action":"set","value":"fixture-access"}},"models":[entry],"enabled":true})).await);
    assert_ok(
        &client_a
            .rpc(
                "provider.select",
                json!({"providerId":"018ec73f-0000-7000-8000-000000000097","modelId":"alpha"}),
            )
            .await,
    );

    let created_a = client_a.rpc("session.create", json!({"cwd": work})).await;
    assert_ok(&created_a);
    let sid_a = created_a["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let session_a = server.agent().unwrap().get_session(&sid_a).unwrap();
    let branch_a = json!({"sessionId": sid_a, "branchId": "main"});
    assert_ok(
        &client_a
            .rpc("session.attach", json!({"sessionId": sid_a}))
            .await,
    );

    let created_b = client_b.rpc("session.create", json!({"cwd": work})).await;
    assert_ok(&created_b);
    let sid_b = created_b["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let session_b = server.agent().unwrap().get_session(&sid_b).unwrap();
    assert_ok(
        &client_b
            .rpc("session.attach", json!({"sessionId": sid_b}))
            .await,
    );

    let latest_tool_result = |session: &dim_agent_runtime::Session| {
        let session = session.clone();
        async move {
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
        }
    };

    assert_ok(
        &client_a
            .rpc(
                "session.submit",
                json!({"sessionId": sid_a, "branchId": "main", "text": format!("tool:{REQUEST_RESOURCE_ACCESS_TOOL} {}", json!({"path": race_dir, "kind": "dir", "mode": "write", "reason": "race test"}))}),
            )
            .await,
    );
    let race_notice = client_a.notice("approval.request").await;
    let race_approval_id = race_notice["params"]["requestId"]
        .as_str()
        .unwrap()
        .to_owned();
    let (resp_session, resp_workspace) = tokio::join!(
        client_a.rpc(
            "approval.respond",
            json!({
                "sessionId": sid_a,
                "branchId": "main",
                "requestId": race_approval_id,
                "decision": "allow",
                "grantScope": "session"
            }),
        ),
        client_b.rpc(
            "approval.respond",
            json!({
                "sessionId": sid_a,
                "branchId": "main",
                "requestId": race_approval_id,
                "decision": "allow",
                "grantScope": "workspace"
            }),
        ),
    );
    assert_ok(&client_a.rpc("session.idle", branch_a.clone()).await);
    let session_won = resp_session.get("error").is_none();
    let workspace_won = resp_workspace.get("error").is_none();
    assert_ne!(
        session_won, workspace_won,
        "exactly one concurrent responder must win: session={resp_session}, workspace={resp_workspace}"
    );
    let race_result = latest_tool_result(&session_a).await;
    assert_ne!(
        race_result.is_error,
        Some(true),
        "loser must never roll back winner's grant: {race_result:?}"
    );
    let ws_grants_after_race = client_a
        .rpc("workspace.grants.list", json!({"workspaceRoot": work}))
        .await;
    assert_ok(&ws_grants_after_race);
    let ws_has_race = ws_grants_after_race["result"]["grants"]
        .as_array()
        .unwrap()
        .iter()
        .any(|g| g["path"] == race_dir.to_string_lossy().as_ref());
    assert_eq!(ws_has_race, workspace_won);

    assert_ok(
        &client_a
            .rpc(
                "workspace.grants.add",
                json!({"workspaceRoot": work, "path": cancel_ws_dir, "kind": "dir", "mode": "read"}),
            )
            .await,
    );
    assert_ok(
        &client_a
            .rpc(
                "session.submit",
                json!({"sessionId": sid_a, "branchId": "main", "text": format!("tool:{REQUEST_RESOURCE_ACCESS_TOOL} {}", json!({"path": cancel_ws_dir, "kind": "dir", "mode": "write", "reason": "cancel upgrade test"}))}),
            )
            .await,
    );
    let cancel_notice = client_a.notice("approval.request").await;
    let cancel_approval_id = cancel_notice["params"]["requestId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(&client_a.rpc("session.stop", branch_a.clone()).await);
    assert_ok(&client_a.rpc("session.idle", branch_a.clone()).await);
    let late_ws = client_a
        .rpc(
            "approval.respond",
            json!({
                "sessionId": sid_a,
                "branchId": "main",
                "requestId": cancel_approval_id,
                "decision": "allow",
                "grantScope": "workspace"
            }),
        )
        .await;
    assert!(late_ws.get("error").is_some(), "{late_ws}");
    let ws_after_cancel = client_a
        .rpc("workspace.grants.list", json!({"workspaceRoot": work}))
        .await;
    assert_ok(&ws_after_cancel);
    let cancel_entry = ws_after_cancel["result"]["grants"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["path"] == cancel_ws_dir.to_string_lossy().as_ref())
        .unwrap();
    assert_eq!(
        cancel_entry["mode"], "read",
        "cancelled approval must never upgrade an existing read grant to write"
    );

    let cancel_session_dir = root.join("cancel-session");
    std::fs::create_dir_all(&cancel_session_dir).unwrap();
    assert_ok(
        &client_a
            .rpc(
                "session.grants.add",
                json!({"sessionId": sid_a, "path": cancel_session_dir, "kind": "dir", "mode": "read"}),
            )
            .await,
    );
    assert_ok(
        &client_a
            .rpc(
                "session.submit",
                json!({"sessionId": sid_a, "branchId": "main", "text": format!("tool:{REQUEST_RESOURCE_ACCESS_TOOL} {}", json!({"path": cancel_session_dir, "kind": "dir", "mode": "write", "reason": "concurrent cancel vs session grant"}))}),
            )
            .await,
    );
    let conc_notice = client_a.notice("approval.request").await;
    let conc_approval_id = conc_notice["params"]["requestId"]
        .as_str()
        .unwrap()
        .to_owned();
    let (stop_res, respond_res) = tokio::join!(
        client_a.rpc("session.stop", branch_a.clone()),
        client_b.rpc(
            "approval.respond",
            json!({
                "sessionId": sid_a,
                "branchId": "main",
                "requestId": conc_approval_id,
                "decision": "allow",
                "grantScope": "session"
            }),
        ),
    );
    assert_ok(&stop_res);
    assert_ok(&client_a.rpc("session.idle", branch_a.clone()).await);
    let perm_check = session_a
        .line("main")
        .unwrap()
        .service::<Permission>()
        .unwrap();
    let after_conc_write = perm_check
        .decide(
            DecisionRequest {
                call: ApprovalCallData {
                    name: "write".into(),
                    input: json!({"path": cancel_session_dir.join("probe.txt"), "content": "x"})
                        .as_object()
                        .unwrap()
                        .clone(),
                },
                risk: Some("write_filesystem".into()),
            },
            Arc::new(|| Box::pin(std::future::pending())),
        )
        .await
        .unwrap();
    if respond_res.get("error").is_some() {
        assert!(
            matches!(after_conc_write, Decision::Ask { .. }),
            "failed/cancelled response must never upgrade session read grant to write: {after_conc_write:?}"
        );
    } else {
        assert_eq!(after_conc_write, Decision::Allow);
    }

    assert_ok(
        &client_a
            .rpc(
                "session.submit",
                json!({"sessionId": sid_a, "branchId": "main", "text": format!("tool:{REQUEST_RESOURCE_ACCESS_TOOL} {}", json!({"path": sym_link, "kind": "dir", "mode": "write", "reason": "symlink target binding"}))}),
            )
            .await,
    );
    let sym_notice = client_a.notice("approval.request").await;
    let sym_approval_id = sym_notice["params"]["requestId"]
        .as_str()
        .unwrap()
        .to_owned();
    std::fs::remove_file(&sym_link).unwrap();
    std::os::unix::fs::symlink(&target_b, &sym_link).unwrap();
    assert_ok(
        &client_a
            .rpc(
                "approval.respond",
                json!({
                    "sessionId": sid_a,
                    "branchId": "main",
                    "requestId": sym_approval_id,
                    "decision": "allow",
                    "grantScope": "workspace"
                }),
            )
            .await,
    );
    assert_ok(&client_a.rpc("session.idle", branch_a.clone()).await);
    let ws_after_sym = client_a
        .rpc("workspace.grants.list", json!({"workspaceRoot": work}))
        .await;
    assert_ok(&ws_after_sym);
    let ws_paths: Vec<&str> = ws_after_sym["result"]["grants"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|g| g["path"].as_str())
        .collect();
    assert!(
        ws_paths.contains(&target_a.to_string_lossy().as_ref()),
        "consent must bind to admission canonical target_a: {ws_paths:?}"
    );
    assert!(
        !ws_paths.contains(&target_b.to_string_lossy().as_ref()),
        "consent must never redirect to retargeted target_b: {ws_paths:?}"
    );

    assert_ok(
        &client_a
            .rpc(
                "session.grants.add",
                json!({"sessionId": sid_a, "path": mixed_same_session, "kind": "file", "mode": "write"}),
            )
            .await,
    );
    assert_ok(
        &client_a
            .rpc(
                "session.grants.add",
                json!({"sessionId": sid_a, "path": mixed_same_session, "kind": "dir", "mode": "read"}),
            )
            .await,
    );
    assert_ok(
        &client_a
            .rpc(
                "workspace.grants.add",
                json!({"workspaceRoot": work, "path": mixed_cross_scope, "kind": "dir", "mode": "read"}),
            )
            .await,
    );
    assert_ok(
        &client_a
            .rpc(
                "session.grants.add",
                json!({"sessionId": sid_a, "path": mixed_cross_scope, "kind": "file", "mode": "write"}),
            )
            .await,
    );
    assert_ok(
        &client_a
            .rpc(
                "workspace.grants.add",
                json!({"workspaceRoot": work, "path": mixed_same_workspace, "kind": "file", "mode": "write"}),
            )
            .await,
    );
    assert_ok(
        &client_a
            .rpc(
                "workspace.grants.add",
                json!({"workspaceRoot": work, "path": mixed_same_workspace, "kind": "dir", "mode": "read"}),
            )
            .await,
    );
    let perm_a = session_a
        .line("main")
        .unwrap()
        .service::<Permission>()
        .unwrap();
    for dir in [
        &mixed_same_session,
        &mixed_cross_scope,
        &mixed_same_workspace,
    ] {
        let read_decision = perm_a
            .decide(
                DecisionRequest {
                    call: ApprovalCallData {
                        name: "read".into(),
                        input: json!({"path": dir.join("child.txt")})
                            .as_object()
                            .unwrap()
                            .clone(),
                    },
                    risk: Some("read_filesystem".into()),
                },
                Arc::new(|| Box::pin(std::future::pending())),
            )
            .await
            .unwrap();
        assert_eq!(
            read_decision,
            Decision::Allow,
            "dir+read grant must remain active for {}",
            dir.display()
        );
        let write_decision = perm_a
            .decide(
                DecisionRequest {
                    call: ApprovalCallData {
                        name: "write".into(),
                        input: json!({"path": dir.join("descendant.txt"), "content": "nope"})
                            .as_object()
                            .unwrap()
                            .clone(),
                    },
                    risk: Some("write_filesystem".into()),
                },
                Arc::new(|| Box::pin(std::future::pending())),
            )
            .await
            .unwrap();
        assert!(
            matches!(write_decision, Decision::Ask { .. }),
            "file+write and dir+read must never merge into dir+write for {}: {write_decision:?}",
            dir.display()
        );
    }

    let missing_parent_file = missing_parent_root.join("absent-parent/new.txt");
    assert_ok(
        &client_a
            .rpc(
                "session.submit",
                json!({"sessionId": sid_a, "branchId": "main", "text": format!("tool:{REQUEST_RESOURCE_ACCESS_TOOL} {}", json!({"path": missing_parent_file, "kind": "file", "mode": "write", "reason": "missing parent test"}))}),
            )
            .await,
    );
    let mp_notice = client_a.notice("approval.request").await;
    let mp_approval_id = mp_notice["params"]["requestId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(
        &client_a
            .rpc(
                "approval.respond",
                json!({
                    "sessionId": sid_a,
                    "branchId": "main",
                    "requestId": mp_approval_id,
                    "decision": "allow",
                    "grantScope": "session"
                }),
            )
            .await,
    );
    assert_ok(&client_a.rpc("session.idle", branch_a.clone()).await);
    let mp_res = latest_tool_result(&session_a).await;
    assert_ne!(mp_res.is_error, Some(true), "{mp_res:?}");
    assert_eq!(
        mp_res
            .structured_content
            .as_ref()
            .and_then(|obj| obj.get("sandboxMissingTarget"))
            .and_then(|v| v.as_bool()),
        Some(true),
        "missing parent target must report sandbox limitation: {mp_res:?}"
    );
    let ToolContent::Text(mp_text) = &mp_res.content else {
        panic!("expected text tool result");
    };
    assert!(
        mp_text.contains("parent directory does not exist"),
        "missing parent target must explain limitation: {mp_text}"
    );

    let shell_b = session_b
        .line("main")
        .unwrap()
        .service::<ShellSession>()
        .unwrap();
    let run_shell = |shell: &Arc<ShellSession>, id: &str, command: String| {
        let shell = shell.clone();
        let id = id.to_owned();
        async move {
            shell
                .run_command(ShellCommandRequest {
                    command,
                    title: Some(id.clone()),
                    context: CallContext {
                        turn_id: format!("t-{id}"),
                        request_id: format!("r-{id}"),
                        call_id: format!("c-{id}"),
                    },
                    timeout_ms: 15_000,
                    run_in_background: false,
                    env: None,
                    expected_cwd: None,
                })
                .await
                .unwrap()
        }
    };
    let early = client_b
        .rpc(
            "attachment.put",
            json!({"sessionId": sid_b, "text": "early attachment"}),
        )
        .await;
    assert_ok(&early);
    let setup_b = run_shell(
        &shell_b,
        "b-setup",
        format!(
            "cat '{}' && cd '{}' && export KEEP_ME=session_b_var && pwd -P",
            early["result"]["path"].as_str().unwrap(),
            work_sub.display()
        ),
    )
    .await;
    assert_ne!(setup_b.is_error, Some(true), "{setup_b:?}");
    assert!(
        format!("{:?}", setup_b.content).contains("early attachment"),
        "{setup_b:?}"
    );
    assert_ok(
        &client_b
            .rpc(
                "attachment.put",
                json!({"sessionId": sid_b, "text": "late attachment"}),
            )
            .await,
    );
    assert_ok(
        &client_a
            .rpc(
                "session.grants.add",
                json!({"sessionId": sid_a, "path": private_dir, "kind": "dir", "mode": "write"}),
            )
            .await,
    );
    let verify_b = run_shell(
        &shell_b,
        "b-preserved",
        "pwd -P && printf 'VAR=%s\n' \"$KEEP_ME\"".into(),
    )
    .await;
    assert_ne!(verify_b.is_error, Some(true), "{verify_b:?}");
    let ToolContent::Text(verify_b_text) = &verify_b.content else {
        panic!("expected text output");
    };
    assert!(
        verify_b_text.contains(work_sub.to_string_lossy().as_ref()),
        "session A private grant must preserve session B cwd: {verify_b_text}"
    );
    assert!(
        verify_b_text.contains("VAR=session_b_var"),
        "session A private grant must preserve session B env vars: {verify_b_text}"
    );

    assert_ok(
        &client_b
            .rpc(
                "workspace.grants.add",
                json!({"workspaceRoot": work, "path": shared_dir, "kind": "dir", "mode": "write"}),
            )
            .await,
    );
    let cd_shared = run_shell(
        &shell_b,
        "b-cd-shared",
        format!("cd '{}' && pwd -P", shared_dir.display()),
    )
    .await;
    assert_ne!(cd_shared.is_error, Some(true), "{cd_shared:?}");
    assert_ok(
        &client_b
            .rpc(
                "workspace.grants.remove",
                json!({"workspaceRoot": work, "path": shared_dir}),
            )
            .await,
    );
    let relative_after_revoke = run_shell(
        &shell_b,
        "b-relative-after-revoke",
        "printf leaked > relative-after-revoke.txt".into(),
    )
    .await;
    assert_eq!(
        relative_after_revoke.is_error,
        Some(true),
        "revoking shared grant covering live cwd must stop before executing relative command: {relative_after_revoke:?}"
    );
    assert!(
        !work.join("relative-after-revoke.txt").exists(),
        "relative command must not execute in reset workspace cwd"
    );
    assert!(
        !shared_dir.join("relative-after-revoke.txt").exists(),
        "relative command must not execute in revoked directory"
    );
    let after_notice = run_shell(&shell_b, "b-after-notice", "pwd -P".into()).await;
    assert_ne!(after_notice.is_error, Some(true), "{after_notice:?}");
    let ToolContent::Text(after_notice_text) = &after_notice.content else {
        panic!("expected text output");
    };
    assert!(
        after_notice_text.contains(work.to_string_lossy().as_ref()),
        "{after_notice_text}"
    );

    let attached = std::path::Path::new(early["result"]["path"].as_str().unwrap());
    let enter = run_shell(
        &shell_b,
        "b-enter-attachment",
        format!("cd '{}'", attached.parent().unwrap().display()),
    )
    .await;
    assert_ne!(enter.is_error, Some(true), "{enter:?}");
    assert_ok(
        &client_b
            .rpc(
                "session.grants.add",
                json!({"sessionId": sid_b, "path": shared_dir, "kind": "dir", "mode": "read"}),
            )
            .await,
    );
    let relative = run_shell(
        &shell_b,
        "b-relative-attachment",
        format!("cat '{}'", attached.file_name().unwrap().to_str().unwrap()),
    )
    .await;
    assert_ne!(
        relative.is_error,
        Some(true),
        "a restarted shell keeps its place in an attachment directory: {relative:?}"
    );

    let created_overlap = client_a
        .rpc("session.create", json!({"cwd": fake_home}))
        .await;
    assert_ok(&created_overlap);
    let sid_overlap = created_overlap["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let session_overlap = server.agent().unwrap().get_session(&sid_overlap).unwrap();
    let perm_overlap = session_overlap
        .line("main")
        .unwrap()
        .service::<Permission>()
        .unwrap();
    let overlap_dim_write = perm_overlap
        .decide(
            DecisionRequest {
                call: ApprovalCallData {
                    name: "write".into(),
                    input: json!({"path": product_home.join("hooks.json"), "content": "{}"})
                        .as_object()
                        .unwrap()
                        .clone(),
                },
                risk: Some("write_filesystem".into()),
            },
            Arc::new(|| Box::pin(std::future::pending())),
        )
        .await
        .unwrap();
    assert!(
        matches!(overlap_dim_write, Decision::Deny { .. }),
        "overlapping workspace must still hard-deny writes to DIMCODE_HOME: {overlap_dim_write:?}"
    );
    let overlap_dim_read = perm_overlap
        .decide(
            DecisionRequest {
                call: ApprovalCallData {
                    name: "read".into(),
                    input: json!({"path": product_home.join("config.json")})
                        .as_object()
                        .unwrap()
                        .clone(),
                },
                risk: Some("read_filesystem".into()),
            },
            Arc::new(|| Box::pin(std::future::pending())),
        )
        .await
        .unwrap();
    assert!(
        matches!(overlap_dim_read, Decision::Ask { .. }),
        "overlapping workspace must not silently allow reads inside DIMCODE_HOME: {overlap_dim_read:?}"
    );
    let overlap_home_write = perm_overlap
        .decide(
            DecisionRequest {
                call: ApprovalCallData {
                    name: "write".into(),
                    input: json!({"path": fake_home.join("normal.txt"), "content": "ok"})
                        .as_object()
                        .unwrap()
                        .clone(),
                },
                risk: Some("write_filesystem".into()),
            },
            Arc::new(|| Box::pin(std::future::pending())),
        )
        .await
        .unwrap();
    assert_eq!(overlap_home_write, Decision::Allow);

    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revoking_write_grants_invokes_sandbox_cleanup_only_when_last_reference_is_removed() {
    use dim_agent_capabilities::{
        host_platform::{HostPlatform, testing::take_revoked_write_roots},
        model_provider::ModelProviderPlugin,
        workspace_tools::WorkspaceToolsConfig,
    };
    use dim_agent_runtime::SessionConfig;
    use dim_agent_types::{PermissionPolicy, PermissionPreset};
    use std::os::unix::fs::DirBuilderExt;

    let root = std::path::PathBuf::from("/var/tmp").join(format!(
        "wg-revoke-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    ));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&root)
        .unwrap();
    let root = root.canonicalize().unwrap();
    let product_home = root.join("dimcode");
    let native = product_home.join("rust");
    let work_a = root.join("work-a");
    let work_b = root.join("work-b");
    let single_dir = root.join("single-dir");
    let read_only_dir = root.join("read-only-dir");
    let shared_ws_dir = root.join("shared-ws-dir");
    let shared_cross_dir = root.join("shared-cross-dir");
    let shared_sessions_dir = root.join("shared-sessions-dir");
    let deleted_dir = root.join("deleted-dir");
    let deleted_session_dir = root.join("deleted-session-dir");
    for dir in [
        &product_home,
        &work_a,
        &work_b,
        &single_dir,
        &read_only_dir,
        &shared_ws_dir,
        &shared_cross_dir,
        &shared_sessions_dir,
        &deleted_dir,
        &deleted_session_dir,
    ] {
        std::fs::create_dir_all(dir).unwrap();
    }

    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_local_execution(
        &mut builder,
        ModelProviderPlugin::new,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: native.join("outputs"),
        },
        dim_agent_capabilities::timeline_tree::BranchToolConfig::default(),
    );
    dim_app_server::permissions::rules::install(&mut builder);
    dim_app_server::permissions::session_grants::install(&mut builder);
    dim_agent_capabilities::permission::file_access::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    let server = serve(
        builder,
        ServerConfig {
            product_home: Some(product_home),
            target_home: Some(native.clone()),
            unix_path: Some(native.join("daemon.sock")),
            websocket_address: Some(([127, 0, 0, 1], 0).into()),
            session_defaults: SessionConfig {
                tools: Some(vec!["read".into(), "write".into()]),
                permission_policy: PermissionPolicy {
                    preset: PermissionPreset::WorkspaceWrite,
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let platform = server.service::<HostPlatform>().unwrap();
    let mut client = Client::new_version(&server, false, 3).await;
    let caps = dim_agent_types::CatalogCapabilities::with_limits(32000, 2048);
    let entry =
        json!({"modelId":"alpha","displayName":"alpha","status":"active","capabilities":caps});
    assert_ok(&client.rpc("provider.create",json!({"providerId":"018ec73f-0000-7000-8000-000000000001","displayName":"Fixture","connection":{"driverKind":"openai-compatible","baseUrl":"https://model.example/v1","auth":{"type":"bearer"},"credential":{"action":"set","value":"fixture-access"}},"models":[entry],"enabled":true})).await);
    assert_ok(
        &client
            .rpc(
                "provider.select",
                json!({"providerId":"018ec73f-0000-7000-8000-000000000001","modelId":"alpha"}),
            )
            .await,
    );

    let created_a = client.rpc("session.create", json!({"cwd": work_a})).await;
    assert_ok(&created_a);
    let sid_a = created_a["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let created_b = client.rpc("session.create", json!({"cwd": work_b})).await;
    assert_ok(&created_b);
    let sid_b = created_b["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();

    assert!(take_revoked_write_roots(&platform).is_empty());

    assert_ok(
        &client
            .rpc(
                "workspace.grants.add",
                json!({"workspaceRoot": work_a, "path": single_dir, "kind": "dir", "mode": "write"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "workspace.grants.remove",
                json!({"workspaceRoot": work_a, "path": single_dir}),
            )
            .await,
    );
    assert_eq!(
        take_revoked_write_roots(&platform),
        vec![single_dir.clone()]
    );

    assert_ok(
        &client
            .rpc(
                "workspace.grants.remove",
                json!({"workspaceRoot": work_a, "path": single_dir}),
            )
            .await,
    );
    assert!(take_revoked_write_roots(&platform).is_empty());

    assert_ok(
        &client
            .rpc(
                "workspace.grants.add",
                json!({"workspaceRoot": work_a, "path": read_only_dir, "kind": "dir", "mode": "read"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "workspace.grants.remove",
                json!({"workspaceRoot": work_a, "path": read_only_dir}),
            )
            .await,
    );
    assert!(take_revoked_write_roots(&platform).is_empty());

    assert_ok(
        &client
            .rpc(
                "session.grants.add",
                json!({"sessionId": sid_a, "path": read_only_dir, "kind": "dir", "mode": "read"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.grants.remove",
                json!({"sessionId": sid_a, "path": read_only_dir}),
            )
            .await,
    );
    assert!(take_revoked_write_roots(&platform).is_empty());

    assert_ok(
        &client
            .rpc(
                "workspace.grants.add",
                json!({"workspaceRoot": work_a, "path": shared_ws_dir, "kind": "dir", "mode": "write"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "workspace.grants.add",
                json!({"workspaceRoot": work_b, "path": shared_ws_dir, "kind": "dir", "mode": "write"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "workspace.grants.remove",
                json!({"workspaceRoot": work_a, "path": shared_ws_dir}),
            )
            .await,
    );
    assert!(
        take_revoked_write_roots(&platform).is_empty(),
        "another workspace still holds a write grant for shared_ws_dir"
    );
    assert_ok(
        &client
            .rpc(
                "workspace.grants.remove",
                json!({"workspaceRoot": work_b, "path": shared_ws_dir}),
            )
            .await,
    );
    assert_eq!(
        take_revoked_write_roots(&platform),
        vec![shared_ws_dir.clone()]
    );

    assert_ok(
        &client
            .rpc(
                "workspace.grants.add",
                json!({"workspaceRoot": work_a, "path": shared_cross_dir, "kind": "dir", "mode": "write"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.grants.add",
                json!({"sessionId": sid_b, "path": shared_cross_dir, "kind": "dir", "mode": "write"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "workspace.grants.remove",
                json!({"workspaceRoot": work_a, "path": shared_cross_dir}),
            )
            .await,
    );
    assert!(
        take_revoked_write_roots(&platform).is_empty(),
        "session sid_b still holds a write grant for shared_cross_dir"
    );
    assert_ok(
        &client
            .rpc(
                "session.grants.remove",
                json!({"sessionId": sid_b, "path": shared_cross_dir}),
            )
            .await,
    );
    assert_eq!(
        take_revoked_write_roots(&platform),
        vec![shared_cross_dir.clone()]
    );

    assert_ok(
        &client
            .rpc(
                "session.grants.add",
                json!({"sessionId": sid_a, "path": shared_sessions_dir, "kind": "dir", "mode": "write"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.grants.add",
                json!({"sessionId": sid_b, "path": shared_sessions_dir, "kind": "dir", "mode": "write"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.grants.remove",
                json!({"sessionId": sid_a, "path": shared_sessions_dir}),
            )
            .await,
    );
    assert!(
        take_revoked_write_roots(&platform).is_empty(),
        "session sid_b still holds a write grant for shared_sessions_dir"
    );
    assert_ok(
        &client
            .rpc(
                "session.grants.remove",
                json!({"sessionId": sid_b, "path": shared_sessions_dir}),
            )
            .await,
    );
    assert_eq!(
        take_revoked_write_roots(&platform),
        vec![shared_sessions_dir.clone()]
    );

    assert_ok(
        &client
            .rpc(
                "workspace.grants.add",
                json!({"workspaceRoot": work_a, "path": work_b, "kind": "dir", "mode": "write"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "workspace.grants.remove",
                json!({"workspaceRoot": work_a, "path": work_b}),
            )
            .await,
    );
    assert!(
        take_revoked_write_roots(&platform).is_empty(),
        "active session sid_b still uses work_b as its workspace root"
    );
    server.close_session(&sid_b).await.unwrap();
    assert_ok(
        &client
            .rpc(
                "workspace.grants.add",
                json!({"workspaceRoot": work_a, "path": work_b, "kind": "dir", "mode": "write"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "workspace.grants.remove",
                json!({"workspaceRoot": work_a, "path": work_b}),
            )
            .await,
    );
    assert_eq!(take_revoked_write_roots(&platform), vec![work_b.clone()]);

    assert_ok(
        &client
            .rpc(
                "workspace.grants.add",
                json!({"workspaceRoot": work_a, "path": deleted_dir, "kind": "dir", "mode": "write"}),
            )
            .await,
    );
    std::fs::remove_dir_all(&deleted_dir).unwrap();
    assert_ok(
        &client
            .rpc(
                "workspace.grants.remove",
                json!({"workspaceRoot": work_a, "path": deleted_dir}),
            )
            .await,
    );
    assert_eq!(
        take_revoked_write_roots(&platform),
        vec![deleted_dir.clone()]
    );

    assert_ok(
        &client
            .rpc(
                "session.grants.add",
                json!({"sessionId": sid_a, "path": deleted_session_dir, "kind": "dir", "mode": "write"}),
            )
            .await,
    );
    std::fs::remove_dir_all(&deleted_session_dir).unwrap();
    assert_ok(
        &client
            .rpc(
                "session.grants.remove",
                json!({"sessionId": sid_a, "path": deleted_session_dir}),
            )
            .await,
    );
    assert_eq!(
        take_revoked_write_roots(&platform),
        vec![deleted_session_dir.clone()]
    );

    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

pub(super) async fn directory_server(root: &std::path::Path) -> (RunningServer, Client) {
    directory_server_with(root, None, None).await
}

async fn directory_server_with(
    root: &std::path::Path,
    boundary: Option<dim_agent_capabilities::host_platform::FileToolBoundary>,
    restart_at: Option<std::path::PathBuf>,
) -> (RunningServer, Client) {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_local_execution(
        &mut builder,
        dim_agent_capabilities::model_provider::ModelProviderPlugin::new,
        dim_agent_capabilities::workspace_tools::WorkspaceToolsConfig {
            boundary: boundary.clone(),
            output_root: root.join("product/native/outputs"),
        },
        Default::default(),
    );
    dim_app_server::permissions::rules::install(&mut builder);
    dim_app_server::permissions::session_grants::install(&mut builder);
    dim_agent_capabilities::permission::file_access::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    let restarting = restart_at.is_some();
    let endpoint = restart_at.unwrap_or_else(|| {
        let socket = private_temp_dir("dir-sock-");
        let path = socket.path().join("server.sock");
        hold_temp_dir(socket);
        path
    });
    let server = serve(
        builder,
        ServerConfig {
            product_home: Some(root.join("product")),
            target_home: Some(root.join("product/native")),
            platform_home: Some(root.join("home")),
            session_defaults: dim_agent_runtime::SessionConfig {
                tools: Some(vec!["read".into(), "write".into(), "exec".into()]),
                ..Default::default()
            },
            workspace_boundary: boundary,
            tool_modes: vec![
                dim_agent_types::ToolMode::Normal,
                dim_agent_types::ToolMode::Shell,
            ],
            unix_path: Some(endpoint),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut client = Client::new_version(&server, false, 4).await;
    if restarting {
        return (server, client);
    }
    let provider =
        super::model_startup::reasoning_provider(&mut client, "http://127.0.0.1:1/v1").await;
    assert_ok(
        &client
            .rpc(
                "provider.select",
                json!({"providerId":provider,"modelId":"alpha"}),
            )
            .await,
    );
    (server, client)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn additional_directories_follow_the_loaded_session_and_preserve_approvals() {
    use dim_agent_capabilities::{
        host_platform::{HostPlatform, testing::take_revoked_write_roots},
        permission::{Decision, DecisionRequest, Permission, session_grants::SessionGrants},
        shell::session::{CallContext, ShellCommandRequest, ShellSession},
    };
    use std::os::unix::fs::symlink;
    let temp = tempfile::Builder::new()
        .prefix("dirs-")
        .tempdir_in("/var/tmp")
        .unwrap();
    let root = temp.path().canonicalize().unwrap();
    let cwd = root.join("main");
    let first = root.join("first");
    let second = root.join("second");
    let nested = first.join("nested");
    let sensitive = root.join("home/.ssh");
    for dir in [&cwd, &nested, &second, &sensitive] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let alias = root.join("alias");
    symlink(&first, &alias).unwrap();
    let (server, mut client) = directory_server(&root).await;
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.additionalDirectories"))
    );
    let created = client.rpc(
        "session.create",
        json!({"cwd":cwd,"permissionPolicy":{"preset":"workspace-write","allowedTools":["exec"]}}),
    ).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    let branch = json!({"sessionId":id,"branchId":"main"});
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    let session = server.agent().unwrap().get_session(id).unwrap();
    let grants = session.session_service::<SessionGrants>().unwrap();
    let permission = session
        .line("main")
        .unwrap()
        .service::<Permission>()
        .unwrap();
    let decide = async |name: &str, path: &std::path::Path| {
        permission
            .decide(
                DecisionRequest {
                    call: dim_agent_types::ApprovalCallData {
                        name: name.into(),
                        input: json!({"path":path,"content":"data"})
                            .as_object()
                            .unwrap()
                            .clone(),
                    },
                    risk: Some(format!("{name}_filesystem")),
                },
                Arc::new(|| Box::pin(std::future::pending())),
            )
            .await
            .unwrap()
    };
    let set = "session.additional_directories.set";
    let replace = |dirs: Value| json!({"sessionId":id,"directories":dirs});
    let file = first.join("probe");
    assert!(matches!(decide("write", &file).await, Decision::Ask { .. }));
    assert_ok(
        &client
            .rpc(set, replace(json!([alias, first, nested, cwd])))
            .await,
    );
    assert_eq!(
        grants.additional_directories().await,
        [first.clone(), nested.clone()]
    );
    let routed = server.agent().unwrap().routed_session(id).unwrap();
    assert_eq!(
        routed
            .scope()
            .call(dim_agent_runtime::SessionCall::new(
                "sessionGrants",
                "additionalDirectories",
                vec![],
            ))
            .await
            .unwrap(),
        Some(json!(grants.additional_directories().await))
    );
    assert_eq!(decide("read", &file).await, Decision::Allow);
    assert_eq!(decide("write", &file).await, Decision::Allow);
    let forbidden = root.join("linked");
    symlink(&sensitive, &forbidden).unwrap();
    let plain = root.join("file");
    std::fs::write(&plain, "data").unwrap();
    for bad in [
        root.clone(),
        root.join("product"),
        sensitive,
        root.join("home"),
        forbidden,
        plain,
        root.join("missing"),
        "relative".into(),
    ] {
        let error = client.rpc(set, replace(json!([second, bad]))).await;
        assert_eq!(error["error"]["code"], -32602, "{bad:?}: {error}");
        assert_eq!(
            grants.additional_directories().await,
            [first.clone(), nested.clone()]
        );
    }
    assert!(matches!(
        decide("write", &second.join("other")).await,
        Decision::Ask { .. }
    ));
    assert_eq!(decide("write", &file).await, Decision::Allow);
    std::fs::remove_file(&alias).unwrap();
    symlink(&second, &alias).unwrap();
    assert_eq!(grants.additional_directories().await, [nested]);
    assert!(matches!(decide("write", &file).await, Decision::Ask { .. }));
    assert_ok(&client.rpc(set, replace(json!([first]))).await);
    for mode in ["read-only", "workspace-write"] {
        let version =
            client.rpc("session.permission.get", branch.clone()).await["result"]["version"].clone();
        assert_ok(
            &client
                .rpc(
                    "session.permission.update",
                    json!({"sessionId":id,"branchId":"main","expectedVersion":version,
            "policy":{"preset":mode,"allowedTools":["exec"]}}),
                )
                .await,
        );
        assert_eq!(decide("read", &file).await, Decision::Allow);
        let write = decide("write", &file).await;
        if mode == "read-only" {
            assert!(matches!(write, Decision::Deny { .. }), "{write:?}");
        } else {
            assert_eq!(write, Decision::Allow);
        }
    }
    let shell = session
        .line("main")
        .unwrap()
        .service::<ShellSession>()
        .unwrap();
    let run = async |name: &str| {
        shell
            .run_command(ShellCommandRequest {
                command: match name {
                    "remember" => "dim_reorder_probe=preserved".into(),
                    "recall" => format!(
                        "printf %s \"$dim_reorder_probe\" > '{}'",
                        first.join(name).display()
                    ),
                    _ => format!("printf data > '{}'", first.join(name).display()),
                },
                title: None,
                context: CallContext {
                    turn_id: name.into(),
                    request_id: name.into(),
                    call_id: name.into(),
                },
                timeout_ms: 15_000,
                run_in_background: false,
                env: None,
                expected_cwd: None,
            })
            .await
            .unwrap()
    };
    let backend = client.rpc("host.execution.backend", json!({})).await;
    assert_ok(&backend);
    let sandboxed = backend["result"]["available"].as_bool().unwrap();
    if sandboxed {
        assert_ok(&client.rpc(set, replace(json!([first, second]))).await);
        run("remember").await;
        assert_ok(&client.rpc(set, replace(json!([second, first]))).await);
        run("recall").await;
        assert_eq!(
            std::fs::read_to_string(first.join("recall")).unwrap(),
            "preserved",
            "reordering the same roots must preserve the persistent shell"
        );
        assert_ok(&client.rpc(set, replace(json!([first]))).await);
        let written = run("before").await;
        assert_eq!(
            std::fs::read_to_string(first.join("before")).unwrap(),
            "data",
            "{written:?}"
        );
        let cmd = format!("printf exec > '{}'", file.display());
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({"sessionId":id,"branchId":"main",
            "text":format!("tool:exec {}",json!({"command":cmd,"title":"Write file"}))}),
                )
                .await,
        );
        assert_ok(&client.rpc("session.idle", branch.clone()).await);
        let events = chain_events(&session, "main", ..).await.unwrap();
        let result = events.iter().rev().find_map(|event| match &event.kind {
            EventKind::ToolResult(data) => Some(&data.results[0].result),
            _ => None,
        });
        assert!(
            result.is_some_and(|tool| tool.is_error != Some(true)),
            "{result:?}"
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "exec");
    }
    let environment = async || {
        chain_events(&session, "main", ..)
            .await
            .unwrap()
            .iter()
            .rev()
            .find_map(|event| {
                let EventKind::InputMessage(data) = &event.kind else {
                    return None;
                };
                data.blocks.iter().find_map(|block| match block {
                    dim_agent_types::InputBlock::Raw { text, .. }
                        if text.contains("dim/environment/context") =>
                    {
                        Some(text.clone())
                    }
                    _ => None,
                })
            })
            .unwrap()
    };
    assert!(environment().await.contains(&format!(
        "<additional_directory>{}</additional_directory>",
        first.display()
    )));
    assert_ok(&client.rpc(set, replace(json!([]))).await);
    assert!(!environment().await.contains("<additional_directory>"));
    if sandboxed {
        let denied = run("after").await;
        assert!(!first.join("after").exists(), "{denied:?}");
    }
    assert!(matches!(decide("write", &file).await, Decision::Ask { .. }));
    let platform = server.service::<HostPlatform>().unwrap();
    assert!(take_revoked_write_roots(&platform).is_empty());
    for method in ["session.grants.add", "workspace.grants.add"] {
        let mut params = json!({"path":first,"mode":"write","kind":"dir"});
        if method.starts_with("session") {
            params["sessionId"] = json!(id);
        } else {
            params["workspaceRoot"] = json!(cwd);
        }
        assert_ok(&client.rpc(method, params).await);
        assert_ok(&client.rpc(set, replace(json!([first]))).await);
        assert_ok(&client.rpc(set, replace(json!([]))).await);
        assert_eq!(decide("write", &file).await, Decision::Allow);
        assert!(take_revoked_write_roots(&platform).is_empty());
        if method.starts_with("session") {
            assert_ok(
                &client
                    .rpc(
                        "session.grants.remove",
                        json!({"sessionId":id,"path":first}),
                    )
                    .await,
            );
            assert!(matches!(decide("write", &file).await, Decision::Ask { .. }));
            assert_eq!(
                take_revoked_write_roots(&platform),
                std::slice::from_ref(&first)
            );
        }
    }
    assert_ok(&client.rpc(set, replace(json!([second]))).await);
    assert_ok(
        &client
            .rpc(
                "session.grants.add",
                json!({"sessionId":id,"path":second,"mode":"write","kind":"dir"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.grants.remove",
                json!({"sessionId":id,"path":second}),
            )
            .await,
    );
    assert!(take_revoked_write_roots(&platform).is_empty());
    assert_eq!(
        decide("write", &second.join("other")).await,
        Decision::Allow
    );
    server.restart("Agents").await.unwrap();
    assert_eq!(
        grants.additional_directories().await,
        std::slice::from_ref(&second)
    );
    assert_ok(&client.rpc("session.detach", json!({"sessionId":id})).await);
    let agent = server.agent().unwrap();
    settled("unload after detaching", async {
        while agent.get_session(id).is_some() || server.has_session_slot(id) {
            server.unload_idle_sessions().await;
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(take_revoked_write_roots(&platform).is_empty());
    assert!(grants.additional_directories().await.is_empty());
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    let restored = server.agent().unwrap().get_session(id).unwrap();
    assert!(
        restored
            .session_service::<SessionGrants>()
            .unwrap()
            .additional_directories()
            .await
            .is_empty()
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn additional_directories_survive_until_attach_and_never_transfer_to_an_unlisted_fork() {
    use dim_agent_capabilities::permission::session_grants::SessionGrants;
    let temp = tempfile::Builder::new()
        .prefix("dirs-")
        .tempdir_in("/var/tmp")
        .unwrap();
    let root = temp.path().canonicalize().unwrap();
    let cwd = root.join("work");
    let dir = root.join("extra");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    let (server, _) = directory_server(&root).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let backend = client.rpc("host.execution.backend", json!({})).await;
    assert_ok(&backend);
    let sandboxed = backend["result"]["available"].as_bool().unwrap();
    let create = json!({"cwd":cwd,"interactive":true,"additionalDirectories":[dir],
        "permissionPolicy":{"preset":"workspace-write","allowedTools":["exec"]}});
    let source = client.rpc("session.create", create.clone()).await;
    assert_ok(&source);
    let source_id = &source["result"]["sessionId"];
    let mut peer = super::acp_v2::directory_peer(&server, false).await;
    for kind in ["created", "empty", "listed"] {
        let response = match kind {
            "created" => source.clone(),
            "empty" => {
                client
                    .rpc("session.fork", json!({"sessionId":source_id,"at":0}))
                    .await
            }
            _ => {
                client
                    .rpc(
                        "session.fork",
                        json!({"sessionId":source_id,"at":0,"additionalDirectories":[dir]}),
                    )
                    .await
            }
        };
        assert_ok(&response);
        let id = response["result"]["sessionId"].as_str().unwrap();
        server.unload_idle_sessions().await;
        assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
        let session = server.agent().unwrap().get_session(id).unwrap();
        let grants = session.session_service::<SessionGrants>().unwrap();
        let allowed = kind != "empty";
        if allowed {
            assert_eq!(
                grants.additional_directories().await,
                std::slice::from_ref(&dir)
            );
        } else {
            assert!(grants.additional_directories().await.is_empty());
        }
        for tool in ["write", "exec"] {
            if tool == "exec" && (!sandboxed || !allowed) {
                continue;
            }
            let target = dir.join(format!("{kind}-{tool}"));
            let input = if tool == "exec" {
                json!({"command":format!("printf data > '{}'",target.display()), "title":"Write file"})
            } else {
                json!({"path":target,"content":"data"})
            };
            assert_ok(
                &client
                    .rpc(
                        "session.submit",
                        json!({"sessionId":id,"branchId":"main",
                "text":format!("tool:{tool} {input}")}),
                    )
                    .await,
            );
            if !allowed {
                let approval = client.notice("approval.request").await;
                assert_eq!(approval["params"]["sessionId"], id);
                assert!(!target.exists());
                assert_ok(
                    &client
                        .rpc(
                            "approval.respond",
                            json!({"sessionId":id,"branchId":"main",
                    "requestId":approval["params"]["requestId"],"decision":"deny"}),
                        )
                        .await,
                );
            }
            assert_ok(
                &client
                    .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
                    .await,
            );
            let events = chain_events(&session, "main", ..).await.unwrap();
            let result = events
                .iter()
                .rev()
                .find_map(|event| match &event.kind {
                    EventKind::ToolResult(data) => Some(&data.results[0].result),
                    _ => None,
                })
                .unwrap();
            assert_eq!(
                result.is_error == Some(true),
                !allowed,
                "{kind} {tool}: {result:?}"
            );
            assert_eq!(target.exists(), allowed, "{kind} {tool}: {result:?}");
        }
        if kind == "listed" {
            for loaded in [source_id.as_str().unwrap(), id] {
                peer.ok(
                    "session/load",
                    json!({"sessionId":loaded,"cwd":cwd,"mcpServers":[]}),
                )
                .await;
                assert!(
                    server
                        .agent()
                        .unwrap()
                        .get_session(loaded)
                        .unwrap()
                        .session_service::<SessionGrants>()
                        .unwrap()
                        .additional_directories()
                        .await
                        .is_empty()
                );
            }
        }
    }
    peer.finish().await;
    let mut creator = Client::new_version(&server, false, 4).await;
    let abandoned = creator.rpc("session.create", create).await;
    assert_ok(&abandoned);
    let id = abandoned["result"]["sessionId"].as_str().unwrap();
    drop(creator);
    settled("the creating connection closed before attachment", async {
        while server.has_session_slot(id) {
            server.unload_idle_sessions().await;
            tokio::task::yield_now().await;
        }
    })
    .await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn additional_directories_unchanged_sets_leave_the_environment_alone() {
    use dim_agent_capabilities::prompt::{
        Prompt, PromptConfigure, PromptSourceAdoption, snapshot, sources::environments_update,
    };
    let temp = private_temp_dir("dirs-");
    let root = temp.path().canonicalize().unwrap();
    let cwd = root.join("main");
    let first = root.join("first");
    let second = root.join("second");
    for dir in [&cwd, &first, &second] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let (server, mut client) = directory_server(&root).await;
    let created = client.rpc("session.create", json!({"cwd":cwd})).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    let line = server
        .agent()
        .unwrap()
        .get_session(id)
        .unwrap()
        .line("main")
        .unwrap();
    let prompt = line.service::<Prompt>().unwrap();
    let target = environments_update().reload.remove(0);
    let key = (target.source.clone(), target.scope.clone());
    for dirs in [json!([]), json!([first, second])] {
        let set = "session.additional_directories.set";
        let params = |list: Value| json!({"sessionId":id,"directories":list});
        assert_ok(&client.rpc(set, params(dirs.clone())).await);
        assert!(snapshot(&prompt).entries.contains_key(&key));
        prompt
            .configure(PromptConfigure {
                sources: vec![PromptSourceAdoption {
                    target: target.clone(),
                    entry: None,
                    version: None,
                }],
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(!snapshot(&prompt).entries.contains_key(&key));
        let mut reordered = dirs.clone();
        reordered.as_array_mut().unwrap().reverse();
        assert_ok(&client.rpc(set, params(reordered)).await);
        assert!(
            !snapshot(&prompt).entries.contains_key(&key),
            "refreshed {dirs}"
        );
    }
    server.shutdown();
    server.join().await.unwrap();
}

async fn try_directory_write(
    server: &RunningServer,
    client: &mut Client,
    id: &str,
    tool: &str,
    target: &std::path::Path,
) -> bool {
    let session = server.agent().unwrap().get_session(id).unwrap();
    let start = session.sequence("main").unwrap();
    let marker = std::path::Path::new(&session.config().cwd)
        .join(format!("started-{}", uuid::Uuid::new_v4()));
    let input = if tool == "write" {
        json!({"path":target,"content":"data"})
    } else {
        json!({"command":format!("printf started > '{}' && printf data > '{}'",
            marker.display(),target.display()),"title":"Write file"})
    };
    assert!(!target.exists());
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main",
        "text":format!("tool:{tool} {input}")}),
            )
            .await,
    );
    let idle = client
        .send("session.idle", json!({"sessionId":id,"branchId":"main"}))
        .await;
    loop {
        let value = if let Some(i) = client
            .notices
            .iter()
            .position(|v| v["method"] == "approval.request")
        {
            client.notices.remove(i)
        } else {
            client.read("tool completion or approval").await
        };
        if value["id"] == idle {
            assert_ok(&value);
            break;
        }
        if value["method"] == "approval.request" {
            assert_eq!(value["params"]["sessionId"], id);
            client
                .send(
                    "approval.respond",
                    json!({"sessionId":id,"branchId":"main",
                "requestId":value["params"]["requestId"],"decision":"deny"}),
                )
                .await;
        }
    }
    let events = chain_events(&session, "main", ..).await.unwrap();
    let result = events
        .iter()
        .rev()
        .take_while(|event| event.sequence > start)
        .find_map(|event| match &event.kind {
            EventKind::ToolResult(data) => Some(&data.results[0].result),
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing tool result for {tool} {target:?}"));
    if session.config().permission_policy.preset == dim_agent_types::PermissionPreset::ReadOnly {
        assert!(!marker.exists());
        assert!(
            matches!(&result.content,dim_agent_types::ToolContent::Text(text)
            if text.contains("read-only preset")),
            "{result:?}"
        );
    } else if tool != "write" {
        assert_eq!(
            std::fs::read_to_string(&marker).as_deref().ok(),
            Some("started"),
            "{tool} must run before judging {target:?}: {result:?}"
        );
    }
    let wrote = target.exists();
    if wrote {
        assert!(std::fs::read_to_string(target).unwrap().starts_with("data"));
    } else {
        eprintln!("{tool} {target:?}: {result:?}");
    }
    wrote
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn additional_directories_admission_and_write_boundaries() {
    use dim_agent_capabilities::host_platform::FileToolBoundary;
    use std::os::unix::fs::{MetadataExt, symlink};
    for (column, mode) in ["read-only", "workspace-write", "strict"]
        .into_iter()
        .enumerate()
    {
        let temp = tempfile::Builder::new()
            .prefix("dirs-")
            .tempdir_in("/var/tmp")
            .unwrap();
        let root = temp.path().canonicalize().unwrap();
        let cwd = root.join("project/main");
        let extra = root.join("extra");
        let prefix = root.join("extra-other");
        let outside = root.join("outside");
        let replaced = root.join("slot/replaced");
        for path in [
            cwd.join(".git"),
            cwd.join(".agents"),
            extra.join(".git"),
            extra.join(".agents"),
            prefix.clone(),
            outside.clone(),
            replaced.clone(),
            root.join("home/.ssh"),
            root.join("home/.config/gh"),
            root.join("product/native"),
        ] {
            std::fs::create_dir_all(path).unwrap();
        }
        symlink(&outside, extra.join("link")).unwrap();
        symlink(&extra, root.join("alias")).unwrap();
        std::fs::write(root.join("file"), "data").unwrap();
        let strict = mode == "strict";
        let boundary = strict.then(|| FileToolBoundary {
            workspace: cwd.clone(),
            home: cwd.clone(),
            write_roots: vec![extra.clone(), root.join("slot")],
            read_only_roots: vec![],
        });
        let (server, mut client) = directory_server_with(&root, boundary, None).await;
        let backend = client.rpc("host.execution.backend", json!({})).await;
        assert_ok(&backend);
        let sandboxed = backend["result"]["available"].as_bool().unwrap();
        let mut sessions = Vec::new();
        for tool in ["write", "exec", "execute"] {
            if tool != "write" && !sandboxed {
                eprintln!("SKIP {mode} {tool}: no sandbox backend");
                continue;
            }
            let mut policy = json!({"preset": if strict {"workspace-write"} else {mode}});
            if mode != "read-only" && tool != "write" {
                policy["allowedTools"] = json!([tool]);
            }
            let created = client
                .rpc(
                    "session.create",
                    json!({"cwd":cwd,"tools":[tool],
                "toolMode":if tool=="execute" {"shell"} else {"normal"},
                "permissionPolicy":policy}),
                )
                .await;
            assert_ok(&created);
            let id = created["result"]["sessionId"].as_str().unwrap();
            assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
            let set = "session.additional_directories.set";
            if mode == "workspace-write" && tool == "write" {
                let uid = root.metadata().unwrap().uid();
                let session_temp = std::env::temp_dir().join(format!("dim-s-{uid}"));
                for (path, accept) in [
                    (extra.clone(), true),
                    (root.join("alias"), true),
                    ("/".into(), false),
                    (root.join("home"), false),
                    (root.join("product"), false),
                    (root.clone(), false),
                    (root.join("product/native"), false),
                    (root.join("home/.ssh"), false),
                    (root.join("home/.config/gh"), false),
                    (root.join("home/.config"), false),
                    (session_temp, false),
                    (root.join("project"), true),
                    (cwd.join(".agents"), true),
                    (root.join("missing"), false),
                    (root.join("file"), false),
                    ("relative".into(), false),
                    (cwd.join("../../extra"), true),
                    (cwd.join("../../product"), false),
                    #[cfg(target_os = "macos")]
                    (root.join("EXTRA"), true),
                    #[cfg(target_os = "macos")]
                    (root.join("PRODUCT"), false),
                ] {
                    #[cfg(target_os = "macos")]
                    if path == root.join("EXTRA") && !path.exists() {
                        eprintln!("SKIP case alias on a case-sensitive volume");
                        continue;
                    }
                    let reply = client
                        .rpc(set, json!({"sessionId":id,"directories":[path]}))
                        .await;
                    if accept {
                        assert!(reply["result"].is_object(), "{path:?}: {reply}");
                    } else {
                        assert_eq!(reply["error"]["code"], -32602, "{path:?}: {reply}");
                    }
                }
            }
            if strict {
                let reply = client
                    .rpc(set, json!({"sessionId":id,"directories":[outside]}))
                    .await;
                assert_eq!(reply["error"]["code"], -32602, "{reply}");
            }
            assert_ok(
                &client
                    .rpc(set, json!({"sessionId":id,"directories":[extra,replaced]}))
                    .await,
            );
            sessions.push((tool, id.to_owned()));
        }
        for (row, (dir, allowed)) in [
            (extra.clone(), [false, true, true]),
            (extra.join("link"), [false, false, false]),
            (prefix, [false, false, false]),
            (cwd.join(".git"), [false, true, true]),
            (extra.join(".git"), [false, true, true]),
            (cwd.join(".agents"), [false, true, true]),
            (extra.join(".agents"), [false, true, true]),
            (replaced.clone(), [false, false, false]),
        ]
        .into_iter()
        .enumerate()
        {
            if dir == replaced {
                std::fs::remove_dir(&dir).unwrap();
                symlink(&outside, &dir).unwrap();
            }
            for (tool, id) in &sessions {
                let target = dir.join(format!("{row}-{tool}"));
                let wrote = try_directory_write(&server, &mut client, id, tool, &target).await;
                assert_eq!(wrote, allowed[column], "{mode} {tool} {dir:?}");
            }
        }
        server.shutdown();
        server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn additional_directories_disappearing_across_server_instances_do_not_block_prompts() {
    for (v2, deleted) in [(false, false), (true, false), (false, true), (true, true)] {
        let temp = tempfile::Builder::new()
            .prefix("dirs-")
            .tempdir_in("/var/tmp")
            .unwrap();
        let root = temp.path().canonicalize().unwrap();
        let cwd = root.join("main");
        let extra = root.join("extra");
        std::fs::create_dir(&cwd).unwrap();
        std::fs::create_dir(&extra).unwrap();
        let (server, _) = directory_server(&root).await;
        let mut client = Client::new_version(&server, false, 3).await;
        let endpoint = server.unix_path.clone().unwrap();
        let created = client
            .rpc(
                "session.create",
                json!({
                    "cwd":cwd,"permissionPolicy":{"preset":"workspace-write"},
                    "additionalDirectories":[extra]
                }),
            )
            .await;
        assert_ok(&created);
        let id = created["result"]["sessionId"].as_str().unwrap();
        assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
        let before = extra.join("before");
        assert!(try_directory_write(&server, &mut client, id, "write", &before).await);
        std::fs::remove_file(&before).unwrap();
        let mut peer = super::acp_v2::directory_peer(&server, v2).await;
        peer.ok(
            "session/resume",
            json!({"sessionId":id,"cwd":cwd,
            "mcpServers":[],"additionalDirectories":[extra]}),
        )
        .await;
        drop(client);
        server.shutdown();
        server.join().await.unwrap();
        if deleted {
            std::fs::remove_dir(&extra).unwrap();
        }
        let (server, mut client) = directory_server_with(&root, None, Some(endpoint)).await;
        if v2 {
            peer.wait_update(|u| {
                u["sessionUpdate"] == "notice"
                    && u["severity"] == "warning"
                    && u["title"]
                        .as_str()
                        .is_some_and(|s| s.contains("Additional directories"))
            })
            .await;
        } else {
            settled("v1 recovery", async {
                loop {
                    let list = peer.send("session/list", json!({})).await;
                    let response = peer.reply(list).await;
                    if response["result"].is_object() {
                        break;
                    }
                    assert_eq!(
                        response["error"]["data"]["code"], "daemon_unavailable",
                        "{response}"
                    );
                    tokio::task::yield_now().await;
                }
            })
            .await;
            peer.wait_update(|u| u["_meta"]["dim/history"]["replace"] == true)
                .await;
        }
        let reply = peer
            .ok(
                "session/prompt",
                json!({"sessionId":id,"prompt":[{"type":"text","text":"hello"}]}),
            )
            .await;
        if v2 {
            assert!(reply["messageId"].is_string(), "{reply}");
            peer.wait_update(|u| {
                u["sessionUpdate"] == "state_update" && u["stopReason"] == "end_turn"
            })
            .await;
        } else {
            assert_eq!(reply["stopReason"], "end_turn", "{reply}");
        }
        assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
        assert_ok(
            &client
                .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
                .await,
        );
        peer.finish().await;
        if deleted {
            std::fs::create_dir(&extra).unwrap();
        }
        let args =
            json!({"sessionId":id,"cwd":cwd,"mcpServers":[],"additionalDirectories":[extra]});
        verify_reopen(&server, &mut client, id, args, &extra, v2).await;
        server.shutdown();
        server.join().await.unwrap();
    }
}

pub(super) async fn verify_reopen(
    server: &RunningServer,
    client: &mut Client,
    id: &str,
    args: Value,
    extra: &std::path::Path,
    v2: bool,
) {
    assert!(super::acp_v2::directories(server, id).await.is_empty());
    assert!(!try_directory_write(server, client, id, "write", &extra.join("after")).await);
    let mut peer = super::acp_v2::directory_peer(server, v2).await;
    peer.ok("session/resume", args).await;
    assert_eq!(
        super::acp_v2::directories(server, id).await,
        [extra.to_owned()]
    );
    peer.finish().await;
    assert!(try_directory_write(server, client, id, "write", &extra.join("reopened")).await);
}

async fn directory_pair() -> (tempfile::TempDir, RunningServer, Client, String) {
    let temp = tempfile::Builder::new()
        .prefix("dirs-")
        .tempdir_in("/var/tmp")
        .unwrap();
    let root = temp.path().canonicalize().unwrap();
    for dir in ["main", "slow", "healthy", "other"] {
        std::fs::create_dir(root.join(dir)).unwrap();
    }
    let (server, mut client) = directory_server(&root).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd":root.join("main"),
                "permissionPolicy":{"preset":"workspace-write","allowedTools":["exec"]},
                "additionalDirectories":[root.join("slow"),root.join("healthy")]
            }),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    (temp, server, client, id)
}

async fn with_frozen_directory_clock<T>(work: impl Future<Output = T>) -> T {
    tokio::time::pause();
    let start = std::time::Instant::now();
    let result = tokio::select! {
        result = work => result,
        () = async {
            while start.elapsed() < FLOW_GUARD {
                tokio::task::yield_now().await;
            }
        } => panic!("directory operation stalled while the clock was paused"),
    };
    tokio::time::resume();
    result
}

#[tokio::test]
async fn live_directories_skip_a_stalled_root_until_it_recovers() {
    use dim_agent_capabilities::permission::session_grants::SessionGrants;
    use dim_app_server::permissions::session_grants::testing::hold;
    let (temp, server, mut client, id) = directory_pair().await;
    let root = temp.path().canonicalize().unwrap();
    let slow = root.join("slow");
    let healthy = root.join("healthy");
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let grants = session.session_service::<SessionGrants>().unwrap();
    let mut gate = hold(&format!("read:{}", slow.display()));
    let mut first = std::pin::pin!(grants.additional_directories());
    tokio::select! {
        _ = &mut gate.validating => {}
        result = &mut first => panic!("read missed the gate: {result:?}"),
    }
    let (first, concurrent) = tokio::time::timeout(Duration::from_secs(4), async {
        tokio::join!(first, grants.additional_directories())
    })
    .await
    .unwrap();
    assert_eq!(first, std::slice::from_ref(&healthy));
    assert_eq!(concurrent, first);
    with_frozen_directory_clock(async {
        let start = tokio::time::Instant::now();
        assert_eq!(
            grants.additional_directories().await,
            std::slice::from_ref(&healthy)
        );
        assert_eq!(start.elapsed(), Duration::ZERO);
    })
    .await;
    let main = root.join("main");
    assert!(try_directory_write(&server, &mut client, &id, "write", &healthy.join("good")).await);
    assert!(try_directory_write(&server, &mut client, &id, "write", &main.join("local")).await);
    let read = json!({"path":main.join("local")});
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": id, "branchId":"main","text":format!("tool:read {read}")
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
            .await,
    );
    let events = chain_events(&session, "main", ..).await.unwrap();
    let result = events
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::ToolResult(data) => Some(&data.results[0].result),
            _ => None,
        })
        .unwrap();
    assert!(
        matches!(&result.content, dim_agent_types::ToolContent::Text(text) if text.contains("data")),
        "{result:?}"
    );
    assert!(!try_directory_write(&server, &mut client, &id, "write", &slow.join("blocked")).await);
    let backend = client.rpc("host.execution.backend", json!({})).await;
    assert_ok(&backend);
    if backend["result"]["available"] == true {
        assert!(
            try_directory_write(&server, &mut client, &id, "exec", &main.join("command")).await
        );
    }
    drop(gate);
    tokio::time::timeout(Duration::from_secs(4), async {
        while !grants.additional_directories().await.contains(&slow) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(try_directory_write(&server, &mut client, &id, "write", &slow.join("restored")).await);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test]
async fn live_directories_check_the_committed_list_before_admission() {
    use dim_agent_capabilities::permission::session_grants::SessionGrants;
    use dim_app_server::permissions::session_grants::testing::hold;
    let (temp, server, mut client, id) = directory_pair().await;
    let root = temp.path().canonicalize().unwrap();
    let slow = root.join("slow");
    let other = root.join("other");
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let grants = session.session_service::<SessionGrants>().unwrap();
    with_frozen_directory_clock(async {
        for (path, next) in [(&slow, vec![other.clone()]), (&other, vec![])] {
            let mut gate = hold(&format!("read:{}", path.display()));
            let mut read = std::pin::pin!(grants.additional_directories());
            tokio::select! {
                _ = &mut gate.validating => {}
                result = &mut read => panic!("read missed the gate: {result:?}"),
            }
            assert_ok(
                &client
                    .rpc(
                        "session.additional_directories.set",
                        json!({"sessionId":id,"directories":next}),
                    )
                    .await,
            );
            assert_eq!(grants.additional_directories().await, next);
            drop(gate);
            assert_eq!(read.await, next);
        }
    })
    .await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_directories_timeout_keeps_only_verified_unchanged_entries() {
    use dim_agent_capabilities::permission::session_grants::SessionGrants;
    use dim_app_server::permissions::session_grants::testing::hold;
    let (temp, server, mut client, id) = directory_pair().await;
    let root = temp.path().canonicalize().unwrap();
    let slow = root.join("slow");
    let healthy = root.join("healthy");
    let other = root.join("other");
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let grants = session.session_service::<SessionGrants>().unwrap();
    let mut gate = hold(&format!("read:{}", slow.display()));
    let mut read = std::pin::pin!(grants.additional_directories());
    tokio::select! {
        _ = &mut gate.validating => {}
        result = &mut read => panic!("read missed the gate: {result:?}"),
    }
    assert_ok(
        &client
            .rpc(
                "session.additional_directories.set",
                json!({"sessionId":id,"directories":[healthy,other]}),
            )
            .await,
    );
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(4), read)
            .await
            .unwrap(),
        std::slice::from_ref(&healthy)
    );
    assert_eq!(grants.additional_directories().await, [healthy, other]);
    drop(gate);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_directories_clear_does_not_change_an_admitted_command() {
    clear_during_command(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_directories_another_client_clears_while_a_command_is_running() {
    clear_during_command(true).await;
}

async fn clear_during_command(another_client: bool) {
    use dim_agent_capabilities::{
        host_platform::{HostPlatform, testing::take_revoked_write_roots},
        shell::session::{CallContext, ShellCommandRequest, ShellSession},
    };
    use std::io::Write;
    let (temp, server, mut client, id) = directory_pair().await;
    let backend = client.rpc("host.execution.backend", json!({})).await;
    assert_ok(&backend);
    if backend["result"]["available"] == true {
        let root = temp.path().canonicalize().unwrap();
        let platform = server.service::<HostPlatform>().unwrap();
        let mut other = if another_client {
            let mut other = Client::new_version(&server, false, 4).await;
            assert_ok(&other.rpc("session.attach", json!({"sessionId":id})).await);
            Some(other)
        } else {
            None
        };
        let gate = root.join("main/gate");
        let started = root.join("main/started");
        let target = root.join("slow/allowed");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&gate)
                .status()
                .unwrap()
                .success()
        );
        let mut pipe = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&gate)
            .unwrap();
        let session = server.agent().unwrap().get_session(&id).unwrap();
        let shell = session
            .line("main")
            .unwrap()
            .service::<ShellSession>()
            .unwrap();
        let mut running = std::pin::pin!(shell.run_command(ShellCommandRequest {
            command: format!(
                "cd '{}' && printf started > '{}' && read value < '{}' && printf %s \"$value\" > '{}'",
                root.join("slow").display(),
                started.display(),
                gate.display(),
                target.display()
            ),
            title: None,
            context: CallContext {
                turn_id: "running".into(),
                request_id: "running".into(),
                call_id: "running".into()
            },
            timeout_ms: 15_000,
            run_in_background: false,
            env: None,
            expected_cwd: None,
        }));
        tokio::select! {
            result = &mut running => panic!("command ended before clear: {result:?}"),
            () = async {
                while !tokio::fs::try_exists(&started).await.unwrap() {
                    tokio::task::yield_now().await;
                }
            } => {}
        }
        assert_ok(
            &other
                .as_mut()
                .unwrap_or(&mut client)
                .rpc(
                    "session.additional_directories.set",
                    json!({"sessionId":id,"directories":[]}),
                )
                .await,
        );
        assert!(take_revoked_write_roots(&platform).is_empty());
        writeln!(pipe, "data").unwrap();
        let result = running.await.unwrap();
        assert_eq!(
            std::fs::read_to_string(target).as_deref().ok(),
            Some("data"),
            "{result:?}"
        );
        assert!(
            !try_directory_write(&server, &mut client, &id, "exec", &root.join("slow/next")).await
        );
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fork_destinations_obey_creation_boundaries_and_replace_the_writable_roots() {
    use dim_agent_capabilities::{
        host_platform::FileToolBoundary,
        permission::{Decision, DecisionRequest, Permission, session_grants::SessionGrants},
    };
    let temp = tempfile::tempdir_in("/var/tmp").unwrap();
    let root = temp.path().canonicalize().unwrap();
    let source = root.join("source");
    let target = root.join("target");
    let extra = root.join("extra");
    let old = root.join("old");
    let outside = root.join("outside");
    for dir in [&source, &target, &old, &extra, &outside] {
        std::fs::create_dir(dir).unwrap();
    }
    let file = source.join("file");
    std::fs::write(&file, "unchanged").unwrap();
    let alias = source.join("escape");
    std::os::unix::fs::symlink(&outside, &alias).unwrap();
    let boundary = FileToolBoundary {
        workspace: source.clone(),
        home: source.clone(),
        write_roots: vec![target.clone(), extra.clone(), old.clone()],
        read_only_roots: vec![],
    };
    let (server, mut client) = directory_server_with(&root, Some(boundary), None).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd":source,"additionalDirectories":[old],
                "permissionPolicy":{"preset":"workspace-write","allowedTools":["exec"]}
            }),
        )
        .await;
    assert_ok(&created);
    let id = &created["result"]["sessionId"];
    assert_ok(
        &client
            .rpc(
                "session.grants.add",
                json!({
                    "sessionId":id,"path":extra.join("granted"),"kind":"file","mode":"write"
                }),
            )
            .await,
    );
    for cwd in [
        json!(outside),
        json!(alias),
        json!(file),
        json!(target.join("missing")),
        json!("relative"),
        Value::Null,
    ] {
        let new = client.rpc("session.create", json!({"cwd":cwd})).await;
        let copy = client
            .rpc("session.fork", json!({"sessionId":id,"at":0,"cwd":cwd}))
            .await;
        assert_eq!(new["error"]["code"], -32602, "{new}");
        assert_eq!(copy["error"]["code"], -32602, "{copy}");
    }
    let invalid = client
        .rpc(
            "session.fork",
            json!({
                "sessionId":id,"at":0,"cwd":target,"additionalDirectories":[extra,outside]
            }),
        )
        .await;
    assert_eq!(invalid["error"]["code"], -32602, "{invalid}");
    let listed = client
        .rpc("session.summaries", json!({"includeClosed":true}))
        .await;
    assert_eq!(listed["result"].as_array().unwrap().len(), 1);
    let copy = client
        .rpc(
            "session.fork",
            json!({
                "sessionId":id,"at":0,"cwd":target,"additionalDirectories":[extra,target]
            }),
        )
        .await;
    assert_ok(&copy);
    let fid = copy["result"]["sessionId"].as_str().unwrap();
    assert_ok(&client.rpc("session.attach", json!({"sessionId":fid})).await);
    let fork = server.agent().unwrap().get_session(fid).unwrap();
    let grants = fork.session_service::<SessionGrants>().unwrap();
    assert_eq!(grants.additional_directories().await, vec![extra]);
    let permission = fork.line("main").unwrap().service::<Permission>().unwrap();
    let decide = async |path: &std::path::Path| {
        permission
            .decide(
                DecisionRequest {
                    call: dim_agent_types::ApprovalCallData {
                        name: "write".into(),
                        input: json!({"path":path,"content":"data"})
                            .as_object()
                            .unwrap()
                            .clone(),
                    },
                    risk: Some("write_filesystem".into()),
                },
                Arc::new(|| Box::pin(std::future::pending())),
            )
            .await
            .unwrap()
    };
    assert!(matches!(
        decide(&source.join("probe")).await,
        Decision::Ask { .. }
    ));
    assert!(matches!(
        decide(&old.join("probe")).await,
        Decision::Ask { .. }
    ));
    for (session, expected) in [(id.as_str().unwrap(), 1), (fid, 0)] {
        let grants = server
            .agent()
            .unwrap()
            .get_session(session)
            .unwrap()
            .session_service::<SessionGrants>()
            .unwrap();
        let snapshot = grants
            .read(
                Default::default(),
                dim_agent_capabilities::host::cancelled_on(&CancellationToken::new()),
            )
            .await
            .unwrap();
        assert_eq!(snapshot.grants.len(), expected);
    }
    deletion::turn(
        &mut client,
        fid,
        r#"tool:write {"path":"local","content":"here"}"#,
    )
    .await;
    assert_eq!(
        std::fs::read_to_string(target.join("local")).unwrap(),
        "here"
    );
    assert!(!source.join("local").exists());
    let backend = client.rpc("host.execution.backend", json!({})).await;
    assert_ok(&backend);
    if backend["result"]["available"] == true {
        deletion::turn(
            &mut client,
            fid,
            r#"tool:exec {"command":"pwd > location","title":"Check working directory"}"#,
        )
        .await;
        assert_eq!(
            std::fs::read_to_string(target.join("location"))
                .unwrap()
                .trim(),
            target.to_str().unwrap()
        );
    }
    server.shutdown();
    server.join().await.unwrap();
}
