use super::*;
use axum::{Json, Router, extract::State, routing::post};
use std::{process::Stdio, sync::atomic::AtomicBool};

const SUMMARIZER: &str = "You summarize a coding session";

#[derive(Default)]
struct Provider {
    requests: std::sync::Mutex<Vec<Value>>,
    summary: Option<String>,
    reply: Option<String>,
    hold: AtomicBool,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
impl Provider {
    fn summaries(&self) -> usize {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|body| body.to_string().contains(SUMMARIZER))
            .count()
    }
}
async fn completion(State(provider): State<Arc<Provider>>, Json(body): Json<Value>) -> String {
    let summarizer = body.to_string().contains(SUMMARIZER);
    provider.requests.lock().unwrap().push(body);
    if summarizer && provider.hold.swap(false, Ordering::SeqCst) {
        provider.entered.notify_one();
        provider.release.notified().await;
    }
    let text = if summarizer {
        provider
            .summary
            .as_deref()
            .unwrap_or("## Current Task\nSUMMARY OF EARLIER TURNS\n## Next Step\nverify\n## User Rules\nNone.\n## Key Paths\nNone.\n## Ruled-Out Approaches\nNone.\n## Completed Work\nNone.")
    } else {
        provider.reply.as_deref().unwrap_or("ok")
    };
    format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({"id":"fixture","choices":[{"index":0,"delta":{"content":text},"finish_reason":"stop"}]})
    )
}

struct Server {
    child: tokio::process::Child,
    socket: std::path::PathBuf,
}
async fn launch(directory: &std::path::Path, profile: &[&str]) -> Server {
    let socket = directory.join("ipc/server.sock");
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .args(profile)
        .args([
            "--unix",
            socket.to_str().unwrap(),
            "--no-ws",
            "--home",
            directory.join("state").to_str().unwrap(),
        ])
        .env("HOME", directory)
        .current_dir(directory)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    output.read_line(&mut line).await.unwrap();
    assert!(!line.is_empty(), "server startup failed");
    Server { child, socket }
}
async fn launch_binary(directory: &std::path::Path) -> Server {
    launch(
        directory,
        &["--product-home", directory.join("home").to_str().unwrap()],
    )
    .await
}
async fn launch_configured(directory: &std::path::Path, configuration: &std::path::Path) -> Server {
    launch(
        directory,
        &["--model-config", configuration.to_str().unwrap()],
    )
    .await
}
async fn connect(server: &Server) -> Client {
    let mut client = Client {
        transport: Transport::Unix(BufReader::new(
            UnixStream::connect(&server.socket).await.unwrap(),
        )),
        id: 0,
        notices: vec![],
        instance: Value::Null,
        features: Value::Null,
    };
    assert_ok(
        &client
            .rpc("hello", json!({"protocolVersion":3,"clientKind":"other"}))
            .await,
    );
    client
}

async fn read(client: &mut Client, method: &str, params: Value) -> Value {
    for _ in 0..5 {
        let reply = client.rpc(method, params.clone()).await;
        if reply["error"]["data"]["appError"] != json!("operation_interrupted") {
            return reply;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("{method} stayed interrupted after five attempts");
}
async fn history(client: &mut Client, sid: &Value) -> Vec<Value> {
    let mut events = Vec::new();
    let mut after = 0;
    loop {
        let page = read(
            client,
            "session.history",
            json!({"sessionId":sid,"branchId":"main","after":after,"limit":1000}),
        )
        .await;
        assert_ok(&page);
        events.extend(page["result"]["events"].as_array().unwrap().iter().cloned());
        after = page["result"]["nextAfter"].as_u64().unwrap();
        if page["result"]["done"] == true {
            return events;
        }
    }
}
fn is(event: &Value, kind: &str) -> bool {
    format!(
        "{}/{}",
        event["type"].as_str().unwrap(),
        event["name"].as_str().unwrap()
    ) == kind
}
async fn turn(client: &mut Client, sid: &Value, text: &str) {
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":sid,"branchId":"main","text":text}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":sid,"branchId":"main"}))
            .await,
    );
}
fn big(index: usize, tokens: f64) -> String {
    format!("turn-{index} {}", "x".repeat((tokens * 4.) as usize))
}

fn assert_paired(events: &[Value]) {
    for start in events
        .iter()
        .filter(|event| is(event, "context/compaction-start"))
    {
        let results: Vec<_> = events
            .iter()
            .filter(|event| {
                is(event, "context/compaction") && event["data"]["start"] == start["sequence"]
            })
            .collect();
        assert_eq!(results.len(), 1, "{start}");
        for field in ["turn_id", "request_id", "command", "through"] {
            assert_eq!(results[0]["data"][field], start["data"][field], "{field}");
        }
    }
    for result in events
        .iter()
        .filter(|event| is(event, "context/compaction"))
    {
        if let Some(start) = result["data"]["start"].as_u64() {
            assert!(
                events.iter().any(
                    |event| event["sequence"] == start && is(event, "context/compaction-start")
                )
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn product_compaction_runs_automatically_on_request_and_settles_after_a_crash() {
    tokio::time::timeout(Duration::from_secs(120), async {
        let provider = Arc::new(Provider::default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap();
        let app = Router::new()
            .route("/v1/chat/completions", post(completion))
            .with_state(provider.clone());
        let http = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let directory = std::path::PathBuf::from("/tmp")
            .join(format!("dim-compaction-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(directory.join("home")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            directory.join("home"),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        let mut server = launch_binary(&directory).await;
        let mut client = connect(&server).await;
        let capabilities = dim_agent_types::CatalogCapabilities::with_limits(16_000, 200);
        assert_ok(&client.rpc("provider.create", json!({"providerId":"018ec73f-0000-7000-8000-000000000004","displayName":"Window","connection":{"driverKind":"openai-compatible","baseUrl":format!("http://{endpoint}/v1"),"auth":{"type":"anonymous"}},"models":[{"modelId":"small","displayName":"small","status":"active","capabilities":capabilities}],"enabled":true})).await);
        assert_ok(
            &client
                .rpc("provider.select", json!({"providerId":"018ec73f-0000-7000-8000-000000000004","modelId":"small"}))
                .await,
        );
        let created = client
            .rpc("session.create", json!({"cwd":directory,"tools":[]}))
            .await;
        assert_ok(&created);
        let sid = created["result"]["sessionId"].clone();
        assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
        let unavailable = client
            .rpc("session.context.usage", json!({"sessionId":sid,"branchId":"main"}))
            .await;
        assert_eq!(unavailable["error"]["data"]["appError"], "context_usage_unavailable");
        assert_eq!(unavailable["error"]["message"], "Context usage will be available after the next model request");
        assert!(provider.requests.lock().unwrap().is_empty());
        turn(&mut client, &sid, "initialize usage").await;
        let usage = client
            .rpc("session.context.usage", json!({"sessionId":sid,"branchId":"main"}))
            .await;
        assert_ok(&usage);
        assert_eq!(usage["result"]["contextWindow"], 16000.0);
        assert_eq!(usage["result"]["outputTokens"], 200.0);
        assert_eq!(usage["result"]["thresholdTokens"], 15800.0 - 0.2 * 15800.0);
        assert_eq!(usage["result"]["baselineSource"], "full_estimate");
        let threshold = usage["result"]["thresholdTokens"].as_f64().unwrap();
        let overhead = usage["result"]["estimatedInputTokens"].as_f64().unwrap();
        assert!(overhead > 0.);
        let size = (threshold - overhead) / 4.;
        let missing = client
            .rpc("session.context.compact", json!({"sessionId":sid}))
            .await;
        assert_eq!(missing["error"]["code"], -32602);

        let mut index = 0;
        let events = loop {
            turn(&mut client, &sid, &big(index, size)).await;
            index += 1;
            let events = history(&mut client, &sid).await;
            if events.iter().any(|event| is(event, "context/compaction")
                && event["data"]["status"] == "completed")
            {
                break events;
            }
            assert!(index < 10, "no automatic compaction");
        };
        assert_eq!(provider.summaries(), 1, "{:?}", events.iter().filter(|event| is(event, "context/compaction")).collect::<Vec<_>>());
        let result = events
            .iter()
            .find(|event| is(event, "context/compaction") && event["data"]["status"] == "completed")
            .unwrap();
        let data = &result["data"];
        assert!(data["turn_id"].is_string() && data["request_id"].is_string());
        assert!(data.get("command").is_none());
        assert_eq!(data["strategy"], "summary");
        let replacement = data["replacement"].as_array().unwrap();
        assert_eq!(data["replacement_parts"]["strategy"], 1);
        assert!(replacement[0]["content"].as_str().unwrap().starts_with("<dim-summary>"));
        assert_eq!(replacement.len(), data["pinned_inputs"].as_array().unwrap().len() + 2);
        assert!(replacement.last().unwrap()["content"].as_str().unwrap().starts_with("<dim-handoff>"));
        let start = events
            .iter()
            .find(|event| event["sequence"] == data["start"])
            .unwrap();
        assert_eq!(start["data"]["trigger"], "threshold");
        assert_eq!(start["data"]["request_id"], data["request_id"]);
        let budget = events
            .iter()
            .position(|event| is(event, "context/budget"))
            .map(|_| ());
        assert!(budget.is_none(), "context/budget stays hidden from clients");
        let blocks = events.iter().filter(|event| is(event, "input/message"))
            .filter_map(|event| event["data"]["blocks"].as_array())
            .map(Vec::len).sum::<usize>();
        assert_eq!(data["diagnostics"]["entriesReplaced"], 2 * index + 1 + blocks);
        assert_eq!(
            events.iter().position(|event| event["id"] == data["retain_from"]),
            events.iter().position(|event| event["sequence"] == data["through"]),
            "the full cut is at the fixed request boundary",
        );
        let request = provider
            .requests
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|body| !body.to_string().contains(SUMMARIZER))
            .cloned()
            .unwrap();
        let sent = request["messages"].to_string();
        assert!(sent.contains("SUMMARY OF EARLIER TURNS"));
        assert!(sent.contains(&format!("turn-{} ", index - 1)));
        assert!(!sent.contains("turn-0 "));
        for event in &events {
            if let Some(text) = event["data"]["user"]["content"][0]["text"].as_str() {
                let pinned = replacement.iter().any(|message| message["role"] == "user" && message["content"] == text);
                assert_eq!(sent.matches(text).count(), usize::from(pinned), "only retained requests survive a full cut");
            }
        }

        turn(&mut client, &sid, "small one").await;
        let before = history(&mut client, &sid).await.len();
        let reply = client
            .rpc("session.context.compact", json!({"sessionId":sid,"branchId":"main"}))
            .await;
        assert_ok(&reply);
        assert_eq!(reply["result"]["status"], "completed");
        let events = history(&mut client, &sid).await;
        let manual: Vec<_> = events[before..].iter().collect();
        assert_eq!(manual.len(), 3, "{manual:?}");
        assert!(is(manual[0], "context/compact"));
        assert!(is(manual[1], "context/compaction-start"));
        assert_eq!(manual[1]["data"]["trigger"], "manual");
        assert_eq!(manual[1]["data"]["command"], manual[0]["sequence"]);
        assert!(manual[1]["data"].get("turn_id").is_none());
        assert!(is(manual[2], "context/compaction"));
        assert_eq!(manual[2]["sequence"], reply["result"]["sequence"]);
        assert_eq!(manual[2]["data"]["start"], manual[1]["sequence"]);
        for kind in ["context/compact", "context/compaction-start", "context/compaction"] {
            let live = loop {
                let notice = client.notice("session.event").await;
                if is(&notice["params"]["event"], kind)
                    && notice["params"]["event"]["sequence"].as_u64() >= manual[0]["sequence"].as_u64()
                {
                    break notice;
                }
            };
            assert_eq!(live["params"]["branchId"], "main");
        }

        turn(&mut client, &sid, "small extra").await;
        let before = history(&mut client, &sid).await.len();
        provider.hold.store(true, Ordering::SeqCst);
        let first = client
            .send("session.context.compact", json!({"sessionId":sid,"branchId":"main"}))
            .await;
        provider.entered.notified().await;
        let mut repeated = connect(&server).await;
        let second = repeated
            .send("session.context.compact", json!({"sessionId":sid,"branchId":"main"}))
            .await;
        provider.release.notify_one();
        let first = client.response(first).await;
        let second = repeated.response(second).await;
        drop(repeated);
        assert_ok(&first);
        assert_eq!(first["result"]["status"], "completed");
        assert_eq!(second["result"], first["result"]);
        let events = history(&mut client, &sid).await;
        let joined: Vec<_> = events[before..].iter().collect();
        assert_eq!(
            joined.iter().filter(|event| is(event, "context/compact")).count(),
            1,
            "{joined:?}"
        );
        assert_eq!(
            joined
                .iter()
                .filter(|event| is(event, "context/compaction-start"))
                .count(),
            1
        );

        turn(&mut client, &sid, "small two").await;
        provider.hold.store(true, Ordering::SeqCst);
        client
            .send("session.context.compact", json!({"sessionId":sid,"branchId":"main"}))
            .await;
        provider.entered.notified().await;
        let mut observer = connect(&server).await;
        let events = loop {
            let events = history(&mut observer, &sid).await;
            if is(events.last().unwrap(), "context/compaction-start") {
                break events;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        let running = events.last().unwrap();
        assert!(is(running, "context/compaction-start"), "{running}");
        assert_eq!(running["data"]["trigger"], "manual");
        let held = running["sequence"].clone();
        let completed_before = events
            .iter()
            .filter(|event| is(event, "context/compaction") && event["data"]["status"] == "completed")
            .count();
        server.child.kill().await.unwrap();
        drop((client, observer));
        server = launch_binary(&directory).await;
        let mut client = connect(&server).await;
        assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
        let events = history(&mut client, &sid).await;
        let settled: Vec<_> = events
            .iter()
            .filter(|event| is(event, "context/compaction") && event["data"]["start"] == held)
            .collect();
        assert_eq!(settled.len(), 1);
        assert_eq!(settled[0]["data"]["status"], "cancelled");
        assert_eq!(settled[0]["data"]["reason"], "capability reloading");
        assert_eq!(
            events
                .iter()
                .filter(|event| is(event, "context/compaction")
                    && event["data"]["status"] == "completed")
                .count(),
            completed_before
        );
        let reply = client
            .rpc("session.context.compact", json!({"sessionId":sid,"branchId":"main"}))
            .await;
        assert_ok(&reply);
        assert_eq!(reply["result"]["status"], "completed");

        provider.hold.store(true, Ordering::SeqCst);
        let mut held = None;
        for _ in 0..10 {
            assert_ok(&client.rpc("session.submit", json!({"sessionId":sid,"branchId":"main","text":big(index, size)})).await);
            index += 1;
            let idle = client.send("session.idle", json!({"sessionId":sid,"branchId":"main"})).await;
            tokio::select! {
                _ = provider.entered.notified() => { held = Some(()); break; }
                reply = client.response(idle) => assert_ok(&reply),
            }
        }
        assert!(held.is_some(), "no automatic compaction was held");
        let mut observer = connect(&server).await;
        let running = loop {
            let events = history(&mut observer, &sid).await;
            let start = events
                .iter()
                .rev()
                .find(|event| is(event, "context/compaction-start"))
                .unwrap()
                .clone();
            let settled = events.iter().any(|event| {
                is(event, "context/compaction") && event["data"]["start"] == start["sequence"]
            });
            if !settled {
                break start;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        server.child.kill().await.unwrap();
        drop((client, observer));
        server = launch_binary(&directory).await;
        let mut client = connect(&server).await;
        assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
        let events = history(&mut client, &sid).await;
        let settled = events
            .iter()
            .find(|event| is(event, "context/compaction")
                && event["data"]["start"] == running["sequence"])
            .unwrap();
        assert_eq!(settled["data"]["status"], "cancelled");
        assert_eq!(settled["data"]["reason"], "capability reloading");
        assert_eq!(settled["data"]["request_id"], running["data"]["request_id"]);
        assert_paired(&events);
        server.child.kill().await.unwrap();
        http.abort();
        std::fs::remove_dir_all(directory).unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn configured_compaction_uses_the_window_declared_in_the_model_file() {
    tokio::time::timeout(Duration::from_secs(120), async {
        let provider = Arc::new(Provider::default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap();
        let app = Router::new()
            .route("/v1/chat/completions", post(completion))
            .with_state(provider.clone());
        let http = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let directory = std::path::PathBuf::from("/tmp")
            .join(format!("dim-configured-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(directory.join("state")).unwrap();
        let configuration = directory.join("models.json");
        std::fs::write(
            &configuration,
            json!({
                "defaultModel": {"providerId": "local", "modelId": "small"},
                "providers": [{"id": "local", "kind": "openai-compatible",
                    "baseUrl": format!("http://{endpoint}/v1"),
                    "models": [{"id": "small", "contextWindow": 8000, "maxOutputTokens": 200,
                        "config": {"maxTokens": 200}}]}]
            })
            .to_string(),
        )
        .unwrap();
        let mut server = launch_configured(&directory, &configuration).await;
        let mut client = connect(&server).await;
        let created = client
            .rpc("session.create", json!({"cwd":directory,"tools":[]}))
            .await;
        assert_ok(&created);
        let sid = created["result"]["sessionId"].clone();
        assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);

        turn(&mut client, &sid, "initialize usage").await;
        let usage = client
            .rpc(
                "session.context.usage",
                json!({"sessionId":sid,"branchId":"main"}),
            )
            .await;
        assert_ok(&usage);
        assert_eq!(usage["result"]["contextWindow"], 8000.0);
        assert_eq!(usage["result"]["outputTokens"], 200.0);
        assert_eq!(usage["result"]["thresholdTokens"], 7800.0 - 0.2 * 7800.0);

        let size = 1200.;
        let mut index = 0;
        let events = loop {
            turn(&mut client, &sid, &big(index, size)).await;
            index += 1;
            let events = history(&mut client, &sid).await;
            if events.iter().any(|event| {
                is(event, "context/compaction") && event["data"]["status"] == "completed"
            }) {
                break events;
            }
            assert!(index < 10, "no automatic compaction");
        };
        assert_eq!(provider.summaries(), 1);
        let result = events
            .iter()
            .find(|event| is(event, "context/compaction") && event["data"]["status"] == "completed")
            .unwrap();
        assert_eq!(result["data"]["strategy"], "summary");
        let start = events
            .iter()
            .find(|event| event["sequence"] == result["data"]["start"])
            .unwrap();
        assert_eq!(start["data"]["trigger"], "threshold");
        assert_paired(&events);

        turn(&mut client, &sid, "small one").await;
        let reply = client
            .rpc(
                "session.context.compact",
                json!({"sessionId":sid,"branchId":"main"}),
            )
            .await;
        assert_ok(&reply);
        assert_eq!(reply["result"]["status"], "completed");
        assert_eq!(provider.summaries(), 2);

        let mut images = connect(&server).await;
        let created = images
            .rpc("session.create", json!({"cwd":directory,"tools":[]}))
            .await;
        assert_ok(&created);
        let image_sid = created["result"]["sessionId"].clone();
        assert_ok(
            &images
                .rpc("session.attach", json!({"sessionId":image_sid}))
                .await,
        );
        use base64::Engine;
        let image_path = directory.join("image.png");
        std::fs::write(&image_path, base64::engine::general_purpose::STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEElEQVR42mP4zwAE/xkgFAAb8gP9PpddpAAAAABJRU5ErkJggg==").unwrap()).unwrap();
        let imported = images.rpc("attachment.import", json!({"sessionId":image_sid,"path":image_path,"image":true})).await;
        assert_ok(&imported);
        let accepted = images.rpc("attachment.read", json!({"sessionId":image_sid,"fileId":imported["result"]["attachmentId"],"offset":0})).await;
        assert_ok(&accepted);
        assert_ok(
            &images
                .rpc(
                    "session.submit",
                    json!({"sessionId":image_sid,"branchId":"main","user":{"content":[
                        {"type": "text", "text": "look"},
                        {"type": "image", "source": imported["result"]["image"]}
                    ]}}),
                )
                .await,
        );
        assert_ok(
            &images
                .rpc(
                    "session.idle",
                    json!({"sessionId":image_sid,"branchId":"main"}),
                )
                .await,
        );
        let request = provider
            .requests
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|body| !body.to_string().contains(SUMMARIZER))
            .cloned()
            .unwrap();
        assert!(request.to_string().contains(accepted["result"]["data"].as_str().unwrap()), "the vision-capable request receives the pixels: {request}");
        assert!(!request.to_string().contains("img:"), "{request}");
        assert!(history(&mut images, &image_sid).await.iter().any(|event| {
            event.to_string().contains(imported["result"]["attachmentId"].as_str().unwrap())
        }), "History preserves the image source");

        server.child.kill().await.unwrap();
        http.abort();
        std::fs::remove_dir_all(directory).unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn handover_inherits_reasoning_and_chunked_recovery_turns_it_off() {
    tokio::time::timeout(Duration::from_secs(120), async {
        let provider = Arc::new(Provider {
            reply: Some("a".repeat(600)),
            ..Default::default()
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap();
        let app = Router::new()
            .route("/v1/chat/completions", post(
                |state: State<Arc<Provider>>, Json(body): Json<Value>| async move {
                    let last = body["messages"].as_array().unwrap().last().unwrap();
                    if last.to_string().contains(SUMMARIZER) {
                        state.0.requests.lock().unwrap().push(body);
                        return Err((
                            axum::http::StatusCode::BAD_REQUEST,
                            Json(json!({"error":{
                                "code":"context_length_exceeded",
                                "type":"invalid_request_error",
                                "message":"Input exceeds the provider window"
                            }})),
                        ));
                    }
                    Ok(completion(state, Json(body)).await)
                },
            ))
            .with_state(provider.clone());
        let http = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let directory = std::path::PathBuf::from("/tmp")
            .join(format!("dim-compaction-{}", uuid::Uuid::new_v4().simple()));
        let home = directory.join("home");
        std::fs::create_dir_all(&home).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut server = launch_binary(&directory).await;
        let mut client = connect(&server).await;
        let capabilities = dim_agent_types::CatalogCapabilities {
            reasoning: true,
            ..dim_agent_types::CatalogCapabilities::with_limits(8_000, 200)
        };
        assert_ok(&client.rpc("provider.create", json!({"providerId":"018ec73f-0000-7000-8000-000000000005","displayName":"Reasoning","connection":{"driverKind":"openai-compatible","baseUrl":format!("http://{endpoint}/v1"),"auth":{"type":"anonymous"}},"models":[{"modelId":"thinking","displayName":"thinking","status":"active","capabilities":capabilities,"metadata":{"reasoning":{"supported":true,"effortOptions":["low","high"],"off":{"kind":"thinking_type","value":"disabled"}}}}],"enabled":true})).await);
        assert_ok(
            &client
                .rpc("provider.select", json!({"providerId":"018ec73f-0000-7000-8000-000000000005","modelId":"thinking"}))
                .await,
        );
        let created = client
            .rpc("session.create", json!({"cwd":directory,"tools":[]}))
            .await;
        assert_ok(&created);
        let sid = created["result"]["sessionId"].clone();
        assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
        assert_ok(
            &client
                .rpc(
                    "session.model.update",
                    json!({"sessionId":sid,"branchId":"main","modelPreferences":{"reasoningEffort":"high"}}),
                )
                .await,
        );
        turn(&mut client, &sid, "initialize usage").await;
        let usage = client
            .rpc("session.context.usage", json!({"sessionId":sid,"branchId":"main"}))
            .await;
        assert_ok(&usage);
        let threshold = usage["result"]["thresholdTokens"].as_f64().unwrap();
        let overhead = usage["result"]["estimatedInputTokens"].as_f64().unwrap();
        let size = (threshold - overhead) / 5.;
        assert!(size > 0., "the fixed request exceeds the threshold: {usage}");
        for index in 0..2 {
            turn(&mut client, &sid, &big(index, size)).await;
            let after = client
                .rpc("session.context.usage", json!({"sessionId":sid,"branchId":"main"}))
                .await;
            assert_ok(&after);
            let estimate = after["result"]["estimatedInputTokens"].as_f64().unwrap();
            assert!(
                estimate < threshold,
                "the sized turn crosses the threshold: {}",
                after["result"]
            );
        }
        let reply = client
            .rpc("session.context.compact", json!({"sessionId":sid,"branchId":"main"}))
            .await;
        assert_ok(&reply);
        assert_eq!(reply["result"]["status"], "completed");
        let (summarizer, handover, conversation) = {
            let requests = provider.requests.lock().unwrap();
            let summarizer = requests
                .iter()
                .rev()
                .find(|body| body.to_string().contains(SUMMARIZER))
                .cloned()
                .unwrap();
            let conversation = requests
                .iter()
                .rev()
                .find(|body| !body.to_string().contains(SUMMARIZER))
                .cloned()
                .unwrap();
            let handover = requests
                .iter()
                .find(|body| body.to_string().contains(SUMMARIZER))
                .cloned()
                .unwrap();
            (summarizer, handover, conversation)
        };
        assert_eq!(handover["reasoning_effort"], "high");
        assert!(handover.get("thinking").is_none());
        assert_eq!(summarizer["thinking"]["type"], "disabled", "{summarizer}");
        assert!(summarizer.get("reasoning_effort").is_none(), "{summarizer}");
        assert_eq!(conversation["reasoning_effort"], "high", "{conversation}");
        assert!(conversation.get("thinking").is_none(), "{conversation}");
        let events = history(&mut client, &sid).await;
        let completed = events
            .iter()
            .find(|event| is(event, "context/compaction") && event["data"]["status"] == "completed")
            .unwrap();
        assert_eq!(completed["data"]["diagnostics"]["strategy"]["reasoning"], "off");
        assert!(completed["data"]["diagnostics"]["strategy"].get("targetTokens").is_none());

        server.child.kill().await.unwrap();
        http.abort();
        std::fs::remove_dir_all(directory).unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_automatic_compaction_skips_a_cut_that_removes_no_more_than_its_replacement() {
    tokio::time::timeout(Duration::from_secs(120), async {
        let provider = Arc::new(Provider {
            summary: Some(format!("## Current Task\n{}\n## Next Step\nverify\n## User Rules\nNone.\n## Key Paths\nNone.\n## Ruled-Out Approaches\nNone.\n## Completed Work\nNone.", "An intentionally verbose summary with no savings. ".repeat(8))),
            ..Default::default()
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap();
        let app = Router::new()
            .route("/v1/chat/completions", post(completion))
            .with_state(provider.clone());
        let http = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let directory = std::path::PathBuf::from("/tmp")
            .join(format!("dim-compaction-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(directory.join("home")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            directory.join("home"),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        let mut server = launch_binary(&directory).await;
        let mut client = connect(&server).await;
        let (context_window, max_output_tokens) = (3_600, 200);
        let capabilities = dim_agent_types::CatalogCapabilities::with_limits(
            context_window,
            max_output_tokens,
        );
        assert_ok(&client.rpc("provider.create", json!({"providerId":"018ec73f-0000-7000-8000-000000000006","displayName":"Tight","connection":{"driverKind":"openai-compatible","baseUrl":format!("http://{endpoint}/v1"),"auth":{"type":"anonymous"}},"models":[{"modelId":"small","displayName":"small","status":"active","capabilities":capabilities}],"enabled":true})).await);
        assert_ok(
            &client
                .rpc("provider.select", json!({"providerId":"018ec73f-0000-7000-8000-000000000006","modelId":"small"}))
                .await,
        );
        let created = client
            .rpc("session.create", json!({"cwd":directory,"tools":[]}))
            .await;
        assert_ok(&created);
        let sid = created["result"]["sessionId"].clone();
        assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
        turn(&mut client, &sid, "first").await;
        let usage = client
            .rpc("session.context.usage", json!({"sessionId":sid,"branchId":"main"}))
            .await;
        assert_ok(&usage);
        let threshold = usage["result"]["thresholdTokens"].as_f64().unwrap();
        let budget = (context_window - max_output_tokens) as f64;
        let reserve = (0.10 * budget).max(16_000.).min(0.20 * budget);
        assert_eq!(threshold, budget - reserve);
        let overhead = usage["result"]["estimatedInputTokens"].as_f64().unwrap();
        assert!(
            overhead > threshold,
            "the fixed request alone crosses the threshold: {overhead}"
        );

        let events = history(&mut client, &sid).await;
        let results: Vec<_> = events
            .iter()
            .filter(|event| is(event, "context/compaction"))
            .collect();
        let request = results
            .first()
            .and_then(|event| event["data"]["diagnostics"]["estimatedInputTokens"].as_f64())
            .expect("the threshold compaction records the request estimate");
        assert!(
            request + max_output_tokens as f64 <= context_window as f64,
            "the request leaves no room for the requested output: {request} + {} > {}",
            max_output_tokens, context_window
        );
        assert_eq!(provider.summaries(), 0, "{results:?}");
        let starts: Vec<_> = events
            .iter()
            .filter(|event| is(event, "context/compaction-start"))
            .collect();
        assert_eq!(starts.len(), 1, "{events:?}");
        assert_eq!(starts[0]["data"]["trigger"], "threshold");
        assert_eq!(results.len(), 1, "{events:?}");
        assert_eq!(results[0]["data"]["status"], "skipped");
        assert_eq!(results[0]["data"]["reason"], "nothing_to_compact");
        assert_eq!(results[0]["data"]["start"], starts[0]["sequence"]);
        assert_eq!(results[0]["data"]["diagnostics"]["modelCallCount"], 0);
        assert_eq!(results[0]["data"]["diagnostics"]["entriesReplaced"], 0);

        let reply = client
            .rpc("session.context.compact", json!({"sessionId":sid,"branchId":"main"}))
            .await;
        assert_eq!(reply["error"]["data"]["appError"], "compaction_failed", "{reply}");
        assert_eq!(
            reply["error"]["message"],
            "Compacted context does not reduce input."
        );
        assert_eq!(provider.summaries(), 1);
        let events = history(&mut client, &sid).await;
        let manual = events
            .iter()
            .rev()
            .find(|event| is(event, "context/compaction"))
            .unwrap();
        assert_eq!(manual["data"]["status"], "failed");
        assert_eq!(manual["data"]["diagnostics"]["trigger"], "manual");
        assert_eq!(manual["data"]["diagnostics"]["modelCallCount"], 1);
        let diagnostics = &manual["data"]["diagnostics"];
        assert!(
            diagnostics["estimatedOutputTokens"].as_f64().unwrap()
                >= diagnostics["estimatedInputTokens"].as_f64().unwrap()
        );
        assert_eq!(diagnostics["entriesReplaced"], 0);
        assert!(manual["data"]["command"].is_u64());
        server.child.kill().await.unwrap();
        http.abort();
        std::fs::remove_dir_all(directory).unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compaction_keeps_only_enabled_instructions() {
    let provider = Arc::new(Provider::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/v1/chat/completions", post(completion))
        .with_state(provider.clone());
    let http = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let home = private_temp_dir("di-");
    let root = home.path().canonicalize().unwrap();
    let work = root.join("work");
    std::fs::create_dir(&work).unwrap();
    std::os::unix::fs::symlink("/dev/stdin", work.join("AGENTS.md")).unwrap();
    std::fs::write(root.join("AGENTS.md"), "COMPACT_USER_2986").unwrap();
    let config = root.join("models.json");
    let settings = json!({
        "defaultModel":{"providerId":"local","modelId":"small"},
        "providers":[{
            "id":"local","kind":"openai-compatible","baseUrl":format!("http://{endpoint}/v1"),
            "models":[{"id":"small","contextWindow":16000,"maxOutputTokens":200,
                "config":{"maxTokens":200}}]
        }]
    });
    std::fs::write(&config, settings.to_string()).unwrap();
    let socket = root.join("ipc/server.sock");
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .arg("--model-config")
        .arg(&config)
        .arg("--unix")
        .arg(&socket)
        .arg("--no-ws")
        .arg("--home")
        .arg(root.join("state"))
        .env("HOME", &root)
        .current_dir(&root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    output.read_line(&mut line).await.unwrap();
    assert!(!line.is_empty(), "server startup failed");
    let project = "COMPACT_PROJECT_2986";
    child
        .stdin
        .take()
        .unwrap()
        .write_all(project.as_bytes())
        .await
        .unwrap();
    let mut server = Server { child, socket };
    let mut client = connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":work,"tools":[],"projectInstructions":"off"}),
        )
        .await;
    assert_ok(&created);
    let sid = &created["result"]["sessionId"];
    let requests = || provider.requests.lock().unwrap().len();
    let new_request = |before: usize| {
        let captured = provider.requests.lock().unwrap();
        assert_eq!(captured.len(), before + 1);
        captured[before].to_string()
    };
    let before = requests();
    turn(&mut client, sid, "initial").await;
    let first = new_request(before);
    assert!(!first.contains(project) && first.contains("COMPACT_USER_2986"));
    for n in 0..5 {
        turn(&mut client, sid, &big(n, 1200.)).await;
    }
    let compact = client
        .rpc(
            "session.context.compact",
            json!({"sessionId":sid,"branchId":"main"}),
        )
        .await;
    assert_eq!(compact["result"]["status"], "completed", "{compact}");
    let before = requests();
    turn(&mut client, sid, "after compaction").await;
    let final_request = new_request(before);
    assert!(final_request.contains("SUMMARY OF EARLIER TURNS"));
    assert!(final_request.contains("COMPACT_USER_2986"));
    assert!(!final_request.contains(project));
    let enabled = client
        .rpc("session.create", json!({"cwd":work,"tools":[]}))
        .await;
    assert_ok(&enabled);
    let before = requests();
    turn(
        &mut client,
        &enabled["result"]["sessionId"],
        "read enabled project",
    )
    .await;
    assert!(
        new_request(before).contains(project),
        "the disabled Session consumed the project instruction pipe"
    );
    assert_ok(&client.rpc("daemon.shutdown", json!({"force":true})).await);
    settled("server shutdown", server.child.wait())
        .await
        .unwrap();
    http.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replacement_under_compaction_keeps_the_replaced_turn_out() {
    tokio::time::timeout(Duration::from_secs(180), async {
        let provider = Arc::new(Provider::default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap();
        let app = Router::new()
            .route("/v1/chat/completions", post(completion))
            .with_state(provider.clone());
        let http = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let directory = std::path::PathBuf::from("/tmp")
            .join(format!("dim-compaction-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(directory.join("home")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            directory.join("home"),
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        let mut server = launch_binary(&directory).await;
        let mut client = connect(&server).await;
        let capabilities = dim_agent_types::CatalogCapabilities::with_limits(16_000, 200);
        assert_ok(&client.rpc("provider.create", json!({"providerId":"018ec73f-0000-7000-8000-000000000004","displayName":"Window","connection":{"driverKind":"openai-compatible","baseUrl":format!("http://{endpoint}/v1"),"auth":{"type":"anonymous"}},"models":[{"modelId":"small","displayName":"small","status":"active","capabilities":capabilities}],"enabled":true})).await);
        assert_ok(
            &client
                .rpc("provider.select", json!({"providerId":"018ec73f-0000-7000-8000-000000000004","modelId":"small"}))
                .await,
        );
        let created = client
            .rpc("session.create", json!({"cwd":directory,"tools":[]}))
            .await;
        assert_ok(&created);
        let sid = created["result"]["sessionId"].clone();
        assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
        let old = client.rpc("session.submit", json!({
            "sessionId":sid, "branchId":"main", "text":"obsolete-message-81f2"
        })).await;
        assert_ok(&old);
        assert_ok(&client.rpc("session.idle", json!({"sessionId":sid, "branchId":"main"})).await);
        provider.requests.lock().unwrap().clear();
        let reply = client.rpc("session.branch_replace", json!({
            "sessionId":sid, "parentBranchId":"main", "at":old["result"]["event"]["sequence"],
            "submissionId":uuid::Uuid::new_v4().to_string(), "text":"edited-message-15f2"
        })).await;
        if reply.get("error").is_some() {
            let tail = history(&mut client, &sid).await;
            let kinds: Vec<String> = tail
                .iter()
                .rev()
                .take(12)
                .rev()
                .map(|event| {
                    format!(
                        "{} {}/{}",
                        event["sequence"].as_u64().unwrap_or(0),
                        event["type"].as_str().unwrap_or("?"),
                        event["name"].as_str().unwrap_or("?")
                    )
                })
                .collect();
            eprintln!("REPLACE REFUSED reply={reply} tail={kinds:?}");
        }
        assert_ok(&reply);
        let child = reply["result"]["branch"]["branchId"].as_str().unwrap();
        let on_line = json!({"sessionId":sid, "branchId":child});
        assert_ok(&client.rpc("session.idle", on_line.clone()).await);
        let usage = client.rpc("session.context.usage", on_line.clone()).await;
        assert_ok(&usage);
        let threshold = usage["result"]["thresholdTokens"].as_f64().unwrap();
        let overhead = usage["result"]["estimatedInputTokens"].as_f64().unwrap();
        for index in 0..10 {
            let text = big(index, (threshold - overhead) / 4.);
            assert_ok(&client.rpc("session.submit", json!({
                "sessionId":sid, "branchId":child, "text":text
            })).await);
            assert_ok(&client.rpc("session.idle", on_line.clone()).await);
            if provider.summaries() > 0 {
                break;
            }
        }
        assert!(provider.summaries() > 0, "the child must reach compaction");
        assert_ok(&client.rpc("session.submit", json!({
            "sessionId":sid, "branchId":child, "text":"after the summary"
        })).await);
        assert_ok(&client.rpc("session.idle", on_line).await);
        let requests = provider.requests.lock().unwrap().clone();
        let final_body = requests.last().unwrap()["messages"].to_string();
        assert!(final_body.contains("SUMMARY OF EARLIER TURNS"), "{final_body}");
        for body in requests {
            let messages = body["messages"].as_array().unwrap();
            for message in messages.iter().filter(|message| message["role"] == "user") {
                let text = message.to_string();
                for marker in ["obsolete-message-81f2", "<dim-branch-line ", "<dim-branch-parent "] {
                    assert!(!text.contains(marker), "{text}");
                }
            }
        }
        server.child.kill().await.unwrap();
        http.abort();
        std::fs::remove_dir_all(directory).unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn manual_summary_overflow_splits_and_the_next_turn_completes() {
    let provider = Arc::new(Provider {
        reply: Some("a".repeat(24_000)),
        ..Default::default()
    });
    let limit = Arc::new(AtomicUsize::new(1_000_000));
    let cap = limit.clone();
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(
                move |state: State<Arc<Provider>>, Json(body): Json<Value>| async move {
                    if serde_json::to_vec(&body).unwrap().len() > cap.load(Ordering::SeqCst) * 4 {
                        state.0.requests.lock().unwrap().push(body);
                        return Err((
                            axum::http::StatusCode::BAD_REQUEST,
                            Json(json!({"error": {
                                "code":"context_length_exceeded", "type":"invalid_request_error",
                                "message":"Input exceeds the provider window"
                            }})),
                        ));
                    }
                    Ok(completion(state, Json(body)).await)
                },
            ),
        )
        .with_state(provider.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = listener.local_addr().unwrap();
    let http = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let directory = private_temp_dir("dim-summary-");
    std::fs::create_dir(directory.path().join("home")).unwrap();
    launch_server::socket_dir_in(&directory.path().join("home"));
    let mut server = launch_binary(directory.path()).await;
    let mut client = connect(&server).await;
    let created = client.rpc("session.create", json!({
        "cwd": directory.path(), "model":{"modelId":"startup-fixture"},
        "startup":{
            "connection":{"baseUrl":format!("http://{endpoint}/v1"),"apiFormat":"openai-compatible","apiKey":"fixture"},
            "contextWindow":1_000_000, "maxOutputTokens":8_000
        }
    })).await;
    assert_ok(&created);
    let sid = &created["result"]["sessionId"];
    assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
    for i in 0..6 {
        turn(&mut client, sid, &big(i, 2_000.)).await;
    }
    assert_eq!(provider.summaries(), 0);
    limit.store(30_000, Ordering::SeqCst);
    let result = client
        .rpc(
            "session.context.compact",
            json!({"sessionId":sid,"branchId":"main"}),
        )
        .await;
    assert_ok(&result);
    assert_eq!(result["result"]["status"], "completed");
    turn(&mut client, sid, "continue").await;
    let events = history(&mut client, sid).await;
    let end = events.iter().rfind(|e| is(e, "turn/end")).unwrap();
    assert_eq!(end["data"]["status"], "completed");
    {
        let requests = provider.requests.lock().unwrap();
        let sizes: Vec<_> = requests
            .iter()
            .map(|r| serde_json::to_vec(r).unwrap().len().div_ceil(4))
            .collect();
        assert_eq!(sizes.len(), 11, "{sizes:?}");
        assert!(sizes[5..8].iter().all(|&size| size > 30_000), "{sizes:?}");
        assert!(sizes[8..].iter().all(|&size| size <= 30_000), "{sizes:?}");
        assert!(
            requests.last().unwrap()["messages"]
                .to_string()
                .contains("SUMMARY OF EARLIER TURNS")
        );
    }
    assert_ok(&client.rpc("daemon.shutdown", json!({"force":true})).await);
    settled("server shutdown", server.child.wait())
        .await
        .unwrap();
    http.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn environment_context_and_input_guide_off_survive_compaction_and_restart_resume() {
    let provider = Arc::new(Provider::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/v1/chat/completions", post(completion))
        .with_state(provider.clone());
    let http = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let home = private_temp_dir("di-optout-");
    let root = home.path().canonicalize().unwrap();
    let work = root.join("work");
    std::fs::create_dir(&work).unwrap();
    let config = root.join("models.json");
    let settings = json!({
        "defaultModel":{"providerId":"local","modelId":"small"},
        "providers":[{
            "id":"local","kind":"openai-compatible","baseUrl":format!("http://{endpoint}/v1"),
            "models":[{"id":"small","contextWindow":16000,"maxOutputTokens":200,
                "config":{"maxTokens":200}}]
        }]
    });
    std::fs::write(&config, settings.to_string()).unwrap();

    let mut server = launch_configured(&root, &config).await;
    let mut client = connect(&server).await;

    let default_created = client
        .rpc("session.create", json!({"cwd": work, "tools": []}))
        .await;
    assert_ok(&default_created);
    let default_sid = default_created["result"]["sessionId"].clone();
    let before = provider.requests.lock().unwrap().len();
    turn(&mut client, &default_sid, "default check").await;
    let default_req = provider.requests.lock().unwrap()[before].clone();
    let default_text = default_req.to_string();
    assert!(
        default_text.contains("dim/environment/context"),
        "default session must emit environment context: {default_text}"
    );
    assert!(
        default_text.contains("# How to read your input"),
        "default session must include PromptGuide framing: {default_text}"
    );

    let host_prompt = "HOST_EXACT_PROMPT_3538";
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": work,
                "tools": [],
                "systemPrompt": host_prompt,
                "environmentContext": "off",
                "inputGuide": "off",
            }),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].clone();

    let assert_opt_out_request = |req: &Value, label: &str| {
        let serialized = req.to_string();
        assert!(
            !serialized.contains("dim/environment/context"),
            "{label}: unexpected dim/environment/context: {serialized}"
        );
        for tag in ["<cwd>", "<home>", "<shell>", "<platform>", "<timezone>"] {
            assert!(
                !serialized.contains(tag),
                "{label}: unexpected {tag} tag: {serialized}"
            );
        }
        let system = req["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["role"] == "system")
            .expect("system message present")["content"]
            .as_str()
            .expect("system content string");
        assert!(
            system.contains(host_prompt),
            "{label}: missing host systemPrompt: {system}"
        );
        assert!(
            !system.contains("# How to read your input"),
            "{label}: unexpected PromptGuide heading: {system}"
        );
        assert!(
            !system.contains("Only tags placed by the runtime mark structure."),
            "{label}: unexpected PromptGuide tail: {system}"
        );
    };

    let before = provider.requests.lock().unwrap().len();
    turn(&mut client, &sid, "initial opt-out").await;
    let first_req = provider.requests.lock().unwrap()[before].clone();
    assert_opt_out_request(&first_req, "initial turn");

    for n in 0..5 {
        turn(&mut client, &sid, &big(n, 1200.)).await;
    }
    let compact = client
        .rpc(
            "session.context.compact",
            json!({"sessionId": sid, "branchId": "main"}),
        )
        .await;
    assert_eq!(compact["result"]["status"], "completed", "{compact}");

    let before = provider.requests.lock().unwrap().len();
    turn(&mut client, &sid, "after compaction").await;
    let compacted_req = provider.requests.lock().unwrap()[before].clone();
    assert!(
        compacted_req
            .to_string()
            .contains("SUMMARY OF EARLIER TURNS"),
        "compacted turn must carry summary: {compacted_req}"
    );
    assert_opt_out_request(&compacted_req, "after compaction");

    assert_ok(&client.rpc("daemon.shutdown", json!({"force":true})).await);
    settled("server shutdown", server.child.wait())
        .await
        .unwrap();

    let mut restarted = launch_configured(&root, &config).await;
    let mut reconnected = connect(&restarted).await;
    assert_ok(
        &reconnected
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );
    assert_ok(
        &reconnected
            .rpc(
                "session.prompt.refresh",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );
    let before = provider.requests.lock().unwrap().len();
    turn(&mut reconnected, &sid, "after restart and resume").await;
    let resumed_req = provider.requests.lock().unwrap()[before].clone();
    assert_opt_out_request(&resumed_req, "after restart resume");

    assert_ok(
        &reconnected
            .rpc("daemon.shutdown", json!({"force":true}))
            .await,
    );
    settled("restarted server shutdown", restarted.child.wait())
        .await
        .unwrap();
    http.abort();
}
