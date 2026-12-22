use crate::support;

use dim_client::wire::{
    EventHubDeclareRequest, EventHubDelivery, EventHubOrigin, EventHubPublishRequest,
    EventHubReceipt, EventHubSourcesReply, EventHubSubscribeReply, EventHubSubscribeRequest,
    EventHubSubscribeTarget, EventHubSubscriptionsReply, EventHubSubscriptionsRequest,
    EventHubTypeDeclaration, EventHubUnsubscribeRequest,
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

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rpc_declare_and_publish_bind_ownership_to_connection_and_withdraw_on_disconnect() {
    let home = home();
    let model = Arc::new(Script::default());
    let (server, _producer) = start(home.path(), model).await;
    let mut publisher_a = connect(&server).await;
    let mut publisher_b = connect(&server).await;
    let session = create_session(&mut publisher_b, home.path()).await;

    let decl = EventHubDeclareRequest {
        source: "webhook".into(),
        guide: "Webhook alerts from local bridge.".into(),
        types: vec![EventHubTypeDeclaration {
            r#type: "webhook.alert".into(),
            description: "Alert payload".into(),
            mode: dim_agent_types::InputMode::Queue,
        }],
    };
    let _: Value = publisher_a
        .typed("eventhub.declare", wire(&decl))
        .await
        .unwrap();

    let conflict = publisher_b
        .rpc("eventhub.declare", wire(&decl))
        .await
        .unwrap_err();
    assert!(
        format!("{conflict}").contains("duplicate_source"),
        "{conflict}"
    );

    let sub: EventHubSubscribeReply = publisher_b
        .typed(
            "eventhub.subscribe",
            wire(EventHubSubscribeRequest {
                types: vec!["webhook.*".into()],
                matches: None,
                target: EventHubSubscribeTarget {
                    session_id: session.clone(),
                    branch_id: None,
                },
                mode: None,
            }),
        )
        .await
        .unwrap();

    let payload = EventHubPublishRequest {
        source: "webhook".into(),
        r#type: "webhook.alert".into(),
        id: Some("evt-1".into()),
        title: Some("Deploy completed".into()),
        body: "Release v1.2.3 is live".into(),
        attributes: [("env".into(), "prod".into())].into_iter().collect(),
        to: Vec::new(),
    };
    let stolen = publisher_b
        .rpc("eventhub.publish", wire(&payload))
        .await
        .unwrap_err();
    assert!(format!("{stolen}").contains("unknown_source"), "{stolen}");

    let receipt: EventHubReceipt = publisher_a
        .typed("eventhub.publish", wire(&payload))
        .await
        .unwrap();
    assert_eq!(receipt.event_id, "evt-1");
    assert_eq!(receipt.deliveries.len(), 1);
    match &receipt.deliveries[0] {
        EventHubDelivery::Delivered {
            session_id,
            branch_id,
            subscription_ids,
            ..
        } => {
            assert_eq!(session_id, &session);
            assert_eq!(branch_id, "main");
            assert_eq!(subscription_ids, &[sub.subscription_id]);
        }
        other => panic!("expected delivered receipt, got {other:?}"),
    }

    let events = history(&mut publisher_b, &session).await;
    let delivered = inputs(&events, "<dim-event ");
    assert_eq!(delivered.len(), 1, "{events:?}");
    assert!(text_of(&delivered[0]).contains("Release v1.2.3 is live"));

    drop(publisher_a);
    let hub_ref = hub(&server);
    wait_for("webhook declaration withdraws on disconnect", || {
        hub_ref
            .sources()
            .sources
            .iter()
            .all(|source| source.source != "webhook")
    })
    .await;

    let _: Value = publisher_b
        .typed("eventhub.declare", wire(&decl))
        .await
        .unwrap();
    let sources: EventHubSourcesReply = publisher_b
        .typed("eventhub.sources", json!({}))
        .await
        .unwrap();
    assert!(sources.sources.iter().any(|s| s.source == "webhook"));

    drop(publisher_b);
    server.shutdown();
    server.join().await.unwrap();
}

#[test]
fn web_management_methods_allow_eventhub_inspection_and_block_external_ingestion() {
    let allowed = dim_app_server::protocol::WEB_MANAGEMENT_METHODS;
    for method in [
        "eventhub.sources",
        "eventhub.subscriptions",
        "eventhub.subscribe",
        "eventhub.unsubscribe",
    ] {
        assert!(allowed.contains(&method), "web entry must allow {method}");
    }
    for local_only in ["eventhub.declare", "eventhub.publish"] {
        assert!(
            !allowed.contains(&local_only),
            "web entry must not allow external ingestion method {local_only}"
        );
    }
}
