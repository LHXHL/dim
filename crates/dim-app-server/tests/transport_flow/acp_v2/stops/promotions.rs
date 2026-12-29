use super::*;

async fn promote(other: &mut Client, session: &str, input: &Value, text: &str) -> String {
    let reply = other
        .rpc(
            "session.input.withdraw",
            json!({
                "sessionId":session,"branchId":"main","inputId":input,
                "steer":{"content":[{"type":"text","text":text}]}
            }),
        )
        .await;
    assert_ok(&reply);
    reply["result"]["steer"]["inputId"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn queue(f: &mut Fixture, relay: &mut OrderedRelay, text: &str) -> (u64, Value, Value) {
    let req = f.send(text).await;
    let (submit, send) = relay.next("session.submit").await;
    send.send(()).unwrap();
    let reply = relay.response_for(&submit["id"]).await;
    assert_ok(&reply);
    (
        req,
        submit["params"]["submissionId"].clone(),
        reply["result"]["event"]["id"].clone(),
    )
}

async fn answer_stop(
    relay: &mut OrderedRelay,
    (stop, send): (Value, oneshot::Sender<()>),
    sid: &Value,
    expected: &str,
) {
    assert_eq!(&stop["params"]["submissionId"], sid);
    send.send(()).unwrap();
    let reply = relay.response_for(&stop["id"]).await;
    assert_eq!(reply["result"]["outcome"], expected, "{reply}");
}

#[derive(PartialEq)]
enum Action {
    Cancel,
    Complete,
    Close,
    Requests,
}

async fn promoted_pair(action: Action) {
    let (mut f, mut relay, mut other, gate) = compacting_fixture().await;
    let session = f.session();
    let from = session.sequence("main").unwrap();
    let a = queue(&mut f, &mut relay, "first").await;
    let b = queue(&mut f, &mut relay, "second").await;
    f.peer.ok("session/list", json!({})).await;
    let mut stops = Vec::new();
    if action == Action::Requests {
        for (req, sid, _) in [&b, &a] {
            f.peer
                .notify("$/cancel_request", json!({"requestId":req}))
                .await;
            let stop = relay.next("session.stop").await;
            assert_eq!(stop.0["params"]["submissionId"], *sid);
            stops.push(stop);
        }
    }
    let mut promoted = Vec::new();
    for ((req, _, mid), text) in [(&a, "first"), (&b, "second")] {
        let message = promote(&mut other, &f.id, mid, text).await;
        assert_eq!(f.peer.accepted(*req).await, message);
        promoted.push(message);
    }
    let close = match action {
        Action::Close => Some(
            f.peer
                .send("session/close", json!({"sessionId":f.id}))
                .await,
        ),
        Action::Requests => None,
        _ => {
            f.peer
                .notify("session/cancel", json!({"sessionId":f.id}))
                .await;
            None
        }
    };
    while stops.len() < 2 {
        stops.push(relay.next("session.stop").await);
    }
    for (sid, expected) in [(&b.1, "none"), (&a.1, "turnStopped")] {
        let pos = stops
            .iter()
            .position(|(s, _)| &s["params"]["submissionId"] == sid)
            .unwrap();
        answer_stop(&mut relay, stops.remove(pos), sid, expected).await;
    }
    let retry = relay.next("session.stop").await;
    answer_stop(&mut relay, retry, &b.1, "turnStopped").await;
    if let Some(close) = close {
        assert!(f.peer.reply(close).await["result"].is_object());
        gate.proceed.notify_one();
    } else if action == Action::Requests {
        gate.proceed.notify_one();
        f.peer.ended(1).await;
        assert_eq!(f.peer.updates.last().unwrap()["stopReason"], "end_turn");
    } else {
        let (compact, send) = relay.next("session.stop").await;
        assert_eq!(
            compact["params"],
            json!({"sessionId":f.id,"branchId":"main"})
        );
        if action == Action::Complete {
            gate.proceed.notify_one();
            settled("natural completion", session.idle("main"))
                .await
                .unwrap();
        }
        send.send(()).unwrap();
        relay.response_for(&compact["id"]).await;
        f.peer.ended(1).await;
        let expected = if action == Action::Cancel {
            "cancelled"
        } else {
            "end_turn"
        };
        assert_eq!(f.peer.updates.last().unwrap()["stopReason"], expected);
    }
    settled("compaction finished", session.idle("main"))
        .await
        .unwrap();
    let events = branch_events(&session, "main", from + 1..).await.unwrap();
    for mid in promoted {
        assert!(
            events
                .iter()
                .any(|e| matches!(&e.kind, EventKind::InputDeleted(d) if d.input_id == mid))
        );
    }
    assert!(
        !events
            .iter()
            .any(|e| matches!(e.kind, EventKind::TurnStart(_) | EventKind::ModelStart(_)))
    );
    f.model.1.store(true, Ordering::SeqCst);
    assert_ok(
        &other
            .rpc(
                "session.submit",
                json!({"sessionId":f.id,"branchId":"main","text":"other"}),
            )
            .await,
    );
    f.call()
        .await
        .send(Ok(()))
        .expect("other client stays running");
    if action != Action::Close {
        f.peer.ended(2).await;
        assert_eq!(f.peer.updates.last().unwrap()["stopReason"], "end_turn");
    }
    settled("other finished", session.idle("main"))
        .await
        .unwrap();
    drop(other);
    f.finish().await;
    relay.forward.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_cancel_stops_both_promotions_before_compaction() {
    promoted_pair(Action::Cancel).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_cancel_stops_both_promotions_before_natural_completion() {
    promoted_pair(Action::Complete).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shared_close_stops_both_promotions_before_detaching() {
    promoted_pair(Action::Close).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reversed_request_cancellations_stop_both_promotions() {
    promoted_pair(Action::Requests).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unconfirmed_stop_allows_another_prompt_and_shared_close_retries_once() {
    let (mut f, mut relay, mut other, gate) = compacting_fixture().await;
    let x = other
        .rpc(
            "session.submit",
            json!({
                "sessionId":f.id,"branchId":"main","mode":"queue","text":"other"
            }),
        )
        .await;
    assert_ok(&x);
    promote(&mut other, &f.id, &x["result"]["event"]["id"], "other").await;
    let (req, sid, mid) = queue(&mut f, &mut relay, "mine").await;
    f.peer
        .notify("$/cancel_request", json!({"requestId":req}))
        .await;
    let stop = relay.next("session.stop").await;
    let own = promote(&mut other, &f.id, &mid, "mine").await;
    assert_eq!(f.peer.accepted(req).await, own);
    answer_stop(&mut relay, stop, &sid, "none").await;
    let (new, new_sid, _) = queue(&mut f, &mut relay, "new").await;
    let close = f
        .peer
        .send("session/close", json!({"sessionId":f.id}))
        .await;
    let withdraw = relay.next("session.stop").await;
    answer_stop(&mut relay, withdraw, &new_sid, "withdrawn").await;
    assert_eq!(f.peer.reply(new).await["error"]["code"], -32800);
    let retry = relay.next("session.stop").await;
    answer_stop(&mut relay, retry, &sid, "none").await;
    assert!(f.peer.reply(close).await["result"].is_object());
    assert!(relay.calls.try_recv().is_err());
    gate.proceed.notify_one();
    f.session().idle("main").await.unwrap();
    drop(other);
    f.finish().await;
    relay.forward.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_clients_opener_runs_or_its_deletion_unblocks_the_retry() {
    for delete in [false, true] {
        let (mut f, mut relay, mut other, gate) = compacting_fixture().await;
        let session = f.session();
        let from = session.sequence("main").unwrap();
        let other_sid = uuid::Uuid::new_v4().to_string();
        let x = other
            .rpc(
                "session.submit",
                json!({
                    "sessionId":f.id,"branchId":"main","mode":"queue",
                    "text":"other","submissionId":other_sid
                }),
            )
            .await;
        assert_ok(&x);
        let opener = promote(&mut other, &f.id, &x["result"]["event"]["id"], "other").await;
        let (req, sid, mid) = queue(&mut f, &mut relay, "mine").await;
        let own = promote(&mut other, &f.id, &mid, "mine").await;
        assert_eq!(f.peer.accepted(req).await, own);
        f.peer
            .notify("session/cancel", json!({"sessionId":f.id}))
            .await;
        let stop = relay.next("session.stop").await;
        answer_stop(&mut relay, stop, &sid, "none").await;
        let (compact, send) = relay.next("session.stop").await;
        assert!(compact["params"].get("submissionId").is_none());
        if delete {
            let result = other
                .rpc(
                    "session.stop",
                    json!({
                        "sessionId":f.id,"submissionId":other_sid
                    }),
                )
                .await;
            assert_eq!(result["result"]["outcome"], "turnStopped", "{result}");
            let retry = relay.next("session.stop").await;
            answer_stop(&mut relay, retry, &sid, "turnStopped").await;
        }
        f.model.1.store(true, Ordering::SeqCst);
        gate.proceed.notify_one();
        if !delete {
            f.call().await.send(Ok(())).expect("other opener runs");
        }
        f.peer.ended(if delete { 1 } else { 2 }).await;
        assert_eq!(f.peer.updates.last().unwrap()["stopReason"], "end_turn");
        settled("natural completion", session.idle("main"))
            .await
            .unwrap();
        let events = branch_events(&session, "main", from + 1..).await.unwrap();
        if delete {
            assert!(
                events
                    .iter()
                    .any(|e| matches!(&e.kind, EventKind::InputDeleted(d) if d.input_id == own))
            );
            assert!(
                !events
                    .iter()
                    .any(|e| matches!(e.kind, EventKind::TurnStart(_) | EventKind::ModelStart(_)))
            );
        } else {
            assert!(
                events.iter().any(
                    |e| matches!(&e.kind, EventKind::InputConsumed(d) if d.input_id == opener)
                )
            );
            assert!(
                events
                    .iter()
                    .any(|e| matches!(e.kind, EventKind::ModelStart(_)))
            );
            assert!(
                !events
                    .iter()
                    .any(|e| matches!(e.kind, EventKind::StopInterrupt(_)))
            );
        }
        send.send(()).unwrap();
        relay.response_for(&compact["id"]).await;
        drop(other);
        f.finish().await;
        relay.forward.await.unwrap();
    }
}
