use crate::local_support;

use dim_agent_runtime::*;
use dim_agent_types::InputMode;
use local_support::*;
use std::{sync::Arc, time::Duration};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_close_during_assembly_never_activates_the_session() {
    let dirs = Dirs::new();
    let hold = Arc::new(AssemblyHold::default());
    let probe = Arc::new(LifecycleProbe::default());
    let env = env(
        &dirs,
        Options {
            hold: Some(hold.clone()),
            probe: Some(probe.clone()),
            ..Options::default()
        },
    )
    .await;
    let cwd = dirs.dir("work");
    hold.arm();
    let agent = env.agent.clone();
    let config = SessionConfig {
        cwd: cwd.to_string_lossy().into_owned(),
        tools: Some(vec!["skill".into(), "gate".into()]),
        ..SessionConfig::default()
    };
    let creating =
        tokio::spawn(async move { agent.create_session(config, Default::default()).await });
    tokio::time::timeout(std::time::Duration::from_secs(10), hold.entered.notified())
        .await
        .expect("assembly reached the hold");
    probe.wait_for("applied", 1).await;
    let closing = env.agent.agent().close();
    hold.release.notify_one();
    assert!(matches!(
        creating.await.unwrap(),
        Err(AgentError::Cancelled(_))
    ));
    closing.await.unwrap();
    probe.wait_for("inactive", 1).await;
    assert_eq!(probe.count("active"), 0);
    env.agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_close_reports_closing_to_every_session_at_once() {
    let dirs = Dirs::new();
    let probe = Arc::new(LifecycleProbe::default());
    let env = env(
        &dirs,
        Options {
            probe: Some(probe.clone()),
            ..Options::default()
        },
    )
    .await;
    let cwd = dirs.dir("work");
    let _first = env.session(&cwd, "").await.unwrap();
    let _second = env.session(&cwd, "").await.unwrap();
    probe.wait_for("active", 2).await;
    probe.hold_next_close();
    let closing = env.agent.agent().close();
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        probe.close_held.notified(),
    )
    .await
    .expect("a Session close reached the hold");
    probe.wait_for("closing", 2).await;
    probe.release_close.notify_one();
    closing.await.unwrap();
    env.agent.close().await.unwrap();
}

async fn releasable(dirs: &Dirs, probe: &Arc<LifecycleProbe>) -> Env {
    env(
        dirs,
        Options {
            store: Some(Arc::new(MemoryTimelineStore::default())),
            probe: Some(probe.clone()),
            ..Options::default()
        },
    )
    .await
}

async fn idle_session(env: &Env, dirs: &Dirs) -> Session {
    let session = env.session(&dirs.dir("work"), "").await.unwrap();
    session.idle("main").await.unwrap();
    session
}

async fn within<T>(what: &str, work: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), work)
        .await
        .unwrap_or_else(|_| panic!("{what} did not finish"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_release_waits_until_every_hold_is_dropped() {
    let dirs = Dirs::new();
    let probe = Arc::new(LifecycleProbe::default());
    let env = releasable(&dirs, &probe).await;
    let session = idle_session(&env, &dirs).await;
    let first = probe.keep_open(session.id()).await.unwrap();
    let second = probe.keep_open(session.id()).await.unwrap();
    within("idle", session.idle("main")).await.unwrap();
    assert!(!session.unload_if_idle().await.unwrap());
    first.release().await;
    assert!(!session.unload_if_idle().await.unwrap());
    second.release().await;
    assert!(session.unload_if_idle().await.unwrap());
    within("release", session.closed()).await.unwrap();
    assert!(probe.keep_open(session.id()).await.is_none());
    assert!(env.agent.sessions().is_empty());
    env.agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_hold_is_taken_once_a_release_is_under_way() {
    let dirs = Dirs::new();
    let probe = Arc::new(LifecycleProbe::default());
    let env = releasable(&dirs, &probe).await;
    let session = idle_session(&env, &dirs).await;
    probe.hold_next_close();
    let releasing = tokio::spawn({
        let session = session.clone();
        async move { session.unload_if_idle().await }
    });
    within("release start", probe.close_held.notified()).await;
    assert!(probe.keep_open(session.id()).await.is_none());
    assert!(!session.unload_if_idle().await.unwrap());
    probe.release_close.notify_one();
    assert!(within("release", releasing).await.unwrap().unwrap());
    env.agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_released_idle_pause_restores_input_and_hold_admission() {
    let dirs = Dirs::new();
    let probe = Arc::new(LifecycleProbe::default());
    let env = releasable(&dirs, &probe).await;
    let session = idle_session(&env, &dirs).await;
    let held = probe.keep_open(session.id()).await.unwrap();
    assert!(session.pause_if_idle().is_none());
    held.release().await;
    let paused = session.pause_if_idle().expect("idle Session pauses");
    assert!(probe.keep_open(session.id()).await.is_none());
    assert!(session.pause_if_idle().is_none());
    assert!(
        session
            .submit("not admitted".into(), InputMode::Queue, "main")
            .await
            .is_err()
    );
    drop(paused);
    let held = probe
        .keep_open(session.id())
        .await
        .expect("rollback restores holds");
    session
        .submit("admitted after rollback".into(), InputMode::Queue, "main")
        .await
        .unwrap();
    within("idle", session.idle("main")).await.unwrap();
    assert!(!session.unload_if_idle().await.unwrap());
    held.release().await;
    assert!(session.unload_if_idle().await.unwrap());
    env.agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_the_idle_unload_waiter_does_not_resume_admission() {
    let dirs = Dirs::new();
    let probe = Arc::new(LifecycleProbe::default());
    let env = releasable(&dirs, &probe).await;
    let session = idle_session(&env, &dirs).await;
    probe.hold_next_close();
    let releasing = tokio::spawn({
        let session = session.clone();
        async move { session.unload_if_idle().await }
    });
    within("release start", probe.close_held.notified()).await;
    releasing.abort();
    assert!(releasing.await.unwrap_err().is_cancelled());
    assert!(probe.keep_open(session.id()).await.is_none());
    assert!(
        session
            .submit("not admitted".into(), InputMode::Queue, "main")
            .await
            .is_err()
    );
    probe.release_close.notify_one();
    within("close", session.closed()).await.unwrap();
    env.agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_ignores_holds_and_refuses_new_ones() {
    let dirs = Dirs::new();
    let probe = Arc::new(LifecycleProbe::default());
    let env = releasable(&dirs, &probe).await;
    let session = idle_session(&env, &dirs).await;
    let held = probe.keep_open(session.id()).await.unwrap();
    probe.hold_next_close();
    let closing = session.close();
    within("close start", probe.close_held.notified()).await;
    assert!(probe.keep_open(session.id()).await.is_none());
    assert!(!session.unload_if_idle().await.unwrap());
    probe.release_close.notify_one();
    within("close", closing).await.unwrap();
    held.release().await;
    env.agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn holds_racing_an_idle_release_never_overlap_it() {
    const ROUNDS: usize = 10;
    let dirs = Dirs::new();
    let probe = Arc::new(LifecycleProbe::default());
    let env = releasable(&dirs, &probe).await;
    for _ in 0..ROUNDS {
        let session = idle_session(&env, &dirs).await;
        let start = Arc::new(tokio::sync::Barrier::new(2));
        let owner = tokio::spawn({
            let (session, start) = (session.clone(), start.clone());
            let (probe, id) = (probe.clone(), session.id().to_owned());
            async move {
                start.wait().await;
                while let Some(hold) = probe.keep_open(&id).await {
                    tokio::task::yield_now().await;
                    assert!(!session.is_unloading(), "a hold overlapped the release");
                    hold.release().await;
                    tokio::task::yield_now().await;
                }
            }
        });
        start.wait().await;
        within("release decision", async {
            while !session.unload_if_idle().await.unwrap() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        within("owner", owner).await.unwrap();
        within("release", session.closed()).await.unwrap();
    }
    env.agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_closed_child_branch_no_longer_refuses_an_idle_release() {
    let dirs = Dirs::new();
    let probe = Arc::new(LifecycleProbe::default());
    let env = releasable(&dirs, &probe).await;
    let session = idle_session(&env, &dirs).await;
    env.model.push(Step::Tool("gate", serde_json::json!({})));
    let child = session
        .branch(
            "main".into(),
            session.sequence("main").unwrap(),
            BranchOptions {
                prompt: "child".into(),
                source: dim_agent_types::BranchSource::Host {
                    operation_id: "child".into(),
                },
                title: None,
            },
        )
        .await
        .unwrap();
    within("gate", env.gate.entered.notified()).await;
    let mut closing = session.line_of(&child).unwrap().close();
    assert!(!session.unload_if_idle().await.unwrap());
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut closing)
            .await
            .is_err(),
        "the child closed before its gate opened"
    );
    env.gate.release.notify_one();
    within("child close", closing).await.unwrap();
    assert!(session.state(&child).unwrap().closed);
    assert_eq!(session.branches().len(), 2);
    within("idle", session.idle("main")).await.unwrap();
    assert!(session.unload_if_idle().await.unwrap());
    within("release", session.closed()).await.unwrap();
    env.agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fault_reported_during_assembly_fails_creation_and_rolls_back() {
    let dirs = Dirs::new();
    let store = Arc::new(MemoryTimelineStore::default());
    let fault = Arc::new(StartupFault::while_assembling());
    let env = env(
        &dirs,
        Options {
            store: Some(store.clone()),
            startup_fault: Some(fault.clone()),
            ..Options::default()
        },
    )
    .await;
    let error = env
        .session(&dirs.dir("work"), "")
        .await
        .err()
        .expect("a fault reported during assembly fails creation");
    assert!(
        matches!(&error, AgentError::Fault { component, .. } if component == "StartupFault"),
        "the creation reply is the reported fault: {error:?}"
    );
    assert!(
        env.agent.sessions().is_empty(),
        "the faulting Session was published"
    );
    let id = fault.session();
    assert!(
        store.session_config(&id).await.unwrap().is_none(),
        "the failed creation left the Session's record"
    );
    env.agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fault_during_a_restore_releases_the_stored_session() {
    let dirs = Dirs::new();
    let store = Arc::new(MemoryTimelineStore::default());
    let cwd = dirs.dir("work");
    store
        .create_session(
            "restored",
            &SessionConfig {
                cwd: cwd.to_string_lossy().into_owned(),
                ..SessionConfig::default()
            },
        )
        .await
        .unwrap();
    let fault = Arc::new(StartupFault::while_assembling());
    let env = env(
        &dirs,
        Options {
            store: Some(store.clone()),
            startup_fault: Some(fault.clone()),
            ..Options::default()
        },
    )
    .await;
    let error = env
        .agent
        .restore_session("restored".into(), Default::default())
        .await
        .err()
        .expect("a fault reported during assembly fails the restore");
    assert!(
        matches!(&error, AgentError::Fault { component, .. } if component == "StartupFault"),
        "the restore reply is the reported fault: {error:?}"
    );
    assert!(env.agent.sessions().is_empty());
    assert!(
        store.session_config("restored").await.unwrap().is_some(),
        "the failed restore rolled back the stored Session"
    );
    env.agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fault_reported_after_publication_closes_the_published_session() {
    let dirs = Dirs::new();
    let fault = Arc::new(StartupFault::after_publication());
    let env = env(
        &dirs,
        Options {
            startup_fault: Some(fault.clone()),
            ..Options::default()
        },
    )
    .await;
    let session = env.session(&dirs.dir("work"), "").await.unwrap();
    within("fault report", fault.reported.notified()).await;
    within("close", session.closed()).await.unwrap();
    assert!(
        matches!(session.failure(), Some(AgentError::Fault { .. })),
        "the Session recorded the fault"
    );
    assert!(env.agent.sessions().is_empty());
    env.agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fault_recorded_before_ready_keeps_the_session_from_publishing() {
    let dirs = Dirs::new();
    let store = Arc::new(MemoryTimelineStore::default());
    let fault = Arc::new(StartupFault::reported_by_hand());
    let env = env(
        &dirs,
        Options {
            store: Some(store.clone()),
            startup_fault: Some(fault.clone()),
            ..Options::default()
        },
    )
    .await;
    let config = SessionConfig {
        cwd: dirs.dir("work").to_string_lossy().into_owned(),
        ..SessionConfig::default()
    };
    let prepared = {
        let (store, config) = (store.clone(), config.clone());
        move |id: String| -> dim_agent_runtime::BoxFuture<'static, Result<()>> {
            let (store, config) = (store.clone(), config.clone());
            Box::pin(async move { store.create_session(&id, &config).await })
        }
    };
    let mut held = dim_agent_runtime::testing::hold_publication("boundary");
    let creating = tokio::spawn({
        let agent = env.agent.agent().clone();
        async move {
            agent
                .create_session(
                    config,
                    CreateSessionOptions::default().prepare("boundary", prepared),
                )
                .await
        }
    });
    within("publication hold", held.arrived()).await;
    fault.lifecycle().report_fault(SessionFault::Fault {
        component: "StartupFault".into(),
        message: "recorded before Ready".into(),
    });
    held.release();
    let error = within("creation", creating)
        .await
        .unwrap()
        .err()
        .expect("a fault recorded before Ready fails creation");
    assert!(
        matches!(&error, AgentError::Fault { component, .. } if component == "StartupFault"),
        "the creation reply is the reported fault: {error:?}"
    );
    assert!(
        env.agent.sessions().is_empty(),
        "the faulting Session was published"
    );
    assert!(
        store.session_config("boundary").await.unwrap().is_none(),
        "the withheld Session left its record"
    );
    env.agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recorded_fault_survives_an_initialization_timeout() {
    let dirs = Dirs::new();
    let hold = Arc::new(BranchHold::default());
    let fault = Arc::new(StartupFault::while_assembling());
    let env = env(
        &dirs,
        Options {
            branch_hold: Some(hold.clone()),
            startup_timeout: Some(Duration::from_millis(300)),
            startup_fault: Some(fault.clone()),
            ..Options::default()
        },
    )
    .await;
    hold.arm();
    let release = release_later(&hold, Duration::from_secs(2));
    let error = within("creation", env.session(&dirs.dir("work"), ""))
        .await
        .err()
        .expect("the held main opening times out");
    release.await.unwrap();
    assert!(
        matches!(&error, AgentError::Fault { component, .. } if component == "StartupFault"),
        "the recorded fault outlives the timeout: {error:?}"
    );
    assert!(env.agent.sessions().is_empty());
    env.agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_storage_fault_still_supersedes_a_component_fault_on_timeout() {
    let dirs = Dirs::new();
    let hold = Arc::new(BranchHold::default());
    let fault = Arc::new(StartupFault::storage_after_component());
    let env = env(
        &dirs,
        Options {
            branch_hold: Some(hold.clone()),
            startup_timeout: Some(Duration::from_millis(300)),
            startup_fault: Some(fault.clone()),
            ..Options::default()
        },
    )
    .await;
    hold.arm();
    let release = release_later(&hold, Duration::from_secs(2));
    let error = within("creation", env.session(&dirs.dir("work"), ""))
        .await
        .err()
        .expect("the held main opening times out");
    release.await.unwrap();
    fn storage(error: &AgentError) -> bool {
        match error {
            AgentError::Storage(_) => true,
            AgentError::Multiple(errors) => errors.iter().any(storage),
            _ => false,
        }
    }
    assert!(
        storage(&error),
        "the storage fault supersedes the component fault: {error:?}"
    );
    assert!(env.agent.sessions().is_empty());
    env.agent.close().await.unwrap();
}

fn release_later(hold: &Arc<BranchHold>, delay: Duration) -> tokio::task::JoinHandle<()> {
    let hold = hold.clone();
    tokio::spawn(async move {
        tokio::time::sleep(delay).await;
        hold.release.notify_one();
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_scope_keep_releases_on_value_error_panic_drop_and_refuses_when_closed() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let dirs = Dirs::new();
    let probe = Arc::new(LifecycleProbe::default());
    let env = releasable(&dirs, &probe).await;
    let session = idle_session(&env, &dirs).await;
    let scope = probe.scope(session.id());
    let row = probe.row(session.id());
    let lifecycle = probe.lifecycle(session.id());

    let session_for_work = session.clone();
    let value = scope
        .keep(&row, move || {
            Box::pin(async move {
                assert!(!session_for_work.unload_if_idle().await.unwrap());
                Ok(serde_json::json!({"kept": 7}))
            })
        })
        .await
        .unwrap();
    assert_eq!(value, serde_json::json!({"kept": 7}));
    drop(
        session
            .pause_if_idle()
            .expect("hold released before return"),
    );

    let session_for_work = session.clone();
    let err = scope
        .keep(&row, move || {
            Box::pin(async move {
                assert!(!session_for_work.unload_if_idle().await.unwrap());
                Err(AgentError::InvalidInput("boom".into()))
            })
        })
        .await
        .unwrap_err();
    assert!(matches!(err, AgentError::InvalidInput(message) if message == "boom"));
    drop(session.pause_if_idle().expect("hold released on error"));

    let panic_task = tokio::spawn({
        let (scope, row, session) = (scope.clone(), row.clone(), session.clone());
        async move {
            let _ = scope
                .keep(&row, move || {
                    Box::pin(async move {
                        assert!(!session.unload_if_idle().await.unwrap());
                        panic!("work panicked inside keep")
                    })
                })
                .await;
        }
    });
    assert!(panic_task.await.unwrap_err().is_panic());
    drop(session.pause_if_idle().expect("hold released on panic"));

    let entered = Arc::new(tokio::sync::Notify::new());
    let entered_work = entered.clone();
    let mut kept = Box::pin(scope.keep(&row, move || {
        Box::pin(async move {
            entered_work.notify_one();
            std::future::pending::<dim_agent_runtime::Result<serde_json::Value>>().await
        })
    }));
    tokio::select! {
        _ = &mut kept => unreachable!("pending keep never finishes"),
        _ = entered.notified() => {}
    }
    assert!(!session.unload_if_idle().await.unwrap());
    drop(kept);
    drop(session.pause_if_idle().expect("hold released on drop"));

    let paused = session.pause_if_idle().expect("idle Session pauses");
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = calls.clone();
    let refused = scope
        .keep(&row, move || {
            calls_ref.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(serde_json::Value::Null) })
        })
        .await
        .unwrap_err();
    assert!(matches!(refused, AgentError::Closed(_)));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    drop(paused);

    let obs = lifecycle
        .observe_fault(&row, Arc::new(|_| Box::pin(async { Ok(()) })))
        .unwrap();
    assert!(session.unload_if_idle().await.unwrap());
    within("release", session.closed()).await.unwrap();
    let _ = lifecycle.release(obs).await;

    let calls_ref = calls.clone();
    let refused = scope
        .keep(&row, move || {
            calls_ref.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(serde_json::Value::Null) })
        })
        .await
        .unwrap_err();
    assert!(matches!(refused, AgentError::Closed(_)));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    env.agent.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bridge_call_interruption_releases_session_scope_keep_while_caller_row_stays_alive() {
    use rutis::host::CtxHost;
    use rutis_bridge::session::{
        Connection, Dispatch, Endpoint, HostDispatch, Reply, Value as RpcValue, host_key,
        host_key_in, settle,
    };
    use rutis_bridge::{LocalId, PeerId, Session as BridgeSession};
    use serde_json::json;
    use std::sync::Mutex;

    struct RemoteRuntime {
        target: Mutex<Option<String>>,
    }
    impl Dispatch for RemoteRuntime {
        fn invoke(&self, _: &Connection, _: &str, method: &str, args: RpcValue) -> Reply {
            match method {
                "mount" => Ok(RpcValue::Data(json!({
                    "services": {},
                    "features": ["rows.v2", "hosts", "leaf"],
                    "plugins": null,
                }))),
                "rows.schema" => Ok(RpcValue::Data(json!({
                    "inject": ["sessionScope"],
                    "optional": [],
                    "provides": {},
                }))),
                "hosts.provide" => {
                    let list = args.json()?;
                    let name = list[0].as_str().unwrap_or_default();
                    if let Some(label) = list.get(2).and_then(|value| value.as_str()) {
                        *self.target.lock().unwrap() = Some(format!("host:{name}\0{label}"));
                    }
                    Ok(RpcValue::Undefined)
                }
                _ => Ok(RpcValue::Undefined),
            }
        }
    }

    let dirs = Dirs::new();
    let probe = Arc::new(LifecycleProbe::default());
    let env = releasable(&dirs, &probe).await;
    let session = idle_session(&env, &dirs).await;
    let row = probe.row(session.id());
    row.provide(LocalId(PeerId::new("dim-host").unwrap()))
        .unwrap();
    let diagnostics = session.diagnostics().unwrap();
    let scope_plugin = diagnostics
        .plugins
        .iter()
        .find(|plugin| plugin.name == "SessionScope")
        .expect("SessionScope runs in the Session group");
    let session_group = scope_plugin
        .parent
        .expect("SessionScope runs inside a Session group");
    let session_instance = diagnostics
        .plugins
        .iter()
        .find(|plugin| plugin.id == session_group)
        .expect("Session group")
        .instance;
    let dispatch = row
        .get_at::<dyn HostDispatch>(&host_key_in("sessionScope", session_instance))
        .expect("sessionScope exports a generated HostDispatch");
    if row.get_at(&host_key("sessionScope")).is_none() {
        row.provide_at::<dyn HostDispatch>(host_key("sessionScope"), dispatch)
            .unwrap();
    }

    let (host_channel, remote_channel) = rutis_bridge::memory::pair();
    let remote_runtime = Arc::new(RemoteRuntime {
        target: Mutex::new(None),
    });
    let mut remote_endpoint = Endpoint::rust(PeerId::new("remote-runtime").unwrap());
    remote_endpoint.capabilities.push("runtime".into());
    let remote_conn =
        Connection::open(remote_channel, remote_runtime.clone(), remote_endpoint).unwrap();

    let (greeted, remote_ready) = tokio::join!(
        BridgeSession::handshake(&row, host_channel),
        remote_conn.ready()
    );
    remote_ready.unwrap();
    let greeted = greeted.unwrap();
    let bridge_handle = greeted.handle();
    let bridge_fiber = row.plugin(greeted);
    (&bridge_fiber).await.unwrap();

    let remote_row = bridge_handle.run("worker", json!({})).unwrap();
    remote_row.loaded().await.unwrap();
    let target = remote_runtime
        .target
        .lock()
        .unwrap()
        .clone()
        .expect("bridge leased sessionScope for the remote row");

    let entered = Arc::new(tokio::sync::Notify::new());
    let entered_cb = entered.clone();
    let future_ref = remote_conn
        .invoke_async(
            &target,
            "keep",
            RpcValue::List(vec![RpcValue::callback(move |_| {
                entered_cb.notify_one();
                Ok(RpcValue::future(std::future::pending()))
            })]),
        )
        .await
        .unwrap();
    let awaiting = tokio::spawn(settle(future_ref));
    within("bridge keep enters callback", entered.notified()).await;
    assert!(
        !session.unload_if_idle().await.unwrap(),
        "in-flight bridge keep blocks idle unload"
    );

    awaiting.abort();
    let _ = awaiting.await;

    let described = settle(
        remote_conn
            .invoke_async(&target, "describe", RpcValue::List(vec![]))
            .await
            .unwrap(),
    )
    .await
    .expect("calling row stays alive after interrupting one keep call")
    .json()
    .unwrap();
    assert_eq!(described["sessionId"], session.id());

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if session.unload_if_idle().await.unwrap() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "bridge call interruption must release the Session hold while the row stays alive"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    within("session closed", session.closed()).await.unwrap();
    drop(remote_row);
    drop(remote_conn);
    env.agent.close().await.unwrap();
}
