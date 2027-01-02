use crate::protocol::ForkAnchor;
use dim_agent_capabilities::timeline_tree::TimelineTree;
use dim_agent_capabilities::workspace_tools::background::{
    WAKE_RESULT_TAG, tagged, unposted_filter,
};
use dim_agent_runtime::{
    AgentError, QueryComparison, QueryFilter, QueryOperand, QueryOutput, QueryPage, QueryPick,
    QuerySelect, QuerySpec, Result, Session, TimelineQuery, TimelineQueryScope,
};
use dim_agent_types::{
    AgentEvent, EventKind, ROOT_BRANCH_ID, ReferencedAttachments, TimelinePosition,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU64,
    sync::Arc,
};

const FACTS_PAGE: u64 = 128;

pub(super) fn fork_branch(session: &Session, requested: &str, at: Option<u64>) -> Result<String> {
    if requested == ROOT_BRANCH_ID {
        return Ok(ROOT_BRANCH_ID.to_owned());
    }
    let refused = || {
        AgentError::InvalidInput(
            "the fork point must be on the root or visible on the current default branch".into(),
        )
    };
    let directory = session.session_service::<TimelineTree>()?.directory();
    let is_tool = |id: &str| -> Result<bool> {
        let entry = directory
            .lines
            .iter()
            .find(|line| line.info.id == id)
            .ok_or_else(refused)?;
        Ok(matches!(
            entry.info.source,
            Some(dim_agent_types::BranchSource::Tool { .. })
        ))
    };
    if is_tool(requested)? || (requested != directory.default && is_tool(&directory.default)?) {
        return Err(AgentError::InvalidInput(
            "a tool branch cannot be forked even when it is the default branch; select the root branch or a default branch the operator edited".into(),
        ));
    }
    if requested == directory.default {
        return Ok(requested.to_owned());
    }
    if let Some(at) = at
        && branch_chain(&directory, &directory.default, 0)?
            .iter()
            .any(|(branch, cut)| branch == requested && at <= *cut)
    {
        return Ok(requested.to_owned());
    }
    Err(refused())
}

pub(super) fn branch_chain(
    directory: &dim_agent_runtime::BranchDirectory,
    target: &str,
    at: u64,
) -> Result<Vec<(String, u64)>> {
    let mut chain = Vec::new();
    let mut current = target.to_owned();
    let mut through = at;
    loop {
        let entry = directory
            .lines
            .iter()
            .find(|line| line.info.id == current)
            .ok_or_else(|| {
                AgentError::InvalidInput("the fork branch is not in the directory".into())
            })?;
        if through > entry.head {
            return Err(AgentError::InvalidInput(
                "fork cut exceeds branch head".into(),
            ));
        }
        chain.push((current.clone(), through));
        let Some(parent) = entry.info.parent.clone() else {
            break;
        };
        through = entry
            .info
            .branch_point
            .ok_or_else(|| AgentError::Storage("a child branch has no inherited cut".into()))?;
        current = parent;
    }
    chain.reverse();
    match chain.first() {
        Some((branch, _)) if branch == ROOT_BRANCH_ID => Ok(chain),
        _ => Err(AgentError::InvalidInput(
            "the fork branch is not rooted at the root branch".into(),
        )),
    }
}

pub(crate) async fn cut_before_attachment_companion(
    tree: &TimelineTree,
    branch: &str,
    at: u64,
) -> Result<u64> {
    let Some(cut) = at.checked_sub(1) else {
        return Ok(at);
    };
    let Some(companion) = event_at(tree, branch, at).await? else {
        return Ok(at);
    };
    let EventKind::Extension(extension) = &companion.kind else {
        return Ok(at);
    };
    if extension.key() != "attachments/referenced" {
        return Ok(at);
    }
    match tree.batch_end(branch.to_owned(), at).await {
        Ok(()) => return Ok(at),
        Err(AgentError::InvalidInput(_)) => {}
        Err(error) => return Err(error),
    }
    let Some(message_at) = at.checked_add(1) else {
        return Ok(at);
    };
    let Some(message) = event_at(tree, branch, message_at).await? else {
        return Ok(at);
    };
    if ReferencedAttachments::preceding(message.as_ref(), Some(companion.as_ref()))
        .map_err(|error| AgentError::Storage(error.to_string()))?
        .is_some()
    {
        Ok(cut)
    } else {
        Ok(at)
    }
}

async fn event_at(tree: &TimelineTree, branch: &str, at: u64) -> Result<Option<Arc<AgentEvent>>> {
    let mut query = one_event(
        TimelineQueryScope::Branch,
        at,
        field("position.sequence", QueryComparison::Eq, at.into()),
        QueryPick::First,
    );
    query.from = Some(TimelinePosition {
        branch_id: branch.into(),
        sequence: at,
    });
    let reply = tree.read(branch.to_owned(), query).await?;
    let QueryOutput::Events { events } = reply.result else {
        unreachable!("event selection returns events")
    };
    Ok(events.into_iter().next().map(|row| row.event))
}

pub(super) async fn validate_cut(line: &dim_agent_runtime::Line, at: u64) -> Result<()> {
    dim_agent_capabilities::history::validate_context_boundary_at(line.timeline(), at)
        .await?
        .map_err(AgentError::InvalidInput)?;
    validate_rest_point(line, at).await
}

const ASSISTANT_ROW: &[&str] = &[
    "step/text",
    "step/thinking",
    "step/tool-use",
    "step/tool-call",
];

fn field(path: &str, comparison: QueryComparison, value: serde_json::Value) -> QueryFilter {
    QueryFilter::Compare {
        left: QueryOperand::Field { path: path.into() },
        comparison,
        right: QueryOperand::Value { value },
    }
}

fn root_fact(condition: QueryFilter) -> QueryFilter {
    QueryFilter::And {
        conditions: vec![
            QueryFilter::Not {
                condition: Box::new(QueryFilter::Present {
                    value: QueryOperand::Field {
                        path: "parent_call_id".into(),
                    },
                }),
            },
            condition,
        ],
    }
}

fn unavailable() -> AgentError {
    AgentError::InvalidInput("the selected message has no exact fork position".into())
}

fn visible_rows() -> QueryFilter {
    let with = |kind, property: &str| QueryFilter::And {
        conditions: vec![
            in_field("kind", &[kind]),
            QueryFilter::Present {
                value: QueryOperand::Field {
                    path: property.into(),
                },
            },
        ],
    };
    QueryFilter::Or {
        conditions: vec![
            with("input/message", "data.user"),
            in_field("kind", &["input/consumed"]),
            in_field("kind", ASSISTANT_ROW),
            in_field("kind", &["step/tool-result"]),
        ],
    }
}

pub(super) async fn message_cut(
    line: &dim_agent_runtime::Line,
    tree: &TimelineTree,
    through: u64,
    anchor: &ForkAnchor,
) -> Result<u64> {
    let (kind, path, id) = match anchor {
        ForkAnchor::User { id } => (&["input/message"][..], "id", id),
        ForkAnchor::Assistant { id } => (ASSISTANT_ROW, "data.request_id", id),
        ForkAnchor::Result { id } => (&["step/tool-result"][..], "id", id),
    };
    if id.is_empty() {
        return Err(unavailable());
    }
    let mut conditions = vec![
        in_field("kind", kind),
        field(path, QueryComparison::Eq, id.clone().into()),
    ];
    if matches!(anchor, ForkAnchor::User { .. }) {
        conditions.push(QueryFilter::Not {
            condition: Box::new(QueryFilter::Exists {
                condition: Box::new(input_relation(&["input/deleted"])),
            }),
        });
    }
    let row_filter = root_fact(QueryFilter::And { conditions });
    let first = read_one(
        line,
        TimelineQueryScope::Branch,
        through,
        row_filter.clone(),
        QueryPick::First,
    )
    .await?
    .ok_or_else(unavailable)?;
    if let EventKind::InputMessage(input) = &first.kind {
        if !input
            .user
            .as_ref()
            .is_some_and(|user| user.has_operator_content())
        {
            return Err(unavailable());
        }
        let cut = first.sequence.checked_sub(1).ok_or_else(unavailable)?;
        return cut_before_attachment_companion(tree, line.id(), cut).await;
    }
    let last = if matches!(anchor, ForkAnchor::Assistant { .. }) {
        read_one(
            line,
            TimelineQueryScope::Branch,
            through,
            row_filter.clone(),
            QueryPick::Last,
        )
        .await?
        .ok_or_else(unavailable)?
    } else {
        first.clone()
    };
    let turn_id = match &last.kind {
        EventKind::Text(data) | EventKind::Thinking(data) => &data.turn_id,
        EventKind::ToolUse(data) => &data.turn_id,
        EventKind::ToolCall(data) => &data.turn_id,
        EventKind::ToolResult(data) => &data.turn_id,
        _ => return Err(unavailable()),
    };
    let turn_end = root_fact(QueryFilter::And {
        conditions: vec![
            in_field("kind", &["turn/end"]),
            field("data.turn_id", QueryComparison::Eq, turn_id.clone().into()),
            field(
                "position.sequence",
                QueryComparison::Gt,
                last.sequence.into(),
            ),
        ],
    });
    let end = read_one(
        line,
        TimelineQueryScope::Branch,
        through,
        turn_end,
        QueryPick::First,
    )
    .await?;
    let at = line
        .timeline()
        .batch_end_at(end.map_or(last.sequence, |event| event.sequence))
        .await?;
    if at > through {
        return Err(unavailable());
    }
    let other_rows = root_fact(QueryFilter::And {
        conditions: vec![
            field(
                "position.sequence",
                QueryComparison::Gt,
                first.sequence.into(),
            ),
            QueryFilter::Not {
                condition: Box::new(row_filter),
            },
            visible_rows(),
        ],
    });
    if read_one(
        line,
        TimelineQueryScope::Branch,
        at,
        other_rows,
        QueryPick::First,
    )
    .await?
    .is_some()
    {
        return Err(unavailable());
    }
    Ok(at)
}

pub(super) async fn validate_rest_point(line: &dim_agent_runtime::Line, at: u64) -> Result<()> {
    if read_one(
        line,
        TimelineQueryScope::Branch,
        at,
        in_field("kind", &["turn/start", "turn/end"]),
        QueryPick::Last,
    )
    .await?
    .is_some_and(|event| matches!(event.kind, EventKind::TurnStart(_)))
    {
        return reject("a turn is open");
    }
    if read_one(
        line,
        TimelineQueryScope::Branch,
        at,
        unconsumed_input_filter(interrupted_at(line, at).await?),
        QueryPick::First,
    )
    .await?
    .is_some()
    {
        return reject("an input is waiting to be consumed");
    }
    if read_one(
        line,
        TimelineQueryScope::Branch,
        at,
        running_background_filter(None),
        QueryPick::First,
    )
    .await?
    .is_some()
    {
        return reject("a background task is running");
    }
    if read_one(
        line,
        TimelineQueryScope::Branch,
        at,
        unposted_filter(),
        QueryPick::First,
    )
    .await?
    .is_some()
    {
        return reject("a background task has not woken the branch");
    }
    Ok(())
}

pub(crate) async fn interrupted_at(line: &dim_agent_runtime::Line, through: u64) -> Result<u64> {
    Ok(read_one(
        line,
        TimelineQueryScope::Branch,
        through,
        in_field("kind", &["stop/interrupt"]),
        QueryPick::Last,
    )
    .await?
    .map_or(0, |event| event.sequence))
}

pub(crate) fn unconsumed_input_filter(interrupted_at: u64) -> QueryFilter {
    QueryFilter::Or {
        conditions: [false, true]
            .into_iter()
            .map(|handover| {
                let present = QueryFilter::Present {
                    value: QueryOperand::Field {
                        path: "data.handover".into(),
                    },
                };
                QueryFilter::And {
                    conditions: vec![
                        in_field("kind", &["input/message"]),
                        if handover {
                            present
                        } else {
                            QueryFilter::Not {
                                condition: Box::new(present),
                            }
                        },
                        QueryFilter::Not {
                            condition: Box::new(QueryFilter::Exists {
                                condition: Box::new(input_relation(&[
                                    "input/consumed",
                                    "input/deleted",
                                ])),
                            }),
                        },
                        QueryFilter::Or {
                            conditions: vec![
                                in_field("data.mode", &["queue", "steer"]),
                                QueryFilter::And {
                                    conditions: vec![
                                        QueryFilter::Not {
                                            condition: Box::new(QueryFilter::Present {
                                                value: QueryOperand::Field {
                                                    path: "data.mode".into(),
                                                },
                                            }),
                                        },
                                        QueryFilter::Present {
                                            value: QueryOperand::Field {
                                                path: "data.user".into(),
                                            },
                                        },
                                        QueryFilter::Not {
                                            condition: Box::new(QueryFilter::In {
                                                value: QueryOperand::Field {
                                                    path: "data.user".into(),
                                                },
                                                values: vec![serde_json::Value::Null],
                                            }),
                                        },
                                    ],
                                },
                            ],
                        },
                        QueryFilter::Or {
                            conditions: vec![
                                QueryFilter::Not {
                                    condition: Box::new(QueryFilter::Exists {
                                        condition: Box::new(input_relation(&["input/applied"])),
                                    }),
                                },
                                QueryFilter::Exists {
                                    condition: Box::new(QueryFilter::And {
                                        conditions: vec![
                                            input_relation(&["input/applied"]),
                                            QueryFilter::Compare {
                                                left: QueryOperand::Field {
                                                    path: "position.sequence".into(),
                                                },
                                                comparison: QueryComparison::Gt,
                                                right: QueryOperand::Value {
                                                    value: interrupted_at.into(),
                                                },
                                            },
                                        ],
                                    }),
                                },
                            ],
                        },
                    ],
                }
            })
            .collect(),
    }
}

pub(crate) fn running_background_filter(after: Option<u64>) -> QueryFilter {
    let mut conditions = vec![in_field("kind", &["exec/started"])];
    if let Some(after) = after {
        conditions.push(QueryFilter::Compare {
            left: QueryOperand::Field {
                path: "position.sequence".into(),
            },
            comparison: QueryComparison::Gt,
            right: QueryOperand::Value {
                value: after.into(),
            },
        });
    }
    conditions.push(QueryFilter::Not {
        condition: Box::new(QueryFilter::Exists {
            condition: Box::new(QueryFilter::And {
                conditions: vec![
                    in_field("kind", &["exec/ended"]),
                    QueryFilter::Compare {
                        left: QueryOperand::Field {
                            path: "data.task_id".into(),
                        },
                        comparison: QueryComparison::Eq,
                        right: QueryOperand::Outer {
                            path: "data.task_id".into(),
                        },
                    },
                ],
            }),
        }),
    });
    QueryFilter::And { conditions }
}

async fn read_all(
    tree: &TimelineTree,
    branch: &str,
    scope: TimelineQueryScope,
    at: u64,
    filter: QueryFilter,
) -> Result<Vec<Arc<AgentEvent>>> {
    let mut events = Vec::new();
    let mut after = None;
    loop {
        let reply = tree
            .read(
                branch.into(),
                TimelineQuery {
                    scope,
                    from: None,
                    through: Some(at),
                    include_publishing: false,
                    query: QuerySpec {
                        filter: Some(filter.clone()),
                        select: QuerySelect::Events,
                        group_by: vec![],
                        pick: None,
                        order_by: vec![],
                    },
                    page: Some(QueryPage {
                        limit: NonZeroU64::new(FACTS_PAGE).expect("pages have a size"),
                        after,
                    }),
                },
            )
            .await?;
        let QueryOutput::Events { events: page } = reply.result else {
            unreachable!("event selection returns events")
        };
        events.extend(page.into_iter().map(|row| row.event));
        after = reply.next;
        if after.is_none() {
            return Ok(events);
        }
    }
}

pub(super) async fn consumed_inputs(
    tree: &TimelineTree,
    branch: &str,
    through: u64,
) -> Result<BTreeSet<String>> {
    Ok(read_all(
        tree,
        branch,
        TimelineQueryScope::Branch,
        through,
        in_field("kind", &["input/consumed"]),
    )
    .await?
    .into_iter()
    .filter_map(|event| match &event.kind {
        EventKind::InputConsumed(data) => Some(data.input_id.clone()),
        _ => None,
    })
    .collect())
}

pub(super) async fn unfinished_execs(
    tree: &TimelineTree,
    branch: &str,
    through: u64,
    consumed: &BTreeSet<String>,
) -> Result<BTreeSet<String>> {
    let mut tasks = BTreeSet::new();
    if through == 0 {
        return Ok(tasks);
    }
    for event in read_all(
        tree,
        branch,
        TimelineQueryScope::Branch,
        through,
        QueryFilter::And {
            conditions: vec![
                in_field("kind", &["input/message"]),
                QueryFilter::Present {
                    value: QueryOperand::Field {
                        path: "tags".into(),
                    },
                },
            ],
        },
    )
    .await?
    {
        if consumed.contains(&event.id) {
            continue;
        }
        if let Some(ended) = tagged(&event, WAKE_RESULT_TAG)
            && let Some(task) = wake_task(tree, branch, through, ended).await?
        {
            tasks.insert(task);
        }
    }
    for event in read_all(
        tree,
        branch,
        TimelineQueryScope::Branch,
        through,
        running_background_filter(None),
    )
    .await?
    {
        if let EventKind::ExecStarted(data) = &event.kind {
            tasks.insert(data.task_id.clone());
        }
    }
    for event in read_all(
        tree,
        branch,
        TimelineQueryScope::Branch,
        through,
        unposted_filter(),
    )
    .await?
    {
        if let EventKind::ExecEnded(data) = &event.kind {
            tasks.insert(data.task_id.clone());
        }
    }
    Ok(tasks)
}

async fn wake_task(
    tree: &TimelineTree,
    branch: &str,
    through: u64,
    ended_id: &str,
) -> Result<Option<String>> {
    let filter = QueryFilter::And {
        conditions: vec![
            in_field("kind", &["exec/ended"]),
            field("id", QueryComparison::Eq, ended_id.into()),
        ],
    };
    let query = one_event(
        TimelineQueryScope::Branch,
        through,
        filter,
        QueryPick::First,
    );
    let QueryOutput::Events { events } = tree.read(branch.into(), query).await?.result else {
        unreachable!("event selection")
    };
    let Some(event) = events.first() else {
        return Ok(None);
    };
    let EventKind::ExecEnded(data) = &event.event.kind else {
        return Ok(None);
    };
    Ok(Some(data.task_id.clone()))
}

pub(super) async fn host_updates(
    tree: &TimelineTree,
    target: &str,
    root: &dim_agent_runtime::Line,
    at: u64,
    root_through: u64,
) -> Result<BTreeMap<u64, AgentEvent>> {
    let mut wanted = BTreeSet::new();
    for event in read_all(
        tree,
        target,
        TimelineQueryScope::Chain,
        at,
        in_field("kind", &["host-config/adopted"]),
    )
    .await?
    {
        if let EventKind::Extension(extension) = &event.kind
            && extension.key() == "host-config/adopted"
            && let Some(version) = extension
                .data()
                .get("version")
                .and_then(serde_json::Value::as_u64)
            && version > root_through
        {
            wanted.insert(version);
        }
    }
    let mut updates = BTreeMap::new();
    for version in wanted {
        if let Some(event) = read_one(
            root,
            TimelineQueryScope::Branch,
            version,
            in_field("kind", &["host-config/updated"]),
            QueryPick::Last,
        )
        .await?
            && event.sequence == version
        {
            updates.insert(version, (*event).clone());
        }
    }
    Ok(updates)
}

fn reject(cause: &str) -> Result<()> {
    Err(AgentError::InvalidInput(format!(
        "the fork position is not a rest point: {cause}"
    )))
}

pub(super) fn one_event(
    scope: TimelineQueryScope,
    through: u64,
    filter: QueryFilter,
    pick: QueryPick,
) -> TimelineQuery {
    TimelineQuery {
        scope,
        from: None,
        through: Some(through),
        include_publishing: false,
        query: QuerySpec {
            filter: Some(filter),
            select: QuerySelect::Events,
            group_by: vec![],
            pick: Some(pick),
            order_by: vec![],
        },
        page: Some(QueryPage {
            limit: NonZeroU64::MIN,
            after: None,
        }),
    }
}

pub(crate) fn in_field(path: &str, values: &[&str]) -> QueryFilter {
    QueryFilter::In {
        value: QueryOperand::Field { path: path.into() },
        values: values.iter().map(|value| (*value).into()).collect(),
    }
}

fn input_relation(kinds: &[&str]) -> QueryFilter {
    QueryFilter::And {
        conditions: vec![
            in_field("kind", kinds),
            QueryFilter::Compare {
                left: QueryOperand::Field {
                    path: "data.input_id".into(),
                },
                comparison: QueryComparison::Eq,
                right: QueryOperand::Outer { path: "id".into() },
            },
        ],
    }
}

pub(crate) async fn read_one(
    line: &dim_agent_runtime::Line,
    scope: TimelineQueryScope,
    at: u64,
    filter: QueryFilter,
    pick: QueryPick,
) -> Result<Option<Arc<AgentEvent>>> {
    let reply = line.query(one_event(scope, at, filter, pick)).await?;
    let QueryOutput::Events { events } = reply.result else {
        unreachable!("event selection returns events")
    };
    Ok(events.into_iter().next().map(|row| row.event))
}

pub(super) async fn missing_creation(
    line: &dim_agent_runtime::Line,
    at: u64,
) -> Result<Option<(dim_agent_capabilities::host_config::Creation, AgentEvent)>> {
    let through = line.sequence();
    if through <= at {
        return Ok(None);
    }
    let filter = QueryFilter::And {
        conditions: vec![
            in_field("kind", &["host-config/created"]),
            field("position.sequence", QueryComparison::Gt, at.into()),
        ],
    };
    let Some(event) = read_one(
        line,
        TimelineQueryScope::Branch,
        through,
        filter,
        QueryPick::First,
    )
    .await?
    else {
        return Ok(None);
    };
    let EventKind::Extension(extension) = &event.kind else {
        unreachable!()
    };
    let boundary = serde_json::from_value(extension.data().clone())
        .map_err(|error| AgentError::Storage(format!("host prompt boundary: {error}")))?;
    Ok(Some((boundary, (*event).clone())))
}
