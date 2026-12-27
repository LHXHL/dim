use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dim_agent_capabilities::environment::{
    MountTarget, MountTargetError, SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM,
};
use dim_agent_capabilities::methods::{
    Interruption, MethodCall, MethodDecl, RpcError, params, reply,
};
use dim_agent_runtime::Names;
use flate2::read::GzDecoder;
use rutis::Ctx;
use rutis::host::{
    BoxFuture, CtxHost, DynPlugin, Effect, ErrorKind, FiberState, FiberView, Key, TypeKey,
};
use rutis_bridge::session::SessionOptions;
use rutis_bridge::{Close, Session};
use rutis_link_e2b::{
    E2bChannelHandle, E2bClient, E2bError, E2bFileUpload, E2bLinkConfig, E2bProcessSpec,
    E2bSandboxSpec, SandboxInstance, channel_from_process,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use url::Url;
use uuid::Uuid;

use crate::environment::sandbox_settings::{
    ENDPOINT_CONTRACT, EndpointBinarySource, EndpointPlatform, SandboxSettings,
    SandboxSettingsError, default_endpoint_release_version, is_allowed_release_url,
    is_incompatible_endpoint_release_tag, parse_endpoint_binary_source,
};
use crate::environment::{
    EnvironmentError, EnvironmentSnapshot, ExecutionBackend, ExecutionEnvironments,
    ExecutionProviderError, ExecutionProviderTargetStatus, ExecutionProvisionRequest,
    ExecutionProvisionedTarget,
};
use crate::methods::ManagementMethods;
use crate::protocol::Empty;

const DEFAULT_READY_TIMEOUT: Duration = Duration::from_secs(60);
const MIN_SANDBOX_TIMEOUT_SECONDS: u64 = 10;
const MAX_SANDBOX_TIMEOUT_SECONDS: u64 = 86400;
const MAX_READY_TIMEOUT_SECONDS: u64 = 3600;
const REMOVE_WAIT_TIMEOUT: Duration = Duration::from_secs(10);
const SANDBOX_DELETE_TIMEOUT: Duration = Duration::from_secs(15);
const STAGE_CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);
static UPLOAD_STAGE_SEQ: AtomicU64 = AtomicU64::new(0);

type DeleteOutcome = Result<(), ExecutionProviderError>;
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
    handle: ManagedE2bHandle,
    template: String,
    remote_root: String,
    owner: SandboxOwner,
}

enum ClaimRemoval {
    Closing,
    NotOwned,
    Cleaning {
        done: watch::Receiver<bool>,
        delete_outcome: Option<watch::Receiver<Option<DeleteOutcome>>>,
    },
}

enum TargetSlot {
    Connecting {
        attempt: u64,
        view: Option<FiberView>,
        delete_outcome: Option<watch::Receiver<Option<DeleteOutcome>>>,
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
    fn mount_plugin(
        &mut self,
        root: &Ctx,
        plugin: ManagedE2bLinkPlugin,
        delete_outcome: watch::Receiver<Option<DeleteOutcome>>,
    ) -> Option<FiberView> {
        let mut state = self.state.lock().unwrap();
        if !state.closing
            && let Some(TargetSlot::Connecting {
                attempt,
                view: slot_view,
                delete_outcome: slot_outcome,
                ..
            }) = state.slots.get_mut(&self.target)
            && *attempt == self.attempt
        {
            let view = root.plugin(plugin);
            *slot_view = Some(view.clone());
            *slot_outcome = Some(delete_outcome);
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

fn generated_e2b_target_name() -> String {
    let suffix = Uuid::new_v4().simple().to_string();
    format!("e2b-{}", &suffix[..8])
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
                    resolved.endpoint_default_release,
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
        link_config.sandbox = E2bSandboxSpec {
            template: template.clone(),
            timeout,
            renew_interval: resolved.renew_interval,
            renew_timeout: resolved.renew_timeout,
            ..E2bSandboxSpec::default()
        };

        let (plugin, handle) = match ManagedE2bLinkPlugin::new(target.clone(), link_config) {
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
        let Some(view) = guard.mount_plugin(&self.root, plugin, handle.delete_outcome()) else {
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
                &[SERVICE_FILE_STORAGE, SERVICE_HOST_PLATFORM],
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
    ) -> ClaimRemoval {
        if state.closing {
            return ClaimRemoval::Closing;
        }
        let owns_slot = match state.slots.get(target) {
            Some(TargetSlot::Connected(entry)) => entry.owner.matches_claim(claim_id),
            Some(TargetSlot::Connecting { owner, .. }) => owner.matches_claim(claim_id),
            _ => false,
        };
        if !owns_slot {
            return ClaimRemoval::NotOwned;
        }
        match state.slots.remove(target) {
            Some(TargetSlot::Connected(entry)) => ClaimRemoval::Cleaning {
                done: spawn_cleaning(
                    state,
                    &self.state,
                    target.clone(),
                    entry.view,
                    &self.environments,
                    &self.cleanup_tasks,
                    &self.runtime,
                ),
                delete_outcome: Some(entry.handle.delete_outcome()),
            },
            Some(TargetSlot::Connecting {
                view: Some(view),
                delete_outcome,
                ..
            }) => ClaimRemoval::Cleaning {
                done: spawn_cleaning(
                    state,
                    &self.state,
                    target.clone(),
                    view,
                    &self.environments,
                    &self.cleanup_tasks,
                    &self.runtime,
                ),
                delete_outcome,
            },
            _ => ClaimRemoval::NotOwned,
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

    async fn disconnect_claim(
        &self,
        claim_id: u64,
        target: &MountTarget,
    ) -> Result<(), ExecutionProviderError> {
        let removal = {
            let mut state = self.state.lock().unwrap();
            self.remove_claimed_slot(&mut state, claim_id, target)
        };
        match removal {
            ClaimRemoval::Closing => Err(ExecutionProviderError::ProviderFailed {
                code: "e2b_rollback_failed",
                message: format!(
                    "e2b environment manager closed before rollback of `{target}` was confirmed"
                ),
            }),
            ClaimRemoval::NotOwned => Ok(()),
            ClaimRemoval::Cleaning {
                mut done,
                delete_outcome,
            } => {
                let _ = done.wait_for(|finished| *finished).await;
                if let Some(outcome_rx) = delete_outcome {
                    read_delete_outcome(&outcome_rx, target)?;
                }
                Ok(())
            }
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
                                delete_outcome: None,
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
        self.disconnect_inner(target)
            .await
            .map(|(disconnected, _)| disconnected)
    }

    async fn disconnect_inner(
        &self,
        target: &MountTarget,
    ) -> Result<(bool, Option<watch::Receiver<Option<DeleteOutcome>>>), E2bEnvironmentError> {
        let (cleanup_done, disconnected, delete_outcome) = {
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
                    Some(entry.handle.delete_outcome()),
                ),
                Some(TargetSlot::Connecting {
                    view: Some(view),
                    delete_outcome,
                    ..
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
                    delete_outcome,
                ),
                Some(TargetSlot::Connecting { view: None, .. }) => return Ok((true, None)),
                Some(TargetSlot::Cleaning { done }) => {
                    let wait = done.clone();
                    state
                        .slots
                        .insert(target.clone(), TargetSlot::Cleaning { done });
                    (Some(wait), false, None)
                }
                None => return Ok((false, None)),
            }
        };
        if let Some(mut done) = cleanup_done {
            let _ = done.wait_for(|finished| *finished).await;
        }
        Ok((disconnected, delete_outcome))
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
        let entries: Vec<(
            MountTarget,
            ManagedE2bHandle,
            String,
            String,
            Option<String>,
        )> = {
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

impl ExecutionBackend for E2bEnvironments {
    fn name(&self) -> &str {
        crate::protocol::EnvProvisionProvider::E2B
    }

    fn supports_on_demand(&self) -> bool {
        false
    }

    fn default_target_name(&self) -> String {
        generated_e2b_target_name()
    }

    fn provision<'a>(
        &'a self,
        request: ExecutionProvisionRequest,
        cancel: tokio_util::sync::CancellationToken,
    ) -> BoxFuture<'a, Result<ExecutionProvisionedTarget, ExecutionProviderError>> {
        Box::pin(async move {
            let name = match request.target {
                Some(target) => {
                    if target.is_local() {
                        return Err(ExecutionProviderError::InvalidArgument(
                            "local environment cannot be provisioned".into(),
                        ));
                    }
                    target.as_str().to_owned()
                }
                None => generated_e2b_target_name(),
            };
            let owner = match request.claim_id {
                Some(claim_id) => SandboxOwner::PendingSession {
                    claim_id,
                    session_id: request.owner_session,
                },
                None => match request
                    .owner_session
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                {
                    Some(session_id) => SandboxOwner::Session(session_id.to_owned()),
                    None => SandboxOwner::Standalone,
                },
            };
            let cancel_target = MountTarget::remote(name.clone()).unwrap_or(MountTarget::Local);
            let connect_request = E2bConnectRequest {
                name,
                template: None,
                timeout_seconds: None,
                remote_root: request.remote_root,
                endpoint_binary: None,
                remote_binary_path: None,
                ready_timeout_seconds: None,
                owner_session: None,
            };
            let reply = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    return Err(ExecutionProviderError::Cancelled {
                        target: cancel_target,
                    });
                }
                result = self.connect_with_owner(connect_request, owner) => {
                    result.map_err(map_provider_error)?
                }
            };
            Ok(ExecutionProvisionedTarget {
                target: reply.status.target,
                remote_root: reply.status.remote_root,
                environment: reply.environment,
            })
        })
    }

    fn status(&self) -> BoxFuture<'_, Vec<ExecutionProviderTargetStatus>> {
        Box::pin(async move {
            self.status()
                .await
                .into_iter()
                .map(|entry| ExecutionProviderTargetStatus {
                    provider: crate::protocol::EnvProvisionProvider::E2B.to_owned(),
                    target: entry.target,
                    remote_root: Some(entry.remote_root),
                    owner_session: entry.owner_session,
                })
                .collect()
        })
    }

    fn teardown<'a>(
        &'a self,
        target: &'a MountTarget,
    ) -> BoxFuture<'a, Result<bool, ExecutionProviderError>> {
        Box::pin(async move {
            let (disconnected, delete_outcome) = self
                .disconnect_inner(target)
                .await
                .map_err(map_provider_error)?;
            if let Some(outcome_rx) = delete_outcome {
                read_delete_outcome(&outcome_rx, target)?;
            }
            Ok(disconnected)
        })
    }

    fn manages(&self, target: &MountTarget) -> bool {
        E2bEnvironments::manages(self, target)
    }

    fn bind_owner_session(&self, target: &MountTarget, session_id: String) -> bool {
        E2bEnvironments::bind_owner_session(self, target, session_id)
    }

    fn teardown_if_owned_by<'a>(
        &'a self,
        target: &'a MountTarget,
        session_id: &'a str,
    ) -> BoxFuture<'a, Result<bool, ExecutionProviderError>> {
        Box::pin(async move {
            self.disconnect_if_owned_by(target, session_id)
                .await
                .map_err(map_provider_error)
        })
    }

    fn teardown_owned_by<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.disconnect_owned_by(session_id).await;
        })
    }

    fn claims_intact(&self, claim_id: u64, targets: &[MountTarget]) -> bool {
        E2bEnvironments::claims_intact(self, claim_id, targets)
    }

    fn commit_claim_owner(&self, claim_id: u64, targets: &[MountTarget], session_id: &str) -> bool {
        E2bEnvironments::commit_claim_owner(self, claim_id, targets, session_id)
    }

    fn rollback_claim<'a>(
        &'a self,
        claim_id: u64,
        target: &'a MountTarget,
    ) -> BoxFuture<'a, Result<(), ExecutionProviderError>> {
        Box::pin(async move { self.disconnect_claim(claim_id, target).await })
    }

    fn schedule_rollback_claim(&self, claim_id: u64, target: &MountTarget) {
        self.schedule_disconnect_claim(claim_id, target);
    }
}

fn read_delete_outcome(
    outcome_rx: &watch::Receiver<Option<DeleteOutcome>>,
    target: &MountTarget,
) -> Result<(), ExecutionProviderError> {
    match outcome_rx.borrow().clone() {
        Some(result) => result,
        None => Err(ExecutionProviderError::ProviderFailed {
            code: "e2b_rollback_failed",
            message: format!("E2B sandbox deletion for `{target}` did not report an outcome"),
        }),
    }
}

async fn confirm_sandbox_deleted(
    client: &E2bClient,
    sandbox_id: &str,
    target: &MountTarget,
) -> Result<(), ExecutionProviderError> {
    tokio::time::timeout(SANDBOX_DELETE_TIMEOUT, client.kill_sandbox(sandbox_id))
        .await
        .map_err(|_| ExecutionProviderError::Timeout {
            target: target.clone(),
        })?
        .map(|_| ())
        .map_err(|error| ExecutionProviderError::ProviderFailed {
            code: "e2b_rollback_failed",
            message: format!("failed to confirm E2B sandbox `{sandbox_id}` deletion: {error}"),
        })
}

#[derive(Clone)]
struct ManagedE2bActive {
    client: Arc<E2bClient>,
    target: MountTarget,
    sandbox_id: String,
    channel: E2bChannelHandle,
    renew_cancel: CancellationToken,
    renew_tasks: TaskTracker,
    cleaned_up: Arc<AtomicBool>,
    delete_outcome_tx: Arc<watch::Sender<Option<DeleteOutcome>>>,
}

impl ManagedE2bActive {
    async fn close_and_delete(&self) {
        if self.cleaned_up.swap(true, Ordering::AcqRel) {
            return;
        }
        self.renew_cancel.cancel();
        self.renew_tasks.close();
        self.channel.close(Close::Done);
        self.channel.wait_closed().await;
        self.renew_tasks.wait().await;
        let outcome = confirm_sandbox_deleted(&self.client, &self.sandbox_id, &self.target).await;
        let _ = self.delete_outcome_tx.send(Some(outcome));
    }
}

#[derive(Clone)]
struct ManagedE2bHandle {
    state: Arc<tokio::sync::Mutex<Option<ManagedE2bActive>>>,
    delete_outcome: watch::Receiver<Option<DeleteOutcome>>,
}

impl ManagedE2bHandle {
    async fn sandbox_id(&self) -> Option<String> {
        self.state
            .lock()
            .await
            .as_ref()
            .map(|active| active.sandbox_id.clone())
    }

    async fn pid(&self) -> Option<u32> {
        self.state
            .lock()
            .await
            .as_ref()
            .map(|active| active.channel.pid())
    }

    async fn set_timeout(&self, timeout: Duration) -> Result<(), E2bError> {
        let active = self
            .state
            .lock()
            .await
            .clone()
            .ok_or_else(|| E2bError::Transport("e2b link is not active".into()))?;
        active.client.set_timeout(&active.sandbox_id, timeout).await
    }

    fn delete_outcome(&self) -> watch::Receiver<Option<DeleteOutcome>> {
        self.delete_outcome.clone()
    }
}

struct ManagedE2bLinkPlugin {
    target: MountTarget,
    config: E2bLinkConfig,
    state: Arc<tokio::sync::Mutex<Option<ManagedE2bActive>>>,
    delete_outcome_tx: Arc<watch::Sender<Option<DeleteOutcome>>>,
}

impl ManagedE2bLinkPlugin {
    fn new(
        target: MountTarget,
        config: E2bLinkConfig,
    ) -> Result<(Self, ManagedE2bHandle), E2bError> {
        config.validate()?;
        let state = Arc::new(tokio::sync::Mutex::new(None));
        let (delete_outcome_tx, delete_outcome) = watch::channel(None);
        Ok((
            Self {
                target,
                config,
                state: state.clone(),
                delete_outcome_tx: Arc::new(delete_outcome_tx),
            },
            ManagedE2bHandle {
                state,
                delete_outcome,
            },
        ))
    }
}

impl DynPlugin for ManagedE2bLinkPlugin {
    fn name(&self) -> &str {
        "E2bLink"
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let runtime = tokio::runtime::Handle::current();
            let client = match E2bClient::new(
                self.config.endpoints.clone(),
                self.config.api_key.clone(),
                self.config.limits.request_timeout,
            ) {
                Ok(client) => Arc::new(client),
                Err(error) => {
                    let _ = self.delete_outcome_tx.send(Some(Ok(())));
                    return Err(rutis::Error::from(ErrorKind::PluginFailed(Box::new(error))));
                }
            };
            let mut sandbox = match create_sandbox_retaining_id(&self.config, &client).await {
                Ok(sandbox) => sandbox,
                Err(error) => {
                    let _ = self.delete_outcome_tx.send(Some(Ok(())));
                    return Err(rutis::Error::from(ErrorKind::PluginFailed(Box::new(error))));
                }
            };
            if self.config.endpoints.sandbox_url.is_none() {
                match self
                    .config
                    .endpoints
                    .resolve_envd_url(&sandbox.sandbox_id, sandbox.domain.as_deref())
                {
                    Ok(envd_url) => sandbox.envd_url = envd_url,
                    Err(error) => {
                        let outcome =
                            confirm_sandbox_deleted(&client, &sandbox.sandbox_id, &self.target)
                                .await;
                        let cleanup_error = outcome.as_ref().err().cloned();
                        let _ = self.delete_outcome_tx.send(Some(outcome));
                        return Err(plugin_failed_with_cleanup(error, cleanup_error));
                    }
                }
            }

            let renew_cancel = CancellationToken::new();
            let renew_drop_guard = renew_cancel.clone().drop_guard();
            let renew_tasks = TaskTracker::new();
            if let Some(interval) = self.config.sandbox.renew_interval {
                let renew_client = client.clone();
                let sandbox_id = sandbox.sandbox_id.clone();
                let renew_timeout = self.config.sandbox.renew_timeout;
                let cancel = renew_cancel.clone();
                renew_tasks.spawn_on(
                    async move {
                        let Some(first_tick) = tokio::time::Instant::now().checked_add(interval)
                        else {
                            return;
                        };
                        let mut ticker = tokio::time::interval_at(first_tick, interval);
                        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                        loop {
                            tokio::select! {
                                biased;
                                _ = cancel.cancelled() => break,
                                _ = ticker.tick() => {
                                    if let Err(error) = renew_client
                                        .set_timeout(&sandbox_id, renew_timeout)
                                        .await
                                    {
                                        tracing::warn!(
                                            sandbox_id = %sandbox_id,
                                            %error,
                                            "failed to renew e2b sandbox timeout"
                                        );
                                    }
                                }
                            }
                        }
                    },
                    &runtime,
                );
            }
            renew_tasks.close();

            let stream = match prepare_and_start_e2b(&client, &sandbox, &self.config).await {
                Ok(stream) => stream,
                Err(error) => {
                    renew_cancel.cancel();
                    renew_tasks.wait().await;
                    let outcome =
                        confirm_sandbox_deleted(&client, &sandbox.sandbox_id, &self.target).await;
                    let cleanup_error = outcome.as_ref().err().cloned();
                    let _ = self.delete_outcome_tx.send(Some(outcome));
                    return Err(plugin_failed_with_cleanup(error, cleanup_error));
                }
            };

            let (channel, channel_handle) = channel_from_process(
                (*client).clone(),
                sandbox.clone(),
                stream,
                self.config.limits.clone(),
                self.config.stderr_sink.clone(),
                &runtime,
            );
            let active = ManagedE2bActive {
                client,
                target: self.target.clone(),
                sandbox_id: sandbox.sandbox_id,
                channel: channel_handle,
                renew_cancel,
                renew_tasks,
                cleaned_up: Arc::new(AtomicBool::new(false)),
                delete_outcome_tx: self.delete_outcome_tx.clone(),
            };
            renew_drop_guard.disarm();

            let options = SessionOptions {
                outbound_limit: self.config.limits.outbound_limit,
                ..SessionOptions::from_environment()
            };
            let session = ctx.plugin(Session::new(channel).options(options));
            if let Err(error) = wait_session_active(&session).await {
                let _ = session.dispose().await;
                active.close_and_delete().await;
                return Err(error);
            }

            *self.state.lock().await = Some(active.clone());
            let state = self.state.clone();
            let cleanup_active = active.clone();
            if let Err(error) = ctx.effect(move || async move {
                *state.lock().await = None;
                cleanup_active.close_and_delete().await;
                Ok(())
            }) {
                *self.state.lock().await = None;
                let _ = session.dispose().await;
                active.close_and_delete().await;
                return Err(error);
            }
            Ok(Effect::Done)
        })
    }
}

async fn create_sandbox_retaining_id(
    config: &E2bLinkConfig,
    client: &E2bClient,
) -> Result<SandboxInstance, E2bError> {
    if config.endpoints.sandbox_url.is_some() {
        return client.create_sandbox(&config.sandbox).await;
    }
    let mut deferred_endpoints = config.endpoints.clone();
    deferred_endpoints.sandbox_url = Some(config.endpoints.api_url.clone());
    let create_client = E2bClient::new(
        deferred_endpoints,
        config.api_key.clone(),
        config.limits.request_timeout,
    )?;
    create_client.create_sandbox(&config.sandbox).await
}

fn plugin_failed_with_cleanup(
    error: E2bError,
    cleanup_error: Option<ExecutionProviderError>,
) -> rutis::Error {
    match cleanup_error {
        Some(cleanup_error) => rutis::Error::from(ErrorKind::PluginFailed(Box::new(
            std::io::Error::other(format!("{error}; sandbox cleanup failed: {cleanup_error}")),
        ))),
        None => rutis::Error::from(ErrorKind::PluginFailed(Box::new(error))),
    }
}

async fn prepare_and_start_e2b(
    client: &E2bClient,
    sandbox: &SandboxInstance,
    config: &E2bLinkConfig,
) -> Result<rutis_link_e2b::ProcessStream, E2bError> {
    let mut executable_paths = Vec::new();
    let chunk_limit = config.limits.upload_chunk_bytes.max(1);
    for upload in &config.uploads {
        upload_e2b_payload(
            client,
            sandbox,
            &upload.remote_path,
            &upload.bytes,
            chunk_limit,
            config.process.user.as_deref(),
            config.limits.request_timeout,
        )
        .await?;
        if upload.executable {
            executable_paths.push(upload.remote_path.clone());
        }
    }
    if !executable_paths.is_empty() {
        let mut args = Vec::with_capacity(executable_paths.len() + 2);
        args.push("+x".to_owned());
        args.push("--".to_owned());
        args.extend(executable_paths);
        let mut chmod_spec = E2bProcessSpec::new("chmod", args);
        chmod_spec.user = config.process.user.clone();
        let output = client
            .run_command(sandbox, &chmod_spec, config.limits.request_timeout)
            .await?;
        if output.exit_code != 0 {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(E2bError::ProcessExited {
                exit_code: output.exit_code,
                status: output.status,
                error: Some(format!("chmod +x failed: {}", stderr.trim())),
            });
        }
    }
    let max_frame_bytes = config
        .limits
        .max_message
        .saturating_mul(2)
        .saturating_add(64 * 1024);
    client
        .start_process(
            sandbox,
            &config.process,
            true,
            config.limits.keepalive_interval_secs,
            config.limits.start_timeout,
            max_frame_bytes,
        )
        .await
}

fn e2b_upload_stage_dir(remote_path: &str) -> String {
    let parent = match remote_path.rfind('/') {
        Some(0) => "/",
        Some(pos) => &remote_path[..pos],
        None => ".",
    };
    let seq = UPLOAD_STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    let prefix = parent.trim_end_matches('/');
    if prefix.is_empty() {
        format!("/.rutis-upload-{pid}-{nanos}-{seq}")
    } else {
        format!("{prefix}/.rutis-upload-{pid}-{nanos}-{seq}")
    }
}

async fn remove_e2b_stage_dir(
    client: &E2bClient,
    sandbox: &SandboxInstance,
    stage_dir: &str,
    user: Option<&str>,
) {
    let mut rm_spec = E2bProcessSpec::new("rm", ["-rf", "--", stage_dir]);
    rm_spec.user = user.map(ToOwned::to_owned);
    let _ = tokio::time::timeout(
        STAGE_CLEANUP_TIMEOUT,
        client.run_command(sandbox, &rm_spec, STAGE_CLEANUP_TIMEOUT),
    )
    .await;
}

async fn upload_e2b_payload(
    client: &E2bClient,
    sandbox: &SandboxInstance,
    remote_path: &str,
    bytes: &[u8],
    chunk_limit: usize,
    user: Option<&str>,
    timeout: Duration,
) -> Result<(), E2bError> {
    if bytes.len() <= chunk_limit {
        return client.upload_file(sandbox, remote_path, bytes, user).await;
    }
    let stage_dir = e2b_upload_stage_dir(remote_path);
    let mut mkdir_spec = E2bProcessSpec::new("mkdir", ["-p", "--", &stage_dir]);
    mkdir_spec.user = user.map(ToOwned::to_owned);
    let mkdir_output = client.run_command(sandbox, &mkdir_spec, timeout).await?;
    if mkdir_output.exit_code != 0 {
        let stderr = String::from_utf8_lossy(&mkdir_output.stderr);
        return Err(E2bError::ProcessExited {
            exit_code: mkdir_output.exit_code,
            status: mkdir_output.status,
            error: Some(format!(
                "failed to create upload staging directory: {}",
                stderr.trim()
            )),
        });
    }
    let mut parts = Vec::new();
    for (idx, chunk) in bytes.chunks(chunk_limit).enumerate() {
        let part_path = format!("{stage_dir}/part-{idx:06}");
        if let Err(error) = client.upload_file(sandbox, &part_path, chunk, user).await {
            remove_e2b_stage_dir(client, sandbox, &stage_dir, user).await;
            return Err(error);
        }
        parts.push(part_path);
    }
    let assemble_script = concat!(
        "out=$1; stage=$2; shift 2; ",
        "cat -- \"$@\" > \"$stage/assembled\" && ",
        "mv -f -- \"$stage/assembled\" \"$out\"; ",
        "status=$?; rm -rf -- \"$stage\"; exit \"$status\""
    );
    let mut args = vec![
        "-c".to_owned(),
        assemble_script.to_owned(),
        "sh".to_owned(),
        remote_path.to_owned(),
        stage_dir.clone(),
    ];
    args.extend(parts);
    let mut spec = E2bProcessSpec::new("/bin/sh", args);
    spec.user = user.map(ToOwned::to_owned);
    let output = match client.run_command(sandbox, &spec, timeout).await {
        Ok(output) => output,
        Err(error) => {
            remove_e2b_stage_dir(client, sandbox, &stage_dir, user).await;
            return Err(error);
        }
    };
    if output.exit_code != 0 {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(E2bError::ProcessExited {
            exit_code: output.exit_code,
            status: output.status,
            error: Some(format!(
                "failed to assemble uploaded file: {}",
                stderr.trim()
            )),
        });
    }
    Ok(())
}

async fn wait_session_active(view: &FiberView) -> rutis::Result<()> {
    let mut states = view.watch();
    loop {
        let snapshot = states.borrow_and_update().clone();
        match snapshot.state {
            FiberState::Active => return Ok(()),
            FiberState::Failed => {
                let message = snapshot
                    .error
                    .map(|error| error.to_string())
                    .unwrap_or_else(|| "session failed".to_owned());
                return Err(rutis::Error::from(ErrorKind::PluginFailed(Box::new(
                    std::io::Error::other(message),
                ))));
            }
            FiberState::Disposed => {
                return Err(rutis::Error::from(ErrorKind::PluginFailed(Box::new(
                    std::io::Error::other("session disposed"),
                ))));
            }
            _ => {
                if states.changed().await.is_err() {
                    return Err(rutis::Error::from(ErrorKind::PluginFailed(Box::new(
                        std::io::Error::other("session watch closed"),
                    ))));
                }
            }
        }
    }
}

fn map_provider_error(error: E2bEnvironmentError) -> ExecutionProviderError {
    match error {
        E2bEnvironmentError::InvalidTarget(_) | E2bEnvironmentError::InvalidArgument(_) => {
            ExecutionProviderError::InvalidArgument(error.to_string())
        }
        E2bEnvironmentError::AlreadyConnected { .. } => ExecutionProviderError::ProviderFailed {
            code: "e2b_already_connected",
            message: error.to_string(),
        },
        E2bEnvironmentError::ProvisioningInProgress { .. } => {
            ExecutionProviderError::ProviderFailed {
                code: "e2b_provisioning_in_progress",
                message: error.to_string(),
            }
        }
        E2bEnvironmentError::Settings(_) => ExecutionProviderError::ProviderFailed {
            code: "e2b_settings_invalid",
            message: error.to_string(),
        },
        E2bEnvironmentError::EndpointBinary { .. } => ExecutionProviderError::ProviderFailed {
            code: "e2b_binary_unreadable",
            message: error.to_string(),
        },
        E2bEnvironmentError::EndpointPrepare(_) => ExecutionProviderError::ProviderFailed {
            code: "e2b_endpoint_prepare_failed",
            message: error.to_string(),
        },
        E2bEnvironmentError::Link(_) => ExecutionProviderError::ProviderFailed {
            code: "e2b_link_failed",
            message: error.to_string(),
        },
        E2bEnvironmentError::Environment(_) | E2bEnvironmentError::Runtime(_) => {
            ExecutionProviderError::ProviderFailed {
                code: "e2b_environment_failed",
                message: error.to_string(),
            }
        }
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
                environments.clone(),
                cache_root,
            ));

            let cleanup_owner = manager.clone();
            ctx.effect(move || async move {
                cleanup_owner.disconnect_all().await;
                Ok(())
            })?;
            environments.register_provider(ctx, manager.clone())?;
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

fn is_elf_binary(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && &bytes[..4] == b"\x7fELF"
}

fn has_file_storage_contract(bytes: &[u8]) -> bool {
    let needle = SERVICE_FILE_STORAGE.as_bytes();
    bytes.windows(needle.len()).any(|window| window == needle)
}

fn matches_target_elf(bytes: &[u8], platform: EndpointPlatform) -> bool {
    if bytes.len() < 20 || !is_elf_binary(bytes) {
        return false;
    }
    if bytes[4] != 2 || bytes[5] != 1 {
        return false;
    }
    let machine = u16::from_le_bytes([bytes[18], bytes[19]]);
    let expected = match platform {
        EndpointPlatform::LinuxX64 => 62,
        EndpointPlatform::LinuxArm64 => 183,
    };
    machine == expected && has_file_storage_contract(bytes)
}

fn local_endpoint_candidates(exe: &Path, platform: EndpointPlatform) -> Vec<PathBuf> {
    let Some(exe_dir) = exe.parent() else {
        return Vec::new();
    };
    let mut candidates = vec![exe_dir.join("dim-endpoint")];
    if let Some(parent) = exe_dir.parent() {
        candidates.push(parent.join("dim-endpoint"));
    }
    let triples: &[&str] = match platform {
        EndpointPlatform::LinuxX64 => &["x86_64-unknown-linux-gnu", "x86_64-unknown-linux-musl"],
        EndpointPlatform::LinuxArm64 => {
            &["aarch64-unknown-linux-gnu", "aarch64-unknown-linux-musl"]
        }
    };
    for ancestor in exe_dir.ancestors() {
        if ancestor.file_name().is_some_and(|name| name == "target") {
            for triple in triples {
                for profile in ["release", "debug"] {
                    candidates.push(ancestor.join(triple).join(profile).join("dim-endpoint"));
                }
            }
            break;
        }
    }
    candidates
}

async fn find_local_endpoint_binary(exe: &Path, platform: EndpointPlatform) -> Option<Vec<u8>> {
    for candidate in local_endpoint_candidates(exe, platform) {
        let Ok(bytes) = tokio::fs::read(&candidate).await else {
            continue;
        };
        if matches_target_elf(&bytes, platform) {
            return Some(bytes);
        }
    }
    None
}

fn validate_endpoint_contract(bytes: &[u8], source: &str) -> Result<(), E2bEnvironmentError> {
    if is_elf_binary(bytes) && !has_file_storage_contract(bytes) {
        return Err(E2bEnvironmentError::EndpointPrepare(format!(
            "{source} does not implement required contract `{ENDPOINT_CONTRACT}` (missing `{SERVICE_FILE_STORAGE}`)"
        )));
    }
    Ok(())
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
            let bytes = tokio::time::timeout_at(ready_deadline, tokio::fs::read(path))
                .await
                .map_err(|_| timeout_error())?
                .map_err(|source| E2bEnvironmentError::EndpointBinary {
                    path: path.display().to_string(),
                    source,
                })?;
            validate_endpoint_contract(&bytes, &path.display().to_string())?;
            Ok(Some(bytes))
        }
        EndpointBinarySource::Auto {
            platform,
            release_base_url,
            default_release,
        } => {
            if is_incompatible_endpoint_release_tag(release_base_url) {
                return Err(E2bEnvironmentError::Settings(
                    SandboxSettingsError::InvalidField {
                        field: "endpointReleaseUrl",
                        message: format!(
                            "endpoint release predates required contract `{ENDPOINT_CONTRACT}` (requires v0.1.0-alpha.43+ or v0.6.0-beta.1+)"
                        ),
                    },
                ));
            }
            if *default_release
                && let Ok(exe) = std::env::current_exe()
                && let Some(bytes) = tokio::time::timeout_at(
                    ready_deadline,
                    find_local_endpoint_binary(&exe, *platform),
                )
                .await
                .map_err(|_| timeout_error())?
            {
                return Ok(Some(bytes));
            }
            let resolved_version = if *default_release {
                default_endpoint_release_version(version)
            } else {
                std::borrow::Cow::Owned(version.to_owned())
            };
            let cache_path =
                endpoint_cache_path(cache_root, &resolved_version, *platform, release_base_url);
            if let Some(bytes) = read_cached_binary(&cache_path).await {
                validate_endpoint_contract(&bytes, &cache_path.display().to_string())?;
                return Ok(Some(bytes));
            }
            let _guard = tokio::time::timeout_at(ready_deadline, prepare_lock.lock())
                .await
                .map_err(|_| timeout_error())?;
            if let Some(bytes) = read_cached_binary(&cache_path).await {
                validate_endpoint_contract(&bytes, &cache_path.display().to_string())?;
                return Ok(Some(bytes));
            }
            let bytes = tokio::time::timeout_at(
                ready_deadline,
                download_and_cache_endpoint(
                    &cache_path,
                    *platform,
                    release_base_url,
                    &resolved_version,
                    *default_release,
                ),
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
        .join(ENDPOINT_CONTRACT)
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
    default_release: bool,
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

    let checksums_bytes = fetch_bounded(
        &client,
        &checksums_url,
        MAX_CHECKSUMS_BYTES,
        "SHA256SUMS",
        default_release,
    )
    .await?;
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
        default_release,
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
    default_release: bool,
) -> Result<Vec<u8>, E2bEnvironmentError> {
    let mut response = client.get(url).send().await.map_err(|error| {
        E2bEnvironmentError::EndpointPrepare(format!("failed to download {label}: {error}"))
    })?;
    if !response.status().is_success() {
        if default_release && response.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(E2bEnvironmentError::EndpointPrepare(format!(
                "release providing endpoint contract `{ENDPOINT_CONTRACT}` \
                 (for example v0.1.0-alpha.43 or v0.6.0-beta.1) is not published yet \
                 (HTTP 404 downloading {label} from {url}); earlier releases advertise retired \
                 `fsHost` and are refused. Build `dim-endpoint` for the target Linux platform \
                 locally or pass `endpointBinary` (`<path>` or \"preinstalled\")"
            )));
        }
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
    validate_endpoint_contract(&bytes, expected_entry)?;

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

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;

    async fn spawn_not_found_server() -> Url {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let _ = socket
                    .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                    .await;
            }
        });
        Url::parse(&format!("http://{addr}/v0.1.0-alpha.43")).unwrap()
    }

    #[tokio::test]
    async fn default_release_404_reports_contract_not_published() {
        let base_url = spawn_not_found_server().await;
        let cache = std::env::temp_dir()
            .join(format!("dim-e2b-404-{}", Uuid::new_v4()))
            .join("dim-endpoint");
        let default_err = download_and_cache_endpoint(
            &cache,
            EndpointPlatform::LinuxX64,
            &base_url,
            "0.1.0-alpha.43",
            true,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            default_err.contains(ENDPOINT_CONTRACT)
                && default_err.contains("not published yet")
                && default_err.contains("endpointBinary"),
            "unexpected default release 404 error: {default_err}"
        );

        let custom_err = download_and_cache_endpoint(
            &cache,
            EndpointPlatform::LinuxX64,
            &base_url,
            "0.1.0-alpha.43",
            false,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            custom_err.contains("HTTP 404") && !custom_err.contains("not published yet"),
            "unexpected custom release 404 error: {custom_err}"
        );
    }

    #[tokio::test]
    async fn incompatible_release_tag_only_rejects_effective_auto_source() {
        let bad_url =
            Url::parse("https://github.com/arcships/dim/releases/download/v0.1.0-alpha.42")
                .unwrap();
        let cache = std::env::temp_dir().join(format!("dim-e2b-tag-{}", Uuid::new_v4()));
        let lock = tokio::sync::Mutex::new(());
        let target = MountTarget::parse("e2b-tag-test").unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);

        let preinstalled = prepare_endpoint_binary(
            &cache,
            &lock,
            &EndpointBinarySource::Preinstalled,
            "0.1.0-alpha.43",
            &target,
            deadline,
        )
        .await
        .unwrap();
        assert!(preinstalled.is_none());

        let auto_err = prepare_endpoint_binary(
            &cache,
            &lock,
            &EndpointBinarySource::Auto {
                platform: EndpointPlatform::LinuxX64,
                release_base_url: bad_url,
                default_release: false,
            },
            "0.1.0-alpha.43",
            &target,
            deadline,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            auto_err.contains(ENDPOINT_CONTRACT) && auto_err.contains("v0.1.0-alpha.43+"),
            "unexpected auto incompatible release error: {auto_err}"
        );
    }
}
