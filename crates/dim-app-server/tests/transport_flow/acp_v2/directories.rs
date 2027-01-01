use super::*;
use dim_agent_capabilities::model_provider::{ModelProgress, ModelProvider, set_progress_for_test};
use dim_app_server::permissions::session_grants::testing::hold;
use std::os::unix::fs::PermissionsExt;

const SET: &str = "session.additional_directories.set";

#[tokio::test]
async fn additional_directories_replacements_wait_for_validation_in_both_orders() {
    let home = private_temp_dir("order-");
    let root = home.path().canonicalize().unwrap();
    let cwd = root.join("main");
    let extra = root.join("extra");
    std::fs::create_dir(&cwd).unwrap();
    std::fs::create_dir(&extra).unwrap();
    let (server, mut client) = session_grants::directory_server(&root).await;
    let created = client.rpc("session.create", json!({"cwd":cwd})).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    let empty = json!({"sessionId":id,"directories":[]});
    let listed = json!({"sessionId":id,"directories":[extra]});
    for (first, last) in [(&listed, &empty), (&empty, &listed)] {
        assert_ok(&client.rpc(SET, last.clone()).await);
        let mut slow = hold(id);
        let a = client.send(SET, first.clone()).await;
        settled("first validation", &mut slow.validating)
            .await
            .unwrap();
        let mut later = hold(id);
        let b = client.send(SET, last.clone()).await;
        settled("second replacement", &mut later.arrived)
            .await
            .unwrap();
        drop(slow);
        settled("next validation", &mut later.validating)
            .await
            .unwrap();
        assert_eq!(json!(directories(&server, id).await), first["directories"]);
        drop(later);
        assert_ok(&client.response(a).await);
        assert_ok(&client.response(b).await);
        assert_eq!(json!(directories(&server, id).await), last["directories"]);
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test]
async fn additional_directories_cancel_then_reopen_clears_the_in_flight_list() {
    let home = private_temp_dir("cancel-");
    let root = home.path().canonicalize().unwrap();
    let cwd = root.join("main");
    let extra = root.join("extra");
    std::fs::create_dir(&cwd).unwrap();
    std::fs::create_dir(&extra).unwrap();
    let (server, _) = session_grants::directory_server(&root).await;
    let mut peer = directory_peer(&server, true).await;
    let created = peer.ok("session/new", json!({"cwd":cwd})).await;
    let id = created["sessionId"].as_str().unwrap();
    let mut slow = hold(extra.to_str().unwrap());
    let first = peer
        .send(
            "session/resume",
            json!({"sessionId":id,"cwd":cwd,"additionalDirectories":[extra]}),
        )
        .await;
    settled("validation", &mut slow.validating).await.unwrap();
    peer.notify("$/cancel_request", json!({"requestId":first}))
        .await;
    assert_eq!(peer.reply(first).await["error"]["code"], -32800);
    let mut clear = hold(id);
    let second = peer
        .send("session/resume", json!({"sessionId":id,"cwd":cwd}))
        .await;
    settled("clear reached server", &mut clear.arrived)
        .await
        .unwrap();
    drop(slow);
    settled("clear starts", &mut clear.validating)
        .await
        .unwrap();
    assert_eq!(directories(&server, id).await, [extra]);
    drop(clear);
    let response = peer.reply(second).await;
    assert!(response["result"].is_object(), "{response}");
    assert!(directories(&server, id).await.is_empty());
    peer.finish().await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test]
async fn additional_directories_validation_times_out_without_publishing_or_replacing() {
    let home = private_temp_dir("deadline-");
    let root = home.path().canonicalize().unwrap();
    let cwd = root.join("main");
    let extra = root.join("extra");
    let slow = root.join("slow");
    for path in [&cwd, &extra, &slow] {
        std::fs::create_dir(path).unwrap();
    }
    let (server, mut client) = session_grants::directory_server(&root).await;
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":cwd,"additionalDirectories":[extra]}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    let existing = json!({"sessionId":id});
    let mut observer = Client::new_version(&server, false, 4).await;
    assert_ok(&observer.rpc("session.attention.watch", json!({})).await);
    for (method, params) in [
        (
            "session.create",
            json!({"cwd":cwd,"additionalDirectories":[extra,slow]}),
        ),
        (
            "session.fork",
            json!({"sessionId":id,"at":0,"additionalDirectories":[extra,slow]}),
        ),
        (SET, json!({"sessionId":id,"directories":[slow]})),
    ] {
        let mut stuck = hold(slow.to_str().unwrap());
        let request = client.send(method, params).await;
        settled("slow directory", &mut stuck.validating)
            .await
            .unwrap();
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(5)).await;
        tokio::time::resume();
        let result = client.response(request).await;
        assert_eq!(
            result["error"]["data"]["appError"], "directory_timeout",
            "{result}"
        );
        assert!(
            result["error"]["message"]
                .as_str()
                .unwrap()
                .contains("Try again")
        );
        assert_eq!(directories(&server, id).await, std::slice::from_ref(&extra));
        let list = observer
            .rpc(
                "session.summaries",
                json!({"includeClosed":true,"archived":"include"}),
            )
            .await;
        assert_eq!(list["result"].as_array().unwrap().len(), 1);
        assert!(observer.notices.is_empty(), "{:?}", observer.notices);
        if method == SET {
            assert_ok(
                &client
                    .rpc(SET, json!({"sessionId":id,"directories":[slow]}))
                    .await,
            );
            assert_eq!(directories(&server, id).await, std::slice::from_ref(&slow));
            assert_ok(&client.rpc("session.close", existing.clone()).await);
        }
        drop(stuck);
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[derive(Clone, Copy)]
enum WhileOffline {
    Stream,
    Replace,
    Clear,
    Unload,
}

#[tokio::test]
async fn additional_directories_use_the_loaded_session_on_reconnect() {
    for v2 in [false, true] {
        for action in [
            WhileOffline::Replace,
            WhileOffline::Clear,
            WhileOffline::Unload,
            WhileOffline::Stream,
        ] {
            reconnect(v2, action).await;
        }
    }
}

async fn reconnect(v2: bool, action: WhileOffline) {
    let home = private_temp_dir("stream-");
    let root = home.path().canonicalize().unwrap();
    let cwd = root.join("main");
    let extra = root.join("extra");
    std::fs::create_dir(&cwd).unwrap();
    std::fs::create_dir(&extra).unwrap();
    let (server, _) = session_grants::directory_server(&root).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let endpoint = root.join("bridge.sock");
    let listener = tokio::net::UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let upstream = server.unix_path.clone().unwrap();
    let (resume, online) = oneshot::channel();
    let (interrupted, disconnected) = oneshot::channel();
    let (cut, offline) = oneshot::channel::<()>();
    let bridge = tokio::spawn(async move {
        {
            let (mut rx, _) = listener.accept().await.unwrap();
            let mut tx = UnixStream::connect(&upstream).await.unwrap();
            tokio::select! {
                _ = offline => {}
                _ = tokio::io::copy_bidirectional(&mut rx, &mut tx) => panic!("early EOF"),
            }
        }
        let (rx, _) = listener.accept().await.unwrap();
        interrupted.send(()).unwrap();
        online.await.unwrap();
        let tx = UnixStream::connect(&upstream).await.unwrap();
        let (requests, mut replies) = rx.into_split();
        let (mut responses, mut writer) = tx.into_split();
        let forward = async {
            let mut requests = BufReader::new(requests).lines();
            while let Some(line) = requests.next_line().await.unwrap() {
                let frame: Value = serde_json::from_str(&line).unwrap();
                assert_ne!(frame["method"], SET, "{frame}");
                assert!(frame["params"].get("additionalDirectories").is_none());
                writer
                    .write_all(format!("{line}\n").as_bytes())
                    .await
                    .unwrap();
            }
        };
        tokio::select! {
            _=forward=>{},
            _=tokio::io::copy(&mut responses,&mut replies)=>{},
        }
    });
    let mut peer = Peer::connect_to(endpoint, None).await;
    if v2 {
        peer.initialize().await;
    } else {
        peer.ok(
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":{}}),
        )
        .await;
    }
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":cwd,"permissionPolicy":{"preset":"workspace-write"}}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    let args = json!({"sessionId":id,"cwd":cwd,"mcpServers":[],"additionalDirectories":[extra]});
    peer.ok("session/resume", args.clone()).await;
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    assert_eq!(directories(&server, id).await, std::slice::from_ref(&extra));
    peer.updates.clear();
    let switch = v2.then(|| dim_acp::lookup_gate::install(format!("switched:{id}")));
    let mut expected = vec![extra.clone()];
    if matches!(action, WhileOffline::Stream) {
        let provider = server
            .agent()
            .unwrap()
            .get_session(id)
            .unwrap()
            .line("main")
            .unwrap()
            .service::<ModelProvider>()
            .unwrap();
        let progress = |count| {
            set_progress_for_test(
                &provider,
                ModelProgress {
                    turn_id: Some("turn".into()),
                    request_id: Some("request".into()),
                    text_part_id: Some("part".into()),
                    text: "x".repeat(count),
                    ..Default::default()
                },
            )
        };
        client.notice("session.model.progress").await;
        progress(1);
        client.notice("session.model.progress").await;
        cut.send(()).unwrap();
        disconnected.await.unwrap();
        let mut resume = Some(resume);
        for n in 2..=300 {
            if n == 150 {
                resume.take().unwrap().send(()).unwrap();
            }
            progress(n);
            let notice = client.notice("session.model.progress").await;
            assert_eq!(notice["params"]["text"].as_str().unwrap().len(), n);
        }
    } else {
        cut.send(()).unwrap();
        disconnected.await.unwrap();
        expected.clear();
        if matches!(action, WhileOffline::Unload) {
            assert_ok(&client.rpc("session.detach", json!({"sessionId":id})).await);
            let agent = server.agent().unwrap();
            settled("unload while disconnected", async {
                while agent.get_session(id).is_some() || server.has_session_slot(id) {
                    server.unload_idle_sessions().await;
                    tokio::task::yield_now().await;
                }
            })
            .await;
        } else {
            if matches!(action, WhileOffline::Replace) {
                let other = root.join("other");
                std::fs::create_dir(&other).unwrap();
                expected.push(other);
            }
            assert_ok(
                &client
                    .rpc(SET, json!({"sessionId":id,"directories":expected}))
                    .await,
            );
        }
        resume.send(()).unwrap();
    }
    if let Some((ready, release)) = switch {
        settled("v2 switched", ready).await.unwrap();
        release.send(()).unwrap();
    } else {
        peer.wait_update(|u| u["_meta"]["dim/history"]["replace"] == true)
            .await;
    }
    peer.ok("session/list", json!({})).await;
    assert!(
        !peer.updates.iter().any(|u| u["sessionUpdate"] == "notice"),
        "{:?}",
        peer.updates
    );
    assert_eq!(directories(&server, id).await, expected);
    peer.finish().await;
    bridge.await.unwrap();
    if matches!(action, WhileOffline::Unload) {
        assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
        session_grants::verify_reopen(&server, &mut client, id, args, &extra, v2).await;
    }
    server.shutdown();
    server.join().await.unwrap();
}
