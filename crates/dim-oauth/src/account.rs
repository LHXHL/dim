//! DimOAuth's `dimAccount` face.
use crate::{DimOAuth, PROVIDER_ID};
use dim_app_server::account::{
    AccountError, AccountFuture, AccountOperations, AvailabilityReply, CatalogReply,
    CredentialReply, CredentialRequest, DimAccount, RejectedRequest, TitleReply, TitleRequest,
};
use dim_app_server::managed_provider::{
    ManagedCatalog, ManagedProvider, WebSearchRequest, WebSearchResponse,
};
use tokio_util::sync::CancellationToken;

impl DimOAuth {
    /// The face the plugin provides at process scope.
    pub(crate) fn face(self: &std::sync::Arc<Self>) -> DimAccount {
        DimAccount::new(self.clone())
    }
}

impl AccountOperations for DimOAuth {
    fn availability(&self, _cancel: CancellationToken) -> AccountFuture<'_, AvailabilityReply> {
        let owner = self.clone();
        let inner = self.0.clone();
        Box::pin(async move {
            let _ = ManagedProvider::observe_account(&owner, PROVIDER_ID).await;
            Ok(AvailabilityReply {
                available: inner.store.account().borrow().unwrap_or(false),
            })
        })
    }

    fn subscribe(&self, cancel: CancellationToken) -> AccountFuture<'_, AvailabilityReply> {
        let inner = self.0.clone();
        Box::pin(async move {
            let mut account = inner.store.account();
            account.borrow_and_update();
            tokio::select! {
                _ = cancel.cancelled() => {
                    Err(AccountError::new("cancelled", "Account subscription cancelled"))
                }
                changed = account.changed() => {
                    if changed.is_err() {
                        Err(AccountError::new(
                            "reloading",
                            "The account owner is closing",
                        ))
                    } else {
                        Ok(AvailabilityReply {
                            available: account.borrow_and_update().unwrap_or(false),
                        })
                    }
                }
            }
        })
    }

    fn catalog(&self, cancel: CancellationToken) -> AccountFuture<'_, CatalogReply> {
        let inner = self.0.clone();
        Box::pin(async move {
            let catalog = inner
                .catalog(PROVIDER_ID.to_owned(), cancel)
                .await
                .map_err(AccountError::from)?;
            Ok(from_catalog(catalog))
        })
    }

    fn credential(
        &self,
        request: CredentialRequest,
        cancel: CancellationToken,
    ) -> AccountFuture<'_, CredentialReply> {
        let owner = self.clone();
        Box::pin(async move {
            if request.provider_id != PROVIDER_ID {
                return Err(AccountError::unavailable("Unknown account provider"));
            }
            let lease = ManagedProvider::credential(&owner, PROVIDER_ID, &request.model_id)
                .await
                .map_err(AccountError::from)?;
            let generation = lease.account.generation.to_string();
            let ticket = lease.id().to_owned();
            let reply = CredentialReply {
                generation: generation.clone(),
                ticket: ticket.clone(),
                protocol: lease.protocol,
                base_url: lease.base_url.clone(),
                headers: lease
                    .headers
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
                bearer: lease.bearer.clone(),
                account: lease.account.clone(),
            };
            owner.0.face_leases.lock().unwrap().insert(ticket, lease);
            if cancel.is_cancelled() {
                return Err(AccountError::new("cancelled", "Credential cancelled"));
            }
            Ok(reply)
        })
    }

    fn rejected(
        &self,
        request: RejectedRequest,
        _cancel: CancellationToken,
    ) -> AccountFuture<'_, ()> {
        let owner = self.clone();
        Box::pin(async move {
            let lease = owner.0.face_leases.lock().unwrap().remove(&request.ticket);
            let Some(lease) = lease else {
                return Ok(());
            };
            if lease.account.generation.to_string() != request.generation {
                owner
                    .0
                    .face_leases
                    .lock()
                    .unwrap()
                    .insert(request.ticket, lease);
                return Ok(());
            }
            owner
                .finish_rejected(&lease)
                .await
                .map_err(AccountError::from)
        })
    }

    fn search(
        &self,
        request: WebSearchRequest,
        cancel: CancellationToken,
    ) -> AccountFuture<'_, WebSearchResponse> {
        let owner = self.clone();
        Box::pin(async move {
            owner
                .web_search(request, cancel)
                .await
                .map_err(AccountError::from)
        })
    }

    fn title(
        &self,
        request: TitleRequest,
        cancel: CancellationToken,
    ) -> AccountFuture<'_, TitleReply> {
        let inner = self.0.clone();
        Box::pin(async move {
            if request.provider_id.trim().is_empty()
                || request.text.trim().is_empty()
                || request.text.chars().count() > 2000
            {
                return Err(AccountError::new(
                    "invalid_request",
                    "Invalid title generation request",
                ));
            }
            if request.provider_id != PROVIDER_ID {
                return Ok(TitleReply::Unavailable {
                    reason: dim_app_server::account::TitleUnavailableReason::UnsupportedProvider,
                });
            }
            let operation = inner.stop.child_token();
            let call = inner.generate_title(request, operation.clone());
            tokio::pin!(call);
            Ok(tokio::select! {
                reply = &mut call => reply,
                _ = cancel.cancelled() => {
                    operation.cancel();
                    call.await
                }
            })
        })
    }
}

fn from_catalog(catalog: ManagedCatalog) -> CatalogReply {
    CatalogReply {
        account: catalog.account,
        models: catalog.models,
    }
}
