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

#[derive(Clone, Debug)]
pub(crate) struct ExternalDriverBinding {
    pub driver_id: String,
    pub service_name: String,
}

pub(crate) fn external_agent_id(driver_id: &str) -> String {
    format!("external:{driver_id}")
}

pub(crate) fn is_external_agent_id(agent_id: &str) -> bool {
    agent_id.starts_with("external:")
}
