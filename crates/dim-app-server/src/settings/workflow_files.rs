//! Row-scoped definition files; business parsing and enablement belong to Workflow.
use super::SettingsEngine;
use dim_agent_capabilities::file_storage::{
    Bytes as FileBytes, EntryKind, FileError, PathRequest, Permissions, ReadRequest, RootRef,
    WriteRequest,
};
use rutis::host::{CtxHost, ErrorKind, Key};
use rutis::{Ctx, Error};
use rutis_bridge::session::Bytes;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

const DEFINITION_BYTES: usize = 8 * 1024 * 1024;

/// Package placement from one process row's structural configuration.
pub(crate) struct WorkflowPackages(BTreeMap<String, usize>);
impl WorkflowPackages {
    pub(crate) fn from_config(
        config: &serde_json::Value,
        roots: &[PathBuf],
    ) -> Result<Self, Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Package {
            id: String,
            root: PathBuf,
        }
        let mut packages = BTreeMap::new();
        if let Some(declared) = config.get("packages") {
            let declared: Vec<Package> =
                serde_json::from_value(declared.clone()).map_err(|error| {
                    rutis::Error::from(ErrorKind::PluginFailed(
                        format!("invalid workflow packages: {error}").into(),
                    ))
                })?;
            for package in declared {
                let root = roots
                    .iter()
                    .position(|root| *root == package.root)
                    .ok_or_else(|| {
                        rutis::Error::from(ErrorKind::PluginFailed(
                            "package root must be a canonical authorized host root".into(),
                        ))
                    })?;
                if package.id.is_empty() || packages.insert(package.id, root).is_some() {
                    return Err(rutis::Error::from(ErrorKind::PluginFailed(
                        "package ids must be nonempty and unique per row".into(),
                    )));
                }
            }
        }
        Ok(Self(packages))
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum WorkflowRoot {
    Project { project: PathBuf },
    Package { package: String },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowDirectoryRequest {
    pub root: WorkflowRoot,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowReadRequest {
    pub root: WorkflowRoot,
    pub path: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowReplaceRequest {
    pub root: WorkflowRoot,
    pub path: String,
    pub bytes: Bytes,
}

#[derive(Debug, Serialize)]
pub struct WorkflowFileEntry {
    pub name: String,
    pub kind: EntryKind,
}

#[derive(Debug, Serialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum WorkflowFilesError {
    #[error("{message}")]
    InvalidPath { message: String },
    #[error("{message}")]
    Closed { message: String },
    #[error("{message}")]
    Cancelled { message: String },
    #[error("{message}")]
    Locked { message: String },
    #[error("{message}")]
    Unsupported { message: String },
    #[error("{message}")]
    Unsynced { message: String },
    #[error("{message}")]
    Io { message: String },
    #[error("{message}")]
    NotFound { message: String },
    #[error("{message}")]
    InvalidData { message: String },
}
impl WorkflowFilesError {
    fn invalid(message: &str) -> Self {
        Self::InvalidPath {
            message: message.into(),
        }
    }
}
impl From<FileError> for WorkflowFilesError {
    fn from(error: FileError) -> Self {
        let message = error.to_string();
        match error {
            FileError::Invalid { .. } | FileError::MissingParent { .. } => {
                Self::InvalidPath { message }
            }
            FileError::Closed { .. } => Self::Closed { message },
            FileError::Cancelled { .. } => Self::Cancelled { message },
            FileError::TooLarge { .. } => Self::InvalidData { message },
            FileError::Rejected { reason, .. } if reason == "conflict" => Self::Locked { message },
            FileError::Rejected { .. } => Self::InvalidData { message },
            FileError::Unsynced { .. } => Self::Unsynced { message },
            FileError::Io { .. } => Self::Io { message },
        }
    }
}

/// Generated access to authorized project definitions and the calling row's packages.
pub struct WorkflowFiles(pub(super) Arc<SettingsEngine>);
#[rutis::service]
impl WorkflowFiles {
    fn root(
        &self,
        caller: &Ctx,
        selector: &WorkflowRoot,
        write: bool,
    ) -> Result<(usize, &'static str), WorkflowFilesError> {
        if self.0.stopping.is_cancelled() {
            return Err(WorkflowFilesError::Closed {
                message: "Settings is closed".into(),
            });
        }
        if caller.cancellation_token().is_cancelled() {
            return Err(WorkflowFilesError::Cancelled {
                message: "calling row is unloading".into(),
            });
        }
        match selector {
            WorkflowRoot::Project { project } => self
                .0
                .project_root(project)
                .map(|root| (root, ".dimcode/workflows"))
                .ok_or_else(|| WorkflowFilesError::invalid("unauthorized project")),
            WorkflowRoot::Package { package } if !write => {
                let packages = caller
                    .require_at(&Key::<WorkflowPackages>::of().instance(caller.instance()))
                    .map_err(|_| {
                        WorkflowFilesError::invalid(
                            "package reads require a configured workflow process row",
                        )
                    })?;
                packages
                    .0
                    .get(package)
                    .map(|root| (*root, "workflows"))
                    .ok_or_else(|| {
                        WorkflowFilesError::invalid("package is not declared by this row")
                    })
            }
            WorkflowRoot::Package { .. } => Err(WorkflowFilesError::invalid(
                "package definitions are read-only",
            )),
        }
    }

    /// Reads raw bytes from one .yaml basename; no S10 envelope or text conversion.
    pub async fn read(
        &self,
        caller: &Ctx,
        request: WorkflowReadRequest,
    ) -> std::result::Result<Bytes, WorkflowFilesError> {
        let (root, prefix) = self.root(caller, &request.root, false)?;
        let base = self.0.files.root_path(RootRef { root }).await?.path;
        let path = PathBuf::from(base)
            .join(prefix)
            .join(filename(&request.path)?)
            .to_string_lossy()
            .into_owned();
        let reply = self
            .0
            .files
            .read(ReadRequest {
                path,
                offset: None,
                length: None,
            })
            .await?;
        let Some(data) = reply.data else {
            return Err(WorkflowFilesError::NotFound {
                message: "definition file is missing".into(),
            });
        };
        if reply.size > DEFINITION_BYTES as u64 {
            return Err(WorkflowFilesError::InvalidData {
                message: "definition file exceeds 8 MiB".into(),
            });
        }
        Ok(data
            .decode()
            .map_err(|error| WorkflowFilesError::InvalidData {
                message: error.to_string(),
            })?
            .into())
    }

    /// Lists the fixed definition directory; non-UTF-8 names fail without aliases.
    pub async fn list(
        &self,
        caller: &Ctx,
        request: WorkflowDirectoryRequest,
    ) -> std::result::Result<Vec<WorkflowFileEntry>, WorkflowFilesError> {
        let (root, prefix) = self.root(caller, &request.root, false)?;
        let base = self.0.files.root_path(RootRef { root }).await?.path;
        let path = PathBuf::from(base)
            .join(prefix)
            .to_string_lossy()
            .into_owned();
        self.0
            .files
            .list(PathRequest { path })
            .await?
            .entries
            .into_iter()
            .map(|entry| {
                Ok(WorkflowFileEntry {
                    name: entry
                        .name
                        .to_str()
                        .ok_or_else(|| WorkflowFilesError::InvalidData {
                            message: "definition entry name is not UTF-8".into(),
                        })?
                        .to_owned(),
                    kind: entry.kind,
                })
            })
            .collect()
    }

    /// Atomically replaces a project definition. Package selectors return invalid_path.
    pub async fn replace(
        &self,
        caller: &Ctx,
        request: WorkflowReplaceRequest,
    ) -> std::result::Result<(), WorkflowFilesError> {
        let (root, prefix) = self.root(caller, &request.root, true)?;
        if request.bytes.len() > DEFINITION_BYTES {
            return Err(WorkflowFilesError::InvalidData {
                message: "definition file exceeds 8 MiB".into(),
            });
        }
        let base = self.0.files.root_path(RootRef { root }).await?.path;
        let path = PathBuf::from(base)
            .join(prefix)
            .join(filename(&request.path)?)
            .to_string_lossy()
            .into_owned();
        let bytes: Vec<u8> = request.bytes.into();
        let bytes = std::sync::Arc::new(std::sync::Mutex::new(Some(bytes)));
        self.0
            .files
            .write(
                WriteRequest {
                    path,
                    permissions: Permissions::Preserve,
                },
                move || {
                    let bytes = bytes.clone();
                    Box::pin(async move { Ok(bytes.lock().unwrap().take().map(FileBytes::new)) })
                },
            )
            .await?;
        Ok(())
    }

    /// Ensures only the project's .dimcode and .dimcode/workflows directories.
    pub async fn create_directory(
        &self,
        caller: &Ctx,
        request: WorkflowDirectoryRequest,
    ) -> std::result::Result<(), WorkflowFilesError> {
        let (root, prefix) = self.root(caller, &request.root, true)?;
        let base = self.0.files.root_path(RootRef { root }).await?.path;
        for relative in [".dimcode", prefix] {
            let path = PathBuf::from(&base)
                .join(relative)
                .to_string_lossy()
                .into_owned();
            self.0.files.create_directory(PathRequest { path }).await?;
        }
        Ok(())
    }
}

fn filename(path: &str) -> Result<&str, WorkflowFilesError> {
    if !path.ends_with(".yaml") || path.contains(['/', '\\', '\0']) {
        return Err(WorkflowFilesError::invalid("expected one .yaml basename"));
    }
    Ok(path)
}
