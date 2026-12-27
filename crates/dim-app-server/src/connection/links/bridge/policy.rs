use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use dim_agent_capabilities::environment::{
    MountTarget, MountTargetError, parse_env_manifest_name, parse_env_service_name,
};
use rutis_bridge::PeerId;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const DEFAULT_AUDIT_CAPACITY: usize = 1024;
const DEFAULT_AUDIT_MAX_BYTES: usize = 256 * 1024;
const MAX_AUDIT_FIELD_BYTES: usize = 256;
const MAX_AUDIT_DETAIL_BYTES: usize = 512;
const MAX_ROLE_NAME_LEN: usize = 64;
const MAX_PATTERN_LEN: usize = 128;
const SHA256_HEX_LEN: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BridgePolicyError {
    #[error("invalid role name {name:?}")]
    InvalidRoleName { name: String },
    #[error("invalid service pattern {pattern:?}")]
    InvalidServicePattern { pattern: String },
    #[error("invalid plugin pattern {pattern:?}")]
    InvalidPluginPattern { pattern: String },
    #[error("invalid service family {family:?}")]
    InvalidServiceFamily { family: String },
    #[error("outbound allowlist entry {service:?} must be an exact service name")]
    OutboundWildcardForbidden { service: String },
    #[error("invalid peer id {peer_id:?}: {reason}")]
    InvalidPeerId { peer_id: String, reason: String },
    #[error("duplicate peer id {peer_id:?}")]
    DuplicatePeerId { peer_id: String },
    #[error("peer {peer_id:?} cannot match local server peer id")]
    PeerMatchesLocalId { peer_id: String },
    #[error("invalid mount target for peer {peer_id:?}: {source}")]
    InvalidTarget {
        peer_id: String,
        #[source]
        source: MountTargetError,
    },
    #[error("peer {peer_id:?} cannot bind reserved local target")]
    LocalTargetForbidden { peer_id: String },
    #[error("duplicate mount target {target:?}")]
    DuplicateTarget { target: String },
    #[error("peer {peer_id:?} references unknown role {role:?}")]
    UnknownRole { peer_id: String, role: String },
    #[error("peer {peer_id:?} has invalid SHA-256 credential digest")]
    InvalidCredentialDigest { peer_id: String },
    #[error("duplicate credential binding for peer {peer_id:?}")]
    DuplicateCredential { peer_id: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum PeerCredential {
    BearerSha256 { sha256: String },
    ClientCertSha256 { sha256: String },
}

impl PeerCredential {
    pub fn from_bearer_token(token: &str) -> Self {
        Self::BearerSha256 {
            sha256: hex_sha256(token.as_bytes()),
        }
    }

    pub fn from_bearer_token_file(path: &Path) -> Result<Self, std::io::Error> {
        let raw = std::fs::read_to_string(path)?;
        let token = raw.trim();
        if token.is_empty() || token.contains(['\n', '\r']) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "bearer token file must contain a single non-empty token",
            ));
        }
        Ok(Self::from_bearer_token(token))
    }

    pub fn from_cert_der(cert_der: &[u8]) -> Self {
        Self::ClientCertSha256 {
            sha256: hex_sha256(cert_der),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OutboundPolicy {
    #[serde(default)]
    pub allow_services: BTreeSet<String>,
    #[serde(default)]
    pub deny_services: BTreeSet<String>,
    #[serde(default)]
    pub allow_plugins: BTreeSet<String>,
    #[serde(default)]
    pub deny_plugins: BTreeSet<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InboundPolicy {
    #[serde(default)]
    pub allow_service_families: BTreeSet<String>,
    #[serde(default)]
    pub deny_service_families: BTreeSet<String>,
    #[serde(default)]
    pub deny_services: BTreeSet<String>,
    #[serde(default)]
    pub allow_plugins: BTreeSet<String>,
    #[serde(default)]
    pub deny_plugins: BTreeSet<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PeerRolePolicy {
    #[serde(default)]
    pub outbound: OutboundPolicy,
    #[serde(default)]
    pub inbound: InboundPolicy,
}

impl PeerRolePolicy {
    pub fn execution_endpoint() -> Self {
        Self {
            outbound: OutboundPolicy::default(),
            inbound: InboundPolicy {
                allow_service_families: BTreeSet::from([
                    "env".to_owned(),
                    "fileStorage".to_owned(),
                    "hostPlatform".to_owned(),
                ]),
                deny_service_families: BTreeSet::new(),
                deny_services: BTreeSet::new(),
                allow_plugins: BTreeSet::new(),
                deny_plugins: BTreeSet::new(),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EnrolledPeer {
    pub peer_id: String,
    pub target: MountTarget,
    pub role: String,
    pub credential: PeerCredential,
    #[serde(default)]
    pub revoked: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BridgePolicy {
    #[serde(default)]
    pub roles: BTreeMap<String, PeerRolePolicy>,
    #[serde(default)]
    pub peers: Vec<EnrolledPeer>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NamePattern {
    Exact(String),
    TargetPrefix(String),
}

impl NamePattern {
    fn parse_service(raw: &str) -> Result<Self, BridgePolicyError> {
        parse_pattern(raw).ok_or_else(|| BridgePolicyError::InvalidServicePattern {
            pattern: raw.to_owned(),
        })
    }

    fn parse_plugin(raw: &str) -> Result<Self, BridgePolicyError> {
        parse_pattern(raw).ok_or_else(|| BridgePolicyError::InvalidPluginPattern {
            pattern: raw.to_owned(),
        })
    }

    pub(crate) fn matches(&self, candidate: &str) -> bool {
        match self {
            Self::Exact(exact) => candidate == exact,
            Self::TargetPrefix(prefix) => candidate
                .strip_prefix(prefix.as_str())
                .and_then(|rest| rest.strip_prefix('@'))
                .is_some_and(|target| !target.is_empty()),
        }
    }
}

fn parse_pattern(raw: &str) -> Option<NamePattern> {
    if raw.is_empty()
        || raw.len() > MAX_PATTERN_LEN
        || raw.chars().any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return None;
    }
    if let Some(prefix) = raw.strip_suffix("@*") {
        if prefix.is_empty() || prefix.contains(['*', '@']) {
            return None;
        }
        return Some(NamePattern::TargetPrefix(prefix.to_owned()));
    }
    if raw.contains('*') {
        return None;
    }
    Some(NamePattern::Exact(raw.to_owned()))
}

fn validate_role_name(name: &str) -> Result<(), BridgePolicyError> {
    if name.is_empty()
        || name.len() > MAX_ROLE_NAME_LEN
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(BridgePolicyError::InvalidRoleName {
            name: name.to_owned(),
        });
    }
    Ok(())
}

fn validate_family_name(raw: &str) -> Result<(), BridgePolicyError> {
    if raw.is_empty()
        || raw.len() > MAX_PATTERN_LEN
        || raw.contains(['@', '*', ':', '.'])
        || raw.chars().any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(BridgePolicyError::InvalidServiceFamily {
            family: raw.to_owned(),
        });
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CompiledOutbound {
    pub(crate) allow_services: BTreeSet<String>,
    pub(crate) deny_services: Vec<NamePattern>,
    pub(crate) allow_plugins: Vec<NamePattern>,
    pub(crate) deny_plugins: Vec<NamePattern>,
}

impl CompiledOutbound {
    pub(crate) fn has_any_allowed_service(&self) -> bool {
        !self.allow_services.is_empty()
    }

    pub(crate) fn may_expose_more_than(&self, previous: &Self) -> bool {
        if !self.has_any_allowed_service() {
            return false;
        }
        let same_or_tighter = self.allow_services.is_subset(&previous.allow_services)
            && previous
                .deny_services
                .iter()
                .all(|pattern| self.deny_services.contains(pattern))
            && previous
                .deny_plugins
                .iter()
                .all(|pattern| self.deny_plugins.contains(pattern))
            && (previous.allow_plugins.is_empty()
                || (!self.allow_plugins.is_empty()
                    && self
                        .allow_plugins
                        .iter()
                        .all(|pattern| previous.allow_plugins.contains(pattern))));
        !same_or_tighter
    }

    pub(crate) fn check_service(
        &self,
        service: &str,
        plugin: Option<&str>,
        row: Option<&str>,
    ) -> Result<(), FilterDenialReason> {
        if self
            .deny_services
            .iter()
            .any(|pattern| pattern.matches(service))
        {
            return Err(FilterDenialReason::ServiceDenylisted);
        }
        if let Some(plugin) = plugin
            && self
                .deny_plugins
                .iter()
                .any(|pattern| pattern.matches(plugin))
        {
            return Err(FilterDenialReason::PluginDenylisted);
        }
        if let Some(row) = row
            && self.deny_plugins.iter().any(|pattern| pattern.matches(row))
        {
            return Err(FilterDenialReason::PluginDenylisted);
        }
        if !self.allow_services.contains(service) {
            return Err(FilterDenialReason::DefaultDeny);
        }
        if !self.allow_plugins.is_empty() {
            let matched = plugin.is_some_and(|name| {
                self.allow_plugins
                    .iter()
                    .any(|pattern| pattern.matches(name))
            }) || row.is_some_and(|name| {
                self.allow_plugins
                    .iter()
                    .any(|pattern| pattern.matches(name))
            });
            if !matched {
                return Err(FilterDenialReason::PluginNotAllowlisted);
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CompiledInbound {
    pub(crate) allow_service_families: BTreeSet<String>,
    pub(crate) deny_service_families: BTreeSet<String>,
    pub(crate) deny_services: Vec<NamePattern>,
    pub(crate) allow_plugins: Vec<NamePattern>,
    pub(crate) deny_plugins: Vec<NamePattern>,
}

impl CompiledInbound {
    pub(crate) fn has_any_allowed_family(&self) -> bool {
        self.allow_service_families
            .iter()
            .any(|family| !self.deny_service_families.contains(family))
    }

    pub(crate) fn may_expose_more_than(&self, previous: &Self) -> bool {
        if !self.has_any_allowed_family() {
            return false;
        }
        let same_or_tighter = self
            .allow_service_families
            .is_subset(&previous.allow_service_families)
            && previous
                .deny_service_families
                .is_subset(&self.deny_service_families)
            && previous
                .deny_services
                .iter()
                .all(|pattern| self.deny_services.contains(pattern))
            && previous
                .deny_plugins
                .iter()
                .all(|pattern| self.deny_plugins.contains(pattern))
            && (previous.allow_plugins.is_empty()
                || (!self.allow_plugins.is_empty()
                    && self
                        .allow_plugins
                        .iter()
                        .all(|pattern| previous.allow_plugins.contains(pattern))));
        !same_or_tighter
    }

    pub(crate) fn check_announcement(
        &self,
        bound_target: &MountTarget,
        service: &str,
        plugin: &str,
        row: Option<&str>,
    ) -> Result<(), FilterDenialReason> {
        if self
            .deny_services
            .iter()
            .any(|pattern| pattern.matches(service))
        {
            return Err(FilterDenialReason::ServiceDenylisted);
        }
        if self
            .deny_plugins
            .iter()
            .any(|pattern| pattern.matches(plugin))
        {
            return Err(FilterDenialReason::PluginDenylisted);
        }
        if let Some(row) = row
            && self.deny_plugins.iter().any(|pattern| pattern.matches(row))
        {
            return Err(FilterDenialReason::PluginDenylisted);
        }
        if !self.allow_plugins.is_empty() {
            let matched = self
                .allow_plugins
                .iter()
                .any(|pattern| pattern.matches(plugin))
                || row.is_some_and(|name| {
                    self.allow_plugins
                        .iter()
                        .any(|pattern| pattern.matches(name))
                });
            if !matched {
                return Err(FilterDenialReason::PluginNotAllowlisted);
            }
        }
        let family = classify_inbound_target(bound_target, service)?;
        if self.deny_service_families.contains(family) {
            return Err(FilterDenialReason::ServiceDenylisted);
        }
        if !self.allow_service_families.contains(family) {
            return Err(FilterDenialReason::FamilyNotAllowlisted);
        }
        Ok(())
    }

    pub(crate) fn check_withdraw(
        &self,
        bound_target: &MountTarget,
        service: &str,
    ) -> Result<(), FilterDenialReason> {
        let family = classify_inbound_target(bound_target, service)?;
        if self.deny_service_families.contains(family)
            || self
                .deny_services
                .iter()
                .any(|pattern| pattern.matches(service))
        {
            return Err(FilterDenialReason::ServiceDenylisted);
        }
        if !self.allow_service_families.contains(family) {
            return Err(FilterDenialReason::FamilyNotAllowlisted);
        }
        Ok(())
    }
}

fn classify_inbound_target<'a>(
    bound_target: &MountTarget,
    service: &'a str,
) -> Result<&'a str, FilterDenialReason> {
    if let Some(target) = parse_env_manifest_name(service) {
        if &target != bound_target {
            return Err(FilterDenialReason::TargetMismatch);
        }
        return Ok("env");
    }
    if let Some((family, target)) = parse_env_service_name(service) {
        if &target != bound_target {
            return Err(FilterDenialReason::TargetMismatch);
        }
        return Ok(family);
    }
    Err(FilterDenialReason::UntargetedServiceDenied)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CompiledRole {
    pub(crate) outbound: CompiledOutbound,
    pub(crate) inbound: CompiledInbound,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum CredentialKind {
    Bearer,
    ClientCert,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct MatchedCredential {
    kind: CredentialKind,
    digest: [u8; 32],
}

impl std::fmt::Debug for MatchedCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("MatchedCredential")
            .field(&self.kind)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CompiledPeer {
    pub(crate) peer_id: PeerId,
    pub(crate) target: MountTarget,
    pub(crate) role: String,
    pub(crate) credential_kind: CredentialKind,
    pub(crate) credential_digest: [u8; 32],
    pub(crate) revoked: bool,
}

impl CompiledPeer {
    pub(crate) fn matches_credential(&self, matched: &MatchedCredential) -> bool {
        self.credential_kind == matched.kind
            && constant_time_eq_32(&self.credential_digest, &matched.digest)
    }
}

#[derive(Clone, Debug)]
pub struct ValidatedBridgePolicy {
    raw: BridgePolicy,
    roles: BTreeMap<String, CompiledRole>,
    peers: BTreeMap<String, CompiledPeer>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CredentialAuthResult {
    Authenticated {
        peer_id: PeerId,
        target: MountTarget,
        role: String,
        credential: MatchedCredential,
    },
    Revoked {
        peer_id: PeerId,
        target: MountTarget,
        role: String,
    },
    Unknown,
}

#[derive(Clone, Copy, Debug)]
pub struct PresentedCredentials<'a> {
    pub bearer_token: Option<&'a str>,
    pub client_cert_sha256: Option<[u8; 32]>,
}

impl ValidatedBridgePolicy {
    pub fn compile(
        policy: BridgePolicy,
        local_peer_id: Option<&PeerId>,
    ) -> Result<Self, BridgePolicyError> {
        let mut roles = BTreeMap::new();
        for (name, role) in &policy.roles {
            validate_role_name(name)?;
            for service in &role.outbound.allow_services {
                match NamePattern::parse_service(service)? {
                    NamePattern::Exact(_) => {}
                    NamePattern::TargetPrefix(_) => {
                        return Err(BridgePolicyError::OutboundWildcardForbidden {
                            service: service.clone(),
                        });
                    }
                }
            }
            let outbound_deny_services = role
                .outbound
                .deny_services
                .iter()
                .map(|raw| NamePattern::parse_service(raw))
                .collect::<Result<Vec<_>, _>>()?;
            let outbound_allow_plugins = role
                .outbound
                .allow_plugins
                .iter()
                .map(|raw| NamePattern::parse_plugin(raw))
                .collect::<Result<Vec<_>, _>>()?;
            let outbound_deny_plugins = role
                .outbound
                .deny_plugins
                .iter()
                .map(|raw| NamePattern::parse_plugin(raw))
                .collect::<Result<Vec<_>, _>>()?;

            for family in &role.inbound.allow_service_families {
                validate_family_name(family)?;
            }
            for family in &role.inbound.deny_service_families {
                validate_family_name(family)?;
            }
            let inbound_deny_services = role
                .inbound
                .deny_services
                .iter()
                .map(|raw| NamePattern::parse_service(raw))
                .collect::<Result<Vec<_>, _>>()?;
            let inbound_allow_plugins = role
                .inbound
                .allow_plugins
                .iter()
                .map(|raw| NamePattern::parse_plugin(raw))
                .collect::<Result<Vec<_>, _>>()?;
            let inbound_deny_plugins = role
                .inbound
                .deny_plugins
                .iter()
                .map(|raw| NamePattern::parse_plugin(raw))
                .collect::<Result<Vec<_>, _>>()?;

            roles.insert(
                name.clone(),
                CompiledRole {
                    outbound: CompiledOutbound {
                        allow_services: role.outbound.allow_services.clone(),
                        deny_services: outbound_deny_services,
                        allow_plugins: outbound_allow_plugins,
                        deny_plugins: outbound_deny_plugins,
                    },
                    inbound: CompiledInbound {
                        allow_service_families: role.inbound.allow_service_families.clone(),
                        deny_service_families: role.inbound.deny_service_families.clone(),
                        deny_services: inbound_deny_services,
                        allow_plugins: inbound_allow_plugins,
                        deny_plugins: inbound_deny_plugins,
                    },
                },
            );
        }

        let mut peers = BTreeMap::new();
        let mut seen_targets = BTreeSet::new();
        let mut seen_credentials = BTreeSet::new();
        for peer in &policy.peers {
            let peer_id = PeerId::new(peer.peer_id.clone()).map_err(|error| {
                BridgePolicyError::InvalidPeerId {
                    peer_id: peer.peer_id.clone(),
                    reason: error.to_string(),
                }
            })?;
            if local_peer_id.is_some_and(|local| local == &peer_id) {
                return Err(BridgePolicyError::PeerMatchesLocalId {
                    peer_id: peer.peer_id.clone(),
                });
            }
            if peers.contains_key(peer_id.as_str()) {
                return Err(BridgePolicyError::DuplicatePeerId {
                    peer_id: peer.peer_id.clone(),
                });
            }
            if peer.target.is_local() {
                return Err(BridgePolicyError::LocalTargetForbidden {
                    peer_id: peer.peer_id.clone(),
                });
            }
            let validated_target = MountTarget::remote(peer.target.as_str()).map_err(|source| {
                BridgePolicyError::InvalidTarget {
                    peer_id: peer.peer_id.clone(),
                    source,
                }
            })?;
            if !seen_targets.insert(validated_target.clone()) {
                return Err(BridgePolicyError::DuplicateTarget {
                    target: validated_target.as_str().to_owned(),
                });
            }
            if !roles.contains_key(&peer.role) {
                return Err(BridgePolicyError::UnknownRole {
                    peer_id: peer.peer_id.clone(),
                    role: peer.role.clone(),
                });
            }
            let (credential_kind, raw_hex) = match &peer.credential {
                PeerCredential::BearerSha256 { sha256 } => {
                    (CredentialKind::Bearer, sha256.as_str())
                }
                PeerCredential::ClientCertSha256 { sha256 } => {
                    (CredentialKind::ClientCert, sha256.as_str())
                }
            };
            let credential_digest = decode_sha256_hex(raw_hex).ok_or_else(|| {
                BridgePolicyError::InvalidCredentialDigest {
                    peer_id: peer.peer_id.clone(),
                }
            })?;
            if !seen_credentials.insert((credential_kind, credential_digest)) {
                return Err(BridgePolicyError::DuplicateCredential {
                    peer_id: peer.peer_id.clone(),
                });
            }
            peers.insert(
                peer_id.as_str().to_owned(),
                CompiledPeer {
                    peer_id,
                    target: validated_target,
                    role: peer.role.clone(),
                    credential_kind,
                    credential_digest,
                    revoked: peer.revoked,
                },
            );
        }

        Ok(Self {
            raw: policy,
            roles,
            peers,
        })
    }

    pub fn raw(&self) -> &BridgePolicy {
        &self.raw
    }

    pub(crate) fn role(&self, name: &str) -> Option<&CompiledRole> {
        self.roles.get(name)
    }

    pub(crate) fn peer(&self, peer_id: &str) -> Option<&CompiledPeer> {
        self.peers.get(peer_id)
    }

    pub(crate) fn peers(&self) -> impl Iterator<Item = &CompiledPeer> {
        self.peers.values()
    }

    pub fn authenticate(&self, presented: PresentedCredentials<'_>) -> CredentialAuthResult {
        let bearer_digest = presented.bearer_token.map(|token| {
            let mut digest = [0u8; 32];
            digest.copy_from_slice(&Sha256::digest(token.as_bytes()));
            digest
        });
        let mut matched: Option<&CompiledPeer> = None;
        for peer in self.peers.values() {
            let candidate = match peer.credential_kind {
                CredentialKind::Bearer => bearer_digest.as_ref(),
                CredentialKind::ClientCert => presented.client_cert_sha256.as_ref(),
            };
            if let Some(digest) = candidate
                && constant_time_eq_32(&peer.credential_digest, digest)
                && matched.is_none()
            {
                matched = Some(peer);
            }
        }
        match matched {
            Some(peer) if peer.revoked => CredentialAuthResult::Revoked {
                peer_id: peer.peer_id.clone(),
                target: peer.target.clone(),
                role: peer.role.clone(),
            },
            Some(peer) => CredentialAuthResult::Authenticated {
                peer_id: peer.peer_id.clone(),
                target: peer.target.clone(),
                role: peer.role.clone(),
                credential: MatchedCredential {
                    kind: peer.credential_kind,
                    digest: peer.credential_digest,
                },
            },
            None => CredentialAuthResult::Unknown,
        }
    }

    pub fn with_peer_revoked(&self, peer_id: &str, revoked: bool) -> Option<Self> {
        if !self.peers.contains_key(peer_id) {
            return None;
        }
        let mut next_raw = self.raw.clone();
        for peer in &mut next_raw.peers {
            if peer.peer_id == peer_id {
                peer.revoked = revoked;
            }
        }
        let mut next_peers = self.peers.clone();
        if let Some(peer) = next_peers.get_mut(peer_id) {
            peer.revoked = revoked;
        }
        Some(Self {
            raw: next_raw,
            roles: self.roles.clone(),
            peers: next_peers,
        })
    }
}

pub fn hex_sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(SHA256_HEX_LEN);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

pub fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(bytes);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn constant_time_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for index in 0..32 {
        diff |= a[index] ^ b[index];
    }
    std::hint::black_box(diff) == 0
}

fn decode_sha256_hex(raw: &str) -> Option<[u8; 32]> {
    if raw.len() != SHA256_HEX_LEN {
        return None;
    }
    let mut out = [0u8; 32];
    let bytes = raw.as_bytes();
    for (index, slot) in out.iter_mut().enumerate() {
        let hi = hex_nibble(bytes[index * 2])?;
        let lo = hex_nibble(bytes[index * 2 + 1])?;
        *slot = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterDirection {
    InboundAnnounce,
    InboundWithdraw,
    OutboundInvoke,
    ControlInvoke,
    ManifestDescribe,
    TransportAuth,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterDenialReason {
    DefaultDeny,
    ServiceDenylisted,
    PluginDenylisted,
    PluginNotAllowlisted,
    FamilyNotAllowlisted,
    TargetMismatch,
    UntargetedServiceDenied,
    ControlMethodDenied,
    InvalidAnnouncement,
    ManifestTargetMismatch,
    PeerRevoked,
    PeerUnknown,
    PeerNotReady,
    CredentialChanged,
    GenerationStale,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeRejection {
    pub seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    pub generation: u64,
    pub direction: FilterDirection,
    pub reason: FilterDenialReason,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    pub detail: String,
}

pub(crate) struct RejectionRecordInput {
    pub(crate) peer_id: Option<String>,
    pub(crate) target: Option<String>,
    pub(crate) role: Option<String>,
    pub(crate) generation: u64,
    pub(crate) direction: FilterDirection,
    pub(crate) reason: FilterDenialReason,
    pub(crate) service: Option<String>,
    pub(crate) plugin: Option<String>,
    pub(crate) method: Option<String>,
    pub(crate) detail: String,
}

pub(crate) fn truncate_utf8_bytes(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_owned();
    }
    if max_bytes <= 3 {
        let mut end = max_bytes;
        while end > 0 && !raw.is_char_boundary(end) {
            end -= 1;
        }
        return raw[..end].to_owned();
    }
    let mut end = max_bytes - 3;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + 3);
    out.push_str(&raw[..end]);
    out.push_str("...");
    out
}

impl BridgeRejection {
    fn approx_bytes(&self) -> usize {
        const FIXED_OVERHEAD_BYTES: usize = 128;
        FIXED_OVERHEAD_BYTES
            + self.peer_id.as_ref().map_or(0, String::len)
            + self.target.as_ref().map_or(0, String::len)
            + self.role.as_ref().map_or(0, String::len)
            + self.service.as_ref().map_or(0, String::len)
            + self.plugin.as_ref().map_or(0, String::len)
            + self.method.as_ref().map_or(0, String::len)
            + self.detail.len()
    }
}

struct AuditEntries {
    deque: VecDeque<BridgeRejection>,
    total_bytes: usize,
}

pub struct BridgeAuditLog {
    capacity: usize,
    max_bytes: usize,
    next_seq: AtomicU64,
    entries: Mutex<AuditEntries>,
}

impl Default for BridgeAuditLog {
    fn default() -> Self {
        Self::with_limits(DEFAULT_AUDIT_CAPACITY, DEFAULT_AUDIT_MAX_BYTES)
    }
}

impl BridgeAuditLog {
    pub fn with_capacity(capacity: usize) -> Self {
        Self::with_limits(capacity, DEFAULT_AUDIT_MAX_BYTES)
    }

    pub fn with_limits(capacity: usize, max_bytes: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            max_bytes: max_bytes.max(1024),
            next_seq: AtomicU64::new(1),
            entries: Mutex::new(AuditEntries {
                deque: VecDeque::new(),
                total_bytes: 0,
            }),
        }
    }

    pub(crate) fn record(&self, input: RejectionRecordInput) -> BridgeRejection {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let entry = BridgeRejection {
            seq,
            peer_id: input
                .peer_id
                .map(|value| truncate_utf8_bytes(&value, MAX_AUDIT_FIELD_BYTES)),
            target: input
                .target
                .map(|value| truncate_utf8_bytes(&value, MAX_AUDIT_FIELD_BYTES)),
            role: input
                .role
                .map(|value| truncate_utf8_bytes(&value, MAX_AUDIT_FIELD_BYTES)),
            generation: input.generation,
            direction: input.direction,
            reason: input.reason,
            service: input
                .service
                .map(|value| truncate_utf8_bytes(&value, MAX_AUDIT_FIELD_BYTES)),
            plugin: input
                .plugin
                .map(|value| truncate_utf8_bytes(&value, MAX_AUDIT_FIELD_BYTES)),
            method: input
                .method
                .map(|value| truncate_utf8_bytes(&value, MAX_AUDIT_FIELD_BYTES)),
            detail: truncate_utf8_bytes(&input.detail, MAX_AUDIT_DETAIL_BYTES),
        };
        tracing::warn!(
            seq = entry.seq,
            peer_id = entry.peer_id.as_deref().unwrap_or("unauthenticated"),
            target = entry.target.as_deref().unwrap_or(""),
            role = entry.role.as_deref().unwrap_or(""),
            generation = entry.generation,
            direction = ?entry.direction,
            reason = ?entry.reason,
            service = entry.service.as_deref().unwrap_or(""),
            plugin = entry.plugin.as_deref().unwrap_or(""),
            method = entry.method.as_deref().unwrap_or(""),
            detail = %entry.detail,
            "bridge filter rejected operation"
        );
        let entry_bytes = entry.approx_bytes();
        let mut entries = self.entries.lock().unwrap();
        while !entries.deque.is_empty()
            && (entries.deque.len() >= self.capacity
                || entries.total_bytes.saturating_add(entry_bytes) > self.max_bytes)
        {
            if let Some(evicted) = entries.deque.pop_front() {
                entries.total_bytes = entries.total_bytes.saturating_sub(evicted.approx_bytes());
            }
        }
        entries.total_bytes = entries.total_bytes.saturating_add(entry_bytes);
        entries.deque.push_back(entry.clone());
        entry
    }

    pub fn list(&self, since_seq: Option<u64>, limit: Option<usize>) -> Vec<BridgeRejection> {
        let entries = self.entries.lock().unwrap();
        let iter = entries
            .deque
            .iter()
            .filter(|entry| since_seq.is_none_or(|seq| entry.seq > seq));
        match limit {
            Some(max) => iter.take(max).cloned().collect(),
            None => iter.cloned().collect(),
        }
    }

    pub fn count(&self) -> u64 {
        self.next_seq.load(Ordering::Relaxed).saturating_sub(1)
    }

    pub fn retained_bytes(&self) -> usize {
        self.entries.lock().unwrap().total_bytes
    }
}
