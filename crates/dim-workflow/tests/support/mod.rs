#![allow(
    dead_code,
    reason = "a shared fixture: each test binary uses a different part"
)]

use dim_agent_capabilities::{defaults, history::HistoryRenderer, host::*};
use dim_agent_runtime::{AgentBuilder, AgentConfig};
use dim_agent_types::*;
use dim_app_server::{RunningServer, ServerConfig, serve};
use dim_client::{Client, ConnectionConfig, Server};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub struct Script {
    held: Mutex<Option<String>>,
    answers: Mutex<Vec<(String, String)>>,
    release: tokio::sync::Notify,
    batches: Mutex<std::collections::VecDeque<Vec<ToolCall>>>,
    requests: Mutex<Vec<Arc<ModelRequest>>>,
}

impl Script {
    pub fn hold(&self, marker: &str) {
        *self.held.lock().unwrap() = Some(marker.to_owned());
    }

    pub fn release(&self) {
        *self.held.lock().unwrap() = None;
        self.release.notify_waiters();
    }

    pub fn answer(&self, marker: &str, text: &str) {
        self.answers
            .lock()
            .unwrap()
            .push((marker.to_owned(), text.to_owned()));
    }

    pub fn push(&self, calls: Vec<ToolCall>) {
        self.batches.lock().unwrap().push_back(calls);
    }

    pub fn texts(&self) -> String {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|request| format!("{request:?}"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn tool_result(&self, id: &str) -> Option<(String, bool)> {
        self.requests.lock().unwrap().iter().find_map(|request| {
            request.messages.iter().find_map(|message| {
                let MessageContent::Parts(parts) = &message.content else {
                    return None;
                };
                parts.iter().find_map(|part| match part {
                    MessagePart::ToolResult {
                        tool_use_id,
                        content: ToolContent::Text(text),
                        is_error,
                        ..
                    } if tool_use_id == id => Some((text.clone(), is_error == &Some(true))),
                    _ => None,
                })
            })
        })
    }
}

pub fn script() -> Arc<Script> {
    Arc::new(Script::default())
}

impl ModelDriver for Script {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        Box::pin(async move {
            let rendered = format!("{request:?}");
            self.requests.lock().unwrap().push(request);
            loop {
                let released = self.release.notified();
                let held = self
                    .held
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_some_and(|marker| rendered.contains(marker.as_str()));
                if !held {
                    break;
                }
                tokio::select! {
                    _ = released => {}
                    _ = cancel.cancelled() => break,
                }
            }
            let id = "m1".to_string();
            let mut chunks = vec![Ok(ModelChunk::MessageStart {
                message_id: id.clone(),
            })];
            let reason = match self.batches.lock().unwrap().pop_front() {
                Some(calls) => {
                    for call in calls {
                        chunks.push(Ok(ModelChunk::ToolStart {
                            id: call.id.clone(),
                            name: call.name.clone(),
                        }));
                        chunks.push(Ok(ModelChunk::ToolUse(call)));
                    }
                    ModelStopReason::ToolUse
                }
                None => {
                    let text = self
                        .answers
                        .lock()
                        .unwrap()
                        .iter()
                        .find(|(marker, _)| rendered.contains(marker.as_str()))
                        .map(|(_, text)| text.clone())
                        .unwrap_or_else(|| "done".into());
                    chunks.push(Ok(ModelChunk::Text(text)));
                    chunks.push(Ok(ModelChunk::TextEnd));
                    ModelStopReason::EndTurn
                }
            };
            chunks.push(Ok(ModelChunk::MessageStop {
                message_id: id,
                reason,
            }));
            Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream)
        })
    }
}

pub async fn start(home: &Path) -> RunningServer {
    start_with(home, script()).await
}

pub async fn start_with(home: &Path, script: Arc<Script>) -> RunningServer {
    start_with_defaults(home, script, PermissionPolicy::default()).await
}

pub async fn start_with_defaults(
    home: &Path,
    script: Arc<Script>,
    policy: PermissionPolicy,
) -> RunningServer {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install(&mut builder);
    defaults::mock_hosts_with_model(&mut builder, HistoryRenderer::default(), script);
    dim_workflow::install(&mut builder, Some(home.to_owned()));
    let mut config = ServerConfig {
        startup_timeout: Duration::from_secs(60),
        database_path: Some(home.join("dimcode.sqlite")),
        product_home: Some(home.to_owned()),
        unix_path: Some(home.join("native.sock")),
        ..Default::default()
    };
    config.session_defaults.permission_policy = policy;
    serve(builder, config).await.unwrap()
}

pub async fn connect(server: &RunningServer) -> Client {
    let config = ConnectionConfig {
        endpoint: server.unix_path.clone().unwrap(),
        server: Server {
            program: std::env::current_exe().unwrap(),
            embedded: false,
        },
        profile: None,
        client_kind: "cli",
        client_name: "workflow-test",
        protocol_version: 4,
    };
    let mut client = Client::connect(&config).await.unwrap();
    let created = client
        .rpc(
            "provider.create",
            json!({"providerId": "018ec73f-0000-7000-8000-000000000007", "displayName": "Fixture",
                "connection": {"driverKind": "openai-compatible", "baseUrl": "http://localhost/v1",
                    "auth": {"type": "anonymous"}},
                "models": [{"modelId": "fixture", "displayName": "Fixture", "status": "active",
                    "capabilities": CatalogCapabilities::with_limits(128_000, 16_384)}],
                "enabled": true}),
        )
        .await;
    if created.is_ok() {
        client
            .rpc(
                "provider.select",
                json!({"providerId": "018ec73f-0000-7000-8000-000000000007", "modelId": "fixture"}),
            )
            .await
            .unwrap();
    }
    client
}

pub async fn create_session(client: &mut Client, home: &Path) -> String {
    let created: Value = client
        .rpc(
            "session.create",
            json!({
                "cwd": home,
                "tools": ["workflow"],
                "interactive": true,
                "permissionPolicy": {"preset": "full-access", "allowedTools": [], "disallowedTools": []}
            }),
        )
        .await
        .unwrap();
    created["sessionId"].as_str().unwrap().to_owned()
}
