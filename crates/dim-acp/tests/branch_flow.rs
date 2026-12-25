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

#[tokio::test]
async fn a_gateway_call_without_a_line_targets_the_default_branch() {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let cwd = home.path().to_str().unwrap().to_owned();
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let (submitted, submit_seen) = oneshot::channel();
    let daemon_cwd = cwd.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write,json!({"jsonrpc":"2.0","id":hello["id"],"result":{"instanceId":"fixture","serverVersion":"fixture","protocolVersion":3,"daemonProfile":{"kind":"product"},"features":["session.create","session.attach","session.attach.expectedCwd","session.detach","session.history","session.history.latestTurn","session.input_lookup","session.submit","session.stop","session.branches","session.methods","session.input.pending","session.question.pending","session.turn.get","session.exec.pending"]}})).await;
        let mut submitted = Some(submitted);
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("main")
                .to_owned();
            let through = request["params"]["through"].as_u64().unwrap_or(2);
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => {
                    assert_eq!(request["params"]["expectedCwd"], json!(daemon_cwd));
                    send(
                        &mut write,
                        json!({"jsonrpc":"2.0","id":id,"result":{
                        "sequence":2,"cwd":daemon_cwd,
                        "model":{"providerId":"fixture","modelId":"fixture-model"}}}),
                    )
                    .await;
                }
                "session.branches" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{
                        "defaultBranchId":"line-1",
                        "branches":[
                            {"branchId":"main","state":"open","head":2},
                            {"branchId":"line-1","parentBranchId":"main","branchPoint":1,"state":"open","head":2}]}})).await;
                }
                "session.history" => {
                    let cut = request["params"]["through"].as_u64().unwrap_or(2);
                    if branch == "main" {
                        send(
                            &mut write,
                            json!({"jsonrpc":"2.0","id":id,"result":{
                            "events":[],"through":cut,"nextBefore":null,"nextAfter":cut}}),
                        )
                        .await;
                    } else {
                        assert_eq!(branch, "line-1", "the recovery reads the default branch");
                        send(
                            &mut write,
                            json!({"jsonrpc":"2.0","id":id,"result":{
                            "events":[],"through":2,"nextBefore":null,"nextAfter":2}}),
                        )
                        .await;
                    }
                }
                "session.methods" => {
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
                        &mut write,
                        json!({"jsonrpc":"2.0","id":id,"result":{"methods":methods}}),
                    )
                    .await;
                }
                "session.question.pending" => {
                    send(
                        &mut write,
                        json!({"jsonrpc":"2.0","id":id,"result":{
                        "branchId":branch,"through":through,"batches":[],"next":null}}),
                    )
                    .await;
                }
                "session.exec.pending" => {
                    send(
                        &mut write,
                        json!({"jsonrpc":"2.0","id":id,"result":{
                        "branchId":branch,"through":through,"tasks":[],"next":null}}),
                    )
                    .await;
                }
                "session.input.pending" => {
                    send(
                        &mut write,
                        json!({"jsonrpc":"2.0","id":id,"result":{
                        "branchId":branch,"through":through,"inputs":[],"next":null}}),
                    )
                    .await;
                }
                "session.turn.get" => {
                    assert_eq!(branch, "line-1", "the turn read is the default branch's");
                    send(
                        &mut write,
                        json!({"jsonrpc":"2.0","id":id,"result":{
                        "branchId":branch,"through":through,"turn":null,"output":null}}),
                    )
                    .await;
                }
                "session.submit" => {
                    assert_eq!(
                        request["params"]["branchId"],
                        json!("line-1"),
                        "a prompt with no line reaches the Session's default branch"
                    );
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{"event":{
                        "id":"in-1","sequence":3,"create_at":1,"type":"input","name":"message",
                        "data":{"user":{"content":[{"type":"text","text":"hello"}]},"mode":"queue"}}}})).await;
                    submitted.take().unwrap().send(()).unwrap();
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
    let initialize = reply(&mut read, 1).await;
    assert!(initialize["error"].is_null(), "{initialize}");
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let loaded = reply(&mut read, 2).await;
    assert!(loaded["error"].is_null(), "{loaded}");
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

fn maybe_option<'a>(value: &'a Value, id: &str) -> Option<&'a Value> {
    value
        .pointer("/result/configOptions")
        .or_else(|| value.pointer("/params/update/configOptions"))
        .and_then(Value::as_array)
        .expect("config options")
        .iter()
        .find(|option| option["id"] == json!(id))
}

fn option<'a>(value: &'a Value, id: &str) -> &'a Value {
    maybe_option(value, id).expect("the named option")
}

fn option_values(option: &Value) -> Vec<&str> {
    option["options"]
        .as_array()
        .expect("select options")
        .iter()
        .map(|choice| choice["value"].as_str().expect("choice value"))
        .collect()
}

fn capability_snapshot(provider_id: &str, model_id: &str, reasoning: Value) -> Value {
    let mut capabilities = dim_agent_types::ModelCapabilities::with_limits(64_000, 2_048);
    capabilities.reasoning = !reasoning.is_null();
    let mut snapshot = json!({
        "target": {"providerId": provider_id, "modelId": model_id},
        "capabilities": capabilities,
    });
    if !reasoning.is_null() {
        snapshot["reasoning"] = reasoning;
    }
    snapshot
}

async fn config_update(reader: &mut (impl AsyncBufReadExt + Unpin)) -> Value {
    loop {
        let frame = frame(reader).await;
        if frame["params"]["update"]["sessionUpdate"] == json!("config_option_update") {
            return frame;
        }
    }
}

#[tokio::test]
async fn a_gateway_load_folds_the_default_branchs_cursor() {
    for (line, cursor, listed_line) in [
        ("main", 2, "main"),
        ("line-1", 5, "line-1"),
        ("line-1", 5, "main"),
    ] {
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
            send(&mut write,json!({"jsonrpc":"2.0","id":hello["id"],"result":{"instanceId":"fixture","serverVersion":"fixture","protocolVersion":3,"daemonProfile":{"kind":"product"},"features":["session.create","session.attach","session.attach.expectedCwd","session.branches","session.detach","session.exec.pending","session.history","session.history.latestTurn","session.input.pending","session.input_lookup","session.methods","session.model.get","session.model.update","session.question.pending","session.stop","session.submit","session.summaries","session.turn.get","provider.models.query"]}})).await;
            let mut listed = 0;
            while let Some(request) = read_frame(&mut read).await {
                let method = request["method"].as_str().unwrap_or_default().to_owned();
                let branch = request["params"]["branchId"]
                    .as_str()
                    .unwrap_or(line)
                    .to_owned();
                let through = request["params"]["through"].as_u64().unwrap_or(cursor);
                let id = request["id"].clone();
                match method.as_str() {
                    "session.attach" => {
                        assert_eq!(request["params"]["expectedCwd"], json!(daemon_cwd));
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":2,"cwd":daemon_cwd,"model":{"providerId":"fixture","modelId":"A"},"defaultBranch":{"branchId":line,"sequence":cursor}}})).await;
                    }
                    "session.branches" => {
                        let mut branches = vec![json!({"branchId":"main","state":"open","head":2})];
                        if line != "main" {
                            branches.push(json!({"branchId":line,"parentBranchId":"main","branchPoint":1,"state":"open","head":2}));
                        }
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"defaultBranchId":listed_line,"branches":branches}})).await;
                    }
                    "session.history" => {
                        if branch != line {
                            let cut = request["params"]["through"].as_u64().unwrap_or(1);
                            send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"events":[],"through":cut,"nextBefore":null,"nextAfter":cut}})).await;
                            continue;
                        }
                        assert_eq!(branch, line, "the recovery reads the default branch");
                        assert!(
                            request["params"].get("before").is_none(),
                            "a line's configuration is not paged out of its history"
                        );
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"events":[],"through":cursor,"nextBefore":1,"nextAfter":cursor}})).await;
                    }
                    "session.model.get" => {
                        assert_eq!(branch, line, "a line's configuration is its own");
                        assert_eq!(through, cursor, "read at the line's own cursor");
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":line,"through":cursor,"configuration":{"model":{"providerId":"fixture","modelId":"B"}}}})).await;
                    }
                    "provider.models.query" => {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"models":[{"providerId":"fixture","model":{"id":"A","name":"A"}},{"providerId":"fixture","model":{"id":"B","name":"B"}}],"next":null}})).await;
                    }
                    "session.summaries" => {
                        send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":[]})).await;
                        if listed == 0 {
                            listed = 1;
                            let sequence = cursor + 1;
                            send(&mut write,json!({"jsonrpc":"2.0","method":"session.event","params":{"sessionId":"session","branchId":line,"event":{"id":format!("configured-{sequence}"),"sequence":sequence,"create_at":1,"type":"context","name":"configured","data":{"timeline":line,"revision":"r1","provider_id":"fixture","model_id":"B"}}}})).await;
                        }
                    }
                    "session.methods" => {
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
                            &mut write,
                            json!({"jsonrpc":"2.0","id":id,"result":{"methods":methods}}),
                        )
                        .await;
                    }
                    "session.exec.pending" => {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":through,"tasks":[],"next":null}})).await;
                    }
                    "session.input.pending" => {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":through,"inputs":[],"next":null}})).await;
                    }
                    "session.question.pending" => {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":through,"batches":[],"next":null}})).await;
                    }
                    "session.turn.get" => {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":through,"turn":null,"output":null}})).await;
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
        let initialize = reply(&mut read, 1).await;
        assert!(initialize["error"].is_null(), "{initialize}");
        send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
        let loaded = reply(&mut read, 2).await;
        assert!(loaded["error"].is_null(), "{loaded}");
        assert_eq!(
            option(&loaded, "model")["currentValue"],
            json!(if line == "main" { "A" } else { "B" }),
            "the load shows the model of the line its cursor names"
        );
        send(
            &mut write,
            json!({"jsonrpc":"2.0","id":3,"method":"session/list","params":{}}),
        )
        .await;
        let update = config_update(&mut read).await;
        assert_eq!(
            option(&update, "model")["currentValue"],
            json!("B"),
            "a fact after the cursor reaches the options: {update}"
        );
        drop(read);
        let _ = write.shutdown().await;
        let _ = tokio::time::timeout(Duration::from_secs(5), finished).await;
        mounted.dispose().await.unwrap();
        root.shutdown().await.unwrap();
        server.await.unwrap();
    }
}

#[tokio::test]
async fn a_gateway_line_reads_its_model_when_display_omits_the_configuration() {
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
        send(&mut write,json!({"jsonrpc":"2.0","id":hello["id"],"result":{"instanceId":"fixture","serverVersion":"fixture","protocolVersion":3,"daemonProfile":{"kind":"product"},"features":["session.create","session.attach","session.attach.expectedCwd","session.branches","session.detach","session.exec.pending","session.history","session.history.display","session.history.detail","session.history.display.tail","session.history.display.transcript","session.history.latestTurn","session.input.pending","session.input_lookup","session.methods","session.model.get","session.model.update","session.question.pending","session.stop","session.submit","session.summaries","session.turn.get","provider.models.query"]}})).await;
        let mut attachments = 0;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => {
                    attachments += 1;
                    let (sequence, model) = if attachments == 1 { (5, "A") } else { (6, "C") };
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":2,"cwd":daemon_cwd,"model":{"providerId":"fixture","modelId":model},"defaultBranch":{"branchId":"line-1","sequence":sequence}}})).await;
                }
                "session.branches" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"defaultBranchId":"line-1","branches":[{"branchId":"main","state":"open","head":2},{"branchId":"line-1","parentBranchId":"main","branchPoint":1,"state":"open","head":5}]}})).await;
                }
                "session.history.display" => {
                    let cut = request["params"]["through"].as_u64().unwrap_or(5);
                    if request["params"]["branchId"] != json!("line-1") {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"items":[],"through":cut,"nextBefore":null,"nextAfter":cut,"done":true}})).await;
                    } else {
                        assert_eq!(request["params"]["branchId"], json!("line-1"));
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"items":[],"through":5,"nextBefore":1,"nextAfter":5,"done":true}})).await;
                    }
                }
                "session.model.get" => {
                    assert_eq!(request["params"]["branchId"], json!("line-1"));
                    let through = request["params"]["through"].as_u64().unwrap_or(6);
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":"line-1","through":through,"configuration":{"model":{"providerId":"fixture","modelId":"B"}}}})).await;
                }
                "session.methods" => {
                    let methods: Vec<_> = [
                        "session.input.pending",
                        "session.question.pending",
                        "session.exec.pending",
                        "session.turn.get",
                        "session.model.update",
                    ]
                    .into_iter()
                    .map(|name| json!({"name":name,"mutating":name == "session.model.update"}))
                    .collect();
                    send(
                        &mut write,
                        json!({"jsonrpc":"2.0","id":id,"result":{"methods":methods}}),
                    )
                    .await;
                }
                "provider.models.query" => {
                    send(
                        &mut write,
                        json!({"jsonrpc":"2.0","id":id,"result":{"models":[
                        {"providerId":"fixture","model":{"id":"A","name":"A"}},
                        {"providerId":"fixture","model":{"id":"B","name":"B"}},
                        {"providerId":"fixture","model":{"id":"C","name":"C"}}],"next":null}}),
                    )
                    .await;
                }
                "session.model.update" => {
                    assert_eq!(request["params"]["branchId"], json!("line-1"));
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"Configuration was superseded by another update","data":{"appError":"configuration_superseded"}}})).await;
                }
                "session.summaries" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":[]})).await;
                }
                "session.question.pending" => {
                    let branch = request["params"]["branchId"].clone();
                    let through = request["params"]["through"].as_u64().unwrap_or(5);
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":through,"batches":[],"next":null}})).await;
                }
                "session.input.pending" => {
                    let branch = request["params"]["branchId"].clone();
                    let through = request["params"]["through"].as_u64().unwrap_or(5);
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":through,"inputs":[],"next":null}})).await;
                }
                "session.exec.pending" => {
                    let branch = request["params"]["branchId"].clone();
                    let through = request["params"]["through"].as_u64().unwrap_or(5);
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":through,"tasks":[],"next":null}})).await;
                }
                "session.turn.get" => {
                    let branch = request["params"]["branchId"].clone();
                    let through = request["params"]["through"].as_u64().unwrap_or(5);
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":through,"turn":null,"output":null}})).await;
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
    let initialize = reply(&mut read, 1).await;
    assert!(initialize["error"].is_null(), "{initialize}");
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let loaded = reply(&mut read, 2).await;
    assert!(loaded["error"].is_null(), "{loaded}");
    assert_eq!(
        option(&loaded, "model")["currentValue"],
        json!("B"),
        "the load shows the model `session.model.get` adopted for the line, not the reply's root model"
    );
    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"session/set_config_option","params":{"sessionId":"session","configId":"model","value":"A"}})).await;
    let refused = reply(&mut read, 3).await;
    assert_eq!(
        refused["error"]["data"]["nativeAppError"],
        json!("configuration_superseded"),
        "{refused}"
    );
    let update = config_update(&mut read).await;
    assert_eq!(
        option(&update, "model")["currentValue"],
        json!("B"),
        "the refresh keeps the line's own model instead of reseeding the reply's root model: {update}"
    );
    drop(read);
    let _ = write.shutdown().await;
    let _ = tokio::time::timeout(Duration::from_secs(5), finished).await;
    mounted.dispose().await.unwrap();
    root.shutdown().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn a_gateway_refresh_keeps_its_cutoff_against_a_delayed_configuration() {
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
        send(&mut write,json!({"jsonrpc":"2.0","id":hello["id"],"result":{"instanceId":"fixture","serverVersion":"fixture","protocolVersion":3,"daemonProfile":{"kind":"product"},"features":["session.create","session.attach","session.attach.expectedCwd","session.branches","session.detach","session.exec.pending","session.history","session.history.display","session.history.detail","session.history.display.tail","session.history.display.transcript","session.history.latestTurn","session.input.pending","session.input_lookup","session.list","session.methods","session.model.get","session.model.update","session.question.pending","session.stop","session.submit","session.summaries","session.turn.get","provider.models.query"]}})).await;
        let mut attachments = 0;
        let mut delayed = false;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => {
                    attachments += 1;
                    let (sequence, model) = if attachments == 1 { (5, "A") } else { (6, "C") };
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":2,"cwd":daemon_cwd,"model":{"providerId":"fixture","modelId":model},"defaultBranch":{"branchId":"line-1","sequence":sequence}}})).await;
                }
                "session.branches" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"defaultBranchId":"line-1","branches":[{"branchId":"main","state":"open","head":2},{"branchId":"line-1","parentBranchId":"main","branchPoint":1,"state":"open","head":7}]}})).await;
                }
                "session.history.display" => {
                    let cut = request["params"]["through"].as_u64().unwrap_or(5);
                    if request["params"]["branchId"] != json!("line-1") {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"items":[],"through":cut,"nextBefore":null,"nextAfter":cut,"done":true}})).await;
                    } else {
                        assert_eq!(request["params"]["branchId"], json!("line-1"));
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"items":[],"through":5,"nextBefore":1,"nextAfter":5,"done":true}})).await;
                    }
                }
                "session.model.get" => {
                    assert_eq!(request["params"]["branchId"], json!("line-1"));
                    let through = request["params"]["through"].as_u64().unwrap_or(7);
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":"line-1","through":through,"configuration":{"model":{"providerId":"fixture","modelId":"B"}}}})).await;
                }
                "session.methods" => {
                    let methods: Vec<_> = [
                        "session.input.pending",
                        "session.question.pending",
                        "session.exec.pending",
                        "session.turn.get",
                        "session.model.update",
                    ]
                    .into_iter()
                    .map(|name| json!({"name":name,"mutating":name == "session.model.update"}))
                    .collect();
                    send(
                        &mut write,
                        json!({"jsonrpc":"2.0","id":id,"result":{"methods":methods}}),
                    )
                    .await;
                }
                "provider.models.query" => {
                    send(
                        &mut write,
                        json!({"jsonrpc":"2.0","id":id,"result":{"models":[
                        {"providerId":"fixture","model":{"id":"A","name":"A"}},
                        {"providerId":"fixture","model":{"id":"B","name":"B"}},
                        {"providerId":"fixture","model":{"id":"C","name":"C"}}],"next":null}}),
                    )
                    .await;
                }
                "session.model.update" => {
                    assert_eq!(request["params"]["branchId"], json!("line-1"));
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"Configuration was superseded by another update","data":{"appError":"configuration_superseded"}}})).await;
                }
                "session.summaries" => {
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":[]})).await;
                    if !delayed {
                        delayed = true;
                        send(&mut write,json!({"jsonrpc":"2.0","method":"session.event","params":{"sessionId":"session","branchId":"line-1","event":{"id":"configured-6","sequence":6,"create_at":1,"type":"context","name":"configured","data":{"timeline":"line-1","revision":"revision-1","provider_id":"fixture","model_id":"A"}}}})).await;
                    }
                }
                "session.question.pending" => {
                    let branch = request["params"]["branchId"].clone();
                    let through = request["params"]["through"].as_u64().unwrap_or(5);
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":through,"batches":[],"next":null}})).await;
                }
                "session.input.pending" => {
                    let branch = request["params"]["branchId"].clone();
                    let through = request["params"]["through"].as_u64().unwrap_or(5);
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":through,"inputs":[],"next":null}})).await;
                }
                "session.exec.pending" => {
                    let branch = request["params"]["branchId"].clone();
                    let through = request["params"]["through"].as_u64().unwrap_or(5);
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":through,"tasks":[],"next":null}})).await;
                }
                "session.turn.get" => {
                    let branch = request["params"]["branchId"].clone();
                    let through = request["params"]["through"].as_u64().unwrap_or(5);
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":through,"turn":null,"output":null}})).await;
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
    let initialize = reply(&mut read, 1).await;
    assert!(initialize["error"].is_null(), "{initialize}");
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let loaded = reply(&mut read, 2).await;
    assert!(loaded["error"].is_null(), "{loaded}");
    assert_eq!(
        option(&loaded, "model")["currentValue"],
        json!("B"),
        "the load shows the model `session.model.get` adopted for the line"
    );
    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"session/set_config_option","params":{"sessionId":"session","configId":"model","value":"A"}})).await;
    let refused = reply(&mut read, 3).await;
    assert_eq!(
        refused["error"]["data"]["nativeAppError"],
        json!("configuration_superseded"),
        "{refused}"
    );
    let refreshed = config_update(&mut read).await;
    assert_eq!(
        option(&refreshed, "model")["currentValue"],
        json!("B"),
        "the refresh reads the line's current configuration: {refreshed}"
    );
    send(
        &mut write,
        json!({"jsonrpc":"2.0","id":4,"method":"session/list","params":{}}),
    )
    .await;
    let delayed = config_update(&mut read).await;
    assert_eq!(
        option(&delayed, "model")["currentValue"],
        json!("B"),
        "a configuration older than the refresh's cutoff must not replace its model: {delayed}"
    );
    drop(read);
    let _ = write.shutdown().await;
    let _ = tokio::time::timeout(Duration::from_secs(5), finished).await;
    mounted.dispose().await.unwrap();
    root.shutdown().await.unwrap();
    server.await.unwrap();
}

async fn serve_recovery(
    read: &mut BufReader<tokio::net::unix::OwnedReadHalf>,
    write: &mut tokio::net::unix::OwnedWriteHalf,
    line: &str,
    cursor: u64,
) {
    while let Some(request) = read_frame(read).await {
        let method = request["method"].as_str().unwrap_or_default().to_owned();
        let branch = request["params"]["branchId"]
            .as_str()
            .unwrap_or(line)
            .to_owned();
        let through = request["params"]["through"].as_u64().unwrap_or(cursor);
        let id = request["id"].clone();
        match method.as_str() {
            "session.attach" => {
                send(
                    write,
                    json!({"jsonrpc":"2.0","id":id,"result":{
                    "sequence":cursor,"model":{"providerId":"fixture","modelId":"A"},
                    "defaultBranch":{"branchId":line,"sequence":cursor}}}),
                )
                .await;
            }
            "session.branches" => {
                let mut branches = vec![json!({"branchId":"main","state":"open","head":cursor})];
                if line != "main" {
                    branches.push(json!({"branchId":line,"parentBranchId":"main","branchPoint":1,"state":"open","head":cursor}));
                }
                send(
                    write,
                    json!({"jsonrpc":"2.0","id":id,"result":{
                    "defaultBranchId":line,"branches":branches}}),
                )
                .await;
            }
            "session.history" => {
                let through = request["params"]["through"].as_u64().unwrap_or(cursor);
                send(
                    write,
                    json!({"jsonrpc":"2.0","id":id,"result":{
                    "events":[],"through":through,"nextBefore":null,"nextAfter":through}}),
                )
                .await;
            }
            "session.methods" => {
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
                    json!({"jsonrpc":"2.0","id":id,"result":{"methods":methods}}),
                )
                .await;
            }
            "session.exec.pending" | "session.input.pending" | "session.question.pending" => {
                let key = if method == "session.exec.pending" {
                    "tasks"
                } else if method == "session.input.pending" {
                    "inputs"
                } else {
                    "batches"
                };
                send(
                    write,
                    json!({"jsonrpc":"2.0","id":id,"result":{
                    "branchId":branch,"through":through,key:[],"next":null}}),
                )
                .await;
            }
            "session.turn.get" => {
                if request["params"]
                    .as_object()
                    .is_some_and(|params| params.contains_key("inputId"))
                {
                    send(
                        write,
                        json!({"jsonrpc":"2.0","id":id,"error":{
                        "code":-32000,"message":"fixture: the input is not on this line",
                        "data":{"appError":"input_not_on_line"}}}),
                    )
                    .await;
                    continue;
                }
                send(
                    write,
                    json!({"jsonrpc":"2.0","id":id,"result":{
                    "branchId":branch,"through":through,"turn":null,"output":null}}),
                )
                .await;
            }
            "session.detach" => {
                send(write, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
                break;
            }
            other => panic!("unexpected {other}: {request}"),
        }
    }
}

#[tokio::test]
async fn a_recovery_settles_the_prompt_the_moved_default_left_behind() {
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
        send(&mut write,json!({"jsonrpc":"2.0","id":hello["id"],"result":{"instanceId":"fixture","serverVersion":"fixture","protocolVersion":3,"daemonProfile":{"kind":"product"},"features":["session.attach","session.attach.expectedCwd","session.create","session.branches","session.detach","session.exec.pending","session.history","session.history.latestTurn","session.input.pending","session.input_lookup","session.methods","session.model.update","session.question.pending","session.stop","session.submit","session.summaries","session.turn.get","session.turn.get.inputId"]}})).await;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let id = request["id"].clone();
            if method == "session.submit" {
                assert_eq!(request["params"]["branchId"], json!("main"));
                let submission = request["params"]["submissionId"].clone();
                send(
                    &mut write,
                    json!({"jsonrpc":"2.0","id":id,"result":{"event":{
                    "id":"in-1","sequence":3,"create_at":1,"type":"input","name":"message",
                    "data":{"user":{"content":[{"type":"text","text":"hello"}]},"mode":"queue"}}}}),
                )
                .await;
                send(&mut write,json!({"jsonrpc":"2.0","method":"session.event","params":{"sessionId":"session","branchId":"main","event":{"id":"in-1","sequence":3,"create_at":1,"type":"input","name":"message","data":{"submission_id":submission,"user":{"content":[{"type":"text","text":"hello"}]},"mode":"queue"}}}})).await;
                break;
            }
            match method.as_str() {
                "session.attach" => {
                    assert_eq!(request["params"]["expectedCwd"], json!(daemon_cwd));
                    send(&mut write, json!({"jsonrpc":"2.0","id":id,"result":{
                        "sequence":2,"cwd":daemon_cwd,"model":{"providerId":"fixture","modelId":"A"},
                        "defaultBranch":{"branchId":"main","sequence":2}}})).await;
                }
                "session.branches" => {
                    send(
                        &mut write,
                        json!({"jsonrpc":"2.0","id":id,"result":{
                        "defaultBranchId":"main",
                        "branches":[{"branchId":"main","state":"open","head":2}]}}),
                    )
                    .await;
                }
                "session.history" => {
                    send(
                        &mut write,
                        json!({"jsonrpc":"2.0","id":id,"result":{
                        "events":[],"through":2,"nextBefore":null,"nextAfter":2}}),
                    )
                    .await;
                }
                "session.methods" => {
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
                        &mut write,
                        json!({"jsonrpc":"2.0","id":id,"result":{"methods":methods}}),
                    )
                    .await;
                }
                "session.input_lookup" => {
                    send(
                        &mut write,
                        json!({"jsonrpc":"2.0","id":id,"result":{"status":"unknown"}}),
                    )
                    .await;
                }
                "session.exec.pending" | "session.input.pending" | "session.question.pending" => {
                    let branch = request["params"]["branchId"].clone();
                    let through = request["params"]["through"].clone();
                    let key = if method == "session.exec.pending" {
                        "tasks"
                    } else if method == "session.input.pending" {
                        "inputs"
                    } else {
                        "batches"
                    };
                    send(
                        &mut write,
                        json!({"jsonrpc":"2.0","id":id,"result":{
                        "branchId":branch,"through":through,key:[],"next":null}}),
                    )
                    .await;
                }
                "session.turn.get" => {
                    let branch = request["params"]["branchId"].clone();
                    let through = request["params"]["through"].clone();
                    send(
                        &mut write,
                        json!({"jsonrpc":"2.0","id":id,"result":{
                        "branchId":branch,"through":through,"turn":null,"output":null}}),
                    )
                    .await;
                }
                other => panic!("unexpected {other}: {request}"),
            }
        }
        drop(write);
        drop(read);
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        let hello = frame(&mut read).await;
        send(&mut write,json!({"jsonrpc":"2.0","id":hello["id"],"result":{"instanceId":"fixture","serverVersion":"fixture","protocolVersion":3,"daemonProfile":{"kind":"product"},"features":["session.attach","session.attach.expectedCwd","session.create","session.branches","session.detach","session.exec.pending","session.history","session.history.latestTurn","session.input.pending","session.input_lookup","session.methods","session.model.update","session.question.pending","session.stop","session.submit","session.summaries","session.turn.get","session.turn.get.inputId"]}})).await;
        serve_recovery(&mut read, &mut write, "line-1", 5).await;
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
    let initialize = reply(&mut read, 1).await;
    assert!(initialize["error"].is_null(), "{initialize}");
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[]}})).await;
    let loaded = reply(&mut read, 2).await;
    assert!(loaded["error"].is_null(), "{loaded}");
    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"sessionId":"session","prompt":[{"type":"text","text":"hello"}]}})).await;
    let settled = reply(&mut read, 3).await;
    assert_eq!(
        settled["error"]["data"]["code"],
        json!("submission_unknown"),
        "the moved default settles the prompt instead of reading another line: {settled}"
    );
    drop(read);
    let _ = write.shutdown().await;
    let _ = tokio::time::timeout(Duration::from_secs(5), finished).await;
    mounted.dispose().await.unwrap();
    root.shutdown().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn a_gateway_load_keeps_the_default_line_apart_from_the_root() {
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
        send(&mut write,json!({"jsonrpc":"2.0","id":hello["id"],"result":{"instanceId":"fixture","serverVersion":"fixture","protocolVersion":3,"daemonProfile":{"kind":"product"},"features":["session.attach","session.attach.expectedCwd","session.attach.expectedConfig","session.branches","session.create","session.detach","session.history","session.history.latestTurn","session.input_lookup","session.methods","session.model.get","session.model.update","session.stop","session.submit","session.turn.get","provider.models.query"]}})).await;
        let mut attached = false;
        let mut updated = false;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let branch = request["params"]["branchId"]
                .as_str()
                .unwrap_or("line-1")
                .to_owned();
            let through = request["params"]["through"].as_u64().unwrap_or(5);
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => {
                    assert_eq!(request["params"]["expectedCwd"], json!(daemon_cwd));
                    assert_eq!(
                        request["params"]["expectedConfig"],
                        json!({"modelId":"B"}),
                        "the load hands the request's expectation to the attach"
                    );
                    attached = true;
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":2,"cwd":daemon_cwd,"model":{"providerId":"root-route","modelId":"A"},"catalogProviderId":"root-catalog","defaultBranch":{"branchId":"line-1","sequence":5}}})).await;
                }
                "session.branches" => {
                    assert!(
                        attached,
                        "the checked attach passes before the directory is read"
                    );
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"defaultBranchId":"line-1","branches":[{"branchId":"main","state":"open","head":2},{"branchId":"line-1","parentBranchId":"main","branchPoint":1,"state":"open","head":5}]}})).await;
                }
                "session.history" => {
                    if branch != "line-1" {
                        let cut = request["params"]["through"].as_u64().unwrap_or(1);
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"events":[],"through":cut,"nextBefore":null,"nextAfter":cut}})).await;
                    } else {
                        assert_eq!(branch, "line-1", "the recovery reads the default line");
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"events":[],"through":5,"nextBefore":null,"nextAfter":5}})).await;
                    }
                }
                "session.methods" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"methods":[{"name":"session.model.update","mutating":true}]}})).await;
                }
                "provider.models.query" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"models":[{"providerId":"fixture","model":{"id":"A","name":"A"}},{"providerId":"fixture","model":{"id":"B","name":"B"}},{"providerId":"fixture","model":{"id":"C","name":"C"}}],"next":null}})).await;
                }
                "session.model.get" => {
                    assert_eq!(branch, "line-1", "the line's configuration is its own");
                    if updated {
                        assert!(
                            request["params"].get("through").is_none(),
                            "post-update refresh reads latest adopted configuration"
                        );
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":"line-1","through":6,"configuration":{"model":{"providerId":"route-1","modelId":"C"},"catalogProviderId":"fixture"}}})).await;
                    } else {
                        assert_eq!(through, 5, "read at the line's own cursor");
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":"line-1","through":5,"configuration":{"model":{"providerId":"fixture","modelId":"B"}}}})).await;
                    }
                }
                "session.model.update" => {
                    assert_eq!(branch, "line-1", "the config write stays on the line");
                    assert_eq!(request["params"]["providerId"], json!("fixture"));
                    assert_eq!(request["params"]["modelId"], json!("C"));
                    updated = true;
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"model":{"providerId":"route-1","modelId":"C"},"outcome":"adopted"}})).await;
                }
                "session.turn.get" => {
                    assert_eq!(branch, "line-1", "the turn read is the default line's");
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":branch,"through":through,"turn":null,"output":null}})).await;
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
    let initialize = reply(&mut read, 1).await;
    assert!(initialize["error"].is_null(), "{initialize}");
    send(&mut write,json!({"jsonrpc":"2.0","id":2,"method":"session/load","params":{"sessionId":"session","cwd":cwd,"mcpServers":[],"_meta":{"lody":{"sessionConfig":{"version":1,"modelId":"B","configOptionValues":{}}}}}})).await;
    let loaded = reply(&mut read, 2).await;
    assert!(loaded["error"].is_null(), "{loaded}");
    assert_eq!(
        option(&loaded, "model")["currentValue"],
        json!("B"),
        "the load shows the default line's model, not the attach reply's root model: {loaded}"
    );
    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"session/set_config_option","params":{"sessionId":"session","configId":"model","value":"C"}})).await;
    let configured = reply(&mut read, 3).await;
    assert!(configured["error"].is_null(), "{configured}");
    assert_eq!(
        option(&configured, "model")["currentValue"],
        json!("C"),
        "the adopted model keeps the catalog provider its line chose: {configured}"
    );
    drop(read);
    let _ = write.shutdown().await;
    let _ = tokio::time::timeout(Duration::from_secs(5), finished).await;
    mounted.dispose().await.unwrap();
    root.shutdown().await.unwrap();
    server.await.unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acp_negotiates_entry_range_history_and_falls_back_without_entries_feature() {
    use dim_client::window::{
        EARLIER_ENTRIES, EARLIER_ENTRIES_LIMIT, INITIAL_ENTRIES, INITIAL_ENTRIES_LIMIT,
    };
    use std::sync::Arc;

    for advertise_entries in [true, false] {
        let home = tempfile::tempdir_in("/tmp").unwrap();
        let cwd = home.path().to_str().unwrap().to_owned();
        let endpoint = home.path().join("daemon.sock");
        let listener = UnixListener::bind(&endpoint).unwrap();
        std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
        let daemon_cwd = cwd.clone();
        let recorded = Arc::new(tokio::sync::Mutex::new(Vec::<Value>::new()));
        let recorded_server = recorded.clone();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut read = BufReader::new(read);
            let hello = frame(&mut read).await;
            let mut features = vec![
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
                "session.history.latestTurn",
                "session.input.pending",
                "session.input_lookup",
                "session.methods",
                "session.model.get",
                "session.model.update",
                "session.question.pending",
                "session.stop",
                "session.submit",
                "session.summaries",
                "session.turn.get",
                "provider.models.query",
            ];
            if advertise_entries {
                features.push("session.history.display.entries");
            }
            send(
                &mut write,
                json!({
                    "jsonrpc": "2.0", "id": hello["id"],
                    "result": {
                        "instanceId": "fixture", "serverVersion": "fixture",
                        "protocolVersion": 3, "daemonProfile": {"kind": "product"},
                        "features": features
                    }
                }),
            )
            .await;
            while let Some(request) = read_frame(&mut read).await {
                let method = request["method"].as_str().unwrap_or_default().to_owned();
                let id = request["id"].clone();
                match method.as_str() {
                    "session.attach" => {
                        send(
                            &mut write,
                            json!({
                                "jsonrpc": "2.0", "id": id,
                                "result": {
                                    "sequence": 10, "cwd": daemon_cwd,
                                    "model": {"providerId": "fixture", "modelId": "A"}
                                }
                            }),
                        )
                        .await;
                    }
                    "session.branches" => {
                        send(
                            &mut write,
                            json!({
                                "jsonrpc": "2.0", "id": id,
                                "result": {
                                    "defaultBranchId": "main",
                                    "branches": [{"branchId": "main", "state": "open", "head": 10}]
                                }
                            }),
                        )
                        .await;
                    }
                    "session.history.display" => {
                        recorded_server.lock().await.push(request["params"].clone());
                        let before = request["params"].get("before").and_then(Value::as_u64);
                        let reply = if before.is_none() {
                            json!({
                                "items": [{
                                    "id": "e10", "sequence": 10, "create_at": 10,
                                    "type": "input", "name": "message",
                                    "data": {"user": {"content": [{"type": "text", "text": "hi"}]}}
                                }],
                                "through": 10, "nextBefore": 10, "nextAfter": 10, "done": false
                            })
                        } else {
                            json!({
                                "items": [{
                                    "id": "e1", "sequence": 1, "create_at": 1,
                                    "type": "input", "name": "message",
                                    "data": {"user": {"content": [{"type": "text", "text": "old"}]}}
                                }],
                                "through": 10, "nextBefore": 1, "nextAfter": 10, "done": true
                            })
                        };
                        send(
                            &mut write,
                            json!({"jsonrpc": "2.0", "id": id, "result": reply}),
                        )
                        .await;
                    }
                    "session.methods" => {
                        send(
                            &mut write,
                            json!({
                                "jsonrpc": "2.0", "id": id,
                                "result": {"methods": [
                                    {"name": "session.input.pending", "mutating": false},
                                    {"name": "session.question.pending", "mutating": false},
                                    {"name": "session.exec.pending", "mutating": false},
                                    {"name": "session.turn.get", "mutating": false}
                                ]}
                            }),
                        )
                        .await;
                    }
                    "provider.models.query" => {
                        send(
                            &mut write,
                            json!({
                                "jsonrpc": "2.0", "id": id,
                                "result": {"models": [{"providerId": "fixture", "model": {"id": "A", "name": "A"}}], "next": null}
                            }),
                        )
                        .await;
                    }
                    "session.question.pending" => {
                        send(
                            &mut write,
                            json!({"jsonrpc": "2.0", "id": id, "result": {"branchId": "main", "through": 10, "batches": [], "next": null}}),
                        )
                        .await;
                    }
                    "session.input.pending" => {
                        send(
                            &mut write,
                            json!({"jsonrpc": "2.0", "id": id, "result": {"branchId": "main", "through": 10, "inputs": [], "next": null}}),
                        )
                        .await;
                    }
                    "session.exec.pending" => {
                        send(
                            &mut write,
                            json!({"jsonrpc": "2.0", "id": id, "result": {"branchId": "main", "through": 10, "tasks": [], "next": null}}),
                        )
                        .await;
                    }
                    "session.turn.get" => {
                        send(
                            &mut write,
                            json!({"jsonrpc": "2.0", "id": id, "result": {"branchId": "main", "through": 10, "turn": null, "output": null}}),
                        )
                        .await;
                    }
                    "session.detach" => {
                        send(
                            &mut write,
                            json!({"jsonrpc": "2.0", "id": id, "result": {}}),
                        )
                        .await;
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
        send(
            &mut write,
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": 1, "clientCapabilities": {}}}),
        )
        .await;
        assert!(reply(&mut read, 1).await["error"].is_null());
        send(
            &mut write,
            json!({"jsonrpc": "2.0", "id": 2, "method": "session/load", "params": {"sessionId": "session", "cwd": cwd, "mcpServers": []}}),
        )
        .await;
        let loaded = reply(&mut read, 2).await;
        assert!(loaded["error"].is_null(), "{loaded}");
        send(
            &mut write,
            json!({"jsonrpc": "2.0", "id": 3, "method": "_lody/session/history/read", "params": {"sessionId": "session", "version": 2, "before": 10, "through": 10}}),
        )
        .await;
        let history = reply(&mut read, 3).await;
        assert!(history["error"].is_null(), "{history}");

        let requests = recorded.lock().await;
        assert_eq!(requests.len(), 2, "{requests:?}");
        if advertise_entries {
            assert_eq!(requests[0]["tail"], true);
            assert_eq!(requests[0]["transcript"], true);
            assert_eq!(requests[0]["entries"], INITIAL_ENTRIES);
            assert_eq!(requests[0]["limit"], INITIAL_ENTRIES_LIMIT);
            assert_eq!(requests[1]["tail"], true);
            assert_eq!(requests[1]["transcript"], true);
            assert_eq!(requests[1]["entries"], EARLIER_ENTRIES);
            assert_eq!(requests[1]["limit"], EARLIER_ENTRIES_LIMIT);
            assert_eq!(requests[1]["before"], 10);
        } else {
            assert_eq!(requests[0]["tail"], true);
            assert_eq!(requests[0]["transcript"], true);
            assert!(requests[0].get("entries").is_none());
            assert_eq!(requests[0]["limit"], 32);
            assert_eq!(requests[1]["tail"], true);
            assert_eq!(requests[1]["transcript"], true);
            assert!(requests[1].get("entries").is_none());
            assert_eq!(requests[1]["limit"], 64);
        }
        drop(requests);
        drop(read);
        let _ = write.shutdown().await;
        let _ = tokio::time::timeout(Duration::from_secs(5), finished).await;
        mounted.dispose().await.unwrap();
        root.shutdown().await.unwrap();
        server.await.unwrap();
    }
}

#[tokio::test]
async fn setting_unchanged_model_keeps_effort_option_in_reply_and_update() {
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
        send(&mut write,json!({"jsonrpc":"2.0","id":hello["id"],"result":{"instanceId":"fixture","serverVersion":"fixture","protocolVersion":3,"daemonProfile":{"kind":"product"},"features":["session.create","session.attach","session.attach.expectedCwd","session.branches","session.detach","session.history","session.history.latestTurn","session.input_lookup","session.methods","session.model.get","session.model.update","session.stop","session.submit","session.turn.get","provider.models.query"]}})).await;
        let snapshot_a = capability_snapshot(
            "fixture",
            "A",
            json!({"supported":true,"effortOptions":["low","medium","high"]}),
        );
        let mut effort = "high".to_owned();
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":2,"cwd":daemon_cwd,"model":{"providerId":"fixture","modelId":"A"},"capabilitySnapshot":snapshot_a,"modelPreferences":{"reasoningEffort":effort}}})).await;
                }
                "session.branches" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":2}]}})).await;
                }
                "session.history" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"events":[],"through":2,"nextBefore":null,"nextAfter":2}})).await;
                }
                "session.methods" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"methods":[{"name":"session.model.update","mutating":true}]}})).await;
                }
                "provider.models.query" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"models":[{"providerId":"fixture","model":{"id":"A","name":"A"}}],"next":null}})).await;
                }
                "session.turn.get" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":"main","through":2,"turn":null,"output":null}})).await;
                }
                "session.model.update" => {
                    if let Some(next_effort) =
                        request["params"]["modelPreferences"]["reasoningEffort"].as_str()
                    {
                        effort = next_effort.to_owned();
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"model":{"providerId":"fixture","modelId":"A"},"outcome":"adopted"}})).await;
                    } else {
                        assert_eq!(request["params"]["modelId"], json!("A"));
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"model":{"providerId":"fixture","modelId":"A"},"outcome":"unchanged"}})).await;
                    }
                }
                "session.model.get" => {
                    assert_eq!(
                        effort, "low",
                        "unchanged model with snapshot skips model.get"
                    );
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":"main","through":3,"configuration":{"model":{"providerId":"fixture","modelId":"A"},"capabilitySnapshot":snapshot_a,"modelPreferences":{"reasoningEffort":effort}}}})).await;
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
    assert_eq!(option(&loaded, "model")["currentValue"], json!("A"));
    assert_eq!(option(&loaded, "effort")["currentValue"], json!("high"));

    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"session/set_config_option","params":{"sessionId":"session","configId":"model","value":"A"}})).await;
    let unchanged = reply(&mut read, 3).await;
    assert!(unchanged["error"].is_null(), "{unchanged}");
    assert_eq!(option(&unchanged, "model")["currentValue"], json!("A"));
    let effort_reply = option(&unchanged, "effort");
    assert_eq!(effort_reply["category"], json!("thought_level"));
    assert_eq!(effort_reply["currentValue"], json!("high"));
    assert_eq!(
        option_values(effort_reply),
        ["provider-default", "low", "medium", "high"]
    );
    let update = config_update(&mut read).await;
    assert_eq!(option(&update, "model")["currentValue"], json!("A"));
    let effort_update = option(&update, "effort");
    assert_eq!(effort_update["currentValue"], json!("high"));
    assert_eq!(
        option_values(effort_update),
        ["provider-default", "low", "medium", "high"]
    );

    send(&mut write,json!({"jsonrpc":"2.0","id":4,"method":"session/set_config_option","params":{"sessionId":"session","configId":"effort","value":"low"}})).await;
    let lowered = reply(&mut read, 4).await;
    assert!(lowered["error"].is_null(), "{lowered}");
    assert_eq!(option(&lowered, "effort")["currentValue"], json!("low"));
    let lowered_update = config_update(&mut read).await;
    assert_eq!(
        option(&lowered_update, "effort")["currentValue"],
        json!("low")
    );

    drop(read);
    let _ = write.shutdown().await;
    let _ = tokio::time::timeout(Duration::from_secs(5), finished).await;
    mounted.dispose().await.unwrap();
    root.shutdown().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn switching_models_refreshes_and_clears_effort_in_reply_and_update() {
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
        send(&mut write,json!({"jsonrpc":"2.0","id":hello["id"],"result":{"instanceId":"fixture","serverVersion":"fixture","protocolVersion":3,"daemonProfile":{"kind":"product"},"features":["session.create","session.attach","session.attach.expectedCwd","session.branches","session.detach","session.history","session.history.latestTurn","session.input_lookup","session.methods","session.model.get","session.model.update","session.stop","session.submit","session.turn.get","provider.models.query"]}})).await;
        let snapshot_a = capability_snapshot(
            "fixture",
            "A",
            json!({"supported":true,"effortOptions":["low","high"]}),
        );
        let snapshot_b = capability_snapshot(
            "fixture",
            "B",
            json!({"supported":true,"effortOptions":["minimal","medium","max"]}),
        );
        let snapshot_c = capability_snapshot("fixture", "C", Value::Null);
        let mut current = "A".to_owned();
        let mut sequence = 2u64;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":2,"cwd":daemon_cwd,"model":{"providerId":"fixture","modelId":"A"},"capabilitySnapshot":snapshot_a,"modelPreferences":{"reasoningEffort":"high"}}})).await;
                }
                "session.branches" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":2}]}})).await;
                }
                "session.history" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"events":[],"through":2,"nextBefore":null,"nextAfter":2}})).await;
                }
                "session.methods" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"methods":[{"name":"session.model.update","mutating":true}]}})).await;
                }
                "provider.models.query" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"models":[{"providerId":"fixture","model":{"id":"A","name":"A"}},{"providerId":"fixture","model":{"id":"B","name":"B"}},{"providerId":"fixture","model":{"id":"C","name":"C"}}],"next":null}})).await;
                }
                "session.turn.get" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":"main","through":2,"turn":null,"output":null}})).await;
                }
                "session.model.update" => {
                    let target = request["params"]["modelId"].as_str().unwrap().to_owned();
                    current = target.clone();
                    sequence += 1;
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"model":{"providerId":"fixture","modelId":target},"outcome":"adopted"}})).await;
                }
                "session.model.get" => {
                    assert!(request["params"].get("through").is_none());
                    let snapshot = match current.as_str() {
                        "B" => &snapshot_b,
                        "C" => &snapshot_c,
                        _ => &snapshot_a,
                    };
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":"main","through":sequence,"configuration":{"model":{"providerId":"fixture","modelId":current},"capabilitySnapshot":snapshot,"modelPreferences":{}}}})).await;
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
    assert_eq!(option(&loaded, "effort")["currentValue"], json!("high"));

    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"session/set_config_option","params":{"sessionId":"session","configId":"model","value":"B"}})).await;
    let switched_b = reply(&mut read, 3).await;
    assert!(switched_b["error"].is_null(), "{switched_b}");
    assert_eq!(option(&switched_b, "model")["currentValue"], json!("B"));
    let effort_b = option(&switched_b, "effort");
    assert_eq!(effort_b["category"], json!("thought_level"));
    assert_eq!(effort_b["currentValue"], json!("provider-default"));
    assert_eq!(
        option_values(effort_b),
        ["provider-default", "minimal", "medium", "max"]
    );
    let update_b = config_update(&mut read).await;
    assert_eq!(option(&update_b, "model")["currentValue"], json!("B"));
    let effort_update_b = option(&update_b, "effort");
    assert_eq!(effort_update_b["currentValue"], json!("provider-default"));
    assert_eq!(
        option_values(effort_update_b),
        ["provider-default", "minimal", "medium", "max"]
    );

    send(&mut write,json!({"jsonrpc":"2.0","id":4,"method":"session/set_config_option","params":{"sessionId":"session","configId":"model","value":"C"}})).await;
    let switched_c = reply(&mut read, 4).await;
    assert!(switched_c["error"].is_null(), "{switched_c}");
    assert_eq!(option(&switched_c, "model")["currentValue"], json!("C"));
    assert!(
        maybe_option(&switched_c, "effort").is_none(),
        "model without reasoning effort omits effort in reply: {switched_c}"
    );
    let update_c = config_update(&mut read).await;
    assert_eq!(option(&update_c, "model")["currentValue"], json!("C"));
    assert!(
        maybe_option(&update_c, "effort").is_none(),
        "model without reasoning effort omits effort in update: {update_c}"
    );

    drop(read);
    let _ = write.shutdown().await;
    let _ = tokio::time::timeout(Duration::from_secs(5), finished).await;
    mounted.dispose().await.unwrap();
    root.shutdown().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn concurrent_permission_and_configuration_events_do_not_clobber_model_update() {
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
        send(&mut write,json!({"jsonrpc":"2.0","id":hello["id"],"result":{"instanceId":"fixture","serverVersion":"fixture","protocolVersion":3,"daemonProfile":{"kind":"product"},"features":["session.create","session.attach","session.attach.expectedCwd","session.branches","session.detach","session.history","session.history.latestTurn","session.input_lookup","session.methods","session.model.get","session.model.update","session.permission.get","session.permission.update","session.stop","session.submit","session.turn.get","provider.models.query"]}})).await;
        let snapshot_a = capability_snapshot(
            "fixture",
            "A",
            json!({"supported":true,"effortOptions":["low","high"]}),
        );
        let snapshot_b = capability_snapshot(
            "fixture",
            "B",
            json!({"supported":true,"effortOptions":["minimal","max"]}),
        );
        let mut updates = 0u64;
        let mut emit_newer_on_catalog = false;
        while let Some(request) = read_frame(&mut read).await {
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let id = request["id"].clone();
            match method.as_str() {
                "session.attach" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"sequence":2,"cwd":daemon_cwd,"model":{"providerId":"fixture","modelId":"A"},"capabilitySnapshot":snapshot_a,"modelPreferences":{"reasoningEffort":"high"}}})).await;
                }
                "session.branches" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"defaultBranchId":"main","branches":[{"branchId":"main","state":"open","head":2}]}})).await;
                }
                "session.history" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"events":[],"through":2,"nextBefore":null,"nextAfter":2}})).await;
                }
                "session.methods" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"methods":[{"name":"session.model.update","mutating":true},{"name":"session.permission.get","mutating":false},{"name":"session.permission.update","mutating":true}]}})).await;
                }
                "session.permission.get" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"version":1,"policy":{"preset":"read-only"}}})).await;
                }
                "provider.models.query" => {
                    if emit_newer_on_catalog {
                        emit_newer_on_catalog = false;
                        send(&mut write,json!({"jsonrpc":"2.0","method":"session.event","params":{"sessionId":"session","branchId":"main","event":{"id":"configured-6","sequence":6,"create_at":1,"type":"context","name":"configured","data":{"timeline":"main","revision":"r6","provider_id":"fixture","model_id":"B","capability_snapshot":snapshot_b,"model_preferences":{"reasoningEffort":"minimal"}}}}})).await;
                    }
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"models":[{"providerId":"fixture","model":{"id":"A","name":"A"}},{"providerId":"fixture","model":{"id":"B","name":"B"}}],"next":null}})).await;
                }
                "session.turn.get" => {
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":"main","through":2,"turn":null,"output":null}})).await;
                }
                "session.model.update" => {
                    updates += 1;
                    let target = request["params"]["modelId"].as_str().unwrap().to_owned();
                    if updates == 1 {
                        send(&mut write,json!({"jsonrpc":"2.0","method":"session.event","params":{"sessionId":"session","branchId":"main","event":{"id":"perm-3","sequence":3,"create_at":1,"type":"permission","name":"changed","data":{"policy":{"preset":"full-access"}}}}})).await;
                    }
                    send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"model":{"providerId":"fixture","modelId":target},"outcome":"adopted"}})).await;
                }
                "session.model.get" => {
                    if updates == 1 {
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":"main","through":4,"configuration":{"model":{"providerId":"fixture","modelId":"B"},"capabilitySnapshot":snapshot_b,"modelPreferences":{"reasoningEffort":"max"}}}})).await;
                    } else {
                        emit_newer_on_catalog = true;
                        send(&mut write,json!({"jsonrpc":"2.0","id":id,"result":{"branchId":"main","through":5,"configuration":{"model":{"providerId":"fixture","modelId":"A"},"capabilitySnapshot":snapshot_a,"modelPreferences":{"reasoningEffort":"low"}}}})).await;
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
    assert!(reply(&mut read, 2).await["error"].is_null());

    send(&mut write,json!({"jsonrpc":"2.0","id":3,"method":"session/set_config_option","params":{"sessionId":"session","configId":"model","value":"B"}})).await;
    let switched = reply(&mut read, 3).await;
    assert!(switched["error"].is_null(), "{switched}");
    assert_eq!(
        option(&switched, "mode")["currentValue"],
        json!("full-access")
    );
    assert_eq!(option(&switched, "model")["currentValue"], json!("B"));
    assert_eq!(option(&switched, "effort")["currentValue"], json!("max"));
    assert_eq!(
        option_values(option(&switched, "effort")),
        ["provider-default", "minimal", "max"]
    );
    let update = config_update(&mut read).await;
    assert_eq!(
        option(&update, "mode")["currentValue"],
        json!("full-access")
    );
    assert_eq!(option(&update, "model")["currentValue"], json!("B"));
    assert_eq!(option(&update, "effort")["currentValue"], json!("max"));

    send(&mut write,json!({"jsonrpc":"2.0","id":4,"method":"session/set_config_option","params":{"sessionId":"session","configId":"model","value":"A"}})).await;
    let superseded = reply(&mut read, 4).await;
    assert!(superseded["error"].is_null(), "{superseded}");
    assert_eq!(option(&superseded, "model")["currentValue"], json!("B"));
    assert_eq!(
        option(&superseded, "effort")["currentValue"],
        json!("minimal")
    );
    let superseded_update = config_update(&mut read).await;
    assert_eq!(
        option(&superseded_update, "model")["currentValue"],
        json!("B")
    );
    assert_eq!(
        option(&superseded_update, "effort")["currentValue"],
        json!("minimal")
    );

    drop(read);
    let _ = write.shutdown().await;
    let _ = tokio::time::timeout(Duration::from_secs(5), finished).await;
    mounted.dispose().await.unwrap();
    root.shutdown().await.unwrap();
    server.await.unwrap();
}
