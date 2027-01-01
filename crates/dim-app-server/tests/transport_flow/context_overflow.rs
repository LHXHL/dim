use super::*;
use axum::{
    Json, Router, body::Body, extract::State, http::StatusCode, response::Response, routing::post,
};
use std::process::Stdio;

const SUMMARIZER: &str = "You summarize a coding session";
const SUMMARY: &str = "the earlier turns said ok";

#[derive(Clone, Debug)]
struct Recorded {
    tokens: f64,
    summarizer: bool,
    tag: String,
    has_summary: bool,
}

struct Provider {
    requests: std::sync::Mutex<Vec<Recorded>>,
    cap: f64,
}
impl Provider {
    fn new(cap: f64) -> Arc<Self> {
        Arc::new(Self {
            requests: std::sync::Mutex::new(Vec::new()),
            cap,
        })
    }
    fn records(&self) -> Vec<Recorded> {
        self.requests.lock().unwrap().clone()
    }
    fn tagged(&self, tag: &str) -> Vec<Recorded> {
        self.records()
            .into_iter()
            .filter(|record| record.tag == tag && !record.summarizer)
            .collect()
    }
    fn summaries(&self) -> Vec<Recorded> {
        self.records()
            .into_iter()
            .filter(|record| record.summarizer)
            .collect()
    }
}

fn last_text(body: &Value) -> String {
    body["messages"]
        .as_array()
        .and_then(|messages| messages.last())
        .and_then(|last| last["content"].as_str())
        .unwrap_or_default()
        .to_owned()
}

async fn completion(State(provider): State<Arc<Provider>>, Json(body): Json<Value>) -> Response {
    let tokens = serde_json::to_vec(&body).unwrap().len() as f64 / 4.;
    let text = last_text(&body);
    let summarizer = body.to_string().contains(SUMMARIZER);
    let tag = text
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_owned();
    provider.requests.lock().unwrap().push(Recorded {
        tokens,
        summarizer,
        tag,
        has_summary: body["messages"].to_string().contains(SUMMARY),
    });
    if tokens > provider.cap {
        let error = json!({"error":{
            "message":"This model's maximum context length is 30000 tokens",
            "type":"invalid_request_error",
            "code":"context_length_exceeded"
        }});
        return Response::builder()
            .status(StatusCode::BAD_REQUEST)
            .header("content-type", "application/json")
            .body(Body::from(error.to_string()))
            .unwrap();
    }
    let reply = if summarizer {
        format!(
            "## Current Task\n{SUMMARY}\n## Next Step\nverify\n## User Rules\nNone.\n## Key Paths\nNone.\n## Ruled-Out Approaches\nNone.\n## Completed Work\nNone."
        )
    } else {
        "ok".into()
    };
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/event-stream")
        .body(Body::from(format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({"id":"fixture","choices":[{"index":0,"delta":{"content":reply},"finish_reason":"stop"}]})
        )))
        .unwrap()
}

struct Server {
    child: tokio::process::Child,
}

async fn launch(directory: &std::path::Path) -> Server {
    let socket = directory.join("ipc/server.sock");
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_dim-app-server"));
    command.args([
        "--product-home",
        directory.join("home").to_str().unwrap(),
        "--unix",
        socket.to_str().unwrap(),
        "--no-ws",
        "--home",
        directory.join("state").to_str().unwrap(),
    ]);
    let mut child = command
        .env("HOME", directory)
        .current_dir(directory)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let errors = child.stderr.take().unwrap();
    let captured = Arc::new(std::sync::Mutex::new(String::new()));
    let sink = captured.clone();
    tokio::spawn(async move {
        let mut lines = BufReader::new(errors).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let mut sink = sink.lock().unwrap();
            sink.push_str(&line);
            sink.push('\n');
        }
    });
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    output.read_line(&mut line).await.unwrap();
    tokio::task::yield_now().await;
    assert!(
        !line.is_empty(),
        "server startup failed: {}",
        captured.lock().unwrap()
    );
    Server { child }
}

fn directory(prefix: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in("/tmp")
        .unwrap()
}

async fn connect(socket: &std::path::Path) -> Client {
    let mut client = Client {
        transport: Transport::Unix(BufReader::new(UnixStream::connect(socket).await.unwrap())),
        id: 0,
        notices: vec![],
        instance: Value::Null,
        features: Value::Null,
    };
    let result = client
        .rpc("hello", json!({"protocolVersion":3,"clientKind":"other"}))
        .await;
    assert_eq!(result["result"]["protocolVersion"], 3);
    client
}

fn startup(endpoint: std::net::SocketAddr, format: &str) -> Value {
    json!({
        "connection": {
            "baseUrl": format!("http://{endpoint}/v1"),
            "apiFormat": format,
            "apiKey": "startup-credential"
        },
        "contextWindow": 1_000_000u64,
        "maxOutputTokens": 8000u64,
        "autoCompactWindow": 100_000u64
    })
}

async fn create(
    client: &mut Client,
    directory: &std::path::Path,
    endpoint: std::net::SocketAddr,
    format: &str,
) -> String {
    let created = client
        .rpc(
            "session.create",
            json!({"cwd":directory,"model":{"modelId":"startup-fixture"},"startup":startup(endpoint, format)}),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
    sid
}

async fn turn(client: &mut Client, sid: &str, text: &str) {
    assert_ok(
        &client
            .rpc(
                "session.submit",
                json!({"sessionId":sid,"branchId":"main","text":text}),
            )
            .await,
    );
    assert_ok(
        &client
            .rpc("session.idle", json!({"sessionId":sid,"branchId":"main"}))
            .await,
    );
}

async fn history(client: &mut Client, sid: &str) -> Vec<Value> {
    let mut events = Vec::new();
    let mut after = 0;
    loop {
        let page = client
            .rpc(
                "session.history",
                json!({"sessionId":sid,"branchId":"main","after":after,"limit":1000}),
            )
            .await;
        assert_ok(&page);
        events.extend(page["result"]["events"].as_array().unwrap().iter().cloned());
        after = page["result"]["nextAfter"].as_u64().unwrap();
        if page["result"]["done"] == true {
            return events;
        }
    }
}

fn is(event: &Value, kind: &str) -> bool {
    format!(
        "{}/{}",
        event["type"].as_str().unwrap(),
        event["name"].as_str().unwrap()
    ) == kind
}

fn big(index: usize, tokens: f64) -> String {
    format!("turn-{index} {}", "x".repeat((tokens * 4.) as usize))
}

fn last_turn_end(events: &[Value]) -> Value {
    events
        .iter()
        .rfind(|event| is(event, "turn/end"))
        .cloned()
        .expect("the turn ends")
}

fn failed_outputs(events: &[Value]) -> Vec<Value> {
    events
        .iter()
        .filter(|event| is(event, "step/model-output-end"))
        .filter(|event| event["data"]["status"] == "failed")
        .cloned()
        .collect()
}

fn compaction_starts(events: &[Value]) -> Vec<Value> {
    events
        .iter()
        .filter(|event| is(event, "context/compaction-start"))
        .cloned()
        .collect()
}

fn completed_compactions(events: &[Value]) -> usize {
    events
        .iter()
        .filter(|event| is(event, "context/compaction"))
        .filter(|event| event["data"]["status"] == "completed")
        .count()
}

async fn open_session(
    directory: &std::path::Path,
    provider: Arc<Provider>,
) -> (Server, Client, String) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/v1/chat/completions", post(completion))
        .with_state(provider);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let home = directory.join("home");
    std::fs::create_dir_all(&home).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
    let server = launch(directory).await;
    let socket = directory.join("ipc/server.sock");
    let mut client = connect(&socket).await;
    let sid = create(&mut client, directory, endpoint, CHAT).await;
    (server, client, sid)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_provider_overflow_compacts_once_and_the_turn_continues() {
    tokio::time::timeout(Duration::from_secs(120), async {
        let provider = Provider::new(30_000.);
        let temp = directory("dim-overflow-recovery-");
        let (mut server, mut client, sid) = open_session(temp.path(), provider.clone()).await;

        turn(&mut client, &sid, &big(0, 8_000.)).await;
        turn(&mut client, &sid, &big(1, 8_000.)).await;
        turn(&mut client, &sid, &big(2, 8_000.)).await;
        let events = history(&mut client, &sid).await;
        let end = last_turn_end(&events);
        assert_eq!(
            end["data"]["status"], "completed",
            "the overflowing turn continues after one compaction: {end}"
        );
        let starts = compaction_starts(&events);
        assert_eq!(starts.len(), 1, "{starts:?}");
        assert_eq!(
            starts[0]["data"]["trigger"], "provider_output_budget_exhausted",
            "{starts:?}"
        );
        assert_eq!(completed_compactions(&events), 1);
        let failures = failed_outputs(&events);
        assert_eq!(failures.len(), 1, "one rejected request: {failures:?}");
        assert_eq!(
            failures[0]["data"]["failure"]["kind"], "context_too_long",
            "{failures:?}"
        );
        assert!(
            !failures[0]["data"]["budget"].is_null(),
            "the rejected request asks for the single recovery: {failures:?}"
        );
        let overflow = provider.tagged("turn-2");
        assert_eq!(
            overflow.len(),
            1,
            "the overflowing request is sent once: {overflow:?}"
        );
        assert!(
            overflow[0].tokens > 30_000.,
            "the first request passes the provider limit: {overflow:?}"
        );
        let records = provider.records();
        let rejected = records
            .iter()
            .position(|record| record.tag == "turn-2" && !record.summarizer)
            .expect("the rejected request");
        let retry = records[rejected + 1..]
            .iter()
            .find(|record| !record.summarizer)
            .expect("the recovered request");
        assert!(
            retry.tokens <= 30_000.,
            "the recovered request fits: {records:?}"
        );
        let summaries = provider.summaries();
        assert_eq!(summaries.len(), 2, "{summaries:?}");
        assert!(summaries[0].tokens > 30_000., "{summaries:?}");
        assert!(
            summaries[1].tokens <= 30_000.,
            "the summary request fits too: {summaries:?}"
        );

        turn(&mut client, &sid, "still-there").await;
        let events = history(&mut client, &sid).await;
        assert_eq!(
            last_turn_end(&events)["data"]["status"],
            "completed",
            "a short message continues the session"
        );
        assert_eq!(compaction_starts(&events).len(), 1);
        let short = provider.records();
        assert!(
            short.last().unwrap().tokens <= 30_000. && !short.last().unwrap().summarizer,
            "the short message fits: {short:?}"
        );

        turn(&mut client, &sid, &big(3, 8_000.)).await;
        let events = history(&mut client, &sid).await;
        assert_eq!(
            last_turn_end(&events)["data"]["status"],
            "completed",
            "the next large message still fits the recovered context"
        );
        assert_eq!(compaction_starts(&events).len(), 1);
        assert_eq!(failed_outputs(&events).len(), 1);
        let all = provider.records();
        assert!(
            all.iter()
                .rev()
                .find(|record| !record.summarizer)
                .is_some_and(|record| record.tokens <= 30_000.),
            "the last accepted request fits: {all:?}"
        );
        println!(
            "recovered requests: {:?}",
            all.iter()
                .map(|record| (record.tag.clone(), record.summarizer, record.tokens.round()))
                .collect::<Vec<_>>()
        );
        server.child.kill().await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn summary_overflow_during_provider_recovery_splits_before_the_single_resend() {
    tokio::time::timeout(Duration::from_secs(120), async {
        let provider = Provider::new(30_000.);
        let temp = directory("dim-summary-recovery-");
        let (mut server, mut client, sid) = open_session(temp.path(), provider.clone()).await;
        turn(&mut client, &sid, &big(0, 8_000.)).await;
        turn(&mut client, &sid, &big(1, 8_000.)).await;
        assert_eq!(provider.records().len(), 2);
        turn(&mut client, &sid, &big(2, 16_000.)).await;
        let events = history(&mut client, &sid).await;
        let starts = compaction_starts(&events);
        assert_eq!(starts.len(), 1);
        assert_eq!(
            starts[0]["data"]["trigger"],
            "provider_output_budget_exhausted"
        );
        let failures = failed_outputs(&events);
        let records = provider.records();
        let calls = &records[2..];
        let end = last_turn_end(&events);
        assert_eq!(end["data"]["status"], "completed", "{end} {calls:?}");
        assert_eq!(completed_compactions(&events), 1);
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0]["data"]["failure"]["kind"], "context_too_long");
        let [rejected, handover, first, pieces @ .., retry] = calls else {
            panic!("missing recovery calls: {calls:?}")
        };
        assert_eq!(rejected.tag, "turn-2");
        assert!(!rejected.summarizer && rejected.tokens > provider.cap);
        assert!(
            handover.summarizer && handover.tokens > provider.cap,
            "{calls:?}"
        );
        assert!(first.summarizer && first.tokens > provider.cap, "{calls:?}");
        assert!(
            pieces.len() >= 2
                && pieces
                    .iter()
                    .all(|p| p.summarizer && p.tokens <= provider.cap),
            "{calls:?}"
        );
        assert!(!retry.summarizer && retry.tokens <= provider.cap && retry.has_summary);
        turn(&mut client, &sid, "still-there").await;
        let events = history(&mut client, &sid).await;
        assert_eq!(last_turn_end(&events)["data"]["status"], "completed");
        assert_eq!(compaction_starts(&events).len(), 1);
        let next = provider.records();
        assert_eq!(next.len(), records.len() + 1);
        let last = next.last().unwrap();
        assert_eq!(last.tag, "still-there");
        assert!(!last.summarizer && last.tokens <= provider.cap && last.has_summary);
        assert_ok(&client.rpc("daemon.shutdown", json!({"force":true})).await);
        settled("server shutdown", server.child.wait())
            .await
            .unwrap();
    })
    .await
    .unwrap();
}

const CHAT: &str = "openai-compatible";
const RESPONSES: &str = "openai-responses";
const MESSAGES: &str = "anthropic";
const FULL: &str = "model_context_window_exceeded";

fn stream(frames: &[Value]) -> Response {
    let mut body = String::new();
    for frame in frames {
        if let Some(kind) = frame["type"].as_str() {
            body.push_str(&format!("event: {kind}\n"));
        }
        body.push_str(&format!("data: {frame}\n\n"));
    }
    Response::builder()
        .header("content-type", "text/event-stream")
        .body(Body::from(body))
        .unwrap()
}

async fn overflow_turn(
    format: &str,
    responses: Vec<Response>,
    input: &str,
) -> (Vec<Value>, usize, usize) {
    use axum::{http::Uri, response::IntoResponse};
    let requests = Arc::new(std::sync::Mutex::new((0, 0, responses.into_iter())));
    let app = Router::new().fallback(post({
        let requests = requests.clone();
        move |uri: Uri, Json(body): Json<Value>| {
            let response = {
                let (main_requests, summaries, responses) = &mut *requests.lock().unwrap();
                if body.to_string().contains(SUMMARIZER) {
                    *summaries += 1;
                    None
                } else {
                    *main_requests += 1;
                    if *main_requests >= 3 {
                        responses.next()
                    } else {
                        None
                    }
                }
            };
            async move {
                if body["messages"]
                    .as_array()
                    .and_then(|m| m.last())
                    .is_some_and(|m| m["role"] == "assistant")
                {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({"error":{"message":"unexpected assistant prefill"}})),
                    )
                        .into_response();
                }
                response
                    .unwrap_or_else(|| stream(&super::model_startup::startup_frames(&uri, &body)))
            }
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = listener.local_addr().unwrap();
    let http = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let temp = directory("dim-overflow-");
    let mut server = launch(temp.path()).await;
    let mut client = connect(&temp.path().join("ipc/server.sock")).await;
    let sid = create(&mut client, temp.path(), endpoint, format).await;
    for index in 0..2 {
        turn(&mut client, &sid, &big(index, 8_000.)).await;
    }
    turn(&mut client, &sid, input).await;
    let events = history(&mut client, &sid).await;
    server.child.kill().await.unwrap();
    http.abort();
    let (main_requests, summaries, _) = *requests.lock().unwrap();
    (events, main_requests, summaries)
}

async fn assert_recovery(format: &str, response: Response) {
    let (events, requests, _) = overflow_turn(format, vec![response], &big(2, 8_000.)).await;
    let failures = failed_outputs(&events);
    assert_eq!(failures.len(), 1, "{format}: {failures:?}");
    let data = &failures[0]["data"];
    assert_eq!(
        data["failure"]["kind"], "context_too_long",
        "{format}: {data}"
    );
    assert!(!data["budget"].is_null(), "{data}");
    assert_eq!(compaction_starts(&events).len(), 1);
    assert_eq!(completed_compactions(&events), 1);
    assert_eq!(requests, 4);
    assert_eq!(last_turn_end(&events)["data"]["status"], "completed");
}

#[tokio::test]
async fn structured_overflow_rejections_recover_once() {
    use axum::response::IntoResponse;
    for (format, body) in [
        (CHAT, json!({"error":{"code":"1261","message":"rejected"}})),
        (CHAT, json!({"error":{"code":1261,"message":"rejected"}})),
        (
            CHAT,
            json!({"error":{"code":400,"type":"exceed_context_size_error","message":"rejected","n_prompt_tokens":30001,"n_ctx":30000}}),
        ),
        (
            CHAT,
            json!({"error":{"code":400,"message":"rejected","metadata":{"error_type":"context_length_exceeded"}}}),
        ),
        (
            MESSAGES,
            json!({"type":"error","error":{"type":"invalid_request_error","message":"rejected","error_type":"context_length_exceeded"}}),
        ),
        (
            RESPONSES,
            json!({"error":{"code":"invalid_prompt","type":"invalid_request_error","message":"rejected"},"error_type":"context_length_exceeded"}),
        ),
    ] {
        assert_recovery(
            format,
            (StatusCode::BAD_REQUEST, Json(body.clone())).into_response(),
        )
        .await;
        if format == CHAT {
            assert_recovery(format, stream(&[body])).await;
        }
    }
}

#[tokio::test]
async fn messages_numeric_overflow_recovers_once_before_and_during_streaming() {
    use axum::response::IntoResponse;
    let body = json!({"type":"error","error":{"type":"invalid_request_error","code":1261,"message":"rejected"}});
    assert_recovery(
        MESSAGES,
        (StatusCode::BAD_REQUEST, Json(body.clone())).into_response(),
    )
    .await;
    assert_recovery(MESSAGES, stream(&[body])).await;
}

#[tokio::test]
async fn messages_stream_overflow_in_error_data_recovers_once() {
    let frame = json!({"type":"error","error":{"type":"invalid_request_error","message":"rejected","data":{"error_type":"context_length_exceeded"}}});
    assert_recovery(MESSAGES, stream(&[frame])).await;
}

#[tokio::test]
async fn provider_messages_recover_once() {
    use axum::response::IntoResponse;
    for (format, body) in [
        (
            MESSAGES,
            json!({"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 209117 tokens > 200000 maximum"}}),
        ),
        (
            "gemini",
            json!({"error":{
                "code":400,"status":"INVALID_ARGUMENT",
                "message":"The input token count (1632254) exceeds the maximum number of tokens allowed (1048576).",
                "errors":[{"domain":"global","reason":"badRequest",
                    "message":"The input token count (1632254) exceeds the maximum number of tokens allowed (1048576)."}]
            }}),
        ),
        (
            CHAT,
            json!({"error":{"code":"invalid_parameter_error","type":"invalid_request_error","param":null,
                "message":"<400> InternalError.Algo.InvalidParameter: Range of input length should be [1, 983616]"}}),
        ),
    ] {
        assert_recovery(format, stream(std::slice::from_ref(&body))).await;
        assert_recovery(
            format,
            (StatusCode::BAD_REQUEST, Json(body)).into_response(),
        )
        .await;
    }
}

#[tokio::test]
async fn an_upstream_overflow_recovers_once_before_or_during_a_stream() {
    use axum::response::IntoResponse;
    let raw = json!({"object":"error","type":"BadRequestError","param":null,"code":400,
        "message":"Requested token count exceeds the model's maximum context length of 1048576 tokens. You requested a total of 1082013 tokens: 370759 tokens from the input messages and 711254 tokens for the completion. Please reduce the number of tokens in the input messages or the completion to fit within the limit."});
    let frame = json!({"error":{"message":"Provider returned error","code":400,
        "metadata":{"raw":raw.to_string(),"provider_name":"Relace","is_byok":false}}});
    assert_recovery(
        CHAT,
        (StatusCode::BAD_REQUEST, Json(frame.clone())).into_response(),
    )
    .await;
    assert_recovery(CHAT, stream(&[frame])).await;
}

#[tokio::test]
async fn completion_alone_exceeding_the_window_does_not_start_recovery() {
    use axum::response::IntoResponse;
    let body = json!({"object":"error","type":"BadRequestError","param":null,"code":400,
        "message":"Requested token count exceeds the model's maximum context length of 98304 tokens. You requested a total of 115623 tokens: 10527 tokens from the input messages and 105096 tokens for the completion. Please reduce the number of tokens in the input messages or the completion to fit within the limit."});
    let response = (StatusCode::BAD_REQUEST, Json(body)).into_response();
    assert_invalid_request(CHAT, response).await;
}

async fn assert_invalid_request(format: &str, response: Response) {
    let (events, requests, summaries) =
        overflow_turn(format, vec![response], &big(2, 8_000.)).await;
    assert_eq!(requests, 3, "two setup turns and one rejected request");
    assert_eq!(summaries, 0);
    assert!(compaction_starts(&events).is_empty());
    let failures = failed_outputs(&events);
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0]["data"]["failure"]["kind"], "invalid_request");
    assert_eq!(last_turn_end(&events)["data"]["status"], "failed");
}

fn anthropic_message_start() -> Value {
    json!({"type":"message_start","message":{"id":"m","type":"message","role":"assistant","model":"fixture","content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":7,"output_tokens":0}}})
}

fn anthropic_errors_with_conflicting_data() -> [Value; 4] {
    [
        json!({"type":"invalid_request_error","message":"quota exceeded","code":"insufficient_quota"}),
        json!({"type":"invalid_request_error","message":"quota exceeded"}),
        json!({"type":"invalid_request_error","message":"prompt is too long","code":"insufficient_quota"}),
        json!({"type":"invalid_request_error","message":"prompt is too long","statusCode":500}),
    ].map(|mut error| {
        error["data"] = json!({"message":"prompt is too long"});
        json!({"type":"error","error":error})
    })
}

#[tokio::test]
async fn anthropic_first_event_requires_the_original_message_and_type() {
    for frame in anthropic_errors_with_conflicting_data() {
        assert_invalid_request(MESSAGES, stream(&[frame])).await;
    }
    let frame = json!({"type":"error","error":{"type":"invalid_request_error",
        "message":"quota exceeded","data":{"type":"invalid_request_error","message":"prompt is too long"}}});
    assert_invalid_request(MESSAGES, stream(&[frame])).await;

    let mut frame = json!({"type":"error","error":{"type":"invalid_request_error",
        "message":"prompt is too long"}});
    assert_recovery(MESSAGES, stream(std::slice::from_ref(&frame))).await;
    frame["error"]["data"] = json!({"message":"other"});
    assert_invalid_request(MESSAGES, stream(&[frame])).await;
}

#[tokio::test]
async fn anthropic_stream_errors_take_precedence_over_attached_data() {
    for frame in anthropic_errors_with_conflicting_data() {
        assert_invalid_request(MESSAGES, stream(&[anthropic_message_start(), frame])).await;
    }
    let frame = json!({"type":"error","error":{"type":"invalid_request_error",
        "message":"prompt is too long","data":{"message":"other"}}});
    assert_recovery(MESSAGES, stream(&[anthropic_message_start(), frame])).await;
}

#[tokio::test]
async fn responses_stream_overflow_without_a_code_recovers_once() {
    let frame = json!({"type":"response.failed","response":{"status":"failed",
        "error":{"message":"prompt is too long"}}});
    assert_recovery(RESPONSES, stream(&[frame])).await;
}

#[tokio::test]
async fn an_exact_echo_of_an_overflow_message_can_only_compact_once() {
    use axum::response::IntoResponse;
    let input = "prompt is too long";
    let rejection = || {
        let echo = json!({"error":{"type":"invalid_request_error","message":input}});
        (StatusCode::BAD_REQUEST, Json(echo)).into_response()
    };
    let (events, requests, _) = overflow_turn(CHAT, vec![rejection(), rejection()], input).await;
    let failures = failed_outputs(&events);
    assert_eq!(failures.len(), 2, "{failures:?}");
    for failure in &failures {
        assert_eq!(failure["data"]["failure"]["kind"], "context_too_long");
    }
    assert!(!failures[0]["data"]["budget"].is_null());
    assert!(failures[1]["data"]["budget"].is_null());
    assert_eq!(compaction_starts(&events).len(), 1);
    assert_eq!(completed_compactions(&events), 1);
    assert_eq!(requests, 4);
    assert_eq!(last_turn_end(&events)["data"]["status"], "failed");
}

#[tokio::test]
async fn responses_stream_overflow_recovers_once() {
    for mut frame in [
        json!({"type":"response.failed","response":{"status":"failed","error_type":"context_length_exceeded"}}),
        json!({"type":"response.failed","response":{"status":"failed"},"error_type":"context_length_exceeded"}),
    ] {
        frame["response"]["error"] = json!({"code":"invalid_prompt","message":"rejected"});
        assert_recovery(RESPONSES, stream(&[frame])).await;
    }
}

#[tokio::test]
async fn a_full_window_without_output_or_usage_recovers_once() {
    assert_recovery(
        CHAT,
        stream(&[json!({"id":"x","choices":[{"index":0,"delta":{},"finish_reason":FULL}]})]),
    )
    .await;
}

async fn assert_window_stop(format: &str, frames: &[Value], text: &str) {
    let (events, requests, _) = overflow_turn(format, vec![stream(frames)], &big(2, 8_000.)).await;
    let end = last_turn_end(&events);
    assert_eq!(end["data"]["status"], "completed", "{end}");
    assert_eq!(end["data"]["reason"], "end_turn", "{end}");
    assert_eq!(requests, 4);
    assert_eq!(compaction_starts(&events).len(), 1);
    assert_eq!(completed_compactions(&events), 1);
    let failures = failed_outputs(&events);
    assert_eq!(failures.len(), 1);
    let data = &failures[0]["data"];
    assert_eq!(data["failure"]["kind"], "output_limit");
    assert_eq!(
        data["error"],
        "The context window is full. Compact the conversation or start a new session."
    );
    assert_eq!(data["failure"]["providerCode"], FULL);
    assert!(data["presentation"].is_null());
    assert!(!data["budget"].is_null());
    if text.is_empty() {
        assert!(
            events.iter().any(|event| is(event, "model/usage")
                && event["data"]["request_id"] == data["request_id"])
        );
    }
    let reply: String = events
        .iter()
        .filter(|event| is(event, "step/text") && event["data"]["request_id"] == data["request_id"])
        .map(|event| event["data"]["delta"].as_str().unwrap())
        .collect();
    assert_eq!(reply, text);
}

#[tokio::test]
async fn zhipu_keeps_the_reply_when_the_window_fills() {
    assert_window_stop(CHAT, &[json!({"id":"x","choices":[{"index":0,"delta":{"content":"partial"},"finish_reason":FULL}]})], "partial").await;
}

#[tokio::test]
async fn usage_alone_prevents_replaying_a_full_window() {
    assert_window_stop(CHAT, &[json!({"id":"x","choices":[{"index":0,"delta":{},"finish_reason":FULL}],"usage":{"prompt_tokens":7,"completion_tokens":0,"total_tokens":7}})], "").await;
}

#[tokio::test]
async fn anthropic_keeps_the_reply_when_the_window_fills() {
    assert_window_stop(MESSAGES, &[
        anthropic_message_start(),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"partial"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":FULL,"stop_sequence":null},"usage":{"output_tokens":3}}),
        json!({"type":"message_stop"}),
    ], "partial").await;
}

async fn assert_tool_window_stop(arguments: &str, after_recovery: bool) {
    use axum::response::IntoResponse;
    let rejection = || {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":{"code":"1261","message":"rejected"}})),
        )
            .into_response()
    };
    let reply = stream(&[
        json!({"id":"x","choices":[{"index":0,"delta":{"content":"partial"}}]}),
        json!({"id":"x","choices":[{"index":0,"delta":{"tool_calls":[{
            "index":0,"id":"call-read","type":"function",
            "function":{"name":"read","arguments":arguments}
        }]}}]}),
        json!({"id":"x","choices":[{"index":0,"delta":{},"finish_reason":FULL}]}),
    ]);
    let responses = if after_recovery {
        vec![rejection(), reply]
    } else {
        vec![reply]
    };
    let (events, requests, _) = overflow_turn(CHAT, responses, &big(2, 8_000.)).await;
    let compactions = usize::from(after_recovery);
    let failures = failed_outputs(&events);
    if after_recovery {
        assert_eq!(failures[0]["data"]["failure"]["kind"], "context_too_long");
    }
    let stop = &failures[compactions]["data"];
    assert_eq!(stop["failure"]["providerCode"], FULL, "{failures:?}");
    assert_eq!(stop["failure"]["kind"], "output_limit");
    assert_eq!(stop["failure"]["attempts"], 1 + compactions);
    assert!(events.iter().any(|event| is(event, "step/text")
        && event["data"]["request_id"] == stop["request_id"]
        && event["data"]["delta"] == "partial"));
    assert!(!events.iter().any(|event| is(event, "step/tool-call")));
    let results: Vec<_> = events
        .iter()
        .filter(|event| is(event, "step/tool-result"))
        .collect();
    assert_eq!(results.len(), 1);
    let closed = &results[0]["data"];
    assert_eq!(closed["request_id"], stop["request_id"]);
    assert!(closed["call_event_id"].is_null());
    assert_eq!(closed["results"].as_array().unwrap().len(), 1);
    assert_eq!(closed["results"][0]["call_id"], "call-read");
    let result = &closed["results"][0]["result"];
    assert_eq!(result["isError"], true, "{result}");
    let expected = if arguments.ends_with('}') {
        "Tool was not executed: the model output ended"
    } else {
        "Tool was not executed: the model output ended before its arguments were complete"
    };
    assert_eq!(result["content"], expected);
    assert_eq!(compaction_starts(&events).len(), 1);
    assert_eq!(completed_compactions(&events), 1);
    assert_eq!(requests, 4);
    assert_eq!(stop["budget"].is_null(), after_recovery);
    let end = last_turn_end(&events);
    assert_eq!(end["data"]["status"], "completed");
    assert_eq!(
        end["data"]["reason"],
        if after_recovery {
            "output_limit"
        } else {
            "end_turn"
        }
    );
}

#[tokio::test]
async fn window_stop_closes_a_cut_call_after_recovery() {
    assert_tool_window_stop(r#"{"path":"note"#, true).await;
}

#[tokio::test]
async fn window_stop_closes_a_cut_call_before_restarting() {
    assert_tool_window_stop(r#"{"path":"note"#, false).await;
}

#[tokio::test]
async fn window_stop_closes_a_complete_call_without_execution() {
    assert_tool_window_stop(r#"{"path":"note.txt"}"#, false).await;
}

#[tokio::test]
async fn a_second_window_stop_ends_the_same_turn_with_both_partial_replies() {
    let partial = |text: &str| {
        stream(&[
            json!({"id":"x","choices":[{"index":0,"delta":{"content":text},"finish_reason":FULL}]}),
        ])
    };
    let (events, requests, _) =
        overflow_turn(CHAT, vec![partial("one"), partial("two")], &big(2, 8_000.)).await;
    assert_eq!(requests, 4);
    assert_eq!(compaction_starts(&events).len(), 1);
    assert_eq!(completed_compactions(&events), 1);
    let failures = failed_outputs(&events);
    assert_eq!(failures.len(), 2);
    assert!(!failures[0]["data"]["budget"].is_null());
    assert!(failures[1]["data"]["budget"].is_null());
    assert_eq!(last_turn_end(&events)["data"]["reason"], "output_limit");
    let replies: Vec<_> = events
        .iter()
        .filter(|event| is(event, "step/text"))
        .filter_map(|event| event["data"]["delta"].as_str())
        .collect();
    assert!(replies.ends_with(&["one", "two"]), "{replies:?}");
}

#[tokio::test]
async fn a_member_returns_only_the_new_complete_report_after_a_window_stop() {
    use axum::http::Uri;
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let app = Router::new().fallback(post(move |uri: Uri, Json(body): Json<Value>| {
        let attempts = attempts.clone();
        async move {
            let messages = body["messages"].to_string();
            assert!(!messages.contains("unfinished report"));
            if messages.contains(SUMMARIZER) {
                return stream(&super::model_startup::startup_frames(&uri, &body));
            }
            if last_text(&body).contains("delegate-startup") {
                let mut frames = super::model_startup::startup_frames(&uri, &body);
                let function = &mut frames[0]["choices"][0]["delta"]["tool_calls"][0]["function"];
                let mut args: Value =
                    serde_json::from_str(function["arguments"].as_str().unwrap()).unwrap();
                args["prompt"] = big(7, 12_000.).into();
                function["arguments"] = args.to_string().into();
                return stream(&frames);
            }
            let (text, reason) = if !messages.contains("delegate-startup") {
                if attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    ("unfinished report", FULL)
                } else {
                    ("DEPLOYMENT BLOCKER. End of report.", "stop")
                }
            } else {
                ("received", "stop")
            };
            stream(&[json!({"id":"x","choices":[{
                "index":0,"delta":{"content":text},"finish_reason":reason
            }]})])
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = listener.local_addr().unwrap();
    let http = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let temp = directory("dim-member-window-");
    let mut server = launch(temp.path()).await;
    let mut client = connect(&temp.path().join("ipc/server.sock")).await;
    let mut model = startup(endpoint, CHAT);
    model["contextWindow"] = 32_000.into();
    model["autoCompactWindow"] = 24_000.into();
    let created = client
        .rpc(
            "session.create",
            json!({
                "cwd":temp.path(),"model":{"modelId":"startup-fixture"},"startup":model,
                "tools":["agent"],"permissionPolicy":{"allowedTools":["agent"]}
            }),
        )
        .await;
    assert_ok(&created);
    let sid = created["result"]["sessionId"].as_str().unwrap();
    assert_ok(&client.rpc("session.attach", json!({"sessionId":sid})).await);
    turn(&mut client, sid, "delegate-startup").await;
    let report = loop {
        let notice = client.notice("session.event").await;
        let event = &notice["params"]["event"];
        if is(event, "collaboration/result") {
            break event["data"].clone();
        }
    };
    let events = history(&mut client, report["session_id"].as_str().unwrap()).await;
    assert_eq!(
        completed_compactions(&events),
        1,
        "{report:?} {:?}",
        events
            .iter()
            .filter(|event| is(event, "context/compaction"))
            .collect::<Vec<_>>()
    );
    assert_eq!(report["status"], "completed");
    assert_eq!(report["text"], "DEPLOYMENT BLOCKER. End of report.");
    assert_ok(&client.rpc("daemon.shutdown", json!({"force":true})).await);
    settled("server shutdown", server.child.wait())
        .await
        .unwrap();
    http.abort();
}
