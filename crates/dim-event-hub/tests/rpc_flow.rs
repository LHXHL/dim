use crate::support;

use dim_client::wire::{
    EventHubOrigin, EventHubSourcesReply, EventHubSubscribeReply, EventHubSubscribeRequest,
    EventHubSubscribeTarget, EventHubSubscriptionsReply, EventHubSubscriptionsRequest,
    EventHubUnsubscribeRequest,
};
use serde_json::{Value, json};
use std::sync::Arc;
use support::*;

fn wire(value: impl serde::Serialize) -> Value {
    serde_json::to_value(value).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rpc_sources_subscriptions_subscribe_unsubscribe_and_session_list_work_end_to_end() {
    let home = home();
    let model = Arc::new(Script::default());
    let (server, producer) = start(home.path(), model).await;
    let mut client = connect(&server).await;
    let session_a = create_session(&mut client, home.path()).await;
    let session_b = create_session(&mut client, home.path()).await;

    producer
        .declare(im_declaration("Messages from the IM service."))
        .await
        .unwrap();

    let sources: EventHubSourcesReply = client.typed("eventhub.sources", json!({})).await.unwrap();
    assert_eq!(sources.sources.len(), 1);
    assert_eq!(sources.sources[0].source, "im");
    assert_eq!(sources.sources[0].types[0].r#type, "im.message");

    let sub_a: EventHubSubscribeReply = client
        .typed(
            "eventhub.subscribe",
            wire(EventHubSubscribeRequest {
                types: vec!["im.*".into()],
                matches: None,
                target: EventHubSubscribeTarget {
                    session_id: session_a.clone(),
                    branch_id: None,
                },
                mode: None,
            }),
        )
        .await
        .unwrap();
    let sub_b: EventHubSubscribeReply = client
        .typed(
            "eventhub.subscribe",
            wire(EventHubSubscribeRequest {
                types: vec!["im.message".into()],
                matches: None,
                target: EventHubSubscribeTarget {
                    session_id: session_b.clone(),
                    branch_id: Some("main".into()),
                },
                mode: Some(dim_agent_types::InputMode::Steer),
            }),
        )
        .await
        .unwrap();

    let all: EventHubSubscriptionsReply = client
        .typed(
            "eventhub.subscriptions",
            wire(EventHubSubscriptionsRequest::default()),
        )
        .await
        .unwrap();
    assert_eq!(all.subscriptions.len(), 2);
    assert!(
        all.subscriptions
            .iter()
            .all(|sub| sub.origin == EventHubOrigin::Client)
    );

    let only_a: EventHubSubscriptionsReply = client
        .typed(
            "eventhub.subscriptions",
            wire(EventHubSubscriptionsRequest {
                session_id: Some(session_a.clone()),
            }),
        )
        .await
        .unwrap();
    assert_eq!(only_a.subscriptions.len(), 1);
    assert_eq!(only_a.subscriptions[0].id, sub_a.subscription_id);

    let session_listed: EventHubSubscriptionsReply = client
        .typed("session.events.list", json!({"sessionId": session_a}))
        .await
        .unwrap();
    assert_eq!(session_listed.subscriptions.len(), 1);
    assert_eq!(session_listed.subscriptions[0].id, sub_a.subscription_id);

    let _: Value = client
        .typed(
            "eventhub.unsubscribe",
            wire(EventHubUnsubscribeRequest {
                session_id: session_a.clone(),
                subscription_id: sub_a.subscription_id,
            }),
        )
        .await
        .unwrap();
    let after: EventHubSubscriptionsReply = client
        .typed("session.events.list", json!({"sessionId": session_a}))
        .await
        .unwrap();
    assert!(after.subscriptions.is_empty());

    let remaining: EventHubSubscriptionsReply = client
        .typed(
            "eventhub.subscriptions",
            wire(EventHubSubscriptionsRequest::default()),
        )
        .await
        .unwrap();
    assert_eq!(remaining.subscriptions.len(), 1);
    assert_eq!(remaining.subscriptions[0].id, sub_b.subscription_id);

    let extra_field_err = client
        .rpc(
            "session.events.list",
            json!({"sessionId": session_a, "extra": true}),
        )
        .await
        .unwrap_err();
    assert_eq!(
        dim_client::app_error(&extra_field_err),
        Some("invalid_params"),
        "{extra_field_err}"
    );

    for deferred in ["eventhub.declare", "eventhub.publish"] {
        let err = client.rpc(deferred, json!({})).await.unwrap_err();
        assert_eq!(
            dim_client::app_error(&err),
            Some("unknown_method"),
            "{deferred} must stay unexposed in inspection/subscription phase: {err}"
        );
    }

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[test]
fn web_management_methods_allow_eventhub_inspection_and_subscription_management() {
    let allowed = dim_app_server::protocol::WEB_MANAGEMENT_METHODS;
    for method in [
        "eventhub.sources",
        "eventhub.subscriptions",
        "eventhub.subscribe",
        "eventhub.unsubscribe",
    ] {
        assert!(allowed.contains(&method), "web entry must allow {method}");
    }
    for deferred in ["eventhub.declare", "eventhub.publish"] {
        assert!(
            !allowed.contains(&deferred),
            "web entry must not list deferred ingestion method {deferred}"
        );
    }
}
