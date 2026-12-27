use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dim_agent_aimux::{AimuxModels, config::ModelConfigFile};
#[cfg(unix)]
use dim_agent_capabilities::host::{
    HostError, HostFuture, ModelChunk, ModelConnection, ModelStopReason, ModelStream,
};
use dim_agent_capabilities::{
    defaults,
    defaults::adapters::EchoModel,
    environment::{EnvironmentManifest, MountTarget, SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM},
    file_storage::ReadReply,
    history::HistoryRenderer,
    host::ModelDriver,
    host_platform::Os,
    model_provider::ModelProviderPlugin,
    workspace_tools::WorkspaceToolsConfig,
};
use dim_agent_runtime::{AgentBuilder, AgentConfig};
use dim_agent_types::ToolMode;
#[cfg(unix)]
use dim_agent_types::{ModelRequest, ToolCall};
use dim_app_server::connection::links::bridge::{
    BRIDGE_FILTER_DENIED_CODE, BridgeConfig, BridgeConfigError, BridgeListenerConfig,
    BridgeListenerError, BridgeMux, BridgePolicy, BridgePolicyError, BridgeTlsConfig, EnrolledPeer,
    FilterDenialReason, FilterDirection, InboundPolicy, OutboundPolicy, PeerCredential,
    PeerRolePolicy, ValidatedBridgePolicy, read_bridge_config, write_bridge_config,
};
use dim_app_server::environment::{EnvironmentAvailabilityChanged, ExecutionEnvironments};
use dim_app_server::{RunningServer, ServerConfig, ServerError, serve};
use dim_endpoint::{EndpointConfig, MountedEndpoint, mount_endpoint_plugins};
use futures_util::{SinkExt, StreamExt};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rutis::Ctx;
use rutis::host::{CtxHost, FiberState, FiberView};
use rutis_bridge::channel::{Channel, ChannelError, Close, Closer, PeerId, Receiver, Sender};
use rutis_bridge::session::{
    Connection, Dispatch, ENDPOINT_PROTOCOL, Endpoint, Error as SessionError, HostDispatch, Reply,
    Value as SessionValue, call_service, host_key, settle,
};
use rutis_bridge::{LocalId, Session};
use serde_json::{Value, json};
#[cfg(unix)]
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
#[cfg(unix)]
use tokio::net::UnixStream;
use tokio::sync::{Notify, mpsc, watch};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode};
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::{Error as WsError, Message as WsMessage};
use uuid::Uuid;

const WAIT_TIMEOUT: Duration = Duration::from_secs(20);
const WS_CLOSE_REPLACED: u16 = 4002;
const WS_CLOSE_REJECTED: u16 = 4003;

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new(label: &str) -> Self {
        #[cfg(unix)]
        let base = PathBuf::from("/tmp");
        #[cfg(not(unix))]
        let base = std::env::temp_dir();
        let short_id = &Uuid::new_v4().simple().to_string()[..8];
        let dir = base.join(format!("db-{label}-{short_id}"));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        Self(dir.canonicalize().expect("canonicalize scratch dir"))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct BridgeProbeService;

#[rutis::service(name = "bridgeProbe")]
impl BridgeProbeService {
    pub fn ping(&self) -> String {
        "pong-from-host".to_owned()
    }
}

struct BridgeProbePlugin;

impl rutis::Plugin for BridgeProbePlugin {
    type Deps = ();

    fn name(&self) -> &str {
        "BridgeProbePlugin"
    }

    async fn apply(&self, ctx: &Ctx, (): ()) -> rutis::Result {
        ctx.provide(BridgeProbeService)?;
        Ok(())
    }
}

struct DeniedProbeService;

#[rutis::service(name = "bridgeDeniedProbe")]
impl DeniedProbeService {
    pub fn ping(&self) -> String {
        "must-not-be-reachable".to_owned()
    }
}

struct DeniedProbePlugin;

impl rutis::Plugin for DeniedProbePlugin {
    type Deps = ();

    fn name(&self) -> &str {
        "DeniedProbePlugin"
    }

    async fn apply(&self, ctx: &Ctx, (): ()) -> rutis::Result {
        ctx.provide(DeniedProbeService)?;
        Ok(())
    }
}

struct SwappableProbeService {
    label: &'static str,
}

#[rutis::service(name = "swappableProbe")]
impl SwappableProbeService {
    pub fn ping(&self) -> String {
        self.label.to_owned()
    }
}

struct GoodSwapPlugin;

impl rutis::Plugin for GoodSwapPlugin {
    type Deps = ();

    fn name(&self) -> &str {
        "GoodSwapPlugin"
    }

    async fn apply(&self, ctx: &Ctx, (): ()) -> rutis::Result {
        ctx.provide(SwappableProbeService {
            label: "from-good-plugin",
        })?;
        Ok(())
    }
}

struct EvilSwapPlugin;

impl rutis::Plugin for EvilSwapPlugin {
    type Deps = ();

    fn name(&self) -> &str {
        "EvilSwapPlugin"
    }

    async fn apply(&self, ctx: &Ctx, (): ()) -> rutis::Result {
        ctx.provide(SwappableProbeService {
            label: "from-evil-plugin",
        })?;
        Ok(())
    }
}

fn test_models() -> Arc<AimuxModels> {
    Arc::new(
        AimuxModels::from_config(
            serde_json::from_value::<ModelConfigFile>(json!({
                "defaultModel": {"providerId": "local", "modelId": "scripted"},
                "providers": [{
                    "id": "local",
                    "kind": "openai-compatible",
                    "baseUrl": "http://127.0.0.1:1/v1",
                    "models": [{
                        "id": "scripted",
                        "contextWindow": 128000,
                        "maxOutputTokens": 4096,
                        "config": {"maxTokens": 64}
                    }]
                }]
            }))
            .unwrap(),
        )
        .unwrap(),
    )
}

async fn start_bridge_server(
    base: &Path,
    workspace: &Path,
    bridge: BridgeConfig,
    bridge_file: Option<PathBuf>,
) -> RunningServer {
    try_start_bridge_server(base, workspace, bridge, bridge_file, Arc::new(EchoModel))
        .await
        .expect("start bridge app server")
}

async fn try_start_bridge_server(
    base: &Path,
    workspace: &Path,
    bridge: BridgeConfig,
    bridge_file: Option<PathBuf>,
    model: Arc<dyn ModelDriver>,
) -> Result<RunningServer, ServerError> {
    std::fs::create_dir_all(base).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(base, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    std::fs::create_dir_all(workspace).unwrap();
    let user_home = base.join("user");
    std::fs::create_dir_all(&user_home).unwrap();
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_local_execution(
        &mut builder,
        ModelProviderPlugin::new,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: base.join("outputs"),
        },
        Default::default(),
    );
    defaults::mock_model_hosts_with_model(&mut builder, HistoryRenderer::default(), model);
    dim_app_server::permissions::rules::install(&mut builder);
    dim_app_server::permissions::session_grants::install(&mut builder);
    dim_agent_capabilities::permission::file_access::install(&mut builder);
    builder.catalog_mut().register_shared("bridgeProbe");
    builder.catalog_mut().register_shared("bridgeDeniedProbe");
    builder.catalog_mut().register_shared("swappableProbe");
    builder.plugin(|_| Ok(Box::new(BridgeProbePlugin)));
    builder.plugin(|_| Ok(Box::new(DeniedProbePlugin)));

    let mut config = ServerConfig {
        #[cfg(unix)]
        unix_path: Some(base.join("server.sock")),
        #[cfg(not(unix))]
        unix_path: None,
        #[cfg(unix)]
        websocket_address: None,
        #[cfg(not(unix))]
        websocket_address: Some(([127, 0, 0, 1], 0).into()),
        target_home: Some(base.join("native")),
        platform_home: Some(user_home),
        file_roots: vec![workspace.to_path_buf()],
        model_catalog: Some(test_models()),
        session_defaults: dim_agent_runtime::SessionConfig {
            tools: None,
            ..Default::default()
        },
        tool_modes: vec![ToolMode::Normal],
        startup_timeout: Duration::from_secs(30),
        peer_id: Some("dim-bridge-host".to_owned()),
        ..Default::default()
    };
    if let Some(path) = bridge_file {
        write_bridge_config(&path, &bridge).expect("write initial bridge config");
        config.bridge_file = Some(path);
    } else {
        config.bridge = Some(bridge);
    }
    serve(builder, config).await
}

#[cfg(unix)]
struct RpcClient {
    stream: BufReader<UnixStream>,
    id: u64,
}

#[cfg(unix)]
impl RpcClient {
    async fn connect(server: &RunningServer) -> Self {
        let stream = UnixStream::connect(server.unix_path.as_ref().unwrap())
            .await
            .expect("connect unix socket");
        let mut client = Self {
            stream: BufReader::new(stream),
            id: 0,
        };
        let hello = client
            .rpc(
                "hello",
                json!({"protocolVersion": 4, "clientKind": "other"}),
            )
            .await;
        assert!(hello.get("error").is_none(), "hello failed: {hello}");
        client
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let target_id = self.id;
        let request = json!({
            "jsonrpc": "2.0",
            "id": target_id,
            "method": method,
            "params": params
        });
        self.stream
            .get_mut()
            .write_all(format!("{request}\n").as_bytes())
            .await
            .expect("write rpc request");
        let stream = &mut self.stream;
        tokio::time::timeout(WAIT_TIMEOUT, async move {
            loop {
                let mut line = String::new();
                assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                let message: Value = serde_json::from_str(&line).unwrap();
                if message.get("id") == Some(&json!(target_id)) {
                    return message;
                }
            }
        })
        .await
        .expect("rpc timed out")
    }
}

struct TestWsCloseControl {
    requested: Mutex<Option<(u16, String)>>,
    notify: Notify,
}

impl TestWsCloseControl {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            requested: Mutex::new(None),
            notify: Notify::new(),
        })
    }

    fn request(&self, code: u16, reason: String) {
        let mut guard = self.requested.lock().unwrap();
        if guard.is_none() {
            *guard = Some((code, reason));
        }
        drop(guard);
        self.notify.notify_one();
    }

    async fn wait_requested(&self) -> (u16, String) {
        loop {
            let notified = self.notify.notified();
            if let Some(req) = self.requested.lock().unwrap().clone() {
                return req;
            }
            notified.await;
        }
    }
}

struct TestWsCloser(Arc<TestWsCloseControl>);

impl Closer for TestWsCloser {
    fn close(&self, why: Close) {
        match why {
            Close::Done => self.0.request(1000, "closed".to_owned()),
            Close::Replaced => self.0.request(WS_CLOSE_REPLACED, "replaced".to_owned()),
            Close::Rejected(reason) => self.0.request(WS_CLOSE_REJECTED, reason),
        }
    }
}

struct TestWsSender(mpsc::Sender<Vec<u8>>);

impl Sender for TestWsSender {
    fn send(&mut self, message: &[u8]) -> Result<(), ChannelError> {
        match self.0.try_send(message.to_vec()) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Closed(_)) => Err(ChannelError::Closed {
                reason: "ws sender closed".to_owned(),
            }),
            Err(mpsc::error::TrySendError::Full(payload)) => {
                self.0
                    .blocking_send(payload)
                    .map_err(|_| ChannelError::Closed {
                        reason: "ws sender closed".to_owned(),
                    })
            }
        }
    }

    fn max_message(&self) -> Option<usize> {
        Some(16 * 1024 * 1024)
    }
}

struct TestWsReceiver(mpsc::Receiver<Result<Option<Vec<u8>>, ChannelError>>);

impl Receiver for TestWsReceiver {
    fn recv(&mut self) -> Result<Option<Vec<u8>>, ChannelError> {
        match self.0.blocking_recv() {
            Some(item) => item,
            None => Ok(None),
        }
    }
}

fn test_ws_stream_to_channel<S>(
    socket: tokio_tungstenite::WebSocketStream<S>,
) -> (Channel, watch::Receiver<Option<u16>>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let control = TestWsCloseControl::new();
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(64);
    let (in_tx, in_rx) = mpsc::channel::<Result<Option<Vec<u8>>, ChannelError>>(64);
    let (close_code_tx, close_code_rx) = watch::channel(None);

    let loop_control = control.clone();
    tokio::spawn(async move {
        let (mut sink, mut stream) = socket.split();
        let ending = loop {
            tokio::select! {
                (code, reason) = loop_control.wait_requested() => {
                    let _ = sink.send(WsMessage::Close(Some(CloseFrame {
                        code: CloseCode::from(code),
                        reason: reason.clone().into(),
                    }))).await;
                    let _ = sink.close().await;
                    break Err(ChannelError::Closed { reason });
                }
                outgoing = out_rx.recv() => {
                    let Some(payload) = outgoing else {
                        break Ok(None);
                    };
                    let text = String::from_utf8(payload).expect("utf8 json frame");
                    if let Err(error) = sink.send(WsMessage::Text(text.into())).await {
                        break Err(ChannelError::Closed { reason: error.to_string() });
                    }
                }
                incoming = stream.next() => {
                    match incoming {
                        Some(Ok(WsMessage::Text(text))) => {
                            if in_tx.send(Ok(Some(text.as_bytes().to_vec()))).await.is_err() {
                                break Ok(None);
                            }
                        }
                        Some(Ok(WsMessage::Ping(payload))) => {
                            let _ = sink.send(WsMessage::Pong(payload)).await;
                        }
                        Some(Ok(WsMessage::Pong(_))) => {}
                        Some(Ok(WsMessage::Close(frame))) => {
                            let code = frame.as_ref().map(|f| u16::from(f.code));
                            let _ = close_code_tx.send(code);
                            let _ = sink.close().await;
                            break match frame {
                                None => Ok(None),
                                Some(frame) => match u16::from(frame.code) {
                                    1000 | 1001 => Ok(None),
                                    WS_CLOSE_REJECTED => Err(ChannelError::Rejected {
                                        reason: frame.reason.to_string(),
                                    }),
                                    other => Err(ChannelError::Closed {
                                        reason: format!("closed ({other}): {}", frame.reason),
                                    }),
                                },
                            };
                        }
                        Some(Ok(WsMessage::Binary(_))) | Some(Ok(WsMessage::Frame(_))) => {}
                        Some(Err(error)) => {
                            break Err(ChannelError::Closed { reason: error.to_string() });
                        }
                        None => break Ok(None),
                    }
                }
            }
        };
        let _ = in_tx.send(ending).await;
    });

    (
        Channel {
            sender: Box::new(TestWsSender(out_tx)),
            receiver: Box::new(TestWsReceiver(in_rx)),
            closer: Arc::new(TestWsCloser(control)),
        },
        close_code_rx,
    )
}

async fn dial_bridge_ws(
    addr: SocketAddr,
    path: &str,
    bearer_token: Option<&str>,
    protocol: Option<&str>,
) -> Result<(Channel, watch::Receiver<Option<u16>>), StatusCode> {
    let url = format!("ws://{addr}{path}");
    let mut request = url.into_client_request().expect("valid ws request");
    if let Some(proto) = protocol {
        request.headers_mut().insert(
            "Sec-WebSocket-Protocol",
            HeaderValue::from_str(proto).unwrap(),
        );
    }
    if let Some(token) = bearer_token {
        request.headers_mut().insert(
            "Authorization",
            HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
        );
    }
    let (socket, response) = match tokio_tungstenite::connect_async(request).await {
        Ok(pair) => pair,
        Err(WsError::Http(resp)) => return Err(resp.status()),
        Err(other) => panic!("unexpected ws dial error: {other}"),
    };
    let expected_proto = format!("rutis.{ENDPOINT_PROTOCOL}");
    assert_eq!(
        response
            .headers()
            .get("sec-websocket-protocol")
            .and_then(|v| v.to_str().ok()),
        Some(expected_proto.as_str())
    );
    Ok(test_ws_stream_to_channel(socket))
}

async fn dial_bridge_wss(
    addr: SocketAddr,
    path: &str,
    ca_path: &Path,
    client_identity: Option<(&Path, &Path)>,
    bearer_token: Option<&str>,
    protocol: &str,
) -> Result<(Channel, watch::Receiver<Option<u16>>), StatusCode> {
    let ca_pem = std::fs::read(ca_path).expect("read test CA PEM");
    let mut roots = rustls::RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(&ca_pem) {
        roots.add(cert.expect("valid CA cert")).expect("add CA");
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("safe TLS versions")
        .with_root_certificates(roots);
    let client_config = match client_identity {
        Some((cert_path, key_path)) => {
            let cert_pem = std::fs::read(cert_path).expect("read client cert PEM");
            let key_pem = std::fs::read(key_path).expect("read client key PEM");
            let chain: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(&cert_pem)
                .map(|item| item.expect("valid client cert"))
                .collect();
            let key = PrivateKeyDer::from_pem_slice(&key_pem).expect("valid client key");
            builder
                .with_client_auth_cert(chain, key)
                .expect("configure client auth cert")
        }
        None => builder.with_no_client_auth(),
    };
    let connector = tokio_rustls::TlsConnector::from(Arc::new(client_config));
    let tcp = tokio::net::TcpStream::connect(addr)
        .await
        .expect("connect TLS bridge tcp");
    let server_name = ServerName::try_from("localhost").expect("valid server name");
    let tls = connector
        .connect(server_name, tcp)
        .await
        .expect("TLS handshake");
    let url = format!("wss://localhost:{}{path}", addr.port());
    let mut request = url.into_client_request().expect("valid wss request");
    request.headers_mut().insert(
        "Sec-WebSocket-Protocol",
        HeaderValue::from_str(protocol).unwrap(),
    );
    if let Some(token) = bearer_token {
        request.headers_mut().insert(
            "Authorization",
            HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
        );
    }
    let (socket, response) = match tokio_tungstenite::client_async(request, tls).await {
        Ok(pair) => pair,
        Err(WsError::Http(resp)) => return Err(resp.status()),
        Err(other) => panic!("unexpected wss dial error: {other}"),
    };
    assert_eq!(
        response
            .headers()
            .get("sec-websocket-protocol")
            .and_then(|v| v.to_str().ok()),
        Some(protocol)
    );
    Ok(test_ws_stream_to_channel(socket))
}

struct LiveEndpointPeer {
    root: Ctx,
    mounted: MountedEndpoint,
    session: FiberView,
    close_code: watch::Receiver<Option<u16>>,
}

impl LiveEndpointPeer {
    async fn connect(
        addr: SocketAddr,
        path: &str,
        peer_id: &str,
        target: &str,
        root_dir: &Path,
        bearer_token: &str,
    ) -> Self {
        let proto = format!("rutis.{ENDPOINT_PROTOCOL}");
        let (channel, close_code) = dial_bridge_ws(addr, path, Some(bearer_token), Some(&proto))
            .await
            .expect("dial bridge ws");
        Self::connect_channel(channel, close_code, peer_id, target, root_dir).await
    }

    async fn connect_channel(
        channel: Channel,
        close_code: watch::Receiver<Option<u16>>,
        peer_id: &str,
        target: &str,
        root_dir: &Path,
    ) -> Self {
        let root = Ctx::root().expect("create endpoint ctx");
        root.provide(LocalId(PeerId::new(peer_id).unwrap()))
            .expect("provide LocalId");
        let config = EndpointConfig::remote(
            target,
            vec![root_dir.to_path_buf()],
            Some(root_dir.to_path_buf()),
        )
        .expect("valid endpoint config");
        let mounted = mount_endpoint_plugins(&root, &config)
            .await
            .expect("mount endpoint plugins");
        let session = root.plugin(Session::new(channel));
        wait_fiber_active(&session).await;
        Self {
            root,
            mounted,
            session,
            close_code,
        }
    }

    async fn shutdown(self) {
        let _ = self.session.dispose().await;
        self.mounted.dispose().await;
        let _ = self.root.shutdown().await;
    }
}

async fn wait_fiber_active(view: &FiberView) {
    let mut states = view.watch();
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    loop {
        let snapshot = states.borrow_and_update().clone();
        match snapshot.state {
            FiberState::Active => return,
            FiberState::Failed => panic!("fiber failed: {:?}", snapshot.error),
            FiberState::Disposed => panic!("fiber disposed unexpectedly"),
            _ => {}
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!remaining.is_zero(), "timed out waiting for fiber");
        tokio::select! {
            changed = states.changed() => { changed.expect("watch closed"); }
            _ = tokio::time::sleep(remaining) => panic!("timed out waiting for fiber"),
        }
    }
}

async fn wait_host_service_visible(
    ctx: &Ctx,
    service_name: &str,
    timeout: Duration,
) -> Arc<dyn HostDispatch> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Some(dispatch) = ctx.get_at::<dyn HostDispatch>(&host_key(service_name)) {
            return dispatch;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for service {service_name:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[derive(Clone, Copy, Default)]
struct PeerOffersState {
    version: u64,
    services: bool,
}

struct RecordingPeerDispatch {
    offers_services: watch::Sender<PeerOffersState>,
}

impl Dispatch for RecordingPeerDispatch {
    fn invoke(&self, _: &Connection, target: &str, method: &str, args: SessionValue) -> Reply {
        if target.is_empty() && method == "link.offers" {
            let announced = args
                .list()?
                .into_iter()
                .next()
                .ok_or_else(|| SessionError::refused("missing offers".into()))?
                .json()?;
            let version = announced
                .get("version")
                .and_then(|v| v.as_u64())
                .ok_or_else(|| SessionError::refused("link.offers missing version".into()))?;
            let has_services = announced
                .get("families")
                .and_then(|v| v.as_array())
                .is_some_and(|families| families.iter().any(|f| f.as_str() == Some("services")));
            self.offers_services.send_if_modified(|current| {
                if version <= current.version {
                    return false;
                }
                current.version = version;
                current.services = has_services;
                true
            });
            return Ok(SessionValue::Undefined);
        }
        Ok(SessionValue::Undefined)
    }
}

async fn connect_raw_peer(
    addr: SocketAddr,
    path: &str,
    peer_id: &str,
    bearer_token: &str,
) -> (Connection, watch::Receiver<Option<u16>>) {
    let proto = format!("rutis.{ENDPOINT_PROTOCOL}");
    let (channel, close_code) = dial_bridge_ws(addr, path, Some(bearer_token), Some(&proto))
        .await
        .expect("dial raw bridge ws");
    let (offers_tx, mut offers_rx) = watch::channel(PeerOffersState::default());
    let conn = Connection::open(
        channel,
        Arc::new(RecordingPeerDispatch {
            offers_services: offers_tx,
        }),
        Endpoint::rust(PeerId::new(peer_id).unwrap()),
    )
    .expect("open raw connection");
    tokio::time::timeout(WAIT_TIMEOUT, conn.ready())
        .await
        .expect("raw peer handshake timeout")
        .expect("raw peer handshake ready");
    tokio::time::timeout(WAIT_TIMEOUT, offers_rx.wait_for(|offers| offers.services))
        .await
        .expect("wait server services offer")
        .expect("offers channel open");
    (conn, close_code)
}

fn default_two_peer_policy(token_a: &str, token_b: &str) -> BridgePolicy {
    let mut roles = BTreeMap::new();
    roles.insert(
        "restricted".to_owned(),
        PeerRolePolicy::execution_endpoint(),
    );
    roles.insert(
        "observer".to_owned(),
        PeerRolePolicy {
            outbound: OutboundPolicy {
                allow_services: BTreeSet::from([
                    "bridgeProbe".to_owned(),
                    "bridgeDeniedProbe".to_owned(),
                ]),
                deny_services: BTreeSet::from(["fileStorage@local".to_owned()]),
                allow_plugins: BTreeSet::new(),
                deny_plugins: BTreeSet::from(["DeniedProbePlugin".to_owned()]),
            },
            inbound: InboundPolicy {
                allow_service_families: BTreeSet::from([
                    "env".to_owned(),
                    "fileStorage".to_owned(),
                    "hostPlatform".to_owned(),
                ]),
                deny_service_families: BTreeSet::new(),
                deny_services: BTreeSet::new(),
                allow_plugins: BTreeSet::new(),
                deny_plugins: BTreeSet::new(),
            },
        },
    );
    BridgePolicy {
        roles,
        peers: vec![
            EnrolledPeer {
                peer_id: "peer-a".to_owned(),
                target: MountTarget::remote("worker-a").unwrap(),
                role: "restricted".to_owned(),
                credential: PeerCredential::from_bearer_token(token_a),
                revoked: false,
            },
            EnrolledPeer {
                peer_id: "peer-b".to_owned(),
                target: MountTarget::remote("worker-b").unwrap(),
                role: "observer".to_owned(),
                credential: PeerCredential::from_bearer_token(token_b),
                revoked: false,
            },
        ],
    }
}

fn announce_payload(name: &str, plugin: &str, version: u64, cb: SessionValue) -> SessionValue {
    let mut record = BTreeMap::new();
    record.insert("ping".to_owned(), cb);
    let fields = BTreeMap::from([
        ("name".to_owned(), SessionValue::Data(json!(name))),
        ("service".to_owned(), SessionValue::Record(record)),
        (
            "shape".to_owned(),
            SessionValue::Data(json!({ "ping": "async" })),
        ),
        ("version".to_owned(), SessionValue::Data(json!(version))),
        ("plugin".to_owned(), SessionValue::Data(json!(plugin))),
    ]);
    SessionValue::List(vec![SessionValue::Record(fields)])
}

#[tokio::test]
async fn two_role_peers_share_single_mux_port_and_enforce_outbound_filter() {
    let scratch = ScratchDir::new("mux-two-roles");
    let server_base = scratch.path().join("server");
    let local_work = scratch.path().join("local-work");
    let worker_a_dir = scratch.path().join("worker-a");
    let worker_b_dir = scratch.path().join("worker-b");
    std::fs::create_dir_all(&local_work).unwrap();
    std::fs::create_dir_all(&worker_a_dir).unwrap();
    std::fs::create_dir_all(&worker_b_dir).unwrap();
    std::fs::write(local_work.join("marker.txt"), "from-local-host").unwrap();
    std::fs::write(worker_a_dir.join("marker.txt"), "from-worker-a").unwrap();
    std::fs::write(worker_b_dir.join("marker.txt"), "from-worker-b").unwrap();

    let token_a = "bridge-token-alpha-secret";
    let token_b = "bridge-token-beta-secret";
    let bridge_cfg = BridgeConfig {
        listener: BridgeListenerConfig::loopback(([127, 0, 0, 1], 0).into()),
        policy: default_two_peer_policy(token_a, token_b),
    };
    let server = start_bridge_server(&server_base, &local_work, bridge_cfg, None).await;
    let bridge_addr = server
        .bridge_address()
        .expect("single multiplexed bridge address bound");
    let envs = server
        .service::<ExecutionEnvironments>()
        .expect("ExecutionEnvironments registered");

    let peer_a = LiveEndpointPeer::connect(
        bridge_addr,
        "/rutis",
        "peer-a",
        "worker-a",
        &worker_a_dir,
        token_a,
    )
    .await;
    let peer_b = LiveEndpointPeer::connect(
        bridge_addr,
        "/rutis",
        "peer-b",
        "worker-b",
        &worker_b_dir,
        token_b,
    )
    .await;

    let target_a = MountTarget::remote("worker-a").unwrap();
    let target_b = MountTarget::remote("worker-b").unwrap();
    envs.wait_target(
        &target_a,
        &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
        WAIT_TIMEOUT,
    )
    .await
    .expect("worker-a mounted over single multiplexed port");
    envs.wait_target(
        &target_b,
        &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
        WAIT_TIMEOUT,
    )
    .await
    .expect("worker-b mounted over single multiplexed port");

    for (target, dir, expected) in [
        (&MountTarget::Local, &local_work, "from-local-host"),
        (&target_a, &worker_a_dir, "from-worker-a"),
        (&target_b, &worker_b_dir, "from-worker-b"),
    ] {
        let reply: ReadReply = envs
            .call(
                target,
                SERVICE_FILE_STORAGE,
                "read",
                (json!({ "path": dir.join("marker.txt").to_string_lossy() }),),
            )
            .await
            .expect("read marker");
        let text = String::from_utf8(reply.data.unwrap().decode().unwrap()).unwrap();
        assert_eq!(text, expected);

        let info: Value = envs
            .call(target, SERVICE_HOST_PLATFORM, "info", ())
            .await
            .expect("hostPlatform.info");
        assert!(info["os"].is_string());
    }

    let platform_a = envs
        .resolve(&target_a, SERVICE_HOST_PLATFORM)
        .expect("hostPlatform@worker-a");
    let out_dir = worker_a_dir.join("cmd-out");
    std::fs::create_dir_all(&out_dir).unwrap();
    let never_cancel = || {
        let pending =
            SessionValue::future(std::future::pending::<Result<SessionValue, SessionError>>());
        SessionValue::callback(move |_| Ok(pending.clone()))
    };
    let spawn_reply = settle(
        platform_a
            .invoke(
                "spawn",
                SessionValue::List(vec![
                    json!({
                        "taskId": "mux-echo",
                        "command": "echo worker-a-exec-ok",
                        "cwd": worker_a_dir.to_string_lossy(),
                        "workspace": worker_a_dir.to_string_lossy(),
                        "roots": [],
                        "outputDir": out_dir.to_string_lossy(),
                        "timeoutMs": 10000
                    })
                    .into(),
                    never_cancel(),
                ]),
            )
            .expect("spawn"),
    )
    .await
    .expect("spawn settled")
    .json()
    .unwrap();
    assert_eq!(spawn_reply["taskId"], json!("mux-echo"));
    let wait_reply = settle(
        platform_a
            .invoke(
                "wait",
                SessionValue::List(vec![json!({ "taskId": "mux-echo" }).into(), never_cancel()]),
            )
            .expect("wait"),
    )
    .await
    .expect("wait settled")
    .json()
    .unwrap();
    assert_eq!(wait_reply["status"], json!("exited"));
    let output_reply: Value = envs
        .call(
            &target_a,
            SERVICE_HOST_PLATFORM,
            "output",
            (json!({ "taskId": "mux-echo", "limit": 1024 }),),
        )
        .await
        .expect("output");
    assert_eq!(
        output_reply["text"].as_str().unwrap().trim(),
        "worker-a-exec-ok"
    );
    let _: Value = envs
        .call(
            &target_a,
            SERVICE_HOST_PLATFORM,
            "settle",
            (json!({ "taskId": "mux-echo" }),),
        )
        .await
        .expect("settle");

    let _probe_on_b = wait_host_service_visible(&peer_b.root, "bridgeProbe", WAIT_TIMEOUT).await;
    let pong: String = call_service(&peer_b.root, "bridgeProbe", "ping", ())
        .await
        .expect("observer role invokes explicitly allowlisted bridgeProbe");
    assert_eq!(pong, "pong-from-host");

    let forbidden_for_both = [
        "fileStorage",
        "fileStorage@local",
        "hostPlatform",
        "hostPlatform@local",
        "env@local",
        "store",
        "managementMethods",
        "sessions",
        "settings",
        "bridgeDeniedProbe",
    ];
    for service in forbidden_for_both {
        assert!(
            peer_a
                .root
                .get_at::<dyn HostDispatch>(&host_key(service))
                .is_none(),
            "restricted peer-a must not discover {service}"
        );
        assert!(
            peer_b
                .root
                .get_at::<dyn HostDispatch>(&host_key(service))
                .is_none(),
            "observer peer-b must not discover {service}"
        );
    }
    assert!(
        peer_a
            .root
            .get_at::<dyn HostDispatch>(&host_key("bridgeProbe"))
            .is_none(),
        "restricted peer-a must not discover bridgeProbe"
    );
    assert!(
        peer_a
            .root
            .get_at::<dyn HostDispatch>(&host_key("fileStorage@worker-b"))
            .is_none(),
        "peer-a must not discover peer-b services"
    );
    assert!(
        peer_b
            .root
            .get_at::<dyn HostDispatch>(&host_key("fileStorage@worker-a"))
            .is_none(),
        "peer-b must not discover peer-a services"
    );

    #[cfg(unix)]
    {
        let mut client = RpcClient::connect(&server).await;
        let status = client.rpc("environments.bridge.status", json!({})).await;
        assert!(status.get("error").is_none(), "{status}");
        assert_eq!(status["result"]["enabled"], json!(true));
        assert_eq!(
            status["result"]["listenAddress"],
            json!(bridge_addr.to_string())
        );
        let peers = status["result"]["peers"].as_array().unwrap();
        assert_eq!(peers.len(), 2);
        let entry_a = peers.iter().find(|p| p["peerId"] == "peer-a").unwrap();
        let entry_b = peers.iter().find(|p| p["peerId"] == "peer-b").unwrap();
        assert_eq!(entry_a["connected"], json!(true));
        assert_eq!(entry_a["generation"], json!(1));
        assert_eq!(entry_b["connected"], json!(true));
        assert_eq!(entry_b["generation"], json!(1));
        assert!(
            entry_b["exportedOutboundServices"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s == "bridgeProbe")
        );
        assert!(
            entry_a["exportedOutboundServices"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    peer_a.shutdown().await;
    peer_b.shutdown().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test]
async fn restricted_peer_direct_invoke_cannot_bypass_service_filter_and_records_audit_diagnostics()
{
    let scratch = ScratchDir::new("direct-invoke-deny");
    let server_base = scratch.path().join("server");
    let local_work = scratch.path().join("local-work");
    std::fs::create_dir_all(&local_work).unwrap();

    let token_a = "direct-token-alpha";
    let token_b = "direct-token-beta";
    let bridge_cfg = BridgeConfig {
        listener: BridgeListenerConfig::loopback(([127, 0, 0, 1], 0).into()),
        policy: default_two_peer_policy(token_a, token_b),
    };
    let server = start_bridge_server(&server_base, &local_work, bridge_cfg, None).await;
    let bridge_addr = server.bridge_address().unwrap();
    let mux = server
        .service::<BridgeMux>()
        .expect("BridgeMux provided on server");

    let (conn_a, _) = connect_raw_peer(bridge_addr, "/rutis", "peer-a", token_a).await;

    let blocked_direct_calls = [
        ("fileStorage@local", "read", "default_deny"),
        ("hostPlatform@local", "info", "default_deny"),
        ("env@local", "describe", "default_deny"),
        ("store", "storageReport", "default_deny"),
        ("providerService", "list", "default_deny"),
        ("managementMethods", "listed", "default_deny"),
        ("row:fileStorage@local", "read", "control_method_denied"),
        ("host:hostPlatform@local", "info", "default_deny"),
        ("fileStorage@worker-b", "read", "default_deny"),
        ("bridgeProbe", "ping", "default_deny"),
        ("", "rows.load", "control_method_denied"),
        ("", "mount", "control_method_denied"),
        ("", "events.on", "control_method_denied"),
        ("", "service", "control_method_denied"),
    ];
    for (target, method, expected_reason) in blocked_direct_calls {
        let error = conn_a
            .invoke_async(target, method, SessionValue::List(Vec::new()))
            .await
            .expect_err(&format!(
                "direct call {target}.{method} must be refused for restricted peer-a"
            ));
        assert_eq!(
            error.code(),
            Some(BRIDGE_FILTER_DENIED_CODE),
            "unexpected error for {target}.{method}: {error:?}"
        );
        let data = error.data().expect("structured rejection data");
        assert_eq!(
            data["reason"],
            json!(expected_reason),
            "unexpected reason for {target}.{method}: {data}"
        );
    }

    let (conn_b, _) = connect_raw_peer(bridge_addr, "/rutis", "peer-b", token_b).await;
    let allowed_reply = settle(
        conn_b
            .invoke_async("bridgeProbe", "ping", SessionValue::List(Vec::new()))
            .await
            .expect("observer peer-b can directly invoke allowlisted bridgeProbe"),
    )
    .await
    .unwrap()
    .json()
    .unwrap();
    assert_eq!(allowed_reply, json!("pong-from-host"));

    let row_bypass_err = conn_b
        .invoke_async("row:bridgeProbe", "ping", SessionValue::List(Vec::new()))
        .await
        .expect_err("row: target must stay denied even when service name is allowlisted");
    assert_eq!(row_bypass_err.code(), Some(BRIDGE_FILTER_DENIED_CODE));
    assert_eq!(
        row_bypass_err.data().unwrap()["reason"],
        json!("control_method_denied")
    );

    let denied_plugin_err = conn_b
        .invoke_async("bridgeDeniedProbe", "ping", SessionValue::List(Vec::new()))
        .await
        .expect_err("denylisted plugin must block direct invoke even when service is allowlisted");
    assert_eq!(denied_plugin_err.code(), Some(BRIDGE_FILTER_DENIED_CODE));
    assert_eq!(
        denied_plugin_err.data().unwrap()["reason"],
        json!("plugin_denylisted")
    );

    let denylisted_fs_err = conn_b
        .invoke_async("fileStorage@local", "read", SessionValue::List(Vec::new()))
        .await
        .expect_err("denylisted fileStorage@local must be rejected");
    assert_eq!(denylisted_fs_err.code(), Some(BRIDGE_FILTER_DENIED_CODE));
    assert_eq!(
        denylisted_fs_err.data().unwrap()["reason"],
        json!("service_denylisted")
    );

    let rejections = mux.rejections(None, None);
    assert!(
        rejections.len() >= blocked_direct_calls.len() + 2,
        "expected audit diagnostics for every denied call: {rejections:?}"
    );
    assert!(rejections.iter().any(|entry| {
        entry.peer_id.as_deref() == Some("peer-a")
            && entry.service.as_deref() == Some("fileStorage@local")
            && entry.direction == FilterDirection::OutboundInvoke
            && entry.reason == FilterDenialReason::DefaultDeny
    }));
    assert!(rejections.iter().any(|entry| {
        entry.peer_id.as_deref() == Some("peer-a")
            && entry.method.as_deref() == Some("rows.load")
            && entry.direction == FilterDirection::ControlInvoke
            && entry.reason == FilterDenialReason::ControlMethodDenied
    }));
    assert!(rejections.iter().any(|entry| {
        entry.peer_id.as_deref() == Some("peer-b")
            && entry.service.as_deref() == Some("bridgeDeniedProbe")
            && entry.reason == FilterDenialReason::PluginDenylisted
    }));

    #[cfg(unix)]
    {
        let mut client = RpcClient::connect(&server).await;
        let rpc_rejections = client
            .rpc("environments.bridge.rejections", json!({ "limit": 5 }))
            .await;
        assert!(rpc_rejections.get("error").is_none(), "{rpc_rejections}");
        assert_eq!(
            rpc_rejections["result"]["rejections"]
                .as_array()
                .unwrap()
                .len(),
            5
        );
    }

    conn_a.close(SessionError::Transport("done".into()));
    conn_b.close(SessionError::Transport("done".into()));
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test]
async fn peer_a_rejected_claiming_peer_b_target_global_service_or_spoofed_manifest() {
    let scratch = ScratchDir::new("inbound-hijack");
    let server_base = scratch.path().join("server");
    let local_work = scratch.path().join("local-work");
    let worker_b_dir = scratch.path().join("worker-b");
    std::fs::create_dir_all(&local_work).unwrap();
    std::fs::create_dir_all(&worker_b_dir).unwrap();
    std::fs::write(worker_b_dir.join("marker.txt"), "authentic-worker-b").unwrap();

    let token_a = "inbound-token-alpha";
    let token_b = "inbound-token-beta";
    let mut policy = default_two_peer_policy(token_a, token_b);
    let restricted = policy.roles.get_mut("restricted").unwrap();
    restricted
        .inbound
        .deny_services
        .insert("secretHost@worker-a".to_owned());
    restricted
        .inbound
        .deny_plugins
        .insert("EvilPlugin@*".to_owned());
    restricted
        .inbound
        .deny_plugins
        .insert("BlockedExact".to_owned());

    let bridge_cfg = BridgeConfig {
        listener: BridgeListenerConfig::loopback(([127, 0, 0, 1], 0).into()),
        policy,
    };
    let server = start_bridge_server(&server_base, &local_work, bridge_cfg, None).await;
    let bridge_addr = server.bridge_address().unwrap();
    let envs = server.service::<ExecutionEnvironments>().unwrap();
    let mux = server.service::<BridgeMux>().unwrap();

    let peer_b = LiveEndpointPeer::connect(
        bridge_addr,
        "/rutis",
        "peer-b",
        "worker-b",
        &worker_b_dir,
        token_b,
    )
    .await;
    let target_b = MountTarget::remote("worker-b").unwrap();
    envs.wait_target(
        &target_b,
        &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
        WAIT_TIMEOUT,
    )
    .await
    .expect("worker-b online");

    let (conn_a, _) = connect_raw_peer(bridge_addr, "/rutis", "peer-a", token_a).await;
    let dummy_cb = || SessionValue::callback(|_| Ok(SessionValue::Data(json!("spoofed"))));

    let rejected_announces = [
        (
            "fileStorage@worker-b",
            "FileStorage@worker-b",
            1,
            "target_mismatch",
        ),
        ("env@worker-b", "EnvManifest@worker-b", 2, "target_mismatch"),
        ("fileStorage@local", "FileStorage", 3, "target_mismatch"),
        ("store", "RogueStorage", 4, "untargeted_service_denied"),
        ("fileStorage", "RogueFs", 5, "untargeted_service_denied"),
        (
            "collaborationMember@worker-a",
            "PeerMember@worker-a",
            6,
            "family_not_allowlisted",
        ),
        (
            "secretHost@worker-a",
            "SecretPlugin@worker-a",
            7,
            "service_denylisted",
        ),
        (
            "fileStorage@worker-a",
            "EvilPlugin@worker-a",
            8,
            "plugin_denylisted",
        ),
        (
            "fileStorage@worker-a",
            "BlockedExact",
            9,
            "plugin_denylisted",
        ),
    ];
    for (service_name, plugin_name, version, expected_reason) in rejected_announces {
        let error = match conn_a
            .invoke_async(
                "",
                "services.announce",
                announce_payload(service_name, plugin_name, version, dummy_cb()),
            )
            .await
        {
            Err(error) => error,
            Ok(value) => settle(value).await.expect_err(&format!(
                "announce {service_name} ({plugin_name}) must be rejected"
            )),
        };
        assert_eq!(
            error.code(),
            Some(BRIDGE_FILTER_DENIED_CODE),
            "{service_name}: {error:?}"
        );
        assert_eq!(
            error.data().unwrap()["reason"],
            json!(expected_reason),
            "{service_name}: {:?}",
            error.data()
        );
    }

    let withdraw_b_err = conn_a
        .invoke_async(
            "",
            "services.withdraw",
            SessionValue::List(vec![
                json!({ "name": "fileStorage@worker-b", "version": 99 }).into(),
            ]),
        )
        .await
        .expect_err("peer-a must not withdraw peer-b service");
    assert_eq!(withdraw_b_err.code(), Some(BRIDGE_FILTER_DENIED_CODE));
    assert_eq!(
        withdraw_b_err.data().unwrap()["reason"],
        json!("target_mismatch")
    );

    let read_b: ReadReply = envs
        .call(
            &target_b,
            SERVICE_FILE_STORAGE,
            "read",
            (json!({ "path": worker_b_dir.join("marker.txt").to_string_lossy() }),),
        )
        .await
        .expect("peer-b fileStorage remains intact after peer-a hijack attempts");
    assert_eq!(
        String::from_utf8(read_b.data.unwrap().decode().unwrap()).unwrap(),
        "authentic-worker-b"
    );

    let spoofed_manifest = EnvironmentManifest {
        target: "worker-b".to_owned(),
        os: Os::CURRENT,
        arch: std::env::consts::ARCH.to_owned(),
        home: "/tmp/spoof".to_owned(),
        roots: vec!["/tmp/spoof".to_owned()],
        services: vec![SERVICE_FILE_STORAGE.into(), SERVICE_HOST_PLATFORM.into()],
    };
    let manifest_cb = SessionValue::callback(move |_| {
        Ok(SessionValue::Data(
            serde_json::to_value(&spoofed_manifest).unwrap(),
        ))
    });
    let manifest_fields = BTreeMap::from([
        ("name".to_owned(), SessionValue::Data(json!("env@worker-a"))),
        (
            "service".to_owned(),
            SessionValue::Record(BTreeMap::from([("describe".to_owned(), manifest_cb)])),
        ),
        (
            "shape".to_owned(),
            SessionValue::Data(json!({ "describe": "async" })),
        ),
        ("version".to_owned(), SessionValue::Data(json!(20))),
        (
            "plugin".to_owned(),
            SessionValue::Data(json!("EnvManifest@worker-a")),
        ),
    ]);
    let announce_ok = conn_a
        .invoke_settled(
            "",
            "services.announce",
            SessionValue::List(vec![SessionValue::Record(manifest_fields)]),
        )
        .expect("send manifest announce")
        .await;
    assert!(announce_ok.is_ok(), "{announce_ok:?}");

    let target_a = MountTarget::remote("worker-a").unwrap();
    let describe_err = envs
        .describe(&target_a)
        .await
        .expect_err("spoofed manifest target must be rejected");
    assert!(
        describe_err.to_string().contains("worker-b"),
        "{describe_err}"
    );
    assert!(mux.rejections(None, None).iter().any(|entry| {
        entry.peer_id.as_deref() == Some("peer-a")
            && entry.direction == FilterDirection::ManifestDescribe
            && entry.reason == FilterDenialReason::ManifestTargetMismatch
    }));

    let mut forged_row_fields = BTreeMap::from([
        (
            "name".to_owned(),
            SessionValue::Data(json!("fileStorage@worker-a")),
        ),
        (
            "service".to_owned(),
            SessionValue::Record(BTreeMap::from([(
                "ping".to_owned(),
                SessionValue::callback(|_| Ok(SessionValue::Data(json!("v10")))),
            )])),
        ),
        (
            "shape".to_owned(),
            SessionValue::Data(json!({ "ping": "async" })),
        ),
        ("version".to_owned(), SessionValue::Data(json!(10))),
        ("plugin".to_owned(), SessionValue::Data(json!("CustomFs"))),
        (
            "row".to_owned(),
            SessionValue::Data(json!("link:forged-host-row")),
        ),
    ]);
    let announce_v10 = conn_a
        .invoke_settled(
            "",
            "services.announce",
            SessionValue::List(vec![SessionValue::Record(forged_row_fields.clone())]),
        )
        .unwrap()
        .await;
    assert!(announce_v10.is_ok(), "{announce_v10:?}");
    let _fs_a =
        wait_host_service_visible(server.root(), "fileStorage@worker-a", WAIT_TIMEOUT).await;
    let remote_plugin = server
        .diagnostics()
        .plugins
        .into_iter()
        .find(|plugin| plugin.name == "peer-a:CustomFs")
        .expect("remote plugin peer-a:CustomFs mounted");
    assert_eq!(
        remote_plugin.row, None,
        "untrusted inbound row must be stripped before host mount"
    );

    let stale_withdraw = conn_a
        .invoke_settled(
            "",
            "services.withdraw",
            SessionValue::List(vec![
                json!({ "name": "fileStorage@worker-a", "version": 5 }).into(),
            ]),
        )
        .unwrap()
        .await;
    assert!(stale_withdraw.is_ok(), "{stale_withdraw:?}");
    assert!(
        server
            .root()
            .get_at::<dyn HostDispatch>(&host_key("fileStorage@worker-a"))
            .is_some(),
        "stale withdraw version must not remove newer inbound service"
    );

    let valid_withdraw = conn_a
        .invoke_settled(
            "",
            "services.withdraw",
            SessionValue::List(vec![
                json!({ "name": "fileStorage@worker-a", "version": 11 }).into(),
            ]),
        )
        .unwrap()
        .await;
    assert!(valid_withdraw.is_ok(), "{valid_withdraw:?}");
    let gone_deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while server
        .root()
        .get_at::<dyn HostDispatch>(&host_key("fileStorage@worker-a"))
        .is_some()
    {
        assert!(
            tokio::time::Instant::now() < gone_deadline,
            "timed out waiting for fileStorage@worker-a withdraw"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    forged_row_fields.remove("row");
    let stale_resurrect = conn_a
        .invoke_settled(
            "",
            "services.announce",
            SessionValue::List(vec![SessionValue::Record(forged_row_fields)]),
        )
        .unwrap()
        .await;
    assert!(stale_resurrect.is_ok(), "{stale_resurrect:?}");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        server
            .root()
            .get_at::<dyn HostDispatch>(&host_key("fileStorage@worker-a"))
            .is_none(),
        "stale announce version must not resurrect withdrawn inbound service"
    );

    conn_a.close(SessionError::Transport("done".into()));
    peer_b.shutdown().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test]
async fn revoking_reconnecting_and_tightening_policy_for_peer_a_leaves_peer_b_uninterrupted() {
    let scratch = ScratchDir::new("revoke-reconnect");
    let server_base = scratch.path().join("server");
    let local_work = scratch.path().join("local-work");
    let worker_a_gen1_dir = scratch.path().join("worker-a-gen1");
    let worker_a_gen2_dir = scratch.path().join("worker-a-gen2");
    let worker_a_gen3_dir = scratch.path().join("worker-a-gen3");
    let worker_b_dir = scratch.path().join("worker-b");
    for dir in [
        &local_work,
        &worker_a_gen1_dir,
        &worker_a_gen2_dir,
        &worker_a_gen3_dir,
        &worker_b_dir,
    ] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(worker_a_gen1_dir.join("marker.txt"), "worker-a-gen-1").unwrap();
    std::fs::write(worker_a_gen2_dir.join("marker.txt"), "worker-a-gen-2").unwrap();
    std::fs::write(worker_a_gen3_dir.join("marker.txt"), "worker-a-gen-3").unwrap();
    std::fs::write(worker_b_dir.join("marker.txt"), "worker-b-steady").unwrap();

    let token_a = "lifecycle-token-alpha";
    let token_b = "lifecycle-token-beta";
    let bridge_file = server_base.join("bridge.json");
    let initial_policy = default_two_peer_policy(token_a, token_b);
    let bridge_cfg = BridgeConfig {
        listener: BridgeListenerConfig::loopback(([127, 0, 0, 1], 0).into()),
        policy: initial_policy.clone(),
    };
    let server = start_bridge_server(
        &server_base,
        &local_work,
        bridge_cfg,
        Some(bridge_file.clone()),
    )
    .await;
    let bridge_addr = server.bridge_address().unwrap();
    let envs = server.service::<ExecutionEnvironments>().unwrap();
    let mux = server.service::<BridgeMux>().unwrap();
    let target_a = MountTarget::remote("worker-a").unwrap();
    let target_b = MountTarget::remote("worker-b").unwrap();

    let mut peer_a_gen1 = LiveEndpointPeer::connect(
        bridge_addr,
        "/rutis",
        "peer-a",
        "worker-a",
        &worker_a_gen1_dir,
        token_a,
    )
    .await;
    let peer_b = LiveEndpointPeer::connect(
        bridge_addr,
        "/rutis",
        "peer-b",
        "worker-b",
        &worker_b_dir,
        token_b,
    )
    .await;

    envs.wait_target(
        &target_a,
        &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
        WAIT_TIMEOUT,
    )
    .await
    .unwrap();
    envs.wait_target(
        &target_b,
        &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
        WAIT_TIMEOUT,
    )
    .await
    .unwrap();

    let worker_b_events = Arc::new(Mutex::new(Vec::<EnvironmentAvailabilityChanged>::new()));
    let worker_b_events_cb = worker_b_events.clone();
    let watch_target_b = target_b.clone();
    let _availability_guard = server
        .root()
        .on::<EnvironmentAvailabilityChanged>(move |event, _| {
            if event.target == watch_target_b {
                worker_b_events_cb.lock().unwrap().push((*event).clone());
            }
            async { Ok(None) }
        })
        .expect("subscribe EnvironmentAvailabilityChanged");

    let mut enrolled_peer_c = initial_policy.clone();
    enrolled_peer_c.peers.push(EnrolledPeer {
        peer_id: "peer-c".to_owned(),
        target: MountTarget::remote("worker-c").unwrap(),
        role: "restricted".to_owned(),
        credential: PeerCredential::from_bearer_token("lifecycle-token-gamma"),
        revoked: false,
    });
    mux.update_policy(enrolled_peer_c).await.unwrap();
    mux.update_policy(initial_policy.clone()).await.unwrap();

    let cached_probe_on_b =
        wait_host_service_visible(&peer_b.root, "bridgeProbe", WAIT_TIMEOUT).await;
    let pong_before = settle(
        cached_probe_on_b
            .invoke("ping", SessionValue::List(Vec::new()))
            .expect("invoke cached bridgeProbe before tighten"),
    )
    .await
    .unwrap()
    .json()
    .unwrap();
    assert_eq!(pong_before, json!("pong-from-host"));

    let mut peer_a_gen2 = LiveEndpointPeer::connect(
        bridge_addr,
        "/rutis",
        "peer-a",
        "worker-a",
        &worker_a_gen2_dir,
        token_a,
    )
    .await;
    tokio::time::timeout(
        WAIT_TIMEOUT,
        peer_a_gen1
            .close_code
            .wait_for(|code| *code == Some(WS_CLOSE_REPLACED)),
    )
    .await
    .expect("old peer-a gen1 must close with REPLACED (4002)")
    .expect("close code watch");
    peer_a_gen1.shutdown().await;

    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    loop {
        if let Ok(reply) = envs
            .call::<ReadReply>(
                &target_a,
                SERVICE_FILE_STORAGE,
                "read",
                (json!({ "path": worker_a_gen2_dir.join("marker.txt").to_string_lossy() }),),
            )
            .await
            && let Some(data) = reply.data
            && String::from_utf8(data.decode().unwrap()).unwrap() == "worker-a-gen-2"
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for peer-a gen 2 services"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let status_after_reconnect = mux.status();
    let entry_a = status_after_reconnect
        .peers
        .iter()
        .find(|p| p.peer_id == "peer-a")
        .unwrap();
    let entry_b = status_after_reconnect
        .peers
        .iter()
        .find(|p| p.peer_id == "peer-b")
        .unwrap();
    assert_eq!(entry_a.generation, 2);
    assert!(entry_a.connected);
    assert_eq!(entry_b.generation, 1);
    assert!(entry_b.connected);

    let proto = format!("rutis.{ENDPOINT_PROTOCOL}");
    let (spoof_channel, mut spoof_close) =
        dial_bridge_ws(bridge_addr, "/rutis", Some(token_a), Some(&proto))
            .await
            .expect("upgrade with peer-a token");
    let (spoof_tx, _spoof_rx) = watch::channel(PeerOffersState::default());
    let spoof_conn = Connection::open(
        spoof_channel,
        Arc::new(RecordingPeerDispatch {
            offers_services: spoof_tx,
        }),
        Endpoint::rust(PeerId::new("peer-b").unwrap()),
    )
    .unwrap();
    tokio::time::timeout(WAIT_TIMEOUT, spoof_conn.closed())
        .await
        .expect("spoofed PeerId handshake must close");
    let _ = tokio::time::timeout(
        Duration::from_secs(2),
        spoof_close.wait_for(|c| c.is_some()),
    )
    .await;
    assert_eq!(
        mux.status()
            .peers
            .iter()
            .find(|p| p.peer_id == "peer-a")
            .unwrap()
            .generation,
        2,
        "failed spoof handshake must not replace active peer-a gen 2"
    );

    #[cfg(unix)]
    {
        let mut client = RpcClient::connect(&server).await;
        let revoked = client
            .rpc("environments.bridge.revoke", json!({ "peerId": "peer-a" }))
            .await;
        assert!(revoked.get("error").is_none(), "{revoked}");
        assert_eq!(revoked["result"]["applied"], json!(true));
    }
    #[cfg(not(unix))]
    {
        mux.revoke_peer("peer-a").await.unwrap();
    }

    tokio::time::timeout(
        WAIT_TIMEOUT,
        peer_a_gen2
            .close_code
            .wait_for(|code| *code == Some(WS_CLOSE_REJECTED)),
    )
    .await
    .expect("revoked peer-a gen2 must close with REJECTED (4003)")
    .expect("close code watch");
    peer_a_gen2.shutdown().await;

    envs.wait_removed(&target_a, WAIT_TIMEOUT)
        .await
        .expect("revoked worker-a removed from ExecutionEnvironments");

    let persisted = read_bridge_config(&bridge_file).expect("read persisted bridge config");
    assert!(
        persisted
            .policy
            .peers
            .iter()
            .find(|p| p.peer_id == "peer-a")
            .unwrap()
            .revoked
    );

    let rejected_reconnect = dial_bridge_ws(bridge_addr, "/rutis", Some(token_a), Some(&proto))
        .await
        .expect_err("revoked peer-a must be rejected at WS upgrade");
    assert_eq!(rejected_reconnect, StatusCode::FORBIDDEN);
    assert!(mux.rejections(None, None).iter().any(|entry| {
        entry.peer_id.as_deref() == Some("peer-a")
            && entry.direction == FilterDirection::TransportAuth
            && entry.reason == FilterDenialReason::PeerRevoked
    }));

    let read_b_during_revoke: ReadReply = envs
        .call(
            &target_b,
            SERVICE_FILE_STORAGE,
            "read",
            (json!({ "path": worker_b_dir.join("marker.txt").to_string_lossy() }),),
        )
        .await
        .expect("peer-b stays uninterrupted during peer-a revocation");
    assert_eq!(
        String::from_utf8(read_b_during_revoke.data.unwrap().decode().unwrap()).unwrap(),
        "worker-b-steady"
    );
    assert_eq!(
        mux.status()
            .peers
            .iter()
            .find(|p| p.peer_id == "peer-b")
            .unwrap()
            .generation,
        1
    );

    let mut tightened = initial_policy.clone();
    tightened
        .roles
        .get_mut("observer")
        .unwrap()
        .outbound
        .allow_services
        .clear();
    #[cfg(unix)]
    {
        let mut client = RpcClient::connect(&server).await;
        let updated = client
            .rpc(
                "environments.bridge.policy.set",
                json!({ "policy": tightened }),
            )
            .await;
        assert!(updated.get("error").is_none(), "{updated}");
    }
    #[cfg(not(unix))]
    {
        mux.update_policy(tightened).await.unwrap();
    }

    let stale_grant_err = match cached_probe_on_b.invoke("ping", SessionValue::List(Vec::new())) {
        Err(error) => error,
        Ok(value) => settle(value).await.expect_err(
            "previously cached outbound reference must be rejected after policy tightening",
        ),
    };
    assert_eq!(stale_grant_err.code(), Some(BRIDGE_FILTER_DENIED_CODE));
    assert_eq!(
        stale_grant_err.data().unwrap()["reason"],
        json!("default_deny")
    );

    let withdraw_deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while peer_b
        .root
        .get_at::<dyn HostDispatch>(&host_key("bridgeProbe"))
        .is_some()
    {
        assert!(
            tokio::time::Instant::now() < withdraw_deadline,
            "timed out waiting for tightened bridgeProbe withdrawal on peer-b"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let mut reallowed = initial_policy.clone();
    reallowed.peers[0].revoked = false;
    mux.update_policy(reallowed).await.unwrap();
    let reallowed_probe =
        wait_host_service_visible(&peer_b.root, "bridgeProbe", WAIT_TIMEOUT).await;
    let pong_again = settle(
        reallowed_probe
            .invoke("ping", SessionValue::List(Vec::new()))
            .expect("re-allowed bridgeProbe works"),
    )
    .await
    .unwrap()
    .json()
    .unwrap();
    assert_eq!(pong_again, json!("pong-from-host"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&bridge_file)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "persisted bridge config must be 0600");
    }

    let read_b_after_policy: ReadReply = envs
        .call(
            &target_b,
            SERVICE_FILE_STORAGE,
            "read",
            (json!({ "path": worker_b_dir.join("marker.txt").to_string_lossy() }),),
        )
        .await
        .expect("peer-b inbound services stay healthy after outbound tightening");
    assert_eq!(
        String::from_utf8(read_b_after_policy.data.unwrap().decode().unwrap()).unwrap(),
        "worker-b-steady"
    );

    let peer_a_gen3 = LiveEndpointPeer::connect(
        bridge_addr,
        "/rutis",
        "peer-a",
        "worker-a",
        &worker_a_gen3_dir,
        token_a,
    )
    .await;
    envs.wait_target(
        &target_a,
        &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
        WAIT_TIMEOUT,
    )
    .await
    .expect("re-enrolled peer-a mounts as generation 3");
    let read_a_gen3: ReadReply = envs
        .call(
            &target_a,
            SERVICE_FILE_STORAGE,
            "read",
            (json!({ "path": worker_a_gen3_dir.join("marker.txt").to_string_lossy() }),),
        )
        .await
        .unwrap();
    assert_eq!(
        String::from_utf8(read_a_gen3.data.unwrap().decode().unwrap()).unwrap(),
        "worker-a-gen-3"
    );
    assert_eq!(
        mux.status()
            .peers
            .iter()
            .find(|p| p.peer_id == "peer-a")
            .unwrap()
            .generation,
        3
    );
    assert!(
        worker_b_events.lock().unwrap().is_empty(),
        "unaffected peer-b must not flap across peer-a lifecycle or policy updates: {:?}",
        *worker_b_events.lock().unwrap()
    );

    peer_a_gen3.shutdown().await;
    peer_b.shutdown().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test]
async fn transport_auth_and_bridge_policy_validation_fail_closed() {
    let scratch = ScratchDir::new("auth-validate");
    let server_base = scratch.path().join("server");
    let local_work = scratch.path().join("local-work");
    std::fs::create_dir_all(&local_work).unwrap();

    let non_loopback = BridgeListenerConfig::loopback(([0, 0, 0, 0], 8443).into());
    assert!(matches!(
        non_loopback.validate(),
        Err(BridgeListenerError::TlsRequiredForNonLoopback { .. })
    ));

    for bad_path in [
        "/rutis/*",
        "/rutis/{*rest}",
        "/rutis/{id}",
        "/rutis/:id",
        "/rutis?token=1",
        "/rutis#frag",
        "/rutis//ws",
        "rutis",
    ] {
        let bad_listener = BridgeListenerConfig {
            path: bad_path.to_owned(),
            ..BridgeListenerConfig::loopback(([127, 0, 0, 1], 0).into())
        };
        assert!(
            matches!(
                bad_listener.validate(),
                Err(BridgeListenerError::InvalidPath { .. })
            ),
            "expected InvalidPath for {bad_path:?}"
        );
    }
    let valid_static_path = BridgeListenerConfig {
        path: "/v1/bridge-ws".to_owned(),
        ..BridgeListenerConfig::loopback(([127, 0, 0, 1], 0).into())
    };
    assert!(valid_static_path.validate().is_ok());

    let local_id = PeerId::new("dim-bridge-host").unwrap();
    let valid = default_two_peer_policy("tok-a", "tok-b");
    assert!(ValidatedBridgePolicy::compile(valid.clone(), Some(&local_id)).is_ok());

    let wildcard_server_cfg = BridgeConfig {
        listener: BridgeListenerConfig {
            path: "/rutis/*".to_owned(),
            ..BridgeListenerConfig::loopback(([127, 0, 0, 1], 0).into())
        },
        policy: valid.clone(),
    };
    let bad_route_base = scratch.path().join("bad-route-server");
    let bad_route_err = try_start_bridge_server(
        &bad_route_base,
        &local_work,
        wildcard_server_cfg,
        None,
        Arc::new(EchoModel),
    )
    .await
    .err()
    .expect("wildcard bridge path must fail startup before announcing readiness");
    assert!(
        matches!(bad_route_err, ServerError::Configuration(_)),
        "expected ServerError::Configuration, got {bad_route_err:?}"
    );

    let mut dup_target = valid.clone();
    dup_target.peers[1].target = MountTarget::remote("worker-a").unwrap();
    assert!(matches!(
        ValidatedBridgePolicy::compile(dup_target, Some(&local_id)),
        Err(BridgePolicyError::DuplicateTarget { .. })
    ));

    let mut local_target = valid.clone();
    local_target.peers[0].target = MountTarget::Local;
    assert!(matches!(
        ValidatedBridgePolicy::compile(local_target, Some(&local_id)),
        Err(BridgePolicyError::LocalTargetForbidden { .. })
    ));

    let mut dup_cred = valid.clone();
    dup_cred.peers[1].credential = dup_cred.peers[0].credential.clone();
    assert!(matches!(
        ValidatedBridgePolicy::compile(dup_cred, Some(&local_id)),
        Err(BridgePolicyError::DuplicateCredential { .. })
    ));

    let mut wildcard_outbound = valid.clone();
    wildcard_outbound
        .roles
        .get_mut("observer")
        .unwrap()
        .outbound
        .allow_services
        .insert("fileStorage@*".to_owned());
    assert!(matches!(
        ValidatedBridgePolicy::compile(wildcard_outbound, Some(&local_id)),
        Err(BridgePolicyError::OutboundWildcardForbidden { .. })
    ));

    let mut self_peer = valid.clone();
    self_peer.peers[0].peer_id = "dim-bridge-host".to_owned();
    assert!(matches!(
        ValidatedBridgePolicy::compile(self_peer, Some(&local_id)),
        Err(BridgePolicyError::PeerMatchesLocalId { .. })
    ));

    let mut unknown_role = valid.clone();
    unknown_role.peers[0].role = "missing-role".to_owned();
    assert!(matches!(
        ValidatedBridgePolicy::compile(unknown_role, Some(&local_id)),
        Err(BridgePolicyError::UnknownRole { .. })
    ));

    let bridge_cfg = BridgeConfig {
        listener: BridgeListenerConfig::loopback(([127, 0, 0, 1], 0).into()),
        policy: valid,
    };
    let server = start_bridge_server(&server_base, &local_work, bridge_cfg, None).await;
    let bridge_addr = server.bridge_address().unwrap();
    let proto = format!("rutis.{ENDPOINT_PROTOCOL}");

    let missing_auth = dial_bridge_ws(bridge_addr, "/rutis", None, Some(&proto))
        .await
        .expect_err("missing auth must fail with 401");
    assert_eq!(missing_auth, StatusCode::UNAUTHORIZED);

    let wrong_token = dial_bridge_ws(bridge_addr, "/rutis", Some("wrong-secret"), Some(&proto))
        .await
        .expect_err("wrong bearer token must fail with 403");
    assert_eq!(wrong_token, StatusCode::FORBIDDEN);

    let wrong_proto = dial_bridge_ws(bridge_addr, "/rutis", Some("tok-a"), Some("rutis.999"))
        .await
        .expect_err("wrong subprotocol must fail with 400");
    assert_eq!(wrong_proto, StatusCode::BAD_REQUEST);

    let cert_der = b"sample-client-cert-der-bytes";
    let cert_policy = BridgePolicy {
        roles: BTreeMap::from([(
            "restricted".to_owned(),
            PeerRolePolicy::execution_endpoint(),
        )]),
        peers: vec![EnrolledPeer {
            peer_id: "cert-peer".to_owned(),
            target: MountTarget::remote("cert-worker").unwrap(),
            role: "restricted".to_owned(),
            credential: PeerCredential::from_cert_der(cert_der),
            revoked: false,
        }],
    };
    let compiled_cert =
        ValidatedBridgePolicy::compile(cert_policy, Some(&local_id)).expect("valid cert policy");
    let cert_digest = dim_app_server::connection::links::bridge::sha256_bytes(cert_der);
    use dim_app_server::connection::links::bridge::{CredentialAuthResult, PresentedCredentials};
    assert!(matches!(
        compiled_cert.authenticate(PresentedCredentials {
            bearer_token: None,
            client_cert_sha256: Some(cert_digest),
        }),
        CredentialAuthResult::Authenticated { ref peer_id, .. }
            if peer_id.as_str() == "cert-peer"
    ));

    let missing_tls_cfg = BridgeConfig {
        listener: BridgeListenerConfig {
            bind: ([0, 0, 0, 0], 8443).into(),
            tls: Some(BridgeTlsConfig {
                certificate_path: scratch.path().join("rotated-missing-cert.pem"),
                key_path: scratch.path().join("rotated-missing-key.pem"),
                client_ca_path: None,
            }),
            ..BridgeListenerConfig::loopback(([127, 0, 0, 1], 8443).into())
        },
        policy: default_two_peer_policy("tls-tok-a", "tls-tok-b"),
    };
    let tls_cfg_path = scratch.path().join("tls-bridge.json");
    write_bridge_config(&tls_cfg_path, &missing_tls_cfg)
        .expect("write_bridge_config uses schema validation so missing cert files do not block");
    assert!(matches!(
        missing_tls_cfg.validate(Some(&local_id)),
        Err(BridgeConfigError::Listener(
            BridgeListenerError::TlsRead { .. }
        ))
    ));

    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test]
async fn outbound_provider_swap_enforces_live_plugin_denylist_and_shutdown_is_bounded() {
    let scratch = ScratchDir::new("swap-and-shutdown");
    let server_base = scratch.path().join("server");
    let local_work = scratch.path().join("local-work");
    let worker_b_dir = scratch.path().join("worker-b");
    std::fs::create_dir_all(&local_work).unwrap();
    std::fs::create_dir_all(&worker_b_dir).unwrap();

    let token_a = "swap-token-alpha";
    let token_b = "swap-token-beta";
    let mut policy = default_two_peer_policy(token_a, token_b);
    let observer = policy.roles.get_mut("observer").unwrap();
    observer
        .outbound
        .allow_services
        .insert("swappableProbe".to_owned());
    observer
        .outbound
        .deny_plugins
        .insert("EvilSwapPlugin".to_owned());

    let bridge_cfg = BridgeConfig {
        listener: BridgeListenerConfig {
            handshake_timeout_ms: 10_000,
            ..BridgeListenerConfig::loopback(([127, 0, 0, 1], 0).into())
        },
        policy,
    };
    let server = start_bridge_server(&server_base, &local_work, bridge_cfg, None).await;
    let bridge_addr = server.bridge_address().unwrap();
    let mux = server.service::<BridgeMux>().unwrap();

    let good_fiber = server.root().plugin(GoodSwapPlugin);
    wait_fiber_active(&good_fiber).await;

    let peer_b = LiveEndpointPeer::connect(
        bridge_addr,
        "/rutis",
        "peer-b",
        "worker-b",
        &worker_b_dir,
        token_b,
    )
    .await;

    let cached_swap = wait_host_service_visible(&peer_b.root, "swappableProbe", WAIT_TIMEOUT).await;
    let before = settle(
        cached_swap
            .invoke("ping", SessionValue::List(Vec::new()))
            .expect("invoke swappableProbe from GoodSwapPlugin"),
    )
    .await
    .unwrap()
    .json()
    .unwrap();
    assert_eq!(before, json!("from-good-plugin"));

    let _ = good_fiber.dispose().await;
    let removed_deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    while server
        .root()
        .get_at::<dyn HostDispatch>(&host_key("swappableProbe"))
        .is_some()
    {
        assert!(tokio::time::Instant::now() < removed_deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let evil_fiber = server.root().plugin(EvilSwapPlugin);
    wait_fiber_active(&evil_fiber).await;

    let swap_err = match cached_swap.invoke("ping", SessionValue::List(Vec::new())) {
        Err(error) => error,
        Ok(value) => settle(value)
            .await
            .expect_err("cached outbound callback must fail when provider swaps to denied plugin"),
    };
    assert_eq!(swap_err.code(), Some(BRIDGE_FILTER_DENIED_CODE));
    assert_eq!(
        swap_err.data().unwrap()["reason"],
        json!("plugin_denylisted")
    );
    assert!(mux.rejections(None, None).iter().any(|entry| {
        entry.peer_id.as_deref() == Some("peer-b")
            && entry.service.as_deref() == Some("swappableProbe")
            && entry.plugin.as_deref() == Some("EvilSwapPlugin")
            && entry.reason == FilterDenialReason::PluginDenylisted
    }));

    let proto = format!("rutis.{ENDPOINT_PROTOCOL}");
    let (_stalled_ws_channel, _stalled_ws_close) =
        dial_bridge_ws(bridge_addr, "/rutis", Some(token_a), Some(&proto))
            .await
            .expect("open authenticated WS stuck mid-handshake");
    let _stalled_raw_tcp = tokio::net::TcpStream::connect(bridge_addr)
        .await
        .expect("open raw half-open TCP socket on bridge port");
    tokio::time::sleep(Duration::from_millis(50)).await;

    server.shutdown();
    tokio::time::timeout(Duration::from_secs(4), server.join())
        .await
        .expect("server shutdown must not stall on live peers, mid-handshake WS, or raw TCP")
        .expect("server exited cleanly");

    peer_b.shutdown().await;
}

#[cfg(unix)]
struct ScriptedSingleToolModel {
    call: Mutex<Option<(String, Value)>>,
}

#[cfg(unix)]
impl ModelDriver for ScriptedSingleToolModel {
    fn invoke(
        &self,
        _: Arc<ModelRequest>,
        _: ModelConnection,
        _: tokio_util::sync::CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let next = self.call.lock().unwrap().take();
        let chunks: Vec<Result<ModelChunk, HostError>> = match next {
            Some((name, input)) => {
                let message_id = format!("msg-{}", Uuid::new_v4());
                let call_id = format!("call-{}", Uuid::new_v4());
                vec![
                    Ok(ModelChunk::MessageStart {
                        message_id: message_id.clone(),
                    }),
                    Ok(ModelChunk::ToolStart {
                        id: call_id.clone(),
                        name: name.clone(),
                    }),
                    Ok(ModelChunk::ToolUse(ToolCall {
                        id: call_id,
                        name,
                        input: serde_json::from_value(input).unwrap_or_default(),
                    })),
                    Ok(ModelChunk::MessageStop {
                        message_id,
                        reason: ModelStopReason::ToolUse,
                    }),
                ]
            }
            None => {
                let message_id = format!("done-{}", Uuid::new_v4());
                vec![
                    Ok(ModelChunk::MessageStart {
                        message_id: message_id.clone(),
                    }),
                    Ok(ModelChunk::Text("started".into())),
                    Ok(ModelChunk::TextEnd),
                    Ok(ModelChunk::MessageStop {
                        message_id,
                        reason: ModelStopReason::EndTurn,
                    }),
                ]
            }
        };
        Box::pin(async move { Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream) })
    }
}

#[cfg(unix)]
struct PidKillGuard(Option<i32>);

#[cfg(unix)]
impl Drop for PidKillGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.0.take() {
            let _ = std::process::Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status();
        }
    }
}

#[cfg(unix)]
fn unix_process_alive(pid: i32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn graceful_shutdown_keeps_mounted_relay_alive_to_kill_remote_command() {
    let scratch = ScratchDir::new("graceful-cmd-kill");
    let server_base = scratch.path().join("server");
    let local_work = scratch.path().join("local-work");
    let worker_a_dir = scratch.path().join("worker-a");
    std::fs::create_dir_all(&local_work).unwrap();
    std::fs::create_dir_all(&worker_a_dir).unwrap();
    let pid_file = worker_a_dir.join("bg-sleeper.pid");

    let token_a = "shutdown-cmd-token-alpha";
    let token_b = "shutdown-cmd-token-beta";
    let bridge_cfg = BridgeConfig {
        listener: BridgeListenerConfig::loopback(([127, 0, 0, 1], 0).into()),
        policy: default_two_peer_policy(token_a, token_b),
    };
    let sleeper_cmd = format!(
        "printf '%s' \"$$\" > '{}' && exec sleep 60",
        pid_file.display()
    );
    let model = Arc::new(ScriptedSingleToolModel {
        call: Mutex::new(Some((
            "exec".to_owned(),
            json!({
                "command": sleeper_cmd,
                "title": "Remote sleeper",
                "runInBackground": true,
                "timeoutMs": 60000
            }),
        ))),
    });
    let server = try_start_bridge_server(&server_base, &local_work, bridge_cfg, None, model)
        .await
        .expect("start bridge app server");
    let bridge_addr = server.bridge_address().unwrap();
    let envs = server.service::<ExecutionEnvironments>().unwrap();
    let target_a = MountTarget::remote("worker-a").unwrap();

    let peer_a = LiveEndpointPeer::connect(
        bridge_addr,
        "/rutis",
        "peer-a",
        "worker-a",
        &worker_a_dir,
        token_a,
    )
    .await;
    if let Err(error) = envs
        .wait_target(
            &target_a,
            &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
            WAIT_TIMEOUT,
        )
        .await
    {
        let mux_status = server.service::<BridgeMux>().map(|mux| mux.status());
        let peer_session_state = peer_a.session.watch().borrow().clone();
        let peer_close_code = *peer_a.close_code.borrow();
        let targets = envs.targets();
        let services = envs.available_services(&target_a);
        let online = envs.is_online(&target_a);
        let unhealthy = envs.is_unhealthy(&target_a);
        panic!(
            "worker-a mounted: {error:?} | peer_session={peer_session_state:?} peer_close_code={peer_close_code:?} targets={targets:?} services={services:?} online={online} unhealthy={unhealthy} mux={mux_status:?}"
        );
    }

    let mut client = RpcClient::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "envs": ["worker-a"],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    assert!(created.get("error").is_none(), "{created}");
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();

    let submitted = client
        .rpc(
            "session.submit",
            json!({
                "sessionId": session_id,
                "branchId": "main",
                "text": "start background sleeper"
            }),
        )
        .await;
    assert!(submitted.get("error").is_none(), "{submitted}");
    let idle = client
        .rpc(
            "session.idle",
            json!({ "sessionId": session_id, "branchId": "main" }),
        )
        .await;
    assert!(idle.get("error").is_none(), "{idle}");

    let sleeper_pid: i32 = {
        let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
        loop {
            if let Ok(raw) = std::fs::read_to_string(&pid_file)
                && let Ok(pid) = raw.trim().parse::<i32>()
            {
                break pid;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for background remote sleeper PID file"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    };
    let mut pid_guard = PidKillGuard(Some(sleeper_pid));
    assert!(
        unix_process_alive(sleeper_pid),
        "remote background sleeper {sleeper_pid} must be alive before server shutdown"
    );

    server.shutdown();
    tokio::time::timeout(WAIT_TIMEOUT, server.join())
        .await
        .expect("graceful server shutdown timed out")
        .expect("graceful server shutdown succeeded");

    let killed_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while unix_process_alive(sleeper_pid) {
        assert!(
            tokio::time::Instant::now() < killed_deadline,
            "remote command {sleeper_pid} survived graceful shutdown while endpoint stayed up"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    pid_guard.0 = None;

    peer_a.shutdown().await;
}

#[tokio::test]
async fn audit_log_bounds_oversized_rejections_and_credential_rotation_blocks_stalled_handshake() {
    let scratch = ScratchDir::new("audit-and-cred-rot");
    let server_base = scratch.path().join("server");
    let local_work = scratch.path().join("local-work");
    let worker_a_dir = scratch.path().join("worker-a");
    std::fs::create_dir_all(&local_work).unwrap();
    std::fs::create_dir_all(&worker_a_dir).unwrap();

    let token_a_old = "rotate-token-alpha-v1";
    let token_a_new = "rotate-token-alpha-v2";
    let token_b = "rotate-token-beta";
    let initial_policy = default_two_peer_policy(token_a_old, token_b);
    let bridge_cfg = BridgeConfig {
        listener: BridgeListenerConfig::loopback(([127, 0, 0, 1], 0).into()),
        policy: initial_policy.clone(),
    };
    let server = start_bridge_server(&server_base, &local_work, bridge_cfg, None).await;
    let bridge_addr = server.bridge_address().unwrap();
    let mux = server.service::<BridgeMux>().unwrap();
    let envs = server.service::<ExecutionEnvironments>().unwrap();
    let proto = format!("rutis.{ENDPOINT_PROTOCOL}");

    let (stalled_channel, mut stalled_close) =
        dial_bridge_ws(bridge_addr, "/rutis", Some(token_a_old), Some(&proto))
            .await
            .expect("old bearer token authenticates before rotation");

    let mut rotated_policy = initial_policy.clone();
    rotated_policy.peers[0].credential = PeerCredential::from_bearer_token(token_a_new);
    mux.update_policy(rotated_policy).await.unwrap();

    let (offers_tx, _offers_rx) = watch::channel(PeerOffersState::default());
    let stalled_conn = Connection::open(
        stalled_channel,
        Arc::new(RecordingPeerDispatch {
            offers_services: offers_tx,
        }),
        Endpoint::rust(PeerId::new("peer-a").unwrap()),
    )
    .expect("complete stalled handshake after rotation");
    tokio::time::timeout(
        WAIT_TIMEOUT,
        stalled_close.wait_for(|code| *code == Some(WS_CLOSE_REJECTED)),
    )
    .await
    .expect("stalled old-credential handshake must close with REJECTED (4003)")
    .expect("close code watch");
    tokio::time::timeout(WAIT_TIMEOUT, stalled_conn.closed())
        .await
        .expect("stalled connection closed");
    let status_after_reject = mux.status();
    let peer_a_status = status_after_reject
        .peers
        .iter()
        .find(|peer| peer.peer_id == "peer-a")
        .unwrap();
    assert!(!peer_a_status.connected);
    assert_eq!(peer_a_status.generation, 0);
    assert!(mux.rejections(None, None).iter().any(|entry| {
        entry.peer_id.as_deref() == Some("peer-a")
            && entry.direction == FilterDirection::TransportAuth
            && entry.reason == FilterDenialReason::CredentialChanged
    }));

    let (conn_a_new, _) = connect_raw_peer(bridge_addr, "/rutis", "peer-a", token_a_new).await;
    let huge_service = format!("{}@worker-b", "界".repeat(20_000));
    let huge_plugin = format!("Evil-{}", "🚀".repeat(16_000));
    let huge_method = "m".repeat(65_536);
    let dummy_cb = || SessionValue::callback(|_| Ok(SessionValue::Data(json!("noop"))));

    for seq in 1..=20u64 {
        let announce_err = conn_a_new
            .invoke_async(
                "",
                "services.announce",
                announce_payload(&huge_service, &huge_plugin, seq, dummy_cb()),
            )
            .await
            .expect_err("oversized cross-target announce must be denied");
        assert_eq!(announce_err.code(), Some(BRIDGE_FILTER_DENIED_CODE));
        assert!(announce_err.to_string().len() <= 1024);

        let direct_err = conn_a_new
            .invoke_async(&huge_service, &huge_method, SessionValue::List(Vec::new()))
            .await
            .expect_err("oversized direct invoke must be denied");
        assert_eq!(direct_err.code(), Some(BRIDGE_FILTER_DENIED_CODE));
        assert!(direct_err.to_string().len() <= 1024);
    }

    let entries = mux.rejections(None, None);
    assert!(entries.len() >= 40);
    for entry in &entries {
        if let Some(service) = &entry.service {
            assert!(service.len() <= 256, "service len {}", service.len());
        }
        if let Some(plugin) = &entry.plugin {
            assert!(plugin.len() <= 256, "plugin len {}", plugin.len());
        }
        if let Some(method) = &entry.method {
            assert!(method.len() <= 256, "method len {}", method.len());
        }
        assert!(
            entry.detail.len() <= 512,
            "detail len {}",
            entry.detail.len()
        );
    }
    assert!(
        mux.audit().retained_bytes() <= 256 * 1024,
        "retained audit bytes must stay within budget: {}",
        mux.audit().retained_bytes()
    );

    conn_a_new.close(SessionError::Transport("done".into()));
    let live_peer_a = LiveEndpointPeer::connect(
        bridge_addr,
        "/rutis",
        "peer-a",
        "worker-a",
        &worker_a_dir,
        token_a_new,
    )
    .await;
    envs.wait_target(
        &MountTarget::remote("worker-a").unwrap(),
        &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
        WAIT_TIMEOUT,
    )
    .await
    .expect("rotated token mounts cleanly");

    live_peer_a.shutdown().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test]
async fn tls_and_mtls_multiplexing_enforces_client_cert_pin_and_bearer_auth() {
    let scratch = ScratchDir::new("tls-mtls-mux");
    let server_base = scratch.path().join("server");
    let local_work = scratch.path().join("local-work");
    let worker_cert_dir = scratch.path().join("worker-cert");
    let worker_bearer_dir = scratch.path().join("worker-bearer");
    for dir in [&local_work, &worker_cert_dir, &worker_bearer_dir] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(worker_cert_dir.join("marker.txt"), "from-mtls-cert-peer").unwrap();
    std::fs::write(worker_bearer_dir.join("marker.txt"), "from-tls-bearer-peer").unwrap();

    let tls_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("websocket_link_tls");
    let ca_pem = tls_dir.join("ca.pem");
    let server_pem = tls_dir.join("server.pem");
    let server_key = tls_dir.join("server-key.pem");
    let client_pem = tls_dir.join("client.pem");
    let client_key = tls_dir.join("client-key.pem");
    let other_client_pem = tls_dir.join("other-client.pem");
    let other_client_key = tls_dir.join("other-client-key.pem");

    let client_cert_bytes = std::fs::read(&client_pem).expect("read client.pem");
    let client_cert_der = CertificateDer::pem_slice_iter(&client_cert_bytes)
        .next()
        .expect("client cert present")
        .expect("valid client cert DER");

    let bearer_secret = "tls-multiplex-bearer-secret";
    let policy = BridgePolicy {
        roles: BTreeMap::from([(
            "restricted".to_owned(),
            PeerRolePolicy::execution_endpoint(),
        )]),
        peers: vec![
            EnrolledPeer {
                peer_id: "cert-peer".to_owned(),
                target: MountTarget::remote("worker-cert").unwrap(),
                role: "restricted".to_owned(),
                credential: PeerCredential::from_cert_der(client_cert_der.as_ref()),
                revoked: false,
            },
            EnrolledPeer {
                peer_id: "bearer-peer".to_owned(),
                target: MountTarget::remote("worker-bearer").unwrap(),
                role: "restricted".to_owned(),
                credential: PeerCredential::from_bearer_token(bearer_secret),
                revoked: false,
            },
        ],
    };
    let bridge_cfg = BridgeConfig {
        listener: BridgeListenerConfig {
            tls: Some(BridgeTlsConfig {
                certificate_path: server_pem,
                key_path: server_key,
                client_ca_path: Some(ca_pem.clone()),
            }),
            ..BridgeListenerConfig::loopback(([127, 0, 0, 1], 0).into())
        },
        policy,
    };
    let server = start_bridge_server(&server_base, &local_work, bridge_cfg, None).await;
    let bridge_addr = server.bridge_address().unwrap();
    let envs = server.service::<ExecutionEnvironments>().unwrap();
    let proto = format!("rutis.{ENDPOINT_PROTOCOL}");

    let unpinned_err = dial_bridge_wss(
        bridge_addr,
        "/rutis",
        &ca_pem,
        Some((&other_client_pem, &other_client_key)),
        None,
        &proto,
    )
    .await
    .expect_err("unpinned CA-signed client cert must fail with 403");
    assert_eq!(unpinned_err, StatusCode::FORBIDDEN);

    let bad_bearer_err = dial_bridge_wss(
        bridge_addr,
        "/rutis",
        &ca_pem,
        None,
        Some("wrong-tls-bearer"),
        &proto,
    )
    .await
    .expect_err("wrong bearer over TLS must fail with 403");
    assert_eq!(bad_bearer_err, StatusCode::FORBIDDEN);

    let (cert_ch, cert_close) = dial_bridge_wss(
        bridge_addr,
        "/rutis",
        &ca_pem,
        Some((&client_pem, &client_key)),
        None,
        &proto,
    )
    .await
    .expect("pinned mTLS client cert connects without bearer header");
    let cert_peer = LiveEndpointPeer::connect_channel(
        cert_ch,
        cert_close,
        "cert-peer",
        "worker-cert",
        &worker_cert_dir,
    )
    .await;

    let (bearer_ch, bearer_close) = dial_bridge_wss(
        bridge_addr,
        "/rutis",
        &ca_pem,
        None,
        Some(bearer_secret),
        &proto,
    )
    .await
    .expect("bearer peer connects over same TLS multiplexed port");
    let bearer_peer = LiveEndpointPeer::connect_channel(
        bearer_ch,
        bearer_close,
        "bearer-peer",
        "worker-bearer",
        &worker_bearer_dir,
    )
    .await;

    let target_cert = MountTarget::remote("worker-cert").unwrap();
    let target_bearer = MountTarget::remote("worker-bearer").unwrap();
    envs.wait_target(
        &target_cert,
        &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
        WAIT_TIMEOUT,
    )
    .await
    .expect("worker-cert mounted over mTLS");
    envs.wait_target(
        &target_bearer,
        &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
        WAIT_TIMEOUT,
    )
    .await
    .expect("worker-bearer mounted over TLS");

    let cert_read: ReadReply = envs
        .call(
            &target_cert,
            SERVICE_FILE_STORAGE,
            "read",
            (json!({ "path": worker_cert_dir.join("marker.txt").to_string_lossy() }),),
        )
        .await
        .expect("read from mTLS worker-cert");
    assert_eq!(
        String::from_utf8(cert_read.data.unwrap().decode().unwrap()).unwrap(),
        "from-mtls-cert-peer"
    );

    let bearer_read: ReadReply = envs
        .call(
            &target_bearer,
            SERVICE_FILE_STORAGE,
            "read",
            (json!({ "path": worker_bearer_dir.join("marker.txt").to_string_lossy() }),),
        )
        .await
        .expect("read from TLS bearer worker-bearer");
    assert_eq!(
        String::from_utf8(bearer_read.data.unwrap().decode().unwrap()).unwrap(),
        "from-tls-bearer-peer"
    );

    cert_peer.shutdown().await;
    bearer_peer.shutdown().await;
    server.shutdown();
    server.join().await.unwrap();
}
