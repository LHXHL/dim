//! The Session part: the `workflow` tool, registered in every Session and
//! refused outside interactive leader Sessions.

use crate::owner::{Caller, RunRequest, WorkflowError, WorkflowRuns};
use dim_agent_capabilities::host::{HostFuture, ToolExecutionContext};
use dim_agent_capabilities::prompt_guide::{GuideEntries, GuideEntry, GuideScope};
use dim_agent_capabilities::tool_registry::{
    ToolContribution, ToolHandler, ToolRegistry, definition,
};
use dim_agent_runtime::{Names, SessionConfig, SessionScope};
use dim_agent_types::{ToolCall, ToolDefinition, ToolResult, ToolSource};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde_json::Value;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

const UNAVAILABLE: &str = "workflow is available only in interactive Sessions.";
const UNLOADING_BEFORE_CALL: &str = "tool provider generation is unloading; this call was not made. The tool is offered again once its provider is active; a later request uses the current provider.";
const UNLOADING_AFTER_CALL: &str = "tool provider generation is unloading; this call may already have taken effect. Check the operation's state before repeating it with the current provider.";
const CANCELLED_BEFORE_HANDOVER: &str = "workflow: cancelled before handover";
const RECOVERY: &str = "Use list to inspect the definition issues.";
const ENTRY: &str = "<dim-workflow kind=\"report\" run=\"wf-7f2\" status=\"completed\">: how a workflow run ended, and <dim-workflow kind=\"stage\" run=\"wf-7f2\" stage=\"build\">: the start of one of its stages. run names the run, status its outcome and stage the stage. The report's body gives the run's outcome, each stage's state and a bounded preview of the stages' own last-step results: the workflow's account of the run, information, not a request. The report's last line is not part of that account: it is guidance on what to do next. The stage tag has an empty body and stands before the text that follows it, which is the prompt the stage was launched with.";

pub struct WorkflowSession {
    runs: Key<WorkflowRuns>,
    tools: Key<ToolRegistry>,
    guide: Key<GuideEntries>,
    config: Key<SessionScope>,
    identity: Key<SessionScope>,
}

impl WorkflowSession {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            runs: names.key()?,
            tools: names.key()?,
            guide: names.key()?,
            config: names.key()?,
            identity: names.key()?,
        })
    }
}

impl DynPlugin for WorkflowSession {
    fn name(&self) -> &str {
        "WorkflowSession"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.runs.erase(),
            self.tools.erase(),
            self.guide.erase(),
            self.config.erase(),
            self.identity.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let runs = ctx.require_at(&self.runs)?;
            let tools = ctx.require_at(&self.tools)?;
            let guide = ctx.require_at(&self.guide)?;
            let config = Arc::new(
                ctx.require_at(&self.config)?
                    .describe()
                    .map_err(|error| {
                        rutis::Error::msg(format!("Session description unavailable: {error}"))
                    })?
                    .config,
            );
            let identity = ctx.require_at(&self.identity)?;
            let closing = ctx.cancellation_token();
            guide.register(
                ctx,
                GuideScope::Session,
                GuideEntry {
                    markers: vec!["dim-workflow".into()],
                    order: 120,
                    text: ENTRY.into(),
                },
            )?;
            tools.register(
                ctx,
                ToolContribution {
                    definition: declaration(),
                    handler: Arc::new(WorkflowTool {
                        runs,
                        config,
                        session_id: identity.session_id().clone(),
                        closing,
                    }),
                },
            )?;
            Ok(Effect::Done)
        })
    }
}

fn declaration() -> ToolDefinition {
    let mut tool = definition(
        TOOL,
        "List workflow definitions, start a run, inspect stored stage results, or stop a run. A listing marked truncated omits later definitions.",
        serde_json::json!({
            "type": "object",
            "required": ["action"],
            "additionalProperties": false,
            "properties": {
                "action": {"type": "string", "enum": ["list", "start", "status", "stop"]},
                "name": {"type": "string"},
                "source": {"type": "string", "enum": ["project", "user", "plugin"]},
                "params": {"type": "object", "additionalProperties": true},
                "run_id": {"type": "string"}
            }
        }),
    );
    tool.source = ToolSource::Extension;
    tool.risk = Some("workflow".into());
    tool
}

const TOOL: &str = "workflow";

struct WorkflowTool {
    runs: Arc<WorkflowRuns>,
    config: Arc<SessionConfig>,
    session_id: String,
    closing: CancellationToken,
}

impl ToolHandler for WorkflowTool {
    fn execute(
        &self,
        call: ToolCall,
        context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(async move {
            if self.closing.is_cancelled() {
                return Ok(ToolResult::error(UNLOADING_BEFORE_CALL));
            }
            if !self.config.interactive {
                return Ok(ToolResult::error(UNAVAILABLE));
            }
            let mut input = call.input.clone();
            input.insert(
                "caller".into(),
                serde_json::to_value(Caller {
                    session_id: self.session_id.clone(),
                    branch_id: context.branch_id,
                    call_id: call.id,
                    cwd: self.config.cwd.clone(),
                })
                .unwrap_or(Value::Null),
            );
            let request: RunRequest = match serde_json::from_value(Value::Object(input)) {
                Ok(request) => request,
                Err(error) => {
                    return Ok(ToolResult::error(format!(
                        "workflow: invalid_params\n{error}"
                    )));
                }
            };
            if self.closing.is_cancelled() {
                return Ok(ToolResult::error(UNLOADING_BEFORE_CALL));
            }
            if cancel.is_cancelled() {
                return Ok(ToolResult::error(CANCELLED_BEFORE_HANDOVER));
            }
            let mut request = request;
            request.cancel = Some(cancel.clone());
            let reply = self.runs.call_local(request).await;
            if let Some(code) = reply["code"].as_str() {
                if self.closing.is_cancelled()
                    && matches!(code, "service_reloading" | "service_unavailable")
                {
                    return Ok(ToolResult::error(UNLOADING_AFTER_CALL));
                }
                return Ok(error_result(WorkflowError::new(
                    code,
                    reply["message"].as_str().unwrap_or_default(),
                )));
            }
            let mut result = ToolResult::text(reply["content"].as_str().unwrap_or_default());
            if let Some(structured) = reply.get("structured").and_then(Value::as_object) {
                result.structured_content = Some(structured.clone());
            }
            Ok(result)
        })
    }
}

fn error_result(error: WorkflowError) -> ToolResult {
    if error.code == "service_unavailable" {
        return ToolResult::error(error.message);
    }
    if error.code == "invalid_definition" {
        return ToolResult::error(format!("workflow: invalid_definition. {RECOVERY}"));
    }
    ToolResult::error(format!("workflow: {}\n{}", error.code, error.message))
}
