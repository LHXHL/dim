use crate::settings::{Settings, SourceDeclaration};
pub use dim_agent_capabilities::context::compaction_settings::COMPACTION_SOURCE;
use dim_agent_capabilities::context::compaction_settings::CompactionSettingsBinding;
use dim_agent_runtime::Names;
use dim_agent_types::compaction_settings::{COMPACTION_WINDOW_RULE, CompactionSettings};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde_json::json;

fn check(document: &serde_json::Value) -> Result<(), &'static str> {
    serde_json::from_value::<CompactionSettings>(document.clone())
        .map(|_| ())
        .map_err(|_| COMPACTION_WINDOW_RULE)
}

pub struct CompactionSettingsPlugin {
    settings: Key<Settings>,
    binding: CompactionSettingsBinding,
}

impl CompactionSettingsPlugin {
    pub fn new(names: &Names<'_>, binding: CompactionSettingsBinding) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
            binding,
        })
    }
}

impl DynPlugin for CompactionSettingsPlugin {
    fn name(&self) -> &str {
        "CompactionSettings"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.settings.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            let source = crate::settings::register_declared_checked(
                &settings,
                ctx,
                SourceDeclaration {
                    source: COMPACTION_SOURCE.into(),
                    user_file: "compaction.json".into(),
                    project_file: None,
                    schema: json!({
                        "type": "object",
                        "properties": {
                            "default": {"default": "auto"},
                            "models": {"type": "object", "default": {}}
                        }
                    }),
                    user_only: Vec::new(),
                },
                check,
            )?;
            self.binding.set(settings, source);
            let binding = self.binding.clone();
            Ok(Effect::Disposer(Box::new(move || {
                binding.clear();
                Ok(())
            })))
        })
    }
}
