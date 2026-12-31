use crate::rpc::Rpc;
use agent_client_protocol::{Error, v1::schema as acp, v2::schema as v2};
use dim_agent_types::{
    ModelId, ModelPreferenceUpdate, ModelReasoning, PermissionPolicy, PermissionPreset,
    PreferenceUpdate, ROOT_BRANCH_ID,
};
use dim_client::wire::{AdoptedConfiguration, Configuration, Event, EventContent};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet};

pub(crate) const MODES: [&str; 4] = ["read-only", "workspace-write", "auto-review", "full-access"];
pub(crate) fn mode(preset: PermissionPreset) -> &'static str {
    match preset {
        PermissionPreset::ReadOnly => "read-only",
        PermissionPreset::WorkspaceWrite => "workspace-write",
        PermissionPreset::AutoReview => "auto-review",
        PermissionPreset::FullAccess => "full-access",
    }
}
pub(crate) const PROVIDER_DEFAULT: &str = "provider-default";

#[derive(Clone, Deserialize)]
pub(crate) struct Policy {
    pub version: u64,
    pub policy: PermissionPolicy,
}
#[derive(Clone)]
pub(crate) struct Model {
    provider: String,
    id: String,
    name: String,
    unique_id: bool,
    efforts: Option<Vec<String>>,
}
fn effort_values(declared: bool, reasoning: Option<&ModelReasoning>) -> Option<Vec<String>> {
    if !declared {
        return Some(Vec::new());
    }
    let reasoning = reasoning?;
    if !reasoning.supported {
        return Some(Vec::new());
    }
    let choices = reasoning.offered_efforts();
    if choices.is_empty() {
        return Some(Vec::new());
    }
    Some(
        std::iter::once(PROVIDER_DEFAULT.to_owned())
            .chain(choices)
            .collect(),
    )
}
#[derive(Clone, Default)]
pub(crate) struct ConfigResponse {
    pub config_options: Vec<acp::SessionConfigOption>,
    pub modes: Option<acp::SessionModeState>,
}
pub(crate) struct UpdatedConfig {
    pub config: Config,
    pub model_through: Option<u64>,
}
fn catalog_provider(model: &Configuration) -> &str {
    model
        .catalog_provider_id
        .as_deref()
        .unwrap_or(&model.provider_id)
}
pub(crate) fn v2_value(provider: &str, id: &str) -> String {
    let provider = provider.replace('%', "%25").replace('/', "%2F");
    format!("{provider}/{id}")
}
struct ModelUpdate {
    catalog_provider: String,
    model: ModelId,
    unchanged: bool,
}
#[derive(Default, Clone)]
pub(crate) struct Config {
    pub methods: HashSet<String>,
    pub usage_providers: HashSet<String>,
    pub preset: Option<PermissionPreset>,
    pub model: Option<Configuration>,
    models: Vec<Model>,
    pub catalog: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SelectedModel {
    pub provider: String,
    model_id: String,
}
impl SelectedModel {
    pub(crate) fn find(models: &[Model], id: &str) -> Option<Self> {
        let model = models.iter().find(|m| m.unique_id && m.id == id)?;
        Some(Self {
            provider: model.provider.clone(),
            model_id: model.id.clone(),
        })
    }
}

#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum InitialPolicy {
    Preset { preset: PermissionPreset },
    Full(PermissionPolicy),
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Initial {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<SelectedModel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_policy: Option<InitialPolicy>,
    #[serde(skip_serializing_if = "ModelPreferenceUpdate::is_empty")]
    pub model_preferences: ModelPreferenceUpdate,
}

pub(crate) async fn models(rpc: &Rpc) -> Result<Vec<Model>, Error> {
    #[derive(Deserialize)]
    struct Page {
        models: Vec<Row>,
        next: Option<ModelId>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Row {
        provider_id: String,
        model: Entry,
    }
    #[derive(Deserialize)]
    struct Entry {
        id: String,
        name: String,
        #[serde(default)]
        capabilities: Option<Declared>,
        #[serde(default)]
        metadata: Option<Metadata>,
    }
    #[derive(Deserialize)]
    struct Declared {
        #[serde(default)]
        reasoning: Option<bool>,
    }
    #[derive(Deserialize)]
    struct Metadata {
        #[serde(default)]
        reasoning: Option<ModelReasoning>,
    }
    let mut choices = Vec::new();
    let mut after = None;
    loop {
        let mut params = json!({"selectableOnly":true,"limit":128});
        if let Some(cursor) = after {
            params["after"] = json!(cursor);
        }
        let page: Page = rpc.typed("provider.models.query", params).await?;
        choices.extend(page.models.into_iter().map(|row| {
            let declared = row
                .model
                .capabilities
                .as_ref()
                .and_then(|capabilities| capabilities.reasoning);
            let reasoning = row
                .model
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.reasoning.as_ref());
            Model {
                provider: row.provider_id,
                unique_id: false,
                efforts: declared.and_then(|declared| effort_values(declared, reasoning)),
                id: row.model.id,
                name: row.model.name,
            }
        }));
        after = page.next;
        if after.is_none() {
            break;
        }
    }
    let mut counts = HashMap::new();
    for choice in &choices {
        *counts.entry(choice.id.clone()).or_insert(0) += 1;
    }
    for choice in &mut choices {
        choice.unique_id = counts[&choice.id] == 1;
    }
    Ok(choices)
}

pub(crate) async fn adopted(
    rpc: &Rpc,
    session_id: &str,
    branch: &str,
    through: Option<u64>,
) -> Result<(u64, Option<Configuration>), Error> {
    let mut params = json!({"sessionId":session_id,"branchId":branch});
    if let Some(through) = through {
        params["through"] = json!(through);
    }
    let reply: AdoptedConfiguration = rpc.typed("session.model.get", params).await?;
    if reply.branch_id != branch {
        return Err(Error::internal_error().data(json!({"code":"model_get_answered_another_line"})));
    }
    Ok((reply.through, reply.configuration.map(Configuration::from)))
}

macro_rules! options {
    ($name:ident, $wire:ident, $v2:literal) => {
        pub(crate) fn $name(&self) -> Vec<$wire::SessionConfigOption> {
            use $wire::{
                SessionConfigOption as OptionSpec, SessionConfigOptionCategory as Category,
                SessionConfigSelectOption as Choice,
            };
            let mut options = Vec::new();
            let choice = |value: &str| Choice::new(value.to_owned(), value);
            if let Some(preset) = self.preset {
                let choices = MODES.into_iter().map(choice).collect::<Vec<_>>();
                options.push(
                    OptionSpec::select("mode", "Permission mode", mode(preset), choices)
                        .category(Category::Mode),
                );
            }
            if $v2 {
                if let Some(current) = self.model.as_ref().filter(|_| self.catalog) {
                    let choices = self
                        .v2_models()
                        .map(|(provider, id, name)| {
                            Choice::new(v2_value(provider, id), format!("{name} ({provider})"))
                        })
                        .collect::<Vec<_>>();
                    let value = v2_value(catalog_provider(current), &current.model_id);
                    options.push(
                        OptionSpec::select("model", "Model", value, choices)
                            .category(Category::Model),
                    );
                }
            } else if let Some(current) = self.selected().filter(|m| m.unique_id) {
                let choices = self
                    .models
                    .iter()
                    .filter(|m| m.unique_id)
                    .map(|m| Choice::new(m.id.clone(), m.name.clone()))
                    .collect::<Vec<_>>();
                options.push(
                    OptionSpec::select("model", "Model", current.id.clone(), choices)
                        .category(Category::Model),
                );
            }
            if let Some((mut values, current)) = self.effort($v2) {
                let current = current.unwrap_or(PROVIDER_DEFAULT);
                if !values.iter().any(|value| value == current) {
                    values.push(current.to_owned());
                }
                let choices = values.iter().map(|v| choice(v)).collect::<Vec<_>>();
                options.push(
                    OptionSpec::select("effort", "Reasoning effort", current.to_owned(), choices)
                        .category(Category::ThoughtLevel),
                );
            }
            options
        }
    };
}

pub(crate) async fn permission(rpc: &Rpc, id: &str, branch: &str) -> Result<Policy, Error> {
    rpc.typed(
        "session.permission.get",
        json!({"sessionId":id,"branchId":branch}),
    )
    .await
}

impl Config {
    pub(crate) async fn read(
        rpc: &Rpc,
        id: &str,
        branch: &str,
        model: Option<Configuration>,
    ) -> Result<Self, Error> {
        let mut config = Self {
            model,
            ..Self::default()
        };
        if rpc.supports("session.methods") {
            let methods: dim_client::wire::MethodTable = rpc
                .typed("session.methods", json!({"sessionId":id}))
                .await?;
            config.methods = methods
                .methods
                .into_iter()
                .map(|method| method.name)
                .collect();
        }
        config.methods.extend(
            [
                "session.permission.get",
                "session.permission.update",
                "session.model.update",
            ]
            .into_iter()
            .filter(|method| rpc.supports(method))
            .map(str::to_owned),
        );
        if config.methods.contains("session.permission.get")
            && config.methods.contains("session.permission.update")
        {
            config.preset = Some(permission(rpc, id, branch).await?.policy.preset);
        }
        if config.methods.contains("session.model.update") && rpc.supports("provider.models.query")
        {
            config.catalog = true;
            config.models = models(rpc).await?;
        }
        if rpc.supports("account.providers") && rpc.supports("account.usage") {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Provider {
                provider_id: String,
            }
            let providers: Vec<Provider> = rpc.typed("account.providers", json!({})).await?;
            config.usage_providers = providers
                .into_iter()
                .map(|provider| provider.provider_id)
                .collect();
        }
        Ok(config)
    }

    pub(crate) fn event(&mut self, event: &Event) {
        match &event.content {
            EventContent::Configuration(model) => self.model = Some(model.clone()),
            EventContent::PermissionChanged(data) => {
                if let Some(preset) = &mut self.preset {
                    *preset = data.policy.preset;
                }
            }
            _ => {}
        }
    }

    pub(crate) fn response(&self) -> ConfigResponse {
        let modes = self.preset.map(|preset| {
            acp::SessionModeState::new(
                mode(preset),
                MODES
                    .iter()
                    .map(|mode| acp::SessionMode::new(*mode, *mode))
                    .collect(),
            )
        });
        ConfigResponse {
            config_options: self.options(),
            modes,
        }
    }

    pub(crate) fn declared_efforts(&self) -> impl Iterator<Item = (&str, &[String])> {
        self.models
            .iter()
            .filter(|m| m.unique_id)
            .filter_map(|model| {
                model
                    .efforts
                    .as_deref()
                    .map(|efforts| (model.id.as_str(), efforts))
            })
    }

    pub(crate) fn v2_declared_efforts(&self) -> impl Iterator<Item = (String, &[String])> {
        self.models.iter().filter_map(|model| {
            model
                .efforts
                .as_deref()
                .map(|efforts| (v2_value(&model.provider, &model.id), efforts))
        })
    }

    fn selected(&self) -> Option<&Model> {
        let model = self.model.as_ref()?;
        let provider = catalog_provider(model);
        self.models
            .iter()
            .find(|m| m.id == model.model_id && m.provider == provider)
    }

    fn v2_models(&self) -> impl Iterator<Item = (&str, &str, &str)> {
        let extra = self
            .model
            .as_ref()
            .filter(|_| self.catalog && self.selected().is_none());
        self.models
            .iter()
            .map(|m| (m.provider.as_str(), m.id.as_str(), m.name.as_str()))
            .chain(extra.map(|m| {
                (
                    catalog_provider(m),
                    m.model_id.as_str(),
                    m.model_id.as_str(),
                )
            }))
    }

    fn v2_model(&self, value: &str) -> Option<SelectedModel> {
        let (provider, id, _) = self
            .v2_models()
            .find(|(provider, id, _)| v2_value(provider, id) == value)?;
        Some(SelectedModel {
            provider: provider.to_owned(),
            model_id: id.to_owned(),
        })
    }

    options!(options, acp, false);
    options!(v2_options, v2, true);

    fn effort(&self, fallback: bool) -> Option<(Vec<String>, Option<&str>)> {
        let current = self.model.as_ref()?;
        if !self.catalog {
            return None;
        }
        let values = match current.capability_snapshot.as_ref() {
            Some(snapshot) => {
                effort_values(snapshot.capabilities.reasoning, snapshot.reasoning.as_ref())?
            }
            None if fallback => self.selected()?.efforts.clone()?,
            None => return None,
        };
        if values.is_empty() {
            return None;
        }
        let adopted = current
            .model_preferences
            .as_ref()
            .and_then(|preferences| preferences.reasoning_effort.as_deref());
        Some((values, adopted))
    }

    pub(crate) fn mode_supported(rpc: &Rpc) -> bool {
        rpc.supports("session.permission.get") && rpc.supports("session.permission.update")
    }

    pub(crate) fn catalog_supported(rpc: &Rpc) -> bool {
        rpc.supports("provider.models.query") && rpc.supports("session.model.update")
    }

    async fn preview_catalog(rpc: &Rpc) -> Result<Self, Error> {
        let mut config = Self::default();
        if Self::catalog_supported(rpc) {
            config.catalog = true;
            config.models = models(rpc).await?;
        }
        Ok(config)
    }

    pub(crate) async fn preview(
        rpc: &Rpc,
        cwd: &str,
        agent: Option<&str>,
        managed: &[String],
        options: Vec<v2::InitialSessionConfigOption>,
    ) -> Result<(Self, Initial), Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Preview {
            #[serde(flatten)]
            selection: dim_client::wire::AdoptedModel,
            permission_policy: PermissionPolicy,
        }
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Request<'a> {
            cwd: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            agent_id: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            model: Option<&'a SelectedModel>,
        }
        let mut config = Self::preview_catalog(rpc).await?;
        let requested = options
            .iter()
            .find(|o| o.config_id.0.as_ref() == "model")
            .and_then(|o| o.value.as_id());
        let model = requested.and_then(|id| config.v2_model(&id.0));
        let args = crate::gateway::encode_native(Request {
            cwd,
            agent_id: agent,
            model: model.as_ref(),
        })?;
        let preview: Preview = rpc.typed("session.model.preview", args).await?;
        let selected = Configuration::from(preview.selection);
        crate::auth::ensure(rpc, catalog_provider(&selected), managed).await?;
        let mut policy = Self::mode_supported(rpc).then_some(preview.permission_policy);
        config.model = Some(selected);
        config.preset = policy.as_ref().map(|p| p.preset);
        let mut initial = Initial {
            model: model.or_else(|| requested.and_then(|id| config.v2_model(&id.0))),
            ..Initial::default()
        };
        let efforts = config.effort(true).map(|(values, _)| values);
        for option in options {
            let Some(value) = option.value.as_id() else {
                continue;
            };
            let value = value.0.as_ref();
            match option.config_id.0.as_ref() {
                "mode" if MODES.contains(&value) => {
                    if let Some(mut policy) = policy.take() {
                        policy.preset = serde_json::from_value(json!(value))
                            .map_err(|_| Error::invalid_params())?;
                        initial.permission_policy = Some(InitialPolicy::Full(policy));
                    }
                }
                "model" if initial.model.is_some() => {
                    initial.model_preferences.reasoning_effort = None
                }
                "effort"
                    if efforts
                        .as_ref()
                        .is_some_and(|values| values.iter().any(|v| v == value)) =>
                {
                    initial.model_preferences.reasoning_effort = if value == PROVIDER_DEFAULT {
                        rpc.supports("session.create.clearModelPreferences")
                            .then_some(PreferenceUpdate::CLEAR)
                    } else {
                        Some(PreferenceUpdate::Value(value.to_owned()))
                    };
                }
                _ => {}
            }
        }
        Ok((config, initial))
    }

    pub(crate) async fn saved(
        rpc: &Rpc,
        cwd: &str,
        session_id: &str,
    ) -> Result<(Self, String), Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Request<'a> {
            cwd: &'a str,
            session_id: &'a str,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Saved {
            agent_id: String,
            #[serde(flatten)]
            selection: dim_client::wire::AdoptedModel,
            permission_policy: PermissionPolicy,
        }
        let args = crate::gateway::encode_native(Request { cwd, session_id })?;
        let saved: Saved = rpc
            .typed("session.model.preview", args)
            .await
            .map_err(|error| {
                match error
                    .data
                    .as_ref()
                    .and_then(|data| data["nativeAppError"].as_str())
                {
                    Some("session_closed") => {
                        v2::Error::session_not_found(session_id.to_owned()).into()
                    }
                    Some("session_invalid_input") => Error::invalid_params(),
                    _ => error,
                }
            })?;
        let mut config = Self::preview_catalog(rpc).await?;
        config.model = Some(saved.selection.into());
        config.preset = Self::mode_supported(rpc).then_some(saved.permission_policy.preset);
        Ok((config, saved.agent_id))
    }

    pub(crate) async fn recover_model(
        rpc: &Rpc,
        id: &str,
        cwd: Option<&str>,
        value: &str,
        v2: bool,
    ) -> Result<Self, Error> {
        let branch = if rpc.supports("session.branches") {
            let directory: dim_client::wire::BranchDirectory = rpc
                .typed("session.branches", json!({"sessionId":id}))
                .await?;
            directory
                .default_branch_id
                .unwrap_or_else(|| ROOT_BRANCH_ID.to_owned())
        } else {
            ROOT_BRANCH_ID.to_owned()
        };
        let mut config = Self::read(rpc, id, &branch, None).await?;
        let model = if v2 {
            config.v2_model(value)
        } else {
            SelectedModel::find(&config.models, value)
        }
        .ok_or_else(Error::invalid_params)?;
        if let Some(cwd) = cwd
            && rpc.supports("session.model.preview")
        {
            #[derive(Serialize)]
            #[serde(rename_all = "camelCase")]
            struct Preview<'a> {
                cwd: &'a str,
                model: &'a SelectedModel,
            }
            let args = crate::gateway::encode_native(Preview { cwd, model: &model })?;
            rpc.call("session.model.preview", args).await?;
        }
        let root = Self::update_model(rpc, id, ROOT_BRANCH_ID, &model, true).await;
        if branch == ROOT_BRANCH_ID {
            root?;
        } else {
            let line = Self::update_model(rpc, id, &branch, &model, true).await;
            match (root, line) {
                (Ok(_), Ok(_)) => {}
                (Ok(_), Err(error)) | (Err(error), Ok(_))
                    if error.data.as_ref().is_some_and(|data| {
                        data["nativeAppError"] == "provider_route_not_expired"
                    }) => {}
                (Err(error), _) => return Err(error),
                (_, Err(error)) => return Err(error),
            }
        }
        let (_, current) = adopted(rpc, id, &branch, None).await?;
        config.model = Some(current.ok_or_else(Error::internal_error)?);
        Ok(config)
    }

    async fn update_model(
        rpc: &Rpc,
        id: &str,
        branch: &str,
        model: &SelectedModel,
        require_expired_route: bool,
    ) -> Result<ModelUpdate, Error> {
        #[derive(Deserialize)]
        struct Adopted {
            model: ModelId,
            outcome: String,
        }
        #[derive(serde::Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Select<'a> {
            session_id: &'a str,
            branch_id: &'a str,
            provider_id: &'a str,
            model_id: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            require_expired_route: Option<bool>,
        }
        let params = serde_json::to_value(Select {
            session_id: id,
            branch_id: branch,
            provider_id: &model.provider,
            model_id: &model.model_id,
            require_expired_route: require_expired_route.then_some(true),
        })
        .map_err(|_| Error::internal_error())?;
        let result: Adopted = rpc.typed("session.model.update", params).await?;
        if !matches!(result.outcome.as_str(), "adopted" | "unchanged") {
            return Err(Error::internal_error());
        }
        Ok(ModelUpdate {
            catalog_provider: model.provider.clone(),
            model: result.model,
            unchanged: result.outcome == "unchanged",
        })
    }

    pub(crate) async fn set(
        mut self,
        rpc: &Rpc,
        id: &str,
        branch: &str,
        key: &str,
        value: &str,
        v2: bool,
    ) -> Result<UpdatedConfig, Error> {
        let mut model_through = None;
        match key {
            "mode" if self.preset.is_some() && MODES.contains(&value) => {
                let current = permission(rpc, id, branch).await?;
                let mut policy = current.policy;
                policy.preset =
                    serde_json::from_value(json!(value)).map_err(|_| Error::invalid_params())?;
                rpc.call("session.permission.update",json!({"sessionId":id,"branchId":branch,"expectedVersion":current.version,"policy":policy})).await?;
                self.preset = Some(permission(rpc, id, branch).await?.policy.preset);
            }
            "effort" => {
                #[derive(Deserialize)]
                struct Adopted {
                    outcome: String,
                }
                let Some((values, _)) = self.effort(v2) else {
                    return Err(Error::invalid_params());
                };
                let patch = if value == PROVIDER_DEFAULT {
                    json!({"action":"clear"})
                } else if values.iter().any(|choice| choice == value) {
                    json!(value)
                } else {
                    return Err(Error::invalid_params());
                };
                let result: Adopted = rpc
                    .typed(
                        "session.model.update",
                        json!({"sessionId":id,"branchId":branch,"modelPreferences":{"reasoningEffort":patch}}),
                    )
                    .await?;
                if !matches!(result.outcome.as_str(), "adopted" | "unchanged") {
                    return Err(Error::internal_error());
                }
                if result.outcome == "adopted" && rpc.supports("session.model.get") {
                    let (through, current) = adopted(rpc, id, branch, None).await?;
                    if let Some(current) = current {
                        self.model = Some(current);
                        model_through = Some(through);
                    }
                }
            }
            "model" => {
                let model = if v2 {
                    self.v2_model(value)
                } else {
                    SelectedModel::find(&self.models, value)
                }
                .ok_or_else(Error::invalid_params)?;
                let updated = Self::update_model(rpc, id, branch, &model, false).await?;
                let kept = updated.unchanged
                    && self.model.as_ref().is_some_and(|current| {
                        current.provider_id == updated.model.provider_id
                            && current.model_id == updated.model.model_id
                            && catalog_provider(current) == updated.catalog_provider
                            && (current.capability_snapshot.is_some()
                                || !rpc.supports("session.model.get"))
                    });
                if !kept {
                    let current = if rpc.supports("session.model.get") {
                        let (through, current) = adopted(rpc, id, branch, None).await?;
                        if current.is_some() {
                            model_through = Some(through);
                        }
                        current
                    } else {
                        None
                    };
                    if let Some(current) = current {
                        self.model = Some(current);
                    } else if !updated.unchanged
                        || !self.model.as_ref().is_some_and(|current| {
                            current.provider_id == updated.model.provider_id
                                && current.model_id == updated.model.model_id
                        })
                    {
                        self.model = Some(Configuration {
                            catalog_provider_id: (updated.catalog_provider
                                != updated.model.provider_id)
                                .then_some(updated.catalog_provider),
                            provider_id: updated.model.provider_id,
                            model_id: updated.model.model_id,
                            capability_snapshot: None,
                            model_preferences: None,
                            auto_compact_window: None,
                            auto_compact_window_explicit: false,
                        });
                    }
                }
                self.models = models(rpc).await?;
            }
            _ => return Err(Error::invalid_params()),
        }
        Ok(UpdatedConfig {
            config: self,
            model_through,
        })
    }
}
