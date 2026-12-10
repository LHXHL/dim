use super::*;
use tokio::sync::broadcast::error::RecvError;

impl Connection {
    pub(super) fn watch_attention(self: &Arc<Self>, rpc: &RpcService) {
        self.attention_watch.get_or_init(|| {
            let directory = rpc.index.directory.clone();
            let mut changes = directory.attention_changes.subscribe();
            let connection = self.clone();
            self.hub.tasks.spawn(async move {
                loop {
                    let change = tokio::select! {
                        biased;
                        _ = connection.closed.cancelled() => return,
                        change = changes.recv() => change,
                    };
                    let notice = match change {
                        Ok(session_id) => match directory.attention_snapshot(&session_id) {
                            Some((version, _)) if version > connection.protocol_version() => {
                                continue;
                            }
                            Some((_, attention)) => {
                                Notification::AttentionChanged(AttentionNotice {
                                    session_id,
                                    attention,
                                })
                            }
                            None => Notification::AttentionReset(Empty {}),
                        },
                        Err(RecvError::Lagged(_)) => Notification::AttentionReset(Empty {}),
                        Err(RecvError::Closed) => {
                            connection.close.record(CloseReason::AttentionClosed);
                            connection.closed.cancel();
                            return;
                        }
                    };
                    if connection
                        .sender
                        .send(Outbound::notice(notice), false)
                        .is_err()
                    {
                        return;
                    }
                }
            });
        });
    }
}
