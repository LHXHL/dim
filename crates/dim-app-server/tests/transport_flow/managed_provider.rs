use super::*;
use axum::{Router, body::Body, http::StatusCode, routing::post};
use dim_agent_capabilities::{
    defaults::adapters::DefaultPrepareModelPlugin,
    history::HistoryRenderer,
    host::{
        CompactionStrategyHost, ContextModelHost, IdentityContext, ModelProtocol,
        PrepareContextHost,
    },
    model_provider::ModelProviderPlugin,
    workspace_tools::WorkspaceToolsConfig,
};
use dim_agent_runtime::Feature;
use dim_agent_runtime::SessionLines;
use dim_app_server::{
    provider::managed_provider::{
        AccountSnapshot, AccountView, CredentialLease, ExecutionAuthorization, LeaseOwner,
        ManagedCatalog, ManagedError, ManagedFuture, ManagedModel, ManagedProvider,
        ManagedProviderRow, ProviderDescriptor, WebSearchRequest, WebSearchResponse,
        management::{
            ApplyReset, BrowserLogin, BrowserLoginBegin, DeviceLogin, LoginBegin, LoginState,
            ManagedBrowserLoginComplete, ManagedLoginAttempt, Referral, ResetApplied, ResetBatches,
            Usage,
        },
    },
    provider::model_catalog::ModelEntry,
};
use rutis::Ctx;
use rutis::host::BoxFuture;
use std::sync::{Mutex as StdMutex, Weak};
use tokio::sync::watch;

#[derive(Clone, Copy, PartialEq)]
enum Limited {
    Absent,
    Available,
    Unavailable,
    Unidentified,
    ProviderUnavailable,
    Evolved,
    Stripped,
    Delisted,
    EmptyModalities,
    ProviderModels(&'static [(&'static str, &'static str)]),
}

struct Fixture {
    bound_writes: bool,
    base_url: String,
    account: StdMutex<AccountSnapshot>,
    limited: StdMutex<Limited>,
    recovered: AtomicUsize,
    released: StdMutex<Vec<String>>,
    execution: StdMutex<Option<tokio::sync::mpsc::UnboundedSender<()>>>,
    gate: StdMutex<Option<Arc<tokio::sync::Semaphore>>>,
    watch: watch::Sender<Option<bool>>,
}
impl LeaseOwner for Fixture {
    fn release(&self, lease_id: &str) {
        self.released.lock().unwrap().push(lease_id.into());
    }
}
struct Provider(Arc<Fixture>);
impl Provider {
    fn lease(&self, bearer: &str, id: &str) -> CredentialLease {
        let owner: Weak<dyn LeaseOwner> = Arc::downgrade(&self.0) as Weak<Fixture>;
        CredentialLease::new(
            self.0.account.lock().unwrap().clone(),
            ModelProtocol::OpenaiCompatible,
            self.0.base_url.clone(),
            Default::default(),
            bearer.into(),
            id.into(),
            owner,
        )
    }
}
fn ready<T: Send + 'static>(value: Result<T, ManagedError>) -> ManagedFuture<T> {
    Box::pin(async move { value })
}
impl ManagedProvider for Provider {
    fn supports_execution_authorization(&self, provider: &str) -> bool {
        self.0.bound_writes && provider == "managed-fixture"
    }
    fn providers(&self) -> Vec<ProviderDescriptor> {
        let descriptor = |id: &str| ProviderDescriptor {
            provider_id: id.into(),
            display_name: "Managed fixture".into(),
            login_methods: vec!["browser".into()],
            default_directory: Some("https://accounts.example".into()),
        };
        match *self.0.limited.lock().unwrap() {
            Limited::ProviderModels(rows) => rows.iter().map(|(id, _)| descriptor(id)).collect(),
            _ => vec![descriptor("managed-fixture")],
        }
    }
    fn status(&self, provider: &str) -> ManagedFuture<AccountSnapshot> {
        ready(match provider {
            "fail" => Err(ManagedError::InvalidStore),
            _ if *self.0.limited.lock().unwrap() == Limited::ProviderUnavailable => {
                Err(ManagedError::Transient)
            }
            _ => Ok(self.0.account.lock().unwrap().clone()),
        })
    }
    fn subscribe_account(&self) -> watch::Receiver<Option<bool>> {
        self.0.watch.subscribe()
    }
    fn recover(&self, _: &str) -> ManagedFuture<AccountSnapshot> {
        ready(Ok(self.0.account.lock().unwrap().clone()))
    }
    fn begin_browser(&self, _: BrowserLoginBegin) -> ManagedFuture<BrowserLogin> {
        ready(Err(ManagedError::InvalidInput))
    }
    fn complete_browser(&self, _: ManagedBrowserLoginComplete) -> ManagedFuture<AccountSnapshot> {
        ready(Err(ManagedError::InvalidInput))
    }
    fn begin_device(&self, _: LoginBegin) -> ManagedFuture<DeviceLogin> {
        ready(Err(ManagedError::InvalidInput))
    }
    fn attempt_status(&self, _: &ManagedLoginAttempt) -> Result<LoginState, ManagedError> {
        Ok(LoginState::Failed {
            error: "private-error-secret".into(),
        })
    }
    fn cancel_attempt(&self, _: ManagedLoginAttempt) -> ManagedFuture<()> {
        ready(Ok(()))
    }
    fn logout(&self, _: &str) -> ManagedFuture<AccountSnapshot> {
        ready(Ok(self.0.account.lock().unwrap().clone()))
    }
    fn usage(&self, provider: &str) -> ManagedFuture<Usage> {
        ready(match provider {
            "managed-fixture" => Ok(serde_json::from_value(json!({
                "credits":{"usedUnits":25000,"totalUnits":300000},
                "windows":[{"durationHours":5,"tokenUsed":1200,"tokenCap":10000}],
                "features":[{"key":"web_search","used":211}]}))
            .unwrap()),
            _ => Err(ManagedError::TokenMissing),
        })
    }
    fn referral(&self, _: &str) -> ManagedFuture<Referral> {
        ready(Ok(serde_json::from_value(
            json!({"enabled":true,"eligible":false,
            "invitedCount":5,"paidCount":2,"rewardGrantedUnits":12000,
            "inviterRebateBp":2000,"inviteeRebateBp":1000}),
        )
        .unwrap()))
    }
    fn reset_batches(&self, _: &str) -> ManagedFuture<ResetBatches> {
        ready(Ok(serde_json::from_value(
            json!({"window":[],"monthlyFull":[]}),
        )
        .unwrap()))
    }
    fn apply_reset(&self, request: ApplyReset) -> ManagedFuture<ResetApplied> {
        assert_eq!(request.subscription_id, 42);
        assert_eq!(request.idempotency_key, "confirmed-action");
        ready(Ok(serde_json::from_value(
            json!({"credits":{"usedUnits":0},"windows":[],
            "resets":{"window":{"availableCount":0},"monthlyFull":{"availableCount":0}},
            "replayed":false,"appliedAt":"2026-10-30T00:00:00Z"}),
        )
        .unwrap()))
    }
    fn web_search(
        &self,
        _: WebSearchRequest,
        _: CancellationToken,
    ) -> ManagedFuture<WebSearchResponse> {
        ready(Err(ManagedError::TokenMissing))
    }
    fn catalog(&self, provider: &str, _: CancellationToken) -> ManagedFuture<ManagedCatalog> {
        let entry: ModelEntry = serde_json::from_value(json!({"modelId":"fixture-model",
        "displayName":"Fixture model","status":"active",
        "metadata":{"reasoning":{"supported":true,"effortOptions":["low","high"]},
            "capabilityOverrideFields":["contextWindow","maxOutputTokens"]},
        "capabilities":dim_agent_types::CatalogCapabilities {
            reasoning: true,
            ..dim_agent_types::CatalogCapabilities::with_limits(32_000, 128)
        }}))
        .unwrap();
        let mut models = vec![ManagedModel {
            entry,
            protocol: ModelProtocol::OpenaiCompatible,
            unavailable_reason: None,
            zdr: false,
        }];
        match *self.0.limited.lock().unwrap() {
            Limited::Evolved => {
                let entry = &mut models[0].entry;
                entry.capabilities.context_window = Some(64_000);
                entry.capabilities.max_output_tokens = Some(256);
                entry.capabilities.reasoning = true;
                entry.capabilities.vision = true;
                entry.capabilities.modalities =
                    ["text", "image"].into_iter().map(str::to_owned).collect();
                let metadata = entry.metadata.get_or_insert_default();
                let reasoning = metadata.reasoning.get_or_insert_default();
                reasoning.supported = true;
                reasoning.effort_options = Some(
                    ["low", "medium", "high", "xhigh"]
                        .into_iter()
                        .map(str::to_owned)
                        .collect(),
                );
                reasoning.effort = Some("high".into());
            }
            Limited::Stripped => {
                let entry = &mut models[0].entry;
                entry.capabilities.reasoning = false;
                entry.metadata = None;
            }
            _ => {}
        }
        match *self.0.limited.lock().unwrap() {
            Limited::Absent | Limited::Evolved | Limited::Stripped => {}
            Limited::ProviderModels(rows) => {
                let (_, id) = rows.iter().find(|(name, _)| *name == provider).unwrap();
                models[0].entry.model_id = (*id).to_owned();
            }
            Limited::EmptyModalities => {
                let empty = |id: &str, vision: bool| -> ManagedModel {
                    let entry: ModelEntry = serde_json::from_value(json!({
                        "modelId": id, "displayName": id, "status": "active",
                        "capabilities": dim_agent_types::CatalogCapabilities {
                            vision,
                            ..dim_agent_types::CatalogCapabilities::with_limits(1_048_576, 65_536)
                        }
                    }))
                    .unwrap();
                    let mut entry = entry;
                    entry.capabilities.modalities.clear();
                    ManagedModel {
                        entry,
                        protocol: ModelProtocol::OpenaiCompatible,
                        unavailable_reason: None,
                        zdr: false,
                    }
                };
                models.push(empty("gemini-2.5-flash", true));
                models.push(empty("zzzz-managed-vision", true));
                models.push(empty("zzzz-managed-text", false));
            }
            Limited::Delisted => models.clear(),
            Limited::ProviderUnavailable => return ready(Err(ManagedError::Transient)),
            Limited::Available => {
                let entry: ModelEntry = serde_json::from_value(json!({"modelId":"limited-model",
                    "displayName":"Limited model","status":"active",
                    "capabilities":dim_agent_types::CatalogCapabilities::with_limits(64_000, 256)}))
                .unwrap();
                models.push(ManagedModel {
                    entry,
                    protocol: ModelProtocol::OpenaiCompatible,
                    unavailable_reason: None,
                    zdr: false,
                });
            }
            Limited::Unavailable => {
                let entry: ModelEntry = serde_json::from_value(json!({"modelId":"limited-model",
                    "displayName":"Limited model","status":"active",
                    "capabilities":dim_agent_types::CatalogCapabilities::default()}))
                .unwrap();
                models.push(ManagedModel {
                    entry,
                    protocol: ModelProtocol::OpenaiCompatible,
                    unavailable_reason: Some("limits_undeclared".into()),
                    zdr: false,
                });
            }
            Limited::Unidentified => {
                let listed = |id: &str, entry: Value| -> ModelEntry {
                    let mut value: Value = entry;
                    value["metadata"]["matchedProviderId"] = json!("dimcode-api-oauth");
                    value["metadata"]["matchedModelId"] = json!(id);
                    value["metadata"]["matchStrategy"] = json!("dim-oauth-exact");
                    serde_json::from_value(value).unwrap()
                };
                let entry = listed(
                    "house-deployment",
                    json!({"modelId":"house-deployment",
                    "displayName":"House deployment","status":"active",
                    "capabilities":dim_agent_types::CatalogCapabilities::default()}),
                );
                models.push(ManagedModel {
                    entry,
                    protocol: ModelProtocol::OpenaiCompatible,
                    unavailable_reason: Some("limits_undeclared".into()),
                    zdr: false,
                });
                let entry = listed(
                    "house-partial",
                    json!({"modelId":"house-partial",
                    "displayName":"House partial","status":"active",
                    "metadata":{"capabilityOverrideFields":["contextWindow"]},
                    "capabilities":dim_agent_types::CatalogCapabilities {
                        context_window: Some(200_000), ..Default::default() }}),
                );
                models.push(ManagedModel {
                    entry,
                    protocol: ModelProtocol::OpenaiCompatible,
                    unavailable_reason: Some("limits_undeclared".into()),
                    zdr: false,
                });
            }
        }
        ready(Ok(ManagedCatalog {
            account: self.0.account.lock().unwrap().clone(),
            models,
        }))
    }
    fn credential(&self, _: &str, _: &str) -> ManagedFuture<CredentialLease> {
        ready(Ok(self.lease("initial-fixture-secret", "initial")))
    }
    fn authorize_execution<'a>(
        &'a self,
        _: &'a CredentialLease,
        _: &'a str,
        _: &'a ExecutionAuthorization,
        _: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ManagedError>> {
        Box::pin(async move {
            if !self.0.bound_writes {
                return Err(ManagedError::ExecutionDenied);
            }
            let entered = self.0.execution.lock().unwrap().take();
            if let Some(entered) = entered {
                let _ = entered.send(());
            }
            let gate = self.0.gate.lock().unwrap().clone();
            if let Some(gate) = gate {
                let _ = gate.acquire().await;
            }
            Ok(())
        })
    }
    fn recover_rejected(&self, _: &CredentialLease) -> ManagedFuture<CredentialLease> {
        self.0.recovered.fetch_add(1, Ordering::SeqCst);
        ready(Ok(self.lease("recovered-fixture-secret", "recovered")))
    }
    fn finish_rejected(&self, _: &CredentialLease) -> ManagedFuture<()> {
        ready(Ok(()))
    }
    fn quiesce(&self) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }
}
struct FixturePlugin(Arc<Fixture>);
impl Plugin for FixturePlugin {
    type Deps = ();
    fn name(&self) -> &str {
        "ManagedFixture"
    }
    async fn apply(&self, ctx: &Ctx, (): ()) -> rutis::Result {
        ctx.provide_as::<dyn ManagedProvider>(Arc::new(Provider(self.0.clone())))?;
        Ok(())
    }
}

pub(super) async fn bound_client(server: &RunningServer) -> Client {
    let mut restricted = open_local(server).await;
    let hello=restricted.rpc("hello",json!({"protocolVersion":4,"clientKind":"other","features":["session.submit.authorization"],"submissionAuthorization":{"providerId":"managed-fixture","claims":{}}})).await;
    assert_ok(&hello);
    assert!(
        hello["result"]["features"]
            .as_array()
            .unwrap()
            .contains(&json!("session.submit.authorization")),
        "{hello}"
    );
    restricted
}

async fn open_local(server: &RunningServer) -> Client {
    Client {
        transport: Transport::Unix(BufReader::new(
            UnixStream::connect(server.unix_path.as_ref().unwrap())
                .await
                .unwrap(),
        )),
        id: 0,
        notices: vec![],
        instance: Value::Null,
        features: Value::Null,
    }
}

pub(super) fn approval_provider() -> ManagedProviderRow {
    fixture_row(true).1
}

pub(super) fn provider_models(rows: &'static [(&'static str, &'static str)]) -> ManagedProviderRow {
    let (fixture, row) = fixture_row(false);
    *fixture.limited.lock().unwrap() = Limited::ProviderModels(rows);
    row
}

pub(super) fn account_with_logout() -> (ManagedProviderRow, impl FnOnce()) {
    let (fixture, row) = fixture_row(false);
    (row, move || {
        fixture.account.lock().unwrap().account = None;
    })
}

fn fixture_row(bound_writes: bool) -> (Arc<Fixture>, ManagedProviderRow) {
    let fixture = Arc::new(Fixture {
        bound_writes,
        base_url: "http://127.0.0.1:1/v1".into(),
        account: StdMutex::new(
            serde_json::from_value(json!({
                "credentialEpoch":"private-epoch", "generation":1,
                "account":{"issuer":"https://accounts.example", "subject":"fixture",
                    "email":"private@example.com", "name":"Private name", "grantedScopes":[]}
            }))
            .unwrap(),
        ),
        limited: StdMutex::new(Limited::Absent),
        recovered: AtomicUsize::new(0),
        released: StdMutex::new(vec![]),
        execution: StdMutex::new(None),
        gate: StdMutex::new(None),
        watch: watch::channel(Some(true)).0,
    });
    let provider = fixture.clone();
    (
        fixture,
        ManagedProviderRow(Arc::new(move |builtins, _| {
            let provider = provider.clone();
            builtins
                .builtins
                .register::<Value, _, _>("ManagedFixture", move |_| {
                    Ok(FixturePlugin(provider.clone()))
                });
            "ManagedFixture".to_owned()
        })),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn managed_model_writes_expose_typed_catalog_recovery() {
    let home = std::env::temp_dir().join(format!(
        "dm-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    std::fs::create_dir_all(&home).unwrap();
    let home = home.canonicalize().unwrap();
    let (fixture, row) = fixture_row(false);
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            product_home: Some(home.clone()),
            target_home: Some(home.join("rust")),
            managed_provider: Some(row),
            ..Default::default()
        },
    )
    .await;
    let mut restricted = open_local(&server).await;
    let auth = json!({"providerId":"managed-fixture","claims":{}});
    let hello = restricted
        .rpc(
            "hello",
            json!({
                "protocolVersion": 4, "clientKind": "other",
                "features": [
                    "session.submit.authorization",
                    "session.submit.authorization.binding",
                    "session.model.update.expectedModel"
                ],
                "submissionAuthorization": auth
            }),
        )
        .await;
    assert_ok(&hello);
    let features = hello["result"]["features"].as_array().unwrap();
    assert!(features.contains(&json!("session.history")));
    assert!(features.contains(&json!("session.submit.authorization.binding")));
    assert!(!features.contains(&json!("session.model.update.expectedModel")));
    assert!(!features.contains(&json!("session.submit.authorization")));
    let denied = restricted.rpc("session.submit",json!({"sessionId":"missing","branchId":"main",
        "submissionId":uuid::Uuid::new_v4().to_string(),"mode":"queue","text":"denied","authorization":auth})).await;
    assert_eq!(
        denied["error"]["data"]["appError"], "unknown_method",
        "{denied}"
    );
    let mut client = Client::new_version(&server, false, 3).await;
    let refreshed = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&refreshed);
    let mut version = refreshed["result"]["version"].as_u64().unwrap();
    for change in ["generation", "epoch", "identity", "logout"] {
        let account = {
            let mut account = fixture.account.lock().unwrap();
            account.generation += 1;
            match change {
                "epoch" => account.credential_epoch = "private-recovered-epoch".into(),
                "identity" => account.account.as_mut().unwrap().subject = "other-account".into(),
                "logout" => account.account = None,
                _ => {}
            }
            account.account.clone()
        };
        for (method, fields) in [
            ("provider.models.set_enabled", json!({"modelIds":[]})),
            (
                "provider.models.edit",
                json!({"modelId":"fixture-model","edit":{"displayName":"Edited"}}),
            ),
            ("provider.models.reset", json!({"modelId":"fixture-model"})),
            (
                "provider.preferences.update",
                json!({"modelId":"fixture-model","patch":{"reasoningEffort":{"action":"set","value":"high"}}}),
            ),
        ] {
            let mut params = fields.as_object().unwrap().clone();
            params.insert("providerId".into(), json!("managed-fixture"));
            params.insert("expectedVersion".into(), json!(version));
            let stale = client.rpc(method, Value::Object(params.clone())).await;
            assert_eq!(stale["error"]["code"], -32000, "{method}: {stale}");
            assert_eq!(
                stale["error"]["data"],
                json!({
                    "appError":"provider_catalog_stale", "providerId":"managed-fixture",
                    "expectedVersion":version, "currentVersion":version,
                    "issuer":account.as_ref().map(|account| &account.issuer),
                    "subject":account.as_ref().map(|account| &account.subject),
                    "requiredAction":if account.is_some() { "provider.refresh" } else { "account.login" }
                }),
                "{change}, {method}: {stale}"
            );
            params.insert("expectedVersion".into(), json!(version - 1));
            let conflict = client.rpc(method, Value::Object(params)).await;
            assert_eq!(
                conflict["error"]["data"],
                json!({"appError":"provider_conflict"}),
                "{method}: {conflict}"
            );
        }
        let read = client
            .rpc(
                "provider.management",
                json!({"providerId":"managed-fixture"}),
            )
            .await;
        assert_ok(&read);
        assert_eq!(read["result"]["providers"][0]["version"], version);
        if account.is_some() {
            let refreshed = client
                .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
                .await;
            assert_ok(&refreshed);
            assert_eq!(refreshed["result"]["version"], version + 1);
            let retried = client
                .rpc(
                    "provider.models.set_enabled",
                    json!({"providerId":"managed-fixture",
                "expectedVersion":version + 1,"modelIds":[]}),
                )
                .await;
            assert_ok(&retried);
            assert_eq!(retried["result"]["version"], version + 2);
            version += 2;
        }
    }
    assert_ok(&client.rpc("daemon.shutdown", json!({})).await);
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_injected_managed_provider_serves_accounts_and_recovers_credentials() {
    let home = std::env::temp_dir().join(format!(
        "dm-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    std::fs::create_dir_all(&home).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
    let home = home.canonicalize().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let seen = Arc::new(StdMutex::new(vec![]));
    let seen_handler = seen.clone();
    let app = Router::new().route("/v1/chat/completions", post(move |headers: axum::http::HeaderMap| {
        let seen = seen_handler.clone();
        async move {
            let bearer = headers.get("authorization").unwrap().to_str().unwrap().to_owned();
            seen.lock().unwrap().push(bearer.clone());
            if bearer == "Bearer initial-fixture-secret" {
                return axum::response::Response::builder().status(StatusCode::UNAUTHORIZED)
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"error":{"message":"rejected"}}"#)).unwrap();
            }
            axum::response::Response::builder().header("content-type", "text/event-stream").body(Body::from(concat!(
                "data: {\"id\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"managed reply\"},\"finish_reason\":null}]}\n\n",
                "data: {\"id\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n"))).unwrap()
        }
    }));
    let http = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let fixture = Arc::new(Fixture {
        bound_writes: false,
        base_url: base,
        account: StdMutex::new(AccountSnapshot {
            credential_epoch: "epoch".into(),
            generation: 1,
            account: Some(AccountView {
                issuer: "https://accounts.example".into(),
                subject: "fixture".into(),
                uid: None,
                email: Some("fixture@example.com".into()),
                name: Some("Fixture".into()),
                granted_scopes: vec!["model".into()],
            }),
        }),
        limited: StdMutex::new(Limited::Absent),
        recovered: AtomicUsize::new(0),
        released: StdMutex::new(vec![]),
        execution: StdMutex::new(None),
        gate: StdMutex::new(None),
        watch: watch::channel(Some(true)).0,
    });
    let provider = fixture.clone();
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_local_execution(
        &mut builder,
        ModelProviderPlugin::process,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: home.join("output"),
        },
        dim_agent_capabilities::timeline_tree::BranchToolConfig::default(),
    );
    dim_app_server::permissions::rules::install(&mut builder);
    builder
        .session_value(Arc::new(HistoryRenderer::default()))
        .session_value(Arc::new(PrepareContextHost(Arc::new(IdentityContext))))
        .session_value(Arc::new(ContextModelHost(None)))
        .session_value(Arc::new(CompactionStrategyHost(None)))
        .require_feature(
            Feature::new("PrepareModelHost").session("PrepareModelHost", |names| {
                Ok(Box::new(DefaultPrepareModelPlugin::new(names)?))
            }),
        );
    let assets = web_entry::frontend_fixture();
    let config = ServerConfig {
        unix_path: Some(home.join("daemon.sock")),
        product_home: Some(home.clone()),
        target_home: Some(home.join("rust")),
        web_assets: Some(assets.clone()),
        managed_provider: Some(ManagedProviderRow(Arc::new(move |builtins, _| {
            let provider = provider.clone();
            builtins
                .builtins
                .register::<Value, _, _>("ManagedFixture", move |_| {
                    Ok(FixturePlugin(provider.clone()))
                });
            "ManagedFixture".to_owned()
        }))),
        session_defaults: dim_agent_runtime::SessionConfig {
            tools: Some(["read"].map(String::from).to_vec()),
            ..Default::default()
        },
        ..Default::default()
    };
    let server = serve(builder, config).await.unwrap();
    let mut client = Client::new_version(&server, false, 3).await;
    let opened = client.rpc("web.open", json!({"port":0})).await;
    assert_ok(&opened);
    let address = opened["result"]["address"].as_str().unwrap();
    let token = opened["result"]["url"]
        .as_str()
        .unwrap()
        .split_once("#bootstrap=")
        .unwrap()
        .1;
    let (status, head, _) = web_entry::http(
        address,
        web_entry::post(
            address,
            "/api/auth/exchange",
            &format!("http://{address}"),
            &json!({"token":token}).to_string(),
        ),
    )
    .await;
    assert_eq!(status, 204);
    let cookie = head
        .lines()
        .find_map(|line| line.strip_prefix("set-cookie: "))
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let mut web = web_entry::web_client(address, cookie).await;
    for method in [
        "account.providers",
        "account.status",
        "account.usage",
        "account.referral",
        "account.reset_batches",
        "account.apply_reset",
        "account.recover",
        "account.login.status",
        "provider.management",
    ] {
        assert!(web.features.as_array().unwrap().contains(&json!(method)));
        let params = match method {
            "account.providers" => json!({}),
            "account.login.status" => {
                json!({"providerId":"managed-fixture","attemptId":"failed-attempt"})
            }
            "account.apply_reset" => json!({"providerId":"managed-fixture","subscriptionId":42,
                "resetType":"window","idempotencyKey":"confirmed-action"}),
            _ => json!({"providerId":"managed-fixture"}),
        };
        let reply = web.rpc(method, params).await;
        assert_ok(&reply);
        for secret in [
            "initial-fixture-secret",
            "private-error-secret",
            "refresh_token",
        ] {
            assert!(!reply.to_string().contains(secret), "{method}");
        }
        if method == "account.providers" {
            assert_eq!(
                reply["result"][0]["defaultDirectory"],
                "https://accounts.example"
            );
        }
    }
    assert_eq!(
        web.rpc(
            "account.login.begin",
            json!({"providerId":"managed-fixture",
        "directory":"https://accounts.example"})
        )
        .await["error"]["data"]["appError"],
        "account_invalid_input"
    );
    assert_eq!(
        web.rpc("account.logout", json!({"providerId":"managed-fixture"}))
            .await["result"]["generation"],
        1
    );
    assert_eq!(
        web.rpc("daemon.shutdown", json!({})).await["error"]["data"]["appError"],
        "unknown_method"
    );
    assert_eq!(
        web.rpc(
            "account.referral",
            json!({"providerId":"managed-fixture",
        "issuer":"https://attacker.invalid"})
        )
        .await["error"]["code"],
        -32602
    );
    assert_eq!(
        client.rpc("account.providers", json!({})).await["result"][0]["providerId"],
        "managed-fixture"
    );
    let status = client
        .rpc("account.status", json!({"providerId":"managed-fixture"}))
        .await;
    assert_eq!(status["result"]["account"]["email"], "fixture@example.com");
    let usage = client
        .rpc("account.usage", json!({"providerId":"managed-fixture"}))
        .await;
    assert_eq!(usage["result"]["credits"]["totalUnits"], 300000);
    assert_eq!(usage["result"]["windows"][0]["durationHours"], 5);
    assert_eq!(
        client
            .rpc("account.usage", json!({"providerId":"other"}))
            .await["error"]["data"]["appError"],
        "account_required"
    );
    let error = client
        .rpc("account.status", json!({"providerId":"fail"}))
        .await;
    assert_eq!(error["error"]["data"]["appError"], "account_invalid_store");
    let failed = client
        .rpc(
            "account.login.status",
            json!({"providerId":"managed-fixture","attemptId":"failed-attempt"}),
        )
        .await;
    assert_eq!(
        failed["result"],
        json!({"status":"failed","error":"Login failed"})
    );
    assert_eq!(
        client
            .rpc(
                "account.credential",
                json!({"providerId":"managed-fixture"})
            )
            .await["error"]["code"],
        -32601
    );
    let unrefreshed = client
        .rpc(
            "provider.management",
            json!({"providerId":"managed-fixture"}),
        )
        .await;
    assert_ok(&unrefreshed);
    assert_eq!(
        unrefreshed["result"]["providers"][0]["version"],
        Value::Null
    );
    assert_eq!(unrefreshed["result"]["providers"][0]["models"], Value::Null);
    assert_ok(
        &client
            .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
            .await,
    );
    assert_ok(&client.rpc("provider.models.edit", json!({"providerId":"managed-fixture","expectedVersion":1,"modelId":"fixture-model","edit":{"displayName":"Edited fixture"}})).await);
    assert_ok(&client.rpc("provider.preferences.update", json!({"providerId":"managed-fixture","expectedVersion":2,"modelId":"fixture-model","patch":{"reasoningEffort":{"action":"set","value":"high"}}})).await);
    assert_ok(
        &client
            .rpc(
                "provider.models.set_enabled",
                json!({"providerId":"managed-fixture","expectedVersion":3,"modelIds":[]}),
            )
            .await,
    );
    let same_account = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&same_account);
    assert_eq!(
        same_account["result"]["models"][0]["name"],
        "Edited fixture"
    );
    assert_eq!(
        same_account["result"]["disabledModelIds"],
        json!(["fixture-model"])
    );
    let retained = client
        .rpc(
            "provider.management",
            json!({"providerId":"managed-fixture"}),
        )
        .await;
    assert_eq!(
        retained["result"]["providers"][0]["preferences"]["fixture-model"]["reasoningEffort"],
        "high"
    );
    assert_ok(&client.rpc("provider.models.set_enabled", json!({"providerId":"managed-fixture","expectedVersion":5,"modelIds":["fixture-model"]})).await);
    *fixture.limited.lock().unwrap() = Limited::Unavailable;
    let mixed = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&mixed);
    assert_eq!(mixed["result"]["disabledModelIds"], json!([]));
    let startup = client
        .rpc(
            "session.create",
            json!({"cwd":home,
        "model":{"provider":"managed-fixture","modelId":"limited-model"},
        "startup":{"contextWindow":64000,"maxOutputTokens":256}}),
        )
        .await;
    assert_ok(&startup);
    let startup_id = startup["result"]["sessionId"].as_str().unwrap();
    for turn in 0..2 {
        if turn == 1 {
            assert_ok(
                &client
                    .rpc(
                        "session.model.update",
                        json!({"sessionId":startup_id,"branchId":"main",
                "modelPreferences":{"reasoningEffort":{"action":"clear"}}}),
                    )
                    .await,
            );
        }
        assert_ok(
            &client
                .rpc(
                    "session.submit",
                    json!({"sessionId":startup_id,"branchId":"main","text":"startup"}),
                )
                .await,
        );
        assert_ok(
            &client
                .rpc(
                    "session.idle",
                    json!({"sessionId":startup_id,"branchId":"main"}),
                )
                .await,
        );
        assert_eq!(
            seen.lock().unwrap().len(),
            (turn + 1) * 2,
            "managed startup reaches the relay with adopted limits"
        );
    }
    let unchanged = client
        .rpc("provider.catalog", json!({"providerId":"managed-fixture"}))
        .await;
    assert_eq!(
        unchanged["result"]["catalog"]["models"][1]["unavailableReason"],
        "limits_undeclared"
    );
    let listed = client
        .rpc(
            "provider.management",
            json!({"providerId":"managed-fixture"}),
        )
        .await;
    assert_eq!(
        listed["result"]["providers"][0]["models"][1]["unavailableReason"],
        "limits_undeclared"
    );
    let actions = listed["result"]["providers"][0]["models"][1]["actions"]
        .as_array()
        .unwrap()
        .clone();
    assert!(!actions.contains(&json!("set_enabled")), "{actions:?}");
    assert!(actions.contains(&json!("edit")), "{actions:?}");
    let actions = listed["result"]["providers"][0]["models"][0]["actions"]
        .as_array()
        .unwrap()
        .clone();
    assert!(actions.contains(&json!("set_enabled")), "{actions:?}");
    assert_ok(
        &client
            .rpc(
                "provider.models.set_enabled",
                json!({"providerId":"managed-fixture","expectedVersion":7,
                    "modelIds":["fixture-model","limited-model"]}),
            )
            .await,
    );
    let omitted = client
        .rpc(
            "provider.models.set_enabled",
            json!({"providerId":"managed-fixture","expectedVersion":8,
                "modelIds":["fixture-model"]}),
        )
        .await;
    assert_ok(&omitted);
    assert_eq!(omitted["result"]["disabledModelIds"], json!([]));
    *fixture.limited.lock().unwrap() = Limited::Available;
    let usable = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&usable);
    assert_eq!(usable["result"]["disabledModelIds"], json!([]));
    let disabled = client
        .rpc(
            "provider.models.set_enabled",
            json!({"providerId":"managed-fixture","expectedVersion":10,
                "modelIds":["fixture-model"]}),
        )
        .await;
    assert_ok(&disabled);
    assert_eq!(
        disabled["result"]["disabledModelIds"],
        json!(["limited-model"])
    );
    *fixture.limited.lock().unwrap() = Limited::Unavailable;
    let frozen = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&frozen);
    assert_eq!(
        frozen["result"]["disabledModelIds"],
        json!(["limited-model"])
    );
    let named = client
        .rpc(
            "provider.models.set_enabled",
            json!({"providerId":"managed-fixture","expectedVersion":12,
                "modelIds":["fixture-model","limited-model"]}),
        )
        .await;
    assert_ok(&named);
    assert_eq!(
        named["result"]["disabledModelIds"],
        json!(["limited-model"])
    );
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":home,"model":{"provider":"managed-fixture","modelId":"fixture-model"}}),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap();
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":sid,"branchId":"main","text":"Hello"}),
            )
            .await,
    );
    server
        .agent()
        .unwrap()
        .get_session(sid)
        .unwrap()
        .idle("main")
        .await
        .unwrap();
    let history = client
        .rpc(
            "session.history",
            json!({"sessionId":sid,"branchId":"main","after":0,"limit":1000}),
        )
        .await;
    assert_ok(&history);
    let history = history.to_string();
    assert!(history.contains("managed reply"), "{history}");
    assert!(!history.contains("fixture-secret"));
    assert_eq!(
        *seen.lock().unwrap(),
        [
            "Bearer initial-fixture-secret",
            "Bearer recovered-fixture-secret",
            "Bearer initial-fixture-secret",
            "Bearer recovered-fixture-secret",
            "Bearer initial-fixture-secret",
            "Bearer recovered-fixture-secret"
        ]
    );
    assert_eq!(fixture.recovered.load(Ordering::SeqCst), 3);
    let selected = client
        .rpc(
            "provider.select",
            json!({"cwd":home,"providerId":"managed-fixture","modelId":"fixture-model"}),
        )
        .await;
    assert_ok(&selected);
    *fixture.limited.lock().unwrap() = Limited::ProviderUnavailable;
    let unavailable_default = client
        .rpc(
            "session.create",
            json!({"cwd":home,"model":{"modelId":"fixture-model"},"startup":{}}),
        )
        .await;
    let message = unavailable_default["error"]["message"].as_str().unwrap();
    assert!(message.contains("Model is unavailable"), "{message}");
    assert!(message.contains("catalog error:"), "{message}");
    assert!(
        message.contains("Managed account operation failed"),
        "{message}"
    );
    *fixture.limited.lock().unwrap() = Limited::Unavailable;
    let default_provider = uuid::Uuid::new_v4().to_string();
    assert_ok(&client.rpc("provider.create", json!({"providerId":default_provider,
        "displayName":"Default provider","enabled":true,
        "connection":{"driverKind":"openai-compatible","baseUrl":"http://127.0.0.1:1/v1","auth":{"type":"anonymous"}},
        "models":[{"modelId":"default-model","displayName":"Default model","status":"active",
            "capabilities":dim_agent_types::CatalogCapabilities::with_limits(32000,128)}]})).await);
    assert_ok(
        &client
            .rpc(
                "provider.select",
                json!({"cwd":home,"providerId":default_provider,"modelId":"default-model",
                    "expectedVersion":selected["result"]["version"]}),
            )
            .await,
    );
    *fixture.limited.lock().unwrap() = Limited::ProviderUnavailable;
    let unavailable = client
        .rpc("provider.catalog", json!({"providerId":"managed-fixture"}))
        .await;
    assert!(unavailable.get("error").is_some(), "{unavailable}");
    for duplicate in [false, true] {
        let provider_id = uuid::Uuid::new_v4().to_string();
        assert_ok(&client.rpc("provider.create", json!({"providerId":provider_id,
            "displayName":"Healthy provider","enabled":true,
            "connection":{"driverKind":"openai-compatible","baseUrl":"http://127.0.0.1:1/v1","auth":{"type":"anonymous"}},
            "models":[{"modelId":"reachable-model","displayName":"Reachable model","status":"active",
                "capabilities":dim_agent_types::CatalogCapabilities::with_limits(32000,128)}]})).await);
        let found = client
            .rpc(
                "session.create",
                json!({"cwd":home,"model":{"modelId":"reachable-model"},"startup":{}}),
            )
            .await;
        if duplicate {
            assert!(
                found["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("ambiguous"),
                "{found}"
            );
        } else {
            assert_ok(&found);
            assert_eq!(found["result"]["model"]["providerId"], provider_id);
        }
    }
    let explicit = client
        .rpc(
            "session.create",
            json!({"cwd":home,"model":{"provider":"managed-fixture","modelId":"fixture-model"},"startup":{}}),
        )
        .await;
    assert!(explicit.get("error").is_some(), "{explicit}");
    *fixture.limited.lock().unwrap() = Limited::Unavailable;
    {
        let mut account = fixture.account.lock().unwrap();
        account.generation += 1;
        account.account.as_mut().unwrap().subject = "different-account".into();
    }
    let stale = client
        .rpc(
            "provider.management",
            json!({"providerId":"managed-fixture"}),
        )
        .await;
    assert_ok(&stale);
    assert_eq!(stale["result"]["providers"][0]["version"], 13);
    assert_eq!(
        stale["result"]["providers"][0]["models"][0]["unavailableReason"],
        "account_changed"
    );
    assert!(
        !stale["result"]["providers"][0]["actions"]
            .as_array()
            .unwrap()
            .contains(&json!("preferences.update"))
    );
    let changed = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&changed);
    assert_eq!(changed["result"]["models"][0]["name"], "Fixture model");
    assert_eq!(changed["result"]["disabledModelIds"], json!([]));
    let cleared = client
        .rpc(
            "provider.management",
            json!({"providerId":"managed-fixture"}),
        )
        .await;
    assert_eq!(cleared["result"]["providers"][0]["preferences"], json!({}));
    {
        let mut account = fixture.account.lock().unwrap();
        account.generation += 1;
        account.account = None;
    }
    let signed_out = client
        .rpc(
            "provider.management",
            json!({"providerId":"managed-fixture"}),
        )
        .await;
    assert_ok(&signed_out);
    assert_eq!(signed_out["result"]["providers"][0]["version"], 14);
    assert_eq!(
        signed_out["result"]["providers"][0]["models"][0]["unavailableReason"],
        "account_required"
    );
    assert_ok(&client.rpc("daemon.shutdown", json!({})).await);
    server.join().await.unwrap();
    let mut released = fixture.released.lock().unwrap().clone();
    released.sort();
    assert_eq!(
        released,
        [
            "initial",
            "initial",
            "initial",
            "recovered",
            "recovered",
            "recovered"
        ]
    );
    http.abort();
    std::fs::remove_dir_all(assets).unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_managed_model_made_usable_by_its_edit_is_governed_by_its_effective_limits() {
    let home = std::env::temp_dir().join(format!(
        "dm-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    std::fs::create_dir_all(&home).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
    let home = home.canonicalize().unwrap();
    let fixture = Arc::new(Fixture {
        bound_writes: false,
        base_url: "http://127.0.0.1:1/v1".into(),
        account: StdMutex::new(AccountSnapshot {
            credential_epoch: "epoch".into(),
            generation: 1,
            account: Some(AccountView {
                issuer: "https://accounts.example".into(),
                subject: "fixture".into(),
                uid: None,
                email: Some("fixture@example.com".into()),
                name: Some("Fixture".into()),
                granted_scopes: vec!["model".into()],
            }),
        }),
        limited: StdMutex::new(Limited::Unavailable),
        recovered: AtomicUsize::new(0),
        released: StdMutex::new(vec![]),
        execution: StdMutex::new(None),
        gate: StdMutex::new(None),
        watch: watch::channel(Some(true)).0,
    });
    let provider = fixture.clone();
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_local_execution(
        &mut builder,
        ModelProviderPlugin::process,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: home.join("output"),
        },
        dim_agent_capabilities::timeline_tree::BranchToolConfig::default(),
    );
    dim_app_server::permissions::rules::install(&mut builder);
    builder
        .session_value(Arc::new(HistoryRenderer::default()))
        .session_value(Arc::new(PrepareContextHost(Arc::new(IdentityContext))))
        .session_value(Arc::new(ContextModelHost(None)))
        .session_value(Arc::new(CompactionStrategyHost(None)))
        .require_feature(
            Feature::new("PrepareModelHost").session("PrepareModelHost", |names| {
                Ok(Box::new(DefaultPrepareModelPlugin::new(names)?))
            }),
        );
    let config = ServerConfig {
        unix_path: Some(home.join("daemon.sock")),
        product_home: Some(home.clone()),
        target_home: Some(home.join("rust")),
        managed_provider: Some(ManagedProviderRow(Arc::new(move |builtins, _| {
            let provider = provider.clone();
            builtins
                .builtins
                .register::<Value, _, _>("ManagedFixture", move |_| {
                    Ok(FixturePlugin(provider.clone()))
                });
            "ManagedFixture".to_owned()
        }))),
        session_defaults: dim_agent_runtime::SessionConfig {
            tools: Some(["read"].map(String::from).to_vec()),
            ..Default::default()
        },
        ..Default::default()
    };
    let server = serve(builder, config).await.unwrap();
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&created);
    assert_eq!(created["result"]["version"], 1);
    let listed = client
        .rpc(
            "provider.management",
            json!({"providerId":"managed-fixture"}),
        )
        .await;
    assert_ok(&listed);
    let models = listed["result"]["providers"][0]["models"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(models[1]["model"]["modelId"], "limited-model");
    assert_eq!(models[1]["unavailableReason"], "limits_undeclared");
    assert!(
        !models[1]["actions"]
            .as_array()
            .unwrap()
            .contains(&json!("set_enabled")),
        "{models:?}"
    );
    assert_ok(
        &client
            .rpc(
                "provider.models.edit",
                json!({"providerId":"managed-fixture","expectedVersion":1,
                    "modelId":"limited-model",
                    "edit":{"contextWindow":128000,"maxOutputTokens":4096}}),
            )
            .await,
    );
    let usable = client
        .rpc(
            "provider.management",
            json!({"providerId":"managed-fixture"}),
        )
        .await;
    assert_ok(&usable);
    assert_eq!(
        usable["result"]["providers"][0]["models"][1]["unavailableReason"],
        Value::Null
    );
    assert!(
        usable["result"]["providers"][0]["models"][1]["actions"]
            .as_array()
            .unwrap()
            .contains(&json!("set_enabled")),
        "the model's own edit makes it toggleable"
    );
    let disabled = client
        .rpc(
            "provider.models.set_enabled",
            json!({"providerId":"managed-fixture","expectedVersion":2,
                "modelIds":["fixture-model"]}),
        )
        .await;
    assert_ok(&disabled);
    assert_eq!(
        disabled["result"]["disabledModelIds"],
        json!(["limited-model"])
    );
    let reread = client
        .rpc(
            "provider.management",
            json!({"providerId":"managed-fixture"}),
        )
        .await;
    assert_eq!(
        reread["result"]["providers"][0]["models"][1]["enabled"],
        false
    );
    let enabled = client
        .rpc(
            "provider.models.set_enabled",
            json!({"providerId":"managed-fixture","expectedVersion":3,
                "modelIds":["fixture-model","limited-model"]}),
        )
        .await;
    assert_ok(&enabled);
    assert_eq!(enabled["result"]["disabledModelIds"], json!([]));
    assert_ok(
        &client
            .rpc(
                "provider.models.reset",
                json!({"providerId":"managed-fixture","expectedVersion":4,
                    "modelId":"limited-model"}),
            )
            .await,
    );
    let reset = client
        .rpc(
            "provider.management",
            json!({"providerId":"managed-fixture"}),
        )
        .await;
    assert_ok(&reset);
    assert_eq!(
        reset["result"]["providers"][0]["models"][1]["unavailableReason"],
        "limits_undeclared"
    );
    let omitted = client
        .rpc(
            "provider.models.set_enabled",
            json!({"providerId":"managed-fixture","expectedVersion":5,
                "modelIds":["fixture-model"]}),
        )
        .await;
    assert_ok(&omitted);
    assert_eq!(omitted["result"]["disabledModelIds"], json!([]));
    assert_ok(&client.rpc("daemon.shutdown", json!({})).await);
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_account_identifies_its_models_with_its_prefix_and_aliases() {
    let home = std::env::temp_dir().join(format!(
        "dm-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    std::fs::create_dir_all(&home).unwrap();
    let home = home.canonicalize().unwrap();
    let fixture = Arc::new(Fixture {
        bound_writes: false,
        base_url: "http://127.0.0.1:1/v1".into(),
        account: StdMutex::new(
            serde_json::from_value(json!({
                "credentialEpoch":"epoch", "generation":1,
                "account":{"issuer":"https://accounts.example", "subject":"fixture",
                    "email":"fixture@example.com", "name":"Fixture", "grantedScopes":["model"]}
            }))
            .unwrap(),
        ),
        limited: StdMutex::new(Limited::Unidentified),
        recovered: AtomicUsize::new(0),
        released: StdMutex::new(vec![]),
        execution: StdMutex::new(None),
        gate: StdMutex::new(None),
        watch: watch::channel(Some(true)).0,
    });
    let provider = fixture.clone();
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            product_home: Some(home.clone()),
            target_home: Some(home.join("rust")),
            managed_provider: Some(ManagedProviderRow(Arc::new(move |builtins, _| {
                let provider = provider.clone();
                builtins
                    .builtins
                    .register::<Value, _, _>("ManagedFixture", move |_| {
                        Ok(FixturePlugin(provider.clone()))
                    });
                "ManagedFixture".to_owned()
            }))),
            ..Default::default()
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let refreshed = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&refreshed);
    let mut version = refreshed["result"]["version"].as_u64().unwrap();
    let house = |catalog: &Value| -> usize {
        catalog["result"]["models"]
            .as_array()
            .unwrap()
            .iter()
            .position(|model| model["id"] == "house-deployment")
            .expect("the account lists the model no rule reads")
    };
    let at = house(&refreshed);
    assert_eq!(
        refreshed["result"]["models"][at]["unavailableReason"],
        "limits_undeclared"
    );
    let identified = |reply: &Value, at: usize| -> Value {
        reply["result"]["models"][at]["metadata"]["identification"].clone()
    };
    assert_eq!(
        identified(&refreshed, at),
        Value::Null,
        "an id no rule reads is unidentified, not left without an answer"
    );
    assert_eq!(
        (
            refreshed["result"]["models"][at]["metadata"].get("matchedModelId"),
            refreshed["result"]["models"][at]["metadata"].get("matchedProviderId"),
            refreshed["result"]["models"][at]["metadata"].get("matchStrategy"),
        ),
        (None, None, None),
        "the listing's own record of where it matched does not survive the read"
    );
    let aliased = client
        .rpc(
            "provider.models.edit",
            json!({"providerId":"managed-fixture","expectedVersion":version,
                "modelId":"house-deployment",
                "edit":{"alias":{"action":"set","value":"kimi-k3"}}}),
        )
        .await;
    assert_ok(&aliased);
    let at = house(&aliased);
    assert_eq!(
        aliased["result"]["models"][at]["unavailableReason"],
        Value::Null,
        "{}",
        aliased["result"]["models"][at]
    );
    assert_eq!(
        aliased["result"]["models"][at]["capabilities"]["contextWindow"],
        json!(1_048_576)
    );
    let metadata = &aliased["result"]["models"][at]["metadata"];
    assert_eq!(metadata["identification"]["rule"], "token");
    assert_eq!(metadata["identification"]["narrowedByDisplayName"], false);
    assert_eq!(metadata["matchedProviderId"], "moonshot");
    assert_eq!(metadata["matchedModelId"], "kimi-k3");
    assert_eq!(metadata["matchStrategy"], "moonshot-exact");
    let filled: Vec<(String, u64, String, String)> = metadata["identification"]["filled"]
        .as_array()
        .unwrap()
        .iter()
        .map(|limit| {
            (
                limit["field"].as_str().unwrap().into(),
                limit["value"].as_u64().unwrap(),
                limit["providerId"].as_str().unwrap().into(),
                limit["modelId"].as_str().unwrap().into(),
            )
        })
        .collect();
    assert_eq!(
        filled,
        [
            (
                "contextWindow".to_owned(),
                1_048_576,
                "moonshot".to_owned(),
                "kimi-k3".to_owned()
            ),
            (
                "maxOutputTokens".to_owned(),
                1_048_576,
                "moonshot".to_owned(),
                "kimi-k3".to_owned()
            ),
        ],
        "every supplied limit names its supplier"
    );
    version = aliased["result"]["version"].as_u64().unwrap();
    let partial = |reply: &Value| -> usize {
        reply["result"]["models"]
            .as_array()
            .unwrap()
            .iter()
            .position(|model| model["id"] == "house-partial")
            .expect("the account lists the model that states its own window")
    };
    let partial_edit = client
        .rpc(
            "provider.models.edit",
            json!({"providerId":"managed-fixture","expectedVersion":version,"modelId":"house-partial",
                "edit":{"alias":{"action":"set","value":"kimi-k3"}}}),
        )
        .await;
    assert_ok(&partial_edit);
    let partial_at = partial(&partial_edit);
    assert_eq!(
        partial_edit["result"]["models"][partial_at]["capabilities"]["contextWindow"],
        json!(200_000),
        "the account's own number stands"
    );
    assert_eq!(
        partial_edit["result"]["models"][partial_at]["capabilities"]["maxOutputTokens"],
        json!(1_048_576)
    );
    let limits: Vec<&str> =
        partial_edit["result"]["models"][partial_at]["metadata"]["identification"]["filled"]
            .as_array()
            .unwrap()
            .iter()
            .map(|limit| limit["field"].as_str().unwrap())
            .collect();
    assert_eq!(
        limits,
        ["maxOutputTokens"],
        "a limit the entry states is not one something else supplied"
    );
    version = partial_edit["result"]["version"].as_u64().unwrap();
    let stated = client
        .rpc(
            "provider.management",
            json!({"providerId":"managed-fixture"}),
        )
        .await;
    assert_ok(&stated);
    assert_eq!(
        stated["result"]["providers"][0]["models"][at]["alias"], "kimi-k3",
        "management says what the entry stands for"
    );
    let record = |home: &std::path::Path| -> Value {
        let store = rusqlite::Connection::open(home.join("rust").join("dimcode.sqlite")).unwrap();
        dim_app_server::provider::testing::stored_provider(&store, "managed-fixture")
            .unwrap()
            .unwrap()
    };
    assert_eq!(
        record(&home)["modelConfigOverrides"],
        json!([]),
        "an alias-only edit writes no override for the reset path to leave behind"
    );
    let cleared = client
        .rpc(
            "provider.models.edit",
            json!({"providerId":"managed-fixture","expectedVersion":version,
                "modelId":"house-deployment",
                "edit":{"alias":{"action":"clear"}}}),
        )
        .await;
    assert_ok(&cleared);
    let at = house(&cleared);
    assert_eq!(
        cleared["result"]["models"][at]["unavailableReason"],
        "limits_undeclared"
    );
    assert_eq!(cleared["result"]["models"][at].get("alias"), None);
    assert_eq!(
        identified(&cleared, at),
        Value::Null,
        "the cleared alias leaves nothing naming the id"
    );
    assert_eq!(
        (
            cleared["result"]["models"][at]["metadata"].get("matchedModelId"),
            cleared["result"]["models"][at]["metadata"].get("matchedProviderId"),
            cleared["result"]["models"][at]["metadata"].get("matchStrategy"),
        ),
        (None, None, None),
        "no stale row survives the statement that named it"
    );
    assert_eq!(
        cleared["result"]["models"][at]["missingLimits"],
        json!(["contextWindow", "maxOutputTokens"])
    );
    version = cleared["result"]["version"].as_u64().unwrap();
    let aliased = client
        .rpc(
            "provider.models.edit",
            json!({"providerId":"managed-fixture","expectedVersion":version,
                "modelId":"house-deployment",
                "edit":{"alias":{"action":"set","value":"kimi-k3"}}}),
        )
        .await;
    assert_ok(&aliased);
    let refreshed = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&refreshed);
    let at = house(&refreshed);
    assert_eq!(
        refreshed["result"]["models"][at]["unavailableReason"],
        Value::Null,
        "{}",
        refreshed["result"]["models"][at]
    );
    assert_eq!(
        refreshed["result"]["models"][at]["capabilities"]["contextWindow"],
        json!(1_048_576)
    );
    assert_eq!(
        (
            &refreshed["result"]["models"][at]["metadata"]["identification"],
            &refreshed["result"]["models"][at]["metadata"]["matchedModelId"],
        ),
        (
            &aliased["result"]["models"][at]["metadata"]["identification"],
            &aliased["result"]["models"][at]["metadata"]["matchedModelId"],
        ),
        "a refresh recomputes what the alias names"
    );
    assert_ok(&client.rpc("daemon.shutdown", json!({})).await);
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_limits_only_override_does_not_freeze_refreshed_capabilities() {
    let home = std::env::temp_dir().join(format!(
        "dm-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    std::fs::create_dir_all(&home).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
    let home = home.canonicalize().unwrap();
    let fixture = Arc::new(Fixture {
        bound_writes: false,
        base_url: "http://127.0.0.1:1/v1".into(),
        account: StdMutex::new(AccountSnapshot {
            credential_epoch: "epoch".into(),
            generation: 1,
            account: Some(AccountView {
                issuer: "https://accounts.example".into(),
                subject: "fixture".into(),
                uid: None,
                email: Some("fixture@example.com".into()),
                name: Some("Fixture".into()),
                granted_scopes: vec!["model".into()],
            }),
        }),
        limited: StdMutex::new(Limited::Absent),
        recovered: AtomicUsize::new(0),
        released: StdMutex::new(vec![]),
        execution: StdMutex::new(None),
        gate: StdMutex::new(None),
        watch: watch::channel(Some(true)).0,
    });
    let provider = fixture.clone();
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            product_home: Some(home.clone()),
            target_home: Some(home.join("rust")),
            managed_provider: Some(ManagedProviderRow(Arc::new(move |builtins, _| {
                let provider = provider.clone();
                builtins
                    .builtins
                    .register::<Value, _, _>("ManagedFixture", move |_| {
                        Ok(FixturePlugin(provider.clone()))
                    });
                "ManagedFixture".to_owned()
            }))),
            session_defaults: dim_agent_runtime::SessionConfig {
                tools: Some(["read"].map(String::from).to_vec()),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&created);
    assert_eq!(created["result"]["version"], 1);
    let model = &created["result"]["models"][0];
    assert_eq!(model["capabilities"]["vision"], false);
    assert_eq!(
        model["metadata"]["reasoning"]["effortOptions"],
        json!(["low", "high"]),
        "the old catalog row declares the short list"
    );
    assert_ok(
        &client
            .rpc(
                "provider.models.edit",
                json!({"providerId":"managed-fixture","expectedVersion":1,
                    "modelId":"fixture-model",
                    "edit":{"contextWindow":100000,"maxOutputTokens":8192}}),
            )
            .await,
    );
    *fixture.limited.lock().unwrap() = Limited::Evolved;
    let refreshed = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&refreshed);
    let model = &refreshed["result"]["models"][0];
    assert_eq!(
        model["capabilities"]["contextWindow"],
        json!(100000),
        "the edited window stands"
    );
    assert_eq!(
        model["capabilities"]["maxOutputTokens"],
        json!(8192),
        "the edited output stands"
    );
    assert_eq!(
        model["capabilities"]["vision"], true,
        "the refreshed row's image input reaches the effective entry"
    );
    assert_eq!(
        model["capabilities"]["modalities"],
        json!(["text", "image"])
    );
    assert_eq!(
        model["metadata"]["reasoning"]["effortOptions"],
        json!(["low", "medium", "high", "xhigh"]),
        "the refreshed row's declared efforts reach the effective entry"
    );
    let management = client
        .rpc(
            "provider.management",
            json!({"providerId":"managed-fixture"}),
        )
        .await;
    assert_ok(&management);
    let managed = management["result"]["providers"][0]["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|model| model["model"]["modelId"] == json!("fixture-model"))
        .cloned()
        .expect("the management view lists the model");
    assert_eq!(
        managed["model"]["capabilities"]["vision"], true,
        "the picker reads the refreshed declaration too"
    );
    assert_eq!(
        managed["model"]["metadata"]["reasoning"]["effortOptions"],
        json!(["low", "medium", "high", "xhigh"])
    );
    assert_eq!(
        managed["model"]["capabilities"]["contextWindow"],
        json!(100000)
    );
    assert_ok(&client.rpc("daemon.shutdown", json!({})).await);
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stored_empty_modalities_array_is_resolved_on_the_read() {
    let home = std::env::temp_dir().join(format!(
        "dm-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    std::fs::create_dir_all(&home).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
    let home = home.canonicalize().unwrap();
    let fixture = Arc::new(Fixture {
        bound_writes: false,
        base_url: "http://127.0.0.1:1/v1".into(),
        account: StdMutex::new(AccountSnapshot {
            credential_epoch: "epoch".into(),
            generation: 1,
            account: Some(AccountView {
                issuer: "https://accounts.example".into(),
                subject: "fixture".into(),
                uid: None,
                email: Some("fixture@example.com".into()),
                name: Some("Fixture".into()),
                granted_scopes: vec!["model".into()],
            }),
        }),
        limited: StdMutex::new(Limited::EmptyModalities),
        recovered: AtomicUsize::new(0),
        released: StdMutex::new(vec![]),
        execution: StdMutex::new(None),
        gate: StdMutex::new(None),
        watch: watch::channel(Some(true)).0,
    });
    let provider = fixture.clone();
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            product_home: Some(home.clone()),
            target_home: Some(home.join("rust")),
            managed_provider: Some(ManagedProviderRow(Arc::new(move |builtins, _| {
                let provider = provider.clone();
                builtins
                    .builtins
                    .register::<Value, _, _>("ManagedFixture", move |_| {
                        Ok(FixturePlugin(provider.clone()))
                    });
                "ManagedFixture".to_owned()
            }))),
            session_defaults: dim_agent_runtime::SessionConfig {
                tools: Some(["read"].map(String::from).to_vec()),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let refreshed = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&refreshed);
    let assert_modalities = |models: &Vec<Value>| {
        let model = |id: &str| {
            models
                .iter()
                .find(|model| model["id"] == json!(id))
                .unwrap_or_else(|| panic!("the catalog lists {id}"))
        };
        assert_eq!(
            model("gemini-2.5-flash")["capabilities"]["modalities"],
            json!(["text", "image", "audio", "video"]),
            "the identified row's set, not only the vision fallback"
        );
        assert_eq!(
            model("zzzz-managed-vision")["capabilities"]["modalities"],
            json!(["text", "image"])
        );
        assert_eq!(
            model("zzzz-managed-text")["capabilities"]["modalities"],
            json!(["text"])
        );
    };
    assert_modalities(refreshed["result"]["models"].as_array().unwrap());
    let catalog = client
        .rpc("provider.catalog", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&catalog);
    assert_modalities(catalog["result"]["catalog"]["models"].as_array().unwrap());
    assert_ok(&client.rpc("daemon.shutdown", json!({})).await);
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_explicit_capability_edit_survives_a_same_account_refresh() {
    let home = std::env::temp_dir().join(format!(
        "dm-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    std::fs::create_dir_all(&home).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
    let home = home.canonicalize().unwrap();
    let fixture = Arc::new(Fixture {
        bound_writes: false,
        base_url: "http://127.0.0.1:1/v1".into(),
        account: StdMutex::new(AccountSnapshot {
            credential_epoch: "epoch".into(),
            generation: 1,
            account: Some(AccountView {
                issuer: "https://accounts.example".into(),
                subject: "fixture".into(),
                uid: None,
                email: Some("fixture@example.com".into()),
                name: Some("Fixture".into()),
                granted_scopes: vec!["model".into()],
            }),
        }),
        limited: StdMutex::new(Limited::Absent),
        recovered: AtomicUsize::new(0),
        released: StdMutex::new(vec![]),
        execution: StdMutex::new(None),
        gate: StdMutex::new(None),
        watch: watch::channel(Some(true)).0,
    });
    let provider = fixture.clone();
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            product_home: Some(home.clone()),
            target_home: Some(home.join("rust")),
            managed_provider: Some(ManagedProviderRow(Arc::new(move |builtins, _| {
                let provider = provider.clone();
                builtins
                    .builtins
                    .register::<Value, _, _>("ManagedFixture", move |_| {
                        Ok(FixturePlugin(provider.clone()))
                    });
                "ManagedFixture".to_owned()
            }))),
            session_defaults: dim_agent_runtime::SessionConfig {
                tools: Some(["read"].map(String::from).to_vec()),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&created);
    assert_ok(
        &client
            .rpc(
                "provider.models.edit",
                json!({"providerId":"managed-fixture","expectedVersion":1,
                    "modelId":"fixture-model",
                    "edit":{"reasoning":{"supported":false}}}),
            )
            .await,
    );
    *fixture.limited.lock().unwrap() = Limited::Evolved;
    let refreshed = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&refreshed);
    let model = &refreshed["result"]["models"][0];
    assert_eq!(model["capabilities"]["contextWindow"], 64_000);
    assert_eq!(model["capabilities"]["maxOutputTokens"], 256);
    assert_eq!(
        model["capabilities"]["reasoning"], false,
        "the explicit reasoning edit wins over the refreshed declaration"
    );
    assert_eq!(
        model["metadata"]["reasoning"]["supported"], false,
        "the pin covers the reasoning descriptor the picker reads"
    );
    assert!(
        model["metadata"]["reasoning"]["effortOptions"].is_null()
            || model["metadata"]["reasoning"]["effortOptions"] == json!([]),
        "a pinned-off reasoning offers no efforts: {}",
        model["metadata"]["reasoning"]
    );
    assert_eq!(
        model["capabilities"]["vision"], true,
        "a capability the edit never touched follows the refresh"
    );
    assert_eq!(
        model["capabilities"]["modalities"],
        json!(["text", "image"])
    );
    *fixture.limited.lock().unwrap() = Limited::Absent;
    let refreshed = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&refreshed);
    let model = &refreshed["result"]["models"][0];
    assert_eq!(model["capabilities"]["contextWindow"], 32_000);
    assert_eq!(model["capabilities"]["maxOutputTokens"], 128);
    assert_eq!(model["capabilities"]["reasoning"], false);
    assert_ok(&client.rpc("daemon.shutdown", json!({})).await);
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

async fn override_fixture() -> (RunningServer, Arc<Fixture>, std::path::PathBuf) {
    let home = std::env::temp_dir().join(format!(
        "dm-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    std::fs::create_dir_all(&home).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
    let home = home.canonicalize().unwrap();
    let fixture = Arc::new(Fixture {
        bound_writes: false,
        base_url: "http://127.0.0.1:1/v1".into(),
        account: StdMutex::new(AccountSnapshot {
            credential_epoch: "epoch".into(),
            generation: 1,
            account: Some(AccountView {
                issuer: "https://accounts.example".into(),
                subject: "fixture".into(),
                uid: None,
                email: Some("fixture@example.com".into()),
                name: Some("Fixture".into()),
                granted_scopes: vec!["model".into()],
            }),
        }),
        limited: StdMutex::new(Limited::Absent),
        recovered: AtomicUsize::new(0),
        released: StdMutex::new(vec![]),
        execution: StdMutex::new(None),
        gate: StdMutex::new(None),
        watch: watch::channel(Some(true)).0,
    });
    let provider = fixture.clone();
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            product_home: Some(home.clone()),
            target_home: Some(home.join("rust")),
            managed_provider: Some(ManagedProviderRow(Arc::new(move |builtins, _| {
                let provider = provider.clone();
                builtins
                    .builtins
                    .register::<Value, _, _>("ManagedFixture", move |_| {
                        Ok(FixturePlugin(provider.clone()))
                    });
                "ManagedFixture".to_owned()
            }))),
            session_defaults: dim_agent_runtime::SessionConfig {
                tools: Some(["read"].map(String::from).to_vec()),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .await;
    (server, fixture, home)
}

fn stored(home: &std::path::Path) -> Value {
    let store = rusqlite::Connection::open(home.join("rust").join("dimcode.sqlite")).unwrap();
    dim_app_server::provider::testing::stored_provider(&store, "managed-fixture")
        .unwrap()
        .unwrap()
}

fn rewrite_stored(home: &std::path::Path, record: &Value) {
    let store = rusqlite::Connection::open(home.join("rust").join("dimcode.sqlite")).unwrap();
    dim_app_server::provider::testing::replace_provider(
        &store,
        "managed-fixture",
        record["version"].as_u64().unwrap() as u32,
        &record.to_string(),
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pre_upgrade_capability_edit_is_pinned_on_the_first_read() {
    let (server, fixture, home) = override_fixture().await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&created);
    assert_ok(
        &client
            .rpc(
                "provider.models.edit",
                json!({"providerId":"managed-fixture","expectedVersion":1,
                    "modelId":"fixture-model",
                    "edit":{"reasoning":{"supported":false}}}),
            )
            .await,
    );
    let mut record = stored(&home);
    let marks = &mut record["modelConfigOverrides"][0]["metadata"]["capabilityOverrideFields"];
    *marks = json!(
        marks
            .as_array()
            .unwrap()
            .iter()
            .filter(|field| !matches!(
                field.as_str().unwrap(),
                "toolCalling" | "vision" | "reasoning" | "modalityCapabilities"
            ))
            .cloned()
            .collect::<Vec<_>>()
    );
    assert_eq!(marks, &json!([]));
    if let Some(entry) = record["modelConfigOverrides"][0].as_object_mut() {
        entry.remove("normalizedOverride");
    }
    rewrite_stored(&home, &record);
    let management = client
        .rpc(
            "provider.management",
            json!({"providerId":"managed-fixture"}),
        )
        .await;
    assert_ok(&management);
    let models = management["result"]["providers"][0]["models"]
        .as_array()
        .unwrap();
    let at = models
        .iter()
        .position(|model| model["model"]["modelId"] == json!("fixture-model"))
        .unwrap();
    assert_eq!(
        models[at]["model"]["capabilities"]["reasoning"], false,
        "an unmarked capability edit must survive the first read of the upgrade: {}",
        models[at]["model"]
    );
    *fixture.limited.lock().unwrap() = Limited::Evolved;
    let refreshed = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&refreshed);
    let model = &refreshed["result"]["models"][0];
    assert_eq!(
        model["capabilities"]["reasoning"], false,
        "the unmarked pin must win over the refreshed declaration too"
    );
    assert_eq!(
        model["capabilities"]["vision"], true,
        "a capability the edit never touched follows the refresh"
    );
    assert_eq!(
        model["capabilities"]["modalities"],
        json!(["text", "image"])
    );
    let record = stored(&home);
    let marks = record["modelConfigOverrides"][0]["metadata"]["capabilityOverrideFields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|field| field.as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert!(
        marks.iter().any(|field| field == "reasoning"),
        "the refresh must fasten the pin it carried across: {marks:?}"
    );
    assert_ok(&client.rpc("daemon.shutdown", json!({})).await);
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reasoning_pin_survives_a_row_without_reasoning_metadata() {
    let (server, fixture, home) = override_fixture().await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&created);
    assert_ok(
        &client
            .rpc(
                "provider.models.edit",
                json!({"providerId":"managed-fixture","expectedVersion":1,
                    "modelId":"fixture-model",
                    "edit":{"reasoning":{"supported":true,"effortOptions":["low"]}}}),
            )
            .await,
    );
    *fixture.limited.lock().unwrap() = Limited::Stripped;
    let refreshed = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&refreshed);
    let model = &refreshed["result"]["models"][0];
    assert_eq!(
        model["capabilities"]["reasoning"], true,
        "the pinned reasoning must win over a row that declares none: {}",
        model["capabilities"]
    );
    assert_eq!(
        model["metadata"]["reasoning"]["supported"], true,
        "the pinned descriptor must survive the row without metadata: {}",
        model["metadata"]
    );
    assert_eq!(
        model["metadata"]["reasoning"]["effortOptions"],
        json!(["low"]),
        "the pinned offer must survive the row without metadata"
    );
    let marks = model["metadata"]["capabilityOverrideFields"]
        .as_array()
        .map(|fields| {
            fields
                .iter()
                .map(|field| field.as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    assert!(
        marks.iter().any(|field| field == "reasoning"),
        "the mark must survive the row without metadata, or the next refresh loses the pin: {marks:?}"
    );
    assert_ok(&client.rpc("daemon.shutdown", json!({})).await);
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn limits_marks_survive_a_row_without_metadata() {
    let (server, fixture, home) = override_fixture().await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&created);
    assert_ok(
        &client
            .rpc(
                "provider.models.edit",
                json!({"providerId":"managed-fixture","expectedVersion":1,
                    "modelId":"fixture-model",
                    "edit":{"contextWindow":100000,"maxOutputTokens":8192}}),
            )
            .await,
    );
    *fixture.limited.lock().unwrap() = Limited::Stripped;
    let refreshed = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&refreshed);
    let model = &refreshed["result"]["models"][0];
    assert_eq!(
        model["capabilities"]["contextWindow"],
        json!(100000),
        "the edited window must win over the row without metadata: {}",
        model["capabilities"]
    );
    assert_eq!(
        model["capabilities"]["maxOutputTokens"],
        json!(8192),
        "the edited output must win over the row without metadata"
    );
    let marks = |home: &std::path::Path| {
        let record = stored(home);
        record["modelConfigOverrides"][0]["metadata"]["capabilityOverrideFields"]
            .as_array()
            .map(|fields| {
                fields
                    .iter()
                    .map(|field| field.as_str().unwrap().to_owned())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    assert!(
        marks(&home).iter().any(|field| field == "contextWindow")
            && marks(&home).iter().any(|field| field == "maxOutputTokens"),
        "the stored override must keep the limits marks, or the next refresh reverts the edit: {:?}",
        marks(&home)
    );
    let refreshed = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&refreshed);
    let model = &refreshed["result"]["models"][0];
    assert_eq!(
        model["capabilities"]["contextWindow"],
        json!(100000),
        "the edited window must survive the second refresh too: {}",
        model["capabilities"]
    );
    assert_eq!(
        model["capabilities"]["maxOutputTokens"],
        json!(8192),
        "the edited output must survive the second refresh too"
    );
    assert_ok(&client.rpc("daemon.shutdown", json!({})).await);
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_modality_capabilities_pin_survives_a_row_without_metadata() {
    let (server, fixture, home) = override_fixture().await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&created);
    assert_ok(
        &client
            .rpc(
                "provider.models.edit",
                json!({"providerId":"managed-fixture","expectedVersion":1,
                    "modelId":"fixture-model",
                    "edit":{"modalityCapabilities":["image.generate"]}}),
            )
            .await,
    );
    *fixture.limited.lock().unwrap() = Limited::Stripped;
    let refreshed = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&refreshed);
    let model = &refreshed["result"]["models"][0];
    assert_eq!(
        model["metadata"]["raw"]["imageGeneration"],
        json!(true),
        "the pinned image-generation projection must survive the row without metadata: {}",
        model["metadata"]
    );
    assert_eq!(
        model["metadata"]["raw"]["modalityCapabilities"],
        json!(["image.generate"]),
        "the pinned capability list must survive the row without metadata"
    );
    let marks = model["metadata"]["capabilityOverrideFields"]
        .as_array()
        .map(|fields| {
            fields
                .iter()
                .map(|field| field.as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    assert!(
        marks.iter().any(|field| field == "modalityCapabilities"),
        "the mark must survive the row without metadata, or the next refresh loses the pin: {marks:?}"
    );
    assert_ok(&client.rpc("daemon.shutdown", json!({})).await);
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unedited_capability_follows_the_row_across_a_listing_gap() {
    let (server, fixture, home) = override_fixture().await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&created);
    assert_ok(
        &client
            .rpc(
                "provider.models.edit",
                json!({"providerId":"managed-fixture","expectedVersion":1,
                    "modelId":"fixture-model",
                    "edit":{"contextWindow":100000,"maxOutputTokens":8192}}),
            )
            .await,
    );
    *fixture.limited.lock().unwrap() = Limited::Delisted;
    for round in 0..2 {
        let dropped = client
            .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
            .await;
        assert_ok(&dropped);
        assert!(
            dropped["result"]["models"]
                .as_array()
                .unwrap()
                .iter()
                .all(|model| model["id"] != json!("fixture-model")),
            "the delisted refresh must not serve the model (round {round})"
        );
    }
    *fixture.limited.lock().unwrap() = Limited::Evolved;
    let returned = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&returned);
    let model = &returned["result"]["models"][0];
    assert_eq!(model["id"], json!("fixture-model"));
    assert_eq!(
        model["capabilities"]["contextWindow"],
        json!(100000),
        "the edited window must survive the gap"
    );
    assert_eq!(
        model["capabilities"]["maxOutputTokens"],
        json!(8192),
        "the edited output must survive the gap"
    );
    assert_eq!(
        model["capabilities"]["vision"], true,
        "a capability the edit never touched must follow the returning row across the gap: {}",
        model["capabilities"]
    );
    assert_eq!(
        model["capabilities"]["modalities"],
        json!(["text", "image"]),
        "the returning row's modalities must reach the effective entry"
    );
    assert_eq!(
        model["metadata"]["reasoning"]["effortOptions"],
        json!(["low", "medium", "high", "xhigh"]),
        "the returning row's declared efforts must not freeze at the values the clone captured: {}",
        model["metadata"]["reasoning"]
    );
    assert_ok(&client.rpc("daemon.shutdown", json!({})).await);
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_explicit_capability_pin_wins_across_a_listing_gap() {
    let (server, fixture, home) = override_fixture().await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&created);
    assert_ok(
        &client
            .rpc(
                "provider.models.edit",
                json!({"providerId":"managed-fixture","expectedVersion":1,
                    "modelId":"fixture-model",
                    "edit":{"contextWindow":100000,
                        "reasoning":{"supported":false}}}),
            )
            .await,
    );
    *fixture.limited.lock().unwrap() = Limited::Delisted;
    let dropped = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&dropped);
    *fixture.limited.lock().unwrap() = Limited::Evolved;
    let returned = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&returned);
    let model = &returned["result"]["models"][0];
    assert_eq!(model["id"], json!("fixture-model"));
    assert_eq!(
        model["capabilities"]["reasoning"], false,
        "the explicit reasoning pin must win after the gap too"
    );
    assert!(
        model["metadata"]["reasoning"]["effortOptions"].is_null()
            || model["metadata"]["reasoning"]["effortOptions"] == json!([]),
        "the pinned-off reasoning offers no efforts after the gap: {}",
        model["metadata"]["reasoning"]
    );
    assert_eq!(
        model["capabilities"]["contextWindow"],
        json!(100000),
        "the edited window must survive the gap beside the pin"
    );
    assert_eq!(
        model["capabilities"]["vision"], true,
        "a capability the edit never touched must follow the returning row across the gap: {}",
        model["capabilities"]
    );
    assert_eq!(
        model["capabilities"]["modalities"],
        json!(["text", "image"])
    );
    assert_ok(&client.rpc("daemon.shutdown", json!({})).await);
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pre_upgrade_clone_applies_only_its_pins_across_a_listing_gap() {
    let (server, fixture, home) = override_fixture().await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&created);
    assert_ok(
        &client
            .rpc(
                "provider.models.edit",
                json!({"providerId":"managed-fixture","expectedVersion":1,
                    "modelId":"fixture-model",
                    "edit":{"contextWindow":100000,"maxOutputTokens":8192,
                        "reasoning":{"supported":false}}}),
            )
            .await,
    );
    let mut record = stored(&home);
    let override_entry = &mut record["modelConfigOverrides"][0];
    let marks = &mut override_entry["metadata"]["capabilityOverrideFields"];
    *marks = json!(
        marks
            .as_array()
            .unwrap()
            .iter()
            .filter(|field| !matches!(
                field.as_str().unwrap(),
                "toolCalling" | "vision" | "reasoning" | "modalityCapabilities"
            ))
            .cloned()
            .collect::<Vec<_>>()
    );
    if let Some(entry) = override_entry.as_object_mut() {
        entry.remove("normalizedOverride");
    }
    rewrite_stored(&home, &record);
    *fixture.limited.lock().unwrap() = Limited::Delisted;
    let dropped = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&dropped);
    *fixture.limited.lock().unwrap() = Limited::Evolved;
    let returned = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&returned);
    let model = &returned["result"]["models"][0];
    assert_eq!(model["id"], json!("fixture-model"));
    assert_eq!(
        model["capabilities"]["contextWindow"],
        json!(100000),
        "the legacy clone's edited window must survive the gap"
    );
    assert_eq!(
        model["capabilities"]["maxOutputTokens"],
        json!(8192),
        "the legacy clone's edited output must survive the gap"
    );
    assert_eq!(
        model["capabilities"]["reasoning"], false,
        "the capability the pre-upgrade user pinned must still win after the gap"
    );
    assert!(
        model["metadata"]["reasoning"]["effortOptions"].is_null()
            || model["metadata"]["reasoning"]["effortOptions"] == json!([]),
        "the pinned-off reasoning offers no efforts after the gap: {}",
        model["metadata"]["reasoning"]
    );
    assert_eq!(
        model["capabilities"]["vision"], true,
        "the returning row's vision must not freeze at the value the legacy clone captured: {}",
        model["capabilities"]
    );
    assert_eq!(
        model["capabilities"]["modalities"],
        json!(["text", "image"])
    );
    assert_ok(&client.rpc("daemon.shutdown", json!({})).await);
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_legacy_clone_keeps_its_unmarked_pins_through_the_first_edit() {
    let (server, _fixture, home) = override_fixture().await;
    let mut client = Client::new_version(&server, false, 3).await;
    let created = client
        .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
        .await;
    assert_ok(&created);
    assert_ok(
        &client
            .rpc(
                "provider.models.edit",
                json!({"providerId":"managed-fixture","expectedVersion":1,
                    "modelId":"fixture-model",
                    "edit":{"reasoning":{"supported":false}}}),
            )
            .await,
    );
    let mut record = stored(&home);
    let override_entry = &mut record["modelConfigOverrides"][0];
    let marks = &mut override_entry["metadata"]["capabilityOverrideFields"];
    *marks = json!(
        marks
            .as_array()
            .unwrap()
            .iter()
            .filter(|field| !matches!(
                field.as_str().unwrap(),
                "toolCalling" | "vision" | "reasoning" | "modalityCapabilities"
            ))
            .cloned()
            .collect::<Vec<_>>()
    );
    if let Some(entry) = override_entry.as_object_mut() {
        entry.remove("normalizedOverride");
    }
    rewrite_stored(&home, &record);
    let edited = client
        .rpc(
            "provider.models.edit",
            json!({"providerId":"managed-fixture","expectedVersion":2,
                "modelId":"fixture-model",
                "edit":{"contextWindow":100000}}),
        )
        .await;
    assert_ok(&edited);
    let model = &edited["result"]["models"][0];
    assert_eq!(
        model["capabilities"]["reasoning"], false,
        "the unmarked pin the legacy clone carried must survive the first edit: {}",
        model["capabilities"]
    );
    assert_eq!(
        model["capabilities"]["contextWindow"],
        json!(100000),
        "the edit itself lands beside the pin"
    );
    let record = stored(&home);
    let override_entry = &record["modelConfigOverrides"][0];
    assert_eq!(
        override_entry["normalizedOverride"],
        json!(true),
        "the edit records the pin set as complete: {}",
        override_entry
    );
    let marks = override_entry["metadata"]["capabilityOverrideFields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|field| field.as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert!(
        marks.iter().any(|field| field == "reasoning"),
        "the pin the clone carried must be marked before the set is declared complete: {marks:?}"
    );
    assert!(
        marks.iter().any(|field| field == "contextWindow"),
        "the edit's own mark lands beside it: {marks:?}"
    );
    assert_ok(&client.rpc("daemon.shutdown", json!({})).await);
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delayed_provider_overview_does_not_block_cold_session_open() {
    struct DelayedStatusProvider {
        inner: Provider,
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    }
    impl ManagedProvider for DelayedStatusProvider {
        fn providers(&self) -> Vec<ProviderDescriptor> {
            self.inner.providers()
        }
        fn status(&self, provider: &str) -> ManagedFuture<AccountSnapshot> {
            let inner = self.inner.status(provider);
            let entered = self.entered.clone();
            let release = self.release.clone();
            Box::pin(async move {
                entered.notify_one();
                release.notified().await;
                inner.await
            })
        }
        fn subscribe_account(&self) -> watch::Receiver<Option<bool>> {
            self.inner.subscribe_account()
        }
        fn recover(&self, provider: &str) -> ManagedFuture<AccountSnapshot> {
            self.inner.recover(provider)
        }
        fn begin_browser(&self, request: BrowserLoginBegin) -> ManagedFuture<BrowserLogin> {
            self.inner.begin_browser(request)
        }
        fn complete_browser(
            &self,
            request: ManagedBrowserLoginComplete,
        ) -> ManagedFuture<AccountSnapshot> {
            self.inner.complete_browser(request)
        }
        fn begin_device(&self, request: LoginBegin) -> ManagedFuture<DeviceLogin> {
            self.inner.begin_device(request)
        }
        fn attempt_status(
            &self,
            attempt: &ManagedLoginAttempt,
        ) -> Result<LoginState, ManagedError> {
            self.inner.attempt_status(attempt)
        }
        fn cancel_attempt(&self, attempt: ManagedLoginAttempt) -> ManagedFuture<()> {
            self.inner.cancel_attempt(attempt)
        }
        fn logout(&self, provider: &str) -> ManagedFuture<AccountSnapshot> {
            self.inner.logout(provider)
        }
        fn usage(&self, provider: &str) -> ManagedFuture<Usage> {
            self.inner.usage(provider)
        }
        fn referral(&self, provider: &str) -> ManagedFuture<Referral> {
            self.inner.referral(provider)
        }
        fn reset_batches(&self, provider: &str) -> ManagedFuture<ResetBatches> {
            self.inner.reset_batches(provider)
        }
        fn apply_reset(&self, request: ApplyReset) -> ManagedFuture<ResetApplied> {
            self.inner.apply_reset(request)
        }
        fn web_search(
            &self,
            request: WebSearchRequest,
            cancel: CancellationToken,
        ) -> ManagedFuture<WebSearchResponse> {
            self.inner.web_search(request, cancel)
        }
        fn catalog(
            &self,
            provider: &str,
            cancel: CancellationToken,
        ) -> ManagedFuture<ManagedCatalog> {
            self.inner.catalog(provider, cancel)
        }
        fn credential(&self, provider: &str, model: &str) -> ManagedFuture<CredentialLease> {
            self.inner.credential(provider, model)
        }
        fn recover_rejected(&self, lease: &CredentialLease) -> ManagedFuture<CredentialLease> {
            self.inner.recover_rejected(lease)
        }
        fn finish_rejected(&self, lease: &CredentialLease) -> ManagedFuture<()> {
            self.inner.finish_rejected(lease)
        }
        fn quiesce(&self) -> BoxFuture<'static, ()> {
            self.inner.quiesce()
        }
    }
    struct DelayedFixturePlugin {
        fixture: Arc<Fixture>,
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    }
    impl Plugin for DelayedFixturePlugin {
        type Deps = ();
        fn name(&self) -> &str {
            "ManagedFixture"
        }
        async fn apply(&self, ctx: &Ctx, (): ()) -> rutis::Result {
            ctx.provide_as::<dyn ManagedProvider>(Arc::new(DelayedStatusProvider {
                inner: Provider(self.fixture.clone()),
                entered: self.entered.clone(),
                release: self.release.clone(),
            }))?;
            Ok(())
        }
    }

    let (server, fixture, home) = override_fixture().await;
    let mut seed_client = Client::new_version(&server, false, 4).await;
    assert_ok(
        &seed_client
            .rpc("provider.refresh", json!({"providerId": "managed-fixture"}))
            .await,
    );
    let created = seed_client
        .rpc(
            "session.create",
            json!({
                "cwd": home,
                "model": {"provider": "managed-fixture", "modelId": "fixture-model"}
            }),
        )
        .await;
    assert_ok(&created);
    let session_id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(
        &seed_client
            .rpc(
                "session.submit",
                json!({
                    "sessionId": session_id,
                    "branchId": "main",
                    "text": "hello cold open",
                    "mode": "queue"
                }),
            )
            .await,
    );
    assert_ok(
        &seed_client
            .rpc(
                "session.idle",
                json!({"sessionId": session_id, "branchId": "main"}),
            )
            .await,
    );
    assert_ok(&seed_client.rpc("daemon.shutdown", json!({})).await);
    drop(seed_client);
    server.join().await.unwrap();

    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let entered_plugin = entered.clone();
    let release_plugin = release.clone();
    let delayed_fixture = fixture.clone();
    let restarted = launch(
        Arc::new(MockTools),
        ServerConfig {
            product_home: Some(home.clone()),
            target_home: Some(home.join("rust")),
            managed_provider: Some(ManagedProviderRow(Arc::new(move |builtins, _| {
                let fixture = delayed_fixture.clone();
                let entered = entered_plugin.clone();
                let release = release_plugin.clone();
                builtins
                    .builtins
                    .register::<Value, _, _>("ManagedFixture", move |_| {
                        Ok(DelayedFixturePlugin {
                            fixture: fixture.clone(),
                            entered: entered.clone(),
                            release: release.clone(),
                        })
                    });
                "ManagedFixture".to_owned()
            }))),
            session_defaults: dim_agent_runtime::SessionConfig {
                tools: Some(["read"].map(String::from).to_vec()),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .await;

    let mut overview_client = Client::new_version(&restarted, false, 4).await;
    let overview_task = tokio::spawn(async move {
        let reply = overview_client
            .rpc("provider.management.list", json!({"limit": 128}))
            .await;
        (overview_client, reply)
    });
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .expect("delayed provider overview entered status wait");

    let mut open_client = Client::new_version(&restarted, false, 4).await;
    let attach = tokio::time::timeout(
        Duration::from_secs(5),
        open_client.rpc(
            "session.attach",
            json!({"sessionId": session_id, "display": true}),
        ),
    )
    .await
    .expect("cold session.attach must not wait behind a delayed provider overview");
    assert_ok(&attach);
    let branch_id = attach["result"]["defaultBranch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    let through = attach["result"]["defaultBranch"]["sequence"]
        .as_u64()
        .unwrap();
    let (branches, history, keys, methods) = tokio::time::timeout(Duration::from_secs(5), async {
        let branches = open_client
            .rpc("session.branches", json!({"sessionId": session_id}))
            .await;
        let history = open_client
            .rpc(
                "session.history.display",
                json!({
                    "sessionId": session_id,
                    "branchId": branch_id,
                    "through": through,
                    "latestTurn": true
                }),
            )
            .await;
        let keys = open_client
            .rpc(
                "session.keys",
                json!({
                    "sessionId": session_id,
                    "branchId": branch_id,
                    "through": through
                }),
            )
            .await;
        let methods = open_client
            .rpc("session.methods", json!({"sessionId": session_id}))
            .await;
        (branches, history, keys, methods)
    })
    .await
    .expect("cold session open follow-up reads must not wait behind a delayed provider overview");
    assert_ok(&branches);
    assert_ok(&history);
    assert!(
        !history["result"]["items"].as_array().unwrap().is_empty(),
        "cold session open loads persisted turn display items: {history}"
    );
    assert_ok(&keys);
    assert_ok(&methods);
    assert!(
        !overview_task.is_finished(),
        "cold session open must settle before the delayed provider overview finishes"
    );

    release.notify_waiters();
    let (mut overview_client, overview_reply) =
        tokio::time::timeout(Duration::from_secs(5), overview_task)
            .await
            .expect("released overview completes")
            .unwrap();
    assert_ok(&overview_reply);
    assert!(
        overview_reply["result"]["providers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|provider| provider["providerId"] == "managed-fixture"),
        "released overview includes managed-fixture: {overview_reply}"
    );
    assert_ok(&overview_client.rpc("daemon.shutdown", json!({})).await);
    drop(open_client);
    drop(overview_client);
    restarted.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bound_connection_reads_branches_but_cannot_change_them() {
    let home = std::env::temp_dir().join(format!(
        "dm-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    std::fs::create_dir_all(&home).unwrap();
    let home = home.canonicalize().unwrap();
    let (_fixture, row) = fixture_row(false);
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            product_home: Some(home.clone()),
            target_home: Some(home.join("rust")),
            managed_provider: Some(row),
            ..Default::default()
        },
    )
    .await;
    let mut restricted = open_local(&server).await;
    let hello = restricted
        .rpc(
            "hello",
            json!({
                "protocolVersion": 4, "clientKind": "other",
                "features": [
                    "session.submit.authorization",
                    "session.submit.authorization.binding"
                ],
                "submissionAuthorization": {"providerId":"managed-fixture","claims":{}}
            }),
        )
        .await;
    assert_ok(&hello);
    let features = hello["result"]["features"].as_array().unwrap();
    assert!(
        features.contains(&json!("session.branches")),
        "a bound connection may read the branch directory: {hello}"
    );
    assert!(
        !features.contains(&json!("session.branch_replace")),
        "a bound connection is never offered branch writes: {hello}"
    );

    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(
        &client
            .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
            .await,
    );
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": home, "model": {"provider": "managed-fixture", "modelId": "fixture-model"}}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": id, "branchId": "main", "text": "ORIGINAL_QUESTION"}),
        )
        .await;
    assert_ok(&submitted);
    let at = submitted["result"]["event"]["sequence"].as_u64().unwrap();
    server
        .agent()
        .unwrap()
        .get_session(&id)
        .unwrap()
        .idle("main")
        .await
        .unwrap();
    let replaced = client
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": "main", "at": at,
                "submissionId": uuid::Uuid::new_v4().to_string(), "text": "EDITED_QUESTION"
            }),
        )
        .await;
    assert_ok(&replaced);
    let child = replaced["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(child, "main", "{replaced}");

    let branches = restricted
        .rpc("session.branches", json!({"sessionId": id}))
        .await;
    assert_ok(&branches);
    assert_eq!(branches["result"]["defaultBranchId"], child, "{branches}");
    let child_view = branches["result"]["branches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|branch| branch["branchId"] == child)
        .expect("the restricted read lists the child branch");
    assert_eq!(child_view["parentBranchId"], "main", "{branches}");
    assert_eq!(
        child_view["branchPoint"].as_u64(),
        Some(at - 1),
        "a message without attachments is cut right before it: {branches}"
    );

    for (method, params) in [
        (
            "session.branch_set_default",
            json!({"sessionId": id, "branchId": "main"}),
        ),
        (
            "session.branch_create",
            json!({"sessionId": id, "parentBranchId": "main", "at": at, "prompt": "ANOTHER"}),
        ),
    ] {
        let refused = restricted.rpc(method, params).await;
        assert_eq!(
            refused["error"]["data"]["appError"], "unknown_method",
            "{method}: {refused}"
        );
    }

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bound_connection_cannot_replace_a_sent_message() {
    let home = std::env::temp_dir().join(format!(
        "dm-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    std::fs::create_dir_all(&home).unwrap();
    let home = home.canonicalize().unwrap();
    let (_fixture, row) = fixture_row(false);
    let server = launch(
        Arc::new(MockTools),
        ServerConfig {
            product_home: Some(home.clone()),
            target_home: Some(home.join("rust")),
            managed_provider: Some(row),
            ..Default::default()
        },
    )
    .await;
    let mut restricted = open_local(&server).await;
    let hello = restricted
        .rpc(
            "hello",
            json!({
                "protocolVersion": 4, "clientKind": "other",
                "features": [
                    "session.submit.authorization",
                    "session.submit.authorization.binding"
                ],
                "submissionAuthorization": {"providerId":"managed-fixture","claims":{}}
            }),
        )
        .await;
    assert_ok(&hello);
    let features = hello["result"]["features"].as_array().unwrap();
    assert!(
        !features.contains(&json!("session.branch_replace")),
        "a bound connection is never offered the replacement: {features:?}"
    );

    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(
        &client
            .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
            .await,
    );
    let created = client
        .rpc(
            "session.create",
            json!({"cwd": home, "model": {"provider": "managed-fixture", "modelId": "fixture-model"}}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let submitted = client
        .rpc(
            "session.submit",
            json!({"sessionId": id, "branchId": "main", "text": "ORIGINAL_QUESTION"}),
        )
        .await;
    assert_ok(&submitted);
    let at = submitted["result"]["event"]["sequence"].as_u64().unwrap();
    let before = client
        .rpc("session.branches", json!({"sessionId": id}))
        .await;
    assert_ok(&before);

    let refused = restricted
        .rpc(
            "session.branch_replace",
            json!({
                "sessionId": id, "parentBranchId": "main", "at": at,
                "submissionId": uuid::Uuid::new_v4().to_string(), "text": "EDITED_QUESTION"
            }),
        )
        .await;
    assert_eq!(
        refused["error"]["data"]["appError"], "unknown_method",
        "{refused}"
    );
    let after = client
        .rpc("session.branches", json!({"sessionId": id}))
        .await;
    assert_ok(&after);
    let ids = |reply: &Value| -> Vec<String> {
        reply["result"]["branches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|branch| branch["branchId"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(ids(&after), ids(&before), "no branch was added: {after}");
    assert_eq!(
        after["result"]["defaultBranchId"], before["result"]["defaultBranchId"],
        "the default did not move: {after}"
    );
    let history = client
        .rpc(
            "session.history",
            json!({"sessionId": id, "branchId": "main", "limit": 100}),
        )
        .await;
    assert_ok(&history);
    let events = history["result"]["events"].as_array().unwrap();
    assert!(
        !events.iter().any(|event| event["type"] == "input"
            && event["data"]["user"]["content"][0]["text"] == "EDITED_QUESTION"),
        "the refused call wrote nothing: {history}"
    );

    drop(client);
    server.shutdown();
    server.join().await.unwrap();
}

async fn managed_child(client: &mut Client, session: &str, prompt: &str) -> String {
    let head = client
        .rpc(
            "session.history",
            json!({"sessionId":session,"branchId":"main","after":0,"limit":256}),
        )
        .await;
    assert_ok(&head);
    let at = head["result"]["through"].as_u64().unwrap();
    let created = client
        .rpc(
            "session.branch_create",
            json!({"sessionId":session,"parentBranchId":"main","at":at,"prompt":prompt}),
        )
        .await;
    assert_ok(&created);
    created["result"]["branch"]["branchId"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn managed_default(client: &mut Client, session: &str, branch: &str) {
    assert_ok(
        &client
            .rpc(
                "session.branch_set_default",
                json!({"sessionId":session,"branchId":branch}),
            )
            .await,
    );
}

async fn managed_inputs(
    session: &dim_agent_runtime::Session,
    branch: &str,
    submission: &str,
) -> usize {
    dim_agent_runtime::testing::branch_events(session, branch, ..)
        .await
        .unwrap()
        .iter()
        .filter(|event| {
            matches!(&event.kind, dim_agent_types::EventKind::InputMessage(data)
                if data.submission_id.as_deref() == Some(submission))
        })
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bound_submission_joined_before_a_default_move_is_refused() {
    let home = std::env::temp_dir().join(format!(
        "dm-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    std::fs::create_dir_all(&home).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
    let home = home.canonicalize().unwrap();
    let (fixture, row) = fixture_row(true);
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_local_execution(
        &mut builder,
        ModelProviderPlugin::process,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: home.join("output"),
        },
        dim_agent_capabilities::timeline_tree::BranchToolConfig::default(),
    );
    dim_app_server::permissions::rules::install(&mut builder);
    builder
        .session_value(Arc::new(HistoryRenderer::default()))
        .session_value(Arc::new(PrepareContextHost(Arc::new(IdentityContext))))
        .session_value(Arc::new(ContextModelHost(None)))
        .session_value(Arc::new(CompactionStrategyHost(None)))
        .require_feature(
            Feature::new("PrepareModelHost").session("PrepareModelHost", |names| {
                Ok(Box::new(DefaultPrepareModelPlugin::new(names)?))
            }),
        );
    let server = serve(
        builder,
        ServerConfig {
            unix_path: Some(home.join("daemon.sock")),
            product_home: Some(home.clone()),
            target_home: Some(home.join("rust")),
            managed_provider: Some(row),
            session_defaults: dim_agent_runtime::SessionConfig {
                tools: Some(vec!["branch".into()]),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut client = Client::new_version(&server, false, 3).await;
    assert_ok(
        &client
            .rpc("provider.refresh", json!({"providerId":"managed-fixture"}))
            .await,
    );
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":home,"tools":["branch"],
                "model":{"provider":"managed-fixture","modelId":"fixture-model"}}),
        )
        .await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let session = server.agent().unwrap().get_session(&id).unwrap();
    let child = managed_child(&mut client, &id, "one").await;

    let mut bound = open_local(&server).await;
    let bound_hello = bound
        .rpc(
            "hello",
            json!({"protocolVersion":4,"clientKind":"other",
                "features":["session.submit.authorization"],
                "submissionAuthorization":{"providerId":"managed-fixture","claims":{}}}),
        )
        .await;
    assert_ok(&bound_hello);
    assert!(
        bound_hello["result"]["features"]
            .as_array()
            .unwrap()
            .contains(&json!("session.submit.requireDefault")),
        "a bound writable connection is offered the precondition: {bound_hello}"
    );
    let (entered, mut start) = tokio::sync::mpsc::unbounded_channel();
    *fixture.execution.lock().unwrap() = Some(entered);
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    *fixture.gate.lock().unwrap() = Some(gate.clone());
    let submission = uuid::Uuid::new_v4().to_string();
    let sent = bound
        .send(
            "session.submit",
            json!({"sessionId":id,"branchId":"main","submissionId":submission,"mode":"queue",
                "text":"late","requireDefault":true,
                "authorization":{"providerId":"managed-fixture","claims":{}}}),
        )
        .await;
    settled("the bound submission reaches its authorization", async {
        tokio::select! {
            _ = start.recv() => {}
            reply = bound.response(sent) => {
                panic!("the bound submission finished before its authorization: {reply}")
            }
        }
    })
    .await;
    managed_default(&mut client, &id, &child).await;
    gate.add_permits(1);
    let refused = bound.response(sent).await;
    assert_eq!(refused["error"]["code"], -32000, "{refused}");
    assert_eq!(
        refused["error"]["data"]["appError"], "branch_not_default",
        "{refused}"
    );
    assert_eq!(managed_inputs(&session, "main", &submission).await, 0);
    assert_eq!(managed_inputs(&session, &child, &submission).await, 0);
    let mut reader = open_local(&server).await;
    let hello = reader
        .rpc(
            "hello",
            json!({"protocolVersion":4,"clientKind":"other",
                "features":["session.submit.authorization.binding"],
                "submissionAuthorization":{"providerId":"managed-fixture","readOnly":true,"claims":{}}}),
        )
        .await;
    assert_ok(&hello);
    assert!(
        !hello["result"]["features"]
            .as_array()
            .unwrap()
            .contains(&json!("session.submit.requireDefault")),
        "a read-only bound connection cannot require the default: {hello}"
    );
    server.shutdown();
    server.join().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn across_branches_recovers_a_receipt_when_the_selected_model_is_gone() {
    let directory = private_temp_dir("dm-model-");
    let home = directory.path().canonicalize().unwrap();
    let (fixture, row) = fixture_row(true);
    let (server, agent) = launch_with_agent(
        Arc::new(MockTools),
        ServerConfig {
            product_home: Some(home.clone()),
            target_home: Some(home.join("rust")),
            managed_provider: Some(row),
            ..Default::default()
        },
    )
    .await;
    let mut client = Client::new_version(&server, false, 3).await;
    let provider = json!({"providerId":"managed-fixture"});
    assert_ok(&client.rpc("provider.refresh", provider.clone()).await);
    let created = client.rpc("session.create", json!({
        "cwd":home,"tools":["branch"],"model":{"provider":"managed-fixture","modelId":"fixture-model"}
    })).await;
    assert_ok(&created);
    let id = created["result"]["sessionId"].as_str().unwrap();
    let session = agent.get_session(id).unwrap();
    let mut request = json!({
        "sessionId":id,"branchId":"main","submissionId":uuid::Uuid::new_v4().to_string(),
        "mode":"queue","text":"original","requireDefault":true,"acrossBranches":true
    });
    let original = client.rpc("session.submit", request.clone()).await;
    assert_ok(&original);
    session.idle("main").await.unwrap();
    let child = managed_child(&mut client, id, "next").await;
    managed_default(&mut client, id, &child).await;
    session.idle(&child).await.unwrap();
    let mut bound = bound_client(&server).await;
    *fixture.limited.lock().unwrap() = Limited::Delisted;
    let removed = client.rpc("provider.refresh", provider).await;
    assert_ok(&removed);
    assert_eq!(removed["result"]["models"], json!([]));
    request["branchId"] = json!(child);
    request["authorization"] = json!({"providerId":"managed-fixture","claims":{}});
    let recovered = bound.rpc("session.submit", request.clone()).await;
    assert_ok(&recovered);
    assert_eq!(
        recovered["result"]["event"]["id"],
        original["result"]["event"]["id"]
    );
    assert_eq!(recovered["result"]["branchId"], "main");
    assert_eq!(recovered["result"]["inserted"], false);
    request["submissionId"] = json!(uuid::Uuid::new_v4().to_string());
    let refused = bound.rpc("session.submit", request).await;
    assert_eq!(
        refused["error"]["data"]["appError"], "execution_authorization_unavailable",
        "{refused}"
    );
    server.shutdown();
    server.join().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bound_connections_hide_param_field_diagnostics_while_unbound_local_returns_them() {
    let directory = private_temp_dir("dm-bound-diag-");
    let home = directory.path().canonicalize().unwrap();
    let (_fixture, row) = fixture_row(true);
    let (server, _agent) = launch_with_agent(
        Arc::new(MockTools),
        ServerConfig {
            product_home: Some(home.clone()),
            target_home: Some(home.join("rust")),
            managed_provider: Some(row),
            ..Default::default()
        },
    )
    .await;
    let mut unbound = Client::new_version(&server, false, 4).await;
    let unbound_err = unbound
        .rpc(
            "session.input_lookup",
            json!({ "sessionId": "s1", "submissionId": "secret-not-uuid-token" }),
        )
        .await;
    assert_eq!(unbound_err["error"]["code"], -32602, "{unbound_err}");
    assert!(
        !unbound_err.to_string().contains("secret-not-uuid-token"),
        "{unbound_err}"
    );
    assert_eq!(
        unbound_err["error"]["data"],
        json!({
            "appError": "invalid_params",
            "method": "session.input_lookup",
            "field": "submissionId",
            "reason": "invalid_value"
        }),
        "{unbound_err}"
    );

    let mut bound = bound_client(&server).await;
    let denied = bound.rpc("session.exec.stop", json!({ "bad": 123 })).await;
    assert_eq!(denied["error"]["code"], -32601, "{denied}");
    assert_eq!(
        denied["error"]["data"],
        json!({ "appError": "unknown_method" }),
        "{denied}"
    );

    let allowed_bad = bound
        .rpc(
            "session.input_lookup",
            json!({ "sessionId": "s1", "submissionId": "secret-not-uuid-token" }),
        )
        .await;
    assert_eq!(allowed_bad["error"]["code"], -32602, "{allowed_bad}");
    assert!(
        !allowed_bad.to_string().contains("secret-not-uuid-token"),
        "{allowed_bad}"
    );
    assert_eq!(
        allowed_bad["error"]["data"],
        json!({ "appError": "invalid_params" }),
        "{allowed_bad}"
    );

    server.shutdown();
    server.join().await.unwrap();
}
