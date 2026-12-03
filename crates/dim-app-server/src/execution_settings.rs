//! Execution settings source and the read-only host port.
//!
//! The source is a declared Settings document (`execution.json`, user scope)
//! with the two switches. The App Server owns the source; HostPlatform reads
//! the port at process preparation.
use crate::methods::ManagementMethods;
use crate::protocol::Empty;
use crate::settings::{Settings, SettingsScope, SourceDeclaration};
use dim_agent_capabilities::execution_settings::{
    ExecutionSettingsError, ExecutionSettingsRead, SOURCE, Switches,
};
use dim_agent_capabilities::host::{CancelledFn, HostError, HostFuture, call_until_cancelled};
use dim_agent_capabilities::host_platform::{HostPlatform, SandboxBackend};
use dim_agent_capabilities::methods::{Interruption, MethodCall, MethodDecl, params, reply};
use dim_agent_runtime::PublicService;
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
            crate::settings::register_declared(
                &settings,
                ctx,
                SourceDeclaration {
                    source: SOURCE.into(),
                    user_file: "execution.json".into(),
                    project_file: None,
                    schema: json!({
                        "type": "object",
                        "properties": {
                            "sandbox": {"type": "boolean", "default": false},
                            "network": {"type": "boolean", "default": false}
                        },
                        "additionalProperties": false
                    }),
                    user_only: Vec::new(),
                },
            )?;
            let owner = Arc::new(ExecutionSettingsOwner {
                settings: settings.clone(),
            });
            ctx.provide_at::<dyn ExecutionSettingsRead>(Key::of(), owner)?;
            dim_agent_capabilities::execution_settings::prompt::register_parts(ctx, &parts)?;
            Ok(Effect::Done)
        })
    }
}

/// The owner of the `execution` source: the switches on the wire and through
/// the port are the same read.
#[derive(Clone)]
pub struct ExecutionSettingsOwner {
    settings: Arc<Settings>,
}

impl ExecutionSettingsOwner {
    async fn read_switches(
        &self,
        cancel: &CancellationToken,
    ) -> std::result::Result<Switches, ExecutionSettingsError> {
        let snapshot =
            crate::settings::read_declared(&self.settings, SOURCE, SettingsScope::User, cancel)
                .await
                .map_err(|error| ExecutionSettingsError::Failed {
                    message: error.to_string(),
                })?;
        serde_json::from_value(snapshot.document).map_err(|error| ExecutionSettingsError::Failed {
            message: error.to_string(),
        })
    }
}

impl ExecutionSettingsRead for ExecutionSettingsOwner {
    fn read(&self, cancel: CancellationToken) -> HostFuture<'_, Switches> {
        Box::pin(async move {
            self.read_switches(&cancel)
                .await
                .map_err(|error| HostError::failed(error.to_string()))
        })
    }
}

impl PublicService for ExecutionSettingsOwner {}

#[rutis::service(name = "executionSettings")]
impl ExecutionSettingsOwner {
    /// The switches in force now; a read that cannot produce the document
    /// fails process preparation rather than running unsandboxed.
    pub async fn read(
        &self,
        cancelled: CancelledFn,
    ) -> std::result::Result<Switches, ExecutionSettingsError> {
        let cancel = CancellationToken::new();
        call_until_cancelled(cancelled, cancel.clone(), self.read_switches(&cancel)).await
    }
}

#[derive(serde::Serialize)]
struct BackendView {
    available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
}

/// The read-only management surface HostPlatform's backend availability needs.
/// The switches themselves stay `settings.read`/`settings.update`.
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
            methods.register(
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
                                let (available, reason) = match platform.sandbox_backend() {
                                    SandboxBackend::Available => (true, None),
                                    SandboxBackend::Unavailable { reason } => (false, Some(reason)),
                                };
                                reply(BackendView { available, reason })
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
