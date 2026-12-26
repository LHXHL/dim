use crate::{
    connection::{ConnectionHub, Entry},
    protocol::{
        Notification, UiAttach, UiAttached, UiInstance, UiOpen, UiOpened, UiReplace,
        UiShutdownNotice, UiStatusResult,
    },
    ui::leaf::{LeafSpec, UiLeaves, leaf_failed},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use dim_agent_capabilities::methods::RpcError;
use rutis::host::FiberView;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio_util::task::TaskTracker;

const LEAF_KIND: &str = "tui";
const ATTACH_TIMEOUT: Duration = Duration::from_secs(20);

struct Instance {
    session_id: String,
    kind: String,
    since: Instant,
    generation: u64,
    connection: Option<String>,
    leaf: Option<Leaf>,
    replace_claim: Option<String>,
}

enum LeafPhase {
    Starting { replaces: Option<String> },
    Replacing { replaces: String },
    Online,
}

impl LeafPhase {
    fn is_starting(&self) -> bool {
        matches!(self, Self::Starting { .. })
    }

    fn replaces(&self) -> Option<&str> {
        match self {
            Self::Starting { replaces } => replaces.as_deref(),
            Self::Replacing { replaces } => Some(replaces.as_str()),
            Self::Online => None,
        }
    }
}

struct Leaf {
    token: [u8; 32],
    phase: LeafPhase,
    view: Option<FiberView>,
}

impl Instance {
    fn state(&self) -> &'static str {
        match &self.leaf {
            None => "online",
            Some(leaf) => match &leaf.phase {
                LeafPhase::Starting { .. } => "starting",
                LeafPhase::Replacing { .. } => "replacing",
                LeafPhase::Online => "online",
            },
        }
    }
}

pub(crate) struct UiHost {
    hub: Mutex<Weak<ConnectionHub>>,
    leaves: UiLeaves,
    instances: Mutex<HashMap<String, Instance>>,
    generations: AtomicU64,
    closing: TaskTracker,
    this: Weak<UiHost>,
}

impl UiHost {
    pub fn new(leaves: UiLeaves) -> Arc<Self> {
        Arc::new_cyclic(|this| Self {
            hub: Mutex::new(Weak::new()),
            leaves,
            instances: Mutex::new(HashMap::new()),
            generations: AtomicU64::new(0),
            closing: TaskTracker::new(),
            this: this.clone(),
        })
    }

    pub(crate) fn connect(&self, hub: &Arc<ConnectionHub>) {
        *self.hub.lock().expect("ui connection hub") = Arc::downgrade(hub);
    }

    fn hub(&self) -> Result<Arc<ConnectionHub>, RpcError> {
        self.hub
            .lock()
            .expect("ui connection hub")
            .upgrade()
            .ok_or_else(ui_unknown)
    }

    fn has_connection(&self, connection_id: &str) -> bool {
        self.instances
            .lock()
            .expect("ui registry")
            .values()
            .any(|instance| instance.connection.as_deref() == Some(connection_id))
    }

    fn next_generation(&self) -> u64 {
        self.generations.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub async fn open(&self, connection_id: &str, params: UiOpen) -> Result<UiOpened, RpcError> {
        let UiOpen {
            session_id,
            kind,
            peer,
            address,
            replace,
            expected_generation,
        } = params;
        if !self.hub()?.attached(connection_id, &session_id) {
            return Err(not_attached());
        }
        if kind != LEAF_KIND {
            return Err(RpcError::invalid("A UI leaf is a tui"));
        }
        let valid = peer.strip_prefix("ui-").is_some_and(|rest| {
            !rest.is_empty()
                && rest
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        });
        if !valid {
            return Err(RpcError::invalid(
                "peer must be ui- followed by lowercase letters, digits and -",
            ));
        }
        if address.is_empty() {
            return Err(RpcError::invalid("address is required"));
        }
        if expected_generation.is_some() && replace.is_none() {
            return Err(RpcError::invalid("expectedGeneration needs replace"));
        }
        let token = new_token();
        let generation = self.reserve(
            &peer,
            &session_id,
            digest(&token),
            replace.as_deref(),
            expected_generation,
        )?;
        let ended = {
            let (host, ui_id) = (self.this.clone(), peer.clone());
            Box::new(move || {
                if let Some(host) = host.upgrade() {
                    host.remove(&ui_id);
                }
            })
        };
        let spec = LeafSpec {
            ui_id: peer.clone(),
            address,
        };
        let view = match self.leaves.start(spec, ended).await {
            Ok(view) => view,
            Err(error) => {
                self.forget(&peer);
                return Err(error);
            }
        };
        let unclaimed = {
            let mut instances = self.instances.lock().expect("ui registry");
            match instances.get_mut(&peer).and_then(|i| i.leaf.as_mut()) {
                Some(leaf) => {
                    leaf.view = Some(view);
                    None
                }
                None => Some(view),
            }
        };
        if let Some(view) = unclaimed {
            let _ = view.dispose().await;
            return Err(leaf_failed("the leaf ended during its start"));
        }
        let (host, ui_id) = (self.this.clone(), peer.clone());
        tokio::spawn(async move {
            tokio::time::sleep(ATTACH_TIMEOUT).await;
            if let Some(host) = host.upgrade() {
                host.expire(&ui_id);
            }
        });
        Ok(UiOpened {
            ui_id: peer,
            generation,
            token,
        })
    }

    fn reserve(
        &self,
        ui_id: &str,
        session_id: &str,
        token: [u8; 32],
        replace: Option<&str>,
        expected_generation: Option<u64>,
    ) -> Result<u64, RpcError> {
        let mut instances = self.instances.lock().expect("ui registry");
        if instances.contains_key(ui_id) {
            return Err(RpcError::invalid("This UI leaf id is already registered"));
        }
        if let Some(old) = replace {
            let old = instances.get_mut(old).ok_or_else(ui_unknown)?;
            claim(old, ui_id, session_id, expected_generation)?;
        }
        let generation = self.next_generation();
        instances.insert(
            ui_id.to_owned(),
            Instance {
                session_id: session_id.to_owned(),
                kind: LEAF_KIND.to_owned(),
                since: Instant::now(),
                generation,
                connection: None,
                leaf: Some(Leaf {
                    token,
                    phase: LeafPhase::Starting {
                        replaces: replace.map(str::to_owned),
                    },
                    view: None,
                }),
                replace_claim: None,
            },
        );
        Ok(generation)
    }

    fn forget(&self, ui_id: &str) -> Option<(Instance, bool)> {
        let mut instances = self.instances.lock().expect("ui registry");
        let instance = instances.remove(ui_id)?;
        if let Some(old) = instance
            .leaf
            .as_ref()
            .and_then(|leaf| leaf.phase.replaces())
            .and_then(|old| instances.get_mut(old))
            && old.replace_claim.as_deref() == Some(ui_id)
        {
            old.replace_claim = None;
        }
        let still_registered = instance.connection.as_deref().is_some_and(|connection| {
            instances
                .values()
                .any(|other| other.connection.as_deref() == Some(connection))
        });
        Some((instance, still_registered))
    }

    fn remove(&self, ui_id: &str) {
        let Some((instance, still_registered)) = self.forget(ui_id) else {
            return;
        };
        if let Some(connection) = instance.connection.as_deref()
            && !still_registered
            && let Ok(hub) = self.hub()
        {
            hub.set_leaf_connection(connection, false);
        }
        if let Some(view) = instance.leaf.and_then(|leaf| leaf.view) {
            self.closing.spawn(async move {
                let _ = view.dispose().await;
            });
        }
    }

    fn expire(&self, ui_id: &str) {
        let starting = self
            .instances
            .lock()
            .expect("ui registry")
            .get(ui_id)
            .and_then(|instance| instance.leaf.as_ref())
            .is_some_and(|leaf| leaf.phase.is_starting());
        if starting {
            tracing::warn!(ui_id, "the UI leaf did not attach in time");
            self.remove(ui_id);
        }
    }

    pub async fn attach(
        &self,
        connection_id: &str,
        params: &UiAttach,
    ) -> Result<UiAttached, RpcError> {
        let UiAttach {
            session_id,
            kind,
            ui_id,
            token,
        } = params;
        let hub = self.hub()?;
        if !hub.attached(connection_id, session_id) {
            return Err(not_attached());
        }
        validate_kind(kind)?;
        let (attached, replaced) = self.register(connection_id, session_id, kind, ui_id, token)?;
        hub.set_leaf_connection(connection_id, true);
        if let Some(old) = replaced {
            let _ = self.close(&old, Some("replaced".to_owned())).await;
            if let Some(leaf) = self
                .instances
                .lock()
                .expect("ui registry")
                .get_mut(&attached.ui_id)
                .and_then(|i| i.leaf.as_mut())
            {
                leaf.phase = LeafPhase::Online;
            }
        }
        hub.notify_clients(session_id);
        Ok(attached)
    }

    fn register(
        &self,
        connection_id: &str,
        session_id: &String,
        kind: &String,
        ui_id: &Option<String>,
        token: &Option<String>,
    ) -> Result<(UiAttached, Option<String>), RpcError> {
        let mut instances = self.instances.lock().expect("ui registry");
        match (ui_id, token) {
            (Some(ui_id), Some(token)) => {
                let instance = instances.get_mut(ui_id).ok_or_else(ui_unknown)?;
                if &instance.kind != kind {
                    return Err(RpcError::invalid("This UI leaf is of another kind"));
                }
                let leaf = instance.leaf.as_mut().ok_or_else(ui_unknown)?;
                if digest(token) != leaf.token {
                    return Err(RpcError::app(
                        -32000,
                        "ui_token",
                        "The UI leaf token is not valid",
                    ));
                }
                if instance
                    .connection
                    .as_deref()
                    .is_some_and(|owner| owner != connection_id)
                {
                    return Err(RpcError::app(
                        -32000,
                        "ui_in_use",
                        "Another connection already is this UI leaf",
                    ));
                }
                let replaced = match &leaf.phase {
                    LeafPhase::Starting { replaces } => {
                        let replaced = replaces.clone();
                        leaf.phase = match replaces.clone() {
                            Some(replaces) => LeafPhase::Replacing { replaces },
                            None => LeafPhase::Online,
                        };
                        replaced
                    }
                    LeafPhase::Replacing { .. } | LeafPhase::Online => None,
                };
                instance.session_id = session_id.clone();
                instance.connection = Some(connection_id.to_owned());
                Ok((
                    UiAttached {
                        ui_id: ui_id.clone(),
                        generation: instance.generation,
                    },
                    replaced,
                ))
            }
            (None, None) => {
                if let Some((id, instance)) = instances.iter_mut().find(|(_, i)| {
                    i.leaf.is_none()
                        && i.connection.as_deref() == Some(connection_id)
                        && &i.session_id == session_id
                }) {
                    instance.kind = kind.clone();
                    return Ok((
                        UiAttached {
                            ui_id: id.clone(),
                            generation: instance.generation,
                        },
                        None,
                    ));
                }
                let ui_id = uuid::Uuid::new_v4().to_string();
                let generation = self.next_generation();
                instances.insert(
                    ui_id.clone(),
                    Instance {
                        session_id: session_id.clone(),
                        kind: kind.clone(),
                        since: Instant::now(),
                        generation,
                        connection: Some(connection_id.to_owned()),
                        leaf: None,
                        replace_claim: None,
                    },
                );
                Ok((UiAttached { ui_id, generation }, None))
            }
            _ => Err(RpcError::invalid(
                "uiId and token must be supplied together",
            )),
        }
    }

    pub async fn replace(
        &self,
        connection_id: &str,
        params: &UiReplace,
    ) -> Result<UiAttached, RpcError> {
        let hub = self.hub()?;
        if !hub.attached(connection_id, &params.session_id) {
            return Err(not_attached());
        }
        validate_kind(&params.kind)?;
        let ui_id = uuid::Uuid::new_v4().to_string();
        let attached = {
            let mut instances = self.instances.lock().expect("ui registry");
            let old = instances.get_mut(&params.ui_id).ok_or_else(ui_unknown)?;
            claim(old, &ui_id, &params.session_id, params.generation)?;
            let generation = self.next_generation();
            instances.insert(
                ui_id.clone(),
                Instance {
                    session_id: params.session_id.clone(),
                    kind: params.kind.clone(),
                    since: Instant::now(),
                    generation,
                    connection: Some(connection_id.to_owned()),
                    leaf: None,
                    replace_claim: None,
                },
            );
            UiAttached { ui_id, generation }
        };
        hub.set_leaf_connection(connection_id, true);
        let _ = self.close(&params.ui_id, Some("replaced".to_owned())).await;
        hub.notify_clients(&params.session_id);
        Ok(attached)
    }

    pub fn status(&self) -> UiStatusResult {
        let listed = {
            let instances = self.instances.lock().expect("ui registry");
            let mut listed: Vec<UiInstance> = instances
                .iter()
                .map(|(id, instance)| UiInstance {
                    ui_id: id.clone(),
                    session_id: instance.session_id.clone(),
                    kind: instance.kind.clone(),
                    since_ms: instance.since.elapsed().as_millis() as u64,
                    generation: instance.generation,
                    state: instance.state(),
                })
                .collect();
            listed.sort_by(|a, b| b.since_ms.cmp(&a.since_ms).then(a.ui_id.cmp(&b.ui_id)));
            listed
        };
        UiStatusResult {
            instances: listed,
            web_connections: self.hub().map(|hub| hub.counts(Entry::Web)).unwrap_or(0),
        }
    }

    pub fn shutdown(&self, ui_id: &str, reason: Option<String>) -> Result<(), RpcError> {
        let connection = {
            let instances = self.instances.lock().expect("ui registry");
            let instance = instances.get(ui_id).ok_or_else(ui_unknown)?;
            instance.connection.clone().ok_or_else(|| {
                RpcError::app(
                    -32000,
                    "ui_detached",
                    "This UI leaf is between a detach and its reattach",
                )
            })?
        };
        let hub = self.hub()?;
        notify_shutdown(&hub, &connection, ui_id, reason)
    }

    pub async fn close(&self, ui_id: &str, reason: Option<String>) -> Result<(), RpcError> {
        let (instance, _) = self.forget(ui_id).ok_or_else(ui_unknown)?;
        let hub = self.hub().ok();
        if instance.leaf.is_some()
            && let Some(connection) = instance.connection.as_deref()
            && let Some(hub) = hub.as_ref()
        {
            hub.set_disposing(connection, true);
        }
        if let Some(connection) = instance.connection.as_deref()
            && let Some(hub) = hub.as_ref()
        {
            let _ = notify_shutdown(hub, connection, ui_id, reason);
        }
        if let Some(view) = instance.leaf.and_then(|leaf| leaf.view) {
            let _ = view.dispose().await;
        }
        if let Some(hub) = hub.as_ref() {
            if let Some(connection) = instance.connection.as_deref() {
                hub.set_leaf_connection(connection, self.has_connection(connection));
            }
            hub.notify_clients(&instance.session_id);
        }
        Ok(())
    }

    pub async fn close_all(&self) {
        let views: Vec<FiberView> = self
            .instances
            .lock()
            .expect("ui registry")
            .drain()
            .filter_map(|(_, instance)| instance.leaf.and_then(|leaf| leaf.view))
            .collect();
        for view in views {
            self.closing.spawn(async move {
                let _ = view.dispose().await;
            });
        }
        self.closing.close();
        self.closing.wait().await;
    }

    pub fn detach(&self, connection: &str, session_id: &str) {
        let still_registered = {
            let mut instances = self.instances.lock().expect("ui registry");
            instances.retain(|_, instance| {
                if instance.connection.as_deref() != Some(connection)
                    || instance.session_id != session_id
                {
                    return true;
                }
                instance.connection = None;
                instance.leaf.is_some()
            });
            instances
                .values()
                .any(|instance| instance.connection.as_deref() == Some(connection))
        };
        if let Ok(hub) = self.hub() {
            hub.set_leaf_connection(connection, still_registered);
        }
    }

    pub fn release(&self, connection: &str) {
        self.instances
            .lock()
            .expect("ui registry")
            .retain(|_, instance| {
                if instance.connection.as_deref() != Some(connection) {
                    return true;
                }
                instance.connection = None;
                instance.leaf.is_some()
            });
        if let Ok(hub) = self.hub() {
            hub.set_leaf_connection(connection, false);
        }
    }
}

fn claim(
    old: &mut Instance,
    by: &str,
    session_id: &str,
    expected_generation: Option<u64>,
) -> Result<(), RpcError> {
    if old.session_id != session_id {
        return Err(RpcError::invalid(
            "The replaced interface belongs to another Session",
        ));
    }
    if old.replace_claim.is_some()
        || expected_generation.is_some_and(|generation| generation != old.generation)
    {
        return Err(RpcError::app(
            -32000,
            "ui_generation",
            "The UI generation is not current",
        ));
    }
    old.replace_claim = Some(by.to_owned());
    Ok(())
}

fn notify_shutdown(
    hub: &ConnectionHub,
    connection: &str,
    ui_id: &str,
    reason: Option<String>,
) -> Result<(), RpcError> {
    let notice = Notification::UiShutdown(UiShutdownNotice {
        ui_id: ui_id.to_owned(),
        reason: reason.unwrap_or_else(|| "closed by the App Server".to_owned()),
    });
    if hub.write(connection, notice) {
        Ok(())
    } else {
        Err(ui_unknown())
    }
}

fn validate_kind(kind: &str) -> Result<(), RpcError> {
    if kind.trim().is_empty() || kind.chars().any(char::is_control) {
        return Err(RpcError::invalid("kind must be a printable name"));
    }
    Ok(())
}

fn new_token() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("operating system randomness");
    URL_SAFE_NO_PAD.encode(bytes)
}

fn digest(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

fn not_attached() -> RpcError {
    RpcError::app(
        -32000,
        "session_not_attached",
        "Attach to the Session before registering an interface on it",
    )
}

fn ui_unknown() -> RpcError {
    RpcError::app(-32000, "ui_unknown", "No such interface is registered")
}
