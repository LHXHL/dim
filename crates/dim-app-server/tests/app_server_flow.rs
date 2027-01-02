#[path = "fixtures/approval_sources.rs"]
mod approval_sources;
#[path = "fixtures/mcp_host.rs"]
mod mcp_host;

#[cfg(unix)]
mod attachments_flow;
mod auto_review_flow;
#[cfg(unix)]
mod blob_store_flow;
mod bridge_filter_mux_flow;
mod compaction_settings_flow;
mod e2b_environment_flow;
mod hooks_settings_flow;
mod legacy_port_faces;
mod managed_oauth_flow;
mod managed_provider_flow;
mod mcp_flow;
mod mcp_http_flow;
#[cfg(unix)]
mod mcp_oauth_flow;
mod mcp_session_flow;
#[cfg(unix)]
mod mcp_stdio_policy_target_flow;
mod mcp_text_offload_flow;
mod model_catalog_flow;
#[cfg(windows)]
mod named_pipe_flow;
#[cfg(any(unix, windows))]
mod plugin_files_flow;
mod plugin_records_flow;
mod portable_session_flow;
mod postgres_timeline_flow;
mod prompt_settings_flow;
#[path = "provider_flow.rs"]
mod provider_flow;
#[cfg(unix)]
mod read_image_flow;
mod remote_environment_flow;
#[cfg(unix)]
mod rutis_links_flow;
#[cfg(unix)]
mod session_environments_flow;
mod session_files_flow;
#[cfg(unix)]
mod session_language_flow;
#[cfg(unix)]
mod session_tool_mode_flow;
mod settings_flow;
#[path = "storage_flow.rs"]
mod storage_flow;
mod storage_session_flow;
#[cfg(unix)]
mod transport_limits;
#[cfg(windows)]
mod windows_output_isolation_flow;
#[cfg(windows)]
mod windows_write_grant_revocation_flow;
#[cfg(not(unix))]
mod worktree_removal_flow;
