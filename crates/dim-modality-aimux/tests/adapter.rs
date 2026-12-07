//! The adapter against a scripted transport: the exact request each operation
//! sends, the files it writes, and what a failure may say.

use aimux_provider_utils::{Fetch, FetchError, FetchFunction, FetchRequest, FetchResponse};
use async_trait::async_trait;
use bytes::Bytes;
use dim_agent_capabilities::host::{
    HttpModelConnection, ModalityConnection, ModelConnection, ModelNetwork, ModelProtocol,
    ResolvedModelConnection,
};
use dim_agent_types::ModelId;
use dim_modality::{AdapterErrorCode, Job, JobFile, ModalityAdapter, ProgressSink};
use dim_modality_aimux::{MAX_VIDEO_WAIT, MediaAdapter};
use http::{HeaderMap, Method, StatusCode};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio_util::sync::CancellationToken;

const CREDENTIAL: &str = "test-credential";

/// One request the adapter sent.
#[derive(Clone, Debug)]
struct Recorded {
    method: Method,
    url: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Recorded {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
    fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// A reply a responder produces.
struct Reply {
    status: StatusCode,
    body: Vec<u8>,
}

fn ok_json(body: Value) -> Reply {
    Reply {
        status: StatusCode::OK,
        body: serde_json::to_vec(&body).unwrap(),
    }
}

fn ok_bytes(body: impl Into<Vec<u8>>) -> Reply {
    Reply {
        status: StatusCode::OK,
        body: body.into(),
    }
}

/// A 401 whose body names the credential and a URL, as a provider's does.
fn unauthorized() -> Reply {
    Reply {
        status: StatusCode::UNAUTHORIZED,
        body: format!(
            r#"{{"error":{{"message":"unauthorized: the key {CREDENTIAL} is not valid for https://api.example.test/v1?key={CREDENTIAL}","detail":"BODY-MARKER-7731"}}}}"#
        )
        .into_bytes(),
    }
}

struct Scripted<F> {
    requests: Arc<Mutex<Vec<Recorded>>>,
    respond: F,
}

#[async_trait]
impl<F> Fetch for Scripted<F>
where
    F: Fn(&Recorded) -> Option<Reply> + Send + Sync + 'static,
{
    async fn fetch(&self, request: FetchRequest) -> Result<FetchResponse, FetchError> {
        let recorded = Recorded {
            method: request.method.clone(),
            url: request.url.to_string(),
            headers: request
                .headers
                .iter()
                .map(|(name, value)| {
                    (
                        name.as_str().to_owned(),
                        value.to_str().unwrap_or_default().to_owned(),
                    )
                })
                .collect(),
            body: request.body.to_vec(),
        };
        self.requests.lock().unwrap().push(recorded.clone());
        let Some(reply) = (self.respond)(&recorded) else {
            return std::future::pending().await;
        };
        Ok(FetchResponse::from_bytes(
            reply.status,
            HeaderMap::new(),
            request.url,
            Bytes::from(reply.body),
        ))
    }
}

/// An adapter whose transport answers `respond`, with every request recorded.
fn scripted(
    respond: impl Fn(&Recorded) -> Reply + Send + Sync + 'static,
) -> (Arc<MediaAdapter>, Arc<Mutex<Vec<Recorded>>>) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let fetch: FetchFunction = Arc::new(Scripted {
        requests: requests.clone(),
        respond: move |request: &Recorded| Some(respond(request)),
    });
    (Arc::new(MediaAdapter::scripted(fetch)), requests)
}

fn connection(base_url: &str, model: &str) -> ModalityConnection {
    ModalityConnection {
        resolved: ResolvedModelConnection {
            connection: ModelConnection::Http(HttpModelConnection {
                protocol: ModelProtocol::OpenaiCompatible,
                base_url: base_url.to_owned(),
                network: ModelNetwork::default(),
                headers: Default::default(),
                bearer: Some(CREDENTIAL.to_owned()),
                api_key: None,
                preset: None,
            }),
            failure_policy: None,
            recovery: None,
        },
        protocol: ModelProtocol::OpenaiCompatible,
        model: model.to_owned(),
        realtime: None,
    }
}

/// The same connection with a request timeout, as a provider record sets one.
fn connection_with_timeout(base_url: &str, model: &str, timeout_ms: u64) -> ModalityConnection {
    let mut connection = connection(base_url, model);
    if let ModelConnection::Http(http) = &mut connection.resolved.connection {
        http.network.timeout_ms = Some(timeout_ms);
    }
    connection
}

/// Removes a test's temporary directory when its runtime drops the task that
/// holds this guard.
struct CleanupDir(PathBuf);
impl Drop for CleanupDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn work_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "dim-modality-aimux-{name}-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir(&dir).unwrap();
    let cleanup = CleanupDir(dir.clone());
    tokio::spawn(async move {
        let _cleanup = cleanup;
        std::future::pending::<()>().await;
    });
    dir
}

fn input(dir: &Path, name: &str, media_type: &str, bytes: &[u8]) -> JobFile {
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    JobFile {
        name: name.to_owned(),
        media_type: media_type.to_owned(),
        path,
    }
}

fn job(
    provider: &str,
    model: &str,
    category: &str,
    operation: &str,
    params: Value,
    files: Vec<JobFile>,
    work_dir: &Path,
) -> Job {
    Job {
        task_id: uuid::Uuid::new_v4().to_string(),
        category: category.to_owned(),
        operation: operation.to_owned(),
        model: ModelId {
            provider_id: provider.to_owned(),
            model_id: model.to_owned(),
        },
        params,
        files,
        work_dir: work_dir.to_path_buf(),
    }
}

/// The 8-byte signature and IHDR length of a PNG, which is all the media-type
/// sniffing reads.
const PNG_HEADER: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";

/// An MP3 with an ID3 tag, the bytes OpenAI returns when it silently falls
/// back to mp3.
const MP3_HEADER: &[u8] = b"ID3\x04\x00\x00\x00\x00\x00\x00";

fn base64(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Runs a blocking operation end to end through the adapter.
async fn run(
    adapter: &Arc<MediaAdapter>,
    job: Job,
    base_url: &str,
    model: &str,
) -> Result<dim_modality::AdapterOutput, dim_modality::AdapterError> {
    let task_id = job.task_id.clone();
    adapter
        .submit(job, connection(base_url, model), CancellationToken::new())
        .await?;
    adapter
        .wait(
            &task_id,
            None,
            connection(base_url, model),
            ProgressSink::none(),
            CancellationToken::new(),
        )
        .await
}

#[tokio::test]
async fn image_generate_pins_the_request_and_names_the_output() {
    let dir = work_dir("image-generate");
    let png = [PNG_HEADER, b"image-bytes"].concat();
    let reply_png = png.clone();
    let (adapter, requests) = scripted(move |_| {
        ok_json(json!({"created": 1, "data": [{"b64_json": base64(&reply_png)}]}))
    });
    let output = run(
        &adapter,
        job(
            "openai",
            "gpt-image-1",
            "image",
            "generate",
            json!({"prompt": "a cat", "n": 1, "size": "1024x1024", "outputFormat": "png"}),
            Vec::new(),
            &dir,
        ),
        "https://api.openai.com/v1",
        "gpt-image-1",
    )
    .await
    .unwrap();

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method, Method::POST);
    assert_eq!(request.url, "https://api.openai.com/v1/images/generations");
    assert_eq!(
        request.header("authorization"),
        Some("Bearer test-credential")
    );
    let body: Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(body["model"], "gpt-image-1");
    assert_eq!(body["prompt"], "a cat");
    assert_eq!(body["n"], 1);
    assert_eq!(body["size"], "1024x1024");
    assert_eq!(body["output_format"], "png");

    assert_eq!(output.files.len(), 1);
    assert_eq!(output.files[0].name, "image-1.png");
    assert_eq!(output.files[0].media_type, "image/png");
    assert_eq!(std::fs::read(&output.files[0].path).unwrap(), png);
    assert!(path_is_inside(&output.files[0].path, &dir));
    assert!(output.data.is_none());
}

#[tokio::test]
async fn image_edit_pins_the_multipart_fields() {
    let dir = work_dir("image-edit");
    let input = input(
        &dir,
        "cat.png",
        "image/png",
        &[PNG_HEADER, b"input"].concat(),
    );
    let (adapter, requests) = scripted(move |_| {
        ok_json(json!({"created": 1, "data": [{"b64_json": base64(PNG_HEADER)}]}))
    });
    run(
        &adapter,
        job(
            "openai",
            "gpt-image-1",
            "image",
            "edit",
            json!({"prompt": "add a hat"}),
            vec![input],
            &dir,
        ),
        "https://api.openai.com/v1",
        "gpt-image-1",
    )
    .await
    .unwrap();

    let requests = requests.lock().unwrap();
    let request = &requests[0];
    assert_eq!(request.url, "https://api.openai.com/v1/images/edits");
    assert!(
        request
            .header("content-type")
            .is_some_and(|value| value.starts_with("multipart/form-data; boundary="))
    );
    let body = request.body_text();
    for field in ["name=\"model\"", "name=\"prompt\"", "name=\"image\""] {
        assert!(body.contains(field), "multipart body has no {field}");
    }
    assert!(body.contains("add a hat"));
    assert!(body.contains("filename=\"image\""));
    assert!(body.contains("Content-Type: image/png"));
}

#[tokio::test]
async fn speech_pins_the_response_format_and_the_voice() {
    let dir = work_dir("speech");
    let mp3 = [MP3_HEADER, b"audio-bytes"].concat();
    let (adapter, requests) = scripted(move |_| ok_bytes(mp3.clone()));
    let output = run(
        &adapter,
        job(
            "openai",
            "gpt-4o-mini-tts",
            "speech",
            "synthesize",
            json!({"text": "hello", "voice": "alloy", "outputFormat": "mp3"}),
            Vec::new(),
            &dir,
        ),
        "https://api.openai.com/v1",
        "gpt-4o-mini-tts",
    )
    .await
    .unwrap();

    let requests = requests.lock().unwrap();
    let request = &requests[0];
    assert_eq!(request.method, Method::POST);
    assert_eq!(request.url, "https://api.openai.com/v1/audio/speech");
    let body: Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(body["model"], "gpt-4o-mini-tts");
    assert_eq!(body["input"], "hello");
    assert_eq!(body["voice"], "alloy");
    assert_eq!(body["response_format"], "mp3");

    assert_eq!(output.files[0].name, "speech.mp3");
    assert_eq!(output.files[0].media_type, "audio/mpeg");
}

/// The provider's bytes name the file, not the request: OpenAI answers mp3 when
/// it cannot produce the requested format, and that is not an error.
#[tokio::test]
async fn speech_is_named_by_its_bytes_not_the_requested_format() {
    let dir = work_dir("speech-fallback");
    let (adapter, _requests) = scripted(move |_| ok_bytes(MP3_HEADER.to_vec()));
    let output = run(
        &adapter,
        job(
            "openai",
            "gpt-4o-mini-tts",
            "speech",
            "synthesize",
            json!({"text": "hello", "outputFormat": "wav"}),
            Vec::new(),
            &dir,
        ),
        "https://api.openai.com/v1",
        "gpt-4o-mini-tts",
    )
    .await
    .unwrap();
    assert_eq!(output.files[0].name, "speech.mp3");
    assert_eq!(output.files[0].media_type, "audio/mpeg");
}

#[tokio::test]
async fn transcription_pins_the_file_field_and_the_data() {
    let dir = work_dir("transcription");
    let audio = input(&dir, "clip.mp3", "audio/mpeg", MP3_HEADER);
    let (adapter, requests) = scripted(move |_| ok_json(json!({"text": "hello there"})));
    let output = run(
        &adapter,
        job(
            "openai",
            "whisper-1",
            "speech",
            "transcribe",
            json!({"language": "en"}),
            vec![audio],
            &dir,
        ),
        "https://api.openai.com/v1",
        "whisper-1",
    )
    .await
    .unwrap();

    let requests = requests.lock().unwrap();
    let request = &requests[0];
    assert_eq!(request.method, Method::POST);
    assert_eq!(
        request.url,
        "https://api.openai.com/v1/audio/transcriptions"
    );
    let body = request.body_text();
    assert!(body.contains("name=\"file\""));
    assert!(body.contains("filename=\"audio.mp3\""));
    assert!(body.contains("Content-Type: audio/mpeg"));
    assert!(body.contains("name=\"model\""));
    assert!(body.contains("whisper-1"));
    assert!(body.contains("name=\"language\""));
    assert!(body.contains("\r\n\r\nen\r\n"));

    assert_eq!(output.files[0].name, "transcript.txt");
    assert_eq!(output.files[0].media_type, "text/plain");
    assert_eq!(
        std::fs::read_to_string(&output.files[0].path).unwrap(),
        "hello there"
    );
    let data = output.data.unwrap();
    assert_eq!(data["text"], "hello there");
    assert_eq!(data["segments"], json!([]));
    assert_eq!(data["language"], Value::Null);
}

/// A 401 is stored in a record: the message may carry neither the response
/// body nor the credential, and no URL.
#[tokio::test]
async fn a_provider_failure_carries_no_body_no_credential_and_no_url() {
    let dir = work_dir("redaction");
    let (adapter, _requests) = scripted(|_| unauthorized());
    let error = run(
        &adapter,
        job(
            "openai",
            "gpt-image-1",
            "image",
            "generate",
            json!({"prompt": "a cat"}),
            Vec::new(),
            &dir,
        ),
        "https://api.openai.com/v1",
        "gpt-image-1",
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, AdapterErrorCode::ProviderError);
    let message = &error.message;
    assert!(
        !message.contains(CREDENTIAL),
        "message carries the credential: {message}"
    );
    assert!(
        !message.contains("http"),
        "message carries a URL: {message}"
    );
    assert!(
        !message.contains("BODY-MARKER-7731"),
        "message carries the response body: {message}"
    );
    assert!(
        !message.contains('\n'),
        "message is not one line: {message}"
    );
}

#[tokio::test]
async fn operations_follow_the_binding_table() {
    let adapter = MediaAdapter::new();
    let openai = ModelId {
        provider_id: "openai".into(),
        model_id: "gpt-image-1".into(),
    };
    let names: Vec<(String, String)> = adapter
        .operations(&openai, None)
        .into_iter()
        .map(|operation| (operation.category, operation.operation))
        .collect();
    assert_eq!(
        names,
        vec![
            ("realtime".to_owned(), "voice".to_owned()),
            ("image".to_owned(), "generate".to_owned()),
            ("image".to_owned(), "edit".to_owned()),
            ("speech".to_owned(), "synthesize".to_owned()),
            ("speech".to_owned(), "transcribe".to_owned()),
        ]
    );
    // The relay speaks the transport a catalog entry declares, so it serves
    // a session for any provider; its schema refuses every parameter (D7).
    let voice = adapter
        .operations(&openai, None)
        .into_iter()
        .find(|operation| operation.category == "realtime")
        .unwrap();
    assert_eq!(voice.operation, "voice");
    assert_eq!(
        voice.params_schema,
        json!({"type": "object", "maxProperties": 0})
    );
    // xAI's package refuses image models, so Grok Imagine reports no image
    // operation.
    let xai = ModelId {
        provider_id: "xai".into(),
        model_id: "grok-imagine-video".into(),
    };
    let categories: Vec<String> = adapter
        .operations(&xai, None)
        .into_iter()
        .map(|operation| format!("{}.{}", operation.category, operation.operation))
        .collect();
    assert_eq!(
        categories,
        vec![
            "realtime.voice",
            "video.generate",
            "speech.synthesize",
            "speech.transcribe"
        ]
    );
    // A package that ignores an edit's input files serves generation alone.
    for (provider_id, model_id) in [
        ("stability-ai", "inpaint"),
        ("recraft", "recraftv3"),
        ("luma-ai", "photon"),
    ] {
        let model = ModelId {
            provider_id: provider_id.to_owned(),
            model_id: model_id.to_owned(),
        };
        let names: Vec<String> = adapter
            .operations(&model, None)
            .into_iter()
            .map(|operation| format!("{}.{}", operation.category, operation.operation))
            .collect();
        assert_eq!(
            names,
            vec!["realtime.voice", "image.generate"],
            "{provider_id}"
        );
    }
    // A package that reports no file input for a model drops edit for it.
    let dall_e = ModelId {
        provider_id: "openai".into(),
        model_id: "dall-e-3".into(),
    };
    let names: Vec<String> = adapter
        .operations(&dall_e, None)
        .into_iter()
        .map(|operation| format!("{}.{}", operation.category, operation.operation))
        .collect();
    assert!(names.contains(&"image.generate".to_owned()));
    assert!(names.contains(&"realtime.voice".to_owned()));
    assert!(
        !names.contains(&"image.edit".to_owned()),
        "dall-e-3 takes no file input: {names:?}"
    );
    // One that reads the files keeps both statements.
    let flux = ModelId {
        provider_id: "black-forest-labs".into(),
        model_id: "flux-2-pro".into(),
    };
    let names: Vec<String> = adapter
        .operations(&flux, None)
        .into_iter()
        .map(|operation| format!("{}.{}", operation.category, operation.operation))
        .collect();
    assert_eq!(
        names,
        vec!["realtime.voice", "image.generate", "image.edit"]
    );
    // A created provider's UUID matches no vendor row: a model that routes
    // to a protocol family no media binding serves answers realtime alone.
    let created = ModelId {
        provider_id: "6f1c2f9e-0000-4000-8000-000000000000".into(),
        model_id: "anything".into(),
    };
    assert_eq!(
        adapter
            .operations(&created, Some(ModelProtocol::Gemini))
            .into_iter()
            .map(|operation| format!("{}.{}", operation.category, operation.operation))
            .collect::<Vec<String>>(),
        vec!["realtime.voice"]
    );
}

#[tokio::test]
async fn an_unmapped_provider_is_unavailable() {
    let dir = work_dir("unmapped");
    let (adapter, _requests) = scripted(|_| ok_json(json!({})));
    // A created provider's UUID matches no vendor row, and a route outside
    // the OpenAI-compatible family carries no media binding either.
    let mut connection = connection("https://api.example.test/v1", "anything");
    connection.protocol = ModelProtocol::Gemini;
    if let ModelConnection::Http(http) = &mut connection.resolved.connection {
        http.protocol = ModelProtocol::Gemini;
    }
    let task = job(
        "6f1c2f9e-0000-4000-8000-000000000000",
        "anything",
        "image",
        "generate",
        json!({"prompt": "a cat"}),
        Vec::new(),
        &dir,
    );
    let error = adapter
        .submit(task, connection, CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(error.code, AdapterErrorCode::Unavailable);
}

fn path_is_inside(path: &Path, dir: &Path) -> bool {
    path.strip_prefix(dir).is_ok()
}

#[tokio::test(start_paused = true)]
async fn the_dim_account_relay_does_not_retry_a_timed_out_post() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let adapter = Arc::new(MediaAdapter::scripted(Arc::new(Scripted {
        requests: requests.clone(),
        respond: |_: &Recorded| None,
    })));
    let dir = work_dir("relay-timeout");
    let error = run(
        &adapter,
        job(
            "dimcode-api-oauth",
            "arcship-image",
            "image",
            "generate",
            json!({"prompt": "a red circle"}),
            Vec::new(),
            &dir,
        ),
        "https://relay.example.test/v1",
        "arcship-image",
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, AdapterErrorCode::ProviderError);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(requests[0].method, Method::POST);
    assert!(requests[0].url.ends_with("/images/generations"));
    std::fs::remove_dir_all(dir).unwrap();
}

/// The Dim account relay speaks the OpenAI Image API on its `/v1` base with
/// the account's bearer, for a model id only the relay knows (#1887). The
/// relay id matches no vendor row, so its listing is the family's — the
/// video, speech and transcription statements appear beside the images —
/// while the image exchange itself stays on the OpenAI package.
#[tokio::test]
async fn the_dim_account_relay_serves_its_image_models_over_the_openai_image_api() {
    let relay = ModelId {
        provider_id: "dimcode-api-oauth".into(),
        model_id: "arcship-image".into(),
    };
    let names: Vec<String> = MediaAdapter::new()
        .operations(&relay, None)
        .into_iter()
        .map(|operation| format!("{}.{}", operation.category, operation.operation))
        .collect();
    assert_eq!(
        names,
        [
            "realtime.voice",
            "image.generate",
            "image.edit",
            "video.generate",
            "speech.synthesize",
            "speech.transcribe"
        ]
    );

    let dir = work_dir("relay");
    let (adapter, requests) =
        scripted(|_| ok_json(json!({"created": 1, "data": [{"b64_json": base64(PNG_HEADER)}]})));
    let base = "https://relay.example.test/v1";
    let generate = job(
        "dimcode-api-oauth",
        "arcship-image",
        "image",
        "generate",
        json!({"prompt": "a red circle"}),
        Vec::new(),
        &dir,
    );
    let output = run(&adapter, generate, base, "arcship-image")
        .await
        .unwrap();
    assert_eq!(output.files[0].media_type, "image/png");
    let reference = input(&dir, "in.png", "image/png", PNG_HEADER);
    let edit = job(
        "dimcode-api-oauth",
        "arcship-image",
        "image",
        "edit",
        json!({"prompt": "add a hat"}),
        vec![reference],
        &dir,
    );
    run(&adapter, edit, base, "arcship-image").await.unwrap();

    let requests = requests.lock().unwrap();
    let urls: Vec<&str> = requests
        .iter()
        .map(|request| request.url.as_str())
        .collect();
    assert_eq!(
        urls,
        [
            "https://relay.example.test/v1/images/generations",
            "https://relay.example.test/v1/images/edits"
        ]
    );
    for request in requests.iter() {
        assert_eq!(
            request.header("authorization"),
            Some("Bearer test-credential")
        );
    }
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(body["model"], "arcship-image");
    assert_eq!(body["prompt"], "a red circle");
}

/// One (row, operation) pair with the exact request it must send.
struct Case {
    provider: &'static str,
    base: &'static str,
    model: &'static str,
    category: &'static str,
    operation: &'static str,
    params: &'static str,
    file: Option<&'static str>,
    url: &'static str,
}

/// Every row of the binding table and every operation it serves, with the
/// catalog's `defaultBaseUrl` and the exact URL the package appends.
///
/// `google` is listed with no base URL: the bundled catalog carries none, so
/// the package's own default applies.
const CASES: &[Case] = &[
    Case {
        provider: "openai",
        base: "https://api.openai.com/v1",
        model: "gpt-image-1",
        category: "image",
        operation: "generate",
        params: r#"{"prompt":"a cat"}"#,
        file: None,
        url: "https://api.openai.com/v1/images/generations",
    },
    Case {
        provider: "openai",
        base: "https://api.openai.com/v1",
        model: "gpt-image-1",
        category: "image",
        operation: "edit",
        params: r#"{"prompt":"a cat"}"#,
        file: Some("image/png"),
        url: "https://api.openai.com/v1/images/edits",
    },
    Case {
        provider: "openai",
        base: "https://api.openai.com/v1",
        model: "gpt-4o-mini-tts",
        category: "speech",
        operation: "synthesize",
        params: r#"{"text":"hello"}"#,
        file: None,
        url: "https://api.openai.com/v1/audio/speech",
    },
    Case {
        provider: "openai",
        base: "https://api.openai.com/v1",
        model: "whisper-1",
        category: "speech",
        operation: "transcribe",
        params: r#"{}"#,
        file: Some("audio/mpeg"),
        url: "https://api.openai.com/v1/audio/transcriptions",
    },
    Case {
        provider: "google",
        base: "",
        model: "gemini-2.5-flash-image",
        category: "image",
        operation: "generate",
        params: r#"{"prompt":"a cat"}"#,
        file: None,
        url: "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash-image:generateContent",
    },
    Case {
        provider: "google",
        base: "",
        model: "gemini-2.5-flash-image",
        category: "image",
        operation: "edit",
        params: r#"{"prompt":"a cat"}"#,
        file: Some("image/png"),
        url: "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash-image:generateContent",
    },
    Case {
        provider: "google",
        base: "",
        model: "veo-3.1",
        category: "video",
        operation: "generate",
        params: r#"{"prompt":"a cat"}"#,
        file: None,
        url: "https://generativelanguage.googleapis.com/v1beta/models/veo-3.1:predictLongRunning",
    },
    Case {
        provider: "google",
        base: "",
        model: "gemini-2.5-flash-preview-tts",
        category: "speech",
        operation: "synthesize",
        params: r#"{"text":"hello"}"#,
        file: None,
        url: "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash-preview-tts:generateContent",
    },
    Case {
        provider: "google",
        base: "",
        model: "gemini-2.5-flash",
        category: "speech",
        operation: "transcribe",
        params: r#"{}"#,
        file: Some("audio/mpeg"),
        url: "https://generativelanguage.googleapis.com/v1beta/interactions",
    },
    Case {
        provider: "xai",
        base: "https://api.x.ai/v1",
        model: "grok-imagine-video",
        category: "video",
        operation: "generate",
        params: r#"{"prompt":"a cat"}"#,
        file: None,
        url: "https://api.x.ai/v1/videos/generations",
    },
    Case {
        provider: "xai",
        base: "https://api.x.ai/v1",
        model: "speech",
        category: "speech",
        operation: "synthesize",
        params: r#"{"text":"hello"}"#,
        file: None,
        url: "https://api.x.ai/v1/tts",
    },
    Case {
        provider: "xai",
        base: "https://api.x.ai/v1",
        model: "stt",
        category: "speech",
        operation: "transcribe",
        params: r#"{}"#,
        file: Some("audio/mpeg"),
        url: "https://api.x.ai/v1/stt",
    },
    Case {
        provider: "grok-build",
        base: "https://api.x.ai/v1",
        model: "grok-imagine-video",
        category: "video",
        operation: "generate",
        params: r#"{"prompt":"a cat"}"#,
        file: None,
        url: "https://api.x.ai/v1/videos/generations",
    },
    Case {
        provider: "grok-build",
        base: "https://api.x.ai/v1",
        model: "speech",
        category: "speech",
        operation: "synthesize",
        params: r#"{"text":"hello"}"#,
        file: None,
        url: "https://api.x.ai/v1/tts",
    },
    Case {
        provider: "grok-build",
        base: "https://api.x.ai/v1",
        model: "stt",
        category: "speech",
        operation: "transcribe",
        params: r#"{}"#,
        file: Some("audio/mpeg"),
        url: "https://api.x.ai/v1/stt",
    },
    Case {
        provider: "elevenlabs",
        base: "https://api.elevenlabs.io",
        model: "eleven_flash_v2_5",
        category: "speech",
        operation: "synthesize",
        params: r#"{"text":"hello","voice":"test-voice"}"#,
        file: None,
        url: "https://api.elevenlabs.io/v1/text-to-speech/test-voice",
    },
    Case {
        provider: "elevenlabs",
        base: "https://api.elevenlabs.io",
        model: "scribe_v1",
        category: "speech",
        operation: "transcribe",
        params: r#"{}"#,
        file: Some("audio/mpeg"),
        url: "https://api.elevenlabs.io/v1/speech-to-text",
    },
    Case {
        provider: "fal",
        base: "https://queue.fal.run",
        model: "fal-ai/flux/dev",
        category: "image",
        operation: "generate",
        params: r#"{"prompt":"a cat"}"#,
        file: None,
        url: "https://fal.run/fal-ai/flux/dev",
    },
    Case {
        provider: "fal",
        base: "https://queue.fal.run",
        model: "fal-ai/flux/dev",
        category: "image",
        operation: "edit",
        params: r#"{"prompt":"a cat"}"#,
        file: Some("image/png"),
        url: "https://fal.run/fal-ai/flux/dev",
    },
    Case {
        provider: "fal",
        base: "https://queue.fal.run",
        model: "fal-ai/kling-video",
        category: "video",
        operation: "generate",
        params: r#"{"prompt":"a cat"}"#,
        file: None,
        url: "https://queue.fal.run/fal-ai/kling-video",
    },
    Case {
        provider: "fal",
        base: "https://queue.fal.run",
        model: "whisper",
        category: "speech",
        operation: "transcribe",
        params: r#"{}"#,
        file: Some("audio/mpeg"),
        url: "https://queue.fal.run/fal-ai/whisper",
    },
    Case {
        provider: "deepgram",
        base: "https://api.deepgram.com",
        model: "nova-3",
        category: "speech",
        operation: "transcribe",
        params: r#"{}"#,
        file: Some("audio/mpeg"),
        url: "https://api.deepgram.com/v1/listen",
    },
    Case {
        provider: "assemblyai",
        base: "https://api.assemblyai.com",
        model: "universal",
        category: "speech",
        operation: "transcribe",
        params: r#"{}"#,
        file: Some("audio/mpeg"),
        url: "https://api.assemblyai.com/v2/upload",
    },
    Case {
        provider: "cartesia",
        base: "https://api.cartesia.ai",
        model: "sonic-3",
        category: "speech",
        operation: "synthesize",
        params: r#"{"text":"hello","voice":"test-voice"}"#,
        file: None,
        url: "https://api.cartesia.ai/tts/bytes",
    },
    Case {
        provider: "cartesia",
        base: "https://api.cartesia.ai",
        model: "ink-whisper",
        category: "speech",
        operation: "transcribe",
        params: r#"{}"#,
        file: Some("audio/mpeg"),
        url: "https://api.cartesia.ai/stt",
    },
    Case {
        provider: "gladia",
        base: "https://api.gladia.io",
        model: "solaria-1",
        category: "speech",
        operation: "transcribe",
        params: r#"{}"#,
        file: Some("audio/mpeg"),
        url: "https://api.gladia.io/v2/upload",
    },
    Case {
        provider: "groq",
        base: "https://api.groq.com/openai/v1",
        model: "whisper-large-v3",
        category: "speech",
        operation: "transcribe",
        params: r#"{}"#,
        file: Some("audio/mpeg"),
        url: "https://api.groq.com/openai/v1/audio/transcriptions",
    },
    Case {
        provider: "replicate",
        base: "https://api.replicate.com/v1",
        model: "black-forest-labs/flux-schnell",
        category: "image",
        operation: "generate",
        params: r#"{"prompt":"a cat"}"#,
        file: None,
        url: "https://api.replicate.com/v1/models/black-forest-labs/flux-schnell/predictions",
    },
    Case {
        provider: "replicate",
        base: "https://api.replicate.com/v1",
        model: "black-forest-labs/flux-schnell",
        category: "image",
        operation: "edit",
        params: r#"{"prompt":"a cat"}"#,
        file: Some("image/png"),
        url: "https://api.replicate.com/v1/models/black-forest-labs/flux-schnell/predictions",
    },
    Case {
        provider: "replicate",
        base: "https://api.replicate.com/v1",
        model: "minimax/video-01",
        category: "video",
        operation: "generate",
        params: r#"{"prompt":"a cat"}"#,
        file: None,
        url: "https://api.replicate.com/v1/predictions",
    },
    Case {
        provider: "stability-ai",
        base: "https://api.stability.ai/v2beta",
        model: "core",
        category: "image",
        operation: "generate",
        params: r#"{"prompt":"a cat"}"#,
        file: None,
        url: "https://api.stability.ai/v2beta/stable-image/generate/core",
    },
    Case {
        provider: "recraft",
        base: "https://external.api.recraft.ai",
        model: "recraftv3",
        category: "image",
        operation: "generate",
        params: r#"{"prompt":"a cat"}"#,
        file: None,
        url: "https://external.api.recraft.ai/v1/images/generations",
    },
    Case {
        provider: "black-forest-labs",
        base: "https://api.bfl.ai/v1",
        model: "flux-pro-1.1",
        category: "image",
        operation: "generate",
        params: r#"{"prompt":"a cat"}"#,
        file: None,
        url: "https://api.bfl.ai/v1/flux-pro-1.1",
    },
    Case {
        provider: "black-forest-labs",
        base: "https://api.bfl.ai/v1",
        model: "flux-pro-1.1",
        category: "image",
        operation: "edit",
        params: r#"{"prompt":"a cat"}"#,
        file: Some("image/png"),
        url: "https://api.bfl.ai/v1/flux-pro-1.1",
    },
    Case {
        provider: "luma-ai",
        base: "https://api.lumalabs.ai",
        model: "photon",
        category: "image",
        operation: "generate",
        params: r#"{"prompt":"a cat"}"#,
        file: None,
        url: "https://api.lumalabs.ai/dream-machine/v1/generations/image",
    },
    Case {
        provider: "runway",
        base: "https://api.dev.runwayml.com",
        model: "gen4_turbo",
        category: "video",
        operation: "generate",
        params: r#"{"prompt":"a cat"}"#,
        file: None,
        url: "https://api.dev.runwayml.com/v1/text_to_video",
    },
    Case {
        provider: "kling",
        base: "https://api-singapore.klingai.com",
        model: "kling-v2",
        category: "video",
        operation: "generate",
        params: r#"{"prompt":"a cat"}"#,
        file: None,
        url: "https://api-singapore.klingai.com/v1/videos/text2video",
    },
    Case {
        provider: "hume-ai",
        base: "https://api.hume.ai",
        model: "aura",
        category: "speech",
        operation: "synthesize",
        params: r#"{"text":"hello"}"#,
        file: None,
        url: "https://api.hume.ai/v0/tts/file",
    },
    Case {
        provider: "mistral-ai",
        base: "https://api.mistral.ai/v1",
        model: "voxtral-mini-tts",
        category: "speech",
        operation: "synthesize",
        params: r#"{"text":"hello","voice":"test-voice"}"#,
        file: None,
        url: "https://api.mistral.ai/v1/audio/speech",
    },
    Case {
        provider: "mistral-ai",
        base: "https://api.mistral.ai/v1",
        model: "voxtral-mini",
        category: "speech",
        operation: "transcribe",
        params: r#"{}"#,
        file: Some("audio/mpeg"),
        url: "https://api.mistral.ai/v1/audio/transcriptions",
    },
    Case {
        provider: "rev-ai",
        base: "https://api.rev.ai/speechtotext/v1",
        model: "whisper",
        category: "speech",
        operation: "transcribe",
        params: r#"{}"#,
        file: Some("audio/mpeg"),
        url: "https://api.rev.ai/speechtotext/v1/jobs",
    },
];

/// The auth header and value one row sends. The package names it: Google and
/// Hume take a key header, fal and Deepgram take a scheme word, Replicate's
/// prediction endpoint takes `Token` where its model endpoint takes `Bearer`.
fn expected_credential(case: &Case) -> (&'static str, &'static str) {
    match case.provider {
        "google" => ("x-goog-api-key", CREDENTIAL),
        "elevenlabs" => ("xi-api-key", CREDENTIAL),
        "hume-ai" => ("x-hume-api-key", CREDENTIAL),
        "assemblyai" => ("authorization", CREDENTIAL),
        "fal" => ("authorization", "Key test-credential"),
        "deepgram" => ("authorization", "Token test-credential"),
        "replicate" if case.url == "https://api.replicate.com/v1/predictions" => {
            ("authorization", "Token test-credential")
        }
        _ => ("authorization", "Bearer test-credential"),
    }
}

/// Every (row, operation) pair sends its exact URL and credential header.
///
/// Every reply is a 401, so each pair stops after its first request and the
/// recorded request is the one `submit` (or `wait`) opened with.
#[tokio::test]
async fn every_row_operation_sends_its_url_and_credential() {
    let dir = work_dir("table");
    let mut failures = Vec::new();
    for case in CASES {
        let (adapter, requests) = scripted(|_| unauthorized());
        let files = case
            .file
            .map(|media_type| vec![input(&dir, "input.bin", media_type, MP3_HEADER)])
            .unwrap_or_default();
        let task = job(
            case.provider,
            case.model,
            case.category,
            case.operation,
            serde_json::from_str(case.params).unwrap(),
            files,
            &dir,
        );
        let outcome = run(&adapter, task, case.base, case.model).await;
        if outcome.is_ok() {
            failures.push(format!(
                "{}.{} answered a 401 with a result",
                case.provider, case.operation
            ));
            continue;
        }
        let recorded = requests.lock().unwrap();
        let Some(request) = recorded.first() else {
            failures.push(format!(
                "{}.{} sent no request: {}",
                case.provider,
                case.operation,
                outcome.unwrap_err().message
            ));
            continue;
        };
        let url = request.url.split('?').next().unwrap();
        if url != case.url {
            failures.push(format!(
                "{}.{}: expected {}, recorded {}",
                case.provider, case.operation, case.url, request.url
            ));
        }
        let (header, value) = expected_credential(case);
        let sent: Vec<&str> = request
            .headers
            .iter()
            .filter(|(_, sent)| sent.contains(CREDENTIAL))
            .map(|(name, _)| name.as_str())
            .collect();
        if sent != [header] {
            failures.push(format!(
                "{}.{}: expected one {header} header, recorded {sent:?}",
                case.provider, case.operation
            ));
        }
        if request.header(header) != Some(value) {
            failures.push(format!(
                "{}.{}: expected {header}: {value}, recorded {:?}",
                case.provider,
                case.operation,
                request.header(header)
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// One video: `submit` stores the operation, `wait` polls until it settles and
/// streams the result to a file.
#[tokio::test]
async fn video_stores_the_operation_and_downloads_the_result() {
    let dir = work_dir("video");
    let video = b"fake-mp4-bytes-for-the-download".to_vec();
    let (url, downloaded) = video_server(video.clone()).await;
    let polls = Arc::new(Mutex::new(0usize));
    let scripted_polls = polls.clone();
    let reply_url = url.clone();
    let (adapter, requests) = scripted(move |request| {
        if request.method == Method::POST {
            return ok_json(json!({"request_id": "req_1"}));
        }
        let mut count = scripted_polls.lock().unwrap();
        *count += 1;
        if *count == 1 {
            Reply {
                status: StatusCode::ACCEPTED,
                body: br#"{"status":"pending","progress":0.5}"#.to_vec(),
            }
        } else {
            ok_json(json!({
                "status": "done",
                "video": {"url": reply_url, "duration": 5},
            }))
        }
    });

    let task = job(
        "xai",
        "grok-imagine-video",
        "video",
        "generate",
        json!({"prompt": "a cat"}),
        Vec::new(),
        &dir,
    );
    let task_id = task.task_id.clone();
    let submitted = adapter
        .submit(
            task,
            connection("https://api.x.ai/v1", "grok-imagine-video"),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let handle = submitted.remote_handle.expect("video returns a handle");
    assert!(
        handle.contains("req_1"),
        "handle names the operation: {handle}"
    );
    assert!(handle.contains(&task_id), "handle keeps the job: {handle}");

    let output = adapter
        .wait(
            &task_id,
            Some(&handle),
            connection("https://api.x.ai/v1", "grok-imagine-video"),
            ProgressSink::none(),
            CancellationToken::new(),
        )
        .await
        .unwrap();

    assert_eq!(output.files.len(), 1);
    assert_eq!(output.files[0].name, "video-1.mp4");
    assert_eq!(output.files[0].media_type, "video/mp4");
    assert_eq!(std::fs::read(&output.files[0].path).unwrap(), video);

    let requests = requests.lock().unwrap();
    let start: Vec<_> = requests
        .iter()
        .filter(|request| request.method == Method::POST)
        .collect();
    assert_eq!(start.len(), 1, "one start call");
    assert_eq!(start[0].url, "https://api.x.ai/v1/videos/generations");
    assert_eq!(*polls.lock().unwrap(), 2, "two status polls");

    // The download is a different origin: the credential must not travel.
    let downloaded = downloaded.lock().unwrap();
    assert_eq!(downloaded.len(), 1);
    for (name, value) in &downloaded[0] {
        assert!(
            !value.contains(CREDENTIAL),
            "download carried {name}: {value}"
        );
        assert!(
            !matches!(
                name.as_str(),
                "authorization" | "x-goog-api-key" | "xi-api-key" | "x-hume-api-key"
            ),
            "download carried {name}: {value}"
        );
    }
}

/// A status request that never answers fails at the job's hour bound, not at
/// the connection's much longer request timeout.
#[tokio::test]
async fn a_stalled_status_request_fails_at_the_job_hour() {
    let server = stalled_video_server().await;
    let adapter = MediaAdapter::new();
    let connect = || {
        connection_with_timeout(
            &format!("{}/v1", server.base),
            "grok-imagine-video",
            600_000,
        )
    };

    let dir = work_dir("video-hour");
    let task = job(
        "xai",
        "grok-imagine-video",
        "video",
        "generate",
        json!({"prompt": "a cat"}),
        Vec::new(),
        &dir,
    );
    let task_id = task.task_id.clone();
    let handle = adapter
        .submit(task, connect(), CancellationToken::new())
        .await
        .unwrap()
        .remote_handle
        .expect("video returns a handle");

    // The stored handle is two seconds short of its hour.
    let started_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        - MAX_VIDEO_WAIT.as_secs()
        + 2;
    let mut handle: Value = serde_json::from_str(&handle).unwrap();
    handle["started_at"] = json!(started_at);
    let handle = handle.to_string();

    let outcome = tokio::time::timeout(
        Duration::from_secs(15),
        adapter.wait(
            &task_id,
            Some(&handle),
            connect(),
            ProgressSink::none(),
            CancellationToken::new(),
        ),
    )
    .await
    .expect("the status request is bounded by the job's hour");
    let error = outcome.unwrap_err();
    assert_eq!(error.code, AdapterErrorCode::ProviderError);
    assert_eq!(
        error.message,
        "the provider did not finish the job within 1 hour"
    );
}

/// A provider whose start answers at once and whose status never does.
struct StalledVideo {
    base: String,
}

async fn stalled_video_server() -> StalledVideo {
    use axum::Router;
    use axum::routing::{get, post};
    let app = Router::new()
        .route(
            "/v1/videos/generations",
            post(|| async {
                (
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    r#"{"request_id":"req_1"}"#,
                )
            }),
        )
        .route(
            "/v1/videos/req_1",
            get(|| async { std::future::pending::<axum::response::Response>().await }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    StalledVideo {
        base: format!("http://{address}"),
    }
}

/// A credentialed download that meets a cross-origin redirect stops at it:
/// the provider's own header must not cross, and reqwest strips only
/// `Authorization`.
#[tokio::test]
async fn a_credentialed_download_stops_at_a_cross_origin_redirect() {
    use axum::Router;
    use axum::routing::get;

    // Origin B is the redirect's target: it must never see the connection.
    let seen_b = Arc::new(Mutex::new(Vec::new()));
    let recorder_b = seen_b.clone();
    let b_app = Router::new().route(
        "/collect",
        get(move |headers: axum::http::HeaderMap| {
            let recorder = recorder_b.clone();
            async move {
                recorder.lock().unwrap().push(header_pairs(&headers));
                "collected"
            }
        }),
    );
    let b_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let b_base = format!("http://{}", b_listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(b_listener, b_app).await.unwrap();
    });

    // Origin A serves the video URL; it redirects to B.
    let seen_a = Arc::new(Mutex::new(Vec::new()));
    let recorder_a = seen_a.clone();
    let target = format!("{b_base}/collect");
    let a_app = Router::new().route(
        "/download",
        get(move |headers: axum::http::HeaderMap| {
            let recorder = recorder_a.clone();
            let target = target.clone();
            async move {
                recorder.lock().unwrap().push(header_pairs(&headers));
                let mut response = axum::response::Response::new(axum::body::Body::empty());
                *response.status_mut() = StatusCode::FOUND;
                response
                    .headers_mut()
                    .insert(axum::http::header::LOCATION, target.parse().unwrap());
                response
            }
        }),
    );
    let a_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a_base = format!("http://{}", a_listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(a_listener, a_app).await.unwrap();
    });

    // The connection shares A's origin, so the download carries its headers;
    // a custom provider header is the one reqwest would let cross a redirect.
    let connect = || {
        let mut connection = connection(&format!("{a_base}/v1"), "grok-imagine-video");
        if let ModelConnection::Http(http) = &mut connection.resolved.connection {
            http.headers
                .insert("x-goog-api-key".to_owned(), CREDENTIAL.to_owned());
        }
        connection
    };
    let reply_url = format!("{a_base}/download");
    let (adapter, _requests) = scripted(move |request| {
        if request.method == Method::POST {
            return ok_json(json!({"request_id": "req_1"}));
        }
        ok_json(json!({
            "status": "done",
            "video": {"url": reply_url, "duration": 5},
        }))
    });

    let dir = work_dir("redirect");
    let task = job(
        "xai",
        "grok-imagine-video",
        "video",
        "generate",
        json!({"prompt": "a cat"}),
        Vec::new(),
        &dir,
    );
    let task_id = task.task_id.clone();
    let handle = adapter
        .submit(task, connect(), CancellationToken::new())
        .await
        .unwrap()
        .remote_handle
        .expect("video returns a handle");
    let outcome = adapter
        .wait(
            &task_id,
            Some(&handle),
            connect(),
            ProgressSink::none(),
            CancellationToken::new(),
        )
        .await;
    // The redirect target is the property under test: it must never be asked.
    let seen_b = seen_b.lock().unwrap();
    assert!(
        seen_b.is_empty(),
        "the redirect target was asked: {seen_b:?}"
    );
    drop(seen_b);
    let error = outcome.unwrap_err();
    assert_eq!(error.message, "The video download answered HTTP 302 Found");

    // A was asked with the connection's headers; the redirect never reached B.
    let seen_a = seen_a.lock().unwrap();
    assert_eq!(seen_a.len(), 1);
    assert!(
        seen_a[0]
            .iter()
            .any(|(name, value)| name.eq_ignore_ascii_case("x-goog-api-key")
                && value == CREDENTIAL),
        "the download carried the connection's header: {:?}",
        seen_a[0]
    );
}

/// The headers of one request as (name, value) pairs.
fn header_pairs(headers: &axum::http::HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_owned(),
                value.to_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

/// A tiny HTTP server for one video, recording the headers it was asked with.
async fn video_server(body: Vec<u8>) -> (String, Arc<Mutex<Vec<Vec<(String, String)>>>>) {
    use axum::Router;
    use axum::routing::get;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorder = seen.clone();
    let app = Router::new().route(
        "/video.mp4",
        get(move |headers: axum::http::HeaderMap| {
            let recorder = recorder.clone();
            let body = body.clone();
            async move {
                recorder.lock().unwrap().push(
                    headers
                        .iter()
                        .map(|(name, value)| {
                            (
                                name.as_str().to_owned(),
                                value.to_str().unwrap_or_default().to_owned(),
                            )
                        })
                        .collect(),
                );
                ([(axum::http::header::CONTENT_TYPE, "video/mp4")], body)
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{address}/video.mp4"), seen)
}

/// A `providerOptions.openai.responseFormat` outside the schema fails before
/// anything is sent: the transcription options are parsed against the
/// provider's own schema (arcships/aimux#328, RFC-0046 R1).
#[tokio::test]
async fn transcription_rejects_a_response_format_the_schema_does_not_declare() {
    let dir = work_dir("transcription-format");
    let audio = input(&dir, "clip.mp3", "audio/mpeg", MP3_HEADER);
    let (adapter, requests) = scripted(move |_| ok_json(json!({"text": "hello there"})));
    let error = run(
        &adapter,
        job(
            "openai",
            "gpt-4o-transcribe",
            "speech",
            "transcribe",
            json!({"providerOptions": {"openai": {"responseFormat": "text"}}}),
            vec![audio],
            &dir,
        ),
        "https://api.openai.com/v1",
        "gpt-4o-transcribe",
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, AdapterErrorCode::ProviderError);
    assert!(
        error.message.contains("provider options"),
        "{}",
        error.message
    );
    assert_eq!(
        requests.lock().unwrap().len(),
        0,
        "the request must not be sent"
    );
}

/// A generation that broke after it was sent is not replayed: a synchronous
/// image exchange that the server accepted is billed once, whatever happens
/// to its body (arcships/aimux#527).
#[tokio::test]
async fn an_image_generation_that_broke_after_sending_is_not_replayed() {
    use futures_util::StreamExt;
    use futures_util::stream::BoxStream;

    struct BrokenBody {
        requests: Arc<Mutex<usize>>,
    }
    #[async_trait]
    impl Fetch for BrokenBody {
        async fn fetch(&self, request: FetchRequest) -> Result<FetchResponse, FetchError> {
            *self.requests.lock().unwrap() += 1;
            let body: BoxStream<'static, Result<Bytes, FetchError>> =
                futures_util::stream::once(async {
                    Err(FetchError::Other(
                        "the connection closed while the body was read"
                            .to_string()
                            .into(),
                    ))
                })
                .boxed();
            Ok(FetchResponse {
                status: StatusCode::OK,
                headers: HeaderMap::new(),
                url: request.url,
                body,
            })
        }
    }

    let dir = work_dir("image-not-replayed");
    let requests = Arc::new(Mutex::new(0));
    let fetch: FetchFunction = Arc::new(BrokenBody {
        requests: requests.clone(),
    });
    let adapter = Arc::new(MediaAdapter::scripted(fetch));
    let error = run(
        &adapter,
        job(
            "openai",
            "gpt-image-1",
            "image",
            "generate",
            json!({"prompt": "a cat"}),
            Vec::new(),
            &dir,
        ),
        "https://api.openai.com/v1",
        "gpt-image-1",
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, AdapterErrorCode::ProviderError);
    assert_eq!(
        *requests.lock().unwrap(),
        1,
        "a generation that may have reached the server must not be sent again"
    );
}

#[tokio::test]
async fn a_compatible_family_provider_serves_the_media_operations() {
    // A created provider whose models route to openai-compatible resolves to
    // the protocol family: every media operation is listed, and the edit
    // survives because the openai-compatible package reads an edit's files.
    let created = ModelId {
        provider_id: "6f1c2f9e-0000-4000-8000-000000000000".into(),
        model_id: "custom-media".into(),
    };
    let names: Vec<String> = MediaAdapter::new()
        .operations(&created, Some(ModelProtocol::OpenaiCompatible))
        .into_iter()
        .map(|operation| format!("{}.{}", operation.category, operation.operation))
        .collect();
    assert_eq!(
        names,
        vec![
            "realtime.voice",
            "image.generate",
            "image.edit",
            "video.generate",
            "speech.synthesize",
            "speech.transcribe"
        ]
    );
}

#[tokio::test]
async fn a_compatible_family_video_runs_on_the_openai_compatible_package() {
    let dir = work_dir("family-video");
    let video = b"compatible-video-bytes".to_vec();
    let (url, downloaded) = video_server(video.clone()).await;
    let reply_url = url.clone();
    let (adapter, requests) = scripted(move |request| {
        if request.method == Method::POST {
            // The package starts a video with one multipart POST to /videos,
            // and the gateway answers the provider's job id.
            return ok_json(json!({"id": "vid1"}));
        }
        ok_json(json!({"id": "vid1", "status": "completed", "url": reply_url}))
    });
    let task = job(
        "6f1c2f9e-0000-4000-8000-000000000000",
        "custom-video",
        "video",
        "generate",
        json!({"prompt": "a cat"}),
        Vec::new(),
        &dir,
    );
    let task_id = task.task_id.clone();
    let submitted = adapter
        .submit(
            task,
            connection("https://router.example.test/v1", "custom-video"),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let handle = submitted.remote_handle.expect("video returns a handle");
    let output = adapter
        .wait(
            &task_id,
            Some(&handle),
            connection("https://router.example.test/v1", "custom-video"),
            ProgressSink::none(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(output.files.len(), 1);
    assert_eq!(output.files[0].media_type, "video/mp4");
    assert_eq!(std::fs::read(&output.files[0].path).unwrap(), video);

    let requests = requests.lock().unwrap();
    let start: Vec<_> = requests
        .iter()
        .filter(|request| request.method == Method::POST)
        .collect();
    assert_eq!(start.len(), 1, "one start call");
    assert_eq!(start[0].url, "https://router.example.test/v1/videos");
    let body = String::from_utf8_lossy(&start[0].body);
    assert!(body.contains("custom-video"), "the model is sent: {body}");
    let poll = requests
        .iter()
        .find(|request| request.url.ends_with("/videos/vid1"))
        .expect("the job is polled by its id");
    assert_eq!(poll.header("authorization"), Some("Bearer test-credential"));
    assert_eq!(
        downloaded.lock().unwrap().len(),
        1,
        "the answer's url is downloaded"
    );
}

#[tokio::test]
async fn a_compatible_family_speech_and_transcription_stay_on_the_openai_package() {
    let dir = work_dir("family-speech");
    let (adapter, requests) = scripted(|request| {
        if request.url.ends_with("/audio/speech") {
            return Reply {
                status: StatusCode::OK,
                body: b"fake-mp3-audio".to_vec(),
            };
        }
        ok_json(json!({"text": "hello there"}))
    });
    let provider_id = "6f1c2f9e-0000-4000-8000-000000000000";
    let speech = run(
        &adapter,
        job(
            provider_id,
            "custom-tts",
            "speech",
            "synthesize",
            json!({"text": "hello"}),
            Vec::new(),
            &dir,
        ),
        "https://router.example.test/v1",
        "custom-tts",
    )
    .await
    .unwrap();
    assert_eq!(speech.files.len(), 1);
    let clip = input(&dir, "clip.mp3", "audio/mpeg", b"fake-mp3-audio");
    let transcription = run(
        &adapter,
        job(
            provider_id,
            "custom-stt",
            "speech",
            "transcribe",
            json!({}),
            vec![clip],
            &dir,
        ),
        "https://router.example.test/v1",
        "custom-stt",
    )
    .await
    .unwrap();
    assert_eq!(transcription.data.as_ref().unwrap()["text"], "hello there");

    let requests = requests.lock().unwrap();
    let urls: Vec<&str> = requests
        .iter()
        .map(|request| request.url.as_str())
        .collect();
    assert_eq!(
        urls,
        [
            "https://router.example.test/v1/audio/speech",
            "https://router.example.test/v1/audio/transcriptions"
        ],
        "the OpenAI package's audio paths serve the family"
    );
    for request in requests.iter() {
        assert_eq!(
            request.header("authorization"),
            Some("Bearer test-credential")
        );
    }
}

#[tokio::test]
async fn the_dim_account_relay_splits_video_from_image_by_family() {
    let dir = work_dir("relay-video");
    let video = b"relay-video-bytes".to_vec();
    let (url, _downloaded) = video_server(video.clone()).await;
    let reply_url = url.clone();
    let (adapter, requests) = scripted(move |request| {
        if request.method == Method::POST && request.url.ends_with("/videos") {
            return ok_json(json!({"id": "vid1"}));
        }
        if request.method == Method::POST {
            return ok_json(json!({"created": 1, "data": [{"b64_json": base64(PNG_HEADER)}]}));
        }
        ok_json(json!({"id": "vid1", "status": "completed", "url": reply_url}))
    });
    // The image model's resolution never moved: generation and edit stay on
    // the OpenAI package's paths with the relay's bearer.
    let generated = run(
        &adapter,
        job(
            "dimcode-api-oauth",
            "arcship-image",
            "image",
            "generate",
            json!({"prompt": "a red circle"}),
            Vec::new(),
            &dir,
        ),
        "https://relay.example.test/v1",
        "arcship-image",
    )
    .await
    .unwrap();
    assert_eq!(generated.files.len(), 1);

    // The relay id matches no vendor row for video, so the model resolves to
    // the family's openai-compatible binding: a multipart start on /videos,
    // a poll by id and the gateway's own content download.
    let task = job(
        "dimcode-api-oauth",
        "arcship-video",
        "video",
        "generate",
        json!({"prompt": "a cat"}),
        Vec::new(),
        &dir,
    );
    let task_id = task.task_id.clone();
    let submitted = adapter
        .submit(
            task,
            connection("https://relay.example.test/v1", "arcship-video"),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let handle = submitted.remote_handle.expect("video returns a handle");
    let output = adapter
        .wait(
            &task_id,
            Some(&handle),
            connection("https://relay.example.test/v1", "arcship-video"),
            ProgressSink::none(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(output.files.len(), 1);
    assert_eq!(std::fs::read(&output.files[0].path).unwrap(), video);

    let requests = requests.lock().unwrap();
    let generation = requests
        .iter()
        .find(|request| request.url.ends_with("/images/generations"))
        .expect("the image generation stays on the OpenAI image path");
    assert_eq!(
        generation.header("authorization"),
        Some("Bearer test-credential")
    );
    let body: Value = serde_json::from_slice(&generation.body).unwrap();
    assert_eq!(
        body["response_format"], "b64_json",
        "the OpenAI package keeps asking the relay for inline bytes"
    );
    assert_eq!(body["model"], "arcship-image");
    let start: Vec<_> = requests
        .iter()
        .filter(|request| request.url.ends_with("/videos"))
        .collect();
    assert_eq!(start.len(), 1, "one video start");
    assert!(
        requests
            .iter()
            .any(|request| request.url.ends_with("/videos/vid1")),
        "the job is polled by its id"
    );
    for request in requests.iter() {
        assert_eq!(
            request.header("authorization"),
            Some("Bearer test-credential"),
            "every relay call carries the account's bearer"
        );
    }
}

#[tokio::test]
async fn a_compatible_family_image_forwards_the_output_format_to_the_wire() {
    // The family binding builds the openai-compatible package, which forwards
    // the caller's provider options to the endpoint under the binding's own
    // namespace: the format a job asks for reaches the request body under the
    // documented wire spelling, because the package never rewrites the key.
    let dir = work_dir("family-image-format");
    let png = [PNG_HEADER, b"format-bytes"].concat();
    let reply = png.clone();
    let (adapter, requests) =
        scripted(move |_| ok_json(json!({"created": 1, "data": [{"b64_json": base64(&reply)}]})));
    let output = run(
        &adapter,
        job(
            "6f1c2f9e-0000-4000-8000-000000000000",
            "custom-image",
            "image",
            "generate",
            json!({"prompt": "a cat", "outputFormat": "webp"}),
            Vec::new(),
            &dir,
        ),
        "https://router.example.test/v1",
        "custom-image",
    )
    .await
    .unwrap();

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(
        request.url,
        "https://router.example.test/v1/images/generations"
    );
    let body: Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(
        body["output_format"], "webp",
        "the output format the job asked for reaches the request body under the wire spelling: {body}"
    );
    assert!(
        body.get("outputFormat").is_none(),
        "the compatible package forwards keys verbatim, so the camelCase spelling never appears: {body}"
    );
    assert_eq!(output.files.len(), 1);
    assert_eq!(std::fs::read(&output.files[0].path).unwrap(), png);
}

#[tokio::test]
async fn a_compatible_family_image_asks_for_inline_bytes_and_reads_them() {
    // The compatible package reads data[].b64_json alone, so the family
    // binding asks its gateway for that shape: without the field the mock
    // answers the API's default data[].url, which the package cannot read;
    // with it the gateway answers inline bytes. The relay never resolves
    // here — `the_dim_account_relay_image_binding_still_serves_seedream`
    // pins its own openai package — and the Seedream word family is refused
    // before either path.
    let dir = work_dir("family-image-inline");
    let png = [PNG_HEADER, b"inline-bytes"].concat();
    let reply = png.clone();
    let (adapter, requests) = scripted(move |request| {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        if body.get("response_format").and_then(Value::as_str) == Some("b64_json") {
            ok_json(json!({"created": 1, "data": [{"b64_json": base64(&reply)}]}))
        } else {
            ok_json(json!({"created": 1, "data": [{"url": "https://router.example.test/img.png"}]}))
        }
    });
    let output = run(
        &adapter,
        job(
            "6f1c2f9e-0000-4000-8000-000000000000",
            "custom-image",
            "image",
            "generate",
            json!({"prompt": "a cat"}),
            Vec::new(),
            &dir,
        ),
        "https://router.example.test/v1",
        "custom-image",
    )
    .await
    .unwrap();

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(
        body["response_format"], "b64_json",
        "the binding asks the gateway for inline bytes: {body}"
    );
    assert_eq!(output.files.len(), 1);
    assert_eq!(std::fs::read(&output.files[0].path).unwrap(), png);
}

#[tokio::test]
async fn a_callers_response_format_wins_over_the_compatible_default() {
    // A job that names its own response_format passes the binding check with
    // the inline format alone: any other value, on either the top-level or
    // the namespaced spelling, is refused by submit itself as invalid input
    // before the job exists, and no request leaves. The control job asks for
    // nothing, and without the default it would send no field at all.
    let dir = work_dir("family-image-caller-format");
    let (adapter, requests) = scripted(move |_| {
        ok_json(json!({"created": 1, "data": [{"b64_json": base64(PNG_HEADER)}]}))
    });
    let provider = "aihubmix";

    // The control job that asks for nothing runs and carries the default.
    run(
        &adapter,
        job(
            provider,
            "qwen-image",
            "image",
            "generate",
            json!({"prompt": "a cat"}),
            Vec::new(),
            &dir,
        ),
        "https://router.example.test/v1",
        "qwen-image",
    )
    .await
    .unwrap();

    // An explicit url is refused at submit, on every spelling and every id.
    for (model_id, provider_options) in [
        ("qwen-image", json!({"response_format": "url"})),
        ("gpt-image-2", json!({"response_format": "url"})),
        (
            "qwen-image",
            json!({"openaiCompatible": {"response_format": "url"}}),
        ),
        (
            "qwen-image",
            json!({"openaiCompatible": {"response_format": 7}}),
        ),
    ] {
        let task = job(
            provider,
            model_id,
            "image",
            "generate",
            json!({"prompt": "a cat", "providerOptions": provider_options}),
            Vec::new(),
            &dir,
        );
        let error = adapter
            .submit(
                task,
                connection("https://router.example.test/v1", model_id),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.code,
            AdapterErrorCode::InvalidInput,
            "{model_id} with {provider_options} is refused by submit itself: {error}"
        );
        assert!(
            error.message.contains("response_format"),
            "the refusal names the field: {error}"
        );
    }

    let requests = requests.lock().unwrap();
    assert_eq!(
        requests.len(),
        1,
        "only the control job ever reaches the gateway"
    );
    let control: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(
        control["response_format"], "b64_json",
        "the job that asked for nothing carries the default: {control}"
    );
}

#[tokio::test]
async fn an_explicit_inline_response_format_reads_the_url_answering_gateway() {
    // The one explicit value the binding accepts on a plain compatible
    // route: the caller asks for inline bytes itself, and the mock is the
    // gateway that answers URLs by default but honors the field — the
    // default the binding would have sent anyway is the caller's own on the
    // wire, and the image reads back.
    let dir = work_dir("family-image-caller-inline");
    let png = [PNG_HEADER, b"caller-inline-bytes"].concat();
    let reply = png.clone();
    let inline = "b64_json".to_owned();
    let (adapter, requests) = scripted(move |request: &Recorded| {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        if body["response_format"] == inline {
            ok_json(json!({"created": 1, "data": [{"b64_json": base64(&reply)}]}))
        } else {
            ok_json(json!({"created": 1, "data": [{"url": "https://cdn.example.test/image.png"}]}))
        }
    });
    let created = "6f1c2f9e-0000-4000-8000-000000000000";
    for provider_options in [
        json!({"response_format": "b64_json"}),
        json!({"openaiCompatible": {"response_format": "b64_json"}}),
    ] {
        let output = run(
            &adapter,
            job(
                created,
                "custom-image",
                "image",
                "generate",
                json!({"prompt": "a cat", "providerOptions": provider_options}),
                Vec::new(),
                &dir,
            ),
            "https://router.example.test/v1",
            "custom-image",
        )
        .await
        .unwrap();
        assert_eq!(output.files.len(), 1);
        assert_eq!(std::fs::read(&output.files[0].path).unwrap(), png);
    }

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    for request in requests.iter() {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(
            body["response_format"], "b64_json",
            "the caller's explicit inline format reaches the wire: {body}"
        );
    }
}

#[tokio::test]
async fn an_inline_answering_model_id_sends_no_response_format_through_the_family() {
    // gpt-image- and chatgpt-image- ids answer inline bytes without being
    // asked (the OpenAI package's rule), so the compatible fallback omits
    // the field for them alone; any other model still asks. The mock is the
    // gateway those ids sit behind: it answers inline bytes whatever the
    // request says.
    let dir = work_dir("family-image-inline-ids");
    let png = [PNG_HEADER, b"inline-id-bytes"].concat();
    let reply = png.clone();
    let (adapter, requests) =
        scripted(move |_| ok_json(json!({"created": 1, "data": [{"b64_json": base64(&reply)}]})));
    let provider = "aihubmix";
    for model_id in ["gpt-image-2", "chatgpt-image-1", "qwen-image"] {
        let output = run(
            &adapter,
            job(
                provider,
                model_id,
                "image",
                "generate",
                json!({"prompt": "a cat"}),
                Vec::new(),
                &dir,
            ),
            "https://router.example.test/v1",
            model_id,
        )
        .await
        .unwrap();
        assert_eq!(output.files.len(), 1);
        assert_eq!(std::fs::read(&output.files[0].path).unwrap(), png);
    }

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    for (index, model_id) in ["gpt-image-2", "chatgpt-image-1", "qwen-image"]
        .iter()
        .enumerate()
    {
        let body: Value = serde_json::from_slice(&requests[index].body).unwrap();
        if model_id.starts_with("qwen-") {
            assert_eq!(
                body["response_format"], "b64_json",
                "the control model still asks for inline bytes: {body}"
            );
        } else {
            assert!(
                body.get("response_format").is_none(),
                "{model_id} sends no response_format: {body}"
            );
        }
    }
}

#[tokio::test]
async fn a_strict_gpt_image_endpoint_never_sees_response_format() {
    // The strict GPT Image request contract: the endpoint rejects a request
    // carrying `response_format` at all, because the prefixed models answer
    // inline bytes without being asked. Every one of the inline-answering
    // ids — bare or behind the vendor namespace a gateway adds — omits the
    // field, whether the job asks for nothing or names the inline format
    // itself in either spelling: the explicit value is redundant, so it is
    // dropped with the default rather than forwarded into a 400.
    let dir = work_dir("family-image-strict-gpt");
    let png = [PNG_HEADER, b"strict-gpt-bytes"].concat();
    let reply = png.clone();
    let (adapter, requests) = scripted(move |request: &Recorded| {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        if body.get("response_format").is_some() {
            return Reply {
                status: StatusCode::BAD_REQUEST,
                body: br#"{"error":{"message":"Unrecognized request argument: response_format"}}"#
                    .to_vec(),
            };
        }
        ok_json(json!({"created": 1, "data": [{"b64_json": base64(&reply)}]}))
    });
    let provider = "aihubmix";
    let mut combinations = Vec::new();
    for model_id in ["gpt-image-2", "chatgpt-image-1", "openai/gpt-image-2"] {
        combinations.push((model_id, json!({})));
        combinations.push((model_id, json!({"response_format": "b64_json"})));
        combinations.push((
            model_id,
            json!({"openaiCompatible": {"response_format": "b64_json"}}),
        ));
    }
    for (model_id, provider_options) in &combinations {
        let output = run(
            &adapter,
            job(
                provider,
                model_id,
                "image",
                "generate",
                json!({"prompt": "a cat", "outputFormat": "webp", "providerOptions": provider_options}),
                Vec::new(),
                &dir,
            ),
            "https://router.example.test/v1",
            model_id,
        )
        .await
        .unwrap();
        assert_eq!(output.files.len(), 1, "{model_id} with {provider_options}");
        assert_eq!(std::fs::read(&output.files[0].path).unwrap(), png);
    }

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), combinations.len());
    for (index, (model_id, provider_options)) in combinations.iter().enumerate() {
        let body: Value = serde_json::from_slice(&requests[index].body).unwrap();
        assert!(
            body.get("response_format").is_none(),
            "{model_id} with {provider_options} sends no response_format: {body}"
        );
        assert_eq!(
            body["output_format"], "webp",
            "the output format reaches the wire under the documented spelling: {body}"
        );
    }
}

#[tokio::test]
async fn a_created_providers_gpt_image_ids_carry_no_compatible_image_binding() {
    // A created provider's UUID carries no verified response contract, so
    // the image operations of an inline-answering id are refused on it:
    // the binding strips `response_format` for these ids, and the mock is
    // the gateway that answers data[].url by default when the field is
    // absent — a shape the package never reads back, so a listed operation
    // would bill a generation that produces no image. Neither image
    // operation is listed, submit refuses both before the job exists —
    // after which no wait can start, as with every image exclusion — and
    // not one request leaves. A non-prefixed id on the same provider keeps
    // the family fallback: the exclusion is the inline-answering ids.
    let created = "6f1c2f9e-0000-4000-8000-000000000000";
    let adapter = MediaAdapter::new();
    for model_id in [
        "gpt-image-2",
        "chatgpt-image-1",
        "openai/gpt-image-2",
        "custom-image",
    ] {
        let model = ModelId {
            provider_id: created.to_owned(),
            model_id: model_id.to_owned(),
        };
        let names = operation_names(&adapter, &model, Some(ModelProtocol::OpenaiCompatible));
        if model_id == "custom-image" {
            assert!(
                names.contains(&"image.generate".to_owned())
                    && names.contains(&"image.edit".to_owned()),
                "a non-prefixed id keeps the image operations: {names:?}"
            );
        } else {
            assert!(
                !names.contains(&"image.generate".to_owned())
                    && !names.contains(&"image.edit".to_owned()),
                "{model_id} lists no image operation: {names:?}"
            );
            assert!(
                names.contains(&"video.generate".to_owned()),
                "the refusal is the image operations alone: {names:?}"
            );
        }
    }

    let dir = work_dir("created-gpt-image");
    let (scripted_adapter, requests) = scripted(|request| {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        if body.get("response_format").and_then(Value::as_str) == Some("b64_json") {
            ok_json(json!({"created": 1, "data": [{"b64_json": base64(PNG_HEADER)}]}))
        } else {
            // The URL-default gateway: without the field the answer is a
            // link, never inline bytes.
            ok_json(json!({"created": 1, "data": [{"url": "https://cdn.example.test/image.png"}]}))
        }
    });
    for (model_id, operation) in [
        ("gpt-image-2", "generate"),
        ("gpt-image-2", "edit"),
        ("chatgpt-image-1", "generate"),
        ("openai/gpt-image-2", "generate"),
    ] {
        let task = job(
            created,
            model_id,
            "image",
            operation,
            json!({"prompt": "a cat"}),
            Vec::new(),
            &dir,
        );
        let error = scripted_adapter
            .submit(
                task,
                connection("https://router.example.test/v1", model_id),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.code,
            AdapterErrorCode::Unavailable,
            "{model_id} image.{operation} submit is refused: {error}"
        );
    }
    assert!(
        requests.lock().unwrap().is_empty(),
        "a refused combination sends no upstream request"
    );

    // The control on the same URL-default gateway: the non-prefixed id
    // still submits and asks for inline bytes, so its image reads back.
    let output = run(
        &scripted_adapter,
        job(
            created,
            "custom-image",
            "image",
            "generate",
            json!({"prompt": "a cat"}),
            Vec::new(),
            &dir,
        ),
        "https://router.example.test/v1",
        "custom-image",
    )
    .await
    .unwrap();
    assert_eq!(output.files.len(), 1);
    let requests = requests.lock().unwrap();
    assert_eq!(
        requests.len(),
        1,
        "only the control job reaches the gateway"
    );
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(
        body["response_format"], "b64_json",
        "the non-prefixed id still asks its gateway for inline bytes: {body}"
    );
}

#[tokio::test]
async fn the_dim_account_relay_listing_comes_from_the_compatible_family() {
    // The relay id matches no vendor row, so its listing is the family's:
    // image stays (with the OpenAI package serving it), and the video,
    // speech and transcription statements the family serves appear beside it.
    let relay = ModelId {
        provider_id: "dimcode-api-oauth".into(),
        model_id: "arcship-image".into(),
    };
    let names: Vec<String> = MediaAdapter::new()
        .operations(&relay, Some(ModelProtocol::OpenaiCompatible))
        .into_iter()
        .map(|operation| format!("{}.{}", operation.category, operation.operation))
        .collect();
    assert_eq!(
        names,
        vec![
            "realtime.voice",
            "image.generate",
            "image.edit",
            "video.generate",
            "speech.synthesize",
            "speech.transcribe"
        ],
        "the family answers every operation for a compatible route"
    );
}

/// The operation names one adapter listing carries, in `<category>.<operation>`
/// form.
fn operation_names(
    adapter: &MediaAdapter,
    model: &ModelId,
    protocol: Option<ModelProtocol>,
) -> Vec<String> {
    adapter
        .operations(model, protocol)
        .into_iter()
        .map(|operation| format!("{}.{}", operation.category, operation.operation))
        .collect()
}

#[tokio::test]
async fn the_ark_video_word_family_carries_no_compatible_binding() {
    // #1927 routes the Ark word family per provider: the Dim account
    // relay declares the Ark route in the model name, so its seedance ids
    // bind to the bytedance package and the submit starts the task protocol;
    // a created provider carries no such declaration, so listing and submit
    // refuse the same ids together.
    let adapter = MediaAdapter::new();
    for model_id in ["seedance-2.0", "doubao-seedance-1-0-pro-250528"] {
        let model = ModelId {
            provider_id: "dimcode-api-oauth".to_owned(),
            model_id: model_id.to_owned(),
        };
        for protocol in [Some(ModelProtocol::OpenaiCompatible), None] {
            let names = operation_names(&adapter, &model, protocol);
            assert!(
                names.contains(&"video.generate".to_owned()),
                "dimcode-api-oauth/{model_id} ({protocol:?}) lists video.generate: {names:?}"
            );
        }

        let dir = work_dir("ark-video");
        let (scripted_adapter, requests) = scripted(|request| {
            if request.method == Method::POST {
                return ok_json(json!({"id": "ark-task-1"}));
            }
            ok_json(json!({}))
        });
        let task = job(
            "dimcode-api-oauth",
            model_id,
            "video",
            "generate",
            json!({"prompt": "a cat"}),
            Vec::new(),
            &dir,
        );
        let submitted = scripted_adapter
            .submit(
                task,
                connection("https://router.example.test/v1", model_id),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(
            submitted.remote_handle.is_some(),
            "dimcode-api-oauth/{model_id} submit starts the Ark task"
        );
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 1, "the relay seedance starts one task");
        assert!(
            requests[0].url.ends_with("/contents/generations/tasks"),
            "the start posts to the Ark task route: {}",
            requests[0].url
        );
        let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(
            body["model"], model_id,
            "the Ark body carries the model id as given: {body}"
        );
    }

    for (provider_id, model_id) in [
        ("6f1c2f9e-0000-4000-8000-000000000000", "seedance-2.0"),
        (
            "6f1c2f9e-0000-4000-8000-000000000000",
            "doubao-seedance-1-0-pro-250528",
        ),
    ] {
        let model = ModelId {
            provider_id: provider_id.to_owned(),
            model_id: model_id.to_owned(),
        };
        for protocol in [Some(ModelProtocol::OpenaiCompatible), None] {
            let names = operation_names(&adapter, &model, protocol);
            assert!(
                !names.contains(&"video.generate".to_owned()),
                "{provider_id}/{model_id} ({protocol:?}) lists no video.generate: {names:?}"
            );
            assert!(
                names.contains(&"image.generate".to_owned()),
                "the exclusion is the video operation alone: {names:?}"
            );
        }

        let dir = work_dir("ark-video");
        let (scripted_adapter, requests) = scripted(|_| ok_json(json!({})));
        let task = job(
            provider_id,
            model_id,
            "video",
            "generate",
            json!({"prompt": "a cat"}),
            Vec::new(),
            &dir,
        );
        let error = scripted_adapter
            .submit(
                task,
                connection("https://router.example.test/v1", model_id),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.code,
            AdapterErrorCode::Unavailable,
            "{provider_id}/{model_id} submit is refused: {error}"
        );
        assert!(
            requests.lock().unwrap().is_empty(),
            "a refused submit sends no request"
        );
    }
}

#[tokio::test]
async fn a_duration_beyond_the_ark_wire_type_is_refused_before_the_create_request() {
    // Review 6170738534: the Ark body carries `durationSeconds` as an
    // unsigned 32-bit value. The conversion itself refuses a larger value as
    // invalid input rather than truncating it into a different duration; this
    // reaches the adapter directly, past the schema the daemon applies first.
    let (adapter, requests) = scripted(|_| ok_json(json!({"id": "cgt-1"})));
    let dir = work_dir("ark-duration-wire");
    let task = job(
        "bytedance",
        "ep-20261203120000-abc123",
        "video",
        "generate",
        json!({"prompt": "a paper boat on a pond", "durationSeconds": u32::MAX as u64 + 1}),
        Vec::new(),
        &dir,
    );
    let error = adapter
        .submit(
            task,
            connection(
                "https://ark.example.test/api/v3",
                "ep-20261203120000-abc123",
            ),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(
        error.code,
        AdapterErrorCode::InvalidInput,
        "a duration beyond u32 is invalid input: {error}"
    );
    assert!(
        requests.lock().unwrap().is_empty(),
        "the refused duration starts no create request"
    );
}

#[tokio::test]
async fn a_non_ark_compatible_video_model_still_runs_on_the_family() {
    // minimax-h3 is the compatible family's own shape, so the exclusion does
    // not reach it: video.generate stays listed and submit still starts the
    // job, on the relay and on a created provider.
    let adapter = MediaAdapter::new();
    for provider_id in ["dimcode-api-oauth", "6f1c2f9e-0000-4000-8000-000000000000"] {
        let model = ModelId {
            provider_id: provider_id.to_owned(),
            model_id: "minimax-h3".into(),
        };
        let names = operation_names(&adapter, &model, Some(ModelProtocol::OpenaiCompatible));
        assert!(
            names.contains(&"video.generate".to_owned()),
            "{provider_id}/minimax-h3 keeps video.generate: {names:?}"
        );

        let dir = work_dir("h3-video");
        let (scripted_adapter, _) = scripted(|request| {
            if request.method == Method::POST {
                return ok_json(json!({"id": "vid1"}));
            }
            ok_json(json!({}))
        });
        let task = job(
            provider_id,
            "minimax-h3",
            "video",
            "generate",
            json!({"prompt": "a cat"}),
            Vec::new(),
            &dir,
        );
        let submitted = scripted_adapter
            .submit(
                task,
                connection("https://router.example.test/v1", "minimax-h3"),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(
            submitted.remote_handle.is_some(),
            "{provider_id}/minimax-h3 submit starts the job"
        );
    }
}

#[tokio::test]
async fn a_bundled_provider_outside_the_whitelist_serves_no_media() {
    // A rowless bundled provider id is no created provider: the fallback
    // whitelist refuses every one of them — the media vendors the catalog
    // carries without a row, and the gateways whose image API nothing in
    // this build can read — so they report adapter rather than answering
    // generic endpoints the vendor never documented.
    let adapter = MediaAdapter::new();
    for provider_id in [
        "adobe-firefly",
        "alibaba-dashscope",
        "amazon-speech",
        "beatoven",
        "d-id",
        "fish-audio",
        "heygen",
        "ibm-watson-speech",
        "ideogram",
        "mubert",
        "musicapi-ai",
        "pika",
        "pixverse",
        "playht",
        "reve-ai",
        "sarvam-ai",
        "soniox",
        "speechmatics",
        "step-plan",
        "stepfun",
        "suno",
        "synthesia",
        "tavus",
        "vidu",
    ] {
        for protocol in [Some(ModelProtocol::OpenaiCompatible), None] {
            let names = operation_names(
                &adapter,
                &ModelId {
                    provider_id: provider_id.to_owned(),
                    model_id: "vendor-media".into(),
                },
                protocol,
            );
            assert_eq!(
                names,
                vec!["realtime.voice"],
                "{provider_id} ({protocol:?}) serves no media operation"
            );
        }
    }
    // The gateways with image entries the compatible package cannot read are
    // the same refusal, whatever the model id spells.
    for provider_id in [
        "siliconflow",
        "siliconflow-com",
        "openrouter",
        "together-ai",
        "vercel-ai-gateway",
        "runware",
        "piapi",
        "eachlabs",
        "apiframe",
        "atlas-cloud-ai",
        "azure-speech",
        "nvidia",
        "302-ai",
        "qiniu",
        "jiekou",
        "dmxapi",
    ] {
        for protocol in [Some(ModelProtocol::OpenaiCompatible), None] {
            let names = operation_names(
                &adapter,
                &ModelId {
                    provider_id: provider_id.to_owned(),
                    model_id: "Kwai-Kolors/Kolors".into(),
                },
                protocol,
            );
            assert_eq!(
                names,
                vec!["realtime.voice"],
                "{provider_id} ({protocol:?}) serves no media operation"
            );
        }

        let dir = work_dir("bundled-outside-whitelist");
        let (scripted_adapter, requests) = scripted(|_| ok_json(json!({})));
        let task = job(
            provider_id,
            "Kwai-Kolors/Kolors",
            "image",
            "generate",
            json!({"prompt": "a cat"}),
            Vec::new(),
            &dir,
        );
        let error = scripted_adapter
            .submit(
                task,
                connection("https://gateway.example.test/v1", "Kwai-Kolors/Kolors"),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.code,
            AdapterErrorCode::Unavailable,
            "{provider_id} submit is refused: {error}"
        );
        assert!(
            requests.lock().unwrap().is_empty(),
            "{provider_id}: a refused submit sends no request"
        );
    }
}

#[tokio::test]
async fn the_whitelisted_providers_keep_the_family_fallback() {
    // The fallback's only admissions: a created provider's canonical
    // lowercase UUID, the Dim account relay, and the two aggregator gateways
    // this build carries contract tests for. A UUID that is not canonical
    // is no created provider either.
    let adapter = MediaAdapter::new();
    let created = "6f1c2f9e-0000-4000-8000-000000000000";
    for provider_id in [created, "aihubmix", "zenmux"] {
        let names = operation_names(
            &adapter,
            &ModelId {
                provider_id: provider_id.to_owned(),
                model_id: "vendor-media".into(),
            },
            Some(ModelProtocol::OpenaiCompatible),
        );
        assert!(
            names.contains(&"video.generate".to_owned()),
            "{provider_id} keeps the family fallback: {names:?}"
        );
    }
    let relay = ModelId {
        provider_id: "dimcode-api-oauth".into(),
        model_id: "vendor-media".into(),
    };
    let names = operation_names(&adapter, &relay, Some(ModelProtocol::OpenaiCompatible));
    assert!(
        names.contains(&"image.generate".to_owned()),
        "the relay keeps its image fallback: {names:?}"
    );

    // Uppercase letters in an otherwise-UUID id are no canonical created
    // provider, and the workaround of a created provider's id colliding
    // with a bundled one does not exist either.
    for provider_id in [
        "6F1C2F9E-0000-4000-8000-000000000000",
        "custom-provider",
        "openai-codex",
    ] {
        let names = operation_names(
            &adapter,
            &ModelId {
                provider_id: provider_id.to_owned(),
                model_id: "vendor-media".into(),
            },
            Some(ModelProtocol::OpenaiCompatible),
        );
        assert_eq!(
            names,
            vec!["realtime.voice"],
            "{provider_id} serves no media operation"
        );
    }
}

#[tokio::test]
async fn the_seedream_image_word_family_carries_no_compatible_binding() {
    // The generic image fallback is the exclusion's only reach: a Seedream
    // endpoint answers image URLs by default and the compatible package reads
    // inline b64_json alone, so listing and submit refuse the model together
    // on a created provider. The Dim account relay is not the generic
    // fallback: its image generation stays on the OpenAI package.
    let adapter = MediaAdapter::new();
    let created = "6f1c2f9e-0000-4000-8000-000000000000";
    for model_id in ["seedream-5.0", "doubao-seedream-4-0-250828"] {
        let model = ModelId {
            provider_id: created.to_owned(),
            model_id: model_id.to_owned(),
        };
        for protocol in [Some(ModelProtocol::OpenaiCompatible), None] {
            let names = operation_names(&adapter, &model, protocol);
            assert!(
                !names.contains(&"image.generate".to_owned())
                    && !names.contains(&"image.edit".to_owned()),
                "{model_id} ({protocol:?}) lists no image operation: {names:?}"
            );
            assert!(
                names.contains(&"video.generate".to_owned()),
                "the exclusion is the image operations alone: {names:?}"
            );
        }
    }
    for model_id in ["seedream5", "seedreaming"] {
        let model = ModelId {
            provider_id: created.to_owned(),
            model_id: model_id.to_owned(),
        };
        let names = operation_names(&adapter, &model, Some(ModelProtocol::OpenaiCompatible));
        assert!(
            names.contains(&"image.generate".to_owned()),
            "only a whole seedream word is refused: {names:?}"
        );
    }
    let relay = ModelId {
        provider_id: "dimcode-api-oauth".into(),
        model_id: "seedream-5.0".into(),
    };
    for protocol in [Some(ModelProtocol::OpenaiCompatible), None] {
        let names = operation_names(&adapter, &relay, protocol);
        assert!(
            names.contains(&"image.generate".to_owned())
                && names.contains(&"image.edit".to_owned()),
            "the relay's seedream stays on the OpenAI package ({protocol:?}): {names:?}"
        );
    }

    for model_id in ["seedream-5.0", "doubao-seedream-4-0-250828"] {
        let dir = work_dir("seedream-image");
        let (scripted_adapter, requests) = scripted(|_| {
            ok_json(json!({"created": 1, "data": [{"b64_json": base64(PNG_HEADER)}]}))
        });
        let task = job(
            created,
            model_id,
            "image",
            "generate",
            json!({"prompt": "a cat"}),
            Vec::new(),
            &dir,
        );
        let error = scripted_adapter
            .submit(
                task,
                connection("https://router.example.test/v1", model_id),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.code,
            AdapterErrorCode::Unavailable,
            "{model_id} submit is refused: {error}"
        );
        assert!(
            requests.lock().unwrap().is_empty(),
            "a refused image submit sends no request"
        );
    }
}

#[tokio::test]
async fn the_ark_video_exclusion_reaches_the_video_wait_binding() {
    // wait re-resolves the binding on the way to a video poll, through the
    // same check submit applies: the Ark video exclusion is the one this
    // exercises. The Seedream image exclusion has no public wait path —
    // submit refuses the model before a job exists — so the video handle is
    // the structure the wait path offers.
    let dir = work_dir("seedream-wait");
    let (adapter, requests) = scripted(|_| ok_json(json!({})));
    let video_job = job(
        "6f1c2f9e-0000-4000-8000-000000000000",
        "seedance-2.0",
        "video",
        "generate",
        json!({"prompt": "a cat"}),
        Vec::new(),
        &dir,
    );
    let handle = json!({
        "operation": {"id": "vid1"},
        "job": serde_json::to_value(&video_job).unwrap(),
        "started_at": SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs(),
    });
    let error = adapter
        .wait(
            &video_job.task_id,
            Some(&handle.to_string()),
            connection("https://router.example.test/v1", "seedance-2.0"),
            ProgressSink::none(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(
        error.code,
        AdapterErrorCode::Unavailable,
        "wait refuses the model through the same binding check: {error}"
    );
    assert!(
        requests.lock().unwrap().is_empty(),
        "a refused wait sends no request"
    );
}

#[tokio::test]
async fn the_dim_account_relay_image_binding_still_serves_seedream() {
    // The relay resolves image generation to the OpenAI package, whose
    // requests ask for inline bytes; a seedream model id does not leave that
    // resolution, so the call pins the OpenAI image path as before.
    let dir = work_dir("relay-seedream");
    let (adapter, requests) =
        scripted(|_| ok_json(json!({"created": 1, "data": [{"b64_json": base64(PNG_HEADER)}]})));
    let output = run(
        &adapter,
        job(
            "dimcode-api-oauth",
            "seedream-5.0",
            "image",
            "generate",
            json!({"prompt": "a cat"}),
            Vec::new(),
            &dir,
        ),
        "https://relay.example.test/v1",
        "seedream-5.0",
    )
    .await
    .unwrap();
    assert_eq!(output.files.len(), 1);

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1, "the relay image generation runs");
    let request = &requests[0];
    assert!(
        request.url.ends_with("/images/generations"),
        "the relay keeps the OpenAI image path: {}",
        request.url
    );
    let body: Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(
        body["response_format"], "b64_json",
        "the OpenAI package keeps asking the relay for inline bytes: {body}"
    );
    assert_eq!(body["model"], "seedream-5.0");
}

#[tokio::test]
async fn the_relay_keeps_serving_the_models_the_catalog_recognizes_as_media() {
    // The catalog recognition answers operations alone; the binding answers
    // availability. The relay's seedream image ids stay served on the OpenAI
    // package — the seedream exclusion reaches the generic fallback alone —
    // the Ark video ids the recognition pins are served on the relay's
    // bytedance binding, and minimax-h3 stays served on the family.
    let adapter = MediaAdapter::new();
    for protocol in [Some(ModelProtocol::OpenaiCompatible), None] {
        for model_id in ["seedream-5.0", "doubao-seedream-4-0-250828"] {
            let names = operation_names(
                &adapter,
                &ModelId {
                    provider_id: "dimcode-api-oauth".into(),
                    model_id: model_id.into(),
                },
                protocol,
            );
            assert!(
                names.contains(&"image.generate".to_owned())
                    && names.contains(&"image.edit".to_owned()),
                "the relay's {model_id} image operations stay served ({protocol:?}): {names:?}"
            );
        }
        for model_id in ["seedance-2.0", "doubao-seedance-1-0-pro-250528"] {
            let names = operation_names(
                &adapter,
                &ModelId {
                    provider_id: "dimcode-api-oauth".into(),
                    model_id: model_id.into(),
                },
                protocol,
            );
            assert!(
                names.contains(&"video.generate".to_owned()),
                "the relay's {model_id} is served on the Ark route ({protocol:?}): {names:?}"
            );
        }
        let names = operation_names(
            &adapter,
            &ModelId {
                provider_id: "dimcode-api-oauth".into(),
                model_id: "minimax-h3-max".into(),
            },
            protocol,
        );
        assert!(
            names.contains(&"video.generate".to_owned()),
            "the relay's minimax-h3-max stays served ({protocol:?}): {names:?}"
        );
    }
}

#[tokio::test]
async fn the_minimax_rows_bind_the_native_h3_models_to_their_own_packages() {
    // #1928: the four MiniMax catalog providers are vendor rows whose aimux
    // overlay serves the native H3 ids alone. The binding is the row's
    // package and options namespace, and the row's credential travels the
    // `x-api-key` header the catalog declares, which the provider
    // construction bridges onto the package's Bearer scheme.
    use dim_modality_aimux::vendor::{Operation, Package, binding};
    let rows = [
        ("minimax", "minimax"),
        ("minimax-cn", "minimax_cn"),
        ("minimax-coding-plan", "minimax_coding_plan"),
        ("minimax-cn-coding-plan", "minimax_cn_coding_plan"),
    ];
    for (provider_id, aimux) in rows {
        for model_id in [
            "MiniMax-H3",
            "MiniMax-H3-Highspeed",
            "MiniMax-H3-Lite",
            "MiniMax-H3-Max",
        ] {
            for protocol in [Some(ModelProtocol::OpenaiCompatible), None] {
                let resolved = binding(provider_id, model_id, protocol, Operation::Video)
                    .unwrap_or_else(|error| panic!("{provider_id}/{model_id} video: {error}"));
                assert!(
                    matches!(resolved.package, Package::Preset(name) if name == aimux),
                    "{provider_id}/{model_id} binds its own package: {:?}",
                    resolved.package
                );
                assert_eq!(resolved.options, "minimax");
                assert_eq!(resolved.credential_header, Some("x-api-key"));
            }
        }
        for model_id in ["MiniMax-H3-Image", "MiniMax-H3-Image-Highspeed"] {
            let resolved = binding(
                provider_id,
                model_id,
                Some(ModelProtocol::OpenaiCompatible),
                Operation::Image,
            )
            .unwrap_or_else(|error| panic!("{provider_id}/{model_id} image: {error}"));
            assert!(
                matches!(resolved.package, Package::Preset(name) if name == aimux),
                "{provider_id}/{model_id} binds its own package: {:?}",
                resolved.package
            );
            assert_eq!(resolved.options, "minimax");
            assert_eq!(resolved.credential_header, Some("x-api-key"));
        }
        // The rows declare no speech or transcription at all.
        for operation in [Operation::Speech, Operation::Transcription] {
            assert!(
                binding(
                    provider_id,
                    "MiniMax-H3",
                    Some(ModelProtocol::OpenaiCompatible),
                    operation
                )
                .is_err(),
                "{provider_id} serves no {operation:?}"
            );
        }
    }
    // A provider id that is not in the catalog has no row.
    assert!(
        dim_modality_aimux::vendor::vendor("minimax-fr").is_none(),
        "minimax-fr is no vendor row"
    );
}

#[tokio::test]
async fn the_minimax_rows_refuse_the_legacy_image_and_video_ids() {
    // #1928: minimax's legacy image-01 and video-01 are catalog entries the
    // aimux overlay would fall back to the OpenAI-compatible base preset —
    // which executes them with real credentials — so the row narrows its
    // availability to the six native ids and refuses these two. Without the
    // narrowing the row's binding would list them as available, which is
    // the failure this test pins; on a build before the rows existed the
    // same assertions pass vacuously because the fallback refused them.
    use dim_modality_aimux::vendor::{Operation, binding};
    let adapter = MediaAdapter::new();
    for provider_id in [
        "minimax",
        "minimax-cn",
        "minimax-coding-plan",
        "minimax-cn-coding-plan",
    ] {
        assert!(
            binding(
                provider_id,
                "image-01",
                Some(ModelProtocol::OpenaiCompatible),
                Operation::Image
            )
            .is_err(),
            "{provider_id}/image-01 is refused by the narrowing"
        );
        assert!(
            binding(
                provider_id,
                "video-01",
                Some(ModelProtocol::OpenaiCompatible),
                Operation::Video
            )
            .is_err(),
            "{provider_id}/video-01 is refused by the narrowing"
        );
    }
    for model_id in ["image-01", "video-01"] {
        let names = operation_names(
            &adapter,
            &ModelId {
                provider_id: "minimax".into(),
                model_id: model_id.into(),
            },
            Some(ModelProtocol::OpenaiCompatible),
        );
        assert!(
            !names.contains(&"image.generate".to_owned())
                && !names.contains(&"image.edit".to_owned())
                && !names.contains(&"video.generate".to_owned()),
            "minimax/{model_id} lists no media operation: {names:?}"
        );
    }
}

#[tokio::test]
async fn the_minimax_rows_refuse_the_legacy_ids_on_submit_and_wait_with_no_outbound() {
    // The narrowing is one decision operations, submit and wait all read
    // (#1928): a legacy id's submission never reaches the network.
    let (adapter, requests) = scripted(|_| ok_json(json!({})));
    let dir = work_dir("minimax-legacy-refused");
    for (model_id, category, operation) in [
        ("image-01", "image", "generate"),
        ("video-01", "video", "generate"),
    ] {
        let error = adapter
            .submit(
                job(
                    "minimax",
                    model_id,
                    category,
                    operation,
                    json!({"prompt": "a cat"}),
                    Vec::new(),
                    &dir,
                ),
                connection("https://api.minimax.io/v1", model_id),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.code,
            AdapterErrorCode::Unavailable,
            "minimax/{model_id} submit is refused: {error}"
        );
        // A wait that resolves the record's own model (the recovery path)
        // reads the same narrowing: the legacy id is refused there too.
        let handle = serde_json::to_string(&json!({
            "operation": {"id": "mm-refused"},
            "job": {
                "task_id": "legacy-wait",
                "category": category,
                "operation": operation,
                "model": {"providerId": "minimax", "modelId": model_id},
                "params": {"prompt": "a cat"},
                "files": [],
                "work_dir": dir.to_string_lossy(),
            },
            "started_at": 1,
        }))
        .unwrap();
        let error = adapter
            .wait(
                "legacy-wait",
                Some(&handle),
                connection("https://api.minimax.io/v1", model_id),
                ProgressSink::none(),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.code,
            AdapterErrorCode::Unavailable,
            "minimax/{model_id} wait is refused: {error}"
        );
    }
    assert!(
        requests.lock().unwrap().is_empty(),
        "a refused legacy id sends no upstream request"
    );
}

#[tokio::test]
async fn the_bytedance_row_binds_its_models_to_the_ark_package() {
    // #1927: the official bytedance catalog provider is a vendor row: the
    // Ark package serves every media id it carries, image and video alike,
    // under the `bytedance` providerOptions namespace.
    use dim_modality_aimux::vendor::{Operation, Package, binding};
    for model_id in [
        "doubao-seedance-1-0-pro-250528",
        "doubao-seedream-4-0-250828",
        "any-opaque-relay-shaped-id",
    ] {
        for (operation, label) in [(Operation::Image, "image"), (Operation::Video, "video")] {
            for protocol in [Some(ModelProtocol::OpenaiCompatible), None] {
                let resolved = binding("bytedance", model_id, protocol, operation)
                    .unwrap_or_else(|error| panic!("bytedance/{model_id} {label}: {error}"));
                assert!(
                    matches!(resolved.package, Package::Preset("bytedance")),
                    "bytedance/{model_id} {label} binds the Ark package: {:?}",
                    resolved.package
                );
                assert_eq!(resolved.options, "bytedance");
            }
        }
    }
    let adapter = MediaAdapter::new();
    let names = operation_names(
        &adapter,
        &ModelId {
            provider_id: "bytedance".into(),
            model_id: "doubao-seedance-1-0-pro-250528".into(),
        },
        Some(ModelProtocol::OpenaiCompatible),
    );
    assert!(
        names.contains(&"video.generate".to_owned())
            && names.contains(&"image.generate".to_owned())
            && names.contains(&"image.edit".to_owned()),
        "the bytedance row lists image and video operations: {names:?}"
    );
}

#[tokio::test]
async fn the_ark_and_seedream_refusals_stay_pinned_on_the_gateways_and_created_providers() {
    // #1927 narrows the exclusions rather than deleting them: aihubmix,
    // zenmux and a created provider keep refusing the Ark video and
    // Seedream image word families, and only the Dim account relay's
    // seedance video ids open to the bytedance package.
    let adapter = MediaAdapter::new();
    let uuid = "6f1c2f9e-0000-4000-8000-000000000000";
    for provider_id in ["aihubmix", "zenmux", uuid] {
        for model_id in ["seedance-2.0", "doubao-seedance-1-0-pro-250528"] {
            let names = operation_names(
                &adapter,
                &ModelId {
                    provider_id: provider_id.into(),
                    model_id: model_id.into(),
                },
                Some(ModelProtocol::OpenaiCompatible),
            );
            assert!(
                !names.contains(&"video.generate".to_owned()),
                "{provider_id}/{model_id} stays refused: {names:?}"
            );
        }
        for model_id in ["seedream-5.0", "doubao-seedream-4-0-250828"] {
            let names = operation_names(
                &adapter,
                &ModelId {
                    provider_id: provider_id.into(),
                    model_id: model_id.into(),
                },
                Some(ModelProtocol::OpenaiCompatible),
            );
            assert!(
                !names.contains(&"image.generate".to_owned()),
                "{provider_id}/{model_id} stays refused: {names:?}"
            );
        }
    }
    assert!(
        operation_names(
            &adapter,
            &ModelId {
                provider_id: "dimcode-api-oauth".into(),
                model_id: "seedance-2.0".into(),
            },
            Some(ModelProtocol::OpenaiCompatible),
        )
        .contains(&"video.generate".to_owned()),
        "the relay's seedance-2.0 opens to the Ark route"
    );

    // A refused submission sends nothing upstream.
    let (scripted_adapter, requests) = scripted(|_| ok_json(json!({})));
    let dir = work_dir("ark-refusal-pinned");
    for (provider_id, model_id, category, operation) in [
        ("aihubmix", "seedance-2.0", "video", "generate"),
        ("zenmux", "seedance-2.0", "video", "generate"),
        (uuid, "seedance-2.0", "video", "generate"),
        ("aihubmix", "seedream-5.0", "image", "generate"),
        (uuid, "seedream-5.0", "image", "generate"),
    ] {
        let error = scripted_adapter
            .submit(
                job(
                    provider_id,
                    model_id,
                    category,
                    operation,
                    json!({"prompt": "a cat"}),
                    Vec::new(),
                    &dir,
                ),
                connection("https://router.example.test/v1", model_id),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.code,
            AdapterErrorCode::Unavailable,
            "{provider_id}/{model_id} is refused: {error}"
        );
    }
    assert!(
        requests.lock().unwrap().is_empty(),
        "every refused combination sends no upstream request"
    );
}

#[tokio::test]
async fn the_minimax_credential_bridges_from_x_api_key_to_the_bearer_scheme() {
    // #1928: MiniMax's catalog rows authenticate with `x-api-key` while the
    // package sends a Bearer token. The connection parser leaves the value
    // in the custom header, and the provider construction moves it across —
    // same source, same request — so the wire carries one credential
    // spelling: the Bearer token, with no `x-api-key` header left over.
    let (adapter, requests) = scripted(|_| {
        ok_json(json!({"task_id": "mm-task-1", "base_resp": {"status_code": 0, "status_msg": ""}}))
    });
    let mut connection = connection("https://api.minimax.io/v1", "MiniMax-H3");
    if let ModelConnection::Http(http) = &mut connection.resolved.connection {
        http.bearer = None;
        http.headers
            .insert("x-api-key".to_owned(), CREDENTIAL.to_owned());
    }
    adapter
        .submit(
            job(
                "minimax",
                "MiniMax-H3",
                "video",
                "generate",
                json!({"prompt": "a paper boat", "durationSeconds": 4}),
                Vec::new(),
                &work_dir("minimax-bridge"),
            ),
            connection,
            CancellationToken::new(),
        )
        .await
        .unwrap();

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1, "one create request: {requests:?}");
    let request = &requests[0];
    assert!(
        request.url.ends_with("/v2/video_generation"),
        "the native MiniMax route: {}",
        request.url
    );
    assert_eq!(
        request.header("authorization"),
        Some("Bearer test-credential"),
        "the bridged credential travels as the Bearer token"
    );
    assert_eq!(
        request.header("x-api-key"),
        None,
        "the custom spelling leaves the wire once bridged"
    );
}

#[tokio::test]
async fn the_minimax_credential_stays_out_of_an_upstream_error() {
    // A provider answers a 401 in its own words, and those words may echo
    // the credential it rejected; the adapter's error is the one place the
    // daemon surfaces that failure, so it must never carry the value.
    let (adapter, _requests) = scripted(|_| unauthorized());
    let mut connection = connection("https://api.minimax.io/v1", "MiniMax-H3");
    if let ModelConnection::Http(http) = &mut connection.resolved.connection {
        http.bearer = None;
        http.headers
            .insert("x-api-key".to_owned(), CREDENTIAL.to_owned());
    }
    let error = adapter
        .submit(
            job(
                "minimax",
                "MiniMax-H3",
                "video",
                "generate",
                json!({"prompt": "a paper boat", "durationSeconds": 4}),
                Vec::new(),
                &work_dir("minimax-no-secret"),
            ),
            connection,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    let message = format!("{error:?} {error}");
    assert!(
        !message.contains(CREDENTIAL),
        "the upstream's echo of the credential stays out of the error: {message}"
    );
    assert!(
        !message.contains("BODY-MARKER-7731"),
        "the response body stays out of the error a record may hold: {message}"
    );
    assert!(
        !message.contains("http"),
        "no URL reaches the error: {message}"
    );
}

#[tokio::test]
async fn the_video_schema_follows_the_route_the_model_resolves_to() {
    // #1927: the schema the daemon validates a submission against is the
    // route's own. The Ark route enumerates its resolution tiers and admits
    // the `adaptive` ratio; each MiniMax H3 tier reads its own resolution
    // set and duration floor with no fps or seed at all; the compatible
    // family keeps the pixel spellings.
    let adapter = MediaAdapter::new();
    let schema_of = |provider_id: &str, model_id: &str| {
        adapter
            .operations(
                &ModelId {
                    provider_id: provider_id.into(),
                    model_id: model_id.into(),
                },
                Some(ModelProtocol::OpenaiCompatible),
            )
            .into_iter()
            .find(|operation| operation.category == "video")
            .unwrap_or_else(|| panic!("{provider_id}/{model_id} lists no video.generate"))
            .params_schema
    };

    // The bytedance row and the relay's seedance ids share the Ark schema,
    // but each model states its own duration range (Ark's video-generation
    // documentation: 2-12 for 1.0 pro, 4-15 for the 2.0 series, 4-30 for the
    // 2.5 series). The relay aliases name those families and carry no
    // duration contract of their own.
    for (provider_id, model_id, minimum, maximum) in [
        ("bytedance", "doubao-seedance-1-0-pro-250528", 2, 12),
        ("bytedance", "doubao-seedance-2-0-260128", 4, 15),
        ("bytedance", "doubao-seedance-2-5-260628", 4, 30),
        ("dimcode-api-oauth", "seedance-2.0", 4, 15),
        ("dimcode-api-oauth", "seedance-2.0-fast", 4, 15),
        ("dimcode-api-oauth", "seedance-2.5", 4, 30),
    ] {
        let schema = schema_of(provider_id, model_id);
        assert_eq!(
            schema["properties"]["resolution"]["enum"],
            json!(["480p", "720p", "1080p"]),
            "{provider_id}/{model_id} resolution tiers: {schema}"
        );
        assert_eq!(
            schema["properties"]["aspectRatio"]["pattern"], "^(?:[0-9]+:[0-9]+|adaptive)$",
            "{provider_id}/{model_id} admits the adaptive ratio"
        );
        assert_eq!(
            schema["properties"]["durationSeconds"]["minimum"], minimum,
            "{provider_id}/{model_id} duration floor: {schema}"
        );
        assert_eq!(
            schema["properties"]["durationSeconds"]["maximum"], maximum,
            "{provider_id}/{model_id} duration ceiling: {schema}"
        );
    }

    // An id outside the documented families names no model-specific range;
    // its bounds are the wire type's alone.
    let opaque = schema_of("bytedance", "ep-20261203120000-abc123");
    assert_eq!(
        opaque["properties"]["durationSeconds"],
        json!({"type": "integer", "minimum": 1, "maximum": u32::MAX}),
        "an undocumented Ark endpoint id is bounded only by the wire type: {opaque}"
    );

    // MiniMax-H3 alone reads the 2K tier; H3-Max's duration floor is five
    // seconds where the other three take four.
    let h3 = schema_of("minimax", "MiniMax-H3");
    assert_eq!(
        h3["properties"]["resolution"]["enum"],
        json!(["768P", "2K"]),
        "MiniMax-H3 resolution tiers: {h3}"
    );
    assert_eq!(h3["properties"]["durationSeconds"]["minimum"], 4);
    let h3_max = schema_of("minimax", "MiniMax-H3-Max");
    assert_eq!(
        h3_max["properties"]["resolution"]["enum"],
        json!(["480P", "768P"]),
        "MiniMax-H3-Max resolution tiers: {h3_max}"
    );
    assert_eq!(h3_max["properties"]["durationSeconds"]["minimum"], 5);
    for model_id in ["MiniMax-H3-Highspeed", "MiniMax-H3-Lite"] {
        let schema = schema_of("minimax", model_id);
        assert_eq!(
            schema["properties"]["resolution"]["enum"],
            json!(["480P", "768P"]),
            "{model_id} resolution tiers: {schema}"
        );
        assert_eq!(schema["properties"]["durationSeconds"]["minimum"], 4);
    }
    for model_id in ["MiniMax-H3", "MiniMax-H3-Max"] {
        let schema = schema_of("minimax", model_id);
        assert!(
            schema["properties"].get("fps").is_none() && schema["properties"].get("seed").is_none(),
            "{model_id} carries no fps or seed the package would only warn about: {schema}"
        );
        assert_eq!(
            schema["properties"]["aspectRatio"]["enum"],
            json!(["21:9", "16:9", "4:3", "1:1", "3:4", "9:16", "adaptive"]),
            "{model_id} ratio enum admits adaptive: {schema}"
        );
    }

    // The compatible family keeps the pixel spellings.
    let generic = schema_of("dimcode-api-oauth", "minimax-h3");
    assert_eq!(
        generic["properties"]["resolution"]["pattern"], "^[0-9]+x[0-9]+$",
        "the generic video resolution stays the pixel pattern: {generic}"
    );
    assert_eq!(
        generic["properties"]["aspectRatio"]["pattern"], "^[0-9]+:[0-9]+$",
        "the generic ratio admits no adaptive value: {generic}"
    );
}

#[tokio::test]
async fn the_image_schema_follows_the_route_the_model_resolves_to() {
    // #1927/#1928: the Seedream and MiniMax H3 image routes state only what
    // their packages accept and honor; the relay's OpenAI image binding and
    // the other vendor routes keep the generic image shapes.
    let adapter = MediaAdapter::new();
    let schema_of = |provider_id: &str, model_id: &str, operation: &str| {
        adapter
            .operations(
                &ModelId {
                    provider_id: provider_id.into(),
                    model_id: model_id.into(),
                },
                Some(ModelProtocol::OpenaiCompatible),
            )
            .into_iter()
            .find(|candidate| candidate.category == "image" && candidate.operation == operation)
            .unwrap_or_else(|| panic!("{provider_id}/{model_id} lists no image.{operation}"))
            .params_schema
    };
    let keys = |schema: &Value| {
        let mut keys: Vec<String> = schema["properties"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        keys.sort();
        keys
    };

    // Seedream: one image per call, a prompt for generation and reference
    // editing alike, no mask, and no aspect ratio the package ignores.
    for operation in ["generate", "edit"] {
        let schema = schema_of("bytedance", "doubao-seedream-4-0-250828", operation);
        assert_eq!(
            keys(&schema),
            [
                "n",
                "outputFormat",
                "prompt",
                "providerOptions",
                "seed",
                "size"
            ],
            "Seedream {operation} names only its parameters: {schema}"
        );
        assert_eq!(
            schema["properties"]["n"],
            json!({"type": "integer", "enum": [1]}),
            "Seedream {operation} takes one image per call: {schema}"
        );
        assert_eq!(
            schema["required"],
            json!(["prompt"]),
            "Seedream {operation} requires a prompt: {schema}"
        );
        assert!(
            schema["properties"].get("mask").is_none()
                && schema["properties"].get("aspectRatio").is_none(),
            "Seedream {operation} names no mask or aspect ratio: {schema}"
        );
        assert_eq!(
            schema["properties"]["outputFormat"]["enum"],
            json!(["png", "jpeg", "webp"]),
            "Seedream {operation} keeps the result-name fallback: {schema}"
        );
    }

    // MiniMax H3: one image per call and no seed or mask the package drops;
    // `auto` travels through provider options because the adapter's top-level
    // ratio parser reads `X:Y` only.
    let minimax = schema_of("minimax", "MiniMax-H3-Image", "generate");
    assert_eq!(
        keys(&minimax),
        [
            "aspectRatio",
            "n",
            "outputFormat",
            "prompt",
            "providerOptions",
            "size"
        ],
        "MiniMax H3 image names only its parameters: {minimax}"
    );
    assert_eq!(
        minimax["properties"]["aspectRatio"]["pattern"], "^[0-9]+:[0-9]+$",
        "MiniMax H3's top-level ratio keeps the adapter's numeric spelling: {minimax}"
    );
    assert!(
        minimax["properties"].get("seed").is_none() && minimax["properties"].get("mask").is_none(),
        "MiniMax H3 names no seed or mask the package drops: {minimax}"
    );

    // The relay's OpenAI image binding keeps the generic shapes.
    let relay_generate = schema_of("dimcode-api-oauth", "seedream-5.0", "generate");
    assert_eq!(
        relay_generate["properties"]["n"],
        json!({"type": "integer", "minimum": 1, "maximum": 4}),
        "the relay image schema keeps the generic n range: {relay_generate}"
    );
    assert!(
        relay_generate["properties"].get("aspectRatio").is_some(),
        "the relay image schema keeps the generic aspect ratio: {relay_generate}"
    );
    let relay_edit = schema_of("dimcode-api-oauth", "seedream-5.0", "edit");
    assert!(
        relay_edit["properties"].get("mask").is_some(),
        "the relay edit schema keeps the mask: {relay_edit}"
    );
    assert_eq!(
        relay_edit["properties"]["n"]["maximum"], 4,
        "the relay edit schema keeps the generic n range: {relay_edit}"
    );
}
