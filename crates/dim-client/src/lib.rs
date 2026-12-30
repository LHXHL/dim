pub mod callback;
pub mod configuration;
pub mod portable;
pub mod question;
pub mod upload;
pub mod window;
pub mod wire;

pub use portable::{
    MAX_PORTABLE_ARCHIVE_BYTES, PORTABLE_ARCHIVE_VERSION, PortableSessionArchive,
    SessionExportRequest, SessionExportResult, SessionImportRequest, SessionImportResult,
};

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T> = std::result::Result<T, Error>;
#[cfg(any(windows, test))]
mod bridge;
#[cfg(windows)]
pub mod pipe;

use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{collections::VecDeque, io, path::PathBuf};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

const FRAME_LIMIT: usize = 16 * 1024 * 1024;
const CLOSED: &str = "App Server connection closed; the submitted input may have been accepted. Resume the session instead of resending automatically";

#[derive(Debug)]
struct Disconnected;
impl std::fmt::Display for Disconnected {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(CLOSED)
    }
}
impl std::error::Error for Disconnected {}

fn disconnected() -> Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, Disconnected).into()
}

#[cfg(windows)]
fn is_disconnected(error: &Error) -> bool {
    error
        .downcast_ref::<io::Error>()
        .and_then(io::Error::get_ref)
        .is_some_and(|inner| inner.downcast_ref::<Disconnected>().is_some())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Hello {
    instance_id: String,
    server_version: String,
    #[serde(default)]
    build_id: Option<String>,
    protocol_version: u32,
    features: Vec<String>,
    daemon_profile: DaemonProfile,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum DaemonProfile {
    Product,
    Configured {
        #[serde(rename = "modelConfigSha256")]
        model_config_sha256: String,
    },
    Mock,
}

#[derive(Debug, Deserialize)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
    pub data: Option<Value>,
}

#[derive(Debug)]
pub struct RequestTooLarge;
impl std::fmt::Display for RequestTooLarge {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("App Server request exceeds 16 MiB after JSON encoding")
    }
}
impl std::error::Error for RequestTooLarge {}
impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} (RPC {}", self.message, self.code)?;
        if let Some(code) = self
            .data
            .as_ref()
            .and_then(|data| data.get("appError"))
            .and_then(Value::as_str)
        {
            write!(f, ", {code}")?;
        }
        write!(f, ")")
    }
}
impl std::error::Error for RpcError {}
pub fn app_error(error: &crate::Error) -> Option<&str> {
    error
        .downcast_ref::<RpcError>()?
        .data
        .as_ref()?
        .get("appError")?
        .as_str()
}

pub fn is_verified_local_approval(env: Option<&str>, environments_supported: bool) -> bool {
    match env {
        Some(target) => target == "local",
        None => !environments_supported,
    }
}

fn invalid_params(error: &crate::Error) -> bool {
    error
        .downcast_ref::<RpcError>()
        .is_some_and(|refusal| refusal.code == -32602 && app_error(error) == Some("invalid_params"))
}

#[derive(Debug)]
pub enum Message {
    Response {
        id: u64,
        result: std::result::Result<Value, RpcError>,
    },
    Notice {
        method: String,
        params: Value,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandshakeConfig {
    pub profile: Option<DaemonProfile>,
    pub client_kind: &'static str,
    pub client_name: &'static str,
    pub protocol_version: u32,
}

impl From<&HandshakeConfig> for HandshakeConfig {
    fn from(config: &HandshakeConfig) -> Self {
        config.clone()
    }
}

#[derive(Clone, Debug)]
pub struct ConnectionConfig {
    pub endpoint: PathBuf,
    pub server: Server,
    pub profile: Option<DaemonProfile>,
    pub client_kind: &'static str,
    pub client_name: &'static str,
    pub protocol_version: u32,
}

impl ConnectionConfig {
    pub fn handshake(&self) -> HandshakeConfig {
        HandshakeConfig {
            profile: self.profile.clone(),
            client_kind: self.client_kind,
            client_name: self.client_name,
            protocol_version: self.protocol_version,
        }
    }
}

impl From<&ConnectionConfig> for HandshakeConfig {
    fn from(config: &ConnectionConfig) -> Self {
        config.handshake()
    }
}

impl From<ConnectionConfig> for HandshakeConfig {
    fn from(config: ConnectionConfig) -> Self {
        Self {
            profile: config.profile,
            client_kind: config.client_kind,
            client_name: config.client_name,
            protocol_version: config.protocol_version,
        }
    }
}

pub struct Client {
    config: ConnectionConfig,
    local_transport: bool,
    read: BufReader<Box<dyn AsyncRead + Unpin + Send>>,
    write: Box<dyn AsyncWrite + Unpin + Send>,
    next_id: u64,
    frame: Vec<u8>,
    pub notices: VecDeque<Message>,
    features: Vec<String>,
    #[cfg(windows)]
    bridge: Option<bridge::Bridge>,
    instance_id: String,
    server_version: String,
    build_id: Option<String>,
}
impl Client {
    fn from_parts(
        config: ConnectionConfig,
        local_transport: bool,
        read: impl AsyncRead + Unpin + Send + 'static,
        write: impl AsyncWrite + Unpin + Send + 'static,
        #[cfg(windows)] bridge: Option<bridge::Bridge>,
    ) -> Self {
        Self {
            config,
            local_transport,
            read: BufReader::new(Box::new(read)),
            write: Box::new(write),
            next_id: 0,
            frame: Vec::new(),
            notices: VecDeque::new(),
            features: Vec::new(),
            instance_id: String::new(),
            server_version: String::new(),
            build_id: None,
            #[cfg(windows)]
            bridge,
        }
    }

    pub fn from_io(
        read: impl AsyncRead + Unpin + Send + 'static,
        write: impl AsyncWrite + Unpin + Send + 'static,
        config: impl Into<HandshakeConfig>,
    ) -> Self {
        let handshake = config.into();
        let config = ConnectionConfig {
            endpoint: PathBuf::new(),
            server: Server {
                program: PathBuf::new(),
                embedded: false,
            },
            profile: handshake.profile,
            client_kind: handshake.client_kind,
            client_name: handshake.client_name,
            protocol_version: handshake.protocol_version,
        };
        Self::from_parts(
            config,
            false,
            read,
            write,
            #[cfg(windows)]
            None,
        )
    }

    pub async fn open(config: &ConnectionConfig, _starting: bool) -> io::Result<Self> {
        let endpoint = &config.endpoint;
        #[cfg(windows)]
        let _server = &config.server;
        #[cfg(unix)]
        let stream = {
            use std::os::unix::fs::FileTypeExt;
            use std::os::unix::fs::MetadataExt;
            let metadata = std::fs::symlink_metadata(endpoint)?;
            let owned_socket =
                metadata.file_type().is_socket() && metadata.uid() == unsafe { libc::geteuid() };
            if !owned_socket || metadata.mode() & 0o077 != 0 {
                return Err(io::Error::new(
                    if _starting && owned_socket {
                        io::ErrorKind::WouldBlock
                    } else {
                        io::ErrorKind::PermissionDenied
                    },
                    "Daemon endpoint must be a private socket owned by the current user",
                ));
            }
            let stream = tokio::net::UnixStream::connect(endpoint).await?;
            if stream.peer_cred()?.uid() != unsafe { libc::geteuid() } {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Daemon belongs to a different user",
                ));
            }
            stream
        };
        #[cfg(windows)]
        let (read, write, bridge) = {
            let mut command = tokio::process::Command::new(&_server.program);
            command
                .args(_server.subcommand())
                .arg("--connect-pipe")
                .arg(endpoint);
            let (stdout, stdin, bridge) = bridge::Bridge::connect(command).await?;
            (stdout, stdin, bridge)
        };
        #[cfg(unix)]
        let (read, write) = tokio::io::split(stream);
        Ok(Self::from_parts(
            config.clone(),
            true,
            read,
            write,
            #[cfg(windows)]
            Some(bridge),
        ))
    }

    pub async fn send(&mut self, method: &str, params: Value) -> Result<u64> {
        self.next_id += 1;
        let id = self.next_id;
        let mut bytes = serde_json::to_vec(
            &json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}),
        )?;
        if bytes.len() > FRAME_LIMIT {
            return Err(RequestTooLarge.into());
        }
        bytes.push(b'\n');
        self.write.write_all(&bytes).await?;
        self.write.flush().await?;
        Ok(id)
    }

    async fn receive(&mut self) -> Result<Message> {
        match Self::read_message(&mut self.read, &mut self.frame).await {
            Err(error) => {
                #[cfg(windows)]
                if is_disconnected(&error)
                    && let Some(bridge) = &mut self.bridge
                {
                    return Err(bridge.close_error(error).await);
                }
                Err(error)
            }
            message => message,
        }
    }

    async fn read_message(
        read: &mut (impl tokio::io::AsyncBufRead + Unpin),
        frame: &mut Vec<u8>,
    ) -> Result<Message> {
        loop {
            let buffer = read.fill_buf().await?;
            if buffer.is_empty() {
                return Err(disconnected());
            }
            let end = buffer.iter().position(|byte| *byte == b'\n');
            let size = end.map_or(buffer.len(), |index| index + 1);
            if frame.len() + size > FRAME_LIMIT {
                return Err("App Server frame exceeds 16 MiB".into());
            }
            frame.extend_from_slice(&buffer[..size]);
            read.consume(size);
            if end.is_some() {
                break;
            }
        }
        fn response_result<'de, D: serde::Deserializer<'de>>(
            deserializer: D,
        ) -> std::result::Result<Option<Value>, D::Error> {
            Value::deserialize(deserializer).map(Some)
        }
        #[derive(Deserialize)]
        struct Envelope {
            jsonrpc: String,
            id: Option<u64>,
            #[serde(default, deserialize_with = "response_result")]
            result: Option<Value>,
            error: Option<RpcError>,
            method: Option<String>,
            params: Option<Value>,
        }
        let message: Envelope = serde_json::from_slice(&std::mem::take(frame))
            .map_err(|_| "Invalid App Server JSON-RPC frame")?;
        if message.jsonrpc != "2.0" {
            return Err("Unsupported App Server envelope".into());
        }
        match (
            message.id,
            message.result,
            message.error,
            message.method,
            message.params,
        ) {
            (Some(id), Some(result), None, None, None) => Ok(Message::Response {
                id,
                result: Ok(result),
            }),
            (Some(id), None, Some(error), None, None) => Ok(Message::Response {
                id,
                result: Err(error),
            }),
            (None, None, None, Some(method), Some(params)) => {
                Ok(Message::Notice { method, params })
            }
            _ => Err("Invalid App Server response identity".into()),
        }
    }

    pub fn supports(&self, methods: &[&str]) -> bool {
        methods
            .iter()
            .all(|method| self.features.iter().any(|feature| feature == method))
    }

    pub fn next_buffered(&mut self) -> Option<Message> {
        self.notices.pop_front()
    }

    pub async fn next(&mut self) -> Result<Message> {
        if let Some(message) = self.notices.pop_front() {
            return Ok(message);
        }
        self.receive().await
    }

    pub async fn rpc(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.send(method, params).await?;
        self.response(id).await
    }

    pub async fn response(&mut self, id: u64) -> Result<Value> {
        if let Some(index) = self.notices.iter().position(
            |message| matches!(message, Message::Response { id: queued, .. } if *queued == id),
        ) {
            let Some(Message::Response { result, .. }) = self.notices.remove(index) else {
                unreachable!("matched a response");
            };
            return result.map_err(Into::into);
        }
        loop {
            match self.receive().await? {
                Message::Response {
                    id: received,
                    result,
                } if received == id => return result.map_err(Into::into),
                message @ Message::Notice { .. } => self.notices.push_back(message),
                message @ Message::Response { id: received, .. } if received <= self.next_id => {
                    self.notices.push_back(message)
                }
                _ => return Err("Unexpected App Server response identity".into()),
            }
        }
    }

    pub async fn typed<T: DeserializeOwned>(&mut self, method: &str, params: Value) -> Result<T> {
        let value = self.rpc(method, params).await?;
        serde_json::from_value(value).map_err(|_| format!("Invalid {method} response").into())
    }

    pub async fn hello(&mut self) -> Result<String> {
        self.hello_with_features(&[]).await
    }

    pub async fn hello_with_features(&mut self, features: &[&str]) -> Result<String> {
        let id = self.greet_with_features(features).await?;
        match self.response(id).await {
            Ok(reply) => self.complete_hello(reply),
            Err(error) if invalid_params(&error) => {
                let id = self.greet_without_features().await?;
                let reply = self.response(id).await?;
                self.complete_hello(reply)
            }
            Err(error) => Err(error),
        }
    }

    pub async fn greet(&mut self) -> Result<u64> {
        self.greet_with(true, &[]).await
    }

    pub async fn greet_with_features(&mut self, features: &[&str]) -> Result<u64> {
        self.greet_with(true, features).await
    }

    pub async fn greet_without_features(&mut self) -> Result<u64> {
        self.greet_with(false, &[]).await
    }

    async fn greet_with(&mut self, features: bool, extra: &[&str]) -> Result<u64> {
        let version = self.config.protocol_version;
        let params = if features {
            let mut declared = vec![
                dim_agent_types::MCP_IDENTITY_FEATURE,
                dim_agent_types::APPROVAL_TOOL_FEATURE,
                dim_agent_types::APPROVAL_GRANT_FEATURE,
                dim_agent_types::APPROVAL_TURN_FEATURE,
            ];
            declared.extend_from_slice(extra);
            json!({
                "protocolVersion": version,
                "clientKind": self.config.client_kind,
                "clientName": self.config.client_name,
                "features": declared
            })
        } else {
            json!({"protocolVersion":version,"clientKind":self.config.client_kind,"clientName":self.config.client_name})
        };
        self.send("hello", params).await
    }

    pub fn complete_hello(&mut self, value: Value) -> Result<String> {
        let version = self.config.protocol_version;
        let hello: Hello =
            serde_json::from_value(value).map_err(|_| "Invalid hello response".to_owned())?;
        if hello.protocol_version != version
            || hello.instance_id.is_empty()
            || hello.server_version.is_empty()
            || !hello
                .features
                .iter()
                .any(|feature| feature == "session.create")
            || !hello
                .features
                .iter()
                .any(|feature| feature == "session.history")
        {
            return Err("Incompatible daemon; use an isolated --home or explicitly restart the daemon you own".into());
        }
        if self
            .config
            .profile
            .as_ref()
            .is_some_and(|profile| &hello.daemon_profile != profile)
        {
            return Err("Existing daemon uses a different model profile; use a separate --home for --model-config".into());
        }
        self.features = hello.features;
        self.instance_id = hello.instance_id;
        self.server_version = hello.server_version;
        self.build_id = hello.build_id;
        Ok(self.server_version.clone())
    }

    pub fn offers(&self, feature: &str) -> bool {
        self.features.iter().any(|offered| offered == feature)
    }

    pub fn features(&self) -> &[String] {
        &self.features
    }
    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }
    pub fn server_version(&self) -> &str {
        &self.server_version
    }
    pub fn build_id(&self) -> Option<&str> {
        self.build_id.as_deref()
    }
    pub async fn connect(config: &ConnectionConfig) -> Result<Self> {
        let mut client = Self::open(config, false).await?;
        client.hello().await?;
        Ok(client)
    }

    pub async fn connect_with_features(
        config: &ConnectionConfig,
        features: &[&str],
    ) -> Result<Self> {
        let mut client = Self::open(config, false).await?;
        client.hello_with_features(features).await?;
        Ok(client)
    }

    pub async fn connect_io(
        read: impl AsyncRead + Unpin + Send + 'static,
        write: impl AsyncWrite + Unpin + Send + 'static,
        config: impl Into<HandshakeConfig>,
    ) -> Result<Self> {
        let mut client = Self::from_io(read, write, config);
        client.hello().await?;
        Ok(client)
    }

    pub async fn connect_io_with_features(
        read: impl AsyncRead + Unpin + Send + 'static,
        write: impl AsyncWrite + Unpin + Send + 'static,
        config: impl Into<HandshakeConfig>,
        features: &[&str],
    ) -> Result<Self> {
        let mut client = Self::from_io(read, write, config);
        client.hello_with_features(features).await?;
        Ok(client)
    }

    pub fn handshake_config(&self) -> HandshakeConfig {
        self.config.handshake()
    }

    pub fn connection_config(&self) -> &ConnectionConfig {
        &self.config
    }

    pub(crate) fn local_connection_config(&self) -> Option<&ConnectionConfig> {
        self.local_transport.then_some(&self.config)
    }

    pub async fn wait_closed(&mut self) -> Result<()> {
        loop {
            let buffer = self.read.fill_buf().await?;
            if buffer.is_empty() {
                break;
            }
            let size = buffer.len();
            self.read.consume(size);
        }
        #[cfg(windows)]
        if let Some(bridge) = &mut self.bridge {
            bridge.wait_closed().await?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct Server {
    pub program: std::path::PathBuf,
    pub embedded: bool,
}

impl Server {
    pub fn subcommand(&self) -> &'static [&'static str] {
        if self.embedded { &["app-server"] } else { &[] }
    }
}
