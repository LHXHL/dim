use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use dim_agent_capabilities::environment::{
    EnvService, EnvironmentWakeError, EnvironmentWakeReply, EnvironmentWakeRequest, MountTarget,
};
use dim_agent_capabilities::host::{CancelledFn, call_until_cancelled};
use dim_agent_capabilities::methods::RpcError;
use rutis::host::BoxFuture;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{CANCEL_SETTLE, EnvironmentSnapshot, ExecutionEnvironments, RegistryInner};

const MAX_PROVIDER_NAME_LEN: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ExecutionProviderError {
    #[error("invalid execution provider name {0:?}: use lowercase ASCII letters, digits, and `-`")]
    InvalidName(String),
    #[error("execution provider `{provider}` is already registered")]
    AlreadyRegistered { provider: String },
    #[error("execution provider `{provider}` is not registered")]
    NotRegistered { provider: String },
    #[error("invalid argument for execution provider: {0}")]
    InvalidArgument(String),
    #[error("environment `{target}` is already connected")]
    AlreadyConnected { target: MountTarget },
    #[error("environment `{target}` is being provisioned for a session")]
    ProvisioningInProgress { target: MountTarget },
    #[error("execution provider `{provider}` does not support {operation}")]
    Unsupported {
        provider: String,
        operation: &'static str,
    },
    #[error("timed out waiting for environment `{target}`")]
    Timeout { target: MountTarget },
    #[error("operation cancelled for environment `{target}`")]
    Cancelled { target: MountTarget },
    #[error("{message}")]
    ProviderFailed { code: &'static str, message: String },
}

pub(crate) fn is_valid_provider_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_PROVIDER_NAME_LEN
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

pub(crate) fn map_provider_rpc_error(error: ExecutionProviderError) -> RpcError {
    match error {
        ExecutionProviderError::InvalidName(name) => {
            RpcError::invalid(format!("invalid execution provider name {name:?}"))
        }
        ExecutionProviderError::InvalidArgument(message) => RpcError::invalid(message),
        ExecutionProviderError::NotRegistered { .. } => {
            RpcError::app(-32000, "environments_unavailable", error.to_string())
        }
        ExecutionProviderError::AlreadyRegistered { .. } => {
            RpcError::app(-32000, "provider_already_registered", error.to_string())
        }
        ExecutionProviderError::AlreadyConnected { .. } => {
            RpcError::app(-32000, "env_already_connected", error.to_string())
        }
        ExecutionProviderError::ProvisioningInProgress { .. } => {
            RpcError::app(-32000, "env_provisioning_in_progress", error.to_string())
        }
        ExecutionProviderError::Unsupported { .. } => {
            RpcError::app(-32000, "provider_unsupported", error.to_string())
        }
        ExecutionProviderError::Timeout { .. } => {
            RpcError::app(-32000, "env_wake_timeout", error.to_string())
        }
        ExecutionProviderError::Cancelled { .. } => RpcError::interrupted(),
        ExecutionProviderError::ProviderFailed { code, message } => {
            RpcError::app(-32000, code, message)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionProviderTargetStatus {
    pub provider: String,
    pub target: MountTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_session: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ExecutionWakeRequest {
    pub target: MountTarget,
    pub service: EnvService,
    pub timeout: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionWakeOutcome {
    Ready,
    NotHandled,
}

#[derive(Debug, Clone)]
pub struct ExecutionProvisionRequest {
    pub target: Option<MountTarget>,
    pub remote_root: Option<String>,
    pub owner_session: Option<String>,
    pub claim_id: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct ExecutionProvisionedTarget {
    pub target: MountTarget,
    pub remote_root: String,
    pub environment: EnvironmentSnapshot,
}

pub trait ExecutionBackend: Send + Sync + 'static {
    fn name(&self) -> &str;

    fn supports_on_demand(&self) -> bool {
        true
    }

    fn default_target_name(&self) -> String {
        let suffix = Uuid::new_v4().simple().to_string();
        format!("{}-{}", self.name(), &suffix[..8])
    }

    fn wake<'a>(
        &'a self,
        request: ExecutionWakeRequest,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ExecutionWakeOutcome, ExecutionProviderError>> {
        let _ = (request, cancel);
        Box::pin(async { Ok(ExecutionWakeOutcome::NotHandled) })
    }

    fn provision<'a>(
        &'a self,
        request: ExecutionProvisionRequest,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ExecutionProvisionedTarget, ExecutionProviderError>> {
        let _ = (request, cancel);
        Box::pin(async {
            Err(ExecutionProviderError::Unsupported {
                provider: self.name().to_owned(),
                operation: "provision",
            })
        })
    }

    fn status(&self) -> BoxFuture<'_, Vec<ExecutionProviderTargetStatus>> {
        Box::pin(async { Vec::new() })
    }

    fn teardown<'a>(
        &'a self,
        target: &'a MountTarget,
    ) -> BoxFuture<'a, Result<bool, ExecutionProviderError>> {
        let _ = target;
        Box::pin(async { Ok(false) })
    }

    fn manages(&self, target: &MountTarget) -> bool {
        let _ = target;
        false
    }

    fn bind_owner_session(&self, target: &MountTarget, session_id: String) -> bool {
        let _ = (target, session_id);
        false
    }

    fn teardown_if_owned_by<'a>(
        &'a self,
        target: &'a MountTarget,
        session_id: &'a str,
    ) -> BoxFuture<'a, Result<bool, ExecutionProviderError>> {
        let _ = (target, session_id);
        Box::pin(async { Ok(false) })
    }

    fn teardown_owned_by<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, ()> {
        let _ = session_id;
        Box::pin(async {})
    }

    fn claims_intact(&self, claim_id: u64, targets: &[MountTarget]) -> bool {
        let _ = (claim_id, targets);
        true
    }

    fn commit_claim_owner(&self, claim_id: u64, targets: &[MountTarget], session_id: &str) -> bool {
        let _ = (claim_id, targets, session_id);
        true
    }

    fn rollback_claim<'a>(
        &'a self,
        claim_id: u64,
        target: &'a MountTarget,
    ) -> BoxFuture<'a, Result<(), ExecutionProviderError>> {
        let _ = claim_id;
        Box::pin(async move { self.teardown(target).await.map(|_| ()) })
    }

    fn schedule_rollback_claim(&self, claim_id: u64, target: &MountTarget) {
        let _ = (claim_id, target);
    }
}

pub(super) struct RegisteredProvider {
    pub(super) id: u64,
    pub(super) backend: Arc<dyn ExecutionBackend>,
}

pub(super) struct ActiveWake {
    pub(super) id: u64,
    pub(super) next_waiter_id: u64,
    pub(super) waiter_deadlines: BTreeMap<u64, tokio::time::Instant>,
    pub(super) deadline_tx: watch::Sender<tokio::time::Instant>,
    pub(super) provider_cancel: CancellationToken,
    pub(super) done: watch::Receiver<Option<Result<EnvironmentWakeReply, EnvironmentWakeError>>>,
}

impl ActiveWake {
    pub(super) fn max_deadline(&self) -> Option<tokio::time::Instant> {
        self.waiter_deadlines.values().copied().max()
    }
}

pub(super) struct WakeWaiterGuard {
    pub(super) inner: Arc<RegistryInner>,
    pub(super) key: (MountTarget, EnvService),
    pub(super) id: u64,
    pub(super) waiter_id: u64,
    pub(super) active: bool,
}

impl WakeWaiterGuard {
    pub(super) fn release(&mut self) -> bool {
        if !self.active {
            return false;
        }
        self.active = false;
        let cancel = {
            let mut wakes = self.inner.in_flight_wakes.lock().unwrap();
            let Some(entry) = wakes.get_mut(&self.key) else {
                return false;
            };
            if entry.id != self.id {
                return false;
            }
            entry.waiter_deadlines.remove(&self.waiter_id);
            if let Some(max_deadline) = entry.max_deadline() {
                let _ = entry.deadline_tx.send(max_deadline);
                None
            } else {
                wakes
                    .remove(&self.key)
                    .map(|removed| removed.provider_cancel)
            }
        };
        if let Some(cancel) = cancel {
            cancel.cancel();
            return true;
        }
        false
    }
}

impl Drop for WakeWaiterGuard {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

pub struct ExecutionProviderGuard {
    inner: Arc<RegistryInner>,
    id: u64,
    active: bool,
}

impl ExecutionProviderGuard {
    pub(super) fn new(inner: Arc<RegistryInner>, id: u64) -> Self {
        Self {
            inner,
            id,
            active: true,
        }
    }

    pub fn unregister(mut self) {
        self.remove();
    }

    fn remove(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        let mut providers = self.inner.providers.lock().unwrap();
        providers.retain(|entry| entry.id != self.id);
    }
}

impl Drop for ExecutionProviderGuard {
    fn drop(&mut self) {
        self.remove();
    }
}

pub(crate) struct ProvisionedTargetGuard {
    environments: Arc<ExecutionEnvironments>,
    claim_id: u64,
    targets: Vec<(String, MountTarget)>,
}

impl ProvisionedTargetGuard {
    pub(crate) fn new(environments: Arc<ExecutionEnvironments>) -> Self {
        let claim_id = environments.allocate_claim_id();
        Self {
            environments,
            claim_id,
            targets: Vec::new(),
        }
    }

    pub(crate) async fn provision(
        &mut self,
        provider: &str,
        target: Option<MountTarget>,
        remote_root: Option<String>,
        pending_session: Option<String>,
        cancel: &CancellationToken,
    ) -> Result<ExecutionProvisionedTarget, ExecutionProviderError> {
        let provisioned = self
            .environments
            .provision_target(
                provider,
                ExecutionProvisionRequest {
                    target,
                    remote_root,
                    owner_session: pending_session,
                    claim_id: Some(self.claim_id),
                },
                cancel,
            )
            .await?;
        self.targets
            .push((provider.to_owned(), provisioned.target.clone()));
        Ok(provisioned)
    }

    pub(crate) fn claims_intact(&self) -> bool {
        let mut grouped: BTreeMap<&str, Vec<MountTarget>> = BTreeMap::new();
        for (provider, target) in &self.targets {
            grouped
                .entry(provider.as_str())
                .or_default()
                .push(target.clone());
        }
        grouped.into_iter().all(|(provider, targets)| {
            self.environments
                .provider(provider)
                .is_some_and(|backend| backend.claims_intact(self.claim_id, &targets))
        })
    }

    pub(crate) fn commit_owner(mut self, session_id: &str) -> bool {
        let targets = std::mem::take(&mut self.targets);
        let mut grouped: BTreeMap<String, Vec<MountTarget>> = BTreeMap::new();
        for (provider, target) in &targets {
            grouped
                .entry(provider.clone())
                .or_default()
                .push(target.clone());
        }
        let mut committed: Vec<(String, MountTarget)> = Vec::new();
        for (provider, provider_targets) in &grouped {
            let ok = self.environments.provider(provider).is_some_and(|backend| {
                backend.commit_claim_owner(self.claim_id, provider_targets, session_id)
            });
            if !ok {
                for (rollback_provider, rollback_target) in &targets {
                    if let Some(backend) = self.environments.provider(rollback_provider) {
                        backend.schedule_rollback_claim(self.claim_id, rollback_target);
                    }
                }
                for (committed_provider, committed_target) in committed {
                    if let Some(backend) = self.environments.provider(&committed_provider) {
                        let session_id = session_id.to_owned();
                        self.environments.inner.probes.spawn(async move {
                            let _ = backend
                                .teardown_if_owned_by(&committed_target, &session_id)
                                .await;
                        });
                    }
                }
                return false;
            }
            for target in provider_targets {
                committed.push((provider.clone(), target.clone()));
            }
        }
        true
    }

    pub(crate) async fn rollback(mut self) {
        let targets = std::mem::take(&mut self.targets);
        let deadline = tokio::time::Instant::now() + CANCEL_SETTLE;
        let tasks = targets.into_iter().filter_map(|(provider, target)| {
            let backend = self.environments.provider(&provider)?;
            let claim_id = self.claim_id;
            Some(self.environments.cleanup_provisioned_bounded(
                backend,
                Some(claim_id),
                target,
                deadline,
            ))
        });
        futures_util::future::join_all(tasks).await;
    }
}

impl Drop for ProvisionedTargetGuard {
    fn drop(&mut self) {
        for (provider, target) in std::mem::take(&mut self.targets) {
            if let Some(backend) = self.environments.provider(&provider) {
                backend.schedule_rollback_claim(self.claim_id, &target);
            }
        }
    }
}

pub struct EnvironmentWake(Arc<ExecutionEnvironments>);

impl EnvironmentWake {
    pub(crate) fn new(environments: Arc<ExecutionEnvironments>) -> Self {
        Self(environments)
    }
}

#[rutis::service(name = "environmentWake")]
impl EnvironmentWake {
    pub async fn wake(
        &self,
        request: EnvironmentWakeRequest,
        cancelled: CancelledFn,
    ) -> Result<EnvironmentWakeReply, EnvironmentWakeError> {
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        call_until_cancelled(
            cancelled,
            cancel.clone(),
            self.0.wake_service(request, cancel),
        )
        .await
    }
}
