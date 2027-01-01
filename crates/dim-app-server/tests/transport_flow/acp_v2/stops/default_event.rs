use super::*;
use crate::default_branch::{directory, open_line, set_preset};
use dim_agent_capabilities::timeline_tree::{session_tree, testing::hold_next_default};
use dim_agent_types::ROOT_BRANCH_ID;

#[derive(Clone, Copy)]
enum Connection {
    First,
    Reconnect,
    Replay,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn first_attach_follows_the_published_default() {
    follow_published_default(Connection::First).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reconnect_follows_the_published_default() {
    follow_published_default(Connection::Reconnect).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replay_from_start_follows_the_published_default() {
    follow_published_default(Connection::Replay).await;
}

async fn follow_published_default(connection: Connection) {
    for from_child in [false, true] {
        published_move(connection, from_child).await;
    }
}

struct Branches {
    store: crate::deletion::Store,
    server: RunningServer,
    session: Session,
    native: Client,
    child: String,
}

impl Branches {
    async fn start(history: &[&str], from_child: bool) -> Self {
        let store = crate::deletion::Store::new();
        let (server, agent) = crate::fork::launch_configured(&store, &store.0).await;
        let mut native = Client::new_version(&server, false, 3).await;
        let created = native
            .rpc(
                "session.create",
                json!({"cwd":store.0,"tools":["branch"],
                "permissionPolicy":{"preset":"workspace-write","allowedTools":["branch"]}}),
            )
            .await;
        assert_ok(&created);
        let id = created["result"]["sessionId"].as_str().unwrap();
        let session = agent.get_session(id).unwrap();
        session.idle(ROOT_BRANCH_ID).await.unwrap();
        for text in history {
            crate::fork::turn_on(&mut native, id, ROOT_BRANCH_ID, text).await;
        }
        if from_child {
            let previous = open_line(&mut native, id, ROOT_BRANCH_ID, "previous").await;
            session.idle(&previous).await.unwrap();
            switch(&mut native, id, &previous).await;
        }
        let child = open_line(&mut native, id, ROOT_BRANCH_ID, "child").await;
        session.idle(&child).await.unwrap();
        set_preset(&session, &child, "read-only").await;

        Self {
            store,
            server,
            session,
            native,
            child,
        }
    }

    fn resume(&self) -> Value {
        json!({"sessionId":self.session.id(),"cwd":self.store.0})
    }

    async fn disconnect(&self) -> (Peer, Relay) {
        let (mut peer, mut relay) = Relay::open(&self.server, false).await;
        peer.ok("session/resume", self.resume()).await;
        peer.updates.clear();
        relay.forward.abort();
        assert!((&mut relay.forward).await.unwrap_err().is_cancelled());
        (peer, relay)
    }

    async fn finish(self, peer: Peer) {
        peer.finish().await;
        self.server.shutdown();
        self.server.join().await.unwrap();
    }
}

async fn published_move(connection: Connection, from_child: bool) {
    let history: &[&str] = match connection {
        Connection::First => &["first", "last"],
        _ => &[],
    };
    let mut f = Branches::start(history, from_child).await;
    let server = &f.server;
    let id = f.session.id();
    let child = f.child.as_str();
    let mut observer = Client::new_version(server, false, 3).await;
    assert_ok(
        &observer
            .rpc("session.attach", json!({"sessionId":id}))
            .await,
    );
    let mut resume = f.resume();
    let (mut peer, mut relay) = match connection {
        Connection::Reconnect => f.disconnect().await,
        _ => Relay::open(server, false).await,
    };
    let (published, release) = hold_next_default(&session_tree(&f.session).unwrap());
    let target = json!({"sessionId":id,"branchId":child});
    let change = f
        .native
        .send("session.branch_set_default", target.clone())
        .await;
    let sequence = settled("published branch/default", published)
        .await
        .unwrap();
    loop {
        let notice = observer.notice("session.event").await;
        let event = &notice["params"]["event"];
        if event["type"] == "branch" && event["name"] == "default" {
            assert_eq!(event["sequence"], sequence);
            assert_eq!(event["data"]["branch"], child);
            break;
        }
    }

    let config = match connection {
        Connection::Reconnect => {
            relay = Relay::listen(server, relay._dir, relay.listener, false);
            peer.wait_update(config_update).await;
            peer.updates.last().unwrap().clone()
        }
        Connection::First | Connection::Replay => {
            if matches!(connection, Connection::Replay) {
                resume["replayFrom"] = json!({"type":"start"});
            }
            peer.ok("session/resume", resume).await
        }
    };
    let mut reader = Client::new_version(server, false, 3).await;
    let attached = reader.rpc("session.attach", json!({"sessionId":id})).await;
    assert_ok(&attached);
    let snapshot = &attached["result"];
    assert!(snapshot["sequence"].as_u64().unwrap() >= sequence);
    assert_eq!(snapshot["defaultBranch"]["branchId"], child);
    let rows = directory(&mut reader, id).await;
    assert_eq!(rows["branches"][0]["branchId"], ROOT_BRANCH_ID);
    assert!(rows["branches"][0]["head"].as_u64().unwrap() >= sequence);
    assert_eq!(rows["defaultBranchId"], child);
    release.send(()).unwrap();
    assert_ok(&f.native.response(change).await);
    assert_eq!(directory(&mut observer, id).await["defaultBranchId"], child);

    peer.ok(
        "session/set_config_option",
        json!({"sessionId":id,"configId":"mode","type":"id","value":"auto-review"}),
    )
    .await;
    let updated = observer.rpc("session.permission.get", target).await;
    assert_ok(&updated);
    peer.ok("session/close", json!({"sessionId":id})).await;
    f.finish(peer).await;
    relay.forward.await.unwrap();
    assert_eq!(
        (
            option(&config, "mode")["currentValue"].as_str(),
            updated["result"]["policy"]["preset"].as_str()
        ),
        (Some("read-only"), Some("auto-review")),
        "the client should see and configure the new default branch"
    );
}

async fn switch(native: &mut Client, id: &str, branch: &str) {
    assert_ok(
        &native
            .rpc(
                "session.branch_set_default",
                json!({"sessionId":id,"branchId":branch}),
            )
            .await,
    );
}

fn reload_warning(update: &Value) -> bool {
    update["sessionUpdate"] == "notice"
        && update["title"]
            .as_str()
            .is_some_and(|s| s.contains("Reload this session"))
}

fn config_update(update: &Value) -> bool {
    update["sessionUpdate"] == "config_option_update"
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reconnect_applies_a_buffered_move_already_in_the_directory_once() {
    let mut f = Branches::start(&[], false).await;
    let id = f.session.id();
    let (mut peer, relay) = f.disconnect().await;
    let hold = f.server.hold_next_branches().unwrap();
    let relay = Relay::listen(&f.server, relay._dir, relay.listener, false);
    let mut calls = relay.calls;
    let forwarding = tokio::spawn(async move {
        while let Some((_, resume)) = calls.recv().await {
            resume.send(()).unwrap();
        }
    });
    settled("reconnect directory", hold.entered.notified()).await;
    switch(&mut f.native, id, &f.child).await;
    let (held, release) = dim_acp::lookup_gate::install(format!("held-start:{id}"));
    crate::fork::turn_on(&mut f.native, id, ROOT_BRANCH_ID, "after switch").await;
    settled("event after the buffered move", held)
        .await
        .unwrap();
    release.send(()).unwrap();
    hold.release.notify_one();
    peer.wait_update(reload_warning).await;
    peer.ok("session/close", json!({"sessionId":id})).await;
    let updates = &peer.updates;
    let configs: Vec<_> = updates.iter().filter(|u| config_update(u)).collect();
    assert_eq!(configs.len(), 1, "{updates:?}");
    assert_eq!(option(configs[0], "mode")["currentValue"], "read-only");
    assert_eq!(updates.iter().filter(|u| reload_warning(u)).count(), 1);
    f.finish(peer).await;
    relay.forward.await.unwrap();
    forwarding.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn first_resume_does_not_repeat_a_move_in_the_directory() {
    let mut f = Branches::start(&[], false).await;
    let id = f.session.id();
    let mut peer = Peer::connect(&f.server).await;
    peer.initialize().await;
    let hold = f.server.hold_next_branches().unwrap();
    let request = peer.send("session/resume", f.resume()).await;
    settled("initial directory", hold.entered.notified()).await;
    switch(&mut f.native, id, &f.child).await;
    hold.release.notify_one();
    let reply = peer.reply(request).await;
    let config = if let Some(error) = reply.get("error") {
        assert_eq!(error["code"], -32001, "{reply}");
        assert_eq!(error["data"]["code"], "session_busy");
        peer.ok("session/resume", f.resume()).await
    } else {
        reply["result"].clone()
    };
    assert_eq!(option(&config, "mode")["currentValue"], "read-only");
    peer.ok("session/close", json!({"sessionId":id})).await;
    assert!(
        !peer
            .updates
            .iter()
            .any(|u| config_update(u) || reload_warning(u))
    );
    f.finish(peer).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn offline_round_trip_keeps_the_current_window() {
    let mut f = Branches::start(&[], false).await;
    let id = f.session.id();
    let (mut peer, relay) = f.disconnect().await;
    switch(&mut f.native, id, &f.child).await;
    let (published, release) = hold_next_default(&session_tree(&f.session).unwrap());
    let back = f
        .native
        .send(
            "session.branch_set_default",
            json!({"sessionId":id,"branchId":ROOT_BRANCH_ID}),
        )
        .await;
    settled("return to root", published).await.unwrap();
    let switched = next_switch(id);
    let relay = Relay::listen(&f.server, relay._dir, relay.listener, false);
    switched.await;
    release.send(()).unwrap();
    assert_ok(&f.native.response(back).await);
    let request = peer.send("session/prompt", prompt(id, "same window")).await;
    peer.accepted(request).await;
    peer.ended(1).await;
    assert!(!peer.updates.iter().any(config_update));
    assert!(!peer.updates.iter().any(reload_warning));
    f.finish(peer).await;
    relay.forward.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn online_round_trip_invalidates_the_window_even_after_resume_without_replay() {
    let mut f = Branches::start(&[], false).await;
    let id = f.session.id();
    let mut peer = Peer::connect(&f.server).await;
    peer.initialize().await;
    peer.ok("session/resume", f.resume()).await;
    let (published, release) = hold_next_default(&session_tree(&f.session).unwrap());
    let change = f
        .native
        .send(
            "session.branch_set_default",
            json!({"sessionId":id,"branchId":f.child}),
        )
        .await;
    settled("move to child", published).await.unwrap();
    peer.wait_update(reload_warning).await;
    let config = peer.ok("session/resume", f.resume()).await;
    assert_eq!(option(&config, "mode")["currentValue"], "read-only");
    release.send(()).unwrap();
    assert_ok(&f.native.response(change).await);
    let (back, finish) = dim_acp::lookup_gate::install(format!("switched:{id}"));
    switch(&mut f.native, id, ROOT_BRANCH_ID).await;
    settled("back on root", back).await.unwrap();
    finish.send(()).unwrap();
    let error = peer
        .error("session/prompt", prompt(id, "old window"), -32001)
        .await;
    assert_eq!(error["code"], "conversation_changed");
    f.finish(peer).await;
}
