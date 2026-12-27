use std::sync::{Arc, Mutex};

use rutis::host::{BoxFuture, DynPlugin, Effect, ErrorKind, FiberState};
use rutis::{Ctx, Error};
use rutis_bridge::{Channel, Close, LocalId, PeerId, Session, channel::Closer, pipe::framed};
use serde::Deserialize;
use tokio::sync::oneshot;

use crate::args::Options;

const DAEMON_PEER: &str = "dim-daemon";

pub(crate) struct Leaf {
    pub peer: String,
    pub address: String,
    accept: Accept,
}

impl Leaf {
    pub fn bind(options: &Options) -> crate::Result<Self> {
        #[cfg(debug_assertions)]
        if let Some(code) = std::env::var_os("DIM_TEST_UI_BIND_ERROR")
            .and_then(|value| value.to_str().and_then(|value| value.parse::<i32>().ok()))
        {
            return Err(std::io::Error::from_raw_os_error(code).into());
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        let (accept, address) = Accept::bind(options)?;
        Ok(Self {
            peer: format!("ui-{id}"),
            address,
            accept,
        })
    }

    pub fn node(self, ended: oneshot::Sender<()>) -> LeafNode {
        LeafNode {
            peer: self.peer,
            accept: Mutex::new(Some((self.accept, ended))),
        }
    }
}

pub(crate) struct LeafNode {
    peer: String,
    accept: Mutex<Option<(Accept, oneshot::Sender<()>)>>,
}

impl DynPlugin for LeafNode {
    fn name(&self) -> &str {
        "UiLeaf"
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, Result<Effect, Error>> {
        Box::pin(async move {
            let peer = PeerId::new(self.peer.clone()).map_err(failed)?;
            ctx.provide(LocalId(peer))?;
            let (accept, ended) = self
                .accept
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take()
                .ok_or_else(|| failed("the leaf accepts one connection"))?;
            let ctx = ctx.clone();
            let session = tokio::spawn(async move {
                let Ok(channel) = accept.accept().await else {
                    return;
                };
                let Ok(greeted) = Session::handshake(&ctx, channel).await else {
                    return;
                };
                if greeted.id() != DAEMON_PEER {
                    return;
                }
                let mut state = ctx.plugin(greeted).watch();
                let _ = state
                    .wait_for(|s| matches!(s.state, FiberState::Disposed | FiberState::Failed))
                    .await;
                let _ = ended.send(());
            });
            Ok(Effect::Disposer(Box::new(move || {
                session.abort();
                Ok(())
            })))
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Opened {
    pub ui_id: String,
    pub token: String,
}

fn failed(error: impl std::fmt::Display) -> Error {
    Error::from(ErrorKind::PluginFailed(error.to_string().into()))
}

struct Accept {
    listener: Option<Listener>,
}

enum Listener {
    #[cfg(unix)]
    Unix {
        listener: std::os::unix::net::UnixListener,
        path: std::path::PathBuf,
    },
    #[cfg(not(unix))]
    Tcp {
        listener: std::net::TcpListener,
        token: String,
    },
}

impl Accept {
    #[cfg(unix)]
    fn bind(options: &Options) -> crate::Result<(Self, String)> {
        let home = std::fs::canonicalize(options.home.join("rust"))?;
        let mut attempts = 0;
        let (listener, path) = loop {
            let id = &uuid::Uuid::new_v4().simple().to_string()[..8];
            let path = home.join(format!("ui-{id}"));
            match std::os::unix::net::UnixListener::bind(&path) {
                Ok(listener) => break (listener, path),
                Err(error) if error.kind() == std::io::ErrorKind::AddrInUse && attempts < 3 => {
                    attempts += 1;
                }
                Err(error) => return Err(error.into()),
            }
        };
        let address = format!("unix:{}", path.display());
        Ok((
            Self {
                listener: Some(Listener::Unix { listener, path }),
            },
            address,
        ))
    }

    #[cfg(not(unix))]
    fn bind(_options: &Options) -> crate::Result<(Self, String)> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let token = uuid::Uuid::new_v4().simple().to_string();
        let address = format!("tcp:{}#{token}", listener.local_addr()?);
        Ok((
            Self {
                listener: Some(Listener::Tcp { listener, token }),
            },
            address,
        ))
    }

    async fn accept(mut self) -> std::io::Result<Channel> {
        let listener = self.listener.take().expect("an unaccepted leaf address");
        match listener {
            #[cfg(unix)]
            Listener::Unix { listener, path } => {
                listener.set_nonblocking(true)?;
                let listener = tokio::net::UnixListener::from_std(listener)?;
                let accepted = listener.accept().await;
                let _ = std::fs::remove_file(&path);
                let stream = accepted?.0.into_std()?;
                stream.set_nonblocking(false)?;
                let reader = stream.try_clone()?;
                let closer = Arc::new(UnixCloser(stream.try_clone()?));
                Ok(framed(reader, stream, closer))
            }
            #[cfg(not(unix))]
            Listener::Tcp { listener, token } => {
                use tokio::io::AsyncReadExt;
                listener.set_nonblocking(true)?;
                let listener = tokio::net::TcpListener::from_std(listener)?;
                let (mut stream, _) = listener.accept().await?;
                let mut line = Vec::new();
                while line.len() <= token.len() {
                    let byte = stream.read_u8().await?;
                    if byte == b'\n' {
                        break;
                    }
                    line.push(byte);
                }
                if line != token.as_bytes() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "the leaf token did not match",
                    ));
                }
                let stream = stream.into_std()?;
                stream.set_nonblocking(false)?;
                stream.set_nodelay(true)?;
                let reader = stream.try_clone()?;
                let closer = Arc::new(TcpCloser(stream.try_clone()?));
                Ok(framed(reader, stream, closer))
            }
        }
    }
}

impl Drop for Accept {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(Listener::Unix { path, .. }) = self.listener.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(not(unix))]
struct TcpCloser(std::net::TcpStream);

#[cfg(not(unix))]
impl Closer for TcpCloser {
    fn close(&self, _why: Close) {
        let _ = self.0.shutdown(std::net::Shutdown::Both);
    }
}

#[cfg(unix)]
struct UnixCloser(std::os::unix::net::UnixStream);

#[cfg(unix)]
impl Closer for UnixCloser {
    fn close(&self, _why: Close) {
        let _ = self.0.shutdown(std::net::Shutdown::Both);
    }
}
