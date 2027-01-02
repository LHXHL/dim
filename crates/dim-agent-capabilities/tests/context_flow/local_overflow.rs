use super::super::overflow::{context_too_long, window_error};
use super::*;

struct Read(Vec<usize>);
impl ToolDriver for Read {
    fn definitions(&self) -> Vec<ToolDefinition> {
        MockTools.definitions()
    }
    fn execute(
        &self,
        call: ToolCall,
        _: ToolExecutionContext,
        _: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        let index: usize = call.id.strip_prefix("read-").unwrap().parse().unwrap();
        let text = call.id.clone() + &"x".repeat(self.0[index] - call.id.len());
        Box::pin(async move { Ok(ToolResult::text(text)) })
    }
}

#[derive(Clone, Copy, Debug)]
enum Fault {
    Rejected,
    Full,
}

#[derive(Default)]
struct Chain {
    calls: AtomicUsize,
    batches: AtomicUsize,
    count: usize,
    faults: &'static [(usize, Fault)],
    argument: usize,
    summaries: AtomicUsize,
    offline_first: bool,
    fail: usize,
    padding: usize,
}

impl ModelDriver for Chain {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        if super::super::overflow::summarizer(&request) {
            let index = self.summaries.fetch_add(1, Ordering::SeqCst);
            if index == 0 && self.offline_first {
                return Box::pin(async {
                    Err(HostError::classified(
                        HostErrorKind::NoAvailableModel,
                        "offline",
                    ))
                });
            }
            if index < self.fail {
                return Box::pin(async { Err(HostError::failed("invalid summary")) });
            }
            let summary = if index == 0 {
                format!("{COMPLETE}{}", "s".repeat(self.padding))
            } else {
                COMPLETE.into()
            };
            return Box::pin(
                async move { Ok(super::super::overflow::stream(&summary, reply_usage())) },
            );
        }
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        assert!(n <= self.count + 1, "unexpected additional attempt {n}");
        if let Some((_, fault)) = self.faults.iter().find(|(i, _)| *i == n) {
            return match fault {
                Fault::Rejected => Box::pin(async { Err(context_too_long()) }),
                Fault::Full => Box::pin(async {
                    Ok(Box::pin(futures_util::stream::iter([
                        Ok(ModelChunk::MessageStart {
                            message_id: "draft".into(),
                        }),
                        Ok(ModelChunk::Text("draft".into())),
                        Err(window_error()),
                    ])) as ModelStream)
                }),
            };
        }
        let index = self.batches.fetch_add(1, Ordering::SeqCst);
        let id = format!("read-{index}");
        let mut chunks = vec![Ok(ModelChunk::MessageStart {
            message_id: id.clone(),
        })];
        if index < self.count {
            chunks.push(Ok(ModelChunk::ToolStart {
                id: id.clone(),
                name: "echo".into(),
            }));
            chunks.push(Ok(ModelChunk::ToolUse(ToolCall {
                id: id.clone(),
                name: "echo".into(),
                input: JsonObject::from_iter([("text".into(), "x".repeat(self.argument).into())]),
            })));
        } else {
            chunks.push(Ok(ModelChunk::Text("done".into())));
        }
        chunks.push(Ok(ModelChunk::MessageStop {
            message_id: id,
            reason: if index < self.count {
                ModelStopReason::ToolUse
            } else {
                ModelStopReason::EndTurn
            },
        }));
        Box::pin(async move { Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream) })
    }
}

async fn run(count: usize, bytes: usize, faults: &'static [(usize, Fault)]) -> Vec<usize> {
    let driver = Arc::new(Chain {
        count,
        faults,
        argument: 4,
        ..Default::default()
    });
    let events = driver
        .turns(
            Input::Read {
                window: 272_000,
                sizes: &vec![bytes; count],
            },
            &["read"],
        )
        .await;
    let mut batches = 0;
    let mut unread = None;
    let mut local = Vec::new();
    let mut retries = 0;
    let mut retry_id = None;
    let mut starts = 0;
    let mut ended = false;
    for event in events {
        match &event.kind {
            EventKind::ToolResult(data) => {
                batches += 1;
                unread = Some(data.results[0].clone());
            }
            EventKind::ContextPrepare(data) if data.recovery.is_some() => {
                retries += 1;
                retry_id = Some(data.request_id.clone());
            }
            EventKind::ContextCompactionStart(start) => {
                starts += 1;
                if start.trigger == CompactionTrigger::ProviderOutputBudgetExhausted
                    && start.request_id.is_some()
                    && start.request_id != retry_id
                {
                    local.push(batches);
                }
            }
            EventKind::ModelCall(call) => {
                if let Some(batch) = unread.take() {
                    let found = has_result(&call.request, &batch);
                    assert_eq!(found, bytes / 4 <= 254_976, "batch {batches} {faults:?}");
                }
            }
            EventKind::TurnEnd(end) => {
                ended = true;
                if faults.len() == 2 {
                    assert!(
                        matches!(&end.outcome,TurnOutcome::Failed{error} if error.contains("longer than the model accepts")),
                        "{:?}",
                        end.outcome
                    );
                } else {
                    assert!(
                        matches!(&end.outcome, TurnOutcome::Completed { .. }),
                        "{:?}: {local:?} {faults:?}",
                        end.outcome
                    );
                }
            }
            _ => {}
        }
    }
    assert!(ended);
    assert!(starts <= batches + 1 + usize::from(!faults.is_empty()));
    assert_eq!(starts, local.len() + usize::from(!faults.is_empty()));
    assert_eq!(
        retries,
        usize::from(matches!(faults.first(), Some((_, Fault::Rejected))))
    );
    assert_eq!(
        driver.calls.load(Ordering::SeqCst),
        count + 1 + usize::from(!faults.is_empty())
    );
    assert_eq!(batches, count);
    assert!(driver.summaries.load(Ordering::SeqCst) <= starts * 10);
    local
}

#[tokio::test]
async fn repeated_preflight_keeps_each_unread_batch_that_fits() {
    assert_eq!(run(15, 128_000, &[]).await, [8, 15]);
    assert_eq!(run(3, 380_000, &[]).await, [3]);
    assert_eq!(run(1, 1_040_000, &[]).await, [1]);
}

#[tokio::test]
async fn repeated_preflight_leaves_one_rejection_retry() {
    use Fault::*;
    assert_eq!(run(15, 128_000, &[(15, Rejected)]).await, [8, 15]);
    assert_eq!(
        run(15, 128_000, &[(15, Rejected), (16, Rejected)]).await,
        [8, 15]
    );
}

#[tokio::test]
async fn rejected_and_full_replies_share_one_retry_but_allow_later_preflight() {
    use Fault::*;
    for faults in [
        &[(3, Rejected)][..],
        &[(3, Full)][..],
        &[(3, Full), (16, Rejected)][..],
    ] {
        assert!(!run(15, 128_000, faults).await.is_empty());
    }
}

fn has_result(request: &ModelRequest, batch: &ToolCallResult) -> bool {
    request.messages.iter().any(|message| {
        let MessageContent::Parts(parts) = &message.content else {
            return false;
        };
        parts.iter().any(|part| {
            matches!(part,
                MessagePart::ToolResult {tool_use_id,content,..}
                if tool_use_id == &batch.call_id && content == &batch.result.content
            )
        })
    })
}

#[derive(Debug)]
struct Trace {
    delivered: Vec<bool>,
    summaries: usize,
    strategies: Vec<String>,
    stopped: bool,
}

enum Input<'a> {
    Read {
        window: u64,
        sizes: &'a [usize],
    },
    Echo {
        system: usize,
        bytes: usize,
        count: usize,
    },
}

impl Chain {
    async fn turns(self: &Arc<Self>, input: Input<'_>, prompts: &[&str]) -> Vec<Arc<AgentEvent>> {
        let (agent, session) = match input {
            Input::Echo { system, .. } => {
                super::super::overflow::echo_with_system(self.clone(), system).await
            }
            Input::Read { window, sizes } => {
                product_session_on(
                    ProductContextModel,
                    window,
                    Arc::new(Read(sizes.to_vec())),
                    self.clone(),
                    if window == 32_000 { 8_000 } else { 128_000 },
                    Default::default(),
                    SessionConfig {
                        tools: Some(vec!["echo".into()]),
                        ..Default::default()
                    },
                    None,
                    Arc::new(Local),
                    None,
                    None,
                )
                .await
            }
        };
        for prompt in prompts {
            session
                .submit((*prompt).into(), InputMode::Queue, "main")
                .await
                .unwrap();
            tokio::time::timeout(FLOW_GUARD, session.idle("main"))
                .await
                .unwrap()
                .unwrap();
        }
        let events = chain_events(&session, "main", ..).await.unwrap();
        agent.close().await.unwrap();
        events
    }
}

async fn preflight(input: Input<'_>, fail: usize, padding: usize) -> Trace {
    let (count, argument) = match input {
        Input::Read { sizes, .. } => (sizes.len(), 4),
        Input::Echo { count, bytes, .. } => (count, bytes),
    };
    let driver = Arc::new(Chain {
        count,
        argument,
        fail,
        padding,
        ..Default::default()
    });
    let events = driver.turns(input, &["read"]).await;
    let mut batch = None;
    let mut trace = Trace {
        delivered: vec![],
        summaries: driver.summaries.load(Ordering::SeqCst),
        strategies: vec![],
        stopped: false,
    };
    for event in &events {
        match &event.kind {
            EventKind::ToolResult(data) => batch = Some(&data.results[0]),
            EventKind::ContextCompaction(data) => {
                if let ContextCompactionResult::Completed { strategy, .. } = &data.outcome {
                    trace.strategies.push(strategy.clone())
                }
            }
            EventKind::ModelCall(call) => {
                if let Some(result) = batch.take() {
                    trace.delivered.push(has_result(&call.request, result))
                }
            }
            EventKind::TurnEnd(end) => match &end.outcome {
                TurnOutcome::Completed { .. } => {}
                TurnOutcome::Failed { error } => {
                    assert!(
                        error.contains("The input still exceeds the context window."),
                        "{error} {trace:?}"
                    );
                    trace.stopped = true;
                }
                outcome => panic!("{outcome:?}"),
            },
            _ => {}
        }
    }
    trace
}

#[tokio::test]
async fn a_short_summary_preserves_a_large_unread_batch() {
    let trace = preflight(
        Input::Read {
            window: 272_000,
            sizes: &[160_000, 944_000],
        },
        0,
        0,
    )
    .await;
    assert_eq!(trace.delivered, [true, true], "{trace:?}");
    assert_eq!(trace.summaries, 1);
}

#[tokio::test]
async fn a_short_summary_preserves_an_unread_batch_beside_a_large_prompt() {
    let trace = preflight(
        Input::Echo {
            system: 90_000,
            bytes: 1480,
            count: 2,
        },
        0,
        0,
    )
    .await;
    assert_eq!(trace.delivered, [true, true], "{trace:?}");
    assert_eq!(trace.summaries, 1);
}

#[tokio::test]
async fn a_larger_actual_summary_can_require_a_second_cut() {
    let trace = preflight(
        Input::Echo {
            system: 90_000,
            bytes: 1480,
            count: 2,
        },
        0,
        2400,
    )
    .await;
    assert_eq!(trace.delivered, [true, false], "{trace:?}");
    assert_eq!(trace.summaries, 2, "{trace:?}");
    assert_eq!(trace.strategies, ["summary"]);
}

#[tokio::test]
async fn fallback_stops_after_losing_two_batches_even_with_a_small_step_between() {
    for (input, delivered) in [
        (
            Input::Read {
                window: 32_000,
                sizes: &[96_000; 3],
            },
            &[false][..],
        ),
        (
            Input::Echo {
                system: 93_960,
                bytes: 900,
                count: 3,
            },
            &[false],
        ),
        (
            Input::Read {
                window: 32_000,
                sizes: &[96_000, 64, 96_000],
            },
            &[false, true],
        ),
    ] {
        let trace = preflight(input, usize::MAX, 0).await;
        assert!(trace.stopped, "{trace:?}");
        assert_eq!(trace.summaries, 2);
        assert_eq!(trace.strategies, ["fallback"]);
        assert_eq!(trace.delivered, delivered);
    }
}

#[tokio::test]
async fn fallback_can_continue_with_a_summary_or_a_retained_batch() {
    let trace = preflight(
        Input::Read {
            window: 32_000,
            sizes: &[96_000; 2],
        },
        1,
        0,
    )
    .await;
    assert!(!trace.stopped, "{trace:?}");
    assert_eq!(trace.strategies, ["fallback", "summary"]);
    let trace = preflight(
        Input::Echo {
            system: 93_960,
            bytes: 640,
            count: 5,
        },
        usize::MAX,
        0,
    )
    .await;
    assert_eq!(trace.delivered, [true; 5], "{trace:?}");
    assert!(trace.summaries >= 2);
    assert!(!trace.stopped);
}

async fn continue_after_failure(offline_first: bool) {
    let driver = Arc::new(Chain {
        count: 5,
        argument: 4,
        fail: usize::MAX,
        offline_first,
        ..Default::default()
    });
    let events = driver
        .turns(
            Input::Read {
                window: 32_000,
                sizes: &[96_000; 5],
            },
            &["read", "continue"],
        )
        .await;
    let mut reads = 0;
    let mut fallbacks = 0;
    let mut turns = Vec::new();
    for event in events {
        match &event.kind {
            EventKind::ToolResult(data) => reads += data.results.len(),
            EventKind::ContextCompaction(data) => match &data.outcome {
                ContextCompactionResult::Completed { strategy, .. } => {
                    assert_eq!(strategy, "fallback");
                    fallbacks += 1;
                }
                ContextCompactionResult::Failed { .. } => {}
                other => panic!("{other:?}"),
            },
            EventKind::TurnEnd(data) => {
                let TurnOutcome::Failed { error } = &data.outcome else {
                    panic!("{:?}", data.outcome)
                };
                let expected = if offline_first && turns.is_empty() {
                    "offline"
                } else {
                    "The input still exceeds the context window."
                };
                assert!(error.contains(expected), "{error}");
                turns.push((reads, fallbacks));
                reads = 0;
                fallbacks = 0;
            }
            _ => {}
        }
    }
    let first = if offline_first { (1, 0) } else { (2, 1) };
    assert_eq!(turns, [first, (1, 1)]);
    assert_eq!(driver.calls.load(Ordering::SeqCst), first.0 + 1);
}

#[tokio::test]
async fn fallback_after_a_stopped_turn_does_not_repeat_the_read() {
    continue_after_failure(false).await;
}

#[tokio::test]
async fn fallback_after_an_unavailable_model_does_not_repeat_the_read() {
    continue_after_failure(true).await;
}

#[tokio::test]
async fn fallback_stops_when_only_the_previous_batch_fit() {
    let trace = preflight(
        Input::Read {
            window: 32_000,
            sizes: &[60_000, 60_000, 96_000],
        },
        usize::MAX,
        0,
    )
    .await;
    assert!(trace.stopped, "{trace:?}");
    assert_eq!(trace.delivered, [true, true]);
    assert_eq!(trace.summaries, 2);
    assert_eq!(trace.strategies, ["fallback"]);
}
