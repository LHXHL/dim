//! The `prompt-suggestion` Settings source.
//!
//! The source is a declared Settings document (`prompt-suggestion.json`, user
//! scope only) with the feature's switch and its length limit. The App Server
//! owns the source and serves it as `promptSuggestionSettings`;
//! PromptSuggestion's Session part reads the value through the
//! `PromptSuggestionSettingsRead` port at each decision
//! ([PromptSuggestion](../../../docs/design/plugins/PromptSuggestion.md)).
use crate::settings::{Settings, SettingsScope, SourceDeclaration};
use dim_agent_capabilities::host::{CancelledFn, HostError, HostFuture, call_until_cancelled};
use dim_agent_capabilities::prompt_suggestion::{
    PromptSuggestionSettings, PromptSuggestionSettingsError, PromptSuggestionSettingsRead, SOURCE,
};
use dim_agent_runtime::{Names, PublicService};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde_json::json;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// The owner of the `prompt-suggestion` source: the value on the wire and
/// through the port are the same read.
#[derive(Clone)]
pub struct PromptSuggestionSettingsOwner {
    settings: Arc<Settings>,
}

impl PromptSuggestionSettingsOwner {
    /// The document as the source holds it now, defaulted when a member is
    /// absent.
    async fn read_document(
        &self,
        cancel: &CancellationToken,
    ) -> Result<PromptSuggestionSettings, PromptSuggestionSettingsError> {
        let snapshot =
            crate::settings::read_declared(&self.settings, SOURCE, SettingsScope::User, cancel)
                .await
                .map_err(|error| PromptSuggestionSettingsError::Failed {
                    message: error.to_string(),
                })?;
        serde_json::from_value(snapshot.document).map_err(|error| {
            PromptSuggestionSettingsError::Failed {
                message: error.to_string(),
            }
        })
    }
}

impl PromptSuggestionSettingsRead for PromptSuggestionSettingsOwner {
    fn read(&self, cancel: CancellationToken) -> HostFuture<'_, PromptSuggestionSettings> {
        Box::pin(async move {
            self.read_document(&cancel)
                .await
                .map_err(|error| HostError::failed(error.to_string()))
        })
    }
}

impl PublicService for PromptSuggestionSettingsOwner {}

#[rutis::service(name = "promptSuggestionSettings")]
impl PromptSuggestionSettingsOwner {
    /// The feature's switch and length limit in force now.
    pub async fn read(
        &self,
        cancelled: CancelledFn,
    ) -> Result<PromptSuggestionSettings, PromptSuggestionSettingsError> {
        let cancel = CancellationToken::new();
        call_until_cancelled(cancelled, cancel.clone(), self.read_document(&cancel)).await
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
            crate::settings::register_declared(
                &settings,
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
            let owner = Arc::new(PromptSuggestionSettingsOwner {
                settings: settings.clone(),
            });
            ctx.provide_at::<dyn PromptSuggestionSettingsRead>(Key::of(), owner)?;
            Ok(Effect::Done)
        })
    }
}
