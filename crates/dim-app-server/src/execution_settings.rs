use crate::methods::ManagementMethods;
use crate::protocol::Empty;
use crate::settings::{
    ReadSettings, Settings, SettingsFaceError, SettingsScope, SourceDeclaration, SourceId,
};
use dim_agent_capabilities::execution_settings::{
    ExecutionSettings, ExecutionSettingsRead, SOURCE, Switches,
};
use dim_agent_capabilities::host::{HostError, HostFuture, cancelled_on};
use dim_agent_capabilities::host_platform::{HostPlatform, SandboxBackend};
use dim_agent_capabilities::methods::{Interruption, MethodCall, MethodDecl, params, reply};
use dim_agent_runtime::{Names, PartRegistry};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde_json::json;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub struct ExecutionSettingsPlugin {
    settings: Key<Settings>,
    parts: Key<PartRegistry>,
}

impl ExecutionSettingsPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
            parts: names.key()?,
        })
    }
}

impl DynPlugin for ExecutionSettingsPlugin {
    fn name(&self) -> &str {
        "ExecutionSettings"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.settings.erase(), self.parts.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            let parts = ctx.require_at(&self.parts)?;
            let source = settings.register(
                ctx,
                SourceDeclaration {
                    source: SOURCE.into(),
                    user_file: "execution.json".into(),
                    project_file: None,
                    schema: json!({
                        "type": "object",
                        "properties": {
                            "sandbox": {"type": "boolean", "default": true},
                            "network": {"type": "boolean", "default": true},
                            "strict": {"type": "boolean", "default": false},
                            "env": {
                                "type": "array",
                                "items": {
                                    "type": "string",
                                    "pattern": "^[A-Za-z_][A-Za-z0-9_]*$"
                                },
                                "uniqueItems": true
                            }
                        },
                        "additionalProperties": false
                    }),
                    user_only: Vec::new(),
                },
            )?;
            let owner = Arc::new(ExecutionSettingsOwner {
                settings: settings.clone(),
                source,
            });
            ctx.provide_as::<ExecutionSettings>(Arc::new(ExecutionSettings::new(owner)))?;
            dim_agent_capabilities::execution_settings::prompt::register_parts(ctx, &parts)?;
            Ok(Effect::Done)
        })
    }
}

struct ExecutionSettingsOwner {
    settings: Arc<Settings>,
    source: SourceId,
}

impl ExecutionSettingsRead for ExecutionSettingsOwner {
    fn read(&self, cancel: CancellationToken) -> HostFuture<'_, Switches> {
        Box::pin(async move {
            let document = self
                .settings
                .read(
                    ReadSettings {
                        source: self.source.clone(),
                        scope: SettingsScope::User,
                    },
                    cancelled_on(&cancel),
                )
                .await
                .map_err(|error| match error {
                    SettingsFaceError::Cancelled => HostError::Cancelled(error.to_string()),
                    error => HostError::failed(error.to_string()),
                })?;
            serde_json::from_value(document).map_err(|error| HostError::failed(error.to_string()))
        })
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct BackendView {
    available: bool,
    strict_workspace: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    write_only: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
}

pub struct ExecutionBackendPlugin {
    platform: Key<HostPlatform>,
    methods: Key<ManagementMethods>,
}

impl ExecutionBackendPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            platform: names.key()?,
            methods: names.key()?,
        })
    }
}

impl DynPlugin for ExecutionBackendPlugin {
    fn name(&self) -> &str {
        "ExecutionBackend"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.platform.erase(), self.methods.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let platform = ctx.require_at(&self.platform)?;
            let methods = ctx.require_at(&self.methods)?;
            ManagementMethods::register_handler(
                &methods,
                ctx,
                "host.execution",
                vec![MethodDecl::new(
                    "host.execution.backend",
                    false,
                    Interruption::Report,
                )],
                Arc::new(move |call, _, _| {
                    let MethodCall {
                        method,
                        params: value,
                        ..
                    } = call;
                    let platform = platform.clone();
                    Box::pin(async move {
                        match method.as_str() {
                            "host.execution.backend" => {
                                let _: Empty = params(value)?;
                                let (available, write_only, reason) =
                                    match platform.sandbox_backend() {
                                        SandboxBackend::Available => (true, false, None),
                                        SandboxBackend::WriteOnly { reason } => {
                                            (true, true, Some(reason))
                                        }
                                        SandboxBackend::Unavailable { reason } => {
                                            (false, false, Some(reason))
                                        }
                                    };
                                reply(BackendView {
                                    available,
                                    strict_workspace: platform.has_strict_boundary(),
                                    write_only,
                                    reason,
                                })
                            }
                            _ => unreachable!("registered execution backend management method"),
                        }
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}
