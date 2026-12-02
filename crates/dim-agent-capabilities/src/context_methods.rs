//! `sessionMethods["session.context"]`: manual compaction and the usage
//! query, exposed from their owners (ContextCompaction §4.1).
use crate::{
    methods::{Interruption, MethodCall, MethodDecl, RpcError, SessionMethods, params, reply},
    timeline_tree::TimelineTree,
};
use dim_agent_runtime::{
    LineCall, Names, QueryFilter, QueryOperand, QueryOutput, QueryPage, QuerySelect, QuerySpec,
    QueryValue, RouteError, SessionScope, TimelineQuery, TimelineQueryScope,
};
use dim_agent_types::*;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde_json::{Value, json};
use std::{num::NonZeroU64, sync::Arc};
use tokio_util::sync::CancellationToken;

pub const NAMESPACE: &str = "session.context";

pub struct ContextMethodsPlugin {
    tree: Key<TimelineTree>,
    scope: Key<SessionScope>,
    methods: Key<SessionMethods>,
}
impl ContextMethodsPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            tree: names.key()?,
            scope: names.key()?,
            methods: names.key()?,
        })
    }
}
impl DynPlugin for ContextMethodsPlugin {
    fn name(&self) -> &str {
        "ContextMethods"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.tree.erase(), self.scope.erase(), self.methods.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let tree = ctx.require_at(&self.tree)?;
            let scope = ctx.require_at(&self.scope)?;
            let methods = ctx.require_at(&self.methods)?;
            methods.register(
                ctx,
                NAMESPACE,
                vec![
                    MethodDecl::new("session.context.compact", true, Interruption::Report),
                    MethodDecl::new("session.context.usage", false, Interruption::Report),
                ],
                Arc::new(move |call, cancel, _| {
                    let MethodCall {
                        method,
                        params: value,
                        ..
                    } = call;
                    let tree = tree.clone();
                    let scope = scope.clone();
                    Box::pin(async move {
                        #[derive(serde::Deserialize)]
                        #[serde(rename_all = "camelCase")]
                        struct Params {
                            branch_id: String,
                        }
                        let Params { branch_id } = params(value)?;
                        match method.as_str() {
                            "session.context.compact" => {
                                compact(&tree, &scope, &branch_id, &cancel).await
                            }
                            _ => usage(&scope, &branch_id, cancel).await,
                        }
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}
/// Writes `context/compact`, or joins the outstanding command, and waits for
/// the result that carries that command.
async fn compact(
    tree: &TimelineTree,
    scope: &SessionScope,
    branch_id: &str,
    cancel: &CancellationToken,
) -> Result<Value, RpcError> {
    let command: u64 = serde_json::from_value(
        scope
            .line_call(LineCall::new(branch_id, "agentLoop", "compact", vec![]))
            .await?
            .unwrap_or_default(),
    )
    .map_err(|error| RpcError::app(-32603, "compaction", error.to_string()))?;
    let mut after = command;
    loop {
        let head = published_head(scope, branch_id).await?;
        if head > after {
            let result = tree
                .read(
                    branch_id.to_owned(),
                    TimelineQuery {
                        scope: TimelineQueryScope::Branch,
                        include_publishing: false,
                        from: Some(TimelinePosition {
                            branch_id: branch_id.to_owned(),
                            sequence: after + 1,
                        }),
                        through: Some(head),
                        query: QuerySpec {
                            filter: Some(QueryFilter::And {
                                conditions: vec![
                                    QueryFilter::In {
                                        value: QueryOperand::Field {
                                            path: "kind".into(),
                                        },
                                        values: vec!["context/compaction".into()],
                                    },
                                    QueryFilter::In {
                                        value: QueryOperand::Field {
                                            path: "data.command".into(),
                                        },
                                        values: vec![json!(command)],
                                    },
                                ],
                            }),
                            select: QuerySelect::Fields {
                                fields: vec![
                                    "position.sequence".into(),
                                    "data.status".into(),
                                    "data.reason".into(),
                                    "data.error".into(),
                                ],
                            },
                            group_by: vec![],
                            pick: None,
                            order_by: vec![],
                        },
                        page: Some(QueryPage {
                            limit: NonZeroU64::MIN,
                            after: None,
                        }),
                    },
                )
                .await?;
            let QueryOutput::Rows { rows } = result.result else {
                unreachable!("field selection returns rows")
            };
            if let Some(row) = rows.into_iter().next() {
                let [
                    QueryValue::Value { value: sequence },
                    QueryValue::Value {
                        value: Value::String(status),
                    },
                    reason,
                    error,
                ] = row.values.as_slice()
                else {
                    unreachable!("compaction has a sequence and status")
                };
                return match status.as_str() {
                    "completed" => reply(json!({"status": "completed", "sequence": sequence})),
                    "skipped" => {
                        let QueryValue::Value { value: reason } = reason else {
                            unreachable!("skipped compaction has a reason")
                        };
                        reply(json!({"status": "skipped", "reason": reason}))
                    }
                    "failed" => {
                        let QueryValue::Value {
                            value: Value::String(error),
                        } = error
                        else {
                            unreachable!("failed compaction has an error")
                        };
                        Err(RpcError::app(-32000, "compaction_failed", error.clone()))
                    }
                    "cancelled" => {
                        let QueryValue::Value {
                            value: Value::String(reason),
                        } = reason
                        else {
                            unreachable!("cancelled compaction has a reason")
                        };
                        Err(RpcError::app(
                            -32000,
                            "compaction_cancelled",
                            reason.clone(),
                        ))
                    }
                    _ => unreachable!("compaction status follows the event contract"),
                };
            }
            after = head;
        }
        tokio::select! {
            result = scope.line_call(LineCall::new(
                branch_id,
                "timelineContext",
                "waitPublished",
                vec![json!(after.saturating_add(1))],
            )) => {
                if result.is_err() {
                    return Err(RpcError::closed());
                }
            }
            _ = cancel.cancelled() => return Err(RpcError::interrupted()),
        }
    }
}

/// The line's published head, through the line's own Timeline face.
async fn published_head(scope: &SessionScope, branch_id: &str) -> Result<u64, RpcError> {
    serde_json::from_value(
        scope
            .line_call(LineCall::new(branch_id, "timeline", "sequence", vec![]))
            .await?
            .unwrap_or_default(),
    )
    .map_err(|error| RpcError::app(-32603, "sequence", error.to_string()))
}

async fn usage(
    scope: &SessionScope,
    branch_id: &str,
    cancel: CancellationToken,
) -> Result<Value, RpcError> {
    let call = scope.line_call(LineCall::new(
        branch_id,
        "contextPreparation",
        "usageNow",
        vec![],
    ));
    let reply_or_cancel = tokio::select! {
        reply = call => reply,
        _ = cancel.cancelled() => return Err(RpcError::interrupted()),
    };
    match reply_or_cancel.and_then(|reply| {
        serde_json::from_value::<crate::context_preparation::ContextUsage>(
            reply.unwrap_or_default(),
        )
        .map_err(|error| dim_agent_runtime::RouteError::Owner {
            name: "contextUsage".into(),
            code: None,
            message: error.to_string(),
            data: None,
            reloading: false,
        })
    }) {
        Ok(usage) => reply(usage),
        Err(RouteError::Owner {
            data: Some(data), ..
        }) => {
            use crate::context_preparation::ContextUsageErrorKind as Kind;
            let error: crate::context_preparation::ContextUsageError =
                serde_json::from_value((*data).clone())
                    .map_err(|error| RpcError::app(-32603, "context_usage", error.to_string()))?;
            Err(match error.kind {
                Kind::NotReady => RpcError::app(-32000, "context_usage_unavailable", error.message),
                Kind::NotConfigured => {
                    RpcError::app(-32000, "context_not_configured", error.message)
                }
                Kind::Model => RpcError::app(-32000, "context_model_failed", error.message),
                Kind::Read => RpcError::app(-32603, "context_read_failed", error.message),
            })
        }
        Err(error) => Err(error.into()),
    }
}
