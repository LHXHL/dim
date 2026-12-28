use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use dim_agent_capabilities::environment::{EnvironmentManifest, MountTarget, SERVICE_FILE_STORAGE};
use dim_agent_capabilities::file_storage::{
    MentionsReply, MentionsRequest, ReadReply, WorkspaceEditRequest, WorkspaceResolveReply,
    WorkspaceResolveRequest, WorkspaceToolRequest, WorkspaceWriteRequest,
};
use dim_agent_capabilities::workspace_tools::files::{
    WorkspaceReadReply, WorkspaceWriteReply, WriteBindingInput,
};
use rutis::Ctx;
use rutis::host::{CtxHost, FiberState};
use rutis_bridge::channel::{Close, Closer, PeerId};
use rutis_bridge::session::{HostDispatch, call_service, host_key};
use rutis_bridge::{LocalId, Session, pipe};
use serde_json::json;
use uuid::Uuid;

const WAIT_TIMEOUT: Duration = Duration::from_secs(15);

fn scratch_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dim-endpoint-{label}-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    std::fs::canonicalize(&dir).expect("canonicalize scratch dir")
}

struct ChildCloser {
    stdin: Arc<std::sync::Mutex<Option<std::process::ChildStdin>>>,
}

impl Closer for ChildCloser {
    fn close(&self, _: Close) {
        let _ = self.stdin.lock().unwrap().take();
    }
}

struct SharedStdin(Arc<std::sync::Mutex<Option<std::process::ChildStdin>>>);

impl std::io::Write for SharedStdin {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut guard = self.0.lock().unwrap();
        match guard.as_mut() {
            Some(stdin) => stdin.write(buf),
            None => Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "stdin closed",
            )),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let mut guard = self.0.lock().unwrap();
        match guard.as_mut() {
            Some(stdin) => stdin.flush(),
            None => Ok(()),
        }
    }
}

#[test]
fn help_flag_prints_usage_for_stdio_and_links_modes() {
    for args in [&["--help"][..], &["-h"][..], &["endpoint", "--help"][..]] {
        let output = Command::new(env!("CARGO_BIN_EXE_dim-endpoint"))
            .args(args)
            .output()
            .expect("run dim-endpoint help");
        assert!(output.status.success(), "{args:?}: {output:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        for token in [
            "--stdio",
            "--links",
            "--name",
            "--root",
            "--home",
            "--go-plugins",
            "--peer-id",
        ] {
            assert!(
                stdout.contains(token),
                "{args:?}: missing {token} in {stdout}"
            );
        }
    }
}

#[test]
fn version_flag_prints_endpoint_version() {
    let output = Command::new(env!("CARGO_BIN_EXE_dim-endpoint"))
        .arg("--version")
        .output()
        .expect("run dim-endpoint --version");
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        format!("dim-endpoint {}", env!("CARGO_PKG_VERSION"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn standalone_binary_serves_stdio_with_and_without_endpoint_subcommand() {
    for (idx, with_subcommand) in [false, true].into_iter().enumerate() {
        let dir = scratch_dir(&format!("cli-{idx}"));
        let workspace = dir.join("work");
        std::fs::create_dir_all(&workspace).unwrap();
        let workspace = std::fs::canonicalize(&workspace).unwrap();
        let sample_path = workspace.join("note.txt");
        let expected_body = format!("payload-{idx}");
        std::fs::write(&sample_path, &expected_body).unwrap();

        let target_name = format!("leaf-{idx}");
        let target = MountTarget::remote(&target_name).unwrap();

        let mut command = Command::new(env!("CARGO_BIN_EXE_dim-endpoint"));
        if with_subcommand {
            command.arg("endpoint");
        }
        let mut child = command
            .args([
                "--stdio",
                "--name",
                &target_name,
                "--root",
                &workspace.to_string_lossy(),
                "--home",
                &dir.to_string_lossy(),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn dim-endpoint");

        let stdin = child.stdin.take().expect("child stdin");
        let stdout = child.stdout.take().expect("child stdout");
        let closer_stdin = Arc::new(std::sync::Mutex::new(Some(stdin)));
        let closer = Arc::new(ChildCloser {
            stdin: closer_stdin.clone(),
        });
        let writer = SharedStdin(closer_stdin.clone());
        let channel = pipe::framed(stdout, writer, closer);

        let root = Ctx::root().expect("create host root");
        root.provide(LocalId(PeerId::new("host").unwrap())).unwrap();
        let session = root.plugin(Session::new(channel));

        let manifest_key = host_key(&target.manifest_name());
        let fs_key = host_key(&target.service_name(SERVICE_FILE_STORAGE));
        let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
        loop {
            if root.get_at::<dyn HostDispatch>(&manifest_key).is_some()
                && root.get_at::<dyn HostDispatch>(&fs_key).is_some()
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for dim-endpoint services (with_subcommand={with_subcommand})"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let manifest: EnvironmentManifest =
            call_service(&root, &target.manifest_name(), "describe", ())
                .await
                .expect("describe remote manifest");
        assert_eq!(manifest.target, target_name);
        assert_eq!(PathBuf::from(&manifest.home), dir);

        let read: ReadReply = call_service(
            &root,
            &target.service_name(SERVICE_FILE_STORAGE),
            "read",
            (json!({ "path": sample_path.to_string_lossy() }),),
        )
        .await
        .expect("read remote file via dim-endpoint");
        assert_eq!(
            String::from_utf8(read.data.unwrap().decode().unwrap()).unwrap(),
            expected_body
        );

        let fs_service = target.service_name(SERVICE_FILE_STORAGE);
        let cwd = workspace.to_string_lossy().into_owned();

        let resolved: WorkspaceResolveReply = call_service(
            &root,
            &fs_service,
            "resolve",
            (WorkspaceResolveRequest {
                path: "note.txt".into(),
                cwd: cwd.clone(),
                workspace: cwd.clone(),
                roots: Vec::new(),
                recognize: false,
                boundary: None,
            },),
        )
        .await
        .expect("resolve over dim-endpoint");
        assert!(resolved.workspace);
        assert_eq!(PathBuf::from(&resolved.path), sample_path);

        let ws_write: WorkspaceWriteReply = call_service(
            &root,
            &fs_service,
            "workspaceWrite",
            (WorkspaceWriteRequest {
                cwd: cwd.clone(),
                input: json!({ "path": "sub/hello.rs", "content": "fn main() {}\n" })
                    .as_object()
                    .unwrap()
                    .clone(),
                binding: Some(WriteBindingInput::None),
                boundary: None,
            },),
        )
        .await
        .expect("workspaceWrite over dim-endpoint");
        assert_ne!(ws_write.result.is_error, Some(true));

        let ws_read: WorkspaceReadReply = call_service(
            &root,
            &fs_service,
            "workspaceRead",
            (WorkspaceToolRequest {
                cwd: cwd.clone(),
                input: json!({ "path": "sub/hello.rs" })
                    .as_object()
                    .unwrap()
                    .clone(),
                boundary: None,
            },),
        )
        .await
        .expect("workspaceRead over dim-endpoint");
        assert!(
            serde_json::to_value(&ws_read.result)
                .unwrap()
                .get("content")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .contains("fn main()")
        );
        assert!(ws_read.binding.is_some());

        let ws_edit: WorkspaceWriteReply = call_service(
            &root,
            &fs_service,
            "edit",
            (WorkspaceEditRequest {
                cwd: cwd.clone(),
                input: json!({
                    "path": "sub/hello.rs",
                    "edits": [{ "oldText": "fn main() {}", "newText": "fn main() { println!(\"ok\"); }" }]
                })
                .as_object()
                .unwrap()
                .clone(),
                binding: ws_read.binding,
                boundary: None,
            },),
        )
        .await
        .expect("edit over dim-endpoint");
        assert_ne!(ws_edit.result.is_error, Some(true));

        let ws_glob: serde_json::Value = call_service(
            &root,
            &fs_service,
            "glob",
            (WorkspaceToolRequest {
                cwd: cwd.clone(),
                input: json!({ "pattern": "**/*.rs" }).as_object().unwrap().clone(),
                boundary: None,
            },),
        )
        .await
        .expect("glob over dim-endpoint");
        assert!(
            ws_glob["content"]
                .as_str()
                .unwrap_or("")
                .contains("hello.rs"),
            "unexpected glob reply: {ws_glob}"
        );

        let ws_grep: serde_json::Value = call_service(
            &root,
            &fs_service,
            "grep",
            (WorkspaceToolRequest {
                cwd: cwd.clone(),
                input: json!({ "pattern": "println" }).as_object().unwrap().clone(),
                boundary: None,
            },),
        )
        .await
        .expect("grep over dim-endpoint");
        assert!(
            ws_grep["content"]
                .as_str()
                .unwrap_or("")
                .contains("hello.rs"),
            "unexpected grep reply: {ws_grep}"
        );

        let ws_mentions: MentionsReply = call_service(
            &root,
            &fs_service,
            "mentions",
            (MentionsRequest {
                cwd: cwd.clone(),
                query: "hello".into(),
                limit: Some(10),
            },),
        )
        .await
        .expect("mentions over dim-endpoint");
        assert!(
            ws_mentions
                .candidates
                .iter()
                .any(|c| c.relative_path.ends_with("hello.rs"))
        );

        let outside_dir = dir.join("outside");
        std::fs::create_dir_all(&outside_dir).unwrap();
        let outside_file = outside_dir.join("outside-secret.txt");
        std::fs::write(&outside_file, "OUTSIDE_SECRET_MARKER\n").unwrap();
        let outside_path = outside_file.to_string_lossy().into_owned();

        let outside_resolve: Result<WorkspaceResolveReply, _> = call_service(
            &root,
            &fs_service,
            "resolve",
            (WorkspaceResolveRequest {
                path: outside_path.clone(),
                cwd: cwd.clone(),
                workspace: cwd.clone(),
                roots: Vec::new(),
                recognize: false,
                boundary: None,
            },),
        )
        .await;
        assert!(
            outside_resolve.is_err(),
            "resolve outside --root must fail: {outside_resolve:?}"
        );

        let outside_read: WorkspaceReadReply = call_service(
            &root,
            &fs_service,
            "workspaceRead",
            (WorkspaceToolRequest {
                cwd: cwd.clone(),
                input: json!({ "path": outside_path }).as_object().unwrap().clone(),
                boundary: None,
            },),
        )
        .await
        .expect("workspaceRead outside --root returns structured refusal");
        assert_eq!(outside_read.result.is_error, Some(true));
        let read_json = serde_json::to_value(&outside_read.result).unwrap();
        assert_eq!(
            read_json["structuredContent"]["code"], "outside_file_roots",
            "{read_json}"
        );
        assert!(
            !read_json.to_string().contains("OUTSIDE_SECRET_MARKER"),
            "{read_json}"
        );

        let outside_write: WorkspaceWriteReply = call_service(
            &root,
            &fs_service,
            "workspaceWrite",
            (WorkspaceWriteRequest {
                cwd: cwd.clone(),
                input: json!({ "path": outside_path, "content": "overwritten\n" })
                    .as_object()
                    .unwrap()
                    .clone(),
                binding: Some(WriteBindingInput::None),
                boundary: None,
            },),
        )
        .await
        .expect("workspaceWrite outside --root returns structured refusal");
        assert_eq!(outside_write.result.is_error, Some(true));
        assert_eq!(
            serde_json::to_value(&outside_write.result).unwrap()["structuredContent"]["code"],
            "outside_file_roots"
        );
        assert_eq!(
            std::fs::read_to_string(&outside_file).unwrap(),
            "OUTSIDE_SECRET_MARKER\n"
        );

        let outside_edit: WorkspaceWriteReply = call_service(
            &root,
            &fs_service,
            "edit",
            (WorkspaceEditRequest {
                cwd: cwd.clone(),
                input: json!({
                    "path": outside_path,
                    "edits": [{ "oldText": "OUTSIDE", "newText": "HACKED" }]
                })
                .as_object()
                .unwrap()
                .clone(),
                binding: None,
                boundary: None,
            },),
        )
        .await
        .expect("edit outside --root returns structured refusal");
        assert_eq!(outside_edit.result.is_error, Some(true));
        assert_eq!(
            serde_json::to_value(&outside_edit.result).unwrap()["structuredContent"]["code"],
            "outside_file_roots"
        );
        assert_eq!(
            std::fs::read_to_string(&outside_file).unwrap(),
            "OUTSIDE_SECRET_MARKER\n"
        );

        let outside_glob: serde_json::Value = call_service(
            &root,
            &fs_service,
            "glob",
            (WorkspaceToolRequest {
                cwd: cwd.clone(),
                input: json!({ "pattern": "*.txt", "path": outside_dir.to_string_lossy() })
                    .as_object()
                    .unwrap()
                    .clone(),
                boundary: None,
            },),
        )
        .await
        .expect("glob outside --root returns structured refusal");
        assert_eq!(outside_glob["isError"], true, "{outside_glob}");
        assert_eq!(
            outside_glob["structuredContent"]["code"], "outside_file_roots",
            "{outside_glob}"
        );
        assert!(
            !outside_glob.to_string().contains("outside-secret"),
            "{outside_glob}"
        );

        let outside_grep: serde_json::Value = call_service(
            &root,
            &fs_service,
            "grep",
            (WorkspaceToolRequest {
                cwd: cwd.clone(),
                input: json!({ "pattern": "OUTSIDE_SECRET_MARKER", "path": outside_dir.to_string_lossy() })
                    .as_object()
                    .unwrap()
                    .clone(),
                boundary: None,
            },),
        )
        .await
        .expect("grep outside --root returns structured refusal");
        assert_eq!(outside_grep["isError"], true, "{outside_grep}");
        assert_eq!(
            outside_grep["structuredContent"]["code"], "outside_file_roots",
            "{outside_grep}"
        );
        assert!(
            !outside_grep.to_string().contains("OUTSIDE_SECRET_MARKER"),
            "{outside_grep}"
        );

        let outside_mentions: Result<MentionsReply, _> = call_service(
            &root,
            &fs_service,
            "mentions",
            (MentionsRequest {
                cwd: outside_dir.to_string_lossy().into_owned(),
                query: "outside".into(),
                limit: Some(10),
            },),
        )
        .await;
        assert!(
            outside_mentions.is_err(),
            "mentions outside --root must fail: {outside_mentions:?}"
        );

        let widened_read: Result<WorkspaceReadReply, _> = call_service(
            &root,
            &fs_service,
            "workspaceRead",
            (WorkspaceToolRequest {
                cwd: cwd.clone(),
                input: json!({ "path": outside_path }).as_object().unwrap().clone(),
                boundary: Some(dim_agent_capabilities::file_storage::WorkspaceBoundary {
                    workspace: outside_dir.to_string_lossy().into_owned(),
                    home: outside_dir.to_string_lossy().into_owned(),
                    write_roots: Vec::new(),
                    read_only_roots: vec![outside_dir.to_string_lossy().into_owned()],
                }),
            },),
        )
        .await;
        assert!(
            widened_read.is_err(),
            "widening boundary beyond --root must be rejected: {widened_read:?}"
        );

        let outside_workspace_resolve: Result<WorkspaceResolveReply, _> = call_service(
            &root,
            &fs_service,
            "resolve",
            (WorkspaceResolveRequest {
                path: "note.txt".into(),
                cwd: cwd.clone(),
                workspace: outside_dir.to_string_lossy().into_owned(),
                roots: Vec::new(),
                recognize: false,
                boundary: None,
            },),
        )
        .await;
        assert!(
            outside_workspace_resolve.is_err(),
            "resolve with workspace outside --root must fail: {outside_workspace_resolve:?}"
        );

        let outside_roots_resolve: Result<WorkspaceResolveReply, _> = call_service(
            &root,
            &fs_service,
            "resolve",
            (WorkspaceResolveRequest {
                path: "note.txt".into(),
                cwd: cwd.clone(),
                workspace: cwd.clone(),
                roots: vec![
                    dim_agent_capabilities::file_storage::WorkspaceResolveRootInput {
                        root: outside_dir.to_string_lossy().into_owned(),
                        subtree: outside_dir.to_string_lossy().into_owned(),
                        identity: None,
                    },
                ],
                recognize: false,
                boundary: None,
            },),
        )
        .await;
        assert!(
            outside_roots_resolve.is_err(),
            "resolve with roots outside --root must fail: {outside_roots_resolve:?}"
        );

        let moved_workspace = dir.join("moved-workspace");
        std::fs::rename(&workspace, &moved_workspace).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(workspace.join("note.txt"), "DECOY_SWAPPED_ROOT").unwrap();

        let swapped_resolve: Result<WorkspaceResolveReply, _> = call_service(
            &root,
            &fs_service,
            "resolve",
            (WorkspaceResolveRequest {
                path: "note.txt".into(),
                cwd: cwd.clone(),
                workspace: cwd.clone(),
                roots: Vec::new(),
                recognize: false,
                boundary: None,
            },),
        )
        .await;
        assert!(
            swapped_resolve.is_err(),
            "replaced root directory must not acquire authorization on resolve: {swapped_resolve:?}"
        );

        let swapped_read: Result<WorkspaceReadReply, _> = call_service(
            &root,
            &fs_service,
            "workspaceRead",
            (WorkspaceToolRequest {
                cwd: cwd.clone(),
                input: json!({ "path": "note.txt" }).as_object().unwrap().clone(),
                boundary: None,
            },),
        )
        .await;
        assert!(
            swapped_read.is_err(),
            "replaced root directory must not acquire authorization on read: {swapped_read:?}"
        );

        let _ = closer_stdin.lock().unwrap().take();
        let _ = session.dispose().await;
        assert!(matches!(
            session.watch().borrow().state,
            FiberState::Disposed | FiberState::Failed
        ));

        let exit_deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
        loop {
            if let Some(status) = child.try_wait().expect("poll child exit") {
                assert!(status.success(), "dim-endpoint exited with {status}");
                break;
            }
            assert!(
                tokio::time::Instant::now() < exit_deadline,
                "dim-endpoint failed to exit after stdin EOF"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let _ = root.dispose_self();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn links_cli_validation_and_file_persistence_round_trip() {
    let dir = std::env::temp_dir().join(format!("dim-endpoint-links-cli-{}", Uuid::new_v4()));
    let workspace = dir.join("workspace");
    let go_dir = dir.join("go-plugins");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&go_dir).unwrap();

    let links_path = dir.join("links.json");
    let rows = vec![dim_endpoint::links::LinkRow {
        id: "edge-ws".into(),
        name: "go:link-websocket-listen".into(),
        config: json!({ "address": "wss://127.0.0.1:9443/rutis" }),
        enabled: true,
    }];
    dim_endpoint::links::write_links_file(&links_path, &rows).unwrap();
    assert_eq!(
        dim_endpoint::links::read_links_file(&links_path).unwrap(),
        rows
    );

    let combined = dim_endpoint::run_cli([
        "--stdio".into(),
        "--links".into(),
        links_path.to_string_lossy().into_owned(),
        "--name".into(),
        "edge".into(),
        "--root".into(),
        workspace.to_string_lossy().into_owned(),
    ]);
    assert!(
        combined
            .unwrap_err()
            .to_string()
            .contains("--stdio and --links cannot be combined")
    );

    let missing_links = dim_endpoint::run_cli([
        "--links".into(),
        dir.join("absent.json").to_string_lossy().into_owned(),
        "--go-plugins".into(),
        go_dir.to_string_lossy().into_owned(),
        "--name".into(),
        "edge".into(),
        "--root".into(),
        workspace.to_string_lossy().into_owned(),
    ]);
    assert!(
        missing_links
            .unwrap_err()
            .to_string()
            .contains("does not exist")
    );

    let missing_go_dir = dim_endpoint::run_cli([
        "--links".into(),
        links_path.to_string_lossy().into_owned(),
        "--name".into(),
        "edge".into(),
        "--root".into(),
        workspace.to_string_lossy().into_owned(),
    ]);
    assert!(
        missing_go_dir
            .unwrap_err()
            .to_string()
            .contains("--go-plugins")
    );

    let _ = std::fs::remove_dir_all(&dir);
}
