use crate::rpc::{self, Rpc};
use agent_client_protocol::{Error, v1::schema as acp, v2::schema as v2};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

pub(crate) type Servers = BTreeMap<String, Value>;
pub(crate) fn servers(input: Vec<acp::McpServer>, check: bool) -> Result<Servers, Error> {
    let mut result = BTreeMap::new();
    for server in input {
        let (name, configuration) = match server {
            acp::McpServer::Stdio(s) => {
                let env = s.env.into_iter().map(|v| (v.name, v.value));
                (s.name, process(s.command, s.args, env, check)?)
            }
            acp::McpServer::Http(s) => {
                let headers = s.headers.into_iter().map(|v| (v.name, v.value));
                (s.name, remote("http", s.url, headers, check)?)
            }
            acp::McpServer::Sse(s) => {
                let headers = s.headers.into_iter().map(|v| (v.name, v.value));
                (s.name, remote("sse", s.url, headers, check)?)
            }
            _ => return Err(Error::invalid_params()),
        };
        if name.trim().is_empty() || result.insert(name, configuration).is_some() {
            return Err(Error::invalid_params());
        }
    }
    Ok(result)
}
pub(crate) fn v2_servers(
    input: Vec<v2::McpServer>,
    check: bool,
    stdio: bool,
) -> Result<Servers, Error> {
    let mut result = BTreeMap::new();
    for server in input {
        let (name, configuration) = match server {
            v2::McpServer::Stdio(s) if stdio && s.command.0.is_absolute() => {
                let env = s.env.into_iter().map(|v| (v.name, v.value));
                (s.name, process(s.command.0, s.args, env, check)?)
            }
            v2::McpServer::Http(s) => {
                let headers = s.headers.into_iter().map(|v| (v.name, v.value));
                (s.name, remote("http", s.url, headers, check)?)
            }
            _ => return Err(Error::invalid_params()),
        };
        if name.trim().is_empty() || result.insert(name, configuration).is_some() {
            return Err(Error::invalid_params());
        }
    }
    Ok(result)
}
fn process(
    command: std::path::PathBuf,
    args: Vec<String>,
    env: impl Iterator<Item = (String, String)>,
    check: bool,
) -> Result<Value, Error> {
    let env = pairs(env)?;
    if check
        && (command.to_string_lossy().trim().is_empty()
            || command.as_os_str().as_encoded_bytes().contains(&0)
            || args.iter().any(|a| !a.contains("${") && a.contains('\0'))
            || env.iter().any(|(k, v)| {
                k.is_empty() || k.contains(['=', '\0']) || !v.contains("${") && v.contains('\0')
            }))
    {
        return Err(Error::invalid_params());
    }
    Ok(json!({"command":command,"args":args,"env":env}))
}
fn remote(
    kind: &str,
    url: String,
    headers: impl Iterator<Item = (String, String)>,
    check: bool,
) -> Result<Value, Error> {
    let headers = pairs(headers.map(|(k, v)| (k.to_ascii_lowercase(), v)))?;
    if check && !url.contains("${") {
        let uri = url::Url::parse(&url).map_err(|_| Error::invalid_params())?;
        if !matches!(uri.scheme(), "http" | "https")
            || !uri.username().is_empty()
            || uri.password().is_some()
            || uri.fragment().is_some()
        {
            return Err(Error::invalid_params());
        }
    }
    if check
        && headers.iter().any(|(name, value)| {
            matches!(
                name.as_str(),
                "accept" | "mcp-session-id" | "mcp-protocol-version" | "last-event-id"
            ) || name.parse::<http::HeaderName>().is_err()
                || !value.contains("${") && value.parse::<http::HeaderValue>().is_err()
        })
    {
        return Err(Error::invalid_params());
    }
    Ok(json!({"type":kind,"url":url,"headers":headers}))
}
fn pairs(
    values: impl Iterator<Item = (String, String)>,
) -> Result<BTreeMap<String, String>, Error> {
    let mut result = BTreeMap::new();
    for (name, value) in values {
        if result.insert(name, value).is_some() {
            return Err(Error::invalid_params());
        }
    }
    Ok(result)
}
struct Binding {
    id: String,
    servers: Servers,
    generation: tokio::sync::Mutex<Option<u64>>,
}
#[derive(Clone)]
pub(crate) struct Bindings {
    rpc: Rpc,
    entries: Arc<Mutex<HashMap<String, Arc<Binding>>>>,
    stop: CancellationToken,
}
impl Bindings {
    pub(crate) fn start(rpc: Rpc, tasks: &TaskTracker, stop: CancellationToken) -> Self {
        let owner = Self {
            rpc,
            entries: Arc::default(),
            stop,
        };
        let worker = owner.clone();
        tasks.spawn(async move {
            loop {
                tokio::select! {
                    () = worker.stop.cancelled() => break,
                    () = tokio::time::sleep(Duration::from_secs(10)) => {}
                }
                let entries: Vec<_> = worker
                    .entries
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|(id, binding)| (id.clone(), binding.clone()))
                    .collect();
                for (id, binding) in entries {
                    let renew = async {
                        let mut generation = binding.generation.lock().await;
                        if generation.is_some() && worker.rpc.ready() {
                            let result = tokio::time::timeout(
                                Duration::from_secs(5),
                                worker.rpc.call(
                                    "session.mcp_temporary.renew",
                                    json!({"sessionId":id,"bindingId":binding.id}),
                                ),
                            )
                            .await;
                            if !matches!(result, Ok(Ok(_))) {
                                *generation = None;
                            }
                        }
                    };
                    tokio::select! { ()=worker.stop.cancelled()=>return, ()=renew=>{} }
                }
            }
        });
        owner
    }
    pub(crate) fn supported(&self) -> bool {
        self.rpc.supports("mcp.temporary.capabilities")
    }
    pub(crate) fn can_coalesce(&self, id: &str, servers: &Servers) -> bool {
        servers.is_empty()
            || !self.supported()
            || self
                .entries
                .lock()
                .unwrap()
                .get(id)
                .is_some_and(|entry| &entry.servers == servers)
    }
    pub(crate) fn plan(&self, id: &str, servers: Servers) -> Result<bool, Error> {
        if servers.is_empty() || !self.supported() {
            return Ok(false);
        }
        let mut entries = self.entries.lock().unwrap();
        if let Some(binding) = entries.get(id) {
            if binding.servers != servers {
                return Err(Error::new(
                    -32602,
                    "This Session already has a different client MCP binding",
                ));
            }
        } else {
            entries.insert(
                id.into(),
                Arc::new(Binding {
                    id: uuid::Uuid::new_v4().to_string(),
                    servers,
                    generation: tokio::sync::Mutex::new(None),
                }),
            );
            return Ok(true);
        }
        Ok(false)
    }
    pub(crate) async fn ensure(&self, id: &str) -> Result<(), Error> {
        let binding = self.entries.lock().unwrap().get(id).cloned();
        let Some(binding) = binding else {
            return Ok(());
        };
        let operation = async {
            let mut generation = binding.generation.lock().await;
            let current = self.rpc.generation();
            if *generation == Some(current) {
                match self
                    .rpc
                    .call(
                        "session.mcp_temporary.renew",
                        json!({"sessionId":id,"bindingId":binding.id}),
                    )
                    .await
                {
                    Ok(_) => return Ok(()),
                    Err(error)
                        if error
                            .data
                            .as_ref()
                            .is_some_and(|v| v["nativeAppError"] == "mcp_binding_missing") => {}
                    Err(error) => return Err(error),
                }
            }
            *generation = None;
            self.rpc
                .call(
                    "session.mcp_temporary.attach",
                    json!({"sessionId":id,"bindingId":binding.id,"servers":binding.servers}),
                )
                .await?;
            *generation = Some(current);
            Ok(())
        };
        tokio::select! {
            () = self.stop.cancelled() => Err(rpc::unavailable()),
            result = operation => result,
        }
    }
    pub(crate) fn stage(&self, id: &str, servers: Servers) -> Result<Self, Error> {
        let staged = Self {
            entries: Default::default(),
            ..self.clone()
        };
        staged.plan(id, servers)?;
        Ok(staged)
    }
    pub(crate) fn replace(
        &self,
        id: &str,
        staged: Self,
    ) -> impl Future<Output = ()> + Send + 'static {
        let retired = self.release(id);
        if let Some(binding) = staged.entries.lock().unwrap().remove(id) {
            self.entries.lock().unwrap().insert(id.into(), binding);
        }
        retired
    }
    pub(crate) fn forget(&self, id: &str) {
        self.entries.lock().unwrap().remove(id);
    }
    pub(crate) fn release(
        &self,
        id: &str,
    ) -> impl std::future::Future<Output = ()> + Send + 'static {
        let binding = self.entries.lock().unwrap().remove(id);
        let rpc = self.rpc.clone();
        let id = id.to_owned();
        async move {
            if let Some(binding) = binding {
                let _ = rpc
                    .call(
                        "session.mcp_temporary.detach",
                        json!({"sessionId":id,"bindingId":binding.id}),
                    )
                    .await;
            }
        }
    }
    pub(crate) async fn close(&self) {
        let entries = std::mem::take(&mut *self.entries.lock().unwrap());
        for (id, binding) in entries {
            let _ = self
                .rpc
                .call(
                    "session.mcp_temporary.detach",
                    json!({"sessionId":id,"bindingId":binding.id}),
                )
                .await;
        }
    }
}
