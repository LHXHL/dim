mod oauth;
mod store;

use super::config::{BearerAuth, McpOAuthSettings, McpServerSettings};
use dim_agent_capabilities::file_storage::FileStorage;
use reqwest_mcp::Url;
use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, Mutex},
    time::Instant,
};
#[cfg(feature = "testing")]
pub use store::testing;
use store::{Document, Record, Store};
use tokio::sync::watch;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use uuid::Uuid;

const DEFAULT_CALLBACK_PORT: u16 = 1456;
const ATTEMPT_MS: u64 = 10 * 60 * 1000;
const FRESH_MS: u64 = 30_000;

#[derive(Debug, thiserror::Error)]
pub enum McpAuthError {
    #[error("OAuth is not available for this MCP server or credential store")]
    Unsupported,
    #[error("OAuth discovery for this MCP server failed")]
    DiscoveryFailed,
    #[error("no usable OAuth client for this MCP server; set oauth.clientId")]
    ClientRequired,
    #[error("the sign-in attempt is no longer pending")]
    AttemptClosed,
    #[error("the callback URL does not match the sign-in attempt")]
    CallbackInvalid,
    #[error("the authorization server refused the sign-in ({0})")]
    Failed(&'static str),
    #[error("the authorization server or the credential store is unavailable")]
    Unavailable,
    #[error("MCP OAuth is closed")]
    Closed,
    #[error("MCP OAuth operation cancelled")]
    Cancelled,
}
impl McpAuthError {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::Unsupported => "mcp_auth_unsupported",
            Self::DiscoveryFailed => "mcp_auth_discovery_failed",
            Self::ClientRequired => "mcp_auth_client_required",
            Self::AttemptClosed => "mcp_auth_attempt_closed",
            Self::CallbackInvalid => "mcp_auth_callback_invalid",
            Self::Failed(_) => "mcp_auth_failed",
            Self::Unavailable => "mcp_auth_unavailable",
            Self::Closed => "service_reloading",
            Self::Cancelled => "operation_interrupted",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct CredentialKey {
    server_id: String,
    url: String,
}

impl CredentialKey {
    fn new(id: &str, url: &Url) -> Self {
        let mut canonical = url.to_string();
        if url.path() == "/" && url.query().is_none() {
            canonical.pop();
        }
        Self {
            server_id: id.to_owned(),
            url: canonical,
        }
    }
}

fn remote_url(settings: &McpServerSettings) -> Option<Url> {
    let McpServerSettings::Remote { url, .. } = settings else {
        return None;
    };
    Url::parse(url).ok().filter(|url| {
        url.username().is_empty() && url.password().is_none() && url.fragment().is_none()
    })
}

pub(crate) fn credential_key(
    id: &str,
    settings: &McpServerSettings,
) -> Option<(CredentialKey, Url)> {
    let McpServerSettings::Remote { headers, auth, .. } = settings else {
        return None;
    };
    let url = remote_url(settings)?;
    let static_credentials = matches!(auth, Some(BearerAuth::Bearer { .. }))
        || headers
            .keys()
            .any(|name| name.eq_ignore_ascii_case("authorization"));
    if static_credentials
        || !(url.scheme() == "https" || (url.scheme() == "http" && oauth::loopback(&url)))
    {
        return None;
    }
    Some((CredentialKey::new(id, &url), url))
}

pub(crate) fn stored_key(id: &str, settings: &McpServerSettings) -> Option<CredentialKey> {
    remote_url(settings).map(|url| CredentialKey::new(id, &url))
}

pub(crate) enum Refusal {
    Required,
    Expired,
    Unavailable,
}

pub(crate) enum AuthState {
    Required,
    Authorized { missing_scopes: Vec<String> },
    Expired,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Started {
    pub attempt_id: Uuid,
    pub authorization_url: String,
    pub redirect_uri: String,
    pub resource: String,
    pub issuer: String,
    pub expires_at: u64,
}

#[derive(Default)]
struct Publication {
    signed_in: Option<bool>,
    tokens: Option<store::Tokens>,
    client: Option<store::Client>,
    revocation_endpoint: Option<String>,
}

struct Attempt {
    id: Uuid,
    expires_at: u64,
    exchanging: bool,
    authorization: oauth::Authorization,
}

#[derive(Default)]
struct Attempts {
    current: Option<Attempt>,
    signouts: u64,
}
impl Attempts {
    fn is(&self, id: Uuid) -> bool {
        self.current
            .as_ref()
            .is_some_and(|attempt| attempt.id == id)
    }
    fn get(&mut self, id: Uuid) -> Option<&mut Attempt> {
        self.current.as_mut().filter(|attempt| attempt.id == id)
    }
}

struct KeyState {
    usable: watch::Sender<bool>,
    challenge: Option<String>,
    missing_scopes: Vec<String>,
}
impl Default for KeyState {
    fn default() -> Self {
        Self {
            usable: watch::Sender::new(false),
            challenge: None,
            missing_scopes: Vec::new(),
        }
    }
}

pub struct McpAuth {
    store: Store,
    http: tokio::sync::OnceCell<reqwest_mcp::Client>,
    #[cfg(feature = "testing")]
    fail_http_build: std::sync::atomic::AtomicBool,
    keys: Mutex<HashMap<CredentialKey, KeyState>>,
    attempts: tokio::sync::Mutex<HashMap<CredentialKey, Attempts>>,
    stopping: CancellationToken,
    gate: Mutex<()>,
    queue: tokio::sync::Mutex<()>,
    tasks: TaskTracker,
}

impl McpAuth {
    pub(super) fn new(
        files: Arc<FileStorage>,
        root: usize,
    ) -> Result<Arc<Self>, Box<dyn std::error::Error + Send + Sync>> {
        Ok(Arc::new(Self {
            store: Store::new(files, root),
            http: tokio::sync::OnceCell::new(),
            #[cfg(feature = "testing")]
            fail_http_build: std::sync::atomic::AtomicBool::new(false),
            keys: Mutex::default(),
            attempts: tokio::sync::Mutex::default(),
            stopping: CancellationToken::new(),
            gate: Mutex::new(()),
            queue: tokio::sync::Mutex::new(()),
            tasks: TaskTracker::new(),
        }))
    }

    async fn http(&self) -> Result<&reqwest_mcp::Client, McpAuthError> {
        self.http
            .get_or_try_init(|| async {
                #[cfg(feature = "testing")]
                if self
                    .fail_http_build
                    .swap(false, std::sync::atomic::Ordering::SeqCst)
                {
                    return Err(McpAuthError::Unavailable);
                }
                oauth::http()
            })
            .await
    }

    #[cfg(feature = "testing")]
    pub fn fail_next_oauth_client_build(&self) {
        self.fail_http_build
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(feature = "testing")]
    pub fn oauth_client_initialized(&self) -> bool {
        self.http.initialized()
    }

    pub(super) async fn close(&self) {
        {
            let _gate = self.gate.lock().unwrap();
            self.stopping.cancel();
            self.tasks.close();
        }
        self.tasks.wait().await;
    }

    pub(crate) fn credential(self: &Arc<Self>, key: CredentialKey) -> Credential {
        Credential {
            auth: self.clone(),
            key,
        }
    }

    fn key<T>(&self, key: &CredentialKey, change: impl FnOnce(&mut KeyState) -> T) -> T {
        change(self.keys.lock().unwrap().entry(key.clone()).or_default())
    }

    fn changed(&self, key: &CredentialKey, usable: bool) {
        self.key(key, |state| state.usable.send_replace(usable));
    }

    async fn lock_attempts(
        &self,
        cancel: &CancellationToken,
    ) -> Result<tokio::sync::MutexGuard<'_, HashMap<CredentialKey, Attempts>>, McpAuthError> {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(McpAuthError::Cancelled),
            attempts = self.attempts.lock() => Ok(attempts),
        }
    }

    async fn lock_queue(
        &self,
        cancel: &CancellationToken,
    ) -> Result<tokio::sync::MutexGuard<'_, ()>, McpAuthError> {
        tokio::select! {
            biased;
            _ = self.stopping.cancelled() => Err(McpAuthError::Closed),
            _ = cancel.cancelled() => Err(McpAuthError::Cancelled),
            queue = self.queue.lock() => Ok(queue),
        }
    }

    async fn owned<T, Fut>(
        self: &Arc<Self>,
        cancel: &CancellationToken,
        work: impl FnOnce(Arc<Self>) -> Fut,
    ) -> Result<T, McpAuthError>
    where
        T: Send + 'static,
        Fut: Future<Output = Result<T, McpAuthError>> + Send + 'static,
    {
        let task = {
            let _gate = self.gate.lock().unwrap();
            if self.stopping.is_cancelled() {
                return Err(McpAuthError::Closed);
            }
            self.tasks.spawn(work(self.clone()))
        };
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(McpAuthError::Cancelled),
            result = task => result.map_err(|_| McpAuthError::Unavailable)?,
        }
    }

    pub(crate) async fn states(&self, cancel: &CancellationToken) -> States {
        States {
            document: self.store.read(cancel).await.ok(),
            keys: self
                .keys
                .lock()
                .unwrap()
                .iter()
                .map(|(key, state)| {
                    (
                        key.clone(),
                        (state.challenge.is_some(), state.missing_scopes.clone()),
                    )
                })
                .collect(),
        }
    }

    pub(crate) async fn start(
        self: &Arc<Self>,
        key: &CredentialKey,
        server: &Url,
        settings: Option<&McpOAuthSettings>,
        client_secret: Option<String>,
        cancel: &CancellationToken,
    ) -> Result<Started, McpAuthError> {
        let started = Instant::now();
        let result = async {
            if self.stopping.is_cancelled() {
                return Err(McpAuthError::Closed);
            }
            let signouts = self
                .lock_attempts(cancel)
                .await?
                .get(key)
                .map_or(0, |slot| slot.signouts);
            let previous = self.store.read(cancel).await?.get(key).cloned();
            let (challenge, missing_scopes) = self.key(key, |state| {
                (state.challenge.clone(), state.missing_scopes.clone())
            });
            let port = settings
                .and_then(|settings| settings.callback_port)
                .unwrap_or(DEFAULT_CALLBACK_PORT);
            let redirect_uri = format!("http://localhost:{port}/callback");
            let request = oauth::Request {
                server,
                challenge: challenge.as_deref(),
                settings,
                redirect_uri: &redirect_uri,
                client_secret,
                previous: previous.as_ref(),
                missing_scopes: &missing_scopes,
            };
            let authorization = tokio::select! {
                biased;
                _ = self.stopping.cancelled() => return Err(McpAuthError::Closed),
                _ = cancel.cancelled() => return Err(McpAuthError::Cancelled),
                result = async { oauth::authorize(self.http().await?, request).await } => result?,
            };
            let id = Uuid::new_v4();
            let expires_at = oauth::now() + ATTEMPT_MS;
            let reply = Started {
                attempt_id: id,
                authorization_url: authorization.url.clone(),
                redirect_uri,
                resource: authorization.binding.resource.clone(),
                issuer: authorization.binding.issuer.clone(),
                expires_at,
            };
            let mut attempts = self.lock_attempts(cancel).await?;
            let slot = attempts.entry(key.clone()).or_default();
            if slot.signouts != signouts {
                return Err(McpAuthError::AttemptClosed);
            }
            slot.current = Some(Attempt {
                id,
                expires_at,
                exchanging: false,
                authorization,
            });
            Ok(reply)
        }
        .await;
        trace(
            key,
            result.as_ref().ok().map(|r| r.issuer.as_str()),
            "start",
            outcome(&result),
            started,
        );
        result
    }

    pub(crate) async fn cancel_attempt(
        &self,
        attempt_id: Uuid,
        cancel: &CancellationToken,
    ) -> Result<(), McpAuthError> {
        let mut attempts = self.lock_attempts(cancel).await?;
        let slot = attempts
            .values_mut()
            .find(|slot| slot.is(attempt_id))
            .ok_or(McpAuthError::AttemptClosed)?;
        slot.current = None;
        Ok(())
    }

    pub(crate) async fn complete(
        self: &Arc<Self>,
        attempt_id: Uuid,
        callback: &str,
        cancel: &CancellationToken,
    ) -> Result<(), McpAuthError> {
        let started = Instant::now();
        let (key, issuer, code) = {
            let mut attempts = self.lock_attempts(cancel).await?;
            let (key, slot) = attempts
                .iter_mut()
                .find(|(_, slot)| slot.is(attempt_id))
                .ok_or(McpAuthError::AttemptClosed)?;
            let attempt = slot.current.as_mut().unwrap();
            if attempt.exchanging {
                return Err(McpAuthError::AttemptClosed);
            }
            if oauth::now() >= attempt.expires_at {
                slot.current = None;
                return Err(McpAuthError::AttemptClosed);
            }
            let authorization = &attempt.authorization;
            let issuer = authorization.binding.issuer.clone();
            match oauth::callback(
                callback,
                &authorization.client.redirect_uri,
                &authorization.state,
                &authorization.binding.issuer,
                authorization.iss_required,
            )? {
                oauth::Callback::Refused(code) => {
                    slot.current = None;
                    return Err(McpAuthError::Failed(code));
                }
                oauth::Callback::Code(code) => {
                    attempt.exchanging = true;
                    (key.clone(), issuer, code)
                }
            }
        };
        let exchange_key = key.clone();
        let result = self
            .owned(cancel, move |auth| async move {
                auth.exchange(exchange_key, attempt_id, code).await
            })
            .await;
        trace(&key, Some(&issuer), "complete", outcome(&result), started);
        result
    }

    async fn exchange(
        self: Arc<Self>,
        key: CredentialKey,
        attempt_id: Uuid,
        code: String,
    ) -> Result<(), McpAuthError> {
        let _queue = self.lock_queue(&CancellationToken::new()).await?;
        let mut document = self.store.read(&CancellationToken::new()).await?;
        let target = key.clone();
        let gathered = self
            .attempts
            .lock()
            .await
            .get_mut(&target)
            .and_then(|slot| slot.get(attempt_id))
            .map(|attempt| {
                let a = &attempt.authorization;
                (a.verifier.clone(), a.client.clone(), a.binding.clone())
            });
        let Some((verifier, client, binding)) = gathered else {
            return Err(McpAuthError::AttemptClosed);
        };
        let response = match self.http().await {
            Ok(http) => {
                oauth::token(
                    http,
                    &binding.token_endpoint,
                    &client,
                    &binding.resource,
                    oauth::Grant::Code {
                        code: &code,
                        verifier: &verifier,
                    },
                    &binding.requested_scopes,
                )
                .await
            }
            Err(_) => Err(oauth::TokenError::Unavailable),
        };
        let mut attempts = self.attempts.lock().await;
        let Some(slot) = attempts.get_mut(&target).filter(|slot| slot.is(attempt_id)) else {
            drop(attempts);
            if let (Ok(tokens), Some(endpoint)) = (&response, &binding.revocation_endpoint) {
                self.revoke(endpoint, &target.url, &client, tokens).await;
            }
            return Err(McpAuthError::AttemptClosed);
        };
        let publication;
        let write;
        let result = match response {
            Ok(tokens) => {
                document.put(Record::new(
                    &target,
                    binding.clone(),
                    client.clone(),
                    tokens.clone(),
                ));
                #[cfg(feature = "testing")]
                self.store.testing_pause().await;
                write = true;
                publication = Publication {
                    signed_in: Some(true),
                    tokens: Some(tokens),
                    client: Some(client),
                    revocation_endpoint: binding.revocation_endpoint.clone(),
                };
                Ok(())
            }
            Err(oauth::TokenError::Unavailable) => {
                if let Some(attempt) = &mut slot.current {
                    attempt.exchanging = false;
                }
                return Err(McpAuthError::Unavailable);
            }
            Err(oauth::TokenError::InvalidClient) => {
                let mut changed = false;
                if let Some(record) = document.get_mut(&target)
                    && record
                        .client
                        .as_ref()
                        .is_some_and(|stored| stored.client_id == client.client_id)
                {
                    record.client = None;
                    record.tokens = None;
                    changed = true;
                }
                write = changed;
                publication = Publication {
                    signed_in: changed.then_some(false),
                    ..Publication::default()
                };
                Err(McpAuthError::Failed("invalid_client"))
            }
            Err(oauth::TokenError::Rejected) => {
                write = false;
                publication = Publication::default();
                Err(McpAuthError::Failed("invalid_grant"))
            }
            Err(oauth::TokenError::Failed(code)) => {
                write = false;
                publication = Publication::default();
                Err(McpAuthError::Failed(code))
            }
        };
        slot.current = None;
        if write {
            if let Err(error) = self.store.save(document).await {
                drop(attempts);
                if let (Some(tokens), Some(client), Some(endpoint)) = (
                    publication.tokens.as_ref(),
                    publication.client.as_ref(),
                    publication.revocation_endpoint.as_deref(),
                ) {
                    self.revoke(endpoint, &key.url, client, tokens).await;
                }
                return Err(closed(error));
            }
            if let Some(signed_in) = publication.signed_in {
                if signed_in {
                    self.key(&key, |state| {
                        state.challenge = None;
                        state.missing_scopes.clear();
                    });
                }
                self.changed(&key, signed_in);
            }
        }
        drop(attempts);
        result
    }

    async fn revoke(
        &self,
        endpoint: &str,
        resource: &str,
        client: &store::Client,
        tokens: &store::Tokens,
    ) -> bool {
        let Some(endpoint) = oauth::stored_endpoint(endpoint, resource) else {
            return false;
        };
        let Ok(http) = self.http().await else {
            return false;
        };
        let mut revoked = true;
        if let Some(refresh) = &tokens.refresh_token {
            revoked &= oauth::revoke(http, &endpoint, client, refresh, "refresh_token").await;
        }
        revoked &= oauth::revoke(
            http,
            &endpoint,
            client,
            &tokens.access_token,
            "access_token",
        )
        .await;
        revoked
    }

    pub(crate) async fn logout(
        self: &Arc<Self>,
        key: &CredentialKey,
        cancel: &CancellationToken,
    ) -> Result<bool, McpAuthError> {
        let started = Instant::now();
        let target = key.clone();
        let result = async {
            if let Some(slot) = self.lock_attempts(cancel).await?.get_mut(key) {
                slot.current = None;
            }
            let target_key = target.clone();
            self.owned(cancel, move |auth| async move {
                let _queue = auth
                    .lock_queue(&CancellationToken::new())
                    .await
                    .map_err(closed)?;
                let removed = auth
                    .store
                    .work::<Option<Record>, McpAuthError, _>(move |mut document| {
                        let target = target.clone();
                        Box::pin(async move {
                            let record = document.remove(&target);
                            let written = record.is_some();
                            Ok((document, written, Ok(record)))
                        })
                    })
                    .await
                    .map_err(closed)?;
                let record = removed.map_err(closed)?;
                let mut revoked = false;
                if let Some(record) = &record {
                    if let (Some(endpoint), Some(client), Some(tokens)) = (
                        record.revocation_endpoint.as_deref(),
                        record.client.as_ref(),
                        record.tokens.as_ref(),
                    ) {
                        revoked = auth.revoke(endpoint, &target_key.url, client, tokens).await;
                    }
                    let mut attempts = auth.attempts.lock().await;
                    let slot = attempts.entry(target_key.clone()).or_default();
                    slot.current = None;
                    slot.signouts += 1;
                    auth.key(&target_key, |state| {
                        state.challenge = None;
                        state.missing_scopes.clear();
                    });
                    auth.changed(&target_key, false);
                }
                Ok((revoked, record.map(|record| record.issuer)))
            })
            .await
        }
        .await;
        let issuer = result.as_ref().ok().and_then(|(_, issuer)| issuer.clone());
        trace(key, issuer.as_deref(), "logout", outcome(&result), started);
        result.map(|(revoked, _)| revoked)
    }

    async fn refresh(self: Arc<Self>, key: CredentialKey, stale: Stale) -> Result<String, Refusal> {
        let started = Instant::now();
        let _queue = self
            .lock_queue(&CancellationToken::new())
            .await
            .map_err(|_| Refusal::Unavailable)?;
        let mut document = self
            .store
            .read(&CancellationToken::new())
            .await
            .map_err(|_| Refusal::Unavailable)?;
        let target = key.clone();
        let Some(record) = document.get(&target) else {
            return Err(Refusal::Required);
        };
        let Some(tokens) = record.tokens.as_ref() else {
            return Err(Refusal::Expired);
        };
        let issuer = record.issuer.clone();
        let access = tokens.access_token.clone();
        let expires_at = tokens.expires_at;
        let refresh_token = tokens.refresh_token.clone();
        let client = record.client.clone();
        let endpoint = record.token_endpoint.clone();
        let resource = record.resource.clone();
        let scopes = tokens.scopes.clone();
        let is_fresh = fresh(tokens);
        match &stale {
            Stale::Expiring if is_fresh => {
                trace(&key, Some(&issuer), "refresh", "ok", started);
                return Ok(access);
            }
            Stale::Rejected(sent) if *sent != access => {
                trace(&key, Some(&issuer), "refresh", "ok", started);
                return Ok(access);
            }
            _ => {}
        }
        let still_valid = expires_at.is_none_or(|at| at > oauth::now());
        let access_before = access.clone();
        let current = access;
        let (Some(refresh_token), Some(client)) = (refresh_token, client) else {
            if matches!(stale, Stale::Expiring) && still_valid {
                return Ok(current);
            }
            let record = document.get_mut(&target).expect("a read record");
            record.tokens = None;
            self.save(&document).await?;
            self.changed(&key, false);
            trace(&key, Some(&issuer), "refresh", "expired", started);
            return Err(Refusal::Expired);
        };
        if self.stopping.is_cancelled() {
            return Err(Refusal::Unavailable);
        }
        let response = match self.http().await {
            Ok(http) => {
                oauth::token(
                    http,
                    &endpoint,
                    &client,
                    &resource,
                    oauth::Grant::Refresh(&refresh_token),
                    &scopes,
                )
                .await
            }
            Err(_) => Err(oauth::TokenError::Unavailable),
        };
        let record = document.get_mut(&target).expect("a read record");
        let (value, write) = match response {
            Ok(mut tokens) => {
                tokens.refresh_token.get_or_insert(refresh_token);
                let access = tokens.access_token.clone();
                record.tokens = Some(tokens);
                (Ok(access), true)
            }
            Err(error @ (oauth::TokenError::Rejected | oauth::TokenError::InvalidClient)) => {
                record.tokens = None;
                if matches!(error, oauth::TokenError::InvalidClient) {
                    record.client = None;
                }
                (Err(Refusal::Expired), true)
            }
            Err(oauth::TokenError::Unavailable | oauth::TokenError::Failed(_)) => match stale {
                Stale::Expiring if still_valid => (Ok(current), false),
                _ => (Err(Refusal::Unavailable), false),
            },
        };
        if write {
            let written = self
                .save_if_current(&key, &access_before, &document)
                .await?;
            if !written {
                return Err(Refusal::Expired);
            }
            self.changed(&key, value.is_ok());
        }
        trace(
            &key,
            Some(&issuer),
            "refresh",
            match &value {
                Ok(_) => "ok",
                Err(refusal) => refusal.code(),
            },
            started,
        );
        value
    }

    async fn save_if_current(
        &self,
        key: &CredentialKey,
        access: &str,
        document: &store::Document,
    ) -> Result<bool, Refusal> {
        let key = key.clone();
        let access = access.to_owned();
        let next = document.clone();
        let written = self
            .store
            .work::<bool, Refusal, _>(move |current| {
                let next = next.clone();
                Box::pin(async move {
                    let same = current
                        .get(&key)
                        .and_then(|record| record.tokens.as_ref())
                        .is_some_and(|tokens| tokens.access_token == access);
                    if same {
                        Ok((next, true, Ok(true)))
                    } else {
                        Ok((current, false, Ok(false)))
                    }
                })
            })
            .await
            .map_err(|_| Refusal::Unavailable)??;
        Ok(written)
    }

    async fn save(&self, document: &store::Document) -> Result<(), Refusal> {
        self.store
            .save(document.clone())
            .await
            .map_err(|_| Refusal::Unavailable)
    }

    async fn expire(self: Arc<Self>, key: CredentialKey, sent: String) -> Result<(), Refusal> {
        let _queue = self
            .lock_queue(&CancellationToken::new())
            .await
            .map_err(|_| Refusal::Unavailable)?;
        let target = key.clone();
        let publish = Arc::new(std::sync::Mutex::new(None));
        let publish_slot = publish.clone();
        let result = self
            .store
            .work::<(), Refusal, _>(move |mut document| {
                let target = target.clone();
                let publish_slot = publish_slot.clone();
                Box::pin(async move {
                    if let Some(record) = document.get_mut(&target)
                        && record
                            .tokens
                            .as_ref()
                            .is_some_and(|tokens| tokens.access_token == sent)
                    {
                        record.tokens = None;
                        *publish_slot.lock().unwrap() = Some(false);
                        return Ok((document, true, Ok(())));
                    }
                    Ok((document, false, Ok(())))
                })
            })
            .await
            .map_err(|_| Refusal::Unavailable)?;
        if let Some(signed_in) = publish.lock().unwrap().take() {
            self.changed(&key, signed_in);
        }
        result
    }
}

#[derive(Clone)]
enum Stale {
    Expiring,
    Rejected(String),
}

fn fresh(tokens: &store::Tokens) -> bool {
    tokens
        .expires_at
        .is_none_or(|at| at > oauth::now() + FRESH_MS)
}

fn closed(error: McpAuthError) -> McpAuthError {
    match error {
        McpAuthError::Cancelled => McpAuthError::Closed,
        other => other,
    }
}

fn outcome<T>(result: &Result<T, McpAuthError>) -> &'static str {
    result.as_ref().map_or_else(McpAuthError::code, |_| "ok")
}

fn trace(
    key: &CredentialKey,
    issuer: Option<&str>,
    operation: &'static str,
    outcome: &'static str,
    started: Instant,
) {
    let issuer_host = issuer
        .and_then(|issuer| Url::parse(issuer).ok())
        .and_then(|url| url.host_str().map(str::to_owned));
    tracing::info!(
        target: "mcp.auth",
        server = %key.server_id,
        issuer_host = issuer_host.as_deref().unwrap_or("-"),
        operation,
        outcome,
        duration_ms = started.elapsed().as_millis() as u64,
    );
}

impl Refusal {
    fn code(&self) -> &'static str {
        match self {
            Self::Required => "auth_required",
            Self::Expired => "auth_expired",
            Self::Unavailable => "mcp_auth_unavailable",
        }
    }
}

pub(crate) struct States {
    document: Option<Document>,
    keys: HashMap<CredentialKey, (bool, Vec<String>)>,
}
impl States {
    pub(crate) fn get(&self, key: &CredentialKey) -> Option<AuthState> {
        let (challenged, missing) = self
            .keys
            .get(key)
            .map_or((false, &[][..]), |(challenged, missing)| {
                (*challenged, missing.as_slice())
            });
        match self
            .document
            .as_ref()
            .and_then(|document| document.get(key))
        {
            Some(Record {
                tokens: Some(tokens),
                ..
            }) => Some(AuthState::Authorized {
                missing_scopes: missing
                    .iter()
                    .filter(|scope| !tokens.scopes.contains(scope))
                    .cloned()
                    .collect(),
            }),
            Some(_) => Some(AuthState::Expired),
            None => challenged.then_some(AuthState::Required),
        }
    }
}

#[derive(Clone)]
pub(crate) struct Credential {
    auth: Arc<McpAuth>,
    key: CredentialKey,
}
impl Credential {
    pub(crate) fn subscribe(&self) -> watch::Receiver<bool> {
        self.auth.key(&self.key, |state| state.usable.subscribe())
    }

    async fn bearer(&self) -> Result<Option<String>, Refusal> {
        let document = match self.auth.store.read(&self.auth.stopping).await {
            Ok(document) => document,
            Err(McpAuthError::Unsupported) => return Ok(None),
            Err(_) => return Err(Refusal::Unavailable),
        };
        match document.get(&self.key) {
            None => Ok(None),
            Some(Record { tokens: None, .. }) => Err(Refusal::Expired),
            Some(Record {
                tokens: Some(tokens),
                ..
            }) if fresh(tokens) => Ok(Some(tokens.access_token.clone())),
            Some(_) => self.refresh(Stale::Expiring).await.map(Some),
        }
    }

    async fn refresh(&self, stale: Stale) -> Result<String, Refusal> {
        let key = self.key.clone();
        self.auth
            .owned(&CancellationToken::new(), move |auth| async move {
                Ok(auth.refresh(key, stale).await)
            })
            .await
            .map_err(|_| Refusal::Unavailable)?
    }

    fn challenge(&self, challenge: Option<String>) {
        if let Some(challenge) = challenge {
            self.auth
                .key(&self.key, |state| state.challenge = Some(challenge));
        }
    }

    pub(crate) async fn send<T, E, Fut>(
        &self,
        call: impl Fn(Option<String>) -> Fut,
        unauthorized: impl Fn(&Result<T, E>) -> Option<Option<String>>,
    ) -> Result<Result<T, E>, Refusal>
    where
        Fut: Future<Output = Result<T, E>>,
    {
        let sent = match self.bearer().await {
            Err(Refusal::Unavailable) => None,
            bearer => bearer?,
        };
        let result = call(sent.clone()).await;
        let Some(challenge) = unauthorized(&result) else {
            return Ok(result);
        };
        self.challenge(challenge);
        let retry = match sent {
            Some(sent) => self.refresh(Stale::Rejected(sent)).await?,
            None => self.bearer().await?.ok_or(Refusal::Required)?,
        };
        let result = call(Some(retry.clone())).await;
        let Some(challenge) = unauthorized(&result) else {
            return Ok(result);
        };
        self.challenge(challenge);
        let key = self.key.clone();
        self.auth
            .owned(&CancellationToken::new(), move |auth| async move {
                Ok(auth.expire(key, retry).await)
            })
            .await
            .map_err(|_| Refusal::Unavailable)??;
        Err(Refusal::Expired)
    }

    pub(crate) fn insufficient_scope(&self, header: &str, server: &Url) -> Option<Vec<String>> {
        let params = rmcp::transport::auth::WWWAuthenticateParams::parse(header, server);
        if !params.is_insufficient_scope() {
            return None;
        }
        let scopes: Vec<String> = params
            .scope
            .as_deref()
            .unwrap_or_default()
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        self.auth.key(&self.key, |state| {
            state.challenge = Some(header.to_owned());
            for scope in &scopes {
                if !state.missing_scopes.contains(scope) {
                    state.missing_scopes.push(scope.clone());
                }
            }
        });
        Some(scopes)
    }
}
