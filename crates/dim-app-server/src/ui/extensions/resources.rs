use base64::{Engine, engine::general_purpose::STANDARD};
use dim_agent_capabilities::{
    file_storage::{FileError, FileStorage, PathRequest, ReadRequest, StatKind},
    methods::{Interruption, MethodCall, MethodDecl, RpcError, SessionMethods, params, reply},
};
use dim_agent_runtime::{Names, PublicService, SessionLifecycle, SessionPhase, SessionScope};
use rutis::{
    Ctx,
    host::{BoxFuture, CtxHost, DynPlugin, Effect, InstanceId, Key, TypeKey},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
};
use tokio_util::{
    sync::CancellationToken,
    task::{TaskTracker, task_tracker::TaskTrackerToken},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum ResourceError {
    #[error("{message}")]
    InvalidParams { message: String },
    #[error("{message}")]
    ResourceGone { message: String },
    #[error("{message}")]
    ResourceUnavailable { message: String },
    #[error("{message}")]
    ResourceClosed { message: String },
}
impl ResourceError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidParams { .. } => "invalid_params",
            Self::ResourceGone { .. } => "resource_gone",
            Self::ResourceUnavailable { .. } => "resource_unavailable",
            Self::ResourceClosed { .. } => "resource_closed",
        }
    }
    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self::InvalidParams {
            message: message.into(),
        }
    }
    pub(crate) fn wire(self) -> RpcError {
        let code = self.code();
        RpcError::service(code, self.to_string())
    }
}

#[derive(Default)]
pub(super) struct Reads {
    gate: Mutex<()>,
    pub stop: CancellationToken,
    tasks: TaskTracker,
}
impl Reads {
    pub fn new(stop: CancellationToken) -> Self {
        Self {
            stop,
            ..Self::default()
        }
    }
    pub fn enter(&self) -> Result<TaskTrackerToken, ResourceError> {
        let _gate = self.gate.lock().unwrap();
        if self.stop.is_cancelled() {
            return Err(gone());
        }
        Ok(self.tasks.token())
    }
    pub async fn close(&self) {
        {
            let _gate = self.gate.lock().unwrap();
            self.stop.cancel();
            self.tasks.close();
        }
        self.tasks.wait().await;
    }
}

pub(super) struct Read {
    pub files: Arc<FileStorage>,
    pub path: String,
    pub total: u64,
    pub stop: CancellationToken,
    pub _token: TaskTrackerToken,
    pub media_type: String,
    pub attachment: bool,
}

const DEFAULT_PAGE_BYTES: usize = 1024 * 1024;
const MAX_PAGE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourcePage {
    pub offset: u64,
    pub bytes: usize,
    pub total: u64,
    pub media_type: String,
    pub data: String,
}

pub(super) async fn read_page(
    read: Read,
    offset: Option<u64>,
    limit: Option<usize>,
    cancel: CancellationToken,
) -> Result<ResourcePage, ResourceError> {
    let limit = limit.unwrap_or(DEFAULT_PAGE_BYTES).min(MAX_PAGE_BYTES);
    if limit == 0 {
        return Err(ResourceError::invalid("limit must be positive"));
    }
    let total = read.total;
    let offset = offset.unwrap_or(0);
    if offset > total {
        return Err(ResourceError::invalid("offset is beyond the resource"));
    }
    let end = offset.saturating_add(limit as u64).min(total);
    let mut data = Vec::with_capacity((end - offset) as usize);
    let stop = read.stop.child_token();
    while offset + (data.len() as u64) < end {
        let at = offset + data.len() as u64;
        let want = (end - at).min(dim_agent_capabilities::file_storage::PAGE_LIMIT);
        let reply = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(gone()),
            _ = stop.cancelled() => return Err(gone()),
            reply = read.files.read(ReadRequest {
                path: read.path.clone(),
                offset: Some(at),
                length: Some(want),
            }) => reply,
        }
        .map_err(page_error)?;
        let Some(bytes) = reply.data else {
            return Err(gone());
        };
        let chunk = bytes.decode().map_err(file_error)?;
        if chunk.is_empty() {
            break;
        }
        data.extend_from_slice(&chunk);
    }
    Ok(ResourcePage {
        offset,
        bytes: data.len(),
        total,
        media_type: read.media_type.clone(),
        data: STANDARD.encode(&data),
    })
}

pub(super) fn page_error(error: FileError) -> ResourceError {
    match error {
        FileError::Cancelled { .. } | FileError::Closed { .. } => gone(),
        other => file_error(other),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceRequest {
    pub id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceStat {
    pub total: u64,
    pub media_type: String,
    pub attachment: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourcePageRequest {
    pub id: String,
    #[serde(default)]
    pub offset: Option<u64>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ResourceWireRequest {
    #[serde(rename = "sessionId")]
    _session_id: String,
    id: String,
    offset: Option<u64>,
    limit: Option<usize>,
}

struct Published {
    owner: InstanceId,
    path: String,
    total: u64,
    reads: Reads,
    media_type: String,
    attachment: bool,
}
impl Published {
    async fn close(&self) {
        self.reads.close().await;
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResourceRef {
    pub session_id: String,
    pub id: String,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PublishFile {
    pub path: String,
    pub media_type: String,
}

struct Registration {
    resource: Arc<Published>,
    cleanup: rutis::Disposer,
}

pub struct UiResources {
    session_id: String,
    scope: Arc<SessionScope>,
    lifecycle: Arc<SessionLifecycle>,
    files: Arc<FileStorage>,
    resources: Arc<Mutex<HashMap<String, Registration>>>,
    reads: Arc<Reads>,
}
impl PublicService for UiResources {}

#[rutis::service]
impl UiResources {
    pub async fn publish_file(
        &self,
        caller: &Ctx,
        request: PublishFile,
    ) -> Result<ResourceRef, ResourceError> {
        if !Path::new(&request.path).is_absolute() {
            return Err(ResourceError::invalid(
                "Expected an absolute host file path",
            ));
        }
        let _operation = self.reads.enter()?;
        if self.scope.phase() >= SessionPhase::Closing {
            return Err(gone());
        }
        let cancel = caller.cancellation_token().child_token();
        let _cancel = cancel.clone().drop_guard();
        let stat = tokio::select! {
            _ = self.reads.stop.cancelled() => return Err(gone()),
            _ = self.lifecycle.closing() => return Err(gone()),
            stat = self.files.stat(PathRequest {
                path: request.path.clone(),
            }) => stat.map_err(file_error)?,
        };
        if stat.kind != StatKind::File {
            return Err(ResourceError::invalid(
                "Expected a finalized regular file inside an authorized root",
            ));
        }
        let inline = matches!(
            request.media_type.as_str(),
            "image/png"
                | "image/jpeg"
                | "image/gif"
                | "image/webp"
                | "image/avif"
                | "audio/mpeg"
                | "audio/ogg"
                | "audio/wav"
                | "audio/mp4"
                | "audio/webm"
                | "video/mp4"
                | "video/webm"
                | "video/ogg"
                | "text/plain"
                | "application/pdf"
        );
        let published = Arc::new(Published {
            owner: caller.instance(),
            path: request.path,
            total: stat.size,
            reads: Reads::new(self.reads.stop.child_token()),
            media_type: if inline {
                request.media_type
            } else {
                "application/octet-stream".into()
            },
            attachment: !inline,
        });
        let id = uuid::Uuid::new_v4().to_string();
        let resources = self.resources.clone();
        let cleanup = published.clone();
        let key = id.clone();
        let mut entries = self.resources.lock().unwrap();
        if self.reads.stop.is_cancelled()
            || self.scope.phase() >= SessionPhase::Closing
            || caller.cancellation_token().is_cancelled()
        {
            return Err(gone());
        }
        let disposer = caller
            .effect(move || async move {
                cleanup.close().await;
                resources.lock().unwrap().remove(&key);
                Ok(())
            })
            .map_err(|error| ResourceError::ResourceClosed {
                message: error.to_string(),
            })?;
        entries.insert(
            id.clone(),
            Registration {
                resource: published,
                cleanup: disposer,
            },
        );
        Ok(ResourceRef {
            session_id: self.session_id.clone(),
            id,
        })
    }

    pub async fn withdraw(
        &self,
        caller: &Ctx,
        reference: ResourceRef,
    ) -> Result<(), ResourceError> {
        if reference.session_id != self.session_id {
            return Err(gone());
        }
        let resource = {
            let entries = self.resources.lock().unwrap();
            match entries.get(&reference.id) {
                Some(entry) if entry.resource.owner != caller.instance() => {
                    return Err(ResourceError::invalid("Resource belongs to another part"));
                }
                Some(entry) => Some(entry.resource.clone()),
                None => None,
            }
        };
        if let Some(resource) = resource {
            resource.close().await;
            let entry = self.resources.lock().unwrap().remove(&reference.id);
            if let Some(entry) = entry {
                entry.cleanup.dispose().await.map_err(file_error)?;
            }
        }
        Ok(())
    }

    pub fn stat(&self, request: ResourceRequest) -> Result<ResourceStat, ResourceError> {
        if self.scope.phase() != SessionPhase::Active || self.reads.stop.is_cancelled() {
            return Err(gone());
        }
        let entries = self.resources.lock().unwrap();
        let entry = &entries.get(&request.id).ok_or_else(gone)?.resource;
        if entry.reads.stop.is_cancelled() {
            return Err(gone());
        }
        Ok(ResourceStat {
            total: entry.total,
            media_type: entry.media_type.clone(),
            attachment: entry.attachment,
        })
    }

    pub async fn read(&self, request: ResourcePageRequest) -> Result<ResourcePage, ResourceError> {
        let read = self.open(&request.id)?;
        read_page(
            read,
            request.offset,
            request.limit,
            self.reads.stop.child_token(),
        )
        .await
    }
}
impl UiResources {
    fn open(&self, id: &str) -> Result<Read, ResourceError> {
        if self.scope.phase() != SessionPhase::Active {
            return Err(gone());
        }
        let entries = self.resources.lock().unwrap();
        let entry = &entries.get(id).ok_or_else(gone)?.resource;
        let token = entry.reads.enter()?;
        Ok(Read {
            files: self.files.clone(),
            path: entry.path.clone(),
            total: entry.total,
            stop: entry.reads.stop.clone(),
            _token: token,
            media_type: entry.media_type.clone(),
            attachment: entry.attachment,
        })
    }
    async fn close(&self) {
        self.reads.close().await;
        let entries = std::mem::take(&mut *self.resources.lock().unwrap());
        for entry in entries.into_values() {
            if let Err(error) = entry.cleanup.dispose().await {
                tracing::warn!(%error, "UI resource cleanup failed");
            }
        }
    }
}

pub(super) fn gone() -> ResourceError {
    ResourceError::ResourceGone {
        message: "UI resource is unavailable".into(),
    }
}
pub(super) fn file_error(error: impl std::fmt::Display) -> ResourceError {
    ResourceError::ResourceUnavailable {
        message: error.to_string(),
    }
}

pub(super) struct UiResourcesPlugin {
    identity: Key<SessionScope>,
    lifecycle: Key<SessionLifecycle>,
    files: Key<FileStorage>,
    methods: Key<SessionMethods>,
    key: Key<UiResources>,
}
impl UiResourcesPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            identity: names.key()?,
            lifecycle: names.key()?,
            files: names.key()?,
            methods: names.key()?,
            key: names.key()?,
        })
    }
}
impl DynPlugin for UiResourcesPlugin {
    fn name(&self) -> &str {
        "UiResources"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.identity.erase(),
            self.lifecycle.erase(),
            self.files.erase(),
            self.methods.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let lifecycle = ctx.require_at(&self.lifecycle)?;
            let scope = ctx.require_at(&self.identity)?;
            let service = Arc::new(UiResources {
                session_id: scope.session_id(),
                scope,
                lifecycle: lifecycle.clone(),
                files: ctx.require_at(&self.files)?,
                resources: Arc::default(),
                reads: Arc::new(Reads::new(ctx.cancellation_token())),
            });
            let cleanup = service.clone();
            let stop = ctx.cancellation_token();
            let running = service.clone();
            let task = tokio::spawn(async move {
                tokio::select! {
                    _ = stop.cancelled() => {},
                    _ = async {
                        if lifecycle.activated().await {
                            lifecycle.closing().await;
                        }
                    } => {},
                }
                running.close().await;
            });
            ctx.effect(move || async move {
                cleanup.close().await;
                let _ = task.await;
                Ok(())
            })?;
            let reader = service.clone();
            let methods = ctx.require_at(&self.methods)?;
            SessionMethods::register_handler(
                &methods,
                ctx,
                "session.ui.resources",
                vec![MethodDecl::new(
                    "session.ui.resources.read",
                    false,
                    Interruption::Report,
                )],
                Arc::new(move |call, stop, _progress| {
                    let MethodCall {
                        method,
                        params: value,
                        ..
                    } = call;
                    let reader = reader.clone();
                    Box::pin(async move {
                        match method.as_str() {
                            "session.ui.resources.read" => {
                                let request: ResourceWireRequest = params(value)?;
                                let page = tokio::select! {
                                    biased;
                                    _ = stop.cancelled() => return Err(gone().wire()),
                                    page = reader.read(ResourcePageRequest {
                                        id: request.id,
                                        offset: request.offset,
                                        limit: request.limit,
                                    }) => page.map_err(ResourceError::wire)?,
                                };
                                reply(page)
                            }
                            _ => unreachable!("registered session UI resource method"),
                        }
                    })
                }),
            )?;
            ctx.provide_at(self.key.clone(), service)?;
            Ok(Effect::Done)
        })
    }
}
