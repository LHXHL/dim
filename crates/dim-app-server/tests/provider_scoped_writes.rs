use dim_agent_capabilities::file_storage::FileStoragePlugin;
use dim_agent_runtime::Names;
use dim_app_server::{
    managed_provider::ManagedProvidersPlugin,
    model_catalog::ModelEntry,
    provider::{ProviderPlugin, ProviderService, read_work},
    storage::SqliteStoragePlugin,
};
use rutis::Ctx;
use rutis::host::{CtxHost, FiberState};
use rutis_loader::resolve::Build;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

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

fn model(id: &str, name: &str) -> ModelEntry {
    serde_json::from_value(json!({
        "modelId":id, "displayName":name, "status":"active",
        "capabilities":{"modalities":["text"],"toolCalling":true,"streaming":true,
            "structuredOutput":true,"vision":false,"audio":false,"reasoning":false,
            "contextWindow":32000,"maxOutputTokens":43}
    }))
    .unwrap()
}

fn temp_home(prefix: &str) -> PathBuf {
    let home = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    home.canonicalize().unwrap()
}

async fn provider_root(home: &Path) -> (Ctx, std::sync::Arc<ProviderService>) {
    let root = Ctx::root().unwrap();
    root.plugin(
        dim_app_server::methods::ManagementMethodsPlugin::typed(&dim_app_server::catalog())
            .unwrap(),
    );
    root.plugin(FileStoragePlugin::new(vec![home.to_path_buf()]));
    root.plugin(SqliteStoragePlugin::new(home.join("native.sqlite")));
    root.plugin(ManagedProvidersPlugin::new(None));
    let catalog = dim_app_server::catalog();
    let build = Build::default();
    let names = Names::copy(&catalog, &build);
    root.plugin(dim_app_server::codex_oauth::OpenAICodexOAuthPlugin::new(&names, 0).unwrap());
    root.plugin(dim_app_server::grok_oauth::GrokOAuthPlugin::new(&names, 0).unwrap());
    root.plugin(dim_agent_aimux::AimuxPlugin::default());
    active(&root.plugin(ProviderPlugin::new(&names).unwrap())).await;
    let provider = root.get::<ProviderService>().unwrap();
    (root, provider)
}

async fn rpc(
    methods: &dim_app_server::methods::ManagementMethods,
    name: &str,
    params: Value,
    cancel: &CancellationToken,
) -> Value {
    methods
        .provider(name)
        .unwrap()
        .accept(name.into(), params, None, cancel.clone(), |_| {})
        .unwrap()
        .reply
        .await
        .unwrap()
        .unwrap()
}

/// A summary reply returns the committed version without building the catalog
/// or management view it would discard; a full reply still builds its catalog.
async fn summary_model_and_preference_replies_build_no_discarded_projection() {
    let cancel = CancellationToken::new();
    let home = temp_home("provider-summary-reply");
    let (root, provider) = provider_root(&home).await;
    let id = "00000000-0000-4000-8000-000000001755";
    let config = dim_app_server::provider::CreateProvider {
        provider_id: id.into(),
        display_name: "Summary reply".into(),
        connection: dim_app_server::provider::ConnectionInput {
            driver_kind: "openai-compatible".into(),
            base_url: "http://127.0.0.1:1/v1".into(),
            auth: dim_app_server::provider::StaticAuth::Anonymous,
            network: None,
            headers: None,
            credential: None,
        },
        models: vec![model("model-0000", "Distinct 0000")],
        enabled: true,
        glued_prefix: None,
    };
    provider.create(config, &cancel).await.unwrap();
    let methods = root
        .get::<dim_app_server::methods::ManagementMethods>()
        .unwrap();

    read_work::reset_counters();
    let reply = rpc(
        &methods,
        "provider.models.edit",
        json!({"providerId":id,"expectedVersion":1,"modelId":"model-0000",
            "edit":{"displayName":"Renamed 0000"},"reply":"summary"}),
        &cancel,
    )
    .await;
    assert_eq!(reply, json!({"version":2}));
    assert_eq!(
        (
            read_work::catalog_projections(),
            read_work::management_projections()
        ),
        (0, 0),
        "a model summary reply built a projection it discards"
    );

    read_work::reset_counters();
    let reply = rpc(
        &methods,
        "provider.preferences.update",
        json!({"providerId":id,"expectedVersion":2,"modelId":"model-0000",
            "patch":{"reasoningEffort":{"action":"clear"}},"reply":"summary"}),
        &cancel,
    )
    .await;
    assert_eq!(reply, json!({"version":3}));
    assert_eq!(
        (
            read_work::catalog_projections(),
            read_work::management_projections()
        ),
        (0, 0),
        "a preference summary reply built a management view it discards"
    );

    read_work::reset_counters();
    let reply = rpc(
        &methods,
        "provider.models.edit",
        json!({"providerId":id,"expectedVersion":3,"modelId":"model-0000",
            "edit":{"displayName":"Full reply"},"reply":"full"}),
        &cancel,
    )
    .await;
    assert!(
        reply["models"].is_array(),
        "the full reply keeps the catalog"
    );
    assert_eq!(
        read_work::catalog_projections(),
        1,
        "the full reply builds its catalog once"
    );

    drop(provider);
    root.shutdown().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

async fn assert_known_target_decodes(
    size: usize,
    operations: &[(&str, Value, usize)],
    cancel: &CancellationToken,
    home: &Path,
) {
    let id = format!("00000000-0000-4000-8000-{:012}", size);
    let (root, provider) = provider_root(home).await;
    let config = dim_app_server::provider::CreateProvider {
        provider_id: id.clone(),
        display_name: format!("Scoped {size}"),
        connection: dim_app_server::provider::ConnectionInput {
            driver_kind: "openai-compatible".into(),
            base_url: "http://127.0.0.1:1/v1".into(),
            auth: dim_app_server::provider::StaticAuth::Anonymous,
            network: None,
            headers: None,
            credential: None,
        },
        models: (0..size)
            .map(|index| {
                model(
                    &format!("model-{index:04}"),
                    &format!("Distinct {index:04}"),
                )
            })
            .collect(),
        enabled: true,
        glued_prefix: None,
    };
    provider.create(config, cancel).await.unwrap();
    let methods = root
        .get::<dim_app_server::methods::ManagementMethods>()
        .unwrap();
    for (index, (method, params, expected)) in operations.iter().enumerate() {
        read_work::reset_counters();
        let reply = rpc(&methods, method, params.clone(), cancel).await;
        assert_eq!(
            reply["version"].as_u64().unwrap() as usize,
            index + 2,
            "{size} models: {method} commits the next version"
        );
        let decoded = read_work::stored_payloads() + read_work::source_payloads();
        assert_eq!(
            decoded, *expected,
            "{size} models: {method} decoded {decoded} payloads"
        );
        assert_eq!(
            (
                read_work::catalog_projections(),
                read_work::management_projections()
            ),
            (0, 0),
            "{size} models: {method} built a projection its summary reply discards"
        );
    }
    drop(provider);
    root.shutdown().await.unwrap();
}

/// At one and 4096 models, a known-target summary write decodes only the
/// target's own descriptor rows: its default row when it has one and its
/// override when it has one.
async fn summary_writes_decode_only_the_target_at_one_and_4096_models() {
    let cancel = CancellationToken::new();
    for size in [1, 4096] {
        let home = temp_home(&format!("provider-scoped-decode-{size}"));
        let id = format!("00000000-0000-4000-8000-{:012}", size);
        let operations = vec![
            (
                "provider.models.edit",
                json!({"providerId":id,"expectedVersion":1,"modelId":"model-0000",
                    "edit":{"displayName":"Renamed 0000"},"reply":"summary"}),
                1,
            ),
            (
                "provider.preferences.update",
                json!({"providerId":id,"expectedVersion":2,"modelId":"model-0000",
                    "patch":{"reasoningEffort":{"action":"clear"}},"reply":"summary"}),
                2,
            ),
            (
                "provider.models.create",
                json!({"providerId":id,"expectedVersion":3,
                    "model":model("added","Added"),"reply":"summary"}),
                0,
            ),
            (
                "provider.models.delete",
                json!({"providerId":id,"expectedVersion":4,
                    "modelId":"added","reply":"summary"}),
                1,
            ),
            (
                "provider.models.reset",
                json!({"providerId":id,"expectedVersion":5,
                    "modelId":"model-0000","reply":"summary"}),
                2,
            ),
        ];
        assert_known_target_decodes(size, &operations, &cancel, &home).await;
        std::fs::remove_dir_all(home).unwrap();
    }
}

#[tokio::test]
async fn summary_writes_scope_their_replies_and_payloads() {
    summary_model_and_preference_replies_build_no_discarded_projection().await;
    summary_writes_decode_only_the_target_at_one_and_4096_models().await;
    an_enabled_static_provider_without_a_credential_requires_auth().await;
}

/// The static write guard keeps its typed error: enabling a non-anonymous
/// Provider with no credential is refused as auth-required, not as a storage
/// validation failure.
async fn an_enabled_static_provider_without_a_credential_requires_auth() {
    let cancel = CancellationToken::new();
    let home = temp_home("provider-auth-required");
    let (root, provider) = provider_root(&home).await;
    let id = "00000000-0000-4000-8000-000000001758";
    let config = dim_app_server::provider::CreateProvider {
        provider_id: id.into(),
        display_name: "Auth required".into(),
        connection: dim_app_server::provider::ConnectionInput {
            driver_kind: "openai-compatible".into(),
            base_url: "http://127.0.0.1:1/v1".into(),
            auth: dim_app_server::provider::StaticAuth::Bearer,
            network: None,
            headers: None,
            credential: None,
        },
        models: vec![model("model-0000", "Distinct 0000")],
        enabled: false,
        glued_prefix: None,
    };
    provider.create(config, &cancel).await.unwrap();
    let error = match provider
        .update_reply(
            id.into(),
            1,
            serde_json::from_value(json!({"enabled":true,"gluedPrefix":"prefix"})).unwrap(),
            dim_app_server::provider::UpdateReplyKind::Summary,
            &cancel,
        )
        .await
    {
        Ok(_) => panic!("enabling without a credential must fail"),
        Err(error) => error,
    };
    assert!(
        matches!(error, dim_app_server::provider::ProviderError::AuthRequired),
        "{error:?}"
    );
    let list = provider.list(&cancel).await.unwrap();
    let row = list
        .providers
        .iter()
        .find(|row| row.provider_id == id)
        .unwrap();
    assert_eq!(row.version, 1);
    assert!(!row.enabled);
    drop(provider);
    root.shutdown().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}
