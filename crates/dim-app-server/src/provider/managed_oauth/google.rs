use super::{OAuthError, Result, Service, req, response_json};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use reqwest::StatusCode;
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};
use url::Url;
use uuid::Uuid;

pub(crate) const SCOPE: &str = "https://www.googleapis.com/auth/generative-language.peruserquota";

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct ProofKey {
    pkcs8: String,
    nonce: Option<String>,
}

#[derive(Serialize)]
struct Jwk<'a> {
    kty: &'a str,
    crv: &'a str,
    x: String,
    y: String,
}

#[derive(Serialize)]
struct ProofHeader<'a> {
    alg: &'a str,
    typ: &'a str,
    jwk: Jwk<'a>,
}

#[derive(Serialize)]
struct Claims<'a> {
    htm: &'a str,
    htu: &'a Url,
    iat: u64,
    jti: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    nonce: Option<&'a str>,
}

fn encoded(value: &impl Serialize) -> Result<String> {
    serde_json::to_vec(value)
        .map(|bytes| B64.encode(bytes))
        .map_err(|_| OAuthError::Config("DPoP claims"))
}

impl ProofKey {
    pub(super) fn generate() -> Result<Self> {
        let key =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
                .map_err(|_| OAuthError::Config("DPoP key generation"))?;
        Ok(Self {
            pkcs8: B64.encode(key.as_ref()),
            nonce: None,
        })
    }

    fn sign(&self, endpoint: &Url, jti: &str, iat: u64) -> Result<String> {
        let rng = SystemRandom::new();
        let bytes = B64
            .decode(&self.pkcs8)
            .map_err(|_| OAuthError::InvalidStore("DPoP key"))?;
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &bytes, &rng)
            .map_err(|_| OAuthError::InvalidStore("DPoP key"))?;
        let point = key.public_key().as_ref();
        let header = ProofHeader {
            alg: "ES256",
            typ: "dpop+jwt",
            jwk: Jwk {
                kty: "EC",
                crv: "P-256",
                x: B64.encode(&point[1..33]),
                y: B64.encode(&point[33..]),
            },
        };
        let payload = Claims {
            htm: "POST",
            htu: endpoint,
            iat,
            jti,
            nonce: self.nonce.as_deref(),
        };
        let input = format!("{}.{}", encoded(&header)?, encoded(&payload)?);
        let sig = key
            .sign(&rng, input.as_bytes())
            .map_err(|_| OAuthError::Config("DPoP signature"))?;
        Ok(format!("{input}.{}", B64.encode(sig.as_ref())))
    }
}

#[derive(Deserialize)]
struct Identity {
    iss: String,
    aud: String,
    sub: String,
    exp: u64,
    nonce: String,
}

pub(super) fn authorization_error(reason: &str) -> OAuthError {
    match reason {
        "unauthorized_client" | "invalid_client" | "invalid_scope" => OAuthError::InvalidResponse(
            "Google has not authorized this desktop client for AI Ultra plan access",
        ),
        "access_denied" => OAuthError::Rejected,
        _ => OAuthError::InvalidResponse("Google did not authorize sign-in"),
    }
}

pub(super) fn has_quota(scope: &Value) -> bool {
    scope
        .as_str()
        .is_some_and(|s| s.split_ascii_whitespace().any(|item| item == SCOPE))
}

pub(super) fn check_grant(value: &Value, client: &str, nonce: &str) -> Result<()> {
    if !has_quota(&value["scope"]) {
        return Err(OAuthError::InvalidResponse(
            "Google did not grant Google AI Ultra plan access",
        ));
    }
    let token = req(value, "id_token")?;
    let fields = token.split('.').collect::<Vec<_>>();
    let [_, payload, _] = fields[..] else {
        return Err(OAuthError::InvalidResponse("Google ID token"));
    };
    let claims: Identity = B64
        .decode(payload)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .ok_or(OAuthError::InvalidResponse("Google ID token"))?;
    if !matches!(
        claims.iss.as_str(),
        "accounts.google.com" | "https://accounts.google.com"
    ) || claims.aud != client
        || claims.nonce != nonce
        || claims.sub.is_empty()
        || claims.exp <= Service::now() / 1000
    {
        return Err(OAuthError::InvalidResponse("Google ID token claims"));
    }
    Ok(())
}

impl Service {
    pub(super) async fn google_token(
        &self,
        mut form: Vec<(&str, &str)>,
        key: &mut ProofKey,
        code: Option<&str>,
    ) -> Result<(StatusCode, Value)> {
        let secret = self
            .google_secret
            .as_deref()
            .ok_or(OAuthError::Config("Google desktop client"))?;
        form.extend([
            ("client_id", self.config.client_id.as_str()),
            ("client_secret", secret),
        ]);
        let mut server_time = None;
        let mut retried_nonce = false;
        loop {
            let jti = code
                .map(|code| B64.encode(Sha256::digest(code.as_bytes())))
                .unwrap_or_else(|| Uuid::new_v4().to_string());
            let proof = key.sign(
                &self.config.token,
                &jti,
                server_time.unwrap_or_else(|| Service::now() / 1000),
            )?;
            let response = self
                .token_request()
                .await?
                .header("DPoP", proof)
                .form(&form)
                .send()
                .await
                .map_err(|_| OAuthError::Transient(None))?;
            let nonce = response
                .headers()
                .get("dpop-nonce")
                .and_then(|v| v.to_str().ok())
                .map(String::from);
            let date = response
                .headers()
                .get("date")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<httpdate::HttpDate>().ok())
                .map(SystemTime::from)
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs());
            let (status, value) = response_json(response).await?;
            if status.is_success() {
                if nonce.is_some() {
                    key.nonce = nonce;
                }
            } else if code.is_none() {
                match value.get("error").and_then(Value::as_str) {
                    Some("use_dpop_nonce")
                        if !retried_nonce && nonce.is_some() && key.nonce != nonce =>
                    {
                        key.nonce = nonce;
                        retried_nonce = true;
                        continue;
                    }
                    Some("invalid_dpop_proof") if server_time.is_none() && date.is_some() => {
                        server_time = date;
                        continue;
                    }
                    _ => {}
                }
            }
            return Ok((status, value));
        }
    }
}

pub(crate) const ID: &str = "google-ai-ultra";
pub(crate) const NAMESPACE: &str = "account.google";
const ISSUER: &str = "https://accounts.google.com";
const API: &str = "https://generativelanguage.googleapis.com/v1beta";

const fn present(value: Option<&'static str>) -> Option<&'static str> {
    match value {
        Some(s) if !s.is_empty() => Some(s),
        _ => None,
    }
}

pub(crate) const CLIENT: Option<(&str, &str)> =
    if present(option_env!("DIM_RELEASE_BUILD")).is_some() {
        None
    } else {
        match (
            present(option_env!("GOOGLE_CLIENT_ID")),
            present(option_env!("GOOGLE_CLIENT_SEC")),
        ) {
            (None, None) => None,
            (Some(id), Some(secret)) => Some((id, secret)),
            _ => panic!("set GOOGLE_CLIENT_ID and GOOGLE_CLIENT_SEC together"),
        }
    };

pub(crate) fn config(client_id: &str) -> super::Config {
    super::Config {
        issuer: Url::parse(ISSUER).unwrap(),
        authorization: Some(Url::parse("https://accounts.google.com/o/oauth2/v2/auth").unwrap()),
        token: Url::parse("https://oauth2.googleapis.com/token").unwrap(),
        relay: Url::parse(API).unwrap(),
        scope: format!("openid email profile {SCOPE}"),
        client_id: client_id.into(),
        device: None,
        redirect: None,
    }
}

pub(crate) fn descriptor() -> crate::provider::managed_provider::ProviderDescriptor {
    crate::provider::managed_provider::ProviderDescriptor {
        provider_id: ID.into(),
        display_name: "Google AI Ultra".into(),
        login_methods: vec!["browser".into()],
        default_directory: None,
    }
}

use crate::provider::managed_provider::{AccountSnapshot, AccountView};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

fn snapshot(epoch: Option<Uuid>, subject: Option<&str>) -> AccountSnapshot {
    AccountSnapshot {
        credential_epoch: epoch.unwrap_or_default().to_string(),
        generation: u64::from(subject.is_some()),
        account: subject.map(|sub| AccountView {
            issuer: ISSUER.into(),
            subject: sub.into(),
            uid: None,
            email: None,
            name: None,
            granted_scopes: vec![SCOPE.into()],
        }),
    }
}

impl Service {
    pub(crate) async fn google_status(
        self: &Arc<Self>,
        cancel: &CancellationToken,
    ) -> Result<AccountSnapshot> {
        self.owned(cancel, |service, cancel| async move {
            let record = service.read(&cancel).await?;
            record.revision()?;
            if record.tokens.is_some() && record.state.is_none() {
                return Err(OAuthError::RecoveryRequired);
            }
            Ok(snapshot(
                record.state.map(|s| s.generation),
                record.tokens.as_ref().and_then(|t| t.account_id.as_deref()),
            ))
        })
        .await
    }

    pub(crate) async fn google_begin(
        self: &Arc<Self>,
        redirect: &str,
        cancel: &CancellationToken,
    ) -> Result<super::BrowserBegin> {
        let uri = Url::parse(redirect).map_err(|_| OAuthError::InvalidCallback("redirect URI"))?;
        if uri.scheme() != "http"
            || uri.host_str() != Some("127.0.0.1")
            || uri.port().is_none()
            || uri.path() != "/auth/callback"
            || uri.query().is_some()
            || !super::safe_url(&uri)
        {
            return Err(OAuthError::InvalidCallback("Google loopback redirect"));
        }
        self.owned(cancel, move |service, cancel| async move {
            service.begin_browser_inner(Some(uri), &cancel).await
        })
        .await
    }
}

impl super::CredentialLease {
    pub(crate) fn google_account(&self) -> AccountSnapshot {
        snapshot(Some(self.generation), self.account_id.as_deref())
    }
}

pub(crate) fn provide(
    ctx: &rutis::Ctx,
    methods: &crate::methods::ManagementMethods,
    service: Arc<Service>,
) -> rutis::Result<()> {
    use crate::protocol::Empty;
    use crate::provider::managed_provider::management::{
        BrowserLogin, LoginAttempt, attempt_id, managed_attempt, managed_oauth_error as error,
    };
    use dim_agent_capabilities::methods::{Interruption, MethodDecl, params, reply};
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Begin {
        redirect_uri: String,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Complete {
        attempt_id: Uuid,
        callback_url: Url,
    }
    crate::methods::ManagementMethods::register_handler(
        methods,
        ctx,
        NAMESPACE,
        [
            "account.google.status",
            "account.google.login.browser.begin",
            "account.google.login.browser.complete",
            "account.google.login.status",
            "account.google.login.cancel",
            "account.google.logout",
        ]
        .into_iter()
        .map(|m| {
            MethodDecl::new(
                m,
                !matches!(m, "account.google.status" | "account.google.login.status"),
                Interruption::Drain,
            )
        })
        .collect(),
        Arc::new(move |call, cancel, _| {
            let service = service.clone();
            Box::pin(async move {
                match call.method.as_str() {
                    "account.google.status" => {
                        let _: Empty = params(call.params)?;
                        reply(service.google_status(&cancel).await.map_err(error)?)
                    }
                    "account.google.login.browser.begin" => {
                        let p: Begin = params(call.params)?;
                        let r = service
                            .google_begin(&p.redirect_uri, &cancel)
                            .await
                            .map_err(error)?;
                        reply(BrowserLogin {
                            attempt_id: r.attempt_id.to_string(),
                            authorization_url: r.authorization_url.into(),
                            expires_at: r.expires_at,
                        })
                    }
                    "account.google.login.browser.complete" => {
                        let p: Complete = params(call.params)?;
                        service
                            .complete_browser(p.attempt_id, p.callback_url, &cancel)
                            .await
                            .map_err(error)?;
                        reply(service.google_status(&cancel).await.map_err(error)?)
                    }
                    "account.google.login.status" => {
                        let p: LoginAttempt = params(call.params)?;
                        reply(managed_attempt(
                            service
                                .attempt_status(attempt_id(&p)?)
                                .await
                                .map_err(error)?,
                        ))
                    }
                    "account.google.login.cancel" => {
                        let p: LoginAttempt = params(call.params)?;
                        service
                            .cancel_attempt(attempt_id(&p)?)
                            .await
                            .map_err(error)?;
                        reply(Empty {})
                    }
                    "account.google.logout" => {
                        let _: Empty = params(call.params)?;
                        service.logout(&cancel).await.map_err(error)?;
                        reply(service.google_status(&cancel).await.map_err(error)?)
                    }
                    _ => unreachable!("registered Google account method"),
                }
            })
        }),
    )?;
    Ok(())
}

pub(crate) fn models() -> Vec<crate::provider::managed_provider::ManagedModel> {
    use crate::provider::managed_provider::ManagedModel;
    use crate::provider::model_catalog::{CatalogCapabilities, ModelEntry, ModelStatus};
    use dim_agent_types::ModelProtocol;
    [
        ("gemini-4-hydrogen", "Gemini 4 Hydrogen"),
        ("gemini-4-neon", "Gemini 4 Neon"),
        ("gemini-4-carbon", "Gemini 4 Carbon"),
        ("gemini-3.5-flash-lite", "Gemini 3.5 Flash-Lite"),
    ]
    .into_iter()
    .map(|(id, name)| ManagedModel {
        entry: ModelEntry {
            model_id: id.into(),
            display_name: name.into(),
            status: ModelStatus::Active,
            capabilities: CatalogCapabilities {
                context_window: Some(1_048_576),
                max_output_tokens: Some(65_536),
                modalities: vec!["text".into(), "image".into()],
                vision: true,
                structured_output: false,
                ..Default::default()
            },
            model_guide_prompt: None,
            metadata: None,
            normalized_override: false,
        },
        protocol: ModelProtocol::Gemini,
        unavailable_reason: None,
        zdr: false,
    })
    .collect()
}

#[cfg(test)]
mod tests;
