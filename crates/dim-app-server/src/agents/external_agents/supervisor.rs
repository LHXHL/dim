use dim_agent_runtime::PartRegistration::TimelineRecoverableBranch;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dim_agent_capabilities::agent_loop::external_agent::{
    DescribeReply, DescribeRequest, parse_external_agent_service_name,
};
use dim_agent_runtime::{Names, PartRegistry};
use rutis::Ctx;
use rutis::host::diagnostics::{ServiceChange, ServiceChanged};
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, FiberView, Key, TypeKey};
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
    watchers: BTreeMap<String, FiberView>,
}

struct SupervisorInner {
    root: Ctx,
    plugin_ctx: Ctx,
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
                self.ensure_watcher(&driver_id, &service_name);
                if let Some(dispatch) = self
                    .root
                    .get_at::<dyn HostDispatch>(&host_key(&service_name))
                {
                    self.activate_driver(driver_id, service_name, dispatch);
                }
            }
            ServiceChange::Removed => {
                self.retire_driver_slot(&driver_id, None);
            }
            _ => {}
        }
    }

    fn ensure_watcher(self: &Arc<Self>, driver_id: &str, service_name: &str) {
        let mut state = self.state.lock().unwrap();
        if state.watchers.contains_key(driver_id) || self.shutdown.is_cancelled() {
            return;
        }
        let view = self.plugin_ctx.plugin(ExternalDriverWatcherPlugin {
            driver_id: driver_id.to_owned(),
            service_name: service_name.to_owned(),
            service_key: host_key(service_name),
            supervisor: self.clone(),
        });
        state.watchers.insert(driver_id.to_owned(), view);
    }

    fn activate_driver(
        self: &Arc<Self>,
        driver_id: String,
        service_name: String,
        dispatch: Arc<dyn HostDispatch>,
    ) -> Option<u64> {
        if self.shutdown.is_cancelled() {
            return None;
        }
        let (generation, cancel, replaced) = {
            let mut state = self.state.lock().unwrap();
            if let Some(slot) = state.drivers.get(&driver_id)
                && Arc::ptr_eq(&slot.dispatch, &dispatch)
            {
                return Some(slot.generation);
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
        let agent_id = external_agent_id(&driver_id);
        self.index.begin_external_starting(&agent_id, generation);
        self.registry.register_driver(generation, dispatch.clone());
        if let Some(previous_generation) = replaced {
            self.index
                .retire_external_generation(&agent_id, previous_generation);
            let reason = format!("External agent driver `{driver_id}` replaced");
            self.registry.retire_driver(previous_generation, &reason);
            self.spawn_unregister(agent_id, previous_generation);
        }
        self.spawn_register(driver_id, service_name, generation, dispatch, cancel);
        Some(generation)
    }

    fn retire_driver_slot(self: &Arc<Self>, driver_id: &str, expected_generation: Option<u64>) {
        let removed = {
            let mut state = self.state.lock().unwrap();
            let matches = state.drivers.get(driver_id).is_some_and(|slot| {
                expected_generation.is_none_or(|expected| slot.generation == expected)
            });
            if matches {
                state.drivers.remove(driver_id)
            } else {
                None
            }
        };
        let Some(slot) = removed else {
            return;
        };
        slot.cancel.cancel();
        let agent_id = external_agent_id(driver_id);
        self.index
            .retire_external_generation(&agent_id, slot.generation);
        let reason = format!("External agent driver `{driver_id}` disconnected");
        self.registry.retire_driver(slot.generation, &reason);
        self.spawn_unregister(agent_id, slot.generation);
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

struct ExternalDriverWatcherPlugin {
    driver_id: String,
    service_name: String,
    service_key: Key<dyn HostDispatch>,
    supervisor: Arc<SupervisorInner>,
}

impl DynPlugin for ExternalDriverWatcherPlugin {
    fn name(&self) -> &str {
        &self.service_name
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.service_key.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let dispatch = ctx.require_at(&self.service_key)?;
            let generation = self.supervisor.activate_driver(
                self.driver_id.clone(),
                self.service_name.clone(),
                dispatch,
            );
            let supervisor = self.supervisor.clone();
            let driver_id = self.driver_id.clone();
            ctx.effect(move || async move {
                if let Some(generation) = generation {
                    supervisor.retire_driver_slot(&driver_id, Some(generation));
                }
                Ok(())
            })?;
            Ok(Effect::Done)
        })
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
                TimelineRecoverableBranch,
                EXTERNAL_PROXY_BRANCH_PART,
                |mount| {
                    Ok(Some(Box::new(ExternalProxyBranchPlugin::new(mount.names)?)
                        as Box<dyn DynPlugin>))
                },
            )?;

            let inner = Arc::new(SupervisorInner {
                root: root.clone(),
                plugin_ctx: ctx.clone(),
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
                    let (generations, watchers): (Vec<u64>, Vec<FiberView>) = {
                        let mut state = teardown.state.lock().unwrap();
                        let generations = state
                            .drivers
                            .values()
                            .map(|slot| {
                                slot.cancel.cancel();
                                slot.generation
                            })
                            .collect();
                        let watchers = std::mem::take(&mut state.watchers).into_values().collect();
                        (generations, watchers)
                    };
                    for watcher in watchers {
                        let _ = watcher.dispose().await;
                    }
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
