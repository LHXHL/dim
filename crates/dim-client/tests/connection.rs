#[cfg(unix)]
use dim_client::callback::Capture;
use dim_client::{
    Client, ConnectionConfig, DaemonProfile, HandshakeConfig, Message, RpcError, Server, app_error,
};
use serde::Deserialize;
use serde_json::{Value, json};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};
#[cfg(unix)]
use tokio::{
    io::AsyncReadExt,
    net::{TcpListener, TcpStream, UnixListener},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, ReadBuf},
    sync::oneshot,
};

#[cfg(unix)]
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

#[cfg(unix)]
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
fn inherited_segments_skip_zero_cuts_and_stop_at_a_broken_chain() {
    use dim_client::window::ancestor_segments;
    use dim_client::wire::BranchDirectory;

    let directory: BranchDirectory = serde_json::from_value(json!({
        "defaultBranchId":"second",
        "branches":[
            {"branchId":"main","state":"open","head":20},
            {"branchId":"b1","parentBranchId":"main","branchPoint":8,"state":"open","head":9},
            {"branchId":"b2","parentBranchId":"b1","branchPoint":4,"state":"open","head":5},
            {"branchId":"first","parentBranchId":"main","branchPoint":8,"state":"open","head":2},
            {"branchId":"second","parentBranchId":"first","branchPoint":0,"state":"open","head":3},
            {"branchId":"loop-a","parentBranchId":"loop-b","branchPoint":1,"state":"open","head":2},
            {"branchId":"loop-b","parentBranchId":"loop-a","branchPoint":1,"state":"open","head":2},
            {"branchId":"orphan","parentBranchId":"missing","branchPoint":3,"state":"open","head":2},
        ]
    }))
    .unwrap();
    let segments = |branch| {
        let (segments, reaches_root) = ancestor_segments(&directory, branch);
        (
            segments
                .into_iter()
                .map(|segment| (segment.branch_id, segment.cut))
                .collect::<Vec<_>>(),
            reaches_root,
        )
    };
    assert_eq!(
        segments("b2"),
        (vec![("b1".to_owned(), 4), ("main".to_owned(), 8)], true)
    );
    assert_eq!(
        segments("second"),
        (vec![("main".to_owned(), 8)], true),
        "a zero cut skips only its own parent segment"
    );
    assert_eq!(segments("orphan"), (vec![("missing".to_owned(), 3)], false));
    assert_eq!(segments("loop-a").0, [("loop-b".to_owned(), 1)]);
    assert!(!segments("loop-a").1);
    assert_eq!(segments("nowhere"), (Vec::new(), false));
    assert_eq!(segments("main"), (Vec::new(), true));

    let empty_root: BranchDirectory = serde_json::from_value(json!({
        "defaultBranchId":"empty",
        "branches":[
            {"branchId":"main","state":"open","head":0},
            {"branchId":"empty","parentBranchId":"main","branchPoint":0,"state":"open","head":3},
        ]
    }))
    .unwrap();
    let (segments, reaches_root) = ancestor_segments(&empty_root, "empty");
    assert!(
        segments.is_empty() && reaches_root,
        "a chain that reaches the root through zero cuts has no omitted prefix"
    );
}

#[test]
fn inherited_events_keep_only_inputs_the_inheritance_chain_consumed() {
    use dim_client::window::{collect_consumed_ids, filter_inherited_events};
    use dim_client::wire::{Event, EventContent};
    use std::collections::HashSet;

    let events: Vec<Event> = serde_json::from_value(json!([
        {"id":"kept","sequence":1,"create_at":1,"type":"input","name":"message","data":{"user":{"content":[{"type":"text","text":"kept"}]},"mode":"append"}},
        {"id":"unconsumed","sequence":2,"create_at":1,"type":"input","name":"message","data":{"user":{"content":[{"type":"text","text":"queue"}]},"mode":"queue"}},
        {"id":"applied","sequence":3,"create_at":1,"type":"input","name":"applied","data":{"input_id":"unconsumed","mode":"queue"}},
        {"id":"kept-consumed","sequence":4,"create_at":1,"type":"input","name":"consumed","data":{"input_id":"kept"}},
        {"id":"raw","sequence":5,"create_at":1,"type":"input","name":"message","data":{"blocks":[{"type":"raw","text":"runtime"}]}},
        {"id":"raw-consumed","sequence":6,"create_at":1,"type":"input","name":"consumed","data":{"input_id":"raw"}},
        {"id":"withdrawn","sequence":7,"create_at":1,"type":"input","name":"message","data":{"user":{"content":[{"type":"text","text":"withdrawn"}]},"mode":"steer"}},
        {"id":"withdraw","sequence":8,"create_at":1,"type":"input","name":"withdraw","data":{"input_id":"withdrawn"}},
        {"id":"answer","sequence":9,"create_at":1,"type":"step","name":"text","data":{"turn_id":"t","request_id":"r","delta":"answer"}}
    ]))
    .unwrap();
    let mut consumed = HashSet::new();
    collect_consumed_ids(&events, &mut consumed);
    let kept = filter_inherited_events(events, &consumed);
    let ids: Vec<_> = kept.iter().map(|event| event.id.as_str()).collect();
    assert_eq!(ids, ["kept", "kept-consumed", "raw-consumed", "answer"]);
    assert!(matches!(&kept[0].content, EventContent::Input(data) if data.user.is_some()));
}

#[test]
fn inherited_events_drop_starts_whose_end_is_outside_the_segment() {
    use dim_client::window::filter_inherited_events;
    use dim_client::wire::Event;
    use std::collections::HashSet;

    let events: Vec<Event> = serde_json::from_value(json!([
        {"id":"orphan-exec","sequence":1,"create_at":1,"type":"exec","name":"started","data":{"turn_id":"t","request_id":"r","call_id":"c1","task_id":"orphan","description":"orphan","output_path":"/tmp/orphan"}},
        {"id":"paired-exec","sequence":2,"create_at":1,"type":"exec","name":"started","data":{"turn_id":"t","request_id":"r","call_id":"c2","task_id":"paired","description":"paired","output_path":"/tmp/paired"}},
        {"id":"paired-exec-end","sequence":3,"create_at":1,"type":"exec","name":"ended","data":{"task_id":"paired","status":"completed","result":{"content":"done"}}},
        {"id":"orphan-compaction","sequence":4,"create_at":1,"type":"context","name":"compaction-start","data":{"through":3,"trigger":"manual","strategy":"summary"}},
        {"id":"paired-compaction","sequence":5,"create_at":1,"type":"context","name":"compaction-start","data":{"through":3,"trigger":"manual","strategy":"summary"}},
        {"id":"paired-compaction-end","sequence":6,"create_at":1,"type":"context","name":"compaction","data":{"through":5,"start":5,"status":"cancelled","reason":"stopped"}}
    ]))
    .unwrap();
    let kept = filter_inherited_events(events, &HashSet::new());
    let ids: Vec<_> = kept.iter().map(|event| event.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "paired-exec",
            "paired-exec-end",
            "paired-compaction",
            "paired-compaction-end"
        ],
        "a start whose end is after the cut must not become a running card"
    );
}

#[test]
fn an_entry_page_that_is_done_clears_the_paging_cursor() {
    use dim_client::window::{DisplayMode, Window};
    use dim_client::wire::DisplayPage;

    let page: DisplayPage = serde_json::from_value(json!(
        {"items":[],"through":14,"nextAfter":14,"nextBefore":2,"done":true}
    ))
    .unwrap();
    let mut window = Window::default();
    assert!(window.push_display(page, DisplayMode::Entries).unwrap());
    assert!(
        window.before.is_none(),
        "a branch's opening batch makes done pages report nextBefore 2"
    );

    let page: DisplayPage = serde_json::from_value(json!(
        {"items":[],"through":14,"nextAfter":14,"nextBefore":2,"done":true}
    ))
    .unwrap();
    let mut legacy = Window::default();
    assert!(!legacy.push_display(page, DisplayMode::Legacy).unwrap());
    assert_eq!(legacy.before, Some(2), "only transcript pages carry done");

    let earlier = Window::through(11);
    let params = earlier.params_with_display("session", "parent", DisplayMode::Entries);
    assert_eq!(params["through"], json!(11));
    assert_eq!(params["entries"], json!(16));
    assert_eq!(params["limit"], json!(128));
    assert!(params.get("before").is_none());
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

#[cfg(unix)]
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

#[cfg(unix)]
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

fn test_handshake(profile: Option<DaemonProfile>) -> HandshakeConfig {
    HandshakeConfig {
        profile,
        client_kind: "other",
        client_name: "DuplexClient",
        protocol_version: 4,
    }
}

async fn write_frame(write: &mut (impl AsyncWrite + Unpin), frame: &Value) {
    write
        .write_all(format!("{frame}\n").as_bytes())
        .await
        .unwrap();
    write.flush().await.unwrap();
}

#[tokio::test]
async fn from_io_completes_hello_handshake_and_typed_rpc_round_trip() {
    #[derive(Debug, Deserialize, PartialEq, Eq)]
    struct EchoReply {
        value: u64,
        ok: bool,
    }

    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server_io);
        let mut lines = BufReader::new(read).lines();

        let hello: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(hello["method"], "hello");
        assert_eq!(hello["params"]["protocolVersion"], 4);
        assert_eq!(hello["params"]["clientKind"], "other");
        assert_eq!(hello["params"]["clientName"], "DuplexClient");
        assert_eq!(
            hello["params"]["features"],
            json!(["session.mcp.identity", "session.approval.tool"])
        );
        write_frame(
            &mut write,
            &json!({
                "jsonrpc": "2.0",
                "id": hello["id"],
                "result": {
                    "instanceId": "inst-duplex-1",
                    "serverVersion": "0.1.0-test",
                    "buildId": "build-abc",
                    "protocolVersion": 4,
                    "daemonProfile": {"kind": "product"},
                    "features": [
                        "session.create",
                        "session.history",
                        dim_agent_types::native_files::UPLOAD,
                        "custom.echo"
                    ]
                }
            }),
        )
        .await;

        let echo: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(echo["method"], "custom.echo");
        assert_eq!(echo["params"], json!({"value": 42}));
        write_frame(
            &mut write,
            &json!({
                "jsonrpc": "2.0",
                "id": echo["id"],
                "result": {"value": 42, "ok": true}
            }),
        )
        .await;

        let rpc_err: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(rpc_err["method"], "custom.fail");
        write_frame(
            &mut write,
            &json!({
                "jsonrpc": "2.0",
                "id": rpc_err["id"],
                "error": {
                    "code": -32001,
                    "message": "Missing resource",
                    "data": {"appError": "not_found"}
                }
            }),
        )
        .await;

        let bad_shape: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        write_frame(
            &mut write,
            &json!({
                "jsonrpc": "2.0",
                "id": bad_shape["id"],
                "result": {"unexpected": true}
            }),
        )
        .await;
    });

    let handshake = test_handshake(Some(DaemonProfile::Product));
    let (read, write) = tokio::io::split(client_io);
    let mut client = Client::from_io(read, write, &handshake);
    assert_eq!(client.handshake_config(), handshake);
    assert_eq!(client.connection_config().protocol_version, 4);

    let version = client.hello().await.unwrap();
    assert_eq!(version, "0.1.0-test");
    assert_eq!(client.instance_id(), "inst-duplex-1");
    assert_eq!(client.server_version(), "0.1.0-test");
    assert_eq!(client.build_id(), Some("build-abc"));
    assert!(client.offers("custom.echo"));
    assert!(client.supports(&["session.create", "session.history", "custom.echo"]));
    assert!(!client.offers("session.nonexistent"));

    let reply: EchoReply = client
        .typed("custom.echo", json!({"value": 42}))
        .await
        .unwrap();
    assert_eq!(
        reply,
        EchoReply {
            value: 42,
            ok: true
        }
    );

    let err = client
        .typed::<EchoReply>("custom.fail", json!({}))
        .await
        .unwrap_err();
    assert_eq!(app_error(&err), Some("not_found"));
    let rpc_error = err.downcast_ref::<RpcError>().expect("RpcError");
    assert_eq!(rpc_error.code, -32001);
    assert_eq!(rpc_error.message, "Missing resource");

    let decode_err = client
        .typed::<EchoReply>("custom.bad", json!({}))
        .await
        .unwrap_err();
    assert_eq!(decode_err.to_string(), "Invalid custom.bad response");

    let upload_err = client
        .upload_session_file(
            dim_agent_types::native_files::Header {
                session_id: "s-1".into(),
                name: "a.txt".into(),
                byte_length: 0,
                image: false,
            },
            tokio::io::empty(),
        )
        .await
        .err()
        .expect("from_io client refuses local upload");
    assert!(
        upload_err.to_string().contains("direct daemon endpoint"),
        "{upload_err}"
    );

    server.await.unwrap();
    client.wait_closed().await.unwrap();
}

#[tokio::test]
async fn connect_io_negotiates_features_falls_back_and_validates_hello() {
    // 1. connect_io_with_features advertises extra features.
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server_io);
        let mut lines = BufReader::new(read).lines();
        let hello: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(
            hello["params"]["features"],
            json!([
                "session.mcp.identity",
                "session.approval.tool",
                "session.lagged"
            ])
        );
        write_frame(
            &mut write,
            &json!({
                "jsonrpc": "2.0",
                "id": hello["id"],
                "result": {
                    "instanceId": "inst-feat",
                    "serverVersion": "1.2.3",
                    "protocolVersion": 4,
                    "daemonProfile": {"kind": "mock"},
                    "features": ["session.create", "session.history", "session.lagged"]
                }
            }),
        )
        .await;
    });
    let (read, write) = tokio::io::split(client_io);
    let client = Client::connect_io_with_features(
        read,
        write,
        test_handshake(Some(DaemonProfile::Mock)),
        &["session.lagged"],
    )
    .await
    .unwrap();
    assert_eq!(client.instance_id(), "inst-feat");
    assert_eq!(client.server_version(), "1.2.3");
    assert_eq!(client.build_id(), None);
    assert!(client.offers("session.lagged"));
    server.await.unwrap();

    // 2. connect_io accepts &ConnectionConfig and falls back when features is rejected.
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server_io);
        let mut lines = BufReader::new(read).lines();
        let first: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert!(first["params"].get("features").is_some());
        write_frame(
            &mut write,
            &json!({
                "jsonrpc": "2.0",
                "id": first["id"],
                "error": {
                    "code": -32602,
                    "message": "Invalid params",
                    "data": {"appError": "invalid_params"}
                }
            }),
        )
        .await;
        let second: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert!(second["params"].get("features").is_none());
        write_frame(
            &mut write,
            &json!({
                "jsonrpc": "2.0",
                "id": second["id"],
                "result": {
                    "instanceId": "inst-legacy",
                    "serverVersion": "0.9.0",
                    "protocolVersion": 4,
                    "daemonProfile": {"kind": "product"},
                    "features": ["session.create", "session.history"]
                }
            }),
        )
        .await;
    });
    let conn_config = ConnectionConfig {
        endpoint: "unused".into(),
        server: Server {
            program: "unused".into(),
            embedded: false,
        },
        profile: Some(DaemonProfile::Product),
        client_kind: "other",
        client_name: "LegacyFallback",
        protocol_version: 4,
    };
    let (read, write) = tokio::io::split(client_io);
    let client = Client::connect_io(read, write, &conn_config).await.unwrap();
    assert_eq!(client.instance_id(), "inst-legacy");
    assert_eq!(client.handshake_config(), conn_config.handshake());
    assert!(client.connection_config().endpoint.as_os_str().is_empty());
    server.await.unwrap();

    // 3. connect_io rejects a mismatched daemon profile.
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server_io);
        let mut lines = BufReader::new(read).lines();
        let hello: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        write_frame(
            &mut write,
            &json!({
                "jsonrpc": "2.0",
                "id": hello["id"],
                "result": {
                    "instanceId": "inst-mismatch",
                    "serverVersion": "1.0.0",
                    "protocolVersion": 4,
                    "daemonProfile": {"kind": "mock"},
                    "features": ["session.create", "session.history"]
                }
            }),
        )
        .await;
    });
    let (read, write) = tokio::io::split(client_io);
    let mismatch = Client::connect_io(read, write, test_handshake(Some(DaemonProfile::Product)))
        .await
        .err()
        .expect("profile mismatch fails");
    assert!(
        mismatch.to_string().contains("different model profile"),
        "{mismatch}"
    );
    server.await.unwrap();
}

#[tokio::test]
async fn from_io_buffers_interleaved_notices_and_handles_partial_frames() {
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (partial_tx, partial_rx) = oneshot::channel();
    let (resume_tx, resume_rx) = oneshot::channel();

    let server = tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server_io);
        let mut lines = BufReader::new(read).lines();

        let hello: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        write_frame(
            &mut write,
            &json!({
                "jsonrpc": "2.0",
                "id": hello["id"],
                "result": {
                    "instanceId": "inst-notices",
                    "serverVersion": "1.0.0",
                    "protocolVersion": 4,
                    "daemonProfile": {"kind": "product"},
                    "features": ["session.create", "session.history"]
                }
            }),
        )
        .await;

        let first: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        let second: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();

        write_frame(
            &mut write,
            &json!({
                "jsonrpc": "2.0",
                "method": "session.event",
                "params": {"seq": 1}
            }),
        )
        .await;
        write_frame(
            &mut write,
            &json!({"jsonrpc": "2.0", "id": second["id"], "result": {"which": "second"}}),
        )
        .await;
        write_frame(
            &mut write,
            &json!({
                "jsonrpc": "2.0",
                "method": "session.progress",
                "params": {"seq": 2}
            }),
        )
        .await;
        write_frame(
            &mut write,
            &json!({"jsonrpc": "2.0", "id": first["id"], "result": {"which": "first"}}),
        )
        .await;

        write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"session.split\",\"params\":")
            .await
            .unwrap();
        write.flush().await.unwrap();
        partial_tx.send(()).unwrap();
        resume_rx.await.unwrap();
        write
            .write_all(b"{\"chunk\":\"assembled\"}}\n")
            .await
            .unwrap();
        write.flush().await.unwrap();
    });

    let (read, write) = tokio::io::split(client_io);
    let mut client = Client::connect_io(read, write, test_handshake(None))
        .await
        .unwrap();

    let first_id = client.send("op.first", json!({})).await.unwrap();
    let second_id = client.send("op.second", json!({})).await.unwrap();

    // Waiting for first_id buffers the interleaved notices and out-of-order second_id response.
    let first_result = client.response(first_id).await.unwrap();
    assert_eq!(first_result, json!({"which": "first"}));

    // Notices and responses remain queued in arrival order.
    assert!(matches!(
        client.next_buffered(),
        Some(Message::Notice { method, params })
            if method == "session.event" && params == json!({"seq": 1})
    ));
    assert_eq!(
        client.response(second_id).await.unwrap(),
        json!({"which": "second"})
    );
    assert!(matches!(
        client.next_buffered(),
        Some(Message::Notice { method, params })
            if method == "session.progress" && params == json!({"seq": 2})
    ));
    assert!(client.next_buffered().is_none());

    // Partial frame stays pending until the trailing newline arrives.
    partial_rx.await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(20), client.next())
            .await
            .is_err()
    );
    resume_tx.send(()).unwrap();
    assert!(matches!(
        client.next().await.unwrap(),
        Message::Notice { method, params }
            if method == "session.split" && params == json!({"chunk": "assembled"})
    ));

    server.await.unwrap();
    client.wait_closed().await.unwrap();
}

#[tokio::test]
async fn from_io_propagates_clean_eof_and_transport_errors() {
    // 1. Clean EOF when peer drops its stream.
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server_io);
        let mut lines = BufReader::new(read).lines();
        let hello: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        write_frame(
            &mut write,
            &json!({
                "jsonrpc": "2.0",
                "id": hello["id"],
                "result": {
                    "instanceId": "inst-eof",
                    "serverVersion": "1.0.0",
                    "protocolVersion": 4,
                    "daemonProfile": {"kind": "product"},
                    "features": ["session.create", "session.history"]
                }
            }),
        )
        .await;
    });
    let (read, write) = tokio::io::split(client_io);
    let mut client = Client::connect_io(read, write, test_handshake(None))
        .await
        .unwrap();
    server.await.unwrap();

    let eof = client.next().await.unwrap_err();
    let io_err = eof.downcast_ref::<io::Error>().expect("io::Error on EOF");
    assert_eq!(io_err.kind(), io::ErrorKind::UnexpectedEof);
    assert!(
        eof.to_string().contains("App Server connection closed"),
        "{eof}"
    );
    client.wait_closed().await.unwrap();

    // 2. Underlying AsyncRead error is preserved verbatim.
    struct HelloThenError {
        reply: Vec<u8>,
        offset: usize,
    }
    impl AsyncRead for HelloThenError {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            if self.offset < self.reply.len() {
                let remaining = &self.reply[self.offset..];
                let take = remaining.len().min(buf.remaining());
                buf.put_slice(&remaining[..take]);
                self.offset += take;
                return Poll::Ready(Ok(()));
            }
            Poll::Ready(Err(io::Error::new(
                io::ErrorKind::ConnectionReset,
                "peer reset transport",
            )))
        }
    }

    let hello_line = format!(
        "{}\n",
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "instanceId": "inst-read-err",
                "serverVersion": "1.0.0",
                "protocolVersion": 4,
                "daemonProfile": {"kind": "product"},
                "features": ["session.create", "session.history"]
            }
        })
    );
    let reader = HelloThenError {
        reply: hello_line.into_bytes(),
        offset: 0,
    };
    let mut client = Client::connect_io(reader, tokio::io::sink(), test_handshake(None))
        .await
        .unwrap();
    let read_err = client.next().await.unwrap_err();
    let io_err = read_err
        .downcast_ref::<io::Error>()
        .expect("io::Error on read failure");
    assert_eq!(io_err.kind(), io::ErrorKind::ConnectionReset);
    assert!(read_err.to_string().contains("peer reset transport"));

    // 3. Underlying AsyncWrite error is propagated on send.
    struct FailingWriter;
    impl AsyncWrite for FailingWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "write pipe broken",
            )))
        }
        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    let mut failing = Client::from_io(tokio::io::empty(), FailingWriter, test_handshake(None));
    let write_err = failing.send("ping", json!({})).await.unwrap_err();
    let io_err = write_err
        .downcast_ref::<io::Error>()
        .expect("io::Error on write failure");
    assert_eq!(io_err.kind(), io::ErrorKind::BrokenPipe);
    assert!(write_err.to_string().contains("write pipe broken"));
}

#[test]
fn inherited_events_treat_a_failed_delivery_as_a_delegation_terminal() {
    use dim_client::window::filter_inherited_events;
    use dim_client::wire::Event;
    use std::collections::HashSet;

    let events: Vec<Event> = serde_json::from_value(json!([
        {"id":"busy","sequence":1,"create_at":1,"type":"collaboration","name":"request","data":{"turn_id":"t","request_id":"r","call_id":"c1","target":{"kind":"member","agent_id":"member","session_id":"member-session"},"prompt":"busy"}},
        {"id":"busy-delivered","sequence":2,"create_at":1,"type":"collaboration","name":"delivered","data":{"op_event_id":"busy","status":"error","error":"busy"}},
        {"id":"open","sequence":3,"create_at":1,"type":"collaboration","name":"request","data":{"turn_id":"t","request_id":"r","call_id":"c2","target":{"kind":"member","agent_id":"member","session_id":"member-session"},"prompt":"open"}},
        {"id":"open-delivered","sequence":4,"create_at":1,"type":"collaboration","name":"delivered","data":{"op_event_id":"open","status":"ok","agent_id":"member","session_id":"member-session"}},
        {"id":"done","sequence":5,"create_at":1,"type":"collaboration","name":"request","data":{"turn_id":"t","request_id":"r","call_id":"c3","target":{"kind":"member","agent_id":"member","session_id":"member-session"},"prompt":"done"}},
        {"id":"done-delivered","sequence":6,"create_at":1,"type":"collaboration","name":"delivered","data":{"op_event_id":"done","status":"ok","agent_id":"member","session_id":"member-session"}},
        {"id":"done-result","sequence":7,"create_at":1,"type":"collaboration","name":"result","data":{"request_event_id":"done","agent_id":"member","session_id":"member-session","text":"done","status":"completed"}}
    ]))
    .unwrap();
    let kept = filter_inherited_events(events, &HashSet::new());
    let ids: Vec<_> = kept.iter().map(|event| event.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "busy",
            "busy-delivered",
            "done",
            "done-delivered",
            "done-result"
        ],
        "a failed delivery is terminal, a successful one still waits for its result"
    );
}
