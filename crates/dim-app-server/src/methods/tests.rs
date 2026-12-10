use super::*;
use dim_agent_capabilities::methods::{Handler, Interruption, MethodCall};
use dim_agent_runtime::{Modules, Names, names::register, register_part, wait_active};
use rutis::Plugin;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, ErrorKind, Key, TypeKey};
use rutis_loader::{Layer, LoaderPlugin, Patch};
use serde_json::json;
use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

struct Owner {
    name: &'static str,
    namespace: &'static str,
    declarations: Vec<MethodDecl>,
    handler: Handler,
    methods: Key<ManagementMethods>,
}
impl Owner {
    fn new(
        names: &Names<'_>,
        name: &'static str,
        namespace: &'static str,
        declarations: &[&str],
    ) -> rutis::Result<Self> {
        Ok(Self {
            name,
            namespace,
            declarations: declarations
                .iter()
                .map(|method| decl(method, Interruption::Drain))
                .collect(),
            handler: Arc::new(|_, _, _| Box::pin(async { Ok(json!({})) })),
            methods: names.key()?,
        })
    }
}
impl DynPlugin for Owner {
    fn name(&self) -> &str {
        self.name
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.methods.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let methods = ctx.require_at(&self.methods)?;
            ManagementMethods::register_handler(
                &methods,
                ctx,
                self.namespace,
                self.declarations.clone(),
                self.handler.clone(),
            )?;
            Ok(Effect::Done)
        })
    }
}

struct Missing;
struct Waiting {
    missing: Key<Missing>,
    methods: Key<ManagementMethods>,
}
impl Waiting {
    fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            missing: names.key()?,
            methods: names.key()?,
        })
    }
}
impl DynPlugin for Waiting {
    fn name(&self) -> &str {
        "Waiting"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.missing.erase(), self.methods.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let methods = ctx.require_at(&self.methods)?;
            ManagementMethods::register_handler(
                &methods,
                ctx,
                "pending",
                vec![decl("pending.read", Interruption::Drain)],
                Arc::new(|_, _, _| Box::pin(async { Ok(json!({})) })),
            )?;
            Ok(Effect::Done)
        })
    }
}

struct Broken;
impl Plugin for Broken {
    type Deps = ();
    fn name(&self) -> &str {
        "Broken"
    }
    async fn apply(&self, _: &Ctx, (): ()) -> rutis::Result {
        Err(rutis::Error::from(ErrorKind::PluginFailed(
            "broken owner".into(),
        )))
    }
}

fn part<P: DynPlugin + 'static>(
    builtins: &mut Modules,
    make: impl Fn(&Names<'_>) -> rutis::Result<P> + Send + Sync + 'static,
) -> String {
    register_part(builtins, &catalog(), move |names| {
        Ok(Box::new(make(names)?))
    })
    .unwrap()
}
fn catalog() -> dim_agent_runtime::names::ServiceCatalog {
    let mut catalog = dim_agent_runtime::names::catalog();
    register::<Missing>(&mut catalog, None);
    register::<ManagementMethods>(&mut catalog, None);
    catalog
}
fn decl(name: &str, interruption: Interruption) -> MethodDecl {
    MethodDecl::new(name, false, interruption)
}
fn rejected(result: Result<Accepted, RpcError>) -> String {
    result.err().unwrap().data.unwrap().app_error
}

struct Assembly {
    root: Ctx,
    loader: Loader,
    table: Arc<ManagementMethods>,
}
impl Assembly {
    async fn new(rows: impl FnOnce(&mut Modules) -> Vec<Value>) -> Self {
        let root = Ctx::root().unwrap();
        let mut builtins = Modules::new();
        let table = register_part(&mut builtins, &catalog(), |names| {
            Ok(Box::new(ManagementMethodsPlugin::new(names)?))
        })
        .unwrap();
        let rows = std::iter::once(row(table))
            .chain(rows(&mut builtins))
            .collect();
        let plugin = LoaderPlugin::new(builtins, Default::default());
        let loader = plugin.handle();
        let view = root.plugin(plugin);
        wait_active(
            &root,
            &[view],
            Duration::from_secs(5),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let assembly = Layer::new(
            "assembly",
            vec![Patch {
                insert: Some(rows),
                ..Default::default()
            }],
        );
        loader.reconcile(vec![assembly], None).await.unwrap();
        let table = root
            .get::<ManagementMethods>()
            .expect("the management table is active");
        Self {
            root,
            loader,
            table,
        }
    }
    fn dispatch(&self, method: &str, entry: &CancellationToken) -> Result<Accepted, RpcError> {
        ManagementMethods::call(
            &self.table,
            method.into(),
            json!({}),
            None,
            entry.clone(),
            |_| {},
        )
    }
    fn listed(&self) -> Vec<String> {
        self.table
            .listed()
            .into_iter()
            .map(|decl| decl.name)
            .collect()
    }
    async fn state(&self, row: &str, state: FiberState) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !matches!(
                self.loader.get(row).map(|entry| entry.status),
                Some(EntryStatus::Running(snapshot)) if snapshot.state == state
            ) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{row} did not reach {state:?}"));
    }
}
fn row(name: String) -> Value {
    json!({"id": name, "name": name})
}
fn disabled(name: String) -> Value {
    json!({"id": name, "name": name, "disabled": true})
}

#[derive(Default)]
struct State {
    generation: AtomicUsize,
    committed: AtomicUsize,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
    cancelled: tokio::sync::Notify,
    cancelled_count: AtomicUsize,
    fail_again: std::sync::atomic::AtomicBool,
}
struct Fixture {
    state: Arc<State>,
    methods: Key<ManagementMethods>,
}
impl Fixture {
    fn new(names: &Names<'_>, state: Arc<State>) -> rutis::Result<Self> {
        Ok(Self {
            state,
            methods: names.key()?,
        })
    }
}
impl DynPlugin for Fixture {
    fn name(&self) -> &str {
        "Fixture"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.methods.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let methods = ctx.require_at(&self.methods)?;
            let state = self.state.clone();
            let generation = state.generation.fetch_add(1, Ordering::SeqCst);
            if generation > 0 && state.fail_again.load(Ordering::SeqCst) {
                return Err(rutis::Error::from(ErrorKind::PluginFailed(
                    "fixture fails again".into(),
                )));
            }
            ManagementMethods::register_handler(
                &methods,
                ctx,
                "fixture",
                vec![
                    decl("fixture.write", Interruption::Drain),
                    decl("fixture.wait", Interruption::Report),
                    decl("fixture.read", Interruption::Drain),
                ],
                Arc::new(move |MethodCall { method, .. }, cancel, _| {
                    let state = state.clone();
                    Box::pin(async move {
                        if method == "fixture.write" {
                            state.entered.notify_one();
                            state.release.notified().await;
                            assert!(cancel.is_cancelled());
                            state.committed.fetch_add(1, Ordering::SeqCst);
                        } else if method == "fixture.wait" {
                            state.entered.notify_one();
                            cancel.cancelled().await;
                            state.cancelled_count.fetch_add(1, Ordering::SeqCst);
                            state.cancelled.notify_one();
                        }
                        Ok(json!(generation))
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provider_reload_interrupts_report_calls_and_waits_for_drain_calls() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let state = Arc::new(State::default());
        let fixture = state.clone();
        let assembly = Assembly::new(|builtins| {
            vec![row(part(builtins, move |names| {
                Fixture::new(names, fixture.clone())
            }))]
        })
        .await;
        assembly.state("Fixture", FiberState::Active).await;
        let entry = CancellationToken::new();
        let write = assembly.dispatch("fixture.write", &entry).unwrap();
        state.entered.notified().await;
        let wait = assembly.dispatch("fixture.wait", &entry).unwrap();
        state.entered.notified().await;
        let loader = assembly.loader.clone();
        let restart = tokio::spawn(async move { loader.restart("Fixture").await.unwrap() });
        let interrupted = wait.reply.await.unwrap().unwrap_err();
        assert_eq!(interrupted.data.unwrap().app_error, "operation_interrupted");
        assert!(interrupted.message.contains("may already have committed"));
        state.cancelled.notified().await;
        assert!(
            !restart.is_finished(),
            "an accepted drain call holds its provider's unload"
        );
        assert_eq!(
            rejected(assembly.dispatch("fixture.read", &entry)),
            "service_reloading"
        );
        state.release.notify_one();
        assert_eq!(write.reply.await.unwrap().unwrap(), json!(0));
        restart.await.unwrap();
        assembly.state("Fixture", FiberState::Active).await;
        assert_eq!(state.committed.load(Ordering::SeqCst), 1);
        assert_eq!(
            assembly
                .dispatch("fixture.read", &entry)
                .unwrap()
                .reply
                .await
                .unwrap()
                .unwrap(),
            json!(1)
        );
        assembly.root.shutdown().await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_caller_unload_interrupts_report_calls_and_an_inactive_provider_is_isolated() {
    let state = Arc::new(State::default());
    let fixture = state.clone();
    let assembly = Assembly::new(|builtins| {
        vec![
            row(part(builtins, move |names| {
                Fixture::new(names, fixture.clone())
            })),
            row(part(builtins, Waiting::new)),
            row(part(builtins, |_| Ok(Broken))),
            disabled(part(builtins, |names| {
                Owner::new(names, "Off", "off", &["off.read"])
            })),
            row(part(builtins, |names| {
                Owner::new(names, "Other", "other", &["other.read"])
            })),
            json!({"id": "Unresolvable", "name": "unregistered"}),
        ]
    })
    .await;
    assembly.state("Waiting", FiberState::Pending).await;
    assembly.state("Broken", FiberState::Failed).await;
    assembly.state("Other", FiberState::Active).await;
    assembly.state("Fixture", FiberState::Active).await;
    assert!(matches!(
        assembly
            .loader
            .get("Unresolvable")
            .map(|entry| entry.status),
        Some(EntryStatus::Unresolved(_))
    ));
    let entry = CancellationToken::new();
    for method in [
        "pending.read",
        "broken.read",
        "unresolvable.read",
        "off.read",
        "absent.read",
    ] {
        assert_eq!(
            rejected(assembly.dispatch(method, &entry)),
            "unknown_method",
            "{method}"
        );
    }
    assembly
        .dispatch("other.read", &entry)
        .unwrap()
        .reply
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        assembly.listed(),
        [
            "fixture.read",
            "fixture.wait",
            "fixture.write",
            "other.read"
        ]
    );
    let entry = CancellationToken::new();
    let wait = assembly.dispatch("fixture.wait", &entry).unwrap();
    state.entered.notified().await;
    entry.cancel();
    assert_eq!(
        wait.reply
            .await
            .unwrap()
            .unwrap_err()
            .data
            .unwrap()
            .app_error,
        "operation_interrupted"
    );
    let _ = wait.settled.await;
    assert_eq!(state.cancelled_count.load(Ordering::SeqCst), 1);
    state.fail_again.store(true, Ordering::SeqCst);
    let _ = assembly.loader.restart("Fixture").await;
    assembly.state("Fixture", FiberState::Failed).await;
    let error = assembly.dispatch("fixture.read", &entry).err().unwrap();
    assert_eq!(error.code, -32000);
    assert_eq!(error.data.unwrap().app_error, "service_unavailable");
    assembly.root.shutdown().await.unwrap();
}

#[tokio::test]
async fn namespace_validation_and_nested_ownership_follow_the_longest_provided_namespace() {
    let root = Ctx::root().unwrap();
    let table = root.plugin(ManagementMethodsPlugin { table: Key::of() });
    let cancellation = CancellationToken::new();
    wait_active(&root, &[table], Duration::from_secs(5), &cancellation)
        .await
        .unwrap();
    for namespace in [
        "hello.nested",
        "daemon.extra",
        "agent.extra",
        "approval.extra",
        "session",
        "session.event",
        "session.goal",
        "session.mcp.extra",
        "session.mcp.app.widget",
        "session.mcp.app.call",
        "session.mcp.app",
        "session.create.extra",
    ] {
        let read = format!("{namespace}.read");
        let catalog = catalog();
        let names = Names::check(&catalog, &[], None);
        let invalid =
            root.plugin(Owner::new(&names, "Owner", namespace, &[read.as_str()]).unwrap());
        assert!(
            wait_active(&root, &[invalid], Duration::from_secs(5), &cancellation)
                .await
                .is_err(),
            "{namespace}"
        );
    }
    root.shutdown().await.unwrap();

    let parent = |names: &Names<'_>| {
        Owner::new(
            names,
            "Parent",
            "fixture",
            &["fixture.read", "fixture.nested.read"],
        )
    };
    let child =
        |names: &Names<'_>| Owner::new(names, "Child", "fixture.nested", &["fixture.nested.other"]);
    let entry = CancellationToken::new();
    for child_enabled in [true, false] {
        let assembly = Assembly::new(|builtins| {
            let child = part(builtins, child);
            vec![
                row(part(builtins, parent)),
                if child_enabled {
                    row(child)
                } else {
                    disabled(child)
                },
            ]
        })
        .await;
        assembly.state("Parent", FiberState::Active).await;
        assembly
            .dispatch("fixture.read", &entry)
            .unwrap()
            .reply
            .await
            .unwrap()
            .unwrap();
        if child_enabled {
            assembly.state("Child", FiberState::Active).await;
            assert_eq!(
                rejected(assembly.dispatch("fixture.nested.read", &entry)),
                "unknown_method"
            );
            assembly
                .dispatch("fixture.nested.other", &entry)
                .unwrap()
                .reply
                .await
                .unwrap()
                .unwrap();
            assert_eq!(assembly.listed(), ["fixture.nested.other", "fixture.read"]);
        } else {
            assembly
                .dispatch("fixture.nested.read", &entry)
                .unwrap()
                .reply
                .await
                .unwrap()
                .unwrap();
            assert_eq!(assembly.listed(), ["fixture.nested.read", "fixture.read"]);
            assert_eq!(
                rejected(assembly.dispatch("fixture.nested.other", &entry)),
                "unknown_method"
            );
        }
        let long = format!("fixture.{}read", "a.".repeat(1 << 17));
        for method in [
            "fixture.Read",
            "fixture..read",
            "fixture.read.",
            long.as_str(),
        ] {
            assert_eq!(
                rejected(assembly.dispatch(method, &entry)),
                "unknown_method"
            );
        }
        assembly.root.shutdown().await.unwrap();
    }
}

fn reserved_request(
    namespace: &str,
    name: &str,
    notification: &str,
) -> dim_agent_capabilities::methods::ReservedMethodsRequest {
    dim_agent_capabilities::methods::ReservedMethodsRequest {
        namespace: namespace.into(),
        declarations: vec![dim_agent_capabilities::methods::ReservedMethod {
            name: name.into(),
            mutating: false,
            notifications: vec![notification.into()],
        }],
    }
}

#[test]
fn both_checks_refuse_a_built_in_notification_name() {
    let with = |name: &str, notification: &str| {
        vec![MethodDecl {
            notifications: vec![notification.into()],
            ..decl(name, Interruption::Drain)
        }]
    };
    let error = ManagementMethods::check()(
        "management",
        &with("management.read", "management.progress"),
    )
    .expect_err("the management table refuses a built-in notification");
    assert!(
        error
            .to_string()
            .contains("Invalid management contribution")
    );
    ManagementMethods::check()("management", &with("management.read", "management.changed"))
        .expect("a name of its own is fine");

    let reserved = reserved_for_sessions();
    let error = reserved
        .check(reserved_request(
            "session.event",
            "session.event.read",
            "session.event",
        ))
        .expect_err("the Session table refuses a built-in notification");
    assert!(
        error
            .to_string()
            .contains("invalid Session namespace session.event")
    );
    reserved
        .check(reserved_request(
            "session.event",
            "session.event.read",
            "session.event.read",
        ))
        .expect("a name of its own is fine");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn management_methods_face_supports_registration_progress_cancellation_and_closing() {
    use dim_agent_capabilities::methods::{
        DirectReply, ForeignMethodCall, ForeignMethodReply, MethodRegistrationError,
    };

    let assembly = Assembly::new(|_| vec![]).await;
    let owner_ctx_slot = Arc::new(std::sync::OnceLock::new());
    struct ProbeOwner(Arc<std::sync::OnceLock<Ctx>>);
    impl Plugin for ProbeOwner {
        type Deps = ();
        fn name(&self) -> &str {
            "ProbeOwner"
        }
        async fn apply(&self, ctx: &Ctx, (): ()) -> rutis::Result {
            let _ = self.0.set(ctx.clone());
            Ok(())
        }
    }
    let owner_view = assembly.root.plugin(ProbeOwner(owner_ctx_slot.clone()));
    (&owner_view).await.unwrap();
    let owner_ctx = owner_ctx_slot.get().unwrap().clone();

    let reserved_err = assembly
        .table
        .register(
            &owner_ctx,
            "daemon.extra".into(),
            vec![MethodDecl {
                name: "daemon.extra.read".into(),
                mutating: false,
                interruption: Interruption::Report,
                progress: false,
                notifications: vec![],
            }],
            |_| {
                Box::pin(async {
                    Ok(ForeignMethodReply::Value {
                        kind: DirectReply::Value,
                        value: json!({}),
                    })
                })
            },
        )
        .unwrap_err();
    assert!(matches!(
        reserved_err,
        MethodRegistrationError::Reserved { .. }
    ));

    let invalid_err = assembly
        .table
        .register(
            &owner_ctx,
            "BadNamespace".into(),
            vec![MethodDecl {
                name: "BadNamespace.read".into(),
                mutating: false,
                interruption: Interruption::Report,
                progress: false,
                notifications: vec![],
            }],
            |_| {
                Box::pin(async {
                    Ok(ForeignMethodReply::Value {
                        kind: DirectReply::Value,
                        value: json!({}),
                    })
                })
            },
        )
        .unwrap_err();
    assert!(matches!(
        invalid_err,
        MethodRegistrationError::Invalid { .. }
    ));

    let table = assembly.table.clone();
    let entered = Arc::new(tokio::sync::Notify::new());
    let entered_cb = entered.clone();
    assembly
        .table
        .register(
            &owner_ctx,
            "probe".into(),
            vec![
                MethodDecl {
                    name: "probe.echo".into(),
                    mutating: false,
                    interruption: Interruption::Drain,
                    progress: true,
                    notifications: vec![],
                },
                MethodDecl {
                    name: "probe.wait".into(),
                    mutating: false,
                    interruption: Interruption::Report,
                    progress: false,
                    notifications: vec![],
                },
            ],
            move |call: ForeignMethodCall| {
                let table = table.clone();
                let entered = entered_cb.clone();
                Box::pin(async move {
                    if call.method == "probe.wait" {
                        entered.notify_one();
                        let cancelled = table.cancelled(call.call_id).await;
                        return Ok(ForeignMethodReply::Value {
                            kind: DirectReply::Value,
                            value: json!({"cancelled": cancelled}),
                        });
                    }
                    table.progress(call.call_id.clone(), json!({"step": 1}));
                    Ok(ForeignMethodReply::Value {
                        kind: DirectReply::Value,
                        value: json!({"echo": call.params}),
                    })
                })
            },
        )
        .unwrap();

    let dup_err = assembly
        .table
        .register(
            &owner_ctx,
            "probe".into(),
            vec![MethodDecl {
                name: "probe.other".into(),
                mutating: false,
                interruption: Interruption::Drain,
                progress: false,
                notifications: vec![],
            }],
            |_| {
                Box::pin(async {
                    Ok(ForeignMethodReply::Value {
                        kind: DirectReply::Value,
                        value: json!({}),
                    })
                })
            },
        )
        .unwrap_err();
    assert!(matches!(dup_err, MethodRegistrationError::Duplicate { .. }));

    assert!(assembly.table.holds("probe.echo"));
    assert!(!assembly.table.holds("other.missing"));
    assert_eq!(assembly.listed(), ["probe.echo", "probe.wait"]);

    let progress_seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let progress_sink = progress_seen.clone();
    let accepted = ManagementMethods::call(
        &assembly.table,
        "probe.echo".into(),
        json!({"hi": true}),
        None,
        CancellationToken::new(),
        move |value| progress_sink.lock().unwrap().push(value),
    )
    .unwrap();
    let reply = accepted.reply.await.unwrap().unwrap();
    assert_eq!(reply, json!({"echo": {"hi": true}}));
    let _ = accepted.settled.await;
    assert_eq!(*progress_seen.lock().unwrap(), vec![json!({"step": 1})]);

    let cancel = CancellationToken::new();
    let wait = ManagementMethods::call(
        &assembly.table,
        "probe.wait".into(),
        json!({}),
        None,
        cancel.clone(),
        |_| {},
    )
    .unwrap();
    entered.notified().await;
    cancel.cancel();
    let wait_err = wait.reply.await.unwrap().unwrap_err();
    assert_eq!(wait_err.data.unwrap().app_error, "operation_interrupted");
    let _ = wait.settled.await;

    owner_view.shutdown().await.unwrap();
    assert!(assembly.listed().is_empty());

    let table_ref = assembly.table.clone();
    assembly.root.shutdown().await.unwrap();
    let closed_err = table_ref
        .register(
            &owner_ctx,
            "afterclose".into(),
            vec![MethodDecl {
                name: "afterclose.read".into(),
                mutating: false,
                interruption: Interruption::Drain,
                progress: false,
                notifications: vec![],
            }],
            |_| {
                Box::pin(async {
                    Ok(ForeignMethodReply::Value {
                        kind: DirectReply::Value,
                        value: json!({}),
                    })
                })
            },
        )
        .unwrap_err();
    assert!(matches!(closed_err, MethodRegistrationError::Closed { .. }));
    assert_eq!(
        rejected(ManagementMethods::call(
            &table_ref,
            "probe.echo".into(),
            json!({}),
            None,
            CancellationToken::new(),
            |_| {},
        )),
        "service_reloading"
    );
}
