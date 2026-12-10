use crate::{
    evidence::{ErrorReference, Snapshot, valid_client_label},
    render::{self, InstructionsStatus, Reviewed},
};
use dim_agent_capabilities::{
    methods::{Caller, Handler, Interruption, MethodCall, MethodDecl, RpcError, params, reply},
    timeline_tree::TimelineTree,
};
use dim_agent_runtime::{SessionLifecycle, SessionScope};
use dim_agent_types::ModelId;
use rutis::{Ctx, host::CtxHost};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashMap,
    future::{pending, ready},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;
use tokio_util::{
    sync::{CancellationToken, DropGuard},
    task::TaskTracker,
};
use uuid::Uuid;

const LIFETIME: Duration = Duration::from_secs(5 * 60);
const DRAFT_LIMIT: usize = 16;
const INPUT_LIMIT: usize = 1024;

pub(super) struct Session {
    pub(super) id: String,
    pub(super) home: String,
    pub(super) lifecycle: Arc<SessionLifecycle>,
    pub(super) scope: Arc<SessionScope>,
    pub(super) tree: Arc<TimelineTree>,
}

pub(super) fn prepare(
    ctx: &Ctx,
    namespace: &str,
    session: Option<Session>,
) -> rutis::Result<(Vec<MethodDecl>, Handler)> {
    let owner = Arc::new(Reports {
        session,
        ctx: ctx.clone(),
        drafts: Mutex::default(),
        stop: ctx.cancellation_token(),
        tasks: TaskTracker::new(),
    });
    let cleanup = owner.clone();
    ctx.effect(move || async move {
        cleanup.stop.cancel();
        cleanup.tasks.close();
        cleanup.tasks.wait().await;
        cleanup.drafts.lock().unwrap().clear();
        Ok(())
    })?;

    let decls = ["prepare", "plan", "generate", "cancel"]
        .into_iter()
        .map(|method| MethodDecl::new(&format!("{namespace}.{method}"), true, Interruption::Report))
        .collect();
    let handler: Handler = Arc::new(move |mut call, cancel, _| {
        let owner = owner.clone();
        Box::pin(async move {
            let caller = call.origin.caller.take().ok_or_else(|| {
                RpcError::service(
                    "caller_required",
                    "Report methods require a client connection",
                )
            })?;
            let interrupted = async {
                tokio::select! {
                    _ = caller.closed() => {},
                    _ = owner.stop.cancelled() => {},
                    _ = owner.session_closing() => {},
                    _ = cancel.cancelled() => {},
                }
            };
            tokio::pin!(interrupted);
            let result = tokio::select! {
                biased;
                _ = &mut interrupted => return Err(cancelled()),
                result = owner.call(call, &caller) => result?,
            };
            tokio::select! {
                biased;
                _ = interrupted => Err(cancelled()),
                result = ready(result) => Ok(result),
            }
        })
    });
    Ok((decls, handler))
}

struct Reports {
    session: Option<Session>,
    ctx: Ctx,
    drafts: Mutex<HashMap<String, Draft>>,
    stop: CancellationToken,
    tasks: TaskTracker,
}

struct Draft {
    id: Uuid,
    snapshot: Snapshot,
    plan: Option<Plan>,
    running: Option<GenerationRun>,
    expires: Instant,
    _drop: DropGuard,
    hold_task: Option<tokio::task::JoinHandle<()>>,
}

impl Draft {
    async fn release_hold(self) {
        drop(self._drop);
        if let Some(task) = self.hold_task {
            let _ = task.await;
        }
    }
}

struct GenerationRun {
    plan_id: Uuid,
    cancelled: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Prepare {
    error: Option<ErrorReference>,
    client_version: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Generation {
    Local,
    Model { model: ModelId },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PlanRequest {
    report_id: Uuid,
    generation: Generation,
    redact: bool,
    include_conversation: Option<bool>,
    instructions: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Plan {
    plan_id: Uuid,
    evidence: Reviewed,
    instructions_status: InstructionsStatus,
    generation: Generation,
    #[serde(flatten)]
    rendered: render::Rendered,
}

impl Plan {
    fn local(
        evidence: Reviewed,
        instructions_status: InstructionsStatus,
    ) -> Result<Self, RpcError> {
        let rendered = evidence.render()?;
        Ok(Self {
            plan_id: Uuid::new_v4(),
            evidence,
            instructions_status,
            generation: Generation::Local,
            rendered,
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PrepareReply<'a> {
    report_id: Uuid,
    plan: &'a Plan,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_model: Option<ModelId>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CancelReply {
    cancelled: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Generate {
    report_id: Uuid,
    plan_id: Uuid,
}

#[derive(Deserialize)]
#[serde(
    tag = "target",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Cancel {
    Generation { report_id: Uuid, plan_id: Uuid },
    Report { report_id: Uuid },
}

impl Reports {
    async fn session_closing(&self) {
        match &self.session {
            Some(session) => session.lifecycle.closing().await,
            None => pending().await,
        }
    }

    async fn call(self: &Arc<Self>, call: MethodCall, caller: &Caller) -> Result<Value, RpcError> {
        let MethodCall {
            method,
            params: mut value,
            ..
        } = call;
        if self.session.is_some() {
            value
                .as_object_mut()
                .ok_or_else(|| RpcError::invalid("Expected report parameters"))?
                .remove("sessionId");
        }

        match method.rsplit('.').next() {
            Some("prepare") => self.prepare(caller, value).await,
            Some("plan") => self.plan(caller.id(), value),
            Some("generate") => self.generate(caller.id(), params(value)?).await,
            Some("cancel") => self.cancel(caller.id(), params(value)?).await,
            _ => unreachable!("registered report method"),
        }
    }

    async fn prepare(self: &Arc<Self>, caller: &Caller, value: Value) -> Result<Value, RpcError> {
        if value.get("error").is_some_and(Value::is_null) {
            return Err(RpcError::invalid("Expected an error reference"));
        }
        if let Some(observed) = value.pointer("/error/observed")
            && observed.to_string().len() > INPUT_LIMIT
        {
            return Err(RpcError::invalid("Observed error exceeds 1 KiB"));
        }
        let Prepare {
            error,
            client_version,
        } = params(value)?;
        if let Some(label) = &client_version
            && !valid_client_label(label)
        {
            return Err(RpcError::invalid("Invalid client version"));
        }
        if error.is_some() && client_version.is_some() {
            return Err(RpcError::invalid(
                "Client version belongs to the observed error",
            ));
        }
        let (snapshot, default_model) = match (&self.session, error) {
            (session, Some(error)) => error.capture(session.as_ref().map(|s| &*s.tree)).await?,
            (Some(session), None) => Snapshot::capture_session(session, client_version).await,
            (None, None) => return Err(RpcError::invalid("Expected an observed error")),
        };
        let (evidence, status) = render::review(&snapshot, true, false, "");
        let plan = Plan::local(evidence, status)?;
        let id = Uuid::new_v4();
        let answer = reply(PrepareReply {
            report_id: id,
            plan: &plan,
            default_model,
        })?;

        let expires = Instant::now() + LIFETIME;
        let token = CancellationToken::new();
        let drop_guard = token.clone().drop_guard();
        let hold_task = if let Some(session) = &self.session {
            let (acquired_tx, acquired_rx) = tokio::sync::oneshot::channel::<()>();
            let wait_token = token.clone();
            let scope = session.scope.clone();
            let ctx = self.ctx.clone();
            let task = self.tasks.spawn(async move {
                let _ = scope
                    .keep(&ctx, move || {
                        Box::pin(async move {
                            let _ = acquired_tx.send(());
                            wait_token.cancelled().await;
                            Ok(serde_json::Value::Null)
                        })
                    })
                    .await;
            });
            if acquired_rx.await.is_err() {
                drop(drop_guard);
                let _ = task.await;
                return Err(cancelled());
            }
            Some(task)
        } else {
            None
        };
        let caller_id = caller.id().to_owned();
        let mut new_hold = Some((drop_guard, hold_task));
        let (ended, refused) = {
            let mut drafts = self.drafts.lock().unwrap();
            let now = Instant::now();
            let expired: Vec<String> = drafts
                .iter()
                .filter(|(_, draft)| draft.expires <= now)
                .map(|(caller, _)| caller.clone())
                .collect();
            let mut ended: Vec<Draft> = expired
                .into_iter()
                .filter_map(|caller| drafts.remove(&caller))
                .collect();
            let refused = if drafts.len() >= DRAFT_LIMIT && !drafts.contains_key(&caller_id) {
                Some(RpcError::service("report_busy", "Too many open reports"))
            } else if drafts
                .get(&caller_id)
                .is_some_and(|draft| draft.running.is_some())
            {
                Some(busy())
            } else {
                let (_drop, hold_task) = new_hold.take().expect("new draft hold");
                if let Some(previous) = drafts.insert(
                    caller_id.clone(),
                    Draft {
                        id,
                        snapshot,
                        plan: Some(plan),
                        running: None,
                        expires,
                        _drop,
                        hold_task,
                    },
                ) {
                    ended.push(previous);
                }
                None
            };
            (ended, refused)
        };
        if refused.is_none() {
            let owner = self.clone();
            let closed = caller.closed();
            self.tasks.spawn(async move {
                tokio::select! {
                    _ = token.cancelled() => return,
                    _ = owner.stop.cancelled() => {},
                    _ = owner.session_closing() => {},
                    _ = closed => {},
                    _ = tokio::time::sleep_until(expires) => {},
                }
                let ended = {
                    let mut drafts = owner.drafts.lock().unwrap();
                    if drafts.get(&caller_id).is_some_and(|draft| draft.id == id) {
                        drafts.remove(&caller_id)
                    } else {
                        None
                    }
                };
                if let Some(draft) = ended {
                    draft.release_hold().await;
                }
            });
        }
        for draft in ended {
            draft.release_hold().await;
        }
        if let Some(error) = refused {
            if let Some((drop_guard, hold_task)) = new_hold {
                drop(drop_guard);
                if let Some(task) = hold_task {
                    let _ = task.await;
                }
            }
            return Err(error);
        }
        Ok(answer)
    }

    fn plan(&self, caller: &str, value: Value) -> Result<Value, RpcError> {
        if let Some(model) = value
            .pointer("/generation/model")
            .and_then(Value::as_object)
            && model.len() != 2
        {
            return Err(RpcError::invalid("Invalid model identity"));
        }
        let request: PlanRequest = params(value)?;
        let instructions = request.instructions.as_deref().unwrap_or_default();
        if instructions.len() > INPUT_LIMIT {
            return Err(RpcError::invalid("Instructions exceed 1 KiB"));
        }
        if let Generation::Model { model } = request.generation {
            if model.provider_id.is_empty() || model.model_id.is_empty() {
                return Err(RpcError::invalid("Invalid model identity"));
            }
            return Err(RpcError::service(
                "report_model_unavailable",
                "Model-assisted reports are unavailable",
            ));
        }
        let mut drafts = self.drafts.lock().unwrap();
        let draft = get(&mut drafts, caller, request.report_id)?;
        if draft.running.is_some() {
            return Err(busy());
        }
        let (evidence, status) = render::review(
            &draft.snapshot,
            request.redact,
            request.include_conversation.unwrap_or(!request.redact),
            instructions,
        );
        let plan = Plan::local(evidence, status)?;
        let response = reply(&plan)?;
        draft.plan = Some(plan);
        Ok(response)
    }

    async fn generate(&self, caller: &str, request: Generate) -> Result<Value, RpcError> {
        let plan = {
            let mut drafts = self.drafts.lock().unwrap();
            let draft = get(&mut drafts, caller, request.report_id)?;
            if draft.running.is_some() {
                return Err(busy());
            }
            let plan = draft
                .plan
                .take_if(|plan| plan.plan_id == request.plan_id)
                .ok_or_else(|| {
                    RpcError::service(
                        "report_plan_stale",
                        "The report plan has changed or was consumed",
                    )
                })?;
            draft.running = Some(GenerationRun {
                plan_id: plan.plan_id,
                cancelled: false,
            });
            plan
        };
        let response = plan.rendered.generate();
        let (response, ended) = {
            let mut drafts = self.drafts.lock().unwrap();
            let draft = get(&mut drafts, caller, request.report_id)?;
            let run = draft
                .running
                .take()
                .expect("the running report owns this draft");
            if run.cancelled {
                return Err(cancelled());
            }
            let response = response?;
            let ended = drafts.remove(caller);
            (response, ended)
        };
        if let Some(draft) = ended {
            draft.release_hold().await;
        }
        Ok(response)
    }

    async fn cancel(&self, caller: &str, request: Cancel) -> Result<Value, RpcError> {
        let (cancelled, ended) = {
            let mut drafts = self.drafts.lock().unwrap();
            match request {
                Cancel::Generation { report_id, plan_id } => {
                    let draft = get(&mut drafts, caller, report_id)?;
                    let cancelled = match draft.running.as_mut() {
                        Some(run) if run.plan_id == plan_id && !run.cancelled => {
                            run.cancelled = true;
                            true
                        }
                        _ => false,
                    };
                    (cancelled, None)
                }
                Cancel::Report { report_id } => {
                    get(&mut drafts, caller, report_id)?;
                    let ended = drafts.remove(caller);
                    (true, ended)
                }
            }
        };
        if let Some(draft) = ended {
            draft.release_hold().await;
        }
        reply(CancelReply { cancelled })
    }
}

fn get<'a>(
    drafts: &'a mut HashMap<String, Draft>,
    caller: &str,
    id: Uuid,
) -> Result<&'a mut Draft, RpcError> {
    drafts
        .get_mut(caller)
        .filter(|draft| draft.id == id && draft.expires > Instant::now())
        .ok_or_else(|| RpcError::service("report_not_found", "Report draft is unavailable"))
}

fn busy() -> RpcError {
    RpcError::service("report_busy", "A report generation is settling")
}

fn cancelled() -> RpcError {
    RpcError::service("report_cancelled", "The report call was cancelled")
}
