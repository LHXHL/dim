use super::*;

pub(super) fn catalog_features(entry: Option<CatalogModel>) -> Update {
    let images = entry.as_ref().is_none_or(|entry| {
        entry.capabilities.vision || entry.capabilities.modalities.iter().any(|m| m == "image")
    });
    let service_tiers = entry
        .and_then(|entry| entry.metadata?.service_tier)
        .is_some_and(|tier| {
            tier.supported
                && ["priority", "default"]
                    .iter()
                    .all(|value| tier.options.iter().any(|option| option == value))
        });
    Update::ModelFeatures {
        images,
        service_tiers,
    }
}

pub(super) struct Login {
    pub(super) tag: u64,
    pub(super) migrate_legacy: bool,
    pub(super) provider_id: String,
    pub(super) namespace: String,
    pub(super) attempt_id: String,
    pub(super) poll_at: Option<tokio::time::Instant>,
    pub(super) listener: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for Login {
    fn drop(&mut self) {
        if let Some(listener) = self.listener.take() {
            listener.abort();
        }
    }
}

pub(super) struct McpAttempt {
    pub(super) server_id: String,
    pub(super) attempt_id: String,
    pub(super) deadline: tokio::time::Instant,
    pub(super) listener: Option<tokio::task::JoinHandle<()>>,
}

pub(super) struct McpCallback {
    pub(super) attempt_id: String,
    pub(super) callback: crate::Result<(String, tokio::net::TcpStream)>,
}

impl Worker {
    pub(super) async fn providers(&mut self) -> Result<Vec<ProviderEntry>, String> {
        let current = self.model.as_ref().map(|model| model.provider_id.clone());
        let entries = self
            .provider_summaries()
            .await
            .map_err(|error| error.to_string())?;
        entries
            .into_iter()
            .filter_map(|entry| {
                let plan_account = entry.account.as_ref().is_some_and(|account| {
                    matches!(
                        account.namespace.as_str(),
                        crate::commands::login::CHATGPT_NAMESPACE
                            | crate::commands::login::GOOGLE_NAMESPACE
                    )
                });
                let ready = entry
                    .account
                    .as_ref()
                    .and_then(|account| account.state.as_ref())
                    .is_some_and(|state| state.account.is_some());
                let account = entry.account.map(|account| AccountDescriptor {
                    namespace: account.namespace,
                    login_methods: account.login_methods,
                });
                let result = match entry.connection {
                    Some(connection) => {
                        let Some(enabled) = entry.enabled else {
                            return Some(Err("Static Provider enable flag is missing".into()));
                        };
                        if entry.version.is_none() {
                            return Some(Err("Static Provider record version is missing".into()));
                        }
                        let status = if !enabled {
                            "disabled"
                        } else if connection.credential_configured
                            || connection.auth["type"] == "anonymous"
                        {
                            "connected"
                        } else {
                            "disconnected"
                        };
                        (
                            status,
                            enabled,
                            connection.driver_kind,
                            Some(connection.base_url).filter(|url| !url.is_empty()),
                            connection.credential_configured.then(|| "••••••••".into()),
                            connection.glued_prefix,
                        )
                    }
                    None if plan_account => (
                        if ready { "connected" } else { "disconnected" },
                        true,
                        entry.provider_id.clone(),
                        None,
                        None,
                        None,
                    ),
                    None => return None,
                };
                let (status, enabled, driver, base_url, api_key_preview, glued_prefix) = result;
                Some(Ok(ProviderEntry {
                    is_current: current.as_deref() == Some(entry.provider_id.as_str()),
                    status: status.into(),
                    enabled,
                    custom: entry.source == "custom",
                    base_url,
                    api_key_preview,
                    glued_prefix,
                    id: entry.provider_id,
                    version: entry.version,
                    name: entry.display_name,
                    driver,
                    account,
                }))
            })
            .collect()
    }

    pub(super) async fn provider_summaries(&mut self) -> crate::Result<Vec<ManagementInfo>> {
        if !self.client.supports(&PROVIDER_METHODS) {
            return Err("This daemon cannot manage providers".into());
        }
        let mut providers = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let mut params = json!({});
            if let Some(id) = after {
                params["after"] = json!(id);
            }
            let page: ProviderManagementPage = self
                .client
                .typed("provider.management.list", params)
                .await?;
            for error in page.errors {
                self.send(Update::Notice(format!(
                    "{}: {}",
                    error.provider_id, error.message
                )));
            }
            providers.extend(page.providers);
            after = page.next;
            if after.is_none() {
                break;
            }
        }
        Ok(providers)
    }

    pub(super) async fn create_provider(
        &mut self,
        provider_id: String,
        name: String,
        base_url: String,
        api_key: String,
    ) -> Result<String, String> {
        #[derive(Deserialize)]
        struct Probed {
            models: Vec<serde_json::Value>,
        }
        let result: crate::Result<String> = async {
            if let Some(existing) = self
                .provider_summaries()
                .await?
                .into_iter()
                .find(|provider| provider.provider_id == provider_id)
            {
                return Err(format!(
                    "Provider {} already exists; review the retained draft and press Apply again",
                    existing.display_name
                )
                .into());
            }
            let connection = json!({
                "driverKind": "openai-compatible",
                "auth": {"type": "bearer"},
                "baseUrl": base_url,
                "credential": {"action": "set", "value": api_key},
            });
            let probed: Probed = self
                .client
                .typed(
                    "provider.probe",
                    json!({"providerId": provider_id, "connection": connection}),
                )
                .await?;
            self.client
                .rpc(
                    "provider.create",
                    json!({
                        "providerId": provider_id,
                        "displayName": name,
                        "connection": connection,
                        "models": probed.models,
                        "enabled": true,
                    }),
                )
                .await?;
            Ok(format!("Added {name}"))
        }
        .await;
        result.map_err(|error| error.to_string())
    }

    pub(super) async fn provider_action(
        &mut self,
        action: ProviderAction,
    ) -> Result<String, String> {
        if let ProviderAction::Create {
            provider_id,
            name,
            base_url,
            api_key,
        } = action
        {
            return self
                .create_provider(provider_id, name, base_url, api_key)
                .await;
        }
        let (provider_id, expected_version, patch, probe, notice) = match action {
            ProviderAction::Configure {
                provider_id,
                expected_version,
                api_key,
                base_url,
                enabled,
                glued_prefix,
            } => {
                let probe = api_key.is_some() || base_url.is_some();
                let mut patch = json!({});
                if let Some(key) = api_key {
                    patch["credential"] = json!({"action":"set","value":key});
                }
                if let Some(url) = base_url {
                    patch["baseUrl"] = json!(url);
                }
                if let Some(enabled) = enabled {
                    patch["enabled"] = json!(enabled);
                }
                if let Some(prefix) = glued_prefix {
                    patch["gluedPrefix"] = match prefix {
                        Some(prefix) => json!(prefix),
                        None => json!(null),
                    };
                }
                let notice = if probe {
                    "Connected"
                } else if enabled == Some(false) {
                    "Disabled"
                } else {
                    "Enabled"
                };
                (provider_id, expected_version, patch, probe, notice)
            }
            ProviderAction::Disconnect {
                provider_id,
                expected_version,
            } => (
                provider_id,
                expected_version,
                json!({"credential":{"action":"clear"},"enabled":false}),
                false,
                "Disconnected",
            ),
            ProviderAction::Create { .. } => unreachable!("handled above"),
        };
        let result: crate::Result<String> = async {
            let mut listing_unsupported = false;
            if probe && let Err(error) = self.client.rpc("provider.probe", json!({"providerId":provider_id,"connection":patch})).await {
                if client::app_error(&error) != Some("provider_unsupported") {
                    return Err(error);
                }
                listing_unsupported = true;
            }
            let updated: ManagementUpdateSummary = self.client.typed("provider.update", json!({"providerId":provider_id,"expectedVersion":expected_version,"patch":patch,"reply":"summary"})).await?;
            let mut message = format!("{notice} {}", updated.info.display_name);
            match updated.models_listed {
                Some(ModelsListed::Listed) => message.push_str("; listed its models"),
                Some(ModelsListed::Unsupported) => listing_unsupported = true,
                Some(ModelsListed::Bundled | ModelsListed::Disabled) | None => {}
            }
            if listing_unsupported {
                message.push_str("; saved without testing the key because model listing is unsupported");
            }
            Ok(message)
        }.await;
        result.map_err(|error| error.to_string())
    }

    pub(super) async fn send_models(
        &mut self,
        query: String,
        after: Option<dim_agent_types::ModelId>,
        batches: usize,
    ) {
        let result = async {
            let mut pages = Vec::new();
            let mut cursor = after.clone();
            for _ in 0..batches {
                let page = self.models(query.clone(), cursor).await?;
                cursor = page.next.clone();
                pages.push(page);
                if cursor.is_none() {
                    break;
                }
            }
            Ok::<_, crate::Error>(pages)
        }
        .await
        .map_err(|error| error.to_string());
        self.send(Update::Models {
            query,
            after,
            result,
        });
    }

    pub(super) async fn models(
        &mut self,
        query: String,
        after: Option<dim_agent_types::ModelId>,
    ) -> crate::Result<ModelList> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Row {
            provider_id: String,
            provider_name: String,
            model: crate::wire::CatalogModel,
            version: u32,
            disabled: bool,
            preferences: serde_json::Value,
        }
        #[derive(Deserialize)]
        struct Page {
            models: Vec<Row>,
            next: Option<dim_agent_types::ModelId>,
            empty: Vec<EmptyProvider>,
        }
        let page: Page = self
            .client
            .typed(
                "provider.models.query",
                json!({"query":query,"after":after}),
            )
            .await?;
        let mut empty = page.empty;
        let mut limits = std::collections::BTreeMap::<String, NeedsLimitsProvider>::new();
        let mut unavailable = std::collections::BTreeMap::<String, (String, usize, usize)>::new();
        let models = page
            .models
            .into_iter()
            .filter_map(|row| {
                if row.disabled || row.model.unavailable_reason.is_some() {
                    if crate::limits_undeclared(
                        &row.model.missing_limits,
                        row.model.unavailable_reason.as_deref(),
                        row.disabled,
                    ) {
                        let candidates =
                            match model_outcome(row.model.metadata.as_ref(), &row.provider_id) {
                                ModelOutcome::Ambiguous { candidates } => candidates,
                                _ => Vec::new(),
                            };
                        let provider =
                            limits
                                .entry(row.provider_id.clone())
                                .or_insert(NeedsLimitsProvider {
                                    provider_id: row.provider_id,
                                    provider_name: row.provider_name,
                                    count: 0,
                                    candidates: Vec::new(),
                                });
                        provider.count += 1;
                        for candidate in candidates {
                            if !provider.candidates.contains(&candidate) {
                                provider.candidates.push(candidate);
                            }
                        }
                    } else {
                        let counts = unavailable.entry(row.provider_id.clone()).or_insert((
                            row.provider_name.clone(),
                            0,
                            0,
                        ));
                        if row.model.unavailable_reason.is_some() {
                            counts.1 += 1;
                        } else {
                            counts.2 += 1;
                        }
                    }
                    return None;
                }
                let model = row.model;
                let (efforts, default_effort) = effort_choices(
                    &model.capabilities,
                    model.metadata.as_ref().and_then(|m| m.reasoning.as_ref()),
                );
                let saved_effort = row
                    .preferences
                    .get("reasoningEffort")
                    .and_then(Value::as_str)
                    .filter(|effort| efforts.iter().any(|option| option == *effort))
                    .map(str::to_owned);
                let outcome = model_outcome(model.metadata.as_ref(), &row.provider_id);
                Some(ModelItem {
                    provider_id: row.provider_id,
                    provider_name: row.provider_name,
                    provider_version: row.version,
                    model_id: model.id,
                    display_name: model.name,
                    zdr: model.zdr,
                    efforts,
                    default_effort,
                    saved_effort,
                    outcome,
                })
            })
            .collect();
        for (provider_id, (provider_name, unavailable, disabled)) in unavailable {
            if unavailable + disabled == 0 {
                continue;
            }
            let reason = match (unavailable, disabled) {
                (0, count) => EmptyReason::Disabled { count },
                (count, 0) => EmptyReason::Unavailable { count },
                _ => EmptyReason::Mixed {
                    unavailable,
                    disabled,
                },
            };
            empty.push(EmptyProvider {
                provider_id,
                provider_name,
                reason,
            });
        }
        Ok(ModelList {
            query,
            models,
            next: page.next,
            manage: self.client.supports(&["provider.management"]),
            current: self
                .model
                .as_ref()
                .map(|m| (m.provider_id.clone(), m.model_id.clone())),
            empty,
            limits: limits.into_values().collect(),
        })
    }

    pub(super) async fn write_prompt(
        &mut self,
        field: PromptField,
        value: Option<&str>,
        revision: &str,
    ) -> Result<PromptSetting, String> {
        if !self.client.supports(&["settings.read", "settings.update"]) {
            return Err("This daemon does not provide prompt overrides".into());
        }
        let snapshot: PromptSetting = self
            .client
            .typed(
                "settings.read",
                json!({"source": "prompts", "scope": "user"}),
            )
            .await
            .map_err(|error| error.to_string())?;
        let mut document = snapshot.document.as_object().cloned().unwrap_or_default();
        match value {
            Some(text) => {
                document.insert(
                    field.key().into(),
                    serde_json::Value::String(text.to_owned()),
                );
            }
            None => {
                document.remove(field.key());
            }
        }
        self.client
            .typed(
                "settings.update",
                json!({
                    "source": "prompts",
                    "scope": "user",
                    "expectedRevision": revision,
                    "document": document,
                }),
            )
            .await
            .map_err(|error| error.to_string())
    }

    pub(super) async fn read_model_policy(&mut self, saved: bool) {
        #[derive(Deserialize)]
        struct Read {
            revision: String,
            policy: SubagentModelPolicy,
        }
        if !self.client.supports(&MODEL_POLICY_METHODS) {
            return;
        }
        let update = match self
            .client
            .typed::<Read>("collaboration.model_policy", json!({}))
            .await
        {
            Ok(read) => ModelPolicyUpdate::Read {
                revision: read.revision,
                policy: read.policy,
                saved,
            },
            Err(error) => ModelPolicyUpdate::Failed(error.to_string()),
        };
        self.send(Update::ModelPolicy(update));
    }

    pub(super) async fn save_reasoning_effort(
        &mut self,
        provider_id: &str,
        model_id: &str,
        effort: &str,
    ) -> crate::Result<()> {
        if !self.client.offers("provider.management") {
            return Ok(());
        }
        let snapshot: ProviderManagement = self
            .client
            .typed(
                "provider.management",
                json!({"providerId": provider_id, "modelId": model_id}),
            )
            .await?;
        let provider = snapshot
            .providers
            .into_iter()
            .next()
            .ok_or("Provider management entry is missing")?;
        let saved = provider
            .preferences
            .get(model_id)
            .and_then(|value| value.get("reasoningEffort"))
            .and_then(|value| value.as_str());
        if saved == Some(effort) {
            return Ok(());
        }
        let version = provider
            .info
            .version
            .ok_or("Provider catalog must be refreshed before editing preferences")?;
        self.client
            .rpc(
                "provider.preferences.update",
                json!({
                    "providerId": provider_id,
                    "modelId": model_id,
                    "expectedVersion": version,
                    "patch": {"reasoningEffort": {"action": "set", "value": effort}}
                }),
            )
            .await?;
        Ok(())
    }

    pub(super) async fn configure_home(&mut self, text: &str) {
        let command = text.split_whitespace().next().unwrap_or_default();
        let bare_effort = matches!(text, "/effort" | "/reasoning");
        if command == "/agent" {
            match configure::run(&mut self.client, "", ROOT_BRANCH_ID, None, text).await {
                Ok(report) => self.report(report.lines.join("\n"), false),
                Err(error) => self.report(error.to_string(), true),
            }
            return;
        }
        let shown = self.model.clone().or_else(|| self.preview.clone());
        let Some(shown) = shown else {
            if bare_effort {
                self.send(Update::EffortChoices(Err(configure::NO_MODEL.into())));
            } else {
                self.report(configure::NO_MODEL.to_owned(), true);
            }
            return;
        };
        let result = configure::preference(&mut self.client, &shown, text).await;
        if bare_effort {
            self.send(Update::EffortChoices(
                result
                    .map(|preference| match preference {
                        configure::Preference::List {
                            effort: Some(effort),
                            ..
                        } => effort,
                        configure::Preference::List { effort: None, .. }
                        | configure::Preference::Apply { .. } => {
                            unreachable!("bare /effort lists choices")
                        }
                    })
                    .map_err(|error| error.to_string()),
            ));
            return;
        }
        let preferences = match result {
            Ok(configure::Preference::List { line, .. }) => return self.report(line, false),
            Ok(configure::Preference::Apply { preferences, value }) => {
                if self.model_session.is_some()
                    && self.client.offers("session.create.modelFromSession")
                {
                    self.report(
                        "The next Session inherits its model; run the command there.".into(),
                        true,
                    );
                    return;
                }
                self.report(
                    format!(
                        "{} for the first Session: {value}",
                        if command == "/fast" {
                            "Service tier"
                        } else {
                            "Reasoning effort"
                        }
                    ),
                    false,
                );
                preferences
            }
            Err(error) => return self.report(error.to_string(), true),
        };
        let held = self
            .pending
            .as_ref()
            .filter(|(pending, _)| {
                pending.provider_id == shown.provider_id && pending.model_id == shown.model_id
            })
            .map(|(_, held)| held);
        let saved = shown.model_preferences.as_ref();
        let preferences = ModelPreferences {
            reasoning_effort: preferences.reasoning_effort.or_else(|| {
                held.and_then(|held| held.reasoning_effort.clone())
                    .or_else(|| saved.and_then(|saved| saved.reasoning_effort.clone()))
            }),
            service_tier: preferences.service_tier.or_else(|| {
                held.and_then(|held| held.service_tier.clone())
                    .or_else(|| saved.and_then(|saved| saved.service_tier.clone()))
            }),
        };
        self.pending = Some((
            ModelId {
                provider_id: shown.provider_id.clone(),
                model_id: shown.model_id.clone(),
            },
            preferences.clone(),
        ));
        let configuration = Configuration {
            model_preferences: Some(preferences),
            auto_compact_window: None,
            auto_compact_window_explicit: false,
            ..shown
        };
        self.preview = Some(configuration.clone());
        if self.model.is_some() {
            self.model = Some(configuration.clone());
        }
        self.send(Update::Ready(configuration));
    }

    pub(super) async fn select_model(
        &mut self,
        provider_id: String,
        model_id: String,
        reasoning_effort: Option<String>,
        label: String,
    ) -> crate::Result<()> {
        #[derive(Deserialize)]
        struct Updated {
            model: ModelId,
        }
        if let Some(effort) = &reasoning_effort {
            self.save_reasoning_effort(&provider_id, &model_id, effort)
                .await?;
        }
        let model = if self.session_id.is_empty() {
            self.model_session = None;
            self.pending = None;
            let model = ModelId {
                provider_id,
                model_id,
            };
            let features = self.model_features(&model).await;
            let configuration = Configuration {
                catalog_provider_id: None,
                provider_id: model.provider_id.clone(),
                model_id: model.model_id.clone(),
                capability_snapshot: None,
                model_preferences: None,
                auto_compact_window: None,
                auto_compact_window_explicit: false,
            };
            self.model = Some(configuration.clone());
            self.preview = Some(configuration.clone());
            self.send(Update::Ready(configuration));
            self.send(features);
            model
        } else {
            let target = (provider_id.clone(), model_id.clone());
            let params = json!({"sessionId":self.session_id,"branchId":self.focus,"providerId":provider_id,"modelId":model_id});
            let updated: Updated = match self.client.typed("session.model.update", params).await {
                Ok(updated) => updated,
                Err(error) => {
                    return Err(crate::model_adoption_error(
                        &mut self.client,
                        Some((target.0.as_str(), target.1.as_str())),
                        error,
                    )
                    .await);
                }
            };
            let features = self.model_features(&updated.model).await;
            let model_preferences = self
                .model
                .as_ref()
                .filter(|shown| {
                    shown.provider_id == updated.model.provider_id
                        && shown.model_id == updated.model.model_id
                })
                .and_then(|shown| shown.model_preferences.clone());
            let inherited = self.model.as_ref().map(|shown| {
                (
                    shown.auto_compact_window,
                    shown.auto_compact_window_explicit,
                )
            });
            let configuration = Configuration {
                catalog_provider_id: None,
                provider_id: updated.model.provider_id.clone(),
                model_id: updated.model.model_id.clone(),
                capability_snapshot: self
                    .model
                    .as_ref()
                    .filter(|shown| {
                        shown.provider_id == updated.model.provider_id
                            && shown.model_id == updated.model.model_id
                    })
                    .and_then(|shown| shown.capability_snapshot.clone()),
                model_preferences,
                auto_compact_window: inherited.and_then(|(window, _)| window),
                auto_compact_window_explicit: inherited.is_some_and(|(_, explicit)| explicit),
            };
            self.model = Some(configuration.clone());
            self.send(Update::Ready(configuration));
            self.send(features);
            self.context_stale = true;
            updated.model
        };
        if let Err(error) = self.make_default(&model, &label).await {
            self.send(Update::Notice(format!(
                "The model was not saved as the default: {error}"
            )));
        }
        Ok(())
    }

    pub(super) async fn make_default(&mut self, model: &ModelId, label: &str) -> crate::Result<()> {
        let workspace = self.options.workspace().as_str().to_owned();
        let folder_request = self
            .client
            .send("provider.selection", json!({"cwd": workspace}))
            .await?;
        let global_request = self.client.send("provider.selection", json!({})).await?;
        let folder = self.client.response(folder_request).await;
        let global = self.client.response(global_request).await;
        let folder = selection_version(folder?)?;
        let global = selection_version(global?)?;
        let (scope, expected) = match folder {
            Some(version) => (Some(workspace), Some(version)),
            None => (None, global),
        };
        let mut params = json!({"providerId": model.provider_id, "modelId": model.model_id});
        if let Some(cwd) = &scope {
            params["cwd"] = json!(cwd);
        }
        if let Some(expected) = expected {
            params["expectedVersion"] = json!(expected);
        }
        self.client.rpc("provider.select", params).await?;
        self.send(Update::ModelDefault {
            folder: scope,
            model: label.to_owned(),
        });
        Ok(())
    }

    pub(super) async fn read_account(&mut self, provider_id: String) {
        self.account_read = None;
        match self.client.send("account.providers", json!({})).await {
            Ok(id) => self.account_read = Some((id, AccountRead::Providers(provider_id))),
            Err(error) => self.send(Update::Login(Err(error.to_string()))),
        }
    }

    pub(super) async fn account_reply(
        &mut self,
        read: AccountRead,
        result: Result<Value, client::RpcError>,
    ) {
        let account = match read {
            AccountRead::Providers(provider_id) => {
                let request = async {
                    #[derive(Deserialize)]
                    #[serde(rename_all = "camelCase")]
                    struct Provider {
                        provider_id: String,
                    }
                    let value = result.map_err(|error| {
                        if app_error(&error) == Some("unknown_method") {
                            PLUGIN_MISSING.to_owned()
                        } else {
                            error.to_string()
                        }
                    })?;
                    let providers: Vec<Provider> = serde_json::from_value(value)
                        .map_err(|_| "Invalid account.providers response".to_owned())?;
                    if !providers
                        .iter()
                        .any(|entry| entry.provider_id == provider_id)
                    {
                        return Err(PLUGIN_MISSING.to_owned());
                    }
                    let id = self
                        .client
                        .send(
                            "account.status",
                            crate::commands::login::target(ACCOUNT_NAMESPACE, &provider_id),
                        )
                        .await
                        .map_err(|error| error.to_string())?;
                    Ok(id)
                }
                .await;
                match request {
                    Ok(id) => self.account_read = Some((id, AccountRead::Status(provider_id))),
                    Err(message) => self.send(Update::Login(Err(message))),
                }
                return;
            }
            AccountRead::Status(provider_id) => {
                result.map_err(|error| error.to_string()).and_then(|value| {
                    let snapshot = serde_json::from_value(value)
                        .map_err(|_| "Invalid account.status response".to_owned())?;
                    Ok(self.adopt_account(&provider_id, snapshot))
                })
            }
        };
        self.send(Update::Login(account));
    }

    pub(super) fn adopt_account(
        &mut self,
        provider_id: &str,
        snapshot: AccountStatus,
    ) -> Option<Account> {
        if provider_id == DIM_OAUTH_ID
            && (snapshot.account.is_none()
                || self
                    .expired_account
                    .as_ref()
                    .is_some_and(|expired| *expired != snapshot.generation))
        {
            self.clear_account_expiration();
        }
        snapshot.account.map(|account| Account {
            issuer: account.issuer,
            subject: crate::sanitize::safe(&account.subject),
            email: account.email.as_deref().map(crate::sanitize::safe),
            name: account.name.as_deref().map(crate::sanitize::safe),
        })
    }

    pub(super) async fn account_status(
        &mut self,
        provider_id: &str,
    ) -> crate::Result<AccountStatus> {
        self.client
            .typed(
                "account.status",
                crate::commands::login::target(ACCOUNT_NAMESPACE, provider_id),
            )
            .await
    }

    pub(super) fn clear_account_expiration(&mut self) {
        self.account_expiration_request = None;
        if self.expired_account.take().is_some() {
            self.send(Update::DimSubscriptionExpired(None));
        }
    }

    pub(super) async fn chatgpt_profiles(&mut self) {
        let profiles = self
            .client
            .typed("account.chatgpt.profiles", json!({}))
            .await
            .map_err(|error| error.to_string());
        self.send(Update::ChatGptProfiles(profiles));
    }

    pub(super) fn login_event(&self, tag: u64, event: OauthEvent) {
        self.send(Update::Oauth {
            attempt: tag,
            event,
        });
    }

    pub(super) async fn login_start(&mut self, start: OauthStart) {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Browser {
            attempt_id: String,
            authorization_url: String,
            expires_at: u64,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum BrowserStep {
            Browser(Browser),
            Migrated { migrated: bool },
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Device {
            attempt_id: String,
            verification_uri: String,
            verification_uri_complete: Option<String>,
            user_code: String,
        }
        self.login_cancel().await;
        let method = if start.device {
            crate::commands::login::device_begin(&start.namespace)
        } else {
            crate::commands::login::browser_begin(&start.namespace)
        };
        if !self.client.supports(&[&method]) {
            self.login_event(
                start.attempt,
                OauthEvent::Done(Err(Some(format!("This daemon does not offer {method}")))),
            );
            return;
        }
        let managed = start.namespace == ACCOUNT_NAMESPACE;
        let mut params = crate::commands::login::target(&start.namespace, &start.provider_id);
        if managed {
            params["directory"] = json!(crate::commands::login::account_directory());
            if let Some(email) = &start.email {
                params["email"] = json!(email);
            }
        }
        let mut listener = None;
        let attempt_id = if start.device {
            match self.client.typed::<Device>(&method, params).await {
                Ok(device) => {
                    self.login_event(
                        start.attempt,
                        OauthEvent::Device {
                            verification_uri: crate::sanitize::safe(&device.verification_uri),
                            verification_uri_complete: device
                                .verification_uri_complete
                                .map(|uri| crate::sanitize::safe(&uri)),
                            user_code: crate::sanitize::safe(&device.user_code),
                        },
                    );
                    Ok(device.attempt_id)
                }
                Err(error) => Err(error),
            }
        } else {
            let chatgpt = start.namespace == crate::commands::login::CHATGPT_NAMESPACE;
            let local = std::env::var_os("SSH_CONNECTION").is_none()
                && std::env::var_os("SSH_TTY").is_none();
            let loopback = chatgpt || start.namespace == crate::commands::login::GOOGLE_NAMESPACE;
            let capture = if loopback && local {
                crate::client::mcp::Capture::bind_ipv4("/auth/callback")
                    .await
                    .ok()
            } else {
                None
            };
            if loopback {
                let Some(capture) = &capture else {
                    self.login_event(
                        start.attempt,
                        OauthEvent::Done(Err(Some(
                            "Sign in from a terminal on this computer.".into(),
                        ))),
                    );
                    return;
                };
                params["redirectUri"] = json!(capture.redirect_uri());
                if start.migrate_legacy {
                    params["migrateLegacy"] = json!(true);
                }
                if let Some(profile) = &start.profile_id {
                    params["profileId"] = json!(profile);
                }
            } else if managed {
                params["redirectUri"] = json!(self.options.redirect_uri);
            }
            match self.client.typed::<BrowserStep>(&method, params).await {
                Ok(BrowserStep::Migrated { migrated: true }) if start.migrate_legacy => {
                    self.login_event(start.attempt, OauthEvent::Exchanging);
                    let providers = self.providers().await;
                    self.send(Update::Providers(providers));
                    self.refresh_account_models(&start.provider_id, start.attempt, true)
                        .await;
                    return;
                }
                Ok(BrowserStep::Migrated { .. }) => {
                    self.login_event(
                        start.attempt,
                        OauthEvent::Done(Err(Some("Unexpected ChatGPT switch reply".into()))),
                    );
                    return;
                }
                Ok(BrowserStep::Browser(browser)) => {
                    let capture = if local && managed {
                        mcp::Capture::bind(&self.options.redirect_uri).await
                    } else {
                        capture
                    };
                    listener = capture.map(|capture| {
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |elapsed| elapsed.as_millis() as u64);
                        let deadline = tokio::time::Instant::now()
                            + Duration::from_millis(browser.expires_at.saturating_sub(now));
                        let callbacks = self.login_callbacks.0.clone();
                        let attempt_id = browser.attempt_id.clone();
                        tokio::spawn(async move {
                            let callback = tokio::select! {
                                callback = capture.receive() => callback,
                                _ = tokio::time::sleep_until(deadline) => Err("Sign-in expired".into()),
                            };
                            let _ = callbacks.send(McpCallback {
                                attempt_id,
                                callback,
                            });
                        })
                    });
                    let opened =
                        local && crate::commands::browser::open(&browser.authorization_url);
                    self.login_event(
                        start.attempt,
                        OauthEvent::Url {
                            url: crate::sanitize::safe(&browser.authorization_url),
                            opened,
                        },
                    );
                    Ok(browser.attempt_id)
                }
                Err(error) => Err(error),
            }
        };
        match attempt_id {
            Ok(attempt_id) => {
                self.login = Some(Login {
                    tag: start.attempt,
                    migrate_legacy: start.migrate_legacy,
                    provider_id: start.provider_id,
                    namespace: start.namespace,
                    attempt_id,
                    poll_at: start
                        .device
                        .then(|| tokio::time::Instant::now() + LOGIN_POLL),
                    listener,
                });
            }
            Err(error) => self.login_event(
                start.attempt,
                OauthEvent::Done(Err(Some(error.to_string()))),
            ),
        }
    }

    pub(super) async fn login_cancel(&mut self) {
        if let Some(login) = self.login.take() {
            let _ = self
                .client
                .rpc(
                    &format!("{}.login.cancel", login.namespace),
                    crate::commands::login::attempt(
                        &login.namespace,
                        &login.provider_id,
                        &login.attempt_id,
                    ),
                )
                .await;
        }
    }

    pub(super) async fn login_callback(&mut self, callback: McpCallback) {
        let Some(login) = self.login.as_mut() else {
            return;
        };
        if login.attempt_id != callback.attempt_id {
            return;
        }
        match callback.callback {
            Ok((url, stream)) => self.login_complete(url, Some(stream)).await,
            Err(_) => login.listener = None,
        }
    }

    pub(super) async fn login_complete(
        &mut self,
        callback: String,
        browser: Option<tokio::net::TcpStream>,
    ) {
        let Some(login) = self.login.take() else {
            return;
        };
        self.login_event(login.tag, OauthEvent::Exchanging);
        let mut params = crate::commands::login::attempt(
            &login.namespace,
            &login.provider_id,
            &login.attempt_id,
        );
        params["callbackUrl"] = json!(callback);
        let result = self
            .client
            .rpc(
                &format!("{}.login.browser.complete", login.namespace),
                params,
            )
            .await;
        if let Some(stream) = browser {
            crate::commands::browser::answer_browser(stream, result.is_ok()).await;
        }
        match result {
            Ok(_) => self.login_done(login).await,
            Err(error) => {
                self.login_event(login.tag, OauthEvent::Done(Err(Some(error.to_string()))))
            }
        }
    }

    pub(super) async fn poll_login(&mut self) {
        #[derive(Deserialize)]
        #[serde(tag = "status", rename_all = "lowercase")]
        enum State {
            Pending,
            Completed,
            Failed { error: String },
            Cancelled,
            Expired,
        }
        let Some(login) = self.login.take() else {
            return;
        };
        let status = self
            .client
            .typed::<State>(
                &format!("{}.login.status", login.namespace),
                crate::commands::login::attempt(
                    &login.namespace,
                    &login.provider_id,
                    &login.attempt_id,
                ),
            )
            .await;
        let failed = |error: String| OauthEvent::Done(Err(Some(error)));
        match status {
            Ok(State::Pending) => {
                let mut login = login;
                login.poll_at = Some(tokio::time::Instant::now() + LOGIN_POLL);
                self.login = Some(login);
            }
            Ok(State::Completed) => self.login_done(login).await,
            Ok(State::Failed { error }) => self.login_event(
                login.tag,
                failed(format!("Login failed: {}", crate::sanitize::safe(&error))),
            ),
            Ok(State::Cancelled) => self.login_event(login.tag, OauthEvent::Done(Err(None))),
            Ok(State::Expired) => {
                self.login_event(login.tag, failed("Login expired; start login again".into()))
            }
            Err(error) => self.login_event(login.tag, failed(error.to_string())),
        }
    }

    pub(super) async fn login_done(&mut self, login: Login) {
        if login.provider_id == DIM_OAUTH_ID && login.namespace == ACCOUNT_NAMESPACE {
            self.clear_account_expiration();
        }
        if login.migrate_legacy {
            let providers = self.providers().await;
            self.send(Update::Providers(providers));
        }
        if matches!(
            login.namespace.as_str(),
            ACCOUNT_NAMESPACE
                | crate::commands::login::CHATGPT_NAMESPACE
                | crate::commands::login::GOOGLE_NAMESPACE
        ) {
            if login.poll_at.is_some() {
                self.login_event(login.tag, OauthEvent::Exchanging);
            }
            self.refresh_account_models(&login.provider_id, login.tag, true)
                .await;
        } else {
            self.login_event(login.tag, OauthEvent::Done(Ok(())));
        }
    }

    pub(super) async fn refresh_account_models(
        &mut self,
        provider_id: &str,
        attempt: u64,
        after_login: bool,
    ) {
        let result = crate::commands::login::refresh_models(&mut self.client, provider_id).await;
        self.login_event(
            attempt,
            OauthEvent::ModelsRefreshed {
                after_login,
                result,
            },
        );
    }
}
