use super::super::deletion::eventually;
use super::*;
use dim_agent_capabilities::file_storage::{FileStorage, testing};
use dim_agent_runtime::SessionLines;
use dim_agent_runtime::testing::branch_events;
use dim_agent_runtime::{SessionScope, TimelineLifecycle};
use dim_app_server::mcp::config::McpSettings;
use dim_app_server::settings::{Settings, SettingsScope};

async fn read_mcp_settings(
    settings: &Settings,
    scope: SettingsScope,
    cancel: &CancellationToken,
) -> dim_app_server::settings::SettingsSnapshot<McpSettings> {
    let snapshot =
        dim_app_server::settings::read_private(settings, McpSettings::NAMESPACE, scope, cancel)
            .await
            .unwrap();
    let document = serde_json::from_value(snapshot.document).unwrap();
    dim_app_server::settings::SettingsSnapshot {
        revision: snapshot.revision,
        document,
    }
}
async fn replace_mcp_settings(
    settings: &Settings,
    scope: SettingsScope,
    expected_revision: &str,
    document: McpSettings,
    cancel: &CancellationToken,
) -> dim_app_server::settings::SettingsSnapshot<McpSettings> {
    let snapshot = dim_app_server::settings::replace_private(
        settings,
        McpSettings::NAMESPACE,
        scope,
        expected_revision,
        serde_json::to_value(document).unwrap(),
        cancel,
    )
    .await
    .unwrap();
    let document = serde_json::from_value(snapshot.document).unwrap();
    dim_app_server::settings::SettingsSnapshot {
        revision: snapshot.revision,
        document,
    }
}

use rutis::host::CtxHost;
use std::sync::Weak;
use tokio::sync::Notify;

const GRACE: Duration = Duration::from_millis(200);
const DEADLINE: Duration = Duration::from_secs(20);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn checked_attach_rejects_a_different_cwd_before_restoring_the_session() {
    let store = Store::new();
    let loads = Loads::default();
    let Served {
        server,
        agent,
        sessions,
        mut client,
        ..
    } = serve_unloading(&store, &loads, GRACE).await;
    client_session(&mut client, &agent, host_policy()).await;
    let id = launch(&sessions).await;
    loads.released(&id).await;
    let alias = store.0.join("legacy-cwd");
    std::os::unix::fs::symlink(std::env::temp_dir(), &alias).unwrap();
    rusqlite::Connection::open(store.database())
        .unwrap()
        .execute(
            "UPDATE agent_sessions SET config=json_set(config,'$.cwd',?2) WHERE session_id=?1",
            rusqlite::params![id, alias.to_str().unwrap()],
        )
        .unwrap();
    let before = loads.of(&id);
    let rejected = client
        .rpc(
            "session.attach",
            json!({
                "sessionId":id,"expectedCwd":std::env::current_dir().unwrap()
            }),
        )
        .await;
    assert!(rejected.get("error").is_some(), "{rejected}");
    assert_eq!(
        loads.of(&id),
        before,
        "a mismatched attach must not mount Session plugins"
    );
    let accepted = client
        .rpc(
            "session.attach",
            json!({
                "sessionId":id,"expectedCwd":std::env::temp_dir()
            }),
        )
        .await;
    assert_ok(&accepted);
    assert_eq!(loads.of(&id), (before.0 + 1, true));
    assert_ok(
        &client
            .rpc(
                "session.attach",
                json!({"sessionId":id,"expectedCwd":std::env::temp_dir()}),
            )
            .await,
    );
    assert_eq!(
        loads.of(&id),
        (before.0 + 1, true),
        "a checked attach to the loaded legacy cwd reuses its Session"
    );

    server.shutdown();
    server.join().await.unwrap();
}

#[derive(Clone, Default)]
pub(crate) struct Loads(Arc<LoadsState>);
type Load = (String, bool, Weak<dyn TimelineLifecycle>);
#[derive(Default)]
struct LoadsState {
    loads: std::sync::Mutex<Vec<Load>>,
    held: std::sync::Mutex<Option<String>>,
    entered: Notify,
    release: Notify,
}
impl Loads {
    pub(crate) fn install(&self, builder: &mut AgentBuilder) {
        let loads = self.clone();
        builder.require_feature(
            Feature::new("test.loads").session("test.loads", move |names| {
                Ok(Box::new(LoadsPart::new(names, loads.clone())?))
            }),
        );
    }
    pub(crate) fn of(&self, id: &str) -> (usize, bool) {
        let loads = self.0.loads.lock().unwrap();
        let mut of = loads.iter().filter(|(session, ..)| session == id);
        let count = of.clone().count();
        (
            count,
            of.next_back().is_some_and(|(_, restored, _)| *restored),
        )
    }
    pub(crate) async fn released(&self, id: &str) {
        eventually(&format!("instances of {id} released"), || {
            self.0
                .loads
                .lock()
                .unwrap()
                .iter()
                .filter(|(session, ..)| session == id)
                .all(|(.., tree)| tree.upgrade().is_none())
        })
        .await;
    }
    fn hold(&self, id: &str) {
        *self.0.held.lock().unwrap() = Some(id.to_owned());
    }
    async fn entered(&self) {
        tokio::time::timeout(DEADLINE, self.0.entered.notified())
            .await
            .expect("the held unload started");
    }
    fn release(&self) {
        self.0.release.notify_one();
    }
}
struct LoadsPart(
    Loads,
    rutis::host::Key<SessionScope>,
    rutis::host::Key<dyn TimelineLifecycle>,
    rutis::host::Key<dim_agent_runtime::SessionLifecycle>,
);
impl LoadsPart {
    fn new(names: &dim_agent_runtime::Names<'_>, a0: Loads) -> rutis::Result<Self> {
        Ok(Self(
            a0,
            names.key()?,
            Key::of().instance(names.instance(dim_agent_runtime::SESSION_GROUP)?),
            names.key()?,
        ))
    }
}
impl rutis::host::DynPlugin for LoadsPart {
    fn name(&self) -> &str {
        "test.loads"
    }
    fn injects(&self) -> Vec<rutis::host::TypeKey> {
        vec![self.1.erase(), self.2.erase(), self.3.erase()]
    }
    fn apply<'a>(
        &'a self,
        ctx: &'a rutis::Ctx,
    ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
        Box::pin(async move {
            let identity = ctx.require_at(&self.1)?;
            let tree = ctx.require_at(&self.2)?;
            let lifecycle = ctx.require_at(&self.3)?;
            let state = self.0.0.clone();
            let restored = identity
                .describe()
                .map(|description| description.restored)
                .unwrap_or(false);
            state.loads.lock().unwrap().push((
                identity.session_id(),
                restored,
                Arc::downgrade(&tree),
            ));
            ctx.effect(move || async move {
                let held = lifecycle.unloading()
                    && state
                        .held
                        .lock()
                        .unwrap()
                        .take_if(|id| *id == identity.session_id())
                        .is_some();
                if held {
                    state.entered.notify_one();
                    state.release.notified().await;
                }
                Ok(())
            })?;
            Ok(rutis::host::Effect::Done)
        })
    }
}

async fn serve_unloading(store: &Store, loads: &Loads, grace: Duration) -> Served {
    serve_with(Setup {
        database: Some(store.database()),
        grace: Some(grace),
        loads: Some(loads.clone()),
        ..Default::default()
    })
    .await
}

async fn loaded(client: &mut Client) -> u64 {
    let listed = client.rpc("agent.list", json!({})).await;
    listed["result"][0]["sessions"].as_u64().unwrap()
}
async fn launch(sessions: &Sessions) -> String {
    let reply = sessions
        .ok("launch", json!({"cwd":std::env::temp_dir()}))
        .await;
    reply["sessionId"].as_str().unwrap().to_owned()
}
fn at(id: &str) -> Value {
    json!({"sessionId":id,"branchId":"main"})
}
fn text_input(id: &str, submission: &str, text: &str) -> Value {
    json!({"sessionId":id,"branchId":"main","mode":"queue","submissionId":submission,
        "rawBlocks":[],"content":[{"type":"text","text":text}]})
}
async fn pages(sessions: &Sessions, id: &str, through: u64, limit: usize) -> Vec<Value> {
    let mut events = vec![];
    let mut after = 0;
    while after < through {
        let page = sessions
            .ok(
                "history",
                json!({"sessionId":id,"branchId":"main","after":after,"limit":limit,"through":through}),
            )
            .await;
        let page = page["events"].as_array().unwrap().clone();
        after = page.last().unwrap()["sequence"].as_u64().unwrap();
        events.extend(page);
    }
    events
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fifty_dropped_runs_unload_and_the_next_input_restores_one() {
    let store = Store::new();
    let loads = Loads::default();
    let Served {
        server,
        agent,
        sessions,
        mut client,
        ..
    } = serve_unloading(&store, &loads, GRACE).await;
    client_session(&mut client, &agent, host_policy()).await;
    let mut runs = vec![];
    for run in 0..50 {
        let id = launch(&sessions).await;
        sessions
            .input(text_input(&id, &format!("test:{run}"), "hello"))
            .await;
        let through = sessions.idle(&at(&id)).await;
        let events = pages(&sessions, &id, through, 4).await;
        runs.push((id, through, events));
    }
    eventually("every Session unloaded", || agent.sessions().is_empty()).await;
    assert_eq!(loaded(&mut client).await, 0);
    for (id, ..) in &runs {
        loads.released(id).await;
        assert_eq!(loads.of(id), (1, false), "{id} was not restored");
    }
    let listed = client.rpc("session.summaries", json!({})).await;
    for (id, through, _) in &runs {
        let info = listed["result"]
            .as_array()
            .unwrap()
            .iter()
            .find(|info| info["sessionId"] == *id)
            .unwrap_or_else(|| panic!("{id} listed: {listed}"));
        assert_eq!(info["sequence"], *through, "{info}");
    }
    assert_eq!(loaded(&mut client).await, 0);

    let (first, through, _) = &runs[0];
    let receipt = sessions
        .input(text_input(first, "test:again", "again"))
        .await;
    assert_eq!(loads.of(first), (2, true));
    let idle = sessions.idle(&at(first)).await;
    let after = pages(&sessions, first, idle, 256).await;
    let after: Vec<_> = after
        .iter()
        .skip_while(|event| event["sequence"].as_u64().unwrap() <= *through)
        .collect();
    assert_eq!(after[0]["type"], "branch", "{after:?}");
    assert_eq!(after[0]["name"], "resume", "{after:?}");
    assert!(
        after
            .iter()
            .skip_while(|event| event["id"] != receipt["id"])
            .any(|event| event["type"] == "turn" && event["name"] == "end"),
        "the restored Session ran its turn: {after:?}"
    );
    for (id, through, events) in &runs {
        assert_eq!(&pages(&sessions, id, *through, 4).await, events, "{id}");
        assert!(loads.of(id).1, "expected Session {id} to be restored");
    }
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_is_not_restored_between_its_calls() {
    const GRACE: Duration = Duration::from_millis(800);
    let store = Store::new();
    let loads = Loads::default();
    let Served {
        server,
        agent,
        sessions,
        mut client,
        ..
    } = serve_unloading(&store, &loads, GRACE).await;
    client_session(&mut client, &agent, host_policy()).await;
    let id = launch(&sessions).await;
    let session = agent.get_session(&id).unwrap();
    let gap = || tokio::time::sleep(GRACE / 4);
    gap().await;
    sessions.input(text_input(&id, "test:run", "hello")).await;
    gap().await;
    let through = sessions.idle(&at(&id)).await;
    let mut events = vec![];
    let mut after = 0;
    while after < through {
        gap().await;
        let page = sessions
            .ok(
                "history",
                json!({"sessionId":id,"branchId":"main","after":after,"limit":3,"through":through}),
            )
            .await;
        let page = page["events"].as_array().unwrap().clone();
        after = page.last().unwrap()["sequence"].as_u64().unwrap();
        events.extend(page);
    }
    assert!(events.len() > 6, "three pages or more: {events:?}");
    assert!(
        !events
            .iter()
            .any(|event| event["type"] == "branch" && event["name"] == "resume"),
        "{events:?}"
    );
    assert_eq!(loads.of(&id), (1, false));
    unloaded(session).await;
    loads.released(&id).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_is_unloaded_without_a_native_store() {
    let loads = Loads::default();
    let Served {
        server,
        agent,
        sessions,
        mut client,
        ..
    } = serve_with(Setup {
        grace: Some(GRACE),
        loads: Some(loads.clone()),
        ..Default::default()
    })
    .await;
    client_session(&mut client, &agent, host_policy()).await;
    let id = launch(&sessions).await;
    sessions.input(text_input(&id, "test:run", "hello")).await;
    sessions.idle(&at(&id)).await;
    tokio::time::sleep(GRACE * 5).await;
    assert_eq!(loaded(&mut client).await, 2);
    assert!(agent.get_session(&id).is_some());
    assert_eq!(loads.of(&id), (1, false));
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_zero_grace_is_refused() {
    let refused = serve(
        AgentBuilder::new(AgentConfig::default()),
        ServerConfig {
            idle_unload_after: Duration::ZERO,
            ..Default::default()
        },
    )
    .await
    .err()
    .expect("a zero grace must fail");
    assert!(
        matches!(refused, dim_app_server::ServerError::Configuration(_)),
        "{refused}"
    );
}

async fn idle_run(sessions: &Sessions, agent: &Agent) -> Session {
    let id = launch(sessions).await;
    sessions.input(text_input(&id, "test:run", "hello")).await;
    sessions.idle(&at(&id)).await;
    agent.get_session(&id).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn calls_during_an_unload_wait_and_read_the_restored_session() {
    let store = Store::new();
    let loads = Loads::default();
    let Served {
        server,
        agent,
        sessions,
        mut client,
        ..
    } = serve_unloading(&store, &loads, GRACE).await;
    client_session(&mut client, &agent, host_policy()).await;
    let session = idle_run(&sessions, &agent).await;
    let id = session.id().to_owned();
    let through = session.sequence("main").unwrap();
    loads.hold(&id);
    loads.entered().await;
    let native = tokio::spawn({
        let sessions = sessions.clone();
        let request = json!({"sessionId":id,"branchId":"main","through":through});
        async move { sessions.call("history", request).await }
    });
    let rpc = client
        .send(
            "session.history",
            json!({"sessionId":id,"branchId":"main","after":0,"limit":1000}),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !native.is_finished(),
        "the call waits for the release: no reply within 100 ms"
    );
    loads.release();
    unloaded(session).await;
    let native = native.await.unwrap();
    assert_eq!(native["ok"], true, "{native}");
    assert_eq!(native["value"]["through"], through);
    let rpc = client.response(rpc).await;
    assert_ok(&rpc);
    assert!(
        rpc["result"]["through"].as_u64().unwrap() > through,
        "{rpc}"
    );
    assert_eq!(loads.of(&id), (2, true));
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_client_history_read_acquires_an_unloaded_session() {
    let store = Store::new();
    let loads = Loads::default();
    let Served {
        server,
        agent,
        sessions,
        mut client,
        ..
    } = serve_unloading(&store, &loads, GRACE).await;
    client_session(&mut client, &agent, host_policy()).await;
    let id = launch(&sessions).await;
    sessions.input(text_input(&id, "test:read", "hello")).await;
    let through = sessions.idle(&at(&id)).await;
    let history = json!({"sessionId":id,"branchId":"main","after":0,"limit":256,
        "through":through});
    let before = client.rpc("session.history", history.clone()).await;
    assert_ok(&before);
    unloaded(agent.get_session(&id).unwrap()).await;
    loads.released(&id).await;
    assert_eq!(loads.of(&id), (1, false));

    let page = client.rpc("session.history", history).await;
    assert_ok(&page);
    assert_eq!(loads.of(&id), (2, true), "the read acquired the Session");
    assert_eq!(
        page["result"]["events"], before["result"]["events"],
        "the restored Session pages the same facts"
    );
    assert!(
        page["result"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["type"] == "input"
                && event["data"]["user"]["content"][0]["text"] == "hello"),
        "{page}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_index_reload_waits_for_a_release_and_the_next_generation_unloads() {
    let store = Store::new();
    let loads = Loads::default();
    let Served {
        server,
        agent,
        sessions,
        mut client,
        ..
    } = serve_unloading(&store, &loads, GRACE).await;
    client_session(&mut client, &agent, host_policy()).await;
    let first = idle_run(&sessions, &agent).await;
    let first_id = first.id().to_owned();
    loads.hold(&first_id);
    loads.entered().await;
    let second = idle_run(&sessions, &agent).await;
    let second_id = second.id().to_owned();
    {
        let restart = server.restart("Agents");
        tokio::pin!(restart);
        assert!(
            tokio::time::timeout(Duration::from_millis(200), &mut restart)
                .await
                .is_err(),
            "the old generation ends after its release"
        );
        loads.release();
        restart.await.unwrap();
    }
    unloaded(first).await;
    unloaded(second).await;
    let listed = client.rpc("session.summaries", json!({})).await;
    for id in [&first_id, &second_id] {
        assert!(
            listed["result"]
                .as_array()
                .unwrap()
                .iter()
                .any(|info| info["sessionId"] == **id),
            "{id}: {listed}"
        );
    }
    assert_eq!(loads.of(&second_id), (1, false));
    let read = sessions.ok("history", at(&first_id)).await;
    assert!(read["through"].as_u64().unwrap() > 0, "{read}");
    assert_eq!(loads.of(&first_id), (2, true));
    server.shutdown();
    server.join().await.unwrap();
}

async fn passes(sessions: &Sessions, agent: &Agent) {
    let id = launch(sessions).await;
    unloaded(agent.get_session(&id).unwrap()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_attached_client_holds_its_session_until_it_detaches_or_disconnects() {
    let store = Store::new();
    let loads = Loads::default();
    let Served {
        server,
        agent,
        sessions,
        mut client,
        ..
    } = serve_unloading(&store, &loads, GRACE).await;
    let session = client_session(&mut client, &agent, host_policy()).await;
    let id = session.id().to_owned();
    let attach = json!({"sessionId":id});
    assert_ok(&client.rpc("session.attach", attach.clone()).await);
    passes(&sessions, &agent).await;
    passes(&sessions, &agent).await;
    assert!(!session.is_unloading());
    assert_ok(&client.rpc("session.detach", attach.clone()).await);
    unloaded(session).await;

    assert_ok(&client.rpc("session.attach", attach.clone()).await);
    assert_eq!(loads.of(&id), (2, true));
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":id,"branchId":"main","text":"streamed"}),
            )
            .await,
    );
    loop {
        let notice = client.notice("session.event").await;
        let event = &notice["params"]["event"];
        if notice["params"]["sessionId"] == *id && event["type"] == "turn" && event["name"] == "end"
        {
            break;
        }
    }
    assert_ok(&client.rpc("session.detach", attach.clone()).await);

    let session = agent.get_session(&id).unwrap();
    let mut other = Client::new_version(&server, false, 4).await;
    assert_ok(&other.rpc("session.attach", attach.clone()).await);
    passes(&sessions, &agent).await;
    assert!(!session.is_unloading());
    drop(other);
    unloaded(session).await;
    loads.released(&id).await;
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pending_approval_keeps_a_launched_session_until_stop() {
    let store = Store::new();
    let loads = Loads::default();
    let Served {
        server,
        agent,
        sessions,
        mut client,
        ..
    } = serve_unloading(&store, &loads, GRACE).await;
    client_session(&mut client, &agent, host_policy()).await;
    let session = awaiting_approval(&sessions, &agent).await;
    passes(&sessions, &agent).await;
    passes(&sessions, &agent).await;
    assert!(!session.is_unloading());
    sessions.stop(&at(session.id())).await;
    let id = session.id().to_owned();
    unloaded(session).await;
    assert_eq!(loads.of(&id), (1, false));
    server.shutdown();
    server.join().await.unwrap();
}

struct HeldStream {
    held: std::sync::atomic::AtomicBool,
    entered: Arc<Notify>,
    release: Arc<Notify>,
}
impl dim_agent_capabilities::host::ModelDriver for HeldStream {
    fn invoke(
        &self,
        request: Arc<dim_agent_types::ModelRequest>,
        connection: dim_agent_capabilities::host::ModelConnection,
        cancel: CancellationToken,
    ) -> dim_agent_capabilities::host::HostFuture<'_, dim_agent_capabilities::host::ModelStream>
    {
        use dim_agent_capabilities::host::ModelChunk;
        Box::pin(async move {
            let stream = dim_agent_capabilities::host::ModelDriver::invoke(
                &dim_agent_capabilities::defaults::adapters::EchoModel,
                request,
                connection,
                cancel,
            )
            .await?;
            if !self.held.swap(false, Ordering::SeqCst) {
                return Ok(stream);
            }
            let mut head = vec![];
            let mut tail = vec![];
            for chunk in stream.collect::<Vec<_>>().await {
                match chunk? {
                    ModelChunk::Text(text) => {
                        let (first, second) = text.split_at(text.len() / 2);
                        head.push(Ok(ModelChunk::Text(first.into())));
                        tail.push(Ok(ModelChunk::Text(second.into())));
                    }
                    chunk if tail.is_empty() => head.push(Ok(chunk)),
                    chunk => tail.push(Ok(chunk)),
                }
            }
            let (entered, release) = (self.entered.clone(), self.release.clone());
            let wait = futures_util::stream::once(async move {
                entered.notify_one();
                release.notified().await;
            })
            .filter_map(|()| async { None });
            Ok(Box::pin(
                futures_util::stream::iter(head)
                    .chain(wait)
                    .chain(futures_util::stream::iter(tail)),
            ) as dim_agent_capabilities::host::ModelStream)
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_unload_leaves_a_streaming_response_intact() {
    let store = Store::new();
    let loads = Loads::default();
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let Served {
        server,
        agent,
        sessions,
        mut client,
        ..
    } = serve_with(Setup {
        database: Some(store.database()),
        grace: Some(GRACE),
        loads: Some(loads.clone()),
        model: Some(Arc::new(HeldStream {
            held: true.into(),
            entered: entered.clone(),
            release: release.clone(),
        })),
        ..Default::default()
    })
    .await;
    client_session(&mut client, &agent, host_policy()).await;
    let id = launch(&sessions).await;
    let session = agent.get_session(&id).unwrap();
    let receipt = sessions
        .input(text_input(&id, "test:stream", "a streamed reply"))
        .await;
    tokio::time::timeout(DEADLINE, entered.notified())
        .await
        .expect("the reply started streaming");
    passes(&sessions, &agent).await;
    passes(&sessions, &agent).await;
    assert!(!session.is_unloading());
    let first = client
        .rpc("session.history.static", json!({"sessionId":id,"limit":1}))
        .await;
    assert_ok(&first);
    let cut = first["result"]["through"].as_u64().unwrap();
    assert_eq!(cut, session.sequence("main").unwrap());
    let next = first["result"]["nextAfter"].as_u64().unwrap();
    assert!(next < cut);
    release.notify_one();
    let through = sessions.idle(&at(&id)).await;
    assert!(through > cut);
    let page = json!({"sessionId":id,"branchId":"main","after":next,"through":cut});
    let actual = client.rpc("session.history.static", page.clone()).await;
    let expected = client.rpc("session.history", page).await;
    assert_ok(&actual);
    assert_ok(&expected);
    assert_eq!(actual["result"]["events"], expected["result"]["events"]);
    assert_eq!(actual["result"]["nextAfter"], cut);
    assert_eq!(actual["result"]["done"], true);
    let events = branch_events(&session, "main", ..=through).await.unwrap();
    let turn: Vec<_> = events
        .iter()
        .skip_while(|event| event.id != receipt["id"])
        .collect();
    let text: String = turn
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::Text(data) => Some(data.delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "Echo: a streamed reply");
    assert!(
        !turn
            .iter()
            .any(|event| matches!(event.kind, EventKind::StopInterrupt(_))),
        "{turn:?}"
    );
    assert!(turn.iter().any(|event| matches!(&event.kind,
        EventKind::TurnEnd(data)
            if matches!(data.outcome, dim_agent_types::TurnOutcome::Completed { .. }))));
    unloaded(session).await;
    assert_eq!(loads.of(&id), (1, false));
    server.shutdown();
    server.join().await.unwrap();
}

fn stored_heads(store: &Store, id: &str) -> std::collections::BTreeMap<String, u64> {
    let connection = rusqlite::Connection::open(store.database()).unwrap();
    let mut query = connection
        .prepare("SELECT branch_id, sequence FROM timeline_branches WHERE session_id=?1")
        .unwrap();
    query
        .query_map([id], |row| Ok((row.get(0)?, row.get::<_, i64>(1)? as u64)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unload_writes_nothing_and_the_restore_only_records_housekeeping() {
    let store = Store::new();
    let loads = Loads::default();
    let Served {
        server,
        agent,
        sessions,
        mut client,
        ..
    } = serve_unloading(&store, &loads, GRACE).await;
    let mut create = create(json!(["branch"]));
    create["permissionPolicy"]["allowedTools"] = json!(["branch"]);
    let created = client.rpc("session.create", create).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    super::super::deletion::turn(&mut client, &id, "hello").await;
    let created = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":session.sequence("main").unwrap(),
                "prompt":"child"}),
        )
        .await;
    assert_ok(&created);
    let child = created["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut heads = std::collections::BTreeMap::new();
    for branch in ["main", child.as_str()] {
        let request = json!({"sessionId":id,"branchId":branch});
        let idle = sessions.idle(&request).await;
        heads.insert(branch.to_owned(), idle);
    }
    assert_eq!(stored_heads(&store, &id), heads);
    let updated_at = |store: &Store, id: &str| -> i64 {
        rusqlite::Connection::open(store.database())
            .unwrap()
            .query_row(
                "SELECT updated_at_ms FROM session_catalog WHERE session_id=?1",
                [id],
                |row| row.get(0),
            )
            .unwrap()
    };
    let steady = updated_at(&store, &id);
    unloaded(session).await;
    assert_eq!(updated_at(&store, &id), steady);
    assert_eq!(stored_heads(&store, &id), heads);
    let listed = client.rpc("session.summaries", json!({})).await;
    assert!(
        listed["result"]
            .as_array()
            .unwrap()
            .iter()
            .any(|info| info["sessionId"] == *id && info["sequence"] == heads["main"]),
        "{listed}"
    );
    assert_ok(&client.rpc("session.attach", json!({"sessionId":id})).await);
    assert_eq!(updated_at(&store, &id), steady);
    for (branch, head) in &heads {
        let at = json!({"sessionId":id,"branchId":branch});
        let idle = sessions.idle(&at.clone()).await;
        let mut request = at;
        request["after"] = json!(head);
        request["through"] = json!(idle);
        let added = sessions.ok("history", request).await["events"].clone();
        let added: Vec<_> = added
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| {
                !((event["type"] == "input"
                    && ((event["name"] == "applied" && event["data"]["mode"] == "append")
                        || (event["name"] == "message" && event["data"]["user"].is_null())))
                    || (event["type"] == "input-queue"
                        && matches!(event["name"].as_str(), Some("node" | "recovered")))
                    || (event["type"] == "prompt-state" && event["name"] == "recovered"))
            })
            .map(|event| format!("{}/{}", event["type"], event["name"]).replace('"', ""))
            .collect();
        assert_eq!(added, ["branch/resume"], "{branch}");
    }
    assert_eq!(loads.of(&id), (2, true));
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn listing_while_sessions_unload_never_fails_or_omits_one() {
    let store = Store::new();
    let loads = Loads::default();
    let Served {
        server,
        agent,
        sessions,
        mut client,
        ..
    } = serve_unloading(&store, &loads, GRACE).await;
    client_session(&mut client, &agent, host_policy()).await;
    let mut runs = std::collections::BTreeMap::new();
    let mut last = String::new();
    for run in 0..10 {
        let id = launch(&sessions).await;
        last.clone_from(&id);
        let text = format!("run {run}");
        sessions.input(text_input(&id, "test:run", &text)).await;
        let head = sessions.idle(&at(&id)).await;
        runs.insert(id, (head, text));
    }
    let check = async |client: &mut Client| {
        let listed = client.rpc("session.summaries", json!({})).await;
        let summaries = client.rpc("session.summaries", json!({})).await;
        for reply in [&listed, &summaries] {
            assert_ok(reply);
            for (id, (head, _)) in &runs {
                let row = reply["result"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["sessionId"] == **id)
                    .unwrap_or_else(|| panic!("{id} omitted: {reply}"));
                assert_eq!(row["sequence"], *head, "{row}");
                if *reply == summaries {
                    assert_eq!(row["preview"], runs[id].1, "{row}");
                }
            }
        }
    };
    loads.hold(&last);
    loads.entered().await;
    check(&mut client).await;
    loads.release();
    tokio::time::timeout(DEADLINE, async {
        loop {
            let unloading = !agent.sessions().is_empty();
            check(&mut client).await;
            if !unloading {
                break;
            }
        }
    })
    .await
    .expect("every Session unloaded");
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unloaded_session_is_deleted_as_stored_and_forked_after_a_restore() {
    let store = Store::new();
    let loads = Loads::default();
    let Served {
        server,
        agent,
        sessions,
        mut client,
        ..
    } = serve_unloading(&store, &loads, GRACE).await;
    client_session(&mut client, &agent, host_policy()).await;
    let doomed = idle_run(&sessions, &agent).await;
    let doomed_id = doomed.id().to_owned();
    unloaded(doomed).await;
    assert_eq!(
        sessions.ok("delete", json!({"sessionId":doomed_id})).await,
        json!({})
    );
    assert_eq!(
        loads.of(&doomed_id),
        (1, false),
        "deleted without a restore"
    );
    assert!(stored_heads(&store, &doomed_id).is_empty());
    let listed = client.rpc("session.summaries", json!({})).await;
    assert!(
        !listed["result"]
            .as_array()
            .unwrap()
            .iter()
            .any(|info| info["sessionId"] == *doomed_id),
        "{listed}"
    );

    let source = idle_run(&sessions, &agent).await;
    let source_id = source.id().to_owned();
    let cut = source.sequence("main").unwrap();
    unloaded(source).await;
    let forked = client
        .rpc("session.fork", json!({"sessionId":source_id,"at":cut}))
        .await;
    assert_ok(&forked);
    let fork_id = forked["result"]["sessionId"]
        .as_str()
        .unwrap_or_else(|| panic!("{forked}"))
        .to_owned();
    assert_eq!(loads.of(&source_id), (2, true));
    for id in [&source_id, &fork_id] {
        eventually(&format!("{id} unloaded"), || {
            agent.get_session(id).is_none()
        })
        .await;
        loads.released(id).await;
    }
    assert_eq!(loads.of(&fork_id), (1, false));
    let listed = client.rpc("session.summaries", json!({})).await;
    for id in [&source_id, &fork_id] {
        assert!(
            listed["result"]
                .as_array()
                .unwrap()
                .iter()
                .any(|info| info["sessionId"] == **id),
            "{id} unloaded, not closed: {listed}"
        );
    }
    server.shutdown();
    server.join().await.unwrap();
}

async fn catalog_sequence(client: &mut Client, id: &str) -> u64 {
    let listed = client.rpc("session.catalog", json!({})).await;
    assert_ok(&listed);
    listed["result"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["sessionId"] == json!(id))
        .unwrap_or_else(|| panic!("{id} is listed: {listed}"))["sequence"]
        .as_u64()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_catalog_sequence_stays_the_roots_across_an_idle_unload() {
    let store = Store::new();
    let loads = Loads::default();
    let Served {
        server,
        agent,
        sessions,
        mut client,
        ..
    } = serve_unloading(&store, &loads, GRACE).await;
    let mut create = create(json!(["branch"]));
    create["permissionPolicy"]["allowedTools"] = json!(["branch"]);
    let created = client.rpc("session.create", create).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    super::super::deletion::turn(&mut client, &id, "root turn").await;
    let cut = session.sequence("main").unwrap();
    let opened = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":id,"parentBranchId":"main","at":cut,"prompt":"child"}),
        )
        .await;
    assert_ok(&opened);
    let child = opened["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    sessions
        .idle(&json!({"sessionId":id,"branchId":"main"}))
        .await;
    for (submission, text) in [("test:one", "one"), ("test:two", "two")] {
        sessions
            .write_published(json!({"sessionId":id,"branchId":child,"mode":"queue",
                    "submissionId":submission,"rawBlocks":[],
                    "content":[{"type":"text","text":text}]}))
            .await;
        sessions
            .idle(&json!({"sessionId":id,"branchId":child}))
            .await;
    }
    assert_ok(
        &client
            .rpc(
                "session.branch_set_default",
                json!({"sessionId":id,"branchId":child}),
            )
            .await,
    );
    let heads = stored_heads(&store, &id);
    assert!(
        heads[&child] > heads["main"],
        "the line has the longer head: {heads:?}"
    );
    let loaded = catalog_sequence(&mut client, &id).await;
    assert_eq!(
        loaded, heads["main"],
        "the loaded row reports the root's sequence"
    );
    unloaded(session).await;
    loads.released(&id).await;
    let cold = catalog_sequence(&mut client, &id).await;
    assert_eq!(
        cold, heads["main"],
        "the cold row reports the root's sequence"
    );
    assert_eq!(cold, loaded, "loading or unloading changed no sequence");
    assert_eq!(
        loads.of(&id),
        (1, false),
        "the catalog read restored nothing"
    );
    server.shutdown();
    server.join().await.unwrap();
}

async fn serve_with_project(store: &Store, grace: Duration) -> Served {
    use dim_agent_aimux::{AimuxModels, config::ModelConfigFile};
    let models = Arc::new(
        AimuxModels::from_config(
            serde_json::from_value::<ModelConfigFile>(json!({
                "defaultModel":{"providerId":"local","modelId":"alpha"},
                "providers":[{"id":"local","kind":"openai-compatible","baseUrl":"http://127.0.0.1:9/v1",
                    "models":[{"id":"alpha","contextWindow":128000,"maxOutputTokens":4096,"config":{"maxTokens":64}}]}]
            }))
            .unwrap(),
        )
        .unwrap(),
    );
    serve_with(Setup {
        target_home: Some(store.0.clone()),
        models: Some(models),
        grace: Some(grace),
        ..Default::default()
    })
    .await
}

fn project_root(
    settings: &dim_app_server::settings::Settings,
    cwd: &std::path::Path,
) -> Option<usize> {
    settings
        .authorized_projects()
        .into_iter()
        .find(|authorized| std::path::Path::new(&authorized.cwd) == cwd)
        .map(|authorized| authorized.root)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unloaded_session_releases_its_project_root() {
    let store = Store::new();
    let Served {
        server, mut client, ..
    } = serve_with_project(&store, GRACE).await;
    let files = server.service::<FileStorage>().unwrap();
    let settings = server.service::<Settings>().unwrap();
    let project = store.0.canonicalize().unwrap().join("project");
    std::fs::create_dir(&project).unwrap();
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": project.clone(), "tools": ["confirm"], "permissionPolicy": host_policy()}),
        )
        .await;
    assert_ok(&created);
    let root = project_root(&settings, &project).expect("the creation authorized the project");
    assert!(
        testing::root_held(&files, root),
        "the Session holds the project's directory"
    );
    let released = testing::root_releases(&files, root);
    eventually("the Session unloaded", || {
        testing::root_releases(&files, root) > released
    })
    .await;
    assert_eq!(
        project_root(&settings, &project),
        Some(root),
        "the unload kept the authorization"
    );
    let cancel = CancellationToken::new();
    assert_eq!(
        settings
            .authorize_project(
                dim_app_server::settings::AuthorizeProject {
                    cwd: project.to_string_lossy().into_owned(),
                },
                dim_agent_capabilities::host::cancelled_on(&cancel),
            )
            .await
            .unwrap(),
        root
    );
    assert!(
        testing::root_held(&files, root),
        "the next registration opened the directory again"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_closed_session_releases_its_project_root() {
    let store = Store::new();
    let Served {
        server, mut client, ..
    } = serve_with_project(&store, Duration::from_secs(30)).await;
    let files = server.service::<FileStorage>().unwrap();
    let settings = server.service::<Settings>().unwrap();
    let project = store.0.canonicalize().unwrap().join("project");
    std::fs::create_dir(&project).unwrap();
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": project.clone(), "tools": ["confirm"], "permissionPolicy": host_policy()}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let root = project_root(&settings, &project).expect("the creation authorized the project");
    assert!(testing::root_held(&files, root));
    let released = testing::root_releases(&files, root);
    assert_ok(&client.rpc("session.close", json!({"sessionId": id})).await);
    assert!(
        testing::root_releases(&files, root) == released + 1,
        "the close released the project's descriptor"
    );
    assert_eq!(
        project_root(&settings, &project),
        Some(root),
        "the close kept the authorization"
    );
    let cancel = CancellationToken::new();
    assert_eq!(
        settings
            .authorize_project(
                dim_app_server::settings::AuthorizeProject {
                    cwd: project.to_string_lossy().into_owned(),
                },
                dim_agent_capabilities::host::cancelled_on(&cancel),
            )
            .await
            .unwrap(),
        root
    );
    assert!(testing::root_held(&files, root));
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_runtime_close_releases_the_project_root_a_load_registers() {
    let store = Store::new();
    let project = store.0.canonicalize().unwrap().join("project");
    std::fs::create_dir(&project).unwrap();
    let id = {
        let Served {
            server, mut client, ..
        } = serve_with_project(&store, Duration::from_secs(30)).await;
        let created = client
            .rpc(
                "session.create",
                json!({"cwd": project.clone(), "tools": ["confirm"], "permissionPolicy": host_policy()}),
            )
            .await;
        assert_ok(&created);
        let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
        server.shutdown();
        server.join().await.unwrap();
        id
    };
    let Served {
        server,
        agent,
        mut client,
        ..
    } = serve_with_project(&store, Duration::from_secs(30)).await;
    let files = server.service::<FileStorage>().unwrap();
    let settings = server.service::<Settings>().unwrap();
    assert_ok(&client.rpc("session.attach", json!({"sessionId": id})).await);
    let session = agent.get_session(&id).expect("the use loaded the Session");
    let root = project_root(&settings, &project).expect("the load authorized the project");
    assert!(
        testing::root_held(&files, root),
        "the loaded Session holds the project's directory"
    );
    let released = testing::root_releases(&files, root);
    session.close().await.unwrap();
    eventually("the runtime close released the project root", || {
        testing::root_releases(&files, root) > released
    })
    .await;
    assert_eq!(
        project_root(&settings, &project),
        Some(root),
        "the runtime close kept the authorization"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deleted_session_releases_its_project_root() {
    let store = Store::new();
    let Served {
        server, mut client, ..
    } = serve_with_project(&store, Duration::from_secs(30)).await;
    let files = server.service::<FileStorage>().unwrap();
    let settings = server.service::<Settings>().unwrap();
    let project = store.0.canonicalize().unwrap().join("project");
    std::fs::create_dir(&project).unwrap();
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": project.clone(), "tools": ["confirm"], "permissionPolicy": host_policy()}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let root = project_root(&settings, &project).expect("the creation authorized the project");
    assert!(testing::root_held(&files, root));
    let released = testing::root_releases(&files, root);
    assert_ok(&client.rpc("session.delete", json!({"sessionId": id})).await);
    assert!(
        testing::root_releases(&files, root) == released + 1,
        "the delete released the project's descriptor"
    );
    assert_eq!(
        project_root(&settings, &project),
        Some(root),
        "the delete kept the authorization"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_close_releases_its_sessions_project_roots() {
    let store = Store::new();
    let Served {
        server, mut client, ..
    } = serve_with_project(&store, Duration::from_secs(30)).await;
    let files = server.service::<FileStorage>().unwrap();
    let settings = server.service::<Settings>().unwrap();
    let project = store.0.canonicalize().unwrap().join("project");
    std::fs::create_dir(&project).unwrap();
    let agent = client.rpc("agent.create", json!({})).await;
    assert_ok(&agent);
    let agent_id = agent["result"]["agentId"].as_str().unwrap().to_owned();
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": project.clone(),
                "tools": ["confirm"],
                "permissionPolicy": host_policy(),
                "agentId": agent_id,
            }),
        )
        .await;
    assert_ok(&created);
    let root = project_root(&settings, &project).expect("the creation authorized the project");
    assert!(testing::root_held(&files, root));
    let released = testing::root_releases(&files, root);
    assert_ok(
        &client
            .rpc("agent.close", json!({"agentId": agent_id}))
            .await,
    );
    assert!(
        testing::root_releases(&files, root) == released + 1,
        "the Agent close released its Session's project"
    );
    assert_eq!(
        project_root(&settings, &project),
        Some(root),
        "the Agent close kept the authorization"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_of_two_sessions_in_a_project_keeps_its_root_in_use() {
    let store = Store::new();
    let Served {
        server, mut client, ..
    } = serve_with_project(&store, Duration::from_secs(30)).await;
    let files = server.service::<FileStorage>().unwrap();
    let settings = server.service::<Settings>().unwrap();
    let project = store.0.canonicalize().unwrap().join("project");
    std::fs::create_dir(&project).unwrap();
    let mut sessions = Vec::new();
    for _ in 0..2 {
        let created = client
            .rpc(
                "session.create",
                json!({"cwd": project.clone(), "tools": ["confirm"], "permissionPolicy": host_policy()}),
            )
            .await;
        assert_ok(&created);
        sessions.push(created["result"]["sessionId"].as_str().unwrap().to_owned());
    }
    let root = project_root(&settings, &project).expect("the creations authorized the project");
    assert!(testing::root_held(&files, root));
    let cancel = CancellationToken::new();
    let scope = SettingsScope::Project(root);
    let missing = read_mcp_settings(&settings, scope, &cancel).await;
    assert_eq!(missing.revision, "missing");
    assert_ok(
        &client
            .rpc("session.close", json!({"sessionId": sessions[0]}))
            .await,
    );
    assert!(
        testing::root_held(&files, root),
        "the other Session still uses the project"
    );
    let written = replace_mcp_settings(
        &settings,
        scope,
        &missing.revision,
        McpSettings::from_value(json!({"mcpServers": {}})).unwrap(),
        &cancel,
    )
    .await;
    let read = read_mcp_settings(&settings, scope, &cancel).await;
    assert!(
        read.document == written.document,
        "the second Session read back the document it wrote"
    );
    assert_ne!(read.revision, "missing");
    let released = testing::root_releases(&files, root);
    assert_ok(
        &client
            .rpc("session.close", json!({"sessionId": sessions[1]}))
            .await,
    );
    assert!(
        testing::root_releases(&files, root) == released + 1,
        "the last close released the project's descriptor"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replaced_project_directory_is_served_after_a_session_is_created() {
    let store = Store::new();
    let Served {
        server, mut client, ..
    } = serve_with_project(&store, Duration::from_secs(30)).await;
    let files = server.service::<FileStorage>().unwrap();
    let settings = server.service::<Settings>().unwrap();
    let project = store.0.canonicalize().unwrap().join("project");
    std::fs::create_dir(&project).unwrap();
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": project.clone(), "tools": ["confirm"], "permissionPolicy": host_policy()}),
        )
        .await;
    assert_ok(&created);
    let root = project_root(&settings, &project).expect("the creation authorized the project");
    assert!(testing::root_held(&files, root));
    let cancel = CancellationToken::new();
    let scope = SettingsScope::Project(root);
    let missing = read_mcp_settings(&settings, scope, &cancel).await;
    replace_mcp_settings(
        &settings,
        scope,
        &missing.revision,
        McpSettings::from_value(json!({"mcpServers": {}})).unwrap(),
        &cancel,
    )
    .await;
    assert_ne!(
        read_mcp_settings(&settings, scope, &cancel).await.revision,
        "missing",
        "the first directory holds the written document"
    );

    std::fs::remove_dir_all(&project).unwrap();
    std::fs::create_dir(&project).unwrap();
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": project, "tools": ["confirm"], "permissionPolicy": host_policy()}),
        )
        .await;
    assert_ok(&created);
    assert_eq!(
        project_root(&settings, &project),
        Some(root),
        "the registration kept the authorization and its index"
    );
    let replaced = read_mcp_settings(&settings, scope, &cancel).await;
    assert_eq!(
        replaced.revision, "missing",
        "the root serves the replacement directory, which holds no document"
    );
    replace_mcp_settings(
        &settings,
        scope,
        &replaced.revision,
        McpSettings::from_value(json!({"mcpServers": {}})).unwrap(),
        &cancel,
    )
    .await;
    assert_ne!(
        read_mcp_settings(&settings, scope, &cancel).await.revision,
        "missing",
        "the replacement directory holds the document written through the root"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_unload_preserves_session_tmpdir_until_explicit_close_or_delete() {
    use dim_agent_aimux::{AimuxModels, config::ModelConfigFile};
    use dim_agent_capabilities::{
        defaults,
        host::{ToolExecutionContext, cancelled_on},
        host_platform::{HostPlatform, SandboxBackend},
        model_provider::ModelProviderPlugin,
        timeline_tree::BranchToolConfig,
        tool_registry::{RunCall, ToolRegistry},
        workspace_tools::WorkspaceToolsConfig,
    };
    use dim_agent_types::{ToolCall, ToolContent};

    let store = Store::new();
    let loads = Loads::default();
    let models = Arc::new(
        AimuxModels::from_config(
            serde_json::from_value::<ModelConfigFile>(json!({
                "defaultModel":{"providerId":"local","modelId":"alpha"},
                "providers":[{"id":"local","kind":"openai-compatible","baseUrl":"http://127.0.0.1:9/v1",
                    "models":[{"id":"alpha","contextWindow":128000,"maxOutputTokens":4096,"config":{"maxTokens":64}}]}]
            }))
            .unwrap(),
        )
        .unwrap(),
    );
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_local_execution(
        &mut builder,
        ModelProviderPlugin::new,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: store.0.join("outputs"),
        },
        BranchToolConfig::default(),
    );
    dim_app_server::permissions::rules::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    loads.install(&mut builder);
    let server = serve(
        builder,
        ServerConfig {
            target_home: Some(store.0.clone()),
            model_catalog: Some(models),
            unix_path: Some(store.0.join("daemon.sock")),
            idle_unload_after: GRACE,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let agent = server.agent().unwrap();
    let mut client = Client::new_version(&server, false, 3).await;
    let platform = server.service::<HostPlatform>().unwrap();
    if !matches!(platform.sandbox_backend(), SandboxBackend::Available) {
        server.shutdown();
        server.join().await.unwrap();
        return;
    }

    let project = store.0.canonicalize().unwrap().join("project");
    std::fs::create_dir(&project).unwrap();
    let policy = json!({"preset": "workspace-write", "allowedTools": ["exec"]});

    let run_exec = |session: &dim_agent_runtime::Session, command: &str, call_id: &str| {
        let root = server.root().clone();
        let registry = session.session_service::<ToolRegistry>().unwrap();
        let declarations = registry.declarations();
        let adoption = registry
            .adopt(&root, declarations.tools, declarations.sources)
            .unwrap()
            .adoption;
        let command = command.to_owned();
        let call_id = call_id.to_owned();
        async move {
            let result = registry
                .run(
                    RunCall {
                        adoption,
                        call: ToolCall {
                            id: call_id,
                            name: "exec".into(),
                            input: json!({ "command": command }).as_object().unwrap().clone(),
                        },
                        caller: ToolExecutionContext {
                            branch_id: "main".into(),
                            turn_id: "turn-1".into(),
                            request_id: "req-1".into(),
                            env_cwd: None,
                        },
                    },
                    cancelled_on(&CancellationToken::new()),
                )
                .await
                .unwrap();
            match result.content {
                ToolContent::Text(text) => text,
                ToolContent::Blocks(blocks) => blocks
                    .iter()
                    .filter_map(dim_agent_types::ToolContentBlock::text)
                    .collect::<Vec<_>>()
                    .join("\n"),
            }
        }
    };

    let resolve_host_dir = |sandbox_tmpdir: &str, marker: &str| -> std::path::PathBuf {
        #[cfg(target_os = "macos")]
        {
            let _ = marker;
            std::path::PathBuf::from(sandbox_tmpdir)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let session_dir = std::path::Path::new(sandbox_tmpdir)
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .strip_prefix("dim-s-")
                .unwrap();
            let base = std::fs::canonicalize(std::env::temp_dir()).unwrap();
            std::fs::read_dir(&base)
                .unwrap()
                .flatten()
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_str()
                        .is_some_and(|name| name.starts_with("dim-s-"))
                })
                .filter_map(|root| std::fs::read_dir(root.path()).ok())
                .flatten()
                .flatten()
                .map(|instance| instance.path().join(session_dir))
                .find(|candidate| candidate.join(marker).is_file())
                .unwrap_or_else(|| {
                    panic!("could not locate host session temp dir for {sandbox_tmpdir}")
                })
        }
    };

    let created_a = client
        .rpc(
            "session.create",
            json!({"cwd": project.clone(), "tools": ["exec"], "permissionPolicy": policy}),
        )
        .await;
    assert_ok(&created_a);
    let sid_a = created_a["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId": sid_a}))
            .await,
    );
    let out_a1 = {
        let session_a = agent.get_session(&sid_a).unwrap();
        run_exec(
            &session_a,
            "printf 'keep-across-unload' > \"$TMPDIR/state.txt\" && printf 'TMPDIR=%s\\n' \"$TMPDIR\"",
            "call-a1",
        )
        .await
    };
    let tmpdir_a = out_a1
        .lines()
        .find_map(|line| line.strip_prefix("TMPDIR="))
        .unwrap_or_else(|| panic!("missing TMPDIR= in {out_a1}"))
        .trim()
        .to_owned();
    let host_dir_a = resolve_host_dir(&tmpdir_a, "state.txt");
    assert_eq!(
        std::fs::read_to_string(host_dir_a.join("state.txt")).unwrap(),
        "keep-across-unload"
    );
    assert_eq!(loads.of(&sid_a), (1, false));

    assert_ok(
        &client
            .rpc("session.detach", json!({"sessionId": sid_a}))
            .await,
    );
    loads.released(&sid_a).await;
    assert!(
        host_dir_a.is_dir(),
        "idle unload must preserve Session TMPDIR on disk"
    );
    assert_eq!(
        std::fs::read_to_string(host_dir_a.join("state.txt")).unwrap(),
        "keep-across-unload"
    );

    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId": sid_a}))
            .await,
    );
    assert_eq!(loads.of(&sid_a), (2, true));
    let out_a2 = {
        let restored_a = agent.get_session(&sid_a).unwrap();
        run_exec(
            &restored_a,
            "printf 'TMPDIR=%s\\nVAL=%s\\n' \"$TMPDIR\" \"$(cat \"$TMPDIR/state.txt\")\"",
            "call-a2",
        )
        .await
    };
    assert!(
        out_a2.contains(&format!("TMPDIR={tmpdir_a}")),
        "restored Session must reuse the same TMPDIR: {out_a2}"
    );
    assert!(
        out_a2.contains("VAL=keep-across-unload"),
        "restored Session must read file written before idle unload: {out_a2}"
    );

    assert_ok(
        &client
            .rpc("session.detach", json!({"sessionId": sid_a}))
            .await,
    );
    loads.released(&sid_a).await;
    assert!(
        host_dir_a.is_dir(),
        "second idle unload must still preserve Session TMPDIR"
    );
    assert_ok(
        &client
            .rpc("session.close", json!({"sessionId": sid_a}))
            .await,
    );
    assert!(
        !host_dir_a.exists(),
        "closing an unloaded Session must remove its TMPDIR"
    );

    let created_b = client
        .rpc(
            "session.create",
            json!({"cwd": project.clone(), "tools": ["exec"], "permissionPolicy": policy}),
        )
        .await;
    assert_ok(&created_b);
    let sid_b = created_b["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId": sid_b}))
            .await,
    );
    let out_b = {
        let session_b = agent.get_session(&sid_b).unwrap();
        run_exec(
            &session_b,
            "printf 'delete-unloaded' > \"$TMPDIR/del.txt\" && printf 'TMPDIR=%s\\n' \"$TMPDIR\"",
            "call-b1",
        )
        .await
    };
    let tmpdir_b = out_b
        .lines()
        .find_map(|line| line.strip_prefix("TMPDIR="))
        .unwrap_or_else(|| panic!("missing TMPDIR= in {out_b}"))
        .trim()
        .to_owned();
    let host_dir_b = resolve_host_dir(&tmpdir_b, "del.txt");
    assert_ok(
        &client
            .rpc("session.detach", json!({"sessionId": sid_b}))
            .await,
    );
    loads.released(&sid_b).await;
    assert!(
        host_dir_b.is_dir(),
        "idle unload must preserve Session B TMPDIR before delete"
    );
    assert_ok(
        &client
            .rpc("session.delete", json!({"sessionId": sid_b}))
            .await,
    );
    assert!(
        !host_dir_b.exists(),
        "deleting an unloaded Session must remove its TMPDIR"
    );

    let created_c = client
        .rpc(
            "session.create",
            json!({"cwd": project, "tools": ["exec"], "permissionPolicy": policy}),
        )
        .await;
    assert_ok(&created_c);
    let sid_c = created_c["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ok(
        &client
            .rpc("session.attach", json!({"sessionId": sid_c}))
            .await,
    );
    let out_c = {
        let session_c = agent.get_session(&sid_c).unwrap();
        run_exec(
            &session_c,
            "printf 'close-loaded' > \"$TMPDIR/loaded.txt\" && printf 'TMPDIR=%s\\n' \"$TMPDIR\"",
            "call-c1",
        )
        .await
    };
    let tmpdir_c = out_c
        .lines()
        .find_map(|line| line.strip_prefix("TMPDIR="))
        .unwrap_or_else(|| panic!("missing TMPDIR= in {out_c}"))
        .trim()
        .to_owned();
    let host_dir_c = resolve_host_dir(&tmpdir_c, "loaded.txt");
    assert!(host_dir_c.is_dir());
    assert_ok(
        &client
            .rpc("session.close", json!({"sessionId": sid_c}))
            .await,
    );
    assert!(
        !host_dir_c.exists(),
        "explicit close on a loaded Session must remove its TMPDIR"
    );

    server.shutdown();
    server.join().await.unwrap();
}
