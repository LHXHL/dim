use crate::{branch::CodeModeBranchPlugin, config::CodeModeConfig, session::CodeModeSessionPlugin};
use dim_agent_runtime::{
    CancelledFn, Names, PartRegistry, PartScope, PublicService, call_until_cancelled,
};
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis::{Ctx, Error};
use serde::{Deserialize, Serialize};
use std::{
    future::Future,
    sync::{Arc, Mutex},
};
use tokio::sync::{Semaphore, oneshot};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum CodeModeSlotsError {
    #[error("{message}")]
    Closed { message: String },
    #[error("{message}")]
    Cancelled { message: String },
    #[error("{message}")]
    #[serde(rename_all = "camelCase")]
    WorkFailed {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cause_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cause_data: Option<serde_json::Value>,
    },
}

impl From<rutis::host::CallError> for CodeModeSlotsError {
    fn from(error: rutis::host::CallError) -> Self {
        if let Some(remote) = error
            .raw()
            .and_then(|raw| raw.downcast_ref::<rutis_bridge::session::Error>())
        {
            return match remote {
                rutis_bridge::session::Error::Remote { message, .. } => Self::WorkFailed {
                    message: message.clone(),
                    cause_code: remote.code().map(str::to_owned),
                    cause_data: remote.data(),
                },
                other => Self::WorkFailed {
                    message: other.to_string(),
                    cause_code: other.code().map(str::to_owned),
                    cause_data: other.data(),
                },
            };
        }
        Self::WorkFailed {
            message: error.to_string(),
            cause_code: None,
            cause_data: None,
        }
    }
}

pub struct CodeModeSlots {
    programs: Arc<Semaphore>,
    closing: CancellationToken,
    gate: Mutex<bool>,
    tasks: TaskTracker,
}

impl PublicService for CodeModeSlots {}

impl CodeModeSlots {
    fn new(max_programs: usize) -> Self {
        Self {
            programs: Arc::new(Semaphore::new(max_programs.max(1))),
            closing: CancellationToken::new(),
            gate: Mutex::new(false),
            tasks: TaskTracker::new(),
        }
    }

    pub async fn run_typed<T, F, Fut>(
        slots: &Self,
        cancel: CancellationToken,
        work: F,
    ) -> Result<T, CodeModeSlotsError>
    where
        T: Send + 'static,
        F: FnOnce(CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = T> + Send + 'static,
    {
        let caller_cancel = cancel.child_token();
        let _dropped = caller_cancel.clone().drop_guard();
        let (sender, receiver) = oneshot::channel();
        {
            let closed = slots.gate.lock().unwrap();
            if *closed {
                return Err(CodeModeSlotsError::Closed {
                    message: "Code Mode program slots are unloading".into(),
                });
            }
            if caller_cancel.is_cancelled() {
                return Err(CodeModeSlotsError::Cancelled {
                    message: "Code Mode program cancelled before it started".into(),
                });
            }
            let run_cancel = slots.closing.child_token();
            let watcher_cancel = run_cancel.clone();
            let watched_caller = caller_cancel.clone();
            let watcher = AbortOnDrop(tokio::spawn(async move {
                tokio::select! {
                    _ = watched_caller.cancelled() => watcher_cancel.cancel(),
                    _ = watcher_cancel.cancelled() => {}
                }
            }));
            let programs = slots.programs.clone();
            let slot_closing = slots.closing.clone();
            slots.tasks.spawn(async move {
                let _watcher = watcher;
                let result = async {
                    let permit = tokio::select! {
                        biased;
                        _ = slot_closing.cancelled() => {
                            return Err(CodeModeSlotsError::Closed {
                                message: "Code Mode program slots are unloading".into(),
                            });
                        }
                        _ = caller_cancel.cancelled() => {
                            return Err(CodeModeSlotsError::Cancelled {
                                message: "Code Mode program cancelled before it started".into(),
                            });
                        }
                        permit = programs.acquire_owned() => match permit {
                            Ok(permit) => permit,
                            Err(_) => {
                                return Err(CodeModeSlotsError::Closed {
                                    message: "Code Mode program slots are unloading".into(),
                                });
                            }
                        },
                    };
                    if slot_closing.is_cancelled() {
                        drop(permit);
                        return Err(CodeModeSlotsError::Closed {
                            message: "Code Mode program slots are unloading".into(),
                        });
                    }
                    if caller_cancel.is_cancelled() {
                        drop(permit);
                        return Err(CodeModeSlotsError::Cancelled {
                            message: "Code Mode program cancelled before it started".into(),
                        });
                    }
                    let output = work(run_cancel.clone()).await;
                    drop(permit);
                    Ok(output)
                }
                .await;
                run_cancel.cancel();
                let _ = sender.send(result);
            });
        }
        receiver.await.unwrap_or_else(|_| {
            if slots.closing.is_cancelled() {
                Err(CodeModeSlotsError::Closed {
                    message: "Code Mode program slots are unloading".into(),
                })
            } else {
                Err(CodeModeSlotsError::WorkFailed {
                    message: "Code Mode slot task ended unexpectedly".into(),
                    cause_code: None,
                    cause_data: None,
                })
            }
        })
    }

    async fn close(&self) {
        {
            let mut closed = self.gate.lock().unwrap();
            *closed = true;
            self.closing.cancel();
            self.programs.close();
            self.tasks.close();
        }
        self.tasks.wait().await;
    }
}

#[rutis::service(name = "codeModeSlots")]
impl CodeModeSlots {
    pub async fn run<F>(
        &self,
        work: F,
        cancelled: CancelledFn,
    ) -> Result<serde_json::Value, CodeModeSlotsError>
    where
        F: FnOnce() -> BoxFuture<'static, Result<serde_json::Value, CodeModeSlotsError>>
            + Send
            + 'static,
    {
        let cancel = CancellationToken::new();
        let closing = self.closing.clone();
        call_until_cancelled(
            cancelled,
            cancel.clone(),
            Self::run_typed(self, cancel, move |run_cancel| async move {
                let mut task = work();
                tokio::select! {
                    biased;
                    result = &mut task => result,
                    _ = closing.cancelled() => Err(CodeModeSlotsError::Closed {
                        message: "Code Mode program slots are unloading".into(),
                    }),
                    _ = run_cancel.cancelled() => Err(CodeModeSlotsError::Cancelled {
                        message: "Code Mode slot work was cancelled".into(),
                    }),
                }
            }),
        )
        .await?
    }
}

pub struct CodeModeProcessPlugin {
    registry: Key<PartRegistry>,
    slots: Key<CodeModeSlots>,
    config: Arc<CodeModeConfig>,
}

impl CodeModeProcessPlugin {
    pub fn with_config(names: &Names<'_>, config: Arc<CodeModeConfig>) -> Result<Self, Error> {
        Ok(Self {
            registry: names.key()?,
            slots: names.key()?,
            config,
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
            let slots = Arc::new(CodeModeSlots::new(self.config.max_programs));
            ctx.provide_at(self.slots.clone(), slots.clone())?;
            let closing = slots.clone();
            ctx.effect(move || async move {
                closing.close().await;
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
                )?)))
            })?;
            Ok(Effect::Done)
        })
    }
}
