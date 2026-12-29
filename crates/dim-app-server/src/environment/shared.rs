use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use dim_agent_capabilities::environment::{
    EnvironmentManifest, MountTarget, SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM,
};
use dim_agent_capabilities::file_storage::FileStorage;
use dim_agent_capabilities::host_platform::HostPlatform;
use dim_agent_capabilities::methods::{
    Interruption, MethodCall, MethodDecl, RpcError, params, reply,
};
use dim_agent_runtime::Names;
use rutis::Ctx;
use rutis::host::{
    BoxFuture, CtxHost, DynPlugin, Effect, ErrorKind, FiberState, FiberView, Key, TypeKey,
};
use rutis_bridge::channel::{Channel, ChannelError, Close, Closer, Receiver, Sender};
use rutis_bridge::pipe::MAX_MESSAGE;
use rutis_bridge::session::{
    Connection, Dispatch, Endpoint, Error as SessionError, HostDispatch, Reply,
    Value as SessionValue, call_service, host_key,
};
use rutis_bridge::{PeerId, Session as BridgeSession};
use serde::{Deserialize, Serialize};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::sync::{Mutex, watch};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use uuid::Uuid;

use crate::agents::{AgentIndex, Sessions};
use crate::collaboration::remote::PeerMemberPlugin;
use crate::collaboration::{CollaborationDirectory, SERVICE_COLLABORATION_MEMBER};
use crate::environment::{ExecutionEnvironments, ExposedEnvironmentPlugin};
use crate::methods::ManagementMethods;
use crate::protocol::Empty;

const EXPOSURE_FILE_NAME: &str = "environment-exposure.json";
const SHARING_PEERS_TIMEOUT: Duration = Duration::from_secs(8);
const SHARING_REVOKE_TIMEOUT: Duration = Duration::from_secs(12);
const SHARING_TUNNEL_TIMEOUT: Duration = Duration::from_secs(25);
const BRIDGE_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const BRIDGE_MOUNT_TIMEOUT: Duration = Duration::from_secs(10);
const FRAME_CHANNEL_CAPACITY: usize = 32;
const MAX_PREAMBLE_BYTES: usize = 64 * 1024;
const MAX_HELPER_STDERR_BYTES: usize = 4096;

pub fn env_bridge_endpoint(endpoint: &Path) -> PathBuf {
    endpoint.with_extension("env")
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExposureConfigFile {
    enabled: bool,
    target: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExposureStatusReply {
    pub available: bool,
    pub enabled: bool,
    pub target: String,
    pub active_connections: usize,
    pub roots: Vec<String>,
    pub cli_override: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExposureSetParams {
    enabled: bool,
    #[serde(default)]
    target: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairedPeerEntry {
    pub id: String,
    pub name: String,
    pub transport: String,
    #[serde(default)]
    pub legacy: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub revoking: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paired_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_connected_at: Option<String>,
    pub connected: bool,
    pub active_connections: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExposurePeersReply {
    pub available: bool,
    pub peers: Vec<PairedPeerEntry>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExposureRevokeParams {
    id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExposureRevokeReply {
    pub revoked: bool,
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub legacy: bool,
    pub peers: Vec<PairedPeerEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedPeerRoute {
    #[serde(rename = "type")]
    pub kind: String,
    pub endpoint: String,
    pub address: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedPeerEntry {
    pub name: String,
    pub label: String,
    pub identity: String,
    pub verified: bool,
    pub routes: Vec<SharedPeerRoute>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MountedSharedEnvEntry {
    pub target: String,
    pub address: String,
    pub identity: String,
    pub name: String,
    pub remote_target: String,
    pub link_type: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedPeersReply {
    pub available: bool,
    pub peers: Vec<SharedPeerEntry>,
    pub mounted: Vec<MountedSharedEnvEntry>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SharedConnectParams {
    address: String,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    identity: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SharedDisconnectParams {
    target: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedDisconnectReply {
    pub disconnected: bool,
    pub target: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HelperKnownRoute {
    #[serde(rename = "type")]
    kind: String,
    endpoint: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HelperKnownDevice {
    name: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    identity: String,
    #[serde(default)]
    verified: bool,
    #[serde(default)]
    routes: Vec<HelperKnownRoute>,
}

#[derive(Serialize)]
struct HelperTunnelRequest {
    identity: String,
    code: &'static str,
    remember: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HelperTunnelReply {
    #[serde(default)]
    pairing: Option<String>,
    #[serde(default)]
    endpoint: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    identity: Option<String>,
    #[serde(default)]
    address: Option<String>,
    #[serde(default)]
    link: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EnvBridgeHello {
    #[serde(default)]
    alias_target: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EnvBridgeReady {
    remote_target: String,
    mount_target: String,
    manifest: EnvironmentManifest,
}

async fn read_bounded_json_line<R>(reader: &mut R) -> Result<Option<String>, String>
where
    R: AsyncBufRead + Unpin,
{
    let mut bytes = Vec::new();
    loop {
        let available = reader
            .fill_buf()
            .await
            .map_err(|error| format!("failed reading line: {error}"))?;
        if available.is_empty() {
            if bytes.is_empty() {
                return Ok(None);
            }
            return Err("stream closed before newline".into());
        }
        if let Some(newline) = available.iter().position(|byte| *byte == b'\n') {
            if bytes.len() + newline > MAX_PREAMBLE_BYTES {
                return Err("line exceeds size limit".into());
            }
            bytes.extend_from_slice(&available[..newline]);
            reader.consume(newline + 1);
            break;
        }
        if bytes.len() + available.len() > MAX_PREAMBLE_BYTES {
            return Err("line exceeds size limit".into());
        }
        bytes.extend_from_slice(available);
        let consumed = available.len();
        reader.consume(consumed);
    }
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|error| format!("line is not UTF-8: {error}"))
}

fn spawn_stderr_drain(
    stderr: Option<tokio::process::ChildStderr>,
) -> tokio::task::JoinHandle<String> {
    tokio::spawn(async move {
        let Some(mut pipe) = stderr else {
            return String::new();
        };
        let mut captured = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            match pipe.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if captured.len() < MAX_HELPER_STDERR_BYTES {
                        let remaining = MAX_HELPER_STDERR_BYTES - captured.len();
                        captured.extend_from_slice(&buf[..n.min(remaining)]);
                    }
                }
            }
        }
        String::from_utf8_lossy(&captured).trim().to_owned()
    })
}

struct DuplexCloser {
    cancel: CancellationToken,
}

impl Closer for DuplexCloser {
    fn close(&self, _: Close) {
        self.cancel.cancel();
    }
}

struct DuplexSender {
    tx: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    cancel: CancellationToken,
}

impl Sender for DuplexSender {
    fn send(&mut self, message: &[u8]) -> Result<(), ChannelError> {
        if self.cancel.is_cancelled() {
            return Err(ChannelError::Closed {
                reason: "channel closed".into(),
            });
        }
        if message.len() > MAX_MESSAGE {
            return Err(ChannelError::Closed {
                reason: "message exceeds bridge limit".into(),
            });
        }
        self.tx
            .send(message.to_vec())
            .map_err(|_| ChannelError::Closed {
                reason: "channel closed".into(),
            })
    }

    fn max_message(&self) -> Option<usize> {
        Some(MAX_MESSAGE)
    }
}

struct DuplexReceiver {
    rx: tokio::sync::mpsc::Receiver<Result<Option<Vec<u8>>, ChannelError>>,
}

impl Receiver for DuplexReceiver {
    fn recv(&mut self) -> Result<Option<Vec<u8>>, ChannelError> {
        match self.rx.blocking_recv() {
            Some(item) => item,
            None => Ok(None),
        }
    }
}

fn duplex_channel_parts<R, W>(mut reader: R, mut writer: W) -> Channel
where
    R: AsyncRead + Send + Unpin + 'static,
    W: AsyncWrite + Send + Unpin + 'static,
{
    let cancel = CancellationToken::new();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let (in_tx, in_rx) =
        tokio::sync::mpsc::channel::<Result<Option<Vec<u8>>, ChannelError>>(FRAME_CHANNEL_CAPACITY);

    let write_cancel = cancel.clone();
    tokio::spawn(async move {
        loop {
            let payload = tokio::select! {
                _ = write_cancel.cancelled() => break,
                next = out_rx.recv() => match next {
                    Some(bytes) => bytes,
                    None => break,
                },
            };
            let len = match u32::try_from(payload.len()) {
                Ok(len) => len,
                Err(_) => break,
            };
            if writer.write_all(&len.to_be_bytes()).await.is_err()
                || writer.write_all(&payload).await.is_err()
                || writer.flush().await.is_err()
            {
                break;
            }
        }
        let _ = writer.shutdown().await;
        write_cancel.cancel();
    });

    let read_cancel = cancel.clone();
    tokio::spawn(async move {
        let mut header = [0u8; 4];
        loop {
            let read_res = tokio::select! {
                _ = read_cancel.cancelled() => break,
                res = reader.read_exact(&mut header) => res,
            };
            match read_res {
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
                    let _ = in_tx.send(Ok(None)).await;
                    break;
                }
                Err(error) => {
                    let _ = in_tx
                        .send(Err(ChannelError::Closed {
                            reason: error.to_string(),
                        }))
                        .await;
                    break;
                }
            }
            let len = u32::from_be_bytes(header) as usize;
            if len > MAX_MESSAGE {
                let _ = in_tx
                    .send(Err(ChannelError::Closed {
                        reason: format!("bridge frame exceeds {MAX_MESSAGE}-byte limit"),
                    }))
                    .await;
                break;
            }
            let mut payload = vec![0u8; len];
            let body_res = tokio::select! {
                _ = read_cancel.cancelled() => break,
                res = reader.read_exact(&mut payload) => res,
            };
            match body_res {
                Ok(_) => {
                    if in_tx.send(Ok(Some(payload))).await.is_err() {
                        break;
                    }
                }
                Err(error) => {
                    let _ = in_tx
                        .send(Err(ChannelError::Closed {
                            reason: error.to_string(),
                        }))
                        .await;
                    break;
                }
            }
        }
        read_cancel.cancel();
    });

    Channel {
        sender: Box::new(DuplexSender {
            tx: out_tx,
            cancel: cancel.clone(),
        }),
        receiver: Box::new(DuplexReceiver { rx: in_rx }),
        closer: Arc::new(DuplexCloser { cancel }),
    }
}

struct ExposedHostBundle {
    target: MountTarget,
    manifest: EnvironmentManifest,
    env: Arc<dyn HostDispatch>,
    env_shape: serde_json::Value,
    fs_host: Arc<dyn HostDispatch>,
    fs_shape: serde_json::Value,
    host_platform: Arc<dyn HostDispatch>,
    platform_shape: serde_json::Value,
    peer_member: Arc<dyn HostDispatch>,
    peer_member_shape: serde_json::Value,
}

#[derive(Clone, Copy, Default)]
struct HostOffersState {
    version: u64,
    services: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HostOffersMessage {
    families: Vec<String>,
    version: u64,
}

struct HostOffersDispatch {
    offers_services: watch::Sender<HostOffersState>,
}

impl Dispatch for HostOffersDispatch {
    fn invoke(&self, _: &Connection, target: &str, method: &str, args: SessionValue) -> Reply {
        if target.is_empty() && method == "link.offers" {
            let announced = args
                .list()?
                .into_iter()
                .next()
                .ok_or_else(|| SessionError::refused("link.offers needs its offers".into()))?
                .json()?;
            let parsed: HostOffersMessage = serde_json::from_value(announced)
                .map_err(|error| SessionError::refused(format!("invalid link.offers: {error}")))?;
            let has_services = parsed.families.iter().any(|family| family == "services");
            self.offers_services.send_if_modified(|current| {
                if parsed.version <= current.version {
                    return false;
                }
                current.version = parsed.version;
                current.services = has_services;
                true
            });
            return Ok(SessionValue::Undefined);
        }
        Err(SessionError::refused(format!(
            "exposed environment host refuses incoming call {target}.{method}"
        )))
    }
}

fn service_callback_record(
    service: &Arc<dyn HostDispatch>,
    shape: &serde_json::Value,
    manifest_override: Option<EnvironmentManifest>,
) -> Result<SessionValue, String> {
    let methods = shape
        .as_object()
        .ok_or_else(|| "service shape must be an object".to_owned())?;
    let mut record = BTreeMap::new();
    for method in methods.keys() {
        if method == "describe"
            && let Some(manifest) = &manifest_override
        {
            let manifest = manifest.clone();
            record.insert(
                method.clone(),
                SessionValue::callback(move |_| {
                    let value = serde_json::to_value(&manifest)
                        .map_err(|error| SessionError::Transport(error.to_string()))?;
                    Ok(SessionValue::Data(value))
                }),
            );
            continue;
        }
        let service = service.clone();
        let method_name = method.clone();
        record.insert(
            method.clone(),
            SessionValue::callback(move |args| service.invoke(&method_name, args)),
        );
    }
    Ok(SessionValue::Record(record))
}

async fn announce_exposed_service(
    connection: &Connection,
    name: &str,
    record: SessionValue,
    shape: serde_json::Value,
    plugin: &str,
) -> Result<(), String> {
    let fields = BTreeMap::from([
        (
            "name".to_owned(),
            SessionValue::Data(serde_json::Value::String(name.to_owned())),
        ),
        ("service".to_owned(), record),
        ("shape".to_owned(), SessionValue::Data(shape)),
        (
            "version".to_owned(),
            SessionValue::Data(serde_json::Value::from(1u64)),
        ),
        (
            "plugin".to_owned(),
            SessionValue::Data(serde_json::Value::String(plugin.to_owned())),
        ),
    ]);
    let pending = connection
        .invoke_settled(
            "",
            "services.announce",
            SessionValue::List(vec![SessionValue::Record(fields)]),
        )
        .map_err(|error| error.to_string())?;
    tokio::time::timeout(BRIDGE_HANDSHAKE_TIMEOUT, pending)
        .await
        .map_err(|_| format!("timed out announcing {name}"))?
        .map_err(|error| error.to_string())?;
    Ok(())
}

fn sanitize_target_slug(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.') {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches(|ch| ch == '-' || ch == '.').to_owned();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("local") {
        return None;
    }
    MountTarget::remote(&trimmed)
        .ok()
        .map(|target| target.as_str().to_owned())
}

fn default_exposure_target() -> String {
    let raw = std::env::var("HOSTNAME")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_else(|| "dim-host".to_owned());
    let first_label = raw.split('.').next().unwrap_or(&raw);
    sanitize_target_slug(first_label).unwrap_or_else(|| "dim-host".to_owned())
}

fn read_exposure_config(path: &Path) -> Result<Option<ExposureConfigFile>, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("failed reading {}: {error}", path.display())),
    };
    let parsed: ExposureConfigFile = serde_json::from_slice(&bytes)
        .map_err(|error| format!("invalid {}: {error}", path.display()))?;
    MountTarget::remote(&parsed.target)
        .map_err(|error| format!("invalid exposure target in {}: {error}", path.display()))?;
    Ok(Some(parsed))
}

fn write_exposure_config(path: &Path, config: &ExposureConfigFile) -> Result<(), String> {
    MountTarget::remote(&config.target).map_err(|error| error.to_string())?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("failed creating {}: {error}", parent.display()))?;
    }
    let payload = serde_json::to_vec_pretty(config)
        .map_err(|error| format!("failed encoding exposure config: {error}"))?;
    let temp = path.with_file_name(format!(".exposure-{}.tmp", Uuid::new_v4()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let result = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut file = options.open(&temp)?;
        file.write_all(&payload)?;
        file.sync_all()?;
        std::fs::rename(&temp, path)?;
        Ok(())
    })();
    if let Err(error) = result {
        let _ = std::fs::remove_file(&temp);
        return Err(format!("failed writing {}: {error}", path.display()));
    }
    Ok(())
}

async fn wait_fiber_active(view: &FiberView) -> Result<(), String> {
    let mut states = view.watch();
    let deadline = tokio::time::Instant::now() + BRIDGE_MOUNT_TIMEOUT;
    loop {
        let snapshot = states.borrow_and_update().clone();
        match snapshot.state {
            FiberState::Active => return Ok(()),
            FiberState::Failed => {
                return Err(snapshot
                    .error
                    .map(|error| error.to_string())
                    .unwrap_or_else(|| "fiber failed".into()));
            }
            FiberState::Disposed => return Err("fiber disposed unexpectedly".into()),
            _ => {}
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err("timed out waiting for environment fiber".into());
        }
        tokio::select! {
            changed = states.changed() => {
                if changed.is_err() {
                    return Err("environment fiber watch closed".into());
                }
            }
            _ = tokio::time::sleep(remaining) => {
                return Err("timed out waiting for environment fiber".into());
            }
        }
    }
}

async fn wait_fiber_ended(view: &FiberView) {
    let mut states = view.watch();
    let _ = states
        .wait_for(|snapshot| matches!(snapshot.state, FiberState::Disposed | FiberState::Failed))
        .await;
}

#[cfg(unix)]
fn prepare_unix_socket_path(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::FileTypeExt;
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_socket() => std::fs::remove_file(path),
        Ok(_) => Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("refusing to replace non-socket path {}", path.display()),
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
fn spawn_env_bridge_listener(
    bridge_path: PathBuf,
    bundle: Arc<ExposedHostBundle>,
    cancel: CancellationToken,
    active_connections: Arc<AtomicUsize>,
) -> Result<tokio::task::JoinHandle<()>, String> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(parent) = bridge_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("failed creating {}: {error}", parent.display()))?;
    }
    prepare_unix_socket_path(&bridge_path)
        .map_err(|error| format!("failed preparing {}: {error}", bridge_path.display()))?;
    let listener = tokio::net::UnixListener::bind(&bridge_path)
        .map_err(|error| format!("failed binding {}: {error}", bridge_path.display()))?;
    if let Err(error) =
        std::fs::set_permissions(&bridge_path, std::fs::Permissions::from_mode(0o600))
    {
        let _ = std::fs::remove_file(&bridge_path);
        return Err(format!(
            "failed setting permissions on {}: {error}",
            bridge_path.display()
        ));
    }
    Ok(tokio::spawn(async move {
        let tracker = TaskTracker::new();
        loop {
            let accepted = tokio::select! {
                _ = cancel.cancelled() => break,
                result = listener.accept() => result,
            };
            let Ok((stream, _)) = accepted else {
                break;
            };
            let host_bundle = bundle.clone();
            let conn_cancel = cancel.child_token();
            let counter = active_connections.clone();
            tracker.spawn(async move {
                serve_one_way_host_connection(stream, host_bundle, conn_cancel, counter).await;
            });
        }
        tracker.close();
        tracker.wait().await;
        let _ = std::fs::remove_file(&bridge_path);
    }))
}

#[cfg(windows)]
fn spawn_env_bridge_listener(
    bridge_path: PathBuf,
    bundle: Arc<ExposedHostBundle>,
    cancel: CancellationToken,
    active_connections: Arc<AtomicUsize>,
) -> Result<tokio::task::JoinHandle<()>, String> {
    let pipe_name = bridge_path
        .to_str()
        .ok_or_else(|| "invalid env-bridge pipe name".to_owned())?
        .to_owned();
    let initial = dim_client::pipe::bind(&pipe_name, true)
        .map_err(|error| format!("failed binding {pipe_name}: {error}"))?;
    Ok(tokio::spawn(async move {
        let tracker = TaskTracker::new();
        let mut server = initial;
        loop {
            let connected = tokio::select! {
                _ = cancel.cancelled() => break,
                res = server.connect() => res,
            };
            if connected.is_err() {
                break;
            }
            let next = match dim_client::pipe::bind(&pipe_name, false) {
                Ok(pipe) => pipe,
                Err(_) => break,
            };
            let stream = std::mem::replace(&mut server, next);
            let host_bundle = bundle.clone();
            let conn_cancel = cancel.child_token();
            let counter = active_connections.clone();
            tracker.spawn(async move {
                serve_one_way_host_connection(stream, host_bundle, conn_cancel, counter).await;
            });
        }
        tracker.close();
        tracker.wait().await;
    }))
}

struct ConnectionCounterGuard(Arc<AtomicUsize>);

impl ConnectionCounterGuard {
    fn enter(counter: Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self(counter)
    }
}

impl Drop for ConnectionCounterGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

async fn serve_one_way_host_connection<S>(
    stream: S,
    bundle: Arc<ExposedHostBundle>,
    cancel: CancellationToken,
    active_connections: Arc<AtomicUsize>,
) where
    S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    let (reader, mut writer) = tokio::io::split(stream);
    let mut reader = BufReader::new(reader);
    let hello_line = tokio::select! {
        _ = cancel.cancelled() => return,
        res = tokio::time::timeout(
            BRIDGE_HANDSHAKE_TIMEOUT,
            read_bounded_json_line(&mut reader),
        ) => res,
    };
    let Ok(Ok(Some(hello_raw))) = hello_line else {
        return;
    };
    let Ok(hello) = serde_json::from_str::<EnvBridgeHello>(hello_raw.trim()) else {
        return;
    };
    let mount_target = match hello
        .alias_target
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(raw) => match MountTarget::remote(raw) {
            Ok(target) => target,
            Err(_) => return,
        },
        None => bundle.target.clone(),
    };
    let mut ready_manifest = bundle.manifest.clone();
    ready_manifest.target = mount_target.as_str().to_owned();
    let ready_payload = EnvBridgeReady {
        remote_target: bundle.target.as_str().to_owned(),
        mount_target: mount_target.as_str().to_owned(),
        manifest: ready_manifest.clone(),
    };
    let Ok(mut ready_line) = serde_json::to_string(&ready_payload) else {
        return;
    };
    ready_line.push('\n');
    let wrote = tokio::select! {
        _ = cancel.cancelled() => return,
        res = tokio::time::timeout(BRIDGE_HANDSHAKE_TIMEOUT, async {
            writer.write_all(ready_line.as_bytes()).await?;
            writer.flush().await
        }) => res,
    };
    if !matches!(wrote, Ok(Ok(()))) {
        return;
    }

    let Ok(local_peer) = PeerId::new(format!("shared-env-{}", mount_target.as_str())) else {
        return;
    };
    let (offers_tx, mut offers_rx) = watch::channel(HostOffersState::default());
    let dispatch: Arc<dyn Dispatch> = Arc::new(HostOffersDispatch {
        offers_services: offers_tx,
    });
    let Ok(connection) = Connection::open(
        duplex_channel_parts(reader, writer),
        dispatch,
        Endpoint::rust(local_peer),
    ) else {
        return;
    };
    let ready = tokio::select! {
        _ = cancel.cancelled() => {
            connection.close(SessionError::Transport("remote execution exposure disabled".into()));
            return;
        }
        res = tokio::time::timeout(BRIDGE_HANDSHAKE_TIMEOUT, connection.ready()) => res,
    };
    if !matches!(ready, Ok(Ok(()))) {
        connection.close(SessionError::Transport("handshake failed".into()));
        return;
    }
    let controller_offers_services = tokio::select! {
        _ = cancel.cancelled() => {
            connection.close(SessionError::Transport("remote execution exposure disabled".into()));
            return;
        }
        _ = connection.closed() => return,
        res = tokio::time::timeout(
            BRIDGE_HANDSHAKE_TIMEOUT,
            offers_rx.wait_for(|offers| offers.services),
        ) => matches!(res, Ok(Ok(_))),
    };
    if !controller_offers_services {
        connection.close(SessionError::Transport(
            "controller did not offer services import".into(),
        ));
        return;
    }
    let _active_guard = ConnectionCounterGuard::enter(active_connections);

    let plugin_name = mount_target.plugin_name("SharedEnvironment");
    let Ok(env_record) =
        service_callback_record(&bundle.env, &bundle.env_shape, Some(ready_manifest))
    else {
        connection.close(SessionError::Transport(
            "failed encoding env service".into(),
        ));
        return;
    };
    let Ok(fs_record) = service_callback_record(&bundle.fs_host, &bundle.fs_shape, None) else {
        connection.close(SessionError::Transport(
            "failed encoding fileStorage service".into(),
        ));
        return;
    };
    let Ok(platform_record) =
        service_callback_record(&bundle.host_platform, &bundle.platform_shape, None)
    else {
        connection.close(SessionError::Transport(
            "failed encoding hostPlatform service".into(),
        ));
        return;
    };
    let Ok(peer_member_record) =
        service_callback_record(&bundle.peer_member, &bundle.peer_member_shape, None)
    else {
        connection.close(SessionError::Transport(
            "failed encoding collaborationMember service".into(),
        ));
        return;
    };
    let announced = [
        (
            mount_target.service_name(SERVICE_COLLABORATION_MEMBER),
            peer_member_record,
            bundle.peer_member_shape.clone(),
        ),
        (
            mount_target.manifest_name(),
            env_record,
            bundle.env_shape.clone(),
        ),
        (
            mount_target.service_name(SERVICE_FILE_STORAGE),
            fs_record,
            bundle.fs_shape.clone(),
        ),
        (
            mount_target.service_name(SERVICE_HOST_PLATFORM),
            platform_record,
            bundle.platform_shape.clone(),
        ),
    ];
    for (name, record, shape) in announced {
        let res = tokio::select! {
            _ = cancel.cancelled() => {
                connection.close(SessionError::Transport("remote execution exposure disabled".into()));
                return;
            }
            res = announce_exposed_service(&connection, &name, record, shape, &plugin_name) => res,
        };
        if res.is_err() {
            connection.close(SessionError::Transport(format!("failed announcing {name}")));
            return;
        }
    }

    tokio::select! {
        _ = cancel.cancelled() => {
            connection.close(SessionError::Transport("remote execution exposure disabled".into()));
        }
        _ = connection.closed() => {}
    }
}

#[cfg(unix)]
async fn connect_private_env_bridge(path: &Path) -> Result<tokio::net::UnixStream, String> {
    tokio::net::UnixStream::connect(path)
        .await
        .map_err(|error| format!("failed connecting to {}: {error}", path.display()))
}

#[cfg(windows)]
async fn connect_private_env_bridge(
    path: &Path,
) -> Result<tokio::net::windows::named_pipe::NamedPipeClient, String> {
    let name = path
        .to_str()
        .ok_or_else(|| "invalid env-bridge pipe path".to_owned())?;
    dim_client::pipe::connect(name)
        .await
        .map_err(|(_, error)| format!("failed connecting to {name}: {error}"))
}

async fn stop_child(child: &mut tokio::process::Child) {
    let _ = child.kill().await;
    let _ = child.wait().await;
}

struct ActiveExposure {
    target: MountTarget,
    exposed_fiber: FiberView,
    peer_member_fiber: FiberView,
    cancel: CancellationToken,
    bridge_task: Option<tokio::task::JoinHandle<()>>,
    bridge_path: Option<PathBuf>,
    active_connections: Arc<AtomicUsize>,
}

impl ActiveExposure {
    async fn stop(mut self) {
        self.cancel.cancel();
        if let Some(task) = self.bridge_task.take() {
            let _ = task.await;
        }
        #[cfg(unix)]
        if let Some(path) = &self.bridge_path {
            let _ = std::fs::remove_file(path);
        }
        let _ = self.peer_member_fiber.dispose().await;
        let _ = self.exposed_fiber.dispose().await;
    }
}

struct MountedSharedEnv {
    entry: MountedSharedEnvEntry,
    session_fiber: FiberView,
    tunnel_stop: CancellationToken,
    tunnel_task: tokio::task::JoinHandle<()>,
}

impl MountedSharedEnv {
    async fn stop(self) {
        self.tunnel_stop.cancel();
        let _ = self.session_fiber.dispose().await;
        let _ = self.tunnel_task.await;
    }
}

struct SharedEnvService {
    root: Ctx,
    environments: Arc<ExecutionEnvironments>,
    local_execution: bool,
    platform_key: Key<HostPlatform>,
    files_key: Key<FileStorage>,
    index_key: Key<AgentIndex>,
    sessions_key: Key<Sessions>,
    directory_key: Key<CollaborationDirectory>,
    roots: Vec<String>,
    server_endpoint: Option<PathBuf>,
    exposure_storage_path: Option<PathBuf>,
    sharing_home: Option<PathBuf>,
    sharing_helper: Option<PathBuf>,
    cli_override: Option<MountTarget>,
    exposure_state: Mutex<ExposureState>,
    mounted: Mutex<BTreeMap<String, MountedSharedEnv>>,
}

struct ExposureState {
    target: String,
    active: Option<ActiveExposure>,
}

impl SharedEnvService {
    fn resolve_sharing_helper(&self) -> Option<PathBuf> {
        self.sharing_helper
            .clone()
            .filter(|path| path.is_file())
            .or_else(|| {
                std::env::current_exe().ok().and_then(|exe| {
                    let candidate =
                        exe.with_file_name(format!("dim-sharing{}", std::env::consts::EXE_SUFFIX));
                    candidate.is_file().then_some(candidate)
                })
            })
    }

    async fn start_initial_exposure(&self) -> Result<(), String> {
        let initial = if let Some(target) = &self.cli_override {
            Some(target.clone())
        } else if let Some(path) = &self.exposure_storage_path {
            match read_exposure_config(path)? {
                Some(cfg) if cfg.enabled => {
                    let mut state = self.exposure_state.lock().await;
                    state.target = cfg.target.clone();
                    Some(MountTarget::remote(&cfg.target).map_err(|error| error.to_string())?)
                }
                Some(cfg) => {
                    let mut state = self.exposure_state.lock().await;
                    state.target = cfg.target;
                    None
                }
                None => None,
            }
        } else {
            None
        };
        if let Some(target) = initial {
            if !self.local_execution {
                return Err("remote execution exposure requires local execution".into());
            }
            let mut state = self.exposure_state.lock().await;
            let active = self.activate_exposure(target.clone()).await?;
            state.target = target.as_str().to_owned();
            state.active = Some(active);
        }
        Ok(())
    }

    async fn activate_exposure(&self, target: MountTarget) -> Result<ActiveExposure, String> {
        let exposed_plugin = ExposedEnvironmentPlugin::from_keys(
            target.clone(),
            self.platform_key.clone(),
            self.files_key.clone(),
            self.roots.clone(),
        );
        let exposed_fiber = self.root.plugin(exposed_plugin);
        if let Err(error) = wait_fiber_active(&exposed_fiber).await {
            let _ = exposed_fiber.dispose().await;
            return Err(error);
        }
        let peer_member_plugin = PeerMemberPlugin::from_keys(
            target.clone(),
            self.index_key.clone(),
            self.sessions_key.clone(),
            self.directory_key.clone(),
        );
        let peer_member_fiber = self.root.plugin(peer_member_plugin);
        if let Err(error) = wait_fiber_active(&peer_member_fiber).await {
            let _ = peer_member_fiber.dispose().await;
            let _ = exposed_fiber.dispose().await;
            return Err(error);
        }
        let env_dispatch = match self
            .root
            .get_at::<dyn HostDispatch>(&host_key(&target.manifest_name()))
        {
            Some(dispatch) => dispatch,
            None => {
                let _ = peer_member_fiber.dispose().await;
                let _ = exposed_fiber.dispose().await;
                return Err("exposed env manifest service unavailable".to_owned());
            }
        };
        let fs_dispatch = match self
            .root
            .get_at::<dyn HostDispatch>(&host_key(&target.service_name(SERVICE_FILE_STORAGE)))
        {
            Some(dispatch) => dispatch,
            None => {
                let _ = peer_member_fiber.dispose().await;
                let _ = exposed_fiber.dispose().await;
                return Err("exposed fileStorage service unavailable".to_owned());
            }
        };
        let platform_dispatch = match self
            .root
            .get_at::<dyn HostDispatch>(&host_key(&target.service_name(SERVICE_HOST_PLATFORM)))
        {
            Some(dispatch) => dispatch,
            None => {
                let _ = peer_member_fiber.dispose().await;
                let _ = exposed_fiber.dispose().await;
                return Err("exposed hostPlatform service unavailable".to_owned());
            }
        };
        let peer_member_dispatch = match self.root.get_at::<dyn HostDispatch>(&host_key(
            &target.service_name(SERVICE_COLLABORATION_MEMBER),
        )) {
            Some(dispatch) => dispatch,
            None => {
                let _ = peer_member_fiber.dispose().await;
                let _ = exposed_fiber.dispose().await;
                return Err("exposed collaborationMember service unavailable".to_owned());
            }
        };
        let (Some(env_shape), Some(fs_shape), Some(platform_shape), Some(peer_member_shape)) = (
            env_dispatch.methods(),
            fs_dispatch.methods(),
            platform_dispatch.methods(),
            peer_member_dispatch.methods(),
        ) else {
            let _ = peer_member_fiber.dispose().await;
            let _ = exposed_fiber.dispose().await;
            return Err("exposed environment services lack method shapes".into());
        };
        let manifest: EnvironmentManifest =
            match call_service(&self.root, &target.manifest_name(), "describe", ()).await {
                Ok(manifest) => manifest,
                Err(error) => {
                    let _ = peer_member_fiber.dispose().await;
                    let _ = exposed_fiber.dispose().await;
                    return Err(format!("failed describing exposed environment: {error}"));
                }
            };
        let host_bundle = Arc::new(ExposedHostBundle {
            target: target.clone(),
            manifest,
            env: env_dispatch,
            env_shape,
            fs_host: fs_dispatch,
            fs_shape,
            host_platform: platform_dispatch,
            platform_shape,
            peer_member: peer_member_dispatch,
            peer_member_shape,
        });
        let cancel = CancellationToken::new();
        let active_connections = Arc::new(AtomicUsize::new(0));
        let (bridge_path, bridge_task) = match &self.server_endpoint {
            Some(endpoint) => {
                let path = env_bridge_endpoint(endpoint);
                match spawn_env_bridge_listener(
                    path.clone(),
                    host_bundle,
                    cancel.clone(),
                    active_connections.clone(),
                ) {
                    Ok(task) => (Some(path), Some(task)),
                    Err(error) => {
                        let _ = peer_member_fiber.dispose().await;
                        let _ = exposed_fiber.dispose().await;
                        return Err(error);
                    }
                }
            }
            None => (None, None),
        };
        Ok(ActiveExposure {
            target,
            exposed_fiber,
            peer_member_fiber,
            cancel,
            bridge_task,
            bridge_path,
            active_connections,
        })
    }

    async fn exposure_status(&self) -> ExposureStatusReply {
        let state = self.exposure_state.lock().await;
        let (enabled, target, active_connections) = match &state.active {
            Some(active) => (
                true,
                active.target.as_str().to_owned(),
                active.active_connections.load(Ordering::SeqCst),
            ),
            None => (false, state.target.clone(), 0),
        };
        ExposureStatusReply {
            available: self.local_execution,
            enabled,
            target,
            active_connections,
            roots: self.roots.clone(),
            cli_override: self.cli_override.is_some(),
        }
    }

    async fn exposure_set(
        &self,
        request: ExposureSetParams,
    ) -> Result<ExposureStatusReply, RpcError> {
        if request.enabled && !self.local_execution {
            return Err(RpcError::service(
                "exposure_unavailable",
                "remote execution exposure requires local execution",
            ));
        }
        let mut state = self.exposure_state.lock().await;
        let next_target_name = match request
            .target
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => {
                let target = MountTarget::remote(raw)
                    .map_err(|error| RpcError::invalid(error.to_string()))?;
                target.as_str().to_owned()
            }
            None => state.target.clone(),
        };
        let next_target = MountTarget::remote(&next_target_name)
            .map_err(|error| RpcError::invalid(error.to_string()))?;

        if !request.enabled {
            if let Some(path) = &self.exposure_storage_path {
                let persisted = ExposureConfigFile {
                    enabled: false,
                    target: next_target_name.clone(),
                };
                write_exposure_config(path, &persisted)
                    .map_err(|error| RpcError::service("exposure_persist_failed", error))?;
            }
            if let Some(old) = state.active.take() {
                old.stop().await;
            }
            state.target = next_target_name;
            drop(state);
            return Ok(self.exposure_status().await);
        }

        let already_same = state
            .active
            .as_ref()
            .is_some_and(|active| active.target == next_target);
        let previous_target = state.active.as_ref().map(|active| active.target.clone());
        let mut activated_new = false;
        if !already_same {
            if let Some(old) = state.active.take() {
                old.stop().await;
            }
            match self.activate_exposure(next_target).await {
                Ok(active) => {
                    state.active = Some(active);
                    activated_new = true;
                }
                Err(error) => {
                    if let Some(prev) = previous_target
                        && let Ok(restored) = self.activate_exposure(prev).await
                    {
                        state.active = Some(restored);
                    }
                    return Err(RpcError::service("exposure_failed", error));
                }
            }
        }

        if let Some(path) = &self.exposure_storage_path {
            let persisted = ExposureConfigFile {
                enabled: true,
                target: next_target_name.clone(),
            };
            if let Err(error) = write_exposure_config(path, &persisted) {
                if activated_new {
                    if let Some(active) = state.active.take() {
                        active.stop().await;
                    }
                    if let Some(prev) = previous_target
                        && let Ok(restored) = self.activate_exposure(prev).await
                    {
                        state.active = Some(restored);
                    }
                }
                return Err(RpcError::service("exposure_persist_failed", error));
            }
        }
        state.target = next_target_name;
        drop(state);
        Ok(self.exposure_status().await)
    }

    async fn exposure_peers(&self) -> Result<ExposurePeersReply, RpcError> {
        let Some((helper, home)) = self.resolve_sharing_helper().zip(self.sharing_home.clone())
        else {
            return Ok(ExposurePeersReply {
                available: false,
                peers: Vec::new(),
            });
        };
        let mut command = tokio::process::Command::new(&helper);
        command
            .arg("--home")
            .arg(&home)
            .arg("peers")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let output = tokio::time::timeout(SHARING_PEERS_TIMEOUT, command.output())
            .await
            .map_err(|_| {
                RpcError::service(
                    "exposure_peers_timeout",
                    "timed out listing paired computers",
                )
            })?
            .map_err(|error| RpcError::service("exposure_peers_failed", error.to_string()))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            return Err(RpcError::service(
                "exposure_peers_failed",
                if stderr.is_empty() {
                    format!("dim-sharing exited with {}", output.status)
                } else {
                    stderr
                },
            ));
        }
        let peers: Vec<PairedPeerEntry> =
            serde_json::from_slice(&output.stdout).map_err(|error| {
                RpcError::service(
                    "exposure_peers_failed",
                    format!("invalid dim-sharing peers output: {error}"),
                )
            })?;
        Ok(ExposurePeersReply {
            available: true,
            peers,
        })
    }

    async fn exposure_revoke(&self, id: String) -> Result<ExposureRevokeReply, RpcError> {
        let id = id.trim().to_owned();
        if id.is_empty() || id.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
            return Err(RpcError::invalid(
                "paired computer id must be non-empty without whitespace",
            ));
        }
        let Some((helper, home)) = self.resolve_sharing_helper().zip(self.sharing_home.clone())
        else {
            return Err(RpcError::service(
                "exposure_unavailable",
                "dim-sharing helper is unavailable on this server",
            ));
        };
        let mut command = tokio::process::Command::new(&helper);
        command
            .arg("--home")
            .arg(&home)
            .arg("revoke")
            .arg(&id)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let output = tokio::time::timeout(SHARING_REVOKE_TIMEOUT, command.output())
            .await
            .map_err(|_| {
                RpcError::service(
                    "exposure_revoke_timeout",
                    "timed out revoking paired computer",
                )
            })?
            .map_err(|error| RpcError::service("exposure_revoke_failed", error.to_string()))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            let code = if stderr.contains("not found") {
                "exposure_peer_not_found"
            } else if stderr.contains("did not finish disconnecting")
                || stderr.contains("active session disconnect failed")
            {
                "exposure_revoke_disconnect_incomplete"
            } else {
                "exposure_revoke_failed"
            };
            return Err(RpcError::service(
                code,
                if stderr.is_empty() {
                    format!("dim-sharing exited with {}", output.status)
                } else {
                    stderr
                },
            ));
        }
        serde_json::from_slice(&output.stdout).map_err(|error| {
            RpcError::service(
                "exposure_revoke_failed",
                format!("invalid dim-sharing revoke output: {error}"),
            )
        })
    }

    async fn shared_peers(&self) -> Result<SharedPeersReply, RpcError> {
        let mounted = {
            let guard = self.mounted.lock().await;
            guard.values().map(|item| item.entry.clone()).collect()
        };
        let Some((helper, home)) = self.resolve_sharing_helper().zip(self.sharing_home.clone())
        else {
            return Ok(SharedPeersReply {
                available: false,
                peers: Vec::new(),
                mounted,
            });
        };
        let mut command = tokio::process::Command::new(&helper);
        command
            .arg("--home")
            .arg(&home)
            .arg("known")
            .arg("--with-account")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let output = tokio::time::timeout(SHARING_PEERS_TIMEOUT, command.output())
            .await
            .map_err(|_| {
                RpcError::service("shared_peers_timeout", "timed out listing paired computers")
            })?
            .map_err(|error| RpcError::service("shared_peers_failed", error.to_string()))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            return Err(RpcError::service(
                "shared_peers_failed",
                if stderr.is_empty() {
                    format!("dim-sharing exited with {}", output.status)
                } else {
                    stderr
                },
            ));
        }
        let raw_devices: Vec<HelperKnownDevice> =
            serde_json::from_slice(&output.stdout).map_err(|error| {
                RpcError::service(
                    "shared_peers_failed",
                    format!("invalid dim-sharing known output: {error}"),
                )
            })?;
        let peers = raw_devices
            .into_iter()
            .map(|device| {
                let label = if device.label.trim().is_empty() {
                    device.name.clone()
                } else {
                    device.label
                };
                let routes = device
                    .routes
                    .into_iter()
                    .map(|route| {
                        let address = format!("{}://{}", route.kind, route.endpoint);
                        SharedPeerRoute {
                            kind: route.kind,
                            endpoint: route.endpoint,
                            address,
                        }
                    })
                    .collect();
                SharedPeerEntry {
                    name: device.name,
                    label,
                    identity: device.identity,
                    verified: device.verified,
                    routes,
                }
            })
            .collect();
        Ok(SharedPeersReply {
            available: true,
            peers,
            mounted,
        })
    }

    async fn shared_connect(
        self: &Arc<Self>,
        request: SharedConnectParams,
    ) -> Result<MountedSharedEnvEntry, RpcError> {
        let address = request.address.trim().to_owned();
        if address.is_empty()
            || address
                .chars()
                .any(|ch| ch.is_control() || ch.is_whitespace())
        {
            return Err(RpcError::invalid(
                "shared address must be non-empty without whitespace",
            ));
        }
        let requested_target = request
            .target
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(MountTarget::remote)
            .transpose()
            .map_err(|error| RpcError::invalid(error.to_string()))?;
        if let Some(target) = &requested_target {
            self.ensure_target_free(target).await?;
        }

        let Some((helper, home)) = self.resolve_sharing_helper().zip(self.sharing_home.clone())
        else {
            return Err(RpcError::service(
                "shared_unavailable",
                "dim-sharing helper is unavailable on this server",
            ));
        };

        let mut command = tokio::process::Command::new(&helper);
        command
            .arg("--home")
            .arg(&home)
            .arg("tunnel")
            .arg(&address)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command
            .spawn()
            .map_err(|error| RpcError::service("shared_tunnel_failed", error.to_string()))?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| RpcError::service("shared_tunnel_failed", "missing helper stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| RpcError::service("shared_tunnel_failed", "missing helper stdout"))?;
        let stderr_task = spawn_stderr_drain(child.stderr.take());

        let tunnel_request = serde_json::to_string(&HelperTunnelRequest {
            identity: request.identity.unwrap_or_default(),
            code: "",
            remember: true,
        })
        .map_err(|error| RpcError::service("shared_tunnel_failed", error.to_string()))?;
        if let Err(error) = stdin
            .write_all(format!("{tunnel_request}\n").as_bytes())
            .await
        {
            stderr_task.abort();
            stop_child(&mut child).await;
            return Err(RpcError::service("shared_tunnel_failed", error.to_string()));
        }
        if let Err(error) = stdin.flush().await {
            stderr_task.abort();
            stop_child(&mut child).await;
            return Err(RpcError::service("shared_tunnel_failed", error.to_string()));
        }

        let mut reader = BufReader::new(stdout);
        let read_res =
            tokio::time::timeout(SHARING_TUNNEL_TIMEOUT, read_bounded_json_line(&mut reader))
                .await
                .map_err(|_| {
                    RpcError::service(
                        "shared_tunnel_timeout",
                        format!("timed out connecting shared computer {address:?}"),
                    )
                });
        let line = match read_res {
            Ok(Ok(Some(line))) => line,
            Ok(Ok(None)) => {
                drop(stdin);
                let _ = child.wait().await;
                let err_text = tokio::time::timeout(Duration::from_secs(2), stderr_task)
                    .await
                    .ok()
                    .and_then(|res| res.ok())
                    .unwrap_or_default();
                return Err(RpcError::service(
                    "shared_tunnel_failed",
                    if err_text.is_empty() {
                        "dim-sharing tunnel exited before becoming ready".to_owned()
                    } else {
                        err_text
                    },
                ));
            }
            Ok(Err(error)) => {
                stderr_task.abort();
                stop_child(&mut child).await;
                return Err(RpcError::service("shared_tunnel_failed", error));
            }
            Err(error) => {
                stderr_task.abort();
                stop_child(&mut child).await;
                return Err(error);
            }
        };

        let reply: HelperTunnelReply = match serde_json::from_str(line.trim()) {
            Ok(parsed) => parsed,
            Err(error) => {
                stderr_task.abort();
                stop_child(&mut child).await;
                return Err(RpcError::service(
                    "shared_tunnel_failed",
                    format!("invalid dim-sharing tunnel reply: {error}"),
                ));
            }
        };
        if let Some(pairing) = reply.pairing {
            stderr_task.abort();
            stop_child(&mut child).await;
            return Err(RpcError::service(
                "shared_pairing_required",
                format!("{pairing} (pair first with `dimcode share connect {address}`)"),
            ));
        }
        let Some(rpc_endpoint) = reply.endpoint.filter(|value| !value.trim().is_empty()) else {
            stderr_task.abort();
            stop_child(&mut child).await;
            return Err(RpcError::service(
                "shared_tunnel_failed",
                "dim-sharing tunnel reply omitted local endpoint",
            ));
        };

        let env_socket_path = env_bridge_endpoint(Path::new(&rpc_endpoint));
        let stream = match connect_private_env_bridge(&env_socket_path).await {
            Ok(stream) => stream,
            Err(error) => {
                stderr_task.abort();
                stop_child(&mut child).await;
                return Err(RpcError::service("shared_env_connect_failed", error));
            }
        };
        let (bridge_reader, mut bridge_writer) = tokio::io::split(stream);
        let mut bridge_reader = BufReader::new(bridge_reader);
        let mut hello_line = serde_json::to_string(&EnvBridgeHello {
            alias_target: requested_target
                .as_ref()
                .map(|target| target.as_str().to_owned()),
        })
        .map_err(|error| RpcError::service("shared_env_connect_failed", error.to_string()))?;
        hello_line.push('\n');
        let wrote_hello = tokio::time::timeout(BRIDGE_HANDSHAKE_TIMEOUT, async {
            bridge_writer.write_all(hello_line.as_bytes()).await?;
            bridge_writer.flush().await
        })
        .await;
        match wrote_hello {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                stderr_task.abort();
                stop_child(&mut child).await;
                return Err(RpcError::service(
                    "shared_env_unavailable",
                    format!(
                        "remote computer did not accept execution bridge (is remote execution exposure enabled on the target?): {error}"
                    ),
                ));
            }
            Err(_) => {
                stderr_task.abort();
                stop_child(&mut child).await;
                return Err(RpcError::service(
                    "shared_env_timeout",
                    "timed out sending remote execution bridge hello",
                ));
            }
        }
        let ready_line = match tokio::time::timeout(
            BRIDGE_HANDSHAKE_TIMEOUT,
            read_bounded_json_line(&mut bridge_reader),
        )
        .await
        {
            Ok(Ok(Some(line))) => line,
            Ok(Ok(None)) => {
                stderr_task.abort();
                stop_child(&mut child).await;
                return Err(RpcError::service(
                    "shared_env_unavailable",
                    "remote computer closed execution bridge before handshake (is remote execution exposure enabled on the target?)",
                ));
            }
            Ok(Err(error)) => {
                stderr_task.abort();
                stop_child(&mut child).await;
                return Err(RpcError::service(
                    "shared_env_unavailable",
                    format!(
                        "remote computer did not accept execution bridge (is remote execution exposure enabled on the target?): {error}"
                    ),
                ));
            }
            Err(_) => {
                stderr_task.abort();
                stop_child(&mut child).await;
                return Err(RpcError::service(
                    "shared_env_timeout",
                    "timed out waiting for remote execution bridge handshake",
                ));
            }
        };
        let ready: EnvBridgeReady = match serde_json::from_str(ready_line.trim()) {
            Ok(ready) => ready,
            Err(error) => {
                stderr_task.abort();
                stop_child(&mut child).await;
                return Err(RpcError::service(
                    "shared_env_describe_failed",
                    format!("invalid remote execution bridge reply: {error}"),
                ));
            }
        };
        if !ready
            .manifest
            .services
            .iter()
            .any(|s| s == SERVICE_FILE_STORAGE)
            || !ready
                .manifest
                .services
                .iter()
                .any(|s| s == SERVICE_HOST_PLATFORM)
        {
            stderr_task.abort();
            stop_child(&mut child).await;
            return Err(RpcError::service(
                "shared_env_incompatible",
                format!(
                    "remote environment manifest missing required services ({SERVICE_FILE_STORAGE}, {SERVICE_HOST_PLATFORM})"
                ),
            ));
        }

        let local_target = match MountTarget::remote(&ready.mount_target) {
            Ok(target) => target,
            Err(error) => {
                stderr_task.abort();
                stop_child(&mut child).await;
                return Err(RpcError::service(
                    "shared_env_incompatible",
                    error.to_string(),
                ));
            }
        };
        if let Some(requested) = &requested_target
            && requested != &local_target
        {
            stderr_task.abort();
            stop_child(&mut child).await;
            return Err(RpcError::service(
                "shared_env_incompatible",
                format!(
                    "remote host mounted as {:?} instead of requested {:?}",
                    local_target.as_str(),
                    requested.as_str()
                ),
            ));
        }
        let peer_name = reply
            .name
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| ready.remote_target.clone());

        if let Err(error) = self.ensure_target_free(&local_target).await {
            stderr_task.abort();
            stop_child(&mut child).await;
            return Err(error);
        }

        let channel = duplex_channel_parts(bridge_reader, bridge_writer);
        let session_fiber = self.root.plugin(BridgeSession::new(channel));
        if let Err(error) = wait_fiber_active(&session_fiber).await {
            let _ = session_fiber.dispose().await;
            stderr_task.abort();
            stop_child(&mut child).await;
            return Err(RpcError::service("shared_env_mount_failed", error));
        }
        if let Err(error) = self
            .environments
            .wait_target(
                &local_target,
                &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
                BRIDGE_MOUNT_TIMEOUT,
            )
            .await
        {
            let _ = session_fiber.dispose().await;
            stderr_task.abort();
            stop_child(&mut child).await;
            return Err(RpcError::service(
                "shared_env_mount_failed",
                error.to_string(),
            ));
        }

        let entry = MountedSharedEnvEntry {
            target: local_target.as_str().to_owned(),
            address: reply.address.unwrap_or(address),
            identity: reply.identity.unwrap_or_default(),
            name: peer_name,
            remote_target: ready.remote_target,
            link_type: reply.link.unwrap_or_else(|| "shared".to_owned()),
        };

        let mut guard = self.mounted.lock().await;
        if guard.contains_key(&entry.target) {
            drop(guard);
            let _ = session_fiber.dispose().await;
            stderr_task.abort();
            stop_child(&mut child).await;
            return Err(RpcError::service(
                "shared_env_exists",
                format!("environment {:?} is already mounted", entry.target),
            ));
        }

        let tunnel_stop = CancellationToken::new();
        let watch_stop = tunnel_stop.clone();
        let watch_fiber = session_fiber.clone();
        let service = self.clone();
        let target_key = entry.target.clone();
        let tunnel_task = tokio::spawn(async move {
            let _keep_stdin = stdin;
            tokio::select! {
                _ = watch_stop.cancelled() => {}
                _ = wait_fiber_ended(&watch_fiber) => {}
                _ = child.wait() => {}
            }
            stderr_task.abort();
            stop_child(&mut child).await;
            let _ = watch_fiber.dispose().await;
            if !watch_stop.is_cancelled() {
                let mut guard = service.mounted.lock().await;
                guard.remove(&target_key);
            }
        });

        guard.insert(
            entry.target.clone(),
            MountedSharedEnv {
                entry: entry.clone(),
                session_fiber,
                tunnel_stop,
                tunnel_task,
            },
        );
        Ok(entry)
    }

    async fn ensure_target_free(&self, target: &MountTarget) -> Result<(), RpcError> {
        if self.environments.is_online(target) {
            return Err(RpcError::service(
                "shared_env_exists",
                format!(
                    "environment {:?} is already online; pass an explicit target alias to avoid collision",
                    target.as_str()
                ),
            ));
        }
        let guard = self.mounted.lock().await;
        if guard.contains_key(target.as_str()) {
            return Err(RpcError::service(
                "shared_env_exists",
                format!("environment {:?} is already mounted", target.as_str()),
            ));
        }
        Ok(())
    }

    async fn shared_disconnect(&self, target: String) -> Result<SharedDisconnectReply, RpcError> {
        let parsed = MountTarget::remote(target.trim())
            .map_err(|error| RpcError::invalid(error.to_string()))?;
        let removed = {
            let mut guard = self.mounted.lock().await;
            guard.remove(parsed.as_str())
        };
        match removed {
            Some(mounted) => {
                mounted.stop().await;
                Ok(SharedDisconnectReply {
                    disconnected: true,
                    target: parsed.as_str().to_owned(),
                })
            }
            None => Ok(SharedDisconnectReply {
                disconnected: false,
                target: parsed.as_str().to_owned(),
            }),
        }
    }

    async fn shutdown(&self) {
        let active = {
            let mut state = self.exposure_state.lock().await;
            state.active.take()
        };
        if let Some(active) = active {
            active.stop().await;
        }
        let mounted: Vec<MountedSharedEnv> = {
            let mut guard = self.mounted.lock().await;
            std::mem::take(&mut *guard).into_values().collect()
        };
        for item in mounted {
            item.stop().await;
        }
    }
}

pub(crate) struct SharedEnvironmentsPlugin {
    methods: Key<ManagementMethods>,
    environments: Key<ExecutionEnvironments>,
    platform: Key<HostPlatform>,
    files: Key<FileStorage>,
    index: Key<AgentIndex>,
    sessions: Key<Sessions>,
    directory: Key<CollaborationDirectory>,
    local_execution: bool,
    roots: Vec<String>,
    server_endpoint: Option<PathBuf>,
    exposure_storage_path: Option<PathBuf>,
    sharing_home: Option<PathBuf>,
    sharing_helper: Option<PathBuf>,
    cli_override: Option<MountTarget>,
}

impl SharedEnvironmentsPlugin {
    #[allow(
        clippy::too_many_arguments,
        reason = "plugin wiring carries distinct process-level configuration inputs"
    )]
    pub(crate) fn new(
        names: &Names<'_>,
        local_execution: bool,
        roots: Vec<String>,
        server_endpoint: Option<PathBuf>,
        exposure_storage_path: Option<PathBuf>,
        sharing_home: Option<PathBuf>,
        sharing_helper: Option<PathBuf>,
        cli_override: Option<MountTarget>,
    ) -> rutis::Result<Self> {
        Ok(Self {
            methods: names.key()?,
            environments: names.key()?,
            platform: names.key()?,
            files: names.key()?,
            index: names.key()?,
            sessions: names.key()?,
            directory: Key::of(),
            local_execution,
            roots,
            server_endpoint,
            exposure_storage_path,
            sharing_home,
            sharing_helper,
            cli_override,
        })
    }
}

impl DynPlugin for SharedEnvironmentsPlugin {
    fn name(&self) -> &str {
        "SharedEnvironments"
    }

    fn injects(&self) -> Vec<TypeKey> {
        let mut keys = vec![self.methods.erase(), self.environments.erase()];
        if self.local_execution {
            keys.push(self.platform.erase());
            keys.push(self.files.erase());
            keys.push(self.index.erase());
            keys.push(self.sessions.erase());
            keys.push(self.directory.erase());
        }
        keys
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        let local_execution = self.local_execution;
        let platform_key = self.platform.clone();
        let files_key = self.files.clone();
        let index_key = self.index.clone();
        let sessions_key = self.sessions.clone();
        let directory_key = self.directory.clone();
        let roots = self.roots.clone();
        let server_endpoint = self.server_endpoint.clone();
        let exposure_storage_path = self.exposure_storage_path.clone();
        let sharing_home = self.sharing_home.clone();
        let sharing_helper = self.sharing_helper.clone();
        let cli_override = self.cli_override.clone();
        Box::pin(async move {
            let methods = ctx.require_at(&self.methods)?;
            let environments = ctx.require_at(&self.environments)?;
            if local_execution {
                let _ = ctx.require_at(&platform_key)?;
                let _ = ctx.require_at(&files_key)?;
                let _ = ctx.require_at(&index_key)?;
                let _ = ctx.require_at(&sessions_key)?;
                let _ = ctx.require_at(&directory_key)?;
            }
            let initial_target = cli_override
                .as_ref()
                .map(|target| target.as_str().to_owned())
                .unwrap_or_else(default_exposure_target);
            let service = Arc::new(SharedEnvService {
                root: ctx.root_ctx(),
                environments,
                local_execution,
                platform_key,
                files_key,
                index_key,
                sessions_key,
                directory_key,
                roots,
                server_endpoint,
                exposure_storage_path,
                sharing_home,
                sharing_helper,
                cli_override,
                exposure_state: Mutex::new(ExposureState {
                    target: initial_target,
                    active: None,
                }),
                mounted: Mutex::new(BTreeMap::new()),
            });
            service.start_initial_exposure().await.map_err(|error| {
                rutis::Error::from(ErrorKind::PluginFailed(Box::new(std::io::Error::other(
                    error,
                ))))
            })?;

            let exposure_service = service.clone();
            ManagementMethods::register_handler(
                &methods,
                ctx,
                "environments.exposure",
                vec![
                    MethodDecl::new("environments.exposure.status", false, Interruption::Report),
                    MethodDecl::new("environments.exposure.set", true, Interruption::Report),
                    MethodDecl::new("environments.exposure.peers", false, Interruption::Report),
                    MethodDecl::new("environments.exposure.revoke", true, Interruption::Report),
                ],
                Arc::new(move |call, _, _| {
                    let MethodCall {
                        method,
                        params: value,
                        ..
                    } = call;
                    let service = exposure_service.clone();
                    Box::pin(async move {
                        match method.as_str() {
                            "environments.exposure.status" => {
                                let _: Empty = params(value)?;
                                reply(service.exposure_status().await)
                            }
                            "environments.exposure.set" => {
                                let request: ExposureSetParams = params(value)?;
                                reply(service.exposure_set(request).await?)
                            }
                            "environments.exposure.peers" => {
                                let _: Empty = params(value)?;
                                reply(service.exposure_peers().await?)
                            }
                            "environments.exposure.revoke" => {
                                let request: ExposureRevokeParams = params(value)?;
                                reply(service.exposure_revoke(request.id).await?)
                            }
                            other => Err(RpcError::invalid(format!(
                                "unknown exposure method: {other}"
                            ))),
                        }
                    })
                }),
            )?;

            let shared_service = service.clone();
            ManagementMethods::register_handler(
                &methods,
                ctx,
                "environments.shared",
                vec![
                    MethodDecl::new("environments.shared.peers", false, Interruption::Report),
                    MethodDecl::new("environments.shared.connect", true, Interruption::Report),
                    MethodDecl::new("environments.shared.disconnect", true, Interruption::Report),
                ],
                Arc::new(move |call, _, _| {
                    let MethodCall {
                        method,
                        params: value,
                        ..
                    } = call;
                    let service = shared_service.clone();
                    Box::pin(async move {
                        match method.as_str() {
                            "environments.shared.peers" => {
                                let _: Empty = params(value)?;
                                reply(service.shared_peers().await?)
                            }
                            "environments.shared.connect" => {
                                let request: SharedConnectParams = params(value)?;
                                reply(service.shared_connect(request).await?)
                            }
                            "environments.shared.disconnect" => {
                                let request: SharedDisconnectParams = params(value)?;
                                reply(service.shared_disconnect(request.target).await?)
                            }
                            other => Err(RpcError::invalid(format!(
                                "unknown shared environment method: {other}"
                            ))),
                        }
                    })
                }),
            )?;

            let shutdown_service = service.clone();
            ctx.effect(move || async move {
                shutdown_service.shutdown().await;
                Ok(())
            })?;
            Ok(Effect::Done)
        })
    }
}

pub fn default_exposure_file(home: &Path) -> PathBuf {
    home.join(EXPOSURE_FILE_NAME)
}
