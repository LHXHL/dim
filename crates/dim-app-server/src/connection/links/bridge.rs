pub mod mux;
pub mod policy;
pub mod relay;
pub mod ws;

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use rutis_bridge::PeerId;
use serde::{Deserialize, Serialize};

pub use mux::{AuthenticatedPeer, BridgeMux, BridgeMuxError, BridgePeerStatus, BridgeStatusReply};
pub use policy::{
    BridgeAuditLog, BridgePolicy, BridgePolicyError, BridgeRejection, CredentialAuthResult,
    EnrolledPeer, FilterDenialReason, FilterDirection, InboundPolicy, MatchedCredential,
    OutboundPolicy, PeerCredential, PeerRolePolicy, PresentedCredentials, ValidatedBridgePolicy,
    hex_sha256, sha256_bytes,
};
pub use relay::{BRIDGE_FILTER_DENIED_CODE, BridgeRelayError};
pub use ws::{BoundBridgeListener, BridgeListenerConfig, BridgeListenerError, BridgeTlsConfig};

static NEXT_TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, thiserror::Error)]
pub enum BridgeConfigError {
    #[error("failed reading bridge config {path}: {source}")]
    Read {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid bridge config JSON {path}: {source}")]
    Parse {
        path: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("failed writing bridge config {path}: {detail}")]
    Write { path: String, detail: String },
    #[error(transparent)]
    Listener(#[from] BridgeListenerError),
    #[error(transparent)]
    Policy(#[from] BridgePolicyError),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BridgeConfig {
    pub listener: BridgeListenerConfig,
    #[serde(default)]
    pub policy: BridgePolicy,
}

impl BridgeConfig {
    pub fn validate_schema(
        &self,
        local_peer_id: Option<&PeerId>,
    ) -> Result<ValidatedBridgePolicy, BridgeConfigError> {
        self.listener.validate()?;
        let compiled = ValidatedBridgePolicy::compile(self.policy.clone(), local_peer_id)?;
        Ok(compiled)
    }

    pub fn validate(
        &self,
        local_peer_id: Option<&PeerId>,
    ) -> Result<ValidatedBridgePolicy, BridgeConfigError> {
        let compiled = self.validate_schema(local_peer_id)?;
        if let Some(tls) = &self.listener.tls {
            ws::build_tls_acceptor(tls)?;
        }
        Ok(compiled)
    }
}

pub fn read_bridge_config(path: &Path) -> Result<BridgeConfig, BridgeConfigError> {
    let bytes = std::fs::read(path).map_err(|source| BridgeConfigError::Read {
        path: path.display().to_string(),
        source,
    })?;
    serde_json::from_slice(&bytes).map_err(|source| BridgeConfigError::Parse {
        path: path.display().to_string(),
        source,
    })
}

pub fn write_bridge_config(path: &Path, config: &BridgeConfig) -> Result<(), BridgeConfigError> {
    config.validate_schema(None)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| BridgeConfigError::Write {
            path: path.display().to_string(),
            detail: error.to_string(),
        })?;
    }
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return Err(BridgeConfigError::Write {
            path: path.display().to_string(),
            detail: "refusing to overwrite symlink".into(),
        });
    }
    let payload = serde_json::to_vec_pretty(config).map_err(|error| BridgeConfigError::Write {
        path: path.display().to_string(),
        detail: error.to_string(),
    })?;
    let seq = NEXT_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("bridge.json");
    let temp = path.with_file_name(format!(".{file_name}.tmp-{}-{seq}", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let write_result = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut file = options.open(&temp)?;
        file.write_all(&payload)?;
        file.sync_all()?;
        std::fs::rename(&temp, path)?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&temp);
        return Err(BridgeConfigError::Write {
            path: path.display().to_string(),
            detail: error.to_string(),
        });
    }
    Ok(())
}
