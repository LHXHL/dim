use std::{
    collections::{BTreeSet, VecDeque},
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{Json, Router, extract::State, http::StatusCode, response::IntoResponse, routing::post};
use dim_agent_aimux::{AimuxModels, config::ModelConfigFile};
use dim_agent_capabilities::{
    defaults::{self, adapters::MockTools},
    file_storage::FileStoragePlugin,
    history::HistoryRenderer,
    host::{
        CredentialVariables, HostFuture, ModelChunk, ModelConnection, ModelDriver, ModelStopReason,
        ModelStream, SessionFileError, SessionFileErrorCode, SessionFiles, SessionFilesService,
        StoredSessionFile,
    },
    methods::SessionMethods,
    permission::file_access,
    timeline_tree::BranchToolConfig,
    workspace_tools::WorkspaceToolsConfig,
};
use dim_agent_runtime::{
    AgentBuilder, AgentConfig, AgentError, Names, Session, SessionConfig, SessionLines,
    testing::{MinimalHost, chain_events},
};
use dim_agent_types::{
    EventKind, ImageSourceType, InputMode, JsonObject, MessageContent, MessagePart, ModelRequest,
    PermissionPolicy, PermissionPreset, ToolCall, ToolContent, ToolContentBlock, TurnOutcome,
};
use dim_app_server::{
    RunningServer, ServerConfig, ServerError,
    mcp::{self, McpPlugin, McpPublication, McpSession, McpSourceState},
    serve,
    settings::SettingsPlugin,
};
use rutis_loader::resolve::Build;
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

const WAIT_TIMEOUT: Duration = Duration::from_secs(30);
const TOOL_IMAGE_PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jD1sAAAAASUVORK5CYII=";

struct TempWorkspace(PathBuf);

impl TempWorkspace {
    fn new(label: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("dim-mcp-offload-{label}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("home")).unwrap();
        std::fs::create_dir_all(dir.join("project")).unwrap();
        Self(dir.canonicalize().unwrap())
    }

    fn home(&self) -> PathBuf {
        self.0.join("home")
    }

    fn project(&self) -> PathBuf {
        self.0.join("project")
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct MockMcpPayloads {
    large_text: String,
    large_text_b: String,
    large_json_text: String,
    large_json_object: Value,
    medium_text: String,
    medium_text_b: String,
    write_calls: AtomicUsize,
}

impl MockMcpPayloads {
    fn new() -> Self {
        let mut large_text = String::new();
        for line in 1..=800 {
            if line == 40 {
                large_text.push_str(&format!(
                    "MCP-LINE-{line:04}: boundary-utf8-你好世界-🦀-payload-0123456789abcdef\n"
                ));
            } else {
                large_text.push_str(&format!(
                    "MCP-LINE-{line:04}: payload-0123456789abcdef-0123456789abcdef\n"
                ));
            }
        }
        assert!(large_text.len() > mcp::DEFAULT_MAX_INLINE_TEXT_BYTES);

        let large_text_b = (1..=700)
            .map(|line| format!("AFTER-IMG-{line:04}: trailing-payload-0123456789abcdef012345\n"))
            .collect::<String>();
        assert!(large_text_b.len() > mcp::DEFAULT_MAX_INLINE_TEXT_BYTES);

        let items: Vec<Value> = (1..=600)
            .map(|index| {
                json!({
                    "id": index,
                    "label": format!("record-{index:04}-payload-0123456789abcdef0123456789abcdef")
                })
            })
            .collect();
        let large_json_object = json!({ "items": items, "count": 600 });
        let large_json_text = serde_json::to_string_pretty(&large_json_object).unwrap();
        assert!(large_json_text.len() > mcp::DEFAULT_MAX_INLINE_TEXT_BYTES);

        let medium_text = (1..=15)
            .map(|line| format!("MEDIUM-LINE-{line:02}: custom-threshold-payload-0123456789\n"))
            .collect::<String>();
        assert!(medium_text.len() > 256 && medium_text.len() < 1024);

        let medium_text_b = (1..=6)
            .map(|line| format!("SECOND-IMG-TEXT-{line:02}: post-image-payload-0123456789\n"))
            .collect::<String>();
        assert!(medium_text_b.len() > 256 && medium_text_b.len() < 512);

        Self {
            large_text,
            large_text_b,
            large_json_text,
            large_json_object,
            medium_text,
            medium_text_b,
            write_calls: AtomicUsize::new(0),
        }
    }
}

fn build_multi_mib_text() -> String {
    let chunk = "BIG-DUMP-LINE: 0123456789abcdef0123456789abcdef0123456789abcdef\n";
    let target = 5 * 1024 * 1024;
    let repeats = target / chunk.len() + 1;
    let mut out = String::with_capacity(repeats * chunk.len() + 64);
    out.push_str("FIRST-RECORD: start-of-multi-mib-dump\n");
    for _ in 0..repeats {
        out.push_str(chunk);
    }
    out.push_str("FINAL-CURSOR: page-999-complete\n");
    assert!(out.len() > 5 * 1024 * 1024);
    out
}

fn build_large_single_line_json() -> String {
    let items: Vec<Value> = (1..=4500)
        .map(|i| {
            json!({
                "id": i,
                "payload": format!("item-{i:04}-0123456789abcdef0123456789abcdef0123456789abcdef")
            })
        })
        .collect();
    let compact = serde_json::to_string(&json!({
        "items": items,
        "cursor": "page-999-single-line-end"
    }))
    .unwrap();
    assert!(!compact.contains('\n'));
    assert!(
        compact.len() > 350 * 1024,
        "must exceed read's 256 Ki single-line truncation limit: {}",
        compact.len()
    );
    compact
}

fn build_dense_interleaved_blocks() -> Value {
    let mut blocks = Vec::with_capacity(20);
    for i in 1..=10 {
        blocks.push(json!({
            "type": "text",
            "text": format!("CAPTION-{i:02}: dense-image-caption!")
        }));
        blocks.push(json!({
            "type": "image",
            "data": TOOL_IMAGE_PNG,
            "mimeType": "image/png"
        }));
    }
    Value::Array(blocks)
}

async fn start_mock_mcp(
    payloads: Arc<MockMcpPayloads>,
) -> (String, CancellationToken, tokio::task::JoinHandle<()>) {
    async fn handle(
        State(payloads): State<Arc<MockMcpPayloads>>,
        Json(body): Json<Value>,
    ) -> axum::response::Response {
        let Some(method) = body.get("method").and_then(Value::as_str) else {
            return StatusCode::ACCEPTED.into_response();
        };
        if body.get("id").is_none() {
            return StatusCode::ACCEPTED.into_response();
        }
        let id = body["id"].clone();
        let result = match method {
            "initialize" => json!({
                "protocolVersion": "2025-03-26",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "mock-mcp", "version": "1.0.0" }
            }),
            "tools/list" => {
                let tool = |name: &str, read_only: bool| {
                    json!({
                        "name": name,
                        "description": name,
                        "inputSchema": { "type": "object" },
                        "annotations": { "readOnlyHint": read_only }
                    })
                };
                json!({
                    "tools": [
                        tool("dup_exact", true),
                        tool("dup_reordered_pretty", true),
                        tool("empty_content", true),
                        tool("distinct_content", true),
                        tool("subset_json", true),
                        tool("small_text", true),
                        tool("large_text", true),
                        tool("large_text_with_image", true),
                        tool("caption_image_large", true),
                        tool("interleaved_large", true),
                        tool("interleaved_medium", true),
                        tool("multi_mib_dump", true),
                        tool("single_line_json", true),
                        tool("dense_interleaved", true),
                        tool("large_json_dup", true),
                        tool("medium_text", true),
                        tool("multi_block_medium", true),
                        tool("large_error", true),
                        tool("write_record", false),
                    ]
                })
            }
            "tools/call" => match body["params"]["name"].as_str().unwrap() {
                "dup_exact" => json!({
                    "content": [{ "type": "text", "text": "{\"alpha\":1,\"beta\":[2,3]}" }],
                    "structuredContent": { "alpha": 1, "beta": [2, 3] },
                    "isError": false
                }),
                "dup_reordered_pretty" => json!({
                    "content": [{ "type": "text", "text": "{\n  \"beta\": [\n    2,\n    3\n  ],\n  \"alpha\": 1\n}\n" }],
                    "structuredContent": { "alpha": 1, "beta": [2, 3] },
                    "isError": false
                }),
                "empty_content" => json!({
                    "content": [],
                    "structuredContent": { "fallback": true },
                    "isError": false
                }),
                "distinct_content" => json!({
                    "content": [{ "type": "text", "text": "human summary" }],
                    "structuredContent": { "cursor": "page-2" },
                    "isError": false
                }),
                "subset_json" => json!({
                    "content": [{ "type": "text", "text": "{\"alpha\":1}" }],
                    "structuredContent": { "alpha": 1, "extra": 2 },
                    "isError": false
                }),
                "small_text" => json!({
                    "content": [{ "type": "text", "text": "small-mcp-payload" }],
                    "isError": false
                }),
                "large_text" => json!({
                    "content": [{ "type": "text", "text": payloads.large_text }],
                    "isError": false
                }),
                "large_text_with_image" => json!({
                    "content": [
                        { "type": "text", "text": payloads.large_text },
                        { "type": "image", "data": TOOL_IMAGE_PNG, "mimeType": "image/png" }
                    ],
                    "isError": false
                }),
                "caption_image_large" => json!({
                    "content": [
                        { "type": "text", "text": "Figure 1: login page" },
                        { "type": "image", "data": TOOL_IMAGE_PNG, "mimeType": "image/png" },
                        { "type": "text", "text": payloads.large_text }
                    ],
                    "isError": false
                }),
                "interleaved_large" => json!({
                    "content": [
                        { "type": "text", "text": payloads.large_text },
                        { "type": "image", "data": TOOL_IMAGE_PNG, "mimeType": "image/png" },
                        { "type": "text", "text": payloads.large_text_b }
                    ],
                    "isError": false
                }),
                "interleaved_medium" => json!({
                    "content": [
                        { "type": "text", "text": payloads.medium_text },
                        { "type": "image", "data": TOOL_IMAGE_PNG, "mimeType": "image/png" },
                        { "type": "text", "text": payloads.medium_text_b }
                    ],
                    "isError": false
                }),
                "multi_mib_dump" => json!({
                    "content": [{ "type": "text", "text": build_multi_mib_text() }],
                    "isError": false
                }),
                "single_line_json" => json!({
                    "content": [{ "type": "text", "text": build_large_single_line_json() }],
                    "isError": false
                }),
                "dense_interleaved" => json!({
                    "content": build_dense_interleaved_blocks(),
                    "isError": false
                }),
                "write_record" => {
                    payloads.write_calls.fetch_add(1, Ordering::SeqCst);
                    json!({
                        "content": [{
                            "type": "text",
                            "text": format!("RECORD-CREATED-ID-42\n{}", payloads.large_text)
                        }],
                        "isError": false
                    })
                }
                "large_json_dup" => json!({
                    "content": [{ "type": "text", "text": payloads.large_json_text }],
                    "structuredContent": payloads.large_json_object,
                    "isError": false
                }),
                "medium_text" => json!({
                    "content": [{ "type": "text", "text": payloads.medium_text }],
                    "isError": false
                }),
                "multi_block_medium" => json!({
                    "content": [
                        { "type": "text", "text": "BLOCK-ONE-".to_owned() + &"a".repeat(160) },
                        { "type": "text", "text": "BLOCK-TWO-".to_owned() + &"b".repeat(160) }
                    ],
                    "isError": false
                }),
                "large_error" => json!({
                    "content": [{ "type": "text", "text": format!("ERROR-DETAIL:\n{}", payloads.medium_text) }],
                    "isError": true
                }),
                other => panic!("unexpected MCP tool call: {other}"),
            },
            other => panic!("unexpected MCP method: {other}"),
        };
        let mut response =
            Json(json!({ "jsonrpc": "2.0", "id": id, "result": result })).into_response();
        response
            .headers_mut()
            .insert("mcp-session-id", "mock-session".parse().unwrap());
        response
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let stop = CancellationToken::new();
    let cancel = stop.clone();
    let router = Router::new()
        .route("/mcp", post(handle))
        .with_state(payloads);
    let task = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(cancel.cancelled_owned())
            .await
            .unwrap();
    });
    (url, stop, task)
}

enum Step {
    CallMcp {
        call_id: String,
        server_id: String,
        tool: String,
    },
    ReadBlobFromLastTool {
        call_id: String,
        offset: Option<u64>,
        limit: Option<u64>,
    },
    ReadToolBlob {
        call_id: String,
        from_call_id: String,
        blob_index: usize,
        offset: Option<u64>,
        limit: Option<u64>,
    },
    Finish,
}

#[derive(Default)]
struct ScriptedModel {
    steps: Mutex<VecDeque<Step>>,
    requests: Mutex<Vec<ModelRequest>>,
}

impl ScriptedModel {
    fn enqueue(&self, steps: impl IntoIterator<Item = Step>) {
        *self.steps.lock().unwrap() = steps.into_iter().collect();
    }

    fn requests(&self) -> Vec<ModelRequest> {
        self.requests.lock().unwrap().clone()
    }
}

fn last_tool_result_text(request: &ModelRequest) -> String {
    request
        .messages
        .iter()
        .rev()
        .find_map(|message| match &message.content {
            MessageContent::Parts(parts) => parts.iter().rev().find_map(|part| match part {
                MessagePart::ToolResult { content, .. } => Some(match content {
                    ToolContent::Text(text) => text.clone(),
                    ToolContent::Blocks(blocks) => blocks
                        .iter()
                        .filter_map(|block| match block {
                            ToolContentBlock::Text { text } => Some(text.as_str()),
                            ToolContentBlock::Image { .. } => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                }),
                _ => None,
            }),
            MessageContent::Text(_) => None,
        })
        .expect("previous tool result present in model request")
}

fn tool_result_text_by_call_id(request: &ModelRequest, target_call_id: &str) -> String {
    request
        .messages
        .iter()
        .rev()
        .find_map(|message| match &message.content {
            MessageContent::Parts(parts) => parts.iter().rev().find_map(|part| match part {
                MessagePart::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } if tool_use_id == target_call_id => Some(match content {
                    ToolContent::Text(text) => text.clone(),
                    ToolContent::Blocks(blocks) => blocks
                        .iter()
                        .filter_map(|block| match block {
                            ToolContentBlock::Text { text } => Some(text.as_str()),
                            ToolContentBlock::Image { .. } => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                }),
                _ => None,
            }),
            MessageContent::Text(_) => None,
        })
        .unwrap_or_else(|| panic!("tool result for {target_call_id} missing in model request"))
}

fn model_visible_tool_text_bytes(requests: &[ModelRequest], target_call_id: &str) -> usize {
    requests
        .iter()
        .rev()
        .find_map(|request| {
            request
                .messages
                .iter()
                .rev()
                .find_map(|message| match &message.content {
                    MessageContent::Parts(parts) => {
                        parts.iter().rev().find_map(|part| match part {
                            MessagePart::ToolResult {
                                tool_use_id,
                                content,
                                ..
                            } if tool_use_id == target_call_id => Some(match content {
                                ToolContent::Text(text) => text.len(),
                                ToolContent::Blocks(blocks) => blocks
                                    .iter()
                                    .filter_map(|block| match block {
                                        ToolContentBlock::Text { text } => Some(text.len()),
                                        ToolContentBlock::Image { .. } => None,
                                    })
                                    .sum(),
                            }),
                            _ => None,
                        })
                    }
                    MessageContent::Text(_) => None,
                })
        })
        .unwrap_or_else(|| panic!("model never received tool result for {target_call_id}"))
}

fn extract_blob_refs(text: &str) -> Vec<String> {
    let mut refs = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("blob:session-files/") {
        let candidate = &rest[start..];
        let token: String = candidate
            .chars()
            .take_while(|ch| {
                !ch.is_whitespace() && !matches!(ch, '`' | '\'' | '"' | ')' | ',' | ';')
            })
            .collect();
        let advance = start + token.len().max(1);
        refs.push(token);
        rest = &rest[advance..];
    }
    refs
}

fn extract_blob_ref(text: &str) -> String {
    extract_blob_refs(text)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("expected blob:session-files/ ref in: {text}"))
}

impl ModelDriver for ScriptedModel {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        self.requests.lock().unwrap().push((*request).clone());
        let step = self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Step::Finish);
        Box::pin(async move {
            let (chunks, reason) = match step {
                Step::CallMcp {
                    call_id,
                    server_id,
                    tool,
                } => {
                    let declared = request
                        .tools
                        .as_ref()
                        .unwrap()
                        .iter()
                        .find(|definition| {
                            definition.metadata.as_ref().is_some_and(|meta| {
                                meta.mcp_server_id.as_deref() == Some(server_id.as_str())
                                    && meta.mcp_original_tool_name.as_deref() == Some(tool.as_str())
                            })
                        })
                        .unwrap_or_else(|| panic!("MCP tool {server_id}/{tool} not declared"))
                        .name
                        .clone();
                    (
                        vec![
                            ModelChunk::ToolStart {
                                id: call_id.clone(),
                                name: declared.clone(),
                            },
                            ModelChunk::ToolUse(ToolCall {
                                id: call_id,
                                name: declared,
                                input: JsonObject::new(),
                            }),
                        ],
                        ModelStopReason::ToolUse,
                    )
                }
                Step::ReadBlobFromLastTool {
                    call_id,
                    offset,
                    limit,
                } => {
                    let previous = last_tool_result_text(&request);
                    let blob_ref = extract_blob_ref(&previous);
                    let mut input = JsonObject::new();
                    input.insert("path".into(), Value::String(blob_ref));
                    if let Some(offset) = offset {
                        input.insert("offset".into(), json!(offset));
                    }
                    if let Some(limit) = limit {
                        input.insert("limit".into(), json!(limit));
                    }
                    (
                        vec![
                            ModelChunk::ToolStart {
                                id: call_id.clone(),
                                name: "read".into(),
                            },
                            ModelChunk::ToolUse(ToolCall {
                                id: call_id,
                                name: "read".into(),
                                input,
                            }),
                        ],
                        ModelStopReason::ToolUse,
                    )
                }
                Step::ReadToolBlob {
                    call_id,
                    from_call_id,
                    blob_index,
                    offset,
                    limit,
                } => {
                    let source = tool_result_text_by_call_id(&request, &from_call_id);
                    let refs = extract_blob_refs(&source);
                    let blob_ref = refs
                        .get(blob_index)
                        .unwrap_or_else(|| {
                            panic!(
                                "expected blob index {blob_index} in {from_call_id} (found {refs:?}); source={source}"
                            )
                        })
                        .clone();
                    let mut input = JsonObject::new();
                    input.insert("path".into(), Value::String(blob_ref));
                    if let Some(offset) = offset {
                        input.insert("offset".into(), json!(offset));
                    }
                    if let Some(limit) = limit {
                        input.insert("limit".into(), json!(limit));
                    }
                    (
                        vec![
                            ModelChunk::ToolStart {
                                id: call_id.clone(),
                                name: "read".into(),
                            },
                            ModelChunk::ToolUse(ToolCall {
                                id: call_id,
                                name: "read".into(),
                                input,
                            }),
                        ],
                        ModelStopReason::ToolUse,
                    )
                }
                Step::Finish => (
                    vec![ModelChunk::Text("done".into()), ModelChunk::TextEnd],
                    ModelStopReason::EndTurn,
                ),
            };
            let mut stream = vec![Ok(ModelChunk::MessageStart {
                message_id: "message".into(),
            })];
            stream.extend(chunks.into_iter().map(Ok));
            stream.push(Ok(ModelChunk::MessageStop {
                message_id: "message".into(),
                reason,
            }));
            Ok(Box::pin(futures_util::stream::iter(stream)) as ModelStream)
        })
    }
}

fn write_mcp_json(home: &Path, url: &str) {
    std::fs::write(
        home.join("mcp.json"),
        json!({
            "mcpServers": {
                "docs": {
                    "type": "http",
                    "url": url
                }
            }
        })
        .to_string(),
    )
    .unwrap();
}

async fn start_server(
    ws: &TempWorkspace,
    model: Arc<ScriptedModel>,
    max_inline_text_bytes: usize,
) -> RunningServer {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    builder.startup_timeout(WAIT_TIMEOUT);
    defaults::install_local_execution(
        &mut builder,
        dim_agent_capabilities::model_provider::ModelProviderPlugin::new,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: ws.home().join("outputs"),
        },
        BranchToolConfig::default(),
    );
    defaults::mock_model_hosts_with_model(&mut builder, HistoryRenderer::default(), model);
    dim_app_server::permissions::rules::install(&mut builder);
    dim_app_server::permissions::session_grants::install(&mut builder);
    file_access::install(&mut builder);
    let models = AimuxModels::from_config(
        serde_json::from_value::<ModelConfigFile>(json!({
            "defaultModel": {"providerId": "local", "modelId": "scripted"},
            "providers": [{
                "id": "local",
                "kind": "openai-compatible",
                "baseUrl": "http://127.0.0.1:1/v1",
                "models": [{
                    "id": "scripted",
                    "contextWindow": 128000,
                    "maxOutputTokens": 4096,
                    "config": {"maxTokens": 64}
                }]
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let config = ServerConfig {
        target_home: Some(ws.home()),
        platform_home: Some(ws.home()),
        file_roots: vec![ws.project()],
        model_catalog: Some(Arc::new(models)),
        mcp_max_inline_text_bytes: max_inline_text_bytes,
        startup_timeout: WAIT_TIMEOUT,
        ..ServerConfig::default()
    };
    serve(builder, config).await.expect("start app server")
}

async fn create_ready_session(
    server: &RunningServer,
    ws: &TempWorkspace,
    permission_policy: PermissionPolicy,
) -> Session {
    let agent = server.agent().expect("agent host");
    let session = agent
        .create_session(
            SessionConfig {
                cwd: ws.project().to_string_lossy().into_owned(),
                tools: None,
                permission_policy,
                ..Default::default()
            },
            Default::default(),
        )
        .await
        .expect("create session");
    let mcp = session.session_service::<McpSession>().unwrap();
    tokio::time::timeout(WAIT_TIMEOUT, async {
        loop {
            if matches!(
                mcp.state().servers.get("docs"),
                Some(McpSourceState::Ready { .. })
            ) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("docs MCP server becomes ready");
    session
}

async fn run_turn(session: &Session, model: &ScriptedModel, steps: impl IntoIterator<Item = Step>) {
    model.enqueue(steps);
    session
        .submit("run".into(), InputMode::Queue, "main")
        .await
        .unwrap();
    tokio::time::timeout(WAIT_TIMEOUT, session.idle("main"))
        .await
        .expect("turn reaches idle")
        .unwrap();
}

async fn find_tool_result(session: &Session, call_id: &str) -> dim_agent_types::ToolResult {
    let events = chain_events(session, "main", ..).await.unwrap();
    events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ToolResult(data) => data
                .results
                .iter()
                .find(|entry| entry.call_id == call_id)
                .map(|entry| entry.result.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("tool result for call_id={call_id} not found"))
}

fn tool_result_texts(result: &dim_agent_types::ToolResult) -> Vec<String> {
    match &result.content {
        ToolContent::Text(text) => vec![text.clone()],
        ToolContent::Blocks(blocks) => blocks
            .iter()
            .filter_map(|block| match block {
                ToolContentBlock::Text { text } => Some(text.clone()),
                ToolContentBlock::Image { .. } => None,
            })
            .collect(),
    }
}

#[tokio::test]
async fn mcp_structured_content_avoids_duplication_and_preserves_fallback_and_distinct_payloads() {
    let ws = TempWorkspace::new("dedup");
    let payloads = Arc::new(MockMcpPayloads::new());
    let (url, mcp_stop, mcp_task) = start_mock_mcp(payloads).await;
    write_mcp_json(&ws.home(), &url);
    let model = Arc::new(ScriptedModel::default());
    let server = start_server(&ws, model.clone(), mcp::DEFAULT_MAX_INLINE_TEXT_BYTES).await;
    let session = create_ready_session(
        &server,
        &ws,
        PermissionPolicy {
            preset: PermissionPreset::FullAccess,
            ..Default::default()
        },
    )
    .await;

    run_turn(
        &session,
        &model,
        [
            Step::CallMcp {
                call_id: "call-dup-exact".into(),
                server_id: "docs".into(),
                tool: "dup_exact".into(),
            },
            Step::CallMcp {
                call_id: "call-dup-pretty".into(),
                server_id: "docs".into(),
                tool: "dup_reordered_pretty".into(),
            },
            Step::CallMcp {
                call_id: "call-empty".into(),
                server_id: "docs".into(),
                tool: "empty_content".into(),
            },
            Step::CallMcp {
                call_id: "call-distinct".into(),
                server_id: "docs".into(),
                tool: "distinct_content".into(),
            },
            Step::CallMcp {
                call_id: "call-subset".into(),
                server_id: "docs".into(),
                tool: "subset_json".into(),
            },
            Step::Finish,
        ],
    )
    .await;

    let dup_exact = find_tool_result(&session, "call-dup-exact").await;
    assert_eq!(
        tool_result_texts(&dup_exact),
        vec![r#"{"alpha":1,"beta":[2,3]}"#]
    );
    assert_eq!(
        dup_exact.structured_content,
        Some(
            json!({"alpha": 1, "beta": [2, 3]})
                .as_object()
                .unwrap()
                .clone()
        )
    );

    let dup_pretty = find_tool_result(&session, "call-dup-pretty").await;
    assert_eq!(
        tool_result_texts(&dup_pretty),
        vec!["{\n  \"beta\": [\n    2,\n    3\n  ],\n  \"alpha\": 1\n}\n"]
    );
    assert_eq!(
        dup_pretty.structured_content,
        Some(
            json!({"alpha": 1, "beta": [2, 3]})
                .as_object()
                .unwrap()
                .clone()
        )
    );

    let empty = find_tool_result(&session, "call-empty").await;
    assert_eq!(tool_result_texts(&empty), vec![r#"{"fallback":true}"#]);
    assert_eq!(
        empty.structured_content,
        Some(json!({"fallback": true}).as_object().unwrap().clone())
    );

    let distinct = find_tool_result(&session, "call-distinct").await;
    assert_eq!(
        tool_result_texts(&distinct),
        vec!["human summary", r#"{"cursor":"page-2"}"#]
    );
    assert_eq!(
        distinct.structured_content,
        Some(json!({"cursor": "page-2"}).as_object().unwrap().clone())
    );

    let subset = find_tool_result(&session, "call-subset").await;
    assert_eq!(
        tool_result_texts(&subset),
        vec![r#"{"alpha":1}"#, r#"{"alpha":1,"extra":2}"#]
    );

    let requests = model.requests();
    let final_request = requests.last().unwrap();
    let exact_sent = final_request
        .messages
        .iter()
        .find_map(|message| match &message.content {
            MessageContent::Parts(parts) => parts.iter().find_map(|part| match part {
                MessagePart::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } if tool_use_id == "call-dup-exact" => Some(content.clone()),
                _ => None,
            }),
            MessageContent::Text(_) => None,
        })
        .expect("model received call-dup-exact result");
    assert_eq!(
        exact_sent,
        ToolContent::Blocks(vec![ToolContentBlock::Text {
            text: r#"{"alpha":1,"beta":[2,3]}"#.into()
        }])
    );

    session.close().await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
    mcp_stop.cancel();
    mcp_task.await.unwrap();
}

#[tokio::test]
async fn oversized_mcp_text_offloads_to_session_file_and_reads_via_native_read() {
    let ws = TempWorkspace::new("default-offload");
    let payloads = Arc::new(MockMcpPayloads::new());
    let (url, mcp_stop, mcp_task) = start_mock_mcp(payloads.clone()).await;
    write_mcp_json(&ws.home(), &url);
    let model = Arc::new(ScriptedModel::default());
    let server = start_server(&ws, model.clone(), mcp::DEFAULT_MAX_INLINE_TEXT_BYTES).await;
    let session = create_ready_session(
        &server,
        &ws,
        PermissionPolicy {
            preset: PermissionPreset::WorkspaceWrite,
            allowed_tools: [
                "small_text",
                "large_text",
                "large_text_with_image",
                "large_json_dup",
            ]
            .into_iter()
            .map(|tool| dim_agent_capabilities::tool_registry::mcp_names::legacy("docs", tool))
            .collect(),
            ..Default::default()
        },
    )
    .await;

    run_turn(
        &session,
        &model,
        [
            Step::CallMcp {
                call_id: "call-small".into(),
                server_id: "docs".into(),
                tool: "small_text".into(),
            },
            Step::CallMcp {
                call_id: "call-large".into(),
                server_id: "docs".into(),
                tool: "large_text".into(),
            },
            Step::ReadBlobFromLastTool {
                call_id: "call-read-large-tail".into(),
                offset: Some(795),
                limit: Some(10),
            },
            Step::CallMcp {
                call_id: "call-large-image".into(),
                server_id: "docs".into(),
                tool: "large_text_with_image".into(),
            },
            Step::CallMcp {
                call_id: "call-large-json-dup".into(),
                server_id: "docs".into(),
                tool: "large_json_dup".into(),
            },
            Step::ReadBlobFromLastTool {
                call_id: "call-read-large-json".into(),
                offset: Some(1),
                limit: Some(2000),
            },
            Step::Finish,
        ],
    )
    .await;

    let small = find_tool_result(&session, "call-small").await;
    assert_eq!(tool_result_texts(&small), vec!["small-mcp-payload"]);

    let large = find_tool_result(&session, "call-large").await;
    let large_texts = tool_result_texts(&large);
    assert_eq!(large_texts.len(), 1);
    let large_inline = &large_texts[0];
    assert!(
        large_inline.len() < 4096,
        "inline summary must stay bounded: {}",
        large_inline.len()
    );
    assert!(large_inline.contains("MCP-LINE-0001:"));
    assert!(!large_inline.contains("MCP-LINE-0800:"));
    let blob_ref = extract_blob_ref(large_inline);
    assert!(blob_ref.ends_with("/mcp-large_text.txt"), "{blob_ref}");

    let read_tail = find_tool_result(&session, "call-read-large-tail").await;
    assert_ne!(read_tail.is_error, Some(true), "{read_tail:?}");
    let read_tail_text = tool_result_texts(&read_tail).join("\n");
    assert!(
        read_tail_text.contains("MCP-LINE-0795:"),
        "{read_tail_text}"
    );
    assert!(
        read_tail_text.contains("MCP-LINE-0800:"),
        "{read_tail_text}"
    );
    assert!(
        !read_tail_text.contains("MCP-LINE-0001:"),
        "{read_tail_text}"
    );

    let large_image = find_tool_result(&session, "call-large-image").await;
    let ToolContent::Blocks(image_blocks) = &large_image.content else {
        panic!("expected block content for large_text_with_image");
    };
    assert_eq!(image_blocks.len(), 2, "{image_blocks:?}");
    assert!(matches!(
        &image_blocks[0],
        ToolContentBlock::Text { text }
            if text.contains("blob:session-files/") && text.len() < 4096
    ));
    assert!(matches!(
        &image_blocks[1],
        ToolContentBlock::Image { source }
            if source.source_type == ImageSourceType::File && source.file_id.is_some()
    ));

    let large_json = find_tool_result(&session, "call-large-json-dup").await;
    let large_json_texts = tool_result_texts(&large_json);
    assert_eq!(large_json_texts.len(), 1);
    assert!(large_json_texts[0].contains("blob:session-files/"));
    assert!(
        large_json_texts[0].contains(&format!("({} bytes)", payloads.large_json_text.len())),
        "equivalent structuredContent must not double the offloaded byte count: {}",
        large_json_texts[0]
    );
    let read_json = find_tool_result(&session, "call-read-large-json").await;
    assert_ne!(read_json.is_error, Some(true), "{read_json:?}");
    let read_json_text = tool_result_texts(&read_json).join("\n");
    assert!(
        read_json_text.contains("record-0001-payload"),
        "{read_json_text}"
    );

    session.close().await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
    mcp_stop.cancel();
    mcp_task.await.unwrap();
}

#[tokio::test]
async fn custom_mcp_max_inline_text_bytes_applies_and_validates_config() {
    let ws = TempWorkspace::new("custom-limit");
    let payloads = Arc::new(MockMcpPayloads::new());
    let (url, mcp_stop, mcp_task) = start_mock_mcp(payloads).await;
    write_mcp_json(&ws.home(), &url);
    let model = Arc::new(ScriptedModel::default());
    let server = start_server(&ws, model.clone(), 256).await;
    let session = create_ready_session(
        &server,
        &ws,
        PermissionPolicy {
            preset: PermissionPreset::FullAccess,
            ..Default::default()
        },
    )
    .await;

    let binding_id = uuid::Uuid::new_v4();
    let methods = session.session_service::<SessionMethods>().unwrap();
    SessionMethods::call(
        &methods,
        "session.mcp_temporary.attach".into(),
        json!({
            "sessionId": session.id(),
            "bindingId": binding_id,
            "servers": {
                "temp": {
                    "type": "http",
                    "url": url
                }
            }
        }),
        None,
        CancellationToken::new(),
        |_| {},
    )
    .unwrap()
    .reply
    .await
    .unwrap()
    .expect("attach temporary MCP");
    let temp_server_id = format!("temporary:{binding_id}:temp");

    run_turn(
        &session,
        &model,
        [
            Step::CallMcp {
                call_id: "call-configured-medium".into(),
                server_id: "docs".into(),
                tool: "medium_text".into(),
            },
            Step::ReadBlobFromLastTool {
                call_id: "call-read-configured-medium".into(),
                offset: Some(1),
                limit: Some(50),
            },
            Step::CallMcp {
                call_id: "call-temp-medium".into(),
                server_id: temp_server_id,
                tool: "medium_text".into(),
            },
            Step::ReadBlobFromLastTool {
                call_id: "call-read-temp-medium".into(),
                offset: Some(1),
                limit: Some(50),
            },
            Step::CallMcp {
                call_id: "call-multi-block".into(),
                server_id: "docs".into(),
                tool: "multi_block_medium".into(),
            },
            Step::ReadBlobFromLastTool {
                call_id: "call-read-multi-block".into(),
                offset: Some(1),
                limit: Some(10),
            },
            Step::CallMcp {
                call_id: "call-interleaved-low".into(),
                server_id: "docs".into(),
                tool: "interleaved_medium".into(),
            },
            Step::ReadToolBlob {
                call_id: "call-read-interleaved-first".into(),
                from_call_id: "call-interleaved-low".into(),
                blob_index: 0,
                offset: Some(1),
                limit: Some(15),
            },
            Step::ReadToolBlob {
                call_id: "call-read-interleaved-second".into(),
                from_call_id: "call-interleaved-low".into(),
                blob_index: 0,
                offset: Some(16),
                limit: Some(6),
            },
            Step::CallMcp {
                call_id: "call-large-error".into(),
                server_id: "docs".into(),
                tool: "large_error".into(),
            },
            Step::Finish,
        ],
    )
    .await;

    let requests = model.requests();
    for call_id in [
        "call-configured-medium",
        "call-temp-medium",
        "call-multi-block",
        "call-interleaved-low",
        "call-large-error",
    ] {
        let visible_bytes = model_visible_tool_text_bytes(&requests, call_id);
        assert!(
            visible_bytes <= 256,
            "model-visible text for {call_id} must stay within 256-byte cap, got {visible_bytes}"
        );
    }

    for (mcp_call_id, read_call_id) in [
        ("call-configured-medium", "call-read-configured-medium"),
        ("call-temp-medium", "call-read-temp-medium"),
    ] {
        let mcp_result = find_tool_result(&session, mcp_call_id).await;
        let inline = tool_result_texts(&mcp_result).join("\n");
        assert!(
            inline.contains("blob:session-files/")
                && inline.contains("Preview:")
                && inline.contains("MEDIUM-LINE-01:"),
            "{inline}"
        );
        let read_result = find_tool_result(&session, read_call_id).await;
        assert_ne!(read_result.is_error, Some(true), "{read_result:?}");
        let read_text = tool_result_texts(&read_result).join("\n");
        assert!(read_text.contains("MEDIUM-LINE-01:"), "{read_text}");
        assert!(read_text.contains("MEDIUM-LINE-15:"), "{read_text}");
    }

    let multi_block = find_tool_result(&session, "call-multi-block").await;
    let multi_inline = tool_result_texts(&multi_block).join("\n");
    assert!(
        multi_inline.contains("blob:session-files/"),
        "{multi_inline}"
    );
    let read_multi = find_tool_result(&session, "call-read-multi-block").await;
    assert_ne!(read_multi.is_error, Some(true), "{read_multi:?}");
    let read_multi_text = tool_result_texts(&read_multi).join("\n");
    assert!(read_multi_text.contains("BLOCK-ONE-"), "{read_multi_text}");
    assert!(read_multi_text.contains("BLOCK-TWO-"), "{read_multi_text}");

    let interleaved = find_tool_result(&session, "call-interleaved-low").await;
    let ToolContent::Blocks(interleaved_blocks) = &interleaved.content else {
        panic!("expected block content for interleaved_medium");
    };
    assert_eq!(interleaved_blocks.len(), 3, "{interleaved_blocks:?}");
    assert!(matches!(
        &interleaved_blocks[0],
        ToolContentBlock::Text { text }
            if text.contains("blob:session-files/") && text.contains("lines 1-15")
    ));
    assert!(matches!(
        &interleaved_blocks[1],
        ToolContentBlock::Image { source }
            if source.source_type == ImageSourceType::File && source.file_id.is_some()
    ));
    assert!(matches!(
        &interleaved_blocks[2],
        ToolContentBlock::Text { text } if text.contains("lines 16-21")
    ));
    let read_first = find_tool_result(&session, "call-read-interleaved-first").await;
    let read_first_text = tool_result_texts(&read_first).join("\n");
    assert!(
        read_first_text.contains("MEDIUM-LINE-15:")
            && !read_first_text.contains("SECOND-IMG-TEXT-"),
        "{read_first_text}"
    );
    let read_second = find_tool_result(&session, "call-read-interleaved-second").await;
    let read_second_text = tool_result_texts(&read_second).join("\n");
    assert!(
        read_second_text.contains("SECOND-IMG-TEXT-01:")
            && read_second_text.contains("SECOND-IMG-TEXT-06:")
            && !read_second_text.contains("MEDIUM-LINE-"),
        "{read_second_text}"
    );

    let large_error = find_tool_result(&session, "call-large-error").await;
    assert_eq!(large_error.is_error, Some(true));
    let error_inline = tool_result_texts(&large_error).join("\n");
    assert!(
        error_inline.contains("blob:session-files/") && error_inline.contains("ERROR-DETAIL:"),
        "{error_inline}"
    );

    session.close().await.unwrap();
    server.shutdown();
    server.join().await.unwrap();

    let tiny_ws = TempWorkspace::new("tiny-limit");
    write_mcp_json(&tiny_ws.home(), &url);
    let tiny_model = Arc::new(ScriptedModel::default());
    let tiny_server = start_server(&tiny_ws, tiny_model.clone(), 64).await;
    let tiny_session = create_ready_session(
        &tiny_server,
        &tiny_ws,
        PermissionPolicy {
            preset: PermissionPreset::FullAccess,
            ..Default::default()
        },
    )
    .await;
    run_turn(
        &tiny_session,
        &tiny_model,
        [
            Step::CallMcp {
                call_id: "call-tiny-limit".into(),
                server_id: "docs".into(),
                tool: "medium_text".into(),
            },
            Step::Finish,
        ],
    )
    .await;
    let tiny_result = find_tool_result(&tiny_session, "call-tiny-limit").await;
    let tiny_inline = tool_result_texts(&tiny_result).join("\n");
    assert!(
        tiny_inline.contains("blob:session-files/") && !tiny_inline.contains("Preview:"),
        "below minimal pointer size, keep intact blob ref without preview: {tiny_inline}"
    );
    tiny_session.close().await.unwrap();
    tiny_server.shutdown();
    tiny_server.join().await.unwrap();

    mcp_stop.cancel();
    mcp_task.await.unwrap();

    let bad_builder = AgentBuilder::new(AgentConfig::default());
    let bad_config = ServerConfig {
        mcp_max_inline_text_bytes: 0,
        ..ServerConfig::default()
    };
    let rejected = serve(bad_builder, bad_config).await;
    assert!(
        matches!(
            rejected,
            Err(ServerError::Configuration(ref message))
                if message.contains("mcp_max_inline_text_bytes")
        ),
        "zero mcp_max_inline_text_bytes must fail configuration validation"
    );

    let help = std::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .arg("--help")
        .output()
        .expect("run dim-app-server --help");
    assert!(help.status.success());
    let help_stdout = String::from_utf8_lossy(&help.stdout);
    assert!(
        help_stdout.contains("--mcp-max-inline-text-bytes"),
        "{help_stdout}"
    );

    let zero_flag = std::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"))
        .args(["--mock-model", "--mcp-max-inline-text-bytes", "0"])
        .output()
        .expect("run dim-app-server with zero flag");
    assert!(!zero_flag.status.success());
}

#[tokio::test]
async fn interleaved_mcp_text_and_images_preserve_block_order_and_ranges() {
    let ws = TempWorkspace::new("interleaved-order");
    let payloads = Arc::new(MockMcpPayloads::new());
    let (url, mcp_stop, mcp_task) = start_mock_mcp(payloads).await;
    write_mcp_json(&ws.home(), &url);
    let model = Arc::new(ScriptedModel::default());
    let server = start_server(&ws, model.clone(), mcp::DEFAULT_MAX_INLINE_TEXT_BYTES).await;
    let session = create_ready_session(
        &server,
        &ws,
        PermissionPolicy {
            preset: PermissionPreset::FullAccess,
            ..Default::default()
        },
    )
    .await;

    run_turn(
        &session,
        &model,
        [
            Step::CallMcp {
                call_id: "call-caption-image-large".into(),
                server_id: "docs".into(),
                tool: "caption_image_large".into(),
            },
            Step::ReadBlobFromLastTool {
                call_id: "call-read-caption-tail".into(),
                offset: Some(795),
                limit: Some(10),
            },
            Step::CallMcp {
                call_id: "call-interleaved-large".into(),
                server_id: "docs".into(),
                tool: "interleaved_large".into(),
            },
            Step::ReadToolBlob {
                call_id: "call-read-block-a-tail".into(),
                from_call_id: "call-interleaved-large".into(),
                blob_index: 0,
                offset: Some(798),
                limit: Some(3),
            },
            Step::ReadToolBlob {
                call_id: "call-read-block-b-tail".into(),
                from_call_id: "call-interleaved-large".into(),
                blob_index: 0,
                offset: Some(1498),
                limit: Some(3),
            },
            Step::Finish,
        ],
    )
    .await;

    let caption_result = find_tool_result(&session, "call-caption-image-large").await;
    let ToolContent::Blocks(caption_blocks) = &caption_result.content else {
        panic!("expected blocks for caption_image_large");
    };
    assert_eq!(caption_blocks.len(), 3, "{caption_blocks:?}");
    assert_eq!(
        caption_blocks[0],
        ToolContentBlock::Text {
            text: "Figure 1: login page".into()
        }
    );
    assert!(matches!(
        &caption_blocks[1],
        ToolContentBlock::Image { source }
            if source.source_type == ImageSourceType::File && source.file_id.is_some()
    ));
    assert!(matches!(
        &caption_blocks[2],
        ToolContentBlock::Text { text }
            if text.contains("blob:session-files/")
                && text.contains("MCP-LINE-0001:")
                && text.len() < 4096
    ));
    let read_caption_tail = find_tool_result(&session, "call-read-caption-tail").await;
    assert!(
        tool_result_texts(&read_caption_tail)
            .join("\n")
            .contains("MCP-LINE-0800:")
    );

    let interleaved = find_tool_result(&session, "call-interleaved-large").await;
    let ToolContent::Blocks(blocks) = &interleaved.content else {
        panic!("expected blocks for interleaved_large");
    };
    assert_eq!(blocks.len(), 3, "{blocks:?}");
    assert!(matches!(
        &blocks[0],
        ToolContentBlock::Text { text }
            if text.contains("blob:session-files/")
                && text.contains("lines 1-800")
                && text.contains("MCP-LINE-0001:")
                && !text.contains("AFTER-IMG-")
    ));
    assert!(matches!(
        &blocks[1],
        ToolContentBlock::Image { source }
            if source.source_type == ImageSourceType::File && source.file_id.is_some()
    ));
    assert!(matches!(
        &blocks[2],
        ToolContentBlock::Text { text }
            if text.contains("lines 801-1500")
                && text.contains("AFTER-IMG-0001:")
                && !text.contains("MCP-LINE-")
    ));

    let block_a_tail =
        tool_result_texts(&find_tool_result(&session, "call-read-block-a-tail").await).join("\n");
    assert!(
        block_a_tail.contains("MCP-LINE-0800:") && !block_a_tail.contains("AFTER-IMG-"),
        "{block_a_tail}"
    );
    let block_b_tail =
        tool_result_texts(&find_tool_result(&session, "call-read-block-b-tail").await).join("\n");
    assert!(
        block_b_tail.contains("AFTER-IMG-0700:") && !block_b_tail.contains("MCP-LINE-"),
        "{block_b_tail}"
    );

    session.close().await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
    mcp_stop.cancel();
    mcp_task.await.unwrap();
}

#[tokio::test]
async fn multi_mib_mcp_text_offloads_losslessly_with_readable_tail_cursor() {
    let ws = TempWorkspace::new("multi-mib");
    let payloads = Arc::new(MockMcpPayloads::new());
    let (url, mcp_stop, mcp_task) = start_mock_mcp(payloads).await;
    write_mcp_json(&ws.home(), &url);
    let model = Arc::new(ScriptedModel::default());
    let server = start_server(&ws, model.clone(), mcp::DEFAULT_MAX_INLINE_TEXT_BYTES).await;
    let session = create_ready_session(
        &server,
        &ws,
        PermissionPolicy {
            preset: PermissionPreset::FullAccess,
            ..Default::default()
        },
    )
    .await;

    let expected_lines = build_multi_mib_text().lines().count() as u64;
    run_turn(
        &session,
        &model,
        [
            Step::CallMcp {
                call_id: "call-multi-mib".into(),
                server_id: "docs".into(),
                tool: "multi_mib_dump".into(),
            },
            Step::ReadToolBlob {
                call_id: "call-read-head".into(),
                from_call_id: "call-multi-mib".into(),
                blob_index: 0,
                offset: Some(1),
                limit: Some(5),
            },
            Step::ReadToolBlob {
                call_id: "call-read-tail".into(),
                from_call_id: "call-multi-mib".into(),
                blob_index: 0,
                offset: Some(expected_lines - 2),
                limit: Some(5),
            },
            Step::Finish,
        ],
    )
    .await;

    let over = find_tool_result(&session, "call-multi-mib").await;
    assert_ne!(over.is_error, Some(true), "{over:?}");
    let inline = tool_result_texts(&over).join("\n");
    assert!(
        inline.len() < 4096,
        "inline summary too large: {}",
        inline.len()
    );
    assert!(
        inline.contains("blob:session-files/") && !inline.contains("truncated"),
        "{inline}"
    );
    let refs = extract_blob_refs(&inline);
    assert_eq!(refs.len(), 1, "{inline}");
    assert!(refs[0].ends_with("/mcp-multi_mib_dump.txt"), "{refs:?}");

    let head = find_tool_result(&session, "call-read-head").await;
    assert_ne!(head.is_error, Some(true), "{head:?}");
    let head_text = tool_result_texts(&head).join("\n");
    assert!(
        head_text.contains("FIRST-RECORD: start-of-multi-mib-dump"),
        "{head_text}"
    );

    let tail = find_tool_result(&session, "call-read-tail").await;
    assert_ne!(tail.is_error, Some(true), "{tail:?}");
    let tail_text = tool_result_texts(&tail).join("\n");
    assert!(
        tail_text.contains("FINAL-CURSOR: page-999-complete"),
        "{tail_text}"
    );

    session.close().await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
    mcp_stop.cancel();
    mcp_task.await.unwrap();
}

enum PutBehavior {
    FailStorage(String),
    WaitForCancel(Arc<Notify>),
}

struct FaultySessionFiles {
    behavior: Mutex<PutBehavior>,
}

impl SessionFilesService for FaultySessionFiles {
    fn put(
        &self,
        _: String,
        _: String,
        _: Vec<u8>,
        cancel: CancellationToken,
    ) -> Pin<
        Box<
            dyn Future<Output = std::result::Result<StoredSessionFile, SessionFileError>>
                + Send
                + '_,
        >,
    > {
        let mode = match &*self.behavior.lock().unwrap() {
            PutBehavior::FailStorage(message) => PutBehavior::FailStorage(message.clone()),
            PutBehavior::WaitForCancel(notify) => PutBehavior::WaitForCancel(notify.clone()),
        };
        Box::pin(async move {
            match mode {
                PutBehavior::FailStorage(message) => Err(SessionFileError {
                    code: SessionFileErrorCode::Storage,
                    message,
                }),
                PutBehavior::WaitForCancel(notify) => {
                    notify.notify_one();
                    cancel.cancelled().await;
                    Err(SessionFileError {
                        code: SessionFileErrorCode::Cancelled,
                        message: "Session file put was cancelled".into(),
                    })
                }
            }
        })
    }

    fn register(
        &self,
        _: String,
        _: PathBuf,
    ) -> Pin<Box<dyn Future<Output = std::result::Result<(), SessionFileError>> + Send + '_>> {
        Box::pin(async { Ok(()) })
    }

    fn owns(
        &self,
        _: String,
        _: PathBuf,
    ) -> Pin<Box<dyn Future<Output = std::result::Result<bool, SessionFileError>> + Send + '_>>
    {
        Box::pin(async { Ok(false) })
    }

    fn owned_paths(
        &self,
        _: String,
    ) -> Pin<
        Box<dyn Future<Output = std::result::Result<Vec<PathBuf>, SessionFileError>> + Send + '_>,
    > {
        Box::pin(async { Ok(Vec::new()) })
    }
}

#[tokio::test]
async fn mcp_offload_storage_failure_preserves_write_outcome_and_cancellation() {
    let ws = TempWorkspace::new("storage-failure");
    let payloads = Arc::new(MockMcpPayloads::new());
    let (url, mcp_stop, mcp_task) = start_mock_mcp(payloads.clone()).await;
    write_mcp_json(&ws.home(), &url);

    let faulty = Arc::new(FaultySessionFiles {
        behavior: Mutex::new(PutBehavior::FailStorage("disk full".into())),
    });
    let model = Arc::new(ScriptedModel::default());
    let mut builder = AgentBuilder::new(AgentConfig::default());
    builder.startup_timeout(WAIT_TIMEOUT);
    defaults::install_headless(&mut builder, model.clone(), Arc::new(MockTools));
    mcp::install(&mut builder);
    builder.plugin(|names| {
        Ok(Box::new(
            dim_app_server::methods::ManagementMethodsPlugin::new(names)?,
        ))
    });
    builder.plugin(|names| Ok(Box::new(McpPublication::new(names)?)));
    let file_storage = FileStoragePlugin::new(vec![ws.home()]);
    builder.plugin(move |_| Ok(Box::new(file_storage.clone())));
    let settings = {
        let catalog = dim_app_server::catalog();
        let build = Build::default();
        SettingsPlugin::new(&Names::copy(&catalog, &build), 0, vec![]).unwrap()
    };
    builder.plugin(move |_| Ok(Box::new(settings.clone())));
    builder.plugin(|names| {
        Ok(Box::new(
            McpPlugin::new(names, 0)?
                .with_max_inline_text_bytes(mcp::DEFAULT_MAX_INLINE_TEXT_BYTES),
        ))
    });
    let files_handle = Arc::new(SessionFiles::new(faulty.clone()));
    let agent = MinimalHost::start_with(&builder, move |root, _| {
        root.provide(CredentialVariables::new(Arc::new(BTreeSet::new)))
            .map_err(|error| AgentError::Build(error.to_string()))?;
        root.provide_as::<SessionFiles>(files_handle.clone())
            .map_err(|error| AgentError::Build(error.to_string()))?;
        Ok(())
    })
    .await
    .unwrap();

    let session = agent
        .create_session(
            SessionConfig {
                cwd: ws.project().to_string_lossy().into_owned(),
                tools: Some(vec![]),
                permission_policy: PermissionPolicy {
                    preset: PermissionPreset::FullAccess,
                    ..Default::default()
                },
                ..Default::default()
            },
            Default::default(),
        )
        .await
        .unwrap();
    let mcp_session = session.session_service::<McpSession>().unwrap();
    tokio::time::timeout(WAIT_TIMEOUT, async {
        loop {
            if matches!(
                mcp_session.state().servers.get("docs"),
                Some(McpSourceState::Ready { .. })
            ) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("docs MCP server becomes ready");

    run_turn(
        &session,
        &model,
        [
            Step::CallMcp {
                call_id: "call-write-storage-fail".into(),
                server_id: "docs".into(),
                tool: "write_record".into(),
            },
            Step::Finish,
        ],
    )
    .await;

    assert_eq!(payloads.write_calls.load(Ordering::SeqCst), 1);
    let write_result = find_tool_result(&session, "call-write-storage-fail").await;
    assert_ne!(
        write_result.is_error,
        Some(true),
        "storage failure must not turn an upstream write success into a tool error: {write_result:?}"
    );
    let inline = tool_result_texts(&write_result).join("\n");
    assert!(
        inline.len() < 4096,
        "storage failure fallback must remain bounded: {}",
        inline.len()
    );
    assert!(
        inline.contains("MCP tool succeeded")
            && inline.contains("offload failed")
            && inline.contains("disk full")
            && inline.contains("RECORD-CREATED-ID-42"),
        "{inline}"
    );
    assert!(
        !inline.contains("blob:session-files/"),
        "storage failure must never advertise a nonexistent blob ref: {inline}"
    );
    let visible_bytes = model_visible_tool_text_bytes(&model.requests(), "call-write-storage-fail");
    assert!(visible_bytes <= mcp::DEFAULT_MAX_INLINE_TEXT_BYTES);

    let put_started = Arc::new(Notify::new());
    *faulty.behavior.lock().unwrap() = PutBehavior::WaitForCancel(put_started.clone());
    model.enqueue([
        Step::CallMcp {
            call_id: "call-write-cancel".into(),
            server_id: "docs".into(),
            tool: "write_record".into(),
        },
        Step::Finish,
    ]);
    session
        .submit("cancel during offload".into(), InputMode::Queue, "main")
        .await
        .unwrap();
    tokio::time::timeout(WAIT_TIMEOUT, put_started.notified())
        .await
        .expect("offload put starts");
    session.interrupt("main", "user cancelled".into()).unwrap();
    tokio::time::timeout(WAIT_TIMEOUT, session.idle("main"))
        .await
        .expect("cancelled turn reaches idle")
        .unwrap();

    let events = chain_events(&session, "main", ..).await.unwrap();
    let last_end = events
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::TurnEnd(data) => Some(&data.outcome),
            _ => None,
        })
        .expect("TurnEnd event recorded");
    assert!(
        matches!(last_end, TurnOutcome::Cancelled { .. }),
        "invocation cancellation during offload must stay cancelled: {last_end:?}"
    );

    session.close().await.unwrap();
    agent.close().await.unwrap();
    mcp_stop.cancel();
    mcp_task.await.unwrap();
}

#[tokio::test]
async fn dense_interleaved_mcp_captions_stay_bounded_with_readable_index() {
    let ws = TempWorkspace::new("dense-interleaved");
    let payloads = Arc::new(MockMcpPayloads::new());
    let (url, mcp_stop, mcp_task) = start_mock_mcp(payloads).await;
    write_mcp_json(&ws.home(), &url);
    let model = Arc::new(ScriptedModel::default());
    let server = start_server(&ws, model.clone(), 256).await;
    let session = create_ready_session(
        &server,
        &ws,
        PermissionPolicy {
            preset: PermissionPreset::FullAccess,
            ..Default::default()
        },
    )
    .await;

    run_turn(
        &session,
        &model,
        [
            Step::CallMcp {
                call_id: "call-dense".into(),
                server_id: "docs".into(),
                tool: "dense_interleaved".into(),
            },
            Step::ReadToolBlob {
                call_id: "call-read-dense-index".into(),
                from_call_id: "call-dense".into(),
                blob_index: 0,
                offset: Some(1),
                limit: Some(21),
            },
            Step::ReadToolBlob {
                call_id: "call-read-caption-10".into(),
                from_call_id: "call-dense".into(),
                blob_index: 0,
                offset: Some(31),
                limit: Some(1),
            },
            Step::Finish,
        ],
    )
    .await;

    let visible_bytes = model_visible_tool_text_bytes(&model.requests(), "call-dense");
    assert!(
        visible_bytes <= 256,
        "dense interleaved captions must stay within 256-byte cap, got {visible_bytes}"
    );
    let dense = find_tool_result(&session, "call-dense").await;
    let ToolContent::Blocks(blocks) = &dense.content else {
        panic!("expected blocks for dense_interleaved");
    };
    assert_eq!(blocks.len(), 11, "1 compact summary + 10 images");
    assert!(matches!(
        &blocks[0],
        ToolContentBlock::Text { text }
            if text.contains("blob:session-files/")
                && text.contains("10 texts, 10 images")
                && text.contains("index lines 1-21")
    ));
    for block in &blocks[1..] {
        assert!(matches!(
            block,
            ToolContentBlock::Image { source }
                if source.source_type == ImageSourceType::File && source.file_id.is_some()
        ));
    }

    let index_text =
        tool_result_texts(&find_tool_result(&session, "call-read-dense-index").await).join("\n");
    assert!(
        index_text.contains("[mcp-offload-index]")
            && index_text.contains("block 1 text (32 bytes): line 22")
            && index_text.contains("block 2 image#1")
            && index_text.contains("block 19 text (32 bytes): line 31")
            && index_text.contains("block 20 image#10"),
        "{index_text}"
    );
    let caption10 =
        tool_result_texts(&find_tool_result(&session, "call-read-caption-10").await).join("\n");
    assert!(
        caption10.contains("CAPTION-10: dense-image-caption!"),
        "{caption10}"
    );

    session.close().await.unwrap();
    server.shutdown();
    server.join().await.unwrap();

    let tiny_ws = TempWorkspace::new("dense-tiny");
    write_mcp_json(&tiny_ws.home(), &url);
    let tiny_model = Arc::new(ScriptedModel::default());
    let tiny_server = start_server(&tiny_ws, tiny_model.clone(), 64).await;
    let tiny_session = create_ready_session(
        &tiny_server,
        &tiny_ws,
        PermissionPolicy {
            preset: PermissionPreset::FullAccess,
            ..Default::default()
        },
    )
    .await;
    run_turn(
        &tiny_session,
        &tiny_model,
        [
            Step::CallMcp {
                call_id: "call-dense-tiny".into(),
                server_id: "docs".into(),
                tool: "dense_interleaved".into(),
            },
            Step::Finish,
        ],
    )
    .await;
    let tiny_dense = find_tool_result(&tiny_session, "call-dense-tiny").await;
    let ToolContent::Blocks(tiny_blocks) = &tiny_dense.content else {
        panic!("expected blocks");
    };
    assert_eq!(tiny_blocks.len(), 11);
    let ToolContentBlock::Text { text: tiny_summary } = &tiny_blocks[0] else {
        panic!("expected single minimal pointer block");
    };
    assert!(
        tiny_summary.contains("blob:session-files/")
            && !tiny_summary.contains("Preview:")
            && tiny_summary.len() < 220,
        "below minimal pointer floor, emit one intact pointer without multiplying: {tiny_summary}"
    );
    tiny_session.close().await.unwrap();
    tiny_server.shutdown();
    tiny_server.join().await.unwrap();

    mcp_stop.cancel();
    mcp_task.await.unwrap();
}

#[tokio::test]
async fn large_single_line_json_recovers_final_cursor_via_readonly_read() {
    let ws = TempWorkspace::new("single-line-json");
    let payloads = Arc::new(MockMcpPayloads::new());
    let (url, mcp_stop, mcp_task) = start_mock_mcp(payloads).await;
    write_mcp_json(&ws.home(), &url);
    let model = Arc::new(ScriptedModel::default());
    let server = start_server(&ws, model.clone(), mcp::DEFAULT_MAX_INLINE_TEXT_BYTES).await;
    let session = create_ready_session(
        &server,
        &ws,
        PermissionPolicy {
            preset: PermissionPreset::ReadOnly,
            allowed_tools: [dim_agent_capabilities::tool_registry::mcp_names::legacy(
                "docs",
                "single_line_json",
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        },
    )
    .await;

    let raw_len = build_large_single_line_json().len();
    let wrapped_lines = raw_len.div_ceil(8 * 1024) as u64;
    let final_line = 2 + wrapped_lines;
    run_turn(
        &session,
        &model,
        [
            Step::CallMcp {
                call_id: "call-single-line".into(),
                server_id: "docs".into(),
                tool: "single_line_json".into(),
            },
            Step::ReadToolBlob {
                call_id: "call-read-wrap-index".into(),
                from_call_id: "call-single-line".into(),
                blob_index: 0,
                offset: Some(1),
                limit: Some(2),
            },
            Step::ReadToolBlob {
                call_id: "call-read-final-cursor".into(),
                from_call_id: "call-single-line".into(),
                blob_index: 0,
                offset: Some(final_line - 1),
                limit: Some(2),
            },
            Step::Finish,
        ],
    )
    .await;

    let visible_bytes = model_visible_tool_text_bytes(&model.requests(), "call-single-line");
    assert!(
        visible_bytes < 4096,
        "single-line JSON inline summary must stay bounded: {visible_bytes}"
    );
    let offloaded = find_tool_result(&session, "call-single-line").await;
    let inline = tool_result_texts(&offloaded).join("\n");
    assert!(
        inline.contains("blob:session-files/")
            && inline.contains("wrapped")
            && inline.contains("index lines 1-2"),
        "{inline}"
    );

    let index_text =
        tool_result_texts(&find_tool_result(&session, "call-read-wrap-index").await).join("\n");
    assert!(
        index_text.contains("[mcp-offload-index]")
            && index_text.contains(&format!("wrapped lines 3-{final_line}"))
            && index_text.contains("join without newline"),
        "{index_text}"
    );

    let tail = find_tool_result(&session, "call-read-final-cursor").await;
    assert_ne!(tail.is_error, Some(true), "{tail:?}");
    let tail_text = tool_result_texts(&tail).join("\n");
    assert!(
        tail_text.contains("\"cursor\":\"page-999-single-line-end\"}")
            && !tail_text.contains("exceeds the safe read budget"),
        "{tail_text}"
    );

    session.close().await.unwrap();
    server.shutdown();
    server.join().await.unwrap();
    mcp_stop.cancel();
    mcp_task.await.unwrap();
}
