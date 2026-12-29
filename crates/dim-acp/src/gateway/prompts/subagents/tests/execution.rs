use super::*;
use dim_agent_types::PendingDelegation;

#[derive(Clone, Copy, Debug)]
enum Discovery {
    Request,
    Pending,
    Approval,
    Delivery,
}

#[test]
fn observed_work_follows_server_execution_order_across_disconnects() {
    use Discovery::*;
    let sources = [Pending, Approval, Request, Delivery];
    let mut failures = Vec::new();
    for (second, requested) in [("first", 20), ("second", 20), ("second", 1)] {
        let mut jobs = [delegation("old", 10, 10), delegation("new", 20, 20)];
        jobs[1][0].create_at = requested;
        let mut order = [(0, 0), (0, 1), (0, 2), (1, 0), (1, 1), (1, 2)];
        order.sort_by_key(|&(job, step)| jobs[job][step].create_at);
        for first in sources {
            for last in sources {
                for start in 0..=order.len() {
                    for end in start..=order.len() {
                        for check in [false, true] {
                            failures.extend(check_execution(
                                &jobs,
                                ["first", second],
                                &order,
                                [first, last],
                                start..end,
                                check,
                            ));
                        }
                    }
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} violations:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

fn pending([request, delivery, _]: &[Event; 3], delivered: bool) -> PendingDelegation {
    let EventContent::CollaborationRequest(data) = &request.content else {
        unreachable!()
    };
    let EventContent::CollaborationDelivered(ok) = &delivery.content else {
        unreachable!()
    };
    PendingDelegation {
        event_id: request.id.clone(),
        sequence: request.sequence,
        started_at: request.create_at,
        request: data.clone(),
        delivery: delivered.then(|| ok.delivery.clone()),
        position: None,
    }
}

fn check_execution(
    jobs: &[[Event; 3]; 2],
    branches: [&str; 2],
    order: &[(usize, usize)],
    sources: [Discovery; 2],
    offline: std::ops::Range<usize>,
    check: bool,
) -> Vec<String> {
    let mut failures = Vec::new();
    let mut registry = Subagents::default();
    let mut known = [false; 2];
    let mut seen = [false; 2];
    let mut last_result = false;
    let mut heads = HashMap::new();
    let context = || format!("{branches:?} {order:?} {sources:?} {offline:?} check={check}");
    let check_active =
        |registry: &Subagents, seen: [bool; 2], n: usize, failures: &mut Vec<String>| {
            for (i, observed) in seen.into_iter().enumerate() {
                if observed
                    && !order[..n].contains(&(i, 2))
                    && matches!(registry.members["m"].state, Some(StateUpdate::Idle(_)))
                {
                    failures.push(format!("false idle at {n}: {}", context()));
                }
            }
        };
    let mut sent = vec![];
    for n in 0..=order.len() {
        let before = &order[..n];
        check_active(&registry, seen, n, &mut failures);
        if n == offline.start && n < order.len() {
            registry.disconnected();
            check_active(&registry, seen, n, &mut failures);
        }
        if n == offline.end && check {
            let mut snapshot = Subagents::default();
            for (i, branch) in branches.iter().enumerate() {
                if before.contains(&(i, 0)) && !before.contains(&(i, 2)) {
                    let delivered = before.contains(&(i, 1));
                    snapshot.sync_pending("root", branch, &[pending(&jobs[i], delivered)]);
                    known[i] = true;
                    seen[i] |= delivered;
                }
            }
            registry.adopt(snapshot, &heads);
            check_active(&registry, seen, n, &mut failures);
        }
        let Some(&(i, step)) = order.get(n) else {
            break;
        };
        let branch = branches[i];
        let event = &jobs[i][step];
        heads.insert(branch.to_owned(), event.sequence);
        if offline.contains(&n) {
            continue;
        }
        let request = &jobs[i][0];
        match step {
            0 if matches!(sources[i], Discovery::Request) => {
                registry.event("root", branch, event, &mut sent);
                known[i] = true;
            }
            1 => {
                match sources[i] {
                    Discovery::Request if !known[i] => continue,
                    Discovery::Request => registry.tracked_event("root", branch, event, &mut sent),
                    Discovery::Delivery => {
                        registry.remember_request(branch, request);
                        registry.tracked_event("root", branch, event, &mut sent);
                    }
                    Discovery::Approval => {
                        registry.ensure_announced("root", "m", &request.id, branch, &mut sent);
                    }
                    Discovery::Pending => {
                        let mut snapshot = Subagents::default();
                        snapshot.sync_pending("root", branch, &[pending(&jobs[i], true)]);
                        registry.adopt(snapshot, &HashMap::new());
                    }
                }
                known[i] = true;
                seen[i] = true;
            }
            2 => {
                registry.tracked_event("root", branch, event, &mut sent);
                last_result = i == 1 && known[i];
            }
            _ => {}
        }
    }
    registry.adopt(Subagents::default(), &heads);
    let state = registry
        .members
        .get("m")
        .and_then(|member| member.state.as_ref());
    let missed = &order[offline.clone()];
    let ambiguous_handoff = last_result
        && !check
        && branches[0] != branches[1]
        && jobs[1][0].create_at < jobs[0][1].create_at
        && seen[0]
        && matches!(sources[0], Discovery::Pending | Discovery::Approval)
        && missed.contains(&(0, 2))
        && missed.contains(&(1, 1));
    if ambiguous_handoff {
        if state != Some(&StateUpdate::Idle(v2::IdleStateUpdate::new())) {
            failures.push(format!(
                "expected idle without a reason: {} {state:?}",
                context()
            ));
        }
    } else if last_result
        && !matches!(state, Some(StateUpdate::Idle(idle)) if json!(idle)["error"]["message"] == "new failed")
    {
        failures.push(format!("lost result: {} {state:?}", context()));
    }
    if (seen.contains(&true) || last_result) && !matches!(state, Some(StateUpdate::Idle(_))) {
        failures.push(format!("not idle after check: {} {state:?}", context()));
    }
    if !registry.background().is_empty() {
        failures.push(format!("still in background: {}", context()));
    }
    failures
}
