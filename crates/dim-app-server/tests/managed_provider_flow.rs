use dim_agent_capabilities::host::{ModelProtocol, cancelled_on};
use dim_app_server::provider::account::{
    AccountError, AccountFuture, AccountOperations, AvailabilityReply, CatalogReply,
    CredentialReply, CredentialRequest, DimAccount, RejectedRequest, TitleReply, TitleRequest,
};
use dim_app_server::provider::managed_provider::{
    AccountSnapshot, AccountView, CredentialLease, LeaseOwner, ManagedCatalog, ManagedError,
    ManagedFuture, ManagedProvider, ManagedProviderBinding, ManagedProviders,
    ManagedProvidersPlugin, ProviderDescriptor, WebSearchHit, WebSearchRequest, WebSearchResponse,
    management::{
        BrowserLogin, BrowserLoginBegin, DeviceLogin, LoginBegin, LoginState,
        ManagedBrowserLoginComplete, ManagedLoginAttempt, Usage,
    },
    owner_key,
};
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, FiberState, TypeKey};
use rutis::{Ctx, Plugin};
use rutis_bridge::session::{
    Error as BridgeError, HostDispatch, Value as RpcValue, host_key, settle,
};
use serde_json::{Value as Json, json};
use std::sync::{
    Arc, Mutex, OnceLock, Weak,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tokio::sync::{Notify, watch};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Leases {
    issued: Mutex<Vec<String>>,
    released: Mutex<Vec<String>>,
}
impl LeaseOwner for Leases {
    fn release(&self, lease_id: &str) {
        self.released.lock().unwrap().push(lease_id.into());
    }
}

#[derive(Default)]
struct Fixture {
    leases: Arc<Leases>,
    entered: AtomicUsize,
    resume: Notify,
    quiesced: AtomicBool,
    malformed: Mutex<Option<&'static str>>,
    settled: AtomicUsize,
    recovered_generation: Mutex<u64>,
    searches: Mutex<Vec<WebSearchRequest>>,
    search_entered: Notify,
    search_cancelled: Notify,
    pause_status: AtomicBool,
    status_entered: Notify,
    status_resume: Notify,
    pause_observe: AtomicBool,
    observe_entered: Notify,
    observe_resume: Notify,
    empty_catalog: AtomicBool,
    catalog_size: AtomicUsize,
    service_tier: Mutex<Option<dim_app_server::provider::model_catalog::ModelServiceTier>>,
    watch: Mutex<Option<watch::Sender<Option<bool>>>>,
    status_reads: AtomicUsize,
    completed_attempt: AtomicBool,
}
fn account(generation: u64) -> AccountSnapshot {
    AccountSnapshot {
        credential_epoch: "epoch".into(),
        generation,
        account: Some(AccountView {
            issuer: "https://accounts.example".into(),
            subject: "subject".into(),
            uid: None,
            email: None,
            name: None,
            granted_scopes: vec![],
        }),
    }
}
impl Fixture {
    fn lease(&self, generation: u64) -> CredentialLease {
        let mut issued = self.leases.issued.lock().unwrap();
        let id = format!("lease-{}", issued.len());
        issued.push(id.clone());
        let owner: Weak<dyn LeaseOwner> = Arc::downgrade(&self.leases) as Weak<Leases>;
        let malformed = *self.malformed.lock().unwrap();
        let mut account = account(generation);
        if malformed == Some("signed-out") {
            account.account = None;
        }
        let base_url = match malformed {
            Some("scheme") => "file:///private",
            Some("userinfo") => "http://user:secret@localhost/v1",
            Some("query") => "http://localhost/v1?token=x",
            _ => "http://localhost/v1",
        };
        let headers = match malformed {
            Some("header") => [("X-Inject".into(), "a\r\nHost: evil".into())].into(),
            _ => Default::default(),
        };
        let bearer = if malformed == Some("bearer") {
            ""
        } else {
            "private-fixture-token"
        };
        CredentialLease::new(
            account,
            ModelProtocol::OpenaiCompatible,
            base_url.into(),
            headers,
            bearer.into(),
            id,
            owner,
        )
    }
    fn issue(self: &Arc<Self>, generation: u64) -> ManagedFuture<CredentialLease> {
        let owner = self.clone();
        let task = tokio::spawn(async move {
            owner.entered.fetch_add(1, Ordering::SeqCst);
            owner.resume.notified().await;
            Ok(owner.lease(generation))
        });
        Box::pin(async move { task.await.unwrap() })
    }
}
struct Provider(Arc<Fixture>);
fn unused<T: Send + 'static>() -> ManagedFuture<T> {
    Box::pin(async { Err(ManagedError::InvalidInput) })
}
impl ManagedProvider for Provider {
    fn providers(&self) -> Vec<ProviderDescriptor> {
        vec![ProviderDescriptor {
            provider_id: "fixture".into(),
            display_name: "Fixture".into(),
            login_methods: vec!["device".into()],
            default_directory: None,
        }]
    }
    fn status(&self, _: &str) -> ManagedFuture<AccountSnapshot> {
        self.0.status_reads.fetch_add(1, Ordering::SeqCst);
        let fixture = self.0.clone();
        Box::pin(async move {
            if fixture.pause_status.swap(false, Ordering::SeqCst) {
                fixture.status_entered.notify_one();
                fixture.status_resume.notified().await;
            }
            Ok(account(1))
        })
    }
    fn subscribe_account(&self) -> watch::Receiver<Option<bool>> {
        self.0
            .watch
            .lock()
            .unwrap()
            .get_or_insert_with(|| watch::channel(Some(true)).0)
            .subscribe()
    }
    fn observe_account(&self, _: &str) -> ManagedFuture<()> {
        let fixture = self.0.clone();
        Box::pin(async move {
            if fixture.pause_observe.swap(false, Ordering::SeqCst) {
                fixture.observe_entered.notify_one();
                fixture.observe_resume.notified().await;
            }
            Ok(())
        })
    }
    fn recover(&self, _: &str) -> ManagedFuture<AccountSnapshot> {
        unused()
    }
    fn begin_browser(&self, _: BrowserLoginBegin) -> ManagedFuture<BrowserLogin> {
        unused()
    }
    fn complete_browser(&self, _: ManagedBrowserLoginComplete) -> ManagedFuture<AccountSnapshot> {
        unused()
    }
    fn begin_device(&self, _: LoginBegin) -> ManagedFuture<DeviceLogin> {
        unused()
    }
    fn attempt_status(&self, _: &ManagedLoginAttempt) -> Result<LoginState, ManagedError> {
        if self.0.completed_attempt.load(Ordering::SeqCst) {
            return Ok(LoginState::Completed {
                account: account(1),
            });
        }
        Err(ManagedError::AttemptNotFound)
    }
    fn cancel_attempt(&self, _: ManagedLoginAttempt) -> ManagedFuture<()> {
        unused()
    }
    fn logout(&self, _: &str) -> ManagedFuture<AccountSnapshot> {
        unused()
    }
    fn usage(&self, _: &str) -> ManagedFuture<Usage> {
        unused()
    }
    fn web_search(
        &self,
        request: WebSearchRequest,
        cancel: CancellationToken,
    ) -> ManagedFuture<WebSearchResponse> {
        self.0.searches.lock().unwrap().push(request.clone());
        let fixture = self.0.clone();
        Box::pin(async move {
            if request.query == "fail" {
                return Err(ManagedError::Transient);
            }
            if request.query == "pending" {
                let worker = fixture.clone();
                let task = tokio::spawn(async move {
                    cancel.cancelled().await;
                    worker.search_cancelled.notify_one();
                    Err(ManagedError::ServiceReloading)
                });
                fixture.search_entered.notify_one();
                return task.await.unwrap();
            }
            Ok(WebSearchResponse {
                results: vec![WebSearchHit {
                    title: "Dim".into(),
                    url: "https://example.com/dim".into(),
                    snippet: "a coding agent".into(),
                    published_at: Some("2026-01-02T03:04:05Z".into()),
                }],
            })
        })
    }
    fn catalog(&self, _: &str, _: CancellationToken) -> ManagedFuture<ManagedCatalog> {
        let empty = self.0.empty_catalog.load(Ordering::SeqCst);
        let service_tier = self.0.service_tier.lock().unwrap().clone();
        let catalog_size = self.0.catalog_size.load(Ordering::SeqCst);
        Box::pin(async move {
            let models = if empty {
                vec![]
            } else if catalog_size > 1 {
                let mut entry = dim_app_server::provider::model_catalog::BundledCatalog::load()
                    .unwrap()
                    .model("deepseek", "deepseek-v4-flash")
                    .unwrap();
                entry.metadata.get_or_insert_default().service_tier = service_tier;
                let mut models = vec![dim_app_server::provider::managed_provider::ManagedModel {
                    entry,
                    protocol: ModelProtocol::OpenaiCompatible,
                    unavailable_reason: None,
                    zdr: false,
                }];
                for index in 1..catalog_size {
                    let mut entry = models[0].entry.clone();
                    entry.model_id = format!("fixture-{index:04}");
                    entry.display_name = format!("Fixture {index:04}");
                    models.push(dim_app_server::provider::managed_provider::ManagedModel {
                        entry,
                        protocol: ModelProtocol::OpenaiCompatible,
                        unavailable_reason: None,
                        zdr: false,
                    });
                }
                models
            } else {
                let mut entry = dim_app_server::provider::model_catalog::BundledCatalog::load()
                    .unwrap()
                    .model("deepseek", "deepseek-v4-flash")
                    .unwrap();
                entry.metadata.get_or_insert_default().service_tier = service_tier;
                vec![dim_app_server::provider::managed_provider::ManagedModel {
                    entry,
                    protocol: ModelProtocol::OpenaiCompatible,
                    unavailable_reason: None,
                    zdr: false,
                }]
            };
            Ok(ManagedCatalog {
                account: account(1),
                models,
            })
        })
    }
    fn credential(&self, _: &str, _: &str) -> ManagedFuture<CredentialLease> {
        self.0.issue(1)
    }
    fn recover_rejected(&self, _: &CredentialLease) -> ManagedFuture<CredentialLease> {
        self.0.settled.fetch_add(1, Ordering::SeqCst);
        self.0.issue(*self.0.recovered_generation.lock().unwrap())
    }
    fn finish_rejected(&self, _: &CredentialLease) -> ManagedFuture<()> {
        self.0.settled.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }
    fn quiesce(&self) -> BoxFuture<'static, ()> {
        self.0.quiesced.store(true, Ordering::SeqCst);
        Box::pin(async {})
    }
}
impl AccountOperations for Provider {
    fn availability(&self, _cancel: CancellationToken) -> AccountFuture<'_, AvailabilityReply> {
        let available = self.subscribe_account().borrow().unwrap_or(true);
        Box::pin(async move { Ok(AvailabilityReply { available }) })
    }

    fn subscribe(&self, cancel: CancellationToken) -> AccountFuture<'_, AvailabilityReply> {
        let mut account = self.subscribe_account();
        account.borrow_and_update();
        Box::pin(async move {
            tokio::select! {
                _ = cancel.cancelled() => Err(AccountError::cancelled("cancelled")),
                changed = account.changed() => {
                    if changed.is_err() {
                        Err(AccountError::reloading("closed"))
                    } else {
                        Ok(AvailabilityReply {
                            available: account.borrow_and_update().unwrap_or(false),
                        })
                    }
                }
            }
        })
    }

    fn catalog(&self, _cancel: CancellationToken) -> AccountFuture<'_, CatalogReply> {
        Box::pin(async { Err(AccountError::unavailable("no catalog")) })
    }

    fn credential(
        &self,
        _request: CredentialRequest,
        _cancel: CancellationToken,
    ) -> AccountFuture<'_, CredentialReply> {
        Box::pin(async { Err(AccountError::unavailable("no credential")) })
    }

    fn rejected(
        &self,
        _request: RejectedRequest,
        _cancel: CancellationToken,
    ) -> AccountFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }

    fn search(
        &self,
        request: WebSearchRequest,
        cancel: CancellationToken,
    ) -> AccountFuture<'_, WebSearchResponse> {
        let fixture = self.0.clone();
        Box::pin(async move {
            if fixture.quiesced.load(Ordering::SeqCst) {
                return Err(AccountError::reloading("closed"));
            }
            if cancel.is_cancelled() {
                return Err(AccountError::cancelled("cancelled"));
            }
            let provider = Provider(fixture.clone());
            if *provider.subscribe_account().borrow() == Some(false) {
                return Err(AccountError::unavailable("signed out"));
            }
            let result = provider.web_search(request, cancel.clone()).await;
            if cancel.is_cancelled() {
                return Err(AccountError::cancelled("cancelled"));
            }
            result.map_err(AccountError::from_search)
        })
    }

    fn title(
        &self,
        _request: TitleRequest,
        _cancel: CancellationToken,
    ) -> AccountFuture<'_, TitleReply> {
        Box::pin(async { Err(AccountError::unavailable("no title")) })
    }
}

struct FixturePlugin(Arc<Fixture>);
impl Plugin for FixturePlugin {
    type Deps = ();
    fn name(&self) -> &str {
        "managed-fixture"
    }
    async fn apply(&self, ctx: &Ctx, (): ()) -> rutis::Result {
        let provider = Arc::new(Provider(self.0.clone()));
        ctx.provide_as::<dyn ManagedProvider>(provider.clone())?;
        ctx.provide(DimAccount::new(provider))?;
        Ok(())
    }
}
struct Capture(Arc<OnceLock<Arc<ManagedProviders>>>);
impl DynPlugin for Capture {
    fn name(&self) -> &str {
        "capture-managed"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![owner_key().erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let owner = ctx.require_at(&owner_key())?;
            let _ = self.0.set(owner);
            Ok(Effect::Done)
        })
    }
}
async fn active(view: &rutis::host::FiberView) {
    let mut watch = view.watch();
    while watch.borrow().state != FiberState::Active {
        assert_ne!(
            watch.borrow().state,
            FiberState::Failed,
            "{:?}",
            *watch.borrow()
        );
        watch.changed().await.unwrap();
    }
}

async fn setup() -> (
    Ctx,
    Arc<Fixture>,
    Arc<ManagedProviders>,
    rutis::host::FiberView,
) {
    let root = Ctx::root().unwrap();
    let catalog = dim_app_server::catalog();
    root.plugin(dim_app_server::methods::ManagementMethodsPlugin::typed(&catalog).unwrap());
    let fixture = Arc::new(Fixture::default());
    *fixture.recovered_generation.lock().unwrap() = 1;
    let captured = Arc::new(OnceLock::new());
    let owner_plugin = root.plugin(ManagedProvidersPlugin::new(None));
    let fixture_plugin = root.plugin(FixturePlugin(fixture.clone()));
    let binding = root.plugin(ManagedProviderBinding);
    let capture = root.plugin(Capture(captured.clone()));
    for view in [&owner_plugin, &fixture_plugin, &binding, &capture] {
        active(view).await;
    }
    (root, fixture, captured.get().unwrap().clone(), binding)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn abandoned_credential_and_recovery_waiters_release_every_issued_lease() {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        for recovery in [false, true] {
            let (root, fixture, owner, _) = setup().await;
            fixture.resume.notify_one();
            let initial = owner
                .credential("fixture", "model", &CancellationToken::new())
                .await
                .unwrap();
            let waiter = tokio::spawn(async move {
                let cancel = CancellationToken::new();
                if recovery {
                    owner.recover(&initial, &cancel).await
                } else {
                    drop(initial);
                    owner.credential("fixture", "model", &cancel).await
                }
            });
            while fixture.entered.load(Ordering::SeqCst) < 2 {
                tokio::task::yield_now().await;
            }
            waiter.abort();
            assert!(matches!(waiter.await, Err(error) if error.is_cancelled()));
            fixture.resume.notify_one();
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while fixture.leases.released.lock().unwrap().len() < 2 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            root.shutdown().await.unwrap();
            let mut released = fixture.leases.released.lock().unwrap().clone();
            released.sort();
            assert_eq!(
                released,
                *fixture.leases.issued.lock().unwrap(),
                "recovery={recovery}"
            );
        }
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recovery_for_another_account_is_refused_and_released() {
    let (root, fixture, owner, _) = setup().await;
    fixture.resume.notify_one();
    let initial = owner
        .credential("fixture", "model", &CancellationToken::new())
        .await
        .unwrap();
    *fixture.recovered_generation.lock().unwrap() = 2;
    fixture.resume.notify_one();
    let changed = owner
        .recover(&initial, &CancellationToken::new())
        .await
        .err()
        .unwrap();
    assert_eq!(changed.code, "account_changed");
    assert_eq!(*fixture.leases.released.lock().unwrap(), ["lease-1"]);
    drop(initial);
    root.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unbinding_withdraws_the_provider_after_quiescing_it() {
    let (root, fixture, owner, binding) = setup().await;
    let cancel = CancellationToken::new();
    assert_eq!(owner.providers(&cancel).await.unwrap().len(), 1);
    binding.shutdown().await.unwrap();
    assert!(fixture.quiesced.load(Ordering::SeqCst));
    assert!(owner.providers(&cancel).await.unwrap().is_empty());
    let unavailable = owner
        .credential("fixture", "model", &cancel)
        .await
        .err()
        .unwrap();
    assert_eq!(unavailable.code, "account_provider_unavailable");
    root.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn installing_a_binding_publishes_its_initialized_account() {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let root = Ctx::root().unwrap();
        let catalog = dim_app_server::catalog();
        root.plugin(dim_app_server::methods::ManagementMethodsPlugin::typed(&catalog).unwrap());
        let owner_plugin = root.plugin(ManagedProvidersPlugin::new(None));
        let captured = Arc::new(OnceLock::new());
        let first = Arc::new(Fixture::default());
        *first.recovered_generation.lock().unwrap() = 1;
        *first.watch.lock().unwrap() = Some(watch::channel(Some(false)).0);
        let first_plugin = root.plugin(FixturePlugin(first.clone()));
        let binding = root.plugin(ManagedProviderBinding);
        let capture = root.plugin(Capture(captured.clone()));
        for view in [&owner_plugin, &first_plugin, &binding, &capture] {
            active(view).await;
        }
        let owner = captured.get().unwrap().clone();
        assert!(!owner.usable());

        first_plugin.shutdown().await.unwrap();
        let second = Arc::new(Fixture::default());
        *second.recovered_generation.lock().unwrap() = 1;
        *second.watch.lock().unwrap() = Some(watch::channel(Some(true)).0);
        let second_plugin = root.plugin(FixturePlugin(second.clone()));
        active(&second_plugin).await;
        active(&binding).await;
        assert!(
            owner.usable(),
            "the installed account observation was not published"
        );
        assert_eq!(
            second.status_reads.load(Ordering::SeqCst),
            0,
            "installing a watched binding must not read the account"
        );

        drop((first_plugin, second_plugin));
        root.shutdown().await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unobserved_replacement_binding_does_not_inherit_the_previous_observation() {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let root = Ctx::root().unwrap();
        let catalog = dim_app_server::catalog();
        root.plugin(dim_app_server::methods::ManagementMethodsPlugin::typed(&catalog).unwrap());
        let owner_plugin = root.plugin(ManagedProvidersPlugin::new(None));
        let captured = Arc::new(OnceLock::new());
        let fixture = Arc::new(Fixture::default());
        *fixture.recovered_generation.lock().unwrap() = 1;
        let watch = watch::channel(Some(true));
        *fixture.watch.lock().unwrap() = Some(watch.0.clone());
        let fixture_plugin = root.plugin(FixturePlugin(fixture.clone()));
        let first_binding = root.plugin(ManagedProviderBinding);
        let capture = root.plugin(Capture(captured.clone()));
        for view in [&owner_plugin, &fixture_plugin, &first_binding, &capture] {
            active(view).await;
        }
        let owner = captured.get().unwrap().clone();
        assert!(owner.usable(), "the signed-in watch installs");

        watch.0.send_replace(None);
        let replacement = root.plugin(ManagedProviderBinding);
        active(&replacement).await;
        assert!(
            !owner.usable(),
            "an unobserved replacement must not inherit the retired account"
        );

        watch.0.send_replace(Some(true));
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while !owner.usable() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the replacement's own observation was not published");

        watch.0.send_replace(Some(false));
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while owner.usable() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the replacement's sign-out was not published");

        drop((fixture_plugin, capture));
        root.shutdown().await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_older_account_refresh_does_not_overwrite_a_newer_watch_update() {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let root = Ctx::root().unwrap();
        let catalog = dim_app_server::catalog();
        root.plugin(dim_app_server::methods::ManagementMethodsPlugin::typed(&catalog).unwrap());
        let owner_plugin = root.plugin(ManagedProvidersPlugin::new(None));
        let captured = Arc::new(OnceLock::new());
        let fixture = Arc::new(Fixture::default());
        *fixture.recovered_generation.lock().unwrap() = 1;
        let watch = watch::channel(Some(true));
        *fixture.watch.lock().unwrap() = Some(watch.0.clone());
        let fixture_plugin = root.plugin(FixturePlugin(fixture.clone()));
        let binding = root.plugin(ManagedProviderBinding);
        let capture = root.plugin(Capture(captured.clone()));
        for view in [&owner_plugin, &fixture_plugin, &binding, &capture] {
            active(view).await;
        }
        let owner = captured.get().unwrap().clone();
        assert!(owner.usable(), "the signed-in watch installs");

        fixture.pause_observe.store(true, Ordering::SeqCst);
        let refreshing = {
            let owner = owner.clone();
            tokio::spawn(async move { owner.refresh_usable(&CancellationToken::new()).await })
        };
        fixture.observe_entered.notified().await;
        watch.0.send_replace(Some(false));
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while owner.usable() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the watch sign-out was not published");
        *fixture.watch.lock().unwrap() = Some(watch::channel(Some(true)).0);
        fixture.observe_resume.notify_one();
        assert!(
            !refreshing.await.unwrap(),
            "the refresh published its older observation over the watch"
        );
        assert!(
            !owner.usable(),
            "the newer watch update must remain published"
        );

        drop((fixture_plugin, capture));
        root.shutdown().await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_stalled_account_observation_leaves_the_last_observation() {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        let (root, fixture, owner, binding) = setup().await;
        let cancel = CancellationToken::new();
        assert!(
            owner.refresh_usable(&cancel).await,
            "the first observation reports the fixture account"
        );
        fixture.pause_observe.store(true, Ordering::SeqCst);
        tokio::time::pause();
        let refreshing = {
            let owner = owner.clone();
            tokio::spawn(async move { owner.refresh_usable(&CancellationToken::new()).await })
        };
        fixture.observe_entered.notified().await;
        tokio::time::advance(std::time::Duration::from_secs(6)).await;
        tokio::time::resume();
        let usable = tokio::time::timeout(std::time::Duration::from_secs(10), refreshing)
            .await
            .expect("a stalled account observation must not hold its caller past the bound")
            .unwrap();
        assert!(
            usable,
            "a timed-out read must leave the last observation in place"
        );
        assert!(owner.usable());
        drop(binding);
        root.shutdown().await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_reads_do_not_restore_a_watched_sign_out() {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let (root, fixture, owner, binding) = setup().await;
        let cancel = CancellationToken::new();
        assert!(owner.usable(), "the signed-in watch installs");
        let sign_out = fixture
            .watch
            .lock()
            .unwrap()
            .clone()
            .expect("the fixture watch exists");
        sign_out.send_replace(Some(false));
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while owner.usable() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the watched sign-out was not published");

        let stale = owner.status("fixture", &cancel).await.unwrap();
        assert!(
            stale.account.is_some(),
            "the fixture still reports its old signed-in snapshot"
        );
        assert!(
            !owner.usable(),
            "an account read must not restore a watched sign-out"
        );

        fixture.completed_attempt.store(true, Ordering::SeqCst);
        let state = owner
            .attempt_status(
                &ManagedLoginAttempt {
                    provider_id: "fixture".into(),
                    attempt_id: "attempt".into(),
                },
                &cancel,
            )
            .unwrap();
        assert!(matches!(state, LoginState::Completed { .. }));
        assert!(
            !owner.usable(),
            "a completed attempt must not restore a watched sign-out"
        );

        drop(binding);
        root.shutdown().await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lease_of_a_replaced_provider_never_reaches_its_replacement() {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let root = Ctx::root().unwrap();
        let fixture = || {
            let fixture = Arc::new(Fixture::default());
            *fixture.recovered_generation.lock().unwrap() = 1;
            fixture
        };
        let (first, second) = (fixture(), fixture());
        let captured = Arc::new(OnceLock::new());
        let catalog = dim_app_server::catalog();
        root.plugin(dim_app_server::methods::ManagementMethodsPlugin::typed(&catalog).unwrap());
        let owner_plugin = root.plugin(ManagedProvidersPlugin::new(None));
        let first_plugin = root.plugin(FixturePlugin(first.clone()));
        let binding = root.plugin(ManagedProviderBinding);
        let capture = root.plugin(Capture(captured.clone()));
        for view in [&owner_plugin, &first_plugin, &binding, &capture] {
            active(view).await;
        }
        let owner = captured.get().unwrap().clone();
        let cancel = CancellationToken::new();
        first.resume.notify_one();
        let lease = owner.credential("fixture", "model", &cancel).await.unwrap();
        first.resume.notify_one();
        drop(owner.recover(&lease, &cancel).await.unwrap());
        owner.finish_rejected(&lease, &cancel).await.unwrap();
        assert_eq!(first.settled.load(Ordering::SeqCst), 2);

        first_plugin.shutdown().await.unwrap();
        let second_plugin = root.plugin(FixturePlugin(second.clone()));
        active(&second_plugin).await;
        active(&binding).await;
        second.resume.notify_one();
        let current = owner.credential("fixture", "model", &cancel).await.unwrap();
        assert_eq!(
            (current.id(), &current.account),
            (lease.id(), &lease.account)
        );
        for refused in [
            owner.recover(&lease, &cancel).await.err().unwrap(),
            owner.finish_rejected(&lease, &cancel).await.err().unwrap(),
        ] {
            assert_eq!(refused.code, "service_reloading");
        }
        assert_eq!(second.settled.load(Ordering::SeqCst), 0);
        second.resume.notify_one();
        drop(owner.recover(&current, &cancel).await.unwrap());
        assert_eq!(second.settled.load(Ordering::SeqCst), 1);
        drop((lease, current));
        root.shutdown().await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn malformed_leases_are_refused_at_the_host_and_released() {
    let (root, fixture, owner, _) = setup().await;
    let cancel = CancellationToken::new();
    let cases = [
        "scheme",
        "userinfo",
        "query",
        "header",
        "bearer",
        "signed-out",
    ];
    for case in cases {
        *fixture.malformed.lock().unwrap() = Some(case);
        fixture.resume.notify_one();
        let refused = owner
            .credential("fixture", "model", &cancel)
            .await
            .err()
            .unwrap();
        assert_eq!(refused.code, "account_invalid_response", "{case}");
    }
    *fixture.malformed.lock().unwrap() = None;
    fixture.resume.notify_one();
    let lease = owner.credential("fixture", "model", &cancel).await.unwrap();
    *fixture.malformed.lock().unwrap() = Some("header");
    fixture.resume.notify_one();
    let refused = owner.recover(&lease, &cancel).await.err().unwrap();
    assert_eq!(refused.code, "account_invalid_response");
    drop(lease);
    let mut released = fixture.leases.released.lock().unwrap().clone();
    released.sort();
    let mut issued = fixture.leases.issued.lock().unwrap().clone();
    issued.sort();
    assert_eq!(issued.len(), cases.len() + 2);
    assert_eq!(released, issued);
    root.shutdown().await.unwrap();
}

fn never_callback() -> RpcValue {
    RpcValue::callback(|_| {
        Ok(RpcValue::cancellable_future(async {
            std::future::pending::<()>().await;
            Ok(RpcValue::Undefined)
        }))
    })
}

fn cancelled_callback() -> RpcValue {
    RpcValue::callback(|_| Ok(RpcValue::Undefined))
}

async fn dim_account_search(
    dispatch: &Arc<dyn HostDispatch>,
    request: Json,
    cancelled: RpcValue,
) -> Result<Json, BridgeError> {
    let reply = dispatch.invoke("search", RpcValue::List(vec![request.into(), cancelled]))?;
    settle(reply).await?.json()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_dim_account_face_answers_with_the_owner_hits() {
    let (root, fixture, _owner, _binding) = setup().await;
    let face = root
        .get_at::<dyn HostDispatch>(&host_key("dimAccount"))
        .expect("the dimAccount data face is provided");

    let reply = dim_account_search(
        &face,
        json!({"query": "dim agent", "count": 3}),
        never_callback(),
    )
    .await
    .unwrap();
    assert_eq!(
        reply,
        json!({"results": [{
            "title": "Dim",
            "url": "https://example.com/dim",
            "snippet": "a coding agent",
            "publishedAt": "2026-01-02T03:04:05Z",
        }]})
    );
    assert_eq!(
        fixture.searches.lock().unwrap().as_slice(),
        [WebSearchRequest {
            query: "dim agent".into(),
            count: 3,
        }]
    );
    use futures_util::FutureExt;
    let native = root.get::<DimAccount>().unwrap();
    let parent = CancellationToken::new();
    let typed = native
        .search(
            WebSearchRequest {
                query: "dim agent".into(),
                count: 3,
            },
            cancelled_on(&parent),
        )
        .now_or_never()
        .expect("a ready native operation needs no bridge task")
        .unwrap();
    assert_eq!(serde_json::to_value(typed).unwrap(), reply);
    assert!(!parent.is_cancelled());
    assert!(matches!(
        native
            .search(
                WebSearchRequest {
                    query: "fail".into(),
                    count: 1,
                },
                cancelled_on(&parent),
            )
            .await
            .unwrap_err(),
        AccountError::SearchFailed { .. }
    ));
    let failure = dim_account_search(
        &face,
        json!({"query": "fail", "count": 1}),
        never_callback(),
    )
    .await
    .unwrap_err();
    assert_eq!(failure.code(), Some("search_failed"));
    let pre_cancelled = CancellationToken::new();
    pre_cancelled.cancel();
    assert!(matches!(
        native
            .search(
                WebSearchRequest {
                    query: "x".into(),
                    count: 1,
                },
                cancelled_on(&pre_cancelled),
            )
            .await
            .unwrap_err(),
        AccountError::Cancelled { .. }
    ));
    let wire_cancelled = dim_account_search(
        &face,
        json!({"query": "x", "count": 1}),
        cancelled_callback(),
    )
    .await
    .unwrap_err();
    assert_eq!(wire_cancelled.code(), Some("cancelled"));
    for request in [
        json!({"query": "x"}),
        json!({"query": "x", "count": 1, "extra": true}),
    ] {
        let error = dim_account_search(&face, request, never_callback())
            .await
            .unwrap_err();
        assert_eq!(error.code(), Some("bad-argument"));
    }
    let missing_callback = face
        .invoke(
            "search",
            RpcValue::List(vec![json!({"query": "x", "count": 1}).into()]),
        )
        .unwrap_err();
    assert!(matches!(
        missing_callback.code(),
        Some("bad-argument" | "bad-value")
    ));
    let unknown = face
        .invoke("providers", RpcValue::List(vec![json!({}).into()]))
        .unwrap_err();
    assert!(unknown.to_string().contains("providers"), "{unknown}");
    root.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_dim_account_face_reports_an_unavailable_owner() {
    let (root, fixture, _owner, _binding) = setup().await;
    fixture
        .watch
        .lock()
        .unwrap()
        .get_or_insert_with(|| watch::channel(Some(false)).0)
        .send_replace(Some(false));
    let face = root
        .get_at::<dyn HostDispatch>(&host_key("dimAccount"))
        .expect("the dimAccount data face is provided");
    let error = dim_account_search(&face, json!({"query": "x", "count": 1}), never_callback())
        .await
        .unwrap_err();
    assert_eq!(error.code(), Some("unavailable"), "{error}");
    let native = root.get::<DimAccount>().unwrap();
    let native_error = native
        .search(
            WebSearchRequest {
                query: "x".into(),
                count: 1,
            },
            cancelled_on(&CancellationToken::new()),
        )
        .await
        .unwrap_err();
    assert!(matches!(native_error, AccountError::Unavailable { .. }));
    root.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_or_abandoned_dim_account_search_settles_provider_work() {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let (root, fixture, _, _) = setup().await;
        let native = root.get::<DimAccount>().unwrap();
        let face = root
            .get_at::<dyn HostDispatch>(&host_key("dimAccount"))
            .unwrap();
        for mode in ["native_drop", "wire_drop", "native_cancel", "wire_cancel"] {
            let parent = CancellationToken::new();
            let wire_cancel = Arc::new(tokio::sync::Notify::new());
            let task = {
                let native = native.clone();
                let face = face.clone();
                let parent = parent.clone();
                let wire_cancel = wire_cancel.clone();
                tokio::spawn(async move {
                    if mode == "wire_drop" {
                        let _ = dim_account_search(
                            &face,
                            json!({"query": "pending", "count": 1}),
                            never_callback(),
                        )
                        .await;
                    } else if mode == "wire_cancel" {
                        let notify = wire_cancel.clone();
                        let cb = RpcValue::callback(move |_| {
                            let notify = notify.clone();
                            Ok(RpcValue::cancellable_future(async move {
                                notify.notified().await;
                                Ok(RpcValue::Undefined)
                            }))
                        });
                        let err =
                            dim_account_search(&face, json!({"query": "pending", "count": 1}), cb)
                                .await
                                .unwrap_err();
                        assert_eq!(err.code(), Some("cancelled"));
                    } else {
                        let result = native
                            .search(
                                WebSearchRequest {
                                    query: "pending".into(),
                                    count: 1,
                                },
                                cancelled_on(&parent),
                            )
                            .await;
                        assert!(matches!(
                            result.unwrap_err(),
                            AccountError::Cancelled { .. }
                        ));
                    }
                })
            };
            fixture.search_entered.notified().await;
            if mode == "native_cancel" {
                parent.cancel();
                task.await.unwrap();
            } else if mode == "wire_cancel" {
                wire_cancel.notify_one();
                task.await.unwrap();
            } else {
                task.abort();
                assert!(task.await.unwrap_err().is_cancelled());
                assert!(!parent.is_cancelled());
            }
            fixture.search_cancelled.notified().await;
        }
        let parent = CancellationToken::new();
        root.shutdown().await.unwrap();
        assert!(matches!(
            native
                .search(
                    WebSearchRequest {
                        query: "closed".into(),
                        count: 1,
                    },
                    cancelled_on(&parent),
                )
                .await
                .unwrap_err(),
            AccountError::Reloading { .. }
        ));
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn model_pages_survive_refresh_removal_and_an_unbound_empty_account() {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        use dim_app_server::provider::{ModelQuery, ProviderPlugin, ProviderService};
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().canonicalize().unwrap();
        let (root, fixture, _, binding) = setup().await;
        let catalog = dim_app_server::catalog();
        let build = rutis_loader::resolve::Build::default();
        let names = dim_agent_runtime::Names::copy(&catalog, &build);
        let dependencies = [
            root.plugin(
                dim_agent_capabilities::file_storage::FileStoragePlugin::new(vec![home.clone()]),
            ),
            root.plugin(dim_app_server::storage::SqliteStoragePlugin::new(
                home.join("native.sqlite"),
            )),
            root.plugin(
                dim_app_server::provider::codex_oauth::OpenAICodexOAuthPlugin::new(&names, 0)
                    .unwrap(),
            ),
            root.plugin(
                dim_app_server::provider::grok_oauth::GrokOAuthPlugin::new(&names, 0).unwrap(),
            ),
            root.plugin(dim_agent_aimux::AimuxPlugin::default()),
        ];
        for dependency in &dependencies {
            active(dependency).await;
        }
        active(&root.plugin(ProviderPlugin::new(&names).unwrap())).await;
        let provider = root.get::<ProviderService>().unwrap();
        let cancel = CancellationToken::new();
        let initial = provider.refresh("fixture".into(), &cancel).await.unwrap();
        assert_eq!(initial.models.len(), 1);
        let target = initial.models[0].id.clone();
        let version = provider
            .set_model_enabled(
                "fixture".into(),
                initial.version,
                target.clone(),
                false,
                &cancel,
            )
            .await
            .unwrap();
        let disabled = provider
            .management("fixture".into(), Some(target.clone()), &cancel)
            .await
            .unwrap();
        assert!(!disabled.providers[0].models.as_ref().unwrap()[0].enabled);
        provider
            .set_model_enabled("fixture".into(), version, target, true, &cancel)
            .await
            .unwrap();
        fixture.pause_status.store(true, Ordering::SeqCst);
        let reader = provider.clone();
        let query = tokio::spawn(async move {
            reader
                .query_models(
                    ModelQuery {
                        provider_id: Some("fixture".into()),
                        ..Default::default()
                    },
                    &CancellationToken::new(),
                )
                .await
        });
        fixture.status_entered.notified().await;
        fixture.empty_catalog.store(true, Ordering::SeqCst);
        let refreshed = provider.refresh("fixture".into(), &cancel).await.unwrap();
        assert!(refreshed.models.is_empty());
        fixture.status_resume.notify_one();
        let page = query.await.unwrap().unwrap();
        assert!(page.models.is_empty());
        assert!(page.next.is_none());
        binding.dispose().await.unwrap();
        let page = provider
            .query_models(
                ModelQuery {
                    provider_id: Some("fixture".into()),
                    ..Default::default()
                },
                &cancel,
            )
            .await
            .unwrap();
        assert!(page.models.is_empty());
        let value = serde_json::to_value(page).unwrap();
        assert_eq!(value["empty"][0]["reason"]["kind"], "unreadable");
        root.shutdown().await.unwrap();
    })
    .await
    .expect("model page operations settle across refresh and unbind");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_account_catalogs_service_tier_states_only_a_usable_set() {
    use dim_app_server::provider::model_catalog::ModelServiceTier;
    use dim_app_server::provider::{ProviderError, ProviderPlugin, ProviderService};

    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().canonicalize().unwrap();
        let (root, fixture, _, _) = setup().await;
        let catalog = dim_app_server::catalog();
        let build = rutis_loader::resolve::Build::default();
        let names = dim_agent_runtime::Names::copy(&catalog, &build);
        let dependencies = [
            root.plugin(
                dim_agent_capabilities::file_storage::FileStoragePlugin::new(vec![home.clone()]),
            ),
            root.plugin(dim_app_server::storage::SqliteStoragePlugin::new(
                home.join("native.sqlite"),
            )),
            root.plugin(
                dim_app_server::provider::codex_oauth::OpenAICodexOAuthPlugin::new(&names, 0)
                    .unwrap(),
            ),
            root.plugin(
                dim_app_server::provider::grok_oauth::GrokOAuthPlugin::new(&names, 0).unwrap(),
            ),
            root.plugin(dim_agent_aimux::AimuxPlugin::default()),
        ];
        for dependency in &dependencies {
            active(dependency).await;
        }
        active(&root.plugin(ProviderPlugin::new(&names).unwrap())).await;
        let provider = root.get::<ProviderService>().unwrap();
        let cancel = CancellationToken::new();
        let tier = |provider: &Arc<ProviderService>, id: &str, cancel: &CancellationToken| {
            let model = provider.clone();
            let id = id.to_owned();
            let cancel = cancel.clone();
            async move {
                let management = model
                    .management("fixture".into(), Some(id.clone()), &cancel)
                    .await
                    .unwrap();
                let entry = &management.providers[0].models.as_ref().unwrap()[0];
                serde_json::to_value(entry.model.metadata.as_ref().unwrap().service_tier.as_ref())
                    .unwrap()
            }
        };

        *fixture.service_tier.lock().unwrap() = Some(ModelServiceTier {
            supported: true,
            default: None,
            options: Vec::new(),
        });
        let catalog = provider.refresh("fixture".into(), &cancel).await.unwrap();
        let id = catalog.models[0].id.clone();
        assert_eq!(
            tier(&provider, &id, &cancel).await,
            json!({"supported": false}),
            "an account declaration with no options states no capability"
        );
        let refused = provider
            .update_preferences(
                "fixture".into(),
                catalog.version,
                id.clone(),
                serde_json::from_value(json!({"serviceTier":{"action":"set","value":"default"}}))
                    .unwrap(),
                &cancel,
            )
            .await;
        assert!(
            matches!(refused, Err(ProviderError::InvalidConfig(_))),
            "no tier is offered: {refused:?}"
        );

        *fixture.service_tier.lock().unwrap() = Some(ModelServiceTier {
            supported: true,
            default: Some("flex".into()),
            options: vec!["priority".into(), "flex".into()],
        });
        let catalog = provider.refresh("fixture".into(), &cancel).await.unwrap();
        assert_eq!(
            tier(&provider, &id, &cancel).await,
            json!({"supported": true, "default": "flex", "options": ["priority", "flex"]}),
            "the declared default is kept because it is one of the options"
        );
        let accepted = provider
            .update_preferences(
                "fixture".into(),
                catalog.version,
                id.clone(),
                serde_json::from_value(json!({"serviceTier":{"action":"set","value":"priority"}}))
                    .unwrap(),
                &cancel,
            )
            .await
            .unwrap();
        assert_eq!(
            accepted.preferences[&id].service_tier.as_deref(),
            Some("priority")
        );
        root.shutdown().await.unwrap();
    })
    .await
    .expect("the account catalog's service tier settles");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_account_catalog_summary_write_scopes_to_its_target() {
    use dim_app_server::provider::{ModelQuery, ProviderPlugin, ProviderService};
    use std::path::Path;

    fn install_probe(db: &rusqlite::Connection) {
        let mut sql =
            String::from("CREATE TABLE write_probe (table_name TEXT NOT NULL, op TEXT NOT NULL);");
        for table in [
            "provider_models",
            "provider_model_state",
            "provider_names",
            "provider_name_keys",
        ] {
            for (suffix, op) in [
                ("insert", "INSERT"),
                ("update", "UPDATE"),
                ("delete", "DELETE"),
            ] {
                sql.push_str(&format!(
                    "CREATE TRIGGER {table}_{suffix} AFTER {op} ON {table} BEGIN INSERT INTO write_probe VALUES ('{table}','{suffix}'); END;"
                ));
            }
        }
        db.execute_batch(&sql).unwrap();
    }
    fn probe(db: &rusqlite::Connection, table: &str, op: &str) -> u32 {
        db.query_row(
            "SELECT count(*) FROM write_probe WHERE table_name=?1 AND op=?2",
            rusqlite::params![table, op],
            |r| r.get(0),
        )
        .unwrap()
    }
    async fn rpc(
        methods: &dim_app_server::methods::ManagementMethods,
        name: &str,
        params: serde_json::Value,
        cancel: &CancellationToken,
    ) -> serde_json::Value {
        dim_app_server::methods::ManagementMethods::call(
            methods,
            name.into(),
            params,
            None,
            cancel.clone(),
            |_| {},
        )
        .unwrap()
        .reply
        .await
        .unwrap()
        .unwrap()
    }
    async fn active(view: &rutis::host::FiberView) {
        let mut status = view.watch();
        while status.borrow().state != FiberState::Active {
            assert_ne!(
                status.borrow().state,
                FiberState::Failed,
                "{:?}",
                *status.borrow()
            );
            status.changed().await.unwrap();
        }
    }

    let directory = tempfile::tempdir().unwrap();
    let home: &Path = directory.path();
    let home = home.canonicalize().unwrap();
    let (root, fixture, _, _) = setup().await;
    let catalog = dim_app_server::catalog();
    let build = rutis_loader::resolve::Build::default();
    let names = dim_agent_runtime::Names::copy(&catalog, &build);
    let dependencies = [
        root.plugin(
            dim_agent_capabilities::file_storage::FileStoragePlugin::new(vec![home.clone()]),
        ),
        root.plugin(dim_app_server::storage::SqliteStoragePlugin::new(
            home.join("native.sqlite"),
        )),
        root.plugin(
            dim_app_server::provider::codex_oauth::OpenAICodexOAuthPlugin::new(&names, 0).unwrap(),
        ),
        root.plugin(dim_app_server::provider::grok_oauth::GrokOAuthPlugin::new(&names, 0).unwrap()),
        root.plugin(dim_agent_aimux::AimuxPlugin::default()),
    ];
    for dependency in &dependencies {
        active(dependency).await;
    }
    active(&root.plugin(ProviderPlugin::new(&names).unwrap())).await;
    let provider = root.get::<ProviderService>().unwrap();
    let cancel = CancellationToken::new();
    fixture.catalog_size.store(4096, Ordering::SeqCst);
    let catalog = provider.refresh("fixture".into(), &cancel).await.unwrap();
    assert_eq!(catalog.models.len(), 4096);
    let version = catalog.version;
    let target = "fixture-2048";
    let before = catalog
        .models
        .iter()
        .find(|model| model.id == target)
        .unwrap()
        .name
        .clone();
    let db = rusqlite::Connection::open(home.join("native.sqlite")).unwrap();
    install_probe(&db);
    let methods = root
        .get::<dim_app_server::methods::ManagementMethods>()
        .unwrap();

    let written = rpc(
        &methods,
        "provider.models.edit",
        serde_json::json!({"providerId":"fixture","expectedVersion":version,
            "modelId":target,"edit":{"displayName":"Renamed 2048"},"reply":"summary"}),
        &cancel,
    )
    .await;
    assert_eq!(written, serde_json::json!({"version":version + 1}));
    assert_eq!(
        (
            probe(&db, "provider_names", "delete"),
            probe(&db, "provider_names", "insert")
        ),
        (1, 1),
        "only the edited account model's name row is replaced"
    );
    assert_eq!(
        probe(&db, "provider_name_keys", "insert"),
        3,
        "the edited account model gains its display, fallback and equality keys"
    );
    assert_eq!(
        (
            probe(&db, "provider_models", "insert"),
            probe(&db, "provider_models", "update")
        ),
        (1, 0),
        "the edit writes one override row and moves no listed row"
    );
    let after = provider
        .catalog_for("fixture".into(), &cancel)
        .await
        .unwrap()
        .unwrap();
    let exact = provider
        .query_models(
            ModelQuery {
                provider_id: Some("fixture".into()),
                model_id: Some(target.into()),
                ..Default::default()
            },
            &cancel,
        )
        .await
        .unwrap();
    let catalog_name = after
        .models
        .iter()
        .find(|model| model.id == target)
        .unwrap()
        .name
        .clone();
    assert_eq!(exact.models[0].model.name, catalog_name, "{before}");
    assert_eq!(catalog_name, "Renamed 2048");

    db.execute("DELETE FROM write_probe", []).unwrap();
    let written = rpc(
        &methods,
        "provider.preferences.update",
        serde_json::json!({"providerId":"fixture","expectedVersion":version + 1,
            "modelId":target,"patch":{"reasoningEffort":{"action":"clear"}},
            "reply":"summary"}),
        &cancel,
    )
    .await;
    assert_eq!(written, serde_json::json!({"version":version + 2}));
    assert_eq!(
        (
            probe(&db, "provider_names", "insert") + probe(&db, "provider_names", "delete"),
            probe(&db, "provider_name_keys", "insert") + probe(&db, "provider_name_keys", "delete"),
        ),
        (0, 0),
        "a preference-only write leaves the account name index alone"
    );
    root.shutdown().await.unwrap();
}
