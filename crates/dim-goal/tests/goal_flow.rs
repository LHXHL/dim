//! Goal's flows through its assembled parts: the Session part writes change
//! triggers by branch id, the branch part folds the branch's committed facts,
//! states the state in a `goal:state` record and decides continuation. The
//! product profile's agent loop drives the turns these inputs queue.
use crate::support;

use dim_agent_types::InputMode;
use serde_json::json;
use support::*;

const OBJECTIVE: &str = "ship it";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn goal_get_reads_its_committed_state_without_transcript_replay() {
    let mut fixture = Fixture::start().await;
    for (method, params, expected) in [
        ("pause", json!({}), None),
        (
            "edit",
            json!({"objective":"Old goal"}),
            Some(("Old goal", "none")),
        ),
        ("pause", json!({}), Some(("Old goal", "paused"))),
        (
            "edit",
            json!({"objective":"Updated goal"}),
            Some(("Updated goal", "paused")),
        ),
        ("clear", json!({}), None),
    ] {
        let sequence = fixture.goal(method, params).await.unwrap();
        let state: dim_agent_types::GoalRead = fixture
            .client
            .typed(
                "session.goal.get",
                json!({
                    "sessionId":fixture.id,"branchId":"main"
                }),
            )
            .await
            .unwrap();
        assert!(state.through >= sequence);
        assert_eq!(state.branch_id, "main");
        match expected {
            Some((objective, status)) => {
                let goal = state.goal.unwrap();
                assert_eq!(goal.objective, objective);
                assert_eq!(serde_json::to_value(goal.status).unwrap()["kind"], status);
                assert!(!goal.evaluator);
            }
            None => assert!(state.goal.is_none()),
        }
    }
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_set_asks_for_the_objective_and_goal_states_it_in_a_record() {
    let mut fixture = Fixture::start().await;
    let sequence = fixture
        .goal("set", json!({"objective": OBJECTIVE}))
        .await
        .unwrap();
    let writes = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            let writes = fixture.settled_writes("main").await;
            let recorded = writes
                .iter()
                .any(|write| write.text.contains(r#"kind="state""#) && write.sequence > sequence);
            if recorded {
                return writes;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the state record follows the command");
    let trigger = writes
        .iter()
        .position(|write| write.text == texts::set("main", OBJECTIVE))
        .expect("the set trigger: {writes:#?}");
    assert_eq!(
        writes[trigger].sequence, sequence,
        "the method replies with the command input's sequence"
    );
    let record = writes
        .iter()
        .position(|write| write.text.contains(r#"kind="state""#) && write.sequence > sequence)
        .expect("the state record follows the command: {writes:#?}");
    assert!(record > trigger, "the record follows the command");
    assert_eq!(writes[record].mode, InputMode::Append);
    assert_eq!(writes[record].blocks, 1, "{}", writes[record].text);
    assert_eq!(
        writes[record].text,
        texts::set_state("main", OBJECTIVE, &texts::trigger(&writes[trigger]), false)
    );
    assert_eq!(writes[trigger].mode, InputMode::Queue);
    assert_eq!(writes[trigger].blocks, 1, "{}", writes[trigger].text);
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_completed_turn_drives_the_continuation_and_the_limit_pauses_it() {
    let mut fixture = Fixture::start().await;
    fixture.set_limit(1).await;
    let id = fixture.id.clone();
    fixture
        .goal("set", json!({"objective": OBJECTIVE}))
        .await
        .unwrap();
    let paused = fixture.wait_for("main", r#"reason="limit""#).await;
    fixture.idle_on(&id, "main").await;
    let ends = turn_ends(fixture.default_session(), "main").await;
    assert_eq!(ends.len(), 2, "two turns: the set's, the continuation's");
    let continuation = fixture.wait_for("main", r#"kind="continuation""#).await;
    assert_eq!(
        continuation.text,
        texts::continuation("main", 1, Some(1), 0, ends[0]),
        "the continuation counts the turn that drove it"
    );
    assert_eq!(continuation.mode, InputMode::Queue);
    assert_eq!(
        paused.text,
        texts::automatic_pause(
            "main",
            OBJECTIVE,
            "limit",
            "the automatic continuation limit was reached",
            ends[1]
        )
    );
    let writes = fixture.settled_writes("main").await;
    assert_eq!(writes.len(), 4, "{writes:#?}");
    fixture.close().await;
}
