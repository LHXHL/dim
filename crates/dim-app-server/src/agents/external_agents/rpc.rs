use std::sync::Arc;

use dim_agent_capabilities::agent_loop::external_agent::{
    ConfigListReply, ConfigListRequest, ConfigPatchReply, ConfigPatchRequest, DescribeReply,
    ExternalAgentError, ProbeReply, ProbeRequest, external_agent_service_name, normalize_utf8_path,
};
use dim_agent_capabilities::methods::RpcError;
use rutis_bridge::session::HostDispatch;
use tokio_util::sync::CancellationToken;

use crate::agents::AgentHost;
use crate::protocol::{AgentDriverConfigList, AgentDriverConfigPatch};

use super::call_dispatch;
use super::sink::ExternalTurnRegistry;

pub(crate) fn map_external_error_to_rpc(error: ExternalAgentError) -> RpcError {
    RpcError::app(-32000, error.code(), error.message())
}

fn map_bridge_error(error: rutis_bridge::session::Error) -> RpcError {
    map_external_error_to_rpc(ExternalAgentError::from_bridge(&error))
}

fn require_driver<'a>(
    registry: &ExternalTurnRegistry,
    host: &'a AgentHost,
) -> Result<(&'a DescribeReply, String, Arc<dyn HostDispatch>), RpcError> {
    let Some(external) = host.external() else {
        return Err(RpcError::app(
            -32000,
            "agent_not_external",
            "Agent is not backed by an external driver",
        ));
    };
    let driver = &external.driver;
    let generation = external.generation;
    let service_name =
        external_agent_service_name(&driver.driver_id).map_err(map_external_error_to_rpc)?;
    let dispatch = registry
        .dispatch_for_generation(generation)
        .ok_or_else(|| {
            map_external_error_to_rpc(ExternalAgentError::Unavailable {
                message: format!(
                    "External agent driver `{}` is unavailable",
                    driver.driver_id
                ),
            })
        })?;
    Ok((driver, service_name, dispatch))
}

pub(crate) async fn driver_probe(
    registry: &ExternalTurnRegistry,
    host: &AgentHost,
    cancel: &CancellationToken,
) -> Result<ProbeReply, RpcError> {
    let (_, service_name, dispatch) = require_driver(registry, host)?;
    let reply = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(RpcError::reloading()),
        result = call_dispatch::<ProbeReply>(dispatch, &service_name, "probe", (ProbeRequest {},)) => {
            result.map_err(map_bridge_error)?
        }
    };
    Ok(reply)
}

pub(crate) async fn driver_config_list(
    registry: &ExternalTurnRegistry,
    host: &AgentHost,
    params: AgentDriverConfigList,
    cancel: &CancellationToken,
) -> Result<ConfigListReply, RpcError> {
    let (driver, service_name, dispatch) = require_driver(registry, host)?;
    if params.domain.trim().is_empty() {
        return Err(RpcError::invalid("domain must not be empty"));
    }
    if !driver.config_domains.contains(&params.domain) {
        return Err(map_external_error_to_rpc(ExternalAgentError::Unsupported {
            message: format!(
                "driver `{}` does not support config domain `{}`",
                driver.driver_id, params.domain
            ),
        }));
    }
    let cwd = params
        .cwd
        .as_deref()
        .map(normalize_utf8_path)
        .transpose()
        .map_err(map_external_error_to_rpc)?;
    let request = ConfigListRequest {
        domain: params.domain,
        cwd,
    };
    let reply = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(RpcError::reloading()),
        result = call_dispatch::<ConfigListReply>(
            dispatch,
            &service_name,
            "configList",
            (request,),
        ) => {
            result.map_err(map_bridge_error)?
        }
    };
    Ok(reply)
}

pub(crate) async fn driver_config_patch(
    registry: &ExternalTurnRegistry,
    host: &AgentHost,
    params: AgentDriverConfigPatch,
    cancel: &CancellationToken,
) -> Result<ConfigPatchReply, RpcError> {
    let (driver, service_name, dispatch) = require_driver(registry, host)?;
    if params.domain.trim().is_empty() {
        return Err(RpcError::invalid("domain must not be empty"));
    }
    if params.entry_id.trim().is_empty() {
        return Err(RpcError::invalid("entryId must not be empty"));
    }
    if !driver.config_domains.contains(&params.domain) {
        return Err(map_external_error_to_rpc(ExternalAgentError::Unsupported {
            message: format!(
                "driver `{}` does not support config domain `{}`",
                driver.driver_id, params.domain
            ),
        }));
    }
    let request = ConfigPatchRequest {
        domain: params.domain,
        scope: params.scope,
        entry_id: params.entry_id,
        patch: params.patch,
        expected_revision: params.expected_revision,
    };
    let reply = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(RpcError::reloading()),
        result = call_dispatch::<ConfigPatchReply>(
            dispatch,
            &service_name,
            "configPatch",
            (request,),
        ) => {
            result.map_err(map_bridge_error)?
        }
    };
    Ok(reply)
}
