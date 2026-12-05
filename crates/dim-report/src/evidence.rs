use dim_agent_capabilities::{methods::RpcError, timeline_tree::TimelineTree};
use dim_agent_runtime::{
    AgentError, QueryEvent, QueryFilter, QueryOperand, QueryOutput, QueryPage, QuerySelect,
    QuerySpec, TimelineQuery, TimelineQueryScope,
};
use dim_agent_types::{
    AgentEvent, BranchCreateFailedData, DEFAULT_BRANCH_ID, EventKind, ModelId, ModelOutputOutcome,
    TimelinePosition, TurnOutcome,
};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::num::NonZeroU64;
use uuid::Uuid;

const CANDIDATES: u64 = 32;
const NEARBY: usize = 16;
const KINDS: &[&str] = &[
    "step/model-output-end",
    "turn/start",
    "turn/end",
    "branch/create-failed",
    "branch/start",
    "branch/resume",
    "branch/end",
    "branch/ended",
];
const ACTIVITY_KINDS: &[&str] = &["step/model-start", "step/tool-start", "step/tool-completed"];

#[derive(Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(super) enum ErrorReference {
    Observed {
        observed: Observed,
    },
    Timeline {
        branch_id: String,
        sequence: u64,
        observed: Observed,
    },
}

impl ErrorReference {
    pub(super) async fn capture(
        self,
        tree: Option<&TimelineTree>,
    ) -> Result<(Snapshot, Option<ModelId>), RpcError> {
        let (observed, branch, timeline) = match self {
            Self::Observed { observed } => {
                // A report raised without a reference reads the line the
                // Session's conversation is on; a provider without a Session
                // has none, and reads the root (design §9, §15).
                let branch = match tree {
                    Some(tree) => tree.directory().default,
                    None => DEFAULT_BRANCH_ID.to_owned(),
                };
                (observed, branch, Err(Missing::NoReference))
            }
            Self::Timeline {
                branch_id,
                sequence,
                observed,
            } => {
                let tree = tree.ok_or_else(|| RpcError::invalid("Expected an observed error"))?;
                if branch_id.is_empty() || branch_id.len() > 128 || sequence == 0 {
                    return Err(RpcError::invalid("Invalid failure reference"));
                }
                let timeline = read(tree, &branch_id, sequence, observed.operation).await;
                (observed, branch_id, timeline)
            }
        };
        if !valid_client_label(&observed.client_version) {
            return Err(RpcError::invalid("Invalid client version"));
        }
        let client_version = Some(observed.client_version.clone());
        let default_model = match tree {
            Some(tree) => adopted_model(tree, &branch).await,
            None => None,
        };
        Ok((
            Snapshot {
                error: Some(observed.into()),
                timeline,
                client_version,
                conversation: Default::default(),
            },
            default_model,
        ))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Observed {
    operation: Operation,
    code: Option<String>,
    #[serde(with = "dim_agent_capabilities::timestamp")]
    observed_at: Timestamp,
    client_version: String,
}

pub(super) fn valid_client_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 128
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+' | b'_'))
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Operation {
    SessionRead,
    SessionFork,
    BranchCreate,
    ModelGeneration,
}

impl Operation {
    fn summary(self) -> &'static str {
        match self {
            Self::SessionRead => "Could not read conversation state",
            Self::SessionFork => "Could not fork the conversation",
            Self::BranchCreate => "Could not create the branch",
            Self::ModelGeneration => "Model generation failed",
        }
    }

    fn code(self, received: Option<&str>) -> &'static str {
        let registered: &[&str] = match self {
            Self::SessionRead => &[
                "session_closed",
                "session_build_failed",
                "session_protocol_version",
                "session_invalid_input",
                "branch_ended",
            ],
            Self::SessionFork | Self::BranchCreate => &[
                "session_closed",
                "session_invalid_input",
                "branch_ended",
                "operation_interrupted",
            ],
            Self::ModelGeneration => &[],
        };
        registered
            .iter()
            .copied()
            .find(|code| Some(*code) == received)
            .unwrap_or("operation_failed")
    }

    fn matches_failure(self, kind: &EventKind) -> bool {
        match (self, kind) {
            (
                Self::BranchCreate,
                EventKind::BranchCreateFailed(BranchCreateFailedData::Failed { .. }),
            ) => true,
            (Self::ModelGeneration, EventKind::ModelOutputEnd(end)) => {
                matches!(end.outcome, ModelOutputOutcome::Failed { .. })
            }
            _ => false,
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CapturedError {
    operation: Operation,
    pub(super) summary: &'static str,
    #[serde(with = "dim_agent_capabilities::timestamp")]
    pub(super) observed_at: Timestamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) code: Option<&'static str>,
}

impl From<Observed> for CapturedError {
    fn from(observed: Observed) -> Self {
        Self {
            operation: observed.operation,
            summary: observed.operation.summary(),
            observed_at: observed.observed_at,
            code: Some(observed.operation.code(observed.code.as_deref())),
        }
    }
}

pub(super) struct Snapshot {
    pub(super) error: Option<CapturedError>,
    pub(super) timeline: Result<TimelineEvidence, Missing>,
    /// The label the reporting client sent for itself, when it sent one: a
    /// comparison with the daemon's own label is what a report shows.
    pub(super) client_version: Option<String>,
    pub(super) conversation: crate::conversation::Conversation,
}

impl Snapshot {
    pub(super) async fn capture_session(
        session: &crate::draft::Session,
        client_version: Option<String>,
    ) -> (Self, Option<ModelId>) {
        let tree = &session.tree;
        let default = tree.directory().default;
        let conversation_through = tree.line(default.clone()).ok().map(|entry| entry.head);
        let mut conversation = Default::default();
        let timeline = match conversation_through {
            Some(through) => read_window(
                tree,
                &default,
                through,
                &[
                    "step/model-start",
                    "step/tool-start",
                    "step/tool-completed",
                    "input/message",
                    "input/consumed",
                    "step/text",
                    "step/model-content",
                ],
            )
            .await
            .map(|(events, truncated)| {
                let (recent, truncated) = excerpt(&events, truncated, true);
                conversation = crate::conversation::select(&events, &session.id, &session.home);
                TimelineEvidence::Recent { recent, truncated }
            })
            .map_err(|_| Missing::ReadFailed),
            None => Err(Missing::ReadFailed),
        };
        let model = adopted_model(tree, &default).await;
        (
            Self {
                error: None,
                timeline,
                client_version,
                conversation,
            },
            model,
        )
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ConversationExcerpt {
    pub(super) role: &'static str,
    pub(super) sequence: u64,
    pub(super) text: String,
}

async fn adopted_model(tree: &TimelineTree, line: &str) -> Option<ModelId> {
    let configuration = tree
        .adopted_configuration(line.to_owned(), None)
        .await
        .ok()?
        .configuration?;
    Some(ModelId {
        provider_id: configuration.provider_id,
        model_id: configuration.model_id,
    })
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Missing {
    NoReference,
    FailureUnavailable,
    ReadFailed,
    Omitted,
}

#[derive(Clone, Serialize)]
#[serde(untagged)]
pub(super) enum TimelineEvidence {
    Failure {
        failure: Record,
        nearby: Vec<Record>,
        #[serde(skip_serializing_if = "Option::is_none")]
        correlation: Option<Correlation>,
        truncated: bool,
    },
    Recent {
        recent: Vec<Record>,
        truncated: bool,
    },
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Record {
    kind: &'static str,
    timestamp_ms: u64,
    sequence: u64,
    outcome: &'static str,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Correlation {
    #[serde(skip_serializing_if = "Option::is_none")]
    event_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    turn_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_id: Option<Uuid>,
}

fn project(event: &AgentEvent, include_completed_model: bool) -> Option<Record> {
    let outcome = match &event.kind {
        EventKind::ModelOutputEnd(end) => match end.outcome {
            ModelOutputOutcome::Failed { .. } => "failed",
            ModelOutputOutcome::Cancelled { .. } => "cancelled",
            ModelOutputOutcome::Completed { .. } if include_completed_model => "completed",
            ModelOutputOutcome::Completed { .. } => return None,
        },
        EventKind::TurnEnd(end) => match end.outcome {
            TurnOutcome::Failed { .. } => "failed",
            TurnOutcome::Cancelled { .. } => "cancelled",
            TurnOutcome::Completed { .. } => "completed",
        },
        EventKind::BranchCreateFailed(BranchCreateFailedData::Failed { .. }) => "failed",
        EventKind::BranchCreateFailed(BranchCreateFailedData::Cancelled { .. }) => "cancelled",
        EventKind::TurnStart(_)
        | EventKind::BranchStart(_)
        | EventKind::ModelStart(_)
        | EventKind::ToolStart(_) => "started",
        EventKind::ToolCompleted(end) if end.result.is_error == Some(true) => "failed",
        EventKind::ToolCompleted(_) => "completed",
        EventKind::BranchResume(_) => "resumed",
        EventKind::BranchEnd(_) | EventKind::BranchEnded(_) => "ended",
        _ => return None,
    };
    let kind = KINDS
        .iter()
        .chain(ACTIVITY_KINDS)
        .copied()
        .find(|kind| *kind == event.kind.key())?;
    Some(Record {
        kind,
        timestamp_ms: event.create_at,
        sequence: event.sequence,
        outcome,
    })
}

async fn read(
    tree: &TimelineTree,
    branch: &str,
    sequence: u64,
    operation: Operation,
) -> Result<TimelineEvidence, Missing> {
    let (mut events, truncated) =
        read_window(tree, branch, sequence, &[])
            .await
            .map_err(|error| match error {
                AgentError::UnknownBranch(_) | AgentError::InvalidInput(_) => {
                    Missing::FailureUnavailable
                }
                _ => Missing::ReadFailed,
            })?;
    let anchor = events.pop().ok_or(Missing::FailureUnavailable)?.event;
    if anchor.sequence != sequence || !operation.matches_failure(&anchor.kind) {
        return Err(Missing::FailureUnavailable);
    }
    let failure = project(&anchor, false).ok_or(Missing::FailureUnavailable)?;
    let (turn_id, request_id) = match &anchor.kind {
        EventKind::ModelOutputEnd(end) => (
            Uuid::parse_str(&end.turn_id).ok(),
            Uuid::parse_str(&end.request_id).ok(),
        ),
        _ => (None, None),
    };
    let event_id = Uuid::parse_str(&anchor.id).ok();
    let correlation =
        (event_id.is_some() || turn_id.is_some() || request_id.is_some()).then_some(Correlation {
            event_id,
            turn_id,
            request_id,
        });
    let (nearby, truncated) = excerpt(&events, truncated, false);
    Ok(TimelineEvidence::Failure {
        failure,
        nearby,
        correlation,
        truncated,
    })
}

async fn read_window(
    tree: &TimelineTree,
    branch: &str,
    through: u64,
    extra_kinds: &[&str],
) -> Result<(Vec<QueryEvent>, bool), AgentError> {
    if through == 0 {
        return Ok((Vec::new(), false));
    }
    let from = through.saturating_sub(CANDIDATES - 1).max(1);
    let result = tree
        .read(
            branch.to_owned(),
            TimelineQuery {
                scope: TimelineQueryScope::Branch,
                from: Some(TimelinePosition {
                    branch_id: branch.to_owned(),
                    sequence: from,
                }),
                through: Some(through),
                include_publishing: false,
                query: QuerySpec {
                    filter: Some(QueryFilter::In {
                        value: QueryOperand::Field {
                            path: "kind".into(),
                        },
                        values: KINDS
                            .iter()
                            .chain(extra_kinds)
                            .map(|kind| (*kind).into())
                            .collect(),
                    }),
                    select: QuerySelect::Events,
                    group_by: vec![],
                    pick: None,
                    order_by: vec![],
                },
                page: Some(QueryPage {
                    limit: NonZeroU64::new(CANDIDATES).unwrap(),
                    after: None,
                }),
            },
        )
        .await?;
    let QueryOutput::Events { events } = result.result else {
        unreachable!("event selection returns events");
    };
    Ok((events, from > 1))
}

fn excerpt(
    events: &[QueryEvent],
    truncated: bool,
    include_completed_model: bool,
) -> (Vec<Record>, bool) {
    let mut records: Vec<_> = events
        .iter()
        .filter_map(|row| project(&row.event, include_completed_model))
        .collect();
    let omitted = records.len().saturating_sub(NEARBY);
    records.drain(..omitted);
    (records, truncated || omitted > 0)
}
