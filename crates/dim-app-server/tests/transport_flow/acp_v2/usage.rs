use super::*;
use dim_agent_capabilities::{
    defaults::adapters::EchoModel,
    host::{ModelChunk, ModelConnection, ModelStream},
    prompt::{Prompt, PromptConfigure},
};
use dim_agent_types::{ModelRequest, ModelSelection, USAGE_SOURCE_FEATURE, Usage};
use tokio::sync::mpsc;

struct Metered(mpsc::UnboundedSender<oneshot::Sender<Vec<Usage>>>);

impl ModelDriver for Metered {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        connection: ModelConnection,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        let (tx, rx) = oneshot::channel();
        self.0.send(tx).unwrap();
        Box::pin(async move {
            let counts = tokio::select! {
                values = rx => values.unwrap(),
                _ = cancel.cancelled() => vec![],
            };
            let stream = EchoModel.invoke(request, connection, cancel).await?;
            let usage = counts.into_iter().map(|usage| Ok(ModelChunk::Usage(usage)));
            Ok(Box::pin(futures_util::stream::iter(usage).chain(stream)) as ModelStream)
        })
    }
}

async fn configure(
    session: &dim_agent_runtime::Session,
    provider: &str,
    model: &str,
    protocol: &str,
) {
    session
        .line("main")
        .unwrap()
        .service::<Prompt>()
        .unwrap()
        .configure(PromptConfigure {
            model: Some(ModelSelection {
                provider_id: provider.into(),
                model_id: model.into(),
                capability_snapshot: None,
                config: None,
                metadata: Some(
                    serde_json::from_value(json!({"providerProtocol": protocol})).unwrap(),
                ),
            }),
            ..Default::default()
        })
        .await
        .unwrap();
}

async fn next_usage(peer: &mut Peer) -> Value {
    loop {
        let frame = peer.read().await;
        if frame["method"] == "_lody/session/usage_update" {
            return frame["params"].clone();
        }
        assert_eq!(frame["method"], "session/update", "{frame}");
    }
}

async fn subscribe(server: &RunningServer, sid: &str) -> Peer {
    let mut peer = Peer::connect(server).await;
    let init = peer
        .ok(
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":{"_meta":{"lody":{}}}}),
        )
        .await;
    assert_eq!(
        init["agentCapabilities"]["_meta"]["lody"]["usage"],
        json!({"version":1})
    );
    peer.ok(
        "session/load",
        json!({"sessionId":sid,"cwd":std::env::temp_dir(),"mcpServers":[]}),
    )
    .await;
    peer
}

fn assert_usage(value: &Value, sid: &str, key: &str, usage: &Value, totals: Value) -> String {
    let scope = value["_meta"]["lody"]["usageScopeId"].as_str().unwrap();
    uuid::Uuid::parse_str(scope).unwrap();
    assert_eq!(
        value,
        &json!({
            "sessionId":sid, "usage":usage, "modelUsage":totals,
            "delta":{"usage":usage,"modelUsage":{(key):usage}},
            "_meta":{"lody":{"usageScopeId":scope}}
        })
    );
    scope.to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_usage_follows_the_call_across_a_tool_step_model_change_and_child_branch() {
    let (send, mut calls) = mpsc::unbounded_channel();
    let store = super::super::deletion::Store::new();
    let (server, agent) =
        launch_with_model(Arc::new(MockTools), Arc::new(Metered(send)), store.config()).await;
    let mut native = Client::new_version(&server, false, 3).await;
    let mut options = create(json!(["echo", "branch"]));
    options["permissionPolicy"]["allowedTools"] = json!(["echo", "branch"]);
    let created = native.rpc("session.create", options).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap();
    let session = agent.get_session(sid).unwrap();
    configure(&session, "a%/b", "same/model", "openai-chat").await;
    let mut peer = subscribe(&server, sid).await;
    let submit = |text: &str| json!({"sessionId":sid,"branchId":"main","text":text});
    assert_ok(
        &native
            .rpc("session.submit", submit(r#"tool:echo {"text":"ok"}"#))
            .await,
    );
    let first = settled("first call", calls.recv()).await.unwrap();
    configure(&session, "b", "same/model", "anthropic").await;
    let mut counts = Usage::from_token_counts(1230., 45., Some(200.), Some(30.), Some(5.));
    counts.currency = Some("usd".into());
    counts.cost = Some(0.25);
    first
        .send(vec![
            Usage::from_token_counts(5000., 100., Some(0.), None, None),
            counts.clone(),
        ])
        .unwrap();
    let key = "a%25%2Fb/same/model";
    let row = json!({"inputTokens":1000,"outputTokens":40,"cacheReadInputTokens":200,
        "cacheCreationInputTokens":30,"reasoningOutputTokens":5,"costUSD":0.25});
    let scope = assert_usage(
        &next_usage(&mut peer).await,
        sid,
        key,
        &row,
        json!({(key):row}),
    );
    let other = Usage::from_token_counts(4500., 45., Some(4000.), None, None);
    settled("second call", calls.recv())
        .await
        .unwrap()
        .send(vec![other.clone()])
        .unwrap();
    let second = json!({"inputTokens":500,"outputTokens":45,"cacheReadInputTokens":4000});
    let both = json!({(key):row,"b/same/model":second});
    assert_eq!(
        assert_usage(
            &next_usage(&mut peer).await,
            sid,
            "b/same/model",
            &second,
            both.clone()
        ),
        scope
    );
    let idle = native
        .rpc("session.idle", json!({"sessionId":sid,"branchId":"main"}))
        .await;
    assert_ok(&idle);
    let branch = native.rpc("session.branch_create",json!({"sessionId":sid,"parentBranchId":"main","at":idle["result"]["sequence"],"prompt":"child"})).await;
    assert_ok(&branch);
    settled("child call", calls.recv())
        .await
        .unwrap()
        .send(vec![other.clone()])
        .unwrap();
    let mut totals = both;
    totals["b/same/model"] =
        json!({"inputTokens":1000,"outputTokens":90,"cacheReadInputTokens":8000});
    assert_eq!(
        assert_usage(
            &next_usage(&mut peer).await,
            sid,
            "b/same/model",
            &second,
            totals
        ),
        scope
    );
    assert_ok(&native.rpc("session.submit", submit("cancel")).await);
    let cancelled = settled("cancelled call", calls.recv()).await.unwrap();
    assert_ok(
        &native
            .rpc("session.stop", json!({"sessionId":sid,"branchId":"main"}))
            .await,
    );
    assert_ok(
        &native
            .rpc("session.idle", json!({"sessionId":sid,"branchId":"main"}))
            .await,
    );
    drop(cancelled);
    peer.ok(
        "session/load",
        json!({"sessionId":sid,"cwd":std::env::temp_dir(),"mcpServers":[]}),
    )
    .await;
    assert_ok(&native.rpc("session.submit", submit("after load")).await);
    settled("after load", calls.recv())
        .await
        .unwrap()
        .send(vec![other.clone()])
        .unwrap();
    let totals = json!({(key):row,"b/same/model":{"inputTokens":1500,"outputTokens":135,"cacheReadInputTokens":12000}});
    assert_eq!(
        assert_usage(
            &next_usage(&mut peer).await,
            sid,
            "b/same/model",
            &second,
            totals
        ),
        scope
    );
    assert_ok(&native.rpc("session.submit", submit("new scope")).await);
    let in_flight = settled("new scope", calls.recv()).await.unwrap();
    let mut reopened = subscribe(&server, sid).await;
    in_flight.send(vec![other]).unwrap();
    assert_ne!(
        assert_usage(
            &next_usage(&mut reopened).await,
            sid,
            "b/same/model",
            &second,
            json!({"b/same/model":second})
        ),
        scope
    );
    drop(peer);
    drop(reopened);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reloading_during_child_branch_end_does_not_double_count_usage() {
    let (send, mut calls) = mpsc::unbounded_channel();
    let store = super::super::deletion::Store::new();
    let (server, agent) =
        launch_with_model(Arc::new(MockTools), Arc::new(Metered(send)), store.config()).await;
    let mut native = Client::new_version(&server, false, 3).await;
    let mut options = create(json!(["branch"]));
    options["permissionPolicy"]["allowedTools"] = json!(["branch"]);
    let created = native.rpc("session.create", options).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap();
    let session = agent.get_session(sid).unwrap();
    configure(&session, "relay", "model", "openai-chat").await;
    let mut peer = subscribe(&server, sid).await;

    for (cancel, input) in [(false, 112.), (true, 12.)] {
        let branch = native
            .rpc(
                "session.branch_create",
                json!({"sessionId":sid,"parentBranchId":"main",
                    "at":session.sequence("main").unwrap(),"prompt":"child"}),
            )
            .await;
        assert_ok(&branch);
        let child = branch["result"]["branch"]["branchId"].as_str().unwrap();
        let call = settled("child call", calls.recv()).await.unwrap();
        let hold = server.hold_next_attach_publish().unwrap();
        let load = peer
            .send(
                "session/load",
                json!({"sessionId":sid,"cwd":std::env::temp_dir(),"mcpServers":[]}),
            )
            .await;
        settled("overlapping subscriptions", hold.entered.notified()).await;
        if cancel {
            peer.notify("$/cancel_request", json!({"requestId":load}))
                .await;
        }
        let counts = Usage::from_token_counts(input, 3., Some(2.), None, None);
        call.send(vec![counts]).unwrap();
        session.idle(child).await.unwrap();
        assert_ok(
            &native
                .rpc(
                    "session.branch_end",
                    json!({"sessionId":sid,"branchId":child}),
                )
                .await,
        );
        hold.release.notify_one();
        let reply = peer.reply(load).await;
        if cancel {
            assert_eq!(reply["error"]["code"], -32800, "{reply}");
        } else {
            assert!(reply["result"].is_object(), "{reply}");
        }
    }

    let key = "relay/model";
    let row = json!({"inputTokens":10,"outputTokens":3,"cacheReadInputTokens":2});
    let scope = assert_usage(
        &next_usage(&mut peer).await,
        sid,
        key,
        &row,
        json!({(key):row}),
    );
    assert_ok(
        &native
            .rpc(
                "session.submit",
                json!({"sessionId":sid,"branchId":"main","text":"after reload"}),
            )
            .await,
    );
    let main = settled("after reload", calls.recv()).await.unwrap();
    let counts = Usage::from_token_counts(24., 6., Some(4.), None, None);
    main.send(vec![counts]).unwrap();
    let after = json!({"inputTokens":20,"outputTokens":6,"cacheReadInputTokens":4});
    let totals = json!({(key):{"inputTokens":30,"outputTokens":9,"cacheReadInputTokens":6}});
    assert_eq!(
        assert_usage(&next_usage(&mut peer).await, sid, key, &after, totals),
        scope
    );
    drop(peer);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn usage_source_is_negotiated_per_connection_and_checked_per_response() {
    let (send, mut calls) = mpsc::unbounded_channel();
    let (server, agent) = launch_with_model(
        Arc::new(MockTools),
        Arc::new(Metered(send)),
        ServerConfig::default(),
    )
    .await;
    let mut legacy = Client::new_version_without_features(&server, false, 3).await;
    let mut reader = Client::new_version_offering(&server, false, 3, &[USAGE_SOURCE_FEATURE]).await;
    let mut features = reader.features.clone();
    assert!(
        features
            .as_array()
            .unwrap()
            .contains(&json!(USAGE_SOURCE_FEATURE))
    );
    features
        .as_array_mut()
        .unwrap()
        .retain(|f| f != USAGE_SOURCE_FEATURE);
    assert_eq!(legacy.features, features);
    let created = legacy.rpc("session.create", create(json!([]))).await;
    let sid = created["result"]["sessionId"].as_str().unwrap();
    let session = agent.get_session(sid).unwrap();
    for client in [&mut legacy, &mut reader] {
        assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
    }
    for protocol in [
        "openai-chat",
        "openai-compatible",
        "openai-responses",
        "xai",
        "xai-responses",
        "gemini",
        "bedrock",
        "anthropic",
        "unknown",
        "jev",
    ] {
        configure(&session, "relay", "model", protocol).await;
        let input = json!({"sessionId":sid,"branchId":"main","text":"usage"});
        assert_ok(&legacy.rpc("session.submit", input).await);
        let rows = match protocol {
            "anthropic" => vec![
                (8500., Some(4000.), 0., 0., false),
                (2048., Some(1024.), 0., 0., false),
                (4500., Some(4000.), 0., 0., true),
                (4530., Some(4000.), 30., 0., true),
                (4500., Some(0.), 0., 0., true),
                (4500., None, 0., 0., false),
            ],
            "unknown" | "jev" => vec![(4500., Some(4000.), 0., 0., false)],
            _ => vec![
                (500., Some(4000.), 0., 0., false),
                (4000., Some(4000.), 30., 0., false),
                (9000., Some(4500.), 0., 50., false),
                (9000., None, 0., 0., false),
                (9000., Some(4500.), 0., 5., true),
                (4030., Some(4000.), 30., 45., true),
            ],
        };
        let counts = rows
            .iter()
            .map(|&(p, r, w, t, _)| Usage::from_token_counts(p, 45., r, Some(w), Some(t)))
            .collect();
        settled("usage samples", calls.recv())
            .await
            .unwrap()
            .send(counts)
            .unwrap();
        let idle = legacy
            .rpc("session.idle", json!({"sessionId":sid,"branchId":"main"}))
            .await;
        assert_ok(&idle);
        let history = reader
            .rpc(
                "session.history",
                json!({"sessionId":sid,"branchId":"main","after":0,"limit":4096}),
            )
            .await;
        assert_ok(&history);
        assert!(!history.to_string().contains("usageSource"));
        for client in [&mut legacy, &mut reader] {
            loop {
                let frame = client.notice("session.event").await;
                let event = &frame["params"]["event"];
                if event["type"] == "turn" && event["name"] == "start" {
                    break;
                }
                assert!(frame["params"].get("usageSource").is_none());
            }
        }
        let mut expected = rows.into_iter();
        loop {
            let old = legacy.notice("session.event").await;
            let mut new = reader.notice("session.event").await;
            let event = &old["params"]["event"];
            if event["type"] == "model" && event["name"] == "usage" {
                let checked = expected.next().unwrap().4;
                assert_eq!(
                    new["params"].as_object_mut().unwrap().remove("usageSource"),
                    Some(json!({"providerId":"relay","modelId":"model","checked":checked})),
                    "{protocol}"
                );
            }
            assert_eq!(old.to_string(), new.to_string());
            if event["type"] == "turn" && event["name"] == "end" {
                break;
            }
        }
        assert!(expected.next().is_none());
    }
    server.shutdown();
    server.join().await.unwrap();
}
