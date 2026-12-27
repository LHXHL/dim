use crate::settings::{
    ReadSettings, Settings, SettingsChanged, SettingsScope, SourceDeclaration, SourceId,
    settings_changes,
};
use dim_agent_aimux::ModelIdentity;
use dim_agent_capabilities::host::cancelled_on;
use dim_agent_runtime::Names;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, ErrorKind, Key, TypeKey};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

const SOURCE: &str = "provider";
const USER_FILE: &str = "provider.json";

fn source_declaration() -> SourceDeclaration {
    SourceDeclaration {
        source: SOURCE.into(),
        user_file: USER_FILE.into(),
        project_file: None,
        schema: json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "userAgent": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": 512,
                    "pattern": "^[ -~]+$"
                }
            }
        }),
        user_only: vec!["/userAgent".into()],
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Document {
    #[serde(default)]
    user_agent: Option<String>,
}

pub struct ProviderSettingsPlugin {
    settings: Key<Settings>,
    identity: ModelIdentity,
    order: Arc<Mutex<()>>,
}

impl ProviderSettingsPlugin {
    pub fn new(names: &Names<'_>, identity: ModelIdentity) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
            identity,
            order: Arc::new(Mutex::new(())),
        })
    }
}

impl DynPlugin for ProviderSettingsPlugin {
    fn name(&self) -> &str {
        "ProviderSettings"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.settings.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            let identity = self.identity.clone();
            let source = settings.register(ctx, source_declaration())?;
            if let Err(error) = apply(&settings, &source, &identity, &self.order).await {
                return Err(rutis::Error::from(ErrorKind::PluginFailed(error)));
            }
            if let Err(error) = ctx.effect(|| {
                let identity = identity.clone();
                async move {
                    identity.set_configured(None);
                    Ok(())
                }
            }) {
                identity.set_configured(None);
                return Err(error);
            }
            let settings = settings.clone();
            let identity = identity.clone();
            let order = self.order.clone();
            ctx.listen::<SettingsChanged>()
                .name(settings_changes(SOURCE))
                .on(move |_, _| {
                    let settings = settings.clone();
                    let source = source.clone();
                    let identity = identity.clone();
                    let order = order.clone();
                    async move {
                        if let Err(error) = apply(&settings, &source, &identity, &order).await {
                            tracing::warn!(%error, "the model request User-Agent was not updated");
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
    identity: &ModelIdentity,
    order: &Mutex<()>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let _order = order.lock().await;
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
    identity.set_configured(document.user_agent);
    Ok(())
}
