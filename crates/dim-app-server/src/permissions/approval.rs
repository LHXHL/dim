use crate::agents::AgentIndex;
use crate::agents::session_tree::lines;
use crate::protocol::{ApprovalDecision, ApprovalGrantScope};
use dim_agent_capabilities::{methods::RpcError, permission::approval::DecideRequest};
use dim_agent_runtime::{AgentError, LineCall, RouteError};
use dim_agent_types::ApprovalRequestData;

fn map_decide_error(error: RouteError) -> RpcError {
    match &error {
        RouteError::NoLine { .. } => RpcError::invalid("Approval branch does not exist"),
        RouteError::LineEnded { .. } => RpcError::invalid("Approval branch has ended"),
        RouteError::NoService { .. } => RpcError::reloading(),
        RouteError::Owner { code, message, .. } => match code.as_deref() {
            Some("unknown" | "cancelled" | "invalid" | "humanRequired" | "invalidGrant") => {
                RpcError::invalid(message.clone())
            }
            Some("grantFailed") => RpcError::app(-32000, "session_grants_failed", message.clone()),
            Some("closed") => RpcError::closed(),
            _ => RpcError::from(AgentError::from(error)),
        },
        _ => RpcError::from(AgentError::from(error)),
    }
}

pub(crate) async fn respond(
    index: &AgentIndex,
    session_id: &str,
    branch_id: &str,
    approval_id: &str,
    decision: ApprovalDecision,
    grant_scope: Option<ApprovalGrantScope>,
    reason: Option<String>,
) -> Result<(), RpcError> {
    let Some(routed) = index.routed_session(session_id) else {
        return Err(RpcError::closed());
    };
    let mut request = DecideRequest::new(approval_id, decision).with_reason(reason);
    if let Some(scope) = grant_scope {
        request = request.with_grant_scope(scope);
    }
    routed
        .scope()
        .line_call(LineCall::new(
            branch_id,
            "approval",
            "decide",
            vec![serde_json::to_value(request).expect("DecideRequest serializes")],
        ))
        .await
        .map_err(map_decide_error)?;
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
        if session.line(&entry.id).is_err() {
            continue;
        }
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
    use rutis::host::CtxHost;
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

        async fn send_only(&mut self, method: &str, params: Value) -> u64 {
            self.next_id += 1;
            let id = self.next_id;
            let frame = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
            self.ws
                .send(Message::Text(frame.to_string().into()))
                .await
                .unwrap();
            id
        }

        async fn wait_reply(&mut self, id: u64) -> Value {
            loop {
                let message = self.read_frame().await;
                if message.get("id") == Some(&json!(id)) {
                    return message;
                }
                self.notices.push_back(message);
            }
        }

        async fn rpc(&mut self, method: &str, params: Value) -> Value {
            let id = self.send_only(method, params).await;
            self.wait_reply(id).await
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn competing_approval_responses_emit_one_authoritative_reason() {
        const GATE_INPUT: &str = "approval competing dispatch gate";

        #[derive(Default)]
        struct Gate {
            entered: tokio::sync::Notify,
            release: tokio::sync::Notify,
        }
        struct GatePlugin(Arc<Gate>, rutis::host::Key<dim_agent_runtime::Dispatcher>);
        impl rutis::host::DynPlugin for GatePlugin {
            fn name(&self) -> &str {
                "approval-competing-gate"
            }
            fn injects(&self) -> Vec<rutis::host::TypeKey> {
                vec![self.1.erase()]
            }
            fn apply<'a>(
                &'a self,
                ctx: &'a rutis::Ctx,
            ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
                Box::pin(async move {
                    let dispatcher = ctx.require_at(&self.1)?;
                    let gate = self.0.clone();
                    dispatcher.listen(
                        ctx,
                        "approval-competing-gate".to_owned(),
                        vec!["input/message".to_owned()],
                        Arc::new(move |event| {
                            let hold = matches!(
                                &event.kind,
                                EventKind::InputMessage(data)
                                    if matches!(
                                        data.user.as_ref().map(|user| user.content.as_slice()),
                                        Some([dim_agent_types::ContentBlock::Text { text }])
                                            if text == GATE_INPUT
                                    )
                            );
                            let gate = gate.clone();
                            Box::pin(async move {
                                if hold {
                                    gate.entered.notify_one();
                                    gate.release.notified().await;
                                }
                                Ok(())
                            })
                        }),
                    )?;
                    Ok(rutis::host::Effect::Done)
                })
            }
        }

        tokio::time::timeout(Duration::from_secs(20), async {
            let calls = Arc::new(AtomicUsize::new(0));
            let gate = Arc::new(Gate::default());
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
            let gate_for_plugin = gate.clone();
            builder.require_feature(
                dim_agent_runtime::Feature::new("approval-competing-gate").branch(
                    "approval-competing-gate",
                    move |names| Ok(Box::new(GatePlugin(gate_for_plugin.clone(), names.key()?))),
                ),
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

            session
                .submit("tool:confirm {}".into(), InputMode::Queue, "main")
                .await
                .unwrap();
            let request_id = a.notice("approval.request").await["params"]["requestId"]
                .as_str()
                .unwrap()
                .to_owned();
            assert_eq!(
                b.notice("approval.request").await["params"]["requestId"],
                request_id
            );

            session
                .submit(GATE_INPUT.into(), InputMode::Queue, "main")
                .await
                .unwrap();
            gate.entered.notified().await;

            let first = a
                .send_only(
                    "approval.respond",
                    json!({
                        "sessionId": sid,
                        "branchId": "main",
                        "requestId": request_id,
                        "decision": "deny",
                        "reason": "use pnpm instead of npm"
                    }),
                )
                .await;
            loop {
                let committed = chain_events(&session, "main", ..)
                    .await
                    .unwrap()
                    .iter()
                    .filter(|event| matches!(event.kind, EventKind::ApprovalRespond(_)))
                    .count();
                if committed >= 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }

            let competing = b
                .rpc(
                    "approval.respond",
                    json!({
                        "sessionId": sid,
                        "branchId": "main",
                        "requestId": request_id,
                        "decision": "deny",
                        "reason": "losing second client reason"
                    }),
                )
                .await;
            assert_eq!(competing["error"]["code"], -32602, "{competing}");

            gate.release.notify_one();
            let accepted = a.wait_reply(first).await;
            assert!(accepted.get("result").is_some(), "{accepted}");

            let resolved_b = b.notice("approval.resolved").await;
            let expected_notice = json!({
                "sessionId": sid,
                "branchId": "main",
                "requestId": request_id,
                "decision": "deny",
                "reason": "use pnpm instead of npm"
            });
            assert_eq!(resolved_b["params"], expected_notice);
            assert_eq!(a.notice("approval.resolved").await["params"], expected_notice);

            session.idle("main").await.unwrap();
            assert!(a.rpc("daemon.ping", json!({})).await.get("result").is_some());
            assert!(b.rpc("daemon.ping", json!({})).await.get("result").is_some());
            for notices in [&a.notices, &b.notices] {
                assert!(
                    notices
                        .iter()
                        .all(|notice| notice["method"] != "approval.resolved"),
                    "rejected competing response must not emit a second approval.resolved: {notices:?}"
                );
            }

            let history = chain_events(&session, "main", ..).await.unwrap();
            let responds: Vec<_> = history
                .iter()
                .filter_map(|event| match &event.kind {
                    EventKind::ApprovalRespond(data) => Some(data.clone()),
                    _ => None,
                })
                .collect();
            assert_eq!(responds.len(), 1, "expected exactly one ApprovalRespond: {responds:?}");
            assert_eq!(responds[0].approval_id, request_id);
            assert_eq!(responds[0].decision, ApprovalDecision::Deny);
            assert_eq!(
                responds[0].reason.as_deref(),
                Some("use pnpm instead of npm")
            );
            assert_eq!(
                last_tool_result(&history),
                (
                    "Tool execution denied by user: use pnpm instead of npm".into(),
                    Some(true)
                )
            );
            assert_eq!(calls.load(Ordering::SeqCst), 0);

            let first_turn = history
                .iter()
                .find(|event| matches!(event.kind, EventKind::TurnStart(_)))
                .expect("recorded turn")
                .id
                .clone();
            let recall_args = serde_json::from_value(json!({"open": first_turn})).unwrap();
            use dim_agent_capabilities::agent_loop::narrative::testing::Narrative;
            let recall = Narrative::new(&history)
                .answer("later-turn", &recall_args);
            let ToolContent::Text(recall_text) = recall.content else {
                panic!("expected text recall content");
            };
            assert!(
                recall_text.contains("denied by the user: \"use pnpm instead of npm\""),
                "{recall_text}"
            );
            assert!(
                !recall_text.contains("losing second client reason"),
                "recall must not contain losing caller reason: {recall_text}"
            );

            session.close().await.unwrap();
            server.shutdown();
            server.join().await.unwrap();
        })
        .await
        .expect("competing approval response flow completed");
    }

    #[tokio::test]
    async fn stopped_approval_response_does_not_publish_rejected_reason() {
        const GATE_INPUT: &str = "approval stop gate";

        #[derive(Default)]
        struct Gate {
            entered: tokio::sync::Notify,
            release: tokio::sync::Notify,
        }
        struct GatePlugin(Arc<Gate>, rutis::host::Key<dim_agent_runtime::Dispatcher>);
        impl rutis::host::DynPlugin for GatePlugin {
            fn name(&self) -> &str {
                "approval-stop-gate"
            }
            fn injects(&self) -> Vec<rutis::host::TypeKey> {
                vec![self.1.erase()]
            }
            fn apply<'a>(
                &'a self,
                ctx: &'a rutis::Ctx,
            ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
                Box::pin(async move {
                    let dispatcher = ctx.require_at(&self.1)?;
                    let gate = self.0.clone();
                    dispatcher.listen(
                        ctx,
                        "approval-stop-gate".to_owned(),
                        vec!["input/message".to_owned()],
                        Arc::new(move |event| {
                            let hold = matches!(
                                &event.kind,
                                EventKind::InputMessage(data)
                                    if matches!(
                                        data.user.as_ref().map(|user| user.content.as_slice()),
                                        Some([dim_agent_types::ContentBlock::Text { text }])
                                            if text == GATE_INPUT
                                    )
                            );
                            let gate = gate.clone();
                            Box::pin(async move {
                                if hold {
                                    gate.entered.notify_one();
                                    gate.release.notified().await;
                                }
                                Ok(())
                            })
                        }),
                    )?;
                    Ok(rutis::host::Effect::Done)
                })
            }
        }

        tokio::time::timeout(Duration::from_secs(20), async {
            let calls = Arc::new(AtomicUsize::new(0));
            let gate = Arc::new(Gate::default());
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
            let gate_for_plugin = gate.clone();
            builder.require_feature(
                dim_agent_runtime::Feature::new("approval-stop-gate")
                    .branch("approval-stop-gate", move |names| {
                        Ok(Box::new(GatePlugin(gate_for_plugin.clone(), names.key()?)))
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

            session
                .submit("tool:confirm {}".into(), InputMode::Queue, "main")
                .await
                .unwrap();
            let stopped_request_id = a.notice("approval.request").await["params"]["requestId"]
                .as_str()
                .unwrap()
                .to_owned();
            assert_eq!(
                b.notice("approval.request").await["params"]["requestId"],
                stopped_request_id
            );

            session
                .submit(GATE_INPUT.into(), InputMode::Queue, "main")
                .await
                .unwrap();
            gate.entered.notified().await;

            let stop_call = a.send_only("session.stop", json!({"sessionId": sid})).await;
            loop {
                let stops = chain_events(&session, "main", ..)
                    .await
                    .unwrap()
                    .iter()
                    .filter(|event| matches!(event.kind, EventKind::StopInterrupt(_)))
                    .count();
                if stops >= 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }

            let rejected = b
                .send_only(
                    "approval.respond",
                    json!({
                        "sessionId": sid,
                        "branchId": "main",
                        "requestId": stopped_request_id,
                        "decision": "deny",
                        "reason": "rejected feedback after stop"
                    }),
                )
                .await;
            loop {
                let responds = chain_events(&session, "main", ..)
                    .await
                    .unwrap()
                    .iter()
                    .filter(|event| matches!(event.kind, EventKind::ApprovalRespond(_)))
                    .count();
                if responds >= 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }

            gate.release.notify_one();
            let rejected = b.wait_reply(rejected).await;
            assert_eq!(rejected["error"]["code"], -32602, "{rejected}");
            let stopped = a.wait_reply(stop_call).await;
            assert!(stopped.get("result").is_some(), "{stopped}");

            assert_eq!(
                a.notice("approval.cancelled").await["params"]["requestId"],
                stopped_request_id
            );
            assert_eq!(
                b.notice("approval.cancelled").await["params"]["requestId"],
                stopped_request_id
            );
            session.idle("main").await.unwrap();
            assert!(
                a.rpc("daemon.ping", json!({}))
                    .await
                    .get("result")
                    .is_some()
            );
            assert!(
                b.rpc("daemon.ping", json!({}))
                    .await
                    .get("result")
                    .is_some()
            );
            for notices in [&a.notices, &b.notices] {
                assert!(
                    notices
                        .iter()
                        .all(|notice| notice["method"] != "approval.resolved"),
                    "a response rejected after stop must not emit approval.resolved: {notices:?}"
                );
            }

            let history = chain_events(&session, "main", ..).await.unwrap();
            assert_eq!(calls.load(Ordering::SeqCst), 0);

            let first_turn = history
                .iter()
                .find(|event| matches!(event.kind, EventKind::TurnStart(_)))
                .expect("stopped turn")
                .id
                .clone();
            let recall_args = serde_json::from_value(json!({"open": first_turn})).unwrap();
            let recall =
                dim_agent_capabilities::agent_loop::narrative::testing::Narrative::new(&history)
                    .answer("later-turn", &recall_args);
            let ToolContent::Text(recall_text) = recall.content else {
                panic!("expected text recall content");
            };
            assert!(
                !recall_text.contains("rejected feedback after stop"),
                "recall must not contain rejected feedback after stop: {recall_text}"
            );

            a.notices.clear();
            b.notices.clear();
            session
                .submit("tool:confirm {}".into(), InputMode::Queue, "main")
                .await
                .unwrap();
            let accepted_request_id = a.notice("approval.request").await["params"]["requestId"]
                .as_str()
                .unwrap()
                .to_owned();
            assert_eq!(
                b.notice("approval.request").await["params"]["requestId"],
                accepted_request_id
            );
            let accepted = a
                .rpc(
                    "approval.respond",
                    json!({
                        "sessionId": sid,
                        "branchId": "main",
                        "requestId": accepted_request_id,
                        "decision": "deny",
                        "reason": "accepted denial feedback"
                    }),
                )
                .await;
            assert!(accepted.get("result").is_some(), "{accepted}");
            let expected_resolved = json!({
                "sessionId": sid,
                "branchId": "main",
                "requestId": accepted_request_id,
                "decision": "deny",
                "reason": "accepted denial feedback"
            });
            assert_eq!(
                a.notice("approval.resolved").await["params"],
                expected_resolved
            );
            assert_eq!(
                b.notice("approval.resolved").await["params"],
                expected_resolved
            );
            session.idle("main").await.unwrap();

            let history = chain_events(&session, "main", ..).await.unwrap();
            let accepted_responds: Vec<_> = history
                .iter()
                .filter_map(|event| match &event.kind {
                    EventKind::ApprovalRespond(data) if data.approval_id == accepted_request_id => {
                        Some(data.clone())
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(accepted_responds.len(), 1, "{accepted_responds:?}");
            assert_eq!(
                accepted_responds[0].reason.as_deref(),
                Some("accepted denial feedback")
            );
            assert_eq!(
                last_tool_result(&history),
                (
                    "Tool execution denied by user: accepted denial feedback".into(),
                    Some(true)
                )
            );
            let accepted_turn = history
                .iter()
                .rev()
                .find(|event| matches!(event.kind, EventKind::TurnStart(_)))
                .expect("accepted denial turn")
                .id
                .clone();
            let recall_args = serde_json::from_value(json!({"open": accepted_turn})).unwrap();
            let recall =
                dim_agent_capabilities::agent_loop::narrative::testing::Narrative::new(&history)
                    .answer("later-turn", &recall_args);
            let ToolContent::Text(recall_text) = recall.content else {
                panic!("expected text recall content");
            };
            assert!(
                recall_text.contains("denied by the user: \"accepted denial feedback\""),
                "{recall_text}"
            );
            assert!(
                !recall_text.contains("rejected feedback after stop"),
                "{recall_text}"
            );
            assert_eq!(calls.load(Ordering::SeqCst), 0);

            session.close().await.unwrap();
            server.shutdown();
            server.join().await.unwrap();
        })
        .await
        .expect("stopped approval response flow completed");
    }

    #[tokio::test]
    async fn caller_cancelled_approval_response_does_not_publish_rejected_reason() {
        const GATE_INPUT: &str = "approval caller cancel gate";

        #[derive(Default)]
        struct Gate {
            entered: tokio::sync::Notify,
            release: tokio::sync::Notify,
        }
        struct GatePlugin(Arc<Gate>, rutis::host::Key<dim_agent_runtime::Dispatcher>);
        impl rutis::host::DynPlugin for GatePlugin {
            fn name(&self) -> &str {
                "approval-caller-cancel-gate"
            }
            fn injects(&self) -> Vec<rutis::host::TypeKey> {
                vec![self.1.erase()]
            }
            fn apply<'a>(
                &'a self,
                ctx: &'a rutis::Ctx,
            ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
                Box::pin(async move {
                    let dispatcher = ctx.require_at(&self.1)?;
                    let gate = self.0.clone();
                    dispatcher.listen(
                        ctx,
                        "approval-caller-cancel-gate".to_owned(),
                        vec!["input/message".to_owned()],
                        Arc::new(move |event| {
                            let hold = matches!(
                                &event.kind,
                                EventKind::InputMessage(data)
                                    if matches!(
                                        data.user.as_ref().map(|user| user.content.as_slice()),
                                        Some([dim_agent_types::ContentBlock::Text { text }])
                                            if text == GATE_INPUT
                                    )
                            );
                            let gate = gate.clone();
                            Box::pin(async move {
                                if hold {
                                    gate.entered.notify_one();
                                    gate.release.notified().await;
                                }
                                Ok(())
                            })
                        }),
                    )?;
                    Ok(rutis::host::Effect::Done)
                })
            }
        }

        struct CallerCancelTool {
            approval: Arc<
                std::sync::OnceLock<Arc<dim_agent_capabilities::permission::approval::Approval>>,
            >,
            cancel: Arc<std::sync::Mutex<Option<CancellationToken>>>,
            calls: Arc<AtomicUsize>,
        }
        impl ToolDriver for CallerCancelTool {
            fn definitions(&self) -> Vec<ToolDefinition> {
                vec![definition(
                    "caller_cancel",
                    "Calls Approval::admit with a caller-owned cancel token",
                    json!({"type": "object"}),
                )]
            }
            fn execute(
                &self,
                call: ToolCall,
                ctx: ToolExecutionContext,
                _: CancellationToken,
            ) -> HostFuture<'_, ToolResult> {
                let approval = self.approval.clone();
                let cancel_slot = self.cancel.clone();
                let calls = self.calls.clone();
                Box::pin(async move {
                    let token = CancellationToken::new();
                    *cancel_slot.lock().unwrap() = Some(token.clone());
                    let cancelled: dim_agent_capabilities::host::CancelledFn =
                        Arc::new(move || {
                            let token = token.clone();
                            Box::pin(async move {
                                token.cancelled().await;
                                Ok(())
                            })
                        });
                    let approval = approval.get().expect("branch approval service").clone();
                    let request = dim_agent_capabilities::permission::approval::AdmitRequest::new(
                        dim_agent_types::ApprovalCallData {
                            name: "confirm".into(),
                            input: Default::default(),
                        },
                        dim_agent_types::ApprovalSource::Tool {
                            turn_id: ctx.turn_id,
                            request_id: ctx.request_id,
                            call_id: call.id,
                        },
                        Some("execute_process"),
                    );
                    match approval.admit(request, cancelled).await {
                        Ok(()) => {
                            calls.fetch_add(1, Ordering::SeqCst);
                            Ok(ToolResult::text("child ran"))
                        }
                        Err(error) => Ok(ToolResult::error(error.to_string())),
                    }
                })
            }
        }

        tokio::time::timeout(Duration::from_secs(20), async {
            let calls = Arc::new(AtomicUsize::new(0));
            let gate = Arc::new(Gate::default());
            let approval_slot = Arc::new(std::sync::OnceLock::new());
            let cancel_slot = Arc::new(std::sync::Mutex::new(None));
            let mut builder = AgentBuilder::new(AgentConfig::default());
            builder.timeline_store(TimelineStoreBinding::new(Arc::new(
                MemoryTimelineStore::default(),
            )));
            defaults::install(&mut builder);
            defaults::mock_model_hosts(&mut builder);
            defaults::tool_host(
                &mut builder,
                Arc::new(CallerCancelTool {
                    approval: approval_slot.clone(),
                    cancel: cancel_slot.clone(),
                    calls: calls.clone(),
                }),
            );
            let gate_for_plugin = gate.clone();
            builder.require_feature(
                dim_agent_runtime::Feature::new("approval-caller-cancel-gate")
                    .branch("approval-caller-cancel-gate", move |names| {
                        Ok(Box::new(GatePlugin(gate_for_plugin.clone(), names.key()?)))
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
                        "tools": ["caller_cancel"],
                        "permissionPolicy": {
                            "preset": "workspace-write",
                            "allowedTools": ["caller_cancel"]
                        }
                    }),
                )
                .await;
            let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
            let session = agent.get_session(&sid).unwrap();
            let approval = session
                .line("main")
                .and_then(|owner| {
                    owner.service::<dim_agent_capabilities::permission::approval::Approval>()
                })
                .unwrap();
            let _ = approval_slot.set(approval);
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

            session
                .submit("tool:caller_cancel {}".into(), InputMode::Queue, "main")
                .await
                .unwrap();
            let cancelled_request_id = a.notice("approval.request").await["params"]["requestId"]
                .as_str()
                .unwrap()
                .to_owned();
            assert_eq!(
                b.notice("approval.request").await["params"]["requestId"],
                cancelled_request_id
            );

            session
                .submit(GATE_INPUT.into(), InputMode::Queue, "main")
                .await
                .unwrap();
            gate.entered.notified().await;

            let rejected = b
                .send_only(
                    "approval.respond",
                    json!({
                        "sessionId": sid,
                        "branchId": "main",
                        "requestId": cancelled_request_id,
                        "decision": "deny",
                        "reason": "rejected after caller callback cancel"
                    }),
                )
                .await;
            loop {
                let committed = chain_events(&session, "main", ..)
                    .await
                    .unwrap()
                    .iter()
                    .any(|event| {
                        matches!(
                            &event.kind,
                            EventKind::ApprovalRespond(data)
                                if data.approval_id == cancelled_request_id
                        )
                    });
                if committed {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }

            cancel_slot
                .lock()
                .unwrap()
                .take()
                .expect("caller cancel token")
                .cancel();
            loop {
                let cancelled_committed = chain_events(&session, "main", ..)
                    .await
                    .unwrap()
                    .iter()
                    .any(|event| {
                        matches!(
                            &event.kind,
                            EventKind::ApprovalCancelled(data)
                                if data.approval_id == cancelled_request_id
                        )
                    });
                if cancelled_committed {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }

            gate.release.notify_one();
            let rejected = b.wait_reply(rejected).await;
            assert_eq!(rejected["error"]["code"], -32602, "{rejected}");

            assert_eq!(
                a.notice("approval.cancelled").await["params"]["requestId"],
                cancelled_request_id
            );
            assert_eq!(
                b.notice("approval.cancelled").await["params"]["requestId"],
                cancelled_request_id
            );
            session.idle("main").await.unwrap();
            assert!(
                a.rpc("daemon.ping", json!({}))
                    .await
                    .get("result")
                    .is_some()
            );
            assert!(
                b.rpc("daemon.ping", json!({}))
                    .await
                    .get("result")
                    .is_some()
            );
            for notices in [&a.notices, &b.notices] {
                assert!(
                    notices
                        .iter()
                        .all(|notice| notice["method"] != "approval.resolved"),
                    "caller-cancelled admission must not publish approval.resolved: {notices:?}"
                );
            }

            let history = chain_events(&session, "main", ..).await.unwrap();
            assert_eq!(
                last_tool_result(&history),
                ("Tool execution cancelled".into(), Some(true))
            );
            let first_turn = history
                .iter()
                .find(|event| matches!(event.kind, EventKind::TurnStart(_)))
                .expect("caller-cancelled turn")
                .id
                .clone();
            let recall_args = serde_json::from_value(json!({"open": first_turn})).unwrap();
            let recall =
                dim_agent_capabilities::agent_loop::narrative::testing::Narrative::new(&history)
                    .answer("later-turn", &recall_args);
            let ToolContent::Text(recall_text) = recall.content else {
                panic!("expected text recall content");
            };
            assert!(
                !recall_text.contains("rejected after caller callback cancel"),
                "recall must not contain rejected feedback: {recall_text}"
            );

            a.notices.clear();
            b.notices.clear();
            session
                .submit("tool:caller_cancel {}".into(), InputMode::Queue, "main")
                .await
                .unwrap();
            let accepted_request_id = a.notice("approval.request").await["params"]["requestId"]
                .as_str()
                .unwrap()
                .to_owned();
            assert_eq!(
                b.notice("approval.request").await["params"]["requestId"],
                accepted_request_id
            );
            let accepted = a
                .rpc(
                    "approval.respond",
                    json!({
                        "sessionId": sid,
                        "branchId": "main",
                        "requestId": accepted_request_id,
                        "decision": "deny",
                        "reason": "accepted caller denial"
                    }),
                )
                .await;
            assert!(accepted.get("result").is_some(), "{accepted}");
            let expected_resolved = json!({
                "sessionId": sid,
                "branchId": "main",
                "requestId": accepted_request_id,
                "decision": "deny",
                "reason": "accepted caller denial"
            });
            assert_eq!(
                a.notice("approval.resolved").await["params"],
                expected_resolved
            );
            assert_eq!(
                b.notice("approval.resolved").await["params"],
                expected_resolved
            );
            session.idle("main").await.unwrap();

            let history = chain_events(&session, "main", ..).await.unwrap();
            let accepted_responds: Vec<_> = history
                .iter()
                .filter_map(|event| match &event.kind {
                    EventKind::ApprovalRespond(data) if data.approval_id == accepted_request_id => {
                        Some(data.clone())
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(accepted_responds.len(), 1, "{accepted_responds:?}");
            assert_eq!(
                accepted_responds[0].reason.as_deref(),
                Some("accepted caller denial")
            );
            assert_eq!(
                last_tool_result(&history),
                (
                    "Tool execution denied by user: accepted caller denial".into(),
                    Some(true)
                )
            );
            let accepted_turn = history
                .iter()
                .rev()
                .find(|event| matches!(event.kind, EventKind::TurnStart(_)))
                .expect("accepted control turn")
                .id
                .clone();
            let recall_args = serde_json::from_value(json!({"open": accepted_turn})).unwrap();
            let recall =
                dim_agent_capabilities::agent_loop::narrative::testing::Narrative::new(&history)
                    .answer("later-turn", &recall_args);
            let ToolContent::Text(recall_text) = recall.content else {
                panic!("expected text recall content");
            };
            assert!(
                recall_text.contains("denied by the user: \"accepted caller denial\""),
                "{recall_text}"
            );
            assert!(
                !recall_text.contains("rejected after caller callback cancel"),
                "{recall_text}"
            );
            assert_eq!(calls.load(Ordering::SeqCst), 0);

            session.close().await.unwrap();
            server.shutdown();
            server.join().await.unwrap();
        })
        .await
        .expect("caller-cancelled approval response flow completed");
    }

    #[tokio::test]
    async fn recovered_stopped_snapshot_excludes_rejected_reason_and_keeps_accepted_denial() {
        const GATE_INPUT: &str = "approval recovery snapshot gate";

        #[derive(Default)]
        struct Gate {
            entered: tokio::sync::Notify,
            release: tokio::sync::Notify,
        }
        struct GatePlugin(Arc<Gate>, rutis::host::Key<dim_agent_runtime::Dispatcher>);
        impl rutis::host::DynPlugin for GatePlugin {
            fn name(&self) -> &str {
                "approval-recovery-gate"
            }
            fn injects(&self) -> Vec<rutis::host::TypeKey> {
                vec![self.1.erase()]
            }
            fn apply<'a>(
                &'a self,
                ctx: &'a rutis::Ctx,
            ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
                Box::pin(async move {
                    let dispatcher = ctx.require_at(&self.1)?;
                    let gate = self.0.clone();
                    dispatcher.listen(
                        ctx,
                        "approval-recovery-gate".to_owned(),
                        vec!["input/message".to_owned()],
                        Arc::new(move |event| {
                            let hold = matches!(
                                &event.kind,
                                EventKind::InputMessage(data)
                                    if matches!(
                                        data.user.as_ref().map(|user| user.content.as_slice()),
                                        Some([dim_agent_types::ContentBlock::Text { text }])
                                            if text == GATE_INPUT
                                    )
                            );
                            let gate = gate.clone();
                            Box::pin(async move {
                                if hold {
                                    gate.entered.notify_one();
                                    gate.release.notified().await;
                                }
                                Ok(())
                            })
                        }),
                    )?;
                    Ok(rutis::host::Effect::Done)
                })
            }
        }

        tokio::time::timeout(Duration::from_secs(30), async {
            let dir = tempfile::tempdir().unwrap();
            let live_path = dir.path().join("live.db");
            let snapshot_path = dir.path().join("snapshot.db");

            let live_calls = Arc::new(AtomicUsize::new(0));
            let gate = Arc::new(Gate::default());
            let live_db = crate::storage::SqliteStorage::open(live_path.clone()).unwrap();
            let live_store = crate::storage::SqliteTimelineStore::new(live_db.clone());
            let mut builder = AgentBuilder::new(AgentConfig::default());
            builder.timeline_store(TimelineStoreBinding::new(live_store.clone()));
            defaults::install(&mut builder);
            defaults::mock_model_hosts(&mut builder);
            defaults::tool_host(
                &mut builder,
                Arc::new(ConfirmTool {
                    calls: live_calls.clone(),
                }),
            );
            let gate_for_plugin = gate.clone();
            builder.require_feature(
                dim_agent_runtime::Feature::new("approval-recovery-gate")
                    .branch("approval-recovery-gate", move |names| {
                        Ok(Box::new(GatePlugin(gate_for_plugin.clone(), names.key()?)))
                    }),
            );
            let live_server = serve(builder, ServerConfig::default()).await.unwrap();
            let live_addr = live_server.websocket_address.unwrap();
            let live_agent = live_server.agent().unwrap();
            let mut client = WsClient::connect(live_addr).await;
            let mut stop_client = WsClient::connect(live_addr).await;

            let created = client
                .rpc(
                    "session.create",
                    json!({
                        "cwd": dir.path(),
                        "tools": ["confirm"],
                        "permissionPolicy": {"preset": "workspace-write"}
                    }),
                )
                .await;
            let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
            let live_session = live_agent.get_session(&sid).unwrap();
            assert!(
                client
                    .rpc("session.attach", json!({"sessionId": sid}))
                    .await
                    .get("result")
                    .is_some()
            );

            live_session
                .submit("tool:confirm {}".into(), InputMode::Queue, "main")
                .await
                .unwrap();
            let request_id = client.notice("approval.request").await["params"]["requestId"]
                .as_str()
                .unwrap()
                .to_owned();

            live_session
                .submit(GATE_INPUT.into(), InputMode::Queue, "main")
                .await
                .unwrap();
            gate.entered.notified().await;

            let stop_id = stop_client
                .send_only("session.stop", json!({"sessionId": sid}))
                .await;
            let mut dispatch = live_session.dispatch_watch("main").unwrap();
            loop {
                let events = chain_events(&live_session, "main", ..).await.unwrap();
                if events
                    .iter()
                    .any(|event| matches!(event.kind, EventKind::StopInterrupt(_)))
                {
                    break;
                }
                let _ = tokio::time::timeout(Duration::from_millis(50), dispatch.changed()).await;
            }

            let respond_id = client
                .send_only(
                    "approval.respond",
                    json!({
                        "sessionId": sid,
                        "branchId": "main",
                        "requestId": request_id,
                        "decision": "deny",
                        "reason": "rejected before crash recovery"
                    }),
                )
                .await;
            let durable_seq = loop {
                let events = chain_events(&live_session, "main", ..).await.unwrap();
                if let Some(respond) = events
                    .iter()
                    .find(|event| matches!(event.kind, EventKind::ApprovalRespond(_)))
                {
                    break respond.sequence;
                }
                let _ = tokio::time::timeout(Duration::from_millis(50), dispatch.changed()).await;
            };
            let key = dim_agent_runtime::TimelineKey {
                session_id: sid.clone(),
                branch_id: "main".into(),
            };
            while dim_agent_runtime::TimelineStore::head(live_store.as_ref(), &key)
                .await
                .unwrap()
                < durable_seq
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }

            let pre_snapshot = chain_events(&live_session, "main", ..).await.unwrap();
            assert!(
                pre_snapshot
                    .iter()
                    .all(|event| !matches!(event.kind, EventKind::ApprovalCancelled(_))),
                "snapshot must be captured before dispatch cancels the approval"
            );
            assert!(
                pre_snapshot
                    .iter()
                    .all(|event| !matches!(event.kind, EventKind::ToolResult(_))),
                "snapshot must be captured before dispatch settles tool results"
            );

            {
                let conn = rusqlite::Connection::open(&live_path).unwrap();
                conn.execute("VACUUM INTO ?1", [snapshot_path.to_str().unwrap()])
                    .unwrap();
            }

            gate.release.notify_one();
            let respond_reply = client.wait_reply(respond_id).await;
            assert_eq!(respond_reply["error"]["code"], -32602, "{respond_reply}");
            assert!(
                stop_client
                    .wait_reply(stop_id)
                    .await
                    .get("result")
                    .is_some()
            );
            assert_eq!(
                client.notice("approval.cancelled").await["params"]["requestId"],
                request_id
            );
            live_session.idle("main").await.unwrap();
            assert_eq!(live_calls.load(Ordering::SeqCst), 0);

            live_session
                .submit("tool:confirm {}".into(), InputMode::Queue, "main")
                .await
                .unwrap();
            let accepted_id = client.notice("approval.request").await["params"]["requestId"]
                .as_str()
                .unwrap()
                .to_owned();
            let accepted = client
                .rpc(
                    "approval.respond",
                    json!({
                        "sessionId": sid,
                        "branchId": "main",
                        "requestId": accepted_id,
                        "decision": "deny",
                        "reason": "accepted denial survives reopen"
                    }),
                )
                .await;
            assert!(accepted.get("result").is_some(), "{accepted}");
            assert_eq!(
                client.notice("approval.resolved").await["params"],
                json!({
                    "sessionId": sid,
                    "branchId": "main",
                    "requestId": accepted_id,
                    "decision": "deny",
                    "reason": "accepted denial survives reopen"
                })
            );
            live_session.idle("main").await.unwrap();
            assert_eq!(live_calls.load(Ordering::SeqCst), 0);
            live_session.close().await.unwrap();
            live_server.shutdown();
            live_server.join().await.unwrap();
            live_store.close().await.unwrap();
            live_db.close().await.unwrap();

            let restored_calls = Arc::new(AtomicUsize::new(0));
            let snapshot_db = crate::storage::SqliteStorage::open(snapshot_path.clone()).unwrap();
            let snapshot_store = crate::storage::SqliteTimelineStore::new(snapshot_db.clone());
            let mut restored_builder = AgentBuilder::new(AgentConfig::default());
            restored_builder.timeline_store(TimelineStoreBinding::new(snapshot_store.clone()));
            defaults::install(&mut restored_builder);
            defaults::mock_model_hosts(&mut restored_builder);
            defaults::tool_host(
                &mut restored_builder,
                Arc::new(ConfirmTool {
                    calls: restored_calls.clone(),
                }),
            );
            let restored_server = serve(restored_builder, ServerConfig::default())
                .await
                .unwrap();
            let restored_agent = restored_server.agent().unwrap();
            let restored_session = restored_agent
                .restore_session(sid.clone(), Default::default())
                .await
                .unwrap();
            restored_session.idle("main").await.unwrap();
            assert_eq!(restored_calls.load(Ordering::SeqCst), 0);

            let restored_history = chain_events(&restored_session, "main", ..).await.unwrap();
            let cancelled: Vec<_> = restored_history
                .iter()
                .filter_map(|event| match &event.kind {
                    EventKind::ApprovalCancelled(data) if data.approval_id == request_id => {
                        Some(data.clone())
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(
                cancelled.len(),
                1,
                "recovery must cancel the unsettled stopped approval: {restored_history:?}"
            );
            let first_turn = restored_history
                .iter()
                .find(|event| matches!(event.kind, EventKind::TurnStart(_)))
                .expect("recovered turn")
                .id
                .clone();
            let recall_args = serde_json::from_value(json!({"open": first_turn})).unwrap();
            let recall = dim_agent_capabilities::agent_loop::narrative::testing::Narrative::new(
                &restored_history,
            )
            .answer("later-turn", &recall_args);
            let ToolContent::Text(recall_text) = recall.content else {
                panic!("expected text recall content");
            };
            assert!(
                !recall_text.contains("rejected before crash recovery"),
                "recovered recall must omit rejected reason: {recall_text}"
            );
            assert!(
                recall_text.contains("approval cancelled:"),
                "recovered recall must report cancellation: {recall_text}"
            );

            restored_session.close().await.unwrap();
            restored_server.shutdown();
            restored_server.join().await.unwrap();
            snapshot_store.close().await.unwrap();
            snapshot_db.close().await.unwrap();

            let snapshot_reopen_calls = Arc::new(AtomicUsize::new(0));
            let snapshot_reopen_db = crate::storage::SqliteStorage::open(snapshot_path).unwrap();
            let snapshot_reopen_store =
                crate::storage::SqliteTimelineStore::new(snapshot_reopen_db.clone());
            let mut snapshot_reopen_builder = AgentBuilder::new(AgentConfig::default());
            snapshot_reopen_builder
                .timeline_store(TimelineStoreBinding::new(snapshot_reopen_store.clone()));
            defaults::install(&mut snapshot_reopen_builder);
            defaults::mock_model_hosts(&mut snapshot_reopen_builder);
            defaults::tool_host(
                &mut snapshot_reopen_builder,
                Arc::new(ConfirmTool {
                    calls: snapshot_reopen_calls.clone(),
                }),
            );
            let snapshot_reopen_server = serve(snapshot_reopen_builder, ServerConfig::default())
                .await
                .unwrap();
            let snapshot_reopen_session = snapshot_reopen_server
                .agent()
                .unwrap()
                .restore_session(sid.clone(), Default::default())
                .await
                .unwrap();
            snapshot_reopen_session.idle("main").await.unwrap();
            assert_eq!(snapshot_reopen_calls.load(Ordering::SeqCst), 0);
            let snapshot_reopen_history = chain_events(&snapshot_reopen_session, "main", ..)
                .await
                .unwrap();
            assert_eq!(
                snapshot_reopen_history
                    .iter()
                    .filter(|event| matches!(
                        &event.kind,
                        EventKind::ApprovalCancelled(data) if data.approval_id == request_id
                    ))
                    .count(),
                1,
                "reopening an already-recovered store must remain idempotent"
            );
            snapshot_reopen_session.close().await.unwrap();
            snapshot_reopen_server.shutdown();
            snapshot_reopen_server.join().await.unwrap();
            snapshot_reopen_store.close().await.unwrap();
            snapshot_reopen_db.close().await.unwrap();

            let reopened_calls = Arc::new(AtomicUsize::new(0));
            let reopened_db = crate::storage::SqliteStorage::open(live_path).unwrap();
            let reopened_store = crate::storage::SqliteTimelineStore::new(reopened_db.clone());
            let mut reopened_builder = AgentBuilder::new(AgentConfig::default());
            reopened_builder.timeline_store(TimelineStoreBinding::new(reopened_store.clone()));
            defaults::install(&mut reopened_builder);
            defaults::mock_model_hosts(&mut reopened_builder);
            defaults::tool_host(
                &mut reopened_builder,
                Arc::new(ConfirmTool {
                    calls: reopened_calls.clone(),
                }),
            );
            let reopened_server = serve(reopened_builder, ServerConfig::default())
                .await
                .unwrap();
            let reopened_agent = reopened_server.agent().unwrap();
            let reopened_session = reopened_agent
                .restore_session(sid, Default::default())
                .await
                .unwrap();
            reopened_session.idle("main").await.unwrap();
            assert_eq!(reopened_calls.load(Ordering::SeqCst), 0);

            let reopened_history = chain_events(&reopened_session, "main", ..).await.unwrap();
            assert!(
                reopened_history.iter().all(|event| !matches!(
                    &event.kind,
                    EventKind::ApprovalCancelled(data) if data.approval_id == accepted_id
                )),
                "completed accepted denial must not be cancelled on reopen"
            );
            assert!(
                reopened_history.iter().any(|event| matches!(
                    &event.kind,
                    EventKind::ApprovalRespond(data)
                        if data.approval_id == accepted_id
                            && data.decision == ApprovalDecision::Deny
                            && data.reason.as_deref() == Some("accepted denial survives reopen")
                )),
                "accepted denial reason must persist across reopen"
            );
            assert_eq!(
                last_tool_result(&reopened_history),
                (
                    "Tool execution denied by user: accepted denial survives reopen".into(),
                    Some(true)
                )
            );
            let accepted_turn = reopened_history
                .iter()
                .rev()
                .find(|event| matches!(event.kind, EventKind::TurnStart(_)))
                .expect("accepted denial turn")
                .id
                .clone();
            let accepted_recall_args =
                serde_json::from_value(json!({"open": accepted_turn})).unwrap();
            let accepted_recall =
                dim_agent_capabilities::agent_loop::narrative::testing::Narrative::new(
                    &reopened_history,
                )
                .answer("later-turn", &accepted_recall_args);
            let ToolContent::Text(accepted_recall_text) = accepted_recall.content else {
                panic!("expected text recall content");
            };
            assert!(
                accepted_recall_text
                    .contains("denied by the user: \"accepted denial survives reopen\""),
                "{accepted_recall_text}"
            );
            assert!(
                !accepted_recall_text.contains("rejected before crash recovery"),
                "{accepted_recall_text}"
            );

            reopened_session.close().await.unwrap();
            reopened_server.shutdown();
            reopened_server.join().await.unwrap();
            reopened_store.close().await.unwrap();
            reopened_db.close().await.unwrap();
        })
        .await
        .expect("recovered stopped approval snapshot flow completed");
    }
}
