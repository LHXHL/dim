use super::*;
use dim_agent_runtime::{MemoryTimelineStore, SessionConfig, TimelineKey, TimelineStore};

async fn reopen(timeline: &Timeline, store: Arc<MemoryTimelineStore>) -> TurnRecovery {
    let timeline = Timeline::restore(
        Ctx::root().unwrap(),
        TimelineKey {
            session_id: "test".into(),
            branch_id: timeline.branch_id(),
        },
        vec![],
        store,
    )
    .await
    .unwrap();
    TurnRecovery::restore(&timeline, timeline.committed(), "turn".into())
        .await
        .unwrap()
}

#[tokio::test]
async fn only_provider_retries_and_window_stops_survive_reopening_in_the_same_turn() {
    for full in [false, true] {
        let store = Arc::new(MemoryTimelineStore::default());
        store
            .create_session("test", &SessionConfig::default())
            .await
            .unwrap();
        let main = Timeline::new(
            Ctx::root().unwrap(),
            TimelineKey {
                session_id: "test".into(),
                branch_id: ROOT_BRANCH_ID.into(),
            },
            vec![],
            store.clone(),
        );
        let start = EventKind::TurnStart(TurnStartData {
            turn_id: "turn".into(),
        });
        main.append(start.clone().into()).unwrap();
        let budget = ProviderOutputBudgetFacts {
            input_tokens: 512.,
            context_window: 1024.,
            requested_max_tokens: 512.,
            allowed_max_tokens: 0.,
            ratio: 1.,
        };
        let prepare = |id: &str, recovery| {
            EventKind::ContextPrepare(ContextPrepareData {
                turn_id: "turn".into(),
                request_id: id.into(),
                through: main.sequence(),
                request: Arc::new(ModelRequest::new("local", "model", vec![])),
                configuration: None,
                prompt: None,
                recovery,
                failure_chain: None,
            })
        };
        main.append(prepare("initial", None).into()).unwrap();
        main.append(
            EventKind::ContextCompactionStart(ContextCompactionStartData {
                turn_id: Some("turn".into()),
                request_id: Some("initial".into()),
                command: None,
                through: main.sequence(),
                trigger: CompactionTrigger::ProviderOutputBudgetExhausted,
                strategy: "test".into(),
            })
            .into(),
        )
        .unwrap();
        assert_eq!(reopen(&main, store.clone()).await, TurnRecovery::Available);
        let mut facts = ModelFailureFacts::unknown(None);
        facts.kind = if full {
            ModelFailureKind::OutputLimit
        } else {
            ModelFailureKind::ContextTooLong
        };
        if full {
            facts.provider_code = Some("model_context_window_exceeded".into());
        }
        main.append(
            EventKind::ModelOutputEnd(ModelOutputEndData {
                turn_id: "turn".into(),
                request_id: "initial".into(),
                outcome: ModelOutputOutcome::Failed {
                    error: "full".into(),
                    budget: Some(budget.clone()),
                    presentation: None,
                    failure: Some(Box::new(crate::model_provider::model_failure(
                        facts, false, None,
                    ))),
                },
            })
            .into(),
        )
        .unwrap();
        if !full {
            main.append(prepare("cancelled", Some(budget.clone())).into())
                .unwrap();
            main.append(
                EventKind::ModelOutputEnd(ModelOutputEndData {
                    turn_id: "turn".into(),
                    request_id: "cancelled".into(),
                    outcome: ModelOutputOutcome::Cancelled {
                        reason: REPLACED_BY_STEER.into(),
                    },
                })
                .into(),
            )
            .unwrap();
            assert_eq!(reopen(&main, store.clone()).await, TurnRecovery::Available);
            assert_eq!(
                TurnRecovery::restore(&main, main.committed(), "turn".into())
                    .await
                    .unwrap(),
                TurnRecovery::Available
            );
        }
        main.append(prepare("retry", (!full).then_some(budget)).into())
            .unwrap();
        if !full {
            main.append(
                EventKind::ContextCompactionStart(ContextCompactionStartData {
                    turn_id: Some("turn".into()),
                    request_id: Some("retry".into()),
                    command: None,
                    through: main.sequence(),
                    trigger: CompactionTrigger::ProviderOutputBudgetExhausted,
                    strategy: "test".into(),
                })
                .into(),
            )
            .unwrap();
        }
        assert_eq!(
            reopen(&main, store.clone()).await,
            if full {
                TurnRecovery::Restarting
            } else {
                TurnRecovery::Spent
            }
        );
        main.append(
            EventKind::ModelOutputEnd(ModelOutputEndData {
                turn_id: "turn".into(),
                request_id: "retry".into(),
                outcome: ModelOutputOutcome::Completed {
                    finish_reason: FinishReason::ToolUse,
                },
            })
            .into(),
        )
        .unwrap();
        assert_eq!(reopen(&main, store.clone()).await, TurnRecovery::Spent);
        let at = main.sequence();
        main.append(
            EventKind::BranchCreate(BranchCreateData {
                at: BranchCreateAt::Sequence { sequence: at },
                source: BranchSource::Host {
                    operation_id: "fork".into(),
                },
                branch: "child".into(),
                prompt: "continue".into(),
                title: None,
                creation_key: None,
                replace: false,
            })
            .into(),
        )
        .unwrap();
        let child = Timeline::new(
            Ctx::root().unwrap(),
            TimelineKey {
                session_id: "test".into(),
                branch_id: "child".into(),
            },
            vec![(ROOT_BRANCH_ID.into(), at)],
            store,
        );
        child.append(start.into()).unwrap();
        assert_eq!(
            TurnRecovery::restore(&child, child.committed(), "turn".into())
                .await
                .unwrap(),
            TurnRecovery::Available
        );
    }
}
