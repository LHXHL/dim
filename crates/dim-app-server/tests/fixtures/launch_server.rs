use dim_agent_capabilities::defaults;
use dim_agent_capabilities::defaults::adapters::MockTools;
use dim_agent_capabilities::host::ToolDriver;
use dim_agent_runtime::{AgentBuilder, AgentConfig};
use dim_app_server::{RunningServer, ServerConfig, serve};
use std::sync::Arc;
use std::time::Duration;

pub(crate) fn socket_dir_in(directory: &std::path::Path) -> std::path::PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    directory.to_path_buf()
}

pub(crate) async fn try_launch_server_with(
    socket_dir: std::path::PathBuf,
    mut config: ServerConfig,
    configure: impl FnOnce(&mut AgentBuilder),
) -> dim_app_server::Result<RunningServer> {
    if config.startup_timeout == ServerConfig::default().startup_timeout {
        config.startup_timeout = Duration::from_secs(30);
    }
    config.unix_path = Some(socket_dir.join("server.sock"));
    let mut builder = AgentBuilder::new(AgentConfig::default());
    builder.timeline_store(dim_agent_runtime::TimelineStoreBinding::new(Arc::new(
        dim_agent_runtime::MemoryTimelineStore::default(),
    )));
    defaults::install(&mut builder);
    defaults::mock_model_hosts(&mut builder);
    dim_agent_capabilities::defaults::tool_host(
        &mut builder,
        Arc::new(MockTools) as Arc<dyn ToolDriver>,
    );
    if config.product_home.is_some() {
        dim_modality::install(&mut builder);
    }
    dim_app_server::collaboration::install(&mut builder);
    configure(&mut builder);
    serve(builder, config).await
}
