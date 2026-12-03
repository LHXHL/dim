//! The `prompts` Settings source: user overrides of the built-in model-facing
//! policy texts ([prompt overrides](../../../docs/design/appserver/prompt-overrides.md)).
//!
//! The App Server owns the document because it owns Settings; each capability
//! owns its text and reads only its field through the host port it declares.
//! The factory configuration of every owner outranks this setting, so a
//! candidate assembly keeps the text it was built with.
use crate::settings::{Settings, SettingsScope, SourceDeclaration};
use dim_agent_capabilities::{
    host::{CancelledFn, HostError, HostFuture, call_until_cancelled},
    prompt_sources::BasePromptSettings,
    skills::SkillsInstructionsSettings,
    summary_strategy::SummaryPromptSettings,
};
use dim_agent_runtime::{Names, PublicService};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub const SOURCE: &str = "prompts";

/// The user document. Its fields are independent: a missing one keeps that
/// text's built-in value.
#[derive(Debug, Default, Deserialize)]
struct PromptDocument {
    #[serde(default)]
    base: Option<String>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    skills: Option<String>,
}

pub struct Storage {
    settings: Arc<Settings>,
}

impl Storage {
    async fn read(&self, cancel: &CancellationToken) -> Result<PromptDocument, HostError> {
        let snapshot =
            crate::settings::read_declared(&self.settings, SOURCE, SettingsScope::User, cancel)
                .await
                .map_err(|error| HostError::failed(format!("prompts settings: {error}")))?;
        serde_json::from_value(snapshot.document)
            .map_err(|error| HostError::failed(format!("prompts settings: {error}")))
    }
}

impl BasePromptSettings for Storage {
    fn base(&self, cancel: CancellationToken) -> HostFuture<'_, Option<Arc<str>>> {
        Box::pin(async move { Ok(self.read(&cancel).await?.base.map(Arc::from)) })
    }
}

impl SkillsInstructionsSettings for Storage {
    fn instructions(&self, cancel: CancellationToken) -> HostFuture<'_, Option<Arc<str>>> {
        Box::pin(async move { Ok(self.read(&cancel).await?.skills.map(Arc::from)) })
    }
}

impl SummaryPromptSettings for Storage {
    fn system_prompt(&self, cancel: CancellationToken) -> HostFuture<'_, Option<Arc<str>>> {
        Box::pin(async move { Ok(self.read(&cancel).await?.summary.map(Arc::from)) })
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
            crate::settings::register_declared(
                &settings,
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
            let storage = Arc::new(Storage { settings });
            ctx.provide_at::<dyn BasePromptSettings>(Key::of(), storage.clone())?;
            ctx.provide_at::<dyn SkillsInstructionsSettings>(Key::of(), storage.clone())?;
            ctx.provide_at::<dyn SummaryPromptSettings>(Key::of(), storage)?;
            Ok(Effect::Done)
        })
    }
}

/// The `read` reply: the text in force, or none when the user set no
/// override for it.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PromptText {
    pub text: Option<String>,
}

/// What `promptSettings` fails with: `{code, message}`.
#[derive(Debug, serde::Serialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum PromptSettingsError {
    #[error("{message}")]
    Failed { message: String },
}

impl PublicService for Storage {}

#[rutis::service(name = "promptSettings")]
impl Storage {
    /// The user's replacement of `dim/base`, when set.
    pub async fn base(
        &self,
        cancelled: CancelledFn,
    ) -> std::result::Result<PromptText, PromptSettingsError> {
        let cancel = CancellationToken::new();
        let text = call_until_cancelled(cancelled, cancel.clone(), async {
            self.read(&cancel)
                .await
                .map(|document| document.base)
                .map_err(|error| PromptSettingsError::Failed {
                    message: error.to_string(),
                })
        })
        .await?;
        Ok(PromptText { text })
    }

    /// The user's replacement of the compaction summary prompt, when set.
    pub async fn summary(
        &self,
        cancelled: CancelledFn,
    ) -> std::result::Result<PromptText, PromptSettingsError> {
        let cancel = CancellationToken::new();
        let text = call_until_cancelled(cancelled, cancel.clone(), async {
            self.read(&cancel)
                .await
                .map(|document| document.summary)
                .map_err(|error| PromptSettingsError::Failed {
                    message: error.to_string(),
                })
        })
        .await?;
        Ok(PromptText { text })
    }

    /// The user's replacement of the Skills instructions, when set.
    pub async fn skills(
        &self,
        cancelled: CancelledFn,
    ) -> std::result::Result<PromptText, PromptSettingsError> {
        let cancel = CancellationToken::new();
        let text = call_until_cancelled(cancelled, cancel.clone(), async {
            self.read(&cancel)
                .await
                .map(|document| document.skills)
                .map_err(|error| PromptSettingsError::Failed {
                    message: error.to_string(),
                })
        })
        .await?;
        Ok(PromptText { text })
    }
}
