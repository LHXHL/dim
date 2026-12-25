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
        assert!(request["params"].get("before").is_none());
        send(
            write,
            json!({"jsonrpc":"2.0","id":id,"result":{
                "items": child_items(),
                "through": 14, "nextBefore": 2, "nextAfter": 14, "done": true}}),
        )
        .await;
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
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"History is temporarily unavailable","data":{"appError":"history_unavailable"}}})).await;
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
        json!({"through":14,"before":null,"complete":false}),
        "a refused ancestor read marks the prefix omitted without a paging cursor: {loaded}"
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
async fn a_gateway_recovery_folds_ancestors_without_replaying_them() {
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
                            send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":0,"cwd":daemon_cwd,"defaultBranch":{"branchId":"line-1","sequence":0}}})).await;
                        }
                        "session.branches" => {
                            send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                                "defaultBranchId":"line-1",
                                "branches":[
                                    {"branchId":"main","state":"open","head":2},
                                    {"branchId":"line-1","parentBranchId":"main","branchPoint":2,"state":"open","head":0}]}})).await;
                        }
                        "session.history" => {
                            if branch == "main" {
                                send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                                    "events":[
                                        item(1,"old-parent","input","message",json!({"user":{"content":[{"type":"text","text":"old parent message"}]},"mode":"queue"})),
                                        item(2,"old-parent-consumed","input","consumed",json!({"input_id":"old-parent"}))],
                                    "through":2,"nextBefore":1,"nextAfter":2}})).await;
                            } else {
                                assert_eq!(through, 0);
                                send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"events":[],"through":0,"nextBefore":null,"nextAfter":0}})).await;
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
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":0,"cwd":daemon_cwd,"defaultBranch":{"branchId":"line-1","sequence":0}}})).await;
                }
                "session.branches" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                        "defaultBranchId":"line-1",
                        "branches":[
                            {"branchId":"main","state":"open","head":2},
                            {"branchId":"line-1","parentBranchId":"main","branchPoint":2,"state":"open","head":0}]}})).await;
                }
                "session.history" => {
                    if branch == "main" {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "events":[
                                item(1,"old-parent","input","message",json!({"user":{"content":[{"type":"text","text":"old parent message"}]},"mode":"queue"})),
                                item(2,"old-parent-consumed","input","consumed",json!({"input_id":"old-parent"}))],
                            "through":2,"nextBefore":1,"nextAfter":2}})).await;
                        ancestor_read.take().unwrap().send(()).unwrap();
                    } else {
                        assert_eq!(through, 0);
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"events":[],"through":0,"nextBefore":null,"nextAfter":0}})).await;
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
                        "event": item(1,"live-after-recovery","step","text",json!({"turn_id":"t3","request_id":"r3","delta":"live after recovery"}))}})).await;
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
        json!({"through":14,"before":null,"complete":false,"replace":true}),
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
        json!({"through":5,"before":null,"complete":false}),
        "a stalled ancestor read degrades to an omitted prefix: {loaded}"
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
            json!({"through":14,"before":null,"complete":false})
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
            json!({"through":14,"before":null,"complete":false}),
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
        json!({"through":14,"before":null,"complete":false,"replace":true}),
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
        json!({"through":14,"before":null,"complete":true,"replace":true}),
        "a failed reconnect read does not retract history the client already has"
    );
}

#[tokio::test]
async fn a_gateway_load_marks_an_ancestor_as_omitted_when_taking_its_pages_drops_one() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let daemon_cwd = cwd.clone();
    let server = tokio::spawn(async move {
        let mut page_one = Vec::new();
        for sequence in 11..=100 {
            page_one.push(item(
                sequence,
                &format!("page-one-{sequence}"),
                "step",
                "text",
                json!({"turn_id":"t1","request_id":format!("r{sequence}"),"delta":"kept"}),
            ));
        }
        let results: Vec<Value> = (0..320)
            .map(|index| json!({"call_id":format!("call-{index}"),"result":{"content":"dropped"}}))
            .collect();
        let page_two = vec![item(
            5,
            "page-two-result",
            "step",
            "tool-result",
            json!({"turn_id":"t1","request_id":"r-big","results":results}),
        )];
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
                        {"branchId":"main","state":"open","head":100},
                        {"branchId":"second","parentBranchId":"main","branchPoint":100,"state":"open","head":14}]}})).await,
                "session.history.display" => {
                    if branch == "main" {
                        if request["params"].get("before").is_none() {
                            send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                                "items":page_one,"through":100,"nextBefore":10,"nextAfter":100,"done":false}})).await;
                        } else {
                            assert_eq!(request["params"]["before"], json!(10));
                            send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                                "items":page_two,"through":100,"nextBefore":1,"nextAfter":5,"done":true}})).await;
                        }
                    } else {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{
                            "items":[
                                item(12,"second-input","input","message",json!({"user":{"content":[{"type":"text","text":"second question"}]},"mode":"queue"})),
                                item(13,"second-consumed","input","consumed",json!({"input_id":"second-input"})),
                                item(14,"second-answer","step","text",json!({"turn_id":"t2","request_id":"r2","delta":"second answer"}))],
                            "through":14,"nextBefore":10,"nextAfter":14,"done":true}})).await;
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
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"s","cwd":cwd,"mcpServers":[]}})).await;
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
        json!({"through":14,"before":null,"complete":false}),
        "dropping an old page leaves an omitted prefix: {loaded}"
    );
    drop(read);
    let _ = write.shutdown().await;
    stop.send(()).unwrap();
    server.await.unwrap();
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
        json!({"through":14,"before":null,"complete":false})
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
