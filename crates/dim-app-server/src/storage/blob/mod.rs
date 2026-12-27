mod local;
mod s3;
mod sigv4;

pub use local::LocalFsBlobStore;
pub use s3::S3BlobStore;

use std::{path::PathBuf, pin::Pin};
use tokio_util::sync::CancellationToken;

pub const SESSION_FILES_PREFIX: &str = "session-files/";
pub const EXEC_OUTPUT_PREFIX: &str = "exec-output/";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlobKind {
    LocalFs,
    Remote,
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum BlobError {
    #[error("{0}")]
    Missing(String),
    #[error("{0}")]
    Cancelled(String),
    #[error("{0}")]
    Unavailable(String),
    #[error("{0}")]
    Storage(String),
}

pub enum BlobPutSource {
    Bytes(Vec<u8>),
    File { path: PathBuf, max_bytes: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlobMeta {
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobRange {
    pub bytes: Vec<u8>,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobListPage {
    pub keys: Vec<String>,
    pub next_cursor: Option<String>,
}

pub type BlobByteStream =
    Pin<Box<dyn futures_util::Stream<Item = Result<bytes::Bytes, BlobError>> + Send>>;

pub struct BlobStream {
    pub size: u64,
    pub stream: BlobByteStream,
}

#[async_trait::async_trait]
pub trait BlobStore: Send + Sync + 'static {
    fn kind(&self) -> BlobKind;

    fn is_available(&self) -> bool {
        true
    }

    async fn put(
        &self,
        key: &str,
        source: BlobPutSource,
        cancel: &CancellationToken,
    ) -> Result<u64, BlobError>;

    async fn head(&self, key: &str, cancel: &CancellationToken) -> Result<BlobMeta, BlobError>;

    async fn get_stream(
        &self,
        key: &str,
        cancel: &CancellationToken,
    ) -> Result<BlobStream, BlobError>;

    async fn get_range(
        &self,
        key: &str,
        offset: u64,
        length: Option<u64>,
        cancel: &CancellationToken,
    ) -> Result<BlobRange, BlobError>;

    async fn delete(&self, key: &str, cancel: &CancellationToken) -> Result<(), BlobError>;

    async fn list(
        &self,
        prefix: &str,
        cursor: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<BlobListPage, BlobError>;

    async fn delete_prefix(
        &self,
        prefix: &str,
        cancel: &CancellationToken,
    ) -> Result<(), BlobError>;

    async fn resolve_local_path(&self, key: &str) -> Result<Option<PathBuf>, BlobError> {
        let _ = key;
        Ok(None)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum BlobStoreConfig {
    #[default]
    LocalFs,
    S3(S3BlobStoreConfig),
}

#[derive(Clone, PartialEq, Eq)]
pub struct S3BlobStoreConfig {
    pub bucket: String,
    pub region: String,
    pub endpoint_url: Option<String>,
    pub key_prefix: Option<String>,
    pub force_path_style: bool,
    pub credentials: S3CredentialsSource,
}

impl std::fmt::Debug for S3BlobStoreConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3BlobStoreConfig")
            .field("bucket", &self.bucket)
            .field("region", &self.region)
            .field("endpoint_url", &self.endpoint_url)
            .field("key_prefix", &self.key_prefix)
            .field("force_path_style", &self.force_path_style)
            .field("credentials", &self.credentials)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum S3CredentialsSource {
    Environment,
    File(PathBuf),
    Static(S3Credentials),
}

impl std::fmt::Debug for S3CredentialsSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Environment => f.write_str("Environment"),
            Self::File(path) => f.debug_tuple("File").field(path).finish(),
            Self::Static(credentials) => f.debug_tuple("Static").field(credentials).finish(),
        }
    }
}

#[derive(Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct S3Credentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    #[serde(default)]
    pub session_token: Option<String>,
}

impl std::fmt::Debug for S3Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3Credentials")
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &"[redacted]")
            .field(
                "session_token",
                &self.session_token.as_ref().map(|_| "[redacted]"),
            )
            .finish()
    }
}

pub(crate) fn valid_blob_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && !segment.contains(['/', '\\', '\0'])
        && !segment.chars().any(char::is_control)
}

pub(crate) fn valid_blob_key(key: &str) -> bool {
    !key.is_empty()
        && !key.starts_with('/')
        && !key.ends_with('/')
        && key.split('/').all(valid_blob_segment)
}

pub(crate) fn valid_blob_prefix(prefix: &str) -> bool {
    let trimmed = prefix.strip_suffix('/').unwrap_or(prefix);
    trimmed.is_empty() || valid_blob_key(trimmed)
}

pub(crate) fn normalize_key_prefix(raw: Option<&str>) -> Result<String, String> {
    let Some(raw) = raw else {
        return Ok(String::new());
    };
    let trimmed = raw.trim().trim_matches('/');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if !valid_blob_key(trimmed) {
        return Err(format!("invalid S3 key prefix: {raw:?}"));
    }
    Ok(format!("{trimmed}/"))
}

pub(crate) fn validate_bucket_name(bucket: &str) -> Result<(), String> {
    if bucket.is_empty() || bucket.len() > 255 {
        return Err("S3 bucket name must be between 1 and 255 characters".into());
    }
    if bucket.contains("..")
        || !bucket
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_'))
    {
        return Err(format!("invalid S3 bucket name: {bucket:?}"));
    }
    Ok(())
}

pub(crate) fn validate_region(region: &str) -> Result<(), String> {
    if region.is_empty() || region.len() > 64 {
        return Err("S3 region must be between 1 and 64 characters".into());
    }
    if !region
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(format!("invalid S3 region: {region:?}"));
    }
    Ok(())
}
