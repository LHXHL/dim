use crate::methods::ManagementMethods;
use crate::protocol::Empty;
use crate::settings::{
    ReadSettings, Settings, SettingsFaceError, SettingsScope, SourceDeclaration, SourceId,
};
use dim_agent_capabilities::execution_settings::{
    ExecutionSettings, ExecutionSettingsError, ExecutionSettingsRead, SOURCE, Switches,
};
use dim_agent_capabilities::host::{HostError, HostFuture, cancelled_on};
use dim_agent_capabilities::host_platform::{
    HostPlatform, HostPlatformError, SandboxBackend, SandboxBackendRequest,
};
use dim_agent_capabilities::methods::{
    Interruption, MethodCall, MethodDecl, RpcError, params, reply,
};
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
    settings: Key<ExecutionSettings>,
    methods: Key<ManagementMethods>,
}

impl ExecutionBackendPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            platform: names.key()?,
            settings: names.key()?,
            methods: names.key()?,
        })
    }
}

impl DynPlugin for ExecutionBackendPlugin {
    fn name(&self) -> &str {
        "ExecutionBackend"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.platform.erase(),
            self.settings.erase(),
            self.methods.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let platform = ctx.require_at(&self.platform)?;
            let settings = ctx.require_at(&self.settings)?;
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
                Arc::new(move |call, cancel, _| {
                    let MethodCall {
                        method,
                        params: value,
                        ..
                    } = call;
                    let platform = platform.clone();
                    let settings = settings.clone();
                    Box::pin(async move {
                        match method.as_str() {
                            "host.execution.backend" => {
                                let _: Empty = params(value)?;
                                let network = match settings.read(cancelled_on(&cancel)).await {
                                    Ok(switches) => switches.network,
                                    Err(ExecutionSettingsError::Cancelled { .. }) => {
                                        return Err(RpcError::interrupted());
                                    }
                                    Err(_) => true,
                                };
                                let backend = match platform
                                    .sandbox_backend_for(
                                        SandboxBackendRequest { network },
                                        cancelled_on(&cancel),
                                    )
                                    .await
                                {
                                    Ok(backend) => backend,
                                    Err(HostPlatformError::Cancelled) => {
                                        return Err(RpcError::interrupted());
                                    }
                                    Err(_) => SandboxBackend::Failed {
                                        reason: "bubblewrap readiness probe failed to complete",
                                    },
                                };
                                let (available, write_only, reason) = match backend {
                                    SandboxBackend::Available => (true, false, None),
                                    SandboxBackend::WriteOnly { reason } => {
                                        (true, true, Some(reason))
                                    }
                                    SandboxBackend::Unavailable { reason }
                                    | SandboxBackend::Failed { reason } => {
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

#[cfg(all(test, unix, not(target_os = "macos")))]
mod tests {
    use super::*;
    use crate::methods::ManagementMethodsPlugin;
    use dim_agent_capabilities::host_platform::{HostFacts, ShellStatus, testing};
    use dim_agent_runtime::wait_active;
    use rutis::Ctx;
    use rutis_loader::resolve::Build;
    use std::ffi::OsString;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    struct ToggleNetwork(Arc<AtomicBool>);

    impl ExecutionSettingsRead for ToggleNetwork {
        fn read(&self, _cancel: CancellationToken) -> HostFuture<'_, Switches> {
            let network = self.0.load(Ordering::SeqCst);
            Box::pin(async move {
                Ok(Switches {
                    sandbox: true,
                    network,
                    strict: false,
                    env: Vec::new(),
                })
            })
        }
    }

    #[tokio::test]
    async fn host_execution_backend_matches_configured_network_mode() {
        let base = std::env::temp_dir().join(format!(
            "dim-backend-rpc-net-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let bwrap = base.join("bwrap");
        std::fs::write(
            &bwrap,
            "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = \"--unshare-net\" ]; then\n    exit 1\n  fi\ndone\nexit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&bwrap, std::fs::Permissions::from_mode(0o755)).unwrap();

        let network = Arc::new(AtomicBool::new(true));
        let settings = Arc::new(ExecutionSettings::new(Arc::new(ToggleNetwork(
            network.clone(),
        ))));
        let mut facts = HostFacts::from_process(ShellStatus::Unavailable {
            code: "TEST_SHELL",
            reason: "test shell".into(),
        })
        .unwrap();
        facts.env = vec![(OsString::from("PATH"), base.clone().into_os_string())];
        facts.execution = Some(settings.clone());
        let platform = Arc::new(testing::platform_with(facts));

        let root = Ctx::root().unwrap();
        let catalog = crate::catalog();
        let build = Build::default();
        root.provide_as::<HostPlatform>(platform).unwrap();
        root.provide_as::<ExecutionSettings>(settings).unwrap();
        let views = vec![
            root.plugin(ManagementMethodsPlugin::typed(&catalog).unwrap()),
            root.plugin(ExecutionBackendPlugin::new(&Names::copy(&catalog, &build)).unwrap()),
        ];
        let cancel = CancellationToken::new();
        wait_active(&root, &views, Duration::from_secs(5), &cancel)
            .await
            .unwrap();
        let methods = root.get::<ManagementMethods>().unwrap();

        let query = || {
            let methods = methods.clone();
            async move {
                let accepted = ManagementMethods::call(
                    &methods,
                    "host.execution.backend".into(),
                    json!({}),
                    None,
                    CancellationToken::new(),
                    |_| {},
                )
                .unwrap();
                accepted.reply.await.unwrap().unwrap()
            }
        };

        let online = query().await;
        assert_eq!(online["available"], json!(true), "{online}");
        assert!(online.get("reason").is_none(), "{online}");

        network.store(false, Ordering::SeqCst);
        let offline = query().await;
        assert_eq!(offline["available"], json!(false), "{offline}");
        assert!(
            offline["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("--unshare-net")),
            "{offline}"
        );

        network.store(true, Ordering::SeqCst);
        let online_again = query().await;
        assert_eq!(online_again["available"], json!(true), "{online_again}");

        root.shutdown().await.unwrap();
        std::fs::remove_dir_all(base).unwrap();
    }
}
