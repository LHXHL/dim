pub mod e2b;
pub(crate) mod exec_shell_settings;
pub(crate) mod execution_settings;
mod providers;
pub mod sandbox_settings;
pub mod session;
pub mod shared;
pub(crate) mod workspace_files;
pub(crate) mod worktrees;

pub use providers::{
    EnvironmentWake, ExecutionBackend, ExecutionProviderError, ExecutionProviderGuard,
    ExecutionProviderTargetStatus, ExecutionProvisionRequest, ExecutionProvisionedTarget,
    ExecutionWakeOutcome, ExecutionWakeRequest,
};
pub(crate) use providers::{ProvisionedTargetGuard, map_provider_rpc_error};

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dim_agent_capabilities::environment::{
    DEFAULT_WAKE_TIMEOUT_MS, EnvManifestPlugin, EnvService, EnvironmentManifest,
    EnvironmentWakeError, EnvironmentWakeReply, EnvironmentWakeRequest, MAX_WAKE_TIMEOUT_MS,
    MountTarget, SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM, parse_env_manifest_name,
    parse_env_service_name,
};
use dim_agent_capabilities::file_storage::FileStorage;
use dim_agent_capabilities::host_platform::HostPlatform;
use dim_agent_capabilities::methods::{
    Interruption, MethodCall, MethodDecl, RpcError, params, reply,
};
use dim_agent_runtime::Names;
use providers::{ActiveWake, RegisteredProvider, WakeWaiterGuard, is_valid_provider_name};
use rutis::Ctx;
use rutis::host::diagnostics::{ServiceChange, ServiceChanged};
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, ErrorKind, Key, TypeKey};
use rutis_bridge::session::{HostDispatch, call_service, host_key};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, watch};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::methods::ManagementMethods;
use crate::protocol::Empty;

const LIST_DESCRIBE_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_WAKE_TIMEOUT: Duration = Duration::from_millis(DEFAULT_WAKE_TIMEOUT_MS);
const MANIFEST_SERVICES_SETTLE: Duration = Duration::from_millis(150);
const SERVICE_REMOVAL_SETTLE: Duration = Duration::from_millis(50);
pub(super) const CANCEL_SETTLE: Duration = Duration::from_secs(2);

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
    #[error("wait for environment {target} was cancelled")]
    Cancelled { target: MountTarget },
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
#[serde(rename_all = "camelCase")]
pub struct EnvironmentAvailabilityChanged {
    pub target: MountTarget,
    pub online: bool,
    #[serde(default)]
    pub services: Vec<String>,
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
    Ready {
        generation: u64,
        manifest: EnvironmentManifest,
        emitted_services: Vec<String>,
        sync_generation: u64,
        sync_cancel: Option<CancellationToken>,
    },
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
                services.contains(SERVICE_FILE_STORAGE) || services.contains(SERVICE_HOST_PLATFORM)
            })
    }

    fn services_for(&self, target: &MountTarget) -> Vec<String> {
        self.services
            .get(target)
            .map(|services| services.iter().cloned().collect())
            .unwrap_or_default()
    }

    fn is_probing_generation(&self, target: &MountTarget, generation: u64) -> bool {
        matches!(
            self.readiness.get(target),
            Some(TargetReadiness::Probing { generation: current, .. })
                if *current == generation
        )
    }
}

struct PendingRollback {
    provider: String,
    target: MountTarget,
    claim_id: Option<u64>,
    error: Option<String>,
}

struct RegistryInner {
    root: Ctx,
    emit_lock: Mutex<()>,
    state: Mutex<RegistryState>,
    changed: Notify,
    probes: TaskTracker,
    shutdown: CancellationToken,
    providers: Mutex<Vec<RegisteredProvider>>,
    next_provider_id: AtomicU64,
    next_claim_id: AtomicU64,
    next_wake_id: AtomicU64,
    next_cleanup_id: AtomicU64,
    in_flight_wakes: Mutex<BTreeMap<(MountTarget, EnvService), ActiveWake>>,
    pending_rollbacks: Mutex<BTreeMap<u64, PendingRollback>>,
    wake_timeout_ms: AtomicU64,
}

impl RegistryInner {
    fn handle_service_change(self: &Arc<Self>, name: &str, change: ServiceChange) {
        let affected = target_of_service_name(name);
        let _emit = self.emit_lock.lock().unwrap();
        let (updated, start_probe, start_sync, emit_event) = {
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
                    match guard.readiness.insert(
                        target.clone(),
                        TargetReadiness::Probing {
                            generation,
                            cancel: cancel.clone(),
                        },
                    ) {
                        Some(TargetReadiness::Probing { cancel: prev, .. }) => prev.cancel(),
                        Some(TargetReadiness::Ready {
                            sync_cancel: Some(prev),
                            ..
                        }) => prev.cancel(),
                        _ => {}
                    }
                    (updated, Some((target, generation, cancel)), None, None)
                }
                (true, false) => {
                    let emit_offline = match guard.readiness.remove(&target) {
                        Some(TargetReadiness::Probing { cancel, .. }) => {
                            cancel.cancel();
                            None
                        }
                        Some(TargetReadiness::Ready { sync_cancel, .. }) => {
                            if let Some(cancel) = sync_cancel {
                                cancel.cancel();
                            }
                            Some(EnvironmentAvailabilityChanged {
                                services: guard.services_for(&target),
                                target,
                                online: false,
                                manifest: None,
                            })
                        }
                        Some(TargetReadiness::Unhealthy { .. }) | None => None,
                    };
                    (updated, None, None, emit_offline)
                }
                (true, true) if updated && !self.shutdown.is_cancelled() => {
                    let settle =
                        matches!(change, ServiceChange::Removed).then_some(SERVICE_REMOVAL_SETTLE);
                    let start_sync = match guard.readiness.get_mut(&target) {
                        Some(TargetReadiness::Ready {
                            generation,
                            sync_generation,
                            sync_cancel,
                            ..
                        }) => {
                            if let Some(prev) = sync_cancel.take() {
                                prev.cancel();
                            }
                            *sync_generation += 1;
                            let cancel = self.shutdown.child_token();
                            *sync_cancel = Some(cancel.clone());
                            Some((target, *generation, *sync_generation, settle, cancel))
                        }
                        _ => None,
                    };
                    (updated, None, start_sync, None)
                }
                _ => (updated, None, None, None),
            }
        };
        if updated {
            self.changed.notify_waiters();
        }
        if let Some((target, generation, cancel)) = start_probe {
            self.spawn_probe(target, generation, cancel);
        }
        if let Some((target, generation, sync_generation, settle, cancel)) = start_sync {
            self.spawn_service_sync(target, generation, sync_generation, settle, cancel);
        }
        if let Some(event) = emit_event {
            let _ = self.root.emit(event);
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
            if let Ok(manifest) = &described {
                let expected: Vec<&str> = manifest
                    .services
                    .iter()
                    .map(String::as_str)
                    .filter(|service| {
                        matches!(*service, SERVICE_FILE_STORAGE | SERVICE_HOST_PLATFORM)
                    })
                    .collect();
                if !expected.is_empty() {
                    let deadline = tokio::time::Instant::now() + MANIFEST_SERVICES_SETTLE;
                    loop {
                        let notified = inner.changed.notified();
                        tokio::pin!(notified);
                        notified.as_mut().enable();
                        let done = {
                            let guard = inner.state.lock().unwrap();
                            !guard.is_probing_generation(&target, generation)
                                || expected.iter().all(|service| {
                                    guard
                                        .services
                                        .get(&target)
                                        .is_some_and(|services| services.contains(*service))
                                })
                        };
                        if done {
                            break;
                        }
                        let remaining =
                            deadline.saturating_duration_since(tokio::time::Instant::now());
                        if remaining.is_zero() {
                            break;
                        }
                        tokio::select! {
                            biased;
                            _ = cancel.cancelled() => return,
                            _ = inner.shutdown.cancelled() => return,
                            waited = tokio::time::timeout(remaining, notified) => {
                                if waited.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            let _emit = inner.emit_lock.lock().unwrap();
            let emit_event = {
                let mut guard = inner.state.lock().unwrap();
                if !guard.is_probing_generation(&target, generation)
                    || cancel.is_cancelled()
                    || inner.shutdown.is_cancelled()
                {
                    return;
                }
                match described {
                    Ok(manifest) => {
                        let services = guard.services_for(&target);
                        guard.readiness.insert(
                            target.clone(),
                            TargetReadiness::Ready {
                                generation,
                                manifest: manifest.clone(),
                                emitted_services: services.clone(),
                                sync_generation: 0,
                                sync_cancel: None,
                            },
                        );
                        Some(EnvironmentAvailabilityChanged {
                            services,
                            target,
                            online: true,
                            manifest: Some(manifest),
                        })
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
            if let Some(event) = emit_event {
                let _ = inner.root.emit(event);
            }
        });
    }

    fn spawn_service_sync(
        self: &Arc<Self>,
        target: MountTarget,
        generation: u64,
        sync_generation: u64,
        settle: Option<Duration>,
        cancel: CancellationToken,
    ) {
        let inner = self.clone();
        self.probes.spawn(async move {
            if let Some(delay) = settle {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return,
                    _ = inner.shutdown.cancelled() => return,
                    _ = tokio::time::sleep(delay) => {}
                }
            }
            let described = tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                result = inner.describe(&target) => result,
            };
            let _emit = inner.emit_lock.lock().unwrap();
            let emit_event = {
                let mut guard = inner.state.lock().unwrap();
                if cancel.is_cancelled() || inner.shutdown.is_cancelled() {
                    return;
                }
                let services = guard.services_for(&target);
                let Some(TargetReadiness::Ready {
                    generation: current_gen,
                    manifest: stored_manifest,
                    emitted_services,
                    sync_generation: current_sync,
                    sync_cancel,
                }) = guard.readiness.get_mut(&target)
                else {
                    return;
                };
                if *current_gen != generation || *current_sync != sync_generation {
                    return;
                }
                *sync_cancel = None;
                match described {
                    Ok(manifest) => {
                        *stored_manifest = manifest.clone();
                        if *emitted_services != services {
                            *emitted_services = services.clone();
                            Some(EnvironmentAvailabilityChanged {
                                services,
                                target,
                                online: true,
                                manifest: Some(manifest),
                            })
                        } else {
                            None
                        }
                    }
                    Err(_) => None,
                }
            };
            inner.changed.notify_waiters();
            if let Some(event) = emit_event {
                let _ = inner.root.emit(event);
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
            providers: Mutex::new(Vec::new()),
            next_provider_id: AtomicU64::new(1),
            next_claim_id: AtomicU64::new(1),
            next_wake_id: AtomicU64::new(1),
            next_cleanup_id: AtomicU64::new(1),
            in_flight_wakes: Mutex::new(BTreeMap::new()),
            pending_rollbacks: Mutex::new(BTreeMap::new()),
            wake_timeout_ms: AtomicU64::new(DEFAULT_WAKE_TIMEOUT.as_millis() as u64),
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
                        match readiness {
                            TargetReadiness::Probing { cancel, .. } => cancel.cancel(),
                            TargetReadiness::Ready {
                                sync_cancel: Some(cancel),
                                ..
                            } => cancel.cancel(),
                            _ => {}
                        }
                    }
                }
                {
                    let mut wakes = shutdown_inner.in_flight_wakes.lock().unwrap();
                    for (_, active) in std::mem::take(&mut *wakes) {
                        active.provider_cancel.cancel();
                    }
                }
                shutdown_inner.probes.close();
                shutdown_inner.probes.wait().await;
                Ok(())
            }
        })?;

        Ok(Arc::new(Self { inner }))
    }

    pub fn set_wake_timeout(&self, timeout: Duration) {
        let clamped_ms = timeout
            .as_millis()
            .clamp(1, u128::from(MAX_WAKE_TIMEOUT_MS)) as u64;
        self.inner
            .wake_timeout_ms
            .store(clamped_ms, Ordering::Relaxed);
    }

    pub fn wake_timeout(&self) -> Duration {
        Duration::from_millis(self.inner.wake_timeout_ms.load(Ordering::Relaxed))
    }

    pub fn register_provider(
        &self,
        ctx: &Ctx,
        backend: Arc<dyn ExecutionBackend>,
    ) -> rutis::Result<()> {
        let guard = self.register_provider_guard(backend).map_err(|error| {
            rutis::Error::from(ErrorKind::PluginFailed(Box::new(std::io::Error::other(
                error.to_string(),
            ))))
        })?;
        let guard = Arc::new(Mutex::new(Some(guard)));
        ctx.effect(move || {
            let guard = guard.clone();
            async move {
                let _ = guard.lock().unwrap().take();
                Ok(())
            }
        })?;
        Ok(())
    }

    pub fn register_provider_guard(
        &self,
        backend: Arc<dyn ExecutionBackend>,
    ) -> Result<ExecutionProviderGuard, ExecutionProviderError> {
        let name = backend.name();
        if !is_valid_provider_name(name) {
            return Err(ExecutionProviderError::InvalidName(name.to_owned()));
        }
        let mut providers = self.inner.providers.lock().unwrap();
        if providers.iter().any(|entry| entry.backend.name() == name) {
            return Err(ExecutionProviderError::AlreadyRegistered {
                provider: name.to_owned(),
            });
        }
        let id = self.inner.next_provider_id.fetch_add(1, Ordering::Relaxed);
        providers.push(RegisteredProvider { id, backend });
        Ok(ExecutionProviderGuard::new(self.inner.clone(), id))
    }

    pub fn has_provider(&self, name: &str) -> bool {
        self.inner
            .providers
            .lock()
            .unwrap()
            .iter()
            .any(|entry| entry.backend.name() == name)
    }

    pub fn provider_names(&self) -> Vec<String> {
        self.inner
            .providers
            .lock()
            .unwrap()
            .iter()
            .map(|entry| entry.backend.name().to_owned())
            .collect()
    }

    fn provider(&self, name: &str) -> Option<Arc<dyn ExecutionBackend>> {
        self.inner
            .providers
            .lock()
            .unwrap()
            .iter()
            .find(|entry| entry.backend.name() == name)
            .map(|entry| entry.backend.clone())
    }

    fn providers_snapshot(&self) -> Vec<Arc<dyn ExecutionBackend>> {
        self.inner
            .providers
            .lock()
            .unwrap()
            .iter()
            .map(|entry| entry.backend.clone())
            .collect()
    }

    pub(crate) fn allocate_claim_id(&self) -> u64 {
        self.inner.next_claim_id.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn generate_target_name(&self, provider: &str) -> Option<String> {
        self.provider(provider)
            .map(|backend| backend.default_target_name())
    }

    pub async fn provider_statuses(&self) -> Vec<ExecutionProviderTargetStatus> {
        let backends = self.providers_snapshot();
        let futures = backends
            .into_iter()
            .map(|backend| async move { backend.status().await });
        futures_util::future::join_all(futures)
            .await
            .into_iter()
            .flatten()
            .collect()
    }

    pub async fn provision_target(
        &self,
        provider: &str,
        request: ExecutionProvisionRequest,
        cancel: &CancellationToken,
    ) -> Result<ExecutionProvisionedTarget, ExecutionProviderError> {
        if cancel.is_cancelled() || self.inner.shutdown.is_cancelled() {
            return Err(ExecutionProviderError::Cancelled {
                target: request.target.unwrap_or(MountTarget::Local),
            });
        }
        let backend =
            self.provider(provider)
                .ok_or_else(|| ExecutionProviderError::NotRegistered {
                    provider: provider.to_owned(),
                })?;
        let claim_id = request.claim_id;
        let target_for_cancel = request.target.clone().unwrap_or(MountTarget::Local);
        let child_cancel = self.inner.shutdown.child_token();
        let _drop_cancel = child_cancel.clone().drop_guard();
        let provision_future = backend.provision(request, child_cancel.clone());
        tokio::pin!(provision_future);
        let settled = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let deadline = tokio::time::Instant::now() + CANCEL_SETTLE;
                child_cancel.cancel();
                let outcome = tokio::time::timeout_at(deadline, &mut provision_future)
                    .await
                    .ok();
                (outcome, deadline)
            }
            _ = self.inner.shutdown.cancelled() => {
                let deadline = tokio::time::Instant::now() + CANCEL_SETTLE;
                child_cancel.cancel();
                let outcome = tokio::time::timeout_at(deadline, &mut provision_future)
                    .await
                    .ok();
                (outcome, deadline)
            }
            result = &mut provision_future => {
                let provisioned = result?;
                if provisioned.target.is_local() {
                    self.cleanup_provisioned_bounded(
                        backend.clone(),
                        claim_id,
                        provisioned.target,
                        tokio::time::Instant::now() + CANCEL_SETTLE,
                    )
                    .await;
                    return Err(ExecutionProviderError::ProviderFailed {
                        code: "provider_invalid_target",
                        message: format!(
                            "execution provider `{provider}` returned local as a provisioned target"
                        ),
                    });
                }
                return Ok(provisioned);
            }
        };
        if let (Some(Ok(provisioned)), deadline) = settled {
            self.cleanup_provisioned_bounded(
                backend.clone(),
                claim_id,
                provisioned.target,
                deadline,
            )
            .await;
        }
        Err(ExecutionProviderError::Cancelled {
            target: target_for_cancel,
        })
    }

    pub async fn teardown_target(
        &self,
        target: &MountTarget,
    ) -> Result<bool, ExecutionProviderError> {
        for backend in self.providers_snapshot() {
            if backend.manages(target) {
                return backend.teardown(target).await;
            }
        }
        Ok(false)
    }

    pub fn forbids_on_demand(&self, target: &MountTarget) -> Option<String> {
        for backend in self.providers_snapshot() {
            if backend.manages(target) && !backend.supports_on_demand() {
                return Some(backend.name().to_owned());
            }
        }
        None
    }

    pub fn bind_owner_session(&self, target: &MountTarget, session_id: String) -> bool {
        for backend in self.providers_snapshot() {
            if backend.bind_owner_session(target, session_id.clone()) {
                return true;
            }
        }
        false
    }

    pub async fn teardown_if_owned_by(
        &self,
        target: &MountTarget,
        session_id: &str,
    ) -> Result<bool, ExecutionProviderError> {
        for backend in self.providers_snapshot() {
            if backend.teardown_if_owned_by(target, session_id).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub async fn teardown_owned_by(&self, session_id: &str) {
        for backend in self.providers_snapshot() {
            backend.teardown_owned_by(session_id).await;
        }
    }

    pub fn has_service_ready(&self, target: &MountTarget, service: EnvService) -> bool {
        let guard = self.inner.state.lock().unwrap();
        guard.manifests.contains(target)
            && guard
                .services
                .get(target)
                .is_some_and(|services| services.contains(service.as_str()))
            && matches!(
                guard.readiness.get(target),
                Some(TargetReadiness::Ready { .. })
            )
    }

    pub async fn wake_service(
        &self,
        request: EnvironmentWakeRequest,
        cancel: CancellationToken,
    ) -> Result<EnvironmentWakeReply, EnvironmentWakeError> {
        let target =
            MountTarget::parse(&request.target).map_err(|error| EnvironmentWakeError::Invalid {
                message: error.to_string(),
            })?;
        let service = request.service;
        if target.is_local() {
            return Ok(EnvironmentWakeReply::NotRegistered);
        }
        let timeout = match request.timeout_ms {
            Some(0) => {
                return Err(EnvironmentWakeError::Invalid {
                    message: "timeoutMs must be greater than zero".into(),
                });
            }
            Some(ms) if ms > MAX_WAKE_TIMEOUT_MS => {
                return Err(EnvironmentWakeError::Invalid {
                    message: format!("timeoutMs must not exceed {MAX_WAKE_TIMEOUT_MS}"),
                });
            }
            Some(ms) => Duration::from_millis(ms),
            None => self.wake_timeout(),
        };
        if cancel.is_cancelled() || self.inner.shutdown.is_cancelled() {
            return Err(EnvironmentWakeError::Cancelled {
                target: target.as_str().to_owned(),
                service,
            });
        }
        if self.has_service_ready(&target, service) {
            return Ok(EnvironmentWakeReply::Ready);
        }
        let backends = self.providers_snapshot();
        if backends.is_empty() {
            return Ok(EnvironmentWakeReply::NotRegistered);
        }
        if self.inner.probes.is_closed() {
            return Err(EnvironmentWakeError::Cancelled {
                target: target.as_str().to_owned(),
                service,
            });
        }

        let Some(waiter_deadline) = tokio::time::Instant::now().checked_add(timeout) else {
            return Err(EnvironmentWakeError::Timeout {
                target: target.as_str().to_owned(),
                service,
            });
        };

        let key = (target.clone(), service);
        let (wake_id, waiter_id, mut done_rx, spawn_driver) = {
            let mut wakes = self.inner.in_flight_wakes.lock().unwrap();
            if let Some(existing) = wakes
                .get_mut(&key)
                .filter(|entry| !entry.provider_cancel.is_cancelled())
            {
                let waiter_id = existing.next_waiter_id;
                existing.next_waiter_id += 1;
                existing.waiter_deadlines.insert(waiter_id, waiter_deadline);
                if let Some(max_deadline) = existing.max_deadline() {
                    let _ = existing.deadline_tx.send(max_deadline);
                }
                (existing.id, waiter_id, existing.done.clone(), None)
            } else {
                let id = self.inner.next_wake_id.fetch_add(1, Ordering::Relaxed);
                let provider_cancel = self.inner.shutdown.child_token();
                let (deadline_tx, deadline_rx) = watch::channel(waiter_deadline);
                let (done_tx, done_rx) = watch::channel(None);
                let mut waiter_deadlines = BTreeMap::new();
                waiter_deadlines.insert(1, waiter_deadline);
                wakes.insert(
                    key.clone(),
                    ActiveWake {
                        id,
                        next_waiter_id: 2,
                        waiter_deadlines,
                        deadline_tx,
                        provider_cancel: provider_cancel.clone(),
                        done: done_rx.clone(),
                    },
                );
                (
                    id,
                    1,
                    done_rx,
                    Some((provider_cancel, deadline_rx, done_tx)),
                )
            }
        };

        let mut waiter_guard = WakeWaiterGuard {
            inner: self.inner.clone(),
            key: key.clone(),
            id: wake_id,
            waiter_id,
            active: true,
        };

        if let Some((provider_cancel, deadline_rx, done_tx)) = spawn_driver {
            let environments = ExecutionEnvironments {
                inner: self.inner.clone(),
            };
            let driver_target = target.clone();
            let driver_key = key.clone();
            self.inner.probes.spawn(async move {
                let result = environments
                    .drive_wake(
                        driver_target,
                        service,
                        wake_id,
                        deadline_rx,
                        backends,
                        provider_cancel,
                    )
                    .await;
                {
                    let mut wakes = environments.inner.in_flight_wakes.lock().unwrap();
                    if wakes
                        .get(&driver_key)
                        .is_some_and(|entry| entry.id == wake_id)
                    {
                        wakes.remove(&driver_key);
                    }
                }
                let _ = done_tx.send(Some(result));
            });
        }

        let outcome = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(EnvironmentWakeError::Cancelled {
                target: target.as_str().to_owned(),
                service,
            }),
            _ = self.inner.shutdown.cancelled() => Err(EnvironmentWakeError::Cancelled {
                target: target.as_str().to_owned(),
                service,
            }),
            waited = tokio::time::timeout_at(
                waiter_deadline,
                done_rx.wait_for(|value| value.is_some()),
            ) => {
                match waited {
                    Ok(Ok(guard)) => guard.clone().expect("wake result settled"),
                    Ok(Err(_)) => Err(EnvironmentWakeError::Cancelled {
                        target: target.as_str().to_owned(),
                        service,
                    }),
                    Err(_) => Err(EnvironmentWakeError::Timeout {
                        target: target.as_str().to_owned(),
                        service,
                    }),
                }
            }
        };
        if waiter_guard.release() && done_rx.borrow().is_none() {
            let _ = tokio::time::timeout(CANCEL_SETTLE, done_rx.wait_for(|value| value.is_some()))
                .await;
        }
        outcome
    }

    fn try_expire_wake(
        &self,
        key: &(MountTarget, EnvService),
        wake_id: u64,
        cancel: &CancellationToken,
    ) -> bool {
        let mut wakes = self.inner.in_flight_wakes.lock().unwrap();
        let Some(entry) = wakes.get(key) else {
            return true;
        };
        if entry.id != wake_id {
            return true;
        }
        let now = tokio::time::Instant::now();
        if let Some(max_deadline) = entry.max_deadline()
            && max_deadline > now
        {
            let _ = entry.deadline_tx.send(max_deadline);
            return false;
        }
        wakes.remove(key);
        cancel.cancel();
        true
    }

    async fn drive_wake(
        &self,
        target: MountTarget,
        service: EnvService,
        wake_id: u64,
        mut deadline_rx: watch::Receiver<tokio::time::Instant>,
        backends: Vec<Arc<dyn ExecutionBackend>>,
        cancel: CancellationToken,
    ) -> Result<EnvironmentWakeReply, EnvironmentWakeError> {
        let driver_key = (target.clone(), service);
        let mut handled = false;
        for backend in backends {
            if cancel.is_cancelled() {
                return Err(EnvironmentWakeError::Cancelled {
                    target: target.as_str().to_owned(),
                    service,
                });
            }
            let remaining = (*deadline_rx.borrow_and_update())
                .saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() && self.try_expire_wake(&driver_key, wake_id, &cancel) {
                return Err(EnvironmentWakeError::Timeout {
                    target: target.as_str().to_owned(),
                    service,
                });
            }
            let wake_req = ExecutionWakeRequest {
                target: target.clone(),
                service,
                timeout: Duration::from_millis(MAX_WAKE_TIMEOUT_MS),
            };
            let wake_future = backend.wake(wake_req, cancel.clone());
            tokio::pin!(wake_future);
            let outcome = loop {
                tokio::select! {
                    biased;
                    result = &mut wake_future => break result,
                    _ = cancel.cancelled() => {
                        let _ = tokio::time::timeout(CANCEL_SETTLE, &mut wake_future).await;
                        return Err(EnvironmentWakeError::Cancelled {
                            target: target.as_str().to_owned(),
                            service,
                        });
                    }
                    _ = wait_until_deadline(&mut deadline_rx) => {
                        if !self.try_expire_wake(&driver_key, wake_id, &cancel) {
                            continue;
                        }
                        let _ = tokio::time::timeout(CANCEL_SETTLE, &mut wake_future).await;
                        return Err(EnvironmentWakeError::Timeout {
                            target: target.as_str().to_owned(),
                            service,
                        });
                    }
                }
            };
            match outcome {
                Ok(ExecutionWakeOutcome::NotHandled) => continue,
                Ok(ExecutionWakeOutcome::Ready) => {
                    handled = true;
                    break;
                }
                Err(ExecutionProviderError::Timeout { .. }) => {
                    return Err(EnvironmentWakeError::Timeout {
                        target: target.as_str().to_owned(),
                        service,
                    });
                }
                Err(ExecutionProviderError::Cancelled { .. }) => {
                    return Err(EnvironmentWakeError::Cancelled {
                        target: target.as_str().to_owned(),
                        service,
                    });
                }
                Err(error) => {
                    return Err(EnvironmentWakeError::Failed {
                        target: target.as_str().to_owned(),
                        service,
                        message: error.to_string(),
                    });
                }
            }
        }
        if !handled {
            return Ok(EnvironmentWakeReply::NotRegistered);
        }
        if cancel.is_cancelled() {
            return Err(EnvironmentWakeError::Cancelled {
                target: target.as_str().to_owned(),
                service,
            });
        }
        let required = [service.as_str()];
        let wait_future = self.wait_target_with_cancel(
            &target,
            &required,
            Duration::from_millis(MAX_WAKE_TIMEOUT_MS),
            &cancel,
        );
        tokio::pin!(wait_future);
        loop {
            tokio::select! {
                biased;
                result = &mut wait_future => {
                    return match result {
                        Ok(_) => Ok(EnvironmentWakeReply::Ready),
                        Err(EnvironmentError::Cancelled { .. }) => {
                            Err(EnvironmentWakeError::Cancelled {
                                target: target.as_str().to_owned(),
                                service,
                            })
                        }
                        Err(EnvironmentError::Timeout { .. }) => {
                            Err(EnvironmentWakeError::Timeout {
                                target: target.as_str().to_owned(),
                                service,
                            })
                        }
                        Err(error) => Err(EnvironmentWakeError::Failed {
                            target: target.as_str().to_owned(),
                            service,
                            message: error.to_string(),
                        }),
                    };
                }
                _ = cancel.cancelled() => {
                    return Err(EnvironmentWakeError::Cancelled {
                        target: target.as_str().to_owned(),
                        service,
                    });
                }
                _ = wait_until_deadline(&mut deadline_rx) => {
                    if !self.try_expire_wake(&driver_key, wake_id, &cancel) {
                        continue;
                    }
                    if self.has_service_ready(&target, service) {
                        return Ok(EnvironmentWakeReply::Ready);
                    }
                    return Err(EnvironmentWakeError::Timeout {
                        target: target.as_str().to_owned(),
                        service,
                    });
                }
            }
        }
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
            Some(TargetReadiness::Ready { manifest, .. }) => Some(manifest.clone()),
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
        guard.services_for(target)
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
        let never = CancellationToken::new();
        self.wait_target_with_cancel(target, required_services, timeout, &never)
            .await
    }

    pub async fn wait_target_with_cancel(
        &self,
        target: &MountTarget,
        required_services: &[&str],
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<EnvironmentSnapshot, EnvironmentError> {
        let Some(deadline) = tokio::time::Instant::now().checked_add(timeout) else {
            return Err(EnvironmentError::Timeout {
                target: target.clone(),
            });
        };
        let mut retried_unhealthy = false;
        loop {
            if cancel.is_cancelled() || self.inner.shutdown.is_cancelled() {
                return Err(EnvironmentError::Cancelled {
                    target: target.clone(),
                });
            }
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
                            Some(TargetReadiness::Ready { manifest, .. }) => {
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
                    let manifest = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {
                            return Err(EnvironmentError::Cancelled {
                                target: target.clone(),
                            });
                        }
                        _ = self.inner.shutdown.cancelled() => {
                            return Err(EnvironmentError::Cancelled {
                                target: target.clone(),
                            });
                        }
                        result = self.describe_with_timeout(target, remaining) => result?,
                    };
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
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {
                            return Err(EnvironmentError::Cancelled {
                                target: target.clone(),
                            });
                        }
                        _ = self.inner.shutdown.cancelled() => {
                            return Err(EnvironmentError::Cancelled {
                                target: target.clone(),
                            });
                        }
                        _ = self.refresh_unhealthy(target, remaining) => {}
                    }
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
                    if remaining.is_zero() {
                        return Err(EnvironmentError::Timeout {
                            target: target.clone(),
                        });
                    }
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {
                            return Err(EnvironmentError::Cancelled {
                                target: target.clone(),
                            });
                        }
                        _ = self.inner.shutdown.cancelled() => {
                            return Err(EnvironmentError::Cancelled {
                                target: target.clone(),
                            });
                        }
                        waited = tokio::time::timeout(remaining, notified) => {
                            if waited.is_err() {
                                return Err(EnvironmentError::Timeout {
                                    target: target.clone(),
                                });
                            }
                        }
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
    pub fn unresolved_rollbacks(&self) -> Vec<String> {
        self.inner
            .pending_rollbacks
            .lock()
            .unwrap()
            .values()
            .map(|entry| {
                let base = match entry.claim_id {
                    Some(claim_id) => {
                        format!("{}@{} (claim {claim_id})", entry.provider, entry.target)
                    }
                    None => format!("{}@{}", entry.provider, entry.target),
                };
                match &entry.error {
                    Some(error) => format!("{base}: {error}"),
                    None => base,
                }
            })
            .collect()
    }

    pub(super) async fn cleanup_provisioned_bounded(
        &self,
        backend: Arc<dyn ExecutionBackend>,
        claim_id: Option<u64>,
        target: MountTarget,
        deadline: tokio::time::Instant,
    ) {
        let cleanup_id = self.inner.next_cleanup_id.fetch_add(1, Ordering::Relaxed);
        self.inner.pending_rollbacks.lock().unwrap().insert(
            cleanup_id,
            PendingRollback {
                provider: backend.name().to_owned(),
                target: target.clone(),
                claim_id,
                error: None,
            },
        );
        let inner = self.inner.clone();
        let (done_tx, mut done_rx) = watch::channel(false);
        tokio::spawn(async move {
            struct CleanupTracker {
                inner: Arc<RegistryInner>,
                cleanup_id: u64,
                completed: bool,
            }
            impl Drop for CleanupTracker {
                fn drop(&mut self) {
                    if self.completed {
                        self.inner
                            .pending_rollbacks
                            .lock()
                            .unwrap()
                            .remove(&self.cleanup_id);
                    }
                }
            }
            let mut tracker = CleanupTracker {
                inner,
                cleanup_id,
                completed: false,
            };
            let outcome = if let Some(claim_id) = claim_id {
                backend.rollback_claim(claim_id, &target).await
            } else {
                backend.teardown(&target).await.map(|_| ())
            };
            match outcome {
                Ok(()) => {
                    tracker.completed = true;
                    drop(tracker);
                }
                Err(error) => {
                    if let Some(entry) = tracker
                        .inner
                        .pending_rollbacks
                        .lock()
                        .unwrap()
                        .get_mut(&cleanup_id)
                    {
                        entry.error = Some(error.to_string());
                    }
                }
            }
            let _ = done_tx.send(true);
        });
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if !remaining.is_zero() {
            let _ = tokio::time::timeout(remaining, done_rx.wait_for(|done| *done)).await;
        }
    }
}

async fn wait_until_deadline(deadline_rx: &mut watch::Receiver<tokio::time::Instant>) {
    loop {
        let deadline = *deadline_rx.borrow_and_update();
        tokio::select! {
            biased;
            _ = tokio::time::sleep_until(deadline) => {
                if *deadline_rx.borrow() <= deadline {
                    return;
                }
            }
            changed = deadline_rx.changed() => {
                if changed.is_err() {
                    return;
                }
            }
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
            ctx.provide_as::<EnvironmentWake>(Arc::new(EnvironmentWake::new(
                environments.clone(),
            )))?;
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
                services: vec![SERVICE_FILE_STORAGE.into(), SERVICE_HOST_PLATFORM.into()],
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
                .get_at::<dyn HostDispatch>(&host_key(SERVICE_FILE_STORAGE))
                .ok_or_else(|| {
                    rutis::Error::from(ErrorKind::PluginFailed(Box::new(std::io::Error::other(
                        "fileStorage dispatcher is unavailable for exposed environment",
                    ))))
                })?;
            let platform_dispatch = ctx
                .get_at::<dyn HostDispatch>(&host_key(SERVICE_HOST_PLATFORM))
                .ok_or_else(|| {
                    rutis::Error::from(ErrorKind::PluginFailed(Box::new(std::io::Error::other(
                        "hostPlatform dispatcher is unavailable for exposed environment",
                    ))))
                })?;
            ctx.provide_at(
                host_key(&target.service_name(SERVICE_FILE_STORAGE)),
                fs_dispatch,
            )?;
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
                services: vec![SERVICE_FILE_STORAGE.into(), SERVICE_HOST_PLATFORM.into()],
            };
            let plugin = EnvManifestPlugin::new(target, manifest);
            plugin.apply(ctx).await
        })
    }
}
