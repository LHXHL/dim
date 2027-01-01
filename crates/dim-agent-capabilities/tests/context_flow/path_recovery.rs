use super::*;
use dim_agent_capabilities::context::summary_strategy::SummaryStrategy;
use std::collections::BTreeSet;

fn read(paths: &[&str]) -> Message {
    let mut parts: Vec<_> = paths
        .iter()
        .enumerate()
        .map(|(n, path)| MessagePart::ToolUse {
            id: n.to_string(),
            name: "read".into(),
            input: [("path".into(), Value::from(*path))].into_iter().collect(),
            provider_metadata: None,
            start_time: None,
        })
        .collect();
    parts.push(MessagePart::Text {
        text: "x".repeat(5300),
        start_time: None,
        end_time: None,
        provider_metadata: None,
    });
    Message {
        role: Role::Assistant,
        content: MessageContent::Parts(parts),
        response_output: None,
    }
}

fn draft(paths: &str, withdrawn: &str) -> Reply {
    let body = COMPLETE.replace("## Key Paths\nNone.", paths);
    Summary(format!("{body}\n## Withdrawn\n{withdrawn}"))
}

async fn fold(
    old: &str,
    messages: Vec<Message>,
    writes: &[(usize, &str)],
    respond: impl Fn(usize, &str) -> Reply + Send + Sync + 'static,
) -> String {
    summarize_paths(path_input(old, messages, writes), respond).await
}

fn path_input(old: &str, messages: Vec<Message>, writes: &[(usize, &str)]) -> CompactionInput {
    CompactionInput {
        handover: None,
        replacement_limit: f64::INFINITY,
        cuts: vec![CompactionCut {
            entry: messages.len(),
            retain_from: "tail".into(),
            within_limit: true,
        }],
        history: messages
            .into_iter()
            .enumerate()
            .map(|(n, message)| HistoryEntry {
                operator: false,
                web_search: None,
                id: n.to_string(),
                input_id: None,
                message: Arc::new(message),
                tool_context: false,
                baseline: Arc::default(),
                event_id: n.to_string(),
                position: TimelinePosition {
                    branch_id: "main".into(),
                    sequence: n as u64 + 1,
                },
            })
            .collect(),
        checkpoint: Some(CompactionCheckpoint {
            retain_from: "0".into(),
            replacement: vec![summary_message(old), Message::text(Role::User, "pinned")].into(),
            context_baseline: Arc::default(),
            replacement_parts: Some(ReplacementParts {
                strategy: 1,
                digest: 0,
            }),
        }),
        request: Arc::new(ModelRequest::new("local", "test", vec![])),
        model: Arc::new(Context {
            window: 10_000.,
            output: 1_000.,
            ..Default::default()
        }),
        retain_limit: None,
        trigger: CompactionTrigger::Manual,
        estimated_input_tokens: 0.,
        baseline_source: BaselineSource::FullEstimate,
        baseline_prompt_tokens: None,
        delta_tokens: None,
        provider_budget: None,
        prior: None,
        tool_effects: writes
            .iter()
            .map(|&(i, path)| (i, ToolEffect::FileWritten { path: path.into() }))
            .collect(),
        summary_prompt: Arc::default(),
        replan_chunk_tokens: Arc::default(),
    }
}

async fn summarize_paths(
    input: CompactionInput,
    respond: impl Fn(usize, &str) -> Reply + Send + Sync + 'static,
) -> String {
    let provider = Provider {
        failures: Default::default(),
        rejected_sizes: Default::default(),
        requests: Default::default(),
        respond: Box::new(respond),
        waiting: Notify::new(),
    };
    let strategy = SummaryStrategy::new(
        Arc::new(ModelHost(Arc::new(provider))),
        Arc::new(ProviderConnectionResolver(Arc::new(Local))),
        Default::default(),
    );
    let result = strategy
        .compact(input, CancellationToken::new())
        .await
        .unwrap();
    let StrategyOutcome::Completed { replacement, .. } = result else {
        panic!("{result:?}")
    };
    let MessageContent::Text(text) = &replacement[0].content else {
        panic!()
    };
    text.clone()
}

#[tokio::test]
async fn later_chunks_do_not_restore_an_obsolete_path() {
    let text = fold(
        "## Key Paths\n- [P1] /work/legacy.rs",
        vec![
            read(&["/work/legacy.rs", "first.rs"]),
            Message::text(Role::User, "legacy.rs is obsolete"),
            Message::text(Role::ToolResult, ""),
            read(&["second.rs"]),
        ],
        &[(3, "written.rs")],
        |n, request| match n {
            0 => {
                assert!(piece(request).contains("obsolete"));
                draft("", "P1")
            }
            1 => {
                assert!(!piece(request).contains("legacy.rs"));
                draft("", "None.")
            }
            _ => panic!("unexpected call"),
        },
    )
    .await;
    assert!(!text.contains("legacy.rs"), "{text}");
    for path in ["first.rs", "second.rs", "written.rs"] {
        assert_eq!(text.matches(path).count(), 1, "{text}");
    }
}

#[tokio::test]
async fn a_recovered_id_can_be_withdrawn_then_read_again() {
    let text = fold(
        COMPLETE,
        vec![read(&["a.rs"]), read(&["b.rs"]), read(&["a.rs"])],
        &[],
        |n, request| {
            let earlier = request.split_once("<transcript>").unwrap().0;
            match n {
                0 => draft("", "None."),
                1 => {
                    assert!(earlier.contains("[P1] a.rs"), "{earlier}");
                    draft("", "P1")
                }
                2 => {
                    assert!(
                        !earlier.contains("a.rs") && earlier.contains("b.rs"),
                        "{earlier}"
                    );
                    draft("", "None.")
                }
                _ => panic!("unexpected call"),
            }
        },
    )
    .await;
    assert_eq!(text.matches("a.rs").count(), 1, "{text}");
    assert_eq!(text.matches("b.rs").count(), 1, "{text}");
}

#[tokio::test]
async fn explicit_paths_exclude_unlisted_reads_and_writes_from_later_recovery() {
    let text = fold(
        COMPLETE,
        vec![
            read(&["skip.rs"]),
            Message::text(Role::ToolResult, ""),
            read(&["new.rs"]),
        ],
        &[(1, "ignored.rs"), (2, "saved.rs")],
        |n, _| match n {
            0 => draft("## Key Paths\n- selected.rs", "None."),
            1 => draft("", "None."),
            _ => panic!("unexpected call"),
        },
    )
    .await;
    assert!(
        !text.contains("skip.rs") && !text.contains("ignored.rs"),
        "{text}"
    );
    for path in ["selected.rs", "saved.rs", "new.rs"] {
        assert!(text.contains(path), "{text}");
    }
}

#[tokio::test]
async fn retries_and_splits_recover_each_record_only_at_its_start() {
    let text = fold(
        COMPLETE,
        vec![read(&["kept.rs"]), read(&["skip.rs"])],
        &[],
        |n, request| match n {
            0 => Reject(ServerError),
            1 => draft("", "None."),
            2 => CutOff,
            3 => {
                assert!(piece(request).contains("skip.rs"));
                draft("## Key Paths\nNone.", "None.")
            }
            4 => {
                assert!(!piece(request).contains("skip.rs"));
                draft("", "None.")
            }
            _ => panic!("unexpected call"),
        },
    )
    .await;
    assert_eq!(text.matches("kept.rs").count(), 1, "{text}");
    assert!(!text.contains("skip.rs"), "{text}");
}

#[tokio::test]
async fn recovery_matches_the_withdrawn_path_before_its_description() {
    for (old, keep) in [
        ("src/a.rs: old parser", false),
        ("`src/a.rs` — old parser", false),
        ("src/a.rs.bak", true),
    ] {
        let text = fold(
            &format!("## Key Paths\n- [P1] {old}"),
            vec![read(&["src/a.rs"])],
            &[],
            |_, _| draft("", "P1"),
        )
        .await;
        assert_eq!(text.contains("src/a.rs"), keep, "{text}");
    }
}

#[tokio::test]
async fn generated_chunks_recover_only_local_evidence() {
    const PATHS: [&str; 6] = ["a.rs", "b.rs", "c.rs", "d.rs", "e.rs", "f.rs"];
    let mut seed = 0x773e_1b41u32;
    let mut choose = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    let subset = |mask: u32| {
        PATHS
            .into_iter()
            .enumerate()
            .filter_map(|(n, path)| (mask & (1 << n) != 0).then_some(path))
            .collect::<BTreeSet<_>>()
    };
    let check = |text: &str, expected: &BTreeSet<&str>| {
        let actual: Vec<_> = text
            .lines()
            .filter_map(|line| {
                line.strip_prefix("- [P")?
                    .split_once("] ")
                    .map(|(_, path)| path)
            })
            .collect();
        assert_eq!(actual.len(), expected.len(), "{expected:?}\n{text}");
        assert_eq!(
            &actual.into_iter().collect::<BTreeSet<_>>(),
            expected,
            "{text}"
        );
    };
    for _ in 0..64 {
        let mut history = Vec::new();
        let mut steps = Vec::new();
        let mut active = BTreeSet::new();
        for _ in 0..5 {
            let reads = subset(choose() | 1);
            let removed = subset(choose() & !1);
            let removed: BTreeSet<_> = active.intersection(&removed).copied().collect();
            let mut supplied = String::new();
            let mut next = &active - &removed;
            if choose() & 1 == 0 {
                supplied.push_str("## Key Paths");
                for path in subset(choose() | 1) {
                    supplied.push_str(&format!("\n- {path}"));
                    next.insert(path);
                }
            } else {
                next.extend(&reads - &removed);
            }
            history.push(read(&reads.into_iter().collect::<Vec<_>>()));
            steps.push((active, supplied, removed));
            active = next;
        }
        let text = fold(COMPLETE, history, &[], move |n, request| {
            let (prior, supplied, removed) = &steps[n];
            let earlier = request.split_once("<transcript>").unwrap().0;
            check(earlier, prior);
            let ids = earlier
                .lines()
                .filter_map(|line| {
                    let (id, path) = line.strip_prefix("- [")?.split_once("] ")?;
                    removed.contains(path).then_some(id)
                })
                .collect::<Vec<_>>();
            assert_eq!(ids.len(), removed.len());
            draft(supplied, &ids.join(", "))
        })
        .await;
        check(&text, &active);
    }
}

#[tokio::test]
async fn rejected_requests_do_not_advance_the_path_range() {
    let text = fold(
        COMPLETE,
        vec![read(&["first.rs"]), read(&["second.rs"])],
        &[],
        |n, request| {
            if n == 0 {
                assert!(piece(request).contains("first.rs"));
                return Reject(ContextTooLong);
            }
            if piece(request).contains("first.rs") {
                draft("## Key Paths\n- chosen.rs", "None.")
            } else {
                draft("", "None.")
            }
        },
    )
    .await;
    assert!(!text.contains("first.rs"), "{text}");
    for path in ["chosen.rs", "second.rs"] {
        assert_eq!(text.matches(path).count(), 1, "{text}");
    }
}

#[tokio::test]
async fn a_repair_still_compares_the_complete_withdrawn_entry() {
    let text = fold(
        "## Key Paths\n- [P1] src/a.rs: old parser",
        vec![read(&[])],
        &[],
        |n, _| match n {
            0 => draft("", "P1"),
            1 => Summary("## Key Paths\n- src/a.rs".into()),
            _ => panic!("unexpected repair"),
        },
    )
    .await;
    assert!(text.contains("[P2] src/a.rs"), "{text}");
}

fn history_across_cut() -> CompactionInput {
    let mut input = path_input(
        "## Key Paths\n- [P1] obsolete.rs",
        vec![
            read(&["obsolete.rs", "first.rs"]),
            read(&["second.rs"]),
            read(&["retained.rs"]),
            Message::text(Role::User, "retained question"),
        ],
        &[
            (1, "first-write.rs"),
            (2, "second-write.rs"),
            (3, "retained-write.rs"),
        ],
    );
    input.cuts[0].entry = 2;
    input.cuts[0].retain_from = "2".into();
    input
}

fn handover_across_cut() -> CompactionInput {
    let mut input = history_across_cut();
    input.model = Arc::new(Context {
        window: 32_000.,
        output: 1_000.,
        ..Default::default()
    });
    let request = Arc::make_mut(&mut input.request);
    request.messages = input
        .checkpoint
        .as_ref()
        .unwrap()
        .replacement
        .iter()
        .cloned()
        .map(Arc::new)
        .collect();
    request
        .messages
        .extend(input.history.iter().map(|entry| entry.message.clone()));
    input.handover = Some((input.request.clone(), input.request.messages.len()));
    input
}

fn check_recovered_paths(text: &str) {
    assert!(
        !text.contains("retained") && !text.contains("obsolete.rs"),
        "{text}"
    );
    for path in ["first.rs", "first-write.rs", "second.rs", "second-write.rs"] {
        assert_eq!(text.matches(path).count(), 1, "{text}");
    }
}

fn summarize_chunk(n: usize, request: &str) -> Reply {
    let body = piece(request);
    match n {
        0 => {
            assert!(
                body.contains("pinned") && body.contains("first.rs"),
                "{body}"
            );
            assert!(!body.contains("second.rs"));
            draft("", "P1")
        }
        1 => {
            let earlier = request.split_once("<transcript>").unwrap().0;
            assert!(
                earlier.contains("first.rs") && earlier.contains("first-write.rs"),
                "{earlier}"
            );
            assert!(
                !earlier.contains("second") && !earlier.contains("obsolete.rs"),
                "{earlier}"
            );
            assert!(
                body.contains("second.rs") && !body.contains("first.rs"),
                "{body}"
            );
            draft("", "None.")
        }
        _ => panic!("unexpected chunk"),
    }
}

#[tokio::test]
async fn chunks_exclude_pinned_offsets_previous_reads_and_retained_entries() {
    let text = summarize_paths(history_across_cut(), summarize_chunk).await;
    check_recovered_paths(&text);
}

#[tokio::test]
async fn handover_sees_retained_messages_but_recovers_paths_only_before_the_cut() {
    let text = summarize_paths(handover_across_cut(), |n, request| {
        assert_eq!(n, 0);
        assert!(request.contains("retained question") && request.contains("## Withdrawn"));
        draft("", "P1")
    })
    .await;
    check_recovered_paths(&text);
}

#[tokio::test]
async fn rejected_handover_restarts_path_recovery_with_the_first_chunk() {
    let text = summarize_paths(handover_across_cut(), |n, request| match n {
        0 => {
            assert!(request.contains("retained question"));
            Reject(InvalidRequest)
        }
        1 => {
            let body = piece(request);
            assert!(body.contains("first.rs") && body.contains("second.rs"));
            assert!(!body.contains("retained.rs"));
            CutOff
        }
        _ => summarize_chunk(n - 2, request),
    })
    .await;
    check_recovered_paths(&text);
}
