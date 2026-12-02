//! The account owner's `title` operation (DimOAuth.md): the relay's session
//! rename endpoint, with the account's credential. The call is data: a
//! provider and the text, answering the relay's title or one of the face's
//! error codes.
use crate::{DimOAuth, Inner, ManagedError, PROVIDER_ID, http::text};
use rutis_bridge::session::{HostDispatch, Reply, Value, arg, settle};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

/// One title request: the adopted provider and the text it titles.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TitleRequest {
    pub provider: String,
    pub text: String,
}

/// The relay's answer.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TitleReply {
    pub title: String,
}

impl HostDispatch for DimOAuth {
    fn methods(&self) -> Option<serde_json::Value> {
        Some(json!({"title":"async"}))
    }

    fn invoke(&self, method: &str, args: Value) -> Reply {
        let invalid = || {
            rutis_bridge::exports::failure(
                "TitleError",
                "invalid",
                "Invalid title request".into(),
                None,
            )
        };
        if method != "title" {
            return Err(invalid());
        }
        let mut args = args.list().map_err(|_| invalid())?.into_iter();
        let request: TitleRequest = serde_json::from_value(
            args.next()
                .ok_or_else(invalid)?
                .json()
                .map_err(|_| invalid())?,
        )
        .map_err(|_| invalid())?;
        if request.provider.trim().is_empty()
            || request.text.trim().is_empty()
            || request.text.chars().count() > 2000
        {
            return Err(invalid());
        }
        let cancelled = match args.next() {
            None | Some(Value::Undefined) => None,
            Some(Value::Reference(callback)) if callback.is_function() => Some(callback),
            Some(_) => return Err(invalid()),
        };
        if args.next().is_some() {
            return Err(invalid());
        }
        let cancel = self.0.stop.child_token();
        let operation_cancel = cancel.clone();
        let call = self
            .owned(move |inner| async move { Ok(inner.title(request, operation_cancel).await) });
        Ok(Value::future(async move {
            let _dropped = cancel.clone().drop_guard();
            tokio::pin!(call);
            let result = if let Some(cancelled) = cancelled {
                tokio::select! {
                    result = &mut call => result,
                    _ = async {
                        let returned = cancelled.call_async(Value::List(vec![])).await?;
                        settle(returned).await
                    } => {
                        cancel.cancel();
                        call.await
                    }
                }
            } else {
                call.await
            };
            match result {
                Ok(Ok(title)) => arg(&TitleReply { title }),
                Ok(Err(error)) => Err(error),
                Err(_) => Err(rutis_bridge::exports::failure(
                    "TitleError",
                    "failed",
                    "The title request failed".into(),
                    None,
                )),
            }
        }))
    }
}

impl Inner {
    async fn title(
        self: Arc<Self>,
        request: TitleRequest,
        cancel: CancellationToken,
    ) -> Result<String, rutis::Error> {
        if cancel.is_cancelled() {
            return Err(title_error("cancelled", "The title request was cancelled"));
        }
        if request.provider != PROVIDER_ID {
            return Err(title_error(
                "unsupported_provider",
                "The provider does not belong to this account",
            ));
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
            return Err(title_error("cancelled", "The title request was cancelled"));
        }
        let (_, status, body) = match result {
            Ok(response) => response,
            Err(error) => return Err(title_failure(error)),
        };
        if !status.is_success() {
            let code = match body
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(|code| code.as_str())
            {
                Some(
                    "session_rename_disabled"
                    | "session_rename_not_entitled"
                    | "session_rename_quota_exhausted",
                ) => "unavailable",
                _ => "failed",
            };
            return Err(title_error(code, "The relay refused the title request"));
        }
        text(body.get("title"), ManagedError::InvalidResponse)
            .map_err(|_| title_error("failed", "The relay returned no title"))
    }
}

fn title_error(code: &str, message: &str) -> rutis::Error {
    rutis_bridge::exports::failure("TitleError", code, message.into(), None)
}

fn title_failure(error: ManagedError) -> rutis::Error {
    match error {
        ManagedError::Cancelled => title_error("cancelled", "The title request was cancelled"),
        ManagedError::ServiceReloading => title_error("closed", "The account owner is unloading"),
        ManagedError::TokenMissing
        | ManagedError::RefreshRejected
        | ManagedError::InvalidStore
        | ManagedError::UnsupportedSchema
        | ManagedError::AccountRecoveryRequired
        | ManagedError::AccountResetBlocked
        | ManagedError::IdentityRejected
        | ManagedError::ConfigError
        | ManagedError::AccountChanged => title_error("unavailable", "The account is unavailable"),
        _ => title_error("failed", "The title request failed"),
    }
}
