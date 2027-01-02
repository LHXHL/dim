use super::*;
use crate::fork::{replace_message, turn_on};
use std::path::Path;

async fn v2_readers(server: &RunningServer, id: &str, cwd: &Path) -> (Peer, Peer) {
    let mut v2 = Peer::connect(server).await;
    let init = json!({
        "protocolVersion":2,"info":{"name":"test","version":"1"},
        "capabilities":{"_meta":{"ai.lody/fork_at_turn":{"version":1}}}
    });
    v2.ok("initialize", init.clone()).await;
    v2.ok(
        "session/resume",
        json!({"sessionId":id,"cwd":cwd,"replayFrom":{"type":"start"}}),
    )
    .await;
    let mut replay = Peer::connect(server).await;
    replay.ok("initialize", init).await;
    (v2, replay)
}

async fn readers(f: &Fixture) -> (Peer, Peer, Peer) {
    let cwd = f.store.0.canonicalize().unwrap();
    let id = &f.id;
    let (v2, replay) = v2_readers(&f.server, id, &cwd).await;
    let endpoint = f.server.unix_path.as_ref().unwrap();
    let (mut v1, _) = tool_live::mount_gateway(endpoint, false).await;
    v1.ok(
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{"_meta":{"lody":{}}}}),
    )
    .await;
    v1.ok(
        "session/load",
        json!({"sessionId":id,"cwd":cwd,"mcpServers":[]}),
    )
    .await;
    (v1, v2, replay)
}

async fn assert_copy(
    replay: &mut Peer,
    cwd: &Path,
    copy: Value,
    messages: &[&str],
    turns: &[String],
) {
    replay.updates.clear();
    replay
        .ok(
            "session/resume",
            json!({
                "sessionId":copy["sessionId"],"cwd":cwd,"replayFrom":{"type":"start"}
            }),
        )
        .await;
    let texts: Vec<_> = replay
        .updates
        .iter()
        .filter(|u| u["sessionUpdate"] == "user_message" && u.get("content").is_some())
        .map(|u| u["content"][0]["text"].as_str().unwrap())
        .collect();
    let copied: Vec<_> = replay
        .updates
        .iter()
        .filter(|u| u["sessionUpdate"] == "agent_message")
        .map(|u| u["_meta"]["ai.lody/turn_id"].as_str().unwrap())
        .collect();
    assert_eq!(texts, messages);
    assert_eq!(copied, turns);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fork_keeps_each_loaded_conversation_after_an_external_edit() {
    let mut f = Fixture::start().await;
    let cwd = f.store.0.canonicalize().unwrap();
    let mut native = Client::new_version(&f.server, false, 3).await;
    let id = f.id.clone();
    assert_ok(&native.rpc("session.attach", json!({"sessionId":id})).await);
    f.peer.ok("session/close", json!({"sessionId":id})).await;
    f.model.1.store(false, Ordering::SeqCst);
    let at = turn_on(&mut native, &id, "main", "original").await;
    let (mut v1, mut v2, mut replay) = readers(&f).await;
    let original = v1
        .updates
        .iter()
        .find_map(|u| u["_meta"]["lody"]["turnId"].as_str())
        .unwrap()
        .to_owned();
    assert!(
        v2.updates
            .iter()
            .any(|u| u["_meta"]["ai.lody/turn_id"] == original)
    );
    v2.updates.clear();
    f.model.1.store(true, Ordering::SeqCst);
    let (child, _) = replace_message(&mut native, &id, "main", at, "edited").await;
    let model = f.call().await;
    v2.wait_update(|u| u["state"] == "running").await;
    model.send(Ok(())).unwrap();
    v2.ended(1).await;
    f.session().idle(&child).await.unwrap();
    let edited = v2
        .updates
        .iter()
        .find_map(|u| u["_meta"]["ai.lody/turn_id"].as_str())
        .unwrap()
        .to_owned();
    assert_ne!(original, edited);
    let destination = tempfile::tempdir().unwrap();
    for with_turn in [false, true] {
        let directory = if with_turn { destination.path() } else { &cwd };
        let mut one = json!({"sessionId":id,"cwd":directory,"mcpServers":[]});
        let mut two = json!({"sessionId":id,"cwd":directory});
        if with_turn {
            one["_meta"] = json!({"lody":{"forkAtTurn":{"version":1,"turnId":original}}});
            two["_meta"] = json!({"ai.lody/fork_at_turn":{"version":1,"turnId":edited}});
        }
        if !with_turn {
            assert_eq!(
                v2.error("session/fork", two.clone(), -32001).await,
                json!({"code":"conversation_changed","sessionId":id})
            );
            v2.ok(
                "session/resume",
                json!({"sessionId":id,"cwd":cwd,"replayFrom":{"type":"start"}}),
            )
            .await;
        }
        let copy = v2.ok("session/fork", two).await;
        assert_copy(
            &mut replay,
            directory,
            copy,
            &["edited"],
            std::slice::from_ref(&edited),
        )
        .await;
        let copy = v1.ok("session/fork", one).await;
        assert!(
            !v1.updates
                .iter()
                .any(|u| u["_meta"]["lody"]["turnId"] == edited)
        );
        assert_copy(
            &mut replay,
            directory,
            copy,
            &["original"],
            std::slice::from_ref(&original),
        )
        .await;
    }
    replay.finish().await;
    v1.finish().await;
    v2.finish().await;
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fork_keeps_replayed_root_turns_after_switching_to_an_idle_child() {
    let store = crate::deletion::Store::new();
    let cwd = store.0.canonicalize().unwrap();
    let (server, agent) = crate::fork::launch_configured(&store, &cwd).await;
    let mut native = Client::new_version(&server, false, 3).await;
    let created = native
        .rpc(
            "session.create",
            json!({"cwd":cwd,"permissionPolicy":{"preset":"workspace-write"}}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    let at = turn_on(&mut native, id, "main", "original").await;
    let (child, _) = replace_message(&mut native, id, "main", at, "edited").await;
    agent.get_session(id).unwrap().idle(&child).await.unwrap();
    let target = json!({"sessionId":id,"branchId":child});
    let latest = native.rpc("session.turn.get", target.clone()).await;
    let edited = latest["result"]["turn"]["turnId"]
        .as_str()
        .unwrap()
        .to_owned();
    let policy = native.rpc("session.permission.get", target.clone()).await;
    assert_ok(&policy);
    assert_ok(
        &native
            .rpc(
                "session.permission.update",
                json!({
                    "sessionId":id,"branchId":child,
                    "expectedVersion":policy["result"]["version"],"policy":{"preset":"read-only"}
                }),
            )
            .await,
    );
    assert_ok(
        &native
            .rpc(
                "session.branch_set_default",
                json!({"sessionId":id,"branchId":"main"}),
            )
            .await,
    );
    let (mut v2, mut replay) = v2_readers(&server, id, &cwd).await;
    assert!(
        v2.updates
            .iter()
            .any(|u| u["sessionUpdate"] == "user_message" && u["content"][0]["text"] == "original")
    );
    let original = v2
        .updates
        .iter()
        .find_map(|u| u["_meta"]["ai.lody/turn_id"].as_str())
        .unwrap()
        .to_owned();
    assert_ne!(original, edited);
    v2.updates.clear();
    assert_ok(&native.rpc("session.branch_set_default", target).await);
    v2.wait_update(|u| {
        u["sessionUpdate"] == "config_option_update"
            && option(u, "mode")["currentValue"] == "read-only"
    })
    .await;
    for (turn, text, expected) in [
        (Some(&original), "original", &original),
        (Some(&edited), "edited", &edited),
        (None, "edited", &edited),
    ] {
        let mut params = json!({"sessionId":id,"cwd":cwd});
        if let Some(turn) = turn {
            params["_meta"] = json!({"ai.lody/fork_at_turn":{"version":1,"turnId":turn}});
        }
        if turn.is_none() {
            assert_eq!(
                v2.error("session/fork", params.clone(), -32001).await,
                json!({"code":"conversation_changed","sessionId":id})
            );
            v2.ok(
                "session/resume",
                json!({"sessionId":id,"cwd":cwd,"replayFrom":{"type":"start"}}),
            )
            .await;
        }
        let copy = v2.ok("session/fork", params).await;
        assert_copy(
            &mut replay,
            &cwd,
            copy,
            &[text],
            std::slice::from_ref(expected),
        )
        .await;
    }
    replay.finish().await;
    v2.finish().await;
    drop(native);
    server.shutdown();
    server.join().await.unwrap();
}

async fn nested_child(f: &mut Fixture) -> (Client, String) {
    let mut native = Client::new_version(&f.server, false, 3).await;
    let id = &f.id;
    assert_ok(&native.rpc("session.attach", json!({"sessionId":id})).await);
    f.model.1.store(false, Ordering::SeqCst);
    f.peer.ok("session/prompt", prompt(id, "first")).await;
    f.peer.ended(1).await;
    let session = f.session();
    f.peer.ok("session/close", json!({"sessionId":id})).await;
    let mut parent = "main".to_owned();
    for text in ["middle", "child"] {
        let branch = native
            .rpc(
                "session.branch_create",
                json!({
                    "sessionId":id,"parentBranchId":parent,
                    "at":session.sequence(&parent).unwrap(),"prompt":text
                }),
            )
            .await;
        assert_ok(&branch);
        parent = branch["result"]["branch"]["branchId"]
            .as_str()
            .unwrap()
            .to_owned();
        session.idle(&parent).await.unwrap();
    }
    (native, parent)
}

async fn start_nested_turn(f: &Fixture, native: &mut Client, child: &str, hold_model: bool) {
    let id = &f.id;
    assert_ok(
        &native
            .rpc(
                "session.branch_set_default",
                json!({"sessionId":id,"branchId":child}),
            )
            .await,
    );
    f.model.1.store(hold_model, Ordering::SeqCst);
    assert_ok(
        &native
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":child,"text":"last"}),
            )
            .await,
    );
}

async fn nested_default() -> (Fixture, Client, String) {
    let mut f = Fixture::start().await;
    let (mut native, child) = nested_child(&mut f).await;
    start_nested_turn(&f, &mut native, &child, false).await;
    f.session().idle(&child).await.unwrap();
    (f, native, child)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_v2_prompt_after_a_nested_fork_keeps_the_conversation_and_streams_once() {
    use crate::fork::{conversation, last_request};

    let (f, mut native, child) = nested_default().await;
    let mut peer = Peer::connect(&f.server).await;
    peer.initialize().await;
    let forked = peer
        .ok("session/fork", json!({"sessionId":f.id,"cwd":f.store.0}))
        .await;
    let id = forked["sessionId"].as_str().unwrap();
    let copy = f.server.agent().unwrap().get_session(id).unwrap();
    assert!(copy.sequence("main").unwrap() > f.session().sequence(&child).unwrap());

    let response = peer.ok("session/prompt", prompt(id, "continue")).await;
    peer.ended(1).await;
    let updates = &peer.updates;
    let states: Vec<_> = updates.iter().filter_map(|u| u["state"].as_str()).collect();
    assert_eq!(states, ["running", "idle"], "{updates:?}");
    assert_eq!(updates.last().unwrap()["stopReason"], "end_turn");
    let messages: Vec<_> = updates
        .iter()
        .filter(|u| u["sessionUpdate"] == "user_message")
        .collect();
    assert_eq!(messages.len(), 1, "{updates:?}");
    assert_eq!(messages[0]["messageId"], response["messageId"]);
    assert_eq!(messages[0]["content"][0]["text"], "continue");
    let text: String = updates
        .iter()
        .filter(|u| u["sessionUpdate"] == "agent_message_chunk")
        .filter_map(|u| u["content"]["text"].as_str())
        .collect();
    assert_eq!(text, "Echo: continue");

    turn_on(&mut native, &f.id, &child, "continue").await;
    let source_events = branch_events(&f.session(), &child, ..).await.unwrap();
    let copy_events = branch_events(&copy, "main", ..).await.unwrap();
    assert_eq!(
        conversation(&last_request(&copy_events)),
        conversation(&last_request(&source_events))
    );
    peer.finish().await;
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_nested_fork_keeps_the_first_turns_default_note_with_background_writers_paused() {
    use crate::fork::{conversation, last_request};
    use dim_agent_capabilities::timeline_tree::testing::hold_writers;
    use dim_agent_types::MessageContent;
    enum Release {
        DuringTurn,
        AfterTurn,
        AfterFork,
    }
    for release in [Release::DuringTurn, Release::AfterTurn, Release::AfterFork] {
        let mut f = Fixture::start().await;
        let mut held = hold_writers(&f.id);
        let (mut native, child) = nested_child(&mut f).await;
        settled("child writer started", async {
            while held.arrived().await != child {}
        })
        .await;
        drop(held);
        let mut held = hold_writers(&f.id);
        start_nested_turn(&f, &mut native, &child, true).await;
        settled("child writer paused after publication", async {
            while held.arrived().await != child {}
        })
        .await;
        let call = f.call().await;
        if matches!(release, Release::DuringTurn) {
            held.release();
        }
        f.model.1.store(false, Ordering::SeqCst);
        call.send(Ok(())).unwrap();
        f.session().idle(&child).await.unwrap();
        if matches!(release, Release::AfterTurn) {
            held.release();
        }
        let mut peer = Peer::connect(&f.server).await;
        peer.initialize().await;
        let forked = peer
            .ok("session/fork", json!({"sessionId":f.id,"cwd":f.store.0}))
            .await;
        held.release();
        let id = forked["sessionId"].as_str().unwrap();
        let copy = f.server.agent().unwrap().get_session(id).unwrap();
        let source = last_request(&branch_events(&f.session(), &child, ..).await.unwrap());
        let copied = last_request(&branch_events(&copy, "main", ..).await.unwrap());
        let marker = format!(r#"<dim-branch-line branch="{child}""#);
        assert!(source.messages.iter().any(|message| {
            matches!(&message.content, MessageContent::Text(text)
                if text.starts_with(&marker) && text.contains(r#" default="true""#))
        }));
        assert_eq!(conversation(&copied), conversation(&source));
        peer.finish().await;
        f.finish().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fork_follows_the_default_branch_and_its_inherited_turns_in_both_versions() {
    let (f, native, _) = nested_default().await;
    let cwd = f.store.0.canonicalize().unwrap();
    let id = &f.id;
    let (mut v1, mut v2, mut replay) = readers(&f).await;
    drop(native);
    let turns: Vec<_> = v2
        .updates
        .iter()
        .filter(|u| u["sessionUpdate"] == "agent_message")
        .map(|u| u["_meta"]["ai.lody/turn_id"].as_str().unwrap().to_owned())
        .collect();
    let messages = ["first", "middle", "child", "last"];
    assert_eq!(turns.len(), messages.len());
    let unopened = replay
        .ok("session/fork", json!({"sessionId":id,"cwd":cwd}))
        .await;
    assert_copy(&mut v2, &cwd, unopened, &messages, &turns).await;
    for index in 0..=turns.len() {
        let mut one = json!({"sessionId":id,"cwd":cwd,"mcpServers":[]});
        let mut two = json!({"sessionId":id,"cwd":cwd});
        if let Some(turn) = turns.get(index) {
            assert!(
                v1.updates
                    .iter()
                    .any(|u| u["_meta"]["lody"]["turnId"] == *turn)
            );
            one["_meta"] = json!({"lody":{"forkAtTurn":{"version":1,"turnId":turn}}});
            two["_meta"] = json!({"ai.lody/fork_at_turn":{"version":1,"turnId":turn}});
        }
        for copy in [
            v1.ok("session/fork", one).await,
            v2.ok("session/fork", two).await,
        ] {
            let end = (index + 1).min(messages.len());
            assert_copy(&mut replay, &cwd, copy, &messages[..end], &turns[..end]).await;
        }
    }
    let mut native = Client::new_version(&f.server, false, 3).await;
    assert_ok(
        &native
            .rpc(
                "session.branch_set_default",
                json!({"sessionId":id,"branchId":"main"}),
            )
            .await,
    );
    let error = v1
        .error(
            "session/fork",
            json!({"sessionId":id,"cwd":cwd,"mcpServers":[]}),
            -32602,
        )
        .await;
    assert_eq!(error["nativeAppError"], "invalid_params");
    replay.finish().await;
    v1.finish().await;
    loop {
        let frame = v2.read().await;
        assert_eq!(frame["method"], "session/update", "{frame}");
        let update = &frame["params"]["update"];
        if update["sessionUpdate"] == "usage_update" {
            continue;
        }
        assert_eq!(frame["params"]["sessionId"], id.as_str(), "{frame}");
        assert_eq!(update["sessionUpdate"], "notice", "{frame}");
        assert_eq!(update["severity"], "warning", "{frame}");
        assert_eq!(
            update["title"],
            "The conversation changed elsewhere. Reload this session from the start to continue."
        );
        break;
    }
    v2.finish().await;
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ownership_idle_edit_requires_replay_before_prompt_or_fork() {
    let mut f = Fixture::start().await;
    let mut native = Client::new_version(&f.server, false, 3).await;
    let id = f.id.clone();
    let cwd = f.store.0.canonicalize().unwrap();
    assert_ok(&native.rpc("session.attach", json!({"sessionId":id})).await);
    f.peer.finish().await;
    f.model.1.store(false, Ordering::SeqCst);
    let at = turn_on(&mut native, &id, "main", "ROOT_VISIBLE").await;
    let (child, _) = replace_message(&mut native, &id, "main", at, "CHILD_EDIT").await;
    let session = f.server.agent().unwrap().get_session(&id).unwrap();
    session.idle(&child).await.unwrap();
    let target = |branch: &str| json!({"sessionId":id,"branchId":branch});
    assert_ok(
        &native
            .rpc("session.branch_set_default", target("main"))
            .await,
    );
    f.peer = Peer::connect(&f.server).await;
    f.peer.initialize().await;
    let messages = |peer: &Peer| {
        history(&peer.updates)
            .iter()
            .filter(|u| u["sessionUpdate"] == "user_message" && u.get("content").is_some())
            .map(|u| u["content"][0]["text"].clone())
            .collect::<Vec<_>>()
    };
    let replay = f.replay_request();
    f.peer.updates.clear();
    f.peer.ok("session/resume", replay.clone()).await;
    assert_eq!(messages(&f.peer), [json!("ROOT_VISIBLE")]);
    f.peer.updates.clear();
    let (switched, release) = dim_acp::lookup_gate::install(format!("switched:{id}"));
    assert_ok(
        &native
            .rpc("session.branch_set_default", target(&child))
            .await,
    );
    settled("idle switch", switched).await.unwrap();
    release.send(()).unwrap();
    let before = [
        session.sequence("main").unwrap(),
        session.sequence(&child).unwrap(),
    ];
    let changed = json!({"code":"conversation_changed","sessionId":id});
    let fork = json!({"sessionId":id,"cwd":cwd});
    let follow = prompt(&id, "FOLLOW_UP");
    for (method, args) in [
        ("session/prompt", follow.clone()),
        ("session/prompt", prompt(&id, "/compact")),
        ("session/fork", fork.clone()),
    ] {
        assert_eq!(f.peer.error(method, args, -32001).await, changed);
    }
    assert_eq!(
        f.peer
            .updates
            .iter()
            .filter(|u| u["sessionUpdate"] == "notice" && u["severity"] == "warning")
            .count(),
        1,
        "{:?}",
        f.peer.updates
    );
    assert!(
        !f.peer
            .updates
            .iter()
            .any(|u| u["sessionUpdate"] == "user_message")
    );
    assert_eq!(
        before,
        [
            session.sequence("main").unwrap(),
            session.sequence(&child).unwrap()
        ]
    );
    f.attach().await;
    assert_eq!(
        f.peer.error("session/prompt", follow.clone(), -32001).await,
        changed
    );
    f.peer.updates.clear();
    f.peer.ok("session/resume", replay).await;
    assert_eq!(messages(&f.peer), [json!("CHILD_EDIT")]);
    let copy = f.peer.ok("session/fork", fork).await;
    let mid = f.peer.ok("session/prompt", follow.clone()).await;
    assert_eq!(f.peer.ok("session/prompt", follow).await, mid);
    f.peer
        .ended_after_message(mid["messageId"].as_str().unwrap())
        .await;
    session.idle(&child).await.unwrap();
    let mut found = Vec::new();
    for branch in ["main", &child] {
        for event in branch_events(&session, branch, ..).await.unwrap() {
            if let EventKind::ModelCall(ref call) = event.kind {
                let text = serde_json::to_string(&call.request.messages).unwrap();
                if text.contains("FOLLOW_UP") {
                    assert!(text.contains("CHILD_EDIT") && !text.contains("ROOT_VISIBLE"));
                    found.push(branch);
                }
            }
        }
    }
    assert_eq!(found, [child.as_str()]);
    let fork_id = copy["sessionId"].as_str().unwrap();
    let first = f
        .peer
        .ok("session/prompt", prompt(fork_id, "first on copy"))
        .await;
    f.peer
        .ended_after_message(first["messageId"].as_str().unwrap())
        .await;
    f.finish().await;
}
