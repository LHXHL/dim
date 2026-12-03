//! The `compaction` Settings source (#2235 PR 1b).
//!
//! The source is a declared Settings document (`compaction.json`, user scope
//! only) carrying the default compaction window and the per-model overrides.
//! The App Server owns the source; the model stacks read it through the port
//! this row publishes into the process's cell on every preparation
//! ([ContextCompaction](../../../docs/design/plugins/ContextCompaction.md)).
//! The document shape, the selection order, the soft cap and the shaping
//! floor are shared with the client in
//! [`dim_agent_types::compaction_settings`]; the row adds the write
//! boundary's schema and the wiring.

use crate::settings::{Settings, SettingsScope, SourceDeclaration};
use dim_agent_capabilities::compaction_settings::{
    CompactionSettingsCell, CompactionSettingsError, CompactionSettingsHost,
};
use dim_agent_runtime::Names;
use dim_agent_types::compaction_settings::{COMPACTION_WINDOW_RULE, CompactionSettings};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde_json::json;
use std::sync::Arc;

/// The source's name in `settings.sources` (#2235 PR 1b).
pub const COMPACTION_SOURCE: &str = "compaction";

/// The write boundary validates with the typed reader's own decode (#2235
/// PR 1b, zerob13's review): the schema carries shape and defaults for
/// introspection, and this owner check is the only rule a candidate or an
/// import is judged by, so an accepted write is always one the model stacks
/// read back. A float such as `400000.0` the reader's strict integer decode
/// rejects can no longer poison every model's read.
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
            crate::settings::register_declared_checked(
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
                    Box::pin(async move {
                        let snapshot = crate::settings::read_declared(
                            &settings,
                            COMPACTION_SOURCE,
                            SettingsScope::User,
                            &cancel,
                        )
                        .await
                        .map_err(|error| match error {
                            crate::settings::SettingsError::Cancelled => {
                                CompactionSettingsError::Cancelled
                            }
                            _ => CompactionSettingsError::Storage,
                        })?;
                        serde_json::from_value::<CompactionSettings>(snapshot.document)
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
