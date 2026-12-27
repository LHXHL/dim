use crate::{methods::ManagementMethods, protocol::Empty};
use dim_agent_capabilities::{
    host_platform::{ExecShellSettingsError, ExecShellSettingsService, UpdateExecShellSettings},
    methods::{Interruption, MethodCall, MethodDecl, RpcError, params, reply},
};
use dim_agent_runtime::Names;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

fn cancelled_fn(token: &CancellationToken) -> dim_agent_capabilities::host::CancelledFn {
    let token = token.clone();
    Arc::new(move || {
        let token = token.clone();
        Box::pin(async move {
            token.cancelled().await;
            Ok(())
        })
    })
}

fn shell_failed(error: ExecShellSettingsError) -> RpcError {
    match error {
        ExecShellSettingsError::Invalid { message } => RpcError::invalid(message),
        ExecShellSettingsError::Conflict => {
            RpcError::app(-32000, "exec_shell_conflict", error.to_string())
        }
        error => RpcError::app(-32000, "exec_shell_failed", error.to_string()),
    }
}

pub(crate) struct ExecShellSettingsPlugin {
    settings: Key<ExecShellSettingsService>,
    methods: Key<ManagementMethods>,
}

impl ExecShellSettingsPlugin {
    pub(crate) fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
            methods: names.key()?,
        })
    }
}

impl DynPlugin for ExecShellSettingsPlugin {
    fn name(&self) -> &str {
        "ExecShellSettings"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.settings.erase(), self.methods.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            let methods = ctx.require_at(&self.methods)?;
            ManagementMethods::register_handler(
                &methods,
                ctx,
                "host.exec_shell",
                vec![
                    MethodDecl::new("host.exec_shell.get", false, Interruption::Report),
                    MethodDecl::new("host.exec_shell.update", true, Interruption::Report),
                ],
                Arc::new(move |call, stopping, _| {
                    let MethodCall {
                        method,
                        params: value,
                        ..
                    } = call;
                    let settings = settings.clone();
                    Box::pin(async move {
                        match method.as_str() {
                            "host.exec_shell.get" => {
                                let _: Empty = params(value)?;
                                reply(
                                    settings
                                        .read(
                                            dim_agent_capabilities::Empty {},
                                            cancelled_fn(&stopping),
                                        )
                                        .await
                                        .map_err(shell_failed)?,
                                )
                            }
                            "host.exec_shell.update" => {
                                let p: UpdateExecShellSettings = params(value)?;
                                reply(
                                    settings
                                        .update(p, cancelled_fn(&stopping))
                                        .await
                                        .map_err(shell_failed)?,
                                )
                            }
                            _ => unreachable!("registered exec shell management method"),
                        }
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}
