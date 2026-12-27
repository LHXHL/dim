use super::*;
use crate::provider::model_catalog::FieldUpdate;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum UpdateReplyKind {
    #[default]
    Full,
    Summary,
}

#[derive(Serialize)]
#[serde(untagged)]
pub enum UpdateReply {
    Full(Box<ManagementProvider>),
    Summary(Box<ManagementUpdateSummary>),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagementUpdateSummary {
    #[serde(flatten)]
    pub info: ManagementInfo,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub models_listed: Option<ModelsListed>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConnectionInput {
    pub driver_kind: String,
    pub auth: StaticAuth,
    pub base_url: String,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub network: Option<ModelNetwork>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub headers: Option<HashMap<String, String>>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub credential: Option<CredentialUpdate>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateProvider {
    pub provider_id: String,
    pub display_name: String,
    pub connection: ConnectionInput,
    pub models: Vec<ModelEntry>,
    pub enabled: bool,
    #[serde(default)]
    pub glued_prefix: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum ProbeProvider {
    New {
        #[serde(rename = "providerId")]
        provider_id: String,
        connection: ConnectionInput,
    },
    Existing {
        #[serde(rename = "providerId")]
        provider_id: String,
        connection: ProviderPatch,
    },
}

#[derive(Debug, Serialize)]
pub struct ProbeResult {
    pub models: Vec<ModelEntry>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProviderPatch {
    #[serde(default, deserialize_with = "optional_non_null")]
    pub display_name: Option<String>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub base_url: Option<String>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub enabled: Option<bool>,
    #[serde(default, deserialize_with = "credential_change")]
    pub credential: Option<CredentialUpdate>,
    #[serde(default, deserialize_with = "header_updates")]
    pub headers: Option<Vec<HeaderUpdate>>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub network: Option<NetworkPatch>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub glued_prefix: Option<Option<String>>,
}

fn stated_prefix(glued_prefix: Option<String>) -> Option<String> {
    glued_prefix
        .map(|prefix| prefix.trim().to_owned())
        .filter(|prefix| !prefix.is_empty())
}

#[derive(Clone, Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
pub enum HeaderUpdate {
    Set { name: String, value: String },
    Remove { name: String },
}

fn header_updates<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<HeaderUpdate>>, D::Error> {
    let updates = Vec::<HeaderUpdate>::deserialize(deserializer)?;
    let mut names = HashSet::new();
    for update in &updates {
        let name = match update {
            HeaderUpdate::Set { name, .. } | HeaderUpdate::Remove { name } => name,
        };
        let name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| serde::de::Error::custom("Invalid HTTP header name"))?;
        if !names.insert(name) {
            return Err(serde::de::Error::custom(
                "Duplicate or conflicting header operations",
            ));
        }
        if let HeaderUpdate::Set { value, .. } = update {
            reqwest::header::HeaderValue::from_str(value)
                .map_err(|_| serde::de::Error::custom("Invalid HTTP header value"))?;
        }
    }
    Ok(Some(updates))
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NetworkPatch {
    #[serde(default, deserialize_with = "optional_non_null")]
    pub proxy: Option<FieldUpdate<String>>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub timeout_ms: Option<FieldUpdate<std::num::NonZeroU64>>,
}

fn credential_change<'de, D>(deserializer: D) -> Result<Option<CredentialUpdate>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(optional_non_null(deserializer)?.filter(|update| !matches!(update, CredentialUpdate::Keep)))
}

fn credential_update(
    previous: Option<StaticCredential>,
    update: Option<CredentialUpdate>,
) -> Result<Option<StaticCredential>, ProviderError> {
    Ok(match update {
        None | Some(CredentialUpdate::Keep) => previous,
        Some(CredentialUpdate::Clear) => None,
        Some(CredentialUpdate::Set { value }) => {
            if value.is_empty() {
                return Err(ProviderError::InvalidConfig(
                    "Credential must not be empty".into(),
                ));
            }
            Some(StaticCredential::Inline(ProviderSecret::Token(value)))
        }
        Some(CredentialUpdate::SetAws { value }) => {
            Some(StaticCredential::Inline(ProviderSecret::Aws(value)))
        }
        Some(CredentialUpdate::SetRef { reference }) => {
            Some(StaticCredential::Reference { reference })
        }
    })
}

impl ConnectionInput {
    pub(super) fn record(
        self,
        display_name: String,
        models: Vec<ModelEntry>,
        enabled: bool,
        glued_prefix: Option<String>,
    ) -> Result<StaticProviderRecord, ProviderError> {
        if !drivers::custom_drivers().any(|driver| driver == self.driver_kind) {
            return Err(ProviderError::Unsupported(
                "Driver cannot create a custom Provider".into(),
            ));
        }
        let credential = credential_update(None, self.credential)?;
        if enabled && self.auth != StaticAuth::Anonymous && credential.is_none() {
            return Err(ProviderError::AuthRequired);
        }
        Ok(StaticProviderRecord {
            kind: StaticRecordKind::Custom,
            display_name,
            driver_kind: self.driver_kind,
            auth: self.auth,
            credential_authority: CredentialAuthority::Static,
            base_url: self.base_url,
            network: self.network.unwrap_or_default(),
            headers: self.headers.unwrap_or_default(),
            credential,
            models,
            remote_models: false,
            endpoint_types: BTreeMap::new(),
            routes: HashMap::new(),
            bedrock_region: None,
            model_config_overrides: Vec::new(),
            user_models: Vec::new(),
            model_preferences: BTreeMap::new(),
            endpoint_overrides: BTreeMap::new(),
            disabled_model_ids: Vec::new(),
            enabled,
            glued_prefix: stated_prefix(glued_prefix),
            model_aliases: BTreeMap::new(),
            definition_fingerprint: None,
            version: 1,
        })
    }
}

impl ProviderPatch {
    fn is_empty(&self) -> bool {
        self.display_name.is_none()
            && self.base_url.is_none()
            && self.enabled.is_none()
            && self.credential.is_none()
            && self.headers.as_ref().is_none_or(Vec::is_empty)
            && self
                .network
                .as_ref()
                .is_none_or(|network| network.proxy.is_none() && network.timeout_ms.is_none())
            && self.glued_prefix.is_none()
    }

    fn changes_endpoint(&self) -> bool {
        self.base_url.is_some()
            || self.credential.is_some()
            || self
                .headers
                .as_ref()
                .is_some_and(|headers| !headers.is_empty())
    }

    pub(super) fn apply(self, record: &mut StaticProviderRecord) -> Result<(), ProviderError> {
        if let Some(name) = self.display_name {
            if record.kind != StaticRecordKind::Custom {
                return Err(ProviderError::Unsupported(
                    "Builtin Provider name is read-only".into(),
                ));
            }
            record.display_name = name;
        }
        if record.credential_authority != CredentialAuthority::Static
            && (self.base_url.is_some() || self.headers.is_some() || self.credential.is_some())
        {
            return Err(ProviderError::Unsupported(
                "Account connection belongs to its credential owner".into(),
            ));
        }
        if let Some(base_url) = self.base_url {
            record.base_url = base_url;
        }
        if let Some(enabled) = self.enabled {
            record.enabled = enabled;
        }
        record.credential = credential_update(record.credential.take(), self.credential)?;
        if let Some(updates) = self.headers {
            for update in updates {
                let name = match &update {
                    HeaderUpdate::Set { name, .. } | HeaderUpdate::Remove { name } => name,
                };
                record
                    .headers
                    .retain(|stored, _| !stored.eq_ignore_ascii_case(name));
                if let HeaderUpdate::Set { name, value } = update {
                    record.headers.insert(name, value);
                }
            }
        }
        if let Some(glued_prefix) = self.glued_prefix {
            record.glued_prefix = stated_prefix(glued_prefix);
        }
        if let Some(network) = self.network {
            if let Some(proxy) = network.proxy {
                record.network.proxy = match proxy {
                    FieldUpdate::Set { value } => Some(value),
                    FieldUpdate::Clear => None,
                };
            }
            if let Some(timeout) = network.timeout_ms {
                record.network.timeout_ms = match timeout {
                    FieldUpdate::Set { value } => Some(value.get()),
                    FieldUpdate::Clear => None,
                };
            }
        }
        Ok(())
    }
}

fn reject_reserved_secret_ref(update: Option<&CredentialUpdate>) -> Result<(), ProviderError> {
    if let Some(CredentialUpdate::SetRef { reference }) = update
        && is_managed_secret_ref(reference)
    {
        return Err(ProviderError::InvalidConfig(
            "Secret references starting with 'managed:' are reserved".into(),
        ));
    }
    Ok(())
}

impl ProviderService {
    pub async fn probe(
        self: &Arc<Self>,
        input: ProbeProvider,
        cancel: &CancellationToken,
    ) -> Result<ProbeResult, ProviderError> {
        match &input {
            ProbeProvider::New { connection, .. } => {
                reject_reserved_secret_ref(connection.credential.as_ref())?;
            }
            ProbeProvider::Existing { connection, .. } => {
                reject_reserved_secret_ref(connection.credential.as_ref())?;
            }
        }
        let owner = self.clone();
        self.owned(cancel, move |cancel| {
            Box::pin(async move {
                let (id, mut record) = match input {
                    ProbeProvider::New {
                        provider_id,
                        connection,
                    } => {
                        if !uuid::Uuid::parse_str(&provider_id)
                            .is_ok_and(|id| id.to_string() == provider_id)
                        {
                            return Err(ProviderError::InvalidConfig(
                                "New Provider ID must be a canonical lowercase UUID".into(),
                            ));
                        }
                        (
                            provider_id,
                            connection.record(
                                "Unsaved Provider".into(),
                                Vec::new(),
                                false,
                                None,
                            )?,
                        )
                    }
                    ProbeProvider::Existing {
                        provider_id,
                        connection,
                    } => {
                        if owner.oauth.contains(&provider_id, &cancel).await? {
                            return Err(ProviderError::Unsupported(
                                "Managed Provider connection belongs to its account owner".into(),
                            ));
                        }
                        let id = provider_id.clone();
                        let mut record = owner
                            .db
                            .run_read(move |db| read_stored_static(db, &id))
                            .await?
                            .ok_or(ProviderError::NotFound)?;
                        connection.apply(&mut record)?;
                        (provider_id, record)
                    }
                };
                validate_static_record(&id, &mut record)
                    .map_err(|error| ProviderError::InvalidConfig(error.to_string()))?;
                let mut models = owner.discover(&id, &record, &cancel).await?;
                let routes = drivers::routes(
                    &record.driver_kind,
                    &models,
                    &record.endpoint_types,
                    &record.endpoint_overrides,
                )?;
                for model in &mut models {
                    model.resolve_service_tier(routes.get(&model.model_id).copied());
                }
                Ok(ProbeResult { models })
            })
        })
        .await
    }

    pub async fn create(
        self: &Arc<Self>,
        input: CreateProvider,
        cancel: &CancellationToken,
    ) -> Result<ManagementProvider, ProviderError> {
        reject_reserved_secret_ref(input.connection.credential.as_ref())?;
        if !uuid::Uuid::parse_str(&input.provider_id)
            .is_ok_and(|id| id.to_string() == input.provider_id)
        {
            return Err(ProviderError::InvalidConfig(
                "New Provider ID must be a canonical lowercase UUID".into(),
            ));
        }
        if self.oauth.contains(&input.provider_id, cancel).await? {
            return Err(ProviderError::Conflict("Provider ID already exists".into()));
        }
        let mut models = input.models;
        for model in &mut models {
            model.normalized_override = false;
            model.restore_service_tier();
            if model.capabilities.context_window.is_some() {
                declare(model, "contextWindow");
            }
            if model.capabilities.max_output_tokens.is_some() {
                declare(model, "maxOutputTokens");
            }
        }
        let mut record = input.connection.record(
            input.display_name,
            models,
            input.enabled,
            input.glued_prefix,
        )?;
        validate_static_record(&input.provider_id, &mut record)
            .map_err(|error| ProviderError::InvalidConfig(error.to_string()))?;
        let provider_id = input.provider_id;
        let check_id = provider_id.clone();
        let db = self.db.clone();
        let exists = self
            .owned(cancel, move |_| {
                Box::pin(async move {
                    db.run_read(move |connection| {
                        Ok(connection
                            .query_row(
                                "SELECT 1 FROM providers WHERE provider_id=?1",
                                [&check_id],
                                |_| Ok(()),
                            )
                            .optional()
                            .map_err(storage)?
                            .is_some())
                    })
                    .await
                    .map_err(ProviderError::from)
                })
            })
            .await?;
        if exists {
            return Err(ProviderError::Conflict("Provider ID already exists".into()));
        }
        let mut created_secret_ref = None;
        if self.writable_secret_host().is_some()
            && let Some(StaticCredential::Inline(secret)) = &record.credential
        {
            let reference = new_managed_secret_ref();
            self.store_managed_secret(reference.clone(), secret.clone(), cancel)
                .await?;
            created_secret_ref = Some(reference.clone());
            record.credential = Some(StaticCredential::Reference { reference });
        }
        let id = provider_id.clone();
        let db = self.db.clone();
        let write_result = self
            .owned(cancel, move |_| {
                Box::pin(async move {
                    db.run(move |connection| {
                        Ok((|| -> Result<_, ProviderError> {
                            let tx = connection.transaction()?;
                            if tx
                                .query_row(
                                    "SELECT 1 FROM providers WHERE provider_id=?1",
                                    [&id],
                                    |_| Ok(()),
                                )
                                .optional()?
                                .is_some()
                            {
                                return Err(ProviderError::Conflict(
                                    "Provider ID already exists".into(),
                                ));
                            }
                            persistence::write(
                                &tx,
                                &id,
                                record.version,
                                &serde_json::to_string(&record)?,
                            )?;
                            tx.commit()?;
                            Ok(record)
                        })())
                    })
                    .await?
                })
            })
            .await;
        let record = match write_result {
            Ok(record) => record,
            Err(error) => {
                if let Some(reference) = created_secret_ref {
                    self.delete_managed_secret(reference).await;
                }
                return Err(error);
            }
        };
        self.static_management(provider_id, record, cancel).await
    }

    pub async fn update(
        self: &Arc<Self>,
        provider_id: String,
        expected_version: u32,
        patch: ProviderPatch,
        cancel: &CancellationToken,
    ) -> Result<ManagementProvider, ProviderError> {
        match self
            .update_reply(
                provider_id,
                expected_version,
                patch,
                UpdateReplyKind::Full,
                cancel,
            )
            .await?
        {
            UpdateReply::Full(provider) => Ok(*provider),
            UpdateReply::Summary(_) => unreachable!("full reply was requested"),
        }
    }

    pub async fn update_reply(
        self: &Arc<Self>,
        provider_id: String,
        expected_version: u32,
        patch: ProviderPatch,
        reply: UpdateReplyKind,
        cancel: &CancellationToken,
    ) -> Result<UpdateReply, ProviderError> {
        reject_reserved_secret_ref(patch.credential.as_ref())?;
        if self.oauth.contains(&provider_id, cancel).await? {
            return Err(ProviderError::Unsupported(
                "Managed Provider configuration belongs to its account owner".into(),
            ));
        }
        if patch.is_empty() {
            return Err(ProviderError::InvalidConfig(
                "Provider patch must not be empty".into(),
            ));
        }
        self.adopt_provider(&provider_id, cancel).await?;
        let id = provider_id.clone();
        let db = self.db.clone();
        let bundled_count = self.bundled.bundled_model_count(&provider_id);
        let changes_endpoint = patch.changes_endpoint();
        let check_empty_listing =
            bundled_count == Some(0) && patch.enabled == Some(true) && !changes_endpoint;
        let (header, empty_endpoint_listing) = self
            .owned(cancel, move |_| {
                Box::pin(async move {
                    db.run_read(move |c| {
                        let header = persistence::static_read(c, &id, persistence::Models::Header)?;
                        let empty = check_empty_listing
                            && header.as_ref().is_some_and(|record| {
                                record.version == expected_version
                                    && !record.enabled
                                    && record.remote_models
                            })
                            && !persistence::has_endpoint_models(c, &id)?;
                        Ok((header, empty))
                    })
                    .await
                    .map_err(ProviderError::from)
                })
            })
            .await?;
        let header = header.ok_or(ProviderError::NotFound)?;
        if header.version != expected_version {
            return Err(ProviderError::Conflict(
                "Provider version changed; reread before retrying".into(),
            ));
        }
        let inherited_count = if header.remote_models {
            None
        } else {
            bundled_count
        };
        let enabled = patch.enabled.unwrap_or(header.enabled);
        let listable = self.remote_model_list(&provider_id, &header);
        let load_empty_bundle = inherited_count == Some(0) && enabled && listable;
        let bundled_models = inherited_count.is_some() && !load_empty_bundle;
        let refresh = changes_endpoint
            || (!header.enabled && listable && (load_empty_bundle || empty_endpoint_listing));
        let uses_connection_update =
            refresh && !(patch.glued_prefix.is_none() && (bundled_models || !listable));
        let previous_managed_ref = match &header.credential {
            Some(StaticCredential::Reference { reference }) if is_managed_secret_ref(reference) => {
                Some(reference.clone())
            }
            _ => None,
        };
        let mut patch = patch;
        let mut created_secret_ref = None;
        if !uses_connection_update
            && self.writable_secret_host().is_some()
            && let Some(inline_secret) = match &patch.credential {
                Some(CredentialUpdate::Set { value }) => {
                    if value.is_empty() {
                        return Err(ProviderError::InvalidConfig(
                            "Credential must not be empty".into(),
                        ));
                    }
                    Some(ProviderSecret::Token(value.clone()))
                }
                Some(CredentialUpdate::SetAws { value }) => {
                    Some(ProviderSecret::Aws(value.clone()))
                }
                _ => None,
            }
        {
            if header.credential_authority != CredentialAuthority::Static {
                return Err(ProviderError::Unsupported(
                    "Account connection belongs to its credential owner".into(),
                ));
            }
            inline_secret
                .validate(&header.auth)
                .map_err(|error| ProviderError::InvalidConfig(error.to_string()))?;
            let mut preview = header.clone();
            patch.clone().apply(&mut preview)?;
            validate_static_record(&provider_id, &mut preview)
                .map_err(|error| ProviderError::InvalidConfig(error.to_string()))?;
            let reference = new_managed_secret_ref();
            self.store_managed_secret(reference.clone(), inline_secret, cancel)
                .await?;
            created_secret_ref = Some(reference.clone());
            patch.credential = Some(CredentialUpdate::SetRef { reference });
        }
        let update_result: Result<(StaticProviderRecord, Option<ModelsListed>), ProviderError> =
            if patch.glued_prefix.is_none() && (!refresh || bundled_models || !listable) {
                let listed = refresh.then_some(if !enabled {
                    ModelsListed::Disabled
                } else if bundled_models {
                    ModelsListed::Bundled
                } else {
                    ModelsListed::Unsupported
                });
                let db = self.db.clone();
                let id = provider_id.clone();
                let bundled = self.bundled.clone();
                self.owned(cancel, move |cancel| {
                    Box::pin(async move {
                        db.run(move |connection| {
                            Ok((|| -> Result<_, ProviderError> {
                                let tx = connection.transaction()?;
                                let mut record = persistence::static_read(
                                    &tx,
                                    &id,
                                    persistence::Models::Header,
                                )?
                                .ok_or(ProviderError::NotFound)?;
                                if record.version != expected_version {
                                    return Err(ProviderError::Conflict(
                                        "Provider version changed; reread before retrying".into(),
                                    ));
                                }
                                patch.apply(&mut record)?;
                                if record.enabled
                                    && record.credential_authority == CredentialAuthority::Static
                                    && record.auth != StaticAuth::Anonymous
                                    && record.credential.is_none()
                                {
                                    return Err(ProviderError::AuthRequired);
                                }
                                record.version =
                                    record.version.checked_add(1).ok_or(ProviderError::Failed)?;
                                validate_static_record(&id, &mut record)
                                    .map_err(|e| ProviderError::InvalidConfig(e.to_string()))?;
                                if cancel.is_cancelled() {
                                    return Err(ProviderError::Cancelled);
                                }
                                let first_configuration = persistence::write_header(
                                    &tx,
                                    &id,
                                    record.version,
                                    &serde_json::to_string(&record)?,
                                )?;
                                if first_configuration {
                                    persistence::admit_base(&tx, &id, &record, &bundled)?;
                                }
                                if reply == UpdateReplyKind::Full {
                                    record = read_stored_static(&tx, &id)?
                                        .ok_or(ProviderError::NotFound)?;
                                }
                                tx.commit()?;
                                Ok(record)
                            })())
                        })
                        .await?
                    })
                })
                .await
                .map(|record| (record, listed))
            } else if refresh {
                self.update_connection(
                    provider_id.clone(),
                    expected_version,
                    patch,
                    bundled_models,
                    cancel,
                )
                .await
            } else {
                self.mutate_static(
                    provider_id.clone(),
                    expected_version,
                    move |record, _| patch.apply(record),
                    cancel,
                )
                .await
                .map(|record| (record, None))
            };
        let (record, models_listed) = match update_result {
            Ok(result) => result,
            Err(error) => {
                if let Some(reference) = created_secret_ref {
                    self.delete_managed_secret(reference).await;
                }
                return Err(error);
            }
        };
        if !uses_connection_update
            && let Some(old_ref) = previous_managed_ref
            && !matches!(
                &record.credential,
                Some(StaticCredential::Reference { reference }) if reference == &old_ref
            )
        {
            self.delete_managed_secret(old_ref).await;
        }
        match reply {
            UpdateReplyKind::Full => {
                let mut provider = self.static_management(provider_id, record, cancel).await?;
                provider.models_listed = models_listed;
                Ok(UpdateReply::Full(Box::new(provider)))
            }
            UpdateReplyKind::Summary => {
                Ok(UpdateReply::Summary(Box::new(ManagementUpdateSummary {
                    info: self
                        .static_management_info(provider_id, &record, cancel)
                        .await?,
                    models_listed,
                })))
            }
        }
    }

    async fn update_connection(
        self: &Arc<Self>,
        provider_id: String,
        expected_version: u32,
        patch: ProviderPatch,
        bundled_models: bool,
        cancel: &CancellationToken,
    ) -> Result<(StaticProviderRecord, Option<ModelsListed>), ProviderError> {
        let owner = self.clone();
        self.owned(cancel, move |cancel| {
            Box::pin(async move {
                let id = provider_id.clone();
                let record = owner
                    .db
                    .run_read(move |db| read_stored_static(db, &id))
                    .await
                    .map_err(ProviderError::from)?
                    .ok_or(ProviderError::NotFound)?;
                if record.version != expected_version {
                    return Err(ProviderError::Conflict(
                        "Provider version changed; reread before retrying".into(),
                    ));
                }
                let expected = serde_json::to_value(&record).map_err(ProviderError::from)?;
                let previous_managed_ref = match &record.credential {
                    Some(StaticCredential::Reference { reference })
                        if is_managed_secret_ref(reference) =>
                    {
                        Some(reference.clone())
                    }
                    _ => None,
                };
                let mut admitted = record.clone();
                patch.apply(&mut admitted)?;
                if admitted.enabled
                    && admitted.credential_authority == CredentialAuthority::Static
                    && admitted.auth != StaticAuth::Anonymous
                    && admitted.credential.is_none()
                {
                    return Err(ProviderError::AuthRequired);
                }
                validate_static_record(&provider_id, &mut admitted)
                    .map_err(|error| ProviderError::InvalidConfig(error.to_string()))?;
                let own_models =
                    !bundled_models && owner.remote_model_list(&provider_id, &admitted);
                let (models, models_listed) = if !admitted.enabled {
                    (own_models.then(Vec::new), ModelsListed::Disabled)
                } else if bundled_models {
                    (None, ModelsListed::Bundled)
                } else if !own_models {
                    (None, ModelsListed::Unsupported)
                } else {
                    let models = owner.discover(&provider_id, &admitted, &cancel).await?;
                    (Some(models), ModelsListed::Listed)
                };
                if let Some(models) = &models {
                    reject_user_model_conflicts(&admitted, models)?;
                }
                if let Some(models) = models {
                    admitted.models = models;
                    admitted.remote_models = true;
                    admitted.model_config_overrides = normalize_static_overrides(
                        &owner.bundled,
                        &provider_id,
                        &record,
                        &admitted,
                    );
                }
                let mut created_secret_ref = None;
                if owner.writable_secret_host().is_some()
                    && let Some(StaticCredential::Inline(secret)) = &admitted.credential
                {
                    let reference = new_managed_secret_ref();
                    owner
                        .store_managed_secret(reference.clone(), secret.clone(), &cancel)
                        .await?;
                    created_secret_ref = Some(reference.clone());
                    admitted.credential = Some(StaticCredential::Reference { reference });
                }
                admitted.version = admitted
                    .version
                    .checked_add(1)
                    .ok_or_else(|| failure("Provider version overflow"))?;
                if let Err(error) = validate_static_record(&provider_id, &mut admitted)
                    .map_err(ProviderError::from)
                    .and_then(|()| owner.check(&cancel).map_err(ProviderError::from))
                {
                    if let Some(reference) = created_secret_ref {
                        owner.delete_managed_secret(reference).await;
                    }
                    return Err(error);
                }
                let commit_result = owner
                    .db
                    .run(move |db| {
                        Ok((|| -> Result<_, ProviderError> {
                            let tx = db.transaction()?;
                            let current = read_stored_static(&tx, &provider_id)?
                                .map(serde_json::to_value)
                                .transpose()?;
                            if current.as_ref() != Some(&expected) {
                                return Err(ProviderError::Conflict(
                                    "Provider version or admitted configuration changed".into(),
                                ));
                            }
                            persistence::write(
                                &tx,
                                &provider_id,
                                admitted.version,
                                &serde_json::to_string(&admitted)?,
                            )?;
                            tx.commit()?;
                            Ok((admitted, Some(models_listed)))
                        })())
                    })
                    .await;
                let (admitted, listed) = match commit_result {
                    Ok(Ok(result)) => result,
                    Ok(Err(error)) => {
                        if let Some(reference) = created_secret_ref {
                            owner.delete_managed_secret(reference).await;
                        }
                        return Err(error);
                    }
                    Err(error) => {
                        if let Some(reference) = created_secret_ref {
                            owner.delete_managed_secret(reference).await;
                        }
                        return Err(error.into());
                    }
                };
                if let Some(old_ref) = previous_managed_ref
                    && !matches!(
                        &admitted.credential,
                        Some(StaticCredential::Reference { reference }) if reference == &old_ref
                    )
                {
                    owner.delete_managed_secret(old_ref).await;
                }
                Ok((admitted, listed))
            })
        })
        .await
    }
}
