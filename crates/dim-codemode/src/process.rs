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

/// A run owner's refusal as `{code, message}`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceError {
    pub code: String,
    pub message: String,
}

impl std::fmt::Display for ServiceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ServiceError {}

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
/// The slot belongs to the owner; a caller receives none. The process row
/// hands this value to each line's run owner, and its unload closes the slots.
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
    /// Runs `work` while holding one program slot. Cancellation wins over the
    /// wait; the slot is released when the work ends. The process row's unload
    /// cancels `closing` and refuses new slots.
    pub async fn with_slot(
        &self,
        cancelled: CancellationToken,
        work: WorkFn,
    ) -> Result<ToolResult, ServiceError> {
        if self.closing.is_cancelled() {
            return Err(ServiceError::closed());
        }
        let cancel = cancelled.child_token();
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
    /// The process row's unload: new slots are refused and held work is
    /// cancelled by the owner that started it.
    pub fn close(&self) {
        self.closing.cancel();
    }
}

/// The process row: owns the program slots and registers the Session tool with
/// the branch run.
pub struct CodeModeProcessPlugin {
    registry: Key<PartRegistry>,
    config: Arc<CodeModeConfig>,
}

impl CodeModeProcessPlugin {
    pub fn new(names: &Names<'_>) -> Result<Self, Error> {
        Ok(Self {
            registry: names.key()?,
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
            let slots = Arc::new(ProgramSlots::new(self.config.max_programs));
            let closing = slots.clone();
            ctx.effect(move || async move {
                closing.close();
                Ok(())
            })?;

            registry.register(ctx, PartScope::Session, "CodeModeSession", move |mount| {
                Ok(Some(Box::new(CodeModeSessionPlugin::new(mount.names)?)))
            })?;

            let branch_config = self.config.clone();
            registry.register(ctx, PartScope::Branch, "CodeModeBranch", move |mount| {
                Ok(Some(Box::new(CodeModeBranchPlugin::with_config(
                    mount.names,
                    branch_config.clone(),
                    slots.clone(),
                )?)))
            })?;
            Ok(Effect::Done)
        })
    }
}
