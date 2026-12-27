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
    configure, mcp, permission, session_create_from_options, session_create_params, update,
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManagementInfo {
    provider_id: String,
    source: String,
    display_name: String,
    enabled: Option<bool>,
    version: Option<u32>,
    connection: Option<ManagementConnection>,
    account: Option<ManagementAccount>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManagementEntry {
    #[serde(flatten)]
    info: ManagementInfo,
    preferences: std::collections::BTreeMap<String, serde_json::Value>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManagementUpdateSummary {
    #[serde(flatten)]
    info: ManagementInfo,
    models_listed: Option<ModelsListed>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManagementAccount {
    namespace: String,
    login_methods: Vec<String>,
    state: Option<ManagementAccountState>,
}

#[derive(Deserialize)]
struct ManagementAccountState {
    account: Option<crate::model::session::Account>,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct AccountGeneration {
    credential_epoch: String,
    generation: u64,
}

#[derive(Deserialize)]
struct AccountStatus {
    #[serde(flatten)]
    generation: AccountGeneration,
    account: Option<Account>,
}

enum AccountRead {
    Providers(String),
    Status(String),
}
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ModelsListed {
    Listed,
    Bundled,
    Unsupported,
    Disabled,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManagementConnection {
    driver_kind: String,
    auth: serde_json::Value,
    base_url: String,
    credential_configured: bool,
    #[serde(default)]
    glued_prefix: Option<String>,
}
#[derive(Deserialize)]
struct ProviderManagement {
    providers: Vec<ManagementEntry>,
}
#[derive(Deserialize)]
struct ProviderManagementPage {
    providers: Vec<ManagementInfo>,
    errors: Vec<ManagementError>,
    next: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManagementError {
    provider_id: String,
    message: String,
}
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
                crate::management::use_language(language);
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
    ui_identity: Option<crate::leaf::Opened>,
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
    question_responses: Vec<(u64, String, crate::question::Call)>,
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

enum ShellState {
    Request {
        id: u64,
        run_id: String,
        branch_id: String,
        command: String,
        private: bool,
        after_seq: u64,
        stop_requested: bool,
        recorded_seq: Option<u64>,
    },
    Detached {
        run_id: String,
        branch_id: String,
        command: String,
        private: bool,
        after_seq: u64,
        stop_requested: bool,
        poll_at: Instant,
    },
}

impl ShellState {
    fn run_id(&self) -> &str {
        match self {
            Self::Request { run_id, .. } | Self::Detached { run_id, .. } => run_id,
        }
    }

    fn stop_requested(&self) -> bool {
        match self {
            Self::Request { stop_requested, .. } | Self::Detached { stop_requested, .. } => {
                *stop_requested
            }
        }
    }

    fn set_stop_requested(&mut self, value: bool) {
        match self {
            Self::Request { stop_requested, .. } | Self::Detached { stop_requested, .. } => {
                *stop_requested = value;
            }
        }
    }

    fn take_recorded(&mut self) -> Option<u64> {
        match self {
            Self::Request { recorded_seq, .. } => recorded_seq.take(),
            Self::Detached { .. } => None,
        }
    }

    fn into_detached(self, poll_at: Instant) -> Self {
        match self {
            Self::Request {
                run_id,
                branch_id,
                command,
                private,
                after_seq,
                stop_requested,
                ..
            }
            | Self::Detached {
                run_id,
                branch_id,
                command,
                private,
                after_seq,
                stop_requested,
                ..
            } => Self::Detached {
                run_id,
                branch_id,
                command,
                private,
                after_seq,
                stop_requested,
                poll_at,
            },
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShellList {
    runs: Vec<ShellListRun>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShellListRun {
    run_id: String,
}

fn recorded_shell_result(sequence: u64) -> crate::model::shell::ShellResult {
    crate::model::shell::ShellResult {
        status: "completed".into(),
        exit_code: None,
        signal: None,
        reason: None,
        output: String::new(),
        truncated: false,
        recorded: Some(crate::model::shell::Recorded::Written { sequence }),
    }
}

struct OutputWatch {
    target: TaskTarget,
    poll_at: Option<tokio::time::Instant>,
}

enum OpeningRead {
    Catalog(ModelId),
    Permissions { line: String, generation: u64 },
    Skills,
}

fn catalog_features(entry: Option<CatalogModel>) -> Update {
    let images = entry.as_ref().is_none_or(|entry| {
        entry.capabilities.vision || entry.capabilities.modalities.iter().any(|m| m == "image")
    });
    let service_tiers = entry
        .and_then(|entry| entry.metadata?.service_tier)
        .is_some_and(|tier| {
            tier.supported
                && ["priority", "default"]
                    .iter()
                    .all(|value| tier.options.iter().any(|option| option == value))
        });
    Update::ModelFeatures {
        images,
        service_tiers,
    }
}

struct Login {
    tag: u64,
    migrate_legacy: bool,
    provider_id: String,
    namespace: String,
    attempt_id: String,
    poll_at: Option<tokio::time::Instant>,
    listener: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for Login {
    fn drop(&mut self) {
        if let Some(listener) = self.listener.take() {
            listener.abort();
        }
    }
}

struct McpAttempt {
    server_id: String,
    attempt_id: String,
    deadline: tokio::time::Instant,
    listener: Option<tokio::task::JoinHandle<()>>,
}

struct McpCallback {
    attempt_id: String,
    callback: crate::Result<(String, tokio::net::TcpStream)>,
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
                let block = crate::attachments::resolve_file(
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
                crate::images::import(client, session, std::slice::from_mut(block), remote)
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

enum ReconnectOutcome {
    Restored,
    Exited,
    Failed(crate::Error),
}

#[derive(Default)]
struct CatchUp {
    through: u64,
    turn_completed: bool,
    turn_interrupted: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WebToggled {
    enabled: bool,
    open: bool,
    #[serde(default)]
    url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StateNotice {
    session_id: String,
    branch_id: String,
    running: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContextUsage {
    context_window: f64,
    output_tokens: f64,
    threshold_tokens: f64,
    estimated_input_tokens: f64,
    baseline_source: String,
}

impl ContextUsage {
    fn input(&self) -> u64 {
        tokens(self.estimated_input_tokens)
    }

    fn window(&self) -> u64 {
        tokens(self.context_window)
    }

    fn reading(&self) -> ContextReading {
        ContextReading {
            input: self.input(),
            window: self.window(),
            threshold: tokens(self.threshold_tokens),
        }
    }

    fn describe(&self) -> String {
        let (input, window) = (self.input(), self.window());
        let percent = (input * 100).checked_div(window).unwrap_or(0);
        let basis = match self.baseline_source.as_str() {
            "provider_baseline" => "counted by the provider",
            _ => "estimated",
        };
        format!(
            "Context: {} / {} tokens ({percent}%), {basis} · output up to {} · compacts at {}",
            group(input),
            group(window),
            group(tokens(self.output_tokens)),
            group(tokens(self.threshold_tokens)),
        )
    }
}

fn tokens(value: f64) -> u64 {
    value.max(0.0).round() as u64
}

struct LineConfiguration {
    sequence: u64,
    configuration: Configuration,
}

#[derive(Clone, Copy)]
struct LastUsage {
    prompt_tokens: u64,
    cache_read_tokens: Option<u64>,
}

impl LastUsage {
    fn percent(&self) -> Option<String> {
        cache_hit_rate(self.prompt_tokens, self.cache_read_tokens)
    }
}

fn cache_hit_rate(prompt_tokens: u64, cache_read_tokens: Option<u64>) -> Option<String> {
    let cache_read_tokens = cache_read_tokens?;
    if prompt_tokens == 0 || cache_read_tokens > prompt_tokens {
        return None;
    }
    if cache_read_tokens == prompt_tokens {
        return Some("100%".to_owned());
    }
    if cache_read_tokens == 0 {
        return Some("0%".to_owned());
    }
    let tenths = u128::from(cache_read_tokens) * 1000 / u128::from(prompt_tokens);
    Some(if tenths >= 990 {
        format!("{}.{}%", tenths / 10, tenths % 10)
    } else if tenths >= 10 {
        format!("{}%", tenths / 10)
    } else {
        "<1%".to_owned()
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClosedNotice {
    session_id: String,
}

fn describe_session_totals(totals: &dim_agent_types::SessionUsageSummary) -> String {
    let total = tokens(totals.total.total_tokens);
    let prompt = tokens(totals.total.prompt_tokens);
    let completion = tokens(totals.total.completion_tokens);
    let conversation = tokens(totals.conversation.total_tokens);
    let compaction = tokens(totals.compaction.total_tokens);
    let approval_review = tokens(totals.approval_review.total_tokens);
    let mut line = format!(
        "Session total: {} tokens ({} in · {} out)",
        group(total),
        group(prompt),
        group(completion),
    );
    if compaction > 0 || approval_review > 0 {
        line.push_str(&format!(" · conversation {}", group(conversation)));
        if compaction > 0 {
            line.push_str(&format!(" · compaction {}", group(compaction)));
        }
        if approval_review > 0 {
            line.push_str(&format!(" · auto-review {}", group(approval_review)));
        }
    }
    line
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApprovalNotice {
    session_id: String,
    branch_id: String,
    request_id: String,
    call: ApprovalCallView,
    reason: String,
    #[serde(default)]
    env: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AutoReviewDocument {
    #[serde(default)]
    model: Option<dim_agent_types::ModelId>,
    #[serde(default)]
    decision_model: Option<dim_agent_types::ModelId>,
}

fn parse_auto_review_document(value: serde_json::Value) -> Result<AutoReviewDocument, String> {
    serde_json::from_value(value)
        .map_err(|error| format!("Invalid auto-review settings document: {error}"))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CancelNotice {
    session_id: String,
    request_id: String,
    branch_id: String,
}

impl Worker {
    fn tool_modes(&self) -> Vec<String> {
        let mut modes = vec!["normal".to_owned()];
        if self.client.supports(&["session.tool_mode.codemode"]) {
            modes.push("codemode".to_owned());
        }
        if self.client.supports(&["session.tool_mode.shell"]) {
            modes.push("shell".to_owned());
        }
        modes
    }

    async fn read_tool_mode(&mut self) {
        if self.session_id.is_empty() {
            let mode = configure::saved_tool_mode(&self.options.home)
                .unwrap_or_else(|| "normal".to_owned());
            let available = self.tool_modes();
            self.send(Update::ToolMode {
                effective: mode.clone(),
                mode,
                available,
                saved: false,
            });
            return;
        }
        if !self.client.supports(&["session.tool_mode"]) {
            return;
        }
        let params = json!({"sessionId": self.session_id});
        match self
            .client
            .typed::<ToolModeState>("session.tool_mode.get", params)
            .await
        {
            Ok(state) => self.send(Update::ToolMode {
                mode: state.mode,
                effective: state.effective,
                available: self.tool_modes(),
                saved: false,
            }),
            Err(error) => self.send(Update::Notice(format!("tool mode: {error}"))),
        }
    }

    async fn fetch_session_envs(&mut self) -> Option<crate::model::session::SessionEnvs> {
        if self.session_id.is_empty() || !self.methods.contains("session.env.get") {
            return None;
        }
        let params = serde_json::to_value(SessionIdEnvRequest {
            session_id: &self.session_id,
        })
        .ok()?;
        let reply: SessionEnvsWire = self.client.typed("session.env.get", params).await.ok()?;
        Some(reply.into())
    }

    async fn report_command_boundary(&mut self) {
        self.report_sandbox_backend().await;
        if !self.client.supports(&["settings.read", "settings.update"]) {
            return;
        }
        self.read_isolation().await;
        let review = self
            .client
            .typed::<serde_json::Value>(
                "settings.read",
                json!({"source": "approval-review", "scope": "user"}),
            )
            .await;
        self.auto_review_supported = !matches!(
            &review,
            Err(error) if client::app_error(error) == Some("settings_unknown_source")
        );
        self.send(Update::AutoReviewSupported(self.auto_review_supported));
    }

    async fn report_sandbox_backend(&mut self) {
        if self.client.supports(&["host.execution.backend"]) {
            let backend = self
                .client
                .typed::<SandboxBackend>("host.execution.backend", json!({}))
                .await
                .map_err(|error| error.to_string());
            self.send(Update::IsolationBackend(backend));
        }
    }

    async fn read_isolation(&mut self) {
        let response = self
            .client
            .typed::<serde_json::Value>(
                "settings.read",
                json!({"source": "execution", "scope": "user"}),
            )
            .await
            .map_err(|error| error.to_string());
        if let Ok(value) = &response {
            self.isolation_preserved = Some(execution_preserved(value));
        }
        self.send(Update::Isolation(response.and_then(execution_snapshot)));
    }

    async fn read_session_envs(&mut self) {
        let envs = self.fetch_session_envs().await;
        self.send(Update::SessionEnvironments(envs));
    }

    async fn fetch_available_envs(
        &mut self,
    ) -> std::result::Result<Vec<crate::model::session::HostEnvironmentItem>, String> {
        if !self.client.supports(&["environments.list"]) {
            return Err("This daemon does not provide execution environments".into());
        }
        let params = serde_json::to_value(EmptyEnvRequest {}).map_err(|error| error.to_string())?;
        let reply: HostEnvironmentsWire = self
            .client
            .typed("environments.list", params)
            .await
            .map_err(|error| error.to_string())?;
        Ok(reply.environments.into_iter().map(Into::into).collect())
    }
}

#[derive(Serialize)]
struct EmptyEnvRequest {}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionIdEnvRequest<'a> {
    session_id: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionEnvTargetRequest<'a> {
    session_id: &'a str,
    target: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionEnvAttachRequest<'a> {
    session_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<&'a str>,
    make_default: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    owner: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    provision: Option<&'static str>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EnvManifestWire {
    os: Option<String>,
    arch: Option<String>,
    home: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionEnvEntryWire {
    target: String,
    #[serde(default)]
    cwd: String,
    #[serde(default)]
    online: bool,
    manifest: Option<EnvManifestWire>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionEnvsWire {
    envs: Vec<SessionEnvEntryWire>,
    default_env: String,
}

impl From<SessionEnvsWire> for crate::model::session::SessionEnvs {
    fn from(wire: SessionEnvsWire) -> Self {
        Self {
            envs: wire
                .envs
                .into_iter()
                .map(|entry| crate::model::session::SessionEnvEntry {
                    target: entry.target,
                    cwd: entry.cwd,
                    online: entry.online,
                    os: entry.manifest.as_ref().and_then(|m| m.os.clone()),
                    arch: entry.manifest.and_then(|m| m.arch),
                })
                .collect(),
            default_env: wire.default_env,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HostEnvWire {
    target: String,
    #[serde(default)]
    online: bool,
    manifest: Option<EnvManifestWire>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HostEnvironmentsWire {
    environments: Vec<HostEnvWire>,
}

impl From<HostEnvWire> for crate::model::session::HostEnvironmentItem {
    fn from(wire: HostEnvWire) -> Self {
        let (os, arch, home) = match wire.manifest {
            Some(manifest) => (manifest.os, manifest.arch, manifest.home),
            None => (None, None, None),
        };
        Self {
            target: wire.target,
            online: wire.online,
            os,
            arch,
            home,
        }
    }
}

fn parse_session_envs(value: &serde_json::Value) -> Option<crate::model::session::SessionEnvs> {
    serde_json::from_value::<SessionEnvsWire>(value.clone())
        .ok()
        .map(Into::into)
}

impl Worker {
    fn new(
        options: Options,
        client: Client,
        updates: mpsc::Sender<Update>,
        ctx: rutis::Ctx,
    ) -> Self {
        Self {
            options,
            client,
            updates,
            ctx,
            leaf_node: None,
            leaf_closed: None,
            ui_identity: None,
            session_id: String::new(),
            pending_switch: None,
            shutdown_interrupted: false,
            startup_pending: true,
            session_title: None,
            title_revision: 0,
            session_cwd: None,
            parked: String::new(),
            model_session: None,
            projection: Projection::default(),
            retired_inputs: Default::default(),
            question_responses: Vec::new(),
            approval_details: Default::default(),
            cursors: Default::default(),
            tool_origins: Default::default(),
            projection_id: 0,
            stream_revision: 0,
            default_branch: ROOT_BRANCH_ID.into(),
            focus: DEFAULT_BRANCH_ID.into(),
            following_default: true,
            focus_reset_revision: 0,
            permissions_pending: false,
            side: None,
            lines: Default::default(),
            task_history: Default::default(),
            task_history_queue: Default::default(),
            task_history_request: None,
            directory: None,
            directory_request: None,
            inherited: None,
            methods: Default::default(),
            report_generations: Default::default(),
            model_through: 0,
            task_stops: None,
            workflow: WorkflowReads::default(),
            active_loops: LoopCount::Hidden,
            loop_stale: false,
            loop_request: None,
            members: Members::default(),
            compaction: Default::default(),
            output: None,
            output_request: None,
            repository_request: None,
            catalog_request: None,
            active_sessions_request: None,
            account_read: None,
            account_expiration_request: None,
            expired_account: None,
            publish_at: None,
            shell: None,
            shell_list_request: None,
            ui_id: None,
            shell_stops: Vec::new(),
            model: None,
            line_configurations: Default::default(),
            unreadable_line: None,
            preview: None,
            elevation_noticed: None,
            pending: None,
            mcp_attempt: None,
            mcp_callbacks: unbounded_channel(),
            mcp_required: Default::default(),
            login: None,
            login_callbacks: unbounded_channel(),
            opening_reads: Vec::new(),
            moves: 0,
            context_stale: false,
            context_request: None,
            last_usage: None,
            compact_requests: Vec::new(),
            suggestion_methods: None,
            suggestion_throttle_noted: false,
            isolation_preserved: None,
            auto_review_supported: true,
        }
    }

    async fn cancel_catalog(&mut self) -> crate::Result<()> {
        if let Some((request, ..)) = self.catalog_request.take()
            && self.client.offers("session.catalog.cancel")
        {
            self.client
                .send("session.catalog.cancel", json!({"requestId":request}))
                .await?;
        }
        Ok(())
    }

    fn scope_cwd(&self, scope: &SessionsScope) -> Option<serde_json::Value> {
        scope_cwd(self.options.workspace().as_str(), scope)
    }

    async fn open(&mut self) -> crate::Result<()> {
        if let Some(id) = self.options.resume.clone() {
            if self.options.permission.is_some()
                && !self.client.supports(&permission::PRESET_METHODS)
            {
                return Err(
                    "This daemon cannot change a Session's permission preset; omit --permission"
                        .into(),
                );
            }
            let deferred = self.options.permission.is_some()
                || self.options.startup.is_some()
                || self.options.effort.is_some()
                || self.options.model.is_some();
            self.attach(id.clone(), SwitchKind::Resumed, !deferred)
                .await?;
            if let Some(preset) = self.options.permission {
                let branch = self.default_branch.clone();
                permission::select(&mut self.client, &id, &branch, preset)
                    .await
                    .map_err(|error| {
                        client::resume_failure("Cannot set the permission preset", error)
                    })?;
            }
            let elevation =
                adopt_startup(&mut self.client, &self.options, &id, &self.default_branch).await?;
            self.notice_elevation(elevation);
            if deferred {
                self.register_ui().await?;
            }
            return Ok(());
        }
        self.report_command_boundary().await;
        let deadline = Instant::now() + STARTUP_PREVIEW_BUDGET;
        let wall_deadline = SystemTime::now() + STARTUP_PREVIEW_BUDGET;
        if self.client.offers("session.model.preview")
            && let Err(error) = self.preview_model(deadline).await
        {
            #[derive(serde::Serialize)]
            #[serde(rename_all = "camelCase")]
            struct ExpirationRequest {
                provider_id: &'static str,
                deadline_unix_ms: u64,
            }
            let notice = format!("Cannot preview startup model: {error}");
            if self.client.offers("account.plan.expiration")
                && error
                    .downcast_ref::<client::RpcError>()
                    .and_then(|rpc| rpc.data.as_ref())
                    .and_then(|data| data["defaultCandidatesExhausted"].as_bool())
                    == Some(true)
                && let Ok(unix_deadline) = wall_deadline.duration_since(UNIX_EPOCH)
                && Instant::now() < deadline
                && let Ok(id) = self
                    .client
                    .send(
                        "account.plan.expiration",
                        serde_json::to_value(ExpirationRequest {
                            provider_id: DIM_OAUTH_ID,
                            deadline_unix_ms: unix_deadline.as_millis() as u64,
                        })?,
                    )
                    .await
            {
                let (confirmed, confirmation) = tokio::sync::oneshot::channel();
                self.account_expiration_request = Some((id, deadline, confirmed));
                let updates = self.updates.clone();
                tokio::spawn(async move {
                    if !matches!(
                        tokio::time::timeout_at(deadline, confirmation).await,
                        Ok(Ok(()))
                    ) {
                        let _ = updates.send(Update::Notice(notice));
                    }
                });
            } else {
                self.send(Update::Notice(notice));
            }
        }
        self.read_skills().await;
        Ok(())
    }

    fn notice_elevation(&mut self, elevation: Option<crate::wire::AutoCompactWindowElevation>) {
        let Some(elevation) = elevation else {
            return;
        };
        if self.elevation_noticed.as_ref() == Some(&elevation) {
            return;
        }
        let notice = elevation.notice();
        self.elevation_noticed = Some(elevation);
        self.send(Update::Notice(notice));
    }

    async fn preview_model(&mut self, deadline: Instant) -> crate::Result<()> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Preview {
            model: ModelId,
            model_preferences: Option<dim_agent_types::ModelPreferences>,
            #[serde(default)]
            auto_compact_window_elevation: Option<crate::wire::AutoCompactWindowElevation>,
        }
        let preview: Preview = tokio::time::timeout_at(deadline, async {
            let mut params = session_create_from_options(&self.client, &self.options)?;
            let object = params.as_object_mut().expect("creation parameters");
            object.remove("permissionPolicy");
            object.remove("worktree");
            object.remove("toolMode");
            self.client.typed("session.model.preview", params).await
        })
        .await??;
        let configuration = Configuration {
            catalog_provider_id: None,
            provider_id: preview.model.provider_id,
            model_id: preview.model.model_id,
            capability_snapshot: None,
            model_preferences: preview.model_preferences,
            auto_compact_window: None,
            auto_compact_window_explicit: false,
        };
        self.notice_elevation(preview.auto_compact_window_elevation);
        self.preview = Some(configuration.clone());
        self.send(Update::Ready(configuration));
        Ok(())
    }

    async fn start_session(&mut self) -> crate::Result<()> {
        let attached_session = self.invalidate_projection();
        let initial = self.model.is_none() && self.model_session.is_none();
        let mut params = if initial {
            session_create_from_options(&self.client, &self.options)?
        } else {
            let mut params = session_create_params(&self.options);
            crate::add_creation_tool_mode(&self.client, &self.options, &mut params);
            crate::add_creation_worktree(&self.client, &self.options, &mut params)?;
            params
        };
        crate::add_creation_envs(&self.client, &self.options, &mut params)?;
        let from_session =
            self.model_session.is_some() && self.client.offers("session.create.modelFromSession");
        if let (false, Some((_, pending))) = (from_session, &self.pending) {
            let mut preferences = params["modelPreferences"]
                .as_object()
                .cloned()
                .unwrap_or_default();
            if let Some(effort) = &pending.reasoning_effort {
                preferences.insert("reasoningEffort".into(), json!(effort));
            }
            if let Some(tier) = &pending.service_tier {
                preferences.insert("serviceTier".into(), json!(tier));
            }
            params["modelPreferences"] = serde_json::Value::Object(preferences);
        }
        let mut target = if initial {
            self.options
                .provider
                .clone()
                .zip(self.options.model.clone())
        } else {
            None
        };
        let result = async {
            if let Some(source) = &self.model_session
                && self.client.offers("session.create.modelFromSession")
            {
                params["modelFromSession"] = json!(source);
            } else if let Some(model) = &self.model {
                let (provider, model) = (model.provider_id.clone(), model.model_id.clone());
                params["model"] = json!({"provider": provider, "modelId": model});
                target = Some((provider, model));
            }
            match self.client.typed::<Created>("session.create", params).await {
                Ok(created) => Ok(created),
                Err(error) => Err(crate::model_adoption_error(
                    &mut self.client,
                    target.as_ref().map(|(p, m)| (p.as_str(), m.as_str())),
                    error,
                )
                .await),
            }
        }
        .await;
        match result {
            Ok(created) => {
                let worktree = created.worktree.map(|worktree| {
                    format!(
                        "worktree: {}\t{}",
                        crate::sanitize::safe(&worktree.task_id),
                        crate::sanitize::safe(&worktree.root)
                    )
                });
                self.notice_elevation(created.auto_compact_window_elevation.clone());
                self.enter(
                    created.session_id,
                    Some(created.model),
                    SwitchKind::New,
                    attached_session,
                    true,
                )
                .await?;
                if let Some(worktree) = worktree {
                    self.send(Update::Notice(worktree));
                }
                Ok(())
            }
            Err(error) => {
                self.parked = attached_session;
                self.read_skills().await;
                Err(error)
            }
        }
    }

    async fn enter(
        &mut self,
        session_id: String,
        model: Option<ModelId>,
        kind: SwitchKind,
        attached_session: String,
        register: bool,
    ) -> crate::Result<()> {
        self.pending_switch = Some(PendingSwitch {
            session_id: session_id.clone(),
            model: model.clone(),
            kind,
            register,
        });
        let result: crate::Result<()> = async {
            if !attached_session.is_empty() && attached_session != session_id {
                self.client
                    .rpc("session.detach", json!({"sessionId": attached_session}))
                    .await?;
                self.ui_id = None;
            }
            let mut params = json!({"sessionId": session_id});
            if self
                .client
                .supports(&["session.history.display", "session.history.detail"])
            {
                params["display"] = json!(true);
            }
            let attached: Attached = match self.client.typed("session.attach", params).await {
                Ok(attached) => attached,
                Err(error)
                    if kind != SwitchKind::New
                        && self.client.offers("report.prepare")
                        && crate::report::session_admission_failed(&error) =>
                {
                    self.startup_pending = true;
                    self.pending_switch = None;
                    self.send(Update::Switched {
                        session_id: String::new(),
                        kind,
                        cwd: None,
                    });
                    self.read_skills().await;
                    self.reportable(
                        crate::report::Captured::observed(
                            crate::report::Operation::SessionRead,
                            dim_client::app_error(&error),
                            error.to_string(),
                        ),
                        true,
                    );
                    return Ok(());
                }
                Err(error) => return Err(error),
            };
            let model_preferences = attached.model_preferences;
            let model = match attached.model.or(model) {
                Some(model) => model,
                None => self.model_of(&session_id).await?,
            };
            let configuration = Configuration {
                catalog_provider_id: attached.catalog_provider_id,
                provider_id: model.provider_id.clone(),
                model_id: model.model_id.clone(),
                capability_snapshot: attached.capability_snapshot,
                model_preferences,
                auto_compact_window: attached.auto_compact_window,
                auto_compact_window_explicit: attached.auto_compact_window_explicit,
            };
            self.session_title = stored_title(attached.title.as_deref()).map(str::to_owned);
            self.title_revision = attached.title_revision;
            self.session_id = session_id.clone();
            self.shutdown_interrupted = false;
            self.model_session = Some(session_id.clone());
            self.unreadable_line = None;
            self.methods.clear();
            let offered = self.suggestion_offered().await;
            self.suggestion_methods = Some(offered);
            self.send(Update::SuggestionMethods(offered));
            self.report_command_boundary().await;
            self.suggestion_throttle_noted = false;
            self.session_cwd = attached.cwd;
            if register {
                self.register_ui().await?;
            }
            self.mcp_required.clear();
            self.line_configurations.insert(
                ROOT_BRANCH_ID.into(),
                LineConfiguration {
                    sequence: 0,
                    configuration: configuration.clone(),
                },
            );
            self.preview = None;
            self.pending = None;
            self.default_branch = attached
                .default_branch
                .as_ref()
                .map(|cursor| cursor.branch_id.clone())
                .unwrap_or_else(|| ROOT_BRANCH_ID.into());
            if self.client.supports(&["session.branches"]) {
                let directory: dim_client::wire::BranchDirectory = self
                    .client
                    .typed("session.branches", json!({"sessionId":self.session_id}))
                    .await?;
                if attached.default_branch.is_none() {
                    self.default_branch = directory
                        .default_branch_id
                        .clone()
                        .unwrap_or_else(|| ROOT_BRANCH_ID.into());
                }
                self.register_directory(directory);
                self.directory_request = None;
            }
            self.reset_inherited();
            self.moves += 1;
            self.focus = self.default_branch.clone();
            self.following_default = true;
            self.reset_loops();
            let conversation_line = self.focus.clone();
            self.discover_branch(&conversation_line);
            if conversation_line != ROOT_BRANCH_ID {
                self.line_projection(&conversation_line);
            }
            let conversation_cursor = dim_client::wire::resume_cursor(
                attached.default_branch.as_ref(),
                attached.sequence,
                &conversation_line,
            );
            if self.client.offers("session.history.display.transcript")
                && let Some(cursor) = conversation_cursor
            {
                self.task_history
                    .get_mut(&conversation_line)
                    .expect("the conversation is discovered")
                    .window
                    .through = Some(cursor);
            }
            let seeded = attached.default_branch.is_none() || conversation_line == ROOT_BRANCH_ID;
            self.model_through = if seeded {
                conversation_cursor.unwrap_or(0)
            } else {
                0
            };
            self.poll_task_history().await?;
            if seeded {
                self.model = Some(configuration.clone());
                self.send(Update::Ready(configuration));
            } else {
                self.model = None;
                self.send(Update::NoModel);
            }
            self.send(catalog_features(None));
            self.send(Update::Skills(Vec::new()));
            self.startup_pending = false;
            self.pending_switch = None;
            self.send(Update::Switched {
                session_id: session_id.clone(),
                kind,
                cwd: self.session_cwd.clone(),
            });
            self.read_session_envs().await;
            let mut reads = Vec::new();
            if self.client.offers("provider.catalog") {
                reads.push((
                    "provider.catalog",
                    json!({"providerId":model.provider_id,"modelId":model.model_id}),
                    OpeningRead::Catalog(model),
                ));
            }
            if self.client.supports(&permission::PRESET_METHODS) {
                self.send(Update::PermissionsUnknown);
                self.permissions_pending = self.default_branch != ROOT_BRANCH_ID;
                reads.push((
                    "session.permission.get",
                    json!({"sessionId":session_id,"branchId":self.default_branch}),
                    OpeningRead::Permissions {
                        line: self.default_branch.clone(),
                        generation: self.moves,
                    },
                ));
            }
            for (method, params, kind) in reads {
                match self.client.send(method, params).await {
                    Ok(id) => self.opening_reads.push((id, kind)),
                    Err(error) => self.send(Update::Notice(format!("{method}: {error}"))),
                }
            }
            self.read_skills().await;
            self.context_stale = true;
            self.publish();
            Ok(())
        }
        .await;
        if let Err(error) = &result
            && !client::is_reconnectable_error(error)
        {
            self.pending_switch = None;
        }
        result
    }

    async fn read_skills(&mut self) {
        if !self.client.offers("skills.catalog") {
            return;
        }
        let cwd = if self.session_id.is_empty() {
            self.options.workspace().as_str()
        } else if let Some(cwd) = self.session_cwd.as_deref() {
            cwd
        } else {
            self.send(Update::Notice(
                "Skills unavailable: the daemon did not report the Session workspace".into(),
            ));
            return;
        };
        match self.client.send("skills.catalog", json!({"cwd":cwd})).await {
            Ok(id) => self.opening_reads.push((id, OpeningRead::Skills)),
            Err(error) => self.send(Update::Notice(format!("skills.catalog: {error}"))),
        }
    }

    fn opening_reply(&mut self, kind: OpeningRead, result: Result<Value, client::RpcError>) {
        match kind {
            OpeningRead::Catalog(model) => {
                if !self.model.as_ref().is_some_and(|current| {
                    current.provider_id == model.provider_id && current.model_id == model.model_id
                }) {
                    return;
                }
                let entry = result
                    .ok()
                    .and_then(|value| serde_json::from_value::<ProviderCatalogSnapshot>(value).ok())
                    .and_then(|snapshot| snapshot.catalog)
                    .and_then(|catalog| {
                        catalog
                            .models
                            .into_iter()
                            .find(|entry| entry.id == model.model_id)
                    });
                self.send(catalog_features(entry));
            }
            OpeningRead::Permissions { line, generation } => {
                if generation != self.moves || line != self.default_branch {
                    return;
                }
                let policy = result
                    .map_err(|error| error.to_string())
                    .and_then(|value| {
                        serde_json::from_value::<permission::State>(value)
                            .map_err(|error| error.to_string())
                    })
                    .map(|state| state.policy)
                    .map_err(|error| format!("permission: unavailable ({error})"));
                if policy.is_ok() {
                    self.permissions_pending = false;
                }
                self.send(Update::Permissions(policy));
            }
            OpeningRead::Skills => {
                if result
                    .as_ref()
                    .err()
                    .is_some_and(|error| error.code == -32601)
                {
                    self.send(Update::Skills(Vec::new()));
                    return;
                }
                match result.map_err(|error| error.to_string()).and_then(|value| {
                    serde_json::from_value::<crate::management::skills::Catalog>(value)
                        .map_err(|error| error.to_string())
                }) {
                    Ok(catalog) => self.send(Update::Skills(catalog.entries)),
                    Err(error) => self.send(Update::Notice(format!("Skills unavailable: {error}"))),
                }
            }
        }
    }

    async fn model_features(&mut self, model: &ModelId) -> Update {
        catalog_features(self.catalog_entry(model).await)
    }

    async fn catalog_entry(&mut self, model: &ModelId) -> Option<CatalogModel> {
        if !self.client.offers("provider.catalog") {
            return None;
        }
        let request = self.client.typed::<ProviderCatalogSnapshot>(
            "provider.catalog",
            json!({"providerId": model.provider_id,"modelId":model.model_id}),
        );
        let snapshot = tokio::time::timeout(Duration::from_secs(5), request)
            .await
            .ok()?
            .ok()?;
        snapshot
            .catalog?
            .models
            .into_iter()
            .find(|entry| entry.id == model.model_id)
    }

    async fn compaction_window(&mut self, provider_id: &str, model_id: &str) -> Option<u64> {
        if let Some(model) = self
            .model
            .as_ref()
            .filter(|model| model.provider_id == provider_id && model.model_id == model_id)
            && let Some(window) = model
                .capability_snapshot
                .as_ref()
                .map(|snapshot| snapshot.capabilities.context_window)
        {
            return Some(window);
        }
        if self.client.offers("provider.catalog") {
            let model = ModelId {
                provider_id: provider_id.to_owned(),
                model_id: model_id.to_owned(),
            };
            if let Some(entry) = self.catalog_entry(&model).await {
                let declared = entry.capabilities.context_window;
                let window = match std::env::var("DIM_MAX_CONTEXT_TOKENS")
                    .ok()
                    .and_then(|value| value.parse::<u64>().ok())
                    .filter(|window| *window > 0)
                {
                    Some(startup) => Some(startup),
                    None => declared,
                };
                if let Some(window) = window {
                    return Some(window);
                }
            }
        }
        if !self.session_id.is_empty() {
            #[derive(serde::Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct WindowUsage {
                context_window: f64,
            }
            if let Ok(usage) = self
                .client
                .typed::<WindowUsage>(
                    "session.context.usage",
                    json!({"sessionId": self.session_id, "branchId": self.default_branch}),
                )
                .await
                && usage.context_window.is_finite()
                && usage.context_window > 0.
            {
                return Some(usage.context_window as u64);
            }
        }
        None
    }

    async fn attach(
        &mut self,
        session_id: String,
        kind: SwitchKind,
        register: bool,
    ) -> crate::Result<()> {
        let attached_session = self.invalidate_projection();
        self.enter(session_id, None, kind, attached_session, register)
            .await
    }

    fn discard_stale_session_notices(&mut self, session_id: &str) {
        const LOSSY: [&str; 9] = [
            "session.event",
            "session.display",
            "session.state",
            "session.model.progress",
            "approval.request",
            "approval.cancelled",
            "approval.resolved",
            "session.notice",
            "session.lagged",
        ];
        self.client.notices.retain(|message| match message {
            Message::Notice { method, params } => {
                params["sessionId"].as_str() != Some(session_id)
                    || !LOSSY.contains(&method.as_str())
            }
            Message::Response { .. } => true,
        });
    }

    async fn recover_or_fail(
        &mut self,
        cause: crate::Error,
        commands: &mut UnboundedReceiver<Command>,
        preparation: &mut tokio::task::JoinSet<Update>,
    ) -> ReconnectOutcome {
        if !client::is_reconnectable_error(&cause) {
            return ReconnectOutcome::Failed(cause);
        }
        let was_running = !self.session_id.is_empty()
            && (self.projection.running()
                || self.lines.values().any(|line| line.projection.running()));
        let was_interrupted = std::mem::take(&mut self.shutdown_interrupted);
        let focus_before = self.focus.clone();
        let old_instance = self.client.instance_id().to_owned();
        let config = self.client.connection_config().clone();
        preparation.abort_all();
        self.leaf_closed = None;
        self.ui_identity = None;
        self.ui_id = None;
        if let Some(node) = self.leaf_node.take() {
            let _ = node.dispose().await;
        }
        self.send(Update::Reconnecting);
        let budget = client::reconnect_budget();
        let deadline = Instant::now() + budget;
        let mut delay = client::RECONNECT_INITIAL_DELAY.min(budget);
        let mut next_attempt = Instant::now() + delay;
        let mut last_error = cause;
        loop {
            if Instant::now() >= deadline {
                return ReconnectOutcome::Failed(last_error);
            }
            let wake = next_attempt.min(deadline);
            tokio::select! {
                biased;
                command = commands.recv() => {
                    let Some(command) = command else {
                        return ReconnectOutcome::Exited;
                    };
                    match command {
                        Command::SubmitDraft { parts, .. } => {
                            self.send(Update::DraftNotSent {
                                parts,
                                message: "Reconnecting to App Server".into(),
                            });
                        }
                        Command::Submit { .. } => {
                            self.send(Update::SubmitNotSent("Reconnecting to App Server".into()));
                        }
                        Command::SubmitNow { .. } => {
                            self.send(Update::Stopped {
                                error: Some("Reconnecting to App Server".into()),
                            });
                        }
                        Command::ShellRun { run_id, .. } => {
                            self.send(Update::ShellDone {
                                run_id,
                                result: Err("Reconnecting to App Server".into()),
                            });
                        }
                        Command::ShellStop { run_id } => {
                            if let Some(shell) = &mut self.shell
                                && shell.run_id() == run_id
                            {
                                shell.set_stop_requested(true);
                            }
                        }
                        _ => {}
                    }
                }
                () = tokio::time::sleep_until(wake) => {
                    if Instant::now() >= deadline {
                        return ReconnectOutcome::Failed(last_error);
                    }
                    match client::reconnect_client(
                        &config,
                        &[dim_agent_types::SESSION_LAGGED_FEATURE],
                    )
                    .await
                    {
                        Ok(fresh) => {
                            self.client = fresh;
                            let restored = self
                                .restore_after_reconnect(
                                    &old_instance,
                                    &focus_before,
                                    was_running,
                                    was_interrupted,
                                )
                                .await;
                            match restored {
                                Ok(()) => return ReconnectOutcome::Restored,
                                Err(error) if client::is_reconnectable_error(&error) => {
                                    last_error = error;
                                }
                                Err(error) => return ReconnectOutcome::Failed(error),
                            }
                        }
                        Err(error) if client::is_reconnectable_error(&error) => {
                            if !client::is_endpoint_unavailable(&error) {
                                last_error = error;
                            }
                        }
                        Err(error) => return ReconnectOutcome::Failed(error),
                    }
                    delay = (delay * 2).min(client::RECONNECT_MAX_DELAY);
                    next_attempt = Instant::now() + delay;
                }
            }
        }
    }

    async fn restore_after_reconnect(
        &mut self,
        old_instance: &str,
        focus_before: &str,
        was_running: bool,
        was_interrupted: bool,
    ) -> crate::Result<()> {
        let same_instance = self.client.instance_id() == old_instance;
        self.opening_reads.clear();
        self.catalog_request = None;
        self.active_sessions_request = None;
        self.requeue_interrupted_reads();
        self.directory_request = None;
        self.context_request = None;
        self.output_request = None;
        self.shell_list_request = None;
        self.repository_request = None;
        self.account_read = None;
        self.account_expiration_request = None;
        self.compact_requests.clear();
        self.question_responses.clear();
        self.approval_details.clear();
        let had_pending_shell_stop = !self.shell_stops.is_empty();
        self.shell_stops.clear();
        if had_pending_shell_stop && let Some(shell) = &mut self.shell {
            shell.set_stop_requested(true);
        }
        self.mcp_attempt = None;
        self.login = None;
        self.methods.clear();
        let can_drain = self.options.endpoint.is_none()
            && self.options.server.is_none()
            && self.client.offers("daemon.shutdown.drain");
        let environments_supported = self.client.offers("session.create.envs");
        self.send(Update::DaemonCapabilities {
            can_drain,
            environments_supported,
        });
        if let Some(pending) = self.pending_switch.clone() {
            let _ = self.invalidate_projection();
            self.enter(
                pending.session_id.clone(),
                pending.model,
                pending.kind,
                String::new(),
                pending.register,
            )
            .await?;
            if pending.kind == SwitchKind::Resumed
                && let Some(preset) = self.options.permission
                && self.client.supports(&permission::PRESET_METHODS)
            {
                let branch = self.default_branch.clone();
                if let Err(error) =
                    permission::select(&mut self.client, &pending.session_id, &branch, preset).await
                {
                    self.send(Update::Notice(format!(
                        "The permission preset was not applied: {error}"
                    )));
                }
            }
            self.restore_shell_after_reconnect(same_instance).await?;
            while let Some(notice) = self.client.next_buffered() {
                if let Err(error) = self.message(notice).await
                    && client::is_reconnectable_error(&error)
                {
                    return Err(error);
                }
            }
            self.publish();
            self.send(Update::Reconnected {
                same_instance,
                interrupted: false,
            });
            return Ok(());
        }
        if self.session_id.is_empty() {
            if let Some(shell) = self.shell.take() {
                self.send(Update::ShellDone {
                    run_id: shell.run_id().to_owned(),
                    result: Err("App Server connection closed".into()),
                });
            }
            self.report_command_boundary().await;
            if self.client.offers("session.model.preview") {
                let _ = self
                    .preview_model(Instant::now() + STARTUP_PREVIEW_BUDGET)
                    .await;
            }
            self.read_skills().await;
            self.send(Update::Reconnected {
                same_instance,
                interrupted: false,
            });
            return Ok(());
        }
        let caught = self.reattach_after_reconnect(same_instance).await?;
        self.restore_shell_after_reconnect(same_instance).await?;
        self.register_ui().await?;
        self.startup_pending = false;
        self.read_skills().await;
        while let Some(notice) = self.client.next_buffered() {
            if let Err(error) = self.message(notice).await
                && client::is_reconnectable_error(&error)
            {
                return Err(error);
            }
        }
        self.context_stale = true;
        self.publish();
        self.send(Update::Reconnected {
            same_instance,
            interrupted: !same_instance
                && self.focus == focus_before
                && (was_interrupted
                    || caught.turn_interrupted
                    || (was_running && !caught.turn_completed)),
        });
        Ok(())
    }

    async fn restore_shell_after_reconnect(&mut self, same_instance: bool) -> crate::Result<()> {
        if self.shell.is_none() {
            return Ok(());
        }
        if !same_instance {
            if let Some(shell) = self.shell.take() {
                self.send(Update::ShellDone {
                    run_id: shell.run_id().to_owned(),
                    result: Err("App Server connection closed".into()),
                });
            }
            return Ok(());
        }
        if let Some(sequence) = self.shell.as_mut().and_then(ShellState::take_recorded) {
            let shell = self.shell.take().expect("shell");
            self.send(Update::ShellDone {
                run_id: shell.run_id().to_owned(),
                result: Ok(recorded_shell_result(sequence)),
            });
            return Ok(());
        }
        let still_running = if self.methods.contains("shell.list") {
            let run_id = self.shell.as_ref().expect("shell").run_id().to_owned();
            match self
                .client
                .typed::<ShellList>("shell.list", json!({"sessionId": self.session_id}))
                .await
            {
                Ok(list) => list.runs.iter().any(|run| run.run_id == run_id),
                Err(error) if client::is_reconnectable_error(&error) => return Err(error),
                Err(_) => false,
            }
        } else {
            false
        };
        if still_running {
            let shell = self
                .shell
                .take()
                .expect("shell")
                .into_detached(Instant::now() + SHELL_LIST_INTERVAL);
            let run_id = shell.run_id().to_owned();
            let retry_stop = shell.stop_requested();
            self.shell = Some(shell);
            if retry_stop {
                let params = json!({"sessionId": self.session_id, "runId": run_id});
                match self.client.send("shell.stop", params).await {
                    Ok(id) => self.shell_stops.push(id),
                    Err(error) => {
                        if client::is_reconnectable_error(&error) {
                            return Err(error);
                        }
                        self.send(Update::Notice(error.to_string()));
                    }
                }
            }
            return Ok(());
        }
        while let Some(notice) = self.client.next_buffered() {
            if let Err(error) = self.message(notice).await
                && client::is_reconnectable_error(&error)
            {
                return Err(error);
            }
        }
        if let Some(sequence) = self.shell.as_mut().and_then(ShellState::take_recorded) {
            let shell = self.shell.take().expect("shell");
            self.send(Update::ShellDone {
                run_id: shell.run_id().to_owned(),
                result: Ok(recorded_shell_result(sequence)),
            });
        } else if let Some(shell) = self.shell.take() {
            self.send(Update::ShellDone {
                run_id: shell.run_id().to_owned(),
                result: Err("App Server connection closed".into()),
            });
        }
        Ok(())
    }

    fn adopt_default(
        &mut self,
        branch: String,
        root_configuration: Option<Configuration>,
        attached_has_default: bool,
    ) {
        if let Some(configuration) = &root_configuration {
            self.line_configurations.insert(
                ROOT_BRANCH_ID.into(),
                LineConfiguration {
                    sequence: 0,
                    configuration: configuration.clone(),
                },
            );
        }
        let seeded_root = !attached_has_default || branch == ROOT_BRANCH_ID;
        if self.default_branch == branch {
            if seeded_root && let Some(configuration) = root_configuration {
                self.model = Some(configuration);
            }
            return;
        }
        self.default_branch = branch;
        self.moves += 1;
        self.reset_inherited();
        self.directory_request = None;
        self.last_usage = None;
        self.context_request = None;
        self.context_stale = true;
        if self.default_branch != ROOT_BRANCH_ID {
            self.line_configurations.remove(&self.default_branch);
        }
        self.model_through = 0;
        self.unreadable_line = None;
        self.opening_reads
            .retain(|(_, read)| !matches!(read, OpeningRead::Permissions { .. }));
        if seeded_root && let Some(configuration) = root_configuration {
            self.model = Some(configuration.clone());
            self.send(Update::Ready(configuration));
        } else {
            self.model = None;
            self.send(Update::NoModel);
        }
        if self.client.supports(&permission::PRESET_METHODS) {
            self.permissions_pending = true;
            self.send(Update::PermissionsUnknown);
        }
    }

    async fn adopt_default_model(&mut self) {
        let line = self.default_branch.clone();
        let mut adopted = self
            .line_configurations
            .get(&line)
            .map(|adopted| (adopted.sequence, Some(adopted.configuration.clone())));
        if adopted.is_none() && line != ROOT_BRANCH_ID {
            let through = self
                .task_history
                .get(&line)
                .and_then(|history| history.window.through)
                .into_iter()
                .chain(self.cursors.get(&line).copied())
                .max();
            adopted = self.line_configuration(&line, through).await;
        }
        if let Some((cutoff, configuration)) = adopted
            && line == self.default_branch
            && (self.model.is_none() || cutoff > self.model_through)
        {
            self.model_through = cutoff;
            if let Some(configuration) = configuration {
                self.model = Some(configuration.clone());
                self.line_configurations.insert(
                    line,
                    LineConfiguration {
                        sequence: cutoff,
                        configuration: configuration.clone(),
                    },
                );
                self.send(Update::Ready(configuration));
            }
        }
        if self.model.is_none() {
            self.send(Update::NoModel);
        }
    }

    async fn request_default_permissions(&mut self, report_error: bool) {
        if !self.client.supports(&permission::PRESET_METHODS) {
            return;
        }
        self.opening_reads
            .retain(|(_, read)| !matches!(read, OpeningRead::Permissions { .. }));
        let params = json!({"sessionId": self.session_id, "branchId": self.default_branch});
        match self.client.send("session.permission.get", params).await {
            Ok(id) => self.opening_reads.push((
                id,
                OpeningRead::Permissions {
                    line: self.default_branch.clone(),
                    generation: self.moves,
                },
            )),
            Err(error) if report_error => self.send(Update::Notice(format!("permission: {error}"))),
            Err(_) => {}
        }
    }

    async fn reattach_after_reconnect(&mut self, same_instance: bool) -> crate::Result<CatchUp> {
        if self.cursors.is_empty() {
            self.resync_session().await?;
            return Ok(CatchUp::default());
        }
        let session_id = self.session_id.clone();
        let mut params = json!({"sessionId": session_id});
        if self
            .client
            .supports(&["session.history.display", "session.history.detail"])
        {
            params["display"] = json!(true);
        }
        let attached: Attached = self.client.typed("session.attach", params).await?;
        self.projection.clear_approvals();
        for line in self.lines.values_mut() {
            line.projection.clear_approvals();
        }
        let configuration = attached.configuration();
        self.session_title = stored_title(attached.title.as_deref()).map(str::to_owned);
        self.title_revision = attached.title_revision;
        self.model_session = Some(session_id.clone());
        self.methods.clear();
        let offered = self.suggestion_offered().await;
        self.suggestion_methods = Some(offered);
        self.send(Update::SuggestionMethods(offered));
        self.report_command_boundary().await;
        self.read_session_envs().await;
        let mut directory = None;
        if self.client.supports(&["session.branches"]) {
            directory = Some(
                self.client
                    .typed("session.branches", json!({"sessionId": session_id}))
                    .await?,
            );
        }
        let next_default = next_default_branch(&attached, directory.as_ref());
        self.session_cwd = attached.cwd;
        let attached_has_default = attached.default_branch.is_some();
        self.adopt_default(next_default, configuration, attached_has_default);
        let mut chain = None;
        if let Some(directory) = directory {
            if self.default_branch != ROOT_BRANCH_ID {
                chain = Some(dim_client::window::ancestor_segments(
                    &directory,
                    &self.default_branch,
                ));
            }
            self.register_directory(directory);
        }
        if self.default_branch == ROOT_BRANCH_ID {
            self.reset_inherited();
        } else if let Some((segments, reaches_root)) = chain {
            if self.inherited.is_none() {
                self.reset_inherited();
            }
            if let Some(inherited) = &mut self.inherited {
                inherited.apply_chain(segments, reaches_root);
            }
        }
        let mut branches: Vec<String> = self.cursors.keys().cloned().collect();
        for branch in [
            Some(&self.focus),
            Some(&self.default_branch),
            self.side.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if !branches.iter().any(|existing| existing == branch) {
                branches.push(branch.clone());
            }
        }
        let mut summary = CatchUp::default();
        let mut caught_through = std::collections::BTreeMap::new();
        for branch in branches {
            let last_seq = self.cursors.get(&branch).copied().unwrap_or(0);
            if last_seq == 0 {
                self.discover_branch(&branch);
                continue;
            }
            let caught = match self.catch_up_branch(&session_id, &branch, last_seq).await {
                Ok(caught) => caught,
                Err(error) if client::is_reconnectable_error(&error) => return Err(error),
                Err(_) => {
                    self.resync_session().await?;
                    return Ok(CatchUp::default());
                }
            };
            summary.turn_completed |= caught.turn_completed;
            summary.turn_interrupted |= caught.turn_interrupted;
            caught_through.insert(branch.clone(), caught.through);
            self.refresh_branch_inventory(&session_id, &branch, caught.through, same_instance)
                .await?;
            if let Some(history) = self.task_history.get_mut(&branch)
                && history.window_complete
                && !history.done
            {
                history.advance_inventory_through(caught.through);
            }
            if !same_instance && branch == self.default_branch && attached.turn_id.is_none() {
                if let Some(history) = self.task_history.get_mut(&branch) {
                    history.running = Some(false);
                }
                if let Some(transcript) =
                    transcript_mut(&mut self.projection, &mut self.lines, &branch)
                {
                    transcript.set_running(false);
                }
            }
        }
        let followed = self.following_default && self.focus != self.default_branch;
        if followed {
            self.focus = self.default_branch.clone();
            self.side = self.side.take().filter(|side| side != &self.focus);
        }
        let mut reread = Vec::new();
        for line in std::iter::once(&self.focus).chain(self.side.as_ref()) {
            let complete = self.task_history.get(line).is_some_and(|history| {
                history.window_complete && (history.done || self.cursors.contains_key(line))
            });
            if (followed && line == &self.focus) || !complete {
                reread.push(line.clone());
            }
        }
        self.read_lines_from_start(&reread);
        for line in &reread {
            let through = caught_through.get(line).copied().or_else(|| {
                dim_client::wire::resume_cursor(
                    attached.default_branch.as_ref(),
                    attached.sequence,
                    line,
                )
                .filter(|_| line == &self.default_branch)
            });
            if let Some(through) = through
                && let Some(history) = self.task_history.get_mut(line)
            {
                history.window.through = Some(through);
            }
        }
        self.rearm_incomplete_branches();
        if self.model.is_none()
            && self.default_branch != ROOT_BRANCH_ID
            && (self.focus != self.default_branch
                || self
                    .task_history
                    .get(&self.default_branch)
                    .is_some_and(|history| history.window_complete))
        {
            self.adopt_default_model().await;
        }
        self.request_default_permissions(false).await;
        self.reset_loops();
        self.begin_inherited();
        self.changed();
        Ok(summary)
    }

    async fn catch_up_branch(
        &mut self,
        session_id: &str,
        branch: &str,
        start_after: u64,
    ) -> crate::Result<CatchUp> {
        let display = self
            .client
            .supports(&["session.history.display", "session.history.detail"]);
        let mut after = start_after;
        let mut fixed_through = None;
        let mut turn_completed = false;
        let mut turn_interrupted = false;
        loop {
            let mut params = json!({
                "sessionId": session_id,
                "branchId": branch,
                "after": after,
                "limit": 200,
            });
            if let Some(through) = fixed_through {
                params["through"] = json!(through);
            }
            let page: dim_client::wire::History = if display {
                self.client
                    .typed::<dim_client::wire::DisplayPage>("session.history.display", params)
                    .await?
                    .into()
            } else {
                self.client.typed("session.history", params).await?
            };
            let next = page.next(after, fixed_through)?;
            fixed_through = Some(page.through);
            for value in page.events {
                let event: Event = serde_json::from_value(value)?;
                if let EventContent::TurnEnd(data) = &event.content {
                    match data.outcome {
                        dim_agent_types::TurnOutcome::Completed { .. } => turn_completed = true,
                        dim_agent_types::TurnOutcome::Cancelled { .. }
                        | dim_agent_types::TurnOutcome::Failed { .. } => turn_interrupted = true,
                    }
                }
                self.replay(branch, event);
            }
            match next {
                Some(cursor) => after = cursor,
                None => {
                    return Ok(CatchUp {
                        through: page.through,
                        turn_completed,
                        turn_interrupted,
                    });
                }
            }
        }
    }

    async fn refresh_branch_inventory(
        &mut self,
        session_id: &str,
        branch: &str,
        through: u64,
        same_instance: bool,
    ) -> crate::Result<()> {
        self.projection.clear_inventory(branch);
        if let Some(line) = self.lines.get_mut(branch) {
            line.projection.clear_inventory(branch);
        }
        for &method in &inventory::METHODS {
            if !same_instance && method == "session.question.pending" {
                continue;
            }
            if !self.methods.contains(method) {
                continue;
            }
            if matches!(
                method,
                "session.exec.finished" | "session.collaboration.finished"
            ) {
                continue;
            }
            let mut cursor: Option<Value> = None;
            loop {
                let mut params = json!({"sessionId": session_id, "branchId": branch});
                if method == "session.input.pending" {
                    if !self
                        .client
                        .supports(&["session.input.pending.blockPresence"])
                    {
                        break;
                    }
                    params["includeBlockPresence"] = json!(true);
                }
                if method != "session.goal.get" {
                    params["through"] = json!(through);
                }
                if let Some(after) = &cursor {
                    params["after"] = after.clone();
                }
                let value = match self.client.rpc(method, params).await {
                    Ok(value) => value,
                    Err(error) if client::is_reconnectable_error(&error) => return Err(error),
                    Err(_) => break,
                };
                match self.apply_inventory(branch, through, method, value) {
                    Ok(Some(next)) => cursor = Some(next),
                    Ok(None) | Err(_) => break,
                }
            }
        }
        Ok(())
    }

    async fn resync_session(&mut self) -> crate::Result<()> {
        if self.session_id.is_empty() {
            return Ok(());
        }
        let session_id = self.session_id.clone();
        let mut params = json!({"sessionId": session_id});
        if self
            .client
            .supports(&["session.history.display", "session.history.detail"])
        {
            params["display"] = json!(true);
        }
        let attached: Attached = self.client.typed("session.attach", params).await?;
        self.discard_stale_session_notices(&session_id);
        if self.methods.is_empty() {
            let offered = self.suggestion_offered().await;
            self.suggestion_methods = Some(offered);
            self.send(Update::SuggestionMethods(offered));
        }
        let directory: Option<dim_client::wire::BranchDirectory> =
            if self.client.supports(&["session.branches"]) {
                Some(
                    self.client
                        .typed("session.branches", json!({"sessionId": session_id}))
                        .await?,
                )
            } else {
                None
            };
        self.apply_resync(attached, directory).await
    }

    async fn apply_resync(
        &mut self,
        attached: Attached,
        directory: Option<dim_client::wire::BranchDirectory>,
    ) -> crate::Result<()> {
        let focus = self.focus.clone();
        let side = self.side.clone();
        let configuration = attached.configuration();
        let attached_has_default = attached.default_branch.is_some();
        let next_default = next_default_branch(&attached, directory.as_ref());
        self.session_title = stored_title(attached.title.as_deref()).map(str::to_owned);
        self.title_revision = attached.title_revision;
        self.session_cwd = attached.cwd;
        self.model_session = Some(self.session_id.clone());
        self.projection = Projection::default();
        self.lines.clear();
        self.task_history.clear();
        self.task_history_queue.clear();
        self.task_history_request = None;
        self.cursors.clear();
        self.tool_origins.clear();
        self.line_configurations.clear();
        self.watch_task_output(None);
        self.unreadable_line = None;
        self.adopt_default(next_default, configuration, attached_has_default);
        if let Some(directory) = directory {
            self.register_directory(directory);
        }
        self.directory_request = None;
        let default_branch = self.default_branch.clone();
        self.discover_branch(&default_branch);
        self.focus = if !self.following_default
            && (focus == ROOT_BRANCH_ID || self.task_history.contains_key(&focus))
        {
            focus
        } else {
            if !self.following_default {
                self.focus_reset_revision += 1;
            }
            self.following_default = true;
            self.default_branch.clone()
        };
        self.side = side
            .filter(|side| side != &self.focus)
            .filter(|side| side == &self.default_branch || self.task_history.contains_key(side));
        self.reset_inherited();
        let visible: Vec<String> = std::iter::once(self.focus.clone())
            .chain(self.side.clone().filter(|side| side != &self.focus))
            .collect();
        self.read_lines_from_start(&visible);
        if let Some(cursor) = dim_client::wire::resume_cursor(
            attached.default_branch.as_ref(),
            attached.sequence,
            &self.focus,
        ) && let Some(history) = self.task_history.get_mut(&self.focus)
        {
            history.window.through = Some(cursor);
        }
        if self.permissions_pending
            && !self.opening_reads.iter().any(|(_, read)| {
                matches!(
                    read,
                    OpeningRead::Permissions { line, generation }
                        if line == &self.default_branch && *generation == self.moves
                )
            })
        {
            self.request_default_permissions(false).await;
        }
        self.reset_loops();
        self.poll_task_history().await?;
        self.changed();
        Ok(())
    }

    async fn save_isolation(&mut self, expected_revision: String, sandbox: bool, network: bool) {
        if self.isolation_preserved.is_none() {
            match self
                .client
                .typed::<serde_json::Value>(
                    "settings.read",
                    json!({"source": "execution", "scope": "user"}),
                )
                .await
            {
                Ok(value) => self.isolation_preserved = Some(execution_preserved(&value)),
                Err(error) => {
                    self.send(Update::Isolation(Err(error.to_string())));
                    return;
                }
            }
        }
        let document =
            isolation_update_document(sandbox, network, self.isolation_preserved.as_ref());
        let response = self
            .client
            .typed::<serde_json::Value>(
                "settings.update",
                json!({
                    "source": "execution",
                    "scope": "user",
                    "expectedRevision": expected_revision,
                    "document": document,
                }),
            )
            .await;
        let saved = response.is_ok();
        if let Ok(value) = &response {
            self.isolation_preserved = Some(execution_preserved(value));
        }
        let conflict = matches!(
            &response,
            Err(error) if client::app_error(error) == Some("settings_conflict")
        );
        if saved {
            self.report_sandbox_backend().await;
        }
        self.send(Update::Isolation(
            response
                .map_err(|error| error.to_string())
                .and_then(execution_snapshot),
        ));
        if conflict {
            self.read_isolation().await;
            self.report_sandbox_backend().await;
        }
    }

    async fn query_auto_review_models(
        &mut self,
        decision_only: bool,
    ) -> Vec<crate::model::session::AutoReviewModelOption> {
        if !self.client.supports(&["provider.models.query"]) {
            return Vec::new();
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct ModelRowWire {
            provider_id: String,
            provider_name: String,
            disabled: bool,
            model: ModelInfoWire,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct ModelInfoWire {
            id: String,
            name: String,
            #[serde(default)]
            unavailable_reason: Option<String>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct ModelPageWire {
            models: Vec<ModelRowWire>,
            #[serde(default)]
            next: Option<dim_agent_types::ModelId>,
        }
        let mut options = Vec::new();
        let mut after: Option<dim_agent_types::ModelId> = None;
        for _ in 0..4 {
            let mut params = if decision_only {
                json!({"decisionOnly": true, "limit": 128})
            } else {
                json!({"selectableOnly": true, "limit": 128})
            };
            if let Some(cursor) = &after {
                params["after"] = json!(cursor);
            }
            let Ok(page) = self
                .client
                .typed::<ModelPageWire>("provider.models.query", params)
                .await
            else {
                break;
            };
            for row in page.models {
                if row.disabled || (!decision_only && row.model.unavailable_reason.is_some()) {
                    continue;
                }
                let label = if row.model.name.trim().is_empty() {
                    row.model.id.clone()
                } else {
                    row.model.name
                };
                options.push(crate::model::session::AutoReviewModelOption {
                    id: dim_agent_types::ModelId {
                        provider_id: row.provider_id,
                        model_id: row.model.id,
                    },
                    label,
                    provider_name: row.provider_name,
                });
            }
            after = page.next;
            if after.is_none() {
                break;
            }
        }
        options
    }

    async fn read_auto_review(&mut self) {
        if !self.client.supports(&["settings.read", "settings.update"]) {
            self.send(Update::AutoReview(Err(
                "This daemon does not support auto-review settings".into(),
            )));
            return;
        }
        let response = self
            .client
            .typed::<serde_json::Value>(
                "settings.read",
                json!({"source": "approval-review", "scope": "user"}),
            )
            .await
            .map_err(|error| error.to_string());
        let parsed = response.and_then(|value| {
            let revision = value["revision"]
                .as_str()
                .ok_or_else(|| "Invalid auto-review settings reply".to_owned())?
                .to_owned();
            let config = parse_auto_review_document(value["document"].clone())?;
            Ok((revision, config))
        });
        match parsed {
            Ok((revision, config)) => {
                let models = self.query_auto_review_models(false).await;
                let decision_models = self.query_auto_review_models(true).await;
                self.send(Update::AutoReview(Ok(
                    crate::model::session::AutoReviewSnapshot {
                        revision,
                        model: config.model,
                        decision_model: config.decision_model,
                        models,
                        decision_models,
                    },
                )));
            }
            Err(error) => self.send(Update::AutoReview(Err(error))),
        }
    }

    async fn save_auto_review(
        &mut self,
        expected_revision: String,
        model: Option<dim_agent_types::ModelId>,
        decision_model: Option<dim_agent_types::ModelId>,
    ) {
        let mut document = serde_json::Map::new();
        if let Some(model) = model {
            document.insert("model".into(), json!(model));
        }
        if let Some(decision_model) = decision_model {
            document.insert("decisionModel".into(), json!(decision_model));
        }
        let response = self
            .client
            .typed::<serde_json::Value>(
                "settings.update",
                json!({
                    "source": "approval-review",
                    "scope": "user",
                    "expectedRevision": expected_revision,
                    "document": document,
                }),
            )
            .await
            .map_err(|error| error.to_string());
        match response {
            Ok(value) => {
                let parsed = (|| -> Result<_, String> {
                    let revision = value["revision"]
                        .as_str()
                        .ok_or_else(|| "Invalid auto-review settings reply".to_owned())?
                        .to_owned();
                    let config = parse_auto_review_document(value["document"].clone())?;
                    Ok((revision, config))
                })();
                match parsed {
                    Ok((revision, config)) => {
                        let models = self.query_auto_review_models(false).await;
                        let decision_models = self.query_auto_review_models(true).await;
                        self.send(Update::AutoReview(Ok(
                            crate::model::session::AutoReviewSnapshot {
                                revision,
                                model: config.model,
                                decision_model: config.decision_model,
                                models,
                                decision_models,
                            },
                        )));
                    }
                    Err(error) => self.send(Update::AutoReview(Err(error))),
                }
            }
            Err(error) => self.send(Update::AutoReview(Err(error))),
        }
    }

    async fn suggestion_offered(&mut self) -> bool {
        if !self.client.offers("session.methods") {
            return false;
        }
        match self
            .client
            .typed::<dim_client::wire::MethodTable>(
                "session.methods",
                json!({"sessionId": self.session_id}),
            )
            .await
        {
            Ok(table) => {
                self.methods = table.methods.into_iter().map(|decl| decl.name).collect();
                self.methods.contains("session.suggestion.request")
            }
            Err(_) => false,
        }
    }

    async fn list(&mut self) -> crate::Result<Vec<SessionSummary>> {
        self.client.typed("session.summaries", json!({})).await
    }

    async fn model_of(&mut self, session_id: &str) -> crate::Result<ModelId> {
        let sessions = self.list().await?;
        sessions
            .into_iter()
            .find(|session| session.session_id == session_id)
            .map(|session| session.model)
            .ok_or_else(|| format!("Session {session_id} is absent from the catalog").into())
    }

    async fn submit(&mut self, text: String, mode: &str) {
        let params = json!({
            "sessionId": self.session_id,
            "branchId": self.focus,
            "submissionId": uuid::Uuid::new_v4().to_string(),
            "text": text,
            "mode": mode,
        });
        let result = self.client.rpc("session.submit", params).await;
        self.report_value_warnings(&result);
        self.report_failure(result);
    }

    fn report_warnings(&mut self, warnings: &[dim_agent_types::SubmitWarning]) {
        for warning in warnings {
            self.report(warning.message.clone(), true);
        }
    }

    fn report_value_warnings(&mut self, result: &crate::Result<serde_json::Value>) {
        if let Ok(reply) = result {
            self.report_warnings(&crate::wire::warnings(reply));
        }
    }

    async fn submit_draft(&mut self, mut parts: Vec<DraftPart>, mode: &str) {
        if let Err(error) = prepare_draft(
            &mut self.client,
            &self.session_id,
            &mut parts,
            self.options.endpoint.is_some(),
            self.methods.contains("session.sources"),
        )
        .await
        {
            self.send(Update::DraftNotSent {
                parts,
                message: format!("{error}; not sent"),
            });
            return;
        }
        let key = SubmissionKey::new(&self.session_id, &self.focus);
        match self.send_prepared(&key, &parts, mode).await {
            Delivery::Accepted => {}
            Delivery::Refused(message) => self.send(Update::DraftNotSent { parts, message }),
            Delivery::Unconfirmed(message) => self.report(message, true),
        }
    }

    async fn send_prepared(
        &mut self,
        key: &SubmissionKey,
        parts: &[DraftPart],
        mode: &str,
    ) -> Delivery {
        let params = match key.params(&prepared_user(parts), mode) {
            Ok(params) => params,
            Err(error) => return Delivery::Refused(error.to_string()),
        };
        match self
            .client
            .typed::<crate::wire::SubmissionReceipt>("session.submit", params)
            .await
        {
            Ok(reply) => {
                self.report_warnings(&reply.warnings);
                Delivery::Accepted
            }
            Err(error) if refused(error.as_ref()) => Delivery::Refused(error.to_string()),
            Err(error) => Delivery::Unconfirmed(error.to_string()),
        }
    }

    async fn deliver_draft(&mut self, draft: &PreparedDraft, reconcile: bool) -> Delivery {
        let key = &draft.key;
        if self.session_id != key.session_id || self.focus != key.branch_id {
            let message = "The centre moved before the command ran; the draft was kept".to_owned();
            return if reconcile {
                Delivery::Unconfirmed(message)
            } else {
                Delivery::Refused(message)
            };
        }
        if reconcile {
            match key.accepted(&mut self.client).await {
                Ok(true) => return Delivery::Accepted,
                Ok(false) => {}
                Err(error) => return Delivery::Unconfirmed(error.to_string()),
            }
        }
        if self
            .task_history
            .get(&self.focus)
            .is_some_and(|h| h.error.is_some())
        {
            return Delivery::Refused(
                "Conversation state could not be read; retry the read before submitting".into(),
            );
        }
        self.send_prepared(key, &draft.parts, draft.mode.as_str())
            .await
    }

    fn typed_command(&mut self, command: Command) -> Option<Command> {
        const KEPT: &str = "The centre moved before the command ran; the draft was kept";
        let (origin, line, draft, cancelled) = match &command {
            Command::Submit {
                text,
                line,
                session,
                ..
            } => (
                session,
                Some(line),
                Some(vec![DraftPart::Text(text.clone())]),
                KEPT,
            ),
            Command::SubmitDraft {
                parts,
                line,
                session,
                ..
            } => (session, Some(line), Some(parts.clone()), KEPT),
            Command::Goal {
                line,
                session,
                draft,
                ..
            } => (
                session,
                Some(line),
                Some(vec![DraftPart::Text(draft.clone())]),
                KEPT,
            ),
            Command::Loop {
                line,
                session,
                draft,
                ..
            } => (
                session,
                Some(line),
                Some(vec![DraftPart::Text(draft.clone())]),
                KEPT,
            ),
            Command::Configure {
                text,
                line,
                session,
            } => (
                session,
                Some(line),
                Some(vec![DraftPart::Text(text.clone())]),
                KEPT,
            ),
            Command::Compact { line, session } => (
                session,
                Some(line),
                None,
                "The centre moved before /compact ran; nothing was compacted",
            ),
            Command::Usage { line, session } => (
                session,
                Some(line),
                None,
                "The centre moved before /usage ran; no report was printed",
            ),
            Command::Copy { line, session } => (
                session,
                Some(line),
                None,
                "The centre moved before /copy ran; nothing was copied",
            ),
            Command::Earlier { line, session, .. } => (
                session,
                Some(line),
                None,
                "The centre moved before /earlier ran; nothing was loaded",
            ),
            Command::SetPermission { session, line, .. } => (
                session,
                Some(line),
                None,
                "The session or line moved before the permission change ran; nothing was changed",
            ),
            Command::SetToolMode { session, .. } => (
                session,
                None,
                None,
                "The session moved before the tool mode change ran; nothing was changed",
            ),
            Command::Stop { session, .. } => (
                session,
                None,
                None,
                "The session moved before the stop ran; nothing was stopped",
            ),
            Command::SubmitNow { session, .. } => {
                (session, None, None, "The session moved before the send ran")
            }
            Command::ShellRun { line, session, .. } => (
                session,
                Some(line),
                None,
                "The centre moved before the shell command ran; nothing was run",
            ),
            _ => return Some(command),
        };
        let now = match &command {
            Command::Usage { .. } | Command::SetPermission { .. } => &self.default_branch,
            _ => &self.focus,
        };
        if self.typed_at(origin) && line.is_none_or(|line| line.is_empty() || line == now) {
            return Some(command);
        }
        match &command {
            Command::SubmitDraft {
                parts,
                mode,
                preparation: Some(_),
                session: Origin::Session(session),
                line,
            } => {
                self.send(Update::RemoteDraftPrepared {
                    session: session.clone(),
                    line: line.clone(),
                    mode: *mode,
                    parts: parts.clone(),
                    error: Some(cancelled.into()),
                });
            }
            Command::SubmitNow { .. } => self.send(Update::Stopped {
                error: Some(cancelled.into()),
            }),
            Command::ShellRun { run_id, .. } => self.send(Update::ShellDone {
                run_id: run_id.clone(),
                result: Err(cancelled.into()),
            }),
            _ => match draft {
                Some(parts) => self.send(Update::DraftNotSent {
                    parts,
                    message: cancelled.into(),
                }),
                None => self.send(Update::Notice(cancelled.into())),
            },
        };
        None
    }

    fn typed_at(&self, origin: &Origin) -> bool {
        match origin {
            Origin::Home => self.session_id.is_empty(),
            Origin::Session(session) => session == &self.session_id,
        }
    }

    async fn command(&mut self, command: Command) -> crate::Result<()> {
        match command {
            Command::Submit { text, mode, .. } => self.submit(text, mode.as_str()).await,
            Command::DeliverDraft { draft, reconcile } => {
                let result = self.deliver_draft(&draft, reconcile).await;
                self.send(Update::DraftDelivery {
                    id: draft.key.submission_id.clone(),
                    result,
                });
            }
            Command::SubmitDraft { parts, mode, .. } => {
                self.submit_draft(parts, mode.as_str()).await
            }
            Command::FocusLine(line) => self.focus_line(line).await,
            Command::CloseSide => {
                self.side = None;
                self.publish();
            }
            Command::SetDefaultLine {
                session_id,
                projection_id,
                branch_id,
            } => {
                self.set_default_line(session_id, projection_id, branch_id)
                    .await;
            }
            Command::EndLine {
                session_id,
                projection_id,
                branch_id,
            } => {
                if branch_id == ROOT_BRANCH_ID {
                    self.send(Update::Notice(
                        "main is the session itself; a line ends, main does not".into(),
                    ));
                } else if !self.attached(&session_id, projection_id) {
                    self.send(Update::Notice(
                        "Session attachment changed; reopen the lines before ending one".into(),
                    ));
                } else {
                    let result = self
                        .client
                        .rpc(
                            "session.branch_end",
                            json!({"sessionId": self.session_id, "branchId": branch_id}),
                        )
                        .await;
                    self.report_failure(result);
                }
            }
            Command::OpenLine {
                session_id,
                projection_id,
                parent,
                at,
                prompt,
                title,
            } => {
                #[derive(Serialize)]
                #[serde(rename_all = "camelCase")]
                struct BranchCreateParams<'a> {
                    session_id: &'a str,
                    parent_branch_id: &'a str,
                    at: u64,
                    prompt: &'a str,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    title: Option<&'a str>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    creation_key: Option<String>,
                }
                #[derive(Deserialize)]
                struct Opened {
                    branch: OpenedBranch,
                    #[serde(default)]
                    warnings: Vec<dim_agent_types::SubmitWarning>,
                }
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct OpenedBranch {
                    branch_id: String,
                    #[serde(default)]
                    parent_branch_id: Option<String>,
                    #[serde(default)]
                    branch_point: Option<u64>,
                    #[serde(default)]
                    title: Option<String>,
                }
                if !self.attached(&session_id, projection_id) {
                    self.send(Update::Notice(
                        "Session attachment changed; pick the message again".into(),
                    ));
                    return Ok(());
                }
                let title = title.as_deref().filter(|_| {
                    self.client
                        .offers(crate::model::session::BRANCH_CREATE_TITLE_FEATURE)
                });
                let creation_key = self
                    .client
                    .offers(crate::model::session::BRANCH_CREATE_KEY_FEATURE)
                    .then(|| uuid::Uuid::new_v4().to_string());
                let params = serde_json::to_value(BranchCreateParams {
                    session_id: &self.session_id,
                    parent_branch_id: &parent,
                    at,
                    prompt: &prompt,
                    title,
                    creation_key,
                })?;
                let opened = self
                    .client
                    .typed::<Opened>("session.branch_create", params)
                    .await;
                if let Ok(opened) = &opened {
                    self.report_warnings(&opened.warnings);
                    let purpose = prompt.lines().next().unwrap_or_default().trim().to_owned();
                    let reply_title = opened
                        .branch
                        .title
                        .as_deref()
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .map(str::to_owned);
                    let entry = dim_client::wire::BranchEntry {
                        title: reply_title.or_else(|| title.map(str::to_owned)),
                        purpose: (!purpose.is_empty()).then_some(purpose),
                        cut_messages: None,
                        end: None,
                        branch_id: opened.branch.branch_id.clone(),
                        parent_branch_id: opened
                            .branch
                            .parent_branch_id
                            .clone()
                            .or_else(|| Some(parent.clone())),
                        branch_point: opened.branch.branch_point.or(Some(at)),
                        state: "open".into(),
                        head: 0,
                    };
                    self.projection.directory(&entry);
                    if let Some(directory) = &mut self.directory {
                        directory.branches.push(entry);
                    }
                    self.discover_branch(&opened.branch.branch_id);
                    self.line_projection(&opened.branch.branch_id);
                    self.side = Some(opened.branch.branch_id.clone());
                    self.publish();
                }
                if let Err(error) = opened
                    && !self.reportable(
                        crate::report::Captured::observed(
                            crate::report::Operation::BranchCreate,
                            dim_client::app_error(&error),
                            error.to_string(),
                        ),
                        true,
                    )
                {
                    self.send(Update::Notice(error.to_string()));
                }
            }
            Command::Fork {
                session_id,
                projection_id,
                at,
            } => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct Forked {
                    session_id: String,
                }
                if !self.attached(&session_id, projection_id) {
                    self.send(Update::Notice(
                        "Session attachment changed; pick the message again".into(),
                    ));
                    self.send(Update::ForkFailed);
                    return Ok(());
                }
                let forked = self
                    .client
                    .typed::<Forked>(
                        "session.fork",
                        json!({"sessionId": self.session_id, "at": at}),
                    )
                    .await;
                match forked {
                    Ok(forked) => {
                        self.attach(forked.session_id, SwitchKind::Forked, true)
                            .await?
                    }
                    Err(error) => {
                        if !self.reportable(
                            crate::report::Captured::observed(
                                crate::report::Operation::SessionFork,
                                dim_client::app_error(&error),
                                error.to_string(),
                            ),
                            true,
                        ) {
                            self.send(Update::Notice(error.to_string()));
                        }
                        self.send(Update::ForkFailed);
                    }
                }
            }
            Command::Stop { line, .. } => {
                let params = json!({
                    "sessionId": self.session_id,
                    "branchId": line,
                    "reason": crate::model::view::INTERRUPT_REASON,
                });
                let result = self.client.rpc("session.stop", params).await;
                self.report_failure(result);
            }
            Command::SubmitNow { line, .. } => {
                let params = json!({
                    "sessionId": self.session_id,
                    "branchId": line,
                    "reason": crate::model::view::INTERRUPT_REASON,
                });
                let error = self
                    .client
                    .rpc("session.stop", params)
                    .await
                    .err()
                    .map(|error| error.to_string());
                self.send(Update::Stopped { error });
            }
            Command::RetryApproval {
                request_id,
                branch_id,
            } => {
                self.read_member_approval(&branch_id, &request_id, false)
                    .await?;
            }
            Command::Approval {
                request_id,
                branch_id,
                allow,
                remember,
                grant,
            } => {
                let matching_approval = self.projection.approvals().into_iter().find(|approval| {
                    approval.request_id == request_id && approval.branch_id == branch_id
                });
                let is_member = matching_approval.as_ref().is_some_and(|approval| {
                    approval.tool_name == dim_agent_types::MEMBER_APPROVAL_ALLOW
                });
                if allow && is_member {
                    self.read_member_approval(&branch_id, &request_id, true)
                        .await?;
                    return Ok(());
                }
                let is_resource_request = matching_approval.as_ref().is_some_and(|approval| {
                    approval.tool_name
                        == dim_agent_capabilities::workspace_tools::REQUEST_RESOURCE_ACCESS_TOOL
                });
                let mut grant_scope: Option<&'static str> = None;
                if allow && let Some(grant) = grant {
                    let allowed = if is_resource_request {
                        true
                    } else {
                        let envs_supported = self.client.offers("session.create.envs")
                            || self
                                .methods
                                .iter()
                                .any(|method| method == "session.env.get");
                        matching_approval.as_ref().is_some_and(|approval| {
                            crate::is_verified_local_approval(
                                approval.env.as_deref(),
                                envs_supported,
                            )
                        })
                    };
                    if allowed {
                        grant_scope = Some(match grant.scope {
                            crate::model::session::GrantScope::Session => "session",
                            crate::model::session::GrantScope::Workspace => "workspace",
                        });
                    } else {
                        self.send(Update::Toast(
                            "Session file grants apply only to local environment approvals.".into(),
                        ));
                    }
                }
                if allow && remember {
                    let rule = self
                        .projection
                        .approval_always(&branch_id, &request_id)
                        .as_deref()
                        .and_then(|command| permission::proposed(command, ""));
                    let notice = match rule {
                        Some(rule) => {
                            match permission::add_rule(&mut self.client, rule.clone()).await {
                                Ok(permission::Added::Added(_)) => {
                                    format!("Rule saved: {}", permission::describe(&rule))
                                }
                                Ok(permission::Added::Present) => {
                                    format!("Rule already present: {}", permission::describe(&rule))
                                }
                                Err(error) => format!("Rule not saved ({error}); allowed once"),
                            }
                        }
                        None => "No matching rule for this call; allowed once".to_owned(),
                    };
                    self.send(Update::Notice(notice));
                }
                let decision = if allow {
                    ApprovalDecision::Allow
                } else {
                    ApprovalDecision::Deny
                };
                let mut params = json!({
                    "sessionId": self.session_id,
                    "branchId": branch_id,
                    "requestId": request_id,
                    "decision": decision,
                });
                if let Some(scope) = grant_scope {
                    params["grantScope"] = json!(scope);
                }
                let result = self.client.rpc("approval.respond", params).await;
                if self.report_failure(result) {
                    self.projection.remove_approval(&branch_id, &request_id);
                    self.changed();
                }
            }
            Command::NewSession => {
                self.home().await;
                self.send(Update::NewSessionDone);
            }
            Command::DeleteSession { session_id, name } => {
                let outcome = self.delete_session(&session_id).await;
                let shown = session_id == self.session_id;
                if shown && outcome.ends_session() {
                    self.home().await;
                }
                self.send(Update::Deleted(DeleteReply {
                    session_id,
                    name,
                    outcome,
                }));
            }
            Command::Resume(session_id) => {
                self.attach(session_id.clone(), SwitchKind::Resumed, true)
                    .await?;
                if let Some(preset) = self.options.permission
                    && self.client.supports(&permission::PRESET_METHODS)
                {
                    let branch = self.default_branch.clone();
                    if let Err(error) =
                        permission::select(&mut self.client, &session_id, &branch, preset).await
                    {
                        self.send(Update::Notice(format!(
                            "The permission preset was not applied: {error}"
                        )));
                    }
                }
            }
            Command::ListSessions {
                id,
                query,
                cursor,
                show_acp,
                scope,
            } => {
                self.cancel_catalog().await?;
                let paged = self.client.offers("session.catalog");
                let (method, params) = if paged {
                    let mut params = json!({"limit":50,"query":query,"withPreview":true});
                    if show_acp && self.client.offers("session.catalog.origins") {
                        params["withAcpSessions"] = json!(true);
                        if self.client.offers("session.catalog.acpHistory") {
                            params["withAcpHistory"] = json!(true);
                        }
                    }
                    if let Some(cwd) = self.scope_cwd(&scope) {
                        params["cwd"] = cwd;
                    }
                    if let Some(cursor) = cursor {
                        params["cursor"] = cursor.into();
                    }
                    ("session.catalog", params)
                } else {
                    ("session.summaries", json!({}))
                };
                match self.client.send(method, params).await {
                    Ok(request) => {
                        self.catalog_request = Some((request, id, paged, scope, show_acp))
                    }
                    Err(error) => self.send(Update::Sessions {
                        id,
                        paged,
                        result: Err(error.to_string()),
                    }),
                }
            }
            Command::FindRepository { picker } => {
                let usable = self.client.offers("session.catalog.workspaces")
                    || !self.client.offers("session.catalog");
                if usable {
                    let cwd = self.options.workspace().as_str().to_owned();
                    if self.client.offers(native_files::WORKTREES) {
                        let params = serde_json::to_value(native_files::Worktrees { cwd })?;
                        self.repository_request = self
                            .client
                            .send(native_files::WORKTREES, params)
                            .await
                            .ok()
                            .map(|id| (id, picker));
                    } else if self.options.endpoint.is_none() {
                        let updates = self.updates.clone();
                        tokio::spawn(async move {
                            let workspaces = repository_workspaces(&cwd).await;
                            if !workspaces.is_empty() {
                                let _ = updates
                                    .send(Update::RepositoryWorkspaces { picker, workspaces });
                            }
                        });
                    }
                }
            }
            Command::ListActiveSessions { id } => {
                if !self.client.offers("session.active") {
                    self.active_sessions_request = None;
                    self.send(Update::ActiveSessions {
                        id,
                        result: Err(crate::model::session::ActiveSessionsError::Unsupported),
                    });
                } else {
                    #[derive(Serialize)]
                    struct Empty {}
                    match self
                        .client
                        .send("session.active", serde_json::to_value(Empty {})?)
                        .await
                    {
                        Ok(request) => self.active_sessions_request = Some((request, id)),
                        Err(error) => self.send(Update::ActiveSessions {
                            id,
                            result: Err(crate::model::session::ActiveSessionsError::Failed(
                                error.to_string(),
                            )),
                        }),
                    }
                }
            }
            Command::CloseSessions => {
                self.repository_request = None;
                self.active_sessions_request = None;
                self.cancel_catalog().await?;
            }
            Command::Usage { line, .. } => {
                self.request_context(true, &line).await;
                if self
                    .model
                    .as_ref()
                    .is_some_and(|model| model.provider_id == DIM_OAUTH_ID)
                {
                    let usage = self.account_usage(DIM_OAUTH_ID).await;
                    self.send(Update::UsageReport(usage));
                }
            }
            Command::Compact { line, .. } => self.compact(&line).await,
            Command::Report(request) => self.report_request(request).await,
            Command::Copy { .. } => {
                let text = match self.last_assistant_message().await {
                    Ok(Some(text)) => text,
                    Ok(None) => {
                        self.send(Update::Notice("No assistant message to copy.".into()));
                        return Ok(());
                    }
                    Err(error) => {
                        self.report(error.to_string(), true);
                        return Ok(());
                    }
                };
                if let Some(writer) = crate::clipboard::native_writer() {
                    let written = tokio::task::spawn_blocking(move || {
                        crate::clipboard::write_native(writer, &text)
                    })
                    .await;
                    let notice = if written.is_ok_and(|result| result.is_ok()) {
                        "Copied the last assistant message as Markdown."
                    } else {
                        "Could not copy: clipboard unavailable."
                    };
                    self.send(Update::Notice(notice.into()));
                } else {
                    self.send(Update::CopyToTerminal(text));
                }
            }
            Command::Export(format) => {
                let extension = match format {
                    crate::export::Format::Markdown => "md",
                    crate::export::Format::Json => "json",
                };
                let directory = match std::env::current_dir() {
                    Ok(directory) => directory,
                    Err(error) => {
                        self.report(error.to_string(), true);
                        return Ok(());
                    }
                };
                let path = directory.join(format!("session-{}.{extension}", uuid::Uuid::new_v4()));
                match crate::export::write(&mut self.client, &self.session_id, format, Some(&path))
                    .await
                {
                    Ok(()) => self.send(Update::Exported { format, path }),
                    Err(error) => self.report(error.to_string(), true),
                }
            }
            Command::Rename(title) => self.rename(title).await,
            Command::Earlier {
                line, report_start, ..
            } => {
                self.earlier(&line, report_start);
                if self.earlier_view() == Earlier::Reading {
                    self.publish();
                }
            }
            Command::Goal { request, .. } => self.goal(request).await,
            Command::Loop { request, .. } => self.loop_command(request).await,
            Command::CheckUpdate if self.options.endpoint.is_some() => {
                self.send(Update::UpgradeChecked(Err(crate::sharing::unavailable(
                    "/update",
                ))));
            }
            Command::CheckUpdate => {
                let updates = self.updates.clone();
                let managed = self.options.server.is_none()
                    && (self.client.offers("daemon.shutdown.drain")
                        || self.client.offers("daemon.shutdown.ifIdle"));
                tokio::spawn(async move {
                    let mut checked = update::check(env!("CARGO_PKG_VERSION")).await;
                    if let Ok(Some(offer)) = &mut checked {
                        offer.direct &= managed;
                    }
                    let _ = updates.send(Update::UpgradeChecked(checked));
                });
            }
            Command::ToggleWeb if self.options.endpoint.is_some() => {
                self.report(crate::sharing::unavailable("/web"), true);
            }
            Command::ToggleWeb => {
                let result: crate::Result<WebToggled> =
                    self.client.typed("web.toggle", json!({})).await;
                match result {
                    Ok(mut state) => {
                        let url = state.url.take().map(|url| self.web_url(&url));
                        let browser = state.enabled
                            && state.open
                            && url.as_deref().is_some_and(crate::browser::open);
                        state.url = url.map(|mut url| {
                            if browser && let Some(fragment) = url.find('#') {
                                url.truncate(fragment);
                            }
                            url
                        });
                        self.send(Update::Web {
                            enabled: state.enabled,
                            open: state.open,
                            url: state.url,
                        });
                    }
                    Err(error) => {
                        let executable = crate::update::launch_exe().unwrap_or_default();
                        self.send(Update::Notice(
                            match client::web_hint(&error, &executable, &self.options.home) {
                                Some((problem, fix)) => format!("{problem}. {fix}."),
                                None => format!("Web: {error}"),
                            },
                        ));
                    }
                }
            }
            Command::ListModels => {
                self.send_models(String::new(), None, 1).await;
                self.read_model_policy(false).await;
            }
            Command::QueryModels { query, after } => {
                self.send_models(query, after, 1).await;
            }
            Command::ReadToolMode => self.read_tool_mode().await,
            Command::ListEnvironments => {
                let session = self.fetch_session_envs().await;
                let available = self.fetch_available_envs().await;
                self.send(Update::EnvironmentsPanel { session, available });
            }
            Command::EnvSetDefault { target } => {
                if self.session_id.is_empty() {
                    self.send(Update::Notice(
                        "Start or resume a session before switching its default environment".into(),
                    ));
                } else if !self.methods.contains("session.env.set_default") {
                    self.send(Update::Notice(
                        "This session does not support switching execution environments".into(),
                    ));
                } else {
                    let params = serde_json::to_value(SessionEnvTargetRequest {
                        session_id: &self.session_id,
                        target: &target,
                    })
                    .expect("env request serializes");
                    match self
                        .client
                        .typed::<SessionEnvsWire>("session.env.set_default", params)
                        .await
                    {
                        Ok(reply) => {
                            let session: crate::model::session::SessionEnvs = reply.into();
                            self.send(Update::SessionEnvironments(Some(session.clone())));
                            let available = self.fetch_available_envs().await;
                            self.send(Update::EnvironmentsPanel {
                                session: Some(session),
                                available,
                            });
                        }
                        Err(error) => {
                            self.send(Update::Notice(format!("env: {error}")));
                        }
                    }
                }
            }
            Command::EnvAttach {
                target,
                make_default,
            } => {
                if self.session_id.is_empty() {
                    self.send(Update::Notice(
                        "Start or resume a session before attaching an environment".into(),
                    ));
                } else if !self.methods.contains("session.env.attach") {
                    self.send(Update::Notice(
                        "This session does not support attaching execution environments".into(),
                    ));
                } else {
                    let params = serde_json::to_value(SessionEnvAttachRequest {
                        session_id: &self.session_id,
                        target: Some(&target),
                        cwd: None,
                        make_default,
                        owner: false,
                        provision: None,
                    })
                    .expect("env attach request serializes");
                    match self
                        .client
                        .typed::<SessionEnvsWire>("session.env.attach", params)
                        .await
                    {
                        Ok(reply) => {
                            let session: crate::model::session::SessionEnvs = reply.into();
                            self.send(Update::SessionEnvironments(Some(session.clone())));
                            let available = self.fetch_available_envs().await;
                            self.send(Update::EnvironmentsPanel {
                                session: Some(session),
                                available,
                            });
                        }
                        Err(error) => {
                            self.send(Update::Notice(format!("env: {error}")));
                        }
                    }
                }
            }
            Command::EnvConnectE2b { make_default } => {
                if self.session_id.is_empty() {
                    self.send(Update::Notice(
                        "Start or resume a session before creating an E2B sandbox".into(),
                    ));
                } else if !self.methods.contains("session.env.attach") {
                    self.send(Update::Notice(
                        "This session does not support attaching execution environments".into(),
                    ));
                } else if !self.client.offers("session.env.provision.e2b") {
                    self.send(Update::Notice(
                        "This daemon does not support server-side E2B session provisioning; upgrade the daemon".into(),
                    ));
                } else {
                    let attach_params = serde_json::to_value(SessionEnvAttachRequest {
                        session_id: &self.session_id,
                        target: None,
                        cwd: None,
                        make_default,
                        owner: true,
                        provision: Some("e2b"),
                    })
                    .expect("env attach request serializes");
                    match self
                        .client
                        .typed::<SessionEnvsWire>("session.env.attach", attach_params)
                        .await
                    {
                        Ok(reply) => {
                            let session: crate::model::session::SessionEnvs = reply.into();
                            self.send(Update::SessionEnvironments(Some(session.clone())));
                            let available = self.fetch_available_envs().await;
                            self.send(Update::EnvironmentsPanel {
                                session: Some(session),
                                available,
                            });
                        }
                        Err(error) => {
                            self.send(Update::Notice(format!("env: {error}")));
                            let session = self.fetch_session_envs().await;
                            let available = self.fetch_available_envs().await;
                            self.send(Update::EnvironmentsPanel { session, available });
                        }
                    }
                }
            }
            Command::EnvDetach { target } => {
                if self.session_id.is_empty() {
                    self.send(Update::Notice(
                        "No active session to detach an environment from".into(),
                    ));
                } else if !self.methods.contains("session.env.detach") {
                    self.send(Update::Notice(
                        "This session does not support detaching execution environments".into(),
                    ));
                } else {
                    let params = serde_json::to_value(SessionEnvTargetRequest {
                        session_id: &self.session_id,
                        target: &target,
                    })
                    .expect("env detach request serializes");
                    match self
                        .client
                        .typed::<SessionEnvsWire>("session.env.detach", params)
                        .await
                    {
                        Ok(reply) => {
                            let session: crate::model::session::SessionEnvs = reply.into();
                            self.send(Update::SessionEnvironments(Some(session.clone())));
                            let available = self.fetch_available_envs().await;
                            self.send(Update::EnvironmentsPanel {
                                session: Some(session),
                                available,
                            });
                        }
                        Err(error) => {
                            self.send(Update::Notice(format!("env: {error}")));
                        }
                    }
                }
            }
            Command::SetToolMode { mode, .. } => {
                if self.session_id.is_empty() {
                    match configure::save_tool_mode(&self.options.home, &mode) {
                        None => {
                            let available = self.tool_modes();
                            self.send(Update::ToolMode {
                                effective: mode.clone(),
                                mode,
                                available,
                                saved: false,
                            });
                        }
                        Some(error) => {
                            self.send(Update::Notice(format!("Tool mode not saved: {error}")));
                        }
                    }
                } else if self.client.supports(&["session.tool_mode"]) {
                    let params = json!({"sessionId": self.session_id, "mode": mode});
                    match self
                        .client
                        .typed::<ToolModeState>("session.tool_mode.update", params)
                        .await
                    {
                        Ok(state) => self.send(Update::ToolMode {
                            mode: state.mode,
                            effective: state.effective,
                            available: self.tool_modes(),
                            saved: true,
                        }),
                        Err(error) => {
                            self.send(Update::Notice(format!("tool mode: {error}")));
                            self.read_tool_mode().await;
                        }
                    }
                }
            }
            Command::ReadIsolation => {
                if self.client.supports(&["settings.read", "settings.update"]) {
                    self.read_isolation().await;
                    self.report_sandbox_backend().await;
                } else {
                    self.send(Update::Isolation(Err(
                        "This daemon does not support execution settings".into(),
                    )));
                }
            }
            Command::SaveIsolation {
                expected_revision,
                sandbox,
                network,
            } => {
                self.save_isolation(expected_revision, sandbox, network)
                    .await;
            }
            Command::ReadAutoReview => {
                self.read_auto_review().await;
            }
            Command::SaveAutoReview {
                expected_revision,
                model,
                decision_model,
            } => {
                self.save_auto_review(expected_revision, model, decision_model)
                    .await;
            }
            Command::Suggest { turn_id } => {
                let offered = match self.suggestion_methods {
                    Some(offered) => offered,
                    None => {
                        let offered = self.suggestion_offered().await;
                        self.suggestion_methods = Some(offered);
                        offered
                    }
                };
                if offered {
                    #[derive(Deserialize)]
                    struct Reply {
                        #[serde(default)]
                        reason: Option<String>,
                    }
                    let reply = self
                        .client
                        .typed::<Reply>(
                            "session.suggestion.request",
                            json!({"sessionId": self.session_id, "turnId": turn_id}),
                        )
                        .await;
                    if let Ok(reply) = reply
                        && reply.reason.as_deref() == Some("throttled")
                        && !self.suggestion_throttle_noted
                    {
                        self.suggestion_throttle_noted = true;
                        self.send(Update::SuggestionThrottled);
                    }
                }
            }
            Command::SuggestionRespond { turn_id, accept } => {
                let action = if accept { "accept" } else { "dismiss" };
                let _ = self
                    .client
                    .rpc(
                        "session.suggestion.respond",
                        json!({
                            "sessionId": self.session_id,
                            "turnId": turn_id,
                            "action": action,
                        }),
                    )
                    .await;
            }
            Command::ReadSuggestionSetting => {
                if !self.client.supports(&["settings.read", "settings.update"]) {
                    self.send(Update::SuggestionSetting(Err(
                        "This daemon does not support prompt suggestions".into(),
                    )));
                } else {
                    let result = self
                        .client
                        .typed(
                            "settings.read",
                            json!({"source": "prompt-suggestion", "scope": "user"}),
                        )
                        .await
                        .map_err(|error| error.to_string())
                        .and_then(suggestion_setting);
                    self.send(Update::SuggestionSetting(result));
                }
            }
            Command::SaveSuggestionSetting {
                expected_revision,
                enabled,
                max_chars,
                max_unused,
            } => {
                let result = self
                    .client
                    .typed(
                        "settings.update",
                        json!({
                            "source": "prompt-suggestion",
                            "scope": "user",
                            "expectedRevision": expected_revision,
                            "document": {"enabled": enabled, "maxChars": max_chars, "maxUnused": max_unused},
                        }),
                    )
                    .await
                    .map_err(|error| error.to_string())
                    .and_then(suggestion_setting);
                self.send(Update::SuggestionSetting(result));
            }
            Command::ReadCompactionSetting => {
                if !self.client.supports(&["settings.read", "settings.update"]) {
                    self.send(Update::CompactionRead(Err(
                        "This daemon does not support compaction settings".into(),
                    )));
                } else {
                    let result = self
                        .client
                        .typed(
                            "settings.read",
                            json!({"source": "compaction", "scope": "user"}),
                        )
                        .await
                        .map_err(|error| error.to_string())
                        .and_then(compaction_setting);
                    let result = match result {
                        Ok(mut setting) => {
                            if let Some(model) = self.model.as_ref() {
                                let provider_id = model.provider_id.clone();
                                let model_id = model.model_id.clone();
                                setting.capacity =
                                    self.compaction_window(&provider_id, &model_id).await;
                            }
                            Ok(setting)
                        }
                        Err(error) => Err(error),
                    };
                    self.send(Update::CompactionRead(result));
                }
            }
            Command::SaveCompactionSetting {
                expected_revision,
                document,
                provider_id,
                model_id,
                entry,
            } => {
                let capacity = self.compaction_window(&provider_id, &model_id).await;
                let raised = match (entry, capacity) {
                    (Some(spec), Some(context_window)) => {
                        match dim_agent_types::compaction_settings::shape_compaction_window(
                            spec,
                            context_window,
                        ) {
                            dim_agent_types::compaction_settings::ShapedWindow::Shaped {
                                tokens,
                                raised_from: Some(configured),
                            } => Some((configured, tokens)),
                            _ => None,
                        }
                    }
                    _ => None,
                };
                let result = self
                    .client
                    .typed(
                        "settings.update",
                        json!({
                            "source": "compaction",
                            "scope": "user",
                            "expectedRevision": expected_revision,
                            "document": document,
                        }),
                    )
                    .await
                    .map_err(|error| error.to_string())
                    .and_then(compaction_setting);
                let result = match result {
                    Ok(mut setting) => {
                        setting.capacity = capacity;
                        Ok(setting)
                    }
                    Err(error) => Err(error),
                };
                self.send(Update::CompactionWrite { result, raised });
            }
            Command::ReadPromptSettings => {
                let result = if self.client.supports(&["settings.read", "settings.update"]) {
                    self.client
                        .typed(
                            "settings.read",
                            json!({"source": "prompts", "scope": "user"}),
                        )
                        .await
                        .map_err(|error| error.to_string())
                } else {
                    Err("This daemon does not provide prompt overrides".into())
                };
                self.send(Update::PromptSettings {
                    result,
                    field: None,
                    request: None,
                });
            }
            Command::SavePromptSetting {
                field,
                text,
                revision,
                request,
            } => {
                let result = self.write_prompt(field, Some(&text), &revision).await;
                self.send(Update::PromptSettings {
                    result,
                    field: Some(field),
                    request: Some(request),
                });
            }
            Command::ResetPromptSetting {
                field,
                revision,
                request,
            } => {
                let result = self.write_prompt(field, None, &revision).await;
                self.send(Update::PromptSettings {
                    result,
                    field: Some(field),
                    request: Some(request),
                });
            }
            Command::ReadModelPolicy => self.read_model_policy(false).await,
            Command::SetModelPolicy {
                expected_revision,
                policy,
            } => {
                let result = self
                    .client
                    .rpc(
                        "collaboration.set_model_policy",
                        json!({"expectedRevision": expected_revision, "policy": policy}),
                    )
                    .await;
                match result {
                    Ok(_) => self.read_model_policy(true).await,
                    Err(error)
                        if client::app_error(&error)
                            == Some("collaboration_model_policy_conflict") =>
                    {
                        self.send(Update::ModelPolicy(ModelPolicyUpdate::Conflict));
                    }
                    Err(error) => self.send(Update::ModelPolicy(ModelPolicyUpdate::Failed(
                        error.to_string(),
                    ))),
                }
            }
            Command::ClearModelPreferences {
                query,
                batches,
                provider_id,
                model_id,
                expected_version,
            } => {
                let result = clear_model_preferences(
                    &mut self.client,
                    &provider_id,
                    &model_id,
                    expected_version,
                )
                .await;
                self.send_models(query, None, batches).await;
                self.send(Update::Notice(match result {
                    Ok(()) => {
                        "Saved model preferences cleared; select the model to adopt its defaults"
                            .into()
                    }
                    Err(error) => error.to_string(),
                }));
            }
            Command::SetPermission { change, .. } => {
                let result = if self.session_id.is_empty() {
                    Ok(dim_agent_types::PermissionPolicy {
                        preset: change.resolve(
                            self.options
                                .permission
                                .unwrap_or(dim_agent_types::PermissionPreset::WorkspaceWrite),
                            self.auto_review_supported,
                        ),
                        ..Default::default()
                    })
                } else {
                    let session_id = self.session_id.clone();
                    permission::select_preset(
                        &mut self.client,
                        &session_id,
                        &self.default_branch,
                        change,
                        self.auto_review_supported,
                    )
                    .await
                    .map_err(|error| error.to_string())
                };
                if let Ok(policy) = &result {
                    self.options.permission = Some(policy.preset);
                    self.send(Update::PermissionSelected(policy.preset));
                }
                self.permissions_pending = false;
                self.send(Update::Permissions(result));
            }
            Command::ListProviders => {
                let providers = self.providers().await;
                self.send(Update::Providers(providers));
            }
            Command::Provider(action) => {
                let result = self.provider_action(action).await;
                let providers = self.providers().await;
                self.send(Update::ProviderResult { result, providers });
            }
            Command::OauthStart(start) => self.login_start(start).await,
            Command::OauthCancel => self.login_cancel().await,
            Command::OauthPaste(url) => self.login_complete(url, None).await,
            Command::RefreshAccountModels {
                provider_id,
                attempt,
            } => {
                self.refresh_account_models(&provider_id, attempt, false)
                    .await;
            }
            Command::LoginStatus(provider_id) => {
                self.read_account(provider_id).await;
            }
            Command::ChatGptProfiles => self.chatgpt_profiles().await,
            Command::SelectChatGptProfile {
                profile_id,
                attempt,
            } => {
                let result = self
                    .client
                    .rpc("account.chatgpt.select", json!({"profileId": profile_id}))
                    .await;
                match result {
                    Ok(_) => {
                        self.chatgpt_profiles().await;
                        self.refresh_account_models(
                            crate::login::CHATGPT_PROVIDER_ID,
                            attempt,
                            true,
                        )
                        .await;
                    }
                    Err(error) => {
                        self.login_event(attempt, OauthEvent::Done(Err(Some(error.to_string()))))
                    }
                }
            }
            Command::LoginUsage(provider_id) => {
                let usage = self.account_usage(&provider_id).await;
                if provider_id == DIM_OAUTH_ID
                    && usage
                        .as_ref()
                        .is_ok_and(|usage| usage.plan_expired == Some(false))
                {
                    self.clear_account_expiration();
                }
                self.send(Update::Usage(usage));
            }
            Command::Logout(target) => {
                let method = format!("{}.logout", target.namespace);
                let result = self
                    .client
                    .rpc(
                        &method,
                        crate::login::target(&target.namespace, &target.provider_id),
                    )
                    .await;
                if target.provider_id == DIM_OAUTH_ID && result.is_ok() {
                    self.clear_account_expiration();
                }
                self.send(Update::Notice(match result {
                    Ok(reply) => match crate::login::logout_guidance(&target.namespace, &reply) {
                        Some(guidance) => format!("Signed out. {guidance}"),
                        None => "Signed out.".into(),
                    },
                    Err(error) => format!("Sign-out failed: {error}"),
                }));
                if target.namespace == ACCOUNT_NAMESPACE {
                    self.read_account(target.provider_id).await;
                } else {
                    let providers = self.providers().await;
                    self.send(Update::Providers(providers));
                }
            }
            Command::ShellRun {
                run_id,
                command,
                private,
                ..
            } => {
                if self.shell.is_some() {
                    self.send(Update::ShellDone {
                        run_id,
                        result: Err("A shell command is already running".into()),
                    });
                    return Ok(());
                }
                let branch_id = self.focus.clone();
                let after_seq = self.cursors.get(&branch_id).copied().unwrap_or(0);
                let params = json!({
                    "sessionId": self.session_id,
                    "branchId": branch_id,
                    "runId": run_id,
                    "command": command,
                    "mode": if private { "private" } else { "record" },
                });
                match self.client.send("shell.run", params).await {
                    Ok(id) => {
                        self.shell = Some(ShellState::Request {
                            id,
                            run_id,
                            branch_id,
                            command,
                            private,
                            after_seq,
                            stop_requested: false,
                            recorded_seq: None,
                        });
                    }
                    Err(error) => self.send(Update::ShellDone {
                        run_id,
                        result: Err(error.to_string()),
                    }),
                }
            }
            Command::ShellStop { run_id } => {
                if let Some(shell) = &mut self.shell
                    && shell.run_id() == run_id
                {
                    shell.set_stop_requested(true);
                }
                let params = json!({"sessionId": self.session_id, "runId": run_id});
                match self.client.send("shell.stop", params).await {
                    Ok(id) => self.shell_stops.push(id),
                    Err(error) => self.send(Update::Notice(error.to_string())),
                }
            }
            Command::Mcp(args) => {
                let result = self.mcp(&args).await;
                if let Err(error) = result {
                    self.report(mcp::error(error).to_string(), true);
                }
            }
            Command::Recording(args) => {
                if let Err(error) = self.recording(&args).await {
                    self.report(error.to_string(), true);
                }
            }
            Command::ListPlugins => {
                let plugins = self.plugins().await;
                self.send(Update::Plugins(plugins));
            }
            Command::Plugin(action) => {
                let (method, params) = crate::commands::plugin::call(&action);
                let result = self
                    .client
                    .typed::<PluginReply>(method, params)
                    .await
                    .map_err(|error| error.to_string());
                let plugins = self.plugins().await;
                self.send(Update::PluginResult {
                    action,
                    result,
                    plugins,
                });
            }
            Command::ListRuntimes => {
                let runtimes = self.runtimes().await;
                let plugins = self.plugins().await;
                self.send(Update::Runtimes {
                    result: None,
                    runtimes,
                    plugins,
                });
            }
            Command::Runtime(action) => {
                let result = self.runtime_change(&action).await;
                let runtimes = self.runtimes().await;
                let plugins = self.plugins().await;
                self.send(Update::Runtimes {
                    result: Some(result),
                    runtimes,
                    plugins,
                });
            }
            Command::Management(request) => {
                let cwd = self
                    .session_cwd
                    .as_deref()
                    .unwrap_or(self.options.workspace().as_str());
                let line = (!self.session_id.is_empty()).then(|| crate::management::SessionLine {
                    session_id: self.session_id.clone(),
                    branch_id: self.focus.clone(),
                });
                let applied =
                    crate::management::apply(&mut self.client, &request, Some(cwd), line.as_ref())
                        .await;
                self.send(Update::Management(ManagementReply {
                    request,
                    result: applied.result,
                }));
                if let Some(entries) = applied.skills {
                    self.send(Update::Skills(entries));
                }
            }
            Command::SetLocale(language) => crate::management::use_language(language),
            Command::Configure { text, .. } => {
                if self.session_id.is_empty() {
                    if configure::needs_session(&text) {
                        self.report(NO_SESSION.to_owned(), true);
                    } else {
                        self.configure_home(&text).await;
                    }
                    return Ok(());
                }
                let model = self.model.clone();
                let result = configure::run(
                    &mut self.client,
                    &self.session_id,
                    &self.focus,
                    model.as_ref(),
                    &text,
                )
                .await;
                if matches!(text.as_str(), "/effort" | "/reasoning") {
                    self.send(Update::EffortChoices(
                        result
                            .map(|report| report.effort.expect("bare effort query has choices"))
                            .map_err(|error| error.to_string()),
                    ));
                } else {
                    match result {
                        Ok(report) => self.report(report.lines.join("\n"), false),
                        Err(error) => self.report(error.to_string(), true),
                    }
                }
            }
            Command::SelectModel {
                provider_id,
                model_id,
                reasoning_effort,
                label,
            } => {
                if let Err(error) = self
                    .select_model(provider_id, model_id, reasoning_effort, label)
                    .await
                {
                    self.send(Update::Notice(format!("Model switch failed: {error}")));
                }
            }
            Command::AskAnswers {
                session_id,
                call,
                answers,
            } => {
                self.respond_question(session_id, call, Some(answers)).await;
            }
            Command::AskCancel { session_id, call } => {
                self.respond_question(session_id, call, None).await;
            }
            Command::StopQuestion {
                session_id,
                branch_id,
                stop_turn,
            } => {
                let session_line = self.default_branch.as_str();
                let also_session_line = stop_turn && branch_id != session_line;
                for branch in std::iter::once(branch_id.as_str())
                    .chain(also_session_line.then_some(session_line))
                {
                    let result = self.client.rpc("session.stop", json!({"sessionId":session_id,"branchId":branch,"reason":crate::model::view::INTERRUPT_REASON})).await;
                    self.report_failure(result);
                }
            }
            Command::StopTask {
                session_id,
                projection_id,
                target,
            } => {
                if session_id != self.session_id || projection_id != self.projection_id {
                    self.send(Update::Notice(
                        "Task attachment changed; reopen the panel before stopping work".into(),
                    ));
                    return Ok(());
                }
                let params = json!({
                    "sessionId": session_id,
                    "branchId": target.branch_id,
                    "taskId": target.task_id,
                });
                let result = self.client.rpc("session.exec.stop", params).await;
                self.report_failure(result);
            }
            Command::WatchTaskOutput {
                projection_id,
                target,
            } => {
                if projection_id == self.projection_id {
                    self.watch_task_output(target);
                }
            }
            Command::ToolOrigin {
                session_id,
                projection_id,
                branch_id,
                request_id,
                call_id,
                inherited,
            } => {
                if session_id == self.session_id
                    && projection_id == self.projection_id
                    && self.methods.contains("session.tool.get")
                {
                    if inherited {
                        self.enqueue_inherited_tool(&branch_id, &request_id, &call_id);
                    } else {
                        let key = (branch_id.clone(), request_id.clone(), call_id.clone());
                        let queued = self.tool_origins.contains(&key)
                            || self.task_history_request.as_ref().is_some_and(|read| {
                                read.is_tool_origin(&branch_id, &request_id, &call_id)
                            });
                        let needed = self.tool_origin_needed(&branch_id, &request_id, &call_id);
                        if needed && !queued {
                            self.tool_origins.push_back(key);
                        }
                    }
                }
            }
            Command::CompactionDetails {
                projection_id,
                targets,
            } => {
                if projection_id == self.projection_id {
                    self.compaction_targets(targets);
                }
            }
            Command::WatchMember {
                projection_id,
                member,
            } => {
                if projection_id == self.projection_id {
                    self.watch_member(member);
                }
            }
            Command::TaskHistory { projection_id } => {
                if projection_id == self.projection_id {
                    self.retry_task_history();
                    self.discover_workflows();
                }
            }
            Command::WorkflowControl {
                session_id,
                projection_id,
                run_id,
                action,
            } => {
                self.control_workflow(session_id, projection_id, run_id, action)
                    .await;
            }
            Command::StopTasks {
                session_id,
                projection_id,
            } => {
                self.stop_tasks(session_id, projection_id);
            }
            Command::StopMember {
                session_id,
                projection_id,
                member_id,
            } => {
                if session_id != self.session_id || projection_id != self.projection_id {
                    self.send(Update::Notice(
                        "Task attachment changed; reopen the panel before stopping work".into(),
                    ));
                    return Ok(());
                }
                let params = json!({
                    "sessionId": member_id,
                    "reason": "stopped by the user",
                });
                let result = self.client.rpc("session.stop", params).await;
                self.report_failure(result);
            }
            Command::InputControl { input_id, action } => {
                if let Some(notified) = self.retired_inputs.get_mut(&input_id) {
                    if !std::mem::replace(notified, true) {
                        self.send(Update::Notice(QUEUE_LEFT.into()));
                    }
                    return Ok(());
                }
                let Some((sequence, user)) = self.shown().held_input(&input_id) else {
                    return Ok(());
                };
                let mut params = json!({
                    "sessionId": self.session_id,
                    "branchId": self.focus,
                    "inputId": input_id,
                });
                if action == "steer" {
                    if self.methods.contains("session.sources") {
                        params["steerSequence"] = json!(sequence);
                    } else {
                        params["steer"] = json!(user);
                    }
                }
                let recalled = (action == "withdraw").then(|| user.clone());
                #[derive(Deserialize)]
                struct Withdrawn {
                    status: String,
                    #[serde(default)]
                    warnings: Vec<dim_agent_types::SubmitWarning>,
                }
                let result = self
                    .client
                    .typed::<Withdrawn>("session.input.withdraw", params)
                    .await;
                if let Ok(withdrawn) = &result {
                    self.report_warnings(&withdrawn.warnings);
                    self.retired_inputs
                        .insert(input_id, withdrawn.status == "notHeld");
                }
                match (result, recalled) {
                    (Ok(withdrawn), _) if withdrawn.status == "notHeld" => {
                        self.send(Update::Notice(QUEUE_LEFT.into()))
                    }
                    (Ok(withdrawn), Some(user)) if withdrawn.status == "deleted" => {
                        self.send(Update::Withdrawn(user));
                    }
                    (Ok(_), _) => {}
                    (Err(error), _) => self.send(Update::Notice(error.to_string())),
                }
            }
        }
        Ok(())
    }

    async fn account_usage(&mut self, provider_id: &str) -> Result<Usage, String> {
        self.client
            .typed("account.usage", json!({"providerId": provider_id}))
            .await
            .map_err(
                |error| match error.downcast_ref::<client::RpcError>().and_then(app_error) {
                    Some("unknown_method") => USAGE_MISSING.to_owned(),
                    _ => error.to_string(),
                },
            )
    }

    async fn request_context(&mut self, report: bool, line: &str) {
        if let Some((_, requested_report)) = &mut self.context_request {
            *requested_report |= report;
            return;
        }
        self.context_stale = false;
        match self
            .client
            .send(
                "session.context.usage",
                json!({"sessionId": self.session_id, "branchId": line}),
            )
            .await
        {
            Ok(request) => self.context_request = Some((request, report)),
            Err(error) => {
                self.send(Update::Context(None));
                if report {
                    self.report(error.to_string(), true);
                }
            }
        }
    }

    async fn poll_context(&mut self) {
        if self.context_stale && !self.session_id.is_empty() && self.context_request.is_none() {
            let line = self.default_branch.clone();
            self.request_context(false, &line).await;
        }
    }

    async fn compact(&mut self, line: &str) {
        let params = json!({"sessionId": self.session_id, "branchId": line});
        match self.client.send("session.context.compact", params).await {
            Ok(request) => self.compact_requests.push(request),
            Err(error) => self.send(Update::Compacted(CompactReply::Failed(error.to_string()))),
        }
    }

    fn title_notice(&mut self, data: &serde_json::Value) {
        let Some(revision) = data["titleRevision"].as_u64() else {
            return;
        };
        if revision <= self.title_revision {
            return;
        }
        self.title_revision = revision;
        self.session_title = stored_title(data["title"].as_str()).map(str::to_owned);
        self.publish();
    }

    async fn rename(&mut self, title: Option<String>) {
        let reply = crate::commands::session::set_title(
            &mut self.client,
            &self.session_id,
            title.as_deref(),
        )
        .await;
        self.send(Update::Renamed(reply));
    }

    async fn home(&mut self) {
        if self.session_id.is_empty() {
            return;
        }
        self.parked = self.invalidate_projection();
        self.send(Update::Permissions(Ok(dim_agent_types::PermissionPolicy {
            preset: self
                .options
                .permission
                .unwrap_or(dim_agent_types::PermissionPreset::WorkspaceWrite),
            ..Default::default()
        })));
        self.send(Update::Context(None));
        self.startup_pending = true;
        self.send(Update::Switched {
            session_id: String::new(),
            kind: SwitchKind::New,
            cwd: None,
        });
        self.read_skills().await;
    }

    async fn delete_session(&mut self, session_id: &str) -> DeleteOutcome {
        if !self.client.supports(&["session.delete"]) {
            return DeleteOutcome::Unsupported;
        }
        match self
            .client
            .typed::<crate::commands::session::Deleted>(
                "session.delete",
                json!({"sessionId": session_id}),
            )
            .await
        {
            Ok(reply) if reply.deleted == Some(false) => DeleteOutcome::NothingRemoved,
            Ok(_) => DeleteOutcome::Deleted,
            Err(error) => {
                let removal_failed = error
                    .downcast_ref::<client::RpcError>()
                    .is_some_and(|rpc| rpc.code == -32603);
                let reason = crate::commands::session::reason(&error);
                if removal_failed {
                    DeleteOutcome::ClosedNotRemoved(reason)
                } else {
                    DeleteOutcome::Failed(reason)
                }
            }
        }
    }

    async fn goal(&mut self, request: crate::goal::Request) {
        if self.session_id.is_empty() {
            self.report(format!("Goal: {NO_SESSION}"), true);
            return;
        }
        if !crate::goal::available(&mut self.client, &self.session_id).await {
            self.report(crate::goal::NOT_AVAILABLE.into(), true);
            return;
        }
        let branch = self.focus.clone();
        let result = async {
            let params = json!({"sessionId": self.session_id, "branchId": branch});
            let mut state: dim_agent_types::GoalRead = self
                .client
                .typed("session.goal.get", params.clone())
                .await?;
            let call = crate::goal::call(&request, state.goal.as_ref());
            if let Some(call) = call {
                let mut write = params.clone();
                if let Some(objective) = crate::goal::objective(&request) {
                    write["objective"] = json!(objective);
                }
                self.client.rpc(call.method(), write).await?;
                state = self.client.typed("session.goal.get", params).await?;
            }
            let report = crate::goal::report(&branch, call, state.goal.as_ref()).join("\n");
            if let Some(projection) = transcript_mut(&mut self.projection, &mut self.lines, &branch)
            {
                projection.goal = state.goal;
            }
            self.changed();
            Ok::<_, crate::Error>(report)
        }
        .await;
        match result {
            Ok(report) => self.report(report, false),
            Err(error) => self.report(format!("Goal: {error}"), true),
        }
    }

    fn reset_loops(&mut self) {
        self.loop_request = None;
        self.active_loops = LoopCount::Hidden;
        self.loop_stale = !self.session_id.is_empty() && self.methods.contains("session.loop.list");
    }

    async fn poll_loops(&mut self) {
        if self.loop_stale && self.loop_request.is_none() {
            self.loop_stale = false;
            self.loop_request = self
                .client
                .send(
                    "session.loop.list",
                    crate::loop_view::list_request(&self.session_id, &self.focus),
                )
                .await
                .ok();
            if self.loop_request.is_none() && self.active_loops != LoopCount::Unavailable {
                self.active_loops = LoopCount::Unavailable;
                self.changed();
            }
        }
    }

    async fn loop_command(&mut self, request: crate::loop_view::Request) {
        if self.session_id.is_empty() {
            self.report(format!("Loop: {NO_SESSION}"), true);
            return;
        }
        if !crate::loop_view::available(&mut self.client, &self.session_id).await {
            self.report(crate::loop_view::NOT_AVAILABLE.into(), true);
            return;
        }
        let branch = self.focus.clone();
        let result = async {
            match request {
                crate::loop_view::Request::Show => {
                    let loops =
                        crate::loop_view::list(&mut self.client, &self.session_id, &branch).await?;
                    Ok::<_, crate::Error>(crate::loop_view::report(&branch, &loops).join("\n"))
                }
                crate::loop_view::Request::Start {
                    prompt,
                    every_seconds,
                } => {
                    let created = self
                        .client
                        .rpc(
                            "session.loop.start",
                            crate::loop_view::start_request(
                                &self.session_id,
                                &branch,
                                &prompt,
                                every_seconds,
                            ),
                        )
                        .await?;
                    let id = created["loop"]["loopId"].as_str().unwrap_or_default();
                    Ok(format!(
                        "Loop {id} started on {branch} ({}).",
                        crate::loop_view::cadence_text(every_seconds)
                    ))
                }
                crate::loop_view::Request::Stop(loop_id) => {
                    let loop_id = match loop_id {
                        Some(id) => id,
                        None => match crate::loop_view::only_live(
                            &mut self.client,
                            &self.session_id,
                            &branch,
                        )
                        .await?
                        {
                            Some(id) => id,
                            None => {
                                return Ok(format!(
                                    "No single live loop on {branch}; name one with /loop stop ID."
                                ));
                            }
                        },
                    };
                    self.client
                        .rpc(
                            "session.loop.stop",
                            json!({"sessionId": self.session_id, "loopId": loop_id}),
                        )
                        .await?;
                    Ok(format!("Loop {loop_id} stopped."))
                }
            }
        }
        .await;
        match result {
            Ok(report) => self.report(report, false),
            Err(error) => self.report(format!("Loop: {error}"), true),
        }
    }

    fn attached(&self, session_id: &str, projection_id: u64) -> bool {
        !self.session_id.is_empty()
            && session_id == self.session_id
            && projection_id == self.projection_id
    }

    fn report_failure<T>(&self, result: crate::Result<T>) -> bool {
        match result {
            Ok(_) => true,
            Err(error) => {
                self.send(Update::Notice(error.to_string()));
                false
            }
        }
    }

    async fn register_ui(&mut self) -> crate::Result<()> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Attached {
            ui_id: String,
        }
        if self.ui_identity.is_none() && self.client.offers("ui.leaf.2") {
            if let Some(node) = self.leaf_node.take() {
                let _ = node.dispose().await;
            }
            self.leaf_closed = None;
            let leaf = crate::leaf::Leaf::bind(&self.options)?;
            #[derive(serde::Serialize)]
            #[serde(rename_all = "camelCase")]
            struct OpenLeaf<'a> {
                session_id: &'a str,
                kind: &'static str,
                peer: &'a str,
                address: String,
            }
            let params = serde_json::to_value(OpenLeaf {
                session_id: &self.session_id,
                kind: "tui",
                peer: &leaf.peer,
                address: crate::sharing::leaf_address(
                    self.options.endpoint.as_deref(),
                    &leaf.address,
                )
                .await?,
            })?;
            let (end, closed) = tokio::sync::oneshot::channel();
            let node = self.ctx.plugin(leaf.node(end));
            (&node).await.map_err(crate::plugin_error)?;
            match self.client.typed("ui.open", params).await {
                Ok(opened) => {
                    self.ui_identity = Some(opened);
                    self.leaf_node = Some(node);
                    self.leaf_closed = Some(closed);
                }
                Err(error) => {
                    node.dispose().await?;
                    return Err(error);
                }
            }
        }
        if !self.client.offers("ui.attach") {
            return Ok(());
        }
        let mut params = json!({"sessionId": self.session_id, "kind": "tui"});
        if let Some(identity) = &self.ui_identity {
            params["uiId"] = json!(identity.ui_id);
            params["token"] = json!(identity.token);
        }
        match self.client.typed::<Attached>("ui.attach", params).await {
            Ok(attached) => self.ui_id = Some(attached.ui_id),
            Err(error) => self.send(Update::Notice(format!(
                "Interface registration failed: {error}"
            ))),
        }
        Ok(())
    }

    fn web_url(&self, url: &str) -> String {
        if self.session_id.is_empty() {
            return url.to_owned();
        }
        let (base, fragment) = url.split_once('#').unwrap_or((url, ""));
        let mut scoped = format!("{}/chat/{}", base.trim_end_matches('/'), self.session_id);
        if !fragment.is_empty() {
            scoped.push('#');
            scoped.push_str(fragment);
        }
        scoped
    }

    async fn message(&mut self, message: Message) -> crate::Result<()> {
        let (method, params) = match message {
            Message::Notice { method, params } => (method, params),
            Message::Response { id, result } => {
                if let Some(panel) = self.report_generations.remove(&id) {
                    let reply = result
                        .map_err(Into::into)
                        .and_then(|value| serde_json::from_value(value).map_err(Into::into))
                        .map(crate::report::Reply::Generated);
                    self.report_reply(panel, reply);
                    return Ok(());
                }
                if let Some(read) = self.approval_details.remove(&id) {
                    self.member_approval_reply(read, result).await?;
                    return Ok(());
                }
                if self.directory_request == Some(id) {
                    self.directory_reply(result);
                    return Ok(());
                }
                if self
                    .inherited
                    .as_ref()
                    .and_then(|inherited| inherited.tool_request.as_ref())
                    .is_some_and(|tool| tool.id == id)
                {
                    self.inherited_tool_reply(result);
                    return Ok(());
                }
                if self
                    .inherited
                    .as_ref()
                    .and_then(|inherited| inherited.request.as_ref())
                    .is_some_and(|request| request.id == id)
                {
                    return self.inherited_reply(result);
                }
                self.reply(id, result).await?;
                return Ok(());
            }
        };
        match method.as_str() {
            "management.progress"
                if params["method"] == "shell.run"
                    && matches!(
                        &self.shell,
                        Some(ShellState::Request { id, .. }) if params["id"].as_u64() == Some(*id)
                    ) =>
            {
                let run_id = self.shell.as_ref().expect("shell run").run_id().to_owned();
                let data = &params["data"];
                if let Some(text) = data["text"].as_str() {
                    self.send(Update::ShellProgress {
                        run_id,
                        text: text.to_owned(),
                        skipped: data["skipped"].as_u64().unwrap_or(0),
                    });
                }
            }
            "session.event" | "session.display" => {
                let notice: EventNotice = if method == "session.display" {
                    serde_json::from_value::<DisplayNotice>(params)?.into()
                } else {
                    serde_json::from_value(params)?
                };
                if notice.session_id == self.session_id {
                    if notice.branch_id == self.default_branch
                        && matches!(notice.event.content, EventContent::ModelEnd(_))
                    {
                        self.context_stale = true;
                    }
                    match &notice.event.content {
                        EventContent::TurnStart(_) => {
                            self.shutdown_interrupted = false;
                        }
                        EventContent::TurnEnd(data) => match &data.outcome {
                            dim_agent_types::TurnOutcome::Cancelled { reason }
                                if reason == "timeline closed" =>
                            {
                                self.shutdown_interrupted = true;
                            }
                            dim_agent_types::TurnOutcome::Completed { .. } => {
                                self.shutdown_interrupted = false;
                            }
                            _ => {}
                        },
                        _ => {}
                    }
                    let completed = match &notice.event.content {
                        EventContent::TurnEnd(data)
                            if notice.branch_id == self.default_branch
                                && matches!(
                                    data.outcome,
                                    dim_agent_types::TurnOutcome::Completed { .. }
                                ) =>
                        {
                            Some(data.turn_id.clone())
                        }
                        _ => None,
                    };
                    self.task_event(&notice.branch_id, notice.event);
                    if let Some(turn_id) = completed {
                        self.publish();
                        self.send(Update::TurnCompleted { turn_id });
                    }
                } else if notice.branch_id == DEFAULT_BRANCH_ID
                    && self.observes_member(&notice.session_id)
                {
                    self.member_notice(&notice.session_id, member::Notice::Event(notice.event));
                }
            }
            "session.model.progress" => {
                let notice: Progress = serde_json::from_value(params)?;
                if notice.session_id == self.session_id {
                    if let Some(transcript) =
                        transcript_mut(&mut self.projection, &mut self.lines, &notice.branch_id)
                    {
                        transcript.progress(&notice);
                    }
                    self.changed();
                } else if notice.branch_id == DEFAULT_BRANCH_ID
                    && self.observes_member(&notice.session_id)
                {
                    let session_id = notice.session_id.clone();
                    self.member_notice(&session_id, member::Notice::Progress(notice));
                }
            }
            "session.state" => {
                let notice: StateNotice = serde_json::from_value(params)?;
                if notice.session_id == self.session_id {
                    self.discover_branch(&notice.branch_id);
                    self.task_history
                        .get_mut(&notice.branch_id)
                        .expect("discovered branch")
                        .running = Some(notice.running);
                    if let Some(transcript) =
                        transcript_mut(&mut self.projection, &mut self.lines, &notice.branch_id)
                    {
                        transcript.set_running(notice.running);
                    }
                    self.context_stale |=
                        notice.branch_id == self.default_branch && !notice.running;
                    self.changed();
                } else if notice.branch_id == DEFAULT_BRANCH_ID
                    && self.observes_member(&notice.session_id)
                {
                    self.member_notice(&notice.session_id, member::Notice::State(notice.running));
                }
            }
            "approval.request" => {
                let notice: ApprovalNotice = serde_json::from_value(params)?;
                if notice.session_id == self.session_id {
                    let always = self
                        .client
                        .supports(&permission::RULE_METHODS)
                        .then(|| permission::always_command(&notice.call).map(str::to_owned))
                        .flatten();
                    let member = notice.call.name == dim_agent_types::MEMBER_APPROVAL_ALLOW;
                    let branch_id = notice.branch_id.clone();
                    let request_id = notice.request_id.clone();
                    self.projection
                        .add_approval(crate::model::view::ApprovalView {
                            member: None,
                            request_id: notice.request_id,
                            branch_id: notice.branch_id,
                            reason: notice.reason,
                            tool_name: notice.call.name,
                            tool_input: Value::Object(notice.call.input),
                            always,
                            env: notice.env,
                        });
                    self.changed();
                    if member {
                        self.publish();
                        self.read_member_approval(&branch_id, &request_id, false)
                            .await?;
                    }
                }
            }
            "approval.resolved" | "approval.cancelled" => {
                let notice: CancelNotice = serde_json::from_value(params)?;
                if notice.session_id == self.session_id
                    && self.projection.approvals().iter().any(|approval| {
                        approval.request_id == notice.request_id
                            && approval.branch_id == notice.branch_id
                    })
                {
                    self.projection
                        .remove_approval(&notice.branch_id, &notice.request_id);
                    self.changed();
                }
            }
            "session.notice"
                if params["sessionId"] == self.session_id
                    && params["source"] == "workflow"
                    && params["kind"] == "event" =>
            {
                self.workflow_notice(&params["data"]);
            }
            "session.notice"
                if params["sessionId"] == self.session_id
                    && params["source"] == "Scheduler"
                    && params["kind"] == "loop"
                    && params["data"]["branchId"] == self.focus =>
            {
                self.loop_stale = true;
            }
            "session.notice"
                if params["sessionId"] == self.session_id
                    && params["source"] == "SessionStore"
                    && params["kind"] == "title" =>
            {
                self.title_notice(&params["data"]);
            }
            "session.notice"
                if params["sessionId"] == self.session_id
                    && params["source"] == "SessionEnvironments"
                    && params["kind"] == "environments" =>
            {
                if let Some(envs) = parse_session_envs(&params["data"]) {
                    self.send(Update::SessionEnvironments(Some(envs)));
                }
            }
            "session.notice"
                if params["sessionId"] == self.session_id
                    && params["source"]
                        == dim_agent_capabilities::prompt_suggestion::NOTICE_SOURCE =>
            {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct Suggestion {
                    turn_id: String,
                    #[serde(default)]
                    text: Option<String>,
                }
                let notice: Suggestion = serde_json::from_value(params["data"].clone())?;
                match notice.text {
                    Some(text) if params["kind"] == "offer" => {
                        self.send(Update::SuggestionOffer {
                            turn_id: notice.turn_id,
                            text,
                        });
                    }
                    _ => self.send(Update::SuggestionCleared {
                        turn_id: notice.turn_id,
                    }),
                }
            }
            "session.notice"
                if params["sessionId"] == self.session_id
                    && params["source"] == "Collaboration"
                    && params["kind"] == "memberApprovalEnded" =>
            {
                let ended: dim_agent_types::MemberApprovalEnded =
                    serde_json::from_value(params["data"].clone())?;
                let requests: Vec<_> = self
                    .projection
                    .approvals()
                    .into_iter()
                    .filter(|approval| {
                        approval.branch_id == ended.branch_id
                            && approval.tool_name == dim_agent_types::MEMBER_APPROVAL_ALLOW
                            && approval.tool_input["approvalId"] == ended.approval_id
                    })
                    .collect();
                for approval in requests {
                    self.projection
                        .remove_approval(&approval.branch_id, &approval.request_id);
                    let _ = self.client.rpc("approval.respond", json!({"sessionId":self.session_id,"branchId":ended.branch_id,"requestId":approval.request_id,"decision":"deny"})).await;
                }
                self.changed();
            }
            "session.mcp.state" => {
                let state: mcp::State = serde_json::from_value(params)?;
                if state.session_id == self.session_id {
                    let required: std::collections::HashSet<_> = state
                        .servers
                        .into_iter()
                        .filter(|server| server.state == "auth_required")
                        .map(|server| server.id)
                        .collect();
                    for id in required.difference(&self.mcp_required) {
                        self.send(Update::Notice(format!(
                            "MCP {id:?}: sign-in required. Run /mcp login {id:?}."
                        )));
                    }
                    self.mcp_required = required;
                }
            }
            "session.lagged" => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct Lagged {
                    session_id: String,
                }
                let notice: Lagged = serde_json::from_value(params)?;
                if notice.session_id == self.session_id {
                    self.resync_session().await?;
                } else if self.observes_member(&notice.session_id) {
                    self.resync_member(&notice.session_id);
                }
            }
            "session.closed" => {
                let notice: ClosedNotice = serde_json::from_value(params)?;
                if self.observes_member(&notice.session_id) {
                    self.member_closed(&notice.session_id);
                } else if notice.session_id == self.session_id {
                    return Err("Session closed while attached".into());
                }
            }
            "ui.shutdown" => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct Shutdown {
                    ui_id: String,
                    reason: String,
                }
                let notice: Shutdown = serde_json::from_value(params)?;
                if self.ui_id.as_deref() == Some(notice.ui_id.as_str()) {
                    self.send(Update::Shutdown {
                        reason: notice.reason,
                    });
                }
            }
            _ => {}
        }
        Ok(())
    }

    async fn read_member_approval(
        &mut self,
        branch_id: &str,
        request_id: &str,
        allow: bool,
    ) -> crate::Result<()> {
        if let Some(read) = self.approval_details.values_mut().find(|read| {
            read.projection_id == self.projection_id
                && read.branch_id == branch_id
                && read.request_id == request_id
        }) {
            read.allow |= allow;
            return Ok(());
        }
        let id = self
            .client
            .send(
                dim_agent_types::MEMBER_APPROVAL_GET,
                json!({"sessionId":self.session_id,"branchId":branch_id,"requestId":request_id}),
            )
            .await?;
        self.approval_details.insert(
            id,
            MemberDetailRead {
                projection_id: self.projection_id,
                branch_id: branch_id.into(),
                request_id: request_id.into(),
                allow,
            },
        );
        self.projection.member_approval(branch_id, request_id, None);
        self.changed();
        Ok(())
    }

    async fn member_approval_reply(
        &mut self,
        read: MemberDetailRead,
        result: std::result::Result<serde_json::Value, client::RpcError>,
    ) -> crate::Result<()> {
        if read.projection_id != self.projection_id
            || !self.projection.approvals().iter().any(|approval| {
                approval.branch_id == read.branch_id
                    && approval.request_id == read.request_id
                    && approval.tool_name == dim_agent_types::MEMBER_APPROVAL_ALLOW
            })
        {
            return Ok(());
        }
        let detail = result
            .map_err(crate::member_approval::DetailError::from)
            .and_then(|value| {
                serde_json::from_value::<dim_agent_types::MemberApprovalDetail>(value).map_err(
                    |error| {
                        crate::member_approval::DetailError::Failed(format!(
                            "Invalid member approval detail: {error}"
                        ))
                    },
                )
            });
        match detail {
            Ok(dim_agent_types::MemberApprovalDetail::Pending { descriptor, .. }) => {
                self.projection.member_approval(
                    &read.branch_id,
                    &read.request_id,
                    Some(Ok(*descriptor)),
                );
                if read.allow {
                    let result = self.client.rpc("approval.respond", json!({"sessionId":self.session_id,"branchId":read.branch_id,"requestId":read.request_id,"decision":"allow"})).await;
                    if self.report_failure(result) {
                        self.projection
                            .remove_approval(&read.branch_id, &read.request_id);
                    } else {
                        self.send(Update::ApprovalPending {
                            branch_id: read.branch_id,
                            request_id: read.request_id,
                        });
                    }
                }
            }
            Ok(dim_agent_types::MemberApprovalDetail::Ended) => {
                self.projection
                    .remove_approval(&read.branch_id, &read.request_id);
                let _ = self.client.rpc("approval.respond", json!({"sessionId":self.session_id,"branchId":read.branch_id,"requestId":read.request_id,"decision":"deny"})).await;
                self.send(Update::Notice("Member request ended".into()));
            }
            Err(error) => {
                self.projection.member_approval(
                    &read.branch_id,
                    &read.request_id,
                    Some(Err(error)),
                );
                self.send(Update::ApprovalPending {
                    branch_id: read.branch_id,
                    request_id: read.request_id,
                });
            }
        }
        self.changed();
        Ok(())
    }

    fn report(&self, text: String, warning: bool) {
        self.send(Update::Report { text, warning });
    }

    async fn mcp(&mut self, args: &str) -> crate::Result<()> {
        const USAGE: &str = "Usage: /mcp [list|login [--no-browser] ID|callback URL|logout ID|disconnect ID|enable ID|disable ID] [--source SOURCE]";
        let cwd = self
            .session_cwd
            .as_deref()
            .unwrap_or(self.options.workspace().as_str())
            .to_owned();
        let words: Vec<&str> = args.split_whitespace().collect();
        match words.as_slice() {
            [] | ["list"] => {
                let (rows, notes) = mcp::catalog_report(&mut self.client, &cwd).await?;
                let mut lines = rows;
                lines.extend(notes);
                if !self.session_id.is_empty() {
                    lines.extend(mcp::session_report(&mut self.client, &self.session_id).await?);
                }
                self.report(lines.join("\n"), false);
            }
            ["login", rest @ ..] => {
                let no_browser = rest.contains(&"--no-browser");
                if rest.contains(&"--client-secret") {
                    return Err("A client secret needs hidden input; run dimcode mcp login ID --client-secret in a terminal".into());
                }
                let (source, rest) = crate::mcp::take_source(rest)?;
                let ids: Vec<_> = rest.iter().filter(|word| !word.starts_with("--")).collect();
                let [id] = ids.as_slice() else {
                    return Err(USAGE.into());
                };
                self.mcp_login(id, source, no_browser).await?;
            }
            ["callback", url] => {
                let Some(attempt) = &self.mcp_attempt else {
                    return Err("No MCP sign-in is waiting; run /mcp login ID".into());
                };
                let attempt_id = attempt.attempt_id.clone();
                self.mcp_complete(attempt_id, url.to_string(), None).await;
            }
            ["logout", rest @ ..] => {
                #[derive(Deserialize)]
                struct LoggedOut {
                    revoked: bool,
                }
                let (source, rest) = crate::mcp::take_source(rest)?;
                let [id] = rest.as_slice() else {
                    return Err(USAGE.into());
                };
                let params =
                    crate::management::mcp::target_params(&mut self.client, &cwd, id, source)
                        .await?;
                let result: LoggedOut = self.client.typed("mcp.auth.logout", params).await?;
                self.report(
                    format!("Signed out of {id:?}. Revoked: {}.", result.revoked),
                    false,
                );
            }
            ["disconnect", rest @ ..] => {
                let (source, rest) = crate::mcp::take_source(rest)?;
                let id = rest.join(" ");
                if id.is_empty() {
                    return Err(USAGE.into());
                }
                let params =
                    crate::management::mcp::target_params(&mut self.client, &cwd, &id, source)
                        .await?;
                self.client.rpc("mcp.disconnect", params).await?;
                self.report(
                    format!("Disconnected {}.", crate::sanitize::safe(&id)),
                    false,
                );
            }
            ["enable", rest @ ..] | ["disable", rest @ ..] => {
                let (source, rest) = crate::mcp::take_source(rest)?;
                let id = rest.join(" ");
                if id.is_empty() {
                    return Err(USAGE.into());
                }
                let state = crate::management::mcp::set_enabled(
                    &mut self.client,
                    &cwd,
                    &id,
                    source,
                    words[0] == "enable",
                )
                .await?;
                let mut lines = vec![state.sentence()];
                lines.extend(state.notes);
                self.report(lines.join("\n"), false);
            }
            _ => return Err(USAGE.into()),
        }
        Ok(())
    }

    async fn recording(&mut self, args: &str) -> crate::Result<String> {
        let enabled = match args.split_whitespace().next() {
            None => None,
            Some("on") => Some(true),
            Some("off") => Some(false),
            Some(_) => return Err("Usage: /settings recording [on|off]".into()),
        };
        let state = match enabled {
            Some(enabled) => crate::commands::recording::set(&mut self.client, enabled).await?,
            None => crate::commands::recording::read(&mut self.client).await?,
        };
        Ok(crate::commands::recording::report(&state, &self.options))
    }

    async fn mcp_login(
        &mut self,
        id: &str,
        source: Option<&str>,
        no_browser: bool,
    ) -> crate::Result<()> {
        self.end_mcp_attempt();
        let cwd = self
            .session_cwd
            .as_deref()
            .unwrap_or(self.options.workspace().as_str());
        let params =
            crate::management::mcp::target_params(&mut self.client, cwd, id, source).await?;
        let started: mcp::Started = self.client.typed("mcp.auth.start", params).await?;
        let issuer = url::Url::parse(&started.issuer)?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis() as u64;
        let deadline = tokio::time::Instant::now()
            + Duration::from_millis(started.expires_at.saturating_sub(now));
        let local_browser = !no_browser
            && std::env::var_os("SSH_CONNECTION").is_none()
            && std::env::var_os("SSH_TTY").is_none();
        let capture = if local_browser {
            mcp::Capture::bind(&started.redirect_uri).await
        } else {
            None
        };
        let mut lines = vec![
            format!("MCP server: {id:?}"),
            format!("Resource: {}", crate::sanitize::safe(&started.resource)),
            format!(
                "Authorization server: {}",
                crate::sanitize::safe(
                    issuer
                        .host_str()
                        .ok_or("Authorization server has no host")?
                )
            ),
            format!(
                "Open: {}",
                crate::sanitize::safe(&started.authorization_url)
            ),
        ];
        let listener = capture.map(|capture| {
            let callbacks = self.mcp_callbacks.0.clone();
            let attempt_id = started.attempt_id.clone();
            tokio::spawn(async move {
                let callback = tokio::select! {
                    callback = capture.receive() => callback,
                    _ = tokio::time::sleep_until(deadline) => Err("Sign-in expired".into()),
                };
                let _ = callbacks.send(McpCallback {
                    attempt_id,
                    callback,
                });
            })
        });
        lines.push(if listener.is_some() {
            "Waiting for the browser callback; you can also paste it with /mcp callback URL.".into()
        } else {
            "Copy the full URL from the browser address bar and paste it with /mcp callback URL."
                .into()
        });
        if local_browser {
            crate::browser::open(&started.authorization_url);
        }
        self.report(lines.join("\n"), false);
        self.mcp_attempt = Some(McpAttempt {
            server_id: id.to_owned(),
            attempt_id: started.attempt_id,
            deadline,
            listener,
        });
        Ok(())
    }

    fn end_mcp_attempt(&mut self) {
        if let Some(listener) = self.mcp_attempt.take().and_then(|attempt| attempt.listener) {
            listener.abort();
        }
    }

    async fn mcp_callback(&mut self, callback: McpCallback) {
        if self
            .mcp_attempt
            .as_ref()
            .is_none_or(|attempt| attempt.attempt_id != callback.attempt_id)
        {
            return;
        }
        match callback.callback {
            Ok((url, stream)) => {
                self.mcp_complete(callback.attempt_id, url, Some(stream))
                    .await
            }
            Err(error) => {
                if let Some(attempt) = self.mcp_attempt.as_mut() {
                    attempt.listener = None;
                }
                self.report(
                    format!("{error}; paste the callback with /mcp callback URL, or run /mcp login ID again."),
                    true,
                );
            }
        }
    }

    async fn mcp_complete(
        &mut self,
        attempt_id: String,
        url: String,
        browser: Option<tokio::net::TcpStream>,
    ) {
        let attempt = self.mcp_attempt.as_ref().expect("MCP attempt");
        if tokio::time::Instant::now() >= attempt.deadline {
            let id = attempt.server_id.clone();
            self.end_mcp_attempt();
            self.report(
                format!("Sign-in expired. Run /mcp login {id:?} to start again."),
                true,
            );
            return;
        }
        let result = self
            .client
            .rpc(
                "mcp.auth.complete",
                json!({"attemptId": attempt_id, "callbackUrl": url}),
            )
            .await;
        if let Some(stream) = browser {
            answer_browser(stream, result.is_ok()).await;
        }
        let id = self
            .mcp_attempt
            .as_ref()
            .map(|attempt| attempt.server_id.clone())
            .unwrap_or_default();
        match result {
            Ok(_) => {
                self.end_mcp_attempt();
                self.report(format!("Signed in to {id:?}."), false);
            }
            Err(error)
                if error.downcast_ref::<client::RpcError>().and_then(app_error)
                    == Some("mcp_auth_callback_invalid") =>
            {
                self.report(
                    "Callback did not match this attempt; paste it again with /mcp callback URL."
                        .into(),
                    true,
                );
            }
            Err(error) => {
                self.end_mcp_attempt();
                self.report(mcp::error(error).to_string(), true);
            }
        }
    }

    async fn plugins(&mut self) -> Result<Vec<PluginItem>, String> {
        if !self.client.supports(&["plugin.list"]) {
            return Err("This daemon cannot manage plugins".into());
        }
        self.client
            .typed("plugin.list", json!({}))
            .await
            .map_err(|error| error.to_string())
    }

    async fn runtimes(&mut self) -> Result<Vec<RuntimeItem>, RuntimesError> {
        if !self.client.supports(&["runtime.list"]) {
            return Err(RuntimesError::Unsupported {
                version: self.client.server_version().to_owned(),
            });
        }
        self.client
            .typed("runtime.list", json!({}))
            .await
            .map_err(|error| RuntimesError::Failed(error.to_string()))
    }

    async fn runtime_change(&mut self, action: &RuntimeAction) -> Result<(), String> {
        for (method, params) in runtime_calls(action) {
            self.client
                .rpc(method, params)
                .await
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    async fn providers(&mut self) -> Result<Vec<ProviderEntry>, String> {
        let current = self.model.as_ref().map(|model| model.provider_id.clone());
        let entries = self
            .provider_summaries()
            .await
            .map_err(|error| error.to_string())?;
        entries
            .into_iter()
            .filter_map(|entry| {
                let plan_account = entry.account.as_ref().is_some_and(|account| {
                    matches!(
                        account.namespace.as_str(),
                        crate::login::CHATGPT_NAMESPACE | crate::login::GOOGLE_NAMESPACE
                    )
                });
                let ready = entry
                    .account
                    .as_ref()
                    .and_then(|account| account.state.as_ref())
                    .is_some_and(|state| state.account.is_some());
                let account = entry.account.map(|account| AccountDescriptor {
                    namespace: account.namespace,
                    login_methods: account.login_methods,
                });
                let result = match entry.connection {
                    Some(connection) => {
                        let Some(enabled) = entry.enabled else {
                            return Some(Err("Static Provider enable flag is missing".into()));
                        };
                        if entry.version.is_none() {
                            return Some(Err("Static Provider record version is missing".into()));
                        }
                        let status = if !enabled {
                            "disabled"
                        } else if connection.credential_configured
                            || connection.auth["type"] == "anonymous"
                        {
                            "connected"
                        } else {
                            "disconnected"
                        };
                        (
                            status,
                            enabled,
                            connection.driver_kind,
                            Some(connection.base_url).filter(|url| !url.is_empty()),
                            connection.credential_configured.then(|| "••••••••".into()),
                            connection.glued_prefix,
                        )
                    }
                    None if plan_account => (
                        if ready { "connected" } else { "disconnected" },
                        true,
                        entry.provider_id.clone(),
                        None,
                        None,
                        None,
                    ),
                    None => return None,
                };
                let (status, enabled, driver, base_url, api_key_preview, glued_prefix) = result;
                Some(Ok(ProviderEntry {
                    is_current: current.as_deref() == Some(entry.provider_id.as_str()),
                    status: status.into(),
                    enabled,
                    custom: entry.source == "custom",
                    base_url,
                    api_key_preview,
                    glued_prefix,
                    id: entry.provider_id,
                    version: entry.version,
                    name: entry.display_name,
                    driver,
                    account,
                }))
            })
            .collect()
    }

    async fn provider_summaries(&mut self) -> crate::Result<Vec<ManagementInfo>> {
        if !self.client.supports(&PROVIDER_METHODS) {
            return Err("This daemon cannot manage providers".into());
        }
        let mut providers = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let mut params = json!({});
            if let Some(id) = after {
                params["after"] = json!(id);
            }
            let page: ProviderManagementPage = self
                .client
                .typed("provider.management.list", params)
                .await?;
            for error in page.errors {
                self.send(Update::Notice(format!(
                    "{}: {}",
                    error.provider_id, error.message
                )));
            }
            providers.extend(page.providers);
            after = page.next;
            if after.is_none() {
                break;
            }
        }
        Ok(providers)
    }

    async fn create_provider(
        &mut self,
        provider_id: String,
        name: String,
        base_url: String,
        api_key: String,
    ) -> Result<String, String> {
        #[derive(Deserialize)]
        struct Probed {
            models: Vec<serde_json::Value>,
        }
        let result: crate::Result<String> = async {
            if let Some(existing) = self
                .provider_summaries()
                .await?
                .into_iter()
                .find(|provider| provider.provider_id == provider_id)
            {
                return Err(format!(
                    "Provider {} already exists; review the retained draft and press Apply again",
                    existing.display_name
                )
                .into());
            }
            let connection = json!({
                "driverKind": "openai-compatible",
                "auth": {"type": "bearer"},
                "baseUrl": base_url,
                "credential": {"action": "set", "value": api_key},
            });
            let probed: Probed = self
                .client
                .typed(
                    "provider.probe",
                    json!({"providerId": provider_id, "connection": connection}),
                )
                .await?;
            self.client
                .rpc(
                    "provider.create",
                    json!({
                        "providerId": provider_id,
                        "displayName": name,
                        "connection": connection,
                        "models": probed.models,
                        "enabled": true,
                    }),
                )
                .await?;
            Ok(format!("Added {name}"))
        }
        .await;
        result.map_err(|error| error.to_string())
    }

    async fn provider_action(&mut self, action: ProviderAction) -> Result<String, String> {
        if let ProviderAction::Create {
            provider_id,
            name,
            base_url,
            api_key,
        } = action
        {
            return self
                .create_provider(provider_id, name, base_url, api_key)
                .await;
        }
        let (provider_id, expected_version, patch, probe, notice) = match action {
            ProviderAction::Configure {
                provider_id,
                expected_version,
                api_key,
                base_url,
                enabled,
                glued_prefix,
            } => {
                let probe = api_key.is_some() || base_url.is_some();
                let mut patch = json!({});
                if let Some(key) = api_key {
                    patch["credential"] = json!({"action":"set","value":key});
                }
                if let Some(url) = base_url {
                    patch["baseUrl"] = json!(url);
                }
                if let Some(enabled) = enabled {
                    patch["enabled"] = json!(enabled);
                }
                if let Some(prefix) = glued_prefix {
                    patch["gluedPrefix"] = match prefix {
                        Some(prefix) => json!(prefix),
                        None => json!(null),
                    };
                }
                let notice = if probe {
                    "Connected"
                } else if enabled == Some(false) {
                    "Disabled"
                } else {
                    "Enabled"
                };
                (provider_id, expected_version, patch, probe, notice)
            }
            ProviderAction::Disconnect {
                provider_id,
                expected_version,
            } => (
                provider_id,
                expected_version,
                json!({"credential":{"action":"clear"},"enabled":false}),
                false,
                "Disconnected",
            ),
            ProviderAction::Create { .. } => unreachable!("handled above"),
        };
        let result: crate::Result<String> = async {
            let mut listing_unsupported = false;
            if probe && let Err(error) = self.client.rpc("provider.probe", json!({"providerId":provider_id,"connection":patch})).await {
                if client::app_error(&error) != Some("provider_unsupported") {
                    return Err(error);
                }
                listing_unsupported = true;
            }
            let updated: ManagementUpdateSummary = self.client.typed("provider.update", json!({"providerId":provider_id,"expectedVersion":expected_version,"patch":patch,"reply":"summary"})).await?;
            let mut message = format!("{notice} {}", updated.info.display_name);
            match updated.models_listed {
                Some(ModelsListed::Listed) => message.push_str("; listed its models"),
                Some(ModelsListed::Unsupported) => listing_unsupported = true,
                Some(ModelsListed::Bundled | ModelsListed::Disabled) | None => {}
            }
            if listing_unsupported {
                message.push_str("; saved without testing the key because model listing is unsupported");
            }
            Ok(message)
        }.await;
        result.map_err(|error| error.to_string())
    }

    async fn send_models(
        &mut self,
        query: String,
        after: Option<dim_agent_types::ModelId>,
        batches: usize,
    ) {
        let result = async {
            let mut pages = Vec::new();
            let mut cursor = after.clone();
            for _ in 0..batches {
                let page = self.models(query.clone(), cursor).await?;
                cursor = page.next.clone();
                pages.push(page);
                if cursor.is_none() {
                    break;
                }
            }
            Ok::<_, crate::Error>(pages)
        }
        .await
        .map_err(|error| error.to_string());
        self.send(Update::Models {
            query,
            after,
            result,
        });
    }

    async fn models(
        &mut self,
        query: String,
        after: Option<dim_agent_types::ModelId>,
    ) -> crate::Result<ModelList> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Row {
            provider_id: String,
            provider_name: String,
            model: crate::wire::CatalogModel,
            version: u32,
            disabled: bool,
            preferences: serde_json::Value,
        }
        #[derive(Deserialize)]
        struct Page {
            models: Vec<Row>,
            next: Option<dim_agent_types::ModelId>,
            empty: Vec<EmptyProvider>,
        }
        let page: Page = self
            .client
            .typed(
                "provider.models.query",
                json!({"query":query,"after":after}),
            )
            .await?;
        let mut empty = page.empty;
        let mut limits = std::collections::BTreeMap::<String, NeedsLimitsProvider>::new();
        let mut unavailable = std::collections::BTreeMap::<String, (String, usize, usize)>::new();
        let models = page
            .models
            .into_iter()
            .filter_map(|row| {
                if row.disabled || row.model.unavailable_reason.is_some() {
                    if crate::limits_undeclared(
                        &row.model.missing_limits,
                        row.model.unavailable_reason.as_deref(),
                        row.disabled,
                    ) {
                        let candidates =
                            match model_outcome(row.model.metadata.as_ref(), &row.provider_id) {
                                ModelOutcome::Ambiguous { candidates } => candidates,
                                _ => Vec::new(),
                            };
                        let provider =
                            limits
                                .entry(row.provider_id.clone())
                                .or_insert(NeedsLimitsProvider {
                                    provider_id: row.provider_id,
                                    provider_name: row.provider_name,
                                    count: 0,
                                    candidates: Vec::new(),
                                });
                        provider.count += 1;
                        for candidate in candidates {
                            if !provider.candidates.contains(&candidate) {
                                provider.candidates.push(candidate);
                            }
                        }
                    } else {
                        let counts = unavailable.entry(row.provider_id.clone()).or_insert((
                            row.provider_name.clone(),
                            0,
                            0,
                        ));
                        if row.model.unavailable_reason.is_some() {
                            counts.1 += 1;
                        } else {
                            counts.2 += 1;
                        }
                    }
                    return None;
                }
                let model = row.model;
                let (efforts, default_effort) = effort_choices(
                    &model.capabilities,
                    model.metadata.as_ref().and_then(|m| m.reasoning.as_ref()),
                );
                let saved_effort = row
                    .preferences
                    .get("reasoningEffort")
                    .and_then(Value::as_str)
                    .filter(|effort| efforts.iter().any(|option| option == *effort))
                    .map(str::to_owned);
                let outcome = model_outcome(model.metadata.as_ref(), &row.provider_id);
                Some(ModelItem {
                    provider_id: row.provider_id,
                    provider_name: row.provider_name,
                    provider_version: row.version,
                    model_id: model.id,
                    display_name: model.name,
                    zdr: model.zdr,
                    efforts,
                    default_effort,
                    saved_effort,
                    outcome,
                })
            })
            .collect();
        for (provider_id, (provider_name, unavailable, disabled)) in unavailable {
            if unavailable + disabled == 0 {
                continue;
            }
            let reason = match (unavailable, disabled) {
                (0, count) => EmptyReason::Disabled { count },
                (count, 0) => EmptyReason::Unavailable { count },
                _ => EmptyReason::Mixed {
                    unavailable,
                    disabled,
                },
            };
            empty.push(EmptyProvider {
                provider_id,
                provider_name,
                reason,
            });
        }
        Ok(ModelList {
            query,
            models,
            next: page.next,
            manage: self.client.supports(&["provider.management"]),
            current: self
                .model
                .as_ref()
                .map(|m| (m.provider_id.clone(), m.model_id.clone())),
            empty,
            limits: limits.into_values().collect(),
        })
    }

    async fn write_prompt(
        &mut self,
        field: PromptField,
        value: Option<&str>,
        revision: &str,
    ) -> Result<PromptSetting, String> {
        if !self.client.supports(&["settings.read", "settings.update"]) {
            return Err("This daemon does not provide prompt overrides".into());
        }
        let snapshot: PromptSetting = self
            .client
            .typed(
                "settings.read",
                json!({"source": "prompts", "scope": "user"}),
            )
            .await
            .map_err(|error| error.to_string())?;
        let mut document = snapshot.document.as_object().cloned().unwrap_or_default();
        match value {
            Some(text) => {
                document.insert(
                    field.key().into(),
                    serde_json::Value::String(text.to_owned()),
                );
            }
            None => {
                document.remove(field.key());
            }
        }
        self.client
            .typed(
                "settings.update",
                json!({
                    "source": "prompts",
                    "scope": "user",
                    "expectedRevision": revision,
                    "document": document,
                }),
            )
            .await
            .map_err(|error| error.to_string())
    }

    async fn read_model_policy(&mut self, saved: bool) {
        #[derive(Deserialize)]
        struct Read {
            revision: String,
            policy: SubagentModelPolicy,
        }
        if !self.client.supports(&MODEL_POLICY_METHODS) {
            return;
        }
        let update = match self
            .client
            .typed::<Read>("collaboration.model_policy", json!({}))
            .await
        {
            Ok(read) => ModelPolicyUpdate::Read {
                revision: read.revision,
                policy: read.policy,
                saved,
            },
            Err(error) => ModelPolicyUpdate::Failed(error.to_string()),
        };
        self.send(Update::ModelPolicy(update));
    }

    async fn save_reasoning_effort(
        &mut self,
        provider_id: &str,
        model_id: &str,
        effort: &str,
    ) -> crate::Result<()> {
        if !self.client.offers("provider.management") {
            return Ok(());
        }
        let snapshot: ProviderManagement = self
            .client
            .typed(
                "provider.management",
                json!({"providerId": provider_id, "modelId": model_id}),
            )
            .await?;
        let provider = snapshot
            .providers
            .into_iter()
            .next()
            .ok_or("Provider management entry is missing")?;
        let saved = provider
            .preferences
            .get(model_id)
            .and_then(|value| value.get("reasoningEffort"))
            .and_then(|value| value.as_str());
        if saved == Some(effort) {
            return Ok(());
        }
        let version = provider
            .info
            .version
            .ok_or("Provider catalog must be refreshed before editing preferences")?;
        self.client
            .rpc(
                "provider.preferences.update",
                json!({
                    "providerId": provider_id,
                    "modelId": model_id,
                    "expectedVersion": version,
                    "patch": {"reasoningEffort": {"action": "set", "value": effort}}
                }),
            )
            .await?;
        Ok(())
    }

    async fn configure_home(&mut self, text: &str) {
        let command = text.split_whitespace().next().unwrap_or_default();
        let bare_effort = matches!(text, "/effort" | "/reasoning");
        if command == "/agent" {
            match configure::run(&mut self.client, "", ROOT_BRANCH_ID, None, text).await {
                Ok(report) => self.report(report.lines.join("\n"), false),
                Err(error) => self.report(error.to_string(), true),
            }
            return;
        }
        let shown = self.model.clone().or_else(|| self.preview.clone());
        let Some(shown) = shown else {
            if bare_effort {
                self.send(Update::EffortChoices(Err(configure::NO_MODEL.into())));
            } else {
                self.report(configure::NO_MODEL.to_owned(), true);
            }
            return;
        };
        let result = configure::preference(&mut self.client, &shown, text).await;
        if bare_effort {
            self.send(Update::EffortChoices(
                result
                    .map(|preference| match preference {
                        configure::Preference::List {
                            effort: Some(effort),
                            ..
                        } => effort,
                        configure::Preference::List { effort: None, .. }
                        | configure::Preference::Apply { .. } => {
                            unreachable!("bare /effort lists choices")
                        }
                    })
                    .map_err(|error| error.to_string()),
            ));
            return;
        }
        let preferences = match result {
            Ok(configure::Preference::List { line, .. }) => return self.report(line, false),
            Ok(configure::Preference::Apply { preferences, value }) => {
                if self.model_session.is_some()
                    && self.client.offers("session.create.modelFromSession")
                {
                    self.report(
                        "The next Session inherits its model; run the command there.".into(),
                        true,
                    );
                    return;
                }
                self.report(
                    format!(
                        "{} for the first Session: {value}",
                        if command == "/fast" {
                            "Service tier"
                        } else {
                            "Reasoning effort"
                        }
                    ),
                    false,
                );
                preferences
            }
            Err(error) => return self.report(error.to_string(), true),
        };
        let held = self
            .pending
            .as_ref()
            .filter(|(pending, _)| {
                pending.provider_id == shown.provider_id && pending.model_id == shown.model_id
            })
            .map(|(_, held)| held);
        let saved = shown.model_preferences.as_ref();
        let preferences = ModelPreferences {
            reasoning_effort: preferences.reasoning_effort.or_else(|| {
                held.and_then(|held| held.reasoning_effort.clone())
                    .or_else(|| saved.and_then(|saved| saved.reasoning_effort.clone()))
            }),
            service_tier: preferences.service_tier.or_else(|| {
                held.and_then(|held| held.service_tier.clone())
                    .or_else(|| saved.and_then(|saved| saved.service_tier.clone()))
            }),
        };
        self.pending = Some((
            ModelId {
                provider_id: shown.provider_id.clone(),
                model_id: shown.model_id.clone(),
            },
            preferences.clone(),
        ));
        let configuration = Configuration {
            model_preferences: Some(preferences),
            auto_compact_window: None,
            auto_compact_window_explicit: false,
            ..shown
        };
        self.preview = Some(configuration.clone());
        if self.model.is_some() {
            self.model = Some(configuration.clone());
        }
        self.send(Update::Ready(configuration));
    }

    async fn select_model(
        &mut self,
        provider_id: String,
        model_id: String,
        reasoning_effort: Option<String>,
        label: String,
    ) -> crate::Result<()> {
        #[derive(Deserialize)]
        struct Updated {
            model: ModelId,
        }
        if let Some(effort) = &reasoning_effort {
            self.save_reasoning_effort(&provider_id, &model_id, effort)
                .await?;
        }
        let model = if self.session_id.is_empty() {
            self.model_session = None;
            self.pending = None;
            let model = ModelId {
                provider_id,
                model_id,
            };
            let features = self.model_features(&model).await;
            let configuration = Configuration {
                catalog_provider_id: None,
                provider_id: model.provider_id.clone(),
                model_id: model.model_id.clone(),
                capability_snapshot: None,
                model_preferences: None,
                auto_compact_window: None,
                auto_compact_window_explicit: false,
            };
            self.model = Some(configuration.clone());
            self.preview = Some(configuration.clone());
            self.send(Update::Ready(configuration));
            self.send(features);
            model
        } else {
            let target = (provider_id.clone(), model_id.clone());
            let params = json!({"sessionId":self.session_id,"branchId":self.focus,"providerId":provider_id,"modelId":model_id});
            let updated: Updated = match self.client.typed("session.model.update", params).await {
                Ok(updated) => updated,
                Err(error) => {
                    return Err(crate::model_adoption_error(
                        &mut self.client,
                        Some((target.0.as_str(), target.1.as_str())),
                        error,
                    )
                    .await);
                }
            };
            let features = self.model_features(&updated.model).await;
            let model_preferences = self
                .model
                .as_ref()
                .filter(|shown| {
                    shown.provider_id == updated.model.provider_id
                        && shown.model_id == updated.model.model_id
                })
                .and_then(|shown| shown.model_preferences.clone());
            let inherited = self.model.as_ref().map(|shown| {
                (
                    shown.auto_compact_window,
                    shown.auto_compact_window_explicit,
                )
            });
            let configuration = Configuration {
                catalog_provider_id: None,
                provider_id: updated.model.provider_id.clone(),
                model_id: updated.model.model_id.clone(),
                capability_snapshot: self
                    .model
                    .as_ref()
                    .filter(|shown| {
                        shown.provider_id == updated.model.provider_id
                            && shown.model_id == updated.model.model_id
                    })
                    .and_then(|shown| shown.capability_snapshot.clone()),
                model_preferences,
                auto_compact_window: inherited.and_then(|(window, _)| window),
                auto_compact_window_explicit: inherited.is_some_and(|(_, explicit)| explicit),
            };
            self.model = Some(configuration.clone());
            self.send(Update::Ready(configuration));
            self.send(features);
            self.context_stale = true;
            updated.model
        };
        if let Err(error) = self.make_default(&model, &label).await {
            self.send(Update::Notice(format!(
                "The model was not saved as the default: {error}"
            )));
        }
        Ok(())
    }

    async fn make_default(&mut self, model: &ModelId, label: &str) -> crate::Result<()> {
        let workspace = self.options.workspace().as_str().to_owned();
        let folder_request = self
            .client
            .send("provider.selection", json!({"cwd": workspace}))
            .await?;
        let global_request = self.client.send("provider.selection", json!({})).await?;
        let folder = self.client.response(folder_request).await;
        let global = self.client.response(global_request).await;
        let folder = selection_version(folder?)?;
        let global = selection_version(global?)?;
        let (scope, expected) = match folder {
            Some(version) => (Some(workspace), Some(version)),
            None => (None, global),
        };
        let mut params = json!({"providerId": model.provider_id, "modelId": model.model_id});
        if let Some(cwd) = &scope {
            params["cwd"] = json!(cwd);
        }
        if let Some(expected) = expected {
            params["expectedVersion"] = json!(expected);
        }
        self.client.rpc("provider.select", params).await?;
        self.send(Update::ModelDefault {
            folder: scope,
            model: label.to_owned(),
        });
        Ok(())
    }

    async fn read_account(&mut self, provider_id: String) {
        self.account_read = None;
        match self.client.send("account.providers", json!({})).await {
            Ok(id) => self.account_read = Some((id, AccountRead::Providers(provider_id))),
            Err(error) => self.send(Update::Login(Err(error.to_string()))),
        }
    }

    async fn account_reply(&mut self, read: AccountRead, result: Result<Value, client::RpcError>) {
        let account = match read {
            AccountRead::Providers(provider_id) => {
                let request = async {
                    #[derive(Deserialize)]
                    #[serde(rename_all = "camelCase")]
                    struct Provider {
                        provider_id: String,
                    }
                    let value = result.map_err(|error| {
                        if app_error(&error) == Some("unknown_method") {
                            PLUGIN_MISSING.to_owned()
                        } else {
                            error.to_string()
                        }
                    })?;
                    let providers: Vec<Provider> = serde_json::from_value(value)
                        .map_err(|_| "Invalid account.providers response".to_owned())?;
                    if !providers
                        .iter()
                        .any(|entry| entry.provider_id == provider_id)
                    {
                        return Err(PLUGIN_MISSING.to_owned());
                    }
                    let id = self
                        .client
                        .send(
                            "account.status",
                            crate::login::target(ACCOUNT_NAMESPACE, &provider_id),
                        )
                        .await
                        .map_err(|error| error.to_string())?;
                    Ok(id)
                }
                .await;
                match request {
                    Ok(id) => self.account_read = Some((id, AccountRead::Status(provider_id))),
                    Err(message) => self.send(Update::Login(Err(message))),
                }
                return;
            }
            AccountRead::Status(provider_id) => {
                result.map_err(|error| error.to_string()).and_then(|value| {
                    let snapshot = serde_json::from_value(value)
                        .map_err(|_| "Invalid account.status response".to_owned())?;
                    Ok(self.adopt_account(&provider_id, snapshot))
                })
            }
        };
        self.send(Update::Login(account));
    }

    fn adopt_account(&mut self, provider_id: &str, snapshot: AccountStatus) -> Option<Account> {
        if provider_id == DIM_OAUTH_ID
            && (snapshot.account.is_none()
                || self
                    .expired_account
                    .as_ref()
                    .is_some_and(|expired| *expired != snapshot.generation))
        {
            self.clear_account_expiration();
        }
        snapshot.account.map(|account| Account {
            issuer: account.issuer,
            subject: crate::sanitize::safe(&account.subject),
            email: account.email.as_deref().map(crate::sanitize::safe),
            name: account.name.as_deref().map(crate::sanitize::safe),
        })
    }

    async fn account_status(&mut self, provider_id: &str) -> crate::Result<AccountStatus> {
        self.client
            .typed(
                "account.status",
                crate::login::target(ACCOUNT_NAMESPACE, provider_id),
            )
            .await
    }

    fn clear_account_expiration(&mut self) {
        self.account_expiration_request = None;
        if self.expired_account.take().is_some() {
            self.send(Update::DimSubscriptionExpired(None));
        }
    }

    async fn chatgpt_profiles(&mut self) {
        let profiles = self
            .client
            .typed("account.chatgpt.profiles", json!({}))
            .await
            .map_err(|error| error.to_string());
        self.send(Update::ChatGptProfiles(profiles));
    }

    fn login_event(&self, tag: u64, event: OauthEvent) {
        self.send(Update::Oauth {
            attempt: tag,
            event,
        });
    }

    async fn login_start(&mut self, start: OauthStart) {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Browser {
            attempt_id: String,
            authorization_url: String,
            expires_at: u64,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum BrowserStep {
            Browser(Browser),
            Migrated { migrated: bool },
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Device {
            attempt_id: String,
            verification_uri: String,
            verification_uri_complete: Option<String>,
            user_code: String,
        }
        self.login_cancel().await;
        let method = if start.device {
            crate::login::device_begin(&start.namespace)
        } else {
            crate::login::browser_begin(&start.namespace)
        };
        if !self.client.supports(&[&method]) {
            self.login_event(
                start.attempt,
                OauthEvent::Done(Err(Some(format!("This daemon does not offer {method}")))),
            );
            return;
        }
        let managed = start.namespace == ACCOUNT_NAMESPACE;
        let mut params = crate::login::target(&start.namespace, &start.provider_id);
        if managed {
            params["directory"] = json!(crate::login::account_directory());
            if let Some(email) = &start.email {
                params["email"] = json!(email);
            }
        }
        let mut listener = None;
        let attempt_id = if start.device {
            match self.client.typed::<Device>(&method, params).await {
                Ok(device) => {
                    self.login_event(
                        start.attempt,
                        OauthEvent::Device {
                            verification_uri: crate::sanitize::safe(&device.verification_uri),
                            verification_uri_complete: device
                                .verification_uri_complete
                                .map(|uri| crate::sanitize::safe(&uri)),
                            user_code: crate::sanitize::safe(&device.user_code),
                        },
                    );
                    Ok(device.attempt_id)
                }
                Err(error) => Err(error),
            }
        } else {
            let chatgpt = start.namespace == crate::login::CHATGPT_NAMESPACE;
            let local = std::env::var_os("SSH_CONNECTION").is_none()
                && std::env::var_os("SSH_TTY").is_none();
            let loopback = chatgpt || start.namespace == crate::login::GOOGLE_NAMESPACE;
            let capture = if loopback && local {
                crate::mcp::Capture::bind_ipv4("/auth/callback").await.ok()
            } else {
                None
            };
            if loopback {
                let Some(capture) = &capture else {
                    self.login_event(
                        start.attempt,
                        OauthEvent::Done(Err(Some(
                            "Sign in from a terminal on this computer.".into(),
                        ))),
                    );
                    return;
                };
                params["redirectUri"] = json!(capture.redirect_uri());
                if start.migrate_legacy {
                    params["migrateLegacy"] = json!(true);
                }
                if let Some(profile) = &start.profile_id {
                    params["profileId"] = json!(profile);
                }
            } else if managed {
                params["redirectUri"] = json!(self.options.redirect_uri);
            }
            match self.client.typed::<BrowserStep>(&method, params).await {
                Ok(BrowserStep::Migrated { migrated: true }) if start.migrate_legacy => {
                    self.login_event(start.attempt, OauthEvent::Exchanging);
                    let providers = self.providers().await;
                    self.send(Update::Providers(providers));
                    self.refresh_account_models(&start.provider_id, start.attempt, true)
                        .await;
                    return;
                }
                Ok(BrowserStep::Migrated { .. }) => {
                    self.login_event(
                        start.attempt,
                        OauthEvent::Done(Err(Some("Unexpected ChatGPT switch reply".into()))),
                    );
                    return;
                }
                Ok(BrowserStep::Browser(browser)) => {
                    let capture = if local && managed {
                        mcp::Capture::bind(&self.options.redirect_uri).await
                    } else {
                        capture
                    };
                    listener = capture.map(|capture| {
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |elapsed| elapsed.as_millis() as u64);
                        let deadline = tokio::time::Instant::now()
                            + Duration::from_millis(browser.expires_at.saturating_sub(now));
                        let callbacks = self.login_callbacks.0.clone();
                        let attempt_id = browser.attempt_id.clone();
                        tokio::spawn(async move {
                            let callback = tokio::select! {
                                callback = capture.receive() => callback,
                                _ = tokio::time::sleep_until(deadline) => Err("Sign-in expired".into()),
                            };
                            let _ = callbacks.send(McpCallback {
                                attempt_id,
                                callback,
                            });
                        })
                    });
                    let opened = local && crate::browser::open(&browser.authorization_url);
                    self.login_event(
                        start.attempt,
                        OauthEvent::Url {
                            url: crate::sanitize::safe(&browser.authorization_url),
                            opened,
                        },
                    );
                    Ok(browser.attempt_id)
                }
                Err(error) => Err(error),
            }
        };
        match attempt_id {
            Ok(attempt_id) => {
                self.login = Some(Login {
                    tag: start.attempt,
                    migrate_legacy: start.migrate_legacy,
                    provider_id: start.provider_id,
                    namespace: start.namespace,
                    attempt_id,
                    poll_at: start
                        .device
                        .then(|| tokio::time::Instant::now() + LOGIN_POLL),
                    listener,
                });
            }
            Err(error) => self.login_event(
                start.attempt,
                OauthEvent::Done(Err(Some(error.to_string()))),
            ),
        }
    }

    async fn login_cancel(&mut self) {
        if let Some(login) = self.login.take() {
            let _ = self
                .client
                .rpc(
                    &format!("{}.login.cancel", login.namespace),
                    crate::login::attempt(&login.namespace, &login.provider_id, &login.attempt_id),
                )
                .await;
        }
    }

    async fn login_callback(&mut self, callback: McpCallback) {
        let Some(login) = self.login.as_mut() else {
            return;
        };
        if login.attempt_id != callback.attempt_id {
            return;
        }
        match callback.callback {
            Ok((url, stream)) => self.login_complete(url, Some(stream)).await,
            Err(_) => login.listener = None,
        }
    }

    async fn login_complete(&mut self, callback: String, browser: Option<tokio::net::TcpStream>) {
        let Some(login) = self.login.take() else {
            return;
        };
        self.login_event(login.tag, OauthEvent::Exchanging);
        let mut params =
            crate::login::attempt(&login.namespace, &login.provider_id, &login.attempt_id);
        params["callbackUrl"] = json!(callback);
        let result = self
            .client
            .rpc(
                &format!("{}.login.browser.complete", login.namespace),
                params,
            )
            .await;
        if let Some(stream) = browser {
            answer_browser(stream, result.is_ok()).await;
        }
        match result {
            Ok(_) => self.login_done(login).await,
            Err(error) => {
                self.login_event(login.tag, OauthEvent::Done(Err(Some(error.to_string()))))
            }
        }
    }

    async fn poll_login(&mut self) {
        #[derive(Deserialize)]
        #[serde(tag = "status", rename_all = "lowercase")]
        enum State {
            Pending,
            Completed,
            Failed { error: String },
            Cancelled,
            Expired,
        }
        let Some(login) = self.login.take() else {
            return;
        };
        let status = self
            .client
            .typed::<State>(
                &format!("{}.login.status", login.namespace),
                crate::login::attempt(&login.namespace, &login.provider_id, &login.attempt_id),
            )
            .await;
        let failed = |error: String| OauthEvent::Done(Err(Some(error)));
        match status {
            Ok(State::Pending) => {
                let mut login = login;
                login.poll_at = Some(tokio::time::Instant::now() + LOGIN_POLL);
                self.login = Some(login);
            }
            Ok(State::Completed) => self.login_done(login).await,
            Ok(State::Failed { error }) => self.login_event(
                login.tag,
                failed(format!("Login failed: {}", crate::sanitize::safe(&error))),
            ),
            Ok(State::Cancelled) => self.login_event(login.tag, OauthEvent::Done(Err(None))),
            Ok(State::Expired) => {
                self.login_event(login.tag, failed("Login expired; start login again".into()))
            }
            Err(error) => self.login_event(login.tag, failed(error.to_string())),
        }
    }

    async fn login_done(&mut self, login: Login) {
        if login.provider_id == DIM_OAUTH_ID && login.namespace == ACCOUNT_NAMESPACE {
            self.clear_account_expiration();
        }
        if login.migrate_legacy {
            let providers = self.providers().await;
            self.send(Update::Providers(providers));
        }
        if matches!(
            login.namespace.as_str(),
            ACCOUNT_NAMESPACE | crate::login::CHATGPT_NAMESPACE | crate::login::GOOGLE_NAMESPACE
        ) {
            if login.poll_at.is_some() {
                self.login_event(login.tag, OauthEvent::Exchanging);
            }
            self.refresh_account_models(&login.provider_id, login.tag, true)
                .await;
        } else {
            self.login_event(login.tag, OauthEvent::Done(Ok(())));
        }
    }

    async fn refresh_account_models(&mut self, provider_id: &str, attempt: u64, after_login: bool) {
        let result = crate::login::refresh_models(&mut self.client, provider_id).await;
        self.login_event(
            attempt,
            OauthEvent::ModelsRefreshed {
                after_login,
                result,
            },
        );
    }

    async fn respond_question(
        &mut self,
        session_id: String,
        call: crate::question::Call,
        answers: Option<Vec<crate::question::Answer>>,
    ) {
        let params = crate::question::respond(&session_id, &call, answers.as_deref());
        match self.client.send(crate::question::RESPOND, params).await {
            Ok(id) => self.question_responses.push((id, session_id, call)),
            Err(error) => self.send(Update::QuestionReply {
                session_id,
                call,
                reply: crate::question::Reply::Failed(error.to_string()),
            }),
        }
    }

    async fn reply(
        &mut self,
        id: u64,
        result: Result<serde_json::Value, client::RpcError>,
    ) -> crate::Result<()> {
        if self
            .account_read
            .as_ref()
            .is_some_and(|(request, _)| *request == id)
        {
            let (_, read) = self.account_read.take().unwrap();
            self.account_reply(read, result).await;
            return Ok(());
        }
        if self.loop_request == Some(id) {
            self.loop_request = None;
            if !self.loop_stale {
                let active = result.as_ref().map_or(LoopCount::Unavailable, |reply| {
                    LoopCount::Known(
                        crate::loop_view::read_loops(reply)
                            .filter(crate::loop_view::Loop::is_live)
                            .count(),
                    )
                });
                if active != self.active_loops {
                    self.active_loops = active;
                    self.changed();
                }
            }
            return Ok(());
        }
        if let Some((request, picker)) = self.repository_request
            && request == id
        {
            self.repository_request = None;
            if let Ok(value) = result
                && let Ok(workspaces) = serde_json::from_value::<Vec<String>>(value)
                && !workspaces.is_empty()
            {
                self.send(Update::RepositoryWorkspaces { picker, workspaces });
            }
            return Ok(());
        }
        if self
            .account_expiration_request
            .as_ref()
            .is_some_and(|(request, _, _)| *request == id)
        {
            #[derive(Deserialize)]
            struct Reply {
                expiration: Option<Expiration>,
            }
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Expiration {
                #[serde(flatten)]
                generation: AccountGeneration,
                subscription_url: String,
            }
            let (_, deadline, confirmed) = self.account_expiration_request.take().unwrap();
            if let Ok(value) = result
                && let Ok(Reply {
                    expiration: Some(expiration),
                }) = serde_json::from_value(value)
                && Instant::now() < deadline
                && let Ok(Ok(current)) = tokio::time::timeout_at(
                    deadline.min(Instant::now() + Duration::from_millis(200)),
                    self.account_status(DIM_OAUTH_ID),
                )
                .await
                && Instant::now() < deadline
                && current.account.is_some()
                && current.generation == expiration.generation
                && confirmed.send(()).is_ok()
            {
                self.expired_account = Some(expiration.generation);
                self.send(Update::DimSubscriptionExpired(Some(
                    expiration.subscription_url,
                )));
            }
            return Ok(());
        }
        if let Some(index) = self
            .opening_reads
            .iter()
            .position(|(request, _)| *request == id)
        {
            let (_, kind) = self.opening_reads.remove(index);
            self.opening_reply(kind, result);
            return Ok(());
        }
        if self.owns_compaction(id) {
            self.compaction_reply(result);
            return Ok(());
        }
        if self
            .context_request
            .as_ref()
            .is_some_and(|(request, _)| *request == id)
        {
            let (_, report) = self
                .context_request
                .take()
                .expect("matched context request");
            let reading = result
                .map_err(|error| match app_error(&error) {
                    Some("context_not_configured") => {
                        "Context usage is known once a model has answered in this session"
                            .to_owned()
                    }
                    Some("context_usage_unavailable") => {
                        "Context usage will be available after the next model request".into()
                    }
                    Some("context_model_failed") => {
                        "Context usage needs the model's capabilities; select the model again"
                            .to_owned()
                    }
                    Some("unknown_method") => "This daemon does not track context usage".to_owned(),
                    _ => error.to_string(),
                })
                .and_then(|value| {
                    serde_json::from_value::<ContextUsage>(value)
                        .map_err(|error| format!("Invalid context usage reply: {error}"))
                });
            self.send(Update::Context(
                reading.as_ref().ok().map(ContextUsage::reading),
            ));
            if report {
                match reading {
                    Ok(usage) => {
                        let mut line = usage.describe();
                        let loaded = self
                            .task_history
                            .get(&self.default_branch)
                            .is_some_and(|history| history.done);
                        if let Some(cached) = self
                            .last_usage
                            .filter(|_| loaded)
                            .and_then(|usage| usage.percent())
                        {
                            line.push_str(" · last request cached ");
                            line.push_str(&cached);
                        }
                        if self.methods.contains("session.context.totals")
                            && let Ok(totals) = self
                                .client
                                .typed::<dim_agent_types::SessionUsageSummary>(
                                    "session.context.totals",
                                    json!({"sessionId": self.session_id}),
                                )
                                .await
                        {
                            line.push('\n');
                            line.push_str(&describe_session_totals(&totals));
                        }
                        self.report(line, false);
                    }
                    Err(error) => self.report(error, true),
                }
            }
            return Ok(());
        }
        if self
            .catalog_request
            .as_ref()
            .is_some_and(|(request, ..)| *request == id)
        {
            let (_, id, paged, scope, show_acp) = self
                .catalog_request
                .take()
                .expect("matched catalog request");
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Page {
                sessions: Vec<SessionSummary>,
                next_cursor: Option<String>,
            }
            let result = result.map_err(|error| error.to_string()).and_then(|value| {
                let (mut sessions, next_cursor) = if paged {
                    let page: Page = serde_json::from_value(value)
                        .map_err(|error| format!("Invalid catalog reply: {error}"))?;
                    (page.sessions, page.next_cursor)
                } else {
                    let sessions: Vec<SessionSummary> = serde_json::from_value(value)
                        .map_err(|error| format!("Invalid summaries reply: {error}"))?;
                    (sessions, None)
                };
                if !paged {
                    sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
                    let workspace = self.options.workspace().as_str();
                    sessions.retain(|session| match &scope {
                        SessionsScope::Local(None) => session.cwd == workspace,
                        SessionsScope::Local(Some(workspaces)) => workspaces.contains(&session.cwd),
                        SessionsScope::All => true,
                    });
                    sessions.retain(|session| {
                        if session.origin.as_deref() == Some("acp") {
                            show_acp
                        } else {
                            session.preview.is_some()
                        }
                    });
                }
                Ok((
                    sessions
                        .into_iter()
                        .map(|session| SessionItem {
                            id: session.session_id,
                            title: session.title,
                            preview: session.preview,
                            cwd: session.cwd,
                            updated_at: session.updated_at,
                            model: session.model.model_id,
                            origin: session.origin,
                            closed: session.closed,
                        })
                        .collect(),
                    next_cursor,
                ))
            });
            self.send(Update::Sessions { id, paged, result });
            return Ok(());
        }
        if let Some((request, _)) = &self.active_sessions_request
            && *request == id
        {
            let (_, request_id) = self
                .active_sessions_request
                .take()
                .expect("matched active sessions request");
            let result = match result {
                Ok(value) => match serde_json::from_value::<Vec<crate::devices::Session>>(value) {
                    Ok(sessions) => Ok(sessions
                        .into_iter()
                        .map(|session| crate::model::session::ActiveSessionItem {
                            id: session.session_id,
                            title: session.title,
                            cwd: session.cwd,
                            running: session.running,
                            updated_at: session.updated_at,
                        })
                        .collect()),
                    Err(error) => Err(crate::model::session::ActiveSessionsError::Failed(format!(
                        "Invalid active sessions reply: {error}"
                    ))),
                },
                Err(error) if error.code == -32601 => {
                    Err(crate::model::session::ActiveSessionsError::Unsupported)
                }
                Err(error) => Err(crate::model::session::ActiveSessionsError::Failed(
                    error.to_string(),
                )),
            };
            self.send(Update::ActiveSessions {
                id: request_id,
                result,
            });
            return Ok(());
        }
        if let Some(index) = self
            .question_responses
            .iter()
            .position(|(request, _, _)| *request == id)
        {
            let (_, session_id, call) = self.question_responses.remove(index);
            let reply = crate::question::reply(&result);
            if session_id == self.session_id && reply == crate::question::Reply::Accepted {
                self.projection.questions.remove(&call);
                self.changed();
            }
            self.send(Update::QuestionReply {
                session_id,
                call,
                reply,
            });
            return Ok(());
        }
        if self.members.owns(id) {
            self.member_reply(id, result).await;
            return Ok(());
        }
        if self
            .task_history_request
            .as_ref()
            .is_some_and(|request| request.id == id)
        {
            return self.task_history_reply(result).await;
        }
        if self.task_stops.as_ref().is_some_and(|batch| {
            batch
                .request
                .as_ref()
                .is_some_and(|(request, _, _)| *request == id)
        }) {
            self.task_stop_reply(result);
            return Ok(());
        }
        if self
            .workflow
            .request
            .as_ref()
            .is_some_and(|request| request.id == id)
        {
            self.workflow_reply(result);
            return Ok(());
        }
        if let Some(index) = self
            .workflow
            .controls
            .iter()
            .position(|control| control.id == id)
        {
            self.workflow_control_reply(index, result);
            return Ok(());
        }
        if self
            .output_request
            .is_some_and(|(request, _)| request == id)
        {
            let (_, current) = self.output_request.take().expect("matched output request");
            if current && let Some(output) = &mut self.output {
                #[derive(Deserialize)]
                struct Reply {
                    text: String,
                }
                let (text, state) = match result {
                    Ok(value) => match serde_json::from_value::<Reply>(value) {
                        Ok(reply) => (Some(reply.text), TaskOutputState::Live),
                        Err(_) => (
                            None,
                            TaskOutputState::ReadError(
                                "Invalid session.exec.output response".into(),
                            ),
                        ),
                    },
                    Err(error) => (
                        None,
                        match app_error(&error) {
                            Some("exec_task_unknown") => TaskOutputState::Unavailable,
                            Some("unknown_method") => TaskOutputState::Unsupported,
                            _ => TaskOutputState::ReadError(error.to_string()),
                        },
                    ),
                };
                output.poll_at = matches!(&state, TaskOutputState::Live)
                    .then(|| tokio::time::Instant::now() + OUTPUT_INTERVAL);
                let target = output.target.clone();
                self.send(Update::TaskOutput {
                    projection_id: self.projection_id,
                    target,
                    text,
                    state,
                });
            }
            return Ok(());
        }
        if let Some(index) = self
            .compact_requests
            .iter()
            .position(|request| *request == id)
        {
            self.compact_requests.remove(index);
            if let Some(reply) = compact_reply(result) {
                self.send(Update::Compacted(reply));
            }
            return Ok(());
        }
        if let Some(index) = self.shell_stops.iter().position(|stop| *stop == id) {
            self.shell_stops.remove(index);
            if let Err(error) = result {
                self.send(Update::Notice(format!("Shell stop: {error}")));
            } else if let Some(ShellState::Detached { poll_at, .. }) = &mut self.shell {
                *poll_at = Instant::now();
            }
            return Ok(());
        }
        if self.shell_list_request == Some(id) {
            self.shell_list_request = None;
            if let Some(ShellState::Detached { .. }) = &self.shell {
                match result {
                    Ok(value) => match serde_json::from_value::<ShellList>(value) {
                        Ok(list)
                            if self.shell.as_ref().is_some_and(|shell| {
                                list.runs.iter().any(|run| run.run_id == shell.run_id())
                            }) =>
                        {
                            if let Some(ShellState::Detached { poll_at, .. }) = &mut self.shell {
                                *poll_at = Instant::now() + SHELL_LIST_INTERVAL;
                            }
                        }
                        Ok(_) => {
                            if let Some(ShellState::Detached {
                                branch_id,
                                private: false,
                                after_seq,
                                ..
                            }) = &self.shell
                            {
                                let branch_id = branch_id.clone();
                                let after =
                                    self.cursors.get(&branch_id).copied().unwrap_or(*after_seq);
                                match self
                                    .catch_up_branch(&self.session_id.clone(), &branch_id, after)
                                    .await
                                {
                                    Ok(_) => {}
                                    Err(error) if client::is_reconnectable_error(&error) => {
                                        return Err(error);
                                    }
                                    Err(_) => {}
                                }
                            }
                            if let Some(shell) = self.shell.take() {
                                self.send(Update::ShellDone {
                                    run_id: shell.run_id().to_owned(),
                                    result: Err("App Server connection closed".into()),
                                });
                            }
                        }
                        Err(_) => {
                            if let Some(shell) = self.shell.take() {
                                self.send(Update::ShellDone {
                                    run_id: shell.run_id().to_owned(),
                                    result: Err("App Server connection closed".into()),
                                });
                            }
                        }
                    },
                    Err(error) => {
                        if client::is_shutdown_rpc_error(&error) {
                            return Err(error.into());
                        }
                        if let Some(shell) = self.shell.take() {
                            self.send(Update::ShellDone {
                                run_id: shell.run_id().to_owned(),
                                result: Err("App Server connection closed".into()),
                            });
                        }
                    }
                }
            }
            return Ok(());
        }
        if matches!(&self.shell, Some(ShellState::Request { id: request, .. }) if *request == id) {
            let run_id = self.shell.take().expect("shell run").run_id().to_owned();
            let result = result
                .map_err(|error| match app_error(&error) {
                    Some("operation_interrupted") => {
                        format!("{error}; the command may still be running")
                    }
                    _ => error.to_string(),
                })
                .and_then(|value| {
                    serde_json::from_value(value).map_err(|_| "Invalid shell.run reply".to_owned())
                });
            self.send(Update::ShellDone { run_id, result });
        }
        Ok(())
    }

    fn apply(&mut self, branch_id: &str, event: Event) {
        self.fold(branch_id, event, false);
    }

    fn replay(&mut self, branch_id: &str, event: Event) {
        self.fold(branch_id, event, true);
    }

    fn fold(&mut self, branch_id: &str, event: Event, replayed: bool) {
        if let EventContent::InputConsumed(data) = &event.content
            && branch_id != ROOT_BRANCH_ID
            && let Some(history) = self.task_history.get_mut(branch_id)
        {
            history.consumed.insert(data.input_id.clone());
        }
        if let EventContent::Configuration(configuration) = &event.content {
            if self
                .line_configurations
                .get(branch_id)
                .is_none_or(|known| known.sequence < event.sequence)
            {
                self.line_configurations.insert(
                    branch_id.to_owned(),
                    LineConfiguration {
                        sequence: event.sequence,
                        configuration: configuration.clone(),
                    },
                );
            }
            if branch_id == self.default_branch && event.sequence > self.model_through {
                self.model_through = event.sequence;
                self.model = Some(configuration.clone());
                self.send(Update::Ready(configuration.clone()));
            }
        }
        self.discover_task_branches(&event);
        let captured = if self.report_available()
            && (branch_id == self.focus || self.side.as_deref() == Some(branch_id))
        {
            crate::report::Captured::event(&event)
        } else {
            None
        };
        let inline_report = captured.as_ref().is_some_and(|error| {
            matches!(error.operation, crate::report::Operation::ModelGeneration)
        });
        let mut inline_shown = false;
        if let Some(line) = self.lines.get_mut(branch_id)
            && event.sequence > line.cursor
        {
            line.cursor = event.sequence;
            let previous_rows = line.projection.rows().len();
            match replayed {
                true => line.projection.replay(branch_id, &event),
                false => line.projection.apply(branch_id, &event),
            }
            inline_shown = inline_report && line.projection.mark_reportable_error(previous_rows);
        }
        let cursor = self.cursors.entry(branch_id.to_owned()).or_default();
        if event.sequence <= *cursor {
            if replayed {
                self.projection.line_event(branch_id, &event);
            }
            return;
        }
        *cursor = event.sequence;
        self.discover_workflow(branch_id, &event);
        if branch_id == self.default_branch
            && let EventContent::PermissionChanged(data) = &event.content
        {
            self.opening_reads
                .retain(|(_, kind)| !matches!(kind, OpeningRead::Permissions { .. }));
            self.permissions_pending = false;
            self.send(Update::Permissions(Ok(data.policy.clone())));
        }
        if branch_id == self.default_branch
            && matches!(
                event.content,
                EventContent::Compaction(_) | EventContent::CompactionSummary(_)
            )
        {
            self.context_stale = true;
        }
        if branch_id == self.default_branch
            && let EventContent::ModelUsage(data) = &event.content
        {
            self.last_usage = Some(LastUsage {
                prompt_tokens: tokens(data.usage.prompt_tokens),
                cache_read_tokens: data.usage.cache_read_tokens.map(tokens),
            });
        }
        let previous_rows = self.projection.rows().len();
        match replayed {
            true => self.projection.replay(branch_id, &event),
            false => self.projection.apply(branch_id, &event),
        }
        if let Some(error) = captured
            && (!inline_report
                || self.projection.mark_reportable_error(previous_rows)
                || inline_shown)
        {
            self.reportable(error, false);
        }
        if let EventContent::Input(data) = &event.content
            && data.user.is_none()
            && let Some(parsed) = data.blocks.iter().find_map(|block| {
                let dim_agent_types::InputBlock::Raw { text, .. } = block;
                crate::model::shell::ShellRun::parse(text)
            })
        {
            match &mut self.shell {
                Some(ShellState::Request {
                    branch_id: sb,
                    command,
                    private: false,
                    after_seq,
                    recorded_seq,
                    ..
                }) if sb == branch_id
                    && command == &parsed.command
                    && event.sequence > *after_seq =>
                {
                    *recorded_seq = Some(event.sequence);
                }
                Some(ShellState::Detached {
                    branch_id: sb,
                    command,
                    private: false,
                    after_seq,
                    ..
                }) if sb == branch_id
                    && command == &parsed.command
                    && event.sequence > *after_seq =>
                {
                    let run_id = self.shell.take().expect("shell").run_id().to_owned();
                    self.shell_list_request = None;
                    self.send(Update::ShellDone {
                        run_id,
                        result: Ok(recorded_shell_result(event.sequence)),
                    });
                    self.publish();
                    return;
                }
                _ => {}
            }
        }
        if let EventContent::ExecEnded(data) = &event.content
            && self.output.as_ref().is_some_and(|output| {
                output.target.branch_id == branch_id && output.target.task_id == data.task_id
            })
        {
            self.watch_task_output(None);
            self.publish();
            return;
        }
        self.changed();
    }

    fn shell_poll_at(&self) -> Option<Instant> {
        if self.shell_list_request.is_some() {
            return None;
        }
        match &self.shell {
            Some(ShellState::Detached { poll_at, .. }) => Some(*poll_at),
            _ => None,
        }
    }

    async fn poll_detached_shell(&mut self) -> crate::Result<()> {
        if self.session_id.is_empty() || !matches!(self.shell, Some(ShellState::Detached { .. })) {
            return Ok(());
        }
        let id = self
            .client
            .send("shell.list", json!({"sessionId": self.session_id}))
            .await?;
        self.shell_list_request = Some(id);
        if let Some(ShellState::Detached { poll_at, .. }) = &mut self.shell {
            *poll_at = Instant::now() + SHELL_LIST_INTERVAL;
        }
        Ok(())
    }

    fn watch_task_output(&mut self, target: Option<TaskTarget>) {
        if let Some((_, current)) = &mut self.output_request {
            *current = false;
        }
        self.output = target.map(|target| OutputWatch {
            target,
            poll_at: Some(tokio::time::Instant::now()),
        });
    }

    async fn poll_task_output(&mut self) -> crate::Result<()> {
        let output = self
            .output
            .as_mut()
            .expect("a visible output detail schedules the read");
        let id = self
            .client
            .send(
                "session.exec.output",
                json!({
                    "sessionId": self.session_id, "branchId": output.target.branch_id,
                    "taskId": output.target.task_id,
                }),
            )
            .await?;
        output.poll_at = None;
        self.output_request = Some((id, true));
        Ok(())
    }

    fn line_views(&self) -> Vec<LineView> {
        let running = |id: &str| self.task_history.get(id).and_then(|branch| branch.running);
        let mut lines = vec![LineView {
            id: ROOT_BRANCH_ID.into(),
            parent: None,
            title: None,
            purpose: String::new(),
            state: LineState::Main,
            running: running(ROOT_BRANCH_ID),
            branch_point: None,
            cut: None,
        }];
        lines.extend(
            self.projection
                .line_views()
                .iter()
                .cloned()
                .map(|mut line| {
                    line.running = running(&line.id);
                    if line.state == LineState::Waiting && line.running == Some(true) {
                        line.state = LineState::Working;
                    }
                    line
                }),
        );
        lines
    }

    async fn set_default_line(
        &mut self,
        session_id: String,
        projection_id: u64,
        branch_id: String,
    ) {
        if !self.attached(&session_id, projection_id) {
            self.send(Update::Notice(
                "Session attachment changed; reopen the lines before choosing one".into(),
            ));
            return;
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Reply {
            default_branch_id: String,
        }
        match self
            .client
            .typed::<Reply>(
                "session.branch_set_default",
                json!({"sessionId": self.session_id, "branchId": branch_id.clone()}),
            )
            .await
        {
            Ok(reply) => {
                self.default_branch = reply.default_branch_id;
                self.moves += 1;
                self.continue_on_line().await;
            }
            Err(error) => self.send(Update::LineRefusal {
                projection_id,
                branch_id,
                text: error.to_string(),
            }),
        }
    }

    async fn continue_on_line(&mut self) {
        self.side = None;
        self.reset_inherited();
        self.directory_request = None;
        self.last_usage = None;
        self.context_request = None;
        self.model_through = 0;
        self.model = None;
        self.unreadable_line = None;
        self.adopt_default_model().await;
        self.send(Update::PermissionsUnknown);
        self.permissions_pending = self.client.supports(&permission::PRESET_METHODS);
        self.focus_line(self.default_branch.clone()).await;
        self.request_default_permissions(true).await;
        let line = self.default_branch.clone();
        self.request_context(false, &line).await;
    }

    async fn line_configuration(
        &mut self,
        line: &str,
        through: Option<u64>,
    ) -> Option<(u64, Option<Configuration>)> {
        let reported = self.unreadable_line.as_deref() == Some(line);
        if !self.client.offers("session.model.get") {
            if !reported {
                self.unreadable_line = Some(line.to_owned());
                self.send(Update::Notice(format!(
                    "Configuration: this server cannot read line {line}"
                )));
            }
            return None;
        }
        match dim_client::configuration::adopted(&mut self.client, &self.session_id, line, through)
            .await
        {
            Ok(adopted) => Some(adopted),
            Err(error) => {
                if !reported {
                    self.unreadable_line = Some(line.to_owned());
                    self.send(Update::Notice(format!("Configuration: {error}")));
                }
                None
            }
        }
    }

    async fn focus_line(&mut self, line: String) {
        if line != ROOT_BRANCH_ID && !self.task_history.contains_key(&line) {
            self.send(Update::Notice(format!("No line {line} in this session")));
            return;
        }
        if line != ROOT_BRANCH_ID && self.projection.creation_failed(&line) {
            self.send(Update::Notice(format!("Line creation failed: {line}")));
            return;
        }
        self.following_default = line == self.default_branch;
        self.focus_reset_revision += 1;
        if line == ROOT_BRANCH_ID {
            self.root_projection();
        } else {
            self.line_projection(&line);
        }
        if self.focus != line {
            self.focus = line;
            self.reset_loops();
        }
        self.side = None;
        self.begin_inherited();
        self.publish();
        if self.focus != ROOT_BRANCH_ID && self.client.supports(&["session.branch.get"]) {
            match self
                .client
                .typed::<dim_client::wire::BranchEntry>(
                    "session.branch.get",
                    json!({"sessionId":self.session_id,"branchId":self.focus}),
                )
                .await
            {
                Ok(entry) => {
                    self.projection.directory(&entry);
                    self.publish();
                }
                Err(error) => self.send(Update::Notice(format!("Branch details: {error}"))),
            }
        }
    }

    async fn last_assistant_message(&mut self) -> crate::Result<Option<String>> {
        let branch = self.focus.clone();
        if let Some(text) = self.assistant_message_in(&branch, None, None).await? {
            return Ok(Some(text));
        }
        if self.focus != self.default_branch || self.default_branch == ROOT_BRANCH_ID {
            return Ok(None);
        }
        let (segments, reaches_root) = self.ancestor_chain().unwrap_or_default();
        let deadline = Instant::now() + INHERITED_TIMEOUT;
        for spec in segments {
            if let Some(text) = self
                .assistant_message_in(&spec.branch_id, Some(spec.cut), Some(deadline))
                .await?
            {
                return Ok(Some(text));
            }
        }
        if !reaches_root {
            return Err("Could not copy: earlier branch history is incomplete.".into());
        }
        Ok(None)
    }

    async fn assistant_message_in(
        &mut self,
        branch: &str,
        through: Option<u64>,
        deadline: Option<Instant>,
    ) -> crate::Result<Option<String>> {
        let mut window = match through {
            Some(cut) => dim_client::window::Window::through(cut),
            None => dim_client::window::Window::default(),
        };
        let (display, mode) = self.history_read();
        let mode = match mode {
            dim_client::window::DisplayMode::Tail => dim_client::window::DisplayMode::Legacy,
            mode => mode,
        };
        let indexed = mode.is_transcript();
        let mut turn = Vec::new();
        loop {
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Err("Could not copy: earlier history read timed out.".into());
            }
            let params = window.params_with_display(&self.session_id, branch, mode);
            let method = if display {
                "session.history.display"
            } else {
                "session.history"
            };
            let id = self.client.send(method, params).await?;
            let value = match deadline {
                Some(deadline) => {
                    match tokio::time::timeout_at(deadline, self.client.response(id)).await {
                        Ok(result) => result?,
                        Err(_) => {
                            return Err("Could not copy: earlier history read timed out.".into());
                        }
                    }
                }
                None => self.client.response(id).await?,
            };
            let (page, at_start): (dim_client::wire::HistoryWindow, bool) = if display {
                let page: dim_client::wire::DisplayPage = serde_json::from_value(value)?;
                let at_start = indexed && page.done();
                (page.into(), at_start)
            } else {
                (serde_json::from_value(value)?, false)
            };
            let before = page.next(window.before, window.through)?;
            for value in page.events.into_iter().rev() {
                let event: Event = serde_json::from_value(value)?;
                match &event.content {
                    EventContent::Text(_)
                    | EventContent::ToolUse(_)
                    | EventContent::ModelEnd(_) => turn.push(event),
                    EventContent::TurnEnd(_)
                        if let Some(text) = Self::assistant_in_turn(branch, &mut turn) =>
                    {
                        return Ok(Some(text));
                    }
                    _ => {}
                }
            }
            let Some(before) = before.filter(|_| !at_start) else {
                return Ok(Self::assistant_in_turn(branch, &mut turn));
            };
            window = dim_client::window::Window::earlier(before, page.through);
        }
    }

    fn assistant_in_turn(branch: &str, reversed: &mut Vec<Event>) -> Option<String> {
        let mut projection = Projection::for_branch(branch);
        for event in reversed.drain(..).rev() {
            projection.replay(branch, &event);
        }
        projection
            .rows()
            .iter()
            .rev()
            .find(|row| {
                row.kind == crate::model::view::RowKind::AssistantMessage
                    && !row.text.trim().is_empty()
            })
            .map(|row| row.text.clone())
    }

    fn shown(&self) -> &Projection {
        self.projection_on(&self.focus)
    }

    fn projection_on(&self, branch: &str) -> &Projection {
        self.lines
            .get(branch)
            .filter(|_| branch != ROOT_BRANCH_ID)
            .map_or(&self.projection, |line| &line.projection)
    }

    fn changed(&mut self) {
        self.publish_at
            .get_or_insert_with(|| tokio::time::Instant::now() + PUBLISH_INTERVAL);
    }

    fn publish(&mut self) {
        self.publish_at = None;
        self.retired_inputs.retain(|id, _| {
            self.projection.held_input(id).is_some()
                || self
                    .lines
                    .values()
                    .any(|line| line.projection.held_input(id).is_some())
        });
        let mut snapshot = self.shown().snapshot();
        snapshot.active_loops = self.active_loops;
        snapshot.lines = self.line_views();
        snapshot.unread_lines = snapshot
            .lines
            .iter()
            .filter(|line| {
                self.task_history
                    .get(&line.id)
                    .is_some_and(|history| history.latest_reply > history.seen_reply)
            })
            .map(|line| line.id.clone())
            .collect();
        snapshot.side = self.side.as_ref().and_then(|id| {
            let line = snapshot.lines.iter().find(|line| &line.id == id)?;
            Some(SideLine {
                id: id.clone(),
                title: line.title.clone(),
                purpose: line.purpose.clone(),
                state: line.state.clone(),
                rows: self
                    .lines
                    .get(id)
                    .map_or_else(Vec::new, |line| line.projection.rows().to_vec()),
            })
        });
        snapshot.default_branch_id = self.default_branch.clone();
        snapshot.focus = self.focus.clone();
        snapshot.focus_reset_revision = self.focus_reset_revision;
        snapshot.main_topic = self.projection.first_message();
        if self.focus == self.default_branch
            && let Some(inherited) = &self.inherited
        {
            let mut rows: Vec<_> = inherited.rows().cloned().collect();
            if !rows.is_empty() {
                rows.append(&mut snapshot.rows);
                snapshot.rows = rows;
                snapshot.main_topic = inherited
                    .rows()
                    .find(|row| row.kind == crate::model::view::RowKind::UserMessage)
                    .map(|row| row.text.clone())
                    .or(snapshot.main_topic);
            }
        }
        snapshot.session_title = self.session_title.clone();
        if self.focus != ROOT_BRANCH_ID {
            snapshot.approvals = self.projection.approvals();
            snapshot.questions = self.projection.questions();
            snapshot.tasks = self.projection.tasks().to_vec();
        }
        snapshot.session_id = self.session_id.clone();
        snapshot.projection_id = self.projection_id;
        snapshot.stream_revision = self.stream_revision;
        let shown = self.task_history.get(&self.focus);
        let window_complete = shown.is_some_and(|branch| branch.window_complete);
        let holding = self.focus == self.default_branch
            && self
                .inherited
                .as_mut()
                .is_some_and(InheritedHistory::hold_history);
        snapshot.history_complete = window_complete && !holding;
        if window_complete
            && !holding
            && self.focus == self.default_branch
            && let Some(inherited) = &mut self.inherited
        {
            inherited.settle_first_frame();
        }
        snapshot.window_error = shown.and_then(|branch| branch.window_error.clone());
        snapshot.earlier = self.earlier_view();
        snapshot.task_history_loading = self
            .task_history
            .values()
            .filter(|branch| !branch.done && branch.error.is_none())
            .count();
        snapshot.task_history_errors = self
            .task_history
            .iter()
            .filter_map(|(id, branch)| branch.error.as_ref().map(|error| format!("{id}: {error}")))
            .collect();
        snapshot.task_history_errors.sort();
        snapshot.workflow = self
            .workflow
            .inventory(self.client.supports(&["workflow.status"]));
        snapshot.workflow_control = self.client.supports(&["workflow.control"]);
        snapshot.branch_create_title = self
            .client
            .offers(crate::model::session::BRANCH_CREATE_TITLE_FEATURE);
        self.send(Update::Snapshot(Box::new(snapshot)));
        self.publish_member();
    }

    fn send(&self, update: Update) {
        let _ = self.updates.send(update);
    }
    fn fail(&self, error: crate::Error) {
        if self.startup_pending {
            self.send(Update::StartupFailed {
                message: client::startup_failure_text(&error),
                resumable: client::resume_can_succeed(&error),
            });
        } else {
            self.send(Update::Failed(error.to_string()));
        }
    }
}

pub(crate) async fn answer_browser(mut stream: tokio::net::TcpStream, completed: bool) {
    use tokio::io::AsyncWriteExt;
    let page = if completed {
        "Sign-in completed. You can close this window."
    } else {
        "Return to the terminal to continue sign-in."
    };
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{page}",
        page.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
}

fn group(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn model_outcome(
    metadata: Option<&crate::wire::CatalogPreferences>,
    listed_by: &str,
) -> ModelOutcome {
    let Some(metadata) = metadata else {
        return ModelOutcome::Unidentified;
    };
    let Some(identification) = metadata.identification.as_ref() else {
        return ModelOutcome::Unidentified;
    };
    if identification.rule == "ambiguous" {
        return ModelOutcome::Ambiguous {
            candidates: identification
                .candidates
                .iter()
                .map(|candidate| format!("{}/{}", candidate.provider_id, candidate.model_id))
                .collect(),
        };
    }
    ModelOutcome::Identified {
        provider_id: metadata
            .matched_provider_id
            .as_deref()
            .unwrap_or(listed_by)
            .to_owned(),
        model_id: metadata.matched_model_id.clone().unwrap_or_default(),
        inferred: identification.rule == "merge",
    }
}

fn effort_choices(
    capabilities: &dim_agent_types::CatalogCapabilities,
    reasoning: Option<&dim_agent_types::ModelReasoning>,
) -> (Vec<String>, Option<String>) {
    let Some(reasoning) = reasoning else {
        return (Vec::new(), None);
    };
    if !reasoning.supported || !capabilities.reasoning {
        return (Vec::new(), None);
    }
    let efforts = reasoning.offered_efforts();
    let default = reasoning
        .effort
        .clone()
        .filter(|effort| efforts.iter().any(|option| option == effort));
    (efforts, default)
}

pub(crate) async fn adopt_startup(
    client: &mut Client,
    options: &Options,
    session_id: &str,
    branch: &str,
) -> crate::Result<Option<crate::wire::AutoCompactWindowElevation>> {
    if options.startup.is_none() && options.effort.is_none() && options.model.is_none() {
        return Ok(None);
    }
    let mut params = json!({"sessionId":session_id,"branchId":branch});
    if let Some(startup) = &options.startup {
        params["startup"] = startup.clone();
    }
    if let Some(model) = &options.model {
        params["modelId"] = json!(model);
    }
    if let Some(provider) = &options.provider {
        params["providerId"] = json!(provider);
    }
    if let Some(preferences) = options.creation_preferences() {
        params["modelPreferences"] = preferences;
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Updated {
        #[serde(default)]
        auto_compact_window_elevation: Option<crate::wire::AutoCompactWindowElevation>,
    }
    let updated: Updated = client
        .typed("session.model.update", params)
        .await
        .map_err(|error| {
            client::resume_failure(
                "Cannot adopt startup configuration for resumed Session",
                error,
            )
        })?;
    Ok(updated.auto_compact_window_elevation)
}

fn selection_version(reply: serde_json::Value) -> crate::Result<Option<u32>> {
    #[derive(Deserialize)]
    struct Selection {
        version: u32,
    }
    #[derive(Deserialize)]
    struct Current {
        selection: Option<Selection>,
    }
    let current: Current =
        serde_json::from_value(reply).map_err(|_| "Invalid provider.selection response")?;
    Ok(current.selection.map(|selection| selection.version))
}

pub(crate) async fn clear_model_preferences(
    client: &mut Client,
    provider_id: &str,
    model_id: &str,
    expected_version: u32,
) -> crate::Result<()> {
    client.rpc("provider.preferences.update", json!({
        "providerId": provider_id, "modelId": model_id, "expectedVersion": expected_version,
        "patch": {"reasoningEffort": {"action": "clear"}, "serviceTier": {"action": "clear"}}
    })).await?;
    Ok(())
}

pub(crate) async fn clear_saved_model_preferences(
    client: &mut Client,
    provider_id: &str,
    model_id: &str,
) -> crate::Result<()> {
    let snapshot: ProviderManagement = client
        .typed(
            "provider.management",
            json!({"providerId": provider_id, "modelId": model_id}),
        )
        .await?;
    let version = snapshot
        .providers
        .into_iter()
        .next()
        .ok_or("Provider management entry is missing")?
        .info
        .version
        .ok_or("Provider catalog must be refreshed before editing preferences")?;
    clear_model_preferences(client, provider_id, model_id, version).await
}

pub(crate) enum LimitTarget {
    Model(String),
    Missing,
}

pub(crate) async fn declare_model_limits(
    client: &mut Client,
    provider_id: &str,
    target: LimitTarget,
    context_window: u64,
    max_output_tokens: u64,
) -> crate::Result<()> {
    let mut params = json!({"providerId": provider_id});
    if let LimitTarget::Model(model_id) = &target {
        params["modelId"] = json!(model_id);
    }
    let snapshot: ProviderCatalogSnapshot = client.typed("provider.catalog", params).await?;
    let catalog = snapshot
        .catalog
        .ok_or("Provider catalog must be refreshed before declaring model limits")?;
    let mut version = catalog.version;
    let targets: Vec<(String, Vec<String>)> = match target {
        LimitTarget::Model(model) => vec![(
            model,
            vec!["contextWindow".into(), "maxOutputTokens".into()],
        )],
        LimitTarget::Missing => {
            let disabled = catalog.disabled_model_ids;
            catalog
                .models
                .into_iter()
                .filter(|model| {
                    crate::limits_undeclared(
                        &model.missing_limits,
                        model.unavailable_reason.as_deref(),
                        disabled.contains(&model.id),
                    )
                })
                .map(|model| (model.id, model.missing_limits))
                .collect()
        }
    };
    for (model_id, missing) in targets {
        #[derive(Deserialize)]
        struct Edited {
            version: u32,
        }
        let mut edit = serde_json::Map::new();
        for field in missing {
            match field.as_str() {
                "contextWindow" => {
                    edit.insert("contextWindow".into(), json!(context_window));
                }
                "maxOutputTokens" => {
                    edit.insert("maxOutputTokens".into(), json!(max_output_tokens));
                }
                _ => {}
            }
        }
        let edited: Edited = client
            .typed(
                "provider.models.edit",
                json!({
                    "providerId": provider_id,
                    "expectedVersion": version,
                    "modelId": model_id,
                    "edit": edit,
                    "reply": "summary",
                }),
            )
            .await
            .map_err(|error| match client::app_error(&error) {
                Some("provider_conflict") if !error.to_string().contains("reread") => {
                    format!("{error}; reread before retrying").into()
                }
                _ => error,
            })?;
        version = edited.version;
    }
    Ok(())
}

fn no_session(error: &crate::Error) -> String {
    match error.downcast_ref::<client::RpcError>().and_then(app_error) {
        Some("provider_failed") => NO_SESSION.to_owned(),
        _ => format!("{error}. {NO_SESSION}"),
    }
}

fn app_error(error: &client::RpcError) -> Option<&str> {
    error
        .data
        .as_ref()
        .and_then(|data| data.get("appError"))
        .and_then(serde_json::Value::as_str)
}

fn compact_reply(result: Result<serde_json::Value, client::RpcError>) -> Option<CompactReply> {
    #[derive(Deserialize)]
    #[serde(tag = "status", rename_all = "snake_case")]
    enum Reply {
        Completed {},
        Skipped {
            #[serde(rename = "reason")]
            _reason: String,
        },
    }
    match result {
        Ok(value) => match serde_json::from_value::<Reply>(value) {
            Ok(Reply::Completed { .. } | Reply::Skipped { .. }) => None,
            Err(_) => Some(CompactReply::Failed(
                "Invalid session.context.compact response".into(),
            )),
        },
        Err(error) => match app_error(&error) {
            Some("unknown_method") => Some(CompactReply::Unsupported),
            Some("compaction_failed" | "compaction_cancelled") => None,
            _ => Some(CompactReply::Failed(error.message)),
        },
    }
}

fn scope_cwd(workspace: &str, scope: &SessionsScope) -> Option<serde_json::Value> {
    match scope {
        SessionsScope::Local(None) => Some(json!(workspace)),
        SessionsScope::Local(Some(workspaces)) => Some(json!(workspaces)),
        SessionsScope::All => None,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionSummary {
    session_id: String,
    cwd: String,
    model: ModelId,
    updated_at: u64,
    #[serde(default)]
    preview: Option<String>,
    title: Option<String>,
    #[serde(default)]
    origin: Option<String>,
    #[serde(default)]
    closed: bool,
}

fn execution_preserved(value: &serde_json::Value) -> PreservedExecution {
    let document = value.get("document");
    let strict = document
        .and_then(|document| document.get("strict"))
        .and_then(|strict| strict.as_bool())
        .unwrap_or(false);
    let env = document
        .and_then(|document| document.get("env"))
        .and_then(|env| env.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    PreservedExecution { strict, env }
}

fn isolation_update_document(
    sandbox: bool,
    network: bool,
    preserved: Option<&PreservedExecution>,
) -> serde_json::Value {
    let mut document = json!({"sandbox": sandbox, "network": network});
    if let Some(preserved) = preserved {
        if preserved.strict {
            document["strict"] = json!(true);
        }
        if !preserved.env.is_empty() {
            document["env"] = json!(preserved.env);
        }
    }
    document
}

fn execution_snapshot(value: serde_json::Value) -> Result<ExecutionSnapshot, String> {
    let revision = value
        .get("revision")
        .and_then(|value| value.as_str())
        .ok_or_else(|| "execution settings response has no revision".to_string())?
        .to_owned();
    let document = value.get("document").cloned().unwrap_or_else(|| json!({}));
    Ok(ExecutionSnapshot {
        revision,
        sandbox: document
            .get("sandbox")
            .and_then(|value| value.as_bool())
            .unwrap_or(true),
        network: document
            .get("network")
            .and_then(|value| value.as_bool())
            .unwrap_or(true),
    })
}

fn suggestion_setting(value: serde_json::Value) -> Result<SuggestionSetting, String> {
    let revision = value
        .get("revision")
        .and_then(|value| value.as_str())
        .ok_or_else(|| "prompt suggestion settings response has no revision".to_string())?
        .to_owned();
    let document = value
        .get("document")
        .cloned()
        .ok_or_else(|| "prompt suggestion settings response has no document".to_string())?;
    let document = serde_json::from_value(document)
        .map_err(|error| format!("prompt suggestion settings: {error}"))?;
    Ok(SuggestionSetting { revision, document })
}

fn compaction_setting(value: serde_json::Value) -> Result<CompactionSetting, String> {
    let revision = value
        .get("revision")
        .and_then(|value| value.as_str())
        .ok_or_else(|| "compaction settings response has no revision".to_string())?
        .to_owned();
    let document = value
        .get("document")
        .cloned()
        .ok_or_else(|| "compaction settings response has no document".to_string())?;
    let document = serde_json::from_value(document)
        .map_err(|error| format!("compaction settings: {error}"))?;
    Ok(CompactionSetting {
        revision,
        document,
        capacity: None,
    })
}

fn runtime_calls(action: &RuntimeAction) -> Vec<(&'static str, serde_json::Value)> {
    match action {
        RuntimeAction::Install(name) => vec![("runtime.install", json!({"name": name}))],
        RuntimeAction::Configure { name, source, auto } => {
            let mut configure = json!({"name": name});
            if let Some(source) = source {
                configure["source"] = json!(source.as_str());
            }
            if let Some(auto) = auto {
                configure["auto"] = json!(auto);
            }
            vec![("runtime.configure", configure)]
        }
    }
}

#[cfg(all(test, unix))]
const TEST_FEATURES: [&str; 4] = [
    "session.create",
    "session.history",
    "session.history.latestTurn",
    "session.input.pending.blockPresence",
];

#[cfg(all(test, unix))]
async fn test_worker(
    features: &[&str],
) -> (
    Worker,
    mpsc::Receiver<Update>,
    std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
) {
    test_worker_answering(features, false, None, None, None, None, false).await
}

#[cfg(all(test, unix))]
async fn test_worker_with_history(
    features: &[&str],
    pages: Vec<serde_json::Value>,
) -> (
    Worker,
    mpsc::Receiver<Update>,
    std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
) {
    test_worker_answering(
        features,
        false,
        None,
        Some(std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::VecDeque::from(pages),
        ))),
        None,
        None,
        false,
    )
    .await
}

#[cfg(all(test, unix))]
async fn test_worker_answering(
    features: &[&str],
    fail_fork: bool,
    refuse_attach: Option<&str>,
    history: Option<
        std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<serde_json::Value>>>,
    >,
    branches: Option<serde_json::Value>,
    attach_default: Option<serde_json::Value>,
    fail_branches_once: bool,
) -> (
    Worker,
    mpsc::Receiver<Update>,
    std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
) {
    use rutis::host::CtxHost;
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let home = tempfile::tempdir().unwrap();
    let endpoint = home.path().join("daemon.sock");
    let listener = tokio::net::UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let options =
        Options::parse(["--home".into(), home.path().to_str().unwrap().to_owned()].into_iter())
            .unwrap();
    let advertised: Vec<String> = features
        .iter()
        .map(|feature| (*feature).to_owned())
        .collect();
    let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = std::sync::Arc::clone(&sent);
    let refuse_attach = refuse_attach.map(str::to_owned);
    let mut fail_branches_once = fail_branches_once;
    tokio::spawn(async move {
        let _home = home;
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(request) = serde_json::from_str::<serde_json::Value>(&line) else {
                return;
            };
            if request["method"] != "hello" {
                recorded.lock().unwrap().push(request.clone());
                if (request["method"] == "session.history"
                    || request["method"] == "session.history.display")
                    && let Some(page) = history
                        .as_ref()
                        .and_then(|history| history.lock().unwrap().pop_front())
                {
                    let reply = json!({"jsonrpc":"2.0","id":request["id"],"result":page});
                    if writer
                        .write_all(format!("{reply}\n").as_bytes())
                        .await
                        .is_err()
                    {
                        return;
                    }
                    continue;
                }
                if request["method"] == "session.fork" && fail_fork {
                    let reply = json!({"jsonrpc":"2.0","id":request["id"],"error":{
                        "code":-32603,"message":"the test daemon refuses the fork"
                    }});
                    if writer
                        .write_all(format!("{reply}\n").as_bytes())
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                if request["method"] == "settings.read" {
                    let reply = if request["params"]["source"] == "approval-review" {
                        json!({"jsonrpc":"2.0","id":request["id"],"error":{
                            "code":-32000,"message":"unknown settings source",
                            "data":{"appError":"settings_unknown_source"}
                        }})
                    } else {
                        json!({"jsonrpc":"2.0","id":request["id"],"error":{
                            "code":-32603,"message":"the test daemon refuses settings.read"
                        }})
                    };
                    if writer
                        .write_all(format!("{reply}\n").as_bytes())
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                if request["method"] == "session.detach" {
                    let reply = json!({"jsonrpc":"2.0","id":request["id"],"result":{}});
                    if writer
                        .write_all(format!("{reply}\n").as_bytes())
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                if request["method"] == "session.branches"
                    && let Some(branches) = &branches
                {
                    let reply = if fail_branches_once {
                        fail_branches_once = false;
                        json!({"jsonrpc":"2.0","id":request["id"],"error":{
                            "code":-32000,"message":"the test daemon lost the directory"
                        }})
                    } else {
                        json!({"jsonrpc":"2.0","id":request["id"],"result":branches})
                    };
                    if writer
                        .write_all(format!("{reply}\n").as_bytes())
                        .await
                        .is_err()
                    {
                        return;
                    }
                    continue;
                }
                if request["method"] == "session.attach" {
                    let refused = refuse_attach
                        .as_deref()
                        .is_some_and(|id| request["params"]["sessionId"] == id);
                    let reply = if refused {
                        json!({"jsonrpc":"2.0","id":request["id"],"error":{
                            "code":-32603,"message":"the test daemon refuses the attach"
                        }})
                    } else {
                        let mut result =
                            json!({"sequence":1,"model":{"providerId":"test","modelId":"test"}});
                        if let Some(default) = &attach_default {
                            result["defaultBranch"] = default.clone();
                        }
                        json!({"jsonrpc":"2.0","id":request["id"],"result":result})
                    };
                    if writer
                        .write_all(format!("{reply}\n").as_bytes())
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                continue;
            }
            let reply = json!({"jsonrpc":"2.0","id":request["id"],"result":{
                "instanceId":"earlier-test","serverVersion":"test","protocolVersion":4,
                "features":advertised,"daemonProfile":{"kind":"product"}
            }});
            if writer
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .is_err()
            {
                return;
            }
        }
    });
    let client = Client::connect(&dim_client::ConnectionConfig {
        endpoint,
        server: dim_client::Server {
            program: std::env::current_exe().unwrap(),
            embedded: false,
        },
        profile: None,
        client_kind: "cli",
        client_name: "dim-cli-test",
        protocol_version: 4,
    })
    .await
    .unwrap();
    let (updates, receiver) = mpsc::channel();
    let worker = Worker::new(options, client, updates, rutis::Ctx::root().unwrap());
    (worker, receiver, sent)
}

#[cfg(all(test, unix))]
async fn test_worker_compaction(
    window: Option<f64>,
    catalog_window: Option<f64>,
) -> (
    Worker,
    mpsc::Receiver<Update>,
    std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
) {
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let home = tempfile::tempdir().unwrap();
    let endpoint = home.path().join("daemon.sock");
    let listener = tokio::net::UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let options =
        Options::parse(["--home".into(), home.path().to_str().unwrap().to_owned()].into_iter())
            .unwrap();
    let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = std::sync::Arc::clone(&sent);
    tokio::spawn(async move {
        let _home = home;
        let mut revision = 1u64;
        let mut document = json!({"default":"auto"});
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(request) = serde_json::from_str::<serde_json::Value>(&line) else {
                return;
            };
            let reply = match request["method"].as_str().unwrap_or("") {
                "hello" => {
                    let mut features = vec![
                        "session.create",
                        "session.history",
                        "settings.read",
                        "settings.update",
                    ];
                    if catalog_window.is_some() {
                        features.push("provider.catalog");
                    }
                    Some(json!({"jsonrpc":"2.0","id":request["id"],"result":{
                        "instanceId":"compaction-test","serverVersion":"test","protocolVersion":4,
                        "features":features,"daemonProfile":{"kind":"product"}
                    }}))
                }
                method => {
                    recorded.lock().unwrap().push(request.clone());
                    match method {
                        "settings.read" => {
                            revision += 1;
                            Some(json!({"jsonrpc":"2.0","id":request["id"],"result":{
                                "revision":format!("r{revision}"),"document":document
                            }}))
                        }
                        "settings.update" => {
                            if request["params"]["expectedRevision"].as_str().unwrap_or("")
                                == format!("r{revision}")
                            {
                                document = request["params"]["document"].clone();
                                revision += 1;
                                Some(json!({"jsonrpc":"2.0","id":request["id"],"result":{
                                    "revision":format!("r{revision}"),"document":document
                                }}))
                            } else {
                                Some(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                                    "code":-32603,"message":"a stale revision conflicts"
                                }}))
                            }
                        }
                        "provider.catalog" => Some(json!({"jsonrpc":"2.0","id":request["id"],
                            "result":{"catalog":{"version":1,"models":[
                                {"id":request["params"]["modelId"],"name":"fixture",
                                 "capabilities":{"modalities":["text"],"toolCalling":true,
                                    "streaming":true,"structuredOutput":true,"vision":false,
                                    "audio":false,"reasoning":false,
                                    "contextWindow":catalog_window,"maxOutputTokens":8192}}
                            ],"disabledModelIds":[]}}})),
                        "session.context.usage" => Some(match window {
                            Some(window) => json!({"jsonrpc":"2.0","id":request["id"],
                                "result":{"contextWindow":window}}),
                            None => json!({"jsonrpc":"2.0","id":request["id"],"error":{
                                "code":-32601,"message":"unknown method"}}),
                        }),
                        "session.attach" => {
                            Some(json!({"jsonrpc":"2.0","id":request["id"],"result":{
                                "sequence":1,"model":{"providerId":"test","modelId":"test"}
                            }}))
                        }
                        "session.detach" => {
                            Some(json!({"jsonrpc":"2.0","id":request["id"],"result":{}}))
                        }
                        _ => None,
                    }
                }
            };
            let Some(reply) = reply else {
                continue;
            };
            if writer
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .is_err()
            {
                return;
            }
        }
    });
    let client = Client::connect(&dim_client::ConnectionConfig {
        endpoint,
        server: dim_client::Server {
            program: std::env::current_exe().unwrap(),
            embedded: false,
        },
        profile: None,
        client_kind: "cli",
        client_name: "dim-cli-test",
        protocol_version: 4,
    })
    .await
    .unwrap();
    let (updates, receiver) = mpsc::channel();
    let worker = Worker::new(options, client, updates, rutis::Ctx::root().unwrap());
    (worker, receiver, sent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_approval_notice_with_mcp_identity_decodes() {
        let notice: ApprovalNotice = serde_json::from_value(json!({
            "sessionId": "s",
            "branchId": "main",
            "requestId": "r",
            "call": {
                "name": "mcp_docs_lookup",
                "input": {"q": "x"},
                "mcp": {"serverId": "docs", "toolName": "lookup/item"}
            },
            "reason": "needs approval"
        }))
        .expect("an approval with call.mcp decodes");
        assert_eq!(notice.call.name, "mcp_docs_lookup");
        assert_eq!(notice.call.input["q"], "x");
        let call = serde_json::to_value(&notice.call).expect("the decoded call serializes");
        assert_eq!(call["mcp"]["serverId"], "docs");
        assert_eq!(call["mcp"]["toolName"], "lookup/item");
    }

    #[test]
    fn an_approval_notice_without_mcp_identity_still_decodes() {
        let notice: ApprovalNotice = serde_json::from_value(json!({
            "sessionId": "s",
            "branchId": "main",
            "requestId": "r",
            "call": {"name": "exec", "input": {"command": "printf hi"}},
            "reason": "needs approval"
        }))
        .expect("an approval without call.mcp decodes");
        assert_eq!(notice.call.name, "exec");
        assert_eq!(notice.call.input["command"], "printf hi");
        let call = serde_json::to_value(&notice.call).expect("the decoded call serializes");
        assert!(call.get("mcp").is_none(), "no mcp was invented: {call}");
    }

    #[test]
    fn a_malformed_suggestion_setting_is_an_error_not_a_default() {
        for value in [
            json!({"revision": "r1", "document": {"enabled": true}}),
            json!({"revision": "r1", "document": {"maxChars": 80}}),
            json!({"revision": "r1", "document": {"enabled": true, "maxChars": 80, "extra": 1}}),
            json!({"revision": "r1", "document": "not an object"}),
            json!({"revision": "r1"}),
            json!({"document": {"enabled": true, "maxChars": 80}}),
        ] {
            assert!(
                suggestion_setting(value.clone()).is_err(),
                "{value} was accepted"
            );
        }
        let setting =
            suggestion_setting(json!({"revision":"r1","document":{"enabled":true,"maxChars":120}}))
                .unwrap();
        assert_eq!(setting.revision, "r1");
        assert!(setting.document.enabled);
        assert_eq!(setting.document.max_chars, 120);
        assert_eq!(setting.document.max_unused, 20);
        let with_limit = suggestion_setting(
            json!({"revision":"r2","document":{"enabled":true,"maxChars":120,"maxUnused":30}}),
        )
        .unwrap();
        assert_eq!(with_limit.document.max_unused, 30);
    }

    #[test]
    fn a_malformed_compaction_setting_is_an_error_not_a_default() {
        for value in [
            json!({"revision": "r1", "document": {"default": "a malformed window"}}),
            json!({"revision": "r1", "document": "not an object"}),
            json!({"revision": "r1"}),
            json!({"document": {"default": "15%"}}),
            json!({"revision": "r1", "document": {"default": "15%", "extra": 1}}),
        ] {
            assert!(
                compaction_setting(value.clone()).is_err(),
                "{value} was accepted"
            );
        }
        let setting = compaction_setting(
            json!({"revision":"r1","document":{"default":"auto","models":{"prov/mod":"40%"}}}),
        )
        .unwrap();
        assert_eq!(setting.revision, "r1");
        assert_eq!(
            setting.document.models["prov/mod"],
            dim_agent_types::compaction_settings::CompactionWindowSpec::Percent(40.0)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_compaction_save_writes_the_document_and_reports_a_floor_raise() {
        use dim_agent_types::compaction_settings::{CompactionSettings, CompactionWindowSpec};

        let (mut worker, receiver, sent) = test_worker_compaction(Some(512_000.), None).await;
        worker.session_id = "s1".into();
        let mut document = CompactionSettings::default();
        document
            .models
            .insert("prov/mod".into(), CompactionWindowSpec::Percent(4.0));
        worker
            .command(Command::SaveCompactionSetting {
                expected_revision: "r1".into(),
                document,
                provider_id: "prov".into(),
                model_id: "mod".into(),
                entry: Some(CompactionWindowSpec::Percent(4.0)),
            })
            .await
            .expect("the save is handled");
        let writes: Vec<_> = sent
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request["method"] == "settings.update")
            .cloned()
            .collect();
        assert_eq!(writes.len(), 1, "one write: {writes:?}");
        assert_eq!(writes[0]["params"]["source"], "compaction");
        assert_eq!(writes[0]["params"]["scope"], "user");
        assert_eq!(writes[0]["params"]["document"]["models"]["prov/mod"], "4%");
        let update = receiver
            .try_iter()
            .find(|update| matches!(update, Update::CompactionWrite { .. }))
            .expect("the save answers");
        let Update::CompactionWrite { result, raised } = update else {
            unreachable!()
        };
        let Ok(setting) = result else {
            panic!("the fixture accepts the write: {:?}", result.unwrap_err())
        };
        assert_eq!(
            setting.document.models["prov/mod"],
            CompactionWindowSpec::Percent(4.0)
        );
        assert_eq!(raised, Some((20_480, 32_000)));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_compaction_save_above_the_capacity_reports_no_raise() {
        use dim_agent_types::compaction_settings::{CompactionSettings, CompactionWindowSpec};

        let (mut worker, receiver, _sent) = test_worker_compaction(Some(512_000.), None).await;
        worker.session_id = "s1".into();
        let mut document = CompactionSettings::default();
        document
            .models
            .insert("prov/mod".into(), CompactionWindowSpec::Tokens(900_000));
        worker
            .command(Command::SaveCompactionSetting {
                expected_revision: "r1".into(),
                document,
                provider_id: "prov".into(),
                model_id: "mod".into(),
                entry: Some(CompactionWindowSpec::Tokens(900_000)),
            })
            .await
            .expect("the save is handled");
        let update = receiver
            .try_iter()
            .find(|update| matches!(update, Update::CompactionWrite { .. }))
            .expect("the save answers");
        let Update::CompactionWrite { result, raised } = update else {
            unreachable!()
        };
        assert!(result.is_ok());
        assert_eq!(raised, None, "the soft cap is no raise");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_compaction_save_without_a_window_writes_as_is() {
        use dim_agent_types::compaction_settings::{CompactionSettings, CompactionWindowSpec};

        let (mut worker, receiver, _sent) = test_worker_compaction(None, None).await;
        worker.session_id = "s1".into();
        let mut document = CompactionSettings::default();
        document
            .models
            .insert("prov/mod".into(), CompactionWindowSpec::Percent(4.0));
        worker
            .command(Command::SaveCompactionSetting {
                expected_revision: "r1".into(),
                document,
                provider_id: "prov".into(),
                model_id: "mod".into(),
                entry: Some(CompactionWindowSpec::Percent(4.0)),
            })
            .await
            .expect("the save is handled");
        let update = receiver
            .try_iter()
            .find(|update| matches!(update, Update::CompactionWrite { .. }))
            .expect("the save answers");
        let Update::CompactionWrite { result, raised } = update else {
            unreachable!()
        };
        assert!(result.is_ok());
        assert_eq!(raised, None, "no window, no raise report");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_compaction_save_shapes_against_the_current_models_snapshot() {
        use dim_agent_types::compaction_settings::{CompactionSettings, CompactionWindowSpec};

        let (mut worker, receiver, _sent) = test_worker_compaction(Some(512_000.), None).await;
        worker.session_id = "s1".into();
        worker.model = Some(crate::wire::Configuration {
            provider_id: "prov".into(),
            catalog_provider_id: None,
            model_id: "mod".into(),
            capability_snapshot: Some(Box::new(
                serde_json::from_value(json!({
                    "target": {"providerId": "prov", "modelId": "mod"},
                    "capabilities": {"modalities": ["text"], "toolCalling": true,
                        "streaming": true, "structuredOutput": true, "vision": false,
                        "audio": false, "reasoning": false,
                        "contextWindow": 64000, "maxOutputTokens": 8192}
                }))
                .unwrap(),
            )),
            model_preferences: None,
            auto_compact_window: None,
            auto_compact_window_explicit: false,
        });
        worker.line_configurations.insert(
            "main".into(),
            LineConfiguration {
                configuration: crate::wire::Configuration {
                    provider_id: "prov".into(),
                    catalog_provider_id: None,
                    model_id: "mod".into(),
                    capability_snapshot: Some(Box::new(
                        serde_json::from_value(json!({
                            "target": {"providerId": "prov", "modelId": "mod"},
                            "capabilities": {"modalities": ["text"], "toolCalling": true,
                                "streaming": true, "structuredOutput": true, "vision": false,
                                "audio": false, "reasoning": false,
                                "contextWindow": 128000, "maxOutputTokens": 8192}
                        }))
                        .unwrap(),
                    )),
                    model_preferences: None,
                    auto_compact_window: None,
                    auto_compact_window_explicit: false,
                },
                sequence: 0,
            },
        );
        let mut document = CompactionSettings::default();
        document
            .models
            .insert("prov/mod".into(), CompactionWindowSpec::Percent(4.0));
        worker
            .command(Command::SaveCompactionSetting {
                expected_revision: "r1".into(),
                document,
                provider_id: "prov".into(),
                model_id: "mod".into(),
                entry: Some(CompactionWindowSpec::Percent(4.0)),
            })
            .await
            .expect("the save is handled");
        let update = receiver
            .try_iter()
            .find(|update| matches!(update, Update::CompactionWrite { .. }))
            .expect("the save answers");
        let Update::CompactionWrite { result, raised } = update else {
            unreachable!()
        };
        assert!(result.is_ok());
        assert_eq!(
            raised,
            Some((2_560, 6_400)),
            "4% of the current model's 64k window is 2,560, raised to its 6,400 floor"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_compaction_save_shapes_against_the_catalog_without_a_snapshot() {
        use dim_agent_types::compaction_settings::{CompactionSettings, CompactionWindowSpec};

        let (mut worker, receiver, _sent) =
            test_worker_compaction(Some(512_000.), Some(512_000.)).await;
        worker.session_id = "s1".into();
        let mut document = CompactionSettings::default();
        document
            .models
            .insert("prov/mod".into(), CompactionWindowSpec::Percent(4.0));
        worker
            .command(Command::SaveCompactionSetting {
                expected_revision: "r1".into(),
                document,
                provider_id: "prov".into(),
                model_id: "mod".into(),
                entry: Some(CompactionWindowSpec::Percent(4.0)),
            })
            .await
            .expect("the save is handled");
        let update = receiver
            .try_iter()
            .find(|update| matches!(update, Update::CompactionWrite { .. }))
            .expect("the save answers");
        let Update::CompactionWrite { result, raised } = update else {
            unreachable!()
        };
        assert!(result.is_ok());
        assert_eq!(
            raised,
            Some((20_480, 32_000)),
            "the catalog's declared window shapes the raise"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_compaction_save_prefers_the_snapshot_over_the_catalog() {
        use dim_agent_types::compaction_settings::{CompactionSettings, CompactionWindowSpec};

        let (mut worker, receiver, _sent) =
            test_worker_compaction(Some(512_000.), Some(512_000.)).await;
        worker.session_id = "s1".into();
        worker.model = Some(crate::wire::Configuration {
            provider_id: "prov".into(),
            catalog_provider_id: None,
            model_id: "mod".into(),
            capability_snapshot: Some(Box::new(
                serde_json::from_value(json!({
                    "target": {"providerId": "prov", "modelId": "mod"},
                    "capabilities": {"modalities": ["text"], "toolCalling": true,
                        "streaming": true, "structuredOutput": true, "vision": false,
                        "audio": false, "reasoning": false,
                        "contextWindow": 64000, "maxOutputTokens": 8192}
                }))
                .unwrap(),
            )),
            model_preferences: None,
            auto_compact_window: None,
            auto_compact_window_explicit: false,
        });
        let mut document = CompactionSettings::default();
        document
            .models
            .insert("prov/mod".into(), CompactionWindowSpec::Percent(4.0));
        worker
            .command(Command::SaveCompactionSetting {
                expected_revision: "r1".into(),
                document,
                provider_id: "prov".into(),
                model_id: "mod".into(),
                entry: Some(CompactionWindowSpec::Percent(4.0)),
            })
            .await
            .expect("the save is handled");
        let update = receiver
            .try_iter()
            .find(|update| matches!(update, Update::CompactionWrite { .. }))
            .expect("the save answers");
        let Update::CompactionWrite { result, raised } = update else {
            unreachable!()
        };
        assert!(result.is_ok());
        assert_eq!(
            raised,
            Some((2_560, 6_400)),
            "the adopted snapshot's 64k shapes the raise, not the catalog's 512k"
        );
    }

    #[test]
    fn a_line_notice_reaches_its_own_transcript() {
        let mut main = Projection::default();
        let mut lines =
            std::collections::BTreeMap::from([("b-7c".to_owned(), LineProjection::new("b-7c"))]);
        transcript_mut(&mut main, &mut lines, "b-7c")
            .expect("the line")
            .set_running(true);
        assert!(lines["b-7c"].projection.snapshot().running);
        assert!(!main.snapshot().running, "main is not the line");
        transcript_mut(&mut main, &mut lines, "main")
            .expect("main")
            .set_running(true);
        assert!(main.snapshot().running);
        assert!(
            transcript_mut(&mut main, &mut lines, "unknown").is_none(),
            "an unknown branch has no transcript"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_switch_publishes_the_placeholder_before_the_sessions_state() {
        use crate::model::view::ViewSnapshot;

        let (mut worker, mut receiver, _sent) = test_worker(&TEST_FEATURES).await;
        worker
            .attach("s2".into(), SwitchKind::Resumed, true)
            .await
            .expect("the switch attaches");
        let published = |receiver: &mut mpsc::Receiver<Update>| -> Vec<ViewSnapshot> {
            receiver
                .try_iter()
                .filter_map(|update| match update {
                    Update::Snapshot(view) => Some(*view),
                    _ => None,
                })
                .collect()
        };
        let snapshots = published(&mut receiver);
        let placeholder = snapshots.last().expect("the switch published a snapshot");
        assert_eq!(placeholder.session_id, "s2");
        assert!(placeholder.rows.is_empty(), "the projection is still empty");
        assert!(
            snapshots
                .iter()
                .all(|view| view.lines.iter().all(|line| line.running.is_none())),
            "the switch has no Session state to report yet"
        );

        worker
            .message(Message::Notice {
                method: "session.state".into(),
                params: json!({"sessionId":"s2","branchId":"main","running":true}),
            })
            .await
            .unwrap();
        worker.publish();
        let reported = published(&mut receiver);
        let reported = reported
            .last()
            .expect("the state report published a snapshot");
        assert!(
            reported.lines.iter().all(|line| line.running.is_some()),
            "the report is the Session's state"
        );
        assert!(reported.running, "the report carries the running turn");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_stale_fork_ends_with_a_notice_and_fork_failed() {
        let (mut worker, receiver, _sent) = test_worker(&TEST_FEATURES).await;
        worker
            .attach("s2".into(), SwitchKind::Resumed, true)
            .await
            .expect("the switch attaches");
        receiver.try_iter().for_each(drop);
        worker
            .command(Command::Fork {
                session_id: "s1".into(),
                projection_id: 0,
                at: 1,
            })
            .await
            .expect("the stale fork is handled");
        let mut notices = Vec::new();
        let mut failed = false;
        for update in receiver.try_iter() {
            match update {
                Update::Notice(message) => notices.push(message),
                Update::ForkFailed => failed = true,
                _ => {}
            }
        }
        assert!(
            notices
                .iter()
                .any(|message| message == "Session attachment changed; pick the message again"),
            "the stale fork says why: {notices:?}"
        );
        assert!(failed, "the stale fork ends the wait");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_refused_fork_ends_with_fork_failed() {
        let (mut worker, receiver, _sent) =
            test_worker_answering(&TEST_FEATURES, true, None, None, None, None, false).await;
        worker
            .attach("s2".into(), SwitchKind::Resumed, true)
            .await
            .expect("the switch attaches");
        receiver.try_iter().for_each(drop);
        let session_id = worker.session_id.clone();
        let projection_id = worker.projection_id;
        worker
            .command(Command::Fork {
                session_id,
                projection_id,
                at: 1,
            })
            .await
            .expect("the refused fork is handled");
        let mut notices = Vec::new();
        let mut failed = false;
        for update in receiver.try_iter() {
            match update {
                Update::Notice(message) => notices.push(message),
                Update::ForkFailed => failed = true,
                _ => {}
            }
        }
        assert!(failed, "the refused fork ends the wait");
        assert!(!notices.is_empty(), "the refused fork says why");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn every_new_session_command_ends_with_its_own_completion() {
        let mut features = TEST_FEATURES.to_vec();
        features.push("report.prepare");
        let (mut worker, receiver, _sent) =
            test_worker_answering(&features, false, Some("refused"), None, None, None, false).await;
        worker
            .attach("s1".into(), SwitchKind::Resumed, true)
            .await
            .expect("the switch attaches");
        receiver.try_iter().for_each(drop);

        worker
            .command(Command::Resume("refused".into()))
            .await
            .expect("the refused resume is handled");
        let mut resumed_home = false;
        for update in receiver.try_iter() {
            match update {
                Update::Switched {
                    session_id,
                    kind: SwitchKind::Resumed,
                    ..
                } => {
                    assert!(session_id.is_empty(), "the refusal reports Home");
                    resumed_home = true;
                }
                Update::NewSessionDone => panic!("the refused resume ended a /new"),
                _ => {}
            }
        }
        assert!(resumed_home, "the refused resume reports Home");

        worker
            .command(Command::NewSession)
            .await
            .expect("the already-Home /new is handled");
        assert_eq!(
            receiver
                .try_iter()
                .filter(|update| matches!(update, Update::NewSessionDone))
                .count(),
            1,
            "the already-Home /new has no completion"
        );

        worker
            .attach("s1".into(), SwitchKind::Resumed, true)
            .await
            .expect("the switch attaches");
        receiver.try_iter().for_each(drop);
        worker
            .command(Command::NewSession)
            .await
            .expect("the /new from a Session is handled");
        let mut switched = 0;
        let mut completions = 0;
        for update in receiver.try_iter() {
            match update {
                Update::Switched {
                    session_id,
                    kind: SwitchKind::New,
                    ..
                } => {
                    assert!(session_id.is_empty(), "the /new switch reports Home");
                    switched += 1;
                }
                Update::NewSessionDone => completions += 1,
                _ => {}
            }
        }
        assert_eq!(switched, 1, "the /new from a Session reports Home once");
        assert_eq!(completions, 1, "the /new from a Session has one completion");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_turn_read_rewrites_the_transcript_not_the_lines_live_report() {
        use crate::model::view::ViewSnapshot;

        let (mut worker, mut receiver, _sent) = test_worker(&TEST_FEATURES).await;
        worker
            .attach("s2".into(), SwitchKind::Resumed, true)
            .await
            .expect("the switch attaches");
        let published = |receiver: &mut mpsc::Receiver<Update>| -> ViewSnapshot {
            receiver
                .try_iter()
                .filter_map(|update| match update {
                    Update::Snapshot(view) => Some(*view),
                    _ => None,
                })
                .last()
                .expect("the worker published a snapshot")
        };
        worker
            .message(Message::Notice {
                method: "session.state".into(),
                params: json!({"sessionId":"s2","branchId":"main","running":true}),
            })
            .await
            .unwrap();
        worker.publish();
        let reported = published(&mut receiver);
        assert_eq!(reported.lines[0].running, Some(true));
        assert!(reported.running, "the report is main's running turn");

        worker
            .apply_inventory(
                DEFAULT_BRANCH_ID,
                1,
                "session.turn.get",
                json!({
                    "branchId":"main",
                    "through":1,
                    "turn":{"turnId":"t-1","sequence":1,"ended":true}
                }),
            )
            .expect("the turn read applies");
        worker.publish();
        let replayed = published(&mut receiver);
        assert!(!replayed.running, "the ended turn rewrites the transcript");
        assert_eq!(
            replayed.lines[0].running,
            Some(true),
            "the line keeps the daemon's live report"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn every_live_line_carries_its_own_state_report() {
        let (mut worker, mut receiver, _sent) = test_worker(&TEST_FEATURES).await;
        worker
            .attach("s2".into(), SwitchKind::Resumed, true)
            .await
            .expect("the switch attaches");
        let lines = |receiver: &mut mpsc::Receiver<Update>| {
            receiver
                .try_iter()
                .filter_map(|update| match update {
                    Update::Snapshot(view) => Some(*view),
                    _ => None,
                })
                .last()
                .expect("the worker published a snapshot")
                .lines
        };
        let create = json!({
            "id": "create", "sequence": 1, "create_at": 1000, "type": "branch", "name": "create",
            "data": {
                "at": {"kind": "sequence", "sequence": 0}, "branch": "b-1", "prompt": "Check the parser",
                "source": {"kind": "host", "operation_id": "op"}
            }
        });
        let create: Event = serde_json::from_value(create).unwrap();
        worker.discover_task_branches(&create);
        worker.apply("main", create);
        worker
            .message(Message::Notice {
                method: "session.state".into(),
                params: json!({"sessionId":"s2","branchId":"main","running":false}),
            })
            .await
            .unwrap();
        worker.publish();
        let shown = lines(&mut receiver);
        assert_eq!(
            shown[0].running,
            Some(false),
            "main reported its idle state"
        );
        assert_eq!(shown[1].state, LineState::Waiting);
        assert_eq!(
            shown[1].running, None,
            "the child line has not reported yet"
        );

        worker
            .message(Message::Notice {
                method: "session.state".into(),
                params: json!({"sessionId":"s2","branchId":"b-1","running":true}),
            })
            .await
            .unwrap();
        worker.publish();
        let shown = lines(&mut receiver);
        assert_eq!(
            shown[1].running,
            Some(true),
            "the child line reported its running state"
        );
        assert_eq!(shown[1].state, LineState::Working);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_ended_line_is_listed_without_a_state_report() {
        let (mut worker, receiver, _sent) = test_worker(&TEST_FEATURES).await;
        worker
            .attach("s2".into(), SwitchKind::Resumed, true)
            .await
            .expect("the switch attaches");
        let create = json!({
            "id": "create", "sequence": 1, "create_at": 1000, "type": "branch", "name": "create",
            "data": {
                "at": {"kind": "sequence", "sequence": 0}, "branch": "b-gone", "prompt": "Old line",
                "source": {"kind": "host", "operation_id": "op"}
            }
        });
        let ended = json!({
            "id": "ended", "sequence": 2, "create_at": 2000, "type": "branch", "name": "ended",
            "data": {"branch": "b-gone", "endEvent": 2, "source": {"kind": "host", "operation_id": "op"}}
        });
        let create: Event = serde_json::from_value(create).unwrap();
        worker.discover_task_branches(&create);
        worker.apply("main", create);
        let ended: Event = serde_json::from_value(ended).unwrap();
        worker.discover_task_branches(&ended);
        worker.apply("main", ended);
        worker
            .command(Command::FocusLine("b-gone".into()))
            .await
            .unwrap();
        worker
            .message(Message::Notice {
                method: "session.state".into(),
                params: json!({"sessionId":"s2","branchId":"main","running":false}),
            })
            .await
            .unwrap();
        worker.publish();
        let shown = receiver
            .try_iter()
            .filter_map(|update| match update {
                Update::Snapshot(view) => Some(*view),
                _ => None,
            })
            .last()
            .expect("the worker published a snapshot");
        assert_eq!(shown.focus, "b-gone");
        let gone = shown
            .lines
            .iter()
            .find(|line| line.id == "b-gone")
            .expect("the ended line is listed");
        assert_eq!(gone.state, LineState::EndedByOperation);
        assert_eq!(
            gone.running, None,
            "the ended line never sends a state report"
        );
        assert!(
            shown
                .lines
                .iter()
                .filter(|line| line.id == "main")
                .all(|line| line.running.is_some()),
            "main did report"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn live_unread_replies_follow_focus_and_attachment() {
        use rutis::host::CtxHost;
        use std::os::unix::fs::PermissionsExt;

        let home = tempfile::tempdir().unwrap();
        let endpoint = home.path().join("daemon.sock");
        let _listener = tokio::net::UnixListener::bind(&endpoint).unwrap();
        std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
        let client = Client::open(
            &dim_client::ConnectionConfig {
                endpoint,
                server: dim_client::Server {
                    program: std::env::current_exe().unwrap(),
                    embedded: false,
                },
                profile: None,
                client_kind: "cli",
                client_name: "dim-cli-test",
                protocol_version: 4,
            },
            false,
        )
        .await
        .unwrap();
        let options =
            Options::parse(["--home".into(), home.path().to_str().unwrap().to_owned()].into_iter())
                .unwrap();
        let (updates, receiver) = mpsc::channel();
        let mut worker = Worker::new(options, client, updates, rutis::Ctx::root().unwrap());
        let snapshot = || {
            receiver
                .try_iter()
                .filter_map(|update| match update {
                    Update::Snapshot(view) => Some(view),
                    _ => None,
                })
                .last()
                .expect("the worker published a snapshot")
        };
        let create = json!({
            "id": "create", "sequence": 1, "create_at": 1000, "type": "branch", "name": "create",
            "data": {
                "at": {"kind": "sequence", "sequence": 0}, "branch": "b-7c", "prompt": "Check the parser",
                "source": {"kind": "tool", "turn_id": "t1", "request_id": "r1", "call_id": "c1"}
            }
        });
        let text_event = |sequence, delta| {
            json!({
                "id": format!("text-{sequence}"), "sequence": sequence, "create_at": 2000,
                "type": "step", "name": "text", "data": {"turn_id": "t2", "request_id": "r2", "delta": delta}
            })
        };
        let reply = |sequence, delta| Message::Notice {
            method: "session.event".into(),
            params: json!({"sessionId": "s1", "branchId": "b-7c", "event": text_event(sequence, delta)}),
        };

        worker.session_id = "s1".into();
        worker.apply("main", serde_json::from_value(create.clone()).unwrap());
        worker.message(reply(1, " ")).await.unwrap();
        worker.publish();
        assert!(snapshot().unread_lines.is_empty());

        worker
            .message(reply(2, "Parser issue found"))
            .await
            .unwrap();
        worker.publish();
        assert_eq!(snapshot().unread_lines, ["b-7c".into()].into());
        worker
            .command(Command::FocusLine("b-7c".into()))
            .await
            .unwrap();
        assert!(snapshot().unread_lines.is_empty());

        worker
            .command(Command::FocusLine("main".into()))
            .await
            .unwrap();
        worker
            .message(reply(2, "Parser issue found"))
            .await
            .unwrap();
        worker.publish();
        assert!(snapshot().unread_lines.is_empty());
        worker.message(reply(3, "More evidence")).await.unwrap();
        worker.publish();
        assert_eq!(snapshot().unread_lines, ["b-7c".into()].into());

        assert_eq!(worker.invalidate_projection(), "s1");
        worker.session_id = "s1".into();
        worker.apply("main", serde_json::from_value(create).unwrap());
        worker.apply(
            "b-7c",
            serde_json::from_value(text_event(3, "More evidence")).unwrap(),
        );
        worker.publish();
        assert!(snapshot().unread_lines.is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_submit_replys_warning_becomes_a_warning_report() {
        use rutis::host::CtxHost;
        use std::os::unix::fs::PermissionsExt;

        let home = tempfile::tempdir().unwrap();
        let endpoint = home.path().join("daemon.sock");
        let _listener = tokio::net::UnixListener::bind(&endpoint).unwrap();
        std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
        let client = Client::open(
            &dim_client::ConnectionConfig {
                endpoint,
                server: dim_client::Server {
                    program: std::env::current_exe().unwrap(),
                    embedded: false,
                },
                profile: None,
                client_kind: "cli",
                client_name: "dim-cli-test",
                protocol_version: 4,
            },
            false,
        )
        .await
        .unwrap();
        let options =
            Options::parse(["--home".into(), home.path().to_str().unwrap().to_owned()].into_iter())
                .unwrap();
        let (updates, receiver) = mpsc::channel();
        let mut worker = Worker::new(options, client, updates, rutis::Ctx::root().unwrap());
        let reply = json!({
            "event": {"id": "in-1", "sequence": 1, "create_at": 1000, "type": "input",
                "name": "message", "data": {}},
            "warnings": [{
                "check": "hooks",
                "message": "Hook user did not finish: exited with exit status: 3",
            }],
        });
        worker.report_value_warnings(&Ok(reply));
        let reported = receiver
            .try_iter()
            .find_map(|update| match update {
                Update::Report { text, warning } => Some((text, warning)),
                _ => None,
            })
            .expect("the warning became a report");
        assert_eq!(
            reported,
            (
                "Hook user did not finish: exited with exit status: 3".to_owned(),
                true
            )
        );
    }

    #[test]
    fn a_runtime_change_asks_the_owner_once() {
        use crate::model::session::RuntimeSource;
        let cases = [
            (
                RuntimeAction::Install("node".into()),
                vec![("runtime.install", json!({"name": "node"}))],
            ),
            (
                RuntimeAction::Configure {
                    name: "node".into(),
                    source: Some(RuntimeSource::System),
                    auto: None,
                },
                vec![(
                    "runtime.configure",
                    json!({"name": "node", "source": "system"}),
                )],
            ),
            (
                RuntimeAction::Configure {
                    name: "python".into(),
                    source: None,
                    auto: Some(false),
                },
                vec![(
                    "runtime.configure",
                    json!({"name": "python", "auto": false}),
                )],
            ),
        ];
        for (action, calls) in cases {
            assert_eq!(runtime_calls(&action), calls, "{action:?}");
        }
    }

    #[test]
    fn a_session_is_created_in_the_resolved_workspace() {
        let root = tempfile::tempdir().unwrap();
        let directory = std::fs::canonicalize(root.path()).unwrap();
        let mut options = crate::args::Options::parse(
            ["tui", "--cwd", directory.to_str().unwrap()]
                .into_iter()
                .map(str::to_owned),
        )
        .unwrap();
        options.resolve_workspace().unwrap();
        assert_eq!(
            session_create_params(&options)["cwd"],
            directory.to_str().unwrap()
        );
    }

    #[test]
    fn the_catalog_asks_for_the_launch_workspace_the_git_set_or_everything() {
        assert_eq!(
            scope_cwd("/repo/app", &SessionsScope::Local(None)),
            Some(json!("/repo/app"))
        );
        let set = vec!["/repo/app".to_owned(), "/repo-fix/app".to_owned()];
        assert_eq!(
            scope_cwd("/repo/app", &SessionsScope::Local(Some(set.clone()))),
            Some(json!(set))
        );
        assert_eq!(
            scope_cwd(
                "/repo/app",
                &SessionsScope::Local(Some(vec!["/repo/app".to_owned()]))
            ),
            Some(json!(["/repo/app"]))
        );
        assert_eq!(scope_cwd("/repo/app", &SessionsScope::All), None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_home_tool_mode_read_reports_the_saved_choice() {
        let features: Vec<&str> = TEST_FEATURES
            .iter()
            .copied()
            .chain(["session.tool_mode.codemode"])
            .collect();
        let (mut worker, updates, _sent) = test_worker(&features).await;
        assert_eq!(
            crate::ui::config::write(&worker.options.home, "tool_mode", "codemode".into()),
            None
        );
        worker
            .command(Command::ReadToolMode)
            .await
            .expect("the command is handled");
        match updates.recv().expect("an update") {
            Update::ToolMode {
                mode,
                effective,
                available,
                saved,
            } => {
                assert_eq!(mode, "codemode");
                assert_eq!(effective, "codemode");
                assert_eq!(available, vec!["normal".to_owned(), "codemode".to_owned()]);
                assert!(!saved, "a read does not rewrite the client's memory");
            }
            _ => panic!("the tool mode is reported"),
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_home_tool_mode_command_saves_before_acknowledging() {
        let (mut worker, updates, sent) = test_worker(&TEST_FEATURES).await;
        worker
            .command(Command::SetToolMode {
                mode: "shell".into(),
                session: Origin::Home,
            })
            .await
            .expect("the command is handled");
        assert_eq!(
            crate::configure::saved_tool_mode(&worker.options.home),
            Some("shell".to_owned()),
            "the command saves before it acknowledges"
        );
        match updates.recv().expect("an update") {
            Update::ToolMode {
                mode,
                effective,
                available,
                saved,
            } => {
                assert_eq!(mode, "shell");
                assert_eq!(effective, "shell");
                assert_eq!(available, vec!["normal".to_owned()]);
                assert!(!saved, "the host already saved the choice");
            }
            _ => panic!("the tool mode is echoed"),
        }
        assert!(
            sent.lock().unwrap().is_empty(),
            "no Session means no session.tool_mode request"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_home_tool_mode_save_failure_is_not_acknowledged() {
        let (mut worker, updates, sent) = test_worker(&TEST_FEATURES).await;
        std::fs::write(worker.options.home.join("config.json"), "{").unwrap();
        worker
            .command(Command::SetToolMode {
                mode: "shell".into(),
                session: Origin::Home,
            })
            .await
            .expect("the command is handled");
        match updates.recv().expect("a notice") {
            Update::Notice(text) => assert!(
                text.contains("Tool mode not saved"),
                "the failure is named: {text}"
            ),
            _ => panic!("the failure is reported as a notice"),
        }
        assert!(
            sent.lock().unwrap().is_empty(),
            "no Session means no session.tool_mode request"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_home_tool_mode_command_does_not_reach_a_just_attached_session() {
        let (mut worker, updates, sent) = test_worker(&TEST_FEATURES).await;
        worker.session_id = "s2".into();
        let command = Command::SetToolMode {
            mode: "codemode".into(),
            session: Origin::Home,
        };
        assert!(
            worker.typed_command(command).is_none(),
            "the stale Home command is cancelled"
        );
        match updates.recv().expect("a notice") {
            Update::Notice(text) => assert!(
                text.contains("session moved before the tool mode change"),
                "the cancellation is named: {text}"
            ),
            _ => panic!("the cancellation is reported as a notice"),
        }
        assert!(
            sent.lock().unwrap().is_empty(),
            "no session.tool_mode.update reaches the attached Session"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_lagged_main_session_reattaches_in_place_without_switching() {
        let (mut worker, updates, sent) = test_worker(&TEST_FEATURES).await;
        worker.session_id = "s1".into();
        worker.focus = "main".into();
        worker.default_branch = "main".into();
        worker.discover_branch("main");
        worker.task_history.get_mut("main").unwrap().done = true;
        sent.lock().unwrap().clear();
        worker.resync_session().await.expect("the session resyncs");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if sent.lock().unwrap().iter().any(|request| {
                    request["method"] == "session.history" && request["params"]["sessionId"] == "s1"
                }) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the resync refetches the transcript window");
        let requests = sent.lock().unwrap().clone();
        assert!(
            requests
                .iter()
                .any(|request| request["method"] == "session.attach"
                    && request["params"]["sessionId"] == "s1"),
            "the resync re-attaches the same Session: {requests:?}"
        );
        assert_eq!(worker.session_id, "s1");
        assert_eq!(worker.focus, "main");
        assert_eq!(worker.default_branch, "main");
        let updates: Vec<_> = updates.try_iter().collect();
        assert!(
            updates
                .iter()
                .all(|update| !matches!(update, Update::Switched { .. })),
            "an in-place resync never switches the Session or clears the draft"
        );
        worker
            .message(Message::Notice {
                method: "approval.request".into(),
                params: json!({
                    "sessionId":"s1","branchId":"main","requestId":"r1",
                    "call":{"name":"confirm","input":{}},"reason":"needs approval"
                }),
            })
            .await
            .expect("a replayed approval is applied");
        assert_eq!(worker.projection.approvals().len(), 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn open_line_negotiates_title_feature_and_projects_reply_title() {
        use std::os::unix::fs::PermissionsExt;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        for offers_title in [true, false] {
            let home = tempfile::tempdir().unwrap();
            let endpoint = home.path().join("daemon.sock");
            let listener = tokio::net::UnixListener::bind(&endpoint).unwrap();
            std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
            let options = Options::parse(
                ["--home".into(), home.path().to_str().unwrap().to_owned()].into_iter(),
            )
            .unwrap();
            let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let recorded = std::sync::Arc::clone(&sent);
            let server = tokio::spawn(async move {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let (reader, mut writer) = stream.into_split();
                let mut lines = BufReader::new(reader).lines();
                let mut next_id = 1u64;
                while let Ok(Some(line)) = lines.next_line().await {
                    let Ok(request) = serde_json::from_str::<serde_json::Value>(&line) else {
                        return;
                    };
                    let method = request["method"].as_str().unwrap_or("");
                    let reply = match method {
                        "hello" => {
                            let mut features = TEST_FEATURES.to_vec();
                            features.extend([
                                "session.attach",
                                "session.branches",
                                "session.branch_create",
                            ]);
                            if offers_title {
                                features.push(crate::model::session::BRANCH_CREATE_TITLE_FEATURE);
                            }
                            json!({"jsonrpc":"2.0","id":request["id"],"result":{
                                "instanceId":"title-test","serverVersion":"test","protocolVersion":4,
                                "features":features,"daemonProfile":{"kind":"product"}
                            }})
                        }
                        "session.attach" => json!({"jsonrpc":"2.0","id":request["id"],"result":{
                            "sequence":5,"model":{"providerId":"test","modelId":"test"}
                        }}),
                        "session.branches" => json!({"jsonrpc":"2.0","id":request["id"],"result":{
                            "defaultBranchId":"main",
                            "branches":[{"branchId":"main","state":"open","head":5}]
                        }}),
                        "session.history" => json!({"jsonrpc":"2.0","id":request["id"],"result":{
                            "events":[],"through":5,"nextAfter":5,"done":true
                        }}),
                        "session.branch_create" => {
                            recorded.lock().unwrap().push(request["params"].clone());
                            let seq = next_id;
                            let branch_id = format!("b-{seq}");
                            next_id += 1;
                            let branch = if offers_title {
                                match seq {
                                    1 => json!({
                                        "branchId": branch_id,
                                        "parentBranchId": request["params"]["parentBranchId"],
                                        "branchPoint": request["params"]["at"],
                                        "title": "Server canonical title",
                                    }),
                                    2 => json!({
                                        "branchId": branch_id,
                                        "parentBranchId": request["params"]["parentBranchId"],
                                        "branchPoint": request["params"]["at"],
                                        "title": "Server generated title",
                                    }),
                                    3 => json!({
                                        "branchId": branch_id,
                                    }),
                                    _ => json!({
                                        "branchId": branch_id,
                                        "title": "   ",
                                    }),
                                }
                            } else {
                                json!({
                                    "branchId": branch_id,
                                })
                            };
                            json!({"jsonrpc":"2.0","id":request["id"],"result":{
                                "branch": branch,
                                "warnings": []
                            }})
                        }
                        _ => continue,
                    };
                    if writer
                        .write_all(format!("{reply}\n").as_bytes())
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            });
            let client = Client::connect(&dim_client::ConnectionConfig {
                endpoint,
                server: dim_client::Server {
                    program: std::env::current_exe().unwrap(),
                    embedded: false,
                },
                profile: None,
                client_kind: "cli",
                client_name: "dim-cli-test",
                protocol_version: 4,
            })
            .await
            .unwrap();
            let (updates, receiver) = mpsc::channel();
            let mut worker = Worker::new(options, client, updates, rutis::Ctx::root().unwrap());
            worker
                .attach("s1".into(), SwitchKind::Resumed, true)
                .await
                .unwrap();
            let drain_snapshots = || {
                receiver
                    .try_iter()
                    .filter_map(|update| match update {
                        Update::Snapshot(view) => Some(*view),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            };
            let initial = drain_snapshots().pop().expect("attach publishes snapshot");
            assert_eq!(initial.branch_create_title, offers_title);

            worker
                .command(Command::OpenLine {
                    session_id: "s1".into(),
                    projection_id: worker.projection_id,
                    parent: "main".into(),
                    at: 5,
                    prompt: "Compare two parser versions.\nReport the first differing token."
                        .into(),
                    title: Some("Requested title".into()),
                })
                .await
                .unwrap();
            let first = drain_snapshots()
                .into_iter()
                .next()
                .expect("first open publishes a snapshot immediately");
            let first_side = first.side.as_ref().expect("first side panel");
            assert_eq!(first_side.id, "b-1");
            assert_eq!(first_side.purpose, "Compare two parser versions.");
            let first_line = first
                .lines
                .iter()
                .find(|line| line.id == "b-1")
                .expect("first line in directory snapshot");
            assert_eq!(first_line.parent.as_deref(), Some("main"));
            assert_eq!(first_line.branch_point, Some(5));
            if offers_title {
                assert_eq!(first_side.title.as_deref(), Some("Server canonical title"));
                assert_eq!(first_line.title.as_deref(), Some("Server canonical title"));
            } else {
                assert_eq!(first_side.title, None);
                assert_eq!(first_side.label(), Some("Compare two parser versions."));
                assert_eq!(first_line.title, None);
                assert_eq!(first_line.label(), Some("Compare two parser versions."));
            }

            worker
                .command(Command::OpenLine {
                    session_id: "s1".into(),
                    projection_id: worker.projection_id,
                    parent: "main".into(),
                    at: 5,
                    prompt: "Verify fixtures\nsecond line".into(),
                    title: None,
                })
                .await
                .unwrap();
            let second = drain_snapshots()
                .into_iter()
                .next()
                .expect("second open publishes a snapshot immediately");
            let second_side = second.side.as_ref().expect("second side panel");
            assert_eq!(second_side.id, "b-2");
            assert_eq!(second_side.purpose, "Verify fixtures");
            let second_line = second
                .lines
                .iter()
                .find(|line| line.id == "b-2")
                .expect("second line in directory snapshot");
            assert_eq!(second_line.parent.as_deref(), Some("main"));
            assert_eq!(second_line.branch_point, Some(5));
            if offers_title {
                assert_eq!(second_side.title.as_deref(), Some("Server generated title"));
                assert_eq!(second_line.title.as_deref(), Some("Server generated title"));
            } else {
                assert_eq!(second_side.title, None);
                assert_eq!(second_side.label(), Some("Verify fixtures"));
                assert_eq!(second_line.title, None);
                assert_eq!(second_line.label(), Some("Verify fixtures"));
            }

            if offers_title {
                worker
                    .command(Command::OpenLine {
                        session_id: "s1".into(),
                        projection_id: worker.projection_id,
                        parent: "main".into(),
                        at: 5,
                        prompt: "Missing reply fields".into(),
                        title: Some("Client fallback title".into()),
                    })
                    .await
                    .unwrap();
                let third = drain_snapshots()
                    .into_iter()
                    .next()
                    .expect("third open publishes a snapshot immediately");
                let third_side = third.side.as_ref().expect("third side panel");
                let third_line = third
                    .lines
                    .iter()
                    .find(|line| line.id == "b-3")
                    .expect("third line in directory snapshot");
                assert_eq!(third_side.title.as_deref(), Some("Client fallback title"));
                assert_eq!(third_line.title.as_deref(), Some("Client fallback title"));
                assert_eq!(third_line.parent.as_deref(), Some("main"));
                assert_eq!(third_line.branch_point, Some(5));

                worker
                    .command(Command::OpenLine {
                        session_id: "s1".into(),
                        projection_id: worker.projection_id,
                        parent: "main".into(),
                        at: 5,
                        prompt: "Whitespace reply title".into(),
                        title: Some("Blank reply fallback".into()),
                    })
                    .await
                    .unwrap();
                let fourth = drain_snapshots()
                    .into_iter()
                    .next()
                    .expect("fourth open publishes a snapshot immediately");
                let fourth_side = fourth.side.as_ref().expect("fourth side panel");
                assert_eq!(fourth_side.title.as_deref(), Some("Blank reply fallback"));
            }

            let requests = sent.lock().unwrap().clone();
            assert_eq!(requests.len(), if offers_title { 4 } else { 2 });
            assert_eq!(
                requests[0]["prompt"],
                json!("Compare two parser versions.\nReport the first differing token.")
            );
            if offers_title {
                assert_eq!(requests[0]["title"], json!("Requested title"));
            } else {
                assert!(
                    requests[0].get("title").is_none(),
                    "title must be omitted when server does not advertise the feature: {}",
                    requests[0]
                );
            }
            assert!(
                requests[1].get("title").is_none(),
                "None title must be omitted on the wire: {}",
                requests[1]
            );

            drop(worker);
            server.await.unwrap();
            drop(home);
        }
    }

    #[test]
    fn isolation_update_document_preserves_configured_strict_and_env_across_save_and_reset() {
        let read = json!({
            "revision": "r1",
            "document": {
                "sandbox": true,
                "network": true,
                "strict": true,
                "env": ["DIM_OPTIN_VAR"]
            }
        });
        let preserved = execution_preserved(&read);
        assert!(preserved.strict);
        assert_eq!(preserved.env, vec!["DIM_OPTIN_VAR".to_string()]);
        assert_eq!(
            isolation_update_document(true, false, Some(&preserved)),
            json!({
                "sandbox": true,
                "network": false,
                "strict": true,
                "env": ["DIM_OPTIN_VAR"]
            })
        );
        assert_eq!(
            isolation_update_document(false, false, Some(&preserved)),
            json!({
                "sandbox": false,
                "network": false,
                "strict": true,
                "env": ["DIM_OPTIN_VAR"]
            })
        );
        assert_eq!(
            isolation_update_document(true, false, Some(&PreservedExecution::default())),
            json!({"sandbox": true, "network": false})
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cycling_skips_auto_review_on_a_server_without_it() {
        use dim_agent_types::PermissionPreset;

        let features = [&TEST_FEATURES[..], &["settings.read", "settings.update"]].concat();
        let (mut worker, updates, _) = test_worker(&features).await;
        worker.session_id.clear();
        worker.options.permission = Some(PermissionPreset::WorkspaceWrite);
        worker.open().await.expect("the client opens at home");
        worker
            .command(Command::SetPermission {
                change: permission::PresetSelection::Next,
                session: Origin::Home,
                line: String::new(),
            })
            .await
            .expect("the command is handled");
        let updates: Vec<_> = updates.try_iter().collect();
        assert!(
            updates
                .iter()
                .any(|update| matches!(update, Update::AutoReviewSupported(false)))
        );
        assert!(updates.iter().any(|update| matches!(
            update,
            Update::PermissionSelected(PermissionPreset::FullAccess)
        )));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cold_isolation_save_aborts_when_fallback_read_fails() {
        let (mut worker, updates, sent) = test_worker(&TEST_FEATURES).await;
        sent.lock().unwrap().clear();

        worker
            .command(Command::SaveIsolation {
                expected_revision: "r1".into(),
                sandbox: true,
                network: false,
            })
            .await
            .expect("the command is handled");

        let requests = sent.lock().unwrap().clone();
        assert!(
            requests.iter().any(|r| r["method"] == "settings.read"),
            "fallback read is attempted: {requests:?}"
        );
        assert!(
            !requests.iter().any(|r| r["method"] == "settings.update"),
            "settings.update must not run when fallback read fails: {requests:?}"
        );
        let update = updates
            .try_iter()
            .find(|u| matches!(u, Update::Isolation(_)))
            .expect("isolation error update is sent");
        assert!(matches!(update, Update::Isolation(Err(_))));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn save_isolation_refreshes_backend_status_for_both_network_toggles() {
        use std::os::unix::fs::PermissionsExt;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let home = tempfile::tempdir().unwrap();
        let endpoint = home.path().join("daemon.sock");
        let listener = tokio::net::UnixListener::bind(&endpoint).unwrap();
        std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
        let mut options =
            Options::parse(["--home".into(), home.path().to_str().unwrap().to_owned()].into_iter())
                .unwrap();
        options.set_workspace_path(home.path().to_str().unwrap().to_owned());
        let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = std::sync::Arc::clone(&sent);
        let server = tokio::spawn(async move {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let mut revision = 1usize;
            let mut sandbox = true;
            let mut network = false;
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(request) = serde_json::from_str::<serde_json::Value>(&line) else {
                    return;
                };
                let method = request["method"].as_str().unwrap_or("").to_owned();
                recorded.lock().unwrap().push(method.clone());
                let reply = match method.as_str() {
                    "hello" => {
                        let mut features = TEST_FEATURES.to_vec();
                        features.extend([
                            "settings.read",
                            "settings.update",
                            "host.execution.backend",
                        ]);
                        json!({"jsonrpc":"2.0","id":request["id"],"result":{
                            "instanceId":"backend-refresh","serverVersion":"test","protocolVersion":4,
                            "features":features,"daemonProfile":{"kind":"product"}
                        }})
                    }
                    "settings.read" => json!({"jsonrpc":"2.0","id":request["id"],"result":{
                        "revision": format!("r{revision}"),
                        "document": {"sandbox": sandbox, "network": network}
                    }}),
                    "settings.update" => {
                        revision += 1;
                        sandbox = request["params"]["document"]["sandbox"]
                            .as_bool()
                            .unwrap_or(sandbox);
                        network = request["params"]["document"]["network"]
                            .as_bool()
                            .unwrap_or(network);
                        json!({"jsonrpc":"2.0","id":request["id"],"result":{
                            "revision": format!("r{revision}"),
                            "document": {"sandbox": sandbox, "network": network}
                        }})
                    }
                    "host.execution.backend" => {
                        let result = if network {
                            json!({"available": true, "strictWorkspace": false})
                        } else {
                            json!({
                                "available": false,
                                "strictWorkspace": false,
                                "reason": "offline --unshare-net probe failed"
                            })
                        };
                        json!({"jsonrpc":"2.0","id":request["id"],"result": result})
                    }
                    _ => continue,
                };
                if writer
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .is_err()
                {
                    return;
                }
            }
        });
        let client = Client::connect(&dim_client::ConnectionConfig {
            endpoint,
            server: dim_client::Server {
                program: std::env::current_exe().unwrap(),
                embedded: false,
            },
            profile: None,
            client_kind: "cli",
            client_name: "dim-cli-test",
            protocol_version: 4,
        })
        .await
        .unwrap();
        let (updates_tx, updates_rx) = mpsc::channel();
        let mut worker = Worker::new(options, client, updates_tx, rutis::Ctx::root().unwrap());

        worker
            .command(Command::ReadIsolation)
            .await
            .expect("read isolation handled");
        let initial: Vec<_> = updates_rx.try_iter().collect();
        assert!(initial.iter().any(|update| matches!(
            update,
            Update::IsolationBackend(Ok(SandboxBackend {
                unavailable: Some(reason),
                ..
            })) if reason.contains("--unshare-net")
        )));
        sent.lock().unwrap().clear();

        worker
            .command(Command::SaveIsolation {
                expected_revision: "r1".into(),
                sandbox: true,
                network: true,
            })
            .await
            .expect("network-on save handled");
        let methods = sent.lock().unwrap().clone();
        assert_eq!(methods, ["settings.update", "host.execution.backend"]);
        let online_updates: Vec<_> = updates_rx.try_iter().collect();
        assert!(matches!(
            online_updates.as_slice(),
            [
                Update::IsolationBackend(Ok(SandboxBackend {
                    unavailable: None,
                    write_only: None,
                    strict_workspace: Some(false),
                })),
                Update::Isolation(Ok(ExecutionSnapshot {
                    sandbox: true,
                    network: true,
                    ..
                })),
            ]
        ));
        sent.lock().unwrap().clear();

        worker
            .command(Command::SaveIsolation {
                expected_revision: "r2".into(),
                sandbox: true,
                network: false,
            })
            .await
            .expect("network-off save handled");
        let methods = sent.lock().unwrap().clone();
        assert_eq!(methods, ["settings.update", "host.execution.backend"]);
        let offline_updates: Vec<_> = updates_rx.try_iter().collect();
        assert!(matches!(
            offline_updates.as_slice(),
            [
                Update::IsolationBackend(Ok(SandboxBackend {
                    unavailable: Some(reason),
                    write_only: None,
                    strict_workspace: Some(false),
                })),
                Update::Isolation(Ok(ExecutionSnapshot {
                    sandbox: true,
                    network: false,
                    ..
                })),
            ] if reason.contains("--unshare-net")
        ));

        drop(worker);
        server.await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn preview_model_with_e2b_flag_never_provisions_or_sends_envs() {
        use std::os::unix::fs::PermissionsExt;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let home = tempfile::tempdir().unwrap();
        let endpoint = home.path().join("daemon.sock");
        let listener = tokio::net::UnixListener::bind(&endpoint).unwrap();
        std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
        let mut options = Options::parse(
            [
                "--home".into(),
                home.path().to_str().unwrap().to_owned(),
                "--env".into(),
                "e2b".into(),
            ]
            .into_iter(),
        )
        .unwrap();
        options.set_workspace_path(home.path().to_str().unwrap().to_owned());
        let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = std::sync::Arc::clone(&sent);
        let server = tokio::spawn(async move {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(request) = serde_json::from_str::<serde_json::Value>(&line) else {
                    return;
                };
                let method = request["method"].as_str().unwrap_or("").to_owned();
                recorded.lock().unwrap().push(request.clone());
                let reply = match method.as_str() {
                    "hello" => {
                        let mut features = TEST_FEATURES.to_vec();
                        features.extend([
                            "session.create.envs",
                            "session.model.preview",
                            "environments.e2b.connect",
                            "environments.e2b.disconnect",
                        ]);
                        json!({"jsonrpc":"2.0","id":request["id"],"result":{
                            "instanceId":"preview-env","serverVersion":"test","protocolVersion":4,
                            "features":features,"daemonProfile":{"kind":"product"}
                        }})
                    }
                    "session.model.preview" => json!({"jsonrpc":"2.0","id":request["id"],"result":{
                        "model":{"providerId":"test","modelId":"preview-model"}
                    }}),
                    _ => continue,
                };
                if writer
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .is_err()
                {
                    return;
                }
            }
        });
        let client = Client::connect(&dim_client::ConnectionConfig {
            endpoint,
            server: dim_client::Server {
                program: std::env::current_exe().unwrap(),
                embedded: false,
            },
            profile: None,
            client_kind: "cli",
            client_name: "dim-cli-test",
            protocol_version: 4,
        })
        .await
        .unwrap();
        let (updates, _receiver) = mpsc::channel();
        let mut worker = Worker::new(options, client, updates, rutis::Ctx::root().unwrap());
        worker
            .preview_model(Instant::now() + Duration::from_secs(5))
            .await
            .unwrap();
        let requests = sent.lock().unwrap().clone();
        assert!(
            !requests
                .iter()
                .any(|r| r["method"] == "environments.e2b.connect"),
            "preview must never provision E2B sandboxes: {requests:?}"
        );
        let preview_req = requests
            .iter()
            .find(|r| r["method"] == "session.model.preview")
            .expect("preview sent");
        assert!(preview_req["params"].get("envs").is_none(), "{preview_req}");
        assert!(
            preview_req["params"].get("defaultEnv").is_none(),
            "{preview_req}"
        );
        drop(worker);
        server.await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn e2b_session_create_and_attach_delegate_provisioning_to_server() {
        use std::os::unix::fs::PermissionsExt;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let home = tempfile::tempdir().unwrap();
        let endpoint = home.path().join("daemon.sock");
        let listener = tokio::net::UnixListener::bind(&endpoint).unwrap();
        std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
        let mut options = Options::parse(
            [
                "--home".into(),
                home.path().to_str().unwrap().to_owned(),
                "--env".into(),
                "e2b".into(),
                "--env".into(),
                "e2b".into(),
            ]
            .into_iter(),
        )
        .unwrap();
        options.set_workspace_path(home.path().to_str().unwrap().to_owned());
        let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = std::sync::Arc::clone(&sent);
        let server = tokio::spawn(async move {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(request) = serde_json::from_str::<serde_json::Value>(&line) else {
                    return;
                };
                let method = request["method"].as_str().unwrap_or("").to_owned();
                recorded.lock().unwrap().push(request.clone());
                let reply = match method.as_str() {
                    "hello" => {
                        let mut features = TEST_FEATURES.to_vec();
                        features.extend([
                            "session.create.envs",
                            "session.env.provision.e2b",
                            "session.methods",
                            "environments.list",
                        ]);
                        json!({"jsonrpc":"2.0","id":request["id"],"result":{
                            "instanceId":"e2b-server-provision","serverVersion":"test","protocolVersion":4,
                            "features":features,"daemonProfile":{"kind":"product"}
                        }})
                    }
                    "environments.list" => json!({
                        "jsonrpc":"2.0","id":request["id"],"result":{"environments":[]}
                    }),
                    "session.create" => json!({
                        "jsonrpc":"2.0","id":request["id"],
                        "error":{"code":-32602,"message":"invalid model"}
                    }),
                    "session.env.attach" => json!({
                        "jsonrpc":"2.0","id":request["id"],"result":{
                            "envs":[
                                {"target":"local","cwd":"/tmp","online":true},
                                {"target":"e2b-server01","cwd":"/srv/work","online":true}
                            ],
                            "defaultEnv":"e2b-server01"
                        }
                    }),
                    _ => json!({"jsonrpc":"2.0","id":request["id"],"result":{}}),
                };
                if writer
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .is_err()
                {
                    return;
                }
            }
        });
        let client = Client::connect(&dim_client::ConnectionConfig {
            endpoint,
            server: dim_client::Server {
                program: std::env::current_exe().unwrap(),
                embedded: false,
            },
            profile: None,
            client_kind: "cli",
            client_name: "dim-cli-test",
            protocol_version: 4,
        })
        .await
        .unwrap();
        let (updates, _receiver) = mpsc::channel();
        let mut worker = Worker::new(options, client, updates, rutis::Ctx::root().unwrap());

        assert!(worker.start_session().await.is_err());
        {
            let requests = sent.lock().unwrap().clone();
            assert!(
                !requests
                    .iter()
                    .any(|r| r["method"] == "environments.e2b.connect"
                        || r["method"] == "environments.e2b.disconnect"),
                "client must delegate E2B provisioning to session.create without standalone connect/disconnect: {requests:?}"
            );
            let create = requests
                .iter()
                .find(|r| r["method"] == "session.create")
                .expect("create called");
            let envs = create["params"]["envs"].as_array().unwrap();
            assert_eq!(envs.len(), 2);
            assert_eq!(envs[0]["provision"], "e2b");
            assert_eq!(envs[0]["owner"], true);
            assert_eq!(envs[1]["provision"], "e2b");
            assert_eq!(envs[1]["owner"], true);
            assert_eq!(create["params"]["defaultEnv"], envs[0]["target"]);
        }

        sent.lock().unwrap().clear();
        worker.session_id = "s-live".into();
        worker.methods.insert("session.env.get".into());
        worker.methods.insert("session.env.attach".into());
        worker
            .command(Command::EnvConnectE2b { make_default: true })
            .await
            .unwrap();
        {
            let requests = sent.lock().unwrap().clone();
            assert!(
                !requests
                    .iter()
                    .any(|r| r["method"] == "environments.e2b.connect"
                        || r["method"] == "environments.e2b.disconnect"),
                "client must delegate live E2B attach provisioning to session.env.attach: {requests:?}"
            );
            let attach = requests
                .iter()
                .find(|r| r["method"] == "session.env.attach")
                .expect("attach called");
            assert_eq!(attach["params"]["sessionId"], "s-live");
            assert_eq!(attach["params"]["provision"], "e2b");
            assert_eq!(attach["params"]["makeDefault"], true);
            assert_eq!(attach["params"]["owner"], true);
            assert!(attach["params"].get("target").is_none());
        }

        drop(worker);
        server.await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn approval_grant_gate_and_cursor_reconnect_env_refresh() {
        use std::os::unix::fs::PermissionsExt;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let home = tempfile::tempdir().unwrap();
        let endpoint = home.path().join("daemon.sock");
        let listener = tokio::net::UnixListener::bind(&endpoint).unwrap();
        std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
        let options =
            Options::parse(["--home".into(), home.path().to_str().unwrap().to_owned()].into_iter())
                .unwrap();
        let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = std::sync::Arc::clone(&sent);
        let offer_env_get = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let server_offer_env_get = std::sync::Arc::clone(&offer_env_get);
        let server = tokio::spawn(async move {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(request) = serde_json::from_str::<serde_json::Value>(&line) else {
                    return;
                };
                let method = request["method"].as_str().unwrap_or("").to_owned();
                recorded.lock().unwrap().push(request.clone());
                let reply = match method.as_str() {
                    "hello" => {
                        let mut features = TEST_FEATURES.to_vec();
                        features.extend([
                            "session.attach",
                            "session.create.envs",
                            "session.methods",
                            "session.branches",
                        ]);
                        json!({"jsonrpc":"2.0","id":request["id"],"result":{
                            "instanceId":"grant-reconnect","serverVersion":"test","protocolVersion":4,
                            "features":features,"daemonProfile":{"kind":"product"}
                        }})
                    }
                    "session.methods" => {
                        let methods =
                            if server_offer_env_get.load(std::sync::atomic::Ordering::SeqCst) {
                                json!([
                                    {"name":"session.env.get","mutating":false}
                                ])
                            } else {
                                json!([
                                    {"name":"session.goal.get","mutating":false}
                                ])
                            };
                        json!({"jsonrpc":"2.0","id":request["id"],"result":{"methods":methods}})
                    }
                    "session.attach" => json!({"jsonrpc":"2.0","id":request["id"],"result":{
                        "sequence":5,"cwd":"/tmp","model":{"providerId":"test","modelId":"test"}
                    }}),
                    "session.branches" => json!({"jsonrpc":"2.0","id":request["id"],"result":{
                        "defaultBranchId":"main",
                        "branches":[{"branchId":"main","state":"open","head":5}]
                    }}),
                    "session.history" => json!({"jsonrpc":"2.0","id":request["id"],"result":{
                        "events":[],"through":5,"nextAfter":5,"done":true
                    }}),
                    "session.env.get" => json!({"jsonrpc":"2.0","id":request["id"],"result":{
                        "envs":[
                            {"target":"local","cwd":"/tmp","online":true},
                            {"target":"e2b-9","cwd":"/home/user","online":false}
                        ],
                        "defaultEnv":"e2b-9"
                    }}),
                    _ => json!({"jsonrpc":"2.0","id":request["id"],"result":{"ok":true}}),
                };
                if writer
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .is_err()
                {
                    return;
                }
            }
        });
        let client = Client::connect(&dim_client::ConnectionConfig {
            endpoint,
            server: dim_client::Server {
                program: std::env::current_exe().unwrap(),
                embedded: false,
            },
            profile: None,
            client_kind: "cli",
            client_name: "dim-cli-test",
            protocol_version: 4,
        })
        .await
        .unwrap();
        let (updates, receiver) = mpsc::channel();
        let mut worker = Worker::new(options, client, updates, rutis::Ctx::root().unwrap());

        worker
            .attach("s0".into(), SwitchKind::New, false)
            .await
            .unwrap();
        worker
            .attach("s1".into(), SwitchKind::Resumed, false)
            .await
            .unwrap();
        worker.cursors.insert("main".into(), 5);
        worker.reattach_after_reconnect(true).await.unwrap();
        assert!(
            !sent
                .lock()
                .unwrap()
                .iter()
                .any(|r| r["method"] == "session.env.get"),
            "session.env.get must not be called when omitted from session.methods: {:?}",
            sent.lock().unwrap()
        );
        let saw_some_without_method = receiver
            .try_iter()
            .any(|u| matches!(u, Update::SessionEnvironments(Some(_))));
        assert!(!saw_some_without_method);

        sent.lock().unwrap().clear();
        offer_env_get.store(true, std::sync::atomic::Ordering::SeqCst);
        worker
            .attach("s2".into(), SwitchKind::Resumed, false)
            .await
            .unwrap();
        let switch_envs = receiver.try_iter().find_map(|u| match u {
            Update::SessionEnvironments(Some(envs)) => Some(envs),
            _ => None,
        });
        assert_eq!(
            switch_envs
                .expect("switch must fetch session envs when session.env.get is advertised")
                .default_env,
            "e2b-9"
        );
        assert_eq!(
            sent.lock()
                .unwrap()
                .iter()
                .filter(|r| r["method"] == "session.env.get")
                .count(),
            1,
            "attach/switch should fetch session.env.get once"
        );

        sent.lock().unwrap().clear();
        worker.cursors.insert("main".into(), 5);
        worker.reattach_after_reconnect(true).await.unwrap();
        let refreshed_envs = receiver.try_iter().find_map(|u| match u {
            Update::SessionEnvironments(Some(envs)) => Some(envs),
            _ => None,
        });
        let refreshed_envs = refreshed_envs.expect("cursor reconnect must refresh session envs");
        assert_eq!(refreshed_envs.default_env, "e2b-9");

        let push_approval = |worker: &mut Worker, id: &str, env: Option<&str>| {
            worker
                .projection
                .add_approval(crate::model::view::ApprovalView {
                    member: None,
                    request_id: id.into(),
                    branch_id: "main".into(),
                    reason: "write outside workspace".into(),
                    tool_name: "write".into(),
                    tool_input: json!({"path": "/tmp/target.txt"}),
                    always: None,
                    env: env.map(str::to_owned),
                });
        };

        sent.lock().unwrap().clear();
        push_approval(&mut worker, "req-remote", Some("e2b-9"));
        worker
            .command(Command::Approval {
                request_id: "req-remote".into(),
                branch_id: "main".into(),
                allow: true,
                remember: false,
                grant: Some(crate::model::session::GrantRequest {
                    path: "/tmp/target.txt".into(),
                    kind: "file".into(),
                    mode: "write".into(),
                    scope: crate::model::session::GrantScope::Session,
                }),
            })
            .await
            .unwrap();
        assert!(
            !sent
                .lock()
                .unwrap()
                .iter()
                .any(|r| r["method"] == "session.grants.add"),
            "remote approval must never call session.grants.add"
        );
        assert!(
            sent.lock().unwrap().iter().any(|r| {
                r["method"] == "approval.respond"
                    && r["params"]["requestId"] == "req-remote"
                    && r["params"].get("grantScope").is_none()
            }),
            "remote approval must omit grantScope on approval.respond"
        );

        sent.lock().unwrap().clear();
        push_approval(&mut worker, "req-unverified", None);
        worker
            .command(Command::Approval {
                request_id: "req-unverified".into(),
                branch_id: "main".into(),
                allow: true,
                remember: false,
                grant: Some(crate::model::session::GrantRequest {
                    path: "/tmp/target.txt".into(),
                    kind: "file".into(),
                    mode: "write".into(),
                    scope: crate::model::session::GrantScope::Session,
                }),
            })
            .await
            .unwrap();
        assert!(
            !sent
                .lock()
                .unwrap()
                .iter()
                .any(|r| r["method"] == "session.grants.add"),
            "unverified approval when envs supported must never call session.grants.add"
        );
        assert!(
            sent.lock().unwrap().iter().any(|r| {
                r["method"] == "approval.respond"
                    && r["params"]["requestId"] == "req-unverified"
                    && r["params"].get("grantScope").is_none()
            }),
            "unverified approval when envs supported must omit grantScope on approval.respond"
        );

        sent.lock().unwrap().clear();
        push_approval(&mut worker, "req-local", Some("local"));
        worker
            .command(Command::Approval {
                request_id: "req-local".into(),
                branch_id: "main".into(),
                allow: true,
                remember: false,
                grant: Some(crate::model::session::GrantRequest {
                    path: "/tmp/target.txt".into(),
                    kind: "file".into(),
                    mode: "write".into(),
                    scope: crate::model::session::GrantScope::Session,
                }),
            })
            .await
            .unwrap();
        assert!(
            !sent
                .lock()
                .unwrap()
                .iter()
                .any(|r| r["method"] == "session.grants.add"),
            "verified local file approval must bind grant through approval.respond instead of pre-writing session.grants.add"
        );
        assert!(
            sent.lock().unwrap().iter().any(|r| {
                r["method"] == "approval.respond"
                    && r["params"]["requestId"] == "req-local"
                    && r["params"]["grantScope"] == "session"
            }),
            "verified local file approval must send grantScope=session on approval.respond"
        );

        drop(worker);
        server.await.unwrap();
    }
}
