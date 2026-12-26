use super::sigv4::{
    EMPTY_PAYLOAD_SHA256, SigningInput, canonical_query_string, hex_lower, sha256_hex,
    sign_request, uri_encode,
};
use super::{
    BlobError, BlobKind, BlobListPage, BlobMeta, BlobPutSource, BlobRange, BlobStore, BlobStream,
    S3BlobStoreConfig, S3Credentials, S3CredentialsSource, normalize_key_prefix, valid_blob_key,
    valid_blob_prefix, validate_bucket_name, validate_region,
};
use futures_util::TryStreamExt;
use reqwest_mcp::{
    Body, Client, Method, StatusCode, Url,
    header::{
        AUTHORIZATION, CONTENT_LENGTH, CONTENT_RANGE, HOST, HeaderMap, HeaderName, HeaderValue,
        RANGE,
    },
};
use sha2::{Digest, Sha256};
use std::{io::SeekFrom, path::Path, time::Duration};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::{io::ReaderStream, sync::CancellationToken};

const STREAM_CHUNK_BYTES: usize = 64 * 1024;
const MAX_CREDENTIALS_FILE_BYTES: u64 = 64 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

pub struct S3BlobStore {
    client: Client,
    endpoint: EndpointTarget,
    region: String,
    key_prefix: String,
    credentials: S3Credentials,
}

struct EndpointTarget {
    host_header: String,
    base_url: String,
    base_path: String,
    bucket_in_path: Option<String>,
}

impl EndpointTarget {
    fn from_config(config: &S3BlobStoreConfig) -> Result<Self, String> {
        let raw_endpoint = match &config.endpoint_url {
            Some(url) => url.trim().to_owned(),
            None if config.force_path_style => {
                format!("https://s3.{}.amazonaws.com", config.region)
            }
            None => format!(
                "https://{}.s3.{}.amazonaws.com",
                config.bucket, config.region
            ),
        };
        let parsed = Url::parse(&raw_endpoint)
            .map_err(|error| format!("invalid S3 endpoint URL {raw_endpoint:?}: {error}"))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err("S3 endpoint URL must use http or https".into());
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err("S3 endpoint URL must not include userinfo credentials".into());
        }
        if parsed.query().is_some() || parsed.fragment().is_some() {
            return Err("S3 endpoint URL must not include query parameters or a fragment".into());
        }
        let Some(parsed_host) = parsed.host_str() else {
            return Err("S3 endpoint URL must specify a host".into());
        };
        let effective_host = if config.force_path_style || config.endpoint_url.is_none() {
            parsed_host.to_owned()
        } else {
            if parsed_host.parse::<std::net::IpAddr>().is_ok()
                || (parsed_host.starts_with('[') && parsed_host.ends_with(']'))
            {
                return Err(
                    "virtual-hosted-style S3 addressing cannot use an IP endpoint; enable path-style addressing"
                        .into(),
                );
            }
            format!("{}.{parsed_host}", config.bucket)
        };
        let default_port = match parsed.scheme() {
            "http" => 80,
            "https" => 443,
            _ => 0,
        };
        let host_header = match parsed.port() {
            Some(port) if port != default_port => format!("{effective_host}:{port}"),
            _ => effective_host,
        };
        let base_path = parsed.path().trim_end_matches('/').to_owned();
        let base_url = format!("{}://{host_header}", parsed.scheme());
        Ok(Self {
            host_header,
            base_url,
            base_path,
            bucket_in_path: config.force_path_style.then(|| config.bucket.clone()),
        })
    }

    fn canonical_uri_for_key(&self, full_key: Option<&str>) -> String {
        let mut path = String::new();
        if !self.base_path.is_empty() {
            path.push_str(&self.base_path);
        }
        if let Some(bucket) = &self.bucket_in_path {
            path.push('/');
            path.push_str(&uri_encode(bucket, true));
        }
        if let Some(key) = full_key {
            path.push('/');
            path.push_str(&uri_encode(key, false));
        } else if path.is_empty() {
            path.push('/');
        }
        path
    }

    fn request_url(&self, canonical_uri: &str, query_params: &[(String, String)]) -> String {
        if query_params.is_empty() {
            format!("{}{canonical_uri}", self.base_url)
        } else {
            format!(
                "{}{canonical_uri}?{}",
                self.base_url,
                canonical_query_string(query_params)
            )
        }
    }
}

fn load_credentials_file(path: &Path) -> Result<S3Credentials, String> {
    use std::io::Read;

    let file = {
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        #[cfg(not(unix))]
        {
            let metadata = std::fs::symlink_metadata(path).map_err(|error| {
                format!(
                    "cannot inspect S3 credentials file {}: {error}",
                    path.display()
                )
            })?;
            if metadata.file_type().is_symlink() {
                return Err(format!(
                    "S3 credentials file {} must not be a symlink",
                    path.display()
                ));
            }
        }
        options.open(path).map_err(|error| {
            #[cfg(unix)]
            if error.raw_os_error() == Some(libc::ELOOP) {
                return format!(
                    "S3 credentials file {} must not be a symlink",
                    path.display()
                );
            }
            format!(
                "cannot open S3 credentials file {}: {error}",
                path.display()
            )
        })?
    };
    let metadata = file.metadata().map_err(|error| {
        format!(
            "cannot inspect S3 credentials file {}: {error}",
            path.display()
        )
    })?;
    if !metadata.is_file() {
        return Err(format!(
            "S3 credentials file {} must be a regular file",
            path.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(format!(
                "S3 credentials file {} has insecure permissions; require mode 0600 or stricter",
                path.display()
            ));
        }
    }
    if metadata.len() > MAX_CREDENTIALS_FILE_BYTES {
        return Err(format!(
            "S3 credentials file {} exceeds {MAX_CREDENTIALS_FILE_BYTES} bytes",
            path.display()
        ));
    }
    let mut raw = Vec::new();
    file.take(MAX_CREDENTIALS_FILE_BYTES + 1)
        .read_to_end(&mut raw)
        .map_err(|error| {
            format!(
                "cannot read S3 credentials file {}: {error}",
                path.display()
            )
        })?;
    if raw.len() as u64 > MAX_CREDENTIALS_FILE_BYTES {
        return Err(format!(
            "S3 credentials file {} exceeds {MAX_CREDENTIALS_FILE_BYTES} bytes",
            path.display()
        ));
    }
    let credentials: S3Credentials = serde_json::from_slice(&raw)
        .map_err(|error| format!("invalid S3 credentials JSON in {}: {error}", path.display()))?;
    validate_credentials(credentials)
}

fn load_env_credentials() -> Result<S3Credentials, String> {
    let access_key_id = std::env::var("DIM_BLOB_S3_ACCESS_KEY_ID")
        .or_else(|_| std::env::var("AWS_ACCESS_KEY_ID"))
        .map_err(|_| {
            "S3 blob storage requires DIM_BLOB_S3_ACCESS_KEY_ID or AWS_ACCESS_KEY_ID (or --blob-s3-credentials-file)".to_owned()
        })?;
    let secret_access_key = std::env::var("DIM_BLOB_S3_SECRET_ACCESS_KEY")
        .or_else(|_| std::env::var("AWS_SECRET_ACCESS_KEY"))
        .map_err(|_| {
            "S3 blob storage requires DIM_BLOB_S3_SECRET_ACCESS_KEY or AWS_SECRET_ACCESS_KEY (or --blob-s3-credentials-file)".to_owned()
        })?;
    let session_token = std::env::var("DIM_BLOB_S3_SESSION_TOKEN")
        .or_else(|_| std::env::var("AWS_SESSION_TOKEN"))
        .ok()
        .filter(|token| !token.is_empty());
    validate_credentials(S3Credentials {
        access_key_id,
        secret_access_key,
        session_token,
    })
}

fn validate_credentials(credentials: S3Credentials) -> Result<S3Credentials, String> {
    if credentials.access_key_id.trim().is_empty()
        || credentials.secret_access_key.trim().is_empty()
    {
        return Err("S3 credentials must include non-empty accessKeyId and secretAccessKey".into());
    }
    if credentials
        .access_key_id
        .chars()
        .chain(credentials.secret_access_key.chars())
        .chain(
            credentials
                .session_token
                .as_deref()
                .into_iter()
                .flat_map(str::chars),
        )
        .any(char::is_control)
    {
        return Err("S3 credentials must not contain control characters".into());
    }
    Ok(credentials)
}

impl S3BlobStore {
    pub fn from_config(config: &S3BlobStoreConfig) -> Result<Self, String> {
        validate_bucket_name(&config.bucket)?;
        validate_region(&config.region)?;
        let key_prefix = normalize_key_prefix(config.key_prefix.as_deref())?;
        let endpoint = EndpointTarget::from_config(config)?;
        let credentials = match &config.credentials {
            S3CredentialsSource::Environment => load_env_credentials()?,
            S3CredentialsSource::File(path) => load_credentials_file(path)?,
            S3CredentialsSource::Static(credentials) => validate_credentials(credentials.clone())?,
        };
        let client = Client::builder()
            .redirect(reqwest_mcp::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|error| format!("cannot initialize S3 HTTP client: {error}"))?;
        Ok(Self {
            client,
            endpoint,
            region: config.region.clone(),
            key_prefix,
            credentials,
        })
    }

    fn full_key(&self, key: &str) -> Result<String, BlobError> {
        if !valid_blob_key(key) {
            return Err(BlobError::Storage(format!("invalid blob key: {key:?}")));
        }
        Ok(format!("{}{key}", self.key_prefix))
    }

    fn full_prefix(&self, prefix: &str) -> Result<String, BlobError> {
        if !valid_blob_prefix(prefix) {
            return Err(BlobError::Storage(format!(
                "invalid blob prefix: {prefix:?}"
            )));
        }
        Ok(format!("{}{prefix}", self.key_prefix))
    }

    fn signed_headers(
        &self,
        method: &str,
        canonical_uri: &str,
        query_params: &[(String, String)],
        payload_sha256: &str,
        extra_headers: &[(&str, &str)],
    ) -> Result<HeaderMap, BlobError> {
        let signed = sign_request(SigningInput {
            method,
            canonical_uri,
            query_params,
            host: &self.endpoint.host_header,
            region: &self.region,
            payload_sha256,
            extra_headers,
            credentials: &self.credentials,
            timestamp: time::OffsetDateTime::now_utc(),
        });
        let mut map = HeaderMap::new();
        map.insert(
            HOST,
            HeaderValue::from_str(&self.endpoint.host_header)
                .map_err(|error| BlobError::Storage(error.to_string()))?,
        );
        map.insert(
            HeaderName::from_static("x-amz-date"),
            HeaderValue::from_str(&signed.amz_date)
                .map_err(|error| BlobError::Storage(error.to_string()))?,
        );
        map.insert(
            HeaderName::from_static("x-amz-content-sha256"),
            HeaderValue::from_str(&signed.payload_sha256)
                .map_err(|error| BlobError::Storage(error.to_string()))?,
        );
        if let Some(token) = &signed.security_token {
            map.insert(
                HeaderName::from_static("x-amz-security-token"),
                HeaderValue::from_str(token)
                    .map_err(|error| BlobError::Storage(error.to_string()))?,
            );
        }
        for (name, value) in extra_headers {
            map.insert(
                HeaderName::from_bytes(name.as_bytes())
                    .map_err(|error| BlobError::Storage(error.to_string()))?,
                HeaderValue::from_str(value)
                    .map_err(|error| BlobError::Storage(error.to_string()))?,
            );
        }
        map.insert(
            AUTHORIZATION,
            HeaderValue::from_str(&signed.authorization)
                .map_err(|error| BlobError::Storage(error.to_string()))?,
        );
        Ok(map)
    }

    async fn send_cancellable(
        &self,
        request: reqwest_mcp::RequestBuilder,
        cancel: &CancellationToken,
    ) -> Result<reqwest_mcp::Response, BlobError> {
        if cancel.is_cancelled() {
            return Err(BlobError::Cancelled("S3 request was cancelled".into()));
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(BlobError::Cancelled("S3 request was cancelled".into())),
            result = request.send() => result.map_err(map_reqwest_error),
        }
    }
}

fn map_reqwest_error(error: reqwest_mcp::Error) -> BlobError {
    if error.is_connect() || error.is_timeout() || error.is_request() {
        BlobError::Unavailable(format!("S3 storage request failed: {error}"))
    } else {
        BlobError::Storage(format!("S3 storage error: {error}"))
    }
}

fn map_http_status(status: StatusCode, operation: &str) -> BlobError {
    match status {
        StatusCode::NOT_FOUND => BlobError::Missing(format!("S3 {operation}: object not found")),
        StatusCode::TOO_MANY_REQUESTS | StatusCode::REQUEST_TIMEOUT => BlobError::Unavailable(
            format!("S3 {operation} temporarily unavailable (HTTP {status})"),
        ),
        status if status.is_server_error() => {
            BlobError::Unavailable(format!("S3 {operation} server error (HTTP {status})"))
        }
        status => BlobError::Storage(format!("S3 {operation} failed (HTTP {status})")),
    }
}

fn parse_content_length(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(CONTENT_LENGTH)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()
}

fn parse_content_range_total(headers: &HeaderMap) -> Option<u64> {
    let raw = headers.get(CONTENT_RANGE)?.to_str().ok()?.trim();
    let (_, total) = raw.rsplit_once('/')?;
    if total == "*" {
        return None;
    }
    total.parse().ok()
}

async fn hash_file(
    file: &mut tokio::fs::File,
    max_bytes: u64,
    cancel: &CancellationToken,
) -> Result<(u64, String), BlobError> {
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    let mut buffer = vec![0u8; STREAM_CHUNK_BYTES];
    loop {
        if cancel.is_cancelled() {
            return Err(BlobError::Cancelled("S3 upload was cancelled".into()));
        }
        let read = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                return Err(BlobError::Cancelled("S3 upload was cancelled".into()));
            }
            result = file.read(&mut buffer) => {
                result.map_err(|error| BlobError::Storage(error.to_string()))?
            }
        };
        if read == 0 {
            break;
        }
        total = total
            .checked_add(read as u64)
            .ok_or_else(|| BlobError::Storage("blob file size overflow".into()))?;
        if total > max_bytes {
            return Err(BlobError::Storage(format!(
                "blob file exceeds maximum allowed size of {max_bytes} bytes"
            )));
        }
        hasher.update(&buffer[..read]);
    }
    file.seek(SeekFrom::Start(0))
        .await
        .map_err(|error| BlobError::Storage(error.to_string()))?;
    Ok((total, hex_lower(&hasher.finalize())))
}

#[async_trait::async_trait]
impl BlobStore for S3BlobStore {
    fn kind(&self) -> BlobKind {
        BlobKind::Remote
    }

    async fn put(
        &self,
        key: &str,
        source: BlobPutSource,
        cancel: &CancellationToken,
    ) -> Result<u64, BlobError> {
        if cancel.is_cancelled() {
            return Err(BlobError::Cancelled("S3 put was cancelled".into()));
        }
        let full_key = self.full_key(key)?;
        let canonical_uri = self.endpoint.canonical_uri_for_key(Some(&full_key));
        let url = self.endpoint.request_url(&canonical_uri, &[]);
        let (size, payload_sha256, body) = match source {
            BlobPutSource::Bytes(bytes) => {
                let size = bytes.len() as u64;
                let digest = sha256_hex(&bytes);
                (size, digest, Body::from(bytes))
            }
            BlobPutSource::File { path, max_bytes } => {
                let mut file = tokio::fs::File::open(&path)
                    .await
                    .map_err(|error| BlobError::Storage(error.to_string()))?;
                let metadata = file
                    .metadata()
                    .await
                    .map_err(|error| BlobError::Storage(error.to_string()))?;
                if !metadata.is_file() {
                    return Err(BlobError::Storage("source must be a regular file".into()));
                }
                if metadata.len() > max_bytes {
                    return Err(BlobError::Storage(format!(
                        "blob file exceeds maximum allowed size of {max_bytes} bytes"
                    )));
                }
                let (size, digest) = hash_file(&mut file, max_bytes, cancel).await?;
                let bounded = file.take(size);
                let stream = ReaderStream::with_capacity(bounded, STREAM_CHUNK_BYTES);
                (size, digest, Body::wrap_stream(stream))
            }
        };
        let mut headers = self.signed_headers("PUT", &canonical_uri, &[], &payload_sha256, &[])?;
        headers.insert(
            CONTENT_LENGTH,
            HeaderValue::from_str(&size.to_string())
                .map_err(|error| BlobError::Storage(error.to_string()))?,
        );
        let response = self
            .send_cancellable(
                self.client
                    .request(Method::PUT, &url)
                    .headers(headers)
                    .body(body),
                cancel,
            )
            .await?;
        if response.status().is_success() {
            Ok(size)
        } else {
            Err(map_http_status(response.status(), "PutObject"))
        }
    }

    async fn head(&self, key: &str, cancel: &CancellationToken) -> Result<BlobMeta, BlobError> {
        let full_key = self.full_key(key)?;
        let canonical_uri = self.endpoint.canonical_uri_for_key(Some(&full_key));
        let url = self.endpoint.request_url(&canonical_uri, &[]);
        let headers =
            self.signed_headers("HEAD", &canonical_uri, &[], EMPTY_PAYLOAD_SHA256, &[])?;
        let response = self
            .send_cancellable(
                self.client.request(Method::HEAD, &url).headers(headers),
                cancel,
            )
            .await?;
        if response.status().is_success() {
            let size = parse_content_length(response.headers()).ok_or_else(|| {
                BlobError::Storage("S3 HeadObject reply missing Content-Length".into())
            })?;
            Ok(BlobMeta { size })
        } else {
            Err(map_http_status(response.status(), "HeadObject"))
        }
    }

    async fn get_stream(
        &self,
        key: &str,
        cancel: &CancellationToken,
    ) -> Result<BlobStream, BlobError> {
        let full_key = self.full_key(key)?;
        let canonical_uri = self.endpoint.canonical_uri_for_key(Some(&full_key));
        let url = self.endpoint.request_url(&canonical_uri, &[]);
        let headers = self.signed_headers("GET", &canonical_uri, &[], EMPTY_PAYLOAD_SHA256, &[])?;
        let response = self
            .send_cancellable(
                self.client.request(Method::GET, &url).headers(headers),
                cancel,
            )
            .await?;
        if !response.status().is_success() {
            return Err(map_http_status(response.status(), "GetObject"));
        }
        let size = parse_content_length(response.headers()).unwrap_or(0);
        let cancel = cancel.clone();
        let stream = response
            .bytes_stream()
            .map_err(map_reqwest_error)
            .and_then(move |chunk| {
                let cancel = cancel.clone();
                async move {
                    if cancel.is_cancelled() {
                        Err(BlobError::Cancelled("S3 get stream was cancelled".into()))
                    } else {
                        Ok(chunk)
                    }
                }
            });
        Ok(BlobStream {
            size,
            stream: Box::pin(stream),
        })
    }

    async fn get_range(
        &self,
        key: &str,
        offset: u64,
        length: Option<u64>,
        cancel: &CancellationToken,
    ) -> Result<BlobRange, BlobError> {
        if length == Some(0) {
            let meta = self.head(key, cancel).await?;
            return Ok(BlobRange {
                bytes: Vec::new(),
                total_bytes: meta.size,
            });
        }
        let full_key = self.full_key(key)?;
        let canonical_uri = self.endpoint.canonical_uri_for_key(Some(&full_key));
        let url = self.endpoint.request_url(&canonical_uri, &[]);
        let range_value = match length {
            Some(length) => format!("bytes={offset}-{}", offset.saturating_add(length - 1)),
            None => format!("bytes={offset}-"),
        };
        let extra = [(RANGE.as_str(), range_value.as_str())];
        let headers =
            self.signed_headers("GET", &canonical_uri, &[], EMPTY_PAYLOAD_SHA256, &extra)?;
        let mut response = self
            .send_cancellable(
                self.client.request(Method::GET, &url).headers(headers),
                cancel,
            )
            .await?;
        let status = response.status();
        if status == StatusCode::RANGE_NOT_SATISFIABLE {
            let total_bytes = match parse_content_range_total(response.headers()) {
                Some(total) => total,
                None => self.head(key, cancel).await?.size,
            };
            if offset >= total_bytes {
                return Ok(BlobRange {
                    bytes: Vec::new(),
                    total_bytes,
                });
            }
            return Err(BlobError::Storage(format!(
                "S3 GetObject range {range_value} rejected for {total_bytes}-byte object"
            )));
        }
        if status != StatusCode::PARTIAL_CONTENT && status != StatusCode::OK {
            return Err(map_http_status(status, "GetObject"));
        }
        let content_length = parse_content_length(response.headers());
        let range_total = parse_content_range_total(response.headers());
        let mut bytes = Vec::with_capacity(
            length
                .or(content_length)
                .map(|n| n.min(4 * 1024 * 1024) as usize)
                .unwrap_or(0),
        );
        if status == StatusCode::OK {
            let mut seen = 0u64;
            let end_offset = length.map(|limit| offset.saturating_add(limit));
            loop {
                let next = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        return Err(BlobError::Cancelled("S3 get range was cancelled".into()));
                    }
                    chunk = response.chunk() => chunk.map_err(map_reqwest_error)?,
                };
                let Some(chunk) = next else {
                    break;
                };
                let chunk_start = seen;
                let chunk_end = seen.saturating_add(chunk.len() as u64);
                seen = chunk_end;
                let slice_start = offset.max(chunk_start);
                let slice_end = match end_offset {
                    Some(end) => end.min(chunk_end),
                    None => chunk_end,
                };
                if slice_start < slice_end {
                    let from = (slice_start - chunk_start) as usize;
                    let to = (slice_end - chunk_start) as usize;
                    bytes.extend_from_slice(&chunk[from..to]);
                }
                if let Some(end) = end_offset
                    && seen >= end
                    && content_length.is_some()
                {
                    break;
                }
            }
            let total_bytes = content_length.unwrap_or(seen);
            return Ok(BlobRange { bytes, total_bytes });
        }
        loop {
            let next = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    return Err(BlobError::Cancelled("S3 get range was cancelled".into()));
                }
                chunk = response.chunk() => chunk.map_err(map_reqwest_error)?,
            };
            let Some(chunk) = next else {
                break;
            };
            if let Some(limit) = length {
                let remaining = limit.saturating_sub(bytes.len() as u64) as usize;
                if remaining == 0 {
                    break;
                }
                bytes.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
                if bytes.len() as u64 >= limit {
                    break;
                }
            } else {
                bytes.extend_from_slice(&chunk);
            }
        }
        let total_bytes = range_total
            .or_else(|| content_length.map(|len| offset.saturating_add(len)))
            .unwrap_or(offset.saturating_add(bytes.len() as u64));
        Ok(BlobRange { bytes, total_bytes })
    }

    async fn delete(&self, key: &str, cancel: &CancellationToken) -> Result<(), BlobError> {
        let full_key = self.full_key(key)?;
        let canonical_uri = self.endpoint.canonical_uri_for_key(Some(&full_key));
        let url = self.endpoint.request_url(&canonical_uri, &[]);
        let headers =
            self.signed_headers("DELETE", &canonical_uri, &[], EMPTY_PAYLOAD_SHA256, &[])?;
        let response = self
            .send_cancellable(
                self.client.request(Method::DELETE, &url).headers(headers),
                cancel,
            )
            .await?;
        if response.status().is_success() || response.status() == StatusCode::NOT_FOUND {
            Ok(())
        } else {
            Err(map_http_status(response.status(), "DeleteObject"))
        }
    }

    async fn list(
        &self,
        prefix: &str,
        cursor: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<BlobListPage, BlobError> {
        let full_prefix = self.full_prefix(prefix)?;
        let canonical_uri = self.endpoint.canonical_uri_for_key(None);
        let mut query = vec![("list-type".into(), "2".into())];
        if !full_prefix.is_empty() {
            query.push(("prefix".into(), full_prefix));
        }
        if let Some(token) = cursor {
            query.push(("continuation-token".into(), token.to_owned()));
        }
        let url = self.endpoint.request_url(&canonical_uri, &query);
        let headers =
            self.signed_headers("GET", &canonical_uri, &query, EMPTY_PAYLOAD_SHA256, &[])?;
        let response = self
            .send_cancellable(
                self.client.request(Method::GET, &url).headers(headers),
                cancel,
            )
            .await?;
        if !response.status().is_success() {
            return Err(map_http_status(response.status(), "ListObjectsV2"));
        }
        let body = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(BlobError::Cancelled("S3 list was cancelled".into())),
            text = response.text() => text.map_err(map_reqwest_error)?,
        };
        let parsed = parse_list_objects_v2(&body)?;
        let keys = parsed
            .keys
            .into_iter()
            .filter_map(|key| {
                key.strip_prefix(&self.key_prefix)
                    .filter(|relative| !relative.is_empty())
                    .map(str::to_owned)
            })
            .collect();
        Ok(BlobListPage {
            keys,
            next_cursor: parsed.next_continuation_token,
        })
    }

    async fn delete_prefix(
        &self,
        prefix: &str,
        cancel: &CancellationToken,
    ) -> Result<(), BlobError> {
        let trimmed = prefix.trim_end_matches('/');
        if !valid_blob_key(trimmed) {
            return Err(BlobError::Storage(format!(
                "invalid blob delete prefix: {prefix:?}"
            )));
        }
        if !prefix.ends_with('/') {
            self.delete(trimmed, cancel).await?;
        }
        let nested_prefix = format!("{trimmed}/");
        let mut cursor = None;
        loop {
            let page = self.list(&nested_prefix, cursor.as_deref(), cancel).await?;
            for key in page.keys {
                self.delete(&key, cancel).await?;
            }
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => return Ok(()),
            }
        }
    }
}

struct ParsedListObjects {
    keys: Vec<String>,
    next_continuation_token: Option<String>,
}

fn parse_list_objects_v2(xml: &str) -> Result<ParsedListObjects, BlobError> {
    let mut keys = Vec::new();
    let mut cursor = xml;
    while let Some(start) = find_open_tag(cursor, "Contents") {
        let after_start = &cursor[start..];
        let Some(end) = after_start.find("</Contents>") else {
            return Err(BlobError::Storage(
                "malformed S3 ListObjectsV2 XML: unclosed Contents element".into(),
            ));
        };
        let block = &after_start[..end];
        if let Some(raw_key) = extract_tag_text(block, "Key") {
            keys.push(unescape_xml(&raw_key));
        }
        cursor = &after_start[end + "</Contents>".len()..];
    }
    let truncated = extract_tag_text(xml, "IsTruncated")
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("true"));
    let next_continuation_token = if truncated {
        let token = extract_tag_text(xml, "NextContinuationToken")
            .map(|value| unescape_xml(&value))
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                BlobError::Storage(
                    "malformed S3 ListObjectsV2 XML: truncated page missing NextContinuationToken"
                        .into(),
                )
            })?;
        Some(token)
    } else {
        None
    };
    Ok(ParsedListObjects {
        keys,
        next_continuation_token,
    })
}

fn find_open_tag(xml: &str, name: &str) -> Option<usize> {
    let mut offset = 0;
    let needle = format!("<{name}");
    while let Some(pos) = xml[offset..].find(&needle) {
        let start = offset + pos;
        let rest = &xml[start + needle.len()..];
        let mut chars = rest.chars();
        match chars.next() {
            Some('>') => return Some(start + needle.len() + 1),
            Some(ch) if ch.is_ascii_whitespace() => {
                let close = rest.find('>')?;
                return Some(start + needle.len() + close + 1);
            }
            _ => offset = start + needle.len(),
        }
    }
    None
}

fn extract_tag_text(xml: &str, name: &str) -> Option<String> {
    let start = find_open_tag(xml, name)?;
    let close = format!("</{name}>");
    let end = xml[start..].find(&close)?;
    Some(xml[start..start + end].to_owned())
}

fn unescape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            let entity = &after[..semi];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                entity if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                entity if entity.starts_with('#') => {
                    entity[1..].parse::<u32>().ok().and_then(char::from_u32)
                }
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_list_objects_v2_xml_with_entities_and_pagination() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <Name>bucket</Name>
  <Prefix>dim/session-files/</Prefix>
  <IsTruncated>true</IsTruncated>
  <NextContinuationToken>tok&amp;1</NextContinuationToken>
  <Contents>
    <Key>dim/session-files/file-1</Key>
    <Size>12</Size>
  </Contents>
  <Contents>
    <Key>dim/session-files/a&amp;b&lt;c&gt;&#x20;d</Key>
    <Size>3</Size>
  </Contents>
</ListBucketResult>"#;
        let parsed = parse_list_objects_v2(xml).unwrap();
        assert_eq!(
            parsed.keys,
            vec!["dim/session-files/file-1", "dim/session-files/a&b<c> d"]
        );
        assert_eq!(parsed.next_continuation_token.as_deref(), Some("tok&1"));
    }

    #[test]
    fn endpoint_target_supports_path_style_and_virtual_hosted_style() {
        let base = S3BlobStoreConfig {
            bucket: "my-bucket".into(),
            region: "us-west-2".into(),
            endpoint_url: Some("http://127.0.0.1:9000/s3".into()),
            key_prefix: Some("dim".into()),
            force_path_style: true,
            credentials: S3CredentialsSource::Static(S3Credentials {
                access_key_id: "k".into(),
                secret_access_key: "s".into(),
                session_token: None,
            }),
        };
        let target = EndpointTarget::from_config(&base).unwrap();
        assert_eq!(target.host_header, "127.0.0.1:9000");
        assert_eq!(
            target.canonical_uri_for_key(Some("dim/session-files/id")),
            "/s3/my-bucket/dim/session-files/id"
        );
        assert_eq!(target.canonical_uri_for_key(None), "/s3/my-bucket");

        let aws = S3BlobStoreConfig {
            endpoint_url: None,
            force_path_style: false,
            ..base.clone()
        };
        let aws_target = EndpointTarget::from_config(&aws).unwrap();
        assert_eq!(
            aws_target.host_header,
            "my-bucket.s3.us-west-2.amazonaws.com"
        );
        assert_eq!(
            aws_target.canonical_uri_for_key(Some("dim/session-files/id")),
            "/dim/session-files/id"
        );
        assert_eq!(aws_target.canonical_uri_for_key(None), "/");

        let ip_vhost = S3BlobStoreConfig {
            force_path_style: false,
            ..base
        };
        assert!(EndpointTarget::from_config(&ip_vhost).is_err());
    }

    #[test]
    fn credentials_debug_redacts_secrets() {
        let creds = S3Credentials {
            access_key_id: "AKIA123".into(),
            secret_access_key: "super-secret-value".into(),
            session_token: Some("session-secret-token".into()),
        };
        let rendered = format!("{creds:?}");
        assert!(rendered.contains("AKIA123"));
        assert!(!rendered.contains("super-secret-value"));
        assert!(!rendered.contains("session-secret-token"));
    }
}
