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

async fn queue_and_promote(
    f: &mut Fixture,
    relay: &mut OrderedRelay,
    other: &mut Client,
    text: &str,
) -> (Value, String) {
    let (request, sid, mid) = queue(f, relay, text).await;
    let promoted = promote(other, &f.id, &mid, text).await;
    assert_eq!(f.peer.accepted(request).await, promoted);
    (sid, promoted)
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

async fn stop_compaction(relay: &mut OrderedRelay, id: &str, call: (Value, oneshot::Sender<()>)) {
    let (stop, send) = call;
    assert_eq!(stop["params"], json!({"sessionId":id,"branchId":"main"}));
    send.send(()).unwrap();
    assert_ok(&relay.response_for(&stop["id"]).await);
}

async fn finish_cancel(f: &mut Fixture, relay: &mut OrderedRelay, sid: &Value) {
    let mut call = relay.next("session.stop").await;
    if call.0["params"]["submissionId"] == *sid {
        answer_stop(relay, call, sid, "turnStopped").await;
        call = relay.next("session.stop").await;
    }
    f.peer.updates.clear();
    stop_compaction(relay, &f.id, call).await;
    settled("compaction stopped", f.session().idle("main"))
        .await
        .unwrap();
    f.peer.ended(1).await;
}

#[tokio::test]
async fn retrying_a_replayed_key_allows_another_prompt_before_a_second_cancel_stops_compaction() {
    let (mut f, mut first, mut other, gate) = before_compaction().await;
    let compact = other
        .send(
            "session.context.compact",
            json!({"sessionId":f.id,"branchId":"main"}),
        )
        .await;
    settled("manual compaction", gate.ready.notified()).await;
    let (_, old) = queue_and_promote(&mut f, &mut first, &mut other, "historical-key").await;
    let mut relay = OrderedRelay::connect(&mut f).await;
    first.forward.await.unwrap();
    let pending = f.send("slow-new-write").await;
    let (submit, proceed) = relay.next("session.submit").await;
    let retry = f.send("historical-key").await;
    f.peer
        .notify("session/cancel", json!({"sessionId":f.id}))
        .await;
    assert_eq!(f.peer.accepted(retry).await, old);
    proceed.send(()).unwrap();
    let stop = relay.next("session.stop").await;
    answer_stop(
        &mut relay,
        stop,
        &submit["params"]["submissionId"],
        "withdrawn",
    )
    .await;
    assert_eq!(f.peer.reply(pending).await["error"]["code"], -32800);
    let (follow, sid, _) = queue(&mut f, &mut relay, "following-message").await;
    f.peer.ok("session/list", json!({})).await;
    assert!(relay.calls.try_recv().is_err());
    f.peer
        .notify("session/cancel", json!({"sessionId":f.id}))
        .await;
    let withdraw = relay.next("session.stop").await;
    answer_stop(&mut relay, withdraw, &sid, "withdrawn").await;
    assert_eq!(f.peer.reply(follow).await["error"]["code"], -32800);
    let branch = relay.next("session.stop").await;
    stop_compaction(&mut relay, &f.id, branch).await;
    let result = other.response(compact).await;
    assert_eq!(
        result["error"]["data"]["appError"], "compaction_cancelled",
        "{result}"
    );
    f.peer.wait_update(|u| u["stopReason"] == "cancelled").await;
    f.peer.ok("session/list", json!({})).await;
    assert!(relay.calls.try_recv().is_err());
    drop(other);
    f.finish().await;
    relay.forward.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_before_promotion_notice_keeps_the_prompt_out_of_the_next_turn() {
    let (mut f, mut relay, mut other, _gate) = compacting_fixture().await;
    let from = f.session().sequence("main").unwrap();
    let (a, opener) = queue_and_promote(&mut f, &mut relay, &mut other, "cancelled-prompt-a").await;
    let (second, b, mid) = queue(&mut f, &mut relay, "cancelled-prompt-b").await;
    f.peer.ok("session/list", json!({})).await;
    f.peer
        .notify("session/cancel", json!({"sessionId":f.id}))
        .await;
    let stop = relay.next("session.stop").await;
    relay.delay_until_lookup.store(true, Ordering::SeqCst);
    let promoted = promote(&mut other, &f.id, &mid, "cancelled-prompt-b").await;
    answer_stop(&mut relay, stop, &b, "none").await;
    assert_eq!(f.peer.accepted(second).await, promoted);
    let stop = relay.next("session.stop").await;
    answer_stop(&mut relay, stop, &a, "turnStopped").await;
    finish_cancel(&mut f, &mut relay, &b).await;
    check_other_turn(&mut f, &mut other, from, true, &[opener, promoted]).await;
    drop(other);
    f.finish().await;
    relay.forward.await.unwrap();
}

#[tokio::test]
async fn cancel_before_binding_keeps_the_late_promotion_out_of_the_next_turn() {
    cancel_before_binding(false).await;
}

#[tokio::test]
async fn cancel_before_binding_stops_the_late_promotion_before_natural_completion() {
    cancel_before_binding(true).await;
}

async fn cancel_before_binding(complete: bool) {
    let (mut f, mut relay, mut other, gate) = compacting_fixture().await;
    let from = f.session().sequence("main").unwrap();
    let (a, opener) = queue_and_promote(&mut f, &mut relay, &mut other, "cancelled-prompt-a").await;
    let request = f
        .peer
        .send(
            "session/prompt",
            json!({"sessionId":f.id,"prompt":[{"type":"text","text":"cancelled-prompt-b"}]}),
        )
        .await;
    let (submit, release) = relay.next("session.submit").await;
    let b = &submit["params"]["submissionId"];
    f.peer
        .notify("session/cancel", json!({"sessionId":f.id}))
        .await;
    let mut first = relay.next("session.stop").await;
    let mut second = relay.next("session.stop").await;
    if first.0["params"]["submissionId"] == *b {
        std::mem::swap(&mut first, &mut second);
    }
    release.send(()).unwrap();
    let receipt = relay.response_for(&submit["id"]).await;
    assert_ok(&receipt);
    f.peer.ok("session/list", json!({})).await;
    relay.delay_until_lookup.store(true, Ordering::SeqCst);
    let mid = &receipt["result"]["event"]["id"];
    let promoted = promote(&mut other, &f.id, mid, "cancelled-prompt-b").await;
    answer_stop(&mut relay, second, b, "none").await;
    assert_eq!(f.peer.accepted(request).await, promoted);
    answer_stop(&mut relay, first, &a, "turnStopped").await;
    let retry = relay.next("session.stop").await;
    answer_stop(&mut relay, retry, b, "turnStopped").await;
    if complete {
        let call = relay.next("session.stop").await;
        gate.proceed.notify_one();
        settled("natural completion", f.session().idle("main"))
            .await
            .unwrap();
        stop_compaction(&mut relay, &f.id, call).await;
        f.peer.ended(1).await;
        assert_eq!(f.peer.updates.last().unwrap()["stopReason"], "end_turn");
    } else {
        finish_cancel(&mut f, &mut relay, b).await;
    }
    check_other_turn(&mut f, &mut other, from, true, &[opener, promoted]).await;
    drop(other);
    f.finish().await;
    relay.forward.await.unwrap();
}

#[tokio::test]
async fn close_timeout_keeps_a_late_promotion_out_of_the_model() {
    promotion_after_timeout(false, ReceiptTiming::BeforeStopReply).await;
}

#[tokio::test]
async fn cancel_then_close_timeout_keeps_a_late_promotion_out_of_the_model() {
    promotion_after_timeout(true, ReceiptTiming::BeforeStopReply).await;
}

#[tokio::test]
async fn close_timeout_retries_an_unbound_submission_with_receipt_before_deletion() {
    promotion_after_timeout(false, ReceiptTiming::BeforeDeletion).await;
}

#[tokio::test]
async fn close_timeout_retries_an_unbound_submission_with_receipt_after_deletion() {
    promotion_after_timeout(false, ReceiptTiming::AfterDeletion).await;
}

#[tokio::test]
async fn cancel_then_close_timeout_retries_an_unbound_submission_with_receipt_before_deletion() {
    promotion_after_timeout(true, ReceiptTiming::BeforeDeletion).await;
}

#[tokio::test]
async fn cancel_then_close_timeout_retries_an_unbound_submission_with_receipt_after_deletion() {
    promotion_after_timeout(true, ReceiptTiming::AfterDeletion).await;
}

enum ReceiptTiming {
    BeforeStopReply,
    BeforeDeletion,
    AfterDeletion,
}

async fn deliver_receipt(f: &mut Fixture, relay: &OrderedRelay) {
    relay.hold_receipt.store(false, Ordering::SeqCst);
    f.peer.ok("session/list", json!({})).await;
}

async fn promotion_after_timeout(cancel: bool, timing: ReceiptTiming) {
    let (mut f, mut relay, mut other, gate) = compacting_fixture().await;
    let session = f.session();
    let from = session.sequence("main").unwrap();
    let (a, opener) = queue_and_promote(&mut f, &mut relay, &mut other, "cancelled-prompt-a").await;
    let bound = matches!(timing, ReceiptTiming::BeforeStopReply);
    relay.hold_receipt.store(true, Ordering::SeqCst);
    relay.delay_until_lookup.store(!bound, Ordering::SeqCst);
    let (req, b, mid) = queue(&mut f, &mut relay, "cancelled-prompt-b").await;
    f.peer.ok("session/list", json!({})).await;
    if cancel {
        f.peer
            .notify("session/cancel", json!({"sessionId":f.id}))
            .await;
    }
    let close = f
        .peer
        .send("session/close", json!({"sessionId":f.id}))
        .await;
    f.peer.ok("session/list", json!({})).await;
    let early = if bound {
        None
    } else {
        let stop = relay.next("session.stop").await;
        assert_eq!(stop.0["params"]["submissionId"], a);
        Some(stop)
    };
    assert!(relay.calls.try_recv().is_err());
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(15)).await;
    tokio::time::resume();
    relay.delay_until_lookup.store(true, Ordering::SeqCst);
    let promoted = promote(&mut other, &f.id, &mid, "cancelled-prompt-b").await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(16)).await;
    tokio::time::resume();
    assert_eq!(
        f.peer.reply(req).await["error"]["data"]["code"],
        "submission_unknown"
    );
    assert_eq!(f.peer.reply(close).await["error"]["code"], -32001);
    let mut first = match early {
        Some(stop) => stop,
        None => relay.next("session.stop").await,
    };
    let mut second = relay.next("session.stop").await;
    if first.0["params"]["submissionId"] == b {
        std::mem::swap(&mut first, &mut second);
    }
    if bound {
        deliver_receipt(&mut f, &relay).await;
    }
    answer_stop(&mut relay, second, &b, "none").await;
    f.peer.ok("session/list", json!({})).await;
    let mut compact = if cancel && !bound {
        Some(relay.next("session.stop").await)
    } else {
        None
    };
    if matches!(timing, ReceiptTiming::BeforeDeletion) {
        deliver_receipt(&mut f, &relay).await;
    }
    relay.delay_until_lookup.store(false, Ordering::SeqCst);
    f.peer.ok("session/list", json!({})).await;
    assert!(relay.calls.try_recv().is_err());
    answer_stop(&mut relay, first, &a, "turnStopped").await;
    let retry = relay.next("session.stop").await;
    if matches!(timing, ReceiptTiming::AfterDeletion) {
        deliver_receipt(&mut f, &relay).await;
    }
    answer_stop(&mut relay, retry, &b, "turnStopped").await;
    if cancel && compact.is_none() {
        compact = Some(relay.next("session.stop").await);
    }
    gate.proceed.notify_one();
    settled("natural completion", session.idle("main"))
        .await
        .unwrap();
    if let Some(call) = compact {
        stop_compaction(&mut relay, &f.id, call).await;
    }
    f.peer.ended(1).await;
    check_other_turn(&mut f, &mut other, from, true, &[opener, promoted]).await;
    f.peer.ok("session/list", json!({})).await;
    assert!(relay.calls.try_recv().is_err());
    drop(other);
    f.finish().await;
    relay.forward.await.unwrap();
}

async fn wait_for_replay(f: &mut Fixture, relay: &mut OrderedRelay) {
    settled("reattached", async {
        while let Some(reply) = relay.responses.recv().await {
            if reply["result"]["items"].is_array() || reply["result"]["events"].is_array() {
                return;
            }
        }
        panic!("relay ended before replay");
    })
    .await;
    let barrier = f.send("/usage help").await;
    f.peer.accepted(barrier).await;
}

#[tokio::test]
async fn same_key_retry_after_both_deadlines_waits_for_one_stop_before_stopping_compaction() {
    let (mut f, mut relay, mut other, _gate) = compacting_fixture().await;
    let from = f.session().sequence("main").unwrap();
    let key = "cancelled-prompt";
    let (submit, discard_submit, stop) = expire_submission(&mut f, &mut relay, key).await;
    relay.forward.abort();
    assert!(relay.forward.await.unwrap_err().is_cancelled());
    drop(discard_submit);
    relay = OrderedRelay::listen(&f, relay._dir, relay.listener);
    wait_for_replay(&mut f, &mut relay).await;
    relay.hold_receipt.store(true, Ordering::SeqCst);
    let (sid, promoted) = queue_and_promote(&mut f, &mut relay, &mut other, key).await;
    assert_eq!(sid, submit["params"]["submissionId"]);
    f.peer
        .notify("session/cancel", json!({"sessionId":f.id}))
        .await;
    f.peer.ok("session/list", json!({})).await;
    assert!(relay.calls.try_recv().is_err(), "stop before retry receipt");
    deliver_receipt(&mut f, &relay).await;
    let retry = relay.next("session.stop").await;
    assert_eq!(retry.0["params"], stop["params"]);
    f.peer.ok("session/list", json!({})).await;
    assert!(relay.calls.try_recv().is_err(), "duplicate stop");
    f.peer.updates.clear();
    answer_stop(&mut relay, retry, &sid, "turnStopped").await;
    let branch = tokio::time::timeout(Duration::from_secs(5), relay.next("session.stop"))
        .await
        .unwrap();
    stop_compaction(&mut relay, &f.id, branch).await;
    settled("compaction stopped", f.session().idle("main"))
        .await
        .unwrap();
    f.peer.ended(1).await;
    check_other_turn(&mut f, &mut other, from, true, &[promoted]).await;
    f.peer.ok("session/list", json!({})).await;
    assert!(relay.calls.try_recv().is_err());
    drop(other);
    f.finish().await;
    relay.forward.await.unwrap();
}

async fn expire_submission(
    f: &mut Fixture,
    relay: &mut OrderedRelay,
    key: &str,
) -> (Value, oneshot::Sender<()>, Value) {
    let req = f.send(key).await;
    let (submit, discard_submit) = relay.next("session.submit").await;
    let stop = expire_close(f, relay, req, &submit).await;
    (submit, discard_submit, stop)
}

async fn expire_close(
    f: &mut Fixture,
    relay: &mut OrderedRelay,
    req: u64,
    submit: &Value,
) -> Value {
    let close = f
        .peer
        .send("session/close", json!({"sessionId":f.id}))
        .await;
    f.peer.ok("session/list", json!({})).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(31)).await;
    tokio::time::resume();
    assert_eq!(
        f.peer.reply(req).await["error"]["data"]["code"],
        "submission_unknown"
    );
    assert_eq!(f.peer.reply(close).await["error"]["code"], -32001);
    let (stop, discard_stop) = relay.next("session.stop").await;
    assert_eq!(
        stop["params"]["submissionId"],
        submit["params"]["submissionId"]
    );
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(31)).await;
    tokio::time::resume();
    f.peer.ok("session/list", json!({})).await;
    assert!(relay.calls.try_recv().is_err());
    drop(discard_stop);
    stop
}

#[tokio::test]
async fn same_key_retry_follows_two_edits_before_the_original_receipt() {
    let mut f = Fixture::start().await;
    let mut relay = OrderedRelay::connect(&mut f).await;
    let mut other = Client::new_version(&f.server, false, 3).await;
    assert_ok(&other.rpc("session.attach", json!({"sessionId":f.id})).await);
    let busy = json!({"sessionId":f.id,"branchId":"main","text":"busy"});
    assert_ok(&other.rpc("session.submit", busy).await);
    let running = f.call().await;
    f.peer.wait_update(|u| u["state"] == "running").await;
    f.queue_behind_compaction("main").await;
    let key = "edited";
    let req = f.send(key).await;
    let (submit, send) = relay.next("session.submit").await;
    relay.delay_until_lookup.store(true, Ordering::SeqCst);
    let first = other.rpc("session.submit", submit["params"].clone()).await;
    assert_ok(&first);
    let mut mid = first["result"]["event"]["id"].clone();
    let mut send = Some(send);
    for text in ["middle", "last"] {
        let edit = other
            .rpc(
                "session.input.update",
                json!({
                    "sessionId":f.id,"branchId":"main","inputId":mid,
                    "user":{"content":[{"type":"text","text":text}]}
                }),
            )
            .await;
        assert_eq!(edit["result"]["status"], "updated", "{edit}");
        mid = edit["result"]["inputId"].clone();
        if let Some(send) = send.take() {
            expire_close(&mut f, &mut relay, req, &submit).await;
            relay.hold_receipt.store(true, Ordering::SeqCst);
            send.send(()).unwrap();
            assert_eq!(
                relay.response_for(&submit["id"]).await["result"]["replacedBy"],
                mid
            );
        }
    }
    let retry = f.send(key).await;
    let lookup = settled("retry lookup", async {
        loop {
            let frame = relay.responses.recv().await.unwrap();
            if frame["result"]["status"] == "accepted" {
                break frame;
            }
        }
    })
    .await;
    assert_eq!(lookup["result"]["replacedBy"], mid);
    relay.hold_receipt.store(false, Ordering::SeqCst);
    f.peer.ok("session/list", json!({})).await;
    relay.delay_until_lookup.store(false, Ordering::SeqCst);
    running.send(Ok(())).unwrap();
    f.call().await.send(Ok(())).unwrap();
    let answer = tokio::time::timeout(Duration::from_secs(5), f.peer.accepted(retry)).await;
    assert_eq!(answer.expect("retry after the second edit"), mid);
    let again = f.send(key).await;
    assert_eq!(f.peer.accepted(again).await, mid);
    f.peer.ended(2).await;
    f.finish().await;
    relay.forward.await.unwrap();
}

#[tokio::test]
async fn same_key_retry_keeps_the_stop_when_the_original_receipt_arrives_first() {
    cancel_retry(RetryOrder::ReceiptFirst).await;
}

#[tokio::test]
async fn same_key_retry_keeps_the_unconfirmed_stop_across_the_original_receipt() {
    cancel_retry(RetryOrder::StopFirst).await;
}

#[tokio::test]
async fn same_key_retry_can_be_cancelled_again_after_the_stop_times_out() {
    cancel_retry(RetryOrder::Timeout).await;
}

enum RetryOrder {
    ReceiptFirst,
    StopFirst,
    Timeout,
}

async fn check_old_receipt(relay: &mut OrderedRelay, submit: &Value) {
    let reply = relay.response_for(&submit["id"]).await;
    assert_eq!(reply["result"]["inserted"], false);
    assert_eq!(reply["result"]["state"], "released");
}

async fn cancel_retry(order: RetryOrder) {
    let (mut f, mut relay, mut other, _gate) = compacting_fixture().await;
    let from = f.session().sequence("main").unwrap();
    let key = "cancelled-prompt-b";
    let (submit, release, old_stop) = expire_submission(&mut f, &mut relay, key).await;
    let delayed = !matches!(order, RetryOrder::ReceiptFirst);
    relay.hold_opener.store(delayed, Ordering::SeqCst);
    let (a, opener) = queue_and_promote(&mut f, &mut relay, &mut other, "cancelled-prompt-a").await;
    relay.hold_receipt.store(delayed, Ordering::SeqCst);
    let (b, promoted) = queue_and_promote(&mut f, &mut relay, &mut other, key).await;
    assert_eq!(b, submit["params"]["submissionId"]);
    f.peer
        .notify("session/cancel", json!({"sessionId":f.id}))
        .await;
    f.peer.ok("session/list", json!({})).await;
    let mut first = None;
    if delayed {
        assert!(relay.calls.try_recv().is_err(), "stop before retry receipt");
        deliver_receipt(&mut f, &relay).await;
    }
    let mut second = relay.next("session.stop").await;
    if !delayed {
        let mut other_stop = relay.next("session.stop").await;
        if second.0["params"]["submissionId"] == a {
            std::mem::swap(&mut second, &mut other_stop);
        }
        assert_eq!(other_stop.0["params"]["submissionId"], a);
        first = Some(other_stop);
    }
    assert_eq!(second.0["params"], old_stop["params"]);
    f.peer.ok("session/list", json!({})).await;
    assert!(relay.calls.try_recv().is_err(), "duplicate stop");
    if matches!(order, RetryOrder::StopFirst) {
        answer_stop(&mut relay, second, &b, "none").await;
        release.send(()).unwrap();
        check_old_receipt(&mut relay, &submit).await;
    } else {
        release.send(()).unwrap();
        check_old_receipt(&mut relay, &submit).await;
        if matches!(order, RetryOrder::Timeout) {
            drop(second);
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(31)).await;
            tokio::time::resume();
            f.peer.ok("session/list", json!({})).await;
            assert!(relay.calls.try_recv().is_err());
            f.peer
                .notify("session/cancel", json!({"sessionId":f.id}))
                .await;
            second = relay.next("session.stop").await;
        }
        answer_stop(&mut relay, second, &b, "none").await;
    }
    f.peer.ok("session/list", json!({})).await;
    assert!(relay.calls.try_recv().is_err());
    relay.hold_opener.store(false, Ordering::SeqCst);
    f.peer.ok("session/list", json!({})).await;
    let first = match first {
        Some(first) => first,
        None => relay.next("session.stop").await,
    };
    answer_stop(&mut relay, first, &a, "turnStopped").await;
    let retry = relay.next("session.stop").await;
    answer_stop(&mut relay, retry, &b, "turnStopped").await;
    f.peer.updates.clear();
    let branch = relay.next("session.stop").await;
    stop_compaction(&mut relay, &f.id, branch).await;
    settled("compaction stopped", f.session().idle("main"))
        .await
        .unwrap();
    f.peer.ended(1).await;
    check_other_turn(&mut f, &mut other, from, true, &[opener, promoted]).await;
    f.peer.ok("session/list", json!({})).await;
    assert!(relay.calls.try_recv().is_err());
    drop(other);
    f.finish().await;
    relay.forward.await.unwrap();
}

#[tokio::test]
async fn closing_during_cancel_keeps_both_promotions_out_of_the_next_turn() {
    let (mut f, mut relay, mut other, _gate) = compacting_fixture().await;
    let from = f.session().sequence("main").unwrap();
    let (a, opener) = queue_and_promote(&mut f, &mut relay, &mut other, "cancelled-prompt-a").await;
    let (b, promoted) =
        queue_and_promote(&mut f, &mut relay, &mut other, "cancelled-prompt-b").await;
    f.peer
        .notify("session/cancel", json!({"sessionId":f.id}))
        .await;
    let mut first = relay.next("session.stop").await;
    let mut second = relay.next("session.stop").await;
    if first.0["params"]["submissionId"] == b {
        std::mem::swap(&mut first, &mut second);
    }
    answer_stop(&mut relay, second, &b, "none").await;
    f.peer.ok("session/list", json!({})).await;
    let close = f
        .peer
        .send("session/close", json!({"sessionId":f.id}))
        .await;
    f.peer.ok("session/list", json!({})).await;
    answer_stop(&mut relay, first, &a, "turnStopped").await;
    let next = relay.next("session.stop").await;
    let (compact, retry) = if next.0["params"]["submissionId"] == b {
        f.peer.ok("session/list", json!({})).await;
        if let Ok(compact) = relay.calls.try_recv() {
            (compact, Some(next))
        } else {
            answer_stop(&mut relay, next, &b, "turnStopped").await;
            (relay.next("session.stop").await, None)
        }
    } else {
        (next, Some(relay.next("session.stop").await))
    };
    stop_compaction(&mut relay, &f.id, compact).await;
    if let Some(retry) = retry {
        answer_stop(&mut relay, retry, &b, "none").await;
    }
    assert!(f.peer.reply(close).await["result"].is_object());
    settled("compaction stopped", f.session().idle("main"))
        .await
        .unwrap();
    check_other_turn(&mut f, &mut other, from, false, &[opener, promoted]).await;
    drop(other);
    f.finish().await;
    relay.forward.await.unwrap();
}

async fn idle_child(f: &Fixture, other: &mut Client) -> String {
    let session = f.session();
    let branch = other
        .rpc(
            "session.branch_create",
            json!({
                "sessionId":f.id,"parentBranchId":"main",
                "at":session.sequence("main").unwrap(),"prompt":"child"
            }),
        )
        .await;
    assert_ok(&branch);
    let id = branch["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    settled("child idle", session.idle(&id)).await.unwrap();
    settled("parent idle", session.idle("main")).await.unwrap();
    id
}

#[tokio::test]
async fn shared_close_stops_a_prompt_promoted_offline_after_switching_back() {
    close_after_promotion(true, false).await;
}

#[tokio::test]
async fn shared_close_stops_a_prompt_promoted_online_after_switching_back() {
    close_after_promotion(false, false).await;
}

#[tokio::test]
async fn shared_close_stops_the_turn_opened_by_a_prompt_promoted_offline() {
    close_after_promotion(true, true).await;
}

async fn close_after_promotion(offline: bool, open_turn: bool) {
    let (mut f, mut relay, mut other, gate) = before_compaction().await;
    let session = f.session();
    let child = idle_child(&f, &mut other).await;
    begin_compaction(&mut f, &gate).await;
    let from = session.sequence("main").unwrap();
    let text = "cancelled-prompt-offline";
    let (req, sid, mid) = queue(&mut f, &mut relay, text).await;
    f.peer.ok("session/list", json!({})).await;
    if offline {
        relay.forward.abort();
    }
    let promoted = promote(&mut other, &f.id, &mid, text).await;
    if !offline {
        assert_eq!(f.peer.accepted(req).await, promoted);
        relay.forward.abort();
    }
    assert!(relay.forward.await.unwrap_err().is_cancelled());
    assert_ok(
        &other
            .rpc(
                "session.branch_set_default",
                json!({"sessionId":f.id,"branchId":child}),
            )
            .await,
    );
    relay = OrderedRelay::listen(&f, relay._dir, relay.listener);
    settled("attached on child", async {
        while let Some(frame) = relay.responses.recv().await {
            if frame["result"]["branchId"] == child && frame["result"]["through"].is_number() {
                return;
            }
        }
        panic!("missing snapshot on child");
    })
    .await;
    if offline {
        assert_eq!(f.peer.accepted(req).await, promoted);
    }
    f.peer.updates.clear();
    let stale = f.send("/usage help").await;
    f.changed(stale).await;
    f.reload().await;
    let barrier = f.send("/usage help").await;
    f.peer.accepted(barrier).await;
    f.peer
        .wait_update(|u| u["sessionUpdate"] == "user_message")
        .await;
    f.peer.wait_update(|u| u["stopReason"] == "end_turn").await;
    f.peer.updates.clear();
    assert_ok(
        &other
            .rpc(
                "session.branch_set_default",
                json!({"sessionId":f.id,"branchId":"main"}),
            )
            .await,
    );
    f.peer.wait_update(|u| u["state"] == "running").await;
    f.peer
        .wait_update(|u| u["sessionUpdate"] == "usage_update")
        .await;
    f.peer.ok("session/list", json!({})).await;
    if open_turn {
        f.model.1.store(true, Ordering::SeqCst);
        gate.proceed.notify_one();
        let mut call = f.call().await;
        let turn = session.state("main").unwrap().turn_id.unwrap();
        let close = f
            .peer
            .send("session/close", json!({"sessionId":f.id}))
            .await;
        let (stop, send) = relay.next("session.stop").await;
        assert_eq!(stop["params"]["turnId"], turn);
        send.send(()).unwrap();
        assert_ok(&relay.response_for(&stop["id"]).await);
        settled("opening turn stopped", call.closed()).await;
        assert!(f.peer.reply(close).await["result"].is_object());
    } else {
        let close = f
            .peer
            .send("session/close", json!({"sessionId":f.id}))
            .await;
        let stop = relay.next("session.stop").await;
        answer_stop(&mut relay, stop, &sid, "turnStopped").await;
        assert!(f.peer.reply(close).await["result"].is_object());
        gate.proceed.notify_one();
        settled("compaction finished", session.idle("main"))
            .await
            .unwrap();
        check_other_turn(&mut f, &mut other, from, false, &[promoted]).await;
    }
    drop(other);
    f.finish().await;
    relay.forward.await.unwrap();
}

async fn cancel_after_returning_to_compaction(reconnect: bool) {
    let (mut f, mut relay, mut other, gate) = before_compaction().await;
    let child = if reconnect {
        None
    } else {
        Some(idle_child(&f, &mut other).await)
    };
    begin_compaction(&mut f, &gate).await;
    let from = f.session().sequence("main").unwrap();
    let (sid, promoted) =
        queue_and_promote(&mut f, &mut relay, &mut other, "cancelled-prompt").await;
    if let Some(child) = child {
        for branch in [child.as_str(), "main"] {
            f.peer.updates.clear();
            assert_ok(
                &other
                    .rpc(
                        "session.branch_set_default",
                        json!({
                            "sessionId":f.id,"branchId":branch
                        }),
                    )
                    .await,
            );
            if branch == child {
                f.peer
                    .wait_update(|u| {
                        u["sessionUpdate"] == "compaction_update" && u["status"] == "cancelled"
                    })
                    .await;
                f.peer.updates.clear();
            }
            f.peer
                .wait_update(|u| u["sessionUpdate"] == "usage_update")
                .await;
        }
    } else {
        relay.forward.abort();
        assert!(relay.forward.await.unwrap_err().is_cancelled());
        relay = OrderedRelay::listen(&f, relay._dir, relay.listener);
        wait_for_replay(&mut f, &mut relay).await;
    }
    f.peer
        .notify("session/cancel", json!({"sessionId":f.id}))
        .await;
    finish_cancel(&mut f, &mut relay, &sid).await;
    check_other_turn(&mut f, &mut other, from, true, &[promoted]).await;
    drop(other);
    f.finish().await;
    relay.forward.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_after_reconnect_keeps_a_promoted_prompt_out_of_the_next_turn() {
    cancel_after_returning_to_compaction(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_after_switching_back_keeps_a_promoted_prompt_out_of_the_next_turn() {
    cancel_after_returning_to_compaction(false).await;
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
    let a = queue(&mut f, &mut relay, "cancelled-prompt-a").await;
    let b = queue(&mut f, &mut relay, "cancelled-prompt-b").await;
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
    for ((req, _, mid), text) in [(&a, "cancelled-prompt-a"), (&b, "cancelled-prompt-b")] {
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
    assert!(
        !events
            .iter()
            .any(|e| matches!(e.kind, EventKind::TurnStart(_) | EventKind::ModelStart(_)))
    );
    check_other_turn(&mut f, &mut other, from, action != Action::Close, &promoted).await;
    if action != Action::Close {
        f.peer.ended(2).await;
        assert_eq!(f.peer.updates.last().unwrap()["stopReason"], "end_turn");
    }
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

#[tokio::test]
async fn shared_close_stops_three_promotions_with_replies_in_reverse_order() {
    let (mut f, mut relay, mut other, gate) = compacting_fixture().await;
    let from = f.session().sequence("main").unwrap();
    let mut ids = Vec::new();
    let mut promoted = Vec::new();
    for text in [
        "cancelled-prompt-a",
        "cancelled-prompt-b",
        "cancelled-prompt-c",
    ] {
        let (sid, mid) = queue_and_promote(&mut f, &mut relay, &mut other, text).await;
        ids.push(sid);
        promoted.push(mid);
    }
    let close = f
        .peer
        .send("session/close", json!({"sessionId":f.id}))
        .await;
    for (i, first) in ids.iter().enumerate() {
        let mut batch = Vec::new();
        for _ in &ids[i..] {
            batch.push(relay.next("session.stop").await);
        }
        for sid in ids[i..].iter().rev() {
            let index = batch
                .iter()
                .position(|(frame, _)| frame["params"]["submissionId"] == *sid)
                .unwrap();
            let outcome = if sid == first { "turnStopped" } else { "none" };
            answer_stop(&mut relay, batch.remove(index), sid, outcome).await;
        }
    }
    assert!(f.peer.reply(close).await["result"].is_object());
    gate.proceed.notify_one();
    settled("compaction complete", f.session().idle("main"))
        .await
        .unwrap();
    check_other_turn(&mut f, &mut other, from, false, &promoted).await;
    drop(other);
    f.finish().await;
    relay.forward.await.unwrap();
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

fn compaction_completed(update: &Value) -> bool {
    update["sessionUpdate"] == "compaction_update" && update["status"] == "completed"
}

fn compaction_idle_count(updates: &[Value]) -> usize {
    let reasons: Vec<_> = updates
        .iter()
        .filter_map(|u| u["stopReason"].as_str())
        .collect();
    assert!(
        matches!(reasons.as_slice(), [] | ["end_turn"]),
        "{reasons:?}"
    );
    reasons.len()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delayed_submission_stop_cancels_the_opener_after_natural_compaction() {
    let (mut f, mut relay, mut other, gate) = compacting_fixture().await;
    let session = f.session();
    let (sid, mid) = queue_and_promote(&mut f, &mut relay, &mut other, "mine").await;
    f.peer
        .notify("session/cancel", json!({"sessionId":f.id}))
        .await;
    let stop = relay.next("session.stop").await;
    f.model.1.store(true, Ordering::SeqCst);
    gate.proceed.notify_one();
    let mut call = f.call().await;
    assert!(
        branch_events(&session, "main", ..)
            .await
            .unwrap()
            .iter()
            .any(|e| matches!(&e.kind, EventKind::InputConsumed(d) if d.input_id == mid))
    );
    answer_stop(&mut relay, stop, &sid, "turnStopped").await;
    settled("opener stopped", call.closed()).await;
    f.peer.wait_update(compaction_completed).await;
    f.peer.wait_update(|u| u["stopReason"] == "cancelled").await;
    let (last, previous) = f.peer.updates.split_last().unwrap();
    assert_eq!(last["stopReason"], "cancelled");
    compaction_idle_count(previous);
    f.peer.ok("session/list", json!({})).await;
    assert!(relay.calls.try_recv().is_err());
    drop(other);
    f.finish().await;
    relay.forward.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelling_compaction_leaves_another_clients_opener_and_its_followers_pending() {
    let (mut f, mut relay, mut other, _gate) = compacting_fixture().await;
    let session = f.session();
    let from = session.sequence("main").unwrap();
    let other_sid = uuid::Uuid::new_v4().to_string();
    let x = other
        .rpc(
            "session.submit",
            json!({
                "sessionId":f.id,"branchId":"main","mode":"queue",
                "text":"other-opener","submissionId":other_sid
            }),
        )
        .await;
    assert_ok(&x);
    let opener = promote(
        &mut other,
        &f.id,
        &x["result"]["event"]["id"],
        "other-opener",
    )
    .await;
    let (sid, mine) = queue_and_promote(&mut f, &mut relay, &mut other, "my-follower").await;
    f.peer
        .notify("session/cancel", json!({"sessionId":f.id}))
        .await;
    let stop = relay.next("session.stop").await;
    answer_stop(&mut relay, stop, &sid, "none").await;
    let compact = relay.next("session.stop").await;
    stop_compaction(&mut relay, &f.id, compact).await;
    f.peer.ended(1).await;
    assert_eq!(f.peer.updates.last().unwrap()["stopReason"], "cancelled");
    settled("compaction stopped", session.idle("main"))
        .await
        .unwrap();
    let events = branch_events(&session, "main", from + 1..).await.unwrap();
    assert!(
        events
            .iter()
            .any(|e| matches!(e.kind, EventKind::StopInterrupt(_)))
    );
    assert!(!events.iter().any(|e| matches!(
        e.kind,
        EventKind::TurnStart(_) | EventKind::InputConsumed(_) | EventKind::ModelCall(_)
    )));
    for id in [json!(other_sid), sid] {
        let stop = other
            .rpc("session.stop", json!({"sessionId":f.id,"submissionId":id}))
            .await;
        assert_eq!(stop["result"]["outcome"], "none", "{stop}");
    }
    let before = session.sequence("main").unwrap();
    let next = other
        .rpc(
            "session.submit",
            json!({"sessionId":f.id,"branchId":"main","text":"other-follow-up"}),
        )
        .await;
    assert_ok(&next);
    f.peer.ended(2).await;
    assert_eq!(f.peer.updates.last().unwrap()["stopReason"], "end_turn");
    let events = branch_events(&session, "main", before + 1..).await.unwrap();
    for id in [
        opener.as_str(),
        mine.as_str(),
        next["result"]["event"]["id"].as_str().unwrap(),
    ] {
        assert!(
            events
                .iter()
                .any(|e| matches!(&e.kind, EventKind::InputConsumed(d) if d.input_id == id))
        );
    }
    assert!(events.iter().any(|e| matches!(&e.kind, EventKind::ModelCall(call) if {
        let text = serde_json::to_string(&call.request.messages).unwrap();
        text.contains("other-opener") && text.contains("my-follower") && text.contains("other-follow-up")
    })));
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
        f.peer.wait_update(compaction_completed).await;
        let previous = if delete {
            0
        } else {
            f.call().await.send(Ok(())).expect("other opener runs");
            f.peer
                .wait_update(|u| u["sessionUpdate"] == "agent_message_chunk")
                .await;
            compaction_idle_count(&f.peer.updates)
        };
        f.peer.ended(previous + 1).await;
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
                    .any(|e| matches!(&e.kind, EventKind::InputConsumed(d) if d.input_id == own))
            );
            assert!(
                events
                    .iter()
                    .any(|e| matches!(&e.kind, EventKind::ModelCall(call) if {
                        let text = serde_json::to_string(&call.request.messages).unwrap();
                        text.contains("mine") && text.contains("other")
                    }))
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
