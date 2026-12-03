//! The account faces (`dimAccount` and, in later blocks, the other account
//! owners): availability, subscription, catalog, credential and rejection,
//! plus the Dim account's search and title operations.
//!
//! An account owner answers these operations; a consumer never reaches the
//! account record or a credential lease directly. The face is data, so a Rust
//! caller reads the same operation a part of another language calls.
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

/// An account operation's failure: the code a caller acts on and its message.
#[derive(Clone, Debug, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[error("{message}")]
pub struct AccountError {
    pub code: String,
    pub message: String,
}

impl AccountError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new("unavailable", message)
    }
}

impl From<ManagedError> for AccountError {
    fn from(error: ManagedError) -> Self {
        let code = match error {
            ManagedError::TokenMissing
            | ManagedError::RefreshRejected
            | ManagedError::PlanNotGranted
            | ManagedError::InvalidStore
            | ManagedError::UnsupportedSchema
            | ManagedError::AccountRecoveryRequired
            | ManagedError::AccountResetBlocked
            | ManagedError::IdentityRejected
            | ManagedError::ConfigError => "unavailable",
            ManagedError::Cancelled => "cancelled",
            ManagedError::ServiceReloading => "reloading",
            _ => "failed",
        };
        Self::new(code, format!("{error:?}"))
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

/// A route's credential value and its generation. `ticket` is the value a
/// rejection names; the caller holds nothing it must release.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CredentialReply {
    pub generation: String,
    pub ticket: String,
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
    pub ticket: String,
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

/// Every operation one account owner serves.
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

/// The Dim account face. Its `search` and `title` operations are the former
/// `managedSearch` and `sessionTitleGenerator` bindings; the rest are the
/// account operations shared with the other account owners.
#[derive(Clone)]
pub struct DimAccount(Arc<dyn AccountOperations>);

impl DimAccount {
    pub fn new(operations: Arc<dyn AccountOperations>) -> Self {
        Self(operations)
    }
}

#[rutis::service(name = "dimAccount")]
impl DimAccount {
    /// Whether the owner currently stores a signed-in account.
    pub async fn availability(&self) -> Result<AvailabilityReply, AccountError> {
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        self.0.availability(cancel).await
    }

    /// Resolves on the owner's next account availability change.
    pub async fn subscribe(
        &self,
        cancelled: CancelledFn,
    ) -> Result<AvailabilityReply, AccountError> {
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        call_until_cancelled(cancelled, cancel.clone(), self.0.subscribe(cancel)).await
    }

    /// The account's relay model catalog.
    pub async fn catalog(&self, cancelled: CancelledFn) -> Result<CatalogReply, AccountError> {
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        call_until_cancelled(cancelled, cancel.clone(), self.0.catalog(cancel)).await
    }

    /// One route's credential value and generation.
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

    /// Settles a rejection of `request.ticket`. A stale generation is a
    /// no-op, so rejecting it never signs out its successor.
    pub async fn rejected(
        &self,
        request: RejectedRequest,
        cancelled: CancelledFn,
    ) -> Result<(), AccountError> {
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        call_until_cancelled(cancelled, cancel.clone(), self.0.rejected(request, cancel)).await
    }

    /// Searches with the signed-in account.
    pub async fn search(
        &self,
        request: WebSearchRequest,
        cancelled: CancelledFn,
    ) -> Result<WebSearchResponse, AccountError> {
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        call_until_cancelled(cancelled, cancel.clone(), self.0.search(request, cancel)).await
    }

    /// One title generation for the signed-in account.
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
