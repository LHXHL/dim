use super::{AgentIndex, builder, config};
use crate::{RunningServer, ServerConfig, agents::SessionSlot};
use dim_agent_runtime::testing::chain_events;
use dim_agent_runtime::{AgentBuilder, Feature, Names, SessionScope};
use dim_agent_types::EventKind;
use futures_util::{SinkExt, StreamExt};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{net::TcpStream, sync::Notify};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, tungstenite::Message};

const DEADLINE: Duration = Duration::from_secs(20);
type Marks = HashMap<String, (Arc<SessionSlot>, u64)>;

struct Store(PathBuf);
impl Store {
    fn new() -> Self {
        let directory = std::env::temp_dir().join(format!("dim-slots-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        Self(directory)
    }
    async fn serve(&self, builder: AgentBuilder) -> RunningServer {
        crate::serve(
            builder,
            ServerConfig {
                idle_unload_after: Duration::from_secs(3600),
                ..config(&self.0)
            },
        )
        .await
        .unwrap()
    }
}
impl Drop for Store {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Client(WebSocketStream<MaybeTlsStream<TcpStream>>, u64);
impl Client {
    async fn new(server: &RunningServer) -> Self {
        let address = server.websocket_address.unwrap();
        let (socket, _) = tokio_tungstenite::connect_async(format!("ws://{address}/ws"))
            .await
            .unwrap();
        let mut client = Self(socket, 0);
        let hello = client
            .rpc("hello", json!({"protocolVersion":3,"clientKind":"other"}))
            .await;
        assert_eq!(hello["result"]["protocolVersion"], 3, "{hello}");
        client
    }
    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.1 += 1;
        let request = json!({"jsonrpc":"2.0","id":self.1,"method":method,"params":params});
        self.0
            .send(Message::Text(request.to_string().into()))
            .await
            .unwrap();
        loop {
            let message = tokio::time::timeout(DEADLINE, self.0.next())
                .await
                .unwrap_or_else(|_| panic!("deadline: reply to {method}"))
                .unwrap()
                .unwrap();
            if let Message::Text(text) = message {
                let reply: Value = serde_json::from_str(&text).unwrap();
                if reply["id"] == self.1 {
                    return reply;
                }
            }
        }
    }
    async fn ok(&mut self, method: &str, params: Value) -> Value {
        let reply = self.rpc(method, params).await;
        assert!(reply.get("error").is_none(), "{method}: {reply}");
        reply["result"].clone()
    }
    async fn create(&mut self, store: &Store) -> String {
        let created = self
            .ok("session.create", json!({"cwd":store.0,"tools":[]}))
            .await;
        created["sessionId"].as_str().unwrap().to_owned()
    }
    async fn listed(&mut self, method: &str) -> Vec<String> {
        let mut ids: Vec<String> = self
            .ok(method, json!({}))
            .await
            .as_array()
            .unwrap()
            .iter()
            .map(|info| info["sessionId"].as_str().unwrap().to_owned())
            .collect();
        ids.sort();
        ids
    }
    async fn app_error(&mut self, method: &str, id: &str) -> Value {
        self.rpc(method, json!({"sessionId":id})).await["error"]["data"]["appError"].clone()
    }
}

#[tokio::test]
async fn a_lagging_attention_watch_can_refresh_without_attaching() {
    let store = Store::new();
    let server = store.serve(builder()).await;
    let mut client = Client::new(&server).await;
    let id = client.create(&store).await;
    client.ok("session.attention.watch", json!({})).await;
    let index = server.root.get::<AgentIndex>().unwrap();
    for _ in 0..=crate::agents::ATTENTION_CHANGE_CAPACITY {
        index.directory.attention_changes.send(id.clone()).unwrap();
    }
    let frame = tokio::time::timeout(DEADLINE, client.0.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let notice: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
    assert_eq!(
        notice,
        json!({"jsonrpc":"2.0","method":"session.attention.reset","params":{}})
    );
    assert_eq!(
        client.ok("session.attention.list", json!({})).await,
        json!({"branches":[]})
    );
    assert_eq!(uses(&index, &id), Some(0));
    server.shutdown();
    server.join().await.unwrap();
}

fn slots(index: &AgentIndex) -> (usize, usize) {
    let inner = index.directory.inner.lock().unwrap();
    let closed = inner
        .sessions
        .values()
        .filter(|slot| slot.closed.load(Ordering::Acquire))
        .count();
    (inner.sessions.len(), closed)
}
fn uses(index: &AgentIndex, id: &str) -> Option<usize> {
    let inner = index.directory.inner.lock().unwrap();
    inner
        .sessions
        .get(id)
        .map(|slot| slot.uses.load(Ordering::Acquire))
}
async fn settle(index: &AgentIndex, marks: &mut Marks, loaded: usize) {
    tokio::time::timeout(DEADLINE, async {
        loop {
            index.unload_idle(marks).await;
            if index.session_count() == loaded {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("deadline: {loaded} Sessions loaded"));
}

#[tokio::test]
async fn preview_preserves_idle_marks_and_never_announces_a_restore() {
    use dim_agent_runtime::TimelineStore;

    let store = Store::new();
    let mut builder = builder();
    builder.plugin(|_| Ok(Box::new(super::RefusesSessionRestored)));
    let server = store.serve(builder).await;
    let index = server.root.get::<AgentIndex>().unwrap();
    let mut client = Client::new(&server).await;
    let id = client.create(&store).await;
    let cwd = store.0.canonicalize().unwrap();
    let mut marks = Marks::new();
    index.unload_idle(&mut marks).await;
    let (slot, acquired) = &marks[&id];
    let live = index.preview_configuration(&id, &cwd).await.unwrap();
    let page = client
        .ok("session.history.static", json!({"sessionId":id}))
        .await;
    assert_eq!(slot.acquired.load(Ordering::Acquire), *acquired);
    assert_eq!(uses(&index, &id), Some(0));
    settle(&index, &mut marks, 0).await;
    let timeline = index.session_store().unwrap().timeline_store();
    let before = timeline.branches(&id).await.unwrap();
    let saved = index.preview_configuration(&id, &cwd).await.unwrap();
    assert_eq!(
        client
            .ok("session.history.static", json!({"sessionId":id}))
            .await,
        page
    );
    assert_eq!(live, saved);
    assert_eq!(index.session_count(), 0);
    assert_eq!(slots(&index), (0, 0));
    assert_eq!(json!(before), json!(timeline.branches(&id).await.unwrap()));
    assert!(
        index
            .acquire(&id)
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("session-restored")
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slots_stay_bounded_by_loaded_sessions_and_kept_closes() {
    const N: usize = 12;
    let store = Store::new();
    let server = store.serve(builder()).await;
    let index = server.root.get::<AgentIndex>().unwrap();
    let mut client = Client::new(&server).await;
    let mut marks = Marks::new();
    let mut ids = vec![];
    for _ in 0..N {
        ids.push(client.create(&store).await);
    }
    ids.sort();
    assert_eq!((index.session_count(), slots(&index)), (N, (N, 0)));
    assert_eq!(client.listed("session.summaries").await, ids);

    settle(&index, &mut marks, 0).await;
    assert_eq!(slots(&index), (0, 0));
    assert_eq!(client.listed("session.summaries").await, ids);
    assert_eq!(slots(&index), (0, 0));

    let (closed, rest) = ids.split_at(N / 3);
    let (deleted, unloaded) = rest.split_at(N / 3);
    for id in closed {
        client.ok("session.close", json!({"sessionId":id})).await;
    }
    assert_eq!((index.session_count(), slots(&index)), (0, (N / 3, N / 3)));

    let lease = index.acquire(&deleted[0]).await.unwrap();
    for id in deleted {
        client.ok("session.delete", json!({"sessionId":id})).await;
    }
    assert_eq!(slots(&index), (N / 3 + 1, N / 3 + 1));
    assert_eq!(
        client.app_error("session.attach", &deleted[0]).await,
        "session_closed"
    );
    drop(lease);
    index.unload_idle(&mut marks).await;
    assert_eq!(slots(&index), (N / 3, N / 3));

    assert_eq!(client.listed("session.summaries").await, unloaded);
    for id in closed {
        assert_eq!(
            client.app_error("session.attach", id).await,
            "session_closed"
        );
    }
    assert_eq!(index.session_count(), 0);

    let attach = json!({"sessionId":unloaded[0]});
    client.ok("session.attach", attach.clone()).await;
    assert_eq!(uses(&index, &unloaded[0]), Some(1));
    index.unload_idle(&mut marks).await;
    index.unload_idle(&mut marks).await;
    assert_eq!(
        (index.session_count(), slots(&index)),
        (1, (N / 3 + 1, N / 3))
    );
    client.ok("session.detach", attach).await;
    settle(&index, &mut marks, 0).await;
    assert_eq!(slots(&index), (N / 3, N / 3));

    for id in closed {
        client.ok("session.delete", json!({"sessionId":id})).await;
    }
    assert_eq!(slots(&index), (0, 0));
    assert_eq!(client.listed("session.summaries").await, unloaded);
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mark_keeps_the_slot_of_a_session_released_outside_the_pass() {
    let store = Store::new();
    let server = store.serve(builder()).await;
    let index = server.root.get::<AgentIndex>().unwrap();
    let agent = server.agent().unwrap();
    let mut client = Client::new(&server).await;
    let id = client.create(&store).await;
    let mut marks = Marks::new();
    drop(index.acquire(&id).await.unwrap());
    index.unload_idle(&mut marks).await;
    let session = agent.get_session(&id).unwrap();
    tokio::time::timeout(DEADLINE, async {
        while !session.unload_if_idle().await.unwrap() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the Session becomes idle and releases outside the unload pass");
    assert!(agent.get_session(&id).is_none());

    index.directory.inner.lock().unwrap().sweep();
    assert_eq!(slots(&index), (1, 0));
    drop(index.acquire(&id).await.unwrap());
    index.unload_idle(&mut marks).await;
    assert!(
        agent.get_session(&id).is_some(),
        "a Session restored since its mark is not unloaded"
    );
    settle(&index, &mut marks, 0).await;
    assert_eq!(slots(&index), (0, 0));
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pass_during_a_restore_keeps_the_slot_the_restore_holds() {
    let store = Store::new();
    let held = HeldRestore::default();
    let mut builder = builder();
    held.install(&mut builder);
    let server = store.serve(builder).await;
    let index = server.root.get::<AgentIndex>().unwrap();
    let mut client = Client::new(&server).await;
    let id = client.create(&store).await;
    let mut marks = Marks::new();
    settle(&index, &mut marks, 0).await;
    assert_eq!(slots(&index), (0, 0));

    held.hold(&id);
    let mut attaching = Client::new(&server).await;
    let attach = json!({"sessionId":id});
    let attached = tokio::spawn({
        let attach = attach.clone();
        async move {
            attaching.ok("session.attach", attach).await;
            attaching
        }
    });
    held.entered().await;
    assert!(server.agent().unwrap().get_session(&id).is_none());
    index.unload_idle(&mut marks).await;
    assert_eq!(slots(&index), (1, 0));
    held.release();
    let mut attaching = attached.await.unwrap();
    assert_eq!(uses(&index, &id), Some(1));
    index.unload_idle(&mut marks).await;
    index.unload_idle(&mut marks).await;
    assert_eq!(index.session_count(), 1);
    attaching.ok("session.detach", attach).await;
    settle(&index, &mut marks, 0).await;
    assert_eq!(slots(&index), (0, 0));
    drop((client, attaching));
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancelled_restore_waiter_does_not_make_the_daemon_idle() {
    let store = Store::new();
    let held = HeldRestore::default();
    let mut builder = builder();
    held.install(&mut builder);
    let server = store.serve(builder).await;
    let index = server.root.get::<AgentIndex>().unwrap();
    let mut client = Client::new(&server).await;
    let id = client.create(&store).await;
    let mut marks = Marks::new();
    settle(&index, &mut marks, 0).await;
    held.hold(&id);
    let restoring = tokio::spawn({
        let index = index.clone();
        let id = id.clone();
        async move { index.acquire(&id).await }
    });
    held.entered().await;
    restoring.abort();
    assert!(restoring.await.err().unwrap().is_cancelled());
    let refused = client.rpc("daemon.shutdown", json!({"ifIdle": true})).await;
    assert_eq!(
        refused["error"]["data"]["appError"], "daemon_busy",
        "{refused}"
    );
    held.release();
    client
        .ok(
            "session.history",
            json!({"sessionId": id, "branchId": "main"}),
        )
        .await;
    tokio::time::timeout(DEADLINE, async {
        loop {
            let reply = client.rpc("daemon.shutdown", json!({"ifIdle": true})).await;
            if reply.get("error").is_none() {
                break;
            }
            assert_eq!(reply["error"]["data"]["appError"], "daemon_busy", "{reply}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("restoration settles and allows idle shutdown");
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_delete_leaves_no_slot_for_a_session_it_did_not_load() {
    let store = Store::new();
    let mut builder = builder();
    crate::collaboration::install(&mut builder);
    let server = store.serve(builder).await;
    let index = server.root.get::<AgentIndex>().unwrap();
    let agent = server.agent().unwrap();
    let mut client = Client::new(&server).await;
    let lead = client
        .ok(
            "session.create",
            json!({"cwd":store.0,"tools":["echo","wait","agent"],
                "permissionPolicy":{"allowedTools":["echo","wait","agent"]}}),
        )
        .await["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let holder = client.ok("agent.list", json!({})).await[0]["agentId"]
        .as_str()
        .unwrap()
        .to_owned();
    let request = json!({"action":"request","agentId":holder,"prompt":"hello"});
    client
        .ok(
            "session.submit",
            json!({"sessionId":lead,"branchId":"main",
                "text":format!("tool:agent {request}"),"mode":"queue"}),
        )
        .await;
    let member = poll_member(&agent, &lead).await;
    client
        .ok("session.idle", json!({"sessionId":lead,"branchId":"main"}))
        .await;
    let mut marks = Marks::new();
    settle(&index, &mut marks, 0).await;
    assert_eq!(slots(&index), (0, 0), "both Sessions are unloaded");

    let mut watcher = Client::new(&server).await;
    watcher
        .ok("session.attach", json!({"sessionId":member}))
        .await;
    assert_eq!(slots(&index), (1, 0), "only the loaded member keeps a slot");

    let refused = client
        .rpc(
            "session.delete",
            json!({"sessionId":lead,"requireInactive":true}),
        )
        .await;
    assert_eq!(
        refused["error"]["data"]["appError"], "session_active",
        "{refused}"
    );
    assert_eq!(
        uses(&index, &lead),
        None,
        "the refused delete kept no slot for the leader"
    );
    assert_eq!(slots(&index), (1, 0));
    drop((client, watcher));
    server.shutdown();
    server.join().await.unwrap();
}

async fn poll_member(agent: &dim_agent_runtime::Agent, lead: &str) -> String {
    let session = agent.get_session(lead).unwrap();
    tokio::time::timeout(DEADLINE, async {
        loop {
            let report_delivered = chain_events(&session, "main", ..)
                .await
                .unwrap()
                .iter()
                .any(|event| {
                    matches!(&event.kind, EventKind::InputMessage(data)
                    if data.blocks.first().is_some_and(|block| matches!(block,
                        dim_agent_types::InputBlock::Raw { text, .. }
                            if text.starts_with("<dim-agent-report "))))
                });
            if report_delivered {
                let member = chain_events(&session, "main", ..)
                    .await
                    .unwrap()
                    .iter()
                    .find_map(|event| {
                        let EventKind::ToolResult(data) = &event.kind else {
                            return None;
                        };
                        data.results.iter().find_map(|result| {
                            let dim_agent_types::ToolContent::Text(text) = &result.result.content
                            else {
                                return None;
                            };
                            let value: Value = serde_json::from_str(text).ok()?;
                            (value["status"] == "running")
                                .then(|| value["sessionId"].as_str().unwrap().to_owned())
                        })
                    })
                    .expect("the request names its member");
                return member;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the member reported to the leader")
}

#[derive(Clone, Default)]
struct HeldRestore(Arc<HeldState>);
#[derive(Default)]
struct HeldState {
    held: Mutex<Option<String>>,
    refused: AtomicBool,
    entered: Notify,
    release: Notify,
}
impl HeldRestore {
    fn install(&self, builder: &mut AgentBuilder) {
        let held = self.clone();
        builder.require_feature(
            Feature::new("test.held-restore").session("test.held-restore", move |names| {
                Ok(Box::new(HeldRestorePart::new(names, held.clone())?))
            }),
        );
    }
    fn hold(&self, id: &str) {
        *self.0.held.lock().unwrap() = Some(id.to_owned());
    }
    fn refuse(&self) {
        self.0.refused.store(true, Ordering::Release);
    }
    async fn entered(&self) {
        tokio::time::timeout(DEADLINE, self.0.entered.notified())
            .await
            .expect("the held restore started");
    }
    fn release(&self) {
        self.0.release.notify_one();
    }
}
struct HeldRestorePart {
    held: HeldRestore,
    identity: Key<SessionScope>,
}
impl HeldRestorePart {
    fn new(names: &Names<'_>, held: HeldRestore) -> rutis::Result<Self> {
        Ok(Self {
            held,
            identity: names.key()?,
        })
    }
}
impl DynPlugin for HeldRestorePart {
    fn name(&self) -> &str {
        "test.held-restore"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.identity.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let identity = ctx.require_at(&self.identity)?;
            let state = &self.held.0;
            let held = identity.describe().expect("the Session is live").restored
                && state
                    .held
                    .lock()
                    .unwrap()
                    .take_if(|id| *id == identity.session_id())
                    .is_some();
            if held {
                state.entered.notify_one();
                state.release.notified().await;
                if state.refused.load(Ordering::Acquire) {
                    return Err(rutis::Error::from(rutis::host::ErrorKind::PluginFailed(
                        "the stored Session is refused".into(),
                    )));
                }
            }
            Ok(Effect::Done)
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closing_session_does_not_release_the_root_a_restore_owns() {
    use crate::settings::Settings;
    use dim_agent_capabilities::file_storage::{FileStorage, testing};

    let store = Store::new();
    let held = HeldRestore::default();
    let mut builder = builder();
    held.install(&mut builder);
    let models = Arc::new(
        dim_agent_aimux::AimuxModels::from_config(
            serde_json::from_value::<dim_agent_aimux::config::ModelConfigFile>(json!({
                "defaultModel":{"providerId":"local","modelId":"alpha"},
                "providers":[{"id":"local","kind":"openai-compatible","baseUrl":"http://127.0.0.1:9/v1",
                    "models":[{"id":"alpha","contextWindow":128000,"maxOutputTokens":4096,"config":{"maxTokens":64}}]}]
            }))
            .unwrap(),
        )
        .unwrap(),
    );
    let server = crate::serve(
        builder,
        ServerConfig {
            target_home: Some(store.0.clone()),
            model_catalog: Some(models),
            idle_unload_after: Duration::from_secs(3600),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let index = server.root.get::<AgentIndex>().unwrap();
    let files = server.service::<FileStorage>().unwrap();
    let settings = server.service::<Settings>().unwrap();
    let project = store.0.canonicalize().unwrap();
    let first = super::launch(&index, None, &project).await;
    let second = super::launch(&index, None, &project).await;
    let root = settings
        .authorized_projects()
        .into_iter()
        .find(|authorized| std::path::Path::new(&authorized.cwd) == project)
        .map(|authorized| authorized.root)
        .expect("the launches authorized the project");
    assert!(testing::root_held(&files, root));

    let using = index.acquire(&first).await.unwrap();
    let mut marks = Marks::new();
    settle(&index, &mut marks, 1).await;
    assert!(server.agent().unwrap().get_session(&second).is_none());
    assert!(testing::root_held(&files, root));

    held.hold(&second);
    let restoring = tokio::spawn({
        let index = index.clone();
        let second = second.clone();
        async move { index.acquire(&second).await }
    });
    held.entered().await;
    drop(using);
    index.close_session(&first).await.unwrap();
    assert!(
        testing::root_held(&files, root),
        "the Session the restore owns keeps the project's root"
    );
    held.release();
    let restored = restoring.await.unwrap().unwrap();
    assert!(testing::root_held(&files, root));
    drop(restored);
    let released = testing::root_releases(&files, root);
    index.close_session(&second).await.unwrap();
    assert!(
        testing::root_releases(&files, root) == released + 1,
        "the last Session's close released the project's descriptor"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_restore_settles_the_ownership_of_its_cancelled_caller() {
    use crate::settings::Settings;
    use dim_agent_capabilities::file_storage::{FileStorage, testing};

    let stored = super::stored().await;
    let held = HeldRestore::default();
    let mut builder = builder();
    held.install(&mut builder);
    let server = crate::serve(builder, super::product_config(&stored.directory))
        .await
        .unwrap();
    let index = server.root.get::<AgentIndex>().unwrap();
    let files = server.service::<FileStorage>().unwrap();
    let settings = server.service::<Settings>().unwrap();
    let project = stored.directory.canonicalize().unwrap();

    held.hold(&stored.session);
    held.refuse();
    let waiting = tokio::spawn({
        let index = index.clone();
        let session = stored.session.clone();
        async move { index.acquire(&session).await }
    });
    held.entered().await;
    let root = settings
        .authorized_projects()
        .into_iter()
        .find(|authorized| std::path::Path::new(&authorized.cwd) == project)
        .map(|authorized| authorized.root)
        .expect("the restore authorized the project");
    assert!(testing::root_held(&files, root));
    assert!(
        index
            .directory
            .inner
            .lock()
            .unwrap()
            .owners
            .contains_key(&stored.session),
        "the restore registers its ownership before it loads"
    );

    waiting.abort();
    match waiting.await {
        Err(error) => assert!(error.is_cancelled(), "the caller stopped waiting"),
        Ok(_) => panic!("the cancelled caller returned a Session use"),
    }
    let released = testing::root_releases(&files, root);
    held.release();
    let gate = index.slot(&stored.session).gate.clone().lock_owned().await;
    drop(gate);
    assert!(
        !index
            .directory
            .inner
            .lock()
            .unwrap()
            .owners
            .contains_key(&stored.session),
        "a refused restore ends the ownership it registered, whether or not a caller awaits it"
    );
    assert!(
        testing::root_releases(&files, root) == released + 1,
        "the last owner's refusal released the project's root"
    );
    assert!(
        index.session(&stored.session).is_none(),
        "the refused restore loaded no Session"
    );
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(stored.directory).unwrap();
}

#[tokio::test]
async fn static_history_releases_admission_between_pages_and_rechecks_deletion() {
    let store = Store::new();
    let server = store.serve(builder()).await;
    let index = server.root.get::<AgentIndex>().unwrap();
    let mut client = Client::new(&server).await;
    let id = client.create(&store).await;
    let mut marks = Marks::new();
    settle(&index, &mut marks, 0).await;
    let page = index.read_session(&id).await.unwrap();
    assert!(page.session.is_none());
    assert!(index.slot(&id).gate.try_lock().is_err());
    drop(page);
    let usage = tokio::time::timeout(DEADLINE, index.acquire(&id))
        .await
        .unwrap()
        .unwrap();
    assert!(index.read_session(&id).await.unwrap().session.is_some());
    drop(usage);
    settle(&index, &mut marks, 0).await;
    let page = index.read_session(&id).await.unwrap();
    let mut delete = std::pin::pin!(index.delete_if_inactive(&id));
    assert!(futures_util::poll!(&mut delete).is_pending());
    let mut next = std::pin::pin!(index.read_session(&id));
    assert!(futures_util::poll!(&mut next).is_pending());
    drop(page);
    let (deleted, read) = tokio::time::timeout(DEADLINE, async {
        tokio::join!(delete, async {
            next.await.map(|held| held.session.is_some())
        })
    })
    .await
    .unwrap();
    assert!(matches!(
        deleted.unwrap(),
        crate::agents::DeleteOutcome::Removed(true)
    ));
    assert!(matches!(
        read,
        Err(dim_agent_runtime::AgentError::Closed(_))
    ));
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test]
async fn missing_attachment_handler_does_not_restore_a_stored_session() {
    let store = Store::new();
    let mut installed = builder();
    dim_agent_attachments::install(&mut installed);
    let server = store.serve(installed).await;
    let mut client = Client::new(&server).await;
    let id = client.create(&store).await;
    let file = client
        .ok("attachment.put", json!({"sessionId":id,"text":"content"}))
        .await;
    let params = json!({"sessionId":id,"fileId":file["attachmentId"],"offset":0});
    assert_eq!(
        client.ok("attachment.read", params.clone()).await["data"],
        "Y29udGVudA=="
    );
    drop(client);
    server.shutdown();
    server.join().await.unwrap();

    let server = store.serve(builder()).await;
    let index = server.root.get::<AgentIndex>().unwrap();
    let mut client = Client::new(&server).await;
    client
        .ok("session.history.static", json!({"sessionId":id}))
        .await;
    assert_eq!(index.session_count(), 0);
    assert_eq!(
        client.rpc("attachment.read", params.clone()).await["error"]["code"],
        -32601
    );
    assert_eq!(index.session_count(), 0);
    let usage = index.acquire(&id).await.unwrap();
    assert_eq!(
        client.rpc("attachment.read", params).await["error"]["code"],
        -32601
    );
    drop(usage);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test]
async fn static_history_disconnect_releases_admission_during_sql() {
    interrupted_read("session.history.static", false).await;
}

#[tokio::test]
async fn static_history_unload_releases_admission_during_sql() {
    interrupted_read("session.history.static", true).await;
}

#[tokio::test]
async fn stored_attachment_disconnect_releases_admission_during_sql() {
    interrupted_read("attachment.read", false).await;
}

#[tokio::test]
async fn stored_attachment_unload_releases_admission_during_sql() {
    interrupted_read("attachment.read", true).await;
}

async fn interrupted_read(method: &str, unload: bool) {
    use crate::connection::ConnectionHub;
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

    let store = Store::new();
    let mut installed = builder();
    dim_agent_attachments::install(&mut installed);
    let server = store.serve(installed).await;
    let index = server.root.get::<AgentIndex>().unwrap();
    let mut client = Client::new(&server).await;
    let id = client.create(&store).await;
    let (table, params) = if method == "attachment.read" {
        let file = client
            .ok("attachment.put", json!({"sessionId":id,"text":"content"}))
            .await;
        (
            "session_file_owners",
            json!({"sessionId":id,"fileId":file["attachmentId"],"offset":0}),
        )
    } else {
        ("agent_sessions", json!({"sessionId":id}))
    };
    settle(&index, &mut Marks::new(), 0).await;
    let db = server.root.get::<crate::storage::SqliteStorage>().unwrap();
    let (arrive, entered) = tokio::sync::oneshot::channel();
    let (release, blocked) = std::sync::mpsc::channel();
    db.run_read(move |connection| {
        let mut arrive = Some(arrive);
        connection
            .authorizer(Some(move |ctx: AuthContext<'_>| {
                if let AuthAction::Read { table_name, .. } = ctx.action
                    && table_name == table
                    && let Some(arrive) = arrive.take()
                {
                    let _ = arrive.send(());
                    let _ = blocked.recv_timeout(DEADLINE);
                }
                Authorization::Allow
            }))
            .unwrap();
        Ok(())
    })
    .await
    .unwrap();
    tokio::select! {
        reply = client.rpc(method, params) => panic!("read finished before release: {reply}"),
        result = tokio::time::timeout(DEADLINE, entered) => result.unwrap().unwrap(),
    }
    assert!(index.slot(&id).gate.try_lock().is_err());
    if unload {
        server
            .root
            .get::<ConnectionHub>()
            .unwrap()
            .with_rpc(|rpc| rpc.unloading.cancel())
            .unwrap();
    } else {
        drop(client);
    }
    let resumed = tokio::time::timeout(Duration::from_secs(5), async {
        let usage = index.acquire(&id).await.unwrap();
        drop(usage);
        assert!(matches!(
            index.delete_if_inactive(&id).await.unwrap(),
            crate::agents::DeleteOutcome::Removed(true)
        ));
    })
    .await;
    release.send(()).unwrap();
    resumed.expect("opening and deleting must finish before the blocked read resumes");
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test]
async fn disconnected_static_reads_leave_the_admission_queue() {
    let store = Store::new();
    let mut installed = builder();
    dim_agent_attachments::install(&mut installed);
    let server = store.serve(installed).await;
    let index = server.root.get::<AgentIndex>().unwrap();
    let mut client = Client::new(&server).await;
    let id = client.create(&store).await;
    let file = client
        .ok("attachment.put", json!({"sessionId":id,"text":"content"}))
        .await;
    settle(&index, &mut Marks::new(), 0).await;
    let slot = index.slot(&id);
    let gate = slot.gate.lock().await;
    for (method, params) in [
        (
            "attachment.read",
            json!({"sessionId":id,"fileId":file["attachmentId"],"offset":0}),
        ),
        ("session.history.static", json!({"sessionId":id})),
    ] {
        let mut reader = Client::new(&server).await;
        let owners = Arc::strong_count(&slot.gate);
        tokio::select! {
            reply = reader.rpc(method, params) => panic!("read bypassed admission: {reply}"),
            result = tokio::time::timeout(DEADLINE, async {
                while Arc::strong_count(&slot.gate) == owners {
                    tokio::task::yield_now().await;
                }
            }) => result.unwrap(),
        }
        drop(reader);
        tokio::time::timeout(Duration::from_secs(5), async {
            while Arc::strong_count(&slot.gate) > owners {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("a disconnected read must not wait for the gate");
    }
    drop(gate);
    server.shutdown();
    server.join().await.unwrap();
}

struct HeldForkRestored {
    entered: Arc<Mutex<Option<tokio::sync::oneshot::Sender<String>>>>,
    release: Arc<Mutex<Option<tokio::sync::oneshot::Receiver<()>>>>,
}
impl DynPlugin for HeldForkRestored {
    fn name(&self) -> &str {
        "test.held-fork-restored"
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        let entered = self.entered.clone();
        let release = self.release.clone();
        Box::pin(async move {
            ctx.on::<super::SessionRestored>(move |event, _| {
                let entered = entered.clone();
                let release = release.clone();
                let session_id = event.session_id.clone();
                async move {
                    let tx = entered.lock().unwrap().take();
                    if let Some(tx) = tx {
                        let _ = tx.send(session_id);
                        let rx = release.lock().unwrap().take();
                        if let Some(rx) = rx {
                            let _ = rx.await;
                        }
                        return Err::<Option<()>, _>(rutis::Error::from(
                            rutis::host::ErrorKind::PluginFailed(
                                "fork restore announcement refused".into(),
                            ),
                        ));
                    }
                    Ok(None)
                }
            })?;
            Ok(Effect::Done)
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_into_another_directory_succeeds_when_restore_notification_fails() {
    let store = Store::new();
    let root = store.0.canonicalize().unwrap();
    let source = root.join("source");
    let destination = root.join("destination");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(&destination).unwrap();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let entered = Arc::new(Mutex::new(Some(entered_tx)));
    let release = Arc::new(Mutex::new(Some(release_rx)));
    let mut builder = builder();
    builder.plugin(move |_| {
        Ok(Box::new(HeldForkRestored {
            entered: entered.clone(),
            release: release.clone(),
        }))
    });
    let server = store.serve(builder).await;
    let mut client_a = Client::new(&server).await;
    let mut client_b = Client::new(&server).await;
    let source_id = client_a
        .ok("session.create", json!({"cwd":source,"tools":[]}))
        .await["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let fork_task = tokio::spawn({
        let source_id = source_id.clone();
        let destination = destination.clone();
        async move {
            let reply = client_a
                .rpc(
                    "session.fork",
                    json!({"sessionId":source_id,"at":0,"cwd":destination}),
                )
                .await;
            (reply, client_a)
        }
    });
    let fork_id = tokio::time::timeout(DEADLINE, entered_rx)
        .await
        .expect("fork reaches restore notification")
        .unwrap();
    let mut expected_ids = vec![source_id.clone(), fork_id.clone()];
    expected_ids.sort();
    assert_eq!(client_b.listed("session.summaries").await, expected_ids);
    client_b
        .ok(
            "session.attach",
            json!({"sessionId":fork_id,"expectedCwd":destination}),
        )
        .await;
    client_b
        .ok(
            "session.submit",
            json!({
                "sessionId":fork_id,"branchId":"main",
                "text":"peer message during restore","mode":"queue"
            }),
        )
        .await;
    client_b
        .ok(
            "session.idle",
            json!({"sessionId":fork_id,"branchId":"main"}),
        )
        .await;
    let history = client_b
        .ok(
            "session.history",
            json!({"sessionId":fork_id,"branchId":"main"}),
        )
        .await;
    assert!(
        history.to_string().contains("peer message during restore"),
        "{history}"
    );
    release_tx.send(()).unwrap();
    let (reply, mut client_a) = tokio::time::timeout(DEADLINE, fork_task)
        .await
        .expect("fork finishes after release")
        .unwrap();
    assert!(reply.get("error").is_none(), "{reply}");
    assert_eq!(reply["result"]["sessionId"], fork_id, "{reply}");
    assert!(reply["result"]["sequence"].as_u64().is_some(), "{reply}");
    assert_eq!(client_b.listed("session.summaries").await, expected_ids);
    client_a
        .ok(
            "session.attach",
            json!({"sessionId":fork_id,"expectedCwd":destination}),
        )
        .await;
    let after = client_a
        .ok(
            "session.history",
            json!({"sessionId":fork_id,"branchId":"main"}),
        )
        .await;
    assert!(
        after.to_string().contains("peer message during restore"),
        "{after}"
    );
    drop((client_a, client_b));
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_into_another_directory_succeeds_when_closed_before_restore_notification_fails() {
    let store = Store::new();
    let root = store.0.canonicalize().unwrap();
    let source = root.join("source");
    let destination = root.join("destination");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(&destination).unwrap();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let entered = Arc::new(Mutex::new(Some(entered_tx)));
    let release = Arc::new(Mutex::new(Some(release_rx)));
    let mut builder_with_hook = builder();
    builder_with_hook.plugin(move |_| {
        Ok(Box::new(HeldForkRestored {
            entered: entered.clone(),
            release: release.clone(),
        }))
    });
    let server = store.serve(builder_with_hook).await;
    let mut client_a = Client::new(&server).await;
    let mut client_b = Client::new(&server).await;
    let source_id = client_a
        .ok("session.create", json!({"cwd":source,"tools":[]}))
        .await["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    client_a
        .ok(
            "session.submit",
            json!({
                "sessionId":source_id,"branchId":"main",
                "text":"source message before fork","mode":"queue"
            }),
        )
        .await;
    client_a
        .ok(
            "session.idle",
            json!({"sessionId":source_id,"branchId":"main"}),
        )
        .await;
    let source_history = client_a
        .ok(
            "session.history",
            json!({"sessionId":source_id,"branchId":"main"}),
        )
        .await;
    let at = source_history["through"].as_u64().unwrap();
    assert!(at > 0, "{source_history}");
    let fork_task = tokio::spawn({
        let source_id = source_id.clone();
        let destination = destination.clone();
        async move {
            let reply = client_a
                .rpc(
                    "session.fork",
                    json!({
                        "sessionId":source_id,
                        "at":at,
                        "cwd":destination,
                        "appendSystemPrompt":"forked instructions"
                    }),
                )
                .await;
            (reply, client_a)
        }
    });
    let fork_id = tokio::time::timeout(DEADLINE, entered_rx)
        .await
        .expect("fork reaches restore notification")
        .unwrap();
    client_b
        .ok("session.close", json!({"sessionId":fork_id}))
        .await;
    release_tx.send(()).unwrap();
    let (reply, client_a) = tokio::time::timeout(DEADLINE, fork_task)
        .await
        .expect("fork finishes after release")
        .unwrap();
    assert!(reply.get("error").is_none(), "{reply}");
    assert_eq!(reply["result"]["sessionId"], fork_id, "{reply}");
    let sequence = reply["result"]["sequence"].as_u64().unwrap();
    assert!(sequence > at, "sequence {sequence} should exceed cut {at}");
    drop((client_a, client_b));
    server.shutdown();
    server.join().await.unwrap();

    let server = store.serve(builder()).await;
    let mut client = Client::new(&server).await;
    client
        .ok(
            "session.attach",
            json!({"sessionId":fork_id,"expectedCwd":destination}),
        )
        .await;
    let reopened = client
        .ok(
            "session.history",
            json!({"sessionId":fork_id,"branchId":"main"}),
        )
        .await;
    assert!(
        reopened["through"].as_u64().unwrap() >= sequence,
        "reopened head should include fork sequence {sequence}: {reopened}"
    );
    assert!(
        reopened.to_string().contains("source message before fork"),
        "{reopened}"
    );
    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}
