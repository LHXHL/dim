use crate::{branch::CodeModeBranchPlugin, config::CodeModeConfig, session::CodeModeSessionPlugin};
use dim_agent_runtime::{Names, PartRegistry, PartScope};
use dim_agent_types::ToolResult;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis::{Ctx, Error};
use std::sync::Arc;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

/// The work one program slot runs: the caller's program, with the cancellation
/// the quota owner applies when the caller unloads.
pub type WorkFn = Arc<
    dyn Fn(CancellationToken) -> BoxFuture<'static, Result<ToolResult, ServiceError>> + Send + Sync,
>;

/// A data face's refusal as `{code, message}`.
#[derive(Debug, Clone, thiserror::Error, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
#[error("{message}")]
pub struct ServiceError {
    pub code: String,
    pub message: String,
}

impl ServiceError {
    fn closed() -> Self {
        Self {
            code: "closed".into(),
            message: "Code Mode program slots are unloading".into(),
        }
    }
    fn cancelled() -> Self {
        Self {
            code: "cancelled".into(),
            message: "Code Mode program cancelled before it started".into(),
        }
    }
}

/// The process's program slots: at most `max_programs` programs run at once.
/// The slot belongs to the owner; a caller receives none.
pub struct ProgramSlots {
    programs: Semaphore,
    closing: CancellationToken,
}

impl ProgramSlots {
    pub fn new(max_programs: usize) -> Self {
        Self {
            programs: Semaphore::new(max_programs.max(1)),
            closing: CancellationToken::new(),
        }
    }
}

#[rutis::service(name = "codeMode")]
impl ProgramSlots {
    /// Runs `work` while holding one program slot. `caller` binds the slot to
    /// the calling row: that row's unload cancels the work, and the owner
    /// releases the slot when the work ends. Cancellation wins over the wait.
    pub async fn with_slot(
        &self,
        caller: &Ctx,
        work: WorkFn,
        cancelled: CancellationToken,
    ) -> Result<ToolResult, ServiceError> {
        if self.closing.is_cancelled() {
            return Err(ServiceError::closed());
        }
        let cancel = cancelled.child_token();
        let unload = cancel.clone();
        caller
            .effect(move || async move {
                unload.cancel();
                Ok(())
            })
            .map_err(|error| ServiceError {
                code: "closed".into(),
                message: error.to_string(),
            })?;
        let permit = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ServiceError::cancelled()),
            permit = self.programs.acquire() => match permit {
                Ok(permit) => permit,
                Err(_) => return Err(ServiceError::closed()),
            },
        };
        let result = work(cancel.clone()).await;
        drop(permit);
        result
    }
}

/// The process row: provides the program slots and registers the Session tool
/// with the branch run.
pub struct CodeModeProcessPlugin {
    registry: Key<PartRegistry>,
    slots: Key<ProgramSlots>,
    config: Arc<CodeModeConfig>,
}

impl CodeModeProcessPlugin {
    pub fn new(names: &Names<'_>) -> Result<Self, Error> {
        Ok(Self {
            registry: names.key()?,
            slots: names.key()?,
            config: Arc::new(CodeModeConfig::default()),
        })
    }
}

impl DynPlugin for CodeModeProcessPlugin {
    fn name(&self) -> &str {
        "CodeMode"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.registry.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let registry = ctx.require_at(&self.registry)?;
            ctx.provide_at(
                self.slots.clone(),
                Arc::new(ProgramSlots::new(self.config.max_programs)),
            )?;

            registry.register(ctx, PartScope::Session, "CodeModeSession", move |mount| {
                Ok(Some(Box::new(CodeModeSessionPlugin::new(mount.names)?)))
            })?;

            let branch_config = self.config.clone();
            registry.register(ctx, PartScope::Branch, "CodeModeBranch", move |mount| {
                Ok(Some(Box::new(CodeModeBranchPlugin::with_config(
                    mount.names,
                    branch_config.clone(),
                )?)))
            })?;
            Ok(Effect::Done)
        })
    }
}
