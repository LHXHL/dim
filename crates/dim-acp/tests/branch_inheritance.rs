#![cfg(unix)]

use dim_acp::{AcpGateway, Io};
use dim_client::{Client, ConnectionConfig, DaemonProfile, Server};
use rutis::host::CtxHost;
use serde_json::{Value, json};
use std::{os::unix::fs::PermissionsExt, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixListener,
    sync::oneshot,
};

const FEATURES: &[&str] = &[
    "session.create",
    "session.attach",
    "session.attach.expectedCwd",
    "session.branches",
    "session.detach",
    "session.exec.pending",
    "session.history",
    "session.history.latestTurn",
    "session.input.pending",
    "session.input_lookup",
    "session.methods",
    "session.model.get",
    "session.question.pending",
    "session.stop",
    "session.submit",
    "session.summaries",
    "session.turn.get",
];

const DISPLAY_FEATURES: &[&str] = &[
    "session.create",
    "session.attach",
    "session.attach.expectedCwd",
    "session.branches",
    "session.detach",
    "session.exec.pending",
    "session.history",
    "session.history.display",
    "session.history.detail",
    "session.history.display.tail",
    "session.history.display.transcript",
    "session.history.display.entries",
    "session.history.latestTurn",
    "session.input.pending",
    "session.input_lookup",
    "session.methods",
    "session.model.get",
    "session.question.pending",
    "session.stop",
    "session.submit",
    "session.summaries",
    "session.turn.get",
];

async fn read_frame(reader: &mut (impl AsyncBufReadExt + Unpin)) -> Option<Value> {
    let mut line = String::new();
    let read = tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    (read > 0).then(|| serde_json::from_str(&line).unwrap())
}

async fn frame(reader: &mut (impl AsyncBufReadExt + Unpin)) -> Value {
    read_frame(reader).await.expect("the peer stays open")
}

async fn reply(reader: &mut (impl AsyncBufReadExt + Unpin), id: u64) -> Value {
    loop {
        let frame = frame(reader).await;
        if frame["id"] == json!(id) {
            return frame;
        }
    }
}

async fn send(writer: &mut (impl AsyncWriteExt + Unpin), value: Value) {
    writer
        .write_all(format!("{value}\n").as_bytes())
        .await
        .unwrap();
    writer.flush().await.unwrap();
}

fn hello_reply(hello: &Value, features: &[&str]) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": hello["id"],
        "result": {
            "instanceId": "fixture",
            "serverVersion": "fixture",
            "protocolVersion": 3,
            "daemonProfile": {"kind": "product"},
            "features": features
        }
    })
}

fn item(sequence: u64, id: &str, kind: &str, name: &str, data: Value) -> Value {
    json!({"id":id,"sequence":sequence,"create_at":1,"type":kind,"name":name,"data":data})
}

fn update_text(frames: &[Value], kind: &str) -> Vec<String> {
    frames
        .iter()
        .filter(|frame| frame["params"]["update"]["sessionUpdate"] == json!(kind))
        .filter_map(|frame| {
            frame["params"]["update"]["content"]["text"]
                .as_str()
                .map(str::to_owned)
        })
        .collect()
}

fn compaction_ids(frames: &[Value]) -> Vec<String> {
    frames
        .iter()
        .filter(|frame| {
            frame["params"]["update"]["_meta"]["lody"]["activity"]["kind"]
                == json!("context_compaction")
        })
        .filter_map(|frame| {
            frame["params"]["update"]["toolCallId"]
                .as_str()
                .map(str::to_owned)
        })
        .collect()
}

fn child_items() -> Vec<Value> {
    vec![
        item(
            2,
            "child-consumed-append",
            "input",
            "consumed",
            json!({"input_id":"append-input"}),
        ),
        item(
            3,
            "child-input",
            "input",
            "message",
            json!({"user":{"content":[{"type":"text","text":"second edit"}]},"mode":"queue"}),
        ),
        item(
            4,
            "child-consumed-edit",
            "input",
            "consumed",
            json!({"input_id":"child-input"}),
        ),
        item(5, "child-turn", "turn", "start", json!({"turn_id":"t2"})),
        item(
            6,
            "child-compaction-start",
            "context",
            "compaction-start",
            json!({"through":6,"trigger":"manual","strategy":"summary"}),
        ),
        item(
            7,
            "child-compaction",
            "display",
            "compaction",
            json!({"start":6,"strategy":"summary"}),
        ),
        item(
            8,
            "child-delegation",
            "collaboration",
            "request",
            json!({"turn_id":"t2","request_id":"r2","call_id":"c1","target":{"kind":"member","agent_id":"member","session_id":"member-session"},"prompt":"delegate"}),
        ),
        item(
            9,
            "child-delegation-result",
            "collaboration",
            "result",
            json!({"request_event_id":"child-delegation","agent_id":"member","session_id":"member-session","text":"done","status":"completed"}),
        ),
        item(
            10,
            "child-text",
            "step",
            "text",
            json!({"turn_id":"t2","request_id":"r2","delta":"second answer"}),
        ),
        item(
            11,
            "child-turn-end",
            "turn",
            "end",
            json!({"turn_id":"t2","status":"completed","reason":"end_turn"}),
        ),
    ]
}

fn parent_items() -> Vec<Value> {
    vec![
        item(
            1,
            "root-input",
            "input",
            "message",
            json!({"user":{"content":[{"type":"text","text":"root question"}]},"mode":"queue"}),
        ),
        item(
            2,
            "root-consumed",
            "input",
            "consumed",
            json!({"input_id":"root-input"}),
        ),
        item(3, "root-turn", "turn", "start", json!({"turn_id":"t1"})),
        item(
            4,
            "root-text",
            "step",
            "text",
            json!({"turn_id":"t1","request_id":"r1","delta":"root answer"}),
        ),
        item(
            5,
            "root-turn-end",
            "turn",
            "end",
            json!({"turn_id":"t1","status":"completed","reason":"end_turn"}),
        ),
        item(
            6,
            "root-compaction-start",
            "context",
            "compaction-start",
            json!({"through":6,"trigger":"manual","strategy":"summary"}),
        ),
        item(
            7,
            "root-compaction",
            "display",
            "compaction",
            json!({"start":6,"strategy":"summary"}),
        ),
        item(
            8,
            "append-input",
            "input",
            "message",
            json!({"user":{"content":[{"type":"text","text":"parent append"}]},"mode":"append"}),
        ),
        item(
            9,
            "queued-input",
            "input",
            "message",
            json!({"user":{"content":[{"type":"text","text":"queued ask"}]},"mode":"queue"}),
        ),
        item(
            10,
            "queued-applied",
            "input",
            "applied",
            json!({"input_id":"queued-input","mode":"queue"}),
        ),
        item(
            11,
            "steer-input",
            "input",
            "message",
            json!({"user":{"content":[{"type":"text","text":"steer ask"}]},"mode":"steer"}),
        ),
    ]
}

async fn serve_display_history(write: &mut tokio::net::unix::OwnedWriteHalf, request: &Value) {
    let branch = request["params"]["branchId"].as_str().unwrap_or_default();
    let through = request["params"]["through"].as_u64().unwrap_or(11);
    let id = request["id"].clone();
    if branch == "second" {
        match request["params"]["before"].as_u64() {
            None => {
                send(
                    write,
                    json!({"jsonrpc":"2.0","id":id,"result":{
                        "items": child_items(),
                        "through": 14, "nextBefore": 2, "nextAfter": 14, "done": true}}),
                )
                .await;
            }
            Some(2) => {
                send(
                    write,
                    json!({"jsonrpc":"2.0","id":id,"result":{
                        "items": [],
                        "through": 14, "nextBefore": 1, "nextAfter": 14, "done": true}}),
                )
                .await;
            }
            Some(3) => {
                send(
                    write,
                    json!({"jsonrpc":"2.0","id":id,"result":{
                        "items": [
                            item(1, "second-start", "branch", "start", json!({})),
                            item(2, "child-consumed-append", "input", "consumed", json!({"input_id":"append-input"}))],
                        "through": 14, "nextBefore": 1, "nextAfter": 14, "done": true}}),
                )
                .await;
            }
            Some(before) => panic!("unexpected child backfill at {before}: {request}"),
        }
    } else if branch == "main" {
        assert_eq!(through, 11, "the parent is read up to the child's cut");
        send(
            write,
            json!({"jsonrpc":"2.0","id":id,"result":{
                "items": parent_items(),
                "through": 11, "nextBefore": 1, "nextAfter": 11, "done": true}}),
        )
        .await;
    } else {
        panic!("a zero cut segment must not be read: {request}");
    }
}

async fn serve_empty(write: &mut tokio::net::unix::OwnedWriteHalf, method: &str, request: &Value) {
    let branch = request["params"]["branchId"].clone();
    let through = request["params"]["through"].as_u64().unwrap_or(0);
    let id = request["id"].clone();
    let key = match method {
        "session.exec.pending" => "tasks",
        "session.input.pending" => "inputs",
        "session.question.pending" => "batches",
        "session.turn.get" => {
            send(
                write,
                json!({"jsonrpc":"2.0","id":id,"result":{
                    "branchId":branch,"through":through,"turn":null,"output":null}}),
            )
            .await;
            return;
        }
        _ => unreachable!(),
    };
    send(
        write,
        json!({"jsonrpc":"2.0","id":id,"result":{
            "branchId":branch,"through":through,key:[],"next":null}}),
    )
    .await;
}

async fn serve_methods(write: &mut tokio::net::unix::OwnedWriteHalf, request: &Value) {
    let methods: Vec<_> = [
        "session.input.pending",
        "session.question.pending",
        "session.exec.pending",
        "session.turn.get",
    ]
    .into_iter()
    .map(|name| json!({"name":name,"mutating":false}))
    .collect();
    send(
        write,
        json!({"jsonrpc":"2.0","id":request["id"],"result":{"methods":methods}}),
    )
    .await;
}

async fn serve_session(
    read: &mut BufReader<tokio::net::unix::OwnedReadHalf>,
    write: &mut tokio::net::unix::OwnedWriteHalf,
    cwd: &str,
) -> bool {
    while let Some(request) = read_frame(read).await {
        let method = request["method"].as_str().unwrap_or_default().to_owned();
        let branch = request["params"]["branchId"]
            .as_str()
            .unwrap_or("second")
            .to_owned();
        let through = request["params"]["through"].as_u64().unwrap_or(0);
        let id = request["id"].clone();
        match method.as_str() {
            "session.attach" => {
                assert_eq!(request["params"]["expectedCwd"], json!(cwd));
                send(write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":14,"cwd":cwd,"defaultBranch":{"branchId":"second","sequence":14}}})).await;
            }
            "session.branches" => {
                send(write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "defaultBranchId":"second",
                    "branches":[
                        {"branchId":"main","state":"open","head":11},
                        {"branchId":"first","parentBranchId":"main","branchPoint":11,"state":"open","head":2},
                        {"branchId":"second","parentBranchId":"first","branchPoint":0,"state":"open","head":14}]}})).await;
            }
            "session.history.display" => serve_display_history(write, &request).await,
            "session.model.get" => {
                send(
                    write,
                    json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":through}}),
                )
                .await;
            }
            "session.methods" => serve_methods(write, &request).await,
            "session.question.pending" | "session.input.pending" | "session.exec.pending" => {
                serve_empty(write, &method, &request).await;
            }
            "session.turn.get" => serve_empty(write, &method, &request).await,
            "session.detach" => {
                send(write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                return true;
            }
            other => panic!("unexpected {other}: {request}"),
        }
    }
    false
}

#[tokio::test]
async fn a_gateway_load_replays_the_inherited_chain_of_a_twice_edited_line() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        assert!(
            serve_session(&mut read, &mut write, &daemon_cwd).await,
            "the peer detaches"
        );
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
    let (peer, transport) = tokio::io::duplex(64 * 1024);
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
    let root = rutis::Ctx::root().unwrap();
    let mounted = root.plugin(gateway);
    (&mounted).await.unwrap();
    let (read, mut write) = tokio::io::split(peer);
    let mut read = BufReader::new(read);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{"_meta":{"lody":{"subagentEvents":{"version":1}}}}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let mut frames = Vec::new();
    let loaded = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(2) {
            break frame;
        }
        frames.push(frame);
    };
    assert!(loaded["error"].is_null(), "{loaded}");
    assert!(
        loaded["result"]["_meta"].get("dim/history").is_none(),
        "a complete inherited chain needs no omitted-prefix marker: {loaded}"
    );
    assert_eq!(
        update_text(&frames, "user_message_chunk"),
        ["root question", "parent append", "second edit"],
        "the root turn precedes the inherited append and the edit: {frames:?}"
    );
    assert_eq!(
        update_text(&frames, "agent_message_chunk"),
        ["root answer", "second answer"],
        "{frames:?}"
    );
    let compactions = compaction_ids(&frames);
    assert_eq!(compactions.len(), 4, "{compactions:?}");
    assert!(
        compactions.contains(&json!(["compaction", 6]).to_string()),
        "the root keeps its legacy compaction id: {compactions:?}"
    );
    assert!(
        compactions.contains(&json!(["compaction", "second", 6]).to_string()),
        "the child's same-sequence compaction gets its own id: {compactions:?}"
    );
    let subagents: Vec<_> = frames
        .iter()
        .filter(|frame| frame["method"] == json!("_lody/subagents/event"))
        .collect();
    assert_eq!(subagents.len(), 2, "{subagents:?}");
    assert_eq!(
        subagents[0]["params"]["snapshot"]["state"],
        json!("pending")
    );
    assert_eq!(
        subagents[1]["params"]["snapshot"]["state"],
        json!("completed")
    );
    assert_eq!(
        subagents[0]["params"]["snapshot"]["parentToolCallId"],
        json!(["second", "r2", "c1"]).to_string()
    );
    drop(read);
    let _ = write.shutdown().await;
    let _ = tokio::time::timeout(Duration::from_secs(5), finished).await;
    mounted.dispose().await.unwrap();
    root.shutdown().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn a_gateway_load_degrades_when_an_ancestor_read_is_refused() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let (submitted, submit_seen) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        let mut submitted = Some(submitted);
        let mut main_reads = 0;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("second")
                .to_owned();
            let through = request["params"]["through"].as_u64().unwrap_or(14);
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":14,"cwd":daemon_cwd,"defaultBranch":{"branchId":"second","sequence":14}}})).await;
                }
                "session.branches" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                        "defaultBranchId":"second",
                        "branches":[
                            {"branchId":"main","state":"open","head":11},
                            {"branchId":"first","parentBranchId":"main","branchPoint":11,"state":"open","head":2},
                            {"branchId":"second","parentBranchId":"first","branchPoint":0,"state":"open","head":14}]}})).await;
                }
                "session.history.display" => {
                    let branch = request["params"]["branchId"].as_str().unwrap_or_default();
                    if branch == "main" {
                        main_reads += 1;
                        if main_reads == 1 {
                            send(&mut write,json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"History is temporarily unavailable","data":{"appError":"history_unavailable"}}})).await;
                        } else {
                            serve_display_history(&mut write, &request).await;
                        }
                    } else {
                        serve_display_history(&mut write, &request).await;
                    }
                }
                "session.model.get" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":through}})).await;
                }
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending"
                | "session.input.pending"
                | "session.exec.pending"
                | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.submit" => {
                    assert_eq!(request["params"]["branchId"], json!("second"));
                    submitted.take().unwrap().send(()).unwrap();
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"event":{
                        "id":"submitted","sequence":12,"create_at":1,"type":"input","name":"message",
                        "data":{"user":{"content":[{"type":"text","text":"hello"}]},"mode":"queue"}}}})).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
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
    let (peer, transport) = tokio::io::duplex(64 * 1024);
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
    let root = rutis::Ctx::root().unwrap();
    let mounted = root.plugin(gateway);
    (&mounted).await.unwrap();
    let (read, mut write) = tokio::io::split(peer);
    let mut read = BufReader::new(read);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let mut frames = Vec::new();
    let loaded = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(2) {
            break frame;
        }
        frames.push(frame);
    };
    assert!(loaded["error"].is_null(), "{loaded}");
    assert_eq!(
        loaded["result"]["_meta"]["dim/history"],
        json!({"through":25,"before":14,"complete":false}),
        "a refused ancestor read leaves the opening batch for the next page: {loaded}"
    );
    assert_eq!(
        update_text(&frames, "user_message_chunk"),
        ["second edit"],
        "the default line still replays after the ancestor read is refused: {frames:?}"
    );
    assert_eq!(
        update_text(&frames, "agent_message_chunk"),
        ["second answer"],
        "{frames:?}"
    );
    send(&mut write,json!({"jsonrpc":"2.0","id":4,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":14,"through":25}})).await;
    let mut opening_frames = Vec::new();
    let opening = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(4) {
            break frame;
        }
        opening_frames.push(frame);
    };
    assert!(opening["error"].is_null(), "{opening}");
    assert_eq!(
        opening["result"],
        json!({"through":25,"before":12,"complete":false}),
        "the refused opening is retried by paging: {opening}"
    );
    assert_eq!(
        update_text(&opening_frames, "user_message_chunk"),
        ["parent append"],
        "the inherited append arrives once the parent recovers: {opening_frames:?}"
    );
    send(&mut write,json!({"jsonrpc":"2.0","id":5,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":12,"through":25}})).await;
    let mut root_page_frames = Vec::new();
    let root_page = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(5) {
            break frame;
        }
        root_page_frames.push(frame);
    };
    assert_eq!(
        root_page["result"],
        json!({"through":25,"before":null,"complete":true}),
        "paging reaches the chain head after the failure: {root_page}"
    );
    assert_eq!(
        update_text(&root_page_frames, "user_message_chunk"),
        ["root question"]
    );
    assert_eq!(
        update_text(&root_page_frames, "agent_message_chunk"),
        ["root answer"]
    );
    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"sessionId":"session","prompt":[{"type":"text","text":"hello"}]}})).await;
    tokio::time::timeout(Duration::from_secs(5), submit_seen)
        .await
        .unwrap()
        .unwrap();
    drop(read);
    let _ = write.shutdown().await;
    let _ = tokio::time::timeout(Duration::from_secs(5), finished).await;
    mounted.dispose().await.unwrap();
    root.shutdown().await.unwrap();
    server.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gateway_recovery_does_not_read_ancestors() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let (close, close_now) = oneshot::channel();
    let (ancestor_read, ancestor_seen) = oneshot::channel();
    let server = tokio::spawn(async move {
        let mut ancestor_read = Some(ancestor_read);
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, FEATURES)).await;
        let mut close_now = close_now;
        loop {
            tokio::select! {
                _ = &mut close_now => break,
                request = read_frame(&mut read) => {
                    let Some(request) = request else { break };
                    let method = request["method"].as_str().unwrap_or_default().to_owned();
                    let branch = request["params"]["branchId"].as_str().unwrap_or("line-1").to_owned();
                    let through = request["params"]["through"].as_u64().unwrap_or(0);
                    let id = request["id"].clone();
                    match method.as_str() {
                        "session.attach" => {
                            send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":1,"cwd":daemon_cwd,"defaultBranch":{"branchId":"line-1","sequence":1}}})).await;
                        }
                        "session.branches" => {
                            send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                                "defaultBranchId":"line-1",
                                "branches":[
                                    {"branchId":"main","state":"open","head":2},
                                    {"branchId":"line-1","parentBranchId":"main","branchPoint":2,"state":"open","head":1}]}})).await;
                        }
                        "session.history" => {
                            if branch == "main" {
                                send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                                    "events":[
                                        item(1,"old-parent","input","message",json!({"user":{"content":[{"type":"text","text":"old parent message"}]},"mode":"queue"})),
                                        item(2,"old-parent-consumed","input","consumed",json!({"input_id":"old-parent"}))],
                                    "through":2,"nextBefore":1,"nextAfter":2,"done":true}})).await;
                                ancestor_read.take().unwrap().send(()).unwrap();
                            } else {
                                send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"events":[
                                    item(1,"line-one","step","text",json!({"turn_id":"t1","request_id":"r1","delta":"line one"}))],
                                    "through":1,"nextBefore":1,"nextAfter":1,"done":true}})).await;
                            }
                        }
                        "session.model.get" => {
                            send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":through}})).await;
                        }
                        "session.methods" => serve_methods(&mut write, &request).await,
                        "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                            serve_empty(&mut write, &method, &request).await;
                        }
                        "session.detach" => {
                            send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                            break;
                        }
                        other => panic!("unexpected {other}: {request}"),
                    }
                }
            }
        }
        drop(read);
        drop(write);
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, FEATURES)).await;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("line-1")
                .to_owned();
            let through = request["params"]["through"].as_u64().unwrap_or(0);
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":1,"cwd":daemon_cwd,"defaultBranch":{"branchId":"line-1","sequence":1}}})).await;
                }
                "session.branches" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                        "defaultBranchId":"line-1",
                        "branches":[
                            {"branchId":"main","state":"open","head":2},
                            {"branchId":"line-1","parentBranchId":"main","branchPoint":2,"state":"open","head":1}]}})).await;
                }
                "session.history" => {
                    if branch == "main" {
                        panic!("recovery read an ancestor: {request}");
                    } else {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"events":[
                            item(1,"line-one","step","text",json!({"turn_id":"t1","request_id":"r1","delta":"line one"}))],
                            "through":1,"nextBefore":1,"nextAfter":1,"done":true}})).await;
                    }
                }
                "session.model.get" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":through}})).await;
                }
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                    send(&mut write,json!({"jsonrpc":"2.0","method":"session.event","params":{
                        "sessionId":"session","branchId":"line-1",
                        "event": item(2,"live-after-recovery","step","text",json!({"turn_id":"t3","request_id":"r3","delta":"live after recovery"}))}})).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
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
    let (peer, transport) = tokio::io::duplex(64 * 1024);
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
    let root = rutis::Ctx::root().unwrap();
    let mounted = root.plugin(gateway);
    (&mounted).await.unwrap();
    let (read, mut write) = tokio::io::split(peer);
    let mut read = BufReader::new(read);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let loaded = reply(&mut read, 2).await;
    assert!(loaded["error"].is_null(), "{loaded}");
    close.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), ancestor_seen)
        .await
        .unwrap()
        .unwrap();
    let mut frames = Vec::new();
    let mut live = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !live {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !remaining.is_zero(),
            "no live frame after recovery: {frames:?}"
        );
        let Some(frame) = tokio::time::timeout(remaining, read_frame(&mut read))
            .await
            .unwrap()
        else {
            panic!("the peer closed before recovery finished: {frames:?}");
        };
        live = frame["params"]["update"]["sessionUpdate"] == json!("agent_message_chunk")
            && frame["params"]["update"]["content"]["text"] == json!("live after recovery");
        frames.push(frame);
    }
    assert!(
        update_text(&frames, "user_message_chunk").is_empty(),
        "recovered ancestors feed state only, never the live stream: {frames:?}"
    );
    assert!(
        frames.iter().all(|frame| {
            frame["params"]["update"]["content"]["text"] != json!("old parent message")
        }),
        "the ancestor message is not replayed on reconnect: {frames:?}"
    );
    drop(read);
    let _ = write.shutdown().await;
    let _ = tokio::time::timeout(Duration::from_secs(5), finished).await;
    mounted.dispose().await.unwrap();
    root.shutdown().await.unwrap();
    server.await.unwrap();
}

async fn start_gateway(
    endpoint: std::path::PathBuf,
) -> (tokio::io::DuplexStream, oneshot::Sender<()>) {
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
    let (peer, transport) = tokio::io::duplex(64 * 1024);
    let (reader, writer) = tokio::io::split(transport);
    let (gateway, _finished) = AcpGateway::new(
        client,
        Io {
            reader: Box::new(reader),
            writer: Box::new(writer),
        },
        None,
        env!("CARGO_PKG_VERSION").to_owned(),
    );
    let root = rutis::Ctx::root().unwrap();
    let mounted = root.plugin(gateway);
    (&mounted).await.unwrap();
    let (stop, stopped) = oneshot::channel();
    tokio::spawn(async move {
        let _ = stopped.await;
        let _ = mounted.dispose().await;
        let _ = root.shutdown().await;
    });
    (peer, stop)
}

fn root_items(through: u64) -> Vec<Value> {
    let mut items = vec![
        item(
            1,
            "root-input",
            "input",
            "message",
            json!({"user":{"content":[{"type":"text","text":"root question"}]},"mode":"queue"}),
        ),
        item(
            2,
            "root-consumed",
            "input",
            "consumed",
            json!({"input_id":"root-input"}),
        ),
        item(
            3,
            "root-text",
            "step",
            "text",
            json!({"turn_id":"t1","request_id":"r1","delta":"root answer"}),
        ),
    ];
    for sequence in 4..=through {
        items.push(item(
            sequence,
            &format!("root-noop-{sequence}"),
            "noop",
            "noop",
            json!({}),
        ));
    }
    items
}

fn moved_child_items() -> Vec<Value> {
    vec![
        item(
            2,
            "child-question",
            "input",
            "message",
            json!({"user":{"content":[{"type":"text","text":"child question"}]},"mode":"queue"}),
        ),
        item(
            3,
            "child-consumed",
            "input",
            "consumed",
            json!({"input_id":"child-question"}),
        ),
        item(
            4,
            "child-answer",
            "step",
            "text",
            json!({"turn_id":"t2","request_id":"r2","delta":"child answer"}),
        ),
        item(
            12,
            "child-follow",
            "input",
            "message",
            json!({"user":{"content":[{"type":"text","text":"child follow-up"}]},"mode":"queue"}),
        ),
        item(
            13,
            "child-follow-consumed",
            "input",
            "consumed",
            json!({"input_id":"child-follow"}),
        ),
        item(
            14,
            "child-follow-answer",
            "step",
            "text",
            json!({"turn_id":"t3","request_id":"r3","delta":"child follow-up answer"}),
        ),
    ]
}

async fn serve_root_load(
    read: &mut BufReader<tokio::net::unix::OwnedReadHalf>,
    write: &mut tokio::net::unix::OwnedWriteHalf,
    cwd: &str,
    close: oneshot::Receiver<()>,
) {
    let mut close = close;
    loop {
        tokio::select! {
            _ = &mut close => return,
            request = read_frame(read) => {
                let Some(request) = request else { return };
                let method = request["method"].as_str().unwrap_or_default().to_owned();
                let branch = request["params"]["branchId"].as_str().unwrap_or("main").to_owned();
                let through = request["params"]["through"].as_u64().unwrap_or(10);
                let id = request["id"].clone();
                match method.as_str() {
                    "session.attach" => send(write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":10,"cwd":cwd,"defaultBranch":{"branchId":"main","sequence":10}}})).await,
                    "session.branches" => send(write,json!({"jsonrpc":"2.0","id":id,"result":{"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":10}]}})).await,
                    "session.history" => send(write,json!({"jsonrpc":"2.0","id":id,"result":{"events":root_items(10),"through":10,"nextBefore":1,"nextAfter":10}})).await,
                    "session.model.get" => send(write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":through}})).await,
                    "session.methods" => serve_methods(write, &request).await,
                    "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => serve_empty(write, &method, &request).await,
                    "session.detach" => {
                        send(write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                        return;
                    }
                    other => panic!("unexpected {other}: {request}"),
                }
            }
        }
    }
}

async fn serve_moved_recovery(
    read: &mut BufReader<tokio::net::unix::OwnedReadHalf>,
    write: &mut tokio::net::unix::OwnedWriteHalf,
    cwd: &str,
    items: Vec<Value>,
    through: u64,
    parent_cut: u64,
) -> bool {
    while let Some(request) = read_frame(read).await {
        let method = request["method"].as_str().unwrap_or_default().to_owned();
        let branch = request["params"]["branchId"]
            .as_str()
            .unwrap_or("child")
            .to_owned();
        let id = request["id"].clone();
        match method.as_str() {
            "session.attach" => send(write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":through,"cwd":cwd,"defaultBranch":{"branchId":"child","sequence":through}}})).await,
            "session.branches" => send(write,json!({"jsonrpc":"2.0","id":id,"result":{
                "defaultBranchId":"child",
                "branches":[
                    {"branchId":"main","state":"open","head":parent_cut},
                    {"branchId":"child","parentBranchId":"main","branchPoint":parent_cut,"state":"open","head":through}]}})).await,
            "session.history" => {
                if branch == "main" {
                    send(write,json!({"jsonrpc":"2.0","id":id,"result":{
                        "events":root_items(parent_cut),"through":parent_cut,"nextBefore":1,"nextAfter":parent_cut}})).await;
                } else {
                    send(write,json!({"jsonrpc":"2.0","id":id,"result":{
                        "events":items,"through":through,"nextBefore":1,"nextAfter":through}})).await;
                }
            }
            "session.model.get" => send(write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":through}})).await,
            "session.methods" => serve_methods(write, &request).await,
            "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                serve_empty(write, &method, &request).await;
            }
            "session.detach" => {
                send(write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                return true;
            }
            other => panic!("unexpected {other}: {request}"),
        }
    }
    false
}

async fn load_and_close(
    read: &mut BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
    write: &mut tokio::io::WriteHalf<tokio::io::DuplexStream>,
    cwd: &str,
) {
    send(write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(read, 1).await["error"].is_null());
    send(write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    assert!(reply(read, 2).await["error"].is_null());
}

async fn recovered_frames(
    read: &mut BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
) -> Vec<Value> {
    let mut frames = Vec::new();
    loop {
        let frame = frame(read).await;
        let done = frame["params"]["update"]["sessionUpdate"] == json!("config_option_update")
            && frame["params"]["update"]["_meta"]["dim/history"]["replace"] == json!(true);
        frames.push(frame);
        if done {
            return frames;
        }
    }
}

#[tokio::test]
async fn a_gateway_recovery_replays_a_moved_defaults_events_above_the_ancestor_watermark() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let (close, close_now) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, FEATURES)).await;
        serve_root_load(&mut read, &mut write, &daemon_cwd, close_now).await;
        drop(read);
        drop(write);
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, FEATURES)).await;
        assert!(
            serve_moved_recovery(
                &mut read,
                &mut write,
                &daemon_cwd,
                moved_child_items(),
                14,
                16
            )
            .await,
            "the peer detaches"
        );
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    load_and_close(&mut read, &mut write, &cwd).await;
    close.send(()).unwrap();
    let frames = recovered_frames(&mut read).await;
    assert_eq!(
        update_text(&frames, "user_message_chunk"),
        ["child question", "child follow-up"],
        "the moved default's events must survive the ancestor watermark: {frames:?}"
    );
    assert_eq!(
        update_text(&frames, "agent_message_chunk"),
        ["child answer", "child follow-up answer"],
        "the answers appear exactly once: {frames:?}"
    );
    assert_eq!(
        frames.last().unwrap()["params"]["update"]["_meta"]["dim/history"],
        json!({"through":30,"before":17,"complete":false,"replace":true}),
        "a moved default inherits ancestors the client never saw: {frames:?}"
    );
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn a_gateway_recovery_replays_an_unchanged_defaults_new_events_once() {
    fn new_items() -> Vec<Value> {
        vec![
            item(
                11,
                "new-question",
                "input",
                "message",
                json!({"user":{"content":[{"type":"text","text":"new question"}]},"mode":"queue"}),
            ),
            item(
                12,
                "new-consumed",
                "input",
                "consumed",
                json!({"input_id":"new-question"}),
            ),
            item(
                13,
                "new-answer",
                "step",
                "text",
                json!({"turn_id":"t4","request_id":"r4","delta":"new answer"}),
            ),
            item(14, "new-noop", "noop", "noop", json!({})),
            item(15, "new-noop-2", "noop", "noop", json!({})),
        ]
    }
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let (close, close_now) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, FEATURES)).await;
        serve_root_load(&mut read, &mut write, &daemon_cwd, close_now).await;
        drop(read);
        drop(write);
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, FEATURES)).await;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("main")
                .to_owned();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":15,"cwd":daemon_cwd,"defaultBranch":{"branchId":"main","sequence":15}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":15}]}})).await,
                "session.history" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"events":new_items(),"through":15,"nextBefore":10,"nextAfter":15}})).await,
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":15}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    load_and_close(&mut read, &mut write, &cwd).await;
    close.send(()).unwrap();
    let frames = recovered_frames(&mut read).await;
    assert_eq!(
        update_text(&frames, "user_message_chunk"),
        ["new question"],
        "a new event above the previous watermark appears exactly once: {frames:?}"
    );
    assert_eq!(
        update_text(&frames, "agent_message_chunk"),
        ["new answer"],
        "{frames:?}"
    );
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

async fn read_frame_long(reader: &mut (impl AsyncBufReadExt + Unpin)) -> Option<Value> {
    let mut line = String::new();
    let read = tokio::time::timeout(Duration::from_secs(20), reader.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    (read > 0).then(|| serde_json::from_str(&line).unwrap())
}

async fn reply_long(reader: &mut (impl AsyncBufReadExt + Unpin), id: u64) -> Value {
    loop {
        let frame = read_frame_long(reader).await.expect("the peer stays open");
        if frame["id"] == json!(id) {
            return frame;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_gateway_load_opens_when_the_ancestor_read_stalls() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, FEATURES)).await;
        let mut main_reads = 0;
        while let Some(request) = read_frame_long(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("child")
                .to_owned();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":5,"cwd":daemon_cwd,"defaultBranch":{"branchId":"child","sequence":5}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "defaultBranchId":"child",
                    "branches":[
                        {"branchId":"main","state":"open","head":8},
                        {"branchId":"child","parentBranchId":"main","branchPoint":8,"state":"open","head":5}]}})).await,
                "session.history" => {
                    if branch == "main" {
                        main_reads += 1;
                        if main_reads == 1 {
                            continue;
                        }
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "events":[
                                item(1,"parent-input","input","message",json!({"user":{"content":[{"type":"text","text":"parent question"}]},"mode":"queue"})),
                                item(2,"parent-consumed","input","consumed",json!({"input_id":"parent-input"})),
                                item(3,"parent-answer","step","text",json!({"turn_id":"t0","request_id":"r0","delta":"parent answer"}))],
                            "through":8,"nextBefore":1,"nextAfter":8}})).await;
                        continue;
                    }
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                        "events":[
                            item(1,"slow-input","input","message",json!({"user":{"content":[{"type":"text","text":"slow question"}]},"mode":"queue"})),
                            item(2,"slow-consumed","input","consumed",json!({"input_id":"slow-input"})),
                            item(3,"slow-answer","step","text",json!({"turn_id":"t-slow","request_id":"r-slow","delta":"slow answer"})),
                            item(4,"slow-noop","noop","noop",json!({})),
                            item(5,"slow-noop-2","noop","noop",json!({}))],
                        "through":5,"nextBefore":1,"nextAfter":5}})).await;
                }
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":5}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.submit" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"event":item(6,"prompt-input","input","message",json!({"user":{"content":[{"type":"text","text":"prompt"}]},"mode":"queue"}))}})).await;
                    for fact in [
                        item(7,"prompt-turn","turn","start",json!({"turn_id":"t-prompt"})),
                        item(8,"prompt-consumed","input","consumed",json!({"input_id":"prompt-input"})),
                        item(9,"prompt-text","step","text",json!({"turn_id":"t-prompt","request_id":"r-prompt","delta":"prompt answer"})),
                        item(10,"prompt-end","turn","end",json!({"turn_id":"t-prompt","status":"completed","reason":"end_turn"})),
                    ] {
                        send(&mut write,json!({"jsonrpc":"2.0","method":"session.event","params":{"sessionId":"session","branchId":"child","event":fact}})).await;
                    }
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply_long(&mut read, 1).await["error"].is_null());
    let started = tokio::time::Instant::now();
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let mut frames = Vec::new();
    let loaded = loop {
        let frame = read_frame_long(&mut read)
            .await
            .expect("the peer stays open");
        if frame["id"] == json!(2) {
            break frame;
        }
        frames.push(frame);
    };
    assert!(loaded["error"].is_null(), "{loaded}");
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_secs(5) && waited < Duration::from_secs(10),
        "the ancestor read stops after five seconds: {waited:?}"
    );
    assert_eq!(
        loaded["result"]["_meta"]["dim/history"],
        json!({"through":13,"before":9,"complete":false}),
        "a stalled ancestor read leaves a cursor at the parent's top: {loaded}"
    );
    assert_eq!(update_text(&frames, "agent_message_chunk"), ["slow answer"]);
    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"sessionId":"session","prompt":[{"type":"text","text":"hello"}]}})).await;
    let mut prompt_frames = Vec::new();
    let answered = loop {
        let frame = read_frame_long(&mut read)
            .await
            .expect("the peer stays open");
        if frame["id"] == json!(3) {
            break frame;
        }
        prompt_frames.push(frame);
    };
    assert!(answered["error"].is_null(), "{answered}");
    assert_eq!(
        answered["result"]["stopReason"],
        json!("end_turn"),
        "the session still answers after the ancestor timeout: {answered}"
    );
    assert_eq!(
        update_text(&prompt_frames, "agent_message_chunk"),
        ["prompt answer"]
    );
    send(&mut write,json!({"jsonrpc":"2.0","id":4,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":9,"through":13}})).await;
    let mut parent_frames = Vec::new();
    let parent = loop {
        let frame = read_frame_long(&mut read)
            .await
            .expect("the peer stays open");
        if frame["id"] == json!(4) {
            break frame;
        }
        parent_frames.push(frame);
    };
    assert!(parent["error"].is_null(), "{parent}");
    assert_eq!(
        parent["result"],
        json!({"through":13,"before":null,"complete":true}),
        "paging continues past the timed-out ancestor: {parent}"
    );
    assert_eq!(
        update_text(&parent_frames, "user_message_chunk"),
        ["parent question"]
    );
    assert_eq!(
        update_text(&parent_frames, "agent_message_chunk"),
        ["parent answer"]
    );
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

async fn serve_root_display(
    read: &mut BufReader<tokio::net::unix::OwnedReadHalf>,
    write: &mut tokio::net::unix::OwnedWriteHalf,
    cwd: &str,
    close: oneshot::Receiver<()>,
) {
    let mut close = close;
    loop {
        tokio::select! {
            _ = &mut close => return,
            request = read_frame(read) => {
                let Some(request) = request else { return };
                let method = request["method"].as_str().unwrap_or_default().to_owned();
                let branch = request["params"]["branchId"].as_str().unwrap_or("main").to_owned();
                let through = request["params"]["through"].as_u64().unwrap_or(5);
                let id = request["id"].clone();
                match method.as_str() {
                    "session.attach" => send(write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":5,"cwd":cwd,"defaultBranch":{"branchId":"main","sequence":5}}})).await,
                    "session.branches" => send(write,json!({"jsonrpc":"2.0","id":id,"result":{"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":5}]}})).await,
                    "session.history.display" => send(write,json!({"jsonrpc":"2.0","id":id,"result":{
                        "items":[item(3,"root-answer","step","text",json!({"turn_id":"t1","request_id":"r1","delta":"root answer"}))],
                        "through":5,"nextBefore":2,"nextAfter":5,"done":true}})).await,
                    "session.model.get" => send(write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":through}})).await,
                    "session.methods" => serve_methods(write, &request).await,
                    "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => serve_empty(write, &method, &request).await,
                    "session.detach" => {
                        send(write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                        return;
                    }
                    other => panic!("unexpected {other}: {request}"),
                }
            }
        }
    }
}

#[tokio::test]
async fn a_gateway_root_default_keeps_the_main_history_cursor() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let (close, close_now) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        serve_root_display(&mut read, &mut write, &daemon_cwd, close_now).await;
        drop(read);
        drop(write);
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("main")
                .to_owned();
            let through = request["params"]["through"].as_u64().unwrap_or(5);
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":5,"cwd":daemon_cwd,"defaultBranch":{"branchId":"main","sequence":5}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":5}]}})).await,
                "session.history.display" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "items":[item(3,"root-answer","step","text",json!({"turn_id":"t1","request_id":"r1","delta":"root answer"}))],
                    "through":5,"nextBefore":2,"nextAfter":5,"done":true}})).await,
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":through}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let loaded = reply(&mut read, 2).await;
    assert_eq!(
        loaded["result"]["_meta"]["dim/history"],
        json!({"through":5,"before":2,"complete":false}),
        "a root default keeps the cursor main returns: {loaded}"
    );
    close.send(()).unwrap();
    let frames = recovered_frames(&mut read).await;
    let config = frames
        .last()
        .expect("the recovery ends with a config update");
    assert_eq!(
        config["params"]["update"]["_meta"]["dim/history"],
        json!({"through":5,"before":2,"complete":false,"replace":true}),
        "the reconnected root default keeps the same cursor: {config}"
    );
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn a_gateway_load_treats_a_zero_cut_root_as_complete() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, FEATURES)).await;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("empty")
                .to_owned();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":3,"cwd":daemon_cwd,"defaultBranch":{"branchId":"empty","sequence":3}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "defaultBranchId":"empty",
                    "branches":[
                        {"branchId":"main","state":"open","head":0},
                        {"branchId":"empty","parentBranchId":"main","branchPoint":0,"state":"open","head":3}]}})).await,
                "session.history" => {
                    assert_eq!(branch, "empty", "a zero-cut root has nothing to read: {request}");
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"events":[],"through":3,"nextBefore":1,"nextAfter":3}})).await;
                }
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":3}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let loaded = reply(&mut read, 2).await;
    assert!(loaded["error"].is_null(), "{loaded}");
    assert!(
        loaded["result"]["_meta"].get("dim/history").is_none(),
        "a child cut at the root's zero position has no omitted prefix: {loaded}"
    );
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

fn unpaired_parent_items() -> Vec<Value> {
    vec![
        item(
            1,
            "p-input",
            "input",
            "message",
            json!({"user":{"content":[{"type":"text","text":"root question"}]},"mode":"queue"}),
        ),
        item(
            2,
            "p-consumed",
            "input",
            "consumed",
            json!({"input_id":"p-input"}),
        ),
        item(
            3,
            "orphan-start",
            "exec",
            "started",
            json!({"turn_id":"t1","request_id":"r1","call_id":"c-orphan","task_id":"orphan","description":"orphan command","output_path":"/tmp/orphan"}),
        ),
        item(
            4,
            "paired-start",
            "exec",
            "started",
            json!({"turn_id":"t1","request_id":"r1","call_id":"c-paired","task_id":"paired","description":"paired command","output_path":"/tmp/paired"}),
        ),
        item(
            5,
            "paired-end",
            "exec",
            "ended",
            json!({"task_id":"paired","status":"completed","result":{"content":"done"}}),
        ),
        item(
            6,
            "orphan-request",
            "collaboration",
            "request",
            json!({"turn_id":"t1","request_id":"r1","call_id":"k-orphan","target":{"kind":"member","agent_id":"member","session_id":"member-session"},"prompt":"orphan delegate"}),
        ),
        item(
            7,
            "paired-request",
            "collaboration",
            "request",
            json!({"turn_id":"t1","request_id":"r1","call_id":"k-paired","target":{"kind":"member","agent_id":"member","session_id":"member-session"},"prompt":"paired delegate"}),
        ),
        item(
            8,
            "paired-result",
            "collaboration",
            "result",
            json!({"request_event_id":"paired-request","agent_id":"member","session_id":"member-session","text":"done","status":"completed"}),
        ),
        item(
            9,
            "orphan-compaction",
            "context",
            "compaction-start",
            json!({"through":8,"trigger":"manual","strategy":"summary"}),
        ),
        item(
            10,
            "paired-compaction",
            "context",
            "compaction-start",
            json!({"through":8,"trigger":"manual","strategy":"summary"}),
        ),
        item(
            11,
            "paired-compaction-end",
            "context",
            "compaction",
            json!({"through":10,"start":10,"status":"cancelled","reason":"stopped"}),
        ),
        item(
            12,
            "p-answer",
            "step",
            "text",
            json!({"turn_id":"t1","request_id":"r1","delta":"root answer"}),
        ),
    ]
}

#[tokio::test]
async fn a_gateway_load_does_not_announce_ancestor_work_that_ended_after_the_cut() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("child")
                .to_owned();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":15,"cwd":daemon_cwd,"defaultBranch":{"branchId":"child","sequence":15}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "defaultBranchId":"child",
                    "branches":[
                        {"branchId":"main","state":"open","head":12},
                        {"branchId":"child","parentBranchId":"main","branchPoint":12,"state":"open","head":15}]}})).await,
                "session.history.display" => {
                    if branch == "main" {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "items":unpaired_parent_items(),"through":12,"nextBefore":1,"nextAfter":12,"done":true}})).await;
                    } else {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "items":[
                                item(13,"child-input","input","message",json!({"user":{"content":[{"type":"text","text":"child question"}]},"mode":"queue"})),
                                item(14,"child-consumed","input","consumed",json!({"input_id":"child-input"})),
                                item(15,"child-answer","step","text",json!({"turn_id":"t2","request_id":"r2","delta":"child answer"}))],
                            "through":15,"nextBefore":13,"nextAfter":15,"done":true}})).await;
                    }
                }
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":15}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{"_meta":{"lody":{"subagentEvents":{"version":1}}}}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let mut frames = Vec::new();
    let loaded = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(2) {
            break frame;
        }
        frames.push(frame);
    };
    assert!(loaded["error"].is_null(), "{loaded}");
    let tool_ids: Vec<_> = frames
        .iter()
        .filter_map(|frame| frame["params"]["update"]["toolCallId"].as_str())
        .collect();
    assert!(
        !tool_ids.contains(&"[\"background\",\"orphan\"]"),
        "a command that ended after the cut must not stay in progress: {tool_ids:?}"
    );
    assert!(tool_ids.contains(&"[\"background\",\"paired\"]"));
    assert!(
        frames.iter().any(|frame| {
            frame["params"]["update"]["toolCallId"] == json!("[\"background\",\"paired\"]")
                && frame["params"]["update"]["status"] == json!("completed")
        }),
        "a command that ended before the cut still completes"
    );
    assert!(
        !tool_ids.contains(&"[\"compaction\",9]"),
        "a compaction that ended after the cut must not stay in progress: {tool_ids:?}"
    );
    assert!(tool_ids.contains(&"[\"compaction\",10]"));
    let runs: Vec<_> = frames
        .iter()
        .filter(|frame| frame["method"] == json!("_lody/subagents/event"))
        .collect();
    assert!(
        !runs.iter().any(|frame| {
            frame["params"]["runId"]
                .as_str()
                .unwrap_or_default()
                .contains("orphan-request")
        }),
        "a delegation that ended after the cut must not stay pending: {runs:?}"
    );
    assert_eq!(
        runs.iter()
            .filter(|frame| {
                frame["params"]["runId"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("paired-request")
            })
            .count(),
        2,
        "a delegation completed before the cut keeps both snapshots: {runs:?}"
    );
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

async fn serve_child_prefixed(
    read: &mut BufReader<tokio::net::unix::OwnedReadHalf>,
    write: &mut tokio::net::unix::OwnedWriteHalf,
    cwd: &str,
    refuse_parent: bool,
    close: Option<oneshot::Receiver<()>>,
) -> bool {
    let mut refuse_parent = refuse_parent;
    let mut close = close;
    loop {
        let closed = async {
            match &mut close {
                Some(close) => {
                    let _ = close.await;
                }
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            _ = closed => return true,
            request = read_frame(read) => {
                let Some(request) = request else { return true };
                let method = request["method"].as_str().unwrap_or_default().to_owned();
                let branch = request["params"]["branchId"].as_str().unwrap_or("second").to_owned();
                let id = request["id"].clone();
                match method.as_str() {
                    "session.attach" => send(write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":14,"cwd":cwd,"defaultBranch":{"branchId":"second","sequence":14}}})).await,
                    "session.branches" => send(write,json!({"jsonrpc":"2.0","id":id,"result":{
                        "defaultBranchId":"second",
                        "branches":[
                            {"branchId":"main","state":"open","head":11},
                            {"branchId":"second","parentBranchId":"main","branchPoint":11,"state":"open","head":14}]}})).await,
                    "session.history.display" => {
                        if branch == "main" {
                            if refuse_parent {
                                refuse_parent = false;
                                send(write,json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"History is temporarily unavailable","data":{"appError":"history_unavailable"}}})).await;
                            } else {
                                send(write,json!({"jsonrpc":"2.0","id":id,"result":{
                                    "items":root_items(4),"through":11,"nextBefore":1,"nextAfter":11,"done":true}})).await;
                            }
                        } else {
                            send(write,json!({"jsonrpc":"2.0","id":id,"result":{
                                "items":[
                                    item(2,"second-input","input","message",json!({"user":{"content":[{"type":"text","text":"second question"}]},"mode":"queue"})),
                                    item(3,"second-consumed","input","consumed",json!({"input_id":"second-input"})),
                                    item(4,"second-answer","step","text",json!({"turn_id":"t2","request_id":"r2","delta":"second answer"}))],
                                "through":14,"nextBefore":2,"nextAfter":14,"done":true}})).await;
                        }
                    }
                    "session.model.get" => send(write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":14}})).await,
                    "session.methods" => serve_methods(write, &request).await,
                    "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                        serve_empty(write, &method, &request).await;
                    }
                    "session.detach" => {
                        send(write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                        return true;
                    }
                    other => panic!("unexpected {other}: {request}"),
                }
            }
        }
    }
}

async fn recovery_reports(cwd: String, load_refused: bool, reconnect_refused: bool) -> Value {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let (close, close_now) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        let mut features = DISPLAY_FEATURES.to_vec();
        features.push("mcp.temporary.capabilities");
        send(&mut write, hello_reply(&hello, &features)).await;
        serve_child_prefixed(
            &mut read,
            &mut write,
            &daemon_cwd,
            load_refused,
            Some(close_now),
        )
        .await;
        drop(read);
        drop(write);
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        serve_child_prefixed(&mut read, &mut write, &daemon_cwd, reconnect_refused, None).await;
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let loaded = reply(&mut read, 2).await;
    assert!(loaded["error"].is_null(), "{loaded}");
    if load_refused {
        assert_eq!(
            loaded["result"]["_meta"]["dim/history"],
            json!({"through":25,"before":12,"complete":false})
        );
    } else {
        assert!(loaded["result"]["_meta"].get("dim/history").is_none());
    }
    if load_refused {
        send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"session/resume","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
        let resumed = reply(&mut read, 3).await;
        assert!(resumed["error"].is_null(), "{resumed}");
        assert_eq!(
            resumed["result"]["_meta"]["dim/history"],
            json!({"through":25,"before":12,"complete":false}),
            "a resume that does not replay keeps the delivered omission: {resumed}"
        );
    }
    close.send(()).unwrap();
    let frames = recovered_frames(&mut read).await;
    let config = frames.last().unwrap().clone();
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
    config["params"]["update"]["_meta"]["dim/history"].clone()
}

#[tokio::test]
async fn a_gateway_recovery_keeps_an_omitted_prefix_after_a_complete_ancestor_read() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let cwd = home.path().to_str().unwrap().to_owned();
    let meta = recovery_reports(cwd, true, false).await;
    assert_eq!(
        meta,
        json!({"through":25,"before":12,"complete":false,"replace":true}),
        "the client still misses the prefix even though this read succeeded"
    );
}

#[tokio::test]
async fn a_gateway_recovery_keeps_a_complete_prefix_after_a_refused_ancestor_read() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let cwd = home.path().to_str().unwrap().to_owned();
    let meta = recovery_reports(cwd, false, true).await;
    assert_eq!(
        meta,
        json!({"through":25,"before":null,"complete":true,"replace":true}),
        "a failed reconnect read does not retract history the client already has"
    );
}

fn delegation_parent_items() -> Vec<Value> {
    vec![
        item(
            1,
            "busy-request",
            "collaboration",
            "request",
            json!({"turn_id":"t1","request_id":"r1","call_id":"c-busy","target":{"kind":"member","agent_id":"member","session_id":"member-session"},"prompt":"busy delegate"}),
        ),
        item(
            2,
            "busy-delivered",
            "collaboration",
            "delivered",
            json!({"op_event_id":"busy-request","status":"error","error":"busy"}),
        ),
        item(
            3,
            "open-request",
            "collaboration",
            "request",
            json!({"turn_id":"t1","request_id":"r1","call_id":"c-open","target":{"kind":"member","agent_id":"member","session_id":"member-session"},"prompt":"open delegate"}),
        ),
        item(
            4,
            "open-delivered",
            "collaboration",
            "delivered",
            json!({"op_event_id":"open-request","status":"ok","agent_id":"member","session_id":"member-session"}),
        ),
        item(
            5,
            "done-request",
            "collaboration",
            "request",
            json!({"turn_id":"t1","request_id":"r1","call_id":"c-done","target":{"kind":"member","agent_id":"member","session_id":"member-session"},"prompt":"done delegate"}),
        ),
        item(
            6,
            "done-delivered",
            "collaboration",
            "delivered",
            json!({"op_event_id":"done-request","status":"ok","agent_id":"member","session_id":"member-session"}),
        ),
        item(
            7,
            "done-result",
            "collaboration",
            "result",
            json!({"request_event_id":"done-request","agent_id":"member","session_id":"member-session","text":"done","status":"completed"}),
        ),
    ]
}

#[tokio::test]
async fn a_gateway_load_keeps_a_failed_delegation_and_drops_an_unfinished_one() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("second")
                .to_owned();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":15,"cwd":daemon_cwd,"defaultBranch":{"branchId":"second","sequence":15}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "defaultBranchId":"second",
                    "branches":[
                        {"branchId":"main","state":"open","head":12},
                        {"branchId":"second","parentBranchId":"main","branchPoint":12,"state":"open","head":15}]}})).await,
                "session.history.display" => {
                    if branch == "main" {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "items":delegation_parent_items(),"through":12,"nextBefore":1,"nextAfter":12,"done":true}})).await;
                    } else {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "items":[
                                item(13,"second-input","input","message",json!({"user":{"content":[{"type":"text","text":"second question"}]},"mode":"queue"})),
                                item(14,"second-consumed","input","consumed",json!({"input_id":"second-input"})),
                                item(15,"second-answer","step","text",json!({"turn_id":"t2","request_id":"r2","delta":"second answer"}))],
                            "through":15,"nextBefore":13,"nextAfter":15,"done":true}})).await;
                    }
                }
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":15}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{"_meta":{"lody":{"subagentEvents":{"version":1}}}}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let mut frames = Vec::new();
    let loaded = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(2) {
            break frame;
        }
        frames.push(frame);
    };
    assert!(loaded["error"].is_null(), "{loaded}");
    let states = |run: &str| -> Vec<String> {
        frames
            .iter()
            .filter(|frame| frame["method"] == json!("_lody/subagents/event"))
            .filter(|frame| {
                frame["params"]["runId"]
                    .as_str()
                    .unwrap_or_default()
                    .contains(run)
            })
            .map(|frame| {
                frame["params"]["snapshot"]["state"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect()
    };
    assert_eq!(
        states("busy-request"),
        ["pending", "failed"],
        "a failed delivery is the delegation's terminal: {frames:?}"
    );
    assert_eq!(
        states("open-request"),
        Vec::<String>::new(),
        "a delivered but unfinished delegation stays out of the prefix: {frames:?}"
    );
    assert_eq!(
        states("done-request"),
        ["pending", "running", "completed"],
        "a delegation with a result keeps its full history: {frames:?}"
    );
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn a_gateway_reload_does_not_reannounce_an_unfinished_ancestor_run() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let server = tokio::spawn(async move {
        let root_page = vec![
            item(
                1,
                "open-request",
                "collaboration",
                "request",
                json!({"turn_id":"t1","request_id":"r1","call_id":"c-open","target":{"kind":"member","agent_id":"member","session_id":"member-session"},"prompt":"open delegate"}),
            ),
            item(
                2,
                "open-delivered",
                "collaboration",
                "delivered",
                json!({"op_event_id":"open-request","status":"ok","agent_id":"member","session_id":"member-session"}),
            ),
            item(
                3,
                "root-input",
                "input",
                "message",
                json!({"user":{"content":[{"type":"text","text":"root question"}]},"mode":"queue"}),
            ),
            item(
                4,
                "root-consumed",
                "input",
                "consumed",
                json!({"input_id":"root-input"}),
            ),
        ];
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        let mut attached = 0;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("main")
                .to_owned();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => {
                    attached += 1;
                    if attached == 1 {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":12,"cwd":daemon_cwd,"defaultBranch":{"branchId":"main","sequence":12}}})).await;
                    } else {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":15,"cwd":daemon_cwd,"defaultBranch":{"branchId":"child","sequence":15}}})).await;
                    }
                }
                "session.branches" => {
                    if attached == 1 {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":12}]}})).await;
                    } else {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "defaultBranchId":"child",
                            "branches":[
                                {"branchId":"main","state":"open","head":12},
                                {"branchId":"child","parentBranchId":"main","branchPoint":12,"state":"open","head":15}]}})).await;
                    }
                }
                "session.history.display" => {
                    if branch == "main" {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "items":root_page,"through":12,"nextBefore":1,"nextAfter":12,"done":true}})).await;
                    } else {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "items":[
                                item(13,"child-input","input","message",json!({"user":{"content":[{"type":"text","text":"child question"}]},"mode":"queue"})),
                                item(14,"child-consumed","input","consumed",json!({"input_id":"child-input"})),
                                item(15,"child-answer","step","text",json!({"turn_id":"t2","request_id":"r2","delta":"child answer"}))],
                            "through":15,"nextBefore":13,"nextAfter":15,"done":true}})).await;
                    }
                }
                "session.model.get" => {
                    send(
                        &mut write,
                        json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":15}}),
                    )
                    .await
                }
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending"
                | "session.input.pending"
                | "session.exec.pending"
                | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{"_meta":{"lody":{"subagentEvents":{"version":1}}}}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let mut seen = false;
    loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(2) {
            assert!(frame["error"].is_null(), "{frame}");
            break;
        }
        seen |= frame["method"] == json!("_lody/subagents/event")
            && frame["params"]["snapshot"]["state"] == json!("running")
            && frame["params"]["runId"]
                .as_str()
                .unwrap_or_default()
                .contains("open-request");
    }
    assert!(seen, "the first load observes the running delegation");
    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let mut frames = Vec::new();
    let reloaded = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(3) {
            break frame;
        }
        frames.push(frame);
    };
    assert!(reloaded["error"].is_null(), "{reloaded}");
    assert!(
        !frames.iter().any(|frame| {
            frame["method"] == json!("_lody/subagents/event")
                && frame["params"]["runId"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("open-request")
        }),
        "an unfinished ancestor delegation is not re-announced after a moved reload: {frames:?}"
    );
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn a_gateway_recovery_clears_an_omitted_prefix_after_moving_to_a_zero_cut_branch() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let (close, close_now) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        serve_child_prefixed(&mut read, &mut write, &daemon_cwd, true, Some(close_now)).await;
        drop(read);
        drop(write);
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("empty")
                .to_owned();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":3,"cwd":daemon_cwd,"defaultBranch":{"branchId":"empty","sequence":3}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "defaultBranchId":"empty",
                    "branches":[
                        {"branchId":"main","state":"open","head":0},
                        {"branchId":"empty","parentBranchId":"main","branchPoint":0,"state":"open","head":3}]}})).await,
                "session.history.display" => {
                    assert_eq!(branch, "empty");
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                        "items":[],"through":3,"nextBefore":1,"nextAfter":3,"done":true}})).await;
                }
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":3}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let loaded = reply(&mut read, 2).await;
    assert_eq!(
        loaded["result"]["_meta"]["dim/history"],
        json!({"through":25,"before":12,"complete":false})
    );
    close.send(()).unwrap();
    let frames = recovered_frames(&mut read).await;
    let config = frames
        .last()
        .expect("the recovery ends with a config update");
    assert_eq!(
        config["params"]["update"]["_meta"]["dim/history"],
        json!({"through":3,"before":null,"complete":true,"replace":true}),
        "a branch without inherited content has nothing omitted: {config}"
    );
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

fn long_parent_page(before: Option<u64>) -> Value {
    let top = before.unwrap_or(101);
    let low = top.saturating_sub(10).max(1);
    let items: Vec<_> = (low..top)
        .map(|sequence| {
            item(
                sequence,
                &format!("main-{sequence}"),
                "step",
                "text",
                json!({"turn_id":"t1","request_id":format!("r-main-{sequence}"),"delta":format!("main {sequence}")}),
            )
        })
        .collect();
    json!({"items":items,"through":100,"nextBefore":low,"nextAfter":100,"done":low == 1})
}

#[tokio::test]
async fn a_gateway_history_read_continues_a_page_limited_ancestor_read() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("second")
                .to_owned();
            let through = request["params"]["through"].as_u64().unwrap_or(100);
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":14,"cwd":daemon_cwd,"defaultBranch":{"branchId":"second","sequence":14}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "defaultBranchId":"second",
                    "branches":[
                        {"branchId":"main","state":"open","head":100},
                        {"branchId":"second","parentBranchId":"main","branchPoint":100,"state":"open","head":14}]}})).await,
                "session.history.display" => {
                    if branch == "main" {
                        assert_eq!(through, 100);
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":long_parent_page(request["params"]["before"].as_u64())})).await;
                    } else {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "items":[
                                item(2,"second-input","input","message",json!({"user":{"content":[{"type":"text","text":"second question"}]},"mode":"queue"})),
                                item(3,"second-consumed","input","consumed",json!({"input_id":"second-input"})),
                                item(4,"second-answer","step","text",json!({"turn_id":"t2","request_id":"r2","delta":"second answer"}))],
                            "through":14,"nextBefore":2,"nextAfter":14,"done":true}})).await;
                    }
                }
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":through}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let mut frames = Vec::new();
    let loaded = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(2) {
            break frame;
        }
        frames.push(frame);
    };
    assert!(loaded["error"].is_null(), "{loaded}");
    let meta = &loaded["result"]["_meta"]["dim/history"];
    assert_eq!(
        meta,
        &json!({"through":114,"before":21,"complete":false}),
        "the page window stops inside the parent with a cursor: {loaded}"
    );
    let mut before = meta["before"].as_u64().unwrap();
    let through = meta["through"].as_u64().unwrap();
    let mut transcript = update_text(&frames, "agent_message_chunk");
    assert_eq!(
        transcript.len(),
        81,
        "the load replays the read parent tail: {frames:?}"
    );
    let mut id = 3;
    loop {
        frames.clear();
        send(&mut write,json!({"jsonrpc":"2.0","id":id,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":before,"through":through}})).await;
        let page = loop {
            let frame = frame(&mut read).await;
            if frame["id"] == json!(id) {
                break frame;
            }
            frames.push(frame);
        };
        assert!(page["error"].is_null(), "{page}");
        let next = page["result"]["before"].as_u64();
        let texts = update_text(&frames, "agent_message_chunk");
        assert!(
            !texts.is_empty(),
            "a page with more content is never empty: {page}"
        );
        transcript.splice(0..0, texts);
        match next {
            Some(next) => {
                assert!(next < before, "the cursor strictly decreases: {page}");
                assert_eq!(page["result"]["complete"], json!(false), "{page}");
                before = next;
                id += 1;
            }
            None => {
                assert_eq!(page["result"]["complete"], json!(true), "{page}");
                break;
            }
        }
    }
    let mut expected: Vec<String> = (1..=100)
        .map(|sequence| format!("main {sequence}"))
        .collect();
    expected.push("second answer".into());
    assert_eq!(transcript, expected, "the pages stitch the parent in order");
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn a_gateway_resume_cursor_pages_into_the_parent_and_a_jump_matches() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("second")
                .to_owned();
            let before = request["params"]["before"].as_u64();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":100,"cwd":daemon_cwd,"defaultBranch":{"branchId":"second","sequence":100}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "defaultBranchId":"second",
                    "branches":[
                        {"branchId":"main","state":"open","head":11},
                        {"branchId":"second","parentBranchId":"main","branchPoint":11,"state":"open","head":100}]}})).await,
                "session.history.display" => match (branch.as_str(), before) {
                    ("second", None) => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                        "items":(91..=100).map(|sequence| item(
                            sequence,
                            &format!("child-{sequence}"),
                            "step",
                            "text",
                            json!({"turn_id":"t2","request_id":format!("r-child-{sequence}"),"delta":format!("child {sequence}")}))).collect::<Vec<_>>(),
                        "through":100,"nextBefore":91,"nextAfter":100,"done":false}})).await,
                    ("second", Some(91)) => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                        "items":[
                            item(20,"child-queued","input","message",json!({"user":{"content":[{"type":"text","text":"queued unseen"}]},"mode":"queue"})),
                            item(21,"child-append","input","message",json!({"user":{"content":[{"type":"text","text":"child append"}]},"mode":"queue"})),
                            item(22,"child-append-consumed","input","consumed",json!({"input_id":"child-append"})),
                            item(23,"child-run","exec","started",json!({"turn_id":"t2","request_id":"r-child-90","call_id":"c-child-run","task_id":"child-run","description":"child run","output_path":"/tmp/child-run"})),
                            item(90,"child-90","step","text",json!({"turn_id":"t2","request_id":"r-child-90","delta":"child 90"}))],
                        "through":100,"nextBefore":15,"nextAfter":100,"done":false}})).await,
                    ("second", Some(15)) => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                        "items":[
                            item(2,"second-input","input","message",json!({"user":{"content":[{"type":"text","text":"second question"}]},"mode":"queue"})),
                            item(3,"second-consumed","input","consumed",json!({"input_id":"second-input"})),
                            item(4,"second-answer","step","text",json!({"turn_id":"t2","request_id":"r2","delta":"second answer"}))],
                        "through":100,"nextBefore":2,"nextAfter":100,"done":true}})).await,
                    ("main", None) => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                        "items":[
                            item(2,"parent-append","input","message",json!({"user":{"content":[{"type":"text","text":"parent append"}]},"mode":"queue"})),
                            item(3,"parent-append-consumed","input","consumed",json!({"input_id":"parent-append"})),
                            item(4,"parent-queued","input","message",json!({"user":{"content":[{"type":"text","text":"parent queued"}]},"mode":"queue"})),
                            item(5,"parent-answer","step","text",json!({"turn_id":"t1","request_id":"r-parent","delta":"parent answer"})),
                            item(6,"parent-run","exec","started",json!({"turn_id":"t1","request_id":"r-parent","call_id":"c-parent-run","task_id":"parent-run","description":"parent run","output_path":"/tmp/parent-run"})),
                        ],
                        "through":11,"nextBefore":2,"nextAfter":11,"done":true}})).await,
                    other => panic!("unexpected page {other:?}: {request}"),
                },
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":100}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/resume","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let resumed = reply(&mut read, 2).await;
    assert!(resumed["error"].is_null(), "{resumed}");
    assert_eq!(
        resumed["result"]["_meta"]["dim/history"],
        json!({"through":111,"before":102,"complete":false}),
        "a resume without replay starts from the child's first page: {resumed}"
    );
    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":12,"through":111}})).await;
    let mut jump_frames = Vec::new();
    let jump = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(3) {
            break frame;
        }
        jump_frames.push(frame);
    };
    assert!(jump["error"].is_null(), "{jump}");
    assert_eq!(
        jump["result"],
        json!({"through":111,"before":null,"complete":true}),
        "a legal cursor jumps straight into the parent: {jump}"
    );
    assert_eq!(
        update_text(&jump_frames, "user_message_chunk"),
        ["parent append"],
        "{jump_frames:?}"
    );
    send(&mut write,json!({"jsonrpc":"2.0","id":4,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":102,"through":111}})).await;
    let mut first_frames = Vec::new();
    let first = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(4) {
            break frame;
        }
        first_frames.push(frame);
    };
    assert_eq!(
        first["result"],
        json!({"through":111,"before":26,"complete":false}),
        "{first}"
    );
    let ids: Vec<&str> = first_frames
        .iter()
        .filter(|frame| frame["params"]["update"]["sessionUpdate"] == json!("user_message_chunk"))
        .filter_map(|frame| frame["params"]["update"]["messageId"].as_str())
        .collect();
    assert_eq!(
        ids,
        ["child-append"],
        "the current child page keeps the committed input with its ID: {first_frames:?}"
    );
    assert_eq!(
        update_text(&first_frames, "user_message_chunk"),
        ["child append"]
    );
    assert!(
        first_frames.iter().any(|frame| {
            frame["params"]["update"]["toolCallId"]
                == json!(json!(["background", "child-run"]).to_string())
                && frame["params"]["update"]["status"] == json!("in_progress")
        }),
        "an unfinished background run on the current branch stays visible: {first_frames:?}"
    );
    send(&mut write,json!({"jsonrpc":"2.0","id":5,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":102,"through":111}})).await;
    let mut again_frames = Vec::new();
    let again = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(5) {
            break frame;
        }
        again_frames.push(frame);
    };
    assert_eq!(again["result"], first["result"], "the same page repeats");
    assert_eq!(
        update_text(&again_frames, "user_message_chunk"),
        update_text(&first_frames, "user_message_chunk"),
        "the repeated page keeps the same events"
    );
    send(&mut write,json!({"jsonrpc":"2.0","id":6,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":26,"through":111}})).await;
    let child = reply(&mut read, 6).await;
    assert_eq!(
        child["result"],
        json!({"through":111,"before":12,"complete":false})
    );
    send(&mut write,json!({"jsonrpc":"2.0","id":7,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":12,"through":111}})).await;
    let mut root_frames = Vec::new();
    let root = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(7) {
            break frame;
        }
        root_frames.push(frame);
    };
    assert_eq!(
        root["result"],
        json!({"through":111,"before":null,"complete":true}),
        "{root}"
    );
    let root_ids: Vec<&str> = root_frames
        .iter()
        .filter(|frame| frame["params"]["update"]["sessionUpdate"] == json!("user_message_chunk"))
        .filter_map(|frame| frame["params"]["update"]["messageId"].as_str())
        .collect();
    assert_eq!(
        root_ids,
        ["parent-append"],
        "the ancestor page keeps the consumed append and drops the queue and unfinished run: {root_frames:?}"
    );
    assert_eq!(
        update_text(&root_frames, "user_message_chunk"),
        ["parent append"]
    );
    assert_eq!(
        jump["result"], root["result"],
        "jumping into the parent matches paging there"
    );
    assert_eq!(
        update_text(&jump_frames, "agent_message_chunk"),
        update_text(&root_frames, "agent_message_chunk"),
        "a jump delivers the same parent page"
    );
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn a_gateway_history_read_skips_an_empty_child_page_into_a_zero_cut_ancestor() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("second")
                .to_owned();
            let through = request["params"]["through"].as_u64().unwrap_or(14);
            let before = request["params"]["before"].as_u64();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":14,"cwd":daemon_cwd,"defaultBranch":{"branchId":"second","sequence":14}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "defaultBranchId":"second",
                    "branches":[
                        {"branchId":"main","state":"open","head":11},
                        {"branchId":"first","parentBranchId":"main","branchPoint":11,"state":"open","head":2},
                        {"branchId":"second","parentBranchId":"first","branchPoint":0,"state":"open","head":14}]}})).await,
                "session.history.display" => {
                    if branch == "main" {
                        assert_eq!(through, 11);
                        assert!(before.is_none());
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "items":[
                                item(2,"main-input","input","message",json!({"user":{"content":[{"type":"text","text":"main question"}]},"mode":"queue"})),
                                item(3,"main-consumed","input","consumed",json!({"input_id":"main-input"})),
                                item(4,"main-answer","step","text",json!({"turn_id":"t1","request_id":"r-main","delta":"main answer"}))],
                            "through":11,"nextBefore":2,"nextAfter":11,"done":true}})).await;
                    } else {
                        assert_eq!(branch, "second", "a zero cut segment is never read: {request}");
                        match before {
                            None => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                                "items":[
                                    item(12,"second-input","input","message",json!({"user":{"content":[{"type":"text","text":"second question"}]},"mode":"queue"})),
                                    item(13,"second-consumed","input","consumed",json!({"input_id":"second-input"})),
                                    item(14,"second-answer","step","text",json!({"turn_id":"t2","request_id":"r2","delta":"second answer"}))],
                                "through":14,"nextBefore":12,"nextAfter":14,"done":false}})).await,
                            Some(12) => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                                "items":[
                                    item(2,"second-applied","input","applied",json!({"input_id":"inherited","mode":"queue"}))],
                                "through":14,"nextBefore":2,"nextAfter":2,"done":true}})).await,
                            other => panic!("unexpected child page {other:?}: {request}"),
                        }
                    }
                }
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":through}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let mut frames = Vec::new();
    let loaded = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(2) {
            break frame;
        }
        frames.push(frame);
    };
    assert!(loaded["error"].is_null(), "{loaded}");
    assert_eq!(
        loaded["result"]["_meta"]["dim/history"],
        json!({"through":25,"before":23,"complete":false}),
        "the child's latest page leaves an earlier one: {loaded}"
    );
    frames.clear();
    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":23,"through":25}})).await;
    let page = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(3) {
            break frame;
        }
        frames.push(frame);
    };
    assert!(page["error"].is_null(), "{page}");
    assert_eq!(
        page["result"],
        json!({"through":25,"before":null,"complete":true}),
        "the empty child page continues into the root in one request: {page}"
    );
    assert_eq!(
        update_text(&frames, "user_message_chunk"),
        ["main question"]
    );
    assert_eq!(update_text(&frames, "agent_message_chunk"), ["main answer"]);
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

async fn unlocatable_prefix_flow(directory: Option<Value>) -> (Value, Value) {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        let mut features: Vec<&str> = DISPLAY_FEATURES
            .iter()
            .copied()
            .filter(|feature| *feature != "session.branches")
            .collect();
        if directory.is_some() {
            features.push("session.branches");
        }
        send(&mut write, hello_reply(&hello, &features)).await;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("second")
                .to_owned();
            let through = request["params"]["through"].as_u64().unwrap_or(14);
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":14,"cwd":daemon_cwd,"defaultBranch":{"branchId":"second","sequence":14}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":directory.clone().unwrap()})).await,
                "session.history.display" => {
                    assert_eq!(branch, "second", "an unresolvable parent is never read: {request}");
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                        "items":[
                            item(2,"second-input","input","message",json!({"user":{"content":[{"type":"text","text":"second question"}]},"mode":"queue"})),
                            item(3,"second-consumed","input","consumed",json!({"input_id":"second-input"})),
                            item(4,"second-answer","step","text",json!({"turn_id":"t2","request_id":"r2","delta":"second answer"}))],
                        "through":14,"nextBefore":2,"nextAfter":14,"done":true}})).await;
                }
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":through}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let loaded = reply(&mut read, 2).await;
    assert!(loaded["error"].is_null(), "{loaded}");
    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2}})).await;
    let page = reply(&mut read, 3).await;
    assert!(page["error"].is_null(), "{page}");
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
    (
        loaded["result"]["_meta"]["dim/history"].clone(),
        page["result"].clone(),
    )
}

#[tokio::test]
async fn a_gateway_history_read_reports_a_prefix_without_a_branch_directory() {
    let (loaded, page) = unlocatable_prefix_flow(None).await;
    assert_eq!(
        loaded,
        json!({"through":14,"before":null,"complete":false}),
        "a server without the branch directory cannot prove the prefix is complete"
    );
    assert_eq!(
        page,
        json!({"through":14,"before":null,"complete":false}),
        "paging to the head stays incomplete without a directory"
    );
}

#[tokio::test]
async fn a_gateway_history_read_reports_a_prefix_with_a_broken_branch_chain() {
    let (loaded, page) = unlocatable_prefix_flow(Some(json!({
        "defaultBranchId":"second",
        "branches":[{"branchId":"second","parentBranchId":"missing","branchPoint":6,"state":"open","head":14}]})))
    .await;
    assert_eq!(
        loaded,
        json!({"through":14,"before":null,"complete":false}),
        "a parent missing from the directory leaves the prefix unprovable"
    );
    assert_eq!(
        page,
        json!({"through":14,"before":null,"complete":false}),
        "paging to the head stays incomplete across a broken chain"
    );
}

#[tokio::test]
async fn a_gateway_history_read_pages_an_old_snapshot_after_a_reload() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        let mut loads = 0;
        let mut branches = 0;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("second")
                .to_owned();
            let before = request["params"]["before"].as_u64();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => {
                    loads += 1;
                    let (default, head) = if loads == 1 {
                        ("second", 14)
                    } else {
                        ("younger", 6)
                    };
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":head,"cwd":daemon_cwd,"defaultBranch":{"branchId":default,"sequence":head}}})).await;
                }
                "session.branches" => {
                    branches += 1;
                    if branches == 1 {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "defaultBranchId":"second",
                            "branches":[
                                {"branchId":"main","state":"open","head":11},
                                {"branchId":"second","parentBranchId":"main","branchPoint":11,"state":"open","head":14}]}})).await;
                    } else {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "defaultBranchId":"younger",
                            "branches":[
                                {"branchId":"main","state":"open","head":11},
                                {"branchId":"second","parentBranchId":"main","branchPoint":11,"state":"open","head":14},
                                {"branchId":"younger","parentBranchId":"main","branchPoint":11,"state":"open","head":6}]}})).await;
                    }
                }
                "session.history.display" => match (branch.as_str(), before) {
                    ("second", None) => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                        "items":[
                            item(12,"second-input","input","message",json!({"user":{"content":[{"type":"text","text":"second question"}]},"mode":"queue"})),
                            item(13,"second-consumed","input","consumed",json!({"input_id":"second-input"})),
                            item(14,"second-answer","step","text",json!({"turn_id":"t2","request_id":"r2","delta":"second answer"}))],
                        "through":14,"nextBefore":12,"nextAfter":14,"done":false}})).await,
                    ("second", Some(12)) => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                        "items":[
                            item(2,"old-append-consumed","input","consumed",json!({"input_id":"old-append"})),
                            item(11,"old-page","step","text",json!({"turn_id":"t0","request_id":"r-old","delta":"old line answer"}))],
                        "through":14,"nextBefore":2,"nextAfter":14,"done":false}})).await,
                    ("second", Some(2)) => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                        "items":[
                            item(1,"old-append","input","message",json!({"user":{"content":[{"type":"text","text":"old append"}]},"mode":"append"}))],
                        "through":14,"nextBefore":1,"nextAfter":14,"done":true}})).await,
                    ("younger", None) => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                        "items":(2..=6).map(|sequence| item(
                            sequence,
                            &format!("younger-{sequence}"),
                            "step",
                            "text",
                            json!({"turn_id":"t3","request_id":format!("r-younger-{sequence}"),"delta":format!("younger {sequence}")}))).collect::<Vec<_>>(),
                        "through":6,"nextBefore":2,"nextAfter":6,"done":true}})).await,
                    ("main", None) => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                        "items":(2..=11).map(|sequence| item(
                            sequence,
                            &format!("main-{sequence}"),
                            "step",
                            "text",
                            json!({"turn_id":"t1","request_id":format!("r-main-{sequence}"),"delta":format!("main {sequence}")}))).collect::<Vec<_>>(),
                        "through":11,"nextBefore":2,"nextAfter":11,"done":true}})).await,
                    other => panic!("unexpected page {other:?}: {request}"),
                },
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":14}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
        assert_eq!(
            branches, 2,
            "the directory is read once per load, not per page"
        );
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let loaded = reply(&mut read, 2).await;
    assert_eq!(
        loaded["result"]["_meta"]["dim/history"],
        json!({"through":25,"before":23,"complete":false}),
        "the first default line carries its parent offset: {loaded}"
    );
    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":23,"through":25}})).await;
    let old = reply(&mut read, 3).await;
    assert_eq!(
        old["result"],
        json!({"through":25,"before":13,"complete":false}),
        "paging stays on the line the load opened: {old}"
    );
    send(&mut write,json!({"jsonrpc":"2.0","id":4,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let reloaded = reply(&mut read, 4).await;
    assert!(reloaded["error"].is_null(), "{reloaded}");
    assert!(
        reloaded["result"]["_meta"].get("dim/history").is_none(),
        "a complete reload carries no cursor: {reloaded}"
    );
    send(&mut write,json!({"jsonrpc":"2.0","id":5,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":12,"through":25}})).await;
    let old_cursor = reply(&mut read, 5).await;
    assert!(old_cursor["error"].is_null(), "{old_cursor}");
    assert_eq!(
        old_cursor["result"],
        json!({"through":25,"before":null,"complete":true}),
        "an old snapshot stays pageable after the default moved: {old_cursor}"
    );
    send(&mut write,json!({"jsonrpc":"2.0","id":6,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":12,"through":17}})).await;
    let fresh = reply(&mut read, 6).await;
    assert_eq!(
        fresh["result"],
        json!({"through":17,"before":null,"complete":true}),
        "the new default's parent pages to its beginning: {fresh}"
    );
    send(&mut write,json!({"jsonrpc":"2.0","id":7,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":14,"through":12}})).await;
    let future = reply(&mut read, 7).await;
    assert_eq!(
        future["error"]["code"], -32602,
        "a cursor past the snapshot is rejected: {future}"
    );
    assert_eq!(future["error"]["data"]["code"], "invalid_history_cursor");
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

fn reconnect_gap_items() -> Vec<Value> {
    (15..=149)
        .map(|sequence| {
            item(
                sequence,
                &format!("new-{sequence}"),
                "step",
                "text",
                json!({"turn_id":"t4","request_id":format!("r-new-{sequence}"),"delta":format!("new {sequence}")}),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_gateway_recovery_keeps_a_window_of_events_hidden_by_the_disconnect() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let (close, close_now) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        assert!(
            serve_child_prefixed(&mut read, &mut write, &daemon_cwd, false, Some(close_now)).await
        );
        drop(read);
        drop(write);
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("second")
                .to_owned();
            let before = request["params"]["before"].as_u64();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":200,"cwd":daemon_cwd,"defaultBranch":{"branchId":"second","sequence":200}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "defaultBranchId":"second",
                    "branches":[
                        {"branchId":"main","state":"open","head":11},
                        {"branchId":"second","parentBranchId":"main","branchPoint":11,"state":"open","head":200}]}})).await,
                "session.history.display" => match (branch.as_str(), before) {
                    ("second", None) => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                        "items":(150..=159).map(|sequence| item(
                            sequence,
                            &format!("new-{sequence}"),
                            "step",
                            "text",
                            json!({"turn_id":"t4","request_id":format!("r-new-{sequence}"),"delta":format!("new {sequence}")}))).collect::<Vec<_>>(),
                        "through":200,"nextBefore":150,"nextAfter":200,"done":false}})).await,
                    ("second", Some(150)) => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                        "items":reconnect_gap_items(),
                        "through":200,"nextBefore":15,"nextAfter":200,"done":false}})).await,
                    ("second", Some(15)) => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                        "items":[
                            item(2,"second-input","input","message",json!({"user":{"content":[{"type":"text","text":"second question"}]},"mode":"queue"})),
                            item(3,"second-consumed","input","consumed",json!({"input_id":"second-input"})),
                            item(4,"second-answer","step","text",json!({"turn_id":"t2","request_id":"r2","delta":"second answer"}))],
                        "through":200,"nextBefore":2,"nextAfter":200,"done":true}})).await,
                    ("main", None) => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                        "items":[
                            item(2,"root-input","input","message",json!({"user":{"content":[{"type":"text","text":"root question"}]},"mode":"queue"})),
                            item(3,"root-consumed","input","consumed",json!({"input_id":"root-input"})),
                            item(4,"root-answer","step","text",json!({"turn_id":"t1","request_id":"r1","delta":"root answer"}))],
                        "through":11,"nextBefore":2,"nextAfter":11,"done":true}})).await,
                    other => panic!("unexpected page {other:?}: {request}"),
                },
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":200}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let loaded = reply(&mut read, 2).await;
    assert!(loaded["error"].is_null(), "{loaded}");
    assert!(
        loaded["result"]["_meta"].get("dim/history").is_none(),
        "the short chain loads completely: {loaded}"
    );
    close.send(()).unwrap();
    let frames = recovered_frames(&mut read).await;
    let config = frames.last().unwrap()["params"]["update"]["_meta"]["dim/history"].clone();
    assert_eq!(
        config,
        json!({"through":211,"before":161,"complete":false,"replace":true}),
        "events between the old head and the new window need a cursor: {config}"
    );
    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":161,"through":211}})).await;
    let mut page_frames = Vec::new();
    let page = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(3) {
            break frame;
        }
        page_frames.push(frame);
    };
    assert!(page["error"].is_null(), "{page}");
    assert_eq!(
        page["result"],
        json!({"through":211,"before":26,"complete":false})
    );
    let text = update_text(&page_frames, "agent_message_chunk");
    assert_eq!(
        text.len(),
        135,
        "the whole hidden window comes back: {page_frames:?}"
    );
    assert_eq!(text.first().map(String::as_str), Some("new 15"));
    assert_eq!(text.last().map(String::as_str), Some("new 149"));
    send(&mut write,json!({"jsonrpc":"2.0","id":4,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":26,"through":211}})).await;
    let child = reply(&mut read, 4).await;
    assert_eq!(
        child["result"],
        json!({"through":211,"before":12,"complete":false})
    );
    send(&mut write,json!({"jsonrpc":"2.0","id":5,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":12,"through":211}})).await;
    let root = reply(&mut read, 5).await;
    assert_eq!(
        root["result"],
        json!({"through":211,"before":null,"complete":true}),
        "the chain finishes at the root after the gap: {root}"
    );
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn a_gateway_root_history_reads_run_concurrently() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        let mut pending = Vec::new();
        let mut display = 0;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("main")
                .to_owned();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":10,"cwd":daemon_cwd,"defaultBranch":{"branchId":"main","sequence":10}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":10}]}})).await,
                "session.history.display" => {
                    display += 1;
                    if display == 1 {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "items":[
                                item(1,"root-input","input","message",json!({"user":{"content":[{"type":"text","text":"root question"}]},"mode":"queue"})),
                                item(2,"root-consumed","input","consumed",json!({"input_id":"root-input"})),
                                item(3,"root-answer","step","text",json!({"turn_id":"t1","request_id":"r1","delta":"root answer"}))],
                            "through":10,"nextBefore":1,"nextAfter":10,"done":true}})).await;
                    } else {
                        pending.push(id);
                        if pending.len() == 2 {
                            for id in pending.drain(..) {
                                send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                                    "items":[],
                                    "through":10,"nextBefore":1,"nextAfter":10,"done":true}})).await;
                            }
                        }
                    }
                }
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":10}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
        assert!(pending.is_empty());
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let loaded = reply(&mut read, 2).await;
    assert!(loaded["error"].is_null(), "{loaded}");
    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2}})).await;
    send(&mut write,json!({"jsonrpc":"2.0","id":4,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2}})).await;
    let mut answers = Vec::new();
    while answers.len() < 2 {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(3) || frame["id"] == json!(4) {
            answers.push(frame);
        }
    }
    for answer in answers {
        assert!(answer["error"].is_null(), "{answer}");
        assert_eq!(
            answer["result"],
            json!({"through":10,"before":null,"complete":true}),
            "{answer}"
        );
    }
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn a_gateway_recovery_keeps_the_ancestor_progress_of_an_unchanged_default() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let (close, close_now) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        let mut close_now = close_now;
        loop {
            tokio::select! {
                _ = &mut close_now => break,
                request = read_frame(&mut read) => {
                    let Some(request) = request else { break };
                    let method = request["method"].as_str().unwrap_or_default().to_owned();
                    let branch = request["params"]["branchId"].as_str().unwrap_or("second").to_owned();
                    let before = request["params"]["before"].as_u64();
                    let id = request["id"].clone();
                    match method.as_str() {
                        "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":114,"cwd":daemon_cwd,"defaultBranch":{"branchId":"second","sequence":114}}})).await,
                        "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "defaultBranchId":"second",
                            "branches":[
                                {"branchId":"main","state":"open","head":100},
                                {"branchId":"second","parentBranchId":"main","branchPoint":100,"state":"open","head":114}]}})).await,
                        "session.history.display" => match (branch.as_str(), before) {
                            ("second", None) => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                                "items":(91..=114).map(|sequence| item(
                                    sequence,
                                    &format!("child-{sequence}"),
                                    "step",
                                    "text",
                                    json!({"turn_id":"t2","request_id":format!("r-child-{sequence}"),"delta":format!("child {sequence}")}))).collect::<Vec<_>>(),
                                "through":114,"nextBefore":91,"nextAfter":114,"done":false}})).await,
                            ("second", Some(91)) => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                                "items":(2..=90).map(|sequence| item(
                                    sequence,
                                    &format!("child-{sequence}"),
                                    "step",
                                    "text",
                                    json!({"turn_id":"t2","request_id":format!("r-child-{sequence}"),"delta":format!("child {sequence}")}))).collect::<Vec<_>>(),
                                "through":114,"nextBefore":2,"nextAfter":114,"done":true}})).await,
                            ("main", _) => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":long_parent_page(before)})).await,
                            other => panic!("unexpected page {other:?}: {request}"),
                        },
                        "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":114}})).await,
                        "session.methods" => serve_methods(&mut write, &request).await,
                        "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                            serve_empty(&mut write, &method, &request).await;
                        }
                        "session.detach" => {
                            send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                            return;
                        }
                        other => panic!("unexpected {other}: {request}"),
                    }
                }
            }
        }
        drop(read);
        drop(write);
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("second")
                .to_owned();
            let before = request["params"]["before"].as_u64();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":114,"cwd":daemon_cwd,"defaultBranch":{"branchId":"second","sequence":114}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "defaultBranchId":"second",
                    "branches":[
                        {"branchId":"main","state":"open","head":100},
                        {"branchId":"second","parentBranchId":"main","branchPoint":100,"state":"open","head":114}]}})).await,
                "session.history.display" => if branch == "main" {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":long_parent_page(before)})).await;
                } else {
                    assert!(before.is_none(), "the reload reads the child head only: {request}");
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                        "items":(91..=114).map(|sequence| item(
                            sequence,
                            &format!("child-{sequence}"),
                            "step",
                            "text",
                            json!({"turn_id":"t2","request_id":format!("r-child-{sequence}"),"delta":format!("child {sequence}")}))).collect::<Vec<_>>(),
                        "through":114,"nextBefore":91,"nextAfter":114,"done":false}})).await;
                }
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":114}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let loaded = reply(&mut read, 2).await;
    assert_eq!(
        loaded["result"]["_meta"]["dim/history"],
        json!({"through":214,"before":191,"complete":false}),
        "{loaded}"
    );
    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":191,"through":214}})).await;
    let child = reply(&mut read, 3).await;
    assert_eq!(
        child["result"],
        json!({"through":214,"before":101,"complete":false})
    );
    send(&mut write,json!({"jsonrpc":"2.0","id":4,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":101,"through":214}})).await;
    let parent = reply(&mut read, 4).await;
    assert_eq!(
        parent["result"],
        json!({"through":214,"before":91,"complete":false}),
        "the client stops inside the parent: {parent}"
    );
    close.send(()).unwrap();
    let frames = recovered_frames(&mut read).await;
    let config = frames.last().unwrap()["params"]["update"]["_meta"]["dim/history"].clone();
    assert_eq!(
        config,
        json!({"through":214,"before":91,"complete":false,"replace":true}),
        "the reconnect keeps the ancestor cursor: {config}"
    );
    let mut before = 91;
    let mut transcript = Vec::new();
    let mut id = 5;
    loop {
        let mut page_frames = Vec::new();
        send(&mut write,json!({"jsonrpc":"2.0","id":id,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":before,"through":214}})).await;
        let page = loop {
            let frame = frame(&mut read).await;
            if frame["id"] == json!(id) {
                break frame;
            }
            page_frames.push(frame);
        };
        assert!(page["error"].is_null(), "{page}");
        transcript.splice(0..0, update_text(&page_frames, "agent_message_chunk"));
        match page["result"]["before"].as_u64() {
            Some(next) => {
                assert!(next < before, "the cursor strictly decreases: {page}");
                before = next;
                id += 1;
            }
            None => {
                assert_eq!(page["result"]["complete"], json!(true), "{page}");
                break;
            }
        }
    }
    let expected: Vec<String> = (1..=90)
        .map(|sequence| format!("main {sequence}"))
        .collect();
    assert_eq!(
        transcript, expected,
        "the reconnect continues below the parent page delivered before the disconnect"
    );
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn a_gateway_history_read_keeps_an_unfinished_run_on_the_current_branch() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("second")
                .to_owned();
            let before = request["params"]["before"].as_u64();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":14,"cwd":daemon_cwd,"defaultBranch":{"branchId":"second","sequence":14}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "defaultBranchId":"second",
                    "branches":[
                        {"branchId":"main","state":"open","head":11},
                        {"branchId":"second","parentBranchId":"main","branchPoint":11,"state":"open","head":14}]}})).await,
                "session.history.display" => {
                    assert_eq!(branch, "second", "the page stays on the current branch");
                    match before {
                        None => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "items":[
                                item(12,"second-input","input","message",json!({"user":{"content":[{"type":"text","text":"second question"}]},"mode":"queue"})),
                                item(13,"second-consumed","input","consumed",json!({"input_id":"second-input"})),
                                item(14,"second-answer","step","text",json!({"turn_id":"t2","request_id":"r2","delta":"second answer"}))],
                            "through":14,"nextBefore":12,"nextAfter":14,"done":false}})).await,
                        Some(12) => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "items":[
                                item(10,"second-run","exec","started",json!({"turn_id":"t2","request_id":"r2","call_id":"c-second-run","task_id":"second-run","description":"second run","output_path":"/tmp/second-run"})),
                                item(11,"second-text","step","text",json!({"turn_id":"t2","request_id":"r2","delta":"second early"}))],
                            "through":14,"nextBefore":2,"nextAfter":14,"done":true}})).await,
                        other => panic!("unexpected page {other:?}: {request}"),
                    }
                }
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":14}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let loaded = reply(&mut read, 2).await;
    assert_eq!(
        loaded["result"]["_meta"]["dim/history"],
        json!({"through":25,"before":23,"complete":false}),
        "{loaded}"
    );
    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":23,"through":25}})).await;
    let mut frames = Vec::new();
    let page = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(3) {
            break frame;
        }
        frames.push(frame);
    };
    assert!(page["error"].is_null(), "{page}");
    assert!(
        frames.iter().any(|frame| {
            frame["params"]["update"]["toolCallId"]
                == json!(json!(["background", "second-run"]).to_string())
                && frame["params"]["update"]["status"] == json!("in_progress")
        }),
        "the current branch's older page keeps its unfinished run: {frames:?}"
    );
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

struct ScrollProbe {
    home: tempfile::TempDir,
    listener: UnixListener,
    read: BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
    write: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    native: BufReader<tokio::net::unix::OwnedReadHalf>,
    daemon: tokio::net::unix::OwnedWriteHalf,
    stop: oneshot::Sender<()>,
}

async fn scroll_probe(root: bool) -> ScrollProbe {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let (close, closed) = oneshot::channel();
    let daemon_cwd = cwd.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        let features = if root { FEATURES } else { DISPLAY_FEATURES };
        send(&mut write, hello_reply(&hello, features)).await;
        if root {
            serve_root_load(&mut read, &mut write, &daemon_cwd, closed).await;
        } else {
            serve_child_prefixed(&mut read, &mut write, &daemon_cwd, true, Some(closed)).await;
        }
        (listener, read, write)
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read);
    send(
        &mut write,
        json!({"jsonrpc":"2.0","id":1,"method":"initialize",
        "params":{"protocolVersion":1,"clientCapabilities":{}}}),
    )
    .await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(
        &mut write,
        json!({"jsonrpc":"2.0","id":2,"method":"session/load",
        "params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}}),
    )
    .await;
    let loaded = reply(&mut read, 2).await;
    assert!(loaded["error"].is_null(), "{loaded}");
    if !root {
        assert_eq!(
            loaded["result"]["_meta"]["dim/history"],
            json!({"through":25,"before":12,"complete":false}),
            "{loaded}"
        );
    }
    close.send(()).unwrap();
    let (listener, native, daemon) = server.await.unwrap();
    ScrollProbe {
        home,
        listener,
        read,
        write,
        native,
        daemon,
        stop,
    }
}

fn scroll_request(id: u64, before: u64, through: u64, limit: u64) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"_lody/session/history/read",
        "params":{"sessionId":"session","version":2,"before":before,"through":through,"limit":limit}})
}

async fn scroll_frames(
    read: &mut BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
    id: u64,
) -> Vec<Value> {
    let mut frames = Vec::new();
    loop {
        let message = frame(read).await;
        if message["id"] == json!(id) {
            assert!(message["error"].is_null(), "{message}");
            return frames;
        }
        frames.push(message);
    }
}

async fn live_child(probe: &mut ScrollProbe, head: u64) {
    for sequence in 15..=head {
        let fact = item(
            sequence,
            &format!("live-{sequence}"),
            "step",
            "text",
            json!({"turn_id":"t3","request_id":format!("r-{sequence}"),"delta":format!("live {sequence}")}),
        );
        send(
            &mut probe.daemon,
            json!({"jsonrpc":"2.0","method":"session.display",
            "params":{"sessionId":"session","branchId":"second","item":fact}}),
        )
        .await;
        loop {
            let notice = frame(&mut probe.read).await;
            if notice["params"]["update"]["content"]["text"] == json!(format!("live {sequence}")) {
                break;
            }
        }
    }
}

async fn scroll_reconnect(listener: UnixListener, cwd: String, moved: bool) {
    let (stream, _) = listener.accept().await.unwrap();
    let (read, mut write) = stream.into_split();
    let mut read = BufReader::new(read);
    let hello = frame(&mut read).await;
    send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
    let head = if moved { 14 } else { 160 };
    while let Some(req) = read_frame(&mut read).await {
        let method = req["method"].as_str().unwrap();
        let branch = req["params"]["branchId"].as_str().unwrap_or("second");
        let result = match method {
            "session.attach" => json!({"sequence":head,"cwd":cwd,
                "defaultBranch":{"branchId":"second","sequence":head}}),
            "session.branches" => json!({"defaultBranchId":"second","branches":[
                {"branchId":"main","state":"open","head":11},
                {"branchId":"second","parentBranchId":"main","branchPoint":11,"state":"open","head":head}]}),
            "session.history.display" if branch == "main" => {
                let mut events = root_items(10);
                if moved {
                    events.push(item(11, "append-input", "input", "message",
                        json!({"user":{"content":[{"type":"text","text":"inherited once"}]},"mode":"append"})));
                }
                json!({"items":events,"through":11,"nextBefore":1,"nextAfter":11,"done":true})
            }
            "session.history.display" if moved => {
                json!({"items":child_items(),"through":14,"nextBefore":2,"nextAfter":14,"done":true})
            }
            "session.history.display" => {
                let events: Vec<_> = (150..=160).map(|seq| {
                    item(seq, &format!("live-{seq}"), "step", "text",
                        json!({"turn_id":"t3","request_id":format!("r-{seq}"),"delta":format!("live {seq}")}))
                }).collect();
                json!({"items":events,"through":160,"nextBefore":150,"nextAfter":160,"done":false})
            }
            "session.model.get" => json!({"branchId":branch,"through":head}),
            "session.methods" => {
                serve_methods(&mut write, &req).await;
                continue;
            }
            "session.question.pending"
            | "session.input.pending"
            | "session.exec.pending"
            | "session.turn.get" => {
                serve_empty(&mut write, method, &req).await;
                continue;
            }
            "session.detach" => {
                send(
                    &mut write,
                    json!({"jsonrpc":"2.0","id":req["id"],"result":{}}),
                )
                .await;
                return;
            }
            other => panic!("unexpected {other}: {req}"),
        };
        send(
            &mut write,
            json!({"jsonrpc":"2.0","id":req["id"],"result":result}),
        )
        .await;
    }
}

#[tokio::test]
async fn scroll_probe_connection_loss_finishes_old_page() {
    let mut p = scroll_probe(false).await;
    send(&mut p.write, scroll_request(3, 12, 25, 64)).await;
    let pending = frame(&mut p.native).await;
    assert_eq!(pending["params"]["branchId"], "main");
    drop((p.native, p.daemon));
    let server = tokio::spawn(scroll_reconnect(
        p.listener,
        p.home.path().display().to_string(),
        false,
    ));
    let mut replied = false;
    let mut recovered = false;
    while !replied || !recovered {
        let message = frame(&mut p.read).await;
        if message["id"] == json!(3) {
            assert_eq!(
                message["error"]["data"]["code"], "daemon_unavailable",
                "{message}"
            );
            replied = true;
        }
        recovered |= message["params"]["update"]["_meta"]["dim/history"]["replace"] == json!(true);
    }
    p.stop.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn scroll_probe_latest_child_uses_live_head() {
    let mut p = scroll_probe(false).await;
    live_child(&mut p, 20).await;
    send(
        &mut p.write,
        json!({"jsonrpc":"2.0","id":3,"method":"_lody/session/history/read",
        "params":{"sessionId":"session","version":2}}),
    )
    .await;
    let req = frame(&mut p.native).await;
    assert_eq!(req["params"]["branchId"], "second");
    let head = req["params"]["through"].as_u64().unwrap_or(20);
    let text = item(
        head,
        "answer",
        "step",
        "text",
        json!({"turn_id":"t3","request_id":"r-live","delta":format!("at {head}")}),
    );
    send(
        &mut p.daemon,
        json!({"jsonrpc":"2.0","id":req["id"],"result":{
        "items":[text],"through":head,"nextBefore":head,"nextAfter":head,"done":false}}),
    )
    .await;
    let page = reply(&mut p.read, 3).await;
    assert_eq!(page["result"]["through"], 31, "{req} {page}");
    p.stop.send(()).unwrap();
}

#[tokio::test]
async fn scroll_probe_explicit_snapshot_pins_first_page() {
    let mut p = scroll_probe(false).await;
    send(
        &mut p.write,
        json!({"jsonrpc":"2.0","id":3,"method":"_lody/session/history/read",
        "params":{"sessionId":"session","version":2,"through":21}}),
    )
    .await;
    let req = frame(&mut p.native).await;
    assert_eq!(req["params"]["branchId"], "second");
    assert_eq!(req["params"]["through"], 10, "{req}");
    p.stop.send(()).unwrap();
}

#[tokio::test]
async fn scroll_probe_cancelled_read_releases_retry() {
    let mut p = scroll_probe(false).await;
    send(&mut p.write, scroll_request(3, 12, 25, 64)).await;
    let pending = frame(&mut p.native).await;
    assert_eq!(pending["params"]["branchId"], "main");
    send(
        &mut p.write,
        json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":3}}),
    )
    .await;
    assert_eq!(reply(&mut p.read, 3).await["error"]["code"], -32800);
    send(
        &mut p.daemon,
        json!({"jsonrpc":"2.0","id":pending["id"],"result":{
            "items":[item(12,"cancelled-page","step","text",json!({"turn_id":"t1","request_id":"r-cancelled","delta":"cancelled page"}))],
            "through":25,"nextBefore":12,"nextAfter":25,"done":false}}),
    )
    .await;
    let quiet = tokio::time::timeout(Duration::from_millis(200), frame(&mut p.read)).await;
    assert!(
        quiet.is_err(),
        "a cancelled page is not projected: {:?}",
        quiet.ok()
    );
    send(&mut p.write, scroll_request(4, 12, 25, 64)).await;
    let retry = frame(&mut p.native).await;
    assert_ne!(retry["id"], pending["id"]);
    serve_display_history(&mut p.daemon, &retry).await;
    let page = reply(&mut p.read, 4).await;
    assert_eq!(page["result"]["complete"], true, "{page}");
    p.stop.send(()).unwrap();
}

#[tokio::test]
async fn scroll_probe_moved_append_is_delivered_once() {
    let mut p = scroll_probe(true).await;
    drop((p.native, p.daemon));
    let server = tokio::spawn(scroll_reconnect(
        p.listener,
        p.home.path().display().to_string(),
        true,
    ));
    let mut frames = recovered_frames(&mut p.read).await;
    let meta = &frames.last().unwrap()["params"]["update"]["_meta"]["dim/history"];
    let req = scroll_request(
        3,
        meta["before"].as_u64().unwrap(),
        meta["through"].as_u64().unwrap(),
        64,
    );
    send(&mut p.write, req).await;
    frames.extend(scroll_frames(&mut p.read, 3).await);
    let users = update_text(&frames, "user_message_chunk");
    assert_eq!(
        users
            .iter()
            .filter(|line| *line == "inherited once")
            .count(),
        1,
        "{users:?}"
    );
    p.stop.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn scroll_probe_ancestor_cursor_survives_a_full_window_of_live_events() {
    let mut p = scroll_probe(false).await;
    live_child(&mut p, 160).await;
    drop((p.native, p.daemon));
    let server = tokio::spawn(scroll_reconnect(
        p.listener,
        p.home.path().display().to_string(),
        false,
    ));
    let frames = recovered_frames(&mut p.read).await;
    let meta = &frames.last().unwrap()["params"]["update"]["_meta"]["dim/history"];
    assert_eq!(meta["before"], 12, "{meta}");
    assert_eq!(meta["through"], 171, "{meta}");
    send(&mut p.write, scroll_request(3, 12, 171, 64)).await;
    let page = reply(&mut p.read, 3).await;
    assert_eq!(page["result"]["complete"], true, "{page}");
    p.stop.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn scroll_probe_parent_queue_keeps_its_consumption_order() {
    let mut p = scroll_probe(false).await;
    send(&mut p.write, scroll_request(3, 12, 25, 6)).await;
    let req = frame(&mut p.native).await;
    assert_eq!(req["params"]["branchId"], "main");
    let newer = vec![
        item(
            6,
            "text-a",
            "step",
            "text",
            json!({"turn_id":"ta","request_id":"ra","delta":"answer A"}),
        ),
        item(
            7,
            "end-a",
            "turn",
            "end",
            json!({"turn_id":"ta","status":"completed","reason":"end_turn"}),
        ),
        item(
            8,
            "release-b",
            "input",
            "applied",
            json!({"input_id":"b","mode":"queue"}),
        ),
        item(9, "start-b", "turn", "start", json!({"turn_id":"tb"})),
        item(
            10,
            "consume-b",
            "input",
            "consumed",
            json!({"input_id":"b"}),
        ),
        item(
            11,
            "text-b",
            "step",
            "text",
            json!({"turn_id":"tb","request_id":"rb","delta":"answer B"}),
        ),
    ];
    let older = vec![
        item(
            2,
            "a",
            "input",
            "message",
            json!({"user":{"content":[{"type":"text","text":"A"}]},"mode":"queue"}),
        ),
        item(3, "start-a", "turn", "start", json!({"turn_id":"ta"})),
        item(4, "consume-a", "input", "consumed", json!({"input_id":"a"})),
        item(
            5,
            "b",
            "input",
            "message",
            json!({"user":{"content":[{"type":"text","text":"B"}]},"mode":"queue"}),
        ),
    ];
    send(
        &mut p.daemon,
        json!({"jsonrpc":"2.0","id":req["id"],"result":{
        "items":newer,"through":11,"nextBefore":6,"nextAfter":11,"done":false}}),
    )
    .await;
    let backfill = frame(&mut p.native).await;
    assert_eq!(backfill["params"]["before"], 6, "{backfill}");
    send(
        &mut p.daemon,
        json!({"jsonrpc":"2.0","id":backfill["id"],"result":{
        "items":older.clone(),"through":11,"nextBefore":2,"nextAfter":11,"done":true}}),
    )
    .await;
    let tail = scroll_frames(&mut p.read, 3).await;
    let tail_texts: Vec<_> = tail
        .iter()
        .filter_map(|f| f["params"]["update"]["content"]["text"].as_str())
        .collect();
    assert_eq!(tail_texts, ["answer A", "B", "answer B"], "{tail:?}");
    send(&mut p.write, scroll_request(4, 6, 25, 6)).await;
    let req = frame(&mut p.native).await;
    assert_eq!(req["params"]["before"], 6);
    send(
        &mut p.daemon,
        json!({"jsonrpc":"2.0","id":req["id"],"result":{
        "items":older,"through":11,"nextBefore":2,"nextAfter":11,"done":true}}),
    )
    .await;
    let mut all = scroll_frames(&mut p.read, 4).await;
    all.extend(tail);
    let texts: Vec<_> = all
        .iter()
        .filter_map(|f| f["params"]["update"]["content"]["text"].as_str())
        .collect();
    assert_eq!(texts, ["A", "answer A", "B", "answer B"], "{all:?}");
    let b = all
        .iter()
        .find(|f| f["params"]["update"]["messageId"] == "b")
        .unwrap();
    assert_ne!(b["params"]["update"]["_meta"]["lody"]["turnId"], "ta");
    p.stop.send(()).unwrap();
}

fn timeline_page(items: &[Value], args: &Value) -> Value {
    let sequence = |item: &Value| item["sequence"].as_u64().unwrap();
    let through = args["through"]
        .as_u64()
        .unwrap_or_else(|| items.iter().map(sequence).max().unwrap_or(0));
    let before = args["before"].as_u64();
    let limit = args["limit"].as_u64().unwrap_or(256) as usize;
    let tail = args["tail"] == true;
    let transcript = args["transcript"] == true;
    let latest = args["latestTurn"] == true;
    if before.is_none() && !tail && !transcript && !latest {
        let after = args["after"].as_u64().unwrap_or(0);
        let events: Vec<Value> = items
            .iter()
            .filter(|item| sequence(item) > after && sequence(item) <= through)
            .take(limit)
            .cloned()
            .collect();
        let next_after = events.last().map_or(after, sequence);
        let done = events.len() < limit;
        return json!({
            "items": events,
            "through": through,
            "nextAfter": next_after,
            "done": done
        });
    }
    let top = before.unwrap_or(through + 1).saturating_sub(1).min(through);
    let mut selected: Vec<Value> = items
        .iter()
        .filter(|item| sequence(item) <= top)
        .cloned()
        .collect();
    let start = selected.len().saturating_sub(limit);
    let next_before = selected.get(start).map_or(1, sequence);
    selected.drain(..start);
    json!({
        "items": selected,
        "through": through,
        "nextBefore": next_before,
        "nextAfter": through,
        "done": next_before <= 1
    })
}

fn queue_timeline() -> Vec<Value> {
    let mut items = vec![
        item(
            1,
            "a",
            "input",
            "message",
            json!({"user":{"content":[{"type":"text","text":"A"}]},"mode":"queue"}),
        ),
        item(2, "consume-a", "input", "consumed", json!({"input_id":"a"})),
        item(3, "start-a", "turn", "start", json!({"turn_id":"ta"})),
        item(
            4,
            "text-a",
            "step",
            "text",
            json!({"turn_id":"ta","request_id":"ra","delta":"answer A"}),
        ),
        item(
            5,
            "end-a",
            "turn",
            "end",
            json!({"turn_id":"ta","status":"completed","reason":"end_turn"}),
        ),
        item(
            6,
            "b",
            "input",
            "message",
            json!({"user":{"content":[{"type":"text","text":"B"}]},"mode":"queue"}),
        ),
    ];
    for sequence in 7..=146 {
        items.push(item(
            sequence,
            &format!("fill-{sequence}"),
            "step",
            "text",
            json!({"turn_id":"ta","request_id":format!("r-fill-{sequence}"),"delta":format!("fill {sequence}")}),
        ));
    }
    items.push(item(
        147,
        "applied-b",
        "input",
        "applied",
        json!({"input_id":"b","mode":"queue"}),
    ));
    items.push(item(
        148,
        "start-b",
        "turn",
        "start",
        json!({"turn_id":"tb"}),
    ));
    items.push(item(
        149,
        "consume-b",
        "input",
        "consumed",
        json!({"input_id":"b"}),
    ));
    items.push(item(
        150,
        "text-b",
        "step",
        "text",
        json!({"turn_id":"tb","request_id":"rb","delta":"answer B"}),
    ));
    for sequence in 151..=260 {
        items.push(item(
            sequence,
            &format!("fill-{sequence}"),
            "step",
            "text",
            json!({"turn_id":"tb","request_id":format!("r-fill-{sequence}"),"delta":format!("fill {sequence}")}),
        ));
    }
    items
}

fn queue_child() -> Vec<Value> {
    vec![
        item(
            1,
            "child-input",
            "input",
            "message",
            json!({"user":{"content":[{"type":"text","text":"child question"}]},"mode":"queue"}),
        ),
        item(
            2,
            "child-consumed",
            "input",
            "consumed",
            json!({"input_id":"child-input"}),
        ),
        item(
            3,
            "child-text",
            "step",
            "text",
            json!({"turn_id":"tc","request_id":"rc","delta":"child answer"}),
        ),
    ]
}

#[tokio::test]
async fn a_gateway_whole_parent_matches_paged_parent_across_a_split_queue() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        let main = queue_timeline();
        let child = queue_child();
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("second")
                .to_owned();
            let through = request["params"]["through"].as_u64();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":3,"cwd":daemon_cwd,"defaultBranch":{"branchId":"second","sequence":3}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "defaultBranchId":"second",
                    "branches":[
                        {"branchId":"main","state":"open","head":260},
                        {"branchId":"second","parentBranchId":"main","branchPoint":260,"state":"open","head":3}]}})).await,
                "session.history.display" => {
                    let items = if branch == "main" { &main } else { &child };
                    let page = timeline_page(items, &request["params"]);
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":page})).await;
                }
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":through.unwrap_or(0)}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let mut frames = Vec::new();
    let loaded = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(2) {
            break frame;
        }
        frames.push(frame);
    };
    assert!(loaded["error"].is_null(), "{loaded}");
    let meta = &loaded["result"]["_meta"]["dim/history"];
    assert_eq!(meta["through"], 263, "{loaded}");
    let mut before = meta["before"]
        .as_u64()
        .expect("the row limit leaves a cursor");
    assert_eq!(before, 133, "{loaded}");
    let through = meta["through"].as_u64().unwrap();
    let load_text = replayed(&frames);

    frames.clear();
    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":before,"through":through,"limit":256}})).await;
    let mut whole_frames = Vec::new();
    let whole = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(3) {
            break frame;
        }
        whole_frames.push(frame);
    };
    assert!(whole["error"].is_null(), "{whole}");
    assert_eq!(whole["result"]["complete"], true, "{whole}");
    let mut whole_text = replayed(&whole_frames);
    whole_text.extend(load_text.clone());

    let mut paged_text = Vec::new();
    let mut id = 4;
    loop {
        frames.clear();
        send(&mut write,json!({"jsonrpc":"2.0","id":id,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":before,"through":through,"limit":4}})).await;
        let page = loop {
            let frame = frame(&mut read).await;
            if frame["id"] == json!(id) {
                break frame;
            }
            frames.push(frame);
        };
        assert!(page["error"].is_null(), "{page}");
        let mut older = replayed(&frames);
        older.extend(paged_text);
        paged_text = older;
        match page["result"]["before"].as_u64() {
            Some(next) => {
                assert!(next < before, "the cursor decreases: {page}");
                before = next;
                id += 1;
            }
            None => {
                assert_eq!(page["result"]["complete"], true, "{page}");
                break;
            }
        }
    }
    paged_text.extend(load_text);
    assert_eq!(whole_text, paged_text, "one page and many pages agree");
    for text in ["A", "answer A", "B", "answer B", "child answer"] {
        assert_eq!(
            whole_text.iter().filter(|line| *line == text).count(),
            1,
            "{text} appears once: {:?}",
            whole_text
        );
    }
    let a = whole_text.iter().position(|line| line == "A").unwrap();
    let answer_a = whole_text
        .iter()
        .position(|line| line == "answer A")
        .unwrap();
    let b = whole_text.iter().position(|line| line == "B").unwrap();
    let answer_b = whole_text
        .iter()
        .position(|line| line == "answer B")
        .unwrap();
    assert!(
        a < answer_a && answer_a < b && b < answer_b,
        "{whole_text:?}"
    );
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

fn replayed(frames: &[Value]) -> Vec<String> {
    frames
        .iter()
        .filter_map(|frame| {
            frame["params"]["update"]["content"]["text"]
                .as_str()
                .map(str::to_owned)
        })
        .collect()
}

fn chain_events(branch: &str, count: u64) -> Vec<Value> {
    (1..=count)
        .map(|sequence| {
            item(
                sequence,
                &format!("{branch}-{sequence}"),
                "step",
                "text",
                json!({"turn_id":format!("t-{branch}"),"request_id":format!("r-{branch}-{sequence}"),"delta":format!("{branch} {sequence}")}),
            )
        })
        .collect()
}

#[allow(
    clippy::too_many_arguments,
    reason = "the fixture describes one branch directory and its paging"
)]
async fn serve_capped_chain(
    read: &mut BufReader<tokio::net::unix::OwnedReadHalf>,
    write: &mut tokio::net::unix::OwnedWriteHalf,
    cwd: &str,
    cap: usize,
    branches: Vec<(&str, Vec<Value>)>,
    directory: Value,
    default: &str,
    head: u64,
) {
    while let Some(request) = read_frame(read).await {
        let method = request["method"].as_str().unwrap_or_default().to_owned();
        let branch = request["params"]["branchId"]
            .as_str()
            .unwrap_or(default)
            .to_owned();
        let through = request["params"]["through"].as_u64();
        let limit = request["params"]["limit"].as_u64().unwrap_or(64) as usize;
        let id = request["id"].clone();
        match method.as_str() {
            "session.attach" => send(write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":head,"cwd":cwd,"defaultBranch":{"branchId":default,"sequence":head}}})).await,
            "session.branches" => send(write, json!({"jsonrpc":"2.0","id":id,"result":directory})).await,
            "session.history.display" => {
                let items = branches
                    .iter()
                    .find(|(name, _)| *name == branch.as_str())
                    .map(|(_, items)| items.as_slice())
                    .unwrap_or_default();
                let mut params = request["params"].clone();
                params["limit"] = json!(limit.min(cap));
                let page = timeline_page(items, &params);
                send(write, json!({"jsonrpc":"2.0","id":id,"result":page})).await;
            }
            "session.model.get" => send(write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":through.unwrap_or(head)}})).await,
            "session.methods" => serve_methods(write, &request).await,
            "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                serve_empty(write, &method, &request).await;
            }
            "session.detach" => {
                send(write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                return;
            }
            other => panic!("unexpected {other}: {request}"),
        }
    }
}

async fn load_chain(
    endpoint: std::path::PathBuf,
    cwd: String,
    server: tokio::task::JoinHandle<()>,
) -> (
    tokio::io::WriteHalf<tokio::io::DuplexStream>,
    BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
    Vec<Value>,
    Value,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let mut frames = Vec::new();
    let loaded = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(2) {
            break frame;
        }
        frames.push(frame);
    };
    (write, read, frames, loaded, stop, server)
}

#[tokio::test]
async fn a_gateway_load_page_budget_still_pages_to_the_chain_head() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let directory = json!({
        "defaultBranchId":"fourth",
        "branches":[
            {"branchId":"main","state":"open","head":10},
            {"branchId":"first","parentBranchId":"main","branchPoint":10,"state":"open","head":20},
            {"branchId":"second","parentBranchId":"first","branchPoint":20,"state":"open","head":20},
            {"branchId":"fourth","parentBranchId":"second","branchPoint":20,"state":"open","head":4}]});
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        serve_capped_chain(
            &mut read,
            &mut write,
            &daemon_cwd,
            5,
            vec![
                ("main", chain_events("main", 10)),
                ("first", chain_events("first", 20)),
                ("second", chain_events("second", 20)),
                ("fourth", chain_events("fourth", 4)),
            ],
            directory,
            "fourth",
            4,
        )
        .await;
    });
    let (mut write, mut read, frames, loaded, stop, server) =
        load_chain(endpoint, cwd, server).await;
    assert!(loaded["error"].is_null(), "{loaded}");
    let meta = &loaded["result"]["_meta"]["dim/history"];
    assert_eq!(
        meta,
        &json!({"through":54,"before":11,"complete":false}),
        "the eight-page budget leaves the root for paging: {loaded}"
    );
    let through = meta["through"].as_u64().unwrap();
    let mut before = meta["before"].as_u64().unwrap();
    let mut transcript = replayed(&frames);
    let mut id = 3;
    loop {
        let mut page_frames = Vec::new();
        send(&mut write,json!({"jsonrpc":"2.0","id":id,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":before,"through":through}})).await;
        let page = loop {
            let frame = frame(&mut read).await;
            if frame["id"] == json!(id) {
                break frame;
            }
            page_frames.push(frame);
        };
        assert!(page["error"].is_null(), "{page}");
        let mut older = replayed(&page_frames);
        older.extend(transcript);
        transcript = older;
        match page["result"]["before"].as_u64() {
            Some(next) => {
                assert!(next < before, "{page}");
                before = next;
                id += 1;
            }
            None => {
                assert_eq!(page["result"]["complete"], true, "{page}");
                break;
            }
        }
    }
    let mut expected = Vec::new();
    for branch in ["main", "first", "second", "fourth"] {
        let count = if branch == "main" {
            10
        } else if branch == "fourth" {
            4
        } else {
            20
        };
        for sequence in 1..=count {
            expected.push(format!("{branch} {sequence}"));
        }
    }
    assert_eq!(
        transcript, expected,
        "every segment arrives once and in order"
    );
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn a_gateway_load_row_budget_still_pages_to_the_chain_head() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let directory = json!({
        "defaultBranchId":"child",
        "branches":[
            {"branchId":"main","state":"open","head":130},
            {"branchId":"child","parentBranchId":"main","branchPoint":130,"state":"open","head":3}]});
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        serve_capped_chain(
            &mut read,
            &mut write,
            &daemon_cwd,
            usize::MAX,
            vec![
                ("main", chain_events("main", 130)),
                ("child", chain_events("child", 3)),
            ],
            directory,
            "child",
            3,
        )
        .await;
    });
    let (mut write, mut read, frames, loaded, stop, server) =
        load_chain(endpoint, cwd, server).await;
    assert!(loaded["error"].is_null(), "{loaded}");
    let meta = &loaded["result"]["_meta"]["dim/history"];
    assert_eq!(
        meta,
        &json!({"through":133,"before":3,"complete":false}),
        "the row budget leaves the older parent rows for paging: {loaded}"
    );
    assert_eq!(
        replayed(&frames).len(),
        131,
        "the load replays its row budget and the child"
    );
    let through = meta["through"].as_u64().unwrap();
    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":3,"through":through}})).await;
    let mut page_frames = Vec::new();
    let page = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(3) {
            break frame;
        }
        page_frames.push(frame);
    };
    assert!(page["error"].is_null(), "{page}");
    assert_eq!(
        page["result"],
        json!({"through":133,"before":null,"complete":true}),
        "paging finishes the parent: {page}"
    );
    let mut transcript = replayed(&page_frames);
    transcript.extend(replayed(&frames));
    let mut expected: Vec<String> = (1..=130).map(|s| format!("main {s}")).collect();
    for sequence in 1..=3 {
        expected.push(format!("child {sequence}"));
    }
    assert_eq!(transcript, expected, "the row budget loses nothing");
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn a_gateway_opening_append_is_delivered_once_from_load_through_paging() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("child")
                .to_owned();
            let before = request["params"]["before"].as_u64();
            let through = request["params"]["through"].as_u64();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":4,"cwd":daemon_cwd,"defaultBranch":{"branchId":"child","sequence":4}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "defaultBranchId":"child",
                    "branches":[
                        {"branchId":"main","state":"open","head":10},
                        {"branchId":"child","parentBranchId":"main","branchPoint":10,"state":"open","head":4}]}})).await,
                "session.history.display" => {
                    match (branch.as_str(), before) {
                        ("child", None) => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "items":[
                                item(3,"child-input","input","message",json!({"user":{"content":[{"type":"text","text":"child question"}]},"mode":"queue"})),
                                item(4,"child-consumed","input","consumed",json!({"input_id":"child-input"}))],
                            "through":4,"nextBefore":3,"nextAfter":4,"done":false}})).await,
                        ("child", Some(3)) => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "items":[
                                item(1,"child-start","branch","start",json!({})),
                                item(2,"child-opening","input","consumed",json!({"input_id":"parent-append"}))],
                            "through":4,"nextBefore":1,"nextAfter":4,"done":true}})).await,
                        ("main", None) => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "items":[
                                item(8,"parent-append","input","message",json!({"user":{"content":[{"type":"text","text":"parent append"}]},"mode":"append"})),
                                item(9,"parent-text","step","text",json!({"turn_id":"t0","request_id":"r0","delta":"parent answer"}))],
                            "through":10,"nextBefore":1,"nextAfter":10,"done":true}})).await,
                        other => panic!("unexpected page {other:?}: {request}"),
                    }
                }
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":through.unwrap_or(4)}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let mut frames = Vec::new();
    let loaded = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(2) {
            break frame;
        }
        frames.push(frame);
    };
    assert!(loaded["error"].is_null(), "{loaded}");
    assert_eq!(
        loaded["result"]["_meta"]["dim/history"],
        json!({"through":14,"before":13,"complete":false}),
        "the child window hides the opening batch: {loaded}"
    );
    assert_eq!(
        update_text(&frames, "user_message_chunk"),
        ["child question"]
    );
    frames.clear();
    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":13,"through":14}})).await;
    let mut opening_frames = Vec::new();
    let opening = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(3) {
            break frame;
        }
        opening_frames.push(frame);
    };
    assert!(opening["error"].is_null(), "{opening}");
    assert_eq!(
        opening["result"],
        json!({"through":14,"before":11,"complete":false}),
        "{opening}"
    );
    assert_eq!(
        update_text(&opening_frames, "user_message_chunk"),
        ["parent append"],
        "the opening page delivers the inherited append: {opening_frames:?}"
    );
    send(&mut write,json!({"jsonrpc":"2.0","id":4,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":11,"through":14}})).await;
    let mut parent_frames = Vec::new();
    let parent = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(4) {
            break frame;
        }
        parent_frames.push(frame);
    };
    assert_eq!(
        parent["result"],
        json!({"through":14,"before":null,"complete":true}),
        "{parent}"
    );
    assert_eq!(
        update_text(&parent_frames, "user_message_chunk"),
        Vec::<String>::new(),
        "the parent page never repeats the append: {parent_frames:?}"
    );
    assert_eq!(
        update_text(&parent_frames, "agent_message_chunk"),
        ["parent answer"]
    );
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn a_gateway_ancestor_pages_never_leave_an_unfinished_card() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let directory = json!({
        "defaultBranchId":"child",
        "branches":[
            {"branchId":"main","state":"open","head":60},
            {"branchId":"child","parentBranchId":"main","branchPoint":60,"state":"open","head":2}]});
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        let mut main = vec![
            item(
                1,
                "run-start",
                "exec",
                "started",
                json!({"turn_id":"t1","request_id":"r1","call_id":"c-run","task_id":"run","description":"run","output_path":"/tmp/run"}),
            ),
            item(
                2,
                "compact-start",
                "context",
                "compaction-start",
                json!({"through":2,"trigger":"manual","strategy":"summary"}),
            ),
            item(
                3,
                "ask",
                "collaboration",
                "request",
                json!({"turn_id":"t1","request_id":"r1","call_id":"c-ask","target":{"kind":"member","agent_id":"member","session_id":"member-session"},"prompt":"ask"}),
            ),
        ];
        for sequence in 4..=54 {
            main.push(item(
                sequence,
                &format!("fill-{sequence}"),
                "step",
                "text",
                json!({"turn_id":"t1","request_id":format!("r-{sequence}"),"delta":format!("fill {sequence}")}),
            ));
        }
        main.push(item(
            55,
            "run-end",
            "exec",
            "ended",
            json!({"task_id":"run","status":"completed","result":{"content":"done"}}),
        ));
        main.push(item(
            56,
            "compact-end",
            "display",
            "compaction",
            json!({"start":2,"strategy":"summary"}),
        ));
        main.push(item(57, "answer", "collaboration", "result", json!({"request_event_id":"ask","agent_id":"member","session_id":"member-session","text":"done","status":"completed"})));
        main.push(item(
            58,
            "tail",
            "step",
            "text",
            json!({"turn_id":"t1","request_id":"r-tail","delta":"tail"}),
        ));
        main.push(item(
            59,
            "more",
            "step",
            "text",
            json!({"turn_id":"t1","request_id":"r-more","delta":"more"}),
        ));
        main.push(item(
            60,
            "last",
            "step",
            "text",
            json!({"turn_id":"t1","request_id":"r-last","delta":"last"}),
        ));
        serve_capped_chain(
            &mut read,
            &mut write,
            &daemon_cwd,
            6,
            vec![("main", main), ("child", chain_events("child", 2))],
            directory,
            "child",
            2,
        )
        .await;
    });
    let (mut write, mut read, frames, loaded, stop, server) =
        load_chain(endpoint, cwd, server).await;
    assert!(loaded["error"].is_null(), "{loaded}");
    assert_eq!(
        loaded["result"]["_meta"]["dim/history"],
        json!({"through":62,"before":13,"complete":false}),
        "the load reads only the newer parent pages: {loaded}"
    );
    let progress = |frames: &[Value]| {
        frames
            .iter()
            .filter_map(|frame| {
                let update = &frame["params"]["update"];
                (update["status"] == json!("in_progress")).then(|| update.clone())
            })
            .collect::<Vec<_>>()
    };
    assert!(
        progress(&frames).is_empty(),
        "a start whose end is on another page never spins: {:?}",
        progress(&frames)
    );
    let through = loaded["result"]["_meta"]["dim/history"]["through"]
        .as_u64()
        .unwrap();
    let mut page_frames = Vec::new();
    let mut before = loaded["result"]["_meta"]["dim/history"]["before"]
        .as_u64()
        .unwrap();
    let mut id = 3;
    loop {
        send(&mut write,json!({"jsonrpc":"2.0","id":id,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":before,"through":through}})).await;
        let page = loop {
            let frame = frame(&mut read).await;
            if frame["id"] == json!(id) {
                break frame;
            }
            page_frames.push(frame);
        };
        assert!(page["error"].is_null(), "{page}");
        assert_eq!(page["result"]["through"], json!(62));
        match page["result"]["before"].as_u64() {
            Some(next) => {
                assert!(next < before, "{page}");
                before = next;
                id += 1;
            }
            None => {
                assert_eq!(page["result"]["complete"], json!(true), "{page}");
                break;
            }
        }
    }
    assert!(
        progress(&page_frames).is_empty(),
        "starts without a terminal never become running cards: {:?}",
        progress(&page_frames)
    );
    let expected: Vec<String> = (7..=12)
        .chain(4..=6)
        .map(|sequence| format!("fill {sequence}"))
        .collect();
    assert_eq!(update_text(&page_frames, "agent_message_chunk"), expected);
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gateway_opening_append_is_replaced_once_across_paging_and_a_moved_reconnect() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let (close, close_now) = oneshot::channel();
    let server = tokio::spawn(async move {
        let mut close_now = close_now;
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, FEATURES)).await;
        loop {
            tokio::select! {
                _ = &mut close_now => break,
                request = read_frame(&mut read) => {
                    let Some(request) = request else { break };
                    let method = request["method"].as_str().unwrap_or_default().to_owned();
                    let branch = request["params"]["branchId"].as_str().unwrap_or_default().to_owned();
                    let before = request["params"]["before"].as_u64();
                    let id = request["id"].clone();
                    match method.as_str() {
                        "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":6,"cwd":daemon_cwd,"defaultBranch":{"branchId":"child","sequence":6}}})).await,
                        "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "defaultBranchId":"child",
                            "branches":[
                                {"branchId":"main","state":"open","head":10},
                                {"branchId":"child","parentBranchId":"main","branchPoint":10,"state":"open","head":6},
                                {"branchId":"other","parentBranchId":"main","branchPoint":10,"state":"open","head":3}]}})).await,
                        "session.history" => match (branch.as_str(), before) {
                            ("child", None) => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                                "events":[
                                    item(2,"child-opening","input","consumed",json!({"input_id":"parent-append"})),
                                    item(3,"child-input","input","message",json!({"user":{"content":[{"type":"text","text":"child question"}]},"mode":"queue"})),
                                    item(4,"child-consumed","input","consumed",json!({"input_id":"child-input"})),
                                    item(5,"child-answer","step","text",json!({"turn_id":"t2","request_id":"r2","delta":"child answer"}))],
                                "through":6,"nextBefore":2,"nextAfter":6,"done":false}})).await,
                            ("child", Some(2)) => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                                "events":[item(1,"child-start","branch","start",json!({}))],
                                "through":6,"nextBefore":1,"nextAfter":6,"done":true}})).await,
                            ("main", None) => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                                "events":[
                                    item(1,"parent-append","input","message",json!({"user":{"content":[{"type":"text","text":"parent append"}]},"mode":"append"})),
                                    item(2,"main-2","step","text",json!({"turn_id":"t0","request_id":"r-2","delta":"main 2"})),
                                    item(3,"main-3","step","text",json!({"turn_id":"t0","request_id":"r-3","delta":"main 3"}))],
                                "through":10,"nextBefore":1,"nextAfter":10,"done":true}})).await,
                            other => panic!("unexpected page {other:?}: {request}"),
                        },
                        "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":6}})).await,
                        "session.methods" => serve_methods(&mut write, &request).await,
                        "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                            serve_empty(&mut write, &method, &request).await;
                        }
                        "session.detach" => {
                            send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                            break;
                        }
                        other => panic!("unexpected {other}: {request}"),
                    }
                }
            }
        }
        drop(read);
        drop(write);
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, FEATURES)).await;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":3,"cwd":daemon_cwd,"defaultBranch":{"branchId":"other","sequence":3}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "defaultBranchId":"other",
                    "branches":[
                        {"branchId":"main","state":"open","head":10},
                        {"branchId":"other","parentBranchId":"main","branchPoint":10,"state":"open","head":3}]}})).await,
                "session.history" => {
                    if branch == "main" {
                        assert_eq!(
                            request["params"]["limit"],
                            json!(4096),
                            "a reconnect may look up a body but never replay an ancestor: {request}"
                        );
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "events":[item(1,"parent-append","input","message",json!({"user":{"content":[{"type":"text","text":"parent append"}]},"mode":"append"}))],
                            "through":10,"nextBefore":1,"nextAfter":10,"done":true}})).await;
                    } else {
                        assert_eq!(branch, "other", "{request}");
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "events":[
                                item(1,"other-opening","input","consumed",json!({"input_id":"parent-append"})),
                                item(2,"other-2","step","text",json!({"turn_id":"t3","request_id":"r-o2","delta":"other 2"})),
                                item(3,"other-3","step","text",json!({"turn_id":"t3","request_id":"r-o3","delta":"other 3"}))],
                            "through":3,"nextBefore":1,"nextAfter":3,"done":true}})).await;
                    }
                }
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":3}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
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
    let (peer, transport) = tokio::io::duplex(64 * 1024);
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
    let root = rutis::Ctx::root().unwrap();
    let mounted = root.plugin(gateway);
    (&mounted).await.unwrap();
    let (read, mut write) = tokio::io::split(peer);
    let mut read = BufReader::new(read);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let mut frames = Vec::new();
    let loaded = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(2) {
            break frame;
        }
        frames.push(frame);
    };
    assert!(loaded["error"].is_null(), "{loaded}");
    assert_eq!(
        loaded["result"]["_meta"]["dim/history"],
        json!({"through":16,"before":12,"complete":false}),
        "{loaded}"
    );
    assert_eq!(
        update_text(&frames, "user_message_chunk"),
        ["parent append", "child question"],
        "the load delivers the inherited opening once: {frames:?}"
    );
    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":12,"through":16}})).await;
    let mut page_frames = Vec::new();
    let page = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(3) {
            break frame;
        }
        page_frames.push(frame);
    };
    assert!(page["error"].is_null(), "{page}");
    assert_eq!(
        page["result"],
        json!({"through":16,"before":null,"complete":true}),
        "{page}"
    );
    assert!(
        update_text(&page_frames, "user_message_chunk").is_empty(),
        "the parent page never repeats the opening: {page_frames:?}"
    );
    close.send(()).unwrap();
    let recovered = recovered_frames(&mut read).await;
    assert_eq!(
        update_text(&recovered, "user_message_chunk"),
        ["parent append"],
        "the replaced line shows its inherited opening once: {recovered:?}"
    );
    assert_eq!(
        update_text(&recovered, "agent_message_chunk"),
        ["other 2", "other 3"],
        "{recovered:?}"
    );
    drop(read);
    let _ = write.shutdown().await;
    let _ = tokio::time::timeout(Duration::from_secs(5), finished).await;
    mounted.dispose().await.unwrap();
    root.shutdown().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn a_gateway_load_page_failure_leaves_the_page_top_for_paging() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, FEATURES)).await;
        let mut main_reads = 0;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("child")
                .to_owned();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":1,"cwd":daemon_cwd,"defaultBranch":{"branchId":"child","sequence":1}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "defaultBranchId":"child",
                    "branches":[
                        {"branchId":"main","state":"open","head":5},
                        {"branchId":"child","parentBranchId":"main","branchPoint":5,"state":"open","head":1}]}})).await,
                "session.history" => {
                    if branch == "main" {
                        main_reads += 1;
                        if main_reads == 1 {
                            send(&mut write,json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"History is temporarily unavailable","data":{"appError":"history_unavailable"}}})).await;
                        } else {
                            send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                                "events":(1..=5).map(|sequence| item(
                                    sequence,
                                    &format!("m-{sequence}"),
                                    "step",
                                    "text",
                                    json!({"turn_id":"t1","request_id":format!("r-{sequence}"),"delta":format!("main {sequence}")}))).collect::<Vec<_>>(),
                                "through":5,"nextBefore":1,"nextAfter":5,"done":true}})).await;
                        }
                    } else {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "events":[item(1,"child-text","step","text",json!({"turn_id":"t2","request_id":"r2","delta":"child"}))],
                            "through":1,"nextBefore":1,"nextAfter":1,"done":true}})).await;
                    }
                }
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":6}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let loaded = reply(&mut read, 2).await;
    assert!(loaded["error"].is_null(), "{loaded}");
    assert_eq!(
        loaded["result"]["_meta"]["dim/history"],
        json!({"through":6,"before":6,"complete":false}),
        "the failed page leaves its top as the cursor: {loaded}"
    );
    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":6,"through":6}})).await;
    let page = reply(&mut read, 3).await;
    assert_eq!(
        page["result"],
        json!({"through":6,"before":null,"complete":true}),
        "paging continues past the failed page: {page}"
    );
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn a_gateway_load_keeps_a_turn_across_pages_of_one_ancestor() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, FEATURES)).await;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("child")
                .to_owned();
            let before = request["params"]["before"].as_u64();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":1,"cwd":daemon_cwd,"defaultBranch":{"branchId":"child","sequence":1}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "defaultBranchId":"child",
                    "branches":[
                        {"branchId":"main","state":"open","head":5},
                        {"branchId":"child","parentBranchId":"main","branchPoint":5,"state":"open","head":1}]}})).await,
                "session.history" => {
                    if branch == "main" {
                        let events = match before {
                            None => vec![
                                item(3,"question","input","message",json!({"user":{"content":[{"type":"text","text":"question"}]},"mode":"queue"})),
                                item(4,"question-consumed","input","consumed",json!({"input_id":"question"})),
                                item(5,"compact","display","compaction",json!({"start":5,"strategy":"summary"})),
                            ],
                            Some(3) => vec![
                                item(1,"turn-start","turn","start",json!({"turn_id":"t1"})),
                                item(2,"text-a","step","text",json!({"turn_id":"t1","request_id":"r1","delta":"answer a"})),
                            ],
                            other => panic!("unexpected main page {other:?}: {request}"),
                        };
                        let next = if before.is_none() { 3 } else { 1 };
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "events":events,"through":5,"nextBefore":next,"nextAfter":5,"done":before.is_some()}})).await;
                    } else {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "events":[item(1,"child-text","step","text",json!({"turn_id":"t2","request_id":"r2","delta":"child"}))],
                            "through":1,"nextBefore":1,"nextAfter":1,"done":true}})).await;
                    }
                }
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":6}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let mut frames = Vec::new();
    let loaded = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(2) {
            break frame;
        }
        frames.push(frame);
    };
    assert!(loaded["error"].is_null(), "{loaded}");
    let question = frames
        .iter()
        .find(|frame| {
            frame["params"]["update"]["sessionUpdate"] == json!("user_message_chunk")
                && frame["params"]["update"]["content"]["text"] == json!("question")
        })
        .expect("the newer page is replayed");
    assert_eq!(
        question["params"]["update"]["_meta"]["lody"]["turnId"],
        json!("t1"),
        "a turn that starts on an older page keeps its id on the newer page: {question}"
    );
    assert!(
        frames.iter().any(|frame| {
            let update = &frame["params"]["update"];
            update["sessionUpdate"] == json!("tool_call")
                && update["title"] == json!("Context compaction")
                && update["status"] == json!("completed")
        }),
        "a compaction terminal alone still makes a complete card: {frames:?}"
    );
    assert!(
        frames.iter().all(
            |frame| frame["params"]["update"]["status"] != json!("in_progress")
                || frame["params"]["update"]["title"] != json!("Context compaction")
        ),
        "no compaction card starts running: {frames:?}"
    );
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn a_gateway_empty_live_page_keeps_its_through_for_the_next_page() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, FEATURES)).await;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("child")
                .to_owned();
            let before = request["params"]["before"].as_u64();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":3,"cwd":daemon_cwd,"defaultBranch":{"branchId":"child","sequence":3}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "defaultBranchId":"child",
                    "branches":[
                        {"branchId":"main","state":"open","head":3},
                        {"branchId":"child","parentBranchId":"main","branchPoint":3,"state":"open","head":3}]}})).await,
                "session.history" => {
                    assert_eq!(branch, "child", "{request}");
                    match before {
                        None => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "events":[item(3,"child-start","branch","start",json!({}))],
                            "through":3,"nextBefore":3,"nextAfter":3,"done":false}})).await,
                        Some(3) => {
                            assert_eq!(
                                request["params"]["through"],
                                json!(3),
                                "the empty live page pins the snapshot for its continuation: {request}"
                            );
                            send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                                "events":[item(2,"child-text","step","text",json!({"turn_id":"t","request_id":"r","delta":"child text"}))],
                                "through":3,"nextBefore":2,"nextAfter":3,"done":false}})).await;
                        }
                        other => panic!("unexpected child page {other:?}: {request}"),
                    }
                }
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":3}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let loaded = reply(&mut read, 2).await;
    assert!(loaded["error"].is_null(), "{loaded}");
    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"limit":64}})).await;
    let page = reply(&mut read, 3).await;
    assert_eq!(
        page["result"],
        json!({"through":6,"before":5,"complete":false}),
        "the continuation keeps the first page's through: {page}"
    );
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn a_gateway_keeps_a_found_body_when_an_older_lookup_fails() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, FEATURES)).await;
        let mut main_reads = 0;
        let mut child_lookups = 0;
        let mut child_windows = 0;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("child")
                .to_owned();
            let before = request["params"]["before"].as_u64();
            let limit = request["params"]["limit"].as_u64().unwrap_or(0);
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":24,"cwd":daemon_cwd,"defaultBranch":{"branchId":"child","sequence":24}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "defaultBranchId":"child",
                    "branches":[
                        {"branchId":"main","state":"open","head":10},
                        {"branchId":"child","parentBranchId":"main","branchPoint":10,"state":"open","head":24}]}})).await,
                "session.history" => {
                    if branch == "main" {
                        main_reads += 1;
                        if main_reads == 1 {
                            send(&mut write,json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"History is temporarily unavailable","data":{"appError":"history_unavailable"}}})).await;
                        } else {
                            send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                                "events":[item(5,"a-body","input","message",json!({"user":{"content":[{"type":"text","text":"A body"}]},"mode":"queue"}))],
                                "through":10,"nextBefore":1,"nextAfter":10,"done":true}})).await;
                        }
                    } else if limit == 4096 {
                        child_lookups += 1;
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "events":[
                                item(1,"child-start","branch","start",json!({})),
                                item(9,"b-body","input","message",json!({"user":{"content":[{"type":"text","text":"B body"}]},"mode":"queue"}))],
                            "through":24,"nextBefore":1,"nextAfter":24,"done":true}})).await;
                    } else if before.is_none() {
                        child_windows += 1;
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "events":[
                                item(10,"a-consumed","input","consumed",json!({"input_id":"a-body"})),
                                item(20,"b-consumed","input","consumed",json!({"input_id":"b-body"})),
                                item(24,"child-text","step","text",json!({"turn_id":"t2","request_id":"r2","delta":"child tail"}))],
                            "through":24,"nextBefore":10,"nextAfter":24,"done":false}})).await;
                    } else {
                        assert_eq!(before, Some(11), "{request}");
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "events":[
                                item(1,"child-start","branch","start",json!({})),
                                item(9,"b-body","input","message",json!({"user":{"content":[{"type":"text","text":"B body"}]},"mode":"queue"})),
                                item(10,"a-consumed","input","consumed",json!({"input_id":"a-body"}))],
                            "through":24,"nextBefore":1,"nextAfter":24,"done":true}})).await;
                    }
                }
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":34}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    assert_eq!(child_lookups, 1, "a finished segment is not looked up again");
                    assert_eq!(child_windows, 1, "{request}");
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let mut frames = Vec::new();
    let loaded = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(2) {
            break frame;
        }
        frames.push(frame);
    };
    assert!(loaded["error"].is_null(), "{loaded}");
    assert_eq!(
        loaded["result"]["_meta"]["dim/history"],
        json!({"through":34,"before":21,"complete":false}),
        "the failed lookup leaves a cursor at the unresolved consumption: {loaded}"
    );
    assert_eq!(
        update_text(&frames, "user_message_chunk"),
        ["B body"],
        "the body found before the failure still shows once: {frames:?}"
    );
    let mut page_frames = Vec::new();
    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":21,"through":34}})).await;
    let page = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(3) {
            break frame;
        }
        page_frames.push(frame);
    };
    assert!(page["error"].is_null(), "{page}");
    assert_eq!(
        page["result"],
        json!({"through":34,"before":11,"complete":false}),
        "{page}"
    );
    assert_eq!(
        update_text(&page_frames, "user_message_chunk"),
        ["A body"],
        "paging retries the missing body without repeating the found one: {page_frames:?}"
    );
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

struct FakeTimeline {
    items: Vec<Value>,
    batches: Vec<(u64, u64)>,
}

impl FakeTimeline {
    fn single(items: Vec<Value>) -> Self {
        let batches = items
            .iter()
            .map(|item| {
                let sequence = item["sequence"].as_u64().unwrap();
                (sequence, sequence)
            })
            .collect();
        Self { items, batches }
    }

    fn batched(items: Vec<Value>, batches: &[(u64, u64)]) -> Self {
        Self {
            items,
            batches: batches.to_vec(),
        }
    }

    fn page(&self, args: &Value) -> Value {
        let sequence = |item: &Value| item["sequence"].as_u64().unwrap();
        let through = args["through"]
            .as_u64()
            .unwrap_or_else(|| self.items.iter().map(sequence).max().unwrap_or(0));
        let before = args["before"].as_u64();
        let limit = args["limit"].as_u64().unwrap_or(256) as usize;
        let tail = args["tail"] == true;
        let transcript = args["transcript"] == true;
        let latest = args["latestTurn"] == true;
        if before.is_none() && !tail && !transcript && !latest {
            let after = args["after"].as_u64().unwrap_or(0);
            let events: Vec<Value> = self
                .items
                .iter()
                .filter(|item| sequence(item) > after && sequence(item) <= through)
                .take(limit)
                .cloned()
                .collect();
            let next_after = events.last().map_or(after, sequence);
            let done = events.len() < limit;
            return json!({
                "items": events,
                "through": through,
                "nextAfter": next_after,
                "done": done
            });
        }
        let mut top = before.unwrap_or(through + 1).saturating_sub(1).min(through);
        if !tail
            && !transcript
            && !latest
            && let Some((start, _)) = self
                .batches
                .iter()
                .find(|(start, end)| *start <= top && top < *end)
        {
            top = start.saturating_sub(1);
        }
        let mut selected: Vec<Value> = self
            .items
            .iter()
            .filter(|item| sequence(item) <= top)
            .cloned()
            .collect();
        let start = selected.len().saturating_sub(limit);
        let next_before = selected.get(start).map_or(1, sequence);
        selected.drain(..start);
        json!({
            "items": selected,
            "through": through,
            "nextBefore": next_before,
            "nextAfter": through,
            "done": next_before <= 1
        })
    }
}

#[tokio::test]
async fn a_gateway_long_parent_backfills_a_late_append_from_the_cut() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let mut parent = (1..5000)
        .map(|sequence| {
            item(
                sequence,
                &format!("parent-{sequence}"),
                "step",
                "text",
                json!({"turn_id":"t","request_id":format!("r-{sequence}"),"delta":format!("parent {sequence}")}),
            )
        })
        .collect::<Vec<_>>();
    parent.push(item(
        5000,
        "late-append",
        "input",
        "message",
        json!({"user":{"content":[{"type":"text","text":"late append"}]},"mode":"append"}),
    ));
    let parent = FakeTimeline::single(parent);
    let mut child = vec![item(
        1,
        "child-opening",
        "input",
        "consumed",
        json!({"input_id":"late-append"}),
    )];
    child.extend((2..=14).map(|sequence| {
        item(
            sequence,
            &format!("child-{sequence}"),
            "step",
            "text",
            json!({"turn_id":"t2","request_id":format!("r2-{sequence}"),"delta":format!("child {sequence}")}),
        )
    }));
    let child = FakeTimeline::single(child);
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("second")
                .to_owned();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":14,"cwd":daemon_cwd,"defaultBranch":{"branchId":"second","sequence":14}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "defaultBranchId":"second",
                    "branches":[
                        {"branchId":"main","state":"open","head":5000},
                        {"branchId":"second","parentBranchId":"main","branchPoint":5000,"state":"open","head":14}]}})).await,
                "session.history.display" => {
                    let page = if branch == "main" { parent.page(&request["params"]) } else { child.page(&request["params"]) };
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":page})).await;
                }
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":request["params"]["through"]}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let mut frames = Vec::new();
    let mut meta = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(2) {
            assert!(frame["error"].is_null(), "{frame}");
            break frame["result"]["_meta"]["dim/history"].clone();
        }
        frames.push(frame);
    };
    assert_eq!(
        update_text(&frames, "user_message_chunk"),
        ["late append"],
        "the cut-side backfill reads the newest parent page: {frames:?}"
    );
    let mut id = 3;
    while let Some(before) = meta["before"].as_u64() {
        send(&mut write,json!({"jsonrpc":"2.0","id":id,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":before,"through":meta["through"]}})).await;
        loop {
            let frame = frame(&mut read).await;
            if frame["id"] == json!(id) {
                assert!(frame["error"].is_null(), "{frame}");
                meta = frame["result"].clone();
                break;
            }
            frames.push(frame);
        }
        id += 1;
    }
    assert_eq!(meta["complete"], json!(true), "{meta}");
    assert_eq!(
        update_text(&frames, "user_message_chunk")
            .iter()
            .filter(|text| *text == "late append")
            .count(),
        1,
        "the opening append is delivered once: {frames:?}"
    );
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn a_gateway_backfill_includes_a_body_inside_the_pages_batch() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let mut events = vec![
        item(5, "turn-start", "turn", "start", json!({"turn_id":"t"})),
        item(
            6,
            "question",
            "input",
            "message",
            json!({"user":{"content":[{"type":"text","text":"B"}]},"mode":"queue"}),
        ),
        item(
            7,
            "consumed",
            "input",
            "consumed",
            json!({"input_id":"question"}),
        ),
        item(8, "model-start", "model", "start", json!({})),
    ];
    events.extend((9..=114).map(|sequence| {
        item(
            sequence,
            &format!("answer-{sequence}"),
            "step",
            "text",
            json!({"turn_id":"t","request_id":"r","delta":format!("answer {sequence}")}),
        )
    }));
    let timeline = FakeTimeline::batched(events, &[(5, 8)]);
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":114,"cwd":daemon_cwd,"defaultBranch":{"branchId":"child","sequence":114}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "defaultBranchId":"child",
                    "branches":[
                        {"branchId":"main","state":"open","head":0},
                        {"branchId":"child","parentBranchId":"main","branchPoint":0,"state":"open","head":114}]}})).await,
                "session.history.display" => {
                    let args = &request["params"];
                    let page = if args["before"].is_null() {
                        let items: Vec<Value> = timeline
                            .items
                            .iter()
                            .filter(|item| item["sequence"].as_u64().unwrap() >= 7)
                            .cloned()
                            .collect();
                        json!({"items":items,"through":114,"nextBefore":7,"nextAfter":114,"done":false})
                    } else {
                        timeline.page(args)
                    };
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":page})).await;
                }
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":"child","through":request["params"]["through"]}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let mut frames = Vec::new();
    let loaded = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(2) {
            break frame;
        }
        frames.push(frame);
    };
    assert!(loaded["error"].is_null(), "{loaded}");
    assert_eq!(
        loaded["result"]["_meta"]["dim/history"],
        json!({"through":114,"before":7,"complete":false}),
        "{loaded}"
    );
    assert_eq!(
        update_text(&frames, "user_message_chunk"),
        ["B"],
        "the backfill starts below the page and includes the batch body: {frames:?}"
    );
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn a_gateway_trim_keeps_a_body_from_the_trimmed_window() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let timeline = FakeTimeline::single(vec![
        item(
            30,
            "b-input",
            "input",
            "message",
            json!({"user":{"content":[{"type":"text","text":"B"}]},"mode":"queue"}),
        ),
        item(
            31,
            "b-applied",
            "input",
            "applied",
            json!({"input_id":"b-input","mode":"queue"}),
        ),
        item(32, "turn-start", "turn", "start", json!({"turn_id":"t"})),
        item(
            33,
            "consume-a",
            "input",
            "consumed",
            json!({"input_id":"a-input"}),
        ),
        item(
            34,
            "consume-b",
            "input",
            "consumed",
            json!({"input_id":"b-input"}),
        ),
        item(
            38,
            "answer",
            "step",
            "text",
            json!({"turn_id":"t","request_id":"r","delta":"answer"}),
        ),
        item(
            40,
            "later",
            "step",
            "text",
            json!({"turn_id":"t","request_id":"r2","delta":"later"}),
        ),
    ]);
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("child")
                .to_owned();
            let args = &request["params"];
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":40,"cwd":daemon_cwd,"defaultBranch":{"branchId":"child","sequence":40}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "defaultBranchId":"child",
                    "branches":[
                        {"branchId":"main","state":"open","head":11},
                        {"branchId":"child","parentBranchId":"main","branchPoint":11,"state":"open","head":40}]}})).await,
                "session.history.display" => {
                    if branch == "main" {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"History is temporarily unavailable","data":{"appError":"history_unavailable"}}})).await;
                    } else if args["before"].is_null() {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "items":[
                                item(30,"b-input","input","message",json!({"user":{"content":[{"type":"text","text":"B"}]},"mode":"queue"})),
                                item(31,"b-applied","input","applied",json!({"input_id":"b-input","mode":"queue"})),
                                item(32,"turn-start","turn","start",json!({"turn_id":"t"})),
                                item(33,"consume-a","input","consumed",json!({"input_id":"a-input"})),
                                item(34,"consume-b","input","consumed",json!({"input_id":"b-input"})),
                                item(38,"answer","step","text",json!({"turn_id":"t","request_id":"r","delta":"answer"})),
                                item(40,"later","step","text",json!({"turn_id":"t","request_id":"r2","delta":"later"}))],
                            "through":40,"nextBefore":30,"nextAfter":40,"done":false}})).await;
                    } else {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":timeline.page(args)})).await;
                    }
                }
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":40}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let mut frames = Vec::new();
    let loaded = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(2) {
            break frame;
        }
        frames.push(frame);
    };
    assert!(loaded["error"].is_null(), "{loaded}");
    assert_eq!(
        loaded["result"]["_meta"]["dim/history"],
        json!({"through":51,"before":45,"complete":false}),
        "{loaded}"
    );
    assert_eq!(
        update_text(&frames, "user_message_chunk"),
        ["B"],
        "the body in the trimmed window stays usable: {frames:?}"
    );
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn a_gateway_old_snapshot_does_not_close_a_newer_gap() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let timeline = FakeTimeline::single(
        (1..=114)
            .map(|sequence| {
                item(
                    sequence,
                    &format!("child-{sequence}"),
                    "step",
                    "text",
                    json!({"turn_id":"t","request_id":format!("r-{sequence}"),"delta":format!("child {sequence}")}),
                )
            })
            .collect(),
    );
    let (disconnect, wait_disconnect) = oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        let mut wait_disconnect = Some(wait_disconnect);
        for _ in 0..2 {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut read = BufReader::new(read);
            let hello = frame(&mut read).await;
            send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
            while let Some(request) = read_frame(&mut read).await {
                let method = request["method"].as_str().unwrap_or_default().to_owned();
                let branch = request["params"]["branchId"]
                    .as_str()
                    .unwrap_or("child")
                    .to_owned();
                let args = &request["params"];
                let id = request["id"].clone();
                match method.as_str() {
                    "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":114,"cwd":daemon_cwd,"defaultBranch":{"branchId":"child","sequence":114}}})).await,
                    "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                        "defaultBranchId":"child",
                        "branches":[
                            {"branchId":"main","state":"open","head":100},
                            {"branchId":"child","parentBranchId":"main","branchPoint":100,"state":"open","head":114}]}})).await,
                    "session.history.display" => {
                        assert_eq!(branch, "child", "{request}");
                        let page = if args["before"].is_null() && args["through"].is_null() {
                            json!({"items":timeline.items.iter().filter(|item| item["sequence"].as_u64().unwrap() >= 91).cloned().collect::<Vec<_>>(),
                                "through":114,"nextBefore":91,"nextAfter":114,"done":false})
                        } else {
                            timeline.page(args)
                        };
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":page})).await;
                        if args["through"].as_u64().is_some()
                            && args["before"].is_null()
                            && let Some(wait) = wait_disconnect.take()
                        {
                            let _ = wait.await;
                            break;
                        }
                    }
                    "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":114}})).await,
                    "session.methods" => serve_methods(&mut write, &request).await,
                    "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                        serve_empty(&mut write, &method, &request).await;
                    }
                    "session.detach" => {
                        send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                        break;
                    }
                    other => panic!("unexpected {other}: {request}"),
                }
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let mut frames = Vec::new();
    let loaded = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(2) {
            break frame;
        }
        frames.push(frame);
    };
    assert!(loaded["error"].is_null(), "{loaded}");
    assert_eq!(
        loaded["result"]["_meta"]["dim/history"],
        json!({"through":214,"before":191,"complete":false}),
        "{loaded}"
    );
    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"through":114,"limit":256}})).await;
    let page = reply(&mut read, 3).await;
    assert_eq!(page["result"]["before"], 101, "{page}");
    disconnect.send(()).unwrap();
    let recovered = recovered_frames(&mut read).await;
    let meta = &recovered.last().unwrap()["params"]["update"]["_meta"]["dim/history"];
    assert_eq!(
        meta["before"], 191,
        "the older snapshot does not close the gap: {meta}"
    );
    let _ = frames;
    drop((read, write));
    stop.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn a_gateway_load_resolves_a_delegation_across_adjacent_pages() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let delegation = delegation_parent_items();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("second")
                .to_owned();
            let before = request["params"]["before"].as_u64();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":3,"cwd":daemon_cwd,"defaultBranch":{"branchId":"second","sequence":3}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "defaultBranchId":"second",
                    "branches":[
                        {"branchId":"main","state":"open","head":11},
                        {"branchId":"second","parentBranchId":"main","branchPoint":11,"state":"open","head":3}]}})).await,
                "session.history.display" => {
                    let page = if branch == "second" {
                        json!({"items":[
                            item(1,"child-1","step","text",json!({"turn_id":"t2","request_id":"r2","delta":"child 1"})),
                            item(2,"child-2","step","text",json!({"turn_id":"t2","request_id":"r2","delta":"child 2"})),
                            item(3,"child-3","step","text",json!({"turn_id":"t2","request_id":"r2","delta":"child 3"}))],
                            "through":3,"nextBefore":1,"nextAfter":3,"done":true})
                    } else {
                        match before {
                            None => json!({"items":[delegation[6].clone()],"through":11,"nextBefore":7,"nextAfter":11,"done":false}),
                            Some(7) => json!({"items":[delegation[4].clone(),delegation[5].clone()],"through":11,"nextBefore":5,"nextAfter":11,"done":false}),
                            Some(5) => json!({"items":[delegation[0].clone(),delegation[1].clone(),delegation[2].clone(),delegation[3].clone()],"through":11,"nextBefore":1,"nextAfter":11,"done":true}),
                            other => panic!("unexpected page {other:?}: {request}"),
                        }
                    };
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":page})).await;
                }
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":3}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{"_meta":{"lody":{"subagentEvents":{"version":1}}}}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let mut frames = Vec::new();
    let loaded = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(2) {
            break frame;
        }
        frames.push(frame);
    };
    assert!(loaded["error"].is_null(), "{loaded}");
    let completed = frames
        .iter()
        .filter(|frame| {
            frame["method"] == "_lody/subagents/event"
                && frame["params"]["runId"]
                    .as_str()
                    .is_some_and(|id| id.contains("done-request"))
                && frame["params"]["snapshot"]["state"] == "completed"
        })
        .count();
    assert_eq!(completed, 1, "{frames:?}");
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn a_gateway_does_not_trim_at_a_body_absent_from_the_whole_chain() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let args = &request["params"];
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":40,"cwd":daemon_cwd,"defaultBranch":{"branchId":"child","sequence":40}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "defaultBranchId":"child",
                    "branches":[
                        {"branchId":"main","state":"open","head":0},
                        {"branchId":"child","parentBranchId":"main","branchPoint":0,"state":"open","head":40}]}})).await,
                "session.history.display" => {
                    let page = if args["before"].is_null() {
                        json!({"items":[
                            item(30,"window-text","step","text",json!({"turn_id":"t","request_id":"r","delta":"window"})),
                            item(33,"ghost-consumed","input","consumed",json!({"input_id":"ghost"})),
                            item(38,"answer","step","text",json!({"turn_id":"t","request_id":"r2","delta":"answer"}))],
                            "through":40,"nextBefore":30,"nextAfter":40,"done":false})
                    } else {
                        json!({"items":[],"through":40,"nextBefore":1,"nextAfter":40,"done":true})
                    };
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":page})).await;
                }
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":"child","through":40}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let mut frames = Vec::new();
    let loaded = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(2) {
            break frame;
        }
        frames.push(frame);
    };
    assert!(loaded["error"].is_null(), "{loaded}");
    assert_eq!(
        loaded["result"]["_meta"]["dim/history"],
        json!({"through":40,"before":30,"complete":false}),
        "an absent body leaves the window's own cursor: {loaded}"
    );
    assert!(
        update_text(&frames, "user_message_chunk").is_empty(),
        "an absent body emits nothing: {frames:?}"
    );
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

fn large_parent_items() -> (Value, Value) {
    let a = item(
        5,
        "a-body",
        "input",
        "message",
        json!({"user":{"content":[{"type":"text","text":"a".repeat(8 * 1024 * 1024)}]},"mode":"queue"}),
    );
    let b = item(
        6,
        "b-body",
        "input",
        "message",
        json!({"user":{"content":[{"type":"text","text":"b".repeat(8 * 1024 * 1024)}]},"mode":"queue"}),
    );
    (a, b)
}

async fn large_parent_connection(
    opening: bool,
) -> (
    BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
    tokio::io::WriteHalf<tokio::io::DuplexStream>,
    oneshot::Sender<()>,
) {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let (a, b) = large_parent_items();
    let server = tokio::spawn(async move {
        let _home = home;
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("child")
                .to_owned();
            let before = request["params"]["before"].as_u64();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":40,"cwd":daemon_cwd,"defaultBranch":{"branchId":"child","sequence":40}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "defaultBranchId":"child",
                    "branches":[
                        {"branchId":"main","state":"open","head":11},
                        {"branchId":"child","parentBranchId":"main","branchPoint":11,"state":"open","head":40}]}})).await,
                "session.history.display" => {
                    let mut child = Vec::new();
                    if opening || before.is_some() {
                        child.push(item(30,"a-consumed","input","consumed",json!({"input_id":"a-body"})));
                        child.push(item(31,"b-consumed","input","consumed",json!({"input_id":"b-body"})));
                    }
                    child.extend((32..=40).map(|sequence| item(sequence,&format!("child-{sequence}"),"step","text",json!({"turn_id":"t","request_id":format!("r-{sequence}"),"delta":format!("child {sequence}")}))));
                    let page = match (branch.as_str(), before) {
                        ("child", None) => {
                            let next = if opening { 30 } else { 32 };
                            json!({"items":child,"through":40,"nextBefore":next,"nextAfter":40,"done":false})
                        }
                        ("child", Some(before)) => {
                            let items: Vec<Value> = child
                                .iter()
                                .filter(|item| item["sequence"].as_u64().unwrap() < before)
                                .cloned()
                                .collect();
                            let next = items.first().map_or(1, |item| item["sequence"].as_u64().unwrap());
                            json!({"items":items,"through":40,"nextBefore":next,"nextAfter":40,"done":next <= 1})
                        }
                        ("main", None) => json!({"items":[b],"through":11,"nextBefore":6,"nextAfter":11,"done":false}),
                        ("main", Some(6)) => json!({"items":[a],"through":11,"nextBefore":5,"nextAfter":11,"done":false}),
                        ("main", Some(_)) => json!({"items":[item(1,"main-text","step","text",json!({"turn_id":"t0","request_id":"r0","delta":"main"}))],"through":11,"nextBefore":1,"nextAfter":11,"done":true}),
                        other => panic!("unexpected page {other:?}: {request}"),
                    };
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":page})).await;
                }
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":40}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    drop(server);
    (read, write, stop)
}

fn large_text(text: &str) -> bool {
    text.len() == 8 * 1024 * 1024 && (text.starts_with('a') || text.starts_with('b'))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gateway_pages_two_large_parent_bodies_to_a_reading_peer() {
    let (mut read, mut write, stop) = large_parent_connection(false).await;
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":"/tmp","mcpServers":[]}})).await;
    let loaded = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(2) {
            break frame;
        }
    };
    assert!(loaded["error"].is_null(), "{loaded}");
    let meta = &loaded["result"]["_meta"]["dim/history"];
    assert_eq!(meta["before"], 43, "{meta}");
    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":43,"through":51}})).await;
    let mut texts = Vec::new();
    let reply = loop {
        let frame = tokio::time::timeout(Duration::from_secs(30), frame(&mut read))
            .await
            .expect("the reading peer gets both bodies");
        if frame["id"] == json!(3) {
            break frame;
        }
        if frame["params"]["update"]["sessionUpdate"] == json!("user_message_chunk")
            && let Some(text) = frame["params"]["update"]["content"]["text"].as_str()
            && large_text(text)
        {
            texts.push(text.chars().next().unwrap());
        }
    };
    assert!(reply["error"].is_null(), "{reply}");
    assert_eq!(texts, ['a', 'b'], "{reply}");
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gateway_loads_two_large_parent_bodies_to_a_reading_peer() {
    let (mut read, mut write, stop) = large_parent_connection(true).await;
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":"/tmp","mcpServers":[]}})).await;
    let mut texts = Vec::new();
    let mut meta = loop {
        let frame = tokio::time::timeout(Duration::from_secs(30), frame(&mut read))
            .await
            .expect("the reading peer gets the load");
        if frame["id"] == json!(2) {
            assert!(frame["error"].is_null(), "{frame}");
            break frame["result"]["_meta"]["dim/history"].clone();
        }
        if frame["params"]["update"]["sessionUpdate"] == json!("user_message_chunk")
            && let Some(text) = frame["params"]["update"]["content"]["text"].as_str()
            && large_text(text)
        {
            texts.push(text.chars().next().unwrap());
        }
    };
    let mut id = 3;
    while let Some(before) = meta["before"].as_u64() {
        send(&mut write,json!({"jsonrpc":"2.0","id":id,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":before,"through":meta["through"]}})).await;
        loop {
            let frame = tokio::time::timeout(Duration::from_secs(30), frame(&mut read))
                .await
                .expect("the reading peer pages to the head");
            if frame["id"] == json!(id) {
                assert!(frame["error"].is_null(), "{frame}");
                meta = frame["result"].clone();
                break;
            }
            if frame["params"]["update"]["sessionUpdate"] == json!("user_message_chunk")
                && let Some(text) = frame["params"]["update"]["content"]["text"].as_str()
                && large_text(text)
            {
                texts.push(text.chars().next().unwrap());
            }
        }
        id += 1;
    }
    assert_eq!(meta["complete"], json!(true), "{meta}");
    assert_eq!(texts, ['a', 'b'], "{meta}");
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gateway_replays_a_large_image_after_a_large_text_to_a_reading_peer() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let text = "t".repeat(8 * 1024 * 1024);
    let image = "a".repeat(8 * 1024 * 1024);
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":4,"cwd":daemon_cwd,"defaultBranch":{"branchId":"child","sequence":4}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "defaultBranchId":"child",
                    "branches":[
                        {"branchId":"main","state":"open","head":0},
                        {"branchId":"child","parentBranchId":"main","branchPoint":0,"state":"open","head":4}]}})).await,
                "session.history.display" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "items":[
                        item(1,"text","input","message",json!({"user":{"content":[{"type":"text","text":text}]},"mode":"queue"})),
                        item(2,"text-consumed","input","consumed",json!({"input_id":"text"})),
                        item(3,"image","input","message",json!({"user":{"content":[{"type":"image","source":{"type":"file","fileId":"img","mediaType":"image/png"}}]},"mode":"queue"})),
                        item(4,"image-consumed","input","consumed",json!({"input_id":"image"}))],
                    "through":4,"nextBefore":1,"nextAfter":4,"done":true}})).await,
                "attachment.read" => {
                    let offset = request["params"]["offset"].as_u64().unwrap_or(0);
                    let chunk = if offset == 0 {
                        json!({"data":image,"eof":false})
                    } else {
                        json!({"data":"","eof":true})
                    };
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":chunk})).await;
                }
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":"child","through":4}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut texts = 0;
    let mut images = 0;
    let loaded = loop {
        let frame = tokio::time::timeout(Duration::from_secs(30), frame(&mut read))
            .await
            .expect("the reading peer gets the replayed image");
        if frame["id"] == json!(2) {
            break frame;
        }
        let update = &frame["params"]["update"];
        if update["sessionUpdate"] == json!("user_message_chunk") {
            match update["content"]["type"].as_str() {
                Some("text")
                    if update["content"]["text"].as_str().is_some_and(|text| {
                        text.len() == 8 * 1024 * 1024 && text.starts_with('t')
                    }) =>
                {
                    texts += 1;
                }
                Some("image")
                    if update["content"]["data"].as_str().is_some_and(|data| {
                        data.len() == 8 * 1024 * 1024 && data.starts_with('a')
                    }) =>
                {
                    images += 1;
                }
                _ => {}
            }
        }
    };
    assert!(loaded["error"].is_null(), "{loaded}");
    assert_eq!((texts, images), (1, 1), "{loaded}");
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn a_gateway_rejects_a_root_page_that_lands_after_the_default_moved() {
    stale_root_page(true).await;
}

#[tokio::test]
async fn a_gateway_rejects_a_root_page_that_lands_after_a_reload_of_the_same_branch() {
    stale_root_page(false).await;
}

async fn stale_root_page(move_default: bool) {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let (held_tx, held_rx) = oneshot::channel::<()>();
    let (release, mut released) = tokio::sync::mpsc::unbounded_channel::<()>();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        let mut loads = 0;
        let mut held_request: Option<Value> = None;
        let mut held_tx = Some(held_tx);
        loop {
            tokio::select! {
                Some(()) = released.recv(), if held_request.is_some() => {
                    let request = held_request.take().unwrap();
                    send(&mut write,json!({"jsonrpc":"2.0","id":request["id"],"result":{
                        "items":(6..=10).map(|sequence| item(sequence,&format!("root-{sequence}"),"step","text",json!({"turn_id":"t0","request_id":format!("r0-{sequence}"),"delta":format!("root {sequence}")}))).collect::<Vec<_>>(),
                        "through":10,"nextBefore":6,"nextAfter":10,"done":false}})).await;
                }
                request = read_frame(&mut read) => {
                    let Some(request) = request else { break };
                    let method = request["method"].as_str().unwrap_or_default().to_owned();
                    let branch = request["params"]["branchId"].as_str().unwrap_or("main").to_owned();
                    let through = request["params"]["through"].as_u64();
                    let id = request["id"].clone();
                    match method.as_str() {
                        "session.attach" => {
                            loads += 1;
                            let result = if loads == 1 || !move_default {
                                json!({"sequence":10,"cwd":daemon_cwd,"defaultBranch":{"branchId":"main","sequence":10}})
                            } else {
                                json!({"sequence":8,"cwd":daemon_cwd,"defaultBranch":{"branchId":"child","sequence":8}})
                            };
                            send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":result})).await;
                        }
                        "session.branches" => {
                            let result = if loads == 1 || !move_default {
                                json!({"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":10}]})
                            } else {
                                json!({"defaultBranchId":"child","branches":[
                                    {"branchId":"main","state":"open","head":5},
                                    {"branchId":"child","parentBranchId":"main","branchPoint":5,"state":"open","head":8}]})
                            };
                            send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":result})).await;
                        }
                        "session.history.display" => {
                            if branch == "main" && through.is_some() && loads == 1 && held_request.is_none() {
                                held_request = Some(request);
                                held_tx.take().unwrap().send(()).unwrap();
                            } else if branch == "main" {
                                let items = if through == Some(5) {
                                    (1..=5).map(|sequence| item(sequence,&format!("root-{sequence}"),"step","text",json!({"turn_id":"t0","request_id":format!("r0-{sequence}"),"delta":format!("root {sequence}")}))).collect::<Vec<_>>()
                                } else {
                                    Vec::new()
                                };
                                let pagination = if through == Some(5) {
                                    json!({"through":5,"nextBefore":1,"nextAfter":5,"done":true})
                                } else {
                                    json!({"through":10,"nextBefore":null,"nextAfter":10,"done":true})
                                };
                                let mut page = pagination;
                                page["items"] = json!(items);
                                send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":page})).await;
                            } else {
                                send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                                    "items":(1..=8).map(|sequence| item(sequence,&format!("child-{sequence}"),"step","text",json!({"turn_id":"t1","request_id":format!("r1-{sequence}"),"delta":format!("child {sequence}")}))).collect::<Vec<_>>(),
                                    "through":8,"nextBefore":1,"nextAfter":8,"done":true}})).await;
                            }
                        }
                        "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":through.unwrap_or(10)}})).await,
                        "session.methods" => serve_methods(&mut write, &request).await,
                        "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                            serve_empty(&mut write, &method, &request).await;
                        }
                        "session.detach" => {
                            send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                            break;
                        }
                        other => panic!("unexpected {other}: {request}"),
                    }
                }
            }
        }
        assert!(held_request.is_none());
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let loaded = reply(&mut read, 2).await;
    assert!(loaded["error"].is_null(), "{loaded}");
    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"through":10}})).await;
    held_rx.await.unwrap();
    send(&mut write,json!({"jsonrpc":"2.0","id":4,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let moved = reply(&mut read, 4).await;
    assert!(moved["error"].is_null(), "{moved}");
    release.send(()).unwrap();
    let mut updates = Vec::new();
    let stale = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(3) {
            break frame;
        }
        if frame["method"] == json!("session/update") {
            updates.push(frame);
        }
    };
    assert_eq!(stale["error"]["code"], -32602, "{stale}");
    assert_eq!(stale["error"]["data"]["code"], "invalid_history_cursor");
    assert!(
        updates.is_empty(),
        "the stale root page emits no update: {updates:?}"
    );
    if move_default {
        send(&mut write,json!({"jsonrpc":"2.0","id":5,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":6,"through":13}})).await;
        let page = reply(&mut read, 5).await;
        assert!(page["error"].is_null(), "{page}");
        assert_eq!(page["result"]["complete"], json!(true), "{page}");
    }
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gateway_root_pages_a_large_image_after_a_large_text_to_a_reading_peer() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let text = "t".repeat(8 * 1024 * 1024);
    let image = "a".repeat(8 * 1024 * 1024);
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let before = request["params"]["before"].as_u64();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":6,"cwd":daemon_cwd,"defaultBranch":{"branchId":"main","sequence":6}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":6}]}})).await,
                "session.history.display" => {
                    let page = if before == Some(5) {
                        json!({"items":[
                            item(1,"text","input","message",json!({"user":{"content":[{"type":"text","text":text}]},"mode":"queue"})),
                            item(2,"text-consumed","input","consumed",json!({"input_id":"text"})),
                            item(3,"image","input","message",json!({"user":{"content":[{"type":"image","source":{"type":"file","fileId":"img","mediaType":"image/png"}}]},"mode":"queue"})),
                            item(4,"image-consumed","input","consumed",json!({"input_id":"image"}))],
                            "through":6,"nextBefore":1,"nextAfter":6,"done":true})
                    } else {
                        json!({"items":[],"through":6,"nextBefore":null,"nextAfter":6,"done":true})
                    };
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":page})).await;
                }
                "attachment.read" => {
                    let offset = request["params"]["offset"].as_u64().unwrap_or(0);
                    let chunk = if offset == 0 {
                        json!({"data":image,"eof":false})
                    } else {
                        json!({"data":"","eof":true})
                    };
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":chunk})).await;
                }
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":"main","through":6}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let loaded = reply(&mut read, 2).await;
    assert!(loaded["error"].is_null(), "{loaded}");
    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":5,"through":6}})).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut texts = 0;
    let mut images = 0;
    let page = loop {
        let frame = tokio::time::timeout(Duration::from_secs(30), frame(&mut read))
            .await
            .expect("the reading peer gets the root page");
        if frame["id"] == json!(3) {
            break frame;
        }
        let update = &frame["params"]["update"];
        if update["sessionUpdate"] == json!("user_message_chunk") {
            match update["content"]["type"].as_str() {
                Some("text")
                    if update["content"]["text"].as_str().is_some_and(|text| {
                        text.len() == 8 * 1024 * 1024 && text.starts_with('t')
                    }) =>
                {
                    texts += 1;
                }
                Some("image")
                    if update["content"]["data"].as_str().is_some_and(|data| {
                        data.len() == 8 * 1024 * 1024 && data.starts_with('a')
                    }) =>
                {
                    images += 1;
                }
                _ => {}
            }
        }
    };
    assert!(page["error"].is_null(), "{page}");
    assert_eq!(page["result"]["complete"], json!(true), "{page}");
    assert_eq!((texts, images), (1, 1), "{page}");
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

async fn unresolved_child_body(position: u64) {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write, hello_reply(&hello, FEATURES)).await;
        let mut main_reads = 0;
        let mut advanced = false;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("child")
                .to_owned();
            let before = request["params"]["before"].as_u64();
            let through = request["params"]["through"].as_u64();
            let id = request["id"].clone();
            if before.is_some() && through.is_some() && before.unwrap() > through.unwrap() {
                send(&mut write,json!({"jsonrpc":"2.0","id":id,"error":{"code":-32602,"message":"invalid cursor","data":{"code":"invalid_history_cursor"}}})).await;
                continue;
            }
            match method.as_str() {
                "session.attach" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":24,"cwd":daemon_cwd,"defaultBranch":{"branchId":"child","sequence":24}}})).await,
                "session.branches" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                    "defaultBranchId":"child",
                    "branches":[
                        {"branchId":"main","state":"open","head":10},
                        {"branchId":"child","parentBranchId":"main","branchPoint":10,"state":"open","head":24}]}})).await,
                "session.history" => {
                    if branch == "main" {
                        main_reads += 1;
                        if main_reads == 1 {
                            send(&mut write,json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"History is temporarily unavailable","data":{"appError":"history_unavailable"}}})).await;
                        } else {
                            let mut events: Vec<Value> = vec![item(2,"late-body","input","message",json!({"user":{"content":[{"type":"text","text":"late body"}]},"mode":"queue"}))];
                            events.extend((1..=10).filter(|sequence| *sequence != 2).map(|sequence| item(sequence,&format!("parent-{sequence}"),"step","text",json!({"turn_id":"t0","request_id":format!("r0-{sequence}"),"delta":format!("parent {sequence}")}))));
                            events.sort_by_key(|event| event["sequence"].as_u64().unwrap());
                            send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                                "events":events,"through":10,"nextBefore":1,"nextAfter":10,"done":true}})).await;
                        }
                    } else {
                        if advanced && before.is_none() {
                            assert_eq!(through, Some(24), "the retry pins the snapshot through: {request}");
                        }
                        let last = if advanced { 28 } else { 24 };
                        let mut events: Vec<Value> = (1..=last)
                            .filter(|sequence| *sequence != position)
                            .map(|sequence| item(sequence,&format!("child-{sequence}"),"step","text",json!({"turn_id":"t1","request_id":format!("r1-{sequence}"),"delta":format!("child {sequence}")})))
                            .collect();
                        events.push(item(position,"late-consumed","input","consumed",json!({"input_id":"late-body"})));
                        events.sort_by_key(|event| event["sequence"].as_u64().unwrap());
                        if let Some(before) = before {
                            events.retain(|event| event["sequence"].as_u64().unwrap() < before);
                        }
                        if let Some(through) = through {
                            events.retain(|event| event["sequence"].as_u64().unwrap() <= through);
                        }
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "events":events,"through":24,"nextBefore":1,"nextAfter":24,"done":true}})).await;
                        if before.is_none() && through.is_none() {
                            advanced = true;
                        }
                    }
                }
                "session.model.get" => send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":34}})).await,
                "session.methods" => serve_methods(&mut write, &request).await,
                "session.question.pending" | "session.input.pending" | "session.exec.pending" | "session.turn.get" => {
                    serve_empty(&mut write, &method, &request).await;
                }
                "session.detach" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                    assert_eq!(main_reads, 3, "the load, retry, and parent page read main once each");
                    break;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
    });
    let (stream, stop) = start_gateway(endpoint).await;
    let (read_half, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read_half);
    send(&mut write,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
    assert!(reply(&mut read, 1).await["error"].is_null());
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let mut load_frames = Vec::new();
    let loaded = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(2) {
            break frame;
        }
        load_frames.push(frame);
    };
    assert!(loaded["error"].is_null(), "{loaded}");
    assert!(
        !update_text(&load_frames, "user_message_chunk")
            .iter()
            .any(|text| text == "late body"),
        "the load does not send the unresolved body: {load_frames:?}"
    );
    let meta = loaded["result"]["_meta"]["dim/history"].clone();
    let expected = if position == 24 { 35 } else { 34 };
    assert_eq!(
        meta,
        json!({"through":34,"before":expected,"complete":false}),
        "{loaded}"
    );
    let mut frames = Vec::new();
    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":meta["before"],"through":meta["through"]}})).await;
    let page = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(3) {
            break frame;
        }
        frames.push(frame);
    };
    assert!(page["error"].is_null(), "{page}");
    assert_eq!(page["result"]["complete"], json!(false), "{page}");
    assert_eq!(
        page["result"]["through"], 34,
        "the snapshot edge does not move: {page}"
    );
    assert_eq!(
        update_text(&frames, "user_message_chunk"),
        ["late body"],
        "the missing body appears once: {frames:?}"
    );
    let texts = update_text(&frames, "agent_message_chunk");
    for sequence in 25..=28 {
        assert!(
            !texts
                .iter()
                .any(|text| text == &format!("child {sequence}")),
            "new events stay out: {frames:?}"
        );
    }
    let mut parent_frames = Vec::new();
    send(&mut write,json!({"jsonrpc":"2.0","id":4,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"before":page["result"]["before"],"through":page["result"]["through"]}})).await;
    let parent = loop {
        let frame = frame(&mut read).await;
        if frame["id"] == json!(4) {
            break frame;
        }
        parent_frames.push(frame);
    };
    assert!(parent["error"].is_null(), "{parent}");
    assert_eq!(parent["result"]["complete"], json!(true), "{parent}");
    assert!(
        update_text(&parent_frames, "user_message_chunk").is_empty(),
        "the parent page does not repeat the body: {parent_frames:?}"
    );
    let texts = update_text(&parent_frames, "agent_message_chunk");
    assert_eq!(
        texts.iter().filter(|text| *text == "parent 1").count(),
        1,
        "{parent_frames:?}"
    );
    assert_eq!(
        texts.iter().filter(|text| *text == "parent 10").count(),
        1,
        "{parent_frames:?}"
    );
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn a_gateway_retries_the_last_unresolved_body_at_the_snapshot_edge() {
    unresolved_child_body(24).await;
}

#[tokio::test]
async fn a_gateway_retries_the_second_last_unresolved_body() {
    unresolved_child_body(23).await;
}

#[tokio::test]
async fn paged_calls_and_inputs_follow_the_requested_snapshot_on_root_and_child() {
    for branch in ["main", "child"] {
        let home = tempfile::tempdir_in("/tmp").unwrap();
        let endpoint = home.path().join("daemon.sock");
        let cwd = home.path().to_str().unwrap().to_owned();
        let listener = UnixListener::bind(&endpoint).unwrap();
        std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
        let daemon_cwd = cwd.clone();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut read = BufReader::new(read);
            let hello = frame(&mut read).await;
            send(&mut write, hello_reply(&hello, DISPLAY_FEATURES)).await;
            let directory = json!({"defaultBranchId":branch,"branches":[
                {"branchId":"main","state":"open","head":9},
                {"branchId":"child","parentBranchId":"main","branchPoint":0,"state":"open","head":9}
            ]});
            let items = vec![
                item(
                    1,
                    "queued",
                    "input",
                    "message",
                    json!({"mode":"queue","user":{"content":[{"type":"text","text":"queued body"}]}}),
                ),
                item(2, "start", "turn", "start", json!({"turn_id":"t"})),
                item(
                    3,
                    "use",
                    "step",
                    "tool-use",
                    json!({"turn_id":"t","request_id":"r","call":{"id":"a","name":"read","input":{"path":"one"}}}),
                ),
                item(
                    4,
                    "batch",
                    "step",
                    "tool-call",
                    json!({"turn_id":"t","request_id":"r","calls":[
                        {"id":"a","name":"read","input":{"path":"one"}},
                        {"id":"b","name":"read","input":{"path":"two"}}
                    ]}),
                ),
                item(
                    5,
                    "progress",
                    "step",
                    "tool-start",
                    json!({"turn_id":"t","request_id":"r","call_event_id":"batch","call_id":"a"}),
                ),
                item(
                    6,
                    "result",
                    "step",
                    "tool-result",
                    json!({"turn_id":"t","request_id":"r","call_event_id":"batch","results":[{"call_id":"a","result":{"content":"done"}}]}),
                ),
                item(
                    7,
                    "consumed",
                    "input",
                    "consumed",
                    json!({"input_id":"queued"}),
                ),
                item(
                    8,
                    "answer",
                    "step",
                    "text",
                    json!({"turn_id":"t","request_id":"next","delta":"answer"}),
                ),
                item(
                    9,
                    "tail",
                    "step",
                    "text",
                    json!({"turn_id":"t","request_id":"next","delta":"tail"}),
                ),
            ];
            serve_capped_chain(
                &mut read,
                &mut write,
                &daemon_cwd,
                5,
                vec![(branch, items)],
                directory,
                branch,
                9,
            )
            .await;
        });
        let (mut write, mut read, frames, loaded, stop, server) =
            load_chain(endpoint, cwd, server).await;
        assert!(loaded["error"].is_null(), "{loaded}");
        let call_id = json!([branch, "r", "a"]).to_string();
        let updates = |frames: &[Value]| {
            frames
                .iter()
                .map(|f| &f["params"]["update"])
                .filter(|u| u["toolCallId"] == call_id)
                .cloned()
                .collect::<Vec<_>>()
        };
        let initial = updates(&frames);
        assert_eq!(initial[0]["name"], "read", "{initial:?}");
        assert_eq!(initial[0]["rawInput"]["path"], "one");
        assert_eq!(initial.last().unwrap()["status"], "completed");
        assert_eq!(update_text(&frames, "user_message_chunk"), ["queued body"]);
        for id in [3, 4] {
            send(&mut write, scroll_request(id, 9, 9, 3)).await;
            let retry = scroll_frames(&mut read, id).await;
            assert_eq!(update_text(&retry, "user_message_chunk"), ["queued body"]);
            assert_eq!(
                updates(&retry),
                [initial[0].clone(), initial.last().unwrap().clone()]
            );
        }
        send(&mut write, scroll_request(5, 6, 9, 5)).await;
        let older = scroll_frames(&mut read, 5).await;
        assert!(updates(&older).is_empty(), "{older:?}");
        assert!(
            older
                .iter()
                .any(|f| f["params"]["update"]["rawInput"]["path"] == "two")
        );
        send(&mut write,json!({"jsonrpc":"2.0","id":6,"method":"_lody/session/history/read","params":{"sessionId":"session","version":2,"through":5}})).await;
        let before_result = scroll_frames(&mut read, 6).await;
        assert_eq!(updates(&before_result)[0]["name"], "read");
        drop(read);
        let _ = write.shutdown().await;
        stop.send(()).unwrap();
        server.await.unwrap();
    }
}

#[path = "branch_inheritance/history_edges.rs"]
mod history_edges;
