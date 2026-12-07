use super::*;
use dim_agent_runtime::*;
use serde_json::json;
use std::num::NonZeroU64;

fn context_filter() -> QueryFilter {
    QueryFilter::Or {
        conditions: ["context.render", "context.state"]
            .map(|path| QueryFilter::In {
                value: QueryOperand::Field { path: path.into() },
                values: vec![true.into()],
            })
            .to_vec(),
    }
}

fn events(filter: QueryFilter) -> QuerySpec {
    QuerySpec {
        filter: Some(filter),
        select: QuerySelect::Events,
        group_by: vec![],
        pick: None,
        order_by: vec![],
    }
}

fn scope(through: u64) -> TimelineReadScope {
    TimelineReadScope {
        key: key("context-index", "main"),
        through,
        segments: vec![TimelineReadSegment {
            branch_id: "main".into(),
            from: 1,
            through,
            stored_through: through,
            tail: vec![],
        }],
    }
}

fn page(limit: u64, after: Option<QueryCursor>) -> QueryPage {
    QueryPage {
        limit: NonZeroU64::new(limit).unwrap(),
        after,
    }
}

async fn append_to_memory(memory: &MemoryTimelineStore, records: Vec<StoredEvent>) {
    memory
        .append(
            key("context-index", "main"),
            records,
            Box::new(|result| result.unwrap()),
        )
        .unwrap();
}

async fn parity(
    store: &SqliteTimelineStore,
    memory: &MemoryTimelineStore,
    through: u64,
    query: &QuerySpec,
    limit: u64,
) {
    let mut after = None;
    loop {
        let page = page(limit, after);
        let expected = memory
            .query(&scope(through), query, Some(&page))
            .await
            .unwrap();
        let actual = store
            .query(&scope(through), query, Some(&page))
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(&actual).unwrap(),
            serde_json::to_value(&expected).unwrap(),
            "query: {query:?} after: {:?}",
            page.after
        );
        let Some(next) = actual.next else {
            break;
        };
        after = Some(next);
    }
}

/// The context read of the HistoryRenderer keeps every event its switch
/// predicate admits, including both records of a merged streamed output row.
#[tokio::test]
async fn context_switch_filters_keep_their_results() {
    let database = Database::new();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    let memory = MemoryTimelineStore::default();
    store
        .create_session("context-index", &SessionConfig::default())
        .await
        .unwrap();
    memory
        .create_session("context-index", &SessionConfig::default())
        .await
        .unwrap();
    let records = vec![
        text(1, "one"),
        text(2, "two"),
        record(
            3,
            EventKind::InputConsumed(InputConsumedData {
                input_id: "input".into(),
            }),
        ),
        record(
            4,
            EventKind::Extension(
                ExtensionEvent::new("probe", "rendered", json!({"k": 1}))
                    .unwrap()
                    .with_context_flags(true, false),
            ),
        ),
        record(
            5,
            EventKind::Extension(
                ExtensionEvent::new("probe", "plain", json!({"k": 2}))
                    .unwrap()
                    .with_context_flags(false, false),
            ),
        ),
        record(6, EventKind::ContextCompact(ContextCompactData {})),
    ];
    append(&store, key("context-index", "main"), records.clone())
        .await
        .unwrap();
    append_to_memory(&memory, records).await;

    let cases = [
        ("history renderer", context_filter()),
        (
            "single false",
            QueryFilter::In {
                value: QueryOperand::Field {
                    path: "context.render".into(),
                },
                values: vec![false.into()],
            },
        ),
        (
            "both switches",
            QueryFilter::In {
                value: QueryOperand::Field {
                    path: "context.render".into(),
                },
                values: vec![true.into(), false.into()],
            },
        ),
        (
            "empty",
            QueryFilter::In {
                value: QueryOperand::Field {
                    path: "context.render".into(),
                },
                values: vec![],
            },
        ),
        (
            "wrong type on a switch",
            QueryFilter::In {
                value: QueryOperand::Field {
                    path: "context.render".into(),
                },
                values: vec![json!(1)],
            },
        ),
        (
            "non boolean field",
            QueryFilter::In {
                value: QueryOperand::Field {
                    path: "kind".into(),
                },
                values: vec!["step/text".into(), "context/compact".into()],
            },
        ),
    ];
    for (name, filter) in cases {
        let query = events(filter);
        let actual = store.query(&scope(6), &query, Some(&page(16, None))).await;
        assert_eq!(
            actual.is_ok(),
            memory
                .query(&scope(6), &query, Some(&page(16, None)))
                .await
                .is_ok(),
            "{name}: the backends agree on accepting the filter"
        );
        if actual.is_ok() {
            parity(&store, &memory, 6, &query, 1).await;
        }
    }

    let query = events(context_filter());
    let first = store
        .query(&scope(6), &query, Some(&page(1, None)))
        .await
        .unwrap();
    let QueryOutput::Events { events: rows } = &first.result else {
        panic!("events")
    };
    assert_eq!(
        rows.iter()
            .map(|row| (row.event.sequence, row.event.id.as_str()))
            .collect::<Vec<_>>(),
        vec![(1, "event-1")],
        "a merged output row is cut by the page limit after its first record"
    );
    let next = first.next.expect("a page of one has a cursor");
    let second = store
        .query(&scope(6), &query, Some(&page(1, Some(next))))
        .await
        .unwrap();
    let QueryOutput::Events { events: rows } = &second.result else {
        panic!("events")
    };
    assert_eq!(
        rows.iter()
            .map(|row| (row.event.sequence, row.event.id.as_str()))
            .collect::<Vec<_>>(),
        vec![(2, "event-2")],
        "the cursor resumes inside the same physical output row"
    );
    parity(&store, &memory, 6, &query, 1).await;
    store.close().await.unwrap();
    db.close().await.unwrap();
}

/// The projection's switch predicate must reach the partial index that exists
/// for exactly that predicate. The 12,000-row table is the measured shape: on
/// smaller tables SQLite can prefer the primary key for either form.
#[tokio::test]
async fn history_renderer_context_read_uses_the_partial_index() {
    let database = Database::new();
    let db = SqliteStorage::open(database.0.clone()).unwrap();
    let store = SqliteTimelineStore::new(db.clone());
    store
        .create_session("context-index", &SessionConfig::default())
        .await
        .unwrap();
    let mut records = Vec::with_capacity(12_001);
    for sequence in 1..=12_000 {
        records.push(record(
            sequence,
            EventKind::ContextCompact(ContextCompactData {}),
        ));
    }
    records.push(record(
        12_001,
        EventKind::Extension(
            ExtensionEvent::new("probe", "context", json!({}))
                .unwrap()
                .with_context_flags(true, false),
        ),
    ));
    append(&store, key("context-index", "main"), records)
        .await
        .unwrap();
    let timeline = Timeline::restore(
        rutis::Ctx::root().unwrap(),
        key("context-index", "main"),
        vec![],
        store.clone(),
    )
    .await
    .unwrap();
    store.record_query_statistics();
    HistoryRenderer::default()
        .rendered_stream(&timeline, 12_001, 256)
        .await
        .unwrap();
    let statistics = store.take_query_statistics();
    let selection = statistics
        .iter()
        .filter(|statement| statement.stage == "selection")
        .collect::<Vec<_>>();
    assert!(
        !selection.is_empty(),
        "the context read executes a selection statement: {statistics:#?}"
    );
    assert!(
        selection.iter().any(|statement| statement
            .plan
            .iter()
            .any(|plan| plan.contains("timeline_events_context"))),
        "the context read reaches its partial index: {selection:#?}"
    );
    store.close().await.unwrap();
    db.close().await.unwrap();
}
