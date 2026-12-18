use crate::{
    branch::CodeModeError,
    config::CodeModeConfig,
    discovery::{
        ListOptions, SearchOptions, list_tools, looks_like_argument_error, schema_entries,
        search_tools,
    },
};
use dim_agent_capabilities::{
    host::ToolExecutionContext,
    tool_executor::{NestedGate, ToolExecutor},
};
use dim_agent_types::{
    JsonObject, ToolCall, ToolContent, ToolContentBlock, ToolEffect, ToolResult,
};
use rquickjs::{AsyncContext, AsyncRuntime, Function, Object, Promise, prelude::*};
use serde_json::{Value, json, value::RawValue};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    io::{self, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::Semaphore,
    time::{Instant, timeout_at},
};
use tokio_util::sync::CancellationToken;

const CODEMODE_TOOL: &str = "codemode";
const EFFECTS_WARNING: &str =
    "Some child calls may have completed; check their effects before retrying.";

const RUN_PROGRAM: &str = r#"
(async function (__host, program) {
  const results = new WeakMap();
  const stringify = JSON.stringify;
  const resultText = (content) => {
    if (typeof content === "string") return content;
    if (Array.isArray(content)) {
      return content
        .map((block) => (block && (block.type === "text" || block.type === "attachment") ? block.text : ""))
        .join("\n");
    }
    return "";
  };
  const parseDiscovery = (raw) => {
    const parsed = JSON.parse(raw);
    if (parsed && typeof parsed === "object" && typeof parsed.error === "string") {
      throw new Error(parsed.error);
    }
    return parsed;
  };
  const tools = {
    list: (options) => parseDiscovery(__host.list(stringify(options ?? {}))),
    search: (query, options) =>
      parseDiscovery(__host.search(query === undefined || query === null ? "" : String(query), stringify(options ?? {}))),
    schema: (names) => {
      const requested = Array.isArray(names)
        ? names.map((item) => String(item))
        : names === undefined || names === null
          ? []
          : [String(names)];
      return JSON.parse(__host.schema(stringify(requested)));
    },
    call: async (name, args) => {
      const json = await __host.call(String(name), JSON.stringify(args ?? {}));
      const invalidate = (operation) => (...args) => {
        const changed = operation(...args);
        if (changed) handler.modified = true;
        return changed;
      };
      const handler = {
        __proto__: null,
        modified: false,
        defineProperty: invalidate(Reflect.defineProperty),
        deleteProperty: invalidate(Reflect.deleteProperty),
        setPrototypeOf: invalidate(Reflect.setPrototypeOf),
        preventExtensions: invalidate(Reflect.preventExtensions),
      };
      const value = JSON.parse(json, (_, item) =>
        item !== null && typeof item === "object" ? new Proxy(item, handler) : item
      );
      if (value.isError) {
        const error = new Error(value.message || resultText(value.content) || "tool failed");
        error.name = "ToolCallError";
        error.code = value.error || "tool_error";
        if (value.structuredContent !== undefined) error.data = value.structuredContent;
        throw error;
      }
      results.set(value, handler);
      return value;
    },
  };
  const output = await program(tools);
  return stringify(output === undefined ? null : output, (_, item) =>
    results.get(item)?.modified === false ? {content: item.content} : item
  );
})
"#;

pub(crate) async fn run_program(
    executor: Arc<ToolExecutor>,
    config: Arc<CodeModeConfig>,
    outer_call_id: String,
    code: String,
    context: ToolExecutionContext,
    cancel: CancellationToken,
) -> Result<ToolResult, CodeModeError> {
    let timeout = Duration::from_millis(config.max_runtime_ms);
    let max_calls = config.max_calls;
    let deadline = Instant::now() + timeout;

    let definitions = match executor.definitions(&context.request_id) {
        Ok(definitions) => definitions
            .into_iter()
            .filter(|tool| tool.name != CODEMODE_TOOL)
            .collect::<Vec<_>>(),
        Err(message) => return Ok(ToolResult::error(message)),
    };
    let allowed = Arc::new(
        definitions
            .iter()
            .map(|tool| tool.name.clone())
            .collect::<HashSet<_>>(),
    );
    let definitions = Arc::new(definitions);
    let calls = Arc::new(AtomicU64::new(0));
    let parallel = Arc::new(Semaphore::new(config.max_parallel_calls.max(1)));
    let child_cancel = cancel.child_token();
    let gate = match ToolExecutor::open(
        &executor,
        outer_call_id,
        context.clone(),
        child_cancel.clone(),
    ) {
        Ok(gate) => gate,
        Err(error) => return Ok(ToolResult::error(error.to_string())),
    };

    let runtime = AsyncRuntime::new().map_err(|error| CodeModeError::Runtime {
        message: format!("runtime: {error}"),
    })?;
    runtime.set_memory_limit(config.max_memory_bytes).await;
    let interrupted = child_cancel.clone();
    runtime
        .set_interrupt_handler(Some(Box::new(move || {
            instant_passed(deadline) || interrupted.is_cancelled()
        })))
        .await;

    let context_handle =
        AsyncContext::full(&runtime)
            .await
            .map_err(|error| CodeModeError::Runtime {
                message: format!("context: {error}"),
            })?;
    let output_limit = config.max_output_bytes;
    let images = Arc::new(Mutex::new(HashSet::new()));
    let child_images = images.clone();
    let cancel_after = cancel.clone();
    let calls_after = calls.clone();
    let gate_after = gate.clone();
    let child_cancel_after = child_cancel.clone();
    let run = context_handle.async_with(async move |ctx| {
        let host_tools = Object::new(ctx.clone()).map_err(js_error)?;

        let list_definitions = definitions.clone();
        let list_config = config.clone();
        let list = Function::new(
            ctx.clone(),
            move |options_json: String| -> rquickjs::Result<String> {
                let response = match serde_json::from_str::<ListOptions>(&options_json) {
                    Ok(options) => match list_tools(&list_definitions, options, &list_config) {
                        Ok(page) => {
                            serde_json::to_string(&page).expect("discovery page serializes")
                        }
                        Err(message) => json!({"error": message}).to_string(),
                    },
                    Err(error) => {
                        json!({"error": format!("invalid list options: {error}")}).to_string()
                    }
                };
                Ok(response)
            },
        )
        .map_err(js_error)?;
        host_tools.set("list", list).map_err(js_error)?;

        let search_definitions = definitions.clone();
        let search_config = config.clone();
        let search = Function::new(
            ctx.clone(),
            move |query: String, options_json: String| -> rquickjs::Result<String> {
                let response = match serde_json::from_str::<SearchOptions>(&options_json) {
                    Ok(options) => {
                        match search_tools(&search_definitions, &query, options, &search_config) {
                            Ok(page) => {
                                serde_json::to_string(&page).expect("discovery page serializes")
                            }
                            Err(message) => json!({"error": message}).to_string(),
                        }
                    }
                    Err(error) => {
                        json!({"error": format!("invalid search options: {error}")}).to_string()
                    }
                };
                Ok(response)
            },
        )
        .map_err(js_error)?;
        host_tools.set("search", search).map_err(js_error)?;

        let schema_definitions = definitions.clone();
        let schema = Function::new(
            ctx.clone(),
            move |names_json: String| -> rquickjs::Result<String> {
                let names = serde_json::from_str::<Vec<String>>(&names_json).unwrap_or_default();
                let entries = schema_entries(&schema_definitions, &names);
                Ok(serde_json::to_string(&entries).expect("schema entries serialize"))
            },
        )
        .map_err(js_error)?;
        host_tools.set("schema", schema).map_err(js_error)?;

        let call_scope = CallScope {
            gate: gate.clone(),
            cancel: child_cancel.clone(),
            count: calls.clone(),
            parallel: parallel.clone(),
            allowed: allowed.clone(),
            deadline,
            max_calls,
            single_limit: config.max_single_result_bytes,
            images: child_images,
        };
        let call = Function::new(
            ctx.clone(),
            Async(move |name: String, arguments: String| {
                call_nested_tool(call_scope.clone(), name, arguments)
            }),
        )
        .map_err(js_error)?;
        host_tools.set("call", call).map_err(js_error)?;

        let runner: Function = ctx.eval(RUN_PROGRAM).map_err(js_error)?;
        let program: Function = ctx
            .eval(format!(
                "(function(tools) {{ return (async () => {{\n{code}\n}})(); }})"
            ))
            .map_err(|error| rquickjs::CaughtError::from_error(&ctx, error).to_string())?;
        let promise: Promise = runner.call((host_tools, program)).map_err(js_error)?;
        match promise.into_future::<String>().await {
            Ok(output) => Ok(output),
            Err(error) => Err(rquickjs::CaughtError::from_error(&ctx, error).to_string()),
        }
    });
    let result = tokio::select! {
        biased;
        _ = cancel_after.cancelled() => None,
        result = timeout_at(deadline, run) => result.ok(),
    };
    child_cancel_after.cancel();
    gate_after.close().await;
    let effects = gate_after.effects();

    match result {
        Some(Ok(output)) => Ok(if output.len() > output_limit {
            let warn = calls_after.load(Ordering::SeqCst) > 0 || !effects.is_empty();
            failure(
                format!("Code Mode output exceeds the {output_limit} byte limit"),
                effects,
                warn,
            )
        } else {
            with_effects(outer_result(output, &images.lock().unwrap()), effects)
        }),
        Some(Err(message)) => {
            let warn = calls_after.load(Ordering::SeqCst) > 0 || !effects.is_empty();
            if cancel_after.is_cancelled() {
                Ok(failure("Code Mode program cancelled", effects, warn))
            } else if instant_passed(deadline) {
                Ok(failure("Code Mode program timed out", effects, warn))
            } else {
                Ok(failure(
                    format!("Code Mode program failed: {message}"),
                    effects,
                    warn,
                ))
            }
        }
        None => {
            let warn = calls_after.load(Ordering::SeqCst) > 0 || !effects.is_empty();
            if cancel_after.is_cancelled() {
                Ok(failure("Code Mode program cancelled", effects, warn))
            } else {
                Ok(failure("Code Mode program timed out", effects, warn))
            }
        }
    }
}

#[derive(Clone)]
struct CallScope {
    gate: Arc<dyn NestedGate>,
    cancel: CancellationToken,
    count: Arc<AtomicU64>,
    parallel: Arc<Semaphore>,
    allowed: Arc<HashSet<String>>,
    deadline: Instant,
    max_calls: u64,
    single_limit: usize,
    images: Arc<Mutex<HashSet<[u8; 32]>>>,
}

async fn call_nested_tool(
    scope: CallScope,
    name: String,
    arguments: String,
) -> rquickjs::Result<String> {
    let index = scope.count.fetch_add(1, Ordering::SeqCst);
    if index >= scope.max_calls {
        return Ok(error_json(
            "call_limit",
            "the program exceeded its nested-call budget",
        ));
    }
    if !scope.allowed.contains(&name) {
        return Ok(error_json(
            "not_allowed",
            &format!(
                "Tool \"{name}\" is not in this request's Code Mode tool list. Call tools.list() or tools.search() to fetch available tools before calling."
            ),
        ));
    }
    let permit = tokio::select! {
        biased;
        _ = scope.cancel.cancelled() => {
            return Ok(error_json("cancelled", "the program stopped before the call started"));
        }
        _ = tokio::time::sleep_until(scope.deadline) => {
            return Ok(error_json("timeout", "the call budget expired before the call started"));
        }
        permit = scope.parallel.acquire() => match permit {
            Ok(permit) => permit,
            Err(_) => {
                return Ok(error_json("cancelled", "the program stopped before the call started"));
            }
        },
    };
    let input: JsonObject = match serde_json::from_str(&arguments) {
        Ok(input) => input,
        Err(error) => {
            drop(permit);
            return Ok(error_json(
                "invalid_arguments",
                &format!(
                    "{error}. Call tools.schema(\"{name}\") to inspect its inputSchema before retrying."
                ),
            ));
        }
    };
    let tool_name = name.clone();
    let call = ToolCall {
        id: uuid::Uuid::new_v4().to_string(),
        name,
        input,
    };
    let result = scope.gate.invoke(call).await;
    drop(permit);
    let mut result = match result {
        Ok(result) => result,
        Err(error) => return Ok(error_json("tool_error", &error.to_string())),
    };
    if looks_like_argument_error(&result) {
        append_schema_reminder(&mut result, &tool_name);
    }
    let mut writer = LimitedWriter {
        limit: scope.single_limit,
        bytes: Vec::new(),
    };
    if let Err(error) = serde_json::to_writer(&mut writer, &result) {
        return Ok(error_json(
            "result_too_large",
            &format!("the tool result exceeded the Code Mode per-call limit: {error}"),
        ));
    }
    let text = match String::from_utf8(writer.bytes) {
        Ok(text) => text,
        Err(error) => return Ok(error_json("invalid_result", &error.to_string())),
    };
    if result.is_error != Some(true)
        && let ToolContent::Blocks(blocks) = result.content
    {
        for block in blocks {
            if matches!(block, ToolContentBlock::Image { .. }) {
                let digest =
                    image_digest(serde_json::to_value(block).expect("image blocks serialize"));
                scope.images.lock().unwrap().insert(digest);
            }
        }
    }
    Ok(text)
}

fn image_digest(mut block: Value) -> [u8; 32] {
    block.sort_all_objects();
    let mut digest = Sha256::new();
    serde_json::to_writer(&mut digest, &block).expect("hashing JSON cannot fail");
    digest.finalize().into()
}

fn outer_result(output: String, images: &HashSet<[u8; 32]>) -> ToolResult {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Projected<'a> {
        #[serde(borrow)]
        content: Vec<&'a RawValue>,
    }

    if images.is_empty() || !output.contains("\"image\"") {
        return ToolResult::text(output);
    }
    let items = if output.starts_with('[') {
        serde_json::from_str::<Vec<&RawValue>>(&output)
    } else {
        serde_json::from_str::<Projected>(&output).map(|result| result.content)
    };
    let Ok(items) = items else {
        return ToolResult::text(output);
    };
    let mut blocks = Vec::new();
    let mut matched = false;
    for item in items {
        let block = match serde_json::from_str::<ToolContentBlock>(item.get()) {
            Ok(block @ ToolContentBlock::Text { .. }) => block,
            Ok(block @ ToolContentBlock::Image { .. })
                if serde_json::from_str(item.get())
                    .is_ok_and(|value| images.contains(&image_digest(value))) =>
            {
                matched = true;
                block
            }
            _ => ToolContentBlock::Text {
                text: item.get().into(),
            },
        };
        blocks.push(block);
    }
    if !matched {
        return ToolResult::text(output);
    }
    ToolResult {
        content: ToolContent::Blocks(blocks),
        ..ToolResult::text("")
    }
}

struct LimitedWriter {
    limit: usize,
    bytes: Vec<u8>,
}

impl Write for LimitedWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.bytes.len().saturating_add(bytes.len()) > self.limit {
            return Err(io::Error::other("per-child result limit"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn with_effects(mut result: ToolResult, effects: Vec<ToolEffect>) -> ToolResult {
    if !effects.is_empty() {
        result.effects = Some(effects);
    }
    result
}

fn failure(message: impl Into<String>, effects: Vec<ToolEffect>, warn: bool) -> ToolResult {
    let message = message.into();
    let text = if warn {
        format!("{message}\n{EFFECTS_WARNING}")
    } else {
        message
    };
    with_effects(ToolResult::error(text), effects)
}

fn instant_passed(deadline: Instant) -> bool {
    Instant::now() >= deadline
}

fn js_error(error: rquickjs::Error) -> String {
    error.to_string()
}

fn append_schema_reminder(result: &mut ToolResult, tool_name: &str) {
    let reminder =
        format!("Call tools.schema(\"{tool_name}\") to inspect its inputSchema before retrying.");
    match &mut result.content {
        ToolContent::Text(text) => {
            if !text.contains("tools.schema(") {
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push_str(&reminder);
            }
        }
        ToolContent::Blocks(blocks) => {
            let already = blocks.iter().any(|block| match block {
                ToolContentBlock::Text { text } => text.contains("tools.schema("),
                _ => false,
            });
            if !already {
                blocks.push(ToolContentBlock::Text { text: reminder });
            }
        }
    }
}

fn error_json(code: &str, message: &str) -> String {
    json!({"isError": true, "error": code, "message": message}).to_string()
}
