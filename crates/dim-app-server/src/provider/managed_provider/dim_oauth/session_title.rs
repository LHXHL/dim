use crate::provider::account::{TitleReply, TitleRequest, TitleUnavailableReason};
use crate::provider::managed_provider::dim_oauth::{Inner, ManagedError, PROVIDER_ID, http::text};
use serde_json::json;
use std::{sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

impl Inner {
    pub(crate) async fn generate_title(
        self: Arc<Self>,
        request: TitleRequest,
        cancel: CancellationToken,
    ) -> TitleReply {
        if cancel.is_cancelled() {
            return TitleReply::Cancelled;
        }
        if request.provider_id != PROVIDER_ID {
            return TitleReply::Unavailable {
                reason: TitleUnavailableReason::UnsupportedProvider,
            };
        }
        let result = self
            .authorized(
                |client, tokens| {
                    client
                        .post(format!(
                            "{}/v1/session/rename",
                            tokens.str("issuer").trim_end_matches('/')
                        ))
                        .timeout(Duration::from_secs(10))
                        .json(&json!({"messages":[{"role":"user","content":request.text}]}))
                },
                Some(&cancel),
            )
            .await;
        if cancel.is_cancelled() {
            return TitleReply::Cancelled;
        }
        let (_, status, body) = match result {
            Ok(response) => response,
            Err(error) => return title_failure(error),
        };
        if !status.is_success() {
            let reason = match body
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(|code| code.as_str())
            {
                Some("session_rename_disabled") => TitleUnavailableReason::Disabled,
                Some("session_rename_not_entitled") => TitleUnavailableReason::NotEntitled,
                Some("session_rename_quota_exhausted") => TitleUnavailableReason::QuotaExhausted,
                _ => return TitleReply::Failed,
            };
            return TitleReply::Unavailable { reason };
        }
        match text(body.get("title"), ManagedError::InvalidResponse) {
            Ok(title) => TitleReply::Generated { title },
            Err(_) => TitleReply::Failed,
        }
    }
}

fn title_failure(error: ManagedError) -> TitleReply {
    let reason = match error {
        ManagedError::Cancelled => return TitleReply::Cancelled,
        ManagedError::ServiceReloading => TitleUnavailableReason::ServiceReloading,
        ManagedError::TokenMissing
        | ManagedError::RefreshRejected
        | ManagedError::InvalidStore
        | ManagedError::UnsupportedSchema
        | ManagedError::AccountRecoveryRequired
        | ManagedError::AccountResetBlocked
        | ManagedError::IdentityRejected
        | ManagedError::ConfigError
        | ManagedError::AccountChanged => TitleUnavailableReason::AccountUnavailable,
        _ => return TitleReply::Failed,
    };
    TitleReply::Unavailable { reason }
}
