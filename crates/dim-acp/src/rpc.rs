use agent_client_protocol::{Error, schema::ProtocolVersion};
use dim_client::{Client, Message};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    io::{self, Write},
    sync::{Arc, PoisonError, RwLock},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

pub(crate) enum Native {
    Notice {
        method: String,
        params: Value,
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
    Active { tx: mpsc::Sender<Native>, v2: bool },
    Closed,
}

pub(crate) fn is_tool_live_notice(method: &str, params: &Value) -> bool {
    method == "session.notice"
        && params["source"] == dim_agent_types::TOOL_LIVE_NOTICE_SOURCE
        && params["kind"] == dim_agent_types::TOOL_LIVE_NOTICE_KIND
}

impl Delivery {
    fn send(&self, event: Native) -> bool {
        match self {
            Self::Waiting(_) => true,
            Self::Active { tx, v2 } => match &event {
                Native::Notice { method, params }
                    if !*v2 && is_tool_live_notice(method, params) =>
                {
                    true
                }
                _ => tx.try_send(event).is_ok(),
            },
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

    pub(crate) fn subscribe(
        &self,
        protocol: ProtocolVersion,
    ) -> Result<mpsc::Receiver<Native>, Error> {
        let mut state = self.state.write().map_err(|_| unavailable())?;
        if !matches!(state.delivery, Delivery::Waiting(_)) {
            return Err(unavailable());
        }
        let (notices, events) = mpsc::channel(256);
        state.delivery = Delivery::Active {
            tx: notices,
            v2: protocol == ProtocolVersion::V2,
        };
        Ok(events)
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
                    track(&mut attached, &call);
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
                        let notice = Native::Notice { method, params };
                        if !state.read().unwrap().delivery.send(notice) { break 'connection; }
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

fn track(attached: &mut HashSet<String>, call: &Call) {
    let Some(id) = call.params.get("sessionId").and_then(Value::as_str) else {
        return;
    };
    match call.method {
        "session.attach" => {
            attached.insert(id.to_owned());
        }
        "session.detach" => {
            attached.remove(id);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v1_drops_tool_live_notices_before_enqueueing_while_v2_delivers_them() {
        let notice = || Native::Notice {
            method: "session.notice".into(),
            params: json!({
                "sessionId": "session",
                "source": dim_agent_types::TOOL_LIVE_NOTICE_SOURCE,
                "kind": dim_agent_types::TOOL_LIVE_NOTICE_KIND,
                "data": {"branchId": "main", "revision": 1, "waiting": [], "batch": null},
            }),
        };
        let (tx, mut rx) = mpsc::channel(1);
        let v1 = Delivery::Active { tx, v2: false };
        for _ in 0..4 {
            assert!(v1.send(notice()));
        }
        assert!(rx.try_recv().is_err());

        let (tx, mut rx) = mpsc::channel(1);
        let v2 = Delivery::Active { tx, v2: true };
        assert!(v2.send(notice()));
        assert!(!v2.send(notice()));
        assert!(matches!(
            rx.try_recv(),
            Ok(Native::Notice { method, params }) if is_tool_live_notice(&method, &params)
        ));
    }
}
