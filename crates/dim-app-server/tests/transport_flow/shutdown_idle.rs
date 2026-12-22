use super::*;

struct ActivationOwner {
    activity: rutis::host::Key<dim_app_server::ProcessActivity>,
    captured: Arc<std::sync::OnceLock<Arc<dim_app_server::ProcessActivity>>>,
    context: Arc<std::sync::OnceLock<rutis::Ctx>>,
}

impl rutis::host::DynPlugin for ActivationOwner {
    fn name(&self) -> &str {
        "ActivationOwner"
    }
    fn injects(&self) -> Vec<rutis::host::TypeKey> {
        vec![self.activity.erase()]
    }
    fn apply<'a>(
        &'a self,
        ctx: &'a rutis::Ctx,
    ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
        Box::pin(async move {
            let activity = ctx.require_at(&self.activity)?;
            let _ = self.captured.set(activity);
            let _ = self.context.set(ctx.clone());
            Ok(rutis::host::Effect::Done)
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn process_activity_activation_is_shared_by_the_native_binding_and_the_named_face() {
    let captured = Arc::new(std::sync::OnceLock::new());
    let context = Arc::new(std::sync::OnceLock::new());
    let (server, _) = launch_with(Arc::new(MockTools), ServerConfig::default(), {
        let captured = captured.clone();
        let context = context.clone();
        move |builder| {
            builder.plugin(move |names| {
                Ok(Box::new(ActivationOwner {
                    activity: names.key()?,
                    captured: captured.clone(),
                    context: context.clone(),
                }) as Box<dyn rutis::host::DynPlugin>)
            });
        }
    })
    .await;
    let activity = captured.get().unwrap().clone();
    assert!(activity.activated().await, "the served host has published");
    let by_name: bool = rutis_bridge::session::call_service(
        context.get().unwrap(),
        "processActivity",
        "activated",
        (),
    )
    .await
    .unwrap();
    assert_eq!(by_name, activity.activated().await);
    server.shutdown();
    server.join().await.unwrap();
    assert!(
        !activity.activated().await,
        "host shutdown ends the observation"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_shutdown_is_refused_for_process_work_and_accepted_once_the_first_session_idles() {
    let captured = Arc::new(std::sync::OnceLock::new());
    let context = Arc::new(std::sync::OnceLock::new());
    let (server, _) = launch_with(Arc::new(MockTools), ServerConfig::default(), {
        let captured = captured.clone();
        let context = context.clone();
        move |builder| {
            builder.plugin(move |names| {
                Ok(Box::new(ActivationOwner {
                    activity: names.key()?,
                    captured: captured.clone(),
                    context: context.clone(),
                }) as Box<dyn rutis::host::DynPlugin>)
            });
        }
    })
    .await;
    let activity = captured.get().unwrap().clone();
    let owner_ctx = context.get().unwrap().clone();
    let (entered_tx1, entered_rx1) = tokio::sync::oneshot::channel();
    let (release_tx1, release_rx1) = tokio::sync::oneshot::channel::<()>();
    let first = {
        let activity = activity.clone();
        let owner_ctx = owner_ctx.clone();
        tokio::spawn(async move {
            activity
                .keep(&owner_ctx, move || {
                    Box::pin(async move {
                        let _ = entered_tx1.send(());
                        let _ = release_rx1.await;
                        Ok(json!("first"))
                    })
                })
                .await
        })
    };
    let (entered_tx2, entered_rx2) = tokio::sync::oneshot::channel();
    let (release_tx2, release_rx2) = tokio::sync::oneshot::channel::<()>();
    let second = {
        let activity = activity.clone();
        let owner_ctx = owner_ctx.clone();
        tokio::spawn(async move {
            activity
                .keep(&owner_ctx, move || {
                    Box::pin(async move {
                        let _ = entered_tx2.send(());
                        let _ = release_rx2.await;
                        Ok(json!("second"))
                    })
                })
                .await
        })
    };
    entered_rx1.await.unwrap();
    entered_rx2.await.unwrap();
    assert_eq!(activity.holds(), 2);
    let mut client = Client::new_version(&server, false, 3).await;
    assert_eq!(
        client.rpc("daemon.ping", json!({})).await["result"]["sessions"],
        0
    );
    let mut release_first_tx = Some(release_tx1);
    let mut first_task = Some(first);
    for release_first in [false, true] {
        if release_first {
            let _ = release_first_tx.take().unwrap().send(());
            assert_eq!(
                first_task.take().unwrap().await.unwrap().unwrap(),
                json!("first")
            );
            assert_eq!(activity.holds(), 1);
        }
        let refused = client.rpc("daemon.shutdown", json!({"ifIdle":true})).await;
        assert_eq!(
            refused["error"]["data"]["appError"], "daemon_busy",
            "{refused}"
        );
        assert_ok(&client.rpc("daemon.ping", json!({})).await);
    }
    let _ = release_tx2.send(());
    assert_eq!(second.await.unwrap().unwrap(), json!("second"));
    assert_eq!(activity.holds(), 0);
    let created = client.rpc("session.create", create(json!([]))).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":sid,"branchId":"main"}))
            .await,
    );
    assert_ok(&client.rpc("daemon.shutdown", json!({"ifIdle":true})).await);
    assert_eq!(server.join().await.unwrap(), ShutdownReason::Graceful);
    let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ran_work = ran.clone();
    let after = activity
        .keep(&owner_ctx, move || {
            Box::pin(async move {
                ran_work.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(json!(true))
            })
        })
        .await;
    assert!(
        matches!(
            after,
            Err(dim_app_server::ProcessActivityError::Paused { .. })
        ),
        "completed shutdown stays closed: {after:?}"
    );
    assert!(!ran.load(std::sync::atomic::Ordering::SeqCst));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_shutdown_is_refused_while_another_client_uses_the_daemon() {
    let server = launch(Arc::new(MockTools), ServerConfig::default()).await;
    let path = server.unix_path.clone().unwrap();
    let mut requester = Client::new_version(&server, false, 3).await;
    assert!(
        requester
            .features
            .as_array()
            .unwrap()
            .contains(&json!("daemon.shutdown.ifIdle")),
        "{}",
        requester.features
    );
    let mut other = Client::new_version(&server, false, 3).await;
    let refused = requester
        .rpc("daemon.shutdown", json!({"ifIdle":true}))
        .await;
    assert_eq!(
        refused["error"]["data"]["appError"], "daemon_busy",
        "{refused}"
    );
    assert_eq!(refused["error"]["data"]["connections"], 1, "{refused}");
    assert_eq!(refused["error"]["data"]["attachedSessions"], 0, "{refused}");
    assert_eq!(refused["error"]["data"]["running"], 0, "{refused}");
    assert_ok(&other.rpc("daemon.ping", json!({})).await);

    let created = other.rpc("session.create", create(json!([]))).await;
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(&other.rpc("session.attach", json!({"sessionId":sid})).await);
    let refused = requester
        .rpc("daemon.shutdown", json!({"ifIdle":true}))
        .await;
    assert_eq!(
        refused["error"]["data"]["appError"], "daemon_busy",
        "{refused}"
    );
    assert_eq!(refused["error"]["data"]["attachedSessions"], 1, "{refused}");

    assert_ok(&other.rpc("session.detach", json!({"sessionId":sid})).await);
    drop(other);
    let deadline = tokio::time::Instant::now() + FLOW_GUARD;
    loop {
        let ping = requester.rpc("daemon.ping", json!({})).await;
        if ping["result"]["connections"] == json!(1) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the other connection never left: {ping}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_ok(
        &requester
            .rpc("session.attach", json!({"sessionId":sid}))
            .await,
    );
    let refused = requester
        .rpc("daemon.shutdown", json!({"ifIdle":true}))
        .await;
    assert_eq!(
        refused["error"]["data"]["appError"], "daemon_busy",
        "{refused}"
    );
    assert_eq!(refused["error"]["data"]["connections"], 0, "{refused}");
    assert_eq!(refused["error"]["data"]["attachedSessions"], 1, "{refused}");

    assert_ok(
        &requester
            .rpc("session.detach", json!({"sessionId":sid}))
            .await,
    );
    assert_ok(&requester.rpc("daemon.shutdown", json!({})).await);
    assert_eq!(server.join().await.unwrap(), ShutdownReason::Graceful);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_shutdown_is_refused_while_a_turn_runs() {
    let server = launch(Arc::new(MockTools), ServerConfig::default()).await;
    let mut owner = Client::new_version(&server, false, 3).await;
    let created = owner.rpc("session.create", create(json!(["wait"]))).await;
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(&owner.rpc("session.attach", json!({"sessionId":sid})).await);
    assert_ok(
        &owner
            .rpc(
                "session.submit",
                json!({"sessionId":sid,"branchId":"main","text":"tool:wait {\"millis\":3000,\"text\":\"done\"}"}),
            )
            .await,
    );
    drop(owner);

    let mut requester = Client::new_version(&server, false, 3).await;
    let settled = tokio::time::Instant::now() + FLOW_GUARD;
    loop {
        let ping = requester.rpc("daemon.ping", json!({})).await;
        if ping["result"]["connections"] == json!(1) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < settled,
            "the owner connection never left: {ping}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let deadline = tokio::time::Instant::now() + FLOW_GUARD;
    loop {
        let listed = requester.rpc("session.summaries", json!({})).await;
        if listed["result"][0]["running"] == json!(true) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the turn never started: {listed}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let refused = requester
        .rpc("daemon.shutdown", json!({"ifIdle":true}))
        .await;
    assert_eq!(
        refused["error"]["data"]["appError"], "daemon_busy",
        "{refused}"
    );
    assert_eq!(refused["error"]["data"]["running"], 1, "{refused}");
    assert_eq!(refused["error"]["data"]["connections"], 0, "{refused}");
    assert_eq!(refused["error"]["data"]["attachedSessions"], 0, "{refused}");

    server.shutdown();
    let _ = tokio::time::timeout(FLOW_GUARD, server.join())
        .await
        .expect("a refused idle shutdown does not prevent cleanup");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_shutdown_stops_an_idle_daemon() {
    let server = launch(Arc::new(MockTools), ServerConfig::default()).await;
    let path = server.unix_path.clone().unwrap();
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create(json!([]))).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":sid,"branchId":"main"}))
            .await,
    );
    assert_ok(&client.rpc("daemon.shutdown", json!({"ifIdle":true})).await);
    assert_eq!(server.join().await.unwrap(), ShutdownReason::Graceful);
    assert!(!path.exists());
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_plain_shutdown_ignores_other_connections() {
    let server = launch(Arc::new(MockTools), ServerConfig::default()).await;
    let mut requester = Client::new_version(&server, false, 3).await;
    let mut other = Client::new_version(&server, false, 3).await;
    assert_ok(&other.rpc("daemon.ping", json!({})).await);
    assert_ok(&requester.rpc("daemon.shutdown", json!({})).await);
    assert_eq!(server.join().await.unwrap(), ShutdownReason::Graceful);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn process_activity_keep_releases_on_value_error_panic_drop_and_row_unload() {
    let captured = Arc::new(std::sync::OnceLock::new());
    let context = Arc::new(std::sync::OnceLock::new());
    let (server, _) = launch_with(Arc::new(MockTools), ServerConfig::default(), {
        let captured = captured.clone();
        let context = context.clone();
        move |builder| {
            builder.plugin(move |names| {
                Ok(Box::new(ActivationOwner {
                    activity: names.key()?,
                    captured: captured.clone(),
                    context: context.clone(),
                }) as Box<dyn rutis::host::DynPlugin>)
            });
        }
    })
    .await;
    let activity = captured.get().unwrap().clone();
    let owner_ctx = context.get().unwrap().clone();
    assert_eq!(activity.holds(), 0);

    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let ok_task = {
        let activity = activity.clone();
        let owner_ctx = owner_ctx.clone();
        tokio::spawn(async move {
            activity
                .keep(&owner_ctx, move || {
                    Box::pin(async move {
                        let _ = entered_tx.send(());
                        let _ = release_rx.await;
                        Ok(json!({"kept": 1}))
                    })
                })
                .await
        })
    };
    entered_rx.await.unwrap();
    assert_eq!(activity.holds(), 1);
    let _ = release_tx.send(());
    assert_eq!(ok_task.await.unwrap().unwrap(), json!({"kept": 1}));
    assert_eq!(activity.holds(), 0);

    let err = activity
        .keep(&owner_ctx, || {
            Box::pin(async {
                Err(dim_app_server::ProcessActivityError::WorkFailed {
                    message: "boom".into(),
                    cause_code: Some("custom".into()),
                    cause_data: Some(json!({"detail": 1})),
                })
            })
        })
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        dim_app_server::ProcessActivityError::WorkFailed { .. }
    ));
    assert_eq!(activity.holds(), 0);

    let panicked = {
        let activity = activity.clone();
        let owner_ctx = owner_ctx.clone();
        tokio::spawn(async move {
            let _ = activity
                .keep(&owner_ctx, || {
                    Box::pin(async {
                        panic!("work panicked");
                    })
                })
                .await;
        })
    }
    .await;
    assert!(panicked.unwrap_err().is_panic());
    assert_eq!(activity.holds(), 0);

    {
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let mut drop_fut = Box::pin(activity.keep(&owner_ctx, move || {
            Box::pin(async move {
                let _ = entered_tx.send(());
                std::future::pending::<()>().await;
                Ok(json!(null))
            })
        }));
        tokio::select! {
            _ = &mut drop_fut => panic!("pending keep completed"),
            res = entered_rx => res.unwrap(),
        }
        assert_eq!(activity.holds(), 1);
    }
    assert_eq!(activity.holds(), 0);

    struct EphemeralRow(Arc<std::sync::OnceLock<rutis::Ctx>>);
    impl rutis::Plugin for EphemeralRow {
        type Deps = ();
        fn name(&self) -> &str {
            "EphemeralKeepRow"
        }
        async fn apply(&self, ctx: &rutis::Ctx, (): ()) -> rutis::Result {
            let _ = self.0.set(ctx.clone());
            Ok(())
        }
    }
    let row_ctx_slot = Arc::new(std::sync::OnceLock::new());
    let row_view = owner_ctx.plugin(EphemeralRow(row_ctx_slot.clone()));
    (&row_view).await.unwrap();
    let row_ctx = row_ctx_slot.get().unwrap().clone();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let unload_task = {
        let activity = activity.clone();
        tokio::spawn(async move {
            activity
                .keep(&row_ctx, move || {
                    Box::pin(async move {
                        let _ = entered_tx.send(());
                        std::future::pending::<()>().await;
                        Ok(json!(null))
                    })
                })
                .await
        })
    };
    entered_rx.await.unwrap();
    assert_eq!(activity.holds(), 1);
    row_view.shutdown().await.unwrap();
    assert!(matches!(
        unload_task.await.unwrap(),
        Err(dim_app_server::ProcessActivityError::Cancelled { .. })
    ));
    assert_eq!(activity.holds(), 0);

    server.shutdown();
    assert_eq!(server.join().await.unwrap(), ShutdownReason::Graceful);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn process_activity_keep_and_idle_shutdown_are_mutually_exclusive() {
    let captured = Arc::new(std::sync::OnceLock::new());
    let context = Arc::new(std::sync::OnceLock::new());
    let (server, _) = launch_with(Arc::new(MockTools), ServerConfig::default(), {
        let captured = captured.clone();
        let context = context.clone();
        move |builder| {
            builder.plugin(move |names| {
                Ok(Box::new(ActivationOwner {
                    activity: names.key()?,
                    captured: captured.clone(),
                    context: context.clone(),
                }) as Box<dyn rutis::host::DynPlugin>)
            });
        }
    })
    .await;
    let activity = captured.get().unwrap().clone();
    let owner_ctx = context.get().unwrap().clone();
    let mut client = Client::new_version(&server, false, 3).await;

    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let work_task = {
        let activity = activity.clone();
        let owner_ctx = owner_ctx.clone();
        tokio::spawn(async move {
            activity
                .keep(&owner_ctx, move || {
                    Box::pin(async move {
                        let _ = entered_tx.send(());
                        let _ = release_rx.await;
                        Ok(json!("done"))
                    })
                })
                .await
        })
    };
    entered_rx.await.unwrap();
    let busy = client.rpc("daemon.shutdown", json!({"ifIdle": true})).await;
    assert_eq!(busy["error"]["data"]["appError"], "daemon_busy", "{busy}");
    let _ = release_tx.send(());
    assert_eq!(work_task.await.unwrap().unwrap(), json!("done"));
    assert_eq!(activity.holds(), 0);

    assert_ok(&client.rpc("daemon.shutdown", json!({"ifIdle": true})).await);
    let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ran_work = ran.clone();
    let refused = activity
        .keep(&owner_ctx, move || {
            Box::pin(async move {
                ran_work.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(json!("should_not_run"))
            })
        })
        .await;
    assert!(
        matches!(
            refused,
            Err(dim_app_server::ProcessActivityError::Paused { .. })
        ),
        "idle shutdown must pause admission before returning: {refused:?}"
    );
    assert!(!ran.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(server.join().await.unwrap(), ShutdownReason::Graceful);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn process_activity_and_reserved_methods_wire_parity() {
    let captured = Arc::new(std::sync::OnceLock::new());
    let context = Arc::new(std::sync::OnceLock::new());
    let (server, _) = launch_with(Arc::new(MockTools), ServerConfig::default(), {
        let captured = captured.clone();
        let context = context.clone();
        move |builder| {
            builder.plugin(move |names| {
                Ok(Box::new(ActivationOwner {
                    activity: names.key()?,
                    captured: captured.clone(),
                    context: context.clone(),
                }) as Box<dyn rutis::host::DynPlugin>)
            });
        }
    })
    .await;
    let ctx = context.get().unwrap();
    let activity = captured.get().unwrap().clone();

    let holds: usize = rutis_bridge::session::call_service(ctx, "processActivity", "holds", ())
        .await
        .unwrap();
    assert_eq!(holds, 0);

    let reserved_err = rutis_bridge::session::call_service::<()>(
        ctx,
        "reservedMethods",
        "check",
        (dim_agent_capabilities::methods::ReservedMethodsRequest {
            namespace: "daemon.custom".into(),
            declarations: vec![dim_agent_capabilities::methods::ReservedMethod {
                name: "daemon.custom.read".into(),
                mutating: false,
                notifications: vec![],
            }],
        },),
    )
    .await
    .unwrap_err();
    assert_eq!(reserved_err.code(), Some("reserved"));

    let (first, second) = tokio::join!(
        rutis_bridge::session::call_service::<dim_app_server::ShutdownReply>(
            ctx,
            "processActivity",
            "shutdown",
            (dim_app_server::ShutdownRequest { force: false },),
        ),
        rutis_bridge::session::call_service::<dim_app_server::ShutdownReply>(
            ctx,
            "processActivity",
            "shutdown",
            (dim_app_server::ShutdownRequest { force: false },),
        ),
    );
    let (reply, conflict) = match (first, second) {
        (Ok(reply), Err(conflict)) | (Err(conflict), Ok(reply)) => (reply, conflict),
        (Ok(_), Ok(_)) => panic!("two shutdown requests must not both succeed"),
        (Err(first), Err(second)) => {
            panic!("one shutdown request must succeed: {first:?} {second:?}")
        }
    };
    assert_eq!(conflict.code(), Some("conflict"));
    activity.closing().await;

    assert_eq!(server.join().await.unwrap(), ShutdownReason::Graceful);
    assert!(reply.success);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn process_activity_keep_typed_returns_typed_value_and_borrows_caller_state() {
    let captured = Arc::new(std::sync::OnceLock::new());
    let context = Arc::new(std::sync::OnceLock::new());
    let (server, _) = launch_with(Arc::new(MockTools), ServerConfig::default(), {
        let captured = captured.clone();
        let context = context.clone();
        move |builder| {
            builder.plugin(move |names| {
                Ok(Box::new(ActivationOwner {
                    activity: names.key()?,
                    captured: captured.clone(),
                    context: context.clone(),
                }) as Box<dyn rutis::host::DynPlugin>)
            });
        }
    })
    .await;
    let activity = captured.get().unwrap().clone();
    let owner_ctx = context.get().unwrap().clone();

    let mut visited = Vec::new();
    let answer: Result<usize, &'static str> =
        dim_app_server::ProcessActivity::keep_typed(&activity, &owner_ctx, || async {
            assert_eq!(activity.holds(), 1);
            visited.push("entered");
            Ok(42)
        })
        .await
        .unwrap();
    assert_eq!(answer, Ok(42));
    assert_eq!(visited, vec!["entered"]);
    assert_eq!(activity.holds(), 0);

    let err_answer: Result<usize, &'static str> =
        dim_app_server::ProcessActivity::keep_typed(&activity, &owner_ctx, || async {
            Err("domain_error")
        })
        .await
        .unwrap();
    assert_eq!(err_answer, Err("domain_error"));
    assert_eq!(activity.holds(), 0);

    server.shutdown();
    assert_eq!(server.join().await.unwrap(), ShutdownReason::Graceful);

    let mut ran_after_shutdown = false;
    let paused = dim_app_server::ProcessActivity::keep_typed(&activity, &owner_ctx, || async {
        ran_after_shutdown = true;
        7usize
    })
    .await;
    assert!(matches!(
        paused,
        Err(dim_app_server::ProcessActivityError::Paused { .. })
    ));
    assert!(!ran_after_shutdown);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_shutdown_refuses_a_held_session_and_proceeds_for_a_faulted_session() {
    #[derive(Clone)]
    struct CapturedSession {
        scope: Arc<dim_agent_runtime::SessionScope>,
        lifecycle: Arc<dim_agent_runtime::SessionLifecycle>,
        ctx: rutis::Ctx,
    }
    struct SessionProbe {
        scope: rutis::host::Key<dim_agent_runtime::SessionScope>,
        lifecycle: rutis::host::Key<dim_agent_runtime::SessionLifecycle>,
        captured: Arc<std::sync::Mutex<Option<CapturedSession>>>,
    }
    impl rutis::host::DynPlugin for SessionProbe {
        fn name(&self) -> &str {
            "test.session-idle-probe"
        }
        fn injects(&self) -> Vec<rutis::host::TypeKey> {
            vec![self.scope.erase(), self.lifecycle.erase()]
        }
        fn apply<'a>(
            &'a self,
            ctx: &'a rutis::Ctx,
        ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
            Box::pin(async move {
                let scope = ctx.require_at(&self.scope)?;
                let lifecycle = ctx.require_at(&self.lifecycle)?;
                *self.captured.lock().unwrap() = Some(CapturedSession {
                    scope,
                    lifecycle,
                    ctx: ctx.clone(),
                });
                Ok(rutis::host::Effect::Done)
            })
        }
    }

    let captured = Arc::new(std::sync::Mutex::new(None));
    let (server, _) = launch_with(Arc::new(MockTools), ServerConfig::default(), {
        let captured = captured.clone();
        move |builder| {
            let captured = captured.clone();
            builder.feature(dim_agent_runtime::Feature::new("SessionIdleProbe").session(
                "SessionIdleProbe",
                move |names| {
                    Ok(Box::new(SessionProbe {
                        scope: names.key()?,
                        lifecycle: names.key()?,
                        captured: captured.clone(),
                    }))
                },
            ));
        }
    })
    .await;

    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create(json!([]))).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &client
            .rpc(
                "session.idle",
                json!({"sessionId": sid, "branchId": "main"}),
            )
            .await,
    );

    let CapturedSession {
        scope,
        lifecycle,
        ctx: session_ctx,
    } = captured
        .lock()
        .unwrap()
        .clone()
        .expect("SessionIdleProbe applied");

    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let hold_task = {
        let scope = scope.clone();
        let session_ctx = session_ctx.clone();
        tokio::spawn(async move {
            scope
                .keep(&session_ctx, move || {
                    Box::pin(async move {
                        let _ = entered_tx.send(());
                        let _ = release_rx.await;
                        Ok(json!("held"))
                    })
                })
                .await
        })
    };
    entered_rx.await.unwrap();
    let refused = client.rpc("daemon.shutdown", json!({"ifIdle": true})).await;
    assert_eq!(
        refused["error"]["data"]["appError"], "daemon_busy",
        "{refused}"
    );
    assert_eq!(refused["error"]["data"]["running"], 1, "{refused}");
    let _ = release_tx.send(());
    assert_eq!(hold_task.await.unwrap().unwrap(), json!("held"));

    lifecycle.report_fault(dim_agent_runtime::SessionFault::from(
        dim_agent_runtime::AgentError::fault("test", "faulted session"),
    ));
    assert_ok(&client.rpc("daemon.shutdown", json!({"ifIdle": true})).await);
    assert_eq!(server.join().await.unwrap(), ShutdownReason::Graceful);
}

#[tokio::test]
async fn a_reported_fault_stops_a_running_session_counting_as_in_use_before_its_close_starts() {
    let (server, agent) = launch_with(Arc::new(MockTools), ServerConfig::default(), |_| {}).await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client.rpc("session.create", create(json!([]))).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();

    let session = agent.get_session(&sid).unwrap();
    session
        .line("main")
        .unwrap()
        .context()
        .interrupt("probe".into())
        .unwrap();
    assert_eq!(
        session.in_use(),
        Some(dim_agent_runtime::InUse::Running),
        "the interrupt tail keeps the branch running"
    );
    agent.routed_session(&sid).unwrap().scope().report_fault(
        dim_agent_runtime::SessionFault::from(dim_agent_runtime::AgentError::fault(
            "test",
            "faulted session",
        )),
    );
    assert!(session.failure().is_some());
    assert!(
        !session.is_closing(),
        "the supervisor has not started the close"
    );
    assert_eq!(session.in_use(), None);

    assert_ok(&client.rpc("daemon.shutdown", json!({"ifIdle": true})).await);
    assert_eq!(server.join().await.unwrap(), ShutdownReason::Graceful);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn drain_shutdown_validates_flags_and_stops_immediately_with_idle_attached_clients() {
    let server = launch(Arc::new(MockTools), ServerConfig::default()).await;
    let mut attached = Client::new_version(&server, false, 3).await;
    assert!(
        attached
            .features
            .as_array()
            .unwrap()
            .contains(&json!("daemon.shutdown.drain")),
        "{}",
        attached.features
    );
    let created = attached.rpc("session.create", create(json!([]))).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &attached
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );

    let mut requester = Client::new_version(&server, false, 3).await;
    for bad in [
        json!({"drain": true, "ifIdle": true}),
        json!({"drain": true, "force": true}),
        json!({"drainTimeoutMs": 1000}),
    ] {
        let reply = requester.rpc("daemon.shutdown", bad.clone()).await;
        assert_eq!(reply["error"]["code"], -32602, "{bad} -> {reply}");
    }

    assert_ok(
        &requester
            .rpc(
                "daemon.shutdown",
                json!({"drain": true, "drainTimeoutMs": 5000}),
            )
            .await,
    );
    assert_eq!(server.join().await.unwrap(), ShutdownReason::Graceful);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn drain_shutdown_refuses_new_work_and_waits_for_a_running_turn_to_finish() {
    let server = launch(Arc::new(MockTools), ServerConfig::default()).await;
    let mut viewer = Client::new_version(&server, false, 3).await;
    let created = viewer.rpc("session.create", create(json!(["wait"]))).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &viewer
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );
    assert_ok(
        &viewer
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": "tool:wait {\"millis\":600,\"text\":\"finished\"}"}),
            )
            .await,
    );

    let mut requester = Client::new_version(&server, false, 3).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let listed = requester.rpc("session.summaries", json!({})).await;
        if listed["result"][0]["running"] == json!(true) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the turn never started: {listed}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let drain_id = requester
        .send(
            "daemon.shutdown",
            json!({"drain": true, "drainTimeoutMs": 10000}),
        )
        .await;

    let admitted_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let rejected = viewer
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": "late"}),
            )
            .await;
        if rejected["error"]["data"]["appError"] == "daemon_draining" {
            break;
        }
        assert!(
            tokio::time::Instant::now() < admitted_deadline,
            "drain did not start rejecting submits: {rejected}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let new_session = viewer.rpc("session.create", create(json!([]))).await;
    assert_eq!(
        new_session["error"]["data"]["appError"], "daemon_draining",
        "{new_session}"
    );

    let second_drain = viewer.rpc("daemon.shutdown", json!({"drain": true})).await;
    assert_eq!(second_drain["error"]["code"], -32602, "{second_drain}");

    let newcomer = tokio::net::UnixStream::connect(server.unix_path.as_ref().unwrap())
        .await
        .unwrap();
    let (read, mut write) = tokio::io::split(newcomer);
    let mut lines = tokio::io::BufReader::new(read).lines();
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    write
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"hello\",\"params\":{\"protocolVersion\":3,\"clientKind\":\"cli\",\"clientName\":\"late\"}}\n",
        )
        .await
        .unwrap();
    write.flush().await.unwrap();
    let hello_reply: Value =
        serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(
        hello_reply["error"]["data"]["appError"], "daemon_draining",
        "{hello_reply}"
    );

    loop {
        let value = viewer.notice("session.event").await;
        if value["params"]["event"]["type"] == "turn"
            && value["params"]["event"]["name"] == "end"
            && value["params"]["event"]["data"]["status"] == "completed"
        {
            break;
        }
        if value["params"]["event"]["type"] == "model"
            && value["params"]["event"]["name"] == "response"
            && value["params"]["event"]["data"]["content"]
                .as_str()
                .is_some_and(|text| text.contains("finished"))
        {
            break;
        }
    }

    let drain_reply = requester.response(drain_id).await;
    assert_ok(&drain_reply);
    assert_eq!(server.join().await.unwrap(), ShutdownReason::Graceful);
}

#[derive(Clone, Default)]
struct InterruptibleHold {
    entered: Arc<tokio::sync::Notify>,
}
impl ToolDriver for InterruptibleHold {
    fn definitions(&self) -> Vec<ToolDefinition> {
        let mut definitions = MockTools.definitions();
        definitions.push(ToolDefinition {
            risk: Some("session".into()),
            ..dim_agent_capabilities::tool_registry::definition(
                "hold",
                "Signal that the call started, then wait until cancelled",
                json!({"type":"object","additionalProperties":false,"properties":{}}),
            )
        });
        definitions
    }
    fn execute(
        &self,
        call: ToolCall,
        context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        if call.name != "hold" {
            return MockTools.execute(call, context, cancel);
        }
        let entered = self.entered.clone();
        Box::pin(async move {
            entered.notify_one();
            cancel.cancelled().await;
            Err(dim_agent_capabilities::host::HostError::Cancelled(
                "Wait cancelled".into(),
            ))
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn drain_shutdown_interrupts_gracefully_after_deadline_with_complete_facts() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("store.sqlite");
    let config = ServerConfig {
        database_path: Some(db.clone()),
        ..ServerConfig::default()
    };
    let tools = InterruptibleHold::default();
    let server = launch(Arc::new(tools.clone()), config.clone()).await;
    let mut viewer = Client::new_version(&server, false, 3).await;
    let created = viewer
        .rpc(
            "session.create",
            json!({
                "cwd": std::env::temp_dir(),
                "tools": ["wait", "hold"],
                "permissionPolicy": {"allowedTools": ["echo", "wait", "hold"]},
            }),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &viewer
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );
    assert_ok(
        &viewer
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": "tool:hold {}"}),
            )
            .await,
    );
    settled("the held tool starts", tools.entered.notified()).await;

    let mut requester = Client::new_version(&server, false, 3).await;
    let started = tokio::time::Instant::now();
    assert_ok(
        &requester
            .rpc(
                "daemon.shutdown",
                json!({"drain": true, "drainTimeoutMs": 150}),
            )
            .await,
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "drain should settle after its deadline instead of waiting for the held tool"
    );
    assert_eq!(server.join().await.unwrap(), ShutdownReason::Graceful);

    let reopened = launch(Arc::new(MockTools), config).await;
    let mut after = Client::new_version(&reopened, false, 3).await;
    let history = after
        .rpc(
            "session.history",
            json!({"sessionId": sid, "branchId": "main"}),
        )
        .await;
    assert_ok(&history);
    let events = history["result"]["events"].as_array().unwrap();
    assert!(
        events.iter().any(|event| {
            event["type"] == "turn"
                && event["name"] == "end"
                && event["data"]["status"] == "cancelled"
        }),
        "expected a cancelled turn/end fact after drain timeout: {events:?}"
    );
    assert_ok(&after.rpc("daemon.shutdown", json!({})).await);
    assert_eq!(reopened.join().await.unwrap(), ShutdownReason::Graceful);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forced_shutdown_cuts_an_active_drain_short_without_deadlocking() {
    let server = launch(Arc::new(MockTools), ServerConfig::default()).await;
    let mut viewer = Client::new_version(&server, false, 3).await;
    let created = viewer.rpc("session.create", create(json!(["wait"]))).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &viewer
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );
    assert_ok(
        &viewer
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": "tool:wait {\"millis\":60000,\"text\":\"never\"}"}),
            )
            .await,
    );

    let mut drainer = Client::new_version(&server, false, 3).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let listed = drainer.rpc("session.summaries", json!({})).await;
        if listed["result"][0]["running"] == json!(true) {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "{listed}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let _drain_id = drainer
        .send(
            "daemon.shutdown",
            json!({"drain": true, "drainTimeoutMs": 60000}),
        )
        .await;
    let admitted = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let rejected = viewer.rpc("session.create", create(json!([]))).await;
        if rejected["error"]["data"]["appError"] == "daemon_draining" {
            break;
        }
        assert!(tokio::time::Instant::now() < admitted, "{rejected}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    assert_ok(&viewer.rpc("daemon.shutdown", json!({"force": true})).await);
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(10), server.join())
            .await
            .expect("forced shutdown must not deadlock an active drain")
            .unwrap(),
        ShutdownReason::Forced
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_shutdown_and_drain_do_not_emit_session_closed_to_attached_clients() {
    for params in [json!({}), json!({"drain": true, "drainTimeoutMs": 5000})] {
        let server = launch(Arc::new(MockTools), ServerConfig::default()).await;
        let mut viewer = Client::new_version(&server, false, 3).await;
        let created = viewer.rpc("session.create", create(json!([]))).await;
        assert_ok(&created);
        let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
        assert_ok(
            &viewer
                .rpc("session.attach", json!({"sessionId": sid}))
                .await,
        );
        let mut stopper = Client::new_version(&server, false, 3).await;
        let reply = stopper.rpc("daemon.shutdown", params.clone()).await;
        assert_ok(&reply);
        assert_eq!(server.join().await.unwrap(), ShutdownReason::Graceful);
        let mut received = std::mem::take(&mut viewer.notices);
        if let Transport::Unix(stream) = &mut viewer.transport {
            loop {
                let mut line = String::new();
                match tokio::time::timeout(Duration::from_secs(5), stream.read_line(&mut line))
                    .await
                    .expect("attached viewer must reach EOF on daemon shutdown")
                    .unwrap()
                {
                    0 => break,
                    _ => received.push(serde_json::from_str(&line).unwrap()),
                }
            }
        }
        assert!(
            !received
                .iter()
                .any(|frame| frame["method"] == "session.closed"),
            "daemon.shutdown {params} must not emit session.closed to attached clients: {received:?}"
        );
    }

    for (wait_ms, drain_ms) in [(200_u64, 5_000_u64), (60_000_u64, 150_u64)] {
        let server = launch(Arc::new(MockTools), ServerConfig::default()).await;
        let mut viewer = Client::new_version(&server, false, 3).await;
        let created = viewer.rpc("session.create", create(json!(["wait"]))).await;
        assert_ok(&created);
        let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
        assert_ok(
            &viewer
                .rpc("session.attach", json!({"sessionId": sid}))
                .await,
        );
        assert_ok(
            &viewer
                .rpc(
                    "session.submit",
                    json!({"sessionId": sid, "branchId": "main", "text": format!("tool:wait {{\"millis\":{wait_ms},\"text\":\"finished\"}}")}),
                )
                .await,
        );
        let mut drainer = Client::new_version(&server, false, 3).await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let listed = drainer.rpc("session.summaries", json!({})).await;
            if listed["result"][0]["running"] == json!(true) {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "{listed}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let drain_id = drainer
            .send(
                "daemon.shutdown",
                json!({"drain": true, "drainTimeoutMs": drain_ms}),
            )
            .await;
        assert_ok(&drainer.response(drain_id).await);
        assert_eq!(server.join().await.unwrap(), ShutdownReason::Graceful);
        let mut received = std::mem::take(&mut viewer.notices);
        if let Transport::Unix(stream) = &mut viewer.transport {
            loop {
                let mut line = String::new();
                match tokio::time::timeout(Duration::from_secs(5), stream.read_line(&mut line))
                    .await
                    .expect("attached viewer must reach EOF after drained shutdown")
                    .unwrap()
                {
                    0 => break,
                    _ => received.push(serde_json::from_str(&line).unwrap()),
                }
            }
        }
        assert!(
            !received
                .iter()
                .any(|frame| frame["method"] == "session.closed"),
            "drained daemon.shutdown (wait={wait_ms}, drain={drain_ms}) must not emit session.closed: {received:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn drain_shutdown_aborts_when_requester_disconnects_and_leaves_daemon_open() {
    let server = launch(Arc::new(MockTools), ServerConfig::default()).await;
    let mut viewer = Client::new_version(&server, false, 3).await;
    let created = viewer.rpc("session.create", create(json!(["wait"]))).await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &viewer
            .rpc("session.attach", json!({"sessionId": sid}))
            .await,
    );
    assert_ok(
        &viewer
            .rpc(
                "session.submit",
                json!({"sessionId": sid, "branchId": "main", "text": "tool:wait {\"millis\":800,\"text\":\"survived\"}"}),
            )
            .await,
    );

    let mut drainer = Client::new_version(&server, false, 3).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let listed = drainer.rpc("session.summaries", json!({})).await;
        if listed["result"][0]["running"] == json!(true) {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "{listed}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let _drain_id = drainer
        .send(
            "daemon.shutdown",
            json!({"drain": true, "drainTimeoutMs": 30000}),
        )
        .await;
    let admitted = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let rejected = viewer.rpc("session.create", create(json!([]))).await;
        if rejected["error"]["data"]["appError"] == "daemon_draining" {
            break;
        }
        assert!(tokio::time::Instant::now() < admitted, "{rejected}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    drop(drainer);

    let reopened = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let created = viewer.rpc("session.create", create(json!([]))).await;
        if created.get("result").is_some() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < reopened,
            "drain did not abort after requester disconnected: {created}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let mut newcomer = Client::new_version(&server, false, 3).await;
    assert_ok(&newcomer.rpc("daemon.ping", json!({})).await);

    loop {
        let value = viewer.notice("session.event").await;
        if value["params"]["event"]["type"] == "turn" && value["params"]["event"]["name"] == "end" {
            assert_eq!(
                value["params"]["event"]["data"]["status"], "completed",
                "{value}"
            );
            break;
        }
    }

    assert_ok(&newcomer.rpc("daemon.shutdown", json!({})).await);
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(10), server.join())
            .await
            .expect("daemon should shut down cleanly after aborted drain")
            .unwrap(),
        ShutdownReason::Graceful
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn faulted_session_still_emits_session_closed_after_shutdown_is_requested() {
    let faulted_entered = Arc::new(tokio::sync::Notify::new());
    let faulted_release = Arc::new(tokio::sync::Notify::new());
    let gate_entered = Arc::new(tokio::sync::Notify::new());
    let gate_release = Arc::new(tokio::sync::Notify::new());
    let session_count = Arc::new(AtomicUsize::new(0));
    struct CloseGate {
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    }
    impl rutis::host::DynPlugin for CloseGate {
        fn name(&self) -> &str {
            "test.session-close-gate"
        }
        fn apply<'a>(
            &'a self,
            ctx: &'a rutis::Ctx,
        ) -> rutis::host::BoxFuture<'a, rutis::Result<rutis::host::Effect>> {
            let entered = self.entered.clone();
            let release = self.release.clone();
            Box::pin(async move {
                ctx.effect(move || async move {
                    entered.notify_waiters();
                    release.notified().await;
                    Ok(())
                })?;
                Ok(rutis::host::Effect::Done)
            })
        }
    }

    let (server, agent) = launch_with(Arc::new(MockTools), ServerConfig::default(), {
        let faulted_entered = faulted_entered.clone();
        let faulted_release = faulted_release.clone();
        let gate_entered = gate_entered.clone();
        let gate_release = gate_release.clone();
        let session_count = session_count.clone();
        move |builder| {
            let faulted_entered = faulted_entered.clone();
            let faulted_release = faulted_release.clone();
            let gate_entered = gate_entered.clone();
            let gate_release = gate_release.clone();
            let session_count = session_count.clone();
            builder.feature(dim_agent_runtime::Feature::new("CloseGate").session(
                "CloseGate",
                move |_| {
                    let index = session_count.fetch_add(1, Ordering::SeqCst);
                    let (entered, release) = if index == 0 {
                        (faulted_entered.clone(), faulted_release.clone())
                    } else {
                        (gate_entered.clone(), gate_release.clone())
                    };
                    Ok(Box::new(CloseGate { entered, release }))
                },
            ));
        }
    })
    .await;

    let mut viewer = Client::new_version(&server, false, 3).await;
    let created = viewer.rpc("session.create", create(json!([]))).await;
    assert_ok(&created);
    let sid_faulted = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &viewer
            .rpc("session.attach", json!({"sessionId": sid_faulted}))
            .await,
    );

    let gate_agent = viewer.rpc("agent.create", json!({})).await;
    assert_ok(&gate_agent);
    let mut gate_params = create(json!([]));
    gate_params["agentId"] = gate_agent["result"]["agentId"].clone();
    let created_gate = viewer.rpc("session.create", gate_params).await;
    assert_ok(&created_gate);

    let entered_faulted = faulted_entered.notified();
    agent
        .routed_session(&sid_faulted)
        .unwrap()
        .scope()
        .report_fault(dim_agent_runtime::SessionFault::from(
            dim_agent_runtime::AgentError::fault("test", "faulted during drain"),
        ));
    settled("faulted session entered close", entered_faulted).await;

    let entered_gate = gate_entered.notified();
    let mut stopper = Client::new_version(&server, false, 3).await;
    let shutdown_id = stopper
        .send(
            "daemon.shutdown",
            json!({"drain": true, "drainTimeoutMs": 5000}),
        )
        .await;
    settled("shutdown entered settle_all gate", entered_gate).await;

    faulted_release.notify_waiters();
    let closed = settled("session.closed notice", viewer.notice("session.closed")).await;
    assert_eq!(closed["params"]["sessionId"], sid_faulted);
    assert_eq!(closed["params"]["reason"], "Session failed");

    gate_release.notify_waiters();
    assert_ok(&stopper.response(shutdown_id).await);
    assert_eq!(server.join().await.unwrap(), ShutdownReason::Graceful);
}
