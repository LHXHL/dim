use super::*;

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
    assert_eq!(member.latest.as_deref(), Some("new"));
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
    let events = [
        delegation("old", 90, 10),
        delegation("middle", 50, 20),
        delegation("new", 10, 30),
    ];
    let branches = ["first", "second", "third"];
    let checked = HashMap::from([("second".to_owned(), 51)]);
    let snapshot = || {
        let mut snapshot = Subagents::default();
        for event in &events[1][..2] {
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
    visit(&mut vec![], [3, 3, 3, 1], &|order| {
        let mut registry = Subagents::default();
        let mut index = [0; 3];
        for &i in order {
            if i == 3 {
                registry.adopt(snapshot(), &checked);
                continue;
            }
            let mut sent = vec![];
            let already_new =
                registry.members.get("m").and_then(|m| m.latest.as_deref()) == Some("new");
            registry.event("root", branches[i], &events[i][index[i]], &mut sent);
            if already_new && i != 2 {
                assert!(sent.is_empty(), "{order:?}");
            }
            index[i] += 1;
        }
        assert_latest(&registry);
        assert_eq!(registry.ended.len(), 3);
        assert!(registry.adopt(snapshot(), &checked).is_empty());
        assert_latest(&registry);
    });
}

#[test]
fn equal_cross_branch_times_favor_the_later_observation() {
    let mut registry = Subagents::default();
    for (branch, events) in [
        ("first", delegation("old", 90, 10)),
        ("second", delegation("new", 1, 10)),
    ] {
        for event in events {
            registry.event("root", branch, &event, &mut vec![]);
        }
    }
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
    registry.ensure_announced("root", "m", "middle", &mut vec![]);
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
