use super::{HostClient, Registration, account_owner};
use crate::provider::managed_provider::dim_oauth::{
    PROVIDER_ID, Tokens,
    store::{Grant, GrantRef, Store},
};
use crate::provider::managed_provider::{
    AccountSnapshot, CredentialLease, ExecutionAuthorization, ManagedError,
};
use reqwest::{Client, Response, StatusCode};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fmt};
use url::{Host, Url};

const RESPONSE_LIMIT: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
enum PolicyName {
    #[serde(rename = "ios_store_v1")]
    Store,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ClientPolicy {
    name: PolicyName,
    issuer: String,
    subject: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Request {
    account_id: String,
    client_policy: ClientPolicy,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Eligible {
    owner: String,
    provider_id: &'static str,
    client_policy: ClientPolicy,
    allowed_models: Vec<String>,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum Error {
    InvalidRequest,
    AccountChanged,
    OfficialProviderRequired,
    NotEligible,
    Unavailable,
    InvalidResponse,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidRequest => "Invalid iOS eligibility request.",
            Self::AccountChanged => "The iOS and host accounts must match the current sign-in.",
            Self::OfficialProviderRequired => "The official Dim OAuth provider is required.",
            Self::NotEligible => "This account is not eligible for the requested iOS policy.",
            Self::Unavailable => "The iOS eligibility service is unavailable.",
            Self::InvalidResponse => "The iOS eligibility response did not confirm the policy.",
        })
    }
}

impl std::error::Error for Error {}

impl Error {
    fn execution_error(self) -> ManagedError {
        match self {
            Self::InvalidRequest => ManagedError::InvalidInput,
            Self::AccountChanged => ManagedError::AccountChanged,
            Self::OfficialProviderRequired => ManagedError::ConfigError,
            Self::NotEligible => ManagedError::ExecutionDenied,
            Self::Unavailable => ManagedError::Transient,
            Self::InvalidResponse => ManagedError::InvalidResponse,
        }
    }
}

impl From<ManagedError> for Error {
    fn from(error: ManagedError) -> Self {
        match error {
            ManagedError::AccountChanged
            | ManagedError::TokenMissing
            | ManagedError::AccountRecoveryRequired => Self::AccountChanged,
            ManagedError::ConfigError => Self::OfficialProviderRequired,
            _ => Self::Unavailable,
        }
    }
}

#[derive(Deserialize)]
struct Envelope {
    success: bool,
    data: EligibilityData,
}

#[derive(Deserialize)]
struct EligibilityData {
    eligible: bool,
    reason: EligibilityReason,
    issuer: String,
    subject: String,
    allowed_models: Vec<String>,
    client_policy: Option<PolicyName>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum EligibilityReason {
    Clear(()),
    Denied(String),
}

fn same_owner(snapshot: &AccountSnapshot, owner: &str, policy: &ClientPolicy) -> bool {
    owner == account_owner(snapshot)
        && snapshot.account.as_ref().is_some_and(|account| {
            account.issuer == policy.issuer && account.subject == policy.subject
        })
}

fn trusted_issuer(value: &str) -> Result<Url, Error> {
    let issuer = Url::parse(value).map_err(|_| Error::InvalidRequest)?;
    let loopback = match issuer.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    };
    if issuer.host().is_none()
        || !issuer.username().is_empty()
        || issuer.password().is_some()
        || issuer.query().is_some()
        || issuer.fragment().is_some()
        || !(issuer.scheme() == "https" || issuer.scheme() == "http" && loopback)
    {
        return Err(Error::InvalidRequest);
    }
    Ok(issuer)
}

async fn read_eligibility(mut response: Response) -> Result<Envelope, Error> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Error::Unavailable)? {
        if chunk.len() > RESPONSE_LIMIT - bytes.len() {
            return Err(Error::InvalidResponse);
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| Error::InvalidResponse)
}

pub(super) fn eligibility_issuer(issuer: &str, host: Option<&HostClient>) -> Result<Url, Error> {
    let issuer = trusted_issuer(issuer)?;
    if !host.is_some_and(|host| {
        !host.client_id.trim().is_empty()
            && host.scopes.iter().any(|scope| scope == "remote:daemon")
    }) {
        return Err(Error::OfficialProviderRequired);
    }
    Ok(issuer)
}

pub(super) async fn check(
    store: &Store,
    client: &Client,
    profiles: &BTreeMap<String, Registration>,
    owner: Option<&str>,
    request: &Request,
) -> Result<Eligible, Error> {
    let owner = owner
        .filter(|s| !s.is_empty())
        .ok_or(Error::InvalidRequest)?;
    let policy = &request.client_policy;
    if policy.subject.trim().is_empty() || request.account_id != policy.subject {
        return Err(Error::InvalidRequest);
    }
    let host = profiles
        .get(&policy.issuer)
        .and_then(|profile| profile.host.as_ref());
    let check = EligibilityCheck::new(eligibility_issuer(&policy.issuer, host)?, owner, policy)?;
    let validate = |snapshot: &AccountSnapshot, tokens: &Tokens| check.validate(snapshot, tokens);
    let mut grant = store.resolve_checked(None, validate).await?;
    let mut response = check.get(client, &grant).await?;
    if response.status() == StatusCode::UNAUTHORIZED {
        grant = store
            .resolve_checked(Some(&grant.reference()), validate)
            .await?;
        response = check.get(client, &grant).await?;
    }
    let allowed_models = check.models(response).await?;
    let current = store
        .current_status()
        .await
        .ok_or(Error::AccountChanged)??;
    if !same_owner(&current, owner, policy) {
        return Err(Error::AccountChanged);
    }
    Ok(Eligible {
        owner: owner.into(),
        provider_id: PROVIDER_ID,
        client_policy: policy.clone(),
        allowed_models,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExecutionClaims {
    owner: String,
    client_policy: ClientPolicy,
}

pub(crate) async fn authorize_store_execution(
    store: &Store,
    client: &Client,
    lease: &CredentialLease,
    model: &str,
    authorization: &ExecutionAuthorization,
) -> Result<(), ManagedError> {
    if authorization.provider_id != PROVIDER_ID {
        return Err(ManagedError::ExecutionDenied);
    }
    let claims =
        ExecutionClaims::deserialize(serde_json::Value::Object(authorization.claims.clone()))
            .map_err(|_| ManagedError::ExecutionDenied)?;
    let policy = claims.client_policy;
    let issuer = trusted_issuer(&policy.issuer).map_err(Error::execution_error)?;
    let check =
        EligibilityCheck::new(issuer, &claims.owner, &policy).map_err(Error::execution_error)?;
    let reference = GrantRef::parse(lease.id()).ok_or(ManagedError::LeaseNotFound)?;
    let grant = store
        .current(None)
        .await?
        .ok_or(ManagedError::AccountChanged)?;
    if grant.reference() != reference
        || grant.tokens.str("access") != lease.bearer
        || grant.tokens.str("relayBaseUrl") != lease.base_url
    {
        return Err(ManagedError::AccountChanged);
    }
    check.validate(&grant.account, &grant.tokens)?;
    let response = check
        .get(client, &grant)
        .await
        .map_err(Error::execution_error)?;
    let models = check
        .models(response)
        .await
        .map_err(Error::execution_error)?;
    if !store
        .current(None)
        .await?
        .is_some_and(|current| current.reference() == reference)
    {
        return Err(ManagedError::AccountChanged);
    }
    if !models.iter().any(|allowed| allowed == model) {
        return Err(ManagedError::ExecutionDenied);
    }
    Ok(())
}

struct EligibilityCheck<'a> {
    endpoint: Url,
    owner: &'a str,
    policy: &'a ClientPolicy,
}

impl<'a> EligibilityCheck<'a> {
    fn new(issuer: Url, owner: &'a str, policy: &'a ClientPolicy) -> Result<Self, Error> {
        if owner.is_empty() || policy.subject.trim().is_empty() {
            return Err(Error::InvalidRequest);
        }
        let mut endpoint = issuer
            .join("/api/me/apple-iap/eligibility")
            .map_err(|_| Error::InvalidRequest)?;
        endpoint
            .query_pairs_mut()
            .append_pair("client_policy", "ios_store_v1");
        Ok(Self {
            endpoint,
            owner,
            policy,
        })
    }

    fn validate(&self, snapshot: &AccountSnapshot, tokens: &Tokens) -> Result<(), ManagedError> {
        if !same_owner(snapshot, self.owner, self.policy) || tokens.0.contains_key("clientSecret") {
            return Err(ManagedError::AccountChanged);
        }
        let origin = self.endpoint.origin();
        if tokens.str("issuer") != self.policy.issuer
            || ["relayBaseUrl", "tokenEndpoint"].iter().any(|key| {
                Url::parse(tokens.str(key)).map_or(true, |url| {
                    url.origin() != origin
                        || !url.username().is_empty()
                        || url.password().is_some()
                        || url.fragment().is_some()
                })
            })
        {
            return Err(ManagedError::ConfigError);
        }
        Ok(())
    }

    async fn get(&self, client: &Client, grant: &Grant) -> Result<Response, Error> {
        client
            .get(self.endpoint.clone())
            .bearer_auth(grant.tokens.str("access"))
            .send()
            .await
            .map_err(|_| Error::Unavailable)
    }

    async fn models(&self, response: Response) -> Result<Vec<String>, Error> {
        if !response.status().is_success() {
            return Err(Error::Unavailable);
        }
        let Envelope { success, data } = read_eligibility(response).await?;
        if !success
            || data.issuer != self.policy.issuer
            || data.subject != self.policy.subject
            || data.client_policy != Some(self.policy.name)
        {
            return Err(Error::InvalidResponse);
        }
        if !data.eligible {
            if let EligibilityReason::Denied(reason) = data.reason
                && !reason.trim().is_empty()
            {
                return Err(Error::NotEligible);
            }
            return Err(Error::InvalidResponse);
        }
        if !matches!(data.reason, EligibilityReason::Clear(()))
            || data.allowed_models.is_empty()
            || data
                .allowed_models
                .iter()
                .any(|model| model.is_empty() || model.trim() != model)
        {
            return Err(Error::InvalidResponse);
        }
        Ok(data.allowed_models)
    }
}
