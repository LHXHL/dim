use crate::settings::{
    ReadSettings, Settings, SettingsChanged, SettingsScope, SourceDeclaration, SourceId,
    settings_changes,
};
use dim_agent_capabilities::{
    file_storage::{FileStorage, RootRef},
    host::cancelled_on,
};
use dim_agent_runtime::Names;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, ErrorKind, Key, TypeKey};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

const SOURCE: &str = "model-log";

fn source_declaration() -> SourceDeclaration {
    SourceDeclaration {
        source: SOURCE.into(),
        user_file: "model-log.json".into(),
        project_file: None,
        schema: json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "enabled": { "type": "boolean", "default": false }
            }
        }),
        user_only: Vec::new(),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Document {
    enabled: bool,
}

pub struct ModelLogPlugin {
    settings: Key<Settings>,
    files: Key<FileStorage>,
    home: usize,
    order: Arc<Mutex<()>>,
}

impl ModelLogPlugin {
    pub fn new(names: &Names<'_>, home: usize) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
            files: names.key()?,
            home,
            order: Arc::new(Mutex::new(())),
        })
    }
}

impl DynPlugin for ModelLogPlugin {
    fn name(&self) -> &str {
        "ModelLog"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.settings.erase(), self.files.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            let files = ctx.require_at(&self.files)?;
            let source = settings.register(ctx, source_declaration())?;
            if let Err(error) = apply(&settings, &source, &files, self.home, &self.order).await {
                return Err(rutis::Error::from(ErrorKind::PluginFailed(error)));
            }
            if let Err(error) = ctx.effect(|| async {
                let _ = dim_agent_aimux::recording::set_request_recording(None);
                Ok(())
            }) {
                let _ = dim_agent_aimux::recording::set_request_recording(None);
                return Err(error);
            }
            let settings = settings.clone();
            let files = files.clone();
            let order = self.order.clone();
            let home = self.home;
            ctx.listen::<SettingsChanged>()
                .name(settings_changes(SOURCE))
                .on(move |_, _| {
                    let settings = settings.clone();
                    let source = source.clone();
                    let files = files.clone();
                    let order = order.clone();
                    async move {
                        if let Err(error) = apply(&settings, &source, &files, home, &order).await {
                            tracing::warn!(%error, "model request recording was not updated");
                        }
                        Ok(None)
                    }
                })?;
            Ok(Effect::Done)
        })
    }
}

async fn apply(
    settings: &Settings,
    source: &SourceId,
    files: &FileStorage,
    home: usize,
    order: &Mutex<()>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let _order = order.lock().await;
    let root = files.root_path(RootRef { root: home }).await.map_err(
        |error| -> Box<dyn std::error::Error + Send + Sync> { error.to_string().into() },
    )?;
    let root = std::path::PathBuf::from(root.path);
    let cancel = CancellationToken::new();
    let value = settings
        .read(
            ReadSettings {
                source: source.clone(),
                scope: SettingsScope::User,
            },
            cancelled_on(&cancel),
        )
        .await?;
    let document: Document = serde_json::from_value(value)?;
    let directory = document.enabled.then(|| root.join("model-log"));
    dim_agent_aimux::recording::set_request_recording(directory.as_deref())?;
    Ok(())
}
