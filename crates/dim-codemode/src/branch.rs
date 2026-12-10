use crate::{
    config::CodeModeConfig,
    interpreter::run_program,
    process::{CodeModeSlots, CodeModeSlotsError},
};
use dim_agent_capabilities::{host::ToolExecutionContext, tool_executor::ToolExecutor};
use dim_agent_runtime::{Names, PublicService};
use dim_agent_types::ToolResult;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis::{Ctx, Error};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunProgram {
    pub outer_call_id: String,
    pub code: String,
    pub context: ToolExecutionContext,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum CodeModeError {
    #[error("{message}")]
    InvalidInput { message: String },
    #[error("{message}")]
    Closed { message: String },
    #[error("{message}")]
    Cancelled { message: String },
    #[error("{message}")]
    Runtime { message: String },
}

impl From<CodeModeSlotsError> for CodeModeError {
    fn from(error: CodeModeSlotsError) -> Self {
        match error {
            CodeModeSlotsError::Closed { message } => Self::Closed { message },
            CodeModeSlotsError::Cancelled { message } => Self::Cancelled { message },
            CodeModeSlotsError::WorkFailed { message, .. } => Self::Runtime { message },
        }
    }
}

#[derive(Clone)]
pub struct CodeModeLine {
    executor: Arc<ToolExecutor>,
    slots: Arc<CodeModeSlots>,
    config: Arc<CodeModeConfig>,
}

#[rutis::service(name = "codeModeLine")]
impl CodeModeLine {
    pub async fn run(&self, request: RunProgram) -> Result<ToolResult, CodeModeError> {
        if request.outer_call_id.trim().is_empty() {
            return Err(CodeModeError::InvalidInput {
                message: "outerCallId must not be empty".into(),
            });
        }
        if request.code.is_empty() {
            return Err(CodeModeError::InvalidInput {
                message: "code must not be empty".into(),
            });
        }
        if request.code.len() > self.config.max_code_bytes {
            return Err(CodeModeError::InvalidInput {
                message: format!(
                    "Code Mode program exceeds the {} byte code limit",
                    self.config.max_code_bytes
                ),
            });
        }
        if request.context.turn_id.trim().is_empty()
            || request.context.request_id.trim().is_empty()
            || request.context.branch_id.trim().is_empty()
        {
            return Err(CodeModeError::InvalidInput {
                message: "context identifiers must not be empty".into(),
            });
        }
        let cancel = self
            .executor
            .batch_cancel(&request.context)
            .unwrap_or_default();
        let executor = self.executor.clone();
        let config = self.config.clone();
        let RunProgram {
            outer_call_id,
            code,
            context,
        } = request;
        CodeModeSlots::run_typed(&self.slots, cancel, move |run_cancel| async move {
            run_program(executor, config, outer_call_id, code, context, run_cancel).await
        })
        .await
        .map_err(CodeModeError::from)?
    }
}

impl PublicService for CodeModeLine {}

pub struct CodeModeBranchPlugin {
    executor: Key<ToolExecutor>,
    slots: Key<CodeModeSlots>,
    line: Key<CodeModeLine>,
    config: Arc<CodeModeConfig>,
}

impl CodeModeBranchPlugin {
    pub(crate) fn with_config(
        names: &Names<'_>,
        config: Arc<CodeModeConfig>,
    ) -> Result<Self, Error> {
        Ok(Self {
            executor: names.key()?,
            slots: names.key()?,
            line: names.key()?,
            config,
        })
    }
}

impl DynPlugin for CodeModeBranchPlugin {
    fn name(&self) -> &str {
        "CodeModeBranch"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.executor.erase(), self.slots.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let executor = ctx.require_at(&self.executor)?;
            let slots = ctx.require_at(&self.slots)?;
            let line = Arc::new(CodeModeLine {
                executor,
                slots,
                config: self.config.clone(),
            });
            ctx.provide_at(self.line.clone(), line)?;
            Ok(Effect::Done)
        })
    }
}
