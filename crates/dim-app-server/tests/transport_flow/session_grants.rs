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
    dim_app_server::permission_rules::install(&mut builder);
    dim_app_server::session_grants::install(&mut builder);
    dim_agent_capabilities::file_access::install(&mut builder);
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
    assert_ok(
        &client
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
        approval::{Approval, DecideError, DecideRequest},
        model_provider::ModelProviderPlugin,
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

    let root = std::path::PathBuf::from("/tmp").join(format!("wg-{}", uuid::Uuid::new_v4()));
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
    dim_app_server::permission_rules::install(&mut builder);
    dim_app_server::session_grants::install(&mut builder);
    dim_agent_capabilities::file_access::install(&mut builder);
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
            .service::<dim_agent_capabilities::shell_session::ShellSession>()
            .unwrap();
        let shell_file = outside_dir.join("shell-granted.txt");
        let shell_revoked = outside_dir.join("shell-revoked.txt");
        let shell_ok = shell_session
            .run_command(dim_agent_capabilities::shell_session::ShellCommandRequest {
                command: format!("printf shell-ok > '{}'", shell_file.display()),
                title: Some("Shell write granted".into()),
                context: dim_agent_capabilities::shell_session::CallContext {
                    turn_id: "t-shell-1".into(),
                    request_id: "r-shell-1".into(),
                    call_id: "c-shell-1".into(),
                },
                timeout_ms: 15_000,
                run_in_background: false,
                env: None,
                expected_cwd: None,
            })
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
            .run_command(dim_agent_capabilities::shell_session::ShellCommandRequest {
                command: format!("printf nope > '{}'", shell_revoked.display()),
                title: Some("Shell write revoked".into()),
                context: dim_agent_capabilities::shell_session::CallContext {
                    turn_id: "t-shell-2".into(),
                    request_id: "r-shell-2".into(),
                    call_id: "c-shell-2".into(),
                },
                timeout_ms: 15_000,
                run_in_background: false,
                env: None,
                expected_cwd: None,
            })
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
            .run_command(dim_agent_capabilities::shell_session::ShellCommandRequest {
                command: format!("printf full-shell > '{}'", shell_full_file.display()),
                title: Some("Shell write under FullAccess".into()),
                context: dim_agent_capabilities::shell_session::CallContext {
                    turn_id: "t-shell-3".into(),
                    request_id: "r-shell-3".into(),
                    call_id: "c-shell-3".into(),
                },
                timeout_ms: 15_000,
                run_in_background: false,
                env: None,
                expected_cwd: None,
            })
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
            .run_command(dim_agent_capabilities::shell_session::ShellCommandRequest {
                command: format!("printf nope > '{}'", shell_back_file.display()),
                title: Some("Shell write after returning to WorkspaceWrite".into()),
                context: dim_agent_capabilities::shell_session::CallContext {
                    turn_id: "t-shell-4".into(),
                    request_id: "r-shell-4".into(),
                    call_id: "c-shell-4".into(),
                },
                timeout_ms: 15_000,
                run_in_background: false,
                env: None,
                expected_cwd: None,
            })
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
