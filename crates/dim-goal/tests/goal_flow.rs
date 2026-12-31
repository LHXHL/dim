use crate::support;

use dim_agent_runtime::SessionLines;
use dim_agent_types::{EventKind, InputMode};
use serde_json::json;
use support::*;

const OBJECTIVE: &str = "ship it";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn goal_get_reads_its_committed_state_without_transcript_replay() {
    let mut fixture = Fixture::start().await;
    assert!(
        fixture
            .client
            .features()
            .iter()
            .any(|name| name == "session.goal.get.run")
    );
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
    let writes: Vec<_> = fixture
        .settled_writes("main")
        .await
        .into_iter()
        .filter(|write| write.sequence <= sequence)
        .collect();
    assert_eq!(
        writes.len(),
        2,
        "the set commits exactly its record and trigger: {writes:#?}"
    );
    assert_eq!(
        writes[0].sequence + 1,
        writes[1].sequence,
        "the change inputs are adjacent"
    );
    assert_eq!(
        writes[1].sequence, sequence,
        "the method replies with the trigger's sequence"
    );
    assert_eq!(writes[0].mode, InputMode::Append);
    assert_eq!(writes[0].blocks, 1, "{}", writes[0].text);
    assert_eq!(
        writes[0].text,
        texts::set_state("main", OBJECTIVE, &texts::trigger(&writes[1]), false)
    );
    assert_eq!(writes[1].mode, InputMode::Queue);
    assert_eq!(writes[1].blocks, 1, "{}", writes[1].text);
    assert_eq!(writes[1].text, texts::set("main", OBJECTIVE));
    let all = fixture.events("main", 0).await;
    let state = all
        .iter()
        .find(|event| event.sequence == writes[0].sequence)
        .expect("the state record");
    let EventKind::InputMessage(data) = &state.kind else {
        panic!("the state record is an input message")
    };
    let dim_agent_types::InputBlock::Raw { text, key, retire } = &data.blocks[0];
    assert_eq!(
        text,
        &texts::set_state("main", OBJECTIVE, &texts::trigger(&writes[1]), false)
    );
    assert_eq!(key.as_deref(), Some("goal:state"));
    assert!(!retire);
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ended_line_reads_its_committed_goal_and_refuses_changes() {
    let mut fixture = Fixture::start().await;
    let id = fixture
        .new_session(&["goal_update", "wait", "branch"])
        .await;
    let session = fixture.agent.get_session(&id).unwrap();
    let at = session.sequence("main").unwrap();
    let created = fixture
        .client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId": &id,
                "parentBranchId": "main",
                "at": at,
                "prompt": "line work"
            }),
        )
        .await
        .unwrap();
    let child = created["branch"]["branchId"].as_str().unwrap().to_owned();
    let set = fixture
        .client
        .rpc(
            "session.goal.set",
            json!({
                "sessionId": &id,
                "branchId": &child,
                "objective": "finish the line work"
            }),
        )
        .await
        .unwrap();
    fixture
        .client
        .rpc(
            "session.goal.pause",
            json!({ "sessionId": &id, "branchId": &child }),
        )
        .await
        .unwrap();
    fixture
        .client
        .rpc(
            "session.branch_end",
            json!({ "sessionId": &id, "branchId": &child }),
        )
        .await
        .unwrap();

    let read: dim_agent_types::GoalRead = fixture
        .client
        .typed(
            "session.goal.get",
            json!({ "sessionId": &id, "branchId": &child }),
        )
        .await
        .unwrap();
    let value = serde_json::to_value(&read).unwrap();
    assert_eq!(value["branchId"], json!(child));
    assert_eq!(
        value["goal"]["objective"],
        json!("finish the line work"),
        "the ended line reads its committed goal"
    );
    assert_eq!(value["goal"]["status"]["kind"], json!("paused"));

    let stopped = fixture
        .client
        .rpc(
            "session.goal.get",
            json!({"sessionId":id,"branchId":child,"run":set["sequence"]}),
        )
        .await
        .unwrap();
    assert_eq!(stopped["run"]["status"], "stopped");

    let error = fixture
        .client
        .rpc(
            "session.goal.set",
            json!({
                "sessionId": &id,
                "branchId": &child,
                "objective": "another objective"
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(dim_client::app_error(&error), Some("branch_ended"));
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_line_reads_its_own_goal() {
    let mut fixture = Fixture::start().await;
    let id = fixture
        .new_session(&["goal_update", "wait", "branch"])
        .await;
    let session = fixture.agent.get_session(&id).unwrap();
    let at = session.sequence("main").unwrap();
    let created = fixture
        .client
        .rpc(
            "session.branch_create",
            json!({
                "sessionId": &id,
                "parentBranchId": "main",
                "at": at,
                "prompt": "line work"
            }),
        )
        .await
        .unwrap();
    let child = created["branch"]["branchId"].as_str().unwrap().to_owned();
    fixture
        .client
        .rpc(
            "session.goal.set",
            json!({
                "sessionId": &id,
                "branchId": "main",
                "objective": "the main objective"
            }),
        )
        .await
        .unwrap();
    fixture
        .client
        .rpc(
            "session.goal.set",
            json!({
                "sessionId": &id,
                "branchId": &child,
                "objective": "the line objective"
            }),
        )
        .await
        .unwrap();

    let read: dim_agent_types::GoalRead = fixture
        .client
        .typed(
            "session.goal.get",
            json!({ "sessionId": &id, "branchId": &child }),
        )
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&read).unwrap()["goal"]["objective"],
        json!("the line objective"),
        "a named live line reads its own goal"
    );
    let read: dim_agent_types::GoalRead = fixture
        .client
        .typed(
            "session.goal.get",
            json!({ "sessionId": &id, "branchId": "main" }),
        )
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&read).unwrap()["goal"]["objective"],
        json!("the main objective"),
        "main reads its own goal"
    );
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replacement_pauses_a_goal_that_is_choosing_its_next_turn() {
    let mut fixture = Fixture::start().await;
    let id = fixture.id.clone();
    let first = fixture
        .client
        .rpc(
            "session.submit",
            json!({"sessionId": id, "branchId": "main", "text": "original question"}),
        )
        .await
        .unwrap();
    let at = first["event"]["sequence"].as_u64().unwrap();
    fixture.idle_on(&id, "main").await;
    let next = fixture.events("main", 0).await.last().unwrap().sequence + 1;
    let mut hold =
        dim_goal::testing::hold_stage(&id, "main", dim_goal::testing::Stage::Decision, next, None);
    fixture
        .goal("set", json!({"objective": OBJECTIVE}))
        .await
        .unwrap();
    let ended = tokio::time::timeout(std::time::Duration::from_secs(300), hold.arrived())
        .await
        .expect("the goal reached its continuation decision");
    assert!(ended >= next);
    let parent = json!({"sessionId": id, "branchId": "main"});
    let active = fixture
        .client
        .rpc("session.goal.get", parent.clone())
        .await
        .unwrap();
    assert_eq!(active["goal"]["status"]["kind"], "active", "{active}");
    let reply = tokio::time::timeout(
        std::time::Duration::from_secs(300),
        fixture.client.rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": "main", "at": at,
                "submissionId": uuid::Uuid::new_v4().to_string(), "text": "edited question"
            }),
        ),
    )
    .await
    .expect("the replacement pauses the pending decision")
    .unwrap();
    hold.release();
    let child = reply["branch"]["branchId"].as_str().unwrap();
    assert_eq!(reply["defaultBranchId"], child);
    let old = fixture
        .client
        .rpc("session.goal.get", parent)
        .await
        .unwrap();
    assert_eq!(old["goal"]["status"]["kind"], "paused", "{old}");
    let new = fixture
        .client
        .rpc(
            "session.goal.get",
            json!({"sessionId": id, "branchId": child}),
        )
        .await
        .unwrap();
    assert!(new["goal"].is_null(), "{new}");
    fixture.close().await;
}
