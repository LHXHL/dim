use axum::Router;
use axum::extract::{Request, State};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use dim_agent_capabilities::defaults::adapters::MockTools;
use dim_agent_runtime::{AgentBuilder, AgentConfig};
use dim_app_server::{RunningServer, ServerConfig, serve};
use futures_util::{SinkExt, StreamExt};
use http::StatusCode;
use rutis::host::CtxHost;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, UnixStream};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{
    Request as WsRequest, Response as WsResponse,
};

const CREDENTIAL: &str = "test-credential";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR-stub-image";
const FRAME_PNG: &[u8] =
    b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x02\x00\x00\x00\x01\x20\x08\x06-frame";
const MP3: &[u8] = b"ID3\x04\x00\x00\x00\x00\x00\x00-stub-audio";
const VIDEO: &[u8] = b"stub-mp4-bytes-for-the-video-download";

#[derive(Clone, Debug)]
struct Recorded {
    method: String,
    path: String,
    query: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Recorded {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

#[derive(Clone)]
struct StubState {
    requests: Arc<Mutex<Vec<Recorded>>>,
    polls: Arc<AtomicUsize>,
    pending: usize,
    base: String,
}

struct Stub {
    base_url: String,
    requests: Arc<Mutex<Vec<Recorded>>>,
    polls: Arc<AtomicUsize>,
}

impl Stub {
    fn starts(&self, path: &str) -> usize {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request.method == "POST" && request.path == path)
            .count()
    }
    fn requests(&self) -> Vec<Recorded> {
        self.requests.lock().unwrap().clone()
    }
}

async fn stub(pending: usize) -> Stub {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let base_url = format!("http://{address}/v1");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let polls = Arc::new(AtomicUsize::new(0));
    let state = StubState {
        requests: requests.clone(),
        polls: polls.clone(),
        pending,
        base: format!("http://{address}"),
    };
    let app = Router::new().fallback(handle).with_state(state);
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Stub {
        base_url,
        requests,
        polls,
    }
}

async fn handle(State(state): State<StubState>, request: Request) -> Response {
    let method = request.method().as_str().to_owned();
    let path = request.uri().path().to_owned();
    let query = request.uri().query().unwrap_or_default().to_owned();
    let headers = request
        .headers()
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_owned(),
                value.to_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    let body = axum::body::to_bytes(request.into_body(), 1 << 20)
        .await
        .unwrap()
        .to_vec();
    state.requests.lock().unwrap().push(Recorded {
        method: method.clone(),
        path: path.clone(),
        query,
        headers,
        body: body.clone(),
    });
    if String::from_utf8_lossy(&body).contains("slow") {
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
    match (method.as_str(), path.as_str()) {
        ("POST", "/v1/images/generations") | ("POST", "/v1/images/edits") => json_reply(
            StatusCode::OK,
            json!({"created": 1, "data": [{"b64_json": b64(PNG)}]}),
        ),
        ("POST", "/v1/audio/speech") => {
            (StatusCode::OK, [("content-type", "audio/mpeg")], MP3).into_response()
        }
        ("POST", "/v1/audio/transcriptions") => {
            json_reply(StatusCode::OK, json!({"text": "hello there"}))
        }
        ("POST", "/v1/videos/generations") => {
            json_reply(StatusCode::OK, json!({"request_id": "req_1"}))
        }
        ("POST", "/v1/videos") => json_reply(StatusCode::OK, json!({"id": "vid1"})),
        ("GET", "/v1/videos/vid1") => {
            json_reply(StatusCode::OK, json!({"id": "vid1", "status": "completed"}))
        }
        ("GET", "/v1/videos/vid1/content") => {
            (StatusCode::OK, [("content-type", "video/mp4")], VIDEO).into_response()
        }
        ("GET", "/v1/videos/req_1") => {
            let poll = state.polls.fetch_add(1, Ordering::SeqCst) + 1;
            if poll <= state.pending {
                json_reply(StatusCode::ACCEPTED, json!({"status": "pending"}))
            } else {
                json_reply(
                    StatusCode::OK,
                    json!({"status": "done",
                        "video": {"url": format!("{}/video.mp4?key={CREDENTIAL}", state.base), "duration": 5}}),
                )
            }
        }
        ("GET", "/video.mp4") => {
            (StatusCode::OK, [("content-type", "video/mp4")], VIDEO).into_response()
        }
        _ => json_reply(
            StatusCode::NOT_FOUND,
            json!({"error": {"message": "no route"}}),
        ),
    }
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn json_reply(status: StatusCode, value: Value) -> Response {
    (
        status,
        [("content-type", "application/json")],
        value.to_string(),
    )
        .into_response()
}

struct CleanupDir(PathBuf);
impl Drop for CleanupDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn private_socket_dir() -> CleanupDir {
    use std::os::unix::fs::DirBuilderExt;
    let dir = PathBuf::from("/tmp").join(format!("dim-c5b-flow-{}", uuid::Uuid::new_v4()));
    std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    CleanupDir(dir)
}

fn hold_cleanup_dir(dir: CleanupDir) {
    tokio::spawn(async move {
        let _dir = dir;
        std::future::pending::<()>().await;
    });
}

fn home(prefix: &str) -> PathBuf {
    let home = std::env::temp_dir().join(format!("dim-c5b-flow-{prefix}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&home).unwrap();
    hold_cleanup_dir(CleanupDir(home.clone()));
    home
}

async fn start_in(home: PathBuf) -> RunningServer {
    let socket_dir = private_socket_dir();
    let config = ServerConfig {
        product_home: Some(home.clone()),
        target_home: Some(home.join("native")),
        unix_path: Some(socket_dir.0.join("server.sock")),
        ..Default::default()
    };
    let mut builder = AgentBuilder::new(AgentConfig::default());
    builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(Arc::new(
        dim_agent_runtime::MemoryTimelineStore::default(),
    )));
    dim_agent_capabilities::defaults::install(&mut builder);
    dim_agent_capabilities::defaults::mock_model_hosts(&mut builder);
    dim_agent_capabilities::defaults::tool_host(&mut builder, Arc::new(MockTools));
    dim_app_server::collaboration::install(&mut builder);
    dim_modality_aimux::install(&mut builder);
    dim_modality::install(&mut builder);
    let server = serve(builder, config).await.unwrap();
    hold_cleanup_dir(socket_dir);
    server
}

struct Specialized(Arc<dyn dim_modality::ModalityAdapter>);

impl rutis::Plugin for Specialized {
    type Deps = ();
    fn name(&self) -> &str {
        "ModalitySpecialized"
    }
    async fn apply(&self, ctx: &rutis::Ctx, (): ()) -> rutis::Result {
        ctx.provide_at(
            dim_modality::adapter_key("openai"),
            Arc::new(dim_modality::ModalityAdapterService(self.0.clone())),
        )?;
        Ok(())
    }
}

async fn start_with_specialized(home: PathBuf) -> RunningServer {
    let socket_dir = private_socket_dir();
    let config = ServerConfig {
        product_home: Some(home.clone()),
        target_home: Some(home.join("native")),
        unix_path: Some(socket_dir.0.join("server.sock")),
        ..Default::default()
    };
    let mut builder = AgentBuilder::new(AgentConfig::default());
    builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(Arc::new(
        dim_agent_runtime::MemoryTimelineStore::default(),
    )));
    dim_agent_capabilities::defaults::install(&mut builder);
    dim_agent_capabilities::defaults::mock_model_hosts(&mut builder);
    dim_agent_capabilities::defaults::tool_host(&mut builder, Arc::new(MockTools));
    dim_app_server::collaboration::install(&mut builder);
    dim_modality_aimux::install(&mut builder);
    let adapter: Arc<dyn dim_modality::ModalityAdapter> =
        Arc::new(dim_modality_aimux::MediaAdapter::new());
    builder.plugin(move |_| Ok(Box::new(Specialized(adapter.clone()))));
    dim_modality::install(&mut builder);
    let server = serve(builder, config).await.unwrap();
    hold_cleanup_dir(socket_dir);
    server
}

struct Client {
    stream: BufReader<UnixStream>,
    id: u64,
    notices: Vec<Value>,
}

impl Client {
    async fn new(server: &RunningServer) -> Self {
        let mut stream = BufReader::new(
            UnixStream::connect(server.unix_path.as_ref().unwrap())
                .await
                .unwrap(),
        );
        let hello = json!({"jsonrpc":"2.0","id":0,"method":"hello","params":{"protocolVersion":3,"clientKind":"other"}});
        stream
            .get_mut()
            .write_all(format!("{hello}\n").as_bytes())
            .await
            .unwrap();
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        Self {
            stream,
            id: 0,
            notices: Vec::new(),
        }
    }
    async fn send(&mut self, method: &str, params: Value) -> u64 {
        self.id += 1;
        let value = json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params});
        self.stream
            .get_mut()
            .write_all(format!("{value}\n").as_bytes())
            .await
            .unwrap();
        self.id
    }
    async fn response(&mut self, id: u64) -> Value {
        if let Some(index) = self.notices.iter().position(|v| v["id"] == id) {
            return self.notices.remove(index);
        }
        loop {
            let mut line = String::new();
            assert_ne!(
                self.stream.read_line(&mut line).await.unwrap(),
                0,
                "connection closed"
            );
            let value: Value = serde_json::from_str(&line).unwrap();
            if value["id"] == id {
                return value;
            }
            self.notices.push(value);
        }
    }
    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        let id = self.send(method, params).await;
        self.response(id).await
    }
    async fn notice(&mut self, method: &str) -> Value {
        if let Some(index) = self
            .notices
            .iter()
            .position(|value| value["method"] == method)
        {
            return self.notices.remove(index);
        }
        loop {
            let mut line = String::new();
            assert_ne!(
                self.stream.read_line(&mut line).await.unwrap(),
                0,
                "connection closed"
            );
            let value: Value = serde_json::from_str(&line).unwrap();
            if value["method"] == method {
                return value;
            }
            self.notices.push(value);
        }
    }
}

fn assert_ok(value: &Value) {
    assert!(value.get("error").is_none(), "{value}");
}

fn app_error(reply: &Value) -> &str {
    reply["error"]["data"]["appError"]
        .as_str()
        .unwrap_or_default()
}

fn state_of(task: &Value) -> &str {
    task["state"].as_str().unwrap()
}

async fn point_at_stub(client: &mut Client, provider_id: &str, base_url: &str) {
    let list = client.rpc("provider.list", json!({})).await;
    assert_ok(&list);
    let provider = list["result"]["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|provider| provider["providerId"] == provider_id)
        .unwrap_or_else(|| panic!("no {provider_id} provider: {list}"))
        .clone();
    let version = provider["version"].as_u64().unwrap();
    let reply = client
        .rpc(
            "provider.update",
            json!({
                "providerId": provider_id,
                "expectedVersion": version,
                "patch": {
                    "baseUrl": base_url,
                    "enabled": true,
                    "credential": {"action": "set", "value": CREDENTIAL},
                }
            }),
        )
        .await;
    assert_ok(&reply);
}

fn model(provider_id: &str, model_id: &str) -> Value {
    json!({"providerId": provider_id, "modelId": model_id})
}

async fn submit(
    client: &mut Client,
    category: &str,
    operation: &str,
    params: Value,
    files: Value,
    model: Value,
) -> String {
    let reply = client
        .rpc(
            "modality.task.submit",
            json!({"category": category, "operation": operation, "params": params, "files": files, "model": model}),
        )
        .await;
    assert_ok(&reply);
    reply["result"]["task"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn status(client: &mut Client, task_id: &str) -> Value {
    let reply = client
        .rpc("modality.task.status", json!({"task_id": task_id}))
        .await;
    assert_ok(&reply);
    reply["result"]["task"].clone()
}

async fn wait_for(client: &mut Client, task_id: &str, wanted: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let task = status(client, task_id).await;
        if wanted(&task) {
            return task;
        }
        assert!(
            Instant::now() < deadline,
            "task stayed {task} past the deadline"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn wait_state(client: &mut Client, task_id: &str, wanted: &[&str]) -> Value {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let task = status(client, task_id).await;
        if wanted.contains(&state_of(&task)) {
            return task;
        }
        assert!(
            Instant::now() < deadline,
            "task stayed {} waiting for {wanted:?}: {task}",
            state_of(&task)
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn wait_handle(client: &mut Client, task_id: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let task = status(client, task_id).await;
        if task["remote_handle"].is_string() {
            return task;
        }
        assert!(
            Instant::now() < deadline,
            "task never recorded its remote handle: {task}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn read_result(client: &mut Client, task_id: &str, name: &str) -> Vec<u8> {
    let reply = client
        .rpc(
            "modality.task.result",
            json!({"task_id": task_id, "name": name, "offset": 0, "length": 1 << 20}),
        )
        .await;
    assert_ok(&reply);
    base64::engine::general_purpose::STANDARD
        .decode(reply["result"]["data_base64"].as_str().unwrap())
        .unwrap()
}

fn sha256(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    format!("{:x}", sha2::Sha256::digest(bytes))
}

fn assert_no_credential(value: &Value) {
    assert!(
        !value.to_string().contains(CREDENTIAL),
        "the credential reached a client reply: {value}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn image_generation_flow_reaches_the_provider_and_stores_the_result() {
    let stub = stub(2).await;
    let home = home("image");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "openai", &stub.base_url).await;

    let task_id = submit(
        &mut client,
        "image",
        "generate",
        json!({"prompt": "a cat"}),
        json!([]),
        model("openai", "gpt-image-2"),
    )
    .await;
    let task = wait_state(&mut client, &task_id, &["succeeded"]).await;
    assert_no_credential(&task);
    let files = task["result"]["files"].as_array().unwrap();
    assert_eq!(files[0]["name"], "image-1.png");
    assert_eq!(files[0]["media_type"], "image/png");
    assert_eq!(files[0]["sha256"], sha256(PNG));
    assert_eq!(read_result(&mut client, &task_id, "image-1.png").await, PNG);

    let requests = stub.requests();
    let generation = requests
        .iter()
        .find(|request| request.path == "/v1/images/generations")
        .expect("the stub saw the generation");
    assert_eq!(
        generation.header("authorization"),
        Some("Bearer test-credential")
    );
    assert!(generation.body.contains(&b'a'));

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn editing_speech_and_transcription_flows_store_their_files() {
    let stub = stub(2).await;
    let home = home("media");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "openai", &stub.base_url).await;

    let edit = submit(
        &mut client,
        "image",
        "edit",
        json!({"prompt": "add a hat"}),
        json!([{"name": "cat.png", "media_type": "image/png",
            "data_base64": base64::engine::general_purpose::STANDARD.encode(PNG)}]),
        model("openai", "gpt-image-2"),
    )
    .await;
    let task = wait_state(&mut client, &edit, &["succeeded"]).await;
    assert_eq!(task["result"]["files"][0]["name"], "image-1.png");

    let speech = submit(
        &mut client,
        "speech",
        "synthesize",
        json!({"text": "hello", "outputFormat": "wav"}),
        json!([]),
        model("openai", "tts-1"),
    )
    .await;
    let task = wait_state(&mut client, &speech, &["succeeded"]).await;
    assert_eq!(task["result"]["files"][0]["name"], "speech.mp3");
    assert_eq!(task["result"]["files"][0]["media_type"], "audio/mpeg");
    assert_eq!(read_result(&mut client, &speech, "speech.mp3").await, MP3);

    let transcription = submit(
        &mut client,
        "speech",
        "transcribe",
        json!({"language": "en"}),
        json!([{"name": "clip.mp3", "media_type": "audio/mpeg",
            "data_base64": base64::engine::general_purpose::STANDARD.encode(MP3)}]),
        model("openai", "whisper-1"),
    )
    .await;
    let task = wait_state(&mut client, &transcription, &["succeeded"]).await;
    assert_eq!(task["result"]["files"][0]["name"], "transcript.txt");
    assert_eq!(task["result"]["data"]["text"], "hello there");
    assert_eq!(
        read_result(&mut client, &transcription, "transcript.txt").await,
        b"hello there"
    );

    let requests = stub.requests();
    for path in [
        "/v1/images/edits",
        "/v1/audio/speech",
        "/v1/audio/transcriptions",
    ] {
        let request = requests
            .iter()
            .find(|request| request.path == path)
            .unwrap_or_else(|| panic!("the stub saw no {path}"));
        assert_eq!(
            request.header("authorization"),
            Some("Bearer test-credential")
        );
    }

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn video_polls_the_stub_and_resumes_the_handle_after_a_restart() {
    let stub = stub(3).await;
    let home = home("video");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "xai", &stub.base_url).await;

    let task_id = submit(
        &mut client,
        "video",
        "generate",
        json!({"prompt": "a cat"}),
        json!([]),
        model("xai", "grok-video-1"),
    )
    .await;
    let running = wait_for(&mut client, &task_id, |task| {
        state_of(task) == "running" && task["remote_handle"].is_string()
    })
    .await;
    let handle = running["remote_handle"].as_str().unwrap().to_owned();
    assert!(
        handle.contains("req_1"),
        "the record keeps the start operation"
    );
    assert_no_credential(&running);
    assert!(
        !running.to_string().contains("key="),
        "the record holds the video URL's key query"
    );

    server.shutdown();
    server.join().await.unwrap();
    let restarted = start_in(home.clone()).await;
    let mut client = Client::new(&restarted).await;
    let task = wait_state(&mut client, &task_id, &["succeeded"]).await;
    assert_eq!(task["remote_handle"].as_str(), Some(handle.as_str()));
    assert_eq!(task["result"]["files"][0]["name"], "video-1.mp4");
    assert_eq!(task["result"]["files"][0]["media_type"], "video/mp4");
    assert_eq!(
        read_result(&mut client, &task_id, "video-1.mp4").await,
        VIDEO
    );
    assert_no_credential(&task);
    assert!(
        !task.to_string().contains("key="),
        "the record holds the video URL's key query"
    );
    assert_eq!(
        stub.starts("/v1/videos/generations"),
        1,
        "the restart resumed the stored job instead of starting another"
    );
    assert!(
        stub.polls.load(Ordering::SeqCst) >= 3,
        "the status endpoint was polled before and after the restart"
    );
    let downloads: Vec<Recorded> = stub
        .requests()
        .into_iter()
        .filter(|request| request.path == "/video.mp4")
        .collect();
    assert_eq!(downloads.len(), 1);
    assert_eq!(
        downloads[0].query,
        format!("key={CREDENTIAL}"),
        "the download used the completion's URL, key query included"
    );
    assert_eq!(
        downloads[0].header("authorization"),
        Some("Bearer test-credential")
    );

    restarted.shutdown();
    restarted.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_interrupts_a_blocking_task() {
    let stub = stub(2).await;
    let home = home("interrupted");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "openai", &stub.base_url).await;

    let task_id = submit(
        &mut client,
        "image",
        "generate",
        json!({"prompt": "slow cat"}),
        json!([]),
        model("openai", "gpt-image-2"),
    )
    .await;
    wait_state(&mut client, &task_id, &["running"]).await;
    server.shutdown();
    server.join().await.unwrap();

    let restarted = start_in(home.clone()).await;
    let mut client = Client::new(&restarted).await;
    let task = status(&mut client, &task_id).await;
    assert_eq!(state_of(&task), "interrupted", "{task}");

    restarted.shutdown();
    restarted.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_is_local_for_an_image_and_unsupported_for_a_video() {
    let stub = stub(2).await;
    let home = home("cancel");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "openai", &stub.base_url).await;
    point_at_stub(&mut client, "xai", &stub.base_url).await;

    let image = submit(
        &mut client,
        "image",
        "generate",
        json!({"prompt": "slow cat"}),
        json!([]),
        model("openai", "gpt-image-2"),
    )
    .await;
    wait_state(&mut client, &image, &["running"]).await;
    let deadline = Instant::now() + Duration::from_secs(40);
    while stub.starts("/v1/images/generations") == 0 {
        assert!(Instant::now() < deadline, "the image job never started");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let reply = client
        .rpc("modality.task.cancel", json!({"task_id": image}))
        .await;
    assert_ok(&reply);
    let task = wait_state(&mut client, &image, &["cancelled"]).await;
    assert!(
        task["remote_cancel"].is_null(),
        "a blocking task has no remote cancel: {task}"
    );

    let video = submit(
        &mut client,
        "video",
        "generate",
        json!({"prompt": "a cat"}),
        json!([]),
        model("xai", "grok-video-1"),
    )
    .await;
    wait_state(&mut client, &video, &["running"]).await;
    wait_handle(&mut client, &video).await;
    let reply = client
        .rpc("modality.task.cancel", json!({"task_id": video}))
        .await;
    assert_ok(&reply);
    let task = wait_state(&mut client, &video, &["cancelled"]).await;
    assert_eq!(
        task["remote_cancel"], "unsupported",
        "aimux exposes no cancel for a started video job: {task}"
    );

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_realtime_session_relays_its_frames_and_events_over_the_socket() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let stub = tokio::spawn(async move {
        #[expect(
            clippy::result_large_err,
            reason = "tungstenite's `Callback` hands back its own `ErrorResponse`, which is not ours to box"
        )]
        fn checked(
            request: &WsRequest,
            response: WsResponse,
        ) -> Result<WsResponse, http::Response<Option<String>>> {
            assert_eq!(
                request.uri().path_and_query().unwrap().as_str(),
                "/v1/realtime?model=stepaudio-2.5-realtime"
            );
            assert_eq!(
                request.headers().get("authorization").unwrap(),
                format!("Bearer {CREDENTIAL}").as_str()
            );
            Ok(response)
        }
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_hdr_async(stream, checked)
            .await
            .unwrap();
        let text = socket.next().await.unwrap().unwrap();
        let Message::Text(text) = text else {
            panic!("the client's first frame is a text frame")
        };
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["type"], "session.update");
        socket
            .send(Message::Text(
                r#"{"type":"session.created","session":{"id":"s"}}"#.into(),
            ))
            .await
            .unwrap();
        while let Some(message) = socket.next().await {
            if matches!(message, Ok(Message::Close(_)) | Err(_)) {
                break;
            }
        }
    });

    let home = home("realtime");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "step-plan", &format!("http://{address}/v1")).await;
    let opened = client
        .rpc(
            "modality.realtime.open",
            json!({"operation": "voice", "model": model("step-plan", "stepaudio-2.5-realtime"), "params": {}}),
        )
        .await;
    assert_ok(&opened);
    let id = opened["result"]["connectionId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(opened["result"]["transport"], "relay");
    let sent = client
        .rpc(
            "modality.realtime.send",
            json!({"connectionId": id, "frame": {"kind": "text", "data": {"type": "session.update", "session": {"instructions": "hi"}}}}),
        )
        .await;
    assert_ok(&sent);
    let event = client.notice("modality.realtime.event").await;
    assert_eq!(event["params"]["connectionId"], id);
    assert_eq!(event["params"]["event"]["type"], "session.created");
    assert_no_credential(&event);
    let closed = client
        .rpc("modality.realtime.close", json!({"connectionId": id}))
        .await;
    assert_ok(&closed);
    let ended = client.notice("modality.realtime.ended").await;
    assert_eq!(ended["params"]["reason"], "closed");
    stub.await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn capabilities_show_the_mapped_provider_and_refuse_a_created_one() {
    let stub = stub(2).await;
    let home = home("capabilities");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "openai", &stub.base_url).await;

    let capabilities = client.rpc("modality.capabilities", json!({})).await;
    assert_ok(&capabilities);
    let categories = capabilities["result"]["categories"].as_array().unwrap();
    let image = categories
        .iter()
        .find(|category| category["category"] == "image")
        .unwrap();
    let generate = image["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|operation| operation["operation"] == "generate")
        .unwrap();
    assert_eq!(generate["available"], true);
    assert!(
        generate["options"]
            .as_array()
            .unwrap()
            .iter()
            .any(|option| option["providerId"] == "openai"
                && option["modelId"] == "gpt-image-2"
                && option["available"] == true),
        "the bundled image model is an option: {generate}"
    );
    assert_no_credential(&capabilities);

    let created = "018ec73f-0000-7000-8000-00000000c5b0";
    let reply = client
        .rpc(
            "provider.create",
            json!({
                "providerId": created,
                "displayName": "Created",
                "connection": {"driverKind": "gemini", "baseUrl": stub.base_url, "auth": {"type": "anonymous"}},
                "models": [{
                    "modelId": "custom-image",
                    "displayName": "custom-image",
                    "status": "active",
                    "capabilities": {"modalities":["image"],"toolCalling":false,"streaming":true,
                        "structuredOutput":false,"vision":false,"audio":false,"reasoning":false},
                    "metadata": {"raw": {"type":"image-generation","modalityCapabilities":["image.generate"]}}
                }],
                "enabled": true
            }),
        )
        .await;
    assert_ok(&reply);
    let capabilities = client.rpc("modality.capabilities", json!({})).await;
    let unserved = json!({"providerId": created, "modelId": "custom-image", "available": false,
        "reason": {"dimension": "adapter", "detail": "No available adapter serves the model"}});
    let generate = |snapshot: &Value| -> Value {
        snapshot["result"]["categories"]
            .as_array()
            .unwrap()
            .iter()
            .find(|category| category["category"] == "image")
            .unwrap()["operations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|operation| operation["operation"] == "generate")
            .unwrap()
            .clone()
    };
    assert!(
        generate(&capabilities)["options"]
            .as_array()
            .unwrap()
            .contains(&unserved),
        "the created provider's model is listed with the adapter reason: {capabilities}"
    );
    let revision = capabilities["result"]["revision"].as_str().unwrap();
    let configured = client
        .rpc(
            "modality.configure",
            json!({"expectedRevision": revision, "category": "image", "operation": "generate",
                "model": model(created, "custom-image")}),
        )
        .await;
    assert_ok(&configured);
    assert_eq!(generate(&configured)["default"], unserved);
    let refused = client
        .rpc(
            "modality.task.submit",
            json!({"category": "image", "operation": "generate", "params": {"prompt": "a cat"}, "files": []}),
        )
        .await;
    assert_eq!(app_error(&refused), "default_unavailable", "{refused}");
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("adapter"),
        "the refusal names the adapter as the reason: {refused}"
    );

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_specialized_adapter_claims_one_provider_beside_the_builtin() {
    let home = home("specialized");
    let server = start_with_specialized(home.clone()).await;
    let mut client = Client::new(&server).await;
    let reply = client.rpc("modality.capabilities", json!({})).await;
    assert!(
        reply["result"]["categories"]
            .as_array()
            .is_some_and(|categories| categories
                .iter()
                .any(|category| category["category"] == "image")),
        "the assembly with both adapters answers capabilities: {reply}"
    );
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_created_providers_media_flows_resolve_by_protocol_family() {
    let stub = stub(0).await;
    let home = home("family-flow");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "openai", &stub.base_url).await;

    let created = "018ec73f-0000-7000-8000-0000000000f1";
    let descriptor = |model_id: &str, operations: Value| {
        json!({
            "modelId": model_id,
            "displayName": model_id,
            "status": "active",
            "capabilities": {"modalities":["image"],"toolCalling":false,"streaming":true,
                "structuredOutput":false,"vision":false,"audio":false,"reasoning":false},
            "metadata": {"raw": {"modalityCapabilities": operations}}
        })
    };
    let reply = client
        .rpc(
            "provider.create",
            json!({
                "providerId": created,
                "displayName": "Created",
                "connection": {"driverKind": "openai-compatible", "baseUrl": stub.base_url, "auth": {"type": "anonymous"}},
                "models": [
                    descriptor("custom-video", json!(["video.generate"])),
                    descriptor("custom-image", json!(["image.generate"])),
                    descriptor("custom-speech", json!(["speech.synthesize"])),
                    descriptor("custom-ears", json!(["speech.transcribe"]))
                ],
                "enabled": true
            }),
        )
        .await;
    assert_ok(&reply);

    let video = submit(
        &mut client,
        "video",
        "generate",
        json!({"prompt": "a cat"}),
        json!([]),
        model(created, "custom-video"),
    )
    .await;
    let task = wait_state(&mut client, &video, &["succeeded"]).await;
    assert_eq!(task["result"]["files"][0]["media_type"], "video/mp4");
    assert_eq!(read_result(&mut client, &video, "video-1.mp4").await, VIDEO);

    let speech = submit(
        &mut client,
        "speech",
        "synthesize",
        json!({"text": "hello"}),
        json!([]),
        model(created, "custom-speech"),
    )
    .await;
    let task = wait_state(&mut client, &speech, &["succeeded"]).await;
    assert_eq!(task["result"]["files"][0]["media_type"], "audio/mpeg");
    let transcription = submit(
        &mut client,
        "speech",
        "transcribe",
        json!({}),
        json!([{"name": "clip.mp3", "media_type": "audio/mpeg",
            "data_base64": base64::engine::general_purpose::STANDARD.encode(MP3)}]),
        model(created, "custom-ears"),
    )
    .await;
    let task = wait_state(&mut client, &transcription, &["succeeded"]).await;
    assert_eq!(task["result"]["data"]["text"], "hello there");

    let image = submit(
        &mut client,
        "image",
        "generate",
        json!({"prompt": "a red circle"}),
        json!([]),
        model(created, "custom-image"),
    )
    .await;
    let task = wait_state(&mut client, &image, &["succeeded"]).await;
    assert_eq!(task["result"]["files"][0]["media_type"], "image/png");

    let requests = stub.requests();
    let starts: Vec<_> = requests
        .iter()
        .filter(|request| request.method == "POST" && request.path == "/v1/videos")
        .collect();
    assert_eq!(starts.len(), 1, "one compatible video start");
    let start_body = String::from_utf8_lossy(&starts[0].body);
    assert!(
        start_body.contains("custom-video"),
        "the multipart start carries the model: {start_body}"
    );
    assert!(
        requests
            .iter()
            .any(|request| request.method == "GET" && request.path == "/v1/videos/vid1"),
        "the job is polled by its id"
    );
    assert!(
        requests
            .iter()
            .any(|request| request.path == "/v1/videos/vid1/content"),
        "the gateway's content endpoint serves the download"
    );
    for path in [
        "/v1/audio/speech",
        "/v1/audio/transcriptions",
        "/v1/images/generations",
    ] {
        assert!(
            requests.iter().any(|request| request.path == path),
            "the family serves {path}: {:?}",
            requests
                .iter()
                .map(|request| request.path.clone())
                .collect::<Vec<_>>()
        );
    }

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn capabilities_list_a_created_compatible_providers_media_models() {
    let stub = stub(0).await;
    let home = home("family-capabilities");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "openai", &stub.base_url).await;

    let created = "018ec73f-0000-7000-8000-0000000000f2";
    let reply = client
        .rpc(
            "provider.create",
            json!({
                "providerId": created,
                "displayName": "Created",
                "connection": {"driverKind": "openai-compatible", "baseUrl": stub.base_url, "auth": {"type": "anonymous"}},
                "models": [{
                    "modelId": "custom-media",
                    "displayName": "custom-media",
                    "status": "active",
                    "capabilities": {"modalities":["image"],"toolCalling":false,"streaming":true,
                        "structuredOutput":false,"vision":false,"audio":false,"reasoning":false},
                    "metadata": {"raw": {"modalityCapabilities": ["image.generate", "image.edit", "video.generate", "speech.synthesize", "speech.transcribe"]}}
                }],
                "enabled": true
            }),
        )
        .await;
    assert_ok(&reply);

    let capabilities = client.rpc("modality.capabilities", json!({})).await;
    assert_ok(&capabilities);
    let categories = capabilities["result"]["categories"].as_array().unwrap();
    let find = |category: &str, operation: &str| -> Value {
        categories
            .iter()
            .find(|entry| entry["category"] == category)
            .unwrap_or_else(|| panic!("no {category} category: {capabilities}"))["operations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["operation"] == operation)
            .unwrap_or_else(|| panic!("no {category}.{operation}: {capabilities}"))
            .clone()
    };
    for (category, operation) in [
        ("image", "generate"),
        ("image", "edit"),
        ("video", "generate"),
        ("speech", "synthesize"),
        ("speech", "transcribe"),
    ] {
        let operation = find(category, operation);
        let option = operation["options"]
            .as_array()
            .unwrap()
            .iter()
            .find(|option| option["providerId"] == created && option["modelId"] == "custom-media")
            .unwrap_or_else(|| panic!("the created model is not an option: {operation}"));
        assert_eq!(
            option["available"], true,
            "the compatible family serves the created provider's {category}: {operation}"
        );
    }

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_created_providers_seedance_model_is_unavailable_end_to_end() {
    let stub = stub(0).await;
    let home = home("seedance-flow");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "openai", &stub.base_url).await;

    let created = "018ec73f-0000-7000-8000-0000000000f3";
    let descriptor = |model_id: &str, operations: Value| {
        json!({
            "modelId": model_id,
            "displayName": model_id,
            "status": "active",
            "capabilities": {"modalities":["image"],"toolCalling":false,"streaming":true,
                "structuredOutput":false,"vision":false,"audio":false,"reasoning":false},
            "metadata": {"raw": {"modalityCapabilities": operations}}
        })
    };
    let reply = client
        .rpc(
            "provider.create",
            json!({
                "providerId": created,
                "displayName": "Created",
                "connection": {"driverKind": "openai-compatible", "baseUrl": stub.base_url, "auth": {"type": "anonymous"}},
                "models": [
                    descriptor("seedance-2.0", json!(["video.generate"])),
                    descriptor("doubao-seedance-1-0-pro-250528", json!(["video.generate"])),
                    descriptor("minimax-h3", json!(["video.generate"]))
                ],
                "enabled": true
            }),
        )
        .await;
    assert_ok(&reply);

    let capabilities = client.rpc("modality.capabilities", json!({})).await;
    assert_ok(&capabilities);
    let video = capabilities["result"]["categories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|category| category["category"] == "video")
        .unwrap()["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|operation| operation["operation"] == "generate")
        .unwrap()
        .clone();
    let options = video["options"].as_array().unwrap();
    for model_id in ["seedance-2.0", "doubao-seedance-1-0-pro-250528"] {
        let option = options
            .iter()
            .find(|option| option["providerId"] == created && option["modelId"] == model_id)
            .unwrap_or_else(|| panic!("{model_id} is not an option: {video}"));
        assert_eq!(
            option["available"], false,
            "{model_id} is unavailable: {option}"
        );
        assert_eq!(
            option["reason"]["dimension"], "adapter",
            "the refusal names the adapter: {option}"
        );
    }
    let h3 = options
        .iter()
        .find(|option| option["modelId"] == "minimax-h3")
        .expect("minimax-h3 is an option");
    assert_eq!(h3["available"], true, "minimax-h3 stays available: {h3}");

    let refused = client
        .rpc(
            "modality.task.submit",
            json!({"category": "video", "operation": "generate", "params": {"prompt": "a cat"},
                "files": [], "model": model(created, "seedance-2.0")}),
        )
        .await;
    assert_eq!(
        app_error(&refused),
        "unavailable",
        "the seedance submit is refused before any request: {refused}"
    );
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("No available adapter serves the model"),
        "the refusal names the adapter as the reason: {refused}"
    );
    assert!(
        stub.starts("/v1/videos") == 0,
        "no video start reaches the gateway"
    );

    let video = submit(
        &mut client,
        "video",
        "generate",
        json!({"prompt": "a cat"}),
        json!([]),
        model(created, "minimax-h3"),
    )
    .await;
    let task = wait_state(&mut client, &video, &["succeeded"]).await;
    assert_eq!(task["result"]["files"][0]["media_type"], "video/mp4");
    assert_eq!(stub.starts("/v1/videos"), 1, "minimax-h3 runs on /videos");

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_created_providers_seedream_model_is_unavailable_end_to_end() {
    let stub = stub(0).await;
    let home = home("seedream-flow");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "openai", &stub.base_url).await;

    let created = "018ec73f-0000-7000-8000-0000000000f4";
    let descriptor = |model_id: &str, operations: Value| {
        json!({
            "modelId": model_id,
            "displayName": model_id,
            "status": "active",
            "capabilities": {"modalities":["image"],"toolCalling":false,"streaming":true,
                "structuredOutput":false,"vision":false,"audio":false,"reasoning":false},
            "metadata": {"raw": {"modalityCapabilities": operations}}
        })
    };
    let reply = client
        .rpc(
            "provider.create",
            json!({
                "providerId": created,
                "displayName": "Created",
                "connection": {"driverKind": "openai-compatible", "baseUrl": stub.base_url, "auth": {"type": "anonymous"}},
                "models": [
                    descriptor("seedream-5.0", json!(["image.generate"])),
                    descriptor("doubao-seedream-4-0-250828", json!(["image.generate"])),
                    descriptor("custom-image", json!(["image.generate"]))
                ],
                "enabled": true
            }),
        )
        .await;
    assert_ok(&reply);

    let capabilities = client.rpc("modality.capabilities", json!({})).await;
    assert_ok(&capabilities);
    let image = capabilities["result"]["categories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|category| category["category"] == "image")
        .unwrap()["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|operation| operation["operation"] == "generate")
        .unwrap()
        .clone();
    let options = image["options"].as_array().unwrap();
    for model_id in ["seedream-5.0", "doubao-seedream-4-0-250828"] {
        let option = options
            .iter()
            .find(|option| option["providerId"] == created && option["modelId"] == model_id)
            .unwrap_or_else(|| panic!("{model_id} is not an option: {image}"));
        assert_eq!(
            option["available"], false,
            "{model_id} is unavailable: {option}"
        );
        assert_eq!(
            option["reason"]["dimension"], "adapter",
            "the refusal names the adapter: {option}"
        );
    }
    let custom = options
        .iter()
        .find(|option| option["providerId"] == created && option["modelId"] == "custom-image")
        .expect("custom-image is an option");
    assert_eq!(
        custom["available"], true,
        "a non-seedream compatible image model stays available: {custom}"
    );

    let refused = client
        .rpc(
            "modality.task.submit",
            json!({"category": "image", "operation": "generate", "params": {"prompt": "a cat"},
                "files": [], "model": model(created, "seedream-5.0")}),
        )
        .await;
    assert_eq!(
        app_error(&refused),
        "unavailable",
        "the seedream submit is refused before any request: {refused}"
    );
    assert!(
        stub.starts("/v1/images/generations") == 0,
        "no image generation reaches the gateway"
    );

    let task_id = submit(
        &mut client,
        "image",
        "generate",
        json!({"prompt": "a red circle"}),
        json!([]),
        model(created, "custom-image"),
    )
    .await;
    let task = wait_state(&mut client, &task_id, &["succeeded"]).await;
    assert_eq!(task["result"]["files"][0]["media_type"], "image/png");
    assert_eq!(
        stub.starts("/v1/images/generations"),
        1,
        "custom-image runs on the compatible image path"
    );

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn corrected_catalog_video_entries_list_unavailable_with_the_adapter_reason() {
    let stub = stub(0).await;
    let home = home("catalog-video-availability");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "aihubmix", &stub.base_url).await;
    point_at_stub(&mut client, "zenmux", &stub.base_url).await;

    let capabilities = client.rpc("modality.capabilities", json!({})).await;
    assert_ok(&capabilities);
    let video = capabilities["result"]["categories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|category| category["category"] == "video")
        .unwrap()["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|operation| operation["operation"] == "generate")
        .unwrap()
        .clone();
    let options = video["options"].as_array().unwrap();
    let option = |provider_id: &str, model_id: &str| -> Value {
        options
            .iter()
            .find(|option| option["providerId"] == provider_id && option["modelId"] == model_id)
            .unwrap_or_else(|| panic!("{provider_id}/{model_id} is not a video option: {video}"))
            .clone()
    };
    for (provider_id, model_id) in [
        ("aihubmix", "doubao-seedance-1-0-pro-250528"),
        ("zenmux", "bytedance/doubao-seedance-2.0"),
    ] {
        let entry = option(provider_id, model_id);
        assert_eq!(
            entry["available"], false,
            "{provider_id}/{model_id} is unavailable: {entry}"
        );
        assert_eq!(
            entry["reason"]["dimension"], "adapter",
            "the refusal names the adapter: {entry}"
        );
    }
    for (provider_id, model_id) in [
        ("aihubmix", "minimax-h3-max"),
        ("zenmux", "minimax/minimax-h3"),
    ] {
        let entry = option(provider_id, model_id);
        assert_eq!(
            entry["available"], true,
            "{provider_id}/{model_id} stays available: {entry}"
        );
    }
    assert!(
        options
            .iter()
            .any(|option| option["available"] == true && option["reason"].is_null()),
        "an available option carries no reason: {video}"
    );

    for (provider_id, model_id) in [
        ("aihubmix", "doubao-seedance-1-0-pro-250528"),
        ("zenmux", "bytedance/doubao-seedance-2.0"),
    ] {
        let refused = client
            .rpc(
                "modality.task.submit",
                json!({"category": "video", "operation": "generate", "params": {"prompt": "a cat"},
                    "files": [], "model": model(provider_id, model_id)}),
            )
            .await;
        assert_eq!(
            app_error(&refused),
            "unavailable",
            "{provider_id}/{model_id} submit is refused before any request: {refused}"
        );
    }
    assert_eq!(
        stub.starts("/v1/videos"),
        0,
        "no video start reaches either gateway"
    );

    let task_id = submit(
        &mut client,
        "video",
        "generate",
        json!({"prompt": "a cat"}),
        json!([]),
        model("zenmux", "minimax/minimax-h3"),
    )
    .await;
    let task = wait_state(&mut client, &task_id, &["succeeded"]).await;
    assert_eq!(task["result"]["files"][0]["media_type"], "video/mp4");
    assert_eq!(stub.starts("/v1/videos"), 1, "minimax-h3 runs on /videos");

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cataloged_seedream_image_entries_list_unavailable_with_the_adapter_reason() {
    let stub = stub(0).await;
    let home = home("catalog-seedream-availability");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "aihubmix", &stub.base_url).await;

    let capabilities = client.rpc("modality.capabilities", json!({})).await;
    assert_ok(&capabilities);
    let image = capabilities["result"]["categories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|category| category["category"] == "image")
        .unwrap();
    let generate = image["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|operation| operation["operation"] == "generate")
        .unwrap()
        .clone();
    for model_id in ["doubao-seedream-4-0", "doubao-seedream-5.0-pro"] {
        let entry = generate["options"]
            .as_array()
            .unwrap()
            .iter()
            .find(|option| option["providerId"] == "aihubmix" && option["modelId"] == model_id)
            .unwrap_or_else(|| panic!("aihubmix/{model_id} is not an image option: {generate}"));
        assert_eq!(
            entry["available"], false,
            "aihubmix/{model_id} is unavailable: {entry}"
        );
        assert_eq!(
            entry["reason"]["dimension"], "adapter",
            "the refusal names the adapter: {entry}"
        );
    }

    let refused = client
        .rpc(
            "modality.task.submit",
            json!({"category": "image", "operation": "generate", "params": {"prompt": "a cat"},
                "files": [], "model": model("aihubmix", "doubao-seedream-4-0")}),
        )
        .await;
    assert_eq!(
        app_error(&refused),
        "unavailable",
        "the catalog seedream submit is refused before any request: {refused}"
    );
    assert!(
        stub.starts("/v1/images/generations") == 0,
        "no image generation reaches the gateway"
    );

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn undocumented_catalog_image_entries_list_unavailable_while_verified_ones_stay() {
    let stub = stub(0).await;
    let home = home("catalog-image-strict");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "aihubmix", &stub.base_url).await;
    point_at_stub(&mut client, "zenmux", &stub.base_url).await;

    let capabilities = client.rpc("modality.capabilities", json!({})).await;
    assert_ok(&capabilities);
    let image = capabilities["result"]["categories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|category| category["category"] == "image")
        .unwrap();
    let generate = image["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|operation| operation["operation"] == "generate")
        .unwrap()
        .clone();
    let option = |provider_id: &str, model_id: &str| -> Value {
        generate["options"]
            .as_array()
            .unwrap()
            .iter()
            .find(|option| option["providerId"] == provider_id && option["modelId"] == model_id)
            .unwrap_or_else(|| {
                panic!("{provider_id}/{model_id} is not an image option: {generate}")
            })
            .clone()
    };
    for (provider_id, model_id) in [
        ("aihubmix", "ideogram-vector-1"),
        ("aihubmix", "qwen-image-3.0"),
        ("aihubmix", "grok-imagine-image-2.0"),
        ("aihubmix", "gemini-3-pro-image"),
        ("aihubmix", "glm-image"),
        ("aihubmix", "gpt-image-1-mini"),
        ("aihubmix", "dall-e-3"),
        ("zenmux", "minimax/minimax-h3-image"),
        ("zenmux", "x-ai/grok-imagine-image-2.0"),
    ] {
        let entry = option(provider_id, model_id);
        assert_eq!(
            entry["available"], false,
            "{provider_id}/{model_id} is unavailable: {entry}"
        );
        assert_eq!(
            entry["reason"]["dimension"], "adapter",
            "the refusal names the adapter: {entry}"
        );
    }
    for (provider_id, model_id) in [
        ("aihubmix", "qwen-image"),
        ("aihubmix", "gpt-image-2"),
        ("zenmux", "openai/gpt-image-2"),
    ] {
        let entry = option(provider_id, model_id);
        assert_eq!(
            entry["available"], true,
            "{provider_id}/{model_id} stays available: {entry}"
        );
    }

    let refused = client
        .rpc(
            "modality.task.submit",
            json!({"category": "image", "operation": "generate", "params": {"prompt": "a cat"},
                "files": [], "model": model("aihubmix", "ideogram-vector-1")}),
        )
        .await;
    assert_eq!(
        app_error(&refused),
        "unavailable",
        "the undocumented entry's submit is refused before any request: {refused}"
    );
    assert!(
        stub.starts("/v1/images/generations") == 0,
        "no image generation reaches the gateway"
    );

    let task_id = submit(
        &mut client,
        "image",
        "generate",
        json!({"prompt": "a cat"}),
        json!([]),
        model("aihubmix", "qwen-image"),
    )
    .await;
    let task = wait_state(&mut client, &task_id, &["succeeded"]).await;
    assert_eq!(task["result"]["files"][0]["media_type"], "image/png");
    let starts = stub
        .requests()
        .into_iter()
        .filter(|request| request.method == "POST" && request.path == "/v1/images/generations")
        .collect::<Vec<_>>();
    assert_eq!(starts.len(), 1, "the verified row starts one generation");
    let body: Value = serde_json::from_slice(&starts[0].body).unwrap();
    assert_eq!(
        body["response_format"], "b64_json",
        "the verified row asks its gateway for the inline format: {body}"
    );
    assert_eq!(body["model"], "qwen-image");

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prefixed_catalog_image_entry_sends_no_response_format_and_reads_back() {
    let stub = stub(0).await;
    let home = home("catalog-prefixed-image");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "zenmux", &stub.base_url).await;

    let task_id = submit(
        &mut client,
        "image",
        "generate",
        json!({"prompt": "a cat"}),
        json!([]),
        model("zenmux", "openai/gpt-image-2"),
    )
    .await;
    let task = wait_state(&mut client, &task_id, &["succeeded"]).await;
    assert_eq!(task["result"]["files"][0]["media_type"], "image/png");
    let starts = stub
        .requests()
        .into_iter()
        .filter(|request| request.method == "POST" && request.path == "/v1/images/generations")
        .collect::<Vec<_>>();
    assert_eq!(starts.len(), 1, "the prefixed row starts one generation");
    let body: Value = serde_json::from_slice(&starts[0].body).unwrap();
    assert!(
        body.get("response_format").is_none(),
        "a `gpt-image-` row sends no response_format: {body}"
    );
    assert_eq!(body["model"], "openai/gpt-image-2");

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn siliconflow_image_entries_list_unavailable_with_the_adapter_reason() {
    let stub = stub(0).await;
    let home = home("siliconflow-image-availability");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "siliconflow", &stub.base_url).await;

    let capabilities = client.rpc("modality.capabilities", json!({})).await;
    assert_ok(&capabilities);
    let image = capabilities["result"]["categories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|category| category["category"] == "image")
        .unwrap();
    let generate = image["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|operation| operation["operation"] == "generate")
        .unwrap()
        .clone();
    for model_id in [
        "Kwai-Kolors/Kolors",
        "Qwen/Qwen-Image",
        "black-forest-labs/FLUX.1-schnell",
    ] {
        let entry = generate["options"]
            .as_array()
            .unwrap()
            .iter()
            .find(|option| option["providerId"] == "siliconflow" && option["modelId"] == model_id)
            .unwrap_or_else(|| panic!("siliconflow/{model_id} is not an image option: {generate}"));
        assert_eq!(
            entry["available"], false,
            "siliconflow/{model_id} is unavailable: {entry}"
        );
        assert_eq!(
            entry["reason"]["dimension"], "adapter",
            "the refusal names the adapter: {entry}"
        );
    }

    let refused = client
        .rpc(
            "modality.task.submit",
            json!({"category": "image", "operation": "generate", "params": {"prompt": "a cat"},
                "files": [], "model": model("siliconflow", "Kwai-Kolors/Kolors")}),
        )
        .await;
    assert_eq!(
        app_error(&refused),
        "unavailable",
        "the siliconflow image submit is refused before any request: {refused}"
    );
    assert!(
        stub.starts("/v1/images/generations") == 0,
        "no image generation reaches the gateway"
    );

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_non_whole_word_seedance_id_is_neither_listed_nor_submitted() {
    let stub = stub(0).await;
    let home = home("seedance-word-family");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "openai", &stub.base_url).await;

    let created = "018ec73f-0000-7000-8000-0000000000f5";
    let descriptor = |model_id: &str| {
        json!({
            "modelId": model_id,
            "displayName": model_id,
            "status": "active",
            "capabilities": {"modalities":["image"],"toolCalling":false,"streaming":true,
                "structuredOutput":false,"vision":false,"audio":false,"reasoning":false},
            "metadata": {"raw": {"type": "chat",
                "modalities": {"input": ["text"], "output": ["text"]}}}
        })
    };
    let reply = client
        .rpc(
            "provider.create",
            json!({
                "providerId": created,
                "displayName": "Created",
                "connection": {"driverKind": "openai-compatible", "baseUrl": stub.base_url, "auth": {"type": "anonymous"}},
                "models": [descriptor("seedancechat"), descriptor("doubao-seedance-1-0-pro-250528"), descriptor("minimax-h3")],
                "enabled": true
            }),
        )
        .await;
    assert_ok(&reply);

    let capabilities = client.rpc("modality.capabilities", json!({})).await;
    assert_ok(&capabilities);
    let video = capabilities["result"]["categories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|category| category["category"] == "video")
        .unwrap()["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|operation| operation["operation"] == "generate")
        .unwrap()
        .clone();
    let options = video["options"].as_array().unwrap();
    assert!(
        !options
            .iter()
            .any(|option| option["modelId"] == "seedancechat"),
        "seedancechat declares no video operation: {video}"
    );
    let alias = options
        .iter()
        .find(|option| {
            option["providerId"] == created && option["modelId"] == "doubao-seedance-1-0-pro-250528"
        })
        .unwrap_or_else(|| panic!("the whole-word spelling is a video option: {video}"));
    assert_eq!(
        alias["available"], false,
        "the Ark word family is unavailable on the compatible route: {alias}"
    );
    assert!(
        alias["reason"]["detail"]
            .as_str()
            .is_some_and(|detail| !detail.is_empty()),
        "the refusal carries its reason: {alias}"
    );
    let served = options
        .iter()
        .find(|option| option["providerId"] == created && option["modelId"] == "minimax-h3")
        .unwrap_or_else(|| panic!("minimax-h3 is a video option: {video}"));
    assert_eq!(
        served["available"], true,
        "the compatible minimax id is served end to end, so the operation itself answers: {served}"
    );

    let refused = client
        .rpc(
            "modality.task.submit",
            json!({"category": "video", "operation": "generate", "params": {"prompt": "a cat"},
                "files": [], "model": model(created, "seedancechat")}),
        )
        .await;
    assert_eq!(
        app_error(&refused),
        "model_unavailable",
        "seedancechat is no selectable modality model: {refused}"
    );
    let refused = client
        .rpc(
            "modality.task.submit",
            json!({"category": "video", "operation": "generate", "params": {"prompt": "a cat"},
                "files": [], "model": model(created, "doubao-seedance-1-0-pro-250528")}),
        )
        .await;
    assert_eq!(
        app_error(&refused),
        "unavailable",
        "the whole-word spelling is refused by the adapter: {refused}"
    );
    assert_eq!(
        stub.starts("/v1/videos"),
        0,
        "no video start reaches the gateway"
    );

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

use dim_app_server::provider::managed_provider::{
    AccountSnapshot, CredentialLease, LeaseOwner, ManagedCatalog, ManagedError, ManagedFuture,
    ManagedModel, ManagedProvider, ManagedProviderRow, ProviderDescriptor, WebSearchRequest,
    WebSearchResponse,
    management::{
        BrowserLogin, BrowserLoginBegin, DeviceLogin, LoginBegin, LoginState,
        ManagedBrowserLoginComplete, ManagedLoginAttempt, Usage,
    },
};
use dim_app_server::provider::model_catalog::ModelEntry;
use rutis::host::BoxFuture;
use std::sync::{Mutex as StdMutex, Weak};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

struct MediaStub {
    root: String,
    requests: Arc<Mutex<Vec<Recorded>>>,
}

async fn media_stub(pending: usize) -> MediaStub {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let polls = Arc::new(AtomicUsize::new(0));
    let state = StubState {
        requests: requests.clone(),
        polls,
        pending,
        base: format!("http://{address}"),
    };
    let app = Router::new().fallback(media_handle).with_state(state);
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    MediaStub {
        root: format!("http://{address}"),
        requests,
    }
}

async fn media_handle(State(state): State<StubState>, request: Request) -> Response {
    let method = request.method().as_str().to_owned();
    let path = request.uri().path().to_owned();
    let query = request.uri().query().unwrap_or_default().to_owned();
    let headers = request
        .headers()
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_owned(),
                value.to_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    let body = axum::body::to_bytes(request.into_body(), 1 << 20)
        .await
        .unwrap()
        .to_vec();
    state.requests.lock().unwrap().push(Recorded {
        method: method.clone(),
        path: path.clone(),
        query,
        headers,
        body: body.clone(),
    });
    match (method.as_str(), path.as_str()) {
        ("POST", "/contents/generations/tasks") => {
            json_reply(StatusCode::OK, json!({"id": "ark-task-1"}))
        }
        ("GET", "/contents/generations/tasks/ark-task-1") => {
            let poll = state.polls.fetch_add(1, Ordering::SeqCst) + 1;
            if poll <= state.pending {
                json_reply(
                    StatusCode::OK,
                    json!({"id": "ark-task-1", "status": "running"}),
                )
            } else {
                json_reply(
                    StatusCode::OK,
                    json!({"id": "ark-task-1", "status": "succeeded",
                        "content": {"video_url": format!("{}/video.mp4", state.base)}}),
                )
            }
        }
        ("POST", "/v2/video_generation") => json_reply(
            StatusCode::OK,
            json!({"task_id": "mm-task-1", "base_resp": {"status_code": 0, "status_msg": ""}}),
        ),
        ("GET", "/v2/query/video_generation/mm-task-1") => {
            let poll = state.polls.fetch_add(1, Ordering::SeqCst) + 1;
            if poll <= state.pending {
                json_reply(
                    StatusCode::OK,
                    json!({"id": "mm-task-1", "status": "running",
                        "base_resp": {"status_code": 0, "status_msg": ""}}),
                )
            } else {
                json_reply(
                    StatusCode::OK,
                    json!({"id": "mm-task-1", "status": "succeeded",
                        "content": {"url": format!("{}/video.mp4", state.base)},
                        "base_resp": {"status_code": 0, "status_msg": ""}}),
                )
            }
        }
        ("POST", "/images/generations") => json_reply(
            StatusCode::OK,
            json!({"created": 1, "data": [{"url": format!("{}/image.png", state.base)}]}),
        ),
        ("POST", "/v1/images/generations") => json_reply(
            StatusCode::OK,
            json!({"data": [{"url": format!("{}/image.png", state.base)}],
                "base_resp": {"status_code": 0, "status_msg": ""}}),
        ),
        ("GET", "/image.png") => {
            (StatusCode::OK, [("content-type", "image/png")], PNG).into_response()
        }
        ("GET", "/video.mp4") => {
            (StatusCode::OK, [("content-type", "video/mp4")], VIDEO).into_response()
        }
        _ => json_reply(
            StatusCode::NOT_FOUND,
            json!({"error": {"message": "no route"}}),
        ),
    }
}

struct RelayFixture {
    base_url: String,
    account: StdMutex<AccountSnapshot>,
    watch: watch::Sender<Option<bool>>,
}

impl LeaseOwner for RelayFixture {
    fn release(&self, _: &str) {}
}

struct RelayProvider(Arc<RelayFixture>);

impl RelayProvider {
    fn lease(&self) -> CredentialLease {
        CredentialLease::new(
            self.0.account.lock().unwrap().clone(),
            dim_agent_capabilities::host::ModelProtocol::OpenaiCompatible,
            self.0.base_url.clone(),
            Default::default(),
            CREDENTIAL.into(),
            "relay-lease-1".into(),
            Arc::downgrade(&self.0) as Weak<dyn LeaseOwner>,
        )
    }
}

fn relay_ready<T: Send + 'static>(value: Result<T, ManagedError>) -> ManagedFuture<T> {
    Box::pin(async move { value })
}

impl ManagedProvider for RelayProvider {
    fn providers(&self) -> Vec<ProviderDescriptor> {
        vec![ProviderDescriptor {
            provider_id: "dimcode-api-oauth".into(),
            display_name: "Dim account".into(),
            login_methods: vec!["browser".into()],
            default_directory: Some("https://accounts.example".into()),
        }]
    }
    fn status(&self, _: &str) -> ManagedFuture<AccountSnapshot> {
        relay_ready(Ok(self.0.account.lock().unwrap().clone()))
    }
    fn subscribe_account(&self) -> watch::Receiver<Option<bool>> {
        self.0.watch.subscribe()
    }
    fn recover(&self, _: &str) -> ManagedFuture<AccountSnapshot> {
        relay_ready(Ok(self.0.account.lock().unwrap().clone()))
    }
    fn begin_browser(&self, _: BrowserLoginBegin) -> ManagedFuture<BrowserLogin> {
        relay_ready(Err(ManagedError::InvalidInput))
    }
    fn complete_browser(&self, _: ManagedBrowserLoginComplete) -> ManagedFuture<AccountSnapshot> {
        relay_ready(Err(ManagedError::InvalidInput))
    }
    fn begin_device(&self, _: LoginBegin) -> ManagedFuture<DeviceLogin> {
        relay_ready(Err(ManagedError::InvalidInput))
    }
    fn attempt_status(&self, _: &ManagedLoginAttempt) -> Result<LoginState, ManagedError> {
        Ok(LoginState::Failed {
            error: "no interactive login in a fixture".into(),
        })
    }
    fn cancel_attempt(&self, _: ManagedLoginAttempt) -> ManagedFuture<()> {
        relay_ready(Ok(()))
    }
    fn logout(&self, _: &str) -> ManagedFuture<AccountSnapshot> {
        relay_ready(Err(ManagedError::InvalidInput))
    }
    fn usage(&self, _: &str) -> ManagedFuture<Usage> {
        relay_ready(Err(ManagedError::InvalidInput))
    }
    fn web_search(
        &self,
        _: WebSearchRequest,
        _: CancellationToken,
    ) -> ManagedFuture<WebSearchResponse> {
        relay_ready(Err(ManagedError::InvalidInput))
    }
    fn catalog(&self, _: &str, _: CancellationToken) -> ManagedFuture<ManagedCatalog> {
        let entry = |model_id: &str, capabilities: &[&str]| {
            let entry: ModelEntry = serde_json::from_value(json!({
                "modelId": model_id,
                "displayName": model_id,
                "status": "active",
                "capabilities": {"modalities":["text","image"],"toolCalling":false,"streaming":true,
                    "structuredOutput":false,"vision":true,"audio":false,"reasoning":false,
                    "contextWindow":131072,"maxOutputTokens":8192},
                "metadata": {"raw": {"modalityCapabilities": capabilities}},
            }))
            .unwrap();
            ManagedModel {
                entry,
                protocol: dim_agent_capabilities::host::ModelProtocol::OpenaiCompatible,
                unavailable_reason: None,
                zdr: false,
            }
        };
        relay_ready(Ok(ManagedCatalog {
            account: self.0.account.lock().unwrap().clone(),
            models: vec![
                entry("seedance-2.0", &["video.generate"]),
                entry("seedream-5.0", &["image.generate", "image.edit"]),
                entry("minimax-h3", &["video.generate"]),
            ],
        }))
    }
    fn credential(&self, _: &str, _: &str) -> ManagedFuture<CredentialLease> {
        relay_ready(Ok(self.lease()))
    }
    fn recover_rejected(&self, _: &CredentialLease) -> ManagedFuture<CredentialLease> {
        relay_ready(Err(ManagedError::TokenMissing))
    }
    fn finish_rejected(&self, _: &CredentialLease) -> ManagedFuture<()> {
        relay_ready(Ok(()))
    }
    fn quiesce(&self) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }
}

struct RelayPlugin(Arc<RelayFixture>);

impl rutis::Plugin for RelayPlugin {
    type Deps = ();
    fn name(&self) -> &str {
        "RelayFixture"
    }
    async fn apply(&self, ctx: &rutis::Ctx, (): ()) -> rutis::Result {
        ctx.provide_as::<dyn ManagedProvider>(Arc::new(RelayProvider(self.0.clone())))?;
        Ok(())
    }
}

async fn start_in_relay(home: PathBuf, base_url: &str) -> RunningServer {
    let fixture = Arc::new(RelayFixture {
        base_url: base_url.to_owned(),
        account: StdMutex::new(
            serde_json::from_value(json!({
                "credentialEpoch": "fixture-epoch", "generation": 1,
                "account": {"issuer": "https://accounts.example", "subject": "fixture",
                    "grantedScopes": []}
            }))
            .unwrap(),
        ),
        watch: watch::channel(Some(true)).0,
    });
    let provider = fixture.clone();
    let socket_dir = private_socket_dir();
    let config = ServerConfig {
        product_home: Some(home.clone()),
        target_home: Some(home.join("native")),
        unix_path: Some(socket_dir.0.join("server.sock")),
        managed_provider: Some(ManagedProviderRow(Arc::new(move |builtins, _| {
            let provider = provider.clone();
            builtins
                .builtins
                .register::<Value, _, _>("RelayFixture", move |_| {
                    Ok(RelayPlugin(provider.clone()))
                });
            "RelayFixture".to_owned()
        }))),
        ..Default::default()
    };
    let mut builder = AgentBuilder::new(AgentConfig::default());
    builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(Arc::new(
        dim_agent_runtime::MemoryTimelineStore::default(),
    )));
    dim_agent_capabilities::defaults::install(&mut builder);
    dim_agent_capabilities::defaults::mock_model_hosts(&mut builder);
    dim_agent_capabilities::defaults::tool_host(&mut builder, Arc::new(MockTools));
    dim_app_server::collaboration::install(&mut builder);
    dim_modality_aimux::install(&mut builder);
    dim_modality::install(&mut builder);
    let server = serve(builder, config).await.unwrap();
    hold_cleanup_dir(socket_dir);
    server
}

fn ark_shape_assertions(body: &Value, first: &[u8], last: &[u8]) {
    assert_eq!(
        body["content"][0]["type"], "text",
        "the prompt leads: {body}"
    );
    assert_eq!(
        body["resolution"], "720p",
        "the top-level resolution maps into the Ark wire key: {body}"
    );
    assert_eq!(body["ratio"], "16:9", "the numeric ratio wire key: {body}");
    assert_eq!(
        body["duration"], 4,
        "durationSeconds is the wire duration: {body}"
    );
    assert_eq!(
        body["generate_audio"], true,
        "generateAudio is the wire generate_audio: {body}"
    );
    let images: Vec<&Value> = body["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["type"] == "image_url")
        .collect();
    assert_eq!(
        images.len(),
        2,
        "one first frame and one last frame: {body}"
    );
    let first_frame = images
        .iter()
        .find(|item| item["role"] == "first_frame")
        .unwrap_or_else(|| panic!("no first_frame content item: {body}"));
    let last_frame = images
        .iter()
        .find(|item| item["role"] == "last_frame")
        .unwrap_or_else(|| panic!("no last_frame content item: {body}"));
    let data_uri = |bytes: &[u8]| {
        format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        )
    };
    assert_eq!(first_frame["image_url"]["url"], data_uri(first));
    assert_eq!(last_frame["image_url"]["url"], data_uri(last));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_relay_serves_a_seedance_video_on_the_ark_route() {
    let stub = media_stub(1).await;
    let home = home("relay-ark");
    let server = start_in_relay(home.clone(), &stub.root).await;
    let mut client = Client::new(&server).await;
    let refreshed = client
        .rpc(
            "provider.refresh",
            json!({"providerId": "dimcode-api-oauth"}),
        )
        .await;
    assert_ok(&refreshed);

    let first = [PNG, b"-first"].concat();
    let last = [PNG, b"-last"].concat();
    let task_id = submit(
        &mut client,
        "video",
        "generate",
        json!({"prompt": "a paper boat on a pond", "resolution": "720p", "durationSeconds": 4,
            "aspectRatio": "16:9", "generateAudio": true, "lastFrame": "last.png"}),
        json!([
            {"name": "last.png", "media_type": "image/png",
                "data_base64": base64::engine::general_purpose::STANDARD.encode(&last)},
            {"name": "first.png", "media_type": "image/png",
                "data_base64": base64::engine::general_purpose::STANDARD.encode(&first)},
        ]),
        model("dimcode-api-oauth", "seedance-2.0"),
    )
    .await;
    let task = wait_state(&mut client, &task_id, &["succeeded"]).await;
    assert_no_credential(&task);
    assert_eq!(
        read_result(&mut client, &task_id, "video-1.mp4").await,
        VIDEO,
        "the succeeded task's video_url downloads and lands: {}",
        task["result"]["files"]
    );

    {
        let requests = stub.requests.lock().unwrap();
        let create = requests
            .iter()
            .find(|request| {
                request.method == "POST" && request.path == "/contents/generations/tasks"
            })
            .expect("the stub saw the Ark task creation");
        let body: Value = serde_json::from_slice(&create.body).unwrap();
        assert_eq!(body["model"], "seedance-2.0");
        ark_shape_assertions(&body, &first, &last);
        assert!(
            requests.iter().any(|request| request.method == "GET"
                && request.path == "/contents/generations/tasks/ark-task-1"),
            "the task id polls the Ark status route"
        );
        assert!(
            requests.iter().any(|request| request.path == "/video.mp4"),
            "the result downloads from the task's video_url"
        );
    }

    let task_id = submit(
        &mut client,
        "video",
        "generate",
        json!({"prompt": "a paper boat on a pond", "durationSeconds": 15}),
        json!([]),
        model("dimcode-api-oauth", "seedance-2.0"),
    )
    .await;
    let task = wait_state(&mut client, &task_id, &["succeeded"]).await;
    assert_no_credential(&task);
    for seconds in [3, 16] {
        let refused = client
            .rpc(
                "modality.task.submit",
                json!({"category": "video", "operation": "generate",
                    "params": {"prompt": "a paper boat on a pond", "durationSeconds": seconds},
                    "files": [], "model": model("dimcode-api-oauth", "seedance-2.0")}),
            )
            .await;
        assert_eq!(
            app_error(&refused),
            "invalid_input",
            "the relay alias refuses durationSeconds={seconds} outside the 2.0 family: {refused}"
        );
    }
    assert_eq!(
        stub.requests
            .lock()
            .unwrap()
            .iter()
            .filter(
                |request| request.method == "POST" && request.path == "/contents/generations/tasks"
            )
            .count(),
        2,
        "4 and 15 seconds reach the create path; 3 and 16 seconds send nothing"
    );

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_bytedance_row_serves_a_seedance_video_on_the_ark_route() {
    let stub = media_stub(1).await;
    let home = home("bytedance-ark");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "bytedance", &stub.root).await;

    let first = [PNG, b"-first"].concat();
    let last = [PNG, b"-last"].concat();
    let task_id = submit(
        &mut client,
        "video",
        "generate",
        json!({"prompt": "a paper boat on a pond", "resolution": "720p", "durationSeconds": 4,
            "aspectRatio": "16:9", "generateAudio": true, "lastFrame": "last.png"}),
        json!([
            {"name": "last.png", "media_type": "image/png",
                "data_base64": base64::engine::general_purpose::STANDARD.encode(&last)},
            {"name": "first.png", "media_type": "image/png",
                "data_base64": base64::engine::general_purpose::STANDARD.encode(&first)},
        ]),
        model("bytedance", "doubao-seedance-1-0-pro-250528"),
    )
    .await;
    let task = wait_state(&mut client, &task_id, &["succeeded"]).await;
    assert_no_credential(&task);
    assert_eq!(
        read_result(&mut client, &task_id, "video-1.mp4").await,
        VIDEO,
        "the succeeded task's video_url downloads and lands: {}",
        task["result"]["files"]
    );

    {
        let requests = stub.requests.lock().unwrap();
        let create = requests
            .iter()
            .find(|request| {
                request.method == "POST" && request.path == "/contents/generations/tasks"
            })
            .expect("the stub saw the Ark task creation");
        assert_eq!(
            create.header("authorization"),
            Some("Bearer test-credential"),
            "the row's Authorization credential reaches the endpoint"
        );
        let body: Value = serde_json::from_slice(&create.body).unwrap();
        assert_eq!(body["model"], "doubao-seedance-1-0-pro-250528");
        ark_shape_assertions(&body, &first, &last);
    }

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_bytedance_seedance_duration_is_gated_by_the_models_own_range() {
    let stub = media_stub(0).await;
    let home = home("bytedance-duration");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "bytedance", &stub.root).await;

    let creates = || {
        stub.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| {
                request.method == "POST" && request.path == "/contents/generations/tasks"
            })
            .count()
    };
    for seconds in [2, 12] {
        let task_id = submit(
            &mut client,
            "video",
            "generate",
            json!({"prompt": "a paper boat on a pond", "durationSeconds": seconds}),
            json!([]),
            model("bytedance", "doubao-seedance-1-0-pro-250528"),
        )
        .await;
        let task = wait_state(&mut client, &task_id, &["succeeded"]).await;
        assert_no_credential(&task);
    }
    assert_eq!(creates(), 2, "2 and 12 seconds reach the create path");

    for seconds in [1, 60] {
        let refused = client
            .rpc(
                "modality.task.submit",
                json!({"category": "video", "operation": "generate",
                    "params": {"prompt": "a paper boat on a pond", "durationSeconds": seconds},
                    "files": [], "model": model("bytedance", "doubao-seedance-1-0-pro-250528")}),
            )
            .await;
        assert_eq!(
            app_error(&refused),
            "invalid_input",
            "durationSeconds={seconds} is outside Seedance 1.0 pro's range: {refused}"
        );
    }
    assert_eq!(
        creates(),
        2,
        "1 and 60 seconds fail locally and send no create request"
    );

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_registered_ark_endpoint_keeps_its_duration_within_the_wire_range() {
    let stub = media_stub(1).await;
    let home = home("ark-endpoint-duration");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "bytedance", &stub.root).await;

    let endpoint = "ep-20261203120000-abc123";
    let list = client.rpc("provider.list", json!({})).await;
    assert_ok(&list);
    let version = list["result"]["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|provider| provider["providerId"] == "bytedance")
        .unwrap()["version"]
        .as_u64()
        .unwrap();
    let added = client
        .rpc(
            "provider.models.create",
            json!({"providerId": "bytedance", "expectedVersion": version,
                "model": {"modelId": endpoint, "displayName": endpoint, "status": "active",
                    "capabilities": {"modalities": ["image"], "toolCalling": false,
                        "streaming": true, "structuredOutput": false, "vision": false,
                        "audio": false, "reasoning": false},
                    "metadata": {"raw": {"modalityCapabilities": ["video.generate"]}}}}),
        )
        .await;
    assert_ok(&added);

    let creates = || {
        stub.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| {
                request.method == "POST" && request.path == "/contents/generations/tasks"
            })
            .count()
    };
    assert_eq!(creates(), 0, "the endpoint is registered before any create");

    let beyond = u32::MAX as u64 + 1;
    let refused = client
        .rpc(
            "modality.task.submit",
            json!({"category": "video", "operation": "generate",
                "params": {"prompt": "a paper boat on a pond", "durationSeconds": beyond},
                "files": [], "model": model("bytedance", endpoint)}),
        )
        .await;
    assert_eq!(
        app_error(&refused),
        "invalid_input",
        "durationSeconds={beyond} is beyond the wire range: {refused}"
    );
    assert_eq!(
        creates(),
        0,
        "a value beyond the wire range sends no create request"
    );

    let task_id = submit(
        &mut client,
        "video",
        "generate",
        json!({"prompt": "a paper boat on a pond", "durationSeconds": 5}),
        json!([]),
        model("bytedance", endpoint),
    )
    .await;
    let task = wait_state(&mut client, &task_id, &["succeeded"]).await;
    assert_no_credential(&task);

    {
        let requests = stub.requests.lock().unwrap();
        let create = requests
            .iter()
            .find(|request| {
                request.method == "POST" && request.path == "/contents/generations/tasks"
            })
            .expect("the stub saw the Ark task creation");
        let body: Value = serde_json::from_slice(&create.body).unwrap();
        assert_eq!(body["model"], endpoint);
        assert_eq!(
            body["duration"], 5,
            "an ordinary duration reaches the create body unchanged: {body}"
        );
    }
    assert_eq!(
        creates(),
        1,
        "the ordinary duration reaches the create path"
    );

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_minimax_row_serves_an_h3_video_on_its_native_route() {
    let stub = media_stub(1).await;
    let home = home("minimax-h3");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "minimax", &stub.root).await;

    let first = [FRAME_PNG, b"-first"].concat();
    let last = [FRAME_PNG, b"-last"].concat();
    let task_id = submit(
        &mut client,
        "video",
        "generate",
        json!({"prompt": "a paper boat on a pond", "resolution": "768P", "durationSeconds": 4,
            "aspectRatio": "adaptive", "lastFrame": "last.png"}),
        json!([
            {"name": "last.png", "media_type": "image/png",
                "data_base64": base64::engine::general_purpose::STANDARD.encode(&last)},
            {"name": "first.png", "media_type": "image/png",
                "data_base64": base64::engine::general_purpose::STANDARD.encode(&first)},
        ]),
        model("minimax", "MiniMax-H3"),
    )
    .await;
    let task = wait_state(&mut client, &task_id, &["succeeded"]).await;
    assert_no_credential(&task);
    assert_eq!(
        read_result(&mut client, &task_id, "video-1.mp4").await,
        VIDEO,
        "the succeeded task's url downloads and lands: {}",
        task["result"]["files"]
    );

    {
        let requests = stub.requests.lock().unwrap();
        let create = requests
            .iter()
            .find(|request| request.method == "POST" && request.path == "/v2/video_generation")
            .expect("the stub saw the MiniMax task creation");
        assert_eq!(
            create.header("authorization"),
            Some("Bearer test-credential"),
            "the catalog's x-api-key credential bridges onto the Bearer scheme"
        );
        assert_eq!(
            create.header("x-api-key"),
            None,
            "the custom spelling leaves the wire once bridged"
        );
        let body: Value = serde_json::from_slice(&create.body).unwrap();
        assert_eq!(body["model"], "MiniMax-H3");
        assert_eq!(
            body["content"][0]["type"], "text",
            "the prompt leads: {body}"
        );
        assert_eq!(
            body["resolution"], "768P",
            "the top-level resolution maps into the MiniMax wire key: {body}"
        );
        assert_eq!(
            body["duration"], 4,
            "durationSeconds is the wire duration: {body}"
        );
        assert_eq!(
            body["ratio"], "adaptive",
            "the adaptive ratio travels the provider options: {body}"
        );
        let last_frame = body["content"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["role"] == "last_frame")
            .unwrap_or_else(|| panic!("no last_frame content item: {body}"));
        assert!(
            last_frame["image_url"]["url"]
                .as_str()
                .is_some_and(|url| url.starts_with("data:image/png;base64,")),
            "the last frame travels as a data URI: {body}"
        );
        assert!(
            requests.iter().any(|request| request.method == "GET"
                && request.path == "/v2/query/video_generation/mm-task-1"),
            "the task id polls the MiniMax status route"
        );
    }

    for (model_id, seconds) in [("MiniMax-H3", 3), ("MiniMax-H3-Max", 4)] {
        let refused = client
            .rpc(
                "modality.task.submit",
                json!({"category": "video", "operation": "generate",
                    "params": {"prompt": "a paper boat", "resolution": "768P", "durationSeconds": seconds},
                    "files": [], "model": model("minimax", model_id)}),
            )
            .await;
        assert_eq!(
            app_error(&refused),
            "invalid_input",
            "{model_id} durationSeconds={seconds} is below the tier floor: {refused}"
        );
    }
    assert_eq!(
        stub.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request.method == "POST" && request.path == "/v2/video_generation")
            .count(),
        1,
        "the refused submissions send nothing upstream"
    );

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_bytedance_row_serves_a_seedream_image_and_downloads_it() {
    let stub = media_stub(0).await;
    let home = home("bytedance-image");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "bytedance", &stub.root).await;

    let task_id = submit(
        &mut client,
        "image",
        "generate",
        json!({"prompt": "a red cube"}),
        json!([]),
        model("bytedance", "doubao-seedream-4-0-250828"),
    )
    .await;
    let task = wait_state(&mut client, &task_id, &["succeeded"]).await;
    assert_no_credential(&task);
    assert_eq!(task["result"]["files"][0]["media_type"], "image/png");
    assert_eq!(task["result"]["files"][0]["sha256"], sha256(PNG));

    {
        let requests = stub.requests.lock().unwrap();
        let create = requests
            .iter()
            .find(|request| request.method == "POST" && request.path == "/images/generations")
            .expect("the stub saw the image generation");
        assert_eq!(
            create.header("authorization"),
            Some("Bearer test-credential")
        );
        let body: Value = serde_json::from_slice(&create.body).unwrap();
        assert_eq!(body["model"], "doubao-seedream-4-0-250828");
        assert!(
            requests.iter().any(|request| request.path == "/image.png"),
            "the package downloads the URL the endpoint answered"
        );
    }

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_daemon_validation_follows_the_seedream_image_schema() {
    let stub = media_stub(0).await;
    let home = home("seedream-schema");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "bytedance", &stub.root).await;

    let creates = || {
        stub.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request.method == "POST" && request.path == "/images/generations")
            .count()
    };
    let reference = base64::engine::general_purpose::STANDARD.encode([PNG, b"-reference"].concat());
    let reference_file = json!([{"name": "reference.png", "media_type": "image/png",
        "data_base64": reference}]);
    for (operation, params, files, why) in [
        (
            "generate",
            json!({"prompt": "a red cube", "n": 2}),
            json!([]),
            "Seedream takes one image per call",
        ),
        (
            "generate",
            json!({"prompt": "a red cube", "aspectRatio": "16:9"}),
            json!([]),
            "the Seedream route names no aspect ratio",
        ),
        (
            "edit",
            json!({"prompt": "a red cube", "mask": "reference.png"}),
            reference_file.clone(),
            "Seedream takes no mask",
        ),
        (
            "edit",
            json!({}),
            reference_file.clone(),
            "a Seedream edit requires a prompt",
        ),
    ] {
        let refused = client
            .rpc(
                "modality.task.submit",
                json!({"category": "image", "operation": operation, "params": params,
                    "files": files, "model": model("bytedance", "doubao-seedream-4-0-250828")}),
            )
            .await;
        assert_eq!(
            app_error(&refused),
            "invalid_input",
            "{why} — refused before anything is written: {refused}"
        );
    }
    assert_eq!(creates(), 0, "every schema refusal sends nothing upstream");

    let task_id = submit(
        &mut client,
        "image",
        "generate",
        json!({"prompt": "a red cube"}),
        json!([]),
        model("bytedance", "doubao-seedream-4-0-250828"),
    )
    .await;
    let task = wait_state(&mut client, &task_id, &["succeeded"]).await;
    assert_no_credential(&task);

    let task_id = submit(
        &mut client,
        "image",
        "edit",
        json!({"prompt": "a red cube"}),
        reference_file,
        model("bytedance", "doubao-seedream-4-0-250828"),
    )
    .await;
    let task = wait_state(&mut client, &task_id, &["succeeded"]).await;
    assert_no_credential(&task);
    assert_eq!(
        creates(),
        2,
        "one generation and one reference edit reach the endpoint"
    );

    {
        let requests = stub.requests.lock().unwrap();
        let bodies: Vec<Value> = requests
            .iter()
            .filter(|request| request.method == "POST" && request.path == "/images/generations")
            .map(|request| serde_json::from_slice(&request.body).unwrap())
            .collect();
        assert!(
            bodies[0].get("image").is_none(),
            "a generation sends no reference image: {}",
            bodies[0]
        );
        assert_eq!(
            bodies[1]["prompt"], "a red cube",
            "the edit prompt travels: {}",
            bodies[1]
        );
        assert!(
            bodies[1].get("image").is_some() && bodies[1].get("mask").is_none(),
            "the reference image travels and no mask does: {}",
            bodies[1]
        );
    }

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_daemon_validation_follows_the_h3_image_schema() {
    let stub = media_stub(0).await;
    let home = home("h3-image-schema");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "minimax", &stub.root).await;

    let creates = || {
        stub.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request.method == "POST" && request.path == "/v1/images/generations")
            .count()
    };
    for (params, why) in [
        (
            json!({"prompt": "a red cube", "n": 2}),
            "MiniMax H3 takes one image per call",
        ),
        (
            json!({"prompt": "a red cube", "seed": 1}),
            "the MiniMax H3 route names no seed",
        ),
        (
            json!({"prompt": "a red cube", "mask": "reference.png"}),
            "the MiniMax H3 route takes no mask",
        ),
        (json!({}), "a MiniMax H3 generation requires a prompt"),
    ] {
        let refused = client
            .rpc(
                "modality.task.submit",
                json!({"category": "image", "operation": "generate", "params": params,
                    "files": [], "model": model("minimax", "MiniMax-H3-Image")}),
            )
            .await;
        assert_eq!(
            app_error(&refused),
            "invalid_input",
            "{why} — refused before anything is written: {refused}"
        );
    }
    assert_eq!(creates(), 0, "every schema refusal sends nothing upstream");

    let task_id = submit(
        &mut client,
        "image",
        "generate",
        json!({"prompt": "a red cube", "aspectRatio": "1:1"}),
        json!([]),
        model("minimax", "MiniMax-H3-Image"),
    )
    .await;
    let task = wait_state(&mut client, &task_id, &["succeeded"]).await;
    assert_no_credential(&task);
    assert_eq!(creates(), 1, "one generation reaches the endpoint");

    {
        let requests = stub.requests.lock().unwrap();
        let create = requests
            .iter()
            .find(|request| request.method == "POST" && request.path == "/v1/images/generations")
            .expect("the stub saw the MiniMax image generation");
        let body: Value = serde_json::from_slice(&create.body).unwrap();
        assert_eq!(body["model"], "MiniMax-H3-Image");
        assert_eq!(body["prompt"], "a red cube");
        assert_eq!(body["n"], 1, "the package sends one image: {body}");
        assert_eq!(body["aspect_ratio"], "1:1", "the ratio travels: {body}");
        assert!(body.get("seed").is_none(), "no seed travels: {body}");
    }

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_daemon_validation_follows_the_route_schema() {
    let stub = media_stub(0).await;
    let home = home("route-schema");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "minimax", &stub.root).await;

    for (params, why) in [
        (
            json!({"prompt": "a boat", "fps": 24}),
            "the route names no fps",
        ),
        (
            json!({"prompt": "a boat", "resolution": "1280x720"}),
            "the resolution is a tier, not pixels",
        ),
        (
            json!({"prompt": "a boat", "durationSeconds": 3}),
            "four seconds is the H3 floor",
        ),
        (
            json!({"prompt": "a boat", "aspectRatio": "2:1"}),
            "the ratio enum is closed",
        ),
    ] {
        let refused = client
            .rpc(
                "modality.task.submit",
                json!({"category": "video", "operation": "generate",
                    "params": params, "files": [], "model": model("minimax", "MiniMax-H3")}),
            )
            .await;
        assert_eq!(
            app_error(&refused),
            "invalid_input",
            "{why} — refused before anything is written: {refused}"
        );
    }
    assert!(
        stub.requests.lock().unwrap().is_empty(),
        "every schema refusal sends nothing upstream"
    );

    let accepted = client
        .rpc(
            "modality.task.submit",
            json!({"category": "video", "operation": "generate",
                "params": {"prompt": "a paper boat on a pond", "durationSeconds": 4, "aspectRatio": "adaptive"},
                "files": [], "model": model("minimax", "MiniMax-H3")}),
        )
        .await;
    assert_ok(&accepted);

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_pixel_resolution_still_validates_on_the_compatible_route() {
    let stub = stub(1).await;
    let home = home("pixel-schema");
    let server = start_in_relay(home.clone(), &stub.base_url).await;
    let mut client = Client::new(&server).await;
    let refreshed = client
        .rpc(
            "provider.refresh",
            json!({"providerId": "dimcode-api-oauth"}),
        )
        .await;
    assert_ok(&refreshed);

    let accepted = client
        .rpc(
            "modality.task.submit",
            json!({"category": "video", "operation": "generate",
                "params": {"prompt": "a boat", "resolution": "1280x720"},
                "files": [], "model": model("dimcode-api-oauth", "minimax-h3")}),
        )
        .await;
    assert_ok(&accepted);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_adaptive_ratio_reaches_the_minimax_wire_through_the_provider_options() {
    let stub = media_stub(0).await;
    let home = home("minimax-adaptive");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "minimax", &stub.root).await;

    let first = [FRAME_PNG, b"-first"].concat();
    let files = json!([{"name": "first.png", "media_type": "image/png",
        "data_base64": base64::engine::general_purpose::STANDARD.encode(&first)}]);
    let task_id = submit(
        &mut client,
        "video",
        "generate",
        json!({"prompt": "a paper boat", "durationSeconds": 4, "aspectRatio": "adaptive"}),
        files,
        model("minimax", "MiniMax-H3"),
    )
    .await;
    let task = wait_state(&mut client, &task_id, &["succeeded"]).await;
    assert_eq!(state_of(&task), "succeeded", "{task}");

    {
        let requests = stub.requests.lock().unwrap();
        let create = requests
            .iter()
            .find(|request| request.method == "POST" && request.path == "/v2/video_generation")
            .expect("the stub saw the MiniMax task creation");
        let body: Value = serde_json::from_slice(&create.body).unwrap();
        assert_eq!(
            body["ratio"], "adaptive",
            "the adaptive ratio travels the provider options onto the wire: {body}"
        );
    }

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_adaptive_ratio_reaches_the_ark_wire_verbatim() {
    let stub = media_stub(0).await;
    let home = home("ark-adaptive");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "bytedance", &stub.root).await;

    let first = [PNG, b"-first"].concat();
    for (aspect_ratio, expected) in [("adaptive", "adaptive"), ("16:9", "16:9")] {
        let files = json!([{"name": "first.png", "media_type": "image/png",
            "data_base64": base64::engine::general_purpose::STANDARD.encode(&first)}]);
        let task_id = submit(
            &mut client,
            "video",
            "generate",
            json!({"prompt": "a paper boat", "durationSeconds": 4, "aspectRatio": aspect_ratio}),
            files,
            model("bytedance", "doubao-seedance-1-0-pro-250528"),
        )
        .await;
        let task = wait_state(&mut client, &task_id, &["succeeded", "failed"]).await;
        assert_eq!(state_of(&task), "succeeded", "{task}");
        let requests = stub.requests.lock().unwrap();
        let create = requests
            .iter()
            .rfind(|request| {
                request.method == "POST" && request.path == "/contents/generations/tasks"
            })
            .expect("the stub saw the creation");
        let body: Value = serde_json::from_slice(&create.body).unwrap();
        assert_eq!(
            body["ratio"], expected,
            "{aspect_ratio} on the wire: {body}"
        );
    }

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_last_frame_names_a_url_and_consumes_no_file() {
    let stub = media_stub(0).await;
    let home = home("lastframe-url");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "bytedance", &stub.root).await;

    let first = [PNG, b"-first"].concat();
    let url = "https://frames.example/last.png";
    let task_id = submit(
        &mut client,
        "video",
        "generate",
        json!({"prompt": "a paper boat", "durationSeconds": 4, "aspectRatio": "16:9",
            "lastFrame": url}),
        json!([{"name": "first.png", "media_type": "image/png",
            "data_base64": base64::engine::general_purpose::STANDARD.encode(&first)}]),
        model("bytedance", "doubao-seedance-1-0-pro-250528"),
    )
    .await;
    let task = wait_state(&mut client, &task_id, &["succeeded"]).await;
    assert_eq!(state_of(&task), "succeeded", "{task}");

    {
        let requests = stub.requests.lock().unwrap();
        let create = requests
            .iter()
            .find(|request| {
                request.method == "POST" && request.path == "/contents/generations/tasks"
            })
            .expect("the stub saw the Ark task creation");
        let body: Value = serde_json::from_slice(&create.body).unwrap();
        let last_frame = body["content"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["role"] == "last_frame")
            .unwrap_or_else(|| panic!("no last_frame content item: {body}"));
        assert_eq!(
            last_frame["image_url"]["url"], url,
            "the URL travels as itself, never downloaded: {body}"
        );
        let images: Vec<&Value> = body["content"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["type"] == "image_url")
            .collect();
        assert_eq!(
            images.len(),
            2,
            "exactly the first frame and the URL last frame travel: {body}"
        );
    }

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_video_with_two_unclaimed_inputs_refuses_before_any_request() {
    let stub = media_stub(0).await;
    let home = home("multi-input");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "bytedance", &stub.root).await;

    let encode = base64::engine::general_purpose::STANDARD.encode(PNG);
    let task_id = submit(
        &mut client,
        "video",
        "generate",
        json!({"prompt": "a paper boat", "durationSeconds": 4, "aspectRatio": "16:9"}),
        json!([
            {"name": "one.png", "media_type": "image/png", "data_base64": encode},
            {"name": "two.png", "media_type": "image/png", "data_base64": encode},
            {"name": "three.png", "media_type": "image/png", "data_base64": encode},
        ]),
        model("bytedance", "doubao-seedance-1-0-pro-250528"),
    )
    .await;
    let task = wait_state(&mut client, &task_id, &["failed"]).await;
    assert_eq!(
        task["error"]["code"], "invalid_input",
        "the input boundary refuses before billing: {task}"
    );
    assert!(
        task["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("first frame"),
        "the refusal names the input boundary: {task}"
    );
    assert!(
        stub.requests.lock().unwrap().is_empty(),
        "the refused submission sends nothing upstream: {:?}",
        stub.requests.lock().unwrap()
    );

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn capabilities_list_the_h3_models_available_and_the_legacy_ids_unavailable() {
    let stub = stub(0).await;
    let home = home("h3-capabilities");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "minimax", &stub.base_url).await;

    let capabilities = client.rpc("modality.capabilities", json!({})).await;
    assert_ok(&capabilities);
    let video_generate = capabilities["result"]["categories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|category| category["category"] == "video")
        .unwrap()["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|operation| operation["operation"] == "generate")
        .unwrap()
        .clone();
    let options = video_generate["options"].as_array().unwrap();
    for model_id in [
        "MiniMax-H3",
        "MiniMax-H3-Highspeed",
        "MiniMax-H3-Lite",
        "MiniMax-H3-Max",
    ] {
        assert!(
            options.iter().any(|option| {
                option["providerId"] == "minimax"
                    && option["modelId"] == model_id
                    && option["available"] == true
            }),
            "minimax/{model_id} is an available video.generate option: {capabilities}"
        );
    }
    assert!(
        options.iter().any(|option| {
            option["providerId"] == "minimax"
                && option["modelId"] == "video-01"
                && option["available"] == false
        }),
        "minimax/video-01 stays unavailable: {capabilities}"
    );
    let image_generate = capabilities["result"]["categories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|category| category["category"] == "image")
        .unwrap()["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|operation| operation["operation"] == "generate")
        .unwrap()
        .clone();
    let image_options = image_generate["options"].as_array().unwrap();
    for model_id in ["MiniMax-H3-Image", "MiniMax-H3-Image-Highspeed"] {
        assert!(
            image_options.iter().any(|option| {
                option["providerId"] == "minimax"
                    && option["modelId"] == model_id
                    && option["available"] == true
            }),
            "minimax/{model_id} is an available image.generate option: {capabilities}"
        );
    }
    assert!(
        image_options.iter().any(|option| {
            option["providerId"] == "minimax"
                && option["modelId"] == "image-01"
                && option["available"] == false
        }),
        "minimax/image-01 stays unavailable: {capabilities}"
    );

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

fn operation_entry<'a>(snapshot: &'a Value, category: &str, operation: &str) -> &'a Value {
    let categories = snapshot["result"]["categories"].as_array().unwrap();
    let entry = categories
        .iter()
        .find(|entry| entry["category"] == category)
        .unwrap_or_else(|| panic!("no {category} category: {snapshot}"));
    entry["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["operation"] == operation)
        .unwrap_or_else(|| panic!("no {category}.{operation}: {snapshot}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_product_build_without_a_provider_reports_configuration() {
    let home = home("availability-fresh");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    let capabilities = client.rpc("modality.capabilities", json!({})).await;
    assert_ok(&capabilities);
    for (category, operation) in [
        ("image", "generate"),
        ("video", "generate"),
        ("speech", "synthesize"),
        ("speech", "transcribe"),
        ("realtime", "voice"),
    ] {
        let entry = operation_entry(&capabilities, category, operation);
        assert_eq!(entry["available"], false, "{category}.{operation}");
        assert_eq!(
            entry["reasons"],
            json!([{"dimension": "configuration",
                "detail": format!("No configured model serves {category}.{operation}")}]),
            "{category}.{operation}"
        );
        assert_eq!(entry["options"], json!([]), "{category}.{operation}");
    }
    let music = operation_entry(&capabilities, "music", "generate");
    assert_eq!(
        music["reasons"],
        json!([{"dimension": "build", "detail": "Not in this build"}]),
        "a category no adapter implements keeps the build fact"
    );
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_generation_only_image_model_leaves_edit_unconfigured() {
    let stub = stub(0).await;
    let home = home("availability-image-generation-only");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    point_at_stub(&mut client, "recraft", &stub.base_url).await;
    let capabilities = client.rpc("modality.capabilities", json!({})).await;
    assert_ok(&capabilities);
    let generate = operation_entry(&capabilities, "image", "generate");
    assert_eq!(generate["available"], true, "{generate}");
    assert!(
        generate["options"]
            .as_array()
            .unwrap()
            .iter()
            .any(|option| {
                option["providerId"] == "recraft"
                    && option["modelId"] == "recraft"
                    && option["available"] == true
            }),
        "the generation-only preset serves image.generate: {generate}"
    );
    let edit = operation_entry(&capabilities, "image", "edit");
    assert_eq!(edit["available"], false, "{edit}");
    assert_eq!(
        edit["reasons"],
        json!([{"dimension": "configuration",
            "detail": "No configured model serves image.edit"}]),
        "no model declares the operation: {edit}"
    );
    assert_eq!(edit["options"], json!([]), "{edit}");
    assert!(edit["effective"].is_null(), "{edit}");
    let refused = client
        .rpc(
            "modality.task.submit",
            json!({"category": "image", "operation": "edit",
                "params": {"prompt": "a cat"}, "files": []}),
        )
        .await;
    assert_eq!(app_error(&refused), "unavailable", "{refused}");
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("configuration: No configured model serves image.edit"),
        "the submit names the missing configuration, not a binding: {refused}"
    );
    assert_eq!(stub.starts("/v1/images/generations"), 0);
    assert_eq!(stub.starts("/v1/images/edits"), 0);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_edit_only_compatible_provider_leaves_generation_unconfigured() {
    let home = home("availability-image-edit-only");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    let created = "018ec73f-0000-7000-8000-0000000000ca";
    assert_ok(
        &client
            .rpc(
                "provider.create",
                json!({
                    "providerId": created,
                    "displayName": "Edit fixture",
                    "connection": {"driverKind": "openai-compatible", "baseUrl": "http://127.0.0.1:1/v1", "auth": {"type": "anonymous"}},
                    "models": [{
                        "modelId": "editor",
                        "displayName": "editor",
                        "status": "active",
                        "capabilities": {"modalities":["image"],"toolCalling":false,"streaming":true,
                            "structuredOutput":false,"vision":false,"audio":false,"reasoning":false},
                        "metadata": {"raw": {"modalityCapabilities": ["image.edit"]}}
                    }],
                    "enabled": true
                }),
            )
            .await,
    );
    let capabilities = client.rpc("modality.capabilities", json!({})).await;
    assert_ok(&capabilities);
    let generate = operation_entry(&capabilities, "image", "generate");
    assert_eq!(generate["available"], false, "{generate}");
    assert_eq!(
        generate["reasons"],
        json!([{"dimension": "configuration",
            "detail": "No configured model serves image.generate"}]),
        "{generate}"
    );
    assert_eq!(generate["options"], json!([]), "{generate}");
    let refused = client
        .rpc(
            "modality.task.submit",
            json!({"category": "image", "operation": "generate",
                "params": {"prompt": "a cat"}, "files": []}),
        )
        .await;
    assert_eq!(app_error(&refused), "unavailable", "{refused}");
    let message = refused["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("configuration: No configured model serves image.generate"),
        "the submit names the missing configuration: {refused}"
    );
    assert!(
        !message.contains("No available adapter serves"),
        "no binding error answers for a model that never declared the operation: {refused}"
    );
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_relay_reports_an_implemented_category_without_a_candidate() {
    let stub = media_stub(0).await;
    let home = home("availability-relay");
    let server = start_in_relay(home.clone(), &stub.root).await;
    let mut client = Client::new(&server).await;
    assert_ok(
        &client
            .rpc(
                "provider.refresh",
                json!({"providerId": "dimcode-api-oauth"}),
            )
            .await,
    );
    let capabilities = client.rpc("modality.capabilities", json!({})).await;
    assert_ok(&capabilities);
    let video = operation_entry(&capabilities, "video", "generate");
    assert_eq!(video["available"], true, "{video}");
    let options = video["options"].as_array().unwrap();
    for model_id in ["seedance-2.0", "minimax-h3"] {
        assert!(
            options.iter().any(|option| {
                option["providerId"] == "dimcode-api-oauth"
                    && option["modelId"] == model_id
                    && option["available"] == true
            }),
            "the relay's {model_id} serves video.generate: {video}"
        );
    }
    for operation in ["synthesize", "transcribe"] {
        let entry = operation_entry(&capabilities, "speech", operation);
        assert_eq!(
            entry["reasons"],
            json!([{"dimension": "configuration",
                "detail": format!("No configured model serves speech.{operation}")}]),
            "no relay entry declares this operation: {entry}"
        );
    }
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_candidate_the_family_does_not_serve_reports_the_adapter_reason() {
    let home = home("availability-unserved");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    let created = "018ec73f-0000-7000-8000-0000000000c7";
    let descriptor = |model_id: &str, operations: Value| {
        json!({
            "modelId": model_id,
            "displayName": model_id,
            "status": "active",
            "capabilities": {"modalities":["image"],"toolCalling":false,"streaming":true,
                "structuredOutput":false,"vision":false,"audio":false,"reasoning":false},
            "metadata": {"raw": {"modalityCapabilities": operations}}
        })
    };
    assert_ok(
        &client
            .rpc(
                "provider.create",
                json!({
                    "providerId": created,
                    "displayName": "Created",
                    "connection": {"driverKind": "gemini", "baseUrl": "http://127.0.0.1:1/v1beta", "auth": {"type": "anonymous"}},
                    "models": [
                        descriptor("custom-video", json!(["video.generate"])),
                        descriptor("custom-speech", json!(["speech.synthesize"])),
                        descriptor("custom-edit", json!(["image.edit"]))
                    ],
                    "enabled": true
                }),
            )
            .await,
    );
    let capabilities = client.rpc("modality.capabilities", json!({})).await;
    assert_ok(&capabilities);
    for (category, operation, model_id) in [
        ("video", "generate", "custom-video"),
        ("speech", "synthesize", "custom-speech"),
    ] {
        let entry = operation_entry(&capabilities, category, operation);
        assert_eq!(entry["available"], false, "{entry}");
        assert_eq!(
            entry["reasons"],
            json!([{"dimension": "adapter",
                "detail": format!("No available adapter serves {category}.{operation}")}]),
            "the candidate exists but its binding does not serve the operation: {entry}"
        );
        assert_eq!(
            entry["options"],
            json!([{"providerId": created, "modelId": model_id, "available": false,
                "reason": {"dimension": "adapter", "detail": "No available adapter serves the model"}}]),
            "{entry}"
        );
    }
    let edit = operation_entry(&capabilities, "image", "edit");
    assert_eq!(edit["available"], false, "{edit}");
    assert_eq!(
        edit["reasons"],
        json!([{"dimension": "adapter",
            "detail": "The adapter serves no image model Provider lists"}]),
        "the declared candidate's binding refuses the operation: {edit}"
    );
    assert_eq!(
        edit["options"],
        json!([{"providerId": created, "modelId": "custom-edit", "available": false,
            "reason": {"dimension": "adapter", "detail": "No available adapter serves the model"}}]),
        "{edit}"
    );
    assert!(edit["effective"].is_null(), "{edit}");
    let refused = client
        .rpc(
            "modality.task.submit",
            json!({"category": "image", "operation": "edit",
                "params": {"prompt": "a cat"}, "files": [],
                "model": model(created, "custom-edit")}),
        )
        .await;
    assert_eq!(app_error(&refused), "unavailable", "{refused}");
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("adapter: The adapter serves no image model Provider lists"),
        "the submit reports the binding fact: {refused}"
    );
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relay_home_without_a_realtime_declaration_reports_configuration() {
    let stub = media_stub(0).await;
    let home = home("availability-relay-realtime");
    let server = start_in_relay(home.clone(), &stub.root).await;
    let mut client = Client::new(&server).await;
    assert_ok(
        &client
            .rpc(
                "provider.refresh",
                json!({"providerId": "dimcode-api-oauth"}),
            )
            .await,
    );
    let capabilities = client.rpc("modality.capabilities", json!({})).await;
    assert_ok(&capabilities);
    for operation in ["voice", "transcribe", "avatar"] {
        let entry = operation_entry(&capabilities, "realtime", operation);
        assert_eq!(entry["available"], false, "{entry}");
        assert_eq!(
            entry["reasons"],
            json!([{"dimension": "configuration",
                "detail": format!("No configured model serves realtime.{operation}")}]),
            "no model declares the category: {entry}"
        );
        assert_eq!(entry["options"], json!([]), "{entry}");
    }
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_declared_realtime_operation_the_binding_does_not_serve_reports_the_adapter_reason() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let home = home("availability-realtime-declared");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    let created = "018ec73f-0000-7000-8000-0000000000c8";
    assert_ok(
        &client
            .rpc(
                "provider.create",
                json!({
                    "providerId": created,
                    "displayName": "Realtime fixture",
                    "connection": {"driverKind": "openai-compatible", "baseUrl": format!("http://{address}/v1"), "auth": {"type": "anonymous"}},
                    "models": [{
                        "modelId": "avatar",
                        "displayName": "avatar",
                        "status": "active",
                        "capabilities": {"modalities":["audio"],"toolCalling":false,"streaming":true,
                            "structuredOutput":false,"vision":false,"audio":true,"reasoning":false},
                        "metadata": {"raw": {"modalityCapabilities": ["realtime.avatar"],
                            "realtime": {"protocol":"openai-realtime","path":"/realtime"}}}
                    }],
                    "enabled": true
                }),
            )
            .await,
    );
    let capabilities = client.rpc("modality.capabilities", json!({})).await;
    assert_ok(&capabilities);
    let avatar = operation_entry(&capabilities, "realtime", "avatar");
    assert_eq!(avatar["available"], false, "{avatar}");
    assert_eq!(
        avatar["reasons"],
        json!([{"dimension": "adapter",
            "detail": "No available adapter serves realtime.avatar"}]),
        "{avatar}"
    );
    assert_eq!(
        avatar["options"],
        json!([{"providerId": created, "modelId": "avatar", "available": false,
            "reason": {"dimension": "adapter", "detail": "No available adapter serves the model"}}]),
        "the option follows the transport declaration and its own binding: {avatar}"
    );
    assert!(avatar["effective"].is_null(), "{avatar}");
    for operation in ["voice", "transcribe"] {
        let entry = operation_entry(&capabilities, "realtime", operation);
        assert_eq!(entry["available"], false, "{entry}");
        assert_eq!(entry["reasons"][0]["dimension"], "adapter", "{entry}");
        assert_eq!(
            entry["reasons"][0]["detail"],
            format!("No available adapter serves realtime.{operation}"),
            "{entry}"
        );
    }
    let refused = tokio::time::timeout(
        Duration::from_secs(10),
        client.rpc(
            "modality.realtime.open",
            json!({"operation": "avatar", "model": {"providerId": created, "modelId": "avatar"}, "params": {}}),
        ),
    )
    .await
    .expect("the refusal is local, not a connection wait");
    assert_eq!(app_error(&refused), "unavailable", "{refused}");
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("No available adapter serves"),
        "{refused}"
    );
    assert!(
        listener.accept().is_err(),
        "the refused open starts no provider connection"
    );
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_implemented_image_category_without_an_image_model_reports_configuration() {
    let home = home("availability-image-model");
    let server = start_in(home.clone()).await;
    let mut client = Client::new(&server).await;
    let created = "018ec73f-0000-7000-8000-0000000000c9";
    assert_ok(
        &client
            .rpc(
                "provider.create",
                json!({
                    "providerId": created,
                    "displayName": "Video fixture",
                    "connection": {"driverKind": "openai-compatible", "baseUrl": "http://127.0.0.1:1/v1", "auth": {"type": "anonymous"}},
                    "models": [{
                        "modelId": "clip",
                        "displayName": "clip",
                        "status": "active",
                        "capabilities": {"modalities":["image"],"toolCalling":false,"streaming":true,
                            "structuredOutput":false,"vision":false,"audio":false,"reasoning":false},
                        "metadata": {"raw": {"modalityCapabilities": ["video.generate"]}}
                    }],
                    "enabled": true
                }),
            )
            .await,
    );
    let capabilities = client.rpc("modality.capabilities", json!({})).await;
    assert_ok(&capabilities);
    let image = operation_entry(&capabilities, "image", "generate");
    assert_eq!(image["available"], false, "{image}");
    assert_eq!(
        image["reasons"],
        json!([{"dimension": "configuration",
            "detail": "No configured model serves image.generate"}]),
        "no model declares an image operation: {image}"
    );
    assert_eq!(image["options"], json!([]), "{image}");
    let video = operation_entry(&capabilities, "video", "generate");
    assert_eq!(
        video["available"], true,
        "the declared video model is served: {video}"
    );
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}
