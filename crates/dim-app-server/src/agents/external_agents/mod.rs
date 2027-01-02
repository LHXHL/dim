use std::sync::Arc;

use rutis_bridge::session::{
    Error as BridgeError, HostDispatch, Value as SessionValue, arg, code, decode_value, settle,
};
use serde::{Serialize, de::DeserializeOwned};

pub(crate) mod rpc;
mod runner;
mod sink;
mod supervisor;

pub use sink::ExternalTurnSink;
pub(crate) use sink::{ExternalTurnRegistry, ExternalTurnSinkPlugin};
pub(crate) use supervisor::ExternalAgentsSupervisorPlugin;

pub(crate) const EXTERNAL_PROXY_BRANCH_PART: &str = "ExternalProxyBranchRunner";
pub(crate) const EXTERNAL_DRIVER_BINDING_KEY: &str = "dim/external-driver-binding";
pub(crate) const CURSOR_EXTENSION_DOMAIN: &str = "external_agent";
pub(crate) const CURSOR_EXTENSION_NAME: &str = "cursor";
pub(crate) const EXTERNAL_EXCLUDED_PARTS: &[&str] = &[
    "Loop",
    "ModelProvider",
    "ToolExecutor",
    "CodeModeBranch",
    "CodeModeSession",
    "ConfiguredModel",
    "PrepareModelHost",
];

#[derive(Clone, Debug)]
pub(crate) struct ExternalDriverBinding {
    pub driver_id: String,
    pub generation: u64,
    pub prior_history: bool,
}

pub(crate) fn external_agent_id(driver_id: &str) -> String {
    format!("external:{driver_id}")
}

pub(crate) fn external_driver_id(agent_id: &str) -> Option<&str> {
    agent_id.strip_prefix("external:")
}

pub(crate) fn is_external_agent_id(agent_id: &str) -> bool {
    external_driver_id(agent_id).is_some()
}

pub(crate) async fn call_dispatch<T>(
    service: Arc<dyn HostDispatch>,
    service_name: &str,
    method: &str,
    args: impl Serialize,
) -> Result<T, BridgeError>
where
    T: DeserializeOwned + Serialize,
{
    let args = match arg(&args)? {
        SessionValue::Data(serde_json::Value::Null) => SessionValue::List(Vec::new()),
        args @ (SessionValue::Data(serde_json::Value::Array(_)) | SessionValue::List(_)) => args,
        _ => {
            return Err(BridgeError::value(
                "the arguments of a call are a tuple or a list",
            ));
        }
    };
    let sync = service
        .methods()
        .and_then(|methods| methods.get(method)?.as_str().map(|kind| kind == "sync"))
        .unwrap_or(false);
    let reply = if sync {
        let called = method.to_owned();
        let name = service_name.to_owned();
        match tokio::task::spawn_blocking(move || service.invoke(&called, args)).await {
            Ok(reply) => reply,
            Err(error) => Err(BridgeError::Transport(format!("{name}.{method}: {error}"))),
        }
    } else {
        service.invoke(method, args)
    }?;
    let value = settle(reply).await?;
    decode_value(value).map_err(|error| {
        BridgeError::binding(
            code::BAD_RESULT,
            format!("{service_name}.{method}: the result: {error}"),
            None,
        )
    })
}
