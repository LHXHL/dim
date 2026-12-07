//! `mcp-oauth.json` under the home root: Mcp's own credential store. One
//! writer (Mcp), atomic 0600 replace through FileStorage, versioned.
use super::{CredentialKey, McpAuthError};
use dim_agent_capabilities::file_storage::{
    FileError, FileStorage, ReadRequest, RootRef, UpdateRequest,
};
use rutis::host::{BoxFuture, CtxHost};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

const FILE: &str = "mcp-oauth.json";
const VERSION: u64 = 1;

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Document {
    pub credentials: Vec<Record>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}
impl Document {
    pub fn get(&self, key: &CredentialKey) -> Option<&Record> {
        self.credentials.iter().find(|record| record.is(key))
    }
    pub fn get_mut(&mut self, key: &CredentialKey) -> Option<&mut Record> {
        self.credentials.iter_mut().find(|record| record.is(key))
    }
    pub fn put(&mut self, record: Record) {
        self.remove(&record.key());
        self.credentials.push(record);
    }
    pub fn remove(&mut self, key: &CredentialKey) -> Option<Record> {
        let index = self.credentials.iter().position(|record| record.is(key))?;
        Some(self.credentials.remove(index))
    }
}

/// One credential key's record. A record without `tokens` is expired: the
/// user must sign in again. Secrets never leave this module except as
/// request material; nothing here implements `Debug`.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Record {
    pub server_id: String,
    pub url: String,
    /// The `resource` sent on the authorization request, repeated on every
    /// token request.
    pub resource: String,
    pub issuer: String,
    pub token_endpoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revocation_endpoint: Option<String>,
    /// Cleared when the authorization server answers `invalid_client`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<Client>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<Tokens>,
    pub requested_scopes: Vec<String>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}
impl Record {
    pub fn new(key: &CredentialKey, binding: Binding, client: Client, tokens: Tokens) -> Self {
        Self {
            server_id: key.server_id.clone(),
            url: key.url.clone(),
            resource: binding.resource,
            issuer: binding.issuer,
            token_endpoint: binding.token_endpoint,
            revocation_endpoint: binding.revocation_endpoint,
            client: Some(client),
            tokens: Some(tokens),
            requested_scopes: binding.requested_scopes,
            extra: Map::new(),
        }
    }
    fn is(&self, key: &CredentialKey) -> bool {
        self.server_id == key.server_id && self.url == key.url
    }
    fn key(&self) -> CredentialKey {
        CredentialKey {
            server_id: self.server_id.clone(),
            url: self.url.clone(),
        }
    }
}

/// What an authorization binds a record to, besides its client and tokens.
#[derive(Clone)]
pub(super) struct Binding {
    pub resource: String,
    pub issuer: String,
    pub token_endpoint: String,
    pub revocation_endpoint: Option<String>,
    pub requested_scopes: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Client {
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    pub registration: Registration,
    pub redirect_uri: String,
    pub auth_method: AuthMethod,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Registration {
    Preregistered,
    Dynamic,
}

/// Client authentication at the token and revocation endpoints.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum AuthMethod {
    None,
    ClientSecretBasic,
    ClientSecretPost,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Tokens {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// Unix ms, computed from `expires_in` on receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    pub scopes: Vec<String>,
}

pub(super) struct Store {
    files: Arc<FileStorage>,
    root: usize,
}

impl Store {
    pub fn new(files: Arc<FileStorage>, root: usize) -> Self {
        Self { files, root }
    }

    async fn path(&self) -> Result<String, McpAuthError> {
        Ok(std::path::PathBuf::from(
            self.files
                .root_path(RootRef { root: self.root })
                .await
                .map_err(|_| McpAuthError::Unavailable)?
                .path,
        )
        .join(FILE)
        .to_string_lossy()
        .into_owned())
    }

    /// A lock-free read: writes are atomic replaces.
    pub async fn read(&self, _cancel: &CancellationToken) -> Result<Document, McpAuthError> {
        let path = self.path().await?;
        decode(
            self.files
                .read(ReadRequest {
                    path,
                    offset: None,
                    length: None,
                })
                .await,
        )
    }

    /// Feature `testing` only: holds the next write open at `home`.
    #[cfg(feature = "testing")]
    pub(super) async fn testing_pause(&self) {
        let path = self.path().await.expect("a mounted store");
        testing::pause(
            std::path::Path::new(&path)
                .parent()
                .expect("a file path has a parent"),
        )
        .await;
    }

    /// Writes a document this process already decided. The caller serializes
    /// its reads and decisions, so the callback only persists the result.
    pub(super) async fn save(&self, document: Document) -> Result<(), McpAuthError> {
        self.work::<(), McpAuthError, _>(move |_| {
            Box::pin(async move { Ok((document, true, Ok(()))) })
        })
        .await??;
        Ok(())
    }

    /// Runs `work` on the document under the file's key, so a read-modify-write
    /// that includes a token request is serialized with every other writer.
    /// `work` returns whether to write its document and the value the caller
    /// receives.
    pub(super) async fn work<T, E, F>(&self, work: F) -> Result<Result<T, E>, McpAuthError>
    where
        T: Send + 'static,
        E: Send + 'static,
        F: FnOnce(
                Document,
            )
                -> BoxFuture<'static, Result<(Document, bool, Result<T, E>), McpAuthError>>
            + Send
            + 'static,
    {
        let path = self.path().await?;
        let work = Arc::new(std::sync::Mutex::new(Some(work)));
        let slot = Arc::new(std::sync::Mutex::new(None));
        let result_slot = slot.clone();
        let failure = Arc::new(std::sync::Mutex::new(None));
        let failure_slot = failure.clone();
        let stored = Arc::new(std::sync::Mutex::new(None));
        let stored_bytes = stored.clone();
        let caller = rutis::Ctx::root().map_err(|_| McpAuthError::Unavailable)?;
        let outcome = self
            .files
            .update(&caller, UpdateRequest { path }, move |current| {
                let result_slot = result_slot.clone();
                let stored_bytes = stored_bytes.clone();
                let failure_slot = failure_slot.clone();
                let work = work.lock().unwrap().take().expect("one store work");
                Box::pin(async move {
                    let document = match current {
                        None => Document::default(),
                        Some(data) => {
                            let bytes = data
                                .decode()
                                .map_err(|error| FileError::rejected("mcp", error.to_string()))?;
                            decode(Ok(dim_agent_capabilities::file_storage::ReadReply {
                                data: Some(dim_agent_capabilities::file_storage::Bytes::new(
                                    &bytes,
                                )),
                                size: bytes.len() as u64,
                                eof: true,
                            }))
                            .map_err(|_| FileError::rejected("mcp", "invalid store"))?
                        }
                    };
                    let (document, write, value) = match work(document).await {
                        Ok(result) => result,
                        Err(error) => {
                            *failure_slot.lock().unwrap() = Some(error);
                            return Ok(None);
                        }
                    };
                    *result_slot.lock().unwrap() = Some(value);
                    if !write {
                        return Ok(None);
                    }
                    let bytes = encode(&document)
                        .map_err(|_| FileError::rejected("mcp", "cannot encode"))?;
                    stored_bytes.lock().unwrap().replace(bytes);
                    let bytes = stored_bytes.lock().unwrap().take().unwrap();
                    Ok(Some(dim_agent_capabilities::file_storage::Bytes::new(
                        bytes,
                    )))
                })
            })
            .await;
        if let Some(error) = failure.lock().unwrap().take() {
            return Err(error);
        }
        match outcome {
            Ok(_) | Err(FileError::Unsynced { .. }) => {}
            Err(FileError::Cancelled { .. }) => return Err(McpAuthError::Cancelled),
            Err(_) => return Err(McpAuthError::Unavailable),
        }
        Ok(slot.lock().unwrap().take().expect("one store work outcome"))
    }
}

/// An unknown version or an unreadable document is never overwritten.
fn encode(document: &Document) -> Result<Vec<u8>, ()> {
    let mut value = serde_json::to_value(document).map_err(|_| ())?;
    value
        .as_object_mut()
        .ok_or(())?
        .insert("version".into(), VERSION.into());
    let mut bytes = serde_json::to_vec_pretty(&value).map_err(|_| ())?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn decode(
    read: Result<dim_agent_capabilities::file_storage::ReadReply, FileError>,
) -> Result<Document, McpAuthError> {
    let bytes = match read {
        Ok(reply) => match reply.data {
            None => return Ok(Document::default()),
            Some(data) => data.decode().map_err(|_| McpAuthError::Unavailable)?,
        },
        Err(FileError::Cancelled { .. }) => return Err(McpAuthError::Cancelled),
        Err(_) => return Err(McpAuthError::Unavailable),
    };
    let mut value: Value = serde_json::from_slice(&bytes).map_err(|_| McpAuthError::Unsupported)?;
    let object = value.as_object_mut().ok_or(McpAuthError::Unsupported)?;
    if object.remove("version").and_then(|v| v.as_u64()) != Some(VERSION) {
        return Err(McpAuthError::Unsupported);
    }
    serde_json::from_value(value).map_err(|_| McpAuthError::Unsupported)
}

/// Holds a credential store write open for race flow tests. Feature
/// `testing` only; production builds have no hook.
#[cfg(feature = "testing")]
pub mod testing {
    use std::{
        path::{Path, PathBuf},
        sync::Mutex,
    };
    use tokio::sync::oneshot;

    type Hold = (PathBuf, oneshot::Sender<()>, oneshot::Receiver<()>);
    static HOLDS: Mutex<Vec<Hold>> = Mutex::new(Vec::new());

    /// Holds the next credential store write under `home`, before it
    /// replaces the file, until this is dropped.
    pub struct HeldWrite {
        arrived: oneshot::Receiver<()>,
        _release: oneshot::Sender<()>,
    }
    impl HeldWrite {
        /// Resolves once the held write has arrived.
        pub async fn arrived(&mut self) {
            let _ = (&mut self.arrived).await;
        }
    }

    pub fn hold_credential_write(home: &Path) -> HeldWrite {
        let (arrive, arrived) = oneshot::channel();
        let (release, released) = oneshot::channel();
        let home = home.canonicalize().expect("an existing home");
        HOLDS.lock().unwrap().push((home, arrive, released));
        HeldWrite {
            arrived,
            _release: release,
        }
    }

    pub(super) async fn pause(home: &Path) {
        let hold = {
            let mut holds = HOLDS.lock().unwrap();
            let index = holds.iter().position(|(held, ..)| held == home);
            index.map(|index| holds.swap_remove(index))
        };
        if let Some((_, arrive, released)) = hold {
            let _ = arrive.send(());
            let _ = released.await;
        }
    }
}
