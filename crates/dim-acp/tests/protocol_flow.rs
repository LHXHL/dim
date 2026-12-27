#![cfg(unix)]

use dim_acp::{AcpGateway, Io, auth::Login};
use dim_client::{Client, ConnectionConfig, DaemonProfile, Server};
use rutis::host::{CtxHost, FiberView};
use serde_json::{Value, json};
use std::{os::unix::fs::PermissionsExt, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf},
    net::{TcpListener, UnixListener},
    sync::{mpsc, oneshot},
    time::{Instant, timeout_at},
};

const FEATURES: &[&str] = &[
    "session.create",
    "session.attach",
    "session.detach",
    "session.submit",
    "session.history",
    "session.input_lookup",
    "session.stop",
    "provider.routes.list",
    "provider.routes.set",
    "provider.routes.disable",
    "account.providers",
];

const LIMIT: Duration = Duration::from_secs(60);

const PROVIDER_ID: &str = "[\"dim\",\"fixture\",\"browser\",\"agent\"]";
const TERMINAL_ID: &str = "[\"dim\",\"fixture\",\"device\",\"terminal\"]";

#[derive(Clone, Copy, PartialEq)]
enum Daemon {
    Answer,
    HoldProviders,
    RecordAndReject,
}

struct Controls {
    release: Option<oneshot::Sender<()>>,
    methods: mpsc::UnboundedReceiver<String>,
    deadline: Instant,
}

impl Controls {
    async fn next_method(&mut self) -> String {
        timeout_at(self.deadline, self.methods.recv())
            .await
            .expect("the App Server receives the request before the test deadline")
            .expect("the fixture stays connected")
    }
}

struct Harness {
    root: rutis::Ctx,
    mounted: Option<FiberView>,
    peer: BufReader<ReadHalf<DuplexStream>>,
    writer: WriteHalf<DuplexStream>,
    finished: oneshot::Receiver<dim_client::Result<()>>,
    server: tokio::task::JoinHandle<()>,
    deadline: Instant,
    _home: tempfile::TempDir,
}

async fn start(daemon: Daemon) -> (Harness, Controls) {
    start_with(daemon, 64 * 1024, "http://127.0.0.1:9/callback".into()).await
}

async fn start_with(
    daemon: Daemon,
    buffer_size: usize,
    redirect_uri: String,
) -> (Harness, Controls) {
    let deadline = Instant::now() + LIMIT;
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let (release, released) = oneshot::channel();
    let (method_sink, methods) = mpsc::unbounded_channel();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = read_frame(&mut read, deadline).await.unwrap();
        send(
            &mut write,
            json!({"jsonrpc":"2.0","id":hello["id"],"result":{
                "instanceId":"fixture","serverVersion":"fixture","protocolVersion":3,
                "daemonProfile":{"kind":"product"},"features":FEATURES}}),
        )
        .await;
        let (frames, mut requests) = mpsc::unbounded_channel();
        let reader = tokio::spawn(async move {
            while let Some(frame) = read_frame(&mut read, deadline).await {
                if frames.send(frame).is_err() {
                    break;
                }
            }
        });
        let mut released = released;
        let mut open = daemon != Daemon::HoldProviders;
        let mut held = Vec::new();
        loop {
            tokio::select! {
                Ok(()) = &mut released, if !open => {
                    open = true;
                    for id in held.drain(..) {
                        send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":[]})).await;
                    }
                }
                frame = requests.recv() => {
                    let Some(frame) = frame else { break };
                    let method = frame["method"].as_str().unwrap_or_default();
                    if !open && method != "account.providers" && method != "account.status" {
                        method_sink.send(method.to_owned()).ok();
                        held.push(frame["id"].clone());
                        continue;
                    }
                    match method {
                        "account.providers" => send(&mut write, json!({"jsonrpc":"2.0","id":frame["id"],"result":[
                            {"providerId":"fixture","displayName":"Fixture","loginMethods":["browser","device"]}
                        ]})).await,
                        "account.status" => send(&mut write, json!({"jsonrpc":"2.0","id":frame["id"],"result":{"account":null}})).await,
                        "provider.routes.list" => send(&mut write, json!({"jsonrpc":"2.0","id":frame["id"],"result":[]})).await,
                        method if daemon == Daemon::RecordAndReject => {
                            method_sink.send(method.to_owned()).ok();
                            send(&mut write, json!({"jsonrpc":"2.0","id":frame["id"],"error":{"code":-32602,"message":"Invalid params"}})).await;
                        }
                        _ => {}
                    }
                }
            }
        }
        reader.await.expect("the fixture reader ends cleanly");
    });
    let client = Client::connect(&ConnectionConfig {
        endpoint,
        server: Server {
            program: "unused".into(),
            embedded: false,
        },
        profile: Some(DaemonProfile::Product),
        client_kind: "other",
        client_name: "AcpGateway",
        protocol_version: 3,
    })
    .await
    .unwrap();
    let (peer, transport) = tokio::io::duplex(buffer_size);
    let (reader, writer) = tokio::io::split(transport);
    let (gateway, finished) = AcpGateway::new(
        client,
        Io {
            reader: Box::new(reader),
            writer: Box::new(writer),
        },
        None,
        env!("CARGO_PKG_VERSION").to_owned(),
    );
    let gateway = gateway.login(Login {
        directory: "https://fixture.invalid".into(),
        redirect_uri,
        open_browser: Some(|_| false),
        terminal_args: Some(vec!["dimcode".into()]),
    });
    let root = rutis::Ctx::root().unwrap();
    let mounted = root.plugin(gateway);
    (&mounted).await.unwrap();
    let (reader, writer) = tokio::io::split(peer);
    (
        Harness {
            root,
            mounted: Some(mounted),
            peer: BufReader::new(reader),
            writer,
            finished,
            server,
            deadline,
            _home: home,
        },
        Controls {
            release: Some(release),
            methods,
            deadline,
        },
    )
}

async fn read_frame(
    reader: &mut (impl AsyncBufReadExt + Unpin),
    deadline: Instant,
) -> Option<Value> {
    let mut line = String::new();
    let read = timeout_at(deadline, reader.read_line(&mut line))
        .await
        .expect("a frame or EOF before the test deadline")
        .unwrap();
    (read > 0).then(|| serde_json::from_str(&line).unwrap())
}

async fn send(writer: &mut (impl AsyncWriteExt + Unpin), value: Value) {
    writer
        .write_all(format!("{value}\n").as_bytes())
        .await
        .unwrap();
    writer.flush().await.unwrap();
}

impl Harness {
    async fn frame(&mut self) -> Value {
        self.read_frame()
            .await
            .expect("the peer stays open until the test closes it")
    }

    async fn read_frame(&mut self) -> Option<Value> {
        read_frame(&mut self.peer, self.deadline).await
    }

    async fn read_until_close(&mut self) -> Vec<Value> {
        let mut frames = Vec::new();
        while let Some(frame) = self.read_frame().await {
            frames.push(frame);
        }
        frames
    }

    async fn reply(&mut self, id: u64) -> Value {
        loop {
            let frame = self.frame().await;
            if frame["id"] == json!(id) {
                return frame;
            }
        }
    }

    async fn initialize(&mut self, id: u64, params: Value) -> Value {
        send(
            &mut self.writer,
            json!({"jsonrpc":"2.0","id":id,"method":"initialize","params":params}),
        )
        .await;
        self.reply(id).await
    }

    async fn shutdown(&mut self) {
        self.writer.shutdown().await.unwrap();
    }

    async fn dispose(&mut self) {
        if let Some(mounted) = self.mounted.take() {
            mounted.dispose().await.unwrap();
        }
    }

    async fn finish(mut self) {
        let _ = self.writer.shutdown().await;
        timeout_at(self.deadline, &mut self.finished)
            .await
            .expect("the gateway finishes before the test deadline")
            .expect("the gateway reports its result")
            .expect("the gateway ends cleanly");
        self.dispose().await;
        self.root.shutdown().await.unwrap();
        timeout_at(self.deadline, self.server)
            .await
            .expect("the fixture server ends before the test deadline")
            .unwrap();
    }
}

fn initialize_result(auth_methods: Value) -> Value {
    json!({
        "protocolVersion": 1,
        "agentCapabilities": {
            "loadSession": true,
            "promptCapabilities": {"image": true, "audio": false, "embeddedContext": true},
            "mcpCapabilities": {"http": false, "sse": false},
            "sessionCapabilities": {"list": {}, "resume": {}, "close": {}},
            "auth": {},
            "providers": {},
            "_meta": {"lody": {
                "sessionHistory": {"version": 2},
                "compaction": {"version": 1},
                "tasks": {"version": 1, "background": true},
                "subagentEvents": {"version": 1}
            }}
        },
        "authMethods": auth_methods,
        "agentInfo": {"name": "dimcode", "version": env!("CARGO_PKG_VERSION")},
    })
}

fn agent_auth() -> Value {
    json!([{"id": PROVIDER_ID, "name": "Fixture (browser)"}])
}

fn terminal_auth() -> Value {
    json!([{
        "type": "terminal",
        "id": TERMINAL_ID,
        "name": "Fixture (device)",
        "args": ["dimcode", "--auth-setup", TERMINAL_ID],
    }])
}

#[tokio::test]
async fn initialize_replies_are_exact_for_each_first_packet() {
    let rows = [
        (
            "protocol 1",
            json!({"protocolVersion": 1, "clientCapabilities": {
                "_meta": {"lody": {"sessionHistory": {"version": 2}}}}}),
            agent_auth(),
        ),
        (
            "newer client with valid info",
            json!({"protocolVersion": 2, "info": {"name": "fixture-client", "version": "1.0"},
                "capabilities": {"_meta": {"lody": {"sessionHistory": {"version": 2}}}}}),
            agent_auth(),
        ),
        (
            "newer client without info",
            json!({"protocolVersion": 2, "capabilities": {
                "_meta": {"lody": {"sessionHistory": {"version": 2}}}}}),
            agent_auth(),
        ),
        (
            "newer client with malformed info",
            json!({"protocolVersion": 2, "info": {"name": 7}, "capabilities": {
                "_meta": {"lody": {"sessionHistory": {"version": 2}}}}}),
            agent_auth(),
        ),
        (
            "newer client with a readable terminal capability beside an unreadable elicitation capability",
            json!({"protocolVersion": 2, "info": {"name": "fixture-client", "version": "1.0"},
                "capabilities": {"auth": {"terminal": {}}, "elicitation": "unreadable",
                    "_meta": {"lody": {"sessionHistory": {"version": 2}}}}}),
            terminal_auth(),
        ),
    ];
    for (index, (name, params, auth_methods)) in rows.into_iter().enumerate() {
        let (mut harness, _controls) = start(Daemon::Answer).await;
        let reply = harness.initialize(index as u64 + 1, params).await;
        assert_eq!(
            reply["result"],
            initialize_result(auth_methods),
            "{name}: {reply}"
        );
        harness.finish().await;
    }
}

#[tokio::test]
async fn a_batch_gets_one_error_frame_and_nothing_else() {
    let (mut harness, _controls) = start(Daemon::Answer).await;
    send(
        &mut harness.writer,
        json!([{"jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":1,"clientCapabilities":{}}}]),
    )
    .await;
    send(
        &mut harness.writer,
        json!({"jsonrpc":"2.0","id":2,"method":"initialize",
            "params":{"protocolVersion":1,"clientCapabilities":{}}}),
    )
    .await;
    let batch = harness.frame().await;
    assert_eq!(batch.get("id"), Some(&Value::Null), "{batch}");
    assert_eq!(batch["error"]["code"], json!(-32600), "{batch}");
    let initialize = harness.frame().await;
    assert_eq!(initialize["id"], json!(2), "{initialize}");
    assert!(initialize.get("result").is_some(), "{initialize}");
    harness.shutdown().await;
    let rest = harness.read_until_close().await;
    assert!(rest.is_empty(), "{rest:?}");
    harness.finish().await;
}

#[tokio::test]
async fn every_request_gets_one_answer_when_the_request_limit_is_reached() {
    let (mut harness, mut controls) = start(Daemon::HoldProviders).await;
    harness
        .initialize(1, json!({"protocolVersion":1,"clientCapabilities":{}}))
        .await;
    for id in 10..139 {
        send(
            &mut harness.writer,
            json!({"jsonrpc":"2.0","id":id,"method":"providers/list","params":{}}),
        )
        .await;
    }
    let mut replies = Vec::new();
    loop {
        let reply = harness.frame().await;
        let limit = reply["error"]["code"] == json!(-32001);
        replies.push(reply);
        if limit {
            break;
        }
    }
    assert_eq!(
        replies.last().unwrap()["error"]["message"],
        json!("ACP has 128 requests in flight"),
        "{replies:?}"
    );
    controls.release.take().unwrap().send(()).unwrap();
    while replies.len() < 129 {
        replies.push(harness.frame().await);
    }
    let mut ids: Vec<_> = replies
        .iter()
        .filter_map(|reply| reply["id"].as_u64())
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, (10..139).collect::<Vec<_>>(), "{replies:?}");
    for reply in &replies {
        if reply.get("error").is_some() {
            assert_eq!(reply["error"]["code"], json!(-32001), "{reply}");
        } else {
            assert_eq!(reply["result"], json!({"providers": []}), "{reply}");
        }
    }
    harness.shutdown().await;
    let rest = harness.read_until_close().await;
    assert!(rest.is_empty(), "{rest:?}");
    harness.finish().await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_request_gets_the_queue_full_error_while_notifications_fill_the_inbox() {
    let (mut harness, _controls) = start(Daemon::Answer).await;
    harness
        .initialize(1, json!({"protocolVersion":1,"clientCapabilities":{}}))
        .await;
    let mut batch = String::new();
    for _ in 0..256 {
        batch.push_str("{\"jsonrpc\":\"2.0\",\"method\":\"session/cancel\",\"params\":{}}\n");
    }
    batch.push_str("{\"jsonrpc\":\"2.0\",\"id\":99,\"method\":\"providers/list\",\"params\":{}}\n");
    harness.writer.write_all(batch.as_bytes()).await.unwrap();
    harness.writer.flush().await.unwrap();
    let reply = harness.frame().await;
    assert_eq!(reply["id"], json!(99), "{reply}");
    assert_eq!(reply["error"]["code"], json!(-32001), "{reply}");
    assert_eq!(
        reply["error"]["message"],
        json!("ACP request queue is full"),
        "{reply}"
    );
    harness.shutdown().await;
    let rest = harness.read_until_close().await;
    assert!(rest.is_empty(), "{rest:?}");
    harness.finish().await;
}

async fn hold_three_requests() -> (Harness, Controls) {
    let (mut harness, mut controls) = start(Daemon::HoldProviders).await;
    harness
        .initialize(1, json!({"protocolVersion":1,"clientCapabilities":{}}))
        .await;
    for id in 10..13 {
        send(
            &mut harness.writer,
            json!({"jsonrpc":"2.0","id":id,"method":"providers/list","params":{}}),
        )
        .await;
    }
    for _ in 0..3 {
        assert_eq!(controls.next_method().await, "provider.routes.list");
    }
    (harness, controls)
}

fn assert_closing_answer_once_per_request(replies: &[Value], expected: &[u64]) {
    let mut ids: Vec<_> = replies
        .iter()
        .filter_map(|reply| reply["id"].as_u64())
        .collect();
    assert_eq!(replies.len(), expected.len(), "{replies:?}");
    ids.sort_unstable();
    assert_eq!(ids, expected, "{replies:?}");
    for reply in replies {
        assert!(reply.get("result").is_none(), "{reply}");
        assert_eq!(reply["error"]["code"], json!(-32800), "{reply}");
        assert_eq!(
            reply["error"]["message"],
            json!("ACP connection is closing"),
            "{reply}"
        );
        assert_eq!(
            reply["error"]["data"],
            json!({"code": "connection_closing"}),
            "{reply}"
        );
    }
}

#[tokio::test]
async fn closing_the_client_write_end_answers_each_held_request_once() {
    let (mut harness, _controls) = hold_three_requests().await;
    harness.shutdown().await;
    let replies = harness.read_until_close().await;
    assert_closing_answer_once_per_request(&replies, &[10, 11, 12]);
    harness.finish().await;
}

#[tokio::test]
async fn unloading_the_gateway_answers_each_held_request_once() {
    let (mut harness, _controls) = hold_three_requests().await;
    harness.dispose().await;
    let replies = harness.read_until_close().await;
    assert_closing_answer_once_per_request(&replies, &[10, 11, 12]);
    harness.finish().await;
}

#[tokio::test]
async fn shutdown_bounds_a_request_that_does_not_stop() {
    for stop_gateway in [false, true] {
        let reserved = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = reserved.local_addr().unwrap().port();
        drop(reserved);
        let redirect_uri = format!("http://127.0.0.1:{port}/callback");
        let (mut harness, mut controls) =
            start_with(Daemon::HoldProviders, 64 * 1024, redirect_uri).await;
        harness
            .initialize(1, json!({"protocolVersion":1,"clientCapabilities":{}}))
            .await;
        send(
            &mut harness.writer,
            json!({"jsonrpc":"2.0","id":10,"method":"providers/list","params":{}}),
        )
        .await;
        send(
            &mut harness.writer,
            json!({"jsonrpc":"2.0","id":11,"method":"authenticate","params":{"methodId":PROVIDER_ID}}),
        )
        .await;
        send(
            &mut harness.writer,
            json!({"jsonrpc":"2.0","id":12,"method":"providers/list","params":{}}),
        )
        .await;
        let mut seen = Vec::new();
        for _ in 0..3 {
            seen.push(controls.next_method().await);
        }
        seen.sort_unstable();
        assert_eq!(
            seen,
            vec![
                "account.login.browser.begin",
                "provider.routes.list",
                "provider.routes.list",
            ]
        );
        let started = Instant::now();
        if stop_gateway {
            harness.dispose().await;
        } else {
            harness.shutdown().await;
        }
        let replies = harness.read_until_close().await;
        assert_closing_answer_once_per_request(&replies, &[10, 11, 12]);
        harness.finish().await;
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "shutdown took {:?} (stop_gateway={stop_gateway})",
            started.elapsed()
        );
    }
}

#[tokio::test]
async fn shutdown_bounds_a_client_that_does_not_read() {
    for stop_gateway in [false, true] {
        let (mut harness, mut controls) = start_with(
            Daemon::HoldProviders,
            1024,
            "http://127.0.0.1:9/callback".into(),
        )
        .await;
        harness
            .initialize(1, json!({"protocolVersion":1,"clientCapabilities":{}}))
            .await;
        for id in 10..26 {
            send(
                &mut harness.writer,
                json!({"jsonrpc":"2.0","id":id,"method":"providers/list","params":{}}),
            )
            .await;
        }
        for _ in 0..16 {
            assert_eq!(controls.next_method().await, "provider.routes.list");
        }
        let started = Instant::now();
        if stop_gateway {
            harness.dispose().await;
        } else {
            harness.shutdown().await;
        }
        harness.finish().await;
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "shutdown took {:?} (stop_gateway={stop_gateway})",
            started.elapsed()
        );
    }
}

#[tokio::test]
async fn session_new_parses_only_stdio_servers_and_no_system_prompt() {
    let rows = [
        (
            "stdio without a type",
            json!({"cwd": "/tmp", "mcpServers": [
                {"name": "docs", "command": "/opt/bin/docs-mcp", "args": [], "env": []}]}),
            true,
        ),
        (
            "stdio with an explicit type",
            json!({"cwd": "/tmp", "mcpServers": [
                {"name": "docs", "type": "stdio", "command": "/opt/bin/docs-mcp", "args": [], "env": []}]}),
            true,
        ),
        (
            "stdio with a null type",
            json!({"cwd": "/tmp", "mcpServers": [
                {"name": "docs", "type": null, "command": "/opt/bin/docs-mcp", "args": [], "env": []}]}),
            false,
        ),
        (
            "stdio with an unknown type",
            json!({"cwd": "/tmp", "mcpServers": [
                {"name": "docs", "type": "bogus", "command": "/opt/bin/docs-mcp", "args": [], "env": []}]}),
            false,
        ),
        (
            "system prompt as a string",
            json!({"cwd": "/tmp", "mcpServers": [], "systemPrompt": "hello"}),
            false,
        ),
    ];
    for (name, params, reaches_app_server) in rows {
        let (mut harness, mut controls) = start(Daemon::RecordAndReject).await;
        harness
            .initialize(1, json!({"protocolVersion":1,"clientCapabilities":{}}))
            .await;
        send(
            &mut harness.writer,
            json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":params}),
        )
        .await;
        let reply = harness.reply(2).await;
        if reaches_app_server {
            assert_eq!(controls.next_method().await, "session.create", "{name}");
            assert!(reply.get("error").is_some(), "{name}: {reply}");
        } else {
            assert_eq!(reply["error"]["code"], json!(-32602), "{name}: {reply}");
            assert!(
                controls.methods.try_recv().is_err(),
                "{name}: the App Server received a request"
            );
        }
        harness.finish().await;
    }
}
