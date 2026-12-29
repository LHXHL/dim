#![cfg(unix)]

use dim_agent_capabilities::{defaults, defaults::adapters::MockTools};
use dim_agent_runtime::{AgentBuilder, AgentConfig};
use dim_app_server::{RunningServer, ServerConfig, ShutdownReason, serve};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex, OnceLock},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    sync::Mutex as AsyncMutex,
};

const GUARD: Duration = Duration::from_secs(30);
const FRAME_LIMIT: usize = 16 * 1024 * 1024;

static SERIAL: LazyLock<AsyncMutex<()>> = LazyLock::new(|| AsyncMutex::new(()));

fn captured() -> Arc<Mutex<Vec<u8>>> {
    static LOGS: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    LOGS.get_or_init(|| {
        let logs = Arc::new(Mutex::new(Vec::new()));
        let sink = logs.clone();
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .with_writer(move || Capture(sink.clone()))
            .init();
        logs
    })
    .clone()
}

struct Capture(Arc<Mutex<Vec<u8>>>);
impl std::io::Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn mark() -> usize {
    captured().lock().unwrap().len()
}

async fn wait_for(start: usize, needle: &str) -> String {
    let logs = captured();
    let deadline = Instant::now() + GUARD;
    loop {
        let text = {
            let logs = logs.lock().unwrap();
            String::from_utf8_lossy(&logs[start..]).into_owned()
        };
        if text.contains(needle) {
            return text;
        }
        assert!(Instant::now() < deadline, "no {needle} in {text}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn the_warning(text: &str, reason: &str) -> String {
    let matched: Vec<&str> = text
        .lines()
        .filter(|line| {
            line.contains("App Server connection closed")
                && line.contains(&format!("reason={reason}"))
        })
        .collect();
    assert_eq!(
        matched.len(),
        1,
        "expected exactly one {reason} warning in {text}"
    );
    matched[0].to_owned()
}

async fn launch(extra: impl FnOnce(&mut ServerConfig)) -> RunningServer {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    defaults::tool_host(&mut builder, Arc::new(MockTools));
    let mut config = ServerConfig {
        unix_path: Some(
            PathBuf::from("/tmp").join(format!("dim-close-{}/server.sock", uuid::Uuid::new_v4())),
        ),
        ..Default::default()
    };
    extra(&mut config);
    serve(builder, config).await.unwrap()
}

async fn shutdown(server: RunningServer) {
    server.shutdown();
    let reason = tokio::time::timeout(Duration::from_secs(10), server.join())
        .await
        .expect("the server settled")
        .expect("the server joined");
    assert_eq!(reason, ShutdownReason::Graceful);
}

struct Client {
    stream: BufReader<UnixStream>,
    id: u64,
}
impl Client {
    async fn connect(server: &RunningServer, name: &str) -> Self {
        let stream = UnixStream::connect(server.unix_path.as_ref().expect("a unix server"))
            .await
            .expect("a connected client");
        let mut client = Self {
            stream: BufReader::new(stream),
            id: 0,
        };
        let hello = client
            .rpc(
                "hello",
                json!({"protocolVersion":4,"clientKind":"other","clientName":name}),
            )
            .await;
        assert_eq!(hello["result"]["protocolVersion"], 4);
        client
    }

    async fn raw(&mut self, value: Value) -> std::io::Result<()> {
        let mut text = value.to_string();
        text.push('\n');
        self.stream.get_mut().write_all(text.as_bytes()).await
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        self.raw(json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params}))
            .await
            .expect("a written request");
        let id = self.id;
        loop {
            let mut line = String::new();
            let read = self
                .stream
                .read_line(&mut line)
                .await
                .expect("a read frame");
            assert_ne!(read, 0, "the connection closed before response {id}");
            let value: Value = serde_json::from_str(&line).expect("a JSON frame");
            if value["id"] == id {
                return value;
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_outbound_queue_warns_once_with_its_occupancy() {
    let _serial = SERIAL.lock().await;
    let start = mark();
    let server = launch(|config| config.write_timeout = Duration::from_secs(10)).await;
    let mut client = Client::connect(&server, "admission-probe").await;
    let blocking = "x".repeat(8 * 1024 * 1024);
    for _ in 0..6 {
        if client
            .raw(json!({"jsonrpc":"2.0","id":blocking,"method":"daemon.ping","params":{}}))
            .await
            .is_err()
        {
            break;
        }
    }
    let text = wait_for(start, "reason=output_full").await;
    let line = the_warning(&text, "output_full");
    assert!(line.contains("connection_id="), "{line}");
    assert!(line.contains("entry=Local"), "{line}");
    assert!(line.contains("client=admission-probe"), "{line}");
    assert!(line.contains("attached_sessions=0"), "{line}");
    assert!(line.contains("instance_changed=false"), "{line}");
    assert!(line.contains("queued_frames="), "{line}");
    assert!(line.contains("queued_bytes="), "{line}");
    drop(client);
    shutdown(server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reply_over_the_frame_limit_warns_once_as_too_large() {
    let _serial = SERIAL.lock().await;
    let start = mark();
    let server = launch(|config| config.write_timeout = Duration::from_secs(30)).await;
    let mut client = Client::connect(&server, "large-reply-probe").await;
    let empty = json!({"jsonrpc":"2.0","id":"","method":"daemon.ping"}).to_string();
    let id = "x".repeat(FRAME_LIMIT - empty.len());
    let request = json!({"jsonrpc":"2.0","id":id,"method":"daemon.ping"});
    assert_eq!(request.to_string().len(), FRAME_LIMIT);
    client.raw(request).await.expect("the request at the limit");
    let text = wait_for(start, "reason=frame_too_large").await;
    let line = the_warning(&text, "frame_too_large");
    assert!(line.contains("output=reliable"), "{line}");
    assert!(
        line.contains(&format!("limit_bytes={FRAME_LIMIT}")),
        "{line}"
    );
    drop(client);
    shutdown(server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_hello_and_an_unsupported_version_warn_once() {
    let _serial = SERIAL.lock().await;
    let start = mark();
    let server = launch(|config| config.hello_timeout = Duration::from_millis(100)).await;
    let client = UnixStream::connect(server.unix_path.as_ref().expect("a unix server"))
        .await
        .expect("a connected client");
    let text = wait_for(start, "reason=hello_timeout").await;
    let line = the_warning(&text, "hello_timeout");
    assert!(line.contains("attached_sessions=0"), "{line}");
    assert!(line.contains("client=unknown"), "{line}");
    drop(client);
    shutdown(server).await;

    let start = mark();
    let server = launch(|_| {}).await;
    let mut client = BufReader::new(
        UnixStream::connect(server.unix_path.as_ref().expect("a unix server"))
            .await
            .expect("a connected client"),
    );
    client
        .get_mut()
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"hello\",\"params\":{\"protocolVersion\":99,\"clientKind\":\"other\"}}\n",
        )
        .await
        .unwrap();
    let mut line = String::new();
    client.read_line(&mut line).await.unwrap();
    let refusal: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(refusal["error"]["data"]["appError"], "protocol_version");
    let text = wait_for(start, "reason=unsupported_protocol").await;
    let line = the_warning(&text, "unsupported_protocol");
    assert!(line.contains("requested=99"), "{line}");
    drop(client);
    shutdown(server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_closed_reader_and_an_oversized_frame_warn_once() {
    let _serial = SERIAL.lock().await;
    let start = mark();
    let server = launch(|config| config.write_timeout = Duration::from_secs(30)).await;
    let client = Client::connect(&server, "eof-probe").await;
    drop(client);
    let text = wait_for(start, "reason=read_eof").await;
    let line = the_warning(&text, "read_eof");
    assert!(line.contains("client=eof-probe"), "{line}");
    shutdown(server).await;

    let start = mark();
    let server = launch(|config| config.write_timeout = Duration::from_secs(30)).await;
    let mut client = UnixStream::connect(server.unix_path.as_ref().expect("a unix server"))
        .await
        .expect("a connected client");
    let mut oversized = Vec::with_capacity(FRAME_LIMIT + 64);
    oversized.resize(FRAME_LIMIT + 64, b'x');
    let _ = tokio::time::timeout(Duration::from_secs(10), client.write_all(&oversized)).await;
    let text = wait_for(start, "reason=read_error").await;
    let line = the_warning(&text, "read_error");
    assert!(line.contains("kind=Other"), "{line}");
    assert!(line.contains("client=unknown"), "{line}");
    drop(client);
    shutdown(server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_writer_that_never_finishes_warns_once_as_a_timeout() {
    let _serial = SERIAL.lock().await;
    let start = mark();
    let server = launch(|config| config.write_timeout = Duration::from_secs(1)).await;
    let mut client = Client::connect(&server, "write-timeout-probe").await;
    let id = "y".repeat(8 * 1024 * 1024);
    for _ in 0..2 {
        let request = json!({"jsonrpc":"2.0","id":id,"method":"daemon.ping"});
        if tokio::time::timeout(Duration::from_secs(10), client.raw(request))
            .await
            .is_err()
        {
            break;
        }
    }
    let text = wait_for(start, "reason=write_timeout").await;
    let line = the_warning(&text, "write_timeout");
    assert!(line.contains("client=write-timeout-probe"), "{line}");
    assert!(line.contains("attached_sessions=0"), "{line}");
    drop(client);
    shutdown(server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hub_shutdown_warns_once_for_the_connection_it_cancels() {
    let _serial = SERIAL.lock().await;
    let start = mark();
    let server = launch(|_| {}).await;
    let client = Client::connect(&server, "shutdown-probe").await;
    server.shutdown();
    let text = wait_for(start, "reason=hub_shutdown").await;
    let line = the_warning(&text, "hub_shutdown");
    assert!(line.contains("client=shutdown-probe"), "{line}");
    assert!(line.contains("instance_changed=false"), "{line}");
    drop(client);
    let reason = tokio::time::timeout(Duration::from_secs(10), server.join())
        .await
        .expect("the server settled")
        .expect("the server joined");
    assert_eq!(reason, ShutdownReason::Graceful);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_write_warns_once_with_its_error_kind() {
    let _serial = SERIAL.lock().await;
    let start = mark();
    let server = launch(|config| {
        config.write_failure = Some(std::io::ErrorKind::BrokenPipe);
    })
    .await;
    let mut client = BufReader::new(
        UnixStream::connect(server.unix_path.as_ref().expect("a unix server"))
            .await
            .expect("a connected client"),
    );
    client
        .get_mut()
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"hello\",\"params\":{\"protocolVersion\":4,\"clientKind\":\"other\",\"clientName\":\"write-error-probe\"}}\n",
        )
        .await
        .expect("the hello request");
    let text = wait_for(start, "reason=write_error").await;
    let line = the_warning(&text, "write_error");
    assert!(line.contains("kind=BrokenPipe"), "{line}");
    assert!(line.contains("client=write-error-probe"), "{line}");
    drop(client);
    shutdown(server).await;
}
