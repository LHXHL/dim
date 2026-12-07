use super::*;
use dim_agent_capabilities::{
    adapters::{DefaultPrepareModelPlugin, MockTools},
    compaction_settings::{CompactionContextModel, CompactionSettingsCell},
    context_model::ProductContextModel,
    defaults,
    history::HistoryRenderer,
    host::{HostFuture, IdentityContext, ModelDriver, ModelStream, PrepareContextHost},
    summary_strategy::ProductSummaryStrategyConfig,
};
use dim_agent_runtime::{
    AgentBuilder, AgentConfig, ConfigureUpdate, Feature, SessionConfig, SessionLines,
    testing::{MinimalHost, chain_events},
};
use dim_agent_types::{
    EventKind, InputMode, MessagePart, ModelOutputOutcome, ProviderResponseOutput, TurnOutcome,
};
use dim_app_server::provider::{
    ManagementPageRequest, ModelQuery, ProviderRouteCell, RouteContextModel, UpdateReplyKind,
};

#[tokio::test]
async fn indexed_names_match_full_catalog_across_pages_and_enrichment() {
    let home = temp_home("indexed-provider-names");
    let (root, provider) = provider_root(&home).await;
    let cancel = CancellationToken::new();
    let id = "00000000-0000-4000-8000-000000001668";
    let rows = [
        ("gpt-4o", "gpt-4o", None),
        ("probe-other", "GPT-4o", None),
        ("alias", "alias", None),
        ("a", "\u{2003}Shared\u{a0}", Some("Ignored · Channel")),
        ("a 2", "Shared", Some("Ignored · Channel")),
        ("reserved", "Shared · a", None),
        ("counter", "Shared · a 2", None),
        ("c", "Shared", Some("Ignored · Reserved")),
        ("label", "Shared · Reserved", None),
    ];
    let mut config = input(
        id,
        "http://127.0.0.1:1/v1",
        StaticAuth::Anonymous,
        None,
        "names",
        43,
    );
    config.models = rows
        .iter()
        .map(|(id, name, label)| {
            let mut entry = model(id, 43);
            entry.display_name = (*name).into();
            if let Some(label) = label {
                entry
                    .metadata
                    .get_or_insert_default()
                    .raw
                    .insert("magpie_label".into(), json!(label));
            }
            entry
        })
        .collect();
    config.models[4].status = ModelStatus::Unavailable;
    provider.create(config, &cancel).await.unwrap();
    for phase in 0..3 {
        let catalog = provider
            .catalog_for(id.into(), &cancel)
            .await
            .unwrap()
            .unwrap();
        let expected: std::collections::BTreeMap<_, _> = catalog
            .models
            .iter()
            .map(|m| (m.id.clone(), m.name.clone()))
            .collect();
        assert_eq!(expected["gpt-4o"], "GPT-4o · gpt-4o");
        let mut after = None;
        let mut actual = std::collections::BTreeMap::new();
        loop {
            let page = provider
                .query_models(
                    ModelQuery {
                        provider_id: Some(id.into()),
                        after,
                        limit: Some(1),
                        ..Default::default()
                    },
                    &cancel,
                )
                .await
                .unwrap();
            for row in page.models {
                actual.insert(row.model.id, row.model.name);
            }
            after = page.next;
            if after.is_none() {
                break;
            }
        }
        assert_eq!(actual, expected);
        for (model_id, name) in expected {
            let exact = provider
                .management(id.into(), Some(model_id), &cancel)
                .await
                .unwrap();
            let row = &exact.providers[0].models.as_ref().unwrap()[0];
            assert_eq!(
                row.catalog_name
                    .as_deref()
                    .unwrap_or(&row.model.display_name),
                name
            );
        }
        if phase == 0 {
            provider
                .update_model_config(
                    id.into(),
                    catalog.version,
                    "alias".into(),
                    serde_json::from_value(
                        json!({"alias":{"action":"set","value":"openai/gpt-4o"}}),
                    )
                    .unwrap(),
                    &cancel,
                )
                .await
                .unwrap();
        } else if phase == 1 {
            let changed = provider
                .set_enabled_models(
                    id.into(),
                    catalog.version,
                    catalog
                        .models
                        .iter()
                        .filter(|m| m.id != "probe-other")
                        .map(|m| m.id.clone())
                        .collect(),
                    &cancel,
                )
                .await
                .unwrap();
            provider
                .update_model_config(
                    id.into(),
                    changed.version,
                    "a".into(),
                    serde_json::from_value(json!({"displayName":"GPT-4o"})).unwrap(),
                    &cancel,
                )
                .await
                .unwrap();
            let db = rusqlite::Connection::open(home.join("native.sqlite")).unwrap();
            db.execute("UPDATE provider_bundle SET naming_revision='previous-naming-generation' WHERE provider_id=?1",[id]).unwrap();
        }
    }
    root.shutdown().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test]
async fn sparse_startup_summary_cas_and_bounded_payload_reads() {
    let home = temp_home("indexed-provider-work");
    let (root, provider) = provider_root(&home).await;
    let cancel = CancellationToken::new();
    let db = rusqlite::Connection::open(home.join("native.sqlite")).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM providers", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM provider_models", [], |r| r
            .get::<_, u32>(0))
            .unwrap(),
        0
    );
    let summary = provider
        .management_page(
            ManagementPageRequest {
                provider_id: Some("deepseek".into()),
                ..Default::default()
            },
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(summary.providers[0].version, Some(1));
    let updated=provider.update_reply("deepseek".into(),1,serde_json::from_value(json!({"enabled":true,"credential":{"action":"set_ref","reference":"fixture-reference"}})).unwrap(),UpdateReplyKind::Summary,&cancel).await.unwrap();
    let updated = serde_json::to_value(updated).unwrap();
    assert_eq!(updated["version"], 2);
    assert!(updated.get("models").is_none());
    assert!(!updated.to_string().contains("fixture-reference"));
    assert!(!dim_app_server::provider::testing::catalog_client_initialized(&provider));
    assert_eq!(
        db.query_row("SELECT count(*) FROM provider_models", [], |r| r
            .get::<_, u32>(0))
            .unwrap(),
        0
    );
    assert!(matches!(
        provider
            .update_reply(
                "deepseek".into(),
                1,
                serde_json::from_value(json!({"enabled":false})).unwrap(),
                UpdateReplyKind::Summary,
                &cancel
            )
            .await,
        Err(ProviderError::Conflict(_))
    ));
    let id = "00000000-0000-4000-8000-000000001669";
    let mut config = input(
        id,
        "http://127.0.0.1:1/v1",
        StaticAuth::Anonymous,
        None,
        "work",
        43,
    );
    config.connection.driver_kind = "azure-openai".into();
    config.connection.base_url = "https://fixture.openai.azure.com/openai".into();
    config.models = (0..4096)
        .map(|i| {
            let mut entry = model(&format!("unrelated-{i:04}"), 43);
            entry.display_name = format!("Distinct {i:04}");
            entry
        })
        .collect();
    provider.create(config, &cancel).await.unwrap();
    let page = provider
        .query_models(
            ModelQuery {
                provider_id: Some(id.into()),
                limit: Some(32),
                ..Default::default()
            },
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(page.models.len(), 32);
    eprintln!("4096-row page work: {:?}", page.work);
    assert_eq!(page.work.candidate_keys, 33);
    assert!(page.work.candidate_vm_steps < 1000, "{:?}", page.work);
    assert!(page.work.naming_rows <= 96, "{:?}", page.work);
    assert_eq!(page.work.stored_payloads, 32);
    assert_eq!(page.work.source_payloads, 0);
    let exact = provider
        .query_models(
            ModelQuery {
                provider_id: Some(id.into()),
                model_id: Some("unrelated-2048".into()),
                ..Default::default()
            },
            &cancel,
        )
        .await
        .unwrap();
    eprintln!("4096-row exact work: {:?}", exact.work);
    assert_eq!(exact.work.candidate_keys, 1);
    assert!(exact.work.candidate_vm_steps < 100, "{:?}", exact.work);
    assert!(exact.work.naming_rows <= 3, "{:?}", exact.work);
    assert_eq!(exact.work.stored_payloads, 1);
    db.execute_batch("CREATE TABLE model_writes (operation TEXT); CREATE TRIGGER model_update_probe AFTER UPDATE ON provider_models BEGIN INSERT INTO model_writes VALUES ('update'); END; CREATE TRIGGER model_insert_probe AFTER INSERT ON provider_models BEGIN INSERT INTO model_writes VALUES ('insert'); END; CREATE TRIGGER model_delete_probe AFTER DELETE ON provider_models BEGIN INSERT INTO model_writes VALUES ('delete'); END;").unwrap();
    db.execute("UPDATE provider_models SET entry='{unreadable' WHERE provider_id=?1 AND model_id='unrelated-4095'",[id]).unwrap();
    db.execute("DELETE FROM model_writes", []).unwrap();
    provider
        .update_reply(
            id.into(),
            1,
            serde_json::from_value(json!({"network":{"timeoutMs":{"action":"set","value":4000}}}))
                .unwrap(),
            UpdateReplyKind::Summary,
            &cancel,
        )
        .await
        .unwrap();
    let updated = provider
        .update_reply(
            id.into(),
            2,
            serde_json::from_value(json!({"baseUrl":"https://changed.openai.azure.com/openai"}))
                .unwrap(),
            UpdateReplyKind::Summary,
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(updated).unwrap()["modelsListed"],
        "unsupported"
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM model_writes", [], |r| r
            .get::<_, u32>(0))
            .unwrap(),
        0
    );
    let page = provider
        .query_models(
            ModelQuery {
                provider_id: Some(id.into()),
                limit: Some(32),
                ..Default::default()
            },
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(
        page.models.len(),
        32,
        "an unrelated corrupt payload is not parsed"
    );
    assert_eq!(page.models[0].version, 3);
    provider.delete_static(id.into(), 3, &cancel).await.unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM provider_bundle WHERE provider_id=?1",
            [id],
            |r| r.get::<_, u32>(0)
        )
        .unwrap(),
        0
    );
    root.shutdown().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test]
async fn archived_source_bases_keep_exact_names_through_native_backup_restore() {
    let home = temp_home("provider-source-archive");
    let (root, provider) = provider_root(&home).await;
    let cancel = CancellationToken::new();
    provider.update_reply("deepseek".into(),1,serde_json::from_value(json!({"enabled":true,"credential":{"action":"set_ref","reference":"fixture-reference"}})).unwrap(),UpdateReplyKind::Summary,&cancel).await.unwrap();
    let first = provider
        .query_models(
            ModelQuery {
                provider_id: Some("deepseek".into()),
                limit: Some(1),
                ..Default::default()
            },
            &cancel,
        )
        .await
        .unwrap();
    let model_id = first.models[0].model.id.clone();
    provider
        .update_model_config(
            "deepseek".into(),
            first.models[0].version,
            model_id.clone(),
            serde_json::from_value(json!({"displayName":"Pinned override"})).unwrap(),
            &cancel,
        )
        .await
        .unwrap();
    let first = provider
        .query_models(
            ModelQuery {
                provider_id: Some("deepseek".into()),
                model_id: Some(model_id.clone()),
                ..Default::default()
            },
            &cancel,
        )
        .await
        .unwrap();
    let expected = serde_json::to_value(&first.models[0]).unwrap();
    assert_eq!(first.models[0].model.name, "Pinned override");
    root.shutdown().await.unwrap();
    {
        let db = rusqlite::Connection::open(home.join("native.sqlite")).unwrap();
        db.execute("INSERT INTO provider_sources SELECT 'archived-fixture',image FROM provider_sources LIMIT 1",[]).unwrap();
        db.execute(
            "UPDATE provider_bases SET revision='archived-fixture' WHERE provider_id='deepseek'",
            [],
        )
        .unwrap();
        db.execute("UPDATE provider_bundle SET naming_revision='previous-naming-generation' WHERE provider_id='deepseek'", []).unwrap();
    }
    let archive = home.join("archive");
    let restored = home.join("restored");
    dim_app_server::storage::backup_store(home.join("native.sqlite"), archive.clone()).unwrap();
    dim_app_server::storage::restore_store(archive, restored.clone()).unwrap();
    std::fs::rename(
        restored.join("dimcode.sqlite"),
        restored.join("native.sqlite"),
    )
    .unwrap();
    let (root, provider) = provider_root(&restored).await;
    let catalog = provider
        .catalog_for("deepseek".into(), &cancel)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        catalog
            .models
            .iter()
            .find(|m| m.id == model_id)
            .unwrap()
            .name,
        "Pinned override"
    );
    let exact = provider
        .query_models(
            ModelQuery {
                model_id: Some(model_id),
                provider_id: Some("deepseek".into()),
                ..Default::default()
            },
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(serde_json::to_value(&exact.models[0]).unwrap(), expected);
    assert_eq!(exact.work.source_payloads, 1);
    assert_eq!(exact.work.stored_payloads, 1);
    root.shutdown().await.unwrap();
    {
        let db = rusqlite::Connection::open(restored.join("native.sqlite")).unwrap();
        let mut body: Value =
            serde_json::from_str(&provider_body(&db, "deepseek").unwrap()).unwrap();
        let mut historical = body["models"][0].clone();
        historical["modelId"] = json!("admitted-history");
        historical["displayName"] = json!("Admitted history");
        body["models"].as_array_mut().unwrap().push(historical);
        dim_app_server::provider::testing::replace_provider(
            &db,
            "deepseek",
            exact.models[0].version,
            &body.to_string(),
        )
        .unwrap();
        body["definitionFingerprint"] = Value::Null;
        body["version"] = json!(1);
        dim_app_server::provider::testing::replace_provider(
            &db,
            "retired-history",
            1,
            &body.to_string(),
        )
        .unwrap();
    }
    let (root, provider) = provider_root(&restored).await;
    let retired = provider
        .catalog_for("retired-history".into(), &cancel)
        .await
        .unwrap()
        .unwrap();
    assert!(
        retired
            .models
            .iter()
            .any(|model| model.id == "admitted-history")
    );
    let mut expected = expected;
    for reply in [UpdateReplyKind::Summary, UpdateReplyKind::Full] {
        let version = expected["version"].as_u64().unwrap() as u32;
        provider
            .update_reply(
                "deepseek".into(),
                version,
                serde_json::from_value(json!({"enabled":true})).unwrap(),
                reply,
                &cancel,
            )
            .await
            .unwrap();
        expected["version"] = json!(version + 1);
        let exact = provider
            .query_models(
                ModelQuery {
                    provider_id: Some("deepseek".into()),
                    model_id: Some(expected["model"]["id"].as_str().unwrap().into()),
                    ..Default::default()
                },
                &cancel,
            )
            .await
            .unwrap();
        assert_eq!(serde_json::to_value(&exact.models[0]).unwrap(), expected);
        assert_eq!(exact.work.source_payloads, 0);
        assert_eq!(exact.work.stored_payloads, 2);
    }
    let version = expected["version"].as_u64().unwrap() as u32;
    provider
        .delete_static("deepseek".into(), version, &cancel)
        .await
        .unwrap();
    provider
        .update_model_config(
            "deepseek".into(),
            version + 1,
            "admitted-history".into(),
            serde_json::from_value(json!({"displayName":"Edited admitted history"})).unwrap(),
            &cancel,
        )
        .await
        .unwrap();
    let catalog = provider
        .catalog_for("deepseek".into(), &cancel)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        catalog
            .models
            .iter()
            .find(|model| model.id == "admitted-history")
            .unwrap()
            .name,
        "Edited admitted history"
    );
    let db = rusqlite::Connection::open(restored.join("native.sqlite")).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM provider_bases WHERE provider_id='deepseek'",
            [],
            |row| row.get::<_, u32>(0)
        )
        .unwrap(),
        0,
        "ordinary edits preserve admitted history without guessing its source"
    );
    drop(db);
    root.shutdown().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test]
async fn management_pages_keep_hidden_models_and_single_enablement_is_scoped() {
    use dim_app_server::provider::ManagementModelPage;
    let home = temp_home("management-pages");
    let (root, provider) = provider_root(&home).await;
    let cancel = CancellationToken::new();
    let id = "00000000-0000-4000-8000-000000001744";
    let mut config = input(
        id,
        "http://127.0.0.1:1/v1",
        StaticAuth::Anonymous,
        None,
        "pages",
        43,
    );
    config.models = (0..70)
        .map(|i| model(&format!("model-{i:03}"), 43))
        .collect();
    config.models[69].status = ModelStatus::Unavailable;
    let created = provider.create(config, &cancel).await.unwrap();
    let version = created.info.version.unwrap();
    let version = provider
        .set_model_enabled(id.into(), version, "model-060".into(), false, &cancel)
        .await
        .unwrap();
    let methods = root
        .get::<dim_app_server::methods::ManagementMethods>()
        .unwrap();
    let owner = methods.provider("provider.model.set_enabled").unwrap();
    let written = owner.accept(
        "provider.model.set_enabled".into(),
        json!({"providerId":id,"expectedVersion":version,"modelId":"model-001","enabled":false}),
        None, cancel.clone(), |_| {},
    ).unwrap().reply.await.unwrap().unwrap();
    let version = serde_json::from_value::<u32>(written["version"].clone()).unwrap();
    let mut after = None;
    let mut seen = Vec::new();
    loop {
        let page = provider
            .management_window(
                id.into(),
                None,
                Some(ManagementModelPage {
                    after: after.clone(),
                    limit: Some(16),
                    query: None,
                }),
                &cancel,
            )
            .await
            .unwrap();
        let wire = owner
            .accept(
                "provider.management".into(),
                json!({"providerId":id,"page":{"after":after,"limit":16}}),
                None,
                cancel.clone(),
                |_| {},
            )
            .unwrap()
            .reply
            .await
            .unwrap()
            .unwrap();
        assert_eq!(wire, serde_json::to_value(&page).unwrap());
        assert_eq!(page.providers[0].info.version, Some(version));
        let models = page.providers[0].models.as_ref().unwrap();
        assert!(models.len() <= 16);
        seen.extend(models.iter().map(|m| (m.model.model_id.clone(), m.enabled)));
        after = page.next;
        if after.is_none() {
            break;
        }
    }
    assert_eq!(seen.len(), 70);
    assert!(seen.contains(&("model-001".into(), false)));
    assert!(
        seen.contains(&("model-060".into(), false)),
        "a write on the first page preserves a disabled model on another page"
    );
    let page = provider
        .management_window(
            id.into(),
            None,
            Some(ManagementModelPage {
                query: Some("model-069".into()),
                ..Default::default()
            }),
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(page.providers[0].models.as_ref().unwrap().len(), 1);
    assert_eq!(
        page.providers[0].models.as_ref().unwrap()[0].model.model_id,
        "model-069"
    );
    let page = provider
        .query_models(
            ModelQuery {
                provider_id: Some(id.into()),
                selectable_only: true,
                limit: Some(128),
                ..Default::default()
            },
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(page.models.len(), 67);
    assert!(
        page.models
            .iter()
            .all(|m| !m.disabled && m.model.unavailable_reason.is_none())
    );
    let written = owner
        .accept(
            "provider.models.edit".into(),
            json!({"providerId":id,"expectedVersion":version,"modelId":"model-002",
            "edit":{"displayName":"Edited"},"reply":"summary"}),
            None,
            cancel.clone(),
            |_| {},
        )
        .unwrap()
        .reply
        .await
        .unwrap()
        .unwrap();
    assert_eq!(written, json!({"version":version + 1}));
    let written = owner
        .accept(
            "provider.preferences.update".into(),
            json!({"providerId":id,"expectedVersion":version + 1,"modelId":"model-002",
                "patch":{"reasoningEffort":{"action":"clear"}},"reply":"summary"}),
            None,
            cancel.clone(),
            |_| {},
        )
        .unwrap()
        .reply
        .await
        .unwrap()
        .unwrap();
    assert_eq!(written, json!({"version":version + 2}));
    root.shutdown().await.unwrap();
}

fn codex_fixture() -> dim_app_server::codex_oauth::OpenAICodexOAuthConfig {
    let base = "http://127.0.0.1:9";
    dim_app_server::codex_oauth::OpenAICodexOAuthConfig {
        issuer: url::Url::parse(base).unwrap(),
        client_id: "fixture".into(),
        scope: "openid offline_access".into(),
        authorization: Some(url::Url::parse(&format!("{base}/authorize")).unwrap()),
        token: url::Url::parse(&format!("{base}/token")).unwrap(),
        device: None,
        redirect: Some(url::Url::parse("http://localhost:1455/auth/callback").unwrap()),
        relay: url::Url::parse(&format!("{base}/relay")).unwrap(),
    }
}

/// A signed-in native account, as the OAuth owner stores it: the state names
/// the digest of the token record it accepted.
fn signed_in_codex(home: &Path) {
    use sha2::Digest;
    let config = codex_fixture();
    let tokens = json!({
        "type":"oauth","access":"fixture-access","refresh":"fixture-refresh",
        "expires":9_007_199_254_740_000u64,
        "issuer":config.issuer.as_str(),
        "tokenEndpoint":config.token.as_str(),
        "clientId":config.client_id,
        "scope":config.scope,
        "relayBaseUrl":config.relay.as_str(),
    });
    let state = json!({
        "schemaVersion":1,
        "generation":"00000000-0000-4000-8000-000000000001",
        "credentialRevision":1,
        "tokenDigest":format!("{:x}", sha2::Sha256::digest(serde_jcs::to_vec(&tokens).unwrap())),
    });
    std::fs::write(
        home.join("auth.json"),
        serde_json::to_vec(&json!({"openaiCodex":tokens,"openaiCodexAccountState":state})).unwrap(),
    )
    .unwrap();
}

async fn signed_in_provider_root(home: &Path) -> (Ctx, Arc<ProviderService>) {
    let root = Ctx::root().unwrap();
    root.plugin(
        dim_app_server::methods::ManagementMethodsPlugin::typed(&dim_app_server::catalog())
            .unwrap(),
    );
    root.plugin(FileStoragePlugin::new(vec![home.to_path_buf()]));
    root.plugin(SqliteStoragePlugin::new(home.join("native.sqlite")));
    root.plugin(ManagedProvidersPlugin::new(None));
    root.plugin(
        dim_app_server::codex_oauth::OpenAICodexOAuthPlugin::with_config(
            &names(),
            0,
            codex_fixture(),
        )
        .unwrap(),
    );
    root.plugin(dim_app_server::grok_oauth::GrokOAuthPlugin::new(&names(), 0).unwrap());
    root.plugin(dim_agent_aimux::AimuxPlugin::default());
    let view = root.plugin(provider_part(ProviderPlugin::new));
    tokio::time::timeout(std::time::Duration::from_secs(30), active(&view))
        .await
        .unwrap();
    let provider = root.get::<ProviderService>().unwrap();
    (root, provider)
}

/// A v51 store migrated with its bundle fingerprint intact keeps a builtin's
/// default entries pinned and has no source base. Toggling one model writes the
/// header alone: admitting a base on this early-return record would append the
/// same entries twice and leave every later read invalid.
#[tokio::test]
async fn pinned_builtin_enablement_keeps_its_admitted_history_readable() {
    use dim_app_server::provider::ManagementModelPage;
    let home = temp_home("pinned-builtin-enabled");
    let cancel = CancellationToken::new();
    let (root, provider) = provider_root(&home).await;
    provider
        .update_reply(
            "deepseek".into(),
            1,
            serde_json::from_value(json!({
                "enabled":true,
                "credential":{"action":"set_ref","reference":"fixture-reference"}
            }))
            .unwrap(),
            UpdateReplyKind::Summary,
            &cancel,
        )
        .await
        .unwrap();
    root.shutdown().await.unwrap();
    let pinned = {
        let db = rusqlite::Connection::open(home.join("native.sqlite")).unwrap();
        let (version, body) = provider_row(&db, "deepseek").unwrap();
        dim_app_server::provider::testing::replace_provider(&db, "deepseek", version, &body)
            .unwrap();
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM provider_bases WHERE provider_id='deepseek'",
                [],
                |row| row.get::<_, u32>(0)
            )
            .unwrap(),
            0
        );
        db.query_row(
            "SELECT count(*) FROM provider_models WHERE provider_id='deepseek'",
            [],
            |row| row.get::<_, u32>(0),
        )
        .unwrap()
    };
    assert!(pinned > 0, "the migrated record pins its default entries");
    let (root, provider) = provider_root(&home).await;
    let catalog = provider
        .catalog_for("deepseek".into(), &cancel)
        .await
        .unwrap()
        .unwrap();
    {
        let db = rusqlite::Connection::open(home.join("native.sqlite")).unwrap();
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM provider_bases WHERE provider_id='deepseek'",
                [],
                |row| row.get::<_, u32>(0)
            )
            .unwrap(),
            0,
            "the matching fingerprint adopts without reseeding"
        );
    }
    let model = catalog.models[0].id.clone();
    let version = provider
        .set_model_enabled(
            "deepseek".into(),
            catalog.version,
            model.clone(),
            false,
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(version, catalog.version + 1);
    let after = provider
        .catalog_for("deepseek".into(), &cancel)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.models.len(), catalog.models.len());
    assert!(after.disabled_model_ids.contains(&model));
    let exact = provider
        .query_models(
            ModelQuery {
                provider_id: Some("deepseek".into()),
                model_id: Some(model.clone()),
                ..Default::default()
            },
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(exact.models.len(), 1);
    assert!(exact.models[0].disabled);
    let page = provider
        .management_window(
            "deepseek".into(),
            None,
            Some(ManagementModelPage {
                limit: Some(128),
                ..Default::default()
            }),
            &cancel,
        )
        .await
        .unwrap();
    assert!(
        page.providers[0]
            .models
            .as_ref()
            .unwrap()
            .iter()
            .any(|row| row.model.model_id == model && !row.enabled)
    );
    let db = rusqlite::Connection::open(home.join("native.sqlite")).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM provider_bases WHERE provider_id='deepseek'",
            [],
            |row| row.get::<_, u32>(0)
        )
        .unwrap(),
        0,
        "a pinned builtin does not gain a base from enablement"
    );
    drop(db);
    root.shutdown().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

/// A fresh install's bundled native account has no `providers` row yet, and
/// enabling one of its models is its first configuration. The header must be
/// written before the base the record admits, whose `provider_id` references
/// that row.
#[tokio::test]
async fn fresh_builtin_enablement_writes_the_row_before_admitting_a_base() {
    let home = temp_home("fresh-builtin-enabled");
    let cancel = CancellationToken::new();
    signed_in_codex(&home);
    let (root, provider) = signed_in_provider_root(&home).await;
    let list = provider.list(&cancel).await.unwrap();
    assert!(
        list.providers
            .iter()
            .any(|row| row.provider_id == "openai-codex" && row.credential_configured)
    );
    let catalog = provider
        .catalog_for("openai-codex".into(), &cancel)
        .await
        .unwrap()
        .unwrap();
    let model = catalog
        .models
        .iter()
        .find(|model| model.unavailable_reason.is_none())
        .expect("the signed-in account's models are available")
        .id
        .clone();
    let version = provider
        .set_model_enabled(
            "openai-codex".into(),
            catalog.version,
            model.clone(),
            false,
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(version, catalog.version + 1);
    {
        let db = rusqlite::Connection::open(home.join("native.sqlite")).unwrap();
        for (table, count) in [("providers", 1), ("provider_bases", 1)] {
            assert_eq!(
                db.query_row(
                    &format!("SELECT count(*) FROM {table} WHERE provider_id='openai-codex'"),
                    [],
                    |row| row.get::<_, u32>(0)
                )
                .unwrap(),
                count,
                "{table} rows for the first configuration"
            );
        }
    }
    let after = provider
        .catalog_for("openai-codex".into(), &cancel)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.models.len(), catalog.models.len());
    assert!(after.disabled_model_ids.contains(&model));
    let exact = provider
        .query_models(
            ModelQuery {
                provider_id: Some("openai-codex".into()),
                model_id: Some(model.clone()),
                ..Default::default()
            },
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(exact.models.len(), 1);
    assert!(exact.models[0].disabled);
    let page = provider
        .query_models(
            ModelQuery {
                provider_id: Some("openai-codex".into()),
                limit: Some(128),
                ..Default::default()
            },
            &cancel,
        )
        .await
        .unwrap();
    assert!(
        page.models
            .iter()
            .any(|row| row.model.id == model && row.disabled)
    );
    root.get::<dim_app_server::codex_oauth::OpenAICodexOAuthService>()
        .unwrap()
        .logout(&cancel)
        .await
        .unwrap();
    let list = provider.list(&cancel).await.unwrap();
    assert!(
        list.providers
            .iter()
            .any(|row| row.provider_id == "openai-codex" && !row.credential_configured),
        "the saved model edit keeps the signed-out legacy provider discoverable"
    );
    root.shutdown().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

/// One row of the SQL write probe: which Provider-owned table changed, and how.
fn install_write_probe(db: &rusqlite::Connection) {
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

fn reset_probe(db: &rusqlite::Connection) {
    db.execute("DELETE FROM write_probe", []).unwrap();
}

macro_rules! rpc {
    ($methods:expr, $name:literal, $params:expr, $cancel:expr) => {{
        let owner = $methods.provider($name).unwrap();
        owner
            .accept($name.into(), $params, None, $cancel.clone(), |_| {})
            .unwrap()
            .reply
            .await
            .unwrap()
            .unwrap()
    }};
}

async fn rpc_result(
    methods: &dim_app_server::methods::ManagementMethods,
    name: &str,
    params: Value,
    cancel: &CancellationToken,
) -> Result<Value, dim_agent_capabilities::methods::RpcError> {
    methods
        .provider(name)
        .unwrap()
        .accept(name.into(), params, None, cancel.clone(), |_| {})
        .unwrap()
        .reply
        .await
        .unwrap()
}

/// A known-target summary write reads only the target and writes only the
/// rows that target owns: one descriptor decode at most, one name row, and no
/// rebuild of the other 4095 rows.
#[tokio::test]
async fn summary_model_writes_read_and_rewrite_only_the_target_at_4096_models() {
    let home = temp_home("provider-scoped-writes");
    let (root, provider) = provider_root(&home).await;
    let cancel = CancellationToken::new();
    let id = "00000000-0000-4000-8000-000000001755";
    let mut config = input(
        id,
        "http://127.0.0.1:1/v1",
        StaticAuth::Anonymous,
        None,
        "scoped",
        43,
    );
    config.models = (0..4096)
        .map(|i| {
            let mut entry = model(&format!("model-{i:04}"), 43);
            entry.display_name = if i < 3 {
                "Shared".into()
            } else {
                format!("Distinct {i:04}")
            };
            entry
        })
        .collect();
    let created = provider.create(config, &cancel).await.unwrap();
    assert_eq!(created.info.version, Some(1));
    let db = rusqlite::Connection::open(home.join("native.sqlite")).unwrap();
    install_write_probe(&db);
    let methods = root
        .get::<dim_app_server::methods::ManagementMethods>()
        .unwrap();
    let catalog = provider
        .catalog_for(id.into(), &cancel)
        .await
        .unwrap()
        .unwrap();
    let expected_name = |model: &str| {
        catalog
            .models
            .iter()
            .find(|entry| entry.id == model)
            .unwrap()
            .name
            .clone()
    };
    let group: Vec<String> = ["model-0000", "model-0001", "model-0002"]
        .iter()
        .map(|model| expected_name(model))
        .collect();

    reset_probe(&db);
    let written = rpc!(
        methods,
        "provider.models.edit",
        json!({"providerId":id,"expectedVersion":1,"modelId":"model-0000",
            "edit":{"displayName":"Shared Two"},"reply":"summary"}),
        cancel
    );
    assert_eq!(written, json!({"version":2}));
    assert_eq!(
        (
            probe(&db, "provider_names", "delete"),
            probe(&db, "provider_names", "insert")
        ),
        (1, 1),
        "only the edited target's name row is replaced"
    );
    assert_eq!(
        probe(&db, "provider_name_keys", "insert"),
        3,
        "the edited target gains its display, fallback and equality keys"
    );
    assert_eq!(
        (
            probe(&db, "provider_models", "update"),
            probe(&db, "provider_models", "insert")
        ),
        (0, 1),
        "the edit writes one override row and moves no default row"
    );
    let after = provider
        .catalog_for(id.into(), &cancel)
        .await
        .unwrap()
        .unwrap();
    for (model, before) in ["model-0000", "model-0001", "model-0002"].iter().zip(group) {
        let exact = provider
            .query_models(
                ModelQuery {
                    provider_id: Some(id.into()),
                    model_id: Some((*model).into()),
                    ..Default::default()
                },
                &cancel,
            )
            .await
            .unwrap();
        let catalog_name = after
            .models
            .iter()
            .find(|entry| entry.id == *model)
            .unwrap()
            .name
            .clone();
        assert_eq!(
            exact.models[0].model.name, catalog_name,
            "{model}: {before}"
        );
    }
    assert_eq!(
        after
            .models
            .iter()
            .find(|m| m.id == "model-0000")
            .unwrap()
            .name,
        "Shared Two"
    );

    // An alias changes the effective name without a descriptor row.
    reset_probe(&db);
    let written = rpc!(
        methods,
        "provider.models.edit",
        json!({"providerId":id,"expectedVersion":2,"modelId":"model-0100",
            "edit":{"alias":{"action":"set","value":"openai/model-0100"}},"reply":"summary"}),
        cancel
    );
    assert_eq!(written, json!({"version":3}));
    assert_eq!(
        (
            probe(&db, "provider_names", "delete"),
            probe(&db, "provider_names", "insert")
        ),
        (1, 1)
    );
    assert_eq!(
        (
            probe(&db, "provider_models", "insert"),
            probe(&db, "provider_models", "update")
        ),
        (0, 0),
        "an alias-only edit writes no descriptor row"
    );

    reset_probe(&db);
    let written = rpc!(
        methods,
        "provider.models.edit",
        json!({"providerId":id,"expectedVersion":3,"modelId":"model-0100",
            "edit":{"alias":{"action":"clear"}},"reply":"summary"}),
        cancel
    );
    assert_eq!(written, json!({"version":4}));
    assert_eq!(
        (
            probe(&db, "provider_names", "delete"),
            probe(&db, "provider_names", "insert")
        ),
        (1, 1)
    );

    // A display-name override, then its reset.
    reset_probe(&db);
    let written = rpc!(
        methods,
        "provider.models.edit",
        json!({"providerId":id,"expectedVersion":4,"modelId":"model-0100",
            "edit":{"displayName":"Renamed 0100"},"reply":"summary"}),
        cancel
    );
    assert_eq!(written, json!({"version":5}));
    reset_probe(&db);
    let written = rpc!(
        methods,
        "provider.models.edit",
        json!({"providerId":id,"expectedVersion":5,"modelId":"model-0100",
            "edit":{"displayName":"Renamed 0100"},"reply":"summary"}),
        cancel
    );
    assert_eq!(written, json!({"version":6}));
    reset_probe(&db);
    let written = rpc!(
        methods,
        "provider.models.reset",
        json!({"providerId":id,"expectedVersion":6,"modelId":"model-0100","reply":"summary"}),
        cancel
    );
    assert_eq!(written, json!({"version":7}));
    assert_eq!(
        (
            probe(&db, "provider_models", "delete"),
            probe(&db, "provider_models", "insert")
        ),
        (1, 0),
        "the reset removes only the target's override"
    );
    assert_eq!(
        (
            probe(&db, "provider_names", "delete"),
            probe(&db, "provider_names", "insert")
        ),
        (1, 1)
    );

    // A preference write moves no descriptor and no name row.
    reset_probe(&db);
    let written = rpc!(
        methods,
        "provider.preferences.update",
        json!({"providerId":id,"expectedVersion":7,"modelId":"model-0100",
            "patch":{"reasoningEffort":{"action":"clear"}},"reply":"summary"}),
        cancel
    );
    assert_eq!(written, json!({"version":8}));
    assert_eq!(
        (
            probe(&db, "provider_names", "insert") + probe(&db, "provider_names", "delete"),
            probe(&db, "provider_name_keys", "insert") + probe(&db, "provider_name_keys", "delete"),
        ),
        (0, 0),
        "a preference-only write leaves the name index alone"
    );
    assert_eq!(
        (
            probe(&db, "provider_models", "insert"),
            probe(&db, "provider_models", "update")
        ),
        (0, 0)
    );

    // Creation checks the ID by index and inserts one user row and one name row.
    reset_probe(&db);
    let written = rpc!(
        methods,
        "provider.models.create",
        json!({"providerId":id,"expectedVersion":8,"model":model("added",43),"reply":"summary"}),
        cancel
    );
    assert_eq!(written, json!({"version":9}));
    assert_eq!(
        (
            probe(&db, "provider_models", "insert"),
            probe(&db, "provider_models", "update")
        ),
        (1, 0)
    );
    assert_eq!(
        (
            probe(&db, "provider_names", "delete"),
            probe(&db, "provider_names", "insert")
        ),
        (0, 1)
    );

    // Deletion clears the target's owned references in the same transaction.
    reset_probe(&db);
    let written = rpc!(
        methods,
        "provider.models.delete",
        json!({"providerId":id,"expectedVersion":9,"modelId":"added","reply":"summary"}),
        cancel
    );
    assert_eq!(written, json!({"version":10}));
    assert_eq!(
        (
            probe(&db, "provider_models", "delete"),
            probe(&db, "provider_models", "insert")
        ),
        (1, 0)
    );
    assert_eq!(
        (
            probe(&db, "provider_names", "delete"),
            probe(&db, "provider_names", "insert")
        ),
        (1, 0)
    );
    assert_eq!(
        provider
            .query_models(
                ModelQuery {
                    provider_id: Some(id.into()),
                    model_id: Some("added".into()),
                    ..Default::default()
                },
                &cancel,
            )
            .await
            .unwrap()
            .models
            .len(),
        0
    );

    // A stale version and an invalid edit leave the record and version alone.
    let before: Value = serde_json::from_str(&provider_body(&db, id).unwrap()).unwrap();
    let conflict = rpc_result(
        &methods,
        "provider.models.edit",
        json!({"providerId":id,"expectedVersion":9,"modelId":"model-0100",
            "edit":{"displayName":"Stale"},"reply":"summary"}),
        &cancel,
    )
    .await
    .unwrap_err();
    assert_eq!(conflict.data.unwrap().app_error, "provider_conflict");
    let invalid = rpc_result(
        &methods,
        "provider.models.edit",
        json!({"providerId":id,"expectedVersion":10,"modelId":"model-0100",
            "edit":{"displayName":"  "},"reply":"summary"}),
        &cancel,
    )
    .await
    .unwrap_err();
    assert_eq!(invalid.data.unwrap().app_error, "provider_invalid_config");
    let after_write: Value = serde_json::from_str(&provider_body(&db, id).unwrap()).unwrap();
    assert_eq!(
        after_write, before,
        "refused writes leave the record unchanged"
    );

    root.shutdown().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

/// Two summary writes on one expected version commit once; the loser sees the
/// same conflict a full write would.
#[tokio::test]
async fn concurrent_summary_writes_commit_one_expected_version() {
    let home = temp_home("provider-concurrent-summary");
    let (root, provider) = provider_root(&home).await;
    let cancel = CancellationToken::new();
    let id = "00000000-0000-4000-8000-000000001756";
    let config = input(
        id,
        "http://127.0.0.1:1/v1",
        StaticAuth::Anonymous,
        None,
        "concurrent",
        43,
    );
    provider.create(config, &cancel).await.unwrap();
    let first = {
        let provider = provider.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move {
            provider
                .update_model_config(
                    id.into(),
                    1,
                    "same".into(),
                    Some(serde_json::from_value(json!({"displayName":"First"})).unwrap()),
                    &cancel,
                )
                .await
        })
    };
    let second = {
        let provider = provider.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move {
            provider
                .update_model_config(
                    id.into(),
                    1,
                    "same".into(),
                    Some(serde_json::from_value(json!({"displayName":"Second"})).unwrap()),
                    &cancel,
                )
                .await
        })
    };
    let first = first.await.unwrap();
    let second = second.await.unwrap();
    assert_eq!(
        [first.is_ok(), second.is_ok()]
            .into_iter()
            .filter(|ok| *ok)
            .count(),
        1,
        "exactly one write wins the expected version"
    );
    let loser = first.err().or_else(|| second.err()).unwrap();
    assert!(
        matches!(loser, ProviderError::Conflict(_)),
        "the loser reports the version conflict: {loser:?}"
    );
    let catalog = provider
        .catalog_for(id.into(), &cancel)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(catalog.version, 2);
    assert!(matches!(
        catalog.models[0].name.as_str(),
        "First" | "Second"
    ));
    root.shutdown().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}

/// A fresh builtin's first model write admits its base without duplicating the
/// bundled rows, and a migrated pinned builtin keeps its history; both stay
/// readable across a restart and agree across exact, page and full reads.
#[tokio::test]
async fn fresh_and_pinned_builtins_survive_target_scoped_edits() {
    let cancel = CancellationToken::new();
    let target = "deepseek-v4-flash";
    for pinned in [false, true] {
        let home = temp_home(if pinned {
            "provider-pinned-edit"
        } else {
            "provider-fresh-edit"
        });
        let (root, provider) = provider_root(&home).await;
        if pinned {
            provider
                .update_reply(
                    "deepseek".into(),
                    1,
                    serde_json::from_value(json!({
                        "enabled": true,
                        "credential": {"action": "set_ref", "reference": "fixture-reference"}
                    }))
                    .unwrap(),
                    UpdateReplyKind::Summary,
                    &cancel,
                )
                .await
                .unwrap();
            root.shutdown().await.unwrap();
            {
                let db = rusqlite::Connection::open(home.join("native.sqlite")).unwrap();
                let (version, body) = provider_row(&db, "deepseek").unwrap();
                dim_app_server::provider::testing::replace_provider(
                    &db, "deepseek", version, &body,
                )
                .unwrap();
            }
            let (root, provider) = provider_root(&home).await;
            let edited = provider
                .update_model_config(
                    "deepseek".into(),
                    2,
                    target.into(),
                    Some(serde_json::from_value(json!({"displayName":"Pinned edit"})).unwrap()),
                    &cancel,
                )
                .await
                .unwrap();
            assert_eq!(edited.version, 3);
            assert_eq!(
                provider
                    .query_models(
                        ModelQuery {
                            provider_id: Some("deepseek".into()),
                            model_id: Some(target.into()),
                            ..Default::default()
                        },
                        &cancel,
                    )
                    .await
                    .unwrap()
                    .models[0]
                    .model
                    .name,
                "Pinned edit"
            );
            let db = rusqlite::Connection::open(home.join("native.sqlite")).unwrap();
            assert_eq!(
                db.query_row(
                    "SELECT count(*) FROM provider_bases WHERE provider_id='deepseek'",
                    [],
                    |r| r.get::<_, u32>(0)
                )
                .unwrap(),
                0,
                "a pinned builtin gains no base from a target edit"
            );
            root.shutdown().await.unwrap();
        } else {
            let edited = provider
                .update_model_config(
                    "deepseek".into(),
                    1,
                    target.into(),
                    Some(serde_json::from_value(json!({"displayName":"Fresh edit"})).unwrap()),
                    &cancel,
                )
                .await
                .unwrap();
            assert_eq!(edited.version, 2);
            let db = rusqlite::Connection::open(home.join("native.sqlite")).unwrap();
            assert_eq!(
                db.query_row(
                    "SELECT count(*) FROM provider_bases WHERE provider_id='deepseek'",
                    [],
                    |r| r.get::<_, u32>(0)
                )
                .unwrap(),
                1,
                "the first write admits the builtin base"
            );
            assert_eq!(
                db.query_row(
                    "SELECT count(*) FROM (SELECT model_id FROM provider_models WHERE provider_id='deepseek' GROUP BY model_id HAVING count(*)>1)",
                    [],
                    |r| r.get::<_, u32>(0)
                )
                .unwrap(),
                0,
                "a target edit writes no duplicate bundled row"
            );
            drop(db);
            provider
                .update_reply(
                    "deepseek".into(),
                    2,
                    serde_json::from_value(json!({
                        "enabled": true,
                        "credential": {"action": "set_ref", "reference": "fixture-reference"}
                    }))
                    .unwrap(),
                    UpdateReplyKind::Summary,
                    &cancel,
                )
                .await
                .unwrap();
            root.shutdown().await.unwrap();
        }
        let (root, provider) = provider_root(&home).await;
        let catalog = provider
            .catalog_for("deepseek".into(), &cancel)
            .await
            .unwrap()
            .unwrap();
        assert!(catalog.models.len() > 1, "the catalog keeps every model");
        let expected = if pinned { "Pinned edit" } else { "Fresh edit" };
        let full_name = catalog
            .models
            .iter()
            .find(|model| model.id == target)
            .unwrap()
            .name
            .clone();
        assert_eq!(full_name, expected);
        let exact = provider
            .query_models(
                ModelQuery {
                    provider_id: Some("deepseek".into()),
                    model_id: Some(target.into()),
                    ..Default::default()
                },
                &cancel,
            )
            .await
            .unwrap();
        assert_eq!(exact.models[0].model.name, full_name);
        let page = provider
            .query_models(
                ModelQuery {
                    provider_id: Some("deepseek".into()),
                    limit: Some(128),
                    ..Default::default()
                },
                &cancel,
            )
            .await
            .unwrap();
        assert_eq!(
            page.models
                .iter()
                .find(|row| row.model.id == target)
                .unwrap()
                .model
                .name,
            full_name
        );
        root.shutdown().await.unwrap();
        std::fs::remove_dir_all(home).unwrap();
    }
}

/// The official DeepSeek Responses route is the only combination that
/// declares provider-side web search; every neighbor keeps its old catalog.
#[tokio::test]
async fn the_official_deepseek_route_alone_declares_provider_web_search() {
    let home = temp_home("provider-web-search");
    let (root, provider) = provider_root(&home).await;
    let cancel = CancellationToken::new();
    let cases = [
        (
            "00000000-0000-4000-8000-000000001835",
            "openai-responses",
            "https://api.deepseek.com",
            None,
            true,
        ),
        (
            "00000000-0000-4000-8000-000000001836",
            "openai-responses",
            "https://api.deepseek.com/v1",
            None,
            false,
        ),
        (
            "00000000-0000-4000-8000-000000001837",
            "openai-responses",
            "https://api.deepseek.com",
            Some(("host", "gateway.example.test")),
            false,
        ),
        (
            "00000000-0000-4000-8000-000000001838",
            "openai-compatible",
            "https://api.deepseek.com",
            None,
            false,
        ),
    ];
    for (id, driver, base, host, declared) in cases {
        let mut config = input(id, base, StaticAuth::Anonymous, None, "search", 8192);
        config.connection.driver_kind = driver.into();
        config.models = vec![model("deepseek-flash", 8192)];
        if let Some((name, value)) = host {
            config
                .connection
                .headers
                .get_or_insert_default()
                .insert(name.into(), value.into());
        }
        provider.create(config, &cancel).await.unwrap();
        let catalog = provider
            .catalog_for(id.into(), &cancel)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            catalog.models[0].capabilities.provider_web_search, declared,
            "{driver} at {base} with host {host:?}"
        );
    }
    drop(root);
}

fn replay_record() -> dim_agent_types::ProviderResponseOutput {
    dim_agent_types::ProviderResponseOutput {
        model_id: "deepseek-flash".into(),
        endpoint: dim_agent_types::DEEPSEEK_RESPONSES_ENDPOINT.into(),
        items: vec![
            json!({
                "type": "message",
                "id": "m",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "x".repeat(16_000)}]
            })
            .as_object()
            .unwrap()
            .clone(),
        ],
    }
}

pub(super) fn replay_request(selection: &dim_agent_types::ModelSelection) -> Arc<ModelRequest> {
    let mut request = ModelRequest::new(
        selection.provider_id.clone(),
        selection.model_id.clone(),
        vec![
            Message::text(Role::User, "q"),
            Message {
                role: Role::Assistant,
                content: dim_agent_types::MessageContent::Parts(vec![
                    dim_agent_types::MessagePart::Text {
                        provider_metadata: None,
                        text: "short".into(),
                        start_time: None,
                        end_time: None,
                    },
                ]),
                response_output: Some(replay_record()),
            },
        ],
    );
    request.capability_snapshot = selection.capability_snapshot.clone();
    request.config = selection.config.clone();
    request.metadata = selection.metadata.clone();
    Arc::new(request)
}

fn replay_send_route(connection: &ModelConnection, model_id: &str) -> bool {
    let ModelConnection::Http(connection) = connection else {
        return false;
    };
    dim_agent_types::deepseek_responses_base_url(
        connection.protocol,
        &connection.base_url,
        model_id,
        connection
            .headers
            .keys()
            .any(|name| name.eq_ignore_ascii_case("host")),
    )
    .is_some()
}

async fn replay_counted(request: Arc<ModelRequest>) -> bool {
    use dim_agent_capabilities::host::ResolveContextModel;
    let model = dim_agent_capabilities::context_model::ProductContextModel
        .resolve(request.clone(), CancellationToken::new())
        .await
        .unwrap();
    model.count_tokens(&request) > model.threshold_tokens()
}

async fn replay_sent(root: &Ctx, request: Arc<ModelRequest>) -> bool {
    let resolver = root.get::<ProviderConnectionResolver>().unwrap();
    let resolved = resolver
        .0
        .resolve(request.clone(), CancellationToken::new())
        .await
        .unwrap();
    replay_send_route(&resolved.connection, &request.model_id)
}

/// The replay record's context budget and its sending decision read the same
/// connection: a startup direct connection at the official base URL counts the
/// record it hands back, while another base URL, a Host override, or a
/// credential header named host counts and sends neither.
#[tokio::test]
async fn replay_record_budget_and_sending_judge_the_same_connection() {
    async fn startup_selection(
        provider: &Arc<ProviderService>,
        home: &Path,
        base_url: &str,
        headers: Value,
    ) -> dim_app_server::provider::StartupSelection {
        provider
            .startup_configuration(
                dim_app_server::protocol::ModelSelection {
                    provider: None,
                    model_id: Some("deepseek-flash".into()),
                },
                home,
                ModelPreferences::default(),
                serde_json::from_value(json!({
                    "connection": {
                        "apiFormat": "openai-responses",
                        "baseUrl": base_url,
                        "apiKey": "fixture-key",
                        "headers": headers
                    },
                    "contextWindow": 4_000,
                    "maxOutputTokens": 100
                }))
                .unwrap(),
                None,
                None,
                &CancellationToken::new(),
            )
            .await
            .unwrap()
    }

    let home = temp_home("replay-route-facts");
    let (root, provider) = provider_root(&home).await;
    let cancel = CancellationToken::new();
    let official = startup_selection(&provider, &home, "https://api.deepseek.com", json!({})).await;
    let off_route =
        startup_selection(&provider, &home, "https://api.deepseek.com/v1", json!({})).await;
    let host_override = startup_selection(
        &provider,
        &home,
        "https://api.deepseek.com",
        json!({"Host": "gateway.example.test"}),
    )
    .await;
    let cases = [
        ("official startup", &official, true),
        ("startup base URL off the route", &off_route, false),
        ("startup Host override", &host_override, false),
    ];
    for (label, admission, expected) in cases {
        let request = replay_request(&admission.model);
        let counted = replay_counted(request.clone()).await;
        let sent = replay_sent(&root, request.clone()).await;
        assert_eq!(
            counted, expected,
            "{label}: the budget counts the record only when the request sends it"
        );
        assert_eq!(
            sent, expected,
            "{label}: the request hands the record back only on the official route"
        );
        assert_eq!(
            counted, sent,
            "{label}: counting and sending read the same connection"
        );
    }

    const STATIC: &str = "00000000-0000-4000-8000-000000001839";
    let mut config = input(
        STATIC,
        "https://api.deepseek.com",
        StaticAuth::CustomHeader {
            header_name: "host".into(),
        },
        Some("fixture"),
        "search",
        100,
    );
    config.connection.driver_kind = "openai-responses".into();
    let mut entry = model("deepseek-flash", 100);
    entry.capabilities.context_window = Some(4_000);
    config.models = vec![entry];
    provider.create(config, &cancel).await.unwrap();
    let selection = provider
        .configuration(
            Some(ModelId {
                provider_id: STATIC.into(),
                model_id: "deepseek-flash".into(),
            }),
            None,
            ModelPreferences::default(),
            &cancel,
        )
        .await
        .unwrap();
    let request = replay_request(&selection);
    let counted = replay_counted(request.clone()).await;
    let sent = replay_sent(&root, request.clone()).await;
    assert!(
        !counted,
        "a credential header named host is off the official route, so its record is not counted"
    );
    assert!(
        !sent,
        "a credential header named host is off the official route, so the record is not sent"
    );
    assert_eq!(
        counted, sent,
        "the static route's counting and sending read the same connection"
    );
    drop(root);
}

/// A static Provider record edited after adoption to a different route fact
/// must be selected again: resolving the adopted snapshot refuses with the
/// existing route-change error, while unrelated edits and a fresh selection
/// keep counting and sending agreeing.
#[tokio::test]
async fn an_edited_static_route_is_refused_until_the_model_is_selected_again() {
    use dim_agent_capabilities::host::HostErrorKind;

    async fn create(
        provider: &Arc<ProviderService>,
        id: &str,
        base: &str,
        cancel: &CancellationToken,
    ) {
        let mut config = input(id, base, StaticAuth::Anonymous, None, "route", 100);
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
        // A user model survives an endpoint edit's listing and a disabled edit,
        // so the Session keeps the model the edited route must serve.
        let mut entry = model("deepseek-flash", 100);
        entry.capabilities.context_window = Some(4_000);
        provider
            .create_model(id.into(), version, entry, cancel)
            .await
            .unwrap();
    }

    async fn adopted(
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

    async fn edit(
        provider: &Arc<ProviderService>,
        id: &str,
        patch: Value,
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
                serde_json::from_value(patch).unwrap(),
                cancel,
            )
            .await
            .unwrap();
    }

    async fn refused(
        resolver: &ProviderConnectionResolver,
        selection: &dim_agent_types::ModelSelection,
        cancel: &CancellationToken,
    ) {
        let error = resolver
            .0
            .resolve(replay_request(selection), cancel.clone())
            .await
            .err()
            .expect("an edited route must be selected again before it resolves");
        let HostError::Failed { kind, message, .. } = &error else {
            panic!("{error:?}");
        };
        assert_eq!(*kind, HostErrorKind::InvalidRequest, "{error:?}");
        assert_eq!(message, "Model route changed; select the model again");
    }

    async fn resolves(
        resolver: &ProviderConnectionResolver,
        selection: &dim_agent_types::ModelSelection,
        cancel: &CancellationToken,
    ) -> (bool, bool) {
        let request = replay_request(selection);
        let resolved = resolver
            .0
            .resolve(request.clone(), cancel.clone())
            .await
            .expect("a matching route resolves");
        let sent = replay_send_route(&resolved.connection, &request.model_id);
        let counted = replay_counted(request).await;
        assert_eq!(
            counted, sent,
            "counting and sending read the same connection after the edit"
        );
        (counted, sent)
    }

    let home = temp_home("edited-route");
    let (root, provider) = provider_root(&home).await;
    let cancel = CancellationToken::new();
    let resolver = root.get::<ProviderConnectionResolver>().unwrap();
    let route = |selection: &dim_agent_types::ModelSelection| {
        selection
            .capability_snapshot
            .as_ref()
            .unwrap()
            .capabilities
            .provider_web_search
    };
    let cases = [
        (
            "00000000-0000-4000-8000-000000001840",
            "https://api.deepseek.com/v1",
            "https://api.deepseek.com",
            false,
            true,
        ),
        (
            "00000000-0000-4000-8000-000000001841",
            "https://api.deepseek.com",
            "https://api.deepseek.com/v1",
            true,
            false,
        ),
    ];
    for (id, from, to, before_route, after_route) in cases {
        create(&provider, id, from, &cancel).await;
        let before = adopted(&provider, id, &cancel).await;
        assert_eq!(route(&before), before_route, "{id}: the adopted route");
        edit(&provider, id, json!({"displayName": "Renamed"}), &cancel).await;
        assert_eq!(
            resolves(&resolver, &before, &cancel).await,
            (before_route, before_route),
            "{id}: an unrelated edit keeps resolving"
        );
        // An enabled endpoint edit lists models from the new endpoint; disable
        // the record in the same patch so the test never reaches the network,
        // then enable the edited record the Session would run against.
        edit(
            &provider,
            id,
            json!({"enabled": false, "baseUrl": to}),
            &cancel,
        )
        .await;
        edit(&provider, id, json!({"enabled": true}), &cancel).await;
        refused(&resolver, &before, &cancel).await;
        let reselected = adopted(&provider, id, &cancel).await;
        assert_eq!(
            route(&reselected),
            after_route,
            "{id}: a fresh selection adopts the edited route"
        );
        assert_eq!(
            resolves(&resolver, &reselected, &cancel).await,
            (after_route, after_route),
            "{id}: after selecting again counting and sending agree"
        );
    }
    drop(root);
}

/// An adoption records the route fact it was admitted on, so a later edit is
/// compared with the fact the Session actually adopted.
#[tokio::test]
async fn an_adopted_selection_records_its_route_fact() {
    let home = temp_home("route-fact-recorded");
    let (root, provider) = provider_root(&home).await;
    let cancel = CancellationToken::new();
    for (id, base, official) in [
        (
            "00000000-0000-4000-8000-000000002001",
            "https://api.deepseek.com",
            true,
        ),
        (
            "00000000-0000-4000-8000-000000002002",
            "https://api.deepseek.com/v1",
            false,
        ),
    ] {
        let mut config = input(id, base, StaticAuth::Anonymous, None, "route-fact", 100);
        config.connection.driver_kind = "openai-responses".into();
        let mut entry = model("deepseek-flash", 100);
        entry.capabilities.context_window = Some(4_000);
        config.models = vec![entry];
        provider.create(config, &cancel).await.unwrap();
        let selection = provider
            .configuration(
                Some(ModelId {
                    provider_id: id.into(),
                    model_id: "deepseek-flash".into(),
                }),
                None,
                ModelPreferences::default(),
                &cancel,
            )
            .await
            .unwrap();
        let fact = selection
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.extensions.get("providerWebSearch"))
            .and_then(Value::as_bool);
        assert_eq!(
            fact,
            Some(official),
            "{id}: the adopted selection records the route fact it was admitted on"
        );
    }
    drop(root);
}

/// A preference update is not a new adoption: it must refuse a record whose
/// route fact changed after the selection was adopted, exactly as a turn does.
#[tokio::test]
async fn a_preference_update_refuses_a_route_fact_edited_after_adoption() {
    use dim_agent_capabilities::host::HostErrorKind;
    use dim_app_server::protocol::{ModelPreferenceUpdate, PreferenceUpdate};

    let home = temp_home("route-fact-preferences");
    let (root, provider) = provider_root(&home).await;
    let cancel = CancellationToken::new();
    let id = "00000000-0000-4000-8000-000000002003";
    let mut config = input(
        id,
        "https://api.deepseek.com/v1",
        StaticAuth::Anonymous,
        None,
        "preferences",
        100,
    );
    config.connection.driver_kind = "openai-responses".into();
    config.models = Vec::new();
    provider.create(config, &cancel).await.unwrap();
    let version = provider
        .management(id.into(), None, &cancel)
        .await
        .unwrap()
        .providers[0]
        .info
        .version
        .unwrap();
    let mut entry = model("deepseek-flash", 100);
    entry.capabilities.context_window = Some(4_000);
    provider
        .create_model(id.into(), version, entry, &cancel)
        .await
        .unwrap();
    let selection = provider
        .configuration(
            Some(ModelId {
                provider_id: id.into(),
                model_id: "deepseek-flash".into(),
            }),
            None,
            ModelPreferences::default(),
            &cancel,
        )
        .await
        .unwrap();
    let current = dim_agent_types::ModelConfiguration {
        provider_id: selection.provider_id.clone(),
        model_id: selection.model_id.clone(),
        capability_snapshot: selection.capability_snapshot.clone(),
        tools: None,
        tool_sources: Vec::new(),
        config: selection.config.clone(),
        metadata: selection.metadata.clone(),
    };
    let edit = |provider: &Arc<ProviderService>, patch: Value| {
        let provider = provider.clone();
        let cancel = cancel.clone();
        async move {
            let version = provider
                .management(id.into(), None, &cancel)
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
                    serde_json::from_value(patch).unwrap(),
                    &cancel,
                )
                .await
                .unwrap();
        }
    };
    edit(
        &provider,
        json!({"enabled": false, "baseUrl": "https://api.deepseek.com"}),
    )
    .await;
    edit(&provider, json!({"enabled": true})).await;
    let update = ModelPreferenceUpdate {
        reasoning_effort: Some(PreferenceUpdate::Value("high".into())),
        service_tier: None,
    };
    let error = provider
        .apply_preferences(&current, &update, &cancel)
        .await
        .expect_err("an edited route fact must be selected again before preferences apply");
    let HostError::Failed { kind, message, .. } = &error else {
        panic!("{error:?}");
    };
    assert_eq!(*kind, HostErrorKind::InvalidRequest, "{error:?}");
    assert_eq!(message, "Model route changed; select the model again");
    drop(root);
}

/// The serialized selection origin/main wrote for the official route: its
/// snapshot has no `providerWebSearch` and its metadata names only the
/// protocol. Generated from origin/main's own serializer, not hand-written.
pub(super) const OLD_OFFICIAL_SELECTION: &str = r#"{
  "providerId": "00000000-0000-4000-8000-000000003001",
  "modelId": "deepseek-flash",
  "capabilitySnapshot": {
    "target": {
      "providerId": "00000000-0000-4000-8000-000000003001",
      "modelId": "deepseek-flash"
    },
    "capabilities": {
      "modalities": ["text"],
      "toolCalling": true,
      "streaming": true,
      "structuredOutput": true,
      "vision": false,
      "audio": false,
      "reasoning": true,
      "contextWindow": 4000,
      "maxOutputTokens": 100
    },
    "reasoning": {
      "supported": true,
      "defaultEnabled": true,
      "effortOptions": ["low", "high", "max"],
      "interleaved": true,
      "summaries": true,
      "visibility": "summary",
      "continuation": ["thinking_blocks"],
      "off": {"kind": "thinking_type", "value": "disabled"}
    }
  },
  "config": {"maxTokens": 100.0},
  "metadata": {"providerProtocol": "openai-responses"}
}"#;

/// A Session saved before the route fact existed resolves an ordinary turn on
/// an unchanged official route without asking for a new selection; a fresh
/// selection records the fact, and a later route edit is refused again.
#[tokio::test]
async fn an_upgraded_selection_resolves_on_an_unchanged_route() {
    use dim_agent_capabilities::host::HostErrorKind;

    let home = temp_home("upgraded-selection");
    let (root, provider) = provider_root(&home).await;
    let cancel = CancellationToken::new();
    let id = "00000000-0000-4000-8000-000000003001";
    let mut config = input(
        id,
        "https://api.deepseek.com",
        StaticAuth::Anonymous,
        None,
        "upgrade",
        100,
    );
    config.connection.driver_kind = "openai-responses".into();
    let mut entry = model("deepseek-flash", 100);
    entry.capabilities.context_window = Some(4_000);
    config.models = vec![entry];
    provider.create(config, &cancel).await.unwrap();
    let old: dim_agent_types::ModelSelection =
        serde_json::from_str(OLD_OFFICIAL_SELECTION).unwrap();
    let resolver = root.get::<ProviderConnectionResolver>().unwrap();
    let resolved = resolver
        .0
        .resolve(replay_request(&old), cancel.clone())
        .await
        .expect("an unchanged official route resolves a pre-upgrade selection");
    assert!(
        replay_send_route(&resolved.connection, "deepseek-flash"),
        "the pre-upgrade selection keeps its official sending connection"
    );

    let reselected = provider
        .configuration(
            Some(ModelId {
                provider_id: id.into(),
                model_id: "deepseek-flash".into(),
            }),
            None,
            ModelPreferences::default(),
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(
        reselected
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.extensions.get("providerWebSearch"))
            .and_then(Value::as_bool),
        Some(true),
        "selecting the model again records the fact"
    );
    let version = provider
        .management(id.into(), None, &cancel)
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
            serde_json::from_value(json!({
                "enabled": false,
                "baseUrl": "https://api.deepseek.com/v1"
            }))
            .unwrap(),
            &cancel,
        )
        .await
        .unwrap();
    let version = provider
        .management(id.into(), None, &cancel)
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
            &cancel,
        )
        .await
        .unwrap();
    let error = match resolver
        .0
        .resolve(replay_request(&reselected), cancel.clone())
        .await
    {
        Ok(_) => panic!("a re-adopted selection refuses an edited route fact"),
        Err(error) => error,
    };
    let HostError::Failed { kind, message, .. } = &error else {
        panic!("{error:?}");
    };
    assert_eq!(*kind, HostErrorKind::InvalidRequest, "{error:?}");
    assert_eq!(message, "Model route changed; select the model again");
    drop(root);
}

type TurnCalls = Arc<Mutex<Vec<(Arc<ModelRequest>, ModelConnection)>>>;

struct DriftTurnModel {
    calls: TurnCalls,
    record: ProviderResponseOutput,
}

impl ModelDriver for DriftTurnModel {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        connection: ModelConnection,
        _: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        Box::pin(async move {
            let first = {
                let mut calls = self.calls.lock().unwrap();
                calls.push((request, connection));
                calls.len() == 1
            };
            let mut chunks = vec![Ok(ModelChunk::MessageStart {
                message_id: "reply".into(),
            })];
            if first {
                chunks.push(Ok(ModelChunk::ProviderResponse(self.record.clone())));
            }
            let text = if first { "first" } else { "next" };
            chunks.push(Ok(ModelChunk::Text(text.into())));
            chunks.push(Ok(ModelChunk::TextEnd));
            chunks.push(Ok(ModelChunk::Content(vec![MessagePart::Text {
                provider_metadata: None,
                text: text.into(),
                start_time: None,
                end_time: None,
            }])));
            chunks.push(Ok(ModelChunk::MessageStop {
                message_id: "reply".into(),
                reason: ModelStopReason::EndTurn,
            }));
            Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream)
        })
    }
}

/// The product's in-process model stack over a Provider owner of the test's
/// own: the real `ProviderPlugin`, the compaction decorator around
/// `RouteContextModel`, and the summary strategy. The route cell is bound to
/// the owner's live read, as the process row binds it.
async fn drift_turn_host(
    home: &Path,
    calls: TurnCalls,
    record: ProviderResponseOutput,
) -> (MinimalHost, Arc<ProviderService>) {
    let root = home.to_path_buf();
    let database = home.join("native.sqlite");
    let routes = ProviderRouteCell::default();
    let context = Arc::new(CompactionContextModel::new(
        Arc::new(RouteContextModel::new(
            Arc::new(ProductContextModel),
            routes.clone(),
        )),
        CompactionSettingsCell::default(),
    ));
    let mut builder = AgentBuilder::new(AgentConfig::default());
    builder
        .session_value(Arc::new(HistoryRenderer::default()))
        .session_value(Arc::new(PrepareContextHost(Arc::new(IdentityContext))))
        .require_feature(
            Feature::new("PrepareModelHost").session("PrepareModelHost", |names| {
                Ok(Box::new(DefaultPrepareModelPlugin::new(names)?))
            }),
        );
    defaults::install_compaction(
        &mut builder,
        context,
        ProductSummaryStrategyConfig::default(),
    );
    defaults::tool_host(&mut builder, Arc::new(MockTools));
    defaults::install_with_process_model(&mut builder);
    builder
        .plugin(move |_| {
            Ok(Box::new(FileStoragePlugin::new(vec![root.clone()])) as Box<dyn DynPlugin>)
        })
        .plugin(move |_| {
            Ok(Box::new(SqliteStoragePlugin::new(database.clone())) as Box<dyn DynPlugin>)
        })
        .plugin(|_| {
            Ok(Box::new(
                dim_app_server::methods::ManagementMethodsPlugin::typed(&dim_app_server::catalog())
                    .unwrap(),
            ) as Box<dyn DynPlugin>)
        })
        .plugin(|_| Ok(Box::new(ManagedProvidersPlugin::new(None)) as Box<dyn DynPlugin>))
        .plugin(|_| {
            Ok(Box::new(
                dim_app_server::codex_oauth::OpenAICodexOAuthPlugin::new(&names(), 0).unwrap(),
            ) as Box<dyn DynPlugin>)
        })
        .plugin(|_| {
            Ok(
                Box::new(dim_app_server::grok_oauth::GrokOAuthPlugin::new(&names(), 0).unwrap())
                    as Box<dyn DynPlugin>,
            )
        })
        .plugin(|_| Ok(Box::new(ProviderPlugin::new(&names()).unwrap()) as Box<dyn DynPlugin>));
    let host = MinimalHost::start_with(&builder, move |root, _| {
        let driver: Arc<dyn ModelDriver> = Arc::new(DriftTurnModel { calls, record });
        root.provide(ModelHost(driver))?;
        Ok(())
    })
    .await
    .unwrap();
    let provider = host.root().get::<ProviderService>().unwrap();
    let owner = provider.clone();
    routes.set(Arc::new(move |provider_id, model_id, cancel| {
        let owner = owner.clone();
        Box::pin(async move { owner.official_route(&provider_id, &model_id, &cancel).await })
    }));
    (host, provider)
}

fn route_fact(selection: &dim_agent_types::ModelSelection) -> Option<bool> {
    selection
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.extensions.get("providerWebSearch"))
        .and_then(Value::as_bool)
}

fn budget_events(events: &[Arc<dim_agent_types::AgentEvent>]) -> usize {
    events
        .iter()
        .filter(|event| matches!(&event.kind, EventKind::ContextBudget(_)))
        .count()
}

fn compaction_starts(events: &[Arc<dim_agent_types::AgentEvent>]) -> usize {
    events
        .iter()
        .filter(|event| matches!(&event.kind, EventKind::ContextCompactionStart(_)))
        .count()
}

/// A static record edited after adoption is refused before counting,
/// compaction or a model call; selecting again counts the record and hands it
/// back on the official connection.
#[tokio::test]
async fn a_drifted_static_route_stops_before_budgeting_and_replays_after_reselecting() {
    async fn create_static(
        provider: &Arc<ProviderService>,
        id: &str,
        base: &str,
        window: u64,
        cancel: &CancellationToken,
    ) {
        let mut config = input(id, base, StaticAuth::Anonymous, None, "drift-turn", 100);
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
        entry.capabilities.context_window = Some(window);
        provider
            .create_model(id.into(), version, entry, cancel)
            .await
            .unwrap();
    }

    async fn selection(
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

    async fn edit_endpoint(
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

    const OFFICIAL: &str = "00000000-0000-4000-8000-000000004001";
    const DRIFTED: &str = "00000000-0000-4000-8000-000000004002";
    let home = temp_home("drift-turn");
    let calls = Arc::new(Mutex::new(Vec::new()));
    let record = replay_record();
    let (host, provider) = drift_turn_host(&home, calls.clone(), record.clone()).await;
    let cancel = CancellationToken::new();
    create_static(
        &provider,
        OFFICIAL,
        "https://api.deepseek.com",
        32_000,
        &cancel,
    )
    .await;
    create_static(
        &provider,
        DRIFTED,
        "https://api.deepseek.com/v1",
        4_000,
        &cancel,
    )
    .await;

    let official = selection(&provider, OFFICIAL, &cancel).await;
    assert_eq!(route_fact(&official), Some(true));
    let session = host
        .create_session(SessionConfig::default(), Default::default())
        .await
        .unwrap();
    session
        .configure(
            ConfigureUpdate {
                sources: Vec::new(),
                model: Some(official),
            },
            "main",
        )
        .await
        .unwrap();
    session
        .submit("first".into(), InputMode::Queue, "main")
        .await
        .unwrap();
    session.idle("main").await.unwrap();
    {
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 1, "the first turn calls the model once");
        assert!(
            replay_send_route(&calls[0].1, "deepseek-flash"),
            "the first turn runs on the official connection"
        );
    }
    let events = chain_events(&session, "main", ..).await.unwrap();
    let stored = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ModelContent(data) => data.response_output.clone(),
            _ => None,
        })
        .expect("the first turn stores its record");
    assert_eq!(stored, record, "the stored record is the driver's");

    let drifted = selection(&provider, DRIFTED, &cancel).await;
    assert_eq!(route_fact(&drifted), Some(false));
    session
        .configure(
            ConfigureUpdate {
                sources: Vec::new(),
                model: Some(drifted),
            },
            "main",
        )
        .await
        .unwrap();
    edit_endpoint(&provider, DRIFTED, "https://api.deepseek.com", &cancel).await;

    let before = chain_events(&session, "main", ..).await.unwrap();
    let (budgets_before, starts_before) = (budget_events(&before), compaction_starts(&before));
    let calls_before = calls.lock().unwrap().len();
    session
        .submit("after the edit".into(), InputMode::Queue, "main")
        .await
        .unwrap();
    session.idle("main").await.unwrap();
    assert_eq!(
        calls.lock().unwrap().len(),
        calls_before,
        "the drifted route never reaches the model"
    );
    let after = chain_events(&session, "main", ..).await.unwrap();
    assert_eq!(
        budget_events(&after),
        budgets_before,
        "the drifted route records no context budget"
    );
    assert_eq!(
        compaction_starts(&after),
        starts_before,
        "the drifted route starts no compaction"
    );
    let failed = after
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::ModelOutputEnd(data) => match &data.outcome {
                ModelOutputOutcome::Failed { error, .. } => Some(error.clone()),
                _ => None,
            },
            _ => None,
        })
        .expect("the drifted turn fails before a model call");
    assert!(
        failed.contains("Model route changed; select the model again"),
        "{failed}"
    );
    let ended = after
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::TurnEnd(data) => Some(data.outcome.clone()),
            _ => None,
        })
        .expect("the turn ends");
    assert!(
        matches!(&ended, TurnOutcome::Failed { error } if error.contains("Model route changed")),
        "{ended:?}"
    );

    let official = selection(&provider, OFFICIAL, &cancel).await;
    assert_eq!(route_fact(&official), Some(true));
    session
        .configure(
            ConfigureUpdate {
                sources: Vec::new(),
                model: Some(official),
            },
            "main",
        )
        .await
        .unwrap();
    session
        .submit("after the reselect".into(), InputMode::Queue, "main")
        .await
        .unwrap();
    session.idle("main").await.unwrap();
    {
        let calls = calls.lock().unwrap();
        assert_eq!(
            calls.len(),
            calls_before + 1,
            "the reselected turn makes one model call"
        );
        let (request, connection) = calls.last().unwrap();
        assert!(
            replay_send_route(connection, "deepseek-flash"),
            "the reselected turn runs on the official connection"
        );
        let assistant = request
            .messages
            .iter()
            .rev()
            .find(|message| message.role == Role::Assistant)
            .expect("the earlier answer is in the request");
        assert_eq!(
            assistant.response_output.as_ref(),
            Some(&record),
            "the official connection hands the record back"
        );
    }
    let after_reselect = chain_events(&session, "main", ..).await.unwrap();
    assert_eq!(
        compaction_starts(&after_reselect),
        starts_before,
        "counting the record stays below the official window's trigger"
    );
    let budget = after_reselect
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::ContextBudget(data) => Some(data.estimated_input_tokens),
            _ => None,
        })
        .expect("the reselected turn records its budget");
    let record_tokens = serde_json::to_vec(&record).unwrap().len() as f64 / 4.;
    assert!(
        budget > record_tokens,
        "the budget counts the replay record: {budget} <= {record_tokens}"
    );
    host.close().await.unwrap();
    std::fs::remove_dir_all(home).unwrap();
}
