use super::document::HooksDocument;
use crate::host::{HostError, HostFuture};
use std::{
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HookSourceId {
    User,
    Project,
    Plugin(String),
}
impl fmt::Display for HookSourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::User => f.write_str("user"),
            Self::Project => f.write_str("project"),
            Self::Plugin(plugin) => write!(f, "plugin:{plugin}"),
        }
    }
}
impl serde::Serialize for HookSourceId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum HookSourceState {
    Ok,
    Missing,
    Invalid(String),
}

#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HookSourceSnapshot {
    pub id: HookSourceId,
    #[serde(with = "option_path")]
    pub path: Option<PathBuf>,
    pub enabled: bool,
    pub state: HookSourceState,
    pub document: Option<HooksDocument>,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HookSourcesSnapshot {
    pub sources: Vec<HookSourceSnapshot>,
}

mod option_path {
    use std::path::PathBuf;

    pub fn serialize<S: serde::Serializer>(
        path: &Option<PathBuf>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match path {
            Some(path) => crate::os_string::serialize(path, serializer),
            None => serializer.serialize_none(),
        }
    }
}

pub trait ReadHookSources: Send + Sync + 'static {
    fn sources(&self, cwd: &Path, cancel: CancellationToken)
    -> HostFuture<'_, HookSourcesSnapshot>;
    fn home(&self) -> Option<PathBuf>;
}

pub struct HookSourcesHost(pub Arc<dyn ReadHookSources>);
impl std::fmt::Debug for HookSourcesHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HookSourcesHost").finish_non_exhaustive()
    }
}

pub struct NoHookSources;
impl ReadHookSources for NoHookSources {
    fn sources(&self, _: &Path, _: CancellationToken) -> HostFuture<'_, HookSourcesSnapshot> {
        Box::pin(async { Ok(HookSourcesSnapshot::default()) })
    }
    fn home(&self) -> Option<PathBuf> {
        None
    }
}

impl HookSourcesHost {
    pub async fn read(
        &self,
        cwd: &Path,
        cancel: &CancellationToken,
    ) -> Result<HookSourcesSnapshot, HostError> {
        self.0.sources(cwd, cancel.clone()).await
    }
}
