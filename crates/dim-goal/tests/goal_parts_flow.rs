use crate::support;
use dim_agent_runtime::{LineCall, RouteError, SessionLines};

use dim_agent_types::{BranchSource, EventKind, InputBlock, InputMode, ToolContent, ToolResult};
use serde_json::json;
use support::parts::*;

use support::texts;

fn tool_text(result: &ToolResult) -> String {
    match &result.content {
        ToolContent::Text(text) => text.clone(),
        ToolContent::Blocks(_) => panic!("a text result"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn goal_reads_current_settings_and_stops_decisions_on_read_failure() {
    let env = Env::start().await;
    env.set_limit(1);
    let set = env.set("ship it").await;
    let end = env.turn("main", &[&set]);
    let continuation = env.wait_for("main", r#"kind="continuation""#).await;
    assert_eq!(
        continuation.text,
        texts::continuation("main", 1, Some(1), 0, end.sequence)
    );
    assert_eq!(
        env.writes("main").await.len(),
        3,
        "the set trigger, its state record and one continuation"
    );

    std::fs::write(env.home().join("goal.json"), r#"{"maxContinuations":0}"#).unwrap();
    env.turn("main", &[&continuation]);
    assert_eq!(
        env.settled("main").await.len(),
        3,
        "an unreadable limit must not produce an automatic input"
    );

    std::fs::write(env.home().join("goal.json"), r#"{"maxContinuations":null}"#).unwrap();
    env.turn("main", &[]);
    assert_eq!(
        env.settled("main").await.len(),
        3,
        "an explicit null must not produce an automatic input"
    );

    let interrupt = env.interrupt("main");
    let pause = env.wait_for("main", r#"reason="interrupted""#).await;
    assert_eq!(
        pause.text,
        texts::automatic_pause(
            "main",
            "ship it",
            "interrupted",
            "the user interrupted the turn",
            interrupt.sequence
        )
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_line_without_a_goal_reads_no_settings_at_its_turn_ends() {
    let env = Env::start().await;
    env.set_limit(1);
    for step in 0..3 {
        let input = env.emit("main", user(&format!("step {step}"), InputMode::Queue));
        env.turn_ids("main", &[&input.id]);
    }
    assert!(
        env.settled("main").await.is_empty(),
        "no goal, so nothing is written"
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_goal_update_tool_writes_its_report_and_refuses_bad_arguments() {
    let env = Env::start().await;
    let set = env.set("ship it").await;
    assert_eq!(set.blocks.len(), 1, "a change trigger is one block");

    let refused = env
        .tool("main", json!({"status": "elsewhere", "summary": "x"}))
        .await;
    assert_eq!(refused.is_error, Some(true));
    assert_eq!(tool_text(&refused), texts::TOOL_INVALID);
    let refused = env.tool("main", json!({"status": "completed"})).await;
    assert_eq!(refused.is_error, Some(true));
    assert_eq!(tool_text(&refused), texts::TOOL_INVALID);
    assert_eq!(
        env.settled("main").await.len(),
        2,
        "the set trigger and its record; refusals write nothing"
    );

    let accepted = env
        .tool(
            "main",
            json!({"status": "completed", "summary": "all done"}),
        )
        .await;
    assert_eq!(accepted.is_error, None);
    assert_eq!(tool_text(&accepted), "goal_update recorded: completed.");
    let report = env.wait_for("main", r#"op="completed""#).await;
    assert_eq!(report.text, texts::report("main", "completed", "all done"));
    assert_eq!(report.mode, InputMode::Append);

    let accepted = env
        .tool("main", json!({"status": "blocked", "summary": "need keys"}))
        .await;
    assert_eq!(tool_text(&accepted), "goal_update recorded: blocked.");
    let report = env.wait_for("main", r#"op="blocked""#).await;
    assert_eq!(report.text, texts::report("main", "blocked", "need keys"));
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_user_pause_survives_repeated_blocked_reports_in_the_running_turn() {
    let env = Env::start().await;
    let set = env.set("ship it").await;
    env.turn_start("main", "turn");
    env.consume("main", &set.id);
    env.goal("pause", json!({})).await.unwrap();
    let paused = env.timeline("main").committed();
    for summary in ["need a key", "still waiting"] {
        let result = env
            .tool("main", json!({"status": "blocked", "summary": summary}))
            .await;
        assert_eq!(
            env.goal("get", json!({})).await.unwrap()["goal"]["status"],
            json!({"kind": "paused", "reason": "user"})
        );
        assert_eq!(env.timeline("main").committed(), paused);
        assert_eq!(result.is_error, None);
        assert_eq!(
            tool_text(&result),
            "The user paused the goal. This blocked report did not change its status."
        );
    }
    let end = env.end_turn("main", "turn", "completed");
    env.dispatched("main", end.sequence).await;
    assert_eq!(
        env.goal("get", json!({})).await.unwrap()["goal"]["status"],
        json!({"kind": "paused", "reason": "user"})
    );
    env.close().await;
}

#[tokio::test]
async fn a_user_pause_wins_in_both_write_orders_with_a_blocked_report() {
    use dim_goal::testing::{HeldStage, Stage, hold_stage};

    async fn second<T>(mut batch: HeldStage, head: u64, call: impl Future<Output = T>) -> T {
        assert_eq!(batch.arrived().await, head);
        let mut call = std::pin::pin!(call);
        assert!(futures_util::poll!(&mut call).is_pending());
        batch.release();
        call.await
    }

    for pause_first in [true, false] {
        let env = Env::start().await;
        env.set("ship it").await;
        let head = env.timeline("main").committed();
        let batch = hold_stage(env.session_id(), "main", Stage::Batch, head, Some(head));
        let pause = env.goal("pause", json!({}));
        let report = env.tool("main", json!({"status":"blocked","summary":"need a key"}));
        let (pause, report) = if pause_first {
            tokio::join!(pause, second(batch, head, report))
        } else {
            tokio::join!(second(batch, head, pause), report)
        };
        pause.unwrap();
        assert_eq!(report.is_error, None);
        let read = env.goal("get", json!({})).await.unwrap();
        assert_eq!(
            read["goal"]["status"],
            json!({"kind":"paused","reason":"user"})
        );
        let writes = env.writes("main").await;
        assert_eq!(
            writes
                .iter()
                .any(|block| block.marker.contains(r#"op="blocked""#)),
            !pause_first
        );
        env.close().await;
    }
}

#[tokio::test]
async fn a_user_pause_allows_completion_and_does_not_follow_a_replacement_goal() {
    let env = Env::start().await;
    env.set("first").await;
    env.goal("pause", json!({})).await.unwrap();
    let result = env
        .tool("main", json!({"status":"completed","summary":"done"}))
        .await;
    assert_eq!(result.is_error, None);
    assert_eq!(tool_text(&result), "goal_update recorded: completed.");
    let read = env.goal("get", json!({})).await.unwrap();
    assert_eq!(read["goal"]["status"]["kind"], "completed");

    env.goal("pause", json!({})).await.unwrap();
    env.goal("set", json!({"objective":"second"}))
        .await
        .unwrap();
    let result = env
        .tool("main", json!({"status":"blocked","summary":"need a key"}))
        .await;
    assert_eq!(result.is_error, None);
    assert_eq!(tool_text(&result), "goal_update recorded: blocked.");
    let read = env.goal("get", json!({})).await.unwrap();
    assert_eq!(read["goal"]["objective"], "second");
    assert_eq!(read["goal"]["status"]["kind"], "blocked");
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_guide_entry_and_the_tool_declaration_are_the_shipped_texts() {
    let env = Env::start().await;
    let guide = env.guide("main");
    assert!(guide.contains(texts::ENTRY), "{guide:?}");
    let definitions = env.definitions();
    let tool = definitions
        .iter()
        .find(|definition| definition.name == "goal_update")
        .unwrap_or_else(|| panic!("no goal_update: {definitions:#?}"));
    assert_eq!(tool.description, texts::TOOL_DESCRIPTION);
    assert_eq!(
        serde_json::to_value(&tool.input_schema).unwrap(),
        json!({
            "type": "object",
            "properties": {
                "status": {"type": "string", "enum": ["completed", "blocked"]},
                "summary": {"type": "string", "minLength": 1, "maxLength": 2000},
            },
            "required": ["status", "summary"],
            "additionalProperties": false,
        })
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_absent_limit_continues_past_twenty_turns() {
    let env = Env::start().await;
    let set = env.set("ship it").await;
    env.turn("main", &[&set]);
    let mut continuation = env.wait_for("main", r#"kind="continuation""#).await;
    for count in 1..21 {
        assert!(
            !continuation.marker.contains("limit="),
            "an absent limit writes no limit: {continuation:#?}"
        );
        let end = env.tool_turn("main", &[&continuation]);
        continuation = env
            .wait_for(
                "main",
                &format!(
                    r#"kind="continuation" count="{}" after="{}""#,
                    count + 1,
                    end.sequence
                ),
            )
            .await;
    }
    let writes = env.settled("main").await;
    assert_eq!(
        writes.len(),
        23,
        "the set trigger, its record and 21 continuations: {writes:#?}"
    );
    assert!(
        writes
            .iter()
            .all(|block| !block.marker.contains(r#"op="pause""#)),
        "an absent limit never pauses: {writes:#?}"
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_explicit_limit_pauses_after_the_fifth_continuation_turn() {
    let env = Env::start().await;
    env.set_limit(5);
    let set = env.set("ship it").await;
    env.turn("main", &[&set]);
    let mut continuation = env.wait_for("main", r#"kind="continuation""#).await;
    for count in 1..5 {
        let end = env.tool_turn("main", &[&continuation]);
        continuation = env
            .wait_for(
                "main",
                &format!(
                    r#"kind="continuation" count="{}" limit="5" after="{}""#,
                    count + 1,
                    end.sequence
                ),
            )
            .await;
    }
    let end = env.tool_turn("main", &[&continuation]);
    let pause = env.wait_for("main", r#"reason="limit""#).await;
    assert_eq!(
        pause.text,
        texts::automatic_pause(
            "main",
            "ship it",
            "limit",
            "the automatic continuation limit was reached",
            end.sequence
        )
    );
    assert_eq!(
        env.settled("main").await.len(),
        8,
        "the set trigger, its record, five continuations and the pause"
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn three_continued_text_only_turns_pause_no_progress() {
    let env = Env::start().await;
    let set = env.set("ship it").await;
    let end = env.turn("main", &[&set]);
    let first = env
        .wait_for("main", r#"kind="continuation" count="1""#)
        .await;
    assert_eq!(
        first.text,
        texts::continuation("main", 1, None, 0, end.sequence)
    );

    let end = env.turn("main", &[&first]);
    let second = env
        .wait_for("main", r#"kind="continuation" count="2""#)
        .await;
    assert_eq!(
        second.text,
        texts::continuation("main", 2, None, 1, end.sequence)
    );

    let end = env.turn("main", &[&second]);
    let third = env
        .wait_for("main", r#"kind="continuation" count="3""#)
        .await;
    assert_eq!(
        third.text,
        texts::continuation("main", 3, None, 2, end.sequence)
    );

    let end = env.turn("main", &[&third]);
    let pause = env.wait_for("main", r#"reason="no_progress""#).await;
    assert_eq!(
        pause.text,
        texts::automatic_pause(
            "main",
            "ship it",
            "no_progress",
            "the goal made no tool call in its last 3 continued turns",
            end.sequence
        )
    );
    assert_eq!(
        env.settled("main").await.len(),
        6,
        "the set trigger, its record, three continuations and the pause"
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tool_call_or_operator_input_resets_the_streak() {
    let env = Env::start().await;
    let set = env.set("ship it").await;
    env.turn("main", &[&set]);
    let first = env
        .wait_for("main", r#"kind="continuation" count="1""#)
        .await;
    let end = env.tool_turn("main", &[&first]);
    let second = env
        .wait_for("main", r#"kind="continuation" count="2""#)
        .await;
    assert_eq!(
        second.text,
        texts::continuation("main", 2, None, 0, end.sequence)
    );
    env.close().await;

    let env = Env::start().await;
    let set = env.set("ship it").await;
    env.turn("main", &[&set]);
    let first = env
        .wait_for("main", r#"kind="continuation" count="1""#)
        .await;
    env.turn("main", &[&first]);
    let second = env
        .wait_for("main", r#"kind="continuation" count="2""#)
        .await;
    env.turn("main", &[&second]);
    let third = env
        .wait_for("main", r#"kind="continuation" count="3""#)
        .await;
    let operator = env.emit("main", user("also the changelog", InputMode::Queue));
    let end = env.turn_ids("main", &[&third.id, &operator.id]);
    let fourth = env
        .wait_for(
            "main",
            &format!(
                r#"kind="continuation" count="1" after="{}" idle="1""#,
                end.sequence
            ),
        )
        .await;
    assert_eq!(
        fourth.text,
        texts::continuation("main", 1, None, 1, end.sequence)
    );
    assert!(
        env.settled("main")
            .await
            .iter()
            .all(|block| !block.text.contains(r#"reason="no_progress""#)),
        "the operator input keeps the goal running"
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reload_drops_the_streak_and_explicit_resume_starts_at_zero() {
    let env = Env::start().await;
    let mut seed = env.seed_new("load-streak").await;
    let set = seed.append(
        "main",
        message(
            vec![raw(&texts::set("main", "ship it"), None, false)],
            InputMode::Queue,
        ),
    );
    seed.append(
        "main",
        goal_state(Some("ship it"), serde_json::json!({"kind":"active"}), false),
    );
    seed.append(
        "main",
        EventKind::TurnStart(dim_agent_types::TurnStartData {
            turn_id: "t1".into(),
        }),
    );
    seed.append(
        "main",
        EventKind::InputConsumed(dim_agent_types::InputConsumedData {
            input_id: set.id.clone(),
        }),
    );
    let end = seed.append("main", turn_end_with("t1", "completed"));
    let first = seed.append(
        "main",
        message(
            vec![raw(
                &texts::continuation("main", 1, None, 0, end.sequence),
                None,
                false,
            )],
            InputMode::Queue,
        ),
    );
    seed.append(
        "main",
        EventKind::TurnStart(dim_agent_types::TurnStartData {
            turn_id: "t2".into(),
        }),
    );
    seed.append(
        "main",
        EventKind::InputConsumed(dim_agent_types::InputConsumedData {
            input_id: first.id.clone(),
        }),
    );
    let end = seed.append("main", turn_end_with("t2", "completed"));
    seed.append(
        "main",
        message(
            vec![raw(
                &texts::continuation("main", 2, None, 1, end.sequence),
                None,
                false,
            )],
            InputMode::Queue,
        ),
    );
    seed.finish().await;

    let env = env.restore_seeded("load-streak").await;
    assert_eq!(
        env.settled("main").await.len(),
        3,
        "the restore repeats no decision"
    );
    assert_eq!(
        env.goal("get", serde_json::json!({})).await.unwrap()["goal"]["status"]["kind"],
        "paused"
    );
    let old = env.writes("main").await[2].clone();
    env.turn("main", &[&old]);
    assert_eq!(env.settled("main").await.len(), 3);
    env.goal("resume", serde_json::json!({})).await.unwrap();
    let resume = env.wait_for("main", r#"op="resume""#).await;
    let end = env.turn("main", &[&resume]);
    let first = env
        .wait_for(
            "main",
            &format!(r#"kind="continuation" count="1" after="{}""#, end.sequence),
        )
        .await;
    assert_eq!(
        first.text,
        texts::continuation("main", 1, None, 0, end.sequence)
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_open_background_task_defers_the_turn_end_until_its_end() {
    let env = Env::start().await;
    let set = env.set("ship it").await;
    env.turn("main", &[&set]);
    let first = env
        .wait_for("main", r#"kind="continuation" count="1""#)
        .await;
    env.turn_start("main", "bg");
    env.tool_call("main", "bg");
    env.consume("main", &first.id);
    env.exec_started("main", "bg", "task-1");
    env.end_turn("main", "bg", "completed");
    assert_eq!(
        env.settled("main").await.len(),
        3,
        "an open task defers the turn end"
    );
    env.exec_ended("main", "task-1", "completed");
    assert_eq!(
        env.settled("main").await.len(),
        3,
        "a completed end waits for its wake"
    );

    let wake = env.write_message(
        "main",
        vec![raw(
            "<dim-notification task=\"task-1\">\nbackground task finished\n</dim-notification>",
            None,
            false,
        )],
        InputMode::Queue,
    );
    let end = env.turn_ids("main", &[&wake.id]);
    let second = env
        .wait_for("main", r#"kind="continuation" count="2""#)
        .await;
    assert_eq!(
        second.text,
        texts::continuation("main", 2, None, 0, end.sequence)
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_background_end_takes_the_deferred_decision_once() {
    let env = Env::start().await;
    let set = env.set("ship it").await;
    env.turn("main", &[&set]);
    let first = env
        .wait_for("main", r#"kind="continuation" count="1""#)
        .await;
    env.turn_start("main", "bg");
    env.tool_call("main", "bg");
    env.consume("main", &first.id);
    env.exec_started("main", "bg", "task-1");
    let end = env.end_turn("main", "bg", "completed");
    assert_eq!(env.settled("main").await.len(), 3);

    env.exec_ended("main", "task-1", "cancelled");
    let second = env
        .wait_for("main", r#"kind="continuation" count="2""#)
        .await;
    assert_eq!(
        second.text,
        texts::continuation("main", 2, None, 0, end.sequence)
    );
    assert_eq!(
        env.settled("main").await.len(),
        4,
        "the deferred decision runs exactly once"
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reloaded_goal_does_not_wait_for_or_continue_after_an_old_task() {
    let env = Env::start().await;
    let mut seed = env.seed_new("load-open-task").await;
    let set = seed.append(
        "main",
        message(
            vec![raw(&texts::set("main", "ship it"), None, false)],
            InputMode::Queue,
        ),
    );
    seed.append(
        "main",
        goal_state(Some("ship it"), serde_json::json!({"kind":"active"}), false),
    );
    seed.append(
        "main",
        EventKind::TurnStart(dim_agent_types::TurnStartData {
            turn_id: "t1".into(),
        }),
    );
    seed.append(
        "main",
        EventKind::InputConsumed(dim_agent_types::InputConsumedData {
            input_id: set.id.clone(),
        }),
    );
    let end = seed.append("main", turn_end_with("t1", "completed"));
    let first = seed.append(
        "main",
        message(
            vec![raw(
                &texts::continuation("main", 1, None, 0, end.sequence),
                None,
                false,
            )],
            InputMode::Queue,
        ),
    );
    seed.append(
        "main",
        EventKind::TurnStart(dim_agent_types::TurnStartData {
            turn_id: "t2".into(),
        }),
    );
    seed.append(
        "main",
        EventKind::InputConsumed(dim_agent_types::InputConsumedData {
            input_id: first.id.clone(),
        }),
    );
    seed.append(
        "main",
        EventKind::ToolCall(dim_agent_types::ToolCallData {
            turn_id: "t2".into(),
            request_id: "r".into(),
            calls: vec![dim_agent_types::ToolCall {
                id: "c".into(),
                name: "exec".into(),
                input: serde_json::Map::new(),
            }],
        }),
    );
    seed.append(
        "main",
        EventKind::ExecStarted(dim_agent_types::ExecStartedData {
            turn_id: "t2".into(),
            request_id: "r".into(),
            call_id: "c".into(),
            task_id: "task-1".into(),
            description: "background work".into(),
            title: None,
            output_path: "/dev/null".into(),
            env: None,
        }),
    );
    seed.append("main", turn_end_with("t2", "completed"));
    seed.finish().await;

    let env = env.restore_seeded("load-open-task").await;
    assert_eq!(
        env.settled("main").await.len(),
        2,
        "the open task defers the end"
    );
    env.exec_ended("main", "task-1", "cancelled");
    assert_eq!(
        env.goal("get", serde_json::json!({})).await.unwrap()["goal"]["status"]["kind"],
        "paused"
    );
    assert_eq!(
        env.settled("main").await.len(),
        2,
        "ending an old task does not restart the Goal"
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_reopens_the_goal_and_the_count_restarts() {
    let env = Env::start().await;
    env.set_limit(2);
    let set = env.set("ship it").await;
    let end = env.turn("main", &[&set]);
    let first = env.wait_for("main", r#"kind="continuation""#).await;
    assert_eq!(
        first.text,
        texts::continuation("main", 1, Some(2), 0, end.sequence)
    );

    env.tool("main", json!({"status": "completed", "summary": "done"}))
        .await;
    let report = env.wait_for("main", r#"op="completed""#).await;
    assert_eq!(report.text, texts::report("main", "completed", "done"));
    env.turn("main", &[&first]);
    assert_eq!(
        env.settled("main").await.len(),
        5,
        "a completed goal writes no continuation"
    );

    env.goal("resume", json!({})).await.expect("resume writes");
    let resume = env.wait_for("main", r#"op="resume""#).await;
    assert_eq!(resume.text, texts::resume("main"));
    let end = env.turn("main", &[&report, &resume]);
    let again = env
        .wait_for(
            "main",
            &format!(
                r#"kind="continuation" count="1" limit="2" after="{}""#,
                end.sequence
            ),
        )
        .await;
    assert_eq!(
        again.text,
        texts::continuation("main", 1, Some(2), 0, end.sequence),
        "resume restarts the count"
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_queue_committed_during_the_submission_lookup_holds_the_continuation() {
    let env = Env::start_gated().await;
    env.set_limit(5);
    let set = env.set("make the tests pass").await;
    let _set_end = env.turn("main", &[&set]);
    let first = env
        .wait_for("main", r#"kind="continuation" count="1""#)
        .await;

    let (entered, release) = env.gated().hold_query("input/message");
    let second_end = env.tool_turn("main", &[&first]);
    tokio::time::timeout(std::time::Duration::from_secs(15), entered)
        .await
        .expect("the continuation's submission lookup starts")
        .expect("the held lookup is the continuation's");
    let queued = env
        .session
        .submit("keep going".to_owned(), InputMode::Queue, "main")
        .await
        .expect("the operator input commits");
    assert!(
        queued.sequence > second_end.sequence,
        "the Queue at {} commits after the turn end at {}",
        queued.sequence,
        second_end.sequence
    );

    release.send(()).expect("the lookup answers");
    env.dispatched("main", queued.sequence).await;
    let writes = env.settled("main").await;
    let stale: Vec<String> = writes
        .iter()
        .filter(|block| {
            block.marker.contains(r#"kind="continuation""#)
                && block
                    .marker
                    .contains(&format!(r#"after="{}""#, second_end.sequence))
        })
        .map(|block| format!("{} at {}", block.marker, block.sequence))
        .collect();
    assert!(
        stale.is_empty(),
        "the turn end at {} writes no continuation after the Queue at {} commits inside the lookup window, yet it wrote {stale:?}",
        second_end.sequence,
        queued.sequence
    );
    assert!(
        env.pending_inputs("main").await.contains(&queued.id),
        "the Queue drives the next turn"
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_queue_committed_before_the_decision_holds_the_continuation() {
    let env = Env::start_gated().await;
    env.set_limit(5);
    let set = env.set("make the tests pass").await;
    let _set_end = env.turn("main", &[&set]);
    let first = env
        .wait_for("main", r#"kind="continuation" count="1""#)
        .await;

    let queued = env
        .session
        .submit("keep going".to_owned(), InputMode::Queue, "main")
        .await
        .expect("the operator input commits");
    env.dispatched("main", queued.sequence).await;
    let second_end = env.tool_turn("main", &[&first]);
    let writes = env.settled("main").await;
    assert!(
        !writes.iter().any(|block| {
            block.marker.contains(r#"kind="continuation""#)
                && block
                    .marker
                    .contains(&format!(r#"after="{}""#, second_end.sequence))
        }),
        "a Queue the fold holds before the decision writes no continuation: {writes:#?}"
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_queue_committed_before_the_pause_record_holds_the_pause() {
    let env = Env::start_gated().await;
    env.set_limit(1);
    let set = env.set("make the tests pass").await;
    let _set_end = env.turn("main", &[&set]);
    let first = env
        .wait_for("main", r#"kind="continuation" count="1""#)
        .await;

    let mut held = dim_goal::testing::hold_stage(
        env.session_id(),
        "main",
        dim_goal::testing::Stage::Record,
        first.sequence,
        None,
    );
    let second_end = env.tool_turn("main", &[&first]);
    assert_eq!(
        held.arrived().await,
        second_end.sequence,
        "the pause's record writer answers the turn end at {}",
        second_end.sequence
    );

    let queued = env.emit(
        "main",
        message(vec![raw("keep going", None, false)], InputMode::Queue),
    );
    assert!(
        queued.sequence > second_end.sequence,
        "the Queue at {} commits after the turn end at {}",
        queued.sequence,
        second_end.sequence
    );
    env.dispatched("main", queued.sequence).await;
    held.release();

    let end = env.turn_ids("main", &[&queued.id]);
    env.dispatched("main", end.sequence).await;
    let stale = tokio::time::timeout(std::time::Duration::from_millis(750), async {
        loop {
            let stale: Vec<String> = env
                .settled("main")
                .await
                .iter()
                .filter(|block| {
                    block.marker.contains(r#"kind="state""#)
                        && block.marker.contains(r#"status="paused""#)
                        && block
                            .marker
                            .contains(&format!(r#"after="{}""#, second_end.sequence))
                })
                .map(|block| format!("{} at {}", block.marker, block.sequence))
                .collect();
            if !stale.is_empty() {
                return stale;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(
        stale.is_err(),
        "the turn end at {} writes no pause once the Queue at {} is pending in the fold, yet it wrote {:?}",
        second_end.sequence,
        queued.sequence,
        stale.unwrap_or_default()
    );

    let pause = env.wait_for("main", r#"reason="limit""#).await;
    assert_eq!(
        pause.text,
        texts::automatic_pause(
            "main",
            "make the tests pass",
            "limit",
            "the automatic continuation limit was reached",
            end.sequence
        ),
        "the Queue's own turn end decides the pause"
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_queue_committed_before_the_pause_append_holds_the_pause() {
    let env = Env::start_gated().await;
    env.set_limit(1);
    let set = env.set("make the tests pass").await;
    let _set_end = env.turn("main", &[&set]);
    let first = env
        .wait_for("main", r#"kind="continuation" count="1""#)
        .await;

    let mut held = dim_goal::testing::hold_stage(
        env.session_id(),
        "main",
        dim_goal::testing::Stage::Append,
        first.sequence,
        None,
    );
    let second_end = env.tool_turn("main", &[&first]);
    assert_eq!(
        held.arrived().await,
        second_end.sequence,
        "the pause's record writer answers the turn end at {}",
        second_end.sequence
    );

    let queued = env.emit(
        "main",
        message(vec![raw("keep going", None, false)], InputMode::Queue),
    );
    assert!(
        queued.sequence > second_end.sequence,
        "the Queue at {} commits after the turn end at {}",
        queued.sequence,
        second_end.sequence
    );
    env.dispatched("main", queued.sequence).await;
    held.release();

    let end = env.turn_ids("main", &[&queued.id]);
    let pause = env.wait_for("main", r#"reason="limit""#).await;
    assert_eq!(
        pause.text,
        texts::automatic_pause(
            "main",
            "make the tests pass",
            "limit",
            "the automatic continuation limit was reached",
            end.sequence
        ),
        "the Queue's own turn end decides the pause at {}",
        end.sequence
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_end_pause_does_not_answer_a_later_interrupt() {
    let env = Env::start_gated().await;
    env.set_limit(1);
    let set = env.set("make the tests pass").await;
    let _set_end = env.turn("main", &[&set]);
    let first = env
        .wait_for("main", r#"kind="continuation" count="1""#)
        .await;

    let mut held = dim_goal::testing::hold_stage(
        env.session_id(),
        "main",
        dim_goal::testing::Stage::Record,
        first.sequence,
        None,
    );
    let second_end = env.tool_turn("main", &[&first]);
    assert_eq!(
        held.arrived().await,
        second_end.sequence,
        "the pause's record writer answers the turn end at {}",
        second_end.sequence
    );

    let interrupt = env.interrupt("main");
    env.dispatched("main", interrupt.sequence).await;
    held.release();

    let pause = env.wait_for("main", r#"status="paused""#).await;
    assert!(
        pause.marker.contains(r#"reason="interrupted""#),
        "the interrupt at {} states the pause: {pause:#?}",
        interrupt.sequence
    );
    let stale: Vec<String> = env
        .writes("main")
        .await
        .iter()
        .filter(|block| {
            block.marker.contains(r#"kind="state""#)
                && block.marker.contains(r#"status="paused""#)
                && block
                    .marker
                    .contains(&format!(r#"after="{}""#, second_end.sequence))
        })
        .map(|block| format!("{} at {}", block.marker, block.sequence))
        .collect();
    assert!(
        stale.is_empty(),
        "the turn end at {} writes no pause once the interrupt at {} follows it, yet it wrote {stale:?}",
        second_end.sequence,
        interrupt.sequence
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_end_answered_by_a_newer_change_states_no_pause() {
    let env = Env::start().await;
    env.set_limit(1);
    let set = env.set("make the tests pass").await;
    env.turn("main", &[&set]);
    let first = env
        .wait_for("main", r#"kind="continuation" count="1""#)
        .await;

    let mut writer = dim_goal::testing::hold_stage(
        env.session_id(),
        "main",
        dim_goal::testing::Stage::Writer,
        0,
        None,
    );
    let end = env.tool_turn("main", &[&first]);
    assert_eq!(
        writer.arrived().await,
        end.sequence,
        "the turn end at {} writes its record",
        end.sequence
    );

    env.goal("edit", json!({"objective": "ship the fix"}))
        .await
        .expect("the edit writes");
    let edit = env.wait_for("main", r#"op="edit""#).await;
    let mut released = dim_goal::testing::hold_stage(
        env.session_id(),
        "main",
        dim_goal::testing::Stage::Released,
        end.sequence,
        Some(end.sequence),
    );
    writer.release();
    assert_eq!(
        released.arrived().await,
        end.sequence,
        "the record at {} answers its caller instead of deciding again",
        end.sequence
    );
    released.release();

    let writes = env.writes("main").await;
    let states: Vec<String> = writes
        .iter()
        .filter(|block| block.marker.contains(r#"kind="state""#))
        .map(|block| block.text.clone())
        .collect();
    assert!(
        states
            .iter()
            .all(|state| !state.contains(r#"status="paused""#)),
        "the answered record states no pause, yet the states are {states:?}"
    );
    assert_eq!(
        states.last(),
        Some(&texts::edit_state(
            "main",
            "ship the fix",
            &texts::trigger(&edit),
            false
        )),
        "the edit states the newest goal"
    );

    let next = env.tool_turn("main", &[]);
    let pause = env
        .wait_for("main", r#"kind="state" status="paused""#)
        .await;
    assert_eq!(
        pause.text,
        texts::automatic_pause(
            "main",
            "ship the fix",
            "limit",
            "the automatic continuation limit was reached",
            next.sequence
        ),
        "the turn end at {} still pauses at the limit",
        next.sequence
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_turn_end_whose_fact_a_newer_change_answered_decides_once() {
    let env = Env::start().await;
    env.set_limit(1);
    let set = env.set("make the tests pass").await;
    env.turn("main", &[&set]);
    let first = env
        .wait_for("main", r#"kind="continuation" count="1""#)
        .await;

    let mut writer = dim_goal::testing::hold_stage(
        env.session_id(),
        "main",
        dim_goal::testing::Stage::Writer,
        0,
        None,
    );
    let end = env.tool_turn("main", &[&first]);
    assert_eq!(
        writer.arrived().await,
        end.sequence,
        "the turn end at {} writes its record",
        end.sequence
    );

    env.goal("edit", json!({"objective": "ship the fix"}))
        .await
        .expect("the edit writes");
    env.wait_for("main", r#"op="edit""#).await;

    let note = env.emit(
        "main",
        message(vec![raw("a note", None, false)], InputMode::Append),
    );
    let mut second = dim_goal::testing::hold_stage(
        env.session_id(),
        "main",
        dim_goal::testing::Stage::Writer,
        0,
        Some(end.sequence),
    );
    let mut third = dim_goal::testing::hold_stage(
        env.session_id(),
        "main",
        dim_goal::testing::Stage::Writer,
        0,
        Some(end.sequence),
    );
    let mut done = dim_goal::testing::hold_stage(
        env.session_id(),
        "main",
        dim_goal::testing::Stage::Done,
        0,
        Some(end.sequence),
    );
    env.delete_id("main", &note.id);
    assert_eq!(
        second.arrived().await,
        end.sequence,
        "the deleted input states the turn end's record once more"
    );
    writer.release();
    second.release();

    tokio::select! {
        arrived = done.arrived() => assert_eq!(
            arrived, end.sequence,
            "the answered record answers its caller at {}",
            end.sequence
        ),
        arrived = third.arrived() => panic!(
            "the answered record decided again at {arrived}: the live caller loops between the pause and the stale fact"
        ),
    }
    done.release();
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_appended_note_before_the_pause_record_returns_the_turn_end_to_its_continuation() {
    let env = Env::start().await;
    env.set_limit(1);
    let set = env.set("make the tests pass").await;
    env.turn("main", &[&set]);
    let first = env
        .wait_for("main", r#"kind="continuation" count="1""#)
        .await;

    let mut writer = dim_goal::testing::hold_stage(
        env.session_id(),
        "main",
        dim_goal::testing::Stage::Writer,
        0,
        None,
    );
    let end = env.tool_turn("main", &[&first]);
    let written = tokio::time::timeout(std::time::Duration::from_secs(15), writer.arrived())
        .await
        .expect("the turn end writes its record");
    assert_eq!(
        written, end.sequence,
        "the turn end at {} writes its record",
        end.sequence
    );

    let note = env.emit("main", user("a note", InputMode::Append));
    env.dispatched("main", note.sequence).await;
    let mut pause = dim_goal::testing::hold_stage(
        env.session_id(),
        "main",
        dim_goal::testing::Stage::Append,
        end.sequence,
        Some(end.sequence),
    );
    writer.release();

    let continuation = env
        .wait_for(
            "main",
            &format!(
                r#"kind="continuation" count="1" limit="1" after="{}""#,
                end.sequence
            ),
        )
        .await;
    assert!(
        pause.taken().is_none(),
        "the Append at {} takes the limit pause back, but the record at {} reached its append",
        note.sequence,
        end.sequence
    );
    assert_eq!(
        continuation.text,
        texts::continuation("main", 1, Some(1), 0, end.sequence),
        "the turn end at {} continues the goal the Append left running",
        end.sequence
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_appended_note_returns_the_turn_end_to_its_continuation() {
    let env = Env::start_gated().await;
    env.set_limit(1);
    let set = env.set("make the tests pass").await;
    let _set_end = env.turn("main", &[&set]);
    let first = env
        .wait_for("main", r#"kind="continuation" count="1""#)
        .await;

    let mut record = dim_goal::testing::hold_stage(
        env.session_id(),
        "main",
        dim_goal::testing::Stage::Record,
        first.sequence,
        None,
    );
    let end = env.tool_turn("main", &[&first]);
    assert_eq!(
        record.arrived().await,
        end.sequence,
        "the pause's record writer answers the turn end at {}",
        end.sequence
    );

    let note = env.emit("main", user("a note", InputMode::Append));
    env.dispatched("main", note.sequence).await;
    let mut pause = dim_goal::testing::hold_stage(
        env.session_id(),
        "main",
        dim_goal::testing::Stage::Append,
        end.sequence,
        Some(end.sequence),
    );
    let mut retaken = dim_goal::testing::hold_stage(
        env.session_id(),
        "main",
        dim_goal::testing::Stage::Decision,
        end.sequence,
        Some(end.sequence),
    );
    record.release();

    let recorded = tokio::select! {
        _ = pause.arrived() => true,
        _ = retaken.arrived() => false,
    };
    assert!(
        !recorded,
        "the Append at {} takes the limit pause back, but the record at {} reached its append",
        note.sequence, end.sequence
    );
    retaken.release();
    let continuation = env
        .wait_for(
            "main",
            &format!(
                r#"kind="continuation" count="1" limit="1" after="{}""#,
                end.sequence
            ),
        )
        .await;
    assert!(
        pause.taken().is_none(),
        "the Append at {} takes the limit pause back, but the record at {} reached its append",
        note.sequence,
        end.sequence
    );
    assert_eq!(
        continuation.text,
        texts::continuation("main", 1, Some(1), 0, end.sequence),
        "the turn end at {} continues the goal the Append left running",
        end.sequence
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_closing_pause_writes_nothing_while_a_committed_change_is_unfolded() {
    let env = Env::start_gated().await;
    env.set("ship it").await;

    let (written, release) = env.gated().hold_state(None);
    env.goal("clear", json!({})).await.expect("clear writes");
    tokio::time::timeout(std::time::Duration::from_secs(15), written)
        .await
        .expect("the clear's record commits")
        .expect("the held record is the clear's");

    let (env, ()) = tokio::join!(env.restore(), async {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        release.send(()).expect("the record publishes");
    });
    let read = env.goal("get", json!({})).await.unwrap();
    assert!(
        read["goal"].is_null(),
        "the clear wins over the closing pause: {read}"
    );
    let pauses: Vec<String> = env
        .writes("main")
        .await
        .iter()
        .filter(|block| block.marker.contains(r#"reason="interrupted_unload""#))
        .map(|block| format!("{} at {}", block.marker, block.sequence))
        .collect();
    assert!(
        pauses.is_empty(),
        "the close states no pause the clear already replaced, yet it wrote {pauses:?}"
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_committed_after_the_close_caught_up_leaves_no_pause() {
    let env = Env::start_gated().await;
    env.set("ship it").await;
    let head = env.timeline("main").committed();
    env.dispatched("main", head).await;

    let timeline = env.timeline("main");
    let mut closing = dim_goal::testing::hold_stage(
        env.session_id(),
        "main",
        dim_goal::testing::Stage::Closing,
        head,
        None,
    );
    let change = texts::pause("main");
    let (env, ()) = tokio::join!(env.restore(), async {
        closing.arrived().await;
        timeline
            .append(message(vec![raw(&change, None, false)], InputMode::Append).into())
            .expect("the change commits inside the close");
        closing.release();
    });
    let pauses: Vec<String> = env
        .writes("main")
        .await
        .iter()
        .filter(|block| block.marker.contains(r#"reason="interrupted_unload""#))
        .map(|block| format!("{} at {}", block.marker, block.sequence))
        .collect();
    assert!(
        pauses.is_empty(),
        "the close states no pause at a head its snapshot does not hold, yet it wrote {pauses:?}"
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_creation_that_folds_while_the_settlement_holds_admission_is_ended() {
    let env = Env::start().await;
    let set = env.set("make the tests pass").await;
    let end = env.turn("main", &[&set]);
    let evaluation = end.sequence;
    let first = env
        .open_branch(
            "main",
            "check the result",
            BranchSource::Host {
                operation_id: format!("goal:evaluate:{evaluation}"),
            },
        )
        .await;
    env.dispatched("main", env.timeline("main").committed())
        .await;

    let mut record = dim_goal::testing::hold_stage(
        env.session_id(),
        "main",
        dim_goal::testing::Stage::Record,
        evaluation,
        None,
    );
    let conclusion = texts::conclusion("main", &first, evaluation, "done", "DONE: verified");
    let conclusion = env
        .write_message(
            "main",
            vec![raw(&conclusion, None, false)],
            InputMode::Append,
        )
        .sequence;
    assert_eq!(
        record.arrived().await,
        conclusion,
        "the conclusion's record writer answers the conclusion at {conclusion}"
    );

    let evaluator = env
        .open_branch(
            "main",
            "check the result",
            BranchSource::Host {
                operation_id: format!("goal:evaluate:{evaluation}"),
            },
        )
        .await;
    env.dispatched("main", env.timeline("main").committed())
        .await;

    let written = dim_goal::testing::hold_input(env.session_id(), "main", conclusion);
    let mut ended = dim_agent_capabilities::timeline_tree::testing::hold_end_record(
        env.session_id(),
        &evaluator,
    );
    record.release();
    ended.arrived().await;
    ended.release();
    written.release();
    env.dispatched("main", env.timeline("main").committed())
        .await;
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_goal_update_tool_on_an_ended_line_answers_branch_ended() {
    let env = Env::start().await;
    let line = env
        .open_branch(
            "main",
            "line work",
            BranchSource::User {
                operation_id: "test".into(),
            },
        )
        .await;
    env.goal(
        "set",
        json!({ "branchId": &line, "objective": "finish the line work" }),
    )
    .await
    .unwrap();
    env.end_branch(
        &line,
        BranchSource::User {
            operation_id: "test".into(),
        },
    )
    .await;

    let reported = env
        .tool(
            &line,
            json!({ "status": "blocked", "summary": "the line is done" }),
        )
        .await;
    assert_eq!(
        tool_text(&reported),
        format!("branch has ended: {line}"),
        "a report on an ended line answers branch_ended"
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_get_caught_by_its_lines_end_reads_the_committed_goal() {
    let env = Env::start().await;
    let line = env
        .open_branch(
            "main",
            "line work",
            BranchSource::User {
                operation_id: "test".into(),
            },
        )
        .await;
    env.goal(
        "set",
        json!({ "branchId": &line, "objective": "finish the line work" }),
    )
    .await
    .unwrap();

    let mut held = dim_agent_runtime::testing::hold_lifecycle(env.session_id(), &line);
    let session = env.session.clone();
    let id = line.clone();
    let get = tokio::spawn(async move {
        let methods = session
            .session_service::<dim_agent_capabilities::methods::SessionMethods>()
            .expect("session methods mount");
        let accepted = dim_agent_capabilities::methods::SessionMethods::call(
            &methods,
            "session.goal.get".into(),
            json!({ "branchId": &id }),
            None,
            tokio_util::sync::CancellationToken::new(),
            |_| {},
        )
        .expect("the method dispatches");
        accepted.reply.await.expect("the reply sends")
    });
    held.arrived().await;
    env.end_branch(
        &line,
        BranchSource::User {
            operation_id: "test".into(),
        },
    )
    .await;
    held.release();
    let read = get.await.expect("the get completes").unwrap();
    assert_eq!(
        read["goal"]["objective"],
        json!("finish the line work"),
        "a lineEnded lookup answers the committed Goal"
    );
    assert_eq!(
        read["goal"]["status"]["kind"],
        json!("paused"),
        "a read with no live owner applies the load mapping"
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_goal_line_refuses_invalid_change_text_and_writes_nothing() {
    let env = Env::start().await;
    let scope = env.scope();
    for change in [
        json!({"op": "set", "objective": "", "judge": "model"}),
        json!({"op": "set", "objective": "   ", "judge": "model"}),
        json!({"op": "set", "objective": "x".repeat(4001), "judge": "model"}),
        json!({"op": "edit", "objective": ""}),
        json!({"op": "edit", "objective": "x".repeat(4001)}),
        json!({"op": "report", "completed": false, "summary": ""}),
        json!({"op": "report", "completed": true, "summary": "x".repeat(2001)}),
    ] {
        let error = scope
            .line_call(LineCall::new(
                "main",
                "goalLine",
                "change",
                vec![change.clone()],
            ))
            .await
            .expect_err("the goal line refuses invalid text");
        let RouteError::Owner { code, .. } = &error else {
            panic!("the refusal crosses as the owner's failure: {change}: {error:?}");
        };
        assert_eq!(
            code.as_deref(),
            Some("InvalidInput"),
            "the owner refuses {change}: {error:?}"
        );
    }

    let writes = env.writes("main").await;
    assert!(
        !writes
            .iter()
            .any(|block| block.marker.starts_with("<dim-goal kind=\"state\"")),
        "an invalid command writes no Goal record: {writes:#?}"
    );
    assert!(
        !writes
            .iter()
            .any(|block| block.marker.starts_with("<dim-goal kind=\"goal\"")),
        "an invalid command writes no trigger: {writes:#?}"
    );
    assert_eq!(
        env.all_events("main")
            .await
            .iter()
            .filter(|event| matches!(&event.kind, EventKind::Extension(data) if data.key() == "goal/state"))
            .count(),
        0,
        "an invalid command writes no business state"
    );

    let reply = scope
        .line_call(LineCall::new(
            "main",
            "goalLine",
            "change",
            vec![json!({
                "op": "set",
                "objective": "make the tests pass",
                "judge": "model"
            })],
        ))
        .await
        .expect("the goal line takes a valid command")
        .expect("the change answers its sequence");
    let sequence: u64 = serde_json::from_value(reply).expect("the sequence is a number");
    let stored = env.stored("main").await;
    let record = stored
        .iter()
        .find(|record| {
            matches!(&record.event.kind, EventKind::InputMessage(data)
                if data.blocks.iter().any(|block| matches!(block, InputBlock::Raw { key: Some(key), .. } if key == "goal:state")))
        })
        .expect("the change writes its record");
    let trigger = stored
        .iter()
        .find(|record| {
            matches!(&record.event.kind, EventKind::InputMessage(data)
                if matches!(data.blocks.first(), Some(InputBlock::Raw { text, .. }) if text.starts_with("<dim-goal kind=\"goal\" ")))
        })
        .expect("the change writes its trigger");
    let business = stored
        .iter()
        .find(|record| {
            matches!(&record.event.kind, EventKind::Extension(data) if data.key() == "goal/state")
        })
        .expect("the change writes its business state");
    assert_eq!(
        sequence, trigger.event.sequence,
        "the reply names the trigger"
    );
    assert_eq!(
        record.event.sequence + 1,
        trigger.event.sequence,
        "the record precedes the trigger"
    );
    assert_eq!(
        trigger.event.sequence + 1,
        business.event.sequence,
        "the business state ends the batch"
    );
    assert_eq!(
        record.batch_end, trigger.batch_end,
        "record and trigger commit in one batch"
    );
    assert_eq!(
        trigger.batch_end, business.batch_end,
        "business state commits in the same batch"
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_goal_keeps_its_invalid_parameter_answers() {
    let env = Env::start().await;
    for (params, message) in [
        (
            json!({"objective": ""}),
            "objective must be 1 to 4000 characters",
        ),
        (
            json!({"objective": "   "}),
            "objective must be 1 to 4000 characters",
        ),
        (
            json!({"objective": "x".repeat(4001)}),
            "objective must be 1 to 4000 characters",
        ),
        (
            json!({"objective": "", "judge": "nope"}),
            "objective must be 1 to 4000 characters",
        ),
        (
            json!({"objective": "ship it", "judge": "nope"}),
            "judge must be \"model\" or \"evaluator\"",
        ),
    ] {
        let error = env
            .goal("set", params.clone())
            .await
            .expect_err("the method refuses the parameters");
        assert_eq!(error.code, -32602, "{params}: {error:?}");
        assert_eq!(
            error.data.as_ref().map(|data| data.app_error.as_str()),
            Some("invalid_params"),
            "{params}: {error:?}"
        );
        assert_eq!(error.message, message, "{params}");
    }
    assert!(
        env.writes("main").await.is_empty(),
        "a refused command writes nothing"
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_storage_failure_keeps_its_owner_message_on_the_tool_path() {
    let store = std::sync::Arc::new(FailingStore::default());
    let env =
        Env::start_store(store.clone() as std::sync::Arc<dyn dim_agent_runtime::TimelineStore>)
            .await;
    let set = env.set("make the tests pass").await;
    env.dispatched("main", set.sequence).await;

    store.fail_next_append(dim_agent_runtime::AgentError::Storage(
        "fixture write failed".into(),
    ));
    let reported = env
        .tool(
            "main",
            json!({"status": "blocked", "summary": "still blocked"}),
        )
        .await;
    assert_eq!(reported.is_error, Some(true));
    assert_eq!(
        tool_text(&reported),
        "storage: fixture write failed",
        "the tool states the owner's storage failure once"
    );
    env.close_failed().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_storage_failure_keeps_its_owner_answer_on_the_write_path() {
    let store = std::sync::Arc::new(FailingStore::default());
    let env =
        Env::start_store(store.clone() as std::sync::Arc<dyn dim_agent_runtime::TimelineStore>)
            .await;
    let set = env.set("make the tests pass").await;
    env.dispatched("main", set.sequence).await;

    store.fail_next_query(dim_agent_runtime::AgentError::Storage(
        "fixture write failed".into(),
    ));
    let error = env
        .goal("set", json!({"objective": "ship it"}))
        .await
        .expect_err("the storage failure answers a write");
    assert_eq!(
        error.code, -32603,
        "the write keeps the storage code: {error:?}"
    );
    assert!(
        error.data.is_none(),
        "the write keeps the wire answer: {error:?}"
    );
    assert_eq!(
        error.message, "Session operation failed",
        "the write keeps the storage answer: {error:?}"
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fault_keeps_its_owner_answer_on_the_write_path() {
    let store = std::sync::Arc::new(FailingStore::default());
    let env =
        Env::start_store(store.clone() as std::sync::Arc<dyn dim_agent_runtime::TimelineStore>)
            .await;
    let set = env.set("make the tests pass").await;
    env.dispatched("main", set.sequence).await;

    store.fail_next_query(dim_agent_runtime::AgentError::fault(
        "Goal",
        "invalid business state",
    ));
    let error = env
        .goal("set", json!({"objective": "ship it"}))
        .await
        .expect_err("the fault answers a write");
    assert_eq!(
        error.code, -32603,
        "the write keeps the fault code: {error:?}"
    );
    assert!(
        error.data.is_none(),
        "the write keeps the wire answer: {error:?}"
    );
    assert_eq!(
        error.message, "Session operation failed",
        "the write keeps the fault answer: {error:?}"
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fault_keeps_its_owner_message_on_the_tool_path() {
    let store = std::sync::Arc::new(FailingStore::default());
    let env =
        Env::start_store(store.clone() as std::sync::Arc<dyn dim_agent_runtime::TimelineStore>)
            .await;
    let set = env.set("make the tests pass").await;
    env.dispatched("main", set.sequence).await;

    store.fail_next_append(dim_agent_runtime::AgentError::fault(
        "Goal",
        "invalid business state",
    ));
    let reported = env
        .tool(
            "main",
            json!({"status": "blocked", "summary": "still blocked"}),
        )
        .await;
    assert_eq!(reported.is_error, Some(true));
    assert_eq!(
        tool_text(&reported),
        "Goal: invalid business state",
        "the tool states the owner's fault once"
    );
    env.close_failed().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_build_failure_keeps_its_owner_answer() {
    let store = std::sync::Arc::new(FailingStore::default());
    let env =
        Env::start_store(store.clone() as std::sync::Arc<dyn dim_agent_runtime::TimelineStore>)
            .await;
    let set = env.set("make the tests pass").await;
    env.dispatched("main", set.sequence).await;

    store.fail_next_query(dim_agent_runtime::AgentError::Build(
        "fixture build failed".into(),
    ));
    let error = env
        .goal("set", json!({"objective": "ship it"}))
        .await
        .expect_err("the build failure answers a write");
    assert_eq!(
        error.code, -32000,
        "the write keeps the build code: {error:?}"
    );
    assert_eq!(
        error.data.as_ref().map(|data| data.app_error.as_str()),
        Some("session_build_failed"),
        "the write keeps the build code: {error:?}"
    );
    assert_eq!(
        error.message, "Session initialization failed",
        "the write keeps the build message: {error:?}"
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_branch_refusal_keeps_its_owner_code_and_message() {
    let store = std::sync::Arc::new(FailingStore::default());
    let env =
        Env::start_store(store.clone() as std::sync::Arc<dyn dim_agent_runtime::TimelineStore>)
            .await;
    let set = env.set("make the tests pass").await;
    env.dispatched("main", set.sequence).await;

    store.fail_next_query(dim_agent_runtime::AgentError::refused(
        dim_agent_runtime::BranchRefusal::CannotEnd,
        "fixture refusal",
    ));
    let error = env
        .goal("set", json!({"objective": "ship it"}))
        .await
        .expect_err("the refusal answers a write");
    assert_eq!(
        error.code, -32000,
        "the write keeps the refusal code: {error:?}"
    );
    assert_eq!(
        error.data.as_ref().map(|data| data.app_error.as_str()),
        Some("branch_cannot_end"),
        "the write keeps the refusal code: {error:?}"
    );
    assert_eq!(
        error.message, "fixture refusal",
        "the write keeps the refusal message: {error:?}"
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_in_use_failure_keeps_its_owner_answer_on_both_paths() {
    let store = std::sync::Arc::new(FailingStore::default());
    let env =
        Env::start_store(store.clone() as std::sync::Arc<dyn dim_agent_runtime::TimelineStore>)
            .await;
    let set = env.set("make the tests pass").await;
    env.dispatched("main", set.sequence).await;

    store.fail_next_query(dim_agent_runtime::AgentError::InUse("fixture lease".into()));
    let error = env
        .goal("set", json!({"objective": "ship it"}))
        .await
        .expect_err("the in-use failure answers a write");
    assert_eq!(
        error.code, -32000,
        "the write keeps the in-use code: {error:?}"
    );
    assert_eq!(
        error.data.as_ref().map(|data| data.app_error.as_str()),
        Some("session_invalid_input"),
        "the write keeps the in-use code: {error:?}"
    );
    assert!(
        error.message.contains("fixture lease is in use"),
        "the write states the owner's in-use message: {error:?}"
    );

    store.fail_next_append(dim_agent_runtime::AgentError::InUse("fixture lease".into()));
    let reported = env
        .tool(
            "main",
            json!({"status": "blocked", "summary": "still blocked"}),
        )
        .await;
    assert_eq!(reported.is_error, Some(true));
    assert!(
        tool_text(&reported).contains("fixture lease is in use"),
        "the tool states the owner's in-use message: {}",
        tool_text(&reported)
    );
    env.close_failed().await;
}
