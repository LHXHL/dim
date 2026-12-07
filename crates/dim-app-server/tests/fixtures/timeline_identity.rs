//! Captured QuerySpec shapes for the five identity lookups in #2402.
use dim_agent_runtime::*;
use dim_agent_types::*;
use serde_json::{Value, json};
use std::{num::NonZeroU64, sync::Arc};

/// A hit, plausible text-only matches and unrelated rows of the same kinds.
/// The later deleted Goal input and unsuccessful read must never win.
pub fn events() -> Vec<StoredEvent> {
    let mut events = Vec::new();
    let mut push = |ty: &str, name: &str, data: Value| {
        let sequence = events.len() as u64 + 1;
        let event: AgentEvent = serde_json::from_value(json!({
            "type":ty,"name":name,"data":data,"id":format!("legacy-id-{sequence}"),
            "sequence":sequence,"create_at":1700000000000 + sequence
        }))
        .unwrap();
        events.push(StoredEvent {
            event: Arc::new(event),
            trace: None,
            batch_end: sequence,
        });
        format!("legacy-id-{sequence}")
    };
    let input =
        |key: &str| json!({"blocks":[{"type":"raw","text":"branch goal evidence","key":key}]});
    for i in 0..32 {
        let target = if i == 0 {
            "line-wanted".to_owned()
        } else {
            format!("unrelated-{i}")
        };
        push(
            "branch",
            "ended",
            json!({"branch":target,"endEvent":4 + i,"source":{"kind":"host","operation_id":"line-wanted"}}),
        );
        push("input", "message", input(&format!("branch:{target}")));
        push(
            "collaboration",
            "delivered",
            json!({"op_event_id":target,"agent_id":format!("worker-{i}"),"session_id":"line-wanted","input_event_id":"legacy-id-2","status":"ok"}),
        );
        let call = format!("call-{i}");
        push(
            "step",
            "tool-use",
            json!({"turn_id":"turn","request_id":"request","call":{"id":call,"name":"branch","input":{"action":"read","branch":target}}}),
        );
        push(
            "step",
            "tool-result",
            json!({"turn_id":"turn","request_id":"request","results":[{"call_id":call,"result":{"content":"read","structuredContent":{"nextCursor":1}}}]}),
        );
    }
    push("input", "message", input("goal:active"));
    let removed = push(
        "input",
        "message",
        json!({"blocks":[{"type":"raw","text":"removed goal","key":"goal:active"}]}),
    );
    push("input", "deleted", json!({"input_id":removed}));
    push(
        "step",
        "tool-use",
        json!({"turn_id":"turn","request_id":"request","call":{"id":"failed","name":"branch","input":{"action":"read","branch":"line-wanted"}}}),
    );
    push(
        "step",
        "tool-result",
        json!({"turn_id":"turn","request_id":"request","results":[{"call_id":"failed","result":{"content":"failure","isError":true,"structuredContent":{"nextCursor":2}}}]}),
    );
    events
}

fn field(path: &str) -> QueryOperand {
    QueryOperand::Field { path: path.into() }
}
fn element(path: &str) -> QueryOperand {
    QueryOperand::Element { path: path.into() }
}
fn outer(path: &str) -> QueryOperand {
    QueryOperand::Outer { path: path.into() }
}
fn eq(left: QueryOperand, right: QueryOperand) -> QueryFilter {
    QueryFilter::Compare {
        left,
        comparison: QueryComparison::Eq,
        right,
    }
}
fn value(v: Value) -> QueryOperand {
    QueryOperand::Value { value: v }
}
fn one_of(value: QueryOperand, values: &[&str]) -> QueryFilter {
    QueryFilter::In {
        value,
        values: values.iter().map(|s| json!(s)).collect(),
    }
}
fn and(conditions: Vec<QueryFilter>) -> QueryFilter {
    QueryFilter::And { conditions }
}
fn any(path: &str, condition: QueryFilter) -> QueryFilter {
    QueryFilter::Any {
        field: path.into(),
        condition: Box::new(condition),
    }
}
fn not(condition: QueryFilter) -> QueryFilter {
    QueryFilter::Not {
        condition: Box::new(condition),
    }
}
fn exists(condition: QueryFilter) -> QueryFilter {
    QueryFilter::Exists {
        condition: Box::new(condition),
    }
}
fn candidate(terms: &[&str]) -> QueryFilter {
    QueryFilter::TextCandidate {
        field: "data".into(),
        partition_by: vec![],
        terms: terms.iter().map(|s| s.to_string()).collect(),
    }
}
fn query(filter: QueryFilter, paths: &[&str]) -> QuerySpec {
    QuerySpec {
        filter: Some(filter),
        select: QuerySelect::Fields {
            fields: paths.iter().map(|s| s.to_string()).collect(),
        },
        group_by: vec![],
        pick: Some(QueryPick::Last),
        order_by: vec![],
    }
}

pub fn queries(target: &str) -> Vec<(&'static str, QuerySpec, QueryPage)> {
    let last = QueryPage {
        limit: NonZeroU64::MIN,
        after: None,
    };
    let branch_key = format!("branch:{target}");
    let goal_key = if target == "line-wanted" {
        "goal:active"
    } else {
        "goal:missing"
    };
    let terminal = query(
        and(vec![
            one_of(field("kind"), &["branch/create-failed", "branch/ended"]),
            one_of(field("data.branch"), &[target]),
            candidate(&[target]),
        ]),
        &["kind", "data.endEvent"],
    );
    let block = query(
        and(vec![
            one_of(field("kind"), &["input/message"]),
            candidate(&["branch"]),
            any("data.blocks", one_of(element("key"), &[&branch_key])),
        ]),
        &[
            "id",
            "data.blocks[].key",
            "data.blocks[].text",
            "data.blocks[].retire",
        ],
    );
    let successful_result = exists(and(vec![
        eq(field("kind"), value(json!("step/tool-result"))),
        eq(field("data.request_id"), outer("data.request_id")),
        any(
            "data.results",
            and(vec![
                eq(element("call_id"), outer("data.call.id")),
                not(eq(element("result.isError"), value(json!(true)))),
                QueryFilter::Present {
                    value: element("result.structuredContent.nextCursor"),
                },
            ]),
        ),
    ]));
    let cursor = query(
        and(vec![
            eq(field("kind"), value(json!("step/tool-use"))),
            candidate(&["branch", target]),
            eq(field("data.call.name"), value(json!("branch"))),
            eq(field("data.call.input.action"), value(json!("read"))),
            eq(field("data.call.input.branch"), value(json!(target))),
            successful_result,
        ]),
        &["data.request_id", "data.call.id"],
    );
    let delivery = query(
        and(vec![
            one_of(field("kind"), &["collaboration/delivered"]),
            eq(field("data.op_event_id"), value(json!(target))),
            candidate(&[target]),
        ]),
        &[
            "data.status",
            "data.agent_id",
            "data.session_id",
            "data.input_event_id",
        ],
    );
    let mut goal = query(
        and(vec![
            one_of(field("kind"), &["input/message"]),
            and(vec![
                any("data.blocks", one_of(element("key"), &[goal_key])),
                candidate(&[goal_key]),
            ]),
            not(exists(and(vec![
                one_of(field("kind"), &["input/deleted"]),
                eq(field("data.input_id"), outer("id")),
            ]))),
        ]),
        &["data.blocks"],
    );
    goal.pick = None;
    goal.order_by = vec![QueryOrder {
        key: QueryOrderKey::Position,
        direction: TimelineQueryDirection::Descending,
    }];
    vec![
        ("tree-terminal", terminal, last.clone()),
        ("tree-block", block, last.clone()),
        ("tree-read-cursor", cursor, last.clone()),
        ("collaboration-delivery", delivery, last),
        (
            "goal-inherited",
            goal,
            QueryPage {
                limit: NonZeroU64::new(64).unwrap(),
                after: None,
            },
        ),
    ]
}

/// Each hint is a positive conjunct. Dropping it retains the consumer's exact predicate.
pub fn without_hint(query: &mut QuerySpec) {
    fn remove(filter: &mut QueryFilter) {
        if let QueryFilter::And { conditions } = filter {
            conditions.retain(|f| !matches!(f, QueryFilter::TextCandidate { .. }));
            conditions.iter_mut().for_each(remove);
        }
    }
    remove(query.filter.as_mut().unwrap());
}

pub fn scope(session: &str, through: u64) -> TimelineReadScope {
    TimelineReadScope {
        key: TimelineKey {
            session_id: session.into(),
            branch_id: "main".into(),
        },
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
