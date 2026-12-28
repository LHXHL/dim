use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{delete, get, post};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use bytes::Bytes;
use dim_agent_capabilities::environment::{
    MountTarget, SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM,
};
use dim_agent_capabilities::file_storage::ReadReply;
use dim_agent_capabilities::host::cancelled_on;
use dim_app_server::environment::ExecutionEnvironments;
use dim_app_server::environment::e2b::{E2bConnectRequest, E2bEnvironmentError, E2bEnvironments};
use dim_app_server::environment::sandbox_settings::{
    SOURCE as SANDBOX_SOURCE, SandboxSettings, SandboxSettingsError,
};
use dim_app_server::settings::{ReadUser, ReplaceUser, Settings, SettingsScope};
use dim_app_server::{ServerConfig, serve};
use dim_endpoint::{EndpointConfig, serve_channel};
use flate2::Compression;
use flate2::write::GzEncoder;
use rutis_bridge::channel::{Close, Closer};
use rutis_bridge::pipe;
use rutis_bridge::session::{Value as SessionValue, settle};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const TEST_API_KEY: &str = "e2b_mock_key_0123456789abcdef";
const TEST_ENVD_TOKEN: &str = "envd_mock_token_abcdef";
const WAIT_TIMEOUT: Duration = Duration::from_secs(15);

fn scratch_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dim-e2b-env-{label}-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    std::fs::canonicalize(&dir).expect("canonicalize scratch dir")
}

fn connect_frame(flags: u8, payload: &[u8]) -> Bytes {
    let mut out = Vec::with_capacity(5 + payload.len());
    out.push(flags);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    Bytes::from(out)
}

fn json_response(status: StatusCode, value: Value) -> impl IntoResponse {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        serde_json::to_vec(&value).unwrap(),
    )
}

type StartedCmds = Arc<Mutex<Vec<(String, Vec<String>)>>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum MockKillMode {
    Normal,
    Always503,
    First204Then503,
    First404,
}

#[derive(Clone)]
struct MockE2bState {
    remote_dir: PathBuf,
    created: Arc<AtomicUsize>,
    killed: Arc<AtomicUsize>,
    kill_attempts: Arc<AtomicUsize>,
    live_sandboxes: Arc<Mutex<HashSet<String>>>,
    kill_mode: Arc<Mutex<MockKillMode>>,
    renewals: Arc<Mutex<Vec<u64>>>,
    uploads: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    started_cmds: StartedCmds,
    processes: Arc<Mutex<HashMap<u32, MockProc>>>,
    next_pid: Arc<AtomicUsize>,
    pause_next_start: Arc<AtomicBool>,
    start_paused: Arc<Notify>,
    resume_start: Arc<Notify>,
    pause_next_kill: Arc<AtomicBool>,
    kill_paused: Arc<Notify>,
    resume_kill: Arc<Notify>,
}

struct MockProc {
    stdin_tx: mpsc::UnboundedSender<Vec<u8>>,
    closer: Arc<dyn Closer>,
}

struct PipeRead {
    rx: std::sync::mpsc::Receiver<Vec<u8>>,
    buf: Vec<u8>,
    pos: usize,
}

impl Read for PipeRead {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.pos < self.buf.len() {
            let n = (self.buf.len() - self.pos).min(out.len());
            out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
            self.pos += n;
            return Ok(n);
        }
        match self.rx.recv() {
            Ok(chunk) if !chunk.is_empty() => {
                self.buf = chunk;
                self.pos = 0;
                self.read(out)
            }
            _ => Ok(0),
        }
    }
}

struct PipeWrite {
    tx: mpsc::UnboundedSender<Result<Bytes, std::io::Error>>,
}

impl Write for PipeWrite {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let frame = connect_frame(
            0x00,
            &serde_json::to_vec(&json!({
                "event": { "data": { "stdout": BASE64.encode(buf) } }
            }))
            .unwrap(),
        );
        self.tx
            .send(Ok(frame))
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "closed"))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct PipeCloser {
    stdin_drop: Mutex<Option<std::sync::mpsc::Sender<Vec<u8>>>>,
}

impl Closer for PipeCloser {
    fn close(&self, _: Close) {
        let _ = self.stdin_drop.lock().unwrap().take();
    }
}

async fn start_mock_e2b(remote_dir: PathBuf) -> (String, String, MockE2bState) {
    let state = MockE2bState {
        remote_dir,
        created: Arc::new(AtomicUsize::new(0)),
        killed: Arc::new(AtomicUsize::new(0)),
        kill_attempts: Arc::new(AtomicUsize::new(0)),
        live_sandboxes: Arc::new(Mutex::new(HashSet::new())),
        kill_mode: Arc::new(Mutex::new(MockKillMode::Normal)),
        renewals: Arc::new(Mutex::new(Vec::new())),
        uploads: Arc::new(Mutex::new(HashMap::new())),
        started_cmds: Arc::new(Mutex::new(Vec::new())),
        processes: Arc::new(Mutex::new(HashMap::new())),
        next_pid: Arc::new(AtomicUsize::new(200)),
        pause_next_start: Arc::new(AtomicBool::new(false)),
        start_paused: Arc::new(Notify::new()),
        resume_start: Arc::new(Notify::new()),
        pause_next_kill: Arc::new(AtomicBool::new(false)),
        kill_paused: Arc::new(Notify::new()),
        resume_kill: Arc::new(Notify::new()),
    };

    let app = Router::new()
        .route("/api/sandboxes", post(mock_create))
        .route("/api/sandboxes/{id}/timeout", post(mock_timeout))
        .route("/api/sandboxes/{id}", delete(mock_kill))
        .route("/envd/files", post(mock_upload))
        .route("/envd/process.Process/Start", post(mock_start))
        .route("/envd/process.Process/SendInput", post(mock_send_input))
        .route("/envd/process.Process/CloseStdin", post(mock_close_stdin))
        .route("/envd/process.Process/SendSignal", post(mock_send_signal))
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (
        format!("http://{addr}/api"),
        format!("http://{addr}/envd"),
        state,
    )
}

async fn mock_create(State(state): State<MockE2bState>, headers: HeaderMap) -> impl IntoResponse {
    if headers.get("x-api-key").and_then(|v| v.to_str().ok()) != Some(TEST_API_KEY) {
        return json_response(
            StatusCode::UNAUTHORIZED,
            json!({ "message": "unauthorized" }),
        )
        .into_response();
    }
    let idx = state.created.fetch_add(1, Ordering::SeqCst) + 1;
    let sandbox_id = format!("mock-sbx-{idx}");
    state
        .live_sandboxes
        .lock()
        .unwrap()
        .insert(sandbox_id.clone());
    json_response(
        StatusCode::CREATED,
        json!({
            "sandboxID": sandbox_id,
            "templateID": "base",
            "envdVersion": "0.6.0",
            "envdAccessToken": TEST_ENVD_TOKEN
        }),
    )
    .into_response()
}

async fn mock_timeout(
    State(state): State<MockE2bState>,
    Path(_id): Path<String>,
    body: Bytes,
) -> impl IntoResponse {
    if let Ok(json) = serde_json::from_slice::<Value>(&body)
        && let Some(secs) = json.get("timeout").and_then(Value::as_u64)
    {
        state.renewals.lock().unwrap().push(secs);
    }
    StatusCode::NO_CONTENT
}

async fn mock_kill(State(state): State<MockE2bState>, Path(id): Path<String>) -> impl IntoResponse {
    state.kill_attempts.fetch_add(1, Ordering::SeqCst);
    if state.pause_next_kill.swap(false, Ordering::SeqCst) {
        state.kill_paused.notify_one();
        state.resume_kill.notified().await;
    }
    let mode = {
        let mut guard = state.kill_mode.lock().unwrap();
        let current = *guard;
        if matches!(
            current,
            MockKillMode::First204Then503 | MockKillMode::First404
        ) {
            *guard = MockKillMode::Always503;
        }
        current
    };
    match mode {
        MockKillMode::Always503 => StatusCode::SERVICE_UNAVAILABLE,
        MockKillMode::First204Then503 => {
            if state.live_sandboxes.lock().unwrap().remove(&id) {
                state.killed.fetch_add(1, Ordering::SeqCst);
            }
            StatusCode::NO_CONTENT
        }
        MockKillMode::First404 => {
            state.live_sandboxes.lock().unwrap().remove(&id);
            StatusCode::NOT_FOUND
        }
        MockKillMode::Normal => {
            if state.live_sandboxes.lock().unwrap().remove(&id) {
                state.killed.fetch_add(1, Ordering::SeqCst);
                StatusCode::NO_CONTENT
            } else {
                StatusCode::NOT_FOUND
            }
        }
    }
}

async fn mock_upload(
    State(state): State<MockE2bState>,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> impl IntoResponse {
    let path = query
        .get("path")
        .cloned()
        .unwrap_or_else(|| "/tmp/dim-endpoint".into());
    state
        .uploads
        .lock()
        .unwrap()
        .insert(path.clone(), body.to_vec());
    json_response(StatusCode::OK, json!([{ "path": path }]))
}

async fn mock_start(
    State(state): State<MockE2bState>,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    if headers.get("x-access-token").and_then(|v| v.to_str().ok()) != Some(TEST_ENVD_TOKEN) {
        return json_response(
            StatusCode::UNAUTHORIZED,
            json!({ "code": "unauthenticated", "message": "bad token" }),
        )
        .into_response();
    }
    let req: Value = serde_json::from_slice(&body[5..]).unwrap();
    let cmd = req["process"]["cmd"].as_str().unwrap_or("");
    let args: Vec<String> = req["process"]["args"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let pid = state.next_pid.fetch_add(1, Ordering::SeqCst) as u32;
    if cmd == "chmod" {
        let frames = vec![
            connect_frame(
                0x00,
                &serde_json::to_vec(&json!({ "event": { "start": { "pid": pid } } })).unwrap(),
            ),
            connect_frame(
                0x00,
                &serde_json::to_vec(
                    &json!({ "event": { "end": { "exitCode": 0, "exited": true, "status": "ok" } } }),
                )
                .unwrap(),
            ),
            connect_frame(0x02, b"{}"),
        ];
        let stream =
            futures_util::stream::iter(frames.into_iter().map(Ok::<Bytes, std::io::Error>));
        return (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/connect+json")],
            Body::from_stream(stream),
        )
            .into_response();
    }

    state
        .started_cmds
        .lock()
        .unwrap()
        .push((cmd.to_owned(), args.clone()));
    let endpoint_name = args
        .windows(2)
        .find(|pair| pair[0] == "--name")
        .map(|pair| pair[1].clone())
        .unwrap_or_else(|| "e2b-box".into());

    let (stdout_tx, stdout_rx) = mpsc::unbounded_channel::<Result<Bytes, std::io::Error>>();
    let (stdin_tx, mut stdin_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let _ = stdout_tx.send(Ok(connect_frame(
        0x00,
        &serde_json::to_vec(&json!({ "event": { "start": { "pid": pid } } })).unwrap(),
    )));

    let (sync_tx, sync_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    let closer: Arc<dyn Closer> = Arc::new(PipeCloser {
        stdin_drop: Mutex::new(Some(sync_tx.clone())),
    });
    tokio::spawn(async move {
        while let Some(chunk) = stdin_rx.recv().await {
            if sync_tx.send(chunk).is_err() {
                break;
            }
        }
    });
    let channel = pipe::framed(
        PipeRead {
            rx: sync_rx,
            buf: Vec::new(),
            pos: 0,
        },
        PipeWrite {
            tx: stdout_tx.clone(),
        },
        closer.clone(),
    );
    let remote_dir = state.remote_dir.clone();
    let should_pause = state.pause_next_start.swap(false, Ordering::SeqCst);
    let start_paused = state.start_paused.clone();
    let resume_start = state.resume_start.clone();
    tokio::spawn(async move {
        if should_pause {
            let resumed = resume_start.notified();
            start_paused.notify_waiters();
            resumed.await;
        }
        let cfg = EndpointConfig::remote(endpoint_name, vec![remote_dir.clone()], Some(remote_dir))
            .unwrap();
        let _ = serve_channel(cfg, channel).await;
    });

    state
        .processes
        .lock()
        .unwrap()
        .insert(pid, MockProc { stdin_tx, closer });

    let stream = futures_util::stream::unfold(stdout_rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/connect+json")],
        Body::from_stream(stream),
    )
        .into_response()
}

async fn mock_send_input(State(state): State<MockE2bState>, body: Bytes) -> impl IntoResponse {
    let req: Value = serde_json::from_slice(&body).unwrap();
    let pid = req["process"]["pid"].as_u64().unwrap_or(0) as u32;
    let bytes = BASE64
        .decode(req["input"]["stdin"].as_str().unwrap_or(""))
        .unwrap_or_default();
    let tx = state
        .processes
        .lock()
        .unwrap()
        .get(&pid)
        .map(|proc| proc.stdin_tx.clone());
    match tx {
        Some(tx) if tx.send(bytes).is_ok() => json_response(StatusCode::OK, json!({})),
        _ => json_response(
            StatusCode::NOT_FOUND,
            json!({ "code": "not_found", "message": "gone" }),
        ),
    }
}

async fn mock_close_stdin(State(state): State<MockE2bState>, body: Bytes) -> impl IntoResponse {
    let req: Value = serde_json::from_slice(&body).unwrap();
    let pid = req["process"]["pid"].as_u64().unwrap_or(0) as u32;
    if let Some(proc) = state.processes.lock().unwrap().remove(&pid) {
        drop(proc.stdin_tx);
        proc.closer.close(Close::Done);
    }
    json_response(StatusCode::OK, json!({}))
}

async fn mock_send_signal(State(state): State<MockE2bState>, body: Bytes) -> impl IntoResponse {
    let req: Value = serde_json::from_slice(&body).unwrap();
    let pid = req["process"]["pid"].as_u64().unwrap_or(0) as u32;
    if let Some(proc) = state.processes.lock().unwrap().remove(&pid) {
        proc.closer.close(Close::Done);
    }
    json_response(StatusCode::OK, json!({}))
}

#[tokio::test]
async fn sandbox_settings_redacts_api_key_and_mounts_e2b_remote_environment() {
    let home = scratch_dir("home");
    let remote_dir = scratch_dir("remote");
    std::fs::write(remote_dir.join("hello.txt"), "hello-from-mock-e2b").unwrap();
    let fake_binary = home.join("fake-dimcode");
    std::fs::write(&fake_binary, b"#!/bin/sh\n").unwrap();

    let (api_url, sandbox_url, mock) = start_mock_e2b(remote_dir.clone()).await;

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

    let settings = server.service::<Settings>().expect("Settings registered");
    let sandbox_settings = server
        .service::<SandboxSettings>()
        .expect("SandboxSettings registered");
    let envs = server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments registered");
    let e2b = server
        .service::<E2bEnvironments>()
        .expect("E2bEnvironments registered");

    let cancel = CancellationToken::new();
    let initial = settings
        .read_user(
            ReadUser {
                source: SANDBOX_SOURCE.into(),
                scope: SettingsScope::User,
            },
            cancelled_on(&cancel),
        )
        .await
        .expect("read initial sandbox settings");
    assert_eq!(initial.document, json!({}));

    let _updated = settings
        .replace_user(
            ReplaceUser {
                source: SANDBOX_SOURCE.into(),
                scope: SettingsScope::User,
                expected_revision: initial.revision,
                document: json!({
                    "e2b": {
                        "apiUrl": api_url,
                        "sandboxUrl": sandbox_url,
                        "apiKey": TEST_API_KEY,
                        "template": "base",
                        "timeoutSeconds": 60,
                        "renewIntervalSeconds": 0,
                        "renewTimeoutSeconds": 600,
                        "endpointBinary": fake_binary.to_string_lossy(),
                        "remoteBinaryPath": "/tmp/dimcode",
                        "remoteRoot": remote_dir.to_string_lossy()
                    }
                }),
            },
            cancelled_on(&cancel),
        )
        .await
        .expect("update sandbox settings");
    let agent_view = settings
        .agent_read(
            ReadUser {
                source: SANDBOX_SOURCE.into(),
                scope: SettingsScope::User,
            },
            cancelled_on(&cancel),
        )
        .await
        .expect("agent read sandbox settings");
    assert!(
        !agent_view.document.to_string().contains(TEST_API_KEY),
        "writeOnly apiKey must be redacted from agent settings view"
    );
    assert!(
        agent_view
            .write_only
            .iter()
            .any(|path| path == "/e2b/apiKey")
    );

    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    loop {
        if sandbox_settings.resolve_e2b().is_ok() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for SandboxSettings reload"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let resolved_debug = format!("{:?}", sandbox_settings.resolve_e2b().unwrap());
    assert!(!resolved_debug.contains(TEST_API_KEY));

    let connected = e2b
        .connect(E2bConnectRequest {
            name: "e2b-box".into(),
            template: None,
            timeout_seconds: None,
            remote_root: None,
            endpoint_binary: None,
            remote_binary_path: None,
            ready_timeout_seconds: Some(15),
            owner_session: None,
        })
        .await
        .expect("connect e2b environment");
    assert_eq!(connected.status.sandbox_id, "mock-sbx-1");
    assert!(mock.uploads.lock().unwrap().contains_key("/tmp/dimcode"));

    let target = MountTarget::remote("e2b-box").unwrap();
    let listed = envs.list().await;
    assert!(
        listed
            .iter()
            .any(|entry| entry.target == MountTarget::Local)
    );
    assert!(listed.iter().any(|entry| entry.target == target));

    let read_reply: ReadReply = envs
        .call(
            &target,
            SERVICE_FILE_STORAGE,
            "read",
            (json!({ "path": remote_dir.join("hello.txt").to_string_lossy() }),),
        )
        .await
        .expect("read remote file via fileStorage@e2b-box");
    assert_eq!(
        String::from_utf8(read_reply.data.unwrap().decode().unwrap()).unwrap(),
        "hello-from-mock-e2b"
    );

    let info: Value = envs
        .call(&target, SERVICE_HOST_PLATFORM, "info", ())
        .await
        .expect("info via hostPlatform@e2b-box");
    assert_eq!(PathBuf::from(info["home"].as_str().unwrap()), remote_dir);

    e2b.set_timeout(&target, Duration::from_secs(600))
        .await
        .expect("renew timeout");
    assert!(mock.renewals.lock().unwrap().contains(&600));

    let disconnected = e2b
        .disconnect(&target)
        .await
        .expect("disconnect e2b environment");
    assert!(disconnected);
    assert!(!envs.has_target(&target));
    assert!(envs.has_target(&MountTarget::Local));
    assert_eq!(mock.killed.load(Ordering::SeqCst), 1);

    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&remote_dir);
}

async fn apply_sandbox_settings(
    settings: &Settings,
    sandbox_settings: &SandboxSettings,
    document: Value,
    expect_valid_e2b: bool,
) {
    let cancel = CancellationToken::new();
    let current = settings
        .read_user(
            ReadUser {
                source: SANDBOX_SOURCE.into(),
                scope: SettingsScope::User,
            },
            cancelled_on(&cancel),
        )
        .await
        .expect("read sandbox settings");
    let _ = settings
        .replace_user(
            ReplaceUser {
                source: SANDBOX_SOURCE.into(),
                scope: SettingsScope::User,
                expected_revision: current.revision,
                document: document.clone(),
            },
            cancelled_on(&cancel),
        )
        .await
        .expect("replace sandbox settings");

    let expected_timeout = document["e2b"]["timeoutSeconds"].as_u64();
    let expected_renew = document["e2b"]["renewIntervalSeconds"].as_u64();
    let expected_release_url = document["e2b"]["endpointReleaseUrl"].as_str();
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    loop {
        let snap = sandbox_settings.snapshot();
        let matches = snap.e2b.as_ref().is_some_and(|e2b| {
            expected_timeout.is_none_or(|t| e2b.timeout_seconds == t)
                && expected_renew.is_none_or(|r| e2b.renew_interval_seconds == r)
                && expected_release_url
                    .is_none_or(|u| e2b.endpoint_release_url.as_deref() == Some(u))
        });
        if matches && (!expect_valid_e2b || sandbox_settings.resolve_e2b().is_ok()) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for SandboxSettings reload"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn aborted_connect_cleans_up_sandbox_and_allows_same_name_reconnect_and_shutdown_cleanup() {
    let home = scratch_dir("abort-home");
    let remote_dir = scratch_dir("abort-remote");
    let (api_url, sandbox_url, mock) = start_mock_e2b(remote_dir.clone()).await;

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

    let settings = server.service::<Settings>().unwrap();
    let sandbox_settings = server.service::<SandboxSettings>().unwrap();
    let envs = server.service::<ExecutionEnvironments>().unwrap();
    let e2b = server.service::<E2bEnvironments>().unwrap();

    apply_sandbox_settings(
        &settings,
        &sandbox_settings,
        json!({
            "e2b": {
                "apiUrl": api_url,
                "sandboxUrl": sandbox_url,
                "apiKey": TEST_API_KEY,
                "template": "base",
                "timeoutSeconds": 10,
                "renewIntervalSeconds": 1,
                "renewTimeoutSeconds": 60,
                "endpointBinary": "preinstalled",
                "remoteRoot": remote_dir.to_string_lossy()
            }
        }),
        true,
    )
    .await;

    mock.pause_next_start.store(true, Ordering::SeqCst);
    let paused_notice = mock.start_paused.notified();
    let e2b_for_abort = e2b.clone();
    let connect_task = tokio::spawn(async move {
        e2b_for_abort
            .connect(E2bConnectRequest {
                name: "abort-box".into(),
                template: None,
                timeout_seconds: None,
                remote_root: None,
                endpoint_binary: None,
                remote_binary_path: None,
                ready_timeout_seconds: Some(15),
                owner_session: None,
            })
            .await
    });

    tokio::time::timeout(WAIT_TIMEOUT, paused_notice)
        .await
        .expect("mock start should pause after creating sandbox");
    assert_eq!(mock.created.load(Ordering::SeqCst), 1);

    connect_task.abort();
    let _ = connect_task.await;
    mock.resume_start.notify_waiters();

    let kill_deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while mock.killed.load(Ordering::SeqCst) < 1 {
        assert!(
            tokio::time::Instant::now() < kill_deadline,
            "aborted connect must dispose and kill the created sandbox without server shutdown"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let target = MountTarget::remote("abort-box").unwrap();
    envs.wait_removed(&target, WAIT_TIMEOUT)
        .await
        .expect("aborted connect services must be removed");
    assert!(e2b.status().await.is_empty());

    let renewals_after_kill = mock.renewals.lock().unwrap().len();
    tokio::time::sleep(Duration::from_millis(1300)).await;
    assert_eq!(
        mock.renewals.lock().unwrap().len(),
        renewals_after_kill,
        "renewal task must stop after aborted connect cleanup"
    );

    let reconnected = e2b
        .connect(E2bConnectRequest {
            name: "abort-box".into(),
            template: None,
            timeout_seconds: None,
            remote_root: None,
            endpoint_binary: None,
            remote_binary_path: None,
            ready_timeout_seconds: Some(15),
            owner_session: None,
        })
        .await
        .expect("same-name reconnect after abort must succeed");
    assert_eq!(reconnected.status.sandbox_id, "mock-sbx-2");
    assert_eq!(mock.created.load(Ordering::SeqCst), 2);
    assert!(envs.has_target(&target));

    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(
        mock.killed.load(Ordering::SeqCst),
        2,
        "server shutdown must dispose and kill active connected sandboxes"
    );
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&remote_dir);
}

#[tokio::test]
async fn validates_renew_and_ready_timeouts_and_runs_automatic_renewal() {
    let home = scratch_dir("renew-home");
    let remote_dir = scratch_dir("renew-remote");
    let (api_url, sandbox_url, mock) = start_mock_e2b(remote_dir.clone()).await;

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

    let settings = server.service::<Settings>().unwrap();
    let sandbox_settings = server.service::<SandboxSettings>().unwrap();
    let e2b = server.service::<E2bEnvironments>().unwrap();

    apply_sandbox_settings(
        &settings,
        &sandbox_settings,
        json!({
            "e2b": {
                "apiUrl": api_url,
                "sandboxUrl": sandbox_url,
                "apiKey": TEST_API_KEY,
                "timeoutSeconds": 60,
                "endpointBinary": "preinstalled",
                "remoteRoot": remote_dir.to_string_lossy()
            }
        }),
        false,
    )
    .await;
    assert!(matches!(
        sandbox_settings.resolve_e2b(),
        Err(SandboxSettingsError::InvalidField {
            field: "renewIntervalSeconds",
            ..
        })
    ));
    let err = e2b
        .connect(E2bConnectRequest {
            name: "bad-renew-settings".into(),
            template: None,
            timeout_seconds: None,
            remote_root: None,
            endpoint_binary: None,
            remote_binary_path: None,
            ready_timeout_seconds: Some(15),
            owner_session: None,
        })
        .await
        .expect_err("timeoutSeconds=60 with default renewIntervalSeconds=180 must be rejected");
    assert!(matches!(err, E2bEnvironmentError::Settings(_)));
    assert_eq!(mock.created.load(Ordering::SeqCst), 0);

    apply_sandbox_settings(
        &settings,
        &sandbox_settings,
        json!({
            "e2b": {
                "apiUrl": api_url,
                "sandboxUrl": sandbox_url,
                "apiKey": TEST_API_KEY,
                "timeoutSeconds": 300,
                "renewIntervalSeconds": 180,
                "renewTimeoutSeconds": 600,
                "endpointBinary": "preinstalled",
                "remoteRoot": remote_dir.to_string_lossy()
            }
        }),
        true,
    )
    .await;

    let override_err = e2b
        .connect(E2bConnectRequest {
            name: "bad-override".into(),
            template: None,
            timeout_seconds: Some(60),
            remote_root: None,
            endpoint_binary: None,
            remote_binary_path: None,
            ready_timeout_seconds: Some(15),
            owner_session: None,
        })
        .await
        .expect_err("request timeoutSeconds=60 below renewIntervalSeconds=180 must be rejected");
    assert!(matches!(
        override_err,
        E2bEnvironmentError::InvalidArgument(_)
    ));
    assert_eq!(mock.created.load(Ordering::SeqCst), 0);

    let overflow_err = e2b
        .connect(E2bConnectRequest {
            name: "bad-ready-max".into(),
            template: None,
            timeout_seconds: None,
            remote_root: None,
            endpoint_binary: None,
            remote_binary_path: None,
            ready_timeout_seconds: Some(u64::MAX),
            owner_session: None,
        })
        .await
        .expect_err("u64::MAX readyTimeoutSeconds must return InvalidArgument without panic");
    assert!(matches!(
        overflow_err,
        E2bEnvironmentError::InvalidArgument(_)
    ));
    assert_eq!(mock.created.load(Ordering::SeqCst), 0);

    let zero_ready_err = e2b
        .connect(E2bConnectRequest {
            name: "bad-ready-zero".into(),
            template: None,
            timeout_seconds: None,
            remote_root: None,
            endpoint_binary: None,
            remote_binary_path: None,
            ready_timeout_seconds: Some(0),
            owner_session: None,
        })
        .await
        .expect_err("0 readyTimeoutSeconds must return InvalidArgument");
    assert!(matches!(
        zero_ready_err,
        E2bEnvironmentError::InvalidArgument(_)
    ));
    assert_eq!(mock.created.load(Ordering::SeqCst), 0);

    apply_sandbox_settings(
        &settings,
        &sandbox_settings,
        json!({
            "e2b": {
                "apiUrl": api_url,
                "sandboxUrl": sandbox_url,
                "apiKey": TEST_API_KEY,
                "timeoutSeconds": 10,
                "renewIntervalSeconds": 1,
                "renewTimeoutSeconds": 60,
                "endpointBinary": "preinstalled",
                "remoteRoot": remote_dir.to_string_lossy()
            }
        }),
        true,
    )
    .await;

    mock.pause_next_start.store(true, Ordering::SeqCst);
    let timeout_err = e2b
        .connect(E2bConnectRequest {
            name: "slow-ready".into(),
            template: None,
            timeout_seconds: None,
            remote_root: None,
            endpoint_binary: None,
            remote_binary_path: None,
            ready_timeout_seconds: Some(1),
            owner_session: None,
        })
        .await
        .expect_err("normal short readyTimeoutSeconds must time out");
    assert!(matches!(timeout_err, E2bEnvironmentError::Environment(_)));
    mock.resume_start.notify_waiters();
    assert_eq!(mock.created.load(Ordering::SeqCst), 1);
    assert_eq!(mock.killed.load(Ordering::SeqCst), 1);

    mock.renewals.lock().unwrap().clear();
    let connected = e2b
        .connect(E2bConnectRequest {
            name: "auto-renew-box".into(),
            template: None,
            timeout_seconds: None,
            remote_root: None,
            endpoint_binary: None,
            remote_binary_path: None,
            ready_timeout_seconds: Some(15),
            owner_session: None,
        })
        .await
        .expect("connect with automatic renewal enabled");
    assert_eq!(connected.status.sandbox_id, "mock-sbx-2");

    let renew_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if mock.renewals.lock().unwrap().contains(&60) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < renew_deadline,
            "automatic renewal must fire set_timeout(60) within initial TTL"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let target = MountTarget::remote("auto-renew-box").unwrap();
    assert!(e2b.disconnect(&target).await.unwrap());
    assert_eq!(mock.killed.load(Ordering::SeqCst), 2);

    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&remote_dir);
}

#[tokio::test]
async fn cancelled_rollback_and_disconnect_finish_cleaning_and_reconnect() {
    let home = scratch_dir("clean-cancel-home");
    let remote_dir = scratch_dir("clean-cancel-remote");
    let (api_url, sandbox_url, mock) = start_mock_e2b(remote_dir.clone()).await;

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

    let settings = server.service::<Settings>().unwrap();
    let sandbox_settings = server.service::<SandboxSettings>().unwrap();
    let envs = server.service::<ExecutionEnvironments>().unwrap();
    let e2b = server.service::<E2bEnvironments>().unwrap();

    apply_sandbox_settings(
        &settings,
        &sandbox_settings,
        json!({
            "e2b": {
                "apiUrl": api_url,
                "sandboxUrl": sandbox_url,
                "apiKey": TEST_API_KEY,
                "template": "base",
                "timeoutSeconds": 10,
                "renewIntervalSeconds": 1,
                "renewTimeoutSeconds": 60,
                "endpointBinary": "preinstalled",
                "remoteRoot": remote_dir.to_string_lossy()
            }
        }),
        true,
    )
    .await;

    let target = MountTarget::remote("clean-box").unwrap();

    mock.pause_next_start.store(true, Ordering::SeqCst);
    mock.pause_next_kill.store(true, Ordering::SeqCst);
    let e2b_for_rollback = e2b.clone();
    let rollback_connect = tokio::spawn(async move {
        e2b_for_rollback
            .connect(E2bConnectRequest {
                name: "clean-box".into(),
                template: None,
                timeout_seconds: None,
                remote_root: None,
                endpoint_binary: None,
                remote_binary_path: None,
                ready_timeout_seconds: Some(1),
                owner_session: None,
            })
            .await
    });

    tokio::time::timeout(WAIT_TIMEOUT, mock.kill_paused.notified())
        .await
        .expect("timed-out connect rollback must enter Cleaning and reach sandbox kill");
    assert_eq!(mock.created.load(Ordering::SeqCst), 1);
    assert_eq!(mock.killed.load(Ordering::SeqCst), 0);
    assert!(
        !rollback_connect.is_finished(),
        "connect must still be awaiting ConnectGuard::abort while kill is paused"
    );

    rollback_connect.abort();
    let _ = rollback_connect.await;
    assert_eq!(mock.killed.load(Ordering::SeqCst), 0);

    let e2b_reconnect_one = e2b.clone();
    let reconnect_one = tokio::spawn(async move {
        e2b_reconnect_one
            .connect(E2bConnectRequest {
                name: "clean-box".into(),
                template: None,
                timeout_seconds: None,
                remote_root: None,
                endpoint_binary: None,
                remote_binary_path: None,
                ready_timeout_seconds: Some(15),
                owner_session: None,
            })
            .await
    });

    mock.resume_start.notify_waiters();
    mock.resume_kill.notify_one();

    let connected_two = tokio::time::timeout(WAIT_TIMEOUT, reconnect_one)
        .await
        .expect("same-name reconnect must not hang on stranded Cleaning after abort cancellation")
        .expect("reconnect task join")
        .expect("same-name reconnect after cancelled rollback must succeed");
    assert_eq!(connected_two.status.sandbox_id, "mock-sbx-2");
    assert_eq!(mock.created.load(Ordering::SeqCst), 2);
    assert_eq!(mock.killed.load(Ordering::SeqCst), 1);
    assert!(envs.has_target(&target));

    mock.pause_next_kill.store(true, Ordering::SeqCst);
    let e2b_for_disconnect = e2b.clone();
    let target_for_disconnect = target.clone();
    let disconnect_task =
        tokio::spawn(async move { e2b_for_disconnect.disconnect(&target_for_disconnect).await });

    tokio::time::timeout(WAIT_TIMEOUT, mock.kill_paused.notified())
        .await
        .expect("disconnect must enter Cleaning and reach sandbox kill");
    assert_eq!(mock.killed.load(Ordering::SeqCst), 1);
    assert!(
        !disconnect_task.is_finished(),
        "disconnect must still be awaiting Cleaning while kill is paused"
    );

    disconnect_task.abort();
    let _ = disconnect_task.await;
    assert_eq!(mock.killed.load(Ordering::SeqCst), 1);

    let e2b_reconnect_two = e2b.clone();
    let reconnect_two = tokio::spawn(async move {
        e2b_reconnect_two
            .connect(E2bConnectRequest {
                name: "clean-box".into(),
                template: None,
                timeout_seconds: None,
                remote_root: None,
                endpoint_binary: None,
                remote_binary_path: None,
                ready_timeout_seconds: Some(15),
                owner_session: None,
            })
            .await
    });

    mock.resume_kill.notify_one();

    let connected_three = tokio::time::timeout(WAIT_TIMEOUT, reconnect_two)
        .await
        .expect(
            "same-name reconnect must not hang on stranded Cleaning after disconnect cancellation",
        )
        .expect("reconnect task join")
        .expect("same-name reconnect after cancelled disconnect must succeed");
    assert_eq!(connected_three.status.sandbox_id, "mock-sbx-3");
    assert_eq!(mock.created.load(Ordering::SeqCst), 3);
    assert_eq!(mock.killed.load(Ordering::SeqCst), 2);
    assert!(envs.has_target(&target));

    assert!(e2b.disconnect(&target).await.unwrap());
    assert_eq!(mock.killed.load(Ordering::SeqCst), 3);
    envs.wait_removed(&target, WAIT_TIMEOUT)
        .await
        .expect("services must be removed after disconnect");
    assert!(e2b.status().await.is_empty());

    let renewals_after_disconnect = mock.renewals.lock().unwrap().len();
    tokio::time::sleep(Duration::from_millis(1300)).await;
    assert_eq!(
        mock.renewals.lock().unwrap().len(),
        renewals_after_disconnect,
        "renewal tasks must stop after teardown"
    );

    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&remote_dir);
}

#[tokio::test]
async fn cancelled_disconnect_all_finishes_both_targets_and_repeat_waits() {
    let home = scratch_dir("batch-cancel-home");
    let remote_dir = scratch_dir("batch-cancel-remote");
    let (api_url, sandbox_url, mock) = start_mock_e2b(remote_dir.clone()).await;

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

    let settings = server.service::<Settings>().unwrap();
    let sandbox_settings = server.service::<SandboxSettings>().unwrap();
    let envs = server.service::<ExecutionEnvironments>().unwrap();
    let e2b = server.service::<E2bEnvironments>().unwrap();

    apply_sandbox_settings(
        &settings,
        &sandbox_settings,
        json!({
            "e2b": {
                "apiUrl": api_url,
                "sandboxUrl": sandbox_url,
                "apiKey": TEST_API_KEY,
                "template": "base",
                "timeoutSeconds": 10,
                "renewIntervalSeconds": 1,
                "renewTimeoutSeconds": 60,
                "endpointBinary": "preinstalled",
                "remoteRoot": remote_dir.to_string_lossy()
            }
        }),
        true,
    )
    .await;

    let first_target = MountTarget::remote("first").unwrap();
    let second_target = MountTarget::remote("second").unwrap();
    e2b.connect(E2bConnectRequest {
        name: "first".into(),
        template: None,
        timeout_seconds: None,
        remote_root: None,
        endpoint_binary: None,
        remote_binary_path: None,
        ready_timeout_seconds: Some(15),
        owner_session: None,
    })
    .await
    .expect("connect first target");
    e2b.connect(E2bConnectRequest {
        name: "second".into(),
        template: None,
        timeout_seconds: None,
        remote_root: None,
        endpoint_binary: None,
        remote_binary_path: None,
        ready_timeout_seconds: Some(15),
        owner_session: None,
    })
    .await
    .expect("connect second target");
    assert_eq!(mock.created.load(Ordering::SeqCst), 2);
    assert!(envs.has_target(&first_target));
    assert!(envs.has_target(&second_target));
    assert_eq!(e2b.status().await.len(), 2);

    mock.pause_next_kill.store(true, Ordering::SeqCst);
    let e2b_batch_one = e2b.clone();
    let batch_one = tokio::spawn(async move {
        e2b_batch_one.disconnect_all().await;
    });

    tokio::time::timeout(WAIT_TIMEOUT, mock.kill_paused.notified())
        .await
        .expect("disconnect_all must start sandbox teardown before waiting");
    assert!(
        !batch_one.is_finished(),
        "disconnect_all must wait while first sandbox kill is paused"
    );

    batch_one.abort();
    let _ = batch_one.await;
    assert!(mock.killed.load(Ordering::SeqCst) < 2);

    let e2b_batch_two = e2b.clone();
    let batch_two = tokio::spawn(async move {
        e2b_batch_two.disconnect_all().await;
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !batch_two.is_finished(),
        "repeat disconnect_all must wait for outstanding cleanup tasks"
    );

    mock.resume_kill.notify_one();
    tokio::time::timeout(WAIT_TIMEOUT, batch_two)
        .await
        .expect("repeat disconnect_all must complete after paused kill resumes")
        .expect("repeat disconnect_all task join");

    assert_eq!(
        mock.killed.load(Ordering::SeqCst),
        2,
        "both sandboxes must be killed once while root stays running"
    );
    assert!(
        !envs.has_target(&first_target),
        "first mount must be withdrawn"
    );
    assert!(
        !envs.has_target(&second_target),
        "second mount must be withdrawn"
    );
    assert!(e2b.status().await.is_empty());

    let renewals_after = mock.renewals.lock().unwrap().len();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(
        mock.renewals.lock().unwrap().len(),
        renewals_after,
        "both renewal tasks must stop while root stays running"
    );

    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(
        mock.killed.load(Ordering::SeqCst),
        2,
        "root shutdown must not kill already-disposed sandboxes again"
    );
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&remote_dir);
}

#[cfg(unix)]
#[tokio::test]
async fn pre_mount_disconnect_and_disconnect_all_race_with_atomic_mount() {
    let home = scratch_dir("pre-mount-home");
    let remote_dir = scratch_dir("pre-mount-remote");
    let (api_url, sandbox_url, mock) = start_mock_e2b(remote_dir.clone()).await;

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

    let settings = server.service::<Settings>().unwrap();
    let sandbox_settings = server.service::<SandboxSettings>().unwrap();
    let envs = server.service::<ExecutionEnvironments>().unwrap();
    let e2b = server.service::<E2bEnvironments>().unwrap();

    apply_sandbox_settings(
        &settings,
        &sandbox_settings,
        json!({
            "e2b": {
                "apiUrl": api_url,
                "sandboxUrl": sandbox_url,
                "apiKey": TEST_API_KEY,
                "template": "base",
                "timeoutSeconds": 10,
                "renewIntervalSeconds": 1,
                "renewTimeoutSeconds": 60,
                "endpointBinary": "preinstalled",
                "remoteRoot": remote_dir.to_string_lossy()
            }
        }),
        true,
    )
    .await;

    let fifo_one = home.join("pre-mount-fifo-1");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo_one)
            .status()
            .expect("invoke mkfifo")
            .success()
    );
    let target_one = MountTarget::remote("pre-mount-disc").unwrap();
    let e2b_one = e2b.clone();
    let fifo_one_arg = fifo_one.to_string_lossy().into_owned();
    let connect_one = tokio::spawn(async move {
        e2b_one
            .connect(E2bConnectRequest {
                name: "pre-mount-disc".into(),
                template: None,
                timeout_seconds: None,
                remote_root: None,
                endpoint_binary: Some(fifo_one_arg),
                remote_binary_path: Some("/tmp/dimcode".into()),
                ready_timeout_seconds: Some(15),
                owner_session: None,
            })
            .await
    });

    let fifo_one_writer = fifo_one.clone();
    let mut writer_one = tokio::time::timeout(
        WAIT_TIMEOUT,
        tokio::task::spawn_blocking(move || {
            std::fs::OpenOptions::new()
                .write(true)
                .open(&fifo_one_writer)
        }),
    )
    .await
    .expect("timed out waiting for connect to open fifo_one")
    .expect("join fifo_one opener")
    .expect("open fifo_one for write");
    assert_eq!(mock.created.load(Ordering::SeqCst), 0);
    assert!(!connect_one.is_finished());

    assert!(
        e2b.disconnect(&target_one)
            .await
            .expect("disconnect pre-mount target"),
        "disconnect must remove reserved Connecting slot"
    );
    writer_one.write_all(b"#!/bin/sh\n").unwrap();
    drop(writer_one);

    let err_one = tokio::time::timeout(WAIT_TIMEOUT, connect_one)
        .await
        .expect("resumed connect_one must settle")
        .expect("connect_one task join")
        .expect_err("connect_one cancelled before mount must fail");
    assert!(matches!(err_one, E2bEnvironmentError::Runtime(_)));
    assert_eq!(
        mock.created.load(Ordering::SeqCst),
        0,
        "pre-mount disconnect must prevent any sandbox creation on resume"
    );
    assert!(!envs.has_target(&target_one));
    assert!(e2b.status().await.is_empty());

    let target_two = MountTarget::remote("mount-wins").unwrap();
    mock.pause_next_start.store(true, Ordering::SeqCst);
    mock.pause_next_kill.store(true, Ordering::SeqCst);
    let start_paused_two = mock.start_paused.notified();
    let e2b_two = e2b.clone();
    let connect_two = tokio::spawn(async move {
        e2b_two
            .connect(E2bConnectRequest {
                name: "mount-wins".into(),
                template: None,
                timeout_seconds: None,
                remote_root: None,
                endpoint_binary: None,
                remote_binary_path: None,
                ready_timeout_seconds: Some(15),
                owner_session: None,
            })
            .await
    });
    tokio::time::timeout(WAIT_TIMEOUT, start_paused_two)
        .await
        .expect("mount-wins connect must mount plugin and reach start");
    assert_eq!(mock.created.load(Ordering::SeqCst), 1);

    let e2b_disc_two = e2b.clone();
    let target_two_for_disc = target_two.clone();
    let disconnect_two =
        tokio::spawn(async move { e2b_disc_two.disconnect(&target_two_for_disc).await });
    tokio::time::timeout(WAIT_TIMEOUT, mock.kill_paused.notified())
        .await
        .expect("disconnect must own and dispose mounted Connecting view");
    assert!(
        !disconnect_two.is_finished(),
        "disconnect must wait for view disposal before returning"
    );

    mock.resume_start.notify_waiters();
    mock.resume_kill.notify_one();
    assert!(
        tokio::time::timeout(WAIT_TIMEOUT, disconnect_two)
            .await
            .expect("disconnect_two settles")
            .expect("disconnect_two join")
            .expect("disconnect_two result")
    );
    assert_eq!(
        mock.killed.load(Ordering::SeqCst),
        1,
        "disconnect must kill mounted sandbox before returning"
    );
    assert!(!envs.has_target(&target_two));
    let _ = tokio::time::timeout(WAIT_TIMEOUT, connect_two)
        .await
        .expect("connect_two settles")
        .expect("connect_two join")
        .expect_err("connect_two disposed by disconnect must fail");
    assert_eq!(mock.created.load(Ordering::SeqCst), 1);

    let fifo_three = home.join("pre-mount-fifo-3");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo_three)
            .status()
            .expect("invoke mkfifo")
            .success()
    );
    let target_pre_close = MountTarget::remote("pre-mount-closing").unwrap();
    let e2b_pre_close = e2b.clone();
    let fifo_three_arg = fifo_three.to_string_lossy().into_owned();
    let connect_pre_close = tokio::spawn(async move {
        e2b_pre_close
            .connect(E2bConnectRequest {
                name: "pre-mount-closing".into(),
                template: None,
                timeout_seconds: None,
                remote_root: None,
                endpoint_binary: Some(fifo_three_arg),
                remote_binary_path: Some("/tmp/dimcode".into()),
                ready_timeout_seconds: Some(15),
                owner_session: None,
            })
            .await
    });
    let fifo_three_writer = fifo_three.clone();
    let mut writer_three = tokio::time::timeout(
        WAIT_TIMEOUT,
        tokio::task::spawn_blocking(move || {
            std::fs::OpenOptions::new()
                .write(true)
                .open(&fifo_three_writer)
        }),
    )
    .await
    .expect("timed out waiting for connect_pre_close to open fifo_three")
    .expect("join fifo_three opener")
    .expect("open fifo_three for write");

    let target_mounted_close = MountTarget::remote("mounted-closing").unwrap();
    mock.pause_next_start.store(true, Ordering::SeqCst);
    mock.pause_next_kill.store(true, Ordering::SeqCst);
    let start_paused_close = mock.start_paused.notified();
    let e2b_mounted_close = e2b.clone();
    let connect_mounted_close = tokio::spawn(async move {
        e2b_mounted_close
            .connect(E2bConnectRequest {
                name: "mounted-closing".into(),
                template: None,
                timeout_seconds: None,
                remote_root: None,
                endpoint_binary: None,
                remote_binary_path: None,
                ready_timeout_seconds: Some(15),
                owner_session: None,
            })
            .await
    });
    tokio::time::timeout(WAIT_TIMEOUT, start_paused_close)
        .await
        .expect("mounted-closing connect must mount plugin and reach start");
    assert_eq!(mock.created.load(Ordering::SeqCst), 2);

    let e2b_close = e2b.clone();
    let close_task = tokio::spawn(async move {
        e2b_close.disconnect_all().await;
    });
    tokio::time::timeout(WAIT_TIMEOUT, mock.kill_paused.notified())
        .await
        .expect("disconnect_all must own and dispose mounted-closing view");
    assert!(
        !close_task.is_finished(),
        "disconnect_all must wait for mounted view disposal before returning"
    );

    mock.resume_start.notify_waiters();
    mock.resume_kill.notify_one();
    tokio::time::timeout(WAIT_TIMEOUT, close_task)
        .await
        .expect("disconnect_all settles")
        .expect("disconnect_all join");
    assert_eq!(
        mock.killed.load(Ordering::SeqCst),
        2,
        "disconnect_all must kill mounted view before returning"
    );
    assert!(!envs.has_target(&target_mounted_close));

    writer_three.write_all(b"#!/bin/sh\n").unwrap();
    drop(writer_three);
    let err_pre_close = tokio::time::timeout(WAIT_TIMEOUT, connect_pre_close)
        .await
        .expect("connect_pre_close settles after disconnect_all")
        .expect("connect_pre_close join")
        .expect_err("connect_pre_close resumed after disconnect_all must fail");
    assert!(matches!(err_pre_close, E2bEnvironmentError::Runtime(_)));
    let _ = tokio::time::timeout(WAIT_TIMEOUT, connect_mounted_close)
        .await
        .expect("connect_mounted_close settles")
        .expect("connect_mounted_close join")
        .expect_err("connect_mounted_close disposed by disconnect_all must fail");
    assert_eq!(
        mock.created.load(Ordering::SeqCst),
        2,
        "resuming connect after disconnect_all must create zero additional sandboxes"
    );
    assert_eq!(mock.killed.load(Ordering::SeqCst), 2);
    assert!(!envs.has_target(&target_pre_close));
    assert!(!envs.has_target(&target_mounted_close));
    assert!(e2b.status().await.is_empty());

    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(mock.killed.load(Ordering::SeqCst), 2);
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&remote_dir);
}

#[derive(Clone)]
struct MockReleaseState {
    archive_name: String,
    archive_bytes: Bytes,
    checksums_body: Arc<Mutex<String>>,
    checksums_hits: Arc<AtomicUsize>,
    archive_hits: Arc<AtomicUsize>,
    archive_b_bytes: Bytes,
    checksums_b_body: Arc<Mutex<String>>,
    checksums_b_hits: Arc<AtomicUsize>,
    archive_b_hits: Arc<AtomicUsize>,
}

fn build_endpoint_tar_gz(entry_path: &str, payload: &[u8]) -> Vec<u8> {
    let encoder = GzEncoder::new(Vec::new(), Compression::default());
    let mut builder = tar::Builder::new(encoder);
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_size(payload.len() as u64);
    header.set_mode(0o755);
    header.set_cksum();
    builder
        .append_data(&mut header, entry_path, payload)
        .expect("append endpoint binary to tar");
    let encoder = builder.into_inner().expect("finish tar builder");
    encoder.finish().expect("finish gzip encoder")
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

async fn start_mock_release_server(
    archive_name: String,
    archive_bytes: Vec<u8>,
    initial_checksums: String,
    archive_b_bytes: Vec<u8>,
    checksums_b: String,
) -> (String, MockReleaseState) {
    let state = MockReleaseState {
        archive_name,
        archive_bytes: Bytes::from(archive_bytes),
        checksums_body: Arc::new(Mutex::new(initial_checksums)),
        checksums_hits: Arc::new(AtomicUsize::new(0)),
        archive_hits: Arc::new(AtomicUsize::new(0)),
        archive_b_bytes: Bytes::from(archive_b_bytes),
        checksums_b_body: Arc::new(Mutex::new(checksums_b)),
        checksums_b_hits: Arc::new(AtomicUsize::new(0)),
        archive_b_hits: Arc::new(AtomicUsize::new(0)),
    };
    let app = Router::new()
        .route(
            "/releases/SHA256SUMS",
            get(|State(state): State<MockReleaseState>| async move {
                state.checksums_hits.fetch_add(1, Ordering::SeqCst);
                let body = state.checksums_body.lock().unwrap().clone();
                (StatusCode::OK, body)
            }),
        )
        .route(
            "/releases/{name}",
            get(
                |State(state): State<MockReleaseState>, Path(name): Path<String>| async move {
                    if name != state.archive_name {
                        return StatusCode::NOT_FOUND.into_response();
                    }
                    state.archive_hits.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::OK, state.archive_bytes.clone()).into_response()
                },
            ),
        )
        .route(
            "/releases-b/SHA256SUMS",
            get(|State(state): State<MockReleaseState>| async move {
                state.checksums_b_hits.fetch_add(1, Ordering::SeqCst);
                let body = state.checksums_b_body.lock().unwrap().clone();
                (StatusCode::OK, body)
            }),
        )
        .route(
            "/releases-b/{name}",
            get(
                |State(state): State<MockReleaseState>, Path(name): Path<String>| async move {
                    if name != state.archive_name {
                        return StatusCode::NOT_FOUND.into_response();
                    }
                    state.archive_b_hits.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::OK, state.archive_b_bytes.clone()).into_response()
                },
            ),
        )
        .route(
            "/stalled/SHA256SUMS",
            get(|| async move {
                tokio::time::sleep(Duration::from_secs(30)).await;
                (StatusCode::OK, "")
            }),
        )
        .route(
            "/releases-bad/SHA256SUMS",
            get(|State(state): State<MockReleaseState>| async move {
                (
                    StatusCode::OK,
                    format!("{}  {}\n", "f".repeat(64), state.archive_name),
                )
            }),
        )
        .route(
            "/releases-bad/{name}",
            get(
                |State(state): State<MockReleaseState>, Path(name): Path<String>| async move {
                    if name != state.archive_name {
                        return StatusCode::NOT_FOUND.into_response();
                    }
                    (StatusCode::OK, state.archive_b_bytes.clone()).into_response()
                },
            ),
        )
        .route(
            "/redirect/SHA256SUMS",
            get(|| async move {
                (
                    StatusCode::FOUND,
                    [(header::LOCATION, "http://example.com/disallowed")],
                )
            }),
        )
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), state)
}

#[tokio::test]
async fn auto_prepare_downloads_verifies_caches_and_rejects_bad_checksum() {
    let home = scratch_dir("auto-prepare-home");
    let remote_dir = scratch_dir("auto-prepare-remote");
    let (api_url, sandbox_url, mock) = start_mock_e2b(remote_dir.clone()).await;

    let version = env!("CARGO_PKG_VERSION");
    let archive_name = format!("dim-endpoint-linux-x64-{version}.tar.gz");
    let endpoint_payload = b"#!/bin/sh\necho dim-endpoint-auto-prepared-a\n";
    let archive_bytes =
        build_endpoint_tar_gz("dim-endpoint-linux-x64/bin/dim-endpoint", endpoint_payload);
    let valid_sha = sha256_hex(&archive_bytes);
    let endpoint_payload_b = b"#!/bin/sh\necho dim-endpoint-auto-prepared-b\n";
    let archive_b_bytes = build_endpoint_tar_gz(
        "dim-endpoint-linux-x64/bin/dim-endpoint",
        endpoint_payload_b,
    );
    let valid_sha_b = sha256_hex(&archive_b_bytes);
    let wrong_sha = "0".repeat(64);
    let (release_origin, release) = start_mock_release_server(
        archive_name.clone(),
        archive_bytes,
        format!("{wrong_sha}  {archive_name}\n"),
        archive_b_bytes,
        format!("{valid_sha_b}  {archive_name}\n"),
    )
    .await;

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

    let settings = server.service::<Settings>().unwrap();
    let sandbox_settings = server.service::<SandboxSettings>().unwrap();
    let e2b = server.service::<E2bEnvironments>().unwrap();

    for bad_url in [
        "http://example.com/releases",
        "https://user:secret@example.com/releases",
        "https://example.com/releases?token=1",
    ] {
        apply_sandbox_settings(
            &settings,
            &sandbox_settings,
            json!({
                "e2b": {
                    "apiUrl": api_url,
                    "sandboxUrl": sandbox_url,
                    "apiKey": TEST_API_KEY,
                    "timeoutSeconds": 60,
                    "renewIntervalSeconds": 0,
                    "endpointReleaseUrl": bad_url,
                    "remoteRoot": remote_dir.to_string_lossy()
                }
            }),
            false,
        )
        .await;
        assert!(
            matches!(
                sandbox_settings.resolve_e2b(),
                Err(SandboxSettingsError::InvalidField {
                    field: "endpointReleaseUrl",
                    ..
                })
            ),
            "expected InvalidField for endpointReleaseUrl={bad_url}"
        );
    }

    let release_a_url = format!("{release_origin}/releases");
    let release_b_url = format!("{release_origin}/releases-b");
    let source_a_hash = &sha256_hex(release_a_url.as_bytes())[..16];
    let source_b_hash = &sha256_hex(release_b_url.as_bytes())[..16];
    let cache_path = home
        .join("cache")
        .join("endpoints")
        .join(dim_app_server::environment::sandbox_settings::ENDPOINT_CONTRACT)
        .join(version)
        .join("linux-x64")
        .join(source_a_hash)
        .join("dim-endpoint");
    let cache_path_b = home
        .join("cache")
        .join("endpoints")
        .join(dim_app_server::environment::sandbox_settings::ENDPOINT_CONTRACT)
        .join(version)
        .join("linux-x64")
        .join(source_b_hash)
        .join("dim-endpoint");

    apply_sandbox_settings(
        &settings,
        &sandbox_settings,
        json!({
            "e2b": {
                "apiUrl": api_url,
                "sandboxUrl": sandbox_url,
                "apiKey": TEST_API_KEY,
                "timeoutSeconds": 60,
                "renewIntervalSeconds": 0,
                "endpointBinary": "auto",
                "endpointReleaseUrl": release_a_url,
                "remoteRoot": remote_dir.to_string_lossy()
            }
        }),
        true,
    )
    .await;

    let cold_preinstalled = e2b
        .connect(E2bConnectRequest {
            name: "preinstalled-cold".into(),
            template: None,
            timeout_seconds: None,
            remote_root: None,
            endpoint_binary: Some("preinstalled".into()),
            remote_binary_path: Some("/usr/local/bin/dimcode".into()),
            ready_timeout_seconds: Some(15),
            owner_session: None,
        })
        .await
        .expect("preinstalled override on cold cache must skip download and upload");
    assert_eq!(cold_preinstalled.status.sandbox_id, "mock-sbx-1");
    assert_eq!(release.checksums_hits.load(Ordering::SeqCst), 0);
    assert_eq!(release.archive_hits.load(Ordering::SeqCst), 0);
    assert!(mock.uploads.lock().unwrap().is_empty());
    assert!(!cache_path.exists());
    let (pre_cmd, pre_args) = mock.started_cmds.lock().unwrap().last().cloned().unwrap();
    assert_eq!(pre_cmd, "/usr/local/bin/dimcode");
    assert_eq!(
        pre_args,
        vec![
            "endpoint",
            "--stdio",
            "--name",
            "preinstalled-cold",
            "--root",
            &remote_dir.to_string_lossy(),
            "--home",
            &remote_dir.to_string_lossy(),
        ]
    );
    assert!(
        e2b.disconnect(&MountTarget::remote("preinstalled-cold").unwrap())
            .await
            .unwrap()
    );
    let created_before_errors = mock.created.load(Ordering::SeqCst);

    apply_sandbox_settings(
        &settings,
        &sandbox_settings,
        json!({
            "e2b": {
                "apiUrl": api_url,
                "sandboxUrl": sandbox_url,
                "apiKey": TEST_API_KEY,
                "timeoutSeconds": 60,
                "renewIntervalSeconds": 0,
                "endpointReleaseUrl": format!("{release_origin}/stalled"),
                "remoteRoot": remote_dir.to_string_lossy()
            }
        }),
        true,
    )
    .await;

    let stalled_err = e2b
        .connect(E2bConnectRequest {
            name: "deadline-target".into(),
            template: None,
            timeout_seconds: None,
            remote_root: None,
            endpoint_binary: None,
            remote_binary_path: None,
            ready_timeout_seconds: Some(1),
            owner_session: None,
        })
        .await
        .expect_err("stalled download must respect readyTimeoutSeconds before sandbox creation");
    assert!(
        matches!(
            stalled_err,
            E2bEnvironmentError::Environment(
                dim_app_server::environment::EnvironmentError::Timeout { .. }
            )
        ),
        "expected timeout, got {stalled_err:?}"
    );
    assert_eq!(mock.created.load(Ordering::SeqCst), created_before_errors);

    apply_sandbox_settings(
        &settings,
        &sandbox_settings,
        json!({
            "e2b": {
                "apiUrl": api_url,
                "sandboxUrl": sandbox_url,
                "apiKey": TEST_API_KEY,
                "timeoutSeconds": 60,
                "renewIntervalSeconds": 0,
                "endpointReleaseUrl": release_a_url,
                "remoteRoot": remote_dir.to_string_lossy()
            }
        }),
        true,
    )
    .await;

    let bad_checksum_err = e2b
        .connect(E2bConnectRequest {
            name: "bad-checksum".into(),
            template: None,
            timeout_seconds: None,
            remote_root: None,
            endpoint_binary: None,
            remote_binary_path: None,
            ready_timeout_seconds: Some(15),
            owner_session: None,
        })
        .await
        .expect_err("SHA-256 mismatch must abort connect before creating sandbox");
    assert!(matches!(
        bad_checksum_err,
        E2bEnvironmentError::EndpointPrepare(_)
    ));
    assert_eq!(mock.created.load(Ordering::SeqCst), created_before_errors);
    assert!(!cache_path.exists());

    apply_sandbox_settings(
        &settings,
        &sandbox_settings,
        json!({
            "e2b": {
                "apiUrl": api_url,
                "sandboxUrl": sandbox_url,
                "apiKey": TEST_API_KEY,
                "timeoutSeconds": 60,
                "renewIntervalSeconds": 0,
                "endpointReleaseUrl": format!("{release_origin}/redirect"),
                "remoteRoot": remote_dir.to_string_lossy()
            }
        }),
        true,
    )
    .await;

    let bad_redirect_err = e2b
        .connect(E2bConnectRequest {
            name: "bad-redirect".into(),
            template: None,
            timeout_seconds: None,
            remote_root: None,
            endpoint_binary: None,
            remote_binary_path: None,
            ready_timeout_seconds: Some(15),
            owner_session: None,
        })
        .await
        .expect_err("redirect to non-loopback HTTP must be rejected");
    assert!(matches!(
        bad_redirect_err,
        E2bEnvironmentError::EndpointPrepare(_)
    ));
    assert_eq!(mock.created.load(Ordering::SeqCst), created_before_errors);
    assert!(!cache_path.exists());

    *release.checksums_body.lock().unwrap() =
        format!("malformed-single-token-line\n\n{valid_sha}  {archive_name}\n");
    release.checksums_hits.store(0, Ordering::SeqCst);
    release.archive_hits.store(0, Ordering::SeqCst);
    apply_sandbox_settings(
        &settings,
        &sandbox_settings,
        json!({
            "e2b": {
                "apiUrl": api_url,
                "sandboxUrl": sandbox_url,
                "apiKey": TEST_API_KEY,
                "timeoutSeconds": 60,
                "renewIntervalSeconds": 0,
                "endpointReleaseUrl": release_a_url,
                "remoteRoot": remote_dir.to_string_lossy()
            }
        }),
        true,
    )
    .await;

    let first = e2b
        .connect(E2bConnectRequest {
            name: "deadline-target".into(),
            template: None,
            timeout_seconds: None,
            remote_root: None,
            endpoint_binary: None,
            remote_binary_path: None,
            ready_timeout_seconds: Some(15),
            owner_session: None,
        })
        .await
        .expect("timed-out target must be reusable and auto-prepare must download, verify, cache, and upload");
    assert_eq!(first.status.sandbox_id, "mock-sbx-2");
    assert_eq!(release.checksums_hits.load(Ordering::SeqCst), 1);
    assert_eq!(release.archive_hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        std::fs::read(&cache_path).expect("read cached dim-endpoint"),
        endpoint_payload
    );
    let uploaded = mock
        .uploads
        .lock()
        .unwrap()
        .get("/tmp/dim-endpoint")
        .cloned()
        .expect("default remoteBinaryPath must upload /tmp/dim-endpoint");
    assert!(
        uploaded
            .windows(endpoint_payload.len())
            .any(|window| window == endpoint_payload),
        "uploaded multipart payload must contain extracted dim-endpoint bytes"
    );

    let second = e2b
        .connect(E2bConnectRequest {
            name: "auto-box-2".into(),
            template: None,
            timeout_seconds: None,
            remote_root: None,
            endpoint_binary: None,
            remote_binary_path: None,
            ready_timeout_seconds: Some(15),
            owner_session: None,
        })
        .await
        .expect("second auto-prepare connect must reuse local cache for same source");
    assert_eq!(second.status.sandbox_id, "mock-sbx-3");
    assert_eq!(release.checksums_hits.load(Ordering::SeqCst), 1);
    assert_eq!(release.archive_hits.load(Ordering::SeqCst), 1);

    mock.uploads.lock().unwrap().clear();
    apply_sandbox_settings(
        &settings,
        &sandbox_settings,
        json!({
            "e2b": {
                "apiUrl": api_url,
                "sandboxUrl": sandbox_url,
                "apiKey": TEST_API_KEY,
                "timeoutSeconds": 60,
                "renewIntervalSeconds": 0,
                "endpointReleaseUrl": release_b_url,
                "remoteRoot": remote_dir.to_string_lossy()
            }
        }),
        true,
    )
    .await;

    let from_b = e2b
        .connect(E2bConnectRequest {
            name: "auto-box-b1".into(),
            template: None,
            timeout_seconds: None,
            remote_root: None,
            endpoint_binary: None,
            remote_binary_path: None,
            ready_timeout_seconds: Some(15),
            owner_session: None,
        })
        .await
        .expect(
            "switching endpointReleaseUrl to source B must fetch and upload B's verified bytes",
        );
    assert_eq!(from_b.status.sandbox_id, "mock-sbx-4");
    assert_eq!(release.checksums_b_hits.load(Ordering::SeqCst), 1);
    assert_eq!(release.archive_b_hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        std::fs::read(&cache_path_b).expect("read cached dim-endpoint for source B"),
        endpoint_payload_b
    );
    let uploaded_b = mock
        .uploads
        .lock()
        .unwrap()
        .get("/tmp/dim-endpoint")
        .cloned()
        .expect("source B must upload /tmp/dim-endpoint");
    assert!(
        uploaded_b
            .windows(endpoint_payload_b.len())
            .any(|window| window == endpoint_payload_b),
        "switching sources must upload source B's bytes, not cached source A"
    );

    let from_b_cached = e2b
        .connect(E2bConnectRequest {
            name: "auto-box-b2".into(),
            template: None,
            timeout_seconds: None,
            remote_root: None,
            endpoint_binary: None,
            remote_binary_path: None,
            ready_timeout_seconds: Some(15),
            owner_session: None,
        })
        .await
        .expect("reconnecting to source B must reuse source B cache");
    assert_eq!(from_b_cached.status.sandbox_id, "mock-sbx-5");
    assert_eq!(release.checksums_b_hits.load(Ordering::SeqCst), 1);
    assert_eq!(release.archive_b_hits.load(Ordering::SeqCst), 1);

    let created_before_bad_switch = mock.created.load(Ordering::SeqCst);
    apply_sandbox_settings(
        &settings,
        &sandbox_settings,
        json!({
            "e2b": {
                "apiUrl": api_url,
                "sandboxUrl": sandbox_url,
                "apiKey": TEST_API_KEY,
                "timeoutSeconds": 60,
                "renewIntervalSeconds": 0,
                "endpointReleaseUrl": format!("{release_origin}/releases-bad"),
                "remoteRoot": remote_dir.to_string_lossy()
            }
        }),
        true,
    )
    .await;
    let bad_switch_err = e2b
        .connect(E2bConnectRequest {
            name: "auto-box-bad-switch".into(),
            template: None,
            timeout_seconds: None,
            remote_root: None,
            endpoint_binary: None,
            remote_binary_path: None,
            ready_timeout_seconds: Some(15),
            owner_session: None,
        })
        .await
        .expect_err("switching to an unverified source must fail before sandbox creation");
    assert!(matches!(
        bad_switch_err,
        E2bEnvironmentError::EndpointPrepare(_)
    ));
    assert_eq!(
        mock.created.load(Ordering::SeqCst),
        created_before_bad_switch
    );

    let empty_err = e2b
        .connect(E2bConnectRequest {
            name: "empty-override".into(),
            template: None,
            timeout_seconds: None,
            remote_root: None,
            endpoint_binary: Some("   ".into()),
            remote_binary_path: None,
            ready_timeout_seconds: Some(15),
            owner_session: None,
        })
        .await
        .expect_err("whitespace endpointBinary override must be rejected");
    assert!(matches!(empty_err, E2bEnvironmentError::InvalidArgument(_)));

    for name in [
        "deadline-target",
        "auto-box-2",
        "auto-box-b1",
        "auto-box-b2",
    ] {
        assert!(
            e2b.disconnect(&MountTarget::remote(name).unwrap())
                .await
                .unwrap()
        );
    }
    assert_eq!(mock.killed.load(Ordering::SeqCst), 5);

    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&remote_dir);
}

#[tokio::test]
#[ignore = "requires E2B_API_KEY, E2B_API_URL, E2B_SANDBOX_URL, and DIM_E2B_ENDPOINT_BINARY"]
async fn live_e2b_sandbox_full_dim_remote_execution_environment() {
    let api_key = std::env::var("E2B_API_KEY").expect("E2B_API_KEY must be set");
    let api_url = std::env::var("E2B_API_URL").expect("E2B_API_URL must be set");
    let sandbox_url = std::env::var("E2B_SANDBOX_URL").expect("E2B_SANDBOX_URL must be set");
    let endpoint_binary =
        std::env::var("DIM_E2B_ENDPOINT_BINARY").expect("DIM_E2B_ENDPOINT_BINARY must be set");
    let template = std::env::var("E2B_TEMPLATE").unwrap_or_else(|_| "base".to_owned());

    let home = scratch_dir("live-e2b-home");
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

    let settings = server.service::<Settings>().expect("Settings");
    let sandbox_settings = server
        .service::<SandboxSettings>()
        .expect("SandboxSettings");
    let envs = server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments");
    let e2b = server
        .service::<E2bEnvironments>()
        .expect("E2bEnvironments");

    let cancel = CancellationToken::new();
    let initial = settings
        .read_user(
            ReadUser {
                source: SANDBOX_SOURCE.into(),
                scope: SettingsScope::User,
            },
            cancelled_on(&cancel),
        )
        .await
        .expect("read initial sandbox settings");

    let _updated = settings
        .replace_user(
            ReplaceUser {
                source: SANDBOX_SOURCE.into(),
                scope: SettingsScope::User,
                expected_revision: initial.revision,
                document: json!({
                    "e2b": {
                        "apiUrl": api_url,
                        "sandboxUrl": sandbox_url,
                        "apiKey": api_key,
                        "template": template,
                        "timeoutSeconds": 180,
                        "renewIntervalSeconds": 0,
                        "renewTimeoutSeconds": 600,
                        "endpointBinary": endpoint_binary,
                        "remoteBinaryPath": "/tmp/dimcode",
                        "remoteRoot": "/home/user"
                    }
                }),
            },
            cancelled_on(&cancel),
        )
        .await
        .expect("save sandbox settings");
    let agent_view = settings
        .agent_read(
            ReadUser {
                source: SANDBOX_SOURCE.into(),
                scope: SettingsScope::User,
            },
            cancelled_on(&cancel),
        )
        .await
        .expect("agent read sandbox settings");
    assert!(!agent_view.document.to_string().contains(&api_key));

    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    loop {
        if sandbox_settings.resolve_e2b().is_ok() {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let target = MountTarget::remote("e2b-live").unwrap();
    let connected = e2b
        .connect(E2bConnectRequest {
            name: "e2b-live".into(),
            template: None,
            timeout_seconds: None,
            remote_root: None,
            endpoint_binary: None,
            remote_binary_path: None,
            ready_timeout_seconds: Some(180),
            owner_session: None,
        })
        .await
        .expect("connect live e2b sandbox");

    async {
        assert_eq!(
            connected.environment.manifest.as_ref().unwrap().os,
            dim_agent_capabilities::host_platform::Os::Linux
        );
        assert!(envs.has_target(&MountTarget::Local));
        assert!(envs.has_target(&target));

        let info: Value = envs
            .call(&target, SERVICE_HOST_PLATFORM, "info", ())
            .await
            .expect("remote hostPlatform.info");
        assert_eq!(info["os"], json!("linux"));
        assert_eq!(info["home"], json!("/home/user"));

        let work_dir = "/home/user/dim-e2b-verify";
        let _: Value = envs
            .call(
                &target,
                SERVICE_FILE_STORAGE,
                "createDirectory",
                (json!({ "path": work_dir }),),
            )
            .await
            .expect("createDirectory in live E2B sandbox");

        let platform = envs
            .resolve(&target, SERVICE_HOST_PLATFORM)
            .expect("hostPlatform@e2b-live");
        let spawn_cancel = {
            let pending = SessionValue::future(std::future::pending::<
                Result<SessionValue, rutis_bridge::session::Error>,
            >());
            SessionValue::callback(move |_| Ok(pending.clone()))
        };
        let spawn_reply = settle(
            platform
                .invoke(
                    "spawn",
                    SessionValue::List(vec![
                        json!({
                            "taskId": "live-pwd",
                            "command": "pwd && uname -m",
                            "cwd": "/home/user",
                            "workspace": "/home/user",
                            "roots": [],
                            "outputDir": work_dir,
                            "timeoutMs": 15000
                        })
                        .into(),
                        spawn_cancel,
                    ]),
                )
                .expect("invoke remote spawn"),
        )
        .await
        .expect("remote spawn settles")
        .json()
        .expect("spawn json");
        assert_eq!(spawn_reply["taskId"], json!("live-pwd"));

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
                    SessionValue::List(vec![json!({ "taskId": "live-pwd" }).into(), wait_cancel]),
                )
                .expect("invoke remote wait"),
        )
        .await
        .expect("remote wait settles")
        .json()
        .expect("wait json");
        assert_eq!(wait_reply["status"], json!("exited"));
        let text = wait_reply["text"].as_str().unwrap_or("");
        assert!(
            text.contains("/home/user"),
            "unexpected pwd output: {text:?}"
        );
        assert!(text.contains("x86_64"), "unexpected arch output: {text:?}");

        let _: Value = envs
            .call(
                &target,
                SERVICE_HOST_PLATFORM,
                "settle",
                (json!({ "taskId": "live-pwd" }),),
            )
            .await
            .expect("settle live-pwd");

        e2b.set_timeout(&target, Duration::from_secs(600))
            .await
            .expect("renew live sandbox timeout to 600s");
    }
    .await;

    let disconnected = e2b
        .disconnect(&target)
        .await
        .expect("disconnect and kill live sandbox");
    assert!(disconnected);
    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&home);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owned_e2b_sandboxes_disconnect_on_session_detach_and_close() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;

    async fn rpc(
        stream: &mut BufReader<UnixStream>,
        id: &mut u64,
        method: &str,
        params: Value,
    ) -> Value {
        *id += 1;
        let target = *id;
        let req = json!({"jsonrpc": "2.0", "id": target, "method": method, "params": params});
        stream
            .get_mut()
            .write_all(format!("{req}\n").as_bytes())
            .await
            .unwrap();
        loop {
            let mut line = String::new();
            assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
            let msg: Value = serde_json::from_str(&line).unwrap();
            if msg.get("id") == Some(&json!(target)) {
                return msg;
            }
        }
    }

    let home = PathBuf::from("/tmp").join(format!("dim-e2b-own-{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&home).unwrap();
    let home = std::fs::canonicalize(&home).unwrap();
    let local_dir = home.join("local");
    let remote_dir = home.join("remote");
    std::fs::create_dir_all(&local_dir).unwrap();
    std::fs::create_dir_all(&remote_dir).unwrap();
    let fake_binary = home.join("fake-dim-endpoint");
    std::fs::write(&fake_binary, b"fake-endpoint-binary").unwrap();

    let (api_url, sandbox_url, mock) = start_mock_e2b(remote_dir.clone()).await;
    let rust_home = home.join("rust");
    std::fs::create_dir_all(&rust_home).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&rust_home, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let sock = rust_home.join("server.sock");
    let models = dim_agent_aimux::AimuxModels::from_config(
        serde_json::from_value::<dim_agent_aimux::config::ModelConfigFile>(json!({
            "defaultModel": {"providerId": "local", "modelId": "scripted"},
            "providers": [{
                "id": "local",
                "kind": "openai-compatible",
                "baseUrl": "http://127.0.0.1:1/v1",
                "models": [{
                    "id": "scripted",
                    "contextWindow": 128000,
                    "maxOutputTokens": 4096,
                    "config": {"maxTokens": 64}
                }]
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let mut builder =
        dim_agent_runtime::AgentBuilder::new(dim_agent_runtime::AgentConfig::default());
    dim_agent_capabilities::defaults::install_local_execution(
        &mut builder,
        dim_agent_capabilities::model_provider::ModelProviderPlugin::new,
        dim_agent_capabilities::workspace_tools::WorkspaceToolsConfig {
            boundary: None,
            output_root: home.join("outputs"),
        },
        Default::default(),
    );
    dim_agent_capabilities::defaults::mock_model_hosts(&mut builder);
    dim_app_server::permissions::rules::install(&mut builder);
    dim_app_server::permissions::session_grants::install(&mut builder);
    dim_agent_capabilities::permission::file_access::install(&mut builder);
    let server = serve(
        builder,
        ServerConfig {
            unix_path: Some(sock.clone()),
            websocket_address: None,
            target_home: Some(home.join("rust")),
            platform_home: Some(home.clone()),
            file_roots: vec![local_dir.clone()],
            model_catalog: Some(Arc::new(models)),
            startup_timeout: Duration::from_secs(30),
            ..ServerConfig::default()
        },
    )
    .await
    .expect("start app server");
    let settings = server.service::<Settings>().expect("Settings");
    let cancel = CancellationToken::new();
    let initial = settings
        .read_user(
            ReadUser {
                source: SANDBOX_SOURCE.into(),
                scope: SettingsScope::User,
            },
            cancelled_on(&cancel),
        )
        .await
        .expect("read initial sandbox settings");
    settings
        .replace_user(
            ReplaceUser {
                source: SANDBOX_SOURCE.into(),
                scope: SettingsScope::User,
                expected_revision: initial.revision,
                document: json!({
                    "e2b": {
                        "apiUrl": api_url,
                        "sandboxUrl": sandbox_url,
                        "apiKey": TEST_API_KEY,
                        "template": "base",
                        "timeoutSeconds": 60,
                        "renewIntervalSeconds": 0,
                        "renewTimeoutSeconds": 600,
                        "endpointBinary": fake_binary.to_string_lossy(),
                        "remoteBinaryPath": "/tmp/dimcode",
                        "remoteRoot": remote_dir.to_string_lossy(),
                    }
                }),
            },
            cancelled_on(&cancel),
        )
        .await
        .expect("save sandbox settings");

    let sandbox_settings = server
        .service::<SandboxSettings>()
        .expect("SandboxSettings");
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while sandbox_settings.resolve_e2b().is_err() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for sandbox settings refresh"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let e2b = server
        .service::<E2bEnvironments>()
        .expect("E2bEnvironments");
    for name in ["owned-detach", "owned-close", "shared-keep"] {
        e2b.connect(E2bConnectRequest {
            name: name.into(),
            template: None,
            timeout_seconds: None,
            remote_root: None,
            endpoint_binary: None,
            remote_binary_path: None,
            ready_timeout_seconds: Some(15),
            owner_session: None,
        })
        .await
        .expect("connect mock sandbox");
    }

    let mut stream = BufReader::new(UnixStream::connect(&sock).await.unwrap());
    let mut id = 0;
    let hello = rpc(
        &mut stream,
        &mut id,
        "hello",
        json!({"protocolVersion": 4, "clientKind": "other"}),
    )
    .await;
    assert!(hello.get("error").is_none(), "{hello}");

    let created = rpc(
        &mut stream,
        &mut id,
        "session.create",
        json!({
            "cwd": local_dir,
            "envs": [
                {"target": "local"},
                {"target": "owned-detach", "owner": true},
                {"target": "owned-close", "owner": true},
                {"target": "shared-keep", "owner": false}
            ],
            "defaultEnv": "owned-detach"
        }),
    )
    .await;
    let sid = created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();

    let detached = rpc(
        &mut stream,
        &mut id,
        "session.env.detach",
        json!({"sessionId": sid, "target": "owned-detach"}),
    )
    .await;
    assert!(detached.get("error").is_none(), "{detached}");
    assert_eq!(mock.killed.load(Ordering::SeqCst), 1);
    let active_after_detach: Vec<String> = e2b
        .status()
        .await
        .into_iter()
        .map(|entry| entry.target.as_str().to_owned())
        .collect();
    assert!(
        !active_after_detach
            .iter()
            .any(|name| name == "owned-detach")
    );
    assert!(active_after_detach.iter().any(|name| name == "owned-close"));
    assert!(active_after_detach.iter().any(|name| name == "shared-keep"));

    let closed = rpc(
        &mut stream,
        &mut id,
        "session.close",
        json!({"sessionId": sid}),
    )
    .await;
    assert!(closed.get("error").is_none(), "{closed}");
    assert_eq!(mock.killed.load(Ordering::SeqCst), 2);
    let active_after_close: Vec<String> = e2b
        .status()
        .await
        .into_iter()
        .map(|entry| entry.target.as_str().to_owned())
        .collect();
    assert!(!active_after_close.iter().any(|name| name == "owned-close"));
    assert!(active_after_close.iter().any(|name| name == "shared-keep"));

    assert!(
        e2b.disconnect(&MountTarget::remote("shared-keep").unwrap())
            .await
            .unwrap()
    );

    mock.pause_next_start.store(true, Ordering::SeqCst);
    let e2b_connect = e2b.clone();
    let inflight = tokio::spawn(async move {
        e2b_connect
            .connect(E2bConnectRequest {
                name: "inflight-bind".into(),
                template: None,
                timeout_seconds: None,
                remote_root: None,
                endpoint_binary: None,
                remote_binary_path: None,
                ready_timeout_seconds: Some(15),
                owner_session: None,
            })
            .await
    });
    tokio::time::timeout(WAIT_TIMEOUT, mock.start_paused.notified())
        .await
        .expect("connect must pause during startup");
    let inflight_target = MountTarget::remote("inflight-bind").unwrap();
    assert!(e2b.bind_owner_session(&inflight_target, "sess-inflight".into()));
    mock.resume_start.notify_one();
    let connected = inflight
        .await
        .unwrap()
        .expect("connect with in-flight bind succeeds");
    assert_eq!(
        connected.status.owner_session.as_deref(),
        Some("sess-inflight"),
        "bind made during Connecting must survive commit"
    );
    assert!(
        !e2b.disconnect_if_owned_by(&inflight_target, "other-session")
            .await
            .unwrap(),
        "other session must not disconnect a sandbox it does not own"
    );
    e2b.disconnect_owned_by("other-session").await;
    assert!(
        e2b.status()
            .await
            .iter()
            .any(|entry| entry.target == inflight_target),
        "disconnect_owned_by for another session must preserve replacement"
    );
    assert!(
        e2b.disconnect_if_owned_by(&inflight_target, "sess-inflight")
            .await
            .unwrap()
    );

    assert!(
        hello["result"]["features"]
            .as_array()
            .unwrap()
            .iter()
            .any(|feature| feature == "session.env.provision.e2b"),
        "hello must advertise session.env.provision.e2b when E2B is enabled: {hello}"
    );

    let created_before = mock.created.load(Ordering::SeqCst);
    let invalid_local = rpc(
        &mut stream,
        &mut id,
        "session.create",
        json!({
            "cwd": local_dir,
            "envs": [{"target": "local", "provision": "e2b"}]
        }),
    )
    .await;
    assert_eq!(invalid_local["error"]["code"], -32602, "{invalid_local}");

    let invalid_dup = rpc(
        &mut stream,
        &mut id,
        "session.create",
        json!({
            "cwd": local_dir,
            "envs": [
                {"target": "e2b-dup", "provision": "e2b"},
                {"target": "e2b-dup", "provision": "e2b"}
            ]
        }),
    )
    .await;
    assert_eq!(invalid_dup["error"]["code"], -32602, "{invalid_dup}");

    let invalid_model = rpc(
        &mut stream,
        &mut id,
        "session.create",
        json!({
            "cwd": local_dir,
            "envs": [{"target": "e2b-badmodel", "provision": "e2b"}],
            "model": {"provider": "unknown-provider", "modelId": "unknown-model"}
        }),
    )
    .await;
    assert!(invalid_model.get("error").is_some(), "{invalid_model}");
    assert_eq!(
        mock.created.load(Ordering::SeqCst),
        created_before,
        "invalid session.create parameters must fail before provisioning any E2B sandbox"
    );

    e2b.connect(E2bConnectRequest {
        name: "already-busy".into(),
        template: None,
        timeout_seconds: None,
        remote_root: None,
        endpoint_binary: None,
        remote_binary_path: None,
        ready_timeout_seconds: Some(15),
        owner_session: None,
    })
    .await
    .expect("connect standalone busy target");
    let killed_before_rollback = mock.killed.load(Ordering::SeqCst);
    let failed_second = rpc(
        &mut stream,
        &mut id,
        "session.create",
        json!({
            "cwd": local_dir,
            "envs": [
                {"target": "e2b-rollback-1", "provision": "e2b"},
                {"target": "already-busy", "provision": "e2b"}
            ],
            "defaultEnv": "e2b-rollback-1"
        }),
    )
    .await;
    assert_eq!(
        failed_second["error"]["data"]["appError"], "e2b_already_connected",
        "{failed_second}"
    );
    assert_eq!(
        mock.killed.load(Ordering::SeqCst),
        killed_before_rollback + 1,
        "failed second E2B provision in session.create must roll back the first sandbox"
    );
    let active_after_rollback: Vec<String> = e2b
        .status()
        .await
        .into_iter()
        .map(|entry| entry.target.as_str().to_owned())
        .collect();
    assert!(
        !active_after_rollback
            .iter()
            .any(|name| name == "e2b-rollback-1"),
        "{active_after_rollback:?}"
    );
    assert!(
        active_after_rollback
            .iter()
            .any(|name| name == "already-busy"),
        "{active_after_rollback:?}"
    );
    assert!(
        e2b.disconnect(&MountTarget::remote("already-busy").unwrap())
            .await
            .unwrap()
    );

    let atomic_created = rpc(
        &mut stream,
        &mut id,
        "session.create",
        json!({
            "cwd": local_dir,
            "envs": [
                {"target": "local"},
                {"target": "e2b-atomic-1", "provision": "e2b"}
            ],
            "defaultEnv": "e2b-atomic-1"
        }),
    )
    .await;
    let sid_atomic = atomic_created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{atomic_created}"))
        .to_owned();
    let atomic_envs = rpc(
        &mut stream,
        &mut id,
        "session.env.get",
        json!({"sessionId": sid_atomic}),
    )
    .await;
    assert_eq!(
        atomic_envs["result"]["defaultEnv"], "e2b-atomic-1",
        "{atomic_envs}"
    );
    let atomic_entry = atomic_envs["result"]["envs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["target"] == "e2b-atomic-1")
        .expect("provisioned sandbox present in session.env.get");
    assert_eq!(atomic_entry["online"], true);
    assert_eq!(atomic_entry["cwd"], remote_dir.to_string_lossy().as_ref());
    assert!(e2b.is_owned_by(&MountTarget::remote("e2b-atomic-1").unwrap(), &sid_atomic));

    let refused_mark = rpc(
        &mut stream,
        &mut id,
        "session.env.attach",
        json!({
            "sessionId":sid_atomic,"target":"e2b-atomic-1","cwd":remote_dir,"onDemand":true
        }),
    )
    .await;
    assert_eq!(
        refused_mark["error"]["code"], -32602,
        "a target E2B holds must refuse an explicit mark: {refused_mark}"
    );

    let lazy_marked = rpc(
        &mut stream,
        &mut id,
        "session.env.attach",
        json!({
            "sessionId":sid_atomic,"target":"lazy","cwd":remote_dir,"onDemand":true
        }),
    )
    .await;
    assert!(lazy_marked.get("error").is_none(), "{lazy_marked}");
    let lazy_connected = rpc(
        &mut stream,
        &mut id,
        "environments.e2b.connect",
        json!({"name":"lazy","ownerSession":sid_atomic}),
    )
    .await;
    assert!(lazy_connected.get("error").is_none(), "{lazy_connected}");
    let lazy_attached = rpc(
        &mut stream,
        &mut id,
        "session.env.attach",
        json!({"sessionId":sid_atomic,"target":"lazy","owner":true,"makeDefault":true}),
    )
    .await;
    assert!(lazy_attached.get("error").is_none(), "{lazy_attached}");
    let lazy_entry = |reply: &Value| {
        reply["result"]["envs"]
            .as_array()
            .and_then(|entries| entries.iter().find(|entry| entry["target"] == "lazy"))
            .cloned()
            .expect("the lazy environment in session.env.get")
    };
    let owned = lazy_entry(&lazy_attached);
    assert_eq!(owned["online"], true, "{owned}");
    assert_eq!(owned["onDemand"], true, "{owned}");
    let lazy_disconnected = rpc(
        &mut stream,
        &mut id,
        "environments.e2b.disconnect",
        json!({"name":"lazy"}),
    )
    .await;
    assert!(
        lazy_disconnected.get("error").is_none(),
        "{lazy_disconnected}"
    );
    let idle = rpc(
        &mut stream,
        &mut id,
        "session.env.get",
        json!({"sessionId":sid_atomic}),
    )
    .await;
    let reclaimed = lazy_entry(&idle);
    assert_eq!(reclaimed["online"], false, "{reclaimed}");
    assert_eq!(reclaimed["onDemand"], true, "{reclaimed}");

    let atomic_attached = rpc(
        &mut stream,
        &mut id,
        "session.env.attach",
        json!({
            "sessionId": sid_atomic,
            "provision": "e2b",
            "makeDefault": true
        }),
    )
    .await;
    assert!(atomic_attached.get("error").is_none(), "{atomic_attached}");
    let attached_default = atomic_attached["result"]["defaultEnv"]
        .as_str()
        .expect("server-generated defaultEnv")
        .to_owned();
    assert!(
        attached_default.starts_with("e2b-") && attached_default != "e2b-atomic-1",
        "{atomic_attached}"
    );
    assert!(e2b.is_owned_by(
        &MountTarget::remote(&attached_default).unwrap(),
        &sid_atomic
    ));

    let killed_before_close = mock.killed.load(Ordering::SeqCst);
    let closed_atomic = rpc(
        &mut stream,
        &mut id,
        "session.close",
        json!({"sessionId": sid_atomic}),
    )
    .await;
    assert!(closed_atomic.get("error").is_none(), "{closed_atomic}");
    assert_eq!(
        mock.killed.load(Ordering::SeqCst),
        killed_before_close + 2,
        "closing session must destroy all server-provisioned E2B sandboxes"
    );
    assert!(e2b.status().await.is_empty());

    let mut stream2 = BufReader::new(UnixStream::connect(&sock).await.unwrap());
    let mut id2 = 0;
    let hello2 = rpc(
        &mut stream2,
        &mut id2,
        "hello",
        json!({"protocolVersion": 4, "clientKind": "other"}),
    )
    .await;
    assert!(hello2.get("error").is_none(), "{hello2}");

    mock.pause_next_start.store(true, Ordering::SeqCst);
    let first_paused = mock.start_paused.notified();
    tokio::pin!(first_paused);
    first_paused.as_mut().enable();

    let pending_local_dir = local_dir.clone();
    let create_pending = tokio::spawn(async move {
        let reply = rpc(
            &mut stream2,
            &mut id2,
            "session.create",
            json!({
                "cwd": pending_local_dir,
                "envs": [
                    {"target": "e2b-pending-1", "provision": "e2b"},
                    {"target": "e2b-pending-2", "provision": "e2b"}
                ],
                "defaultEnv": "e2b-pending-1"
            }),
        )
        .await;
        (stream2, id2, reply)
    });

    tokio::time::timeout(WAIT_TIMEOUT, first_paused)
        .await
        .expect("first provisioned sandbox must pause during Connecting");

    let killed_before_pending_reject = mock.killed.load(Ordering::SeqCst);
    let reject_connecting = rpc(
        &mut stream,
        &mut id,
        "environments.e2b.disconnect",
        json!({"name": "e2b-pending-1"}),
    )
    .await;
    assert_eq!(
        reject_connecting["error"]["data"]["appError"], "e2b_provisioning_in_progress",
        "{reject_connecting}"
    );

    let second_paused = mock.start_paused.notified();
    tokio::pin!(second_paused);
    second_paused.as_mut().enable();
    mock.pause_next_start.store(true, Ordering::SeqCst);
    mock.resume_start.notify_one();

    tokio::time::timeout(WAIT_TIMEOUT, second_paused)
        .await
        .expect("second provisioned sandbox must pause after first connects");

    let reject_connected = rpc(
        &mut stream,
        &mut id,
        "environments.e2b.disconnect",
        json!({"name": "e2b-pending-1"}),
    )
    .await;
    assert_eq!(
        reject_connected["error"]["data"]["appError"], "e2b_provisioning_in_progress",
        "{reject_connected}"
    );
    let reject_second_connecting = rpc(
        &mut stream,
        &mut id,
        "environments.e2b.disconnect",
        json!({"name": "e2b-pending-2"}),
    )
    .await;
    assert_eq!(
        reject_second_connecting["error"]["data"]["appError"], "e2b_provisioning_in_progress",
        "{reject_second_connecting}"
    );
    assert_eq!(
        mock.killed.load(Ordering::SeqCst),
        killed_before_pending_reject,
        "rejected external disconnects must not destroy in-flight sandboxes"
    );

    mock.resume_start.notify_one();
    let (_stream2, _id2, pending_created) = tokio::time::timeout(WAIT_TIMEOUT, create_pending)
        .await
        .expect("session.create must finish once second sandbox resumes")
        .unwrap();
    let sid_pending = pending_created["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{pending_created}"))
        .to_owned();
    assert!(e2b.is_owned_by(&MountTarget::remote("e2b-pending-1").unwrap(), &sid_pending));
    assert!(e2b.is_owned_by(&MountTarget::remote("e2b-pending-2").unwrap(), &sid_pending));

    let pending_envs = rpc(
        &mut stream,
        &mut id,
        "session.env.get",
        json!({"sessionId": sid_pending}),
    )
    .await;
    assert_eq!(
        pending_envs["result"]["defaultEnv"], "e2b-pending-1",
        "{pending_envs}"
    );
    for expected in ["e2b-pending-1", "e2b-pending-2"] {
        let entry = pending_envs["result"]["envs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["target"] == expected)
            .unwrap_or_else(|| panic!("missing {expected} in {pending_envs}"));
        assert_eq!(entry["online"], true, "{pending_envs}");
    }

    let killed_before_pending_close = mock.killed.load(Ordering::SeqCst);
    let closed_pending = rpc(
        &mut stream,
        &mut id,
        "session.close",
        json!({"sessionId": sid_pending}),
    )
    .await;
    assert!(closed_pending.get("error").is_none(), "{closed_pending}");
    assert_eq!(
        mock.killed.load(Ordering::SeqCst),
        killed_before_pending_close + 2,
        "closing session must destroy both committed sandboxes"
    );
    assert!(e2b.status().await.is_empty());

    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&home);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2b_session_create_rollback_surfaces_rejected_delete_and_clears_confirmed_delete() {
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;

    async fn rpc(
        stream: &mut BufReader<UnixStream>,
        id: &mut u64,
        method: &str,
        params: Value,
    ) -> Value {
        *id += 1;
        let current = *id;
        let line = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": current,
            "method": method,
            "params": params
        }))
        .unwrap();
        stream.get_mut().write_all(line.as_bytes()).await.unwrap();
        stream.get_mut().write_all(b"\n").await.unwrap();
        loop {
            let mut reply = String::new();
            let read = stream.read_line(&mut reply).await.unwrap();
            assert!(read > 0, "server closed stream while awaiting {method}");
            let value: Value = serde_json::from_str(&reply).unwrap();
            if value.get("id").and_then(Value::as_u64) == Some(current) {
                return value;
            }
        }
    }

    for (mode, target_name) in [
        (MockKillMode::First204Then503, "e2b-rollback-204"),
        (MockKillMode::First404, "e2b-rollback-404"),
        (MockKillMode::Always503, "e2b-rollback-503"),
    ] {
        let home = PathBuf::from("/tmp").join(format!("dim-e2b-rb-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&home).unwrap();
        let home = std::fs::canonicalize(&home).unwrap();
        let local_dir = home.join("local");
        let remote_dir = home.join("remote");
        let rust_home = home.join("rust");
        std::fs::create_dir_all(&local_dir).unwrap();
        std::fs::create_dir_all(&remote_dir).unwrap();
        std::fs::create_dir_all(&rust_home).unwrap();
        std::fs::set_permissions(&rust_home, std::fs::Permissions::from_mode(0o700)).unwrap();
        let (api_url, sandbox_url, mock) = start_mock_e2b(remote_dir.clone()).await;
        let sock = rust_home.join("server.sock");
        let models = dim_agent_aimux::AimuxModels::from_config(
            serde_json::from_value::<dim_agent_aimux::config::ModelConfigFile>(json!({
                "defaultModel": {"providerId": "local", "modelId": "scripted"},
                "providers": [{
                    "id": "local",
                    "kind": "openai-compatible",
                    "baseUrl": "http://127.0.0.1:1/v1",
                    "models": [{
                        "id": "scripted",
                        "contextWindow": 128000,
                        "maxOutputTokens": 4096,
                        "config": {"maxTokens": 64}
                    }]
                }]
            }))
            .unwrap(),
        )
        .unwrap();

        let config = ServerConfig {
            unix_path: Some(sock.clone()),
            websocket_address: None,
            target_home: Some(rust_home),
            platform_home: Some(home.clone()),
            file_roots: vec![local_dir.clone()],
            model_catalog: Some(Arc::new(models)),
            startup_timeout: Duration::from_secs(30),
            ..ServerConfig::default()
        };
        let builder =
            dim_agent_runtime::AgentBuilder::new(dim_agent_runtime::AgentConfig::default());
        let server = serve(builder, config).await.expect("start app server");

        let settings = server.service::<Settings>().unwrap();
        let sandbox_settings = server.service::<SandboxSettings>().unwrap();
        let envs = server.service::<ExecutionEnvironments>().unwrap();
        let e2b = server.service::<E2bEnvironments>().unwrap();

        apply_sandbox_settings(
            &settings,
            &sandbox_settings,
            json!({
                "e2b": {
                    "apiUrl": api_url,
                    "sandboxUrl": sandbox_url,
                    "apiKey": TEST_API_KEY,
                    "template": "base",
                    "timeoutSeconds": 60,
                    "renewIntervalSeconds": 0,
                    "renewTimeoutSeconds": 600,
                    "endpointBinary": "preinstalled",
                    "remoteRoot": remote_dir.to_string_lossy()
                }
            }),
            true,
        )
        .await;

        e2b.connect(E2bConnectRequest {
            name: "already-busy".into(),
            template: None,
            timeout_seconds: None,
            remote_root: None,
            endpoint_binary: None,
            remote_binary_path: None,
            ready_timeout_seconds: Some(15),
            owner_session: None,
        })
        .await
        .expect("connect standalone busy target");

        let mut stream = BufReader::new(UnixStream::connect(&sock).await.unwrap());
        let mut id = 0;
        let hello = rpc(
            &mut stream,
            &mut id,
            "hello",
            json!({"protocolVersion": 4, "clientKind": "other"}),
        )
        .await;
        assert!(hello.get("error").is_none(), "{hello}");

        *mock.kill_mode.lock().unwrap() = mode;
        let attempts_before = mock.kill_attempts.load(Ordering::SeqCst);
        let killed_before = mock.killed.load(Ordering::SeqCst);
        let failed = rpc(
            &mut stream,
            &mut id,
            "session.create",
            json!({
                "cwd": local_dir,
                "envs": [
                    {"target": target_name, "provision": "e2b"},
                    {"target": "already-busy", "provision": "e2b"}
                ],
                "defaultEnv": target_name
            }),
        )
        .await;
        assert_eq!(
            failed["error"]["data"]["appError"], "e2b_already_connected",
            "{failed}"
        );

        assert_eq!(
            mock.kill_attempts.load(Ordering::SeqCst),
            attempts_before + 1,
            "E2B rollback for {target_name} must issue exactly one DELETE request"
        );
        let unresolved = envs.unresolved_rollbacks();
        match mode {
            MockKillMode::Always503 => {
                assert_eq!(mock.killed.load(Ordering::SeqCst), killed_before);
                assert_eq!(unresolved.len(), 1, "{unresolved:?}");
                assert!(
                    unresolved[0].contains("e2b@e2b-rollback-503") && unresolved[0].contains("503"),
                    "rejected E2B DELETE must stay unresolved with target and status: {unresolved:?}"
                );
                assert!(
                    mock.live_sandboxes.lock().unwrap().contains("mock-sbx-2"),
                    "sandbox whose DELETE returned 503 remains live"
                );
            }
            MockKillMode::First204Then503 => {
                assert_eq!(mock.killed.load(Ordering::SeqCst), killed_before + 1);
                assert!(
                    unresolved.is_empty(),
                    "first confirmed 204 DELETE must clear unresolved_rollbacks even if follow-up DELETE would 503: {unresolved:?}"
                );
                *mock.kill_mode.lock().unwrap() = MockKillMode::First204Then503;
                let teardown_attempts_before = mock.kill_attempts.load(Ordering::SeqCst);
                let teardown_killed_before = mock.killed.load(Ordering::SeqCst);
                let busy_target = MountTarget::remote("already-busy").unwrap();
                let torn_down = envs
                    .teardown_target(&busy_target)
                    .await
                    .expect("teardown must trust first 204 DELETE without redundant second DELETE");
                assert!(torn_down);
                assert_eq!(
                    mock.kill_attempts.load(Ordering::SeqCst),
                    teardown_attempts_before + 1,
                    "teardown must issue exactly one DELETE request"
                );
                assert_eq!(
                    mock.killed.load(Ordering::SeqCst),
                    teardown_killed_before + 1
                );
            }
            MockKillMode::First404 => {
                assert!(
                    unresolved.is_empty(),
                    "first confirmed 404 DELETE must clear unresolved_rollbacks without redundant second DELETE: {unresolved:?}"
                );
                *mock.kill_mode.lock().unwrap() = MockKillMode::Normal;
            }
            MockKillMode::Normal => unreachable!(),
        }

        server.shutdown();
        let join_result = server.join().await;
        if mode == MockKillMode::Always503 {
            let err = join_result.expect_err(
                "server.join must surface rejected E2B rollback DELETE instead of graceful exit",
            );
            let message = err.to_string();
            assert!(
                message.contains("e2b@e2b-rollback-503") && message.contains("503"),
                "shutdown error must name failed E2B rollback target and HTTP 503: {message}"
            );
        } else {
            join_result.expect("confirmed E2B rollback must shut down gracefully");
        }
        let _ = std::fs::remove_dir_all(&home);
    }
}

#[tokio::test]
async fn e2b_connect_cleans_up_allocated_sandbox_when_envd_url_resolution_fails() {
    let home = scratch_dir("missing-domain-home");
    let remote_dir = scratch_dir("missing-domain-remote");
    let (api_url, _sandbox_url, mock) = start_mock_e2b(remote_dir.clone()).await;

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

    let settings = server.service::<Settings>().unwrap();
    let sandbox_settings = server.service::<SandboxSettings>().unwrap();
    let e2b = server.service::<E2bEnvironments>().unwrap();

    apply_sandbox_settings(
        &settings,
        &sandbox_settings,
        json!({
            "e2b": {
                "apiUrl": api_url,
                "apiKey": TEST_API_KEY,
                "template": "base",
                "timeoutSeconds": 60,
                "renewIntervalSeconds": 0,
                "renewTimeoutSeconds": 600,
                "endpointBinary": "preinstalled",
                "remoteRoot": remote_dir.to_string_lossy()
            }
        }),
        true,
    )
    .await;

    *mock.kill_mode.lock().unwrap() = MockKillMode::First204Then503;
    let err = e2b
        .connect(E2bConnectRequest {
            name: "missing-domain-ok".into(),
            template: None,
            timeout_seconds: None,
            remote_root: None,
            endpoint_binary: None,
            remote_binary_path: None,
            ready_timeout_seconds: Some(15),
            owner_session: None,
        })
        .await
        .expect_err("missing sandboxUrl and provider domain must fail connect");
    let message = err.to_string();
    assert!(
        message.contains("neither sandbox_url nor sandbox domain was provided"),
        "expected envd URL resolution error, got: {message}"
    );
    assert!(
        !message.contains("503"),
        "confirmed 204 DELETE must not be followed by a second DELETE: {message}"
    );
    assert_eq!(mock.created.load(Ordering::SeqCst), 1);
    assert_eq!(
        mock.kill_attempts.load(Ordering::SeqCst),
        1,
        "allocated sandbox must be deleted exactly once when envd URL resolution fails"
    );
    assert_eq!(mock.killed.load(Ordering::SeqCst), 1);
    assert!(
        mock.live_sandboxes.lock().unwrap().is_empty(),
        "no live sandbox may remain after failed envd URL resolution"
    );
    assert!(e2b.status().await.is_empty());

    *mock.kill_mode.lock().unwrap() = MockKillMode::Always503;
    let err_503 = e2b
        .connect(E2bConnectRequest {
            name: "missing-domain-503".into(),
            template: None,
            timeout_seconds: None,
            remote_root: None,
            endpoint_binary: None,
            remote_binary_path: None,
            ready_timeout_seconds: Some(15),
            owner_session: None,
        })
        .await
        .expect_err("missing domain with failing cleanup DELETE must fail connect");
    let message_503 = err_503.to_string();
    assert!(
        message_503.contains("neither sandbox_url nor sandbox domain was provided")
            && message_503.contains("503"),
        "failed cleanup DELETE must be surfaced alongside envd URL resolution error: {message_503}"
    );
    assert_eq!(mock.created.load(Ordering::SeqCst), 2);
    assert_eq!(mock.kill_attempts.load(Ordering::SeqCst), 2);
    assert_eq!(mock.killed.load(Ordering::SeqCst), 1);
    assert!(
        mock.live_sandboxes.lock().unwrap().contains("mock-sbx-2"),
        "sandbox whose cleanup DELETE returned 503 remains live"
    );
    assert!(e2b.status().await.is_empty());

    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&remote_dir);
}

pub(super) async fn prepare_mock_e2b(server: &dim_app_server::RunningServer, remote_dir: PathBuf) {
    let fake_binary = remote_dir.join("fake-dim-endpoint");
    std::fs::write(&fake_binary, b"fake-endpoint-binary").unwrap();
    let (api_url, sandbox_url, _) = start_mock_e2b(remote_dir.clone()).await;
    let settings = server.service::<Settings>().expect("Settings");
    let cancel = CancellationToken::new();
    let initial = settings
        .read_user(
            ReadUser {
                source: SANDBOX_SOURCE.into(),
                scope: SettingsScope::User,
            },
            cancelled_on(&cancel),
        )
        .await
        .expect("read initial sandbox settings");
    settings
        .replace_user(
            ReplaceUser {
                source: SANDBOX_SOURCE.into(),
                scope: SettingsScope::User,
                expected_revision: initial.revision,
                document: json!({
                    "e2b": {
                        "apiUrl": api_url,
                        "sandboxUrl": sandbox_url,
                        "apiKey": TEST_API_KEY,
                        "template": "base",
                        "timeoutSeconds": 60,
                        "renewIntervalSeconds": 0,
                        "renewTimeoutSeconds": 600,
                        "endpointBinary": fake_binary.to_string_lossy(),
                        "remoteBinaryPath": "/tmp/dimcode",
                        "remoteRoot": remote_dir.to_string_lossy(),
                    }
                }),
            },
            cancelled_on(&cancel),
        )
        .await
        .expect("save sandbox settings");

    let sandbox_settings = server
        .service::<SandboxSettings>()
        .expect("SandboxSettings");
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while sandbox_settings.resolve_e2b().is_err() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for sandbox settings refresh"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn default_endpoint_release_and_elf_contract_are_enforced() {
    use dim_app_server::environment::sandbox_settings::{
        ENDPOINT_CONTRACT, default_endpoint_release_version,
    };
    assert_eq!(
        default_endpoint_release_version("0.1.0-alpha.42"),
        "0.1.0-alpha.43"
    );
    assert_eq!(
        default_endpoint_release_version("0.1.0-alpha.43"),
        "0.1.0-alpha.43"
    );
    assert_eq!(
        default_endpoint_release_version("0.6.0-beta.0"),
        "0.6.0-beta.1"
    );
    assert_eq!(
        default_endpoint_release_version("0.6.0-beta.1"),
        "0.6.0-beta.1"
    );

    for bad_tag in ["v0.1.0-alpha.42", "v0.6.0-beta.0"] {
        let bad_url = format!("https://github.com/arcships/dim/releases/download/{bad_tag}");
        let doc: dim_app_server::environment::sandbox_settings::SandboxDocument =
            serde_json::from_value(json!({
                "e2b": {
                    "apiUrl": "https://api.example.test",
                    "sandboxUrl": "https://sandbox.example.test",
                    "apiKey": TEST_API_KEY,
                    "endpointBinary": "preinstalled",
                    "endpointReleaseUrl": bad_url,
                }
            }))
            .unwrap();
        assert!(
            dim_app_server::environment::sandbox_settings::SandboxSettings::new(doc)
                .resolve_e2b()
                .is_ok(),
            "unused endpointReleaseUrl for {bad_tag} must not reject preinstalled endpointBinary"
        );
    }

    let home = std::env::temp_dir().join(format!("dim-e2b-contract-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    let legacy_elf = home.join("legacy-dim-endpoint");
    let mut legacy = vec![0x7f, b'E', b'L', b'F', 2, 1, 1, 0];
    legacy.resize(20, 0);
    legacy[18..20].copy_from_slice(&62u16.to_le_bytes());
    legacy.extend_from_slice(b"fsHost");
    std::fs::write(&legacy_elf, legacy).unwrap();

    let remote_dir = home.join("remote");
    std::fs::create_dir_all(&remote_dir).unwrap();
    let (api_url, sandbox_url, mock) = start_mock_e2b(remote_dir.clone()).await;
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
    let settings = server.service::<Settings>().expect("Settings");
    let sandbox_settings = server
        .service::<SandboxSettings>()
        .expect("SandboxSettings");
    let e2b = server
        .service::<E2bEnvironments>()
        .expect("E2bEnvironments");
    apply_sandbox_settings(
        &settings,
        &sandbox_settings,
        json!({
            "e2b": {
                "apiUrl": api_url,
                "sandboxUrl": sandbox_url,
                "apiKey": TEST_API_KEY,
                "timeoutSeconds": 60,
                "renewIntervalSeconds": 0,
                "endpointBinary": "auto",
                "endpointReleaseUrl": "https://github.com/arcships/dim/releases/download/v0.1.0-alpha.42",
                "remoteRoot": remote_dir.to_string_lossy(),
            }
        }),
        true,
    )
    .await;
    let auto_error = e2b
        .connect(E2bConnectRequest {
            name: "old-auto-tag".into(),
            template: None,
            timeout_seconds: None,
            remote_root: None,
            endpoint_binary: None,
            remote_binary_path: None,
            ready_timeout_seconds: Some(15),
            owner_session: None,
        })
        .await
        .unwrap_err();
    assert!(
        auto_error.to_string().contains(ENDPOINT_CONTRACT),
        "expected incompatible auto release rejection, got {auto_error}"
    );
    let error = e2b
        .connect(E2bConnectRequest {
            name: "legacy-elf".into(),
            template: None,
            timeout_seconds: None,
            remote_root: None,
            endpoint_binary: Some(legacy_elf.to_string_lossy().into_owned()),
            remote_binary_path: None,
            ready_timeout_seconds: Some(15),
            owner_session: None,
        })
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains(ENDPOINT_CONTRACT)
            && !error.to_string().contains("v0.1.0-alpha.43+"),
        "expected legacy ELF rejection rather than release tag error, got {error}"
    );
    assert_eq!(mock.created.load(Ordering::SeqCst), 0);
    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&home);
}
