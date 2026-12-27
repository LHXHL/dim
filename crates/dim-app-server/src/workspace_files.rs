use crate::agents::AgentIndex;
use crate::methods::ManagementMethods;
use crate::protocol::{PROTOCOL_VERSION, WorkspaceSummaries, Workspaces};
use crate::settings::{self, Settings};
use dim_agent_capabilities::{
    file_storage::FileStorage,
    host::cancelled_on,
    host_platform::FileToolBoundary,
    methods::{Interruption, MethodCall, MethodDecl, RpcError, params, reply},
    workspace_tools::{
        mentions::{self, MentionIndex},
        repository::repository_workspaces,
    },
};
use dim_agent_types::native_files;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;

mod completion;

const NAMESPACE: &str = "workspace.files";
const DIRECTORIES: &str = "workspace.files.directories";
const SEARCH_METHOD: &str = "workspace.files.search";
pub(crate) const SEARCH_PROJECT: &str = "workspace.files.search_project";

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Search {
    cwd: String,
    query: String,
    limit: Option<usize>,
}

#[derive(serde::Serialize)]
struct SearchReply {
    candidates: Vec<mentions::Candidate>,
}

pub(crate) struct WorkspaceFilesPlugin {
    methods: Key<ManagementMethods>,
    index: Key<MentionIndex>,
    projects: Option<(Key<Settings>, Key<FileStorage>, Key<AgentIndex>)>,
    platform_home: Option<PathBuf>,
    workspace_boundary: Option<Arc<FileToolBoundary>>,
}

impl WorkspaceFilesPlugin {
    pub(crate) fn new(names: &dim_agent_runtime::Names<'_>, projects: bool) -> rutis::Result<Self> {
        Ok(Self {
            methods: names.key()?,
            index: names.key()?,
            projects: if projects {
                Some((names.key()?, names.key()?, names.key()?))
            } else {
                None
            },
            platform_home: None,
            workspace_boundary: None,
        })
    }

    pub(crate) fn with_platform_home(mut self, home: Option<PathBuf>) -> Self {
        self.platform_home = home;
        self
    }

    pub(crate) fn with_workspace_boundary(mut self, boundary: Option<FileToolBoundary>) -> Self {
        self.workspace_boundary = boundary.map(Arc::new);
        self
    }
}

impl DynPlugin for WorkspaceFilesPlugin {
    fn name(&self) -> &str {
        "WorkspaceFiles"
    }
    fn injects(&self) -> Vec<TypeKey> {
        let mut dependencies = vec![self.methods.erase(), self.index.erase()];
        if let Some((settings, files, agents)) = &self.projects {
            dependencies.extend([settings.erase(), files.erase(), agents.erase()]);
        }
        dependencies
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let methods = ctx.require_at(&self.methods)?;
            let index = ctx.require_at(&self.index)?;
            let mut declarations = vec![
                MethodDecl::new(SEARCH_METHOD, false, Interruption::Report),
                MethodDecl::new("workspace.files.complete", false, Interruption::Report),
                MethodDecl::new(native_files::WORKTREES, false, Interruption::Report),
                MethodDecl::new(DIRECTORIES, false, Interruption::Report),
            ];
            let projects = if let Some((settings, files, agents)) = &self.projects {
                declarations.push(MethodDecl::new(SEARCH_PROJECT, false, Interruption::Report));
                Some((
                    ctx.require_at(settings)?,
                    ctx.require_at(files)?,
                    ctx.require_at(agents)?,
                ))
            } else {
                None
            };
            let platform_home = self.platform_home.clone();
            let workspace_boundary = self.workspace_boundary.clone();
            let files = ctx.get::<FileStorage>();
            ManagementMethods::register_handler(
                &methods,
                ctx,
                NAMESPACE,
                declarations,
                Arc::new(move |call, cancel, _| {
                    let MethodCall {
                        method,
                        params: value,
                        ..
                    } = call;
                    let index = index.clone();
                    let projects = projects.clone();
                    let platform_home = platform_home.clone();
                    let boundary = workspace_boundary.clone();
                    let files = files.clone();
                    Box::pin(async move {
                        if method == native_files::WORKTREES {
                            let native_files::Worktrees { cwd } = params(value)?;
                            let cwd = crate::protocol::session_cwd(&cwd).await?;
                            check_boundary(boundary.as_deref(), Path::new(&cwd))?;
                            return reply(repository_workspaces(&cwd).await);
                        }
                        if method == "workspace.files.complete" {
                            let request = params(value)?;
                            let effective_home = match &files {
                                Some(storage) => Some(
                                    dim_agent_capabilities::file_storage::effective_resolution_home(
                                        storage,
                                    )
                                    .await,
                                ),
                                None => platform_home.clone(),
                            };
                            return reply(
                                tokio::task::spawn_blocking(move || {
                                    completion::complete(
                                        &index,
                                        request,
                                        effective_home.as_deref(),
                                        boundary.as_deref(),
                                    )
                                })
                                .await
                                .map_err(|e| {
                                    RpcError::service("session_files_failed", e.to_string())
                                })??,
                            );
                        }
                        if method == DIRECTORIES {
                            let DirectoryRequest { path } = params(value)?;
                            let page = tokio::task::spawn_blocking(move || {
                                directories(path, boundary.as_deref())
                            })
                            .await
                            .map_err(|e| RpcError::service("directory_failed", e.to_string()))??;
                            return reply(page);
                        }
                        let Search { cwd, query, limit } = params(value)?;
                        let limit = mentions::parse_limit(limit);
                        if method == SEARCH_PROJECT {
                            if boundary.is_some() {
                                let resolved = crate::protocol::session_cwd(&cwd).await?;
                                check_boundary(boundary.as_deref(), Path::new(&resolved))?;
                            }
                            let (settings, files, agents) =
                                projects.expect("registered project search");
                            let root = match settings::project_root(&settings, Path::new(&cwd)) {
                                Some(root) => root,
                                None => {
                                    let request = WorkspaceSummaries {
                                        cwds: Some(Workspaces::from(cwd.clone())),
                                        limit: Some(1),
                                        ..Default::default()
                                    };
                                    let page = agents
                                        .session_workspace_summaries(
                                            request,
                                            PROTOCOL_VERSION,
                                            cancel.clone(),
                                        )
                                        .await
                                        .map_err(|_| {
                                            RpcError::service(
                                                "session_files_failed",
                                                "Could not check whether this project is authorized",
                                            )
                                        })?;
                                    if page.workspaces.is_empty() {
                                        return Err(RpcError::service(
                                            "project_not_authorized",
                                            "File search requires an authorized project",
                                        ));
                                    }
                                    settings
                                        .authorize_project(
                                            settings::AuthorizeProject { cwd: cwd.clone() },
                                            cancelled_on(&cancel),
                                        )
                                        .await
                                        .map_err(|_| {
                                            RpcError::service(
                                                "session_files_failed",
                                                "Could not open this project",
                                            )
                                        })?
                                }
                            };
                            let candidates = mentions::search_project(
                                &files,
                                root,
                                Path::new(&cwd),
                                &query,
                                limit,
                                &cancel,
                            )
                            .await
                            .map_err(|_| {
                                RpcError::service(
                                    "session_files_failed",
                                    "Could not search this project",
                                )
                            })?;
                            return reply(SearchReply { candidates });
                        }
                        let root = tokio::task::spawn_blocking(move || canonical_cwd(&cwd))
                            .await
                            .map_err(|error| {
                                RpcError::app(-32000, "session_files_failed", error.to_string())
                            })??;
                        check_boundary(boundary.as_deref(), &root)?;
                        let found =
                            tokio::task::spawn_blocking(move || index.search(&root, &query, limit))
                                .await
                                .map_err(|error| {
                                    RpcError::app(-32000, "session_files_failed", error.to_string())
                                })?;
                        reply(json!({"candidates": mentions::candidates(&found)}))
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}

fn canonical_cwd(cwd: &str) -> Result<PathBuf, RpcError> {
    let path = PathBuf::from(cwd);
    if !path.is_absolute() {
        return Err(RpcError::invalid("cwd must be an absolute path"));
    }
    let root = path
        .canonicalize()
        .map_err(|_| RpcError::invalid("cwd must name an existing directory"))?;
    if !root.is_dir() {
        return Err(RpcError::invalid("cwd must name a directory"));
    }
    Ok(root)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectoryRequest {
    path: Option<String>,
}

#[derive(serde::Serialize)]
struct DirectoryPage {
    path: Option<String>,
    parent: Option<String>,
    directories: Vec<Directory>,
}

#[derive(serde::Serialize)]
struct Directory {
    name: String,
    path: String,
}

fn check_boundary(boundary: Option<&FileToolBoundary>, path: &Path) -> Result<(), RpcError> {
    let Some(boundary) = boundary else {
        return Ok(());
    };
    if boundary.write_space().any(|root| path.starts_with(root)) {
        Ok(())
    } else {
        Err(RpcError::invalid(
            "path is outside the configured workspace roots",
        ))
    }
}

fn directories(
    path: Option<String>,
    boundary: Option<&FileToolBoundary>,
) -> Result<DirectoryPage, RpcError> {
    if let Some(boundary) = boundary
        && path.as_deref().unwrap_or_default().is_empty()
    {
        let mut directories: Vec<Directory> = boundary
            .write_space()
            .filter(|root| root.is_dir())
            .filter_map(|root| {
                let path = root.to_str()?.to_owned();
                let name = root
                    .file_name()
                    .and_then(|name| name.to_str())
                    .map(str::to_owned)
                    .unwrap_or_else(|| path.clone());
                Some(Directory { name, path })
            })
            .collect();
        directories.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.path.cmp(&b.path)));
        return Ok(DirectoryPage {
            path: None,
            parent: None,
            directories,
        });
    }
    #[cfg(windows)]
    if path.as_deref().unwrap_or_default().is_empty() {
        let directories = ('A'..='Z')
            .map(|drive| format!("{drive}:\\"))
            .filter(|root| std::path::Path::new(root).is_dir())
            .map(|path| Directory {
                name: path.clone(),
                path,
            })
            .collect();
        return Ok(DirectoryPage {
            path: None,
            parent: None,
            directories,
        });
    }
    let dir = canonical_cwd(path.as_deref().unwrap_or("/"))?;
    check_boundary(boundary, &dir)?;
    let fail = |err: std::io::Error| RpcError::service("directory_failed", err.to_string());
    let mut directories = Vec::new();
    for entry in std::fs::read_dir(&dir).map_err(fail)? {
        let entry = entry.map_err(fail)?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with('.') {
            continue;
        }
        let Ok(metadata) = std::fs::metadata(entry.path()) else {
            continue;
        };
        if !metadata.is_dir() {
            continue;
        }
        if let Some(boundary) = boundary
            && entry.path().canonicalize().ok().is_none_or(|resolved| {
                !boundary
                    .write_space()
                    .any(|root| resolved.starts_with(root))
            })
        {
            continue;
        }
        #[cfg(windows)]
        if std::os::windows::fs::MetadataExt::file_attributes(&metadata) & 2 != 0 {
            continue;
        }
        #[cfg(target_os = "macos")]
        if std::os::darwin::fs::MetadataExt::st_flags(&metadata) & libc::UF_HIDDEN != 0 {
            continue;
        }
        if let Some(path) = entry.path().to_str() {
            directories.push(Directory {
                name: name.to_owned(),
                path: path.to_owned(),
            });
        }
    }
    directories.sort_by(|a, b| a.name.cmp(&b.name));
    let parent = dir
        .parent()
        .filter(|parent| {
            boundary
                .is_none_or(|boundary| boundary.write_space().any(|root| parent.starts_with(root)))
        })
        .and_then(|p| p.to_str())
        .map(String::from)
        .or_else(|| (boundary.is_none() && cfg!(windows)).then(String::new));
    Ok(DirectoryPage {
        path: Some(
            dir.into_os_string()
                .into_string()
                .map_err(|_| RpcError::invalid("directory path requires UTF-8"))?,
        ),
        parent,
        directories,
    })
}
