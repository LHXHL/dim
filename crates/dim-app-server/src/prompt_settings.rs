use crate::settings::{Settings, SourceDeclaration};
use dim_agent_capabilities::prompt::settings::PromptSettings;
use dim_agent_runtime::Names;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde_json::json;
use std::sync::Arc;

pub const SOURCE: &str = "prompts";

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
            ctx.provide_as::<PromptSettings>(Arc::new(PromptSettings::from_settings(
                settings, source,
            )))?;
            Ok(Effect::Done)
        })
    }
}
