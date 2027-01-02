use super::*;
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, Uri},
    response::sse::{Event, Sse},
};
use dim_agent_capabilities::{
    context::model::ProductContextModel,
    context::summary_strategy::ProductSummaryStrategyConfig,
    defaults::adapters::DefaultPrepareModelPlugin,
    history::HistoryRenderer,
    host::{IdentityContext, PrepareContextHost},
    prompt::state::PromptSnapshot,
};
use dim_agent_runtime::SessionLines;
use dim_agent_runtime::testing::branch_events;
use std::{path::Path, sync::Mutex as StdMutex};

type Seen = Arc<StdMutex<Vec<(Uri, HeaderMap, Value)>>>;

pub(super) async fn endpoint(
    State(seen): State<Seen>,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Sse<impl futures_util::Stream<Item = Result<Event, std::convert::Infallible>>> {
    seen.lock()
        .unwrap()
        .push((uri.clone(), headers, body.clone()));
    let frames = startup_frames(&uri, &body);
    Sse::new(futures_util::stream::iter(frames.into_iter().map(
        |frame| {
            let event = Event::default().data(frame.to_string());
            Ok(match frame["type"].as_str() {
                Some(kind) => event.event(kind),
                None => event,
            })
        },
    )))
}

pub(super) fn startup_frames(uri: &Uri, body: &Value) -> Vec<Value> {
    if uri.path().ends_with("/responses") {
        vec![
            json!({"type":"response.created","response":{"id":"resp-1","created_at":1,"model":body["model"]}}),
            json!({"type":"response.output_item.added","output_index":0,"item":{"type":"message","id":"msg-1","role":"assistant","content":[]}}),
            json!({"type":"response.content_part.added","item_id":"msg-1","output_index":0,"content_index":0,"part":{"type":"output_text","text":"","annotations":[]}}),
            json!({"type":"response.output_text.delta","item_id":"msg-1","output_index":0,"content_index":0,"delta":"startup reply"}),
            json!({"type":"response.output_item.done","output_index":0,"item":{"type":"message","id":"msg-1","role":"assistant","content":[{"type":"output_text","text":"startup reply","annotations":[]}]}}),
            json!({"type":"response.completed","response":{"id":"resp-1","status":"completed","usage":{"input_tokens":7,"output_tokens":3,"total_tokens":10}}}),
        ]
    } else if uri.path().contains(":streamGenerateContent") {
        vec![
            json!({"candidates":[{"content":{"role":"model","parts":[{"text":"startup reply"}]},"finishReason":"STOP","index":0}],"usageMetadata":{"promptTokenCount":7,"candidatesTokenCount":3,"totalTokenCount":10}}),
        ]
    } else if uri.path().ends_with("/messages") {
        vec![
            json!({"type":"message_start","message":{"id":"msg-1","type":"message","role":"assistant","model":body["model"],"content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":7,"output_tokens":0}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"startup reply"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":3}}),
            json!({"type":"message_stop"}),
        ]
    } else if body["messages"]
        .as_array()
        .and_then(|messages| messages.last())
        .is_some_and(|message| {
            message["role"] == "user" && message.to_string().contains("delegate-startup")
        })
    {
        vec![
            json!({"id":"delegate","object":"chat.completion.chunk","created":0,"model":body["model"],
            "choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"startup-agent","type":"function",
                "function":{"name":"agent","arguments":json!({"action":"request","profile":{"name":"startup-worker",
                    "description":"startup fixture","systemPrompt":"work"},"prompt":"member startup prompt"}).to_string()}}]},"finish_reason":"tool_calls"}]}),
        ]
    } else {
        vec![
            json!({"id":"x","object":"chat.completion.chunk","created":0,"model":body["model"],"choices":[{"index":0,"delta":{"content":"startup reply"},"finish_reason":"stop"}]}),
        ]
    }
}

async fn start(home: &Path) -> RunningServer {
    start_configured(home, false, ServerConfig::default()).await
}

pub(super) async fn start_configured(
    home: &Path,
    titles: bool,
    config: ServerConfig,
) -> RunningServer {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    if titles {
        dim_session_title::install(&mut builder);
    }
    defaults::install_with_prompt_capability(
        &mut builder,
        dim_agent_capabilities::model_provider::ModelProviderPlugin::process,
    );
    builder
        .session_value(Arc::new(
            dim_agent_capabilities::permission::PermissionRules::empty(),
        ))
        .session_value(Arc::new(HistoryRenderer::default()))
        .session_value(Arc::new(PrepareContextHost(Arc::new(IdentityContext))))
        .require_feature(
            Feature::new("PrepareModelHost").session("PrepareModelHost", |names| {
                Ok(Box::new(DefaultPrepareModelPlugin::new(names)?))
            }),
        );
    dim_agent_capabilities::prompt::sources::install_empty(&mut builder);
    defaults::install_compaction(
        &mut builder,
        Arc::new(ProductContextModel),
        ProductSummaryStrategyConfig::default(),
    );
    defaults::tool_host(&mut builder, Arc::new(MockTools));
    dim_app_server::collaboration::install(&mut builder);
    let socket_dir = private_temp_dir("dim-startup-sock-");
    let server = serve(
        builder,
        ServerConfig {
            unix_path: Some(socket_dir.path().join("server.sock")),
            product_home: Some(home.to_owned()),
            target_home: Some(home.join("native")),
            idle_unload_after: Duration::from_secs(3600),
            ..config
        },
    )
    .await
    .unwrap();
    hold_temp_dir(socket_dir);
    server
}

fn startup(base: &str, format: &str, credential: &str) -> Value {
    json!({"connection":{"baseUrl":base,"apiFormat":format,"apiKey":credential,
        "headers":{"X-Marker":format!(" \tprivate:marker:{credential}\t ")}},
        "contextWindow":64000,"maxOutputTokens":2048,"autoCompactWindow":48000})
}

async fn submit(client: &mut Client, sid: &str, branch: &str) {
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":sid,"branchId":branch,"text":"hello"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":sid,"branchId":branch}))
            .await,
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn model_preview_resolves_startup_without_creating_sessions_or_saving_choices() {
    let home = std::env::temp_dir().join(format!("dim-preview-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    let server = start(&home).await;
    let mut client = Client::new_version(&server, false, 4).await;
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.model.preview"))
    );
    let provider = uuid::Uuid::new_v4().to_string();
    assert_ok(&client.rpc("provider.create", json!({
        "providerId":provider,"displayName":"Preview fixture","enabled":true,
        "connection":{"driverKind":"openai-compatible","baseUrl":"http://127.0.0.1:1/v1","auth":{"type":"anonymous"}},
        "models":(["alpha","beta"].map(|name| json!({"modelId":name,"displayName":name,"status":"active",
            "capabilities":dim_agent_types::CatalogCapabilities::with_limits(64000,2048)})))
    })).await);
    let automatic = client
        .rpc("session.model.preview", json!({"cwd":home}))
        .await;
    assert_ok(&automatic);
    assert_eq!(
        automatic["result"]["model"],
        json!({"providerId":provider,"modelId":"alpha"})
    );
    assert_ok(
        &client
            .rpc(
                "provider.select",
                json!({"providerId":provider,"modelId":"beta"}),
            )
            .await,
    );
    let global = client
        .rpc("session.model.preview", json!({"cwd":home}))
        .await;
    assert_ok(&global);
    assert_eq!(global["result"]["model"]["modelId"], "beta");
    assert_ok(
        &client
            .rpc(
                "provider.select",
                json!({"cwd":home,"providerId":provider,"modelId":"alpha"}),
            )
            .await,
    );
    let before = client
        .rpc("provider.management", json!({"providerId":provider}))
        .await;
    assert_ok(&before);
    for (params, expected) in [
        (json!({"cwd":home}), "alpha"),
        (
            json!({"cwd":home,"model":{"provider":provider,"modelId":"beta"}}),
            "beta",
        ),
        (
            json!({"cwd":home,"model":{"modelId":"beta"},"startup":{}}),
            "beta",
        ),
        (
            json!({"cwd":home,"model":{"modelId":"direct-model"},"startup":startup("http://127.0.0.1:1/v1", "openai-compatible", "preview-secret")}),
            "direct-model",
        ),
    ] {
        let preview = client.rpc("session.model.preview", params).await;
        assert_ok(&preview);
        assert_eq!(preview["result"]["model"]["modelId"], expected);
        assert!(!preview.to_string().contains("preview-secret"));
        assert!(
            server.agent().unwrap().sessions().is_empty(),
            "Preview must not create a Session"
        );
    }
    let invalid = client
        .rpc(
            "session.model.preview",
            json!({"cwd":home,"model":{"modelId":"missing"},"startup":{}}),
        )
        .await;
    assert!(invalid.get("error").is_some(), "{invalid}");
    assert!(server.agent().unwrap().sessions().is_empty());
    let after = client
        .rpc("provider.management", json!({"providerId":provider}))
        .await;
    assert_eq!(before["result"], after["result"]);
    let created = client.rpc("session.create", json!({"cwd":home})).await;
    assert_ok(&created);
    assert_eq!(
        created["result"]["model"],
        json!({"providerId":provider,"modelId":"alpha"}),
        "Previewing beta and a direct model must not change the workspace default"
    );
    server.shutdown();
    server.join().await.unwrap();
    let db = std::fs::read(home.join("native/dimcode.sqlite")).unwrap();
    assert!(!String::from_utf8_lossy(&db).contains("preview-secret"));
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn temporary_startup_connections_execute_all_formats_without_sharing_or_persisting_secrets() {
    let home_dir = temp_dir("dim-startup-");
    let home = home_dir.path().to_path_buf();
    use base64::Engine;
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEElEQVR42mP4zwAE/xkgFAAb8gP9PpddpAAAAABJRU5ErkJggg==";
    let image_path = home.join("image.png");
    std::fs::write(
        &image_path,
        base64::engine::general_purpose::STANDARD
            .decode(png)
            .unwrap(),
    )
    .unwrap();
    use sha2::{Digest, Sha256};
    let digest = format!("{:x}", Sha256::digest(std::fs::read(&image_path).unwrap()));
    let reference = format!("img:{}", &digest[..16]);
    let seen = Seen::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/gateway/v1", listener.local_addr().unwrap());
    let stop = CancellationToken::new();
    let stopped = stop.clone();
    let app = Router::new().fallback(endpoint).with_state(seen.clone());
    let fixture = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(stopped.cancelled_owned())
            .await
            .unwrap()
    });
    std::fs::write(home.join("model-log.json"), r#"{"enabled":true}"#).unwrap();
    let server = start(&home).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let before = client.rpc("provider.list", json!({})).await;
    assert_ok(&before);
    let mut sessions = Vec::new();
    for (format, suffix, key_header) in [
        ("anthropic", "/messages", "x-api-key"),
        ("openai-chat", "/chat/completions", "authorization"),
        ("openai-compatible", "/chat/completions", "authorization"),
        ("openai-responses", "/responses", "authorization"),
        (
            "gemini",
            "/models/startup-fixture:streamGenerateContent",
            "x-goog-api-key",
        ),
        ("xai", "/chat/completions", "authorization"),
        ("xai-responses", "/responses", "authorization"),
    ] {
        for auth in ["key", "bearer", "anonymous"] {
            let bearer = auth == "bearer";
            let credential = format!("private-credential-{format}-{auth}");
            let mut input = startup(&base, format, &credential);
            if auth != "key" {
                input["connection"]
                    .as_object_mut()
                    .unwrap()
                    .remove("apiKey");
            }
            if bearer {
                input["connection"]["authToken"] = credential.clone().into();
            }
            let created = client
                .rpc(
                    "session.create",
                    json!({"cwd":home,"model":{"modelId":"startup-fixture"},"startup":input}),
                )
                .await;
            assert_ok(&created);
            let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
            let session = server.agent().unwrap().get_session(&sid).unwrap();
            let mut selection = session.config().model.clone();
            selection
                .capability_snapshot
                .as_mut()
                .unwrap()
                .capabilities
                .vision = true;
            session
                .line("main")
                .and_then(|owner| owner.service::<dim_agent_capabilities::prompt::Prompt>())
                .unwrap()
                .configure(dim_agent_capabilities::prompt::PromptConfigure {
                    model: Some(selection),
                    ..Default::default()
                })
                .await
                .unwrap();
            let imported = client
                .rpc(
                    "attachment.import",
                    json!({"sessionId":sid,"path":image_path,"image":true}),
                )
                .await;
            assert_ok(&imported);
            let image = imported["result"]["image"].clone();
            assert_ok(&client.rpc("session.submit", json!({"sessionId":sid,"branchId":"main","user":{"content":[{"type":"text","text":"hello"},{"type":"image","source":image}]}})).await);
            assert_ok(
                &client
                    .rpc("session.idle", json!({"sessionId":sid,"branchId":"main"}))
                    .await,
            );
            let history = client
                .rpc(
                    "session.history",
                    json!({"sessionId":sid,"branchId":"main"}),
                )
                .await;
            assert_ok(&history);
            assert!(
                history.to_string().contains("startup reply"),
                "{format}: {history}"
            );
            let (uri, headers, body) = seen
                .lock()
                .unwrap()
                .last()
                .cloned()
                .expect("the model endpoint was reached");
            assert_eq!(
                uri.path(),
                format!("/gateway/v1{suffix}"),
                "{format}: {uri}"
            );
            assert!(
                body.to_string().contains(png),
                "{format}: the provider receives the image pixels: {body}"
            );
            assert!(
                !body.to_string().contains(&reference),
                "{format}: a vision model needs no reference: {body}"
            );
            assert!(!body.to_string().contains(image["fileId"].as_str().unwrap()));
            assert!(
                history
                    .to_string()
                    .contains(image["fileId"].as_str().unwrap()),
                "History preserves the file reference"
            );
            assert!(
                !history.to_string().contains(png),
                "History must not expand image bytes"
            );
            let auth_header = if bearer { "authorization" } else { key_header };
            let expected = if auth_header == "authorization" {
                format!("Bearer {credential}")
            } else {
                credential.clone()
            };
            if auth == "anonymous" {
                assert!(
                    !headers.contains_key("authorization"),
                    "{format}: {headers:?}"
                );
                assert!(!headers.contains_key("x-api-key"), "{format}: {headers:?}");
                assert!(
                    !headers.contains_key("x-goog-api-key"),
                    "{format}: {headers:?}"
                );
            } else {
                assert_eq!(headers[auth_header], expected, "{format}");
            }
            assert_eq!(headers["x-marker"], format!("private:marker:{credential}"));
            if bearer && key_header != "authorization" {
                assert!(!headers.contains_key(key_header), "{format}: {headers:?}");
            }
            if format == "gemini" {
                assert_eq!(body["generationConfig"]["maxOutputTokens"], 2048);
            } else {
                assert_eq!(body["model"], "startup-fixture");
                assert_eq!(
                    body.get("max_tokens")
                        .or_else(|| body.get("max_completion_tokens"))
                        .or_else(|| body.get("max_output_tokens")),
                    Some(&json!(2048)),
                    "{body}"
                );
            }
            let session = server.agent().unwrap().get_session(&sid).unwrap();
            let state = session
                .line("main")
                .map(|owner| owner.get::<PromptSnapshot>())
                .unwrap()
                .unwrap();
            let encoded = serde_json::to_string(&state.configuration).unwrap();
            assert!(!encoded.contains(&credential), "{encoded}");
            assert!(encoded.contains("headerNames"), "{encoded}");
            assert_eq!(
                state
                    .configuration
                    .unwrap()
                    .capability_snapshot
                    .unwrap()
                    .capabilities
                    .context_window,
                64000
            );
            sessions.push((sid, credential));
        }
    }
    for (format, model, effort_pointer) in [
        ("anthropic", "claude-opus-5-5", "/output_config/effort"),
        ("openai-chat", "gpt-5.4", "/reasoning_effort"),
    ] {
        let credential = format!("private-effort-{format}");
        let created = client
            .rpc(
                "session.create",
                json!({"cwd":home,"model":{"modelId":model},
                    "modelPreferences":{"reasoningEffort":"high"},
                    "startup":startup(&base, format, &credential)}),
            )
            .await;
        assert_ok(&created);
        let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
        submit(&mut client, &sid, "main").await;
        let body = seen.lock().unwrap().last().unwrap().2.clone();
        assert_eq!(body.pointer(effort_pointer), Some(&json!("high")), "{body}");
        let invalid = client
            .rpc(
                "session.model.update",
                json!({"sessionId":sid,"branchId":"main",
                    "modelPreferences":{"reasoningEffort":"not-advertised"}}),
            )
            .await;
        assert!(invalid.get("error").is_some(), "{invalid}");
        let unsupported_tier = client
            .rpc(
                "session.model.update",
                json!({"sessionId":sid,"branchId":"main",
                    "modelPreferences":{"serviceTier":"priority"}}),
            )
            .await;
        assert!(
            unsupported_tier.get("error").is_some(),
            "{unsupported_tier}"
        );
        let updated = client
            .rpc(
                "session.model.update",
                json!({"sessionId":sid,"branchId":"main",
                    "modelPreferences":{"reasoningEffort":"low"}}),
            )
            .await;
        assert_ok(&updated);
        submit(&mut client, &sid, "main").await;
        let body = seen.lock().unwrap().last().unwrap().2.clone();
        assert_eq!(body.pointer(effort_pointer), Some(&json!("low")), "{body}");
        let attached = client.rpc("session.attach", json!({"sessionId":sid})).await;
        assert_ok(&attached);
        assert_eq!(
            attached["result"]["capabilitySnapshot"]["capabilities"]["contextWindow"],
            64000
        );
        let cleared = client
            .rpc(
                "session.model.update",
                json!({"sessionId":sid,"branchId":"main","modelPreferences":{
                    "reasoningEffort":{"action":"clear"},"serviceTier":{"action":"clear"}}}),
            )
            .await;
        assert_ok(&cleared);
        submit(&mut client, &sid, "main").await;
        let body = seen.lock().unwrap().last().unwrap().2.clone();
        assert!(body.pointer(effort_pointer).is_none(), "{body}");
        assert!(body.get("service_tier").is_none(), "{body}");
        sessions.push((sid, credential));

        let credential = format!("private-default-{format}");
        let created = client
            .rpc(
                "session.create",
                json!({"cwd":home,"model":{"modelId":model},
                    "startup":startup(&base, format, &credential)}),
            )
            .await;
        assert_ok(&created);
        let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
        submit(&mut client, &sid, "main").await;
        let body = seen.lock().unwrap().last().unwrap().2.clone();
        assert!(body.pointer(effort_pointer).is_none(), "{body}");
        sessions.push((sid, credential));
    }
    submit(&mut client, &sessions[0].0, "main").await;
    assert_eq!(
        seen.lock().unwrap().last().unwrap().1["x-api-key"],
        sessions[0].1
    );
    let after = client.rpc("provider.list", json!({})).await;
    assert_eq!(before["result"], after["result"]);
    server.shutdown();
    server.join().await.unwrap();
    let recordings = std::fs::read_to_string(home.join("model-log/recordings.jsonl")).unwrap();
    assert!(
        recordings.contains("startup-fixture"),
        "requests must still be recorded"
    );
    assert!(recordings.contains("[REDACTED]"));
    let db = std::fs::read(home.join("native/dimcode.sqlite")).unwrap();
    let stored = String::from_utf8_lossy(&db);
    for (_, credential) in sessions {
        assert!(
            !stored.contains(&credential),
            "startup credentials reached SQLite"
        );
        assert!(
            !recordings.contains(&credential),
            "startup credentials or custom header values reached model-log"
        );
    }
    stop.cancel();
    fixture.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn startup_admission_rejects_unsafe_connections_and_ambiguous_models_without_sessions() {
    let home = std::env::temp_dir().join(format!("dim-admission-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    let seen = Seen::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let fixture = tokio::spawn(
        axum::serve(
            listener,
            Router::new().fallback(endpoint).with_state(seen.clone()),
        )
        .into_future(),
    );
    let server = start(&home).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut remote = Client::new_version(&server, true, 3).await;
    let input = startup(
        "http://127.0.0.1:9/gateway/v1",
        "openai-compatible",
        "private-not-returned",
    );
    let rejected = remote
        .rpc(
            "session.create",
            json!({"cwd":home,"model":{"modelId":"startup-fixture"},"startup":input}),
        )
        .await;
    assert!(rejected.get("error").is_some(), "{rejected}");
    assert!(!rejected.to_string().contains("private-not-returned"));
    for (pointer, value) in [
        (
            "/connection/baseUrl",
            json!("https://user:private-not-returned@example.invalid/v1"),
        ),
        (
            "/connection/baseUrl",
            json!("https://example.invalid/v1?key=private-not-returned"),
        ),
        ("/connection/baseUrl", json!("file:///private-not-returned")),
        ("/connection/authToken", json!("private-not-returned")),
        ("/connection/apiKey", json!("private-not-returned\n")),
        ("/connection/apiFormat", json!("bedrock")),
        (
            "/connection/headers",
            json!({"X-Marker":"private-not-returned","x-marker":"private-not-returned"}),
        ),
        (
            "/connection/headers",
            json!({"AUTHORIZATION":"private-not-returned"}),
        ),
        (
            "/connection/headers",
            json!({"X-Marker":"private-not-returned\n"}),
        ),
        ("/contextWindow", json!(0)),
        ("/contextWindow", json!(9_007_199_254_740_992u64)),
        ("/autoCompactWindow", json!(64001)),
        ("/autoCompactWindow", json!(0)),
        ("/autoCompactWindow", json!("0%")),
        ("/autoCompactWindow", json!("101%")),
        ("/autoCompactWindow", json!("garbage")),
    ] {
        let mut invalid = input.clone();
        let (parent, field) = pointer.rsplit_once('/').unwrap();
        invalid.pointer_mut(parent).unwrap()[field] = value;
        let rejected = client
            .rpc(
                "session.create",
                json!({"cwd":home,"model":{"modelId":"startup-fixture"},"startup":invalid}),
            )
            .await;
        assert!(rejected.get("error").is_some(), "{pointer}: {rejected}");
        assert!(
            !rejected.to_string().contains("private-not-returned"),
            "{rejected}"
        );
    }
    let unsupported_effort = client
        .rpc(
            "session.create",
            json!({"cwd":home,"model":{"modelId":"startup-fixture"},"startup":input,
                "modelPreferences":{"reasoningEffort":"high"}}),
        )
        .await;
    assert!(
        unsupported_effort.get("error").is_some(),
        "{unsupported_effort}"
    );
    assert!(server.agent().unwrap().sessions().is_empty());
    let mut providers = Vec::new();
    for name in ["default", "duplicate", "duplicate"] {
        let id = uuid::Uuid::new_v4().to_string();
        let created = client.rpc("provider.create", json!({"providerId":id,"displayName":id,
            "connection":{"driverKind":"openai-compatible","baseUrl":base,"auth":{"type":"anonymous"}},
            "models":[{"modelId":name,"displayName":name,"status":"active","capabilities":dim_agent_types::CatalogCapabilities::with_limits(64000,2048)}],"enabled":true})).await;
        assert_ok(&created);
        providers.push((id, created["result"]["version"].clone()));
    }
    assert_ok(
        &client
            .rpc(
                "provider.select",
                json!({"cwd":home,"providerId":providers[0].0,"modelId":"default"}),
            )
            .await,
    );
    let ambiguous = client
        .rpc(
            "session.create",
            json!({"cwd":home,"model":{"modelId":"duplicate"},"startup":{}}),
        )
        .await;
    assert!(
        ambiguous["error"]["message"]
            .as_str()
            .unwrap()
            .contains("ambiguous"),
        "{ambiguous}"
    );
    assert!(server.agent().unwrap().sessions().is_empty());
    assert_ok(&client.rpc("provider.update", json!({"providerId":providers[2].0,"expectedVersion":providers[2].1,"patch":{"enabled":false}})).await);
    let unique = client
        .rpc(
            "session.create",
            json!({"cwd":home,"model":{"modelId":"duplicate"},"startup":{}}),
        )
        .await;
    assert_ok(&unique);
    assert_eq!(unique["result"]["model"]["providerId"], providers[1].0);
    let undeclared = uuid::Uuid::new_v4().to_string();
    assert_ok(
        &client
            .rpc(
                "provider.create",
                json!({"providerId":undeclared,"displayName":"undeclared",
        "connection":{"driverKind":"openai-compatible","baseUrl":base,"auth":{"type":"anonymous"}},
        "models":[{"modelId":"undeclared","displayName":"undeclared","status":"active",
            "capabilities":dim_agent_types::CatalogCapabilities::default()}],"enabled":true}),
            )
            .await,
    );
    let catalog_before = client
        .rpc("provider.catalog", json!({"providerId":undeclared}))
        .await;
    assert_ok(&catalog_before);
    let declared = client
        .rpc(
            "session.create",
            json!({"cwd":home,"model":{"modelId":"undeclared"},
        "startup":{"contextWindow":12345,"maxOutputTokens":321}}),
        )
        .await;
    assert_ok(&declared);
    let session = server
        .agent()
        .unwrap()
        .get_session(declared["result"]["sessionId"].as_str().unwrap())
        .unwrap();
    let snapshot = session
        .line("main")
        .map(|owner| owner.get::<PromptSnapshot>())
        .unwrap()
        .unwrap()
        .configuration
        .unwrap()
        .capability_snapshot
        .unwrap();
    assert_eq!(snapshot.capabilities.context_window, 12345);
    assert_eq!(snapshot.capabilities.max_output_tokens, 321);
    let sid = session.id().to_owned();
    submit(&mut client, &sid, "main").await;
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "adopted capacity permits execution"
    );
    assert_ok(
        &client
            .rpc(
                "session.model.update",
                json!({"sessionId":sid,"branchId":"main",
        "modelPreferences":{"reasoningEffort":{"action":"clear"}}}),
            )
            .await,
    );
    submit(&mut client, &sid, "main").await;
    assert_eq!(
        seen.lock().unwrap().len(),
        2,
        "preference updates preserve adopted capacity"
    );
    let inherited = client
        .rpc("session.create", json!({"cwd":home,"modelFromSession":sid}))
        .await;
    assert_ok(&inherited);
    assert_eq!(inherited["result"]["model"], declared["result"]["model"]);
    let inherited_id = inherited["result"]["sessionId"].as_str().unwrap();
    let attached = client
        .rpc("session.attach", json!({"sessionId":inherited_id}))
        .await;
    assert_ok(&attached);
    assert_eq!(
        attached["result"]["capabilitySnapshot"],
        serde_json::to_value(snapshot).unwrap()
    );
    submit(&mut client, inherited_id, "main").await;
    assert_eq!(seen.lock().unwrap().len(), 3);
    let catalog_after = client
        .rpc("provider.catalog", json!({"providerId":undeclared}))
        .await;
    assert_eq!(catalog_before["result"], catalog_after["result"]);
    let ordinary = client
        .rpc(
            "session.create",
            json!({"cwd":home,
        "model":{"provider":providers[0].0,"modelId":"default"}}),
        )
        .await;
    assert_ok(&ordinary);
    let ordinary_id = ordinary["result"]["sessionId"].as_str().unwrap();
    let copied = client
        .rpc(
            "session.create",
            json!({"cwd":home,"modelFromSession":ordinary_id}),
        )
        .await;
    assert_ok(&copied);
    let copied_id = copied["result"]["sessionId"].as_str().unwrap();
    let agent = server.agent().unwrap();
    let ordinary_model = agent
        .get_session(ordinary_id)
        .unwrap()
        .config()
        .model
        .clone();
    assert!(ordinary_model.metadata.as_ref().unwrap().startup.is_none());
    assert_eq!(
        agent.get_session(copied_id).unwrap().config().model,
        ordinary_model
    );
    submit(&mut client, copied_id, "main").await;
    assert_eq!(seen.lock().unwrap().len(), 4);
    assert_ok(
        &client
            .rpc(
                "provider.update",
                json!({"providerId":providers[0].0,
        "expectedVersion":providers[0].1,"patch":{"enabled":false}}),
            )
            .await,
    );
    submit(&mut client, copied_id, "main").await;
    assert_eq!(
        seen.lock().unwrap().len(),
        4,
        "copied capacity does not bypass Provider disablement"
    );
    let rejected = client
        .rpc(
            "session.model.update",
            json!({"sessionId":copied_id,"branchId":"main",
        "modelPreferences":{"reasoningEffort":{"action":"clear"}}}),
        )
        .await;
    assert!(rejected.get("error").is_some(), "{rejected}");
    server.shutdown();
    server.join().await.unwrap();
    fixture.abort();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_use_keeps_the_first_sessions_rebound_headers() {
    check_rebind(Rebind::Both).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_use_retains_the_shared_connection_when_the_other_session_closes() {
    check_rebind(Rebind::CloseOther).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_use_overlapping_a_rebind_sends_one_request() {
    check_rebind(Rebind::Concurrent).await;
}

enum Rebind {
    Both,
    CloseOther,
    Concurrent,
}

async fn check_rebind(case: Rebind) {
    let home = temp_dir("dim-rebind-");
    let seen = Seen::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/gateway/v1", listener.local_addr().unwrap());
    let fixture = tokio::spawn(
        axum::serve(
            listener,
            Router::new().fallback(endpoint).with_state(seen.clone()),
        )
        .into_future(),
    );
    let connection = |base: &str, marker: &str| {
        json!({
            "connection":{"baseUrl":base,"apiFormat":"openai-compatible","headers":{"X-Dummy":marker}},
            "contextWindow":64000,"maxOutputTokens":2048
        })
    };
    let server = start(home.path()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd":home.path(),"model":{"modelId":"startup-fixture"},
                "startup":connection(&base,"original"),"tools":["branch"],
                "permissionPolicy":{"allowedTools":["branch"]}
            }),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap();
    submit(&mut client, sid, "main").await;
    let child = client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId":sid,"parentBranchId":"main","prompt":"child",
                "at":server.agent().unwrap().get_session(sid).unwrap().sequence("main").unwrap()
            }),
        )
        .await;
    assert_ok(&child);
    let branch = child["result"]["branch"]["branchId"].as_str().unwrap();
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":sid,"branchId":branch}))
            .await,
    );
    let other = if matches!(case, Rebind::Concurrent) {
        None
    } else {
        let copy = client
            .rpc(
                "session.create",
                json!({"cwd":home.path(),"modelFromSession":sid}),
            )
            .await;
        assert_ok(&copy);
        Some(copy["result"]["sessionId"].as_str().unwrap().to_owned())
    };
    let update = |id: &str, base: &str, marker: &str| json!({"sessionId":id,"branchId":"main","startup":connection(base,marker)});
    assert_ok(
        &client
            .rpc(
                "session.model.update",
                update(sid, &base.replace("/gateway/", "/other/"), "other"),
            )
            .await,
    );
    for (id, target) in [(sid, branch)]
        .into_iter()
        .chain(other.as_deref().map(|id| (id, "main")))
    {
        submit(&mut client, id, target).await;
        assert_eq!(
            seen.lock().unwrap().last().unwrap().1["x-dummy"],
            "original"
        );
    }
    server.shutdown();
    server.join().await.unwrap();

    let server = start(home.path()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
    let first = update(sid, &base, "first_session");
    if let Some(other) = other {
        assert_ok(
            &client
                .rpc("session.attach", json!({"sessionId":other}))
                .await,
        );
        if matches!(case, Rebind::Both) {
            assert_ok(&client.rpc("session.model.update", first).await);
        }
        assert_ok(
            &client
                .rpc(
                    "session.model.update",
                    update(&other, &base, "second_session"),
                )
                .await,
        );
        submit(&mut client, &other, "main").await;
        assert_eq!(
            seen.lock().unwrap().last().unwrap().1["x-dummy"],
            "second_session"
        );
        if matches!(case, Rebind::CloseOther) {
            assert_ok(
                &client
                    .rpc("session.close", json!({"sessionId":other}))
                    .await,
            );
        } else {
            submit(&mut client, sid, "main").await;
            assert_eq!(
                seen.lock().unwrap().last().unwrap().1["x-dummy"],
                "first_session"
            );
        }
    } else {
        use dim_app_server::provider::{ProviderService, testing::hold_before_startup_retain};
        let mut peer = Client::new_version(&server, false, 3).await;
        assert_ok(&peer.rpc("session.attach", json!({"sessionId":sid})).await);
        let provider = server.service::<ProviderService>().unwrap();
        let retain = hold_before_startup_retain(&provider);
        let rebind = peer.send("session.model.update", first).await;
        settled("connection ready to retain", retain.entered.notified()).await;
        let mut resume = dim_app_server::storage::timeline_testing::hold_publication(
            sid,
            branch,
            "branch/resume",
        );
        let stop = client
            .send(
                "session.stop",
                json!({"sessionId":sid,"branchId":branch,
                    "submissionId":uuid::Uuid::new_v4().to_string()}),
            )
            .await;
        let stopped = tokio::select! {
            reply = client.response(stop) => Some(reply),
            _ = resume.arrived() => None,
        };
        retain.release.notify_one();
        assert_ok(&peer.response(rebind).await);
        resume.release();
        assert_ok(&match stopped {
            Some(reply) => reply,
            None => client.response(stop).await,
        });
    }
    let before = seen.lock().unwrap().len();
    submit(&mut client, sid, branch).await;
    {
        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), before + 1);
        assert_eq!(requests[before].0.path(), "/gateway/v1/chat/completions");
        assert_eq!(
            requests[before].1["x-dummy"],
            if matches!(case, Rebind::CloseOther) {
                "second_session"
            } else {
                "first_session"
            }
        );
    }
    server.shutdown();
    server.join().await.unwrap();
    fixture.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_use_restores_inherited_connections_but_skips_local_ordinary_models() {
    let home = temp_dir("dim-inherited-");
    let server = start(home.path()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let provider = reasoning_provider(&mut client, "http://127.0.0.1:1/v1").await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":home.path(),"model":{"provider":provider,"modelId":"alpha"}}),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap();
    let direct = startup("http://127.0.0.1:1/temp", "openai-compatible", "fixture");
    assert_ok(&client.rpc(
        "session.model.update",
        json!({"sessionId":sid,"branchId":"main","modelId":"startup-fixture","startup":direct}),
    ).await);
    server.shutdown();
    server.join().await.unwrap();
    super::first_use::seed(home.path().join("native/dimcode.sqlite"), sid, 3, vec![]).await;
    let server = start(home.path()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
    for branch in ["main", "idle-0", "idle-1"] {
        if branch == "idle-1" {
            assert_ok(
                &client
                    .rpc(
                        "provider.routes.set",
                        json!({"providerId":provider,"connection":{
                            "apiFormat":"openai-compatible","baseUrl":"http://127.0.0.1:1/scoped"
                        }}),
                    )
                    .await,
            );
        }
        let updated = client
            .rpc(
                "session.model.update",
                json!({"sessionId":sid,"branchId":branch,
                    "providerId":provider,"modelId":"alpha"}),
            )
            .await;
        assert_ok(&updated);
        if branch == "idle-1" {
            assert_ne!(
                updated["result"]["model"]["providerId"], provider,
                "{updated}"
            );
        }
    }
    server.shutdown();
    server.join().await.unwrap();
    let server = start(home.path()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
    let session = server.agent().unwrap().get_session(sid).unwrap();
    super::first_use::sleeping(&session, 2);
    let state = session
        .line("idle-2")
        .unwrap()
        .get::<PromptSnapshot>()
        .unwrap();
    assert!(
        state
            .configuration
            .unwrap()
            .metadata
            .unwrap()
            .startup
            .unwrap()
            .connection
            .is_some()
    );
    assert!(
        !branch_events(&session, "idle-2", ..)
            .await
            .unwrap()
            .iter()
            .any(|event| matches!(event.kind, EventKind::ContextConfigured(_)))
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn temporary_startup_rebinds_after_restart_and_preserves_parent_cut_connections() {
    let home = std::env::temp_dir().join(format!("dim-rebind-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    let seen = Seen::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/gateway/v1", listener.local_addr().unwrap());
    let stop = CancellationToken::new();
    let stopped = stop.clone();
    let app = Router::new().fallback(endpoint).with_state(seen.clone());
    let fixture = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(stopped.cancelled_owned())
            .await
            .unwrap()
    });
    let server = start(&home).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let initial = startup(&base, "openai-compatible", "private-original");
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":home,"model":{"modelId":"startup-fixture"},"startup":initial,
                "tools":["agent","branch"],"permissionPolicy":{"allowedTools":["agent","branch"]}}),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let original = created["result"]["model"]["providerId"].clone();
    submit(&mut client, &sid, "main").await;
    let session = server.agent().unwrap().get_session(&sid).unwrap();
    let cut = session.sequence("main").unwrap();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":sid,"branchId":"main","text":"delegate-startup"}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":sid,"branchId":"main"}))
            .await,
    );
    let member = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let Some(member) = branch_events(&session, "main", ..)
                .await
                .unwrap()
                .into_iter()
                .find_map(|event| match &event.kind {
                    dim_agent_types::EventKind::CollaborationDelivered(data) => {
                        match &data.delivery {
                            dim_agent_types::CollaborationDelivery::Ok { session_id, .. } => {
                                Some(session_id.clone())
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                })
            {
                break member;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("startup member delivered");
    submit(&mut client, &member, "main").await;
    assert_eq!(
        seen.lock().unwrap().last().unwrap().1["authorization"],
        "Bearer private-original"
    );
    let child = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":sid,"parentBranchId":"main","at":cut,"prompt":"child"}),
        )
        .await;
    assert_ok(&child);
    let child_id = child["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":sid,"branchId":child_id}))
            .await,
    );
    let second_base = base.replace("/gateway/", "/other/");
    let replacement = startup(&second_base, "openai-compatible", "private-replacement");
    assert_ok(
        &client
            .rpc(
                "session.model.update",
                json!({"sessionId":sid,"branchId":"main","startup":replacement}),
            )
            .await,
    );
    submit(&mut client, &sid, "main").await;
    assert_eq!(
        seen.lock().unwrap().last().unwrap().0.path(),
        "/other/v1/chat/completions"
    );
    submit(&mut client, &sid, &child_id).await;
    assert_eq!(
        seen.lock().unwrap().last().unwrap().1["authorization"],
        "Bearer private-original"
    );
    let mut changed = session.watch("main").unwrap();
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let events = branch_events(&session, "main", ..).await.unwrap();
            let woken = events
                .iter()
                .rposition(|event| matches!(&event.kind, EventKind::CollaborationResult(_)))
                .is_some_and(|result| {
                    events[result + 1..]
                        .iter()
                        .any(|event| matches!(&event.kind, EventKind::TurnEnd(_)))
                });
            if woken {
                break;
            }
            changed.changed().await.unwrap();
        }
        session.idle("main").await.unwrap();
        assert_ok(&client.rpc("session.detach", json!({"sessionId":sid})).await);
        while !session.unload_if_idle().await.unwrap() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the request settles and the detached Session unloads");
    assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
    submit(&mut client, &sid, &child_id).await;
    assert_eq!(
        seen.lock().unwrap().last().unwrap().1["authorization"],
        "Bearer private-original"
    );
    server.shutdown();
    server.join().await.unwrap();
    let server = start(&home).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
    let before = server.agent().unwrap().sessions().len();
    let unbound_copy = client
        .rpc("session.create", json!({"cwd":home,"modelFromSession":sid}))
        .await;
    assert_eq!(unbound_copy["error"]["data"]["appError"], "provider_failed");
    assert_eq!(
        server.agent().unwrap().sessions().len(),
        before,
        "an unbound source creates no Session"
    );
    let missing = client
        .rpc(
            "session.model.update",
            json!({"sessionId":sid,"branchId":"main","startup":{}}),
        )
        .await;
    assert_eq!(
        missing["error"]["data"]["appError"], "provider_failed",
        "{missing}"
    );
    assert!(
        missing["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not bound"),
        "{missing}"
    );
    let mut rebind = initial;
    rebind.as_object_mut().unwrap().remove("contextWindow");
    rebind.as_object_mut().unwrap().remove("maxOutputTokens");
    let rebound = client
        .rpc(
            "session.model.update",
            json!({"sessionId":sid,"branchId":"main","startup":rebind}),
        )
        .await;
    assert_ok(&rebound);
    let session = server.agent().unwrap().get_session(&sid).unwrap();
    assert!(session.line(&child_id).is_ok());
    let requests = seen.lock().unwrap().len();
    submit(&mut client, &sid, &child_id).await;
    assert_eq!(seen.lock().unwrap().len(), requests + 1);
    assert_eq!(
        seen.lock().unwrap().last().unwrap().1["authorization"],
        "Bearer private-original"
    );
    let state = session
        .line(&child_id)
        .map(|owner| owner.get::<PromptSnapshot>())
        .unwrap()
        .unwrap();
    assert_eq!(state.configuration.unwrap().provider_id, original);
    submit(&mut client, &member, "main").await;
    session.close().await.unwrap();
    submit(&mut client, &member, "main").await;
    assert_eq!(
        seen.lock().unwrap().last().unwrap().1["authorization"],
        "Bearer private-original",
        "an open member retains its inherited connection after its leader closes"
    );
    server.shutdown();
    server.join().await.unwrap();
    stop.cancel();
    fixture.await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forks_and_new_sessions_retain_the_adopted_connection_after_the_source_closes() {
    let home = std::env::temp_dir().join(format!("dim-startup-fork-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    let seen = Seen::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let fixture = tokio::spawn(
        axum::serve(
            listener,
            Router::new().fallback(endpoint).with_state(seen.clone()),
        )
        .into_future(),
    );
    let server = start(&home).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut remote = Client::new_version(&server, true, 3).await;
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.create.modelFromSession"))
    );
    assert!(
        !remote
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.create.modelFromSession"))
    );
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":home,"model":{"modelId":"startup-fixture"},
        "startup":startup(&base, "openai-compatible", "first-secret")}),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap();
    let source = server.agent().unwrap().get_session(sid).unwrap();
    submit(&mut client, sid, "main").await;
    let first_cut = source.sequence("main").unwrap();
    assert_ok(
        &client
            .rpc(
                "session.model.update",
                json!({"sessionId":sid,"branchId":"main",
        "startup":startup(&base.replace("/v1", "/later/v1"), "openai-compatible", "later-secret")}),
            )
            .await,
    );
    submit(&mut client, sid, "main").await;
    let later_cut = source.sequence("main").unwrap();
    assert_ok(
        &client
            .rpc(
                "session.model.update",
                json!({"sessionId":sid,"branchId":"main",
        "startup":startup(&base.replace("/v1", "/new/v1"), "openai-compatible", "new-secret")}),
            )
            .await,
    );
    let adopted = source
        .line("main")
        .map(|owner| owner.get::<PromptSnapshot>())
        .unwrap()
        .unwrap()
        .configuration
        .unwrap();
    let mut metadata = adopted.metadata.unwrap();
    metadata
        .extensions
        .insert("requestId".into(), json!("source-call"));
    source
        .line("main")
        .and_then(|owner| owner.service::<dim_agent_capabilities::prompt::Prompt>())
        .unwrap()
        .configure(dim_agent_capabilities::prompt::PromptConfigure {
            model: Some(dim_agent_types::ModelSelection {
                provider_id: adopted.provider_id,
                model_id: adopted.model_id,
                capability_snapshot: adopted.capability_snapshot,
                config: adopted.config,
                metadata: Some(metadata),
            }),
            ..Default::default()
        })
        .await
        .unwrap();
    for extra in [
        json!({"model":{}}),
        json!({"startup":{}}),
        json!({"modelPreferences":{}}),
        json!({"modelPreferences":{"reasoningEffort":"high"}}),
    ] {
        let mut params = json!({"cwd":home,"modelFromSession":sid});
        params
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let rejected = client.rpc("session.create", params).await;
        assert_eq!(
            rejected["error"]["message"],
            "modelFromSession cannot be combined with model, startup or modelPreferences",
            "{rejected}"
        );
    }
    let rejected = remote
        .rpc("session.create", json!({"cwd":home,"modelFromSession":sid}))
        .await;
    assert!(rejected.get("error").is_some(), "{rejected}");
    let mut old_protocol = Client::new_version(&server, false, 2).await;
    let rejected = old_protocol
        .rpc("session.create", json!({"cwd":home,"modelFromSession":sid}))
        .await;
    assert_eq!(
        rejected["error"]["data"]["appError"],
        "session_protocol_version"
    );
    let inherited = client
        .rpc("session.create", json!({"cwd":home,"modelFromSession":sid}))
        .await;
    assert_ok(&inherited);
    let inherited_id = inherited["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let adopted = source
        .line("main")
        .map(|owner| owner.get::<PromptSnapshot>())
        .unwrap()
        .unwrap()
        .configuration
        .unwrap();
    let copy = server
        .agent()
        .unwrap()
        .get_session(&inherited_id)
        .unwrap()
        .config()
        .model
        .clone();
    assert_eq!(copy.provider_id, adopted.provider_id);
    assert_eq!(copy.config, adopted.config);
    assert_eq!(copy.capability_snapshot, adopted.capability_snapshot);
    let copied_metadata = copy.metadata.as_ref().unwrap();
    assert!(!copied_metadata.extensions.contains_key("requestId"));
    assert_eq!(
        copied_metadata.extensions["providerProtocol"],
        json!("openai-compatible")
    );
    assert_eq!(copied_metadata.startup, adopted.metadata.unwrap().startup);
    let mut forks = Vec::new();
    for (cut, credential) in [(first_cut, "first-secret"), (later_cut, "later-secret")] {
        let fork = client
            .rpc("session.fork", json!({"sessionId":sid,"at":cut}))
            .await;
        assert_ok(&fork);
        forks.push((
            fork["result"]["sessionId"].as_str().unwrap().to_owned(),
            credential,
        ));
    }
    source.close().await.unwrap();
    for (fork, credential) in &forks {
        let before = seen.lock().unwrap().len();
        submit(&mut client, fork, "main").await;
        assert_eq!(
            seen.lock().unwrap().len(),
            before + 1,
            "fork executes after source close"
        );
        assert_eq!(
            seen.lock().unwrap().last().unwrap().1["authorization"],
            format!("Bearer {credential}")
        );
        server
            .agent()
            .unwrap()
            .get_session(fork)
            .unwrap()
            .close()
            .await
            .unwrap();
    }
    let before = seen.lock().unwrap().len();
    submit(&mut client, &inherited_id, "main").await;
    assert_eq!(
        seen.lock().unwrap().len(),
        before + 1,
        "new Session retains its own binding"
    );
    assert_eq!(
        seen.lock().unwrap().last().unwrap().1["authorization"],
        "Bearer new-secret"
    );
    assert_eq!(
        seen.lock().unwrap().last().unwrap().0.path(),
        "/new/v1/chat/completions"
    );
    server.shutdown();
    server.join().await.unwrap();
    fixture.abort();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_output_limit_above_the_window_is_adopted_with_the_derived_allowance() {
    let home = std::env::temp_dir().join(format!("dim-startup-allowance-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    let seen = Seen::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let fixture = tokio::spawn(
        axum::serve(
            listener,
            Router::new().fallback(endpoint).with_state(seen.clone()),
        )
        .into_future(),
    );
    let server = start(&home).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let mut above = startup(&base, "openai-compatible", "private-above");
    above["maxOutputTokens"] = json!(64001);
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":home,"model":{"modelId":"startup-fixture"},"startup":above}),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    submit(&mut client, &sid, "main").await;
    let body = seen.lock().unwrap().last().unwrap().2.clone();
    assert_eq!(body["max_tokens"], 32000, "{body}");
    server.shutdown();
    server.join().await.unwrap();
    fixture.abort();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_compaction_window_resolves_percentages_and_floors() {
    let home = std::env::temp_dir().join(format!("dim-window-resolve-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    let seen = Seen::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let fixture = tokio::spawn(
        axum::serve(
            listener,
            Router::new().fallback(endpoint).with_state(seen.clone()),
        )
        .into_future(),
    );
    let server = start(&home).await;
    let mut client = Client::new_version(&server, false, 3).await;
    for (window, expected) in [
        (json!("40%"), 25_600),
        (json!("100%"), 64_000),
        (json!(1000), 6_400),
        (json!(48000), 48_000),
    ] {
        let mut input = startup(&base, "openai-compatible", "private-window");
        input["autoCompactWindow"] = window.clone();
        let created = client
            .rpc(
                "session.create",
                json!({"cwd":home,"model":{"modelId":"startup-fixture"},"startup":input}),
            )
            .await;
        assert_ok(&created);
        let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
        submit(&mut client, &sid, "main").await;
        let session = server.agent().unwrap().get_session(&sid).unwrap();
        let state = session
            .line("main")
            .map(|owner| owner.get::<PromptSnapshot>())
            .unwrap()
            .unwrap();
        assert_eq!(
            state
                .configuration
                .unwrap()
                .metadata
                .unwrap()
                .startup
                .unwrap()
                .auto_compact_window,
            Some(expected),
            "{window}"
        );
    }
    server.shutdown();
    server.join().await.unwrap();
    fixture.abort();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_compaction_window_floor_scales_with_the_model_window() {
    let home = std::env::temp_dir().join(format!("dim-window-floor-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    let seen = Seen::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let fixture = tokio::spawn(
        axum::serve(
            listener,
            Router::new().fallback(endpoint).with_state(seen.clone()),
        )
        .into_future(),
    );
    let server = start(&home).await;
    let mut client = Client::new_version(&server, false, 3).await;
    for (window, max_output, percentage, expected) in [
        (1_000_000, 1_000, "1%", 32_000),
        (10_000, 1_000, "5%", 1_000),
        (1_000_000, 1_000, "50%", 500_000),
    ] {
        let mut input = startup(&base, "openai-compatible", "private-window");
        input["contextWindow"] = json!(window);
        input["maxOutputTokens"] = json!(max_output);
        input["autoCompactWindow"] = json!(percentage);
        let created = client
            .rpc(
                "session.create",
                json!({"cwd":home,"model":{"modelId":"startup-fixture"},"startup":input}),
            )
            .await;
        assert_ok(&created);
        let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
        submit(&mut client, &sid, "main").await;
        let session = server.agent().unwrap().get_session(&sid).unwrap();
        let state = session
            .line("main")
            .map(|owner| owner.get::<PromptSnapshot>())
            .unwrap()
            .unwrap();
        assert_eq!(
            state
                .configuration
                .unwrap()
                .metadata
                .unwrap()
                .startup
                .unwrap()
                .auto_compact_window,
            Some(expected),
            "{window} x {percentage}"
        );
    }
    server.shutdown();
    server.join().await.unwrap();
    fixture.abort();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_temporary_route_on_the_builtin_xai_takes_only_the_native_xai_image_formats() {
    use base64::Engine;
    let home = std::env::temp_dir().join(format!("dim-xai-route-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEElEQVR42mP4zwAE/xkgFAAb8gP9PpddpAAAAABJRU5ErkJggg==";
    let gif = "R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7";
    let seen = Seen::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/gateway/v1", listener.local_addr().unwrap());
    let fixture = tokio::spawn(
        axum::serve(
            listener,
            Router::new().fallback(endpoint).with_state(seen.clone()),
        )
        .into_future(),
    );
    let server = start(&home).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let view = client
        .rpc("provider.management", json!({"providerId":"xai"}))
        .await;
    assert_ok(&view);
    let version = view["result"]["providers"][0]["version"].as_u64().unwrap();
    let keyed = client
        .rpc(
            "provider.update",
            json!({"providerId":"xai","expectedVersion":version,
                "patch":{"credential":{"action":"set","value":"xai-route-key"},"enabled":true}}),
        )
        .await;
    assert_ok(&keyed);
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":home,"model":{"provider":"xai","modelId":"grok-4.7"}}),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":sid,"branchId":"main"}))
            .await,
    );
    let routed = client
        .rpc(
            "provider.routes.set",
            json!({"providerId":"xai",
                "connection":{"apiFormat":"openai-compatible","baseUrl":base}}),
        )
        .await;
    assert_ok(&routed);
    let selected = client
        .rpc(
            "session.model.update",
            json!({"sessionId":sid,"branchId":"main",
                "providerId":"xai","modelId":"grok-4.7"}),
        )
        .await;
    assert_ok(&selected);
    assert_ne!(
        selected["result"]["model"]["providerId"],
        json!("xai"),
        "the temporary route is the execution identity: {selected}"
    );
    let mut images = Vec::new();
    for (name, data) in [("route.png", png), ("route.gif", gif)] {
        let path = home.join(name);
        std::fs::write(
            &path,
            base64::engine::general_purpose::STANDARD
                .decode(data)
                .unwrap(),
        )
        .unwrap();
        let imported = client
            .rpc(
                "attachment.import",
                json!({"sessionId":sid,"path":path,"image":true}),
            )
            .await;
        assert_ok(&imported);
        images.push(imported["result"]["image"].clone());
    }
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":sid,"branchId":"main","user":{"content":[
                    {"type":"text","text":"compare"},
                    {"type":"image","source":images[0]},
                    {"type":"image","source":images[1]}
                ]}}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":sid,"branchId":"main"}))
            .await,
    );
    let (uri, _, body) = seen.lock().unwrap().last().cloned().unwrap();
    assert_eq!(uri.path(), "/gateway/v1/chat/completions", "{uri}");
    let wire = body.to_string();
    assert!(
        wire.contains(png),
        "the PNG reaches the route as pixels: {wire}"
    );
    assert!(
        !wire.contains(gif),
        "no GIF reaches the route as pixels: {wire}"
    );
    assert_eq!(
        wire.matches("img:").count(),
        1,
        "the GIF becomes its reference: {wire}"
    );
    server.shutdown();
    server.join().await.unwrap();
    fixture.abort();
    std::fs::remove_dir_all(home).unwrap();
}

async fn opening_snapshots(
    session: &dim_agent_runtime::Session,
    after: u64,
    through: u64,
) -> Vec<Arc<dim_agent_types::AgentEvent>> {
    use dim_agent_capabilities::agent_loop::environment_clients::CLIENTS;
    use dim_agent_capabilities::agent_loop::execution_prompt::SNAPSHOT_SOURCE;

    let events = branch_events(session, "main", after + 1..=through)
        .await
        .unwrap();
    let seen: Vec<_> = events.iter().map(|event| event.kind.key()).collect();
    for (source, label) in [
        (CLIENTS, "the client presence snapshot"),
        (SNAPSHOT_SOURCE, "the execution settings snapshot"),
    ] {
        let marker = format!("<dim-state source=\"{source}\">");
        let snapshots: Vec<_> = events
            .iter()
            .filter(|event| {
                matches!(&event.kind, EventKind::InputMessage(data)
                    if data.user.is_none()
                        && data.blocks.iter().any(|block| matches!(block,
                            dim_agent_types::InputBlock::Raw { text, .. }
                                if text.starts_with(&marker))))
            })
            .collect();
        assert_eq!(
            snapshots.len(),
            1,
            "{label} is published once after {after} through {through}: {seen:?}"
        );
        let snapshot = snapshots[0];
        assert!(
            events.iter().any(|event| matches!(&event.kind,
                EventKind::InputApplied(data) if data.input_id == snapshot.id)),
            "the input queue applied {label} after {after} through {through}: {seen:?}"
        );
    }
    events
}

async fn presence_snapshots(session: &dim_agent_runtime::Session) -> usize {
    use dim_agent_capabilities::agent_loop::environment_clients::CLIENTS;

    let marker = format!("<dim-state source=\"{CLIENTS}\">");
    branch_events(session, "main", ..)
        .await
        .unwrap()
        .iter()
        .filter(|event| {
            matches!(&event.kind, EventKind::InputMessage(data)
                if data.user.is_none()
                    && data.blocks.iter().any(|block| matches!(block,
                        dim_agent_types::InputBlock::Raw { text, .. }
                            if text.starts_with(&marker))))
        })
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_child_line_opens_with_its_identity_input_before_its_environment_snapshots() {
    use dim_agent_capabilities::agent_loop::environment_clients::CLIENTS;
    use dim_agent_capabilities::agent_loop::execution_prompt::SNAPSHOT_SOURCE;

    let home = std::env::temp_dir().join(format!("dim-opening-line-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    let server = start(&home).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let provider = uuid::Uuid::new_v4().to_string();
    assert_ok(&client.rpc("provider.create", json!({
        "providerId":provider,"displayName":"Line fixture","enabled":true,
        "connection":{"driverKind":"openai-compatible","baseUrl":"http://127.0.0.1:1/v1","auth":{"type":"anonymous"}},
        "models":[{"modelId":"line-model","displayName":"line","status":"active",
            "capabilities":dim_agent_types::CatalogCapabilities::with_limits(64000,2048)}]
    })).await);
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":home,"model":{"provider":provider,"modelId":"line-model"}}),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = server.agent().unwrap().get_session(&sid).unwrap();
    let at = session.sequence("main").unwrap();
    let opened = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":sid,"parentBranchId":"main","at":at,"prompt":"line work"}),
        )
        .await;
    assert_ok(&opened);
    let child = opened["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    let events = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let events = branch_events(&session, &child, ..).await.unwrap();
            let applied = |source: &str| {
                let marker = format!("<dim-state source=\"{source}\">");
                events.iter().any(|event| {
                    matches!(&event.kind, EventKind::InputMessage(data)
                        if data.blocks.iter().any(|block| matches!(block,
                            dim_agent_types::InputBlock::Raw { text, .. } if text.starts_with(&marker)))
                        && events.iter().any(|applied| matches!(&applied.kind,
                            EventKind::InputApplied(applied) if applied.input_id == event.id)))
                })
            };
            if applied(CLIENTS) && applied(SNAPSHOT_SOURCE) {
                return events;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("both environment snapshots follow the line's identity input");
    let seen: Vec<_> = events.iter().map(|event| event.kind.key()).collect();
    let inputs: Vec<_> = events
        .iter()
        .filter(|event| matches!(event.kind, EventKind::InputMessage(_)))
        .collect();
    let identity_marker =
        format!(r#"<dim-branch-line branch="{child}" parent="main" source="user">"#);
    let identity = inputs
        .iter()
        .find(|event| {
            matches!(&event.kind, EventKind::InputMessage(data)
                if data.blocks.first().is_some_and(|block| matches!(block,
                    dim_agent_types::InputBlock::Raw { text, .. } if text.starts_with(&identity_marker))))
        })
        .unwrap_or_else(|| panic!("the line's identity input: {seen:?}"));
    let identity_sequence = identity.sequence;
    for (source, label) in [
        (CLIENTS, "the client presence snapshot"),
        (SNAPSHOT_SOURCE, "the execution settings snapshot"),
    ] {
        let marker = format!("<dim-state source=\"{source}\">");
        let snapshot = inputs
            .iter()
            .find(|event| {
                matches!(&event.kind, EventKind::InputMessage(data)
                    if data.blocks.iter().any(|block| matches!(block,
                        dim_agent_types::InputBlock::Raw { text, .. } if text.starts_with(&marker))))
            })
            .unwrap_or_else(|| panic!("{label} opens with the line: {seen:?}"));
        assert!(
            snapshot.sequence > identity_sequence,
            "{label} follows the identity input: {seen:?}"
        );
        assert!(
            events.iter().any(|event| matches!(&event.kind,
                EventKind::InputApplied(data) if data.input_id == snapshot.id)),
            "the queue applies {label}: {seen:?}"
        );
    }
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_opened_branch_returns_its_environment_snapshots_and_admits_a_temporary_route() {
    let home = std::env::temp_dir().join(format!("dim-opening-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    let server = start(&home).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let view = client
        .rpc("provider.management", json!({"providerId":"xai"}))
        .await;
    assert_ok(&view);
    let version = view["result"]["providers"][0]["version"].as_u64().unwrap();
    assert_ok(
        &client
            .rpc(
                "provider.update",
                json!({"providerId":"xai","expectedVersion":version,
                    "patch":{"credential":{"action":"set","value":"opening-route-key"},"enabled":true}}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc(
                "provider.routes.set",
                json!({"providerId":"xai",
                    "connection":{"apiFormat":"openai-compatible","baseUrl":"http://127.0.0.1:1/opening/v1"}}),
            )
            .await,
    );
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":home,"model":{"provider":"xai","modelId":"grok-4.7"}}),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let through = created["result"]["sequence"].as_u64().unwrap();
    let session = server.agent().unwrap().get_session(&sid).unwrap();
    opening_snapshots(&session, 0, through).await;

    let selected = client
        .rpc(
            "session.model.update",
            json!({"sessionId":sid,"branchId":"main",
                "providerId":"xai","modelId":"grok-4.7"}),
        )
        .await;
    assert_ok(&selected);
    assert_ne!(
        selected["result"]["model"]["providerId"],
        json!("xai"),
        "the temporary route is the execution identity: {selected}"
    );
    let before_restart = session.sequence("main").unwrap();

    server.shutdown();
    server.join().await.unwrap();
    let server = start(&home).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let recovered = client
        .rpc(
            "session.model.update",
            json!({"sessionId":sid,"branchId":"main",
                "providerId":"xai","modelId":"grok-4.7","requireExpiredRoute":true}),
        )
        .await;
    assert_ok(&recovered);
    let session = server.agent().unwrap().get_session(&sid).unwrap();
    let through = session.sequence("main").unwrap();
    let events = opening_snapshots(&session, before_restart, through).await;
    let seen: Vec<_> = events.iter().map(|event| event.kind.key()).collect();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(&event.kind, EventKind::InputMessage(_)))
            .count(),
        2,
        "the restore's opening appends only the two environment snapshots: {seen:?}"
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(&event.kind, EventKind::InputApplied(_)))
            .count(),
        2,
        "the queue applies both environment snapshots during the restore: {seen:?}"
    );
    let resume = events
        .iter()
        .position(|event| matches!(&event.kind, EventKind::BranchResume(_)));
    assert!(
        resume.is_some(),
        "the restore publishes branch/resume: {seen:?}"
    );
    let opening = &events[resume.unwrap() + 1..];
    assert_eq!(
        opening
            .iter()
            .take(4)
            .filter(|event| matches!(&event.kind, EventKind::InputMessage(_)))
            .count(),
        2,
        "both environment snapshots follow branch/resume: {seen:?}"
    );
    assert_eq!(
        opening
            .iter()
            .take(4)
            .filter(|event| matches!(&event.kind, EventKind::InputApplied(_)))
            .count(),
        2,
        "both snapshots are applied right after branch/resume: {seen:?}"
    );

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_attached_restored_branch_adopts_its_temporary_route_without_an_idle() {
    let home_dir = temp_dir("dim-attach-");
    let home = home_dir.path().to_path_buf();
    let server = start(&home).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let view = client
        .rpc("provider.management", json!({"providerId":"xai"}))
        .await;
    assert_ok(&view);
    let version = view["result"]["providers"][0]["version"].as_u64().unwrap();
    assert_ok(
        &client
            .rpc(
                "provider.update",
                json!({"providerId":"xai","expectedVersion":version,
                    "patch":{"credential":{"action":"set","value":"attach-route-key"},"enabled":true}}),
            )
            .await,
    );
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":home,"model":{"provider":"xai","modelId":"grok-4.7"}}),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();

    server.shutdown();
    server.join().await.unwrap();
    let server = start(&home).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(
        &client
            .rpc(
                "provider.routes.set",
                json!({"providerId":"xai",
                    "connection":{"apiFormat":"openai-compatible","baseUrl":"http://127.0.0.1:1/attach/v1"}}),
            )
            .await,
    );
    let attached = client.rpc("session.attach", json!({"sessionId":sid})).await;
    assert_ok(&attached);
    assert_eq!(
        attached["result"]["catalogProviderId"],
        json!("xai"),
        "the attach adopts the temporary route: {attached}"
    );
    assert_ne!(
        attached["result"]["model"]["providerId"],
        json!("xai"),
        "the temporary route is the execution identity: {attached}"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_forked_line_opens_with_its_environment_snapshots() {
    let home = std::env::temp_dir().join(format!("dim-fork-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    let server = start(&home).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let provider = uuid::Uuid::new_v4().to_string();
    assert_ok(&client.rpc("provider.create", json!({
        "providerId":provider,"displayName":"Fork fixture","enabled":true,
        "connection":{"driverKind":"openai-compatible","baseUrl":"http://127.0.0.1:1/v1","auth":{"type":"anonymous"}},
        "models":[{"modelId":"fork-model","displayName":"fork","status":"active",
            "capabilities":dim_agent_types::CatalogCapabilities::with_limits(64000,2048)}]
    })).await);
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":home,"model":{"provider":provider,"modelId":"fork-model"}}),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let forked = client
        .rpc("session.fork", json!({"sessionId":sid,"at":0}))
        .await;
    assert_ok(&forked);
    let fid = forked["result"]["sessionId"].as_str().unwrap().to_owned();
    let through = forked["result"]["sequence"].as_u64().unwrap();
    let session = server.agent().unwrap().get_session(&fid).unwrap();
    opening_snapshots(&session, 0, through).await;

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reloaded_connection_writes_the_presence_snapshot_once() {
    let home = std::env::temp_dir().join(format!("dim-reload-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    let server = start(&home).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let provider = uuid::Uuid::new_v4().to_string();
    assert_ok(&client.rpc("provider.create", json!({
        "providerId":provider,"displayName":"Reload fixture","enabled":true,
        "connection":{"driverKind":"openai-compatible","baseUrl":"http://127.0.0.1:1/v1","auth":{"type":"anonymous"}},
        "models":[{"modelId":"reload-model","displayName":"reload","status":"active",
            "capabilities":dim_agent_types::CatalogCapabilities::with_limits(64000,2048)}]
    })).await);
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":home,"model":{"provider":provider,"modelId":"reload-model"}}),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = server.agent().unwrap().get_session(&sid).unwrap();
    let opened = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let count = presence_snapshots(&session).await;
            if count > 0 {
                return count;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(opened.is_ok(), "the opening writes the presence snapshot");
    let before = opened.unwrap();

    server.restart("Connection").await.unwrap();
    let written = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if presence_snapshots(&session).await > before {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(
        written.is_ok(),
        "the reloaded part writes the presence snapshot in its first pass"
    );
    let settled = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let publication = session.publication("main").unwrap();
            let dispatched = session.dispatch_watch("main").unwrap().borrow().clone();
            if !publication.has_pending() && dispatched.sequence >= publication.sequence() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(settled.is_ok(), "the reloaded part's writes settle");
    assert_eq!(
        presence_snapshots(&session).await,
        before + 1,
        "the reloaded part writes the presence snapshot exactly once"
    );

    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_startup_replies_share_one_elevation_spelling() {
    let home = std::env::temp_dir().join(format!("dim-elevation-wire-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    let seen = Seen::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let fixture = tokio::spawn(
        axum::serve(
            listener,
            Router::new().fallback(endpoint).with_state(seen.clone()),
        )
        .into_future(),
    );
    let server = start(&home).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let input = |window: Value| {
        json!({"connection":{"baseUrl":base,"apiFormat":"openai-compatible","apiKey":"elevation-wire-secret"},
            "contextWindow":1000000,"maxOutputTokens":1000,"autoCompactWindow":window})
    };
    let check = |reply: &Value, requested: Value, operation: &str| {
        let result = &reply["result"];
        let keys: Vec<&str> = result
            .as_object()
            .unwrap_or_else(|| panic!("{operation} returns an object: {reply}"))
            .keys()
            .map(String::as_str)
            .collect();
        assert!(
            !keys.contains(&"auto_compact_window_elevation"),
            "{operation} answers the snake_case spelling: {keys:?} in {reply}"
        );
        let elevation = &result["autoCompactWindowElevation"];
        assert_eq!(
            elevation,
            &json!({"requested":requested,"effectiveTokens":32000}),
            "{operation}: 1% of one million is 10,000, below the 32,000 floor, and 12,000 rises to it: {reply}"
        );
    };
    let preview = client
        .rpc(
            "session.model.preview",
            json!({"cwd":home,"model":{"modelId":"startup-fixture"},"startup":input(json!("1%"))}),
        )
        .await;
    assert_ok(&preview);
    check(&preview, json!("1%"), "session.model.preview");
    assert!(server.agent().unwrap().sessions().is_empty());
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":home,"model":{"modelId":"startup-fixture"},"startup":input(json!(12000))}),
        )
        .await;
    assert_ok(&created);
    check(&created, json!(12000), "session.create");
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    submit(&mut client, &sid, "main").await;
    let updated = client
        .rpc(
            "session.model.update",
            json!({"sessionId":sid,"branchId":"main","startup":input(json!(12000))}),
        )
        .await;
    assert_ok(&updated);
    check(&updated, json!(12000), "session.model.update");
    server.shutdown();
    server.join().await.unwrap();
    fixture.abort();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chat_availability_follows_the_configured_fireworks_route() {
    const MODEL: &str = "accounts/fireworks/models/nemotron-3-ultra-nvfp4";
    const DEFAULT: &str = "accounts/fireworks/routers/deepseek-v4p1-flash-1017-flex";
    const DEPLOYMENT: &str = "accounts/fireworks/deployments/nemotron-3-ultra";
    const OFFICIAL: &str = "https://api.fireworks.ai/inference/v1";
    let home = std::env::temp_dir().join(format!("dim-chat-route-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    let server = start(&home).await;
    let mut client = Client::new_version(&server, false, 4).await;

    let management = client
        .rpc("provider.management", json!({"providerId":"fireworks"}))
        .await;
    assert_ok(&management);
    let version = management["result"]["providers"][0]["version"].clone();
    assert_ok(
        &client
            .rpc(
                "provider.update",
                json!({"providerId":"fireworks","expectedVersion":version,
                    "patch":{"enabled":true,"credential":{"action":"set","value":"fireworks-key"}}}),
            )
            .await,
    );

    let management = client
        .rpc("provider.management", json!({"providerId":"fireworks"}))
        .await;
    assert_ok(&management);
    let version = management["result"]["providers"][0]["version"].clone();
    assert_ok(
        &client
            .rpc(
                "provider.models.create",
                json!({"providerId":"fireworks","expectedVersion":version,
                    "model":{"modelId":DEPLOYMENT,"displayName":DEPLOYMENT,"status":"active",
                        "capabilities": dim_agent_types::CatalogCapabilities::with_limits(64000, 2048)},
                    "reply":"summary"}),
            )
            .await,
    );

    let ordinary = client
        .rpc(
            "session.create",
            json!({"cwd":home,"model":{"provider":"fireworks","modelId":DEFAULT}}),
        )
        .await;
    assert_ok(&ordinary);
    let ordinary_id = ordinary["result"]["sessionId"].as_str().unwrap().to_owned();
    let ordinary_session = server.agent().unwrap().get_session(&ordinary_id).unwrap();
    let ordinary_state = ordinary_session
        .line("main")
        .map(|owner| owner.get::<PromptSnapshot>())
        .unwrap()
        .unwrap();
    assert!(
        ordinary_state
            .configuration
            .as_ref()
            .unwrap()
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.startup.as_ref())
            .is_none(),
        "an ordinary selection has no temporary route"
    );

    let refused = client
        .rpc(
            "session.create",
            json!({"cwd":home,"model":{"provider":"fireworks","modelId":MODEL}}),
        )
        .await;
    assert!(refused.get("error").is_some(), "{refused}");

    assert_ok(
        &client
            .rpc(
                "provider.routes.set",
                json!({"providerId":"fireworks","connection":{"baseUrl":OFFICIAL,
                    "apiFormat":"openai-compatible","apiKey":"fireworks-key"}}),
            )
            .await,
    );
    let bare_route = client
        .rpc(
            "session.create",
            json!({"cwd":home,"model":{"provider":"fireworks","modelId":MODEL}}),
        )
        .await;
    assert!(bare_route.get("error").is_some(), "{bare_route}");

    let created = client
        .rpc(
            "session.create",
            json!({"cwd":home,"model":{"provider":"fireworks","modelId":DEPLOYMENT}}),
        )
        .await;
    assert_ok(&created);
    let created_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let bound = |id: &str, expected: &str| {
        let session = server.agent().unwrap().get_session(id).unwrap();
        let state = session
            .line("main")
            .map(|owner| owner.get::<PromptSnapshot>())
            .unwrap()
            .unwrap();
        let model = &state.configuration.as_ref().unwrap();
        assert_eq!(model.model_id, expected);
        assert_ne!(model.provider_id, "fireworks");
        let metadata = model.metadata.as_ref().unwrap();
        assert_eq!(metadata.extensions["scopedRouteProvider"], "fireworks");
        assert_eq!(
            metadata
                .startup
                .as_ref()
                .unwrap()
                .connection
                .as_ref()
                .unwrap()
                .base_url,
            OFFICIAL
        );
    };
    bound(&created_id, DEPLOYMENT);

    assert_ok(
        &client
            .rpc(
                "session.model.update",
                json!({"sessionId":ordinary_id,"branchId":"main",
                    "providerId":"fireworks","modelId":DEPLOYMENT}),
            )
            .await,
    );
    bound(&ordinary_id, DEPLOYMENT);

    let startup = client
        .rpc(
            "session.create",
            json!({"cwd":home,"model":{"provider":"fireworks","modelId":DEPLOYMENT},
                "startup":{"contextWindow":64000,"maxOutputTokens":2048}}),
        )
        .await;
    assert_ok(&startup);
    let startup_id = startup["result"]["sessionId"].as_str().unwrap().to_owned();
    bound(&startup_id, DEPLOYMENT);

    let bare_startup = client
        .rpc(
            "session.create",
            json!({"cwd":home,"model":{"provider":"fireworks","modelId":MODEL},
                "startup":{"contextWindow":64000,"maxOutputTokens":2048}}),
        )
        .await;
    assert!(bare_startup.get("error").is_some(), "{bare_startup}");

    let direct = client
        .rpc(
            "session.create",
            json!({"cwd":home,"model":{"modelId":MODEL},"startup":{"connection":{
                "baseUrl":OFFICIAL,"apiFormat":"openai-compatible","apiKey":"startup-key"}}}),
        )
        .await;
    assert_ok(&direct);
    let direct_id = direct["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = server.agent().unwrap().get_session(&direct_id).unwrap();
    let state = session
        .line("main")
        .map(|owner| owner.get::<PromptSnapshot>())
        .unwrap()
        .unwrap();
    let model = state.configuration.as_ref().unwrap();
    assert_eq!(model.model_id, MODEL);
    assert!(
        model
            .metadata
            .as_ref()
            .is_none_or(|metadata| { !metadata.extensions.contains_key("scopedRouteProvider") })
    );
    assert_eq!(
        model
            .metadata
            .as_ref()
            .unwrap()
            .startup
            .as_ref()
            .unwrap()
            .connection
            .as_ref()
            .unwrap()
            .base_url,
        OFFICIAL
    );
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

fn init_git_repo(dir: &Path) {
    let run = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    run(&["init", "-b", "main"]);
    std::fs::write(dir.join("README.md"), "hello\n").unwrap();
    run(&["add", "README.md"]);
    run(&["commit", "-m", "initial"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adopt_startup_retains_releases_cleans_up_and_matches_binding_state() {
    use dim_agent_capabilities::host::ModelPortError;
    use dim_agent_capabilities::model_provider::service::{
        AdoptStartupAdopted, AdoptStartupRequest, ProviderService as ProviderFace,
        RetainStartupRequest, StartupConnectionInput, StartupInput, StartupTarget,
    };
    use dim_app_server::provider::{
        ProviderService,
        testing::{
            cancel_provider_stop, hold_after_startup_retain, hold_before_startup_retain,
            startup_binding_counts,
        },
    };

    let home = std::env::temp_dir().join(format!("dim-adopt-startup-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    let server = start(&home).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let face = server.service::<ProviderFace>().unwrap();
    let provider = server.service::<ProviderService>().unwrap();
    let make_request = |model_id: &str| AdoptStartupRequest {
        target: StartupTarget {
            provider: None,
            model_id: Some(model_id.into()),
        },
        cwd: home.to_string_lossy().into_owned(),
        preferences: Default::default(),
        input: StartupInput {
            connection: Some(StartupConnectionInput {
                api_format: dim_agent_types::ModelProtocol::OpenaiCompatible,
                base_url: "http://127.0.0.1:1/v1".into(),
                api_key: Some("secret-key".into()),
                auth_token: None,
                headers: Default::default(),
            }),
            context_window: Some(64_000),
            max_output_tokens: Some(2048),
            auto_compact_window: None,
        },
        current: None,
        selection_scope: None,
    };

    let failed = face
        .adopt_startup(make_request("fail-model"), |_| {
            Box::pin(async {
                Err(ModelPortError::InvalidRequest {
                    message: "callback failed".into(),
                })
            })
        })
        .await
        .expect_err("callback failure fails adoptStartup");
    assert!(matches!(failed, ModelPortError::InvalidRequest { .. }));
    assert_eq!(startup_binding_counts(&provider), (0, 0));

    let entered = Arc::new(tokio::sync::Notify::new());
    let signal = entered.clone();
    let abandoned = tokio::spawn({
        let face = face.clone();
        let request = make_request("abandon-model");
        async move {
            let _ = face
                .adopt_startup(request, move |_| {
                    let signal = signal.clone();
                    Box::pin(async move {
                        signal.notify_one();
                        std::future::pending::<Result<AdoptStartupAdopted, ModelPortError>>().await
                    })
                })
                .await;
        }
    });
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    assert_eq!(startup_binding_counts(&provider), (1, 0));
    abandoned.abort();
    let _ = abandoned.await;
    assert_eq!(startup_binding_counts(&provider), (0, 0));

    let created = client
        .rpc(
            "session.create",
            json!({"cwd":home,"model":{"modelId":"seed"},"startup":startup("http://127.0.0.1:1/v1", "openai-compatible", "seed-key")}),
        )
        .await;
    assert_ok(&created);
    let closed_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let closed_session = server.agent().unwrap().get_session(&closed_id).unwrap();
    let closed_generation = closed_session.instance().unwrap().to_string();
    let closed_err = face
        .adopt_startup(make_request("closed-before-retain"), {
            let session = closed_session.clone();
            let id = closed_id.clone();
            let generation = closed_generation.clone();
            move |_| {
                let session = session.clone();
                let id = id.clone();
                let generation = generation.clone();
                Box::pin(async move {
                    session.close().await.unwrap();
                    Ok(AdoptStartupAdopted {
                        session_id: id,
                        generation: Some(generation),
                    })
                })
            }
        })
        .await
        .expect_err("closing the Session before retention must fail adoptStartup");
    assert!(matches!(closed_err, ModelPortError::Failed { .. }));
    tokio::time::timeout(Duration::from_secs(5), async {
        while startup_binding_counts(&provider) != (0, 0) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    let live_create = client
        .rpc(
            "session.create",
            json!({"cwd":home,"model":{"modelId":"live-seed"},"startup":startup("http://127.0.0.1:1/v1", "openai-compatible", "live-key")}),
        )
        .await;
    assert_ok(&live_create);
    let live_id = live_create["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let live_session = server.agent().unwrap().get_session(&live_id).unwrap();
    let live_model = live_session.config().model.clone();
    let missing_retain = face
        .retain_startup(RetainStartupRequest {
            session_id: "missing-session".into(),
            generation: None,
            model: live_model,
        })
        .await
        .expect_err("retainStartup must fail when the Session is absent");
    assert!(matches!(missing_retain, ModelPortError::Failed { .. }));

    let live_generation = live_session.instance().unwrap().to_string();
    let adopted = face
        .adopt_startup(make_request("adopted-live"), {
            let id = live_id.clone();
            let generation = live_generation.clone();
            move |_| {
                let id = id.clone();
                let generation = generation.clone();
                Box::pin(async move {
                    Ok(AdoptStartupAdopted {
                        session_id: id,
                        generation: Some(generation),
                    })
                })
            }
        })
        .await
        .unwrap();
    assert_eq!(adopted.adopted.session_id, live_id);
    assert_eq!(startup_binding_counts(&provider), (2, 2));
    live_session.close().await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while startup_binding_counts(&provider) != (0, 0) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    let pre_create = client
        .rpc(
            "session.create",
            json!({"cwd":home,"model":{"modelId":"pre-seed"},"startup":startup("http://127.0.0.1:1/v1", "openai-compatible", "pre-key")}),
        )
        .await;
    assert_ok(&pre_create);
    let pre_id = pre_create["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let pre_session = server.agent().unwrap().get_session(&pre_id).unwrap();
    let hold_before = hold_before_startup_retain(&provider);
    let before_task = tokio::spawn({
        let face = face.clone();
        let request = make_request("cancel-before-retain");
        let id = pre_id.clone();
        async move {
            face.adopt_startup(request, move |_| {
                let id = id.clone();
                Box::pin(async move {
                    Ok(AdoptStartupAdopted {
                        session_id: id,
                        generation: None,
                    })
                })
            })
            .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), hold_before.entered.notified())
        .await
        .unwrap();
    assert_eq!(startup_binding_counts(&provider), (2, 1));
    before_task.abort();
    let _ = before_task.await;
    assert_eq!(
        startup_binding_counts(&provider),
        (1, 1),
        "dropping right before retain releases the unretained connection"
    );

    let hold_after = hold_after_startup_retain(&provider);
    let after_task = tokio::spawn({
        let face = face.clone();
        let request = make_request("cancel-after-retain");
        let id = pre_id.clone();
        async move {
            face.adopt_startup(request, move |_| {
                let id = id.clone();
                Box::pin(async move {
                    Ok(AdoptStartupAdopted {
                        session_id: id,
                        generation: None,
                    })
                })
            })
            .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), hold_after.entered.notified())
        .await
        .unwrap();
    assert_eq!(startup_binding_counts(&provider), (2, 2));
    cancel_provider_stop(&provider);
    hold_after.release.notify_one();
    let after_reply = after_task
        .await
        .unwrap()
        .expect("cancelling after retention commits still returns Ok");
    assert_eq!(after_reply.adopted.session_id, pre_id);
    assert_eq!(startup_binding_counts(&provider), (2, 2));
    drop(pre_session);
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_startup_create_and_model_update_roll_back_on_retain_failure_and_caller_leave() {
    use dim_app_server::provider::{
        ProviderService,
        testing::{cancel_provider_stop, hold_before_startup_retain, startup_binding_counts},
    };

    let home = std::env::temp_dir().join(format!("dim-startup-rollback-{}", uuid::Uuid::new_v4()));
    let repo = home.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    init_git_repo(&repo);
    let server = start(&home).await;
    let mut client = Client::new_version(&server, false, 4).await;
    let provider_id = uuid::Uuid::new_v4().to_string();
    assert_ok(&client.rpc("provider.create", json!({
        "providerId":provider_id,"displayName":"Rollback fixture","enabled":true,
        "connection":{"driverKind":"openai-compatible","baseUrl":"http://127.0.0.1:1/v1","auth":{"type":"anonymous"}},
        "models":[{"modelId":"alpha","displayName":"alpha","status":"active",
            "capabilities":dim_agent_types::CatalogCapabilities::with_limits(64000,2048)}]
    })).await);
    let provider = server.service::<ProviderService>().unwrap();

    let hold = hold_before_startup_retain(&provider);
    let create_req = client
        .send(
            "session.create",
            json!({
                "cwd": repo,
                "worktree": {},
                "model": {"modelId": "direct-create-fail"},
                "startup": startup("http://127.0.0.1:1/v1", "openai-compatible", "create-fail-key")
            }),
        )
        .await;
    tokio::time::timeout(Duration::from_secs(5), hold.entered.notified())
        .await
        .unwrap();
    let created_sessions = server.agent().unwrap().sessions();
    assert_eq!(created_sessions.len(), 1);
    created_sessions[0].close().await.unwrap();
    hold.release.notify_one();
    let create_reply = client.response(create_req).await;
    assert!(
        create_reply.get("error").is_some(),
        "session.create must fail when retention fails: {create_reply}"
    );
    assert!(server.agent().unwrap().sessions().is_empty());
    let worktrees = client.rpc("worktree.list", json!({})).await;
    assert_ok(&worktrees);
    assert_eq!(worktrees["result"]["worktrees"], json!([]));
    assert_eq!(startup_binding_counts(&provider), (0, 0));

    let hold = hold_before_startup_retain(&provider);
    let abandon_create = client
        .send(
            "session.create",
            json!({
                "cwd": repo,
                "worktree": {},
                "model": {"modelId": "direct-create-abandon"},
                "startup": startup("http://127.0.0.1:1/v1", "openai-compatible", "create-abandon-key")
            }),
        )
        .await;
    tokio::time::timeout(Duration::from_secs(5), hold.entered.notified())
        .await
        .unwrap();
    assert_eq!(server.agent().unwrap().sessions().len(), 1);
    server.restart("Rpc").await.unwrap();
    hold.release.notify_one();
    let abandon_reply = client.response(abandon_create).await;
    assert!(abandon_reply.get("error").is_some(), "{abandon_reply}");
    assert!(server.agent().unwrap().sessions().is_empty());
    let mut client = Client::new_version(&server, false, 4).await;
    let worktrees = client.rpc("worktree.list", json!({})).await;
    assert_ok(&worktrees);
    assert_eq!(worktrees["result"]["worktrees"], json!([]));
    assert_eq!(startup_binding_counts(&provider), (0, 0));

    let ordinary = client.rpc("session.create", json!({"cwd": home})).await;
    assert_ok(&ordinary);
    let sid = ordinary["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = server.agent().unwrap().get_session(&sid).unwrap();
    let current_model = || {
        session
            .line("main")
            .unwrap()
            .get::<PromptSnapshot>()
            .unwrap()
            .configuration
            .unwrap()
            .model_id
    };
    assert_eq!(current_model(), "alpha");

    let hold = hold_before_startup_retain(&provider);
    let abandon_update = client
        .send(
            "session.model.update",
            json!({
                "sessionId": sid,
                "branchId": "main",
                "modelId": "direct-update-abandon",
                "startup": startup("http://127.0.0.1:1/v1", "openai-compatible", "update-abandon-key")
            }),
        )
        .await;
    tokio::time::timeout(Duration::from_secs(5), hold.entered.notified())
        .await
        .unwrap();
    assert_eq!(current_model(), "direct-update-abandon");
    server.restart("Rpc").await.unwrap();
    hold.release.notify_one();
    let abandon_update_reply = client.response(abandon_update).await;
    assert!(
        abandon_update_reply.get("error").is_some(),
        "{abandon_update_reply}"
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        while current_model() != "alpha" {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("caller leave after adopt rolled the branch model back to alpha");
    assert_eq!(startup_binding_counts(&provider), (0, 0));

    let mut client = Client::new_version(&server, false, 4).await;
    let hold = hold_before_startup_retain(&provider);
    let fail_update = client
        .send(
            "session.model.update",
            json!({
                "sessionId": sid,
                "branchId": "main",
                "modelId": "direct-update-fail",
                "startup": startup("http://127.0.0.1:1/v1", "openai-compatible", "update-fail-key")
            }),
        )
        .await;
    tokio::time::timeout(Duration::from_secs(5), hold.entered.notified())
        .await
        .unwrap();
    assert_eq!(current_model(), "direct-update-fail");
    cancel_provider_stop(&provider);
    hold.release.notify_one();
    let fail_update_reply = client.response(fail_update).await;
    assert!(
        fail_update_reply.get("error").is_some(),
        "session.model.update must fail when retention fails: {fail_update_reply}"
    );
    assert_eq!(
        current_model(),
        "alpha",
        "explicit startup retention failure must roll back the branch model"
    );
    assert_eq!(startup_binding_counts(&provider), (0, 0));

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

pub(super) async fn reasoning_provider(client: &mut Client, base: &str) -> String {
    let id = uuid::Uuid::new_v4().to_string();
    let capabilities = dim_agent_types::CatalogCapabilities {
        reasoning: true,
        ..dim_agent_types::CatalogCapabilities::with_limits(64000, 2048)
    };
    let models = ["alpha", "beta"].map(|model| {
        json!({
            "modelId":model, "displayName":model, "status":"active", "capabilities":capabilities,
            "metadata":{"reasoning":{"supported":true,"effortOptions":["low","high"],
                "off":{"kind":"thinking_type","value":"disabled"}}}
        })
    });
    assert_ok(&client.rpc("provider.create", json!({
        "providerId":id, "displayName":"Reasoning", "enabled":true, "models":models,
        "connection":{"driverKind":"openai-compatible","baseUrl":base,"auth":{"type":"anonymous"}}
    })).await);
    id
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hello_advertises_rename_only_when_the_session_title_part_is_installed() {
    for enabled in [false, true] {
        let home = temp_dir("dim-rename-");
        let server = start_configured(home.path(), enabled, ServerConfig::default()).await;
        let mut client = Client::new_version(&server, false, 3).await;
        assert_eq!(
            client
                .features
                .as_array()
                .unwrap()
                .contains(&json!("session.rename")),
            enabled
        );
        if enabled {
            reasoning_provider(&mut client, "http://127.0.0.1:1/v1").await;
            let created = client
                .rpc("session.create", json!({"cwd":home.path()}))
                .await;
            assert_ok(&created);
            let id = &created["result"]["sessionId"];
            let renamed = settled("session title registration", async {
                loop {
                    let reply = client
                        .rpc(
                            "session.rename",
                            json!({"sessionId":id,"title":" Native title "}),
                        )
                        .await;
                    if !matches!(
                        reply["error"]["data"]["appError"].as_str(),
                        Some("unknown_method" | "service_reloading")
                    ) {
                        break reply;
                    }
                }
            })
            .await;
            assert_eq!(renamed["result"]["title"], "Native title", "{renamed}");
        }
        server.shutdown();
        server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn model_preview_uses_only_the_callers_temporary_provider_route() {
    let home = temp_dir("dim-route-preview-");
    let server = start(home.path()).await;
    let mut owner = Client::new_version(&server, false, 3).await;
    let mut other = Client::new_version(&server, false, 3).await;
    let id = reasoning_provider(&mut owner, "http://127.0.0.1:1/v1").await;
    let params = json!({"cwd":home.path(),"model":{"provider":id,"modelId":"alpha"}});
    let expected = other.rpc("session.model.preview", params.clone()).await;
    assert_ok(&expected);
    assert_ok(
        &owner
            .rpc("provider.routes.disable", json!({"providerId":id}))
            .await,
    );
    let denied = owner.rpc("session.model.preview", params.clone()).await;
    assert_eq!(
        denied["error"]["data"]["appError"], "provider_route_disabled",
        "{denied}"
    );
    assert_eq!(
        other.rpc("session.model.preview", params.clone()).await["result"],
        expected["result"]
    );
    assert_ok(
        &owner
            .rpc(
                "provider.routes.set",
                json!({"providerId":id,"connection":{
                    "apiFormat":"openai-compatible","baseUrl":"http://127.0.0.1:2/routed/v1"
                }}),
            )
            .await,
    );
    assert_eq!(
        owner.rpc("session.model.preview", params).await["result"],
        expected["result"]
    );
    assert_eq!(
        owner
            .rpc("session.summaries", json!({"includeClosed":true}))
            .await["result"],
        json!([])
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn model_preview_reports_the_permission_policy_that_creation_adopts() {
    let home = temp_dir("dim-preset-preview-");
    let mut config = ServerConfig::default();
    config.session_defaults.permission_policy.preset =
        dim_agent_types::PermissionPreset::WorkspaceWrite;
    config.session_defaults.permission_policy.allowed_tools = vec!["read".into()];
    config.session_defaults.permission_policy.disallowed_tools = vec!["write".into()];
    let server = start_configured(home.path(), false, config).await;
    let mut native = Client::new_version(&server, false, 3).await;
    reasoning_provider(&mut native, "http://127.0.0.1:1/v1").await;
    let params = json!({"cwd":home.path()});
    let preview = native.rpc("session.model.preview", params.clone()).await;
    assert_eq!(
        preview["result"]["permissionPolicy"],
        json!({"preset":"workspace-write","allowedTools":["read"],"disallowedTools":["write"]}),
        "{preview}"
    );
    let created = native.rpc("session.create", params).await;
    assert_ok(&created);
    let session = json!({"sessionId":created["result"]["sessionId"],"branchId":"main"});
    let adopted = native.rpc("session.model.get", session.clone()).await;
    assert_ok(&adopted);
    let snapshot = &preview["result"]["capabilitySnapshot"];
    assert!(snapshot.is_object(), "{preview}");
    assert_eq!(
        *snapshot,
        adopted["result"]["configuration"]["capabilitySnapshot"]
    );
    let policy = native.rpc("session.permission.get", session).await;
    assert_eq!(
        policy["result"]["policy"], preview["result"]["permissionPolicy"],
        "{policy}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn model_preview_with_startup_keeps_the_catalog_provider_across_routes() {
    let home = temp_dir("dim-route-startup-");
    let server = start(home.path()).await;
    let mut owner = Client::new_version(&server, false, 3).await;
    let id = reasoning_provider(&mut owner, "http://127.0.0.1:1/v1").await;
    assert_ok(
        &owner
            .rpc(
                "provider.routes.set",
                json!({"providerId":id,"connection":{
                    "apiFormat":"openai-compatible","baseUrl":"http://127.0.0.1:2/routed/v1"
                }}),
            )
            .await,
    );
    let mut provider = json!(id);
    for _ in 0..2 {
        let preview = owner
            .rpc(
                "session.model.preview",
                json!({
                    "cwd":home.path(),"model":{"provider":provider,"modelId":"alpha"},"startup":{}
                }),
            )
            .await;
        assert_ok(&preview);
        provider = preview["result"]["model"]["providerId"].clone();
        assert_eq!(provider, id, "{preview}");
    }
    server.shutdown();
    server.join().await.unwrap();
}
