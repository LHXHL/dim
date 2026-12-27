use dim_agent_capabilities::methods::RpcError;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, ErrorKind, FiberState, FiberView};
use rutis::{Ctx, Error, Plugin};
use rutis_bridge::{Channel, Close, PeerId, Session, catalog_key, channel::Closer, pipe::framed};
use std::sync::{Arc, Mutex};

pub(crate) type Ended = Box<dyn FnOnce() + Send>;

pub(crate) struct UiLeaves {
    ctx: Ctx,
}

pub(crate) struct LeafSpec {
    pub ui_id: String,
    pub address: String,
}

impl UiLeaves {
    pub async fn start(&self, spec: LeafSpec, ended: Ended) -> Result<FiberView, RpcError> {
        let peer = PeerId::new(spec.ui_id.clone()).map_err(leaf_failed)?;
        let view = self.ctx.plugin(UiLeaf {
            name: format!("UiLeaf#{}", spec.ui_id),
            peer,
            address: spec.address,
            ended: Mutex::new(Some(ended)),
        });
        match (&view).await {
            Ok(()) => Ok(view),
            Err(error) => {
                let _ = view.dispose().await;
                Err(leaf_failed(error))
            }
        }
    }
}

struct UiLeaf {
    name: String,
    peer: PeerId,
    address: String,
    ended: Mutex<Option<Ended>>,
}

impl DynPlugin for UiLeaf {
    fn name(&self) -> &str {
        &self.name
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, Result<Effect, Error>> {
        Box::pin(async move {
            let channel = dial(&self.address)
                .await
                .map_err(|error| failed(format!("cannot reach the leaf: {error}")))?;
            let isolated = ctx.isolate(catalog_key(), &self.name);
            let greeted = Session::handshake(&isolated, channel)
                .await
                .map_err(|error| failed(format!("the leaf did not greet: {error}")))?;
            if greeted.id() != self.peer.as_str() {
                return Err(failed(format!(
                    "the leaf greeted as {}, not {}",
                    greeted.id(),
                    self.peer
                )));
            }
            let session = isolated.plugin(greeted);
            (&session)
                .await
                .map_err(|error| failed(format!("the leaf session did not start: {error}")))?;
            let ended = self.ended.lock().expect("ui leaf").take();
            let mut state = session.watch();
            let watcher = tokio::spawn(async move {
                let _ = state
                    .wait_for(|s| matches!(s.state, FiberState::Disposed | FiberState::Failed))
                    .await;
                if let Some(ended) = ended {
                    ended();
                }
            });
            Ok(Effect::Disposer(Box::new(move || {
                watcher.abort();
                Ok(())
            })))
        })
    }
}

async fn dial(address: &str) -> std::io::Result<Channel> {
    if let Some(rest) = address.strip_prefix("tcp:") {
        let (host, token) = rest.split_once('#').ok_or_else(|| incompatible(address))?;
        let stream = tokio::net::TcpStream::connect(host).await?.into_std()?;
        stream.set_nonblocking(false)?;
        stream.set_nodelay(true)?;
        let mut writer = stream.try_clone()?;
        use std::io::Write;
        writeln!(writer, "{token}")?;
        let reader = stream.try_clone()?;
        let closer = Arc::new(TcpCloser(stream.try_clone()?));
        return Ok(framed(reader, stream, closer));
    }
    #[cfg(unix)]
    if let Some(path) = address.strip_prefix("unix:") {
        let stream = tokio::net::UnixStream::connect(path).await?.into_std()?;
        stream.set_nonblocking(false)?;
        let reader = stream.try_clone()?;
        let closer = Arc::new(UnixCloser(stream.try_clone()?));
        return Ok(framed(reader, stream, closer));
    }
    Err(incompatible(address))
}

fn incompatible(address: &str) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        format!("not a UI leaf address: {address}"),
    )
}

struct TcpCloser(std::net::TcpStream);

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

#[derive(Default)]
pub(crate) struct UiHostPlugin;

impl Plugin for UiHostPlugin {
    type Deps = ();

    fn name(&self) -> &str {
        "UiHost"
    }

    async fn apply(&self, ctx: &Ctx, (): ()) -> rutis::Result {
        let host = crate::ui::host::UiHost::new(UiLeaves { ctx: ctx.clone() });
        ctx.provide_as::<crate::ui::host::UiHost>(host.clone())?;
        ctx.effect(move || async move {
            host.close_all().await;
            Ok(())
        })?;
        Ok(())
    }
}

fn failed(message: String) -> Error {
    Error::from(ErrorKind::PluginFailed(message.into()))
}

pub(crate) fn leaf_failed(message: impl std::fmt::Display) -> RpcError {
    RpcError::app(-32000, "ui_leaf_failed", message.to_string())
}
