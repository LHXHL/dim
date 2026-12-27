use super::{ChatGpt, Grant, ManagedError, Result, now};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{Client, RequestBuilder};
use serde::{Deserialize, de::DeserializeOwned};
use std::time::Duration;
use url::Url;

const OIDC_DOCUMENT: &str = "/.well-known/openid-configuration";

#[derive(Debug)]
pub(super) enum Failure {
    Account(ManagedError),
    Timeout(&'static str),
    Connect(&'static str),
    Interrupted(&'static str),
    InvalidResponse(&'static str),
    Http {
        step: &'static str,
        status: reqwest::StatusCode,
        request_id: Option<String>,
    },
}

impl From<ManagedError> for Failure {
    fn from(error: ManagedError) -> Self {
        Self::Account(error)
    }
}

impl Failure {
    pub(super) fn kind(&self) -> ManagedError {
        match self {
            Self::Account(error) => *error,
            Self::InvalidResponse(_) => ManagedError::InvalidResponse,
            _ => ManagedError::Transient,
        }
    }

    pub(super) fn message(&self) -> String {
        match self {
            Self::Account(ManagedError::StorageError) => {
                "Cannot read or save the ChatGPT account. Check file permissions and disk space."
                    .into()
            }
            Self::Account(ManagedError::RefreshRejected) => {
                "ChatGPT rejected the authorization code. Start a new browser sign-in.".into()
            }
            Self::Account(ManagedError::IdentityRejected) => {
                "ChatGPT identity verification failed. Start a new browser sign-in.".into()
            }
            Self::Account(ManagedError::Transient) => {
                "Could not initialize ChatGPT sign-in. Try again later.".into()
            }
            Self::Account(ManagedError::InvalidResponse) => {
                "ChatGPT returned invalid token details. Start a new browser sign-in.".into()
            }
            Self::Account(error) => super::super::ManagedProviderError::from(*error)
                .message
                .into(),
            Self::Timeout(step) => {
                format!("ChatGPT {step} timed out. Check your network and sign in again.")
            }
            Self::Connect(step) => format!(
                "ChatGPT {step} failed to connect. Check your network, proxy or TLS settings."
            ),
            Self::Interrupted(step) => {
                format!("ChatGPT {step} was interrupted. Check your network and sign in again.")
            }
            Self::InvalidResponse(step) => {
                format!("ChatGPT {step} returned an invalid response. Try signing in again later.")
            }
            Self::Http {
                step,
                status,
                request_id,
            } => {
                let action = match status.as_u16() {
                    429 => "Wait before signing in again.",
                    500..=599 => "Try signing in again later.",
                    _ => "Start a new browser sign-in.",
                };
                let mut message = format!("ChatGPT {step} failed (HTTP {status}). {action}");
                if let Some(id) = request_id {
                    message.push_str(&format!(" Request ID {id}"));
                }
                message
            }
        }
    }
}

#[derive(Deserialize)]
pub(super) struct Discovery {
    issuer: Url,
    jwks_uri: Url,
    pub(super) revocation_endpoint: Url,
}

#[derive(Deserialize)]
pub(super) struct TokenReply {
    access_token: String,
    refresh_token: String,
    pub(super) id_token: Option<String>,
    token_type: String,
    expires_in: u64,
    earliest_refresh_at: Option<RefreshTime>,
    scope: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RefreshTime {
    Unix(u64),
    Rfc3339(String),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    One(String),
    Many(Vec<String>),
}

#[derive(Deserialize)]
pub(super) struct Identity {
    iss: String,
    pub(super) sub: String,
    aud: Audience,
    azp: Option<String>,
    nonce: String,
    exp: u64,
    pub(super) email: Option<String>,
    pub(super) name: Option<String>,
}

#[derive(Deserialize)]
struct JwtHeader {
    alg: String,
    kid: String,
}

#[derive(Deserialize)]
struct Keys {
    keys: Vec<Key>,
}

#[derive(Deserialize)]
struct Key {
    kid: String,
    kty: String,
    n: Option<String>,
    e: Option<String>,
}

impl ChatGpt {
    pub(super) async fn client(&self) -> Result<&Client> {
        self.client
            .get_or_try_init(|| async {
                Client::builder()
                    .timeout(Duration::from_secs(15))
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                    .map_err(|_| ManagedError::Transient)
            })
            .await
    }

    pub(super) async fn discovery(&self) -> Result<&Discovery, Failure> {
        self.discovery
            .get_or_try_init(|| async {
                let url = self.issuer.join(OIDC_DOCUMENT).unwrap();
                let discovery: Discovery =
                    receive("OpenID discovery", self.client().await?.get(url), 64 * 1024).await?;
                if discovery.issuer.origin() != self.issuer.origin()
                    || [&discovery.jwks_uri, &discovery.revocation_endpoint]
                        .iter()
                        .any(|url| {
                            url.origin() != self.issuer.origin()
                                || !url.username().is_empty()
                                || url.password().is_some()
                                || url.fragment().is_some()
                        })
                {
                    return Err(Failure::InvalidResponse("OpenID discovery"));
                }
                Ok(discovery)
            })
            .await
    }

    pub(super) async fn identity(
        &self,
        id_token: &str,
        client_id: &str,
        nonce: &str,
    ) -> Result<Identity, Failure> {
        let (signed, signature) = id_token
            .rsplit_once('.')
            .ok_or(ManagedError::IdentityRejected)?;
        let (header, claims) = signed
            .split_once('.')
            .ok_or(ManagedError::IdentityRejected)?;
        let header: JwtHeader = jwt_part(header)?;
        if header.alg != "RS256" || header.kid.is_empty() {
            return Err(ManagedError::IdentityRejected.into());
        }
        let keys: Keys = receive(
            "signing key retrieval (JWKS)",
            self.client()
                .await?
                .get(self.discovery().await?.jwks_uri.clone()),
            256 * 1024,
        )
        .await?;
        let key = keys
            .keys
            .into_iter()
            .find(|key| key.kid == header.kid && key.kty == "RSA")
            .ok_or(ManagedError::IdentityRejected)?;
        let n = jwt_bytes(key.n.as_deref().ok_or(ManagedError::IdentityRejected)?)?;
        let e = jwt_bytes(key.e.as_deref().ok_or(ManagedError::IdentityRejected)?)?;
        ring::signature::RsaPublicKeyComponents { n: &n, e: &e }
            .verify(
                &ring::signature::RSA_PKCS1_2048_8192_SHA256,
                signed.as_bytes(),
                &jwt_bytes(signature)?,
            )
            .map_err(|_| ManagedError::IdentityRejected)?;
        let identity: Identity = jwt_part(claims)?;
        let audience = match &identity.aud {
            Audience::One(id) => id == client_id,
            Audience::Many(ids) => {
                ids.iter().any(|id| id == client_id)
                    && (ids.len() == 1 || identity.azp.as_deref() == Some(client_id))
            }
        };
        if identity.iss != self.issuer.origin().ascii_serialization()
            || !audience
            || identity
                .azp
                .as_deref()
                .is_some_and(|party| party != client_id)
            || identity.exp <= now()
            || identity.nonce != nonce
            || identity.sub.trim().is_empty()
        {
            return Err(ManagedError::IdentityRejected.into());
        }
        Ok(identity)
    }
}

impl TokenReply {
    pub(super) fn grant(self) -> Result<Grant> {
        let mut scopes: Vec<String> = self
            .scope
            .split_ascii_whitespace()
            .map(str::to_owned)
            .collect();
        scopes.sort_unstable();
        scopes.dedup();
        if !has_plan(&scopes) {
            return Err(ManagedError::PlanNotGranted);
        }
        if self.access_token.is_empty()
            || self.refresh_token.is_empty()
            || self.expires_in == 0
            || !self.token_type.eq_ignore_ascii_case("Bearer")
        {
            return Err(ManagedError::InvalidResponse);
        }
        Ok(Grant {
            access: self.access_token,
            refresh: self.refresh_token,
            expires_at: now()
                .checked_add(self.expires_in)
                .ok_or(ManagedError::InvalidResponse)?,
            earliest_refresh_at: self
                .earliest_refresh_at
                .map(|refresh| match refresh {
                    RefreshTime::Unix(seconds) => Ok(seconds),
                    RefreshTime::Rfc3339(text) => time::OffsetDateTime::parse(
                        &text,
                        &time::format_description::well_known::Rfc3339,
                    )
                    .ok()
                    .and_then(|date| date.unix_timestamp().try_into().ok())
                    .ok_or(ManagedError::InvalidResponse),
                })
                .transpose()?,
            scopes,
        })
    }
}

pub(super) fn has_plan(scopes: &[String]) -> bool {
    [
        "chatgpt.tokens.use.direct",
        "resource.invoke",
        "offline_access",
    ]
    .iter()
    .all(|required| scopes.iter().any(|scope| scope == required))
}

pub(super) async fn receive<T: DeserializeOwned>(
    step: &'static str,
    request: RequestBuilder,
    max_bytes: usize,
) -> Result<T, Failure> {
    let network = |error: reqwest::Error| {
        if error.is_timeout() {
            Failure::Timeout(step)
        } else if error.is_connect() {
            Failure::Connect(step)
        } else {
            Failure::Interrupted(step)
        }
    };
    let mut response = request.send().await.map_err(network)?;
    let status = response.status();
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network)? {
        if bytes.len().saturating_add(chunk.len()) > max_bytes {
            return Err(Failure::InvalidResponse(step));
        }
        bytes.extend_from_slice(&chunk);
    }
    if !status.is_success() {
        #[derive(Deserialize)]
        struct OAuthFailure {
            error: String,
        }
        if let Ok(failure) = serde_json::from_slice::<OAuthFailure>(&bytes)
            && matches!(
                failure.error.as_str(),
                "invalid_grant"
                    | "invalid_refresh_token"
                    | "token_expired"
                    | "refresh_token_expired"
                    | "refresh_token_invalidated"
                    | "refresh_token_reused"
            )
        {
            return Err(ManagedError::RefreshRejected.into());
        }
        let request_id = response
            .headers()
            .get("x-request-id")
            .and_then(|value| value.to_str().ok())
            .filter(|id| {
                let value = id.strip_prefix("req_").unwrap_or(id);
                matches!(value.len(), 32 | 36) && uuid::Uuid::try_parse(value).is_ok()
            })
            .map(str::to_owned);
        return Err(Failure::Http {
            step,
            status,
            request_id,
        });
    }
    serde_json::from_slice(&bytes).map_err(|_| Failure::InvalidResponse(step))
}

fn jwt_bytes(part: &str) -> Result<Vec<u8>> {
    URL_SAFE_NO_PAD
        .decode(part)
        .map_err(|_| ManagedError::IdentityRejected)
}

fn jwt_part<T: DeserializeOwned>(part: &str) -> Result<T> {
    serde_json::from_slice(&jwt_bytes(part)?).map_err(|_| ManagedError::IdentityRejected)
}
