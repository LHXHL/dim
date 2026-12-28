use super::{MetadataError, SessionMetadata, SessionStore, SqliteStorage, StorageReport, Title};
use crate::protocol::{Catalog, CatalogResult};
use dim_agent_capabilities::host::CancelledFn;
use dim_agent_runtime::{
    AgentError, QueryPage, QueryResult, QuerySpec, SessionConfig, TimelineReadScope,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum StoreError {
    #[error("{message}")]
    InvalidInput { message: String },
    #[error("{message}")]
    InUse { message: String },
    #[error("{message}")]
    Closed { message: String },
    #[error("{message}")]
    NotFound { message: String },
    #[error("{message}")]
    Conflict { message: String },
    #[error("{message}")]
    Cancelled { message: String },
    #[error("{message}")]
    Storage { message: String },
    #[error("{message}")]
    StorageUnavailable { message: String },
}

impl From<AgentError> for StoreError {
    fn from(error: AgentError) -> Self {
        match error {
            AgentError::InvalidInput(message) => Self::InvalidInput { message },
            AgentError::InUse(message) => Self::InUse { message },
            AgentError::Closed(message) => Self::Closed { message },
            AgentError::Cancelled(message) => Self::Cancelled { message },
            AgentError::Storage(message) | AgentError::StorageBusy(message) => {
                Self::Storage { message }
            }
            other => Self::Storage {
                message: other.to_string(),
            },
        }
    }
}

impl From<MetadataError> for StoreError {
    fn from(error: MetadataError) -> Self {
        match error {
            MetadataError::Conflict => Self::Conflict {
                message: error.to_string(),
            },
            MetadataError::NotFound => Self::NotFound {
                message: error.to_string(),
            },
            MetadataError::Storage(message) => Self::Storage { message },
        }
    }
}

fn storage_report_error(error: AgentError) -> StoreError {
    match error {
        AgentError::Cancelled(message) | AgentError::Closed(message) => {
            StoreError::Cancelled { message }
        }
        other => StoreError::StorageUnavailable {
            message: other.to_string(),
        },
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmptyRequest {}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CatalogRequest {
    pub request: Catalog,
    #[serde(default)]
    pub agent: Option<String>,
    pub version: u32,
    pub hosts: Vec<String>,
    #[serde(default)]
    pub closed: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionIdRequest {
    pub session_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TimelineQueryRequest {
    pub scope: TimelineReadScope,
    pub query: QuerySpec,
    #[serde(default)]
    pub page: Option<QueryPage>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetTitleRequest {
    pub session_id: String,
    pub expected_revision: u64,
    #[serde(default)]
    pub title: Option<Title>,
}

pub struct StoreService {
    store: Arc<SessionStore>,
    db: Arc<SqliteStorage>,
}

impl StoreService {
    pub fn new(store: Arc<SessionStore>, db: Arc<SqliteStorage>) -> Self {
        Self { store, db }
    }
}

#[rutis::service(name = "store")]
impl StoreService {
    pub async fn catalog(
        &self,
        request: CatalogRequest,
        cancelled: CancelledFn,
    ) -> std::result::Result<CatalogResult, StoreError> {
        self.store
            .catalog(
                request.request,
                request.agent,
                request.version,
                request.hosts,
                request.closed,
                cancelled,
            )
            .await
            .map_err(Into::into)
    }

    pub async fn session_config(
        &self,
        request: SessionIdRequest,
    ) -> std::result::Result<Option<SessionConfig>, StoreError> {
        self.store
            .session_config(&request.session_id)
            .await
            .map_err(Into::into)
    }

    pub async fn query(
        &self,
        request: TimelineQueryRequest,
    ) -> std::result::Result<QueryResult, StoreError> {
        self.store
            .query(&request.scope, &request.query, request.page)
            .await
            .map_err(Into::into)
    }

    pub async fn metadata(
        &self,
        request: SessionIdRequest,
    ) -> std::result::Result<SessionMetadata, StoreError> {
        self.store
            .metadata(&request.session_id)
            .await
            .map_err(Into::into)
    }

    pub async fn set_title(
        &self,
        request: SetTitleRequest,
    ) -> std::result::Result<u64, StoreError> {
        self.store
            .set_title(
                &request.session_id,
                request.expected_revision,
                request.title,
            )
            .await
            .map_err(Into::into)
    }

    pub async fn storage_report(
        &self,
        _request: EmptyRequest,
    ) -> std::result::Result<StorageReport, StoreError> {
        self.db.storage_report().await.map_err(storage_report_error)
    }
}
