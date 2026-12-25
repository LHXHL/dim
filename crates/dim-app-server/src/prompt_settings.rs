use crate::settings::{
    ReadSettings, Settings, SettingsFaceError, SettingsScope, SourceDeclaration, SourceId,
};
use dim_agent_capabilities::{
    host::{HostError, HostFuture, cancelled_on},
    prompt_settings::{PromptSettings, PromptSettingsRead, PromptTexts},
};
use dim_agent_runtime::Names;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub const SOURCE: &str = "prompts";

#[derive(Debug, Default, Deserialize)]
struct PromptDocument {
    #[serde(default)]
    base: Option<String>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    skills: Option<String>,
}

struct Storage {
    settings: Arc<Settings>,
    source: SourceId,
}

impl Storage {
    async fn read(&self, cancel: &CancellationToken) -> Result<PromptDocument, HostError> {
        let document = self
            .settings
            .read(
                ReadSettings {
                    source: self.source.clone(),
                    scope: SettingsScope::User,
                },
                cancelled_on(cancel),
            )
            .await
            .map_err(|error| match error {
                SettingsFaceError::Cancelled => {
                    HostError::Cancelled(format!("prompts settings: {error}"))
                }
                error => HostError::failed(format!("prompts settings: {error}")),
            })?;
        serde_json::from_value(document)
            .map_err(|error| HostError::failed(format!("prompts settings: {error}")))
    }
}

impl PromptSettingsRead for Storage {
    fn texts(&self, cancel: CancellationToken) -> HostFuture<'_, PromptTexts> {
        Box::pin(async move {
            let document = self.read(&cancel).await?;
            Ok(PromptTexts {
                base: document.base,
                skills: document.skills,
            })
        })
    }
    fn base(&self, cancel: CancellationToken) -> HostFuture<'_, Option<String>> {
        Box::pin(async move { Ok(self.read(&cancel).await?.base) })
    }

    fn summary(&self, cancel: CancellationToken) -> HostFuture<'_, Option<String>> {
        Box::pin(async move { Ok(self.read(&cancel).await?.summary) })
    }

    fn skills(&self, cancel: CancellationToken) -> HostFuture<'_, Option<String>> {
        Box::pin(async move { Ok(self.read(&cancel).await?.skills) })
    }
}

pub struct PromptSettingsPlugin {
    settings: Key<Settings>,
}

impl PromptSettingsPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
        })
    }
}

impl DynPlugin for PromptSettingsPlugin {
    fn name(&self) -> &str {
        "PromptSettings"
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
                    user_file: "prompts.json".into(),
                    project_file: None,
                    schema: json!({
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "base": {
                                "type": "string",
                                "minLength": 1,
                                "pattern": "\\S",
                                "description": "Replaces the built-in dim/base identity and rules."
                            },
                            "summary": {
                                "type": "string",
                                "minLength": 1,
                                "pattern": "\\S",
                                "description": "Replaces the built-in compaction summary system prompt."
                            },
                            "skills": {
                                "type": "string",
                                "minLength": 1,
                                "pattern": "\\S",
                                "description": "Replaces the built-in Skills how-to-use instructions."
                            }
                        }
                    }),
                    user_only: vec!["/base".into(), "/summary".into(), "/skills".into()],
                },
            )?;
            let storage = Arc::new(Storage { settings, source });
            ctx.provide_as::<PromptSettings>(Arc::new(PromptSettings::new(storage)))?;
            Ok(Effect::Done)
        })
    }
}
