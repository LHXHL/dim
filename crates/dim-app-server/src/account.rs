use crate::managed_provider::{
    AccountSnapshot, ManagedError, ManagedModel, WebSearchRequest, WebSearchResponse,
};
use dim_agent_capabilities::host::{CancelledFn, call_until_cancelled};
use dim_agent_types::ModelProtocol;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub type AccountFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, AccountError>> + Send + 'a>>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum AccountError {
    #[error("{message}")]
    Unavailable { message: String },
    #[error("{message}")]
    SearchFailed { message: String },
    #[error("{message}")]
    InvalidRequest { message: String },
    #[error("{message}")]
    Cancelled { message: String },
    #[error("{message}")]
    Reloading { message: String },
    #[error("{message}")]
    Failed { message: String },
}

impl AccountError {
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::Unavailable {
            message: message.into(),
        }
    }

    pub fn search_failed(message: impl Into<String>) -> Self {
        Self::SearchFailed {
            message: message.into(),
        }
    }

    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::InvalidRequest {
            message: message.into(),
        }
    }

    pub fn cancelled(message: impl Into<String>) -> Self {
        Self::Cancelled {
            message: message.into(),
        }
    }

    pub fn reloading(message: impl Into<String>) -> Self {
        Self::Reloading {
            message: message.into(),
        }
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self::Failed {
            message: message.into(),
        }
    }

    pub fn from_search(error: ManagedError) -> Self {
        let message = format!("{error:?}");
        match error {
            ManagedError::TokenMissing
            | ManagedError::RefreshRejected
            | ManagedError::PlanNotGranted
            | ManagedError::InvalidStore
            | ManagedError::UnsupportedSchema
            | ManagedError::AccountRecoveryRequired
            | ManagedError::AccountResetBlocked
            | ManagedError::IdentityRejected
            | ManagedError::ConfigError => Self::Unavailable { message },
            ManagedError::Cancelled => Self::Cancelled { message },
            ManagedError::ServiceReloading => Self::Reloading { message },
            _ => Self::SearchFailed { message },
        }
    }
}

impl From<ManagedError> for AccountError {
    fn from(error: ManagedError) -> Self {
        let message = format!("{error:?}");
        match error {
            ManagedError::TokenMissing
            | ManagedError::RefreshRejected
            | ManagedError::PlanNotGranted
            | ManagedError::InvalidStore
            | ManagedError::UnsupportedSchema
            | ManagedError::AccountRecoveryRequired
            | ManagedError::AccountResetBlocked
            | ManagedError::IdentityRejected
            | ManagedError::ConfigError => Self::Unavailable { message },
            ManagedError::Cancelled => Self::Cancelled { message },
            ManagedError::ServiceReloading => Self::Reloading { message },
            _ => Self::Failed { message },
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AvailabilityReply {
    pub available: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CatalogReply {
    pub account: AccountSnapshot,
    pub models: Vec<ManagedModel>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CredentialRequest {
    pub provider_id: String,
    pub model_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CredentialReply {
    pub generation: String,
    pub protocol: ModelProtocol,
    pub base_url: String,
    pub headers: BTreeMap<String, String>,
    pub bearer: String,
    pub account: AccountSnapshot,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RejectedRequest {
    pub generation: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TitleRequest {
    pub provider_id: String,
    pub text: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TitleReply {
    Generated { title: String },
    Unavailable { reason: TitleUnavailableReason },
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TitleUnavailableReason {
    UnsupportedProvider,
    AccountUnavailable,
    Disabled,
    NotEntitled,
    QuotaExhausted,
    ServiceReloading,
}

pub trait AccountOperations: Send + Sync + 'static {
    fn availability(&self, cancel: CancellationToken) -> AccountFuture<'_, AvailabilityReply>;
    fn subscribe(&self, cancel: CancellationToken) -> AccountFuture<'_, AvailabilityReply>;
    fn catalog(&self, cancel: CancellationToken) -> AccountFuture<'_, CatalogReply>;
    fn credential(
        &self,
        request: CredentialRequest,
        cancel: CancellationToken,
    ) -> AccountFuture<'_, CredentialReply>;
    fn rejected(
        &self,
        request: RejectedRequest,
        cancel: CancellationToken,
    ) -> AccountFuture<'_, ()>;
    fn search(
        &self,
        request: WebSearchRequest,
        cancel: CancellationToken,
    ) -> AccountFuture<'_, WebSearchResponse>;
    fn title(
        &self,
        request: TitleRequest,
        cancel: CancellationToken,
    ) -> AccountFuture<'_, TitleReply>;
}

#[derive(Clone)]
pub struct DimAccount(Arc<dyn AccountOperations>);

impl DimAccount {
    pub fn new(operations: Arc<dyn AccountOperations>) -> Self {
        Self(operations)
    }
}

#[rutis::service(name = "dimAccount")]
impl DimAccount {
    pub async fn availability(&self) -> Result<AvailabilityReply, AccountError> {
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        self.0.availability(cancel).await
    }

    pub async fn subscribe(
        &self,
        cancelled: CancelledFn,
    ) -> Result<AvailabilityReply, AccountError> {
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        call_until_cancelled(cancelled, cancel.clone(), self.0.subscribe(cancel)).await
    }

    pub async fn catalog(&self, cancelled: CancelledFn) -> Result<CatalogReply, AccountError> {
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        call_until_cancelled(cancelled, cancel.clone(), self.0.catalog(cancel)).await
    }

    pub async fn credential(
        &self,
        request: CredentialRequest,
        cancelled: CancelledFn,
    ) -> Result<CredentialReply, AccountError> {
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        call_until_cancelled(
            cancelled,
            cancel.clone(),
            self.0.credential(request, cancel),
        )
        .await
    }

    pub async fn rejected(
        &self,
        request: RejectedRequest,
        cancelled: CancelledFn,
    ) -> Result<(), AccountError> {
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        call_until_cancelled(cancelled, cancel.clone(), self.0.rejected(request, cancel)).await
    }

    pub async fn search(
        &self,
        request: WebSearchRequest,
        cancelled: CancelledFn,
    ) -> Result<WebSearchResponse, AccountError> {
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        call_until_cancelled(cancelled, cancel.clone(), self.0.search(request, cancel)).await
    }

    pub async fn title(
        &self,
        request: TitleRequest,
        cancelled: CancelledFn,
    ) -> Result<TitleReply, AccountError> {
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        call_until_cancelled(cancelled, cancel.clone(), self.0.title(request, cancel)).await
    }
}
