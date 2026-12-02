//! Script definitions: one rquickjs runtime per run, `workflow.stage` as the
//! only host operation, and the structured concurrency rules of §10.3–§10.4.

use crate::definition::{MAX_PROMPT_BYTES, Stage as DefinitionStage, Target, json_depth_within};
use crate::engine;
use crate::owner::{Shared, read_store, update_store};
use crate::store::{RunState, Stage, StageState, committed_bytes};
use rquickjs::{AsyncContext, AsyncRuntime, Function, Object, Promise, prelude::*};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex as AsyncMutex, Semaphore};
use tokio_util::sync::CancellationToken;

const MAX_MEMORY_BYTES: usize = 128 * 1024 * 1024;
const MAX_STACK_BYTES: usize = 1024 * 1024;
const MAX_SCRIPT_MS: u64 = 600_000;
const MAX_STAGES: usize = 64;
const MAX_CONCURRENT_STAGES: usize = 8;
const MAX_OUTSTANDING_CALLS: usize = 16;
const MAX_RESULT_BYTES: usize = 64 * 1024;
const MAX_RESULT_DEPTH: usize = 32;
const MAX_ERROR_BYTES: usize = 4 * 1024;

const FACTORY: &str = r#"
(function(__host) {
  let pending = 0;
  const waiting = [];
  const acquire = async () => {
    if (pending < 16) {
      pending += 1;
      return;
    }
    __host.queued(1);
    await new Promise((resolve) => waiting.push(resolve));
  };
  const release = () => {
    const next = waiting.shift();
    if (next) {
      next();
    } else {
      pending -= 1;
    }
  };
  return {
    stage: async (request) => {
      const queued = pending >= 16;
      if (queued) {
        await acquire();
      } else {
        pending += 1;
      }
      try {
        if (request && typeof request.prompt === "string" && request.prompt.length > 32 * 1024) {
          const error = new Error("stage prompt exceeds 32 KiB");
          error.code = "prompt_too_large";
          throw error;
        }
        const requestText = JSON.stringify(request ?? {});
        if (requestText.length > 256 * 1024) {
          const error = new Error("stage request exceeds 256 KiB");
          error.code = "prompt_too_large";
          throw error;
        }
        const text = await __host.stage(requestText);
        const value = JSON.parse(text);
        if (!value.ok) {
          const error = new Error(value.message || value.code || "stage failed");
          error.code = value.code || "stage_error";
          throw error;
        }
        return value.value;
      } finally {
        if (queued) {
          __host.queued(-1);
        }
        release();
      }
    },
  };
})
"#;

pub(crate) struct Outcome {
    pub state: RunState,
    pub result: Option<String>,
    pub reason: Option<String>,
}

pub(crate) async fn execute(
    shared: Arc<Shared>,
    run_id: &str,
    max_stages: usize,
    max_stage_ms: u64,
    max_run_ms: u64,
) -> Outcome {
    let token = shared.run_token(run_id);
    if shared.closing.is_cancelled() {
        return outcome(RunState::Interrupted, "owner_interrupted");
    }
    let run = match read_store(&shared).await {
        Ok(store) => match store.runs.iter().find(|run| run.run_id == run_id) {
            Some(run) => run.clone(),
            None => return outcome(RunState::Failed, "run_not_found"),
        },
        Err(error) => return outcome(RunState::Failed, &error.message),
    };
    if run.state == RunState::Stopping {
        return outcome(RunState::Stopped, "stopped");
    }
    let Some(source) = run.definition.script().map(str::to_string) else {
        return outcome(RunState::Failed, "definition is not a script");
    };
    if engine::run_expired(&run, max_run_ms) {
        token.cancel();
        return outcome(RunState::Failed, "limit_exceeded: max_run_ms");
    }
    let input = match serde_json::to_string(run.params.map()) {
        Ok(input) => input,
        Err(error) => return outcome(RunState::Failed, &error.to_string()),
    };
    let run_deadline = engine::run_deadline(&run, max_run_ms);
    let permit = tokio::select! {
        _ = token.cancelled() => return outcome(RunState::Stopped, "stopped"),
        _ = tokio::time::sleep_until(tokio::time::Instant::from_std(run_deadline)) => {
            return outcome(RunState::Failed, "limit_exceeded: max_run_ms");
        }
        permit = shared.script_memory.clone().acquire_owned() => match permit {
            Ok(permit) => permit,
            Err(_) => return outcome(RunState::Failed, "service_unavailable"),
        },
    };

    let clock = Arc::new(Clock::new());
    let runtime = match AsyncRuntime::new() {
        Ok(runtime) => runtime,
        Err(error) => return outcome(RunState::Failed, &error.to_string()),
    };
    runtime.set_memory_limit(MAX_MEMORY_BYTES).await;
    runtime.set_max_stack_size(MAX_STACK_BYTES).await;
    let elapsed = run
        .created_at
        .parse::<jiff::Timestamp>()
        .map(|started| {
            jiff::Timestamp::now()
                .as_millisecond()
                .saturating_sub(started.as_millisecond())
                .max(0) as u64
        })
        .unwrap_or(0);
    let run_deadline = Instant::now() + Duration::from_millis(max_run_ms.saturating_sub(elapsed));
    let run_hit = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let budget = CancellationToken::new();
    let interrupt_clock = clock.clone();
    let interrupt_token = token.clone();
    let interrupt_budget = budget.clone();
    let interrupt_closing = shared.closing.clone();
    let interrupt_run = run_hit.clone();
    runtime
        .set_interrupt_handler(Some(Box::new(move || {
            if interrupt_clock.tick() {
                interrupt_budget.cancel();
            }
            if Instant::now() >= run_deadline {
                interrupt_run.store(true, Ordering::Release);
                interrupt_budget.cancel();
            }
            interrupt_budget.is_cancelled()
                || interrupt_token.is_cancelled()
                || interrupt_closing.is_cancelled()
        })))
        .await;
    let context = match AsyncContext::full(&runtime).await {
        Ok(context) => context,
        Err(error) => return outcome(RunState::Failed, &error.to_string()),
    };
    let concurrent = max_stages.clamp(1, MAX_CONCURRENT_STAGES);
    let host = Arc::new(ScriptHost {
        shared: shared.clone(),
        run_id: run_id.to_string(),
        token: token.clone(),
        stage_slots: Arc::new(Semaphore::new(concurrent)),
        outstanding: Arc::new(Semaphore::new(MAX_OUTSTANDING_CALLS)),
        outstanding_count: Arc::new(AtomicUsize::new(0)),
        queued_count: Arc::new(AtomicUsize::new(0)),
        first: Arc::new(AsyncMutex::new(false)),
        policy_failed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        active: Arc::new(AsyncMutex::new(Vec::new())),
        clock: clock.clone(),
        max_stage_ms,
        max_run_ms,
    });
    let program = program(&source);
    let callback_host = host.clone();
    let evaluation = context.async_with(async move |ctx| {
        let host_object = Object::new(ctx.clone()).map_err(|error| error.to_string())?;
        let stage_host = callback_host.clone();
        let stage = Function::new(
            ctx.clone(),
            Async(move |request: String| {
                let host = stage_host.clone();
                async move { Ok::<_, rquickjs::Error>(host.stage(&request).await) }
            }),
        )
        .map_err(|error| error.to_string())?;
        host_object
            .set("stage", stage)
            .map_err(|error| error.to_string())?;
        let queued_host = callback_host.clone();
        let queued = Function::new(ctx.clone(), move |delta: i32| {
            if delta > 0 {
                queued_host
                    .queued_count
                    .fetch_add(delta as usize, Ordering::AcqRel);
            } else {
                let _ = queued_host.queued_count.try_update(
                    Ordering::AcqRel,
                    Ordering::Acquire,
                    |value| Some(value.saturating_sub((-delta) as usize)),
                );
            }
        })
        .map_err(|error| error.to_string())?;
        host_object
            .set("queued", queued)
            .map_err(|error| error.to_string())?;
        let factory: Function = ctx.eval(FACTORY).map_err(|error| error.to_string())?;
        let workflow: Object = factory
            .call((host_object,))
            .map_err(|error| error.to_string())?;
        let runner: Function = ctx
            .eval(program)
            .map_err(|error| rquickjs::CaughtError::from_error(&ctx, error).to_string())?;
        let promise: Promise = runner
            .call((input, workflow))
            .map_err(|error| rquickjs::CaughtError::from_error(&ctx, error).to_string())?;
        promise
            .into_future::<String>()
            .await
            .map_err(|error| rquickjs::CaughtError::from_error(&ctx, error).to_string())
    });
    tokio::pin!(evaluation);
    let watchdog = {
        let clock = clock.clone();
        let budget = budget.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(200)).await;
                if clock.expired() {
                    budget.cancel();
                    return;
                }
            }
        })
    };
    let mut run_timer = Box::pin(tokio::time::sleep_until(tokio::time::Instant::from_std(
        run_deadline,
    )));
    let mut run_timed_out = false;
    let evaluated = tokio::select! {
        biased;
        _ = token.cancelled() => None,
        _ = shared.closing.cancelled() => None,
        _ = &mut run_timer => {
            run_timed_out = true;
            None
        }
        _ = budget.cancelled() => None,
        result = &mut evaluation => Some(result),
    };
    watchdog.abort();
    clock.finish();
    let run_timed_out = run_timed_out
        || run_hit.load(Ordering::Acquire)
        || std::time::Instant::now() >= run_deadline;
    let stopped = token.is_cancelled();
    let closing = shared.closing.is_cancelled();
    let unsettled = host.outstanding_count.load(Ordering::Acquire) > 0
        || host.queued_count.load(Ordering::Acquire) > 0;
    let policy_failed = host
        .policy_failed
        .load(std::sync::atomic::Ordering::Acquire);
    if stopped
        || closing
        || run_timed_out
        || budget.is_cancelled()
        || clock.expired()
        || shared.faulted()
        || unsettled
        || policy_failed
    {
        token.cancel();
    }
    host.join_stages().await;
    if stopped {
        return outcome(RunState::Stopped, "stopped");
    }
    if closing {
        return outcome(RunState::Interrupted, "owner_interrupted");
    }
    if run_timed_out {
        return outcome(RunState::Failed, "limit_exceeded: max_run_ms");
    }
    if budget.is_cancelled() || clock.expired() {
        return outcome(RunState::Failed, "limit_exceeded: max_script_ms");
    }
    if shared.faulted() {
        return outcome(RunState::Failed, "storage_failure");
    }
    if policy_failed {
        return outcome(RunState::Failed, "policy_unavailable");
    }
    if unsettled {
        return outcome(RunState::Failed, "unsettled_calls");
    }
    let envelope = match evaluated {
        Some(Ok(envelope)) => envelope,
        Some(Err(message)) => {
            token.cancel();
            return outcome(RunState::Failed, &bounded(&message));
        }
        None => {
            token.cancel();
            return outcome(RunState::Failed, "script_cancelled");
        }
    };
    if engine::run_expired(&run, max_run_ms) {
        token.cancel();
        return outcome(RunState::Failed, "limit_exceeded: max_run_ms");
    }
    if envelope.len() > 128 * 1024 {
        token.cancel();
        return outcome(RunState::Failed, "limit_exceeded: result envelope");
    }
    let envelope: Envelope = match serde_json::from_str(&envelope) {
        Ok(envelope) => envelope,
        Err(error) => {
            token.cancel();
            return outcome(RunState::Failed, &bounded(&error.to_string()));
        }
    };
    if !envelope.ok {
        token.cancel();
        return outcome(
            RunState::Failed,
            &bounded(&format!(
                "{}: {}",
                envelope.code.as_deref().unwrap_or("script_error"),
                envelope.message.as_deref().unwrap_or("script failed")
            )),
        );
    }
    let Some(text) = envelope.text else {
        token.cancel();
        return outcome(RunState::Failed, "script result is missing");
    };
    let value: Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(error) => {
            token.cancel();
            return outcome(RunState::Failed, &bounded(&error.to_string()));
        }
    };
    if !json_depth_within(&value, MAX_RESULT_DEPTH) {
        token.cancel();
        return outcome(RunState::Failed, "limit_exceeded: result depth");
    }
    if committed_bytes(&text) > MAX_RESULT_BYTES {
        token.cancel();
        return outcome(RunState::Failed, "limit_exceeded: result bytes");
    }
    drop(permit);
    Outcome {
        state: RunState::Completed,
        result: Some(text),
        reason: None,
    }
}

fn outcome(state: RunState, reason: &str) -> Outcome {
    Outcome {
        state,
        result: None,
        reason: Some(bounded(reason)),
    }
}

fn bounded(text: &str) -> String {
    if text.len() <= MAX_ERROR_BYTES {
        return text.to_string();
    }
    let mut end = MAX_ERROR_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

fn program(source: &str) -> String {
    let mut program = String::from(
        "(async function(inputJson, workflow) {\n\
         const input = JSON.parse(inputJson);\n\
         try {\n\
         const __value = await (async () => {\n",
    );
    program.push_str(source);
    program.push_str(
        "\n})();\n\
         const __isJson = (value, depth) => {\n\
         if (depth > 32) {\n\
         const error = new Error(\"result depth exceeds 32\");\n\
         error.code = \"limit_exceeded\";\n\
         throw error;\n\
         }\n\
         if (value === null || typeof value === \"string\" || typeof value === \"boolean\") return true;\n\
         if (typeof value === \"number\") return Number.isFinite(value);\n\
         if (Array.isArray(value)) {\n\
         const keys = Object.keys(value);\n\
         if (keys.length !== value.length) return false;\n\
         for (let index = 0; index < value.length; index += 1) {\n\
         if (!Object.prototype.hasOwnProperty.call(value, index)) return false;\n\
         if (!__isJson(value[index], depth + 1)) return false;\n\
         }\n\
         return true;\n\
         }\n\
         if (typeof value === \"object\") {\n\
         const proto = Object.getPrototypeOf(value);\n\
         if (proto !== Object.prototype && proto !== null) return false;\n\
         return Object.values(value).every((item) => __isJson(item, depth + 1));\n\
         }\n\
         return false;\n\
         };\n\
         if (!__isJson(__value, 0)) throw new Error(\"script result is not JSON\");\n\
         const __text = JSON.stringify(__value);\n\
         if (__text === undefined) throw new Error(\"script result is not JSON\");\n\
         if (__text.length > 64 * 1024) return JSON.stringify({ok: false, code: \"limit_exceeded\", message: \"result bytes\"});\n\
         return JSON.stringify({ok: true, text: __text});\n\
         } catch (error) {\n\
         const __code = String((error && error.code) || \"script_error\").slice(0, 64);\n\
         const __message = String((error && error.message) || error).slice(0, 4096);\n\
         return JSON.stringify({ok: false, code: __code, message: __message});\n\
         }\n\
         })",
    );
    program
}

struct ScriptHost {
    shared: Arc<Shared>,
    run_id: String,
    token: CancellationToken,
    stage_slots: Arc<Semaphore>,
    outstanding: Arc<Semaphore>,
    outstanding_count: Arc<AtomicUsize>,
    queued_count: Arc<AtomicUsize>,
    first: Arc<AsyncMutex<bool>>,
    policy_failed: Arc<std::sync::atomic::AtomicBool>,
    active: Arc<AsyncMutex<Vec<tokio::task::JoinHandle<()>>>>,
    clock: Arc<Clock>,
    max_stage_ms: u64,
    max_run_ms: u64,
}

impl ScriptHost {
    async fn join_stages(&self) {
        let mut active = self.active.lock().await;
        for handle in active.drain(..) {
            let _ = handle.await;
        }
    }

    async fn stage(&self, request: &str) -> String {
        if self.shared.faulted() {
            return error_json("workflow_fault", "the owner recorded a fault");
        }
        if request.len() > 256 * 1024 {
            return error_json("prompt_too_large", "stage request exceeds 256 KiB");
        }
        let _wait = WaitGuard::new(self.clock.clone());
        let _outstanding = tokio::select! {
            _ = self.token.cancelled() => return error_json("stopped", "the run is stopping"),
            permit = self.outstanding.clone().acquire_owned() => match permit {
                Ok(permit) => permit,
                Err(_) => return error_json("service_unavailable", "stage admission is closed"),
            },
        };
        let request: StageRequest = match serde_json::from_str(request) {
            Ok(request) => request,
            Err(error) => {
                return error_json("invalid_stage", &bounded(&error.to_string()));
            }
        };
        if !valid_id(&request.id) {
            return error_json("invalid_stage", "stage id must match [a-z0-9-]{1,32}");
        }
        if request.prompt.len() > MAX_PROMPT_BYTES {
            return error_json("prompt_too_large", "stage prompt exceeds 32 KiB");
        }
        if let Some(target) = &request.target
            && let Err(error) = local_target(target)
        {
            return error_json(error.0, error.1);
        }
        let _count = Outstanding::new(self.outstanding_count.clone());
        let id = request.id.clone();
        let prompt = request.prompt.clone();
        let stage = Stage {
            id: id.clone(),
            step: 0,
            state: StageState::Waiting,
            session_id: None,
            agent_id: None,
            submission_id: None,
            input_event_id: None,
            result_text: None,
            reason: None,
            legacy: false,
        };
        let run_id = self.run_id.clone();
        let stage_id = id.clone();
        let accepted = update_store(&self.shared, move |store| {
            let run = store
                .runs
                .iter_mut()
                .find(|run| run.run_id == run_id)
                .ok_or_else(crate::owner::WorkflowError::run_not_found)?;
            if run.state != RunState::Running {
                return Err(crate::owner::WorkflowError::new(
                    "stopped",
                    "the run is not running",
                ));
            }
            if run.stages.len() >= MAX_STAGES {
                return Err(crate::owner::WorkflowError::new(
                    "limit_exceeded",
                    "max_stages_per_run is reached",
                ));
            }
            if run.stages.iter().any(|stage| stage.id == stage_id) {
                return Err(crate::owner::WorkflowError::new(
                    "stage_id_duplicate",
                    format!("stage {stage_id} already exists in this run"),
                ));
            }
            run.stages.push(stage);
            Ok(())
        })
        .await;
        if let Err(error) = accepted {
            return store_or_stage_error(&self.shared, &error).await;
        }
        let _slot = tokio::select! {
            _ = self.token.cancelled() => return error_json("stopped", "the run is stopping"),
            permit = self.stage_slots.clone().acquire_owned() => match permit {
                Ok(permit) => permit,
                Err(_) => return error_json("service_unavailable", "stage admission is closed"),
            },
        };
        let definition = DefinitionStage {
            id: id.clone(),
            prompt,
            agent: None,
            model: None,
            target: Target::Local,
        };
        if self
            .policy_failed
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return error_json("policy_unavailable", "the run has no captured policy");
        }
        let stage_deadline = Instant::now() + Duration::from_millis(self.max_stage_ms);
        let first = {
            let mut seen = self.first.lock().await;
            if *seen {
                if !has_policy(&self.shared, &self.run_id).await {
                    self.policy_failed
                        .store(true, std::sync::atomic::Ordering::Release);
                    return error_json("policy_unavailable", "the run has no captured policy");
                }
                false
            } else {
                engine::admit(
                    &self.shared,
                    &self.run_id,
                    &definition,
                    true,
                    self.max_run_ms,
                    stage_deadline,
                    &self.token,
                )
                .await;
                *seen = true;
                if !has_policy(&self.shared, &self.run_id).await {
                    self.policy_failed
                        .store(true, std::sync::atomic::Ordering::Release);
                    return error_json("policy_unavailable", "the run has no captured policy");
                }
                true
            }
        };
        if !first {
            engine::admit(
                &self.shared,
                &self.run_id,
                &definition,
                false,
                self.max_run_ms,
                stage_deadline,
                &self.token,
            )
            .await;
        }
        let execute_shared = self.shared.clone();
        let execute_run = self.run_id.clone();
        let execute_id = id.clone();
        let execute_prompt = definition.prompt;
        let execute_token = self.token.clone();
        let max_run_ms = self.max_run_ms;
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let Some(handle) = self.shared.spawn_stage(async move {
            engine::execute(
                &execute_shared,
                &execute_run,
                &execute_id,
                execute_prompt,
                stage_deadline,
                max_run_ms,
                &execute_token,
            )
            .await;
            let _ = done_tx.send(());
        }) else {
            return error_json("stopped", "the owner is closing");
        };
        self.active.lock().await.push(handle);
        tokio::select! {
            _ = self.token.cancelled() => {
                return error_json("stopped", "the run is stopping");
            }
            _ = done_rx => {}
        }
        let runs = match read_store(&self.shared).await {
            Ok(runs) => runs,
            Err(error) => return store_or_stage_error(&self.shared, &error).await,
        };
        let Some(stage) = runs
            .runs
            .iter()
            .find(|run| run.run_id == self.run_id)
            .and_then(|run| run.stages.iter().find(|stage| stage.id == id))
        else {
            return error_json("run_not_found", "the stage record is missing");
        };
        match stage.state {
            StageState::Completed => ok_json(&id, stage.result_text.as_deref().unwrap_or("")),
            StageState::Failed => error_json(
                stage.reason.as_deref().unwrap_or("stage_failed"),
                "the stage failed",
            ),
            StageState::Stopped => error_json("stopped", "the stage was stopped"),
            _ => error_json("stage_incomplete", "the stage did not settle"),
        }
    }
}

async fn store_or_stage_error(shared: &Shared, error: &crate::owner::WorkflowError) -> String {
    if matches!(
        error.code.as_str(),
        "io" | "locked" | "invalid_data" | "service_unavailable"
    ) {
        shared.fail(error.message.clone()).await;
        return error_json("workflow_fault", "the run store could not be written");
    }
    error_json(&error.code, &error.message)
}

async fn has_policy(shared: &Shared, run_id: &str) -> bool {
    read_store(shared)
        .await
        .ok()
        .and_then(|store| {
            store
                .runs
                .iter()
                .find(|run| run.run_id == run_id)
                .map(|run| run.policy_cap.is_some())
        })
        .unwrap_or(false)
}

struct Outstanding(Arc<AtomicUsize>);

impl Outstanding {
    fn new(count: Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::AcqRel);
        Self(count)
    }
}

impl Drop for Outstanding {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

struct WaitGuard(Arc<Clock>);

impl WaitGuard {
    fn new(clock: Arc<Clock>) -> Self {
        clock.begin_wait();
        Self(clock)
    }
}

impl Drop for WaitGuard {
    fn drop(&mut self) {
        self.0.end_wait();
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StageRequest {
    id: String,
    prompt: String,
    #[serde(default)]
    target: Option<Value>,
}

#[derive(Deserialize)]
struct Envelope {
    ok: bool,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

fn local_target(target: &Value) -> Result<(), (&'static str, &'static str)> {
    match target {
        Value::Object(fields) => match fields.get("kind").and_then(Value::as_str) {
            Some("local") if fields.len() == 1 => Ok(()),
            Some("local") => Err((
                "target_not_admitted",
                "a local target carries no other fields",
            )),
            Some("member") => Err((
                "member_target_unavailable",
                "no member target provider is installed",
            )),
            _ => Err(("target_not_admitted", "unsupported stage target")),
        },
        _ => Err(("target_not_admitted", "stage target must be an object")),
    }
}

fn valid_id(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 32
        && text
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn ok_json(id: &str, result: &str) -> String {
    json!({"ok": true, "value": {"id": id, "result": result}}).to_string()
}

fn error_json(code: &str, message: &str) -> String {
    json!({"ok": false, "code": code, "message": bounded(message)}).to_string()
}

struct Clock {
    last: Mutex<Instant>,
    elapsed_ns: AtomicU64,
    waiting: AtomicUsize,
}

impl Clock {
    fn new() -> Self {
        Self {
            last: Mutex::new(Instant::now()),
            elapsed_ns: AtomicU64::new(0),
            waiting: AtomicUsize::new(0),
        }
    }

    /// Charges the interval since the last sample and answers whether the
    /// script budget is exhausted. The interrupt handler calls this while
    /// JavaScript executes, including while another host call is pending.
    fn tick(&self) -> bool {
        let mut last = self.last.lock().expect("script clock");
        let now = Instant::now();
        let delta = now.saturating_duration_since(*last);
        *last = now;
        self.elapsed_ns.fetch_add(
            delta.as_nanos().min(u128::from(u64::MAX)) as u64,
            Ordering::AcqRel,
        );
        self.elapsed_ns.load(Ordering::Acquire) > MAX_SCRIPT_MS.saturating_mul(1_000_000)
    }

    /// Starts one host wait. Time between host calls is charged; the wait
    /// itself is skipped when the host future settles.
    fn begin_wait(&self) {
        if self.waiting.fetch_add(1, Ordering::AcqRel) == 0 {
            let _ = self.tick();
        }
    }

    fn end_wait(&self) {
        self.waiting.fetch_sub(1, Ordering::AcqRel);
        *self.last.lock().expect("script clock") = Instant::now();
    }

    fn finish(&self) {
        let _ = self.tick();
    }

    fn expired(&self) -> bool {
        let elapsed = self.elapsed_ns.load(Ordering::Acquire);
        let idle = if self.waiting.load(Ordering::Acquire) == 0 {
            self.last
                .lock()
                .expect("script clock")
                .elapsed()
                .as_nanos()
                .min(u128::from(u64::MAX)) as u64
        } else {
            0
        };
        elapsed.saturating_add(idle) > MAX_SCRIPT_MS.saturating_mul(1_000_000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_the_stage_grammar() {
        assert!(valid_id("a1-b"));
        assert!(!valid_id("A"));
        assert!(!valid_id(""));
        assert!(!valid_id(&"x".repeat(33)));
    }

    #[test]
    fn only_a_bare_local_target_is_admitted() {
        assert!(local_target(&json!({"kind": "local"})).is_ok());
        assert_eq!(
            local_target(&json!({"kind": "member"})).unwrap_err().0,
            "member_target_unavailable"
        );
        assert_eq!(
            local_target(&json!({"kind": "other"})).unwrap_err().0,
            "target_not_admitted"
        );
    }

    #[test]
    fn the_program_carries_the_source_and_envelope() {
        let text = program("return {answer: 42}");
        assert!(text.contains("return {answer: 42}"));
        assert!(text.contains("script result is not JSON"));
    }
}
