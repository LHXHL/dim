use crate::rpc::Rpc;
use agent_client_protocol::{Error, schema::v1 as acp};
use dim_agent_types::{
    ModelId, ModelReasoning, PermissionPolicy, PermissionPreset, ROOT_BRANCH_ID,
};
use dim_client::wire::{AdoptedConfiguration, Configuration, Event, EventContent};
use serde::Deserialize;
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
    pub provider: String,
    pub id: String,
    pub name: String,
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
struct ModelUpdate {
    catalog_provider: String,
    model: ModelId,
    unchanged: bool,
}
#[derive(Default, Clone)]
pub(crate) struct Config {
    pub methods: HashSet<String>,
    pub usage_providers: HashSet<String>,
    pub policy: Option<Policy>,
    pub model: Option<Configuration>,
    pub models: Vec<Model>,
    pub catalog: bool,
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
    choices.retain(|choice| counts[&choice.id] == 1);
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
            config.policy = Some(
                rpc.typed(
                    "session.permission.get",
                    json!({"sessionId":id,"branchId":branch}),
                )
                .await?,
            );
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
                if let Some(policy) = &mut self.policy {
                    policy.policy = data.policy.clone();
                }
            }
            _ => {}
        }
    }

    pub(crate) fn response(&self) -> ConfigResponse {
        let modes = self.policy.as_ref().map(|policy| {
            acp::SessionModeState::new(
                mode(policy.policy.preset),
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
        self.models.iter().filter_map(|model| {
            model
                .efforts
                .as_deref()
                .map(|efforts| (model.id.as_str(), efforts))
        })
    }

    pub(crate) fn options(&self) -> Vec<acp::SessionConfigOption> {
        fn choice(value: &str, name: &str) -> acp::SessionConfigSelectOption {
            acp::SessionConfigSelectOption::new(value.to_owned(), name.to_owned())
        }
        fn select(
            id: &str,
            name: &str,
            category: acp::SessionConfigOptionCategory,
            current: &str,
            choices: Vec<acp::SessionConfigSelectOption>,
        ) -> acp::SessionConfigOption {
            acp::SessionConfigOption::select(
                id.to_owned(),
                name.to_owned(),
                current.to_owned(),
                choices,
            )
            .category(category)
        }
        let mut options = Vec::new();
        if let Some(policy) = &self.policy {
            options.push(select(
                "mode",
                "Permission mode",
                acp::SessionConfigOptionCategory::Mode,
                mode(policy.policy.preset),
                MODES.iter().map(|mode| choice(mode, mode)).collect(),
            ));
        }
        if let Some(current) = &self.model
            && self.models.iter().any(|model| {
                model.id == current.model_id
                    && model.provider
                        == current
                            .catalog_provider_id
                            .as_deref()
                            .unwrap_or(&current.provider_id)
            })
        {
            options.push(select(
                "model",
                "Model",
                acp::SessionConfigOptionCategory::Model,
                &current.model_id,
                self.models
                    .iter()
                    .map(|model| choice(&model.id, &model.name))
                    .collect(),
            ));
        }
        if let Some((mut values, current)) = self.effort() {
            let current = current.unwrap_or(PROVIDER_DEFAULT);
            if !values.iter().any(|value| value == current) {
                values.push(current.to_owned());
            }
            options.push(select(
                "effort",
                "Reasoning effort",
                acp::SessionConfigOptionCategory::ThoughtLevel,
                current,
                values.iter().map(|value| choice(value, value)).collect(),
            ));
        }
        options
    }

    fn effort(&self) -> Option<(Vec<String>, Option<&str>)> {
        let current = self.model.as_ref()?;
        if !self.catalog {
            return None;
        }
        let snapshot = current.capability_snapshot.as_ref()?;
        let values = effort_values(snapshot.capabilities.reasoning, snapshot.reasoning.as_ref())?;
        if values.is_empty() {
            return None;
        }
        let adopted = current
            .model_preferences
            .as_ref()
            .and_then(|preferences| preferences.reasoning_effort.as_deref());
        Some((values, adopted))
    }

    pub(crate) async fn recover_model(rpc: &Rpc, id: &str, value: &str) -> Result<Self, Error> {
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
        let root = config.set_model(rpc, id, ROOT_BRANCH_ID, value, true).await;
        if branch == ROOT_BRANCH_ID {
            root?;
        } else {
            let line = config.set_model(rpc, id, &branch, value, true).await;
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

    async fn set_model(
        &self,
        rpc: &Rpc,
        id: &str,
        branch: &str,
        value: &str,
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
        let model = self
            .models
            .iter()
            .find(|model| model.id == value)
            .ok_or_else(Error::invalid_params)?;
        let params = serde_json::to_value(Select {
            session_id: id,
            branch_id: branch,
            provider_id: &model.provider,
            model_id: &model.id,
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
    ) -> Result<UpdatedConfig, Error> {
        let mut model_through = None;
        match key {
            "mode" if self.policy.is_some() && MODES.contains(&value) => {
                let current: Policy = rpc
                    .typed(
                        "session.permission.get",
                        json!({"sessionId":id,"branchId":branch}),
                    )
                    .await?;
                let mut policy = current.policy;
                policy.preset =
                    serde_json::from_value(json!(value)).map_err(|_| Error::invalid_params())?;
                rpc.call("session.permission.update",json!({"sessionId":id,"branchId":branch,"expectedVersion":current.version,"policy":policy})).await?;
                self.policy = Some(
                    rpc.typed(
                        "session.permission.get",
                        json!({"sessionId":id,"branchId":branch}),
                    )
                    .await?,
                );
            }
            "effort" => {
                #[derive(Deserialize)]
                struct Adopted {
                    outcome: String,
                }
                let Some((values, _)) = self.effort() else {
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
                let updated = self.set_model(rpc, id, branch, value, false).await?;
                let kept = updated.unchanged
                    && self.model.as_ref().is_some_and(|current| {
                        current.provider_id == updated.model.provider_id
                            && current.model_id == updated.model.model_id
                            && current
                                .catalog_provider_id
                                .as_deref()
                                .unwrap_or(&current.provider_id)
                                == updated.catalog_provider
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
