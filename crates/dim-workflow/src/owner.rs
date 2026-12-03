//! The native Workflow process owner: the `workflowRuns` data face, the
//! `workflow` management namespace, the run store and the run tasks.
//!
//! Stage execution lives in [`crate::engine`]. This module owns admission,
//! definition selection, the Session tool's authorization and report delivery.

use crate::catalog::{Catalog, CatalogError, SaveRequest, listing};
use crate::definition::{Definition, DefinitionError, Policy};
use crate::document::DefinitionSource;
use crate::engine;
use crate::store::{CHANGE_TOKEN_FILE, ReportTo, Run, RunStore, STORE_FILE, StartedBy, StoreError};
use dim_agent_capabilities::methods::{
    Handler, Interruption, MethodCall, MethodDecl, RpcError, params,
};
use dim_agent_runtime::{AgentBuilder, Names, PartRegistry, PartScope, PublicService};
use dim_agent_types::{PermissionPolicy, PermissionPreset};
use dim_app_server::ProcessActivity;

/// Process admission for one operation, released when it ends. The face
/// exposes ids; the operation's holder owns the settlement.
pub(crate) struct Activity(Arc<ProcessActivity>, u64);

impl Activity {
    /// Takes admission for one operation; `None` when closing has begun, so
    /// the caller must not accept it.
    pub(crate) fn take(activity: &Arc<ProcessActivity>) -> Option<Self> {
        Some(Self(activity.clone(), activity.hold()?))
    }
}

impl Drop for Activity {
    fn drop(&mut self) {
        self.0.release(self.1);
    }
}

use dim_app_server::methods::ManagementMethods;
use dim_app_server::plugin_files::{PluginFileError, PluginFiles, WithLock, WithLockChange};
use dim_app_server::settings::{Settings, WorkflowFiles};
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis::{Ctx, Error};
use rutis_bridge::session::{HostDispatch, host_key};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

const NAMESPACE: &str = "workflow";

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

    pub fn invalid_definition(message: impl Into<String>) -> Self {
        Self::new("invalid_definition", message)
    }

    pub fn invalid_parameters(message: impl Into<String>) -> Self {
        Self::new("invalid_parameters", message)
    }

    pub fn run_not_found() -> Self {
        Self::new("run_not_found", "the run was not found")
    }

    pub fn service_reloading() -> Self {
        Self::new("service_reloading", "the Workflow owner is unloading")
    }
}

impl From<DefinitionError> for WorkflowError {
    fn from(error: DefinitionError) -> Self {
        Self::new(
            error.code(),
            crate::definition::bounded_message(error.message().to_string()),
        )
    }
}

impl From<CatalogError> for WorkflowError {
    fn from(error: CatalogError) -> Self {
        Self::new(error.code, error.message)
    }
}

impl From<StoreError> for WorkflowError {
    fn from(error: StoreError) -> Self {
        Self::new(error.code, error.message)
    }
}

impl From<PluginFileError> for WorkflowError {
    fn from(error: PluginFileError) -> Self {
        match error {
            PluginFileError::InvalidData => Self::new("invalid_data", error.to_string()),
            PluginFileError::Rejected { message, .. } => Self::new("invalid_data", message),
            PluginFileError::Unsynced(_) => Self::new("unsynced", error.to_string()),
            PluginFileError::Cancelled => Self::new("cancelled", error.to_string()),
            PluginFileError::Io(_) => Self::new("io", error.to_string()),
            PluginFileError::Closed | PluginFileError::InvalidPath => {
                Self::new("service_unavailable", error.to_string())
            }
        }
    }
}

/// The tool's caller, from trusted Session metadata.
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
    Status,
    Stop,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunRequest {
    pub action: RunAction,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub source: Option<DefinitionSource>,
    #[serde(default)]
    pub params: Option<Map<String, Value>>,
    #[serde(default)]
    pub run_id: Option<String>,
    pub caller: Caller,
    #[serde(skip)]
    pub cancel: Option<CancellationToken>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RunReply {
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured: Option<Value>,
}

impl RunReply {
    pub fn text(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            structured: None,
        }
    }

    pub fn with_structured(content: impl Into<String>, structured: Value) -> Self {
        Self {
            content: content.into(),
            structured: Some(structured),
        }
    }
}

pub struct Shared {
    pub ctx: Ctx,
    pub catalog: Catalog,
    pub store: Arc<PluginFiles>,
    pub sessions: Arc<dyn HostDispatch>,
    pub activity: Arc<ProcessActivity>,
    pub closing: CancellationToken,
    pub admission: tokio::sync::Mutex<()>,
    pub tasks: TaskTracker,
    pub fault: std::sync::Mutex<Option<String>>,
    pub fault_lock: tokio::sync::RwLock<()>,
    pub restoring: std::sync::atomic::AtomicBool,
    pub script_memory: Arc<tokio::sync::Semaphore>,
    pub run_tokens: std::sync::Mutex<std::collections::HashMap<String, CancellationToken>>,
}

impl Shared {
    pub fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) -> bool {
        if self.closing.is_cancelled() {
            return false;
        }
        let Some(hold) = Activity::take(&self.activity) else {
            return false;
        };
        self.tasks.spawn(async move {
            let _hold = hold;
            task.await;
        });
        true
    }

    /// Spawns stage execution owned by the run; dropping the caller's
    /// handle detaches it instead of cancelling the stage task.
    pub fn spawn_stage(
        &self,
        task: impl Future<Output = ()> + Send + 'static,
    ) -> Option<tokio::task::JoinHandle<()>> {
        if self.closing.is_cancelled() {
            return None;
        }
        let hold = Activity::take(&self.activity)?;
        Some(self.tasks.spawn(async move {
            let _hold = hold;
            task.await;
        }))
    }

    /// Spawns long-lived timer work that takes its own admission per pass.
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

    pub fn available(&self) -> Result<(), WorkflowError> {
        if self.closing.is_cancelled() {
            return Err(WorkflowError::service_reloading());
        }
        if let Some(message) = self.fault.lock().expect("workflow fault").as_ref() {
            return Err(WorkflowError::new("service_unavailable", message.clone()));
        }
        Ok(())
    }

    pub async fn fail(&self, error: impl Into<String>) {
        let _guard = self.fault_lock.write().await;
        let mut fault = self.fault.lock().expect("workflow fault");
        if fault.is_none() {
            *fault = Some(error.into());
        }
    }

    pub fn paused(&self) -> bool {
        self.closing.is_cancelled() || self.faulted()
    }

    pub fn faulted(&self) -> bool {
        self.fault.lock().expect("workflow fault").is_some()
    }

    pub fn run_token(&self, run_id: &str) -> CancellationToken {
        let mut tokens = self.run_tokens.lock().expect("workflow run tokens");
        tokens.entry(run_id.to_string()).or_default().clone()
    }

    pub fn cancel_run(&self, run_id: &str) {
        if let Some(token) = self
            .run_tokens
            .lock()
            .expect("workflow run tokens")
            .get(run_id)
        {
            token.cancel();
        }
    }

    pub fn remove_run(&self, run_id: &str) {
        self.run_tokens
            .lock()
            .expect("workflow run tokens")
            .remove(run_id);
    }
}

/// The `workflowRuns` data face the Session tool calls.
pub struct WorkflowRuns {
    shared: Arc<Shared>,
}

impl PublicService for WorkflowRuns {}

#[rutis::service]
impl WorkflowRuns {
    /// Serves the declared cross-language union and replaces the request's
    /// Session with the calling row's trusted scope.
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

    /// The in-process Session tool's entry, already carrying trusted metadata.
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

    /// Serves one tool request. The caller is trusted Session metadata; the
    /// process owner checks that it may see the named run.
    async fn call_checked(&self, request: RunRequest) -> Result<RunReply, WorkflowError> {
        let shared = &self.shared;
        shared.available()?;
        let _hold =
            Activity::take(&shared.activity).ok_or_else(WorkflowError::service_reloading)?;
        let cwd = request.caller.cwd.clone();
        match request.action {
            RunAction::List => {
                let loaded = shared.catalog.load(&cwd).await?;
                let value = listing(&loaded.entries, true);
                Ok(RunReply::text(value.to_string()))
            }
            RunAction::Start => {
                let name = request
                    .name
                    .clone()
                    .ok_or_else(|| WorkflowError::new("invalid_params", "name is required"))?;
                let run = engine::start(
                    shared,
                    engine::StartRequest {
                        name,
                        source: request.source,
                        cwd,
                        params: request.params.unwrap_or_default(),
                        report_to: Some(ReportTo {
                            session_id: request.caller.session_id.clone(),
                            branch_id: request.caller.branch_id.clone(),
                        }),
                        started_by: StartedBy::Tool {
                            session_id: request.caller.session_id.clone(),
                            branch_id: request.caller.branch_id.clone(),
                            call_id: request.caller.call_id.clone(),
                        },
                        cancel: request.cancel.clone(),
                    },
                )
                .await?;
                let value = json!({
                    "run_id": run.run_id,
                    "status": run.state,
                    "stages": run.stages.iter().map(|stage| json!({
                        "id": stage.id, "state": stage.state
                    })).collect::<Vec<_>>(),
                });
                Ok(RunReply::with_structured(
                    format!("{value}\nThe result arrives as a report input."),
                    value,
                ))
            }
            RunAction::Status => {
                let run_id = request
                    .run_id
                    .ok_or_else(|| WorkflowError::new("invalid_params", "run_id is required"))?;
                let runs = read_store(shared).await?;
                let run = need(&runs, &run_id, Some(&request.caller))?;
                let value = engine::status_value(run, true);
                Ok(RunReply::with_structured(
                    value.to_string(),
                    json!({"run": run}),
                ))
            }
            RunAction::Stop => {
                let run_id = request
                    .run_id
                    .ok_or_else(|| WorkflowError::new("invalid_params", "run_id is required"))?;
                let run = engine::stop(shared, &run_id, Some(&request.caller)).await?;
                let value = engine::status_value(&run, true);
                Ok(RunReply::with_structured(
                    value.to_string(),
                    json!({"run": run}),
                ))
            }
        }
    }
}

pub struct WorkflowPlugin {
    activity: Key<ProcessActivity>,
    settings: Key<Settings>,
    files: Key<PluginFiles>,
    workflow_files: Key<WorkflowFiles>,
    methods: Key<ManagementMethods>,
    sessions: Key<dyn HostDispatch>,
    parts: Key<PartRegistry>,
}

impl WorkflowPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            activity: names.key()?,
            settings: names.key()?,
            files: names.key()?,
            workflow_files: names.key()?,
            methods: names.key()?,
            sessions: host_key("sessions"),
            parts: names.key()?,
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
            self.settings.erase(),
            self.files.erase(),
            self.workflow_files.erase(),
            self.methods.erase(),
            self.sessions.erase(),
            self.parts.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let activity = ctx.require_at(&self.activity)?;
            let startup = Activity::take(&activity).ok_or_else(|| {
                Error::from(rutis::host::ErrorKind::PluginFailed(
                    "Process admission is paused".into(),
                ))
            })?;
            let settings = ctx.require_at(&self.settings)?;
            let files = ctx.require_at(&self.files)?;
            let workflow_files = ctx.require_at(&self.workflow_files)?;
            let methods = ctx.require_at(&self.methods)?;
            let sessions = ctx.require_at(&self.sessions)?;
            let parts = ctx.require_at(&self.parts)?;
            dim_app_server::settings::register_declared_checked(
                &settings,
                ctx,
                crate::document::declaration(),
                crate::document::check,
            )?;
            let catalog = Catalog::new(settings, workflow_files, ctx.clone());
            let shared = Arc::new(Shared {
                ctx: ctx.clone(),
                catalog,
                store: files,
                sessions,
                activity,
                closing: ctx.cancellation_token(),
                admission: tokio::sync::Mutex::new(()),
                tasks: TaskTracker::new(),
                fault: std::sync::Mutex::new(None),
                fault_lock: tokio::sync::RwLock::new(()),
                restoring: std::sync::atomic::AtomicBool::new(true),
                script_memory: Arc::new(tokio::sync::Semaphore::new(8)),
                run_tokens: std::sync::Mutex::new(std::collections::HashMap::new()),
            });
            let cleanup = shared.clone();
            ctx.effect(move || async move {
                cleanup.closing.cancel();
                cleanup.tasks.close();
                cleanup.tasks.wait().await;
                Ok(())
            })?;
            let runs = read_store(&shared).await.map_err(|error| {
                Error::from(rutis::host::ErrorKind::PluginFailed(
                    format!("workflow run store: {error}").into(),
                ))
            })?;
            let pending = engine::restore(&shared, runs).await.map_err(|error| {
                Error::from(rutis::host::ErrorKind::PluginFailed(
                    format!("workflow restore: {error}").into(),
                ))
            })?;
            let owner = Arc::new(WorkflowRuns {
                shared: shared.clone(),
            });
            ctx.provide_as::<WorkflowRuns>(owner)?;
            parts.register(ctx, PartScope::Session, "WorkflowSession", |mount| {
                Ok(Some(Box::new(crate::session::WorkflowSession::new(
                    mount.names,
                )?)))
            })?;
            methods.register(
                ctx,
                NAMESPACE,
                vec![
                    MethodDecl::new("workflow.list", false, Interruption::Report),
                    MethodDecl::new("workflow.save", true, Interruption::Drain),
                    MethodDecl::new("workflow.start", true, Interruption::Drain),
                    MethodDecl::new("workflow.status", false, Interruption::Report),
                    MethodDecl::new("workflow.stop", true, Interruption::Drain),
                ],
                handler(shared.clone()),
            )?;
            let startup_owner = shared.clone();
            shared.spawn_unheld(async move {
                if !startup_owner.activated().await {
                    return;
                }
                for run_id in pending {
                    let report_owner = startup_owner.clone();
                    startup_owner.spawn(async move {
                        engine::report(&report_owner, &run_id).await;
                    });
                }
                startup_owner
                    .restoring
                    .store(false, std::sync::atomic::Ordering::Release);
                loop {
                    if startup_owner.closing.is_cancelled() {
                        return;
                    }
                    let Some(hold) = Activity::take(&startup_owner.activity) else {
                        return;
                    };
                    engine::retain(&startup_owner).await;
                    drop(hold);
                    tokio::select! {
                        _ = startup_owner.closing.cancelled() => return,
                        _ = tokio::time::sleep(std::time::Duration::from_secs(60)) => {}
                    }
                }
            });
            drop(startup);
            Ok(Effect::Done)
        })
    }
}

pub fn install(builder: &mut AgentBuilder) {
    builder
        .catalog_mut()
        .register_shared(dim_agent_runtime::names::name_of::<WorkflowRuns>());
    builder.plugin(|names| Ok(Box::new(WorkflowPlugin::new(names)?)));
}

pub async fn read_store(shared: &Shared) -> Result<RunStore, WorkflowError> {
    let result: std::sync::Arc<std::sync::Mutex<Option<RunStore>>> =
        std::sync::Arc::new(std::sync::Mutex::new(None));
    let slot = result.clone();
    shared
        .store
        .with_lock(
            WithLock {
                name: STORE_FILE.into(),
            },
            move |text| {
                let slot = slot.clone();
                Box::pin(async move {
                    let runs = match text {
                        None => Ok(RunStore { runs: Vec::new() }),
                        Some(text) => RunStore::decode(text.as_bytes()),
                    };
                    match runs {
                        Ok(runs) => {
                            *slot.lock().unwrap() = Some(runs);
                            Ok(Some(WithLockChange {
                                text: None,
                                value: serde_json::Value::Null,
                            }))
                        }
                        Err(error) => Err(PluginFileError::Rejected {
                            reason: "workflow".into(),
                            message: error.to_string(),
                        }),
                    }
                })
            },
        )
        .await
        .map_err(WorkflowError::from)?;
    Ok(result.lock().unwrap().take().expect("one store read"))
}

pub async fn read_token(shared: &Shared) -> Result<String, WorkflowError> {
    let value = shared
        .store
        .with_lock(
            WithLock {
                name: CHANGE_TOKEN_FILE.into(),
            },
            |text| {
                Box::pin(async move {
                    Ok(Some(WithLockChange {
                        text: None,
                        value: text.map(serde_json::Value::String).unwrap_or_default(),
                    }))
                })
            },
        )
        .await
        .map_err(WorkflowError::from)?;
    Ok(value.as_str().unwrap_or_default().to_owned())
}

pub async fn update_store<T: Send + 'static>(
    shared: &Shared,
    change: impl FnOnce(&mut RunStore) -> Result<T, WorkflowError> + Send + 'static,
) -> Result<T, WorkflowError> {
    let token = uuid::Uuid::new_v4().to_string();
    let result: std::sync::Arc<std::sync::Mutex<Option<T>>> =
        std::sync::Arc::new(std::sync::Mutex::new(None));
    let slot = result.clone();
    let change = std::sync::Arc::new(std::sync::Mutex::new(Some(change)));
    let written = shared
        .store
        .with_lock(
            WithLock {
                name: STORE_FILE.into(),
            },
            move |text| {
                let slot = slot.clone();
                let change = change.lock().unwrap().take().expect("one store change");
                Box::pin(async move {
                    let mut store = match text {
                        None => RunStore { runs: Vec::new() },
                        Some(text) => match RunStore::decode(text.as_bytes()) {
                            Ok(store) => store,
                            Err(error) => {
                                return Err(PluginFileError::Rejected {
                                    reason: "workflow".into(),
                                    message: error.to_string(),
                                });
                            }
                        },
                    };
                    let value = match change(&mut store) {
                        Ok(value) => value,
                        Err(error) => {
                            return Err(PluginFileError::Rejected {
                                reason: "workflow".into(),
                                message: error.message,
                            });
                        }
                    };
                    *slot.lock().unwrap() = Some(value);
                    match store.encode() {
                        Ok(text) => Ok(Some(WithLockChange {
                            text: Some(text),
                            value: serde_json::Value::Null,
                        })),
                        Err(error) => Err(PluginFileError::Rejected {
                            reason: "workflow".into(),
                            message: error.to_string(),
                        }),
                    }
                })
            },
        )
        .await;
    if let Err(error) = written {
        let error = WorkflowError::from(error);
        shared.fail(error.message.clone()).await;
        return Err(error);
    }
    let token = std::sync::Arc::new(std::sync::Mutex::new(Some(
        dim_agent_capabilities::file_storage::Bytes::new(token),
    )));
    let written = shared
        .store
        .write(
            dim_app_server::plugin_files::NameRequest {
                name: CHANGE_TOKEN_FILE.into(),
            },
            move || {
                let token = token.clone();
                Box::pin(async move { Ok(token.lock().unwrap().take()) })
            },
        )
        .await;
    if let Err(error) = written {
        let error = WorkflowError::from(error);
        shared.fail(error.message.clone()).await;
        return Err(error);
    }
    Ok(result
        .lock()
        .unwrap()
        .take()
        .expect("one store change value"))
}

pub fn now() -> String {
    jiff::Timestamp::now()
        .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

pub fn need<'a>(
    runs: &'a RunStore,
    run_id: &str,
    caller: Option<&Caller>,
) -> Result<&'a Run, WorkflowError> {
    let run = runs
        .runs
        .iter()
        .find(|run| run.run_id == run_id)
        .ok_or_else(WorkflowError::run_not_found)?;
    if let Some(caller) = caller {
        let allowed = match &run.started_by {
            StartedBy::Tool { session_id, .. } => session_id == &caller.session_id,
            StartedBy::Management => false,
        } || run
            .report_to
            .as_ref()
            .is_some_and(|to| to.session_id == caller.session_id);
        if !allowed {
            return Err(WorkflowError::run_not_found());
        }
    }
    Ok(run)
}

pub(crate) fn policy(definition: &Definition) -> Option<PermissionPolicy> {
    definition.policy.map(|policy| PermissionPolicy {
        preset: match policy {
            Policy::ReadOnly => PermissionPreset::ReadOnly,
            Policy::WorkspaceWrite => PermissionPreset::WorkspaceWrite,
            Policy::FullAccess => PermissionPreset::FullAccess,
        },
        allowed_tools: Vec::new(),
        disallowed_tools: Vec::new(),
    })
}

fn handler(shared: Arc<Shared>) -> Handler {
    Arc::new(move |call, cancel, _progress| {
        let shared = shared.clone();
        Box::pin(async move { dispatch(&shared, call, &cancel).await })
    })
}

async fn dispatch(
    shared: &Arc<Shared>,
    call: MethodCall,
    cancel: &CancellationToken,
) -> Result<Value, RpcError> {
    shared
        .available()
        .map_err(|error| RpcError::service(&error.code, error.message))?;
    let _hold = Activity::take(&shared.activity)
        .ok_or_else(|| RpcError::service("service_reloading", "Process admission is paused"))?;
    match call.method.as_str() {
        "workflow.list" => {
            let request: ListParams = params(call.params)?;
            let loaded = shared
                .catalog
                .load(&request.cwd)
                .await
                .map_err(|error| rpc(error.into()))?;
            Ok(listing(&loaded.entries, false))
        }
        "workflow.save" => {
            let request: SaveParams = serde_json::from_value(call.params)
                .map_err(|error| RpcError::service("invalid_params", error.to_string()))?;
            let (source, expected_revision, cwd, document) = match request {
                SaveParams::User {
                    expected_revision,
                    document,
                } => (DefinitionSource::User, expected_revision, None, document),
                SaveParams::Project { cwd, document } => {
                    (DefinitionSource::Project, None, Some(cwd), document)
                }
            };
            let name = shared
                .catalog
                .save(SaveRequest {
                    source,
                    expected_revision,
                    cwd,
                    document,
                })
                .await
                .map_err(|error| rpc(error.into()))?;
            Ok(json!({"name": name}))
        }
        "workflow.start" => {
            let request: StartParams = params(call.params)?;
            let run = engine::start(
                shared,
                engine::StartRequest {
                    name: request.name,
                    source: request.source,
                    cwd: request.cwd,
                    params: request.params,
                    report_to: request.report_to,
                    started_by: StartedBy::Management,
                    cancel: Some(cancel.clone()),
                },
            )
            .await
            .map_err(rpc)?;
            Ok(json!({"run_id": run.run_id}))
        }
        "workflow.status" => {
            let request: StatusParams = params(call.params)?;
            let runs = read_store(shared).await.map_err(rpc)?;
            match request.run_id {
                Some(run_id) => Ok(
                    serde_json::to_value(need(&runs, &run_id, None).map_err(rpc)?)
                        .map_err(|error| RpcError::service("invalid_data", error.to_string()))?,
                ),
                None => Ok(serde_json::to_value(&runs.runs)
                    .map_err(|error| RpcError::service("invalid_data", error.to_string()))?),
            }
        }
        "workflow.stop" => {
            let request: StopParams = params(call.params)?;
            let _ = cancel;
            let run = engine::stop(shared, &request.run_id, None)
                .await
                .map_err(rpc)?;
            Ok(serde_json::to_value(run)
                .map_err(|error| RpcError::service("invalid_data", error.to_string()))?)
        }
        method => Err(RpcError::service(
            "unknown_method",
            format!("unknown Workflow method {method}"),
        )),
    }
}

fn rpc(error: WorkflowError) -> RpcError {
    RpcError::service(&error.code, error.message)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListParams {
    cwd: String,
}

#[derive(Deserialize)]
#[serde(tag = "source", rename_all = "lowercase", deny_unknown_fields)]
enum SaveParams {
    User {
        #[serde(default, rename = "expectedRevision")]
        expected_revision: Option<String>,
        document: Value,
    },
    Project {
        cwd: String,
        document: Value,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartParams {
    name: String,
    #[serde(default)]
    source: Option<DefinitionSource>,
    cwd: String,
    #[serde(default)]
    report_to: Option<ReportTo>,
    #[serde(default)]
    params: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusParams {
    #[serde(default)]
    run_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StopParams {
    run_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn save_params_decode_the_management_wire() {
        let value = json!({"source": "user", "document": {"schema": "dim.workflow/v1"}});
        let params: SaveParams = serde_json::from_value(value).unwrap();
        match params {
            SaveParams::User { document, .. } => assert!(document.is_object()),
            SaveParams::Project { .. } => panic!("wrong source"),
        }
    }
}
