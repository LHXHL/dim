use super::*;

struct Withdrawal {
    h: Harness,
    c: Controls,
    compact: Value,
    withdraw: Value,
}

impl Withdrawal {
    async fn begin() -> Self {
        let (mut h, mut c) = open(false).await;
        h.unkeyed(3, "/compact").await;
        let compact = c.call("session.context.compact").await;
        h.answer(3).await;
        h.state("running").await;
        c.event("main", compact_command(9));
        c.event("main", compacting(10));
        h.unkeyed(4, "held").await;
        let held = c.queued("held", 11).await;
        c.event(
            "main",
            json!({"id":"edited","sequence":12,"create_at":1,"type":"input","name":"message",
            "data":{"mode":"queue","user":{"content":[{"type":"text","text":"edited"}]}}}),
        );
        c.event("main", replaced("held", "edited", 13));
        h.barrier(&mut c, 5).await;
        h.cancel().await;
        let withdraw = c.stop_submission().await;
        assert_eq!(
            withdraw["params"]["submissionId"],
            held["data"]["submission_id"]
        );
        c.event("main", terminal("edited", 15, "deleted"));
        h.barrier(&mut c, 6).await;
        Self {
            h,
            c,
            compact,
            withdraw,
        }
    }

    fn end(&self) {
        self.c
            .frames
            .send(json!({"jsonrpc":"2.0","method":"session.display","params":{
                "sessionId":"session","branchId":"main","item":compacted(16,10,"completed")
            }}))
            .unwrap();
    }

    fn complete(&self) {
        self.c
            .ok(&self.compact, json!({"status":"completed","sequence":16}));
    }

    async fn release(&mut self) {
        self.c.ok(&self.withdraw, withdrawn(15));
        assert_eq!(self.h.answer(4).await["error"]["code"], -32800);
    }

    async fn accept_next(&mut self) {
        self.end();
        self.c.event("main", compact_command(17));
        self.h.barrier(&mut self.c, 7).await;
    }

    async fn stops(&mut self, step: usize) -> usize {
        let sent = collect_stops(&mut self.h, &mut self.c, 10 + step as u64 * 2).await;
        assert!(sent.iter().all(|branch| branch == "main"));
        sent.len()
    }
}

#[tokio::test]
async fn fresh_cancel_selects_the_accepted_compaction_across_both_replies() {
    let mut mismatches = Vec::new();
    for order in [
        "CSRW", "CSWR", "CRSW", "CRWS", "CWSR", "CWRS", "SCRW", "SCWR", "SRCW", "SRWC", "SWCR",
        "SWRC", "RCSW", "RCWS", "RSCW", "RSWC", "RWCS", "RWSC", "WCSR", "WCRS", "WSCR", "WSRC",
        "WRCS", "WRSC",
    ] {
        let mut f = Withdrawal::begin().await;
        f.accept_next().await;
        let mut sent = 0;
        let mut expected = 0;
        for (i, step) in order.char_indices() {
            let before = &order[..i];
            match step {
                'C' => {
                    expected = usize::from(!before.contains('R') || before.contains('S'));
                    f.h.cancel().await;
                }
                'S' => f.c.event("main", compacting(18)),
                'R' => f.complete(),
                'W' => f.release().await,
                _ => unreachable!(),
            }
            sent += f.stops(i).await;
            if !order[..=i].contains('W') || !order[..=i].contains('C') {
                assert_eq!(sent, 0, "{order} at {step}");
            }
        }
        if sent != expected {
            mismatches.push((order, sent, expected));
        }
        f.c.event(
            "main",
            compacted(20, 18, if sent == 1 { "cancelled" } else { "completed" }),
        );
        f.h.state("idle").await;
        f.h.finish().await;
    }
    assert!(mismatches.is_empty(), "{mismatches:?}");
}

#[tokio::test]
async fn completed_compaction_expires_the_unsent_stop_in_either_reply_order() {
    for order in ["ERW", "EWR", "REW", "RWE", "WER", "WRE"] {
        let mut f = Withdrawal::begin().await;
        let mut sent = 0;
        for (i, step) in order.char_indices() {
            match step {
                'E' => f.end(),
                'R' => f.complete(),
                'W' => f.release().await,
                _ => unreachable!(),
            }
            let before = &order[..i];
            if step == 'E' && before.contains('R') || step == 'R' && before.contains('E') {
                let reason = f.h.state("idle").await;
                assert_eq!(reason["stopReason"], "end_turn", "{order}");
            }
            sent += f.stops(i).await;
        }
        assert_eq!(sent, usize::from(order.starts_with('W')), "{order}");
        f.h.finish().await;
    }
}

#[tokio::test]
async fn a_reply_without_a_sequence_expires_even_a_running_target() {
    for status in [
        "skipped",
        "compaction_failed",
        "compaction_cancelled",
        "operation_interrupted",
    ] {
        for started in [false, true] {
            let mut f = Withdrawal::begin().await;
            f.accept_next().await;
            if started {
                f.c.event("main", compacting(18));
                f.h.barrier(&mut f.c, 8).await;
            }
            f.h.cancel().await;
            f.h.barrier(&mut f.c, 9).await;
            if !started {
                f.c.event("main", compacting(18));
            }
            if status == "skipped" {
                f.c.ok(&f.compact, json!({"status":"skipped","reason":"empty"}));
            } else {
                f.c.reject(&f.compact, status);
            }
            assert_eq!(f.stops(0).await, 0);
            f.release().await;
            assert_eq!(f.stops(1).await, 0, "{status}, started={started}");
            f.h.cancel().await;
            assert_eq!(f.stops(2).await, 1);
            f.c.event("main", compacted(20, 18, "completed"));
            let expected = match status {
                "skipped" => "end_turn",
                "compaction_failed" => "error",
                _ => "cancelled",
            };
            assert_eq!(f.h.state("idle").await["stopReason"], expected);
            f.h.finish().await;
        }
    }
}

#[tokio::test]
async fn a_second_acceptance_can_be_targeted_while_the_first_stop_is_in_flight() {
    let (mut h, mut c, compact, stop) = cancel_before_manual_start().await;
    c.event("main", compacting(10));
    c.event("main", compacted(16, 10, "completed"));
    c.event("main", compact_command(17));
    h.barrier(&mut c, 7).await;
    h.cancel().await;
    h.barrier(&mut c, 8).await;
    c.ok(&compact, json!({"status":"completed","sequence":16}));
    c.event("main", compacting(18));
    c.ok(&stop, json!({"sequence":15}));
    assert_eq!(collect_stops(&mut h, &mut c, 10).await, ["main"]);
    c.event("main", compacted(20, 18, "cancelled"));
    h.state("idle").await;
    h.finish().await;
}

#[tokio::test]
async fn starting_an_already_targeted_compaction_does_not_queue_a_second_stop() {
    for start in [compacting(10), untagged_start(10)] {
        let (mut h, mut c, compact, first) = cancel_before_manual_start().await;
        c.event("main", start);
        h.barrier(&mut c, 4).await;
        h.cancel().await;
        h.barrier(&mut c, 5).await;
        c.ok(&first, json!({"sequence":11}));
        assert!(collect_stops(&mut h, &mut c, 6).await.is_empty());
        c.event("main", compacted(12, 10, "cancelled"));
        c.reject(&compact, "compaction_cancelled");
        assert_eq!(h.state("idle").await["stopReason"], "cancelled");
        h.finish().await;
    }
}

#[tokio::test]
async fn unseen_at_cancel_is_not_selected_past_the_local_reply() {
    for started in [false, true] {
        let mut f = Withdrawal::begin().await;
        f.end();
        f.h.barrier(&mut f.c, 7).await;
        f.h.cancel().await;
        f.h.barrier(&mut f.c, 8).await;
        f.c.event("main", compact_command(17));
        if started {
            f.c.event("main", compacting(18));
        }
        f.h.barrier(&mut f.c, 9).await;
        f.complete();
        assert_eq!(f.stops(0).await, 0);
        f.release().await;
        assert_eq!(f.stops(1).await, 0, "started={started}");
        if !started {
            f.c.event("main", compacting(18));
            f.h.state("running").await;
        }
        f.h.cancel().await;
        assert_eq!(f.stops(2).await, 1);
        f.c.event("main", compacted(20, 18, "cancelled"));
        assert_eq!(f.h.state("idle").await["stopReason"], "cancelled");
        f.h.finish().await;
    }
}

#[tokio::test]
async fn disconnect_during_compaction_withdrawal_preserves_a_pending_cancel() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "/compact").await;
    c.call("session.context.compact").await;
    h.answer(3).await;
    h.state("running").await;
    c.event("main", compact_command(9));
    h.unkeyed(4, "held").await;
    c.queued("held", 10).await;
    h.barrier(&mut c, 5).await;
    h.cancel().await;
    c.stop_submission().await;
    c.frames.send(json!("fixture")).unwrap();
    c.call("session.attach").await;
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    h.finish().await;
}

#[tokio::test]
async fn disconnect_after_compaction_expiry_reports_the_connection_error() {
    let mut f = Withdrawal::begin().await;
    f.end();
    f.h.barrier(&mut f.c, 7).await;
    f.c.frames.send(json!("fixture")).unwrap();
    f.c.call("session.attach").await;
    let idle = f.h.state("idle").await;
    assert_eq!(idle["stopReason"], "error");
    assert!(
        idle.to_string().contains("App Server disconnected"),
        "{idle}"
    );
    f.h.finish().await;
}

#[tokio::test]
async fn cancel_after_success_waits_for_the_end_notice_and_leaves_the_next_operation_alone() {
    let mut f = Withdrawal::begin().await;
    f.complete();
    assert_eq!(f.stops(0).await, 0);
    f.h.cancel().await;
    f.h.barrier(&mut f.c, 7).await;
    f.release().await;
    assert_eq!(f.stops(1).await, 0);
    f.end();
    assert_eq!(f.h.state("idle").await["stopReason"], "end_turn");
    f.c.event("main", compact_command(17));
    f.c.event("main", compacting(18));
    f.h.state("running").await;
    assert_eq!(f.stops(2).await, 0);
    f.h.cancel().await;
    assert_eq!(f.stops(3).await, 1);
    f.c.event("main", compacted(20, 18, "cancelled"));
    f.h.state("idle").await;
    f.h.finish().await;
}

#[tokio::test]
async fn failed_close_or_cancel_on_another_branch_preserves_the_command_result() {
    for close in [false, true] {
        let mut f = Withdrawal::begin().await;
        f.end();
        assert_eq!(f.stops(0).await, 0);
        f.release().await;
        if close {
            f.h.request(20, "session/close", json!({"sessionId":"session"}))
                .await;
            let request = f.c.call("session.branches").await;
            f.c.reject(&request, "busy");
            assert_eq!(f.h.answer(20).await["error"]["code"], -32001);
        } else {
            let retry = redirect_during_compaction(&mut f.h, &mut f.c).await;
            f.c.reject(&retry, "input_blocked");
            assert!(f.h.answer(4).await["error"].is_object());
            f.h.cancel().await;
        }
        assert_eq!(f.stops(1).await, 0);
        f.complete();
        assert_eq!(
            f.h.state("idle").await["stopReason"],
            "end_turn",
            "close={close}"
        );
        f.h.finish().await;
    }
}

fn untagged_start(seq: u64) -> Value {
    let mut event = compacting(seq);
    event["data"].as_object_mut().unwrap().remove("command");
    event
}

#[tokio::test]
async fn untagged_start_consumes_the_acceptance_and_keeps_its_pending_stop() {
    let (mut h, mut c, compact) =
        cancel_during_withdrawal(vec![compact_command(10)], vec![untagged_start(11)]).await;
    assert_eq!(collect_stops(&mut h, &mut c, 7).await, ["main"]);
    c.event("main", compacted(16, 11, "completed"));
    c.ok(&compact, json!({"status":"completed","sequence":16}));
    assert_eq!(h.state("idle").await["stopReason"], "end_turn");
    h.unkeyed(20, "/compact").await;
    let next = c.call("session.context.compact").await;
    h.answer(20).await;
    h.state("running").await;
    h.cancel().await;
    assert!(collect_stops(&mut h, &mut c, 21).await.is_empty());
    c.event("main", compact_command(17));
    assert_eq!(collect_stops(&mut h, &mut c, 23).await, ["main"]);
    c.reject(&next, "compaction_cancelled");
    h.state("idle").await;
    h.finish().await;
}

#[tokio::test]
async fn disconnect_after_stop_reply_preserves_a_sent_cancel() {
    let (mut h, mut c, _, stop) = cancel_before_manual_start().await;
    c.ok(&stop, json!({"sequence":10}));
    h.barrier(&mut c, 4).await;
    c.frames.send(json!("fixture")).unwrap();
    c.call("session.attach").await;
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    h.finish().await;
}

#[tokio::test]
async fn a_late_summary_does_not_block_named_stops_or_another_branch() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "/compact").await;
    let compact = c.call("session.context.compact").await;
    h.answer(3).await;
    h.state("running").await;
    c.ok(&compact, json!({"status":"completed","sequence":16}));
    h.state("idle").await;
    c.event("main", turn("earlier", 9, None));
    h.state("running").await;
    h.cancel().await;
    let stop = c.call("session.stop").await;
    assert_eq!(stop["params"]["turnId"], "earlier");
    c.ok(&stop, json!({"stopped":false}));
    c.event("main", turn("earlier", 10, Some("done")));
    h.state("idle").await;
    let retry = redirect_during_compaction(&mut h, &mut c).await;
    c.reject(&retry, "input_blocked");
    assert!(h.answer(4).await["error"].is_object());
    c.event("other", compacting(11));
    h.state("running").await;
    h.cancel().await;
    assert_eq!(collect_stops(&mut h, &mut c, 5).await, ["other"]);
    c.event("other", compacted(12, 11, "cancelled"));
    h.state("idle").await;
    h.finish().await;
}

#[tokio::test]
async fn an_interrupted_command_reports_error_without_an_active_cancellation() {
    for failed_close in [false, true] {
        let (mut h, mut c) = open(false).await;
        h.unkeyed(3, "/compact").await;
        let compact = c.call("session.context.compact").await;
        h.answer(3).await;
        h.state("running").await;
        if failed_close {
            h.request(4, "session/close", json!({"sessionId":"session"}))
                .await;
            let close = c.call("session.branches").await;
            c.reject(&close, "busy");
            assert_eq!(h.answer(4).await["error"]["data"]["nativeAppError"], "busy");
        }
        c.reject(&compact, "operation_interrupted");
        assert_eq!(h.state("idle").await["stopReason"], "error");
        h.finish().await;
    }
}

#[tokio::test]
async fn disconnect_during_close_preserves_the_compaction_cancellation() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "/compact").await;
    c.call("session.context.compact").await;
    h.answer(3).await;
    h.state("running").await;
    h.request(4, "session/close", json!({"sessionId":"session"}))
        .await;
    c.call("session.branches").await;
    c.frames.send(json!("fixture")).unwrap();
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    assert_eq!(
        h.answer(4).await["error"]["data"]["code"],
        "daemon_unavailable"
    );
    c.call("session.attach").await;
    h.finish().await;
}

#[tokio::test]
async fn a_released_input_expires_the_compaction_stop_before_turn_start() {
    for notice_first in [true, false] {
        let (mut h, mut c) = open(false).await;
        c.event("main", compact_command(9));
        c.event("main", compacting(10));
        h.state("running").await;
        h.unkeyed(3, "held").await;
        let held = c.queued("held", 11).await;
        h.barrier(&mut c, 4).await;
        h.cancel().await;
        let withdraw = c.stop_submission().await;
        c.ok(&withdraw, stop_none());
        let lookup = c.call("session.input_lookup").await;
        if notice_first {
            c.event("main", compacted(12, 10, "completed"));
            c.event("main", terminal("held", 13, "applied"));
        }
        c.ok(&lookup, accepted("main", held, "released"));
        assert_eq!(h.answer(3).await["result"]["messageId"], "held");
        assert!(
            collect_stops(&mut h, &mut c, 5).await.is_empty(),
            "notice_first={notice_first}"
        );
        if !notice_first {
            c.event("main", compacted(12, 10, "completed"));
            c.event("main", terminal("held", 13, "applied"));
        }
        c.event("main", turn("next", 14, None));
        h.barrier(&mut c, 7).await;
        h.cancel().await;
        let stop = c.call("session.stop").await;
        assert_eq!(stop["params"]["turnId"], "next");
        c.ok(&stop, json!({"stopped":false}));
        c.event("main", turn("next", 15, Some("done")));
        h.state("idle").await;
        h.finish().await;
    }
}

#[tokio::test]
async fn a_fresh_cancel_after_release_can_stop_the_branch_before_the_turn_appears() {
    let (mut h, mut c) = open(false).await;
    h.unkeyed(3, "/compact").await;
    let compact = c.call("session.context.compact").await;
    h.answer(3).await;
    h.state("running").await;
    h.unkeyed(4, "held").await;
    let held = c.queued("held", 10).await;
    h.barrier(&mut c, 5).await;
    h.cancel().await;
    let withdraw = c.stop_submission().await;
    c.event("main", compacting(11));
    c.event("main", compacted(12, 11, "completed"));
    c.event("main", compacting(14));
    h.barrier(&mut c, 6).await;
    h.cancel().await;
    h.barrier(&mut c, 7).await;
    c.ok(&compact, json!({"status":"completed","sequence":12}));
    h.barrier(&mut c, 8).await;
    c.ok(&withdraw, stop_none());
    c.answer("session.input_lookup", accepted("main", held, "released"))
        .await;
    assert_eq!(h.answer(4).await["result"]["messageId"], "held");
    assert!(collect_stops(&mut h, &mut c, 9).await.is_empty());
    h.cancel().await;
    let stop = c.call("session.stop").await;
    assert_eq!(
        stop["params"],
        json!({"sessionId":"session","branchId":"main"})
    );
    assert!(collect_stops(&mut h, &mut c, 11).await.is_empty());
    c.event("main", compacted(15, 14, "completed"));
    c.event("main", terminal("held", 16, "applied"));
    c.event("main", turn("next", 17, None));
    assert!(collect_stops(&mut h, &mut c, 13).await.is_empty());
    c.event("main", interrupt(18));
    c.event("main", turn("next", 19, Some("cancelled")));
    c.ok(&stop, json!({"sequence":18}));
    assert_eq!(h.state("idle").await["stopReason"], "cancelled");
    h.finish().await;
}

#[tokio::test]
async fn a_released_key_expires_only_older_compaction_stops() {
    for (sequence, expected) in [(5, 1), (12, 0)] {
        let (mut h, mut c) = open(false).await;
        c.event("main", compact_command(9));
        c.event("main", compacting(10));
        h.state("running").await;
        h.unkeyed(3, "held").await;
        let held = c.queued("held", 11).await;
        h.barrier(&mut c, 4).await;
        h.prompt(5, "shared").await;
        let lookup = c.call("session.input_lookup").await;
        h.cancel().await;
        let withdraw = c.stop_submission().await;
        assert_eq!(
            withdraw["params"]["submissionId"],
            held["data"]["submission_id"]
        );
        let message = input(&lookup, "shared-msg", sequence);
        if sequence == 12 {
            c.event("main", message.clone());
        }
        c.ok(&lookup, accepted("main", message, "released"));
        let reply = h.frame().await;
        assert_eq!(reply["id"], 5, "{reply}");
        assert_eq!(reply["result"]["messageId"], "shared-msg");
        assert!(collect_stops(&mut h, &mut c, 6).await.is_empty());
        c.ok(&withdraw, withdrawn(13));
        assert_eq!(h.answer(3).await["error"]["code"], -32800);
        let stops = collect_stops(&mut h, &mut c, 8).await;
        assert_eq!(
            stops.len(),
            expected,
            "sequence={sequence}, stops={stops:?}"
        );
        c.event("main", compacted(14, 10, "completed"));
        h.state("idle").await;
        h.finish().await;
    }
}

#[tokio::test]
async fn ownership_disconnect_does_not_resend_an_unscoped_compaction_stop() {
    let (mut h, mut c) = open(false).await;
    c.event("main", compacting(9));
    h.state("running").await;
    h.cancel().await;
    let first = c.call("session.stop").await;
    assert_eq!(
        first["params"],
        json!({"sessionId":"session","branchId":"main"})
    );
    c.frames.send(json!("fixture")).unwrap();
    c.attach("main").await;
    while h.frame().await["params"]["update"]["sessionUpdate"] != "config_option_update" {}
    assert!(collect_stops(&mut h, &mut c, 3).await.is_empty());
    h.cancel().await;
    assert_eq!(collect_stops(&mut h, &mut c, 5).await, ["main"]);
    h.finish().await;
}
#[tokio::test]
async fn ownership_shared_close_preserves_an_earlier_stop_only_for_the_same_compaction() {
    for successor in [false, true] {
        let mut f = Withdrawal::begin().await;
        f.h.request(20, "session/close", json!({"sessionId":"session"}))
            .await;
        f.h.barrier(&mut f.c, 21).await;
        if successor {
            f.end();
            f.c.event("main", turn("other", 17, None));
            f.h.barrier(&mut f.c, 22).await;
        }
        f.release().await;
        if !successor {
            let stop = f.c.call("session.stop").await;
            assert_eq!(
                stop["params"],
                json!({"sessionId":"session","branchId":"main"})
            );
            f.c.ok(&stop, json!({}));
        }
        f.c.directory("main").await;
        f.c.clients(2).await;
        assert_eq!(f.c.next_method().await, "session.detach");
        assert!(f.h.answer(20).await["result"].is_object());
        f.h.finish().await;
    }
}
