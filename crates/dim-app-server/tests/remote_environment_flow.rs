use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use dim_agent_capabilities::environment::{
    EnvManifestPlugin, EnvironmentManifest, MountTarget, MountTargetError, SERVICE_FILE_STORAGE,
    SERVICE_HOST_PLATFORM,
};
use dim_agent_capabilities::file_storage::{FileStorage, FileStoragePlugin, ReadReply};
use dim_agent_capabilities::host_platform::{HostPlatformPlugin, Os};
use dim_app_server::environment::{
    EnvironmentError, ExecutionEnvironments, ExecutionEnvironmentsPlugin,
};
use dim_app_server::{ServerConfig, serve};
use dim_endpoint::{EndpointConfig, EndpointError, mount_endpoint_plugins, run_cli, serve_channel};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, FiberState, FiberView};
use rutis_bridge::channel::PeerId;
use rutis_bridge::session::{HostDispatch, Reply, Value as SessionValue, host_key, settle};
use rutis_bridge::{LocalId, Session, memory};
use serde_json::{Value, json};
use uuid::Uuid;

const WAIT_TIMEOUT: Duration = Duration::from_secs(10);

fn scratch_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dim-remote-env-{label}-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    std::fs::canonicalize(&dir).expect("canonicalize scratch dir")
}

async fn wait_fiber_active(view: &FiberView) {
    let mut states = view.watch();
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    loop {
        let snapshot = states.borrow_and_update().clone();
        match snapshot.state {
            FiberState::Active => return,
            FiberState::Failed => panic!("fiber failed: {:?}", snapshot.error),
            FiberState::Disposed => panic!("fiber disposed unexpectedly"),
            _ => {}
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!remaining.is_zero(), "timed out waiting for fiber");
        tokio::select! {
            changed = states.changed() => {
                changed.expect("watch closed");
            }
            _ = tokio::time::sleep(remaining) => panic!("timed out waiting for fiber"),
        }
    }
}

fn kernel_root(id: &str) -> Ctx {
    let root = Ctx::root().expect("create root ctx");
    root.provide(LocalId(PeerId::new(id).expect("valid peer id")))
        .expect("provide LocalId");
    root
}

async fn spawn_remote_endpoint(
    kernel: &Ctx,
    name: &str,
    root_dir: &Path,
) -> (FiberView, tokio::task::JoinHandle<()>) {
    let (kernel_ch, remote_ch) = memory::pair();
    let config = EndpointConfig::remote(
        name,
        vec![root_dir.to_path_buf()],
        Some(root_dir.to_path_buf()),
    )
    .expect("valid endpoint config");
    let task = tokio::spawn(async move {
        serve_channel(config, remote_ch)
            .await
            .expect("remote endpoint exits cleanly");
    });
    let session = kernel.plugin(Session::new(kernel_ch));
    wait_fiber_active(&session).await;
    (session, task)
}

#[tokio::test]
async fn local_and_multiple_remote_environments_coexist_on_single_host_root() {
    let local_dir = scratch_dir("local");
    let worker_a_dir = scratch_dir("worker-a");
    let worker_b_dir = scratch_dir("worker-b");
    std::fs::write(local_dir.join("marker.txt"), "from-local").unwrap();
    std::fs::write(worker_a_dir.join("marker.txt"), "from-worker-a").unwrap();
    std::fs::write(worker_b_dir.join("marker.txt"), "from-worker-b").unwrap();

    let kernel = kernel_root("dim-kernel");
    let local_files = kernel.plugin(FileStoragePlugin::for_target(
        vec![local_dir.clone()],
        MountTarget::Local,
    ));
    wait_fiber_active(&local_files).await;
    let local_platform = kernel.plugin(HostPlatformPlugin::standalone(
        MountTarget::Local,
        Some(local_dir.clone()),
    ));
    wait_fiber_active(&local_platform).await;
    let local_manifest = kernel.plugin(EnvManifestPlugin::new(
        MountTarget::Local,
        EnvironmentManifest {
            target: MountTarget::Local.as_str().to_owned(),
            os: Os::CURRENT,
            arch: std::env::consts::ARCH.to_owned(),
            home: local_dir.to_string_lossy().into_owned(),
            roots: vec![local_dir.to_string_lossy().into_owned()],
            services: vec![SERVICE_FILE_STORAGE.into(), SERVICE_HOST_PLATFORM.into()],
        },
    ));
    wait_fiber_active(&local_manifest).await;
    let envs_view = kernel.plugin(ExecutionEnvironmentsPlugin::standalone());
    wait_fiber_active(&envs_view).await;
    let envs = kernel
        .get::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments registered");

    let target_a = MountTarget::remote("worker-a").unwrap();
    let target_b = MountTarget::remote("worker-b").unwrap();

    let (session_a, task_a) = spawn_remote_endpoint(&kernel, "worker-a", &worker_a_dir).await;
    let (session_b, task_b) = spawn_remote_endpoint(&kernel, "worker-b", &worker_b_dir).await;

    let snap_a = envs
        .wait_target(
            &target_a,
            &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
            WAIT_TIMEOUT,
        )
        .await
        .expect("worker-a mounted");
    let snap_b = envs
        .wait_target(
            &target_b,
            &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
            WAIT_TIMEOUT,
        )
        .await
        .expect("worker-b mounted");
    assert_eq!(snap_a.manifest.as_ref().unwrap().target, target_a.as_str());
    assert_eq!(snap_b.manifest.as_ref().unwrap().target, target_b.as_str());

    let list = envs.list().await;
    let targets: Vec<MountTarget> = list.iter().map(|entry| entry.target.clone()).collect();
    assert_eq!(
        targets,
        vec![MountTarget::Local, target_a.clone(), target_b.clone()]
    );

    for (target, expected_dir, expected_content) in [
        (&MountTarget::Local, &local_dir, "from-local"),
        (&target_a, &worker_a_dir, "from-worker-a"),
        (&target_b, &worker_b_dir, "from-worker-b"),
    ] {
        let root_reply: Value = envs
            .call(
                target,
                SERVICE_FILE_STORAGE,
                "rootPath",
                (json!({ "root": 0 }),),
            )
            .await
            .expect("rootPath call");
        assert_eq!(
            PathBuf::from(root_reply["path"].as_str().unwrap()),
            *expected_dir
        );

        let file_path = expected_dir.join("marker.txt");
        let read_reply: ReadReply = envs
            .call(
                target,
                SERVICE_FILE_STORAGE,
                "read",
                (json!({ "path": file_path.to_string_lossy() }),),
            )
            .await
            .expect("read call");
        let bytes = read_reply.data.expect("file bytes").decode().unwrap();
        assert_eq!(String::from_utf8(bytes).unwrap(), expected_content);

        let info: Value = envs
            .call(target, SERVICE_HOST_PLATFORM, "info", ())
            .await
            .expect("hostPlatform.info call");
        assert_eq!(PathBuf::from(info["home"].as_str().unwrap()), *expected_dir);
    }

    let created_dir = worker_a_dir.join("nested");
    envs.call::<Value>(
        &target_a,
        SERVICE_FILE_STORAGE,
        "createDirectory",
        (json!({ "path": created_dir.to_string_lossy() }),),
    )
    .await
    .expect("createDirectory on worker-a");
    let child_dir = created_dir.join("sub");
    envs.call::<Value>(
        &target_a,
        SERVICE_FILE_STORAGE,
        "createDirectory",
        (json!({ "path": child_dir.to_string_lossy() }),),
    )
    .await
    .expect("createDirectory child on worker-a");
    let listing: Value = envs
        .call(
            &target_a,
            SERVICE_FILE_STORAGE,
            "list",
            (json!({ "path": created_dir.to_string_lossy() }),),
        )
        .await
        .expect("list on worker-a");
    assert!(
        listing["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["name"] == "sub")
    );

    let platform_a = envs
        .resolve(&target_a, SERVICE_HOST_PLATFORM)
        .expect("hostPlatform@worker-a dispatch");
    let out_dir = worker_a_dir.join("cmd-out");
    std::fs::create_dir_all(&out_dir).unwrap();
    let cancel = {
        let pending = SessionValue::future(std::future::pending::<
            Result<SessionValue, rutis_bridge::session::Error>,
        >());
        SessionValue::callback(move |_| Ok(pending.clone()))
    };
    let spawn_reply = settle(
        platform_a
            .invoke(
                "spawn",
                SessionValue::List(vec![
                    json!({
                        "taskId": "remote-echo",
                        "command": "pwd",
                        "cwd": worker_a_dir.to_string_lossy(),
                        "workspace": worker_a_dir.to_string_lossy(),
                        "roots": [],
                        "outputDir": out_dir.to_string_lossy(),
                        "timeoutMs": 10000
                    })
                    .into(),
                    cancel,
                ]),
            )
            .expect("invoke spawn"),
    )
    .await
    .expect("spawn settles")
    .json()
    .expect("spawn json");
    assert_eq!(spawn_reply["taskId"], json!("remote-echo"));

    let wait_cancel = {
        let pending = SessionValue::future(std::future::pending::<
            Result<SessionValue, rutis_bridge::session::Error>,
        >());
        SessionValue::callback(move |_| Ok(pending.clone()))
    };
    let wait_reply = settle(
        platform_a
            .invoke(
                "wait",
                SessionValue::List(vec![json!({ "taskId": "remote-echo" }).into(), wait_cancel]),
            )
            .expect("invoke wait"),
    )
    .await
    .expect("wait settles")
    .json()
    .expect("wait json");
    assert_eq!(wait_reply["status"], json!("exited"));

    let output_reply: Value = envs
        .call(
            &target_a,
            SERVICE_HOST_PLATFORM,
            "output",
            (json!({ "taskId": "remote-echo", "limit": 1024 }),),
        )
        .await
        .expect("output call");
    let pwd_text = output_reply["text"].as_str().unwrap_or("").trim();
    assert_eq!(PathBuf::from(pwd_text), worker_a_dir);
    let _: Value = envs
        .call(
            &target_a,
            SERVICE_HOST_PLATFORM,
            "settle",
            (json!({ "taskId": "remote-echo" }),),
        )
        .await
        .expect("settle call");

    session_a.dispose().await.expect("dispose worker-a session");
    task_a.await.expect("worker-a task joined");
    envs.wait_removed(&target_a, WAIT_TIMEOUT)
        .await
        .expect("worker-a removed from directory");

    assert!(!envs.has_target(&target_a));
    assert!(envs.has_target(&MountTarget::Local));
    assert!(envs.has_target(&target_b));
    let missing_err = envs
        .call::<Value>(&target_a, SERVICE_HOST_PLATFORM, "info", ())
        .await
        .unwrap_err();
    assert!(matches!(
        missing_err,
        EnvironmentError::TargetNotMounted { .. }
    ));

    let still_b: Value = envs
        .call(&target_b, SERVICE_HOST_PLATFORM, "info", ())
        .await
        .expect("worker-b still callable after worker-a disconnects");
    assert_eq!(
        PathBuf::from(still_b["home"].as_str().unwrap()),
        worker_b_dir
    );

    session_b.dispose().await.expect("dispose worker-b session");
    task_b.await.expect("worker-b task joined");
    envs_view.dispose().await.unwrap();
    local_manifest.dispose().await.unwrap();
    local_platform.dispose().await.unwrap();
    local_files.dispose().await.unwrap();
    let _ = kernel.dispose_self();
    let _ = std::fs::remove_dir_all(&local_dir);
    let _ = std::fs::remove_dir_all(&worker_a_dir);
    let _ = std::fs::remove_dir_all(&worker_b_dir);
}

#[tokio::test]
async fn running_app_server_lists_local_and_mounted_remote_environments() {
    let home = scratch_dir("server-home");
    let remote_dir = scratch_dir("server-remote");
    let config = ServerConfig {
        product_home: Some(home.clone()),
        target_home: Some(home.join("rust")),
        platform_home: Some(home.clone()),
        websocket_address: Some(([127, 0, 0, 1], 0).into()),
        startup_timeout: Duration::from_secs(30),
        ..ServerConfig::default()
    };

    let builder = dim_agent_runtime::AgentBuilder::new(dim_agent_runtime::AgentConfig::default());
    let server = serve(builder, config).await.expect("start app server");
    let envs = server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments registered on server");

    envs.wait_target(
        &MountTarget::Local,
        &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
        WAIT_TIMEOUT,
    )
    .await
    .expect("local environment mounted on app server");

    let (session, task) = spawn_remote_endpoint(server.root(), "remote-box", &remote_dir).await;
    let remote_target = MountTarget::remote("remote-box").unwrap();
    envs.wait_target(
        &remote_target,
        &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
        WAIT_TIMEOUT,
    )
    .await
    .expect("remote-box mounted on app server");

    let listed = envs.list().await;
    let local_entry = listed
        .iter()
        .find(|entry| entry.target == MountTarget::Local)
        .expect("local environment listed when local execution is enabled");
    assert!(local_entry.manifest.is_some());
    assert!(
        local_entry
            .services
            .iter()
            .any(|service| service == SERVICE_FILE_STORAGE)
    );
    assert!(
        local_entry
            .services
            .iter()
            .any(|service| service == SERVICE_HOST_PLATFORM)
    );
    assert!(listed.iter().any(|entry| entry.target == remote_target));

    session.dispose().await.unwrap();
    task.await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&remote_dir);
}

#[tokio::test]
async fn disabling_local_execution_keeps_internal_storage_without_implicit_local_environment() {
    let home = scratch_dir("no-local-home");
    let remote_dir = scratch_dir("no-local-remote");
    std::fs::write(home.join("internal.txt"), "internal-ok").unwrap();

    let config = ServerConfig {
        product_home: Some(home.clone()),
        target_home: Some(home.join("rust")),
        platform_home: Some(home.clone()),
        session_execution: false,
        websocket_address: Some(([127, 0, 0, 1], 0).into()),
        startup_timeout: Duration::from_secs(30),
        ..ServerConfig::default()
    };

    let builder = dim_agent_runtime::AgentBuilder::new(dim_agent_runtime::AgentConfig::default());
    let server = serve(builder, config).await.expect("start app server");

    let storage = server
        .service::<FileStorage>()
        .expect("internal FileStorage remains available");
    let internal_read = storage
        .read(dim_agent_capabilities::file_storage::ReadRequest {
            path: home.join("internal.txt").to_string_lossy().into_owned(),
            offset: None,
            length: None,
        })
        .await
        .expect("internal file storage still works");
    let internal_bytes = internal_read.data.expect("file bytes").decode().unwrap();
    assert_eq!(String::from_utf8(internal_bytes).unwrap(), "internal-ok");

    let envs = server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments registered");
    assert!(!envs.has_target(&MountTarget::Local));
    assert!(
        envs.resolve(&MountTarget::Local, SERVICE_FILE_STORAGE)
            .is_none()
    );
    assert!(
        envs.resolve(&MountTarget::Local, SERVICE_HOST_PLATFORM)
            .is_none()
    );
    assert!(matches!(
        envs.describe(&MountTarget::Local).await,
        Err(EnvironmentError::TargetNotMounted { .. })
    ));
    assert!(
        envs.list().await.is_empty(),
        "local must not appear in environments.list when local execution is disabled"
    );

    let (session, task) = spawn_remote_endpoint(server.root(), "remote-only", &remote_dir).await;
    let remote_target = MountTarget::remote("remote-only").unwrap();
    envs.wait_target(
        &remote_target,
        &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
        WAIT_TIMEOUT,
    )
    .await
    .expect("remote environment mounts independently when local execution is disabled");

    let listed = envs.list().await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].target, remote_target);

    session.dispose().await.unwrap();
    task.await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&remote_dir);
}

#[tokio::test]
async fn remote_manifest_matches_host_platform_info_for_explicit_and_default_home() {
    let dir_explicit = scratch_dir("facts-explicit");
    let dir_default = scratch_dir("facts-default");

    let kernel = kernel_root("facts-kernel");
    let envs_view = kernel.plugin(ExecutionEnvironmentsPlugin::standalone());
    wait_fiber_active(&envs_view).await;
    let envs = kernel
        .get::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments registered");

    for (name, root_dir, explicit_home) in [
        ("box-explicit", &dir_explicit, Some(dir_explicit.clone())),
        ("box-default", &dir_default, None),
    ] {
        let (kernel_ch, remote_ch) = memory::pair();
        let config =
            EndpointConfig::remote(name, vec![root_dir.to_path_buf()], explicit_home).unwrap();
        let task = tokio::spawn(async move {
            serve_channel(config, remote_ch)
                .await
                .expect("endpoint exits cleanly");
        });
        let session = kernel.plugin(Session::new(kernel_ch));
        wait_fiber_active(&session).await;

        let target = MountTarget::remote(name).unwrap();
        let snapshot = envs
            .wait_target(
                &target,
                &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
                WAIT_TIMEOUT,
            )
            .await
            .expect("target mounted");
        let manifest = snapshot.manifest.expect("manifest present");
        let info: Value = envs
            .call(&target, SERVICE_HOST_PLATFORM, "info", ())
            .await
            .expect("hostPlatform.info");
        assert_eq!(serde_json::to_value(manifest.os).unwrap(), info["os"]);
        assert_eq!(manifest.arch, info["arch"].as_str().unwrap());
        assert_eq!(manifest.home, info["home"].as_str().unwrap());

        session.dispose().await.unwrap();
        task.await.unwrap();
        envs.wait_removed(&target, WAIT_TIMEOUT).await.unwrap();
    }

    envs_view.dispose().await.unwrap();
    let _ = kernel.dispose_self();
    let _ = std::fs::remove_dir_all(&dir_explicit);
    let _ = std::fs::remove_dir_all(&dir_default);
}

struct HangingManifestService;

impl HostDispatch for HangingManifestService {
    fn invoke(&self, method: &str, _args: SessionValue) -> Reply {
        if method == "describe" {
            return Ok(SessionValue::future(std::future::pending::<
                Result<SessionValue, rutis_bridge::session::Error>,
            >()));
        }
        Err(rutis_bridge::session::Error::Remote {
            name: "UnknownMethod".into(),
            message: method.into(),
            graph: None,
        })
    }

    fn methods(&self) -> Option<Value> {
        Some(json!({ "describe": "async" }))
    }
}

struct HangingManifestPlugin {
    target: MountTarget,
}

impl DynPlugin for HangingManifestPlugin {
    fn name(&self) -> &str {
        "HangingManifest"
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        let name = self.target.manifest_name();
        Box::pin(async move {
            ctx.provide_at(
                host_key(&name),
                Arc::new(HangingManifestService) as Arc<dyn HostDispatch>,
            )?;
            Ok(Effect::Done)
        })
    }
}

#[tokio::test]
async fn stalled_manifest_respects_wait_deadline_and_does_not_block_list() {
    let kernel = kernel_root("slow-kernel");
    let envs_view = kernel.plugin(ExecutionEnvironmentsPlugin::standalone());
    wait_fiber_active(&envs_view).await;
    let envs = kernel
        .get::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments registered");

    let fast = MountTarget::remote("fast-box").unwrap();
    let slow = MountTarget::remote("slow-box").unwrap();
    let fast_view = kernel.plugin(EnvManifestPlugin::new(
        fast.clone(),
        EnvironmentManifest {
            target: fast.as_str().to_owned(),
            os: Os::CURRENT,
            arch: "x64".to_owned(),
            home: "/home/fast".to_owned(),
            roots: vec!["/home/fast".to_owned()],
            services: vec![SERVICE_FILE_STORAGE.into()],
        },
    ));
    wait_fiber_active(&fast_view).await;
    let slow_view = kernel.plugin(HangingManifestPlugin {
        target: slow.clone(),
    });
    wait_fiber_active(&slow_view).await;

    let started = tokio::time::Instant::now();
    let wait_err = envs
        .wait_target(&slow, &[], Duration::from_millis(150))
        .await
        .expect_err("stalled describe must fail within wait_target deadline");
    assert!(matches!(wait_err, EnvironmentError::Timeout { .. }));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "wait_target must return promptly after deadline"
    );

    let list_started = tokio::time::Instant::now();
    let listed = envs.list_with_timeout(Duration::from_millis(150)).await;
    assert!(
        list_started.elapsed() < Duration::from_secs(2),
        "list must stay bounded when one endpoint stalls"
    );
    let fast_snap = listed
        .iter()
        .find(|entry| entry.target == fast)
        .expect("healthy target remains in list");
    assert_eq!(
        fast_snap.manifest.as_ref().map(|m| m.home.as_str()),
        Some("/home/fast")
    );
    let slow_snap = listed
        .iter()
        .find(|entry| entry.target == slow)
        .expect("stalled target still appears");
    assert!(slow_snap.manifest.is_none());

    slow_view.dispose().await.unwrap();
    fast_view.dispose().await.unwrap();
    envs_view.dispose().await.unwrap();
    let _ = kernel.dispose_self();
}

#[tokio::test]
async fn endpoint_config_and_mount_validate_target_names_and_isolate_unqualified_services() {
    let dir = scratch_dir("validate");
    assert!(matches!(
        MountTarget::remote("local"),
        Err(MountTargetError::ReservedLocal(_))
    ));
    assert!(matches!(
        MountTarget::remote("BadName"),
        Err(MountTargetError::InvalidCharacters(_))
    ));
    assert!(matches!(
        MountTarget::remote(""),
        Err(MountTargetError::Empty)
    ));
    assert!(matches!(
        run_cli(["--stdio".to_owned(), "--name".to_owned(), "box".to_owned()]),
        Err(EndpointError::InvalidArgs(_))
    ));

    let missing_root_status = std::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .args(["endpoint", "--stdio", "--name", "box"])
        .current_dir(&dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .expect("invoke endpoint CLI without --root");
    assert!(
        !missing_root_status.status.success(),
        "missing --root must exit non-zero before opening stdio channel"
    );
    assert!(
        missing_root_status.stdout.is_empty(),
        "missing --root must not write any protocol frame to stdout"
    );

    let root = kernel_root("ep-check");
    let config = EndpointConfig::remote("ep-check", vec![dir.clone()], Some(dir.clone())).unwrap();
    let mounted = mount_endpoint_plugins(&root, &config).await.unwrap();

    assert!(
        root.get_at::<dyn rutis_bridge::session::HostDispatch>(&rutis_bridge::session::host_key(
            SERVICE_FILE_STORAGE
        ))
        .is_none()
    );
    assert!(
        root.get_at::<dyn rutis_bridge::session::HostDispatch>(&rutis_bridge::session::host_key(
            SERVICE_HOST_PLATFORM
        ))
        .is_none()
    );
    assert!(
        root.get_at::<dyn rutis_bridge::session::HostDispatch>(&rutis_bridge::session::host_key(
            "fileStorage@ep-check"
        ))
        .is_some()
    );
    assert!(
        root.get_at::<dyn rutis_bridge::session::HostDispatch>(&rutis_bridge::session::host_key(
            "hostPlatform@ep-check"
        ))
        .is_some()
    );
    assert!(
        root.get_at::<dyn rutis_bridge::session::HostDispatch>(&rutis_bridge::session::host_key(
            "env@ep-check"
        ))
        .is_some()
    );

    mounted.dispose().await;
    let _ = root.dispose_self();
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[tokio::test]
async fn real_unix_stdio_endpoint_isolates_protocol_fds_and_cleans_up_on_eof_and_sigterm() {
    #[cfg(target_os = "linux")]
    use std::os::fd::AsRawFd;
    use std::process::{Command, Stdio};
    use std::sync::Mutex;

    struct SharedPipeCloser(Arc<Mutex<Option<std::process::ChildStdin>>>);

    impl rutis_bridge::channel::Closer for SharedPipeCloser {
        fn close(&self, _: rutis_bridge::channel::Close) {
            let _ = self.0.lock().unwrap().take();
        }
    }

    struct SharedPipeWriter {
        inner: Arc<Mutex<Option<std::process::ChildStdin>>>,
    }

    impl std::io::Write for SharedPipeWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            let mut guard = self.inner.lock().unwrap();
            let Some(stdin) = guard.as_mut() else {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "stdin closed",
                ));
            };
            stdin.write(buf)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            let mut guard = self.inner.lock().unwrap();
            if let Some(stdin) = guard.as_mut() {
                stdin.flush()?;
            }
            Ok(())
        }
    }

    fn process_alive(pid: i32) -> bool {
        // SAFETY: kill with signal 0 only checks process existence.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    for stop_by_sigterm in [false, true] {
        let label = if stop_by_sigterm { "sigterm" } else { "eof" };
        let root_a = scratch_dir(&format!("stdio-{label}-a"));
        let root_b = scratch_dir(&format!("stdio-{label}-b"));
        let out_dir = root_a.join("cmd-out");
        std::fs::create_dir_all(&out_dir).unwrap();

        let mut child = Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
            .args([
                "endpoint",
                "--stdio",
                "--name",
                "stdio-box",
                "--root",
                root_a.to_str().unwrap(),
                "--root",
                root_b.to_str().unwrap(),
                "--home",
                root_a.to_str().unwrap(),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn stdio endpoint");

        let child_pid = child.id() as i32;
        let child_stdin = child.stdin.take().unwrap();
        let child_stdout = child.stdout.take().unwrap();
        #[cfg(target_os = "linux")]
        let protocol_pipe_targets: Vec<String> =
            [child_stdin.as_raw_fd(), child_stdout.as_raw_fd()]
                .into_iter()
                .filter_map(|fd| {
                    // SAFETY: stat is zero-initialized plain C data and fd is an open pipe owned here.
                    let mut st: libc::stat = unsafe { std::mem::zeroed() };
                    // SAFETY: fd is a valid open descriptor owned by this test process.
                    (unsafe { libc::fstat(fd, &mut st) } == 0)
                        .then(|| format!("pipe:[{}]", st.st_ino))
                })
                .collect();

        let shared_stdin = Arc::new(Mutex::new(Some(child_stdin)));
        let channel = rutis_bridge::pipe::framed(
            child_stdout,
            SharedPipeWriter {
                inner: shared_stdin.clone(),
            },
            Arc::new(SharedPipeCloser(shared_stdin.clone())),
        );

        let kernel = kernel_root("stdio-kernel");
        let envs_view = kernel.plugin(ExecutionEnvironmentsPlugin::standalone());
        wait_fiber_active(&envs_view).await;
        let envs = kernel.get::<ExecutionEnvironments>().unwrap();
        let session = kernel.plugin(Session::new(channel));
        wait_fiber_active(&session).await;

        let target = MountTarget::remote("stdio-box").unwrap();
        let snap = envs
            .wait_target(
                &target,
                &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
                WAIT_TIMEOUT,
            )
            .await
            .expect("stdio-box mounted");
        let manifest = snap.manifest.expect("manifest present");
        assert_eq!(
            manifest.roots,
            vec![
                root_a.to_string_lossy().into_owned(),
                root_b.to_string_lossy().into_owned()
            ]
        );
        let root0: Value = envs
            .call(
                &target,
                SERVICE_FILE_STORAGE,
                "rootPath",
                (json!({ "root": 0 }),),
            )
            .await
            .unwrap();
        let root1: Value = envs
            .call(
                &target,
                SERVICE_FILE_STORAGE,
                "rootPath",
                (json!({ "root": 1 }),),
            )
            .await
            .unwrap();
        assert_eq!(PathBuf::from(root0["path"].as_str().unwrap()), root_a);
        assert_eq!(PathBuf::from(root1["path"].as_str().unwrap()), root_b);
        assert!(
            envs.call::<Value>(
                &target,
                SERVICE_FILE_STORAGE,
                "rootPath",
                (json!({ "root": 2 }),)
            )
            .await
            .is_err(),
            "only explicitly passed roots must be exposed"
        );

        let platform = envs.resolve(&target, SERVICE_HOST_PLATFORM).unwrap();
        if !stop_by_sigterm {
            let cancel = {
                let pending = SessionValue::future(std::future::pending::<
                    Result<SessionValue, rutis_bridge::session::Error>,
                >());
                SessionValue::callback(move |_| Ok(pending.clone()))
            };
            #[cfg(target_os = "linux")]
            let fd_check_cmd = "for p in /proc/self/fd/*; do printf '%s\\n' \"$(readlink \"$p\" 2>/dev/null)\"; done; printf 'DONE\\n'";
            #[cfg(not(target_os = "linux"))]
            let fd_check_cmd = "for p in /dev/fd/*; do b=${p##*/}; case \"$b\" in \"\"|*[!0-9]*) continue;; esac; [ \"$b\" -ge 3 ] || continue; t=$(stat -L -f '%HT' \"$p\" 2>/dev/null); if [ \"$t\" = \"Fifo File\" ]; then printf 'LEAKED:%s\\n' \"$b\"; fi; done; printf 'DONE\\n'";
            let _ = settle(
                platform
                    .invoke(
                        "spawn",
                        SessionValue::List(vec![
                            json!({
                                "taskId": "fd-audit",
                                "command": fd_check_cmd,
                                "cwd": root_a.to_string_lossy(),
                                "workspace": root_a.to_string_lossy(),
                                "roots": [],
                                "outputDir": out_dir.to_string_lossy(),
                                "timeoutMs": 10000
                            })
                            .into(),
                            cancel,
                        ]),
                    )
                    .unwrap(),
            )
            .await
            .unwrap();
            let wait_cancel = {
                let pending = SessionValue::future(std::future::pending::<
                    Result<SessionValue, rutis_bridge::session::Error>,
                >());
                SessionValue::callback(move |_| Ok(pending.clone()))
            };
            let wait_reply = settle(
                platform
                    .invoke(
                        "wait",
                        SessionValue::List(vec![
                            json!({ "taskId": "fd-audit" }).into(),
                            wait_cancel,
                        ]),
                    )
                    .unwrap(),
            )
            .await
            .unwrap()
            .json()
            .unwrap();
            assert_eq!(wait_reply["status"], json!("exited"));
            let output: Value = envs
                .call(
                    &target,
                    SERVICE_HOST_PLATFORM,
                    "output",
                    (json!({ "taskId": "fd-audit", "limit": 1024 }),),
                )
                .await
                .unwrap();
            let output_text = output["text"].as_str().unwrap_or("");
            assert!(
                output_text.contains("DONE"),
                "fd audit command should complete cleanly, got {output_text:?}"
            );
            #[cfg(target_os = "linux")]
            for forbidden in &protocol_pipe_targets {
                assert!(
                    !output_text.lines().any(|line| line.trim() == forbidden),
                    "spawned child inherited protocol pipe {forbidden}: {output_text:?}"
                );
            }
            #[cfg(not(target_os = "linux"))]
            assert!(
                !output_text.contains("LEAKED:"),
                "spawned child inherited pipe fds: {output_text:?}"
            );
            let _: Value = envs
                .call(
                    &target,
                    SERVICE_HOST_PLATFORM,
                    "settle",
                    (json!({ "taskId": "fd-audit" }),),
                )
                .await
                .unwrap();
        }

        let pid_file = root_a.join("sleeper.pid");
        let spawn_cancel = {
            let pending = SessionValue::future(std::future::pending::<
                Result<SessionValue, rutis_bridge::session::Error>,
            >());
            SessionValue::callback(move |_| Ok(pending.clone()))
        };
        let sleeper_cmd = format!(
            "printf '%s' \"$$\" > '{}' && exec sleep 60",
            pid_file.display()
        );
        let _ = settle(
            platform
                .invoke(
                    "spawn",
                    SessionValue::List(vec![
                        json!({
                            "taskId": "long-sleeper",
                            "command": sleeper_cmd,
                            "cwd": root_a.to_string_lossy(),
                            "workspace": root_a.to_string_lossy(),
                            "roots": [],
                            "outputDir": out_dir.to_string_lossy(),
                            "timeoutMs": 60000
                        })
                        .into(),
                        spawn_cancel,
                    ]),
                )
                .unwrap(),
        )
        .await
        .unwrap();

        let sleeper_pid: i32 = {
            let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
            loop {
                if let Ok(text) = std::fs::read_to_string(&pid_file)
                    && let Ok(pid) = text.trim().parse::<i32>()
                {
                    break pid;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "timed out waiting for sleeper pid file"
                );
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        };
        assert!(process_alive(sleeper_pid), "sleeper child must be running");

        if stop_by_sigterm {
            // SAFETY: child_pid is a live child process spawned above.
            assert_eq!(unsafe { libc::kill(child_pid, libc::SIGTERM) }, 0);
        } else {
            let _ = shared_stdin.lock().unwrap().take();
        }

        let exit_deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
        let status = loop {
            if let Some(status) = child.try_wait().expect("poll endpoint child") {
                break status;
            }
            assert!(
                tokio::time::Instant::now() < exit_deadline,
                "stdio endpoint did not exit cleanly on {label}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        assert!(
            status.success(),
            "stdio endpoint must exit cleanly on {label}, got {status:?}"
        );

        let reap_deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
        while process_alive(sleeper_pid) {
            assert!(
                tokio::time::Instant::now() < reap_deadline,
                "active sleeper child {sleeper_pid} leaked after {label}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let _ = session.dispose().await;
        envs_view.dispose().await.unwrap();
        let _ = kernel.dispose_self();
        let _ = std::fs::remove_dir_all(&root_a);
        let _ = std::fs::remove_dir_all(&root_b);
    }
}

#[tokio::test]
async fn files_only_target_becomes_ready_and_tracks_scale_to_zero_transitions() {
    let work_dir = scratch_dir("files-only");
    std::fs::write(work_dir.join("hello.txt"), "files-only-content").unwrap();

    let kernel = kernel_root("files-only-kernel");
    let envs_view = kernel.plugin(ExecutionEnvironmentsPlugin::standalone());
    wait_fiber_active(&envs_view).await;
    let envs = kernel
        .get::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments registered");

    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let sub = kernel
        .on::<dim_app_server::environment::EnvironmentAvailabilityChanged>(move |event, _| {
            let _ = events_tx.send((*event).clone());
            async { Ok(None) }
        })
        .expect("subscribe availability");

    let target = MountTarget::remote("files-box").unwrap();
    let files_view = kernel.plugin(FileStoragePlugin::for_target(
        vec![work_dir.clone()],
        target.clone(),
    ));
    wait_fiber_active(&files_view).await;
    let manifest_view = kernel.plugin(EnvManifestPlugin::new(
        target.clone(),
        EnvironmentManifest {
            target: target.as_str().to_owned(),
            os: Os::CURRENT,
            arch: std::env::consts::ARCH.to_owned(),
            home: work_dir.to_string_lossy().into_owned(),
            roots: vec![work_dir.to_string_lossy().into_owned()],
            services: vec![SERVICE_FILE_STORAGE.into()],
        },
    ));
    wait_fiber_active(&manifest_view).await;

    let snap = envs
        .wait_target(&target, &[SERVICE_FILE_STORAGE], WAIT_TIMEOUT)
        .await
        .expect("files-only target becomes ready without hostPlatform");
    assert!(snap.online);
    assert_eq!(snap.services, vec![SERVICE_FILE_STORAGE.to_owned()]);
    assert!(envs.is_online(&target));
    assert_eq!(
        envs.available_services(&target),
        vec![SERVICE_FILE_STORAGE.to_owned()]
    );

    let first_event = tokio::time::timeout(WAIT_TIMEOUT, events_rx.recv())
        .await
        .expect("availability event timeout")
        .expect("availability event");
    assert_eq!(first_event.target, target);
    assert!(first_event.online);
    assert_eq!(first_event.services, vec![SERVICE_FILE_STORAGE.to_owned()]);

    let read_reply: ReadReply = envs
        .call(
            &target,
            SERVICE_FILE_STORAGE,
            "read",
            (json!({ "path": work_dir.join("hello.txt").to_string_lossy() }),),
        )
        .await
        .expect("fileStorage read succeeds on files-only target");
    assert_eq!(
        String::from_utf8(read_reply.data.unwrap().decode().unwrap()).unwrap(),
        "files-only-content"
    );

    let platform_err = envs
        .call::<Value>(&target, SERVICE_HOST_PLATFORM, "info", ())
        .await
        .expect_err("hostPlatform call fails cleanly on files-only target");
    assert!(matches!(
        platform_err,
        EnvironmentError::ServiceUnavailable { ref service, .. } if service == SERVICE_HOST_PLATFORM
    ));

    let platform_view = kernel.plugin(HostPlatformPlugin::standalone(
        target.clone(),
        Some(work_dir.clone()),
    ));
    wait_fiber_active(&platform_view).await;

    let full_snap = envs
        .wait_target(
            &target,
            &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
            WAIT_TIMEOUT,
        )
        .await
        .expect("hostPlatform attaches to live files-only target");
    assert_eq!(
        full_snap.services,
        vec![
            SERVICE_FILE_STORAGE.to_owned(),
            SERVICE_HOST_PLATFORM.to_owned()
        ]
    );
    let wake_event = tokio::time::timeout(WAIT_TIMEOUT, events_rx.recv())
        .await
        .expect("wake availability event timeout")
        .expect("wake availability event");
    assert_eq!(wake_event.target, target);
    assert!(wake_event.online);
    assert_eq!(
        wake_event.services,
        vec![
            SERVICE_FILE_STORAGE.to_owned(),
            SERVICE_HOST_PLATFORM.to_owned()
        ]
    );

    platform_view.dispose().await.unwrap();
    let scaled_down = tokio::time::timeout(WAIT_TIMEOUT, events_rx.recv())
        .await
        .expect("scale-down availability event timeout")
        .expect("scale-down availability event");
    assert_eq!(scaled_down.target, target);
    assert!(scaled_down.online);
    assert_eq!(scaled_down.services, vec![SERVICE_FILE_STORAGE.to_owned()]);
    assert!(envs.is_online(&target));

    let read_after_scale_down: ReadReply = envs
        .call(
            &target,
            SERVICE_FILE_STORAGE,
            "read",
            (json!({ "path": work_dir.join("hello.txt").to_string_lossy() }),),
        )
        .await
        .expect("fileStorage read still succeeds after hostPlatform scales down");
    assert_eq!(
        String::from_utf8(read_after_scale_down.data.unwrap().decode().unwrap()).unwrap(),
        "files-only-content"
    );

    drop(sub);
    manifest_view.dispose().await.unwrap();
    files_view.dispose().await.unwrap();
    envs_view.dispose().await.unwrap();
    let _ = kernel.dispose_self();
    let _ = std::fs::remove_dir_all(&work_dir);
}
