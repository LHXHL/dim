//! Goal's Session part (Goal.md "Own contract"): the commands' entry points.
//! `session.goal.*` and the `goal_update` tool write one command input to the
//! named line through that line's input owner, and `session.goal.get` reads the
//! value the line's goal owner publishes. The entry composes no record, holds
//! no branch state and answers no history: an ended line has no live owner.

use crate::branch::GoalLine;
use crate::text::{self, OBJECTIVE_LIMIT, SUMMARY_LIMIT};
use dim_agent_capabilities::{
    host::{HostFuture, ToolExecutionContext},
    methods::{Interruption, MethodCall, MethodDecl, RpcError, SessionMethods, reply},
    prompt_guide::{GuideEntries, GuideEntry, GuideScope},
    timeline_tree::TimelineTree,
    tool_registry::{ToolContribution, ToolHandler, ToolRegistry},
};
use dim_agent_runtime::{
    BranchDirectoryState, Names, RouteError, SessionScope, TimelineContext, line_owner,
};
use dim_agent_types::{InputMessageData, ToolCall, ToolDefinition, ToolResult, ToolSource};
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

/// The `branch_ended` refusal: the line the call names no longer takes input.
fn branch_ended(line: &str) -> RpcError {
    RpcError::app(
        -32000,
        "branch_ended",
        format!("Line {line} has ended. Read it to see what it did."),
    )
}

/// What a routed write's refusal means to the entry (Goal.md "Errors"): a line
/// that is gone has ended, and a closing Session closes the call.
fn write_error(line: &str, error: RouteError) -> RpcError {
    match error {
        RouteError::NoLine { .. } | RouteError::LineEnded { .. } => branch_ended(line),
        RouteError::SessionClosing(_) => RpcError::closed(),
        other => RpcError::from(other),
    }
}

/// What a routed read's refusal means to the entry: the line has no live goal
/// owner, which the client shows as no goal and reads from history instead.
fn read_error(error: RouteError) -> RpcError {
    match error {
        RouteError::NoLine { .. } | RouteError::LineEnded { .. } => RpcError::reloading(),
        RouteError::SessionClosing(_) => RpcError::closed(),
        other => RpcError::from(other),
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
                Arc::new(move |call, _cancel, _progress| {
                    let MethodCall { method, params, .. } = call;
                    let owner = owner.clone();
                    Box::pin(async move { owner.call(&method, params).await })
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
    /// conversation is on (Goal.md "Caller example").
    fn branch_of(&self, params: &Value) -> Result<String, RpcError> {
        match named_branch(params)? {
            Some(branch) => Ok(branch),
            None => Ok(self.tree.directory().default),
        }
    }

    async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        let line = self.branch_of(&params)?;
        if method == "session.goal.get" {
            let goal = line_owner::<GoalLine>(&self.identity, &line).map_err(read_error)?;
            return reply(goal.read().await.map_err(RpcError::from)?);
        }
        // A write goes to a line that still takes one.
        let entry = self.tree.line(line.clone()).map_err(RpcError::from)?;
        if entry.state != BranchDirectoryState::Open {
            return Err(branch_ended(&line));
        }
        let input = command(method, &line, &params)?;
        let context = line_owner::<TimelineContext>(&self.identity, &line)
            .map_err(|error| write_error(&line, error))?;
        let write = context.input(input).await.map_err(RpcError::from)?;
        reply(json!({"sequence": write.event.sequence}))
    }
}

/// The command input one method asks for. The input carries Goal's `dim-goal`
/// marker, so the line's owner states the change from the input it consumes.
fn command(method: &str, line: &str, params: &Value) -> Result<InputMessageData, RpcError> {
    let op = method
        .strip_prefix("session.goal.")
        .ok_or_else(|| RpcError::invalid(format!("unknown method {method}")))?;
    Ok(match op {
        "set" | "edit" => {
            let objective =
                text_value(params.get("objective"), OBJECTIVE_LIMIT).ok_or_else(|| {
                    RpcError::invalid(format!(
                        "objective must be 1 to {OBJECTIVE_LIMIT} characters"
                    ))
                })?;
            if op == "edit" {
                text::edit(line, &objective)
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
                text::set(line, &objective, judge)
            }
        }
        "pause" => text::pause(line),
        "resume" => text::resume(line),
        "clear" => text::clear(line),
        _ => return Err(RpcError::invalid(format!("unknown method {method}"))),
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

fn text_value(value: Option<&Value>, limit: usize) -> Option<String> {
    let value = value?.as_str()?;
    let length = value.chars().count();
    (length > 0 && value.trim() != "" && length <= limit).then(|| value.to_owned())
}

/// The `goal_update` tool: validate the parameters and write one report input
/// to the line the call runs on.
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
            let summary = text_value(call.input.get("summary"), SUMMARY_LIMIT);
            let (Some(status), Some(summary)) = (status, summary) else {
                return Ok(ToolResult::error(text::TOOL_INVALID));
            };
            if status != "completed" && status != "blocked" {
                return Ok(ToolResult::error(text::TOOL_INVALID));
            }
            let line = context.branch_id;
            let input = text::report(&line, status, &summary);
            let written = match line_owner::<TimelineContext>(&self.identity, &line) {
                Ok(context) => context
                    .input(input)
                    .await
                    .map(|_| ())
                    .map_err(|error| error.to_string()),
                Err(error) => Err(error.to_string()),
            };
            match written {
                Ok(_) => Ok(ToolResult::text(format!("goal_update recorded: {status}."))),
                Err(error) => Ok(ToolResult::error(error)),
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
