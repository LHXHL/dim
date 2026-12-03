use crate::{
    config::CodeModeConfig,
    interpreter::run_program,
    process::{ProgramSlots, ServiceError, WorkFn},
};
use dim_agent_capabilities::{
    host::ToolExecutionContext, tool_binding::ToolBinding, tool_executor::ToolExecutor,
};
use dim_agent_runtime::{Names, PublicService};
use dim_agent_types::ToolResult;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, InstanceId, Key, TypeKey};
use rutis::{Ctx, Error};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// One program to run on this line: the outer call it belongs to, the program
/// text and the execution context whose request pins the tools.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunProgram {
    pub outer_call_id: String,
    pub code: String,
    pub context: ToolExecutionContext,
}

/// The line's run owner: one fresh QuickJS context per call, over the tools the
/// request pinned. The process slot stays with its owner, and the child gate is
/// ToolExecutor's.
#[derive(Clone)]
pub struct CodeModeLine {
    executor: Arc<ToolExecutor>,
    binding: Arc<ToolBinding>,
    slots: Arc<ProgramSlots>,
    config: Arc<CodeModeConfig>,
}

#[rutis::service(name = "codeModeLine")]
impl CodeModeLine {
    /// Runs one program in this line's scope; the gate is ToolExecutor's. The
    /// run's own token is cancelled when this call is dropped, so a caller
    /// that stops waiting interrupts the program.
    pub async fn run(&self, request: RunProgram) -> std::result::Result<ToolResult, ServiceError> {
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        let executor = self.executor.clone();
        let binding = self.binding.clone();
        let config = self.config.clone();
        let RunProgram {
            outer_call_id,
            code,
            context,
        } = request;
        let work: WorkFn = Arc::new(move |cancel| {
            let executor = executor.clone();
            let binding = binding.clone();
            let config = config.clone();
            let outer_call_id = outer_call_id.clone();
            let code = code.clone();
            let context = context.clone();
            Box::pin(async move {
                run_program(
                    executor,
                    binding,
                    config,
                    outer_call_id,
                    code,
                    context,
                    cancel,
                )
                .await
                .map_err(|error| ServiceError {
                    code: "closed".into(),
                    message: error.to_string(),
                })
            })
        });
        self.slots.with_slot(cancel, work).await
    }
}

impl PublicService for CodeModeLine {}

impl rutis_bridge::session::HostDispatch for CodeModeLine {
    fn methods(&self) -> Option<serde_json::Value> {
        Some(serde_json::json!({"run": "async"}))
    }

    fn invoke(
        &self,
        method: &str,
        args: rutis_bridge::session::Value,
    ) -> rutis_bridge::session::Reply {
        if method != "run" {
            return Err(rutis_bridge::session::Error::value(format!(
                "unknown codeModeLine method {method}"
            )));
        }
        let request = args
            .list()?
            .into_iter()
            .next()
            .ok_or_else(|| rutis_bridge::session::Error::value("missing run request"))?;
        let request: RunProgram = serde_json::from_value(
            request
                .json()
                .map_err(|error| rutis_bridge::session::Error::value(error.to_string()))?,
        )
        .map_err(|error| rutis_bridge::session::Error::value(error.to_string()))?;
        let line = self.clone();
        Ok(rutis_bridge::session::Value::future(async move {
            match line.run(request).await {
                Ok(result) => rutis_bridge::session::arg(&result),
                Err(error) => Err(rutis_bridge::exports::failure(
                    "codeModeLine",
                    &error.code,
                    error.message,
                    None,
                )),
            }
        }))
    }
}

pub struct CodeModeBranchPlugin {
    executor: Key<ToolExecutor>,
    binding: Key<ToolBinding>,
    line: Key<CodeModeLine>,
    instance: InstanceId,
    config: Arc<CodeModeConfig>,
    slots: Arc<ProgramSlots>,
}

impl CodeModeBranchPlugin {
    pub fn with_config(
        names: &Names<'_>,
        config: Arc<CodeModeConfig>,
        slots: Arc<ProgramSlots>,
    ) -> Result<Self, Error> {
        Ok(Self {
            executor: names.key()?,
            binding: names.key()?,
            line: names.key()?,
            instance: names.instance(dim_agent_runtime::BRANCH_GROUP)?,
            config,
            slots,
        })
    }
}

impl DynPlugin for CodeModeBranchPlugin {
    fn name(&self) -> &str {
        "CodeModeBranch"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.executor.erase(), self.binding.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let executor = ctx.require_at(&self.executor)?;
            let binding = ctx.require_at(&self.binding)?;
            let line = Arc::new(CodeModeLine {
                executor,
                binding,
                slots: self.slots.clone(),
                config: self.config.clone(),
            });
            ctx.provide_at(self.line.clone(), line.clone())?;
            ctx.provide_at::<dyn rutis_bridge::session::HostDispatch>(
                rutis_bridge::session::host_key_in("codeModeLine", self.instance),
                line,
            )?;
            Ok(Effect::Done)
        })
    }
}
