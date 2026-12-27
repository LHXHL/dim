pub use dim_agent_capabilities::{
    ProcessActivity, ProcessActivityError, ProcessFault, ProcessPublication, ShutdownError,
    ShutdownReply, ShutdownRequest, closing_token, forced, is_ready, is_shutdown_requested, open,
    request_shutdown, settle_shutdown, settled, shutdown_requested, take_fault, try_pause,
};
use rutis::{Ctx, Plugin};
use std::sync::Arc;
#[cfg(feature = "testing")]
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub(crate) struct ServerControlPlugin(pub Arc<ProcessActivity>);
impl ServerControlPlugin {
    pub fn new() -> Self {
        Self(ProcessPublication::new_pending())
    }
    #[cfg(feature = "testing")]
    pub fn with_shutdown(shutdown: CancellationToken) -> Self {
        Self(dim_agent_capabilities::process_activity_with_shutdown(
            shutdown,
        ))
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

#[cfg(feature = "testing")]
#[derive(Debug, Default)]
pub struct PublicationHold {
    pub waiting: tokio::sync::Notify,
    pub release: tokio::sync::Notify,
    pub shutdown: CancellationToken,
}

#[cfg(feature = "testing")]
impl PublicationHold {
    pub async fn wait(&self) {
        self.waiting.notify_one();
        tokio::select! {
            _ = self.shutdown.cancelled() => {}
            _ = self.release.notified() => {}
        }
    }

    pub fn release(&self) {
        self.release.notify_one();
    }
}

#[cfg(feature = "testing")]
#[derive(Default)]
pub struct AssemblyProbe {
    provider_reached: tokio::sync::Notify,
    provider_release: tokio::sync::Notify,
    agents_applied: tokio::sync::Notify,
}

#[cfg(feature = "testing")]
impl std::fmt::Debug for AssemblyProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AssemblyProbe").finish()
    }
}

#[cfg(feature = "testing")]
impl AssemblyProbe {
    pub async fn provider_reached(&self) {
        self.provider_reached.notified().await;
    }

    pub fn release_provider(&self) {
        self.provider_release.notify_one();
    }

    pub async fn agents_applied(&self) {
        self.agents_applied.notified().await;
    }

    pub(crate) async fn hold_provider(&self) {
        self.provider_reached.notify_one();
        self.provider_release.notified().await;
    }

    pub(crate) fn note_agents_applied(&self) {
        self.agents_applied.notify_one();
    }
}
