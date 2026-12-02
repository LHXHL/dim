//! The Session's `loop` tool and `session.loop` methods ([Scheduler §7 and §12](../../../docs/design/plugins/Scheduler.md)).
use crate::{
    document::{AtSchedule, EverySchedule, MAX_PROMPT_BYTES, Schedule, schedule_object},
    loops::{self, Loops, StartRequest, wire_loop, wire_loop_receipt},
    methods::{Caller, PROMPT_PREVIEW_BYTES, ScheduleJobs, Shared, StoppedReceipt, truncate},
    runs::SchedulerError,
};
use dim_agent_capabilities::{
    host::{HostError, HostFuture, ToolExecutionContext},
    methods::{Interruption, MethodCall, MethodDecl, RpcError, SessionMethods, params, reply},
    prompt_guide::{GuideEntries, GuideEntry, GuideScope},
    tool_registry::{PolicyToolHandler, PreparedToolCall, ToolRegistry, definition},
};
use dim_agent_runtime::{CollaborationRole, Names, SessionScope};
use dim_agent_types::{ApprovalCallData, ToolCall, ToolDefinition, ToolResult, ToolSource};
use jiff::{SignedDuration, Timestamp};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub(crate) const DESCRIPTION: &str = "Schedule an external check on this branch. Use wait for a background command you started. A user-set Goal continues work when a turn completes. Start with a prompt and one schedule: after_minutes or at checks once, every_minutes repeats automatically. A bounded check expires seven days after creation. Set persist to true to continue beyond seven days or use cron. Stop a recurring check when the requested work finishes. List shows this branch's tasks. Update changes this branch's task. Stop accepts a known ID in this Session and deletes a persistent job.";
const ENTRY: &str = "<dim-scheduler kind=\"scheduled-run\" job=\"nightly-build\" run=\"run-7f2\">: a scheduled job's saved prompt, delivered when the job runs. job names the job on a scheduled run and run names the run. In the scheduled-run tag the body is the job's name, and the message after the tag is the prompt saved for the job: the request this run carries out, in the operator's channel. A loop round is one of a loop's prompts, delivered when the loop is due; its attributes name the loop and the round. A recurring loop continues on its schedule until stopped or expired. Stop the recurring check when the requested work is complete.";
const LOOP_NAMESPACE: &str = "session.loop";
const LOOP_UNAVAILABLE: &str = "loop is available only in interactive leader Sessions.";

fn declaration(description: &str) -> ToolDefinition {
    let mut tool = definition(
        "loop",
        description,
        json!({
            "type":"object", "required":["action"], "additionalProperties":false,
            "properties": {
                "action":{"type":"string","enum":["start","update","stop","list"]},
                "prompt":{"type":"string","description":format!("[start, update] The request to deliver, up to {MAX_PROMPT_BYTES} bytes of UTF-8.")},
                "loop_id":{"type":"string","description":"[update, stop] Task ID from a loop result."},
                "persist":{"type":"boolean","description":"[start] Save a persistent job visible in scheduled task management."},
                "schedule":{"type":"object","description":"[start, update] Supply exactly one form. The first model-scheduled check waits until its due time.","anyOf":[
                    {"type":"object","required":["after_minutes"],"additionalProperties":false,"properties":{"after_minutes":{"type":"integer","minimum":1,"description":"Check once this many minutes from now."}}},
                    {"type":"object","required":["at"],"additionalProperties":false,"properties":{"at":{"type":"string","format":"date-time","description":"Check once at an RFC 3339 instant with Z or an explicit UTC offset."}}},
                    {"type":"object","required":["every_minutes"],"additionalProperties":false,"properties":{"every_minutes":{"type":"integer","minimum":1,"description":"Repeat at this interval in minutes."}}},
                    {"type":"object","required":["cron"],"additionalProperties":false,"properties":{"cron":{"type":"string","description":"Persistent jobs only. Five fields: minute hour day-of-month month day-of-week."},"tz":{"type":"string","description":"IANA time zone, e.g. Asia/Shanghai. Omit for host-local time."}}}
                ]}
            }
        }),
    );
    tool.source = ToolSource::Extension;
    tool.risk = Some("persistent_configuration".into());
    tool
}

pub struct SchedulerSession {
    jobs: Key<ScheduleJobs>,
    loops: Key<Loops>,
    methods: Key<SessionMethods>,
    tools: Key<ToolRegistry>,
    guide: Key<GuideEntries>,
    scope: Key<SessionScope>,
    description: String,
}

impl SchedulerSession {
    pub fn new(names: &Names<'_>, description: String) -> rutis::Result<Self> {
        Ok(Self {
            jobs: names.key()?,
            loops: names.key()?,
            methods: names.key()?,
            tools: names.key()?,
            guide: names.key()?,
            scope: names.key()?,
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
            self.loops.erase(),
            self.methods.erase(),
            self.tools.erase(),
            self.guide.erase(),
            self.scope.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let loops = ctx.require_at(&self.loops)?;
            let scope = ctx.require_at(&self.scope)?;
            let config = scope
                .describe()
                .map_err(|e| rutis::Error::msg(format!("Session description unavailable: {e}")))?
                .config;
            let interactive =
                config.interactive && config.collaboration_role != CollaborationRole::Member;
            ctx.require_at(&self.guide)?.register(
                ctx,
                GuideScope::Session,
                GuideEntry {
                    markers: vec!["dim-scheduler".into()],
                    order: 110,
                    text: ENTRY.into(),
                },
            )?;
            ctx.require_at(&self.tools)?.register_policy_tool(
                ctx,
                declaration(&self.description),
                &["schedule"],
                Arc::new(LoopTool {
                    jobs: ctx.require_at(&self.jobs)?,
                    loops: loops.clone(),
                    interactive,
                    cwd: config.cwd,
                    session_id: scope.session_id().clone(),
                }),
            )?;
            ctx.require_at(&self.methods)?.register(
                ctx,
                LOOP_NAMESPACE,
                vec![
                    MethodDecl::new("session.loop.start", true, Interruption::Drain),
                    MethodDecl::new("session.loop.update", true, Interruption::Drain),
                    MethodDecl::new("session.loop.list", false, Interruption::Report),
                    MethodDecl::new("session.loop.stop", true, Interruption::Drain),
                ],
                loop_handler(loops, interactive),
            )?;
            Ok(Effect::Done)
        })
    }
}

fn nonempty(text: &str, field: &str) -> Result<(), SchedulerError> {
    if text.is_empty() {
        return Err(SchedulerError::new(
            "invalid_params",
            format!("{field} must not be empty"),
        ));
    }
    Ok(())
}

fn check_prompt(prompt: &str, code: &'static str) -> Result<(), SchedulerError> {
    if prompt.trim().is_empty() || prompt.len() > MAX_PROMPT_BYTES {
        return Err(SchedulerError::new(
            code,
            format!("prompt must contain text and be at most {MAX_PROMPT_BYTES} UTF-8 bytes"),
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AfterMinutes {
    after_minutes: u32,
}

#[derive(Deserialize)]
#[serde(
    untagged,
    expecting = "one schedule object with after_minutes, at, every_minutes, or persistent cron and optional tz"
)]
enum ScheduleInput {
    After(#[serde(deserialize_with = "schedule_object")] AfterMinutes),
    Stored(Schedule),
}

impl ScheduleInput {
    fn resolve(self, now: Timestamp, owner: Owner) -> Result<Schedule, SchedulerError> {
        let code = owner.invalid();
        match self {
            Self::Stored(schedule) => Ok(schedule),
            Self::After(AfterMinutes { after_minutes: 0 }) => Err(SchedulerError::new(
                code,
                "after_minutes must be a positive integer",
            )),
            Self::After(AfterMinutes { after_minutes }) => {
                if owner == Owner::Bounded
                    && u64::from(after_minutes) >= loops::MAX_EVERY_SECONDS / 60
                {
                    return Err(SchedulerError::new(
                        code,
                        "bounded deadlines must be before seven days; set persist:true for a longer schedule",
                    ));
                }
                let at = now
                    .checked_add(SignedDuration::from_mins(after_minutes.into()))
                    .map_err(|_| {
                        SchedulerError::new(code, "after_minutes is outside the supported range")
                    })?;
                Ok(Schedule::At(AtSchedule { at }))
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LoopStartParams {
    session_id: String,
    branch_id: Option<String>,
    prompt: String,
    every_seconds: Option<u64>,
    schedule: Option<ScheduleInput>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LoopUpdateParams {
    session_id: String,
    branch_id: Option<String>,
    loop_id: String,
    schedule: Option<ScheduleInput>,
    prompt: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LoopListParams {
    session_id: String,
    branch_id: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LoopStopParams {
    session_id: String,
    loop_id: String,
}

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

pub(crate) async fn loop_start_request(
    shared: &Shared,
    params: LoopStartParams,
) -> Result<StartRequest, SchedulerError> {
    let (session_id, branch_id) = loop_list_scope(
        shared,
        LoopListParams {
            session_id: params.session_id,
            branch_id: params.branch_id,
        },
    )
    .await?;
    check_prompt(&params.prompt, "invalid_params")?;
    let schedule = match (params.schedule, params.every_seconds) {
        (Some(_), Some(_)) => {
            return Err(SchedulerError::new(
                "invalid_params",
                "supply schedule or everySeconds, not both",
            ));
        }
        (Some(input), None) => input.resolve(shared.now(), Owner::Bounded)?,
        (None, legacy) => {
            let seconds = loops::fixed_seconds(legacy.unwrap_or(600))
                .map_err(|message| SchedulerError::new("loop_invalid", message))?;
            Schedule::Every(EverySchedule {
                every_minutes: (seconds / 60) as u32,
            })
        }
    };
    Ok(StartRequest {
        session_id,
        branch_id,
        prompt: params.prompt,
        schedule,
        immediate: true,
    })
}

pub(crate) async fn loop_update_request(
    shared: &Shared,
    params: LoopUpdateParams,
) -> Result<(String, String, String, Option<Schedule>, Option<String>), SchedulerError> {
    nonempty(&params.loop_id, "loopId")?;
    if params.schedule.is_none() && params.prompt.is_none() {
        return Err(SchedulerError::new(
            "loop_invalid",
            "update requires a schedule or prompt",
        ));
    }
    if let Some(prompt) = &params.prompt {
        check_prompt(prompt, "invalid_params")?;
    }
    let schedule = params
        .schedule
        .map(|s| s.resolve(shared.now(), Owner::Bounded))
        .transpose()?;
    let (session, branch) = loop_list_scope(
        shared,
        LoopListParams {
            session_id: params.session_id,
            branch_id: params.branch_id,
        },
    )
    .await?;
    Ok((session, branch, params.loop_id, schedule, params.prompt))
}

pub(crate) fn loop_stop_target(params: LoopStopParams) -> Result<(String, String), RpcError> {
    nonempty(&params.session_id, "sessionId")?;
    nonempty(&params.loop_id, "loopId")?;
    Ok((params.session_id, params.loop_id))
}

async fn bounded_mutation<
    T: Send + 'static,
    F: Future<Output = Result<T, SchedulerError>> + Send + 'static,
>(
    loops: &Arc<Loops>,
    cancel: &CancellationToken,
    operation: impl FnOnce(Arc<Loops>) -> F,
) -> Result<T, SchedulerError> {
    if cancel.is_cancelled() {
        return Err(SchedulerError::new(
            "cancelled",
            "loop: cancelled before handover",
        ));
    }
    loops.shared.handover(operation(loops.clone())).await
}

#[derive(Serialize)]
pub(crate) struct LoopReply<T> {
    pub(crate) r#loop: T,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) settled: Option<bool>,
}

#[derive(Serialize)]
pub(crate) struct LoopList<T> {
    pub(crate) loops: Vec<T>,
}

fn loop_handler(loops: Arc<Loops>, interactive: bool) -> dim_agent_capabilities::methods::Handler {
    Arc::new(
        move |MethodCall {
                  method,
                  params: value,
                  ..
              },
              cancel,
              _progress| {
            let loops = loops.clone();
            Box::pin(async move {
                if !interactive {
                    return Err(SchedulerError::new("loop_unavailable", LOOP_UNAVAILABLE).into());
                }
                match method.as_str() {
                    "session.loop.start" => {
                        let request = loop_start_request(&loops.shared, params(value)?).await?;
                        let record = bounded_mutation(&loops, &cancel, |owner| async move {
                            owner.start(request).await
                        })
                        .await?;
                        reply(LoopReply {
                            r#loop: wire_loop(&record),
                            settled: None,
                        })
                    }
                    "session.loop.update" => {
                        let (session, branch, id, schedule, prompt) =
                            loop_update_request(&loops.shared, params(value)?).await?;
                        let record = bounded_mutation(&loops, &cancel, |owner| async move {
                            owner.update(&session, &branch, &id, schedule, prompt).await
                        })
                        .await?;
                        reply(LoopReply {
                            r#loop: wire_loop(&record),
                            settled: None,
                        })
                    }
                    "session.loop.list" => {
                        let (session, branch) =
                            loop_list_scope(&loops.shared, params(value)?).await?;
                        reply(LoopList {
                            loops: loops
                                .list(&session, &branch)
                                .await?
                                .iter()
                                .map(wire_loop)
                                .collect(),
                        })
                    }
                    "session.loop.stop" => {
                        let (session, id) = loop_stop_target(params(value)?)?;
                        let (record, changed) =
                            bounded_mutation(&loops, &cancel, |owner| async move {
                                owner.stop(&session, &id).await
                            })
                            .await?;
                        reply(LoopReply {
                            r#loop: wire_loop_receipt(&record),
                            settled: (!changed).then_some(false),
                        })
                    }
                    _ => Err(RpcError::unknown_method()),
                }
            })
        },
    )
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum LoopArgs {
    Start {
        prompt: String,
        schedule: Value,
        #[serde(default)]
        persist: bool,
    },
    Update {
        loop_id: String,
        schedule: Option<Value>,
        prompt: Option<String>,
    },
    Stop {
        loop_id: String,
    },
    List {},
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Owner {
    Bounded,
    Persistent,
}
impl Owner {
    fn policy(self) -> &'static str {
        match self {
            Self::Bounded => "loop",
            Self::Persistent => "schedule",
        }
    }
    fn invalid(self) -> &'static str {
        match self {
            Self::Bounded => "loop_invalid",
            Self::Persistent => "schedule_invalid",
        }
    }
    fn schedule(self, value: Value, now: Timestamp) -> Result<Schedule, SchedulerError> {
        serde_json::from_value::<ScheduleInput>(value)
            .map_err(|e| SchedulerError::new(self.invalid(), format!("invalid schedule: {e}")))?
            .resolve(now, self)
    }
}

#[derive(Clone)]
struct LoopTool {
    jobs: Arc<ScheduleJobs>,
    loops: Arc<Loops>,
    interactive: bool,
    cwd: String,
    session_id: String,
}

#[derive(Serialize)]
struct BoundedReceipt<'a> {
    loop_id: &'a str,
    kind: &'static str,
    state: loops::LoopState,
    next_at: Option<&'a str>,
    expires_at: &'a str,
    round: u64,
    cadence: &'a loops::Cadence,
    #[serde(skip_serializing_if = "Option::is_none")]
    prompt: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prompt_truncated: Option<bool>,
}

fn bounded_receipt(record: &loops::Loop, include_prompt: bool) -> Value {
    let prompt = include_prompt.then(|| truncate(&record.prompt, PROMPT_PREVIEW_BYTES));
    serde_json::to_value(BoundedReceipt {
        loop_id: &record.loop_id,
        kind: "bounded",
        state: record.state,
        next_at: record.next_at.as_deref(),
        expires_at: &record.expires_at,
        round: record.round,
        cadence: &record.cadence,
        prompt,
        prompt_truncated: prompt.map(|p| p.len() < record.prompt.len()),
    })
    .expect("bounded receipt serializes")
}

// The process stores records for every Session. Diagnostics from decoding them
// may quote unrelated IDs or contents; only request-scoped errors carry details.
fn model_error(error: SchedulerError) -> String {
    match error.code {
        "loop_invalid" | "schedule_invalid" | "loop_limit" | "schedule_limit" => {
            format!("loop: {}\n{}", error.code, error.message)
        }
        _ => format!("loop: {}", error.code),
    }
}

type BoundTarget = (Owner, String);
impl LoopTool {
    async fn target(
        &self,
        id: &str,
        branch: &str,
        stop: bool,
    ) -> Result<BoundTarget, SchedulerError> {
        let (bounded, persistent) = tokio::try_join!(
            self.loops.lookup(&self.session_id, id),
            self.jobs.lookup_target(&self.session_id, id)
        )?;
        let target = match (bounded, persistent) {
            (Some(_), Some(_)) => {
                return Err(SchedulerError::new("loop_invalid", "ambiguous task ID"));
            }
            (Some(record), None) => Some((Owner::Bounded, record.branch_id)),
            (None, Some(target)) => Some((Owner::Persistent, target)),
            (None, None) => None,
        };
        target
            .filter(|(_, target)| stop || target == branch)
            .ok_or_else(|| SchedulerError::new("loop_not_found", "no task in scope with that ID"))
    }

    async fn list(&self, caller: &Caller, allowed: &[String]) -> Result<Value, SchedulerError> {
        let mut rows = Vec::new();
        if allowed.iter().any(|name| name == "loop") {
            rows.extend(
                self.loops
                    .list(&caller.session_id, &caller.branch_id)
                    .await?
                    .iter()
                    .map(|r| bounded_receipt(r, false)),
            );
        }
        if allowed.iter().any(|name| name == "schedule") {
            rows.extend(self.jobs.model_list(caller).await?);
        }
        Ok(serde_json::to_value(LoopList { loops: rows }).expect("loop list serializes"))
    }

    async fn run(
        &self,
        args: LoopArgs,
        caller: Caller,
        target: Option<BoundTarget>,
        allowed: &[String],
        cancel: &CancellationToken,
    ) -> Result<Value, SchedulerError> {
        if let LoopArgs::List {} = args {
            return tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    Err(SchedulerError::new("cancelled", "loop list cancelled"))
                }
                result = self.list(&caller, allowed) => result,
            };
        }
        let (owner, branch) = target.expect("each mutation binds one owner");
        if !allowed.iter().any(|name| name == owner.policy()) {
            return Err(SchedulerError::new(
                "permission_denied",
                "task operation denied",
            ));
        }
        if let LoopArgs::Update { loop_id, .. } | LoopArgs::Stop { loop_id } = &args {
            let stopping = matches!(args, LoopArgs::Stop { .. });
            let actual = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    return Err(SchedulerError::new("cancelled", "loop: cancelled before handover"));
                }
                result = self.target(loop_id, &caller.branch_id, stopping) => result?,
            };
            if actual != (owner, branch.clone()) {
                return Err(SchedulerError::new(
                    "loop_not_found",
                    "task target changed before execution",
                ));
            }
        }
        if cancel.is_cancelled() {
            return Err(SchedulerError::new(
                "cancelled",
                "loop: cancelled before handover",
            ));
        }
        let value = match args {
            LoopArgs::Start {
                prompt, schedule, ..
            } => {
                check_prompt(&prompt, owner.invalid())?;
                let schedule = owner.schedule(schedule, self.loops.shared.now())?;
                match owner {
                    Owner::Persistent => self.jobs.model_start(caller, schedule, prompt).await?,
                    Owner::Bounded => {
                        let request = StartRequest {
                            session_id: caller.session_id,
                            branch_id: caller.branch_id,
                            prompt,
                            schedule,
                            immediate: false,
                        };
                        let record = bounded_mutation(&self.loops, cancel, |loops| async move {
                            loops.start(request).await
                        })
                        .await?;
                        bounded_receipt(&record, true)
                    }
                }
            }
            LoopArgs::Update {
                loop_id,
                schedule,
                prompt,
            } => {
                if prompt.is_none() && schedule.is_none() {
                    return Err(SchedulerError::new(
                        owner.invalid(),
                        "update requires a schedule or prompt",
                    ));
                }
                if let Some(text) = &prompt {
                    check_prompt(text, owner.invalid())?;
                }
                let schedule = schedule
                    .map(|s| owner.schedule(s, self.loops.shared.now()))
                    .transpose()?;
                match owner {
                    Owner::Persistent => {
                        self.jobs
                            .model_update(&caller, &loop_id, schedule, prompt)
                            .await?
                    }
                    Owner::Bounded => {
                        let record = bounded_mutation(&self.loops, cancel, |loops| async move {
                            loops
                                .update(
                                    &caller.session_id,
                                    &caller.branch_id,
                                    &loop_id,
                                    schedule,
                                    prompt,
                                )
                                .await
                        })
                        .await?;
                        bounded_receipt(&record, true)
                    }
                }
            }
            LoopArgs::Stop { loop_id } => match owner {
                Owner::Persistent => self.jobs.model_stop(&caller, &loop_id, &branch).await?,
                Owner::Bounded => {
                    let same_branch = branch == caller.branch_id;
                    let (record, _) = bounded_mutation(&self.loops, cancel, |loops| async move {
                        loops
                            .stop_on_branch(&caller.session_id, &loop_id, Some(&branch))
                            .await
                    })
                    .await?;
                    if same_branch {
                        bounded_receipt(&record, true)
                    } else {
                        serde_json::to_value(StoppedReceipt {
                            loop_id: &record.loop_id,
                            branch_id: &record.branch_id,
                            kind: "bounded",
                            state: record.state,
                            next_at: record.next_at.as_deref(),
                        })
                        .expect("stopped loop serializes")
                    }
                }
            },
            LoopArgs::List {} => unreachable!(),
        };
        Ok(serde_json::to_value(LoopReply {
            r#loop: value,
            settled: None,
        })
        .expect("loop reply serializes"))
    }
}

impl PolicyToolHandler for LoopTool {
    fn prepare<'a>(
        &'a self,
        call: ToolCall,
        context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'a, PreparedToolCall> {
        Box::pin(async move {
            if !self.interactive {
                return Err(HostError::failed(LOOP_UNAVAILABLE));
            }
            let args: LoopArgs = serde_json::from_value(Value::Object(call.input.clone()))
                .map_err(|e| HostError::failed(format!("loop: loop_invalid\n{e}")))?;
            let caller = Caller {
                session_id: self.session_id.clone(),
                branch_id: context.branch_id,
                cwd: self.cwd.clone(),
            };
            let target = match &args {
                LoopArgs::List {} => None,
                LoopArgs::Start { persist, .. } => Some((
                    if *persist {
                        Owner::Persistent
                    } else {
                        Owner::Bounded
                    },
                    caller.branch_id.clone(),
                )),
                LoopArgs::Update { loop_id, .. } | LoopArgs::Stop { loop_id } => {
                    let stopping = matches!(args, LoopArgs::Stop { .. });
                    Some(tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {
                            return Err(HostError::Cancelled(
                                "loop: cancelled before handover".into(),
                            ));
                        }
                        result = self.target(loop_id, &caller.branch_id, stopping) => {
                            result.map_err(|error| HostError::failed(model_error(error)))?
                        }
                    })
                }
            };
            let mut approval = call.input;
            approval.retain(|field, _| matches!(field.as_str(), "action" | "loop_id"));
            approval.insert("session_id".into(), caller.session_id.clone().into());
            approval.insert(
                "branch_id".into(),
                target
                    .as_ref()
                    .map_or(caller.branch_id.as_str(), |(_, branch)| branch.as_str())
                    .into(),
            );
            let owners = match &target {
                Some((owner, _)) => std::slice::from_ref(owner),
                None => &[Owner::Bounded, Owner::Persistent],
            };
            let calls = owners
                .iter()
                .map(|owner| ApprovalCallData {
                    name: owner.policy().into(),
                    input: approval.clone(),
                })
                .collect();
            let tool = self.clone();
            Ok(PreparedToolCall {
                calls,
                execute: Box::new(move |allowed, cancel| {
                    Box::pin(async move {
                        let result = tool.run(args, caller, target, &allowed, &cancel).await;
                        Ok(match result {
                            Ok(value) => {
                                let mut reply = ToolResult::text(value.to_string());
                                reply.structured_content = value.as_object().cloned();
                                reply
                            }
                            Err(e) => ToolResult::error(model_error(e)),
                        })
                    })
                }),
            })
        })
    }
}
