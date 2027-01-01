use super::*;
use dim_agent_capabilities::host::{ModelChunk, ModelStopReason};
use futures_util::StreamExt;
use tokio::sync::Notify;

const PNG: &str = concat!(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADE",
    "lEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC"
);

#[derive(Default)]
struct Stream {
    proceed: Arc<Notify>,
    requests: std::sync::Mutex<Vec<Arc<ModelRequest>>>,
}

impl ModelDriver for Stream {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        connection: ModelConnection,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let mut requests = self.requests.lock().unwrap();
        requests.push(request.clone());
        if requests.len() > 1 {
            return defaults::adapters::EchoModel.invoke(request, connection, cancel);
        }
        let proceed = self.proceed.clone();
        Box::pin(async move {
            let message_id = "stream".to_string();
            let start = futures_util::stream::iter([
                Ok(ModelChunk::MessageStart {
                    message_id: message_id.clone(),
                }),
                Ok(ModelChunk::Text("begin".into())),
            ]);
            let end = futures_util::stream::once(async move {
                proceed.notified().await;
                Ok(ModelChunk::TextEnd)
            });
            let call = ToolCall {
                id: "one".into(),
                name: "confirm".into(),
                input: Default::default(),
            };
            let tool = futures_util::stream::iter([
                Ok(ModelChunk::ToolStart {
                    id: call.id.clone(),
                    name: call.name.clone(),
                }),
                Ok(ModelChunk::ToolUse(call)),
                Ok(ModelChunk::MessageStop {
                    message_id,
                    reason: ModelStopReason::ToolUse,
                }),
            ]);
            Ok(Box::pin(start.chain(end).chain(tool)) as ModelStream)
        })
    }
}

fn order(updates: &[Value]) -> Vec<String> {
    let mut ids = Vec::new();
    for update in updates {
        if let Some(id) = update["messageId"]
            .as_str()
            .or(update["toolCallId"].as_str())
            && !ids.iter().any(|seen| seen == id)
        {
            ids.push(id.to_owned());
        }
    }
    ids
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steering_during_streaming_and_a_tool_reaches_one_request_in_live_and_replay_order() {
    let store = crate::deletion::Store::new();
    let gate = Arc::new(HeldTool::default());
    let model = Arc::new(Stream::default());
    let server = launch_inner_with_model(
        gate.clone(),
        Some(model.clone()),
        store.config(),
        dim_app_server::collaboration::install,
        dim_agent_attachments::install,
    )
    .await
    .unwrap();
    let mut native = Client::new_version(&server, false, 3).await;
    let mut create = create(json!(["confirm"]));
    create["cwd"] = json!(store.0);
    create["permissionPolicy"] = json!({"preset":"full-access"});
    let (mut peer, id) = Peer::interactive(&server, &mut native, create, json!({})).await;
    let first = peer.ok("session/prompt", prompt(&id, "open")).await;
    peer.wait_update(|u| u["sessionUpdate"] == "agent_message_chunk")
        .await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let turn = session.state("main").unwrap().turn_id.unwrap();
    assert!(
        !branch_events(&session, "main", ..)
            .await
            .unwrap()
            .iter()
            .any(|e| matches!(e.kind, EventKind::Text(_)))
    );
    let correction = peer.ok("session/prompt", prompt(&id, "correction")).await;
    model.proceed.notify_one();
    settled("tool started", gate.started.notified()).await;
    let mut image = prompt(&id, "picture");
    image["prompt"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"image","mimeType":"image/png","data":PNG}));
    let second = peer.ok("session/prompt", image).await;
    let third = peer.ok("session/prompt", prompt(&id, "closing note")).await;
    let follow = [&correction, &second, &third].map(|r| r["messageId"].as_str().unwrap());
    assert!(
        peer.updates
            .iter()
            .all(|u| !follow.iter().any(|id| u["messageId"] == *id))
    );
    let mut observer = Peer::observe_files(&server, &id, &store.0).await;
    gate.release.notify_one();
    peer.ended(1).await;
    observer.ended(1).await;
    assert_eq!(peer.states(), ["running", "idle"]);
    let events = branch_events(&session, "main", ..).await.unwrap();
    let turns: Vec<_> = events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::ModelStart(d) => Some(d.turn_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(turns, [turn.as_str(), turn.as_str()]);
    let consumed: Vec<_> = events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::InputConsumed(d) if follow.contains(&d.input_id.as_str()) => {
                Some(d.input_id.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(consumed, follow);
    let second_request = model.requests.lock().unwrap()[1].clone();
    let messages = serde_json::to_string(&second_request.messages).unwrap();
    let positions = ["confirmed", "correction", "picture", "closing note"].map(|text| {
        assert_eq!(messages.matches(text).count(), 1, "{text}");
        messages.find(text).unwrap()
    });
    assert!(positions.is_sorted());
    assert_eq!(
        second_request
            .messages
            .iter()
            .flat_map(|message| match &message.content {
                dim_agent_types::MessageContent::Parts(parts) => parts.as_slice(),
                dim_agent_types::MessageContent::Text(_) => &[],
            })
            .filter(|part| matches!(part, dim_agent_types::MessagePart::Image { .. }))
            .count(),
        1
    );
    observer
        .wait_update(|u| u["messageId"] == follow[1] && u["content"][1]["data"] == PNG)
        .await;
    for (view, images) in [(&peer, 1), (&observer, 2)] {
        let ids: Vec<_> = view
            .updates
            .iter()
            .filter(|u| {
                u["sessionUpdate"] == "user_message" && u["messageId"] != first["messageId"]
            })
            .filter_map(|u| u["messageId"].as_str())
            .collect();
        assert_eq!(ids.iter().filter(|&&id| id == follow[1]).count(), images);
        assert_eq!(&ids[..2], &follow[..2]);
        assert_eq!(
            ids.iter()
                .filter(|&&id| id != follow[1])
                .copied()
                .collect::<Vec<_>>(),
            [follow[0], follow[2]]
        );
    }
    assert!(
        peer.updates
            .iter()
            .any(|u| u["messageId"] == follow[1] && u["content"][1]["data"] == PNG)
    );
    let live = order(&peer.updates);
    peer.updates.clear();
    peer.ok(
        "session/resume",
        json!({"sessionId":id,"cwd":store.0,"replayFrom":{"type":"start"}}),
    )
    .await;
    assert_eq!(order(history(&peer.updates)), live);
    assert!(
        peer.updates
            .iter()
            .any(|u| u["messageId"] == follow[1] && u["content"][1]["data"] == PNG)
    );
    observer.finish().await;
    peer.finish().await;
    drop(native);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steering_survives_session_cancellation_until_the_next_message() {
    for shared in [false, true] {
        let mut f = Fixture::start().await;
        let mut opener = Peer::observe_files(&f.server, &f.id, &f.store.0).await;
        let mut first = if shared {
            opener.ok("session/prompt", prompt(&f.id, "open")).await;
            f.call().await
        } else {
            f.hold().await
        };
        f.peer.wait_update(|u| u["state"] == "running").await;
        let req = f.send("pending").await;
        let mid = f.peer.accepted(req).await;
        f.peer
            .notify("session/cancel", json!({"sessionId":f.id}))
            .await;
        settled("interrupted model", first.closed()).await;
        f.peer.ended(1).await;
        assert_eq!(f.peer.updates.last().unwrap()["stopReason"], "cancelled");
        let session = f.session();
        session.idle("main").await.unwrap();
        let consumed = |e: &Arc<dim_agent_types::AgentEvent>| matches!(&e.kind,EventKind::InputConsumed(d) if d.input_id==mid);
        assert!(
            !branch_events(&session, "main", ..)
                .await
                .unwrap()
                .iter()
                .any(consumed)
        );
        assert!(f.calls.try_recv().is_err());
        assert_eq!(
            f.peer
                .updates
                .iter()
                .filter(|u| u["messageId"] == mid)
                .count(),
            1
        );
        let next = f.send("resume").await;
        let next = f.peer.accepted(next).await;
        f.call().await.send(Ok(())).unwrap();
        f.peer.ended(2).await;
        let events = branch_events(&session, "main", ..).await.unwrap();
        assert_eq!(events.iter().filter(|e| consumed(e)).count(), 1);
        let pos = events.iter().position(consumed).unwrap();
        assert!(
            events[pos + 1..]
                .iter()
                .take_while(|e| !matches!(e.kind, EventKind::ModelStart(_)))
                .any(|e| matches!(&e.kind,EventKind::InputConsumed(d) if d.input_id==next))
        );
        assert_eq!(
            f.peer
                .updates
                .iter()
                .filter(|u| u["messageId"] == mid)
                .count(),
            1
        );
        opener.ended(2).await;
        opener.finish().await;
        f.finish().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steering_keeps_an_approval_or_question_open() {
    let store = crate::deletion::Store::new();
    let (server, _) = launch_with(
        Arc::new(ConfirmTool {
            calls: Arc::new(AtomicUsize::new(0)),
            seen: Arc::new(Mutex::new(Vec::new())),
        }),
        store.config(),
        dim_agent_questions::install,
    )
    .await;
    let mut native = Client::new_version(&server, false, 3).await;
    let mut create = create(json!(["confirm", "ask_user"]));
    create["cwd"] = json!(store.0);
    create["interactive"] = json!(true);
    create["permissionPolicy"] = json!({"preset":"workspace-write","allowedTools":["ask_user"]});
    let (mut peer, id) = Peer::interactive(&server, &mut native, create, json!({"form":{}})).await;
    let session = server.agent().unwrap().get_session(&id).unwrap();
    for (text, method, result) in [
        (
            "tool:confirm {}",
            "session/request_permission",
            json!({"outcome":{"outcome":"selected","optionId":"allow_once"}}),
        ),
        (
            r#"tool:ask_user {"questions":[{"question":"Which?","options":[{"label":"A"},{"label":"B"}]}]}"#,
            "elicitation/create",
            json!({"action":"accept","content":{"q0":"A"}}),
        ),
    ] {
        let [interaction] = peer.interactions(&id, text, method).await;
        let mid = peer.ok("session/prompt", prompt(&id, method)).await;
        assert_eq!(peer.states(), ["running", "requires_action"]);
        assert!(
            peer.updates
                .iter()
                .all(|u| u["messageId"] != mid["messageId"])
        );
        peer.answer_interaction(&interaction, result).await;
        peer.ended(1).await;
        assert_eq!(
            peer.states(),
            ["running", "requires_action", "running", "idle"]
        );
        let events = branch_events(&session, "main", ..).await.unwrap();
        let result = events
            .iter()
            .rposition(|e| matches!(e.kind, EventKind::ToolResult(_)))
            .unwrap();
        let next = events
            .iter()
            .rposition(|e| matches!(e.kind, EventKind::ModelStart(_)))
            .unwrap();
        assert!(events[result + 1..next].iter().any(
            |e| matches!(&e.kind,EventKind::InputConsumed(d) if mid["messageId"]==d.input_id)
        ));
    }
    peer.finish().await;
    drop(native);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steering_rebuilds_unread_messages_on_resume_and_branch_return() {
    let mut f = Fixture::start().await;
    let mut native = Client::new_version(&f.server, false, 3).await;
    let session = f.session();
    f.model.1.store(false, Ordering::SeqCst);
    let branch=native.rpc("session.branch_create",json!({"sessionId":f.id,"parentBranchId":"main","at":session.sequence("main").unwrap(),"prompt":"branch"})).await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    f.model.1.store(true, Ordering::SeqCst);
    let call = f.hold().await;
    f.peer.wait_update(|u| u["state"] == "running").await;
    let follow = f.send("follow").await;
    let mid = f.peer.accepted(follow).await;
    let mut resumed = Peer::observe_files(&f.server, &f.id, &f.store.0).await;
    let mut replay = Peer::connect(&f.server).await;
    replay.initialize().await;
    replay.ok("session/resume", f.replay_request()).await;
    for target in [child, "main"] {
        assert_ok(
            &native
                .rpc(
                    "session.branch_set_default",
                    json!({"sessionId":f.id,"branchId":target}),
                )
                .await,
        );
        for peer in [&mut f.peer, &mut resumed, &mut replay] {
            if target == child {
                peer.ended(1).await;
                assert!(!peer.updates.iter().any(|u| u["messageId"] == mid));
                peer.updates.clear();
            } else {
                peer.wait_update(|u| u["state"] == "running").await;
            }
        }
    }
    let mut fresh = Peer::observe_files(&f.server, &f.id, &f.store.0).await;
    for peer in [&f.peer, &resumed, &replay, &fresh] {
        assert!(!peer.updates.iter().any(|u| u["messageId"] == mid));
    }
    call.send(Ok(())).unwrap();
    f.call().await.send(Ok(())).unwrap();
    for peer in [&mut f.peer, &mut resumed, &mut replay, &mut fresh] {
        peer.ended(1).await;
        assert_eq!(
            peer.updates
                .iter()
                .filter(|u| u["messageId"] == mid && u["content"][0]["text"] == "follow")
                .count(),
            1
        );
    }
    resumed.finish().await;
    replay.finish().await;
    fresh.finish().await;
    drop(native);
    f.finish().await;
}
