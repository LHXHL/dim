use crate::{
    error::EventHubError,
    face::EventHub,
    hub::Shared,
    model::{
        ListSubscriptionsRequest, Origin, SubscribeRequest, SubscribeTarget, UnsubscribeRequest,
    },
};
use dim_agent_capabilities::methods::ManagementMethods;
use dim_agent_capabilities::methods::{
    Interruption, MethodCall, MethodDecl, RpcError, SessionMethods, params, reply,
};
use dim_agent_types::InputMode;
use rutis::Ctx;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc};
use tokio_util::sync::CancellationToken;

pub(crate) const MANAGEMENT_NAMESPACE: &str = "eventhub";
pub(crate) const SESSION_NAMESPACE: &str = "session.events";

const SOURCES: &str = "eventhub.sources";
const SUBSCRIPTIONS: &str = "eventhub.subscriptions";
const SUBSCRIBE: &str = "eventhub.subscribe";
const UNSUBSCRIBE: &str = "eventhub.unsubscribe";
const SESSION_LIST: &str = "session.events.list";

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyParams {}

#[derive(Serialize)]
struct EmptyReply {}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ClientSubscribeParams {
    types: Vec<String>,
    #[serde(default, rename = "match")]
    matches: Option<BTreeMap<String, String>>,
    #[serde(default)]
    target: SubscribeTarget,
    #[serde(default)]
    mode: Option<InputMode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SessionEventsListParams {
    session_id: String,
}

impl From<EventHubError> for RpcError {
    fn from(error: EventHubError) -> Self {
        RpcError::service(error.code(), error.message())
    }
}

pub(crate) fn register_management(
    methods: &ManagementMethods,
    ctx: &Ctx,
    shared: Arc<Shared>,
) -> rutis::Result<()> {
    ManagementMethods::register_handler(
        methods,
        ctx,
        MANAGEMENT_NAMESPACE,
        vec![
            MethodDecl::new(SOURCES, false, Interruption::Report),
            MethodDecl::new(SUBSCRIPTIONS, false, Interruption::Report),
            MethodDecl::new(SUBSCRIBE, true, Interruption::Drain),
            MethodDecl::new(UNSUBSCRIBE, true, Interruption::Drain),
        ],
        Arc::new(move |call, cancel, _| {
            let MethodCall {
                method,
                params: value,
                ..
            } = call;
            let shared = shared.clone();
            Box::pin(async move { dispatch_management(&shared, &method, value, &cancel).await })
        }),
    )
}

async fn dispatch_management(
    shared: &Arc<Shared>,
    method: &str,
    value: Value,
    cancel: &CancellationToken,
) -> Result<Value, RpcError> {
    if cancel.is_cancelled() {
        return Err(RpcError::interrupted());
    }
    match method {
        SOURCES => {
            let _: EmptyParams = params(value)?;
            reply(shared.sources())
        }
        SUBSCRIPTIONS => {
            let request: ListSubscriptionsRequest = params(value)?;
            reply(shared.subscriptions(request))
        }
        SUBSCRIBE => {
            let request: ClientSubscribeParams = params(value)?;
            let created = shared
                .subscribe(SubscribeRequest {
                    origin: Origin::Client,
                    types: request.types,
                    matches: request.matches,
                    target: request.target,
                    mode: request.mode,
                })
                .await?;
            reply(created)
        }
        UNSUBSCRIBE => {
            let request: UnsubscribeRequest = params(value)?;
            shared.unsubscribe(request).await?;
            reply(EmptyReply {})
        }
        _ => Err(RpcError::unknown_method()),
    }
}

pub(crate) fn register_session(
    methods: &SessionMethods,
    ctx: &Ctx,
    hub: Arc<EventHub>,
    session_id: String,
) -> rutis::Result<()> {
    SessionMethods::register_handler(
        methods,
        ctx,
        SESSION_NAMESPACE,
        vec![MethodDecl::new(SESSION_LIST, false, Interruption::Report)],
        Arc::new(move |call, cancel, _| {
            let MethodCall {
                method,
                params: value,
                ..
            } = call;
            let hub = hub.clone();
            let session_id = session_id.clone();
            Box::pin(async move {
                if cancel.is_cancelled() {
                    return Err(RpcError::interrupted());
                }
                match method.as_str() {
                    SESSION_LIST => {
                        let request: SessionEventsListParams = params(value)?;
                        if request.session_id != session_id {
                            return Err(RpcError::invalid(
                                "sessionId must match the target Session",
                            ));
                        }
                        reply(hub.list(ListSubscriptionsRequest {
                            session_id: Some(session_id),
                        }))
                    }
                    _ => Err(RpcError::unknown_method()),
                }
            })
        }),
    )
}
