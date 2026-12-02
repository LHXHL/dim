use crate::{
    CODEMODE_TOOL,
    branch::{CodeModeLine, RunProgram},
};
use dim_agent_capabilities::{
    host::{HostError, HostFuture, ToolExecutionContext},
    tool_registry::{ToolContribution, ToolHandler, ToolRegistry, definition},
};
use dim_agent_runtime::{Names, RouteError, SessionScope, line_owner};
use dim_agent_types::{ToolCall, ToolResult, ToolSource};
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis::{Ctx, Error};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

const DESCRIPTION: &str = "Run a raw JavaScript async function body in a fresh context. Top-level await and return are supported.

tools.list() -> [{name, description}]
tools.describe(name) -> full declaration | undefined
tools.call(name, args) -> the whole tool result
  args is a JSON object.
  {content, structuredContent?, isError?, and other optional fields}: content is a string or content blocks, structuredContent is the tool's structured data; neither replaces the other.
  Return content unless you need the structured fields.
  A failed tool throws ToolCallError with code, message and optional data.
  Only the request's tools are callable; codemode is excluded.

No Node, filesystem, network, timers or console. The only host surface is `tools`.
Return a JSON-serializable value; undefined becomes null. Do not JSON.stringify.
The returned value becomes the outer result content, serialized as JSON.
Child results never enter the model context.";

pub struct CodeModeSessionPlugin {
    tools: Key<ToolRegistry>,
    identity: Key<SessionScope>,
}

impl CodeModeSessionPlugin {
    pub fn new(names: &Names<'_>) -> Result<Self, Error> {
        Ok(Self {
            tools: names.key()?,
            identity: names.key()?,
        })
    }
}

impl DynPlugin for CodeModeSessionPlugin {
    fn name(&self) -> &str {
        "CodeModeSession"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.tools.erase(), self.identity.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let tools = ctx.require_at(&self.tools)?;
            let identity = ctx.require_at(&self.identity)?;
            tools.register(
                ctx,
                ToolContribution {
                    definition: codemode_definition(),
                    handler: Arc::new(CodeModeTool {
                        identity: identity.clone(),
                    }),
                },
            )?;
            Ok(Effect::Done)
        })
    }
}

fn codemode_definition() -> dim_agent_types::ToolDefinition {
    let mut definition = definition(
        CODEMODE_TOOL,
        DESCRIPTION,
        json!({
            "type": "object",
            "properties": {
                "code": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Raw JavaScript async function body. Return a JSON-serializable value."
                }
            },
            "required": ["code"],
            "additionalProperties": false
        }),
    );
    definition.source = ToolSource::Extension;
    definition.risk = Some("session".into());
    definition
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CodeModeInput {
    code: String,
}

/// The `codemode` tool: resolve the line the call runs on and ask that line's
/// run owner. The Session part holds no process table and no executor object.
struct CodeModeTool {
    identity: Arc<SessionScope>,
}

impl ToolHandler for CodeModeTool {
    fn execute(
        &self,
        call: ToolCall,
        context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(async move {
            let input: CodeModeInput =
                serde_json::from_value(serde_json::Value::Object(call.input)).map_err(|error| {
                    HostError::failed(format!("Invalid codemode arguments: {error}"))
                })?;
            let line = context.branch_id.clone();
            let run =
                line_owner::<CodeModeLine>(&self.identity, &line).map_err(|error| routed(error))?;
            run.run(
                RunProgram {
                    outer_call_id: call.id,
                    code: input.code,
                    context,
                },
                cancel,
            )
            .await
            .map_err(|error| HostError::failed(error.message))
        })
    }
}

/// A line that is gone is final for that line: the tool reports it as a
/// failure the model reads.
fn routed(error: RouteError) -> HostError {
    match error {
        RouteError::NoLine { .. } | RouteError::LineEnded { .. } => {
            HostError::failed("Code Mode is not available on the calling line")
        }
        other => HostError::failed(other.to_string()),
    }
}
