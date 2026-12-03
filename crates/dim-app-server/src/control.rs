use rutis::{Ctx, Plugin};
use serde::{Deserialize, Serialize};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// The process's admission and lifecycle: the publication gate, shutdown
/// intent and its completion, listener faults, and the holds accepted work
/// keeps until it settles.
pub struct ProcessActivity {
    ready: watch::Sender<bool>,
    shutdown: CancellationToken,
    force: AtomicBool,
    fault: Mutex<Option<ProcessFault>>,
    holds: Mutex<Holds>,
    requested: AtomicBool,
    settled: watch::Sender<Option<bool>>,
}

#[derive(Default)]
struct Holds {
    next: u64,
    active: std::collections::BTreeSet<u64>,
}

impl Default for ProcessActivity {
    /// Creates a standalone admission owner whose publication is already complete.
    fn default() -> Self {
        Self::observing(watch::channel(true).0, CancellationToken::new())
    }
}

impl ProcessActivity {
    fn new() -> Self {
        Self::observing(watch::channel(false).0, CancellationToken::new())
    }

    fn observing(ready: watch::Sender<bool>, shutdown: CancellationToken) -> Self {
        let (settled, _) = watch::channel(None);
        Self {
            ready,
            shutdown,
            force: AtomicBool::new(false),
            fault: Mutex::new(None),
            holds: Mutex::new(Holds::default()),
            requested: AtomicBool::new(false),
            settled,
        }
    }
}

/// Opens the publication gate once every required process row is Active.
pub(crate) fn open(activity: &ProcessActivity) {
    activity.ready.send_replace(true);
}

/// Whether the host opened and has not begun closing.
pub(crate) fn is_ready(activity: &ProcessActivity) -> bool {
    *activity.ready.borrow() && !activity.shutdown.is_cancelled()
}

/// Begins shutdown; only the first request is accepted. The caller that does
/// not win reads [`shutdown_requested`] or the face's `shutdown`, which
/// answers `conflict`.
pub(crate) fn request_shutdown(activity: &ProcessActivity, force: bool) -> bool {
    if force {
        if activity.force.swap(true, Ordering::AcqRel) {
            return false;
        }
        activity.requested.store(true, Ordering::Release);
        activity.shutdown.cancel();
        return true;
    }
    if activity.requested.swap(true, Ordering::AcqRel) {
        return false;
    }
    activity.shutdown.cancel();
    true
}

/// Resolves when shutdown has been requested.
pub(crate) async fn shutdown_requested(activity: &ProcessActivity) {
    activity.shutdown.cancelled().await;
}

/// The host's closing signal, for callers that end their own tasks.
pub(crate) fn closing_token(activity: &ProcessActivity) -> CancellationToken {
    activity.shutdown.clone()
}

pub(crate) fn forced(activity: &ProcessActivity) -> bool {
    activity.force.load(Ordering::Acquire)
}

/// Settles every caller waiting on `shutdown` and ends the closing state.
pub(crate) fn settle_shutdown(activity: &ProcessActivity, success: bool) {
    activity.settled.send_replace(Some(success));
}

/// The listener fault that stopped the process, once.
pub(crate) fn take_fault(activity: &ProcessActivity) -> Option<ProcessFault> {
    activity.fault.lock().expect("process fault").take()
}

/// Resolves once the host has settled the shutdown it was asked for.
pub(crate) async fn settled(activity: &ProcessActivity) -> bool {
    let mut settled = activity.settled.subscribe();
    settled
        .wait_for(|success| success.is_some())
        .await
        .map(|success| success.unwrap_or(false))
        .unwrap_or(false)
}

#[rutis::service]
impl ProcessActivity {
    /// Resolves once the host has opened after every required process row
    /// became Active. Resolves false when startup fails or shutdown begins
    /// before that observation. A row reload does not reset it.
    /// Calls after shutdown begins return false, even after an earlier true.
    pub async fn activated(&self) -> bool {
        let mut ready = self.ready.subscribe();
        tokio::select! {
            biased;
            _ = self.shutdown.cancelled() => false,
            result = ready.wait_for(|ready| *ready) => result.is_ok(),
        }
    }

    /// Resolves when closing begins; a call made after it begins resolves at
    /// once.
    pub async fn closing(&self) {
        self.shutdown.cancelled().await;
    }

    /// Admits process-owned work unless closing has begun. Release the id
    /// after settlement. A lost owner leaves admission busy until process
    /// shutdown; an unload or crash is not evidence that its accepted work
    /// settled.
    pub fn hold(&self) -> Option<u64> {
        if self.shutdown.is_cancelled() {
            return None;
        }
        let mut holds = self.holds.lock().expect("process holds");
        holds.next += 1;
        let id = holds.next;
        holds.active.insert(id);
        Some(id)
    }

    /// Releases a settled operation's hold. Already released holds return false.
    pub fn release(&self, id: u64) -> bool {
        self.holds.lock().expect("process holds").active.remove(&id)
    }

    /// The accepted work this process still holds.
    pub fn holds(&self) -> usize {
        self.holds.lock().expect("process holds").active.len()
    }

    /// Requests shutdown and resolves once the host has settled it. A second
    /// request is `conflict`; the first reply reports whether cleanup
    /// succeeded.
    pub async fn shutdown(
        &self,
        request: ShutdownRequest,
    ) -> std::result::Result<ShutdownReply, ShutdownError> {
        if !request_shutdown(self, request.force) {
            return Err(ShutdownError::Conflict {
                message: "Shutdown already requested".into(),
            });
        }
        Ok(ShutdownReply {
            success: settled(self).await,
        })
    }

    /// A listener exit is a process failure; the first one is kept and
    /// settles with shutdown.
    pub fn fault(&self, fault: ProcessFault) {
        self.fault
            .lock()
            .expect("process fault")
            .get_or_insert(fault);
        self.shutdown.cancel();
    }
}

/// Admission for one accepted operation, released when its holder ends.
/// Crate-internal: the data face exposes the id forms, and an owner keeps
/// this guard when its work outlives the call that accepted it.
pub(crate) struct Admission {
    owner: Arc<ProcessActivity>,
    id: u64,
}

impl Admission {
    /// Takes admission for an operation; `None` when closing has begun, so
    /// the caller must not accept the operation.
    pub(crate) fn take(owner: &Arc<ProcessActivity>) -> Option<Self> {
        Some(Self {
            owner: owner.clone(),
            id: owner.hold()?,
        })
    }
}

impl Drop for Admission {
    fn drop(&mut self) {
        self.owner.release(self.id);
    }
}

/// A shutdown request: `force` skips the graceful settlement and does not
/// roll back accepted work.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShutdownRequest {
    #[serde(default)]
    pub force: bool,
}

/// What a shutdown request settles with: whether cleanup succeeded.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShutdownReply {
    pub success: bool,
}

/// Why a shutdown request was refused: `conflict` when one is already under
/// way.
#[derive(Debug, Serialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum ShutdownError {
    #[error("{message}")]
    Conflict { message: String },
}

/// The first listener fault of one process, settled with shutdown.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProcessFault {
    pub code: String,
    pub message: String,
}

impl ProcessFault {
    /// A listener read, accept or bind failure.
    pub(crate) fn io(error: std::io::Error) -> Self {
        Self {
            code: "io".into(),
            message: error.to_string(),
        }
    }

    /// The listener task ended without a value.
    pub(crate) fn join(error: tokio::task::JoinError) -> Self {
        Self {
            code: "join".into(),
            message: error.to_string(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct ServerControlPlugin(pub Arc<ProcessActivity>);
impl ServerControlPlugin {
    pub fn new() -> Self {
        Self(Arc::new(ProcessActivity::new()))
    }
    /// [`ServerControlPlugin::new`] sharing `shutdown` with the caller.
    /// Feature `testing` only, so a test can hold publication and exercise
    /// the host's own shutdown path through the same token.
    #[cfg(feature = "testing")]
    pub fn with_shutdown(shutdown: CancellationToken) -> Self {
        Self(Arc::new(ProcessActivity::observing(
            watch::channel(false).0,
            shutdown,
        )))
    }
}
impl Plugin for ServerControlPlugin {
    type Deps = ();
    fn name(&self) -> &str {
        "ServerControl"
    }
    async fn apply(&self, ctx: &Ctx, (): Self::Deps) -> rutis::Result {
        ctx.provide_as::<ProcessActivity>(self.0.clone())?;
        Ok(())
    }
}

/// Feature `testing`: a hold between the required rows becoming Active and
/// the host's opening publication. `serve` waits on it; `shutdown` is the
/// host's own shutdown token, so cancelling it ends the hold the way leaving
/// startup does.
#[cfg(feature = "testing")]
#[derive(Debug, Default)]
pub struct PublicationHold {
    pub waiting: tokio::sync::Notify,
    pub release: tokio::sync::Notify,
    pub shutdown: CancellationToken,
}

#[cfg(feature = "testing")]
impl PublicationHold {
    /// Notifies `waiting`, then waits for `release` or the host shutdown.
    pub async fn wait(&self) {
        self.waiting.notify_one();
        tokio::select! {
            _ = self.shutdown.cancelled() => {}
            _ = self.release.notified() => {}
        }
    }

    /// Lets the held host continue to publication.
    pub fn release(&self) {
        self.release.notify_one();
    }
}
