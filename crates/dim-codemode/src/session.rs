use crate::{CODEMODE_TOOL, branch::RunProgram};
use dim_agent_capabilities::{
    host::{HostError, HostFuture, ToolExecutionContext},
    tool_registry::{ToolContribution, ToolHandler, ToolRegistry, definition},
};
use dim_agent_runtime::{LineCall, Names, RouteError, SessionScope};
use dim_agent_types::{ToolCall, ToolResult, ToolSource};
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis::{Ctx, Error};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

const DESCRIPTION: &str = "Run a raw JavaScript async function body in a fresh context. Top-level await and return are supported.

Give every program a title: one short line, at most 20 characters, saying what it does. The transcript shows it instead of `Ran code`, so write it for the person watching.

All tools are listed and called with the `codemode` tool. This request declares only `codemode` at the top level, plus `skill` when that tool is available. Every other tool is not declared at the top level; call it inside the program with tools.call(name, args). A top-level call to one of those tools fails with `Unknown tool`.

Discover, inspect, and call tools through `tools`:
- Start with `tools.search(query, { type?, cursor?, limit? })` when you know the capability you need. Remember that an empty or partial search does not prove a capability is absent—tools may use different wording or another language—so fall back to `tools.list({ type?, cursor? })` (following `nextCursor` while `hasMore` is true) before concluding something is unavailable. You can narrow either call with `type` (`\"builtin\"`, `\"mcp\"`, `\"extension\"`), for example `type: \"mcp\"` for external or client-attached tools.
- Both `tools.search` and `tools.list` return full descriptions for choosing the right tool, without input schemas. Before calling any tool, always fetch its `inputSchema` with `tools.schema(name | names[])` rather than guessing parameters from memory or prose, then invoke `tools.call(name, args)`.

tools.search(query, options?) -> {tools: [{name, type, server?, originalName?, temporary?, description}], total, returned, hasMore, nextCursor}
tools.list(options?) -> {tools: [{name, type, server?, originalName?, temporary?, description}], total, returned, hasMore, nextCursor}
tools.schema(name | names[]) -> [{name, inputSchema}]
tools.call(name, args) -> the whole tool result
  args is a JSON object.
  {content, structuredContent?, isError?, and other optional fields}: content is a string or content blocks, structuredContent is the tool's structured data; neither replaces the other.
  Returning an unmodified result, even inside arrays or objects, outputs only {content}.
  For the value alone, use return (await tools.call(name, args)).content
  For structured data, select fields from result.structuredContent explicitly.
  A failed tool throws ToolCallError with code, message and optional data. Catch only expected probe failures.
  Use Promise.all for independent reads and await edits before tests.
  codemode cannot call itself.

When a program spans several tools or feeds a count, sum, or comparison, compute the result in JavaScript and return a named object whose fields keep each value with its source; do not return a positional array of raw child results for a later step to tally.

No Node, filesystem, network, timers or console. The only host surface is `tools`.
Return a JSON-serializable value; undefined becomes null. Do not JSON.stringify.
Only the outer return enters model context. Its JSON must fit the UTF-8 byte limit before images are restored.
For images, use `return result` on an unmodified tool result or `return result.content` for its block array. Only top-level block arrays and {content: blocks} alone pass images through. Each image must exactly match an image block delivered by a successful tools.call in this program. With a match, text blocks become text and unmatched items stay JSON text. Otherwise the whole return stays JSON text.";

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
            ToolRegistry::register_contribution(
                &tools,
                ctx,
                ToolContribution {
                    definition: codemode_definition(),
                    handler: Arc::new(CodeModeTool { identity }),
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
                "title": {
                    "type": "string",
                    "description": "One short line, at most 20 characters, saying what the program does; the transcript shows it instead of `Ran code`."
                },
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
    #[allow(
        dead_code,
        reason = "the call's Timeline input carries the label to clients; the handler never reads it"
    )]
    title: Option<String>,
}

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
            if cancel.is_cancelled() {
                return Err(HostError::Cancelled("Code Mode program cancelled".into()));
            }
            let input: CodeModeInput =
                serde_json::from_value(serde_json::Value::Object(call.input)).map_err(|error| {
                    HostError::failed(format!("Invalid codemode arguments: {error}"))
                })?;
            let line = context.branch_id.clone();
            let request = RunProgram {
                outer_call_id: call.id,
                code: input.code,
                context,
            };
            let reply = self
                .identity
                .line_call(LineCall::new(
                    line,
                    "codeModeLine",
                    "run",
                    vec![serde_json::to_value(&request).expect("Code Mode request is data")],
                ))
                .await
                .map_err(routed)?;
            serde_json::from_value::<ToolResult>(reply.unwrap_or_default())
                .map_err(|error| HostError::failed(error.to_string()))
        })
    }
}

fn routed(error: RouteError) -> HostError {
    match error {
        RouteError::NoLine { .. } | RouteError::LineEnded { .. } | RouteError::NoService { .. } => {
            HostError::failed("Code Mode is not available on the calling line")
        }
        RouteError::Owner {
            code: Some(code),
            message,
            ..
        } if code == "cancelled" => HostError::Cancelled(message),
        RouteError::Owner { message, .. } => HostError::failed(message),
        other => HostError::failed(other.to_string()),
    }
}
