use super::*;
#[cfg(target_os = "macos")]
use dim_agent_capabilities::shell_session::{CallContext, ShellCommandRequest, ShellSession};
use dim_agent_capabilities::timeline_tree::SessionTreeExt;
use dim_agent_capabilities::{
    file_access::WorktreeDirectory,
    model_provider::ModelProviderPlugin,
    permission::{Decision, Permission},
    shell_session::ShellSessionPlugin,
    workspace_tools::WorkspaceToolsConfig,
};
use dim_agent_runtime::SessionLines;
use dim_agent_runtime::testing::chain_events;
use dim_agent_runtime::{AgentError, Session, SessionConfig};
use dim_agent_types::{ApprovalCallData, InputMode, PermissionPolicy, PermissionPreset};
use dim_app_server::protocol::SessionOrigin;
use dim_app_server::storage::SessionStore;
use rutis_bridge::session::Value as BridgeValue;
use std::ffi::OsStr;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

struct Work {
    home: PathBuf,
    repo: PathBuf,
}
impl Work {
    fn new() -> Self {
        let home = PathBuf::from("/tmp").join(format!("dim-wt-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(home.join("repo/packages/a")).unwrap();
        std::fs::create_dir_all(home.join("repo/packages/b")).unwrap();
        let home = home.canonicalize().unwrap();
        let repo = home.join("repo");
        git(&repo, &["init", "-q"]);
        std::fs::write(repo.join("packages/a/seed.txt"), "seed").unwrap();
        std::fs::write(repo.join("packages/b/seed.txt"), "seed").unwrap();
        git(&repo, &["add", "."]);
        git(
            &repo,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-qm",
                "initial",
            ],
        );
        Self { home, repo }
    }
    fn tree(&self, name: &str) -> PathBuf {
        let path = self.home.join(name);
        git(
            &self.repo,
            &[
                "worktree",
                "add",
                "--detach",
                "-q",
                path.to_str().unwrap(),
                "HEAD",
            ],
        );
        path
    }
}
impl Drop for Work {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.home);
    }
}
async fn record_session_under_worktree(
    store: &SessionStore,
    agent_id: &str,
    session_id: &str,
    worktree: &serde_json::Value,
) -> Result<(), rutis_bridge::session::Error> {
    let cwd = worktree["cwd"]
        .as_str()
        .ok_or_else(|| rutis_bridge::session::Error::value("the worktree reply has no cwd"))?
        .to_owned();
    let root = worktree["root"]
        .as_str()
        .ok_or_else(|| rutis_bridge::session::Error::value("the worktree reply has no root"))?;
    let repository = worktree["repository"].as_str().ok_or_else(|| {
        rutis_bridge::session::Error::value("the worktree reply has no repository")
    })?;
    store
        .create_owned_session(
            session_id,
            &SessionConfig {
                cwd: cwd.clone(),
                ..Default::default()
            },
            agent_id,
            4,
            None,
            SessionOrigin::Client,
            None,
        )
        .await
        .map_err(|error| rutis_bridge::session::Error::value(error.to_string()))?;
    store
        .associate_worktree(
            session_id,
            WorktreeDirectory {
                repository: repository.into(),
                root: root.into(),
            },
            cwd.into(),
        )
        .await
        .map_err(|error| rutis_bridge::session::Error::value(error.to_string()))?;
    Ok(())
}

fn branch_exists(cwd: &Path, branch: &str) -> bool {
    std::process::Command::new("git")
        .current_dir(cwd)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["show-ref", "--verify", "--quiet"])
        .arg(format!("refs/heads/{branch}"))
        .status()
        .unwrap()
        .success()
}

fn git(cwd: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .current_dir(cwd)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
async fn host(work: &Work) -> RunningServer {
    let configured = work.home.join("native/dimcode.sqlite").exists();
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_local_execution(
        &mut builder,
        ModelProviderPlugin::new,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: work.home.join("outputs"),
        },
        Default::default(),
    );
    defaults::mock_model_hosts(&mut builder);
    dim_app_server::permission_rules::install(&mut builder);
    dim_app_server::session_grants::install(&mut builder);
    dim_agent_capabilities::file_access::install(&mut builder);
    builder.require_feature(
        Feature::new("ShellSession").branch("ShellSession", |names| {
            Ok(Box::new(ShellSessionPlugin::session(names)?))
        }),
    );
    let server = serve(
        builder,
        ServerConfig {
            product_home: Some(work.home.clone()),
            target_home: Some(work.home.join("native")),
            platform_home: Some(work.home.join("user")),
            file_roots: vec![work.home.clone()],
            unix_path: Some(work.home.join("native/server.sock")),
            websocket_address: None,
            session_defaults: SessionConfig {
                tools: Some(
                    ["read", "write", "edit", "glob", "grep", "exec"]
                        .map(String::from)
                        .to_vec(),
                ),
                permission_policy: PermissionPolicy {
                    preset: PermissionPreset::WorkspaceWrite,
                    allowed_tools: ["read", "write", "edit", "glob", "grep", "exec"]
                        .map(String::from)
                        .to_vec(),
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .await
    .unwrap();
    if !configured {
        let mut client = Client::new_version(&server, false, 3).await;
        let caps = dim_agent_types::CatalogCapabilities::with_limits(32000, 2048);
        assert_ok(&client.rpc("provider.create", json!({"providerId":"018ec73f-0000-7000-8000-000000000099","displayName":"Fixture","connection":{"driverKind":"openai-compatible","baseUrl":"https://model.example/v1","auth":{"type":"bearer"},"credential":{"action":"set","value":"fixture-access"}},"models":[{"modelId":"alpha","displayName":"alpha","status":"active","capabilities":caps}],"enabled":true})).await);
        assert_ok(
            &client
                .rpc(
                    "provider.select",
                    json!({"providerId":"018ec73f-0000-7000-8000-000000000099","modelId":"alpha"}),
                )
                .await,
        );
    }
    server
}
async fn session(server: &RunningServer, cwd: &Path) -> Session {
    let mut client = Client::new_version(server, false, 3).await;
    let created = client.rpc("session.create", json!({"cwd":cwd})).await;
    assert_ok(&created);
    server
        .agent()
        .unwrap()
        .get_session(created["result"]["sessionId"].as_str().unwrap())
        .unwrap()
}

async fn run(session: &Session, name: &str, input: Value) -> ToolResult {
    session
        .submit(format!("tool:{name} {input}"), InputMode::Queue, "main")
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(20), session.idle("main"))
        .await
        .unwrap()
        .unwrap();
    chain_events(session, "main", ..)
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
async fn verdict(session: &Session, path: &Path, write: bool) -> Decision {
    session
        .service::<Permission>("main")
        .unwrap()
        .decide(
            &ApprovalCallData {
                name: if write { "write" } else { "read" }.into(),
                input: json!({"path":path}).as_object().unwrap().clone(),
            },
            Some(if write {
                "write_filesystem"
            } else {
                "read_filesystem"
            }),
            &CancellationToken::new(),
        )
        .await
        .unwrap()
}
fn succeeded(result: ToolResult) {
    assert_ne!(result.is_error, Some(true), "{result:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ordinary_exec_worktrees_admit_files_and_share_current_branch_policy() {
    let work = Work::new();
    let server = host(&work).await;
    let session = session(&server, &work.repo).await;
    let tree = work.home.join("linked");
    succeeded(
        run(
            &session,
            "exec",
            json!({"command":format!("git worktree add --detach '{}' HEAD", tree.display())}),
        )
        .await,
    );
    succeeded(
        run(
            &session,
            "write",
            json!({"path":tree.join("new.txt"),"content":"first"}),
        )
        .await,
    );
    succeeded(
        run(
            &session,
            "write",
            json!({"path":tree.join("packages/a/other.txt"),"content":"second"}),
        )
        .await,
    );
    succeeded(run(&session, "read", json!({"path":tree.join("new.txt")})).await);
    succeeded(
        run(
            &session,
            "edit",
            json!({"path":tree.join("new.txt"),"oldText":"first","newText":"updated"}),
        )
        .await,
    );
    succeeded(run(&session, "read", json!({"path":tree.join("new.txt")})).await);
    succeeded(run(&session, "glob", json!({"path":tree,"pattern":"**/*.txt"})).await);
    succeeded(run(&session, "grep", json!({"path":tree,"pattern":"seed"})).await);
    assert_eq!(
        std::fs::read_to_string(tree.join("new.txt")).unwrap(),
        "updated"
    );
    let store = server.service::<SessionStore>().unwrap();
    let directory = WorktreeDirectory {
        repository: work.repo.join(".git"),
        root: tree.clone(),
    };
    let directories: Vec<_> = store
        .worktree_directories()
        .await
        .unwrap()
        .into_iter()
        .map(|record| record.directory)
        .collect();
    assert_eq!(directories, std::slice::from_ref(&directory));
    assert_eq!(
        store
            .worktree_usages(directory.clone())
            .await
            .unwrap()
            .len(),
        1
    );
    let branch = session
        .branch(
            "main".into(),
            0,
            dim_agent_runtime::BranchOptions {
                prompt: "inspect".into(),
                source: dim_agent_types::BranchSource::Host {
                    operation_id: "worktree-flow".into(),
                },
                title: None,
            },
        )
        .await
        .unwrap();
    session.idle(&branch).await.unwrap();
    let child = session.service::<Permission>(&branch).unwrap();
    assert_eq!(
        child
            .decide(
                &ApprovalCallData {
                    name: "write".into(),
                    input: json!({"path":tree.join("child.txt")})
                        .as_object()
                        .unwrap()
                        .clone()
                },
                Some("write_filesystem"),
                &CancellationToken::new()
            )
            .await
            .unwrap(),
        Decision::Allow
    );
    let policy = PermissionPolicy {
        preset: PermissionPreset::ReadOnly,
        ..Default::default()
    };
    child.update(0, policy.clone()).await.unwrap();
    assert!(matches!(
        child
            .decide(
                &ApprovalCallData {
                    name: "write".into(),
                    input: json!({"path":tree.join("child.txt")})
                        .as_object()
                        .unwrap()
                        .clone()
                },
                Some("write_filesystem"),
                &CancellationToken::new()
            )
            .await
            .unwrap(),
        Decision::Deny { .. }
    ));
    assert_eq!(
        verdict(&session, &tree.join("leader.txt"), true).await,
        Decision::Allow
    );
    assert_eq!(store.worktree_usages(directory).await.unwrap().len(), 1);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn worktree_subtrees_symlinks_replacements_and_unrelated_repositories_keep_the_boundary() {
    let work = Work::new();
    let tree = work.tree("linked with spaces");
    let server = host(&work).await;
    let session = session(&server, &work.repo.join("packages/a")).await;
    assert_eq!(
        verdict(&session, &tree.join("packages/a/new/deep/file.txt"), true).await,
        Decision::Allow
    );
    assert!(matches!(
        verdict(&session, &tree.join("packages/b/file.txt"), true).await,
        Decision::Ask { .. }
    ));
    let link = tree.join("packages/a/escape");
    std::os::unix::fs::symlink(tree.join("packages/b"), &link).unwrap();
    assert!(matches!(
        verdict(&session, &link.join("file.txt"), true).await,
        Decision::Ask { .. }
    ));
    std::fs::rename(tree.join("packages/a"), tree.join("packages/saved")).unwrap();
    std::os::unix::fs::symlink(tree.join("packages/saved"), tree.join("packages/a")).unwrap();
    assert!(matches!(
        verdict(&session, &tree.join("packages/a/file.txt"), true).await,
        Decision::Ask { .. }
    ));
    std::fs::remove_file(tree.join("packages/a")).unwrap();
    std::fs::rename(tree.join("packages/saved"), tree.join("packages/a")).unwrap();
    assert_eq!(
        verdict(&session, &tree.join("packages/a/restored.txt"), true).await,
        Decision::Allow
    );
    let clone = work.home.join("clone");
    git(
        &work.home,
        &[
            "clone",
            "-q",
            work.repo.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    assert!(matches!(
        verdict(&session, &clone.join("packages/a/file.txt"), true).await,
        Decision::Ask { .. }
    ));
    let spoof = work.home.join("spoof");
    std::fs::create_dir_all(&spoof).unwrap();
    std::fs::write(
        spoof.join(".git"),
        format!("gitdir: {}\n", work.repo.join(".git").display()),
    )
    .unwrap();
    assert!(matches!(
        verdict(&session, &spoof.join("packages/a/file.txt"), true).await,
        Decision::Ask { .. }
    ));
    let alias = work.home.join("gitfile-alias");
    std::fs::create_dir_all(&alias).unwrap();
    std::os::unix::fs::symlink(tree.join(".git"), alias.join(".git")).unwrap();
    assert!(matches!(
        verdict(&session, &alias.join("packages/a/file.txt"), true).await,
        Decision::Ask { .. }
    ));
    let later = work.home.join("later");
    std::fs::create_dir_all(&later).unwrap();
    assert!(matches!(
        verdict(&session, &later.join("packages/a/file.txt"), true).await,
        Decision::Ask { .. }
    ));
    std::fs::remove_dir(&later).unwrap();
    git(
        &work.repo,
        &[
            "worktree",
            "add",
            "--detach",
            "-q",
            later.to_str().unwrap(),
            "HEAD",
        ],
    );
    assert_eq!(
        verdict(&session, &later.join("packages/a/file.txt"), true).await,
        Decision::Allow
    );
    std::fs::rename(&tree, work.home.join("moved")).unwrap();
    std::fs::create_dir_all(&tree).unwrap();
    git(&tree, &["init", "-q"]);
    assert!(matches!(
        verdict(&session, &tree.join("packages/a/file.txt"), true).await,
        Decision::Ask { .. }
    ));
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_association_keeps_approval_and_restore_reverifies_git_metadata() {
    let work = Work::new();
    let tree = work.tree("linked");
    let server = host(&work).await;
    let session = session(&server, &work.repo).await;
    let id = session.id().to_owned();
    let store = server.service::<SessionStore>().unwrap();
    let connection = rusqlite::Connection::open(work.home.join("native/dimcode.sqlite")).unwrap();
    connection.execute_batch("CREATE TRIGGER reject_worktree BEFORE INSERT ON session_worktrees BEGIN SELECT RAISE(ABORT, 'association unavailable'); END;").unwrap();
    let denied = verdict(&session, &tree.join("new.txt"), true).await;
    assert!(
        matches!(denied, Decision::Ask { reason } if reason.contains("association unavailable"))
    );
    assert!(store.worktree_directories().await.unwrap().is_empty());
    connection
        .execute_batch("DROP TRIGGER reject_worktree")
        .unwrap();
    drop(connection);
    assert_eq!(
        verdict(&session, &tree.join("new.txt"), true).await,
        Decision::Allow
    );
    let directory = WorktreeDirectory {
        repository: work.repo.join(".git"),
        root: tree.clone(),
    };
    assert_eq!(
        store
            .worktree_usages(directory.clone())
            .await
            .unwrap()
            .len(),
        1
    );
    let mut client = Client::new_version(&server, false, 3).await;
    let fork = client
        .rpc("session.fork", json!({"sessionId":id,"at":0}))
        .await;
    assert_ok(&fork);
    assert_eq!(
        store
            .worktree_usages(directory.clone())
            .await
            .unwrap()
            .len(),
        1
    );
    let administrative = std::fs::read_to_string(tree.join(".git")).unwrap();
    let administrative = PathBuf::from(administrative.trim().strip_prefix("gitdir: ").unwrap());
    let backlink = administrative.join("gitdir");
    let original = std::fs::read(&backlink).unwrap();
    std::fs::write(&backlink, format!("{}\n", work.repo.join(".git").display())).unwrap();
    assert_eq!(
        verdict(&session, &tree.join("cached.txt"), true).await,
        Decision::Allow
    );
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    let restored = server.agent().unwrap().get_session(&id).unwrap();
    assert!(matches!(
        verdict(&restored, &tree.join("restored.txt"), true).await,
        Decision::Ask { .. }
    ));
    assert_eq!(
        server
            .service::<SessionStore>()
            .unwrap()
            .worktree_usages(directory)
            .await
            .unwrap()
            .len(),
        1
    );
    std::fs::write(backlink, original).unwrap();
    assert_eq!(
        verdict(&restored, &tree.join("rechecked.txt"), true).await,
        Decision::Allow
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[cfg(target_os = "macos")]
async fn shell(session: &Session, command: String) -> ToolResult {
    let identity = uuid::Uuid::new_v4().to_string();
    session
        .service::<ShellSession>("main")
        .unwrap()
        .run_command(ShellCommandRequest {
            command,
            context: CallContext {
                turn_id: identity.clone(),
                request_id: identity.clone(),
                call_id: identity,
            },
            timeout_ms: 10_000,
            run_in_background: false,
        })
        .await
        .unwrap()
}

#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn new_processes_use_confirmed_roots_while_existing_shells_keep_their_boundary() {
    let work = Work::new();
    let tree = work.tree("linked");
    let unknown = work.tree("unknown");
    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let settings = client
        .rpc(
            "settings.read",
            json!({"source":"execution","scope":"user"}),
        )
        .await;
    assert_ok(&settings);
    assert_ok(&client.rpc("settings.update", json!({"source":"execution","scope":"user","expectedRevision":settings["result"]["revision"],"document":{"sandbox":true,"network":false}})).await);
    let first = session(&server, &work.repo).await;
    succeeded(shell(&first, "printf initialized".into()).await);
    let result = run(&first, "exec", json!({"cwd":tree,"command":format!("printf allowed > allowed.txt; printf blocked > '{}/blocked.txt'", unknown.display())})).await;
    assert_eq!(result.is_error, Some(true), "{result:?}");
    assert_eq!(
        std::fs::read_to_string(tree.join("allowed.txt")).unwrap(),
        "allowed"
    );
    assert!(!unknown.join("blocked.txt").exists());
    let result = shell(
        &first,
        format!("printf blocked > '{}/old-shell.txt'", tree.display()),
    )
    .await;
    assert_eq!(result.is_error, Some(true), "{result:?}");
    assert!(!tree.join("old-shell.txt").exists());
    let second = session(&server, &work.repo).await;
    assert_eq!(
        verdict(&second, &tree.join("new-shell.txt"), true).await,
        Decision::Allow
    );
    succeeded(
        shell(
            &second,
            format!("printf allowed > '{}/new-shell.txt'", tree.display()),
        )
        .await,
    );
    assert_eq!(
        std::fs::read_to_string(tree.join("new-shell.txt")).unwrap(),
        "allowed"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_git_metadata_cannot_block_discovery_or_publish_a_root() {
    let work = Work::new();
    let tree = work.tree("linked");
    let server = host(&work).await;
    let session = session(&server, &work.repo).await;
    let administrative = std::fs::read_to_string(tree.join(".git")).unwrap();
    let administrative = PathBuf::from(administrative.trim().strip_prefix("gitdir: ").unwrap());
    let backlink = administrative.join("gitdir");
    let original = std::fs::read(&backlink).unwrap();
    std::fs::write(&backlink, vec![b'x'; 128 * 1024]).unwrap();
    assert!(matches!(
        tokio::time::timeout(
            Duration::from_secs(2),
            verdict(&session, &tree.join("large.txt"), true)
        )
        .await
        .unwrap(),
        Decision::Ask { .. }
    ));
    std::fs::remove_file(&backlink).unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&backlink)
            .status()
            .unwrap()
            .success()
    );
    assert!(matches!(
        tokio::time::timeout(
            Duration::from_secs(2),
            verdict(&session, &tree.join("pipe.txt"), true)
        )
        .await
        .unwrap(),
        Decision::Ask { .. }
    ));
    assert!(
        server
            .service::<SessionStore>()
            .unwrap()
            .worktree_directories()
            .await
            .unwrap()
            .is_empty()
    );
    std::fs::remove_file(&backlink).unwrap();
    std::fs::write(&backlink, original).unwrap();
    assert_eq!(
        verdict(&session, &tree.join("retry.txt"), true).await,
        Decision::Allow
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn managed_worktree_ownership_and_tool_workspace_survive_host_restart() {
    for relative_cwd in ["", "packages/a"] {
        let work = Work::new();
        let server = host(&work).await;
        let mut client = Client::new_version(&server, false, 3).await;
        let source_cwd = work.repo.join(relative_cwd);
        let created = client
            .rpc("session.create", json!({"cwd": source_cwd, "worktree": {}}))
            .await;
        assert_ok(&created);
        let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
        let task_id = created["result"]["worktree"]["taskId"]
            .as_str()
            .unwrap()
            .to_owned();
        let root = PathBuf::from(created["result"]["worktree"]["root"].as_str().unwrap());
        let cwd = root.join(relative_cwd).canonicalize().unwrap();
        assert!(root.starts_with(work.home.join("worktrees")));
        assert_eq!(created["result"]["worktree"]["cwd"], json!(cwd));
        assert!(root.join("packages/a/seed.txt").is_file());
        let listed = client.rpc("worktree.list", json!({})).await;
        assert_ok(&listed);
        assert_eq!(listed["result"]["worktrees"].as_array().unwrap().len(), 1);
        assert_eq!(listed["result"]["worktrees"][0]["taskId"], task_id);
        assert_eq!(
            listed["result"]["worktrees"][0]["sessions"],
            json!([session_id])
        );
        drop(client);
        server.shutdown();
        server.join().await.unwrap();

        let server = host(&work).await;
        let mut client = Client::new_version(&server, false, 3).await;
        let restored = client.rpc("worktree.list", json!({})).await;
        assert_ok(&restored);
        assert_eq!(restored["result"], listed["result"]);
        let attached = client
            .rpc("session.attach", json!({"sessionId": session_id}))
            .await;
        assert_ok(&attached);
        assert_eq!(attached["result"]["cwd"], json!(cwd));
        let managed = server.agent().unwrap().get_session(&session_id).unwrap();
        let written = cwd.join("after-restart.txt");
        succeeded(
            run(
                &managed,
                "write",
                json!({"path":"after-restart.txt","content":"managed workspace after restart"}),
            )
            .await,
        );
        assert_eq!(
            std::fs::read_to_string(&written).unwrap(),
            "managed workspace after restart"
        );
        assert!(!source_cwd.join("after-restart.txt").exists());
        assert!(
            chain_events(&managed, "main", ..)
                .await
                .unwrap()
                .iter()
                .all(|event| !matches!(event.kind, EventKind::ApprovalRequest(_))),
            "workspace-write must not ask for per-file approval in the restored cwd"
        );
        let refused = client
            .rpc("worktree.remove", json!({"taskId": task_id, "force": true}))
            .await;
        assert_eq!(refused["error"]["data"]["appError"], "worktree_in_use");
        assert_eq!(
            std::fs::read_to_string(&written).unwrap(),
            "managed workspace after restart"
        );

        let shared = session(&server, &source_cwd).await;
        succeeded(run(&shared, "read", json!({"path": written})).await);
        let owners = client.rpc("worktree.list", json!({})).await;
        assert_ok(&owners);
        let owners = owners["result"]["worktrees"][0]["sessions"]
            .as_array()
            .unwrap();
        assert_eq!(owners.len(), 2);
        assert!(owners.contains(&json!(session_id)));
        assert!(owners.contains(&json!(shared.id())));
        assert_ok(
            &client
                .rpc("session.delete", json!({"sessionId": session_id}))
                .await,
        );
        let refused = client
            .rpc("worktree.remove", json!({"taskId": task_id, "force": true}))
            .await;
        assert_eq!(refused["error"]["data"]["appError"], "worktree_in_use");
        assert_ok(
            &client
                .rpc("session.delete", json!({"sessionId": shared.id()}))
                .await,
        );
        let dirty = client.rpc("worktree.list", json!({})).await;
        assert_ok(&dirty);
        assert_eq!(dirty["result"]["worktrees"][0]["sessions"], json!([]));
        assert_eq!(dirty["result"]["worktrees"][0]["untracked"], 1);
        let refused = client
            .rpc("worktree.remove", json!({"taskId": task_id}))
            .await;
        assert_eq!(refused["error"]["data"]["appError"], "worktree_in_use");
        assert!(written.exists());
        std::fs::remove_file(written).unwrap();
        let removed = client
            .rpc("worktree.remove", json!({"taskId": task_id}))
            .await;
        assert_ok(&removed);
        assert_eq!(removed["result"]["removed"], true);
        assert!(!root.exists());
        let empty = client.rpc("worktree.list", json!({})).await;
        assert_ok(&empty);
        assert_eq!(empty["result"]["worktrees"], json!([]));
        server.shutdown();
        server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_repository_scope_reads_git_worktrees_on_the_server() {
    let work = Work::new();
    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let method = "workspace.files.worktrees";
    assert!(client.features.as_array().unwrap().contains(&json!(method)));

    let one = client.rpc(method, json!({"cwd": work.repo})).await;
    assert_eq!(one["result"], json!([work.repo]), "{one}");
    let sibling = work.tree("linked checkout").join("packages/a");
    let several = client.rpc(method, json!({"cwd": sibling})).await;
    assert_eq!(
        several["result"],
        json!([sibling, work.repo.join("packages/a")]),
        "{several}"
    );
    let outside = client.rpc(method, json!({"cwd": work.home})).await;
    assert_eq!(outside["result"], json!([]), "{outside}");
    let invalid = client.rpc(method, json!({"cwd": "relative"})).await;
    assert_eq!(
        invalid["error"]["data"]["appError"], "invalid_params",
        "{invalid}"
    );

    let bare = work.home.join("bare");
    git(
        &work.home,
        &[
            "clone",
            "-q",
            "--bare",
            work.repo.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    let checkout = work.home.join("checkout");
    git(
        &bare,
        &["worktree", "add", "--detach", checkout.to_str().unwrap()],
    );
    let only_checkout = client.rpc(method, json!({"cwd": checkout})).await;
    assert_eq!(
        only_checkout["result"],
        json!([checkout]),
        "{only_checkout}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

/// A home that never created a worktree has no root directory; listing and
/// pruning there answer an empty set instead of a storage failure.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn managed_worktree_listing_and_pruning_on_a_fresh_home_are_empty() {
    let work = Work::new();
    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let listed = client.rpc("worktree.list", json!({})).await;
    assert_ok(&listed);
    assert_eq!(listed["result"]["worktrees"], json!([]));
    let pruned = client
        .rpc("worktree.prune", json!({"keep": 1, "apply": false}))
        .await;
    assert_ok(&pruned);
    assert_eq!(pruned["result"]["candidates"], json!([]));
    server.shutdown();
    server.join().await.unwrap();
}

/// A task directory swapped for a symlink must not let a recorded removal
/// reach outside the managed root.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_swapped_task_directory_symlink_cannot_escape_the_managed_root() {
    let work = Work::new();
    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("session.create", json!({"cwd": work.repo, "worktree": {}}))
        .await;
    assert_ok(&created);
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let task_id = created["result"]["worktree"]["taskId"]
        .as_str()
        .unwrap()
        .to_owned();
    let root = PathBuf::from(created["result"]["worktree"]["root"].as_str().unwrap());
    assert_ok(
        &client
            .rpc("session.delete", json!({"sessionId": session_id}))
            .await,
    );
    let outside = work.home.join("outside");
    std::fs::create_dir_all(outside.join("repo")).unwrap();
    std::fs::write(outside.join("repo/secret.txt"), "secret").unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    let task = root.parent().unwrap().to_path_buf();
    std::fs::remove_dir_all(&task).unwrap();
    std::os::unix::fs::symlink(&outside, &task).unwrap();
    let removed = client
        .rpc("worktree.remove", json!({"taskId": task_id, "force": true}))
        .await;
    assert!(removed.get("error").is_some(), "{removed}");
    assert_eq!(
        std::fs::read_to_string(outside.join("repo/secret.txt")).unwrap(),
        "secret"
    );
    server.shutdown();
    server.join().await.unwrap();
}

fn unregistered_task(work: &Work, task_id: &str) -> PathBuf {
    let task = work.home.join("worktrees").join(task_id);
    std::fs::create_dir_all(&task).unwrap();
    task
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unregistered_remove_with_an_ordinary_file_needs_force() {
    let work = Work::new();
    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let task = unregistered_task(&work, "aaaaaa");
    std::fs::write(task.join("notes.txt"), "keep").unwrap();
    let refused = client
        .rpc("worktree.remove", json!({"taskId": "aaaaaa"}))
        .await;
    assert_eq!(refused["error"]["data"]["appError"], "worktree_in_use");
    assert_eq!(
        std::fs::read_to_string(task.join("notes.txt")).unwrap(),
        "keep"
    );
    assert!(task.is_dir());
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unregistered_remove_with_force_deletes_ordinary_content() {
    let work = Work::new();
    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let task = unregistered_task(&work, "aaaaaa");
    std::fs::write(task.join("notes.txt"), "keep").unwrap();
    let removed = client
        .rpc(
            "worktree.remove",
            json!({"taskId": "aaaaaa", "force": true}),
        )
        .await;
    assert_ok(&removed);
    assert_eq!(removed["result"]["removed"], true);
    assert!(!task.exists());
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unregistered_remove_deletes_an_empty_repository_directory_without_force() {
    let work = Work::new();
    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let task = unregistered_task(&work, "aaaaaa");
    std::fs::create_dir_all(task.join("repo")).unwrap();
    let removed = client
        .rpc("worktree.remove", json!({"taskId": "aaaaaa"}))
        .await;
    assert_ok(&removed);
    assert_eq!(removed["result"]["removed"], true);
    assert!(!task.exists());
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unregistered_remove_checks_every_child_before_deleting() {
    let work = Work::new();
    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let task = unregistered_task(&work, "aaaaaa");
    std::fs::create_dir_all(task.join("empty")).unwrap();
    std::fs::write(task.join("notes.txt"), "keep").unwrap();
    let refused = client
        .rpc("worktree.remove", json!({"taskId": "aaaaaa"}))
        .await;
    assert_eq!(refused["error"]["data"]["appError"], "worktree_in_use");
    assert!(task.join("empty").is_dir());
    assert_eq!(
        std::fs::read_to_string(task.join("notes.txt")).unwrap(),
        "keep"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[cfg(unix)]
struct RestorePermissions(PathBuf);
#[cfg(unix)]
impl Drop for RestorePermissions {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
    }
}

/// A task directory that cannot be emptied must report the failure, and the
/// permissions must not outlive the test. File permissions do not bind a user
/// that bypasses them, such as root, so the test skips itself there.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unregistered_remove_reports_a_failed_deletion() {
    let work = Work::new();
    let task = unregistered_task(&work, "aaaaaa");
    std::fs::write(task.join("notes.txt"), "keep").unwrap();
    std::fs::set_permissions(&task, std::fs::Permissions::from_mode(0o500)).unwrap();
    let _restore = RestorePermissions(task.clone());
    if std::fs::write(task.join("probe"), b"").is_ok() {
        return;
    }
    std::fs::set_permissions(&task, std::fs::Permissions::from_mode(0o555)).unwrap();
    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let failed = client
        .rpc(
            "worktree.remove",
            json!({"taskId": "aaaaaa", "force": true}),
        )
        .await;
    assert_eq!(failed["error"]["data"]["appError"], "worktree_store_failed");
    assert_eq!(
        std::fs::read_to_string(task.join("notes.txt")).unwrap(),
        "keep"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unregistered_remove_refuses_a_symlink_and_keeps_its_target() {
    let work = Work::new();
    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let task = unregistered_task(&work, "aaaaaa");
    let target = work.home.join("outside");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("secret.txt"), "secret").unwrap();
    std::os::unix::fs::symlink(&target, task.join("linked")).unwrap();
    let refused = client
        .rpc("worktree.remove", json!({"taskId": "aaaaaa"}))
        .await;
    assert_eq!(refused["error"]["data"]["appError"], "worktree_in_use");
    assert!(
        task.join("linked")
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        std::fs::read_to_string(target.join("secret.txt")).unwrap(),
        "secret"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unregistered_remove_refuses_a_git_entry_even_with_force() {
    let work = Work::new();
    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let task = unregistered_task(&work, "aaaaaa");
    std::fs::write(task.join(".git"), "gitdir: elsewhere").unwrap();
    let refused = client
        .rpc(
            "worktree.remove",
            json!({"taskId": "aaaaaa", "force": true}),
        )
        .await;
    assert_eq!(refused["error"]["data"]["appError"], "worktree_in_use");
    assert!(task.join(".git").is_file());
    server.shutdown();
    server.join().await.unwrap();
}

/// A `.git` entry that is a dangling symlink still counts: the directory is
/// never deleted, with or without `--force`.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unregistered_remove_refuses_a_dangling_git_symlink_even_with_force() {
    let work = Work::new();
    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let task = unregistered_task(&work, "aaaaaa");
    std::os::unix::fs::symlink(work.home.join("missing-gitdir"), task.join(".git")).unwrap();
    let refused = client
        .rpc(
            "worktree.remove",
            json!({"taskId": "aaaaaa", "force": true}),
        )
        .await;
    assert_eq!(refused["error"]["data"]["appError"], "worktree_in_use");
    assert!(
        task.join(".git")
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink()
    );
    server.shutdown();
    server.join().await.unwrap();
}

/// A `.git` directory below a direct child is still inside the tree a forced
/// removal deletes: the removal refuses and leaves the whole tree.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unregistered_remove_refuses_a_nested_git_directory_even_with_force() {
    let work = Work::new();
    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let task = unregistered_task(&work, "aaaaaa");
    let nested = task.join("repo/a/b");
    std::fs::create_dir_all(nested.join(".git")).unwrap();
    std::fs::write(nested.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(nested.join("keep.txt"), "keep").unwrap();
    let refused = client
        .rpc(
            "worktree.remove",
            json!({"taskId": "aaaaaa", "force": true}),
        )
        .await;
    assert_eq!(refused["error"]["data"]["appError"], "worktree_in_use");
    assert_eq!(
        std::fs::read_to_string(nested.join(".git/HEAD")).unwrap(),
        "ref: refs/heads/main\n"
    );
    assert_eq!(
        std::fs::read_to_string(nested.join("keep.txt")).unwrap(),
        "keep"
    );
    server.shutdown();
    server.join().await.unwrap();
}

/// A gitdir file below a direct child is Git metadata too, even with `--force`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unregistered_remove_refuses_a_nested_gitdir_file_even_with_force() {
    let work = Work::new();
    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let task = unregistered_task(&work, "aaaaaa");
    let nested = task.join("repo/a");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(nested.join(".git"), "gitdir: elsewhere\n").unwrap();
    std::fs::write(nested.join("keep.txt"), "keep").unwrap();
    let refused = client
        .rpc(
            "worktree.remove",
            json!({"taskId": "aaaaaa", "force": true}),
        )
        .await;
    assert_eq!(refused["error"]["data"]["appError"], "worktree_in_use");
    assert_eq!(
        std::fs::read_to_string(nested.join(".git")).unwrap(),
        "gitdir: elsewhere\n"
    );
    assert_eq!(
        std::fs::read_to_string(nested.join("keep.txt")).unwrap(),
        "keep"
    );
    server.shutdown();
    server.join().await.unwrap();
}

/// A dangling `.git` symlink below a direct child still counts as Git metadata:
/// the walk does not follow it, and the removal refuses the whole tree.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unregistered_remove_refuses_a_nested_dangling_git_symlink_even_with_force() {
    let work = Work::new();
    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let task = unregistered_task(&work, "aaaaaa");
    let nested = task.join("repo/a/b");
    std::fs::create_dir_all(&nested).unwrap();
    let target = work.home.join("missing-gitdir");
    std::os::unix::fs::symlink(&target, nested.join(".git")).unwrap();
    std::fs::write(nested.join("keep.txt"), "keep").unwrap();
    let refused = client
        .rpc(
            "worktree.remove",
            json!({"taskId": "aaaaaa", "force": true}),
        )
        .await;
    assert_eq!(refused["error"]["data"]["appError"], "worktree_in_use");
    assert!(
        nested
            .join(".git")
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(std::fs::read_link(nested.join(".git")).unwrap(), target);
    assert_eq!(
        std::fs::read_to_string(nested.join("keep.txt")).unwrap(),
        "keep"
    );
    server.shutdown();
    server.join().await.unwrap();
}

/// A deep tree without Git metadata is ordinary content: `--force` removes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unregistered_remove_with_force_deletes_a_deep_tree_without_git_metadata() {
    let work = Work::new();
    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let task = unregistered_task(&work, "aaaaaa");
    let nested = task.join("repo/a/b/c");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(nested.join("notes.txt"), "delete").unwrap();
    let removed = client
        .rpc(
            "worktree.remove",
            json!({"taskId": "aaaaaa", "force": true}),
        )
        .await;
    assert_ok(&removed);
    assert_eq!(removed["result"]["removed"], true);
    assert!(!task.exists());
    server.shutdown();
    server.join().await.unwrap();
}

/// A Session whose workspace is the task directory itself keeps it, with or
/// without `--force`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unregistered_remove_refuses_a_task_directory_a_session_uses() {
    let work = Work::new();
    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let empty = unregistered_task(&work, "aaaaaa");
    std::fs::create_dir_all(empty.join("repo")).unwrap();
    assert_ok(&client.rpc("session.create", json!({"cwd": empty})).await);
    let refused = client
        .rpc("worktree.remove", json!({"taskId": "aaaaaa"}))
        .await;
    assert_eq!(refused["error"]["data"]["appError"], "worktree_in_use");
    assert!(empty.join("repo").is_dir());
    let filled = unregistered_task(&work, "bbbbbb");
    std::fs::write(filled.join("notes.txt"), "keep").unwrap();
    assert_ok(&client.rpc("session.create", json!({"cwd": filled})).await);
    let refused = client
        .rpc(
            "worktree.remove",
            json!({"taskId": "bbbbbb", "force": true}),
        )
        .await;
    assert_eq!(refused["error"]["data"]["appError"], "worktree_in_use");
    assert_eq!(
        std::fs::read_to_string(filled.join("notes.txt")).unwrap(),
        "keep"
    );
    server.shutdown();
    server.join().await.unwrap();
}

/// A Session created after the content check but before the removal keeps
/// the directory: the store re-checks under the ownership lock creation uses.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unregistered_remove_refuses_a_session_created_after_the_content_check() {
    let work = Work::new();
    let server = host(&work).await;
    let task = unregistered_task(&work, "aaaaaa");
    std::fs::create_dir_all(task.join("repo")).unwrap();
    let hold = server
        .hold_next_unregistered_removal()
        .expect("the ManagedWorktrees part exists");
    let mut remover = Client::new_version(&server, false, 3).await;
    let removal = tokio::spawn(async move {
        remover
            .rpc("worktree.remove", json!({"taskId": "aaaaaa"}))
            .await
    });
    tokio::time::timeout(Duration::from_secs(30), hold.reached.notified())
        .await
        .expect("the removal reaches the end of its content check");
    let mut creator = Client::new_version(&server, false, 3).await;
    assert_ok(&creator.rpc("session.create", json!({"cwd": task})).await);
    hold.release.notify_one();
    let refused = removal.await.unwrap();
    assert_eq!(refused["error"]["data"]["appError"], "worktree_in_use");
    assert!(task.is_dir());
    assert!(task.join("repo").is_dir());
    server.shutdown();
    server.join().await.unwrap();
}

/// A directory recorded under the task root after the content check keeps the
/// whole task directory: the store re-checks the directory records under the
/// ownership lock an association takes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unregistered_remove_refuses_a_directory_associated_after_the_content_check() {
    let work = Work::new();
    let server = host(&work).await;
    let store = server.service::<SessionStore>().unwrap();
    let task = unregistered_task(&work, "aaaaaa");
    std::fs::write(task.join("notes.txt"), "keep").unwrap();
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("session.create", json!({"cwd": work.repo}))
        .await;
    assert_ok(&created);
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let hold = server
        .hold_next_unregistered_removal()
        .expect("the ManagedWorktrees part exists");
    let mut remover = Client::new_version(&server, false, 3).await;
    let removal = tokio::spawn(async move {
        remover
            .rpc(
                "worktree.remove",
                json!({"taskId": "aaaaaa", "force": true}),
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(30), hold.reached.notified())
        .await
        .expect("the removal reaches the end of its content check");
    let sibling = task.join("repo");
    git(
        &work.repo,
        &[
            "worktree",
            "add",
            "--detach",
            "-q",
            sibling.to_str().unwrap(),
            "HEAD",
        ],
    );
    store
        .associate_worktree(
            &session_id,
            WorktreeDirectory {
                repository: work.repo.clone(),
                root: sibling.clone(),
            },
            sibling.clone(),
        )
        .await
        .unwrap();
    hold.release.notify_one();
    let refused = removal.await.unwrap();
    assert_eq!(refused["error"]["data"]["appError"], "worktree_in_use");
    assert!(task.is_dir());
    assert_eq!(
        std::fs::read_to_string(task.join("notes.txt")).unwrap(),
        "keep"
    );
    assert!(sibling.join(".git").is_file());
    server.shutdown();
    server.join().await.unwrap();
}

/// A recorded directory at or under the task root is refused before the
/// removal callback runs, even though no Session's cwd is under the task
/// directory.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unregistered_removal_refuses_a_recorded_directory_before_the_callback() {
    let work = Work::new();
    let server = host(&work).await;
    let store = server.service::<SessionStore>().unwrap();
    let task = unregistered_task(&work, "aaaaaa");
    std::fs::write(task.join("notes.txt"), "keep").unwrap();
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("session.create", json!({"cwd": work.repo}))
        .await;
    assert_ok(&created);
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let sibling = task.join("repo");
    git(
        &work.repo,
        &[
            "worktree",
            "add",
            "--detach",
            "-q",
            sibling.to_str().unwrap(),
            "HEAD",
        ],
    );
    store
        .associate_worktree(
            &session_id,
            WorktreeDirectory {
                repository: work.repo.clone(),
                root: sibling.clone(),
            },
            sibling.clone(),
        )
        .await
        .unwrap();
    let called = Arc::new(AtomicBool::new(false));
    let error = store
        .remove_unregistered_directory(task.clone(), {
            let called = called.clone();
            move |path| {
                Box::pin(async move {
                    called.store(true, Ordering::SeqCst);
                    tokio::fs::remove_dir_all(&path)
                        .await
                        .map_err(|error| AgentError::Storage(error.to_string()))
                })
            }
        })
        .await
        .expect_err("a recorded directory is refused");
    assert!(
        error.to_string().contains("recorded worktree directory"),
        "{error}"
    );
    assert!(!called.load(Ordering::SeqCst));
    assert!(task.is_dir());
    assert_eq!(
        std::fs::read_to_string(task.join("notes.txt")).unwrap(),
        "keep"
    );
    assert!(sibling.join(".git").is_file());
    server.shutdown();
    server.join().await.unwrap();
}

/// A `.git` entry that appears after the content check refuses the removal:
/// the removal re-checks the unregistered facts in its own task, after its
/// path is registered as being deleted, before it deletes anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unregistered_remove_refuses_a_git_entry_added_after_the_content_check() {
    let work = Work::new();
    let server = host(&work).await;
    let task = unregistered_task(&work, "aaaaaa");
    std::fs::write(task.join("notes.txt"), "keep").unwrap();
    let hold = server
        .hold_next_unregistered_removal()
        .expect("the ManagedWorktrees part exists");
    let mut remover = Client::new_version(&server, false, 3).await;
    let removal = tokio::spawn(async move {
        remover
            .rpc(
                "worktree.remove",
                json!({"taskId": "aaaaaa", "force": true}),
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(30), hold.reached.notified())
        .await
        .expect("the removal reaches the end of its content check");
    std::fs::write(task.join(".git"), "gitdir: elsewhere").unwrap();
    hold.release.notify_one();
    let refused = removal.await.unwrap();
    assert_eq!(refused["error"]["data"]["appError"], "worktree_in_use");
    assert_eq!(
        std::fs::read_to_string(task.join(".git")).unwrap(),
        "gitdir: elsewhere"
    );
    assert_eq!(
        std::fs::read_to_string(task.join("notes.txt")).unwrap(),
        "keep"
    );
    server.shutdown();
    server.join().await.unwrap();
}

/// A removal registers its path under the ownership lock before it deletes
/// the directory, so a creation on that path is refused without waiting;
/// after the removal the deleted workspace fails the creation's own check.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_creation_after_an_unregistered_removal_fails_its_workspace_check() {
    let work = Work::new();
    let server = host(&work).await;
    let store = server.service::<SessionStore>().unwrap();
    let task = unregistered_task(&work, "aaaaaa");
    std::fs::create_dir_all(task.join("repo")).unwrap();
    let reached = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let removal = tokio::spawn({
        let store = store.clone();
        let task = task.clone();
        let reached = reached.clone();
        let release = release.clone();
        async move {
            store
                .remove_unregistered_directory(task, move |path| {
                    Box::pin(async move {
                        reached.notify_one();
                        release.notified().await;
                        tokio::fs::remove_dir_all(&path)
                            .await
                            .map_err(|error| AgentError::Storage(error.to_string()))
                    })
                })
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(30), reached.notified())
        .await
        .expect("the removal reaches its deletion step");
    let config = SessionConfig {
        cwd: task.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let creation = tokio::spawn({
        let store = store.clone();
        async move {
            store
                .create_owned_session(
                    "fixture-session",
                    &config,
                    "fixture-agent",
                    4,
                    None,
                    SessionOrigin::Client,
                    None,
                )
                .await
        }
    });
    let refused = tokio::time::timeout(Duration::from_secs(10), creation)
        .await
        .expect("the path being removed is refused without waiting")
        .unwrap()
        .expect_err("the path being removed is refused");
    assert!(
        matches!(&refused, AgentError::InUse(message) if message.contains("is being removed")),
        "{refused:?}"
    );
    release.notify_one();
    removal.await.unwrap().unwrap();
    let after = store
        .create_owned_session(
            "fixture-session-after",
            &SessionConfig {
                cwd: task.to_string_lossy().into_owned(),
                ..Default::default()
            },
            "fixture-agent",
            4,
            None,
            SessionOrigin::Client,
            None,
        )
        .await
        .expect_err("the removed workspace fails the creation check");
    assert!(after.to_string().contains("no longer exists"), "{after}");
    assert!(!task.exists());
    assert!(!store.has_records("fixture-session").await.unwrap());
    server.shutdown();
    server.join().await.unwrap();
}

/// The store face is public to trusted plugins: a relative path or one with
/// `..` compares lexically against stored workspaces while the filesystem
/// resolves it, so the owner must refuse it before the removal runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unregistered_removal_refuses_a_path_that_is_not_absolute_and_normal() {
    let work = Work::new();
    let server = host(&work).await;
    let store = server.service::<SessionStore>().unwrap();
    let task = unregistered_task(&work, "aaaaaa");
    std::fs::write(task.join("notes.txt"), "keep").unwrap();
    for path in [
        PathBuf::from("relative/task"),
        task.join("..").join("aaaaaa"),
    ] {
        let error = store
            .remove_unregistered_directory(path, |path| {
                Box::pin(async move {
                    Err(AgentError::Storage(format!(
                        "the refused path reached removal: {}",
                        path.display()
                    )))
                })
            })
            .await
            .expect_err("a path outside the store's absolute-normal form must be refused");
        assert!(
            error
                .to_string()
                .contains("absolute without relative components"),
            "{error}"
        );
        assert_eq!(
            std::fs::read_to_string(task.join("notes.txt")).unwrap(),
            "keep"
        );
    }
    server.shutdown();
    server.join().await.unwrap();
}

/// A second removal of a path another removal reserved is refused while that
/// removal runs; it never reaches the store's own late not-found check.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unregistered_remove_refuses_a_path_another_removal_reserved() {
    let work = Work::new();
    let server = host(&work).await;
    let task = unregistered_task(&work, "aaaaaa");
    std::fs::write(task.join("notes.txt"), "keep").unwrap();
    let hold = server
        .hold_next_unregistered_removal()
        .expect("the ManagedWorktrees part exists");
    let mut parked = Client::new_version(&server, false, 3).await;
    let parked_removal = tokio::spawn(async move {
        parked
            .rpc("worktree.remove", json!({"taskId":"aaaaaa","force":true}))
            .await
    });
    tokio::time::timeout(Duration::from_secs(30), hold.reached.notified())
        .await
        .expect("the parked removal reaches the end of its content check");
    let mut second = Client::new_version(&server, false, 3).await;
    let refused = second
        .rpc("worktree.remove", json!({"taskId":"aaaaaa","force":true}))
        .await;
    assert_eq!(refused["error"]["data"]["appError"], "worktree_in_use");
    assert!(task.exists(), "the reserved removal still owns the path");
    hold.release.notify_one();
    assert_ok(&parked_removal.await.unwrap());
    assert!(!task.exists());
    server.shutdown();
    server.join().await.unwrap();
}

/// Dropping the caller of an unregistered removal stops neither the deletion
/// nor the path's registration, which ends only when the deletion returns.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_the_caller_keeps_the_removal_until_the_deletion_finishes() {
    let work = Work::new();
    let server = host(&work).await;
    let store = server.service::<SessionStore>().unwrap();
    let task = unregistered_task(&work, "aaaaaa");
    std::fs::create_dir_all(task.join("repo")).unwrap();
    let mut client = Client::new_version(&server, false, 3).await;
    let listed = client.rpc("agent.list", json!({})).await;
    assert_ok(&listed);
    let agent_id = listed["result"][0]["agentId"].as_str().unwrap().to_owned();
    let reached = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let finished = Arc::new(tokio::sync::Notify::new());
    let removal = tokio::spawn({
        let store = store.clone();
        let task = task.clone();
        let reached = reached.clone();
        let release = release.clone();
        let finished = finished.clone();
        async move {
            store
                .remove_unregistered_directory(task, move |path| {
                    Box::pin(async move {
                        reached.notify_one();
                        release.notified().await;
                        tokio::fs::remove_dir_all(&path)
                            .await
                            .map_err(|error| AgentError::Storage(error.to_string()))?;
                        finished.notify_one();
                        Ok(())
                    })
                })
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(30), reached.notified())
        .await
        .expect("the removal reaches its deletion step");
    removal.abort();
    assert!(removal.await.unwrap_err().is_cancelled());
    let config = SessionConfig {
        cwd: task.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let creation = tokio::spawn({
        let store = store.clone();
        async move {
            store
                .create_owned_session(
                    "dropped-caller-session",
                    &config,
                    &agent_id,
                    4,
                    None,
                    SessionOrigin::Client,
                    None,
                )
                .await
        }
    });
    let refused = tokio::time::timeout(Duration::from_secs(10), creation)
        .await
        .expect("the path being removed is refused after its caller is dropped")
        .unwrap()
        .expect_err("the path being removed is refused");
    assert!(
        matches!(&refused, AgentError::InUse(message) if message.contains("is being removed")),
        "{refused:?}"
    );
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(10), finished.notified())
        .await
        .expect("the deletion finishes after its caller is gone");
    assert!(!task.exists());
    server.shutdown();
    server.join().await.unwrap();
}

#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn committed_shell_completion_recovers_after_notice_failure_and_host_loss() {
    const CHILD_HOME: &str = "DIM_TEST_EXEC_RECOVERY_HOME";
    if let Some(home) = std::env::var_os(CHILD_HOME) {
        let home = PathBuf::from(home);
        let work = Work {
            repo: home.join("repo"),
            home,
        };
        let server = host(&work).await;
        let session = session(&server, &work.repo).await;
        session.idle("main").await.unwrap();
        let connection =
            rusqlite::Connection::open(work.home.join("native/dimcode.sqlite")).unwrap();
        connection.execute_batch("CREATE TRIGGER fail_exec_notice BEFORE INSERT ON timeline_events WHEN NEW.kind = 'input/message' AND EXISTS (SELECT 1 FROM timeline_events WHERE kind = 'exec/ended' AND session_id = NEW.session_id) BEGIN SELECT RAISE(ABORT, 'injected exec notice failure'); END").unwrap();
        session
            .service::<ShellSession>("main")
            .unwrap()
            .run_command(ShellCommandRequest {
                command: "echo executed >> execution-count".into(),
                context: CallContext {
                    turn_id: "fixture-turn".into(),
                    request_id: "fixture-request".into(),
                    call_id: "fixture-call".into(),
                },
                timeout_ms: 10_000,
                run_in_background: true,
            })
            .await
            .unwrap();
        let error = tokio::time::timeout(Duration::from_secs(30), session.closed())
            .await
            .unwrap()
            .unwrap_err();
        assert!(
            error.to_string().contains("injected exec notice failure"),
            "{error}"
        );
        let ready = work.home.join("ready.tmp");
        std::fs::write(&ready, session.id()).unwrap();
        std::fs::rename(ready, work.home.join("ready")).unwrap();
        std::future::pending::<()>().await;
        return;
    }

    let work = Work::new();
    let log = std::fs::File::create(work.home.join("child.log")).unwrap();
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "worktrees::committed_shell_completion_recovers_after_notice_failure_and_host_loss",
            "--nocapture",
        ])
        .env(CHILD_HOME, &work.home)
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(60), async {
        while !work.home.join("ready").exists() {
            if let Some(status) = child.try_wait().unwrap() {
                panic!(
                    "child exited {status}: {}",
                    std::fs::read_to_string(work.home.join("child.log")).unwrap()
                );
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "child did not reach the committed-end/missing-notice boundary: {}",
            std::fs::read_to_string(work.home.join("child.log")).unwrap()
        );
    });
    child.kill().await.unwrap();
    let status = child.wait().await.unwrap();
    assert!(
        !status.success(),
        "the host must exit without graceful shutdown"
    );
    let id = std::fs::read_to_string(work.home.join("ready")).unwrap();
    let connection = rusqlite::Connection::open(work.home.join("native/dimcode.sqlite")).unwrap();
    let terminals: i64 = connection
        .query_row(
            "SELECT count(*) FROM timeline_events WHERE session_id=?1 AND kind='exec/ended'",
            [&id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        terminals, 1,
        "the terminal survived before notification failed"
    );
    let pending_notices: i64 = connection.query_row(
        "SELECT count(*) FROM timeline_events WHERE session_id=?1 AND kind='input/message' AND sequence > (SELECT max(sequence) FROM timeline_events WHERE session_id=?1 AND kind='exec/ended')",
        [&id], |row| row.get(0),
    ).unwrap();
    assert_eq!(
        pending_notices, 0,
        "no post-terminal input committed before host loss"
    );
    connection
        .execute_batch("DROP TRIGGER fail_exec_notice")
        .unwrap();
    drop(connection);
    let mut notice_id = None;
    for generation in 0..2 {
        let server = host(&work).await;
        let session = server
            .agent()
            .unwrap()
            .restore_session(id.clone(), Default::default())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(30), session.idle("main"))
            .await
            .unwrap()
            .unwrap();
        let input = format!("user input after restore {generation}");
        session
            .submit(input.clone(), InputMode::Queue, "main")
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(30), session.idle("main"))
            .await
            .unwrap()
            .unwrap();
        let events = chain_events(&session, "main", ..).await.unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e.kind, EventKind::ExecStarted(_)))
                .count(),
            1
        );
        let ends = events
            .iter()
            .filter_map(|e| match &e.kind {
                EventKind::ExecEnded(data) => Some((e, data)),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(ends.len(), 1);
        assert_eq!(ends[0].1.status, dim_agent_types::ExecStatus::Completed);
        let notices = events
            .iter()
            .filter(|e| {
                matches!(e.kind, EventKind::InputMessage(_))
                    && e.tags
                        .iter()
                        .flatten()
                        .any(|tag| tag.starts_with("exec-wake-result:"))
            })
            .collect::<Vec<_>>();
        assert_eq!(
            notices.len(),
            1,
            "restore must publish exactly one missing notice"
        );
        assert!(
            notices[0]
                .tags
                .as_ref()
                .unwrap()
                .contains(&format!("exec-wake-result:{}", ends[0].0.id))
        );
        if let Some(previous) = &notice_id {
            assert_eq!(&notices[0].id, previous);
        }
        notice_id = Some(notices[0].id.clone());
        assert!(
            events.iter().any(|event| matches!(&event.kind,
                EventKind::InputConsumed(data) if data.input_id == notices[0].id
            )),
            "the recovered notice must reach the Loop's input handoff"
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(&e.kind, EventKind::Text(data) if data.delta.contains(&input))),
            "new user input must still produce model output"
        );
        assert_eq!(
            std::fs::read_to_string(work.repo.join("execution-count")).unwrap(),
            "executed\n",
            "restore must not rerun the completed command"
        );
        server.shutdown();
        server.join().await.unwrap();
    }
}

/// An unregistered removal refuses its own path, its parent and its children
/// for the whole deletion and does not hold the ownership lock while it
/// deletes, so an unrelated creation completes while the deletion runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unregistered_removal_refuses_its_path_without_holding_the_lock() {
    let work = Work::new();
    let server = host(&work).await;
    let store = server.service::<SessionStore>().unwrap();
    let task = unregistered_task(&work, "aaaaaa");
    std::fs::create_dir_all(task.join("repo")).unwrap();
    let reached = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let removal = tokio::spawn({
        let store = store.clone();
        let task = task.clone();
        let reached = reached.clone();
        let release = release.clone();
        async move {
            store
                .remove_unregistered_directory(task, move |path| {
                    Box::pin(async move {
                        reached.notify_one();
                        release.notified().await;
                        tokio::fs::remove_dir_all(&path)
                            .await
                            .map_err(|error| AgentError::Storage(error.to_string()))
                    })
                })
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(30), reached.notified())
        .await
        .expect("the removal reaches its deletion step");

    let mut client = Client::new_version(&server, false, 3).await;
    let unrelated = tokio::time::timeout(
        Duration::from_secs(10),
        client.rpc("session.create", json!({"cwd": work.repo})),
    )
    .await
    .expect("an unrelated creation does not wait for the removal");
    assert_ok(&unrelated);
    for path in [task.clone(), task.join("repo"), work.home.join("worktrees")] {
        let refused = tokio::time::timeout(
            Duration::from_secs(10),
            client.rpc("session.create", json!({"cwd": path})),
        )
        .await
        .unwrap_or_else(|_| panic!("a creation on {} waits for the removal", path.display()));
        assert!(
            refused["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("is being removed")),
            "{refused}"
        );
    }
    let repeated = tokio::time::timeout(
        Duration::from_secs(10),
        client.rpc("worktree.remove", json!({"taskId": "aaaaaa"})),
    )
    .await
    .expect("a repeated removal does not wait for the first");
    assert_eq!(repeated["error"]["data"]["appError"], "worktree_in_use");

    let created = client
        .rpc(
            "session.create",
            json!({"cwd": work.repo.join("packages/a")}),
        )
        .await;
    assert_ok(&created);
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let associated = tokio::time::timeout(
        Duration::from_secs(10),
        store.associate_worktree(
            &session_id,
            WorktreeDirectory {
                repository: work.repo.clone(),
                root: task.clone(),
            },
            task.clone(),
        ),
    )
    .await
    .expect("an association does not wait for the removal")
    .expect_err("the path being removed cannot be associated");
    assert!(
        matches!(&associated, AgentError::InUse(message) if message.contains("is being removed")),
        "{associated:?}"
    );

    release.notify_one();
    assert!(removal.await.unwrap().unwrap());
    assert!(!task.exists());
    server.shutdown();
    server.join().await.unwrap();
}

/// A recorded removal runs its Git removal outside the ownership lock: the
/// recorded root and its task directory stay refused while it runs, and an
/// unrelated creation completes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_recorded_removal_refuses_its_path_without_holding_the_lock() {
    let work = Work::new();
    let server = host(&work).await;
    let store = server.service::<SessionStore>().unwrap();
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("session.create", json!({"cwd": work.repo, "worktree": {}}))
        .await;
    assert_ok(&created);
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let task_id = created["result"]["worktree"]["taskId"]
        .as_str()
        .unwrap()
        .to_owned();
    let root = PathBuf::from(created["result"]["worktree"]["root"].as_str().unwrap());
    let repository = PathBuf::from(
        created["result"]["worktree"]["repository"]
            .as_str()
            .unwrap(),
    );
    assert_ok(
        &client
            .rpc("session.delete", json!({"sessionId": session_id}))
            .await,
    );
    let reached = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let removal = tokio::spawn({
        let store = store.clone();
        let root = root.clone();
        let reached = reached.clone();
        let release = release.clone();
        async move {
            store
                .remove_worktree(WorktreeDirectory { repository, root }, move |path| {
                    Box::pin(async move {
                        reached.notify_one();
                        release.notified().await;
                        tokio::fs::remove_dir_all(&path)
                            .await
                            .map_err(|error| AgentError::Storage(error.to_string()))
                    })
                })
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(30), reached.notified())
        .await
        .expect("the removal reaches its Git removal");

    let unrelated = tokio::time::timeout(
        Duration::from_secs(10),
        client.rpc(
            "session.create",
            json!({"cwd": work.repo.join("packages/a")}),
        ),
    )
    .await
    .expect("an unrelated creation does not wait for the removal");
    assert_ok(&unrelated);
    let parent = root.parent().unwrap().to_path_buf();
    for path in [root.clone(), parent] {
        let refused = tokio::time::timeout(
            Duration::from_secs(10),
            client.rpc("session.create", json!({"cwd": path})),
        )
        .await
        .unwrap_or_else(|_| panic!("a creation on {} waits for the removal", path.display()));
        assert!(
            refused["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("is being removed")),
            "{refused}"
        );
    }
    let repeated = client
        .rpc("worktree.remove", json!({"taskId": task_id, "force": true}))
        .await;
    assert_eq!(repeated["error"]["data"]["appError"], "worktree_in_use");

    release.notify_one();
    assert!(removal.await.unwrap().unwrap());
    assert!(!root.exists());
    server.shutdown();
    server.join().await.unwrap();
}

/// A removal that fails reports the error to its caller and keeps no
/// registration: the workspace is usable again as soon as the failure returns.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_removal_reports_the_error_and_keeps_no_registration() {
    let work = Work::new();
    let server = host(&work).await;
    let store = server.service::<SessionStore>().unwrap();
    let task = unregistered_task(&work, "aaaaaa");
    std::fs::create_dir_all(task.join("repo")).unwrap();
    let reached = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let removal = tokio::spawn({
        let store = store.clone();
        let task = task.clone();
        let reached = reached.clone();
        let release = release.clone();
        async move {
            store
                .remove_unregistered_directory(task, move |_| {
                    Box::pin(async move {
                        reached.notify_one();
                        release.notified().await;
                        Err(AgentError::Storage("the deletion failed".into()))
                    })
                })
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(30), reached.notified())
        .await
        .expect("the removal reaches its deletion step");
    let mut client = Client::new_version(&server, false, 3).await;
    let refused = tokio::time::timeout(
        Duration::from_secs(10),
        client.rpc("session.create", json!({"cwd": task})),
    )
    .await
    .expect("the path being removed is refused without waiting");
    assert!(
        refused["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("is being removed")),
        "{refused}"
    );
    release.notify_one();
    let error = removal
        .await
        .unwrap()
        .expect_err("the failed deletion reports its error");
    assert!(error.to_string().contains("the deletion failed"), "{error}");
    let created = client.rpc("session.create", json!({"cwd": task})).await;
    assert_ok(&created);
    assert!(task.join("repo").is_dir());
    server.shutdown();
    server.join().await.unwrap();
}

/// A stored configuration that names no workspace has nothing to compare, so
/// a removal elsewhere does not refuse its fork.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fork_without_a_workspace_is_not_refused_by_an_unrelated_removal() {
    let work = Work::new();
    let server = host(&work).await;
    let store = server.service::<SessionStore>().unwrap();
    let mut client = Client::new_version(&server, false, 3).await;
    let listed = client.rpc("agent.list", json!({})).await;
    assert_ok(&listed);
    let agent_id = listed["result"][0]["agentId"].as_str().unwrap().to_owned();
    let config = SessionConfig {
        cwd: work.repo.to_string_lossy().into_owned(),
        ..Default::default()
    };
    store
        .create_owned_session(
            "fork-source",
            &config,
            &agent_id,
            4,
            None,
            SessionOrigin::Client,
            None,
        )
        .await
        .unwrap();
    let task = unregistered_task(&work, "aaaaaa");
    std::fs::create_dir_all(task.join("repo")).unwrap();
    let reached = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let removal = tokio::spawn({
        let store = store.clone();
        let task = task.clone();
        let reached = reached.clone();
        let release = release.clone();
        async move {
            store
                .remove_unregistered_directory(task, move |path| {
                    Box::pin(async move {
                        reached.notify_one();
                        release.notified().await;
                        tokio::fs::remove_dir_all(&path)
                            .await
                            .map_err(|error| AgentError::Storage(error.to_string()))
                    })
                })
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(30), reached.notified())
        .await
        .expect("the removal reaches its deletion step");
    store
        .fork_session("fork-source", "fork-no-workspace", 0, r#"{"cwd":""}"#)
        .await
        .expect("a stored configuration without a workspace is not refused");
    release.notify_one();
    assert!(removal.await.unwrap().unwrap());
    assert!(store.has_records("fork-no-workspace").await.unwrap());
    server.shutdown();
    server.join().await.unwrap();
}

/// A creation that would pick the task id of a directory a removal registered
/// moves to another id instead: it never builds at, under or above the path
/// being deleted, so the removed path keeps no directory.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_creation_does_not_build_at_a_path_a_removal_is_deleting() {
    let work = Work::new();
    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("session.create", json!({"cwd": work.repo, "worktree": {}}))
        .await;
    assert_ok(&created);
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let task_id = created["result"]["worktree"]["taskId"]
        .as_str()
        .unwrap()
        .to_owned();
    let root = PathBuf::from(created["result"]["worktree"]["root"].as_str().unwrap());
    assert_ok(
        &client
            .rpc("session.delete", json!({"sessionId": session_id}))
            .await,
    );
    let hold = server
        .hold_next_worktree_removal()
        .expect("the ManagedWorktrees part exists");
    let mut remover = Client::new_version(&server, false, 3).await;
    let removing_task = task_id.clone();
    let removal = tokio::spawn(async move {
        remover
            .rpc("worktree.remove", json!({"taskId": removing_task}))
            .await
    });
    tokio::time::timeout(Duration::from_secs(30), hold.reached.notified())
        .await
        .expect("the removal reserves its path");
    assert!(
        server.prefer_next_worktree_task_id(&task_id),
        "the ManagedWorktrees part exists"
    );

    let created = tokio::time::timeout(
        Duration::from_secs(10),
        client.rpc(
            "session.create",
            json!({"cwd": work.repo, "worktree": {"branch": "reused"}}),
        ),
    )
    .await
    .expect("a creation does not wait for the removal");
    assert_ok(&created);
    let replacement = PathBuf::from(created["result"]["worktree"]["root"].as_str().unwrap());
    assert_ne!(
        replacement, root,
        "a creation must not build at the path a removal is deleting"
    );

    hold.release.notify_one();
    let removed = removal.await.unwrap();
    assert_ok(&removed);
    assert_eq!(removed["result"], json!({"removed": true}));
    assert!(!root.exists());
    server.shutdown();
    server.join().await.unwrap();
}

/// Dropping the caller of the host-face create cancels the accepted creation:
/// the path stays registered until rollback removes the checkout and branch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dropped_managed_create_caller_rolls_back_the_worktree() {
    let work = Work::new();
    let server = host(&work).await;
    assert!(
        server.prefer_next_worktree_task_id("aaaaaa"),
        "the ManagedWorktrees part exists"
    );
    let face = server
        .managed_worktrees_face()
        .expect("the managedWorktrees face exists");
    let reached = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let callback = BridgeValue::callback({
        let reached = reached.clone();
        let release = release.clone();
        move |_| {
            let reached = reached.clone();
            let release = release.clone();
            Ok(BridgeValue::future(async move {
                reached.notify_one();
                release.notified().await;
                Ok(BridgeValue::Data(json!({"result": {}})))
            }))
        }
    });
    let create = face
        .invoke(
            "create",
            BridgeValue::List(vec![json!({"source": work.repo}).into(), callback]),
        )
        .expect("the create call starts")
        .reference()
        .expect("the create call answers a future");
    let waiter = tokio::spawn(async move { create.wait_async().await });
    tokio::time::timeout(Duration::from_secs(30), reached.notified())
        .await
        .expect("the callback reaches Git-created state");
    waiter.abort();
    let _ = waiter.await;
    release.notify_one();
    let root = work.home.join("worktrees/aaaaaa/repo");
    tokio::time::timeout(Duration::from_secs(30), async {
        while root.exists() || branch_exists(&work.repo, "dim/aaaaaa") {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the dropped caller's worktree is removed");
    assert!(!branch_exists(&work.repo, "dim/aaaaaa"));
    server.shutdown();
    server.join().await.unwrap();
}

/// A callback that stays reachable deletes its Session through `discard` when
/// the caller leaves; the owner then removes the checkout and branch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dropped_caller_after_success_runs_the_callback_discard() {
    let work = Work::new();
    let server = host(&work).await;
    assert!(
        server.prefer_next_worktree_task_id("aaaaaa"),
        "the ManagedWorktrees part exists"
    );
    let store = server
        .service::<SessionStore>()
        .expect("the store service exists");
    let mut client = Client::new_version(&server, false, 3).await;
    let agents = client.rpc("agent.list", json!({})).await;
    assert_ok(&agents);
    let agent_id = agents["result"][0]["agentId"]
        .as_str()
        .expect("the default agent exists")
        .to_owned();
    let session_id = format!("handoff-{}", uuid::Uuid::new_v4().simple());
    let unrelated_id = format!("unrelated-{}", uuid::Uuid::new_v4().simple());
    let unrelated_dir = work.home.join("unrelated");
    std::fs::create_dir_all(&unrelated_dir).unwrap();
    store
        .create_owned_session(
            &unrelated_id,
            &SessionConfig {
                cwd: unrelated_dir.to_string_lossy().into_owned(),
                ..Default::default()
            },
            &agent_id,
            4,
            None,
            SessionOrigin::Client,
            None,
        )
        .await
        .expect("the unrelated Session is recorded");
    let hold = server
        .hold_next_worktree_handoff()
        .expect("the ManagedWorktrees part exists");
    let face = server
        .managed_worktrees_face()
        .expect("the managedWorktrees face exists");
    let callback = BridgeValue::callback({
        let store = store.clone();
        let session_id = session_id.clone();
        let agent_id = agent_id.clone();
        move |arguments| {
            let BridgeValue::List(mut arguments) = arguments else {
                return Err(rutis_bridge::session::Error::value(
                    "the start callback expects one worktree",
                ));
            };
            let worktree = arguments
                .remove(0)
                .json()
                .map_err(|error| rutis_bridge::session::Error::value(error.to_string()))?;
            let store = store.clone();
            let session_id = session_id.clone();
            let agent_id = agent_id.clone();
            Ok(BridgeValue::future(async move {
                record_session_under_worktree(&store, &agent_id, &session_id, &worktree).await?;
                let discard_store = store.clone();
                let discard_id = session_id.clone();
                let discard = BridgeValue::callback(move |_| {
                    let store = discard_store.clone();
                    let id = discard_id.clone();
                    Ok(BridgeValue::future(async move {
                        store.delete_session(&id).await.map_err(|error| {
                            rutis_bridge::session::Error::value(error.to_string())
                        })?;
                        Ok(BridgeValue::Data(json!({})))
                    }))
                });
                let mut fields = std::collections::BTreeMap::new();
                fields.insert(
                    "result".into(),
                    BridgeValue::Data(json!({"sessionId": session_id})),
                );
                fields.insert("discard".into(), discard);
                Ok(BridgeValue::Record(fields))
            }))
        }
    });
    let create = face
        .invoke(
            "create",
            BridgeValue::List(vec![json!({"source": work.repo}).into(), callback]),
        )
        .expect("the create call starts")
        .reference()
        .expect("the create call answers a future");
    let waiter = tokio::spawn(async move { create.wait_async().await });
    tokio::time::timeout(Duration::from_secs(30), hold.reached.notified())
        .await
        .expect("the successful callback reaches the handoff");
    waiter.abort();
    let _ = waiter.await;
    hold.release.notify_one();
    let root = work.home.join("worktrees/aaaaaa/repo");
    tokio::time::timeout(Duration::from_secs(30), async {
        while root.exists()
            || branch_exists(&work.repo, "dim/aaaaaa")
            || store.has_records(&session_id).await.unwrap_or(true)
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the discarded Session and worktree are settled");
    assert!(store.has_records(&unrelated_id).await.unwrap());
    assert!(!root.exists());
    assert!(!branch_exists(&work.repo, "dim/aaaaaa"));
    server.shutdown();
    server.join().await.unwrap();
}

/// A callback whose peer leaves before its reply keeps its Session: the owner
/// cannot know the Session id, so the Session, checkout and branch stay. Once
/// the Session is gone, the recorded worktree is removable.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_start_reply_keeps_the_callback_session_and_worktree() {
    let work = Work::new();
    let server = host(&work).await;
    assert!(
        server.prefer_next_worktree_task_id("aaaaaa"),
        "the ManagedWorktrees part exists"
    );
    let store = server
        .service::<SessionStore>()
        .expect("the store service exists");
    let mut client = Client::new_version(&server, false, 3).await;
    let agents = client.rpc("agent.list", json!({})).await;
    assert_ok(&agents);
    let agent_id = agents["result"][0]["agentId"]
        .as_str()
        .expect("the default agent exists")
        .to_owned();
    let session_id = format!("lost-reply-{}", uuid::Uuid::new_v4().simple());
    let face = server
        .managed_worktrees_face()
        .expect("the managedWorktrees face exists");
    let callback = BridgeValue::callback({
        let store = store.clone();
        let session_id = session_id.clone();
        let agent_id = agent_id.clone();
        move |arguments| {
            let BridgeValue::List(mut arguments) = arguments else {
                return Err(rutis_bridge::session::Error::value(
                    "the start callback expects one worktree",
                ));
            };
            let worktree = arguments
                .remove(0)
                .json()
                .map_err(|error| rutis_bridge::session::Error::value(error.to_string()))?;
            let store = store.clone();
            let session_id = session_id.clone();
            let agent_id = agent_id.clone();
            Ok(BridgeValue::future(async move {
                record_session_under_worktree(&store, &agent_id, &session_id, &worktree).await?;
                Err(rutis_bridge::session::Error::value(
                    "the start reply was lost",
                ))
            }))
        }
    });
    let create = face
        .invoke(
            "create",
            BridgeValue::List(vec![json!({"source": work.repo}).into(), callback]),
        )
        .expect("the create call starts")
        .reference()
        .expect("the create call answers a future");
    let reply = create.wait_async().await;
    assert!(reply.is_err(), "the lost reply reaches the caller");
    let root = work.home.join("worktrees/aaaaaa/repo");
    assert!(store.has_records(&session_id).await.unwrap());
    assert!(root.is_dir());
    assert!(branch_exists(&work.repo, "dim/aaaaaa"));
    assert!(store.delete_session(&session_id).await.unwrap());
    let removed = client
        .rpc("worktree.remove", json!({"taskId": "aaaaaa"}))
        .await;
    assert_ok(&removed);
    assert_eq!(removed["result"], json!({"removed": true}));
    assert!(!root.exists());
    server.shutdown();
    server.join().await.unwrap();
}

/// A callback whose peer leaves after a successful reply but whose discard is
/// unreachable keeps its Session and the checkout; the owner logs the failed
/// discard and stops at the occupied worktree.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unreachable_discard_keeps_the_callback_session_and_worktree() {
    let work = Work::new();
    let server = host(&work).await;
    assert!(
        server.prefer_next_worktree_task_id("aaaaaa"),
        "the ManagedWorktrees part exists"
    );
    let store = server
        .service::<SessionStore>()
        .expect("the store service exists");
    let mut client = Client::new_version(&server, false, 3).await;
    let agents = client.rpc("agent.list", json!({})).await;
    assert_ok(&agents);
    let agent_id = agents["result"][0]["agentId"]
        .as_str()
        .expect("the default agent exists")
        .to_owned();
    let session_id = format!("unreachable-{}", uuid::Uuid::new_v4().simple());
    let hold = server
        .hold_next_worktree_handoff()
        .expect("the ManagedWorktrees part exists");
    let face = server
        .managed_worktrees_face()
        .expect("the managedWorktrees face exists");
    let callback = BridgeValue::callback({
        let store = store.clone();
        let session_id = session_id.clone();
        let agent_id = agent_id.clone();
        move |arguments| {
            let BridgeValue::List(mut arguments) = arguments else {
                return Err(rutis_bridge::session::Error::value(
                    "the start callback expects one worktree",
                ));
            };
            let worktree = arguments
                .remove(0)
                .json()
                .map_err(|error| rutis_bridge::session::Error::value(error.to_string()))?;
            let store = store.clone();
            let session_id = session_id.clone();
            let agent_id = agent_id.clone();
            Ok(BridgeValue::future(async move {
                record_session_under_worktree(&store, &agent_id, &session_id, &worktree).await?;
                let discard = BridgeValue::callback(|_| {
                    Err(rutis_bridge::session::Error::value(
                        "the discard peer is disconnected",
                    ))
                });
                let mut fields = std::collections::BTreeMap::new();
                fields.insert(
                    "result".into(),
                    BridgeValue::Data(json!({"sessionId": session_id})),
                );
                fields.insert("discard".into(), discard);
                Ok(BridgeValue::Record(fields))
            }))
        }
    });
    let create = face
        .invoke(
            "create",
            BridgeValue::List(vec![json!({"source": work.repo}).into(), callback]),
        )
        .expect("the create call starts")
        .reference()
        .expect("the create call answers a future");
    let waiter = tokio::spawn(async move { create.wait_async().await });
    tokio::time::timeout(Duration::from_secs(30), hold.reached.notified())
        .await
        .expect("the successful callback reaches the handoff");
    waiter.abort();
    let _ = waiter.await;
    hold.release.notify_one();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let root = work.home.join("worktrees/aaaaaa/repo");
    assert!(store.has_records(&session_id).await.unwrap());
    assert!(root.is_dir());
    assert!(branch_exists(&work.repo, "dim/aaaaaa"));
    assert!(store.delete_session(&session_id).await.unwrap());
    let removed = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let removed = client
                .rpc("worktree.remove", json!({"taskId": "aaaaaa"}))
                .await;
            if removed["error"]["data"]["appError"] != "worktree_in_use" {
                break removed;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the worktree is removable after the Session is gone");
    assert_ok(&removed);
    assert!(!root.exists());
    server.shutdown();
    server.join().await.unwrap();
}

/// A failing host-face start returns its error only after the owner has removed
/// the checkout and the branch it created.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_managed_start_rolls_back_the_worktree() {
    let work = Work::new();
    let server = host(&work).await;
    assert!(
        server.prefer_next_worktree_task_id("aaaaaa"),
        "the ManagedWorktrees part exists"
    );
    let face = server
        .managed_worktrees_face()
        .expect("the managedWorktrees face exists");
    let callback = BridgeValue::callback(|_| {
        Err(rutis_bridge::session::Error::value(
            "injected start failure",
        ))
    });
    let create = face
        .invoke(
            "create",
            BridgeValue::List(vec![json!({"source": work.repo}).into(), callback]),
        )
        .expect("the create call starts")
        .reference()
        .expect("the create call answers a future");
    let reply = create.wait_async().await;
    assert!(reply.is_err(), "the start failure reaches the caller");
    let root = work.home.join("worktrees/aaaaaa/repo");
    assert!(!root.exists(), "the failed start leaves no checkout");
    assert!(!branch_exists(&work.repo, "dim/aaaaaa"));
    server.shutdown();
    server.join().await.unwrap();
}

/// A Git refusal is reported as the removal step's failure, not as a store
/// failure: a locked worktree passes the store's checks and `git worktree
/// remove` refuses it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removal_reports_git_failure_as_its_own_category() {
    let work = Work::new();
    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("session.create", json!({"cwd": work.repo, "worktree": {}}))
        .await;
    assert_ok(&created);
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let task_id = created["result"]["worktree"]["taskId"]
        .as_str()
        .unwrap()
        .to_owned();
    let root = PathBuf::from(created["result"]["worktree"]["root"].as_str().unwrap());
    assert_ok(
        &client
            .rpc("session.delete", json!({"sessionId": session_id}))
            .await,
    );
    git(&work.repo, &["worktree", "lock", root.to_str().unwrap()]);
    let refused = client
        .rpc("worktree.remove", json!({"taskId": task_id}))
        .await;
    assert_eq!(
        refused["error"]["data"]["appError"], "worktree_git_failed",
        "{refused}"
    );
    assert!(root.is_dir(), "the failed removal keeps the checkout");
    server.shutdown();
    server.join().await.unwrap();
}

/// A `git worktree prune` failure after the root stopped being a Git worktree
/// keeps the record and the Git failure category.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_prune_of_an_unregistered_root_keeps_the_record() {
    let work = Work::new();
    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("session.create", json!({"cwd": work.repo, "worktree": {}}))
        .await;
    assert_ok(&created);
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let task_id = created["result"]["worktree"]["taskId"]
        .as_str()
        .unwrap()
        .to_owned();
    let root = PathBuf::from(created["result"]["worktree"]["root"].as_str().unwrap());
    assert_ok(
        &client
            .rpc("session.delete", json!({"sessionId": session_id}))
            .await,
    );
    std::fs::remove_file(root.join(".git")).unwrap();
    std::fs::rename(&work.repo, work.home.join("moved-repo")).unwrap();
    let refused = client
        .rpc("worktree.remove", json!({"taskId": task_id, "force": true}))
        .await;
    assert_eq!(
        refused["error"]["data"]["appError"], "worktree_git_failed",
        "{refused}"
    );
    let listed = client.rpc("worktree.list", json!({})).await;
    assert_ok(&listed);
    let record = row(&listed["result"]["worktrees"], "taskId", &task_id);
    assert_eq!(record["gitMissing"], true, "{record}");
    server.shutdown();
    server.join().await.unwrap();
}

/// A `git worktree prune` failure on a missing root keeps the record and keeps
/// the Git failure category instead of reporting a successful removal.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_prune_keeps_the_record_and_reports_git_failure() {
    let work = Work::new();
    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("session.create", json!({"cwd": work.repo, "worktree": {}}))
        .await;
    assert_ok(&created);
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let task_id = created["result"]["worktree"]["taskId"]
        .as_str()
        .unwrap()
        .to_owned();
    let root = PathBuf::from(created["result"]["worktree"]["root"].as_str().unwrap());
    assert_ok(
        &client
            .rpc("session.delete", json!({"sessionId": session_id}))
            .await,
    );
    std::fs::remove_dir_all(&root).unwrap();
    std::fs::rename(&work.repo, work.home.join("moved-repo")).unwrap();
    let refused = client
        .rpc("worktree.remove", json!({"taskId": task_id}))
        .await;
    assert_eq!(
        refused["error"]["data"]["appError"], "worktree_git_failed",
        "{refused}"
    );
    let listed = client.rpc("worktree.list", json!({})).await;
    assert_ok(&listed);
    let record = row(&listed["result"]["worktrees"], "taskId", &task_id);
    assert_eq!(record["missing"], true, "{record}");
    server.shutdown();
    server.join().await.unwrap();
}

/// A removal of the task directory a creation is building in is refused: the
/// creation registers the directory it chose under the ownership lock before it
/// builds there and holds the registration until its Session row is written, so
/// the removal cannot delete the worktree in between.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removal_does_not_delete_a_path_a_creation_is_building() {
    let work = Work::new();
    let server = host(&work).await;
    let task = unregistered_task(&work, "aaaaaa");
    let hold = server
        .hold_next_worktree_creation()
        .expect("the ManagedWorktrees part exists");
    assert!(
        server.prefer_next_worktree_task_id("aaaaaa"),
        "the ManagedWorktrees part exists"
    );
    let mut creator = Client::new_version(&server, false, 3).await;
    let repo = work.repo.clone();
    let creation = tokio::spawn(async move {
        creator
            .rpc("session.create", json!({"cwd": repo, "worktree": {}}))
            .await
    });
    tokio::time::timeout(Duration::from_secs(30), hold.reached.notified())
        .await
        .expect("the creation checks its directory before it builds");
    let mut remover = Client::new_version(&server, false, 3).await;
    let refused = tokio::time::timeout(
        Duration::from_secs(10),
        remover.rpc("worktree.remove", json!({"taskId": "aaaaaa"})),
    )
    .await
    .expect("a removal of a path being created does not wait");
    assert_eq!(refused["error"]["data"]["appError"], "worktree_in_use");
    assert!(
        refused["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("is being created")),
        "{refused}"
    );
    hold.release.notify_one();
    let created = creation.await.unwrap();
    assert_ok(&created);
    let root = PathBuf::from(created["result"]["worktree"]["root"].as_str().unwrap());
    assert_eq!(
        root,
        task.join("repo"),
        "the creation builds where it registered"
    );
    assert!(
        root.is_dir(),
        "the creation keeps the directory it registered"
    );
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &remover
            .rpc("session.delete", json!({"sessionId": session_id}))
            .await,
    );
    let removed = tokio::time::timeout(
        Duration::from_secs(10),
        remover.rpc("worktree.remove", json!({"taskId": "aaaaaa"})),
    )
    .await
    .expect("the path is removable after its creation finishes");
    assert_ok(&removed);
    assert_eq!(removed["result"], json!({"removed": true}));
    assert!(!root.exists());
    server.shutdown();
    server.join().await.unwrap();
}

/// A creation that fails after it built its worktree still removes it: the
/// rollback ends the creation's own registration first, so the path it holds
/// does not refuse the removal the rollback needs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_creation_removes_the_worktree_it_registered() {
    let work = Work::new();
    let server = host(&work).await;
    let repo = work.repo.clone();
    git(&repo, &["rm", "--cached", "-r", "-q", "packages/b"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "drop the subtree",
        ],
    );
    assert!(
        server.prefer_next_worktree_task_id("aaaaaa"),
        "the ManagedWorktrees part exists"
    );
    let mut client = Client::new_version(&server, false, 3).await;
    let failed = tokio::time::timeout(
        Duration::from_secs(30),
        client.rpc(
            "session.create",
            json!({"cwd": repo.join("packages/b"), "worktree": {}}),
        ),
    )
    .await
    .expect("a creation that cannot map its subtree does not hang");
    assert!(
        failed["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("packages/b")),
        "{failed}"
    );
    let task = work.home.join("worktrees/aaaaaa");
    assert!(!task.exists(), "the failed creation keeps no directory");
    assert!(
        server.prefer_next_worktree_task_id("aaaaaa"),
        "the ManagedWorktrees part exists"
    );
    let created = client
        .rpc("session.create", json!({"cwd": repo, "worktree": {}}))
        .await;
    assert_ok(&created);
    assert_eq!(
        created["result"]["worktree"]["taskId"], "aaaaaa",
        "the failed creation kept neither its directory nor its branch"
    );
    server.shutdown();
    server.join().await.unwrap();
}

/// Dropping the caller of a recorded removal keeps the spawned deletion
/// running, the path refused and its record undeletable until it ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dropping_the_caller_keeps_the_removal_and_its_path_refused() {
    let work = Work::new();
    let server = host(&work).await;
    let store = server.service::<SessionStore>().unwrap();
    let task = unregistered_task(&work, "aaaaaa");
    std::fs::create_dir_all(task.join("repo")).unwrap();
    let directory = WorktreeDirectory {
        repository: work.repo.clone(),
        root: task.clone(),
    };
    let reached = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let finished = Arc::new(tokio::sync::Notify::new());
    let removal = tokio::spawn({
        let store = store.clone();
        let directory = directory.clone();
        let reached = reached.clone();
        let release = release.clone();
        let finished = finished.clone();
        async move {
            store
                .remove_worktree(directory, move |path| {
                    Box::pin(async move {
                        reached.notify_one();
                        release.notified().await;
                        tokio::fs::remove_dir_all(&path)
                            .await
                            .map_err(|error| AgentError::Storage(error.to_string()))?;
                        finished.notify_one();
                        Ok(())
                    })
                })
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(30), reached.notified())
        .await
        .expect("the removal reaches its deletion step");
    removal.abort();
    assert!(removal.await.unwrap_err().is_cancelled());
    let record = store
        .remove_worktree_directory(directory)
        .await
        .expect_err("the record of a path being removed cannot be deleted");
    assert!(
        matches!(&record, AgentError::InUse(message) if message.contains("is being removed")),
        "{record:?}"
    );
    let mut client = Client::new_version(&server, false, 3).await;
    let refused = tokio::time::timeout(
        Duration::from_secs(10),
        client.rpc("session.create", json!({"cwd": task})),
    )
    .await
    .expect("the path being removed is refused after its caller is dropped");
    assert!(
        refused["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("is being removed")),
        "{refused}"
    );
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(10), finished.notified())
        .await
        .expect("the deletion finishes after its caller is gone");
    assert!(!task.exists());
    server.shutdown();
    server.join().await.unwrap();
}

/// Two creations that reach the same task id do not share it: the one that
/// meets the other's registration of the path moves to another id, and the one
/// that registered it still builds there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_creation_moves_off_the_path_a_creation_registered() {
    let work = Work::new();
    let server = host(&work).await;
    let hold = server
        .hold_next_worktree_creation()
        .expect("the ManagedWorktrees part exists");
    assert!(
        server.prefer_next_worktree_task_id("aaaaaa"),
        "the ManagedWorktrees part exists"
    );
    let mut first_client = Client::new_version(&server, false, 3).await;
    let repo = work.repo.clone();
    let first = tokio::spawn(async move {
        first_client
            .rpc("session.create", json!({"cwd": repo, "worktree": {}}))
            .await
    });
    tokio::time::timeout(Duration::from_secs(30), hold.reached.notified())
        .await
        .expect("the first creation registers its directory before it builds");
    assert!(
        server.prefer_next_worktree_task_id("aaaaaa"),
        "the ManagedWorktrees part exists"
    );
    let mut second_client = Client::new_version(&server, false, 3).await;
    let second_repo = work.repo.clone();
    let second = tokio::spawn(async move {
        second_client
            .rpc(
                "session.create",
                json!({"cwd": second_repo, "worktree": {}}),
            )
            .await
    });
    let built = tokio::time::timeout(Duration::from_secs(30), second)
        .await
        .expect("the second creation does not wait for the first")
        .unwrap();
    assert_ok(&built);
    assert_ne!(
        built["result"]["worktree"]["taskId"], "aaaaaa",
        "the second creation does not build at the path the first registered"
    );
    hold.release.notify_one();
    let created = tokio::time::timeout(Duration::from_secs(30), first)
        .await
        .expect("the first creation builds where it registered")
        .unwrap();
    assert_ok(&created);
    let root = work.home.join("worktrees/aaaaaa/repo");
    assert_eq!(created["result"]["worktree"]["taskId"], "aaaaaa");
    assert_eq!(
        PathBuf::from(created["result"]["worktree"]["root"].as_str().unwrap()),
        root
    );
    assert!(root.is_dir());
    server.shutdown();
    server.join().await.unwrap();
}

/// A temporary lock that makes branch deletion fail keeps the branch and does
/// not change the creation's own error; checkout removal still completes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_branch_delete_keeps_the_creation_result() {
    let work = Work::new();
    let server = host(&work).await;
    let repo = work.repo.clone();
    git(&repo, &["rm", "--cached", "-r", "-q", "packages/b"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "drop the subtree",
        ],
    );
    let hold = server
        .hold_next_worktree_rollback()
        .expect("the ManagedWorktrees part exists");
    assert!(
        server.prefer_next_worktree_task_id("aaaaaa"),
        "the ManagedWorktrees part exists"
    );
    let mut client = Client::new_version(&server, false, 3).await;
    let failing_repo = repo.clone();
    let failed = tokio::spawn(async move {
        client
            .rpc(
                "session.create",
                json!({"cwd": failing_repo.join("packages/b"), "worktree": {"branch": "locked-branch"}}),
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(30), hold.reached.notified())
        .await
        .expect("the failed creation reaches its rollback");
    let lock = repo.join(".git/refs/heads/locked-branch.lock");
    std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
    std::fs::write(&lock, "").unwrap();
    hold.release.notify_one();
    let failed = failed.await.unwrap();
    assert!(
        failed["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("packages/b")),
        "{failed}"
    );
    assert!(branch_exists(&repo, "locked-branch"));
    assert!(!work.home.join("worktrees/aaaaaa").exists());
    std::fs::remove_file(&lock).unwrap();
    server.shutdown();
    server.join().await.unwrap();
}

/// A failed creation's rollback removes the worktree and the branch it built
/// even though a creation that found the path free before the failure meets it:
/// the rollback's registration of the path keeps the second creation off it
/// until the removal ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_creation_cannot_take_the_path_a_failed_creation_rolls_back() {
    let work = Work::new();
    let server = host(&work).await;
    let repo = work.repo.clone();
    git(&repo, &["rm", "--cached", "-r", "-q", "packages/b"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "drop the subtree",
        ],
    );
    let building = server
        .hold_next_worktree_creation()
        .expect("the ManagedWorktrees part exists");
    assert!(
        server.prefer_next_worktree_task_id("aaaaaa"),
        "the ManagedWorktrees part exists"
    );
    let mut failing_client = Client::new_version(&server, false, 3).await;
    let failing_cwd = repo.join("packages/b");
    let failed = tokio::spawn(async move {
        failing_client
            .rpc(
                "session.create",
                json!({"cwd": failing_cwd, "worktree": {}}),
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(30), building.reached.notified())
        .await
        .expect("the failed creation registers its directory before it builds");
    let checking = server
        .hold_next_worktree_creation_check()
        .expect("the ManagedWorktrees part exists");
    assert!(
        server.prefer_next_worktree_task_id("aaaaaa"),
        "the ManagedWorktrees part exists"
    );
    let mut second_client = Client::new_version(&server, false, 3).await;
    let second_repo = repo.clone();
    let second = tokio::spawn(async move {
        second_client
            .rpc(
                "session.create",
                json!({"cwd": second_repo, "worktree": {}}),
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(30), checking.reached.notified())
        .await
        .expect("the second creation finds the path free before it registers it");
    let rollback = server
        .hold_next_worktree_rollback()
        .expect("the ManagedWorktrees part exists");
    let registered = server
        .hold_next_worktree_creation()
        .expect("the ManagedWorktrees part exists");
    building.release.notify_one();
    tokio::time::timeout(Duration::from_secs(30), rollback.reached.notified())
        .await
        .expect("the failed creation reaches its rollback");
    checking.release.notify_one();
    tokio::time::timeout(Duration::from_secs(30), registered.reached.notified())
        .await
        .expect("the second creation registers a directory of its own");
    rollback.release.notify_one();
    let failed = tokio::time::timeout(Duration::from_secs(30), failed)
        .await
        .expect("the rollback finishes")
        .unwrap();
    assert!(
        failed["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("packages/b")),
        "{failed}"
    );
    let path = work.home.join("worktrees/aaaaaa/repo");
    assert!(
        !path.exists(),
        "the failed creation removes the worktree the rollback holds"
    );
    registered.release.notify_one();
    let built = tokio::time::timeout(Duration::from_secs(30), second)
        .await
        .expect("the second creation does not wait for the rollback")
        .unwrap();
    assert_ok(&built);
    assert_ne!(
        built["result"]["worktree"]["taskId"], "aaaaaa",
        "the second creation does not build at the path the rollback holds"
    );
    assert!(
        server.prefer_next_worktree_task_id("aaaaaa"),
        "the ManagedWorktrees part exists"
    );
    let mut client = Client::new_version(&server, false, 3).await;
    let reused = client
        .rpc("session.create", json!({"cwd": repo, "worktree": {}}))
        .await;
    assert_ok(&reused);
    assert_eq!(
        reused["result"]["worktree"]["taskId"], "aaaaaa",
        "the failed creation kept neither its directory nor its branch"
    );
    server.shutdown();
    server.join().await.unwrap();
}

/// The element of `rows` whose `key` names `value`.
fn row<'a>(rows: &'a Value, key: &str, value: &str) -> &'a Value {
    rows.as_array()
        .unwrap_or_else(|| panic!("not an array: {rows}"))
        .iter()
        .find(|row| row[key] == json!(value))
        .unwrap_or_else(|| panic!("no row with {key} {value}: {rows}"))
}

async fn worktree_row(client: &mut Client, task_id: &str) -> Value {
    let listed = client.rpc("worktree.list", json!({})).await;
    assert_ok(&listed);
    row(&listed["result"]["worktrees"], "taskId", task_id).clone()
}

async fn catalog_row(client: &mut Client, session_id: &str) -> Value {
    let page = client.rpc("session.catalog", json!({})).await;
    assert_ok(&page);
    row(&page["result"]["sessions"], "sessionId", session_id).clone()
}

async fn summary_row(client: &mut Client, session_id: &str) -> Value {
    let page = client.rpc("session.summaries", json!({})).await;
    assert_ok(&page);
    row(&page["result"], "sessionId", session_id).clone()
}

fn session_ids(row: &Value) -> Vec<String> {
    let mut ids: Vec<String> = row["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap().to_owned())
        .collect();
    ids.sort();
    ids
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn managed_worktree_reports_its_source_workspace_on_every_read() {
    let work = Work::new();
    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let plain = client
        .rpc("session.create", json!({"cwd": work.repo}))
        .await;
    assert_ok(&plain);
    let plain_id = plain["result"]["sessionId"].as_str().unwrap().to_owned();

    let mut cases = vec![(work.repo.clone(), work.repo.clone())];
    cases.push((work.repo.join("packages/a"), work.repo.join("packages/a")));
    #[cfg(unix)]
    {
        let link = work.home.join("source-link");
        std::os::unix::fs::symlink(work.repo.join("packages/b"), &link).unwrap();
        cases.push((link, work.repo.join("packages/b")));
    }

    let mut created = Vec::new();
    for (source, source_cwd) in cases {
        let reply = client
            .rpc("session.create", json!({"cwd": source, "worktree": {}}))
            .await;
        assert_ok(&reply);
        let session_id = reply["result"]["sessionId"].as_str().unwrap().to_owned();
        let task_id = reply["result"]["worktree"]["taskId"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            reply["result"]["worktree"]["sourceCwd"],
            json!(source_cwd),
            "{reply}"
        );
        let listed = worktree_row(&mut client, &task_id).await;
        assert_eq!(listed["sourceCwd"], json!(source_cwd), "{listed}");
        assert_eq!(listed["sessions"], json!([session_id]));
        assert_eq!(
            catalog_row(&mut client, &session_id).await["sourceCwd"],
            json!(source_cwd)
        );
        assert_eq!(
            summary_row(&mut client, &session_id).await["sourceCwd"],
            json!(source_cwd)
        );
        created.push((task_id, session_id, source_cwd));
    }

    let plain_catalog = catalog_row(&mut client, &plain_id).await;
    assert!(plain_catalog.get("sourceCwd").is_none(), "{plain_catalog}");
    let plain_summary = summary_row(&mut client, &plain_id).await;
    assert!(plain_summary.get("sourceCwd").is_none(), "{plain_summary}");

    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    for (task_id, session_id, source_cwd) in &created {
        assert_eq!(
            worktree_row(&mut client, task_id).await["sourceCwd"],
            json!(source_cwd),
            "the association and its source workspace survive a restart"
        );
        assert_ok(
            &client
                .rpc("session.attach", json!({"sessionId": session_id}))
                .await,
        );
        assert_eq!(
            catalog_row(&mut client, session_id).await["sourceCwd"],
            json!(source_cwd),
            "the field survives a restart and a reattach"
        );
        assert_ok(
            &client
                .rpc("session.detach", json!({"sessionId": session_id}))
                .await,
        );
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worktree_row_names_the_session_it_was_created_for() {
    let work = Work::new();
    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let source = work.repo.join("packages/a");
    let mut created = Vec::new();
    for _ in 0..2 {
        let reply = client
            .rpc("session.create", json!({"cwd": source, "worktree": {}}))
            .await;
        assert_ok(&reply);
        created.push((
            reply["result"]["worktree"]["taskId"]
                .as_str()
                .unwrap()
                .to_owned(),
            reply["result"]["worktree"]["root"]
                .as_str()
                .unwrap()
                .to_owned(),
            reply["result"]["sessionId"].as_str().unwrap().to_owned(),
        ));
    }
    for (task_id, _, session_id) in &created {
        assert_eq!(
            worktree_row(&mut client, task_id).await["sourceCwd"],
            json!(source),
            "one repository may own several managed worktrees"
        );
        assert_eq!(
            catalog_row(&mut client, session_id).await["sourceCwd"],
            json!(source)
        );
    }

    let (task_id, root, session_id) = created.pop().unwrap();
    std::fs::write(Path::new(&root).join("marker.txt"), "marker").unwrap();
    let shared = session(&server, &work.repo).await;
    succeeded(
        run(
            &shared,
            "read",
            json!({"path": Path::new(&root).join("marker.txt")}),
        )
        .await,
    );
    let listed = worktree_row(&mut client, &task_id).await;
    let mut expected = vec![session_id.clone(), shared.id().to_owned()];
    expected.sort();
    assert_eq!(session_ids(&listed), expected, "{listed}");
    assert_eq!(
        listed["sourceCwd"],
        json!(source),
        "a discovery association maps the worktree root, not the source workspace"
    );
    assert!(
        catalog_row(&mut client, shared.id())
            .await
            .get("sourceCwd")
            .is_none(),
        "a Session outside the managed worktree names no source workspace"
    );

    assert_ok(
        &client
            .rpc("session.delete", json!({"sessionId": session_id}))
            .await,
    );
    let listed = worktree_row(&mut client, &task_id).await;
    assert_eq!(
        session_ids(&listed),
        vec![shared.id().to_owned()],
        "{listed}"
    );
    assert!(
        listed.get("sourceCwd").is_none(),
        "without the Session it was created for, a row names no source workspace: {listed}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

/// A repository whose Git directory is a separate `.git` directory: the common
/// directory's parent is not the source workspace, so the field names the real
/// source instead of the path a derivation from the common directory would give.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_separate_git_directory_worktree_reports_the_real_source_workspace() {
    let home = PathBuf::from("/tmp").join(format!("dim-wt-separate-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    let home = home.canonicalize().unwrap();
    let repo = home.join("work");
    std::fs::create_dir_all(&repo).unwrap();
    let git_dir = home.join("backup/proj/.git");
    std::fs::create_dir_all(git_dir.parent().unwrap()).unwrap();
    git(
        &repo,
        &[
            "init",
            "-q",
            "--separate-git-dir",
            git_dir.to_str().unwrap(),
        ],
    );
    std::fs::write(repo.join("seed.txt"), "seed").unwrap();
    git(&repo, &["add", "."]);
    git(
        &repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "initial",
        ],
    );
    assert_eq!(git_dir.file_name().and_then(OsStr::to_str), Some(".git"));
    assert_ne!(git_dir.parent(), Some(repo.as_path()));
    let work = Work {
        home: home.clone(),
        repo: repo.clone(),
    };
    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("session.create", json!({"cwd": repo, "worktree": {}}))
        .await;
    assert_ok(&created);
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let task_id = created["result"]["worktree"]["taskId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        created["result"]["worktree"]["repository"],
        json!(git_dir),
        "the association records the separate Git directory"
    );
    assert_eq!(
        created["result"]["worktree"]["sourceCwd"],
        json!(repo),
        "the reply names the working tree, not the Git directory's parent"
    );
    assert_eq!(
        worktree_row(&mut client, &task_id).await["sourceCwd"],
        json!(repo)
    );
    assert_eq!(
        catalog_row(&mut client, &session_id).await["sourceCwd"],
        json!(repo)
    );
    assert_eq!(
        summary_row(&mut client, &session_id).await["sourceCwd"],
        json!(repo)
    );
    server.shutdown();
    server.join().await.unwrap();
}

/// A worktree path recorded for another repository: its row names no source
/// workspace, because only the creation association of its own repository and
/// root can establish one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reused_worktree_path_names_no_source_for_another_repository() {
    let work = Work::new();
    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("session.create", json!({"cwd": work.repo, "worktree": {}}))
        .await;
    assert_ok(&created);
    let task_id = created["result"]["worktree"]["taskId"]
        .as_str()
        .unwrap()
        .to_owned();
    let root = PathBuf::from(created["result"]["worktree"]["root"].as_str().unwrap());
    let shared = client.rpc("session.create", json!({"cwd": root})).await;
    assert_ok(&shared);
    let shared_id = shared["result"]["sessionId"].as_str().unwrap().to_owned();
    let other = work.home.join("other/repo/.git");
    std::fs::create_dir_all(&other).unwrap();
    server
        .service::<SessionStore>()
        .unwrap()
        .associate_worktree(
            &shared_id,
            WorktreeDirectory {
                repository: other.clone(),
                root: root.clone(),
            },
            root.clone(),
        )
        .await
        .unwrap();
    let listed = client.rpc("worktree.list", json!({})).await;
    assert_ok(&listed);
    let rows = listed["result"]["worktrees"].as_array().unwrap();
    let own = rows
        .iter()
        .find(|row| {
            row["taskId"] == json!(task_id) && row["repository"] == json!(work.repo.join(".git"))
        })
        .unwrap();
    assert_eq!(own["sourceCwd"], json!(work.repo));
    let reused = rows
        .iter()
        .find(|row| row["taskId"] == json!(task_id) && row["repository"] == json!(other))
        .unwrap_or_else(|| panic!("the other repository's row: {listed}"));
    assert_eq!(reused["sessions"], json!([shared_id]), "{reused}");
    assert!(
        reused.get("sourceCwd").is_none(),
        "a row only inherits a source from its own repository's creation: {reused}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

/// An unavailable managed root must not fail a catalog read of ordinary
/// Sessions; it only leaves the rows unenriched.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unavailable_managed_root_leaves_catalog_rows_listed() {
    let work = Work::new();
    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let plain = client
        .rpc("session.create", json!({"cwd": work.repo}))
        .await;
    assert_ok(&plain);
    let session_id = plain["result"]["sessionId"].as_str().unwrap().to_owned();
    let root = work.home.join("worktrees");
    std::os::unix::fs::symlink("worktrees", &root).unwrap();
    let catalog = client.rpc("session.catalog", json!({})).await;
    assert_ok(&catalog);
    let entry = row(&catalog["result"]["sessions"], "sessionId", &session_id);
    assert!(entry.get("sourceCwd").is_none(), "{entry}");
    let summaries = client.rpc("session.summaries", json!({})).await;
    assert_ok(&summaries);
    let entry = row(&summaries["result"], "sessionId", &session_id);
    assert!(entry.get("sourceCwd").is_none(), "{entry}");
    server.shutdown();
    server.join().await.unwrap();
}

/// A cancelled read is answered without waiting for the managed-root lookup,
/// while an active read still falls back when that root is unavailable.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_catalog_read_does_not_wait_for_the_managed_root() {
    let work = Work::new();
    let server = host(&work).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(
        &client
            .rpc("session.create", json!({"cwd": work.repo}))
            .await,
    );
    let hold = server
        .hold_next_worktree_source()
        .expect("the ManagedWorktrees part exists");
    struct Release(std::sync::Arc<dim_app_server::WorktreeCreationHold>);
    impl Drop for Release {
        fn drop(&mut self) {
            self.0.release.notify_one();
        }
    }
    let _release = Release(hold.clone());
    let catalog = client.send("session.catalog", json!({})).await;
    tokio::time::timeout(Duration::from_secs(30), hold.reached.notified())
        .await
        .expect("the read reaches the managed-root lookup");
    assert_ok(
        &client
            .rpc("session.catalog.cancel", json!({"requestId": catalog}))
            .await,
    );
    let cancelled = client
        .response_with_timeout(catalog, Duration::from_secs(5))
        .await;
    assert_eq!(
        cancelled["error"]["data"]["appError"], "cancelled",
        "the read must not wait for the held lookup: {cancelled}"
    );
    server.shutdown();
    server.join().await.unwrap();
}
