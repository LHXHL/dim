//! Provider-owned model and preference writes share the record's CAS transaction.
use super::*;
use crate::model_catalog::FieldUpdate;

/// A model write's reply: the full catalog by default, the committed version
/// alone for a caller that rereads only the rows it needs.
#[derive(Serialize)]
#[serde(untagged)]
pub enum ModelUpdateReply {
    Full(Box<ProviderCatalog>),
    Summary(VersionReply),
}

/// A preference write's reply: the full management view by default, the
/// committed version alone for a summary caller.
#[derive(Serialize)]
#[serde(untagged)]
pub enum PreferencesUpdateReply {
    Full(Box<ManagementProvider>),
    Summary(VersionReply),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionReply {
    pub version: u32,
}

pub(super) fn validate_context_window(
    requested: u64,
    maximum: Option<u64>,
) -> Result<(), ProviderError> {
    if let Some(maximum) = maximum
        && requested > maximum
    {
        return Err(ProviderError::InvalidConfig(format!(
            "Context window must be at most {maximum} tokens for this model"
        )));
    }
    Ok(())
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreferencesPatch {
    #[serde(default, deserialize_with = "optional_non_null")]
    pub reasoning_effort: Option<FieldUpdate<String>>,
    #[serde(default, deserialize_with = "optional_non_null")]
    pub service_tier: Option<FieldUpdate<String>>,
}

impl PreferencesPatch {
    fn validate(&self, model: &ProviderModel, provider_id: &str) -> Result<(), ProviderError> {
        let mut requested = ModelPreferences::default();
        self.clone().apply(&mut requested);
        if requested != ModelPreferences::default() {
            let protocol = model.endpoint.ok_or_else(|| {
                ProviderError::Unsupported("Model has no executable endpoint".into())
            })?;
            let snapshot = capability_snapshot(
                model,
                ModelId {
                    provider_id: provider_id.to_owned(),
                    model_id: model.id.clone(),
                },
            )?;
            super::preferences::configure(&requested, &snapshot, protocol, &model.config)
                .map_err(|message| ProviderError::InvalidConfig(message.into()))?;
        }
        Ok(())
    }

    fn apply(self, preferences: &mut ModelPreferences) {
        for (update, field) in [
            (self.reasoning_effort, &mut preferences.reasoning_effort),
            (self.service_tier, &mut preferences.service_tier),
        ] {
            if let Some(update) = update {
                *field = match update {
                    FieldUpdate::Set { value } => Some(value),
                    FieldUpdate::Clear => None,
                };
            }
        }
    }
}

/// The rows one known-target static write owns: descriptor rows by source,
/// state fields, the target's selection and whether its name row changes.
struct TargetWrite {
    models: Vec<(&'static str, Option<ModelEntry>)>,
    state: Vec<(&'static str, Option<Value>)>,
    selection: bool,
    name: bool,
}

impl TargetWrite {
    fn new() -> Self {
        Self {
            models: Vec::new(),
            state: Vec::new(),
            selection: false,
            name: false,
        }
    }
}

fn require_static_credential(record: &StaticProviderRecord) -> Result<(), ProviderError> {
    if record.enabled
        && record.credential_authority == CredentialAuthority::Static
        && record.auth != StaticAuth::Anonymous
        && record.credential.is_none()
    {
        return Err(ProviderError::AuthRequired);
    }
    Ok(())
}

impl ProviderService {
    async fn mutate_static_target(
        self: &Arc<Self>,
        provider_id: String,
        expected_version: u32,
        model_id: String,
        reply: UpdateReplyKind,
        change: impl FnOnce(
            &mut StaticProviderRecord,
            &rusqlite::Transaction<'_>,
        ) -> Result<TargetWrite, ProviderError>
        + Send
        + 'static,
        cancel: &CancellationToken,
    ) -> Result<(StaticProviderRecord, Option<StaticProviderRecord>), ProviderError> {
        self.adopt_provider(&provider_id, cancel).await?;
        let db = self.db.clone();
        let bundled = self.bundled.clone();
        self.owned(cancel, move |_| {
            Box::pin(async move {
                db.run(move |connection| {
                    Ok((|| -> Result<_, ProviderError> {
                        let tx = connection.transaction()?;
                        let mut record = persistence::static_read(
                            &tx,
                            &provider_id,
                            persistence::Models::One(&model_id),
                        )?
                        .ok_or(ProviderError::NotFound)?;
                        if record.version != expected_version {
                            return Err(ProviderError::Conflict(
                                "Provider version changed; reread before retrying".into(),
                            ));
                        }
                        let write = change(&mut record, &tx)?;
                        require_static_credential(&record)?;
                        record.version =
                            record.version.checked_add(1).ok_or(ProviderError::Failed)?;
                        validate_static_record(&provider_id, &mut record)
                            .map_err(|error| ProviderError::InvalidConfig(error.to_string()))?;
                        let sourced = persistence::base(&tx, &provider_id, &bundled)?.is_some();
                        let persisted = PersistedProviderRecord::Static(Box::new(record.clone()));
                        persistence::write_scoped_header(
                            &tx,
                            &provider_id,
                            record.version,
                            &persisted,
                            &bundled,
                        )?;
                        for (source, entry) in &write.models {
                            if *source == "default" && sourced {
                                continue;
                            }
                            match entry {
                                Some(entry) => persistence::write_model_row(
                                    &tx,
                                    &provider_id,
                                    source,
                                    &model_id,
                                    &serde_json::to_value(entry)?,
                                )?,
                                None => persistence::delete_model_row(
                                    &tx,
                                    &provider_id,
                                    source,
                                    &model_id,
                                )?,
                            }
                        }
                        for (field, value) in &write.state {
                            match value {
                                Some(value) => persistence::write_state(
                                    &tx,
                                    &provider_id,
                                    &model_id,
                                    field,
                                    value,
                                )?,
                                None => persistence::delete_state(
                                    &tx,
                                    &provider_id,
                                    &model_id,
                                    field,
                                )?,
                            }
                        }
                        if write.selection {
                            tx.execute(
                                "DELETE FROM provider_selections WHERE provider_id=?1 AND model_id=?2",
                                params![provider_id, model_id],
                            )?;
                        }
                        if write.name {
                            persistence::write_target_name(
                                &tx,
                                &provider_id,
                                &persisted,
                                &model_id,
                                sourced,
                                &bundled,
                            )?;
                        }
                        persistence::finish_scoped_write(
                            &tx,
                            &provider_id,
                            &persisted,
                            &bundled,
                        )?;
                        let full = if reply == UpdateReplyKind::Full {
                            Some(
                                read_stored_static(&tx, &provider_id)?
                                    .ok_or(ProviderError::NotFound)?,
                            )
                        } else {
                            None
                        };
                        tx.commit()?;
                        Ok((record, full))
                    })())
                })
                .await?
            })
        })
        .await
    }

    pub(super) async fn mutate_static(
        self: &Arc<Self>,
        provider_id: String,
        expected_version: u32,
        change: impl FnOnce(
            &mut StaticProviderRecord,
            &rusqlite::Transaction<'_>,
        ) -> Result<(), ProviderError>
        + Send
        + 'static,
        cancel: &CancellationToken,
    ) -> Result<StaticProviderRecord, ProviderError> {
        self.adopt_provider(&provider_id, cancel).await?;
        let db = self.db.clone();
        self.owned(cancel, move |_| {
            Box::pin(async move {
                db.run(move |connection| {
                    Ok((|| -> Result<_, ProviderError> {
                        let tx = connection.transaction()?;
                        let mut record = read_stored_static(&tx, &provider_id)?
                            .ok_or(ProviderError::NotFound)?;
                        if record.version != expected_version {
                            return Err(ProviderError::Conflict(
                                "Provider version changed; reread before retrying".into(),
                            ));
                        }
                        change(&mut record, &tx)?;
                        require_static_credential(&record)?;
                        record.version =
                            record.version.checked_add(1).ok_or(ProviderError::Failed)?;
                        validate_static_record(&provider_id, &mut record)
                            .map_err(|error| ProviderError::InvalidConfig(error.to_string()))?;
                        persistence::write(
                            &tx,
                            &provider_id,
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
        .await
    }

    pub async fn update_preferences(
        self: &Arc<Self>,
        provider_id: String,
        expected_version: u32,
        model_id: String,
        patch: PreferencesPatch,
        cancel: &CancellationToken,
    ) -> Result<ManagementProvider, ProviderError> {
        match self
            .update_preferences_reply(
                provider_id,
                expected_version,
                model_id,
                patch,
                UpdateReplyKind::Full,
                cancel,
            )
            .await?
        {
            PreferencesUpdateReply::Full(provider) => Ok(*provider),
            PreferencesUpdateReply::Summary(_) => unreachable!("full reply was requested"),
        }
    }

    pub async fn update_preferences_reply(
        self: &Arc<Self>,
        provider_id: String,
        expected_version: u32,
        model_id: String,
        patch: PreferencesPatch,
        reply: UpdateReplyKind,
        cancel: &CancellationToken,
    ) -> Result<PreferencesUpdateReply, ProviderError> {
        if patch.reasoning_effort.is_none() && patch.service_tier.is_none() {
            return Err(ProviderError::InvalidConfig(
                "Preference patch must not be empty".into(),
            ));
        }
        if !self.oauth.contains(&provider_id, cancel).await? {
            let id = provider_id.clone();
            let bundled = self.bundled.clone();
            let target = model_id.clone();
            let (record, full) = self
                .mutate_static_target(
                    provider_id.clone(),
                    expected_version,
                    target,
                    reply,
                    move |record, _| {
                        let model = static_models(&bundled, &id, record, true, None)
                            .into_iter()
                            .find(|model| model.id == model_id)
                            .ok_or(ProviderError::NotFound)?;
                        patch.validate(&model, &id)?;
                        let mut preferences = record
                            .model_preferences
                            .get(&model_id)
                            .cloned()
                            .unwrap_or_default();
                        patch.apply(&mut preferences);
                        let value = if preferences == ModelPreferences::default() {
                            record.model_preferences.remove(&model_id);
                            None
                        } else {
                            let value = serde_json::to_value(&preferences)?;
                            record.model_preferences.insert(model_id, preferences);
                            Some(value)
                        };
                        let mut write = TargetWrite::new();
                        write.state.push(("modelPreferences", value));
                        Ok(write)
                    },
                    cancel,
                )
                .await?;
            return match reply {
                UpdateReplyKind::Full => {
                    let record = full.ok_or(ProviderError::NotFound)?;
                    Ok(PreferencesUpdateReply::Full(Box::new(
                        self.static_management(provider_id, record, cancel).await?,
                    )))
                }
                UpdateReplyKind::Summary => Ok(PreferencesUpdateReply::Summary(VersionReply {
                    version: record.version,
                })),
            };
        }
        let descriptor = self
            .oauth
            .providers(cancel)
            .await?
            .into_iter()
            .find(|descriptor| descriptor.provider_id == provider_id)
            .ok_or(ProviderError::NotFound)?;
        let account = self.oauth.status(&provider_id, cancel).await?;
        let owner = self.clone();
        let current = account.clone();
        let bundled = self.bundled.clone();
        let reply_bundled = bundled.clone();
        let catalog_bundled = bundled.clone();
        let (record, full) = self
            .owned(cancel, move |_| {
                Box::pin(async move {
                    owner
                        .db
                        .run(move |connection| {
                            Ok((|| -> Result<_, ProviderError> {
                                let tx = connection.transaction()?;
                                let mut record = match persistence::read(
                                    &tx,
                                    &provider_id,
                                    persistence::Models::One(&model_id),
                                )? {
                                    Some(PersistedProviderRecord::Managed(record)) => *record,
                                    Some(_) => return Err(ProviderError::NotFound),
                                    None => return Err(ProviderError::NotFound),
                                };
                                record.check_write(&provider_id, expected_version, &current)?;
                                let model = record
                                    .model(&catalog_bundled, &model_id)
                                    .ok_or(ProviderError::NotFound)?;
                                patch.validate(&model, &provider_id)?;
                                let mut preferences = record
                                    .model_preferences
                                    .get(&model_id)
                                    .cloned()
                                    .unwrap_or_default();
                                patch.apply(&mut preferences);
                                let value = if preferences == ModelPreferences::default() {
                                    record.model_preferences.remove(&model_id);
                                    None
                                } else {
                                    let value = serde_json::to_value(&preferences)?;
                                    record
                                        .model_preferences
                                        .insert(model_id.clone(), preferences);
                                    Some(value)
                                };
                                record.version =
                                    record.version.checked_add(1).ok_or(ProviderError::Failed)?;
                                validate_catalog(record.version, &record)?;
                                let persisted =
                                    PersistedProviderRecord::Managed(Box::new(record.clone()));
                                persistence::write_scoped_header(
                                    &tx,
                                    &provider_id,
                                    record.version,
                                    &persisted,
                                    &bundled,
                                )?;
                                match value {
                                    Some(value) => persistence::write_state(
                                        &tx,
                                        &provider_id,
                                        &model_id,
                                        "modelPreferences",
                                        &value,
                                    )?,
                                    None => persistence::delete_state(
                                        &tx,
                                        &provider_id,
                                        &model_id,
                                        "modelPreferences",
                                    )?,
                                }
                                persistence::finish_scoped_write(
                                    &tx,
                                    &provider_id,
                                    &persisted,
                                    &bundled,
                                )?;
                                let full = if reply == UpdateReplyKind::Full {
                                    Some(
                                        read_catalog(&tx, &provider_id)?
                                            .ok_or(ProviderError::NotFound)?,
                                    )
                                } else {
                                    None
                                };
                                tx.commit()?;
                                Ok((record, full))
                            })())
                        })
                        .await?
                })
            })
            .await?;
        match reply {
            UpdateReplyKind::Full => {
                let record = full.ok_or(ProviderError::NotFound)?;
                Ok(PreferencesUpdateReply::Full(Box::new(
                    Self::managed_management(descriptor, account, Some(record), &reply_bundled),
                )))
            }
            UpdateReplyKind::Summary => Ok(PreferencesUpdateReply::Summary(VersionReply {
                version: record.version,
            })),
        }
    }

    pub async fn create_model(
        self: &Arc<Self>,
        provider_id: String,
        expected_version: u32,
        model: ModelEntry,
        cancel: &CancellationToken,
    ) -> Result<ProviderCatalog, ProviderError> {
        match self
            .create_model_reply(
                provider_id,
                expected_version,
                model,
                UpdateReplyKind::Full,
                cancel,
            )
            .await?
        {
            ModelUpdateReply::Full(catalog) => Ok(*catalog),
            ModelUpdateReply::Summary(_) => unreachable!("full reply was requested"),
        }
    }

    pub async fn create_model_reply(
        self: &Arc<Self>,
        provider_id: String,
        expected_version: u32,
        mut model: ModelEntry,
        reply: UpdateReplyKind,
        cancel: &CancellationToken,
    ) -> Result<ModelUpdateReply, ProviderError> {
        if self.oauth.contains(&provider_id, cancel).await? {
            return Err(ProviderError::Unsupported(
                "Account catalogs do not accept user models".into(),
            ));
        }
        let id = provider_id.clone();
        let scoped = id.clone();
        let bundled = self.bundled.clone();
        let target = model.model_id.clone();
        let (record, full) = self
            .mutate_static_target(
                provider_id,
                expected_version,
                target,
                reply,
                move |record, tx| {
                    if record.credential_authority != CredentialAuthority::Static {
                        return Err(ProviderError::Unsupported(
                            "Account catalogs do not accept user models".into(),
                        ));
                    }
                    // A user model states its own limits, so what it declares
                    // is what the bundle must not override. It is not an
                    // override, so the normalization mark the server's own
                    // override writes carry (#2189) is not the client's to
                    // state.
                    model.normalized_override = false;
                    model.restore_service_tier();
                    if model.capabilities.context_window.is_some() {
                        declare(&mut model, "contextWindow");
                    }
                    if model.capabilities.max_output_tokens.is_some() {
                        declare(&mut model, "maxOutputTokens");
                    }
                    if record
                        .models
                        .iter()
                        .chain(&record.user_models)
                        .any(|entry| entry.model_id == model.model_id)
                        || persistence::model_indexed(tx, &scoped, &model.model_id, &bundled)?
                    {
                        return Err(ProviderError::Conflict("Model ID already exists".into()));
                    }
                    record
                        .model_config_overrides
                        .retain(|entry| entry.model_id != model.model_id);
                    record.disabled_model_ids.retain(|id| id != &model.model_id);
                    record.model_preferences.remove(&model.model_id);
                    record.endpoint_overrides.remove(&model.model_id);
                    let saved = model.clone();
                    record.user_models.push(model);
                    let mut write = TargetWrite::new();
                    write.models = vec![("override", None), ("user", Some(saved))];
                    write.state = vec![
                        ("disabledModelIds", None),
                        ("modelPreferences", None),
                        ("endpointOverrides", None),
                    ];
                    write.name = true;
                    Ok(write)
                },
                cancel,
            )
            .await?;
        match reply {
            UpdateReplyKind::Full => {
                let record = full.ok_or(ProviderError::NotFound)?;
                Ok(ModelUpdateReply::Full(Box::new(static_catalog(
                    &self.bundled,
                    &id,
                    &record,
                    true,
                    None,
                ))))
            }
            UpdateReplyKind::Summary => Ok(ModelUpdateReply::Summary(VersionReply {
                version: record.version,
            })),
        }
    }

    pub async fn delete_model(
        self: &Arc<Self>,
        provider_id: String,
        expected_version: u32,
        model_id: String,
        cancel: &CancellationToken,
    ) -> Result<ProviderCatalog, ProviderError> {
        match self
            .delete_model_reply(
                provider_id,
                expected_version,
                model_id,
                UpdateReplyKind::Full,
                cancel,
            )
            .await?
        {
            ModelUpdateReply::Full(catalog) => Ok(*catalog),
            ModelUpdateReply::Summary(_) => unreachable!("full reply was requested"),
        }
    }

    pub async fn delete_model_reply(
        self: &Arc<Self>,
        provider_id: String,
        expected_version: u32,
        model_id: String,
        reply: UpdateReplyKind,
        cancel: &CancellationToken,
    ) -> Result<ModelUpdateReply, ProviderError> {
        if self.oauth.contains(&provider_id, cancel).await? {
            return Err(ProviderError::Unsupported(
                "Account catalogs do not own user models".into(),
            ));
        }
        let id = provider_id.clone();
        let target = model_id.clone();
        let (record, full) = self
            .mutate_static_target(
                provider_id,
                expected_version,
                target,
                reply,
                move |record, _| {
                    if !record
                        .user_models
                        .iter()
                        .any(|entry| entry.model_id == model_id)
                    {
                        return Err(
                            if record.models.iter().any(|entry| entry.model_id == model_id) {
                                ProviderError::Unsupported("Only user models can be deleted".into())
                            } else {
                                ProviderError::NotFound
                            },
                        );
                    }
                    record
                        .user_models
                        .retain(|entry| entry.model_id != model_id);
                    record.disabled_model_ids.retain(|id| id != &model_id);
                    record.model_preferences.remove(&model_id);
                    record.endpoint_overrides.remove(&model_id);
                    let mut write = TargetWrite::new();
                    write.models = vec![("user", None)];
                    write.state = vec![
                        ("disabledModelIds", None),
                        ("modelPreferences", None),
                        ("endpointOverrides", None),
                    ];
                    write.selection = true;
                    write.name = true;
                    Ok(write)
                },
                cancel,
            )
            .await?;
        match reply {
            UpdateReplyKind::Full => {
                let record = full.ok_or(ProviderError::NotFound)?;
                Ok(ModelUpdateReply::Full(Box::new(static_catalog(
                    &self.bundled,
                    &id,
                    &record,
                    true,
                    None,
                ))))
            }
            UpdateReplyKind::Summary => Ok(ModelUpdateReply::Summary(VersionReply {
                version: record.version,
            })),
        }
    }

    pub async fn update_model_config(
        self: &Arc<Self>,
        provider_id: String,
        expected_version: u32,
        model_id: String,
        edit: Option<ModelEdit>,
        cancel: &CancellationToken,
    ) -> Result<ProviderCatalog, ProviderError> {
        match self
            .update_model_config_reply(
                provider_id,
                expected_version,
                model_id,
                edit,
                UpdateReplyKind::Full,
                cancel,
            )
            .await?
        {
            ModelUpdateReply::Full(catalog) => Ok(*catalog),
            ModelUpdateReply::Summary(_) => unreachable!("full reply was requested"),
        }
    }

    pub async fn update_model_config_reply(
        self: &Arc<Self>,
        provider_id: String,
        expected_version: u32,
        model_id: String,
        mut edit: Option<ModelEdit>,
        reply: UpdateReplyKind,
        cancel: &CancellationToken,
    ) -> Result<ModelUpdateReply, ProviderError> {
        if edit
            .as_ref()
            .and_then(|edit| edit.display_name.as_ref())
            .is_some_and(|name| name.trim().is_empty())
        {
            return Err(ProviderError::InvalidConfig(
                "Model display name must not be empty".into(),
            ));
        }
        if edit.as_ref().is_some_and(|edit| {
            [edit.context_window, edit.max_output_tokens]
                .into_iter()
                .flatten()
                .any(|limit| !limit_valid(limit.get()))
        }) {
            return Err(ProviderError::InvalidConfig(
                "Model limits must be positive safe JSON integers".into(),
            ));
        }
        if edit
            .as_ref()
            .and_then(|edit| edit.reasoning.as_ref())
            .and_then(|reasoning| reasoning.effort_options.as_ref())
            .is_some_and(|options| {
                options.iter().any(|option| {
                    !matches!(
                        option.as_str(),
                        "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
                    )
                })
            })
        {
            return Err(ProviderError::InvalidConfig(
                "Invalid reasoning effort option".into(),
            ));
        }
        let endpoint = edit.as_mut().and_then(|edit| edit.endpoint.take());
        // An alias is the provider's statement about its ids, so it is written
        // to the record's map rather than to a descriptor override: an edit
        // that names one writes no override, which the reset path could
        // otherwise not remove.
        let alias = edit.as_mut().and_then(|edit| edit.alias.take());
        let named = edit.as_ref().is_some_and(|edit| {
            edit.display_name.is_some()
                || edit.context_window.is_some()
                || edit.max_output_tokens.is_some()
                || edit.input_limits.is_some()
                || edit.tool_calling.is_some()
                || edit.vision.is_some()
                || edit.reasoning.is_some()
                || edit.modality_capabilities.is_some()
        });
        // An edit that names only an endpoint or an alias writes no descriptor,
        // which is the difference between an edit and a reset of one.
        let descriptor = edit.is_some() && (named || (endpoint.is_none() && alias.is_none()));
        if !self.oauth.contains(&provider_id, cancel).await? {
            let available = self.account_available(&provider_id, cancel).await?;
            let bundled = self.bundled.clone();
            let id = provider_id.clone();
            let result_id = id.clone();
            let target = model_id.clone();
            let (record, full) = self
                .mutate_static_target(
                    provider_id,
                    expected_version,
                    target,
                    reply,
                    move |record, _| {
                        let user = record
                            .user_models
                            .iter()
                            .position(|entry| entry.model_id == model_id);
                        if user.is_none()
                            && !record.models.iter().any(|entry| entry.model_id == model_id)
                        {
                            return Err(ProviderError::NotFound);
                        }
                        let mut write = TargetWrite::new();
                        if let Some(endpoint) = endpoint {
                            if record.driver_kind != "new-api-router"
                                || record.credential_authority != CredentialAuthority::Static
                            {
                                return Err(ProviderError::Unsupported(
                                    "Endpoint edits require a static New API model".into(),
                                ));
                            }
                            match endpoint {
                                FieldUpdate::Set { value } => {
                                    if value.protocol().is_none() {
                                        return Err(ProviderError::InvalidConfig(
                                            "Endpoint is not an executable model protocol".into(),
                                        ));
                                    }
                                    write.state.push((
                                        "endpointOverrides",
                                        Some(serde_json::to_value(value)?),
                                    ));
                                    record.endpoint_overrides.insert(model_id.clone(), value);
                                }
                                FieldUpdate::Clear => {
                                    record.endpoint_overrides.remove(&model_id);
                                    write.state.push(("endpointOverrides", None));
                                }
                            }
                        }
                        if let Some(alias) = alias {
                            match alias {
                                FieldUpdate::Set { value } => {
                                    if value.trim().is_empty() {
                                        return Err(ProviderError::InvalidConfig(
                                            "Model alias must not be empty".into(),
                                        ));
                                    }
                                    let value = value.trim().to_owned();
                                    write.state.push((
                                        "modelAliases",
                                        Some(serde_json::Value::String(value.clone())),
                                    ));
                                    record.model_aliases.insert(model_id.clone(), value);
                                }
                                FieldUpdate::Clear => {
                                    record.model_aliases.remove(&model_id);
                                    write.state.push(("modelAliases", None));
                                }
                            }
                            write.name = true;
                        }
                        let index = record
                            .model_config_overrides
                            .iter()
                            .position(|entry| entry.model_id == model_id);
                        match edit {
                            Some(edit) if descriptor => {
                                let names = edit.display_name.is_some();
                                let mut current = static_entries(&bundled, &id, record)
                                    .into_iter()
                                    .find(|entry| entry.model_id == model_id)
                                    .ok_or(ProviderError::NotFound)?;
                                if record.credential_authority == CredentialAuthority::OpenaiCodex {
                                    if let Some(requested) = edit.context_window {
                                        validate_context_window(
                                            requested.get(),
                                            current.codex_context_window_ceiling(),
                                        )?;
                                    } else if let Some(index) = index {
                                        current.capabilities.context_window = record
                                            .model_config_overrides[index]
                                            .capabilities
                                            .context_window;
                                    }
                                }
                                let mut next = bundled.merge_visible_edit(&current, edit);
                                if let Some(user) = user {
                                    record.user_models[user] = next.clone();
                                    write.models.push(("user", Some(next)));
                                } else {
                                    // The edit writes a clone of the row it
                                    // applies to with every edit marked, so
                                    // the override is normalized the moment it
                                    // is stored (#2189); a user model is not
                                    // an override and never carries the mark.
                                    next.normalized_override = true;
                                    if let Some(index) = index {
                                        record.model_config_overrides[index] = next.clone();
                                    } else {
                                        record.model_config_overrides.push(next.clone());
                                    }
                                    write.models.push(("override", Some(next)));
                                }
                                write.name |= names;
                            }
                            Some(_) => {}
                            None => {
                                if user.is_some() {
                                    return Err(ProviderError::Unsupported(
                                        "Only default models can be reset".into(),
                                    ));
                                }
                                record
                                    .model_config_overrides
                                    .remove(index.ok_or(ProviderError::NotFound)?);
                                write.models.push(("override", None));
                                write.name = true;
                            }
                        }
                        Ok(write)
                    },
                    cancel,
                )
                .await?;
            return match reply {
                UpdateReplyKind::Full => {
                    let record = full.ok_or(ProviderError::NotFound)?;
                    Ok(ModelUpdateReply::Full(Box::new(static_catalog(
                        &self.bundled,
                        &result_id,
                        &record,
                        available,
                        None,
                    ))))
                }
                UpdateReplyKind::Summary => Ok(ModelUpdateReply::Summary(VersionReply {
                    version: record.version,
                })),
            };
        }
        if endpoint.is_some() {
            return Err(ProviderError::Unsupported(
                "Account catalogs do not accept endpoint edits".into(),
            ));
        }
        let owner = self.clone();
        let (record, full) = self
            .owned(cancel, move |cancel| {
                Box::pin(async move {
                    let account = owner.oauth.status(&provider_id, &cancel).await?;
                    let bundled = owner.bundled.clone();
                    owner
                        .db
                        .run(move |connection| {
                            Ok((|| -> Result<_, ProviderError> {
                                let tx = connection.transaction()?;
                                let mut record = match persistence::read(
                                    &tx,
                                    &provider_id,
                                    persistence::Models::One(&model_id),
                                )? {
                                    Some(PersistedProviderRecord::Managed(record)) => *record,
                                    Some(_) => return Err(ProviderError::NotFound),
                                    None => return Err(ProviderError::NotFound),
                                };
                                record.check_write(&provider_id, expected_version, &account)?;
                                let mut write = TargetWrite::new();
                                let index = record
                                    .model_config_overrides
                                    .iter()
                                    .position(|entry| entry.model_id == model_id);
                                let default = record
                                    .models
                                    .iter()
                                    .find(|entry| entry.entry.model_id == model_id)
                                    .ok_or(ProviderError::NotFound)?;
                                if let Some(alias) = alias {
                                    match alias {
                                        FieldUpdate::Set { value } => {
                                            if value.trim().is_empty() {
                                                return Err(ProviderError::InvalidConfig(
                                                    "Model alias must not be empty".into(),
                                                ));
                                            }
                                            let value = value.trim().to_owned();
                                            write.state.push((
                                                "modelAliases",
                                                Some(serde_json::Value::String(value.clone())),
                                            ));
                                            record.model_aliases.insert(model_id.clone(), value);
                                        }
                                        FieldUpdate::Clear => {
                                            record.model_aliases.remove(&model_id);
                                            write.state.push(("modelAliases", None));
                                        }
                                    }
                                    write.name = true;
                                }
                                match edit {
                                    Some(edit) if descriptor => {
                                        let names = edit.display_name.is_some();
                                        // The edit may clone the record's stored
                                        // override, which a pre-upgrade write left
                                        // as a legacy clone: its pin set is not
                                        // complete, so the pins it carries must be
                                        // fastened against the row before the edit
                                        // may declare the clone normalized. The
                                        // static branch needs no such step because
                                        // it clones the effective entry, which the
                                        // read path has already inferred (#2189).
                                        let mut base = index
                                            .map(|index| {
                                                record.model_config_overrides[index].clone()
                                            })
                                            .unwrap_or_else(|| default.entry.clone());
                                        infer_capability_edits(&default.entry, &mut base);
                                        let mut next = bundled.merge_visible_edit(&base, edit);
                                        // As on the static record: the edit writes
                                        // a clone whose every edit is marked, so
                                        // the stored override is normalized at
                                        // birth (#2189).
                                        next.normalized_override = true;
                                        if let Some(index) = index {
                                            record.model_config_overrides[index] = next.clone();
                                        } else {
                                            record.model_config_overrides.push(next.clone());
                                        }
                                        write.models.push(("override", Some(next)));
                                        write.name |= names;
                                    }
                                    // An alias-only edit writes no descriptor, the
                                    // same as on a static record.
                                    Some(_) => {}
                                    None => {
                                        record
                                            .model_config_overrides
                                            .remove(index.ok_or(ProviderError::NotFound)?);
                                        write.models.push(("override", None));
                                        write.name = true;
                                    }
                                }
                                record.version =
                                    record.version.checked_add(1).ok_or(ProviderError::Failed)?;
                                validate_catalog(record.version, &record)?;
                                let persisted =
                                    PersistedProviderRecord::Managed(Box::new(record.clone()));
                                persistence::write_scoped_header(
                                    &tx,
                                    &provider_id,
                                    record.version,
                                    &persisted,
                                    &bundled,
                                )?;
                                for (source, entry) in &write.models {
                                    match entry {
                                        Some(entry) => persistence::write_model_row(
                                            &tx,
                                            &provider_id,
                                            source,
                                            &model_id,
                                            &serde_json::to_value(entry)?,
                                        )?,
                                        None => persistence::delete_model_row(
                                            &tx,
                                            &provider_id,
                                            source,
                                            &model_id,
                                        )?,
                                    }
                                }
                                for (field, value) in &write.state {
                                    match value {
                                        Some(value) => persistence::write_state(
                                            &tx,
                                            &provider_id,
                                            &model_id,
                                            field,
                                            value,
                                        )?,
                                        None => persistence::delete_state(
                                            &tx,
                                            &provider_id,
                                            &model_id,
                                            field,
                                        )?,
                                    }
                                }
                                if write.name {
                                    persistence::write_target_name(
                                        &tx,
                                        &provider_id,
                                        &persisted,
                                        &model_id,
                                        false,
                                        &bundled,
                                    )?;
                                }
                                persistence::finish_scoped_write(
                                    &tx,
                                    &provider_id,
                                    &persisted,
                                    &bundled,
                                )?;
                                let full = if reply == UpdateReplyKind::Full {
                                    Some(
                                        read_catalog(&tx, &provider_id)?
                                            .ok_or(ProviderError::NotFound)?,
                                    )
                                } else {
                                    None
                                };
                                tx.commit()?;
                                Ok((record, full))
                            })())
                        })
                        .await?
                })
            })
            .await?;
        match reply {
            UpdateReplyKind::Full => {
                let record = full.ok_or(ProviderError::NotFound)?;
                Ok(ModelUpdateReply::Full(Box::new(
                    record.catalog(&self.bundled),
                )))
            }
            UpdateReplyKind::Summary => Ok(ModelUpdateReply::Summary(VersionReply {
                version: record.version,
            })),
        }
    }

    pub async fn set_model_enabled(
        self: &Arc<Self>,
        provider_id: String,
        expected_version: u32,
        model_id: String,
        enabled: bool,
        cancel: &CancellationToken,
    ) -> Result<u32, ProviderError> {
        self.adopt_provider(&provider_id, cancel).await?;
        let account = if self.oauth.contains(&provider_id, cancel).await? {
            Some(self.oauth.status(&provider_id, cancel).await?)
        } else {
            None
        };
        let available = self.account_available(&provider_id, cancel).await?;
        let bundled = self.bundled.clone();
        let db = self.db.clone();
        self.owned(cancel, move |_| Box::pin(async move {
            db.run(move |connection| {
                Ok((|| -> Result<_, ProviderError> {
                    let tx = connection.transaction()?;
                    let record = read_model_record(&tx, &provider_id, &model_id)?
                        .ok_or(ProviderError::NotFound)?;
                    let (catalog, version, body, static_record) = match record {
                        PersistedProviderRecord::Static(mut record) => {
                            if record.version != expected_version {
                                return Err(ProviderError::Conflict(
                                    "Provider version changed; reread before retrying".into(),
                                ));
                            }
                            let catalog =
                                static_catalog(&bundled, &provider_id, &record, available, None);
                            let next = record
                                .version
                                .checked_add(1)
                                .ok_or(ProviderError::Failed)?;
                            record.version = next;
                            let body = serde_json::to_string(&record)?;
                            (catalog, record.version, body, Some(record))
                        }
                        PersistedProviderRecord::Managed(mut record) => {
                            let account = account.as_ref().ok_or(ProviderError::AuthRequired)?;
                            record.check_write(&provider_id, expected_version, account)?;
                            let catalog = record.catalog(&bundled);
                            let next = record
                                .version
                                .checked_add(1)
                                .ok_or(ProviderError::Failed)?;
                            record.version = next;
                            let body = serde_json::to_string(&record)?;
                            (catalog, record.version, body, None)
                        }
                    };
                    let found = catalog.models.iter().find(|m| m.id == model_id);
                    let model = found.ok_or(ProviderError::NotFound)?;
                    if model.unavailable_reason.is_some() {
                        return Err(ProviderError::Unsupported(
                            "Unavailable model enablement cannot be changed".into(),
                        ));
                    }
                    let first_configuration =
                        persistence::write_header(&tx, &provider_id, version, &body)?;
                    if let Some(record) = &static_record && first_configuration {
                        persistence::admit_base(&tx,&provider_id,record,&bundled)?;
                    }
                    tx.execute("DELETE FROM provider_model_state WHERE provider_id=?1 AND model_id=?2 AND field='disabledModelIds'",params![provider_id,model_id])?;
                    if !enabled {
                        tx.execute("INSERT INTO provider_model_state(provider_id,model_id,field,position,value) VALUES (?1,?2,'disabledModelIds',0,?3)",params![provider_id,model_id,serde_json::to_string(&model_id)?])?;
                    }
                    tx.commit()?;
                    Ok(version)
                })())
            }).await?
        })).await
    }

    pub async fn set_enabled_models(
        self: &Arc<Self>,
        provider_id: String,
        expected_version: u32,
        ids: Vec<String>,
        cancel: &CancellationToken,
    ) -> Result<ProviderCatalog, ProviderError> {
        self.check(cancel)?;
        if !self.oauth.contains(&provider_id, cancel).await? {
            let available = self.account_available(&provider_id, cancel).await?;
            let id = provider_id.clone();
            let bundled = self.bundled.clone();
            let scoped = provider_id.clone();
            let record = self
                .mutate_static(
                    provider_id,
                    expected_version,
                    move |record, _| {
                        if ids.iter().any(|id| {
                            !record
                                .models
                                .iter()
                                .chain(&record.user_models)
                                .any(|model| &model.model_id == id)
                        }) {
                            return Err(ProviderError::InvalidConfig(
                                "Model is unavailable".into(),
                            ));
                        }
                        // A whole-set write governs the entries the provider
                        // can use: an unavailable entry keeps the enablement
                        // it has, whether the set names it or omits it.
                        let governed: Vec<String> =
                            static_models(&bundled, &scoped, record, available, None)
                                .into_iter()
                                .filter(|model| model.unavailable_reason.is_none())
                                .map(|model| model.id)
                                .collect();
                        record
                            .disabled_model_ids
                            .retain(|id| !governed.contains(id));
                        record
                            .disabled_model_ids
                            .extend(governed.iter().filter(|id| !ids.contains(id)).cloned());
                        Ok(())
                    },
                    cancel,
                )
                .await?;
            return Ok(static_catalog(&self.bundled, &id, &record, available, None));
        }
        let owner = self.clone();
        self.owned(cancel, move |cancel| {
            Box::pin(async move {
                let account = owner.oauth.status(&provider_id, &cancel).await?;
                let bundled = owner.bundled.clone();
                owner
                    .db
                    .run(move |connection| {
                        Ok((|| -> Result<_, ProviderError> {
                            let tx = connection.transaction()?;
                            let mut record =
                                read_catalog(&tx, &provider_id)?.ok_or(ProviderError::NotFound)?;
                            record.check_write(&provider_id, expected_version, &account)?;
                            if ids.iter().any(|id| {
                                !record
                                    .models
                                    .iter()
                                    .any(|model| &model.entry.model_id == id)
                            }) {
                                return Err(ProviderError::InvalidConfig(
                                    "Model is unavailable".into(),
                                ));
                            }
                            // The set governs the entries this account can use,
                            // as the effective limits make them: a model this
                            // area's own edit made usable is governed even
                            // while the stored reason still records the base
                            // entry.
                            let governed: Vec<String> = record
                                .effective_models(&bundled)
                                .into_iter()
                                .filter(|model| model.unavailable.is_none())
                                .map(|model| model.entry.model_id)
                                .collect();
                            record
                                .disabled_model_ids
                                .retain(|id| !governed.contains(id));
                            record
                                .disabled_model_ids
                                .extend(governed.iter().filter(|id| !ids.contains(id)).cloned());
                            record.version =
                                record.version.checked_add(1).ok_or(ProviderError::Failed)?;
                            save_catalog(&tx, &provider_id, &record)?;
                            tx.commit()?;
                            Ok(record.catalog(&bundled))
                        })())
                    })
                    .await?
            })
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_static_record_without_a_credential_requires_authentication() {
        let bundled = BundledCatalog::load().unwrap();
        let mut record = bundled_seed(bundled.provider_header("deepseek").unwrap()).unwrap();
        record.enabled = true;
        record.credential = None;
        assert!(matches!(
            require_static_credential(&record),
            Err(ProviderError::AuthRequired)
        ));
        record.credential = Some(StaticCredential::Inline(ProviderSecret::Token(
            "key".into(),
        )));
        assert!(require_static_credential(&record).is_ok());
        record.credential = None;
        record.auth = StaticAuth::Anonymous;
        assert!(require_static_credential(&record).is_ok());
    }
}
