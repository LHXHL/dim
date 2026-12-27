use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use dim_agent_capabilities::environment::{EnvironmentManifest, MountTarget};
use rutis::Ctx;
use rutis::host::{CtxHost, FiberState, FiberView};
use rutis_bridge::channel::{Close, Closer};
use rutis_bridge::session::{
    Connection, Dispatch, Endpoint, Error as SessionError, HostDispatch, Reply,
    Value as SessionValue, WeakConnection, code, host_key, settle,
};
use rutis_bridge::{Channel, PeerId, Session as BridgeSession, memory};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::policy::{
    BridgeAuditLog, FilterDenialReason, FilterDirection, RejectionRecordInput,
    ValidatedBridgePolicy, truncate_utf8_bytes,
};

pub const BRIDGE_FILTER_DENIED_CODE: &str = "bridge_filter_denied";
const REJECTION_DETAIL_NAME_MAX_BYTES: usize = 128;

#[derive(Debug, thiserror::Error)]
pub enum BridgeRelayError {
    #[error("peer handshake failed: {0}")]
    PeerHandshake(String),
    #[error("host session setup failed: {0}")]
    HostSetup(String),
    #[error("bridge is shutting down")]
    Closing,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OffersMessage {
    families: BTreeSet<String>,
    version: u64,
    #[serde(default)]
    since: BTreeMap<String, u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WithdrawMessage {
    name: String,
    version: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct WireRejectionData {
    direction: FilterDirection,
    reason: FilterDenialReason,
    #[serde(skip_serializing_if = "Option::is_none")]
    service: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    plugin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    method: Option<String>,
}

const POLICY_WITHDRAW_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
struct ExportedOutbound {
    source_version: u64,
    plugin: String,
    row: Option<String>,
}

#[derive(Clone, Debug)]
struct InboundServiceRecord {
    peer_version: u64,
    plugin: String,
    row: Option<String>,
}

#[derive(Default)]
struct RelayTables {
    admitted_inbound: BTreeMap<String, InboundServiceRecord>,
    withdrawn_inbound_watermark: BTreeMap<String, u64>,
    exported_outbound: BTreeMap<String, ExportedOutbound>,
    withdrawn_outbound_watermark: BTreeMap<String, u64>,
}

#[derive(Clone, Debug)]
struct PeerOffersSnapshot {
    families: BTreeSet<String>,
    version: u64,
}

pub(crate) struct RelayState {
    host_ctx: Ctx,
    peer_id: PeerId,
    target: MountTarget,
    role: String,
    generation: AtomicU64,
    active: AtomicBool,
    policy: Arc<RwLock<ValidatedBridgePolicy>>,
    audit: Arc<BridgeAuditLog>,
    peer_conn: Mutex<Option<WeakConnection>>,
    host_conn: Mutex<Option<WeakConnection>>,
    peer_offers: Mutex<Option<PeerOffersSnapshot>>,
    host_offer_version: AtomicU64,
    peer_offer_version: AtomicU64,
    inbound_version: AtomicU64,
    outbound_version: AtomicU64,
    tables: Mutex<RelayTables>,
}

impl RelayState {
    pub(crate) fn new(
        host_ctx: Ctx,
        peer_id: PeerId,
        target: MountTarget,
        role: String,
        policy: Arc<RwLock<ValidatedBridgePolicy>>,
        audit: Arc<BridgeAuditLog>,
    ) -> Arc<Self> {
        Arc::new(Self {
            host_ctx,
            peer_id,
            target,
            role,
            generation: AtomicU64::new(0),
            active: AtomicBool::new(false),
            policy,
            audit,
            peer_conn: Mutex::new(None),
            host_conn: Mutex::new(None),
            peer_offers: Mutex::new(None),
            host_offer_version: AtomicU64::new(0),
            peer_offer_version: AtomicU64::new(0),
            inbound_version: AtomicU64::new(0),
            outbound_version: AtomicU64::new(0),
            tables: Mutex::new(RelayTables::default()),
        })
    }

    fn next_inbound_version(&self) -> u64 {
        self.inbound_version.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn next_outbound_version(&self) -> u64 {
        self.outbound_version.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    pub(crate) fn deactivate(&self) {
        self.active.store(false, Ordering::Release);
    }

    fn set_peer_conn(&self, conn: &Connection) {
        *self.peer_conn.lock().unwrap() = Some(conn.downgrade());
    }

    fn attach_host(&self, generation: u64, conn: &Connection) {
        self.generation.store(generation, Ordering::Release);
        *self.host_conn.lock().unwrap() = Some(conn.downgrade());
        self.active.store(true, Ordering::Release);
    }

    fn peer_connection(&self) -> Option<Connection> {
        self.peer_conn
            .lock()
            .unwrap()
            .as_ref()
            .and_then(WeakConnection::upgrade)
    }

    fn host_connection(&self) -> Option<Connection> {
        self.host_conn
            .lock()
            .unwrap()
            .as_ref()
            .and_then(WeakConnection::upgrade)
    }

    pub(crate) fn admitted_inbound_services(&self) -> Vec<String> {
        self.tables
            .lock()
            .unwrap()
            .admitted_inbound
            .keys()
            .cloned()
            .collect()
    }

    pub(crate) fn exported_outbound_services(&self) -> Vec<String> {
        self.tables
            .lock()
            .unwrap()
            .exported_outbound
            .keys()
            .cloned()
            .collect()
    }

    fn record_rejection(
        &self,
        direction: FilterDirection,
        reason: FilterDenialReason,
        service: Option<String>,
        plugin: Option<String>,
        method: Option<String>,
        detail: String,
    ) -> SessionError {
        let entry = self.audit.record(RejectionRecordInput {
            peer_id: Some(self.peer_id.as_str().to_owned()),
            target: Some(self.target.as_str().to_owned()),
            role: Some(self.role.clone()),
            generation: self.generation(),
            direction,
            reason,
            service,
            plugin,
            method,
            detail,
        });
        let data = serde_json::to_value(&WireRejectionData {
            direction: entry.direction,
            reason: entry.reason,
            service: entry.service,
            plugin: entry.plugin,
            method: entry.method,
        })
        .ok();
        SessionError::binding(BRIDGE_FILTER_DENIED_CODE, entry.detail, data)
    }

    fn check_outbound_access(
        &self,
        service: &str,
        plugin: Option<&str>,
        row: Option<&str>,
    ) -> Result<(), FilterDenialReason> {
        if !self.is_active() {
            return Err(FilterDenialReason::GenerationStale);
        }
        let policy = self.policy.read().unwrap();
        let Some(peer) = policy.peer(self.peer_id.as_str()) else {
            return Err(FilterDenialReason::PeerRevoked);
        };
        if peer.revoked {
            return Err(FilterDenialReason::PeerRevoked);
        }
        let Some(role) = policy.role(&peer.role) else {
            return Err(FilterDenialReason::DefaultDeny);
        };
        role.outbound.check_service(service, plugin, row)
    }

    fn check_inbound_announcement(
        &self,
        service: &str,
        plugin: &str,
        row: Option<&str>,
    ) -> Result<(), FilterDenialReason> {
        if !self.is_active() {
            return Err(FilterDenialReason::GenerationStale);
        }
        let policy = self.policy.read().unwrap();
        let Some(peer) = policy.peer(self.peer_id.as_str()) else {
            return Err(FilterDenialReason::PeerRevoked);
        };
        if peer.revoked {
            return Err(FilterDenialReason::PeerRevoked);
        }
        let Some(role) = policy.role(&peer.role) else {
            return Err(FilterDenialReason::FamilyNotAllowlisted);
        };
        role.inbound
            .check_announcement(&self.target, service, plugin, row)
    }

    fn check_inbound_withdraw(&self, service: &str) -> Result<(), FilterDenialReason> {
        if !self.is_active() {
            return Err(FilterDenialReason::GenerationStale);
        }
        let policy = self.policy.read().unwrap();
        let Some(peer) = policy.peer(self.peer_id.as_str()) else {
            return Err(FilterDenialReason::PeerRevoked);
        };
        if peer.revoked {
            return Err(FilterDenialReason::PeerRevoked);
        }
        let Some(role) = policy.role(&peer.role) else {
            return Err(FilterDenialReason::FamilyNotAllowlisted);
        };
        role.inbound.check_withdraw(&self.target, service)
    }

    fn outbound_services_enabled(&self) -> bool {
        let policy = self.policy.read().unwrap();
        policy
            .peer(self.peer_id.as_str())
            .filter(|peer| !peer.revoked)
            .and_then(|peer| policy.role(&peer.role))
            .is_some_and(|role| role.outbound.has_any_allowed_service())
    }

    fn inbound_services_enabled(&self) -> bool {
        let policy = self.policy.read().unwrap();
        policy
            .peer(self.peer_id.as_str())
            .filter(|peer| !peer.revoked)
            .and_then(|peer| policy.role(&peer.role))
            .is_some_and(|role| role.inbound.has_any_allowed_family())
    }

    fn forward_peer_offers_to_host(&self) {
        if !self.is_active() {
            return;
        }
        let Some(host_conn) = self.host_connection() else {
            return;
        };
        let peer_offers_services = self
            .peer_offers
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|offers| offers.families.contains("services"));
        if !peer_offers_services {
            return;
        }
        let version = self.host_offer_version.fetch_add(1, Ordering::AcqRel) + 1;
        let mut families = BTreeSet::new();
        let mut since = BTreeMap::new();
        if self.outbound_services_enabled() {
            families.insert("services".to_owned());
            since.insert("services".to_owned(), version);
        }
        let payload = OffersMessage {
            families,
            version,
            since,
        };
        let Ok(value) = serde_json::to_value(&payload) else {
            return;
        };
        if let Ok(pending) =
            host_conn.invoke_settled("", "link.offers", SessionValue::List(vec![value.into()]))
        {
            tokio::spawn(async move {
                let _ = pending.await;
            });
        }
    }

    fn forward_host_offers_to_peer(&self) {
        if !self.is_active() {
            return;
        }
        let Some(peer_conn) = self.peer_connection() else {
            return;
        };
        let version = self.peer_offer_version.fetch_add(1, Ordering::AcqRel) + 1;
        let mut families = BTreeSet::new();
        let mut since = BTreeMap::new();
        if self.inbound_services_enabled() {
            families.insert("services".to_owned());
            since.insert("services".to_owned(), version);
        }
        let payload = OffersMessage {
            families,
            version,
            since,
        };
        let Ok(value) = serde_json::to_value(&payload) else {
            return;
        };
        if let Ok(pending) =
            peer_conn.invoke_settled("", "link.offers", SessionValue::List(vec![value.into()]))
        {
            tokio::spawn(async move {
                let _ = pending.await;
            });
        }
    }

    fn invoke_outbound_service(
        &self,
        service_name: &str,
        method: &str,
        args: SessionValue,
    ) -> Reply {
        let provider_before = lookup_provider_plugin(&self.host_ctx, service_name);
        let Some((plugin, row)) = provider_before else {
            if let Err(reason) = self.check_outbound_access(service_name, None, None) {
                let short_service =
                    truncate_utf8_bytes(service_name, REJECTION_DETAIL_NAME_MAX_BYTES);
                let short_method = truncate_utf8_bytes(method, REJECTION_DETAIL_NAME_MAX_BYTES);
                return Err(self.record_rejection(
                    FilterDirection::OutboundInvoke,
                    reason,
                    Some(service_name.to_owned()),
                    None,
                    Some(method.to_owned()),
                    format!(
                        "peer {} denied invoking {short_service}.{short_method}",
                        self.peer_id
                    ),
                ));
            }
            return Err(unavailable_service_error(service_name));
        };
        if let Err(reason) = self.check_outbound_access(service_name, Some(&plugin), row.as_deref())
        {
            let short_service = truncate_utf8_bytes(service_name, REJECTION_DETAIL_NAME_MAX_BYTES);
            let short_method = truncate_utf8_bytes(method, REJECTION_DETAIL_NAME_MAX_BYTES);
            return Err(self.record_rejection(
                FilterDirection::OutboundInvoke,
                reason,
                Some(service_name.to_owned()),
                Some(plugin),
                Some(method.to_owned()),
                format!(
                    "peer {} denied invoking {short_service}.{short_method}",
                    self.peer_id
                ),
            ));
        }
        let Some(service) = self
            .host_ctx
            .get_at::<dyn HostDispatch>(&host_key(service_name))
        else {
            return Err(unavailable_service_error(service_name));
        };
        let provider_after = lookup_provider_plugin(&self.host_ctx, service_name);
        if provider_after.as_ref() != Some(&(plugin, row)) {
            return Err(unavailable_service_error(service_name));
        }
        invoke_host_service(service, method.to_owned(), args)
    }

    pub(crate) async fn reconcile_policy_update(
        &self,
        outbound_widened: bool,
        inbound_widened: bool,
    ) {
        if !self.is_active() {
            return;
        }
        let host_conn = self.host_connection();
        let peer_conn = self.peer_connection();
        let (outbound_withdraws, inbound_pending) = {
            let mut tables = self.tables.lock().unwrap();
            let removed_outbound: Vec<(String, u64)> = {
                let names: Vec<String> = tables
                    .exported_outbound
                    .iter()
                    .filter(|(name, info)| {
                        let live = lookup_provider_plugin(&self.host_ctx, name);
                        let (plugin, row) = match &live {
                            Some((plugin, row)) => (plugin.as_str(), row.as_deref()),
                            None => (info.plugin.as_str(), info.row.as_deref()),
                        };
                        self.check_outbound_access(name, Some(plugin), row).is_err()
                    })
                    .map(|(name, _)| name.clone())
                    .collect();
                names
                    .into_iter()
                    .map(|name| {
                        tables.exported_outbound.remove(&name);
                        (name, self.next_outbound_version())
                    })
                    .collect()
            };
            let removed_inbound: Vec<String> = tables
                .admitted_inbound
                .iter()
                .filter(|(name, info)| {
                    self.check_inbound_announcement(name, &info.plugin, info.row.as_deref())
                        .is_err()
                })
                .map(|(name, _)| name.clone())
                .collect();
            let mut inbound_pending = Vec::new();
            for name in removed_inbound {
                tables.admitted_inbound.remove(&name);
                let version = self.next_inbound_version();
                if let Some(conn) = &host_conn
                    && let Ok(payload) = serde_json::to_value(&WithdrawMessage { name, version })
                    && let Ok(pending) = conn.invoke_settled(
                        "",
                        "services.withdraw",
                        SessionValue::List(vec![payload.into()]),
                    )
                {
                    inbound_pending.push(pending);
                }
            }
            (removed_outbound, inbound_pending)
        };

        let mut outbound_pending = Vec::new();
        if let Some(conn) = peer_conn {
            for (name, version) in outbound_withdraws {
                if let Ok(payload) = serde_json::to_value(&WithdrawMessage { name, version })
                    && let Ok(pending) = conn.invoke_settled(
                        "",
                        "services.withdraw",
                        SessionValue::List(vec![payload.into()]),
                    )
                {
                    outbound_pending.push(pending);
                }
            }
        }

        let _ = tokio::time::timeout(POLICY_WITHDRAW_TIMEOUT, async move {
            for pending in inbound_pending {
                let _ = pending.await;
            }
            for pending in outbound_pending {
                let _ = pending.await;
            }
        })
        .await;

        if outbound_widened {
            self.forward_peer_offers_to_host();
        }
        if inbound_widened {
            self.forward_host_offers_to_peer();
        }
    }
}

struct PeerFilterDispatch {
    state: Arc<RelayState>,
}

impl Dispatch for PeerFilterDispatch {
    fn invoke(&self, _: &Connection, target: &str, method: &str, args: SessionValue) -> Reply {
        if target.is_empty() {
            return match method {
                "link.offers" => self.handle_peer_offers(args),
                "services.announce" => self.handle_inbound_announce(args),
                "services.withdraw" => self.handle_inbound_withdraw(args),
                other => {
                    let reason = if self.state.is_active() {
                        FilterDenialReason::ControlMethodDenied
                    } else {
                        FilterDenialReason::GenerationStale
                    };
                    let short_method = truncate_utf8_bytes(other, REJECTION_DETAIL_NAME_MAX_BYTES);
                    Err(self.state.record_rejection(
                        FilterDirection::ControlInvoke,
                        reason,
                        None,
                        None,
                        Some(other.to_owned()),
                        format!("bridge control method {short_method:?} is denied by policy"),
                    ))
                }
            };
        }
        self.handle_direct_invoke(target, method, args)
    }
}

impl PeerFilterDispatch {
    fn handle_peer_offers(&self, args: SessionValue) -> Reply {
        let raw = args
            .list()?
            .into_iter()
            .next()
            .ok_or_else(|| SessionError::refused("link.offers needs its offers".into()))?
            .json()?;
        let parsed: OffersMessage = serde_json::from_value(raw)
            .map_err(|error| SessionError::refused(format!("invalid link.offers: {error}")))?;
        let updated = {
            let mut guard = self.state.peer_offers.lock().unwrap();
            let newer = guard
                .as_ref()
                .is_none_or(|current| parsed.version > current.version);
            if newer {
                *guard = Some(PeerOffersSnapshot {
                    families: parsed.families,
                    version: parsed.version,
                });
            }
            newer
        };
        if updated {
            self.state.forward_peer_offers_to_host();
        }
        Ok(SessionValue::Undefined)
    }

    fn handle_inbound_announce(&self, args: SessionValue) -> Reply {
        let mut fields = match args.list()?.into_iter().next() {
            Some(SessionValue::Record(fields)) => fields,
            _ => {
                return Err(self.state.record_rejection(
                    FilterDirection::InboundAnnounce,
                    FilterDenialReason::InvalidAnnouncement,
                    None,
                    None,
                    Some("services.announce".to_owned()),
                    "services.announce requires a record argument".to_owned(),
                ));
            }
        };
        let Some(name) = take_string_field(&mut fields, "name") else {
            return Err(self.state.record_rejection(
                FilterDirection::InboundAnnounce,
                FilterDenialReason::InvalidAnnouncement,
                None,
                None,
                Some("services.announce".to_owned()),
                "services.announce missing valid name".to_owned(),
            ));
        };
        let Some(version) = take_u64_field(&mut fields, "version") else {
            return Err(self.state.record_rejection(
                FilterDirection::InboundAnnounce,
                FilterDenialReason::InvalidAnnouncement,
                Some(name),
                None,
                Some("services.announce".to_owned()),
                "services.announce missing valid version".to_owned(),
            ));
        };
        let Some(plugin) = take_string_field(&mut fields, "plugin") else {
            return Err(self.state.record_rejection(
                FilterDirection::InboundAnnounce,
                FilterDenialReason::InvalidAnnouncement,
                Some(name),
                None,
                Some("services.announce".to_owned()),
                "services.announce missing valid plugin".to_owned(),
            ));
        };
        let row = match fields.remove("row") {
            None | Some(SessionValue::Undefined) | Some(SessionValue::Data(Json::Null)) => None,
            Some(value) => match value
                .json()
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
            {
                Some(row) => Some(row),
                None => {
                    return Err(self.state.record_rejection(
                        FilterDirection::InboundAnnounce,
                        FilterDenialReason::InvalidAnnouncement,
                        Some(name),
                        Some(plugin),
                        Some("services.announce".to_owned()),
                        "services.announce row must be a string".to_owned(),
                    ));
                }
            },
        };
        let Some(shape_value) = fields.remove("shape") else {
            return Err(self.state.record_rejection(
                FilterDirection::InboundAnnounce,
                FilterDenialReason::InvalidAnnouncement,
                Some(name),
                Some(plugin),
                Some("services.announce".to_owned()),
                "services.announce missing shape".to_owned(),
            ));
        };
        let Ok(mut shape) = shape_value.json() else {
            return Err(self.state.record_rejection(
                FilterDirection::InboundAnnounce,
                FilterDenialReason::InvalidAnnouncement,
                Some(name),
                Some(plugin),
                Some("services.announce".to_owned()),
                "services.announce shape must be JSON".to_owned(),
            ));
        };
        let Some(mut service_value) = fields.remove("service") else {
            return Err(self.state.record_rejection(
                FilterDirection::InboundAnnounce,
                FilterDenialReason::InvalidAnnouncement,
                Some(name),
                Some(plugin),
                Some("services.announce".to_owned()),
                "services.announce missing service".to_owned(),
            ));
        };

        if name == self.state.target.manifest_name() {
            wrap_manifest_describe(&self.state, &mut service_value, &mut shape)?;
        }

        let pending = {
            let mut tables = self.state.tables.lock().unwrap();
            if let Err(reason) =
                self.state
                    .check_inbound_announcement(&name, &plugin, row.as_deref())
            {
                let short_name = truncate_utf8_bytes(&name, REJECTION_DETAIL_NAME_MAX_BYTES);
                return Err(self.state.record_rejection(
                    FilterDirection::InboundAnnounce,
                    reason,
                    Some(name),
                    Some(plugin),
                    Some("services.announce".to_owned()),
                    format!(
                        "peer {} denied announcing service {short_name:?}",
                        self.state.peer_id
                    ),
                ));
            }
            let Some(host_conn) = self.state.host_connection() else {
                return Err(self.state.record_rejection(
                    FilterDirection::InboundAnnounce,
                    FilterDenialReason::PeerNotReady,
                    Some(name),
                    Some(plugin),
                    Some("services.announce".to_owned()),
                    "bridge host relay is not ready".to_owned(),
                ));
            };
            if tables
                .admitted_inbound
                .get(&name)
                .is_some_and(|current| version <= current.peer_version)
                || tables
                    .withdrawn_inbound_watermark
                    .get(&name)
                    .is_some_and(|&wm| version <= wm)
            {
                return Ok(SessionValue::Undefined);
            }
            tables.admitted_inbound.insert(
                name.clone(),
                InboundServiceRecord {
                    peer_version: version,
                    plugin: plugin.clone(),
                    row,
                },
            );
            let forwarded_version = self.state.next_inbound_version();
            let forwarded = BTreeMap::from([
                ("name".to_owned(), SessionValue::Data(Json::String(name))),
                ("service".to_owned(), service_value),
                ("shape".to_owned(), SessionValue::Data(shape)),
                (
                    "version".to_owned(),
                    SessionValue::Data(Json::from(forwarded_version)),
                ),
                (
                    "plugin".to_owned(),
                    SessionValue::Data(Json::String(plugin)),
                ),
            ]);
            host_conn.invoke_settled(
                "",
                "services.announce",
                SessionValue::List(vec![SessionValue::Record(forwarded)]),
            )?
        };
        Ok(SessionValue::future(async move {
            pending.await?;
            Ok(SessionValue::Undefined)
        }))
    }

    fn handle_inbound_withdraw(&self, args: SessionValue) -> Reply {
        let raw = args
            .list()?
            .into_iter()
            .next()
            .ok_or_else(|| SessionError::refused("services.withdraw needs its payload".into()))?
            .json()?;
        let withdraw: WithdrawMessage = serde_json::from_value(raw).map_err(|error| {
            self.state.record_rejection(
                FilterDirection::InboundWithdraw,
                FilterDenialReason::InvalidAnnouncement,
                None,
                None,
                Some("services.withdraw".to_owned()),
                format!("invalid services.withdraw payload: {error}"),
            )
        })?;
        let pending = {
            let mut tables = self.state.tables.lock().unwrap();
            if let Err(reason) = self.state.check_inbound_withdraw(&withdraw.name) {
                let short_name =
                    truncate_utf8_bytes(&withdraw.name, REJECTION_DETAIL_NAME_MAX_BYTES);
                return Err(self.state.record_rejection(
                    FilterDirection::InboundWithdraw,
                    reason,
                    Some(withdraw.name),
                    None,
                    Some("services.withdraw".to_owned()),
                    format!(
                        "peer {} denied withdrawing service {short_name:?}",
                        self.state.peer_id
                    ),
                ));
            }
            if tables
                .admitted_inbound
                .get(&withdraw.name)
                .is_some_and(|current| withdraw.version <= current.peer_version)
                || tables
                    .withdrawn_inbound_watermark
                    .get(&withdraw.name)
                    .is_some_and(|&wm| withdraw.version <= wm)
            {
                return Ok(SessionValue::Undefined);
            }
            tables
                .withdrawn_inbound_watermark
                .insert(withdraw.name.clone(), withdraw.version);
            let was_admitted = tables.admitted_inbound.remove(&withdraw.name).is_some();
            if !was_admitted {
                return Ok(SessionValue::Undefined);
            }
            let Some(host_conn) = self.state.host_connection() else {
                return Ok(SessionValue::Undefined);
            };
            let payload = serde_json::to_value(&WithdrawMessage {
                name: withdraw.name,
                version: self.state.next_inbound_version(),
            })
            .map_err(|error| SessionError::Transport(error.to_string()))?;
            host_conn.invoke_settled(
                "",
                "services.withdraw",
                SessionValue::List(vec![payload.into()]),
            )?
        };
        Ok(SessionValue::future(async move {
            pending.await?;
            Ok(SessionValue::Undefined)
        }))
    }

    fn handle_direct_invoke(&self, target: &str, method: &str, args: SessionValue) -> Reply {
        if target.starts_with("row:") {
            let reason = if self.state.is_active() {
                FilterDenialReason::ControlMethodDenied
            } else {
                FilterDenialReason::GenerationStale
            };
            let short_target = truncate_utf8_bytes(target, REJECTION_DETAIL_NAME_MAX_BYTES);
            let short_method = truncate_utf8_bytes(method, REJECTION_DETAIL_NAME_MAX_BYTES);
            return Err(self.state.record_rejection(
                FilterDirection::ControlInvoke,
                reason,
                Some(target.to_owned()),
                None,
                Some(method.to_owned()),
                format!(
                    "peer {} denied invoking row target {short_target}.{short_method}",
                    self.state.peer_id
                ),
            ));
        }
        let service_name = target.strip_prefix("host:").unwrap_or(target);
        self.state
            .invoke_outbound_service(service_name, method, args)
    }
}

#[derive(Serialize)]
struct UnavailableServiceData {
    service: String,
}

fn unavailable_service_error(service_name: &str) -> SessionError {
    SessionError::binding(
        code::UNAVAILABLE,
        format!("service {service_name} is not available"),
        Some(
            serde_json::to_value(&UnavailableServiceData {
                service: service_name.to_owned(),
            })
            .unwrap_or(Json::Null),
        ),
    )
}

fn invoke_host_service(
    service: Arc<dyn HostDispatch>,
    method: String,
    args: SessionValue,
) -> Reply {
    let is_sync = service
        .methods()
        .and_then(|methods| methods.get(&method)?.as_str().map(|kind| kind == "sync"))
        .unwrap_or(false);
    if is_sync {
        Ok(SessionValue::future(async move {
            let called = method.clone();
            tokio::task::spawn_blocking(move || service.invoke(&called, args))
                .await
                .map_err(|error| SessionError::Transport(format!("{method}: {error}")))?
        }))
    } else {
        service.invoke(&method, args)
    }
}

fn wrap_manifest_describe(
    state: &Arc<RelayState>,
    service_value: &mut SessionValue,
    shape: &mut Json,
) -> Result<(), SessionError> {
    let SessionValue::Record(record) = service_value else {
        return Err(state.record_rejection(
            FilterDirection::InboundAnnounce,
            FilterDenialReason::InvalidAnnouncement,
            Some(state.target.manifest_name()),
            None,
            Some("describe".to_owned()),
            "environment manifest service must be a callback record".to_owned(),
        ));
    };
    let Some(SessionValue::Reference(describe_ref)) = record.get("describe").cloned() else {
        return Err(state.record_rejection(
            FilterDirection::InboundAnnounce,
            FilterDenialReason::InvalidAnnouncement,
            Some(state.target.manifest_name()),
            None,
            Some("describe".to_owned()),
            "environment manifest service missing describe callback".to_owned(),
        ));
    };
    let guard = state.clone();
    record.insert(
        "describe".to_owned(),
        SessionValue::callback(move |args| {
            if !guard.is_active() {
                return Err(guard.record_rejection(
                    FilterDirection::ManifestDescribe,
                    FilterDenialReason::GenerationStale,
                    Some(guard.target.manifest_name()),
                    None,
                    Some("describe".to_owned()),
                    "manifest call on stale bridge generation".to_owned(),
                ));
            }
            let describe_ref = describe_ref.clone();
            let guard = guard.clone();
            Ok(SessionValue::cancellable_future(async move {
                let raw = describe_ref.call_async(args).await?;
                let settled = settle(raw).await?;
                let json = settled.json()?;
                let manifest: EnvironmentManifest =
                    serde_json::from_value(json.clone()).map_err(|error| {
                        guard.record_rejection(
                            FilterDirection::ManifestDescribe,
                            FilterDenialReason::InvalidAnnouncement,
                            Some(guard.target.manifest_name()),
                            None,
                            Some("describe".to_owned()),
                            format!("invalid environment manifest: {error}"),
                        )
                    })?;
                if manifest.target != guard.target.as_str() {
                    return Err(guard.record_rejection(
                        FilterDirection::ManifestDescribe,
                        FilterDenialReason::ManifestTargetMismatch,
                        Some(guard.target.manifest_name()),
                        None,
                        Some("describe".to_owned()),
                        format!(
                            "manifest target {:?} does not match bound target {:?}",
                            manifest.target,
                            guard.target.as_str()
                        ),
                    ));
                }
                Ok(SessionValue::Data(json))
            }))
        }),
    );
    if let Some(methods) = shape.as_object_mut() {
        methods.insert("describe".to_owned(), Json::String("async".to_owned()));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct HostOffersState {
    version: u64,
    services: bool,
}

struct HostFilterDispatch {
    state: Arc<RelayState>,
    host_offers_services: watch::Sender<HostOffersState>,
}

impl Dispatch for HostFilterDispatch {
    fn invoke(&self, _: &Connection, target: &str, method: &str, args: SessionValue) -> Reply {
        if !target.is_empty() {
            return Err(SessionError::refused(format!(
                "bridge host relay refuses unexpected target call {target}.{method}"
            )));
        }
        match method {
            "link.offers" => {
                let raw = args
                    .list()?
                    .into_iter()
                    .next()
                    .ok_or_else(|| SessionError::refused("link.offers needs its offers".into()))?
                    .json()?;
                let parsed: OffersMessage = serde_json::from_value(raw).map_err(|error| {
                    SessionError::refused(format!("invalid link.offers: {error}"))
                })?;
                let has_services = parsed.families.contains("services");
                self.host_offers_services.send_if_modified(|current| {
                    if parsed.version <= current.version {
                        return false;
                    }
                    current.version = parsed.version;
                    current.services = has_services;
                    true
                });
                Ok(SessionValue::Undefined)
            }
            "services.announce" => self.handle_outbound_announce(args),
            "services.withdraw" => self.handle_outbound_withdraw(args),
            other => Err(SessionError::refused(format!(
                "bridge host relay refuses unexpected control method {other}"
            ))),
        }
    }
}

impl HostFilterDispatch {
    fn handle_outbound_announce(&self, args: SessionValue) -> Reply {
        let mut fields = match args.list()?.into_iter().next() {
            Some(SessionValue::Record(fields)) => fields,
            _ => return Ok(SessionValue::Undefined),
        };
        let Some(name) = take_string_field(&mut fields, "name") else {
            return Ok(SessionValue::Undefined);
        };
        let Some(source_version) = take_u64_field(&mut fields, "version") else {
            return Ok(SessionValue::Undefined);
        };
        let Some(plugin) = take_string_field(&mut fields, "plugin") else {
            return Ok(SessionValue::Undefined);
        };
        let row = match fields.remove("row") {
            Some(SessionValue::Data(Json::String(row))) => Some(row),
            _ => None,
        };
        let Some(shape_value) = fields.remove("shape") else {
            return Ok(SessionValue::Undefined);
        };
        let Ok(shape) = shape_value.json() else {
            return Ok(SessionValue::Undefined);
        };
        let Some((live_plugin, live_row)) = lookup_provider_plugin(&self.state.host_ctx, &name)
        else {
            return Ok(SessionValue::Undefined);
        };
        let Some(methods) = shape.as_object() else {
            return Ok(SessionValue::Undefined);
        };
        let forwarded_version = {
            let mut tables = self.state.tables.lock().unwrap();
            if self
                .state
                .check_outbound_access(&name, Some(&live_plugin), live_row.as_deref())
                .is_err()
            {
                return Ok(SessionValue::Undefined);
            }
            if tables
                .exported_outbound
                .get(&name)
                .is_some_and(|current| source_version <= current.source_version)
                || tables
                    .withdrawn_outbound_watermark
                    .get(&name)
                    .is_some_and(|&wm| source_version <= wm)
            {
                return Ok(SessionValue::Undefined);
            }
            tables.exported_outbound.insert(
                name.clone(),
                ExportedOutbound {
                    source_version,
                    plugin: live_plugin,
                    row: live_row,
                },
            );
            self.state.next_outbound_version()
        };
        let Some(peer_conn) = self.state.peer_connection() else {
            return Ok(SessionValue::Undefined);
        };
        let mut guarded_record = BTreeMap::new();
        for method_name in methods.keys() {
            let state = self.state.clone();
            let service_name = name.clone();
            let method = method_name.clone();
            guarded_record.insert(
                method_name.clone(),
                SessionValue::callback(move |args| {
                    state.invoke_outbound_service(&service_name, &method, args)
                }),
            );
        }
        let mut forwarded = BTreeMap::from([
            ("name".to_owned(), SessionValue::Data(Json::String(name))),
            ("service".to_owned(), SessionValue::Record(guarded_record)),
            ("shape".to_owned(), SessionValue::Data(shape)),
            (
                "version".to_owned(),
                SessionValue::Data(Json::from(forwarded_version)),
            ),
            (
                "plugin".to_owned(),
                SessionValue::Data(Json::String(plugin)),
            ),
        ]);
        if let Some(row_value) = &row {
            forwarded.insert(
                "row".to_owned(),
                SessionValue::Data(Json::String(row_value.clone())),
            );
        }
        let pending = match peer_conn.invoke_settled(
            "",
            "services.announce",
            SessionValue::List(vec![SessionValue::Record(forwarded)]),
        ) {
            Ok(pending) => pending,
            Err(_) => return Ok(SessionValue::Undefined),
        };
        Ok(SessionValue::future(async move {
            let _ = pending.await;
            Ok(SessionValue::Undefined)
        }))
    }

    fn handle_outbound_withdraw(&self, args: SessionValue) -> Reply {
        let raw = args
            .list()?
            .into_iter()
            .next()
            .ok_or_else(|| SessionError::refused("services.withdraw needs its payload".into()))?
            .json()?;
        let withdraw: WithdrawMessage = match serde_json::from_value(raw) {
            Ok(parsed) => parsed,
            Err(_) => return Ok(SessionValue::Undefined),
        };
        let version = {
            let mut tables = self.state.tables.lock().unwrap();
            if tables
                .exported_outbound
                .get(&withdraw.name)
                .is_some_and(|current| withdraw.version <= current.source_version)
                || tables
                    .withdrawn_outbound_watermark
                    .get(&withdraw.name)
                    .is_some_and(|&wm| withdraw.version <= wm)
            {
                return Ok(SessionValue::Undefined);
            }
            tables
                .withdrawn_outbound_watermark
                .insert(withdraw.name.clone(), withdraw.version);
            let was_exported = tables.exported_outbound.remove(&withdraw.name).is_some();
            if !was_exported {
                return Ok(SessionValue::Undefined);
            }
            self.state.next_outbound_version()
        };
        let Some(peer_conn) = self.state.peer_connection() else {
            return Ok(SessionValue::Undefined);
        };
        let payload = serde_json::to_value(&WithdrawMessage {
            name: withdraw.name,
            version,
        })
        .map_err(|error| SessionError::Transport(error.to_string()))?;
        let pending = match peer_conn.invoke_settled(
            "",
            "services.withdraw",
            SessionValue::List(vec![payload.into()]),
        ) {
            Ok(pending) => pending,
            Err(_) => return Ok(SessionValue::Undefined),
        };
        Ok(SessionValue::future(async move {
            let _ = pending.await;
            Ok(SessionValue::Undefined)
        }))
    }
}

fn take_string_field(fields: &mut BTreeMap<String, SessionValue>, key: &str) -> Option<String> {
    let value = fields.remove(key)?;
    match value.json().ok()? {
        Json::String(text) if !text.is_empty() => Some(text),
        _ => None,
    }
}

fn take_u64_field(fields: &mut BTreeMap<String, SessionValue>, key: &str) -> Option<u64> {
    let value = fields.remove(key)?;
    value.json().ok()?.as_u64()
}

fn lookup_provider_plugin(ctx: &Ctx, service_name: &str) -> Option<(String, Option<String>)> {
    let key = host_key(service_name).erase();
    let diagnostics = ctx.diagnostics();
    let binding = diagnostics
        .bindings
        .iter()
        .find(|binding| binding.key == key && binding.scope.is_none() && !binding.removing)?;
    let plugin = diagnostics
        .plugins
        .iter()
        .find(|plugin| plugin.id == binding.provider)?;
    Some((plugin.name.clone(), plugin.row.clone()))
}

pub(crate) struct HandshakenPeer {
    pub(crate) state: Arc<RelayState>,
    pub(crate) peer_conn: Connection,
    pub(crate) closer: Arc<dyn Closer>,
}

impl HandshakenPeer {
    pub(crate) fn close_with(self, close: Close, reason: &str) {
        self.state.deactivate();
        self.closer.close(close);
        self.peer_conn
            .close(SessionError::Transport(reason.to_owned()));
    }
}

pub(crate) async fn handshake_peer(
    state: Arc<RelayState>,
    local_peer_id: PeerId,
    channel: Channel,
    timeout: Duration,
    cancel: &CancellationToken,
) -> Result<HandshakenPeer, BridgeRelayError> {
    let closer = channel.closer.clone();
    let expected_peer = state.peer_id.clone();
    let dispatch: Arc<dyn Dispatch> = Arc::new(PeerFilterDispatch {
        state: state.clone(),
    });
    let endpoint = Endpoint::rust(local_peer_id).expect(expected_peer);
    let peer_conn = Connection::open(channel, dispatch, endpoint)
        .map_err(|error| BridgeRelayError::PeerHandshake(error.to_string()))?;
    state.set_peer_conn(&peer_conn);
    let ready = tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            closer.close(Close::Done);
            peer_conn.close(SessionError::Transport("bridge closing".into()));
            return Err(BridgeRelayError::Closing);
        }
        result = tokio::time::timeout(timeout, peer_conn.ready()) => result,
    };
    match ready {
        Ok(Ok(())) => Ok(HandshakenPeer {
            state,
            peer_conn,
            closer,
        }),
        Ok(Err(error)) => {
            closer.close(Close::Rejected(error.to_string()));
            peer_conn.close(error.clone());
            Err(BridgeRelayError::PeerHandshake(error.to_string()))
        }
        Err(_) => {
            closer.close(Close::Done);
            peer_conn.close(SessionError::Transport("peer handshake timed out".into()));
            Err(BridgeRelayError::PeerHandshake(
                "peer handshake timed out".into(),
            ))
        }
    }
}

pub(crate) struct MountedRelay {
    pub(crate) state: Arc<RelayState>,
    pub(crate) peer_conn: Connection,
    pub(crate) host_conn: Connection,
    pub(crate) session_fiber: FiberView,
    pub(crate) closer: Arc<dyn Closer>,
}

impl MountedRelay {
    pub(crate) async fn teardown(self, close: Close, reason: &str) {
        self.state.deactivate();
        self.closer.close(close);
        self.peer_conn
            .close(SessionError::Transport(reason.to_owned()));
        self.host_conn
            .close(SessionError::Transport(reason.to_owned()));
        let _ = self.session_fiber.dispose().await;
        wait_fiber_ended(&self.session_fiber).await;
    }
}

pub(crate) async fn mount_handshaken_peer(
    host_ctx: &Ctx,
    handshaken: HandshakenPeer,
    generation: u64,
    timeout: Duration,
    cancel: &CancellationToken,
) -> Result<MountedRelay, BridgeRelayError> {
    let HandshakenPeer {
        state,
        peer_conn,
        closer,
    } = handshaken;
    let (host_channel, relay_host_channel) = memory::pair();
    let (offers_tx, mut offers_rx) = watch::channel(HostOffersState::default());
    let host_dispatch: Arc<dyn Dispatch> = Arc::new(HostFilterDispatch {
        state: state.clone(),
        host_offers_services: offers_tx,
    });
    let host_conn = match Connection::open(
        relay_host_channel,
        host_dispatch,
        Endpoint::rust(state.peer_id.clone()),
    ) {
        Ok(conn) => conn,
        Err(error) => {
            closer.close(Close::Done);
            peer_conn.close(SessionError::Transport(error.to_string()));
            return Err(BridgeRelayError::HostSetup(error.to_string()));
        }
    };
    let session_fiber = host_ctx.plugin(BridgeSession::new(host_channel));
    let setup = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(BridgeRelayError::Closing),
        result = async {
            tokio::time::timeout(timeout, host_conn.ready())
                .await
                .map_err(|_| BridgeRelayError::HostSetup("host relay handshake timed out".into()))?
                .map_err(|error| BridgeRelayError::HostSetup(error.to_string()))?;
            wait_fiber_active(&session_fiber, timeout)
                .await
                .map_err(BridgeRelayError::HostSetup)?;
            tokio::time::timeout(timeout, offers_rx.wait_for(|offers| offers.services))
                .await
                .map_err(|_| BridgeRelayError::HostSetup("host session did not offer services".into()))?
                .map_err(|_| BridgeRelayError::HostSetup("host offers channel closed".into()))?;
            Ok(())
        } => result,
    };
    if let Err(error) = setup {
        closer.close(Close::Done);
        peer_conn.close(SessionError::Transport(error.to_string()));
        host_conn.close(SessionError::Transport(error.to_string()));
        let _ = session_fiber.dispose().await;
        wait_fiber_ended(&session_fiber).await;
        return Err(error);
    }

    state.attach_host(generation, &host_conn);
    state.forward_peer_offers_to_host();
    state.forward_host_offers_to_peer();

    Ok(MountedRelay {
        state,
        peer_conn,
        host_conn,
        session_fiber,
        closer,
    })
}

async fn wait_fiber_active(view: &FiberView, timeout: Duration) -> Result<(), String> {
    let mut states = view.watch();
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let snapshot = states.borrow_and_update().clone();
        match snapshot.state {
            FiberState::Active => return Ok(()),
            FiberState::Failed => {
                return Err(snapshot
                    .error
                    .map(|error| error.to_string())
                    .unwrap_or_else(|| "bridge session fiber failed".into()));
            }
            FiberState::Disposed => return Err("bridge session fiber disposed".into()),
            _ => {}
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err("timed out waiting for bridge session fiber".into());
        }
        tokio::select! {
            changed = states.changed() => {
                if changed.is_err() {
                    return Err("bridge session fiber watch closed".into());
                }
            }
            _ = tokio::time::sleep(remaining) => {
                return Err("timed out waiting for bridge session fiber".into());
            }
        }
    }
}

pub(crate) async fn wait_fiber_ended(view: &FiberView) {
    let mut states = view.watch();
    let _ = states
        .wait_for(|snapshot| matches!(snapshot.state, FiberState::Disposed | FiberState::Failed))
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::links::bridge::policy::{
        BridgeAuditLog, BridgePolicy, EnrolledPeer, PeerCredential, PeerRolePolicy,
        ValidatedBridgePolicy,
    };
    use rutis_bridge::LocalId;
    use serde_json::json;

    struct NoopDispatch;

    impl Dispatch for NoopDispatch {
        fn invoke(&self, _: &Connection, _: &str, _: &str, _: SessionValue) -> Reply {
            Ok(SessionValue::Undefined)
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn host_offers_ignores_stale_version_after_services_announced() {
        let local_id = PeerId::new("host").unwrap();
        let peer_id = PeerId::new("peer-a").unwrap();
        let policy = BridgePolicy {
            roles: BTreeMap::from([("r".to_owned(), PeerRolePolicy::execution_endpoint())]),
            peers: vec![EnrolledPeer {
                peer_id: "peer-a".to_owned(),
                target: MountTarget::remote("worker-a").unwrap(),
                role: "r".to_owned(),
                credential: PeerCredential::from_bearer_token("tok"),
                revoked: false,
            }],
        };
        let validated = Arc::new(RwLock::new(
            ValidatedBridgePolicy::compile(policy, Some(&local_id)).unwrap(),
        ));
        let audit = Arc::new(BridgeAuditLog::default());
        let host_ctx = Ctx::root().unwrap();
        host_ctx.provide(LocalId(local_id)).unwrap();
        let state = RelayState::new(
            host_ctx.clone(),
            peer_id.clone(),
            MountTarget::remote("worker-a").unwrap(),
            "r".to_owned(),
            validated,
            audit,
        );
        let (offers_tx, offers_rx) = watch::channel(HostOffersState::default());
        let dispatch = HostFilterDispatch {
            state,
            host_offers_services: offers_tx,
        };
        let (ch_a, ch_b) = memory::pair();
        let conn = Connection::open(ch_a, Arc::new(NoopDispatch), Endpoint::rust(peer_id)).unwrap();

        dispatch
            .invoke(
                &conn,
                "",
                "link.offers",
                SessionValue::List(vec![
                    json!({"families": ["services"], "version": 2, "since": {"services": 1}})
                        .into(),
                ]),
            )
            .unwrap();
        assert_eq!(
            *offers_rx.borrow(),
            HostOffersState {
                version: 2,
                services: true,
            }
        );

        dispatch
            .invoke(
                &conn,
                "",
                "link.offers",
                SessionValue::List(vec![
                    json!({"families": [], "version": 1, "since": {}}).into(),
                ]),
            )
            .unwrap();
        assert_eq!(
            *offers_rx.borrow(),
            HostOffersState {
                version: 2,
                services: true,
            }
        );

        dispatch
            .invoke(
                &conn,
                "",
                "link.offers",
                SessionValue::List(vec![
                    json!({"families": [], "version": 3, "since": {}}).into(),
                ]),
            )
            .unwrap();
        assert_eq!(
            *offers_rx.borrow(),
            HostOffersState {
                version: 3,
                services: false,
            }
        );

        conn.close(SessionError::Transport("done".into()));
        drop(ch_b);
        let _ = host_ctx.shutdown().await;
    }
}
