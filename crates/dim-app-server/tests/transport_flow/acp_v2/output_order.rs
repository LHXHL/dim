use super::*;
use dim_agent_capabilities::host::{ModelChunk, ModelStopReason};
use futures_util::stream;
use tokio::sync::Notify;

struct Streaming {
    use_tool: AtomicBool,
    finish: Arc<Notify>,
}

impl ModelDriver for Streaming {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        connection: ModelConnection,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        if self.use_tool.swap(false, Ordering::SeqCst) {
            return defaults::adapters::EchoModel.invoke(request, connection, cancel);
        }
        let finish = self.finish.clone();
        Box::pin(async move {
            let prefix = stream::iter([
                Ok(ModelChunk::MessageStart {
                    message_id: "m".into(),
                }),
                Ok(ModelChunk::Thinking("α".into())),
                Ok(ModelChunk::ThinkingEnd {
                    thinking: "α".into(),
                }),
                Ok(ModelChunk::Text("β".into())),
            ]);
            let suffix = stream::once(async move {
                tokio::select! {
                    _ = finish.notified() => Ok(ModelChunk::Text("γ".into())),
                    _ = cancel.cancelled() => Err(HostError::Cancelled("stopped".into())),
                }
            });
            let stop = stream::iter([Ok(ModelChunk::MessageStop {
                message_id: "m".into(),
                reason: ModelStopReason::EndTurn,
            })]);
            Ok(Box::pin(prefix.chain(suffix).chain(stop)) as ModelStream)
        })
    }
}

async fn delayed_thinking(version: u8, after_tool: bool) {
    let store = crate::deletion::Store::new();
    let finish = Arc::new(Notify::new());
    let mut config = store.config();
    config.session_defaults.tools = Some(vec!["echo".into()]);
    config.session_defaults.permission_policy.allowed_tools = vec!["echo".into()];
    let model = Streaming {
        use_tool: AtomicBool::new(after_tool),
        finish: finish.clone(),
    };
    let (server, _) = launch_with_model(Arc::new(MockTools), Arc::new(model), config).await;
    let mut peer = Peer::connect(&server).await;
    let opened = if version == 1 {
        peer.ok(
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":{}}),
        )
        .await;
        peer.ok("session/new", json!({"cwd":store.0,"mcpServers":[]}))
            .await
    } else {
        peer.initialize().await;
        peer.ok("session/new", json!({"cwd":store.0})).await
    };
    let id = opened["sessionId"].as_str().unwrap();
    let mut held =
        dim_app_server::storage::timeline_testing::hold_publication(id, "main", "step/thinking");
    let (received, release) = dim_acp::lookup_gate::install(format!("text-progress:{id}"));
    let prompt = if after_tool {
        r#"tool:echo {"text":"ok"}"#
    } else {
        "go"
    };
    let request = peer
        .send(
            "session/prompt",
            json!({"sessionId":id,"prompt":[{"type":"text","text":prompt}]}),
        )
        .await;
    if version == 2 {
        peer.accepted(request).await;
    }
    settled("thinking write", held.arrived()).await;
    settled("text reached gateway", received).await.unwrap();
    held.release();
    release.send(()).unwrap();
    peer.wait_update(|u| u["sessionUpdate"] == "agent_message_chunk")
        .await;
    if after_tool {
        let result = peer
            .updates
            .iter()
            .position(|u| u["sessionUpdate"] == "tool_call_update" && u["status"] == "completed")
            .expect("tool result");
        assert!(peer.updates[..=result].iter().all(|u| {
            u["sessionUpdate"] != "agent_thought_chunk"
                && u["sessionUpdate"] != "agent_message_chunk"
        }));
    }
    let chunks = |peer: &Peer| {
        peer.updates
            .iter()
            .filter_map(|u| {
                let kind = u["sessionUpdate"].as_str()?;
                matches!(kind, "agent_thought_chunk" | "agent_message_chunk")
                    .then(|| json!([kind, u["content"]["text"]]))
            })
            .collect::<Vec<_>>()
    };
    let mut expected = vec![
        json!(["agent_thought_chunk", "α"]),
        json!(["agent_message_chunk", "β"]),
    ];
    assert_eq!(chunks(&peer), expected);
    finish.notify_one();
    if version == 1 {
        assert_eq!(
            peer.reply(request).await["result"]["stopReason"],
            "end_turn"
        );
    } else {
        peer.ended(1).await;
    }
    expected.push(json!(["agent_message_chunk", "γ"]));
    assert_eq!(chunks(&peer), expected);
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v1_streams_text_after_delayed_thinking() {
    delayed_thinking(1, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_streams_text_after_delayed_thinking() {
    delayed_thinking(2, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v1_streams_the_next_reply_after_a_tool_result() {
    delayed_thinking(1, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_streams_the_next_reply_after_a_tool_result() {
    delayed_thinking(2, true).await;
}
