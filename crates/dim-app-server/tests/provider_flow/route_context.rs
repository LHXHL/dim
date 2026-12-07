//! The context model the host assembles reads the Provider record's live route
//! for a selection saved before the route fact existed, so counting and
//! sending judge the unchanged route the same way.
use super::indexed::{OLD_OFFICIAL_SELECTION, replay_request};
use super::*;
use dim_agent_capabilities::context_model::ProductContextModel;
use dim_agent_capabilities::host::ResolveContextModel;
use dim_app_server::provider::{ProviderRouteCell, RouteContextModel};

#[tokio::test]
async fn the_route_context_model_reads_the_live_route_for_a_pre_upgrade_selection() {
    let home = temp_home("route-context");
    let (root, provider) = provider_root(&home).await;
    let cancel = CancellationToken::new();
    let id = "00000000-0000-4000-8000-000000003001";
    let mut config = input(
        id,
        "https://api.deepseek.com",
        StaticAuth::Anonymous,
        None,
        "route-context",
        100,
    );
    config.connection.driver_kind = "openai-responses".into();
    let mut entry = model("deepseek-flash", 100);
    entry.capabilities.context_window = Some(4_000);
    config.models = vec![entry];
    provider.create(config, &cancel).await.unwrap();

    let cell = ProviderRouteCell::default();
    let owner = provider.clone();
    cell.set(Arc::new(move |provider_id, model_id, cancel| {
        let owner = owner.clone();
        Box::pin(async move { owner.official_route(&provider_id, &model_id, &cancel).await })
    }));
    let model = RouteContextModel::new(Arc::new(ProductContextModel), cell);
    let old: dim_agent_types::ModelSelection =
        serde_json::from_str(OLD_OFFICIAL_SELECTION).unwrap();
    let request = replay_request(&old);
    let facts = model
        .resolve(request.clone(), cancel.clone())
        .await
        .unwrap();
    assert!(
        facts.count_tokens(&request) > facts.threshold_tokens(),
        "the live route counts the record the pre-upgrade selection hands back"
    );
    drop(root);
}

fn route_context_model(provider: &Arc<ProviderService>) -> RouteContextModel {
    let cell = ProviderRouteCell::default();
    let owner = provider.clone();
    cell.set(Arc::new(move |provider_id, model_id, cancel| {
        let owner = owner.clone();
        Box::pin(async move { owner.official_route(&provider_id, &model_id, &cancel).await })
    }));
    RouteContextModel::new(Arc::new(ProductContextModel), cell)
}

/// A static Responses Provider with one `deepseek-flash` user model, so an
/// endpoint edit keeps the model selectable.
async fn create_route_provider(
    provider: &Arc<ProviderService>,
    id: &str,
    base: &str,
    cancel: &CancellationToken,
) {
    let mut config = input(id, base, StaticAuth::Anonymous, None, "route-context", 100);
    config.connection.driver_kind = "openai-responses".into();
    config.models = Vec::new();
    provider.create(config, cancel).await.unwrap();
    let version = provider
        .management(id.into(), None, cancel)
        .await
        .unwrap()
        .providers[0]
        .info
        .version
        .unwrap();
    let mut entry = model("deepseek-flash", 100);
    entry.capabilities.context_window = Some(4_000);
    provider
        .create_model(id.into(), version, entry, cancel)
        .await
        .unwrap();
}

async fn adopt_route_provider(
    provider: &Arc<ProviderService>,
    id: &str,
    cancel: &CancellationToken,
) -> dim_agent_types::ModelSelection {
    provider
        .configuration(
            Some(ModelId {
                provider_id: id.into(),
                model_id: "deepseek-flash".into(),
            }),
            None,
            ModelPreferences::default(),
            cancel,
        )
        .await
        .unwrap()
}

async fn edit_route_provider(
    provider: &Arc<ProviderService>,
    id: &str,
    base: &str,
    cancel: &CancellationToken,
) {
    let version = provider
        .management(id.into(), None, cancel)
        .await
        .unwrap()
        .providers[0]
        .info
        .version
        .unwrap();
    provider
        .update(
            id.into(),
            version,
            serde_json::from_value(json!({"enabled": false, "baseUrl": base})).unwrap(),
            cancel,
        )
        .await
        .unwrap();
    let version = provider
        .management(id.into(), None, cancel)
        .await
        .unwrap()
        .providers[0]
        .info
        .version
        .unwrap();
    provider
        .update(
            id.into(),
            version,
            serde_json::from_value(json!({"enabled": true})).unwrap(),
            cancel,
        )
        .await
        .unwrap();
}

fn recorded_route(selection: &dim_agent_types::ModelSelection) -> Option<bool> {
    selection
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.extensions.get("providerWebSearch"))
        .and_then(Value::as_bool)
}

/// An edited route fact is refused in both directions before any window fact
/// is built; a selection from before the fact existed stays admitted on the
/// live route.
#[tokio::test]
async fn an_edited_route_is_refused_before_the_window_facts() {
    use dim_agent_capabilities::host::HostErrorKind;

    let home = temp_home("route-context-drift");
    let (root, provider) = provider_root(&home).await;
    let cancel = CancellationToken::new();
    let model = route_context_model(&provider);
    for (id, from, to, fact) in [
        (
            "00000000-0000-4000-8000-000000003101",
            "https://api.deepseek.com/v1",
            "https://api.deepseek.com",
            false,
        ),
        (
            "00000000-0000-4000-8000-000000003102",
            "https://api.deepseek.com",
            "https://api.deepseek.com/v1",
            true,
        ),
    ] {
        create_route_provider(&provider, id, from, &cancel).await;
        let selection = adopt_route_provider(&provider, id, &cancel).await;
        assert_eq!(
            recorded_route(&selection),
            Some(fact),
            "{id}: the adopted selection records the route fact"
        );
        edit_route_provider(&provider, id, to, &cancel).await;
        let error = match model
            .resolve(replay_request(&selection), cancel.clone())
            .await
        {
            Ok(_) => panic!("an edited route fact is refused before the window facts"),
            Err(error) => error,
        };
        let HostError::Failed { kind, message, .. } = &error else {
            panic!("{error:?}");
        };
        assert_eq!(*kind, HostErrorKind::InvalidRequest, "{id}: {error:?}");
        assert_eq!(
            message, "Model route changed; select the model again",
            "{id}"
        );
    }

    create_route_provider(
        &provider,
        "00000000-0000-4000-8000-000000003001",
        "https://api.deepseek.com",
        &cancel,
    )
    .await;
    let old: dim_agent_types::ModelSelection =
        serde_json::from_str(OLD_OFFICIAL_SELECTION).unwrap();
    let request = replay_request(&old);
    let facts = model
        .resolve(request.clone(), cancel.clone())
        .await
        .expect("a selection without the fact is admitted on the live route");
    assert!(
        facts.count_tokens(&request) > facts.threshold_tokens(),
        "the admitted live route still counts the record"
    );
    drop(root);
}
