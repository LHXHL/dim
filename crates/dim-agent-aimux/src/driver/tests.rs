use std::{
    collections::VecDeque,
    future::Future,
    sync::atomic::{AtomicBool, Ordering},
    task::{Wake, Waker},
};

use axum::body::Bytes;
use dim_agent_types::{Message, MessagePart, ModelFailureKind, Role};
use futures_util::stream::BoxStream;
use futures_util::{Stream, StreamExt};
use serde_json::{Value, json};

use super::*;

/// A transport the test answers itself: the exchange waits for the reply the
/// test releases, and the reply's body yields the bytes the test pushes.
struct ScriptedFetch {
    reply: Mutex<Option<tokio::sync::oneshot::Receiver<ScriptedReply>>>,
}

#[derive(Debug)]
struct ScriptedReply {
    status: http::StatusCode,
    headers: http::HeaderMap,
    body: ScriptedBody,
}

#[async_trait::async_trait]
impl Fetch for ScriptedFetch {
    async fn fetch(&self, _: FetchRequest) -> Result<FetchResponse, FetchError> {
        let reply = self
            .reply
            .lock()
            .unwrap()
            .take()
            .expect("one scripted reply per exchange");
        let reply = reply.await.expect("the scripted reply is released");
        Ok(FetchResponse {
            status: reply.status,
            headers: reply.headers,
            url: url::Url::parse("http://aimux.test/v1").unwrap(),
            body: reply.body.stream(),
        })
    }
}

#[derive(Clone, Debug, Default)]
struct ScriptedBody {
    chunks: Arc<Mutex<VecDeque<Bytes>>>,
}

impl ScriptedBody {
    fn push(&self, chunk: impl Into<Bytes>) {
        self.chunks.lock().unwrap().push_back(chunk.into());
    }
    fn stream(self) -> BoxStream<'static, Result<Bytes, FetchError>> {
        Box::pin(ScriptedBodyStream(self))
    }
}

struct ScriptedBodyStream(ScriptedBody);

impl Stream for ScriptedBodyStream {
    type Item = Result<Bytes, FetchError>;

    fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.get_mut().0.chunks.lock().unwrap().pop_front() {
            Some(chunk) => Poll::Ready(Some(Ok(chunk))),
            None => Poll::Pending,
        }
    }
}

fn scripted() -> (
    Arc<ScriptedFetch>,
    tokio::sync::oneshot::Sender<ScriptedReply>,
) {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    (
        Arc::new(ScriptedFetch {
            reply: Mutex::new(Some(receiver)),
        }),
        sender,
    )
}

fn driver(fetch: Arc<ScriptedFetch>) -> AimuxDriver {
    AimuxDriver {
        files: None,
        identity: ModelIdentity::default(),
        transport: ReqwestFetch::default(),
        fetch,
        generation: CancellationToken::new(),
        tasks: TaskTracker::new(),
        streams: Mutex::new(Vec::new()),
        requests: tokio::sync::Semaphore::new(4),
    }
}

fn driver_with(fetch: FetchFunction) -> AimuxDriver {
    AimuxDriver {
        files: None,
        identity: ModelIdentity::default(),
        transport: ReqwestFetch::default(),
        fetch,
        generation: CancellationToken::new(),
        tasks: TaskTracker::new(),
        streams: Mutex::new(Vec::new()),
        requests: tokio::sync::Semaphore::new(4),
    }
}

/// A transport whose reply body is already closed: an exchange that reads a
/// non-2xx body completes in the poll that produced the headers.
struct EndedBodyFetch {
    reply: Mutex<Option<tokio::sync::oneshot::Receiver<EndedBodyReply>>>,
}

#[derive(Debug)]
struct EndedBodyReply {
    status: http::StatusCode,
    headers: http::HeaderMap,
}

#[async_trait::async_trait]
impl Fetch for EndedBodyFetch {
    async fn fetch(&self, _: FetchRequest) -> Result<FetchResponse, FetchError> {
        let reply = self
            .reply
            .lock()
            .unwrap()
            .take()
            .expect("one scripted reply per exchange");
        let reply = reply.await.expect("the scripted reply is released");
        Ok(FetchResponse {
            status: reply.status,
            headers: reply.headers,
            url: url::Url::parse("http://aimux.test/v1").unwrap(),
            body: futures_util::stream::empty::<Result<Bytes, FetchError>>().boxed(),
        })
    }
}

/// A transport the test fails itself: the exchange reports the error the test
/// releases, and no response headers were produced to report.
struct FailingFetch {
    reply: Mutex<Option<tokio::sync::oneshot::Receiver<FetchError>>>,
}

#[async_trait::async_trait]
impl Fetch for FailingFetch {
    async fn fetch(&self, _: FetchRequest) -> Result<FetchResponse, FetchError> {
        let error = self
            .reply
            .lock()
            .unwrap()
            .take()
            .expect("one scripted failure per exchange");
        Err(error.await.expect("the scripted failure is released"))
    }
}

fn request() -> ModelRequest {
    ModelRequest::new("local", "test-model", vec![Message::text(Role::User, "hi")])
}

fn connection(protocol: ModelProtocol) -> ModelConnection {
    ModelConnection::Http(HttpModelConnection {
        protocol,
        base_url: "http://aimux.test/v1".into(),
        network: Default::default(),
        headers: Default::default(),
        bearer: None,
        api_key: None,
        preset: None,
    })
}

fn headers(content_type: &'static str) -> http::HeaderMap {
    let mut headers = http::HeaderMap::new();
    headers.insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static(content_type),
    );
    headers
}

struct WakeFlag(AtomicBool);

impl Wake for WakeFlag {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Polls `future` the way an executor would and stops at the first `Pending`
/// poll that woke nothing: the future then waits only for the test's next
/// signal, so the clock can move without skipping work that was already ready.
fn poll_until_idle<F: Future + ?Sized>(mut future: Pin<&mut F>) -> Option<F::Output> {
    let flag = Arc::new(WakeFlag(AtomicBool::new(false)));
    let waker = Waker::from(flag.clone());
    let mut context = Context::from_waker(&waker);
    loop {
        flag.0.store(false, Ordering::SeqCst);
        match future.as_mut().poll(&mut context) {
            Poll::Ready(output) => return Some(output),
            Poll::Pending if !flag.0.load(Ordering::SeqCst) => return None,
            Poll::Pending => {}
        }
    }
}

/// Polls `future` once and leaves any wake-up it registers to the next poll:
/// the task is not run again until the test says so.
fn poll_once<F: Future + ?Sized>(future: Pin<&mut F>) -> Poll<F::Output> {
    let waker = Waker::from(Arc::new(WakeFlag(AtomicBool::new(false))));
    future.poll(&mut Context::from_waker(&waker))
}

fn next_chunk(stream: &mut ModelStream) -> Option<Result<ModelChunk, HostError>> {
    let mut next = Box::pin(stream.next());
    poll_until_idle(next.as_mut()).flatten()
}

/// Headers inside the header allowance and a first event after the whole
/// request allowance still starts: the wait for the headers and the wait for
/// the first event are bounded separately.
#[tokio::test(start_paused = true)]
async fn a_delayed_header_reply_still_gets_its_first_event_allowance() {
    let (fetch, reply) = scripted();
    let body = ScriptedBody::default();
    let driver = driver(fetch);
    let mut invoke = driver.invoke(
        Arc::new(request()),
        connection(ModelProtocol::OpenaiChat),
        CancellationToken::new(),
    );
    assert!(
        poll_until_idle(invoke.as_mut()).is_none(),
        "the request must wait for its response headers"
    );
    tokio::time::advance(stream::STREAM_IDLE_TIMEOUT - Duration::from_secs(1)).await;
    reply
        .send(ScriptedReply {
            status: http::StatusCode::OK,
            headers: headers("text/event-stream"),
            body: body.clone(),
        })
        .unwrap();
    assert!(
        poll_until_idle(invoke.as_mut()).is_none(),
        "the reply must wait for its first event"
    );
    tokio::time::advance(Duration::from_secs(2)).await;
    assert!(
        poll_until_idle(invoke.as_mut()).is_none(),
        "the first event gets its own allowance after the headers"
    );
    body.push(format!(
        "data: {}\n\n",
        json!({"id": "remote-id", "choices": [{"index": 0, "delta": {"content": "hello"}, "finish_reason": Value::Null}]})
    ));
    let mut stream = poll_until_idle(invoke.as_mut())
        .expect("the first event must start the reply")
        .expect("the reply must start after the first event");
    let start = next_chunk(&mut stream)
        .expect("the reply must deliver its start")
        .expect("the reply must not fail before its start");
    assert!(matches!(start, ModelChunk::MessageStart { .. }));
    let text = next_chunk(&mut stream)
        .expect("the reply must deliver its text")
        .expect("the first event must deliver text");
    assert!(matches!(text, ModelChunk::Text(text) if text == "hello"));
}

/// Headers inside the allowance and no first event inside its own allowance:
/// the reply fails as a network failure naming the missing event, not the
/// headers.
#[tokio::test(start_paused = true)]
async fn a_first_event_past_its_own_allowance_fails_as_a_network_failure() {
    let (fetch, reply) = scripted();
    let driver = driver(fetch);
    let mut invoke = driver.invoke(
        Arc::new(request()),
        connection(ModelProtocol::OpenaiChat),
        CancellationToken::new(),
    );
    assert!(
        poll_until_idle(invoke.as_mut()).is_none(),
        "the request must wait for its response headers"
    );
    reply
        .send(ScriptedReply {
            status: http::StatusCode::OK,
            headers: headers("text/event-stream"),
            body: ScriptedBody::default(),
        })
        .unwrap();
    assert!(
        poll_until_idle(invoke.as_mut()).is_none(),
        "the reply must wait for its first event"
    );
    tokio::time::advance(stream::STREAM_IDLE_TIMEOUT).await;
    let error = match poll_until_idle(invoke.as_mut()) {
        Some(Err(error)) => error,
        Some(Ok(_)) => panic!("a reply without a first event must fail"),
        None => panic!("a reply without a first event must fail within the allowance"),
    };
    let HostError::Failed {
        kind,
        model: Some(model),
        ..
    } = &error
    else {
        panic!("{error:?}");
    };
    assert_eq!(*kind, HostErrorKind::Transport);
    assert_eq!(model.kind, ModelFailureKind::Network);
    assert_eq!(
        model.reason.as_deref(),
        Some("the response headers arrived, but no stream event followed within 300 seconds")
    );
}

/// A non-2xx response whose error body stalls is read under its own allowance:
/// the request fails with the HTTP status and the kind that status names, not
/// as an idle network failure that discards a known status.
#[tokio::test(start_paused = true)]
async fn a_stalled_error_body_keeps_the_response_status() {
    let (fetch, reply) = scripted();
    let body = ScriptedBody::default();
    body.push(r#"{"error":{"message":"Expired credential""#);
    let driver = driver(fetch);
    let mut invoke = driver.invoke(
        Arc::new(request()),
        connection(ModelProtocol::OpenaiCompatible),
        CancellationToken::new(),
    );
    assert!(
        poll_until_idle(invoke.as_mut()).is_none(),
        "the request must wait for its response headers"
    );
    reply
        .send(ScriptedReply {
            status: http::StatusCode::UNAUTHORIZED,
            headers: headers("application/json"),
            body,
        })
        .unwrap();
    assert!(
        poll_until_idle(invoke.as_mut()).is_none(),
        "the error body must hold the request open"
    );
    tokio::time::advance(stream::STREAM_IDLE_TIMEOUT).await;
    let error = match poll_until_idle(invoke.as_mut()) {
        Some(Err(error)) => error,
        Some(Ok(_)) => panic!("a 401 response must fail the request"),
        None => panic!("a stalled error body must fail within the allowance"),
    };
    let HostError::Failed {
        kind,
        model: Some(model),
        ..
    } = &error
    else {
        panic!("{error:?}");
    };
    assert_eq!(
        *kind,
        HostErrorKind::Http {
            status: Some(401),
            code: None,
        }
    );
    assert_eq!(model.kind, ModelFailureKind::AuthRejected);
    assert_eq!(model.status, Some(401));
}

/// The transport produces the headers at 299 seconds but the task is not
/// polled again until after the header allowance: the report carries the
/// instant it was written, so the reply starts and its first event is
/// measured from that instant.
#[tokio::test(start_paused = true)]
async fn a_header_report_read_past_its_allowance_is_on_time() {
    let (fetch, reply) = scripted();
    let body = ScriptedBody::default();
    let driver = driver(fetch);
    let mut invoke = driver.invoke(
        Arc::new(request()),
        connection(ModelProtocol::OpenaiChat),
        CancellationToken::new(),
    );
    assert!(
        poll_until_idle(invoke.as_mut()).is_none(),
        "the request must wait for its response headers"
    );
    tokio::time::advance(stream::STREAM_IDLE_TIMEOUT - Duration::from_secs(1)).await;
    reply
        .send(ScriptedReply {
            status: http::StatusCode::OK,
            headers: headers("text/event-stream"),
            body: body.clone(),
        })
        .unwrap();
    // One poll lets the transport report the headers at 299 seconds; the task
    // is not polled again until 301, past the header allowance.
    assert!(
        poll_once(invoke.as_mut()).is_pending(),
        "the exchange must stop after the headers"
    );
    tokio::time::advance(Duration::from_secs(2)).await;
    assert!(
        poll_until_idle(invoke.as_mut()).is_none(),
        "a report written inside the header allowance must not be read as late"
    );
    body.push(format!(
        "data: {}\n\n",
        json!({"id": "remote-id", "choices": [{"index": 0, "delta": {"content": "hello"}, "finish_reason": Value::Null}]})
    ));
    let mut stream = poll_until_idle(invoke.as_mut())
        .expect("the first event must start the reply")
        .expect("the reply must start after the first event");
    let start = next_chunk(&mut stream)
        .expect("the reply must deliver its start")
        .expect("the reply must not fail before its start");
    assert!(matches!(start, ModelChunk::MessageStart { .. }));
    let text = next_chunk(&mut stream)
        .expect("the reply must deliver its text")
        .expect("the first event must deliver text");
    assert!(matches!(text, ModelChunk::Text(text) if text == "hello"));
}

/// A 401 produced at 299 seconds and read after the header allowance keeps
/// its status: the report is on time, and the stalled error body still ends
/// under its own allowance.
#[tokio::test(start_paused = true)]
async fn a_header_report_read_past_its_allowance_keeps_the_response_status() {
    let (fetch, reply) = scripted();
    let body = ScriptedBody::default();
    body.push(r#"{"error":{"message":"Expired credential"#);
    let driver = driver(fetch);
    let mut invoke = driver.invoke(
        Arc::new(request()),
        connection(ModelProtocol::OpenaiCompatible),
        CancellationToken::new(),
    );
    assert!(
        poll_until_idle(invoke.as_mut()).is_none(),
        "the request must wait for its response headers"
    );
    tokio::time::advance(stream::STREAM_IDLE_TIMEOUT - Duration::from_secs(1)).await;
    reply
        .send(ScriptedReply {
            status: http::StatusCode::UNAUTHORIZED,
            headers: headers("application/json"),
            body,
        })
        .unwrap();
    assert!(
        poll_once(invoke.as_mut()).is_pending(),
        "the exchange must stop after the headers"
    );
    tokio::time::advance(Duration::from_secs(2)).await;
    assert!(
        poll_until_idle(invoke.as_mut()).is_none(),
        "a report written inside the header allowance must not become a timeout"
    );
    tokio::time::advance(stream::STREAM_IDLE_TIMEOUT).await;
    let error = match poll_until_idle(invoke.as_mut()) {
        Some(Err(error)) => error,
        Some(Ok(_)) => panic!("a 401 response must fail the request"),
        None => panic!("a stalled error body must fail within its allowance"),
    };
    let HostError::Failed {
        kind,
        model: Some(model),
        ..
    } = &error
    else {
        panic!("{error:?}");
    };
    assert_eq!(
        *kind,
        HostErrorKind::Http {
            status: Some(401),
            code: None,
        }
    );
    assert_eq!(model.kind, ModelFailureKind::AuthRejected);
    assert_eq!(model.status, Some(401));
}

/// The stream allowance runs from the instant the transport reported the
/// headers, not from the poll that read the report: headers reported at 299
/// seconds and read at 301 end the wait at 599, not at 601.
#[tokio::test(start_paused = true)]
async fn a_header_report_starts_the_stream_allowance_at_its_instant() {
    let (fetch, reply) = scripted();
    let body = ScriptedBody::default();
    let driver = driver(fetch);
    let mut invoke = driver.invoke(
        Arc::new(request()),
        connection(ModelProtocol::OpenaiChat),
        CancellationToken::new(),
    );
    assert!(
        poll_until_idle(invoke.as_mut()).is_none(),
        "the request must wait for its response headers"
    );
    tokio::time::advance(stream::STREAM_IDLE_TIMEOUT - Duration::from_secs(1)).await;
    reply
        .send(ScriptedReply {
            status: http::StatusCode::OK,
            headers: headers("text/event-stream"),
            body,
        })
        .unwrap();
    assert!(
        poll_once(invoke.as_mut()).is_pending(),
        "the exchange must stop after the headers"
    );
    tokio::time::advance(Duration::from_secs(2)).await;
    assert!(
        poll_until_idle(invoke.as_mut()).is_none(),
        "a report written inside the header allowance must not be read as late"
    );
    tokio::time::advance(Duration::from_secs(298)).await;
    let error = match poll_until_idle(invoke.as_mut()) {
        Some(Err(error)) => error,
        Some(Ok(_)) => panic!("a reply without a first event must fail"),
        None => panic!("the stream allowance must end 300 seconds after the report"),
    };
    let HostError::Failed {
        kind,
        model: Some(model),
        ..
    } = &error
    else {
        panic!("{error:?}");
    };
    assert_eq!(*kind, HostErrorKind::Transport);
    assert_eq!(model.kind, ModelFailureKind::Network);
    assert_eq!(
        model.reason.as_deref(),
        Some("the response headers arrived, but no stream event followed within 300 seconds")
    );
}

/// The OpenAI Responses startup scan decodes response metadata before it
/// returns the stream. The wait after the headers ends when the stream
/// starts, and its failure says so instead of reporting a missing event.
#[tokio::test(start_paused = true)]
async fn a_responses_startup_past_its_allowance_names_the_stream_start() {
    let (fetch, reply) = scripted();
    let body = ScriptedBody::default();
    let driver = driver(fetch);
    let mut invoke = driver.invoke(
        Arc::new(request()),
        connection(ModelProtocol::OpenaiResponses),
        CancellationToken::new(),
    );
    assert!(
        poll_until_idle(invoke.as_mut()).is_none(),
        "the request must wait for its response headers"
    );
    reply
        .send(ScriptedReply {
            status: http::StatusCode::OK,
            headers: headers("text/event-stream"),
            body: body.clone(),
        })
        .unwrap();
    assert!(
        poll_until_idle(invoke.as_mut()).is_none(),
        "the reply must wait for the start of its stream"
    );
    body.push(format!(
        "data: {}\n\n",
        json!({"type": "response.created", "response": {"id": "resp-1", "created_at": 1, "model": "test-model"}})
    ));
    assert!(
        poll_until_idle(invoke.as_mut()).is_none(),
        "decoded metadata must not start the stream"
    );
    tokio::time::advance(stream::STREAM_IDLE_TIMEOUT).await;
    let error = match poll_until_idle(invoke.as_mut()) {
        Some(Err(error)) => error,
        Some(Ok(_)) => panic!("a stream that never starts must fail"),
        None => panic!("a stream that never starts must fail within the allowance"),
    };
    let HostError::Failed {
        kind,
        model: Some(model),
        ..
    } = &error
    else {
        panic!("{error:?}");
    };
    assert_eq!(*kind, HostErrorKind::Transport);
    assert_eq!(model.kind, ModelFailureKind::Network);
    assert_eq!(
        model.reason.as_deref(),
        Some("the response headers arrived, but the stream did not start within 300 seconds")
    );
}

/// A Responses reply that decodes metadata first and delivers output inside
/// the allowance starts and delivers that output.
#[tokio::test(start_paused = true)]
async fn a_responses_start_inside_its_allowance_delivers_the_output() {
    let (fetch, reply) = scripted();
    let body = ScriptedBody::default();
    let driver = driver(fetch);
    let mut invoke = driver.invoke(
        Arc::new(request()),
        connection(ModelProtocol::OpenaiResponses),
        CancellationToken::new(),
    );
    assert!(
        poll_until_idle(invoke.as_mut()).is_none(),
        "the request must wait for its response headers"
    );
    reply
        .send(ScriptedReply {
            status: http::StatusCode::OK,
            headers: headers("text/event-stream"),
            body: body.clone(),
        })
        .unwrap();
    assert!(
        poll_until_idle(invoke.as_mut()).is_none(),
        "the reply must wait for the start of its stream"
    );
    body.push(format!(
        "data: {}\n\n",
        json!({"type": "response.created", "response": {"id": "resp-1", "created_at": 1, "model": "test-model"}})
    ));
    assert!(
        poll_until_idle(invoke.as_mut()).is_none(),
        "decoded metadata must not start the stream"
    );
    tokio::time::advance(stream::STREAM_IDLE_TIMEOUT - Duration::from_secs(1)).await;
    for event in [
        json!({"type": "response.output_item.added", "output_index": 0, "item": {"type": "message", "id": "msg-1", "role": "assistant", "content": []}}),
        json!({"type": "response.output_text.delta", "item_id": "msg-1", "output_index": 0, "content_index": 0, "delta": "hello"}),
    ] {
        body.push(format!("data: {event}\n\n"));
    }
    let mut stream = poll_until_idle(invoke.as_mut())
        .expect("the output must start the reply")
        .expect("the reply must start after the output");
    let mut text = String::new();
    while let Some(chunk) = next_chunk(&mut stream) {
        if let ModelChunk::Text(part) = chunk.expect("the reply must not fail") {
            text.push_str(&part);
        }
    }
    assert_eq!(text, "hello");
}

/// The timer that ends the header allowance fires on its next millisecond
/// tick, so a report written just after the allowance can be read before the
/// timer fires. It is late by its own instant there too: the wait ends as
/// missing headers instead of starting a fresh window from a late report.
#[tokio::test(start_paused = true)]
async fn a_header_report_written_after_its_allowance_is_late() {
    let (fetch, reply) = scripted();
    let driver = driver(fetch);
    // Half a tick puts the allowance between two ticks, so the timer fires up
    // to one tick after it.
    tokio::time::advance(Duration::from_micros(500)).await;
    let mut invoke = driver.invoke(
        Arc::new(request()),
        connection(ModelProtocol::OpenaiChat),
        CancellationToken::new(),
    );
    assert!(
        poll_until_idle(invoke.as_mut()).is_none(),
        "the request must wait for its response headers"
    );
    // The exchange is polled 0.2 ms after the allowance, before its timer.
    tokio::time::advance(stream::STREAM_IDLE_TIMEOUT + Duration::from_micros(200)).await;
    reply
        .send(ScriptedReply {
            status: http::StatusCode::OK,
            headers: headers("text/event-stream"),
            body: ScriptedBody::default(),
        })
        .unwrap();
    assert!(
        poll_once(invoke.as_mut()).is_pending(),
        "the exchange must stop after the report"
    );
    tokio::time::advance(Duration::from_micros(100)).await;
    let error = match poll_until_idle(invoke.as_mut()) {
        Some(Err(error)) => error,
        Some(Ok(_)) => panic!("a reply must not start from a late report"),
        None => panic!("a report written after the allowance must fail before the timer fires"),
    };
    let HostError::Failed {
        kind,
        model: Some(model),
        ..
    } = &error
    else {
        panic!("{error:?}");
    };
    assert_eq!(*kind, HostErrorKind::Transport);
    assert_eq!(model.kind, ModelFailureKind::Network);
    assert_eq!(
        model.reason.as_deref(),
        Some("no response headers arrived within 300 seconds of sending the request")
    );
}

/// The same late report read after the timer tick: the deadline arm rejects a
/// report stamped after the allowance, so a report's classification does not
/// depend on which arm polls it first.
#[tokio::test(start_paused = true)]
async fn a_header_report_written_after_its_allowance_is_late_after_the_tick() {
    let (fetch, reply) = scripted();
    let driver = driver(fetch);
    tokio::time::advance(Duration::from_micros(500)).await;
    let mut invoke = driver.invoke(
        Arc::new(request()),
        connection(ModelProtocol::OpenaiChat),
        CancellationToken::new(),
    );
    assert!(
        poll_until_idle(invoke.as_mut()).is_none(),
        "the request must wait for its response headers"
    );
    tokio::time::advance(stream::STREAM_IDLE_TIMEOUT + Duration::from_micros(200)).await;
    reply
        .send(ScriptedReply {
            status: http::StatusCode::OK,
            headers: headers("text/event-stream"),
            body: ScriptedBody::default(),
        })
        .unwrap();
    assert!(
        poll_once(invoke.as_mut()).is_pending(),
        "the exchange must stop after the report"
    );
    tokio::time::advance(Duration::from_micros(600)).await;
    let error = match poll_until_idle(invoke.as_mut()) {
        Some(Err(error)) => error,
        Some(Ok(_)) => panic!("a reply must not start from a late report"),
        None => panic!("the deadline arm must fail a late report"),
    };
    let HostError::Failed {
        kind,
        model: Some(model),
        ..
    } = &error
    else {
        panic!("{error:?}");
    };
    assert_eq!(*kind, HostErrorKind::Transport);
    assert_eq!(model.kind, ModelFailureKind::Network);
    assert_eq!(
        model.reason.as_deref(),
        Some("no response headers arrived within 300 seconds of sending the request")
    );
}

/// A 401 written after the header allowance is late as well: read before the
/// timer fires, it ends the wait as missing headers, the failure the deadline
/// arm gives the same report, and it does not keep its status.
#[tokio::test(start_paused = true)]
async fn a_late_error_report_fails_as_a_network_failure() {
    let (fetch, reply) = scripted();
    let driver = driver(fetch);
    // Half a tick puts the allowance between two ticks, so the timer fires up
    // to one tick after it.
    tokio::time::advance(Duration::from_micros(500)).await;
    let mut invoke = driver.invoke(
        Arc::new(request()),
        connection(ModelProtocol::OpenaiChat),
        CancellationToken::new(),
    );
    assert!(
        poll_until_idle(invoke.as_mut()).is_none(),
        "the request must wait for its response headers"
    );
    // The exchange is polled 0.2 ms after the allowance, before its timer.
    tokio::time::advance(stream::STREAM_IDLE_TIMEOUT + Duration::from_micros(200)).await;
    reply
        .send(ScriptedReply {
            status: http::StatusCode::UNAUTHORIZED,
            headers: headers("application/json"),
            body: ScriptedBody::default(),
        })
        .unwrap();
    assert!(
        poll_once(invoke.as_mut()).is_pending(),
        "the exchange must stop after the report"
    );
    tokio::time::advance(Duration::from_micros(100)).await;
    let error = match poll_until_idle(invoke.as_mut()) {
        Some(Err(error)) => error,
        Some(Ok(_)) => panic!("a reply must not start from a late error report"),
        None => panic!("a report written after the allowance must fail before the timer fires"),
    };
    let HostError::Failed {
        kind,
        model: Some(model),
        ..
    } = &error
    else {
        panic!("{error:?}");
    };
    assert_eq!(*kind, HostErrorKind::Transport);
    assert_eq!(model.kind, ModelFailureKind::Network);
    assert_eq!(model.status, None);
    assert_eq!(
        model.reason.as_deref(),
        Some("no response headers arrived within 300 seconds of sending the request")
    );
}

/// A report written exactly at the allowance is on time in either arm: the
/// comparison includes the instant, and the reply starts from it.
#[tokio::test(start_paused = true)]
async fn a_header_report_written_at_the_allowance_stays_on_time() {
    let (fetch, reply) = scripted();
    let body = ScriptedBody::default();
    let driver = driver(fetch);
    tokio::time::advance(Duration::from_micros(500)).await;
    let mut invoke = driver.invoke(
        Arc::new(request()),
        connection(ModelProtocol::OpenaiChat),
        CancellationToken::new(),
    );
    assert!(
        poll_until_idle(invoke.as_mut()).is_none(),
        "the request must wait for its response headers"
    );
    // The exchange is polled exactly at the allowance, still before its timer.
    tokio::time::advance(stream::STREAM_IDLE_TIMEOUT).await;
    reply
        .send(ScriptedReply {
            status: http::StatusCode::OK,
            headers: headers("text/event-stream"),
            body: body.clone(),
        })
        .unwrap();
    assert!(
        poll_once(invoke.as_mut()).is_pending(),
        "the exchange must stop after the report"
    );
    tokio::time::advance(Duration::from_micros(100)).await;
    assert!(
        poll_until_idle(invoke.as_mut()).is_none(),
        "a report written at the allowance must not be read as late"
    );
    body.push(format!(
        "data: {}\n\n",
        json!({"id": "remote-id", "choices": [{"index": 0, "delta": {"content": "hello"}, "finish_reason": Value::Null}]})
    ));
    let mut stream = poll_until_idle(invoke.as_mut())
        .expect("the report must start the reply")
        .expect("the reply must start after the report");
    let start = next_chunk(&mut stream)
        .expect("the reply must deliver its start")
        .expect("the reply must not fail before its start");
    assert!(matches!(start, ModelChunk::MessageStart { .. }));
    let text = next_chunk(&mut stream)
        .expect("the reply must deliver its text")
        .expect("the first event must deliver text");
    assert!(matches!(text, ModelChunk::Text(text) if text == "hello"));
}

/// The compatible provider returns its stream at the headers, so the exchange
/// completes in the poll that publishes a report written after the allowance:
/// the exchange arm must judge that report before it returns the stream.
#[tokio::test(start_paused = true)]
async fn a_compatible_exchange_completing_after_its_allowance_is_late() {
    let (fetch, reply) = scripted();
    let driver = driver(fetch);
    // Half a tick puts the allowance between two ticks, so the timer fires up
    // to one tick after it.
    tokio::time::advance(Duration::from_micros(500)).await;
    let mut invoke = driver.invoke(
        Arc::new(request()),
        connection(ModelProtocol::OpenaiCompatible),
        CancellationToken::new(),
    );
    assert!(
        poll_until_idle(invoke.as_mut()).is_none(),
        "the request must wait for its response headers"
    );
    // The exchange is polled 0.2 ms after the allowance, before its timer.
    tokio::time::advance(stream::STREAM_IDLE_TIMEOUT + Duration::from_micros(200)).await;
    reply
        .send(ScriptedReply {
            status: http::StatusCode::OK,
            headers: headers("text/event-stream"),
            body: ScriptedBody::default(),
        })
        .unwrap();
    // One poll reports the headers and returns the stream: there is no second
    // exchange poll to read the report in.
    let error = match poll_once(invoke.as_mut()) {
        Poll::Ready(Err(error)) => error,
        Poll::Ready(Ok(_)) => panic!("a reply must not start from a late report"),
        Poll::Pending => panic!("the exchange completion must be judged in the same poll"),
    };
    let HostError::Failed {
        kind,
        model: Some(model),
        ..
    } = &error
    else {
        panic!("{error:?}");
    };
    assert_eq!(*kind, HostErrorKind::Transport);
    assert_eq!(model.kind, ModelFailureKind::Network);
    assert_eq!(
        model.reason.as_deref(),
        Some("no response headers arrived within 300 seconds of sending the request")
    );
}

/// A non-2xx reply whose error body is already at EOF reads that body and
/// fails in the poll that publishes its report: while still awaiting headers,
/// the late report ends the wait as missing headers even though the exchange
/// is ready in that same poll.
#[tokio::test(start_paused = true)]
async fn a_late_error_report_with_a_finished_body_fails_as_missing_headers() {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let driver = driver_with(Arc::new(EndedBodyFetch {
        reply: Mutex::new(Some(receiver)),
    }));
    tokio::time::advance(Duration::from_micros(500)).await;
    let mut invoke = driver.invoke(
        Arc::new(request()),
        connection(ModelProtocol::OpenaiChat),
        CancellationToken::new(),
    );
    assert!(
        poll_until_idle(invoke.as_mut()).is_none(),
        "the request must wait for its response headers"
    );
    tokio::time::advance(stream::STREAM_IDLE_TIMEOUT + Duration::from_micros(200)).await;
    sender
        .send(EndedBodyReply {
            status: http::StatusCode::UNAUTHORIZED,
            headers: headers("application/json"),
        })
        .unwrap();
    let error = match poll_once(invoke.as_mut()) {
        Poll::Ready(Err(error)) => error,
        Poll::Ready(Ok(_)) => panic!("a reply must not start from a late error report"),
        Poll::Pending => panic!("the completed error body must fail the request in this poll"),
    };
    let HostError::Failed {
        kind,
        model: Some(model),
        ..
    } = &error
    else {
        panic!("{error:?}");
    };
    assert_eq!(*kind, HostErrorKind::Transport);
    assert_eq!(model.kind, ModelFailureKind::Network);
    assert_eq!(model.status, None);
    assert_eq!(
        model.reason.as_deref(),
        Some("no response headers arrived within 300 seconds of sending the request")
    );
}

/// An exchange failure with no header report keeps its own classification:
/// while the task still awaits headers, a transport failure released after the
/// allowance is not mistaken for missing headers.
#[tokio::test(start_paused = true)]
async fn an_exchange_failure_without_a_report_keeps_its_error() {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let driver = driver_with(Arc::new(FailingFetch {
        reply: Mutex::new(Some(receiver)),
    }));
    tokio::time::advance(Duration::from_micros(500)).await;
    let mut invoke = driver.invoke(
        Arc::new(request()),
        connection(ModelProtocol::OpenaiChat),
        CancellationToken::new(),
    );
    assert!(
        poll_until_idle(invoke.as_mut()).is_none(),
        "the request must wait for its transport"
    );
    tokio::time::advance(stream::STREAM_IDLE_TIMEOUT + Duration::from_micros(200)).await;
    sender
        .send(FetchError::Connect(
            "the connection was refused".to_string().into(),
        ))
        .unwrap();
    let error = match poll_once(invoke.as_mut()) {
        Poll::Ready(Err(error)) => error,
        Poll::Ready(Ok(_)) => panic!("a failed exchange must not start a stream"),
        Poll::Pending => panic!("a transport failure must end the request without a report"),
    };
    let HostError::Failed {
        kind,
        model: Some(model),
        ..
    } = &error
    else {
        panic!("{error:?}");
    };
    assert_eq!(
        *kind,
        HostErrorKind::Http {
            status: None,
            code: None,
        }
    );
    assert_eq!(model.kind, ModelFailureKind::Network);
    assert_eq!(model.reason.as_deref(), Some("the connection was refused"));
}

/// A compatible exchange that completes exactly at the allowance is on time:
/// the comparison includes the instant, so the reply still starts and delivers
/// its text.
#[tokio::test(start_paused = true)]
async fn a_compatible_exchange_completing_at_the_allowance_starts() {
    let (fetch, reply) = scripted();
    let body = ScriptedBody::default();
    let driver = driver(fetch);
    tokio::time::advance(Duration::from_micros(500)).await;
    let mut invoke = driver.invoke(
        Arc::new(request()),
        connection(ModelProtocol::OpenaiCompatible),
        CancellationToken::new(),
    );
    assert!(
        poll_until_idle(invoke.as_mut()).is_none(),
        "the request must wait for its response headers"
    );
    // The exchange is polled exactly at the allowance, still before its timer.
    tokio::time::advance(stream::STREAM_IDLE_TIMEOUT).await;
    reply
        .send(ScriptedReply {
            status: http::StatusCode::OK,
            headers: headers("text/event-stream"),
            body: body.clone(),
        })
        .unwrap();
    let mut stream = match poll_once(invoke.as_mut()) {
        Poll::Ready(Ok(stream)) => stream,
        Poll::Ready(Err(error)) => panic!("a report at the allowance must not be late: {error:?}"),
        Poll::Pending => panic!("the exchange completion must be judged in the same poll"),
    };
    body.push(format!(
        "data: {}\n\n",
        json!({"id": "remote-id", "choices": [{"index": 0, "delta": {"content": "hello"}, "finish_reason": Value::Null}]})
    ));
    let start = next_chunk(&mut stream)
        .expect("the reply must deliver its start")
        .expect("the reply must not fail before its start");
    assert!(matches!(start, ModelChunk::MessageStart { .. }));
    let text = next_chunk(&mut stream)
        .expect("the reply must deliver its text")
        .expect("the first event must deliver text");
    assert!(matches!(text, ModelChunk::Text(text) if text == "hello"));
}

/// A transport that records every request body and answers from a script.
struct RecordedFetch {
    replies: Mutex<std::collections::VecDeque<String>>,
    requests: Arc<Mutex<Vec<Value>>>,
}

#[async_trait::async_trait]
impl Fetch for RecordedFetch {
    async fn fetch(&self, request: FetchRequest) -> Result<FetchResponse, FetchError> {
        self.requests
            .lock()
            .unwrap()
            .push(serde_json::from_slice(&request.body).expect("a JSON request body"));
        let body = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("one scripted reply per exchange");
        Ok(FetchResponse::from_bytes(
            http::StatusCode::OK,
            headers("text/event-stream"),
            request.url,
            Bytes::from(body),
        ))
    }
}

fn recorded_fetch(
    replies: impl IntoIterator<Item = String>,
) -> (Arc<RecordedFetch>, Arc<Mutex<Vec<Value>>>) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    (
        Arc::new(RecordedFetch {
            replies: Mutex::new(replies.into_iter().collect()),
            requests: requests.clone(),
        }),
        requests,
    )
}

fn official_deepseek_connection() -> ModelConnection {
    ModelConnection::Http(HttpModelConnection {
        protocol: ModelProtocol::OpenaiResponses,
        base_url: "https://api.deepseek.com".into(),
        network: Default::default(),
        headers: Default::default(),
        bearer: None,
        api_key: None,
        preset: None,
    })
}

fn search_request(web_search: Option<bool>, messages: Vec<Message>) -> ModelRequest {
    let mut request = ModelRequest::new("deepseek", "deepseek-flash", messages);
    request.metadata = Some(dim_agent_types::RequestMetadata {
        web_search,
        ..Default::default()
    });
    request
}

fn sse(events: &[Value]) -> String {
    events
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect()
}

async fn chunks(mut stream: ModelStream) -> Vec<Result<ModelChunk, HostError>> {
    let mut chunks = Vec::new();
    while let Some(chunk) = stream.next().await {
        chunks.push(chunk);
    }
    chunks
}

/// The scripted search reply: reasoning with a signature, text with a
/// non-ASCII citation, a completed web search, and the terminal output array.
fn search_reply() -> String {
    let citation = json!({
        "type": "url_citation",
        "url": "https://例子.测试/路径",
        "title": "标题",
        "start_index": 0,
        "end_index": 2
    });
    let reasoning = json!({
        "type": "reasoning",
        "id": "r1",
        "summary": [],
        "content": [{"type": "reasoning_text", "text": "分析"}],
        "signature": "sig-中文"
    });
    let message = json!({
        "type": "message",
        "id": "m1",
        "role": "assistant",
        "content": [{"type": "output_text", "text": "答案", "annotations": [citation]}]
    });
    let search = json!({
        "type": "web_search_call",
        "id": "s1",
        "status": "completed",
        "action": {"type": "search", "query": "查询"}
    });
    sse(&[
        json!({"type":"response.output_item.added","output_index":0,"item":reasoning}),
        json!({"type":"response.output_item.added","output_index":1,"item":message}),
        json!({"type":"response.output_text.delta","item_id":"m1","output_index":1,"delta":"答案"}),
        json!({"type":"response.output_text.annotation.added","output_index":1,"content_index":0,"item_id":"m1","annotation_index":0,"annotation":citation}),
        json!({"type":"response.output_item.done","output_index":0,"item":reasoning}),
        json!({"type":"response.output_item.done","output_index":1,"item":message}),
        json!({"type":"response.output_item.added","output_index":2,"item":search}),
        json!({"type":"response.output_item.done","output_index":2,"item":search}),
        json!({"type":"response.completed","response":{"id":"resp-1","status":"completed","output":[reasoning,message,search],"usage":{"input_tokens":3,"output_tokens":6,"total_tokens":9}}}),
    ])
}

#[tokio::test]
async fn official_deepseek_search_projects_provider_output_and_replays_it_in_order() {
    use dim_agent_types::{MessageContent, MessagePart};
    let (fetch, requests) = recorded_fetch([
        search_reply(),
        sse(&[
            json!({"type":"response.output_item.added","output_index":0,"item":{"type":"message","id":"m2","role":"assistant","content":[]}}),
            json!({"type":"response.output_text.delta","item_id":"m2","output_index":0,"delta":"第二"}),
            json!({"type":"response.output_item.done","output_index":0,"item":{"type":"message","id":"m2","role":"assistant","content":[{"type":"output_text","text":"第二"}]}}),
            json!({"type":"response.completed","response":{"id":"resp-2","status":"completed","output":[{"type":"message","id":"m2","role":"assistant","content":[{"type":"output_text","text":"第二"}]}],"usage":{"input_tokens":3,"output_tokens":2,"total_tokens":5}}}),
        ]),
    ]);
    let driver = driver_with(fetch);

    let first = driver
        .invoke(
            Arc::new(search_request(
                Some(true),
                vec![Message::text(Role::User, "查一下")],
            )),
            official_deepseek_connection(),
            CancellationToken::new(),
        )
        .await
        .expect("the official route starts");
    let first = chunks(first).await;

    let tool = first
        .iter()
        .find_map(|chunk| match chunk {
            Ok(ModelChunk::ProviderTool(tool)) => Some(tool),
            _ => None,
        })
        .expect("the search call is model output");
    assert_eq!(tool.call_id, "s1");
    assert_eq!(tool.name, "deepseek_web_search");
    assert_eq!(tool.input["query"], "查询");
    assert_eq!(tool.output["status"], "completed");
    assert!(!tool.is_error);

    let source = first
        .iter()
        .find_map(|chunk| match chunk {
            Ok(ModelChunk::Source(source)) => Some(source),
            _ => None,
        })
        .expect("the citation is model output");
    assert_eq!(source.url, "https://例子.测试/路径");
    assert_eq!(source.title.as_deref(), Some("标题"));
    let metadata = source
        .provider_metadata
        .as_ref()
        .expect("placement metadata");
    assert_eq!(metadata["deepseek"]["startIndex"], 0);
    assert_eq!(metadata["deepseek"]["endIndex"], 2);
    assert_eq!(metadata["deepseek"]["offsetUnit"], "unicode-code-point");

    let record = first
        .iter()
        .find_map(|chunk| match chunk {
            Ok(ModelChunk::ProviderResponse(record)) => Some(record.clone()),
            _ => None,
        })
        .expect("the terminal output is stored");
    assert_eq!(record.model_id, "deepseek-flash");
    assert_eq!(record.endpoint, "https://api.deepseek.com/responses");
    assert_eq!(
        record
            .items
            .iter()
            .map(|item| item["type"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["reasoning", "message", "web_search_call"]
    );
    assert_eq!(record.items[0]["signature"], "sig-中文");

    let content = first
        .iter()
        .find_map(|chunk| match chunk {
            Ok(ModelChunk::Content(parts)) => Some(parts.clone()),
            _ => None,
        })
        .expect("the assistant content is preserved");
    assert!(
        content
            .iter()
            .all(|part| !matches!(part, MessagePart::ToolUse { .. })),
        "a provider-executed call is not a local tool call"
    );
    assert!(
        content
            .iter()
            .any(|part| matches!(part, MessagePart::Text { text, .. } if text == "答案"))
    );
    assert!(matches!(
        first.last().unwrap(),
        Ok(ModelChunk::MessageStop {
            reason: ModelStopReason::EndTurn,
            ..
        })
    ));

    let request = requests.lock().unwrap()[0].clone();
    assert!(
        request["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool == &json!({"type":"deepseek_web_search"})),
        "{request}"
    );
    assert_eq!(request["model"], "deepseek-flash");
    assert!(request["input"][0]["content"][0]["text"] == "查一下");

    let assistant = Message {
        role: Role::Assistant,
        content: MessageContent::Parts(content),
        response_output: Some(record.clone()),
    };
    let second = driver
        .invoke(
            Arc::new(search_request(
                Some(false),
                vec![Message::text(Role::User, "查一下"), assistant],
            )),
            official_deepseek_connection(),
            CancellationToken::new(),
        )
        .await
        .expect("the replay route starts");
    let second = chunks(second).await;
    assert!(second.iter().all(Result::is_ok));

    let request = requests.lock().unwrap()[1].clone();
    assert!(
        request["tools"].as_array().is_none_or(|tools| tools
            .iter()
            .all(|tool| tool != &json!({"type":"deepseek_web_search"}))),
        "a search-off turn declares no search tool: {request}"
    );
    let input = request["input"].as_array().expect("the replayed input");
    let replayed: Vec<Value> = record
        .items
        .iter()
        .map(|item| Value::Object(item.clone()))
        .collect();
    assert_eq!(
        &input[1..],
        replayed.as_slice(),
        "items replay in their original order"
    );
}

/// A reply that carries only a URL citation still completes: the source is
/// model output, and the empty-reply check belongs to a stream with no output
/// at all.
#[tokio::test]
async fn official_deepseek_source_only_reply_completes_with_its_citation() {
    let citation = json!({
        "type": "url_citation",
        "url": "https://例子.测试/路径",
        "title": "标题",
        "start_index": 0,
        "end_index": 2
    });
    let message = json!({
        "type": "message",
        "id": "m1",
        "role": "assistant",
        "content": [{"type": "output_text", "text": "", "annotations": [citation]}]
    });
    let (fetch, requests) = recorded_fetch([
        sse(&[
            json!({"type":"response.output_item.added","output_index":0,"item":message}),
            json!({"type":"response.output_text.annotation.added","output_index":0,"content_index":0,"item_id":"m1","annotation_index":0,"annotation":citation}),
            json!({"type":"response.output_item.done","output_index":0,"item":message}),
            json!({"type":"response.completed","response":{"id":"resp","status":"completed","output":[message],"usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}}}),
        ]),
        completed_reply(),
    ]);
    let driver = driver_with(fetch);

    let stream = driver
        .invoke(
            Arc::new(search_request(
                Some(true),
                vec![Message::text(Role::User, "查一下")],
            )),
            official_deepseek_connection(),
            CancellationToken::new(),
        )
        .await
        .expect("the official route starts");
    let reply = chunks(stream).await;
    let source = reply
        .iter()
        .find_map(|chunk| match chunk {
            Ok(ModelChunk::Source(source)) => Some(source),
            _ => None,
        })
        .expect("the citation is model output");
    assert_eq!(source.url, "https://例子.测试/路径");
    assert!(
        reply.iter().all(|chunk| chunk.is_ok()),
        "a citation-only reply completes: {reply:?}"
    );
    assert!(matches!(
        reply.last(),
        Some(Ok(ModelChunk::MessageStop {
            reason: ModelStopReason::EndTurn,
            ..
        }))
    ));
    assert_eq!(
        requests.lock().unwrap().len(),
        1,
        "no retry of a completed reply"
    );

    let stream = driver
        .invoke(
            Arc::new(search_request(
                Some(true),
                vec![Message::text(Role::User, "查一下")],
            )),
            official_deepseek_connection(),
            CancellationToken::new(),
        )
        .await
        .expect("the official route starts");
    let empty = chunks(stream).await;
    let error = empty
        .into_iter()
        .find_map(Result::err)
        .expect("a reply with no output at all still fails");
    let HostError::Failed {
        model: Some(model), ..
    } = &error
    else {
        panic!("{error:?}");
    };
    assert_eq!(model.kind, ModelFailureKind::MalformedResponse);
    assert_eq!(
        model.reason.as_deref(),
        Some("the response had no text and no tool call")
    );
}

#[tokio::test]
async fn the_switch_fails_before_the_request_off_the_official_route() {
    let (fetch, requests) = recorded_fetch([]);
    let driver = driver_with(fetch);
    let error = driver
        .invoke(
            Arc::new(search_request(
                Some(true),
                vec![Message::text(Role::User, "q")],
            )),
            connection(ModelProtocol::OpenaiResponses),
            CancellationToken::new(),
        )
        .await
        .err()
        .expect("an incompatible route refuses the switch");
    assert!(
        matches!(
            &error,
            HostError::Failed {
                kind: HostErrorKind::InvalidRequest,
                ..
            }
        ),
        "{error:?}"
    );
    assert!(requests.lock().unwrap().is_empty(), "no exchange was sent");
}

#[tokio::test]
async fn an_oversized_response_record_fails_and_is_not_truncated() {
    let big = "x".repeat(4 * 1024 * 1024);
    let search = json!({
        "type": "web_search_call",
        "id": "s1",
        "status": "completed",
        "action": {"type": "search", "query": big}
    });
    let body = sse(&[
        json!({"type":"response.output_item.added","output_index":0,"item":search}),
        json!({"type":"response.output_item.done","output_index":0,"item":search}),
        json!({"type":"response.completed","response":{"id":"resp","status":"completed","output":[search],"usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}}}),
    ]);
    let (fetch, requests) = recorded_fetch([body]);
    let driver = driver_with(fetch);
    let stream = driver
        .invoke(
            Arc::new(search_request(
                Some(true),
                vec![Message::text(Role::User, "q")],
            )),
            official_deepseek_connection(),
            CancellationToken::new(),
        )
        .await
        .expect("the exchange starts");
    let chunks = chunks(stream).await;
    assert_eq!(requests.lock().unwrap().len(), 1);
    assert!(
        chunks.iter().any(|chunk| matches!(chunk, Err(HostError::Failed { kind: HostErrorKind::RequestTooLarge, message, .. }) if message.contains("4"))),
        "the record is refused as too large"
    );
}

/// The locked aimux release rejects the legacy provider tool combined with the
/// switch before any exchange; Dim never sends provider tools, so this pins
/// the dependency contract this route relies on.
#[tokio::test]
async fn the_locked_provider_rejects_the_legacy_web_search_tool_with_the_switch() {
    use aimux_core::{
        LanguageModel as _,
        options::CallOptions,
        shared::provider_namespace,
        tool::{ProviderTool, Tool},
        types::NamespacedKind,
    };
    use aimux_providers::open_responses::{OpenResponsesProviderSettings, create_open_responses};
    let provider = create_open_responses(OpenResponsesProviderSettings::new(
        "deepseek",
        "https://api.deepseek.com",
    ))
    .unwrap();
    let model = provider.responses("deepseek-flash");
    let mut options = CallOptions::new(vec![
        aimux_core::language_model_message::LanguageModelMessage::user_text("q"),
    ]);
    options.provider_options =
        Some(provider_namespace("deepseek", json!({"deepseekWebSearch": true})).unwrap());
    options.tools = Some(Arc::from(vec![Tool::Provider(ProviderTool {
        id: NamespacedKind::new("deepseek.web_search").unwrap(),
        name: "web_search".into(),
        args: Default::default(),
        supports_deferred_results: None,
    })]));
    let error = model
        .do_stream(&options)
        .await
        .expect_err("the legacy tool and the switch cannot be combined");
    assert!(error.to_string().contains("cannot be combined"), "{error}");
}

/// One completed reply with no output, enough to drive one exchange.
fn completed_reply() -> String {
    sse(&[json!({
        "type": "response.completed",
        "response": {"id": "r", "status": "completed", "output": [],
                     "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}}
    })])
}

fn function_tool() -> dim_agent_types::ToolDefinition {
    serde_json::from_value(json!({
        "name": "echo",
        "description": "",
        "inputSchema": {"type": "object"},
        "source": "builtin"
    }))
    .unwrap()
}

async fn recorded_body(request: ModelRequest, connection: ModelConnection) -> Value {
    let (fetch, requests) = recorded_fetch([completed_reply()]);
    let driver = driver_with(fetch);
    let stream = driver
        .invoke(Arc::new(request), connection, CancellationToken::new())
        .await
        .expect("the route starts");
    let _ = chunks(stream).await;
    requests.lock().unwrap()[0].clone()
}

/// On the official route with the switch on and no function tools, the whole
/// request body declares `deepseek_web_search` and omits `tool_choice`, which
/// the official API treats as the automatic selection; a `none` would disable
/// every tool, search included.
#[tokio::test]
async fn official_route_search_without_function_tools_omits_tool_choice() {
    let body = recorded_body(
        search_request(Some(true), vec![Message::text(Role::User, "查一下")]),
        official_deepseek_connection(),
    )
    .await;
    assert_eq!(
        body,
        json!({
            "model": "deepseek-flash",
            "input": [{"type": "message", "role": "user",
                       "content": [{"type": "input_text", "text": "查一下"}]}],
            "tools": [{"type": "deepseek_web_search"}],
            "stream": true
        })
    );
}

/// A turn that offers function tools keeps its previous `auto` choice and
/// declares both its function and the provider search tool.
#[tokio::test]
async fn official_route_search_with_function_tools_keeps_auto_choice() {
    let mut request = search_request(Some(true), vec![Message::text(Role::User, "查一下")]);
    request.tools = Some(Arc::new(vec![function_tool()]));
    let body = recorded_body(request, official_deepseek_connection()).await;
    assert_eq!(body["tool_choice"], "auto");
    assert!(
        body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool == &json!({"type": "deepseek_web_search"})),
        "{body}"
    );
    assert_eq!(body["tools"][0]["type"], "function");
}

/// A search-off turn keeps its exact pre-change body: no search tool is
/// declared, and `tool_choice` stays `none` without function tools and `auto`
/// with them.
#[tokio::test]
async fn official_route_without_search_keeps_the_exact_request() {
    let without_tools = recorded_body(
        search_request(Some(false), vec![Message::text(Role::User, "查一下")]),
        official_deepseek_connection(),
    )
    .await;
    assert_eq!(
        without_tools,
        json!({
            "model": "deepseek-flash",
            "input": [{"type": "message", "role": "user",
                       "content": [{"type": "input_text", "text": "查一下"}]}],
            "tool_choice": "none",
            "stream": true
        })
    );
    let mut with_tools = search_request(Some(false), vec![Message::text(Role::User, "查一下")]);
    with_tools.tools = Some(Arc::new(vec![function_tool()]));
    let with_tools = recorded_body(with_tools, official_deepseek_connection()).await;
    assert_eq!(with_tools["tool_choice"], "auto");
    assert!(
        with_tools["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|tool| tool != &json!({"type": "deepseek_web_search"})),
        "{with_tools}"
    );
}

/// A non-official Responses endpoint keeps its previous bodies: `none` without
/// function tools, `auto` with them, and never a provider search tool.
#[tokio::test]
async fn non_official_routes_keep_their_exact_requests() {
    let without_tools = recorded_body(
        search_request(None, vec![Message::text(Role::User, "hi")]),
        connection(ModelProtocol::OpenaiResponses),
    )
    .await;
    assert!(
        without_tools.get("tool_choice").is_none(),
        "{without_tools}"
    );
    assert!(without_tools.get("tools").is_none(), "{without_tools}");
    let mut with_tools = search_request(None, vec![Message::text(Role::User, "hi")]);
    with_tools.tools = Some(Arc::new(vec![function_tool()]));
    let with_tools = recorded_body(with_tools, connection(ModelProtocol::OpenaiResponses)).await;
    assert_eq!(with_tools["tool_choice"], "auto");
    assert!(
        with_tools["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|tool| tool != &json!({"type": "deepseek_web_search"})),
        "{with_tools}"
    );
}

/// The suggestion after a search turn clears the one-turn switch the finished
/// turn left in the cloned metadata: its full body declares no search tool and
/// keeps the search-off shape.
#[tokio::test]
async fn a_suggestion_request_after_a_search_turn_declares_no_search_tool() {
    let turn = search_request(Some(true), vec![Message::text(Role::User, "查一下")]);
    let suggestion = dim_agent_capabilities::prompt_suggestion::suggestion_request(
        &Arc::new(turn),
        &[MessagePart::Text {
            provider_metadata: None,
            text: "答案".into(),
            start_time: None,
            end_time: None,
        }],
        "下一句",
    );
    let body = recorded_body((*suggestion).clone(), official_deepseek_connection()).await;
    assert_eq!(
        body,
        json!({
            "model": "deepseek-flash",
            "input": [
                {"type": "message", "role": "user",
                 "content": [{"type": "input_text", "text": "查一下"}]},
                {"type": "message", "role": "assistant",
                 "content": [{"type": "output_text", "text": "答案"}]},
                {"type": "message", "role": "user",
                 "content": [{"type": "input_text", "text": "下一句"}]}
            ],
            "tool_choice": "none",
            "stream": true
        })
    );
}
