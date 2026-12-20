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
use rutis_bridge::session::{HostDispatch, host_key};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::agents::AgentIndex;

use super::runner::ExternalProxyBranchPlugin;
use super::sink::ExternalTurnRegistry;
use super::{EXTERNAL_PROXY_BRANCH_PART, ExternalDriverBinding, call_dispatch, external_agent_id};

const DESCRIBE_TIMEOUT: Duration = Duration::from_secs(5);

struct DriverSlot {
    generation: u64,
    dispatch: Arc<dyn HostDispatch>,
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
                let Some(dispatch) = self
                    .root
                    .get_at::<dyn HostDispatch>(&host_key(&service_name))
                else {
                    return;
                };
                let (generation, cancel, replaced) = {
                    let mut state = self.state.lock().unwrap();
                    if state
                        .drivers
                        .get(&driver_id)
                        .is_some_and(|slot| Arc::ptr_eq(&slot.dispatch, &dispatch))
                    {
                        return;
                    }
                    state.next_generation += 1;
                    let generation = state.next_generation;
                    let cancel = self.shutdown.child_token();
                    let previous = state.drivers.insert(
                        driver_id.clone(),
                        DriverSlot {
                            generation,
                            dispatch: dispatch.clone(),
                            cancel: cancel.clone(),
                        },
                    );
                    if let Some(prev) = &previous {
                        prev.cancel.cancel();
                    }
                    (generation, cancel, previous.map(|prev| prev.generation))
                };
                self.registry.register_driver(generation, dispatch.clone());
                if let Some(previous_generation) = replaced {
                    let agent_id = external_agent_id(&driver_id);
                    self.index
                        .retire_external_generation(&agent_id, previous_generation);
                    let reason = format!("External agent driver `{driver_id}` replaced");
                    self.registry.retire_driver(previous_generation, &reason);
                    self.spawn_unregister(agent_id, previous_generation);
                }
                self.spawn_register(driver_id, service_name, generation, dispatch, cancel);
            }
            ServiceChange::Removed => {
                let removed = self.state.lock().unwrap().drivers.remove(&driver_id);
                let Some(slot) = removed else {
                    return;
                };
                slot.cancel.cancel();
                let agent_id = external_agent_id(&driver_id);
                self.index
                    .retire_external_generation(&agent_id, slot.generation);
                let reason = format!("External agent driver `{driver_id}` disconnected");
                self.registry.retire_driver(slot.generation, &reason);
                self.spawn_unregister(agent_id, slot.generation);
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

    fn spawn_unregister(self: &Arc<Self>, agent_id: String, generation: u64) {
        let inner = self.clone();
        self.tasks.spawn(async move {
            #[cfg(feature = "testing")]
            inner.registry.wait_driver_unload_hold().await;
            if let Err(error) = inner.index.unregister_external(&agent_id, generation).await {
                tracing::warn!(
                    agent_id = %agent_id,
                    generation,
                    %error,
                    "external agent unload cleanup reported an error"
                );
            }
        });
    }

    fn spawn_register(
        self: &Arc<Self>,
        driver_id: String,
        service_name: String,
        generation: u64,
        dispatch: Arc<dyn HostDispatch>,
        cancel: CancellationToken,
    ) {
        let inner = self.clone();
        self.tasks.spawn(async move {
            let agent_id = external_agent_id(&driver_id);
            let described = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    inner.index.retire_external_generation(&agent_id, generation);
                    inner.registry.retire_driver(generation, "External agent driver registration cancelled");
                    return;
                }
                result = tokio::time::timeout(
                    DESCRIBE_TIMEOUT,
                    call_dispatch::<DescribeReply>(
                        dispatch,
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
                        generation,
                        %error,
                        "external agent describe failed"
                    );
                    inner.index.retire_external_generation(&agent_id, generation);
                    inner
                        .registry
                        .retire_driver(generation, "External agent describe failed");
                    return;
                }
                Err(_) => {
                    tracing::warn!(
                        driver_id = %driver_id,
                        generation,
                        "external agent describe timed out"
                    );
                    inner.index.retire_external_generation(&agent_id, generation);
                    inner
                        .registry
                        .retire_driver(generation, "External agent describe timed out");
                    return;
                }
            };
            if let Err(error) = reply.validate(&driver_id) {
                tracing::warn!(
                    driver_id = %driver_id,
                    generation,
                    %error,
                    "external agent describe reply failed validation"
                );
                inner.index.retire_external_generation(&agent_id, generation);
                inner
                    .registry
                    .retire_driver(generation, "External agent describe reply invalid");
                return;
            }
            if cancel.is_cancelled()
                || inner.shutdown.is_cancelled()
                || !inner.is_current(&driver_id, generation)
            {
                inner.index.retire_external_generation(&agent_id, generation);
                inner
                    .registry
                    .retire_driver(generation, "External agent driver superseded");
                return;
            }
            let binding = ExternalDriverBinding {
                driver_id: driver_id.clone(),
                generation,
                prior_history: reply.prior_history,
            };
            let registered = inner.index.register_external(binding, reply).await;
            if let Err(error) = registered {
                tracing::warn!(
                    driver_id = %driver_id,
                    generation,
                    %error,
                    "external agent registration failed"
                );
                inner.index.retire_external_generation(&agent_id, generation);
                inner
                    .registry
                    .retire_driver(generation, "External agent registration failed");
                return;
            }
            if cancel.is_cancelled()
                || inner.shutdown.is_cancelled()
                || !inner.is_current(&driver_id, generation)
            {
                inner.index.retire_external_generation(&agent_id, generation);
                inner
                    .registry
                    .retire_driver(generation, "External agent driver superseded");
                let _ = inner.index.unregister_external(&agent_id, generation).await;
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
                    let generations: Vec<u64> = {
                        let state = teardown.state.lock().unwrap();
                        state
                            .drivers
                            .values()
                            .map(|slot| {
                                slot.cancel.cancel();
                                slot.generation
                            })
                            .collect()
                    };
                    for generation in generations {
                        teardown
                            .registry
                            .retire_driver(generation, "External agent supervisor shutting down");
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
