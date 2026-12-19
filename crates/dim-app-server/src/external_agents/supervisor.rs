use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dim_agent_capabilities::external_agent::{
    DescribeReply, DescribeRequest, parse_external_agent_service_name,
};
use dim_agent_runtime::{Names, PartRegistry, PartScope};
use rutis::Ctx;
use rutis::host::diagnostics::{ServiceChange, ServiceChanged};
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis_bridge::session::{call_service, host_key};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::agents::AgentIndex;

use super::runner::ExternalProxyBranchPlugin;
use super::sink::ExternalTurnRegistry;
use super::{EXTERNAL_PROXY_BRANCH_PART, external_agent_id};

const DESCRIBE_TIMEOUT: Duration = Duration::from_secs(5);

struct DriverSlot {
    generation: u64,
    cancel: CancellationToken,
}

#[derive(Default)]
struct SupervisorState {
    next_generation: u64,
    drivers: BTreeMap<String, DriverSlot>,
}

struct SupervisorInner {
    root: Ctx,
    index: Arc<AgentIndex>,
    registry: Arc<ExternalTurnRegistry>,
    state: Mutex<SupervisorState>,
    tasks: TaskTracker,
    shutdown: CancellationToken,
}

impl SupervisorInner {
    fn handle_service_change(self: &Arc<Self>, service_name: &str, change: ServiceChange) {
        let Some(driver_id) = parse_external_agent_service_name(service_name) else {
            return;
        };
        let driver_id = driver_id.to_owned();
        let service_name = service_name.to_owned();
        match change {
            ServiceChange::Provided => {
                if self.shutdown.is_cancelled() {
                    return;
                }
                let (generation, cancel) = {
                    let mut state = self.state.lock().unwrap();
                    state.next_generation += 1;
                    let generation = state.next_generation;
                    let cancel = self.shutdown.child_token();
                    if let Some(previous) = state.drivers.insert(
                        driver_id.clone(),
                        DriverSlot {
                            generation,
                            cancel: cancel.clone(),
                        },
                    ) {
                        previous.cancel.cancel();
                    }
                    (generation, cancel)
                };
                self.spawn_register(driver_id, service_name, generation, cancel);
            }
            ServiceChange::Removed => {
                let removed = self.state.lock().unwrap().drivers.remove(&driver_id);
                if let Some(slot) = removed {
                    slot.cancel.cancel();
                }
                let reason = format!("External agent driver `{driver_id}` disconnected");
                self.registry.fail_driver(&driver_id, &reason);
                let agent_id = external_agent_id(&driver_id);
                let inner = self.clone();
                self.tasks.spawn(async move {
                    if let Err(error) = inner.index.unregister_external(&agent_id).await {
                        tracing::warn!(
                            agent_id = %agent_id,
                            %error,
                            "external agent unload cleanup reported an error"
                        );
                    }
                });
            }
            _ => {}
        }
    }

    fn is_current(&self, driver_id: &str, generation: u64) -> bool {
        self.state
            .lock()
            .unwrap()
            .drivers
            .get(driver_id)
            .is_some_and(|slot| slot.generation == generation)
    }

    fn spawn_register(
        self: &Arc<Self>,
        driver_id: String,
        service_name: String,
        generation: u64,
        cancel: CancellationToken,
    ) {
        let inner = self.clone();
        self.tasks.spawn(async move {
            let described = tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                result = tokio::time::timeout(
                    DESCRIBE_TIMEOUT,
                    call_service::<DescribeReply>(
                        &inner.root,
                        &service_name,
                        "describe",
                        (DescribeRequest {},),
                    ),
                ) => result,
            };
            let reply = match described {
                Ok(Ok(reply)) => reply,
                Ok(Err(error)) => {
                    tracing::warn!(
                        driver_id = %driver_id,
                        %error,
                        "external agent describe failed"
                    );
                    return;
                }
                Err(_) => {
                    tracing::warn!(
                        driver_id = %driver_id,
                        "external agent describe timed out"
                    );
                    return;
                }
            };
            if let Err(error) = reply.validate(&driver_id) {
                tracing::warn!(
                    driver_id = %driver_id,
                    %error,
                    "external agent describe reply failed validation"
                );
                return;
            }
            if cancel.is_cancelled()
                || inner.shutdown.is_cancelled()
                || !inner.is_current(&driver_id, generation)
            {
                return;
            }
            let agent_id = external_agent_id(&driver_id);
            let registered = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    let _ = inner.index.unregister_external(&agent_id).await;
                    return;
                }
                result = inner.index.register_external(
                    driver_id.clone(),
                    service_name,
                    reply,
                ) => result,
            };
            if let Err(error) = registered {
                tracing::warn!(
                    driver_id = %driver_id,
                    %error,
                    "external agent registration failed"
                );
                return;
            }
            if cancel.is_cancelled()
                || inner.shutdown.is_cancelled()
                || !inner.is_current(&driver_id, generation)
            {
                let _ = inner.index.unregister_external(&agent_id).await;
            }
        });
    }
}

fn shared_host_name(key: &TypeKey) -> Option<&str> {
    let name = key.name()?;
    (key.instance_id().is_none() && host_key(name).erase() == *key).then_some(name)
}

pub(crate) struct ExternalAgentsSupervisorPlugin {
    root: Ctx,
    index: Key<AgentIndex>,
    parts: Key<PartRegistry>,
    registry: Key<ExternalTurnRegistry>,
}

impl ExternalAgentsSupervisorPlugin {
    pub(crate) fn new(names: &Names<'_>, root: Ctx) -> rutis::Result<Self> {
        Ok(Self {
            root,
            index: names.key()?,
            parts: names.key()?,
            registry: names.key()?,
        })
    }
}

impl DynPlugin for ExternalAgentsSupervisorPlugin {
    fn name(&self) -> &str {
        "ExternalAgentsSupervisor"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.index.erase(),
            self.parts.erase(),
            self.registry.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        let root = self.root.clone();
        Box::pin(async move {
            let index = ctx.require_at(&self.index)?;
            let parts = ctx.require_at(&self.parts)?;
            let registry = ctx.require_at(&self.registry)?;

            parts.register(
                ctx,
                PartScope::Branch,
                EXTERNAL_PROXY_BRANCH_PART,
                |mount| {
                    Ok(Some(Box::new(ExternalProxyBranchPlugin::new(mount.names)?)
                        as Box<dyn DynPlugin>))
                },
            )?;

            let inner = Arc::new(SupervisorInner {
                root: root.clone(),
                index,
                registry,
                state: Mutex::new(SupervisorState::default()),
                tasks: TaskTracker::new(),
                shutdown: ctx.cancellation_token().child_token(),
            });

            let listener = inner.clone();
            let subscription =
                root.on::<ServiceChanged>(move |event: Arc<ServiceChanged>, _| {
                    if event.scope.is_none()
                        && let Some(name) = shared_host_name(&event.key)
                    {
                        listener.handle_service_change(name, event.change);
                    }
                    async { Ok(None) }
                })?;

            let existing: Vec<String> = root
                .diagnostics()
                .bindings
                .into_iter()
                .filter(|binding| binding.scope.is_none() && !binding.removing)
                .filter_map(|binding| {
                    shared_host_name(&binding.key)
                        .filter(|name| parse_external_agent_service_name(name).is_some())
                        .map(str::to_owned)
                })
                .collect();
            for service_name in existing {
                inner.handle_service_change(&service_name, ServiceChange::Provided);
            }

            let subscription = Arc::new(Mutex::new(Some(subscription)));
            let teardown = inner.clone();
            ctx.effect(move || {
                let subscription = subscription.clone();
                let teardown = teardown.clone();
                async move {
                    teardown.shutdown.cancel();
                    let _ = subscription.lock().unwrap().take();
                    {
                        let state = teardown.state.lock().unwrap();
                        for slot in state.drivers.values() {
                            slot.cancel.cancel();
                        }
                    }
                    teardown.tasks.close();
                    teardown.tasks.wait().await;
                    Ok(())
                }
            })?;

            Ok(Effect::Done)
        })
    }
}
