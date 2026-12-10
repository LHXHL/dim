use crate::settings::{
    ReadSettings, Settings, SettingsFaceError, SettingsScope, SourceDeclaration,
};
use dim_agent_capabilities::compaction_settings::{
    CompactionSettingsCell, CompactionSettingsError, CompactionSettingsHost,
};
use dim_agent_capabilities::host::cancelled_on;
use dim_agent_runtime::Names;
use dim_agent_types::compaction_settings::{COMPACTION_WINDOW_RULE, CompactionSettings};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde_json::json;
use std::sync::Arc;

pub const COMPACTION_SOURCE: &str = "compaction";

fn check(document: &serde_json::Value) -> Result<(), &'static str> {
    serde_json::from_value::<CompactionSettings>(document.clone())
        .map(|_| ())
        .map_err(|_| COMPACTION_WINDOW_RULE)
}

pub struct CompactionSettingsPlugin {
    settings: Key<Settings>,
    cell: CompactionSettingsCell,
}

impl CompactionSettingsPlugin {
    pub fn new(names: &Names<'_>, cell: CompactionSettingsCell) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
            cell,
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
            self.cell
                .set(CompactionSettingsHost(Arc::new(move |cancel| {
                    let settings = settings.clone();
                    let source = source.clone();
                    Box::pin(async move {
                        let document = settings
                            .read(
                                ReadSettings {
                                    source,
                                    scope: SettingsScope::User,
                                },
                                cancelled_on(&cancel),
                            )
                            .await
                            .map_err(|error| match error {
                                SettingsFaceError::Cancelled => CompactionSettingsError::Cancelled,
                                _ => CompactionSettingsError::Storage,
                            })?;
                        serde_json::from_value::<CompactionSettings>(document)
                            .map_err(|_| CompactionSettingsError::Storage)
                    })
                })));
            let cell = self.cell.clone();
            Ok(Effect::Disposer(Box::new(move || {
                cell.clear();
                Ok(())
            })))
        })
    }
}
