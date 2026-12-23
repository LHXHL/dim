use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dim_agent_capabilities::environment::{
    MountTarget, MountTargetError, SERVICE_FS_HOST, SERVICE_HOST_PLATFORM,
};
use dim_agent_capabilities::methods::{
    Interruption, MethodCall, MethodDecl, RpcError, params, reply,
};
use dim_agent_runtime::Names;
use flate2::read::GzDecoder;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, FiberState, FiberView, Key, TypeKey};
use rutis_link_e2b::{
    E2bError, E2bFileUpload, E2bLinkConfig, E2bLinkHandle, E2bLinkPlugin, E2bProcessSpec,
    E2bSandboxSpec,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio_util::task::TaskTracker;
use url::Url;
use uuid::Uuid;

use crate::environment::{EnvironmentError, EnvironmentSnapshot, ExecutionEnvironments};
use crate::methods::ManagementMethods;
use crate::protocol::Empty;
use crate::sandbox_settings::{
    EndpointBinarySource, EndpointPlatform, SandboxSettings, SandboxSettingsError,
    is_allowed_release_url, parse_endpoint_binary_source,
};

const DEFAULT_READY_TIMEOUT: Duration = Duration::from_secs(60);
const MIN_SANDBOX_TIMEOUT_SECONDS: u64 = 10;
const MAX_SANDBOX_TIMEOUT_SECONDS: u64 = 86400;
const MAX_READY_TIMEOUT_SECONDS: u64 = 3600;
const REMOVE_WAIT_TIMEOUT: Duration = Duration::from_secs(10);
const ENDPOINT_DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const ENDPOINT_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_CHECKSUMS_BYTES: usize = 1024 * 1024;
const MAX_ENDPOINT_ARCHIVE_BYTES: usize = 64 * 1024 * 1024;
const MAX_ENDPOINT_BINARY_BYTES: usize = 64 * 1024 * 1024;
const MAX_ENDPOINT_REDIRECTS: usize = 5;

#[derive(Debug, thiserror::Error)]
pub enum E2bEnvironmentError {
    #[error("invalid environment target: {0}")]
    InvalidTarget(#[from] MountTargetError),
    #[error("invalid e2b connect argument: {0}")]
    InvalidArgument(String),
    #[error("environment {target} is already connected")]
    AlreadyConnected { target: MountTarget },
    #[error("environment {target} is being provisioned for a session")]
    ProvisioningInProgress { target: MountTarget },
    #[error(transparent)]
    Settings(#[from] SandboxSettingsError),
    #[error("failed to read endpoint binary {path}: {source}")]
    EndpointBinary {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to prepare endpoint binary: {0}")]
    EndpointPrepare(String),
    #[error("e2b link error: {0}")]
    Link(#[from] E2bError),
    #[error("environment mount error: {0}")]
    Environment(#[from] EnvironmentError),
    #[error("e2b link plugin failed: {0}")]
    Runtime(String),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct E2bConnectRequest {
    pub name: String,
    #[serde(default)]
    pub template: Option<String>,
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
    #[serde(default)]
    pub remote_root: Option<String>,
    #[serde(default)]
    pub endpoint_binary: Option<String>,
    #[serde(default)]
    pub remote_binary_path: Option<String>,
    #[serde(default)]
    pub ready_timeout_seconds: Option<u64>,
    #[serde(default)]
    pub owner_session: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct E2bDisconnectRequest {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct E2bEnvironmentStatus {
    pub target: MountTarget,
    pub sandbox_id: String,
    pub pid: Option<u32>,
    pub template: String,
    pub remote_root: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_session: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct E2bConnectReply {
    pub status: E2bEnvironmentStatus,
    pub environment: EnvironmentSnapshot,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct E2bDisconnectReply {
    disconnected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct E2bStatusReply {
    environments: Vec<E2bEnvironmentStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SandboxOwner {
    Standalone,
    PendingSession {
        claim_id: u64,
        session_id: Option<String>,
    },
    Session(String),
}

impl SandboxOwner {
    fn session_id(&self) -> Option<&str> {
        match self {
            Self::Standalone => None,
            Self::PendingSession { session_id, .. } => session_id.as_deref(),
            Self::Session(id) => Some(id.as_str()),
        }
    }

    fn is_pending(&self) -> bool {
        matches!(self, Self::PendingSession { .. })
    }

    fn matches_claim(&self, claim_id: u64) -> bool {
        matches!(
            self,
            Self::PendingSession {
                claim_id: current,
                ..
            } if *current == claim_id
        )
    }
}

struct ActiveE2bEnvironment {
    view: FiberView,
    handle: E2bLinkHandle,
    template: String,
    remote_root: String,
    owner: SandboxOwner,
}

enum TargetSlot {
    Connecting {
        attempt: u64,
        view: Option<FiberView>,
        owner: SandboxOwner,
    },
    Connected(ActiveE2bEnvironment),
    Cleaning {
        done: watch::Receiver<bool>,
    },
}

#[derive(Default)]
struct E2bManagerState {
    closing: bool,
    next_attempt: u64,
    next_claim: u64,
    slots: BTreeMap<MountTarget, TargetSlot>,
}

struct ConnectGuard {
    target: MountTarget,
    attempt: u64,
    committed: bool,
    state: Arc<Mutex<E2bManagerState>>,
    environments: Arc<ExecutionEnvironments>,
    cleanup_tasks: TaskTracker,
    runtime: tokio::runtime::Handle,
}

impl ConnectGuard {
    fn mount_plugin(&mut self, root: &Ctx, plugin: E2bLinkPlugin) -> Option<FiberView> {
        let mut state = self.state.lock().unwrap();
        if !state.closing
            && let Some(TargetSlot::Connecting {
                attempt,
                view: slot_view,
                ..
            }) = state.slots.get_mut(&self.target)
            && *attempt == self.attempt
        {
            let view = root.plugin(plugin);
            *slot_view = Some(view.clone());
            return Some(view);
        }
        self.committed = true;
        None
    }

    fn commit(
        &mut self,
        mut entry: ActiveE2bEnvironment,
    ) -> Result<Option<String>, ActiveE2bEnvironment> {
        let mut state = self.state.lock().unwrap();
        if state.closing {
            self.committed = true;
            return Err(entry);
        }
        let Some(TargetSlot::Connecting { attempt, owner, .. }) = state.slots.get(&self.target)
        else {
            self.committed = true;
            return Err(entry);
        };
        if *attempt != self.attempt {
            self.committed = true;
            return Err(entry);
        }
        entry.owner = owner.clone();
        let published_owner = entry.owner.session_id().map(ToOwned::to_owned);
        state
            .slots
            .insert(self.target.clone(), TargetSlot::Connected(entry));
        self.committed = true;
        Ok(published_owner)
    }

    fn begin_cleanup(&mut self) -> Option<watch::Receiver<bool>> {
        if self.committed {
            return None;
        }
        self.committed = true;
        let mut state = self.state.lock().unwrap();
        let matches_attempt = matches!(
            state.slots.get(&self.target),
            Some(TargetSlot::Connecting { attempt, .. }) if *attempt == self.attempt
        );
        if !matches_attempt {
            return None;
        }
        match state.slots.remove(&self.target) {
            Some(TargetSlot::Connecting {
                view: Some(view), ..
            }) => Some(spawn_cleaning(
                &mut state,
                &self.state,
                self.target.clone(),
                view,
                &self.environments,
                &self.cleanup_tasks,
                &self.runtime,
            )),
            _ => None,
        }
    }

    async fn abort(mut self) {
        if let Some(mut done) = self.begin_cleanup() {
            let _ = done.wait_for(|finished| *finished).await;
        }
    }
}

impl Drop for ConnectGuard {
    fn drop(&mut self) {
        let _ = self.begin_cleanup();
    }
}

fn spawn_cleaning(
    state: &mut E2bManagerState,
    state_arc: &Arc<Mutex<E2bManagerState>>,
    target: MountTarget,
    view: FiberView,
    environments: &Arc<ExecutionEnvironments>,
    cleanup_tasks: &TaskTracker,
    runtime: &tokio::runtime::Handle,
) -> watch::Receiver<bool> {
    debug_assert!(!state.closing, "cleaning cannot be spawned while closing");
    let (done_tx, done_rx) = watch::channel(false);
    state.slots.insert(
        target.clone(),
        TargetSlot::Cleaning {
            done: done_rx.clone(),
        },
    );
    let state_for_task = state_arc.clone();
    let environments_for_task = environments.clone();
    cleanup_tasks.spawn_on(
        async move {
            dispose_target(view, target, state_for_task, environments_for_task, done_tx).await;
        },
        runtime,
    );
    done_rx
}

async fn dispose_target(
    view: FiberView,
    target: MountTarget,
    state: Arc<Mutex<E2bManagerState>>,
    environments: Arc<ExecutionEnvironments>,
    done_tx: watch::Sender<bool>,
) {
    let _ = view.dispose().await;
    let _ = environments
        .wait_removed(&target, REMOVE_WAIT_TIMEOUT)
        .await;
    {
        let mut guard = state.lock().unwrap();
        if matches!(guard.slots.get(&target), Some(TargetSlot::Cleaning { .. })) {
            guard.slots.remove(&target);
        }
    }
    let _ = done_tx.send(true);
}

pub(crate) fn generated_e2b_target_name() -> String {
    let suffix = Uuid::new_v4().simple().to_string();
    format!("e2b-{}", &suffix[..8])
}

pub(crate) struct ProvisionedE2bGuard {
    e2b: Arc<E2bEnvironments>,
    claim_id: u64,
    targets: Vec<MountTarget>,
}

impl ProvisionedE2bGuard {
    pub(crate) fn new(e2b: Arc<E2bEnvironments>) -> Self {
        let claim_id = e2b.allocate_claim_id();
        Self {
            e2b,
            claim_id,
            targets: Vec::new(),
        }
    }

    pub(crate) async fn connect(
        &mut self,
        name: String,
        remote_root: Option<String>,
        pending_session: Option<String>,
    ) -> Result<E2bConnectReply, E2bEnvironmentError> {
        let reply = self
            .e2b
            .connect_with_owner(
                E2bConnectRequest {
                    name,
                    template: None,
                    timeout_seconds: None,
                    remote_root,
                    endpoint_binary: None,
                    remote_binary_path: None,
                    ready_timeout_seconds: None,
                    owner_session: None,
                },
                SandboxOwner::PendingSession {
                    claim_id: self.claim_id,
                    session_id: pending_session,
                },
            )
            .await?;
        self.targets.push(reply.status.target.clone());
        Ok(reply)
    }

    pub(crate) fn claims_intact(&self) -> bool {
        self.e2b.claims_intact(self.claim_id, &self.targets)
    }

    pub(crate) fn commit_owner(mut self, session_id: &str) -> bool {
        let targets = std::mem::take(&mut self.targets);
        self.e2b
            .commit_claim_owner(self.claim_id, &targets, session_id)
    }

    pub(crate) async fn rollback(mut self) {
        let targets = std::mem::take(&mut self.targets);
        for target in targets {
            self.e2b.disconnect_claim(self.claim_id, &target).await;
        }
    }
}

impl Drop for ProvisionedE2bGuard {
    fn drop(&mut self) {
        for target in std::mem::take(&mut self.targets) {
            self.e2b.schedule_disconnect_claim(self.claim_id, &target);
        }
    }
}

pub struct E2bEnvironments {
    root: Ctx,
    settings: Arc<SandboxSettings>,
    environments: Arc<ExecutionEnvironments>,
    cache_root: PathBuf,
    prepare_lock: Arc<tokio::sync::Mutex<()>>,
    state: Arc<Mutex<E2bManagerState>>,
    cleanup_tasks: TaskTracker,
    runtime: tokio::runtime::Handle,
}

impl E2bEnvironments {
    pub fn new(
        root: Ctx,
        settings: Arc<SandboxSettings>,
        environments: Arc<ExecutionEnvironments>,
        cache_root: PathBuf,
    ) -> Self {
        Self {
            root,
            settings,
            environments,
            cache_root,
            prepare_lock: Arc::new(tokio::sync::Mutex::new(())),
            state: Arc::new(Mutex::new(E2bManagerState::default())),
            cleanup_tasks: TaskTracker::new(),
            runtime: tokio::runtime::Handle::current(),
        }
    }

    pub async fn connect(
        &self,
        request: E2bConnectRequest,
    ) -> Result<E2bConnectReply, E2bEnvironmentError> {
        let owner = match request
            .owner_session
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(session_id) => SandboxOwner::Session(session_id.to_owned()),
            None => SandboxOwner::Standalone,
        };
        self.connect_with_owner(request, owner).await
    }

    async fn connect_with_owner(
        &self,
        request: E2bConnectRequest,
        owner: SandboxOwner,
    ) -> Result<E2bConnectReply, E2bEnvironmentError> {
        let target = MountTarget::remote(request.name)?;
        let ready_timeout = match request.ready_timeout_seconds {
            Some(secs) if !(1..=MAX_READY_TIMEOUT_SECONDS).contains(&secs) => {
                return Err(E2bEnvironmentError::InvalidArgument(format!(
                    "readyTimeoutSeconds must be between 1 and {MAX_READY_TIMEOUT_SECONDS}"
                )));
            }
            Some(secs) => Duration::from_secs(secs),
            None => DEFAULT_READY_TIMEOUT,
        };

        let resolved = self.settings.resolve_e2b()?;
        let template = request.template.unwrap_or(resolved.template);
        let timeout = match request.timeout_seconds {
            Some(secs)
                if !(MIN_SANDBOX_TIMEOUT_SECONDS..=MAX_SANDBOX_TIMEOUT_SECONDS).contains(&secs) =>
            {
                return Err(E2bEnvironmentError::InvalidArgument(format!(
                    "timeoutSeconds must be between {MIN_SANDBOX_TIMEOUT_SECONDS} and {MAX_SANDBOX_TIMEOUT_SECONDS}"
                )));
            }
            Some(secs) => Duration::from_secs(secs),
            None => resolved.timeout,
        };
        if let Some(interval) = resolved.renew_interval
            && interval >= timeout
        {
            return Err(E2bEnvironmentError::InvalidArgument(
                "timeoutSeconds must exceed renewIntervalSeconds when automatic renewal is enabled"
                    .into(),
            ));
        }

        let remote_root = request.remote_root.unwrap_or(resolved.remote_root);
        let remote_binary_path = request
            .remote_binary_path
            .unwrap_or(resolved.remote_binary_path);
        let endpoint_binary = match request.endpoint_binary.as_deref() {
            Some(override_raw) => {
                let trimmed = override_raw.trim();
                if trimmed.is_empty() {
                    return Err(E2bEnvironmentError::InvalidArgument(
                        "endpointBinary must not be empty".into(),
                    ));
                }
                parse_endpoint_binary_source(
                    Some(trimmed),
                    resolved.endpoint_platform,
                    resolved.endpoint_release_url,
                )
            }
            None => resolved.endpoint_binary,
        };

        let Some(ready_deadline) = tokio::time::Instant::now().checked_add(ready_timeout) else {
            return Err(E2bEnvironmentError::InvalidArgument(
                "readyTimeoutSeconds exceeds representable time".into(),
            ));
        };

        let mut guard = self.reserve_target(&target, owner.clone()).await?;

        let mut uploads = Vec::new();
        if let Some(bytes) = match prepare_endpoint_binary(
            &self.cache_root,
            &self.prepare_lock,
            &endpoint_binary,
            env!("CARGO_PKG_VERSION"),
            &target,
            ready_deadline,
        )
        .await
        {
            Ok(bytes) => bytes,
            Err(error) => {
                guard.abort().await;
                return Err(error);
            }
        } {
            uploads.push(E2bFileUpload::new(remote_binary_path.clone(), bytes).executable(true));
        }

        let process = E2bProcessSpec::new(
            remote_binary_path,
            [
                "endpoint".to_owned(),
                "--stdio".to_owned(),
                "--name".to_owned(),
                target.as_str().to_owned(),
                "--root".to_owned(),
                remote_root.clone(),
                "--home".to_owned(),
                remote_root.clone(),
            ],
        );
        let mut link_config = E2bLinkConfig::new(resolved.endpoints, resolved.api_key, process);
        link_config.uploads = uploads;
        link_config.kill_on_close = true;
        link_config.sandbox = E2bSandboxSpec {
            template: template.clone(),
            timeout,
            renew_interval: resolved.renew_interval,
            renew_timeout: resolved.renew_timeout,
            ..E2bSandboxSpec::default()
        };

        let (plugin, handle) = match E2bLinkPlugin::new(link_config) {
            Ok(pair) => pair,
            Err(error) => {
                guard.abort().await;
                return Err(error.into());
            }
        };
        if ready_deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .is_zero()
        {
            guard.abort().await;
            return Err(E2bEnvironmentError::Environment(
                EnvironmentError::Timeout { target },
            ));
        }
        let Some(view) = guard.mount_plugin(&self.root, plugin) else {
            return Err(E2bEnvironmentError::Runtime(
                "e2b connect was cancelled".into(),
            ));
        };
        if let Err(error) = wait_fiber_active(&view, &target, ready_deadline).await {
            guard.abort().await;
            return Err(error);
        }

        let remaining = ready_deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            guard.abort().await;
            return Err(E2bEnvironmentError::Environment(
                EnvironmentError::Timeout { target },
            ));
        }
        let environment = match self
            .environments
            .wait_target(
                &target,
                &[SERVICE_FS_HOST, SERVICE_HOST_PLATFORM],
                remaining,
            )
            .await
        {
            Ok(snapshot) => snapshot,
            Err(error) => {
                guard.abort().await;
                return Err(error.into());
            }
        };

        let Some(sandbox_id) = handle.sandbox_id().await else {
            guard.abort().await;
            return Err(E2bEnvironmentError::Runtime(
                "missing e2b sandbox id".into(),
            ));
        };
        let pid = handle.pid().await;
        let entry = ActiveE2bEnvironment {
            view,
            handle,
            template: template.clone(),
            remote_root: remote_root.clone(),
            owner,
        };
        let published_owner = match guard.commit(entry) {
            Ok(owner) => owner,
            Err(entry) => {
                let _ = entry.view.dispose().await;
                return Err(E2bEnvironmentError::Runtime(
                    "e2b connect was cancelled".into(),
                ));
            }
        };
        let status = E2bEnvironmentStatus {
            target: target.clone(),
            sandbox_id,
            pid,
            template,
            remote_root,
            owner_session: published_owner,
        };

        Ok(E2bConnectReply {
            status,
            environment,
        })
    }

    fn allocate_claim_id(&self) -> u64 {
        let mut state = self.state.lock().unwrap();
        state.next_claim += 1;
        state.next_claim
    }

    fn claims_intact(&self, claim_id: u64, targets: &[MountTarget]) -> bool {
        let state = self.state.lock().unwrap();
        !state.closing
            && targets.iter().all(|target| match state.slots.get(target) {
                Some(TargetSlot::Connected(entry)) => entry.owner.matches_claim(claim_id),
                _ => false,
            })
    }

    fn remove_claimed_slot(
        &self,
        state: &mut E2bManagerState,
        claim_id: u64,
        target: &MountTarget,
    ) -> Option<watch::Receiver<bool>> {
        if state.closing {
            return None;
        }
        let owns_slot = match state.slots.get(target) {
            Some(TargetSlot::Connected(entry)) => entry.owner.matches_claim(claim_id),
            Some(TargetSlot::Connecting { owner, .. }) => owner.matches_claim(claim_id),
            _ => false,
        };
        if !owns_slot {
            return None;
        }
        match state.slots.remove(target) {
            Some(TargetSlot::Connected(entry)) => Some(spawn_cleaning(
                state,
                &self.state,
                target.clone(),
                entry.view,
                &self.environments,
                &self.cleanup_tasks,
                &self.runtime,
            )),
            Some(TargetSlot::Connecting {
                view: Some(view), ..
            }) => Some(spawn_cleaning(
                state,
                &self.state,
                target.clone(),
                view,
                &self.environments,
                &self.cleanup_tasks,
                &self.runtime,
            )),
            _ => None,
        }
    }

    fn commit_claim_owner(&self, claim_id: u64, targets: &[MountTarget], session_id: &str) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.closing {
            return false;
        }
        let all_match = targets.iter().all(|target| match state.slots.get(target) {
            Some(TargetSlot::Connected(entry)) => entry.owner.matches_claim(claim_id),
            _ => false,
        });
        if !all_match {
            for target in targets {
                let _ = self.remove_claimed_slot(&mut state, claim_id, target);
            }
            return false;
        }
        for target in targets {
            if let Some(TargetSlot::Connected(entry)) = state.slots.get_mut(target) {
                entry.owner = SandboxOwner::Session(session_id.to_owned());
            }
        }
        true
    }

    async fn disconnect_claim(&self, claim_id: u64, target: &MountTarget) {
        let cleanup_done = {
            let mut state = self.state.lock().unwrap();
            self.remove_claimed_slot(&mut state, claim_id, target)
        };
        if let Some(mut done) = cleanup_done {
            let _ = done.wait_for(|finished| *finished).await;
        }
    }

    fn schedule_disconnect_claim(&self, claim_id: u64, target: &MountTarget) {
        let mut state = self.state.lock().unwrap();
        let _ = self.remove_claimed_slot(&mut state, claim_id, target);
    }

    async fn reserve_target(
        &self,
        target: &MountTarget,
        owner: SandboxOwner,
    ) -> Result<ConnectGuard, E2bEnvironmentError> {
        loop {
            let wait_cleanup = {
                let mut state = self.state.lock().unwrap();
                if state.closing {
                    return Err(E2bEnvironmentError::Runtime(
                        "e2b environment manager is closing".into(),
                    ));
                }
                match state.slots.get(target) {
                    Some(TargetSlot::Cleaning { done }) => Some(done.clone()),
                    Some(TargetSlot::Connecting { .. } | TargetSlot::Connected(_)) => {
                        return Err(E2bEnvironmentError::AlreadyConnected {
                            target: target.clone(),
                        });
                    }
                    None => {
                        state.next_attempt += 1;
                        let attempt = state.next_attempt;
                        state.slots.insert(
                            target.clone(),
                            TargetSlot::Connecting {
                                attempt,
                                view: None,
                                owner: owner.clone(),
                            },
                        );
                        return Ok(ConnectGuard {
                            target: target.clone(),
                            attempt,
                            committed: false,
                            state: self.state.clone(),
                            environments: self.environments.clone(),
                            cleanup_tasks: self.cleanup_tasks.clone(),
                            runtime: self.runtime.clone(),
                        });
                    }
                }
            };
            if let Some(mut done) = wait_cleanup {
                let _ = done.wait_for(|finished| *finished).await;
            }
        }
    }

    pub async fn set_timeout(
        &self,
        target: &MountTarget,
        timeout: Duration,
    ) -> Result<(), E2bEnvironmentError> {
        let handle = {
            let state = self.state.lock().unwrap();
            match state.slots.get(target) {
                Some(TargetSlot::Connected(entry)) => Some(entry.handle.clone()),
                _ => None,
            }
        }
        .ok_or_else(|| {
            E2bEnvironmentError::Environment(EnvironmentError::TargetNotMounted {
                target: target.clone(),
            })
        })?;
        handle.set_timeout(timeout).await?;
        Ok(())
    }

    pub async fn disconnect(&self, target: &MountTarget) -> Result<bool, E2bEnvironmentError> {
        let (cleanup_done, disconnected) = {
            let mut state = self.state.lock().unwrap();
            let pending = match state.slots.get(target) {
                Some(TargetSlot::Connected(entry)) => entry.owner.is_pending(),
                Some(TargetSlot::Connecting { owner, .. }) => owner.is_pending(),
                _ => false,
            };
            if pending {
                return Err(E2bEnvironmentError::ProvisioningInProgress {
                    target: target.clone(),
                });
            }
            match state.slots.remove(target) {
                Some(TargetSlot::Connected(entry)) => (
                    Some(spawn_cleaning(
                        &mut state,
                        &self.state,
                        target.clone(),
                        entry.view,
                        &self.environments,
                        &self.cleanup_tasks,
                        &self.runtime,
                    )),
                    true,
                ),
                Some(TargetSlot::Connecting {
                    view: Some(view), ..
                }) => (
                    Some(spawn_cleaning(
                        &mut state,
                        &self.state,
                        target.clone(),
                        view,
                        &self.environments,
                        &self.cleanup_tasks,
                        &self.runtime,
                    )),
                    true,
                ),
                Some(TargetSlot::Connecting { view: None, .. }) => return Ok(true),
                Some(TargetSlot::Cleaning { done }) => {
                    let wait = done.clone();
                    state
                        .slots
                        .insert(target.clone(), TargetSlot::Cleaning { done });
                    (Some(wait), false)
                }
                None => return Ok(false),
            }
        };
        if let Some(mut done) = cleanup_done {
            let _ = done.wait_for(|finished| *finished).await;
        }
        Ok(disconnected)
    }

    pub fn bind_owner_session(&self, target: &MountTarget, session_id: String) -> bool {
        let mut state = self.state.lock().unwrap();
        match state.slots.get_mut(target) {
            Some(TargetSlot::Connected(entry))
                if matches!(entry.owner, SandboxOwner::Standalone) =>
            {
                entry.owner = SandboxOwner::Session(session_id);
                true
            }
            Some(TargetSlot::Connecting { owner, .. })
                if matches!(owner, SandboxOwner::Standalone) =>
            {
                *owner = SandboxOwner::Session(session_id);
                true
            }
            _ => false,
        }
    }

    pub fn manages(&self, target: &MountTarget) -> bool {
        let state = self.state.lock().unwrap();
        state.slots.contains_key(target)
    }

    pub fn is_owned_by(&self, target: &MountTarget, session_id: &str) -> bool {
        let state = self.state.lock().unwrap();
        match state.slots.get(target) {
            Some(TargetSlot::Connected(entry)) => entry.owner.session_id() == Some(session_id),
            Some(TargetSlot::Connecting { owner, .. }) => owner.session_id() == Some(session_id),
            _ => false,
        }
    }

    pub async fn disconnect_if_owned_by(
        &self,
        target: &MountTarget,
        session_id: &str,
    ) -> Result<bool, E2bEnvironmentError> {
        let (cleanup_done, disconnected) = {
            let mut state = self.state.lock().unwrap();
            let owned = match state.slots.get(target) {
                Some(TargetSlot::Connected(entry)) => entry.owner.session_id() == Some(session_id),
                Some(TargetSlot::Connecting { owner, .. }) => {
                    owner.session_id() == Some(session_id)
                }
                _ => false,
            };
            if !owned {
                return Ok(false);
            }
            match state.slots.remove(target) {
                Some(TargetSlot::Connected(entry)) => (
                    Some(spawn_cleaning(
                        &mut state,
                        &self.state,
                        target.clone(),
                        entry.view,
                        &self.environments,
                        &self.cleanup_tasks,
                        &self.runtime,
                    )),
                    true,
                ),
                Some(TargetSlot::Connecting {
                    view: Some(view), ..
                }) => (
                    Some(spawn_cleaning(
                        &mut state,
                        &self.state,
                        target.clone(),
                        view,
                        &self.environments,
                        &self.cleanup_tasks,
                        &self.runtime,
                    )),
                    true,
                ),
                Some(TargetSlot::Connecting { view: None, .. }) => (None, true),
                _ => (None, false),
            }
        };
        if let Some(mut done) = cleanup_done {
            let _ = done.wait_for(|finished| *finished).await;
        }
        Ok(disconnected)
    }

    pub async fn disconnect_owned_by(&self, session_id: &str) {
        let cleanups: Vec<watch::Receiver<bool>> = {
            let mut state = self.state.lock().unwrap();
            let owned_targets: Vec<MountTarget> = state
                .slots
                .iter()
                .filter_map(|(target, slot)| {
                    let owned = match slot {
                        TargetSlot::Connected(entry) => {
                            entry.owner.session_id() == Some(session_id)
                        }
                        TargetSlot::Connecting { owner, .. } => {
                            owner.session_id() == Some(session_id)
                        }
                        TargetSlot::Cleaning { .. } => false,
                    };
                    owned.then(|| target.clone())
                })
                .collect();
            let mut waits = Vec::new();
            for target in owned_targets {
                match state.slots.remove(&target) {
                    Some(TargetSlot::Connected(entry)) => {
                        waits.push(spawn_cleaning(
                            &mut state,
                            &self.state,
                            target,
                            entry.view,
                            &self.environments,
                            &self.cleanup_tasks,
                            &self.runtime,
                        ));
                    }
                    Some(TargetSlot::Connecting {
                        view: Some(view), ..
                    }) => {
                        waits.push(spawn_cleaning(
                            &mut state,
                            &self.state,
                            target,
                            view,
                            &self.environments,
                            &self.cleanup_tasks,
                            &self.runtime,
                        ));
                    }
                    Some(TargetSlot::Connecting { view: None, .. }) | None => {}
                    Some(TargetSlot::Cleaning { done }) => {
                        state.slots.insert(target, TargetSlot::Cleaning { done });
                    }
                }
            }
            waits
        };
        for mut done in cleanups {
            let _ = done.wait_for(|finished| *finished).await;
        }
    }

    pub async fn status(&self) -> Vec<E2bEnvironmentStatus> {
        let entries: Vec<(MountTarget, E2bLinkHandle, String, String, Option<String>)> = {
            let state = self.state.lock().unwrap();
            state
                .slots
                .iter()
                .filter_map(|(target, slot)| match slot {
                    TargetSlot::Connected(entry) => Some((
                        target.clone(),
                        entry.handle.clone(),
                        entry.template.clone(),
                        entry.remote_root.clone(),
                        entry.owner.session_id().map(ToOwned::to_owned),
                    )),
                    TargetSlot::Connecting { .. } | TargetSlot::Cleaning { .. } => None,
                })
                .collect()
        };
        let mut list = Vec::with_capacity(entries.len());
        for (target, handle, template, remote_root, owner_session) in entries {
            if let Some(sandbox_id) = handle.sandbox_id().await {
                list.push(E2bEnvironmentStatus {
                    target,
                    sandbox_id,
                    pid: handle.pid().await,
                    template,
                    remote_root,
                    owner_session,
                });
            }
        }
        list
    }

    pub async fn disconnect_all(&self) {
        {
            let mut state = self.state.lock().unwrap();
            let slots = std::mem::take(&mut state.slots);
            for (target, slot) in slots {
                match slot {
                    TargetSlot::Connected(entry) => {
                        let _ = spawn_cleaning(
                            &mut state,
                            &self.state,
                            target,
                            entry.view,
                            &self.environments,
                            &self.cleanup_tasks,
                            &self.runtime,
                        );
                    }
                    TargetSlot::Connecting {
                        view: Some(view), ..
                    } => {
                        let _ = spawn_cleaning(
                            &mut state,
                            &self.state,
                            target,
                            view,
                            &self.environments,
                            &self.cleanup_tasks,
                            &self.runtime,
                        );
                    }
                    TargetSlot::Connecting { view: None, .. } => {}
                    TargetSlot::Cleaning { done } => {
                        state.slots.insert(target, TargetSlot::Cleaning { done });
                    }
                }
            }
            state.closing = true;
            self.cleanup_tasks.close();
        }
        self.cleanup_tasks.wait().await;
    }
}

pub struct E2bEnvironmentsPlugin {
    settings: Key<SandboxSettings>,
    environments: Key<ExecutionEnvironments>,
    methods: Key<ManagementMethods>,
    cache_root: PathBuf,
}

impl E2bEnvironmentsPlugin {
    pub fn new(names: &Names<'_>, cache_root: PathBuf) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
            environments: names.key()?,
            methods: names.key()?,
            cache_root,
        })
    }
}

impl DynPlugin for E2bEnvironmentsPlugin {
    fn name(&self) -> &str {
        "E2bEnvironments"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.settings.erase(),
            self.environments.erase(),
            self.methods.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        let cache_root = self.cache_root.clone();
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            let environments = ctx.require_at(&self.environments)?;
            let methods = ctx.require_at(&self.methods)?;
            let manager = Arc::new(E2bEnvironments::new(
                ctx.root_ctx(),
                settings,
                environments,
                cache_root,
            ));

            let cleanup_owner = manager.clone();
            ctx.effect(move || async move {
                cleanup_owner.disconnect_all().await;
                Ok(())
            })?;
            ctx.provide_as::<E2bEnvironments>(manager.clone())?;

            ManagementMethods::register_handler(
                &methods,
                ctx,
                "environments.e2b",
                vec![
                    MethodDecl::new("environments.e2b.connect", true, Interruption::Report),
                    MethodDecl::new("environments.e2b.disconnect", true, Interruption::Report),
                    MethodDecl::new("environments.e2b.status", false, Interruption::Report),
                ],
                Arc::new(move |call, _, _| {
                    let MethodCall {
                        method,
                        params: value,
                        ..
                    } = call;
                    let manager = manager.clone();
                    Box::pin(async move {
                        match method.as_str() {
                            "environments.e2b.connect" => {
                                let request: E2bConnectRequest = params(value)?;
                                let connected =
                                    manager.connect(request).await.map_err(map_rpc_error)?;
                                reply(connected)
                            }
                            "environments.e2b.disconnect" => {
                                let request: E2bDisconnectRequest = params(value)?;
                                let target = MountTarget::remote(request.name)
                                    .map_err(|error| RpcError::invalid(error.to_string()))?;
                                let disconnected =
                                    manager.disconnect(&target).await.map_err(map_rpc_error)?;
                                reply(E2bDisconnectReply { disconnected })
                            }
                            "environments.e2b.status" => {
                                let _: Empty = params(value)?;
                                let environments = manager.status().await;
                                reply(E2bStatusReply { environments })
                            }
                            other => Err(RpcError::invalid(format!(
                                "unknown e2b environments method: {other}"
                            ))),
                        }
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}

pub(crate) fn map_rpc_error(error: E2bEnvironmentError) -> RpcError {
    match error {
        E2bEnvironmentError::InvalidTarget(_) | E2bEnvironmentError::InvalidArgument(_) => {
            RpcError::invalid(error.to_string())
        }
        E2bEnvironmentError::AlreadyConnected { .. } => {
            RpcError::app(-32000, "e2b_already_connected", error.to_string())
        }
        E2bEnvironmentError::ProvisioningInProgress { .. } => {
            RpcError::app(-32000, "e2b_provisioning_in_progress", error.to_string())
        }
        E2bEnvironmentError::Settings(_) => {
            RpcError::app(-32000, "e2b_settings_invalid", error.to_string())
        }
        E2bEnvironmentError::EndpointBinary { .. } => {
            RpcError::app(-32000, "e2b_binary_unreadable", error.to_string())
        }
        E2bEnvironmentError::EndpointPrepare(_) => {
            RpcError::app(-32000, "e2b_endpoint_prepare_failed", error.to_string())
        }
        E2bEnvironmentError::Link(_) => RpcError::app(-32000, "e2b_link_failed", error.to_string()),
        E2bEnvironmentError::Environment(_) | E2bEnvironmentError::Runtime(_) => {
            RpcError::app(-32000, "e2b_environment_failed", error.to_string())
        }
    }
}

async fn wait_fiber_active(
    view: &FiberView,
    target: &MountTarget,
    deadline: tokio::time::Instant,
) -> Result<(), E2bEnvironmentError> {
    let mut states = view.watch();
    loop {
        let snapshot = states.borrow_and_update().clone();
        match snapshot.state {
            FiberState::Active => return Ok(()),
            FiberState::Failed => {
                let message = snapshot
                    .error
                    .map(|error| error.to_string())
                    .unwrap_or_else(|| "e2b link failed".to_owned());
                return Err(E2bEnvironmentError::Runtime(message));
            }
            FiberState::Disposed => {
                return Err(E2bEnvironmentError::Runtime("e2b link disposed".into()));
            }
            _ => {}
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(E2bEnvironmentError::Environment(
                EnvironmentError::Timeout {
                    target: target.clone(),
                },
            ));
        }
        tokio::select! {
            biased;
            changed = states.changed() => {
                if changed.is_err() {
                    return Err(E2bEnvironmentError::Runtime("e2b link watch closed".into()));
                }
            }
            _ = tokio::time::sleep(remaining) => {
                return Err(E2bEnvironmentError::Environment(
                    EnvironmentError::Timeout {
                        target: target.clone(),
                    },
                ));
            }
        }
    }
}

async fn prepare_endpoint_binary(
    cache_root: &Path,
    prepare_lock: &tokio::sync::Mutex<()>,
    source: &EndpointBinarySource,
    version: &str,
    target: &MountTarget,
    ready_deadline: tokio::time::Instant,
) -> Result<Option<Vec<u8>>, E2bEnvironmentError> {
    let timeout_error = || {
        E2bEnvironmentError::Environment(EnvironmentError::Timeout {
            target: target.clone(),
        })
    };
    match source {
        EndpointBinarySource::Preinstalled => Ok(None),
        EndpointBinarySource::LocalFile(path) => {
            tokio::time::timeout_at(ready_deadline, tokio::fs::read(path))
                .await
                .map_err(|_| timeout_error())?
                .map(Some)
                .map_err(|source| E2bEnvironmentError::EndpointBinary {
                    path: path.display().to_string(),
                    source,
                })
        }
        EndpointBinarySource::Auto {
            platform,
            release_base_url,
        } => {
            let cache_path = endpoint_cache_path(cache_root, version, *platform, release_base_url);
            if let Some(bytes) = read_cached_binary(&cache_path).await {
                return Ok(Some(bytes));
            }
            let _guard = tokio::time::timeout_at(ready_deadline, prepare_lock.lock())
                .await
                .map_err(|_| timeout_error())?;
            if let Some(bytes) = read_cached_binary(&cache_path).await {
                return Ok(Some(bytes));
            }
            let bytes = tokio::time::timeout_at(
                ready_deadline,
                download_and_cache_endpoint(&cache_path, *platform, release_base_url, version),
            )
            .await
            .map_err(|_| timeout_error())??;
            Ok(Some(bytes))
        }
    }
}

fn endpoint_cache_path(
    cache_root: &Path,
    version: &str,
    platform: EndpointPlatform,
    release_base_url: &Url,
) -> PathBuf {
    let normalized = release_base_url.as_str().trim_end_matches('/');
    let source_hash = &sha256_hex(normalized.as_bytes())[..16];
    cache_root
        .join(version)
        .join(platform.as_str())
        .join(source_hash)
        .join("dim-endpoint")
}

async fn read_cached_binary(path: &Path) -> Option<Vec<u8>> {
    let bytes = tokio::fs::read(path).await.ok()?;
    (!bytes.is_empty()).then_some(bytes)
}

async fn download_and_cache_endpoint(
    cache_path: &Path,
    platform: EndpointPlatform,
    release_base_url: &Url,
    version: &str,
) -> Result<Vec<u8>, E2bEnvironmentError> {
    let client = reqwest::Client::builder()
        .connect_timeout(ENDPOINT_DOWNLOAD_CONNECT_TIMEOUT)
        .timeout(ENDPOINT_DOWNLOAD_TIMEOUT)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= MAX_ENDPOINT_REDIRECTS {
                return attempt.error("too many redirects");
            }
            if !is_allowed_release_url(attempt.url()) {
                return attempt.error("refusing disallowed redirect target");
            }
            if let Some(prev) = attempt.previous().last()
                && prev.scheme() == "https"
                && attempt.url().scheme() != "https"
            {
                return attempt.error("refusing HTTPS downgrade on redirect");
            }
            attempt.follow()
        }))
        .build()
        .map_err(|error| {
            E2bEnvironmentError::EndpointPrepare(format!("failed to build HTTP client: {error}"))
        })?;

    let archive_name = format!("dim-endpoint-{}-{version}.tar.gz", platform.as_str());
    let base = release_base_url.as_str().trim_end_matches('/');
    let checksums_url = format!("{base}/SHA256SUMS");
    let archive_url = format!("{base}/{archive_name}");

    let checksums_bytes =
        fetch_bounded(&client, &checksums_url, MAX_CHECKSUMS_BYTES, "SHA256SUMS").await?;
    let checksums_text = String::from_utf8(checksums_bytes).map_err(|error| {
        E2bEnvironmentError::EndpointPrepare(format!("SHA256SUMS is not valid UTF-8: {error}"))
    })?;
    let expected_sha256 = find_sha256_entry(&checksums_text, &archive_name).ok_or_else(|| {
        E2bEnvironmentError::EndpointPrepare(format!("SHA256SUMS does not list `{archive_name}`"))
    })?;

    let archive_bytes = fetch_bounded(
        &client,
        &archive_url,
        MAX_ENDPOINT_ARCHIVE_BYTES,
        &archive_name,
    )
    .await?;
    let actual_sha256 = sha256_hex(&archive_bytes);
    if actual_sha256 != expected_sha256 {
        return Err(E2bEnvironmentError::EndpointPrepare(format!(
            "SHA-256 mismatch for `{archive_name}`: expected {expected_sha256}, got {actual_sha256}"
        )));
    }

    let expected_entry = format!("dim-endpoint-{}/bin/dim-endpoint", platform.as_str());
    let cache_path = cache_path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        extract_and_persist_binary(&archive_bytes, &expected_entry, &cache_path)
    })
    .await
    .map_err(|error| {
        E2bEnvironmentError::EndpointPrepare(format!("endpoint extraction task failed: {error}"))
    })?
}

async fn fetch_bounded(
    client: &reqwest::Client,
    url: &str,
    max_bytes: usize,
    label: &str,
) -> Result<Vec<u8>, E2bEnvironmentError> {
    let mut response = client.get(url).send().await.map_err(|error| {
        E2bEnvironmentError::EndpointPrepare(format!("failed to download {label}: {error}"))
    })?;
    if !response.status().is_success() {
        return Err(E2bEnvironmentError::EndpointPrepare(format!(
            "download {label} returned HTTP {}",
            response.status()
        )));
    }
    if let Some(content_length) = response.content_length()
        && content_length > max_bytes as u64
    {
        return Err(E2bEnvironmentError::EndpointPrepare(format!(
            "{label} exceeds {max_bytes}-byte limit"
        )));
    }
    let mut out = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|error| {
        E2bEnvironmentError::EndpointPrepare(format!("failed reading {label}: {error}"))
    })? {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(E2bEnvironmentError::EndpointPrepare(format!(
                "{label} exceeds {max_bytes}-byte limit"
            )));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

fn find_sha256_entry(checksums: &str, filename: &str) -> Option<String> {
    for line in checksums.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(digest) = parts.next() else {
            continue;
        };
        let Some(name) = parts.next() else {
            continue;
        };
        if parts.next().is_some() {
            continue;
        }
        let normalized_name = name.strip_prefix('*').unwrap_or(name);
        if normalized_name == filename
            && digest.len() == 64
            && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Some(digest.to_ascii_lowercase());
        }
    }
    None
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn extract_and_persist_binary(
    archive_bytes: &[u8],
    expected_entry: &str,
    cache_path: &Path,
) -> Result<Vec<u8>, E2bEnvironmentError> {
    let decoder = GzDecoder::new(archive_bytes);
    let mut archive = tar::Archive::new(decoder);
    let entries = archive.entries().map_err(|error| {
        E2bEnvironmentError::EndpointPrepare(format!("invalid endpoint archive: {error}"))
    })?;
    let mut binary: Option<Vec<u8>> = None;
    for entry_result in entries {
        let entry = entry_result.map_err(|error| {
            E2bEnvironmentError::EndpointPrepare(format!("invalid endpoint archive entry: {error}"))
        })?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path().map_err(|error| {
            E2bEnvironmentError::EndpointPrepare(format!("invalid archive entry path: {error}"))
        })?;
        let normalized = path
            .to_string_lossy()
            .trim_start_matches("./")
            .replace('\\', "/");
        if normalized == expected_entry {
            let mut limited = entry.take((MAX_ENDPOINT_BINARY_BYTES as u64) + 1);
            let mut buf = Vec::new();
            limited.read_to_end(&mut buf).map_err(|error| {
                E2bEnvironmentError::EndpointPrepare(format!(
                    "failed extracting `{expected_entry}`: {error}"
                ))
            })?;
            if buf.len() > MAX_ENDPOINT_BINARY_BYTES {
                return Err(E2bEnvironmentError::EndpointPrepare(format!(
                    "`{expected_entry}` exceeds {MAX_ENDPOINT_BINARY_BYTES}-byte limit"
                )));
            }
            if buf.is_empty() {
                return Err(E2bEnvironmentError::EndpointPrepare(format!(
                    "`{expected_entry}` is empty"
                )));
            }
            binary = Some(buf);
            break;
        }
    }
    let bytes = binary.ok_or_else(|| {
        E2bEnvironmentError::EndpointPrepare(format!(
            "archive is missing regular file `{expected_entry}`"
        ))
    })?;

    if let Some(parent) = cache_path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            E2bEnvironmentError::EndpointPrepare(format!(
                "failed creating endpoint cache directory {}: {error}",
                parent.display()
            ))
        })?;
    }
    let temp_path = cache_path.with_file_name(format!("dim-endpoint.tmp.{}", Uuid::new_v4()));
    let write_result = (|| -> std::io::Result<()> {
        std::fs::write(&temp_path, &bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&temp_path, std::fs::Permissions::from_mode(0o755))?;
        }
        std::fs::rename(&temp_path, cache_path)?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&temp_path);
        return Err(E2bEnvironmentError::EndpointPrepare(format!(
            "failed caching endpoint binary at {}: {error}",
            cache_path.display()
        )));
    }
    Ok(bytes)
}
