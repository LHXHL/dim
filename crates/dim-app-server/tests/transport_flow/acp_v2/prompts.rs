use super::*;
use dim_agent_capabilities::host::{HostError, ModelConnection, ModelStream};
use dim_agent_runtime::{Session, testing::branch_events};
use dim_agent_types::ModelRequest;
use tokio::sync::mpsc;

type Reply = oneshot::Sender<Result<(), HostError>>;
struct Model(mpsc::UnboundedSender<Reply>, AtomicBool);

impl ModelDriver for Model {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        connection: ModelConnection,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        Box::pin(async move {
            if self.1.load(Ordering::SeqCst) {
                let (tx, rx) = oneshot::channel();
                self.0.send(tx).unwrap();
                tokio::select! {
                    _=cancel.cancelled()=>return Err(HostError::Cancelled("stopped".into())),
                    result=rx=>result.unwrap()?,
                }
            }
            dim_agent_capabilities::adapters::EchoModel
                .invoke(request, connection, cancel)
                .await
        })
    }
}

struct Fixture {
    store: super::super::deletion::Store,
    model: Arc<Model>,
    calls: mpsc::UnboundedReceiver<Reply>,
    server: RunningServer,
    peer: Peer,
    id: String,
}

fn prompt(id: &str, key: &str) -> Value {
    json!({"sessionId":id,"idempotencyKey":key,"prompt":[{"type":"text","text":key}]})
}

impl Peer {
    async fn notify(&mut self, method: &str, params: Value) {
        let frame = json!({"jsonrpc":"2.0","method":method,"params":params});
        self.stream
            .get_mut()
            .write_all(format!("{frame}\n").as_bytes())
            .await
            .unwrap();
    }
    async fn accepted(&mut self, request: u64) -> String {
        let frame = self.reply(request).await;
        frame["result"]["messageId"]
            .as_str()
            .unwrap_or_else(|| panic!("{frame}"))
            .to_owned()
    }
}

impl Fixture {
    async fn start() -> Self {
        let store = super::super::deletion::Store::new();
        let (tx, calls) = mpsc::unbounded_channel();
        let model = Arc::new(Model(tx, AtomicBool::new(true)));
        let (server, _) =
            launch_with_model(Arc::new(MockTools), model.clone(), store.config()).await;
        let mut peer = Peer::connect(&server).await;
        peer.initialize().await;
        let opened = peer.ok("session/new", json!({"cwd":store.0})).await;
        let id = opened["sessionId"].as_str().unwrap().to_owned();
        Self {
            store,
            model,
            calls,
            server,
            peer,
            id,
        }
    }
    fn session(&self) -> Session {
        self.server.agent().unwrap().get_session(&self.id).unwrap()
    }
    async fn restart(&mut self) {
        let mut peer = Peer::connect(&self.server).await;
        peer.initialize().await;
        std::mem::swap(&mut self.peer, &mut peer);
        peer.finish().await;
        self.peer
            .ok(
                "_test/attach",
                json!({"sessionId":self.id,"cwd":self.store.0}),
            )
            .await;
    }
    async fn send(&mut self, key: &str) -> u64 {
        self.peer
            .send("session/prompt", prompt(&self.id, key))
            .await
    }
    async fn call(&mut self) -> Reply {
        settled("model call", self.calls.recv()).await.unwrap()
    }
    async fn hold(&mut self) -> Reply {
        let first = self.send("first").await;
        self.peer.accepted(first).await;
        self.call().await
    }
    async fn inputs(&self, branch: &str, count: usize) -> Vec<String> {
        let session = self.session();
        let mut dispatched = session.dispatch_watch(branch).unwrap();
        settled("queued inputs", async {
            loop {
                let ids: Vec<_> = branch_events(&session, branch, ..)
                    .await
                    .unwrap()
                    .into_iter()
                    .filter_map(|e| match &e.kind {
                        EventKind::InputMessage(d)
                            if d.user.is_some() && d.submission_id.is_some() =>
                        {
                            Some(e.id.clone())
                        }
                        _ => None,
                    })
                    .collect();
                if ids.len() >= count {
                    return ids;
                }
                dispatched.changed().await.unwrap();
            }
        })
        .await
    }
    async fn finish(self) {
        self.peer.finish().await;
        self.server.shutdown();
        self.server.join().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_prompts_acknowledge_each_release_in_order() {
    let mut f = Fixture::start().await;
    for key in ["".to_owned(), "x".repeat(256)] {
        f.peer
            .error("session/prompt", prompt(&f.id, &key), -32602)
            .await;
    }
    let first = f.hold().await;
    let second = f.send("second").await;
    let duplicate = f.send("second").await;
    let third = f.send("third").await;
    let ids = f.inputs("main", 3).await;
    assert_eq!(ids.len(), 3);
    f.peer.ok("session/list", json!({})).await;
    first.send(Ok(())).unwrap();
    assert_eq!(f.peer.accepted(second).await, ids[1]);
    assert_eq!(f.peer.accepted(duplicate).await, ids[1]);
    let call = f.call().await;
    let retry = f.send("second").await;
    assert_eq!(f.peer.accepted(retry).await, ids[1]);
    call.send(Ok(())).unwrap();
    assert_eq!(f.peer.accepted(third).await, ids[2]);
    f.call().await.send(Ok(())).unwrap();
    f.session().idle("main").await.unwrap();
    f.restart().await;
    let retry = f.send("second").await;
    assert_eq!(f.peer.accepted(retry).await, ids[1]);
    assert_eq!(f.inputs("main", 3).await, ids);
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn withdrawing_one_request_leaves_the_first_turn_running() {
    let mut f = Fixture::start().await;
    let first = f.hold().await;
    let req = f.send("withdraw").await;
    let dup = f.send("withdraw").await;
    let ids = f.inputs("main", 2).await;
    f.peer.ok("session/list", json!({})).await;
    f.peer
        .notify("$/cancel_request", json!({"requestId":dup}))
        .await;
    for r in [req, dup] {
        assert_eq!(f.peer.reply(r).await["error"]["code"], -32800);
    }
    assert!(f.session().state("main").unwrap().running);
    first.send(Ok(())).unwrap();
    f.session().idle("main").await.unwrap();
    let retry = f.send("withdraw").await;
    let accepted = f.peer.accepted(retry).await;
    assert_ne!(accepted, ids[1]);
    f.call().await.send(Ok(())).unwrap();
    f.session().idle("main").await.unwrap();
    f.restart().await;
    let again = f.send("withdraw").await;
    assert_eq!(f.peer.accepted(again).await, accepted);
    assert_eq!(f.inputs("main", 3).await.len(), 3);
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_cancel_does_not_cover_a_following_retry() {
    let mut f = Fixture::start().await;
    let mut first = f.hold().await;
    let old = f.send("again").await;
    let ids = f.inputs("main", 2).await;
    f.peer
        .notify("session/cancel", json!({"sessionId":f.id}))
        .await;
    let retry = f.send("again").await;
    assert_eq!(f.peer.reply(old).await["error"]["code"], -32800);
    settled("first model cancelled", first.closed()).await;
    assert_ne!(f.peer.accepted(retry).await, ids[1]);
    f.call().await.send(Ok(())).unwrap();
    f.session().idle("main").await.unwrap();
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_withdraws_before_unloading() {
    let mut f = Fixture::start().await;
    let mut first = f.hold().await;
    let old = f.send("again").await;
    let ids = f.inputs("main", 2).await;
    let close = f
        .peer
        .send("session/close", json!({"sessionId":f.id}))
        .await;
    assert_eq!(f.peer.reply(old).await["error"]["code"], -32800);
    assert_eq!(f.peer.reply(close).await["result"], json!({}));
    settled("first model cancelled", first.closed()).await;
    f.restart().await;
    let events = branch_events(&f.session(), "main", ..).await.unwrap();
    assert!(
        events
            .iter()
            .any(|e| matches!(&e.kind,EventKind::InputDeleted(d) if d.input_id==ids[1]))
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(&e.kind,EventKind::InputApplied(d) if d.input_id==ids[1]))
    );
    let retry = f.send("again").await;
    assert_ne!(f.peer.accepted(retry).await, ids[1]);
    f.call().await.send(Ok(())).unwrap();
    f.session().idle("main").await.unwrap();
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_distinguishes_applied_and_withdrawn_keys_on_an_ended_branch() {
    let mut f = Fixture::start().await;
    f.model.1.store(false, Ordering::SeqCst);
    let mut native = Client::new_version(&f.server, false, 3).await;
    let session = f.session();
    let branch=native.rpc("session.branch_create",json!({"sessionId":f.id,"parentBranchId":"main","at":session.sequence("main").unwrap(),"prompt":"branch"})).await;
    assert_ok(&branch);
    let child = branch["result"]["branch"]["branchId"].as_str().unwrap();
    session.idle(child).await.unwrap();
    let target = |branch: &str| json!({"sessionId":session.id(),"branchId":branch});
    assert_ok(
        &native
            .rpc("session.branch_set_default", target(child))
            .await,
    );
    session.idle(child).await.unwrap();
    f.model.1.store(true, Ordering::SeqCst);
    let a = f.send("accepted").await;
    let mid = f.peer.accepted(a).await;
    let call = f.call().await;
    let b = f.send("withdrawn").await;
    let ids = f.inputs(child, 2).await;
    assert!(ids.contains(&mid));
    f.peer
        .notify("$/cancel_request", json!({"requestId":b}))
        .await;
    assert_eq!(f.peer.reply(b).await["error"]["code"], -32800);
    f.model.1.store(false, Ordering::SeqCst);
    call.send(Ok(())).unwrap();
    session.idle(child).await.unwrap();
    assert_ok(
        &native
            .rpc("session.branch_set_default", target("main"))
            .await,
    );
    assert_ok(&native.rpc("session.branch_end", target(child)).await);
    f.peer.ok("session/close", json!({"sessionId":f.id})).await;
    f.restart().await;
    let retry = f.send("accepted").await;
    assert_eq!(f.peer.accepted(retry).await, mid);
    let retry = f.send("withdrawn").await;
    let new = f.peer.accepted(retry).await;
    assert!(!ids.contains(&new));
    f.session().idle("main").await.unwrap();
    assert_eq!(f.inputs("main", 1).await, [new]);
    f.finish().await;
}
