use crate::{
    config::CodeModeConfig,
    interpreter::run_program,
    process::{ProgramSlots, ServiceError},
};
use dim_agent_capabilities::{
    host::ToolExecutionContext, tool_binding::ToolBinding, tool_executor::ToolExecutor,
};
use dim_agent_runtime::{BranchLifecycle, Names, PublicService};
use dim_agent_types::ToolResult;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, InstanceId, Key, TypeKey};
use rutis::{Ctx, Error};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// One program to run on this line: the outer call it belongs to, the program
/// text and the execution context whose request pins the tools.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunProgram {
    pub outer_call_id: String,
    pub code: String,
    pub context: ToolExecutionContext,
}

/// The line's run owner: one fresh QuickJS context per call, over the tools the
/// request pinned. The process slot stays with its owner, and the child gate is
/// ToolExecutor's.
pub struct CodeModeLine {
    ctx: Ctx,
    executor: Arc<ToolExecutor>,
    binding: Arc<ToolBinding>,
    slots: Arc<ProgramSlots>,
    config: Arc<CodeModeConfig>,
}

#[rutis::service(name = "codeModeLine")]
impl CodeModeLine {
    /// Runs one program in this line's scope; the gate is ToolExecutor's.
    pub async fn run(
        &self,
        request: RunProgram,
        cancelled: CancellationToken,
    ) -> Result<ToolResult, ServiceError> {
        let executor = self.executor.clone();
        let binding = self.binding.clone();
        let config = self.config.clone();
        let RunProgram {
            outer_call_id,
            code,
            context,
        } = request;
        let work: crate::process::WorkFn = Arc::new(move |cancel| {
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
        self.slots
            .with_slot(&self.ctx, work, cancelled)
            .await
            .map_err(|error| ServiceError {
                code: error.code,
                message: error.message,
            })
    }
}

impl PublicService for CodeModeLine {}

pub struct CodeModeBranchPlugin {
    slots: Key<ProgramSlots>,
    executor: Key<ToolExecutor>,
    binding: Key<ToolBinding>,
    lifecycle: Key<BranchLifecycle>,
    line: Key<CodeModeLine>,
    instance: InstanceId,
    config: Arc<CodeModeConfig>,
}

impl CodeModeBranchPlugin {
    pub fn with_config(names: &Names<'_>, config: Arc<CodeModeConfig>) -> Result<Self, Error> {
        Ok(Self {
            slots: names.key()?,
            executor: names.key()?,
            binding: names.key()?,
            lifecycle: names.key()?,
            line: names.key()?,
            instance: names.instance(dim_agent_runtime::BRANCH_GROUP)?,
            config,
        })
    }
}

impl DynPlugin for CodeModeBranchPlugin {
    fn name(&self) -> &str {
        "CodeModeBranch"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.slots.erase(),
            self.executor.erase(),
            self.binding.erase(),
            self.lifecycle.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let slots = ctx.require_at(&self.slots)?;
            let executor = ctx.require_at(&self.executor)?;
            let binding = ctx.require_at(&self.binding)?;
            let _lifecycle = ctx.require_at(&self.lifecycle)?;
            let line = Arc::new(CodeModeLine {
                ctx: ctx.clone(),
                executor,
                binding,
                slots,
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
