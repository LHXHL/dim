use agent_client_protocol::{Error, schema::ProtocolVersion};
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
use tokio::sync::{Notify, mpsc, oneshot};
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
        live: Option<LiveQueue>,
    },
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
                Delivery::Active { live: Some(q), .. } => q.order.len(),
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
            Self::Active { live, .. } => live.as_mut(),
            _ => None,
        }
    }

    fn notice(
        &mut self,
        method: String,
        mut params: Value,
        attached: &mut HashSet<String>,
    ) -> bool {
        if is_tool_live_notice(&method, &params) {
            if let Some(live) = self.live() {
                let Value::String(session) = params["sessionId"].take() else {
                    return false;
                };
                if attached.contains(&session) {
                    let Ok(snapshot) = serde_json::from_value(params["data"].take()) else {
                        return false;
                    };
                    live.push(session, snapshot);
                }
            }
            return true;
        }
        if method == "session.closed"
            && let Some(id) = params["sessionId"].as_str()
        {
            self.detach(id, attached);
        }
        self.send(Native::Notice { method, params })
    }

    fn detach(&mut self, id: &str, attached: &mut HashSet<String>) {
        attached.remove(id);
        if let Some(live) = self.live() {
            live.forget(id);
        }
    }

    fn send(&self, event: Native) -> bool {
        match self {
            Self::Active { tx, .. } => tx.try_send(event).is_ok(),
            Self::Waiting(_) => true,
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

struct Call {
    generation: u64,
    method: &'static str,
    params: Value,
    reply: oneshot::Sender<Result<Value, Error>>,
}

#[derive(Clone)]
pub(crate) struct Rpc {
    calls: mpsc::Sender<Call>,
    state: Arc<RwLock<State>>,
}
struct State {
    generation: u64,
    ready: bool,
    features: Vec<String>,
    delivery: Delivery,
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
            delivery: Delivery::Waiting(failure),
            generation: 0,
            ready: true,
            features: client.features().to_vec(),
        }));
        let (calls, incoming) = mpsc::channel(128);
        let driver = Driver {
            state: state.clone(),
            pending: HashMap::new(),
        };
        tasks.spawn(drive(client, incoming, stop, driver, features));
        (Self { calls, state }, failed)
    }

    pub(crate) fn waiting_for_subscription(&self) -> bool {
        self.state
            .read()
            .is_ok_and(|state| matches!(state.delivery, Delivery::Waiting(_)))
    }

    pub(crate) fn subscribe(&self, protocol: ProtocolVersion) -> Result<NativeReceiver, Error> {
        let mut state = self.state.write().map_err(|_| unavailable())?;
        if !matches!(state.delivery, Delivery::Waiting(_)) {
            return Err(unavailable());
        }
        let (notices, events) = mpsc::channel(256);
        let wake = Arc::new(Notify::new());
        state.delivery = Delivery::Active {
            tx: notices,
            live: (protocol == ProtocolVersion::V2).then(|| LiveQueue {
                wake: wake.clone(),
                ..Default::default()
            }),
        };
        Ok(NativeReceiver {
            reliable: events,
            state: self.state.clone(),
            generation: state.ready.then_some(state.generation),
            wake,
            prefer_reliable: false,
        })
    }

    pub(crate) fn supports(&self, method: &str) -> bool {
        matches!(
            method,
            "session.attach"
                | "session.detach"
                | "session.submit"
                | "session.stop"
                | "session.list"
                | "session.close"
        ) || self
            .state
            .read()
            .is_ok_and(|state| state.features.iter().any(|feature| feature == method))
    }

    pub(crate) async fn call(&self, method: &'static str, params: Value) -> Result<Value, Error> {
        let generation = {
            let state = self.state.read().map_err(|_| unavailable())?;
            if !state.ready {
                return Err(unavailable());
            }
            state.generation
        };
        let (reply, result) = oneshot::channel();
        self.calls
            .send(Call {
                generation,
                method,
                params,
                reply,
            })
            .await
            .map_err(|_| unavailable())?;
        result.await.map_err(|_| unavailable())?
    }
    pub(crate) fn generation(&self) -> u64 {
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

struct Driver {
    state: Arc<RwLock<State>>,
    pending: HashMap<u64, oneshot::Sender<Result<Value, Error>>>,
}

impl Drop for Driver {
    fn drop(&mut self) {
        let delivery = {
            let mut state = self.state.write().unwrap_or_else(PoisonError::into_inner);
            state.ready = false;
            std::mem::replace(&mut state.delivery, Delivery::Closed)
        };
        for (_, reply) in self.pending.drain() {
            let _ = reply.send(Err(unavailable()));
        }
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
                    if call.generation != state.read().unwrap().generation {
                        let _ = call.reply.send(Err(unavailable()));
                        continue;
                    }
                    track(&mut attached, &call, state);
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
                        Ok(id) => { pending.insert(id, call.reply); }
                        Err(error) => {
                            let oversized = error
                                .downcast_ref::<dim_client::RequestTooLarge>()
                                .is_some();
                            let _ = call.reply.send(Err(send_error(error)));
                            if !oversized { break; }
                        }
                    }
                }
                message = client.next() => match message {
                    Ok(Message::Response { id, result }) => {
                        let Some(reply) = pending.remove(&id) else { break 'connection };
                        let _ = reply.send(result.map_err(|error| boundary(Box::new(error))));
                    }
                    Ok(Message::Notice { method, params }) => {
                        if !state.write().unwrap().delivery.notice(method, params, &mut attached) {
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
            state.generation += 1;
            if let Some(live) = state.delivery.live() {
                live.order.clear();
                live.latest.clear();
            }
            for (_, reply) in pending.drain() {
                let _ = reply.send(Err(unavailable()));
            }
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
                    state.features = client.features().to_vec();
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
                    let Some(call) = call else { break 'connection };
                    let _ = call.reply.send(Err(unavailable()));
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

fn track(attached: &mut HashSet<String>, call: &Call, state: &RwLock<State>) {
    let Some(id) = call.params.get("sessionId").and_then(Value::as_str) else {
        return;
    };
    match call.method {
        "session.attach" => {
            attached.insert(id.to_owned());
        }
        "session.detach" => {
            state.write().unwrap().delivery.detach(id, attached);
        }
        _ => {}
    }
}

fn send_error(error: dim_client::Error) -> Error {
    if error
        .downcast_ref::<dim_client::RequestTooLarge>()
        .is_some()
    {
        Error::new(-32602, "App Server request exceeds the 16 MiB frame limit")
            .data(json!({"code":"request_too_large"}))
    } else {
        boundary(error)
    }
}

#[cfg(all(test, unix))]
mod flow;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v1_drops_tool_live_notices_before_enqueueing_while_v2_delivers_them() {
        let mut attached = HashSet::from(["session".to_owned()]);
        let mut notice = |delivery: &mut Delivery| {
            delivery.notice(
                "session.notice".into(),
                json!({
                    "sessionId": "session",
                    "source": dim_agent_types::TOOL_LIVE_NOTICE_SOURCE,
                    "kind": dim_agent_types::TOOL_LIVE_NOTICE_KIND,
                    "data": {"branchId": "main", "revision": 1, "waiting": [], "batch": null},
                }),
                &mut attached,
            )
        };
        let (tx, mut rx) = mpsc::channel(1);
        let mut v1 = Delivery::Active { tx, live: None };
        for _ in 0..4 {
            assert!(notice(&mut v1));
        }
        assert!(rx.try_recv().is_err());

        let (tx, mut rx) = mpsc::channel(1);
        let mut v2 = Delivery::Active {
            tx,
            live: Some(LiveQueue::default()),
        };
        assert!(notice(&mut v2));
        assert!(notice(&mut v2));
        assert!(v2.notice("session.model.progress".into(), json!({}), &mut attached));
        assert!(
            matches!(rx.try_recv(), Ok(Native::Notice { method, .. }) if method == "session.model.progress")
        );
        assert!(matches!(
            v2.live().unwrap().pop(),
            Some(Native::ToolLive { .. })
        ));
        assert!(v2.live().unwrap().pop().is_none());
    }
}
