use super::secrets::{
    MANAGED_SECRET_PREFIX, ProviderSecret, ProviderSecretHost, ResolveProviderSecret,
};
use crate::{methods::ManagementMethods, protocol::Empty};
use base64::Engine;
use dim_agent_capabilities::{
    host::{HostError, HostFuture},
    methods::{Interruption, MethodCall, MethodDecl, RpcError, params, reply},
};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio_util::sync::CancellationToken;

const SCHEMA_VERSION: u32 = 1;
const CIPHER_NAME: &str = "aes-256-gcm";
const KEY_BYTES: usize = 32;
const NONCE_BYTES: usize = 12;
const MAX_STORE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_REFERENCE_BYTES: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SecretKind {
    Token,
    Aws,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretSummary {
    pub reference: String,
    pub kind: SecretKind,
    pub updated_at_ms: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum SecretStoreError {
    #[error("invalid secret reference: {0}")]
    InvalidReference(&'static str),
    #[error("invalid secret store path: {0}")]
    InvalidPath(String),
    #[error("secret store file has insecure permissions: {0}")]
    InsecurePermissions(String),
    #[error("invalid secret store key: {0}")]
    CorruptKey(&'static str),
    #[error("corrupt secret store: {0}")]
    CorruptStore(String),
    #[error("secret reference not found")]
    NotFound,
    #[error("secret store exceeds maximum size limit")]
    StoreLimitExceeded,
    #[error("secret encryption failed")]
    Crypto,
    #[error("secret store I/O failed: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct VaultDocument {
    schema_version: u32,
    cipher: String,
    entries: BTreeMap<String, EncryptedEntry>,
}

impl Default for VaultDocument {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            cipher: CIPHER_NAME.to_owned(),
            entries: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EncryptedEntry {
    kind: SecretKind,
    nonce: String,
    ciphertext: String,
    updated_at_ms: u64,
}

pub struct EncryptedSecretStore {
    store_path: PathBuf,
    key_path: PathBuf,
    lock_path: PathBuf,
}

impl EncryptedSecretStore {
    pub fn open(store_path: PathBuf, key_file: Option<PathBuf>) -> Result<Self, SecretStoreError> {
        let store_path = resolve_file_path(&store_path, "secrets store")?;
        let key_path = match key_file {
            Some(path) => resolve_file_path(&path, "secrets key file")?,
            None => append_suffix(&store_path, ".key"),
        };
        let lock_path = append_suffix(&store_path, ".lock");
        if store_path == key_path || store_path == lock_path || key_path == lock_path {
            return Err(SecretStoreError::InvalidPath(
                "secrets store, key file, and lock file must be distinct paths".into(),
            ));
        }
        check_existing_file(&store_path)?;
        check_existing_file(&key_path)?;
        check_existing_file(&lock_path)?;
        let store = Self {
            store_path,
            key_path,
            lock_path,
        };
        if store.key_path.exists() || store.store_path.exists() {
            let _lock = store.acquire_lock(false)?;
            if store.store_path.exists() {
                let document = store.read_document()?;
                if !document.entries.is_empty() {
                    let mut key = store.load_key_for_populated(&document)?;
                    key.fill(0);
                } else if store.key_path.exists() {
                    let mut key = store.load_key()?;
                    key.fill(0);
                }
            } else if store.key_path.exists() {
                let mut key = store.load_key()?;
                key.fill(0);
            }
        }
        Ok(store)
    }

    pub fn protected_paths(&self) -> Vec<PathBuf> {
        vec![
            self.store_path.clone(),
            self.key_path.clone(),
            self.lock_path.clone(),
        ]
    }

    pub fn store_path(&self) -> &Path {
        &self.store_path
    }

    pub fn key_path(&self) -> &Path {
        &self.key_path
    }

    pub fn validate_reference(reference: &str) -> Result<(), SecretStoreError> {
        if reference.is_empty() {
            return Err(SecretStoreError::InvalidReference(
                "reference must not be empty",
            ));
        }
        if reference.len() > MAX_REFERENCE_BYTES {
            return Err(SecretStoreError::InvalidReference(
                "reference exceeds maximum length",
            ));
        }
        if reference.trim() != reference || reference.chars().any(char::is_control) {
            return Err(SecretStoreError::InvalidReference(
                "reference must not contain control characters or outer whitespace",
            ));
        }
        Ok(())
    }

    pub fn put_sync(
        &self,
        reference: &str,
        secret: &ProviderSecret,
    ) -> Result<SecretSummary, SecretStoreError> {
        Self::validate_reference(reference)?;
        let _lock = self.acquire_lock(true)?;
        let mut document = self.read_document()?;
        let mut key = if !document.entries.is_empty() {
            self.load_key_for_populated(&document)?
        } else {
            self.load_or_create_key()?
        };
        let result = (|| {
            let entry = encrypt_entry(&key, reference, secret)?;
            let summary = SecretSummary {
                reference: reference.to_owned(),
                kind: entry.kind,
                updated_at_ms: entry.updated_at_ms,
            };
            document.entries.insert(reference.to_owned(), entry);
            self.write_document(&document)?;
            Ok(summary)
        })();
        key.fill(0);
        result
    }

    pub fn resolve_sync(&self, reference: &str) -> Result<ProviderSecret, SecretStoreError> {
        Self::validate_reference(reference)?;
        let _lock = self.acquire_lock(false)?;
        let document = self.read_document()?;
        let entry = document
            .entries
            .get(reference)
            .ok_or(SecretStoreError::NotFound)?;
        let mut key = self.load_key()?;
        let result = decrypt_entry(&key, reference, entry);
        key.fill(0);
        result
    }

    pub fn list_sync(&self) -> Result<Vec<SecretSummary>, SecretStoreError> {
        let _lock = self.acquire_lock(false)?;
        let document = self.read_document()?;
        Ok(document
            .entries
            .into_iter()
            .map(|(reference, entry)| SecretSummary {
                reference,
                kind: entry.kind,
                updated_at_ms: entry.updated_at_ms,
            })
            .collect())
    }

    pub fn delete_sync(&self, reference: &str) -> Result<bool, SecretStoreError> {
        Self::validate_reference(reference)?;
        let _lock = self.acquire_lock(true)?;
        if !self.store_path.exists() {
            return Ok(false);
        }
        let mut document = self.read_document()?;
        if !document.entries.is_empty() {
            let mut key = self.load_key_for_populated(&document)?;
            key.fill(0);
        }
        let deleted = document.entries.remove(reference).is_some();
        if deleted {
            self.write_document(&document)?;
        }
        Ok(deleted)
    }

    pub async fn put(
        self: &Arc<Self>,
        reference: String,
        secret: ProviderSecret,
        cancel: &CancellationToken,
    ) -> Result<SecretSummary, SecretStoreError> {
        if cancel.is_cancelled() {
            return Err(SecretStoreError::Io(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "secret store operation cancelled",
            )));
        }
        let store = self.clone();
        tokio::task::spawn_blocking(move || store.put_sync(&reference, &secret))
            .await
            .map_err(|error| SecretStoreError::Io(std::io::Error::other(error.to_string())))?
    }

    pub async fn list(
        self: &Arc<Self>,
        cancel: &CancellationToken,
    ) -> Result<Vec<SecretSummary>, SecretStoreError> {
        if cancel.is_cancelled() {
            return Err(SecretStoreError::Io(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "secret store operation cancelled",
            )));
        }
        let store = self.clone();
        tokio::task::spawn_blocking(move || store.list_sync())
            .await
            .map_err(|error| SecretStoreError::Io(std::io::Error::other(error.to_string())))?
    }

    pub async fn delete(
        self: &Arc<Self>,
        reference: String,
        cancel: &CancellationToken,
    ) -> Result<bool, SecretStoreError> {
        if cancel.is_cancelled() {
            return Err(SecretStoreError::Io(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "secret store operation cancelled",
            )));
        }
        let store = self.clone();
        tokio::task::spawn_blocking(move || store.delete_sync(&reference))
            .await
            .map_err(|error| SecretStoreError::Io(std::io::Error::other(error.to_string())))?
    }

    fn acquire_lock(&self, exclusive: bool) -> Result<File, SecretStoreError> {
        check_existing_file(&self.lock_path)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&self.lock_path)?;
        check_existing_file(&self.lock_path)?;
        if exclusive {
            file.lock()?;
        } else {
            file.lock_shared()?;
        }
        Ok(file)
    }

    fn load_key(&self) -> Result<[u8; KEY_BYTES], SecretStoreError> {
        check_existing_file(&self.key_path)?;
        let mut raw = Vec::new();
        File::open(&self.key_path)?.read_to_end(&mut raw)?;
        let trimmed = std::str::from_utf8(&raw)
            .map_err(|_| SecretStoreError::CorruptKey("key file is not valid UTF-8"))
            .map(|text| text.trim().as_bytes());
        let decoded_result = trimmed.and_then(|bytes| {
            base64::engine::general_purpose::STANDARD
                .decode(bytes)
                .map_err(|_| SecretStoreError::CorruptKey("key file is not valid base64"))
        });
        raw.fill(0);
        let mut decoded = decoded_result?;
        if decoded.len() != KEY_BYTES {
            decoded.fill(0);
            return Err(SecretStoreError::CorruptKey(
                "key file must decode to 32 bytes",
            ));
        }
        let mut key = [0u8; KEY_BYTES];
        key.copy_from_slice(&decoded);
        decoded.fill(0);
        Ok(key)
    }

    fn load_key_for_populated(
        &self,
        document: &VaultDocument,
    ) -> Result<[u8; KEY_BYTES], SecretStoreError> {
        let mut key = match self.load_key() {
            Ok(key) => key,
            Err(SecretStoreError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(SecretStoreError::CorruptKey(
                    "key file is missing for populated secret store",
                ));
            }
            Err(error) => return Err(error),
        };
        if !document.entries.is_empty()
            && !document
                .entries
                .iter()
                .any(|(reference, entry)| decrypt_entry(&key, reference, entry).is_ok())
        {
            key.fill(0);
            return Err(SecretStoreError::CorruptKey(
                "key file does not match existing secret store",
            ));
        }
        Ok(key)
    }

    fn load_or_create_key(&self) -> Result<[u8; KEY_BYTES], SecretStoreError> {
        match self.load_key() {
            Ok(key) => Ok(key),
            Err(SecretStoreError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                let parent = self.key_path.parent().ok_or_else(|| {
                    SecretStoreError::InvalidPath("secrets key file has no parent".into())
                })?;
                let mut key = [0u8; KEY_BYTES];
                getrandom::fill(&mut key).map_err(|_| SecretStoreError::Crypto)?;
                let mut encoded = base64::engine::general_purpose::STANDARD
                    .encode(key)
                    .into_bytes();
                encoded.push(b'\n');
                let result = (|| {
                    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        temp.as_file()
                            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
                    }
                    temp.write_all(&encoded)?;
                    temp.as_file().sync_all()?;
                    match temp.persist_noclobber(&self.key_path) {
                        Ok(_) => {
                            sync_parent(&self.key_path)?;
                            Ok(key)
                        }
                        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                            key.fill(0);
                            self.load_key()
                        }
                        Err(error) => {
                            key.fill(0);
                            Err(SecretStoreError::Io(error.error))
                        }
                    }
                })();
                if result.is_err() {
                    key.fill(0);
                }
                encoded.fill(0);
                result
            }
            Err(error) => Err(error),
        }
    }

    fn read_document(&self) -> Result<VaultDocument, SecretStoreError> {
        check_existing_file(&self.store_path)?;
        let mut file = match File::open(&self.store_path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(VaultDocument::default());
            }
            Err(error) => return Err(error.into()),
        };
        if file.metadata()?.len() > MAX_STORE_BYTES {
            return Err(SecretStoreError::CorruptStore(
                "secret store exceeds size limit".into(),
            ));
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let document: VaultDocument = serde_json::from_slice(&bytes)
            .map_err(|error| SecretStoreError::CorruptStore(error.to_string()))?;
        if document.schema_version != SCHEMA_VERSION {
            return Err(SecretStoreError::CorruptStore(format!(
                "unsupported schema version {}",
                document.schema_version
            )));
        }
        if document.cipher != CIPHER_NAME {
            return Err(SecretStoreError::CorruptStore(format!(
                "unsupported cipher {}",
                document.cipher
            )));
        }
        Ok(document)
    }

    fn write_document(&self, document: &VaultDocument) -> Result<(), SecretStoreError> {
        let parent = self
            .store_path
            .parent()
            .ok_or_else(|| SecretStoreError::InvalidPath("secrets store has no parent".into()))?;
        let mut bytes = serde_json::to_vec_pretty(document)
            .map_err(|error| SecretStoreError::CorruptStore(error.to_string()))?;
        bytes.push(b'\n');
        if bytes.len() as u64 > MAX_STORE_BYTES {
            return Err(SecretStoreError::StoreLimitExceeded);
        }
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            temp.as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        temp.write_all(&bytes)?;
        temp.as_file().sync_all()?;
        temp.persist(&self.store_path)
            .map_err(|error| SecretStoreError::Io(error.error))?;
        sync_parent(&self.store_path)?;
        Ok(())
    }
}

impl ResolveProviderSecret for EncryptedSecretStore {
    fn resolve(
        &self,
        _provider_id: String,
        reference: String,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ProviderSecret> {
        let store_path = self.store_path.clone();
        let key_path = self.key_path.clone();
        let lock_path = self.lock_path.clone();
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(HostError::Cancelled("Secret lookup cancelled".into()));
            }
            let handle = EncryptedSecretStore {
                store_path,
                key_path,
                lock_path,
            };
            let lookup_ref = reference.clone();
            tokio::task::spawn_blocking(move || handle.resolve_sync(&reference))
                .await
                .map_err(|_| HostError::failed("Secret lookup worker failed"))?
                .map_err(|error| {
                    tracing::warn!(%error, reference = %lookup_ref, "Encrypted secret lookup failed");
                    HostError::failed(error.to_string())
                })
        })
    }

    fn supports_write(&self) -> bool {
        true
    }

    fn put(
        &self,
        reference: String,
        secret: ProviderSecret,
        cancel: CancellationToken,
    ) -> HostFuture<'_, SecretSummary> {
        let store_path = self.store_path.clone();
        let key_path = self.key_path.clone();
        let lock_path = self.lock_path.clone();
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(HostError::Cancelled("Secret write cancelled".into()));
            }
            let handle = EncryptedSecretStore {
                store_path,
                key_path,
                lock_path,
            };
            tokio::task::spawn_blocking(move || handle.put_sync(&reference, &secret))
                .await
                .map_err(|_| HostError::failed("Secret write worker failed"))?
                .map_err(|error| HostError::failed(error.to_string()))
        })
    }

    fn delete(&self, reference: String, cancel: CancellationToken) -> HostFuture<'_, bool> {
        let store_path = self.store_path.clone();
        let key_path = self.key_path.clone();
        let lock_path = self.lock_path.clone();
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(HostError::Cancelled("Secret delete cancelled".into()));
            }
            let handle = EncryptedSecretStore {
                store_path,
                key_path,
                lock_path,
            };
            tokio::task::spawn_blocking(move || handle.delete_sync(&reference))
                .await
                .map_err(|_| HostError::failed("Secret delete worker failed"))?
                .map_err(|error| HostError::failed(error.to_string()))
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PutSecret {
    reference: String,
    #[serde(default)]
    value: Option<String>,
    #[serde(default)]
    aws: Option<dim_agent_capabilities::host::AwsCredentials>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DeleteSecret {
    reference: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SecretList {
    secrets: Vec<SecretSummary>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DeleteSecretReply {
    deleted: bool,
}

fn secret_error(error: SecretStoreError) -> RpcError {
    let code = match &error {
        SecretStoreError::InvalidReference(_) | SecretStoreError::InvalidPath(_) => {
            return RpcError::invalid(error.to_string());
        }
        SecretStoreError::NotFound => "secret_not_found",
        SecretStoreError::StoreLimitExceeded => "secret_store_limit_exceeded",
        SecretStoreError::InsecurePermissions(_) => "secret_store_insecure",
        SecretStoreError::CorruptKey(_) | SecretStoreError::CorruptStore(_) => {
            "secret_store_corrupt"
        }
        SecretStoreError::Crypto | SecretStoreError::Io(_) => "secret_store_failed",
    };
    RpcError::app(-32000, code, error.to_string())
}

pub struct ProviderSecretHostPlugin {
    methods: Key<ManagementMethods>,
    store: Arc<EncryptedSecretStore>,
}

impl ProviderSecretHostPlugin {
    pub fn new(
        names: &dim_agent_runtime::Names<'_>,
        store: Arc<EncryptedSecretStore>,
    ) -> rutis::Result<Self> {
        Ok(Self {
            methods: names.key()?,
            store,
        })
    }
}

impl DynPlugin for ProviderSecretHostPlugin {
    fn name(&self) -> &str {
        "ProviderSecretHost"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.methods.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        let store = self.store.clone();
        Box::pin(async move {
            let methods = ctx.require_at(&self.methods)?;
            let rpc_store = store.clone();
            ManagementMethods::register_handler(
                &methods,
                ctx,
                "secrets",
                [
                    MethodDecl::new("secrets.put", true, Interruption::Drain),
                    MethodDecl::new("secrets.list", false, Interruption::Drain),
                    MethodDecl::new("secrets.delete", true, Interruption::Drain),
                ]
                .into_iter()
                .collect(),
                Arc::new(move |call, stopping, _| {
                    let MethodCall {
                        method,
                        params: value,
                        ..
                    } = call;
                    let store = rpc_store.clone();
                    Box::pin(async move {
                        let cancel = &stopping;
                        match method.as_str() {
                            "secrets.put" => {
                                let p: PutSecret = params(value)?;
                                if p.reference.starts_with(MANAGED_SECRET_PREFIX) {
                                    return Err(RpcError::invalid(
                                        "Secret references starting with 'managed:' are reserved",
                                    ));
                                }
                                let secret = match (p.value, p.aws) {
                                    (Some(token), None) => {
                                        let secret = ProviderSecret::Token(token);
                                        secret.validate(&super::StaticAuth::Bearer).map_err(
                                            |error| RpcError::invalid(error.to_string()),
                                        )?;
                                        secret
                                    }
                                    (None, Some(aws)) => {
                                        let secret = ProviderSecret::Aws(aws);
                                        secret.validate(&super::StaticAuth::AwsBedrock).map_err(
                                            |error| RpcError::invalid(error.to_string()),
                                        )?;
                                        secret
                                    }
                                    _ => {
                                        return Err(RpcError::invalid(
                                            "secrets.put requires exactly one of value or aws",
                                        ));
                                    }
                                };
                                reply(
                                    store
                                        .put(p.reference, secret, cancel)
                                        .await
                                        .map_err(secret_error)?,
                                )
                            }
                            "secrets.list" => {
                                let _: Empty = params(value)?;
                                let secrets = store
                                    .list(cancel)
                                    .await
                                    .map_err(secret_error)?
                                    .into_iter()
                                    .filter(|entry| {
                                        !entry.reference.starts_with(MANAGED_SECRET_PREFIX)
                                    })
                                    .collect();
                                reply(SecretList { secrets })
                            }
                            "secrets.delete" => {
                                let p: DeleteSecret = params(value)?;
                                if p.reference.starts_with(MANAGED_SECRET_PREFIX) {
                                    return Err(RpcError::invalid(
                                        "Secret references starting with 'managed:' are reserved",
                                    ));
                                }
                                reply(DeleteSecretReply {
                                    deleted: store
                                        .delete(p.reference, cancel)
                                        .await
                                        .map_err(secret_error)?,
                                })
                            }
                            _ => unreachable!("registered secrets method"),
                        }
                    })
                }),
            )?;
            ctx.provide(ProviderSecretHost(store))?;
            Ok(Effect::Done)
        })
    }
}

fn resolve_file_path(path: &Path, label: &str) -> Result<PathBuf, SecretStoreError> {
    if path.as_os_str().is_empty() {
        return Err(SecretStoreError::InvalidPath(format!(
            "{label} path must not be empty"
        )));
    }
    let absolute = std::path::absolute(path)?;
    let file_name = absolute
        .file_name()
        .ok_or_else(|| SecretStoreError::InvalidPath(format!("{label} must name a file")))?;
    let parent = absolute
        .parent()
        .ok_or_else(|| SecretStoreError::InvalidPath(format!("{label} must have a parent")))?;
    crate::create_private_directory(parent)?;
    let canonical_parent = std::fs::canonicalize(parent)?;
    let resolved = canonical_parent.join(file_name);
    if resolved.is_dir() {
        return Err(SecretStoreError::InvalidPath(format!(
            "{label} {} is a directory",
            resolved.display()
        )));
    }
    Ok(resolved)
}

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut raw = path.as_os_str().to_os_string();
    raw.push(suffix);
    PathBuf::from(raw)
}

fn check_existing_file(path: &Path) -> Result<(), SecretStoreError> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    if metadata.file_type().is_symlink() {
        return Err(SecretStoreError::InvalidPath(format!(
            "{} must not be a symlink",
            path.display()
        )));
    }
    if !metadata.is_file() {
        return Err(SecretStoreError::InvalidPath(format!(
            "{} must be a regular file",
            path.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(SecretStoreError::InsecurePermissions(
                path.display().to_string(),
            ));
        }
    }
    Ok(())
}

fn sync_parent(path: &Path) -> Result<(), SecretStoreError> {
    #[cfg(unix)]
    if let Some(parent) = path.parent()
        && let Ok(dir) = File::open(parent)
    {
        let _ = dir.sync_all();
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn entry_aad(reference: &str) -> Vec<u8> {
    let mut aad = Vec::with_capacity(14 + reference.len());
    aad.extend_from_slice(b"dim-secret-v1\0");
    aad.extend_from_slice(reference.as_bytes());
    aad
}

fn encrypt_entry(
    key_bytes: &[u8; KEY_BYTES],
    reference: &str,
    secret: &ProviderSecret,
) -> Result<EncryptedEntry, SecretStoreError> {
    let kind = match secret {
        ProviderSecret::Token(_) => SecretKind::Token,
        ProviderSecret::Aws(_) => SecretKind::Aws,
    };
    let mut plaintext = serde_json::to_vec(secret).map_err(|_| SecretStoreError::Crypto)?;
    let mut nonce_bytes = [0u8; NONCE_BYTES];
    getrandom::fill(&mut nonce_bytes).map_err(|_| SecretStoreError::Crypto)?;
    let unbound = UnboundKey::new(&AES_256_GCM, key_bytes).map_err(|_| SecretStoreError::Crypto)?;
    let key = LessSafeKey::new(unbound);
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);
    let aad = Aad::from(entry_aad(reference));
    if key
        .seal_in_place_append_tag(nonce, aad, &mut plaintext)
        .is_err()
    {
        plaintext.fill(0);
        return Err(SecretStoreError::Crypto);
    }
    let updated_at_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    Ok(EncryptedEntry {
        kind,
        nonce: base64::engine::general_purpose::STANDARD.encode(nonce_bytes),
        ciphertext: base64::engine::general_purpose::STANDARD.encode(&plaintext),
        updated_at_ms,
    })
}

fn decrypt_entry(
    key_bytes: &[u8; KEY_BYTES],
    reference: &str,
    entry: &EncryptedEntry,
) -> Result<ProviderSecret, SecretStoreError> {
    let nonce_vec = base64::engine::general_purpose::STANDARD
        .decode(&entry.nonce)
        .map_err(|_| SecretStoreError::CorruptStore("invalid entry nonce".into()))?;
    let nonce_bytes: [u8; NONCE_BYTES] = nonce_vec
        .try_into()
        .map_err(|_| SecretStoreError::CorruptStore("invalid entry nonce length".into()))?;
    let mut buffer = base64::engine::general_purpose::STANDARD
        .decode(&entry.ciphertext)
        .map_err(|_| SecretStoreError::CorruptStore("invalid entry ciphertext".into()))?;
    let unbound = UnboundKey::new(&AES_256_GCM, key_bytes).map_err(|_| SecretStoreError::Crypto)?;
    let key = LessSafeKey::new(unbound);
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);
    let aad = Aad::from(entry_aad(reference));
    let opened = key
        .open_in_place(nonce, aad, &mut buffer)
        .map_err(|_| SecretStoreError::Crypto)?;
    let parsed: Result<ProviderSecret, _> = serde_json::from_slice(opened);
    buffer.fill(0);
    let secret =
        parsed.map_err(|_| SecretStoreError::CorruptStore("invalid secret payload".into()))?;
    let expected_kind = match &secret {
        ProviderSecret::Token(_) => SecretKind::Token,
        ProviderSecret::Aws(_) => SecretKind::Aws,
    };
    if expected_kind != entry.kind {
        return Err(SecretStoreError::CorruptStore(
            "secret payload kind mismatch".into(),
        ));
    }
    Ok(secret)
}
