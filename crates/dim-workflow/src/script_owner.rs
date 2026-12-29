use crate::run_archive::{
    ArchiveError, CallerRef, ReportState, ReportTarget, RunArchive, RunRecord, RunSource, RunState,
    StartedBy, now,
};
use crate::script_definition::LegacyArtifact;
use crate::script_engine::{RunControl, RunEngine};
use crate::script_events::{Events, SessionNotices};
use crate::script_report::{self, Delivery, ReportSink, Reports};
use crate::script_run::{self, Control, ReadOutput, ReadRun, StartRun, SubmitRun};
use crate::script_stage::{SessionStages, sessions};
use dim_agent_capabilities::methods::ManagementMethods;
use dim_agent_capabilities::methods::{
    Handler, Interruption, MethodCall, MethodDecl, RpcError, params,
};
use dim_agent_capabilities::{
    Empty, ProcessActivity, ProcessActivityError, SessionPermissions, Sessions,
};
use dim_agent_runtime::{AgentBuilder, Names, PartRegistry, PartScope, PublicService};
use dim_agent_types::PermissionPolicy;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis::{Ctx, Error};
use rutis_bridge::session::{HostDispatch, host_key};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

const NAMESPACE: &str = "workflow";
const AUTHORING_SKILL: &str = include_str!("../skills/workflow-authoring/SKILL.md");
const AUTHORING_PLUGIN: &str = "workflow";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, thiserror::Error)]
#[error("{message}")]
pub struct WorkflowError {
    pub code: String,
    pub message: String,
}

impl WorkflowError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
        }
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new("invalid_params", message)
    }

    pub fn run_not_found() -> Self {
        Self::new("run_not_found", "the run was not found")
    }

    pub fn service_reloading() -> Self {
        Self::new("service_reloading", "the Workflow owner is unloading")
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Caller {
    pub session_id: String,
    pub branch_id: String,
    pub call_id: String,
    pub cwd: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunAction {
    List,
    Start,
    Submit,
    Status,
    Read,
    Control,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ControlAction {
    Pause,
    Resume,
    Stop,
}

impl From<ControlAction> for Control {
    fn from(action: ControlAction) -> Self {
        match action {
            ControlAction::Pause => Self::Pause,
            ControlAction::Resume => Self::Resume,
            ControlAction::Stop => Self::Stop,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunRequest {
    pub action: RunAction,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub source: Option<RunSource>,
    #[serde(default)]
    pub params: Option<Map<String, Value>>,
    #[serde(default)]
    pub script: Option<String>,
    #[serde(default)]
    pub args: Option<Value>,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub call_index: Option<u32>,
    #[serde(default)]
    pub attempt: Option<u32>,
    #[serde(default)]
    pub offset: Option<u64>,
    #[serde(default)]
    pub control: Option<ControlAction>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
    pub caller: Caller,
}

impl RunRequest {
    fn validate_action_fields(&self) -> Result<(), WorkflowError> {
        let allowed: &[&str] = match self.action {
            RunAction::List => &[],
            RunAction::Start => &["name", "source", "params"],
            RunAction::Submit => &["script", "args"],
            RunAction::Status => &["run_id", "cursor", "limit"],
            RunAction::Read => &["run_id", "call_index", "attempt", "offset"],
            RunAction::Control => &["run_id", "control"],
        };
        let mut rejected = Vec::new();
        for (name, present) in [
            ("name", self.name.is_some()),
            ("source", self.source.is_some()),
            ("params", self.params.is_some()),
            ("script", self.script.is_some()),
            ("args", self.args.is_some()),
            ("run_id", self.run_id.is_some()),
            ("call_index", self.call_index.is_some()),
            ("attempt", self.attempt.is_some()),
            ("offset", self.offset.is_some()),
            ("control", self.control.is_some()),
            ("cursor", self.cursor.is_some()),
            ("limit", self.limit.is_some()),
        ] {
            if present && !allowed.contains(&name) {
                rejected.push(name);
            }
        }
        if !rejected.is_empty() {
            return Err(WorkflowError::invalid_params(format!(
                "{} does not accept {}",
                self.action.name(),
                rejected.join(", ")
            )));
        }
        Ok(())
    }
}

impl RunAction {
    fn name(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Start => "start",
            Self::Submit => "submit",
            Self::Status => "status",
            Self::Read => "read",
            Self::Control => "control",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RunReply {
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured: Option<Value>,
}

impl RunReply {
    pub fn with_structured(content: impl Into<String>, structured: Value) -> Self {
        Self {
            content: content.into(),
            structured: Some(structured),
        }
    }
}

pub type RunControls = std::sync::Mutex<BTreeMap<String, Arc<RunControl>>>;

pub struct Shared {
    pub archive: Arc<RunArchive>,
    pub engine: Arc<RunEngine>,
    pub sessions: Arc<dyn HostDispatch>,
    sessions_service: Arc<Sessions>,
    pub activity: Arc<ProcessActivity>,
    pub ctx: Ctx,
    pub closing: CancellationToken,
    pub tasks: TaskTracker,
    pub admission: tokio::sync::Mutex<()>,
    pub runs: RunControls,
    pub reports: Arc<Reports>,
    pub events: Arc<Events>,
    legacy_logged: Mutex<BTreeSet<String>>,
}

impl Shared {
    pub fn available(&self) -> Result<(), WorkflowError> {
        if self.closing.is_cancelled() {
            return Err(WorkflowError::service_reloading());
        }
        Ok(())
    }

    pub async fn host_policy(&self) -> Result<PermissionPolicy, WorkflowError> {
        self.sessions_service
            .permission_defaults(Empty {})
            .await
            .map_err(|error| WorkflowError::new("service_reloading", error.to_string()))
    }

    pub async fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) -> bool {
        let Some(slot) = self.reserve_spawn().await else {
            return false;
        };
        slot.send(Box::pin(task)).is_ok()
    }

    pub async fn reserve_spawn(
        &self,
    ) -> Option<tokio::sync::oneshot::Sender<BoxFuture<'static, ()>>> {
        if self.closing.is_cancelled() {
            return None;
        }
        let (admitted_tx, admitted_rx) = tokio::sync::oneshot::channel();
        let (work_tx, work_rx) = tokio::sync::oneshot::channel::<BoxFuture<'static, ()>>();
        let activity = self.activity.clone();
        let ctx = self.ctx.clone();
        self.tasks.spawn(async move {
            let _ = ProcessActivity::keep_typed(&activity, &ctx, move || async move {
                let _ = admitted_tx.send(true);
                if let Ok(task) = work_rx.await {
                    task.await;
                }
            })
            .await;
        });
        admitted_rx.await.unwrap_or(false).then_some(work_tx)
    }

    pub fn spawn_unheld(&self, task: impl Future<Output = ()> + Send + 'static) {
        if !self.closing.is_cancelled() {
            self.tasks.spawn(task);
        }
    }

    pub async fn activated(&self) -> bool {
        tokio::select! {
            biased;
            _ = self.closing.cancelled() => false,
            activated = self.activity.activated() => activated,
        }
    }

    pub fn log_legacy(&self, artifacts: &[LegacyArtifact]) {
        for artifact in artifacts {
            if !self
                .legacy_logged
                .lock()
                .expect("workflow legacy log")
                .insert(artifact.key())
            {
                continue;
            }
            tracing::warn!(
                path = %artifact.path().display(),
                "legacy workflow data is kept and ignored: {}",
                artifact.describe()
            );
        }
    }
}

pub struct WorkflowRuns {
    shared: Arc<Shared>,
}

impl PublicService for WorkflowRuns {}

#[rutis::service]
impl WorkflowRuns {
    pub async fn call(&self, ctx: &Ctx, mut request: RunRequest) -> Value {
        let Some(scope) = dim_agent_runtime::SessionScope::from_ctx(ctx) else {
            return json!({
                "code": "run_not_found",
                "message": "the calling Session could not be established",
            });
        };
        request.caller.session_id = scope.session_id();
        self.call_local(request).await
    }

    pub(crate) async fn call_local(&self, request: RunRequest) -> Value {
        match self.call_checked(request).await {
            Ok(reply) => {
                let mut value = json!({ "content": reply.content });
                if let Some(structured) = reply.structured {
                    value["structured"] = structured;
                }
                value
            }
            Err(error) => json!({ "code": error.code, "message": error.message }),
        }
    }

    async fn call_checked(&self, request: RunRequest) -> Result<RunReply, WorkflowError> {
        request.validate_action_fields()?;
        let shared = &self.shared;
        shared.available()?;
        let caller = request.caller.clone();
        let report_to = ReportTarget {
            session_id: caller.session_id.clone(),
            branch_id: caller.branch_id.clone(),
        };
        let started_by = StartedBy::Tool;
        match request.action {
            RunAction::List => {
                let value = script_run::listing(shared, &caller.cwd)?;
                Ok(list_reply(&value))
            }
            RunAction::Start => {
                let name = request
                    .name
                    .clone()
                    .ok_or_else(|| WorkflowError::invalid_params("start needs a script name"))?;
                let source = request.source;
                let params = request.params;
                ProcessActivity::keep_typed(&shared.activity, &shared.ctx, || async move {
                    let run = script_run::start(
                        shared,
                        StartRun {
                            name,
                            source,
                            cwd: caller.cwd.clone(),
                            args: start_args(params),
                            report_to: Some(report_to),
                            caller: caller_ref(&caller),
                            started_by,
                            policy_cap: None,
                            cancel: None,
                        },
                    )
                    .await?;
                    Ok(started_reply(&run))
                })
                .await
                .map_err(admission_error)?
            }
            RunAction::Submit => {
                let script = request
                    .script
                    .clone()
                    .ok_or_else(|| WorkflowError::invalid_params("submit needs a script"))?;
                let args = request.args.unwrap_or_else(|| json!({}));
                ProcessActivity::keep_typed(&shared.activity, &shared.ctx, || async move {
                    let run = script_run::submit(
                        shared,
                        SubmitRun {
                            script,
                            args,
                            cwd: caller.cwd.clone(),
                            report_to: Some(report_to),
                            caller: caller_ref(&caller),
                            started_by,
                            policy_cap: None,
                            cancel: None,
                        },
                    )
                    .await?;
                    Ok(started_reply(&run))
                })
                .await
                .map_err(admission_error)?
            }
            RunAction::Status => match request.run_id.clone() {
                Some(run_id) => {
                    let value = script_run::status(
                        &shared.archive,
                        &shared.events,
                        &run_id,
                        request.cursor.as_deref(),
                        request.limit,
                        Some(&caller),
                    )?;
                    Ok(status_reply(&value))
                }
                None => {
                    let value = script_run::recent(
                        &shared.archive,
                        &shared.events,
                        request.cursor.as_deref(),
                        request.limit,
                        Some(&caller.session_id),
                    )?;
                    Ok(recent_reply(&value))
                }
            },
            RunAction::Read => {
                let run_id = request
                    .run_id
                    .clone()
                    .ok_or_else(|| WorkflowError::invalid_params("read needs a run id"))?;
                let output = script_run::read(
                    &shared.archive,
                    ReadRun {
                        run_id,
                        call_index: request.call_index,
                        attempt: request.attempt,
                        offset: request.offset,
                    },
                    Some(&caller),
                )?;
                Ok(read_reply(&output))
            }
            RunAction::Control => {
                let run_id = request
                    .run_id
                    .clone()
                    .ok_or_else(|| WorkflowError::invalid_params("control needs a run id"))?;
                let action = request.control.ok_or_else(|| {
                    WorkflowError::invalid_params("control needs pause, resume or stop")
                })?;
                let run =
                    script_run::control(shared, &run_id, action.into(), Some(&caller)).await?;
                Ok(control_reply(shared, &run))
            }
        }
    }
}

fn caller_ref(caller: &Caller) -> CallerRef {
    CallerRef {
        session_id: caller.session_id.clone(),
        branch_id: caller.branch_id.clone(),
        call_id: caller.call_id.clone(),
    }
}

fn start_args(params: Option<Map<String, Value>>) -> Value {
    Value::Object(params.unwrap_or_default())
}

fn started_reply(run: &RunRecord) -> RunReply {
    RunReply::with_structured(
        format!("workflow \"{}\" started: {}", run.name, run.run_id),
        json!({"run_id": run.run_id, "name": run.name, "state": run.state}),
    )
}

fn list_reply(value: &Value) -> RunReply {
    let scripts = value["scripts"].as_array().cloned().unwrap_or_default();
    let mut lines = Vec::with_capacity(scripts.len());
    for script in &scripts {
        let name = script["name"].as_str().unwrap_or_default();
        let source = script["source"].as_str().unwrap_or_default();
        let enabled = match script["enabled"].as_bool() {
            Some(true) => "enabled",
            _ => "disabled",
        };
        match script["problem"].as_object() {
            Some(problem) => lines.push(format!(
                "{name} ({source}, {enabled}): {}: {}",
                problem["code"].as_str().unwrap_or("invalid_script"),
                problem["message"].as_str().unwrap_or_default()
            )),
            None => lines.push(format!(
                "{name} ({source}, {enabled}): {}",
                script["description"].as_str().unwrap_or_default()
            )),
        }
    }
    let mut content = if lines.is_empty() {
        "workflow: no saved scripts".to_string()
    } else {
        format!("workflow scripts:\n{}", lines.join("\n"))
    };
    let ignored = value["ignored"].as_array().cloned().unwrap_or_default();
    if !ignored.is_empty() {
        content.push_str("\nlegacy workflow data is kept and ignored:");
        for artifact in &ignored {
            content.push_str(&format!(
                "\n  {}",
                artifact["description"].as_str().unwrap_or_default()
            ));
        }
    }
    RunReply::with_structured(content, value.clone())
}

fn read_reply(output: &ReadOutput) -> RunReply {
    let name = json_string(&output.name);
    let mut header = match (output.call_index, output.attempt) {
        (Some(call_index), Some(attempt)) => format!(
            "workflow {name} stage {call_index}, attempt {attempt}\nrun: {}",
            output.run_id
        ),
        _ => format!("workflow {name} result\nrun: {}", output.run_id),
    };
    header.push_str(&format!(
        "\nbytes: {}..{} of {}",
        output.offset,
        output.offset + output.content.len() as u64,
        output.total_bytes,
    ));
    match output.next_offset {
        Some(next) => header.push_str(&format!("\nnext: offset {next}")),
        None => header.push_str(" (complete)"),
    }
    RunReply::with_structured(
        format!("{header}\n\n{}", output.content),
        script_run::to_value(output),
    )
}

fn json_string(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_default()
}

fn status_reply(value: &Value) -> RunReply {
    let run = &value["run"];
    let activities = &value["activities"];
    let items = activities["items"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut content = format!(
        "workflow \"{}\": {}\nrun: {}\nactivities: {}/{}",
        run["name"].as_str().unwrap_or_default(),
        run["state"].as_str().unwrap_or_default(),
        run["run_id"].as_str().unwrap_or_default(),
        items.len(),
        activities["total"].as_u64().unwrap_or_default(),
    );
    for item in items {
        let call_index = item["call_index"].as_u64().unwrap_or_default();
        let attempt = item["attempt"].as_u64().unwrap_or_default();
        let label = item["label"]
            .as_str()
            .map(|label| format!(", label {}", json_string(label)))
            .unwrap_or_default();
        content.push_str(&format!(
            "\n  stage {call_index} (attempt {attempt}{label}): {}, {} bytes",
            item["state"].as_str().unwrap_or_default(),
            item["output_bytes"].as_u64().unwrap_or_default(),
        ));
    }
    if let Some(cursor) = activities["next_cursor"].as_str() {
        content.push_str(&format!("\nnext_cursor: {cursor}"));
    }
    if let Some(preview) = run["result"]["preview"].as_str() {
        content.push_str(&format!("\nresult: {preview}"));
    }
    RunReply::with_structured(content, value.clone())
}

fn recent_reply(value: &Value) -> RunReply {
    let runs = value["runs"].as_array().cloned().unwrap_or_default();
    let mut content = if runs.is_empty() {
        "workflow: no runs".to_string()
    } else {
        format!(
            "workflow runs: {}{}",
            runs.len(),
            if value["truncated"].as_bool() == Some(true) {
                " (page)"
            } else {
                ""
            }
        )
    };
    for run in &runs {
        content.push_str(&format!(
            "\n{}: {} ({})",
            run["name"].as_str().unwrap_or_default(),
            run["state"].as_str().unwrap_or_default(),
            run["run_id"].as_str().unwrap_or_default()
        ));
    }
    if let Some(next_cursor) = value["next_cursor"].as_str() {
        content.push_str(&format!("\nnext_cursor: {next_cursor}"));
    }
    RunReply::with_structured(content, value.clone())
}

fn control_reply(shared: &Shared, run: &RunRecord) -> RunReply {
    RunReply::with_structured(
        format!(
            "workflow \"{}\": {}\nrun: {}",
            run.name,
            run.state.name(),
            run.run_id
        ),
        script_run::summary(&shared.archive, run, shared.events.sequence(&run.run_id)),
    )
}

pub struct WorkflowPlugin {
    activity: Key<ProcessActivity>,
    methods: Key<ManagementMethods>,
    sessions: Key<dyn HostDispatch>,
    sessions_service: Key<Sessions>,
    permissions: Key<SessionPermissions>,
    skills: Key<dyn HostDispatch>,
    parts: Key<PartRegistry>,
    product: Option<PathBuf>,
}

impl WorkflowPlugin {
    pub fn new(names: &Names<'_>, product: Option<PathBuf>) -> rutis::Result<Self> {
        Ok(Self {
            activity: names.key()?,
            methods: names.key()?,
            sessions: host_key("sessions"),
            sessions_service: names.key()?,
            permissions: names.key()?,
            skills: host_key("skillsCatalog"),
            parts: names.key()?,
            product,
        })
    }
}

impl DynPlugin for WorkflowPlugin {
    fn name(&self) -> &str {
        "Workflow"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.activity.erase(),
            self.methods.erase(),
            self.sessions.erase(),
            self.sessions_service.erase(),
            self.permissions.erase(),
            self.parts.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let activity = ctx.require_at(&self.activity)?;
            let methods = ctx.require_at(&self.methods)?;
            let sessions = ctx.require_at(&self.sessions)?;
            let sessions_service = ctx.require_at(&self.sessions_service)?;
            let permissions = ctx.require_at(&self.permissions)?;
            let parts = ctx.require_at(&self.parts)?;
            let product = self.product.clone();
            let skills = self.skills.clone();
            let apply_ctx = ctx.clone();
            let apply_activity = activity.clone();
            ProcessActivity::keep_typed(&activity, ctx, || async move {
                let Some(product) = product else {
                    tracing::warn!(
                        "workflow scripts need a product home; the workflow tool and methods are unavailable"
                    );
                    return Ok(Effect::Done);
                };
                let archive = Arc::new(RunArchive::new(product.clone()));
                let reports = Arc::new(Reports::default());
                let events =
                    Arc::new(Events::new(Arc::new(SessionNotices::new(&apply_ctx))));
                let engine = Arc::new(
                    RunEngine::with_archive(
                        archive.clone(),
                        Arc::new(SessionStages::new(
                            archive.clone(),
                            sessions.clone(),
                            Some(permissions.clone()),
                        )),
                    )
                    .with_observer(Arc::new(ReportSink))
                    .with_observer(events.clone()),
                );
                let shared = Arc::new(Shared {
                                archive,
                                engine,
                                sessions,
                                sessions_service,
                                activity: apply_activity,
                                ctx: apply_ctx.clone(),
                                closing: apply_ctx.cancellation_token(),
                                tasks: TaskTracker::new(),
                                admission: tokio::sync::Mutex::new(()),
                                runs: std::sync::Mutex::new(BTreeMap::new()),
                                reports,
                                events,
                                legacy_logged: Mutex::new(BTreeSet::new()),
                            });
                            let cleanup = shared.clone();
                            let withdrawal = Authoring::new(&product, skills.clone());
                            let withdrawal_ctx = apply_ctx.clone();
                            apply_ctx.effect(move || {
                                let cleanup = cleanup.clone();
                                let withdrawal = withdrawal.clone();
                                let withdrawal_ctx = withdrawal_ctx.clone();
                                async move {
                                    cleanup.closing.cancel();
                                    cleanup.tasks.close();
                                    cleanup.tasks.wait().await;
                                    withdrawal.withdraw(&withdrawal_ctx).await;
                                    Ok(())
                                }
                            })?;
                            let cleanup =
                                recover_archive(&shared.engine, &shared.reports, &shared.events)
                                    .await
                                    .map_err(|error| {
                                        Error::from(rutis::host::ErrorKind::PluginFailed(
                                            format!("workflow runs: {error}").into(),
                                        ))
                                    })?;
                            shared.log_legacy(
                                &crate::script_definition::legacy_product_artifacts(&product),
                            );
                            let owner = Arc::new(WorkflowRuns {
                                shared: shared.clone(),
                            });
                            apply_ctx.provide_as::<WorkflowRuns>(owner)?;
                            parts.register(
                                &apply_ctx,
                                PartScope::Session,
                                "WorkflowSession",
                                |mount| {
                                    Ok(Some(Box::new(
                                        crate::script_session::WorkflowSession::new(mount.names)?,
                                    )))
                                },
                            )?;
                            ManagementMethods::register_handler(
                                &methods,
                                &apply_ctx,
                                NAMESPACE,
                                vec![
                                    MethodDecl::new("workflow.list", false, Interruption::Report),
                                    MethodDecl::new("workflow.save", true, Interruption::Drain),
                                    MethodDecl::new("workflow.enable", true, Interruption::Drain),
                                    MethodDecl::new("workflow.start", true, Interruption::Drain),
                                    MethodDecl::new("workflow.submit", true, Interruption::Drain),
                                    MethodDecl::new("workflow.status", false, Interruption::Report),
                                    MethodDecl::new("workflow.read", false, Interruption::Report),
                                    MethodDecl::new("workflow.control", true, Interruption::Drain),
                                ],
                                handler(shared.clone()),
                            )?;
                            let timer = shared.clone();
                            shared.spawn_unheld(async move {
                                if !timer.activated().await {
                                    return;
                                }
                                loop {
                                    let next = tokio::select! {
                                        _ = timer.closing.cancelled() => return,
                                        next = timer.reports.next() => next,
                                    };
                                    let Some((run_id, tries)) = next else {
                                        return;
                                    };
                                    let reporting = timer.clone();
                                    let spawned = timer
                                        .spawn(async move {
                                            match script_report::deliver(&reporting, &run_id).await
                                            {
                                                Delivery::Retry => {
                                                    if !reporting.closing.is_cancelled() {
                                                        reporting
                                                            .reports
                                                            .retry_later(&run_id, tries + 1);
                                                    }
                                                }
                                                Delivery::Delivered | Delivery::Undeliverable => {}
                                            }
                                        })
                                        .await;
                                    if !spawned {
                                        return;
                                    }
                                }
                            });
                            let offer = shared.clone();
                            let authoring = Authoring::new(&product, skills);
                            let authoring_ctx = apply_ctx.clone();
                            let background = shared.clone();
                            shared.spawn_unheld(async move {
                                if cleanup.is_empty() || !background.activated().await {
                                    return;
                                }
                                cleanup
                                    .run(&background.archive, background.sessions.as_ref())
                                    .await;
                            });
                            shared.spawn_unheld(async move {
                                if !offer.activated().await {
                                    return;
                                }
                                authoring.offer(&authoring_ctx).await;
                            });
                            Ok(Effect::Done)
                        })
                        .await
                        .map_err(|error| {
                            Error::from(rutis::host::ErrorKind::PluginFailed(
                                error.to_string().into(),
                            ))
                        })?
        })
    }
}

#[derive(Clone)]
struct Authoring {
    root: PathBuf,
    catalog: Key<dyn HostDispatch>,
}

impl Authoring {
    fn new(product: &std::path::Path, catalog: Key<dyn HostDispatch>) -> Self {
        Self {
            root: product.join("workflow").join("skills"),
            catalog,
        }
    }

    async fn offer(&self, ctx: &Ctx) {
        let Some(catalog) = ctx.get_at(&self.catalog) else {
            return;
        };
        let skill = self.root.join("workflow-authoring").join("SKILL.md");
        if let Err(error) = write_if_changed(&skill, AUTHORING_SKILL) {
            tracing::warn!(path = %skill.display(), %error, "the workflow-authoring Skill was not written");
            return;
        }
        let args = json!({
            "plugin": AUTHORING_PLUGIN,
            "root": self.root.to_string_lossy(),
        });
        match sessions(catalog.as_ref(), "register", args).await {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => tracing::warn!(
                code = %error.code,
                "the workflow-authoring Skill was refused"
            ),
            Err(error) => tracing::warn!(%error, "the Skills catalog was not reached"),
        }
    }

    async fn withdraw(&self, ctx: &Ctx) {
        let Some(catalog) = ctx.get_at(&self.catalog) else {
            return;
        };
        let args = json!({"plugin": AUTHORING_PLUGIN});
        let _ = sessions(catalog.as_ref(), "withdraw", args).await;
    }
}

fn write_if_changed(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    if std::fs::read(path).is_ok_and(|current| current == text.as_bytes()) {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, text)
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct PendingCleanup {
    runs: Vec<String>,
}

impl PendingCleanup {
    pub fn runs(&self) -> &[String] {
        &self.runs
    }

    pub fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    pub async fn run(&self, archive: &RunArchive, sessions: &dyn HostDispatch) {
        for run_id in &self.runs {
            crate::script_stage::delete_stage_sessions(archive, sessions, run_id).await;
        }
    }
}

pub async fn recover_archive(
    engine: &RunEngine,
    reports: &Reports,
    events: &Events,
) -> Result<PendingCleanup, ArchiveError> {
    let archive = engine.archive();
    let rebuilt = archive.rebuild_index()?;
    for orphan in &rebuilt.orphans {
        tracing::warn!(
            run = %orphan,
            "a workflow run directory has no readable run record and is ignored"
        );
    }
    archive.write_index(&rebuilt.index)?;
    let mut cleanup = PendingCleanup::default();
    for entry in &rebuilt.runs {
        let Ok(mut run) = archive.read_run(&entry.run_id) else {
            continue;
        };
        let changed = match run.state {
            RunState::Running if archive.read_result(&entry.run_id).is_ok() => {
                if engine.starter_gone(&run).await {
                    run.state = RunState::Stopped;
                    run.result_file = None;
                    run.report = Default::default();
                    run.ended_at = Some(now());
                } else {
                    run.state = RunState::Completed;
                    run.result_file = Some(crate::run_archive::RESULT_FILE.to_string());
                    run.ended_at = Some(now());
                    if run.report_to.is_some() {
                        run.report = script_report::pending_report(&run.run_id);
                    }
                }
                run.updated_at = now();
                true
            }
            RunState::Running => {
                run.state = RunState::Paused;
                run.updated_at = now();
                true
            }
            RunState::Stopping => {
                run.state = RunState::Stopped;
                run.ended_at = Some(now());
                run.updated_at = now();
                true
            }
            _ => false,
        };
        if changed {
            archive.write_run(&run)?;
            archive.update_index(&run)?;
        }
        if run.state == RunState::Paused || run.report.state == ReportState::Pending {
            events.track(&run);
        }
        if run.state.is_terminal() && !run.stage_sessions_cleaned {
            cleanup.runs.push(run.run_id.clone());
        }
        if run.state.reports() && run.report.state == crate::run_archive::ReportState::Pending {
            reports.schedule(&run.run_id);
        }
    }
    Ok(cleanup)
}

pub fn install(builder: &mut AgentBuilder, product: Option<PathBuf>) {
    builder
        .catalog_mut()
        .register_shared(dim_agent_runtime::names::name_of::<WorkflowRuns>());
    builder.plugin(move |names| Ok(Box::new(WorkflowPlugin::new(names, product.clone())?)));
}

fn handler(shared: Arc<Shared>) -> Handler {
    Arc::new(move |call, cancel, _progress| {
        let shared = shared.clone();
        Box::pin(async move { dispatch(&shared, call, &cancel).await })
    })
}

fn admission_error(error: ProcessActivityError) -> WorkflowError {
    match error {
        ProcessActivityError::Paused { message } => {
            WorkflowError::new("service_reloading", message)
        }
        ProcessActivityError::Cancelled { message } => WorkflowError::new("cancelled", message),
        ProcessActivityError::WorkFailed { message, .. } => WorkflowError::new("failed", message),
    }
}

fn admission_rpc_error(error: ProcessActivityError) -> RpcError {
    match error {
        ProcessActivityError::Paused { message } => RpcError::service("service_reloading", message),
        ProcessActivityError::Cancelled { message } => RpcError::service("cancelled", message),
        ProcessActivityError::WorkFailed { message, .. } => RpcError::service("failed", message),
    }
}

async fn dispatch(
    shared: &Arc<Shared>,
    call: MethodCall,
    cancel: &CancellationToken,
) -> Result<Value, RpcError> {
    shared.available().map_err(rpc)?;
    ProcessActivity::keep_typed(&shared.activity, &shared.ctx, || {
        dispatch_inner(shared, call, cancel)
    })
    .await
    .map_err(admission_rpc_error)?
}

async fn dispatch_inner(
    shared: &Arc<Shared>,
    call: MethodCall,
    cancel: &CancellationToken,
) -> Result<Value, RpcError> {
    let value = match call.method.as_str() {
        "workflow.list" => {
            let request: ListParams = params(call.params)?;
            script_run::listing(shared, &request.cwd).map_err(rpc)?
        }
        "workflow.save" => {
            let request: SaveParams = params(call.params)?;
            let workspace = match (&request.source, &request.cwd) {
                (RunSource::Project, Some(cwd)) => script_run::workspace(cwd).map_err(rpc)?,
                (RunSource::Project, None) => {
                    return Err(rpc(WorkflowError::invalid_params(
                        "a project save needs cwd",
                    )));
                }
                (_, _) => std::path::Path::new(""),
            };
            let path = crate::script_definition::save_script(
                shared.archive.product(),
                workspace,
                crate::script_definition::SaveScript {
                    source: request.source,
                    name: request.name.clone(),
                    script: request.script,
                    overwrite: request.overwrite,
                },
            )
            .map_err(rpc)?;
            json!({"name": request.name, "path": path})
        }
        "workflow.enable" => {
            let request: EnableParams = params(call.params)?;
            let workspace = script_run::workspace(&request.cwd).map_err(rpc)?;
            let config = crate::script_definition::enable_script(
                shared.archive.product(),
                workspace,
                &request.name,
                request.enabled,
                request.expected_revision,
            )
            .map_err(rpc)?;
            json!({
                "name": request.name,
                "enabled": request.enabled,
                "revision": config.revision,
            })
        }
        "workflow.start" => {
            let request: StartParams = params(call.params)?;
            let policy_cap = shared.host_policy().await.map_err(rpc)?;
            let run = script_run::start(
                shared,
                StartRun {
                    name: request.name,
                    source: request.source,
                    cwd: request.cwd,
                    args: request.args.unwrap_or_else(|| json!({})),
                    report_to: request.report_to,
                    caller: script_run::management_caller(),
                    started_by: StartedBy::Management,
                    policy_cap: Some(policy_cap),
                    cancel: Some(cancel.clone()),
                },
            )
            .await
            .map_err(rpc)?;
            json!({"run_id": run.run_id, "state": run.state})
        }
        "workflow.submit" => {
            let request: SubmitParams = params(call.params)?;
            let policy_cap = shared.host_policy().await.map_err(rpc)?;
            let run = script_run::submit(
                shared,
                SubmitRun {
                    script: request.script,
                    args: request.args.unwrap_or_else(|| json!({})),
                    cwd: request.cwd,
                    report_to: request.report_to,
                    caller: script_run::management_caller(),
                    started_by: StartedBy::Management,
                    policy_cap: Some(policy_cap),
                    cancel: Some(cancel.clone()),
                },
            )
            .await
            .map_err(rpc)?;
            json!({"run_id": run.run_id, "state": run.state})
        }
        "workflow.status" => {
            let request: StatusParams = params(call.params)?;
            if request.run_id.is_some() && request.session_id.is_some() {
                return Err(rpc(WorkflowError::invalid_params(
                    "status with a run id does not accept a session id",
                )));
            }
            match request.run_id {
                Some(run_id) => script_run::status(
                    &shared.archive,
                    &shared.events,
                    &run_id,
                    request.cursor.as_deref(),
                    request.limit,
                    None,
                )
                .map_err(rpc)?,
                None => match request.session_id.as_deref() {
                    Some(session_id) => script_run::recent(
                        &shared.archive,
                        &shared.events,
                        request.cursor.as_deref(),
                        request.limit,
                        Some(session_id),
                    )
                    .map_err(rpc)?,
                    None => script_run::recent(
                        &shared.archive,
                        &shared.events,
                        request.cursor.as_deref(),
                        request.limit,
                        None,
                    )
                    .map_err(rpc)?,
                },
            }
        }
        "workflow.read" => {
            let request: ReadRun = params(call.params)?;
            script_run::read(&shared.archive, request, None)
                .map(script_run::to_value)
                .map_err(rpc)?
        }
        "workflow.control" => {
            let request: ControlParams = params(call.params)?;
            let run = script_run::control(shared, &request.run_id, request.action.into(), None)
                .await
                .map_err(rpc)?;
            script_run::summary(&shared.archive, &run, shared.events.sequence(&run.run_id))
        }
        method => {
            return Err(RpcError::service(
                "unknown_method",
                format!("unknown Workflow method {method}"),
            ));
        }
    };
    Ok(value)
}

fn rpc(error: impl Into<WorkflowError>) -> RpcError {
    let error: WorkflowError = error.into();
    RpcError::service(&error.code, error.message)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListParams {
    cwd: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveParams {
    source: RunSource,
    name: String,
    script: String,
    #[serde(default)]
    overwrite: bool,
    #[serde(default)]
    cwd: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EnableParams {
    cwd: String,
    name: String,
    enabled: bool,
    #[serde(default)]
    expected_revision: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartParams {
    name: String,
    #[serde(default)]
    source: Option<RunSource>,
    cwd: String,
    #[serde(default)]
    args: Option<Value>,
    #[serde(default)]
    report_to: Option<ReportTarget>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SubmitParams {
    script: String,
    cwd: String,
    #[serde(default)]
    args: Option<Value>,
    #[serde(default)]
    report_to: Option<ReportTarget>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusParams {
    #[serde(default)]
    run_id: Option<String>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    limit: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ControlParams {
    run_id: String,
    action: ControlAction,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(action: RunAction) -> RunRequest {
        RunRequest {
            action,
            name: None,
            source: None,
            params: None,
            script: None,
            args: None,
            run_id: None,
            call_index: None,
            attempt: None,
            offset: None,
            control: None,
            cursor: None,
            limit: None,
            caller: Caller {
                session_id: "s".into(),
                branch_id: "main".into(),
                call_id: "c".into(),
                cwd: "/workspace".into(),
            },
        }
    }

    #[test]
    fn a_listing_reply_mentions_the_legacy_data_it_reports() {
        let value = json!({
            "scripts": [],
            "invalid": 0,
            "ignored": [
                {"kind": "runs_file", "path": "/home/u/workflow/runs.json", "description": "/home/u/workflow/runs.json (old runs store)"},
                {"kind": "settings_file", "path": "/home/u/workflow.json", "description": "/home/u/workflow.json (old workflow settings)"},
                {"kind": "project_scripts", "path": "/ws/.dimcode/workflows", "description": "/ws/.dimcode/workflows (2 old .yaml project scripts)", "count": 2}
            ]
        });
        let reply = list_reply(&value);
        assert!(reply.content.starts_with("workflow: no saved scripts"));
        assert!(
            reply
                .content
                .contains("legacy workflow data is kept and ignored")
        );
        assert!(
            reply
                .content
                .contains("/home/u/workflow/runs.json (old runs store)")
        );
        assert!(
            reply
                .content
                .contains("/ws/.dimcode/workflows (2 old .yaml project scripts)")
        );
    }

    #[test]
    fn a_status_reply_lists_the_page_and_escapes_labels() {
        let value = json!({
            "run": {"run_id": "run-1", "name": "review-changes", "state": "completed"},
            "activities": {
                "items": [
                    {"call_index": 0, "attempt": 1, "label": "line\none", "state": "completed", "output_bytes": 40},
                    {"call_index": 1, "attempt": 0, "label": null, "state": "failed", "output_bytes": 0}
                ],
                "next_cursor": "1:0",
                "total": 3,
                "truncated": true
            }
        });
        let reply = status_reply(&value);
        assert_eq!(
            reply.content,
            "workflow \"review-changes\": completed\nrun: run-1\nactivities: 2/3\n  \
             stage 0 (attempt 1, label \"line\\none\"): completed, 40 bytes\n  \
             stage 1 (attempt 0): failed, 0 bytes\nnext_cursor: 1:0",
        );
        assert_eq!(reply.structured.unwrap(), value);
    }

    #[test]
    fn a_read_reply_names_the_stage_or_the_result_with_its_bytes() {
        let result = ReadOutput {
            name: "review-changes".into(),
            run_id: "run-1".into(),
            call_index: None,
            attempt: None,
            content: "12345678".into(),
            offset: 32_760,
            total_bytes: 40_000,
            next_offset: Some(32_768),
        };
        let reply = read_reply(&result);
        assert_eq!(
            reply.content,
            "workflow \"review-changes\" result\nrun: run-1\nbytes: 32760..32768 of 40000\nnext: offset 32768\n\n12345678"
        );
        assert_eq!(
            reply.structured.unwrap(),
            json!({
                "run_id": "run-1",
                "content": "12345678",
                "offset": 32_760,
                "total_bytes": 40_000,
                "next_offset": 32_768
            })
        );

        let stage = ReadOutput {
            name: "review-changes".into(),
            run_id: "run-1".into(),
            call_index: Some(2),
            attempt: Some(1),
            content: "done".into(),
            offset: 32_764,
            total_bytes: 32_768,
            next_offset: None,
        };
        let reply = read_reply(&stage);
        assert_eq!(
            reply.content,
            "workflow \"review-changes\" stage 2, attempt 1\nrun: run-1\n\
             bytes: 32764..32768 of 32768 (complete)\n\ndone"
        );
        assert_eq!(
            reply.structured.unwrap(),
            json!({
                "run_id": "run-1",
                "call_index": 2,
                "attempt": 1,
                "content": "done",
                "offset": 32_764,
                "total_bytes": 32_768,
                "next_offset": null
            })
        );
    }

    #[test]
    fn each_action_accepts_only_its_fields() {
        let mut list = request(RunAction::List);
        list.name = Some("review".into());
        assert_eq!(
            list.validate_action_fields().unwrap_err().code,
            "invalid_params"
        );

        let mut start = request(RunAction::Start);
        start.name = Some("review".into());
        start.source = Some(RunSource::User);
        start.params = Some(Map::new());
        start.validate_action_fields().unwrap();

        let mut submit = request(RunAction::Submit);
        submit.script = Some("script".into());
        submit.args = Some(json!({"files": []}));
        submit.validate_action_fields().unwrap();

        let mut status = request(RunAction::Status);
        status.run_id = Some("run".into());
        status.cursor = Some("0:0".into());
        status.limit = Some(50);
        status.validate_action_fields().unwrap();

        let mut read = request(RunAction::Read);
        read.run_id = Some("run".into());
        read.call_index = Some(2);
        read.attempt = Some(1);
        read.offset = Some(32_768);
        read.validate_action_fields().unwrap();

        let mut control = request(RunAction::Control);
        control.run_id = Some("run".into());
        control.control = Some(ControlAction::Pause);
        control.validate_action_fields().unwrap();
    }

    #[test]
    fn status_without_a_run_accepts_a_cursor_and_other_actions_reject_foreign_fields() {
        let mut recent = request(RunAction::Status);
        recent.cursor = Some("2026-10-29T02:00:00.000Z|run-1".into());
        recent.validate_action_fields().unwrap();

        let mut submit = request(RunAction::Submit);
        submit.script = Some("script".into());
        submit.run_id = Some("run".into());
        assert_eq!(
            submit.validate_action_fields().unwrap_err().message,
            "submit does not accept run_id"
        );

        let mut control = request(RunAction::Control);
        control.run_id = Some("run".into());
        control.control = Some(ControlAction::Stop);
        control.limit = Some(1);
        assert_eq!(
            control.validate_action_fields().unwrap_err().message,
            "control does not accept limit"
        );

        let mut read = request(RunAction::Read);
        read.run_id = Some("run".into());
        read.limit = Some(1);
        assert_eq!(
            read.validate_action_fields().unwrap_err().message,
            "read does not accept limit"
        );
    }
}
