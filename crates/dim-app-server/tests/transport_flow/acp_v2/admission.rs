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
    let reply = json!({"jsonrpc":"2.0","id":request["id"],"result":{
        "outcome":{"outcome":"selected","optionId":"allow_once"}}});
    peer.stream
        .get_mut()
        .write_all(format!("{reply}\n").as_bytes())
        .await
        .unwrap();
    loop {
        let f = peer.read().await;
        if f["params"]["sessionId"] == child && f["params"]["update"]["state"] == "idle" {
            assert_eq!(f["params"]["update"]["stopReason"], "end_turn");
            break;
        }
    }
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

async fn reuse(reverse: bool) {
    let home = temp_dir("dim-acp-admission-");
    let cwd = home.path().canonicalize().unwrap();
    let mut dispatch = HeldDispatch::new();
    let (server, mut native, lead) = subagent_server(&home, Arc::new(AtomicUsize::new(0)), |b| {
        dispatch.install(b)
    })
    .await;
    assert_ok(
        &native
            .rpc("session.attach", json!({"sessionId":lead}))
            .await,
    );
    let session = server.agent().unwrap().get_session(&lead).unwrap();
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
    let mut peer = Peer::connect(&server).await;
    peer.initialize().await;
    peer.ok("session/resume", json!({"sessionId":lead,"cwd":cwd}))
        .await;
    let mut work = json!({"action":"request","title":"Off branch","profile":{
            "name":"off-branch-worker","description":"work",
            "systemPrompt":"work","tools":["agent","danger"]},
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
    let member = &detail["result"]["descriptor"]["member"];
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
            let mut states = vec![];
            loop {
                let f = peer.read().await;
                if f["id"] == id {
                    assert!(f["result"].is_object(), "{f}");
                    break;
                }
                states.push(f["params"].clone());
            }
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
