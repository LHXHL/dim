use super::*;
use dim_agent_types::{
    ROOT_BRANCH_ID, TOOL_LIVE_FEATURE, TOOL_LIVE_NOTICE_KIND, TOOL_LIVE_NOTICE_SOURCE,
};
use dim_client::{ConnectionConfig, Server};
use std::os::unix::fs::PermissionsExt;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    time::timeout,
};

const FEATURES: &[&str] = &[TOOL_LIVE_FEATURE];

struct Peer(BufReader<UnixStream>);

impl Peer {
    async fn greet(listener: &UnixListener, instance: &str) -> Self {
        let mut peer = Self(BufReader::new(listener.accept().await.unwrap().0));
        let hello = peer.read("hello").await;
        peer.send(json!({"jsonrpc":"2.0","id":hello,"result":{
            "instanceId":instance,"serverVersion":"fixture","protocolVersion":3,
            "daemonProfile":{"kind":"product"},
            "features":["session.create","session.history", TOOL_LIVE_FEATURE]
        }}))
        .await;
        peer
    }

    async fn read(&mut self, method: &str) -> Value {
        let mut line = String::new();
        self.0.read_line(&mut line).await.unwrap();
        let frame: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(frame["method"], method);
        frame["id"].clone()
    }

    async fn send(&mut self, frame: Value) {
        self.0
            .get_mut()
            .write_all(format!("{frame}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn snapshot(&mut self, session: &str, branch: &str, revision: u64) {
        self.send(json!({"jsonrpc":"2.0","method":"session.notice","params":{
            "sessionId":session,"source":TOOL_LIVE_NOTICE_SOURCE,"kind":TOOL_LIVE_NOTICE_KIND,
            "data":{"branchId":branch,"revision":revision,"waiting":[],"batch":null}
        }}))
        .await;
    }

    async fn call(&mut self, rpc: &Rpc, method: &'static str, params: Value, reply: Value) {
        let (result, ()) = tokio::join!(rpc.call(method, params), async {
            let id = self.read(method).await;
            self.send(json!({"jsonrpc":"2.0","id":id,"result":reply}))
                .await;
        });
        assert_eq!(result.unwrap(), reply);
    }

    async fn attach(&mut self, rpc: &Rpc, session: &str) {
        self.call(
            rpc,
            "session.attach",
            json!({"sessionId":session}),
            json!({"sequence":0}),
        )
        .await;
    }

    async fn barrier(&mut self, rpc: &Rpc) {
        self.call(rpc, "session.list", json!({}), json!([])).await;
    }
}

async fn connect() -> (tempfile::TempDir, UnixListener, Peer, Rpc) {
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let endpoint = home.path().join("daemon.sock");
    let listener = UnixListener::bind(&endpoint).unwrap();
    std::fs::set_permissions(&endpoint, std::fs::Permissions::from_mode(0o600)).unwrap();
    let config = ConnectionConfig {
        endpoint,
        server: Server {
            program: "unused".into(),
            embedded: false,
        },
        profile: None,
        client_kind: "other",
        client_name: "AcpGateway",
        protocol_version: 3,
    };
    let (client, peer) = tokio::join!(
        Client::connect_with_features(&config, FEATURES),
        Peer::greet(&listener, "first"),
    );
    let (rpc, _) = Rpc::start(
        client.unwrap(),
        &TaskTracker::new(),
        CancellationToken::new(),
        FEATURES,
    );
    (home, listener, peer, rpc)
}

#[tokio::test]
async fn live_burst_preserves_terminal_events_and_replies_with_consumer_paused() {
    timeout(Duration::from_secs(15), async {
        let (_home, _listener, mut peer, rpc) = connect().await;
        let mut events = rpc.subscribe(ProtocolVersion::V2).unwrap();
        peer.attach(&rpc, "one").await;
        peer.attach(&rpc, "two").await;
        let keys = [("one", ROOT_BRANCH_ID), ("one", "child"), ("two", ROOT_BRANCH_ID)];
        for revision in 1..=300 {
            for (session, branch) in keys {
                peer.snapshot(session, branch, revision).await;
            }
            if revision == 150 || revision == 299 {
                peer.send(json!({"jsonrpc":"2.0","method":"session.event","params":{
                    "sessionId":"one","branchId":ROOT_BRANCH_ID,"event":{"type":"turn","name":"end",
                    "sequence":revision,"id":format!("end-{revision}"),"create_at":1,
                    "data":{"turn_id":format!("turn-{revision}"),"status":"completed","reason":"end_turn"}}
                }}))
                .await;
                peer.barrier(&rpc).await;
            }
        }
        peer.snapshot("one", ROOT_BRANCH_ID, 298).await;
        peer.barrier(&rpc).await;
        let mut terminals = Vec::new();
        let mut remaining = HashSet::from(keys.map(|(s, b)| (s.to_owned(), b.to_owned())));
        for index in 0..5 {
            match events.recv().await.unwrap() {
                Native::Notice { method, params } if method == "session.event" => {
                    terminals.push(params["event"]["sequence"].as_u64().unwrap());
                }
                Native::ToolLive { session, snapshot } => {
                    assert_eq!(snapshot.revision, 300);
                    assert!(remaining.remove(&(session, snapshot.branch_id)));
                }
                _ => panic!("unexpected connection change"),
            }
            if index == 1 {
                assert_eq!(terminals.len(), 1);
            }
        }
        assert_eq!(terminals, [150, 299]);
        assert!(remaining.is_empty());
        assert!(events.pending().next().is_none());
        assert!(rpc.ready());
        peer.snapshot("one", ROOT_BRANCH_ID, 301).await;
        peer.barrier(&rpc).await;
        peer.call(&rpc, "session.detach", json!({"sessionId":"one"}), json!({})).await;
        peer.snapshot("one", ROOT_BRANCH_ID, 302).await;
        peer.snapshot("two", ROOT_BRANCH_ID, 301).await;
        peer.barrier(&rpc).await;
        let mut pending = events.pending();
        assert!(matches!(pending.next(), Some(Native::ToolLive { session, .. }) if session == "two"));
        assert!(pending.next().is_none());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn live_reconnect_discards_unread_snapshots_and_fences_new_revisions() {
    timeout(Duration::from_secs(15), async {
        let (_home, listener, mut peer, rpc) = connect().await;
        let mut events = rpc.subscribe(ProtocolVersion::V2).unwrap();
        peer.attach(&rpc, "one").await;
        peer.snapshot("one", ROOT_BRANCH_ID, 99).await;
        peer.snapshot("one", "child", 50).await;
        peer.barrier(&rpc).await;
        drop(peer);
        let mut peer = Peer::greet(&listener, "second").await;
        while !rpc.ready() {
            tokio::task::yield_now().await;
        }
        peer.attach(&rpc, "one").await;
        peer.snapshot("one", ROOT_BRANCH_ID, 1).await;
        peer.barrier(&rpc).await;
        assert!(matches!(events.recv().await, Some(Native::Lost)));
        assert!(matches!(
            events.recv().await,
            Some(Native::Restored {
                same_instance: false,
                generation: 1,
                ..
            })
        ));
        let Some(Native::ToolLive { session, snapshot }) = events.recv().await else {
            panic!()
        };
        assert_eq!(session, "one");
        assert_eq!(snapshot.branch_id, ROOT_BRANCH_ID);
        assert_eq!(snapshot.revision, 1);
        assert!(events.pending().next().is_none());
    })
    .await
    .unwrap();
}
