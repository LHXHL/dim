use super::*;
use dim_agent_capabilities::host::session_broadcast::{
    SessionBroadcast, SessionBroadcastEvent, SessionNotice, session_channel,
};
use std::collections::HashSet;

fn notice(data: &str) -> SessionNotice {
    SessionNotice {
        source: "test.attach".into(),
        kind: "changed".into(),
        data: json!(data),
    }
}

async fn historical(client: &mut Client) -> String {
    let created = client.rpc("session.create", create(json!([]))).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let input = json!({"sessionId": sid, "branchId": "main", "text": "a historical turn"});
    assert_ok(&client.rpc("session.submit", input).await);
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );
    sid
}

async fn wait(signal: &tokio::sync::Notify, what: &str) {
    tokio::time::timeout(Duration::from_secs(20), signal.notified())
        .await
        .unwrap_or_else(|_| panic!("deadline waiting for {what}"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_detach_settles_its_subscription_before_the_reply() {
    let (server, _) = launch_with_agent(Arc::new(MockTools), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let sid = historical(&mut client).await;
    let cycles = std::env::var("DIM_TEST_ATTACH_CYCLES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(4);
    let baseline_uses = server.uses(&sid);
    for round in 0..cycles {
        let hold = server.hold_next_follow().expect("the ConnectionHub exists");
        let attached = client
            .rpc("session.attach", json!({"sessionId": sid}))
            .await;
        assert_ok(&attached);
        assert_eq!(server.uses(&sid), baseline_uses + 1, "round {round}");
        wait(&hold.waiting, "the follow task").await;
        let detach = client
            .send("session.detach", json!({"sessionId": sid}))
            .await;
        wait(&hold.cancelled, "the detach's retirement").await;
        let early = tokio::time::timeout(Duration::from_millis(100), client.response(detach)).await;
        assert!(
            early.is_err(),
            "round {round}: the detach reply must wait for the follow task",
        );
        hold.release.notify_one();
        let detached = client.response(detach).await;
        assert_ok(&detached);
        assert_eq!(server.uses(&sid), baseline_uses, "round {round}");
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_attach_failure_before_registration_keeps_the_previous_subscription() {
    let (server, _) = launch_with_agent(Arc::new(MockTools), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let sid = historical(&mut client).await;
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );
    let attached_uses = server.uses(&sid);
    server.fail_next_attach_before_registration();
    let failed = client
        .rpc("session.attach", json!({"sessionId": sid}))
        .await;
    assert!(failed["error"].is_object(), "{failed}");
    assert_eq!(server.uses(&sid), attached_uses);
    server.notify(&sid, notice("after the failed re-attach"));
    assert_eq!(
        client.notice("session.notice").await["params"]["data"],
        "after the failed re-attach"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_re_attach_while_a_turn_streams_loses_no_event() {
    let (server, _) = launch_with_agent(Arc::new(MockTools), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create(json!(["wait"]))).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let hold = server.hold_next_follow().expect("the ConnectionHub exists");
    let attached = client
        .rpc("session.attach", json!({"sessionId": sid}))
        .await;
    assert_ok(&attached);
    wait(&hold.waiting, "the first follow task").await;
    let input = json!({
        "sessionId": sid, "branchId": "main", "text": "tool:wait {\"millis\":60000}"
    });
    assert_ok(&client.rpc("session.submit", input).await);
    let mut live = Vec::new();
    loop {
        let event = client.notice("session.event").await["params"]["event"].clone();
        let tool_started = event["type"] == "step" && event["name"] == "tool-use-start";
        live.push(event);
        if tool_started {
            break;
        }
    }
    let reattach = client
        .send("session.attach", json!({"sessionId": sid}))
        .await;
    wait(&hold.cancelled, "the re-attach's retirement").await;
    let stop = client
        .send(
            "session.stop",
            json!({"sessionId": sid, "branchId": "main"}),
        )
        .await;
    let stopped = client.response(stop).await;
    assert_ok(&stopped);
    let idle = client
        .rpc(
            "session.idle",
            json!({"sessionId": sid, "branchId": "main"}),
        )
        .await;
    assert_ok(&idle);
    let through = idle["result"]["sequence"].as_u64().unwrap();
    hold.release.notify_one();
    let reattached = client.response(reattach).await;
    assert_ok(&reattached);
    let new_pin = reattached["result"]["sequence"].as_u64().unwrap();
    assert!(
        new_pin < through,
        "the turn committed events after the new pin"
    );
    let history = client
        .rpc(
            "session.history",
            json!({
                "sessionId": sid, "branchId": "main", "after": new_pin, "limit": 4096,
                "through": through
            }),
        )
        .await;
    assert_ok(&history);
    let expected: Vec<u64> = history["result"]["events"]
        .as_array()
        .expect("a history page")
        .iter()
        .map(|event| event["sequence"].as_u64().unwrap())
        .collect();
    assert!(!expected.is_empty(), "{history}");
    let mut seen: HashSet<u64> = live
        .iter()
        .filter_map(|event| event["sequence"].as_u64())
        .filter(|sequence| *sequence > new_pin)
        .collect();
    while expected.iter().any(|sequence| !seen.contains(sequence)) {
        let event = client.notice("session.event").await["params"]["event"].clone();
        if let Some(sequence) = event["sequence"].as_u64() {
            seen.insert(sequence);
        }
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_close_drains_queued_session_broadcasts() {
    use dim_agent_capabilities::agent_loop::environment_clients::{
        ClientsChanged, clients_changes,
    };

    let server = launch(Arc::new(MockTools), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let agent = client.rpc("agent.create", json!({})).await;
    assert_ok(&agent);
    let agent = &agent["result"]["agentId"];
    let mut params = create(json!([]));
    params["agentId"] = agent.clone();
    let created = client.rpc("session.create", params).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap();
    let follow = server.hold_next_follow().unwrap();
    assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
    wait(&follow.waiting, "the active attachment").await;
    follow.release.notify_one();

    let entered = Arc::new(tokio::sync::Notify::new());
    let blocked = entered.clone();
    let (release, resume) = std::sync::mpsc::channel::<()>();
    let resume = std::sync::Mutex::new(resume);
    let gate = server
        .root()
        .listen::<SessionBroadcast>()
        .name(session_channel(sid))
        .on(move |event, _| {
            if let SessionBroadcastEvent::Fence { recipient, .. } = &event.record
                && recipient == "test.close"
            {
                blocked.notify_one();
                tokio::task::block_in_place(|| {
                    let _ = resume.lock().unwrap().recv();
                });
            }
            async { Ok(None) }
        })
        .unwrap();
    server
        .root()
        .emit(SessionBroadcast::new(
            sid,
            SessionBroadcastEvent::Fence {
                recipient: "test.close".into(),
                token: 1,
            },
        ))
        .unwrap();
    wait(&entered, "the broadcast ahead of close").await;
    server.notify(sid, notice("before close"));
    assert_ok(&client.rpc("agent.close", json!({"agentId":agent})).await);
    let retired = Arc::new(tokio::sync::Notify::new());
    let detached = retired.clone();
    let observer = server
        .root()
        .listen::<ClientsChanged>()
        .name(clients_changes(sid))
        .on(move |_, _| {
            detached.notify_one();
            async { Ok(None) }
        })
        .unwrap();
    drop(release);
    let closed = tokio::time::timeout(Duration::from_secs(20), client.notice("session.closed"))
        .await
        .expect("deadline waiting for notice session.closed");
    assert_eq!(closed["params"]["sessionId"], sid);
    assert!(
        client
            .notices
            .iter()
            .any(|message| message["method"] == "session.notice"
                && message["params"]["data"] == "before close")
    );
    wait(&retired, "release after session.closed").await;
    gate.dispose().await.unwrap();
    observer.dispose().await.unwrap();
    assert!(listeners(&server, sid).is_empty());
    assert_ok(&client.rpc("daemon.ping", json!({})).await);
    assert!(
        !client
            .notices
            .iter()
            .any(|message| message["method"] == "session.closed")
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restored_session_cannot_send_events_to_its_previous_attachment() {
    let directory = private_temp_dir("dim-reattach-");
    let (server, agent) = launch_with_agent(
        Arc::new(MockTools),
        ServerConfig {
            database_path: Some(directory.path().join("sessions.sqlite")),
            ..Default::default()
        },
    )
    .await;
    let mut old = Client::new_version(&server, false, 3).await;
    let sid = historical(&mut old).await;
    let attach = json!({"sessionId":sid});
    let replay = server.hold_next_attach_replay().unwrap();
    assert_ok(&old.rpc("session.attach", attach.clone()).await);
    wait(&replay.entered, "old attachment before replay").await;
    let original = agent.get_session(&sid).unwrap();
    let instance = original.instance().unwrap();
    original.close().await.unwrap();

    let mut current = Client::new_version(&server, false, 3).await;
    assert_ok(&current.rpc("session.attach", attach.clone()).await);
    assert_ne!(
        agent.get_session(&sid).unwrap().instance().unwrap(),
        instance
    );
    let submitted = current
        .rpc(
            "session.submit",
            json!({
                "sessionId":sid,"branchId":"main","text":"new instance"
            }),
        )
        .await;
    assert_ok(&submitted);
    assert_ok(
        &current
            .rpc("session.idle", json!({"sessionId":sid,"branchId":"main"}))
            .await,
    );
    let events: Vec<_> = current
        .notices
        .iter()
        .filter(|message| message["method"] == "session.event")
        .collect();
    assert!(!events.is_empty());
    replay.release.notify_one();
    let closed = old.notice("session.closed").await;
    assert_eq!(closed["params"]["sessionId"], sid);
    assert_ok(&old.rpc("daemon.ping", json!({})).await);
    for event in events {
        assert!(
            !old.notices.contains(event),
            "received a restored session's event: {event}"
        );
    }
    assert!(
        !old.notices
            .iter()
            .any(|message| message["method"] == "session.closed")
    );
    server.notify(&sid, notice("still attached"));
    assert_eq!(
        current.notice("session.notice").await["params"]["data"],
        "still attached"
    );
    assert!(
        !current
            .notices
            .iter()
            .any(|message| message["method"] == "session.closed")
    );
    assert_ok(&current.rpc("session.detach", attach).await);
    server.shutdown();
    server.join().await.unwrap();
}

fn listeners(server: &RunningServer, sid: &str) -> HashSet<u64> {
    let channel = session_channel(sid);
    server
        .root()
        .subscriptions()
        .into_iter()
        .filter(|entry| entry.name == channel)
        .map(|entry| entry.id)
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attachment_listeners_retire_on_replacement_detach_disconnect_and_failed_registration() {
    let (server, agent) = launch_with_agent(Arc::new(MockTools), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let sid = historical(&mut client).await;
    let attach = json!({"sessionId":sid});
    let baseline = listeners(&server, &sid);
    let mut previous = baseline.clone();
    for _ in 0..2 {
        let follow = server.hold_next_follow().unwrap();
        assert_ok(&client.rpc("session.attach", attach.clone()).await);
        wait(&follow.waiting, "the replacement subscription").await;
        follow.release.notify_one();
        let current = listeners(&server, &sid);
        assert_eq!(current.len(), baseline.len() + 1);
        assert_eq!(current.difference(&previous).count(), 1);
        previous = current;
    }
    assert_ok(&client.rpc("session.detach", attach.clone()).await);
    assert_eq!(listeners(&server, &sid), baseline);

    assert_ok(&client.rpc("session.attach", attach.clone()).await);
    let Transport::Unix(mut stream) = client.transport else {
        unreachable!()
    };
    stream.shutdown().await.unwrap();
    settled(
        "the connection shut down",
        tokio::io::copy(&mut stream, &mut tokio::io::sink()),
    )
    .await
    .unwrap();
    assert_eq!(listeners(&server, &sid), baseline);

    let mut other = Client::new_version(&server, false, 3).await;
    let registration = server.hold_next_attach_registration().unwrap();
    let request = other.send("session.attach", attach).await;
    wait(&registration.entered, "attach before registration").await;
    agent.get_session(&sid).unwrap().close().await.unwrap();
    registration.release.notify_one();
    let reply = other.response(request).await;
    assert_eq!(
        reply["error"]["data"]["appError"], "session_closed",
        "{reply}"
    );
    assert!(listeners(&server, &sid).is_empty());
    server.shutdown();
    server.join().await.unwrap();
}
