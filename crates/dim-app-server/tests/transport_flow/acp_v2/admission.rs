use super::super::model_get::HeldDispatch;
use super::*;
use dim_agent_types::{CollaborationRequestData, CollaborationTarget, EventKind};

async fn permission(peer: &mut Peer, child: &str) -> (Value, Vec<Value>) {
    let mut updates = vec![];
    loop {
        let f = peer.read().await;
        if f["method"] == "session/request_permission" {
            assert_eq!(f["params"]["sessionId"], child);
            return (f, updates);
        }
        updates.push(f["params"].clone());
    }
}

async fn approve(peer: &mut Peer, request: Value, child: &str) {
    allow(peer, request).await;
    loop {
        let f = peer.read().await;
        if f["params"]["sessionId"] == child && f["params"]["update"]["state"] == "idle" {
            assert_eq!(f["params"]["update"]["stopReason"], "end_turn");
            break;
        }
    }
}

async fn allow(peer: &mut Peer, request: Value) {
    let reply = json!({"jsonrpc":"2.0","id":request["id"],"result":{
        "outcome":{"outcome":"selected","optionId":"allow_once"}}});
    peer.stream
        .get_mut()
        .write_all(format!("{reply}\n").as_bytes())
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn off_branch_approval_followed_by_default_branch_work() {
    tokio::time::timeout(FLOW_GUARD, reuse(false))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn first_request_is_dispatched_after_the_second_finishes() {
    tokio::time::timeout(FLOW_GUARD, reuse(true)).await.unwrap();
}

async fn with_default_sibling(server: &RunningServer, native: &mut Client, lead: &str) -> String {
    assert_ok(
        &native
            .rpc("session.attach", json!({"sessionId":lead}))
            .await,
    );
    let session = server.agent().unwrap().get_session(lead).unwrap();
    assert_ok(
        &native
            .rpc(
                "session.submit",
                json!({
        "sessionId":lead,"branchId":"main","text":"ready","mode":"queue"}),
            )
            .await,
    );
    session.idle("main").await.unwrap();
    let created = native
        .rpc(
            "session.branch_create",
            json!({
        "sessionId":lead,"parentBranchId":"main","prompt":"sibling",
        "at":session.line("main").unwrap().timeline().sequence()}),
        )
        .await;
    assert_ok(&created);
    let sibling = created["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(sibling).await.unwrap();
    assert_ok(
        &native
            .rpc(
                "session.branch_set_default",
                json!({"sessionId":lead,"branchId":sibling}),
            )
            .await,
    );
    sibling.to_owned()
}

async fn submit_off_branch(native: &mut Client, lead: &str) -> (Value, Value, Value) {
    submit_member(native, lead, &["agent", "danger"]).await
}

async fn submit_member(native: &mut Client, lead: &str, tools: &[&str]) -> (Value, Value, Value) {
    let work = json!({"action":"request","title":"Off branch","profile":{
            "name":"off-branch-worker","description":"work",
            "systemPrompt":"work","tools":tools},
        "prompt":"tool:danger {\"command\":\"cargo check\"}"});
    assert_ok(
        &native
            .rpc(
                "session.submit",
                json!({"sessionId":lead,"branchId":"main",
        "text":format!("tool:agent {work}"),"mode":"queue"}),
            )
            .await,
    );
    let approval = native.notice("approval.request").await;
    let detail = native
        .rpc(
            "session.collaboration.approval.get",
            json!({
        "sessionId":lead,"branchId":"main","requestId":approval["params"]["requestId"]}),
        )
        .await;
    assert_ok(&detail);
    (
        work,
        approval["params"]["requestId"].clone(),
        detail["result"]["descriptor"].clone(),
    )
}

async fn read_through_reply(peer: &mut Peer, id: u64, wait_idle: Option<&str>) -> Vec<Value> {
    let mut frames = Vec::new();
    let mut answered = false;
    let mut marked = false;
    let mut mirrored = false;
    while !answered || wait_idle.is_some() && !mirrored {
        let f = peer.read().await;
        if f["id"] == id {
            assert!(f["result"].is_object(), "{f}");
            assert!(wait_idle.is_none() || marked);
            answered = true;
            continue;
        }
        let params = &f["params"];
        let update = &params["update"];
        if let Some(child) = wait_idle {
            if params["sessionId"] == child && update["sessionUpdate"] == "replay_complete" {
                assert!(!marked);
                marked = true;
            }
            mirrored |=
                marked && update["sessionId"] == child && update["state"]["state"] == "idle";
        }
        frames.push(params.clone());
    }
    frames
}

async fn reuse(reverse: bool) {
    let home = temp_dir("dim-acp-admission-");
    let cwd = home.path().canonicalize().unwrap();
    let mut dispatch = HeldDispatch::new();
    let (server, mut native, lead) = subagent_server(&home, Arc::new(AtomicUsize::new(0)), |b| {
        dispatch.install(b)
    })
    .await;
    let sibling = with_default_sibling(&server, &mut native, &lead).await;
    let sibling = sibling.as_str();
    let session = server.agent().unwrap().get_session(&lead).unwrap();
    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    peer.ok("session/resume", json!({"sessionId":lead,"cwd":cwd}))
        .await;
    let (mut work, _, descriptor) = submit_off_branch(&mut native, &lead).await;
    let member = &descriptor["member"];
    let child = json!(["subagent", lead, member["sessionId"]]).to_string();
    let (approval, updates) = permission(&mut peer, &child).await;
    assert!(updates.iter().any(|p| p["update"]["sessionId"] == child));
    assert!(!updates.iter().any(|p| p["sessionId"] == child));
    approve(&mut peer, approval, &child).await;
    session.idle("main").await.unwrap();
    work.as_object_mut().unwrap().remove("profile");
    work["agentId"] = member["agentId"].clone();
    work["sessionId"] = member["sessionId"].clone();
    work["title"] = json!("New task");
    work["prompt"] = json!("tool:danger {\"command\":\"cargo test\"}");
    if reverse {
        let line = session.line(sibling).unwrap();
        let timeline = line.timeline();
        dispatch.pause(timeline, sibling).await;
        let first = timeline
            .append(
                EventKind::CollaborationRequest(CollaborationRequestData {
                    turn_id: "earlier".into(),
                    request_id: "request".into(),
                    call_id: "first".into(),
                    target: CollaborationTarget::Member {
                        agent_id: member["agentId"].as_str().unwrap().into(),
                        session_id: member["sessionId"].as_str().unwrap().into(),
                    },
                    prompt: work["prompt"].as_str().unwrap().into(),
                    title: Some("New task".into()),
                })
                .into(),
            )
            .unwrap();
        work["title"] = json!("Overtaking task");
        work["prompt"] = json!("tool:danger {\"command\":\"cargo build\"}");
        assert_ok(
            &native
                .rpc(
                    "session.submit",
                    json!({"sessionId":lead,"branchId":"main",
            "text":format!("tool:agent {work}"),"mode":"queue"}),
                )
                .await,
        );
        let (approval, states) = permission(&mut peer, &child).await;
        assert!(
            states
                .iter()
                .any(|p| p["sessionId"] == child && p["update"]["state"] == "unknown"),
            "{states:?}"
        );
        assert!(states.iter().any(
            |p| p["update"]["sessionId"] == child && p["update"]["state"]["state"] == "unknown"
        ));
        assert!(states.iter().any(|p| p["sessionId"] == lead
            && p["update"]["background"] == json!([{"type":"subagent","sessionId":child}])));
        let pending = native
            .rpc(
                "session.collaboration.pending",
                json!({"sessionId":lead,"branchId":"main"}),
            )
            .await;
        assert_ok(&pending);
        let later = &pending["result"]["requests"][0];
        assert_eq!(later["request"]["title"], "Overtaking task");
        assert!(later["startedAt"].as_u64().unwrap() >= first.create_at);
        approve(&mut peer, approval, &child).await;
        session.idle("main").await.unwrap();
        dispatch.release();
    } else {
        assert_ok(
            &native
                .rpc(
                    "session.submit",
                    json!({"sessionId":lead,"branchId":sibling,
            "text":format!("tool:agent {work}"),"mode":"queue"}),
                )
                .await,
        );
    }
    let (approval, live) = permission(&mut peer, &child).await;
    assert!(
        live.iter()
            .any(|p| p["sessionId"] == child && p["update"]["state"] == "running"),
        "{live:?}"
    );
    let replay = json!({"sessionId":lead,"cwd":cwd,"replayFrom":{"type":"start"}});
    for active in [true, false] {
        if !active {
            approve(&mut peer, approval.clone(), &child).await;
            session.idle(sibling).await.unwrap();
        }
        for _ in 0..2 {
            let pending = native
                .rpc(
                    "session.collaboration.pending",
                    json!({"sessionId":lead,"branchId":sibling}),
                )
                .await;
            assert_ok(&pending);
            let rows = pending["result"]["requests"].as_array().unwrap();
            assert_eq!(rows.len(), usize::from(active));
            if active {
                assert_eq!(rows[0]["delivery"]["session_id"], member["sessionId"]);
                assert_eq!(rows[0]["request"]["title"], "New task");
            }
            let id = peer.send("session/resume", replay.clone()).await;
            let states =
                read_through_reply(&mut peer, id, (!active).then_some(child.as_str())).await;
            assert_eq!(
                states
                    .iter()
                    .rev()
                    .find(|p| p["update"]["sessionId"] == child && p["update"]["title"].is_string())
                    .unwrap()["update"]["title"],
                "New task"
            );
            let state = &states
                .iter()
                .rev()
                .find(|p| p["sessionId"] == child)
                .unwrap()["update"];
            let mirror = &states
                .iter()
                .rev()
                .find(|p| p["update"]["sessionId"] == child && p["update"]["state"].is_object())
                .unwrap()["update"]["state"];
            let root = &states
                .iter()
                .rev()
                .find(|p| p["sessionId"] == lead && p["update"]["sessionUpdate"] == "state_update")
                .unwrap()["update"];
            assert_eq!(state["state"], if active { "running" } else { "idle" });
            assert_eq!(state["state"], mirror["state"]);
            if !active {
                assert_eq!(state["stopReason"], "end_turn");
                assert_eq!(mirror["stopReason"], "end_turn");
            }
            assert_eq!(
                root["background"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|v| v["sessionId"] == child),
                active
            );
        }
    }
    peer.finish().await;
    drop(native);
    drop(session);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn result_received_during_switch_to_member_branch() {
    tokio::time::timeout(FLOW_GUARD, recover_result(false))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn result_received_after_reuse_on_reconnected_sibling() {
    tokio::time::timeout(FLOW_GUARD, recover_result(true))
        .await
        .unwrap();
}

async fn completed(native: &mut Client) -> Value {
    loop {
        let notice = native.notice("session.event").await;
        let event = &notice["params"]["event"];
        if event["type"] == "collaboration" && event["name"] == "result" {
            assert_eq!(event["data"]["status"], "completed");
            return event.clone();
        }
    }
}

async fn recover_result(reconnect: bool) {
    use std::os::unix::fs::PermissionsExt;
    let home = temp_dir("dim-acp-admission-");
    let cwd = home.path().canonicalize().unwrap();
    let (server, mut native, lead) =
        subagent_server(&home, Arc::new(AtomicUsize::new(0)), |_| {}).await;
    with_default_sibling(&server, &mut native, &lead).await;
    let session = server.agent().unwrap().get_session(&lead).unwrap();
    let dir = private_temp_dir("acp-member-");
    let endpoint = dir.path().join("relay");
    let listener = tokio::net::UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let path = server.unix_path.clone().unwrap();
    let (cut, cutting) = oneshot::channel::<()>();
    let (blocked, paused) = oneshot::channel();
    let (release, go) = oneshot::channel();
    let (passed, mut forwarded) = oneshot::channel();
    let relay = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut upstream = UnixStream::connect(&path).await.unwrap();
        let mut gate = Some((blocked, go));
        if reconnect {
            tokio::select! {
                _ = cutting => {},
                _ = tokio::io::copy_bidirectional(&mut socket, &mut upstream) => {
                    panic!("early disconnect")
                },
            }
            drop(socket);
            drop(upstream);
            let (blocked, go) = gate.take().unwrap();
            blocked.send(()).unwrap();
            (socket, _) = listener.accept().await.unwrap();
            go.await.unwrap();
            upstream = UnixStream::connect(&path).await.unwrap();
        }
        let (requests, mut replies) = socket.into_split();
        let (responses, mut write) = upstream.into_split();
        let receive = async {
            let mut passed = Some(passed);
            let mut responses = BufReader::new(responses).lines();
            while let Some(line) = responses.next_line().await.unwrap() {
                let f: Value = serde_json::from_str(&line).unwrap();
                if replies
                    .write_all(format!("{line}\n").as_bytes())
                    .await
                    .is_err()
                {
                    break;
                }
                let event = &f["params"]["event"];
                if f["method"] == "session.event"
                    && event["type"] == "collaboration"
                    && event["name"] == "result"
                    && let Some(tx) = passed.take()
                {
                    tx.send(event["id"].clone()).unwrap();
                }
            }
        };
        let send = async {
            let mut requests = BufReader::new(requests).lines();
            while let Some(line) = requests.next_line().await.unwrap() {
                let frame: Value = serde_json::from_str(&line).unwrap();
                if frame["method"] == "session.turn.get"
                    && frame["params"]["branchId"] == "main"
                    && let Some((blocked, go)) = gate.take()
                {
                    blocked.send(()).unwrap();
                    go.await.unwrap();
                }
                write
                    .write_all(format!("{line}\n").as_bytes())
                    .await
                    .unwrap();
            }
        };
        tokio::select! {
            _ = send => {},
            _ = receive => {},
        }
    });
    let mut peer = Peer::connect_to(endpoint, None).await;
    peer.initialize().await;
    peer.ok("session/resume", json!({"sessionId":lead,"cwd":cwd}))
        .await;
    let (mut work, approval, descriptor) = submit_off_branch(&mut native, &lead).await;
    let member = &descriptor["member"];
    let child = json!(["subagent", lead, member["sessionId"]]).to_string();
    permission(&mut peer, &child).await;
    let replay = json!({"sessionId":lead,"cwd":cwd,"replayFrom":{"type":"start"}});
    peer.updates.clear();
    peer.ok("session/resume", replay.clone()).await;
    assert!(
        peer.updates
            .iter()
            .any(|u| u["sessionId"] == child && u["state"]["state"] == "unknown")
    );
    if reconnect {
        cut.send(()).unwrap();
    } else {
        assert_ok(
            &native
                .rpc(
                    "session.branch_set_default",
                    json!({"sessionId":lead,"branchId":"main"}),
                )
                .await,
        );
    }
    paused.await.unwrap();
    assert_ok(
        &native
            .rpc(
                "approval.respond",
                json!({"sessionId":lead,"branchId":"main",
        "requestId":approval,"decision":"allow"}),
            )
            .await,
    );
    let old = completed(&mut native).await;
    assert_eq!(old["data"]["request_event_id"], descriptor["delegationId"]);
    session.idle("main").await.unwrap();
    if !reconnect {
        assert_eq!((&mut forwarded).await.unwrap(), old["id"]);
    }
    release.send(()).unwrap();
    let mut frames = vec![];
    if reconnect {
        loop {
            let frame = peer.read().await;
            if frame["params"]["update"]["sessionUpdate"] == "config_option_update" {
                break;
            }
        }
        work.as_object_mut().unwrap().remove("profile");
        work["agentId"] = member["agentId"].clone();
        work["sessionId"] = member["sessionId"].clone();
        work["title"] = json!("New task");
        work["prompt"] = json!("tool:danger {\"command\":\"cargo test\"}");
        assert_ok(
            &native
                .rpc(
                    "session.submit",
                    json!({"sessionId":lead,"branchId":"main",
            "text":format!("tool:agent {work}"),"mode":"queue"}),
                )
                .await,
        );
        let (request, _) = permission(&mut peer, &child).await;
        allow(&mut peer, request).await;
        let new = completed(&mut native).await;
        assert_eq!(forwarded.await.unwrap(), new["id"]);
        assert_eq!(new["data"]["session_id"], member["sessionId"]);
        assert_ne!(
            new["data"]["request_event_id"],
            old["data"]["request_event_id"]
        );
        assert_eq!(new["data"]["session_id"], old["data"]["session_id"]);
        session.idle("main").await.unwrap();
    } else {
        loop {
            let frame = peer.read().await;
            frames.push(frame["params"].clone());
            let u = &frame["params"]["update"];
            if u["sessionId"] == child && u["state"]["state"] == "idle" {
                break;
            }
        }
    }
    for _ in 0..if reconnect { 2 } else { 1 } {
        let id = if reconnect {
            peer.send("session/resume", replay.clone()).await
        } else {
            peer.send("session/list", json!({})).await
        };
        frames.extend(read_through_reply(&mut peer, id, reconnect.then_some(child.as_str())).await);
        assert!(
            frames
                .iter()
                .any(|p| p["sessionId"] == child && p["update"]["stopReason"] == "end_turn"),
            "{frames:?}"
        );
        assert!(frames.iter().any(|p| p["update"]["sessionId"] == child
            && p["update"]["state"]["stopReason"] == "end_turn"));
        frames.clear();
    }
    peer.finish().await;
    relay.await.unwrap();
    drop(native);
    drop(session);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn inherited_member_append_is_delivered_once_live_and_on_replay() {
    tokio::time::timeout(FLOW_GUARD, async {
        let home = temp_dir("dim-acp-inherited-");
        let cwd = home.path().canonicalize().unwrap();
        let (server, mut native, lead) =
            subagent_server(&home, Arc::new(AtomicUsize::new(0)), |_| {}).await;
        assert_ok(
            &native
                .rpc("session.attach", json!({"sessionId":lead}))
                .await,
        );
        let mut live = Peer::connect(&server).await;
        live.initialize().await;
        live.ok("session/resume", json!({"sessionId":lead,"cwd":cwd}))
            .await;
        let (mut work, _, descriptor) =
            submit_member(&mut native, &lead, &["agent", "danger", "branch"]).await;
        let member = &descriptor["member"];
        let id = member["sessionId"].as_str().unwrap();
        let child = json!(["subagent", lead, id]).to_string();
        let (approval, _) = permission(&mut live, &child).await;
        assert_ok(&native.rpc("session.attach", json!({"sessionId":id})).await);
        let submit = async |native: &mut Client, mode: &str, text: &str| {
            let r = native
                .rpc(
                    "session.submit",
                    json!({
                        "sessionId":id,"branchId":"main","mode":mode,"text":text
                    }),
                )
                .await;
            assert_ok(&r);
            r["result"]["event"].clone()
        };
        let withdrawn = submit(&mut native, "queue", "withdrawn").await;
        let deleted = native
            .rpc(
                "session.input.withdraw",
                json!({
                    "sessionId":id,"branchId":"main","inputId":withdrawn["id"]
                }),
            )
            .await;
        assert_eq!(deleted["result"]["status"], "deleted", "{deleted}");
        let mirrored_idle = |params: &Value| {
            params["sessionId"] == lead
                && params["update"]["sessionId"] == child
                && params["update"]["state"]["state"] == "idle"
        };
        approve(&mut live, approval, &child).await;
        while !mirrored_idle(&live.read().await["params"]) {}
        let idle = async |native: &mut Client, session: &str, branch: &str| {
            assert_ok(
                &native
                    .rpc(
                        "session.idle",
                        json!({"sessionId":session,"branchId":branch}),
                    )
                    .await,
            );
        };
        idle(&mut native, &lead, "main").await;
        assert_ok(&native.rpc("session.attach", json!({"sessionId":id})).await);
        let note = submit(&mut native, "append", "carry this note").await;
        idle(&mut native, id, "main").await;
        let replay = json!({"sessionId":lead,"cwd":cwd,"replayFrom":{"type":"start"}});
        let mut shown = Peer::connect(&server).await;
        shown.initialize().await;
        let request = shown.send("session/resume", replay.clone()).await;
        let before = read_through_reply(&mut shown, request, Some(&child)).await;
        let queued = submit(&mut native, "queue", "old branch only").await;
        idle(&mut native, id, "main").await;
        let opened = native.rpc("session.branch_create",json!({
            "sessionId":id,"parentBranchId":"main","at":queued["sequence"],"prompt":"continue"
        })).await;
        assert_ok(&opened);
        let side = opened["result"]["branch"]["branchId"].as_str().unwrap();
        idle(&mut native, id, side).await;
        assert_ok(
            &native
                .rpc(
                    "session.branch_set_default",
                    json!({"sessionId":id,"branchId":side}),
                )
                .await,
        );
        work.as_object_mut().unwrap().remove("profile");
        work["agentId"] = member["agentId"].clone();
        work["sessionId"] = json!(id);
        work["prompt"] = json!("finish on this branch");
        assert_ok(&native.rpc("session.submit",json!({
            "sessionId":lead,"branchId":"main","text":format!("tool:agent {work}"),"mode":"queue"
        })).await);
        idle(&mut native, &lead, "main").await;
        let through_idle = async |peer: &mut Peer| {
            let mut updates = Vec::new();
            let mut mirrored = false;
            let mut reported = false;
            let mut parent_idle = false;
            while !mirrored || !parent_idle {
                let frame = peer.read().await;
                assert_eq!(frame["method"], "session/update", "{frame}");
                let params = &frame["params"];
                let u = &params["update"];
                mirrored |= mirrored_idle(params);
                if params["sessionId"] == lead {
                    reported |= u["sessionUpdate"] == "agent_message_chunk"
                        && u["content"]["text"]
                            .as_str()
                            .is_some_and(|text| text.contains("Echo: finish on this branch"));
                    parent_idle |= reported && u["state"] == "idle" && u["background"] == json!([]);
                }
                updates.push(params.clone());
            }
            updates
        };
        let unseen = through_idle(&mut live).await;
        let seen = through_idle(&mut shown).await;
        let request = live.send("session/resume", replay).await;
        let replayed = read_through_reply(&mut live, request, Some(&child)).await;
        for (label, frames, count) in [
            ("before", before, 1),
            ("live", unseen, 1),
            ("shown", seen, 0),
            ("replay", replayed, 1),
        ] {
            let mut found = 0;
            for f in frames.iter().filter(|f| f["sessionId"] == child) {
                let u = &f["update"];
                assert_ne!(u["sessionUpdate"], "notice", "{label} {u}");
                if u["sessionUpdate"] == "user_message" {
                    assert_ne!(u["messageId"], withdrawn["id"]);
                    assert_ne!(u["messageId"], queued["id"]);
                    if u["messageId"] == note["id"] {
                        assert_eq!(u["content"][0]["text"], "carry this note");
                        found += 1;
                    }
                }
            }
            assert_eq!(found, count, "{label}");
        }
        shown.finish().await;
        live.finish().await;
        drop(native);
        server.shutdown();
        server.join().await.unwrap();
    })
    .await
    .unwrap();
}
