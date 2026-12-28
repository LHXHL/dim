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
        c.queued("held", 11).await;
        c.event(
            "main",
            json!({"id":"edited","sequence":12,"create_at":1,"type":"input","name":"message",
            "data":{"mode":"queue","user":{"content":[{"type":"text","text":"edited"}]}}}),
        );
        c.event("main", replaced("held", "edited", 13));
        h.barrier(&mut c, 5).await;
        h.cancel().await;
        let withdraw = c.call("session.input.withdraw").await;
        assert_eq!(withdraw["params"]["inputId"], "edited");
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
        self.c
            .ok(&self.withdraw, json!({"status":"deleted","sequence":15}));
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
                if sent == 0 {
                    assert_eq!(reason["stopReason"], "end_turn", "{order}");
                }
            }
            sent += f.stops(i).await;
        }
        assert_eq!(sent, usize::from(order.starts_with('W')), "{order}");
        f.h.finish().await;
    }
}

#[tokio::test]
async fn a_reply_without_a_sequence_preserves_only_a_start_seen_before_cancel() {
    for status in ["skipped", "compaction_failed", "compaction_cancelled"] {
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
            assert_eq!(
                f.stops(1).await,
                usize::from(started),
                "{status}, started={started}"
            );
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
    let (mut h, mut c, compact, first) = cancel_before_manual_start().await;
    c.event("main", compacting(10));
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
    c.call("session.input.withdraw").await;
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
