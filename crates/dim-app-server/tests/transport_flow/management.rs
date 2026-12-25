use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owner_contributions_survive_reload_and_keep_entry_boundaries() {
    use std::os::unix::fs::PermissionsExt;
    let home = std::path::PathBuf::from("/tmp").join(format!("dm-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
    let (server, _) = launch_with_agent(
        Arc::new(MockTools),
        ServerConfig {
            product_home: Some(home.clone()),
            target_home: Some(home.join("rust")),
            ..Default::default()
        },
    )
    .await;
    let snapshot = server.diagnostics();
    let rpc = snapshot.plugins.iter().find(|p| p.name == "Rpc").unwrap();
    let owners: std::collections::BTreeSet<_> = snapshot
        .plugins
        .iter()
        .filter(|plugin| {
            plugin.id != rpc.id
                && plugin
                    .resolved_dependencies
                    .iter()
                    .any(|dependency| dependency.key.describe().contains("ManagementMethods"))
        })
        .map(|plugin| plugin.id)
        .collect();
    assert!(owners.len() >= 5, "management owners: {owners:?}");
    let mut pending = vec![rpc.id];
    let mut reached = std::collections::BTreeSet::new();
    while let Some(id) = pending.pop() {
        let plugin = snapshot.plugins.iter().find(|p| p.id == id).unwrap();
        for dependency in &plugin.resolved_dependencies {
            if reached.insert(dependency.provider) {
                pending.push(dependency.provider);
            }
        }
    }
    let names = |ids: &std::collections::BTreeSet<_>| {
        snapshot
            .plugins
            .iter()
            .filter(|p| ids.contains(&p.id))
            .map(|p| p.name.clone())
            .collect::<Vec<_>>()
    };
    assert!(
        reached.is_disjoint(&owners),
        "Rpc depends on management owners: {:?}",
        names(&reached.intersection(&owners).copied().collect())
    );
    let mut client = Client::new_version(&server, false, 3).await;
    let features = client.features.clone();
    for method in [
        "account.providers",
        "account.codex.status",
        "account.grok.status",
        "provider.list",
        "mcp.catalog",
        "skills.catalog",
    ] {
        assert!(
            features.as_array().unwrap().contains(&json!(method)),
            "{method}"
        );
        assert_ok(&client.rpc(method, json!({})).await);
    }
    assert!(
        !features
            .as_array()
            .unwrap()
            .contains(&json!("management.methods"))
    );
    assert_eq!(
        client.rpc("management.methods", json!({})).await["error"]["code"],
        -32601
    );
    assert_eq!(
        client.rpc("account.codex.unknown", json!({})).await["error"]["code"],
        -32601
    );
    let reply = client
        .rpc(
            "mcp.extra.echo",
            json!({"sessionId": uuid::Uuid::new_v4().to_string()}),
        )
        .await;
    assert_eq!(
        reply["error"]["data"]["appError"], "unknown_method",
        "{reply}"
    );
    server.restart("Mcp").await.unwrap();
    for method in ["mcp.catalog", "skills.catalog", "account.codex.status"] {
        assert_ok(&client.rpc(method, json!({})).await);
    }
    assert_eq!(
        Client::new_version(&server, false, 3).await.features,
        features
    );
    server.restart("Rpc").await.unwrap();
    client = Client::new_version(&server, false, 3).await;
    assert_eq!(client.features, features);
    for method in ["mcp.catalog", "skills.catalog", "account.codex.status"] {
        assert_ok(&client.rpc(method, json!({})).await);
    }
    let mut remote = Client::new_version(&server, true, 3).await;
    let mut legacy = Client::new_version(&server, false, 2).await;
    for (method, params) in [
        ("mcp.catalog", json!({})),
        ("skills.catalog", json!({})),
        ("skills.preview", json!({"source": {"path": "/"} })),
        ("skills.installations", json!({})),
        ("provider.catalog", json!({})),
        ("configuration.catalog", json!({})),
    ] {
        assert_eq!(
            remote.rpc(method, params.clone()).await["error"]["data"]["appError"],
            "local_transport_required"
        );
        assert_eq!(
            legacy.rpc(method, params).await["error"]["data"]["appError"],
            "unknown_method"
        );
    }
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn secrets_methods_are_local_only_and_absent_without_secrets_store() {
    use std::os::unix::fs::PermissionsExt;

    let home = std::path::PathBuf::from("/tmp").join(format!("dm-sec-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();

    let (without_store, _) = launch_with_agent(
        Arc::new(MockTools),
        ServerConfig {
            product_home: Some(home.join("no-store")),
            target_home: Some(home.join("no-store/state")),
            ..Default::default()
        },
    )
    .await;
    let mut plain_client = Client::new_version(&without_store, false, 3).await;
    for method in ["secrets.put", "secrets.list", "secrets.delete"] {
        assert!(
            !plain_client
                .features
                .as_array()
                .unwrap()
                .contains(&json!(method)),
            "{method}"
        );
    }
    assert_eq!(
        plain_client.rpc("secrets.list", json!({})).await["error"]["code"],
        -32601
    );
    drop(plain_client);
    without_store.shutdown();
    without_store.join().await.unwrap();

    let (server, _) = launch_with_agent(
        Arc::new(MockTools),
        ServerConfig {
            product_home: Some(home.join("with-store")),
            target_home: Some(home.join("with-store/state")),
            secrets_store: Some(home.join("vault/secrets.enc")),
            ..Default::default()
        },
    )
    .await;
    let mut local = Client::new_version(&server, false, 3).await;
    for method in ["secrets.put", "secrets.list", "secrets.delete"] {
        assert!(
            local.features.as_array().unwrap().contains(&json!(method)),
            "{method}"
        );
    }

    let empty = local.rpc("secrets.list", json!({})).await;
    assert_ok(&empty);
    assert_eq!(empty["result"]["secrets"], json!([]));

    let bad = local
        .rpc(
            "secrets.put",
            json!({
                "reference": "both",
                "value": "tok",
                "aws": {
                    "accessKeyId": "AKIAEXAMPLE1",
                    "secretAccessKey": "secret"
                }
            }),
        )
        .await;
    assert!(bad.get("error").is_some(), "{bad}");

    let reserved = local
        .rpc(
            "secrets.put",
            json!({"reference": "managed:spoofed", "value": "sk-nope"}),
        )
        .await;
    assert!(reserved.get("error").is_some(), "{reserved}");

    let reserved_delete = local
        .rpc("secrets.delete", json!({"reference": "managed:spoofed"}))
        .await;
    assert!(reserved_delete.get("error").is_some(), "{reserved_delete}");

    let bad_header = local
        .rpc(
            "secrets.put",
            json!({"reference": "bad-header", "value": "sk-bad\r\nheader"}),
        )
        .await;
    assert!(bad_header.get("error").is_some(), "{bad_header}");

    let put_token = local
        .rpc(
            "secrets.put",
            json!({"reference": "team-openai", "value": "sk-local-secret-1"}),
        )
        .await;
    assert_ok(&put_token);
    assert_eq!(put_token["result"]["reference"], "team-openai");
    assert_eq!(put_token["result"]["kind"], "token");

    let put_aws = local
        .rpc(
            "secrets.put",
            json!({
                "reference": "team-bedrock",
                "aws": {
                    "accessKeyId": "AKIAEXAMPLE2",
                    "secretAccessKey": "aws-secret-2",
                    "sessionToken": "sess-2"
                }
            }),
        )
        .await;
    assert_ok(&put_aws);
    assert_eq!(put_aws["result"]["kind"], "aws");

    let listed = local.rpc("secrets.list", json!({})).await;
    assert_ok(&listed);
    let listed_json = listed.to_string();
    assert!(!listed_json.contains("sk-local-secret-1"), "{listed}");
    assert!(!listed_json.contains("aws-secret-2"), "{listed}");
    assert_eq!(listed["result"]["secrets"].as_array().unwrap().len(), 2);

    let mut remote = Client::new_version(&server, true, 3).await;
    let mut legacy = Client::new_version(&server, false, 2).await;
    for (method, params) in [
        ("secrets.list", json!({})),
        (
            "secrets.put",
            json!({"reference": "remote-attempt", "value": "sk-nope"}),
        ),
        ("secrets.delete", json!({"reference": "team-openai"})),
    ] {
        assert_eq!(
            remote.rpc(method, params.clone()).await["error"]["data"]["appError"],
            "local_transport_required"
        );
        assert_eq!(
            legacy.rpc(method, params).await["error"]["data"]["appError"],
            "unknown_method"
        );
    }

    server.restart("Rpc").await.unwrap();
    let mut local = Client::new_version(&server, false, 3).await;
    let after_restart = local.rpc("secrets.list", json!({})).await;
    assert_ok(&after_restart);
    assert_eq!(
        after_restart["result"]["secrets"].as_array().unwrap().len(),
        2
    );

    let deleted = local
        .rpc("secrets.delete", json!({"reference": "team-openai"}))
        .await;
    assert_ok(&deleted);
    assert_eq!(deleted["result"]["deleted"], true);
    let deleted_again = local
        .rpc("secrets.delete", json!({"reference": "team-openai"}))
        .await;
    assert_ok(&deleted_again);
    assert_eq!(deleted_again["result"]["deleted"], false);

    drop(remote);
    drop(legacy);
    drop(local);
    server.shutdown();
    server.join().await.unwrap();

    let workspace = home.join("bounded-workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let boundary = dim_agent_capabilities::workspace_tools::FileToolBoundary {
        workspace: workspace.clone(),
        home: workspace.clone(),
        write_roots: Vec::new(),
        read_only_roots: Vec::new(),
    };
    let rejected_socket = private_temp_dir("dm-sb-");
    let rejected = launch_server::try_launch_server_with(
        launch_server::socket_dir_in(rejected_socket.path()),
        ServerConfig {
            product_home: Some(home.join("bounded-product")),
            target_home: Some(home.join("bounded-state")),
            secrets_store: Some(workspace.join("secrets.enc")),
            workspace_boundary: Some(boundary),
            ..Default::default()
        },
        |_| {},
    )
    .await;
    let err = rejected
        .err()
        .expect("vault inside workspace root must fail");
    assert!(
        err.to_string()
            .contains("--secrets-store paths must lie outside configured workspace roots"),
        "{err}"
    );

    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn secrets_store_cli_validation_and_multi_profile_shared_resolution() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;

    let root = private_temp_dir("dm-sv-");
    let base = root.path().to_path_buf();

    let key_without_store = std::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .args([
            "--mock-model",
            "--secrets-key-file",
            base.join("only.key").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!key_without_store.status.success());
    assert!(
        String::from_utf8_lossy(&key_without_store.stderr)
            .contains("--secrets-key-file requires --secrets-store"),
        "{}",
        String::from_utf8_lossy(&key_without_store.stderr)
    );

    let store_without_product = std::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .args([
            "--mock-model",
            "--secrets-store",
            base.join("no-product.enc").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!store_without_product.status.success());
    assert!(
        String::from_utf8_lossy(&store_without_product.stderr)
            .contains("--secrets-store requires --product-home"),
        "{}",
        String::from_utf8_lossy(&store_without_product.stderr)
    );

    let empty_store = std::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .args([
            "--product-home",
            base.join("p-empty").to_str().unwrap(),
            "--secrets-store",
            "",
        ])
        .output()
        .unwrap();
    assert!(!empty_store.status.success());
    assert!(
        String::from_utf8_lossy(&empty_store.stderr)
            .contains("--secrets-store requires a file path"),
        "{}",
        String::from_utf8_lossy(&empty_store.stderr)
    );

    let option_shaped_store = std::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .args([
            "--product-home",
            base.join("p-opt").to_str().unwrap(),
            "--secrets-store",
            "--no-ws",
        ])
        .output()
        .unwrap();
    assert!(!option_shaped_store.status.success());
    assert!(
        String::from_utf8_lossy(&option_shaped_store.stderr)
            .contains("--secrets-store requires a file path"),
        "{}",
        String::from_utf8_lossy(&option_shaped_store.stderr)
    );

    let option_shaped_key = std::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .args([
            "--product-home",
            base.join("p-opt-key").to_str().unwrap(),
            "--secrets-store",
            base.join("opt.enc").to_str().unwrap(),
            "--secrets-key-file",
            "--no-ws",
        ])
        .output()
        .unwrap();
    assert!(!option_shaped_key.status.success());
    assert!(
        String::from_utf8_lossy(&option_shaped_key.stderr)
            .contains("--secrets-key-file requires a file path"),
        "{}",
        String::from_utf8_lossy(&option_shaped_key.stderr)
    );

    let captured_auth: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(vec![]));
    let auth_sink = captured_auth.clone();
    let conflict_entered = Arc::new(tokio::sync::Notify::new());
    let conflict_release = Arc::new(tokio::sync::Notify::new());
    let entered_route = conflict_entered.clone();
    let release_route = conflict_release.clone();
    let router = axum::Router::new()
        .route(
            "/v1/chat/completions",
            axum::routing::post(move |headers: axum::http::HeaderMap| {
                let auth_sink = auth_sink.clone();
                async move {
                    if let Some(value) = headers
                        .get(axum::http::header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                    {
                        auth_sink.lock().unwrap().push(value.to_owned());
                    }
                    axum::response::Response::builder()
                        .header("content-type", "text/event-stream")
                        .body(axum::body::Body::from(
                            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"vault ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                        ))
                        .unwrap()
                }
            }),
        )
        .route(
            "/v1/models",
            axum::routing::get(|| async {
                axum::Json(json!({"data": [{"id": "test-model"}]}))
            }),
        )
        .route(
            "/conflict/v1/models",
            axum::routing::get(move || {
                let entered = entered_route.clone();
                let release = release_route.clone();
                async move {
                    entered.notify_one();
                    release.notified().await;
                    axum::Json(json!({"data": [{"id": "test-model"}]}))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let endpoint = format!("http://{addr}/v1");
    let conflict_endpoint = format!("http://{addr}/conflict/v1");
    let server_cancel = CancellationToken::new();
    let stop_server = server_cancel.clone();
    let mock_http = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(stop_server.cancelled_owned())
            .await
            .unwrap();
    });

    let vault_dir = base.join("shared-vault");
    let vault_path = vault_dir.join("secrets.enc");
    let key_path = vault_dir.join("master.key");
    let workspace = base.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();

    let spawn_profile = |name: &str| {
        let name = name.to_owned();
        let dir = base.join(&name);
        let product_home = dir.join("product");
        let state_home = dir.join("state");
        let socket = dir.join("server.sock");
        let vault = vault_path.clone();
        let key = key_path.clone();
        let cwd = workspace.clone();
        async move {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
                .args([
                    "--product-home",
                    product_home.to_str().unwrap(),
                    "--home",
                    state_home.to_str().unwrap(),
                    "--unix",
                    socket.to_str().unwrap(),
                    "--no-ws",
                    "--secrets-store",
                    vault.to_str().unwrap(),
                    "--secrets-key-file",
                    key.to_str().unwrap(),
                ])
                .env("HOME", &dir)
                .current_dir(&cwd)
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let mut output = BufReader::new(child.stdout.take().unwrap());
            let mut line = String::new();
            output.read_line(&mut line).await.unwrap();
            assert!(!line.is_empty(), "profile {name} startup failed");
            let mut client = Client {
                transport: Transport::Unix(BufReader::new(
                    UnixStream::connect(&socket).await.unwrap(),
                )),
                id: 0,
                notices: vec![],
                instance: Value::Null,
                features: Value::Null,
            };
            assert_ok(
                &client
                    .rpc(
                        "hello",
                        json!({"protocolVersion": 3, "clientKind": "other"}),
                    )
                    .await,
            );
            (child, client, state_home, socket)
        }
    };

    let (mut child_a, mut client_a, state_a, socket_a) = spawn_profile("profile-a").await;
    let (mut child_b, mut client_b, state_b, _socket_b) = spawn_profile("profile-b").await;
    let mut client_a2 = Client {
        transport: Transport::Unix(BufReader::new(
            UnixStream::connect(&socket_a).await.unwrap(),
        )),
        id: 0,
        notices: vec![],
        instance: Value::Null,
        features: Value::Null,
    };
    assert_ok(
        &client_a2
            .rpc(
                "hello",
                json!({"protocolVersion": 3, "clientKind": "other"}),
            )
            .await,
    );

    let provider_a = "00000000-0000-4000-8000-000000000101";
    let provider_b = "00000000-0000-4000-8000-000000000102";
    let explicit_ref = "shared-openai";
    let model_entry = json!({
        "modelId": "test-model",
        "displayName": "Test Model",
        "status": "active",
        "capabilities": {
            "modalities": ["text"],
            "toolCalling": true,
            "streaming": true,
            "structuredOutput": true,
            "vision": false,
            "audio": false,
            "reasoning": false,
            "contextWindow": 128000,
            "maxOutputTokens": 4096
        }
    });

    let created_a = client_a
        .rpc(
            "provider.create",
            json!({
                "providerId": provider_a,
                "displayName": "Auto Managed Upstream",
                "connection": {
                    "driverKind": "openai-compatible",
                    "auth": {"type": "bearer"},
                    "baseUrl": endpoint,
                    "credential": {"action": "set", "value": "sk-vault-initial-123"}
                },
                "models": [model_entry],
                "enabled": true
            }),
        )
        .await;
    assert_ok(&created_a);
    assert_eq!(
        created_a["result"]["connection"]["credentialConfigured"],
        true
    );
    let created_a_str = created_a.to_string();
    assert!(!created_a_str.contains("sk-vault-initial-123"));
    assert!(!created_a_str.contains("managed:"));

    let read_provider_body = |state_home: &std::path::Path, id: &str| -> String {
        let db = rusqlite::Connection::open(state_home.join("dimcode.sqlite")).unwrap();
        db.query_row(
            "SELECT record FROM providers WHERE provider_id = ?1",
            [id],
            |row| row.get::<_, String>(0),
        )
        .unwrap()
    };
    let extract_secret_ref = |body: &str| -> String {
        let parsed: Value = serde_json::from_str(body).unwrap();
        parsed["credential"]["secretRef"]
            .as_str()
            .unwrap_or_else(|| panic!("missing secretRef in {body}"))
            .to_owned()
    };
    let body_initial = read_provider_body(&state_a, provider_a);
    assert!(
        !body_initial.contains("sk-vault-initial-123"),
        "{body_initial}"
    );
    let managed_ref_1 = extract_secret_ref(&body_initial);
    assert!(managed_ref_1.starts_with("managed:"), "{managed_ref_1}");
    let vault_raw = std::fs::read_to_string(&vault_path).unwrap();
    assert!(!vault_raw.contains("sk-vault-initial-123"));
    assert_eq!(
        std::fs::metadata(&key_path).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let mgmt_a = client_a
        .rpc("provider.management", json!({"providerId": provider_a}))
        .await;
    assert_ok(&mgmt_a);
    let mgmt_a_str = mgmt_a.to_string();
    assert!(!mgmt_a_str.contains("sk-vault-initial-123"));
    assert!(!mgmt_a_str.contains(&managed_ref_1));

    let vault_entries = || {
        dim_app_server::provider::EncryptedSecretStore::open(
            vault_path.clone(),
            Some(key_path.clone()),
        )
        .unwrap()
        .list_sync()
        .unwrap()
    };
    let vault_resolve = |reference: &str| {
        dim_app_server::provider::EncryptedSecretStore::open(
            vault_path.clone(),
            Some(key_path.clone()),
        )
        .unwrap()
        .resolve_sync(reference)
        .unwrap()
    };

    let listed_a = client_a.rpc("secrets.list", json!({})).await;
    assert_ok(&listed_a);
    assert!(listed_a["result"]["secrets"].as_array().unwrap().is_empty());
    let initial_entries = vault_entries();
    assert_eq!(initial_entries.len(), 1);
    assert_eq!(initial_entries[0].reference, managed_ref_1);
    assert_eq!(
        initial_entries[0].kind,
        dim_app_server::provider::SecretKind::Token
    );
    let initial_updated_at_ms = initial_entries[0].updated_at_ms;

    let delete_managed_rpc = client_a
        .rpc("secrets.delete", json!({"reference": managed_ref_1}))
        .await;
    assert!(
        delete_managed_rpc.get("error").is_some(),
        "{delete_managed_rpc}"
    );
    let adopt_on_create = client_b
        .rpc(
            "provider.create",
            json!({
                "providerId": "00000000-0000-4000-8000-000000000199",
                "displayName": "Adopt Managed Ref",
                "connection": {
                    "driverKind": "openai-compatible",
                    "auth": {"type": "bearer"},
                    "baseUrl": endpoint,
                    "credential": {"action": "set_ref", "reference": managed_ref_1}
                },
                "models": [model_entry],
                "enabled": true
            }),
        )
        .await;
    assert_eq!(
        adopt_on_create["error"]["data"]["appError"],
        "provider_invalid_config"
    );
    let adopt_on_update = client_a
        .rpc(
            "provider.update",
            json!({
                "providerId": provider_a,
                "expectedVersion": 1,
                "patch": {
                    "credential": {"action": "set_ref", "reference": managed_ref_1}
                }
            }),
        )
        .await;
    assert_eq!(
        adopt_on_update["error"]["data"]["appError"],
        "provider_invalid_config"
    );
    let adopt_on_probe = client_b
        .rpc(
            "provider.probe",
            json!({
                "providerId": "00000000-0000-4000-8000-000000000199",
                "connection": {
                    "driverKind": "openai-compatible",
                    "auth": {"type": "bearer"},
                    "baseUrl": endpoint,
                    "credential": {"action": "set_ref", "reference": managed_ref_1}
                }
            }),
        )
        .await;
    assert_eq!(
        adopt_on_probe["error"]["data"]["appError"],
        "provider_invalid_config"
    );

    let conflict_future = client_a2.rpc(
        "provider.update",
        json!({
            "providerId": provider_a,
            "expectedVersion": 1,
            "patch": {
                "baseUrl": conflict_endpoint,
                "credential": {"action": "set", "value": "sk-late-conflict-should-rollback"}
            }
        }),
    );
    let rename_future = async {
        conflict_entered.notified().await;
        let renamed = client_a
            .rpc(
                "provider.update",
                json!({
                    "providerId": provider_a,
                    "expectedVersion": 1,
                    "patch": {"displayName": "Renamed During Discovery"}
                }),
            )
            .await;
        assert_ok(&renamed);
        conflict_release.notify_one();
    };
    let (conflict_update, ()) = tokio::join!(conflict_future, rename_future);
    assert_eq!(
        conflict_update["error"]["data"]["appError"],
        "provider_conflict"
    );
    assert!(
        conflict_update["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Provider version or admitted configuration changed"),
        "{conflict_update}"
    );
    let entries_after_conflict = vault_entries();
    assert_eq!(entries_after_conflict.len(), 1);
    assert_eq!(entries_after_conflict[0].reference, managed_ref_1);
    assert_eq!(
        entries_after_conflict[0].updated_at_ms,
        initial_updated_at_ms
    );
    match vault_resolve(&managed_ref_1) {
        dim_app_server::provider::ProviderSecret::Token(value) => {
            assert_eq!(value, "sk-vault-initial-123");
        }
        dim_app_server::provider::ProviderSecret::Aws(_) => panic!("expected token secret"),
    }

    let updated_a = client_a
        .rpc(
            "provider.update",
            json!({
                "providerId": provider_a,
                "expectedVersion": 2,
                "patch": {
                    "credential": {"action": "set", "value": "sk-vault-updated-234"}
                }
            }),
        )
        .await;
    assert_ok(&updated_a);
    let body_updated = read_provider_body(&state_a, provider_a);
    assert!(
        !body_updated.contains("sk-vault-updated-234"),
        "{body_updated}"
    );
    let managed_ref_2 = extract_secret_ref(&body_updated);
    assert!(managed_ref_2.starts_with("managed:"), "{managed_ref_2}");
    assert_ne!(managed_ref_2, managed_ref_1);
    let entries_after_rotate = vault_entries();
    assert_eq!(entries_after_rotate.len(), 1);
    assert_eq!(entries_after_rotate[0].reference, managed_ref_2);

    assert_ok(
        &client_a
            .rpc(
                "provider.update",
                json!({
                    "providerId": provider_a,
                    "expectedVersion": 3,
                    "patch": {
                        "enabled": false,
                        "credential": {"action": "clear"}
                    }
                }),
            )
            .await,
    );
    assert!(vault_entries().is_empty());

    assert_ok(
        &client_a
            .rpc(
                "provider.update",
                json!({
                    "providerId": provider_a,
                    "expectedVersion": 4,
                    "patch": {
                        "enabled": true,
                        "credential": {"action": "set", "value": "sk-vault-recreated-345"}
                    }
                }),
            )
            .await,
    );
    let managed_ref_3 = extract_secret_ref(&read_provider_body(&state_a, provider_a));
    assert!(managed_ref_3.starts_with("managed:"), "{managed_ref_3}");
    assert_ne!(managed_ref_3, managed_ref_2);

    let provider_race = "00000000-0000-4000-8000-000000000103";
    let (race_a, race_b) = tokio::join!(
        client_a.rpc(
            "provider.create",
            json!({
                "providerId": provider_race,
                "displayName": "Race A",
                "connection": {
                    "driverKind": "openai-compatible",
                    "auth": {"type": "bearer"},
                    "baseUrl": endpoint,
                    "credential": {"action": "set", "value": "sk-race-token-a"}
                },
                "models": [model_entry],
                "enabled": true
            }),
        ),
        client_a2.rpc(
            "provider.create",
            json!({
                "providerId": provider_race,
                "displayName": "Race B",
                "connection": {
                    "driverKind": "openai-compatible",
                    "auth": {"type": "bearer"},
                    "baseUrl": endpoint,
                    "credential": {"action": "set", "value": "sk-race-token-b"}
                },
                "models": [model_entry],
                "enabled": true
            }),
        ),
    );
    let expected_race_token = match (race_a.get("error").is_none(), race_b.get("error").is_none()) {
        (true, false) => {
            assert_eq!(race_b["error"]["data"]["appError"], "provider_conflict");
            "sk-race-token-a"
        }
        (false, true) => {
            assert_eq!(race_a["error"]["data"]["appError"], "provider_conflict");
            "sk-race-token-b"
        }
        other => {
            panic!("expected exactly one concurrent create winner: {other:?} {race_a} {race_b}")
        }
    };
    let race_ref = extract_secret_ref(&read_provider_body(&state_a, provider_race));
    assert!(race_ref.starts_with("managed:"), "{race_ref}");
    let entries_after_race = vault_entries();
    assert_eq!(entries_after_race.len(), 2);
    assert!(
        entries_after_race
            .iter()
            .any(|entry| entry.reference == managed_ref_3)
    );
    assert!(
        entries_after_race
            .iter()
            .any(|entry| entry.reference == race_ref)
    );
    match vault_resolve(&race_ref) {
        dim_app_server::provider::ProviderSecret::Token(value) => {
            assert_eq!(value, expected_race_token);
        }
        dim_app_server::provider::ProviderSecret::Aws(_) => panic!("expected token secret"),
    }
    assert_ok(
        &client_a
            .rpc(
                "provider.delete",
                json!({"providerId": provider_race, "expectedVersion": 1}),
            )
            .await,
    );
    assert_eq!(vault_entries().len(), 1);

    assert_ok(
        &client_a
            .rpc(
                "provider.update",
                json!({
                    "providerId": "deepseek",
                    "expectedVersion": 1,
                    "patch": {
                        "enabled": true,
                        "credential": {"action": "set", "value": "sk-deepseek-profile-a"}
                    }
                }),
            )
            .await,
    );
    assert_ok(
        &client_b
            .rpc(
                "provider.update",
                json!({
                    "providerId": "deepseek",
                    "expectedVersion": 1,
                    "patch": {
                        "enabled": true,
                        "credential": {"action": "set", "value": "sk-deepseek-profile-b"}
                    }
                }),
            )
            .await,
    );
    let deepseek_ref_a = extract_secret_ref(&read_provider_body(&state_a, "deepseek"));
    let deepseek_ref_b = extract_secret_ref(&read_provider_body(&state_b, "deepseek"));
    assert_ne!(deepseek_ref_a, deepseek_ref_b);

    assert_ok(
        &client_a
            .rpc(
                "provider.delete",
                json!({"providerId": provider_a, "expectedVersion": 5}),
            )
            .await,
    );
    let listed_after_delete = client_a.rpc("secrets.list", json!({})).await;
    assert_ok(&listed_after_delete);
    assert!(
        listed_after_delete["result"]["secrets"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let remaining_refs: Vec<String> = vault_entries()
        .into_iter()
        .map(|entry| entry.reference)
        .collect();
    assert!(!remaining_refs.contains(&managed_ref_3));
    assert!(remaining_refs.contains(&deepseek_ref_a));
    assert!(remaining_refs.contains(&deepseek_ref_b));

    assert_ok(
        &client_a
            .rpc(
                "secrets.put",
                json!({"reference": explicit_ref, "value": "sk-explicit-initial-234"}),
            )
            .await,
    );

    let created_b = client_b
        .rpc(
            "provider.create",
            json!({
                "providerId": provider_b,
                "displayName": "Explicit Ref Consumer",
                "connection": {
                    "driverKind": "openai-compatible",
                    "auth": {"type": "bearer"},
                    "baseUrl": endpoint,
                    "credential": {"action": "set_ref", "reference": explicit_ref}
                },
                "models": [model_entry],
                "enabled": true
            }),
        )
        .await;
    assert_ok(&created_b);
    assert_ok(
        &client_b
            .rpc(
                "provider.select",
                json!({"providerId": provider_b, "modelId": "test-model"}),
            )
            .await,
    );

    let session_b = client_b
        .rpc("session.create", json!({"cwd": workspace}))
        .await;
    assert_ok(&session_b);
    let session_id = session_b["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(
        &client_b
            .rpc(
                "session.submit",
                json!({"sessionId": session_id, "branchId": "main", "text": "turn 1"}),
            )
            .await,
    );
    assert_ok(
        &client_b
            .rpc(
                "session.idle",
                json!({"sessionId": session_id, "branchId": "main"}),
            )
            .await,
    );
    let before_rotation = captured_auth.lock().unwrap().clone();
    assert!(!before_rotation.is_empty());
    assert!(
        before_rotation
            .iter()
            .all(|header| header == "Bearer sk-explicit-initial-234"),
        "{before_rotation:?}"
    );
    let before_count = before_rotation.len();

    assert_ok(
        &client_a
            .rpc(
                "secrets.put",
                json!({"reference": explicit_ref, "value": "sk-explicit-rotated-789"}),
            )
            .await,
    );
    assert_ok(
        &client_b
            .rpc(
                "session.submit",
                json!({"sessionId": session_id, "branchId": "main", "text": "turn 2"}),
            )
            .await,
    );
    assert_ok(
        &client_b
            .rpc(
                "session.idle",
                json!({"sessionId": session_id, "branchId": "main"}),
            )
            .await,
    );
    let after_rotation = captured_auth.lock().unwrap()[before_count..].to_vec();
    assert!(!after_rotation.is_empty());
    assert!(
        after_rotation
            .iter()
            .all(|header| header == "Bearer sk-explicit-rotated-789"),
        "{after_rotation:?}"
    );

    assert_ok(
        &client_b
            .rpc(
                "provider.delete",
                json!({"providerId": provider_b, "expectedVersion": 1}),
            )
            .await,
    );
    let listed_still_has_explicit = client_b.rpc("secrets.list", json!({})).await;
    assert_ok(&listed_still_has_explicit);
    assert!(
        listed_still_has_explicit["result"]["secrets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["reference"] == explicit_ref)
    );

    let deleted = client_a
        .rpc("secrets.delete", json!({"reference": explicit_ref}))
        .await;
    assert_ok(&deleted);
    assert_eq!(deleted["result"]["deleted"], true);
    let listed_b = client_b.rpc("secrets.list", json!({})).await;
    assert_ok(&listed_b);
    assert!(
        !listed_b["result"]["secrets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["reference"] == explicit_ref)
    );

    drop(client_a);
    drop(client_a2);
    drop(client_b);
    let _ = child_a.kill().await;
    let _ = child_b.kill().await;
    let _ = child_a.wait().await;
    let _ = child_b.wait().await;
    server_cancel.cancel();
    mock_http.await.unwrap();
}
