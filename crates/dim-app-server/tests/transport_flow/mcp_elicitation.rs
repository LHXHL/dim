use super::deletion::Store;
use super::*;
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response, Sse, sse::Event},
    routing::post,
};
use dim_agent_capabilities::tool_registry::mcp_names;
use dim_agent_types::{MCP_ELICITATION_FORM_FEATURE, MCP_ELICITATION_URL_FEATURE};
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::atomic::AtomicI64;
use tokio::sync::{Notify, mpsc, oneshot};

const BOTH_ELICITATION_FEATURES: &[&str] =
    &[MCP_ELICITATION_FORM_FEATURE, MCP_ELICITATION_URL_FEATURE];

struct MockMcp {
    init_capabilities: std::sync::Mutex<Vec<Value>>,
    elicit_responses: std::sync::Mutex<Vec<Value>>,
    pending: std::sync::Mutex<HashMap<i64, oneshot::Sender<Value>>>,
    get_streams: std::sync::Mutex<Vec<mpsc::UnboundedSender<String>>>,
    get_connected: Notify,
    stop: CancellationToken,
    next_id: AtomicI64,
    sessions: AtomicUsize,
}

impl MockMcp {
    fn new(stop: CancellationToken) -> Arc<Self> {
        Arc::new(Self {
            init_capabilities: std::sync::Mutex::default(),
            elicit_responses: std::sync::Mutex::default(),
            pending: std::sync::Mutex::default(),
            get_streams: std::sync::Mutex::default(),
            get_connected: Notify::new(),
            stop,
            next_id: AtomicI64::new(100),
            sessions: AtomicUsize::new(0),
        })
    }

    fn init_capabilities(&self) -> Vec<Value> {
        self.init_capabilities.lock().unwrap().clone()
    }

    fn elicit_responses(&self) -> Vec<Value> {
        self.elicit_responses.lock().unwrap().clone()
    }

    async fn wait_for_get_stream(&self) {
        settled("MCP standalone GET SSE stream connects", async {
            loop {
                let notified = self.get_connected.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if !self.get_streams.lock().unwrap().is_empty() {
                    return;
                }
                notified.await;
            }
        })
        .await;
    }

    fn send_get_elicitation(&self, params: Value) -> oneshot::Receiver<Value> {
        let elicit_id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(elicit_id, tx);
        let payload = json!({
            "jsonrpc": "2.0",
            "id": elicit_id,
            "method": "elicitation/create",
            "params": params
        })
        .to_string();
        let streams = self.get_streams.lock().unwrap();
        let stream = streams
            .last()
            .expect("standalone GET SSE stream must be connected");
        stream
            .send(payload)
            .expect("standalone GET SSE stream open");
        rx
    }
}

async fn mock_mcp_get(State(mcp): State<Arc<MockMcp>>, headers: HeaderMap) -> Response {
    let session = headers
        .get("mcp-session-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let (tx, rx) = mpsc::unbounded_channel::<String>();
    mcp.get_streams.lock().unwrap().push(tx);
    mcp.get_connected.notify_waiters();
    let stop = mcp.stop.clone();
    let stream = futures_util::stream::unfold((rx, stop), |(mut rx, stop)| async move {
        tokio::select! {
            _ = stop.cancelled() => None,
            payload = rx.recv() => {
                payload.map(|payload| {
                    (
                        Ok::<Event, Infallible>(Event::default().data(payload)),
                        (rx, stop),
                    )
                })
            }
        }
    });
    let mut response = Sse::new(stream).into_response();
    if let Some(sid) = session {
        response
            .headers_mut()
            .insert("mcp-session-id", sid.parse().unwrap());
    }
    response
}

async fn mock_mcp_post(
    State(mcp): State<Arc<MockMcp>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if body.get("method").is_none() {
        if let Some(id) = body.get("id").and_then(Value::as_i64)
            && let Some(sender) = mcp.pending.lock().unwrap().remove(&id)
        {
            mcp.elicit_responses.lock().unwrap().push(body.clone());
            let _ = sender.send(body);
        }
        return StatusCode::ACCEPTED.into_response();
    }
    let method = body["method"].as_str().unwrap_or_default();
    let Some(id) = body.get("id").cloned() else {
        return StatusCode::ACCEPTED.into_response();
    };
    let session = headers
        .get("mcp-session-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    match method {
        "initialize" => {
            mcp.init_capabilities
                .lock()
                .unwrap()
                .push(body["params"]["capabilities"].clone());
            let sid = format!("s{}", mcp.sessions.fetch_add(1, Ordering::SeqCst) + 1);
            let mut response = Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": { "tools": { "listChanged": true } },
                    "serverInfo": { "name": "elicitation-test", "version": "1" }
                }
            }))
            .into_response();
            response
                .headers_mut()
                .insert("mcp-session-id", sid.parse().unwrap());
            response
        }
        "tools/list" => {
            let mut response = Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "tools": [
                        {
                            "name": "ask_form",
                            "description": "Requests structured deployment parameters from the user",
                            "inputSchema": { "type": "object" }
                        },
                        {
                            "name": "ask_url",
                            "description": "Requests URL confirmation from the user",
                            "inputSchema": { "type": "object" }
                        },
                        {
                            "name": "ask_bad_url",
                            "description": "Attempts an unsafe URL scheme",
                            "inputSchema": { "type": "object" }
                        }
                    ]
                }
            }))
            .into_response();
            if let Some(sid) = session {
                response
                    .headers_mut()
                    .insert("mcp-session-id", sid.parse().unwrap());
            }
            response
        }
        "tools/call" => {
            let name = body["params"]["name"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let elicit_id = mcp.next_id.fetch_add(1, Ordering::SeqCst);
            let elicit_params = match name.as_str() {
                "ask_form" => json!({
                    "mode": "form",
                    "message": "Enter deploy settings",
                    "requestedSchema": {
                        "type": "object",
                        "properties": {
                            "env": { "type": "string", "enum": ["staging", "prod"] },
                            "confirm": { "type": "boolean" }
                        },
                        "required": ["env", "confirm"]
                    }
                }),
                "ask_url" => json!({
                    "mode": "url",
                    "message": "Complete setup in browser",
                    "url": "https://example.test/authorize",
                    "elicitationId": "elicit-42"
                }),
                "ask_bad_url" => json!({
                    "mode": "url",
                    "message": "Unsafe URL",
                    "url": "javascript:alert(1)",
                    "elicitationId": "elicit-bad"
                }),
                other => panic!("unexpected MCP tool call: {other}"),
            };
            let (tx, rx) = oneshot::channel();
            mcp.pending.lock().unwrap().insert(elicit_id, tx);
            let (sse_tx, sse_rx) = mpsc::unbounded_channel::<String>();
            let _ = sse_tx.send(
                json!({
                    "jsonrpc": "2.0",
                    "id": elicit_id,
                    "method": "elicitation/create",
                    "params": elicit_params
                })
                .to_string(),
            );
            let mcp_clone = mcp.clone();
            tokio::spawn(async move {
                let outcome = rx.await;
                mcp_clone.pending.lock().unwrap().remove(&elicit_id);
                let text = match outcome {
                    Ok(reply) => reply.to_string(),
                    Err(_) => "aborted".to_owned(),
                };
                let _ = sse_tx.send(
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": text }]
                        }
                    })
                    .to_string(),
                );
            });
            let stream = futures_util::stream::unfold(sse_rx, |mut rx| async move {
                rx.recv()
                    .await
                    .map(|payload| (Ok::<Event, Infallible>(Event::default().data(payload)), rx))
            });
            let mut response = Sse::new(stream).into_response();
            if let Some(sid) = session {
                response
                    .headers_mut()
                    .insert("mcp-session-id", sid.parse().unwrap());
            }
            response
        }
        other => panic!("unexpected MCP method: {other}"),
    }
}

async fn start_mock_mcp() -> (Arc<MockMcp>, String, CancellationToken) {
    let stop = CancellationToken::new();
    let mcp = MockMcp::new(stop.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let app = Router::new()
        .route(
            "/mcp",
            post(mock_mcp_post)
                .get(mock_mcp_get)
                .delete(|| async { StatusCode::NO_CONTENT }),
        )
        .with_state(mcp.clone());
    tokio::spawn(
        axum::serve(listener, app)
            .with_graceful_shutdown(stop.clone().cancelled_owned())
            .into_future(),
    );
    (mcp, url, stop)
}

async fn launch_with_mcp(store: &Store, mcp_url: &str) -> (RunningServer, tempfile::TempDir) {
    let home = private_temp_dir("dim-mcp-elicit-");
    let mut config = store.config();
    config.product_home = Some(home.path().to_owned());
    std::fs::write(
        home.path().join("mcp.json"),
        json!({
            "mcpServers": {
                "docs": {
                    "type": "http",
                    "url": mcp_url
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let (server, _) = launch_with(Arc::new(MockTools), config, |_| {}).await;
    (server, home)
}

async fn create_mcp_session(client: &mut Client, interactive: bool) -> String {
    let provider = client
        .rpc(
            "provider.create",
            json!({
                "providerId": "018ec73f-0000-7000-8000-000000000007",
                "displayName": "Fixture",
                "connection": {
                    "driverKind": "openai-compatible",
                    "baseUrl": "http://localhost/v1",
                    "auth": {"type": "anonymous"}
                },
                "models": [{
                    "modelId": "fixture",
                    "displayName": "Fixture",
                    "status": "active",
                    "capabilities": dim_agent_types::CatalogCapabilities::with_limits(128_000, 16_384)
                }],
                "enabled": true
            }),
        )
        .await;
    if provider.get("error").is_none() {
        assert_ok(
            &client
                .rpc(
                    "provider.select",
                    json!({
                        "providerId": "018ec73f-0000-7000-8000-000000000007",
                        "modelId": "fixture"
                    }),
                )
                .await,
        );
    }
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": std::env::temp_dir().to_str().unwrap(),
                "interactive": interactive,
                "permissionPolicy": {
                    "preset": "full-access",
                    "allowedTools": [],
                    "disallowedTools": []
                }
            }),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );
    settled("MCP server docs becomes ready", async {
        loop {
            let reply = client.rpc("session.mcp", json!({"sessionId": sid})).await;
            assert_ok(&reply);
            let ready = reply["result"]["servers"]
                .as_array()
                .is_some_and(|servers| {
                    servers
                        .iter()
                        .any(|server| server["id"] == "docs" && server["state"] == "ready")
                });
            if ready {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;
    sid
}

async fn next_elicitation_notice(client: &mut Client, kind: &str) -> Value {
    settled("an MCP elicitation session notice arrives", async {
        loop {
            let notice = client.notice("session.notice").await;
            let params = &notice["params"];
            if params["source"] == "mcpElicitation" && params["kind"] == kind {
                return params["data"].clone();
            }
        }
    })
    .await
}

fn app_error(reply: &Value) -> &str {
    reply["error"]["data"]["appError"]
        .as_str()
        .unwrap_or_else(|| panic!("expected an error reply: {reply}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn form_accept_decline_cancel_validation_and_attention() {
    let (mcp, url, stop_mcp) = start_mock_mcp().await;
    let store = Store::new();
    let (server, _home) = launch_with_mcp(&store, &url).await;

    let mut worker =
        Client::new_version_offering(&server, false, 4, BOTH_ELICITATION_FEATURES).await;
    let mut watcher = Client::new_version(&server, false, 4).await;
    assert_ok(&watcher.rpc("session.attention.watch", json!({})).await);

    let hello_features = worker.features.as_array().unwrap();
    assert!(
        hello_features.contains(&json!(MCP_ELICITATION_FORM_FEATURE)),
        "server hello must advertise form elicitation feature: {hello_features:?}"
    );
    assert!(
        hello_features.contains(&json!(MCP_ELICITATION_URL_FEATURE)),
        "server hello must advertise url elicitation feature: {hello_features:?}"
    );

    let sid = create_mcp_session(&mut worker, true).await;

    let init_caps = mcp.init_capabilities();
    assert!(!init_caps.is_empty());
    assert_eq!(
        init_caps[0]["elicitation"]["form"]["schemaValidation"],
        json!(true),
        "interactive leader session advertises form elicitation with schema validation: {:?}",
        init_caps[0]
    );
    assert!(
        init_caps[0]["elicitation"]["url"].is_object(),
        "interactive leader session advertises url elicitation: {:?}",
        init_caps[0]
    );

    let methods = worker
        .rpc("session.methods", json!({"sessionId": sid}))
        .await;
    assert_ok(&methods);
    let listed = methods["result"]["methods"].as_array().unwrap();
    assert!(
        listed.contains(&json!({"name": "session.mcp_elicitation.pending", "mutating": false}))
    );
    assert!(listed.contains(&json!({"name": "session.mcp_elicitation.respond", "mutating": true})));

    let tool = mcp_names::mint("docs", "docs", "ask_form");
    assert_ok(
        &worker
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": format!("tool:{tool} {{}}")}),
            )
            .await,
    );

    let requested = next_elicitation_notice(&mut worker, "elicitationRequested").await;
    let request_id = requested["requestId"].as_str().unwrap().to_owned();
    assert_eq!(requested["sessionId"], sid);
    assert_eq!(requested["serverId"], "docs");
    assert_eq!(requested["branchId"], "main");
    assert_eq!(requested["toolName"], "ask_form");
    assert_eq!(requested["mode"], "form");
    assert_eq!(requested["message"], "Enter deploy settings");
    assert!(requested["requestedSchema"]["properties"]["env"].is_object());

    let attention = settled("attention increments for elicitation", async {
        loop {
            let notice = watcher.notice("session.attention.changed").await;
            if notice["params"]["sessionId"] == sid
                && notice["params"]["pendingElicitationCount"] == 1
            {
                return notice["params"].clone();
            }
        }
    })
    .await;
    assert_eq!(attention["pendingElicitationCount"], 1);
    assert!(attention["lastAttentionAt"].as_u64().is_some());

    let list = watcher.rpc("session.attention.list", json!({})).await;
    assert_ok(&list);
    assert_eq!(list["result"]["branches"].as_array().unwrap().len(), 1);
    assert_eq!(list["result"]["branches"][0]["pendingElicitationCount"], 1);

    let pending = worker
        .rpc("session.mcp_elicitation.pending", json!({"sessionId": sid}))
        .await;
    assert_ok(&pending);
    assert_eq!(pending["result"]["requests"].as_array().unwrap().len(), 1);
    assert_eq!(pending["result"]["requests"][0]["requestId"], request_id);

    let bad_schema = worker
        .rpc(
            "session.mcp_elicitation.respond",
            json!({
                "sessionId": sid,
                "requestId": request_id,
                "action": "accept",
                "content": {"env": "invalid", "confirm": true}
            }),
        )
        .await;
    assert_eq!(app_error(&bad_schema), "invalid_params");
    assert!(
        mcp.elicit_responses().is_empty(),
        "invalid form payload must not reach the MCP server"
    );

    let bad_decline = worker
        .rpc(
            "session.mcp_elicitation.respond",
            json!({
                "sessionId": sid,
                "requestId": request_id,
                "action": "decline",
                "content": {"env": "staging", "confirm": true}
            }),
        )
        .await;
    assert_eq!(app_error(&bad_decline), "invalid_params");

    let accepted = worker
        .rpc(
            "session.mcp_elicitation.respond",
            json!({
                "sessionId": sid,
                "requestId": request_id,
                "action": "accept",
                "content": {"env": "staging", "confirm": true}
            }),
        )
        .await;
    assert_ok(&accepted);
    assert_eq!(accepted["result"]["action"], "accept");

    let resolved = next_elicitation_notice(&mut worker, "elicitationResolved").await;
    assert_eq!(resolved["requestId"], request_id);
    assert_eq!(resolved["action"], "accept");
    assert!(
        !resolved.to_string().contains("staging"),
        "resolved notice must not leak user form values: {resolved}"
    );

    settled("attention clears after response", async {
        loop {
            let notice = watcher.notice("session.attention.changed").await;
            if notice["params"]["sessionId"] == sid
                && notice["params"].get("pendingElicitationCount").is_none()
            {
                return;
            }
        }
    })
    .await;

    assert_ok(
        &worker
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );
    let responses = mcp.elicit_responses();
    assert_eq!(responses.len(), 1);
    assert_eq!(responses[0]["result"]["action"], "accept");
    assert_eq!(
        responses[0]["result"]["content"],
        json!({"env": "staging", "confirm": true})
    );

    let repeat = worker
        .rpc(
            "session.mcp_elicitation.respond",
            json!({
                "sessionId": sid,
                "requestId": request_id,
                "action": "decline"
            }),
        )
        .await;
    assert_eq!(app_error(&repeat), "elicitation_not_pending");

    assert_ok(
        &worker
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": format!("tool:{tool} {{}}")}),
            )
            .await,
    );
    let second = next_elicitation_notice(&mut worker, "elicitationRequested").await;
    let second_id = second["requestId"].as_str().unwrap().to_owned();
    assert_ok(
        &worker
            .rpc(
                "session.mcp_elicitation.respond",
                json!({"sessionId": sid, "requestId": second_id, "action": "decline"}),
            )
            .await,
    );
    let second_resolved = next_elicitation_notice(&mut worker, "elicitationResolved").await;
    assert_eq!(second_resolved["action"], "decline");
    assert_ok(
        &worker
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );
    let responses = mcp.elicit_responses();
    assert_eq!(responses.len(), 2);
    assert_eq!(responses[1]["result"]["action"], "decline");

    assert_ok(
        &worker
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": format!("tool:{tool} {{}}")}),
            )
            .await,
    );
    let third = next_elicitation_notice(&mut worker, "elicitationRequested").await;
    let third_id = third["requestId"].as_str().unwrap().to_owned();
    assert_ok(
        &worker
            .rpc(
                "session.stop",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );
    let third_resolved = next_elicitation_notice(&mut worker, "elicitationResolved").await;
    assert_eq!(third_resolved["requestId"], third_id);
    assert_eq!(third_resolved["action"], "cancel");
    assert_ok(
        &worker
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );
    let pending_after_stop = worker
        .rpc("session.mcp_elicitation.pending", json!({"sessionId": sid}))
        .await;
    assert_ok(&pending_after_stop);
    assert_eq!(pending_after_stop["result"]["requests"], json!([]));

    stop_mcp.cancel();
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn url_mode_and_unsafe_scheme_rejection() {
    let (mcp, url, stop_mcp) = start_mock_mcp().await;
    let store = Store::new();
    let (server, _home) = launch_with_mcp(&store, &url).await;
    let mut client =
        Client::new_version_offering(&server, false, 4, BOTH_ELICITATION_FEATURES).await;
    let sid = create_mcp_session(&mut client, true).await;

    let url_tool = mcp_names::mint("docs", "docs", "ask_url");
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": format!("tool:{url_tool} {{}}")}),
            )
            .await,
    );
    let requested = next_elicitation_notice(&mut client, "elicitationRequested").await;
    let request_id = requested["requestId"].as_str().unwrap().to_owned();
    assert_eq!(requested["mode"], "url");
    assert_eq!(requested["url"], "https://example.test/authorize");
    assert_eq!(requested["elicitationId"], "elicit-42");

    let with_content = client
        .rpc(
            "session.mcp_elicitation.respond",
            json!({
                "sessionId": sid,
                "requestId": request_id,
                "action": "accept",
                "content": {"unexpected": true}
            }),
        )
        .await;
    assert_eq!(app_error(&with_content), "invalid_params");

    assert_ok(
        &client
            .rpc(
                "session.mcp_elicitation.respond",
                json!({"sessionId": sid, "requestId": request_id, "action": "accept"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );
    let responses = mcp.elicit_responses();
    assert_eq!(responses.len(), 1);
    assert_eq!(responses[0]["result"]["action"], "accept");
    assert!(responses[0]["result"].get("content").is_none());

    let bad_url_tool = mcp_names::mint("docs", "docs", "ask_bad_url");
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": format!("tool:{bad_url_tool} {{}}")}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );
    let responses = mcp.elicit_responses();
    assert_eq!(responses.len(), 2);
    assert_eq!(
        responses[1]["error"]["code"],
        json!(-32602),
        "unsafe URL scheme must be rejected as invalid params: {:?}",
        responses[1]
    );
    let pending = client
        .rpc("session.mcp_elicitation.pending", json!({"sessionId": sid}))
        .await;
    assert_ok(&pending);
    assert_eq!(pending["result"]["requests"], json!([]));

    stop_mcp.cancel();
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn non_interactive_session_omits_capability_and_fails_closed() {
    let (mcp, url, stop_mcp) = start_mock_mcp().await;
    let store = Store::new();
    let (server, _home) = launch_with_mcp(&store, &url).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let sid = create_mcp_session(&mut client, false).await;

    let init_caps = mcp.init_capabilities();
    assert!(!init_caps.is_empty());
    assert!(
        init_caps[0].get("elicitation").is_none(),
        "non-interactive session must not advertise elicitation capability: {:?}",
        init_caps[0]
    );

    let tool = mcp_names::mint("docs", "docs", "ask_form");
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": format!("tool:{tool} {{}}")}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );
    let responses = mcp.elicit_responses();
    assert_eq!(responses.len(), 1);
    assert_eq!(responses[0]["result"]["action"], "decline");
    assert!(
        client
            .notices
            .iter()
            .all(|notice| notice["params"]["source"] != "mcpElicitation"),
        "non-interactive session must not emit elicitation notices"
    );

    stop_mcp.cancel();
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn detached_interactive_session_declines_and_last_responder_leaving_cancels_pending() {
    let (mcp, url, stop_mcp) = start_mock_mcp().await;
    let store = Store::new();
    let (server, _home) = launch_with_mcp(&store, &url).await;

    let mut controller = Client::new_version(&server, false, 4).await;
    let sid = create_mcp_session(&mut controller, true).await;
    assert_ok(
        &controller
            .rpc("session.detach", json!({"sessionId": sid}))
            .await,
    );

    let tool = mcp_names::mint("docs", "docs", "ask_form");
    assert_ok(
        &controller
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": format!("tool:{tool} {{}}")}),
            )
            .await,
    );
    assert_ok(
        &controller
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );
    let responses = mcp.elicit_responses();
    assert_eq!(responses.len(), 1);
    assert_eq!(
        responses[0]["result"]["action"], "decline",
        "detached interactive session must decline immediately: {:?}",
        responses[0]
    );

    let mut responder_a =
        Client::new_version_offering(&server, false, 4, BOTH_ELICITATION_FEATURES).await;
    let mut responder_b =
        Client::new_version_offering(&server, false, 4, BOTH_ELICITATION_FEATURES).await;
    assert_ok(
        &responder_a
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );
    assert_ok(
        &responder_b
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );

    assert_ok(
        &controller
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": format!("tool:{tool} {{}}")}),
            )
            .await,
    );
    let requested = next_elicitation_notice(&mut responder_a, "elicitationRequested").await;
    let request_id = requested["requestId"].as_str().unwrap().to_owned();

    assert_ok(
        &responder_a
            .rpc("session.detach", json!({"sessionId": sid}))
            .await,
    );
    let still_pending = controller
        .rpc("session.mcp_elicitation.pending", json!({"sessionId": sid}))
        .await;
    assert_ok(&still_pending);
    assert_eq!(
        still_pending["result"]["requests"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "pending elicitation must remain while a second responder is still attached: {still_pending}"
    );
    assert_eq!(
        still_pending["result"]["requests"][0]["requestId"],
        request_id
    );

    drop(responder_b);
    assert_ok(
        &controller
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );
    let responses = mcp.elicit_responses();
    assert_eq!(responses.len(), 2);
    assert_eq!(
        responses[1]["result"]["action"], "cancel",
        "last responder disconnecting must cancel pending elicitation: {:?}",
        responses[1]
    );
    let after = controller
        .rpc("session.mcp_elicitation.pending", json!({"sessionId": sid}))
        .await;
    assert_ok(&after);
    assert_eq!(after["result"]["requests"], json!([]));

    stop_mcp.cancel();
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn second_branch_attributes_and_cancels_elicitation_independently() {
    let (mcp, url, stop_mcp) = start_mock_mcp().await;
    let store = Store::new();
    let (server, _home) = launch_with_mcp(&store, &url).await;

    let mut client =
        Client::new_version_offering(&server, false, 4, BOTH_ELICITATION_FEATURES).await;
    let sid = create_mcp_session(&mut client, true).await;

    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": "seed"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );
    let history = client
        .rpc(
            "session.history",
            json!({"sessionId": sid, "branchId": "main", "after": 0, "limit": 256}),
        )
        .await;
    assert_ok(&history);
    let cut = history["result"]["through"].as_u64().unwrap();

    let tool = mcp_names::mint("docs", "docs", "ask_form");
    let created_branch = client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId": sid,
                "parentBranchId": "main",
                "at": cut,
                "prompt": format!("tool:{tool} {{}}")
            }),
        )
        .await;
    assert_ok(&created_branch);
    let side = created_branch["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();

    let requested = next_elicitation_notice(&mut client, "elicitationRequested").await;
    assert_eq!(
        requested["branchId"], side,
        "elicitation must stay attributed to originating branch: {requested}"
    );

    let side_pending = client
        .rpc(
            "session.mcp_elicitation.pending",
            json!({"sessionId": sid, "branchId": side}),
        )
        .await;
    assert_ok(&side_pending);
    assert_eq!(
        side_pending["result"]["requests"].as_array().unwrap().len(),
        1
    );
    let main_pending = client
        .rpc(
            "session.mcp_elicitation.pending",
            json!({"sessionId": sid, "branchId": "main"}),
        )
        .await;
    assert_ok(&main_pending);
    assert_eq!(main_pending["result"]["requests"], json!([]));

    assert_ok(
        &client
            .rpc("session.stop", json!({"sessionId": sid, "branchId": side}))
            .await,
    );
    let resolved = next_elicitation_notice(&mut client, "elicitationResolved").await;
    assert_eq!(resolved["branchId"], side);
    assert_eq!(resolved["action"], "cancel");
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId": sid, "branchId": side}))
            .await,
    );
    let responses = mcp.elicit_responses();
    assert_eq!(responses.len(), 1);
    assert_eq!(responses[0]["result"]["action"], "cancel");

    stop_mcp.cancel();
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responder_feature_gating_declines_incapable_clients_and_cancels_by_mode() {
    let (mcp, url, stop_mcp) = start_mock_mcp().await;
    let store = Store::new();
    let (server, _home) = launch_with_mcp(&store, &url).await;

    let mut passive_viewer = Client::new_version_offering(&server, false, 4, &[]).await;
    let sid = create_mcp_session(&mut passive_viewer, true).await;

    let form_tool = mcp_names::mint("docs", "docs", "ask_form");
    let url_tool = mcp_names::mint("docs", "docs", "ask_url");

    for tool in [&form_tool, &url_tool] {
        assert_ok(
            &passive_viewer
                .rpc(
                    "session.submit",
                    json!({"sessionId": sid, "branchId": "main", "text": format!("tool:{tool} {{}}")}),
                )
                .await,
        );
        assert_ok(
            &passive_viewer
                .rpc(
                    "session.idle",
                    json!({"sessionId": sid, "branchId": "main"}),
                )
                .await,
        );
    }
    let responses = mcp.elicit_responses();
    assert_eq!(responses.len(), 2);
    assert_eq!(
        responses[0]["result"]["action"], "decline",
        "passive viewer without elicitation features must decline form prompt: {:?}",
        responses[0]
    );
    assert_eq!(
        responses[1]["result"]["action"], "decline",
        "passive viewer without elicitation features must decline url prompt: {:?}",
        responses[1]
    );

    let mut form_only =
        Client::new_version_offering(&server, false, 4, &[MCP_ELICITATION_FORM_FEATURE]).await;
    assert_ok(
        &form_only
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );
    assert_ok(
        &form_only
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": format!("tool:{url_tool} {{}}")}),
            )
            .await,
    );
    assert_ok(
        &form_only
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );
    let responses = mcp.elicit_responses();
    assert_eq!(responses.len(), 3);
    assert_eq!(
        responses[2]["result"]["action"], "decline",
        "form-only responder must decline url prompt: {:?}",
        responses[2]
    );

    let mut both = Client::new_version_offering(&server, false, 4, BOTH_ELICITATION_FEATURES).await;
    assert_ok(&both.rpc("session.attach", json!({"sessionId": sid})).await);

    let history = both
        .rpc(
            "session.history",
            json!({"sessionId": sid, "branchId": "main", "after": 0, "limit": 256}),
        )
        .await;
    assert_ok(&history);
    let cut = history["result"]["through"].as_u64().unwrap();

    assert_ok(
        &both
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": format!("tool:{url_tool} {{}}")}),
            )
            .await,
    );
    let url_req = next_elicitation_notice(&mut both, "elicitationRequested").await;
    assert_eq!(url_req["mode"], "url");

    let side_created = both
        .rpc(
            "session.branch_create",
            json!({
                "sessionId": sid,
                "parentBranchId": "main",
                "at": cut,
                "prompt": format!("tool:{form_tool} {{}}")
            }),
        )
        .await;
    assert_ok(&side_created);
    let side = side_created["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    let form_req = next_elicitation_notice(&mut both, "elicitationRequested").await;
    assert_eq!(form_req["mode"], "form");
    let form_req_id = form_req["requestId"].as_str().unwrap().to_owned();

    assert_ok(&both.rpc("session.detach", json!({"sessionId": sid})).await);
    assert_ok(
        &form_only
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );
    let pending_after_url_left = form_only
        .rpc("session.mcp_elicitation.pending", json!({"sessionId": sid}))
        .await;
    assert_ok(&pending_after_url_left);
    let remaining = pending_after_url_left["result"]["requests"]
        .as_array()
        .unwrap();
    assert_eq!(
        remaining.len(),
        1,
        "form prompt must remain pending when form-only responder is still attached: {pending_after_url_left}"
    );
    assert_eq!(remaining[0]["requestId"], form_req_id);

    assert_ok(
        &form_only
            .rpc("session.detach", json!({"sessionId": sid}))
            .await,
    );
    assert_ok(
        &passive_viewer
            .rpc("session.idle", json!({"sessionId": sid, "branchId": side}))
            .await,
    );
    let pending_after_all_capable_left = passive_viewer
        .rpc("session.mcp_elicitation.pending", json!({"sessionId": sid}))
        .await;
    assert_ok(&pending_after_all_capable_left);
    assert_eq!(
        pending_after_all_capable_left["result"]["requests"],
        json!([]),
        "passive viewer must not keep pending elicitation alive after capable responders detach"
    );
    let responses = mcp.elicit_responses();
    assert_eq!(responses.len(), 5);
    assert_eq!(responses[3]["result"]["action"], "cancel");
    assert_eq!(responses[4]["result"]["action"], "cancel");

    stop_mcp.cancel();
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unassociated_http_get_stream_declines_while_post_stream_stays_attributed() {
    let (mcp, url, stop_mcp) = start_mock_mcp().await;
    let store = Store::new();
    let (server, _home) = launch_with_mcp(&store, &url).await;

    let mut client =
        Client::new_version_offering(&server, false, 4, BOTH_ELICITATION_FEATURES).await;
    let sid = create_mcp_session(&mut client, true).await;
    mcp.wait_for_get_stream().await;

    let form_tool = mcp_names::mint("docs", "docs", "ask_form");
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": format!("tool:{form_tool} {{}}")}),
            )
            .await,
    );
    let post_requested = next_elicitation_notice(&mut client, "elicitationRequested").await;
    let post_request_id = post_requested["requestId"].as_str().unwrap().to_owned();
    assert_eq!(post_requested["toolName"], "ask_form");

    let get_reply_rx = mcp.send_get_elicitation(json!({
        "mode": "form",
        "message": "Unrelated GET stream prompt",
        "requestedSchema": {
            "type": "object",
            "properties": {
                "note": { "type": "string" }
            }
        }
    }));
    let get_reply = tokio::time::timeout(Duration::from_secs(10), get_reply_rx)
        .await
        .expect("unassociated GET elicitation receives timely reply")
        .expect("GET elicitation oneshot resolved");
    assert_eq!(
        get_reply["result"]["action"], "decline",
        "unassociated HTTP GET stream elicitation must decline instead of borrowing active call: {get_reply}"
    );

    let pending = client
        .rpc("session.mcp_elicitation.pending", json!({"sessionId": sid}))
        .await;
    assert_ok(&pending);
    let requests = pending["result"]["requests"].as_array().unwrap();
    assert_eq!(
        requests.len(),
        1,
        "only the POST-stream elicitation should remain pending: {pending}"
    );
    assert_eq!(requests[0]["requestId"], post_request_id);

    assert_ok(
        &client
            .rpc(
                "session.mcp_elicitation.respond",
                json!({
                    "sessionId": sid,
                    "requestId": post_request_id,
                    "action": "accept",
                    "content": {"env": "prod", "confirm": true}
                }),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );
    let responses = mcp.elicit_responses();
    assert_eq!(responses.len(), 2);
    assert_eq!(responses[0]["result"]["action"], "decline");
    assert_eq!(responses[1]["result"]["action"], "accept");
    assert_eq!(
        responses[1]["result"]["content"],
        json!({"env": "prod", "confirm": true})
    );

    stop_mcp.cancel();
    server.shutdown();
    server.join().await.unwrap();
}
