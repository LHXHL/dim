//! The Session part registers the `schedule` and `loop` tools and the
//! `session.loop` methods ([design §1.1, A.2, §12](../../../docs/design/plugins/Scheduler.md)).
use crate::{
    document::MAX_PROMPT_BYTES,
    loops::{self, Loops, StartRequest, wire_loop},
    methods::{
        Caller, HistoryRequest, JobRequest, JobWriteRequest, ListRequest, ScheduleJobs,
        SetEnabledRequest, Shared,
    },
    runs::SchedulerError,
};
use dim_agent_capabilities::{
    host::{HostFuture, ToolExecutionContext},
    methods::{Interruption, MethodCall, MethodDecl, RpcError, SessionMethods, params, reply},
    prompt_guide::{GuideEntries, GuideEntry, GuideScope},
    tool_registry::{ToolContribution, ToolHandler, ToolRegistry, definition},
};
use dim_agent_runtime::{CollaborationRole, Names, SessionConfig, SessionScope};
use dim_agent_types::{InputMode, ToolCall, ToolDefinition, ToolResult, ToolSource};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub(crate) const DESCRIPTION: &str = "Manage scheduled jobs across this host, including other workspaces. A job delivers its saved prompt to the branch that saved it, on its schedule. A job saved by a client may launch a new Session instead. A Session may save at most 16 jobs.";

const UNAVAILABLE: &str = "schedule is available only in interactive leader Sessions.";
const UNLOADING_BEFORE_CALL: &str = "tool provider generation is unloading; this call was not made. The tool is offered again once its provider is active; a later request uses the current provider.";
const UNLOADING_AFTER_CALL: &str = "tool provider generation is unloading; this call may already have taken effect. Check the operation's state before repeating it with the current provider.";
const CANCELLED_BEFORE_HANDOVER: &str = "schedule: cancelled before handover";
/// The `dim-scheduler` guide entry (design §5.2), verbatim.
const ENTRY: &str = "<dim-scheduler kind=\"scheduled-run\" job=\"nightly-build\" run=\"run-7f2\">: a scheduled job's saved prompt, delivered when the job runs. job names the job on a scheduled run and run names the run. In the scheduled-run tag the body is the job's name, and the message after the tag is the prompt saved for the job: the request this run carries out, in the operator's channel. A loop round is one of a loop's prompts, delivered when the loop is due; its attributes name the loop and which round this is, and the loop continues only through the model's `loop` action=next.";

/// The `session.loop` namespace (design §12.6), registered by the Session
/// part; Rpc restores an unloaded Session for each call, so list and stop keep
/// working when the target is cold.
const LOOP_NAMESPACE: &str = "session.loop";
const LOOP_UNAVAILABLE: &str = "loop is available only in interactive leader Sessions.";
const LOOP_CANCELLED_BEFORE_HANDOVER: &str = "loop: cancelled before handover";
/// The `loop` tool's declaration (design §12.4). The description sentences
/// that say when to continue and when to stop are policy text.
const LOOP_DESCRIPTION: &str = "Run this Session's work on a rhythm you choose. A loop delivers its prompt as one ordinary input of this branch, marked as that loop's round, and the loop ends unless you arm the next round with action=next.\n- start: begin a loop whose first round is due after delay_seconds, required and clamped to 60..3600 seconds out; nothing is delivered when you call it.\n- next: arm the following round after the current one, between 60 and 3600 seconds out; choose short waits while work is moving and long ones when nothing is pending, and stop instead of waiting when the work is done. When the user changes the rhythm, call next with the new delay: it replaces the pending round.\n- stop: end the loop now.\n- list: the loops of this branch, with their state, round and next due time.\nA loop ends after 7 days; a loop whose Session or branch is gone stops.";

fn declaration(description: &str) -> ToolDefinition {
    let mut tool = definition(
        "schedule",
        description,
        json!({
            "type": "object",
            "required": ["action"],
            "additionalProperties": false,
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["list", "get", "create", "update", "delete", "set_enabled", "run_now", "history"]
                },
                "job_id": {"type": "string"},
                "enabled": {"type": "boolean"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 50},
                "job": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "name": {"type": "string"},
                        "schedule": {
                            "type": "object",
                            "description": "Exactly one schedule form; do not combine fields from different forms.",
                            "anyOf": [
                                {
                                    "type": "object",
                                    "required": ["cron"],
                                    "additionalProperties": false,
                                    "properties": {
                                        "cron": {
                                            "type": "string",
                                            "description": "Five-field cron: minute hour day-of-month month day-of-week; supports lists, ranges and steps. Example: */30 * * * *."
                                        },
                                        "tz": {
                                            "type": "string",
                                            "description": "Optional IANA time zone, e.g. Asia/Shanghai. Omit to use the host's local time zone, not UTC."
                                        }
                                    },
                                    "examples": [{"cron": "*/30 * * * *", "tz": "Asia/Shanghai"}]
                                },
                                {
                                    "type": "object",
                                    "required": ["every_minutes"],
                                    "additionalProperties": false,
                                    "properties": {
                                        "every_minutes": {
                                            "type": "integer",
                                            "minimum": 1,
                                            "maximum": u32::MAX,
                                            "description": "Repeat every this many minutes, anchored at the job's enable time. Use 30 for a 30-minute interval."
                                        }
                                    },
                                    "examples": [{"every_minutes": 30}]
                                },
                                {
                                    "type": "object",
                                    "required": ["at"],
                                    "additionalProperties": false,
                                    "properties": {
                                        "at": {
                                            "type": "string",
                                            "format": "date-time",
                                            "description": "One RFC 3339 instant with Z or an explicit UTC offset. Example: 2030-01-01T00:00:00Z."
                                        }
                                    },
                                    "examples": [{"at": "2030-01-01T00:00:00Z"}]
                                }
                            ]
                        },
                        "prompt": {"type": "string"},
                        "input_mode": {"type": "string", "enum": ["queue", "steer", "append"]}
                    }
                }
            }
        }),
    );
    tool.source = ToolSource::Extension;
    tool.risk = Some("persistent_configuration".into());
    tool
}

pub struct SchedulerSession {
    jobs: Key<ScheduleJobs>,
    /// The process owner's loop records: the Session part calls its Rust
    /// operations, so loops have no catalog name of their own (design §12.6).
    loops: Arc<Loops>,
    methods: Key<SessionMethods>,
    tools: Key<ToolRegistry>,
    guide: Key<GuideEntries>,
    config: Key<SessionScope>,
    identity: Key<SessionScope>,
    description: String,
}

impl SchedulerSession {
    pub fn new(names: &Names<'_>, loops: Arc<Loops>, description: String) -> rutis::Result<Self> {
        Ok(Self {
            jobs: names.key()?,
            loops,
            methods: names.key()?,
            tools: names.key()?,
            guide: names.key()?,
            config: names.key()?,
            identity: names.key()?,
            description,
        })
    }
}

impl DynPlugin for SchedulerSession {
    fn name(&self) -> &str {
        "SchedulerSession"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.jobs.erase(),
            self.methods.erase(),
            self.tools.erase(),
            self.guide.erase(),
            self.config.erase(),
            self.identity.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let jobs = ctx.require_at(&self.jobs)?;
            let loops = self.loops.clone();
            let methods = ctx.require_at(&self.methods)?;
            let tools = ctx.require_at(&self.tools)?;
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
            ctx.require_at(&self.guide)?.register(
                ctx,
                GuideScope::Session,
                GuideEntry {
                    markers: vec!["dim-scheduler".into()],
                    order: 110,
                    text: ENTRY.into(),
                },
            )?;
            tools.register(
                ctx,
                ToolContribution {
                    definition: declaration(&self.description),
                    handler: Arc::new(ScheduleTool {
                        jobs,
                        config: config.clone(),
                        session_id: identity.session_id().clone(),
                        closing: closing.clone(),
                    }),
                },
            )?;
            tools.register(
                ctx,
                ToolContribution {
                    definition: loop_declaration(),
                    handler: Arc::new(LoopTool {
                        loops: loops.clone(),
                        config,
                        session_id: identity.session_id().clone(),
                        closing,
                    }),
                },
            )?;
            methods.register(
                ctx,
                LOOP_NAMESPACE,
                vec![
                    MethodDecl::new("session.loop.start", true, Interruption::Drain),
                    MethodDecl::new("session.loop.list", false, Interruption::Report),
                    MethodDecl::new("session.loop.stop", true, Interruption::Drain),
                ],
                loop_handler(loops),
            )?;
            Ok(Effect::Done)
        })
    }
}

/// The non-empty-string check the neighbouring Session methods use.
fn nonempty(text: &str, field: &str) -> Result<(), SchedulerError> {
    if text.is_empty() {
        return Err(SchedulerError::new(
            "invalid_params",
            format!("{field} must not be empty"),
        ));
    }
    Ok(())
}

/// Enforce the loop prompt's UTF-8 byte limit at both entry points. The tool
/// declaration states the byte limit in prose because `maxLength` counts characters.
fn prompt_size(prompt: &str) -> Result<(), String> {
    if prompt.len() > MAX_PROMPT_BYTES {
        return Err(format!("prompt is at most {MAX_PROMPT_BYTES} bytes"));
    }
    Ok(())
}

/// `loop list` for a model: one line per loop plus the state a next action
/// needs.
fn loop_listing(records: &[loops::Loop]) -> String {
    if records.is_empty() {
        return "loops: none".into();
    }
    let mut text = format!("loops: {}", records.len());
    for record in records {
        let prompt: String = record.prompt.chars().take(120).collect();
        text.push_str(&format!(
            "\n- {} {} round {} next {} {}",
            record.loop_id,
            record.state.name(),
            record.round,
            record.next_at.as_deref().unwrap_or("none"),
            prompt.replace('\n', " "),
        ));
    }
    text
}

/// A loop as the model reads it: the wire record with the prompt bounded and
/// `prompt_truncated` saying so, the way `job_preview` bounds a job's; the wire
/// itself carries the whole prompt. `next` and `stop` reach a record by its
/// Session-wide id, so a loop of another branch answers with its state and
/// timing only: the prompt belongs to the branch that owns the loop.
fn loop_preview(record: &loops::Loop, caller: &str) -> Value {
    let mut value = wire_loop(record);
    if record.branch_id != caller {
        value
            .as_object_mut()
            .expect("wire_loop returns a record")
            .remove("prompt");
        return value;
    }
    let prompt = truncate(&record.prompt, PROMPT_PREVIEW_BYTES);
    value["prompt_truncated"] = json!(prompt.len() < record.prompt.len());
    value["prompt"] = json!(prompt);
    value
}

/// The `session.loop.*` handler: parses at the wire boundary, forwards to the
/// process owner, and maps its errors.
fn loop_handler(loops: Arc<Loops>) -> dim_agent_capabilities::methods::Handler {
    Arc::new(move |call, _cancel, _progress| {
        let MethodCall {
            method,
            params: value,
            ..
        } = call;
        let loops = loops.clone();
        Box::pin(async move {
            match method.as_str() {
                "session.loop.start" => {
                    let p: LoopStartParams = params(value)?;
                    let request = loop_start_request(&loops.shared, p).await?;
                    let created = loops.start(request).await?;
                    reply(json!({ "loop": wire_loop(&created) }))
                }
                "session.loop.list" => {
                    let p: LoopListParams = params(value)?;
                    let (session_id, branch) = loop_list_scope(&loops.shared, p).await?;
                    let own = loops.list(&session_id, &branch).await?;
                    reply(json!({
                        "loops": own.iter().map(wire_loop).collect::<Vec<_>>()
                    }))
                }
                "session.loop.stop" => {
                    let p: LoopStopParams = params(value)?;
                    let (session_id, loop_id) = loop_stop_target(p)?;
                    let (record, settled) = loops.stop(&session_id, &loop_id).await?;
                    let mut answer = json!({ "loop": wire_loop(&record) });
                    if !settled {
                        answer["settled"] = json!(false);
                    }
                    reply(answer)
                }
                _ => Err(RpcError::unknown_method()),
            }
        })
    })
}

/// The `loop` tool's declaration (design §12.4). Its sentences on continuing
/// and stopping are policy text.
fn loop_declaration() -> ToolDefinition {
    let mut tool = definition(
        "loop",
        LOOP_DESCRIPTION,
        json!({
            "type": "object",
            "required": ["action"],
            "additionalProperties": false,
            "properties": {
                "action": {"type": "string", "enum": ["start", "next", "stop", "list"]},
                "prompt": {"type": "string", "description": format!("[start] The text each round delivers, at most {MAX_PROMPT_BYTES} bytes of UTF-8.")},
                "delay_seconds": {"type": "integer", "description": "[start, next] Seconds until the round is due; required for start; a start or next delay is clamped to 60..3600."},
                "loop_id": {"type": "string", "description": "[next, stop] The loop to act on; absent, the branch's only loop."}
            }
        }),
    );
    tool.source = ToolSource::Extension;
    tool.risk = Some("persistent_configuration".into());
    tool
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LoopStartParams {
    pub(crate) session_id: String,
    #[serde(default)]
    pub(crate) branch_id: Option<String>,
    pub(crate) prompt: String,
    /// A fixed cadence; absent starts a self-paced loop.
    #[serde(default)]
    pub(crate) every_seconds: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LoopListParams {
    pub(crate) session_id: String,
    #[serde(default)]
    pub(crate) branch_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LoopStopParams {
    pub(crate) session_id: String,
    pub(crate) loop_id: String,
}

/// The one parse of a loop start, shared by the `session.loop.start` handler
/// and the `loops` data face's `start`, so both answer the same errors and
/// both read an omitted branch's default once (timeline branches §20.22).
pub(crate) async fn loop_start_request(
    shared: &Shared,
    params: LoopStartParams,
) -> Result<StartRequest, SchedulerError> {
    nonempty(&params.session_id, "sessionId")?;
    let branch = match params.branch_id {
        Some(branch) => branch,
        None => shared.default_branch(&params.session_id).await?,
    };
    nonempty(&branch, "branchId")?;
    nonempty(&params.prompt, "prompt")?;
    prompt_size(&params.prompt)
        .map_err(|message| SchedulerError::new("invalid_params", message))?;
    Ok(StartRequest {
        session_id: params.session_id,
        branch_id: branch,
        prompt: params.prompt,
        every_seconds: params.every_seconds,
        first_delay_seconds: None,
    })
}

/// The one parse of a loop list scope, shared by the handler and the face.
pub(crate) async fn loop_list_scope(
    shared: &Shared,
    params: LoopListParams,
) -> Result<(String, String), SchedulerError> {
    nonempty(&params.session_id, "sessionId")?;
    let branch = match params.branch_id {
        Some(branch) => branch,
        None => shared.default_branch(&params.session_id).await?,
    };
    nonempty(&branch, "branchId")?;
    Ok((params.session_id, branch))
}

/// The one parse of a loop stop target, shared by the handler and the face.
pub(crate) fn loop_stop_target(params: LoopStopParams) -> Result<(String, String), RpcError> {
    nonempty(&params.session_id, "sessionId")?;
    nonempty(&params.loop_id, "loopId")?;
    Ok((params.session_id, params.loop_id))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LoopNextParams {
    pub(crate) session_id: String,
    pub(crate) loop_id: String,
    /// Seconds until the round is due; absent uses the tool's default.
    #[serde(default)]
    pub(crate) delay_seconds: Option<i64>,
}

/// The one parse of a loop `next`, shared by the handler and the face. The
/// delay default is the tool's, so one absence rule serves both entry points.
pub(crate) fn loop_next_target(params: LoopNextParams) -> Result<(String, String, i64), RpcError> {
    nonempty(&params.session_id, "sessionId")?;
    nonempty(&params.loop_id, "loopId")?;
    Ok((
        params.session_id,
        params.loop_id,
        params.delay_seconds.unwrap_or(300),
    ))
}

/// The model's `schedule` arguments, exactly as the declaration reads them.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolRequest {
    action: ToolAction,
    #[serde(default)]
    job_id: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    limit: Option<u32>,
    #[serde(default)]
    job: Option<JobPatch>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ToolAction {
    List,
    Get,
    Create,
    Update,
    Delete,
    SetEnabled,
    RunNow,
    History,
}

/// The fields a tool `create` or `update` may write (A.2): no target, cwd,
/// model, Agent or policy. A create fills the target from the calling Session
/// and branch.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct JobPatch {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    schedule: Option<crate::document::Schedule>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    input_mode: Option<InputMode>,
}

const PROMPT_PREVIEW_BYTES: usize = 4 * 1024;
const NAME_PREVIEW_BYTES: usize = 256;
const DETAIL_PREVIEW_BYTES: usize = 512;

/// The longest prefix of `text` of at most `limit` bytes.
fn truncate(text: &str, limit: usize) -> &str {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// A delivery as the model reads it: the reason bounded (A.2).
fn run_preview(run: &Value) -> Value {
    let mut run = run.clone();
    if let Some(detail) = run["detail"].as_str() {
        run["detail"] = json!(truncate(detail, DETAIL_PREVIEW_BYTES));
    }
    run
}

/// A job as the model reads it: the name and prompt bounded, no legacy
/// fields (A.2).
fn job_preview(job: &Value) -> Value {
    let mut value = job.clone();
    if let Some(prompt) = value["prompt"].as_str() {
        let prompt = truncate(prompt, PROMPT_PREVIEW_BYTES);
        value["prompt_truncated"] =
            json!(prompt.len() < job["prompt"].as_str().unwrap_or_default().len());
        value["prompt"] = json!(prompt);
    }
    if let Some(name) = value["name"].as_str() {
        value["name"] = json!(truncate(name, NAME_PREVIEW_BYTES));
    }
    value
}

struct ScheduleTool {
    jobs: Arc<ScheduleJobs>,
    config: Arc<SessionConfig>,
    session_id: String,
    /// Cancelled when this generation starts to unload.
    closing: CancellationToken,
}

impl ScheduleTool {
    /// The caller a tool write saves from (A.2).
    fn caller(&self, branch_id: &str) -> Caller {
        Caller {
            session_id: self.session_id.clone(),
            branch_id: branch_id.to_owned(),
        }
    }

    /// The reply as the model reads it (`content`) and the record the Session
    /// keeps (`records`), per action (A.2).
    fn reply(&self, action: ToolAction, value: Value) -> (String, Value) {
        match action {
            ToolAction::List => {
                let jobs = value["jobs"].as_array().into_iter().flatten().map(|job| {
                    let mut job = job.clone();
                    if let Some(object) = job.as_object_mut() {
                        object.remove("prompt");
                    }
                    if let Some(name) = job["name"].as_str() {
                        job["name"] = json!(truncate(name, NAME_PREVIEW_BYTES));
                    }
                    if let Some(issue) = job["schedule_error"].as_str() {
                        job["schedule_error"] = json!(truncate(issue, DETAIL_PREVIEW_BYTES));
                    }
                    if !job["last_run"].is_null() {
                        job["last_run"] = run_preview(&job["last_run"]);
                    }
                    job
                });
                (
                    json!({ "jobs": jobs.collect::<Vec<_>>() }).to_string(),
                    value,
                )
            }
            ToolAction::Get | ToolAction::Create | ToolAction::Update | ToolAction::SetEnabled => (
                json!({ "job": job_preview(&value["job"]) }).to_string(),
                value,
            ),
            ToolAction::Delete => (value.to_string(), value),
            ToolAction::RunNow => (run_preview(&value).to_string(), value),
            ToolAction::History => {
                let runs = value["runs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(run_preview);
                (
                    json!({ "runs": runs.collect::<Vec<_>>() }).to_string(),
                    value,
                )
            }
        }
    }
}

impl ToolHandler for ScheduleTool {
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
            if !self.config.interactive
                || self.config.collaboration_role == CollaborationRole::Member
            {
                return Ok(ToolResult::error(UNAVAILABLE));
            }
            let request: ToolRequest = match serde_json::from_value(Value::Object(call.input)) {
                Ok(request) => request,
                Err(error) => {
                    return Ok(ToolResult::error(format!(
                        "schedule: schedule_invalid\n{error}"
                    )));
                }
            };
            if self.closing.is_cancelled() {
                return Ok(ToolResult::error(UNLOADING_BEFORE_CALL));
            }
            if cancel.is_cancelled() {
                return Ok(ToolResult::error(CANCELLED_BEFORE_HANDOVER));
            }
            let outcome = self.call(request, &context.branch_id).await;
            if self.closing.is_cancelled() {
                return Ok(ToolResult::error(UNLOADING_AFTER_CALL));
            }
            Ok(match outcome {
                Ok((content, records)) => {
                    let mut result = ToolResult::text(content);
                    result.structured_content = records.as_object().cloned();
                    result
                }
                Err(error) => {
                    ToolResult::error(format!("schedule: {}\n{}", error.code, error.message))
                }
            })
        })
    }
}

impl ScheduleTool {
    /// One tool call as the owner's operation (A.2, A.3).
    async fn call(
        &self,
        request: ToolRequest,
        branch_id: &str,
    ) -> Result<(String, Value), SchedulerError> {
        let action = request.action;
        let job_id = |request: &ToolRequest| {
            request
                .job_id
                .clone()
                .ok_or_else(|| SchedulerError::new("schedule_invalid", "job_id is required"))
        };
        let value = match action {
            ToolAction::Create | ToolAction::Update => {
                let patch = request
                    .job
                    .ok_or_else(|| SchedulerError::new("schedule_invalid", "job is required"))?;
                let JobPatch {
                    name,
                    schedule,
                    prompt,
                    input_mode,
                } = patch;
                let write = JobWriteRequest {
                    caller: Some(self.caller(branch_id)),
                    job_id: match action {
                        ToolAction::Update => Some(job_id(&request)?),
                        _ => None,
                    },
                    revision: None,
                    name,
                    schedule,
                    prompt,
                    input_mode,
                    target: None,
                    enabled: None,
                };
                match action {
                    ToolAction::Create => self.jobs.create(write).await?,
                    _ => self.jobs.update(write).await?,
                }
            }
            ToolAction::Get => {
                self.jobs
                    .get(JobRequest {
                        job_id: job_id(&request)?,
                    })
                    .await?
            }
            ToolAction::List => self.jobs.list(ListRequest::default()).await?,
            ToolAction::Delete => {
                self.jobs
                    .delete(JobRequest {
                        job_id: job_id(&request)?,
                    })
                    .await?
            }
            ToolAction::SetEnabled => {
                self.jobs
                    .set_enabled(SetEnabledRequest {
                        job_id: job_id(&request)?,
                        enabled: request.enabled.ok_or_else(|| {
                            SchedulerError::new("schedule_invalid", "enabled is required")
                        })?,
                    })
                    .await?
            }
            ToolAction::RunNow => {
                self.jobs
                    .run_now(JobRequest {
                        job_id: job_id(&request)?,
                    })
                    .await?
            }
            ToolAction::History => {
                self.jobs
                    .history(HistoryRequest {
                        job_id: job_id(&request)?,
                        limit: request.limit,
                    })
                    .await?
            }
        };
        Ok(self.reply(action, value))
    }
}

/// The model-facing arguments of `loop`, exactly as the declaration reads them.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoopArgs {
    action: String,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    delay_seconds: Option<i64>,
    #[serde(default)]
    loop_id: Option<String>,
}

struct LoopTool {
    loops: Arc<Loops>,
    config: Arc<SessionConfig>,
    session_id: String,
    /// Cancelled when this generation starts to unload.
    closing: CancellationToken,
}

impl LoopTool {
    /// The loop a `next` or `stop` names: the given id, or the branch's only
    /// live loop.
    async fn target(&self, branch_id: &str, loop_id: Option<&str>) -> Result<String, String> {
        if let Some(id) = loop_id {
            return Ok(id.to_owned());
        }
        let own = self
            .loops
            .list(&self.session_id, branch_id)
            .await
            .map_err(|error| format!("loop: {}\n{}", error.code, error.message))?;
        let mut live: Vec<&loops::Loop> =
            own.iter().filter(|record| record.state.is_live()).collect();
        match live.len() {
            1 => Ok(live.remove(0).loop_id.clone()),
            0 => Err("loop: loop_not_found\nthis branch has no live loop".into()),
            _ => Err(
                "loop: loop_invalid\nthis branch has several live loops; name one with loop_id"
                    .into(),
            ),
        }
    }
}

impl ToolHandler for LoopTool {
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
            if !self.config.interactive
                || self.config.collaboration_role == CollaborationRole::Member
            {
                return Ok(ToolResult::error(LOOP_UNAVAILABLE));
            }
            let args: LoopArgs = match serde_json::from_value(Value::Object(call.input)) {
                Ok(args) => args,
                Err(error) => {
                    return Ok(ToolResult::error(format!("loop: loop_invalid\n{error}")));
                }
            };
            if cancel.is_cancelled() {
                return Ok(ToolResult::error(LOOP_CANCELLED_BEFORE_HANDOVER));
            }
            let branch_id = context.branch_id;
            let outcome = match args.action.as_str() {
                "start" => {
                    let Some(prompt) = args.prompt.filter(|prompt| !prompt.is_empty()) else {
                        return Ok(ToolResult::error(
                            "loop: loop_invalid\nstart requires a prompt",
                        ));
                    };
                    if let Err(message) = prompt_size(&prompt) {
                        return Ok(ToolResult::error(format!("loop: loop_invalid\n{message}")));
                    }
                    let Some(delay) = args.delay_seconds else {
                        return Ok(ToolResult::error(
                            "loop: loop_invalid\nstart requires delay_seconds between 60 and 3600",
                        ));
                    };
                    // The tool never delivers at the call, so its first round
                    // waits the delay it announced (§12.2); the user's entries
                    // leave the delay absent and stay due now.
                    let delay = loops::clamp_next(delay);
                    self.loops
                        .start(StartRequest {
                            session_id: self.session_id.clone(),
                            branch_id: branch_id.clone(),
                            prompt,
                            every_seconds: None,
                            first_delay_seconds: Some(delay),
                        })
                        .await
                        .map(|record| {
                            format!(
                                "loop: started\n{}\nThe first round is due at {}, in {delay} seconds. It is not delivered now: work that is due now belongs to this turn.",
                                loop_preview(&record, &branch_id),
                                record.next_at.as_deref().unwrap_or_default(),
                            )
                        })
                        .map_err(|error| format!("loop: {}\n{}", error.code, error.message))
                }
                "next" => {
                    let loop_id = match self.target(&branch_id, args.loop_id.as_deref()).await {
                        Ok(id) => id,
                        Err(message) => return Ok(ToolResult::error(message)),
                    };
                    let delay = args.delay_seconds.unwrap_or(300);
                    self.loops
                        .next(&self.session_id, &loop_id, delay)
                        .await
                        .map(|record| format!("loop: next\n{}", loop_preview(&record, &branch_id)))
                        .map_err(|error| format!("loop: {}\n{}", error.code, error.message))
                }
                "stop" => {
                    let loop_id = match self.target(&branch_id, args.loop_id.as_deref()).await {
                        Ok(id) => id,
                        Err(message) => return Ok(ToolResult::error(message)),
                    };
                    self.loops
                        .stop(&self.session_id, &loop_id)
                        .await
                        .map(|(record, _)| {
                            format!("loop: stopped\n{}", loop_preview(&record, &branch_id))
                        })
                        .map_err(|error| format!("loop: {}\n{}", error.code, error.message))
                }
                "list" => self
                    .loops
                    .list(&self.session_id, &branch_id)
                    .await
                    .map(|own| format!("loop: list\n{}", loop_listing(&own)))
                    .map_err(|error| format!("loop: {}\n{}", error.code, error.message)),
                other => Err(format!(
                    "loop: loop_invalid\nunknown action {other}; use start, next, stop or list"
                )),
            };
            if self.closing.is_cancelled() {
                return Ok(ToolResult::error(UNLOADING_AFTER_CALL));
            }
            Ok(match outcome {
                Ok(text) => ToolResult::text(text),
                Err(message) => ToolResult::error(message),
            })
        })
    }
}
