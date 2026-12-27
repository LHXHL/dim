use super::*;
use crate::ui::extensions::{ExtensionsChanged, UiExtensions};
use rutis::host::FiberStatusChanged;
use tokio::sync::watch;

impl Connection {
    pub(crate) fn follow_ui_extensions(self: &Arc<Self>) -> rutis::Result<()> {
        let ctx = self.hub.ctx.clone();
        let (wake, mut changed) = watch::channel(());
        let availability_wake = wake.clone();
        let listener = ctx.on::<FiberStatusChanged>(move |_event, _call| {
            availability_wake.send_replace(());
            async { Ok(None) }
        })?;
        let revision_listener = ctx.on::<ExtensionsChanged>(move |_event, _call| {
            wake.send_replace(());
            async { Ok(None) }
        })?;
        let connection = self.clone();
        let mut last = ctx
            .get::<UiExtensions>()
            .map(|owner| owner.directory().revision)
            .unwrap_or(0);
        self.hub.tasks.spawn(async move {
            loop {
                tokio::select! {
                    _ = connection.closed.cancelled() => break,
                    result = changed.changed() => if result.is_err() { break; },
                }
                let revision = ctx
                    .get::<UiExtensions>()
                    .map(|owner| owner.directory().revision)
                    .unwrap_or(0);
                if revision == last {
                    continue;
                }
                last = revision;
                let send = connection.sender.send(
                    Outbound::notice(Notification::UiExtensionsChanged { revision }),
                    false,
                );
                if send.is_err() {
                    break;
                }
            }
            let _ = listener.dispose().await;
            let _ = revision_listener.dispose().await;
        });
        Ok(())
    }
}
