use agent_client_protocol::{
    Client, ConnectionTo, Error, ErrorCode, RequestCancellation, RequestCancellationHandle,
    Responder, UntypedMessage,
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, OnceLock},
};
use tokio_util::sync::CancellationToken;

const REPLAY_RESERVE: usize = 4 * 1024 * 1024;
const HISTORY_LIMIT: usize = 4 * 1024 * 1024;
const SHARED_REPLAY_LIMIT: usize = super::FRAME_LIMIT - REPLAY_RESERVE;

#[derive(Clone)]
pub(crate) struct ClientRequest {
    pub stop: CancellationToken,
    handle: Arc<Mutex<Option<RequestCancellationHandle>>>,
    pub sent: Arc<OnceLock<bool>>,
}

impl ClientRequest {
    pub(crate) fn new(stop: CancellationToken) -> Self {
        Self {
            stop,
            handle: Arc::default(),
            sent: Arc::default(),
        }
    }

    pub(crate) fn cancel(&self) {
        let mut handle = self.handle.lock().unwrap();
        self.sent.get_or_init(|| false);
        if let Some(request) = handle.take() {
            let _ = request.cancel();
        }
        self.stop.cancel();
    }
}

#[derive(Clone, Copy, Default)]
enum Budget {
    #[default]
    Shared,
    History,
    ParentReplay,
}

#[derive(Default)]
struct Pending {
    bytes: [usize; 3],
    frames: HashMap<String, VecDeque<(Budget, usize)>>,
}
struct PendingReply {
    responder: Option<Responder>,
    child: Option<ClientRequest>,
    decision: Option<Box<Result<Value, Error>>>,
}

impl PendingReply {
    fn take(&mut self) -> Option<Responder> {
        if let Some(child) = self.child.take() {
            child.cancel();
        }
        self.responder.take()
    }
}

#[derive(Default)]
struct Inflight {
    closing: bool,
    failure: Option<Error>,
    next: u64,
    responders: HashMap<u64, Arc<Mutex<PendingReply>>>,
}
#[derive(Clone, Default)]
pub(crate) struct Outbox {
    pub(crate) additional_directories: bool,
    budget: Budget,
    pending: Arc<Mutex<Pending>>,
    inflight: Arc<Mutex<Inflight>>,
    failed: CancellationToken,
    flushed: Arc<tokio::sync::Notify>,
}
pub(crate) fn closing_error() -> Error {
    Error::new(ErrorCode::REQUEST_CANCELLED, "ACP connection is closing")
        .data(json!({"code": "connection_closing"}))
}
fn overflow() -> Error {
    Error::new(-32001, "ACP reliable output exceeds its 16 MiB budget")
}
fn key(value: &Value) -> String {
    if let Some(id) = value.get("id") {
        format!(
            "{}:{id}",
            if value.get("method").is_some() {
                "request"
            } else {
                "response"
            }
        )
    } else {
        format!("notification:{}", value["method"])
    }
}
impl Outbox {
    pub(crate) fn history(&self) -> Self {
        Self {
            budget: Budget::History,
            ..self.clone()
        }
    }
    pub(crate) fn parent_replay(&self) -> Self {
        Self {
            budget: Budget::ParentReplay,
            ..self.clone()
        }
    }
    fn reserve(&self, value: &Value) -> Result<(), Error> {
        let frame_size = serde_json::to_vec(value)
            .map_err(|_| Error::internal_error())?
            .len()
            + 1;
        let size = match self.budget {
            Budget::Shared => frame_size.min(SHARED_REPLAY_LIMIT),
            Budget::History | Budget::ParentReplay => frame_size,
        };
        let mut pending = self.pending.lock().unwrap();
        if self.failed.is_cancelled()
            || frame_size > super::FRAME_LIMIT
            || pending.bytes[self.budget as usize] + size > super::FRAME_LIMIT
        {
            let error = overflow();
            self.fail(&error);
            self.failed.cancel();
            return Err(error);
        }
        pending.bytes[self.budget as usize] += size;
        pending
            .frames
            .entry(key(value))
            .or_default()
            .push_back((self.budget, size));
        Ok(())
    }
    pub(crate) fn fail(&self, error: &Error) {
        let mut inflight = self.inflight.lock().unwrap();
        if !inflight.closing {
            inflight.failure.get_or_insert_with(|| error.clone());
        }
    }
    pub(crate) fn failure(&self) -> Option<Error> {
        self.inflight.lock().unwrap().failure.clone()
    }
    pub(crate) async fn failed(&self) {
        self.failed.cancelled().await;
    }
    pub(crate) async fn drained(&self) -> Result<(), Error> {
        self.wait_for_capacity(super::FRAME_LIMIT).await
    }
    pub(crate) async fn wait_for_capacity(&self, size: usize) -> Result<(), Error> {
        self.wait_until(|| self.replay_fits(size)).await
    }
    pub(crate) async fn wait_until(&self, fits: impl Fn() -> bool) -> Result<(), Error> {
        loop {
            let flushed = self.flushed.notified();
            if fits() {
                return Ok(());
            }
            tokio::select! {
                () = flushed=>{},
                () = self.failed.cancelled()=>return Err(overflow()),
            }
        }
    }
    pub(crate) fn replay_fits(&self, size: usize) -> bool {
        self.fits(size, false)
    }
    pub(crate) fn image_fits(&self, size: usize) -> bool {
        let bytes = self.pending.lock().unwrap().bytes;
        let pending = bytes[Budget::Shared as usize] + bytes[Budget::ParentReplay as usize];
        pending == 0 || pending + size <= SHARED_REPLAY_LIMIT
    }
    pub(crate) fn fits(&self, size: usize, child: bool) -> bool {
        let pending = self.pending.lock().unwrap().bytes[self.budget as usize];
        let limit = match self.budget {
            _ if child => 1024 * 1024,
            Budget::Shared => SHARED_REPLAY_LIMIT,
            Budget::History | Budget::ParentReplay => HISTORY_LIMIT,
        };
        pending == 0 || pending + size <= limit
    }
    pub(crate) async fn wait_for_room(&self, method: &str, params: &Value) -> Result<(), Error> {
        let size = serde_json::to_vec(params)
            .map_err(|_| Error::internal_error())?
            .len()
            + method.len()
            + 64;
        if self.replay_fits(size) {
            return Ok(());
        }
        self.drained().await
    }
    pub(crate) fn error(&self) -> Error {
        overflow()
    }
    pub(crate) fn flushed(&self, line: &str) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let key = key(&value);
        let mut pending = self.pending.lock().unwrap();
        if let Some(queue) = pending.frames.get_mut(&key)
            && let Some((budget, size)) = queue.pop_front()
        {
            if queue.is_empty() {
                pending.frames.remove(&key);
            }
            pending.bytes[budget as usize] -= size;
            self.flushed.notify_waiters();
        }
    }
    pub(crate) fn notify(
        &self,
        cx: &ConnectionTo<Client>,
        method: &str,
        params: Value,
    ) -> Result<(), Error> {
        self.reserve(&json!({"jsonrpc":"2.0","method":method,"params":params}))?;
        cx.send_notification(UntypedMessage::new(method, params)?)
    }
    pub(crate) async fn request(
        &self,
        pending: &ClientRequest,
        cx: &ConnectionTo<Client>,
        method: &str,
        params: Value,
    ) -> Result<Value, Error> {
        let request = cx.prepare_request(UntypedMessage::new(method, params.clone())?);
        let response = {
            let mut handle = pending.handle.lock().unwrap();
            if pending.stop.is_cancelled() {
                return Err(Error::request_cancelled());
            }
            self.reserve(
                &json!({"jsonrpc":"2.0","id":request.id(),"method":method,"params":params}),
            )?;
            if cx.protocol_version() == Some(agent_client_protocol::schema::ProtocolVersion::V2)
                || params.get("requestId").is_some()
            {
                *handle = Some(request.cancellation_handle());
            }
            let response = request.block_task();
            pending.sent.get_or_init(|| true);
            response
        };
        response.await
    }
    fn register(&self, responder: Arc<Mutex<PendingReply>>) -> Option<u64> {
        let mut inflight = self.inflight.lock().unwrap();
        if inflight.closing {
            drop(inflight);
            let _ = send_closing(&responder, self);
            return None;
        }
        let id = inflight.next;
        inflight.next += 1;
        inflight.responders.insert(id, responder);
        Some(id)
    }
    fn unregister(&self, id: u64) {
        self.inflight.lock().unwrap().responders.remove(&id);
    }
    pub(crate) fn withdraw_children(&self) {
        let replies: Vec<_> = self
            .inflight
            .lock()
            .unwrap()
            .responders
            .values()
            .cloned()
            .collect();
        for reply in replies {
            if let Some(child) = &reply.lock().unwrap().child {
                child.cancel();
            }
        }
    }
    pub(crate) fn close_inflight(&self) {
        let responders = {
            let mut inflight = self.inflight.lock().unwrap();
            inflight.closing = true;
            let mut entries: Vec<_> = inflight.responders.drain().collect();
            entries.sort_unstable_by_key(|(id, _)| *id);
            entries
        };
        for (_, responder) in responders {
            let _ = send_closing(&responder, self);
        }
    }
}

#[derive(Clone)]
pub(crate) struct Stream(Arc<Mutex<PendingReply>>, Option<u64>);

impl Stream {
    pub(crate) fn respond_with_error(&self, outbox: &Outbox, error: Error) -> Result<(), Error> {
        if let Some(id) = self.1 {
            send(&self.0, id, Some(Err(error)), outbox)?;
        }
        Ok(())
    }

    pub(crate) fn pending(&self) -> bool {
        self.0.lock().unwrap().responder.is_some()
    }

    pub(crate) fn publish(&self, send: impl FnOnce() -> Result<(), Error>) -> Result<(), Error> {
        let pending = self.0.lock().unwrap();
        if pending.responder.is_none() {
            return Err(Error::request_cancelled());
        }
        send()
    }
}

pub(crate) struct Reply {
    id: Option<u64>,
    responder: Arc<Mutex<PendingReply>>,
    pub(crate) outbox: Outbox,
    cancellation: RequestCancellation,
    done: CancellationToken,
    _permit: Option<tokio::sync::OwnedSemaphorePermit>,
}
impl Reply {
    pub(crate) fn new(
        responder: Responder,
        outbox: Outbox,
        tasks: &tokio_util::task::TaskTracker,
        stop: CancellationToken,
        protocol: agent_client_protocol::schema::ProtocolVersion,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Self {
        let read = permit.is_some()
            && !(protocol == agent_client_protocol::schema::ProtocolVersion::V2
                && responder.method() == "session/resume")
            && matches!(
                responder.method(),
                "session/list"
                    | "session/load"
                    | "session/resume"
                    | "_lody/session/history/read"
                    | "_lody/rate_limits/get"
            );
        let cancellation = responder.cancellation();
        let responder = Arc::new(Mutex::new(PendingReply {
            responder: Some(responder),
            child: None,
            decision: None,
        }));
        let done = CancellationToken::new();
        let id = outbox.register(responder.clone());
        if read && let Some(id) = id {
            let responder = responder.clone();
            let outbox = outbox.clone();
            let cancellation = cancellation.clone();
            let done = done.clone();
            tasks.spawn(async move {
                tokio::select! {
                    () = stop.cancelled()=>{},
                    () = done.cancelled()=>{},
                    () = cancellation.cancelled()=>{
                        let _ = send(
                            &responder,
                            id,
                            Some(Err(Error::request_cancelled())),
                            &outbox,
                        );
                    }
                }
            });
        }
        Self {
            id,
            responder,
            outbox,
            cancellation,
            done,
            _permit: permit,
        }
    }
    pub(crate) fn child(
        &self,
    ) -> Result<(agent_client_protocol::v2::schema::RequestId, ClientRequest), Error> {
        let mut slot = self.responder.lock().unwrap();
        let parent = slot.responder.as_ref().ok_or_else(closing_error)?;
        let id = parent
            .id()
            .clone()
            .try_into()
            .map_err(|_| Error::invalid_request())?;
        let child = ClientRequest::new(CancellationToken::new());
        slot.child = Some(child.clone());
        Ok((id, child))
    }
    pub(crate) fn decide(&self, result: impl FnOnce() -> Result<Value, Error>) {
        let mut slot = self.responder.lock().unwrap();
        if slot.responder.is_some() {
            debug_assert!(slot.decision.is_none());
            slot.decision = Some(Box::new(result()));
            if let Some(child) = slot.child.take() {
                child.cancel();
            }
        }
    }

    pub(crate) fn flush_decision(mut self) -> Result<(), Error> {
        let Some(id) = self.id.take() else {
            return Ok(());
        };
        send(&self.responder, id, None, &self.outbox)
    }

    pub(crate) fn stream(&self) -> Stream {
        Stream(self.responder.clone(), self.id)
    }
    pub(crate) fn cancellation(&self) -> RequestCancellation {
        self.cancellation.clone()
    }
    pub(crate) fn respond(self, value: impl serde::Serialize) -> Result<(), Error> {
        self.respond_with_result(Ok(value))
    }
    pub(crate) fn respond_with_error(self, error: Error) -> Result<(), Error> {
        self.respond_with_result(Err::<Value, Error>(error))
    }
    pub(crate) fn respond_with_result(
        mut self,
        result: Result<impl serde::Serialize, Error>,
    ) -> Result<(), Error> {
        let result = result
            .and_then(|value| serde_json::to_value(value).map_err(|_| Error::internal_error()));
        let Some(id) = self.id.take() else {
            return Ok(());
        };
        send(&self.responder, id, Some(result), &self.outbox)
    }
}
impl Drop for Reply {
    fn drop(&mut self) {
        self.done.cancel();
        if let Some(id) = self.id.take() {
            self.outbox.unregister(id);
        }
    }
}
fn send(
    slot: &Mutex<PendingReply>,
    id: u64,
    result: Option<Result<Value, Error>>,
    outbox: &Outbox,
) -> Result<(), Error> {
    let mut slot = slot.lock().unwrap();
    let Some(responder) = slot.take() else {
        return Ok(());
    };
    let result = result.unwrap_or_else(|| *slot.decision.take().expect("decided reply"));
    let frame = response_frame(&responder, &result);
    let sent = outbox
        .reserve(&frame)
        .and_then(|()| responder.respond_with_result(result));
    drop(slot);
    outbox.unregister(id);
    sent
}
fn send_closing(slot: &Mutex<PendingReply>, outbox: &Outbox) -> Result<(), Error> {
    let mut slot = slot.lock().unwrap();
    let Some(responder) = slot.take() else {
        return Ok(());
    };
    let result = slot.decision.take().map_or_else(
        || Err(outbox.failure().unwrap_or_else(closing_error)),
        |decision| *decision,
    );
    let frame = response_frame(&responder, &result);
    let _ = outbox.reserve(&frame);
    responder.respond_with_result(result)
}
fn response_frame(responder: &Responder, result: &Result<Value, Error>) -> Value {
    match result {
        Ok(value) => json!({"jsonrpc":"2.0","id":responder.id(),"result":value}),
        Err(error) => json!({"jsonrpc":"2.0","id":responder.id(),"error":error}),
    }
}
