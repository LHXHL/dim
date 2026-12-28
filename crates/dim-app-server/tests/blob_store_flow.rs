use axum::{
    Router,
    body::Bytes,
    extract::{Path as AxumPath, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::any,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use dim_agent_aimux::{AimuxModels, config::ModelConfigFile};
use dim_agent_capabilities::{
    defaults,
    host::{
        HostFuture, ModelChunk, ModelConnection, ModelDriver, ModelStopReason, ModelStream,
        SessionFileErrorCode, SessionFiles,
    },
    workspace_tools::WorkspaceToolsConfig,
};
use dim_agent_runtime::{AgentBuilder, AgentConfig, SessionLines, testing::chain_events};
use dim_agent_types::{
    ContentBlock, EventKind, ImageSource, ImageSourceType, MessageContent, MessagePart,
    ModelRequest, ToolCall,
};
use dim_app_server::{
    RunningServer, ServerConfig, serve,
    storage::{
        BlobError, BlobPutSource, BlobStore, BlobStoreConfig, S3BlobStore, S3BlobStoreConfig,
        S3Credentials, S3CredentialsSource,
    },
};
use futures_util::TryStreamExt;
use ring::hmac;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, UnixStream},
};
use tokio_util::sync::CancellationToken;

type PutHold = (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>);

struct MockS3State {
    bucket: String,
    region: String,
    access_key_id: String,
    secret_access_key: String,
    session_token: Option<String>,
    objects: Mutex<BTreeMap<String, Vec<u8>>>,
    max_list_keys: AtomicUsize,
    verified_requests: AtomicUsize,
    forced_status: Mutex<Option<StatusCode>>,
    put_hold: Mutex<Option<PutHold>>,
    delete_attempts: AtomicUsize,
    fail_delete_after: Mutex<Option<(usize, StatusCode)>>,
}

struct MockS3Server {
    endpoint_url: String,
    state: Arc<MockS3State>,
    shutdown: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

impl MockS3Server {
    async fn start(bucket: &str, region: &str, credentials: S3Credentials) -> Self {
        let state = Arc::new(MockS3State {
            bucket: bucket.to_owned(),
            region: region.to_owned(),
            access_key_id: credentials.access_key_id,
            secret_access_key: credentials.secret_access_key,
            session_token: credentials.session_token,
            objects: Mutex::new(BTreeMap::new()),
            max_list_keys: AtomicUsize::new(1000),
            verified_requests: AtomicUsize::new(0),
            forced_status: Mutex::new(None),
            put_hold: Mutex::new(None),
            delete_attempts: AtomicUsize::new(0),
            fail_delete_after: Mutex::new(None),
        });
        let router = Router::new()
            .route("/{bucket}", any(handle_bucket))
            .route("/{bucket}/{*key}", any(handle_object))
            .with_state(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let shutdown = CancellationToken::new();
        let stop = shutdown.clone();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move { stop.cancelled().await })
                .await;
        });
        Self {
            endpoint_url: format!("http://{addr}"),
            state,
            shutdown,
            task,
        }
    }

    fn keys(&self) -> Vec<String> {
        self.state.objects.lock().unwrap().keys().cloned().collect()
    }

    fn put_raw(&self, key: impl Into<String>, value: Vec<u8>) {
        self.state.objects.lock().unwrap().insert(key.into(), value);
    }

    fn remove_raw(&self, key: &str) -> Option<Vec<u8>> {
        self.state.objects.lock().unwrap().remove(key)
    }

    fn verified_requests(&self) -> usize {
        self.state.verified_requests.load(Ordering::Acquire)
    }

    async fn stop(self) {
        self.shutdown.cancel();
        let _ = self.task.await;
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex_lower(&Sha256::digest(bytes))
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let signing_key = hmac::Key::new(hmac::HMAC_SHA256, key);
    hmac::sign(&signing_key, data).as_ref().try_into().unwrap()
}

fn uri_encode(input: &str, encode_slash: bool) -> String {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(input.len());
    for &byte in input.as_bytes() {
        let unreserved = byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'_' | b'.' | b'~')
            || (!encode_slash && byte == b'/');
        if unreserved {
            encoded.push(byte as char);
        } else {
            encoded.push('%');
            encoded.push(DIGITS[(byte >> 4) as usize] as char);
            encoded.push(DIGITS[(byte & 0x0f) as usize] as char);
        }
    }
    encoded
}

fn verify_sigv4(
    state: &MockS3State,
    method: &Method,
    uri: &axum::http::Uri,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<(), StatusCode> {
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .ok_or(StatusCode::FORBIDDEN)?;
    let rest = auth
        .strip_prefix("AWS4-HMAC-SHA256 ")
        .ok_or(StatusCode::FORBIDDEN)?;
    let mut credential = None;
    let mut signed_headers = None;
    let mut signature = None;
    for part in rest.split(',') {
        let part = part.trim();
        if let Some(value) = part.strip_prefix("Credential=") {
            credential = Some(value);
        } else if let Some(value) = part.strip_prefix("SignedHeaders=") {
            signed_headers = Some(value);
        } else if let Some(value) = part.strip_prefix("Signature=") {
            signature = Some(value);
        }
    }
    let (Some(credential), Some(signed_headers), Some(signature)) =
        (credential, signed_headers, signature)
    else {
        return Err(StatusCode::FORBIDDEN);
    };
    let cred_parts: Vec<&str> = credential.split('/').collect();
    if cred_parts.len() != 5
        || cred_parts[0] != state.access_key_id
        || cred_parts[2] != state.region
        || cred_parts[3] != "s3"
        || cred_parts[4] != "aws4_request"
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let date_stamp = cred_parts[1];
    let amz_date = headers
        .get("x-amz-date")
        .and_then(|v| v.to_str().ok())
        .ok_or(StatusCode::FORBIDDEN)?;
    if !amz_date.starts_with(date_stamp) {
        return Err(StatusCode::FORBIDDEN);
    }
    let payload_hash = headers
        .get("x-amz-content-sha256")
        .and_then(|v| v.to_str().ok())
        .ok_or(StatusCode::FORBIDDEN)?;
    if payload_hash != sha256_hex(body) {
        return Err(StatusCode::FORBIDDEN);
    }
    let actual_token = headers
        .get("x-amz-security-token")
        .and_then(|v| v.to_str().ok());
    if actual_token != state.session_token.as_deref() {
        return Err(StatusCode::FORBIDDEN);
    }

    let mut canonical_headers = String::new();
    for name in signed_headers.split(';') {
        let value = headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .ok_or(StatusCode::FORBIDDEN)?;
        canonical_headers.push_str(name);
        canonical_headers.push(':');
        canonical_headers.push_str(value.trim());
        canonical_headers.push('\n');
    }

    let mut query_pairs: Vec<(String, String)> = uri
        .query()
        .map(|q| {
            url::form_urlencoded::parse(q.as_bytes())
                .map(|(k, v)| (uri_encode(&k, true), uri_encode(&v, true)))
                .collect()
        })
        .unwrap_or_default();
    query_pairs.sort();
    let canonical_query = query_pairs
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");

    let canonical_request = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        method.as_str(),
        uri.path(),
        canonical_query,
        canonical_headers,
        signed_headers,
        payload_hash
    );
    let scope = format!("{date_stamp}/{}/s3/aws4_request", state.region);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );
    let mut secret = Vec::with_capacity(4 + state.secret_access_key.len());
    secret.extend_from_slice(b"AWS4");
    secret.extend_from_slice(state.secret_access_key.as_bytes());
    let k_date = hmac_sha256(&secret, date_stamp.as_bytes());
    let k_region = hmac_sha256(&k_date, state.region.as_bytes());
    let k_service = hmac_sha256(&k_region, b"s3");
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let expected = hex_lower(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));
    if expected != signature {
        return Err(StatusCode::FORBIDDEN);
    }
    state.verified_requests.fetch_add(1, Ordering::AcqRel);
    Ok(())
}

fn escape_xml(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

async fn handle_bucket(
    State(state): State<Arc<MockS3State>>,
    AxumPath(bucket): AxumPath<String>,
    request: Request,
) -> Response {
    let method = request.method().clone();
    let uri = request.uri().clone();
    let headers = request.headers().clone();
    let body = axum::body::to_bytes(request.into_body(), 100 * 1024 * 1024)
        .await
        .unwrap_or_default();
    if let Some(status) = *state.forced_status.lock().unwrap() {
        return status.into_response();
    }
    if verify_sigv4(&state, &method, &uri, &headers, &body).is_err() {
        return StatusCode::FORBIDDEN.into_response();
    }
    if bucket != state.bucket {
        return StatusCode::NOT_FOUND.into_response();
    }
    if method != Method::GET {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let query: BTreeMap<String, String> = uri
        .query()
        .map(|q| {
            url::form_urlencoded::parse(q.as_bytes())
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect()
        })
        .unwrap_or_default();
    if query.get("list-type").map(String::as_str) != Some("2") {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let prefix = query.get("prefix").map(String::as_str).unwrap_or("");
    let start_after = query.get("continuation-token").map(String::as_str);
    let max_keys = state.max_list_keys.load(Ordering::Acquire).max(1);
    let matching: Vec<(String, usize)> = state
        .objects
        .lock()
        .unwrap()
        .iter()
        .filter(|(key, _)| {
            key.starts_with(prefix) && start_after.is_none_or(|cursor| key.as_str() > cursor)
        })
        .map(|(key, bytes)| (key.clone(), bytes.len()))
        .collect();
    let end = max_keys.min(matching.len());
    let slice = &matching[..end];
    let truncated = end < matching.len();
    let mut xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Name>{}</Name><Prefix>{}</Prefix><IsTruncated>{}</IsTruncated>",
        escape_xml(&bucket),
        escape_xml(prefix),
        if truncated { "true" } else { "false" }
    );
    if truncated && let Some((last_key, _)) = slice.last() {
        xml.push_str(&format!(
            "<NextContinuationToken>{}</NextContinuationToken>",
            escape_xml(last_key)
        ));
    }
    for (key, size) in slice {
        xml.push_str(&format!(
            "<Contents><Key>{}</Key><Size>{size}</Size></Contents>",
            escape_xml(key)
        ));
    }
    xml.push_str("</ListBucketResult>");
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/xml"),
        )],
        xml,
    )
        .into_response()
}

fn parse_byte_range(raw: &str, total: usize) -> Result<Option<(usize, usize)>, ()> {
    let spec = raw.strip_prefix("bytes=").ok_or(())?;
    let (start_str, end_str) = spec.split_once('-').ok_or(())?;
    let start: usize = start_str.parse().map_err(|_| ())?;
    if total == 0 || start >= total {
        return Ok(None);
    }
    let end = if end_str.is_empty() {
        total - 1
    } else {
        end_str.parse::<usize>().map_err(|_| ())?.min(total - 1)
    };
    if end < start {
        return Err(());
    }
    Ok(Some((start, end)))
}

async fn handle_object(
    State(state): State<Arc<MockS3State>>,
    AxumPath((bucket, key)): AxumPath<(String, String)>,
    request: Request,
) -> Response {
    let method = request.method().clone();
    let uri = request.uri().clone();
    let headers = request.headers().clone();
    let body = axum::body::to_bytes(request.into_body(), 100 * 1024 * 1024)
        .await
        .unwrap_or_default();
    if let Some(status) = *state.forced_status.lock().unwrap() {
        return status.into_response();
    }
    if verify_sigv4(&state, &method, &uri, &headers, &body).is_err() {
        return StatusCode::FORBIDDEN.into_response();
    }
    if bucket != state.bucket {
        return StatusCode::NOT_FOUND.into_response();
    }
    let key = key.strip_prefix('/').unwrap_or(&key).to_owned();
    match method {
        Method::PUT => {
            let hold = state.put_hold.lock().unwrap().clone();
            if let Some((entered, release)) = hold {
                entered.notify_waiters();
                release.notified().await;
            }
            state.objects.lock().unwrap().insert(key, body.to_vec());
            StatusCode::OK.into_response()
        }
        Method::HEAD => {
            let objects = state.objects.lock().unwrap();
            let Some(data) = objects.get(&key) else {
                return StatusCode::NOT_FOUND.into_response();
            };
            let len = data.len();
            (
                StatusCode::OK,
                [(
                    header::CONTENT_LENGTH,
                    HeaderValue::from_str(&len.to_string()).unwrap(),
                )],
            )
                .into_response()
        }
        Method::GET => {
            let data = {
                let objects = state.objects.lock().unwrap();
                let Some(data) = objects.get(&key) else {
                    return StatusCode::NOT_FOUND.into_response();
                };
                data.clone()
            };
            if let Some(range_header) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
                match parse_byte_range(range_header, data.len()) {
                    Ok(Some((start, end))) => {
                        let slice = data[start..=end].to_vec();
                        let content_range = format!("bytes {start}-{end}/{}", data.len());
                        return (
                            StatusCode::PARTIAL_CONTENT,
                            [
                                (
                                    header::CONTENT_RANGE,
                                    HeaderValue::from_str(&content_range).unwrap(),
                                ),
                                (
                                    header::CONTENT_LENGTH,
                                    HeaderValue::from_str(&slice.len().to_string()).unwrap(),
                                ),
                            ],
                            Bytes::from(slice),
                        )
                            .into_response();
                    }
                    Ok(None) => {
                        let content_range = format!("bytes */{}", data.len());
                        return (
                            StatusCode::RANGE_NOT_SATISFIABLE,
                            [(
                                header::CONTENT_RANGE,
                                HeaderValue::from_str(&content_range).unwrap(),
                            )],
                        )
                            .into_response();
                    }
                    Err(()) => return StatusCode::BAD_REQUEST.into_response(),
                }
            }
            let len = data.len();
            (
                StatusCode::OK,
                [(
                    header::CONTENT_LENGTH,
                    HeaderValue::from_str(&len.to_string()).unwrap(),
                )],
                Bytes::from(data),
            )
                .into_response()
        }
        Method::DELETE => {
            let attempt = state.delete_attempts.fetch_add(1, Ordering::AcqRel) + 1;
            if let Some((allow_count, status)) = *state.fail_delete_after.lock().unwrap()
                && attempt > allow_count
            {
                return status.into_response();
            }
            state.objects.lock().unwrap().remove(&key);
            StatusCode::NO_CONTENT.into_response()
        }
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

fn s3_config(
    endpoint_url: &str,
    bucket: &str,
    region: &str,
    prefix: Option<&str>,
    credentials: S3Credentials,
) -> S3BlobStoreConfig {
    S3BlobStoreConfig {
        bucket: bucket.to_owned(),
        region: region.to_owned(),
        endpoint_url: Some(endpoint_url.to_owned()),
        key_prefix: prefix.map(str::to_owned),
        force_path_style: true,
        credentials: S3CredentialsSource::Static(credentials),
    }
}

fn test_credentials(with_token: bool) -> S3Credentials {
    S3Credentials {
        access_key_id: "AKIA_TEST_BLOB_KEY".into(),
        secret_access_key: "secret-test-blob-signing-key-value".into(),
        session_token: with_token.then(|| "test-session-token-123".into()),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s3_blob_store_contract_put_head_stream_range_list_delete_and_errors() {
    let creds = test_credentials(true);
    let mock = MockS3Server::start("dim-blobs", "us-east-1", creds.clone()).await;
    mock.state.max_list_keys.store(2, Ordering::Release);
    let store = S3BlobStore::from_config(&s3_config(
        &mock.endpoint_url,
        "dim-blobs",
        "us-east-1",
        Some("tenant/a"),
        creds,
    ))
    .unwrap();
    let cancel = CancellationToken::new();

    let size = store
        .put(
            "session-files/id-1",
            BlobPutSource::Bytes(b"hello world".to_vec()),
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(size, 11);
    assert_eq!(mock.keys(), vec!["tenant/a/session-files/id-1"]);

    let temp = tempfile::tempdir().unwrap();
    let file_path = temp.path().join("upload.bin");
    let file_payload: Vec<u8> = (0..150_000).map(|i| (i % 251) as u8).collect();
    std::fs::write(&file_path, &file_payload).unwrap();
    let uploaded = store
        .put(
            "exec-output/s1/task-1.log",
            BlobPutSource::File {
                path: file_path,
                max_bytes: 1024 * 1024,
            },
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(uploaded, file_payload.len() as u64);

    assert_eq!(
        store
            .head("session-files/id-1", &cancel)
            .await
            .unwrap()
            .size,
        11
    );
    assert!(matches!(
        store.head("session-files/missing", &cancel).await,
        Err(BlobError::Missing(_))
    ));

    let stream = store
        .get_stream("exec-output/s1/task-1.log", &cancel)
        .await
        .unwrap();
    assert_eq!(stream.size, file_payload.len() as u64);
    let chunks: Vec<bytes::Bytes> = stream.stream.try_collect().await.unwrap();
    let collected: Vec<u8> = chunks.into_iter().flat_map(|c| c.to_vec()).collect();
    assert_eq!(collected, file_payload);

    let mid = store
        .get_range("session-files/id-1", 6, Some(5), &cancel)
        .await
        .unwrap();
    assert_eq!(mid.bytes, b"world");
    assert_eq!(mid.total_bytes, 11);

    let eof = store
        .get_range("session-files/id-1", 11, Some(10), &cancel)
        .await
        .unwrap();
    assert!(eof.bytes.is_empty());
    assert_eq!(eof.total_bytes, 11);

    store
        .put("session-files/empty", BlobPutSource::Bytes(vec![]), &cancel)
        .await
        .unwrap();
    let empty_range = store
        .get_range("session-files/empty", 0, Some(64), &cancel)
        .await
        .unwrap();
    assert!(empty_range.bytes.is_empty());
    assert_eq!(empty_range.total_bytes, 0);

    for name in ["id-2", "id-3", "id-4"] {
        store
            .put(
                &format!("session-files/{name}"),
                BlobPutSource::Bytes(name.as_bytes().to_vec()),
                &cancel,
            )
            .await
            .unwrap();
    }
    let mut listed = Vec::new();
    let mut cursor = None;
    let mut pages = 0;
    loop {
        let page = store
            .list("session-files/", cursor.as_deref(), &cancel)
            .await
            .unwrap();
        pages += 1;
        listed.extend(page.keys);
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    assert!(pages >= 3, "expected paginated ListObjectsV2, got {pages}");
    listed.sort();
    assert_eq!(
        listed,
        vec![
            "session-files/empty",
            "session-files/id-1",
            "session-files/id-2",
            "session-files/id-3",
            "session-files/id-4",
        ]
    );

    store
        .delete("session-files/missing-idempotent", &cancel)
        .await
        .unwrap();
    store
        .delete_prefix("session-files/", &cancel)
        .await
        .unwrap();
    assert_eq!(mock.keys(), vec!["tenant/a/exec-output/s1/task-1.log"]);

    *mock.state.forced_status.lock().unwrap() = Some(StatusCode::SERVICE_UNAVAILABLE);
    assert!(matches!(
        store.head("exec-output/s1/task-1.log", &cancel).await,
        Err(BlobError::Unavailable(_))
    ));
    *mock.state.forced_status.lock().unwrap() = Some(StatusCode::FORBIDDEN);
    assert!(matches!(
        store.head("exec-output/s1/task-1.log", &cancel).await,
        Err(BlobError::Storage(_))
    ));
    *mock.state.forced_status.lock().unwrap() = None;

    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(matches!(
        store.head("exec-output/s1/task-1.log", &cancelled).await,
        Err(BlobError::Cancelled(_))
    ));
    assert!(mock.verified_requests() > 10);

    mock.stop().await;
    assert!(matches!(
        store.head("exec-output/s1/task-1.log", &cancel).await,
        Err(BlobError::Unavailable(_))
    ));
}

#[cfg(unix)]
#[test]
fn s3_credentials_file_enforces_0600_hygiene_and_rejects_symlinks() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let dir = tempfile::tempdir().unwrap();
    let creds_file = dir.path().join("s3-creds.json");
    std::fs::write(
        &creds_file,
        r#"{"accessKeyId":"AKIA_FILE","secretAccessKey":"SECRET_FILE"}"#,
    )
    .unwrap();
    std::fs::set_permissions(&creds_file, std::fs::Permissions::from_mode(0o644)).unwrap();

    let make_cfg = |path: PathBuf| S3BlobStoreConfig {
        bucket: "bucket".into(),
        region: "us-east-1".into(),
        endpoint_url: Some("http://127.0.0.1:9000".into()),
        key_prefix: None,
        force_path_style: true,
        credentials: S3CredentialsSource::File(path),
    };

    let insecure = S3BlobStore::from_config(&make_cfg(creds_file.clone()))
        .err()
        .unwrap();
    assert!(insecure.contains("insecure permissions"), "{insecure}");

    std::fs::set_permissions(&creds_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(S3BlobStore::from_config(&make_cfg(creds_file.clone())).is_ok());

    let link = dir.path().join("link.json");
    symlink(&creds_file, &link).unwrap();
    let symlink_err = S3BlobStore::from_config(&make_cfg(link)).err().unwrap();
    assert!(symlink_err.contains("symlink"), "{symlink_err}");

    let dir_err = S3BlobStore::from_config(&make_cfg(dir.path().to_path_buf()))
        .err()
        .unwrap();
    assert!(dir_err.contains("regular file"), "{dir_err}");
}

#[cfg(unix)]
type CapturedRequests = Arc<Mutex<Vec<Arc<ModelRequest>>>>;

#[cfg(unix)]
struct ScriptedCapturingModel {
    turns: Mutex<VecDeque<Vec<ToolCall>>>,
    seen: CapturedRequests,
}

#[cfg(unix)]
impl ScriptedCapturingModel {
    fn new(turns: Vec<Vec<ToolCall>>) -> (Arc<Self>, CapturedRequests) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let driver = Arc::new(Self {
            turns: Mutex::new(turns.into()),
            seen: seen.clone(),
        });
        (driver, seen)
    }
}

#[cfg(unix)]
impl ModelDriver for ScriptedCapturingModel {
    fn invoke(
        &self,
        request: Arc<ModelRequest>,
        _connection: ModelConnection,
        _cancel: CancellationToken,
    ) -> HostFuture<'_, ModelStream> {
        self.seen.lock().unwrap().push(request);
        let calls = self.turns.lock().unwrap().pop_front().unwrap_or_default();
        Box::pin(async move {
            let message_id = uuid::Uuid::new_v4().to_string();
            let mut chunks = vec![Ok(ModelChunk::MessageStart {
                message_id: message_id.clone(),
            })];
            if calls.is_empty() {
                chunks.push(Ok(ModelChunk::Text("acknowledged".into())));
                chunks.push(Ok(ModelChunk::TextEnd));
                chunks.push(Ok(ModelChunk::MessageStop {
                    message_id,
                    reason: ModelStopReason::EndTurn,
                }));
            } else {
                for call in calls {
                    chunks.push(Ok(ModelChunk::ToolStart {
                        id: call.id.clone(),
                        name: call.name.clone(),
                    }));
                    chunks.push(Ok(ModelChunk::ToolUse(call)));
                }
                chunks.push(Ok(ModelChunk::MessageStop {
                    message_id,
                    reason: ModelStopReason::ToolUse,
                }));
            }
            Ok(Box::pin(futures_util::stream::iter(chunks)) as ModelStream)
        })
    }
}

#[cfg(unix)]
struct UnixClient {
    stream: BufReader<UnixStream>,
    id: u64,
}

#[cfg(unix)]
impl UnixClient {
    async fn connect(server: &RunningServer) -> Self {
        let stream = UnixStream::connect(server.unix_path.as_ref().unwrap())
            .await
            .unwrap();
        let mut client = Self {
            stream: BufReader::new(stream),
            id: 0,
        };
        let hello = client
            .rpc(
                "hello",
                json!({"protocolVersion": 3, "clientKind": "other"}),
            )
            .await;
        assert_eq!(hello["result"]["protocolVersion"], 3, "{hello}");
        client
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let request = json!({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params});
        self.stream
            .get_mut()
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let mut line = String::new();
                assert_ne!(self.stream.read_line(&mut line).await.unwrap(), 0);
                let value: Value = serde_json::from_str(&line).unwrap();
                if value["id"] == self.id {
                    return value;
                }
            }
        })
        .await
        .expect("rpc response deadline")
    }
}

#[cfg(unix)]
fn png_crc32(chunk_type: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in chunk_type.iter().chain(data.iter()) {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

#[cfg(unix)]
fn png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    out.extend_from_slice(&png_crc32(chunk_type, data).to_be_bytes());
}

#[cfg(unix)]
fn tiny_png() -> Vec<u8> {
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write;

    let mut out = Vec::from(&b"\x89PNG\r\n\x1a\n"[..]);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&2u32.to_be_bytes());
    ihdr.extend_from_slice(&2u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    png_chunk(&mut out, b"IHDR", &ihdr);
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    for _ in 0..2 {
        encoder
            .write_all(&[0, 0x22, 0x88, 0xcc, 0x22, 0x88, 0xcc])
            .unwrap();
    }
    let idat = encoder.finish().unwrap();
    png_chunk(&mut out, b"IDAT", &idat);
    png_chunk(&mut out, b"IEND", &[]);
    out
}

#[cfg(unix)]
fn test_models() -> Arc<AimuxModels> {
    let model = json!({
        "id": "scripted",
        "contextWindow": 128000,
        "maxOutputTokens": 4096,
        "config": {"maxTokens": 64}
    });
    Arc::new(
        AimuxModels::from_config(
            serde_json::from_value::<ModelConfigFile>(json!({
                "defaultModel": {"providerId": "local", "modelId": "scripted"},
                "providers": [{
                    "id": "local",
                    "kind": "openai-compatible",
                    "baseUrl": "http://127.0.0.1:1/v1",
                    "models": [model]
                }]
            }))
            .unwrap(),
        )
        .unwrap(),
    )
}

#[cfg(unix)]
async fn launch_s3_server(
    local_home: &Path,
    work_dir: &Path,
    database_path: Option<PathBuf>,
    postgres_url_file: Option<PathBuf>,
    blob_store: BlobStoreConfig,
    model: Arc<dyn ModelDriver>,
) -> RunningServer {
    let output_root = local_home.join("command-output");
    let platform_home = local_home.join("platform");
    std::fs::create_dir_all(&output_root).unwrap();
    std::fs::create_dir_all(&platform_home).unwrap();
    let mut builder = AgentBuilder::new(AgentConfig::default());
    defaults::install_local_execution(
        &mut builder,
        dim_agent_capabilities::model_provider::ModelProviderPlugin::new,
        WorkspaceToolsConfig {
            boundary: None,
            output_root: output_root.clone(),
        },
        dim_agent_capabilities::timeline_tree::BranchToolConfig::default(),
    );
    dim_app_server::permissions::rules::install(&mut builder);
    dim_app_server::permissions::session_grants::install(&mut builder);
    dim_agent_capabilities::permission::file_access::install(&mut builder);
    defaults::mock_model_hosts_with_model(&mut builder, Default::default(), model);
    let models = test_models();
    let default_model = models.default_model().clone();
    let mut config = ServerConfig {
        unix_path: Some(local_home.join("server.sock")),
        websocket_address: None,
        database_path: database_path.clone(),
        target_home: database_path.is_none().then(|| local_home.to_path_buf()),
        session_postgres_url_file: postgres_url_file,
        blob_store,
        output_root: Some(output_root),
        platform_home: Some(platform_home),
        model_catalog: Some(models),
        file_roots: vec![work_dir.to_path_buf(), local_home.to_path_buf()],
        ..Default::default()
    };
    config.session_defaults.cwd = work_dir.to_string_lossy().into_owned();
    config.session_defaults.model = dim_agent_types::ModelSelection {
        provider_id: default_model.provider_id,
        model_id: default_model.model_id,
        capability_snapshot: None,
        config: None,
        metadata: None,
    };
    config.session_defaults.permission_policy.preset =
        dim_agent_types::PermissionPreset::FullAccess;
    serve(builder, config).await.unwrap()
}

#[cfg(unix)]
async fn read_all_pages(
    client: &mut UnixClient,
    session_id: &str,
    task_id: &str,
    limit: u64,
) -> String {
    let mut cursor = 0u64;
    let mut out = String::new();
    loop {
        let reply = client
            .rpc(
                "session.exec.output.page",
                json!({
                    "sessionId": session_id,
                    "branchId": "main",
                    "taskId": task_id,
                    "cursor": cursor,
                    "limit": limit
                }),
            )
            .await;
        assert!(reply.get("error").is_none(), "{reply}");
        let result = &reply["result"];
        out.push_str(result["text"].as_str().unwrap());
        match result.get("nextCursor").and_then(Value::as_u64) {
            Some(next) => cursor = next,
            None => return out,
        }
    }
}

#[cfg(unix)]
async fn wait_for_idle(server: &RunningServer, session_id: &str) {
    let session = server.agent().unwrap().get_session(session_id).unwrap();
    session.idle("main").await.unwrap();
}

#[cfg(unix)]
async fn eventually(mut check: impl FnMut() -> bool) {
    for _ in 0..300 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("condition did not converge before timeout");
}

#[cfg(unix)]
fn extract_tool_call(id: &str, command: &str, title: &str, background: bool) -> ToolCall {
    let mut input = serde_json::Map::new();
    input.insert("command".into(), json!(command));
    input.insert("title".into(), json!(title));
    if background {
        input.insert("runInBackground".into(), json!(true));
        input.insert("timeoutMs".into(), json!(-1));
    }
    ToolCall {
        id: id.into(),
        name: "exec".into(),
        input,
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s3_backed_server_survives_local_home_wipe_and_cleans_up_on_delete() {
    use std::os::unix::fs::PermissionsExt;

    let creds = test_credentials(false);
    let mock = MockS3Server::start("dim-e2e", "us-west-2", creds.clone()).await;
    let blob_cfg = BlobStoreConfig::S3(s3_config(
        &mock.endpoint_url,
        "dim-e2e",
        "us-west-2",
        Some("e2e"),
        creds,
    ));

    let root_tmp = PathBuf::from("/tmp").join(format!("dim-blob-e2e-{}", uuid::Uuid::new_v4()));
    let db_dir = root_tmp.join("db");
    let work_dir = root_tmp.join("work");
    let local_home_1 = root_tmp.join("home-1");
    let local_home_2 = root_tmp.join("home-2");
    for dir in [&db_dir, &work_dir, &local_home_1] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let db_path = db_dir.canonicalize().unwrap().join("dimcode.sqlite");
    let work_dir = work_dir.canonicalize().unwrap();
    let local_home_1 = local_home_1.canonicalize().unwrap();

    let fg_script = "awk 'BEGIN { for (i = 0; i < 3600; i++) printf \"FG-LINE-%04d-é-😀\\n\", i }'";
    let bg_script = "awk 'BEGIN { for (i = 0; i < 400; i++) printf \"BG-LINE-%04d-ok\\n\", i }'";
    let (model_1, _) = ScriptedCapturingModel::new(vec![
        vec![
            extract_tool_call("call-fg", fg_script, "Oversized foreground spill", false),
            extract_tool_call("call-bg", bg_script, "Background spill", true),
        ],
        vec![],
    ]);

    let server_1 = launch_s3_server(
        &local_home_1,
        &work_dir,
        Some(db_path.clone()),
        None,
        blob_cfg.clone(),
        model_1,
    )
    .await;
    let mut client_1 = UnixClient::connect(&server_1).await;
    let created = client_1
        .rpc(
            "session.create",
            json!({
                "cwd": work_dir,
                "tools": ["exec"],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    assert!(created.get("error").is_none(), "{created}");
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();

    let text_payload = "persistent attachment body across host wipe";
    let put_reply = client_1
        .rpc(
            "attachment.put",
            json!({"sessionId": sid, "name": "notes.txt", "text": text_payload}),
        )
        .await;
    assert!(put_reply.get("error").is_none(), "{put_reply}");
    let text_file_id = put_reply["result"]["attachmentId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        put_reply["result"]["path"]
            .as_str()
            .unwrap()
            .starts_with("blob:session-files/")
    );

    let png_bytes = tiny_png();
    let src_png = local_home_1.join("upload.png");
    std::fs::write(&src_png, &png_bytes).unwrap();
    let import_reply = client_1
        .rpc(
            "attachment.import",
            json!({"sessionId": sid, "path": src_png, "image": true}),
        )
        .await;
    assert!(import_reply.get("error").is_none(), "{import_reply}");
    let image_file_id = import_reply["result"]["attachmentId"]
        .as_str()
        .unwrap()
        .to_owned();
    let image_media = import_reply["result"]["image"]["mediaType"]
        .as_str()
        .unwrap()
        .to_owned();

    let submit = client_1
        .rpc(
            "session.submit",
            json!({
                "sessionId": sid,
                "branchId": "main",
                "user": {
                    "content": [
                        ContentBlock::Attachment {
                            text: "[Attached file: notes.txt]".into(),
                            file_id: text_file_id.clone(),
                            name: "notes.txt".into(),
                            media_type: Some("text/plain".into()),
                            bytes: text_payload.len() as u64,
                        },
                        ContentBlock::Image {
                            source: ImageSource {
                                source_type: ImageSourceType::File,
                                media_type: image_media.clone(),
                                data: None,
                                url: None,
                                file_id: Some(image_file_id.clone()),
                            },
                        },
                        ContentBlock::Text {
                            text: "run commands".into(),
                        },
                    ]
                }
            }),
        )
        .await;
    assert!(submit.get("error").is_none(), "{submit}");
    wait_for_idle(&server_1, &sid).await;

    let session_1 = server_1.agent().unwrap().get_session(&sid).unwrap();
    let events = chain_events(&session_1, "main", ..).await.unwrap();
    let fg_task_id = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ToolResult(data) => data.results.iter().find_map(|res| {
                let fields = res.result.structured_content.as_ref()?;
                if fields.get("type").and_then(Value::as_str) == Some("finished")
                    && fields
                        .get("outputPath")
                        .and_then(Value::as_str)
                        .is_some_and(|p| p.starts_with("blob:exec-output/"))
                {
                    fields
                        .get("taskId")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                } else {
                    None
                }
            }),
            _ => None,
        })
        .expect("foreground oversized exec spilled to blob store");

    let bg_task_id = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ExecStarted(data) if data.output_path.starts_with("blob:exec-output/") => {
                Some(data.task_id.clone())
            }
            _ => None,
        })
        .expect("background exec recorded blob output ref");

    eventually(|| {
        let keys = mock.keys();
        keys.iter().any(|k| k.contains(&fg_task_id))
            && keys.iter().any(|k| k.contains(&bg_task_id))
            && keys.contains(&format!("e2e/session-files/{text_file_id}"))
            && keys.contains(&format!("e2e/session-files/{image_file_id}"))
    })
    .await;
    wait_for_idle(&server_1, &sid).await;

    assert!(
        !db_dir.join("dimcode.sqlite.session-files").exists(),
        "S3 blob store must not create local .session-files"
    );

    drop(client_1);
    drop(session_1);
    server_1.shutdown();
    server_1.join().await.unwrap();

    std::fs::remove_dir_all(&local_home_1).unwrap();
    assert!(!local_home_1.exists());
    std::fs::create_dir_all(&local_home_2).unwrap();
    std::fs::set_permissions(&local_home_2, std::fs::Permissions::from_mode(0o700)).unwrap();
    let local_home_2 = local_home_2.canonicalize().unwrap();

    let (model_2, seen_2) = ScriptedCapturingModel::new(vec![vec![], vec![]]);
    let server_2 = launch_s3_server(
        &local_home_2,
        &work_dir,
        Some(db_path.clone()),
        None,
        blob_cfg,
        model_2,
    )
    .await;
    let mut client_2 = UnixClient::connect(&server_2).await;

    let read_text = client_2
        .rpc(
            "attachment.read",
            json!({"sessionId": sid, "fileId": text_file_id, "offset": 0}),
        )
        .await;
    assert!(read_text.get("error").is_none(), "{read_text}");
    assert_eq!(
        STANDARD
            .decode(read_text["result"]["data"].as_str().unwrap())
            .unwrap(),
        text_payload.as_bytes()
    );

    let sources = client_2
        .rpc(
            "session.sources",
            json!({"sessionId": sid, "branchId": "main"}),
        )
        .await;
    assert!(sources.get("error").is_none(), "{sources}");
    let source_ids: Vec<&str> = sources["result"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["fileId"].as_str().unwrap())
        .collect();
    assert!(source_ids.contains(&text_file_id.as_str()), "{sources}");
    assert!(source_ids.contains(&image_file_id.as_str()), "{sources}");

    let follow_up = client_2
        .rpc(
            "session.submit",
            json!({"sessionId": sid, "branchId": "main", "text": "confirm image intact"}),
        )
        .await;
    assert!(follow_up.get("error").is_none(), "{follow_up}");
    wait_for_idle(&server_2, &sid).await;

    let first_request = seen_2.lock().unwrap()[0].clone();
    let materialized_image = first_request.messages.iter().find_map(|msg| {
        let MessageContent::Parts(parts) = &msg.content else {
            return None;
        };
        parts.iter().find_map(|part| match part {
            MessagePart::Image { source } if source.source_type == ImageSourceType::Base64 => {
                source.data.clone()
            }
            _ => None,
        })
    });
    assert!(
        materialized_image.is_some(),
        "historical image must materialize intact from S3 after local home wipe"
    );

    let fg_full = read_all_pages(&mut client_2, &sid, &fg_task_id, 4096).await;
    assert!(fg_full.contains("FG-LINE-0000-é-😀\n"));
    assert!(fg_full.contains("FG-LINE-3599-é-😀\n"));
    assert_eq!(fg_full.lines().count(), 3600);

    let bg_full = read_all_pages(&mut client_2, &sid, &bg_task_id, 1024).await;
    assert!(bg_full.contains("BG-LINE-0000-ok\n"));
    assert!(bg_full.contains("BG-LINE-0399-ok\n"));
    assert_eq!(bg_full.lines().count(), 400);

    let session_2 = server_2.agent().unwrap().get_session(&sid).unwrap();
    let cut = session_2.sequence("main").unwrap();
    let forked = client_2
        .rpc("session.fork", json!({"sessionId": sid, "at": cut}))
        .await;
    assert!(forked.get("error").is_none(), "{forked}");
    let fork_id = forked["result"]["sessionId"].as_str().unwrap().to_owned();
    drop(session_2);

    let deleted_src = client_2
        .rpc("session.delete", json!({"sessionId": sid}))
        .await;
    assert!(deleted_src.get("error").is_none(), "{deleted_src}");
    assert!(
        mock.keys()
            .contains(&format!("e2e/session-files/{text_file_id}"))
    );
    assert!(mock.keys().iter().any(|k| k.contains(&fg_task_id)));
    assert_eq!(
        read_all_pages(&mut client_2, &fork_id, &bg_task_id, 4096)
            .await
            .lines()
            .count(),
        400
    );

    mock.remove_raw(&format!("e2e/session-files/{image_file_id}"));
    let files_service = server_2.service::<SessionFiles>().unwrap();
    let missing_err =
        AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(&*files_service)
            .size(
                fork_id.clone(),
                image_file_id.clone(),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
    assert_eq!(missing_err.code, SessionFileErrorCode::Missing);

    let degraded = client_2
        .rpc(
            "session.submit",
            json!({"sessionId": fork_id, "branchId": "main", "text": "after image gone"}),
        )
        .await;
    assert!(degraded.get("error").is_none(), "{degraded}");
    wait_for_idle(&server_2, &fork_id).await;
    let second_request = seen_2.lock().unwrap().last().unwrap().clone();
    let has_placeholder = second_request
        .messages
        .iter()
        .any(|msg| match &msg.content {
            MessageContent::Parts(parts) => parts.iter().any(|part| {
                matches!(
                    part,
                    MessagePart::Text { text, .. }
                        if text == "[Image omitted: the stored file is missing.]"
                )
            }),
            _ => false,
        });
    assert!(
        has_placeholder,
        "missing blob must trigger graceful missing-image placeholder"
    );

    mock.put_raw(
        format!("e2e/session-files/{}", uuid::Uuid::new_v4()),
        b"orphan-file".to_vec(),
    );
    mock.put_raw(
        "e2e/exec-output/deleted-session/orphan-task.log",
        b"orphan-output".to_vec(),
    );

    let deleted_fork = client_2
        .rpc("session.delete", json!({"sessionId": fork_id}))
        .await;
    assert!(deleted_fork.get("error").is_none(), "{deleted_fork}");

    eventually(|| mock.keys().is_empty()).await;
    assert!(mock.verified_requests() > 0);

    drop(client_2);
    server_2.shutdown();
    server_2.join().await.unwrap();
    mock.stop().await;
    let _ = std::fs::remove_dir_all(&root_tmp);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires a disposable PostgreSQL database URI in DIM_TEST_POSTGRES_URL_FILE"]
async fn postgres_and_s3_survive_complete_local_home_wipe() {
    use std::os::unix::fs::PermissionsExt;

    let config =
        std::env::var_os("DIM_TEST_POSTGRES_URL_FILE").expect("DIM_TEST_POSTGRES_URL_FILE");
    let connection = std::fs::read_to_string(&config).unwrap();
    let (admin, admin_task) = tokio_postgres::connect(connection.trim(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(admin_task);
    let schema = format!("blob_{}", uuid::Uuid::new_v4().simple());
    admin
        .batch_execute(&format!("CREATE SCHEMA {schema}"))
        .await
        .unwrap();
    let mut url = url::Url::parse(connection.trim()).unwrap();
    url.query_pairs_mut()
        .append_pair("options", &format!("-csearch_path={schema}"));

    let root_tmp = PathBuf::from("/tmp").join(format!("dim-pg-blob-{}", uuid::Uuid::new_v4()));
    let work_dir = root_tmp.join("work");
    let home_1 = root_tmp.join("home-1");
    let home_2 = root_tmp.join("home-2");
    let pg_url_file = root_tmp.join("pg.url");
    for dir in [&work_dir, &home_1] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    std::fs::write(&pg_url_file, url.as_str()).unwrap();
    let work_dir = work_dir.canonicalize().unwrap();
    let home_1 = home_1.canonicalize().unwrap();

    let creds = test_credentials(false);
    let mock = MockS3Server::start("dim-pg-e2e", "us-east-1", creds.clone()).await;
    let blob_cfg = BlobStoreConfig::S3(s3_config(
        &mock.endpoint_url,
        "dim-pg-e2e",
        "us-east-1",
        Some("pg"),
        creds,
    ));

    let spill_cmd = "awk 'BEGIN { for (i = 0; i < 3600; i++) printf \"PG-SPILL-%04d\\n\", i }'";
    let (model_1, _) = ScriptedCapturingModel::new(vec![
        vec![extract_tool_call(
            "call-1",
            spill_cmd,
            "Postgres spill",
            false,
        )],
        vec![],
    ]);
    let server_1 = launch_s3_server(
        &home_1,
        &work_dir,
        None,
        Some(pg_url_file.clone()),
        blob_cfg.clone(),
        model_1,
    )
    .await;
    let mut client_1 = UnixClient::connect(&server_1).await;
    let created = client_1
        .rpc(
            "session.create",
            json!({
                "cwd": work_dir,
                "tools": ["exec"],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    assert!(created.get("error").is_none(), "{created}");
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    let png_path = home_1.join("pic.png");
    std::fs::write(&png_path, tiny_png()).unwrap();
    let imported = client_1
        .rpc(
            "attachment.import",
            json!({"sessionId": sid, "path": png_path, "image": true}),
        )
        .await;
    assert!(imported.get("error").is_none(), "{imported}");
    let file_id = imported["result"]["attachmentId"]
        .as_str()
        .unwrap()
        .to_owned();
    let media_type = imported["result"]["image"]["mediaType"]
        .as_str()
        .unwrap()
        .to_owned();
    let submit = client_1
        .rpc(
            "session.submit",
            json!({
                "sessionId": sid,
                "branchId": "main",
                "user": {
                    "content": [
                        ContentBlock::Image {
                            source: ImageSource {
                                source_type: ImageSourceType::File,
                                media_type,
                                data: None,
                                url: None,
                                file_id: Some(file_id.clone()),
                            },
                        },
                        ContentBlock::Text { text: "spill".into() }
                    ]
                }
            }),
        )
        .await;
    assert!(submit.get("error").is_none(), "{submit}");
    wait_for_idle(&server_1, &sid).await;

    let task_id = chain_events(
        &server_1.agent().unwrap().get_session(&sid).unwrap(),
        "main",
        ..,
    )
    .await
    .unwrap()
    .into_iter()
    .find_map(|event| match &event.kind {
        EventKind::ToolResult(data) => data.results.iter().find_map(|res| {
            res.result.structured_content.as_ref().and_then(|fields| {
                fields
                    .get("taskId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
        }),
        _ => None,
    })
    .expect("spilled foreground task id");

    drop(client_1);
    server_1.shutdown();
    server_1.join().await.unwrap();

    std::fs::remove_dir_all(&home_1).unwrap();
    std::fs::create_dir_all(&home_2).unwrap();
    std::fs::set_permissions(&home_2, std::fs::Permissions::from_mode(0o700)).unwrap();
    let home_2 = home_2.canonicalize().unwrap();

    let (model_2, seen_2) = ScriptedCapturingModel::new(vec![vec![]]);
    let server_2 = launch_s3_server(
        &home_2,
        &work_dir,
        None,
        Some(pg_url_file.clone()),
        blob_cfg,
        model_2,
    )
    .await;
    let mut client_2 = UnixClient::connect(&server_2).await;

    let sources = client_2
        .rpc(
            "session.sources",
            json!({"sessionId": sid, "branchId": "main"}),
        )
        .await;
    assert!(sources.get("error").is_none(), "{sources}");
    assert!(
        sources["result"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["fileId"].as_str() == Some(file_id.as_str()))
    );

    let follow = client_2
        .rpc(
            "session.submit",
            json!({"sessionId": sid, "branchId": "main", "text": "verify image"}),
        )
        .await;
    assert!(follow.get("error").is_none(), "{follow}");
    wait_for_idle(&server_2, &sid).await;
    assert!(seen_2.lock().unwrap()[0].messages.iter().any(|msg| {
        matches!(&msg.content, MessageContent::Parts(parts) if parts.iter().any(|p| matches!(p, MessagePart::Image { source } if source.source_type == ImageSourceType::Base64)))
    }));

    let output = read_all_pages(&mut client_2, &sid, &task_id, 4096).await;
    assert!(output.contains("PG-SPILL-0000\n"));
    assert!(output.contains("PG-SPILL-3599\n"));

    let deleted = client_2
        .rpc("session.delete", json!({"sessionId": sid}))
        .await;
    assert!(deleted.get("error").is_none(), "{deleted}");
    eventually(|| mock.keys().is_empty()).await;

    drop(client_2);
    server_2.shutdown();
    server_2.join().await.unwrap();
    mock.stop().await;
    let _ = admin
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await;
    let _ = std::fs::remove_dir_all(&root_tmp);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s3_spill_failure_close_cancellation_read_offload_and_ref_validation() {
    use dim_agent_types::ToolContent;
    use std::os::unix::fs::PermissionsExt;

    let creds = test_credentials(false);
    let mock = MockS3Server::start("dim-edge", "us-west-2", creds.clone()).await;
    let blob_cfg = BlobStoreConfig::S3(s3_config(
        &mock.endpoint_url,
        "dim-edge",
        "us-west-2",
        Some("edge"),
        creds,
    ));

    let root_tmp = PathBuf::from("/tmp").join(format!("dim-blob-edge-{}", uuid::Uuid::new_v4()));
    let db_dir = root_tmp.join("db");
    let work_dir = root_tmp.join("work");
    let local_home = root_tmp.join("home");
    for dir in [&db_dir, &work_dir, &local_home] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let db_path = db_dir.canonicalize().unwrap().join("dimcode.sqlite");
    let work_dir = work_dir.canonicalize().unwrap();
    let local_home = local_home.canonicalize().unwrap();

    let big_file = work_dir.join("large.txt");
    let big_body: String = (0..1200)
        .map(|i| format!("READ-OFFLOAD-LINE-{i:04}-payload-0123456789abcdef\n"))
        .collect();
    std::fs::write(&big_file, &big_body).unwrap();

    let mut read_input = serde_json::Map::new();
    read_input.insert("path".into(), json!(big_file));
    read_input.insert("offset".into(), json!(1));
    read_input.insert("limit".into(), json!(1200));
    let read_call = ToolCall {
        id: "call-read".into(),
        name: "read".into(),
        input: read_input,
    };
    let fg_script = "awk 'BEGIN { for (i = 0; i < 3600; i++) printf \"FAIL-SPILL-%04d\\n\", i }'";
    let bg_script = "awk 'BEGIN { for (i = 0; i < 200; i++) printf \"HOLD-BG-%04d\\n\", i }'";

    let (model, _) = ScriptedCapturingModel::new(vec![
        vec![read_call],
        vec![],
        vec![extract_tool_call(
            "call-fg-fail",
            fg_script,
            "Spill upload fails",
            false,
        )],
        vec![],
        vec![extract_tool_call(
            "call-bg-hold",
            bg_script,
            "Blocked background upload",
            true,
        )],
        vec![],
    ]);

    let server =
        launch_s3_server(&local_home, &work_dir, Some(db_path), None, blob_cfg, model).await;
    let mut client = UnixClient::connect(&server).await;
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd": work_dir,
                "tools": ["read", "exec"],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    assert!(created.get("error").is_none(), "{created}");
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();

    let put_reply = client
        .rpc(
            "attachment.put",
            json!({"sessionId": sid, "name": "notes.txt", "text": "hello"}),
        )
        .await;
    assert!(put_reply.get("error").is_none(), "{put_reply}");
    let file_id = put_reply["result"]["attachmentId"]
        .as_str()
        .unwrap()
        .to_owned();
    let files_service = server.service::<SessionFiles>().unwrap();
    assert!(
        AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(&*files_service)
            .owns(
                sid.clone(),
                PathBuf::from(format!("blob:session-files/{file_id}"))
            )
            .await
            .unwrap()
    );
    assert!(
        AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(&*files_service)
            .owns(
                sid.clone(),
                PathBuf::from(format!("blob:session-files/{file_id}/notes.txt"))
            )
            .await
            .unwrap()
    );
    for invalid in [
        format!("blob:session-files/{file_id}/"),
        format!("blob:session-files/{file_id}/a/b"),
        format!("blob:session-files/{file_id}/.."),
    ] {
        assert!(
            !AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(
                &*files_service
            )
            .owns(sid.clone(), PathBuf::from(&invalid))
            .await
            .unwrap(),
            "invalid session-file blob ref must be rejected: {invalid}"
        );
    }

    let submit_read = client
        .rpc(
            "session.submit",
            json!({"sessionId": sid, "branchId": "main", "text": "read large file"}),
        )
        .await;
    assert!(submit_read.get("error").is_none(), "{submit_read}");
    wait_for_idle(&server, &sid).await;

    let session = server.agent().unwrap().get_session(&sid).unwrap();
    let read_events = chain_events(&session, "main", ..).await.unwrap();
    let read_output_path = read_events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ToolResult(data) => data.results.iter().find_map(|res| {
                if res.call_id != "call-read" {
                    return None;
                }
                res.result
                    .structured_content
                    .as_ref()?
                    .get("outputPath")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            }),
            _ => None,
        })
        .expect("large read must offload to local file");
    assert!(
        !read_output_path.starts_with("blob:"),
        "read offload path is local: {read_output_path}"
    );
    assert!(
        AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(&*files_service)
            .owns(sid.clone(), PathBuf::from(&read_output_path))
            .await
            .unwrap(),
        "local read offload must stay registered in session_output_owners under S3"
    );

    *mock.state.forced_status.lock().unwrap() = Some(StatusCode::SERVICE_UNAVAILABLE);
    let submit_fail = client
        .rpc(
            "session.submit",
            json!({"sessionId": sid, "branchId": "main", "text": "spill with 503"}),
        )
        .await;
    assert!(submit_fail.get("error").is_none(), "{submit_fail}");
    wait_for_idle(&server, &sid).await;

    let fail_events = chain_events(&session, "main", ..).await.unwrap();
    let fail_result = fail_events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ToolResult(data) => data
                .results
                .iter()
                .find(|res| res.call_id == "call-fg-fail")
                .map(|res| res.result.clone()),
            _ => None,
        })
        .expect("foreground offload failure recorded");
    let fail_fields = fail_result
        .structured_content
        .as_ref()
        .expect("structured failure content");
    assert_eq!(fail_fields["code"], "exec_output_offload_failed");
    assert!(
        fail_fields.get("outputPath").is_none(),
        "failed spill must not persist host-local outputPath: {fail_fields:?}"
    );
    if let ToolContent::Text(text) = &fail_result.content {
        assert!(
            !text.contains("command-output"),
            "failed spill content must not leak local temp path: {text}"
        );
    }
    let session_output_dir = local_home.join("command-output").join(&sid);
    let remaining_logs: Vec<PathBuf> = std::fs::read_dir(&session_output_dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("log"))
        .collect();
    assert!(
        remaining_logs.is_empty(),
        "failed foreground spill must remove local temp log: {remaining_logs:?}"
    );

    *mock.state.forced_status.lock().unwrap() = None;
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    *mock.state.put_hold.lock().unwrap() = Some((entered.clone(), release.clone()));
    let entered_wait = entered.notified();
    tokio::pin!(entered_wait);
    entered_wait.as_mut().enable();

    let submit_bg = client
        .rpc(
            "session.submit",
            json!({"sessionId": sid, "branchId": "main", "text": "background upload hang"}),
        )
        .await;
    assert!(submit_bg.get("error").is_none(), "{submit_bg}");
    tokio::time::timeout(Duration::from_secs(10), entered_wait)
        .await
        .expect("background exec must enter S3 PUT");

    drop(client);
    drop(session);
    drop(files_service);
    server.shutdown();
    tokio::time::timeout(Duration::from_secs(5), server.join())
        .await
        .expect("server close must cancel in-flight background S3 upload promptly")
        .unwrap();

    let remaining_bg_logs: Vec<PathBuf> = std::fs::read_dir(&session_output_dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("log"))
        .collect();
    assert!(
        remaining_bg_logs.is_empty(),
        "cancelled background upload must remove local temp log: {remaining_bg_logs:?}"
    );

    release.notify_waiters();
    *mock.state.put_hold.lock().unwrap() = None;
    mock.stop().await;
    let _ = std::fs::remove_dir_all(&root_tmp);
}

#[cfg(unix)]
fn tool_call(id: &str, name: &str, input: Value) -> ToolCall {
    let Value::Object(map) = input else {
        panic!("tool input must be a JSON object");
    };
    ToolCall {
        id: id.into(),
        name: name.into(),
        input: map,
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s3_local_read_of_attachments_shell_foreground_spills_and_partial_delete_recovery() {
    use dim_agent_types::ToolContent;
    use std::os::unix::fs::PermissionsExt;

    let creds = test_credentials(false);
    let mock = MockS3Server::start("dim-review", "us-west-2", creds.clone()).await;
    let blob_cfg = BlobStoreConfig::S3(s3_config(
        &mock.endpoint_url,
        "dim-review",
        "us-west-2",
        Some("rev"),
        creds,
    ));

    let root_tmp = PathBuf::from("/tmp").join(format!("dim-blob-rev-{}", uuid::Uuid::new_v4()));
    let db_dir = root_tmp.join("db");
    let work_dir = root_tmp.join("work");
    let local_home_1 = root_tmp.join("home-1");
    let local_home_2 = root_tmp.join("home-2");
    for dir in [&db_dir, &work_dir, &local_home_1] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let db_path = db_dir.canonicalize().unwrap().join("dimcode.sqlite");
    let work_dir = work_dir.canonicalize().unwrap();
    let local_home_1 = local_home_1.canonicalize().unwrap();

    let shell_40kb_cmd = "awk 'BEGIN { for (i = 0; i < 1200; i++) print sprintf(\"SHELL-40K-LINE-%04d-payload-0123456\", i) }'";
    let spill_a_cmd = "awk 'BEGIN { for (i = 0; i < 3600; i++) printf \"PARTIAL-A-%04d-payload-0123456\\n\", i }'";
    let spill_b_cmd = "awk 'BEGIN { for (i = 0; i < 3600; i++) printf \"PARTIAL-B-%04d-payload-0123456\\n\", i }'";

    let (model_1, _) = ScriptedCapturingModel::new(vec![
        vec![tool_call(
            "call-shell-40k",
            "execute",
            json!({"command": shell_40kb_cmd, "title": "Persistent shell 40KB output"}),
        )],
        vec![],
        vec![extract_tool_call(
            "call-exec-100k",
            spill_a_cmd,
            "Exec 100KB output",
            false,
        )],
        vec![],
        vec![
            extract_tool_call("call-partial-a", spill_a_cmd, "Partial spill A", false),
            extract_tool_call("call-partial-b", spill_b_cmd, "Partial spill B", false),
        ],
        vec![],
    ]);

    let server_1 = launch_s3_server(
        &local_home_1,
        &work_dir,
        Some(db_path.clone()),
        None,
        blob_cfg.clone(),
        model_1,
    )
    .await;
    let mut client_1 = UnixClient::connect(&server_1).await;

    let created_shell = client_1
        .rpc(
            "session.create",
            json!({
                "cwd": work_dir,
                "tools": ["execute", "read"],
                "toolMode": "shell",
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    assert!(created_shell.get("error").is_none(), "{created_shell}");
    let sid_shell = created_shell["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();

    let created_main = client_1
        .rpc(
            "session.create",
            json!({
                "cwd": work_dir,
                "tools": ["read", "exec"],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    assert!(created_main.get("error").is_none(), "{created_main}");
    let sid_main = created_main["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();

    let created_default_perm = client_1
        .rpc(
            "session.create",
            json!({
                "cwd": work_dir,
                "tools": ["read"],
                "permissionPolicy": {"preset": "read-only"}
            }),
        )
        .await;
    assert!(
        created_default_perm.get("error").is_none(),
        "{created_default_perm}"
    );
    let sid_reader = created_default_perm["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();

    let created_other = client_1
        .rpc(
            "session.create",
            json!({
                "cwd": work_dir,
                "tools": ["read"],
                "permissionPolicy": {"preset": "read-only"}
            }),
        )
        .await;
    assert!(created_other.get("error").is_none(), "{created_other}");
    let sid_other = created_other["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();

    let attached_text = "alpha line 1\nbeta line 2 é\ngamma line 3 😀\ndelta line 4\n";
    let put_reader = client_1
        .rpc(
            "attachment.put",
            json!({"sessionId": sid_reader, "name": "report.txt", "text": attached_text}),
        )
        .await;
    assert!(put_reader.get("error").is_none(), "{put_reader}");
    let reader_blob_path = put_reader["result"]["path"].as_str().unwrap().to_owned();
    assert!(reader_blob_path.starts_with("blob:session-files/"));

    let put_other = client_1
        .rpc(
            "attachment.put",
            json!({"sessionId": sid_other, "name": "secret.txt", "text": "private other data"}),
        )
        .await;
    assert!(put_other.get("error").is_none(), "{put_other}");
    let other_blob_path = put_other["result"]["path"].as_str().unwrap().to_owned();

    let submit_shell = client_1
        .rpc(
            "session.submit",
            json!({"sessionId": sid_shell, "branchId": "main", "text": "run 40KB shell command"}),
        )
        .await;
    assert!(submit_shell.get("error").is_none(), "{submit_shell}");
    wait_for_idle(&server_1, &sid_shell).await;

    let session_shell = server_1.agent().unwrap().get_session(&sid_shell).unwrap();
    let shell_events = chain_events(&session_shell, "main", ..).await.unwrap();
    let (shell_task_id, shell_blob_ref, shell_text) = shell_events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ToolResult(data) => data.results.iter().find_map(|res| {
                if res.call_id != "call-shell-40k" {
                    return None;
                }
                let fields = res.result.structured_content.as_ref()?;
                let task_id = fields.get("taskId")?.as_str()?.to_owned();
                let output_path = fields.get("outputPath")?.as_str()?.to_owned();
                let ToolContent::Text(text) = &res.result.content else {
                    return None;
                };
                Some((task_id, output_path, text.clone()))
            }),
            _ => None,
        })
        .expect("40KB foreground persistent shell command must publish pageable blob spill");
    assert!(
        shell_blob_ref.starts_with("blob:exec-output/"),
        "{shell_blob_ref}"
    );
    assert!(
        shell_text.contains(&shell_blob_ref),
        "shell tool text should name blob spill ref: {shell_text}"
    );

    let submit_exec = client_1
        .rpc(
            "session.submit",
            json!({"sessionId": sid_main, "branchId": "main", "text": "run 100KB exec command"}),
        )
        .await;
    assert!(submit_exec.get("error").is_none(), "{submit_exec}");
    wait_for_idle(&server_1, &sid_main).await;

    let session_main = server_1.agent().unwrap().get_session(&sid_main).unwrap();
    let main_events = chain_events(&session_main, "main", ..).await.unwrap();
    let exec_blob_ref = main_events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ToolResult(data) => data.results.iter().find_map(|res| {
                if res.call_id != "call-exec-100k" {
                    return None;
                }
                res.result
                    .structured_content
                    .as_ref()?
                    .get("outputPath")?
                    .as_str()
                    .map(str::to_owned)
            }),
            _ => None,
        })
        .expect("100KB foreground exec must publish pageable blob spill");
    assert!(
        exec_blob_ref.starts_with("blob:exec-output/"),
        "{exec_blob_ref}"
    );

    let created_partial = client_1
        .rpc(
            "session.create",
            json!({
                "cwd": work_dir,
                "tools": ["exec"],
                "permissionPolicy": {"preset": "full-access"}
            }),
        )
        .await;
    assert!(created_partial.get("error").is_none(), "{created_partial}");
    let sid_partial = created_partial["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();

    let submit_partial = client_1
        .rpc(
            "session.submit",
            json!({"sessionId": sid_partial, "branchId": "main", "text": "create two spills"}),
        )
        .await;
    assert!(submit_partial.get("error").is_none(), "{submit_partial}");
    wait_for_idle(&server_1, &sid_partial).await;

    let session_partial = server_1.agent().unwrap().get_session(&sid_partial).unwrap();
    let partial_events = chain_events(&session_partial, "main", ..).await.unwrap();
    let partial_task_ids: Vec<String> = partial_events
        .iter()
        .flat_map(|event| match &event.kind {
            EventKind::ToolResult(data) => data
                .results
                .iter()
                .filter_map(|res| {
                    let fields = res.result.structured_content.as_ref()?;
                    fields
                        .get("outputPath")
                        .and_then(Value::as_str)
                        .filter(|p| p.starts_with("blob:exec-output/"))?;
                    fields
                        .get("taskId")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .collect::<Vec<_>>(),
            _ => Vec::new(),
        })
        .collect();
    assert_eq!(partial_task_ids.len(), 2, "{partial_task_ids:?}");

    drop(client_1);
    drop(session_shell);
    drop(session_main);
    drop(session_partial);
    server_1.shutdown();
    server_1.join().await.unwrap();

    std::fs::remove_dir_all(&local_home_1).unwrap();
    std::fs::create_dir_all(&local_home_2).unwrap();
    std::fs::set_permissions(&local_home_2, std::fs::Permissions::from_mode(0o700)).unwrap();
    let local_home_2 = local_home_2.canonicalize().unwrap();

    let (model_2, _) = ScriptedCapturingModel::new(vec![
        vec![
            tool_call("read-own-full", "read", json!({"path": reader_blob_path})),
            tool_call(
                "read-own-window",
                "read",
                json!({"path": reader_blob_path, "offset": 2, "limit": 2}),
            ),
            tool_call("read-foreign", "read", json!({"path": other_blob_path})),
        ],
        vec![],
        vec![tool_call(
            "read-exec-spill",
            "read",
            json!({"path": exec_blob_ref, "offset": 3595, "limit": 10}),
        )],
        vec![],
    ]);

    let server_2 = launch_s3_server(
        &local_home_2,
        &work_dir,
        Some(db_path),
        None,
        blob_cfg,
        model_2,
    )
    .await;
    let mut client_2 = UnixClient::connect(&server_2).await;

    let read_turn = client_2
        .rpc(
            "session.submit",
            json!({"sessionId": sid_reader, "branchId": "main", "text": "read attached text"}),
        )
        .await;
    assert!(read_turn.get("error").is_none(), "{read_turn}");
    wait_for_idle(&server_2, &sid_reader).await;

    let reader_session = server_2.agent().unwrap().get_session(&sid_reader).unwrap();
    let reader_events = chain_events(&reader_session, "main", ..).await.unwrap();
    let find_result = |events: &[Arc<dim_agent_types::AgentEvent>], call_id: &str| {
        events
            .iter()
            .find_map(|event| match &event.kind {
                EventKind::ToolResult(data) => data
                    .results
                    .iter()
                    .find(|res| res.call_id == call_id)
                    .map(|res| res.result.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing tool result for {call_id}"))
    };

    let own_full = find_result(&reader_events, "read-own-full");
    assert_ne!(own_full.is_error, Some(true), "{own_full:?}");
    let ToolContent::Text(own_full_text) = &own_full.content else {
        panic!("expected text result: {own_full:?}");
    };
    assert!(own_full_text.contains("1\talpha line 1"), "{own_full_text}");
    assert!(
        own_full_text.contains("2\tbeta line 2 é"),
        "{own_full_text}"
    );
    assert!(
        own_full_text.contains("3\tgamma line 3 😀"),
        "{own_full_text}"
    );
    assert!(own_full_text.contains("4\tdelta line 4"), "{own_full_text}");

    let own_window = find_result(&reader_events, "read-own-window");
    assert_ne!(own_window.is_error, Some(true), "{own_window:?}");
    let ToolContent::Text(own_window_text) = &own_window.content else {
        panic!("expected text result: {own_window:?}");
    };
    assert!(!own_window_text.contains("1\talpha"), "{own_window_text}");
    assert!(
        own_window_text.contains("2\tbeta line 2 é"),
        "{own_window_text}"
    );
    assert!(
        own_window_text.contains("3\tgamma line 3 😀"),
        "{own_window_text}"
    );

    let foreign = find_result(&reader_events, "read-foreign");
    assert_eq!(foreign.is_error, Some(true), "{foreign:?}");

    let shell_full = read_all_pages(&mut client_2, &sid_shell, &shell_task_id, 4096).await;
    assert!(shell_full.contains("SHELL-40K-LINE-0000-payload-0123456\n"));
    assert!(shell_full.contains("SHELL-40K-LINE-1199-payload-0123456\n"));
    assert_eq!(shell_full.lines().count(), 1200);

    let read_exec_turn = client_2
        .rpc(
            "session.submit",
            json!({"sessionId": sid_main, "branchId": "main", "text": "read exec spill tail"}),
        )
        .await;
    assert!(read_exec_turn.get("error").is_none(), "{read_exec_turn}");
    wait_for_idle(&server_2, &sid_main).await;

    let main_session_2 = server_2.agent().unwrap().get_session(&sid_main).unwrap();
    let main_events_2 = chain_events(&main_session_2, "main", ..).await.unwrap();
    let read_exec = find_result(&main_events_2, "read-exec-spill");
    assert_ne!(read_exec.is_error, Some(true), "{read_exec:?}");
    let ToolContent::Text(read_exec_text) = &read_exec.content else {
        panic!("expected text result: {read_exec:?}");
    };
    assert!(
        read_exec_text.contains("3600\tPARTIAL-A-3599-payload-0123456"),
        "{read_exec_text}"
    );

    mock.state.delete_attempts.store(0, Ordering::Release);
    *mock.state.fail_delete_after.lock().unwrap() = Some((1, StatusCode::SERVICE_UNAVAILABLE));
    let deleted_partial = client_2
        .rpc("session.delete", json!({"sessionId": sid_partial}))
        .await;
    assert!(
        deleted_partial.get("error").is_none(),
        "post-commit partial S3 delete failure must not leave half-deleted session: {deleted_partial}"
    );
    let remaining_partial_blobs: Vec<String> = mock
        .keys()
        .into_iter()
        .filter(|key| key.contains(&sid_partial))
        .collect();
    assert_eq!(
        remaining_partial_blobs.len(),
        1,
        "exactly one spill should survive failed second DELETE until sweep: {remaining_partial_blobs:?}"
    );
    assert_eq!(
        read_all_pages(&mut client_2, &sid_shell, &shell_task_id, 4096)
            .await
            .lines()
            .count(),
        1200,
        "retained session logs must stay completely intact after another session's partial cleanup"
    );

    *mock.state.fail_delete_after.lock().unwrap() = None;
    let deleted_other = client_2
        .rpc("session.delete", json!({"sessionId": sid_other}))
        .await;
    assert!(deleted_other.get("error").is_none(), "{deleted_other}");
    eventually(|| !mock.keys().iter().any(|key| key.contains(&sid_partial))).await;
    assert_eq!(
        read_all_pages(&mut client_2, &sid_shell, &shell_task_id, 4096)
            .await
            .lines()
            .count(),
        1200
    );

    drop(client_2);
    drop(reader_session);
    drop(main_session_2);
    server_2.shutdown();
    server_2.join().await.unwrap();
    mock.stop().await;
    let _ = std::fs::remove_dir_all(&root_tmp);
}
