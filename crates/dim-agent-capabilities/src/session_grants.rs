use crate::host::HostFuture;
use dim_agent_types::grant::{GrantMode, SessionGrant};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio_util::sync::CancellationToken;

pub trait ReadSessionGrants: Send + Sync + 'static {
    fn grants(&self, cancel: CancellationToken) -> HostFuture<'_, Vec<SessionGrant>>;
    fn revision(&self) -> u64 {
        0
    }
}

pub struct SessionGrantsHost(pub Arc<dyn ReadSessionGrants>);

pub fn split_sandbox_grants(grants: &[SessionGrant]) -> (Vec<String>, Vec<String>) {
    let mut read_paths = Vec::new();
    let mut write_paths = Vec::new();
    for grant in grants {
        let text = grant.path.to_string_lossy().into_owned();
        match grant.mode {
            GrantMode::Read => {
                if !read_paths.contains(&text) {
                    read_paths.push(text);
                }
            }
            GrantMode::Write => {
                if !write_paths.contains(&text) {
                    write_paths.push(text);
                }
            }
        }
    }
    (read_paths, write_paths)
}

pub fn resolve_grant_path(cwd: &Path, path: &str) -> Result<PathBuf, String> {
    let home = if path.starts_with('~') {
        std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .filter(|home| !home.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| format!("Cannot expand {}: no home directory", path))?
    } else {
        PathBuf::new()
    };
    crate::workspace_tools::files::resolve_path(
        cwd,
        &home,
        None,
        crate::workspace_tools::files::Access::Write,
        path,
    )
    .map_err(String::from)
}
