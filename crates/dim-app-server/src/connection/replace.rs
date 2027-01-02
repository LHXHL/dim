use super::tree::PreparedInput;
use super::*;
use crate::agents::{in_field, read_one, running_background_filter, unconsumed_input_filter};
use crate::connection::tree_protocol as wire;
use dim_agent_capabilities::timeline_tree::{ReplaceLine, ReplaceOutcome, TimelineTree};
use dim_agent_capabilities::workspace_tools::background::unposted_filter;
use dim_agent_runtime::{
    AgentError, BranchOptions, Line, LineCall, QueryComparison, QueryFilter, QueryOperand,
    QueryPick, TimelineQueryScope,
};
use dim_agent_types::{
    AgentEvent, BranchSource, CollaborationDelivery, ContentBlock, EventKind, GoalRead,
    GoalViewStatus, InputMessageData, InputMode, SubmitWarning, UserInput,
};

const GOAL_SERVICE: &str = "goalLine";
const REPLACE_ATTEMPTS: usize = 3;

fn line_changed(message: &str) -> RpcError {
    RpcError::app(-32000, "branch_replace_changed", message)
}

impl Connection {
    pub(super) async fn branch_replace(
        &self,
        rpc: &RpcService,
        params: BranchReplace,
    ) -> Result<Reply, RpcError> {
        if params.text.is_some() && params.user.is_some() {
            return Err(RpcError::invalid("text and user are mutually exclusive"));
        }
        let session = self.session(rpc, &params.session_id)?;
        let tree = crate::agents::session_tree::tree(&session)?;
        let default_before = tree.directory().default;
        let retry =
            dim_agent_capabilities::timeline_tree::replacement(&tree, &params.submission_id)
                .await?;
        if let Some(retry) = retry {
            return self.replaced_reply(&tree, retry.branch, retry.event, Vec::new());
        }
        self.reject_without_prior_history(rpc, &params.session_id, "replacing a message")?;
        let parent = self.line_ended_aware(&session, &params.parent_branch_id)?;
        let checked = parent.timeline().committed();
        published(&parent, checked).await?;
        replaced_message(&parent, params.at, checked).await?;
        let cut = cut_before(&parent, params.at).await?;
        let host = rpc
            .index
            .host_by_session(&params.session_id)
            .ok_or_else(RpcError::closed)?;
        let external = host.is_external();
        let cut = dim_agent_capabilities::history::resolve_context_boundary_at(
            parent.timeline(),
            cut,
            !external,
        )
        .await
        .map_err(RpcError::from)?
        .map_err(RpcError::invalid)?;
        unsettled_message(&parent, checked, checked).await?;
        unfinished_work(&parent, cut, checked).await?;
        let adopted = tree
            .adopted_configuration(params.parent_branch_id.clone(), Some(cut))
            .await?
            .configuration;
        let prompt = params
            .text
            .clone()
            .or_else(|| {
                params.user.as_ref().map(|user| {
                    user.content
                        .iter()
                        .filter_map(ContentBlock::text)
                        .collect::<Vec<_>>()
                        .join("\n")
                })
            })
            .unwrap_or_default();
        let user = params.user.or_else(|| {
            params.text.map(|text| UserInput {
                content: vec![ContentBlock::Text { text }],
            })
        });
        let data = InputMessageData {
            submission_id: Some(params.submission_id.clone()),
            user,
            mode: Some(InputMode::Queue),
            web_search: params.web_search,
            references: params.references.unwrap_or_default(),
            ..InputMessageData::default()
        };
        let (data, warnings) = match self
            .prepare_input(
                rpc,
                &host,
                &session,
                &params.parent_branch_id,
                adopted.as_ref(),
                data,
            )
            .await?
        {
            PreparedInput::Ready(ready) => (ready.data, ready.warnings),
            PreparedInput::AlreadyQueued(_) => {
                return Err(RpcError::invalid(
                    "submissionId already names an input on this line",
                ));
            }
        };
        let mut checked_at = checked;
        let mut input = data;
        let mut attempt = 0;
        let outcome = loop {
            let outcome = dim_agent_capabilities::timeline_tree::replace(
                &tree,
                ReplaceLine {
                    parent: params.parent_branch_id.clone(),
                    at: cut,
                    checked_at,
                    from: default_before.clone(),
                    options: BranchOptions {
                        prompt: prompt.clone(),
                        source: BranchSource::User {
                            operation_id: params.submission_id.clone(),
                        },
                        title: None,
                    },
                    creation_key: params.submission_id.clone(),
                    input,
                },
            )
            .await?;
            let ReplaceOutcome::Moved { input: returned } = outcome else {
                break outcome;
            };
            attempt += 1;
            if attempt >= REPLACE_ATTEMPTS {
                return Err(line_changed(
                    "The line changed while the message was checked; send the replacement again",
                ));
            }
            input = returned;
            checked_at = parent.timeline().committed();
            published(&parent, checked_at).await?;
            replaced_message(&parent, params.at, checked_at).await?;
            unsettled_message(&parent, checked, checked_at).await?;
            unfinished_work(&parent, cut, checked_at).await?;
        };
        let (branch, event, warnings) = match outcome {
            ReplaceOutcome::Created { branch, event } => {
                self.pause_replaced_goal(rpc, &session, &params.parent_branch_id)
                    .await;
                (branch, event, warnings)
            }
            ReplaceOutcome::Repeated { branch, event } => (branch, event, Vec::new()),
            ReplaceOutcome::Moved { .. } => unreachable!("a moved creation is retried above"),
        };
        self.replaced_reply(&tree, branch, event, warnings)
    }

    fn replaced_reply(
        &self,
        tree: &TimelineTree,
        branch: String,
        event: Arc<AgentEvent>,
        warnings: Vec<SubmitWarning>,
    ) -> Result<Reply, RpcError> {
        let branch: wire::BranchInfo = tree.line(branch).map_err(RpcError::from)?.info.into();
        Ok(Reply::BranchReplace(wire::ReplaceResult {
            branch,
            default_branch_id: tree.directory().default,
            event: wire::ProductEvent::input_message(
                event,
                self.protocol_version(),
                self.web_search_input(),
                self.thread_ref_input(),
            ),
            warnings: self.warnings_for(warnings),
        }))
    }

    async fn pause_replaced_goal(&self, rpc: &RpcService, session: &Session, branch: &str) {
        let Some(routed) = rpc.index.routed_session(session.id()) else {
            return;
        };
        let scope = routed.scope();
        let Ok(read) = scope
            .line_call(LineCall::new(branch, GOAL_SERVICE, "read", vec![]))
            .await
        else {
            return;
        };
        let Some(read) = read else {
            return;
        };
        let Ok(goal) = serde_json::from_value::<GoalRead>(read) else {
            tracing::warn!(
                target: "dim_app_server::branch_replace",
                branch,
                "goal read returned an unreadable value"
            );
            return;
        };
        if !goal
            .goal
            .is_some_and(|goal| goal.status == GoalViewStatus::Active)
        {
            return;
        }
        if let Err(error) = scope
            .line_call(LineCall::new(
                branch,
                GOAL_SERVICE,
                "change",
                vec![serde_json::json!({"op": "pause"})],
            ))
            .await
        {
            tracing::warn!(
                target: "dim_app_server::branch_replace",
                branch,
                %error,
                "goal pause failed after the replacement was written"
            );
        }
    }
}

async fn cut_before(line: &Line, at: u64) -> Result<u64, RpcError> {
    let mut probe = at
        .checked_sub(1)
        .ok_or_else(|| RpcError::invalid("at names no message in the line"))?;
    while probe > 0 {
        match line.timeline().batch_end(probe).await {
            Ok(()) => return Ok(probe),
            Err(AgentError::InvalidInput(_)) => probe -= 1,
            Err(error) => return Err(RpcError::from(error)),
        }
    }
    Ok(0)
}

async fn published(line: &Line, sequence: u64) -> Result<(), RpcError> {
    let mut published = line.publication().watch();
    published
        .wait_for(|&(published, closed)| published >= sequence || closed)
        .await
        .map_err(|_| RpcError::closed())?;
    Ok(())
}

async fn replaced_message(line: &Line, at: u64, through: u64) -> Result<(), RpcError> {
    if at > through {
        return Err(RpcError::invalid("at names no message in the line"));
    }
    let filter = QueryFilter::And {
        conditions: vec![
            in_field("kind", &["input/message"]),
            QueryFilter::Compare {
                left: QueryOperand::Field {
                    path: "position.sequence".into(),
                },
                comparison: QueryComparison::Eq,
                right: QueryOperand::Value { value: at.into() },
            },
        ],
    };
    let message = read_one(
        line,
        TimelineQueryScope::Branch,
        through,
        filter,
        QueryPick::First,
    )
    .await?;
    match message.as_deref().map(|event| &event.kind) {
        Some(EventKind::InputMessage(data)) if data.user.is_some() => Ok(()),
        _ => Err(RpcError::invalid(
            "at names no user message in the line's history",
        )),
    }
}

async fn unsettled_message(line: &Line, from: u64, through: u64) -> Result<(), RpcError> {
    let arrived = from < through
        && read_one(
            line,
            TimelineQueryScope::Branch,
            through,
            QueryFilter::And {
                conditions: vec![
                    QueryFilter::Compare {
                        left: QueryOperand::Field {
                            path: "position.sequence".into(),
                        },
                        comparison: QueryComparison::Gt,
                        right: QueryOperand::Value { value: from.into() },
                    },
                    in_field("kind", &["input/message"]),
                    QueryFilter::Or {
                        conditions: vec![
                            in_field("data.mode", &["queue", "steer"]),
                            QueryFilter::And {
                                conditions: vec![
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
                ],
            },
            QueryPick::First,
        )
        .await?
        .is_some();
    if arrived {
        return Err(line_changed(
            "A new message arrived on the line while the replacement was checked. Read it before sending the replacement again.",
        ));
    }
    let open_turn = read_one(
        line,
        TimelineQueryScope::Branch,
        through,
        in_field("kind", &["turn/start", "turn/end"]),
        QueryPick::Last,
    )
    .await?;
    if open_turn.is_some_and(|event| matches!(event.kind, EventKind::TurnStart(_))) {
        return Err(RpcError::app(
            -32000,
            "branch_replace_unsettled",
            "A turn is open on the line. Stop it with session.stop before the message is replaced.",
        ));
    }
    let interrupted = crate::agents::interrupted_at(line, through).await?;
    if read_one(
        line,
        TimelineQueryScope::Branch,
        through,
        unconsumed_input_filter(interrupted),
        QueryPick::First,
    )
    .await?
    .is_some()
    {
        return Err(RpcError::app(
            -32000,
            "branch_replace_unsettled",
            "The line holds a driving input it has not consumed yet. Let the line take it before the message is replaced.",
        ));
    }
    Ok(())
}

async fn unfinished_work(line: &Line, at: u64, through: u64) -> Result<(), RpcError> {
    let running = read_one(
        line,
        TimelineQueryScope::Branch,
        through,
        running_background_filter(Some(at)),
        QueryPick::First,
    )
    .await?;
    if let Some(event) = running
        && let EventKind::ExecStarted(data) = &event.kind
    {
        return Err(RpcError::app(
            -32000,
            "branch_replace_background",
            format!(
                "Background command {} ({}) started after the point the replacement continues from and has not finished. Stop it with session.exec.stop, then replace the message again.",
                data.task_id, data.description
            ),
        ));
    }
    let unposted = QueryFilter::And {
        conditions: vec![
            unposted_filter(),
            QueryFilter::Exists {
                condition: Box::new(QueryFilter::And {
                    conditions: vec![
                        in_field("kind", &["exec/started"]),
                        QueryFilter::Compare {
                            left: QueryOperand::Field {
                                path: "data.task_id".into(),
                            },
                            comparison: QueryComparison::Eq,
                            right: QueryOperand::Outer {
                                path: "data.task_id".into(),
                            },
                        },
                        QueryFilter::Compare {
                            left: QueryOperand::Field {
                                path: "position.sequence".into(),
                            },
                            comparison: QueryComparison::Gt,
                            right: QueryOperand::Value { value: at.into() },
                        },
                    ],
                }),
            },
        ],
    };
    let unposted = read_one(
        line,
        TimelineQueryScope::Branch,
        through,
        unposted,
        QueryPick::First,
    )
    .await?;
    if let Some(event) = unposted
        && let EventKind::ExecEnded(data) = &event.kind
    {
        return Err(RpcError::app(
            -32000,
            "branch_replace_background",
            format!(
                "Background command {} has finished and has not reported to the line yet. Replace the message again once it does.",
                data.task_id
            ),
        ));
    }
    let delegation = crate::collaboration::pending_delegations(Some(at));
    let delegation = read_one(
        line,
        TimelineQueryScope::Branch,
        through,
        delegation,
        QueryPick::First,
    )
    .await?;
    if let Some(event) = delegation
        && let EventKind::CollaborationRequest(data) = &event.kind
    {
        let title = data.title.as_deref().unwrap_or(&data.prompt);
        let member = delivered_member(line, through, &event.id).await?;
        let reason = match member {
            Some(member) => format!(
                "Delegation {title} ({}) started after the point the replacement continues from and is running as member session {member}. Stop it with session.collaboration.cancel (memberSessionId {member}), then replace the message again.",
                event.id
            ),
            None => format!(
                "Delegation {title} ({}) started after the point the replacement continues from and has not been delivered to a member yet. Stop the line with session.stop, then replace the message again.",
                event.id
            ),
        };
        return Err(RpcError::app(-32000, "branch_replace_delegation", reason));
    }
    Ok(())
}

async fn delivered_member(
    line: &Line,
    through: u64,
    request: &str,
) -> Result<Option<String>, RpcError> {
    let filter = QueryFilter::And {
        conditions: vec![
            in_field("kind", &["collaboration/delivered"]),
            QueryFilter::Compare {
                left: QueryOperand::Field {
                    path: "data.op_event_id".into(),
                },
                comparison: QueryComparison::Eq,
                right: QueryOperand::Value {
                    value: request.into(),
                },
            },
        ],
    };
    let delivered = read_one(
        line,
        TimelineQueryScope::Branch,
        through,
        filter,
        QueryPick::Last,
    )
    .await?;
    Ok(delivered.and_then(|event| match &event.kind {
        EventKind::CollaborationDelivered(data) => match &data.delivery {
            CollaborationDelivery::Ok { session_id, .. } => Some(session_id.clone()),
            CollaborationDelivery::Error { .. } => None,
        },
        _ => None,
    }))
}
