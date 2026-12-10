use crate::settings::{
    ReadSettings, Settings, SettingsFaceError, SettingsScope, SourceDeclaration, SourceId,
};
use dim_agent_capabilities::host::{HostError, HostFuture, cancelled_on};
use dim_agent_capabilities::prompt_suggestion::{
    PromptSuggestionConfig, PromptSuggestionSettings, PromptSuggestionSettingsRead, SOURCE,
};
use dim_agent_runtime::Names;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde_json::json;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

struct PromptSuggestionSettingsOwner {
    settings: Arc<Settings>,
    source: SourceId,
}

impl PromptSuggestionSettingsRead for PromptSuggestionSettingsOwner {
    fn read(&self, cancel: CancellationToken) -> HostFuture<'_, PromptSuggestionConfig> {
        Box::pin(async move {
            let document = self
                .settings
                .read(
                    ReadSettings {
                        source: self.source.clone(),
                        scope: SettingsScope::User,
                    },
                    cancelled_on(&cancel),
                )
                .await
                .map_err(|error| match error {
                    SettingsFaceError::Cancelled => HostError::Cancelled(error.to_string()),
                    error => HostError::failed(error.to_string()),
                })?;
            serde_json::from_value(document).map_err(|error| HostError::failed(error.to_string()))
        })
    }
}

pub struct PromptSuggestionSettingsPlugin {
    settings: Key<Settings>,
}

impl PromptSuggestionSettingsPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
        })
    }
}

impl DynPlugin for PromptSuggestionSettingsPlugin {
    fn name(&self) -> &str {
        "PromptSuggestionSettings"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.settings.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            let source = settings.register(
                ctx,
                SourceDeclaration {
                    source: SOURCE.into(),
                    user_file: "prompt-suggestion.json".into(),
                    project_file: None,
                    schema: json!({
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "enabled": { "type": "boolean", "default": false },
                            "maxChars": {
                                "type": "integer",
                                "minimum": 10,
                                "maximum": 200,
                                "default": 80
                            }
                        }
                    }),
                    user_only: Vec::new(),
                },
            )?;
            let owner = Arc::new(PromptSuggestionSettingsOwner { settings, source });
            ctx.provide_as::<PromptSuggestionSettings>(Arc::new(PromptSuggestionSettings::new(
                owner,
            )))?;
            Ok(Effect::Done)
        })
    }
}
