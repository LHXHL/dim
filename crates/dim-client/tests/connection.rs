#![cfg(unix)]

use dim_client::{Client, ConnectionConfig, DaemonProfile, Message, Server, callback::Capture};
use serde_json::{Value, json};
use std::{os::unix::fs::PermissionsExt, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream, UnixListener},
    sync::oneshot,
};

#[tokio::test]
async fn an_owned_connection_preserves_identity_responses_and_partial_notifications() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let (partial, written) = oneshot::channel();
    let (resume, resumed) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read).lines();
        let hello: Value = serde_json::from_str(&read.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(hello["params"]["clientKind"], "other");
        assert_eq!(hello["params"]["clientName"], "AcpGateway");
        let reply = json!({"jsonrpc":"2.0","id":hello["id"],"result":{
            "instanceId":"fixture","serverVersion":"fixture","protocolVersion":4,
            "daemonProfile":{"kind":"product"},"features":["session.create","session.history"]
        }});
        write
            .write_all(format!("{reply}\n").as_bytes())
            .await
            .unwrap();
        let first: Value = serde_json::from_str(&read.next_line().await.unwrap().unwrap()).unwrap();
        let second: Value =
            serde_json::from_str(&read.next_line().await.unwrap().unwrap()).unwrap();
        let replies = format!(
            "{}\n{}\n",
            json!({"jsonrpc":"2.0","id":second["id"],"result":null}),
            json!({"jsonrpc":"2.0","id":first["id"],"result":{"order":1}})
        );
        write.write_all(replies.as_bytes()).await.unwrap();
        write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"session.notice\",\"params\":")
            .await
            .unwrap();
        partial.send(()).unwrap();
        resumed.await.unwrap();
        write
            .write_all(b"{\"text\":\"complete\"}}\n")
            .await
            .unwrap();
        let missing: Value =
            serde_json::from_str(&read.next_line().await.unwrap().unwrap()).unwrap();
        write
            .write_all(format!("{}\n", json!({"jsonrpc":"2.0","id":missing["id"]})).as_bytes())
            .await
            .unwrap();
    });
    let config = ConnectionConfig {
        endpoint,
        server: Server {
            program: "unused-on-unix".into(),
            embedded: false,
        },
        profile: Some(DaemonProfile::Product),
        client_kind: "other",
        client_name: "AcpGateway",
        protocol_version: 4,
    };
    let mut client = Client::connect(&config).await.unwrap();
    assert_eq!(client.connection_config().endpoint, config.endpoint);
    let first = client.send("session.first", json!({})).await.unwrap();
    let second = client.send("session.second", json!({})).await.unwrap();
    assert_eq!(client.response(first).await.unwrap(), json!({"order":1}));
    assert!(
        matches!(client.next().await.unwrap(), Message::Response { id, result: Ok(Value::Null) } if id == second)
    );
    written.await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(20), client.next())
            .await
            .is_err()
    );
    resume.send(()).unwrap();
    assert!(
        matches!(client.next().await.unwrap(), Message::Notice { method, params } if method == "session.notice" && params == json!({"text":"complete"}))
    );
    assert_eq!(
        client
            .rpc("session.missing", json!({}))
            .await
            .unwrap_err()
            .to_string(),
        "Invalid App Server response identity"
    );
    server.await.unwrap();
    client.wait_closed().await.unwrap();
}

#[tokio::test]
async fn loopback_capture_rejects_other_paths_without_consuming_the_callback() {
    assert!(
        Capture::bind("https://example.test/callback")
            .await
            .is_none()
    );
    let reserved = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = reserved.local_addr().unwrap();
    drop(reserved);
    let redirect = format!("http://127.0.0.1:{}/callback", address.port());
    let capture = Capture::bind(&redirect).await.unwrap();
    let expected = format!("{redirect}?code=fixture");
    let accepted = tokio::spawn(async move {
        let (url, mut stream) = capture.receive().await.unwrap();
        assert_eq!(url, expected);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
    });
    for (path, status) in [("/unrelated", "404"), ("/callback?code=fixture", "200")] {
        let mut stream = TcpStream::connect(address).await.unwrap();
        stream
            .write_all(format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        assert!(
            response.starts_with(&format!("HTTP/1.1 {status}")),
            "{response}"
        );
    }
    accepted.await.unwrap();
}

#[test]
fn conversation_windows_keep_atomic_pages_and_their_raw_cursors() {
    use dim_client::{
        window::{
            DisplayMode, EARLIER_ENTRIES, EARLIER_ENTRIES_LIMIT, INITIAL_ENTRIES,
            INITIAL_ENTRIES_LIMIT, Window,
        },
        wire::{DisplayPage, EventContent, HistoryWindow},
    };
    let event = |at| json!({"id":format!("event-{at}"),"sequence":at,"create_at":at,"type":"input","name":"message","data":{"user":{"content":[{"type":"text","text":"message"}]}}});
    let mut window = Window::default();
    let params = window.params_with_display("session", "main", DisplayMode::Transcript);
    assert_eq!(params["limit"], 32);
    assert_eq!(params["transcript"], true);
    assert!(params.get("entries").is_none());
    assert!(params.get("latestTurn").is_none());
    let entry_params = window.params_with_display("session", "main", DisplayMode::Entries);
    assert_eq!(entry_params["tail"], true);
    assert_eq!(entry_params["transcript"], true);
    assert_eq!(entry_params["entries"], INITIAL_ENTRIES);
    assert_eq!(entry_params["limit"], INITIAL_ENTRIES_LIMIT);
    assert!(entry_params.get("latestTurn").is_none());
    let empty: HistoryWindow = serde_json::from_value(
        json!({"events":[],"through":302,"nextAfter":302,"nextBefore":302,"done":false}),
    )
    .unwrap();
    assert!(!window.push(empty).unwrap());
    assert_eq!(
        window.params_with_display("session", "main", DisplayMode::Transcript)["limit"],
        64
    );
    let next_entry_params = window.params_with_display("session", "main", DisplayMode::Entries);
    assert_eq!(next_entry_params["entries"], EARLIER_ENTRIES);
    assert_eq!(next_entry_params["limit"], EARLIER_ENTRIES_LIMIT);
    assert_eq!(next_entry_params["before"], 302);
    assert_eq!(
        DisplayMode::negotiate(|name| matches!(
            name,
            "session.history.display"
                | "session.history.detail"
                | "session.history.display.tail"
                | "session.history.display.transcript"
                | "session.history.display.entries"
        )),
        DisplayMode::Entries
    );
    assert_eq!(
        DisplayMode::negotiate(|name| matches!(
            name,
            "session.history.display"
                | "session.history.detail"
                | "session.history.display.transcript"
                | "session.history.display.entries"
        )),
        DisplayMode::Transcript,
        "entries requires tail as well as transcript"
    );
    assert_eq!(
        DisplayMode::negotiate(|name| matches!(
            name,
            "session.history.display"
                | "session.history.detail"
                | "session.history.display.tail"
                | "session.history.display.entries"
        )),
        DisplayMode::Tail,
        "entries requires transcript as well as tail"
    );
    assert_eq!(
        DisplayMode::negotiate(|name| matches!(
            name,
            "session.history.display"
                | "session.history.display.tail"
                | "session.history.display.transcript"
                | "session.history.display.entries"
        )),
        DisplayMode::Legacy,
        "entries requires session.history.detail"
    );
    let page: HistoryWindow = serde_json::from_value(json!({"events":(1..=301).map(event).collect::<Vec<_>>(),"through":302,"nextAfter":301,"nextBefore":1,"done":true})).unwrap();
    assert!(window.push(page).unwrap());
    assert_eq!(
        window.take().len(),
        301,
        "one oversized atomic page stays complete"
    );
    assert!(window.before.is_none());
    let mut window = Window::earlier(450, 449);
    let newest: HistoryWindow = serde_json::from_value(json!({"events":(351..=449).map(event).collect::<Vec<_>>(),"through":449,"nextAfter":449,"nextBefore":301,"done":false})).unwrap();
    assert!(!window.push(newest).unwrap());
    let older: HistoryWindow = serde_json::from_value(json!({"events":(1..=300).map(event).collect::<Vec<_>>(),"through":449,"nextAfter":300,"nextBefore":1,"done":true})).unwrap();
    assert!(window.push(older).unwrap());
    let events = window.take();
    assert_eq!(events.len(), 99);
    assert_eq!(events[0].sequence, 351);
    assert_eq!(
        window.params("session", "main")["before"],
        301,
        "the raw boundary can precede the first visible event"
    );
    let mut earlier = Window::earlier(window.before.unwrap(), window.through.unwrap());
    let page: HistoryWindow = serde_json::from_value(json!({"events":(1..=300).map(event).collect::<Vec<_>>(),"through":449,"nextAfter":300,"nextBefore":1,"done":true})).unwrap();
    assert!(earlier.push(page).unwrap());
    assert_eq!(earlier.take().len(), 300);
    assert!(earlier.before.is_none());
    let page: DisplayPage = serde_json::from_value(json!({
        "items":[event(1),{"id":"compaction-2","sequence":2,"create_at":2,
            "type":"display","name":"compaction","data":{"strategy":"summary"}}],
        "through":2,"nextAfter":2,"nextBefore":1,"done":true
    }))
    .unwrap();
    let mut display = Window::default();
    assert_eq!(display.params("session", "main")["limit"], 64);
    assert!(display.push(page.into()).unwrap());
    let items = display.take();
    assert_eq!(items.len(), 2);
    assert_eq!(display.params("session", "main")["limit"], 256);
    assert!(
        matches!(&items[1].content, EventContent::CompactionSummary(summary) if summary.strategy=="summary")
    );
    assert_eq!(items[1].id, "compaction-2");
    let page: DisplayPage = serde_json::from_value(json!({
        "items":[{"id":"summary","sequence":50,"create_at":2,
            "type":"display","name":"compaction","data":{"strategy":"summary"}}],
        "through":50,"nextAfter":50,"nextBefore":50,"done":false
    }))
    .unwrap();
    let mut summary = Window::default();
    assert!(
        summary.push(page.into()).unwrap(),
        "a visible compaction must not trigger earlier history reads"
    );
    assert_eq!(summary.take().len(), 1);
}

#[test]
fn a_branch_entry_reads_an_optional_title_and_refuses_a_non_string() {
    let titled: dim_client::wire::BranchEntry = serde_json::from_value(json!({
        "branchId":"b-7c","parentBranchId":"main","branchPoint":3,"createEvent":8,
        "state":"open","head":9,"purpose":null,"cutMessages":null,"end":null,
        "title":"ci watch"
    }))
    .unwrap();
    assert_eq!(titled.title.as_deref(), Some("ci watch"));
    let older: dim_client::wire::BranchEntry = serde_json::from_value(json!({
        "branchId":"b-7c","parentBranchId":"main","branchPoint":3,"createEvent":8,
        "state":"open","head":9,"purpose":null,"cutMessages":null,"end":null
    }))
    .unwrap();
    assert_eq!(older.title, None, "a server older than the field has none");
    assert!(
        serde_json::from_value::<dim_client::wire::BranchEntry>(json!({
            "branchId":"b-7c","parentBranchId":"main","branchPoint":3,"createEvent":8,
            "state":"open","head":9,"purpose":null,"cutMessages":null,"end":null,
            "title":7
        }))
        .is_err(),
        "a malformed title is a protocol error"
    );
}

#[test]
fn a_branch_create_reads_the_lines_title_from_the_event_envelope() {
    let mut framed = json!({
        "id":"create","sequence":9,"create_at":1_000,
        "type":"branch","name":"create","title":"ci watch",
        "data":{
            "at":{"kind":"create"},
            "source":{"kind":"host","operation_id":"host"},
            "branch":"b-7c","prompt":"watch the tests\nreport once"
        }
    });
    let event: dim_client::wire::Event = serde_json::from_value(framed.clone()).unwrap();
    let dim_client::wire::EventContent::BranchCreate(data) = event.content else {
        panic!("a branch creation");
    };
    assert_eq!(data.prompt, "watch the tests\nreport once");
    assert_eq!(data.title.as_deref(), Some("ci watch"));

    framed["title"] = json!(7);
    assert!(
        serde_json::from_value::<dim_client::wire::Event>(framed).is_err(),
        "a malformed envelope title is a protocol error"
    );

    let older = json!({
        "id":"create","sequence":9,"create_at":1_000,
        "type":"branch","name":"create",
        "data":{
            "at":{"kind":"create"},
            "source":{"kind":"host","operation_id":"host"},
            "branch":"b-7c","prompt":"work","title":"ci watch"
        }
    });
    let event: dim_client::wire::Event = serde_json::from_value(older).unwrap();
    let dim_client::wire::EventContent::BranchCreate(data) = event.content else {
        panic!("a branch creation");
    };
    assert_eq!(
        data.title.as_deref(),
        Some("ci watch"),
        "a server that predates the envelope field still names the line"
    );
}

#[tokio::test]
async fn a_hello_with_features_falls_back_once_for_an_older_daemon() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read).lines();
        let first: Value = serde_json::from_str(&read.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(
            first["params"]["features"],
            json!(["session.mcp.identity", "session.approval.tool"])
        );
        let refused = json!({"jsonrpc":"2.0","id":first["id"],"error":{
            "code":-32602,"message":"Invalid params","data":{"appError":"invalid_params"}
        }});
        write
            .write_all(format!("{refused}\n").as_bytes())
            .await
            .unwrap();
        let second: Value =
            serde_json::from_str(&read.next_line().await.unwrap().unwrap()).unwrap();
        assert!(second["params"].get("features").is_none(), "{second}");
        let reply = json!({"jsonrpc":"2.0","id":second["id"],"result":{
            "instanceId":"fixture","serverVersion":"fixture","protocolVersion":4,
            "daemonProfile":{"kind":"product"},
            "features":["session.create","session.history","session.mcp.identity","session.approval.tool"]
        }});
        write
            .write_all(format!("{reply}\n").as_bytes())
            .await
            .unwrap();
    });
    let config = ConnectionConfig {
        endpoint,
        server: Server {
            program: "unused-on-unix".into(),
            embedded: false,
        },
        profile: Some(DaemonProfile::Product),
        client_kind: "other",
        client_name: "AcpGateway",
        protocol_version: 4,
    };
    let client = Client::connect(&config).await.unwrap();
    assert!(client.offers("session.mcp.identity"));
    assert!(client.offers("session.approval.tool"));
    server.await.unwrap();
}

#[tokio::test]
async fn a_request_at_the_frame_limit_is_sent_and_one_byte_over_is_refused_locally() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let limit = 16 * 1024 * 1024;
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut lines = BufReader::new(read).lines();
        let hello: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        write
            .write_all(
                format!(
                    "{}\n",
                    json!({"jsonrpc":"2.0","id":hello["id"],"result":{
                        "instanceId":"fixture","serverVersion":"test","protocolVersion":4,
                        "features":["session.create","session.history"],
                        "daemonProfile":{"kind":"product"}}})
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        let at = lines
            .next_line()
            .await
            .unwrap()
            .expect("the request at the frame limit is sent");
        assert_eq!(at.len(), limit);
        let request: Value = serde_json::from_str(&at).unwrap();
        assert_eq!(request["method"], "modality.task.submit");
        assert!(
            lines.next_line().await.unwrap().is_none(),
            "the request over the frame limit is never sent"
        );
    });
    let config = ConnectionConfig {
        endpoint,
        server: Server {
            program: "unused-on-unix".into(),
            embedded: false,
        },
        profile: Some(DaemonProfile::Product),
        client_kind: "other",
        client_name: "Acme",
        protocol_version: 4,
    };
    let mut client = Client::connect(&config).await.unwrap();
    let base = serde_json::to_vec(
        &json!({"jsonrpc":"2.0","id":2,"method":"modality.task.submit","params":{"pad":""}}),
    )
    .unwrap()
    .len();
    let at = json!({"pad": "x".repeat(limit - base)});
    assert_eq!(
        serde_json::to_vec(
            &json!({"jsonrpc":"2.0","id":2,"method":"modality.task.submit","params":at})
        )
        .unwrap()
        .len(),
        limit
    );
    client.send("modality.task.submit", at).await.unwrap();
    let over = json!({"pad": "x".repeat(limit - base + 1)});
    let refused = client.send("modality.task.submit", over).await.unwrap_err();
    assert!(
        refused.is::<dim_client::RequestTooLarge>(),
        "the local frame check refuses it: {refused}"
    );
    drop(client);
    server.await.unwrap();
}
