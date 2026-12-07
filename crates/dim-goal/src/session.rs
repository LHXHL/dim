//! Goal's Session part (design §1, A.1, A.2): the `goal_update` tool, the
//! `session.goal.*` methods and the guide entry. It writes changes by branch
//! id through the branch part's Owner, which composes their records, and never
//! reads Goal's state to admit a change. `get` queries the committed Goal fields
//! independently of the transcript window.

use crate::branch::{Change, GoalLineFailure, TextError};
use crate::text;
use dim_agent_capabilities::{
    host::{HostFuture, ToolExecutionContext},
    methods::{Interruption, MethodCall, MethodDecl, RpcError, SessionMethods, reply},
    prompt_guide::{GuideEntries, GuideEntry, GuideScope},
    timeline_tree::TimelineTree,
    tool_registry::{ToolContribution, ToolHandler, ToolRegistry},
};
use dim_agent_runtime::{AgentError, LineCall, Names, RouteError, SessionScope};
use dim_agent_types::{ToolCall, ToolDefinition, ToolResult, ToolSource};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub struct GoalSession {
    tree: Key<TimelineTree>,
    tools: Key<ToolRegistry>,
    methods: Key<SessionMethods>,
    guide: Key<GuideEntries>,
    identity: Key<SessionScope>,
}

impl GoalSession {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            tree: names.key()?,
            tools: names.key()?,
            methods: names.key()?,
            guide: names.key()?,
            identity: names.key()?,
        })
    }
}

impl DynPlugin for GoalSession {
    fn name(&self) -> &str {
        "GoalSession"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.tree.erase(),
            self.tools.erase(),
            self.methods.erase(),
            self.guide.erase(),
            self.identity.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let tree = ctx.require_at(&self.tree)?;
            let tools = ctx.require_at(&self.tools)?;
            let methods = ctx.require_at(&self.methods)?;
            let guide = ctx.require_at(&self.guide)?;
            let identity = ctx.require_at(&self.identity)?;
            guide.register(
                ctx,
                GuideScope::Session,
                GuideEntry {
                    markers: vec!["dim-goal".into()],
                    order: 55,
                    text: text::ENTRY.into(),
                },
            )?;
            tools.register(
                ctx,
                ToolContribution {
                    definition: ToolDefinition {
                        name: "goal_update".into(),
                        description: text::TOOL_DESCRIPTION.into(),
                        input_schema: serde_json::from_value(text::tool_schema())
                            .expect("the goal_update schema is valid"),
                        source: ToolSource::Extension,
                        risk: Some("session".into()),
                        metadata: None,
                        file_changes: None,
                    },
                    handler: Arc::new(GoalUpdate {
                        identity: identity.clone(),
                    }),
                },
            )?;
            let owner = Arc::new(Owner { tree, identity });
            methods.register(
                ctx,
                "session.goal",
                ["set", "edit", "pause", "resume", "clear", "get"]
                    .into_iter()
                    .map(|name| {
                        MethodDecl::new(
                            &format!("session.goal.{name}"),
                            name != "get",
                            Interruption::Report,
                        )
                    })
                    .collect(),
                Arc::new(move |call, cancel, _progress| {
                    let MethodCall { method, params, .. } = call;
                    let owner = owner.clone();
                    Box::pin(async move {
                        if method == "session.goal.get" {
                            let id = owner.branch_of(&params)?;
                            let read = read_goal(&owner.tree, &owner.identity, id, &cancel);
                            return tokio::select! {
                                result = read => reply(result?),
                                _ = cancel.cancelled() => Err(RpcError::interrupted()),
                            };
                        }
                        owner.call(&method, params).await
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}

struct Owner {
    tree: Arc<TimelineTree>,
    identity: Arc<SessionScope>,
}

impl Owner {
    /// The line a call names: its own `branchId`, else the line the Session's
    /// conversation is on (design §9, §15).
    fn branch_of(&self, params: &Value) -> Result<String, RpcError> {
        match named_branch(params)? {
            Some(branch) => Ok(branch),
            None => Ok(self.tree.directory().default),
        }
    }

    /// A change method asks the branch part for the batch (record, trigger)
    /// and replies with the trigger's sequence; it keeps its own parameter
    /// answers and never reads the fold. The branch owner holds every caller
    /// to the same text contract (#2607).
    async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        let branch = self.branch_of(&params)?;
        // A change goes to a line that still takes one.
        if self
            .tree
            .line(branch.clone())
            .is_ok_and(|entry| entry.state != dim_agent_runtime::BranchDirectoryState::Open)
        {
            return Err(RpcError::app(
                -32000,
                "branch_ended",
                format!("Line {branch} has ended. Read it to see what it did."),
            ));
        }
        let op = method
            .strip_prefix("session.goal.")
            .ok_or_else(|| RpcError::invalid(format!("unknown method {method}")))?;
        let change = match op {
            "set" | "edit" => {
                let objective = params
                    .get("objective")
                    .and_then(Value::as_str)
                    .filter(|objective| Change::objective_error(objective).is_none())
                    .ok_or_else(|| RpcError::invalid(TextError::Objective.to_string()))?
                    .to_owned();
                if op == "edit" {
                    Change::Edit { objective }
                } else {
                    let judge = match params.get("judge") {
                        None | Some(Value::Null) => text::Judge::Model,
                        Some(Value::String(judge)) => match judge.as_str() {
                            "model" => text::Judge::Model,
                            "evaluator" => text::Judge::Evaluator,
                            _ => {
                                return Err(RpcError::invalid(
                                    "judge must be \"model\" or \"evaluator\"",
                                ));
                            }
                        },
                        Some(_) => {
                            return Err(RpcError::invalid(
                                "judge must be \"model\" or \"evaluator\"",
                            ));
                        }
                    };
                    Change::Set { objective, judge }
                }
            }
            "pause" => Change::Pause,
            "resume" => Change::Resume,
            "clear" => Change::Clear,
            _ => return Err(RpcError::invalid(format!("unknown method {method}"))),
        };
        // The branch is checked through the tree first, so a missing or ended
        // branch answers as it does to every other write.
        self.tree.line(branch.clone()).map_err(RpcError::from)?;
        let written = serde_json::to_value(&change).expect("a change is data");
        let read = goal_line(&self.identity, &branch, "change", vec![written])
            .await
            .map_err(RpcError::from)?;
        let sequence = serde_json::from_value::<u64>(read.unwrap_or_default())
            .map_err(|error| RpcError::wire(-32603, error.to_string()))?;
        reply(json!({ "sequence": sequence }))
    }
}

/// What `session.goal.get` answers for `id`: the face of a line that is open,
/// and the committed Goal of one that ended or is gone. A line the call read
/// as open, whose end commits before its routed lookup, answers the same.
async fn read_goal(
    tree: &Arc<TimelineTree>,
    identity: &Arc<SessionScope>,
    id: String,
    cancel: &CancellationToken,
) -> Result<dim_agent_types::GoalRead, AgentError> {
    match tree.line(id.clone()) {
        // A line that ended keeps no live owner: its committed Goal is read
        // from history.
        Ok(entry) if entry.state != dim_agent_runtime::BranchDirectoryState::Open => {
            crate::read::current(tree, &id, cancel).await
        }
        Ok(_) => match goal_line(identity, &id, "read", vec![]).await {
            Err(AgentError::BranchEnded(_)) => crate::read::current(tree, &id, cancel).await,
            result => result.and_then(|read| {
                serde_json::from_value::<dim_agent_types::GoalRead>(read.unwrap_or_default())
                    .map_err(|error| AgentError::fault("goalLine", error.to_string()))
            }),
        },
        Err(AgentError::UnknownBranch(_)) => crate::read::current(tree, &id, cancel).await,
        Err(error) => Err(error),
    }
}

/// One operation of `goalLine`, the branch part's data face (ADR 027): the
/// routed call reaches the face the branch's instance serves, and the reply
/// reads back as the operation's data. A face the line does not serve answers
/// as the reloading generation it replaces.
async fn goal_line(
    scope: &SessionScope,
    branch: &str,
    method: &str,
    args: Vec<Value>,
) -> Result<Option<Value>, AgentError> {
    scope
        .line_call(LineCall::new(branch, "goalLine", method, args))
        .await
        .map_err(|error| match error {
            RouteError::NoService { service } if service == "goalLine" => {
                AgentError::Reloading("Goal".into())
            }
            RouteError::Owner {
                data: Some(data), ..
            } => match serde_json::from_value::<GoalLineFailure>(*data) {
                Ok(failure) => failure.into_agent(),
                Err(error) => AgentError::fault("goalLine", error.to_string()),
            },
            error => AgentError::from(error),
        })
}

/// The branch a change names: what the call's `branchId` holds, or none when
/// the member is absent, in which case the caller names the line the Session's
/// conversation is on. A present `null` is not an omitted member.
fn named_branch(params: &Value) -> Result<Option<String>, RpcError> {
    match params.get("branchId") {
        None => Ok(None),
        Some(Value::String(branch)) if !branch.is_empty() => Ok(Some(branch.clone())),
        Some(_) => Err(RpcError::invalid("branchId must be a non-empty string")),
    }
}

/// The `goal_update` tool (A.1): validate the parameters, ask the branch part
/// for the (record, trigger) batch on the calling branch, and confirm the
/// write.
struct GoalUpdate {
    identity: Arc<SessionScope>,
}

impl ToolHandler for GoalUpdate {
    fn execute(
        &self,
        call: ToolCall,
        context: ToolExecutionContext,
        _cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(async move {
            let status = call.input.get("status").and_then(Value::as_str);
            let summary = call
                .input
                .get("summary")
                .and_then(Value::as_str)
                .filter(|summary| Change::summary_error(summary).is_none());
            let (Some(status), Some(summary)) = (status, summary) else {
                return Ok(ToolResult::error(text::TOOL_INVALID));
            };
            if status != "completed" && status != "blocked" {
                return Ok(ToolResult::error(text::TOOL_INVALID));
            }
            let change = Change::Report {
                completed: status == "completed",
                summary: summary.to_owned(),
            };
            let written = serde_json::to_value(&change).expect("a change is data");
            match goal_line(&self.identity, &context.branch_id, "change", vec![written]).await {
                Ok(_) => Ok(ToolResult::text(format!("goal_update recorded: {status}."))),
                Err(error) => Ok(ToolResult::error(error.to_string())),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::named_branch;
    use serde_json::json;

    #[test]
    fn a_named_branch_id_must_be_a_non_empty_string() {
        assert_eq!(named_branch(&json!({})).unwrap(), None);
        assert_eq!(
            named_branch(&json!({"branchId": "line"})).unwrap(),
            Some("line".to_owned())
        );
        for params in [
            json!({"branchId": null}),
            json!({"branchId": ""}),
            json!({"branchId": 7}),
            json!({"branchId": ["main"]}),
        ] {
            let error = named_branch(&params).expect_err("a non-string branchId is refused");
            assert_eq!(
                error.data.as_ref().map(|data| data.app_error.as_str()),
                Some("invalid_params"),
                "{params}"
            );
        }
    }
}
