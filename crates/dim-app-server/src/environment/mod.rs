pub mod e2b;
pub mod session;
pub mod shared;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dim_agent_capabilities::environment::{
    EnvManifestPlugin, EnvironmentManifest, MountTarget, SERVICE_FS_HOST, SERVICE_HOST_PLATFORM,
    parse_env_manifest_name, parse_env_service_name,
};
use dim_agent_capabilities::file_storage::FileStorage;
use dim_agent_capabilities::host_platform::HostPlatform;
use dim_agent_capabilities::methods::{
    Interruption, MethodCall, MethodDecl, RpcError, params, reply,
};
use dim_agent_runtime::Names;
use rutis::Ctx;
use rutis::host::diagnostics::{ServiceChange, ServiceChanged};
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, ErrorKind, Key, TypeKey};
use rutis_bridge::session::{HostDispatch, call_service, host_key};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::methods::ManagementMethods;
use crate::protocol::Empty;

const LIST_DESCRIBE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EnvironmentError {
    #[error("environment {target} is not mounted")]
    TargetNotMounted { target: MountTarget },
    #[error("service {service} is not available on environment {target}")]
    ServiceUnavailable {
        target: MountTarget,
        service: String,
    },
    #[error("environment call {service}@{target}.{method} failed: {message}")]
    CallFailed {
        target: MountTarget,
        service: String,
        method: String,
        message: String,
    },
    #[error("timed out waiting for environment {target} to become ready")]
    Timeout { target: MountTarget },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentSnapshot {
    pub target: MountTarget,
    pub online: bool,
    pub services: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manifest: Option<EnvironmentManifest>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvironmentAvailabilityChanged {
    pub target: MountTarget,
    pub online: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manifest: Option<EnvironmentManifest>,
}

impl rutis::Event for EnvironmentAvailabilityChanged {
    const NAME: &'static str = "environment/availability.changed";
    type Value = ();
}

enum TargetReadiness {
    Probing {
        generation: u64,
        cancel: CancellationToken,
    },
    Ready(EnvironmentManifest),
    Unhealthy {
        generation: u64,
    },
}

#[derive(Default)]
struct RegistryState {
    manifests: BTreeSet<MountTarget>,
    services: BTreeMap<MountTarget, BTreeSet<String>>,
    next_generation: u64,
    readiness: BTreeMap<MountTarget, TargetReadiness>,
}

impl RegistryState {
    fn is_mounted(&self, target: &MountTarget) -> bool {
        self.manifests.contains(target)
            && self.services.get(target).is_some_and(|services| {
                services.contains(SERVICE_FS_HOST) && services.contains(SERVICE_HOST_PLATFORM)
            })
    }

    fn is_probing_generation(&self, target: &MountTarget, generation: u64) -> bool {
        matches!(
            self.readiness.get(target),
            Some(TargetReadiness::Probing { generation: current, .. })
                if *current == generation
        )
    }
}

struct RegistryInner {
    root: Ctx,
    emit_lock: Mutex<()>,
    state: Mutex<RegistryState>,
    changed: Notify,
    probes: TaskTracker,
    shutdown: CancellationToken,
}

impl RegistryInner {
    fn handle_service_change(self: &Arc<Self>, name: &str, change: ServiceChange) {
        let affected = target_of_service_name(name);
        let _emit = self.emit_lock.lock().unwrap();
        let (updated, start_probe, emit_offline) = {
            let mut guard = self.state.lock().unwrap();
            let was_mounted = affected
                .as_ref()
                .is_some_and(|target| guard.is_mounted(target));
            let updated = apply_service_change(&mut guard, name, change);
            let Some(target) = affected else {
                drop(guard);
                if updated {
                    self.changed.notify_waiters();
                }
                return;
            };
            let now_mounted = guard.is_mounted(&target);
            match (was_mounted, now_mounted) {
                (false, true) if !self.shutdown.is_cancelled() => {
                    guard.next_generation += 1;
                    let generation = guard.next_generation;
                    let cancel = self.shutdown.child_token();
                    if let Some(TargetReadiness::Probing { cancel: prev, .. }) =
                        guard.readiness.insert(
                            target.clone(),
                            TargetReadiness::Probing {
                                generation,
                                cancel: cancel.clone(),
                            },
                        )
                    {
                        prev.cancel();
                    }
                    (updated, Some((target, generation, cancel)), None)
                }
                (true, false) => {
                    let emit_offline = match guard.readiness.remove(&target) {
                        Some(TargetReadiness::Probing { cancel, .. }) => {
                            cancel.cancel();
                            None
                        }
                        Some(TargetReadiness::Ready(_)) => Some(target),
                        Some(TargetReadiness::Unhealthy { .. }) | None => None,
                    };
                    (updated, None, emit_offline)
                }
                _ => (updated, None, None),
            }
        };
        if updated {
            self.changed.notify_waiters();
        }
        if let Some((target, generation, cancel)) = start_probe {
            self.spawn_probe(target, generation, cancel);
        }
        if let Some(target) = emit_offline {
            let _ = self.root.emit(EnvironmentAvailabilityChanged {
                target,
                online: false,
                manifest: None,
            });
        }
    }

    async fn describe(
        &self,
        target: &MountTarget,
    ) -> Result<EnvironmentManifest, EnvironmentError> {
        let name = target.manifest_name();
        if self
            .root
            .get_at::<dyn HostDispatch>(&host_key(&name))
            .is_none()
        {
            return Err(EnvironmentError::TargetNotMounted {
                target: target.clone(),
            });
        }
        call_service::<EnvironmentManifest>(&self.root, &name, "describe", ())
            .await
            .map_err(|error| EnvironmentError::CallFailed {
                target: target.clone(),
                service: "env".into(),
                method: "describe".into(),
                message: error.to_string(),
            })
    }

    fn spawn_probe(
        self: &Arc<Self>,
        target: MountTarget,
        generation: u64,
        cancel: CancellationToken,
    ) {
        let inner = self.clone();
        self.probes.spawn(async move {
            let described = tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                result = inner.describe(&target) => result,
            };
            let _emit = inner.emit_lock.lock().unwrap();
            let emit_manifest = {
                let mut guard = inner.state.lock().unwrap();
                if !guard.is_probing_generation(&target, generation)
                    || cancel.is_cancelled()
                    || inner.shutdown.is_cancelled()
                {
                    return;
                }
                match described {
                    Ok(manifest) => {
                        guard
                            .readiness
                            .insert(target.clone(), TargetReadiness::Ready(manifest.clone()));
                        Some(manifest)
                    }
                    Err(_) => {
                        guard
                            .readiness
                            .insert(target.clone(), TargetReadiness::Unhealthy { generation });
                        None
                    }
                }
            };
            inner.changed.notify_waiters();
            if let Some(manifest) = emit_manifest {
                let _ = inner.root.emit(EnvironmentAvailabilityChanged {
                    target,
                    online: true,
                    manifest: Some(manifest),
                });
            }
        });
    }
}

pub struct ExecutionEnvironments {
    inner: Arc<RegistryInner>,
}

impl ExecutionEnvironments {
    pub fn attach(ctx: &Ctx) -> rutis::Result<Arc<Self>> {
        let root = ctx.root_ctx();
        let inner = Arc::new(RegistryInner {
            root: root.clone(),
            emit_lock: Mutex::new(()),
            state: Mutex::new(RegistryState::default()),
            changed: Notify::new(),
            probes: TaskTracker::new(),
            shutdown: ctx.cancellation_token().child_token(),
        });

        let listener_inner = inner.clone();
        let subscription = root.on::<ServiceChanged>(move |event: Arc<ServiceChanged>, _| {
            if event.scope.is_none()
                && let Some(name) = shared_host_name(&event.key)
            {
                listener_inner.handle_service_change(name, event.change);
            }
            async { Ok(None) }
        })?;

        let initial_probes = {
            let _emit = inner.emit_lock.lock().unwrap();
            let mut guard = inner.state.lock().unwrap();
            let mut mounted = BTreeSet::new();
            for binding in root.diagnostics().bindings {
                if binding.scope.is_none()
                    && !binding.removing
                    && let Some(name) = shared_host_name(&binding.key)
                {
                    apply_service_change(&mut guard, name, ServiceChange::Provided);
                    if let Some(target) = target_of_service_name(name) {
                        mounted.insert(target);
                    }
                }
            }
            let mut probes = Vec::new();
            for target in mounted {
                if guard.is_mounted(&target) && !guard.readiness.contains_key(&target) {
                    guard.next_generation += 1;
                    let generation = guard.next_generation;
                    let cancel = inner.shutdown.child_token();
                    guard.readiness.insert(
                        target.clone(),
                        TargetReadiness::Probing {
                            generation,
                            cancel: cancel.clone(),
                        },
                    );
                    probes.push((target, generation, cancel));
                }
            }
            probes
        };
        for (target, generation, cancel) in initial_probes {
            inner.spawn_probe(target, generation, cancel);
        }

        let subscription = Arc::new(Mutex::new(Some(subscription)));
        let shutdown_inner = inner.clone();
        ctx.effect(move || {
            let subscription = subscription.clone();
            let shutdown_inner = shutdown_inner.clone();
            async move {
                shutdown_inner.shutdown.cancel();
                let _ = subscription.lock().unwrap().take();
                {
                    let guard = shutdown_inner.state.lock().unwrap();
                    for readiness in guard.readiness.values() {
                        if let TargetReadiness::Probing { cancel, .. } = readiness {
                            cancel.cancel();
                        }
                    }
                }
                shutdown_inner.probes.close();
                shutdown_inner.probes.wait().await;
                Ok(())
            }
        })?;

        Ok(Arc::new(Self { inner }))
    }

    pub fn targets(&self) -> Vec<MountTarget> {
        let guard = self.inner.state.lock().unwrap();
        let mut all = guard.manifests.clone();
        all.extend(guard.services.keys().cloned());
        all.into_iter().collect()
    }

    pub fn has_target(&self, target: &MountTarget) -> bool {
        let guard = self.inner.state.lock().unwrap();
        guard.manifests.contains(target) || guard.services.contains_key(target)
    }

    pub fn readiness(&self, target: &MountTarget) -> Option<EnvironmentManifest> {
        let guard = self.inner.state.lock().unwrap();
        match guard.readiness.get(target) {
            Some(TargetReadiness::Ready(manifest)) => Some(manifest.clone()),
            _ => None,
        }
    }

    pub fn is_online(&self, target: &MountTarget) -> bool {
        self.readiness(target).is_some()
    }

    pub fn is_unhealthy(&self, target: &MountTarget) -> bool {
        let guard = self.inner.state.lock().unwrap();
        matches!(
            guard.readiness.get(target),
            Some(TargetReadiness::Unhealthy { .. })
        )
    }

    pub async fn refresh_unhealthy(&self, target: &MountTarget, timeout: Duration) {
        let Some(deadline) = tokio::time::Instant::now().checked_add(timeout) else {
            return;
        };
        let generation = {
            let mut guard = self.inner.state.lock().unwrap();
            let Some(TargetReadiness::Unhealthy { generation }) = guard.readiness.get(target)
            else {
                return;
            };
            if self.inner.shutdown.is_cancelled() {
                return;
            }
            let generation = *generation;
            let cancel = self.inner.shutdown.child_token();
            guard.readiness.insert(
                target.clone(),
                TargetReadiness::Probing {
                    generation,
                    cancel: cancel.clone(),
                },
            );
            drop(guard);
            self.inner.spawn_probe(target.clone(), generation, cancel);
            generation
        };
        loop {
            let notified = self.inner.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let still_probing = {
                let guard = self.inner.state.lock().unwrap();
                guard.is_probing_generation(target, generation)
            };
            if !still_probing {
                return;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() || tokio::time::timeout(remaining, notified).await.is_err() {
                return;
            }
        }
    }

    pub fn available_services(&self, target: &MountTarget) -> Vec<String> {
        let guard = self.inner.state.lock().unwrap();
        guard
            .services
            .get(target)
            .map(|services| services.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn resolve(&self, target: &MountTarget, service: &str) -> Option<Arc<dyn HostDispatch>> {
        self.inner
            .root
            .get_at::<dyn HostDispatch>(&host_key(&target.service_name(service)))
    }

    pub async fn describe(
        &self,
        target: &MountTarget,
    ) -> Result<EnvironmentManifest, EnvironmentError> {
        self.inner.describe(target).await
    }

    pub async fn describe_with_timeout(
        &self,
        target: &MountTarget,
        timeout: Duration,
    ) -> Result<EnvironmentManifest, EnvironmentError> {
        tokio::time::timeout(timeout, self.describe(target))
            .await
            .map_err(|_| EnvironmentError::Timeout {
                target: target.clone(),
            })?
    }

    pub async fn list(&self) -> Vec<EnvironmentSnapshot> {
        self.list_with_timeout(LIST_DESCRIBE_TIMEOUT).await
    }

    pub async fn list_with_timeout(&self, describe_timeout: Duration) -> Vec<EnvironmentSnapshot> {
        let targets = self.targets();
        let futures = targets.into_iter().map(|target| async move {
            let services = self.available_services(&target);
            let manifest = match self.readiness(&target) {
                Some(manifest) => Some(manifest),
                None => self
                    .describe_with_timeout(&target, describe_timeout)
                    .await
                    .ok(),
            };
            let online = manifest.is_some() || !services.is_empty();
            EnvironmentSnapshot {
                target,
                online,
                services,
                manifest,
            }
        });
        futures_util::future::join_all(futures).await
    }

    pub async fn call<R>(
        &self,
        target: &MountTarget,
        service: &str,
        method: &str,
        args: impl Serialize,
    ) -> Result<R, EnvironmentError>
    where
        R: serde::de::DeserializeOwned + Serialize,
    {
        let full_name = target.service_name(service);
        if self
            .inner
            .root
            .get_at::<dyn HostDispatch>(&host_key(&full_name))
            .is_none()
        {
            return Err(if self.has_target(target) {
                EnvironmentError::ServiceUnavailable {
                    target: target.clone(),
                    service: service.to_owned(),
                }
            } else {
                EnvironmentError::TargetNotMounted {
                    target: target.clone(),
                }
            });
        }
        call_service(&self.inner.root, &full_name, method, args)
            .await
            .map_err(|error| EnvironmentError::CallFailed {
                target: target.clone(),
                service: service.to_owned(),
                method: method.to_owned(),
                message: error.to_string(),
            })
    }

    pub async fn wait_target(
        &self,
        target: &MountTarget,
        required_services: &[&str],
        timeout: Duration,
    ) -> Result<EnvironmentSnapshot, EnvironmentError> {
        let Some(deadline) = tokio::time::Instant::now().checked_add(timeout) else {
            return Err(EnvironmentError::Timeout {
                target: target.clone(),
            });
        };
        let mut retried_unhealthy = false;
        loop {
            let notified = self.inner.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            enum WaitAction {
                Ready(EnvironmentManifest),
                DescribeDirectly,
                RetryUnhealthy,
                UnhealthyFailed,
                Wait,
            }
            let action = {
                let guard = self.inner.state.lock().unwrap();
                let manifest_present = guard.manifests.contains(target);
                let services_present = required_services.iter().all(|service| {
                    guard
                        .services
                        .get(target)
                        .is_some_and(|set| set.contains(*service))
                });
                if manifest_present && services_present {
                    if guard.is_mounted(target) {
                        match guard.readiness.get(target) {
                            Some(TargetReadiness::Ready(manifest)) => {
                                WaitAction::Ready(manifest.clone())
                            }
                            Some(TargetReadiness::Probing { .. }) | None => WaitAction::Wait,
                            Some(TargetReadiness::Unhealthy { .. }) if !retried_unhealthy => {
                                WaitAction::RetryUnhealthy
                            }
                            Some(TargetReadiness::Unhealthy { .. }) => WaitAction::UnhealthyFailed,
                        }
                    } else {
                        WaitAction::DescribeDirectly
                    }
                } else {
                    WaitAction::Wait
                }
            };
            match action {
                WaitAction::Ready(manifest) => {
                    let services = self.available_services(target);
                    return Ok(EnvironmentSnapshot {
                        target: target.clone(),
                        online: true,
                        services,
                        manifest: Some(manifest),
                    });
                }
                WaitAction::DescribeDirectly => {
                    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                    if remaining.is_zero() {
                        return Err(EnvironmentError::Timeout {
                            target: target.clone(),
                        });
                    }
                    let manifest = self.describe_with_timeout(target, remaining).await?;
                    let services = self.available_services(target);
                    return Ok(EnvironmentSnapshot {
                        target: target.clone(),
                        online: true,
                        services,
                        manifest: Some(manifest),
                    });
                }
                WaitAction::RetryUnhealthy => {
                    retried_unhealthy = true;
                    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                    if remaining.is_zero() {
                        return Err(EnvironmentError::Timeout {
                            target: target.clone(),
                        });
                    }
                    self.refresh_unhealthy(target, remaining).await;
                }
                WaitAction::UnhealthyFailed => {
                    return Err(EnvironmentError::CallFailed {
                        target: target.clone(),
                        service: "env".into(),
                        method: "describe".into(),
                        message: "environment describe failed".into(),
                    });
                }
                WaitAction::Wait => {
                    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                    if remaining.is_zero()
                        || tokio::time::timeout(remaining, notified).await.is_err()
                    {
                        return Err(EnvironmentError::Timeout {
                            target: target.clone(),
                        });
                    }
                }
            }
        }
    }

    pub async fn wait_removed(
        &self,
        target: &MountTarget,
        timeout: Duration,
    ) -> Result<(), EnvironmentError> {
        let Some(deadline) = tokio::time::Instant::now().checked_add(timeout) else {
            return Err(EnvironmentError::Timeout {
                target: target.clone(),
            });
        };
        loop {
            let notified = self.inner.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !self.has_target(target) {
                return Ok(());
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(EnvironmentError::Timeout {
                    target: target.clone(),
                });
            }
            let _ = tokio::time::timeout(remaining, notified).await;
        }
    }
}

fn shared_host_name(key: &TypeKey) -> Option<&str> {
    let name = key.name()?;
    (key.instance_id().is_none() && host_key(name).erase() == *key).then_some(name)
}

fn target_of_service_name(name: &str) -> Option<MountTarget> {
    if let Some(target) = parse_env_manifest_name(name) {
        return Some(target);
    }
    parse_env_service_name(name).map(|(_, target)| target)
}

fn apply_service_change(state: &mut RegistryState, name: &str, change: ServiceChange) -> bool {
    if let Some(target) = parse_env_manifest_name(name) {
        return match change {
            ServiceChange::Provided => state.manifests.insert(target),
            ServiceChange::Removed => state.manifests.remove(&target),
            _ => false,
        };
    }
    if let Some((service, target)) = parse_env_service_name(name) {
        return match change {
            ServiceChange::Provided => state
                .services
                .entry(target)
                .or_default()
                .insert(service.to_owned()),
            ServiceChange::Removed => {
                let removed = state
                    .services
                    .get_mut(&target)
                    .is_some_and(|services| services.remove(service));
                if state.services.get(&target).is_some_and(BTreeSet::is_empty) {
                    state.services.remove(&target);
                }
                removed
            }
            _ => false,
        };
    }
    false
}

#[derive(Serialize)]
struct EnvironmentsListReply {
    environments: Vec<EnvironmentSnapshot>,
}

pub struct ExecutionEnvironmentsPlugin {
    methods: Option<Key<ManagementMethods>>,
}

impl ExecutionEnvironmentsPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            methods: Some(names.key()?),
        })
    }

    pub fn standalone() -> Self {
        Self { methods: None }
    }
}

impl DynPlugin for ExecutionEnvironmentsPlugin {
    fn name(&self) -> &str {
        "ExecutionEnvironments"
    }

    fn injects(&self) -> Vec<TypeKey> {
        self.methods.iter().map(|key| key.erase()).collect()
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let environments = ExecutionEnvironments::attach(ctx)?;
            ctx.provide_as::<ExecutionEnvironments>(environments.clone())?;
            if let Some(methods_key) = &self.methods {
                let methods = ctx.require_at(methods_key)?;
                ManagementMethods::register_handler(
                    &methods,
                    ctx,
                    "environments",
                    vec![MethodDecl::new(
                        "environments.list",
                        false,
                        Interruption::Report,
                    )],
                    Arc::new(move |call, _, _| {
                        let MethodCall {
                            method,
                            params: value,
                            ..
                        } = call;
                        let environments = environments.clone();
                        Box::pin(async move {
                            match method.as_str() {
                                "environments.list" => {
                                    let _: Empty = params(value)?;
                                    let list = environments.list().await;
                                    reply(EnvironmentsListReply { environments: list })
                                }
                                other => Err(RpcError::invalid(format!(
                                    "unknown environments method: {other}"
                                ))),
                            }
                        })
                    }),
                )?;
            }
            Ok(Effect::Done)
        })
    }
}

pub struct LocalEnvironmentPlugin {
    platform: Key<HostPlatform>,
    files: Key<FileStorage>,
    roots: Vec<String>,
}

impl LocalEnvironmentPlugin {
    pub fn new(names: &Names<'_>, roots: Vec<String>) -> rutis::Result<Self> {
        Ok(Self {
            platform: names.key()?,
            files: names.key()?,
            roots,
        })
    }
}

impl DynPlugin for LocalEnvironmentPlugin {
    fn name(&self) -> &str {
        "LocalEnvironment"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.platform.erase(), self.files.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        let roots = self.roots.clone();
        Box::pin(async move {
            let platform = ctx.require_at(&self.platform)?;
            let _files = ctx.require_at(&self.files)?;
            let info = platform
                .info()
                .await
                .map_err(|error| rutis::Error::from(ErrorKind::PluginFailed(Box::new(error))))?;
            let manifest = EnvironmentManifest {
                target: MountTarget::Local.as_str().to_owned(),
                os: info.os,
                arch: info.arch,
                home: info.home,
                roots,
                services: vec![SERVICE_FS_HOST.into(), SERVICE_HOST_PLATFORM.into()],
            };
            let plugin = EnvManifestPlugin::new(MountTarget::Local, manifest);
            plugin.apply(ctx).await
        })
    }
}

pub struct ExposedEnvironmentPlugin {
    target: MountTarget,
    plugin_name: String,
    platform: Key<HostPlatform>,
    files: Key<FileStorage>,
    roots: Vec<String>,
}

impl ExposedEnvironmentPlugin {
    pub fn new(names: &Names<'_>, target: MountTarget, roots: Vec<String>) -> rutis::Result<Self> {
        Ok(Self::from_keys(target, names.key()?, names.key()?, roots))
    }

    pub(crate) fn from_keys(
        target: MountTarget,
        platform: Key<HostPlatform>,
        files: Key<FileStorage>,
        roots: Vec<String>,
    ) -> Self {
        let plugin_name = target.plugin_name("ExposedEnvironment");
        Self {
            target,
            plugin_name,
            platform,
            files,
            roots,
        }
    }
}

impl DynPlugin for ExposedEnvironmentPlugin {
    fn name(&self) -> &str {
        &self.plugin_name
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.platform.erase(), self.files.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        let target = self.target.clone();
        let roots = self.roots.clone();
        Box::pin(async move {
            let platform = ctx.require_at(&self.platform)?;
            let _files = ctx.require_at(&self.files)?;
            let fs_dispatch = ctx
                .get_at::<dyn HostDispatch>(&host_key(SERVICE_FS_HOST))
                .ok_or_else(|| {
                    rutis::Error::from(ErrorKind::PluginFailed(Box::new(std::io::Error::other(
                        "fsHost dispatcher is unavailable for exposed environment",
                    ))))
                })?;
            let platform_dispatch = ctx
                .get_at::<dyn HostDispatch>(&host_key(SERVICE_HOST_PLATFORM))
                .ok_or_else(|| {
                    rutis::Error::from(ErrorKind::PluginFailed(Box::new(std::io::Error::other(
                        "hostPlatform dispatcher is unavailable for exposed environment",
                    ))))
                })?;
            ctx.provide_at(host_key(&target.service_name(SERVICE_FS_HOST)), fs_dispatch)?;
            ctx.provide_at(
                host_key(&target.service_name(SERVICE_HOST_PLATFORM)),
                platform_dispatch,
            )?;
            let info = platform
                .info()
                .await
                .map_err(|error| rutis::Error::from(ErrorKind::PluginFailed(Box::new(error))))?;
            let manifest = EnvironmentManifest {
                target: target.as_str().to_owned(),
                os: info.os,
                arch: info.arch,
                home: info.home,
                roots,
                services: vec![SERVICE_FS_HOST.into(), SERVICE_HOST_PLATFORM.into()],
            };
            let plugin = EnvManifestPlugin::new(target, manifest);
            plugin.apply(ctx).await
        })
    }
}
