use crate::agents::AgentIndex;
use crate::protocol::ApprovalDecision;
use crate::session_tree::lines;
use dim_agent_capabilities::approval::DecideRequest;
use dim_agent_capabilities::methods::RpcError;
use dim_agent_runtime::{AgentError, LineCall, RouteError};
use dim_agent_types::ApprovalRequestData;

pub(crate) async fn respond(
    index: &AgentIndex,
    session_id: &str,
    branch_id: &str,
    approval_id: &str,
    decision: ApprovalDecision,
    reason: Option<String>,
) -> Result<(), RpcError> {
    let Some(routed) = index.routed_session(session_id) else {
        return Err(RpcError::closed());
    };
    routed
        .scope()
        .line_call(LineCall::new(
            branch_id,
            "approval",
            "decide",
            vec![
                serde_json::to_value(DecideRequest::new(approval_id, decision).with_reason(reason))
                    .expect("DecideRequest serializes"),
            ],
        ))
        .await
        .map_err(|error| match &error {
            RouteError::NoLine { .. } => RpcError::invalid("Approval branch does not exist"),
            RouteError::LineEnded { .. } => RpcError::invalid("Approval branch has ended"),
            RouteError::NoService { .. } => RpcError::reloading(),
            RouteError::Owner { code, message, .. } => match code.as_deref() {
                Some("unknown" | "cancelled" | "invalid") => RpcError::invalid(message.clone()),
                Some("closed") => RpcError::closed(),
                _ => RpcError::from(AgentError::from(error)),
            },
            _ => RpcError::from(AgentError::from(error)),
        })?;
    Ok(())
}

pub(crate) async fn pending(
    index: &AgentIndex,
    session_id: &str,
) -> Vec<(String, ApprovalRequestData)> {
    let Some(routed) = index.routed_session(session_id) else {
        return Vec::new();
    };
    let Some((_, session)) = index.session(session_id) else {
        return Vec::new();
    };
    let mut pending = Vec::new();
    for entry in lines(&session).unwrap_or_default() {
        let Ok(Some(reply)) = routed
            .scope()
            .line_call(LineCall::new(
                entry.id.clone(),
                "approval",
                "pending",
                Vec::new(),
            ))
            .await
        else {
            continue;
        };
        let Ok(requests) = serde_json::from_value::<Vec<ApprovalRequestData>>(reply) else {
            continue;
        };
        pending.extend(
            requests
                .into_iter()
                .map(|request| (entry.id.clone(), request)),
        );
    }
    pending
}

#[cfg(test)]
mod tests {
    use crate::{ServerConfig, serve};
    use dim_agent_capabilities::{
        defaults,
        host::{HostFuture, ToolDriver, ToolExecutionContext},
        tool_registry::definition,
    };
    use dim_agent_runtime::{
        AgentBuilder, AgentConfig, MemoryTimelineStore, SessionLines, TimelineStoreBinding,
        testing::chain_events,
    };
    use dim_agent_types::{
        AgentEvent, ApprovalDecision, ApprovalRespondData, EventKind, InputMode, ToolCall,
        ToolContent, ToolDefinition, ToolResult,
    };
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{Value, json};
    use std::{
        collections::VecDeque,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };
    use tokio::net::TcpStream;
    use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, tungstenite::Message};
    use tokio_util::sync::CancellationToken;

    struct ConfirmTool {
        calls: Arc<AtomicUsize>,
    }
    impl ToolDriver for ConfirmTool {
        fn definitions(&self) -> Vec<ToolDefinition> {
            vec![ToolDefinition {
                risk: Some("execute_process".into()),
                ..definition("confirm", "Requires approval", json!({"type": "object"}))
            }]
        }
        fn execute(
            &self,
            _: ToolCall,
            _: ToolExecutionContext,
            _: CancellationToken,
        ) -> HostFuture<'_, ToolResult> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(ToolResult::text("confirm ran"))
            })
        }
    }

    struct WsClient {
        ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
        next_id: u64,
        notices: VecDeque<Value>,
    }
    impl WsClient {
        async fn connect(address: std::net::SocketAddr) -> Self {
            let (ws, _) = tokio_tungstenite::connect_async(format!("ws://{address}/ws"))
                .await
                .unwrap();
            let mut client = Self {
                ws,
                next_id: 0,
                notices: VecDeque::new(),
            };
            let hello = client
                .rpc(
                    "hello",
                    json!({"protocolVersion": 4, "clientKind": "other"}),
                )
                .await;
            assert!(hello.get("result").is_some(), "{hello}");
            client
        }

        async fn read_frame(&mut self) -> Value {
            loop {
                match self.ws.next().await.unwrap().unwrap() {
                    Message::Text(text) => return serde_json::from_str(&text).unwrap(),
                    Message::Ping(_) | Message::Pong(_) => {}
                    other => panic!("unexpected ws frame: {other:?}"),
                }
            }
        }

        async fn rpc(&mut self, method: &str, params: Value) -> Value {
            self.next_id += 1;
            let id = self.next_id;
            let frame = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
            self.ws
                .send(Message::Text(frame.to_string().into()))
                .await
                .unwrap();
            loop {
                let message = self.read_frame().await;
                if message.get("id") == Some(&json!(id)) {
                    return message;
                }
                self.notices.push_back(message);
            }
        }

        async fn notice(&mut self, method: &str) -> Value {
            if let Some(index) = self
                .notices
                .iter()
                .position(|item| item["method"] == method)
            {
                return self.notices.remove(index).unwrap();
            }
            loop {
                let message = self.read_frame().await;
                if message["method"] == method {
                    return message;
                }
                self.notices.push_back(message);
            }
        }
    }

    fn last_tool_result(events: &[Arc<AgentEvent>]) -> (String, Option<bool>) {
        events
            .iter()
            .rev()
            .find_map(|event| match &event.kind {
                EventKind::ToolResult(data) => match &data.results[0].result.content {
                    ToolContent::Text(text) => {
                        Some((text.clone(), data.results[0].result.is_error))
                    }
                    other => panic!("expected text tool result, got {other:?}"),
                },
                _ => None,
            })
            .unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn approval_respond_denial_reason_flows_over_rpc_to_timeline_notice_and_tool_result() {
        tokio::time::timeout(Duration::from_secs(20), async {
            let calls = Arc::new(AtomicUsize::new(0));
            let mut builder = AgentBuilder::new(AgentConfig::default());
            builder.timeline_store(TimelineStoreBinding::new(Arc::new(
                MemoryTimelineStore::default(),
            )));
            defaults::install(&mut builder);
            defaults::mock_model_hosts(&mut builder);
            defaults::tool_host(
                &mut builder,
                Arc::new(ConfirmTool {
                    calls: calls.clone(),
                }),
            );
            let server = serve(builder, ServerConfig::default()).await.unwrap();
            let address = server.websocket_address.unwrap();
            let agent = server.agent().unwrap();
            let mut a = WsClient::connect(address).await;
            let mut b = WsClient::connect(address).await;

            let created = a
                .rpc(
                    "session.create",
                    json!({
                        "cwd": std::env::temp_dir(),
                        "tools": ["confirm"],
                        "permissionPolicy": {"preset": "workspace-write"}
                    }),
                )
                .await;
            assert!(created.get("result").is_some(), "{created}");
            let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
            let session = agent.get_session(&sid).unwrap();
            assert!(
                a.rpc("session.attach", json!({"sessionId": sid}))
                    .await
                    .get("result")
                    .is_some()
            );
            assert!(
                b.rpc("session.attach", json!({"sessionId": sid}))
                    .await
                    .get("result")
                    .is_some()
            );

            // 1. Deny with reason: null / oversized fail cleanly without settling, then trimmed reason succeeds.
            session
                .submit("tool:confirm {}".into(), InputMode::Queue, "main")
                .await
                .unwrap();
            let req = a.notice("approval.request").await;
            let request_id = req["params"]["requestId"].as_str().unwrap().to_owned();
            assert_eq!(
                b.notice("approval.request").await["params"]["requestId"],
                request_id
            );

            let null_reason = a
                .rpc(
                    "approval.respond",
                    json!({
                        "sessionId": sid,
                        "branchId": "main",
                        "requestId": request_id,
                        "decision": "deny",
                        "reason": null
                    }),
                )
                .await;
            assert_eq!(null_reason["error"]["code"], -32602);
            let too_long = a
                .rpc(
                    "approval.respond",
                    json!({
                        "sessionId": sid,
                        "branchId": "main",
                        "requestId": request_id,
                        "decision": "deny",
                        "reason": "x".repeat(ApprovalRespondData::MAX_REASON_BYTES + 1)
                    }),
                )
                .await;
            assert_eq!(too_long["error"]["code"], -32602);

            let ok = a
                .rpc(
                    "approval.respond",
                    json!({
                        "sessionId": sid,
                        "branchId": "main",
                        "requestId": request_id,
                        "decision": "deny",
                        "reason": "  use pnpm instead of npm  "
                    }),
                )
                .await;
            assert!(ok.get("result").is_some(), "{ok}");
            let resolved = b.notice("approval.resolved").await;
            assert_eq!(
                resolved["params"],
                json!({
                    "sessionId": sid,
                    "branchId": "main",
                    "requestId": request_id,
                    "decision": "deny",
                    "reason": "use pnpm instead of npm"
                })
            );
            assert_eq!(a.notice("approval.resolved").await, resolved);
            session.idle("main").await.unwrap();
            let history = chain_events(&session, "main", ..).await.unwrap();
            assert!(history.iter().any(|event| matches!(
                &event.kind,
                EventKind::ApprovalRespond(data)
                    if data.approval_id == request_id
                        && data.decision == ApprovalDecision::Deny
                        && data.reason.as_deref() == Some("use pnpm instead of npm")
            )));
            assert_eq!(
                last_tool_result(&history),
                (
                    "Tool execution denied by user: use pnpm instead of npm".into(),
                    Some(true)
                )
            );
            assert_eq!(calls.load(Ordering::SeqCst), 0);

            // 2. Deny with whitespace-only reason omits reason and preserves verbatim denial output.
            session
                .submit("tool:confirm {}".into(), InputMode::Queue, "main")
                .await
                .unwrap();
            let request_id = a.notice("approval.request").await["params"]["requestId"]
                .as_str()
                .unwrap()
                .to_owned();
            b.notice("approval.request").await;
            let ok = a
                .rpc(
                    "approval.respond",
                    json!({
                        "sessionId": sid,
                        "branchId": "main",
                        "requestId": request_id,
                        "decision": "deny",
                        "reason": "   \n\t  "
                    }),
                )
                .await;
            assert!(ok.get("result").is_some(), "{ok}");
            let resolved = b.notice("approval.resolved").await;
            assert_eq!(
                resolved["params"],
                json!({
                    "sessionId": sid,
                    "branchId": "main",
                    "requestId": request_id,
                    "decision": "deny"
                })
            );
            assert_eq!(a.notice("approval.resolved").await, resolved);
            session.idle("main").await.unwrap();
            let history = chain_events(&session, "main", ..).await.unwrap();
            assert!(history.iter().any(|event| matches!(
                &event.kind,
                EventKind::ApprovalRespond(data)
                    if data.approval_id == request_id && data.reason.is_none()
            )));
            assert_eq!(
                last_tool_result(&history),
                ("Tool execution denied by user".into(), Some(true))
            );

            // 3. Allow ignores reason and runs the tool without denial text.
            session
                .submit("tool:confirm {}".into(), InputMode::Queue, "main")
                .await
                .unwrap();
            let request_id = a.notice("approval.request").await["params"]["requestId"]
                .as_str()
                .unwrap()
                .to_owned();
            b.notice("approval.request").await;
            let ok = a
                .rpc(
                    "approval.respond",
                    json!({
                        "sessionId": sid,
                        "branchId": "main",
                        "requestId": request_id,
                        "decision": "allow",
                        "reason": "looks safe"
                    }),
                )
                .await;
            assert!(ok.get("result").is_some(), "{ok}");
            let resolved = b.notice("approval.resolved").await;
            assert_eq!(
                resolved["params"],
                json!({
                    "sessionId": sid,
                    "branchId": "main",
                    "requestId": request_id,
                    "decision": "allow"
                })
            );
            assert_eq!(a.notice("approval.resolved").await, resolved);
            session.idle("main").await.unwrap();
            let history = chain_events(&session, "main", ..).await.unwrap();
            assert!(history.iter().any(|event| matches!(
                &event.kind,
                EventKind::ApprovalRespond(data)
                    if data.approval_id == request_id
                        && data.decision == ApprovalDecision::Allow
                        && data.reason.is_none()
            )));
            assert_eq!(last_tool_result(&history), ("confirm ran".into(), None));
            assert_eq!(calls.load(Ordering::SeqCst), 1);

            session.close().await.unwrap();
            server.shutdown();
            server.join().await.unwrap();
        })
        .await
        .expect("rpc approval denial reason flow completed");
    }
}
