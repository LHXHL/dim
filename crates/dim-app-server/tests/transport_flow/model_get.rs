use super::*;
use dim_agent_capabilities::prompt::state::PromptSnapshot;
use dim_agent_capabilities::timeline_tree::SessionTreeExt;
use dim_agent_runtime::SessionLines;
use dim_agent_runtime::{BranchLifecycle, Dispatcher, Timeline};
use dim_agent_types::{
    ContextConfiguredData, EventKind, ModelConfiguration, PromptChange, PromptChangeReason,
    PromptChangedData, PromptDelivery, PromptEntry, PromptScope,
};
use rutis::Ctx;
use rutis::host::{BoxFuture, DynPlugin, Effect, Key, TypeKey};
use std::num::NonZeroU64;

fn create() -> Value {
    json!({
        "cwd": std::env::temp_dir(),
        "tools": ["branch"],
        "permissionPolicy": {"allowedTools": ["branch"]}
    })
}

fn configured(model: &str) -> ContextConfiguredData {
    ContextConfiguredData {
        timeline: "main".into(),
        revision: model.into(),
        previous: None,
        prompt: None,
        settings: Box::new(ModelConfiguration {
            provider_id: "mock".into(),
            model_id: model.into(),
            capability_snapshot: None,
            tools: None,
            tool_sources: vec![],
            config: None,
            metadata: None,
        }),
        system: None,
        system_source: None,
    }
}

async fn head(client: &mut Client, session: &str, branch: &str) -> u64 {
    let page = client
        .rpc(
            "session.history",
            json!({"sessionId":session,"branchId":branch,"after":0,"limit":256}),
        )
        .await;
    assert_ok(&page);
    page["result"]["through"].as_u64().unwrap()
}

async fn open_line(client: &mut Client, session: &str, parent: &str, prompt: &str) -> String {
    let at = head(client, session, parent).await;
    let created = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":session,"parentBranchId":parent,"at":at,"prompt":prompt}),
        )
        .await;
    assert_ok(&created);
    created["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn directory(client: &mut Client, session: &str) -> Vec<Value> {
    let reply = client
        .rpc("session.branches", json!({"sessionId":session}))
        .await;
    assert_ok(&reply);
    reply["result"]["branches"].as_array().unwrap().clone()
}

fn row<'a>(rows: &'a [Value], id: &str) -> &'a Value {
    rows.iter()
        .find(|row| row["branchId"] == id)
        .unwrap_or_else(|| panic!("{id} is missing: {rows:?}"))
}

async fn adopt(session: &dim_agent_runtime::Session, branch: &str, model: &str) {
    session
        .line(branch)
        .and_then(|owner| owner.service::<dim_agent_capabilities::prompt::Prompt>())
        .unwrap()
        .configure(dim_agent_capabilities::prompt::PromptConfigure {
            model: Some(dim_agent_types::ModelSelection {
                provider_id: "mock".into(),
                model_id: model.into(),
                capability_snapshot: None,
                config: None,
                metadata: None,
            }),
            ..Default::default()
        })
        .await
        .unwrap();
}

async fn read(client: &mut Client, session: &str, branch: &str, through: Option<u64>) -> Value {
    let mut params = json!({"sessionId":session,"branchId":branch});
    if let Some(through) = through {
        params["through"] = json!(through);
    }
    client.rpc("session.model.get", params).await
}

fn model_of(reply: &Value) -> &str {
    assert_ok(reply);
    reply["result"]["configuration"]["model"]["modelId"]
        .as_str()
        .unwrap_or_else(|| panic!("a configuration: {reply}"))
}

fn through_of(reply: &Value) -> u64 {
    assert_ok(reply);
    reply["result"]["through"].as_u64().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_line_answers_its_own_configuration_and_its_own_cutoff() {
    let (server, agent) = launch_with_agent(Arc::new(MockTools), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert!(
        client
            .features
            .as_array()
            .unwrap()
            .contains(&json!("session.model.get")),
        "the feature is advertised: {:?}",
        client.features
    );
    let created = client.rpc("session.create", create()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    for turn in 0..4 {
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({"sessionId":id,"branchId":"main","text":format!("turn {turn}")}),
                )
                .await,
        );
        assert_ok(
            &client
                .rpc("session.idle", json!({"sessionId":id,"branchId":"main"}))
                .await,
        );
    }
    adopt(&session, "main", "alpha").await;

    let root = read(&mut client, &id, "main", None).await;
    assert_eq!(model_of(&root), "alpha");
    assert_eq!(root["result"]["branchId"], "main");
    let root_through = through_of(&root);

    let child = open_line(&mut client, &id, "main", "worker work").await;
    session.idle(&child).await.unwrap();
    adopt(&session, &child, "beta").await;
    let rows = directory(&mut client, &id).await;
    let cut = row(&rows, &child)["branchPoint"].as_u64().unwrap();

    let line = read(&mut client, &id, &child, None).await;
    assert_eq!(model_of(&line), "beta");
    assert_eq!(line["result"]["branchId"], child);
    let line_through = through_of(&line);
    assert!(
        line_through < cut,
        "the line's cutoff {line_through} stays below the parent's cut {cut}"
    );
    assert!(
        line_through < root_through,
        "the line's cutoff {line_through} is not the root's {root_through}"
    );

    let root = read(&mut client, &id, "main", None).await;
    assert_eq!(model_of(&root), "alpha");
    assert!(
        through_of(&root) >= root_through,
        "the root's head only moves forward"
    );

    adopt(&session, &child, "gamma").await;
    let changed = read(&mut client, &id, &child, None).await;
    assert_eq!(model_of(&changed), "gamma");
    assert!(
        through_of(&changed) > line_through,
        "the later adoption is above the earlier cutoff"
    );

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ended_line_reads_at_its_fixed_head_and_an_unknown_line_is_an_error() {
    let (server, agent) = launch_with_agent(Arc::new(MockTools), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    adopt(&session, "main", "alpha").await;
    let child = open_line(&mut client, &id, "main", "worker work").await;
    session.idle(&child).await.unwrap();
    adopt(&session, &child, "beta").await;

    assert_ok(
        &client
            .rpc(
                "session.branch_end",
                json!({"sessionId":id,"branchId":child}),
            )
            .await,
    );
    let rows = directory(&mut client, &id).await;
    let ended = row(&rows, &child);
    assert_eq!(ended["state"], "ended", "{rows:?}");
    let fixed = ended["head"].as_u64().unwrap();

    let line = read(&mut client, &id, &child, None).await;
    assert_eq!(model_of(&line), "beta");
    assert_eq!(through_of(&line), fixed);

    let earlier = read(&mut client, &id, &child, Some(1)).await;
    assert_eq!(model_of(&earlier), "alpha");
    assert_eq!(through_of(&earlier), 1);

    let after = directory(&mut client, &id).await;
    assert_eq!(
        row(&after, &child)["state"],
        "ended",
        "the read reopens nothing"
    );
    assert_eq!(row(&after, &child)["head"].as_u64().unwrap(), fixed);

    for through in [None, Some(1)] {
        let unknown = read(&mut client, &id, "no-such-line", through).await;
        assert_eq!(
            unknown["error"]["data"]["appError"], "session_invalid_input",
            "{unknown}"
        );
        assert!(
            unknown["error"]["message"]
                .as_str()
                .unwrap()
                .contains("unknown branch"),
            "{unknown}"
        );
    }

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

struct TimelineProbePart {
    timeline: Key<Timeline>,
    identity: Key<BranchLifecycle>,
    probe: Arc<std::sync::Mutex<std::collections::BTreeMap<String, Arc<Timeline>>>>,
}
impl DynPlugin for TimelineProbePart {
    fn name(&self) -> &str {
        "TimelineProbe"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.timeline.erase(), self.identity.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let timeline = ctx.require_at(&self.timeline)?;
            let branch = ctx.require_at(&self.identity)?.identity().branch_id;
            self.probe.lock().unwrap().insert(branch, timeline);
            Ok(Effect::Done)
        })
    }
}

fn timeline_probe(
    probe: Arc<std::sync::Mutex<std::collections::BTreeMap<String, Arc<Timeline>>>>,
) -> impl FnOnce(&mut AgentBuilder) + Send + Sync + 'static {
    move |builder| {
        builder.require_feature(Feature::new("TimelineProbe").branch(
            "TimelineProbe",
            move |names| {
                Ok(Box::new(TimelineProbePart {
                    timeline: names.key()?,
                    identity: names.key()?,
                    probe: probe.clone(),
                }))
            },
        ));
    }
}

async fn launch_with_sqlite(
    probe: Arc<std::sync::Mutex<std::collections::BTreeMap<String, Arc<Timeline>>>>,
    extra: impl FnOnce(&mut AgentBuilder),
) -> (RunningServer, std::path::PathBuf) {
    use std::os::unix::fs::DirBuilderExt;
    let directory = std::path::PathBuf::from("/tmp")
        .join(format!("dim-model-get-sqlite-{}", uuid::Uuid::new_v4()));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)
        .unwrap();
    let mut builder = AgentBuilder::new(AgentConfig::default());
    builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(Arc::new(
        dim_agent_runtime::MemoryTimelineStore::default(),
    )));
    defaults::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    dim_agent_capabilities::defaults::tool_host(&mut builder, Arc::new(MockTools));
    timeline_probe(probe)(&mut builder);
    extra(&mut builder);
    let server = serve(
        builder,
        ServerConfig {
            database_path: Some(directory.join("dimcode.sqlite")),
            unix_path: Some(directory.join("server.sock")),
            websocket_address: None,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    (server, directory)
}

fn pending_prompt_change(timeline: &Timeline, branch: &str) -> Arc<dim_agent_types::AgentEvent> {
    timeline
        .append(
            EventKind::PromptChanged(PromptChangedData {
                timeline: branch.into(),
                revision: "pending".into(),
                previous: None,
                reason: PromptChangeReason::Refresh,
                changes: vec![PromptChange::Set {
                    entry: PromptEntry {
                        source: "pending".into(),
                        version: "p1".into(),
                        body: "pending state".into(),
                        scope: PromptScope::Branch {
                            timeline: branch.into(),
                        },
                        delivery: PromptDelivery::Context,
                        order: 0,
                    },
                }],
                inputs: Vec::new(),
            })
            .into(),
        )
        .unwrap()
}

struct DispatchGate {
    armed: AtomicBool,
    arrived: tokio::sync::mpsc::UnboundedSender<()>,
    release: tokio::sync::watch::Receiver<bool>,
}

pub(super) struct HeldDispatch {
    gate: Arc<DispatchGate>,
    arrived: tokio::sync::mpsc::UnboundedReceiver<()>,
    released: tokio::sync::watch::Sender<bool>,
}
impl HeldDispatch {
    pub(super) fn install(&self, builder: &mut AgentBuilder) {
        hold_dispatch(self.gate.clone())(builder);
    }
    pub(super) async fn pause(&mut self, timeline: &Timeline, branch: &str) {
        self.arm();
        pending_prompt_change(timeline, branch);
        self.arrived().await;
    }
    pub(super) fn new() -> Self {
        let (arrived, arrivals) = tokio::sync::mpsc::unbounded_channel();
        let (released, release) = tokio::sync::watch::channel(false);
        Self {
            gate: Arc::new(DispatchGate {
                armed: AtomicBool::new(false),
                arrived,
                release,
            }),
            arrived: arrivals,
            released,
        }
    }
    fn arm(&self) {
        self.gate.armed.store(true, Ordering::SeqCst);
    }
    async fn arrived(&mut self) {
        let _ = self.arrived.recv().await;
    }
    pub(super) fn release(&self) {
        self.released.send_replace(true);
    }
}

struct HoldDispatchPart {
    dispatcher: Key<Dispatcher>,
    gate: Arc<DispatchGate>,
}
impl DynPlugin for HoldDispatchPart {
    fn name(&self) -> &str {
        "HoldDispatch"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.dispatcher.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let dispatcher = ctx.require_at(&self.dispatcher)?;
            let gate = self.gate.clone();
            dispatcher.listen(
                ctx,
                "HoldDispatch".to_owned(),
                vec!["context/configured".to_owned(), "prompt/changed".to_owned()],
                Arc::new(move |_| {
                    let gate = gate.clone();
                    Box::pin(async move {
                        if gate.armed.swap(false, Ordering::SeqCst) {
                            let _ = gate.arrived.send(());
                            let mut release = gate.release.clone();
                            while !*release.borrow_and_update() {
                                if release.changed().await.is_err() {
                                    break;
                                }
                            }
                        }
                        Ok(())
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}

fn hold_dispatch(
    gate: Arc<DispatchGate>,
) -> impl FnOnce(&mut AgentBuilder) + Send + Sync + 'static {
    move |builder| {
        builder.require_feature(Feature::new("HoldDispatch").branch(
            "HoldDispatch",
            move |names| {
                Ok(Box::new(HoldDispatchPart {
                    dispatcher: names.key()?,
                    gate: gate.clone(),
                }))
            },
        ));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_read_answers_the_adoption_it_reports_as_its_cutoff() {
    let probe = Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::new()));
    let (server, agent) = launch_with(
        Arc::new(MockTools),
        ServerConfig::default(),
        timeline_probe(probe.clone()),
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    adopt(&session, "main", "alpha").await;

    let mut held = dim_agent_capabilities::prompt::testing::hold_read(&id, "main");
    let mut reading = Client::new_version(&server, false, 3).await;
    let reading_id = id.clone();
    let reading = tokio::spawn(async move {
        let reply = read(&mut reading, &reading_id, "main", None).await;
        (reading, reply)
    });
    held.arrived().await;
    let timeline = probe
        .lock()
        .unwrap()
        .get("main")
        .cloned()
        .expect("the root's Timeline");
    let adopted = timeline
        .append_batch(vec![
            EventKind::ContextConfigured(configured("beta")).into(),
        ])
        .unwrap();
    let cutoff = adopted.last().unwrap().sequence;
    let mut snapshot = session
        .line("main")
        .map(|owner| owner.on::<PromptSnapshot>())
        .unwrap()
        .unwrap();
    while snapshot
        .borrow()
        .configuration
        .as_ref()
        .is_none_or(|data| data.model_id != "beta")
    {
        snapshot.changed().await.unwrap();
    }
    held.release();

    let (_reading, reply) = reading.await.unwrap();
    assert_eq!(model_of(&reply), "beta");
    assert_eq!(
        through_of(&reply),
        cutoff,
        "the cutoff is the one the answer is read at"
    );
    let pinned = read(&mut client, &id, "main", Some(cutoff)).await;
    assert_eq!(model_of(&pinned), "beta");

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_read_waits_for_a_committed_adoption_the_dispatcher_has_not_reached() {
    let probe = Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::new()));
    let watched = probe.clone();
    let mut dispatch = HeldDispatch::new();
    let gate = dispatch.gate.clone();
    let (server, agent) = launch_with(
        Arc::new(MockTools),
        ServerConfig::default(),
        move |builder| {
            timeline_probe(watched.clone())(builder);
            hold_dispatch(gate.clone())(builder);
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    adopt(&session, "main", "alpha").await;

    let timeline = probe
        .lock()
        .unwrap()
        .get("main")
        .cloned()
        .expect("the root's Timeline");
    let mut held = dim_agent_capabilities::prompt::testing::hold_read(&id, "main");
    dispatch.arm();
    let committed = timeline
        .append_batch(vec![
            EventKind::ContextConfigured(configured("hot-1")).into(),
            EventKind::ContextConfigured(configured("hot-2")).into(),
        ])
        .unwrap();
    let cutoff = committed.last().unwrap().sequence;
    dispatch.arrived().await;

    let mut reading = Client::new_version(&server, false, 3).await;
    let reading_id = id.clone();
    let mut reading = tokio::spawn(async move {
        let reply = read(&mut reading, &reading_id, "main", None).await;
        (reading, reply)
    });
    held.arrived().await;
    held.release();
    let reply = tokio::select! {
        biased;
        replied = &mut reading => replied.unwrap().1,
        _ = held.waiting() => {
            dispatch.release();
            reading.await.unwrap().1
        }
    };
    dispatch.release();

    assert_eq!(
        model_of(&reply),
        "hot-2",
        "the committed adoption is read even though the Dispatcher has not reached it"
    );
    let through = through_of(&reply);
    assert!(
        through >= cutoff,
        "the committed adoption is inside the reported cutoff: {through} >= {cutoff}"
    );
    let pinned = read(&mut client, &id, "main", Some(cutoff)).await;
    assert_eq!(model_of(&pinned), "hot-2");
    let pinned = read(&mut client, &id, "main", Some(through)).await;
    assert_eq!(
        model_of(&pinned),
        "hot-2",
        "reading at the reported cutoff answers the reported configuration"
    );

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_closing_line_answers_its_adopted_configuration() {
    let (server, agent) = launch_with_agent(Arc::new(MockTools), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    adopt(&session, "main", "alpha").await;
    let child = open_line(&mut client, &id, "main", "worker work").await;
    session.idle(&child).await.unwrap();
    adopt(&session, &child, "beta").await;

    let mut held = dim_agent_capabilities::timeline_tree::testing::hold_end_record(&id, &child);
    let mut ending = Client::new_version(&server, false, 3).await;
    let ending_id = id.clone();
    let ending_child = child.clone();
    let ending = tokio::spawn(async move {
        let reply = ending
            .rpc(
                "session.branch_end",
                json!({"sessionId":ending_id,"branchId":ending_child}),
            )
            .await;
        (ending, reply)
    });
    held.arrived().await;

    let line = read(&mut client, &id, &child, None).await;
    assert_eq!(model_of(&line), "beta");
    let through = through_of(&line);
    let pinned = read(&mut client, &id, &child, Some(through)).await;
    assert_eq!(model_of(&pinned), "beta");
    assert_eq!(through_of(&pinned), through);

    held.release();
    let (_ending, ended) = ending.await.unwrap();
    assert_ok(&ended);
    let after = read(&mut client, &id, &child, None).await;
    assert_eq!(model_of(&after), "beta");

    drop(client);
    drop(agent);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_closing_line_answers_at_its_published_cutoff() {
    use std::os::unix::fs::DirBuilderExt;
    let directory = std::path::PathBuf::from("/tmp")
        .join(format!("dim-model-get-published-{}", uuid::Uuid::new_v4()));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)
        .unwrap();
    let mut builder = AgentBuilder::new(AgentConfig::default());
    builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(Arc::new(
        dim_agent_runtime::MemoryTimelineStore::default(),
    )));
    defaults::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    dim_agent_capabilities::defaults::tool_host(&mut builder, Arc::new(MockTools));
    let server = serve(
        builder,
        ServerConfig {
            database_path: Some(directory.join("dimcode.sqlite")),
            unix_path: Some(directory.join("server.sock")),
            websocket_address: None,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = server.agent().unwrap().get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    adopt(&session, "main", "alpha").await;
    let child = open_line(&mut client, &id, "main", "worker work").await;
    session.idle(&child).await.unwrap();
    adopt(&session, &child, "beta").await;

    let mut held =
        dim_app_server::storage::timeline_testing::hold_publication(&id, &child, "stop/interrupt");
    let mut ending = Client::new_version(&server, false, 3).await;
    let ending_id = id.clone();
    let ending_child = child.clone();
    let ending = tokio::spawn(async move {
        let reply = ending
            .rpc(
                "session.branch_end",
                json!({"sessionId":ending_id,"branchId":ending_child}),
            )
            .await;
        (ending, reply)
    });
    held.arrived().await;

    let line = read(&mut client, &id, &child, None).await;
    assert_eq!(model_of(&line), "beta");
    let through = through_of(&line);
    let pinned = read(&mut client, &id, &child, Some(through)).await;
    assert_eq!(model_of(&pinned), "beta");
    assert_eq!(through_of(&pinned), through);

    held.release();
    let (_ending, ended) = ending.await.unwrap();
    assert_ok(&ended);
    let after = read(&mut client, &id, &child, None).await;
    assert_eq!(model_of(&after), "beta");

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&directory);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_read_whose_line_starts_closing_before_it_advances_commits_nothing() {
    let probe = Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::new()));
    let mut dispatch = HeldDispatch::new();
    let gate = dispatch.gate.clone();
    let (server, directory) =
        launch_with_sqlite(probe.clone(), move |builder| hold_dispatch(gate)(builder)).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = server.agent().unwrap().get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    adopt(&session, "main", "alpha").await;
    let child = open_line(&mut client, &id, "main", "worker work").await;
    session.idle(&child).await.unwrap();
    adopt(&session, &child, "beta").await;
    let timeline = probe
        .lock()
        .unwrap()
        .get(&child)
        .cloned()
        .expect("the line's Timeline");

    dispatch.arm();
    pending_prompt_change(&timeline, &child);
    tokio::time::timeout(std::time::Duration::from_secs(10), dispatch.arrived())
        .await
        .expect("the Dispatcher stopped at the change");

    let mut held = dim_agent_capabilities::prompt::testing::hold_read_after_check(&id, &child);
    let mut reading = Client::new_version(&server, false, 3).await;
    let reading_id = id.clone();
    let reading_child = child.clone();
    let reading = tokio::spawn(async move {
        let reply = read(&mut reading, &reading_id, &reading_child, None).await;
        (reading, reply)
    });
    tokio::time::timeout(std::time::Duration::from_secs(10), held.arrived())
        .await
        .expect("the read stopped after its phase check");

    let mut held_interrupt =
        dim_app_server::storage::timeline_testing::hold_publication(&id, &child, "stop/interrupt");
    let closing_session = session.clone();
    let closing = tokio::spawn(async move { closing_session.close().await });
    tokio::time::timeout(std::time::Duration::from_secs(10), held_interrupt.arrived())
        .await
        .expect("the close committed its interrupt");
    let before = timeline.committed();

    held.release();
    let reply = tokio::time::timeout(std::time::Duration::from_secs(10), reading)
        .await
        .expect("the read answered its closing line")
        .unwrap()
        .1;
    assert_eq!(model_of(&reply), "beta");
    let through = through_of(&reply);
    let pinned = read(&mut client, &id, &child, Some(through)).await;
    assert_eq!(model_of(&pinned), "beta");
    assert_eq!(through_of(&pinned), through);
    assert_eq!(
        timeline.committed(),
        before,
        "the read committed nothing after its line started closing"
    );

    dispatch.release();
    held_interrupt.release();
    let closed = tokio::time::timeout(std::time::Duration::from_secs(10), closing)
        .await
        .expect("the session closed")
        .unwrap();
    assert!(closed.is_ok(), "{closed:?}");

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&directory);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closing_line_answers_without_waiting_for_its_recovery_checkpoint() {
    let probe = Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::new()));
    let (server, directory) = launch_with_sqlite(probe.clone(), |_| {}).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = server.agent().unwrap().get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    adopt(&session, "main", "alpha").await;
    let child = open_line(&mut client, &id, "main", "worker work").await;
    session.idle(&child).await.unwrap();
    adopt(&session, &child, "beta").await;
    let timeline = probe
        .lock()
        .unwrap()
        .get(&child)
        .cloned()
        .expect("the line's Timeline");

    let mut held_recovered = dim_app_server::storage::timeline_testing::hold_publication(
        &id,
        &child,
        "prompt-state/recovered",
    );
    let mut held_close = dim_agent_runtime::testing::hold_close(&id, &child);
    let ending_session = session.clone();
    let ending_child = child.clone();
    let ending = tokio::spawn(async move {
        ending_session
            .end_branch(
                &ending_child,
                dim_agent_types::BranchSource::Host {
                    operation_id: uuid::Uuid::new_v4().to_string(),
                },
            )
            .await
    });

    tokio::time::timeout(std::time::Duration::from_secs(10), held_close.arrived())
        .await
        .expect("the close stopped after the line's end was committed");
    pending_prompt_change(&timeline, &child);
    tokio::time::timeout(std::time::Duration::from_secs(10), held_recovered.arrived())
        .await
        .expect("the owner wrote its recovery checkpoint while the line was closing");

    let line = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        read(&mut client, &id, &child, None),
    )
    .await
    .expect("the closing read answered without waiting for the held checkpoint");
    assert_eq!(model_of(&line), "beta");
    let through = through_of(&line);
    let pinned = read(&mut client, &id, &child, Some(through)).await;
    assert_eq!(model_of(&pinned), "beta");
    assert_eq!(through_of(&pinned), through);

    held_recovered.release();
    held_close.release();
    let ended = tokio::time::timeout(std::time::Duration::from_secs(10), ending)
        .await
        .expect("the line ended")
        .unwrap();
    assert!(ended.is_ok(), "{ended:?}");
    let after = read(&mut client, &id, &child, None).await;
    assert_eq!(model_of(&after), "beta");

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&directory);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_live_read_ends_when_its_line_starts_closing() {
    let probe = Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::new()));
    let (server, directory) = launch_with_sqlite(probe.clone(), |_| {}).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = server.agent().unwrap().get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    adopt(&session, "main", "alpha").await;
    let child = open_line(&mut client, &id, "main", "worker work").await;
    session.idle(&child).await.unwrap();
    adopt(&session, &child, "beta").await;

    let timeline = probe
        .lock()
        .unwrap()
        .get(&child)
        .cloned()
        .expect("the line's Timeline");
    let mut held = dim_agent_capabilities::prompt::testing::hold_read(&id, &child);
    let mut reading = Client::new_version(&server, false, 3).await;
    let reading_id = id.clone();
    let reading_child = child.clone();
    let reading = tokio::spawn(async move {
        let reply = read(&mut reading, &reading_id, &reading_child, None).await;
        (reading, reply)
    });
    held.arrived().await;

    let mut held_recovered = dim_app_server::storage::timeline_testing::hold_publication(
        &id,
        &child,
        "prompt-state/recovered",
    );
    pending_prompt_change(&timeline, &child);
    held_recovered.arrived().await;

    held.release();
    held.publishing().await;

    let closing_session = session.clone();
    let mut closing = tokio::spawn(async move { closing_session.close().await });
    let (_reading, reply) = tokio::select! {
        replied = reading => replied.unwrap(),
        closed = &mut closing => {
            panic!("the session closed before the read answered: {closed:?}");
        }
        _ = tokio::time::sleep(std::time::Duration::from_secs(10)) => {
            panic!("the live read did not end when its line started closing");
        }
    };
    assert_eq!(model_of(&reply), "beta");
    let through = through_of(&reply);
    let pinned = read(&mut client, &id, &child, Some(through)).await;
    assert_eq!(model_of(&pinned), "beta");
    assert_eq!(through_of(&pinned), through);

    held_recovered.release();
    let closed = closing.await.unwrap();
    assert!(closed.is_ok(), "{closed:?}");

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    let _ = std::fs::remove_dir_all(&directory);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reloading_active_line_keeps_its_error() {
    let tools = ToolReload::default();
    let mut builder = AgentBuilder::new(AgentConfig::default());
    builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(Arc::new(
        dim_agent_runtime::MemoryTimelineStore::default(),
    )));
    defaults::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    tools.install(&mut builder, Arc::new(MockTools));
    use std::os::unix::fs::PermissionsExt;
    let socket_dir = tempfile::Builder::new()
        .prefix("dim-model-get-reload-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .unwrap();
    let server = serve(
        builder,
        ServerConfig {
            unix_path: Some(socket_dir.path().join("server.sock")),
            websocket_address: None,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = server.agent().unwrap().get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    adopt(&session, "main", "alpha").await;

    let gate = tools.hold_next();
    let restart = tokio::spawn({
        let tools = tools.clone();
        async move { tools.restart().await }
    });
    let mut reloading = None;
    for _ in 0..64 {
        let reply = read(&mut client, &id, "main", None).await;
        if let Some(error) = reply.get("error") {
            reloading = Some(error.clone());
            break;
        }
    }
    let reloading = reloading.expect("a read observed the reload");
    assert_eq!(
        reloading["data"]["appError"], "service_reloading",
        "{reloading}"
    );
    gate.notify_one();
    restart.await.unwrap();

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rebuild_cancelled_by_shutdown_is_not_an_error() {
    let tools = ToolReload::default();
    let probe = Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::new()));
    let mut builder = AgentBuilder::new(AgentConfig::default());
    builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(Arc::new(
        dim_agent_runtime::MemoryTimelineStore::default(),
    )));
    defaults::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    tools.install(&mut builder, Arc::new(MockTools));
    timeline_probe(probe.clone())(&mut builder);
    let socket_dir = tempfile::Builder::new()
        .prefix("dim-model-get-rebuild-")
        .tempdir_in("/tmp")
        .unwrap();
    let server = serve(
        builder,
        ServerConfig {
            unix_path: Some(socket_dir.path().join("ipc/server.sock")),
            websocket_address: None,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = server.agent().unwrap().get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    adopt(&session, "main", "alpha").await;

    let gate = tools.hold_next();
    let restart = tokio::spawn({
        let tools = tools.clone();
        async move { tools.restart().await }
    });
    let mut reloading = None;
    for _ in 0..64 {
        let reply = read(&mut client, &id, "main", None).await;
        if let Some(error) = reply.get("error") {
            reloading = Some(error.clone());
            break;
        }
    }
    let reloading = reloading.expect("a read observed the reload");
    assert_eq!(
        reloading["data"]["appError"], "service_reloading",
        "{reloading}"
    );
    let mut held = dim_agent_capabilities::prompt::testing::hold_rebuild(&id, "main");
    let mut held_close = dim_agent_runtime::testing::hold_close(&id, "main");
    let timeline = probe
        .lock()
        .unwrap()
        .get("main")
        .cloned()
        .expect("the line's Timeline");
    let change = pending_prompt_change(&timeline, "main");
    if tokio::time::timeout(FLOW_GUARD, timeline.published(change.sequence))
        .await
        .is_err()
    {
        gate.notify_one();
        held.release();
        held_close.release();
        panic!("the line's publication never advanced past the replayed change");
    }

    gate.notify_one();
    restart.await.unwrap();
    if tokio::time::timeout(FLOW_GUARD, held.arrived())
        .await
        .is_err()
    {
        held.release();
        held_close.release();
        panic!("the remount never reached its rebuild hold");
    }

    drop(client);
    server.shutdown();
    if tokio::time::timeout(FLOW_GUARD, held_close.arrived())
        .await
        .is_err()
    {
        held.release();
        held_close.release();
        panic!("the close never reached its post-Closing hold");
    }
    held.release();
    held_close.release();
    server.join().await.unwrap();

    let recovered = recovered_records(&timeline).await;
    let record = recovered
        .iter()
        .find(|data| {
            data["state"]["entries"]
                .as_array()
                .is_some_and(|entries| entries.iter().any(|entry| entry["source"] == "pending"))
        })
        .unwrap_or_else(|| {
            panic!("no published recovery record carries the replayed change: {recovered:?}")
        });
    assert_eq!(record["schema"], "prompt-state/v2");
}

async fn recovered_records(timeline: &Timeline) -> Vec<Value> {
    let mut records = Vec::new();
    let through = timeline.sequence();
    let mut after = None;
    loop {
        let reply = timeline
            .query(dim_agent_runtime::TimelineQuery {
                scope: dim_agent_runtime::TimelineQueryScope::Branch,
                include_publishing: false,
                from: None,
                through: Some(through),
                query: dim_agent_runtime::QuerySpec {
                    filter: None,
                    select: dim_agent_runtime::QuerySelect::Events,
                    group_by: vec![],
                    pick: None,
                    order_by: vec![],
                },
                page: Some(dim_agent_runtime::QueryPage {
                    limit: NonZeroU64::new(64).unwrap(),
                    after,
                }),
            })
            .await
            .unwrap();
        let dim_agent_runtime::QueryOutput::Events { events } = reply.result else {
            unreachable!("event selection returns events")
        };
        for row in events {
            if let EventKind::Extension(extension) = &row.event.kind
                && extension.key() == "prompt-state/recovered"
            {
                records.push(extension.data().clone());
            }
        }
        match reply.next {
            Some(next) => after = Some(next),
            None => return records,
        }
    }
}

async fn history_events(client: &mut Client, session: &str) -> Vec<Value> {
    let mut events = Vec::new();
    let mut after = 0;
    loop {
        let page = client
            .rpc(
                "session.history",
                json!({"sessionId":session,"branchId":"main","after":after,"limit":1000}),
            )
            .await;
        assert_ok(&page);
        events.extend(page["result"]["events"].as_array().unwrap().iter().cloned());
        after = page["result"]["nextAfter"].as_u64().unwrap();
        if page["result"]["done"] == true {
            return events;
        }
    }
}

fn is_kind(event: &Value, kind: &str) -> bool {
    format!(
        "{}/{}",
        event["type"].as_str().unwrap(),
        event["name"].as_str().unwrap()
    ) == kind
}

async fn adopt_with_startup(
    session: &dim_agent_runtime::Session,
    branch: &str,
    model: &str,
    window: Option<u64>,
    explicit: bool,
) {
    session
        .line(branch)
        .and_then(|owner| owner.service::<dim_agent_capabilities::prompt::Prompt>())
        .unwrap()
        .configure(dim_agent_capabilities::prompt::PromptConfigure {
            model: Some(dim_agent_types::ModelSelection {
                provider_id: "mock".into(),
                model_id: model.into(),
                capability_snapshot: None,
                config: None,
                metadata: Some(dim_agent_types::RequestMetadata {
                    startup: Some(dim_agent_types::ModelStartup {
                        connection: None,
                        auto_compact_window: window,
                        auto_compact_window_explicit: explicit,
                    }),
                    ..Default::default()
                }),
            }),
            ..Default::default()
        })
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_startup_compaction_choice_reaches_every_configuration_face() {
    let (server, agent) = launch_with_agent(Arc::new(MockTools), ServerConfig::default()).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    adopt_with_startup(&session, "main", "alpha", Some(48_000), false).await;

    let got = read(&mut client, &id, "main", None).await;
    assert_ok(&got);
    assert_eq!(
        got["result"]["configuration"]["autoCompactWindow"],
        json!(48_000),
        "session.model.get: {got}"
    );
    assert!(
        got["result"]["configuration"]
            .get("autoCompactWindowExplicit")
            .is_none()
            || got["result"]["configuration"]["autoCompactWindowExplicit"] == json!(false),
        "a token window carries its own explicitness: {got}"
    );

    let events = history_events(&mut client, &id).await;
    let configured = events
        .iter()
        .rev()
        .find(|event| is_kind(event, "context/configured"))
        .expect("a configured fact");
    assert_eq!(
        configured["data"]["auto_compact_window"],
        json!(48_000),
        "context/configured: {configured}"
    );
    assert!(
        configured["data"]
            .get("auto_compact_window_explicit")
            .is_none(),
        "false stays out of the fact: {configured}"
    );

    adopt_with_startup(&session, "main", "alpha", None, true).await;
    let got = read(&mut client, &id, "main", None).await;
    assert_ok(&got);
    assert!(
        got["result"]["configuration"]
            .get("autoCompactWindow")
            .is_none(),
        "explicit auto holds no window: {got}"
    );
    assert_eq!(
        got["result"]["configuration"]["autoCompactWindowExplicit"],
        json!(true),
        "session.model.get: {got}"
    );
    let events = history_events(&mut client, &id).await;
    let configured = events
        .iter()
        .rev()
        .find(|event| is_kind(event, "context/configured"))
        .expect("a configured fact");
    assert_eq!(
        configured["data"]["auto_compact_window_explicit"],
        json!(true),
        "context/configured: {configured}"
    );

    let attached = client.rpc("session.attach", json!({"sessionId":id})).await;
    assert_ok(&attached);
    assert_eq!(
        attached["result"]["autoCompactWindowExplicit"],
        json!(true),
        "session.attach: {attached}"
    );

    adopt(&session, "main", "alpha").await;
    let got = read(&mut client, &id, "main", None).await;
    assert_ok(&got);
    assert!(
        got["result"]["configuration"]
            .get("autoCompactWindow")
            .is_none()
            && got["result"]["configuration"]
                .get("autoCompactWindowExplicit")
                .is_none(),
        "no choice, no fields: {got}"
    );
    let events = history_events(&mut client, &id).await;
    let configured = events
        .iter()
        .rev()
        .find(|event| is_kind(event, "context/configured"))
        .expect("a configured fact");
    assert!(
        configured["data"].get("auto_compact_window").is_none()
            && configured["data"]
                .get("auto_compact_window_explicit")
                .is_none(),
        "no choice, no fields on the fact: {configured}"
    );
    let attached = client.rpc("session.attach", json!({"sessionId":id})).await;
    assert_ok(&attached);
    assert!(
        attached["result"].get("autoCompactWindow").is_none()
            && attached["result"]
                .get("autoCompactWindowExplicit")
                .is_none(),
        "no choice, no fields on attach: {attached}"
    );

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_model_switch_carries_over_the_startup_compaction_choice_it_replaces() {
    let directory =
        std::env::temp_dir().join(format!("dim-switch-startup-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).unwrap();
    let (server, agent) = launch_with_agent(
        Arc::new(MockTools),
        ServerConfig {
            database_path: Some(directory.join("dimcode.sqlite")),
            product_home: Some(directory.join("product")),
            unix_path: Some(directory.join("server.sock")),
            websocket_address: None,
            ..Default::default()
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(&client.rpc("provider.create", json!({
        "providerId":"018ec73f-0000-7000-8000-000000000007","displayName":"Fixture",
        "connection":{"driverKind":"openai-compatible","baseUrl":"http://localhost/v1","auth":{"type":"anonymous"}},
        "models":[
            {"modelId":"fixture","displayName":"Fixture","status":"active",
                "capabilities":dim_agent_types::CatalogCapabilities::with_limits(128_000, 16_384)},
            {"modelId":"other","displayName":"Other","status":"active",
                "capabilities":dim_agent_types::CatalogCapabilities::with_limits(128_000, 16_384)}
        ],"enabled":true})).await);
    let created = client.rpc("session.create", create()).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = agent.get_session(&id).unwrap();
    session.idle("main").await.unwrap();
    adopt_with_startup(&session, "main", "fixture", None, true).await;

    let switched = client
        .rpc(
            "session.model.update",
            json!({"sessionId":id,"branchId":"main",
                "providerId":"018ec73f-0000-7000-8000-000000000007","modelId":"other"}),
        )
        .await;
    assert_ok(&switched);
    let got = read(&mut client, &id, "main", None).await;
    assert_ok(&got);
    assert_eq!(
        got["result"]["configuration"]["model"]["modelId"],
        json!("other"),
        "the switch adopted: {got}"
    );
    assert_eq!(
        got["result"]["configuration"]["autoCompactWindowExplicit"],
        json!(true),
        "the explicit auto carries over the model-only switch: {got}"
    );

    adopt_with_startup(&session, "main", "other", Some(48_000), false).await;
    let switched = client
        .rpc(
            "session.model.update",
            json!({"sessionId":id,"branchId":"main",
                "providerId":"018ec73f-0000-7000-8000-000000000007","modelId":"fixture"}),
        )
        .await;
    assert_ok(&switched);
    let got = read(&mut client, &id, "main", None).await;
    assert_ok(&got);
    assert_eq!(
        got["result"]["configuration"]["autoCompactWindow"],
        json!(48_000),
        "the token window carries over: {got}"
    );

    adopt(&session, "main", "fixture").await;
    let switched = client
        .rpc(
            "session.model.update",
            json!({"sessionId":id,"branchId":"main",
                "providerId":"018ec73f-0000-7000-8000-000000000007","modelId":"other"}),
        )
        .await;
    assert_ok(&switched);
    let got = read(&mut client, &id, "main", None).await;
    assert_ok(&got);
    assert!(
        got["result"]["configuration"]
            .get("autoCompactWindow")
            .is_none()
            && got["result"]["configuration"]
                .get("autoCompactWindowExplicit")
                .is_none(),
        "an ordinary switch invents no startup compaction choice: {got}"
    );
    let events = history_events(&mut client, &id).await;
    let configured = events
        .iter()
        .rev()
        .find(|event| is_kind(event, "context/configured"))
        .expect("a configured fact");
    assert!(
        configured["data"].get("auto_compact_window").is_none()
            && configured["data"]
                .get("auto_compact_window_explicit")
                .is_none(),
        "and none on the durable fact: {configured}"
    );

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(directory).unwrap();
}
