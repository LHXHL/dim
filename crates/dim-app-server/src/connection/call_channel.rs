use super::*;

/// Process service `callChannel` for connection-bound notifications and close waiting.
pub struct CallChannel {
    callers: Arc<Callers>,
    #[cfg(feature = "testing")]
    close_registration: tokio::sync::watch::Sender<Option<String>>,
}

impl CallChannel {
    pub fn new(callers: Arc<Callers>) -> Self {
        Self {
            callers,
            #[cfg(feature = "testing")]
            close_registration: tokio::sync::watch::Sender::new(None),
        }
    }
}

#[cfg(feature = "testing")]
impl crate::RunningServer {
    pub async fn wait_for_close_registration(&self, connection_id: &str) {
        let channel = self.service::<CallChannel>().expect("call channel");
        let _ = channel
            .close_registration
            .subscribe()
            .wait_for(|id| id.as_deref() == Some(connection_id))
            .await;
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NotifyRequest {
    pub connection_id: String,
    pub call_id: String,
    pub method: String,
    #[serde(default)]
    pub params: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClosedRequest {
    pub connection_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum CallChannelError {
    #[error("{message}")]
    Undeclared { message: String },
    #[error("{message}")]
    Gone { message: String },
    #[error("{message}")]
    TooLarge { message: String },
}

impl CallChannelError {
    pub(super) fn gone(connection: &str) -> Self {
        Self::Gone {
            message: format!("connection {connection} is closed or was not served by this row"),
        }
    }

    pub(super) fn from_notify(method: &str, connection: &str, error: NotifyError) -> Self {
        match error {
            NotifyError::Undeclared => Self::Undeclared {
                message: format!(
                    "notification {method} is not declared by a namespace the calling row registered"
                ),
            },
            NotifyError::Gone => Self::gone(connection),
            NotifyError::TooLarge => Self::TooLarge {
                message: format!("notification {method} exceeds the frame limit"),
            },
        }
    }
}

#[rutis::service]
impl CallChannel {
    /// Sends one notification to the calling row's connection after `request.callId`'s reply.
    pub fn notify(&self, caller: &Ctx, request: NotifyRequest) -> Result<(), CallChannelError> {
        self.callers
            .notify(
                caller.instance(),
                &request.connection_id,
                &request.call_id,
                &request.method,
                request.params,
            )
            .map_err(|error| {
                CallChannelError::from_notify(&request.method, &request.connection_id, error)
            })
    }

    pub async fn closed(
        &self,
        caller: &Ctx,
        request: ClosedRequest,
    ) -> Result<(), CallChannelError> {
        let closed = self
            .callers
            .closed(caller.instance(), &request.connection_id)
            .ok_or_else(|| CallChannelError::gone(&request.connection_id))?;
        #[cfg(feature = "testing")]
        self.close_registration
            .send_replace(Some(request.connection_id));
        closed.await;
        Ok(())
    }
}

pub(crate) struct CallChannelPlugin;
impl DynPlugin for CallChannelPlugin {
    fn name(&self) -> &str {
        "CallChannel"
    }
    fn injects(&self) -> Vec<TypeKey> {
        Vec::new()
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let callers = Arc::new(Callers::default());
            ctx.provide_as::<CallChannel>(Arc::new(CallChannel::new(callers.clone())))?;
            ctx.provide_as::<Callers>(callers)?;
            Ok(Effect::Done)
        })
    }
}
