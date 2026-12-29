use super::*;

mod execution;

fn delegation(op: &str, sequence: u64, time: u64) -> [Event; 3] {
    let outcome = if op == "new" {
        json!({"status":"failed","reason":"new failed"})
    } else {
        json!({"status":"completed"})
    };
    let mut result =
        json!({"request_event_id":op,"agent_id":"helper","session_id":"m","text":"done"});
    result
        .as_object_mut()
        .unwrap()
        .extend(outcome.as_object().unwrap().clone());
    let request = json!({"turn_id":"turn","request_id":"r","call_id":op,"title":op,
        "target":{"kind":"agent","agent_id":"helper"},"prompt":"work"});
    let delivered = json!({"op_event_id":op,"status":"ok","agent_id":"helper","session_id":"m"});
    [
        ("request", request, 0),
        ("delivered", delivered, 1),
        ("result", result, 2),
    ]
    .map(|(name, data, offset)| {
        let id = if offset == 0 {
            op.to_string()
        } else {
            format!("{op}-{name}")
        };
        serde_json::from_value(
            json!({"id":id,"sequence":sequence+offset,"create_at":time+offset,
            "type":"collaboration","name":name,"data":data}),
        )
        .unwrap()
    })
}

fn assert_latest(registry: &Subagents) {
    let member = &registry.members["m"];
    assert_eq!(member.candidates, ["new"]);
    assert_eq!(member.title.as_deref(), Some("new"));
    assert_eq!(
        member.state,
        Some(outcome_state(
            &dim_agent_types::CollaborationOutcome::Failed {
                reason: "new failed".into()
            }
        ))
    );
    assert!(registry.background().is_empty());
}

#[test]
fn all_interleavings_keep_the_newest_outcome() {
    let mut events = [
        delegation("old", 90, 10),
        delegation("middle", 50, 20),
        delegation("new", 10, 30),
    ];
    events[2][0].create_at = 1;
    let branches = ["first", "second", "third"];
    let checked = HashMap::from([("second".to_owned(), 52)]);
    let snapshot = || {
        let mut snapshot = Subagents::default();
        for event in &events[1] {
            snapshot.replay_event("root", branches[1], event, &mut vec![]);
        }
        snapshot
    };
    fn visit(order: &mut Vec<usize>, remaining: [usize; 4], check: &impl Fn(&[usize])) {
        if remaining == [0; 4] {
            check(order);
            return;
        }
        for i in 0..4 {
            if remaining[i] == 0 {
                continue;
            }
            let mut next = remaining;
            next[i] -= 1;
            order.push(i);
            visit(order, next, check);
            order.pop();
        }
    }
    visit(&mut vec![], [2, 3, 3, 1], &|order| {
        let mut registry = Subagents::default();
        let mut index = [0; 3];
        for &i in order {
            if i == 3 {
                registry.adopt(snapshot(), &checked);
            } else {
                if i == 0 && index[0] == 0 {
                    registry.ensure_announced("root", "m", "old", branches[0], &mut vec![]);
                } else {
                    let step = if i == 0 { 2 } else { index[i] };
                    registry.event("root", branches[i], &events[i][step], &mut vec![]);
                }
                index[i] += 1;
            }
            if index[0] == 1
                || index[2] == 2
                || (index[1] == 2 && !registry.ops["middle"].ended && index[2] < 2)
            {
                assert!(
                    !matches!(registry.members["m"].state, Some(StateUpdate::Idle(_))),
                    "{order:?} {index:?}"
                );
            }
        }
        assert_latest(&registry);
        assert!(registry.ops.values().all(|op| op.ended));
        assert!(registry.adopt(snapshot(), &checked).is_empty());
        assert_latest(&registry);
    });
}

#[test]
fn equal_cross_branch_times_keep_active_work_and_omit_ambiguous_reason() {
    let mut registry = Subagents::default();
    for (branch, events) in [
        ("first", delegation("old", 90, 10)),
        ("second", delegation("new", 1, 10)),
    ] {
        for mut event in events {
            event.create_at = 10;
            registry.event("root", branch, &event, &mut vec![]);
            if branch == "second" && event.sequence == 2 {
                assert_eq!(registry.background().len(), 1);
            }
        }
    }
    assert_eq!(
        registry.members["m"].state,
        Some(StateUpdate::Idle(v2::IdleStateUpdate::new()))
    );
}

#[test]
fn stale_approval_and_completed_history_need_a_branch_check() {
    let mut registry = Subagents::default();
    for event in delegation("old", 1, 10) {
        registry.event("root", "first", &event, &mut vec![]);
    }
    registry.ensure_announced("root", "m", "new", "second", &mut vec![]);
    assert_eq!(registry.members["m"].state, Some(unknown_state()));
    assert_eq!(registry.background().len(), 1);
    registry.disconnected();
    let history = || {
        let mut snapshot = Subagents::default();
        for event in delegation("old", 1, 10) {
            snapshot.replay_event("root", "first", &event, &mut vec![]);
        }
        snapshot
    };
    registry.adopt(history(), &HashMap::from([("first".into(), 3)]));
    assert_eq!(registry.members["m"].state, Some(unknown_state()));
    assert_eq!(registry.background().len(), 1);
    registry.adopt(history(), &HashMap::from([("second".into(), 5)]));
    assert_eq!(
        registry.members["m"].state,
        Some(StateUpdate::Idle(v2::IdleStateUpdate::new()))
    );
    assert!(registry.background().is_empty());
}

#[test]
fn earlier_request_still_pending_after_another_branch_finished() {
    let mut registry = Subagents::default();
    let mut events = delegation("new", 1, 30);
    events[0].create_at = 1;
    registry.event("root", "second", &events[0], &mut vec![]);
    let mut snapshot = Subagents::default();
    for event in delegation("old", 1, 10) {
        snapshot.replay_event("root", "first", &event, &mut vec![]);
    }
    let pending = serde_json::from_value(json!({
        "eventId":"new","sequence":1,"startedAt":1,
        "request":{"turn_id":"turn","request_id":"r","call_id":"new","title":"new",
            "target":{"kind":"agent","agent_id":"helper"},"prompt":"work"},
        "delivery":{"status":"ok","agent_id":"helper","session_id":"m"}
    }))
    .unwrap();
    snapshot.sync_pending("root", "second", &[pending]);
    registry.adopt(
        snapshot,
        &HashMap::from([("first".into(), 3), ("second".into(), 2)]),
    );
    assert_eq!(registry.members["m"].title.as_deref(), Some("new"));
    assert_eq!(registry.members["m"].state, Some(unknown_state()));
    registry.event("root", "first", &delegation("old", 1, 10)[2], &mut vec![]);
    assert_eq!(registry.members["m"].state, Some(unknown_state()));
    assert_eq!(registry.background().len(), 1);
    registry.event("root", "second", &events[1], &mut vec![]);
    assert!(matches!(
        registry.members["m"].state,
        Some(StateUpdate::Running(_))
    ));
    registry.event("root", "second", &events[2], &mut vec![]);
    assert_latest(&registry);
}

#[test]
fn same_branch_sequence_wins_after_clock_rollback() {
    let mut registry = Subagents::default();
    for events in [delegation("new", 10, 1), delegation("old", 1, 90)] {
        for event in events {
            registry.event("root", "first", &event, &mut vec![]);
        }
    }
    assert_latest(&registry);
}

#[test]
fn approval_before_request_gets_the_real_position() {
    let mut registry = Subagents::default();
    registry.ensure_announced("root", "m", "middle", "second", &mut vec![]);
    for event in delegation("middle", 1, 20) {
        registry.event("root", "second", &event, &mut vec![]);
    }
    for event in delegation("old", 90, 10) {
        registry.event("root", "first", &event, &mut vec![]);
    }
    assert_eq!(registry.members["m"].title.as_deref(), Some("middle"));
    for event in delegation("new", 10, 30) {
        registry.event("root", "third", &event, &mut vec![]);
    }
    assert_latest(&registry);
}
