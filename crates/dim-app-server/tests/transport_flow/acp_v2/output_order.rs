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

struct OpenThinking {
    end_thinking: bool,
    finish: Arc<Notify>,
}

impl ModelDriver for OpenThinking {
    fn invoke(
        &self,
        _: Arc<ModelRequest>,
        _: ModelConnection,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let finish = self.finish.clone();
        let end_thinking = self.end_thinking;
        Box::pin(async move {
            let prefix = stream::iter([
                Ok(ModelChunk::MessageStart {
                    message_id: "m".into(),
                }),
                Ok(ModelChunk::Thinking("α".into())),
                Ok(ModelChunk::Text("β".into())),
            ]);
            let rest = stream::once(async move {
                tokio::select! {
                    _ = finish.notified() => Ok(ModelChunk::Text("γ".into())),
                    _ = cancel.cancelled() => Err(HostError::Cancelled("stopped".into())),
                }
            });
            let mut stop = vec![Ok(ModelChunk::TextEnd)];
            if end_thinking {
                stop.push(Ok(ModelChunk::ThinkingEnd {
                    thinking: "α".into(),
                }));
            }
            stop.push(Ok(ModelChunk::MessageStop {
                message_id: "m".into(),
                reason: ModelStopReason::EndTurn,
            }));
            Ok(Box::pin(prefix.chain(rest).chain(stream::iter(stop))) as ModelStream)
        })
    }
}

async fn open_thinking(version: u8, end_thinking: bool) {
    let store = crate::deletion::Store::new();
    let finish = Arc::new(Notify::new());
    let model = OpenThinking {
        end_thinking,
        finish: finish.clone(),
    };
    let (server, agent) =
        launch_with_model(Arc::new(MockTools), Arc::new(model), store.config()).await;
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
    let (received, release) = dim_acp::lookup_gate::install(format!("text-progress:{id}"));
    let request = peer
        .send(
            "session/prompt",
            json!({"sessionId":id,"prompt":[{"type":"text","text":"go"}]}),
        )
        .await;
    if version == 2 {
        peer.accepted(request).await;
    }
    settled("text reached gateway", received).await.unwrap();
    release.send(()).unwrap();
    peer.ok("session/list", json!({})).await;
    let output = |peer: &Peer| {
        let mut chars = Vec::new();
        for update in &peer.updates {
            let thought = match update["sessionUpdate"].as_str() {
                Some("agent_thought_chunk") => true,
                Some("agent_message_chunk") => false,
                _ => continue,
            };
            chars.extend(
                update["content"]["text"]
                    .as_str()
                    .unwrap()
                    .chars()
                    .map(|ch| (thought, ch)),
            );
        }
        chars
    };
    let early = output(&peer);
    finish.notify_one();
    if version == 1 {
        assert_eq!(
            peer.reply(request).await["result"]["stopReason"],
            "end_turn"
        );
    } else {
        peer.ended(1).await;
    }
    let session = agent.get_session(id).unwrap();
    let events = branch_events(&session, "main", ..).await.unwrap();
    let mut stored = Vec::new();
    for event in events {
        match &event.kind {
            EventKind::Text(data) => stored.extend(data.delta.chars().map(|ch| (false, ch))),
            EventKind::Thinking(data) => stored.extend(data.delta.chars().map(|ch| (true, ch))),
            _ => {}
        }
    }
    let mut expected = vec![(false, 'β'), (false, 'γ')];
    if end_thinking {
        expected.push((true, 'α'));
    }
    assert_eq!(stored, expected);
    assert_eq!(output(&peer), stored);
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
    assert_eq!(early, [(false, 'β')]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v1_streams_text_before_open_thinking_ends() {
    open_thinking(1, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_streams_text_before_open_thinking_ends() {
    open_thinking(2, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v1_streams_text_when_open_thinking_never_ends() {
    open_thinking(1, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_streams_text_when_open_thinking_never_ends() {
    open_thinking(2, false).await;
}

struct Controlled(mpsc::UnboundedSender<mpsc::UnboundedSender<ModelChunk>>);

impl ModelDriver for Controlled {
    fn invoke(
        &self,
        _: Arc<ModelRequest>,
        _: ModelConnection,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.0.send(tx).unwrap();
        Box::pin(async move {
            let stream = stream::unfold((rx, cancel), |(mut rx, cancel)| async move {
                tokio::select! {
                    _ = cancel.cancelled() => None,
                    value = rx.recv() => value.map(|chunk| (Ok(chunk), (rx, cancel))),
                }
            });
            Ok(Box::pin(stream) as ModelStream)
        })
    }
}

async fn send_preview(
    id: &str,
    tx: &mpsc::UnboundedSender<ModelChunk>,
    chunk: ModelChunk,
    omit: bool,
) {
    let key = if omit {
        "omit-text-progress"
    } else {
        "text-progress"
    };
    let (received, release) = dim_acp::lookup_gate::install(format!("{key}:{id}"));
    tx.send(chunk).unwrap();
    settled("text reached gateway", received).await.unwrap();
    release.send(()).unwrap();
}

fn received_chars(peer: &Peer) -> Vec<(bool, char)> {
    peer.updates
        .iter()
        .filter_map(|u| {
            let thought = match u["sessionUpdate"].as_str()? {
                "agent_thought_chunk" => true,
                "agent_message_chunk" => false,
                _ => return None,
            };
            Some(
                u["content"]["text"]
                    .as_str()
                    .unwrap()
                    .chars()
                    .map(move |ch| (thought, ch)),
            )
        })
        .flatten()
        .collect()
}

enum DelayedOutput {
    Thinking { omit: bool },
    Tool,
}

async fn delayed_output(version: u8, delayed: DelayedOutput) {
    let store = crate::deletion::Store::new();
    let (calls, mut invocations) = mpsc::unbounded_channel();
    let mut config = store.config();
    config.session_defaults.tools = Some(vec!["echo".into()]);
    config.session_defaults.permission_policy.allowed_tools = vec!["echo".into()];
    let (server, agent) =
        launch_with_model(Arc::new(MockTools), Arc::new(Controlled(calls)), config).await;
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

    let kind = match delayed {
        DelayedOutput::Thinking { .. } => "step/thinking",
        DelayedOutput::Tool => "step/tool-use",
    };
    let mut held = dim_app_server::storage::timeline_testing::hold_publication(id, "main", kind);
    let request = peer
        .send(
            "session/prompt",
            json!({"sessionId":id,"prompt":[{"type":"text","text":"go"}]}),
        )
        .await;
    if version == 2 {
        peer.accepted(request).await;
    }

    let tx = invocations.recv().await.unwrap();
    tx.send(ModelChunk::MessageStart {
        message_id: "m".into(),
    })
    .unwrap();
    match delayed {
        DelayedOutput::Thinking { omit } => {
            tx.send(ModelChunk::Thinking("α".into())).unwrap();
            tx.send(ModelChunk::ThinkingEnd {
                thinking: "α".into(),
            })
            .unwrap();
            settled("first thought", held.arrived()).await;
            send_preview(id, &tx, ModelChunk::Text("β".into()), false).await;
            tx.send(ModelChunk::TextEnd).unwrap();
            send_preview(id, &tx, ModelChunk::Thinking("γ".into()), omit).await;
        }
        DelayedOutput::Tool => {
            tx.send(ModelChunk::ToolStart {
                id: "call".into(),
                name: "echo".into(),
            })
            .unwrap();
            tx.send(ModelChunk::ToolUse(ToolCall {
                id: "call".into(),
                name: "echo".into(),
                input: serde_json::from_value(json!({"text":"ok"})).unwrap(),
            }))
            .unwrap();
            settled("tool use", held.arrived()).await;
        }
    }
    send_preview(id, &tx, ModelChunk::Text("δ".into()), false).await;
    peer.ok("session/list", json!({})).await;
    let early = received_chars(&peer);
    held.release();
    peer.wait_update(|u| {
        u["sessionUpdate"] == "agent_message_chunk"
            && u["content"]["text"]
                .as_str()
                .is_some_and(|s| s.contains('δ'))
    })
    .await;
    let streaming = received_chars(&peer);
    tx.send(ModelChunk::TextEnd).unwrap();
    let reason = match delayed {
        DelayedOutput::Thinking { .. } => {
            tx.send(ModelChunk::ThinkingEnd {
                thinking: "γ".into(),
            })
            .unwrap();
            ModelStopReason::EndTurn
        }
        DelayedOutput::Tool => {
            assert!(
                peer.updates
                    .iter()
                    .any(|u| u["sessionUpdate"] == "tool_call_update"
                        && u["rawInput"]["text"] == "ok"),
                "{:?}",
                peer.updates
            );
            ModelStopReason::ToolUse
        }
    };
    tx.send(ModelChunk::MessageStop {
        message_id: "m".into(),
        reason,
    })
    .unwrap();
    drop(tx);
    if matches!(delayed, DelayedOutput::Tool) {
        let next = invocations.recv().await.unwrap();
        next.send(ModelChunk::MessageStart {
            message_id: "next".into(),
        })
        .unwrap();
        next.send(ModelChunk::Text("ε".into())).unwrap();
        next.send(ModelChunk::MessageStop {
            message_id: "next".into(),
            reason: ModelStopReason::EndTurn,
        })
        .unwrap();
    }
    if version == 1 {
        assert_eq!(
            peer.reply(request).await["result"]["stopReason"],
            "end_turn"
        );
    } else {
        peer.ended(1).await;
    }
    let session = agent.get_session(id).unwrap();
    let events = branch_events(&session, "main", ..).await.unwrap();
    let mut stored = Vec::new();
    for event in events {
        match &event.kind {
            EventKind::Text(data) => stored.extend(data.delta.chars().map(|ch| (false, ch))),
            EventKind::Thinking(data) => stored.extend(data.delta.chars().map(|ch| (true, ch))),
            _ => {}
        }
    }

    let actual = received_chars(&peer);
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
    assert!(early.is_empty(), "text before publication: {early:?}");
    match delayed {
        DelayedOutput::Thinking { .. } => {
            assert_eq!(
                stored,
                [(true, 'α'), (false, 'β'), (false, 'δ'), (true, 'γ')]
            );
            assert_eq!(streaming, stored[..3]);
        }
        DelayedOutput::Tool => {
            assert_eq!(stored, [(false, 'δ'), (false, 'ε')]);
            assert_eq!(streaming, stored[..1]);
        }
    }
    assert_eq!(actual, stored);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v1_waits_for_the_first_thought_while_another_is_open() {
    delayed_output(1, DelayedOutput::Thinking { omit: false }).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v1_waits_for_the_first_thought_without_the_intermediate_preview() {
    delayed_output(1, DelayedOutput::Thinking { omit: true }).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_waits_for_the_first_thought_while_another_is_open() {
    delayed_output(2, DelayedOutput::Thinking { omit: false }).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_waits_for_the_first_thought_without_the_intermediate_preview() {
    delayed_output(2, DelayedOutput::Thinking { omit: true }).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v1_streams_text_after_a_tool_in_the_same_response() {
    delayed_output(1, DelayedOutput::Tool).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_streams_text_after_a_tool_in_the_same_response() {
    delayed_output(2, DelayedOutput::Tool).await;
}

async fn held_session(
    version: u8,
    store: &crate::deletion::Store,
    model: Controlled,
    gate: &crate::barrier::BroadcastHold,
) -> (RunningServer, Peer, String) {
    let mut config = store.config();
    config.session_defaults.tools = Some(vec!["echo".into()]);
    config.session_defaults.permission_policy.allowed_tools = vec!["echo".into()];
    let server = launch_inner_with_model(
        Arc::new(MockTools),
        Some(Arc::new(model)),
        config,
        dim_app_server::collaboration::install,
        |builder| gate.install(builder),
    )
    .await
    .unwrap();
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
    (
        server,
        peer,
        opened["sessionId"].as_str().unwrap().to_owned(),
    )
}

async fn delayed_previous_turn(version: u8) {
    use dim_agent_types::InputMode;
    let store = crate::deletion::Store::new();
    let (calls, mut invocations) = mpsc::unbounded_channel();
    let gate = crate::barrier::BroadcastHold::new("step/model-output-end");
    let (server, mut peer, id) = held_session(version, &store, Controlled(calls), &gate).await;
    let id = id.as_str();
    let session = server.agent().unwrap().get_session(id).unwrap();
    session
        .submit("first".into(), InputMode::Queue, "main")
        .await
        .unwrap();
    let first = invocations.recv().await.unwrap();
    first
        .send(ModelChunk::MessageStart {
            message_id: "one".into(),
        })
        .unwrap();
    send_preview(id, &first, ModelChunk::Text("A".into()), false).await;
    first
        .send(ModelChunk::MessageStop {
            message_id: "one".into(),
            reason: ModelStopReason::EndTurn,
        })
        .unwrap();
    drop(first);
    settled("previous model end", gate.entered()).await;
    session.idle("main").await.unwrap();
    let mut thought =
        dim_app_server::storage::timeline_testing::hold_publication(id, "main", "step/thinking");
    session
        .submit("second".into(), InputMode::Queue, "main")
        .await
        .unwrap();
    let second = invocations.recv().await.unwrap();
    second
        .send(ModelChunk::MessageStart {
            message_id: "two".into(),
        })
        .unwrap();
    second.send(ModelChunk::Thinking("α".into())).unwrap();
    second
        .send(ModelChunk::ThinkingEnd {
            thinking: "α".into(),
        })
        .unwrap();
    settled("next thought", thought.arrived()).await;
    let line = session.line("main").unwrap();
    let timeline = line.timeline();
    let through = timeline.committed();
    thought.release();
    timeline.published(through).await.unwrap();
    send_preview(id, &second, ModelChunk::Text("β".into()), false).await;
    drop(gate);
    peer.wait_update(|u| u["sessionUpdate"] == "agent_thought_chunk")
        .await;
    peer.ok("session/list", json!({})).await;
    let expected = [(false, 'A'), (true, 'α'), (false, 'β')];
    assert_eq!(received_chars(&peer), expected);
    second
        .send(ModelChunk::MessageStop {
            message_id: "two".into(),
            reason: ModelStopReason::EndTurn,
        })
        .unwrap();
    drop(second);
    session.idle("main").await.unwrap();
    if version == 2 {
        peer.ended(2).await;
    }
    assert_eq!(received_chars(&peer), expected);
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v1_streams_the_next_preview_before_the_model_resumes() {
    delayed_previous_turn(1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_streams_the_next_preview_before_the_model_resumes() {
    delayed_previous_turn(2).await;
}

async fn delayed_steering(version: u8) {
    use dim_agent_types::InputMode;
    let store = crate::deletion::Store::new();
    let (calls, mut invocations) = mpsc::unbounded_channel();
    let gate = crate::barrier::BroadcastHold::new("step/thinking");
    let (server, mut peer, id) = held_session(version, &store, Controlled(calls), &gate).await;
    let id = id.as_str();
    let session = server.agent().unwrap().get_session(id).unwrap();
    session
        .submit("first".into(), InputMode::Queue, "main")
        .await
        .unwrap();
    let first = invocations.recv().await.unwrap();
    for chunk in [
        ModelChunk::MessageStart {
            message_id: "one".into(),
        },
        ModelChunk::Thinking("α".into()),
        ModelChunk::ThinkingEnd {
            thinking: "α".into(),
        },
    ] {
        first.send(chunk).unwrap();
    }
    settled("first thought", gate.entered()).await;
    send_preview(id, &first, ModelChunk::Text("β".into()), false).await;
    let steer = if version == 2 {
        Some(peer.send("session/prompt", prompt(id, "follow")).await)
    } else {
        session
            .submit("follow".into(), InputMode::Steer, "main")
            .await
            .unwrap();
        None
    };
    let mut dispatched = session.dispatch_watch("main").unwrap();
    let input = settled("steer applied", async {
        loop {
            let events = branch_events(&session, "main", ..).await.unwrap();
            if let Some(id) = events.iter().find_map(|e| match &e.kind {
                EventKind::InputApplied(d) if d.mode == Some(InputMode::Steer) => {
                    Some(d.input_id.clone())
                }
                _ => None,
            }) {
                break id;
            }
            dispatched.changed().await.unwrap();
        }
    })
    .await;
    let call = ToolCall {
        id: "call".into(),
        name: "echo".into(),
        input: serde_json::from_value(json!({"text":"ok"})).unwrap(),
    };
    for chunk in [
        ModelChunk::TextEnd,
        ModelChunk::ToolStart {
            id: call.id.clone(),
            name: call.name.clone(),
        },
        ModelChunk::ToolUse(call),
        ModelChunk::MessageStop {
            message_id: "one".into(),
            reason: ModelStopReason::ToolUse,
        },
    ] {
        first.send(chunk).unwrap();
    }
    drop(first);
    let second = settled("next request", invocations.recv()).await.unwrap();
    second
        .send(ModelChunk::MessageStart {
            message_id: "two".into(),
        })
        .unwrap();
    send_preview(id, &second, ModelChunk::Text("γ".into()), false).await;
    drop(gate);
    if let Some(request) = steer {
        assert_eq!(peer.accepted(request).await, input);
    }
    peer.wait_update(|u| {
        u["sessionUpdate"] == "agent_message_chunk" && u["content"]["text"] == "γ"
    })
    .await;
    peer.wait_update(|u| u["sessionUpdate"] == "tool_call_update" && u["status"] == "completed")
        .await;
    peer.ok("session/list", json!({})).await;
    let streaming = peer.updates.len();
    second
        .send(ModelChunk::MessageStop {
            message_id: "two".into(),
            reason: ModelStopReason::EndTurn,
        })
        .unwrap();
    drop(second);
    session.idle("main").await.unwrap();
    if version == 2 {
        peer.ended(1).await;
    }
    let events = branch_events(&session, "main", ..).await.unwrap();
    let stored = events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::Text(d) => Some(d.delta.as_str()),
            EventKind::Thinking(d) => Some(d.delta.as_str()),
            EventKind::ToolResult(_) => Some("result"),
            EventKind::InputConsumed(d) if d.input_id == input => Some("follow"),
            _ => None,
        })
        .collect::<Vec<_>>();
    let order = |updates: &[Value]| {
        updates
            .iter()
            .filter_map(|u| match u["sessionUpdate"].as_str()? {
                "agent_thought_chunk" | "agent_message_chunk" => Some(u["content"]["text"].clone()),
                "user_message_chunk" if u["content"]["text"] == "follow" => {
                    Some(u["content"]["text"].clone())
                }
                "user_message" if u["messageId"] == input => Some(u["content"][0]["text"].clone()),
                "tool_call_update" if u["status"] == "completed" => Some(json!("result")),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(stored, ["α", "β", "result", "follow", "γ"]);
    assert_eq!(order(&peer.updates[..streaming]), stored);
    assert_eq!(order(&peer.updates), stored);
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v1_waits_for_steering_consumed_by_the_second_request() {
    delayed_steering(1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_waits_for_steering_consumed_by_the_second_request() {
    delayed_steering(2).await;
}
