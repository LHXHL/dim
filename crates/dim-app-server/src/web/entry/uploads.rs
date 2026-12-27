use super::*;
use axum::extract::{Multipart, Path, Query};
use dim_agent_capabilities::host::SessionFiles;
use serde_json::json;
use tokio::io::AsyncWriteExt;

#[derive(serde::Deserialize)]
pub(super) struct UploadOptions {
    #[serde(default)]
    image: bool,
}

pub(super) async fn upload(
    State(site): State<Arc<Site>>,
    Path(session): Path<String>,
    headers: HeaderMap,
    Query(options): Query<UploadOptions>,
    mut multipart: Multipart,
) -> Response {
    if !site.authenticated(&headers) {
        return error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Web authentication required",
        );
    }
    if !site.origin_allowed(&headers) {
        return error(
            StatusCode::FORBIDDEN,
            "origin_denied",
            "Origin is not allowed",
        );
    }
    let Ok(_permit) = site.hub.uploads.try_acquire() else {
        return error(
            StatusCode::TOO_MANY_REQUESTS,
            "uploads_busy",
            "Upload concurrency limit reached",
        );
    };
    let closing = site.stopping.clone();
    let upload = receive(site.clone(), session, options.image, &mut multipart);
    let limit = Duration::from_secs(120);
    let received = tokio::select! {
        _ = closing.cancelled() => Err(RpcError::interrupted()),
        result = tokio::time::timeout(limit, upload) => {
            result.unwrap_or_else(|_| Err(RpcError::invalid("Upload timed out")))
        }
    };
    match received {
        Ok(reply) => axum::Json(reply).into_response(),
        Err(failure) => (StatusCode::BAD_REQUEST, axum::Json(failure)).into_response(),
    }
}

async fn receive(
    site: Arc<Site>,
    session: String,
    image: bool,
    multipart: &mut Multipart,
) -> Result<serde_json::Value, RpcError> {
    let loader = site.hub.with_rpc(|rpc| rpc.loader.clone())?;
    let index = site
        .ctx
        .get::<crate::agents::AgentIndex>()
        .ok_or_else(RpcError::reloading)?;
    let usage = index.acquire(&session).await?;
    let directory = tempfile::Builder::new()
        .prefix("upload-")
        .tempdir_in(&site.staging.path)
        .map_err(|e| RpcError::invalid(e.to_string()))?;
    let path = directory.path().join("upload");
    let field = multipart
        .next_field()
        .await
        .map_err(|e| RpcError::invalid(e.to_string()))?;
    let mut field = field.ok_or_else(|| RpcError::invalid("One file is required"))?;
    if field.name() != Some("file") {
        return Err(RpcError::invalid("Expected the file field"));
    }
    let mut target = tokio::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
        .await
        .map_err(|e| RpcError::invalid(e.to_string()))?;
    let mut length = 0usize;
    while let Some(chunk) = tokio::time::timeout(Duration::from_secs(30), field.chunk())
        .await
        .map_err(|_| RpcError::invalid("Upload timed out"))?
        .map_err(|e| RpcError::invalid(e.to_string()))?
    {
        length += chunk.len();
        if length > crate::storage::MAX_SESSION_FILE_BYTES {
            return Err(RpcError::invalid("Upload exceeds 16 MiB"));
        }
        target
            .write_all(&chunk)
            .await
            .map_err(|e| RpcError::invalid(e.to_string()))?;
    }
    target
        .flush()
        .await
        .map_err(|e| RpcError::invalid(e.to_string()))?;
    drop(target);
    drop(field);
    if multipart
        .next_field()
        .await
        .map_err(|e| RpcError::invalid(e.to_string()))?
        .is_some()
    {
        return Err(RpcError::invalid("Only one file is accepted"));
    }
    let cancel = site.stopping.child_token();
    let _cancel_on_drop = cancel.clone().drop_guard();
    let accepted = crate::methods::session_call(
        &loader,
        &usage.session,
        "attachment.import".into(),
        json!({"sessionId": session, "path": path, "image": image}),
        None,
        cancel,
        |_| {},
    )?;
    let result = accepted.reply.await.map_err(|_| RpcError::interrupted())?;
    let _ = accepted.settled.await;
    result
}

pub(super) async fn download(
    State(site): State<Arc<Site>>,
    Path((session, file)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if !site.authenticated(&headers) {
        return error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Web authentication required",
        );
    }
    if headers.contains_key(header::ORIGIN) && !site.origin_allowed(&headers) {
        return error(
            StatusCode::FORBIDDEN,
            "origin_denied",
            "Origin is not allowed",
        );
    }
    let Some(files) = site.ctx.get::<SessionFiles>() else {
        return error(
            StatusCode::NOT_FOUND,
            "file_missing",
            "Session file is unavailable",
        );
    };
    let cancel = site.stopping.child_token();
    let first =
        match AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(&*files)
            .read(session.clone(), file.clone(), 0, cancel.clone())
            .await
        {
            Ok(first) => first,
            Err(_) => {
                return error(
                    StatusCode::NOT_FOUND,
                    "file_missing",
                    "Session file is unavailable",
                );
            }
        };
    let media = match dim_agent_capabilities::file_storage::images::sniff(&first) {
        Some(dim_agent_capabilities::file_storage::images::Sniffed::Image(kind)) => {
            kind.media_type()
        }
        _ => "application/octet-stream",
    };
    let stream = futures_util::stream::try_unfold(
        (files, session, file, cancel, 0u64, Some(first)),
        |(files, session, file, cancel, offset, first)| async move {
            let data = match first {
                Some(data) => data,
                None => {
                    AsRef::<dyn dim_agent_capabilities::host::SessionFilesService>::as_ref(&*files)
                        .read(session.clone(), file.clone(), offset, cancel.clone())
                        .await
                        .map_err(std::io::Error::other)?
                }
            };
            if data.is_empty() {
                return Ok::<_, std::io::Error>(None);
            }
            let next = offset + data.len() as u64;
            Ok(Some((
                Bytes::from(data),
                (files, session, file, cancel, next, None),
            )))
        },
    );
    (
        [
            (header::CONTENT_TYPE, media),
            (header::CACHE_CONTROL, "private, no-store"),
        ],
        Body::from_stream(stream),
    )
        .into_response()
}

#[derive(serde::Deserialize)]
pub(super) struct WorkspaceImage {
    path: String,
}

pub(super) async fn workspace_image(
    State(site): State<Arc<Site>>,
    Path(session): Path<String>,
    headers: HeaderMap,
    Query(image): Query<WorkspaceImage>,
) -> Response {
    if !site.authenticated(&headers) {
        return error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Web authentication required",
        );
    }
    if headers.contains_key(header::ORIGIN) && !site.origin_allowed(&headers) {
        return error(
            StatusCode::FORBIDDEN,
            "origin_denied",
            "Origin is not allowed",
        );
    }
    if cfg!(not(unix)) {
        return error(
            StatusCode::NOT_IMPLEMENTED,
            "workspace_image_unsupported",
            "Previewing workspace image paths is not supported on this platform",
        );
    }
    let unavailable = || {
        error(
            StatusCode::NOT_FOUND,
            "file_missing",
            "Workspace image is unavailable",
        )
    };
    let Some(index) = site.ctx.get::<crate::agents::AgentIndex>() else {
        return unavailable();
    };
    let Ok(usage) = index.acquire(&session).await else {
        return unavailable();
    };
    let Ok(_permit) = site.hub.uploads.try_acquire() else {
        return error(
            StatusCode::TOO_MANY_REQUESTS,
            "files_busy",
            "File transfer limit reached",
        );
    };
    let cwd = usage.session.config().cwd.clone();
    let result = tokio::task::spawn_blocking(move || {
        use std::path::Path;
        dim_agent_capabilities::workspace_tools::files::read_workspace_image(
            Path::new(&cwd),
            Path::new(&image.path),
            crate::storage::MAX_SESSION_FILE_BYTES,
        )
    })
    .await;
    let Ok(Some((kind, bytes))) = result else {
        return unavailable();
    };
    (
        [
            (header::CONTENT_TYPE, kind.media_type()),
            (header::CACHE_CONTROL, "private, no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (
                header::HeaderName::from_static("cross-origin-resource-policy"),
                "same-origin",
            ),
        ],
        bytes,
    )
        .into_response()
}

async fn management(
    site: &Site,
    method: &str,
    params: serde_json::Value,
    cancel: CancellationToken,
) -> Result<serde_json::Value, RpcError> {
    let table = site.hub.with_rpc(|rpc| rpc.management.clone())?;
    let accepted = crate::methods::ManagementMethods::call(
        &table,
        method.into(),
        params,
        None,
        cancel,
        |_| {},
    )?;
    let result = accepted.reply.await.map_err(|_| RpcError::interrupted())?;
    let _ = accepted.settled.await;
    result
}

pub(super) async fn modality(
    State(site): State<Arc<Site>>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Response {
    if !site.authenticated(&headers) {
        return error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Web authentication required",
        );
    }
    if !site.origin_allowed(&headers) {
        return error(
            StatusCode::FORBIDDEN,
            "origin_denied",
            "Origin is not allowed",
        );
    }
    let Ok(_permit) = site.hub.uploads.try_acquire() else {
        return error(
            StatusCode::TOO_MANY_REQUESTS,
            "uploads_busy",
            "Upload concurrency limit reached",
        );
    };
    let cancel = site.stopping.child_token();
    let _guard = cancel.clone().drop_guard();
    let receive = async {
        let directory = tempfile::Builder::new()
            .prefix("upload-")
            .tempdir_in(&site.staging.path)
            .map_err(|e| RpcError::invalid(e.to_string()))?;
        let field = multipart
            .next_field()
            .await
            .map_err(|e| RpcError::invalid(e.to_string()))?
            .ok_or_else(|| RpcError::invalid("A request field is required"))?;
        if field.name() != Some("request") {
            return Err(RpcError::invalid("The first field must be request"));
        }
        let mut request_bytes = Vec::new();
        let mut field = field;
        while let Some(chunk) = field
            .chunk()
            .await
            .map_err(|e| RpcError::invalid(e.to_string()))?
        {
            if request_bytes.len() + chunk.len() > 64 * 1024 {
                return Err(RpcError::invalid("Task request exceeds 64 KiB"));
            }
            request_bytes.extend_from_slice(&chunk);
        }
        drop(field);
        let mut request: serde_json::Value =
            serde_json::from_slice(&request_bytes).map_err(|e| RpcError::invalid(e.to_string()))?;
        let params = request
            .as_object_mut()
            .ok_or_else(|| RpcError::invalid("Task request must be an object"))?;
        if params.contains_key("files") {
            return Err(RpcError::invalid("Supply files as multipart fields"));
        }
        let mut files = Vec::new();
        let mut bytes = 0usize;
        while let Some(mut field) = multipart
            .next_field()
            .await
            .map_err(|e| RpcError::invalid(e.to_string()))?
        {
            if field.name() != Some("file") || files.len() >= 20 {
                return Err(RpcError::invalid("Supply at most 20 file fields"));
            }
            let name = field
                .file_name()
                .ok_or_else(|| RpcError::invalid("A file name is required"))?
                .to_owned();
            let media = field
                .content_type()
                .ok_or_else(|| RpcError::invalid("A file media type is required"))?
                .to_owned();
            let path = directory.path().join(files.len().to_string());
            let mut target = tokio::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&path)
                .await
                .map_err(|e| RpcError::invalid(e.to_string()))?;
            while let Some(chunk) = tokio::time::timeout(Duration::from_secs(30), field.chunk())
                .await
                .map_err(|_| RpcError::invalid("Upload timed out"))?
                .map_err(|e| RpcError::invalid(e.to_string()))?
            {
                bytes += chunk.len();
                if bytes > 100 * 1024 * 1024 {
                    return Err(RpcError::invalid("Task inputs exceed 100 MiB"));
                }
                target
                    .write_all(&chunk)
                    .await
                    .map_err(|e| RpcError::invalid(e.to_string()))?;
            }
            target
                .flush()
                .await
                .map_err(|e| RpcError::invalid(e.to_string()))?;
            files.push(json!({"name":name,"media_type":media,"node_path":path}));
        }
        params.insert("files".into(), files.into());
        management(&site, "modality.task.submit", request, cancel.clone()).await
    };
    let result = tokio::select! {
        _ = cancel.cancelled() => Err(RpcError::interrupted()),
        result = tokio::time::timeout(Duration::from_secs(120), receive) => result.unwrap_or_else(|_| Err(RpcError::invalid("Upload timed out"))),
    };
    match result {
        Ok(reply) => axum::Json(reply).into_response(),
        Err(error) => (StatusCode::BAD_REQUEST, axum::Json(error)).into_response(),
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TaskResultInput {
    task_id: String,
    name: String,
}

pub(super) async fn attach_result(
    State(site): State<Arc<Site>>,
    Path(session): Path<String>,
    headers: HeaderMap,
    axum::Json(input): axum::Json<TaskResultInput>,
) -> Response {
    if !site.authenticated(&headers) {
        return error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Web authentication required",
        );
    }
    if !site.origin_allowed(&headers) {
        return error(
            StatusCode::FORBIDDEN,
            "origin_denied",
            "Origin is not allowed",
        );
    }
    let Ok(_permit) = site.hub.uploads.try_acquire() else {
        return error(
            StatusCode::TOO_MANY_REQUESTS,
            "uploads_busy",
            "Upload concurrency limit reached",
        );
    };
    let cancel = site.stopping.child_token();
    let _guard = cancel.clone().drop_guard();
    let result = async {
        let source = management(
            &site,
            "modality.task.export",
            json!({"task_id":input.task_id,"name":input.name}),
            cancel.clone(),
        )
        .await?;
        let source: dim_agent_types::TaskFileSource =
            serde_json::from_value(source).map_err(|error| RpcError::invalid(error.to_string()))?;
        let index = site
            .ctx
            .get::<crate::agents::AgentIndex>()
            .ok_or_else(RpcError::reloading)?;
        let usage = index.acquire(&session).await?;
        let loader = site.hub.with_rpc(|rpc| rpc.loader.clone())?;
        let accepted = crate::methods::session_call(
            &loader,
            &usage.session,
            "attachment.import".into(),
            json!({"sessionId":session,"path":source.path,"image":source.image}),
            None,
            cancel.clone(),
            |_| {},
        )?;
        let result = accepted.reply.await.map_err(|_| RpcError::interrupted())?;
        let _ = accepted.settled.await;
        result
    }
    .await;
    match result {
        Ok(reply) => axum::Json(reply).into_response(),
        Err(error) => (StatusCode::BAD_REQUEST, axum::Json(error)).into_response(),
    }
}
