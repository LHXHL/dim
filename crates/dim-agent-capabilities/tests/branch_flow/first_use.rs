use super::*;

fn builtin(store: Arc<TestStore>) -> AgentBuilder {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    builder.timeline_store(TimelineStoreBinding::new(store));
    mock_hosts(&mut builder);
    defaults::install(&mut builder);
    builder
}

fn source() -> BranchSource {
    BranchSource::User {
        operation_id: "branch".into(),
    }
}

fn append(timeline: &Timeline, kind: EventKind) -> Arc<AgentEvent> {
    timeline.append(kind.into()).unwrap()
}

fn child(store: &Arc<TestStore>, parent: &Timeline, id: &str) -> Timeline {
    child_by(store, parent, id, source())
}

fn child_by(store: &Arc<TestStore>, parent: &Timeline, id: &str, source: BranchSource) -> Timeline {
    let create = append(
        parent,
        EventKind::BranchCreate(BranchCreateData {
            branch: id.into(),
            source,
            at: BranchCreateAt::Create {},
            prompt: id.into(),
            replace: false,
            title: None,
            creation_key: None,
        }),
    );
    let mut ancestors = parent.ancestors();
    ancestors.push((parent.branch_id(), create.sequence));
    let line = Timeline::new(
        Ctx::root().unwrap(),
        TimelineKey {
            session_id: "first-use".into(),
            branch_id: id.into(),
        },
        ancestors,
        store.clone(),
    );
    append(
        &line,
        EventKind::BranchStart(BranchStartData {
            parent: Some(parent.branch_id()),
            create_event: Some(create.sequence),
        }),
    );
    let first = append(
        &line,
        EventKind::InputMessage(InputMessageData::text(id, Some(InputMode::Queue))),
    );
    append(
        &line,
        EventKind::InputConsumed(InputConsumedData {
            input_id: first.id.clone(),
        }),
    );
    line
}

async fn fixture() -> (Arc<TestStore>, Timeline) {
    let store = Arc::new(TestStore::default());
    store
        .create_session("first-use", &SessionConfig::default())
        .await
        .unwrap();
    let root = Timeline::new(
        Ctx::root().unwrap(),
        TimelineKey {
            session_id: "first-use".into(),
            branch_id: "main".into(),
        },
        vec![],
        store.clone(),
    );
    append(
        &root,
        EventKind::BranchStart(BranchStartData {
            parent: None,
            create_event: None,
        }),
    );
    for id in ["idle-a", "idle-b"] {
        core::close_timeline(&child(&store, &root, id))
            .await
            .unwrap();
    }
    (store, root)
}

async fn reload(store: &Arc<TestStore>, root: Timeline) -> (MinimalHost, Session) {
    core::close_timeline(&root).await.unwrap();
    let agent = MinimalHost::start(&builtin(store.clone())).await.unwrap();
    let session = soon(agent.restore_session("first-use".into(), Default::default()))
        .await
        .unwrap();
    for id in ["idle-a", "idle-b"] {
        assert!(
            matches!(session.line(id), Err(AgentError::Reloading(_))),
            "{id} should be unstarted"
        );
    }
    (agent, session)
}

async fn nested() -> (Arc<TestStore>, MinimalHost, Session) {
    let (store, root) = fixture().await;
    let parent = child(&store, &root, "parent");
    let target = child(&store, &parent, "target");
    core::close_timeline(&child(&store, &target, "leaf"))
        .await
        .unwrap();
    core::close_timeline(&target).await.unwrap();
    core::close_timeline(&parent).await.unwrap();
    let (agent, session) = reload(&store, root).await;
    (store, agent, session)
}

#[tokio::test]
async fn shared_start() {
    for fail in [true, false] {
        let (store, agent, session) = nested().await;
        let tree = session.session_service::<TimelineTree>().unwrap();
        assert!(matches!(
            session.line("absent"),
            Err(AgentError::UnknownBranch(_))
        ));
        let (entered, release) = store.hold_read("target", BranchRead::Resume);
        let first = session.ensure_line("target");
        tokio::pin!(first);
        tokio::select! {
            _ = &mut first => panic!("start did not wait"),
            _ = soon(entered.notified()) => {}
        }
        assert!(!session.unload_if_idle().await.unwrap());
        assert!(session.pause_if_idle().is_none());
        let second = session.ensure_line("target");
        let switch = tree.set_default("target".into(), source());
        tokio::pin!(second, switch);
        assert!(futures_util::poll!(&mut second).is_pending());
        assert!(futures_util::poll!(&mut switch).is_pending());
        assert_eq!(tree.directory().default, "main");
        if fail {
            store.arm("target");
        }
        release.notify_one();
        let (first, second, switched) = soon(async { tokio::join!(first, second, switch) }).await;
        if fail {
            let error = first.err().unwrap().to_string();
            assert!(error.contains("injected"), "{error}");
            assert_eq!(error, second.err().unwrap().to_string());
            assert_eq!(error, switched.unwrap_err().to_string());
            assert_eq!(tree.directory().default, "main");
            assert_eq!(
                tree.line("target".into()).unwrap().state,
                BranchDirectoryState::Open
            );
            store.disarm();
            session.ensure_line("target").await.unwrap();
        } else {
            first.unwrap();
            second.unwrap();
            assert_eq!(switched.unwrap(), "target");
        }
        assert_eq!(
            local_events(&session, "target")
                .await
                .iter()
                .filter(|event| matches!(event.kind, EventKind::BranchResume(_)))
                .count(),
            1
        );
        assert!(matches!(
            session.line("parent"),
            Err(AgentError::Reloading(_))
        ));
        let parent = tree.line("parent".into()).unwrap();
        assert!(
            !tree
                .line_page("parent".into(), 0, 50, parent.head)
                .await
                .unwrap()
                .iter()
                .any(|e| matches!(e.kind, EventKind::BranchCreateFailed(_)))
        );
        agent.close().await.unwrap();
    }
}

#[tokio::test]
async fn start_against_end_or_close() {
    for close in [true, false] {
        let (store, agent, session) = nested().await;
        let (entered, release) = store.hold_read("target", BranchRead::Resume);
        let start = session.ensure_line("target");
        tokio::pin!(start);
        tokio::select! {
            _ = &mut start => panic!("start did not wait"),
            _ = soon(entered.notified()) => {}
        }
        if close {
            let closing = session.close();
            release.notify_one();
            let (result, closed) = soon(async { tokio::join!(start, closing) }).await;
            assert!(result.is_err());
            closed.unwrap();
            let restored = agent
                .restore_session("first-use".into(), Default::default())
                .await
                .unwrap();
            assert!(restored.ensure_line("target").await.is_ok());
        } else {
            let end = session.end_branch("target", source());
            tokio::pin!(end);
            assert!(futures_util::poll!(&mut end).is_pending());
            release.notify_one();
            let (started, ended) = soon(async { tokio::join!(start, end) }).await;
            started.unwrap();
            ended.unwrap();
            assert!(matches!(
                session.ensure_line("target").await,
                Err(AgentError::BranchEnded(_))
            ));
            assert!(session.ended_head("leaf").is_some());
        }
        agent.close().await.unwrap();
    }
}

#[tokio::test]
async fn read_then_message_an_unstarted_tool_branch() {
    let (store, root) = fixture().await;
    let target = child_by(
        &store,
        &root,
        "tool-line",
        BranchSource::Tool {
            turn_id: "turn".into(),
            request_id: "request".into(),
            call_id: "call".into(),
        },
    );
    core::close_timeline(&target).await.unwrap();
    let (agent, session) = reload(&store, root).await;
    let page = tool_call(
        &session,
        "main",
        r#"{"action":"read","branch":"tool-line"}"#,
    )
    .await;
    assert_eq!(page.is_error, None, "{:?}", page.content);
    assert!(session.line("tool-line").is_err());
    let sent = tool_call(
        &session,
        "main",
        r#"{"action":"message","to":"tool-line","content":"received"}"#,
    )
    .await;
    assert_eq!(sent.is_error, None, "{:?}", sent.content);
    assert!(session.line("tool-line").is_ok());
    assert!(session.line("idle-a").is_err());
    agent.close().await.unwrap();
}

#[tokio::test]
async fn end_resumes_the_parent_and_subtree() {
    let (_store, agent, session) = nested().await;
    let tree = session.session_service::<TimelineTree>().unwrap();
    let broadcast = Broadcast::listen(agent.root(), session.id());
    let before = tree.line("parent".into()).unwrap().head;
    soon(session.end_branch("target", source())).await.unwrap();
    for id in ["target", "leaf"] {
        let head = session.ended_head(id).unwrap();
        let events = tree.line_page(id.into(), 0, 30, head).await.unwrap();
        assert!(
            events
                .iter()
                .any(|e| matches!(e.kind, EventKind::BranchEnd(_)))
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e.kind, EventKind::BranchResume(_)))
        );
        assert!(matches!(
            session.ensure_line(id).await,
            Err(AgentError::BranchEnded(_))
        ));
    }
    let head = tree.line("parent".into()).unwrap().head;
    let events = tree
        .line_page("parent".into(), before, 30, head)
        .await
        .unwrap();
    assert!(
        events
            .iter()
            .any(|event| matches!(event.kind, EventKind::BranchEnded(_)))
    );
    assert!(session.line("parent").is_ok());
    session.close().await.unwrap();
    let records = soon(broadcast.ended()).await;
    let ends = records
        .iter()
        .flatten()
        .filter(|(_, event)| matches!(event.kind, EventKind::BranchEnd(_)))
        .count();
    let recorded = records
        .iter()
        .flatten()
        .filter(|(_, event)| matches!(event.kind, EventKind::BranchEnded(_)))
        .count();
    assert_eq!((ends, recorded), (2, 2));
    agent.close().await.unwrap();
}

#[tokio::test]
async fn descendant_write_failure_faults_the_session() {
    let (store, agent, session) = nested().await;
    store.seam.lock().unwrap().armed = Some(("leaf".into(), "branch/end".into()));
    let mut end = Box::pin(session.end_branch("target", source()));
    tokio::select! {
        result = &mut end => panic!("unexpected early end {result:?}"),
        _ = soon(store.wait_holding()) => {}
    }
    store.release_failed();
    assert!(soon(session.closed()).await.is_err());
    assert!(session.failure().is_some());
    let _ = agent.close().await;
}

#[tokio::test]
async fn close_during_descendant_end_keeps_the_final_message() {
    let (store, agent, session) = nested().await;
    session.ensure_line("target").await.unwrap();
    let tree = session.session_service::<TimelineTree>().unwrap();
    store.seam.lock().unwrap().armed = Some(("leaf".into(), "branch/end".into()));
    let mut end = Box::pin(tree.end("target".into(), source(), Some("report".into())));
    tokio::select! {
        result = &mut end => panic!("unexpected early end {result:?}"),
        _ = soon(store.wait_holding()) => {}
    }
    assert!(session.line("parent").is_ok());
    let closing = session.close();
    store.release();
    soon(closing).await.unwrap();
    let restored = soon(agent.restore_session("first-use".into(), Default::default()))
        .await
        .unwrap();
    assert!(restored.ended_head("target").is_some());
    let tree = restored.session_service::<TimelineTree>().unwrap();
    let head = tree.line("parent".into()).unwrap().head;
    let events = tree.line_page("parent".into(), 0, 100, head).await.unwrap();
    let deliveries = events.iter().filter(|e| matches!(&e.kind, EventKind::InputMessage(data) if data.submission_id.as_deref().is_some_and(|id| id.starts_with("branch-final:target:")))).count();
    assert_eq!(deliveries, 1);
    agent.close().await.unwrap();
}

#[tokio::test]
async fn custom_branch_parts_start_every_line() {
    let (store, root) = fixture().await;
    core::close_timeline(&root).await.unwrap();
    let probe = Arc::new(Probe::default());
    let mut builder = builtin(store);
    let check = probe.clone();
    builder.require_feature(
        Feature::new("test.host").branch("AutoReview", move |names| {
            Ok(Box::new(ProbePlugin::new(names, check.clone())?))
        }),
    );
    let agent = MinimalHost::start(&builder).await.unwrap();
    let session = agent
        .restore_session("first-use".into(), Default::default())
        .await
        .unwrap();
    assert_eq!(probe.child_builds.load(Ordering::SeqCst), 2);
    assert!(
        session
            .directory()
            .iter()
            .all(|entry| session.line(&entry.info.id).is_ok())
    );
    agent.close().await.unwrap();
}

async fn recover_case(name: &str, expected: &str) {
    let (store, root) = fixture().await;
    let line = child(&store, &root, name);
    let input = |mode| EventKind::InputMessage(InputMessageData::text("hello", Some(mode)));
    let kind = match name {
        "queue" => input(InputMode::Queue),
        "steer" => input(InputMode::Steer),
        "append" => input(InputMode::Append),
        "withdraw" | "queued-withdraw" => {
            let input = append(&line, input(InputMode::Queue));
            if name == "withdraw" {
                append(
                    &line,
                    EventKind::InputConsumed(InputConsumedData {
                        input_id: input.id.clone(),
                    }),
                );
            }
            EventKind::InputWithdraw(InputWithdrawData {
                input_id: input.id.clone(),
                reason: None,
                steer: None,
            })
        }
        "manual" => EventKind::ContextCompact(ContextCompactData {}),
        "compacting" => {
            let command = append(&line, EventKind::ContextCompact(ContextCompactData {}));
            EventKind::ContextCompactionStart(ContextCompactionStartData {
                turn_id: None,
                request_id: None,
                command: Some(command.sequence),
                through: command.sequence,
                trigger: CompactionTrigger::Manual,
                strategy: "mock".into(),
            })
        }
        "turn" => EventKind::TurnStart(TurnStartData {
            turn_id: "turn".into(),
        }),
        "model" => EventKind::ModelCall(ModelCallData {
            turn_id: "turn".into(),
            request_id: "request".into(),
            request: Arc::new(ModelRequest::new("mock", "echo", vec![])),
            configuration: None,
            prompt: None,
            failure_chain: None,
        }),
        "tool" => EventKind::ToolCall(ToolCallData {
            turn_id: "turn".into(),
            request_id: "request".into(),
            calls: vec![ToolCall {
                name: "echo".into(),
                id: "call".into(),
                input: Default::default(),
            }],
        }),
        "approval" => EventKind::ApprovalRequest(ApprovalRequestData {
            approval_id: "approval".into(),
            source: ApprovalSource::User {
                operation_id: "test".into(),
            },
            call: ApprovalCallData {
                name: "echo".into(),
                input: Default::default(),
            },
            reason: "approve".into(),
            env: None,
        }),
        "command" => EventKind::ExecStarted(ExecStartedData {
            turn_id: "turn".into(),
            request_id: "request".into(),
            call_id: "call".into(),
            task_id: "task".into(),
            description: "pending".into(),
            title: None,
            env: None,
            output_path: String::new(),
        }),
        "wake" => EventKind::ExecEnded(ExecEndedData {
            task_id: "task".into(),
            status: ExecStatus::Completed,
            result: ToolResult::text("finished"),
        }),
        "note" => {
            let note = append(
                &line,
                EventKind::InputMessage(InputMessageData {
                    blocks: vec![InputBlock::Raw {
                        text: r#"<dim-branch-line branch="note" default="true">"#.into(),
                        key: Some("branch:line".into()),
                        retire: false,
                    }],
                    mode: Some(InputMode::Append),
                    ..Default::default()
                }),
            );
            EventKind::InputApplied(InputAppliedData {
                input_id: note.id.clone(),
                mode: Some(InputMode::Append),
            })
        }
        "final" => {
            let child = child(&store, &line, "ended");
            append(
                &child,
                EventKind::BranchEnd(BranchEndData {
                    source: source(),
                    ancestor: None,
                    final_message: Some("report".into()),
                }),
            );
            core::close_timeline(&child).await.unwrap();
            EventKind::BranchResume(BranchResumeData {})
        }
        _ => unreachable!(),
    };
    let through = if name == "tool" {
        line.append(EventDraft::from(kind).with_parent_call_id("outer"))
            .unwrap()
            .sequence
    } else {
        append(&line, kind).sequence
    };
    core::close_timeline(&line).await.unwrap();
    core::close_timeline(&root).await.unwrap();
    let mut builder = builtin(store.clone());

    let agent = if matches!(name, "command" | "wake") {
        use dim_agent_capabilities::host_platform::{HostPlatform, testing::platform};
        use dim_agent_capabilities::workspace_tools::background::BackgroundExecPlugin;
        builder.require_feature(
            Feature::new("BackgroundExec")
                .timeline_recoverable_branches()
                .branch("BackgroundExec", |names| {
                    Ok(Box::new(BackgroundExecPlugin::new(names)?))
                }),
        );
        let platform = Arc::new(platform(std::env::temp_dir()));
        MinimalHost::start_with(&builder, move |root, _| {
            root.provide_as::<HostPlatform>(platform)?;
            Ok(())
        })
        .await
        .unwrap()
    } else {
        MinimalHost::start(&builder).await.unwrap()
    };
    let session = soon(agent.restore_session("first-use".into(), Default::default()))
        .await
        .unwrap();
    assert!(session.line(name).is_ok(), "{name} did not resume");
    soon(until_events(&session, name, |events| {
        events.iter().any(|e| {
            if e.sequence <= through || e.kind.key() != expected { return false }
            match (&e.kind, name) {
                (EventKind::InputMessage(data), "note") => data.blocks.iter().any(|block| {
                    matches!(block, InputBlock::Raw { text,.. } if text.contains(r#"default="false""#))
                }),
                (EventKind::InputMessage(_), "wake") => e.tags.iter().flatten()
                    .any(|tag| tag.starts_with("exec-wake-result:")),
                (EventKind::InputMessage(data), "final") => data.submission_id.as_ref()
                    .is_some_and(|id| id.starts_with("branch-final:")),
                (EventKind::InputApplied(data), "append") => events.iter()
                    .any(|event| event.sequence == through && event.id == data.input_id),
                _ => true,
            }
        })
    })).await;
    for id in ["idle-a", "idle-b"] {
        assert!(matches!(session.line(id), Err(AgentError::Reloading(_))));
    }
    agent.close().await.unwrap();
}

#[tokio::test]
async fn reload_host_child_starts_its_parent() {
    let (store, root) = fixture().await;
    let parent = child(&store, &root, "parent");
    let host = child_by(
        &store,
        &parent,
        "host",
        BranchSource::Host {
            operation_id: "evaluate".into(),
        },
    );
    core::close_timeline(&host).await.unwrap();
    core::close_timeline(&parent).await.unwrap();
    let (agent, session) = reload(&store, root).await;
    assert!(session.line("parent").is_ok());
    assert!(matches!(
        session.line("host"),
        Err(AgentError::Reloading(_))
    ));
    agent.close().await.unwrap();
}

#[tokio::test]
async fn reload_queue() {
    recover_case("queue", "turn/end").await;
}

#[tokio::test]
async fn reload_steer() {
    recover_case("steer", "turn/end").await;
}

#[tokio::test]
async fn reload_append() {
    recover_case("append", "input/applied").await;
}

#[tokio::test]
async fn reload_withdraw() {
    recover_case("withdraw", "branch/resume").await;
    recover_case("queued-withdraw", "input/deleted").await;
}

#[tokio::test]
async fn reload_manual() {
    recover_case("manual", "context/compaction").await;
}

#[tokio::test]
async fn reload_compacting() {
    recover_case("compacting", "context/compaction").await;
}

#[tokio::test]
async fn reload_turn() {
    recover_case("turn", "turn/end").await;
}

#[tokio::test]
async fn reload_model() {
    recover_case("model", "step/model-output-end").await;
}

#[tokio::test]
async fn reload_tool() {
    recover_case("tool", "step/tool-result").await;
}

#[tokio::test]
async fn reload_approval() {
    recover_case("approval", "approval/cancelled").await;
}

#[tokio::test]
async fn reload_command() {
    recover_case("command", "exec/ended").await;
}

#[tokio::test]
async fn reload_wake() {
    recover_case("wake", "input/message").await;
}

#[tokio::test]
async fn reload_note() {
    recover_case("note", "input/message").await;
}

#[tokio::test]
async fn reload_final() {
    recover_case("final", "input/message").await;
}

#[test]
fn pause_while_switching_default() {
    let (done, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (_, agent, session) = nested().await;
            session.ensure_line("target").await.unwrap();
            let tree = session.session_service::<TimelineTree>().unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let finished = stop.clone();
            let pause = std::thread::spawn(move || {
                while !finished.load(Ordering::Acquire) {
                    drop(session.pause_if_idle());
                    std::thread::yield_now();
                }
            });
            for _ in 0..100 {
                for id in ["target", "main"] {
                    let _ = tree.set_default(id.into(), source()).await;
                }
            }
            stop.store(true, Ordering::Release);
            pause.join().unwrap();
            let next = if tree.directory().default == "main" {
                "target"
            } else {
                "main"
            };
            tree.set_default(next.into(), source()).await.unwrap();
            agent.close().await.unwrap();
        });
        done.send(()).unwrap();
    });
    wait.recv_timeout(std::time::Duration::from_secs(20))
        .expect("pause and default switch deadlocked");
}

#[tokio::test]
async fn failed_leaf_start_leaves_subtree_open() {
    retry_subtree_end(false).await;
}

#[tokio::test]
async fn closing_during_leaf_start_leaves_subtree_open() {
    retry_subtree_end(true).await;
}

async fn retry_subtree_end(close: bool) {
    let (store, agent, session) = nested().await;
    let (entered, release) = store.hold_read("leaf", BranchRead::Resume);
    let end = session.end_branch("target", source());
    tokio::pin!(end);
    tokio::select! {
        result = &mut end => panic!("unexpected early end {result:?}"),
        _ = soon(entered.notified()) => {}
    }
    let result = if close {
        let closing = session.close();
        release.notify_one();
        let (result, _) = soon(async { tokio::join!(end, closing) }).await;
        result
    } else {
        store.arm("leaf");
        release.notify_one();
        let result = soon(end).await;
        store.disarm();
        let _ = soon(session.close()).await;
        result
    };
    let restored = soon(agent.restore_session("first-use".into(), Default::default()))
        .await
        .unwrap();
    let tree = restored.session_service::<TimelineTree>().unwrap();
    for id in ["target", "leaf"] {
        let entry = tree.line(id.into()).unwrap();
        assert_eq!(
            entry.state,
            BranchDirectoryState::Open,
            "{id}, end: {result:?}"
        );
        let events = tree.line_page(id.into(), 0, 100, entry.head).await.unwrap();
        assert!(
            !events
                .iter()
                .any(|event| matches!(event.kind, EventKind::BranchEnd(_)))
        );
    }
    assert!(result.is_err());
    soon(restored.end_branch("target", source())).await.unwrap();
    for id in ["target", "leaf"] {
        let head = restored.ended_head(id).unwrap();
        let events = tree.line_page(id.into(), 0, 100, head).await.unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event.kind, EventKind::BranchEnd(_)))
                .count(),
            1
        );
    }
    agent.close().await.unwrap();
}
