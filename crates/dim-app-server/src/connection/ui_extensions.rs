use super::*;
use crate::ui_extensions::{ExtensionsChanged, UiExtensions};
use rutis::host::FiberStatusChanged;
use tokio::sync::watch;

impl Connection {
    /// Notifies this connection when the UI content directory changes: the
    /// owner emits a revision fact, and the connection reads the directory it
    /// now serves. A row reload also wakes the read, so a replaced owner is
    /// read from the new generation.
    pub(crate) fn follow_ui_extensions(self: &Arc<Self>, ctx: &Ctx) -> rutis::Result<()> {
        let (wake, mut availability) = watch::channel(());
        let mut changes = wake.subscribe();
        let availability_wake = wake.clone();
        let listener = ctx.on::<FiberStatusChanged>(move |_event, _call| {
            availability_wake.send_replace(());
            async { Ok(None) }
        })?;
        let changes_wake = wake.clone();
        let revision_listener = ctx.on::<ExtensionsChanged>(move |_event, _call| {
            changes_wake.send_replace(());
            async { Ok(None) }
        })?;
        let connection = self.clone();
        let ctx = ctx.clone();
        let mut last = ctx
            .get::<UiExtensions>()
            .map(|owner| owner.directory().revision)
            .unwrap_or(0);
        self.hub.tasks.spawn(async move {
            loop {
                tokio::select! {
                    _ = connection.closed.cancelled() => break,
                    result = availability.changed() => if result.is_err() { break; },
                    result = changes.changed() => if result.is_err() { break; },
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
