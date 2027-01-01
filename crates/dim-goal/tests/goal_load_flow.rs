use crate::support;
use dim_agent_capabilities::timeline_tree::TreeTestExt;

use dim_agent_runtime::{BranchOptions, TimelineQueryDirection};
use dim_agent_types::{BranchCreateAt, BranchCreateData, BranchSource};
use dim_agent_types::{EventKind, ExtensionEvent, InputConsumedData, InputMode};
use serde_json::json;
use std::time::Duration;
use support::parts::*;
use support::texts;
use tokio_util::sync::CancellationToken;
async fn states(env: &Env) -> Vec<serde_json::Value> {
    env.all_events("main")
        .await
        .into_iter()
        .filter_map(|event| match &event.kind {
            EventKind::Extension(data) if data.key() == "goal/state" => Some(data.data().clone()),
            _ => None,
        })
        .collect()
}

fn state(objective: Option<&str>, status: serde_json::Value) -> EventKind {
    saved_state(
        if objective.is_some() { "set" } else { "clear" },
        objective,
        status,
    )
}

fn paused(reason: &str) -> EventKind {
    saved_state(
        "pause",
        Some("ship it"),
        json!({"kind":"paused","text":reason}),
    )
}

fn saved_state(operation: &str, objective: Option<&str>, status: serde_json::Value) -> EventKind {
    EventKind::Extension(
        ExtensionEvent::new(
            "goal",
            "state",
            json!({
                "schema":"goal-state/v1",
                "operation":operation,
                "objective":objective,
                "state":status,
                "judge":"model",
                "input_id":null
            }),
        )
        .unwrap(),
    )
}

#[tokio::test]
async fn restoring_a_blocked_report_recorded_after_a_user_pause_keeps_it_blocked() {
    let env = Env::start().await;
    let mut seed = env.seed_new("past-report").await;
    seed.append("main", paused("user"));
    seed.append(
        "main",
        saved_state(
            "blocked",
            Some("ship it"),
            json!({"kind":"blocked","text":"need a key"}),
        ),
    );
    seed.finish().await;
    let env = env.restore_seeded("past-report").await;
    let read = env.goal("get", json!({})).await.unwrap();
    assert_eq!(read["goal"]["status"]["kind"], "blocked");
    assert_eq!(states(&env).await.len(), 2);
    env.close().await;
}

#[tokio::test]
async fn blocked_reports_still_apply_after_automatic_pauses() {
    for reason in [
        "limit",
        "no_progress",
        "interrupted",
        "turn_failed",
        "evaluation_failed",
        "interrupted_unload",
        "interrupted_reload",
    ] {
        let env = Env::start().await;
        let mut seed = env.seed_new(reason).await;
        seed.append("main", paused(reason));
        seed.finish().await;
        let env = env.restore_seeded(reason).await;
        let read = env.goal("get", json!({})).await.unwrap();
        assert_eq!(
            read["goal"]["status"],
            json!({"kind":"paused","reason":reason})
        );
        let result = env
            .tool("main", json!({"status":"blocked","summary":"need a key"}))
            .await;
        assert_eq!(result.is_error, None, "{reason}");
        let read = env.goal("get", json!({})).await.unwrap();
        assert_eq!(read["goal"]["status"]["kind"], "blocked", "{reason}");
        env.close().await;
    }
}

#[tokio::test]
async fn a_blocked_report_rechecks_a_user_pause_before_commit() {
    use dim_goal::testing::{Stage, hold_stage};

    let env = Env::start().await;
    env.set("ship it").await;
    let timeline = env.timeline("main");
    let head = timeline.committed();
    let mut gate = hold_stage(env.session_id(), "main", Stage::Batch, head, Some(head));
    let report = env.tool("main", json!({"status":"blocked","summary":"need a key"}));
    let (result, pause) = tokio::join!(report, async {
        assert_eq!(gate.arrived().await, head);
        let pause = env.emit("main", paused("user"));
        env.dispatched("main", pause.sequence).await;
        gate.release();
        pause
    });
    assert_eq!(result.is_error, None);
    assert_eq!(timeline.committed(), pause.sequence);
    let read = env.goal("get", json!({})).await.unwrap();
    assert_eq!(
        read["goal"]["status"],
        json!({"kind":"paused","reason":"user"})
    );
    env.close().await;
}

#[tokio::test]
async fn a_new_owner_pauses_an_unclosed_goal_without_writing_or_replaying_work() {
    let env = Env::start_refusing().await;
    let mut seed = env.seed_new("unclosed").await;
    seed.append("main", state(Some("ship it"), json!({"kind":"active"})));
    let old = seed.append(
        "main",
        message(
            vec![raw(
                &texts::continuation("main", 4, None, 1, 1),
                None,
                false,
            )],
            InputMode::Queue,
        ),
    );
    seed.append("main", turn_end_with("old", "completed"));
    seed.finish().await;
    let before = env.reads().len();
    let env = env.restore_seeded("unclosed").await;
    let read = env.goal("get", json!({})).await.unwrap();
    assert_eq!(read["goal"]["objective"], "ship it");
    assert_eq!(
        read["goal"]["status"],
        json!({"kind":"paused","reason":"interrupted_reload"})
    );
    assert_eq!(states(&env).await.len(), 1);
    assert_eq!(env.settled("main").await.len(), 1);
    assert!(env.reads()[before..].iter().all(|query|!matches!(&query.select,dim_agent_runtime::QuerySelect::Fields {fields} if fields.iter().any(|field|field=="data.blocks"))));
    env.emit(
        "main",
        EventKind::InputConsumed(InputConsumedData {
            input_id: old.id.clone(),
        }),
    );
    env.turn_ids("main", &[]);
    assert_eq!(
        states(&env).await.len(),
        1,
        "late old events do not save recovery or restart execution"
    );
    env.goal("resume", json!({})).await.unwrap();
    let resume = env.wait_for("main", r#"op="resume""#).await;
    let end = env.turn("main", &[&resume]);
    let continuation = env
        .wait_for("main", r#"kind="continuation" count="1""#)
        .await;
    assert_eq!(
        continuation.text,
        texts::continuation("main", 1, None, 0, end.sequence)
    );
    assert_eq!(states(&env).await.len(), 2);
    env.close().await;
}

#[tokio::test]
async fn only_goal_business_changes_save_state() {
    let env = Env::start_refusing().await;
    let ordinary = env.emit("main", user("ordinary chat", InputMode::Queue));
    env.turn_ids("main", &[&ordinary.id]);
    assert!(states(&env).await.is_empty());
    let goal = env.set("ship it").await;
    let mut driver = goal;
    for count in 1..=2 {
        let end = env.turn("main", &[&driver]);
        driver = env
            .wait_for("main", &format!(r#"kind="continuation" count="{count}""#))
            .await;
        assert_eq!(
            driver.text,
            texts::continuation("main", count, None, count - 1, end.sequence)
        );
    }
    assert_eq!(states(&env).await.len(), 1);
    env.tool("main", json!({"status":"completed","summary":"done"}))
        .await;
    assert_eq!(
        env.goal("get", json!({})).await.unwrap()["goal"]["status"]["kind"],
        "completed"
    );
    let saved = states(&env).await;
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[0]["objective"], "ship it");
    assert_eq!(saved[1]["objective"], "ship it");
    assert_eq!(saved[1]["state"], json!({"kind":"completed","text":"done"}));
    assert!(env.all_events("main").await.iter().all(|event|!matches!(&event.kind,EventKind::Extension(data) if matches!(data.key(),"goal/recovered"|"goal/driving-node"|"goal/input-boundary"))));
    let queries = env.reads().len();
    env.goal("get", json!({})).await.unwrap();
    assert_eq!(env.reads().len(), queries);
    assert_eq!(states(&env).await.len(), 2);
    env.close().await;
}

#[tokio::test]
async fn graceful_unload_saves_one_pause_and_reload_preserves_it() {
    let env = Env::start_refusing().await;
    let set = env.set("ship it").await;
    let env = env.restore().await;
    let stopped = env.goal("get", json!({"run":set.sequence})).await.unwrap();
    assert_eq!(stopped["run"], json!({"status":"stopped","turnId":null}));
    let read = env.goal("get", json!({})).await.unwrap();
    assert_eq!(
        read["goal"]["status"],
        json!({"kind":"paused","reason":"interrupted_unload"})
    );
    let saved = states(&env).await;
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[1]["operation"], "pause");
    let env = env.restore().await;
    assert_eq!(states(&env).await.len(), 2);
    env.close().await;
}

#[tokio::test]
async fn finished_and_cleared_goals_load_without_new_facts() {
    for (name, objective, status, kind) in [
        (
            "paused",
            Some("ship it"),
            json!({"kind":"paused","text":"user"}),
            "paused",
        ),
        (
            "completed",
            Some("ship it"),
            json!({"kind":"completed","text":"done"}),
            "completed",
        ),
        (
            "blocked",
            Some("ship it"),
            json!({"kind":"blocked","text":"needs credentials"}),
            "blocked",
        ),
        ("clear", None, json!({"kind":"none"}), "none"),
    ] {
        let env = Env::start().await;
        let mut seed = env.seed_new(name).await;
        seed.append("main", state(objective, status));
        seed.finish().await;
        let env = env.restore_seeded(name).await;
        let read = env.goal("get", json!({})).await.unwrap();
        if kind == "none" {
            assert!(read["goal"].is_null());
        } else {
            assert_eq!(read["goal"]["status"]["kind"], kind);
        }
        assert_eq!(states(&env).await.len(), 1);
        assert!(env.settled("main").await.is_empty());
        env.close().await;
    }
}

#[tokio::test]
async fn an_invalid_latest_business_state_never_uses_an_older_one() {
    for case in ["schema", "objective", "field"] {
        let env = Env::start().await;
        let mut seed = env.seed_new(case).await;
        seed.append(
            "main",
            state(Some("valid older goal"), json!({"kind":"active"})),
        );
        let EventKind::Extension(valid) =
            state(Some("invalid latest goal"), json!({"kind":"active"}))
        else {
            unreachable!()
        };
        let mut invalid = valid.data().clone();
        match case {
            "schema" => invalid["schema"] = json!("goal-state/future"),
            "objective" => invalid["objective"] = json!(17),
            "field" => {
                invalid.as_object_mut().unwrap().remove("state");
            }
            _ => unreachable!(),
        };
        seed.append(
            "main",
            EventKind::Extension(ExtensionEvent::new("goal", "state", invalid).unwrap()),
        );
        seed.finish().await;
        let error = tokio::time::timeout(Duration::from_secs(15), env.restore_failure(case))
            .await
            .unwrap();
        assert!(error.to_string().contains("Goal"), "{case}: {error}");
        env.close().await;
    }
}

#[tokio::test]
async fn obsolete_execution_snapshots_do_not_override_the_business_state() {
    let env = Env::start().await;
    let mut seed = env.seed_new("obsolete").await;
    seed.append(
        "main",
        state(Some("ship it"), json!({"kind":"paused","text":"user"})),
    );
    for name in ["recovered", "driving-node", "input-boundary"] {
        seed.append(
            "main",
            EventKind::Extension(
                ExtensionEvent::new("goal", name, json!({"schema":"unknown obsolete cache"}))
                    .unwrap(),
            ),
        );
    }
    seed.finish().await;
    let env = env.restore_seeded("obsolete").await;
    assert_eq!(
        env.goal("get", json!({})).await.unwrap()["goal"]["status"],
        json!({"kind":"paused","reason":"user"})
    );
    assert_eq!(states(&env).await.len(), 1);
    env.close().await;
}

#[tokio::test]
async fn e2_an_inherited_check_skips_unrelated_inputs() {
    let env = Env::start_refusing().await;
    let mut seed = env.seed_new("load-inherited").await;
    let mut inputs = Vec::new();
    for index in 0..200 {
        inputs.push(seed.append("main", user(&format!("note {index}"), InputMode::Queue)));
    }
    let cut = inputs.last().unwrap().sequence;
    let create = seed.append(
        "main",
        dim_agent_types::EventKind::BranchCreate(BranchCreateData {
            replace: false,
            creation_key: None,
            at: BranchCreateAt::Sequence { sequence: cut },
            source: BranchSource::Host {
                operation_id: "test:child".into(),
            },
            branch: "child".into(),
            prompt: "child work".into(),
            title: None,
        }),
    );
    seed.append(
        "child",
        dim_agent_types::EventKind::BranchStart(dim_agent_types::BranchStartData {
            parent: Some("main".into()),
            create_event: Some(create.sequence),
        }),
    );
    seed.append(
        "child",
        message(vec![raw("line work", None, false)], InputMode::Queue),
    );
    seed.finish().await;

    let env = env.restore_seeded("load-inherited").await;
    let pages = 3;
    let scan_read = |read: &Read| {
        read.kinds == ["input/message".to_owned()]
            && read.direction == TimelineQueryDirection::Descending
            && read.branch == "main"
            && read.through == cut
    };
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if env.reads().iter().filter(|read| scan_read(read)).count() >= pages {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the inherited check finishes");
    let writes = env.settled("child").await;
    assert!(
        writes.is_empty(),
        "nothing is inherited, so the check writes nothing: {writes:?}"
    );

    let scan: Vec<Read> = env.reads().into_iter().filter(scan_read).collect();
    assert_eq!(
        scan.len(),
        pages,
        "unrelated inputs produce no rows to paginate: {scan:?}"
    );
    for read in &scan {
        assert_eq!(
            read.branch, "main",
            "the check reads the ancestor, never the branch it opens: {read:?}"
        );
        assert_eq!(read.limit, 64, "a page keeps 64 facts: {read:?}");
        assert_eq!(
            read.from, 1,
            "a descending page is bounded by its through: {read:?}"
        );
    }
    assert_eq!(
        scan[0].through, cut,
        "the check uses the fixed ancestor cut"
    );
    env.close().await;
}

#[tokio::test]
async fn e2_a_branch_without_a_goal_skips_the_full_fold() {
    let env = Env::start_refusing().await;
    let mut seed = env.seed_new("load-cheap").await;
    seed.append(
        "main",
        dim_agent_types::EventKind::BranchStart(dim_agent_types::BranchStartData {
            parent: None,
            create_event: None,
        }),
    );
    for index in 0..40 {
        seed.append("main", user(&format!("note {index}"), InputMode::Queue));
    }
    seed.finish().await;

    let before = env.reads().len();
    let env = env.restore_seeded("load-cheap").await;
    assert!(
        env.settled("main").await.is_empty(),
        "no goal, so nothing is written"
    );
    let reads = env.reads();
    let reads = &reads[before..];
    let full: Vec<&Read> = reads
        .iter()
        .filter(|read| matches!(read.select, dim_agent_runtime::QuerySelect::Events))
        .collect();
    assert!(full.is_empty(), "the full fold never runs: {full:?}");
    let scan: Vec<String> = ["input/message"]
        .iter()
        .map(|kind| (*kind).to_owned())
        .collect();
    let probes: Vec<&Read> = reads.iter().filter(|read| read.kinds == scan).collect();
    assert!(
        probes.is_empty(),
        "Goal does not probe input history: {reads:?}"
    );
    assert!(env.goal("get", json!({})).await.unwrap()["goal"].is_null());
    env.close().await;
}

#[tokio::test]
async fn e2_a_start_clear_with_old_key_retires_skips_the_full_fold() {
    let env = Env::start_refusing().await;
    let mut seed = env.seed_new("load-start-clear").await;
    seed.append(
        "main",
        dim_agent_types::EventKind::BranchStart(dim_agent_types::BranchStartData {
            parent: None,
            create_event: None,
        }),
    );
    let cleared = texts::start_clear("main", 1, (true, true));
    seed.append(
        "main",
        message(
            vec![
                raw(&cleared[0], Some("goal:state"), true),
                raw(&cleared[1], Some("goal:objective"), true),
                raw(&cleared[2], Some("goal:status"), true),
            ],
            InputMode::Append,
        ),
    );
    for index in 0..10 {
        seed.append("main", user(&format!("note {index}"), InputMode::Queue));
    }
    seed.finish().await;

    let before = env.reads().len();
    let env = env.restore_seeded("load-start-clear").await;
    assert_eq!(
        env.writes("main").await.len(),
        1,
        "the opening's clear is the only Goal input; the rebuild writes nothing"
    );
    let reads = env.reads();
    let reads = &reads[before..];
    let full: Vec<&Read> = reads
        .iter()
        .filter(|read| matches!(read.select, dim_agent_runtime::QuerySelect::Events))
        .collect();
    assert!(full.is_empty(), "the full fold never runs: {full:?}");
    let scan: Vec<String> = ["input/message"]
        .iter()
        .map(|kind| (*kind).to_owned())
        .collect();
    let probes: Vec<&Read> = reads.iter().filter(|read| read.kinds == scan).collect();
    assert!(
        probes.is_empty(),
        "old model blocks are not Goal state: {reads:?}"
    );
    assert!(env.goal("get", json!({})).await.unwrap()["goal"].is_null());
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e3_a_change_waits_for_the_branch_rebuild() {
    const SCAN: [&str; 2] = ["branch/start", "session/forked"];
    let env = Env::start_gated().await;
    let (entered, release) = env.gated().hold_read_other_than(&SCAN, Some("main"));
    let commands = env.probe.commands("main");
    let at = env.probe.timeline("main").sequence();
    let create = tokio::spawn(async move {
        commands
            .line_create(
                "main".to_owned(),
                at,
                BranchOptions {
                    prompt: "line work".into(),
                    source: BranchSource::Host {
                        operation_id: "r62-child".into(),
                    },
                    title: None,
                },
                dim_agent_capabilities::timeline_tree::never_cancelled(),
            )
            .await
    });
    let child = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let Some(create) = env.creates("main").await.last() {
                return create.branch.clone();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the parent holds its branch/create");
    tokio::time::timeout(Duration::from_secs(15), entered)
        .await
        .expect("the child's rebuild reached its scan")
        .expect("the gate signals");

    let tools = env.probe.tools();
    let declarations = tools.declarations();
    let root = <rutis::Ctx as rutis::host::CtxHost>::root().unwrap();
    let adoption = tools
        .adopt(&root, declarations.tools, declarations.sources)
        .expect("goal_update is adopted")
        .adoption;
    let call = |id: &str| dim_agent_types::ToolCall {
        id: id.to_owned(),
        name: "goal_update".to_owned(),
        input: serde_json::json!({"status": "blocked", "summary": "wait for the rebuild"})
            .as_object()
            .cloned()
            .expect("an object"),
    };
    let context = dim_agent_capabilities::host::ToolExecutionContext {
        turn_id: "r62-turn".to_owned(),
        request_id: "r62-request".to_owned(),
        branch_id: child.clone(),
        env_cwd: None,
    };
    let early = tools
        .run(
            dim_agent_capabilities::tool_registry::RunCall {
                adoption: adoption.clone(),
                call: call("r62-call"),
                caller: context.clone(),
            },
            dim_agent_capabilities::host::cancelled_on(&CancellationToken::new()),
        )
        .await
        .expect("the tool answers");
    let dim_agent_types::ToolContent::Text(text) = &early.content else {
        panic!("the change replies with text: {early:?}");
    };
    assert_eq!(
        text,
        &format!("unknown branch: {child}"),
        "an unpublished line is not a line the tool can name"
    );
    release.send(()).expect("the gate is armed");
    let opened = tokio::time::timeout(Duration::from_secs(15), create)
        .await
        .expect("the child opens")
        .expect("the create task");
    assert_eq!(opened.expect("the child branch"), child);
    let result = tools
        .run(
            dim_agent_capabilities::tool_registry::RunCall {
                adoption,
                call: call("r62-call-2"),
                caller: context,
            },
            dim_agent_capabilities::host::cancelled_on(&CancellationToken::new()),
        )
        .await
        .expect("the tool runs");
    let dim_agent_types::ToolContent::Text(text) = &result.content else {
        panic!("the change replies with text: {result:?}");
    };
    assert!(
        text.contains("goal_update recorded: blocked."),
        "the change ran once the branch was ready: {result:?}"
    );
    let trigger = env.wait_for(&child, r#"op="blocked""#).await;
    let record = env.wait_for(&child, r#"status="cleared""#).await;
    assert_eq!(
        record.text,
        texts::cleared(&child, &texts::trigger(&trigger)),
        "the record states the change applied to the complete fold"
    );
    env.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_published_line_answers_reloading_while_its_goal_part_rebuilds() {
    let env = Env::start_gated().await;
    let set = env.set("keep across reload").await;
    env.dispatched("main", set.sequence).await;
    let (entered, release) = env.gated().hold_query("goal/state");
    env.restart_goal().await;
    tokio::time::timeout(Duration::from_secs(15), entered)
        .await
        .expect("the rebuild reaches its state read")
        .expect("the gate signals");
    let part = env.branch_part("main");

    let reloading = env
        .tool(
            "main",
            json!({"status": "blocked", "summary": "after the reload"}),
        )
        .await;
    let dim_agent_types::ToolContent::Text(text) = &reloading.content else {
        panic!("the tool replies with text: {reloading:?}");
    };
    assert_eq!(
        text, "Goal is reloading",
        "a change during the rebuild answers reloading"
    );
    let edit = env
        .goal("edit", json!({"objective": "while reloading"}))
        .await
        .expect_err("a change during the rebuild is refused");
    assert_eq!(
        edit.data.as_ref().map(|data| data.app_error.as_str()),
        Some("service_reloading")
    );
    let read = env
        .goal("get", json!({}))
        .await
        .expect_err("a read during the rebuild is refused");
    assert_eq!(
        read.data.as_ref().map(|data| data.app_error.as_str()),
        Some("service_reloading")
    );

    release.send(()).expect("the gate is armed");
    dim_agent_runtime::active_rows(std::slice::from_ref(&part), &CancellationToken::new())
        .await
        .expect("the branch's next copy becomes active");

    let result = env
        .tool(
            "main",
            json!({"status": "blocked", "summary": "after the reload"}),
        )
        .await;
    let dim_agent_types::ToolContent::Text(text) = &result.content else {
        panic!("the tool replies with text: {result:?}");
    };
    assert_eq!(
        text, "goal_update recorded: blocked.",
        "the change runs after the rebuild"
    );
    let trigger = env.wait_for("main", r#"op="blocked""#).await;
    let record = env.wait_for("main", r#"status="blocked""#).await;
    assert_eq!(
        record.text,
        texts::reported(
            "main",
            "keep across reload",
            "blocked",
            "after the reload",
            &texts::trigger(&trigger)
        ),
        "the record states the change applied to the complete fold"
    );
    env.close().await;
}

#[tokio::test]
async fn old_goal_text_does_not_restore_a_target_or_write_a_migration() {
    let env = Env::start_refusing().await;
    let mut seed = env.seed_new("old-goal-only").await;
    let (objective, status) = texts::legacy_set_blocks("main", "old objective");
    seed.append(
        "main",
        message(
            vec![
                raw(&objective, Some("goal:objective"), false),
                raw(&status, Some("goal:status"), false),
            ],
            InputMode::Queue,
        ),
    );
    seed.append(
        "main",
        message(
            vec![raw(
                &texts::set_state("main", "old state text", &texts::Answer::After(1), false),
                Some("goal:state"),
                false,
            )],
            InputMode::Append,
        ),
    );
    seed.finish().await;
    let before = env.reads().len();
    let env = env.restore_seeded("old-goal-only").await;
    assert!(env.goal("get", json!({})).await.unwrap()["goal"].is_null());
    assert!(states(&env).await.is_empty());
    assert!(
        env.reads()[before..]
            .iter()
            .all(|read| read.kinds != ["input/message"])
    );
    env.goal("set", json!({"objective":"new objective"}))
        .await
        .unwrap();
    assert_eq!(
        env.goal("get", json!({})).await.unwrap()["goal"]["objective"],
        "new objective"
    );
    assert_eq!(states(&env).await.len(), 1);
    env.close().await;
}

#[tokio::test]
async fn run_reads_distinguish_queued_steered_replaced_and_cleared_goals() {
    let env = Env::start().await;
    let prior = env.turn_start("main", "prior");
    let queued = env.set("queued").await;
    let pause = env.goal("pause", json!({})).await.unwrap();
    let run = |sequence| env.goal("get", json!({"run": sequence}));
    assert_eq!(
        run(queued.sequence).await.unwrap()["run"],
        json!({"status":"stopped","turnId":null})
    );
    let resumed = env.goal("resume", json!({})).await.unwrap()["sequence"]
        .as_u64()
        .unwrap();
    let trigger = env.wait_for("main", r#"op="resume""#).await;
    assert_eq!(trigger.sequence, resumed);
    let mut pending = trigger.id;
    for text in ["edited", "steered"] {
        let pair = env
            .timeline("main")
            .append_batch(vec![
                user(text, InputMode::Steer).into(),
                EventKind::InputDeleted(dim_agent_types::InputDeletedData { input_id: pending })
                    .into(),
            ])
            .unwrap();
        pending = pair[0].id.clone();
    }
    env.consume("main", &pending);
    let edit = env
        .goal("edit", json!({"objective":"changed"}))
        .await
        .unwrap();
    assert_eq!(
        run(resumed).await.unwrap()["run"],
        json!({"status":"active"})
    );
    let replacement = env.goal("set", json!({"objective":"new"})).await.unwrap()["sequence"]
        .as_u64()
        .unwrap();
    let old = run(resumed).await.unwrap();
    for suffix in [".0", "e0"] {
        let number: serde_json::Value =
            serde_json::from_str(&format!("{resumed}{suffix}")).unwrap();
        assert_eq!(env.goal("get", json!({"run":number})).await.unwrap(), old);
    }
    let direct = env
        .scope()
        .line_call(dim_agent_runtime::LineCall::new(
            "main",
            "goalLine",
            "readRun",
            vec![resumed.into()],
        ))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(old, direct);
    let typed: dim_agent_types::GoalRunRead = serde_json::from_value(direct).unwrap();
    assert_eq!(serde_json::to_value(typed).unwrap(), old);
    assert_eq!(old["goal"]["objective"], "new");
    assert_eq!(old["run"], json!({"status":"stopped","turnId":"prior"}));
    env.end_turn("main", "prior", "completed");
    env.turn_start("main", "new");
    let new = env
        .all_events("main")
        .await
        .into_iter()
        .find(|e| e.sequence == replacement)
        .unwrap();
    env.consume("main", &new.id);
    let clear = env.goal("clear", json!({})).await.unwrap();
    let read = run(replacement).await.unwrap();
    assert_eq!(read["run"], json!({"status":"stopped","turnId":"new"}));
    assert_eq!(read["goal"], json!(null));
    assert_eq!(run(resumed).await.unwrap()["run"], old["run"]);
    for sequence in [
        prior.sequence,
        pause["sequence"].as_u64().unwrap(),
        edit["sequence"].as_u64().unwrap(),
        clear["sequence"].as_u64().unwrap(),
        9007199254740991,
    ] {
        assert_eq!(run(sequence).await.unwrap().get("run"), Some(&json!(null)));
    }
    for invalid in [
        json!(null),
        json!(0),
        json!(-1),
        json!(1.25),
        json!("1"),
        json!(9007199254740992u64),
    ] {
        let error = env.goal("pause", json!({"run":invalid})).await.unwrap_err();
        assert_eq!(error.data.unwrap().app_error, "invalid_params");
        let error = env.goal("get", json!({"run":invalid})).await.unwrap_err();
        assert_eq!(error.data.unwrap().app_error, "invalid_params");
    }
    let stored = env.stored("main").await;
    let stops = stored.iter().filter(|record| {
        matches!(&record.event.kind, EventKind::Extension(data) if data.key()=="goal/run")
    }).collect::<Vec<_>>();
    assert_eq!(stops.len(), 3);
    assert_eq!(stops[1].batch_end, replacement + 1);
    assert_eq!(stops[1].event.sequence, replacement - 2);
    env.close().await;
}

#[tokio::test]
async fn run_without_a_stop_record_is_unknown_after_reload_even_after_another_run() {
    for stopped in [true, false] {
        let env = Env::start().await;
        let mut seed = env.seed_new("legacy").await;
        let mut legacy = input_message(
            vec![raw(&texts::set("main", "legacy"), None, false)],
            InputMode::Queue,
        );
        legacy.submission_id = Some("goal:legacy".into());
        let earlier = seed.append("main", EventKind::InputMessage(legacy));
        let input = seed.append("main", user("old trigger", InputMode::Queue));
        seed.append("main", EventKind::Extension(ExtensionEvent::new("goal","state",json!({
            "schema":"goal-state/v1","operation":"set","objective":"old","state":{"kind":"active"},
            "judge":"model","input_id":input.id
        })).unwrap()));
        if stopped {
            seed.append("main", state(None, json!({"kind":"none"})));
        }
        seed.finish().await;
        let env = env.restore_seeded("legacy").await;
        let earlier = env
            .goal("get", json!({"run":earlier.sequence}))
            .await
            .unwrap();
        assert_eq!(earlier["run"], json!({"status":"unknown"}));
        let params = json!({"run": input.sequence});
        let read = env.goal("get", params.clone()).await.unwrap();
        assert_eq!(read["run"], json!({"status":"unknown"}));
        if !stopped {
            assert_eq!(read["goal"]["status"]["reason"], "interrupted_reload");
        }
        env.set("new").await;
        assert_eq!(env.goal("get", params).await.unwrap()["run"], read["run"]);
        env.close().await;
    }
}

#[tokio::test]
async fn run_stops_in_the_open_turn_before_it_ends() {
    for action in ["pause", "stop", "complete"] {
        let env = Env::start().await;
        let trigger = env.set("first").await;
        env.turn_start("main", "open");
        env.consume("main", &trigger.id);
        match action {
            "pause" => {
                env.goal("pause", json!({})).await.unwrap();
            }
            "stop" => {
                env.interrupt("main");
                env.wait_for("main", r#"reason="interrupted""#).await;
            }
            _ => {
                env.tool("main", json!({"status":"completed","summary":"done"}))
                    .await;
            }
        }
        let read = env
            .goal("get", json!({"run": trigger.sequence}))
            .await
            .unwrap();
        assert_eq!(
            read["run"],
            json!({"status":"stopped","turnId":"open"}),
            "{action}"
        );
        env.close().await;
    }
}

async fn check_stopping_turn(turn: Option<&str>, scenario: impl AsyncFnOnce(&Env) -> u64) {
    use dim_app_server::storage::{SqliteStorage, SqliteTimelineStore};
    let path = std::env::temp_dir().join(format!("goal-run-{}.sqlite", uuid::Uuid::new_v4()));
    let db = SqliteStorage::open(path.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    let env = Env::start_store(store.clone()).await;
    let session = env.session_id().to_owned();
    let sequence = scenario(&env).await;
    let params = json!({"run":sequence});
    let live = env.goal("get", params.clone()).await.unwrap();
    env.close().await;
    store.close().await.unwrap();
    db.close().await.unwrap();

    let db = SqliteStorage::open(path.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    let env = Env::start_store(store.clone())
        .await
        .restore_seeded(&session)
        .await;
    let restored = env.goal("get", params).await.unwrap();
    env.close().await;
    store.close().await.unwrap();
    db.close().await.unwrap();
    let _ = std::fs::remove_file(path);
    assert_eq!(restored["run"], live["run"]);
    assert_eq!(live["run"], json!({"status":"stopped","turnId":turn}));
}

#[tokio::test]
async fn run_queued_behind_another_goal_does_not_own_its_failure() {
    check_stopping_turn(None, async |env| {
        env.turn_start("main", "busy");
        let first = env.set("A").await;
        let second = env.goal("set", json!({"objective":"B"})).await.unwrap();
        env.end_turn("main", "busy", "completed");
        env.turn_start("main", "A");
        env.consume("main", &first.id);
        env.goal("pause", json!({})).await.unwrap();
        env.end_turn("main", "A", "failed");
        second["sequence"].as_u64().unwrap()
    })
    .await;
}

#[tokio::test]
async fn run_queued_during_an_interrupted_turn_does_not_own_it() {
    check_stopping_turn(None, async |env| {
        env.turn_start("main", "busy");
        let input = env.set("B").await;
        env.interrupt("main");
        env.end_turn("main", "busy", "cancelled");
        env.wait_for("main", r#"reason="interrupted""#).await;
        input.sequence
    })
    .await;
}

#[tokio::test]
async fn run_paused_during_another_clients_turn_keeps_its_success() {
    check_stopping_turn(Some("first"), async |env| {
        let first = env.set("A").await;
        env.turn_start("main", "first");
        env.consume("main", &first.id);
        let other = env.emit("main", user("other", InputMode::Queue));
        env.end_turn("main", "first", "completed");
        env.turn_start("main", "other");
        env.consume("main", &other.id);
        env.goal("pause", json!({})).await.unwrap();
        env.end_turn("main", "other", "failed");
        first.sequence
    })
    .await;
}

#[tokio::test]
async fn run_counts_a_background_wakeup_only_when_it_stops_the_goal() {
    for cause in ["failure", "completed", "interrupt", "pause"] {
        let expected = if cause == "pause" { "first" } else { "wakeup" };
        check_stopping_turn(Some(expected), async |env| {
            let first = env.set("A").await;
            env.turn_start("main", "first");
            env.consume("main", &first.id);
            env.exec_started("main", "first", "work");
            env.end_turn("main", "first", "completed");
            env.exec_ended("main", "work", "completed");
            let wake = env.write_message(
                "main",
                vec![raw(
                    "<dim-notification task=\"work\">background task finished</dim-notification>",
                    None,
                    false,
                )],
                InputMode::Queue,
            );
            env.turn_start("main", "wakeup");
            env.consume("main", &wake.id);
            match cause {
                "completed" => {
                    env.tool("main", json!({"status":"completed","summary":"done"}))
                        .await;
                    env.end_turn("main", "wakeup", "completed");
                }
                "failure" => {
                    env.end_turn("main", "wakeup", "failed");
                    env.wait_for("main", r#"reason="turn_failed""#).await;
                }
                "interrupt" => {
                    env.interrupt("main");
                    env.end_turn("main", "wakeup", "cancelled");
                    env.wait_for("main", r#"reason="interrupted""#).await;
                }
                _ => {
                    env.goal("pause", json!({})).await.unwrap();
                    env.end_turn("main", "wakeup", "failed");
                }
            }
            first.sequence
        })
        .await;
    }
}

#[tokio::test]
async fn run_queued_during_a_report_does_not_own_the_reporting_turn() {
    for status in ["completed", "blocked"] {
        check_stopping_turn(None, async |env| {
            let first = env.set("A").await;
            env.turn_start("main", "first");
            env.consume("main", &first.id);
            let second = env.goal("set", json!({"objective":"B"})).await.unwrap();
            env.tool("main", json!({"status":status,"summary":"report"}))
                .await;
            env.end_turn("main", "first", "completed");
            second["sequence"].as_u64().unwrap()
        })
        .await;
    }
}

async fn assert_inactive_pause(env: &Env, run: u64) {
    let head = env.timeline("main").committed();
    let error = env.goal("pause", json!({"run":run})).await.unwrap_err();
    assert_eq!(error.code, -32000);
    assert_eq!(error.data.unwrap().app_error, "goal_run_not_active");
    assert_eq!(env.timeline("main").committed(), head);
}

#[tokio::test]
async fn conditional_pause_only_writes_for_the_current_active_run() {
    let env = Env::start().await;
    let first = env.set("A").await.sequence;
    let edit = env
        .goal("edit", json!({"objective":"edited","run":null}))
        .await
        .unwrap();
    assert_inactive_pause(&env, edit["sequence"].as_u64().unwrap()).await;
    let number: serde_json::Value = serde_json::from_str(&format!("{first}e0")).unwrap();
    let paused = env.goal("pause", json!({"run":number})).await.unwrap();
    assert_eq!(
        paused,
        json!({"sequence":env.wait_for("main", r#"op="pause""#).await.sequence})
    );
    assert_inactive_pause(&env, first).await;
    let resumed = env.goal("resume", json!({"run":0})).await.unwrap()["sequence"]
        .as_u64()
        .unwrap();
    assert_inactive_pause(&env, first).await;
    env.goal("pause", json!({"run":resumed})).await.unwrap();
    let next = env.goal("set", json!({"objective":"B"})).await.unwrap()["sequence"]
        .as_u64()
        .unwrap();
    let last = env.goal("set", json!({"objective":"C"})).await.unwrap()["sequence"]
        .as_u64()
        .unwrap();
    assert_inactive_pause(&env, next).await;
    env.goal("clear", json!({})).await.unwrap();
    assert_inactive_pause(&env, last).await;
    for status in ["completed", "blocked"] {
        let start = env
            .goal("set", json!({"objective":"report"}))
            .await
            .unwrap()["sequence"]
            .as_u64()
            .unwrap();
        env.tool("main", json!({"status":status,"summary":"report"}))
            .await;
        assert_inactive_pause(&env, start).await;
    }
    env.goal("pause", json!({})).await.unwrap();
    env.close().await;
}

#[tokio::test]
async fn conditional_pause_rechecks_a_replacement_at_both_write_boundaries() {
    use dim_goal::testing::{Stage, hold_stage};
    for stage in [Stage::Change, Stage::Batch] {
        let env = Env::start().await;
        let a = env.set("A").await;
        let timeline = env.timeline("main");
        let head = timeline.committed();
        env.dispatched("main", head).await;
        let mut gate = hold_stage(env.session_id(), "main", stage, head, Some(head));
        let source = Env::start().await;
        let b = source.set("B").await;
        let mut batch = vec![
            EventKind::Extension(
                ExtensionEvent::new(
                    "goal",
                    "run",
                    json!({
                        "schema":"goal-run/v1","input_id":a.id,"turn_id":null
                    }),
                )
                .unwrap(),
            )
            .into(),
        ];
        batch.extend(
            source
                .stored("main")
                .await
                .into_iter()
                .filter(|item| item.batch_end == b.sequence + 1)
                .map(|item| {
                    dim_agent_types::EventDraft::new(item.event.kind.clone())
                        .with_id(item.event.id.clone())
                }),
        );
        source.close().await;
        let pause = env.goal("pause", json!({"run":a.sequence}));
        let (result, end) = tokio::join!(pause, async {
            assert_eq!(gate.arrived().await, head);
            let end = timeline
                .append_batch(batch)
                .unwrap()
                .last()
                .unwrap()
                .sequence;
            env.dispatched("main", end).await;
            gate.release();
            end
        });
        assert_eq!(
            result.unwrap_err().data.unwrap().app_error,
            "goal_run_not_active"
        );
        assert_eq!(timeline.committed(), end);
        let read = env.goal("get", json!({"run":end-1})).await.unwrap();
        assert_eq!(read["goal"]["objective"], "B");
        assert_eq!(read["run"]["status"], "active");
        env.close().await;
    }
}
