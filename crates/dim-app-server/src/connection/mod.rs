use crate::connection::close::{CloseReason, CloseRecorder};
use crate::connection::outbound::MAX_FRAME_BYTES;
use crate::session_tree::{default_line, ended_head, lines};
use crate::{
    ServerConfig,
    agents::{AgentIndex, DeleteOutcome, SessionUse},
    connection::outbound::{Admission, Frame, Sender},
    control::ProcessActivity,
    protocol::*,
    skills_management::skills_face_error,
};
use axum::extract::ws::{Message, WebSocket};
use dim_agent_capabilities::{
    environment_clients::{ClientChannel, DeclaredClientKind},
    external_agent::FEATURE_AGENT_DRIVERS_V1,
    host::{HostError, HostErrorKind, ModelPortError},
    methods::{Accepted, CallSite, CallerConnection, Callers, ErrorData, NotifyError, RpcError},
    permission::{Permission, PermissionState, PermissionUpdateError},
    provider_service::{
        AdoptStartupAdopted, AdoptStartupRequest, PreferencesRequest,
        ProviderService as ProviderFace, ResolveRequest, RetainStartupRequest, StartupTarget,
    },
    skills::SkillsBranch,
    workspace_tools::background::{BackgroundExec, TaskError},
};
use dim_agent_runtime::{AgentError, Names, Session, TimelineKey, TimelineStore};
use dim_agent_types::{
    ContentBlock, DEFAULT_BRANCH_ID, InputMessageData, ModelProtocol, PermissionPolicy,
    ROOT_BRANCH_ID, UserInput,
};
use futures_util::{
    SinkExt, StreamExt,
    stream::{SplitSink, SplitStream},
};
mod attention;
pub(crate) mod close;
mod host_config;
mod mcp;
pub(crate) mod outbound;
mod replace;
mod subscription;
mod tree;
mod ui_extensions;
mod upload_staging;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis::{Ctx, Error};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock, RwLock, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use subscription::Attachment;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::Instrument;

#[cfg(unix)]
use tokio::net::UnixStream as LocalStream;
#[cfg(windows)]
use tokio::net::windows::named_pipe::NamedPipeServer as LocalStream;
pub(crate) use upload_staging::UploadStaging;

const MAX_REQUESTS: usize = 64;
const CONTROL_RESERVE: usize = 8;

const SUMMARY_READ_ATTEMPTS: usize = 2;

fn rpc_line(
    index: &crate::agents::AgentIndex,
    session: &str,
    line: &str,
) -> Result<dim_agent_runtime::Line, RpcError> {
    index.line(session, line).map_err(RpcError::from)
}

#[derive(serde::Serialize)]
struct CreateModelSelection<'a> {
    provider: &'a Option<String>,
    model_id: &'a Option<String>,
}

#[derive(serde::Serialize)]
struct CreateLaunchFingerprint<'a> {
    entry: &'static str,
    protocol_version: u32,
    cwd: &'a str,
    model: Option<CreateModelSelection<'a>>,
    model_from_session: &'a Option<String>,
    model_preferences: &'a Option<ModelPreferenceUpdate>,
    startup: Option<CreateStartupFingerprint>,
    system_prompt_sha256: Option<String>,
    append_system_prompt_sha256: Option<String>,
    #[serde(flatten)]
    instructions: dim_agent_runtime::InstructionSources,
    tools: &'a Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    skills: &'a Option<Vec<String>>,
    permission_policy: &'a Option<PermissionPolicy>,
    agent_id: &'a Option<String>,
    interactive: &'a Option<bool>,
    origin: &'a Option<SessionOrigin>,
    language: &'a Option<dim_agent_runtime::ReplyLanguage>,
    tool_mode: &'a Option<dim_agent_runtime::ToolMode>,
    worktree: &'a Option<CreateWorktree>,
    #[serde(skip_serializing_if = "Option::is_none")]
    envs: &'a Option<Vec<CreateEnvSpec>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_env: &'a Option<String>,
}

#[derive(serde::Serialize)]
struct CreateStartupFingerprint {
    connection: Option<CreateConnectionFingerprint>,
    context_window: Option<u64>,
    max_output_tokens: Option<u64>,
    auto_compact_window: Option<crate::provider::AutoCompactWindow>,
}

#[derive(serde::Serialize)]
struct CreateConnectionFingerprint {
    api_format: ModelProtocol,
    base_url: String,
    api_key_sha256: Option<String>,
    auth_token_sha256: Option<String>,
    headers_sha256: String,
}

impl Create {
    fn instructions(&self) -> dim_agent_runtime::InstructionSources {
        dim_agent_runtime::InstructionSources {
            project_instructions: self.project_instructions.unwrap_or_default(),
            user_instructions: self.user_instructions.unwrap_or_default(),
        }
    }
}

pub(crate) fn create_launch_fingerprint(
    params: &Create,
    protocol_version: u32,
) -> Result<String, RpcError> {
    let startup = params
        .startup
        .as_ref()
        .map(|startup| CreateStartupFingerprint {
            connection: startup
                .connection
                .as_ref()
                .map(|connection| CreateConnectionFingerprint {
                    api_format: connection.api_format,
                    base_url: connection.base_url.clone(),
                    api_key_sha256: connection.api_key.as_deref().map(sha256_hex),
                    auth_token_sha256: connection.auth_token.as_deref().map(sha256_hex),
                    headers_sha256: headers_sha256(&connection.headers),
                }),
            context_window: startup.context_window,
            max_output_tokens: startup.max_output_tokens,
            auto_compact_window: startup.auto_compact_window.clone(),
        });
    let model = params.model.as_ref().map(|model| CreateModelSelection {
        provider: &model.provider,
        model_id: &model.model_id,
    });
    let fingerprint = CreateLaunchFingerprint {
        entry: "session.create",
        protocol_version,
        cwd: &params.cwd,
        model,
        model_from_session: &params.model_from_session,
        model_preferences: &params.model_preferences,
        startup,
        system_prompt_sha256: params.system_prompt.as_deref().map(sha256_hex),
        append_system_prompt_sha256: params.append_system_prompt.as_deref().map(sha256_hex),
        instructions: params.instructions(),
        tools: &params.tools,
        skills: &params.skills,
        permission_policy: &params.permission_policy,
        agent_id: &params.agent_id,
        interactive: &params.interactive,
        origin: &params.origin,
        language: &params.language,
        tool_mode: &params.tool_mode,
        worktree: &params.worktree,
        envs: &params.envs,
        default_env: &params.default_env,
    };
    serde_json::to_string(&fingerprint)
        .map_err(|error| RpcError::invalid(format!("launchId fingerprint: {error}")))
}

fn sha256_hex(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))
}

fn headers_sha256(headers: &HashMap<String, String>) -> String {
    let ordered: BTreeMap<&str, &str> = headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&ordered).expect("a header map serializes"))
    )
}

fn launch_conflict() -> RpcError {
    RpcError::app(
        -32000,
        "session_launch_conflict",
        "launchId was already used with different Session creation content",
    )
}

fn session_closed_with_id(session_id: &str) -> RpcError {
    let mut details = BTreeMap::new();
    details.insert("sessionId".into(), Value::String(session_id.into()));
    RpcError {
        code: -32000,
        message: format!("Session {session_id} is closed"),
        data: Some(ErrorData {
            app_error: "session_closed".into(),
            details,
            daemon_busy: None,
        }),
    }
}

async fn create_result_from_key(
    rpc: &RpcService,
    record: crate::storage::LaunchKeyRecord,
    fingerprint: &str,
) -> Result<CreateResult, RpcError> {
    if record.fingerprint != fingerprint {
        return Err(launch_conflict());
    }
    let Some(session_id) = record.session_id.clone() else {
        return Err(RpcError::reloading());
    };
    if rpc.index.closing(&session_id) || rpc.index.closed(&session_id) {
        return Err(session_closed_with_id(&session_id));
    }
    let exists = rpc
        .index
        .session_exists(&session_id)
        .await
        .map_err(RpcError::from)?;
    if !record.published {
        if !exists {
            rpc.index
                .delete_launch_key(
                    record.launch_id.clone(),
                    session_id.clone(),
                    record.created_at_ms,
                )
                .await
                .map_err(RpcError::from)?;
            return Err(RpcError::reloading());
        }
        rpc.index
            .set_launch_published(record.launch_id.clone(), session_id.clone())
            .await
            .map_err(RpcError::from)?;
    } else if !exists {
        return Err(session_closed_with_id(&session_id));
    }
    stored_create_result(rpc, &session_id, record.worktree.as_deref()).await
}

async fn stored_create_result(
    rpc: &RpcService,
    session_id: &str,
    worktree: Option<&str>,
) -> Result<CreateResult, RpcError> {
    let store = rpc
        .index
        .session_store()
        .ok_or_else(|| RpcError::invalid("launchId requires the native store"))?;
    let config = store
        .session_config(session_id)
        .await
        .map_err(RpcError::from)?
        .ok_or_else(|| session_closed_with_id(session_id))?;
    let sequence = store
        .timeline_store()
        .head(&TimelineKey {
            session_id: session_id.to_owned(),
            branch_id: ROOT_BRANCH_ID.to_owned(),
        })
        .await
        .map_err(RpcError::from)?;
    let worktree = worktree
        .map(serde_json::from_str::<crate::worktrees::CreatedWorktreeReply>)
        .transpose()
        .map_err(|error| {
            RpcError::from(AgentError::Storage(format!(
                "the stored create worktree is invalid: {error}"
            )))
        })?;
    Ok(CreateResult {
        session_id: session_id.to_owned(),
        model: dim_agent_types::ModelId {
            provider_id: config.model.provider_id.clone(),
            model_id: config.model.model_id.clone(),
        },
        model_preferences: crate::provider::adopted_selection_preferences(
            config.model.config.as_ref(),
            config.model.metadata.as_ref(),
        ),
        sequence,
        worktree,
        auto_compact_window_elevation: None,
    })
}

enum CreateLaunchReservation {
    None,
    Reserved(crate::storage::LaunchKeyInput),
    Replay(Box<CreateResult>),
}

async fn reserve_create_launch(
    rpc: &RpcService,
    launch: &mut Option<crate::agents::LaunchClaim>,
) -> Result<CreateLaunchReservation, RpcError> {
    let Some(claim) = launch.as_mut() else {
        return Ok(CreateLaunchReservation::None);
    };
    if let Some(record) = rpc
        .index
        .reserve_launch(claim)
        .await
        .map_err(RpcError::from)?
    {
        return create_result_from_key(rpc, record, claim.fingerprint())
            .await
            .map(|result| CreateLaunchReservation::Replay(Box::new(result)));
    }
    Ok(CreateLaunchReservation::Reserved(
        claim.input("{}".into(), None),
    ))
}

fn summary_record(
    host: &crate::agents::AgentHost,
    session: &Session,
) -> dim_agent_runtime::Result<(SessionInfo, crate::agents::SummaryCutoff)> {
    let default = default_line(session)?;
    let line = crate::agents::AgentIndex::host_line(host, session.id(), &default)?;
    let status = line.context().state()?;
    let cutoff = crate::agents::SummaryCutoff {
        preview_through: crate::agents::AgentIndex::host_line(host, session.id(), ROOT_BRANCH_ID)?
            .sequence(),
        activity_through: line.sequence(),
        default,
    };
    Ok((
        SessionInfo {
            session_id: session.id().to_owned(),
            cwd: session.config().cwd.clone(),
            model: dim_agent_types::ModelId {
                provider_id: session.config().model.provider_id.clone(),
                model_id: session.config().model.model_id.clone(),
            },
            created_at: session.created_at(),
            running: status.running,
            sequence: cutoff.preview_through,
            attached_clients: 0,
            agent_id: Some(host.agent_id.clone()),
            origin: None,
            parent_session_id: None,
            archived_at: None,
            title: Some(crate::storage::TitleFields::default()),
        },
        cutoff,
    ))
}

#[derive(Clone, Debug)]
pub(crate) struct ClientIdentity {
    pub channel: dim_agent_capabilities::environment_clients::ClientChannel,
    pub label: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Entry {
    Local,
    Bare,
    Web,
}

pub(crate) enum Reader {
    #[cfg(any(unix, windows))]
    Local(BufReader<ReadHalf<LocalStream>>, Vec<u8>),
    Ws(SplitStream<WebSocket>),
}

pub(crate) enum Writer {
    #[cfg(any(unix, windows))]
    Local(WriteHalf<LocalStream>),
    Ws(SplitSink<WebSocket, Message>),
    #[cfg(any(test, feature = "testing"))]
    Failing(io::ErrorKind),
    #[cfg(test)]
    Stalled,
}

impl Reader {
    async fn next(&mut self) -> io::Result<Option<Vec<u8>>> {
        match self {
            #[cfg(any(unix, windows))]
            Self::Local(reader, bytes) => loop {
                let part = reader.fill_buf().await?;
                if part.is_empty() {
                    return if bytes.is_empty() {
                        Ok(None)
                    } else {
                        Err(io::Error::other("unterminated NDJSON frame"))
                    };
                }
                let newline = part.iter().position(|byte| *byte == b'\n');
                let n = newline.unwrap_or(part.len());
                if bytes.len() + n > MAX_FRAME_BYTES + 1 {
                    return Err(io::Error::other("NDJSON frame exceeds 16 MiB"));
                }
                bytes.extend_from_slice(&part[..n]);
                reader.consume(n + usize::from(newline.is_some()));
                if newline.is_some() {
                    if bytes.last() == Some(&b'\r') {
                        bytes.pop();
                    }
                    if bytes.len() > MAX_FRAME_BYTES {
                        return Err(io::Error::other("NDJSON frame exceeds 16 MiB"));
                    }
                    return Ok(Some(std::mem::take(bytes)));
                }
                if bytes.len() > MAX_FRAME_BYTES && bytes.last() != Some(&b'\r') {
                    return Err(io::Error::other("NDJSON frame exceeds 16 MiB"));
                }
            },
            Self::Ws(reader) => loop {
                match reader.next().await {
                    Some(Ok(Message::Text(text))) => return Ok(Some(text.as_bytes().to_vec())),
                    Some(Ok(Message::Close(_))) | None => return Ok(None),
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                    Some(Ok(Message::Binary(_))) => {
                        return Err(io::Error::other("expected a text message"));
                    }
                    Some(Err(error)) => return Err(io::Error::other(error)),
                }
            },
        }
    }
}

impl Writer {
    async fn write(&mut self, bytes: Vec<u8>) -> io::Result<()> {
        match self {
            #[cfg(any(unix, windows))]
            Self::Local(writer) => {
                writer.write_all(&bytes).await?;
                writer.write_all(b"\n").await?;
                writer.flush().await
            }
            Self::Ws(writer) => writer
                .send(Message::Text(
                    String::from_utf8(bytes).map_err(io::Error::other)?.into(),
                ))
                .await
                .map_err(io::Error::other),
            #[cfg(any(test, feature = "testing"))]
            Self::Failing(kind) => Err(io::Error::from(*kind)),
            #[cfg(test)]
            Self::Stalled => std::future::pending().await,
        }
    }
}

pub(crate) struct Connection {
    pub(crate) id: String,
    pub(crate) version: OnceLock<u32>,
    pub(crate) features: OnceLock<Vec<String>>,
    submission_authorization: OnceLock<crate::managed_provider::ExecutionAuthorization>,
    pub(crate) instance: OnceLock<String>,
    client: OnceLock<ClientIdentity>,
    pub(crate) entry: Entry,
    hub: Arc<ConnectionHub>,
    pub(crate) closed: CancellationToken,
    pub(crate) sender: Sender,
    close: CloseRecorder,
    finished: AtomicBool,
    shutdown_reply: Mutex<Option<(RequestId, Option<Arc<DrainControl>>)>>,
    ids: Mutex<HashMap<RequestId, Option<CancellationToken>>>,
    attachments: Mutex<HashMap<String, Attachment>>,
    transitions: tokio::sync::Mutex<()>,
    next_attachment: AtomicU64,
    attention_watch: OnceLock<()>,
}
struct Inflight {
    connection: Arc<Connection>,
    id: RequestId,
}
impl Drop for Inflight {
    fn drop(&mut self) {
        self.connection
            .ids
            .lock()
            .expect("request identities")
            .remove(&self.id);
    }
}

pub(crate) struct DirectConnection {
    id: String,
    features: Vec<String>,
    connection: Weak<Connection>,
    closed: CancellationToken,
    unloading: CancellationToken,
}
impl DirectConnection {
    fn new(connection: &Arc<Connection>, unloading: &CancellationToken) -> Arc<Self> {
        let mut features = connection.features.get().cloned().unwrap_or_default();
        if connection.version.get().copied().unwrap_or(0) < 3 {
            features.retain(|feature| feature != dim_agent_types::THREAD_REF_FEATURE);
        }
        Arc::new(Self {
            id: connection.id.clone(),
            features,
            connection: Arc::downgrade(connection),
            closed: connection.closed.clone(),
            unloading: unloading.clone(),
        })
    }
    fn frame(
        &self,
        method: &str,
        params: serde_json::Map<String, Value>,
    ) -> Result<Frame, NotifyError> {
        let Some(connection) = self.connection.upgrade() else {
            return Err(NotifyError::Gone);
        };
        if self.closed.is_cancelled() || self.unloading.is_cancelled() {
            return Err(NotifyError::Gone);
        }
        connection
            .sender
            .hold(Outbound::message(method.to_owned(), params))
            .map_err(|admission| match admission {
                Admission::TooLarge => NotifyError::TooLarge,
                Admission::Full { .. } | Admission::Closed => NotifyError::Gone,
            })
    }
    fn write(&self, frame: Frame) -> Result<(), NotifyError> {
        let Some(connection) = self.connection.upgrade() else {
            return Err(NotifyError::Gone);
        };
        if connection.sender.push(frame) {
            Ok(())
        } else {
            Err(NotifyError::Gone)
        }
    }
}
impl CallerConnection for DirectConnection {
    fn id(&self) -> &str {
        &self.id
    }
    fn features(&self) -> &[String] {
        &self.features
    }
    fn notify(
        &self,
        method: &str,
        params: serde_json::Map<String, Value>,
    ) -> Result<(), NotifyError> {
        self.write(self.frame(method, params)?)
    }
    fn closed(&self) -> BoxFuture<'static, ()> {
        let (closed, unloading) = (self.closed.clone(), self.unloading.clone());
        Box::pin(async move {
            tokio::select! {
                _ = closed.cancelled() => {}
                _ = unloading.cancelled() => {}
            }
        })
    }
    fn is_closed(&self) -> bool {
        self.closed.is_cancelled() || self.unloading.is_cancelled()
    }
}

pub(crate) struct CallSink {
    direct: Arc<DirectConnection>,
    state: Mutex<CallState>,
    released: CancellationToken,
}
enum CallState {
    Held(Vec<Frame>),
    Released,
}
impl CallSink {
    fn new(connection: &Arc<Connection>, unloading: &CancellationToken) -> Arc<Self> {
        Arc::new(Self {
            direct: DirectConnection::new(connection, unloading),
            state: Mutex::new(CallState::Held(Vec::new())),
            released: CancellationToken::new(),
        })
    }
    fn direct(&self) -> Arc<DirectConnection> {
        self.direct.clone()
    }
    fn release(&self) {
        {
            let mut state = self.state.lock().expect("held notifications");
            if let CallState::Held(frames) = &mut *state {
                for frame in frames.drain(..) {
                    let _ = self.direct.write(frame);
                }
            }
            *state = CallState::Released;
        }
        self.released.cancel();
    }
}
impl Drop for CallSink {
    fn drop(&mut self) {
        self.released.cancel();
    }
}
impl CallerConnection for CallSink {
    fn id(&self) -> &str {
        self.direct.id()
    }
    fn features(&self) -> &[String] {
        self.direct.features()
    }
    fn notify(
        &self,
        method: &str,
        params: serde_json::Map<String, Value>,
    ) -> Result<(), NotifyError> {
        let frame = self.direct.frame(method, params)?;
        let mut state = self.state.lock().expect("held notifications");
        match &mut *state {
            CallState::Held(frames) => frames.push(frame),
            CallState::Released => {
                drop(state);
                self.direct.write(frame)?;
            }
        }
        Ok(())
    }
    fn closed(&self) -> BoxFuture<'static, ()> {
        self.direct.closed()
    }
    fn is_closed(&self) -> bool {
        self.direct.is_closed()
    }
    fn is_released(&self) -> bool {
        self.released.is_cancelled()
    }
    fn released(&self) -> BoxFuture<'static, ()> {
        let released = self.released.clone();
        Box::pin(async move { released.cancelled().await })
    }
}
impl Connection {
    fn new(
        hub: Arc<ConnectionHub>,
        entry: Entry,
        closing: CancellationToken,
    ) -> (Arc<Self>, tokio::sync::mpsc::UnboundedReceiver<Frame>) {
        let closed = closing.child_token();
        let close = CloseRecorder::default();
        let (sender, receiver) = Sender::new(closed.clone(), close.clone());
        let connection = Arc::new(Self {
            id: uuid::Uuid::new_v4().to_string(),
            version: OnceLock::new(),
            features: OnceLock::new(),
            submission_authorization: OnceLock::new(),
            instance: OnceLock::new(),
            client: OnceLock::new(),
            entry,
            closed,
            sender,
            close,
            finished: AtomicBool::new(false),
            shutdown_reply: Mutex::new(None),
            hub,
            ids: Mutex::new(HashMap::new()),
            attachments: Mutex::new(HashMap::new()),
            transitions: tokio::sync::Mutex::new(()),
            next_attachment: AtomicU64::new(1),
            attention_watch: OnceLock::new(),
        });
        connection
            .hub
            .connections
            .lock()
            .expect("connection index")
            .insert(connection.id.clone(), Arc::downgrade(&connection));
        (connection, receiver)
    }
    async fn run(
        self: Arc<Self>,
        mut reader: Reader,
        writer: Writer,
        outbound: tokio::sync::mpsc::UnboundedReceiver<Frame>,
    ) {
        let local = self.entry == Entry::Local;
        let closed = self.closed.clone();
        let timeout = self.hub.config().write_timeout;
        let writer_task = tokio::spawn(Self::write_loop(
            closed.clone(),
            timeout,
            self.close.clone(),
            outbound,
            writer,
        ));
        let deadline = tokio::time::Instant::now() + self.hub.config().hello_timeout;
        let mut hello = false;
        let mut first_operation = true;
        loop {
            let frame = tokio::select! {
                biased;
                _=self.closed.cancelled()=>break,
                _=tokio::time::sleep_until(deadline),if !hello=>{
                    self.close.record(CloseReason::HelloTimeout);
                    break;
                },
                result=reader.next()=>match result{
                    Ok(Some(frame))=>frame,
                    Ok(None)=>{
                        self.close.record(CloseReason::ReadEof);
                        break;
                    }
                    Err(error)=>{
                        self.close.record(CloseReason::ReadError{kind:error.kind()});
                        break;
                    }
                },
            };
            let request = match decode(&frame) {
                Ok(request) => request,
                Err((id, error)) => {
                    let _ = self.sender.send(
                        Outbound::Error {
                            jsonrpc: "2.0",
                            id,
                            error,
                        },
                        false,
                    );
                    continue;
                }
            };
            if !hello {
                match request.call {
                    Call::Hello(params)
                        if (params.submission_authorization.is_none()
                            || (self.entry == Entry::Local && params.protocol_version == 4))
                            && (1..=PROTOCOL_VERSION).contains(&params.protocol_version)
                            && (self.entry != Entry::Web
                                || params.protocol_version == PROTOCOL_VERSION) =>
                    {
                        let handshake = {
                            match self.hub.admit() {
                                Err(error) => Err((true, error)),
                                Ok(_admitted) => {
                                    let declared = match &params.client_kind {
                                        ClientKind::Cli => DeclaredClientKind::Cli,
                                        ClientKind::Web => DeclaredClientKind::Web,
                                        ClientKind::Other => DeclaredClientKind::Other,
                                    };
                                    self.client
                                        .set(ClientIdentity {
                                            channel: ClientChannel::declared(
                                                declared,
                                                params.client_name.as_deref(),
                                            ),
                                            label: params.client_name.clone(),
                                        })
                                        .ok();
                                    self.hub
                                        .with_rpc(|rpc| {
                                            if rpc.stopping.is_cancelled() {
                                                return Err(RpcError::reloading());
                                            }
                                            if params.protocol_version == PROTOCOL_VERSION
                                                && self.entry != Entry::Bare
                                            {
                                                self.follow_ui_extensions().map_err(|error| {
                                                    RpcError::service(
                                                        "service_unavailable",
                                                        error.to_string(),
                                                    )
                                                })?;
                                            }
                                            let instance =
                                                rpc.index.server_instance_id().to_owned();
                                            self.instance
                                                .set(instance.clone())
                                                .expect("first handshake");
                                            Ok((
                                                instance,
                                                params
                                                    .submission_authorization
                                                    .as_ref()
                                                    .is_some_and(|auth| {
                                                        rpc.supports_submission(auth)
                                                    }),
                                                rpc.management
                                                    .listed()
                                                    .into_iter()
                                                    .map(|decl| decl.name)
                                                    .collect::<Vec<_>>(),
                                            ))
                                        })
                                        .and_then(|instance| instance)
                                        .map_err(|error| (false, error))
                                }
                            }
                        };
                        let (instance_id, authorized_submit, methods) = match handshake {
                            Ok(instance) => instance,
                            Err((closing, error)) => {
                                if closing {
                                    self.close.record(CloseReason::ServerStopping);
                                    if let Ok(Some(written)) = self
                                        .sender
                                        .send(Outbound::result(request.id, Err(error)), true)
                                    {
                                        let _ = tokio::time::timeout(timeout, written).await;
                                    }
                                    break;
                                }
                                let _ = self
                                    .sender
                                    .send(Outbound::result(request.id, Err(error)), false);
                                continue;
                            }
                        };
                        let _ = self.sender.send(
                            Outbound::result(
                                request.id,
                                Ok(Reply::Hello(HelloResult {
                                    instance_id,
                                    server_version: SERVER_VERSION,
                                    build_id: dim_agent_capabilities::build::build_id()
                                        .map(str::to_owned),
                                    protocol_version: params.protocol_version,
                                    daemon_profile: self.hub.config().daemon_profile.clone(),
                                    features: (params.protocol_version >= 3).then(|| {
                                        let trusted = self.entry != Entry::Bare;
                                        let mut features =
                                            if trusted || !self.hub.config().protected_profile() {
                                                let mut methods = vec![
                                                    "session.summaries",
                                                    "session.summaries.attention",
                                                    "session.summaries.branches",
                                                    "session.attention.list",
                                                    "session.attention.watch",
                                                    "session.active",
                                                    "daemon.shutdown.completed",
                                                    "daemon.shutdown.ifIdle",
                                                    "daemon.shutdown.drain",
                                                ];
                                                if self.hub.config().database_path.is_some() {
                                                    methods.push("session.catalog");
                                                    methods.push("session.catalog.cancel");
                                                    methods.push("session.catalog.origins");
                                                    methods.push("session.catalog.workspaces");
                                                    methods.push("session.catalog.includeClosed");
                                                    methods.push("session.catalog.archived");
                                                    methods.push("session.catalog.acpHistory");
                                                    methods.push("session.catalog.automation");
                                                    methods.push("session.catalog.sessionIds");
                                                    methods.push("session.workspace.summaries");
                                                }
                                                methods
                                            } else {
                                                vec![]
                                            };
                                        if self.hub.config().session_execution
                                            && (trusted || !self.hub.config().protected_profile())
                                        {
                                            if dim_agent_runtime::has_part(
                                                &self.hub.parts,
                                                dim_agent_runtime::PartScope::Session,
                                                "SessionTitle",
                                            ) {
                                                features.push("session.rename");
                                            }
                                            if dim_agent_runtime::has_part(
                                                &self.hub.parts,
                                                dim_agent_runtime::PartScope::Session,
                                                "GoalSession",
                                            ) {
                                                features.push("session.goal");
                                            }
                                            features.extend([
                                                "session.history",
                                                "session.branches",
                                                "session.branch.get",
                                                "session.branch.rename",
                                                "session.model.get",
                                                "session.turn.get",
                                                "session.turn.get.inputId",
                                                "session.input.pending.blockPresence",
                                                "session.submit",
                                                "session.submit.webSearch",
                                                "session.submit.requireDefault",
                                                "session.stop",
                                                "session.keys",
                                                "session.input_lookup",
                                                "session.create",
                                                "session.delete",
                                                "session.archive",
                                                "session.unarchive",
                                                "agent.get",
                                                "agent.update",
                                                "agent.delete",
                                                "session.export",
                                                "session.model.progress",
                                                dim_agent_types::SESSION_LAGGED_FEATURE,
                                                "session.methods",
                                                "session.branch_create",
                                                BRANCH_CREATE_TITLE_FEATURE,
                                                crate::protocol::BRANCH_CREATE_KEY_FEATURE,
                                                crate::protocol::BRANCH_REPLACE_FEATURE,
                                                "session.branch_end",
                                                "session.branch_set_default",
                                                "session.create.origin",
                                                "session.language",
                                                "session.tool_mode",
                                                "session.create.toolMode",
                                                "session.attach.expectedCwd",
                                                "session.attach.expectedConfig",
                                                FEATURE_AGENT_DRIVERS_V1,
                                            ]);
                                            if self.hub.config().database_path.is_some() {
                                                features.push("session.create.launchId");
                                            }
                                            if self.hub.config().product_home.is_some() {
                                                features
                                                    .push("session.create.clearModelPreferences");
                                            }
                                            if self.hub.config().database_path.is_some()
                                                && self.hub.config().product_home.is_some()
                                            {
                                                features.extend([
                                                    "session.create.worktree",
                                                    "sessions.launch.worktree",
                                                ]);
                                            }
                                            if params.protocol_version >= 3 {
                                                features.extend([
                                                    "session.create.envs",
                                                    crate::protocol::SESSION_ENV_ON_DEMAND_FEATURE,
                                                    "session.history.display",
                                                    "session.history.detail",
                                                    dim_agent_types::MCP_IDENTITY_FEATURE,
                                                    dim_agent_types::APPROVAL_TOOL_FEATURE,
                                                    dim_agent_types::APPROVAL_GRANT_FEATURE,
                                                    dim_agent_types::MCP_ELICITATION_FORM_FEATURE,
                                                    dim_agent_types::MCP_ELICITATION_URL_FEATURE,
                                                ]);
                                            }
                                            if trusted {
                                                features.push("session.model.preview");
                                            }
                                            if local && self.hub.config().product_home.is_some() {
                                                features.push("account.plan.expiration");
                                                features.push("session.create.modelFromSession");
                                                features.push(
                                                    "session.model.update.requireExpiredRoute",
                                                );
                                            }
                                            if self.hub.config().database_path.is_some() {
                                                features.push("session.fork");
                                                if params.protocol_version >= 4 {
                                                    features.push("session.fork.branch");
                                                }
                                                features.push("session.fork.expectedConfig");
                                                features.push("session.import");
                                                features.push("session.history.latestTurn");
                                                if params.protocol_version >= 3 {
                                                    features
                                                        .push(dim_agent_types::THREAD_REF_FEATURE);
                                                    features.push("session.history.display.tail");
                                                    features
                                                        .push("session.history.display.transcript");
                                                    features
                                                        .push("session.history.display.entries");
                                                }
                                            }
                                            if local && params.protocol_version == 4 {
                                                let config = self.hub.config();
                                                let stored = config.database_path.is_some();
                                                if config.product_home.is_some() {
                                                    features
                                                        .push("session.model.update.expectedModel");
                                                }
                                                for (name, available) in [
                                                    ("session.submit.authorization.binding", true),
                                                    (
                                                        "session.submit.authorization",
                                                        authorized_submit,
                                                    ),
                                                    ("session.fork.resolve", stored),
                                                ] {
                                                    if available
                                                        && params
                                                            .features
                                                            .iter()
                                                            .any(|feature| feature == name)
                                                    {
                                                        features.push(name);
                                                    }
                                                }
                                            }
                                        }
                                        if trusted && self.hub.config().local_execution() {
                                            for mode in &self.hub.config().tool_modes {
                                                match mode {
                                                    dim_agent_types::ToolMode::Codemode => {
                                                        features.push("session.tool_mode.codemode")
                                                    }
                                                    dim_agent_types::ToolMode::Shell => {
                                                        features.push("session.tool_mode.shell")
                                                    }
                                                    dim_agent_types::ToolMode::Normal => {}
                                                }
                                            }
                                            features.extend(LOCAL_EXECUTION_METHODS);
                                            features.push(HOST_INSTRUCTIONS_FEATURE);
                                            features.push(HOST_INSTRUCTIONS_UPDATE_FEATURE);
                                            features.push(HOST_INSTRUCTIONS_REENABLE_FEATURE);
                                            features.push(HOST_SKILLS_FEATURE);
                                            features.push(HOST_SKILLS_UPDATE_FEATURE);
                                        }
                                        if local {
                                            if params.protocol_version == PROTOCOL_VERSION
                                                && self.hub.config().local_execution()
                                                && self.hub.config().database_path.is_some()
                                            {
                                                features
                                                    .push(dim_agent_types::native_files::UPLOAD);
                                            }
                                            features.extend(WEB_ENTRY_METHODS);
                                            features.extend(UI_HOST_METHODS);
                                            features.push("ui.leaf.2");
                                        }
                                        let mut features: Vec<String> =
                                            features.into_iter().map(str::to_owned).collect();
                                        if trusted
                                            && params.protocol_version >= 3
                                            && methods
                                                .iter()
                                                .any(|method| method == "environments.e2b.connect")
                                        {
                                            features
                                                .push(SESSION_ENV_PROVISION_E2B_FEATURE.to_owned());
                                        }
                                        features.extend(
                                            methods
                                                .into_iter()
                                                .filter(|method| {
                                                    local
                                                        || WEB_MANAGEMENT_METHODS
                                                            .contains(&method.as_str())
                                                })
                                                .filter(|_| trusted),
                                        );
                                        if !self.hub.config().mcp_disable_local_stdio
                                            && features.iter().any(|method| {
                                                method == "mcp.temporary.capabilities"
                                            })
                                        {
                                            features.push("mcp.temporary.stdio".to_owned());
                                        }
                                        if params.submission_authorization.is_some() {
                                            features.retain(|name| {
                                                BoundAccess::feature(name)
                                                    .allowed(authorized_submit)
                                            });
                                        }
                                        features
                                    }),
                                })),
                            ),
                            false,
                        );
                        self.version
                            .set(params.protocol_version)
                            .expect("first handshake");
                        if let Some(binding) = params.submission_authorization {
                            assert!(self.submission_authorization.set(binding).is_ok());
                        }
                        self.features.set(params.features).expect("first handshake");
                        hello = true;
                    }
                    Call::Hello(params) => {
                        self.close.record(CloseReason::UnsupportedProtocol {
                            requested: params.protocol_version,
                        });
                        if let Ok(Some(ack)) = self.sender.send(
                            Outbound::result(
                                request.id,
                                Err(RpcError::app(
                                    -32000,
                                    "protocol_version",
                                    "Unsupported protocol version",
                                )),
                            ),
                            true,
                        ) {
                            let _ = tokio::time::timeout(timeout, ack).await;
                        }
                        break;
                    }
                    _ => {
                        let _ = self.sender.send(
                            Outbound::result(
                                request.id,
                                Err(RpcError::wire(-32600, "hello is required")),
                            ),
                            false,
                        );
                    }
                }
            } else if let Call::Contributed { method, params } = &request.call
                && method == dim_agent_types::native_files::UPLOAD
            {
                let result = match &mut reader {
                    #[cfg(any(unix, windows))]
                    Reader::Local(input, _)
                        if first_operation && self.version.get() == Some(&PROTOCOL_VERSION) =>
                    {
                        crate::transport::upload::receive(&self.hub, &self, params.clone(), input)
                            .await
                    }
                    _ => {
                        let _ = self.sender.send(
                            Outbound::result(request.id, Err(RpcError::unknown_method())),
                            false,
                        );
                        continue;
                    }
                };
                if let Ok(Some(written)) =
                    self.sender.send(Outbound::result(request.id, result), true)
                {
                    let _ = tokio::time::timeout(timeout, written).await;
                }
                self.close.record(CloseReason::UploadComplete);
                break;
            } else if !crate::control::is_ready(&self.hub.control) {
                let _ = self.sender.send(
                    Outbound::result(
                        request.id,
                        Err(RpcError::wire(-32603, "Server is shutting down")),
                    ),
                    false,
                );
            } else {
                first_operation = false;
                let id = request.id.clone();
                if let Err(error) = self.hub.with_rpc(|rpc| rpc.request(&self, request)) {
                    let _ = self.sender.send(Outbound::result(id, Err(error)), false);
                }
            }
        }
        if self.hub.closing.is_cancelled() {
            self.close.record(CloseReason::HubShutdown);
        }
        self.finish().await;
        let mut writer = writer_task.await.unwrap_or_default();
        if let Some((id, drain)) = self.shutdown_reply.lock().expect("shutdown reply").take()
            && !drain.is_some_and(|drain| drain.aborted.load(Ordering::Acquire))
        {
            let control = self.hub.control.clone();
            self.hub.replies.spawn(async move {
                let success = crate::control::settled(&control).await;
                let result = if success {
                    Ok(Reply::empty())
                } else {
                    Err(RpcError::app(
                        -32000,
                        "shutdown_failed",
                        "Daemon cleanup failed",
                    ))
                };
                if let (Some(writer), Ok(bytes)) = (
                    writer.as_mut(),
                    serde_json::to_vec(&Outbound::result(id, result)),
                ) {
                    let _ = tokio::time::timeout(timeout, writer.write(bytes)).await;
                }
            });
        }
    }
    async fn write_loop(
        closed: CancellationToken,
        timeout: Duration,
        close: CloseRecorder,
        mut outbound: tokio::sync::mpsc::UnboundedReceiver<Frame>,
        mut writer: Writer,
    ) -> Option<Writer> {
        loop {
            let mut frame = tokio::select! {
                biased;
                _ = closed.cancelled() => break,
                frame = outbound.recv() => match frame {
                    Some(frame) => frame,
                    None => break,
                },
            };
            let bytes = std::mem::take(&mut frame.bytes);
            match tokio::time::timeout(timeout, writer.write(bytes)).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    close.record(CloseReason::WriteError { kind: error.kind() });
                    closed.cancel();
                    return None;
                }
                Err(_) => {
                    close.record(CloseReason::WriteTimeout);
                    closed.cancel();
                    return None;
                }
            }
            if let Some(ack) = frame.written.take() {
                let _ = ack.send(());
            }
            if let Some(after_write) = frame.after_write.take() {
                after_write();
            }
        }
        Some(writer)
    }
    fn is_attached(&self, id: &str) -> bool {
        self.attachments
            .lock()
            .expect("attachments")
            .contains_key(id)
    }
    async fn scoped_route_admission(
        &self,
        rpc: &RpcService,
        usage: &SessionUse,
    ) -> Result<tokio::sync::OwnedMutexGuard<()>, RpcError> {
        let admission = usage.admission().await;
        let session = &usage.session;
        let conflict = || {
            RpcError::service(
                "provider_route_conflict",
                "Temporary routing requires a Session without active work or another client",
            )
        };
        if session.is_closing() || !usage.is_exclusive(self.is_attached(session.id())) {
            return Err(conflict());
        }
        for branch in lines(session)?
            .into_iter()
            .filter(|line| !ended_head(session, &line.id).unwrap_or(None).is_some())
        {
            let line = rpc_line(rpc.index.as_ref(), session.id(), &branch.id)?;
            let dispatched = line.dispatch();
            let publication = line.publication();
            if dispatched.failure.is_some()
                || publication.has_pending()
                || dispatched.sequence < publication.sequence()
                || line.context().state()?.running
            {
                return Err(conflict());
            }
        }
        Ok(admission)
    }
    fn channel(&self) -> ClientChannel {
        self.client
            .get()
            .map_or(ClientChannel::Unknown, |identity| identity.channel)
    }
    fn label(&self) -> Option<String> {
        self.client
            .get()
            .and_then(|identity| identity.label.clone())
    }
    async fn finish(&self) {
        if self.finished.swap(true, Ordering::SeqCst) {
            return;
        }
        if self.hub.abort_drain_on_close(&self.id) {
            *self.shutdown_reply.lock().expect("shutdown reply") = None;
        }
        self.closed.cancel();
        let attached_sessions = self.attachments.lock().expect("attachments").len();
        let reason = self.close.take().unwrap_or(CloseReason::Cancelled);
        let instance_changed = matches!(reason, CloseReason::ServerInstanceChanged);
        let channel = self.channel();
        let client = self.label().unwrap_or_else(|| "unknown".to_owned());
        tracing::warn!(
            connection_id = %self.id,
            entry = ?self.entry,
            channel = channel.as_str(),
            %client,
            attached_sessions,
            instance_changed,
            reason = %reason,
            "App Server connection closed",
        );
        let _ = self
            .hub
            .with_rpc(|rpc| rpc.callers.close_connection(&self.id));
        if self.entry == Entry::Local {
            self.hub.web.release(&self.id).await;
        }
        self.hub.ui.release(&self.id);
        self.hub.clear_ui_presence(&self.id);
        let _transition = self.transitions.lock().await;
        let (sessions, attachments): (Vec<String>, Vec<Attachment>) = {
            let mut attachments = self.attachments.lock().expect("attachments");
            let sessions = attachments.keys().cloned().collect();
            (
                sessions,
                attachments
                    .drain()
                    .map(|(_, attachment)| attachment)
                    .collect(),
            )
        };
        for session in sessions {
            self.hub.notify_clients(&session);
        }
        for attachment in attachments {
            attachment.retire().await;
        }
        drop(_transition);
        self.hub
            .connections
            .lock()
            .expect("connection index")
            .remove(&self.id);
    }
    async fn answer(
        self: Arc<Self>,
        id: RequestId,
        guard: Inflight,
        accepted: Accepted,
        sink: Arc<CallSink>,
    ) {
        let Accepted {
            reply,
            settled,
            registration,
        } = accepted;
        let result = reply
            .await
            .unwrap_or_else(|_| Err(RpcError::wire(-32603, "Method operation failed")))
            .map(Reply::Contributed);
        let _ = self.sender.send(Outbound::result(id, result), false);
        sink.release();
        if let Some(registration) = registration {
            registration.finish();
        }
        drop(guard);
        let _ = settled.await;
    }
    fn progress(
        self: &Arc<Self>,
        id: &RequestId,
        method: &str,
    ) -> impl Fn(Value) + Send + Sync + 'static {
        let (connection, id, method) = (self.clone(), id.clone(), method.to_owned());
        move |data| {
            connection
                .sender
                .offer(Outbound::notice(Notification::Progress(ProgressNotice {
                    id: id.clone(),
                    method: method.clone(),
                    data,
                })));
        }
    }
    async fn session_method(
        &self,
        rpc: &RpcService,
        method: String,
        params: Value,
        site: CallSite,
        progress: impl Fn(Value) + Send + Sync + 'static,
    ) -> Result<(Accepted, SessionUse), RpcError> {
        let session_id = params
            .get("sessionId")
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::invalid("sessionId is required"))?
            .to_owned();
        if !rpc.config.session_execution {
            return Err(integration_pending());
        }
        self.authorize(rpc, &session_id)?;
        let usage = rpc.index.acquire(&session_id).await?;
        if rpc.stopping.is_cancelled() {
            return Err(RpcError::reloading());
        }
        if self.hub.is_draining()
            && !matches!(
                method.as_str(),
                "session.question.respond"
                    | "session.mcp_elicitation.respond"
                    | "shell.stop"
                    | "session.input.withdraw"
            )
            && crate::methods::session_is_mutating(&usage.session, &method)
        {
            return Err(daemon_draining_error());
        }
        let accepted = crate::methods::session_call(
            &rpc.loader,
            &usage.session,
            method,
            params,
            Some(site),
            rpc.unloading.clone(),
            progress,
        )?;
        Ok((accepted, usage))
    }
    pub(crate) fn require_bound_access(
        &self,
        rpc: &RpcService,
        access: BoundAccess,
    ) -> Result<(), RpcError> {
        if let Some(auth) = self.submission_authorization.get()
            && !access.allowed(rpc.supports_submission(auth))
        {
            return Err(RpcError::unknown_method());
        }
        Ok(())
    }
    fn admit_entry(&self, rpc: &RpcService, call: &Call) -> Result<(), RpcError> {
        if matches!(call, Call::Contributed { method, .. } if method == "attachment.import")
            && self.entry != Entry::Local
        {
            return Err(RpcError::app(
                -32000,
                "local_transport_required",
                "File-path import requires a local connection",
            ));
        }
        if self.submission_authorization.get().is_some()
            && let Call::ApprovalRespond(params) = call
            && params.grant_scope.is_some()
        {
            return Err(RpcError::invalid(
                "Bound connections only support one-time approval decisions",
            ));
        }
        if let (Some(auth), Call::Create(create)) = (self.submission_authorization.get(), call) {
            let Create {
                cwd: _,
                launch_id: _,
                interactive: Some(true),
                model:
                    Some(ModelSelection {
                        provider: Some(provider),
                        model_id: Some(model),
                    }),
                envs: None,
                default_env: None,
                model_from_session: None,
                model_preferences: None,
                startup: None,
                system_prompt: None,
                append_system_prompt: None,
                project_instructions: None,
                user_instructions: None,
                tools: None,
                skills: None,
                permission_policy: None,
                agent_id: None,
                origin: None,
                language: None,
                tool_mode: None,
                worktree: None,
            } = create.as_ref()
            else {
                return Err(RpcError::invalid(
                    "Expected a plain interactive session with an explicit model",
                ));
            };
            if provider != &auth.provider_id || model.is_empty() {
                return Err(RpcError::invalid(
                    "Session model does not match the connection authorization",
                ));
            }
        }
        match self.entry {
            Entry::Local => Ok(()),
            Entry::Web => {
                if let Call::Contributed { method, params } = call
                    && matches!(
                        method.as_str(),
                        "environments.links.install" | "environments.links.set"
                    )
                    && params
                        .get("releaseUrl")
                        .is_some_and(|value| !value.is_null())
                {
                    return Err(RpcError::app(
                        -32000,
                        "local_transport_required",
                        "Custom link releaseUrl requires a local connection",
                    ));
                }
                let allowed = match call {
                    Call::Shutdown(_) => false,
                    Call::Contributed { method, params } => {
                        if matches!(method.as_str(), "settings.read" | "settings.update") {
                            params
                                .get("source")
                                .and_then(Value::as_str)
                                .is_some_and(|source| WEB_SETTINGS_SOURCES.contains(&source))
                        } else {
                            !rpc.management.holds(method)
                                || WEB_MANAGEMENT_METHODS.contains(&method.as_str())
                        }
                    }
                    call if call.driver_management_method().is_some() => call
                        .driver_management_method()
                        .is_some_and(|method| WEB_MANAGEMENT_METHODS.contains(&method)),
                    call => !call.is_web_entry() && !call.is_ui_host(),
                };
                if allowed {
                    Ok(())
                } else {
                    Err(RpcError::app(
                        -32601,
                        "unknown_method",
                        "Method is unavailable on the web entry",
                    ))
                }
            }
            Entry::Bare if call.driver_management_method().is_some() => Err(RpcError::app(
                -32000,
                "local_transport_required",
                "Driver management requires a protected local connection",
            )),
            Entry::Bare
                if rpc.config.protected_profile()
                    && !matches!(call, Call::Hello(_) | Call::Ping) =>
            {
                Err(RpcError::app(
                    -32000,
                    "local_transport_required",
                    "Execution and management require a protected local connection",
                ))
            }
            Entry::Bare => Ok(()),
        }
    }
    fn admit(self: &Arc<Self>, request: &Request) -> Result<Inflight, RpcError> {
        let mut ids = self.ids.lock().expect("request identities");
        if ids.contains_key(&request.id) {
            return Err(RpcError::invalid("Request id is already in flight"));
        }
        let control = matches!(
            request.call,
            Call::Stop(_)
                | Call::Close(_)
                | Call::Delete(_)
                | Call::Archive(_)
                | Call::Unarchive(_)
                | Call::AgentDelete(_)
                | Call::AgentClose(_)
                | Call::ExecStop(_)
                | Call::Detach(_)
                | Call::ApprovalRespond(_)
                | Call::Shutdown(_)
                | Call::CatalogCancel(_)
        );
        if ids.len() >= MAX_REQUESTS + if control { CONTROL_RESERVE } else { 0 } {
            return Err(RpcError::app(
                -32000,
                "connection_busy",
                "Connection request limit reached",
            ));
        }
        let cancel = matches!(
            request.call,
            Call::Catalog(_) | Call::Summaries(_) | Call::WorkspaceSummaries(_)
        )
        .then(|| self.closed.child_token());
        ids.insert(request.id.clone(), cancel);
        Ok(Inflight {
            connection: self.clone(),
            id: request.id.clone(),
        })
    }
    fn session(&self, rpc: &RpcService, id: &str) -> Result<Session, RpcError> {
        rpc.index
            .session(id)
            .map(|(_, session)| session)
            .ok_or_else(RpcError::closed)
    }
    fn protocol_version(&self) -> u32 {
        *self.version.get().expect("handshake precedes requests")
    }
    pub(crate) fn offers(&self, feature: &str) -> bool {
        self.features
            .get()
            .is_some_and(|features| features.iter().any(|offered| offered == feature))
    }
    pub(crate) fn mcp_identity(&self) -> bool {
        self.offers(dim_agent_types::MCP_IDENTITY_FEATURE)
    }
    pub(crate) fn web_search_input(&self) -> bool {
        self.offers(dim_agent_types::WEB_SEARCH_FEATURE)
    }
    pub(crate) fn thread_ref_input(&self) -> bool {
        self.protocol_version() >= 3 && self.offers(dim_agent_types::THREAD_REF_FEATURE)
    }
    pub(crate) fn replace_marker(&self) -> bool {
        self.protocol_version() >= 3 && self.offers(crate::protocol::BRANCH_REPLACE_FEATURE)
    }
    pub(crate) fn warnings_for(
        &self,
        warnings: Vec<dim_agent_types::SubmitWarning>,
    ) -> Vec<dim_agent_types::SubmitWarning> {
        if self.protocol_version() < 3 {
            return Vec::new();
        }
        let thread_ref = self.thread_ref_input();
        warnings
            .into_iter()
            .map(|warning| {
                if thread_ref {
                    warning
                } else {
                    warning.without_code()
                }
            })
            .collect()
    }
    pub(crate) fn reject_without_prior_history(
        &self,
        rpc: &RpcService,
        session_id: &str,
        action: &str,
    ) -> Result<(), RpcError> {
        if let Some(host) = rpc.index.host_by_session(session_id)
            && let Some(driver) = &host.driver
            && !driver.prior_history
        {
            return Err(RpcError::app(
                -32000,
                "unsupported",
                format!(
                    "External agent driver `{}` does not support {action} with prior history",
                    driver.driver_id
                ),
            ));
        }
        Ok(())
    }
    fn unnamed_branch(&self, session: &Session) -> Result<String, AgentError> {
        if self.projection_carries_the_root_alone() {
            Ok(ROOT_BRANCH_ID.to_owned())
        } else {
            default_line(session)
        }
    }
    fn projection_carries_the_root_alone(&self) -> bool {
        self.protocol_version() == 1
    }
    fn validate_call(&self, rpc: &RpcService, call: &Call) -> Result<(), RpcError> {
        if self.hub.is_draining()
            && matches!(
                call,
                Call::Create(_)
                    | Call::Fork(_)
                    | Call::Import(_)
                    | Call::AgentCreate(_)
                    | Call::AgentUpdate(_)
                    | Call::AgentDriverConfigPatch(_)
                    | Call::Attach(_)
                    | Call::Submit(..)
                    | Call::BranchCreate(_)
                    | Call::BranchReplace(_)
                    | Call::WebOpen(_)
                    | Call::WebToggle(_)
                    | Call::UiOpen(_)
                    | Call::UiAttach(_)
                    | Call::UiReplace(_)
            )
        {
            return Err(daemon_draining_error());
        }
        if call.is_web_entry() || call.is_ui_host() {
            if self.protocol_version() < 3 {
                return Err(RpcError::app(
                    -32601,
                    "unknown_method",
                    "Method requires protocol v3",
                ));
            }
            if self.entry != Entry::Local {
                return Err(RpcError::app(
                    -32000,
                    "local_transport_required",
                    "The web entry is managed from a protected local connection",
                ));
            }
            return Ok(());
        }
        if call.is_execution_session()
            || matches!(call, Call::Create(p)
                if p.project_instructions.is_some()
                    || p.user_instructions.is_some()
                    || p.skills.is_some())
        {
            let available = rpc.config.local_execution();
            if self.protocol_version() < 3 || !available {
                return Err(RpcError::app(
                    -32601,
                    "unknown_method",
                    "Management method is unavailable",
                ));
            }
            if self.entry == Entry::Bare {
                return Err(RpcError::app(
                    -32000,
                    "local_transport_required",
                    "Product management requires a protected local connection",
                ));
            }
        }
        if !rpc.config.session_execution
            && !matches!(
                call,
                Call::Hello(_)
                    | Call::Ping
                    | Call::Shutdown(_)
                    | Call::AttentionList(_)
                    | Call::AttentionWatch
                    | Call::ActiveSessions
                    | Call::Summaries(_)
                    | Call::Catalog(_)
                    | Call::CatalogCancel(_)
                    | Call::WorkspaceSummaries(_)
                    | Call::AgentList
                    | Call::AgentDriverProbe(_)
                    | Call::AgentDriverConfigList(_)
            )
        {
            return Err(integration_pending());
        }
        if self.protocol_version() < 3
            && matches!(
                call,
                Call::InputLookup(_)
                    | Call::History(_)
                    | Call::HistoryDisplay(..)
                    | Call::HistoryDetail(_)
                    | Call::Branches(_)
                    | Call::BranchGet(_)
                    | Call::BranchRename(_)
                    | Call::ModelGet(_)
                    | Call::Keys(_)
                    | Call::AttentionList(_)
                    | Call::AttentionWatch
                    | Call::ActiveSessions
                    | Call::Summaries(_)
                    | Call::Catalog(_)
                    | Call::CatalogCancel(_)
                    | Call::WorkspaceSummaries(_)
                    | Call::SessionMethods(_)
                    | Call::ModelPreview(_)
                    | Call::AccountExpiration(_)
                    | Call::Delete(_)
                    | Call::Archive(_)
                    | Call::Unarchive(_)
                    | Call::Fork(_)
                    | Call::Export(_)
                    | Call::Import(_)
                    | Call::BranchEnd(_)
                    | Call::BranchSetDefault(_)
            )
        {
            return Err(RpcError::app(
                -32601,
                "unknown_method",
                "Method requires protocol v3",
            ));
        }
        if matches!(
            call,
            Call::SessionMcp(_) | Call::McpRefresh(_) | Call::McpAppWidget(_) | Call::McpAppCall(_)
        ) && rpc.mcp.is_none()
        {
            return Err(RpcError::app(
                -32601,
                "unknown_method",
                "MCP integration is unavailable",
            ));
        }
        let (session_id, branch) = match call {
            Call::Submit(p) => {
                if self.submission_authorization.get() != p.authorization.as_ref() {
                    return Err(RpcError::invalid(
                        "Submission authorization does not match this connection",
                    ));
                }
                if p.submission_id.is_some() && self.protocol_version() < 3 {
                    return Err(RpcError::invalid("submissionId requires protocol v3"));
                }
                if self.protocol_version() == 1 && (p.text.is_none() || p.user.is_some()) {
                    return Err(RpcError::invalid(
                        "protocol v1 submit requires text and does not accept user",
                    ));
                }
                (Some(&p.session_id), Some(&p.branch_id))
            }
            Call::InputLookup(p) => (Some(&p.session_id), Some(&p.branch_id)),
            Call::History(p) | Call::HistoryDisplay(p, ..) => {
                (Some(&p.session_id), Some(&p.branch_id))
            }
            Call::HistoryDetail(p) => (Some(&p.session_id), Some(&p.branch_id)),
            Call::Keys(p) => (Some(&p.session_id), Some(&p.branch_id)),
            Call::Stop(p) => (Some(&p.session_id), Some(&p.branch_id)),
            Call::Idle(p) => (Some(&p.session_id), Some(&p.branch_id)),
            Call::ApprovalRespond(p) => (Some(&p.session_id), Some(&p.branch_id)),
            Call::PermissionGet(p) | Call::SessionSkills(p) => (Some(&p.session_id), None),
            Call::PromptRefresh(p) => (Some(&p.session_id), None),
            Call::HostConfigGet(p) => (Some(&p.session_id), None),
            Call::HostConfigUpdate(p) => (Some(&p.session_id), None),
            Call::BasePromptGet(p) | Call::BasePromptRefresh(p) => (Some(&p.session_id), None),
            Call::PermissionUpdate(p) => (Some(&p.session_id), None),
            Call::ExecStop(p) => (Some(&p.session_id), None),
            Call::ModelUpdate(p) => (Some(&p.session_id), None),
            Call::Attach(p) => (Some(&p.session_id), None),
            Call::Detach(p)
            | Call::Close(p)
            | Call::SessionMcp(p)
            | Call::McpRefresh(p)
            | Call::SessionMethods(p) => (Some(&p.session_id), None),
            Call::McpAppWidget(p) => (Some(&p.session_id), None),
            Call::McpAppCall(p) => (Some(&p.session_id), None),
            Call::Create(p) => {
                if p.agent_id.is_some() && self.protocol_version() < 3 {
                    return Err(RpcError::invalid("agentId requires protocol v3"));
                }
                (None, None)
            }
            Call::ModelPreview(p) => {
                if self.entry == Entry::Bare {
                    return Err(RpcError::app(
                        -32000,
                        "local_transport_required",
                        "Model preview requires a protected local connection",
                    ));
                }
                if p.startup.is_some() && self.entry != Entry::Local {
                    return Err(RpcError::app(
                        -32000,
                        "local_transport_required",
                        "Model startup preview requires a protected local connection",
                    ));
                }
                (None, None)
            }
            Call::AccountExpiration(_) if self.entry != Entry::Local => {
                return Err(RpcError::app(
                    -32000,
                    "local_transport_required",
                    "Account expiration requires a protected local connection",
                ));
            }
            Call::BranchEnd(p) => {
                if p.branch_id.is_empty() {
                    return Err(RpcError::invalid("branchId must not be empty"));
                }
                (Some(&p.session_id), None)
            }
            Call::BranchSetDefault(p) => {
                if p.branch_id.is_empty() {
                    return Err(RpcError::invalid("branchId must not be empty"));
                }
                (Some(&p.session_id), None)
            }
            Call::Branches(p) => (Some(&p.session_id), None),
            Call::BranchGet(p) => {
                if p.branch_id.is_empty() {
                    return Err(RpcError::invalid("branchId must not be empty"));
                }
                (Some(&p.session_id), None)
            }
            Call::BranchRename(p) => {
                if p.branch_id.is_empty() {
                    return Err(RpcError::invalid("branchId must not be empty"));
                }
                (Some(&p.session_id), None)
            }
            Call::ModelGet(p) => {
                if p.branch_id.is_empty() {
                    return Err(RpcError::invalid("branchId must not be empty"));
                }
                (Some(&p.session_id), None)
            }
            Call::BranchCreate(p) => {
                if self.protocol_version() < 2 {
                    return Err(RpcError::app(
                        -32601,
                        "unknown_method",
                        "Method requires protocol v2",
                    ));
                }
                (Some(&p.session_id), None)
            }
            Call::BranchReplace(p) => {
                if self.protocol_version() < 3 {
                    return Err(RpcError::app(
                        -32601,
                        "unknown_method",
                        "Method requires protocol v3",
                    ));
                }
                (Some(&p.session_id), None)
            }
            Call::Delete(p) => {
                if p.session_id.is_empty() {
                    return Err(RpcError::invalid("sessionId must not be empty"));
                }
                (None, None)
            }
            Call::Archive(p) => {
                if p.session_id.is_empty() {
                    return Err(RpcError::invalid("sessionId must not be empty"));
                }
                (Some(&p.session_id), None)
            }
            Call::Unarchive(p) => {
                if p.session_id.is_empty() {
                    return Err(RpcError::invalid("sessionId must not be empty"));
                }
                (Some(&p.session_id), None)
            }
            Call::Fork(p) => {
                if rpc.config.database_path.is_none() {
                    return Err(RpcError::app(
                        -32601,
                        "unknown_method",
                        "Method requires native storage",
                    ));
                }
                if p.branch_id.as_deref().is_some_and(str::is_empty) {
                    return Err(RpcError::invalid("branchId must not be empty"));
                }
                (Some(&p.session_id), None)
            }
            Call::Export(p) => {
                if p.branch_id.as_deref().is_some_and(str::is_empty) {
                    return Err(RpcError::invalid("branchId must not be empty"));
                }
                (Some(&p.session_id), None)
            }
            Call::Import(_) => {
                if !rpc.index.has_session_store() {
                    return Err(RpcError::app(
                        -32601,
                        "unknown_method",
                        "Method requires native storage",
                    ));
                }
                (None, None)
            }
            Call::ForkPoint(p) => {
                if rpc.config.database_path.is_none()
                    || self.protocol_version() != 4
                    || self.entry != Entry::Local
                {
                    return Err(RpcError::app(
                        -32601,
                        "unknown_method",
                        "Fork resolution requires a local v4 connection with native storage",
                    ));
                }
                if p.branch_id.is_empty() || !self.is_attached(&p.session_id) {
                    return Err(RpcError::invalid(
                        "The fork position must belong to an attached branch",
                    ));
                }
                (Some(&p.session_id), None)
            }
            Call::AgentCreate(_)
            | Call::AgentList
            | Call::AgentGet(_)
            | Call::AgentUpdate(_)
            | Call::AgentDelete(_)
            | Call::AgentClose(_)
            | Call::AgentDriverProbe(_)
            | Call::AgentDriverConfigList(_)
            | Call::AgentDriverConfigPatch(_) => {
                if self.protocol_version() < 3 {
                    return Err(RpcError::app(
                        -32601,
                        "unknown_method",
                        "Method requires protocol v3",
                    ));
                }
                match call {
                    Call::AgentDriverProbe(p) if p.agent_id.trim().is_empty() => {
                        return Err(RpcError::invalid("agentId must not be empty"));
                    }
                    Call::AgentDriverConfigList(p) if p.agent_id.trim().is_empty() => {
                        return Err(RpcError::invalid("agentId must not be empty"));
                    }
                    Call::AgentDriverConfigPatch(p) if p.agent_id.trim().is_empty() => {
                        return Err(RpcError::invalid("agentId must not be empty"));
                    }
                    _ => {}
                }
                (None, None)
            }
            _ => (None, None),
        };
        if let Some(branch) = branch {
            match (self.protocol_version(), branch) {
                (1, None) => {}
                (2..=4, Some(id)) if !id.is_empty() => {}
                (3..=4, None) if call.defaults_to_the_default_branch() => {}
                _ => {
                    return Err(RpcError::invalid(match self.protocol_version() {
                        1 => "branchId must be absent in v1",
                        _ => "branchId is required for this method",
                    }));
                }
            }
        }
        let product_branch = match call {
            Call::PermissionGet(p) | Call::SessionSkills(p) => Some(p.branch_id.as_str()),
            Call::PromptRefresh(p) => p.branch_id.as_deref(),
            Call::PermissionUpdate(p) => {
                if p.policy
                    .allowed_tools
                    .iter()
                    .chain(&p.policy.disallowed_tools)
                    .any(|name| name.trim().is_empty())
                {
                    return Err(RpcError::invalid("Tool names must not be empty"));
                }
                Some(p.branch_id.as_str())
            }
            Call::ExecStop(p) => Some(p.branch_id.as_str()),
            Call::ModelUpdate(p) => p.branch_id.as_deref(),
            _ => None,
        };
        if product_branch.is_some_and(str::is_empty) {
            return Err(RpcError::invalid("branchId must not be empty"));
        }
        if let Some(id) = session_id {
            self.authorize(rpc, id)?;
        }
        Ok(())
    }
    pub(crate) fn authorize(&self, rpc: &RpcService, id: &str) -> Result<(), RpcError> {
        self.authorize_version(rpc, id)?;
        if let Some(reason) = rpc.index.unavailable_session(id) {
            return Err(RpcError::from(AgentError::Storage(reason)));
        }
        Ok(())
    }
    fn authorize_version(&self, rpc: &RpcService, id: &str) -> Result<(), RpcError> {
        if id.is_empty() {
            return Err(RpcError::invalid("sessionId must not be empty"));
        }
        self.authorize_recorded_version(rpc, id, rpc.index.version_of(id))
    }
    fn authorize_recorded_version(
        &self,
        rpc: &RpcService,
        id: &str,
        recorded: Option<u32>,
    ) -> Result<(), RpcError> {
        let message = match recorded {
            Some(recorded) if recorded > self.protocol_version() => format!(
                "Session was created by protocol version {recorded}; this connection speaks {}",
                self.protocol_version()
            ),
            None if rpc.index.session(id).is_some() => {
                "Session belongs to another protocol version".to_owned()
            }
            _ => return Ok(()),
        };
        Err(RpcError::app(-32000, "session_protocol_version", message))
    }
    async fn barrier(
        &self,
        sequence: u64,
        delivery: Option<Arc<subscription::Delivery>>,
        unloading: &CancellationToken,
    ) -> Result<Reply, RpcError> {
        if self.protocol_version() >= 2 {
            if let Some(delivery) = delivery {
                tokio::select! {
                    biased;
                    _ = unloading.cancelled() => return Err(RpcError::reloading()),
                    result = delivery.wait() => result?,
                }
            }
            Ok(Reply::Barrier(crate::tree_protocol::BarrierResult {
                sequence,
            }))
        } else {
            Ok(Reply::empty())
        }
    }
    async fn active_sessions(&self, rpc: &RpcService) -> Result<Reply, RpcError> {
        let mut active = Vec::new();
        for host in rpc.index.hosts() {
            if rpc.index.owner(&host.agent_id).flatten().is_some() {
                continue;
            }
            for session in host.agent.sessions() {
                if session.is_closing()
                    || rpc.index.closed(session.id())
                    || rpc
                        .index
                        .version_of(session.id())
                        .is_some_and(|v| v > self.protocol_version())
                {
                    continue;
                }
                let running = lines(&session).unwrap_or_default().iter().any(|branch| {
                    AgentIndex::host_line(&host, session.id(), &branch.id)
                        .and_then(|line| line.context().state())
                        .is_ok_and(|state| state.running)
                });
                if !running && self.hub.attached_clients(session.id()) == 0 {
                    continue;
                }
                let record = match rpc
                    .index
                    .session_record(&host, &session, self.protocol_version())
                    .await
                {
                    Ok(value) => value.info,
                    Err(AgentError::Closed(_)) => continue,
                    Err(error) => return Err(error.into()),
                };
                if matches!(
                    record.origin,
                    Some(SessionOrigin::Internal | SessionOrigin::Automation | SessionOrigin::Acp)
                ) {
                    continue;
                }
                let updated_at = match rpc.index.catalog_updated_at(session.id()).await {
                    Ok(value) => value,
                    Err(error) => {
                        tracing::warn!(
                            session_id = session.id(),
                            %error,
                            "Session activity was not read for the active list"
                        );
                        None
                    }
                };
                active.push(ActiveSession {
                    session_id: record.session_id,
                    cwd: record.cwd,
                    title: record.title.and_then(|row| row.title),
                    running,
                    updated_at,
                });
            }
        }
        active.sort_by(|a, b| a.cwd.cmp(&b.cwd).then(a.session_id.cmp(&b.session_id)));
        Ok(Reply::ActiveSessions(active))
    }

    async fn execution_session(
        &self,
        rpc: &RpcService,
        usage: &SessionUse,
        call: Call,
    ) -> Result<Reply, RpcError> {
        let session = &usage.session;
        Ok(match call {
            Call::SessionMcp(_) => Reply::McpState(mcp::session_state(session)?),
            Call::McpRefresh(_) => {
                session
                    .session_service::<crate::mcp::McpSession>()?
                    .refresh()
                    .map_err(mcp::error)?;
                Reply::empty()
            }
            Call::McpAppWidget(p) => {
                if p.tool.is_empty() {
                    return Err(RpcError::invalid("tool must not be empty"));
                }
                let widget = session
                    .session_service::<crate::mcp::McpSession>()?
                    .widget(p.tool)
                    .await
                    .map_err(mcp::app_error)?;
                Reply::McpWidget(widget)
            }
            Call::McpAppCall(p) => {
                if p.server.is_empty() {
                    return Err(RpcError::invalid("server must not be empty"));
                }
                if p.tool.is_empty() {
                    return Err(RpcError::invalid("tool must not be empty"));
                }
                let started = std::time::Instant::now();
                let outcome = session
                    .session_service::<crate::mcp::McpSession>()?
                    .call(p.server.clone(), p.tool.clone(), p.arguments)
                    .await;
                tracing::info!(
                    target: "mcp.app",
                    session = %session.id(),
                    server = %p.server,
                    tool = %p.tool,
                    operation = "call",
                    outcome = %match &outcome {
                        Ok(_) => "ok".to_owned(),
                        Err(error) => error.to_string(),
                    },
                    duration_ms = started.elapsed().as_millis() as u64,
                );
                Reply::McpAppCall(outcome.map_err(mcp::app_error)?)
            }
            Call::HostConfigGet(_) => Reply::HostConfig(
                host_config::get(
                    &rpc.index,
                    session,
                    self.offers(HOST_INSTRUCTIONS_FEATURE)
                        || self.offers(HOST_INSTRUCTIONS_UPDATE_FEATURE)
                        || self.offers(HOST_INSTRUCTIONS_REENABLE_FEATURE),
                    self.offers(HOST_SKILLS_FEATURE) || self.offers(HOST_SKILLS_UPDATE_FEATURE),
                )
                .await?,
            ),
            Call::HostConfigUpdate(p) => Reply::HostConfig(
                host_config::update(
                    &rpc.index,
                    session,
                    p,
                    self.offers(HOST_INSTRUCTIONS_UPDATE_FEATURE)
                        || self.offers(HOST_INSTRUCTIONS_REENABLE_FEATURE),
                    self.offers(HOST_SKILLS_UPDATE_FEATURE),
                )
                .await?,
            ),
            Call::BasePromptGet(_) | Call::BasePromptRefresh(_) if usage.host.driver.is_some() => {
                return Err(RpcError::app(
                    -32000,
                    "unsupported",
                    format!(
                        "External agent driver `{}` manages its own base prompt",
                        usage.host.driver.as_ref().expect("driver").driver_id
                    ),
                ));
            }
            Call::BasePromptGet(_) => {
                Reply::BasePrompt(host_config::base_prompt_get(session).await?)
            }
            Call::BasePromptRefresh(_) => {
                Reply::BasePrompt(host_config::base_prompt_refresh(session).await?)
            }
            Call::PermissionGet(p) => {
                let state = session
                    .line(&p.branch_id)
                    .map(|owner| owner.get::<PermissionState>())?
                    .ok_or_else(RpcError::reloading)?;
                Reply::Permission(PermissionResult {
                    version: state.version,
                    policy: state.policy,
                })
            }
            Call::PermissionUpdate(p) => {
                let version = session
                    .line(&p.branch_id)
                    .and_then(|owner| owner.service::<Permission>())?
                    .update(p.expected_version, p.policy.clone())
                    .await
                    .map_err(|error| match error {
                        PermissionUpdateError::Conflict { .. } => {
                            RpcError::app(-32000, "permission_conflict", error.to_string())
                        }
                        PermissionUpdateError::Closed => RpcError::reloading(),
                        PermissionUpdateError::Failed(_) => {
                            RpcError::app(-32000, "permission_failed", error.to_string())
                        }
                    })?;
                Reply::Permission(PermissionResult {
                    version,
                    policy: p.policy,
                })
            }
            Call::ExecStop(p) => {
                if p.task_id.is_empty() {
                    return Err(RpcError::invalid("taskId must not be empty"));
                }
                let exec = session
                    .line(&p.branch_id)
                    .and_then(|owner| owner.service::<BackgroundExec>())?;
                let result = exec
                    .stop(p.task_id)
                    .await
                    .map_err(|error| match error {
                        TaskError::Unknown => RpcError::app(
                            -32000,
                            "exec_task_unknown",
                            "Command is not a task of this branch",
                        ),
                        TaskError::EnvOffline { .. } => {
                            RpcError::app(-32000, "env_offline", error.to_string())
                        }
                        TaskError::Closed => RpcError::reloading(),
                        TaskError::Read(_) => {
                            RpcError::app(-32603, "exec_task_read", "Task facts could not be read")
                        }
                        TaskError::Running => RpcError::app(
                            -32000,
                            "exec_task_running",
                            "The stop was requested; the command is still running and its release is not confirmed",
                        ),
                    })?;
                Reply::ExecEnded(result)
            }
            Call::SessionSkills(p) => {
                let skills = session
                    .line(&p.branch_id)
                    .and_then(|owner| owner.service::<SkillsBranch>())?
                    .list()
                    .map_err(skills_face_error)?;
                Reply::SessionSkills(SessionSkillsResult { skills })
            }
            Call::ModelUpdate(p) => {
                if p.expected_model.is_some()
                    && (self.entry != Entry::Local
                        || self.protocol_version() != 4
                        || rpc.config.product_home.is_none()
                        || p.branch_id.is_none()
                        || p.provider_id.is_some()
                        || p.model_id.is_some()
                        || p.startup.is_some()
                        || p.model_preferences.is_empty())
                {
                    return Err(RpcError::invalid(
                        "expectedModel requires a local v4 branch preference update",
                    ));
                }
                let branch = match p.branch_id {
                    Some(branch) => branch,
                    None => self.unnamed_branch(session).map_err(RpcError::from)?,
                };
                if let Some(driver) = usage.host.driver.as_ref() {
                    if p.startup.is_some() || p.expected_model.is_some() || p.require_expired_route
                    {
                        return Err(RpcError::invalid(
                            "External driver sessions only accept direct modelId and reasoning updates",
                        ));
                    }
                    let mut next = session
                        .line(&branch)?
                        .get::<dim_agent_capabilities::prompt_state::PromptSnapshot>()
                        .and_then(|state| state.configuration)
                        .map_or_else(
                            || session.config().model.clone(),
                            |model| dim_agent_types::ModelSelection {
                                provider_id: model.provider_id,
                                model_id: model.model_id,
                                capability_snapshot: model.capability_snapshot,
                                config: model.config,
                                metadata: model.metadata,
                            },
                        );
                    match (p.provider_id, p.model_id) {
                        (provider_id, Some(model_id)) => {
                            if model_id.trim().is_empty() {
                                return Err(RpcError::invalid("modelId must not be empty"));
                            }
                            next.provider_id =
                                provider_id.unwrap_or_else(|| driver.driver_id.clone());
                            next.model_id = model_id;
                        }
                        (Some(_), None) => {
                            return Err(RpcError::invalid(
                                "providerId requires modelId for external driver updates",
                            ));
                        }
                        (None, None) if p.model_preferences.is_empty() => {
                            return Err(RpcError::invalid(
                                "Supply modelId or at least one model preference",
                            ));
                        }
                        (None, None) => {}
                    }
                    apply_external_reasoning_preference(&mut next, &p.model_preferences);
                    let id = dim_agent_types::ModelId {
                        provider_id: next.provider_id.clone(),
                        model_id: next.model_id.clone(),
                    };
                    let outcome = crate::agents::configure_prompt(
                        rpc.index.as_ref(),
                        session.id(),
                        &branch,
                        dim_agent_capabilities::prompt::PromptConfigure {
                            model: Some(next),
                            ..Default::default()
                        },
                    )
                    .await?;
                    let outcome = configuration_outcome(outcome)?;
                    return Ok(Reply::ModelUpdate(ModelUpdateResult {
                        model: id,
                        outcome,
                        auto_compact_window_elevation: None,
                    }));
                }
                let route_owner = rpc.ctx.get::<crate::provider::ProviderService>();
                let _update = rpc.index.model_update(session.id()).await;
                let current = if let Some(expected) = &p.expected_model {
                    use dim_agent_capabilities::prompt::{Prompt, adopted_configuration};
                    let prompt = session.line(&branch)?.service::<Prompt>()?;
                    let (adopted, through) = adopted_configuration(&prompt).await?;
                    if through != expected.through
                        || !adopted.as_ref().is_some_and(|model| {
                            model.provider_id == expected.provider_id
                                && model.model_id == expected.model_id
                        })
                    {
                        return Err(RpcError::service(
                            "configuration_superseded",
                            "The branch or model has changed",
                        ));
                    }
                    adopted
                } else {
                    session
                        .line(&branch)?
                        .get::<dim_agent_capabilities::prompt_state::PromptSnapshot>()
                        .and_then(|state| state.configuration)
                };
                let scoped_target = p.startup.is_none() && p.provider_id.is_some();
                if p.require_expired_route
                    && (self.entry != Entry::Local || !scoped_target || p.model_id.is_none())
                {
                    return Err(RpcError::invalid(
                        "Expired route recovery requires a protected-local catalog model selection",
                    ));
                }
                let recover_shared = if let Some(provider) = &route_owner {
                    let metadata = match &current {
                        Some(current) => current.metadata.as_ref(),
                        None => session.config().model.metadata.as_ref(),
                    };
                    provider.scoped_connection_owner(
                        &self.id,
                        metadata,
                        scoped_target && p.model_id.is_some(),
                    )?
                } else {
                    false
                };
                if p.require_expired_route && !recover_shared {
                    return Err(RpcError::service(
                        "provider_route_not_expired",
                        "Session does not have an expired temporary model route",
                    ));
                }
                let mut scoped_admission = if recover_shared {
                    Some(self.scoped_route_admission(rpc, usage).await?)
                } else {
                    None
                };
                let previous_model = current.as_ref().map_or_else(
                    || session.config().model.clone(),
                    |model| dim_agent_types::ModelSelection {
                        provider_id: model.provider_id.clone(),
                        model_id: model.model_id.clone(),
                        capability_snapshot: model.capability_snapshot.clone(),
                        config: model.config.clone(),
                        metadata: model.metadata.clone(),
                    },
                );
                if let Some(startup) = p.startup {
                    if self.entry != Entry::Local || rpc.config.product_home.is_none() {
                        return Err(RpcError::invalid(
                            "Model startup requires the protected-local product entry",
                        ));
                    }
                    if p.model_preferences.clears_reasoning()
                        || p.model_preferences.clears_service_tier()
                    {
                        return Err(RpcError::invalid(
                            "Startup preferences accept set values only",
                        ));
                    }
                    let state = session
                        .line(&branch)
                        .map(|line| {
                            line.get::<dim_agent_capabilities::prompt_state::PromptSnapshot>()
                        })?
                        .ok_or_else(RpcError::reloading)?;
                    let adopted_current = state
                        .configuration
                        .ok_or_else(|| RpcError::invalid("No model configuration is adopted"))?;
                    let provider = rpc
                        .ctx
                        .get::<ProviderFace>()
                        .ok_or_else(RpcError::reloading)?;
                    let request = AdoptStartupRequest {
                        target: StartupTarget {
                            provider: p.provider_id,
                            model_id: p.model_id,
                        },
                        cwd: session.config().cwd.clone(),
                        preferences: p.model_preferences.values(),
                        input: startup,
                        current: Some(adopted_current),
                        selection_scope: Some(self.id.clone()),
                    };
                    let rollback_slot = Arc::new(Mutex::new(None::<ModelRollback>));
                    let outcome_slot =
                        Arc::new(Mutex::new(None::<(dim_agent_types::ModelId, &'static str)>));
                    let adopt_error_slot = Arc::new(Mutex::new(None::<RpcError>));
                    let adopt_index = rpc.index.clone();
                    let adopt_session = session.clone();
                    let adopt_branch = branch.clone();
                    let adopt_previous = previous_model;
                    let adopt_rollback = rollback_slot.clone();
                    let adopt_outcome = outcome_slot.clone();
                    let adopt_error = adopt_error_slot.clone();
                    let adopt = move |mut model: dim_agent_types::ModelSelection| -> BoxFuture<
                        'static,
                        Result<AdoptStartupAdopted, ModelPortError>,
                    > {
                        let index = adopt_index.clone();
                        let session = adopt_session.clone();
                        let branch = adopt_branch.clone();
                        let previous = adopt_previous.clone();
                        let rollback_slot = adopt_rollback.clone();
                        let outcome_slot = adopt_outcome.clone();
                        let adopt_error = adopt_error.clone();
                        Box::pin(async move {
                            let agent_id = match session.line(&branch).map(|owner| {
                                owner.get::<dim_agent_capabilities::prompt_state::PromptSnapshot>()
                            }) {
                                Ok(state) => state
                                    .and_then(|state| state.configuration)
                                    .and_then(|configuration| configuration.metadata)
                                    .and_then(|metadata| metadata.agent_id),
                                Err(error) => {
                                    let rpc_error = RpcError::from(error);
                                    let message = rpc_error.message.clone();
                                    *adopt_error.lock().unwrap() = Some(rpc_error);
                                    return Err(ModelPortError::Failed { message });
                                }
                            };
                            if let Some(agent_id) = agent_id {
                                let mut metadata = model.metadata.take().unwrap_or_default();
                                metadata.agent_id = Some(agent_id);
                                model.metadata = Some(metadata);
                            }
                            let id = dim_agent_types::ModelId {
                                provider_id: model.provider_id.clone(),
                                model_id: model.model_id.clone(),
                            };
                            let outcome = match crate::agents::configure_prompt(
                                index.as_ref(),
                                session.id(),
                                &branch,
                                dim_agent_capabilities::prompt::PromptConfigure {
                                    model: Some(model),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(RpcError::from)
                            .and_then(configuration_outcome)
                            {
                                Ok(outcome) => outcome,
                                Err(rpc_error) => {
                                    let message = rpc_error.message.clone();
                                    *adopt_error.lock().unwrap() = Some(rpc_error);
                                    return Err(ModelPortError::Failed { message });
                                }
                            };
                            *rollback_slot.lock().unwrap() = Some(ModelRollback::armed(
                                index.clone(),
                                session.id().to_owned(),
                                branch,
                                previous,
                            ));
                            *outcome_slot.lock().unwrap() = Some((id, outcome));
                            Ok(AdoptStartupAdopted {
                                session_id: session.id().to_owned(),
                                generation: session.instance().ok().map(|id| id.to_string()),
                            })
                        })
                    };
                    let reply = match provider.adopt_startup(request, adopt).await {
                        Ok(reply) => {
                            let rollback = rollback_slot.lock().unwrap().take();
                            if let Some(mut rollback) = rollback {
                                rollback.disarm();
                            }
                            reply
                        }
                        Err(error) => {
                            let rollback = rollback_slot.lock().unwrap().take();
                            if let Some(rollback) = rollback {
                                rollback.rollback().await?;
                            }
                            drop(scoped_admission);
                            let rpc_error = adopt_error_slot.lock().unwrap().take();
                            if let Some(rpc_error) = rpc_error {
                                return Err(rpc_error);
                            }
                            return Err(port_error(error));
                        }
                    };
                    drop(scoped_admission);
                    let (id, outcome) = outcome_slot
                        .lock()
                        .unwrap()
                        .take()
                        .expect("adopt configured the branch");
                    return Ok(Reply::ModelUpdate(ModelUpdateResult {
                        model: id,
                        outcome,
                        auto_compact_window_elevation: reply.auto_compact_window_elevation,
                    }));
                }
                let mut startup_admission = None;
                let mut model = match (p.provider_id, p.model_id) {
                    (Some(provider_id), Some(model_id)) => {
                        if provider_id.trim().is_empty() || model_id.trim().is_empty() {
                            return Err(RpcError::invalid("Model target must not be empty"));
                        }
                        rpc.model_selection(
                            Some(dim_agent_types::ModelId {
                                provider_id,
                                model_id,
                            }),
                            Some(PathBuf::from(&session.config().cwd)),
                            p.model_preferences.values().into(),
                            Some(&self.id),
                        )
                        .await?
                    }
                    (None, None) => {
                        if p.model_preferences.is_empty() {
                            return Err(RpcError::invalid("Supply at least one model preference"));
                        }
                        if rpc.config.product_home.is_none() {
                            return Err(provider_error(
                                dim_agent_capabilities::host::HostError::failed(
                                    "Model preferences require a catalog with capability declarations; configure the API-key model's generation settings in --model-config",
                                ),
                            ));
                        }
                        let current = if p.expected_model.is_some() {
                            current.clone()
                        } else {
                            session
                                .line(&branch)?
                                .get::<dim_agent_capabilities::prompt_state::PromptSnapshot>()
                                .ok_or_else(RpcError::reloading)?
                                .configuration
                        }
                        .ok_or_else(|| {
                            RpcError::invalid(
                                "No model configuration is adopted; supply providerId and modelId",
                            )
                        })?;
                        let provider = rpc
                            .ctx
                            .get::<ProviderFace>()
                            .ok_or_else(RpcError::reloading)?;
                        provider
                            .preferences(PreferencesRequest {
                                current,
                                update: p.model_preferences,
                            })
                            .await
                            .map_err(port_error)?
                    }
                    _ => {
                        return Err(RpcError::invalid(
                            "providerId and modelId must appear together",
                        ));
                    }
                };
                if scoped_target
                    && !recover_shared
                    && let Some(provider) = route_owner
                    && let Some(admission) = provider.scoped_model(&self.id, &model)?
                {
                    scoped_admission = Some(self.scoped_route_admission(rpc, usage).await?);
                    model = admission.model.clone();
                    startup_admission = Some(admission);
                }
                if let Some(startup) = current
                    .as_ref()
                    .and_then(|model| model.metadata.as_ref())
                    .and_then(|metadata| metadata.startup.as_ref())
                    && (startup.auto_compact_window.is_some()
                        || startup.auto_compact_window_explicit)
                {
                    let metadata = model.metadata.get_or_insert_default();
                    let inherited = metadata.startup.get_or_insert_default();
                    inherited.auto_compact_window = startup.auto_compact_window;
                    inherited.auto_compact_window_explicit = startup.auto_compact_window_explicit;
                }
                if let Some(agent_id) = session
                    .line(&branch)
                    .map(|owner| {
                        owner.get::<dim_agent_capabilities::prompt_state::PromptSnapshot>()
                    })?
                    .and_then(|state| state.configuration)
                    .and_then(|configuration| configuration.metadata)
                    .and_then(|metadata| metadata.agent_id)
                {
                    let mut metadata = model.metadata.take().unwrap_or_default();
                    metadata.agent_id = Some(agent_id);
                    model.metadata = Some(metadata);
                }
                let id = dim_agent_types::ModelId {
                    provider_id: model.provider_id.clone(),
                    model_id: model.model_id.clone(),
                };
                let outcome = crate::agents::configure_prompt(
                    rpc.index.as_ref(),
                    session.id(),
                    &branch,
                    dim_agent_capabilities::prompt::PromptConfigure {
                        model: Some(model.clone()),
                        ..Default::default()
                    },
                )
                .await?;
                let outcome = configuration_outcome(outcome)?;
                if startup_admission.is_some() {
                    let mut rollback = ModelRollback::armed(
                        rpc.index.clone(),
                        session.id().to_owned(),
                        branch.clone(),
                        previous_model,
                    );
                    let retained = if scoped_admission.is_some() && self.closed.is_cancelled() {
                        Err(RpcError::closed())
                    } else {
                        match rpc.ctx.get::<ProviderFace>() {
                            Some(provider) => provider
                                .retain_startup(RetainStartupRequest {
                                    session_id: session.id().to_owned(),
                                    generation: session.instance().ok().map(|id| id.to_string()),
                                    model,
                                })
                                .await
                                .map_err(port_error),
                            None => Err(RpcError::reloading()),
                        }
                    };
                    if let Err(error) = retained {
                        rollback.rollback().await?;
                        return Err(error);
                    }
                    rollback.disarm();
                }
                drop(scoped_admission);
                Reply::ModelUpdate(ModelUpdateResult {
                    model: id,
                    outcome,
                    auto_compact_window_elevation: None,
                })
            }
            Call::PromptRefresh(p) => {
                let branch = match p.branch_id {
                    Some(branch) => branch,
                    None => self.unnamed_branch(session).map_err(RpcError::from)?,
                };
                let outcome = crate::agents::configure_prompt(
                    rpc.index.as_ref(),
                    session.id(),
                    &branch,
                    dim_agent_capabilities::prompt_sources::refresh(),
                )
                .await
                .map_err(|error| match error {
                    dim_agent_runtime::RouteError::Owner {
                        code: Some(code),
                        message,
                        ..
                    } if code == "source_failed" => {
                        RpcError::app(-32000, "session_invalid_input", message)
                    }
                    other => other.into(),
                })?;
                Reply::Configuration(ConfigurationResult {
                    outcome: configuration_outcome(outcome)?,
                })
            }
            _ => unreachable!("only execution Session operations reach this boundary"),
        })
    }
    async fn create(&self, rpc: &RpcService, params: Create) -> Result<Reply, RpcError> {
        if (params.startup.is_some() || params.model_from_session.is_some())
            && (self.entry != Entry::Local || rpc.config.product_home.is_none())
        {
            return Err(RpcError::invalid(
                "Model startup requires the protected-local product entry",
            ));
        }
        if params.model_from_session.is_some()
            && (params.model.is_some()
                || params.startup.is_some()
                || params.model_preferences.is_some())
        {
            return Err(RpcError::invalid(
                "modelFromSession cannot be combined with model, startup or modelPreferences",
            ));
        }
        let mut launch = None;
        if let Some(launch_id) = &params.launch_id {
            crate::agents::validate_launch_id(launch_id).map_err(RpcError::invalid)?;
            if !rpc.index.has_session_store() {
                return Err(RpcError::invalid("launchId requires the native store"));
            }
            let fingerprint = create_launch_fingerprint(&params, self.protocol_version())?;
            match rpc
                .index
                .begin_launch(launch_id, &fingerprint)
                .await
                .map_err(RpcError::from)?
            {
                crate::agents::LaunchStart::Conflict => return Err(launch_conflict()),
                crate::agents::LaunchStart::Existing { record, flight } => {
                    let result = create_result_from_key(rpc, record, &fingerprint).await;
                    drop(flight);
                    return result.map(Reply::Create);
                }
                crate::agents::LaunchStart::Claimed(claim) => launch = Some(claim),
            }
        }
        let source = if let Some(id) = &params.model_from_session {
            self.authorize(rpc, id)?;
            Some(rpc.index.acquire(id).await?)
        } else {
            None
        };
        if params
            .tools
            .as_ref()
            .is_some_and(|tools| tools.iter().any(|name| name.trim().is_empty()))
            || params.permission_policy.as_ref().is_some_and(|policy| {
                policy
                    .allowed_tools
                    .iter()
                    .chain(&policy.disallowed_tools)
                    .any(|name| name.trim().is_empty())
            })
        {
            return Err(RpcError::invalid("Tool names must not be empty"));
        }
        if let Some(skills) = &params.skills {
            crate::agents::validate_skill_names(skills).map_err(RpcError::invalid)?;
        }
        let host = rpc.index.host(params.agent_id.as_deref()).ok_or_else(|| {
            let agent_id = params
                .agent_id
                .as_deref()
                .unwrap_or(rpc.index.default_agent_id());
            match rpc.index.unavailable_agent(agent_id) {
                Some(reason) => RpcError::from(AgentError::Storage(reason)),
                None => agent_unknown(),
            }
        })?;
        let origin = match params.origin {
            None | Some(SessionOrigin::Client) => SessionOrigin::Client,
            Some(SessionOrigin::Acp) => SessionOrigin::Acp,
            Some(_) => {
                return Err(RpcError::invalid(
                    "a client may declare client or acp as a Session origin",
                ));
            }
        };
        let envs_plan = plan_create_environments(rpc, &params).await?;
        let host_profile = host.profile();
        let mut config = crate::agents::session_config(&host_profile, &rpc.config.session_defaults);
        config.cwd = envs_plan.pre_provision_cwd();
        config.instructions = params.instructions();
        if let Some(prompt) = params.system_prompt {
            config.system_prompt = prompt;
        }
        let creation = dim_agent_capabilities::host_config::Creation::capture(
            &mut config.system_prompt,
            params.append_system_prompt.as_deref(),
        );
        if let Some(tools) = params.tools {
            config.tools = Some(tools);
        }
        if let Some(skills) = params.skills {
            config.skills = Some(skills);
        }
        config.exclude_codemode_below(self.protocol_version());
        if let Some(policy) = params.permission_policy {
            config.permission_policy = policy;
        }
        if let Some(interactive) = params.interactive {
            config.interactive = interactive;
        }
        if let Some(language) = params.language {
            config.language = Some(language);
        }
        if let Some(mode) = params.tool_mode {
            config.tool_mode = mode;
        }
        let held;
        let (session, worktree, auto_compact_window_elevation, owned_envs) = if let Some(driver) =
            host.driver.as_ref()
        {
            if params.startup.is_some() || params.model_from_session.is_some() {
                return Err(RpcError::invalid(
                    "External driver sessions manage their own models",
                ));
            }
            config.model = dim_agent_types::ModelSelection {
                provider_id: params
                    .model
                    .as_ref()
                    .and_then(|model| model.provider.clone())
                    .unwrap_or_else(|| driver.driver_id.clone()),
                model_id: params
                    .model
                    .as_ref()
                    .and_then(|model| model.model_id.clone())
                    .unwrap_or_default(),
                capability_snapshot: None,
                config: None,
                metadata: None,
            };
            if let Some(preferences) = &params.model_preferences {
                apply_external_reasoning_preference(&mut config.model, preferences);
            }
            let launch_input = match reserve_create_launch(rpc, &mut launch).await? {
                CreateLaunchReservation::None => None,
                CreateLaunchReservation::Reserved(input) => Some(input),
                CreateLaunchReservation::Replay(result) => {
                    return Ok(Reply::Create(*result));
                }
            };
            let release_key = launch_input.clone();
            let (cwd, environments, on_demand_envs, owned_envs, provision_guard) =
                match provision_create_environments(envs_plan, &rpc.unloading).await {
                    Ok(resolved) => resolved,
                    Err(error) => {
                        if let Some(input) = &release_key {
                            let _ = rpc
                                .index
                                .release_launch_key(input.launch_id.clone(), input.reserved_at_ms)
                                .await;
                        }
                        return Err(error);
                    }
                };
            config.cwd = cwd;
            store_create_environments(&mut config, environments, on_demand_envs);
            let provision_slot = Arc::new(Mutex::new(provision_guard));
            let finish_provision = provision_slot.clone();
            let finish = move |session: Session| -> BoxFuture<
                'static,
                Result<(), crate::agents::CreateSessionError>,
            > {
                Box::pin(async move {
                    creation
                        .record(&session)
                        .await
                        .map_err(crate::agents::CreateSessionError::Agent)?;
                    if let Some(guard) = finish_provision.lock().unwrap().take()
                        && !guard.commit_owner(session.id())
                    {
                        return Err(crate::agents::CreateSessionError::Rpc(RpcError::reloading()));
                    }
                    Ok(())
                })
            };
            let created = rpc
                .index
                .create_with_worktree(
                    &host,
                    config,
                    self.protocol_version(),
                    origin,
                    params.worktree,
                    launch_input,
                    finish,
                )
                .await;
            let (session, held_guard, worktree) = match created {
                Ok(created) => created,
                Err(error) => {
                    let guard = provision_slot.lock().unwrap().take();
                    if let Some(guard) = guard {
                        guard.rollback().await;
                    }
                    if let Some(input) = &release_key
                        && !matches!(
                            &error,
                            crate::agents::CreateSessionError::Agent(AgentError::Reloading(_))
                        )
                    {
                        let _ = rpc
                            .index
                            .release_launch_key(input.launch_id.clone(), input.reserved_at_ms)
                            .await;
                    }
                    return Err(error.into());
                }
            };
            held = Some(held_guard);
            (session, worktree, None, owned_envs)
        } else if let Some(startup) = params.startup {
            let preferences = params.model_preferences.unwrap_or_default();
            if !rpc.index.selects_models() && !preferences.is_empty() {
                return Err(RpcError::invalid(
                    "Model preferences require the product provider",
                ));
            }
            if preferences.clears_reasoning() || preferences.clears_service_tier() {
                return Err(RpcError::invalid(
                    "Startup preferences accept set values only",
                ));
            }
            let provider = rpc
                .ctx
                .get::<ProviderFace>()
                .ok_or_else(RpcError::reloading)?;
            let launch_input = match reserve_create_launch(rpc, &mut launch).await? {
                CreateLaunchReservation::None => None,
                CreateLaunchReservation::Reserved(input) => Some(input),
                CreateLaunchReservation::Replay(result) => {
                    return Ok(Reply::Create(*result));
                }
            };
            let release_key = launch_input.clone();
            let (cwd, environments, on_demand_envs, owned_envs, mut provision_guard) =
                match provision_create_environments(envs_plan, &rpc.unloading).await {
                    Ok(resolved) => resolved,
                    Err(error) => {
                        if let Some(input) = &release_key {
                            let _ = rpc
                                .index
                                .release_launch_key(input.launch_id.clone(), input.reserved_at_ms)
                                .await;
                        }
                        return Err(error);
                    }
                };
            config.cwd = cwd;
            store_create_environments(&mut config, environments, on_demand_envs);
            let target = params.model.unwrap_or_else(|| {
                host_profile
                    .model
                    .clone()
                    .map(|model| ModelSelection {
                        provider: Some(model.provider_id),
                        model_id: Some(model.model_id),
                    })
                    .unwrap_or_default()
            });
            let request = AdoptStartupRequest {
                target: StartupTarget {
                    provider: target.provider,
                    model_id: target.model_id,
                },
                cwd: config.cwd.clone(),
                preferences: preferences.values(),
                input: startup,
                current: None,
                selection_scope: Some(self.id.clone()),
            };
            let pending_slot = Arc::new(Mutex::new(None::<crate::agents::PendingSession>));
            let adopt_error_slot = Arc::new(Mutex::new(None::<RpcError>));
            let adopt_state = Arc::new(Mutex::new(Some((config, params.worktree))));
            let adopt_index = rpc.index.clone();
            let adopt_host = host.clone();
            let adopt_version = self.protocol_version();
            let adopt_pending = pending_slot.clone();
            let adopt_error = adopt_error_slot.clone();
            let adopt = move |model: dim_agent_types::ModelSelection| -> BoxFuture<
                'static,
                Result<AdoptStartupAdopted, ModelPortError>,
            > {
                let state = adopt_state.clone();
                let index = adopt_index.clone();
                let host = adopt_host.clone();
                let pending_slot = adopt_pending.clone();
                let adopt_error = adopt_error.clone();
                let launch_input = launch_input.clone();
                Box::pin(async move {
                    let (mut config, worktree) = state
                        .lock()
                        .unwrap()
                        .take()
                        .expect("adoptStartup calls adopt once");
                    config.model = model;
                    let pending = match index
                        .start_with_worktree(
                            &host,
                            config,
                            adopt_version,
                            origin,
                            worktree,
                            launch_input.clone(),
                            move |session| {
                                Box::pin(async move {
                                    creation
                                        .record(&session)
                                        .await
                                        .map_err(crate::agents::CreateSessionError::Agent)
                                })
                            },
                        )
                        .await
                    {
                        Ok(pending) => pending,
                        Err(error) => {
                            let rpc_error = RpcError::from(error);
                            let message = rpc_error.message.clone();
                            *adopt_error.lock().unwrap() = Some(rpc_error);
                            return Err(ModelPortError::Failed { message });
                        }
                    };
                    let session_id = pending.session().id().to_owned();
                    let generation = pending.session().instance().ok().map(|id| id.to_string());
                    *pending_slot.lock().unwrap() = Some(pending);
                    Ok(AdoptStartupAdopted {
                        session_id,
                        generation,
                    })
                })
            };
            let adopted = tokio::select! {
                biased;
                result = provider.adopt_startup(request, adopt) => result,
                _ = rpc.unloading.cancelled() => Err(ModelPortError::Cancelled {
                    message: "Provider operation cancelled".into(),
                }),
            };
            match adopted {
                Ok(reply) => {
                    let pending = pending_slot
                        .lock()
                        .unwrap()
                        .take()
                        .expect("adopt created a Session");
                    if let Some(guard) = provision_guard.take()
                        && !guard.commit_owner(pending.session().id())
                    {
                        pending.discard().await;
                        if let Some(input) = &release_key {
                            let _ = rpc
                                .index
                                .release_launch_key(input.launch_id.clone(), input.reserved_at_ms)
                                .await;
                        }
                        return Err(RpcError::reloading());
                    }
                    let (session, held_guard, worktree) = pending.adopt();
                    held = Some(held_guard);
                    (
                        session,
                        worktree,
                        reply.auto_compact_window_elevation,
                        owned_envs,
                    )
                }
                Err(error) => {
                    let pending = pending_slot.lock().unwrap().take();
                    if let Some(pending) = pending {
                        pending.discard().await;
                    }
                    if let Some(guard) = provision_guard.take() {
                        guard.rollback().await;
                    }
                    if let Some(input) = &release_key {
                        let _ = rpc
                            .index
                            .release_launch_key(input.launch_id.clone(), input.reserved_at_ms)
                            .await;
                    }
                    let rpc_error = adopt_error_slot.lock().unwrap().take();
                    if let Some(rpc_error) = rpc_error {
                        return Err(rpc_error);
                    }
                    return Err(port_error(error));
                }
            }
        } else {
            let mut startup_admission = None;
            if let Some(source) = &source {
                let adopted = source
                    .session
                    .line(ROOT_BRANCH_ID)
                    .map(|owner| {
                        owner.get::<dim_agent_capabilities::prompt_state::PromptSnapshot>()
                    })?
                    .and_then(|state| state.configuration.clone())
                    .ok_or_else(|| RpcError::invalid("Source Session has no adopted model"))?;
                config.model = dim_agent_types::ModelSelection {
                    provider_id: adopted.provider_id,
                    model_id: adopted.model_id,
                    capability_snapshot: adopted.capability_snapshot,
                    config: adopted.config,
                    metadata: adopted
                        .metadata
                        .map(|metadata| dim_agent_types::RequestMetadata {
                            startup: metadata.startup,
                            extensions: {
                                let mut extensions = metadata.extensions;
                                extensions.remove("requestId");
                                extensions
                            },
                            ..Default::default()
                        }),
                };
                if let Some(connection) = config
                    .model
                    .metadata
                    .as_ref()
                    .and_then(|metadata| metadata.startup.as_ref())
                    .and_then(|startup| startup.connection.as_ref())
                {
                    let provider = rpc
                        .ctx
                        .get::<crate::provider::ProviderService>()
                        .ok_or_else(RpcError::reloading)?;
                    provider.scoped_connection_owner(
                        &self.id,
                        config.model.metadata.as_ref(),
                        false,
                    )?;
                    provider
                        .startup_connection(connection)
                        .map_err(provider_error)?;
                }
            } else {
                rpc.session_model(
                    &mut config,
                    &host_profile,
                    params.model,
                    params.model_preferences.unwrap_or_default(),
                    None,
                    Some(&self.id),
                )
                .await?;
            }
            if let Some(provider) = rpc.ctx.get::<crate::provider::ProviderService>()
                && let Some(admission) = provider.scoped_model(&self.id, &config.model)?
            {
                config.model = admission.model.clone();
                startup_admission = Some(admission);
            }
            let retain = (startup_admission.is_some() || source.is_some())
                && config
                    .model
                    .metadata
                    .as_ref()
                    .and_then(|metadata| metadata.startup.as_ref())
                    .is_some_and(|startup| startup.connection.is_some());
            let provider = rpc.ctx.get::<ProviderFace>();
            let launch_input = match reserve_create_launch(rpc, &mut launch).await? {
                CreateLaunchReservation::None => None,
                CreateLaunchReservation::Reserved(input) => Some(input),
                CreateLaunchReservation::Replay(result) => {
                    return Ok(Reply::Create(*result));
                }
            };
            let release_key = launch_input.clone();
            let (cwd, environments, on_demand_envs, owned_envs, provision_guard) =
                match provision_create_environments(envs_plan, &rpc.unloading).await {
                    Ok(resolved) => resolved,
                    Err(error) => {
                        if let Some(input) = &release_key {
                            let _ = rpc
                                .index
                                .release_launch_key(input.launch_id.clone(), input.reserved_at_ms)
                                .await;
                        }
                        return Err(error);
                    }
                };
            config.cwd = cwd;
            store_create_environments(&mut config, environments, on_demand_envs);
            let provision_slot = Arc::new(Mutex::new(provision_guard));
            let finish_provision = provision_slot.clone();
            let finish = move |session: Session| -> BoxFuture<
                'static,
                Result<(), crate::agents::CreateSessionError>,
            > {
                Box::pin(async move {
                    let _source = source;
                    let _admission = startup_admission;
                    creation
                        .record(&session)
                        .await
                        .map_err(crate::agents::CreateSessionError::Agent)?;
                    if retain {
                        let provider = provider.ok_or_else(|| {
                            crate::agents::CreateSessionError::Rpc(RpcError::reloading())
                        })?;
                        provider
                            .retain_startup(RetainStartupRequest {
                                session_id: session.id().to_owned(),
                                generation: session.instance().ok().map(|id| id.to_string()),
                                model: session.config().model.clone(),
                            })
                            .await
                            .map_err(|error| {
                                crate::agents::CreateSessionError::Rpc(port_error(error))
                            })?;
                    }
                    if let Some(guard) = finish_provision.lock().unwrap().take()
                        && !guard.commit_owner(session.id())
                    {
                        return Err(crate::agents::CreateSessionError::Rpc(RpcError::reloading()));
                    }
                    drop(_admission);
                    drop(_source);
                    Ok(())
                })
            };
            let created = rpc
                .index
                .create_with_worktree(
                    &host,
                    config,
                    self.protocol_version(),
                    origin,
                    params.worktree,
                    launch_input,
                    finish,
                )
                .await;
            let (session, held_guard, worktree) = match created {
                Ok(created) => created,
                Err(error) => {
                    let guard = provision_slot.lock().unwrap().take();
                    if let Some(guard) = guard {
                        guard.rollback().await;
                    }
                    if let Some(input) = &release_key
                        && !matches!(
                            &error,
                            crate::agents::CreateSessionError::Agent(AgentError::Reloading(_))
                        )
                    {
                        let _ = rpc
                            .index
                            .release_launch_key(input.launch_id.clone(), input.reserved_at_ms)
                            .await;
                    }
                    return Err(error.into());
                }
            };
            held = Some(held_guard);
            (session, worktree, None, owned_envs)
        };
        let _session_use = held;
        if !owned_envs.is_empty()
            && let Some(registry) = rpc.ctx.get::<crate::environment::ExecutionEnvironments>()
        {
            for target in owned_envs {
                registry.bind_owner_session(&target, session.id().to_owned());
            }
        }
        if let Some(claim) = &launch {
            rpc.index
                .set_launch_published(claim.launch_id().to_owned(), session.id().to_owned())
                .await
                .map_err(RpcError::from)?;
        }
        rpc.index.retain_versions();
        Ok(Reply::Create(CreateResult {
            session_id: session.id().to_owned(),
            model: dim_agent_types::ModelId {
                provider_id: session.config().model.provider_id.clone(),
                model_id: session.config().model.model_id.clone(),
            },
            model_preferences: crate::provider::adopted_selection_preferences(
                session.config().model.config.as_ref(),
                session.config().model.metadata.as_ref(),
            ),
            sequence: rpc_line(rpc.index.as_ref(), session.id(), ROOT_BRANCH_ID)?.sequence(),
            worktree,
            auto_compact_window_elevation,
        }))
    }

    async fn web(&self, call: Call) -> Result<Reply, RpcError> {
        let web = &self.hub.web;
        Ok(match call {
            Call::WebOpen(params) => {
                Reply::WebOpened(web.open(&self.hub, &self.id, params.port).await?)
            }
            Call::WebToggle(params) => Reply::WebToggled(web.toggle(&self.hub, params.port).await?),
            Call::WebDisable => Reply::WebStatus(web.disable(&self.hub).await),
            Call::WebStatus => Reply::WebStatus(web.status(&self.hub).await),
            _ => unreachable!("validated web entry method"),
        })
    }

    async fn ui(&self, call: Call) -> Result<Reply, RpcError> {
        let ui = &self.hub.ui;
        Ok(match call {
            Call::UiOpen(params) => Reply::UiOpened(ui.open(&self.id, params).await?),
            Call::UiClose(params) => {
                ui.close(&params.ui_id, params.reason).await?;
                Reply::empty()
            }
            Call::UiAttach(params) => Reply::UiAttached(ui.attach(&self.id, &params).await?),
            Call::UiStatus => Reply::UiStatus(ui.status()),
            Call::UiShutdown(params) => {
                ui.shutdown(&params.ui_id, params.reason)?;
                Reply::empty()
            }
            Call::UiReplace(params) => Reply::UiAttached(ui.replace(&self.id, &params).await?),
            _ => unreachable!("validated ui method"),
        })
    }
}

struct PlannedProvisionEnv {
    provider: String,
    target: dim_agent_capabilities::environment::MountTarget,
    cwd: Option<String>,
}

struct CreateEnvsPlan {
    envs: BTreeMap<String, dim_agent_runtime::SessionEnvEntry>,
    on_demand_envs: BTreeSet<String>,
    default_target: Option<dim_agent_capabilities::environment::MountTarget>,
    primary_cwd_fallback: Option<String>,
    worktree_requested: bool,
    owned: Vec<dim_agent_capabilities::environment::MountTarget>,
    provisions: Vec<PlannedProvisionEnv>,
    environments: Option<Arc<crate::environment::ExecutionEnvironments>>,
}

impl CreateEnvsPlan {
    fn pre_provision_cwd(&self) -> String {
        if let Some(fallback) = &self.primary_cwd_fallback {
            return fallback.clone();
        }
        if self.worktree_requested
            && let Some(local) = self.envs.get("local")
        {
            return local.cwd.clone();
        }
        if let Some(default_target) = &self.default_target {
            if let Some(entry) = self.envs.get(default_target.as_str()) {
                return entry.cwd.clone();
            }
            if let Some(cwd) = self
                .provisions
                .iter()
                .find(|entry| &entry.target == default_target)
                .and_then(|entry| entry.cwd.as_ref())
            {
                return cwd.clone();
            }
        }
        if let Some(local) = self.envs.get("local") {
            return local.cwd.clone();
        }
        if let Some(first) = self.envs.values().next() {
            return first.cwd.clone();
        }
        "/".to_owned()
    }
}

async fn local_session_cwd(config: &ServerConfig, cwd: &str) -> Result<String, RpcError> {
    let resolved = session_cwd(cwd).await?;
    config.check_local_cwd(std::path::Path::new(&resolved))?;
    Ok(resolved)
}

async fn plan_create_environments(
    rpc: &RpcService,
    params: &Create,
) -> Result<CreateEnvsPlan, RpcError> {
    let Some(specs) = &params.envs else {
        if params.default_env.is_some() {
            return Err(RpcError::invalid("defaultEnv requires envs"));
        }
        let cwd = local_session_cwd(&rpc.config, &params.cwd).await?;
        return Ok(CreateEnvsPlan {
            envs: BTreeMap::new(),
            on_demand_envs: BTreeSet::new(),
            default_target: None,
            primary_cwd_fallback: Some(cwd),
            worktree_requested: params.worktree.is_some(),
            owned: Vec::new(),
            provisions: Vec::new(),
            environments: None,
        });
    };
    if specs.is_empty() {
        return Err(RpcError::invalid("envs must not be empty"));
    }
    let mut envs = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut first_target = None;
    let mut owned = Vec::new();
    let mut on_demand_envs = BTreeSet::new();
    let mut provisions = Vec::new();
    let registry = rpc.ctx.get::<crate::environment::ExecutionEnvironments>();
    for spec in specs {
        let (raw_target, raw_cwd, owner, on_demand, provision) = match spec {
            CreateEnvSpec::Target(target) => (target.as_str(), None, false, false, None),
            CreateEnvSpec::Detailed(entry) => (
                entry.target.as_str(),
                entry.cwd.as_deref(),
                entry.owner,
                entry.on_demand,
                entry.provision.as_ref(),
            ),
        };
        let target = dim_agent_capabilities::environment::MountTarget::parse(raw_target)
            .map_err(|error| RpcError::invalid(error.to_string()))?;
        if on_demand && (target.is_local() || provision.is_some()) {
            return Err(RpcError::invalid(
                "only a remote environment that hosts start themselves can be marked as on-demand",
            ));
        }
        if on_demand
            && let Some(provider) = registry
                .as_ref()
                .and_then(|registry| registry.forbids_on_demand(&target))
        {
            return Err(RpcError::invalid(format!(
                "environments managed by provider `{provider}` cannot be marked as on-demand"
            )));
        }
        if !seen.insert(target.clone()) {
            return Err(RpcError::invalid(format!(
                "duplicate environment target `{target}`"
            )));
        }
        if first_target.is_none() {
            first_target = Some(target.clone());
        }
        let explicit_cwd = raw_cwd
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned);
        if let Some(provider) = provision {
            if target.is_local() {
                return Err(RpcError::invalid("local environment cannot be provisioned"));
            }
            provisions.push(PlannedProvisionEnv {
                provider: provider.as_str().to_owned(),
                target,
                cwd: explicit_cwd,
            });
            continue;
        }
        let cwd = match explicit_cwd {
            Some(path) if target.is_local() => local_session_cwd(&rpc.config, &path).await?,
            Some(path) => path,
            None if target.is_local() => local_session_cwd(&rpc.config, &params.cwd).await?,
            None => {
                let registry = registry.as_ref().ok_or_else(|| {
                    RpcError::app(
                        -32000,
                        "environments_unavailable",
                        "Execution environments unavailable",
                    )
                })?;
                let manifest = match registry.readiness(&target) {
                    Some(manifest) => manifest,
                    None => registry.describe(&target).await.map_err(|_| {
                        RpcError::app(
                            -32000,
                            "env_offline",
                            format!("Environment `{target}` is offline; connect it or provide cwd"),
                        )
                    })?,
                };
                if let Some(root) = manifest
                    .roots
                    .first()
                    .map(|value| value.trim())
                    .filter(|value| !value.is_empty())
                {
                    root.to_owned()
                } else if !manifest.home.trim().is_empty() {
                    manifest.home
                } else {
                    "/".to_owned()
                }
            }
        };
        if owner {
            owned.push(target.clone());
        }
        if on_demand {
            on_demand_envs.insert(target.as_str().to_owned());
        }
        envs.insert(
            target.as_str().to_owned(),
            dim_agent_runtime::SessionEnvEntry { cwd },
        );
    }
    if params.worktree.is_some()
        && !seen.contains(&dim_agent_capabilities::environment::MountTarget::Local)
    {
        return Err(RpcError::invalid("worktree requires the local environment"));
    }
    let default_target = match params.default_env.as_deref() {
        Some(raw) => {
            let parsed = dim_agent_capabilities::environment::MountTarget::parse(raw)
                .map_err(|error| RpcError::invalid(error.to_string()))?;
            if !seen.contains(&parsed) {
                return Err(RpcError::invalid("defaultEnv must be included in envs"));
            }
            parsed
        }
        None => first_target.expect("envs is non-empty"),
    };
    let environments = if provisions.is_empty() {
        None
    } else {
        let environments = registry.ok_or_else(|| {
            RpcError::app(
                -32000,
                "environments_unavailable",
                "Execution environments unavailable",
            )
        })?;
        for entry in &provisions {
            if !environments.has_provider(&entry.provider) {
                return Err(RpcError::app(
                    -32000,
                    "environments_unavailable",
                    format!(
                        "Execution environment provider `{}` is unavailable",
                        entry.provider
                    ),
                ));
            }
        }
        Some(environments)
    };
    Ok(CreateEnvsPlan {
        envs,
        on_demand_envs,
        default_target: Some(default_target),
        primary_cwd_fallback: None,
        worktree_requested: params.worktree.is_some(),
        owned,
        provisions,
        environments,
    })
}

async fn provision_create_environments(
    mut plan: CreateEnvsPlan,
    unloading: &CancellationToken,
) -> Result<
    (
        String,
        Option<dim_agent_runtime::SessionEnvironmentsConfig>,
        BTreeSet<String>,
        Vec<dim_agent_capabilities::environment::MountTarget>,
        Option<crate::environment::ProvisionedTargetGuard>,
    ),
    RpcError,
> {
    let Some(mut default_target) = plan.default_target else {
        return Ok((
            plan.primary_cwd_fallback.expect("cwd validated"),
            None,
            BTreeSet::new(),
            Vec::new(),
            None,
        ));
    };
    let guard = if plan.provisions.is_empty() {
        None
    } else {
        let environments = plan.environments.expect("execution environments validated");
        let mut guard = crate::environment::ProvisionedTargetGuard::new(environments);
        let mut default_remapped = false;
        for entry in plan.provisions {
            let requested_target = entry.target;
            let reply = match guard
                .provision(
                    &entry.provider,
                    Some(requested_target.clone()),
                    entry.cwd.clone(),
                    None,
                    unloading,
                )
                .await
            {
                Ok(reply) => reply,
                Err(crate::environment::ExecutionProviderError::Cancelled { .. })
                    if unloading.is_cancelled() =>
                {
                    guard.rollback().await;
                    return Err(RpcError::reloading());
                }
                Err(error) => {
                    guard.rollback().await;
                    return Err(crate::environment::map_provider_rpc_error(error));
                }
            };
            let actual_target = reply.target;
            if plan.envs.contains_key(actual_target.as_str())
                || plan.on_demand_envs.contains(actual_target.as_str())
            {
                guard.rollback().await;
                return Err(RpcError::invalid(format!(
                    "provisioned environment target `{actual_target}` collides with an existing session environment"
                )));
            }
            if !default_remapped && default_target == requested_target {
                default_target = actual_target.clone();
                default_remapped = true;
            }
            let cwd = entry.cwd.unwrap_or(reply.remote_root);
            plan.envs.insert(
                actual_target.as_str().to_owned(),
                dim_agent_runtime::SessionEnvEntry { cwd },
            );
        }
        Some(guard)
    };
    let primary_cwd = if plan.worktree_requested {
        plan.envs
            .get("local")
            .expect("local validated for worktree")
            .cwd
            .clone()
    } else {
        plan.envs
            .get(default_target.as_str())
            .expect("default env exists")
            .cwd
            .clone()
    };
    Ok((
        primary_cwd,
        Some(dim_agent_runtime::SessionEnvironmentsConfig {
            envs: plan.envs,
            default_env: default_target.as_str().to_owned(),
        }),
        plan.on_demand_envs,
        plan.owned,
        guard,
    ))
}

fn store_create_environments(
    config: &mut dim_agent_runtime::SessionConfig,
    environments: Option<dim_agent_runtime::SessionEnvironmentsConfig>,
    on_demand_envs: BTreeSet<String>,
) {
    config.environments = environments;
    config.on_demand_envs = on_demand_envs;
}

pub(crate) fn configuration_outcome(
    outcome: dim_agent_runtime::ConfigureOutcome,
) -> Result<&'static str, RpcError> {
    match outcome {
        dim_agent_runtime::ConfigureOutcome::Adopted => Ok("adopted"),
        dim_agent_runtime::ConfigureOutcome::Unchanged => Ok("unchanged"),
        dim_agent_runtime::ConfigureOutcome::Superseded => Err(RpcError::app(
            -32000,
            "configuration_superseded",
            "Configuration was superseded by another update",
        )),
    }
}

fn apply_external_reasoning_preference(
    model: &mut dim_agent_types::ModelSelection,
    preferences: &ModelPreferenceUpdate,
) {
    match &preferences.reasoning_effort {
        Some(PreferenceUpdate::Value(effort)) => {
            let config = model.config.get_or_insert_with(Default::default);
            let reasoning = config.reasoning.get_or_insert_with(Default::default);
            reasoning.effort = Some(effort.clone());
        }
        Some(PreferenceUpdate::Clear(_)) => {
            if let Some(config) = model.config.as_mut()
                && let Some(reasoning) = config.reasoning.as_mut()
            {
                reasoning.effort = None;
            }
        }
        None => {}
    }
}

fn integration_pending() -> RpcError {
    RpcError::app(
        -32000,
        "product_integration_pending",
        "Programming integration is pending",
    )
}

struct ModelRollback {
    index: Arc<AgentIndex>,
    session_id: String,
    branch: String,
    previous: dim_agent_types::ModelSelection,
    armed: bool,
}

impl ModelRollback {
    fn armed(
        index: Arc<AgentIndex>,
        session_id: String,
        branch: String,
        previous: dim_agent_types::ModelSelection,
    ) -> Self {
        Self {
            index,
            session_id,
            branch,
            previous,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }

    async fn rollback(mut self) -> Result<(), RpcError> {
        self.armed = false;
        match crate::agents::configure_prompt(
            self.index.as_ref(),
            &self.session_id,
            &self.branch,
            dim_agent_capabilities::prompt::PromptConfigure {
                model: Some(self.previous.clone()),
                ..Default::default()
            },
        )
        .await
        .map_err(AgentError::from)
        {
            Ok(outcome) => {
                configuration_outcome(outcome)?;
                Ok(())
            }
            Err(AgentError::Closed(_)) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

impl Drop for ModelRollback {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let index = self.index.clone();
        let session_id = self.session_id.clone();
        let branch = self.branch.clone();
        let previous = self.previous.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = crate::agents::configure_prompt(
                    index.as_ref(),
                    &session_id,
                    &branch,
                    dim_agent_capabilities::prompt::PromptConfigure {
                        model: Some(previous),
                        ..Default::default()
                    },
                )
                .await;
            });
        }
    }
}

pub(crate) fn provider_error(error: dim_agent_capabilities::host::HostError) -> RpcError {
    let kind = match &error {
        dim_agent_capabilities::host::HostError::Cancelled(_) => "provider_cancelled",
        _ => "provider_failed",
    };
    RpcError::app(-32000, kind, error.to_string())
}

fn model_selection_error(error: HostError, default_preview: bool) -> RpcError {
    let exhausted = default_preview
        && matches!(
            error,
            HostError::Failed {
                kind: HostErrorKind::NoAvailableModel,
                ..
            }
        );
    let mut error = provider_error(error);
    if exhausted && let Some(data) = &mut error.data {
        data.details
            .insert("defaultCandidatesExhausted".into(), true.into());
    }
    error
}

pub(crate) fn port_error(error: ModelPortError) -> RpcError {
    let kind = match &error {
        ModelPortError::Cancelled { .. } => "provider_cancelled",
        _ => "provider_failed",
    };
    RpcError::app(-32000, kind, error.to_string())
}

#[derive(Default)]
struct UiPresence {
    leaves: HashSet<String>,
    disposing: HashSet<String>,
}

pub(crate) struct ConnectionHub {
    parts: Arc<dim_agent_runtime::PartRegistry>,
    config: Arc<ServerConfig>,
    pub(crate) control: Arc<ProcessActivity>,
    pub(crate) ctx: Ctx,
    connections: Mutex<HashMap<String, Weak<Connection>>>,
    admission: Mutex<ShutdownAdmission>,
    pub(crate) tasks: TaskTracker,
    pub(crate) shutdown_requests: TaskTracker,
    pub(crate) replies: TaskTracker,
    closing: CancellationToken,
    rpc: RwLock<Option<Arc<RpcService>>>,
    pub(crate) web: crate::web::entry::WebEntry,
    pub(crate) uploads: tokio::sync::Semaphore,
    staging: tokio::sync::OnceCell<Arc<UploadStaging>>,
    pub(crate) ui: Arc<crate::ui::host::UiHost>,
    ui_presence: Mutex<UiPresence>,
    #[cfg(feature = "testing")]
    follow_hold: Mutex<Option<Arc<crate::FollowHold>>>,
    #[cfg(feature = "testing")]
    branches_hold: Mutex<Option<Arc<crate::BranchesHold>>>,
    #[cfg(feature = "testing")]
    attach_check_hold: Mutex<Option<Arc<crate::AttachCheckHold>>>,
    #[cfg(feature = "testing")]
    attach_registration_hold: Mutex<Option<Arc<crate::AttachRegistrationHold>>>,
    #[cfg(feature = "testing")]
    attach_publish_hold: Mutex<Option<Arc<crate::AttachPublishHold>>>,
    #[cfg(feature = "testing")]
    fail_attach_before_registration: std::sync::atomic::AtomicBool,
}
const DEFAULT_DRAIN_TIMEOUT: Duration = Duration::from_secs(30);
const DRAIN_POLL_INTERVAL: Duration = Duration::from_millis(25);

fn daemon_draining_error() -> RpcError {
    RpcError::app(-32000, "daemon_draining", "Server is draining for shutdown")
}

pub(crate) struct DrainControl {
    requester: String,
    wake: CancellationToken,
    aborted: AtomicBool,
}

#[derive(Default)]
pub(crate) enum ShutdownAdmission {
    #[default]
    Open,
    Draining(Arc<DrainControl>),
    ClosingForIdle,
    ClosingForDrain,
}
#[derive(Clone, Copy, Debug)]
pub(crate) struct IdleBusy {
    pub connections: usize,
    pub attached_sessions: usize,
    pub running: usize,
}
#[derive(Clone, Copy, Debug)]
pub(crate) enum IdleRefusal {
    AlreadyRequested,
    Busy(IdleBusy),
    ProcessWork,
}
impl ConnectionHub {
    pub(crate) fn accept(
        self: &Arc<Self>,
        reader: Reader,
        writer: Writer,
        entry: Entry,
        closing: CancellationToken,
    ) -> tokio::task::JoinHandle<()> {
        #[cfg(feature = "testing")]
        let writer = match (self.config.write_failure, writer) {
            (Some(kind), Writer::Local(_)) => Writer::Failing(kind),
            (_, writer) => writer,
        };
        let (connection, outbound) = Connection::new(self.clone(), entry, closing);
        self.tasks.spawn(connection.run(reader, writer, outbound))
    }

    pub(crate) fn attached(&self, connection_id: &str, session_id: &str) -> bool {
        self.connection(connection_id)
            .is_some_and(|connection| connection.is_attached(session_id))
    }

    pub(crate) fn write(&self, connection_id: &str, notification: Notification) -> bool {
        let Some(connection) = self.connection(connection_id) else {
            return false;
        };
        connection
            .sender
            .send(Outbound::notice(notification), false)
            .is_ok()
    }

    pub(crate) fn counts(&self, entry: Entry) -> usize {
        self.entry_connections(entry).len()
    }

    pub(crate) fn set_leaf_connection(&self, connection_id: &str, leaf: bool) {
        let mut presence = self.ui_presence.lock().expect("ui presence");
        if leaf {
            presence.leaves.insert(connection_id.to_owned());
        } else {
            presence.leaves.remove(connection_id);
        }
    }

    pub(crate) fn set_disposing(&self, connection_id: &str, disposing: bool) {
        let mut presence = self.ui_presence.lock().expect("ui presence");
        if disposing {
            presence.disposing.insert(connection_id.to_owned());
        } else {
            presence.disposing.remove(connection_id);
        }
    }

    fn clear_ui_presence(&self, connection_id: &str) {
        let mut presence = self.ui_presence.lock().expect("ui presence");
        presence.leaves.remove(connection_id);
        presence.disposing.remove(connection_id);
    }

    fn new(
        config: Arc<ServerConfig>,
        control: Arc<ProcessActivity>,
        ctx: Ctx,
        ui: Arc<crate::ui::host::UiHost>,
        parts: Arc<dim_agent_runtime::PartRegistry>,
    ) -> Self {
        Self {
            parts,
            web: crate::web::entry::WebEntry::new(config.web_assets.clone()),
            ui,
            ui_presence: Mutex::new(UiPresence::default()),
            connections: Mutex::new(HashMap::new()),
            admission: Mutex::new(ShutdownAdmission::Open),
            uploads: tokio::sync::Semaphore::new(4),
            staging: Default::default(),
            tasks: TaskTracker::new(),
            shutdown_requests: TaskTracker::new(),
            replies: TaskTracker::new(),
            closing: CancellationToken::new(),
            rpc: RwLock::new(None),
            control,
            ctx,
            config,
            #[cfg(feature = "testing")]
            follow_hold: Mutex::new(None),
            #[cfg(feature = "testing")]
            branches_hold: Mutex::new(None),
            #[cfg(feature = "testing")]
            attach_check_hold: Mutex::new(None),
            #[cfg(feature = "testing")]
            attach_registration_hold: Mutex::new(None),
            #[cfg(feature = "testing")]
            attach_publish_hold: Mutex::new(None),
            #[cfg(feature = "testing")]
            fail_attach_before_registration: std::sync::atomic::AtomicBool::new(false),
        }
    }
    pub(crate) async fn upload_staging(&self) -> Result<&Arc<UploadStaging>, RpcError> {
        self.staging
            .get_or_try_init(|| async {
                let database = self.config.database_path.clone();
                tokio::task::spawn_blocking(move || UploadStaging::open(database).map(Arc::new))
                    .await
                    .map_err(|_| RpcError::interrupted())?
            })
            .await
    }
    pub(crate) fn config(&self) -> &ServerConfig {
        &self.config
    }
    pub(crate) fn with_rpc<R>(&self, f: impl FnOnce(&Arc<RpcService>) -> R) -> Result<R, RpcError> {
        let handler = self.rpc.read().expect("inbound handler");
        let rpc = handler.as_ref().ok_or_else(RpcError::reloading)?;
        Ok(f(rpc))
    }
    fn register(&self, rpc: Arc<RpcService>) {
        let mut handler = self.rpc.write().expect("inbound handler");
        for connection in self
            .connections
            .lock()
            .expect("connection index")
            .values()
            .filter_map(Weak::upgrade)
        {
            if connection
                .instance
                .get()
                .is_some_and(|instance| *instance != rpc.index.server_instance_id())
            {
                connection.close.record(CloseReason::ServerInstanceChanged);
                connection.closed.cancel();
            }
        }
        *handler = Some(rpc);
    }
    pub(crate) fn take_rpc(&self) -> Option<Arc<RpcService>> {
        self.rpc.write().expect("inbound handler").take()
    }
    fn entry_connections(&self, entry: Entry) -> Vec<Arc<Connection>> {
        self.connections
            .lock()
            .expect("connection index")
            .values()
            .filter_map(Weak::upgrade)
            .filter(|connection| connection.entry == entry)
            .collect()
    }
    pub(crate) fn broadcast_archive_changed(
        &self,
        session_id: &str,
        session_version: Option<u32>,
        archived_at: Option<u64>,
    ) {
        let Some(min_version) = session_version.map(|version| version.max(3)) else {
            return;
        };
        let protected = self.config().protected_profile();
        let connections: Vec<Arc<Connection>> = self
            .connections
            .lock()
            .expect("connection index")
            .values()
            .filter_map(Weak::upgrade)
            .collect();
        for connection in connections {
            if connection
                .version
                .get()
                .is_none_or(|&version| version < min_version)
            {
                continue;
            }
            if connection.entry == Entry::Bare && protected {
                continue;
            }
            let _ = connection.sender.send(
                Outbound::notice(Notification::ArchiveChanged(SessionArchiveChanged {
                    session_id: session_id.to_owned(),
                    archived_at,
                })),
                false,
            );
        }
    }
    fn connection(&self, id: &str) -> Option<Arc<Connection>> {
        self.connections
            .lock()
            .expect("connection index")
            .get(id)
            .and_then(Weak::upgrade)
    }
    pub(crate) fn closing(&self) -> CancellationToken {
        self.closing.clone()
    }
    fn count(&self) -> usize {
        self.connections.lock().expect("connection index").len()
    }
    pub(crate) fn close_for_idle(
        &self,
        requester: &str,
        running: usize,
    ) -> std::result::Result<(), IdleRefusal> {
        let mut admission = self.admission.lock().expect("admission");
        if !matches!(*admission, ShutdownAdmission::Open)
            || crate::control::is_shutdown_requested(&self.control)
        {
            return Err(IdleRefusal::AlreadyRequested);
        }
        let connections = self
            .connections
            .lock()
            .expect("connection index")
            .keys()
            .filter(|id| id.as_str() != requester)
            .count();
        let attached_sessions = {
            let connections = self.connections.lock().expect("connection index");
            let mut sessions = std::collections::HashSet::new();
            for connection in connections.values() {
                let Some(connection) = connection.upgrade() else {
                    continue;
                };
                sessions.extend(
                    connection
                        .attachments
                        .lock()
                        .expect("attachments")
                        .keys()
                        .cloned(),
                );
            }
            sessions.len()
        };
        if connections > 0 || attached_sessions > 0 || running > 0 {
            return Err(IdleRefusal::Busy(IdleBusy {
                connections,
                attached_sessions,
                running,
            }));
        }
        if !crate::control::try_pause(&self.control) {
            return Err(IdleRefusal::ProcessWork);
        }
        *admission = ShutdownAdmission::ClosingForIdle;
        Ok(())
    }
    pub(crate) fn begin_drain(
        &self,
        requester: &str,
        index: &AgentIndex,
        connection_closed: &CancellationToken,
    ) -> Option<Arc<DrainControl>> {
        let mut admission = self.admission.lock().expect("admission");
        if !matches!(*admission, ShutdownAdmission::Open)
            || crate::control::is_shutdown_requested(&self.control)
            || connection_closed.is_cancelled()
        {
            return None;
        }
        index.begin_drain();
        let drain = Arc::new(DrainControl {
            requester: requester.to_owned(),
            wake: CancellationToken::new(),
            aborted: AtomicBool::new(false),
        });
        *admission = ShutdownAdmission::Draining(drain.clone());
        Some(drain)
    }
    pub(crate) fn cancel_drain(&self) {
        let admission = self.admission.lock().expect("admission");
        if let ShutdownAdmission::Draining(drain) = &*admission {
            drain.wake.cancel();
        }
    }
    pub(crate) fn abort_drain_on_close(&self, requester: &str) -> bool {
        let mut admission = self.admission.lock().expect("admission");
        let abort = matches!(
            &*admission,
            ShutdownAdmission::Draining(drain)
                if drain.requester == requester
                    && !self.closing.is_cancelled()
                    && !crate::control::is_shutdown_requested(&self.control)
        );
        if !abort {
            return false;
        }
        if let ShutdownAdmission::Draining(drain) = &*admission {
            drain.aborted.store(true, Ordering::Release);
            drain.wake.cancel();
        }
        if let Some(index) = self.ctx.get::<AgentIndex>() {
            index.abort_drain();
        }
        *admission = ShutdownAdmission::Open;
        true
    }
    pub(crate) fn finish_drain(
        &self,
        drain: &Arc<DrainControl>,
        index: &AgentIndex,
        connection_closed: &CancellationToken,
    ) -> bool {
        let mut admission = self.admission.lock().expect("admission");
        if drain.aborted.load(Ordering::Acquire) {
            return false;
        }
        if connection_closed.is_cancelled()
            && !self.closing.is_cancelled()
            && !crate::control::is_shutdown_requested(&self.control)
            && !drain.wake.is_cancelled()
        {
            drain.aborted.store(true, Ordering::Release);
            if matches!(
                &*admission,
                ShutdownAdmission::Draining(current) if Arc::ptr_eq(current, drain)
            ) {
                index.abort_drain();
                *admission = ShutdownAdmission::Open;
            }
            return false;
        }
        if matches!(
            &*admission,
            ShutdownAdmission::Draining(current) if Arc::ptr_eq(current, drain)
        ) {
            *admission = ShutdownAdmission::ClosingForDrain;
        }
        crate::control::request_shutdown(&self.control, false);
        true
    }
    pub(crate) fn is_draining(&self) -> bool {
        matches!(
            *self.admission.lock().expect("admission"),
            ShutdownAdmission::Draining(_)
        )
    }
    pub(crate) fn admit(&self) -> Result<std::sync::MutexGuard<'_, ShutdownAdmission>, RpcError> {
        let admission = self.admission.lock().expect("admission");
        match *admission {
            ShutdownAdmission::Open => Ok(admission),
            ShutdownAdmission::Draining(_) => Err(daemon_draining_error()),
            ShutdownAdmission::ClosingForIdle | ShutdownAdmission::ClosingForDrain => {
                Err(RpcError::wire(-32603, "Server is shutting down"))
            }
        }
    }
    fn attached_clients(&self, session: &str) -> usize {
        self.connections
            .lock()
            .expect("connection index")
            .values()
            .filter_map(Weak::upgrade)
            .filter(|conn| conn.is_attached(session))
            .count()
    }
    #[cfg(feature = "testing")]
    pub(crate) fn hold_next_follow(&self) -> Arc<crate::FollowHold> {
        let hold = Arc::new(crate::FollowHold::default());
        *self.follow_hold.lock().expect("follow hold") = Some(hold.clone());
        hold
    }
    #[cfg(feature = "testing")]
    pub(crate) fn take_follow_hold(&self) -> Option<Arc<crate::FollowHold>> {
        self.follow_hold.lock().expect("follow hold").take()
    }
    #[cfg(feature = "testing")]
    pub(crate) fn hold_next_branches(&self) -> Arc<crate::BranchesHold> {
        let hold = Arc::new(crate::BranchesHold::default());
        *self.branches_hold.lock().expect("branches hold") = Some(hold.clone());
        hold
    }
    #[cfg(feature = "testing")]
    pub(crate) fn take_branches_hold(&self) -> Option<Arc<crate::BranchesHold>> {
        self.branches_hold.lock().expect("branches hold").take()
    }
    #[cfg(feature = "testing")]
    pub(crate) fn hold_next_attach_check(&self) -> Arc<crate::AttachCheckHold> {
        let hold = Arc::new(crate::AttachCheckHold::default());
        *self.attach_check_hold.lock().expect("attach check hold") = Some(hold.clone());
        hold
    }
    #[cfg(feature = "testing")]
    pub(crate) fn take_attach_check_hold(&self) -> Option<Arc<crate::AttachCheckHold>> {
        self.attach_check_hold
            .lock()
            .expect("attach check hold")
            .take()
    }
    #[cfg(feature = "testing")]
    pub(crate) fn hold_next_attach_registration(&self) -> Arc<crate::AttachRegistrationHold> {
        let hold = Arc::new(crate::AttachRegistrationHold::default());
        *self
            .attach_registration_hold
            .lock()
            .expect("attach registration hold") = Some(hold.clone());
        hold
    }
    #[cfg(feature = "testing")]
    pub(crate) fn take_attach_registration_hold(
        &self,
    ) -> Option<Arc<crate::AttachRegistrationHold>> {
        self.attach_registration_hold
            .lock()
            .expect("attach registration hold")
            .take()
    }
    #[cfg(feature = "testing")]
    pub(crate) fn hold_next_attach_publish(
        &self,
        after_reply: bool,
    ) -> Arc<crate::AttachPublishHold> {
        let hold = Arc::new(crate::AttachPublishHold {
            after_reply,
            ..Default::default()
        });
        *self
            .attach_publish_hold
            .lock()
            .expect("attach publish hold") = Some(hold.clone());
        hold
    }
    #[cfg(feature = "testing")]
    pub(crate) fn take_attach_publish_hold(&self) -> Option<Arc<crate::AttachPublishHold>> {
        self.attach_publish_hold
            .lock()
            .expect("attach publish hold")
            .take()
    }
    #[cfg(feature = "testing")]
    pub(crate) fn fail_next_attach_before_registration(&self) {
        self.fail_attach_before_registration
            .store(true, Ordering::SeqCst);
    }
    #[cfg(feature = "testing")]
    pub(crate) fn take_attach_failure_before_registration(&self) -> bool {
        self.fail_attach_before_registration
            .swap(false, Ordering::SeqCst)
    }
    pub(crate) fn notify_clients(&self, session: &str) {
        let _ = self.ctx.emit(
            dim_agent_capabilities::environment_clients::ClientsChanged {
                name: dim_agent_capabilities::environment_clients::clients_changes(session),
                session_id: session.to_owned(),
            },
        );
    }
    pub(crate) fn client_presences(
        &self,
        session: &str,
    ) -> Vec<dim_agent_capabilities::environment_clients::ClientPresence> {
        use dim_agent_capabilities::environment_clients::ClientPresence;
        let connections: Vec<_> = self
            .connections
            .lock()
            .expect("connection index")
            .values()
            .filter_map(Weak::upgrade)
            .filter(|conn| conn.is_attached(session))
            .collect();
        let presence = self.ui_presence.lock().expect("ui presence");
        connections
            .into_iter()
            .filter(|conn| !presence.disposing.contains(&conn.id))
            .map(|connection| {
                let channel = if presence.leaves.contains(&connection.id) {
                    ClientChannel::Tui
                } else {
                    connection.channel()
                };
                ClientPresence {
                    channel,
                    label: connection.label(),
                }
            })
            .collect()
    }
    pub(crate) fn has_elicitation_responder(
        &self,
        session: &str,
        mode: crate::mcp::ElicitationMode,
    ) -> bool {
        let protected = self.config().protected_profile();
        let feature = mode.feature();
        let connections: Vec<_> = self
            .connections
            .lock()
            .expect("connection index")
            .values()
            .filter_map(Weak::upgrade)
            .filter(|conn| conn.is_attached(session))
            .collect();
        let presence = self.ui_presence.lock().expect("ui presence");
        connections.into_iter().any(|conn| {
            !presence.disposing.contains(&conn.id)
                && conn.version.get().is_some_and(|&version| version >= 3)
                && conn.submission_authorization.get().is_none()
                && !(conn.entry == Entry::Bare && protected)
                && conn.offers(feature)
        })
    }
    pub(crate) async fn close(&self) {
        self.closing.cancel();
        self.tasks.close();
        self.tasks.wait().await;
    }
}

pub(crate) struct ConnectionPlugin {
    config: Arc<ServerConfig>,
    control: Key<ProcessActivity>,
    ui: Key<crate::ui::host::UiHost>,
    clients: Key<dim_agent_capabilities::environment_clients::Connection>,
    parts: Key<dim_agent_runtime::PartRegistry>,
}
impl ConnectionPlugin {
    pub fn new(names: &Names<'_>, config: Arc<ServerConfig>) -> rutis::Result<Self> {
        Ok(Self {
            config,
            control: names.key()?,
            ui: names.key()?,
            clients: names.key()?,
            parts: names.key()?,
        })
    }
}
fn hub_clients(hub: Arc<ConnectionHub>) -> dim_agent_capabilities::environment_clients::Connection {
    use dim_agent_capabilities::environment_clients::Connection;
    Connection::new(Arc::new(move |session_id| hub.client_presences(session_id)))
}
fn hub_elicitation_responders(hub: Arc<ConnectionHub>) -> crate::mcp::ElicitationResponders {
    crate::mcp::ElicitationResponders::new(Arc::new(move |session_id, mode| {
        hub.has_elicitation_responder(session_id, mode)
    }))
}
impl DynPlugin for ConnectionPlugin {
    fn name(&self) -> &str {
        "Connection"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.control.erase(), self.ui.erase(), self.parts.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let control = ctx.require_at(&self.control)?;
            let ui = ctx.require_at(&self.ui)?;
            let parts = ctx.require_at(&self.parts)?;
            let hub = Arc::new(ConnectionHub::new(
                self.config.clone(),
                control,
                ctx.clone(),
                ui.clone(),
                parts.clone(),
            ));
            ui.connect(&hub);
            let owner = hub.clone();
            ctx.effect(move || async move {
                owner.close().await;
                Ok(())
            })?;
            if self
                .config
                .database_path
                .as_deref()
                .is_some_and(|db| UploadStaging::directory(db).exists())
            {
                let recovering = hub.clone();
                hub.tasks.spawn(async move {
                    let _ = recovering.upload_staging().await;
                });
            }
            ctx.provide_as::<ConnectionHub>(hub.clone())?;
            ctx.provide_as::<crate::mcp::ElicitationResponders>(Arc::new(
                hub_elicitation_responders(hub.clone()),
            ))?;
            dim_agent_capabilities::environment_clients::register_parts(ctx, &parts)?;
            ctx.provide_at(self.clients.clone(), Arc::new(hub_clients(hub)))?;
            Ok(Effect::Done)
        })
    }
}

pub(crate) struct RpcService {
    pub(crate) index: Arc<AgentIndex>,
    ctx: Ctx,
    pub(crate) management: Arc<crate::methods::ManagementMethods>,
    pub(crate) loader: rutis_loader::Loader,
    pub(crate) stopping: CancellationToken,
    pub(crate) control: Arc<ProcessActivity>,
    pub(crate) config: Arc<ServerConfig>,
    pub(crate) callers: Arc<Callers>,
    pub(crate) mcp: Option<()>,
    pub(crate) commands: TaskTracker,
    pub(crate) unloading: CancellationToken,
}

impl RpcService {
    fn supports_submission(&self, auth: &crate::managed_provider::ExecutionAuthorization) -> bool {
        !auth.read_only
            && self.config.session_execution
            && self.config.product_home.is_some()
            && self
                .ctx
                .get_at(&crate::managed_provider::owner_key())
                .is_some_and(|owner| {
                    owner.supports_execution_authorization(&auth.provider_id, &self.stopping)
                })
    }

    pub(crate) fn request(self: &Arc<Self>, connection: &Arc<Connection>, request: Request) {
        let id = request.id.clone();
        let admitted = (|| -> Result<(), RpcError> {
            if connection.closed.is_cancelled()
                || connection.instance.get().map(String::as_str)
                    != Some(self.index.server_instance_id())
            {
                return Err(RpcError::reloading());
            }
            let guard = connection.admit(&request)?;
            connection.require_bound_access(self, request.bound_access)?;
            connection.admit_entry(self, &request.call)?;
            let this = connection.clone();
            let Request { id, call, .. } = request;
            if let Call::Contributed { method, params } = call {
                if connection.protocol_version() >= 3 && session_candidate(self, &method, &params) {
                    if self.stopping.is_cancelled() {
                        return Err(RpcError::reloading());
                    }
                    let rpc = self.clone();
                    let hub_ctx = this.hub.ctx.clone();
                    let progress = this.progress(&id, &method);
                    let sink = CallSink::new(&this, &rpc.unloading);
                    let site = CallSite {
                        connection: sink.clone(),
                        direct: sink.direct(),
                        callers: rpc.callers.clone(),
                        closed: this.closed.clone(),
                    };
                    let err_this = this.clone();
                    let err_id = id.clone();
                    let control = rpc.control.clone();
                    rpc.commands.clone().spawn(async move {
                        let kept = ProcessActivity::keep_typed(&control, &hub_ctx, || async move {
                            match this
                                .session_method(&rpc, method, params, site, progress)
                                .await
                            {
                                Ok((accepted, usage)) => {
                                    this.answer(id, guard, accepted, sink).await;
                                    drop(usage);
                                }
                                Err(error) => {
                                    let _ =
                                        this.sender.send(Outbound::result(id, Err(error)), false);
                                }
                            }
                        })
                        .await;
                        if kept.is_err() {
                            let _ = err_this
                                .sender
                                .send(Outbound::result(err_id, Err(RpcError::reloading())), false);
                        }
                    });
                    return Ok(());
                }
                if connection.protocol_version() < 3 || connection.entry == Entry::Bare {
                    return Err(RpcError::app(
                        -32601,
                        "unknown_method",
                        "Management method is unavailable",
                    ));
                }
                if self.stopping.is_cancelled() {
                    return Err(RpcError::reloading());
                }
                if connection.hub.is_draining()
                    && dim_agent_capabilities::methods::is_mutating(&self.management, &method)
                {
                    return Err(daemon_draining_error());
                }
                let rpc = self.clone();
                let hub_ctx = this.hub.ctx.clone();
                let progress = this.progress(&id, &method);
                let sink = CallSink::new(&this, &rpc.unloading);
                let site = CallSite {
                    connection: sink.clone(),
                    direct: sink.direct(),
                    callers: rpc.callers.clone(),
                    closed: this.closed.clone(),
                };
                let err_this = this.clone();
                let err_id = id.clone();
                let control = rpc.control.clone();
                rpc.commands.clone().spawn(async move {
                    let kept = ProcessActivity::keep_typed(&control, &hub_ctx, || async move {
                        match crate::methods::ManagementMethods::call(
                            &rpc.management,
                            method,
                            params,
                            Some(site),
                            rpc.unloading.clone(),
                            progress,
                        ) {
                            Ok(accepted) => {
                                this.answer(id, guard, accepted, sink).await;
                            }
                            Err(error) => {
                                let _ = this.sender.send(Outbound::result(id, Err(error)), false);
                            }
                        }
                    })
                    .await;
                    if kept.is_err() {
                        let _ = err_this
                            .sender
                            .send(Outbound::result(err_id, Err(RpcError::reloading())), false);
                    }
                });
                return Ok(());
            }
            let rpc = self.clone();
            if matches!(call, Call::Shutdown(_)) {
                let shutdown = connection.hub.shutdown_requests.token();
                rpc.commands.clone().spawn(async move {
                    let _guard = guard;
                    let _shutdown = shutdown;
                    let result = rpc.handle(&this, id.clone(), call).await;
                    if let Some(result) = result {
                        let _ = this.sender.send(Outbound::result(id, result), false);
                    }
                });
                return Ok(());
            }
            let hub_ctx = this.hub.ctx.clone();
            let err_this = this.clone();
            let err_id = id.clone();
            let control = rpc.control.clone();
            rpc.commands.clone().spawn(async move {
                let kept = ProcessActivity::keep_typed(&control, &hub_ctx, || async move {
                    let _guard = guard;
                    let result = rpc.handle(&this, id.clone(), call).await;
                    if let Some(result) = result {
                        let _ = this.sender.send(Outbound::result(id, result), false);
                    }
                })
                .await;
                if kept.is_err() {
                    let _ = err_this
                        .sender
                        .send(Outbound::result(err_id, Err(RpcError::reloading())), false);
                }
            });
            Ok(())
        })();
        if let Err(error) = admitted {
            let _ = connection
                .sender
                .send(Outbound::result(id, Err(error)), false);
        }
    }

    async fn authorize_stored_version(
        &self,
        connection: &Connection,
        session_id: &str,
    ) -> Result<Option<u32>, RpcError> {
        let session_version =
            self.index
                .resolved_version_of(session_id)
                .await
                .map_err(|error| {
                    tracing::error!(%error, %session_id, "Session version lookup failed");
                    RpcError::from(error)
                })?;
        connection.authorize_recorded_version(self, session_id, session_version)?;
        Ok(session_version)
    }
    async fn handle(
        self: &Arc<Self>,
        connection: &Arc<Connection>,
        id: RequestId,
        call: Call,
    ) -> Option<Result<Reply, RpcError>> {
        let admission_error = |error: RpcError| match &call {
            Call::Attach(_)
            | Call::SessionMethods(_)
            | Call::History(_)
            | Call::HistoryDisplay(..)
            | Call::HistoryDetail(_)
            | Call::Export(_) => error.for_failed_read(),
            _ => error,
        };
        if let Err(error) = connection.validate_call(self, &call) {
            return Some(Err(admission_error(error)));
        }
        if call.is_web_entry() {
            return Some(connection.web(call).await);
        }
        if call.is_ui_host() {
            return Some(connection.ui(call).await);
        }
        let session_id = match &call {
            Call::Submit(p) => Some(&p.session_id),
            Call::InputLookup(p) => Some(&p.session_id),
            Call::History(p) | Call::HistoryDisplay(p, ..) => Some(&p.session_id),
            Call::HistoryDetail(p) => Some(&p.session_id),
            Call::Branches(p) => Some(&p.session_id),
            Call::BranchGet(p) => Some(&p.session_id),
            Call::BranchRename(p) => Some(&p.session_id),
            Call::ModelGet(p) => Some(&p.session_id),
            Call::Keys(p) => Some(&p.session_id),
            Call::Stop(p) => Some(&p.session_id),
            Call::Idle(p) => Some(&p.session_id),
            Call::ApprovalRespond(p) => Some(&p.session_id),
            Call::PermissionGet(p) | Call::SessionSkills(p) => Some(&p.session_id),
            Call::PromptRefresh(p) => Some(&p.session_id),
            Call::HostConfigGet(p) => Some(&p.session_id),
            Call::HostConfigUpdate(p) => Some(&p.session_id),
            Call::BasePromptGet(p) | Call::BasePromptRefresh(p) => Some(&p.session_id),
            Call::PermissionUpdate(p) => Some(&p.session_id),
            Call::ExecStop(p) => Some(&p.session_id),
            Call::ModelUpdate(p) => Some(&p.session_id),
            Call::SessionMcp(p) | Call::McpRefresh(p) => Some(&p.session_id),
            Call::McpAppWidget(p) => Some(&p.session_id),
            Call::McpAppCall(p) => Some(&p.session_id),
            Call::Attach(p) => Some(&p.session_id),
            Call::BranchCreate(p) => Some(&p.session_id),
            Call::BranchReplace(p) => Some(&p.session_id),
            Call::BranchEnd(p) => Some(&p.session_id),
            Call::BranchSetDefault(p) => Some(&p.session_id),
            Call::SessionMethods(p) => Some(&p.session_id),
            Call::Close(p) if self.index.session_available(&p.session_id) => Some(&p.session_id),
            _ => None,
        };
        let expected_cwd = match &call {
            Call::Attach(p) => match p.expected_cwd.as_deref() {
                Some(cwd) => match crate::protocol::canonical_cwd(cwd).await {
                    Ok(cwd) => Some(cwd),
                    Err(error) => return Some(Err(error)),
                },
                None => None,
            },
            _ => None,
        };
        let usage = if let Some(session_id) = session_id {
            let timing = match &call {
                Call::Attach(_) => tracing::trace_span!(
                    target: "dim_app_server::startup_timing", parent: None, "session.attach.acquire"
                ),
                Call::History(_) | Call::HistoryDisplay(..) => tracing::trace_span!(
                    target: "dim_app_server::startup_timing", parent: None, "session.history.acquire"
                ),
                _ => tracing::Span::none(),
            };
            match self
                .index
                .acquire_checked(session_id, expected_cwd.as_deref())
                .instrument(timing)
                .await
            {
                Ok(usage) => Some(usage),
                Err(error) => return Some(Err(admission_error(error.into()))),
            }
        } else {
            None
        };
        if call.is_execution_session() {
            return Some(tokio::select! {
                biased;
                _ = self.unloading.cancelled() => Err(RpcError::interrupted()),
                result = connection.execution_session(self, usage.as_ref().expect("execution operation pins its Session"), call) => result,
            });
        }
        let delivery = match &call {
            Call::Stop(p) => Some(&p.session_id),
            Call::Idle(p) => Some(&p.session_id),
            _ => None,
        }
        .and_then(|id| {
            connection
                .attachments
                .lock()
                .expect("attachments")
                .get(id)
                .map(|a| a.delivery.clone())
        });
        Some(match call {
            Call::Hello(_) => Err(RpcError::invalid("hello has already completed")),
            Call::Ping => Ok(Reply::Ping(PingResult {
                sessions: self.index.session_count(),
                connections: connection.hub.count(),
                server_version: SERVER_VERSION,
            })),
            Call::Shutdown(params) => {
                if params.drain && params.if_idle {
                    return Some(Err(RpcError::invalid(
                        "daemon.shutdown cannot set both ifIdle and drain",
                    )));
                }
                if params.drain && params.force {
                    return Some(Err(RpcError::invalid(
                        "daemon.shutdown cannot set both force and drain",
                    )));
                }
                if params.drain_timeout_ms.is_some() && !params.drain {
                    return Some(Err(RpcError::invalid(
                        "drainTimeoutMs requires drain: true",
                    )));
                }
                if params.drain {
                    let drain = {
                        let mut reply = connection.shutdown_reply.lock().expect("shutdown reply");
                        if reply.is_some() {
                            return Some(Err(RpcError::invalid("Shutdown already requested")));
                        }
                        let Some(drain) = connection.hub.begin_drain(
                            &connection.id,
                            &self.index,
                            &connection.closed,
                        ) else {
                            return Some(Err(RpcError::invalid("Shutdown already requested")));
                        };
                        *reply = Some((id, Some(drain.clone())));
                        drain
                    };
                    let timeout = params
                        .drain_timeout_ms
                        .map(Duration::from_millis)
                        .unwrap_or(DEFAULT_DRAIN_TIMEOUT);
                    let deadline = tokio::time::Instant::now() + timeout;
                    loop {
                        if self.index.running_sessions() == 0
                            || tokio::time::Instant::now() >= deadline
                            || drain.wake.is_cancelled()
                            || connection.closed.is_cancelled()
                            || crate::control::is_shutdown_requested(&self.control)
                        {
                            break;
                        }
                        let sleep_until =
                            (tokio::time::Instant::now() + DRAIN_POLL_INTERVAL).min(deadline);
                        tokio::select! {
                            biased;
                            _ = self.control.closing() => break,
                            _ = drain.wake.cancelled() => break,
                            _ = connection.closed.cancelled() => break,
                            _ = tokio::time::sleep_until(sleep_until) => {}
                        }
                    }
                    if !connection
                        .hub
                        .finish_drain(&drain, &self.index, &connection.closed)
                    {
                        *connection.shutdown_reply.lock().expect("shutdown reply") = None;
                    }
                    return None;
                }
                if params.if_idle && !params.force {
                    let running = self.index.running_sessions();
                    match connection.hub.close_for_idle(&connection.id, running) {
                        Ok(()) => {}
                        Err(IdleRefusal::AlreadyRequested) => {
                            return Some(Err(RpcError::invalid("Shutdown already requested")));
                        }
                        Err(IdleRefusal::Busy(busy)) => {
                            return Some(Err(RpcError::daemon_busy(
                                busy.connections,
                                busy.attached_sessions,
                                busy.running,
                            )));
                        }
                        Err(IdleRefusal::ProcessWork) => {
                            return Some(Err(RpcError::service(
                                "daemon_busy",
                                "The daemon has accepted process work; retry after it settles",
                            )));
                        }
                    }
                    self.index.quiesce();
                }
                if !params.force {
                    let mut reply = connection.shutdown_reply.lock().expect("shutdown reply");
                    if reply.is_some() {
                        return Some(Err(RpcError::invalid("Shutdown already requested")));
                    }
                    *reply = Some((id, None));
                    drop(reply);
                    connection.hub.cancel_drain();
                    crate::control::request_shutdown(&self.control, false);
                    return None;
                }
                let ack = connection
                    .sender
                    .send(Outbound::result(id, Ok(Reply::empty())), true);
                if let Ok(Some(ack)) = ack {
                    let _ = tokio::time::timeout(self.config.write_timeout, ack).await;
                }
                connection.hub.cancel_drain();
                crate::control::request_shutdown(&self.control, true);
                return None;
            }
            Call::Create(params) => connection.create(self, *params).await,
            Call::ModelPreview(params) => self.preview_model(params, &connection.id).await,
            Call::AccountExpiration(params) => {
                use std::time::{Duration, SystemTime, UNIX_EPOCH};
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default();
                let remaining = Duration::from_millis(params.deadline_unix_ms)
                    .saturating_sub(now)
                    .min(Duration::from_secs(5));
                let provider = self.ctx.get::<crate::provider::ProviderService>();
                let expiration = if let Some(provider) = provider
                    && !remaining.is_zero()
                {
                    let deadline = tokio::time::Instant::now() + remaining;
                    let lookup = provider.expired_subscription(
                        params.provider_id,
                        deadline,
                        &self.unloading,
                    );
                    tokio::select! {
                        biased;
                        _ = connection.closed.cancelled() => None,
                        _ = tokio::time::sleep_until(deadline) => None,
                        result = lookup => result,
                    }
                } else {
                    None
                };
                Ok(Reply::AccountExpiration(AccountExpiration { expiration }))
            }
            Call::CatalogCancel(params) => {
                if let Some(Some(cancel)) = connection
                    .ids
                    .lock()
                    .expect("request identities")
                    .get(&params.request_id)
                {
                    cancel.cancel();
                }
                Ok(Reply::empty())
            }
            Call::Catalog(mut params) => {
                let limit = params.limit.unwrap_or(50);
                if !(1..=200).contains(&limit) {
                    return Some(Err(RpcError::invalid(
                        "catalog limit must be between 1 and 200",
                    )));
                }
                params.limit = Some(limit);
                if let Some(session_ids) = &params.session_ids
                    && session_ids.submitted() > CATALOG_SESSION_IDS_MAX
                {
                    return Some(Err(RpcError::invalid(format!(
                        "catalog sessionIds must hold at most {CATALOG_SESSION_IDS_MAX} entries"
                    ))));
                }
                let cancel = connection.ids.lock().expect("request identities")[&id]
                    .clone()
                    .expect("catalog reads have cancellation");
                match self
                    .index
                    .session_catalog(params, None, connection.protocol_version(), cancel)
                    .await
                {
                    Ok(mut page) => {
                        for summary in &mut page.sessions {
                            summary.session.attached_clients =
                                connection.hub.attached_clients(&summary.session.session_id);
                        }
                        Ok(Reply::Catalog(page))
                    }
                    Err(AgentError::InvalidInput(reason)) => Err(RpcError::invalid(reason)),
                    Err(AgentError::Cancelled(_)) => Err(RpcError::app(
                        -32000,
                        "cancelled",
                        "Session catalog read cancelled",
                    )),
                    Err(error) => Err(RpcError::from(error)),
                }
            }
            Call::AttentionList(params) => self
                .index
                .attention_page(params, connection.protocol_version())
                .map(Reply::Attention),
            Call::AttentionWatch => {
                connection.watch_attention(self);
                Ok(Reply::empty())
            }
            Call::ActiveSessions => connection.active_sessions(self).await,
            Call::WorkspaceSummaries(mut params) => {
                let limit = params.limit.unwrap_or(50);
                if !(1..=200).contains(&limit) {
                    return Some(Err(RpcError::invalid(
                        "workspace limit must be between 1 and 200",
                    )));
                }
                params.limit = Some(limit);
                let cancel = connection.ids.lock().expect("request identities")[&id]
                    .clone()
                    .expect("workspace reads have cancellation");
                match self
                    .index
                    .session_workspace_summaries(params, connection.protocol_version(), cancel)
                    .await
                {
                    Ok(page) => Ok(Reply::WorkspaceSummaries(page)),
                    Err(AgentError::InvalidInput(reason)) => Err(RpcError::invalid(reason)),
                    Err(AgentError::Cancelled(_)) => Err(RpcError::app(
                        -32000,
                        "cancelled",
                        "Workspace summary read cancelled",
                    )),
                    Err(error) => Err(RpcError::from(error)),
                }
            }
            Call::Summaries(Summaries {
                agent_id,
                include_closed,
                archived,
            }) => {
                if let Some(agent_id) = agent_id.as_deref()
                    && let Some(reason) = self.index.unavailable_agent(agent_id)
                {
                    return Some(Err(RpcError::from(AgentError::Storage(reason))));
                }
                if self.config.database_path.is_some() {
                    let cancel = connection.ids.lock().expect("request identities")[&id]
                        .clone()
                        .expect("summary reads have cancellation");
                    return Some(
                        match self
                            .index
                            .session_catalog(
                                Catalog {
                                    with_internal: true,
                                    with_acp_sessions: true,
                                    with_automation_sessions: true,
                                    include_closed,
                                    archived,
                                    ..Catalog::default()
                                },
                                agent_id,
                                connection.protocol_version(),
                                cancel,
                            )
                            .await
                        {
                            Ok(mut page) => {
                                for summary in &mut page.sessions {
                                    summary.session.attached_clients = connection
                                        .hub
                                        .attached_clients(&summary.session.session_id);
                                }
                                Ok(Reply::Summaries(page.sessions))
                            }
                            Err(AgentError::Cancelled(_)) => Err(RpcError::app(
                                -32000,
                                "cancelled",
                                "Session catalog read cancelled",
                            )),
                            Err(error) => Err(RpcError::from(error)),
                        },
                    );
                }
                let sessions = self
                    .index
                    .hosts()
                    .into_iter()
                    .filter(|host| {
                        agent_id
                            .as_ref()
                            .is_none_or(|agent| agent == &host.agent_id)
                    })
                    .flat_map(|host| {
                        let sessions = host.agent.sessions();
                        sessions.into_iter().map(move |s| (host.clone(), s))
                    })
                    .filter(|(_, session)| {
                        self.index
                            .version_of(session.id())
                            .is_some_and(|recorded| recorded <= connection.protocol_version())
                    })
                    .collect::<Vec<_>>();
                let mut summaries = Vec::with_capacity(sessions.len());
                'sessions: for (host, session) in sessions {
                    let mut attempt = 0;
                    let (mut record, preview, updated_at) = loop {
                        attempt += 1;
                        let read = match summary_record(&host, &session) {
                            Ok((record, cutoff)) => self
                                .index
                                .session_summary(session.id(), cutoff, session.created_at())
                                .await
                                .map(|(preview, updated_at)| (record, preview, updated_at)),
                            Err(error) => Err(error),
                        };
                        match read {
                            Ok(row) => break row,
                            Err(AgentError::Closed(_)) => continue 'sessions,
                            Err(AgentError::BranchEnded(_)) if attempt < SUMMARY_READ_ATTEMPTS => {}
                            Err(error) => return Some(Err(RpcError::from(error))),
                        }
                    };
                    record.attached_clients = connection.hub.attached_clients(&record.session_id);
                    record.archived_at = self.index.archived_at_in_memory(&record.session_id);
                    match archived.unwrap_or_default() {
                        ArchivedFilter::Exclude if record.archived_at.is_some() => continue,
                        ArchivedFilter::Only if record.archived_at.is_none() => continue,
                        _ => {}
                    }
                    summaries.push(SessionSummary {
                        attention: Some(crate::protocol::SessionAttention::read(&session)),
                        closed: self.index.closed(&record.session_id),
                        session: record,
                        preview,
                        updated_at,
                        source_cwd: None,
                        branches: crate::session_tree::directory(&session)
                            .ok()
                            .as_ref()
                            .map(crate::protocol::BranchSummary::from_directory),
                    });
                }
                Ok(Reply::Summaries(summaries))
            }
            Call::Attach(params) => {
                return connection
                    .attach(
                        self,
                        id.clone(),
                        params,
                        usage.expect("attach pins its Session"),
                    )
                    .await
                    .err()
                    .map(Err);
            }
            Call::Detach(params) => {
                let _transition = connection.transitions.lock().await;
                let retired = connection
                    .attachments
                    .lock()
                    .expect("attachments")
                    .remove(&params.session_id);
                connection.hub.ui.detach(&connection.id, &params.session_id);
                connection.hub.notify_clients(&params.session_id);
                if let Some(retired) = retired {
                    retired.retire().await;
                }
                Ok(Reply::empty())
            }
            Call::Submit(params) => connection.submit(self, params).await,
            Call::InputLookup(params) => connection.input_lookup(self, params).await,
            Call::History(params) => {
                connection
                    .history(
                        self,
                        params,
                        false,
                        crate::protocol::DisplayOptions::default(),
                    )
                    .await
            }
            Call::HistoryDisplay(params, options) => {
                connection.history(self, params, true, options).await
            }
            Call::HistoryDetail(params) => tokio::select! {
                biased;
                _ = connection.closed.cancelled() => return None,
                _ = self.unloading.cancelled() => Err(RpcError::reloading()),
                result = connection.history_detail(self, params) => result,
            },
            Call::Branches(params) => connection.branches(self, params).await,
            Call::BranchGet(params) => connection.branch_get(self, params).await,
            Call::BranchRename(params) => connection.branch_rename(self, params).await,
            Call::ModelGet(params) => connection.model_get(self, params).await,
            Call::Keys(params) => connection.keys(self, params).await,
            Call::Stop(params) => match connection.session(self, &params.session_id) {
                Ok(session) => {
                    let branch = match params.branch_id {
                        Some(branch) => branch,
                        None => match connection.unnamed_branch(&session) {
                            Ok(branch) => branch,
                            Err(error) => return Some(Err(error.into())),
                        },
                    };
                    let stopped = match connection.line_ended_aware(&session, &branch) {
                        Ok(line) => line.context(),
                        Err(error) => return Some(Err(error)),
                    };
                    let result = stopped
                        .stop(
                            params
                                .reason
                                .unwrap_or_else(|| "User interrupted the run.".into()),
                        )
                        .await
                        .map_err(|error| {
                            tracing::error!(%error, session_id=%params.session_id, "Session stop failed");
                            RpcError::from(error)
                        });
                    match result {
                        Ok(sequence) => {
                            connection
                                .barrier(sequence, delivery, &self.unloading)
                                .await
                        }
                        Err(error) => Err(error),
                    }
                }
                Err(e) => Err(e),
            },
            Call::Idle(params) => match connection.session(self, &params.session_id) {
                Ok(session) => {
                    let branch = match params.branch_id {
                        Some(branch) => branch,
                        None => match connection.unnamed_branch(&session) {
                            Ok(branch) => branch,
                            Err(error) => return Some(Err(error.into())),
                        },
                    };
                    let result = tokio::select! {
                        biased;
                        _ = connection.closed.cancelled() => return None,
                        _ = self.unloading.cancelled() => Err(RpcError::reloading()),
                        result = async {
                            if ended_head(&session, &branch).unwrap_or(None).is_some() {
                                return Err(RpcError::from(
                                    dim_agent_runtime::AgentError::BranchEnded(branch.clone()),
                                ));
                            }
                            let line = rpc_line(self.index.as_ref(), session.id(), &branch)?;
                            line.context().idle().await.map_err(RpcError::from)
                        } => result,
                    };
                    match result {
                        Ok(sequence) => {
                            connection
                                .barrier(sequence, delivery, &self.unloading)
                                .await
                        }
                        Err(error) => Err(error),
                    }
                }
                Err(e) => Err(e),
            },
            Call::Close(params) => {
                let result = self
                    .index
                    .close_session(&params.session_id)
                    .await
                    .map_err(|error| {
                        tracing::error!(%error, session_id=%params.session_id, "Session cleanup failed");
                        RpcError::wire(-32000, "Session cleanup failed")
                    })
                    .map(|_| Reply::empty());
                if result.is_ok()
                    && let Some(registry) =
                        self.ctx.get::<crate::environment::ExecutionEnvironments>()
                {
                    registry.teardown_owned_by(&params.session_id).await;
                }
                result
            }
            Call::Delete(params) if params.require_inactive => {
                match self.index.delete_if_inactive(&params.session_id).await {
                    Ok(DeleteOutcome::Removed(deleted)) => {
                        if let Some(registry) =
                            self.ctx.get::<crate::environment::ExecutionEnvironments>()
                        {
                            registry.teardown_owned_by(&params.session_id).await;
                        }
                        Ok(Reply::Deleted(DeleteResult { deleted }))
                    }
                    Ok(DeleteOutcome::InUse(reason)) => {
                        Err(RpcError::app(-32000, "session_active", reason))
                    }
                    Err(error) => {
                        tracing::error!(%error, session_id=%params.session_id, "Session delete failed");
                        Err(RpcError::from(error))
                    }
                }
            }
            Call::Delete(params) => {
                let result = self
                    .index
                    .delete(&params.session_id)
                    .await
                    .map(|deleted| Reply::Deleted(DeleteResult { deleted }))
                    .map_err(|error| {
                        tracing::error!(%error, session_id=%params.session_id, "Session delete failed");
                        RpcError::from(error)
                    });
                if result.is_ok()
                    && let Some(registry) =
                        self.ctx.get::<crate::environment::ExecutionEnvironments>()
                {
                    registry.teardown_owned_by(&params.session_id).await;
                }
                result
            }
            Call::Archive(params) => {
                #[derive(serde::Serialize)]
                #[serde(rename_all = "camelCase")]
                struct ArchiveNotice {
                    archived_at: Option<u64>,
                }
                match self
                    .authorize_stored_version(connection, &params.session_id)
                    .await
                {
                    Err(error) => Err(error),
                    Ok(session_version) => match self
                        .index
                        .archive_session(&params.session_id, params.require_inactive)
                        .await
                    {
                        Ok(crate::agents::ArchiveOutcome::Archived {
                            archived_at,
                            changed,
                        }) => {
                            if changed {
                                let data = serde_json::to_value(ArchiveNotice {
                                    archived_at: Some(archived_at),
                                })
                                .unwrap_or(serde_json::Value::Null);
                                dim_agent_capabilities::session_broadcast::notify(
                                    &self.ctx,
                                    &params.session_id,
                                    dim_agent_capabilities::session_broadcast::SessionNotice {
                                        source: "SessionStore".into(),
                                        kind: "archive".into(),
                                        data,
                                    },
                                );
                                let broadcast_version = match session_version {
                                    Some(version) => Some(version),
                                    None => self
                                        .index
                                        .resolved_version_of(&params.session_id)
                                        .await
                                        .ok()
                                        .flatten(),
                                };
                                connection.hub.broadcast_archive_changed(
                                    &params.session_id,
                                    broadcast_version,
                                    Some(archived_at),
                                );
                            }
                            Ok(Reply::Archived(SessionArchiveResult {
                                session_id: params.session_id,
                                archived_at,
                            }))
                        }
                        Ok(crate::agents::ArchiveOutcome::InUse(reason)) => {
                            Err(RpcError::app(-32000, "session_active", reason))
                        }
                        Ok(crate::agents::ArchiveOutcome::NotFound) => Err(RpcError::app(
                            -32000,
                            "session_not_found",
                            "Session does not exist",
                        )),
                        Ok(crate::agents::ArchiveOutcome::MemberRefused) => Err(RpcError::app(
                            -32000,
                            "session_invalid_input",
                            "Collaborative member Sessions cannot be archived",
                        )),
                        Err(error) => {
                            tracing::error!(%error, session_id=%params.session_id, "Session archive failed");
                            Err(RpcError::from(error))
                        }
                    },
                }
            }
            Call::Unarchive(params) => {
                #[derive(serde::Serialize)]
                #[serde(rename_all = "camelCase")]
                struct ArchiveNotice {
                    archived_at: Option<u64>,
                }
                match self
                    .authorize_stored_version(connection, &params.session_id)
                    .await
                {
                    Err(error) => Err(error),
                    Ok(session_version) => {
                        match self.index.unarchive_session(&params.session_id).await {
                            Ok(crate::agents::UnarchiveOutcome::Unarchived { changed }) => {
                                if changed {
                                    let data =
                                        serde_json::to_value(ArchiveNotice { archived_at: None })
                                            .unwrap_or(serde_json::Value::Null);
                                    dim_agent_capabilities::session_broadcast::notify(
                                        &self.ctx,
                                        &params.session_id,
                                        dim_agent_capabilities::session_broadcast::SessionNotice {
                                            source: "SessionStore".into(),
                                            kind: "archive".into(),
                                            data,
                                        },
                                    );
                                    let broadcast_version = match session_version {
                                        Some(version) => Some(version),
                                        None => self
                                            .index
                                            .resolved_version_of(&params.session_id)
                                            .await
                                            .ok()
                                            .flatten(),
                                    };
                                    connection.hub.broadcast_archive_changed(
                                        &params.session_id,
                                        broadcast_version,
                                        None,
                                    );
                                }
                                Ok(Reply::Unarchived(SessionUnarchiveResult {
                                    session_id: params.session_id,
                                }))
                            }
                            Ok(crate::agents::UnarchiveOutcome::NotFound) => Err(RpcError::app(
                                -32000,
                                "session_not_found",
                                "Session does not exist",
                            )),
                            Ok(crate::agents::UnarchiveOutcome::MemberRefused) => {
                                Err(RpcError::app(
                                    -32000,
                                    "session_invalid_input",
                                    "Collaborative member Sessions cannot be archived",
                                ))
                            }
                            Err(error) => {
                                tracing::error!(%error, session_id=%params.session_id, "Session unarchive failed");
                                Err(RpcError::from(error))
                            }
                        }
                    }
                }
            }
            Call::Fork(params) => match self
                .index
                .fork(
                    &params.session_id,
                    params.branch_id.as_deref(),
                    params.at,
                    params.expected_config.as_ref(),
                    self.ctx
                        .get::<crate::provider::ProviderService>()
                        .as_deref()
                        .map(|provider| (provider, connection.id.as_str())),
                )
                .await
            {
                Ok(fork) => rpc_line(self.index.as_ref(), fork.id(), ROOT_BRANCH_ID)
                    .map(|line| line.sequence())
                    .map(|sequence| {
                        Reply::Fork(ForkResult {
                            session_id: fork.id().to_owned(),
                            sequence,
                        })
                    }),
                Err(error) => Err(error),
            },
            Call::ForkPoint(params) => self
                .index
                .resolve_fork_point(
                    &params.session_id,
                    &params.branch_id,
                    params.anchor.as_ref(),
                )
                .await
                .map(|at| Reply::ForkPoint(ForkPointResult { at })),
            Call::Export(params) => crate::portable::rpc_export(self, params)
                .await
                .map(Reply::Export),
            Call::Import(params) => crate::portable::rpc_import(
                self,
                connection.protocol_version(),
                Some(&connection.id),
                *params,
            )
            .await
            .map(Reply::Import),
            Call::ApprovalRespond(params) => {
                let branch = params
                    .branch_id
                    .clone()
                    .unwrap_or_else(|| DEFAULT_BRANCH_ID.into());
                let result = crate::approval::respond(
                    self.index.as_ref(),
                    &params.session_id,
                    &branch,
                    &params.request_id,
                    params.decision,
                    params.grant_scope,
                    params.reason,
                )
                .await
                .map(|_| Reply::empty());
                result.map_err(|error| {
                    let closing = usage.as_ref().is_some_and(|used| used.session.is_closing());
                    let live = !closing
                        && self
                            .index
                            .line(&params.session_id, &branch)
                            .ok()
                            .and_then(|line| line.context().state().ok())
                            .is_some_and(|state| !state.closed);
                    if error.is_closed() && live {
                        RpcError::reloading()
                    } else {
                        error
                    }
                })
            }
            Call::BranchCreate(params) => connection.create_branch(self, params).await,
            Call::BranchReplace(params) => connection.branch_replace(self, params).await,
            Call::BranchEnd(params) => connection.end_branch(self, params).await,
            Call::BranchSetDefault(params) => connection.set_default_branch(self, params).await,
            Call::SessionMethods(_) => crate::methods::session_listed(
                &self.management,
                &usage.expect("session.methods pins its Session").session,
            )
            .map(|mut methods| {
                if let Some(auth) = connection.submission_authorization.get() {
                    let writes = self.supports_submission(auth);
                    methods.retain(|decl| BoundAccess::method(&decl.name).allowed(writes));
                }
                Reply::SessionMethods(SessionMethodsResult { methods })
            }),
            Call::AgentCreate(params) => self
                .index
                .create(uuid::Uuid::new_v4(), params.profile, None)
                .await
                .map(|host| {
                    Reply::AgentCreated(AgentCreated {
                        agent_id: host.agent_id.clone(),
                    })
                })
                .map_err(RpcError::from),
            Call::AgentList => Ok(Reply::Agents(self.index.list())),
            Call::AgentGet(params) => {
                if let Some(reason) = self.index.unavailable_agent(&params.agent_id) {
                    return Some(Err(RpcError::from(AgentError::Storage(reason))));
                }
                match self.index.get(&params.agent_id).await {
                    Ok(Some(detail)) => Ok(Reply::AgentDetail(detail)),
                    Ok(None) => Err(agent_unknown()),
                    Err(error) => Err(RpcError::from(error)),
                }
            }
            Call::AgentUpdate(params) => {
                if let Some(reason) = self.index.unavailable_agent(&params.agent_id) {
                    return Some(Err(RpcError::from(AgentError::Storage(reason))));
                }
                self.index
                    .update_profile(&params.agent_id, params.profile)
                    .await
                    .map(Reply::AgentDetail)
                    .map_err(RpcError::from)
            }
            Call::AgentDelete(params) => {
                if let Some(reason) = self.index.unavailable_agent(&params.agent_id) {
                    return Some(Err(RpcError::from(AgentError::Storage(reason))));
                }
                match self.index.delete_agent(&params.agent_id).await {
                    Ok(()) => Ok(Reply::empty()),
                    Err(
                        error @ (crate::agents::AgentOpError::Unload(_)
                        | crate::agents::AgentOpError::Settle(_)),
                    ) => {
                        tracing::error!(%error, agent_id=%params.agent_id, "Agent delete failed");
                        Err(RpcError::from(error))
                    }
                    Err(error) => Err(RpcError::from(error)),
                }
            }
            Call::AgentClose(params) => {
                if let Some(reason) = self.index.unavailable_agent(&params.agent_id) {
                    return Some(Err(RpcError::from(AgentError::Storage(reason))));
                }
                if params.agent_id == self.index.default_agent_id() {
                    return Some(Err(RpcError::app(
                        -32000,
                        "agent_default",
                        "The default Agent cannot be closed",
                    )));
                }
                if self
                    .index
                    .host(Some(&params.agent_id))
                    .is_some_and(|host| host.driver.is_some())
                {
                    return Some(Err(RpcError::app(
                        -32000,
                        "agent_driver_managed",
                        "External driver agents are managed by their plugin",
                    )));
                }
                if self
                    .index
                    .owner(&params.agent_id)
                    .is_some_and(|owner| owner.is_some())
                {
                    return Some(Err(crate::protocol::agent_unknown()));
                }
                match self.index.close(&params.agent_id).await {
                    Ok(()) => Ok(Reply::empty()),
                    Err(
                        error @ (crate::agents::AgentOpError::Unload(_)
                        | crate::agents::AgentOpError::Settle(_)),
                    ) => {
                        tracing::error!(%error, agent_id=%params.agent_id, "Agent close failed");
                        Err(RpcError::from(error))
                    }
                    Err(error) => Err(RpcError::from(error)),
                }
            }
            Call::AgentDriverProbe(params) => {
                let host = match self.index.host(Some(&params.agent_id)) {
                    Some(host) => host,
                    None => return Some(Err(agent_unknown())),
                };
                let registry = match self
                    .ctx
                    .get::<crate::external_agents::ExternalTurnRegistry>()
                {
                    Some(registry) => registry,
                    None => return Some(Err(RpcError::reloading())),
                };
                crate::external_agents::rpc::driver_probe(&registry, &host, &self.unloading)
                    .await
                    .map(Reply::AgentDriverProbe)
            }
            Call::AgentDriverConfigList(params) => {
                let host = match self.index.host(Some(&params.agent_id)) {
                    Some(host) => host,
                    None => return Some(Err(agent_unknown())),
                };
                let registry = match self
                    .ctx
                    .get::<crate::external_agents::ExternalTurnRegistry>()
                {
                    Some(registry) => registry,
                    None => return Some(Err(RpcError::reloading())),
                };
                crate::external_agents::rpc::driver_config_list(
                    &registry,
                    &host,
                    params,
                    &self.unloading,
                )
                .await
                .map(Reply::AgentDriverConfigList)
            }
            Call::AgentDriverConfigPatch(params) => {
                let host = match self.index.host(Some(&params.agent_id)) {
                    Some(host) => host,
                    None => return Some(Err(agent_unknown())),
                };
                let registry = match self
                    .ctx
                    .get::<crate::external_agents::ExternalTurnRegistry>()
                {
                    Some(registry) => registry,
                    None => return Some(Err(RpcError::reloading())),
                };
                crate::external_agents::rpc::driver_config_patch(
                    &registry,
                    &host,
                    params,
                    &self.unloading,
                )
                .await
                .map(Reply::AgentDriverConfigPatch)
            }
            _ => unreachable!("contributed methods are dispatched before session operations"),
        })
    }

    async fn preview_model(&self, params: ModelPreview, scope: &str) -> Result<Reply, RpcError> {
        let cwd = session_cwd(&params.cwd).await?;
        let host = self
            .index
            .host(params.agent_id.as_deref())
            .ok_or_else(agent_unknown)?;
        let host_profile = host.profile();
        let mut config =
            crate::agents::session_config(&host_profile, &self.config.session_defaults);
        config.cwd = cwd;
        let provider = self.ctx.get::<crate::provider::ProviderService>();
        let scope = provider
            .as_ref()
            .filter(|provider| params.startup.is_none() && provider.has_scoped_routes(scope))
            .map(|_| scope);
        let admission = self
            .session_model(
                &mut config,
                &host_profile,
                params.model,
                params.model_preferences.unwrap_or_default().into(),
                params.startup,
                scope,
            )
            .await?;
        if let (Some(provider), Some(scope)) = (provider, scope) {
            provider.scoped_model(scope, &config.model)?;
        }
        Ok(Reply::ModelPreview(ModelPreviewResult {
            permission_policy: config.permission_policy,
            capability_snapshot: config.model.capability_snapshot.map(Box::new),
            model_preferences: crate::provider::adopted_selection_preferences(
                config.model.config.as_ref(),
                config.model.metadata.as_ref(),
            ),
            auto_compact_window_elevation: admission
                .as_ref()
                .and_then(|admission| admission.auto_compact_window_elevation.clone()),
            model: dim_agent_types::ModelId {
                provider_id: config.model.provider_id,
                model_id: config.model.model_id,
            },
        }))
    }

    pub(crate) async fn session_model(
        &self,
        config: &mut dim_agent_runtime::SessionConfig,
        profile: &crate::agents::AgentProfile,
        model: Option<ModelSelection>,
        preferences: ModelPreferenceUpdate,
        startup: Option<crate::provider::StartupInput>,
        scope: Option<&str>,
    ) -> Result<Option<crate::provider::StartupSelection>, RpcError> {
        if !self.index.selects_models() && !preferences.is_empty() {
            return Err(RpcError::invalid(
                "Model preferences require the product provider",
            ));
        }
        if let Some(startup) = startup {
            if preferences.clears_reasoning() || preferences.clears_service_tier() {
                return Err(RpcError::invalid(
                    "Startup preferences accept set values only",
                ));
            }
            if self.config.product_home.is_none() {
                return Err(RpcError::invalid(
                    "Model startup requires the protected-local product entry",
                ));
            }
            let provider = self
                .ctx
                .get::<crate::provider::ProviderService>()
                .ok_or_else(RpcError::reloading)?;
            let target = model.unwrap_or_else(|| {
                profile
                    .model
                    .clone()
                    .map(|model| ModelSelection {
                        provider: Some(model.provider_id),
                        model_id: Some(model.model_id),
                    })
                    .unwrap_or_default()
            });
            let default_preview = scope.is_none()
                && target.provider.is_none()
                && target.model_id.is_none()
                && startup.connection.is_none();
            let admission = provider
                .startup_configuration(
                    target,
                    Path::new(&config.cwd),
                    preferences.values(),
                    startup,
                    scope,
                    None,
                    &self.unloading,
                )
                .await
                .map_err(|error| model_selection_error(error, default_preview))?;
            config.model = admission.model.clone();
            return Ok(Some(admission));
        }
        if self.index.selects_models() {
            let explicit = match model {
                Some(ModelSelection {
                    provider: Some(provider_id),
                    model_id: Some(model_id),
                }) => Some(dim_agent_types::ModelId {
                    provider_id,
                    model_id,
                }),
                None
                | Some(ModelSelection {
                    provider: None,
                    model_id: None,
                }) => None,
                _ => {
                    return Err(RpcError::invalid(
                        "Explicit model requires provider and modelId",
                    ));
                }
            };
            config.model = self
                .model_selection(
                    explicit.or_else(|| profile.model.clone()),
                    Some(PathBuf::from(&config.cwd)),
                    preferences,
                    scope,
                )
                .await?;
        } else if let Some(model) = model {
            config.model = dim_agent_types::ModelSelection {
                provider_id: model
                    .provider
                    .unwrap_or_else(|| config.model.provider_id.clone()),
                model_id: model
                    .model_id
                    .unwrap_or_else(|| config.model.model_id.clone()),
                capability_snapshot: None,
                config: None,
                metadata: None,
            };
        }
        Ok(None)
    }

    async fn model_selection(
        &self,
        explicit: Option<dim_agent_types::ModelId>,
        cwd: Option<PathBuf>,
        preferences: ModelPreferenceUpdate,
        scope: Option<&str>,
    ) -> Result<dim_agent_types::ModelSelection, RpcError> {
        if self.config.product_home.is_some() {
            let provider = self
                .ctx
                .get::<crate::provider::ProviderService>()
                .ok_or_else(RpcError::reloading)?;
            let default_preview = scope.is_none() && explicit.is_none();
            return provider
                .configuration_with_preference_update(
                    explicit,
                    cwd.as_deref(),
                    preferences,
                    scope,
                    &self.unloading,
                )
                .await
                .map_err(|error| model_selection_error(error, default_preview));
        }
        if !preferences.is_empty() {
            return Err(provider_error(
                dim_agent_capabilities::host::HostError::failed(
                    "Model preferences require a catalog with capability declarations; configure the API-key model's generation settings in --model-config",
                ),
            ));
        }
        self.index
            .provider_service()
            .ok_or_else(RpcError::reloading)?
            .resolve(ResolveRequest {
                explicit,
                cwd: cwd.map(|path| path.to_string_lossy().into_owned()),
                reasoning_effort: None,
            })
            .await
            .map_err(port_error)
    }
}

pub(crate) struct RpcPlugin {
    config: Arc<ServerConfig>,
    root: Ctx,
    index: Key<AgentIndex>,
    collaboration: Key<crate::collaboration::Collaboration>,
    hub: Key<ConnectionHub>,
    control: Key<ProcessActivity>,
    loader: Key<rutis_loader::Loader>,
    management: Key<crate::methods::ManagementMethods>,
    callers: Key<Callers>,
}
impl RpcPlugin {
    pub fn new(names: &Names<'_>, config: Arc<ServerConfig>, root: Ctx) -> rutis::Result<Self> {
        Ok(Self {
            config,
            root,
            index: names.key()?,
            collaboration: names.key()?,
            hub: names.key()?,
            control: names.key()?,
            loader: names.key()?,
            management: names.key()?,
            callers: Key::of(),
        })
    }
}
impl DynPlugin for RpcPlugin {
    fn name(&self) -> &str {
        "Rpc"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.index.erase(),
            self.collaboration.erase(),
            self.hub.erase(),
            self.control.erase(),
            self.loader.erase(),
            self.management.erase(),
            self.callers.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let index = ctx.require_at(&self.index)?;
            let hub = ctx.require_at(&self.hub)?;
            let control = ctx.require_at(&self.control)?;
            let loader = ctx.require_at(&self.loader)?;
            let management = ctx.require_at(&self.management)?;
            let callers = ctx.require_at(&self.callers)?;
            let service = Arc::new(RpcService {
                index,
                ctx: self.root.clone(),
                management,
                loader: (*loader).clone(),
                stopping: ctx.cancellation_token(),
                control,
                config: self.config.clone(),
                callers,
                mcp: self.config.local_execution().then_some(()),
                commands: TaskTracker::new(),
                unloading: CancellationToken::new(),
            });
            let registered = service.clone();
            let handler = hub.clone();
            ctx.effect(move || async move {
                {
                    let mut handler = hub.rpc.write().expect("inbound handler");
                    if handler
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, &service))
                    {
                        *handler = None;
                    }
                }
                service.unloading.cancel();
                service.commands.close();
                service.commands.wait().await;
                service.callers.clear();
                Ok(())
            })?;
            handler.register(registered);
            Ok(Effect::Done)
        })
    }
}

fn session_candidate(rpc: &RpcService, method: &str, params: &Value) -> bool {
    dim_agent_capabilities::methods::valid_name(method)
        && !rpc.management.holds(method)
        && params.get("sessionId").is_some()
}

/// Process service `callChannel` for connection-bound notifications and close waiting.
pub struct CallChannel {
    callers: Arc<Callers>,
}

impl CallChannel {
    pub fn new(callers: Arc<Callers>) -> Self {
        Self { callers }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NotifyRequest {
    pub connection_id: String,
    pub call_id: String,
    pub method: String,
    #[serde(default)]
    pub params: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClosedRequest {
    pub connection_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum CallChannelError {
    #[error("{message}")]
    Undeclared { message: String },
    #[error("{message}")]
    Gone { message: String },
    #[error("{message}")]
    TooLarge { message: String },
}

impl CallChannelError {
    fn gone(connection: &str) -> Self {
        Self::Gone {
            message: format!("connection {connection} is closed or was not served by this row"),
        }
    }

    fn from_notify(method: &str, connection: &str, error: NotifyError) -> Self {
        match error {
            NotifyError::Undeclared => Self::Undeclared {
                message: format!(
                    "notification {method} is not declared by a namespace the calling row registered"
                ),
            },
            NotifyError::Gone => Self::gone(connection),
            NotifyError::TooLarge => Self::TooLarge {
                message: format!("notification {method} exceeds the frame limit"),
            },
        }
    }
}

#[rutis::service]
impl CallChannel {
    /// Sends one notification to the calling row's connection after `request.callId`'s reply.
    pub fn notify(&self, caller: &Ctx, request: NotifyRequest) -> Result<(), CallChannelError> {
        self.callers
            .notify(
                caller.instance(),
                &request.connection_id,
                &request.call_id,
                &request.method,
                request.params,
            )
            .map_err(|error| {
                CallChannelError::from_notify(&request.method, &request.connection_id, error)
            })
    }

    pub async fn closed(
        &self,
        caller: &Ctx,
        request: ClosedRequest,
    ) -> Result<(), CallChannelError> {
        self.callers
            .closed(caller.instance(), &request.connection_id)
            .ok_or_else(|| CallChannelError::gone(&request.connection_id))?
            .await;
        Ok(())
    }
}

pub(crate) struct CallChannelPlugin;
impl DynPlugin for CallChannelPlugin {
    fn name(&self) -> &str {
        "CallChannel"
    }
    fn injects(&self) -> Vec<TypeKey> {
        Vec::new()
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let callers = Arc::new(Callers::default());
            ctx.provide_as::<CallChannel>(Arc::new(CallChannel::new(callers.clone())))?;
            ctx.provide_as::<Callers>(callers)?;
            Ok(Effect::Done)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc;

    fn admitted(
        closed: &CancellationToken,
        close: &CloseRecorder,
    ) -> (Sender, Frame, mpsc::UnboundedReceiver<Frame>) {
        let (sender, outbound) = Sender::new(closed.clone(), close.clone());
        let frame = sender
            .hold(Outbound::message(
                "probe".to_owned(),
                serde_json::Map::new(),
            ))
            .expect("an admitted frame");
        (sender, frame, outbound)
    }

    #[test]
    fn unmarked_environment_entries_keep_the_legacy_fingerprint_text() {
        let legacy: Create = serde_json::from_value(serde_json::json!({
            "cwd": "/work",
            "envs": [{"target": "box", "cwd": "/work"}]
        }))
        .expect("create params parse");
        let legacy_fingerprint =
            create_launch_fingerprint(&legacy, 4).expect("fingerprint serializes");
        assert!(
            !legacy_fingerprint.contains("onDemand"),
            "an unmarked request must keep the pre-upgrade fingerprint: {legacy_fingerprint}"
        );

        let marked: Create = serde_json::from_value(serde_json::json!({
            "cwd": "/work",
            "envs": [{"target": "box", "cwd": "/work", "onDemand": true}]
        }))
        .expect("create params parse");
        let marked_fingerprint =
            create_launch_fingerprint(&marked, 4).expect("fingerprint serializes");
        assert!(
            marked_fingerprint.contains("\"onDemand\":true"),
            "a marked request must take part in the fingerprint: {marked_fingerprint}"
        );
    }

    #[tokio::test]
    async fn a_writer_failure_records_the_error_kind_once() {
        let closed = CancellationToken::new();
        let close = CloseRecorder::default();
        let (sender, frame, outbound) = admitted(&closed, &close);
        sender.push(frame);
        let writer = Connection::write_loop(
            closed.clone(),
            Duration::from_secs(1),
            close.clone(),
            outbound,
            Writer::Failing(io::ErrorKind::BrokenPipe),
        )
        .await;
        assert!(writer.is_none());
        assert!(closed.is_cancelled());
        assert_eq!(
            close.take(),
            Some(CloseReason::WriteError {
                kind: io::ErrorKind::BrokenPipe,
            })
        );
    }

    #[tokio::test]
    async fn a_stalled_writer_records_the_timeout_once() {
        let closed = CancellationToken::new();
        let close = CloseRecorder::default();
        let (sender, frame, outbound) = admitted(&closed, &close);
        sender.push(frame);
        let writer = Connection::write_loop(
            closed.clone(),
            Duration::from_millis(10),
            close.clone(),
            outbound,
            Writer::Stalled,
        )
        .await;
        assert!(writer.is_none());
        assert!(closed.is_cancelled());
        assert_eq!(close.take(), Some(CloseReason::WriteTimeout));
    }
}
