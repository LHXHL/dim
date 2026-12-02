//! The `eventHub` data face (design Appendix F): the process owner's
//! operations, `declare`, `publish`, `sources`, `subscribe`, `unsubscribe`
//! and `list`, bound for every language by `#[rutis::service]`.
//! `names::name_of::<EventHub>()` is `eventHub`.
//!
//! `declare` and `publish` act for the row that calls them, so the binding
//! passes that row's context and the request data carries no caller. The
//! subscription operations name the Session they manage as data, the way
//! every data face's ids are values.
use crate::{
    error::EventHubError,
    hub::Shared,
    model::{
        DeclareRequest, ListRequest, PublishRequest, SourcesReply, SubscribeReply,
        SubscribeRequest, SubscriptionsReply, UnsubscribeRequest,
    },
    publish::Receipt,
};
use rutis::Ctx;
use std::sync::Arc;

pub struct EventHub {
    pub(crate) shared: Arc<Shared>,
}

impl EventHub {
    pub(crate) fn new(shared: Arc<Shared>) -> Self {
        Self { shared }
    }
}

#[rutis::service]
impl EventHub {
    /// Declares a source for the row that owns `caller` (design A.1).
    pub async fn declare(
        &self,
        caller: &Ctx,
        request: DeclareRequest,
    ) -> Result<(), EventHubError> {
        self.shared.declare(caller, request).await
    }

    /// Publishes one event for the row that owns `caller` (design A.2).
    pub async fn publish(
        &self,
        caller: &Ctx,
        request: PublishRequest,
    ) -> Result<Receipt, EventHubError> {
        crate::publish::publish(self.shared.clone(), caller, request).await
    }

    /// The declared sources, their guides and their types (design A.3).
    /// Read-only.
    pub fn sources(&self) -> SourcesReply {
        self.shared.sources()
    }

    /// Creates one subscription with the origin the request names (design
    /// A.3, §3.3).
    pub async fn subscribe(
        &self,
        request: SubscribeRequest,
    ) -> Result<SubscribeReply, EventHubError> {
        self.shared.subscribe(request).await
    }

    /// Removes one of `request.session_id`'s subscriptions. A subscription of
    /// another Session answers `subscription_unknown` in the same words as an
    /// unknown id, so the caller learns nothing about it (design §6).
    pub async fn unsubscribe(&self, request: UnsubscribeRequest) -> Result<(), EventHubError> {
        self.shared.unsubscribe(request).await
    }

    /// The subscriptions of `request.session_id`, or every stored one when
    /// the request names none (design A.3).
    pub fn list(&self, request: ListRequest) -> SubscriptionsReply {
        self.shared.subscriptions(request)
    }
}
