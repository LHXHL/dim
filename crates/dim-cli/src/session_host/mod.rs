use rutis::host::CtxHost;
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dim_agent_types::{
    ApprovalCallView, ApprovalDecision, DEFAULT_BRANCH_ID, ModelId, ModelPreferences,
    ROOT_BRANCH_ID,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::time::Instant;

use crate::args::Options;
use crate::client::{self, Client, Message};
use crate::model::session::submission::{
    Delivery, PreparedDraft, SubmissionKey, prepared_user, refused,
};
use crate::model::session::{
    ACCOUNT_NAMESPACE, Account, AccountDescriptor, Command, CompactReply, CompactionSetting,
    ContextReading, DIM_OAUTH_ID, DeleteOutcome, DeleteReply, DraftPart, EmptyProvider,
    EmptyReason, ExecutionSnapshot, ManagementReply, ModelItem, ModelList, ModelOutcome,
    ModelPolicyUpdate, NeedsLimitsProvider, OauthEvent, OauthStart, Origin, PluginItem,
    PluginReply, PromptField, PromptSetting, ProviderAction, ProviderEntry, RuntimeAction,
    RuntimeItem, RuntimesError, SandboxBackend, SessionItem, SessionPort, SessionsScope,
    SubagentModelPolicy, SuggestionSetting, SwitchKind, Update, Usage, stored_title,
};
use crate::model::view::{
    Earlier, LineState, LineView, LoopCount, SideLine, TaskOutputState, TaskTarget,
    WorkflowInventory,
};
use crate::projection::Projection;
use crate::wire::{
    Attached, CatalogModel, Configuration, Created, DisplayNotice, Event, EventContent,
    EventNotice, Progress, ProviderCatalogSnapshot,
};
use crate::{
    args::permission, client::configure, client::mcp, commands::update,
    session_create_from_options, session_create_params,
};
use dim_agent_capabilities::workspace_tools::repository::repository_workspaces;
use dim_agent_types::native_files;

mod compaction;
mod inventory;
mod member;
mod report;
mod tasks;
mod workflow;
use member::Members;
use tasks::{BranchHistory, HistoryRequest, INHERITED_TIMEOUT, InheritedHistory, StopBatch};
use workflow::WorkflowReads;
mod commands;
mod lifecycle;
mod mcp_plugins;
mod messages;
mod projection;
mod providers_auth;
mod shell;
#[cfg(test)]
mod tests;
mod types;
use projection::*;
pub(crate) use projection::{
    LimitTarget, adopt_startup, clear_model_preferences, clear_saved_model_preferences,
    declare_model_limits,
};
use providers_auth::*;
use shell::*;
use types::*;

const PUBLISH_INTERVAL: Duration = Duration::from_millis(16);
const OUTPUT_INTERVAL: Duration = Duration::from_secs(1);
const SHELL_LIST_INTERVAL: Duration = Duration::from_millis(500);
const LEAF_CLOSE_DRAIN: Duration = Duration::from_millis(100);
const LEAF_PING_TIMEOUT: Duration = Duration::from_millis(500);
const STARTUP_PREVIEW_BUDGET: Duration = Duration::from_secs(5);
const PROVIDER_METHODS: [&str; 5] = [
    "provider.management",
    "provider.management.list",
    "provider.create",
    "provider.update",
    "provider.probe",
];

const MODEL_POLICY_METHODS: [&str; 2] = [
    "collaboration.model_policy",
    "collaboration.set_model_policy",
];
const LOGIN_POLL: Duration = Duration::from_secs(1);
const NO_SESSION: &str = "Sign in with /login or choose a model with /models to start a session.";
const PLUGIN_MISSING: &str = "The DimAgent account plugin is not installed in this build";
const USAGE_MISSING: &str = "This account plugin does not report usage";
const QUEUE_LEFT: &str = "That message has already left the queue.";

pub struct SessionHost {
    root: rutis::Ctx,
    runtime: tokio::runtime::Handle,
    commands: UnboundedSender<Command>,
    updates: mpsc::Receiver<Update>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl SessionPort for SessionHost {
    fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }
    fn drain(&self) -> Vec<Update> {
        self.updates.try_iter().collect()
    }
    fn shutdown(self: Box<Self>) {
        SessionHost::shutdown(*self);
    }
}

#[derive(serde::Deserialize)]
struct ToolModeState {
    mode: String,
    effective: String,
}

impl SessionHost {
    pub fn start(
        options: Options,
        client: Client,
        language: &'static str,
        notice: Option<String>,
    ) -> Self {
        let runtime = tokio::runtime::Handle::current();
        let root = rutis::Ctx::root_with_sink(runtime.clone(), std::sync::Arc::new(|_| {}));
        let ctx = root.clone();
        let (commands, command_rx) = unbounded_channel();
        let (update_tx, updates) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("dim-session".into())
            .spawn(move || {
                crate::commands::management::use_language(language);
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ = update_tx.send(Update::Failed(format!("runtime: {error}")));
                        return;
                    }
                };
                runtime.block_on(run(options, client, notice, command_rx, update_tx, ctx));
            })
            .expect("spawn session thread");
        Self {
            root,
            runtime,
            commands,
            updates,
            thread: Some(thread),
        }
    }

    pub fn shutdown(mut self) {
        drop(std::mem::replace(&mut self.commands, unbounded_channel().0));
        if let Some(thread) = self.thread.take() {
            let deadline = std::time::Instant::now() + Duration::from_millis(150);
            while !thread.is_finished() && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if thread.is_finished() {
                let _ = thread.join();
            }
        }
    }
}

impl Drop for SessionHost {
    fn drop(&mut self) {
        let root = self.root.clone();
        self.runtime.spawn(async move {
            let _ = root.shutdown().await;
        });
    }
}

struct LineProjection {
    projection: Projection,
    cursor: u64,
}

impl LineProjection {
    fn new(branch: &str) -> Self {
        Self {
            projection: Projection::for_branch(branch),
            cursor: 0,
        }
    }
}

fn transcript_mut<'a>(
    main: &'a mut Projection,
    lines: &'a mut std::collections::BTreeMap<String, LineProjection>,
    branch: &str,
) -> Option<&'a mut Projection> {
    if let Some(line) = lines.get_mut(branch) {
        return Some(&mut line.projection);
    }
    (branch == ROOT_BRANCH_ID).then_some(main)
}

fn next_default_branch(
    attached: &Attached,
    directory: Option<&dim_client::wire::BranchDirectory>,
) -> String {
    attached
        .default_branch
        .as_ref()
        .map(|cursor| cursor.branch_id.clone())
        .or_else(|| directory.and_then(|directory| directory.default_branch_id.clone()))
        .unwrap_or_else(|| ROOT_BRANCH_ID.into())
}

struct Worker {
    options: Options,
    client: Client,
    updates: mpsc::Sender<Update>,
    ctx: rutis::Ctx,
    leaf_node: Option<rutis::host::FiberView>,
    leaf_closed: Option<tokio::sync::oneshot::Receiver<()>>,
    ui_identity: Option<crate::commands::leaf::Opened>,
    session_id: String,
    pending_switch: Option<PendingSwitch>,
    shutdown_interrupted: bool,
    startup_pending: bool,
    session_title: Option<String>,
    title_revision: u64,
    session_cwd: Option<String>,
    parked: String,
    projection: Projection,
    retired_inputs: std::collections::HashMap<String, bool>,
    question_responses: Vec<(u64, String, crate::model::question::Call)>,
    approval_details: std::collections::BTreeMap<u64, MemberDetailRead>,
    cursors: std::collections::HashMap<String, u64>,
    tool_origins: std::collections::VecDeque<(String, String, String)>,
    projection_id: u64,
    stream_revision: u64,
    default_branch: String,
    focus: String,
    following_default: bool,
    focus_reset_revision: u64,
    permissions_pending: bool,
    side: Option<String>,
    lines: std::collections::BTreeMap<String, LineProjection>,
    task_history: std::collections::HashMap<String, BranchHistory>,
    task_history_queue: std::collections::VecDeque<String>,
    task_history_request: Option<HistoryRequest>,
    directory: Option<dim_client::wire::BranchDirectory>,
    directory_request: Option<u64>,
    inherited: Option<InheritedHistory>,
    methods: std::collections::HashSet<String>,
    report_generations: std::collections::HashMap<u64, u64>,
    model_through: u64,
    task_stops: Option<StopBatch>,
    workflow: WorkflowReads,
    active_loops: LoopCount,
    loop_stale: bool,
    loop_request: Option<u64>,
    members: Members,
    compaction: compaction::CompactionReads,
    output: Option<OutputWatch>,
    output_request: Option<(u64, bool)>,
    repository_request: Option<(u64, uuid::Uuid)>,
    catalog_request: Option<(u64, String, bool, SessionsScope, bool)>,
    active_sessions_request: Option<(u64, String)>,
    account_read: Option<(u64, AccountRead)>,
    account_expiration_request: Option<(u64, Instant, tokio::sync::oneshot::Sender<()>)>,
    expired_account: Option<AccountGeneration>,
    publish_at: Option<tokio::time::Instant>,
    shell: Option<ShellState>,
    shell_list_request: Option<u64>,
    ui_id: Option<String>,
    shell_stops: Vec<u64>,
    model: Option<Configuration>,
    line_configurations: std::collections::HashMap<String, LineConfiguration>,
    unreadable_line: Option<String>,
    preview: Option<Configuration>,
    elevation_noticed: Option<crate::wire::AutoCompactWindowElevation>,
    pending: Option<(ModelId, ModelPreferences)>,
    model_session: Option<String>,
    mcp_attempt: Option<McpAttempt>,
    mcp_callbacks: (UnboundedSender<McpCallback>, UnboundedReceiver<McpCallback>),
    mcp_required: std::collections::HashSet<String>,
    login: Option<Login>,
    login_callbacks: (UnboundedSender<McpCallback>, UnboundedReceiver<McpCallback>),
    opening_reads: Vec<(u64, OpeningRead)>,
    moves: u64,
    context_stale: bool,
    context_request: Option<(u64, bool)>,
    last_usage: Option<LastUsage>,
    compact_requests: Vec<u64>,
    suggestion_methods: Option<bool>,
    suggestion_throttle_noted: bool,
    isolation_preserved: Option<PreservedExecution>,
    auto_review_supported: bool,
}

#[derive(Clone)]
struct PendingSwitch {
    session_id: String,
    model: Option<ModelId>,
    kind: SwitchKind,
    register: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct PreservedExecution {
    strict: bool,
    env: Vec<String>,
}

struct MemberDetailRead {
    projection_id: u64,
    branch_id: String,
    request_id: String,
    allow: bool,
}

async fn prepare_draft(
    client: &mut Client,
    session: &str,
    parts: &mut [DraftPart],
    remote: bool,
    source_references: bool,
) -> crate::Result<()> {
    #[derive(serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Put<'a> {
        session_id: &'a str,
        text: &'a str,
    }
    let mut pastes = 0;
    for part in parts {
        match part {
            DraftPart::Text(_) => {}
            DraftPart::Paste(text) => {
                pastes += 1;
                let stored: dim_agent_types::native_files::ImportedFile = client
                    .typed(
                        "attachment.put",
                        serde_json::to_value(Put {
                            session_id: session,
                            text,
                        })?,
                    )
                    .await
                    .map_err(|error| format!("Paste {pastes}: {error}"))?;
                let text = format!(
                    "[Pasted text: {} ({} lines)]",
                    stored.path,
                    text.lines().count()
                );
                let block = stored.into_content(
                    text,
                    "paste.txt".into(),
                    Some("text/plain".into()),
                    source_references,
                );
                *part = match block {
                    dim_agent_types::ContentBlock::Text { text } if !remote => {
                        DraftPart::Text(text)
                    }
                    block => DraftPart::Block(block),
                };
            }
            DraftPart::File {
                path,
                label,
                target_image,
            } => {
                let block = crate::media::attachments::resolve_file(
                    client,
                    session,
                    path,
                    label,
                    *target_image,
                    source_references,
                )
                .await?;
                *part = DraftPart::Block(block);
            }
            DraftPart::Block(block) => {
                crate::media::images::import(client, session, std::slice::from_mut(block), remote)
                    .await
                    .map_err(|error| {
                        if remote {
                            error
                        } else {
                            format!("Image import failed: {error}").into()
                        }
                    })?
            }
        }
    }
    Ok(())
}

async fn run(
    options: Options,
    client: Client,
    notice: Option<String>,
    mut commands: UnboundedReceiver<Command>,
    updates: mpsc::Sender<Update>,
    ctx: rutis::Ctx,
) {
    if let Some(notice) = notice {
        let _ = updates.send(Update::Notice(notice));
    }
    if update::enabled() && options.endpoint.is_none() {
        let offers = updates.clone();
        let home = options.home.clone();
        let managed = options.server.is_none()
            && (client.offers("daemon.shutdown.drain") || client.offers("daemon.shutdown.ifIdle"));
        tokio::spawn(async move {
            if let Some(mut offer) = update::available(&home, env!("CARGO_PKG_VERSION")).await {
                offer.direct &= managed;
                let _ = offers.send(Update::Upgrade(offer));
            }
        });
    }
    let can_drain = options.endpoint.is_none()
        && options.server.is_none()
        && client.offers("daemon.shutdown.drain");
    let environments_supported = client.offers("session.create.envs");
    let _ = updates.send(Update::DaemonCapabilities {
        can_drain,
        environments_supported,
    });
    let mut worker = Worker::new(options, client, updates.clone(), ctx);
    worker.send(Update::Permissions(Ok(dim_agent_types::PermissionPolicy {
        preset: worker
            .options
            .permission
            .unwrap_or(dim_agent_types::PermissionPreset::WorkspaceWrite),
        ..Default::default()
    })));
    if let Err(error) = worker.open().await {
        let _ = updates.send(Update::StartupFailed {
            message: client::startup_failure_text(&error),
            resumable: client::resume_can_succeed(&error),
        });
        return;
    }
    worker.startup_pending = worker.session_id.is_empty();
    let mut preparation = tokio::task::JoinSet::new();
    loop {
        if let Err(error) = worker.poll_member().await {
            match worker
                .recover_or_fail(error, &mut commands, &mut preparation)
                .await
            {
                ReconnectOutcome::Restored => continue,
                ReconnectOutcome::Exited => break,
                ReconnectOutcome::Failed(error) => {
                    worker.fail(error);
                    break;
                }
            }
        }
        if let Err(error) = worker.poll_task_history().await {
            match worker
                .recover_or_fail(error, &mut commands, &mut preparation)
                .await
            {
                ReconnectOutcome::Restored => continue,
                ReconnectOutcome::Exited => break,
                ReconnectOutcome::Failed(error) => {
                    worker.fail(error);
                    break;
                }
            }
        }
        worker.poll_task_stops().await;
        worker.poll_workflow().await;
        worker.poll_loops().await;
        worker.poll_context().await;
        worker.poll_compaction().await;
        let workflow_poll = worker.workflow.next_at.filter(|_| worker.workflow_ready());
        let inherited_poll = worker.inherited_deadline();
        let login_poll = worker.login.as_ref().and_then(|login| login.poll_at);
        let shell_poll = worker.shell_poll_at();
        let output_poll = worker
            .output
            .as_ref()
            .and_then(|output| output.poll_at)
            .filter(|_| worker.output_request.is_none());
        tokio::select! {
            command = commands.recv() => {
                let Some(command) = command else { break };
                let Some(command) = worker.typed_command(command) else { continue };
                if worker.session_id.is_empty()
                    && matches!(
                        command,
                        Command::Submit { .. }
                            | Command::SubmitDraft { .. }
                            | Command::ShellRun { .. }
                    )
                {
                    let started = worker.start_session().await;
                    if started.is_ok() {
                        worker.startup_pending = false;
                    }
                    if let Err(error) = started {
                        if client::is_reconnectable_error(&error) {
                            let lost_command = match command {
                                Command::Submit { text, .. } => Some(Update::DraftNotSent {
                                    parts: vec![DraftPart::Text(text)],
                                    message: "Reconnecting to App Server".into(),
                                }),
                                Command::SubmitDraft { parts, preparation: None, .. } => {
                                    Some(Update::DraftNotSent {
                                        parts,
                                        message: "Reconnecting to App Server".into(),
                                    })
                                }
                                Command::ShellRun { run_id, .. } => Some(Update::ShellDone {
                                    run_id,
                                    result: Err("Reconnecting to App Server".into()),
                                }),
                                _ => Some(Update::SubmitNotSent("Reconnecting to App Server".into())),
                            };
                            if let Some(update) = lost_command {
                                worker.send(update);
                            }
                            match worker
                                .recover_or_fail(error, &mut commands, &mut preparation)
                                .await
                            {
                                ReconnectOutcome::Restored => continue,
                                ReconnectOutcome::Exited => break,
                                ReconnectOutcome::Failed(error) => {
                                    worker.fail(error);
                                    break;
                                }
                            }
                        }
                        if !worker.session_id.is_empty() {
                            worker.send(Update::StartupFailed {
                                message: client::startup_failure_text(&error),
                                resumable: client::resume_can_succeed(&error),
                            });
                            break;
                        }
                        let error =
                            if worker.options.startup.is_some() || worker.model_session.is_some() {
                                error.to_string()
                            } else {
                                no_session(&error)
                            };
                        worker.send(match command {
                            Command::ShellRun { run_id, .. } => Update::ShellDone {
                                run_id,
                                result: Err(error),
                            },
                            _ => Update::SubmitNotSent(error),
                        });
                        continue;
                    }
                }
                let submitted_line = match &command {
                    Command::Submit { line, .. } | Command::SubmitDraft { line, .. } => {
                        Some(line.as_str())
                    }
                    _ => None,
                };
                if let Some(line) = submitted_line
                    && line == worker.focus
                    && worker
                        .task_history
                        .get(&worker.focus)
                        .is_some_and(|history| history.error.is_some())
                {
                    let message = "Conversation state could not be read; retry the read before submitting".to_owned();
                    worker.send(match command {
                        Command::SubmitDraft { parts, preparation: None, .. } => {
                            Update::DraftNotSent { parts, message }
                        }
                        _ => Update::SubmitNotSent(message),
                    });
                    continue;
                }
                if let Command::SubmitDraft {mut parts,mode,preparation:Some(cancel),..} = command {
                    let session = worker.session_id.clone();
                    let line = worker.focus.clone();
                    let config = worker.client.connection_config().clone();
                    let instance = worker.client.instance_id().to_owned();
                    let source_references = worker.methods.contains("session.sources");
                    preparation.spawn(async move {
                        let prepare = async {
                            if !parts.iter().any(DraftPart::needs_preparation) {
                                return Ok(());
                            }
                            let mut client = Client::connect(&config).await?;
                            if client.instance_id() != instance {
                                return Err("Target changed during attachment preparation".into());
                            }
                            prepare_draft(
                                &mut client, &session, &mut parts, true, source_references,
                            ).await
                        };
                        let result = tokio::select! {
                            result = prepare => result,
                            _ = cancel.cancelled() => Err("Attachment preparation cancelled".into()),
                        };
                        Update::RemoteDraftPrepared {
                            session,
                            line,
                            mode,
                            parts,
                            error: result.err().map(|error| error.to_string()),
                        }
                    });
                } else if let Err(error) = worker.command(command).await {
                    match worker
                        .recover_or_fail(error, &mut commands, &mut preparation)
                        .await
                    {
                        ReconnectOutcome::Restored => continue,
                        ReconnectOutcome::Exited => break,
                        ReconnectOutcome::Failed(error) => {
                            worker.fail(error);
                            break;
                        }
                    }
                }
            }
            Some(result) = preparation.join_next(), if !preparation.is_empty() => {
                match result {
                    Ok(update) => worker.send(update),
                    Err(error) => worker.send(Update::SubmitNotSent(error.to_string())),
                }
            }
            message = worker.client.next() => {
                let message = match message {
                    Ok(message) => message,
                    Err(error) => {
                        match worker
                            .recover_or_fail(error, &mut commands, &mut preparation)
                            .await
                        {
                            ReconnectOutcome::Restored => continue,
                            ReconnectOutcome::Exited => break,
                            ReconnectOutcome::Failed(error) => {
                                worker.fail(error);
                                break;
                            }
                        }
                    }
                };
                if let Err(error) = worker.message(message).await {
                    match worker
                        .recover_or_fail(error, &mut commands, &mut preparation)
                        .await
                    {
                        ReconnectOutcome::Restored => continue,
                        ReconnectOutcome::Exited => break,
                        ReconnectOutcome::Failed(error) => {
                            worker.fail(error);
                            break;
                        }
                    }
                }
            }
            Some(callback) = worker.mcp_callbacks.1.recv() => worker.mcp_callback(callback).await,
            Some(callback) = worker.login_callbacks.1.recv() => {
                worker.login_callback(callback).await
            },
            leaf = async {
                match &mut worker.leaf_closed {
                    Some(receiver) => receiver.await,
                    None => std::future::pending().await,
                }
            } => {
                worker.leaf_closed = None;
                worker.ui_identity = None;
                if leaf.is_ok() {
                    let mut closed = false;
                    let mut reconnect = None;
                    let mut ping_id = None;
                    let mut deadline = tokio::time::Instant::now() + LEAF_CLOSE_DRAIN;
                    loop {
                        match tokio::time::timeout_at(deadline, worker.client.next()).await {
                            Ok(Ok(message)) => {
                                if let Message::Response { id: reply, result } = &message
                                    && Some(*reply) == ping_id
                                {
                                    if let Err(error) = result
                                        && client::is_shutdown_rpc_error(error)
                                    {
                                        reconnect = Some(crate::Error::from(dim_client::RpcError {
                                            code: error.code,
                                            message: error.message.clone(),
                                            data: error.data.clone(),
                                        }));
                                    }
                                    break;
                                }
                                let is_shutdown = matches!(
                                    &message,
                                    Message::Notice { method, .. } if method == "ui.shutdown"
                                );
                                if let Err(error) = worker.message(message).await {
                                    reconnect = Some(error);
                                    break;
                                }
                                if is_shutdown {
                                    closed = true;
                                    break;
                                }
                            }
                            Ok(Err(error)) => {
                                reconnect = Some(error);
                                break;
                            }
                            Err(_) if ping_id.is_none() => {
                                match worker.client.send("daemon.ping", json!({})).await {
                                    Ok(id) => {
                                        ping_id = Some(id);
                                        deadline = tokio::time::Instant::now() + LEAF_PING_TIMEOUT;
                                    }
                                    Err(error) => {
                                        reconnect = Some(error);
                                        break;
                                    }
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    if let Some(error) = reconnect {
                        match worker
                            .recover_or_fail(error, &mut commands, &mut preparation)
                            .await
                        {
                            ReconnectOutcome::Restored => continue,
                            ReconnectOutcome::Exited => break,
                            ReconnectOutcome::Failed(error) => {
                                worker.fail(error);
                                break;
                            }
                        }
                    }
                    if !closed {
                        if worker.options.endpoint.is_some() {
                            let _ = updates.send(Update::Failed(
                                "Remote interface disconnected".into(),
                            ));
                        } else {
                            let _ = updates.send(Update::Shutdown {
                                reason: "Interface closed".into(),
                            });
                        }
                        break;
                    }
                }
            }
            _ = tokio::time::sleep_until(output_poll.unwrap_or_else(tokio::time::Instant::now)),
                if output_poll.is_some() => {
                    if let Err(error) = worker.poll_task_output().await {
                        match worker
                            .recover_or_fail(error, &mut commands, &mut preparation)
                            .await
                        {
                            ReconnectOutcome::Restored => continue,
                            ReconnectOutcome::Exited => break,
                            ReconnectOutcome::Failed(error) => {
                                worker.fail(error);
                                break;
                            }
                        }
                    }
                },
            _ = tokio::time::sleep_until(shell_poll.unwrap_or_else(tokio::time::Instant::now)),
                if shell_poll.is_some() => {
                    if let Err(error) = worker.poll_detached_shell().await {
                        match worker
                            .recover_or_fail(error, &mut commands, &mut preparation)
                            .await
                        {
                            ReconnectOutcome::Restored => continue,
                            ReconnectOutcome::Exited => break,
                            ReconnectOutcome::Failed(error) => {
                                worker.fail(error);
                                break;
                            }
                        }
                    }
                },
            _ = tokio::time::sleep_until(login_poll.unwrap_or_else(tokio::time::Instant::now)),
                if login_poll.is_some() => worker.poll_login().await,
            _ = tokio::time::sleep_until(workflow_poll.unwrap_or_else(tokio::time::Instant::now)),
                if workflow_poll.is_some() => {},
            _ = tokio::time::sleep_until(
                inherited_poll.unwrap_or_else(tokio::time::Instant::now),
            ),
                if inherited_poll.is_some() => worker.inherited_timed_out(),
            _ = tokio::time::sleep_until(
                worker.publish_at.unwrap_or_else(tokio::time::Instant::now),
            ),
                if worker.publish_at.is_some() => worker.publish(),
        }
    }
}
