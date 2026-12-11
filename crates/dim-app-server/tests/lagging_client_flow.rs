#![cfg(unix)]

use dim_agent_capabilities::{
    adapters::MockTools,
    defaults,
    host::{HostFuture, ModelChunk, ModelConnection, ModelDriver, ModelStopReason, ModelStream},
};
use dim_agent_runtime::{AgentBuilder, AgentConfig};
use dim_app_server::{RunningServer, ServerConfig, ShutdownReason, serve};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    sync::Notify,
    time::Instant,
};
use tokio_util::sync::CancellationToken;

const GUARD: Duration = Duration::from_secs(60);
const TEXT_CHUNK_BYTES: usize = 4 * 1024;
const FLOOD_SESSIONS: usize = 12;

#[derive(Clone)]
struct Gate {
    at: usize,
    reached: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

#[derive(Clone)]
struct ScriptedModel {
    chunks: Vec<ModelChunk>,
    gate: Option<Gate>,
}

impl ModelDriver for ScriptedModel {
    fn invoke(
        &self,
        _request: Arc<dim_agent_types::ModelRequest>,
        _connection: ModelConnection,
        _cancel: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let mut chunks = self.chunks.clone();
        chunks.insert(
            0,
            ModelChunk::MessageStart {
                message_id: "flood".into(),
            },
        );
        chunks.push(ModelChunk::MessageStop {
            message_id: "flood".into(),
            reason: ModelStopReason::EndTurn,
        });
        let gate = self.gate.clone();
        Box::pin(async move {
            let stream = futures_util::stream::unfold(
                (0usize, chunks, gate),
                |(index, chunks, gate)| async move {
                    if let Some(gate) = &gate
                        && index == gate.at
                    {
                        gate.reached.notify_one();
                        gate.release.notified().await;
                    }
                    tokio::task::yield_now().await;
                    let chunk = chunks.get(index)?.clone();
                    Some((Ok(chunk), (index + 1, chunks, gate)))
                },
            );
            Ok(Box::pin(stream) as ModelStream)
        })
    }
}

fn text_flood(chunks: usize) -> ScriptedModel {
    let mut stream = Vec::with_capacity(chunks + 1);
    for _ in 0..chunks {
        stream.push(ModelChunk::Text("x".repeat(TEXT_CHUNK_BYTES)));
    }
    stream.push(ModelChunk::TextEnd);
    ScriptedModel {
        chunks: stream,
        gate: None,
    }
}

fn thinking_flood_with_gate(chunks: usize, gate: Option<Gate>) -> ScriptedModel {
    let mut stream = Vec::with_capacity(chunks + 3);
    let mut thinking = String::new();
    for _ in 0..chunks {
        let part = "t".repeat(64);
        thinking.push_str(&part);
        stream.push(ModelChunk::Thinking(part));
    }
    stream.push(ModelChunk::ThinkingEnd { thinking });
    stream.push(ModelChunk::Text("answer".into()));
    stream.push(ModelChunk::TextEnd);
    ScriptedModel {
        chunks: stream,
        gate,
    }
}

async fn launch(model: ScriptedModel) -> (RunningServer, tempfile::TempDir) {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install(&mut builder);
    defaults::mock_model_hosts_with_model(
        &mut builder,
        dim_agent_capabilities::history::HistoryRenderer::default(),
        Arc::new(model),
    );
    defaults::tool_host(&mut builder, Arc::new(MockTools));
    let directory = tempfile::tempdir().unwrap();
    let socket_dir = directory.path().join("socket");
    std::fs::create_dir(&socket_dir).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&socket_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let server = serve(
        builder,
        ServerConfig {
            unix_path: Some(socket_dir.join("server.sock")),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    (server, directory)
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
    notices: Vec<Value>,
}

impl Client {
    async fn connect(server: &RunningServer, features: &[&str]) -> Self {
        let stream = UnixStream::connect(server.unix_path.as_ref().expect("a unix server"))
            .await
            .expect("a connected client");
        let mut client = Self {
            stream: BufReader::new(stream),
            id: 0,
            notices: Vec::new(),
        };
        let hello = if features.is_empty() {
            json!({"protocolVersion":4,"clientKind":"other"})
        } else {
            json!({"protocolVersion":4,"clientKind":"other","features":features})
        };
        let reply = client.rpc("hello", hello).await;
        let advertised = reply["result"]["features"]
            .as_array()
            .expect("protocol v4 advertises features");
        assert!(
            advertised.contains(&json!(dim_agent_types::SESSION_LAGGED_FEATURE)),
            "{advertised:?}"
        );
        client
    }

    async fn raw<T: serde::Serialize>(&mut self, value: T) {
        let mut text = serde_json::to_string(&value).expect("a JSON request");
        text.push('\n');
        self.stream
            .get_mut()
            .write_all(text.as_bytes())
            .await
            .expect("a written request");
    }

    async fn send(&mut self, method: &str, params: Value) -> u64 {
        self.id += 1;
        self.raw(json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params}))
            .await;
        self.id
    }

    async fn read_frame(&mut self, timeout: Duration) -> Option<Value> {
        let mut line = String::new();
        let read = tokio::time::timeout(timeout, self.stream.read_line(&mut line))
            .await
            .ok()?
            .ok()?;
        (read > 0).then(|| serde_json::from_str(&line).expect("a JSON frame"))
    }

    async fn response(&mut self, id: u64) -> Value {
        if let Some(index) = self.notices.iter().position(|value| value["id"] == id) {
            return self.notices.remove(index);
        }
        let deadline = Instant::now() + GUARD;
        loop {
            let value = self
                .read_frame(deadline.saturating_duration_since(Instant::now()))
                .await
                .unwrap_or_else(|| panic!("the connection closed before response {id}"));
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
}

fn assert_ok(value: &Value) {
    assert!(value.get("error").is_none(), "{value}");
}

async fn create_session(client: &mut Client) -> String {
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":std::env::temp_dir(),"tools":[]}),
        )
        .await;
    assert_ok(&created);
    created["result"]["sessionId"]
        .as_str()
        .expect("a created session")
        .to_owned()
}

async fn finish_turn(client: &mut Client, session: &str) {
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId":session,"branchId":"main"}),
        )
        .await;
    assert_ok(&idle);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_declared_client_sheds_events_and_keeps_its_connection() {
    let (server, _directory) = launch(text_flood(120)).await;
    let mut control = Client::connect(&server, &[]).await;
    let mut slow = Client::connect(&server, &[dim_agent_types::SESSION_LAGGED_FEATURE]).await;
    let mut sessions = Vec::new();
    for _ in 0..FLOOD_SESSIONS {
        let session = create_session(&mut control).await;
        assert_ok(
            &slow
                .rpc("session.attach", json!({"sessionId":session}))
                .await,
        );
        sessions.push(session);
    }
    for session in &sessions {
        assert_ok(
            &control
                .rpc(
                    "session.submit",
                    json!({"sessionId":session,"branchId":"main","text":"flood"}),
                )
                .await,
        );
    }
    for session in &sessions {
        finish_turn(&mut control, session).await;
    }

    let idle = slow
        .send(
            "session.idle",
            json!({"sessionId":sessions[0],"branchId":"main"}),
        )
        .await;
    let ping = slow.send("daemon.ping", json!({})).await;
    let mut first_lagged = None;
    let mut idle_at = None;
    let mut ping_at = None;
    let mut events = 0usize;
    let mut sequences = std::collections::HashMap::new();
    let mut index = 0usize;
    while idle_at.is_none() || ping_at.is_none() {
        let frame = slow
            .read_frame(GUARD)
            .await
            .expect("the declared connection stays open while it lags");
        match frame["method"].as_str() {
            Some("session.lagged") => {
                assert!(
                    sessions.contains(
                        &frame["params"]["sessionId"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned()
                    ),
                    "{frame}"
                );
                first_lagged.get_or_insert(index);
            }
            Some("session.event") => {
                events += 1;
                let session = frame["params"]["sessionId"].as_str().expect("a session");
                let sequence = frame["params"]["event"]["sequence"]
                    .as_u64()
                    .expect("an event sequence");
                let previous = sequences.insert(session.to_owned(), sequence);
                assert!(
                    previous.is_none_or(|previous| sequence > previous),
                    "events stay ordered per session: {frame}"
                );
            }
            _ => {}
        }
        if frame["id"].as_u64() == Some(idle) {
            idle_at = Some(index);
            assert!(frame["result"]["sequence"].is_u64(), "{frame}");
        }
        if frame["id"].as_u64() == Some(ping) {
            ping_at = Some(index);
            assert!(frame["result"]["sessions"].is_u64(), "{frame}");
        }
        index += 1;
    }
    assert!(
        events >= 512,
        "the slow client observed only {events} events"
    );
    let lagged = first_lagged.expect("a coalesced lag marker");
    assert!(
        lagged >= 512,
        "the lag marker never overtakes earlier queued frames"
    );
    assert!(
        lagged < idle_at.unwrap(),
        "lag marker overtaken by the idle reply"
    );
    assert!(
        lagged < ping_at.unwrap(),
        "lag marker overtaken by the ping reply"
    );

    for session in &sessions {
        let attached = slow
            .rpc("session.attach", json!({"sessionId":session}))
            .await;
        assert_ok(&attached);
        assert!(attached["result"]["sequence"].is_u64(), "{attached}");
    }
    let agent = server.agent().expect("the server agent");
    let session = agent
        .get_session(&sessions[0])
        .expect("the flooded session");
    let events = dim_agent_runtime::testing::chain_events(&session, "main", ..)
        .await
        .expect("the Timeline");
    assert!(
        events
            .iter()
            .any(|event| matches!(event.kind, dim_agent_types::EventKind::TurnEnd(_))),
        "the dropped turn tail is recoverable from the Timeline"
    );
    shutdown(server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_undeclared_client_keeps_the_reliable_closing_semantics() {
    let (server, _directory) = launch(text_flood(1150)).await;
    let mut control = Client::connect(&server, &[]).await;
    let mut slow = Client::connect(&server, &[]).await;
    let session = create_session(&mut control).await;
    assert_ok(
        &slow
            .rpc("session.attach", json!({"sessionId":session}))
            .await,
    );
    assert_ok(
        &control
            .rpc(
                "session.submit",
                json!({"sessionId":session,"branchId":"main","text":"flood"}),
            )
            .await,
    );
    finish_turn(&mut control, &session).await;
    let _ = slow.send("daemon.ping", json!({})).await;
    let deadline = Instant::now() + GUARD;
    loop {
        let frame = slow
            .read_frame(deadline.saturating_duration_since(Instant::now()))
            .await;
        let Some(frame) = frame else {
            break;
        };
        assert_ne!(
            frame["method"], "session.lagged",
            "an undeclared client never enters the lossy mode: {frame}"
        );
        assert!(Instant::now() < deadline, "the reliable queue never closed");
    }
    shutdown(server).await;
}

fn apply_progress(frame: &Value, thinking: &mut usize) -> Option<usize> {
    let params = &frame["params"];
    if let (Some(delta), Some(base)) = (
        params["thinkingDelta"].as_str(),
        params["thinkingBaseLength"].as_u64(),
    ) {
        assert_eq!(
            base as usize, *thinking,
            "a dropped progress frame moved the thinking base: {frame}"
        );
        let length = delta.chars().count();
        *thinking += length;
        Some(length)
    } else if let Some(snapshot) = params["thinking"].as_str() {
        *thinking = snapshot.chars().count();
        None
    } else {
        None
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropped_progress_frames_keep_the_next_thinking_base() {
    let reached = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (server, _directory) = launch(thinking_flood_with_gate(
        400,
        Some(Gate {
            at: 300,
            reached: reached.clone(),
            release: release.clone(),
        }),
    ))
    .await;
    let mut control = Client::connect(&server, &[]).await;
    let mut slow = Client::connect(&server, &[dim_agent_types::SESSION_LAGGED_FEATURE]).await;
    let session = create_session(&mut control).await;
    assert_ok(
        &slow
            .rpc("session.attach", json!({"sessionId":session}))
            .await,
    );
    assert_ok(
        &control
            .rpc(
                "session.submit",
                json!({"sessionId":session,"branchId":"main","text":"think"}),
            )
            .await,
    );
    tokio::time::timeout(GUARD, reached.notified())
        .await
        .expect("the model reaches its progress gate");
    let mut thinking = 0usize;
    let mut progress_frames = 0usize;
    while progress_frames < 200 {
        let frame = slow
            .read_frame(GUARD)
            .await
            .expect("the declared connection stays open");
        if frame["method"] == "session.model.progress" {
            progress_frames += 1;
            apply_progress(&frame, &mut thinking);
        }
    }
    release.notify_one();
    finish_turn(&mut control, &session).await;
    let ping = slow.send("daemon.ping", json!({})).await;
    let mut large_delta = false;
    loop {
        let frame = slow
            .read_frame(GUARD)
            .await
            .expect("the declared connection stays open");
        if frame["method"] == "session.model.progress"
            && apply_progress(&frame, &mut thinking).is_some_and(|length| length > 64)
        {
            large_delta = true;
        }
        if frame["id"].as_u64() == Some(ping) {
            break;
        }
    }
    assert!(
        large_delta,
        "a frame admitted after the drop carries the dropped suffix in one delta"
    );
    shutdown(server).await;
}
