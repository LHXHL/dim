use rutis::host::BoxFuture;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use tokio_util::sync::CancellationToken;

pub const PAGE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Revision(pub i64);

impl From<Revision> for String {
    fn from(value: Revision) -> Self {
        value.0.to_string()
    }
}

impl TryFrom<String> for Revision {
    type Error = RecordError;

    fn try_from(value: String) -> Result<Self, RecordError> {
        let revision = value.parse::<i64>().map_err(|_| RecordError::Invalid)?;
        if revision < 0 || revision.to_string() != value {
            return Err(RecordError::Invalid);
        }
        Ok(Self(revision))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadRecords {
    pub store: String,
    pub after: Option<String>,
    pub at: Option<Revision>,
    pub limit: u16,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginRecord {
    pub key: String,
    pub revision: Revision,
    pub body: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordPage {
    pub revision: Revision,
    pub records: Vec<PluginRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
    pub shared: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum RecordChange {
    Insert { key: String, body: String },
    Replace { key: String, body: String },
    Delete { key: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommitRecords {
    pub store: String,
    pub base: Revision,
    pub changes: Vec<RecordChange>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordsCommitted {
    pub revision: Revision,
}

#[derive(Debug, thiserror::Error, Serialize, PartialEq, Eq)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum RecordError {
    #[error("invalid plugin record request")]
    Invalid,
    #[error("plugin record revision or key conflict")]
    Conflict,
    #[error("invalid persisted plugin record")]
    Corrupt,
    #[error("plugin record store is closed")]
    Closed,
    #[error("plugin record store is busy")]
    Busy,
    #[error("plugin record operation cancelled")]
    Cancelled,
    #[error("plugin record storage failed: {message}")]
    Storage { message: String },
    #[error("plugin record commit outcome unknown: {message}")]
    CommitUnknown { message: String },
}

pub trait RecordStore: Send + Sync + 'static {
    fn read(
        &self,
        request: ReadRecords,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<RecordPage, RecordError>>;
    fn commit(
        &self,
        request: CommitRecords,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<RecordsCommitted, RecordError>>;
}

pub struct PluginRecords {
    store: Box<dyn RecordStore>,
    closed: CancellationToken,
}

impl PluginRecords {
    pub fn new(store: impl RecordStore, closed: CancellationToken) -> Self {
        Self {
            store: Box::new(store),
            closed,
        }
    }
}

pub fn record_key(kind: &str, id: &str) -> String {
    use sha2::{Digest, Sha256};
    if kind.len() + 1 + id.len() <= 256 && !id.contains('\0') {
        format!("{kind}/{id}")
    } else {
        format!("{kind}#{:x}", Sha256::digest(id))
    }
}

fn valid_name(name: &str) -> bool {
    (1..=256).contains(&name.len()) && !name.contains('\0')
}

#[rutis::service(name = "pluginRecords")]
impl PluginRecords {
    pub async fn read(&self, request: ReadRecords) -> Result<RecordPage, RecordError> {
        if !valid_name(&request.store)
            || request.limit > 256
            || request.after.as_deref().is_some_and(|key| !valid_name(key))
            || request.at.is_some_and(|at| at.0 < 0)
        {
            return Err(RecordError::Invalid);
        }
        if self.closed.is_cancelled() {
            return Err(RecordError::Closed);
        }
        self.store.read(request, self.closed.clone()).await
    }

    pub async fn commit(&self, request: CommitRecords) -> Result<RecordsCommitted, RecordError> {
        if !valid_name(&request.store)
            || request.changes.is_empty()
            || !(0..i64::MAX).contains(&request.base.0)
        {
            return Err(RecordError::Invalid);
        }
        let mut keys = HashSet::new();
        for change in &request.changes {
            let (key, body) = match change {
                RecordChange::Insert { key, body } | RecordChange::Replace { key, body } => {
                    (key, body.as_str())
                }
                RecordChange::Delete { key } => (key, ""),
            };
            if !valid_name(key) || body.contains('\0') || !keys.insert(key) {
                return Err(RecordError::Invalid);
            }
        }
        if self.closed.is_cancelled() {
            return Err(RecordError::Closed);
        }
        self.store.commit(request, self.closed.clone()).await
    }
}
