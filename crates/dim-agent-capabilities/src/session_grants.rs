use crate::{
    host::{HostError, HostFuture},
    host_platform::SandboxGrant,
};
use dim_agent_types::grant::{GrantKind, GrantMode, GrantScope, SessionGrant};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundGrantTarget {
    pub workspace_root: PathBuf,
    pub path: PathBuf,
    pub kind: GrantKind,
    pub mode: GrantMode,
}

pub trait ReadSessionGrants: Send + Sync + 'static {
    fn grants(&self, cancel: CancellationToken) -> HostFuture<'_, Vec<SessionGrant>>;
    fn revision(&self) -> u64 {
        0
    }
    fn persist_grant(&self, _scope: GrantScope, _target: BoundGrantTarget) -> HostFuture<'_, ()> {
        Box::pin(async {
            Err(HostError::failed(
                "Session grants persistence is unavailable",
            ))
        })
    }
}

pub struct SessionGrantsHost(pub Arc<dyn ReadSessionGrants>);

pub fn sandbox_grants(grants: &[SessionGrant]) -> Vec<SandboxGrant> {
    let mut entries: Vec<SandboxGrant> = grants
        .iter()
        .filter_map(|grant| {
            let path = grant.path.to_str()?.to_owned();
            Some(SandboxGrant {
                path,
                kind: grant.kind,
                mode: grant.mode,
            })
        })
        .collect();
    entries.sort();
    entries.dedup();
    entries
}

pub fn resolve_grant_path_with_home(
    cwd: &Path,
    home: Option<&Path>,
    path: &str,
) -> Result<PathBuf, String> {
    let resolved_home = if path.starts_with('~') {
        home.filter(|home| !home.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .or_else(|| {
                std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                    .filter(|home| !home.is_empty())
                    .map(PathBuf::from)
            })
            .ok_or_else(|| format!("Cannot expand {}: no home directory", path))?
    } else {
        PathBuf::new()
    };
    crate::workspace_tools::files::resolve_path(
        cwd,
        &resolved_home,
        None,
        crate::workspace_tools::files::Access::Write,
        path,
    )
    .map_err(String::from)
}

pub struct GrantRemovalTargets {
    pub primary: PathBuf,
    pub legacy_process: Option<PathBuf>,
}

pub fn resolve_grant_removal_targets(
    cwd: &Path,
    home: Option<&Path>,
    path: &str,
) -> Result<GrantRemovalTargets, String> {
    let primary = resolve_grant_path_with_home(cwd, home, path)?;
    let legacy_process = if path.starts_with('~') {
        resolve_grant_path_with_home(cwd, None, path)
            .ok()
            .filter(|legacy| legacy != &primary)
    } else {
        None
    };
    Ok(GrantRemovalTargets {
        primary,
        legacy_process,
    })
}

pub fn select_grant_removal_target<'a, I>(
    targets: GrantRemovalTargets,
    existing_paths: I,
) -> Result<PathBuf, String>
where
    I: Iterator<Item = &'a Path>,
{
    let Some(legacy) = targets.legacy_process else {
        return Ok(targets.primary);
    };
    let mut has_primary = false;
    let mut has_legacy = false;
    for path in existing_paths {
        if path == targets.primary {
            has_primary = true;
        } else if path == legacy {
            has_legacy = true;
        }
        if has_primary && has_legacy {
            return Err(
                "Tilde grant path matches both the configured home and process home; pass an exact absolute path to remove"
                    .into(),
            );
        }
    }
    if !has_primary && has_legacy {
        Ok(legacy)
    } else {
        Ok(targets.primary)
    }
}
