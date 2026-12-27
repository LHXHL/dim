use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::extract::connect_info::{ConnectInfo, Connected};
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::serve::{IncomingStream, Listener};
use futures_util::{SinkExt, StreamExt};
use rustls::server::WebPkiClientVerifier;
use rustls::{RootCertStore, ServerConfig as RustlsServerConfig};
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use rutis_bridge::channel::{Channel, ChannelError, Close, Closer, Receiver, Sender};
use rutis_bridge::session::ENDPOINT_PROTOCOL;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::time::{Instant, Sleep};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use super::mux::{BridgeMux, BridgeMuxError};
use super::policy::{PresentedCredentials, sha256_bytes};

const DEFAULT_BRIDGE_PATH: &str = "/rutis";
const DEFAULT_MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_PING_INTERVAL_MS: u64 = 10_000;
const DEFAULT_IDLE_TIMEOUT_MS: u64 = 30_000;
const DEFAULT_HANDSHAKE_TIMEOUT_MS: u64 = 10_000;
const CHANNEL_QUEUE_CAPACITY: usize = 64;
const TLS_ACCEPT_QUEUE_CAPACITY: usize = 128;
const MAX_CONCURRENT_CONNECTIONS: usize = 256;
const MAX_IN_FLIGHT_TLS_HANDSHAKES: usize = 64;
const WS_CLOSE_NORMAL: u16 = 1000;
const WS_CLOSE_GOING_AWAY: u16 = 1001;
const WS_CLOSE_UNSUPPORTED: u16 = 1003;
const WS_CLOSE_INVALID_PAYLOAD: u16 = 1007;
const WS_CLOSE_TOO_BIG: u16 = 1009;
const WS_CLOSE_REPLACED: u16 = 4002;
const WS_CLOSE_REJECTED: u16 = 4003;
const WS_CLOSE_REASON_MAX_BYTES: usize = 123;
const WS_CLOSE_SEND_TIMEOUT: Duration = Duration::from_secs(1);
const BRIDGE_LISTENER_DRAIN_TIMEOUT: Duration = Duration::from_secs(1);

fn default_bridge_path() -> String {
    DEFAULT_BRIDGE_PATH.to_owned()
}

fn default_max_message_bytes() -> usize {
    DEFAULT_MAX_MESSAGE_BYTES
}

fn default_ping_interval_ms() -> u64 {
    DEFAULT_PING_INTERVAL_MS
}

fn default_idle_timeout_ms() -> u64 {
    DEFAULT_IDLE_TIMEOUT_MS
}

fn default_handshake_timeout_ms() -> u64 {
    DEFAULT_HANDSHAKE_TIMEOUT_MS
}

#[derive(Debug, thiserror::Error)]
pub enum BridgeListenerError {
    #[error(
        "bridge listener path {path:?} must be a static path starting with '/' without wildcards, parameters, or whitespace"
    )]
    InvalidPath { path: String },
    #[error("non-loopback bridge listener {bind} requires TLS configuration")]
    TlsRequiredForNonLoopback { bind: SocketAddr },
    #[error("bridge maxMessageBytes must be positive")]
    InvalidMaxMessageBytes,
    #[error("bridge pingIntervalMs must be positive")]
    InvalidPingInterval,
    #[error("bridge idleTimeoutMs ({idle_ms}) must exceed pingIntervalMs ({ping_ms})")]
    InvalidIdleTimeout { ping_ms: u64, idle_ms: u64 },
    #[error("bridge handshakeTimeoutMs must be positive")]
    InvalidHandshakeTimeout,
    #[error("failed reading TLS file {path}: {source}")]
    TlsRead {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("invalid TLS configuration: {detail}")]
    TlsConfig { detail: String },
    #[error("failed binding bridge listener {bind}: {source}")]
    Bind {
        bind: SocketAddr,
        #[source]
        source: io::Error,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BridgeTlsConfig {
    pub certificate_path: PathBuf,
    pub key_path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_ca_path: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BridgeListenerConfig {
    pub bind: SocketAddr,
    #[serde(default = "default_bridge_path")]
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls: Option<BridgeTlsConfig>,
    #[serde(default = "default_max_message_bytes")]
    pub max_message_bytes: usize,
    #[serde(default = "default_ping_interval_ms")]
    pub ping_interval_ms: u64,
    #[serde(default = "default_idle_timeout_ms")]
    pub idle_timeout_ms: u64,
    #[serde(default = "default_handshake_timeout_ms")]
    pub handshake_timeout_ms: u64,
}

impl BridgeListenerConfig {
    pub fn loopback(bind: SocketAddr) -> Self {
        Self {
            bind,
            path: default_bridge_path(),
            tls: None,
            max_message_bytes: default_max_message_bytes(),
            ping_interval_ms: default_ping_interval_ms(),
            idle_timeout_ms: default_idle_timeout_ms(),
            handshake_timeout_ms: default_handshake_timeout_ms(),
        }
    }

    pub fn validate(&self) -> Result<(), BridgeListenerError> {
        if !is_valid_static_route_path(&self.path) {
            return Err(BridgeListenerError::InvalidPath {
                path: self.path.clone(),
            });
        }
        if self.tls.is_none() && !self.bind.ip().is_loopback() {
            return Err(BridgeListenerError::TlsRequiredForNonLoopback { bind: self.bind });
        }
        if self.max_message_bytes == 0 {
            return Err(BridgeListenerError::InvalidMaxMessageBytes);
        }
        if self.ping_interval_ms == 0 {
            return Err(BridgeListenerError::InvalidPingInterval);
        }
        if self.idle_timeout_ms <= self.ping_interval_ms {
            return Err(BridgeListenerError::InvalidIdleTimeout {
                ping_ms: self.ping_interval_ms,
                idle_ms: self.idle_timeout_ms,
            });
        }
        if self.handshake_timeout_ms == 0 {
            return Err(BridgeListenerError::InvalidHandshakeTimeout);
        }
        Ok(())
    }

    pub fn handshake_timeout(&self) -> Duration {
        Duration::from_millis(self.handshake_timeout_ms)
    }

    pub fn ping_interval(&self) -> Duration {
        Duration::from_millis(self.ping_interval_ms)
    }

    pub fn idle_timeout(&self) -> Duration {
        Duration::from_millis(self.idle_timeout_ms)
    }
}

fn is_valid_static_route_path(path: &str) -> bool {
    path.starts_with('/')
        && !path.contains("//")
        && !path.chars().any(|ch| {
            ch.is_whitespace() || ch.is_control() || matches!(ch, '*' | '{' | '}' | ':' | '?' | '#')
        })
}

fn build_bridge_router(path: &str) -> Result<Router<WsHandlerState>, BridgeListenerError> {
    if !is_valid_static_route_path(path) {
        return Err(BridgeListenerError::InvalidPath {
            path: path.to_owned(),
        });
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        Router::new().route(path, get(bridge_ws_upgrade))
    }))
    .map_err(|_| BridgeListenerError::InvalidPath {
        path: path.to_owned(),
    })
}

pub(crate) fn build_tls_acceptor(
    config: &BridgeTlsConfig,
) -> Result<TlsAcceptor, BridgeListenerError> {
    let cert_pem =
        std::fs::read(&config.certificate_path).map_err(|source| BridgeListenerError::TlsRead {
            path: config.certificate_path.clone(),
            source,
        })?;
    let key_pem =
        std::fs::read(&config.key_path).map_err(|source| BridgeListenerError::TlsRead {
            path: config.key_path.clone(),
            source,
        })?;
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(&cert_pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| BridgeListenerError::TlsConfig {
            detail: format!("invalid server certificate PEM: {error}"),
        })?;
    if certs.is_empty() {
        return Err(BridgeListenerError::TlsConfig {
            detail: "server certificate PEM contains no certificates".into(),
        });
    }
    let key = PrivateKeyDer::from_pem_slice(&key_pem).map_err(|error| {
        BridgeListenerError::TlsConfig {
            detail: format!("invalid server private key PEM: {error}"),
        }
    })?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = RustlsServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|error| BridgeListenerError::TlsConfig {
            detail: error.to_string(),
        })?;
    let builder = match &config.client_ca_path {
        Some(ca_path) => {
            let ca_pem = std::fs::read(ca_path).map_err(|source| BridgeListenerError::TlsRead {
                path: ca_path.clone(),
                source,
            })?;
            let ca_certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(&ca_pem)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| BridgeListenerError::TlsConfig {
                    detail: format!("invalid client CA PEM: {error}"),
                })?;
            let mut roots = RootCertStore::empty();
            for cert in ca_certs {
                roots
                    .add(cert)
                    .map_err(|error| BridgeListenerError::TlsConfig {
                        detail: format!("invalid client CA certificate: {error}"),
                    })?;
            }
            let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider)
                .allow_unauthenticated()
                .build()
                .map_err(|error| BridgeListenerError::TlsConfig {
                    detail: error.to_string(),
                })?;
            builder.with_client_cert_verifier(verifier)
        }
        None => builder.with_no_client_auth(),
    };
    let server_config =
        builder
            .with_single_cert(certs, key)
            .map_err(|error| BridgeListenerError::TlsConfig {
                detail: format!("invalid TLS keypair: {error}"),
            })?;
    Ok(TlsAcceptor::from(Arc::new(server_config)))
}

#[derive(Clone, Debug)]
struct PeerTransportInfo {
    remote_addr: SocketAddr,
    client_cert_sha256: Option<[u8; 32]>,
    upgraded: Arc<AtomicBool>,
}

enum BridgeInnerStream {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

struct BridgeStream {
    inner: BridgeInnerStream,
    upgraded: Arc<AtomicBool>,
    pre_upgrade_timeout: Pin<Box<Sleep>>,
    _conn_permit: OwnedSemaphorePermit,
}

impl BridgeStream {
    fn new(
        inner: BridgeInnerStream,
        upgraded: Arc<AtomicBool>,
        pre_upgrade_budget: Duration,
        conn_permit: OwnedSemaphorePermit,
    ) -> Self {
        Self {
            inner,
            upgraded,
            pre_upgrade_timeout: Box::pin(tokio::time::sleep(pre_upgrade_budget)),
            _conn_permit: conn_permit,
        }
    }
}

impl AsyncRead for BridgeStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let read_poll = match &mut this.inner {
            BridgeInnerStream::Plain(stream) => Pin::new(stream).poll_read(cx, buf),
            BridgeInnerStream::Tls(stream) => Pin::new(stream.as_mut()).poll_read(cx, buf),
        };
        if read_poll.is_ready() || this.upgraded.load(Ordering::Acquire) {
            return read_poll;
        }
        if this.pre_upgrade_timeout.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "pre-upgrade HTTP request timed out",
            )));
        }
        Poll::Pending
    }
}

impl AsyncWrite for BridgeStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match &mut self.get_mut().inner {
            BridgeInnerStream::Plain(stream) => Pin::new(stream).poll_write(cx, buf),
            BridgeInnerStream::Tls(stream) => Pin::new(stream.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.get_mut().inner {
            BridgeInnerStream::Plain(stream) => Pin::new(stream).poll_flush(cx),
            BridgeInnerStream::Tls(stream) => Pin::new(stream.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.get_mut().inner {
            BridgeInnerStream::Plain(stream) => Pin::new(stream).poll_shutdown(cx),
            BridgeInnerStream::Tls(stream) => Pin::new(stream.as_mut()).poll_shutdown(cx),
        }
    }
}

enum AcceptMode {
    Plain {
        listener: TcpListener,
        conn_permits: Arc<Semaphore>,
        pre_upgrade_budget: Duration,
    },
    Tls {
        rx: mpsc::Receiver<(BridgeStream, PeerTransportInfo)>,
        stop: CancellationToken,
    },
}

struct BridgeAcceptListener {
    local_addr: SocketAddr,
    mode: AcceptMode,
}

impl Drop for BridgeAcceptListener {
    fn drop(&mut self) {
        if let AcceptMode::Tls { stop, .. } = &self.mode {
            stop.cancel();
        }
    }
}

impl Listener for BridgeAcceptListener {
    type Io = BridgeStream;
    type Addr = PeerTransportInfo;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match &mut self.mode {
            AcceptMode::Plain {
                listener,
                conn_permits,
                pre_upgrade_budget,
            } => loop {
                match TcpListener::accept(listener).await {
                    Ok((stream, remote_addr)) => {
                        let Ok(conn_permit) = conn_permits.clone().try_acquire_owned() else {
                            tracing::warn!(
                                %remote_addr,
                                "bridge listener reached max concurrent connections; dropping socket"
                            );
                            drop(stream);
                            continue;
                        };
                        let _ = stream.set_nodelay(true);
                        let upgraded = Arc::new(AtomicBool::new(false));
                        return (
                            BridgeStream::new(
                                BridgeInnerStream::Plain(stream),
                                upgraded.clone(),
                                *pre_upgrade_budget,
                                conn_permit,
                            ),
                            PeerTransportInfo {
                                remote_addr,
                                client_cert_sha256: None,
                                upgraded,
                            },
                        );
                    }
                    Err(error) => {
                        tracing::warn!(%error, "bridge listener accept error; retrying");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            },
            AcceptMode::Tls { rx, .. } => match rx.recv().await {
                Some(accepted) => accepted,
                None => std::future::pending().await,
            },
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        Ok(PeerTransportInfo {
            remote_addr: self.local_addr,
            client_cert_sha256: None,
            upgraded: Arc::new(AtomicBool::new(false)),
        })
    }
}

impl Connected<IncomingStream<'_, BridgeAcceptListener>> for PeerTransportInfo {
    fn connect_info(target: IncomingStream<'_, BridgeAcceptListener>) -> Self {
        target.remote_addr().clone()
    }
}

#[derive(Clone)]
struct WsHandlerState {
    mux: Arc<BridgeMux>,
    expected_protocol: String,
    max_message_bytes: usize,
    ping_interval: Duration,
    idle_timeout: Duration,
}

pub struct BoundBridgeListener {
    local_addr: SocketAddr,
    tcp: TcpListener,
    tls: Option<TlsAcceptor>,
    router: Router<WsHandlerState>,
    config: BridgeListenerConfig,
}

impl BoundBridgeListener {
    pub async fn bind(config: BridgeListenerConfig) -> Result<Self, BridgeListenerError> {
        config.validate()?;
        let router = build_bridge_router(&config.path)?;
        let tls = match &config.tls {
            Some(tls_cfg) => Some(build_tls_acceptor(tls_cfg)?),
            None => None,
        };
        let tcp =
            TcpListener::bind(config.bind)
                .await
                .map_err(|source| BridgeListenerError::Bind {
                    bind: config.bind,
                    source,
                })?;
        let local_addr = tcp
            .local_addr()
            .map_err(|source| BridgeListenerError::Bind {
                bind: config.bind,
                source,
            })?;
        Ok(Self {
            local_addr,
            tcp,
            tls,
            router,
            config,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub async fn serve(self, mux: Arc<BridgeMux>, stop: CancellationToken) -> io::Result<()> {
        let local_addr = self.local_addr;
        let router = self.router;
        let handshake_timeout = self.config.handshake_timeout();
        let state = WsHandlerState {
            mux: mux.clone(),
            expected_protocol: format!("rutis.{ENDPOINT_PROTOCOL}"),
            max_message_bytes: self.config.max_message_bytes,
            ping_interval: self.config.ping_interval(),
            idle_timeout: self.config.idle_timeout(),
        };

        let conn_permits = Arc::new(Semaphore::new(MAX_CONCURRENT_CONNECTIONS));
        let (listener, tls_task) = match self.tls {
            None => (
                BridgeAcceptListener {
                    local_addr,
                    mode: AcceptMode::Plain {
                        listener: self.tcp,
                        conn_permits,
                        pre_upgrade_budget: handshake_timeout,
                    },
                },
                None,
            ),
            Some(acceptor) => {
                let (tx, rx) = mpsc::channel(TLS_ACCEPT_QUEUE_CAPACITY);
                let tls_stop = stop.child_token();
                let loop_stop = tls_stop.clone();
                let tcp = self.tcp;
                let tls_permits = Arc::new(Semaphore::new(MAX_IN_FLIGHT_TLS_HANDSHAKES));
                let task = tokio::spawn(async move {
                    let handshakes = TaskTracker::new();
                    loop {
                        let accepted = tokio::select! {
                            biased;
                            _ = loop_stop.cancelled() => break,
                            res = tcp.accept() => res,
                        };
                        let (stream, remote_addr) = match accepted {
                            Ok(pair) => pair,
                            Err(error) => {
                                tracing::warn!(%error, "bridge TLS listener accept error");
                                tokio::time::sleep(Duration::from_millis(50)).await;
                                continue;
                            }
                        };
                        let Ok(conn_permit) = conn_permits.clone().try_acquire_owned() else {
                            tracing::warn!(
                                %remote_addr,
                                "bridge TLS listener reached max concurrent connections; dropping socket"
                            );
                            drop(stream);
                            continue;
                        };
                        let Ok(tls_permit) = tls_permits.clone().try_acquire_owned() else {
                            tracing::warn!(
                                %remote_addr,
                                "bridge TLS listener reached max in-flight handshakes; dropping socket"
                            );
                            drop(stream);
                            continue;
                        };
                        let _ = stream.set_nodelay(true);
                        let acceptor = acceptor.clone();
                        let tx = tx.clone();
                        let hs_stop = loop_stop.clone();
                        handshakes.spawn(async move {
                            let _tls_permit = tls_permit;
                            let handshake =
                                tokio::time::timeout(handshake_timeout, acceptor.accept(stream));
                            let accepted = tokio::select! {
                                biased;
                                _ = hs_stop.cancelled() => return,
                                res = handshake => res,
                            };
                            if let Ok(Ok(tls_stream)) = accepted {
                                let client_cert_sha256 = tls_stream
                                    .get_ref()
                                    .1
                                    .peer_certificates()
                                    .and_then(|chain| chain.first())
                                    .map(|leaf| sha256_bytes(leaf.as_ref()));
                                let upgraded = Arc::new(AtomicBool::new(false));
                                let _ = tx
                                    .send((
                                        BridgeStream::new(
                                            BridgeInnerStream::Tls(Box::new(tls_stream)),
                                            upgraded.clone(),
                                            handshake_timeout,
                                            conn_permit,
                                        ),
                                        PeerTransportInfo {
                                            remote_addr,
                                            client_cert_sha256,
                                            upgraded,
                                        },
                                    ))
                                    .await;
                            }
                        });
                    }
                    handshakes.close();
                    handshakes.wait().await;
                });
                (
                    BridgeAcceptListener {
                        local_addr,
                        mode: AcceptMode::Tls { rx, stop: tls_stop },
                    },
                    Some(task),
                )
            }
        };

        let service = router
            .with_state(state)
            .into_make_service_with_connect_info::<PeerTransportInfo>();
        let serve_stop = stop.child_token();
        let mut server_task = tokio::spawn(async move {
            axum::serve(listener, service)
                .with_graceful_shutdown(async move {
                    serve_stop.cancelled().await;
                })
                .await
        });
        let serve_result = tokio::select! {
            result = &mut server_task => match result {
                Ok(inner) => inner,
                Err(error) => Err(io::Error::other(error.to_string())),
            },
            _ = stop.cancelled() => {
                match tokio::time::timeout(BRIDGE_LISTENER_DRAIN_TIMEOUT, &mut server_task).await {
                    Ok(Ok(inner)) => inner,
                    Ok(Err(error)) => Err(io::Error::other(error.to_string())),
                    Err(_) => {
                        server_task.abort();
                        let _ = server_task.await;
                        Ok(())
                    }
                }
            }
        };
        if let Some(task) = tls_task {
            let _ = task.await;
        }
        serve_result
    }
}

async fn bridge_ws_upgrade(
    State(state): State<WsHandlerState>,
    ConnectInfo(transport): ConnectInfo<PeerTransportInfo>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> axum::response::Response {
    if state.mux.is_closing() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "bridge listener is closing",
        )
            .into_response();
    }
    let offered_expected = headers
        .get_all("sec-websocket-protocol")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .any(|proto| proto == state.expected_protocol);
    if !offered_expected {
        return (
            StatusCode::BAD_REQUEST,
            format!("endpoint requires protocol {}", state.expected_protocol),
        )
            .into_response();
    }
    let bearer_token = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    if bearer_token.is_none() && transport.client_cert_sha256.is_none() {
        state.mux.record_missing_credentials();
        return (StatusCode::UNAUTHORIZED, "credentials required").into_response();
    }
    let authenticated = match state.mux.authenticate(PresentedCredentials {
        bearer_token,
        client_cert_sha256: transport.client_cert_sha256,
    }) {
        Ok(peer) => peer,
        Err(BridgeMuxError::Closing) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                "bridge listener is closing",
            )
                .into_response();
        }
        Err(BridgeMuxError::PeerRevoked { .. }) => {
            return (StatusCode::FORBIDDEN, "peer revoked").into_response();
        }
        Err(_) => {
            return (StatusCode::FORBIDDEN, "authentication rejected").into_response();
        }
    };

    let mux = state.mux.clone();
    let max_message_bytes = state.max_message_bytes;
    let ping_interval = state.ping_interval;
    let idle_timeout = state.idle_timeout;
    let protocol = state.expected_protocol.clone();

    transport.upgraded.store(true, Ordering::Release);
    ws.protocols([protocol])
        .max_message_size(max_message_bytes)
        .max_frame_size(max_message_bytes)
        .on_upgrade(move |socket| async move {
            let channel =
                websocket_to_channel(socket, max_message_bytes, ping_interval, idle_timeout);
            mux.spawn_accepted(authenticated, channel, transport.remote_addr);
        })
}

struct WsCloseControl {
    requested: Mutex<Option<(u16, String)>>,
    notify: Notify,
    closed: CancellationToken,
}

impl WsCloseControl {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            requested: Mutex::new(None),
            notify: Notify::new(),
            closed: CancellationToken::new(),
        })
    }

    fn request(&self, code: u16, reason: String) {
        let mut guard = self.requested.lock().unwrap();
        if guard.is_none() {
            *guard = Some((code, reason));
        }
        drop(guard);
        self.closed.cancel();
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

struct WsCloser {
    control: Arc<WsCloseControl>,
}

impl Closer for WsCloser {
    fn close(&self, why: Close) {
        match why {
            Close::Done => self
                .control
                .request(WS_CLOSE_NORMAL, "closed here".to_owned()),
            Close::Replaced => self
                .control
                .request(WS_CLOSE_REPLACED, "replaced by a new connection".to_owned()),
            Close::Rejected(reason) => self.control.request(WS_CLOSE_REJECTED, reason),
        }
    }
}

struct WsSender {
    tx: mpsc::Sender<Vec<u8>>,
    control: Arc<WsCloseControl>,
    max_message_bytes: usize,
}

impl Sender for WsSender {
    fn send(&mut self, message: &[u8]) -> Result<(), ChannelError> {
        if self.control.closed.is_cancelled() {
            return Err(ChannelError::Closed {
                reason: "websocket channel closed".into(),
            });
        }
        if message.len() > self.max_message_bytes {
            let reason = format!(
                "message of {} bytes exceeds limit of {}",
                message.len(),
                self.max_message_bytes
            );
            self.control.request(WS_CLOSE_TOO_BIG, reason.clone());
            return Err(ChannelError::Closed { reason });
        }
        match self.tx.try_send(message.to_vec()) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Closed(_)) => Err(ChannelError::Closed {
                reason: "websocket channel closed".into(),
            }),
            Err(mpsc::error::TrySendError::Full(payload)) => self
                .tx
                .blocking_send(payload)
                .map_err(|_| ChannelError::Closed {
                    reason: "websocket channel closed".into(),
                }),
        }
    }

    fn max_message(&self) -> Option<usize> {
        Some(self.max_message_bytes)
    }
}

struct WsReceiver {
    rx: mpsc::Receiver<Result<Option<Vec<u8>>, ChannelError>>,
}

impl Receiver for WsReceiver {
    fn recv(&mut self) -> Result<Option<Vec<u8>>, ChannelError> {
        match self.rx.blocking_recv() {
            Some(item) => item,
            None => Ok(None),
        }
    }
}

fn truncate_close_reason(reason: &str) -> String {
    let mut end = reason.len().min(WS_CLOSE_REASON_MAX_BYTES);
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    reason[..end].to_owned()
}

fn close_message(code: u16, reason: &str) -> Message {
    Message::Close(Some(CloseFrame {
        code,
        reason: Utf8Bytes::from(truncate_close_reason(reason)),
    }))
}

async fn send_close_frame<S>(sink: &mut S, code: u16, reason: &str)
where
    S: futures_util::Sink<Message> + Unpin,
{
    let _ = tokio::time::timeout(
        WS_CLOSE_SEND_TIMEOUT,
        sink.send(close_message(code, reason)),
    )
    .await;
    let _ = tokio::time::timeout(WS_CLOSE_SEND_TIMEOUT, sink.close()).await;
}

fn websocket_to_channel(
    socket: WebSocket,
    max_message_bytes: usize,
    ping_interval: Duration,
    idle_timeout: Duration,
) -> Channel {
    let control = WsCloseControl::new();
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(CHANNEL_QUEUE_CAPACITY);
    let (in_tx, in_rx) =
        mpsc::channel::<Result<Option<Vec<u8>>, ChannelError>>(CHANNEL_QUEUE_CAPACITY);

    let loop_control = control.clone();
    tokio::spawn(async move {
        let (mut sink, mut stream) = socket.split();
        let mut ticker = tokio::time::interval_at(Instant::now() + ping_interval, ping_interval);
        let mut last_seen = Instant::now();
        let ending: Result<Option<Vec<u8>>, ChannelError> = loop {
            tokio::select! {
                biased;
                (code, reason) = loop_control.wait_requested() => {
                    send_close_frame(&mut sink, code, &reason).await;
                    break Err(ChannelError::Closed { reason });
                }
                outgoing = out_rx.recv() => {
                    let Some(payload) = outgoing else {
                        let pending = loop_control.requested.lock().unwrap().clone();
                        if let Some((code, reason)) = pending {
                            send_close_frame(&mut sink, code, &reason).await;
                            break Err(ChannelError::Closed { reason });
                        }
                        break Ok(None);
                    };
                    let text = match String::from_utf8(payload) {
                        Ok(text) => text,
                        Err(_) => {
                            let reason = "outgoing frame is not UTF-8 text".to_owned();
                            let frame = close_message(WS_CLOSE_INVALID_PAYLOAD, &reason);
                            let _ = sink.send(frame).await;
                            break Err(ChannelError::Closed { reason });
                        }
                    };
                    if let Err(error) = sink.send(Message::Text(Utf8Bytes::from(text))).await {
                        break Err(ChannelError::Closed {
                            reason: format!("websocket send failed: {error}"),
                        });
                    }
                }
                incoming = stream.next() => {
                    last_seen = Instant::now();
                    match incoming {
                        Some(Ok(Message::Text(text))) => {
                            let payload = text.as_bytes().to_vec();
                            let delivered = tokio::select! {
                                biased;
                                (code, reason) = loop_control.wait_requested() => {
                                    send_close_frame(&mut sink, code, &reason).await;
                                    break Err(ChannelError::Closed { reason });
                                }
                                sent = in_tx.send(Ok(Some(payload))) => sent.is_ok(),
                            };
                            if !delivered {
                                break Ok(None);
                            }
                            last_seen = Instant::now();
                        }
                        Some(Ok(Message::Binary(_))) => {
                            let reason = "binary websocket messages are unsupported".to_owned();
                            let _ = sink.send(close_message(WS_CLOSE_UNSUPPORTED, &reason)).await;
                            break Err(ChannelError::Closed { reason });
                        }
                        Some(Ok(Message::Ping(payload))) => {
                            if sink.send(Message::Pong(payload)).await.is_err() {
                                break Err(ChannelError::Closed {
                                    reason: "websocket connection lost".into(),
                                });
                            }
                        }
                        Some(Ok(Message::Pong(_))) => {}
                        Some(Ok(Message::Close(frame))) => {
                            let _ = sink.close().await;
                            break match frame {
                                None => Ok(None),
                                Some(frame) => match frame.code {
                                    WS_CLOSE_NORMAL | WS_CLOSE_GOING_AWAY => Ok(None),
                                    WS_CLOSE_REPLACED => Err(ChannelError::Closed {
                                        reason: "replaced by a new connection".into(),
                                    }),
                                    WS_CLOSE_REJECTED => Err(ChannelError::Rejected {
                                        reason: frame.reason.to_string(),
                                    }),
                                    code => Err(ChannelError::Closed {
                                        reason: format!(
                                            "closed by far end ({code}): {}",
                                            frame.reason
                                        ),
                                    }),
                                },
                            };
                        }
                        Some(Err(error)) => {
                            break Err(ChannelError::Closed {
                                reason: format!("websocket read failed: {error}"),
                            });
                        }
                        None => {
                            break Err(ChannelError::Closed {
                                reason: "websocket connection lost".into(),
                            });
                        }
                    }
                }
                _ = ticker.tick() => {
                    if last_seen.elapsed() > idle_timeout {
                        break Err(ChannelError::Closed {
                            reason: format!(
                                "heartbeat timeout after {}s",
                                idle_timeout.as_secs()
                            ),
                        });
                    }
                    if sink.send(Message::Ping(bytes::Bytes::new())).await.is_err() {
                        break Err(ChannelError::Closed {
                            reason: "websocket connection lost".into(),
                        });
                    }
                }
            }
        };
        loop_control.closed.cancel();
        let _ = in_tx.send(ending).await;
    });

    Channel {
        sender: Box::new(WsSender {
            tx: out_tx,
            control: control.clone(),
            max_message_bytes,
        }),
        receiver: Box::new(WsReceiver { rx: in_rx }),
        closer: Arc::new(WsCloser { control }),
    }
}
