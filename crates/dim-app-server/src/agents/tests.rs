use super::{AgentDirectory, AgentIndex, Inner, SessionRestored, sessions::LaunchRequest};
use crate::ServerConfig;
use dim_agent_runtime::{AgentBuilder, AgentConfig};
use rutis::Ctx;
use rutis::host::CtxHost;
use rutis_bridge::session::{HostDispatch, host_key};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::oneshot;

mod slots;

#[test]
fn a_session_uses_the_profile_selection_before_the_host_default() {
    use super::{AgentProfile, session_config};
    use dim_agent_runtime::SessionConfig;

    let profile = |skills| AgentProfile {
        name: "profile".into(),
        description: String::new(),
        system_prompt: String::new(),
        tools: None,
        skills,
        model: None,
    };
    let defaults = |skills| SessionConfig {
        skills,
        ..Default::default()
    };
    let names = |skills: &[&str]| {
        Some(
            skills
                .iter()
                .map(|name| name.to_string())
                .collect::<Vec<_>>(),
        )
    };

    assert_eq!(
        session_config(&profile(None), &defaults(names(&["host"]))).skills,
        names(&["host"])
    );
    assert_eq!(
        session_config(&profile(names(&[])), &defaults(names(&["host"]))).skills,
        names(&[])
    );
    assert_eq!(
        session_config(&profile(names(&["profile"])), &defaults(names(&["host"]))).skills,
        names(&["profile"])
    );
    assert_eq!(session_config(&profile(None), &defaults(None)).skills, None);
}

type Hold = (String, oneshot::Sender<Ctx>, oneshot::Receiver<()>);
static HOLDS: Mutex<Vec<Hold>> = Mutex::new(Vec::new());

struct HeldCreation {
    arrived: oneshot::Receiver<Ctx>,
    _release: oneshot::Sender<()>,
}
impl HeldCreation {
    fn new(agent_id: &str) -> Self {
        let (arrive, arrived) = oneshot::channel();
        let (release, released) = oneshot::channel();
        HOLDS
            .lock()
            .unwrap()
            .push((agent_id.to_owned(), arrive, released));
        Self {
            arrived,
            _release: release,
        }
    }
    async fn arrived(&mut self) -> Ctx {
        tokio::time::timeout(Duration::from_secs(10), &mut self.arrived)
            .await
            .expect("the held Agent creation starts")
            .unwrap()
    }
}
pub(super) async fn creation_held(agent_id: &str, root: &Ctx) {
    let hold = {
        let mut holds = HOLDS.lock().unwrap();
        let index = holds.iter().position(|(held, ..)| held == agent_id);
        index.map(|index| holds.swap_remove(index))
    };
    if let Some((_, arrive, released)) = hold {
        let _ = arrive.send(root.clone());
        let _ = released.await;
    }
}

const SUBMISSION: &str = "test:stored-owner";

pub(super) fn builder() -> AgentBuilder {
    let mut builder = AgentBuilder::new(AgentConfig::default());
    dim_agent_capabilities::defaults::install(&mut builder);
    dim_agent_capabilities::defaults::mock_model_hosts(&mut builder);
    dim_agent_capabilities::defaults::tool_host(
        &mut builder,
        Arc::new(dim_agent_capabilities::adapters::MockTools),
    );
    builder
}
fn config(directory: &Path) -> ServerConfig {
    ServerConfig {
        database_path: Some(directory.join("dimcode.sqlite")),
        ..Default::default()
    }
}
fn product_config(directory: &Path) -> ServerConfig {
    let models = dim_agent_aimux::AimuxModels::from_config(
        serde_json::from_value::<dim_agent_aimux::config::ModelConfigFile>(json!({
            "defaultModel":{"providerId":"local","modelId":"alpha"},
            "providers":[{"id":"local","kind":"openai-compatible","baseUrl":"http://127.0.0.1:9/v1",
                "models":[{"id":"alpha","contextWindow":128000,"maxOutputTokens":4096,"config":{"maxTokens":64}}]}]
        }))
        .unwrap(),
    )
    .unwrap();
    ServerConfig {
        model_catalog: Some(Arc::new(models)),
        ..config(directory)
    }
}

struct ProgressingProcess {
    name: String,
    hub: rutis::host::Key<crate::connection::ConnectionHub>,
    step: usize,
    completed: tokio::sync::watch::Sender<usize>,
}
impl rutis::host::DynPlugin for ProgressingProcess {
    fn name(&self) -> &str {
        &self.name
    }
    fn injects(&self) -> Vec<rutis::host::TypeKey> {
        vec![self.hub.erase()]
    }
    fn apply<'a>(
        &'a self,
        ctx: &'a Ctx,
    ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
        Box::pin(async move {
            ctx.require_at(&self.hub)?;
            let mut completed = self.completed.subscribe();
            while *completed.borrow_and_update() < self.step {
                tokio::select! {
                    result = completed.changed() => {
                        result.map_err(|error| rutis::host::ErrorKind::PluginFailed(error.into()))?
                    }
                    _ = ctx.cancelled() => return Err(rutis::host::ErrorKind::PluginFailed("opening cancelled".into()).into()),
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(200)) => {}
                _ = ctx.cancelled() => return Err(rutis::host::ErrorKind::PluginFailed("opening cancelled".into()).into()),
            }
            self.completed.send_replace(self.step + 1);
            Ok(rutis::host::Effect::Done)
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn process_startup_and_restart_follow_rows_becoming_active() {
    let mut builder = builder();
    let (completed, _) = tokio::sync::watch::channel(0);
    for step in 0..4 {
        let completed = completed.clone();
        builder.plugin(move |names| {
            Ok(Box::new(ProgressingProcess {
                name: format!("test.process-progress-{step}"),
                hub: names.key()?,
                step,
                completed: completed.clone(),
            }))
        });
    }
    let server = crate::serve(
        builder,
        ServerConfig {
            startup_timeout: Duration::from_millis(500),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(*completed.borrow(), 4);
    completed.send_replace(0);
    tokio::time::timeout(Duration::from_secs(20), server.restart("Connection"))
        .await
        .expect("a progressing process restart finishes")
        .unwrap();
    assert_eq!(*completed.borrow(), 4);
    server.shutdown();
    server.join().await.unwrap();
}

pub(super) async fn call(root: &Ctx, method: &str, request: Value) -> Value {
    let service = root
        .get_at::<dyn HostDispatch>(&host_key("sessions"))
        .expect("the sessions service");
    match service.invoke(method, json!([request]).into()).unwrap() {
        rutis_bridge::session::Value::Reference(reply) if reply.is_future() => {
            match reply.wait_async().await {
                Ok(value) => json!({"ok": true, "value": value.json().unwrap()}),
                Err(error) => failure(&error),
            }
        }
        reply => panic!("sessions replies asynchronously: {:?}", reply.json()),
    }
}
fn failure(error: &rutis_bridge::session::Error) -> Value {
    let code = error.code().unwrap_or("binding");
    let data = error.data();
    let message = data
        .as_ref()
        .and_then(|data| data.get("message"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| error.to_string());
    let retryable = data
        .as_ref()
        .and_then(|data| data.get("retryable"))
        .and_then(Value::as_bool)
        .unwrap_or(matches!(
            code,
            "reloading" | "publication_unknown" | "session_reloading"
        ));
    json!({"ok": false, "error": {"code": code, "message": message, "retryable": retryable}})
}
pub(super) fn lookup(session: &str) -> Value {
    json!({
        "sessionId": session,
        "lineId": "main",
        "service": "timelineContext",
        "method": "lookup",
        "args": [SUBMISSION],
    })
}

pub(super) fn stored_input(session: &str) -> Value {
    json!({
        "sessionId": session,
        "lineId": "main",
        "service": "timelineContext",
        "method": "input",
        "args": [{
            "submission_id": SUBMISSION,
            "mode": "append",
            "blocks": [{"type": "raw", "text": "stored input"}],
        }],
    })
}

async fn launch(index: &Arc<AgentIndex>, agent: Option<String>, cwd: &Path) -> String {
    index
        .launch(LaunchRequest {
            launch_id: None,
            agent,
            cwd: cwd.to_str().unwrap().into(),
            model: None,
            reasoning_effort: None,
            policy: None,
            starter: None,
            origin: None,
            title: None,
            tools: None,
            skills: None,
            worktree: None,
        })
        .await
        .unwrap()
        .session_id
}
async fn peer(index: &AgentIndex) -> String {
    let host = index
        .create(uuid::Uuid::new_v4(), None, None)
        .await
        .unwrap();
    host.agent_id.clone()
}

struct Stored {
    directory: PathBuf,
    default_agent: String,
    session: String,
    accepted: Value,
}
async fn stored() -> Stored {
    let directory = std::env::temp_dir().join(format!("dim-owners-{}", uuid::Uuid::new_v4()));
    let server = crate::serve(builder(), config(&directory)).await.unwrap();
    let index = server.root.get::<AgentIndex>().unwrap();
    let session = launch(&index, None, &directory).await;
    call(&server.root, "call", stored_input(&session)).await;
    let accepted = call(&server.root, "call", lookup(&session)).await;
    assert_eq!(
        accepted["value"]["data"]["submission_id"], SUBMISSION,
        "the line answers the input it holds: {accepted}"
    );
    let default_agent = index.default_agent_id().to_owned();
    server.shutdown();
    server.join().await.unwrap();
    Stored {
        directory,
        default_agent,
        session,
        accepted,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sessions_never_fails_a_stored_session_while_its_owner_installs() {
    let stored = stored().await;
    let mut held = HeldCreation::new(&stored.default_agent);
    let mut starting = std::pin::pin!(crate::serve(builder(), config(&stored.directory)));
    let root = tokio::select! {
        root = held.arrived() => root,
        result = &mut starting => panic!("startup ended unheld: {:?}", result.err()),
    };
    let reply = call(&root, "call", lookup(&stored.session)).await;
    assert_eq!(reply["error"]["code"], "session_reloading", "{reply}");
    assert_eq!(reply["error"]["retryable"], true, "{reply}");
    drop(held);
    let server = starting.await.unwrap();
    assert_eq!(
        call(&server.root, "call", lookup(&stored.session)).await,
        stored.accepted
    );
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(stored.directory).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stored_agent_creation_timeout_settles_during_progressing_startup() {
    let stored = stored().await;
    let mut held = HeldCreation::new(&stored.default_agent);
    let mut progressing = builder();
    let (completed, _) = tokio::sync::watch::channel(0);
    progressing.plugin(move |names| {
        Ok(Box::new(ProgressingProcess {
            name: "test.stored-owner-progress".into(),
            hub: names.key()?,
            step: 0,
            completed: completed.clone(),
        }))
    });
    let mut starting = std::pin::pin!(crate::serve(
        progressing,
        ServerConfig {
            startup_timeout: Duration::from_secs(2),
            ..config(&stored.directory)
        },
    ));
    tokio::select! {
        _ = held.arrived() => {}
        result = &mut starting => panic!("startup ended unheld: {:?}", result.err()),
    }
    let server = tokio::time::timeout(Duration::from_secs(10), starting)
        .await
        .expect("the stored Agent's timeout settles initialization")
        .unwrap();
    let index = server.root.get::<AgentIndex>().unwrap();
    let reason = index.unavailable_agent(&stored.default_agent).unwrap();
    assert!(reason.contains("timed out"), "{reason}");
    let reply = call(&server.root, "call", lookup(&stored.session)).await;
    assert_eq!(reply["error"]["code"], "session_unavailable", "{reply}");
    drop(held);
    server.shutdown();
    server.join().await.unwrap();
    let server = crate::serve(builder(), config(&stored.directory))
        .await
        .unwrap();
    assert_eq!(
        call(&server.root, "call", lookup(&stored.session)).await,
        stored.accepted
    );
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(stored.directory).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn execution_disabled_hosts_load_no_stored_agent() {
    let stored = stored().await;
    let mut held = HeldCreation::new(&stored.default_agent);
    let server = crate::serve(
        builder(),
        ServerConfig {
            session_execution: false,
            ..config(&stored.directory)
        },
    )
    .await
    .unwrap();
    assert!(server.agent().is_none());
    assert!(server.root.get::<AgentIndex>().unwrap().hosts().is_empty());
    assert!(
        held.arrived.try_recv().is_err(),
        "no Agent creation started"
    );
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(stored.directory).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_owner_read_fails_startup_and_cleans_up() {
    let stored = stored().await;
    let database = stored.directory.join("dimcode.sqlite");
    let mark_default = |default: bool| {
        rusqlite::Connection::open(&database)
            .unwrap()
            .execute(
                "UPDATE agents SET is_default = ?1 WHERE agent_id = ?2",
                rusqlite::params![default, stored.default_agent],
            )
            .unwrap();
    };
    mark_default(false);
    let error = match crate::serve(builder(), config(&stored.directory)).await {
        Err(error) => error.to_string(),
        Ok(server) => {
            server.shutdown();
            server.join().await.unwrap();
            panic!("startup ignored an unreadable Agent directory");
        }
    };
    assert!(error.contains("no unique default Agent"), "{error}");
    mark_default(true);
    let server = crate::serve(builder(), config(&stored.directory))
        .await
        .unwrap();
    assert_eq!(
        call(&server.root, "call", lookup(&stored.session)).await,
        stored.accepted
    );
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(stored.directory).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agents_restart_records_a_creation_timeout_and_keeps_loaded_sessions() {
    let stored = stored().await;
    let server = crate::serve(builder(), config(&stored.directory))
        .await
        .unwrap();
    let index = server.root.get::<AgentIndex>().unwrap();
    assert_eq!(
        call(&server.root, "call", lookup(&stored.session)).await,
        stored.accepted
    );
    let (_, loaded) = index.session(&stored.session).unwrap();
    let peer = peer(&index).await;
    let peer_session = launch(&index, Some(peer.clone()), &stored.directory).await;
    index.close(&peer).await.unwrap();
    let mut held = HeldCreation::new(&peer);
    let (restarted, ()) = tokio::join!(server.restart("Agents"), async {
        let root = held.arrived().await;
        let reply = call(&root, "call", lookup(&stored.session)).await;
        assert_eq!(reply, stored.accepted, "a loaded Session answers its read");
        let before = dim_agent_runtime::testing::SessionLines::sequence(&loaded, "main").unwrap();
        let append = call(
            &root,
            "call",
            json!({
                "sessionId": stored.session,
                "lineId": "main",
                "service": "timeline",
                "method": "append",
                "args": [{"type": "input", "name": "message", "data": {
                    "mode": "append",
                    "blocks": [{"type": "raw", "text": "during the reload"}],
                }}],
            }),
        )
        .await;
        assert_eq!(append["error"]["code"], "session_reloading", "{append}");
        assert_eq!(
            dim_agent_runtime::testing::SessionLines::sequence(&loaded, "main").unwrap(),
            before,
            "nothing was appended"
        );
    });
    restarted.unwrap();
    let index = server.root.get::<AgentIndex>().unwrap();
    let reason = index.unavailable_agent(&peer).unwrap();
    assert!(reason.contains("timed out"), "{reason}");
    assert!(index.host(Some(&peer)).is_none());
    assert!(index.session(&stored.session).is_some() && !loaded.is_unloading());
    assert_eq!(
        call(&server.root, "call", lookup(&stored.session)).await,
        stored.accepted
    );
    let reply = call(&server.root, "call", lookup(&peer_session)).await;
    assert_eq!(reply["error"]["code"], "session_unavailable", "{reply}");
    assert_eq!(reply["error"]["retryable"], false, "{reply}");
    drop(held);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(stored.directory).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_creation_waits_for_its_scope_dependency_before_publication() {
    struct ScopeDependency;

    let home = tempfile::tempdir().unwrap();
    let mut builder = builder();
    builder
        .catalog_mut()
        .register::<ScopeDependency>("scopeDependency");
    let server = crate::serve(
        builder,
        ServerConfig {
            product_home: Some(home.path().to_owned()),
            target_home: Some(home.path().join("native")),
            session_execution: false,
            startup_timeout: Duration::from_secs(2),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let loader = &server.processes.loader;
    let mut layers = loader.layers();
    layers.push(rutis_loader::Layer::new(
        "scope-dependency",
        vec![rutis_loader::Patch {
            id: Some("AgentScope".into()),
            overrides: serde_json::Map::from_iter([("inject".into(), json!(["scopeDependency"]))]),
            ..Default::default()
        }],
    ));
    loader.reconcile(layers, None).await.unwrap();
    let index = server.root.get::<AgentIndex>().unwrap();
    let expired = uuid::Uuid::new_v4();
    let error = index
        .create(expired, None, None)
        .await
        .err()
        .expect("missing dependency must time out");
    assert!(
        error.to_string().contains("initialization timed out"),
        "{error}"
    );
    let next = uuid::Uuid::new_v4();
    let (created, ()) = tokio::join!(index.create(next, None, None), async {
        tokio::time::timeout(Duration::from_secs(2), async {
            while !loader
                .entries()
                .iter()
                .any(|entry| entry.id == "AgentScope" && entry.view.is_some())
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the second Agent scope is waiting for its dependency");
        assert!(index.host(Some(&next.to_string())).is_none());
        server.root.provide(ScopeDependency).unwrap();
    });
    assert_eq!(created.unwrap().agent_id, next.to_string());
    assert!(index.host(Some(&expired.to_string())).is_none());
    assert!(index.host(Some(&next.to_string())).is_some());
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dependency_reload_records_a_creation_timeout_and_continues() {
    let home = std::env::temp_dir().join(format!("dim-owners-{}", uuid::Uuid::new_v4()));
    let server = crate::serve(
        builder(),
        ServerConfig {
            product_home: Some(home.clone()),
            target_home: Some(home.join("native")),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let index = server.root.get::<AgentIndex>().unwrap();
    let peer = peer(&index).await;
    index.close(&peer).await.unwrap();
    let mut held = HeldCreation::new(&peer);
    let (restarted, ()) = tokio::join!(server.processes.loader.restart("Settings"), async {
        let root = held.arrived().await;
        let reply = call(&root, "call", lookup("unknown")).await;
        assert_eq!(reply["error"]["code"], "session_reloading", "{reply}");
    });
    restarted.unwrap();
    server
        .processes
        .wait_active(&server.root, Duration::from_secs(30))
        .await
        .unwrap();
    let index = server.root.get::<AgentIndex>().unwrap();
    let reason = index.unavailable_agent(&peer).unwrap();
    assert!(reason.contains("timed out"), "{reason}");
    assert!(index.default_host().is_some());
    drop(held);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agent_creation_timeout_shuts_down_late_instance_under_original_admission() {
    let home = tempfile::tempdir().unwrap();
    let server = crate::serve(
        builder(),
        ServerConfig {
            product_home: Some(home.path().to_owned()),
            target_home: Some(home.path().join("native")),
            session_execution: false,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let index = server.root.get::<AgentIndex>().unwrap();
    let activity = server.root.get::<crate::ProcessActivity>().unwrap();
    let id = uuid::Uuid::new_v4();
    let agent_id = id.to_string();
    let mut held = HeldCreation::new(&agent_id);
    let create_task = {
        let index = index.clone();
        tokio::spawn(async move { index.create(id, None, None).await })
    };
    let _ = held.arrived().await;
    let error = create_task
        .await
        .unwrap()
        .err()
        .expect("blocked creation must time out");
    assert!(
        error.to_string().contains("initialization timed out"),
        "{error}"
    );
    assert!(
        activity.holds() >= 1,
        "timed-out creation must retain admission until the late instance shuts down"
    );
    assert!(
        !crate::control::try_pause(&activity),
        "idle pause must fail while the late creation still holds admission"
    );
    assert!(crate::control::request_shutdown(&activity, false));
    drop(held);
    tokio::time::timeout(Duration::from_secs(10), async {
        while activity.holds() > 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("late instance shutdown releases original admission");
    assert!(index.host(Some(&agent_id)).is_none());
    assert_eq!(
        server.join().await.unwrap(),
        crate::ShutdownReason::Graceful
    );
}

#[tokio::test]
async fn settlements_end_only_the_ownership_they_name() {
    let directory = Arc::new(AgentDirectory {
        attention_changes: tokio::sync::broadcast::channel(1).0,
        family_environments: dim_agent_capabilities::environment::SessionEnvironmentResolver::new(),
        lineage: Mutex::new(std::collections::HashMap::new()),
        inner: Mutex::new(Inner::default()),
        paused: Mutex::new(Vec::new()),
        settings: Mutex::new(std::sync::Weak::new()),
        finished: std::sync::atomic::AtomicBool::new(false),
        draining: std::sync::atomic::AtomicBool::new(false),
        default_agent_id: std::sync::OnceLock::new(),
        server_instance_id: "test".to_owned(),
        ctx: rutis::Ctx::root().unwrap(),
    });
    let first = directory.own("first", "agent-a", "/project");
    let _second = directory.own("second", "agent-a", "/project");
    let _member = directory.own("member", "agent-b", "/project");
    drop(first);
    assert!(
        directory
            .inner
            .lock()
            .unwrap()
            .owners
            .contains_key("second"),
        "another Session of the same cwd still owns the project"
    );
    directory.settle_agent("agent-a");
    assert!(
        !directory
            .inner
            .lock()
            .unwrap()
            .owners
            .contains_key("second"),
        "the Agent's close ends every ownership it registered"
    );
    assert!(
        directory
            .inner
            .lock()
            .unwrap()
            .owners
            .contains_key("member"),
        "another Agent's Session keeps its ownership"
    );
}

#[tokio::test]
async fn a_guard_dropped_after_a_later_load_keeps_that_loads_ownership() {
    let directory = Arc::new(AgentDirectory {
        attention_changes: tokio::sync::broadcast::channel(1).0,
        family_environments: dim_agent_capabilities::environment::SessionEnvironmentResolver::new(),
        lineage: Mutex::new(std::collections::HashMap::new()),
        inner: Mutex::new(Inner::default()),
        paused: Mutex::new(Vec::new()),
        settings: Mutex::new(std::sync::Weak::new()),
        finished: std::sync::atomic::AtomicBool::new(false),
        draining: std::sync::atomic::AtomicBool::new(false),
        default_agent_id: std::sync::OnceLock::new(),
        server_instance_id: "test".to_owned(),
        ctx: rutis::Ctx::root().unwrap(),
    });
    let first = directory.own("session", "agent-a", "/project");
    let _second = directory.own("session", "agent-a", "/project");
    drop(first);
    let (owned, in_use) = {
        let inner = directory.inner.lock().unwrap();
        (inner.owners.contains_key("session"), inner.owns("/project"))
    };
    assert!(
        owned,
        "the later load's ownership outlives the guard of the load before it"
    );
    assert!(
        in_use,
        "the later load's ownership keeps the project's root held"
    );
}

struct RefusesSessionRestored;
impl rutis::host::DynPlugin for RefusesSessionRestored {
    fn name(&self) -> &str {
        "test.refused-announcement"
    }
    fn apply<'a>(
        &'a self,
        ctx: &'a Ctx,
    ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
        Box::pin(async move {
            ctx.on::<SessionRestored>(|_, _| async {
                Err::<Option<()>, _>(rutis::Error::from(rutis::host::ErrorKind::PluginFailed(
                    "the stored announcement is refused".into(),
                )))
            })?;
            Ok(rutis::host::Effect::Done)
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_loaded_session_keeps_its_project_when_its_announcement_fails() {
    use crate::settings::Settings;
    use dim_agent_capabilities::file_storage::{FileStorage, testing};

    let stored = stored().await;
    let mut refusing = builder();
    refusing.plugin(|_| Ok(Box::new(RefusesSessionRestored)));
    let server = crate::serve(refusing, product_config(&stored.directory))
        .await
        .unwrap();
    let index = server.root.get::<AgentIndex>().unwrap();
    let files = server.service::<FileStorage>().unwrap();
    let settings = server.service::<Settings>().unwrap();

    let refused = index
        .acquire(&stored.session)
        .await
        .err()
        .expect("the announcement refuses the acquisition");
    assert!(
        refused.to_string().contains("session-restored"),
        "the announcement failed: {refused}"
    );
    assert!(
        index.session(&stored.session).is_some(),
        "the runtime loaded the Session before the announcement"
    );
    let canonical = stored.directory.canonicalize().unwrap();
    let root = settings
        .authorized_projects()
        .into_iter()
        .find(|authorized| std::path::Path::new(&authorized.cwd) == canonical)
        .map(|authorized| authorized.root)
        .expect("the restore authorized the project");
    assert!(
        index
            .directory
            .inner
            .lock()
            .unwrap()
            .owners
            .contains_key(&stored.session),
        "the Session that loaded owns its project"
    );
    assert!(
        testing::root_held(&files, root),
        "the project's root stays held for the Session that loaded"
    );
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(stored.directory).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_runtime_close_ends_the_project_ownership_it_did_not_start() {
    use crate::settings::Settings;
    use dim_agent_capabilities::file_storage::{FileStorage, testing};

    let stored = stored().await;
    let server = crate::serve(builder(), product_config(&stored.directory))
        .await
        .unwrap();
    let index = server.root.get::<AgentIndex>().unwrap();
    let files = server.service::<FileStorage>().unwrap();
    let settings = server.service::<Settings>().unwrap();
    let project = stored.directory.canonicalize().unwrap();
    let usage = index.acquire(&stored.session).await.unwrap();
    let root = settings
        .authorized_projects()
        .into_iter()
        .find(|authorized| std::path::Path::new(&authorized.cwd) == project)
        .map(|authorized| authorized.root)
        .expect("the restore authorized the project");
    assert!(
        testing::root_held(&files, root),
        "the loaded Session holds the project's directory"
    );
    let released = testing::root_releases(&files, root);
    drop(usage);
    let (_, session) = index
        .session(&stored.session)
        .expect("the Session is loaded");
    let ownership = index.directory.own(
        &stored.session,
        index.default_agent_id(),
        &session.config().cwd,
    );
    let watcher = ownership.when_closed(session.closed());
    let (closed, ()) = tokio::join!(session.close(), watcher);
    closed.unwrap();
    assert!(
        !index
            .directory
            .inner
            .lock()
            .unwrap()
            .owners
            .contains_key(&stored.session),
        "the Session the runtime closed ends its ownership"
    );
    assert_eq!(
        testing::root_releases(&files, root),
        released + 1,
        "the last owner's close released the project's directory"
    );
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(stored.directory).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delayed_close_watcher_keeps_the_ownership_of_the_load_after_it() {
    use crate::settings::Settings;
    use dim_agent_capabilities::file_storage::{FileStorage, testing};

    let stored = stored().await;
    let server = crate::serve(
        builder(),
        ServerConfig {
            idle_unload_after: Duration::from_secs(3600),
            ..product_config(&stored.directory)
        },
    )
    .await
    .unwrap();
    let index = server.root.get::<AgentIndex>().unwrap();
    let files = server.service::<FileStorage>().unwrap();
    let settings = server.service::<Settings>().unwrap();
    let project = stored.directory.canonicalize().unwrap();

    let first = index.acquire(&stored.session).await.unwrap();
    let root = settings
        .authorized_projects()
        .into_iter()
        .find(|authorized| std::path::Path::new(&authorized.cwd) == project)
        .map(|authorized| authorized.root)
        .expect("the restore authorized the project");
    assert!(
        testing::root_held(&files, root),
        "the first load holds the project's directory"
    );
    let (_, session) = index
        .session(&stored.session)
        .expect("the Session is loaded");
    let watcher = index
        .directory
        .own(
            &stored.session,
            index.default_agent_id(),
            &session.config().cwd,
        )
        .when_closed(session.closed());
    drop(first);
    let mut marks = HashMap::new();
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            index.unload_idle(&mut marks).await;
            if index.session(&stored.session).is_none() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the idle pass unloads the Session");

    let second = index.acquire(&stored.session).await.unwrap();
    assert!(
        index
            .directory
            .inner
            .lock()
            .unwrap()
            .owners
            .contains_key(&stored.session),
        "the second load registers its own ownership"
    );
    assert!(
        testing::root_held(&files, root),
        "the second load holds the project's directory"
    );

    watcher.await;
    assert!(
        testing::root_held(&files, root),
        "the first load's delayed close does not release the root the restored Session holds"
    );
    assert!(
        index
            .directory
            .inner
            .lock()
            .unwrap()
            .owners
            .contains_key(&stored.session),
        "the first load's delayed close leaves the ownership of the load that replaced it"
    );
    drop(second);
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(stored.directory).unwrap();
}
