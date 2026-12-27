use crate::settings::{Settings, SourceDeclaration};
use dim_agent_capabilities::agent_loop::prompt_suggestion::{PromptSuggestionSettings, SOURCE};
use dim_agent_runtime::Names;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde_json::json;
use std::sync::Arc;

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
                            },
                            "maxUnused": {
                                "type": "integer",
                                "minimum": 1,
                                "maximum": 100,
                                "default": 20
                            }
                        }
                    }),
                    user_only: Vec::new(),
                },
            )?;
            ctx.provide_as::<PromptSuggestionSettings>(Arc::new(
                PromptSuggestionSettings::from_settings(settings, source),
            ))?;
            Ok(Effect::Done)
        })
    }
}
