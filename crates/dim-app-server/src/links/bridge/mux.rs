use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use dim_agent_capabilities::environment::MountTarget;
use rutis::Ctx;
use rutis_bridge::{Channel, Close, PeerId};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use super::policy::{
    BridgeAuditLog, BridgePolicy, BridgePolicyError, BridgeRejection, CredentialAuthResult,
    FilterDenialReason, FilterDirection, MatchedCredential, PresentedCredentials,
    RejectionRecordInput, ValidatedBridgePolicy,
};
use super::relay::{
    BridgeRelayError, MountedRelay, RelayState, handshake_peer, mount_handshaken_peer,
    wait_fiber_ended,
};

#[derive(Debug, thiserror::Error)]
pub enum BridgeMuxError {
    #[error("peer {peer_id:?} is not enrolled")]
    UnknownPeer { peer_id: String },
    #[error(transparent)]
    Policy(#[from] BridgePolicyError),
    #[error(transparent)]
    Relay(#[from] BridgeRelayError),
    #[error("bridge authentication rejected")]
    AuthRejected,
    #[error("peer {peer_id:?} is revoked")]
    PeerRevoked { peer_id: String },
    #[error("bridge is shutting down")]
    Closing,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgePeerStatus {
    pub peer_id: String,
    pub target: String,
    pub role: String,
    pub generation: u64,
    pub connected: bool,
    pub revoked: bool,
    pub admitted_inbound_services: Vec<String>,
    pub exported_outbound_services: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeStatusReply {
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub listen_address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub peers: Vec<BridgePeerStatus>,
    pub rejection_count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthenticatedPeer {
    pub peer_id: PeerId,
    pub target: MountTarget,
    pub role: String,
    pub(crate) credential: MatchedCredential,
}

struct ActiveConnection {
    generation: u64,
    state: Arc<RelayState>,
    stop: Option<oneshot::Sender<(Close, String)>>,
    done: tokio::sync::watch::Receiver<bool>,
}

struct PeerSlot {
    generation: AtomicU64,
    lifecycle_lock: Arc<tokio::sync::Mutex<()>>,
    active: Mutex<Option<ActiveConnection>>,
}

impl PeerSlot {
    fn new() -> Self {
        Self {
            generation: AtomicU64::new(0),
            lifecycle_lock: Arc::new(tokio::sync::Mutex::new(())),
            active: Mutex::new(None),
        }
    }
}

pub struct BridgeMux {
    host_ctx: Ctx,
    local_peer_id: PeerId,
    handshake_timeout: Duration,
    policy: Arc<RwLock<ValidatedBridgePolicy>>,
    audit: Arc<BridgeAuditLog>,
    slots: Mutex<BTreeMap<String, Arc<PeerSlot>>>,
    listen_address: Mutex<Option<SocketAddr>>,
    path: String,
    shutdown: CancellationToken,
    accepting: CancellationToken,
    tasks: TaskTracker,
}

impl BridgeMux {
    pub fn new(
        host_ctx: Ctx,
        local_peer_id: PeerId,
        policy: ValidatedBridgePolicy,
        path: String,
        handshake_timeout: Duration,
    ) -> Arc<Self> {
        let shutdown = CancellationToken::new();
        let accepting = shutdown.child_token();
        Arc::new(Self {
            host_ctx,
            local_peer_id,
            handshake_timeout,
            policy: Arc::new(RwLock::new(policy)),
            audit: Arc::new(BridgeAuditLog::default()),
            slots: Mutex::new(BTreeMap::new()),
            listen_address: Mutex::new(None),
            path,
            shutdown,
            accepting,
            tasks: TaskTracker::new(),
        })
    }

    pub(crate) fn set_listen_address(&self, addr: SocketAddr) {
        *self.listen_address.lock().unwrap() = Some(addr);
    }

    pub fn listen_address(&self) -> Option<SocketAddr> {
        *self.listen_address.lock().unwrap()
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn is_closing(&self) -> bool {
        self.accepting.is_cancelled()
    }

    pub fn stop_accepting(&self) {
        self.accepting.cancel();
    }

    pub fn cancel(&self) {
        self.shutdown.cancel();
    }

    pub(crate) fn spawn_accepted(
        self: &Arc<Self>,
        authenticated: AuthenticatedPeer,
        channel: Channel,
        remote_addr: SocketAddr,
    ) {
        if self.accepting.is_cancelled() {
            channel.closer.close(Close::Done);
            return;
        }
        let mux = self.clone();
        self.tasks.spawn(async move {
            if let Err(error) = mux.accept_authenticated(authenticated, channel).await {
                tracing::debug!(
                    %remote_addr,
                    %error,
                    "multiplexed bridge session ended during setup"
                );
            }
        });
    }

    pub fn audit(&self) -> &Arc<BridgeAuditLog> {
        &self.audit
    }

    pub fn rejections(&self, since_seq: Option<u64>, limit: Option<usize>) -> Vec<BridgeRejection> {
        self.audit.list(since_seq, limit)
    }

    pub fn authenticate(
        &self,
        presented: PresentedCredentials<'_>,
    ) -> Result<AuthenticatedPeer, BridgeMuxError> {
        if self.accepting.is_cancelled() {
            return Err(BridgeMuxError::Closing);
        }
        let outcome = self.policy.read().unwrap().authenticate(presented);
        match outcome {
            CredentialAuthResult::Authenticated {
                peer_id,
                target,
                role,
                credential,
            } => Ok(AuthenticatedPeer {
                peer_id,
                target,
                role,
                credential,
            }),
            CredentialAuthResult::Revoked {
                peer_id,
                target,
                role,
            } => {
                self.audit.record(RejectionRecordInput {
                    peer_id: Some(peer_id.as_str().to_owned()),
                    target: Some(target.as_str().to_owned()),
                    role: Some(role),
                    generation: self.current_generation(peer_id.as_str()),
                    direction: FilterDirection::TransportAuth,
                    reason: FilterDenialReason::PeerRevoked,
                    service: None,
                    plugin: None,
                    method: None,
                    detail: format!("revoked peer {} rejected at authentication", peer_id),
                });
                Err(BridgeMuxError::PeerRevoked {
                    peer_id: peer_id.as_str().to_owned(),
                })
            }
            CredentialAuthResult::Unknown => {
                self.audit.record(RejectionRecordInput {
                    peer_id: None,
                    target: None,
                    role: None,
                    generation: 0,
                    direction: FilterDirection::TransportAuth,
                    reason: FilterDenialReason::PeerUnknown,
                    service: None,
                    plugin: None,
                    method: None,
                    detail: "unknown or missing peer credentials".to_owned(),
                });
                Err(BridgeMuxError::AuthRejected)
            }
        }
    }

    pub fn record_missing_credentials(&self) {
        self.audit.record(RejectionRecordInput {
            peer_id: None,
            target: None,
            role: None,
            generation: 0,
            direction: FilterDirection::TransportAuth,
            reason: FilterDenialReason::PeerUnknown,
            service: None,
            plugin: None,
            method: None,
            detail: "missing peer authentication credentials".to_owned(),
        });
    }

    pub async fn accept_with_credentials(
        self: &Arc<Self>,
        presented: PresentedCredentials<'_>,
        channel: Channel,
    ) -> Result<u64, BridgeMuxError> {
        let authenticated = match self.authenticate(presented) {
            Ok(peer) => peer,
            Err(error) => {
                channel.closer.close(Close::Rejected(error.to_string()));
                return Err(error);
            }
        };
        self.accept_authenticated(authenticated, channel).await
    }

    pub async fn accept_authenticated(
        self: &Arc<Self>,
        authenticated: AuthenticatedPeer,
        channel: Channel,
    ) -> Result<u64, BridgeMuxError> {
        if self.accepting.is_cancelled() {
            channel.closer.close(Close::Done);
            return Err(BridgeMuxError::Closing);
        }
        let state = RelayState::new(
            self.host_ctx.clone(),
            authenticated.peer_id.clone(),
            authenticated.target.clone(),
            authenticated.role.clone(),
            self.policy.clone(),
            self.audit.clone(),
        );
        let handshaken = handshake_peer(
            state,
            self.local_peer_id.clone(),
            channel,
            self.handshake_timeout,
            &self.accepting,
        )
        .await?;

        let slot = self.slot_for(authenticated.peer_id.as_str());
        let _lifecycle = slot.lifecycle_lock.lock().await;

        if self.accepting.is_cancelled() {
            handshaken.close_with(Close::Done, "bridge closing");
            return Err(BridgeMuxError::Closing);
        }

        let current_peer = {
            let policy = self.policy.read().unwrap();
            policy.peer(authenticated.peer_id.as_str()).cloned()
        };
        let Some(current_peer) = current_peer else {
            handshaken.close_with(Close::Rejected("peer removed".into()), "peer removed");
            return Err(BridgeMuxError::UnknownPeer {
                peer_id: authenticated.peer_id.as_str().to_owned(),
            });
        };
        if current_peer.revoked {
            handshaken.close_with(Close::Rejected("peer revoked".into()), "peer revoked");
            return Err(BridgeMuxError::PeerRevoked {
                peer_id: authenticated.peer_id.as_str().to_owned(),
            });
        }
        if current_peer.target != authenticated.target
            || current_peer.role != authenticated.role
            || !current_peer.matches_credential(&authenticated.credential)
        {
            let reason = if !current_peer.matches_credential(&authenticated.credential) {
                FilterDenialReason::CredentialChanged
            } else {
                FilterDenialReason::PeerRevoked
            };
            self.audit.record(RejectionRecordInput {
                peer_id: Some(authenticated.peer_id.as_str().to_owned()),
                target: Some(authenticated.target.as_str().to_owned()),
                role: Some(authenticated.role.clone()),
                generation: slot.generation.load(Ordering::Acquire),
                direction: FilterDirection::TransportAuth,
                reason,
                service: None,
                plugin: None,
                method: None,
                detail: format!(
                    "peer {} rejected after handshake because credentials or binding changed",
                    authenticated.peer_id
                ),
            });
            handshaken.close_with(
                Close::Rejected("peer credentials or binding changed".into()),
                "peer credentials or binding changed",
            );
            return Err(BridgeMuxError::AuthRejected);
        }

        let previous = slot.active.lock().unwrap().take();
        if let Some(prev) = previous {
            stop_and_await(prev, Close::Replaced, "replaced by a newer connection").await;
        }

        let generation = slot.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let mounted = mount_handshaken_peer(
            &self.host_ctx,
            handshaken,
            generation,
            self.handshake_timeout,
            &self.accepting,
        )
        .await?;

        let (stop_tx, stop_rx) = oneshot::channel();
        let (done_tx, done_rx) = tokio::sync::watch::channel(false);
        let state = mounted.state.clone();
        *slot.active.lock().unwrap() = Some(ActiveConnection {
            generation,
            state,
            stop: Some(stop_tx),
            done: done_rx,
        });

        let slot_for_task = slot.clone();
        let shutdown = self.shutdown.clone();
        self.tasks.spawn(async move {
            supervise_mounted_relay(mounted, generation, slot_for_task, stop_rx, shutdown).await;
            let _ = done_tx.send(true);
        });

        Ok(generation)
    }

    pub async fn disconnect_peer(&self, peer_id: &str) -> Result<bool, BridgeMuxError> {
        let slot = {
            let policy = self.policy.read().unwrap();
            let exists = policy.peer(peer_id).is_some();
            drop(policy);
            let existing_slot = self.slots.lock().unwrap().get(peer_id).cloned();
            match existing_slot {
                Some(slot) => slot,
                None if exists => return Ok(false),
                None => {
                    return Err(BridgeMuxError::UnknownPeer {
                        peer_id: peer_id.to_owned(),
                    });
                }
            }
        };
        let _lifecycle = slot.lifecycle_lock.lock().await;
        let previous = slot.active.lock().unwrap().take();
        let Some(prev) = previous else {
            return Ok(false);
        };
        stop_and_await(prev, Close::Done, "peer disconnected by server").await;
        Ok(true)
    }

    pub async fn revoke_peer(&self, peer_id: &str) -> Result<bool, BridgeMuxError> {
        let updated = {
            let mut policy = self.policy.write().unwrap();
            let Some(next) = policy.with_peer_revoked(peer_id, true) else {
                return Err(BridgeMuxError::UnknownPeer {
                    peer_id: peer_id.to_owned(),
                });
            };
            *policy = next;
            true
        };
        let slot = self.slots.lock().unwrap().get(peer_id).cloned();
        if let Some(slot) = slot {
            let _lifecycle = slot.lifecycle_lock.lock().await;
            let previous = slot.active.lock().unwrap().take();
            if let Some(prev) = previous {
                stop_and_await(prev, Close::Rejected("peer revoked".into()), "peer revoked").await;
            }
        }
        Ok(updated)
    }

    pub async fn update_policy(&self, policy: BridgePolicy) -> Result<(), BridgeMuxError> {
        let compiled = ValidatedBridgePolicy::compile(policy, Some(&self.local_peer_id))?;
        let previous = {
            let mut guard = self.policy.write().unwrap();
            let prev = guard.clone();
            *guard = compiled.clone();
            prev
        };

        let slots: Vec<(String, Arc<PeerSlot>)> = self
            .slots
            .lock()
            .unwrap()
            .iter()
            .map(|(id, slot)| (id.clone(), slot.clone()))
            .collect();

        for (peer_id, slot) in slots {
            let prev_peer = previous.peer(&peer_id);
            let next_peer = compiled.peer(&peer_id);
            let must_terminate = match (prev_peer, next_peer) {
                (_, None) => Some((Close::Rejected("peer removed".into()), "peer removed")),
                (_, Some(next)) if next.revoked => {
                    Some((Close::Rejected("peer revoked".into()), "peer revoked"))
                }
                (Some(prev), Some(next))
                    if prev.target != next.target
                        || prev.role != next.role
                        || prev.credential_kind != next.credential_kind
                        || prev.credential_digest != next.credential_digest =>
                {
                    Some((
                        Close::Rejected("peer enrollment changed".into()),
                        "peer enrollment changed",
                    ))
                }
                _ => None,
            };
            if let Some((close, reason)) = must_terminate {
                let _lifecycle = slot.lifecycle_lock.lock().await;
                let previous_conn = slot.active.lock().unwrap().take();
                if let Some(prev_conn) = previous_conn {
                    stop_and_await(prev_conn, close, reason).await;
                }
                continue;
            }
            let prev_role = prev_peer.and_then(|peer| previous.role(&peer.role));
            let next_role = next_peer.and_then(|peer| compiled.role(&peer.role));
            if prev_role == next_role {
                continue;
            }
            let outbound_widened = match (prev_role, next_role) {
                (Some(prev), Some(next)) => next.outbound.may_expose_more_than(&prev.outbound),
                (None, Some(next)) => next.outbound.has_any_allowed_service(),
                (_, None) => false,
            };
            let inbound_widened = match (prev_role, next_role) {
                (Some(prev), Some(next)) => next.inbound.may_expose_more_than(&prev.inbound),
                (None, Some(next)) => next.inbound.has_any_allowed_family(),
                (_, None) => false,
            };
            let active_state = slot
                .active
                .lock()
                .unwrap()
                .as_ref()
                .map(|conn| conn.state.clone());
            if let Some(state) = active_state {
                state
                    .reconcile_policy_update(outbound_widened, inbound_widened)
                    .await;
            }
        }

        Ok(())
    }

    pub fn policy_snapshot(&self) -> BridgePolicy {
        self.policy.read().unwrap().raw().clone()
    }

    pub fn status(&self) -> BridgeStatusReply {
        let policy = self.policy.read().unwrap();
        let slots = self.slots.lock().unwrap();
        let peers = policy
            .peers()
            .map(|peer| {
                let slot = slots.get(peer.peer_id.as_str());
                let (generation, connected, admitted_inbound_services, exported_outbound_services) =
                    match slot {
                        Some(slot) => {
                            let generation = slot.generation.load(Ordering::Acquire);
                            let active = slot.active.lock().unwrap();
                            match active.as_ref() {
                                Some(conn) => (
                                    conn.generation,
                                    true,
                                    conn.state.admitted_inbound_services(),
                                    conn.state.exported_outbound_services(),
                                ),
                                None => (generation, false, Vec::new(), Vec::new()),
                            }
                        }
                        None => (0, false, Vec::new(), Vec::new()),
                    };
                BridgePeerStatus {
                    peer_id: peer.peer_id.as_str().to_owned(),
                    target: peer.target.as_str().to_owned(),
                    role: peer.role.clone(),
                    generation,
                    connected,
                    revoked: peer.revoked,
                    admitted_inbound_services,
                    exported_outbound_services,
                }
            })
            .collect();
        BridgeStatusReply {
            enabled: true,
            listen_address: self.listen_address().map(|addr| addr.to_string()),
            path: Some(self.path.clone()),
            peers,
            rejection_count: self.audit.count(),
        }
    }

    pub async fn shutdown(&self) {
        self.shutdown.cancel();
        let slots: Vec<Arc<PeerSlot>> = self.slots.lock().unwrap().values().cloned().collect();
        for slot in slots {
            let _lifecycle = slot.lifecycle_lock.lock().await;
            let previous = slot.active.lock().unwrap().take();
            if let Some(prev) = previous {
                stop_and_await(prev, Close::Done, "bridge shutting down").await;
            }
        }
        self.tasks.close();
        self.tasks.wait().await;
    }

    fn slot_for(&self, peer_id: &str) -> Arc<PeerSlot> {
        let mut slots = self.slots.lock().unwrap();
        slots
            .entry(peer_id.to_owned())
            .or_insert_with(|| Arc::new(PeerSlot::new()))
            .clone()
    }

    fn current_generation(&self, peer_id: &str) -> u64 {
        self.slots
            .lock()
            .unwrap()
            .get(peer_id)
            .map_or(0, |slot| slot.generation.load(Ordering::Acquire))
    }
}

async fn stop_and_await(mut active: ActiveConnection, close: Close, reason: &str) {
    active.state.deactivate();
    if let Some(stop) = active.stop.take() {
        let _ = stop.send((close, reason.to_owned()));
    }
    let _ = active.done.wait_for(|finished| *finished).await;
}

async fn supervise_mounted_relay(
    mounted: MountedRelay,
    generation: u64,
    slot: Arc<PeerSlot>,
    mut stop_rx: oneshot::Receiver<(Close, String)>,
    shutdown: CancellationToken,
) {
    let (close, reason) = tokio::select! {
        biased;
        signal = &mut stop_rx => match signal {
            Ok((close, reason)) => (close, reason),
            Err(_) => (Close::Done, "bridge connection stopped".to_owned()),
        },
        _ = shutdown.cancelled() => (Close::Done, "bridge shutting down".to_owned()),
        _ = mounted.peer_conn.closed() => (Close::Done, "peer disconnected".to_owned()),
        _ = mounted.host_conn.closed() => (Close::Done, "host relay closed".to_owned()),
        _ = wait_fiber_ended(&mounted.session_fiber) => (Close::Done, "host session ended".to_owned()),
    };
    mounted.teardown(close, &reason).await;
    let mut active = slot.active.lock().unwrap();
    if active
        .as_ref()
        .is_some_and(|current| current.generation == generation)
    {
        active.take();
    }
}
