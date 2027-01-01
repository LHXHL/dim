use agent_client_protocol::Error;
use dim_agent_types::ToolLiveSnapshot;
use dim_client::{Client, Message};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::{self, Write},
    sync::{Arc, PoisonError, RwLock},
    time::Duration,
};
use tokio::sync::{Notify, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore, mpsc, oneshot};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

pub(crate) enum Native {
    Notice {
        method: String,
        params: Value,
    },
    ToolLive {
        session: String,
        snapshot: ToolLiveSnapshot,
    },
    Lost,
    Restored {
        same_instance: bool,
        generation: u64,
        deadline: tokio::time::Instant,
    },
    Closed,
}

enum Delivery {
    Waiting(oneshot::Sender<()>),
    Active {
        tx: mpsc::Sender<Native>,
        live: LiveQueue,
    },
    Draining,
    Closed,
}

#[derive(Default)]
struct LiveQueue {
    order: VecDeque<(String, String)>,
    latest: HashMap<(String, String), ToolLiveSnapshot>,
    wake: Arc<Notify>,
}

impl LiveQueue {
    fn push(&mut self, session: String, snapshot: ToolLiveSnapshot) {
        let key = (session, snapshot.branch_id.clone());
        if let Some(previous) = self.latest.get_mut(&key) {
            if snapshot.revision > previous.revision {
                *previous = snapshot;
            }
        } else {
            self.order.push_back(key.clone());
            self.latest.insert(key, snapshot);
            self.wake.notify_one();
        }
    }

    fn pop(&mut self) -> Option<Native> {
        let key = self.order.pop_front()?;
        let snapshot = self.latest.remove(&key).unwrap();
        Some(Native::ToolLive {
            session: key.0,
            snapshot,
        })
    }

    fn forget(&mut self, id: &str) {
        self.order.retain(|(session, _)| session != id);
        self.latest.retain(|(session, _), _| session != id);
    }
}

pub(crate) struct NativeReceiver {
    reliable: mpsc::Receiver<Native>,
    state: Arc<RwLock<State>>,
    generation: Option<u64>,
    wake: Arc<Notify>,
    prefer_reliable: bool,
}

impl Drop for NativeReceiver {
    fn drop(&mut self) {
        let mut state = self.state.write().unwrap_or_else(PoisonError::into_inner);
        if matches!(state.delivery, Delivery::Active { .. }) {
            state.delivery = Delivery::Draining;
        }
    }
}

impl NativeReceiver {
    fn reliable(&mut self, event: Native) -> Native {
        if let Native::Restored { generation, .. } = &event {
            self.generation = Some(*generation);
        }
        self.prefer_reliable = false;
        event
    }

    fn live(&mut self) -> Option<Native> {
        let mut state = self.state.write().unwrap();
        if !state.ready || Some(state.generation) != self.generation {
            return None;
        }
        let event = state.delivery.live()?.pop()?;
        self.prefer_reliable = true;
        Some(event)
    }

    pub(crate) fn pending(&mut self) -> impl Iterator<Item = Native> + '_ {
        let (mut reliable, mut live) = {
            let state = self.state.read().unwrap();
            let count = match &state.delivery {
                Delivery::Active { live, .. } => live.order.len(),
                _ => 0,
            };
            (self.reliable.len(), count)
        };
        std::iter::from_fn(move || {
            if reliable > 0 {
                reliable -= 1;
                let event = self.reliable.try_recv().ok()?;
                return Some(self.reliable(event));
            }
            live = live.checked_sub(1)?;
            self.live()
        })
    }

    pub(crate) async fn recv(&mut self) -> Option<Native> {
        loop {
            if self.prefer_reliable
                && let Ok(event) = self.reliable.try_recv()
            {
                return Some(self.reliable(event));
            }
            if let Some(event) = self.live() {
                return Some(event);
            }
            tokio::select! {
                event = self.reliable.recv() => return event.map(|event| self.reliable(event)),
                () = self.wake.notified() => {}
            }
        }
    }
}

fn is_tool_live_notice(method: &str, params: &Value) -> bool {
    method == "session.notice"
        && params["source"] == dim_agent_types::TOOL_LIVE_NOTICE_SOURCE
        && params["kind"] == dim_agent_types::TOOL_LIVE_NOTICE_KIND
}

impl Delivery {
    fn live(&mut self) -> Option<&mut LiveQueue> {
        match self {
            Self::Active { live, .. } => Some(live),
            _ => None,
        }
    }

    fn notice(&mut self, method: String, mut params: Value) -> bool {
        if is_tool_live_notice(&method, &params) {
            if let Some(live) = self.live() {
                let Value::String(session) = params["sessionId"].take() else {
                    return false;
                };
                let Ok(snapshot) = serde_json::from_value(params["data"].take()) else {
                    return false;
                };
                live.push(session, snapshot);
            }
            return true;
        }
        if method == "session.closed"
            && let Some(id) = params["sessionId"].as_str()
        {
            self.forget_live(id);
        }
        self.send(Native::Notice { method, params })
    }

    fn forget_live(&mut self, id: &str) {
        if let Some(live) = self.live() {
            live.forget(id);
        }
    }

    fn send(&self, event: Native) -> bool {
        match self {
            Self::Active { tx, .. } => tx.try_send(event).is_ok(),
            Self::Waiting(_) | Self::Draining => true,
            Self::Closed => false,
        }
    }
}

pub(crate) fn report_new_instance() {
    let _ = writeln!(
        io::stderr(),
        "ACP reconnected to a new App Server instance; restoring persisted sessions"
    );
}

const CHILD_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const STATIC: &str = "session.history.static";

#[derive(Default)]
pub(crate) struct Member {
    pub(crate) owned: tokio::sync::OnceCell<bool>,
    request: Arc<tokio::sync::Mutex<()>>,
}

type ChildAdmission = (OwnedMutexGuard<()>, OwnedSemaphorePermit);

struct Call {
    child_admission: Option<ChildAdmission>,
    generation: u64,
    method: &'static str,
    params: Value,
    sent: Option<oneshot::Sender<()>>,
    reply: oneshot::Sender<Result<Value, Error>>,
}

#[derive(Clone)]
pub(crate) struct Rpc {
    child_reads: Arc<Semaphore>,
    outstanding_children: Arc<Semaphore>,
    tasks: TaskTracker,
    calls: mpsc::Sender<Call>,
    state: Arc<RwLock<State>>,
    pinned: Option<(u64, Arc<[String]>)>,
}
struct State {
    owners: HashMap<String, Arc<Member>>,
    changed: CancellationToken,
    generation: u64,
    ready: bool,
    features: Arc<[String]>,
    delivery: Delivery,
}

impl State {
    fn archive_supported(&self) -> bool {
        [
            "session.archive",
            "session.archive.liveLoops",
            "session.unarchive",
            "session.summaries",
            "session.branches",
            "session.turn.get",
        ]
        .into_iter()
        .all(|method| self.features.iter().any(|feature| feature == method))
    }
}

pub(crate) fn unavailable() -> Error {
    Error::new(
        -32001,
        "App Server connection is unavailable; a submitted operation may have been accepted",
    )
    .data(json!({"code":"daemon_unavailable"}))
}

pub(crate) fn missing_features(missing: &[&str]) -> Error {
    Error::new(
        -32001,
        format!(
            "App Server does not support required ACP v2 capabilities: {}",
            missing.join(", ")
        ),
    )
    .data(json!({"code":"daemon_unavailable"}))
}

const NO_AVAILABLE_MODEL_GUIDANCE: &str = concat!(
    "No available model; configure a provider with 'dimcode login' ",
    "or pass '--model-config PATH'",
);

pub(crate) fn boundary(error: dim_client::Error) -> Error {
    if let Some(error) = error.downcast_ref::<dim_client::RpcError>() {
        let app = error
            .data
            .as_ref()
            .and_then(|data| data.get("appError"))
            .and_then(Value::as_str);
        if app == Some("provider_failed") && error.message == "No available model" {
            return Error::new(-32001, NO_AVAILABLE_MODEL_GUIDANCE)
                .data(json!({"code":"no_available_model","nativeAppError":"provider_failed"}));
        }
        let code = match error.code {
            -32601 | -32602 => error.code,
            _ => -32001,
        };
        Error::new(code, error.message.clone())
            .data(json!({"code":"native_error","nativeAppError":app}))
    } else {
        unavailable()
    }
}

impl Rpc {
    pub(crate) fn start(
        client: Client,
        tasks: &TaskTracker,
        stop: CancellationToken,
        features: &'static [&'static str],
    ) -> (Self, oneshot::Receiver<()>) {
        let (failure, failed) = oneshot::channel();
        let state = Arc::new(RwLock::new(State {
            changed: CancellationToken::new(),
            delivery: Delivery::Waiting(failure),
            owners: HashMap::new(),
            generation: 0,
            ready: true,
            features: client.features().into(),
        }));
        let (calls, incoming) = mpsc::channel(128);
        let driver = Driver {
            state: state.clone(),
            pending: HashMap::new(),
        };
        tasks.spawn(drive(client, incoming, stop, driver, features));
        (
            Self {
                calls,
                state,
                pinned: None,
                tasks: tasks.clone(),
                child_reads: Arc::new(Semaphore::new(4)),
                outstanding_children: Arc::new(Semaphore::new(32)),
            },
            failed,
        )
    }

    pub(crate) fn waiting_for_subscription(&self) -> bool {
        self.state
            .read()
            .is_ok_and(|state| matches!(state.delivery, Delivery::Waiting(_)))
    }

    pub(crate) fn subscribe(&self) -> Result<NativeReceiver, Error> {
        let mut state = self.state.write().map_err(|_| unavailable())?;
        if !matches!(state.delivery, Delivery::Waiting(_)) {
            return Err(unavailable());
        }
        let (notices, events) = mpsc::channel(256);
        let wake = Arc::new(Notify::new());
        state.delivery = Delivery::Active {
            tx: notices,
            live: LiveQueue {
                wake: wake.clone(),
                ..Default::default()
            },
        };
        Ok(NativeReceiver {
            reliable: events,
            state: self.state.clone(),
            generation: state.ready.then_some(state.generation),
            wake,
            prefer_reliable: false,
        })
    }

    pub(crate) fn pin_connection(&mut self) -> Result<(), Error> {
        let state = self.state.read().map_err(|_| unavailable())?;
        if !state.ready {
            return Err(unavailable());
        }
        self.pinned = Some((state.generation, state.features.clone()));
        Ok(())
    }

    pub(crate) fn archive_supported(&self) -> bool {
        self.state
            .read()
            .is_ok_and(|state| state.archive_supported())
    }

    pub(crate) fn supports(&self, method: &str) -> bool {
        let offered = |features: &[String]| features.iter().any(|feature| feature == method);
        matches!(
            method,
            "session.attach"
                | "session.detach"
                | "session.submit"
                | "session.stop"
                | "session.list"
                | "session.close"
        ) || match &self.pinned {
            Some((_, features)) => offered(features),
            None => self
                .state
                .read()
                .is_ok_and(|state| offered(&state.features)),
        }
    }

    pub(crate) async fn call(&self, method: &'static str, params: Value) -> Result<Value, Error> {
        let generation = if let Some((generation, _)) = &self.pinned {
            *generation
        } else {
            let state = self.state.read().map_err(|_| unavailable())?;
            if !state.ready {
                return Err(unavailable());
            }
            if matches!(method, "session.archive" | "session.unarchive")
                && !state.archive_supported()
            {
                return Err(Error::method_not_found());
            }
            state.generation
        };
        self.call_at(generation, method, params).await
    }

    pub(crate) async fn call_at(
        &self,
        generation: u64,
        method: &'static str,
        params: Value,
    ) -> Result<Value, Error> {
        self.request(generation, method, params, None, None)
            .await?
            .await
            .map_err(|_| unavailable())?
    }

    async fn request(
        &self,
        generation: u64,
        method: &'static str,
        params: Value,
        sent: Option<oneshot::Sender<()>>,
        child_admission: Option<ChildAdmission>,
    ) -> Result<oneshot::Receiver<Result<Value, Error>>, Error> {
        let (reply, result) = oneshot::channel();
        self.calls
            .send(Call {
                child_admission,
                generation,
                method,
                params,
                sent,
                reply,
            })
            .await
            .map_err(|_| unavailable())?;
        Ok(result)
    }
    pub(crate) async fn disconnected(&self, generation: u64) {
        let changed = {
            let state = self.state.read().unwrap_or_else(PoisonError::into_inner);
            if !state.ready || state.generation != generation {
                return;
            }
            state.changed.clone()
        };
        changed.cancelled().await;
    }

    pub(crate) async fn cancel_login(&self, attempt: Value) {
        let _ = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let (generation, ready, changed) = {
                    let state = self.state.read().unwrap_or_else(PoisonError::into_inner);
                    if matches!(state.delivery, Delivery::Closed) {
                        return;
                    }
                    (state.generation, state.ready, state.changed.clone())
                };
                if !ready {
                    changed.cancelled().await;
                    continue;
                }
                let (sent, dispatched) = oneshot::channel();
                let Ok(reply) = self
                    .request(
                        generation,
                        "account.login.cancel",
                        attempt.clone(),
                        Some(sent),
                        None,
                    )
                    .await
                else {
                    return;
                };
                let _ = dispatched.await;
                match tokio::time::timeout(Duration::from_secs(2), reply).await {
                    Ok(Err(_)) => continue,
                    Ok(Ok(_)) | Err(_) => return,
                }
            }
        })
        .await;
    }

    pub(crate) async fn child_page<T: DeserializeOwned>(
        &self,
        generation: u64,
        member: &Member,
        params: Value,
    ) -> Result<T, Error> {
        self.child_request(generation, member, STATIC, params).await
    }

    pub(crate) async fn child_request<T: DeserializeOwned>(
        &self,
        generation: u64,
        member: &Member,
        method: &'static str,
        params: Value,
    ) -> Result<T, Error> {
        let lock = member
            .request
            .clone()
            .try_lock_owned()
            .map_err(|_| unavailable())?;
        let deadline = tokio::time::Instant::now() + CHILD_REQUEST_TIMEOUT;
        let (permit, response) = tokio::time::timeout_at(deadline, async {
            let permit = self.child_reads.clone().acquire_owned().await.unwrap();
            let slot = self
                .outstanding_children
                .clone()
                .acquire_owned()
                .await
                .unwrap();
            let response = self
                .request(generation, method, params, None, Some((lock, slot)))
                .await?;
            Ok::<_, Error>((permit, response))
        })
        .await
        .map_err(|_| unavailable())??;
        let value = self
            .tasks
            .spawn(async move {
                let _permit = permit;
                tokio::time::timeout_at(deadline, response)
                    .await
                    .map_err(|_| unavailable())?
                    .map_err(|_| unavailable())?
            })
            .await
            .map_err(|_| unavailable())??;
        serde_json::from_value(value).map_err(|_| Error::internal_error())
    }

    pub(crate) fn child_owner(&self, child: &str) -> Arc<Member> {
        self.state
            .write()
            .unwrap()
            .owners
            .entry(child.into())
            .or_default()
            .clone()
    }

    pub(crate) fn generation(&self) -> u64 {
        if let Some((generation, _)) = &self.pinned {
            return *generation;
        }
        self.state
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .generation
    }
    pub(crate) fn ready(&self) -> bool {
        self.state.read().is_ok_and(|state| state.ready)
    }

    pub(crate) async fn typed<T: DeserializeOwned>(
        &self,
        method: &'static str,
        params: Value,
    ) -> Result<T, Error> {
        let result = self.call(method, params).await?;
        serde_json::from_value(result).map_err(|_| {
            Error::internal_error().data(json!({"code":"invalid_native_response","method":method}))
        })
    }
}

struct PendingCall {
    child_admission: Option<ChildAdmission>,
    reply: oneshot::Sender<Result<Value, Error>>,
    detach: Option<String>,
}

struct Driver {
    state: Arc<RwLock<State>>,
    pending: HashMap<u64, PendingCall>,
}

impl Drop for Driver {
    fn drop(&mut self) {
        let delivery = {
            let mut state = self.state.write().unwrap_or_else(PoisonError::into_inner);
            state.ready = false;
            state.changed.cancel();
            std::mem::replace(&mut state.delivery, Delivery::Closed)
        };
        self.pending.clear();
        if let Delivery::Waiting(failure) = delivery {
            let _ = failure.send(());
        } else {
            delivery.send(Native::Closed);
        }
    }
}

async fn drive(
    mut client: Client,
    mut calls: mpsc::Receiver<Call>,
    stop: CancellationToken,
    mut driver: Driver,
    features: &'static [&'static str],
) {
    let config = client.connection_config().clone();
    let mut attached = HashSet::new();
    let mut usable = true;
    let Driver { state, pending } = &mut driver;
    'connection: loop {
        loop {
            tokio::select! {
                biased;
                () = stop.cancelled() => break 'connection,
                call = calls.recv(), if pending.len() < 128 => {
                    let Some(call) = call else { break 'connection };
                    if call.generation != state.read().unwrap().generation
                        || call.method == "session.archive" && call.reply.is_closed()
                        || call.sent.as_ref().is_some_and(oneshot::Sender::is_closed) {
                        continue;
                    }
                    let detach = track(&mut attached, &call);
                    let sent = tokio::select! {
                        biased;
                        () = stop.cancelled() => {
                            usable = false;
                            let _ = call.reply.send(Err(unavailable()));
                            break 'connection;
                        }
                        sent = client.send(call.method, call.params) => sent,
                    };
                    match sent {
                        Ok(id) => {
                            pending.insert(id, PendingCall {
                                reply: call.reply,
                                detach,
                                child_admission: call.child_admission,
                            });
                            if let Some(sent) = call.sent {
                                let _ = sent.send(());
                            }
                        }
                        Err(error) if error.is::<dim_client::RequestTooLarge>() => {
                            let _ = call.reply.send(Err(Error::new(
                                -32602, "App Server request exceeds the 16 MiB frame limit",
                            ).data(json!({"code":"request_too_large"}))));
                        }
                        Err(_) => break,
                    }
                }
                message = client.next() => match message {
                    Ok(Message::Response { id, result }) => {
                        let Some(call) = pending.remove(&id) else { break 'connection };
                        drop(call.child_admission);
                        if result.is_ok() && let Some(session) = call.detach {
                            state.write().unwrap().delivery.forget_live(&session);
                        }
                        let _ = call.reply.send(result.map_err(|error| boundary(Box::new(error))));
                    }
                    Ok(Message::Notice { method, params }) => {
                        if !state.write().unwrap().delivery.notice(method, params) {
                            break 'connection;
                        }
                    }
                    Err(error) if error.downcast_ref::<std::io::Error>().is_some() => break,
                    Err(_) => break 'connection,
                }
            }
        }
        usable = false;
        {
            let mut state = state.write().unwrap();
            state.ready = false;
            state.owners.clear();
            state.generation += 1;
            std::mem::take(&mut state.changed).cancel();
            if let Some(live) = state.delivery.live() {
                live.order.clear();
                live.latest.clear();
            }
            pending.clear();
            if !state.delivery.send(Native::Lost) {
                break;
            }
        }
        let instance = client.instance_id().to_owned();
        attached.clear();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let reconnect = async {
            let mut delay = Duration::from_millis(250);
            loop {
                tokio::time::sleep(delay).await;
                if let Ok(client) = Client::connect_with_features(&config, features).await {
                    return client;
                }
                delay = (delay * 2).min(Duration::from_secs(2));
            }
        };
        tokio::pin!(reconnect);
        let timeout = tokio::time::sleep_until(deadline);
        tokio::pin!(timeout);
        loop {
            tokio::select! {
                () = stop.cancelled() => break 'connection,
                () = &mut timeout => break 'connection,
                restored = &mut reconnect => {
                    client = restored;
                    usable = true;
                    let mut state = state.write().unwrap();
                    state.ready = true;
                    std::mem::take(&mut state.changed).cancel();
                    state.features = client.features().into();
                    let same_instance = client.instance_id() == instance;
                    if !same_instance && matches!(state.delivery, Delivery::Waiting(_)) {
                        drop(state);
                        report_new_instance();
                    } else if !state.delivery.send(Native::Restored {
                        same_instance, generation: state.generation, deadline,
                    }) {
                        break 'connection;
                    }
                    break;
                }
                call = calls.recv() => {
                    if call.is_none() { break 'connection; }
                }
            }
        }
    }
    drop(driver);
    if stop.is_cancelled() && usable {
        let _ = tokio::time::timeout(Duration::from_secs(5), async {
            for id in attached {
                let _ = client.rpc("session.detach", json!({"sessionId":id})).await;
            }
        })
        .await;
    }
}

fn track(attached: &mut HashSet<String>, call: &Call) -> Option<String> {
    let id = call.params.get("sessionId")?.as_str()?;
    match call.method {
        "session.attach" => {
            attached.insert(id.to_owned());
            None
        }
        "session.detach" => Some(attached.take(id).unwrap_or_else(|| id.to_owned())),
        _ => None,
    }
}

#[cfg(all(test, unix))]
mod flow;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_bursts_leave_the_reliable_queue_available_for_both_protocols() {
        let (tx, mut rx) = mpsc::channel(1);
        let mut delivery = Delivery::Active {
            tx,
            live: LiveQueue::default(),
        };
        for revision in 1..=512 {
            assert!(delivery.notice(
                "session.notice".into(),
                json!({
                    "sessionId": "session",
                    "source": dim_agent_types::TOOL_LIVE_NOTICE_SOURCE,
                    "kind": dim_agent_types::TOOL_LIVE_NOTICE_KIND,
                    "data": {"branchId": "main", "revision": revision, "waiting": [], "batch": null},
                }),
            ));
        }
        assert!(rx.try_recv().is_err());
        assert!(delivery.notice("session.model.progress".into(), json!({})));
        assert!(
            matches!(rx.try_recv(), Ok(Native::Notice { method, .. }) if method == "session.model.progress")
        );
        assert!(matches!(
            delivery.live().unwrap().pop(),
            Some(Native::ToolLive { snapshot, .. }) if snapshot.revision == 512
        ));
        assert!(delivery.live().unwrap().pop().is_none());
    }
}
