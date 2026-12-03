//! The process owner's shared state and the parts of the interface that read
//! it: `declare`, `sources`, `list`, `subscribe`, `unsubscribe` and the
//! deletion notice (design §2.1, §3.4, A.1, A.3).
use crate::{
    error::EventHubError,
    model::{
        DeclareRequest, ListRequest, SourcesReply, SubscribeReply, SubscribeRequest,
        SubscriptionsReply, UnsubscribeRequest, validate_declaration,
    },
    state::InstanceState,
    store::{Store, Subscription},
};
use rutis::Ctx;
use rutis_bridge::session::HostDispatch;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// The state one generation of the process part owns: what it captured when
/// it applied. The catalog, the locks and the budget belong to the install
/// (design §2.1, §2.4, §2.5); the store is this generation's reading of the
/// subscription file.
pub(crate) struct Shared {
    pub(crate) ctx: Ctx,
    pub(crate) activity: Arc<dim_app_server::ProcessActivity>,
    pub(crate) sessions: Arc<dyn HostDispatch>,
    pub(crate) state: Arc<InstanceState>,
    pub(crate) store: Arc<Store>,
    /// The generation's cancellation, passed to the files a publish stores.
    pub(crate) stop: CancellationToken,
}

impl Shared {
    pub(crate) async fn declare(
        &self,
        ctx: &Ctx,
        request: DeclareRequest,
    ) -> Result<(), EventHubError> {
        validate_declaration(&request)?;
        self.state.catalog().declare(ctx, &request)
    }

    pub(crate) fn sources(&self) -> SourcesReply {
        SourcesReply {
            sources: self.state.catalog().report(),
        }
    }

    pub(crate) fn subscriptions(&self, request: ListRequest) -> SubscriptionsReply {
        let subscriptions: Vec<Subscription> = self
            .store
            .read()
            .into_iter()
            .filter(|subscription| {
                request
                    .session_id
                    .as_deref()
                    .is_none_or(|session_id| subscription.target.session_id == session_id)
            })
            .collect();
        SubscriptionsReply { subscriptions }
    }

    /// The line the Session's conversation is on, read through the `sessions`
    /// data face (timeline branches §20.22).
    pub(crate) async fn default_branch(&self, session_id: &str) -> Result<String, EventHubError> {
        match crate::publish::sessions(
            self.sessions.as_ref(),
            "defaultBranchId",
            serde_json::json!({ "sessionId": session_id }),
        )
        .await
        {
            Ok(Ok(Some(value))) => value["defaultBranchId"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| {
                    EventHubError::transport("the sessions service answered no default branch")
                }),
            Ok(Ok(None)) => Err(EventHubError::transport(
                "the sessions service answered no default branch",
            )),
            Ok(Err(failure)) => Err(EventHubError::new(
                crate::error::sessions_code(&failure.code),
                failure.message,
            )),
            Err(message) => Err(EventHubError::transport(message)),
        }
    }

    /// Removes every subscription whose target is `session_id` in one
    /// transaction, under that Session's lock (design §3.3, §3.4): a
    /// `subscribe` that wrote its guide before the delete stores its record
    /// first, and this runs after it. A failed write leaves them; any error
    /// of the reconciliation keeps them too (design §3.4).
    pub(crate) async fn remove_session(&self, session_id: &str) {
        let _session = self.state.session_lock(session_id).await;
        let target = session_id.to_owned();
        let result = self
            .store
            .change(move |document| {
                let before = document.subscriptions.len();
                document
                    .subscriptions
                    .retain(|subscription| subscription.target.session_id != target);
                Ok((document.subscriptions.len() != before, ()))
            })
            .await;
        if let Err(error) = result {
            tracing::warn!(%error, session_id, "EventHub could not remove a deleted Session's subscriptions");
        }
    }

    /// The `agent/session-deleted` handler (design §3.4).
    pub(crate) async fn session_deleted(&self, session_id: &str) {
        self.remove_session(session_id).await;
    }

    pub(crate) async fn subscribe(
        &self,
        request: SubscribeRequest,
    ) -> Result<SubscribeReply, EventHubError> {
        let Some(_admission) = self.admit() else {
            return Err(EventHubError::new(
                "service_reloading",
                "Process admission is paused",
            ));
        };
        crate::subscribe::subscribe(self, request).await
    }

    pub(crate) async fn unsubscribe(
        &self,
        request: UnsubscribeRequest,
    ) -> Result<(), EventHubError> {
        let Some(_admission) = self.admit() else {
            return Err(EventHubError::new(
                "service_reloading",
                "Process admission is paused",
            ));
        };
        crate::subscribe::unsubscribe(self, &request.session_id, &request.subscription_id).await
    }

    /// Admits one operation against the host's admission: the hold id it
    /// answers is released when the returned value drops (design §2.3).
    pub(crate) fn admit(&self) -> Option<Admission> {
        let id = self.activity.hold()?;
        Some(Admission {
            activity: self.activity.clone(),
            id,
        })
    }
}

/// One admitted operation, released when it ends.
pub(crate) struct Admission {
    activity: Arc<dim_app_server::ProcessActivity>,
    id: u64,
}

impl Drop for Admission {
    fn drop(&mut self) {
        self.activity.release(self.id);
    }
}
