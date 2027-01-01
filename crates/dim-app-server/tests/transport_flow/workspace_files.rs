use super::*;
use dim_agent_capabilities::{
    model_provider::ModelProviderPlugin, timeline_tree::BranchToolConfig,
    workspace_tools::WorkspaceToolsConfig,
};
use std::path::{Path, PathBuf};

fn home() -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let home = std::env::temp_dir().join(format!("dim-workspace-files-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
    home
}

fn configured_models() -> Arc<dim_agent_aimux::AimuxModels> {
    Arc::new(
        dim_agent_aimux::AimuxModels::from_config(
            serde_json::from_value(json!({
                "defaultModel": {"providerId": "local", "modelId": "mock"},
                "providers": [{"id": "local", "kind": "openai-compatible",
                    "baseUrl": "https://model.example/v1",
                    "models": [{"id": "mock", "contextWindow": 128000, "maxOutputTokens": 4096,
                        "config": {"maxTokens": 64}}]}],
            }))
            .unwrap(),
        )
        .unwrap(),
    )
}

fn config(home: &Path) -> (ServerConfig, tempfile::TempDir) {
    let models = configured_models();
    let model = models.default_model().clone();
    let socket_dir = private_temp_dir("dws-");
    let config = ServerConfig {
        model_catalog: Some(models),
        target_home: Some(home.to_owned()),
        unix_path: Some(socket_dir.path().join("server.sock")),
        session_defaults: dim_agent_runtime::SessionConfig {
            model: dim_agent_types::ModelSelection {
                provider_id: model.provider_id,
                model_id: model.model_id,
                capability_snapshot: None,
                config: None,
                metadata: None,
            },
            tools: Some(vec![]),
            ..Default::default()
        },
        ..Default::default()
    };
    (config, socket_dir)
}

async fn launch_server(home: &Path, web_assets: Option<PathBuf>) -> RunningServer {
    let (mut config, socket_dir) = config(home);
    config.web_assets = web_assets;
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_local_execution(
        &mut builder,
        ModelProviderPlugin::new,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: home.join("outputs"),
        },
        BranchToolConfig::default(),
    );
    dim_app_server::permissions::rules::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    let server = serve(builder, config).await.unwrap();
    hold_temp_dir(socket_dir);
    server
}

async fn launch(home: &Path) -> RunningServer {
    launch_server(home, None).await
}

fn tree() -> PathBuf {
    let root = std::env::temp_dir().join(format!("dim-workspace-tree-{}", uuid::Uuid::new_v4()));
    for (path, content) in [
        ("notes.txt", "top"),
        ("docs/notes.md", "nested"),
        ("src/notes/main.rs", "deeper"),
        ("src/notes_helper.rs", "sibling"),
        ("other.txt", "other"),
    ] {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    root
}

fn candidates(value: &Value) -> &Vec<Value> {
    value["result"]["candidates"]
        .as_array()
        .unwrap_or_else(|| panic!("{value}"))
}

async fn spawn_child_home(
    platform: &dim_agent_capabilities::host_platform::HostPlatform,
    task_id: &str,
    work_dir: &Path,
) -> Option<String> {
    let cancel = CancellationToken::new();
    let dir = work_dir.to_string_lossy().into_owned();
    platform
        .spawn(
            dim_agent_capabilities::host_platform::SpawnRequest {
                task_id: task_id.into(),
                command: "printf '%s' \"$HOME\"".into(),
                cwd: dir.clone(),
                workspace: dir.clone(),
                roots: vec![dir.clone()],
                grants: Vec::new(),
                output_dir: dir,
                timeout_ms: Some(10_000),
                confine: dim_agent_capabilities::host_platform::SpawnConfine::Settings,
                program: None,
                args: Vec::new(),
                stdin: dim_agent_capabilities::host_platform::SpawnStdin::Null,
                stdout: dim_agent_capabilities::host_platform::StdoutSink::Capture,
                stderr: dim_agent_capabilities::host_platform::StderrSink::Tail { bytes: 1024 },
                env: Default::default(),
                remove_env_prefixes: Vec::new(),
                temp_scope: None,
            },
            dim_agent_capabilities::host::cancelled_on(&cancel),
        )
        .await
        .unwrap();
    let reply = platform
        .wait(
            dim_agent_capabilities::host_platform::WaitRequest {
                task_id: task_id.into(),
                timeout_ms: None,
            },
            dim_agent_capabilities::host::cancelled_on(&cancel),
        )
        .await
        .unwrap();
    platform
        .settle(dim_agent_capabilities::host_platform::TaskRequest {
            task_id: task_id.into(),
        })
        .await
        .unwrap();
    assert_eq!(
        reply.status,
        dim_agent_capabilities::host_platform::WaitStatus::Exited,
        "child HOME probe must exit cleanly: {reply:?}"
    );
    assert_eq!(
        reply.exit_code,
        Some(0),
        "child HOME probe must exit with status 0: {reply:?}"
    );
    reply.text
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workspace_search_matches_the_session_search_and_shares_its_index() {
    let home = home();
    let server = launch(&home).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let root = tree();
    let created = client.rpc("session.create", json!({"cwd": root})).await;
    assert_ok(&created);
    let session = created["result"]["sessionId"].as_str().unwrap().to_owned();

    for prefix in ["missing", "notes.txt"] {
        let query = root.join(prefix).join("note");
        let completion = client
            .rpc(
                "workspace.files.complete",
                json!({"cwd": root, "query": query}),
            )
            .await;
        assert_ok(&completion);
        assert!(candidates(&completion).is_empty(), "{completion}");
    }

    std::os::unix::fs::symlink("loop", root.join("loop")).unwrap();
    let failed = client
        .rpc(
            "workspace.files.complete",
            json!({"cwd": root, "query": root.join("loop/note")}),
        )
        .await;
    assert!(failed.get("error").is_some(), "{failed}");

    let session_search = client
        .rpc(
            "session.files.search",
            json!({"sessionId": session, "query": "notes", "limit": 10}),
        )
        .await;
    assert_ok(&session_search);
    assert!(!candidates(&session_search).is_empty(), "{session_search}");

    std::fs::write(root.join("late-notes.txt"), "late").unwrap();
    let late = client
        .rpc(
            "workspace.files.search",
            json!({"cwd": root, "query": "late-notes"}),
        )
        .await;
    assert_ok(&late);
    assert!(
        candidates(&late).is_empty(),
        "the workspace search reuses the Session search's walk: {late}"
    );

    let workspace_search = client
        .rpc(
            "workspace.files.search",
            json!({"cwd": root, "query": "notes", "limit": 10}),
        )
        .await;
    assert_ok(&workspace_search);
    assert_eq!(
        candidates(&workspace_search),
        candidates(&session_search),
        "the same tree and query rank the same"
    );

    let zero = client
        .rpc(
            "session.files.search",
            json!({"sessionId": session, "query": "notes", "limit": 0}),
        )
        .await;
    assert_ok(&zero);
    assert_eq!(candidates(&zero).len(), 1, "{zero}");

    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_changes_lists_only_modified_and_added_paths_inside_its_workspace() {
    let home = home();
    let server = launch(&home).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let root = tree();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(&root)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
    };
    let cwd = root.join("src");
    let created = client.rpc("session.create", json!({"cwd": cwd})).await;
    assert_ok(&created);
    let session = &created["result"]["sessionId"];
    let method = "session.files.changes";
    let params = json!({"sessionId": session});
    let outside_git = client.rpc(method, params.clone()).await;
    assert_eq!(
        outside_git["result"],
        json!({"kind": "not_repository"}),
        "{outside_git}"
    );

    git(&["init"]);
    std::fs::write(root.join(".gitignore"), "ignored.txt\n").unwrap();
    std::fs::write(root.join(".gitattributes"), "*.rs filter=test\n").unwrap();
    std::fs::write(cwd.join("deleted.txt"), "to delete").unwrap();
    git(&["add", "."]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "core.hooksPath=/dev/null",
        "commit",
        "-m",
        "Initial",
    ]);
    let clean = client.rpc(method, params.clone()).await;
    assert_eq!(
        clean["result"],
        json!({"kind": "repository", "files": []}),
        "{clean}"
    );

    std::fs::write(cwd.join("notes/main.rs"), "unstaged").unwrap();
    std::fs::write(cwd.join("notes_helper.rs"), "staged").unwrap();
    std::fs::write(cwd.join("notes/new file.rs"), "staged new").unwrap();
    git(&["add", "src/notes_helper.rs", "src/notes/new file.rs"]);
    std::fs::write(cwd.join("scratch.rs"), "untracked").unwrap();
    std::fs::write(cwd.join("ignored.txt"), "ignored").unwrap();
    std::fs::write(root.join("notes.txt"), "outside workspace").unwrap();
    std::fs::remove_file(cwd.join("deleted.txt")).unwrap();
    git(&["config", "filter.test.clean", "touch git-filter-ran; cat"]);

    let changes = client.rpc(method, params).await;
    assert_ok(&changes);
    assert!(!root.join("git-filter-ran").exists());
    assert!(!cwd.join("git-filter-ran").exists());
    assert_eq!(changes["result"]["kind"], "repository");
    let mut files = changes["result"]["files"].as_array().unwrap().clone();
    files.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    assert_eq!(
        files,
        vec![
            json!({"path":"notes/main.rs", "status":"modified"}),
            json!({"path":"notes/new file.rs", "status":"added"}),
            json!({"path":"notes_helper.rs", "status":"modified"}),
            json!({"path":"scratch.rs", "status":"added"}),
        ]
    );
    let refused = client
        .rpc(method, json!({"sessionId": session, "cwd": root}))
        .await;
    assert_eq!(
        refused["error"]["data"]["appError"], "invalid_params",
        "{refused}"
    );

    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn search_limit_defaults_clamps_and_refuses_a_negative() {
    let home = home();
    let server = launch(&home).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let root = std::env::temp_dir().join(format!("dim-workspace-limit-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    for index in 0..60 {
        std::fs::write(root.join(format!("match-{index:02}.txt")), "x").unwrap();
    }

    let default = client
        .rpc(
            "workspace.files.search",
            json!({"cwd": root, "query": "match"}),
        )
        .await;
    assert_ok(&default);
    assert_eq!(candidates(&default).len(), 20, "{default}");

    let most = client
        .rpc(
            "workspace.files.search",
            json!({"cwd": root, "query": "match", "limit": 100}),
        )
        .await;
    assert_ok(&most);
    assert_eq!(candidates(&most).len(), 50, "{most}");

    let zero = client
        .rpc(
            "workspace.files.search",
            json!({"cwd": root, "query": "match", "limit": 0}),
        )
        .await;
    assert_ok(&zero);
    assert_eq!(candidates(&zero).len(), 1, "{zero}");

    let created = client.rpc("session.create", json!({"cwd": root})).await;
    assert_ok(&created);
    let session = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session_zero = client
        .rpc(
            "session.files.search",
            json!({"sessionId": session, "query": "match", "limit": 0}),
        )
        .await;
    assert_ok(&session_zero);
    assert_eq!(candidates(&session_zero).len(), 1, "{session_zero}");

    let negative = client
        .rpc(
            "workspace.files.search",
            json!({"cwd": root, "query": "match", "limit": -1}),
        )
        .await;
    assert_eq!(
        negative["error"]["data"]["appError"], "invalid_params",
        "{negative}"
    );

    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workspace_search_requires_an_absolute_existing_directory() {
    let home = home();
    let server = launch(&home).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let root = tree();
    let file = root.join("notes.txt");

    let before = client.rpc("settings.projects", json!({})).await;
    assert_ok(&before);
    assert_eq!(before["result"], json!({"projects": []}), "{before}");

    for cwd in [
        json!(root.join("missing")),
        json!(file),
        json!("relative/path"),
        json!(""),
    ] {
        let refused = client
            .rpc(
                "workspace.files.search",
                json!({"cwd": cwd, "query": "notes"}),
            )
            .await;
        assert_eq!(
            refused["error"]["data"]["appError"], "invalid_params",
            "{cwd}: {refused}"
        );
    }
    let after = client.rpc("settings.projects", json!({})).await;
    assert_eq!(after["result"], json!({"projects": []}), "{after}");

    let ok = client
        .rpc(
            "workspace.files.search",
            json!({"cwd": root, "query": "notes"}),
        )
        .await;
    assert_ok(&ok);
    let after = client.rpc("settings.projects", json!({})).await;
    assert_eq!(
        after["result"],
        json!({"projects": []}),
        "a sessionless search registers no project: {after}"
    );

    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn web_can_search_only_an_authorized_project_without_starting_a_session() {
    let home = home();
    let assets = super::web_entry::frontend_fixture();
    let root = tree().canonicalize().unwrap();
    let other = tree().canonicalize().unwrap();
    let previous = launch_server(&home, Some(assets.clone())).await;
    let mut previous_client = Client::new_version(&previous, false, 3).await;
    let created = previous_client
        .rpc("session.create", json!({"cwd": root}))
        .await;
    assert_ok(&created);
    let session_id = created["result"]["sessionId"].as_str().unwrap();
    previous.shutdown();
    previous.join().await.unwrap();

    let server = launch_server(&home, Some(assets.clone())).await;
    let mut local = Client::new_version(&server, false, 3).await;
    assert!(
        local
            .features
            .as_array()
            .unwrap()
            .contains(&json!("workspace.files.search")),
        "{}",
        local.features
    );

    assert!(
        !local
            .features
            .as_array()
            .unwrap()
            .contains(&json!("native.uploadSessionFile"))
    );
    let rejected = local.rpc("native.uploadSessionFile", json!({})).await;
    assert!(rejected.get("error").is_some(), "{rejected}");

    let opened = local.rpc("web.open", json!({"port":0})).await["result"].clone();
    let address = opened["address"].as_str().unwrap().to_owned();
    let bootstrap = opened["url"]
        .as_str()
        .unwrap()
        .split_once("#bootstrap=")
        .unwrap()
        .1
        .to_owned();
    let origin = format!("http://{address}");
    let (status, head, _) = super::web_entry::http(
        &address,
        super::web_entry::post(
            &address,
            "/api/auth/exchange",
            &origin,
            &json!({"token": bootstrap}).to_string(),
        ),
    )
    .await;
    assert_eq!(status, 204);
    let cookie = head
        .lines()
        .find_map(|line| line.strip_prefix("set-cookie: "))
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let mut web = super::web_entry::web_client(&address, &cookie).await;
    assert!(
        !web.features
            .as_array()
            .unwrap()
            .contains(&json!("workspace.files.search")),
        "{}",
        web.features
    );
    for method in [
        "workspace.files.complete",
        "workspace.files.worktrees",
        "native.uploadSessionFile",
    ] {
        assert!(!web.features.as_array().unwrap().contains(&json!(method)));
        let rejected = web.rpc(method, json!({})).await;
        assert!(rejected.get("error").is_some(), "{rejected}");
    }
    let refused = web
        .rpc("workspace.files.search", json!({"cwd": home, "query": "x"}))
        .await;
    assert_eq!(
        refused["error"]["data"]["appError"], "unknown_method",
        "{refused}"
    );

    std::fs::write(root.join(".env"), "private").unwrap();
    std::fs::write(other.join("outside-only.txt"), "outside").unwrap();
    std::os::unix::fs::symlink(&other, root.join("outside")).unwrap();
    std::os::unix::fs::symlink(other.join("outside-only.txt"), root.join("linked.txt")).unwrap();
    let search = "workspace.files.search_project";
    assert!(web.features.as_array().unwrap().contains(&json!(search)));
    let before = local.rpc("settings.projects", json!({})).await;
    assert_eq!(before["result"], json!({"projects": []}));
    let summaries = web.rpc("session.summaries", json!({})).await;
    assert_ok(&summaries);
    assert_eq!(summaries["result"][0]["sessionId"], session_id);
    let nested = web
        .rpc(search, json!({"cwd": root, "query": "main.rs"}))
        .await;
    assert_eq!(
        candidates(&nested),
        &vec![json!({
            "relativePath": "src/notes/main.rs", "absolutePath": root.join("src/notes/main.rs"), "dir": false
        })]
    );
    for query in ["outside", "linked.txt", ".env", "../", "outside/"] {
        let excluded = web.rpc(search, json!({"cwd": root, "query": query})).await;
        assert!(candidates(&excluded).is_empty(), "{excluded}");
    }
    let projects = local.rpc("settings.projects", json!({})).await["result"].clone();
    for cwd in [other.clone(), root.join("docs"), root.join("outside")] {
        let denied = web.rpc(search, json!({"cwd": cwd, "query": "notes"})).await;
        assert_eq!(
            denied["error"]["data"]["appError"], "project_not_authorized",
            "{denied}"
        );
    }
    assert_eq!(
        web.rpc("session.summaries", json!({})).await["result"],
        summaries["result"]
    );
    assert_eq!(
        local.rpc("settings.projects", json!({})).await["result"],
        projects
    );

    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&other);
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&assets);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn configured_platform_home_unifies_tilde_resolution_in_app_server() {
    let home = home();
    let custom_home = home.join("configured-home");
    std::fs::create_dir_all(&custom_home).unwrap();
    let custom_home = custom_home.canonicalize().unwrap();
    std::fs::write(custom_home.join("tilde-note.txt"), "hello custom home\n").unwrap();

    let (mut cfg, socket_dir) = config(&home);
    cfg.platform_home = Some(custom_home.clone());
    cfg.session_defaults.tools = Some(vec![
        "read".into(),
        "write".into(),
        "edit".into(),
        "grep".into(),
    ]);
    cfg.session_defaults.permission_policy = dim_agent_types::PermissionPolicy {
        preset: dim_agent_types::PermissionPreset::WorkspaceWrite,
        ..Default::default()
    };

    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_local_execution(
        &mut builder,
        ModelProviderPlugin::new,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: home.join("outputs"),
        },
        BranchToolConfig::default(),
    );
    dim_app_server::permissions::rules::install(&mut builder);
    dim_app_server::permissions::session_grants::install(&mut builder);
    dim_agent_capabilities::permission::file_access::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    let server = serve(builder, cfg).await.unwrap();
    hold_temp_dir(socket_dir);

    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("session.create", json!({"cwd": custom_home}))
        .await;
    assert_ok(&created);
    let session = created["result"]["sessionId"].as_str().unwrap().to_owned();

    async fn submit_and_wait(client: &mut Client, session: &str, text: String) {
        let sent = client
            .rpc(
                "session.submit",
                json!({"sessionId": session, "branchId": "main", "text": text}),
            )
            .await;
        assert_ok(&sent);
        let idle = client
            .rpc(
                "session.idle",
                json!({"sessionId": session, "branchId": "main"}),
            )
            .await;
        assert_ok(&idle);
    }

    submit_and_wait(
        &mut client,
        &session,
        format!("tool:read {}", json!({"path": "~/tilde-note.txt"})),
    )
    .await;
    submit_and_wait(
        &mut client,
        &session,
        format!(
            "tool:edit {}",
            json!({
                "path": "~/tilde-note.txt",
                "edits": [{"oldText": "hello", "newText": "updated"}]
            })
        ),
    )
    .await;
    submit_and_wait(
        &mut client,
        &session,
        format!(
            "tool:write {}",
            json!({"path": "~/created.txt", "content": "created via tilde\n"})
        ),
    )
    .await;
    submit_and_wait(
        &mut client,
        &session,
        format!(
            "tool:grep {}",
            json!({"pattern": "updated custom home", "path": "~/tilde-note.txt"})
        ),
    )
    .await;

    assert_eq!(
        std::fs::read_to_string(custom_home.join("tilde-note.txt")).unwrap(),
        "updated custom home\n",
        "~ read/edit/approval must resolve to configured platform_home"
    );
    assert_eq!(
        std::fs::read_to_string(custom_home.join("created.txt")).unwrap(),
        "created via tilde\n",
        "~ write must resolve to configured platform_home without prompting"
    );

    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn boundary_home_distinct_from_platform_home_unifies_admission_read_search_and_edit() {
    let home = home();
    let app_home = home.join("app-home");
    let boundary_home = home.join("boundary-home");
    std::fs::create_dir_all(&app_home).unwrap();
    std::fs::create_dir_all(&boundary_home).unwrap();
    let app_home = app_home.canonicalize().unwrap();
    let boundary_home = boundary_home.canonicalize().unwrap();
    std::fs::write(app_home.join("tilde-note.txt"), "WRONG_APP_HOME\n").unwrap();
    std::fs::write(
        boundary_home.join("tilde-note.txt"),
        "RIGHT_BOUNDARY_HOME\n",
    )
    .unwrap();

    let boundary = dim_agent_capabilities::host_platform::FileToolBoundary {
        workspace: boundary_home.clone(),
        home: boundary_home.clone(),
        write_roots: Vec::new(),
        read_only_roots: Vec::new(),
    };

    let (mut cfg, socket_dir) = config(&home);
    cfg.platform_home = Some(app_home.clone());
    cfg.workspace_boundary = Some(boundary.clone());
    cfg.session_defaults.tools = Some(vec![
        "read".into(),
        "write".into(),
        "edit".into(),
        "glob".into(),
        "grep".into(),
    ]);
    cfg.session_defaults.permission_policy = dim_agent_types::PermissionPolicy {
        preset: dim_agent_types::PermissionPreset::WorkspaceWrite,
        ..Default::default()
    };

    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_local_execution(
        &mut builder,
        ModelProviderPlugin::new,
        WorkspaceToolsConfig {
            boundary: Some(boundary),
            output_root: home.join("outputs"),
        },
        BranchToolConfig::default(),
    );
    dim_app_server::permissions::rules::install(&mut builder);
    dim_app_server::permissions::session_grants::install(&mut builder);
    dim_agent_capabilities::permission::file_access::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    let server = serve(builder, cfg).await.unwrap();
    hold_temp_dir(socket_dir);

    let mut client = Client::new_version(&server, false, 3).await;
    let backend = client.rpc("host.execution.backend", json!({})).await;
    assert_eq!(backend["result"]["strictWorkspace"], true, "{backend}");
    let created = client
        .rpc("session.create", json!({"cwd": boundary_home}))
        .await;
    assert_ok(&created);
    let session = created["result"]["sessionId"].as_str().unwrap().to_owned();

    let outside = home.join("outside");
    std::fs::create_dir(&outside).unwrap();
    let rejected = client
        .rpc(
            "session.additional_directories.set",
            json!({"sessionId":session,"directories":[outside]}),
        )
        .await;
    assert_eq!(rejected["error"]["code"], -32602, "{rejected}");
    assert!(
        rejected["error"]["message"]
            .as_str()
            .unwrap()
            .contains("outside the configured workspace roots"),
        "{rejected}"
    );

    async fn submit_and_wait(client: &mut Client, session: &str, text: String) {
        let sent = client
            .rpc(
                "session.submit",
                json!({"sessionId": session, "branchId": "main", "text": text}),
            )
            .await;
        assert_ok(&sent);
        let idle = client
            .rpc(
                "session.idle",
                json!({"sessionId": session, "branchId": "main"}),
            )
            .await;
        assert_ok(&idle);
    }

    submit_and_wait(
        &mut client,
        &session,
        format!("tool:read {}", json!({"path": "~/tilde-note.txt"})),
    )
    .await;
    submit_and_wait(
        &mut client,
        &session,
        format!(
            "tool:edit {}",
            json!({
                "path": "~/tilde-note.txt",
                "edits": [{"oldText": "RIGHT_BOUNDARY_HOME", "newText": "EDITED_BOUNDARY_HOME"}]
            })
        ),
    )
    .await;
    submit_and_wait(
        &mut client,
        &session,
        format!(
            "tool:write {}",
            json!({"path": "~/created.txt", "content": "created in boundary\n"})
        ),
    )
    .await;
    submit_and_wait(
        &mut client,
        &session,
        format!(
            "tool:grep {}",
            json!({"pattern": "EDITED_BOUNDARY_HOME", "path": "~/tilde-note.txt"})
        ),
    )
    .await;
    submit_and_wait(
        &mut client,
        &session,
        format!("tool:glob {}", json!({"pattern": "*.txt", "path": "~"})),
    )
    .await;

    assert_eq!(
        std::fs::read_to_string(boundary_home.join("tilde-note.txt")).unwrap(),
        "EDITED_BOUNDARY_HOME\n",
        "admission, read, revision binding, and edit must agree on boundary.home"
    );
    assert_eq!(
        std::fs::read_to_string(boundary_home.join("created.txt")).unwrap(),
        "created in boundary\n"
    );
    assert_eq!(
        std::fs::read_to_string(app_home.join("tilde-note.txt")).unwrap(),
        "WRONG_APP_HOME\n",
        "app_home must stay untouched when boundary.home differs"
    );
    assert!(!app_home.join("created.txt").exists());

    let boundary_complete = client
        .rpc(
            "workspace.files.complete",
            json!({"cwd": boundary_home, "query": "~/"}),
        )
        .await;
    assert_ok(&boundary_complete);
    let boundary_complete_text = boundary_complete.to_string();
    assert!(
        boundary_complete_text.contains(
            boundary_home
                .canonicalize()
                .unwrap()
                .join("created.txt")
                .to_string_lossy()
                .as_ref()
        ) && !boundary_complete_text
            .contains(app_home.canonicalize().unwrap().to_string_lossy().as_ref()),
        "workspace.files.complete ~/ must follow FileStorage boundary.home precedence: {boundary_complete}"
    );

    let boundary_platform = server
        .service::<dim_agent_capabilities::host_platform::HostPlatform>()
        .unwrap();
    let boundary_info = boundary_platform.info().await.unwrap();
    assert_eq!(
        PathBuf::from(&boundary_info.home),
        app_home,
        "HostPlatform info.home must preserve platform_home when boundary.home differs"
    );
    let boundary_child_home =
        spawn_child_home(&boundary_platform, "boundary-home-env", &boundary_home).await;
    assert_eq!(
        boundary_child_home.as_deref(),
        Some(boundary_home.to_string_lossy().as_ref()),
        "child process $HOME must follow workspace_boundary.home over platform_home, got: {boundary_child_home:?}"
    );

    server.shutdown();
    server.join().await.unwrap();

    let (mut default_cfg, default_socket) = config(&home);
    default_cfg.platform_home = None;
    default_cfg.workspace_boundary = None;
    let mut default_builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_local_execution(
        &mut default_builder,
        ModelProviderPlugin::new,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: home.join("outputs-default"),
        },
        BranchToolConfig::default(),
    );
    defaults::mock_model_hosts(&mut default_builder);
    let default_server = serve(default_builder, default_cfg).await.unwrap();
    hold_temp_dir(default_socket);
    let storage = default_server
        .service::<dim_agent_capabilities::file_storage::FileStorage>()
        .unwrap();
    let platform = default_server
        .service::<dim_agent_capabilities::host_platform::HostPlatform>()
        .unwrap();
    let platform_home = platform.info().await.unwrap().home;
    let resolved = storage
        .resolve(
            dim_agent_capabilities::file_storage::WorkspaceResolveRequest {
                path: "~/probe-default-home".into(),
                cwd: boundary_home.to_string_lossy().into_owned(),
                workspace: boundary_home.to_string_lossy().into_owned(),
                roots: Vec::new(),
                recognize: false,
                boundary: None,
            },
        )
        .await
        .unwrap();
    let expected_default = std::fs::canonicalize(&platform_home)
        .unwrap()
        .join("probe-default-home");
    assert_eq!(
        PathBuf::from(&resolved.path),
        expected_default,
        "without explicit overrides, FileStorage and HostPlatform must agree on home"
    );
    default_server.shutdown();
    default_server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_platform_home_isolates_skills_mcp_discovery_and_preserves_host_protection() {
    use dim_agent_capabilities::host_platform::FileToolBoundary;
    use std::process::Stdio;

    let temp = private_temp_dir("dim-platform-home-");
    let host_home = temp.path().join("host-home");
    let isolated_home = temp.path().join("isolated-home");
    let product_home = temp.path().join("product-home");
    let state_home = product_home.join("rust");
    std::fs::create_dir_all(host_home.join(".agents/skills/host-only")).unwrap();
    std::fs::create_dir_all(host_home.join(".claude")).unwrap();
    std::fs::create_dir_all(host_home.join(".codex")).unwrap();
    std::fs::create_dir_all(isolated_home.join(".agents/skills/isolated-only")).unwrap();
    std::fs::create_dir_all(&state_home).unwrap();
    std::fs::write(
        host_home.join(".agents/skills/host-only/SKILL.md"),
        "---\nname: host-only\ndescription: host skill\n---\nHost body\n",
    )
    .unwrap();
    std::fs::write(
        isolated_home.join(".agents/skills/isolated-only/SKILL.md"),
        "---\nname: isolated-only\ndescription: isolated skill\n---\nIsolated body\n",
    )
    .unwrap();
    std::fs::write(
        host_home.join(".claude/.claude.json"),
        json!({"mcpServers": {"host-mcp": {"command": "echo"}}}).to_string(),
    )
    .unwrap();
    std::fs::write(
        isolated_home.join(".claude.json"),
        json!({"mcpServers": {"iso-mcp": {"command": "echo"}}}).to_string(),
    )
    .unwrap();
    std::fs::write(host_home.join("host-only-marker.txt"), "host").unwrap();
    std::fs::write(isolated_home.join("isolated-only-marker.txt"), "isolated").unwrap();

    let empty_output = std::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .args([
            "--no-ws",
            "--product-home",
            product_home.to_str().unwrap(),
            "--platform-home",
            "",
        ])
        .output()
        .unwrap();
    assert!(!empty_output.status.success());
    let empty_stderr = String::from_utf8_lossy(&empty_output.stderr);
    assert!(
        empty_stderr.contains("--platform-home requires a directory"),
        "expected empty --platform-home error, got: {empty_stderr}"
    );

    let flag_probe_cwd = temp.path().join("flag-probe");
    std::fs::create_dir_all(&flag_probe_cwd).unwrap();
    let option_as_value = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
            .args([
                "--mock-model",
                "--ws",
                "127.0.0.1:0",
                "--platform-home",
                "--no-ws",
            ])
            .current_dir(&flag_probe_cwd)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("--platform-home --no-ws must exit instead of starting the server")
    .unwrap();
    assert!(!option_as_value.status.success());
    let option_stderr = String::from_utf8_lossy(&option_as_value.stderr);
    assert!(
        option_stderr.contains("--platform-home requires a directory"),
        "expected option-shaped --platform-home error, got: {option_stderr}"
    );
    assert!(
        !flag_probe_cwd.join("--no-ws").exists(),
        "--platform-home must not create a directory from a following flag"
    );

    let not_a_dir = temp.path().join("not-a-dir");
    std::fs::write(&not_a_dir, "file").unwrap();
    let file_output = std::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .args([
            "--mock-model",
            "--no-ws",
            "--unix",
            temp.path().join("file-probe.sock").to_str().unwrap(),
            "--platform-home",
            not_a_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!file_output.status.success());
    let file_stderr = String::from_utf8_lossy(&file_output.stderr);
    assert!(
        file_stderr.contains("--platform-home") && file_stderr.contains("is not a directory"),
        "expected flag-named non-directory error, got: {file_stderr}"
    );

    let fresh_home = temp.path().join("fresh/nested-platform-home");
    let fresh_socket = temp.path().join("fresh-ipc/server.sock");
    let mut fresh_child = tokio::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .args([
            "--unix",
            fresh_socket.to_str().unwrap(),
            "--no-ws",
            "--mock-model",
            "--home",
            temp.path().join("fresh-state").to_str().unwrap(),
            "--platform-home",
            fresh_home.to_str().unwrap(),
        ])
        .current_dir(temp.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut fresh_stdout = BufReader::new(fresh_child.stdout.take().unwrap());
    let mut fresh_ready = String::new();
    fresh_stdout.read_line(&mut fresh_ready).await.unwrap();
    assert!(!fresh_ready.is_empty(), "fresh platform home server failed");
    {
        use std::os::unix::fs::PermissionsExt;
        assert!(fresh_home.is_dir());
        assert_eq!(
            std::fs::metadata(&fresh_home).unwrap().permissions().mode() & 0o777,
            0o700,
            "newly created --platform-home must have 0700 permissions"
        );
    }
    let _ = fresh_child.kill().await;
    let _ = fresh_child.wait().await;

    let socket = temp.path().join("ipc/server.sock");
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .args([
            "--unix",
            socket.to_str().unwrap(),
            "--no-ws",
            "--product-home",
            product_home.to_str().unwrap(),
            "--home",
            state_home.to_str().unwrap(),
            "--platform-home",
            isolated_home.to_str().unwrap(),
        ])
        .env("HOME", &host_home)
        .env("CLAUDE_CONFIG_DIR", host_home.join(".claude"))
        .env("CODEX_HOME", host_home.join(".codex"))
        .current_dir(temp.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut ready = String::new();
    stdout.read_line(&mut ready).await.unwrap();
    assert!(!ready.is_empty(), "server failed to report readiness");

    let mut client = Client {
        transport: Transport::Unix(BufReader::new(UnixStream::connect(&socket).await.unwrap())),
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

    let skills = client.rpc("skills.catalog", json!({})).await;
    assert_ok(&skills);
    let skill_names: Vec<&str> = skills["result"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry["name"].as_str())
        .collect();
    assert!(
        skill_names.contains(&"isolated-only"),
        "isolated skill must be discovered: {skill_names:?}"
    );
    assert!(
        !skill_names.contains(&"host-only"),
        "host HOME skills must not leak when --platform-home is set: {skill_names:?}"
    );

    let sources = client.rpc("mcp.import.sources", json!({})).await;
    assert_ok(&sources);
    let claude_user = sources["result"]["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == "claude-code:user")
        .expect("claude-code:user discovery source");
    let canonical_isolated = isolated_home.canonicalize().unwrap();
    assert_eq!(
        claude_user["path"].as_str(),
        Some("~/.claude.json"),
        "mcp.import.sources must use platform_home without leaking CLAUDE_CONFIG_DIR"
    );
    assert_eq!(claude_user["state"].as_str(), Some("ready"));

    let preview = client
        .rpc(
            "mcp.import.preview",
            json!({"source": "user", "from": "claude-code:user"}),
        )
        .await;
    assert_ok(&preview);
    let preview_text = preview.to_string();
    assert!(
        preview_text.contains("iso-mcp") && !preview_text.contains("host-mcp"),
        "mcp.import.preview must read isolated platform home only: {preview_text}"
    );

    let tilde_complete = client
        .rpc(
            "workspace.files.complete",
            json!({"cwd": temp.path(), "query": "~/"}),
        )
        .await;
    assert_ok(&tilde_complete);
    let tilde_text = tilde_complete.to_string();
    assert!(
        tilde_text.contains("isolated-only-marker.txt")
            && !tilde_text.contains("host-only-marker.txt"),
        "workspace.files.complete ~/ must resolve platform_home, not host HOME: {tilde_complete}"
    );

    std::fs::create_dir_all(host_home.join("notes")).unwrap();
    std::fs::write(host_home.join("notes/report.txt"), "report").unwrap();
    let recursive_process_home = client
        .rpc(
            "workspace.files.complete",
            json!({"cwd": host_home, "query": "report.txt"}),
        )
        .await;
    assert_ok(&recursive_process_home);
    assert!(
        recursive_process_home
            .to_string()
            .contains("notes/report.txt"),
        "without --root, completion from process HOME when --platform-home differs must keep recursive search: {recursive_process_home}"
    );

    let grant_workspace = temp.path().join("grant-workspace");
    std::fs::create_dir_all(&grant_workspace).unwrap();
    let canonical_grant_ws = grant_workspace.canonicalize().unwrap();
    let expected_grant_target = canonical_isolated
        .join("isolated-only-marker.txt")
        .to_string_lossy()
        .into_owned();
    assert_ok(
        &client
            .rpc(
                "workspace.grants.add",
                json!({
                    "workspaceRoot": canonical_grant_ws,
                    "path": "~/isolated-only-marker.txt",
                    "kind": "file",
                    "mode": "read"
                }),
            )
            .await,
    );
    let listed_grants = client
        .rpc(
            "workspace.grants.list",
            json!({"workspaceRoot": canonical_grant_ws}),
        )
        .await;
    assert_ok(&listed_grants);
    let grants_text = listed_grants.to_string();
    assert!(
        grants_text.contains(&expected_grant_target)
            && !grants_text.contains(host_home.to_string_lossy().as_ref()),
        "workspace.grants.add ~/ must resolve against effective platform_home: {listed_grants}"
    );

    let _ = client.rpc("daemon.shutdown", json!({"force": false})).await;
    let _ = tokio::time::timeout(Duration::from_secs(10), child.wait()).await;

    let inproc_home = temp.path().join("inproc-state");
    let launch_inproc_server =
        |home_dir: PathBuf,
         platform_home_opt: Option<PathBuf>,
         boundary_opt: Option<FileToolBoundary>| async move {
            let (mut cfg, socket_dir) = config(&home_dir);
            cfg.platform_home = platform_home_opt;
            cfg.workspace_boundary = boundary_opt.clone();
            let mut builder = AgentBuilder::new(AgentConfig::default());
            defaults::install_local_execution(
                &mut builder,
                ModelProviderPlugin::new,
                WorkspaceToolsConfig {
                    boundary: boundary_opt,
                    output_root: home_dir.join("outputs"),
                },
                BranchToolConfig::default(),
            );
            dim_app_server::permissions::rules::install(&mut builder);
            dim_app_server::permissions::session_grants::install(&mut builder);
            dim_agent_capabilities::permission::file_access::install(&mut builder);
            defaults::mock_model_hosts(&mut builder);
            let server = serve(builder, cfg).await.unwrap();
            hold_temp_dir(socket_dir);
            server
        };

    let pre_override_server = launch_inproc_server(inproc_home.clone(), None, None).await;
    let mut pre_client = Client::new_version(&pre_override_server, false, 3).await;
    let pre_session = pre_client
        .rpc("session.create", json!({"cwd": canonical_grant_ws}))
        .await;
    assert_ok(&pre_session);
    let session_id = pre_session["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    for legacy_name in ["~/legacy-upgrade-note.txt", "~/ambiguous-note.txt"] {
        assert_ok(
            &pre_client
                .rpc(
                    "workspace.grants.add",
                    json!({
                        "workspaceRoot": canonical_grant_ws,
                        "path": legacy_name,
                        "kind": "file",
                        "mode": "read"
                    }),
                )
                .await,
        );
        assert_ok(
            &pre_client
                .rpc(
                    "session.grants.add",
                    json!({
                        "sessionId": session_id,
                        "path": legacy_name,
                        "kind": "file",
                        "mode": "read"
                    }),
                )
                .await,
        );
    }
    drop(pre_client);
    pre_override_server.shutdown();
    pre_override_server.join().await.unwrap();

    let server = launch_inproc_server(inproc_home.clone(), Some(isolated_home.clone()), None).await;
    let session_grant_paths = |db_home: &std::path::Path, sid: &str| -> Vec<String> {
        let db = rusqlite::Connection::open(db_home.join("dimcode.sqlite")).unwrap();
        let mut stmt = db
            .prepare("SELECT path FROM session_grants WHERE session_id = ?1 ORDER BY path")
            .unwrap();
        stmt.query_map([sid], |row| row.get::<_, String>(0))
            .unwrap()
            .map(|row| row.unwrap())
            .collect()
    };
    let process_home = std::env::var_os("HOME").map(PathBuf::from).unwrap();
    let canonical_process_home =
        std::fs::canonicalize(&process_home).unwrap_or_else(|_| process_home.clone());
    let legacy_upgrade_path = canonical_process_home
        .join("legacy-upgrade-note.txt")
        .to_string_lossy()
        .into_owned();
    let legacy_ambiguous_path = canonical_process_home
        .join("ambiguous-note.txt")
        .to_string_lossy()
        .into_owned();
    let isolated_ambiguous_path = canonical_isolated
        .join("ambiguous-note.txt")
        .to_string_lossy()
        .into_owned();

    let mut local_client = Client::new_version(&server, false, 3).await;
    assert_ok(
        &local_client
            .rpc(
                "workspace.grants.remove",
                json!({
                    "workspaceRoot": canonical_grant_ws,
                    "path": "~/legacy-upgrade-note.txt"
                }),
            )
            .await,
    );
    assert_ok(
        &local_client
            .rpc(
                "session.grants.remove",
                json!({
                    "sessionId": session_id,
                    "path": "~/legacy-upgrade-note.txt"
                }),
            )
            .await,
    );
    let ws_after_legacy = local_client
        .rpc(
            "workspace.grants.list",
            json!({"workspaceRoot": canonical_grant_ws}),
        )
        .await;
    assert_ok(&ws_after_legacy);
    assert!(
        !ws_after_legacy.to_string().contains(&legacy_upgrade_path),
        "workspace.grants.remove ~/ must revoke legacy process-home grant when unambiguous: {ws_after_legacy}"
    );
    assert!(
        !session_grant_paths(&inproc_home, &session_id).contains(&legacy_upgrade_path),
        "session.grants.remove ~/ must revoke legacy process-home grant when unambiguous"
    );

    assert_ok(
        &local_client
            .rpc(
                "workspace.grants.add",
                json!({
                    "workspaceRoot": canonical_grant_ws,
                    "path": "~/ambiguous-note.txt",
                    "kind": "file",
                    "mode": "read"
                }),
            )
            .await,
    );
    assert_ok(
        &local_client
            .rpc(
                "session.grants.add",
                json!({
                    "sessionId": session_id,
                    "path": "~/ambiguous-note.txt",
                    "kind": "file",
                    "mode": "read"
                }),
            )
            .await,
    );
    let ambiguous_ws = local_client
        .rpc(
            "workspace.grants.remove",
            json!({
                "workspaceRoot": canonical_grant_ws,
                "path": "~/ambiguous-note.txt"
            }),
        )
        .await;
    assert_eq!(
        ambiguous_ws["error"]["data"]["appError"].as_str(),
        Some("invalid_params"),
        "ambiguous workspace tilde removal must require an exact path: {ambiguous_ws}"
    );
    let ambiguous_session = local_client
        .rpc(
            "session.grants.remove",
            json!({
                "sessionId": session_id,
                "path": "~/ambiguous-note.txt"
            }),
        )
        .await;
    assert_eq!(
        ambiguous_session["error"]["data"]["appError"].as_str(),
        Some("invalid_params"),
        "ambiguous session tilde removal must require an exact path: {ambiguous_session}"
    );
    assert_ok(
        &local_client
            .rpc(
                "workspace.grants.remove",
                json!({
                    "workspaceRoot": canonical_grant_ws,
                    "path": legacy_ambiguous_path
                }),
            )
            .await,
    );
    assert_ok(
        &local_client
            .rpc(
                "session.grants.remove",
                json!({
                    "sessionId": session_id,
                    "path": legacy_ambiguous_path
                }),
            )
            .await,
    );
    assert_ok(
        &local_client
            .rpc(
                "workspace.grants.remove",
                json!({
                    "workspaceRoot": canonical_grant_ws,
                    "path": "~/ambiguous-note.txt"
                }),
            )
            .await,
    );
    assert_ok(
        &local_client
            .rpc(
                "session.grants.remove",
                json!({
                    "sessionId": session_id,
                    "path": "~/ambiguous-note.txt"
                }),
            )
            .await,
    );
    let ws_cleared = local_client
        .rpc(
            "workspace.grants.list",
            json!({"workspaceRoot": canonical_grant_ws}),
        )
        .await;
    assert_ok(&ws_cleared);
    assert!(
        ws_cleared["result"]["grants"]
            .as_array()
            .unwrap()
            .is_empty(),
        "both ambiguous workspace grants must be removable: {ws_cleared}"
    );
    assert!(
        !session_grant_paths(&inproc_home, &session_id).contains(&isolated_ambiguous_path)
            && !session_grant_paths(&inproc_home, &session_id).contains(&legacy_ambiguous_path),
        "both ambiguous session grants must be removable"
    );

    assert_ok(
        &local_client
            .rpc(
                "session.grants.add",
                json!({
                    "sessionId": session_id,
                    "path": "~/isolated-only-marker.txt",
                    "kind": "file",
                    "mode": "read"
                }),
            )
            .await,
    );
    assert_eq!(
        session_grant_paths(&inproc_home, &session_id),
        vec![expected_grant_target],
        "session.grants.add ~/ must resolve against effective platform_home"
    );
    drop(local_client);
    let platform = server
        .service::<dim_agent_capabilities::host_platform::HostPlatform>()
        .unwrap();
    let info = platform.info().await.unwrap();
    assert_eq!(
        PathBuf::from(&info.home),
        canonical_isolated,
        "HostPlatform info.home must match canonicalized platform_home"
    );
    let expected_host_dimcode = process_home.join(".dimcode");
    let canonical_host_dimcode = std::fs::canonicalize(&expected_host_dimcode)
        .unwrap_or_else(|_| expected_host_dimcode.clone());
    assert!(
        info.protected_product_homes.iter().any(|entry| {
            let path = PathBuf::from(entry);
            path == expected_host_dimcode || path == canonical_host_dimcode
        }),
        "overriding platform_home must still keep host HOME/.dimcode protected: {:?}",
        info.protected_product_homes
    );

    let work = temp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let work = work.canonicalize().unwrap();
    let child_home = spawn_child_home(&platform, "platform-home-env", &work).await;
    assert_eq!(
        child_home.as_deref(),
        Some(canonical_isolated.to_string_lossy().as_ref()),
        "child process $HOME must resolve to platform_home, got: {child_home:?}"
    );
    server.shutdown();
    server.join().await.unwrap();

    let boundary_upgrade_home = temp.path().join("boundary-upgrade-state");
    let boundary_home_dir = temp.path().join("boundary-home");
    std::fs::create_dir_all(&boundary_home_dir).unwrap();
    let boundary = FileToolBoundary {
        workspace: canonical_grant_ws.clone(),
        home: boundary_home_dir.canonicalize().unwrap(),
        write_roots: Vec::new(),
        read_only_roots: Vec::new(),
    };
    let boundary_server =
        launch_inproc_server(boundary_upgrade_home.clone(), None, Some(boundary)).await;
    let mut boundary_client = Client::new_version(&boundary_server, false, 3).await;
    let boundary_session = boundary_client
        .rpc("session.create", json!({"cwd": canonical_grant_ws}))
        .await;
    assert_ok(&boundary_session);
    let boundary_sid = boundary_session["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let legacy_boundary_note = canonical_process_home
        .join("boundary-upgrade-note.txt")
        .to_string_lossy()
        .into_owned();
    assert_ok(
        &boundary_client
            .rpc(
                "workspace.grants.add",
                json!({
                    "workspaceRoot": canonical_grant_ws,
                    "path": legacy_boundary_note,
                    "kind": "file",
                    "mode": "read"
                }),
            )
            .await,
    );
    assert_ok(
        &boundary_client
            .rpc(
                "session.grants.add",
                json!({
                    "sessionId": boundary_sid,
                    "path": legacy_boundary_note,
                    "kind": "file",
                    "mode": "read"
                }),
            )
            .await,
    );
    assert_ok(
        &boundary_client
            .rpc(
                "workspace.grants.remove",
                json!({
                    "workspaceRoot": canonical_grant_ws,
                    "path": "~/boundary-upgrade-note.txt"
                }),
            )
            .await,
    );
    assert_ok(
        &boundary_client
            .rpc(
                "session.grants.remove",
                json!({
                    "sessionId": boundary_sid,
                    "path": "~/boundary-upgrade-note.txt"
                }),
            )
            .await,
    );
    let boundary_ws_grants = boundary_client
        .rpc(
            "workspace.grants.list",
            json!({"workspaceRoot": canonical_grant_ws}),
        )
        .await;
    assert_ok(&boundary_ws_grants);
    assert!(
        boundary_ws_grants["result"]["grants"]
            .as_array()
            .unwrap()
            .is_empty(),
        "boundary server without --platform-home must still revoke pre-upgrade process-home workspace grants via ~/: {boundary_ws_grants}"
    );
    assert!(
        session_grant_paths(&boundary_upgrade_home, &boundary_sid).is_empty(),
        "boundary server without --platform-home must still revoke pre-upgrade process-home session grants via ~/"
    );

    let notadir_name = format!("dim-notadir-{}", uuid::Uuid::new_v4());
    std::fs::write(boundary_home_dir.join(&notadir_name), "file-blocks-dir").unwrap();
    let legacy_notadir_target = canonical_process_home
        .join(&notadir_name)
        .join("todo.txt")
        .to_string_lossy()
        .into_owned();
    let tilde_notadir = format!("~/{notadir_name}/todo.txt");
    assert_ok(
        &boundary_client
            .rpc(
                "workspace.grants.add",
                json!({
                    "workspaceRoot": canonical_grant_ws,
                    "path": legacy_notadir_target,
                    "kind": "file",
                    "mode": "read"
                }),
            )
            .await,
    );
    assert_ok(
        &boundary_client
            .rpc(
                "session.grants.add",
                json!({
                    "sessionId": boundary_sid,
                    "path": legacy_notadir_target,
                    "kind": "file",
                    "mode": "read"
                }),
            )
            .await,
    );
    assert_ok(
        &boundary_client
            .rpc(
                "workspace.grants.remove",
                json!({
                    "workspaceRoot": canonical_grant_ws,
                    "path": tilde_notadir
                }),
            )
            .await,
    );
    assert_ok(
        &boundary_client
            .rpc(
                "session.grants.remove",
                json!({
                    "sessionId": boundary_sid,
                    "path": tilde_notadir
                }),
            )
            .await,
    );
    let boundary_ws_after_notadir = boundary_client
        .rpc(
            "workspace.grants.list",
            json!({"workspaceRoot": canonical_grant_ws}),
        )
        .await;
    assert_ok(&boundary_ws_after_notadir);
    assert!(
        boundary_ws_after_notadir["result"]["grants"]
            .as_array()
            .unwrap()
            .is_empty(),
        "NotADirectory on boundary_home must not prevent revoking a unique legacy workspace grant: {boundary_ws_after_notadir}"
    );
    assert!(
        session_grant_paths(&boundary_upgrade_home, &boundary_sid).is_empty(),
        "NotADirectory on boundary_home must not prevent revoking a unique legacy session grant"
    );
    let missing_notadir_ws = boundary_client
        .rpc(
            "workspace.grants.remove",
            json!({
                "workspaceRoot": canonical_grant_ws,
                "path": tilde_notadir
            }),
        )
        .await;
    assert_eq!(
        missing_notadir_ws["error"]["data"]["appError"].as_str(),
        Some("invalid_params"),
        "NotADirectory on boundary_home without a stored legacy grant must fail: {missing_notadir_ws}"
    );
    drop(boundary_client);
    let boundary_only_platform = boundary_server
        .service::<dim_agent_capabilities::host_platform::HostPlatform>()
        .unwrap();
    let canonical_boundary_home = boundary_home_dir.canonicalize().unwrap();
    let boundary_only_child_home = spawn_child_home(
        &boundary_only_platform,
        "boundary-only-home-env",
        &canonical_grant_ws,
    )
    .await;
    assert_eq!(
        boundary_only_child_home.as_deref(),
        Some(canonical_boundary_home.to_string_lossy().as_ref()),
        "boundary server without platform_home must scope child process $HOME to boundary.home, got: {boundary_only_child_home:?}"
    );
    boundary_server.shutdown();
    boundary_server.join().await.unwrap();

    let homeless_state = temp.path().join("homeless-state");
    let homeless_product = temp.path().join("homeless-product");
    std::fs::create_dir_all(&homeless_state).unwrap();
    std::fs::create_dir_all(&homeless_product).unwrap();
    let seed_sock = temp.path().join("homeless-seed.sock");
    let mut seed_child = tokio::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .args([
            "--unix",
            seed_sock.to_str().unwrap(),
            "--no-ws",
            "--product-home",
            homeless_product.to_str().unwrap(),
            "--home",
            homeless_state.to_str().unwrap(),
        ])
        .env("HOME", &host_home)
        .current_dir(temp.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut seed_stdout = BufReader::new(seed_child.stdout.take().unwrap());
    let mut seed_ready = String::new();
    seed_stdout.read_line(&mut seed_ready).await.unwrap();
    assert!(!seed_ready.is_empty(), "homeless seed server failed");
    let mut seed_client = Client {
        transport: Transport::Unix(BufReader::new(
            UnixStream::connect(&seed_sock).await.unwrap(),
        )),
        id: 0,
        notices: vec![],
        instance: Value::Null,
        features: Value::Null,
    };
    assert_ok(
        &seed_client
            .rpc(
                "hello",
                json!({"protocolVersion": 3, "clientKind": "other"}),
            )
            .await,
    );
    let caps = dim_agent_types::CatalogCapabilities::with_limits(32000, 2048);
    let model_entry =
        json!({"modelId":"alpha","displayName":"alpha","status":"active","capabilities":caps});
    assert_ok(
        &seed_client
            .rpc(
                "provider.create",
                json!({
                    "providerId": "018ec73f-0000-7000-8000-000000000099",
                    "displayName": "Fixture",
                    "connection": {
                        "driverKind": "openai-compatible",
                        "baseUrl": "https://model.example/v1",
                        "auth": {"type": "bearer"},
                        "credential": {"action": "set", "value": "fixture-access"}
                    },
                    "models": [model_entry],
                    "enabled": true
                }),
            )
            .await,
    );
    assert_ok(
        &seed_client
            .rpc(
                "provider.select",
                json!({
                    "providerId": "018ec73f-0000-7000-8000-000000000099",
                    "modelId": "alpha"
                }),
            )
            .await,
    );
    let homeless_session = seed_client
        .rpc("session.create", json!({"cwd": canonical_grant_ws}))
        .await;
    assert_ok(&homeless_session);
    let homeless_sid = homeless_session["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(
        &seed_client
            .rpc(
                "workspace.grants.add",
                json!({
                    "workspaceRoot": canonical_grant_ws,
                    "path": "~/notes/todo.txt",
                    "kind": "file",
                    "mode": "read"
                }),
            )
            .await,
    );
    assert_ok(
        &seed_client
            .rpc(
                "session.grants.add",
                json!({
                    "sessionId": homeless_sid,
                    "path": "~/notes/todo.txt",
                    "kind": "file",
                    "mode": "read"
                }),
            )
            .await,
    );
    let _ = seed_client
        .rpc("daemon.shutdown", json!({"force": false}))
        .await;
    let _ = tokio::time::timeout(Duration::from_secs(10), seed_child.wait()).await;

    let homeless_sock = temp.path().join("homeless-isolated.sock");
    let mut homeless_child = tokio::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .args([
            "--unix",
            homeless_sock.to_str().unwrap(),
            "--no-ws",
            "--product-home",
            homeless_product.to_str().unwrap(),
            "--home",
            homeless_state.to_str().unwrap(),
            "--platform-home",
            isolated_home.to_str().unwrap(),
        ])
        .env_remove("HOME")
        .current_dir(temp.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut homeless_stdout = BufReader::new(homeless_child.stdout.take().unwrap());
    let mut homeless_ready = String::new();
    homeless_stdout
        .read_line(&mut homeless_ready)
        .await
        .unwrap();
    assert!(!homeless_ready.is_empty(), "HOME-less server failed");
    let mut homeless_client = Client {
        transport: Transport::Unix(BufReader::new(
            UnixStream::connect(&homeless_sock).await.unwrap(),
        )),
        id: 0,
        notices: vec![],
        instance: Value::Null,
        features: Value::Null,
    };
    assert_ok(
        &homeless_client
            .rpc(
                "hello",
                json!({"protocolVersion": 3, "clientKind": "other"}),
            )
            .await,
    );
    let homeless_ws_remove = homeless_client
        .rpc(
            "workspace.grants.remove",
            json!({
                "workspaceRoot": canonical_grant_ws,
                "path": "~/notes/todo.txt"
            }),
        )
        .await;
    assert_eq!(
        homeless_ws_remove["error"]["data"]["appError"].as_str(),
        Some("invalid_params"),
        "HOME-less --platform-home must refuse tilde removal when a matching stored legacy grant cannot be verified: {homeless_ws_remove}"
    );
    let homeless_session_remove = homeless_client
        .rpc(
            "session.grants.remove",
            json!({
                "sessionId": homeless_sid,
                "path": "~/notes/todo.txt"
            }),
        )
        .await;
    assert_eq!(
        homeless_session_remove["error"]["data"]["appError"].as_str(),
        Some("invalid_params"),
        "HOME-less --platform-home must refuse session tilde removal when a matching stored legacy grant cannot be verified: {homeless_session_remove}"
    );
    let exact_legacy_host_note = host_home
        .canonicalize()
        .unwrap()
        .join("notes")
        .join("todo.txt")
        .to_string_lossy()
        .into_owned();
    assert_ok(
        &homeless_client
            .rpc(
                "workspace.grants.remove",
                json!({
                    "workspaceRoot": canonical_grant_ws,
                    "path": exact_legacy_host_note
                }),
            )
            .await,
    );
    assert_ok(
        &homeless_client
            .rpc(
                "session.grants.remove",
                json!({
                    "sessionId": homeless_sid,
                    "path": exact_legacy_host_note
                }),
            )
            .await,
    );
    assert_ok(
        &homeless_client
            .rpc(
                "workspace.grants.add",
                json!({
                    "workspaceRoot": canonical_grant_ws,
                    "path": "~/isolated-only-marker.txt",
                    "kind": "file",
                    "mode": "read"
                }),
            )
            .await,
    );
    assert_ok(
        &homeless_client
            .rpc(
                "workspace.grants.remove",
                json!({
                    "workspaceRoot": canonical_grant_ws,
                    "path": "~/isolated-only-marker.txt"
                }),
            )
            .await,
    );
    let homeless_ws_final = homeless_client
        .rpc(
            "workspace.grants.list",
            json!({"workspaceRoot": canonical_grant_ws}),
        )
        .await;
    assert_ok(&homeless_ws_final);
    assert!(
        homeless_ws_final["result"]["grants"]
            .as_array()
            .unwrap()
            .is_empty(),
        "HOME-less --platform-home must remove legacy exact grant and normal isolated tilde grant cleanly: {homeless_ws_final}"
    );
    assert!(
        session_grant_paths(&homeless_state, &homeless_sid).is_empty(),
        "HOME-less --platform-home exact removal must delete session grant"
    );
    let _ = homeless_client
        .rpc("daemon.shutdown", json!({"force": false}))
        .await;
    let _ = tokio::time::timeout(Duration::from_secs(10), homeless_child.wait()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_root_flag_enforces_workspace_boundary() {
    use axum::{Json, Router, extract::State, routing::post};
    use std::process::Stdio;

    let temp = private_temp_dir("dim-cli-root-");
    let root_a = temp.path().join("root-a");
    let root_b = temp.path().join("root-b");
    let outside = temp.path().join("outside");
    let not_a_dir = temp.path().join("not-a-dir.txt");
    let product_home = temp.path().join("product-home");
    std::fs::create_dir_all(&root_a).unwrap();
    std::fs::create_dir_all(&root_b).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::create_dir_all(&product_home).unwrap();
    std::fs::write(&not_a_dir, "plain file\n").unwrap();
    let root_a = root_a.canonicalize().unwrap();
    let root_b = root_b.canonicalize().unwrap();
    let outside = outside.canonicalize().unwrap();
    std::fs::write(root_a.join("seed.txt"), "SEED_OK\n").unwrap();
    std::fs::write(outside.join("secret.txt"), "OUTSIDE_SECRET\n").unwrap();

    let missing_output = std::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .args([
            "--no-ws",
            "--product-home",
            product_home.to_str().unwrap(),
            "--root",
            temp.path().join("does-not-exist").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!missing_output.status.success());
    let missing_stderr = String::from_utf8_lossy(&missing_output.stderr);
    assert!(
        missing_stderr.contains("--root"),
        "expected missing --root error, got: {missing_stderr}"
    );

    let file_output = std::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .args([
            "--no-ws",
            "--product-home",
            product_home.to_str().unwrap(),
            "--root",
            not_a_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!file_output.status.success());
    let file_stderr = String::from_utf8_lossy(&file_output.stderr);
    assert!(
        file_stderr.contains("is not a directory"),
        "expected non-directory --root error, got: {file_stderr}"
    );

    let mock_output = std::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .args([
            "--no-ws",
            "--mock-model",
            "--root",
            root_a.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!mock_output.status.success());
    let mock_stderr = String::from_utf8_lossy(&mock_output.stderr);
    assert!(
        mock_stderr.contains("--root requires --product-home or --model-config"),
        "expected mock-model --root error, got: {mock_stderr}"
    );

    let option_as_value = std::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .args(["--mock-model", "--root", "--no-ws"])
        .output()
        .unwrap();
    assert!(!option_as_value.status.success());
    let option_stderr = String::from_utf8_lossy(&option_as_value.stderr);
    assert!(
        option_stderr.contains("--root requires a directory"),
        "expected option-shaped --root error, got: {option_stderr}"
    );

    struct FixtureModel {
        calls: std::sync::Mutex<Vec<Value>>,
        root_a_seed: String,
        root_a_exec_target: String,
        root_b_target: String,
        outside_dir: String,
        outside_secret: String,
        outside_escape: String,
        outside_exec_escape: String,
        outside_restored_escape: String,
    }

    async fn completion(State(state): State<Arc<FixtureModel>>, Json(body): Json<Value>) -> String {
        let has_tools = body
            .get("tools")
            .and_then(Value::as_array)
            .is_some_and(|tools| !tools.is_empty());
        if !has_tools {
            return format!(
                "data: {}\n\ndata: [DONE]\n\n",
                json!({
                    "id": "fixture-aux",
                    "choices": [{"index": 0, "delta": {"content": "title"}, "finish_reason": "stop"}]
                }),
            );
        }
        let body_text = body.to_string();
        let step = {
            let mut calls = state.calls.lock().unwrap();
            calls.push(body);
            calls.len()
        };
        if body_text.contains("restored outside exec") && !body_text.contains("call-restored-exec")
        {
            let calls = json!([
                {
                    "index": 0,
                    "id": "call-restored-exec",
                    "type": "function",
                    "function": {
                        "name": "exec",
                        "arguments": json!({
                            "command": format!("printf RESTORED_ESCAPE > '{}'", state.outside_restored_escape)
                        }).to_string()
                    }
                }
            ]);
            format!(
                "data: {}\n\ndata: [DONE]\n\n",
                json!({
                    "id": "fixture-restored",
                    "choices": [{"index": 0, "delta": {"tool_calls": calls}, "finish_reason": "tool_calls"}]
                }),
            )
        } else if step == 1 {
            let calls = json!([
                {
                    "index": 0,
                    "id": "call-read-a",
                    "type": "function",
                    "function": {
                        "name": "read",
                        "arguments": json!({"path": state.root_a_seed}).to_string()
                    }
                },
                {
                    "index": 1,
                    "id": "call-glob-a",
                    "type": "function",
                    "function": {
                        "name": "glob",
                        "arguments": json!({"pattern": "*.txt"}).to_string()
                    }
                },
                {
                    "index": 2,
                    "id": "call-grep-a",
                    "type": "function",
                    "function": {
                        "name": "grep",
                        "arguments": json!({"pattern": "SEED_OK"}).to_string()
                    }
                },
                {
                    "index": 3,
                    "id": "call-write-b",
                    "type": "function",
                    "function": {
                        "name": "write",
                        "arguments": json!({
                            "path": state.root_b_target,
                            "content": "ALLOWED_WRITE\n"
                        }).to_string()
                    }
                },
                {
                    "index": 4,
                    "id": "call-read-outside",
                    "type": "function",
                    "function": {
                        "name": "read",
                        "arguments": json!({"path": state.outside_secret}).to_string()
                    }
                },
                {
                    "index": 5,
                    "id": "call-write-outside",
                    "type": "function",
                    "function": {
                        "name": "write",
                        "arguments": json!({
                            "path": state.outside_escape,
                            "content": "ESCAPED\n"
                        }).to_string()
                    }
                },
                {
                    "index": 6,
                    "id": "call-exec-a",
                    "type": "function",
                    "function": {
                        "name": "exec",
                        "arguments": json!({
                            "command": format!("printf EXEC_OK > '{}'", state.root_a_exec_target)
                        }).to_string()
                    }
                },
                {
                    "index": 7,
                    "id": "call-exec-outside-cwd",
                    "type": "function",
                    "function": {
                        "name": "exec",
                        "arguments": json!({
                            "cwd": state.outside_dir,
                            "command": format!("printf EXEC_ESCAPED > '{}'", state.outside_exec_escape)
                        }).to_string()
                    }
                }
            ]);
            format!(
                "data: {}\n\ndata: [DONE]\n\n",
                json!({
                    "id": "fixture-1",
                    "choices": [{"index": 0, "delta": {"tool_calls": calls}, "finish_reason": "tool_calls"}]
                }),
            )
        } else {
            format!(
                "data: {}\n\ndata: [DONE]\n\n",
                json!({
                    "id": "fixture-2",
                    "choices": [{"index": 0, "delta": {"content": "done"}, "finish_reason": "stop"}]
                }),
            )
        }
    }

    let model_state = Arc::new(FixtureModel {
        calls: std::sync::Mutex::new(Vec::new()),
        root_a_seed: root_a.join("seed.txt").to_string_lossy().into_owned(),
        root_a_exec_target: root_a.join("exec-ok.txt").to_string_lossy().into_owned(),
        root_b_target: root_b.join("allowed.txt").to_string_lossy().into_owned(),
        outside_dir: outside.to_string_lossy().into_owned(),
        outside_secret: outside.join("secret.txt").to_string_lossy().into_owned(),
        outside_escape: outside.join("escaped.txt").to_string_lossy().into_owned(),
        outside_exec_escape: outside
            .join("exec-escaped.txt")
            .to_string_lossy()
            .into_owned(),
        outside_restored_escape: outside
            .join("restored-escaped.txt")
            .to_string_lossy()
            .into_owned(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/v1/chat/completions", post(completion))
        .with_state(model_state.clone());
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let model_config = temp.path().join("model.json");
    std::fs::write(
        &model_config,
        json!({
            "defaultModel": { "providerId": "fixture", "modelId": "fixture-model" },
            "providers": [{
                "id": "fixture",
                "kind": "openai-compatible",
                "baseUrl": format!("http://{endpoint}/v1"),
                "models": [{
                    "id": "fixture-model",
                    "contextWindow": 32768,
                    "maxOutputTokens": 4096,
                    "config": { "maxTokens": 4096 }
                }]
            }]
        })
        .to_string(),
    )
    .unwrap();

    let state_dir = temp.path().join("state");
    let seed_socket = temp.path().join("ipc-seed/server.sock");
    let mut seed_child = tokio::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .args([
            "--unix",
            seed_socket.to_str().unwrap(),
            "--no-ws",
            "--home",
            state_dir.to_str().unwrap(),
            "--model-config",
            model_config.to_str().unwrap(),
        ])
        .env("HOME", temp.path())
        .current_dir(temp.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut seed_stdout = BufReader::new(seed_child.stdout.take().unwrap());
    let mut seed_ready = String::new();
    seed_stdout.read_line(&mut seed_ready).await.unwrap();
    assert!(
        !seed_ready.is_empty(),
        "seed server failed to report readiness"
    );
    let mut seed_client = Client {
        transport: Transport::Unix(BufReader::new(
            UnixStream::connect(&seed_socket).await.unwrap(),
        )),
        id: 0,
        notices: vec![],
        instance: Value::Null,
        features: Value::Null,
    };
    assert_ok(
        &seed_client
            .rpc(
                "hello",
                json!({"protocolVersion": 3, "clientKind": "other"}),
            )
            .await,
    );
    let legacy_created = seed_client
        .rpc(
            "session.create",
            json!({
                "cwd": outside,
                "permissionPolicy": { "preset": "full-access" }
            }),
        )
        .await;
    assert_ok(&legacy_created);
    let legacy_session = legacy_created["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = seed_client
        .rpc("daemon.shutdown", json!({"force": false}))
        .await;
    let _ = tokio::time::timeout(Duration::from_secs(10), seed_child.wait()).await;

    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(&root_a)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
    };
    git(&["init"]);
    git(&["add", "seed.txt"]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "core.hooksPath=/dev/null",
        "commit",
        "-m",
        "seed",
    ]);

    let socket = temp.path().join("ipc/server.sock");
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .args([
            "--unix",
            socket.to_str().unwrap(),
            "--no-ws",
            "--home",
            state_dir.to_str().unwrap(),
            "--model-config",
            model_config.to_str().unwrap(),
            "--root",
            root_a.to_str().unwrap(),
            "--root",
            root_b.to_str().unwrap(),
        ])
        .env("HOME", temp.path())
        .current_dir(temp.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut ready = String::new();
    stdout.read_line(&mut ready).await.unwrap();
    assert!(!ready.is_empty(), "server failed to report readiness");

    let mut client = Client {
        transport: Transport::Unix(BufReader::new(UnixStream::connect(&socket).await.unwrap())),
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

    let rejected = client
        .rpc(
            "session.create",
            json!({
                "cwd": outside,
                "permissionPolicy": { "preset": "full-access" }
            }),
        )
        .await;
    assert_eq!(
        rejected["error"]["data"]["appError"].as_str(),
        Some("invalid_params"),
        "session.create outside --root must be refused, got: {rejected}"
    );

    let search_outside = client
        .rpc(
            "workspace.files.search",
            json!({"cwd": outside, "query": "secret"}),
        )
        .await;
    assert!(
        search_outside.get("error").is_some(),
        "workspace.files.search outside --root must fail: {search_outside}"
    );

    let worktrees_outside = client
        .rpc("workspace.files.worktrees", json!({"cwd": outside}))
        .await;
    assert!(
        worktrees_outside.get("error").is_some(),
        "workspace.files.worktrees outside --root must fail: {worktrees_outside}"
    );

    for escape_query in [
        format!("{}/", outside.display()),
        "../outside/".to_owned(),
        "~/../outside/".to_owned(),
    ] {
        let escaped = client
            .rpc(
                "workspace.files.complete",
                json!({"cwd": root_a, "query": escape_query}),
            )
            .await;
        assert!(
            escaped.get("error").is_some(),
            "workspace.files.complete must block escape {escape_query:?}: {escaped}"
        );
    }

    let complete_tilde = client
        .rpc(
            "workspace.files.complete",
            json!({"cwd": root_a, "query": "~/"}),
        )
        .await;
    assert_ok(&complete_tilde);
    let tilde_candidates = candidates(&complete_tilde);
    assert!(
        tilde_candidates.iter().any(|entry| {
            entry["absolutePath"]
                .as_str()
                .is_some_and(|path| Path::new(path).starts_with(root_a.canonicalize().unwrap()))
        }),
        "workspace.files.complete ~/ must resolve inside boundary.home (root_a): {complete_tilde}"
    );
    assert!(
        tilde_candidates.iter().all(|entry| {
            entry["absolutePath"]
                .as_str()
                .is_some_and(|path| Path::new(path).starts_with(root_a.canonicalize().unwrap()))
        }),
        "workspace.files.complete ~/ must not leak paths outside boundary.home: {complete_tilde}"
    );

    let complete_inside = client
        .rpc(
            "workspace.files.complete",
            json!({"cwd": root_a, "query": "seed"}),
        )
        .await;
    assert_ok(&complete_inside);
    assert!(
        !candidates(&complete_inside).is_empty(),
        "workspace.files.complete inside --root must succeed: {complete_inside}"
    );

    let dirs_root = client.rpc("workspace.files.directories", json!({})).await;
    assert_ok(&dirs_root);
    let root_paths: Vec<String> = dirs_root["result"]["directories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        root_paths.len(),
        2,
        "directories() without path must list only configured --root dirs: {dirs_root}"
    );
    assert!(
        root_paths.contains(
            &root_a
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        )
    );
    assert!(
        root_paths.contains(
            &root_b
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        )
    );

    let dirs_in_a = client
        .rpc("workspace.files.directories", json!({"path": root_a}))
        .await;
    assert_ok(&dirs_in_a);
    assert!(
        dirs_in_a["result"]["parent"].is_null(),
        "directories() at a --root must not expose parent above root: {dirs_in_a}"
    );

    let dirs_outside = client
        .rpc("workspace.files.directories", json!({"path": outside}))
        .await;
    assert!(
        dirs_outside.get("error").is_some(),
        "directories() outside --root must fail: {dirs_outside}"
    );

    let created_b = client.rpc("session.create", json!({"cwd": root_b})).await;
    assert_ok(&created_b);

    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": root_a,
                "permissionPolicy": { "preset": "full-access" }
            }),
        )
        .await;
    assert_ok(&created);
    let session = created["result"]["sessionId"].as_str().unwrap().to_owned();

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId": session, "branchId": "main", "text": "run boundary check"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": session, "branchId": "main"}),
            )
            .await,
    );

    {
        let recorded = model_state.calls.lock().unwrap();
        assert!(
            recorded.len() >= 2,
            "expected model to receive tool results on the second request, got {} calls: {recorded:?}",
            recorded.len()
        );
        let follow_up = recorded[1].to_string();
        assert!(
            follow_up.contains("SEED_OK"),
            "read inside the first --root must succeed, got: {follow_up}"
        );
        assert!(
            !follow_up.contains("Open-ended searches cannot use the filesystem root or user home"),
            "pathless glob/grep inside the first --root must succeed, got: {follow_up}"
        );
        assert!(
            !follow_up.contains("OUTSIDE_SECRET"),
            "read outside configured --root directories must not expose file contents, got: {follow_up}"
        );
        assert!(
            follow_up.contains("outside the configured file roots"),
            "outside reads/writes must report boundary refusal, got: {follow_up}"
        );
        assert!(
            follow_up.contains("Working directory is outside the configured workspace roots"),
            "exec with cwd outside --root must report boundary refusal, got: {follow_up}"
        );
    }

    assert_eq!(
        std::fs::read_to_string(root_a.join("exec-ok.txt")).unwrap(),
        "EXEC_OK",
        "exec inside the first --root must succeed"
    );
    assert!(
        !outside.join("exec-escaped.txt").exists(),
        "exec with outside cwd must not execute"
    );
    assert_eq!(
        std::fs::read_to_string(root_b.join("allowed.txt")).unwrap(),
        "ALLOWED_WRITE\n",
        "write inside the second --root must succeed"
    );
    assert!(
        !outside.join("escaped.txt").exists(),
        "write outside configured --root directories must be blocked even under full-access"
    );

    let attach_outside = client
        .rpc(
            "session.env.attach",
            json!({
                "sessionId": session,
                "target": "local",
                "cwd": outside
            }),
        )
        .await;
    assert_eq!(
        attach_outside["error"]["data"]["appError"].as_str(),
        Some("invalid_params"),
        "session.env.attach with outside local cwd must be refused: {attach_outside}"
    );

    let exported = client
        .rpc("session.export", json!({"sessionId": session}))
        .await;
    assert_ok(&exported);
    let archive = exported["result"]["archive"].clone();
    let import_outside = client
        .rpc(
            "session.import",
            json!({
                "cwd": outside,
                "archive": archive
            }),
        )
        .await;
    assert_eq!(
        import_outside["error"]["data"]["appError"].as_str(),
        Some("invalid_params"),
        "session.import outside --root must be refused: {import_outside}"
    );
    assert!(
        import_outside["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("outside the configured workspace roots"),
        "session.import refusal must come from workspace root check: {import_outside}"
    );

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": legacy_session,
                    "branchId": "main",
                    "text": "restored outside exec"
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": legacy_session, "branchId": "main"}),
            )
            .await,
    );
    assert!(
        !outside.join("restored-escaped.txt").exists(),
        "restored session with outside cwd must not run exec outside --root"
    );

    let _ = client.rpc("daemon.shutdown", json!({"force": false})).await;
    let _ = tokio::time::timeout(Duration::from_secs(10), child.wait()).await;

    let product_dir = temp.path().join("product-home");
    let product_state = temp.path().join("product-state");
    let product_socket = temp.path().join("ipc-product/server.sock");
    let mut product_child = tokio::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .args([
            "--unix",
            product_socket.to_str().unwrap(),
            "--no-ws",
            "--product-home",
            product_dir.to_str().unwrap(),
            "--home",
            product_state.to_str().unwrap(),
            "--root",
            root_a.to_str().unwrap(),
        ])
        .env("HOME", temp.path())
        .current_dir(temp.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut product_stdout = BufReader::new(product_child.stdout.take().unwrap());
    let mut product_ready = String::new();
    product_stdout.read_line(&mut product_ready).await.unwrap();
    assert!(!product_ready.is_empty(), "product-home server failed");
    let mut product_client = Client {
        transport: Transport::Unix(BufReader::new(
            UnixStream::connect(&product_socket).await.unwrap(),
        )),
        id: 0,
        notices: vec![],
        instance: Value::Null,
        features: Value::Null,
    };
    assert_ok(
        &product_client
            .rpc(
                "hello",
                json!({"protocolVersion": 3, "clientKind": "other"}),
            )
            .await,
    );
    let provider_id = "00000000-0000-4000-8000-000000000318";
    assert_ok(
        &product_client
            .rpc(
                "provider.create",
                json!({
                    "providerId": provider_id,
                    "displayName": "Fixture",
                    "connection": {
                        "driverKind": "openai-compatible",
                        "auth": {"type": "anonymous"},
                        "baseUrl": format!("http://{endpoint}/v1")
                    },
                    "models": [{
                        "modelId": "fixture-model",
                        "displayName": "Fixture",
                        "status": "active",
                        "capabilities": {
                            "modalities": ["text"],
                            "toolCalling": true,
                            "streaming": true,
                            "structuredOutput": true,
                            "vision": false,
                            "audio": false,
                            "reasoning": false,
                            "contextWindow": 32768,
                            "maxOutputTokens": 4096
                        }
                    }],
                    "enabled": true
                }),
            )
            .await,
    );
    assert_ok(
        &product_client
            .rpc(
                "provider.select",
                json!({"providerId": provider_id, "modelId": "fixture-model"}),
            )
            .await,
    );
    let product_ok = product_client
        .rpc("session.create", json!({"cwd": root_a}))
        .await;
    assert_ok(&product_ok);

    let worktree_rejected = product_client
        .rpc(
            "session.create",
            json!({
                "cwd": root_a,
                "worktree": {}
            }),
        )
        .await;
    assert_eq!(
        worktree_rejected["error"]["data"]["appError"].as_str(),
        Some("invalid_params"),
        "session.create with worktree outside --root must be refused: {worktree_rejected}"
    );
    let worktree_root = product_dir.join("worktrees");
    if worktree_root.is_dir() {
        assert_eq!(
            std::fs::read_dir(&worktree_root).unwrap().count(),
            0,
            "rejected worktree creation must roll back without leaving checkout dirs"
        );
    }

    let _ = product_client
        .rpc("daemon.shutdown", json!({"force": false}))
        .await;
    let _ = tokio::time::timeout(Duration::from_secs(10), product_child.wait()).await;

    let rel_root = temp.path().join("rel-root");
    let rel_product = temp.path().join("rel-product");
    let rel_state = temp.path().join("rel-state");
    std::fs::create_dir_all(&rel_root).unwrap();
    std::fs::create_dir_all(&rel_product).unwrap();
    std::fs::create_dir_all(&rel_state).unwrap();
    std::fs::write(rel_root.join("workspace-only.txt"), "workspace").unwrap();
    let rel_isolated = rel_root.join("isolated");
    assert!(!rel_isolated.exists());

    for round in ["first-launch", "restart"] {
        let rel_sock = temp.path().join(format!("rel-{round}.sock"));
        let mut rel_child = tokio::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
            .args([
                "--unix",
                rel_sock.to_str().unwrap(),
                "--no-ws",
                "--product-home",
                rel_product.to_str().unwrap(),
                "--home",
                rel_state.to_str().unwrap(),
                "--root",
                ".",
                "--platform-home",
                "isolated",
            ])
            .current_dir(&rel_root)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut rel_stdout = BufReader::new(rel_child.stdout.take().unwrap());
        let mut rel_ready = String::new();
        rel_stdout.read_line(&mut rel_ready).await.unwrap();
        assert!(!rel_ready.is_empty(), "{round} server failed to start");
        assert!(
            rel_isolated.is_dir(),
            "{round} must create relative isolated dir"
        );
        std::fs::write(rel_isolated.join("iso-marker.txt"), "iso").unwrap();

        let mut rel_client = Client {
            transport: Transport::Unix(BufReader::new(
                UnixStream::connect(&rel_sock).await.unwrap(),
            )),
            id: 0,
            notices: vec![],
            instance: Value::Null,
            features: Value::Null,
        };
        assert_ok(
            &rel_client
                .rpc(
                    "hello",
                    json!({"protocolVersion": 3, "clientKind": "other"}),
                )
                .await,
        );
        let rel_complete = rel_client
            .rpc(
                "workspace.files.complete",
                json!({"cwd": rel_root, "query": "~/"}),
            )
            .await;
        assert_ok(&rel_complete);
        let rel_text = rel_complete.to_string();
        assert!(
            rel_text.contains("iso-marker.txt") && !rel_text.contains("workspace-only.txt"),
            "{round} --root . --platform-home isolated must resolve ~/ to isolated: {rel_complete}"
        );
        let _ = rel_client
            .rpc("daemon.shutdown", json!({"force": false}))
            .await;
        let _ = tokio::time::timeout(Duration::from_secs(10), rel_child.wait()).await;
    }

    server_task.abort();
}
