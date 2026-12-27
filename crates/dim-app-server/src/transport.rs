pub(crate) mod upload;

use crate::{
    ServerConfig,
    connection::control::{ProcessActivity, ProcessFault},
    connection::outbound::MAX_FRAME_BYTES,
    connection::{ConnectionHub, Entry, Reader, Writer},
    storage::SqliteStorage,
};
use axum::{
    Router,
    extract::{State as AxumState, ws::WebSocketUpgrade},
    response::IntoResponse,
    routing::get,
};
use dim_agent_runtime::Names;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, ErrorKind, Key, TypeKey};
use rutis::{Ctx, Error};
use std::{io, net::SocketAddr, path::PathBuf, sync::Arc};
use tokio::{net::TcpListener, task::JoinSet};
use tokio_util::sync::CancellationToken;

#[cfg(unix)]
use {
    std::path::Path,
    tokio::net::{UnixListener, UnixStream},
};

#[cfg(windows)]
const PIPE_REBIND_RETRY_BUDGET: std::time::Duration = std::time::Duration::from_millis(500);
#[cfg(windows)]
const PIPE_REBIND_POLL: std::time::Duration = std::time::Duration::from_millis(10);

#[cfg(windows)]
async fn pipe_bind_first(
    name: &str,
) -> io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
    let deadline = tokio::time::Instant::now() + PIPE_REBIND_RETRY_BUDGET;
    loop {
        match dim_client::pipe::bind(name, true) {
            Ok(server) => return Ok(server),
            Err(error)
                if error.kind() == io::ErrorKind::PermissionDenied
                    && tokio::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(PIPE_REBIND_POLL).await;
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(unix)]
struct SocketFile {
    path: PathBuf,
    dev: u64,
    inode: u64,
    _lock: std::fs::File,
}
#[cfg(unix)]
impl Drop for SocketFile {
    fn drop(&mut self) {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        if std::fs::symlink_metadata(&self.path).is_ok_and(|m| {
            m.file_type().is_socket() && m.dev() == self.dev && m.ino() == self.inode
        }) {
            let _ = std::fs::remove_file(&self.path);
        }
        let _ = self._lock.unlock();
    }
}
#[cfg(unix)]
async fn unix_bind(
    path: &Path,
    probe_timeout: std::time::Duration,
) -> io::Result<(UnixListener, SocketFile)> {
    use std::{
        fs::{OpenOptions, TryLockError},
        os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    };
    if let Some(parent) = path.parent()
        && !parent.exists()
    {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(parent)?;
    }
    if let Some(parent) = path.parent() {
        let metadata = std::fs::metadata(parent)?;
        if !metadata.is_dir() || metadata.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "socket directory must be private (0700)",
            ));
        }
    }
    let mut lock_name = path.as_os_str().to_owned();
    lock_name.push(".lock");
    let lock_path = PathBuf::from(lock_name);
    match std::fs::symlink_metadata(&lock_path) {
        Ok(metadata) if !metadata.file_type().is_file() => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "socket lock path must be a regular file",
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&lock_path)?;
    let held = lock.metadata()?;
    let current = std::fs::symlink_metadata(&lock_path)?;
    if !current.file_type().is_file() || current.dev() != held.dev() || current.ino() != held.ino()
    {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "socket lock changed while opening",
        ));
    }
    lock.try_lock().map_err(|error| match error {
        TryLockError::WouldBlock => io::Error::new(
            io::ErrorKind::AddrInUse,
            "socket endpoint is owned by another server",
        ),
        TryLockError::Error(error) => error,
    })?;
    match std::fs::symlink_metadata(path) {
        Ok(previous) => {
            if !previous.file_type().is_socket() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "socket endpoint path is not a socket",
                ));
            }
            match tokio::time::timeout(probe_timeout, UnixStream::connect(path)).await {
                Ok(Err(error)) if error.kind() == io::ErrorKind::ConnectionRefused => {}
                Ok(Err(error)) => return Err(error),
                Ok(Ok(_)) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AddrInUse,
                        "socket endpoint is still accepting connections",
                    ));
                }
                Err(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "socket liveness probe timed out",
                    ));
                }
            }
            let current = std::fs::symlink_metadata(path)?;
            if !current.file_type().is_socket()
                || current.dev() != previous.dev()
                || current.ino() != previous.ino()
            {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "socket endpoint changed during the liveness probe",
                ));
            }
            std::fs::remove_file(path)?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let listener = UnixListener::bind(path)?;
    let metadata = std::fs::symlink_metadata(path)?;
    let owned = SocketFile {
        path: path.to_owned(),
        dev: metadata.dev(),
        inode: metadata.ino(),
        _lock: lock,
    };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok((listener, owned))
}

pub struct ListenAddresses {
    unix_path: Option<PathBuf>,
    pipe_name: Option<String>,
    websocket_address: Option<SocketAddr>,
}

#[cfg(feature = "testing")]
impl ListenAddresses {
    pub fn for_test(
        unix_path: Option<PathBuf>,
        pipe_name: Option<String>,
        websocket_address: Option<SocketAddr>,
    ) -> Self {
        Self {
            unix_path,
            pipe_name,
            websocket_address,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BoundAddresses {
    pub unix_path: Option<String>,
    pub pipe_name: Option<String>,
    pub websocket_address: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum ListenAddressesError {
    #[error("{message}")]
    InvalidPath { message: String },
}

#[rutis::service]
impl ListenAddresses {
    pub fn read(&self) -> std::result::Result<BoundAddresses, ListenAddressesError> {
        let unix_path = match &self.unix_path {
            Some(path) => Some(path.to_str().map(str::to_owned).ok_or_else(|| {
                ListenAddressesError::InvalidPath {
                    message: format!("unix socket path is not UTF-8: {}", path.display()),
                }
            })?),
            None => None,
        };
        Ok(BoundAddresses {
            unix_path,
            pipe_name: self.pipe_name.clone(),
            websocket_address: self.websocket_address.map(|address| address.to_string()),
        })
    }
}

pub(crate) struct TransportPlugin {
    config: Arc<ServerConfig>,
    hub: Key<ConnectionHub>,
    control: Key<ProcessActivity>,
    storage: Option<Key<SqliteStorage>>,
}
impl TransportPlugin {
    pub fn new(names: &Names<'_>, config: Arc<ServerConfig>) -> rutis::Result<Self> {
        Ok(Self {
            hub: names.key()?,
            control: names.key()?,
            storage: config
                .database_path
                .is_some()
                .then(|| names.key::<SqliteStorage>())
                .transpose()?,
            config,
        })
    }
}
fn io_failure(error: io::Error) -> Error {
    rutis::Error::from(ErrorKind::PluginFailed(Box::new(error)))
}
impl DynPlugin for TransportPlugin {
    fn name(&self) -> &str {
        "Transport"
    }
    fn injects(&self) -> Vec<TypeKey> {
        let mut keys = vec![self.hub.erase(), self.control.erase()];
        keys.extend(self.storage.as_ref().map(Key::erase));
        keys
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let hub = ctx.require_at(&self.hub)?;
            let control = ctx.require_at(&self.control)?;
            #[cfg(unix)]
            let unix = match &self.config.unix_path {
                Some(path) => Some(
                    unix_bind(path, self.config.hello_timeout)
                        .await
                        .map_err(io_failure)?,
                ),
                None => None,
            };
            #[cfg(windows)]
            let pipe = match &self.config.pipe_name {
                Some(name) => Some(pipe_bind_first(name).await.map_err(io_failure)?),
                None => None,
            };
            let websocket = match self.config.websocket_address {
                Some(address) => Some(TcpListener::bind(address).await.map_err(io_failure)?),
                None => None,
            };
            let addresses = ListenAddresses {
                unix_path: self.config.unix_path.clone(),
                pipe_name: self.config.pipe_name.clone(),
                websocket_address: websocket
                    .as_ref()
                    .map(TcpListener::local_addr)
                    .transpose()
                    .map_err(io_failure)?,
            };
            let stop = CancellationToken::new();
            let mut listeners = JoinSet::new();
            #[cfg(unix)]
            if let Some((listener, owned)) = unix {
                let hub = hub.clone();
                let stop = stop.clone();
                listeners.spawn(async move {
                    let _owned = owned;
                    let closing = || async {
                        tokio::select! {
                            _ = stop.cancelled() => {},
                            _ = hub.control.closing() => {},
                        }
                    };
                    tokio::select! {
                        biased;
                        _ = closing() => return Ok::<_, io::Error>(()),
                        opened = hub.control.activated() => if !opened { return Ok(()) },
                    }
                    loop {
                        let accepted = tokio::select! {
                            biased;
                            _ = closing() => return Ok(()),
                            accepted = listener.accept() => accepted,
                        };
                        let (stream, _) = match accepted {
                            Ok(accepted) => accepted,
                            Err(error) => {
                                tracing::warn!(%error, "Unix accept failed; retrying");
                                let retry =
                                    tokio::time::sleep(std::time::Duration::from_millis(100));
                                tokio::select! {
                                    biased;
                                    _ = closing() => return Ok(()),
                                    _ = retry => {}
                                }
                                continue;
                            }
                        };
                        let (read, write) = tokio::io::split(stream);
                        drop(hub.accept(
                            Reader::Local(tokio::io::BufReader::new(read), Vec::new()),
                            Writer::Local(write),
                            Entry::Local,
                            hub.closing(),
                        ));
                    }
                });
            }
            #[cfg(windows)]
            if let Some(mut listener) = pipe {
                let hub = hub.clone();
                let stop = stop.clone();
                let name = self.config.pipe_name.clone().expect("bound named pipe");
                listeners.spawn(async move {
                    let closing = || async {
                        tokio::select! {
                            _ = stop.cancelled() => {},
                            _ = hub.control.closing() => {},
                        }
                    };
                    tokio::select! {
                        biased;
                        _ = closing() => return Ok::<_, io::Error>(()),
                        opened = hub.control.activated() => if !opened { return Ok(()) },
                    }
                    loop {
                        let accepted = tokio::select! {
                            biased;
                            _ = closing() => return Ok(()),
                            accepted = listener.connect() => accepted,
                        };
                        if let Err(error) = accepted {
                            tracing::warn!(%error, "Named pipe accept failed; retrying");
                            listener = dim_client::pipe::bind(&name, false)?;
                            tokio::select! {
                                biased;
                                _ = closing() => return Ok(()),
                                _ = tokio::time::sleep(std::time::Duration::from_millis(100)) => {},
                            }
                            continue;
                        }
                        let stream = listener;
                        listener = dim_client::pipe::bind(&name, false)?;
                        let (read, write) = tokio::io::split(stream);
                        drop(hub.accept(
                            Reader::Local(tokio::io::BufReader::new(read), Vec::new()),
                            Writer::Local(write),
                            Entry::Local,
                            hub.closing(),
                        ));
                    }
                });
            }
            if let Some(listener) = websocket {
                let hub = hub.clone();
                let stop = stop.clone();
                listeners.spawn(async move {
                    let shutdown = crate::connection::control::closing_token(&hub.control);
                    tokio::select! {
                        biased;
                        _ = stop.cancelled() => return Ok(()),
                        opened = hub.control.activated() => if !opened { return Ok(()) },
                    }
                    let router = Router::new()
                        .route("/ws", get(upgrade))
                        .route("/health", get(health))
                        .with_state(hub);
                    axum::serve(listener, router)
                        .with_graceful_shutdown(async move {
                            tokio::select! {
                                _ = stop.cancelled() => {},
                                _ = shutdown.cancelled() => {},
                            }
                        })
                        .await
                });
            }
            let watch_stop = stop.clone();
            let watcher = tokio::spawn(async move {
                let first = listeners.join_next().await;
                if !watch_stop.is_cancelled() {
                    match first {
                        Some(Ok(Err(error))) => control.fault(ProcessFault::io(error)),
                        Some(Err(error)) => control.fault(ProcessFault::join(error)),
                        _ => {
                            crate::connection::control::request_shutdown(&control, false);
                        }
                    }
                }
                watch_stop.cancel();
                while listeners.join_next().await.is_some() {}
            });
            ctx.effect(move || async move {
                stop.cancel();
                Ok(watcher.await?)
            })?;
            ctx.provide_as::<ListenAddresses>(Arc::new(addresses))?;
            Ok(Effect::Done)
        })
    }
}
async fn health(AxumState(hub): AxumState<Arc<ConnectionHub>>) -> impl IntoResponse {
    if crate::connection::control::is_ready(&hub.control) {
        (axum::http::StatusCode::OK, "ready")
    } else {
        (axum::http::StatusCode::SERVICE_UNAVAILABLE, "closing")
    }
}
async fn upgrade(
    AxumState(hub): AxumState<Arc<ConnectionHub>>,
    ws: WebSocketUpgrade,
) -> axum::response::Response {
    if !crate::connection::control::is_ready(&hub.control) {
        return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    ws.max_message_size(MAX_FRAME_BYTES)
        .max_frame_size(MAX_FRAME_BYTES)
        .on_upgrade(move |socket| async move {
            let (sink, stream) = futures_util::StreamExt::split(socket);
            let closing = hub.closing();
            let _ = hub
                .accept(Reader::Ws(stream), Writer::Ws(sink), Entry::Bare, closing)
                .await;
        })
}
