use super::{DIAGNOSTIC_BYTES, McpServerError, Result};
use crate::environment::EnvironmentAvailabilityChanged;
use crate::mcp::config::McpStdioTarget;
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use bytes::BytesMut;
use dim_agent_capabilities::environment::{
    MountTarget, RemoteEnvError, RemotePlatformClient, SERVICE_HOST_PLATFORM, resolve_remote_path,
};
use dim_agent_capabilities::host_platform::{
    HostPlatform, HostPlatformError, ReadOutputReply, ReadOutputRequest, ShellWrite, SpawnConfine,
    SpawnRequest, SpawnStdin, StderrSink, StderrTailReply, StderrTailRequest, StdoutSink,
    TaskFailure, TaskRequest, WaitReply, WaitRequest, WaitStatus,
};
use rmcp::{
    RoleClient,
    service::{RxJsonRpcMessage, TxJsonRpcMessage},
    transport::{Transport, async_rw::JsonRpcMessageCodec},
};
use rutis::host::CtxHost;
use rutis::host::diagnostics::{ServiceChange, ServiceChanged};
use rutis::{Ctx, Disposer};
use rutis_bridge::session::{HostDispatch, host_key};
use std::{
    collections::{BTreeMap, VecDeque},
    pin::Pin,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::Mutex;
use tokio_util::{
    codec::{Decoder, Encoder},
    sync::CancellationToken,
};

const LOCAL_CLOSE_GRACE: Duration = Duration::from_secs(3);
const LOCAL_DROP_GRACE: Duration = Duration::from_secs(1);
const LOCAL_FORCED_TEARDOWN: Duration = Duration::from_secs(5);
const REMOTE_GRACEFUL_TEARDOWN: Duration = Duration::from_millis(1_500);
const REMOTE_DROP_GRACEFUL_TEARDOWN: Duration = Duration::from_secs(1);
const REMOTE_FORCED_TEARDOWN: Duration = Duration::from_millis(3_500);
const REMOTE_DIAGNOSTIC_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct StderrTail {
    lines: VecDeque<String>,
    bytes: usize,
}
const TAIL_LINES: usize = 20;
impl StderrTail {
    fn push(&mut self, line: &[u8]) {
        let line = String::from_utf8_lossy(line);
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            return;
        }
        let mut line = line.to_owned();
        if line.len() >= DIAGNOSTIC_BYTES {
            let mut cut = line.len() - (DIAGNOSTIC_BYTES - 1);
            while !line.is_char_boundary(cut) {
                cut += 1;
            }
            line.drain(..cut);
        }
        self.bytes += line.len() + 1;
        self.lines.push_back(line);
        while self.lines.len() > TAIL_LINES || self.bytes > DIAGNOSTIC_BYTES {
            let Some(front) = self.lines.pop_front() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(front.len() + 1);
        }
    }

    fn render(&self) -> String {
        self.lines.iter().cloned().collect::<Vec<_>>().join("\n")
    }
}

async fn read_stderr(bytes: &[u8], tail: &Mutex<StderrTail>) {
    let start = bytes.len().saturating_sub(DIAGNOSTIC_BYTES * 4);
    let mut tail = tail.lock().await;
    for line in bytes[start..].split(|byte| *byte == b'\n') {
        tail.push(line);
    }
}

#[derive(Clone)]
pub(super) enum StdioPlatform {
    Local {
        platform: Arc<HostPlatform>,
        default_cwd: Option<String>,
    },
    Remote {
        target: MountTarget,
        client: RemotePlatformClient,
        dispatch: Arc<dyn HostDispatch>,
        default_cwd: Option<String>,
        root: Ctx,
    },
}

pub(super) struct TargetGuard {
    pub(super) ctx: Ctx,
    pub(super) policy: super::McpStdioPolicy,
    pub(super) environments: Option<super::SessionEnvLookup>,
    pub(super) configured: Option<McpStdioTarget>,
    pub(super) expected: super::ResolvedStdioTarget,
}

impl TargetGuard {
    fn verify(&self) -> Result<()> {
        let current = super::resolve_stdio_target(
            &self.ctx,
            self.policy,
            self.environments.as_ref(),
            self.configured.as_ref(),
        )?;
        if current != self.expected {
            return Err(McpServerError::TargetOffline {
                target: self.expected.target.as_str().to_owned(),
            });
        }
        Ok(())
    }
}

async fn dispose_subscriptions(subscriptions: &mut Vec<Disposer>) {
    for subscription in subscriptions.drain(..) {
        let _ = subscription.dispose().await;
    }
}

enum PlatformCallError {
    Disconnected(String),
    Cancelled,
    Other(String),
}

impl From<HostPlatformError> for PlatformCallError {
    fn from(error: HostPlatformError) -> Self {
        match error {
            HostPlatformError::Cancelled => Self::Cancelled,
            other => Self::Other(other.to_string()),
        }
    }
}

impl StdioPlatform {
    fn remote_error(target: &MountTarget, error: RemoteEnvError) -> PlatformCallError {
        if matches!(error, RemoteEnvError::Cancelled) {
            return PlatformCallError::Cancelled;
        }
        if error.is_disconnected() {
            return PlatformCallError::Disconnected(target.as_str().to_owned());
        }
        PlatformCallError::Other(error.to_string())
    }

    async fn spawn(
        &self,
        request: SpawnRequest,
        cancel: &CancellationToken,
    ) -> std::result::Result<(), PlatformCallError> {
        match self {
            Self::Local { platform, .. } => platform
                .spawn(request, cancelled_fn(cancel))
                .await
                .map(|_| ())
                .map_err(PlatformCallError::from),
            Self::Remote { target, client, .. } => client
                .spawn_cancellable(&request, Some(cancel.clone()))
                .await
                .map(|_| ())
                .map_err(|error| Self::remote_error(target, error)),
        }
    }

    async fn write(&self, request: ShellWrite) -> std::result::Result<(), PlatformCallError> {
        match self {
            Self::Local { platform, .. } => platform
                .write(request)
                .await
                .map_err(PlatformCallError::from),
            Self::Remote { target, client, .. } => client
                .write(&request)
                .await
                .map_err(|error| Self::remote_error(target, error)),
        }
    }

    async fn read_output(
        &self,
        request: ReadOutputRequest,
        stopping: &CancellationToken,
    ) -> std::result::Result<ReadOutputReply, PlatformCallError> {
        match self {
            Self::Local { platform, .. } => platform
                .read_output(request, cancelled_fn(stopping))
                .await
                .map_err(PlatformCallError::from),
            Self::Remote { target, client, .. } => client
                .read_output(&request, Some(stopping.clone()))
                .await
                .map_err(|error| Self::remote_error(target, error)),
        }
    }

    async fn wait(
        &self,
        request: WaitRequest,
    ) -> std::result::Result<WaitReply, PlatformCallError> {
        match self {
            Self::Local { platform, .. } => platform
                .wait(request, never_cancelled())
                .await
                .map_err(PlatformCallError::from),
            Self::Remote { target, client, .. } => client
                .wait(&request, None)
                .await
                .map_err(|error| Self::remote_error(target, error)),
        }
    }

    async fn close_stdin(&self, task_id: String) -> std::result::Result<(), PlatformCallError> {
        match self {
            Self::Local { platform, .. } => platform
                .close_stdin(TaskRequest { task_id })
                .await
                .map_err(PlatformCallError::from),
            Self::Remote { target, client, .. } => client
                .close_stdin(task_id)
                .await
                .map_err(|error| Self::remote_error(target, error)),
        }
    }

    async fn kill(&self, task_id: String) -> std::result::Result<(), PlatformCallError> {
        match self {
            Self::Local { platform, .. } => platform
                .kill(TaskRequest { task_id })
                .await
                .map_err(PlatformCallError::from),
            Self::Remote { target, client, .. } => client
                .kill(task_id)
                .await
                .map_err(|error| Self::remote_error(target, error)),
        }
    }

    async fn settle(&self, task_id: String) -> std::result::Result<(), PlatformCallError> {
        match self {
            Self::Local { platform, .. } => platform
                .settle(TaskRequest { task_id })
                .await
                .map_err(PlatformCallError::from),
            Self::Remote { target, client, .. } => client
                .settle(task_id)
                .await
                .map_err(|error| Self::remote_error(target, error)),
        }
    }

    async fn stderr_tail(
        &self,
        request: StderrTailRequest,
    ) -> std::result::Result<StderrTailReply, PlatformCallError> {
        match self {
            Self::Local { platform, .. } => platform
                .stderr_tail(request)
                .await
                .map_err(PlatformCallError::from),
            Self::Remote { target, client, .. } => client
                .stderr_tail(&request)
                .await
                .map_err(|error| Self::remote_error(target, error)),
        }
    }
}

fn is_remote_absolute(path: &str) -> bool {
    let bytes = path.as_bytes();
    path.starts_with('/')
        || path.starts_with("\\\\")
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/'))
}

async fn resolve_remote_cwd(
    configured: Option<&str>,
    default_cwd: Option<&str>,
    target: &MountTarget,
    client: &RemotePlatformClient,
    cancel: &CancellationToken,
    target_lost: &CancellationToken,
    deadline: tokio::time::Instant,
) -> Result<String> {
    if let Some(cwd) = configured {
        if !crate::mcp::config::unresolved(cwd).is_empty() {
            return Err(McpServerError::Configuration(
                "remote stdio cwd does not support ${VAR} expansion; use ~ or a literal path",
            ));
        }
        if is_remote_absolute(cwd) {
            return Ok(cwd.to_owned());
        }
    }
    let needs_home = configured.is_some_and(|cwd| cwd == "~" || cwd.starts_with("~/"))
        || default_cwd.is_none_or(|cwd| cwd.trim().is_empty());
    let home = if needs_home {
        let info = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(McpServerError::Cancelled),
            _ = target_lost.cancelled() => {
                return Err(McpServerError::TargetOffline {
                    target: target.as_str().to_owned(),
                });
            }
            _ = tokio::time::sleep_until(deadline) => {
                return Err(McpServerError::Timeout {
                    millis: super::CONNECT_TIMEOUT.as_millis() as u64,
                    origin: "the connection deadline",
                });
            }
            result = client.info() => result.map_err(|error| {
                if error.is_disconnected() {
                    McpServerError::TargetOffline {
                        target: target.as_str().to_owned(),
                    }
                } else {
                    McpServerError::StartFailed(error.to_string())
                }
            })?,
        };
        info.home
    } else {
        String::new()
    };
    let base = default_cwd
        .map(str::trim)
        .filter(|cwd| !cwd.is_empty())
        .map(str::to_owned)
        .or_else(|| (!home.trim().is_empty()).then(|| home.clone()))
        .unwrap_or_else(|| "/".to_owned());
    match configured {
        None => Ok(base),
        Some(rel) => {
            if base.len() >= 3
                && base.as_bytes()[0].is_ascii_alphabetic()
                && base.as_bytes()[1] == b':'
            {
                Ok(format!(
                    "{}\\{}",
                    base.trim_end_matches(['\\', '/']),
                    rel.trim_start_matches(['\\', '/'])
                ))
            } else {
                let effective_home = if home.trim().is_empty() {
                    base.as_str()
                } else {
                    home.as_str()
                };
                resolve_remote_path(&base, effective_home, rel).map_err(McpServerError::StartFailed)
            }
        }
    }
}

enum TeardownOutcome {
    Confirmed,
    Disconnected,
    Unconfirmed(&'static str),
}

fn wait_confirms_exit(reply: &WaitReply) -> std::result::Result<(), &'static str> {
    if matches!(
        reply.failure,
        Some(TaskFailure::TerminateFailed { .. } | TaskFailure::UnknownExit)
    ) {
        return Err("termination failed");
    }
    if reply.status == WaitStatus::Running {
        return Err("child is still running");
    }
    Ok(())
}

async fn close_stdio_task(
    platform: &StdioPlatform,
    task_id: &str,
    graceful_budget: Duration,
    forced_budget: Duration,
) -> Result<()> {
    let grace_deadline = tokio::time::Instant::now() + graceful_budget;
    let graceful = tokio::time::timeout_at(grace_deadline, async {
        match platform.close_stdin(task_id.to_owned()).await {
            Ok(()) => {}
            Err(PlatformCallError::Disconnected(_)) => return TeardownOutcome::Disconnected,
            Err(_) => return TeardownOutcome::Unconfirmed("closeStdin failed"),
        }
        let wait_ms = grace_deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .as_millis()
            .clamp(1, u64::MAX as u128) as u64;
        match platform
            .wait(WaitRequest {
                task_id: task_id.to_owned(),
                timeout_ms: Some(wait_ms),
            })
            .await
        {
            Ok(reply) => match wait_confirms_exit(&reply) {
                Ok(()) => TeardownOutcome::Confirmed,
                Err(reason) => TeardownOutcome::Unconfirmed(reason),
            },
            Err(PlatformCallError::Disconnected(_)) => TeardownOutcome::Disconnected,
            Err(_) => TeardownOutcome::Unconfirmed("graceful wait failed"),
        }
    })
    .await
    .unwrap_or(TeardownOutcome::Unconfirmed("graceful teardown timed out"));

    match graceful {
        TeardownOutcome::Disconnected => return Ok(()),
        TeardownOutcome::Confirmed => {
            let _ = tokio::time::timeout(forced_budget, platform.settle(task_id.to_owned())).await;
            return Ok(());
        }
        TeardownOutcome::Unconfirmed(_) => {}
    }

    let forced_deadline = tokio::time::Instant::now() + forced_budget;
    let forced = tokio::time::timeout_at(forced_deadline, async {
        let kill_result = platform.kill(task_id.to_owned()).await;
        if matches!(kill_result, Err(PlatformCallError::Disconnected(_))) {
            return TeardownOutcome::Disconnected;
        }
        let wait_ms = forced_deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .as_millis()
            .clamp(1, 2_000) as u64;
        match platform
            .wait(WaitRequest {
                task_id: task_id.to_owned(),
                timeout_ms: Some(wait_ms),
            })
            .await
        {
            Ok(reply) if kill_result.is_err() && reply.status == WaitStatus::Failed => {
                TeardownOutcome::Unconfirmed("kill failed and task ended in failed state")
            }
            Ok(reply) => match wait_confirms_exit(&reply) {
                Ok(()) => TeardownOutcome::Confirmed,
                Err(reason) => TeardownOutcome::Unconfirmed(reason),
            },
            Err(PlatformCallError::Disconnected(_)) => TeardownOutcome::Disconnected,
            Err(_) => {
                if kill_result.is_ok() {
                    TeardownOutcome::Unconfirmed("post-kill wait failed")
                } else {
                    TeardownOutcome::Unconfirmed("kill and wait failed")
                }
            }
        }
    })
    .await
    .unwrap_or(TeardownOutcome::Unconfirmed("forced termination timed out"));

    match forced {
        TeardownOutcome::Disconnected => Ok(()),
        TeardownOutcome::Confirmed => {
            let remaining = forced_deadline.saturating_duration_since(tokio::time::Instant::now());
            if !remaining.is_zero() {
                let _ = tokio::time::timeout(remaining, platform.settle(task_id.to_owned())).await;
            }
            Ok(())
        }
        TeardownOutcome::Unconfirmed(reason) => {
            tracing::warn!(
                task_id,
                reason,
                "MCP stdio child termination was not confirmed"
            );
            Err(McpServerError::Cleanup)
        }
    }
}

#[derive(Clone)]
pub(super) struct Config {
    command: String,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    cwd: Option<String>,
    target: Option<McpStdioTarget>,
}
impl Config {
    pub fn new(
        command: &str,
        args: &[String],
        env: &BTreeMap<String, String>,
        cwd: &Option<String>,
        target: &Option<McpStdioTarget>,
    ) -> Result<Self> {
        if command.trim().is_empty()
            || command.contains('\0')
            || args.iter().any(|s| s.contains('\0'))
            || env
                .iter()
                .any(|(k, v)| k.is_empty() || k.contains(['=', '\0']) || v.contains('\0'))
            || cwd
                .as_ref()
                .is_some_and(|s| s.is_empty() || s.contains('\0'))
        {
            return Err(McpServerError::Configuration(
                "invalid process configuration",
            ));
        }
        Ok(Self {
            command: command.into(),
            args: args.to_vec(),
            env: env.clone(),
            cwd: cwd.clone(),
            target: target.clone(),
        })
    }

    pub fn target(&self) -> Option<&McpStdioTarget> {
        self.target.as_ref()
    }

    pub async fn spawn(
        &self,
        failure: Arc<StdMutex<Option<String>>>,
        platform: StdioPlatform,
        target_guard: TargetGuard,
        cancel: &CancellationToken,
        deadline: tokio::time::Instant,
    ) -> Result<StdioTransport> {
        let stopping = CancellationToken::new();
        let target_disconnected = Arc::new(AtomicBool::new(false));
        let mut disconnect = Vec::new();
        if let StdioPlatform::Remote {
            target,
            dispatch,
            root,
            ..
        } = &platform
        {
            let service_key = host_key(&target.service_name(SERVICE_HOST_PLATFORM));
            let erased = service_key.erase();
            let stop_on_disconnect = stopping.clone();
            let disconnected_flag = target_disconnected.clone();
            let expected_dispatch = Arc::downgrade(dispatch);
            let check_root = root.clone();
            let check_key = service_key.clone();
            if let Ok(subscription) =
                root.on::<ServiceChanged>(move |event: Arc<ServiceChanged>, _| {
                    if event.scope.is_none() && event.key == erased {
                        let lost = match event.change {
                            ServiceChange::Removed => true,
                            _ => check_root
                                .get_at::<dyn HostDispatch>(&check_key)
                                .is_none_or(|current| {
                                    expected_dispatch
                                        .upgrade()
                                        .is_none_or(|expected| !Arc::ptr_eq(&current, &expected))
                                }),
                        };
                        if lost {
                            disconnected_flag.store(true, Ordering::SeqCst);
                            stop_on_disconnect.cancel();
                        }
                    }
                    async { Ok(None) }
                })
            {
                disconnect.push(subscription);
            }
            let watched_target = target.clone();
            let stop_on_offline = stopping.clone();
            let offline_flag = target_disconnected.clone();
            if let Ok(subscription) = root.on::<EnvironmentAvailabilityChanged>(
                move |event: Arc<EnvironmentAvailabilityChanged>, _| {
                    if event.target == watched_target
                        && (!event.online
                            || !event
                                .services
                                .iter()
                                .any(|service| service == SERVICE_HOST_PLATFORM))
                    {
                        offline_flag.store(true, Ordering::SeqCst);
                        stop_on_offline.cancel();
                    }
                    async { Ok(None) }
                },
            ) {
                disconnect.push(subscription);
            }
            if let Err(error) = target_guard.verify() {
                dispose_subscriptions(&mut disconnect).await;
                return Err(error);
            }
        }
        let cwd = match &platform {
            StdioPlatform::Local { default_cwd, .. } => {
                let base = match default_cwd
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Some(base) => std::path::PathBuf::from(base),
                    None => std::env::current_dir()
                        .map_err(|error| McpServerError::StartFailed(error.to_string()))?,
                };
                let path = match &self.cwd {
                    Some(cwd) => {
                        let path = std::path::PathBuf::from(cwd);
                        if path.is_absolute() {
                            path
                        } else {
                            base.join(path)
                        }
                    }
                    None => base,
                };
                path.to_string_lossy().into_owned()
            }
            StdioPlatform::Remote {
                target,
                client,
                default_cwd,
                ..
            } => {
                match resolve_remote_cwd(
                    self.cwd.as_deref(),
                    default_cwd.as_deref(),
                    target,
                    client,
                    cancel,
                    &stopping,
                    deadline,
                )
                .await
                {
                    Ok(cwd) => cwd,
                    Err(error) => {
                        dispose_subscriptions(&mut disconnect).await;
                        return Err(error);
                    }
                }
            }
        };
        if target_disconnected.load(Ordering::SeqCst) {
            dispose_subscriptions(&mut disconnect).await;
            return Err(match &platform {
                StdioPlatform::Remote { target, .. } => McpServerError::TargetOffline {
                    target: target.as_str().to_owned(),
                },
                StdioPlatform::Local { .. } => McpServerError::Closed,
            });
        }
        if let Err(error) = target_guard.verify() {
            dispose_subscriptions(&mut disconnect).await;
            return Err(error);
        }
        let task_id = format!("mcp-{}", uuid::Uuid::new_v4());
        let request = SpawnRequest {
            task_id: task_id.clone(),
            command: String::new(),
            program: Some(self.command.clone()),
            args: self.args.clone(),
            cwd: cwd.clone(),
            workspace: cwd.clone(),
            roots: Vec::new(),
            grants: Vec::new(),
            output_dir: cwd,
            timeout_ms: None,
            confine: SpawnConfine::None,
            stdin: SpawnStdin::Pipe,
            stdout: StdoutSink::Pipe,
            stderr: StderrSink::Tail { bytes: 64 * 1024 },
            env: self
                .env
                .iter()
                .map(|(key, value)| (key.clone(), Some(value.clone())))
                .collect(),
            remove_env_prefixes: Vec::new(),
            temp_scope: None,
        };
        let spawn_cancel = cancel.child_token();
        let spawn_result = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                spawn_cancel.cancel();
                Err(McpServerError::Cancelled)
            }
            _ = stopping.cancelled() => {
                spawn_cancel.cancel();
                match &platform {
                    StdioPlatform::Remote { target, .. } => Err(McpServerError::TargetOffline {
                        target: target.as_str().to_owned(),
                    }),
                    StdioPlatform::Local { .. } => Err(McpServerError::Cancelled),
                }
            }
            _ = tokio::time::sleep_until(deadline) => {
                spawn_cancel.cancel();
                Err(McpServerError::Timeout {
                    millis: super::CONNECT_TIMEOUT.as_millis() as u64,
                    origin: "the connection deadline",
                })
            }
            result = platform.spawn(request, &spawn_cancel) => result.map_err(|error| match error {
                PlatformCallError::Cancelled => McpServerError::Cancelled,
                PlatformCallError::Disconnected(target) => McpServerError::TargetOffline { target },
                PlatformCallError::Other(message) => McpServerError::StartFailed(message),
            }),
        };
        if let Err(error) = spawn_result {
            dispose_subscriptions(&mut disconnect).await;
            if matches!(
                error,
                McpServerError::Cancelled
                    | McpServerError::Timeout { .. }
                    | McpServerError::TargetOffline { .. }
            ) && matches!(platform, StdioPlatform::Remote { .. })
            {
                let cleanup_platform = platform.clone();
                let cleanup_task = task_id.clone();
                tokio::spawn(async move {
                    let _ = close_stdio_task(
                        &cleanup_platform,
                        &cleanup_task,
                        REMOTE_DROP_GRACEFUL_TEARDOWN,
                        REMOTE_FORCED_TEARDOWN,
                    )
                    .await;
                });
            }
            return Err(error);
        }
        if let StdioPlatform::Remote { target, .. } = &platform
            && (target_disconnected.load(Ordering::SeqCst) || target_guard.verify().is_err())
        {
            dispose_subscriptions(&mut disconnect).await;
            let _ = close_stdio_task(
                &platform,
                &task_id,
                REMOTE_DROP_GRACEFUL_TEARDOWN,
                REMOTE_FORCED_TEARDOWN,
            )
            .await;
            return Err(McpServerError::TargetOffline {
                target: target.as_str().to_owned(),
            });
        }
        Ok(StdioTransport {
            platform,
            task_id,
            buffer: BytesMut::new(),
            decoder: JsonRpcMessageCodec::new_with_max_length(4 * 1024 * 1024),
            pending_read: None,
            stopping,
            target_disconnected,
            closed: false,
            failure,
            tail: Arc::new(Mutex::new(StderrTail::default())),
            disconnect,
        })
    }
}

type PendingRead =
    Pin<Box<dyn Future<Output = std::result::Result<ReadOutputReply, PlatformCallError>> + Send>>;

pub(super) struct StdioTransport {
    platform: StdioPlatform,
    task_id: String,
    buffer: BytesMut,
    decoder: JsonRpcMessageCodec<RxJsonRpcMessage<RoleClient>>,
    pending_read: Option<PendingRead>,
    stopping: CancellationToken,
    target_disconnected: Arc<AtomicBool>,
    closed: bool,
    failure: Arc<StdMutex<Option<String>>>,
    tail: Arc<Mutex<StderrTail>>,
    disconnect: Vec<Disposer>,
}

fn cancelled_fn(token: &CancellationToken) -> dim_agent_capabilities::host::CancelledFn {
    let token = token.clone();
    Arc::new(move || {
        let token = token.clone();
        Box::pin(async move {
            token.cancelled().await;
            Ok(())
        })
    })
}

fn never_cancelled() -> dim_agent_capabilities::host::CancelledFn {
    let token = CancellationToken::new();
    Arc::new(move || {
        let token = token.clone();
        Box::pin(async move {
            token.cancelled().await;
            Ok(())
        })
    })
}

impl StdioTransport {
    fn stop_outcome(&self) -> Option<RxJsonRpcMessage<RoleClient>> {
        if self.target_disconnected.load(Ordering::SeqCst)
            && let StdioPlatform::Remote { target, .. } = &self.platform
        {
            *self.failure.lock().unwrap() =
                Some(format!("MCP execution target `{target}` disconnected"));
        }
        None
    }

    fn wait_request(&self) -> WaitRequest {
        WaitRequest {
            task_id: self.task_id.clone(),
            timeout_ms: Some(500),
        }
    }

    async fn closed(&mut self) -> Option<RxJsonRpcMessage<RoleClient>> {
        let platform = self.platform.clone();
        let task_id = self.task_id.clone();
        let wait_request = self.wait_request();
        let tail_cell = self.tail.clone();
        let diag = async move {
            let status = match platform.wait(wait_request).await {
                Ok(reply) => match reply.status {
                    WaitStatus::Running => {
                        "MCP server output closed while it is still running".to_owned()
                    }
                    WaitStatus::Exited => format!(
                        "MCP server exited (exit status: {})",
                        reply
                            .exit_code
                            .map_or_else(|| "unavailable".to_owned(), |code| code.to_string())
                    ),
                    WaitStatus::Signaled => format!(
                        "MCP server exited ({})",
                        reply.signal.as_deref().unwrap_or("a signal")
                    ),
                    WaitStatus::TimedOut => "MCP server timed out".to_owned(),
                    WaitStatus::Cancelled => "MCP server was cancelled".to_owned(),
                    WaitStatus::Failed => "MCP server failed".to_owned(),
                },
                Err(PlatformCallError::Disconnected(target)) => {
                    return format!("MCP execution target `{target}` disconnected");
                }
                Err(PlatformCallError::Cancelled) => "MCP server was cancelled".to_owned(),
                Err(PlatformCallError::Other(error)) => {
                    format!("MCP server status unavailable: {error}")
                }
            };
            if let Ok(tail) = platform
                .stderr_tail(StderrTailRequest {
                    task_id,
                    limit: None,
                })
                .await
                && let Ok(bytes) = BASE64.decode(tail.data)
            {
                read_stderr(&bytes, &tail_cell).await;
            }
            let tail = tail_cell.lock().await.render();
            if tail.is_empty() {
                status
            } else {
                let budget = DIAGNOSTIC_BYTES.saturating_sub(status.len() + 1);
                let start = tail.ceil_char_boundary(tail.len().saturating_sub(budget));
                format!("{status}\n{}", &tail[start..])
            }
        };
        let message = match self.platform {
            StdioPlatform::Local { .. } => diag.await,
            StdioPlatform::Remote { .. } => tokio::time::timeout(REMOTE_DIAGNOSTIC_TIMEOUT, diag)
                .await
                .unwrap_or_else(|_| "MCP server status unavailable: remote timed out".to_owned()),
        };
        *self.failure.lock().unwrap() = Some(message);
        None
    }
}

impl Transport<RoleClient> for StdioTransport {
    type Error = McpServerError;
    fn send(
        &mut self,
        item: TxJsonRpcMessage<RoleClient>,
    ) -> impl Future<Output = Result<()>> + Send + 'static {
        let platform = self.platform.clone();
        let task_id = self.task_id.clone();
        let stopping = self.stopping.clone();
        async move {
            tokio::select! {
                biased;
                _ = stopping.cancelled() => Err(McpServerError::Closed),
                result = async {
                    let mut bytes = BytesMut::new();
                    JsonRpcMessageCodec::<TxJsonRpcMessage<RoleClient>>::new()
                        .encode(item, &mut bytes)
                        .map_err(|_| McpServerError::RequestFailed)?;
                    platform
                        .write(ShellWrite {
                            task_id,
                            data: BASE64.encode(&bytes),
                            command: None,
                            job: None,
                        })
                        .await
                        .map_err(|error| match error {
                            PlatformCallError::Disconnected(target) => {
                                McpServerError::TargetOffline { target }
                            }
                            PlatformCallError::Cancelled => McpServerError::Closed,
                            PlatformCallError::Other(_) => McpServerError::RequestFailed,
                        })
                } => result,
            }
        }
    }

    async fn receive(&mut self) -> Option<RxJsonRpcMessage<RoleClient>> {
        loop {
            match self.decoder.decode(&mut self.buffer) {
                Ok(Some(message)) => return Some(message),
                Ok(None) => {}
                Err(_) => return self.closed().await,
            }
            if self.stopping.is_cancelled() {
                self.pending_read = None;
                return self.stop_outcome();
            }
            if self.pending_read.is_none() {
                let platform = self.platform.clone();
                let request = ReadOutputRequest {
                    task_id: self.task_id.clone(),
                    wait_ms: Some(500),
                    limit: Some(64 * 1024),
                };
                let stopping = self.stopping.clone();
                self.pending_read = Some(Box::pin(async move {
                    platform.read_output(request, &stopping).await
                }));
            }
            let result = self
                .pending_read
                .as_mut()
                .expect("pending read initialized")
                .await;
            self.pending_read = None;
            let reply = match result {
                Ok(reply) => reply,
                Err(PlatformCallError::Cancelled) => return self.stop_outcome(),
                Err(PlatformCallError::Disconnected(target)) => {
                    *self.failure.lock().unwrap() =
                        Some(format!("MCP execution target `{target}` disconnected"));
                    return None;
                }
                Err(_) => return self.closed().await,
            };
            let bytes = BASE64.decode(reply.data).unwrap_or_default();
            if !bytes.is_empty() {
                self.buffer.extend_from_slice(&bytes);
                continue;
            }
            if reply.eof {
                return self.closed().await;
            }
        }
    }

    async fn close(&mut self) -> Result<()> {
        self.pending_read = None;
        self.stopping.cancel();
        dispose_subscriptions(&mut self.disconnect).await;
        let (grace, forced) = match self.platform {
            StdioPlatform::Local { .. } => (LOCAL_CLOSE_GRACE, LOCAL_FORCED_TEARDOWN),
            StdioPlatform::Remote { .. } => (REMOTE_GRACEFUL_TEARDOWN, REMOTE_FORCED_TEARDOWN),
        };
        let result = close_stdio_task(&self.platform, &self.task_id, grace, forced).await;
        self.closed = true;
        result
    }
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        self.pending_read = None;
        if self.closed {
            return;
        }
        self.closed = true;
        self.stopping.cancel();
        let mut disconnect = std::mem::take(&mut self.disconnect);
        let platform = self.platform.clone();
        let task_id = self.task_id.clone();
        let (grace, forced) = match platform {
            StdioPlatform::Local { .. } => (LOCAL_DROP_GRACE, LOCAL_FORCED_TEARDOWN),
            StdioPlatform::Remote { .. } => (REMOTE_DROP_GRACEFUL_TEARDOWN, REMOTE_FORCED_TEARDOWN),
        };
        tokio::spawn(async move {
            dispose_subscriptions(&mut disconnect).await;
            let _ = close_stdio_task(&platform, &task_id, grace, forced).await;
        });
    }
}
