use super::*;
use crate::{
    agents::AgentIndex,
    ui::extensions::{
        ExtensionPageRequest, ExtensionResourceRequest, ResourcePage, ResourcePageRequest,
        ResourceRequest, ResourceStat, UiExtensions, UiResources,
    },
};
use axum::extract::Path;
use base64::Engine as _;
use futures_util::stream;
use std::future::Future;
use tokio_util::sync::CancellationToken;

const RESOURCE_CHUNK_BYTES: u64 = 64 * 1024;

fn denial(site: &Site, headers: &HeaderMap) -> Option<Response> {
    if headers.contains_key(header::ORIGIN) && !site.origin_allowed(headers)
        || headers
            .get("sec-fetch-site")
            .is_some_and(|value| value == "cross-site")
    {
        return Some(error(
            StatusCode::FORBIDDEN,
            "origin_denied",
            "Cross-site resource request",
        ));
    }
    if !site.authenticated(headers) {
        return Some(error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Web authentication required",
        ));
    }
    None
}

pub(super) async fn extension(
    State(site): State<Arc<Site>>,
    Path((generation, path)): Path<(String, String)>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    if let Some(response) = denial(&site, &headers) {
        return response;
    }
    let Some(owner) = site.ctx.get::<UiExtensions>() else {
        return missing();
    };
    let stat = match owner
        .stat(ExtensionResourceRequest {
            generation: generation.clone(),
            path: path.clone(),
        })
        .await
    {
        Ok(stat) => stat,
        Err(_) => return missing(),
    };
    let etag = format!("\"{generation}\"");
    let closed = site.stopping.clone().cancelled_owned();
    paged_response(
        stat,
        Some(etag.as_str()),
        method,
        headers,
        closed,
        (),
        move |offset, limit| {
            let owner = owner.clone();
            let generation = generation.clone();
            let path = path.clone();
            async move {
                owner
                    .read(ExtensionPageRequest {
                        generation,
                        path,
                        offset: Some(offset),
                        limit: Some(limit),
                    })
                    .await
                    .map_err(std::io::Error::other)
            }
        },
    )
}

pub(super) async fn session_resource(
    State(site): State<Arc<Site>>,
    Path((session_id, id)): Path<(String, String)>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    if let Some(response) = denial(&site, &headers) {
        return response;
    }
    let Some(index) = site.ctx.get::<AgentIndex>() else {
        return missing();
    };
    if index
        .version_of(&session_id)
        .is_none_or(|recorded| recorded > crate::protocol::PROTOCOL_VERSION)
        || index.unavailable_session(&session_id).is_some()
    {
        return missing();
    }
    let usage = match index.acquire(&session_id).await {
        Ok(usage) => usage,
        Err(_) => return missing(),
    };
    let owner = match usage.session.session_service::<UiResources>() {
        Ok(owner) => owner,
        Err(_) => return missing(),
    };
    let stat = match owner.stat(ResourceRequest { id: id.clone() }) {
        Ok(stat) => stat,
        Err(_) => return missing(),
    };
    let session = usage.session.clone();
    let stopping = site.stopping.clone();
    let closed = async move {
        tokio::select! {
            _ = stopping.cancelled() => {},
            _ = session.closing() => {},
        }
    };
    paged_response(
        stat,
        None,
        method,
        headers,
        closed,
        usage,
        move |offset, limit| {
            let owner = owner.clone();
            let id = id.clone();
            async move {
                owner
                    .read(ResourcePageRequest {
                        id,
                        offset: Some(offset),
                        limit: Some(limit),
                    })
                    .await
                    .map_err(std::io::Error::other)
            }
        },
    )
}

fn missing() -> Response {
    error(
        StatusCode::NOT_FOUND,
        "resource_gone",
        "UI resource is unavailable",
    )
}

enum PreparedResponse {
    Complete(Response),
    Stream {
        response: Response,
        offset: u64,
        length: u64,
    },
}

fn prepare_response(
    total: u64,
    media_type: &str,
    attachment: bool,
    etag: Option<&str>,
    method: Method,
    headers: &HeaderMap,
) -> PreparedResponse {
    let mut response = Response::new(Body::empty());
    let target = response.headers_mut();
    target.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(media_type)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    target.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if etag.is_some() {
            "private, no-cache"
        } else {
            "private, no-store"
        }),
    );
    target.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if attachment {
        target.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static("attachment"),
        );
    }
    if let Some(etag) = etag {
        target.insert(
            header::ETAG,
            HeaderValue::from_str(etag).expect("generated ETag"),
        );
        if headers
            .get(header::IF_NONE_MATCH)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| {
                value
                    .split(',')
                    .any(|value| value.trim() == etag || value.trim() == "*")
            })
        {
            *response.status_mut() = StatusCode::NOT_MODIFIED;
            return PreparedResponse::Complete(response);
        }
    }
    let range = if method == Method::GET
        && headers
            .get(header::IF_RANGE)
            .is_none_or(|value| etag.is_some_and(|etag| value == etag))
    {
        headers
            .get(header::RANGE)
            .and_then(|value| value.to_str().ok())
            .map(|value| range(value, total))
            .transpose()
    } else {
        Ok(None)
    };
    let (offset, length) = match range {
        Ok(Some(Some((offset, length)))) => {
            *response.status_mut() = StatusCode::PARTIAL_CONTENT;
            response.headers_mut().insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes {offset}-{}/{total}", offset + length - 1))
                    .unwrap(),
            );
            (offset, length)
        }
        Ok(_) => (0, total),
        Err(()) => {
            *response.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
            response.headers_mut().insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes */{total}")).unwrap(),
            );
            return PreparedResponse::Complete(response);
        }
    };
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    if method == Method::HEAD || length == 0 {
        return PreparedResponse::Complete(response);
    }
    PreparedResponse::Stream {
        response,
        offset,
        length,
    }
}

fn paged_response<H, C, R, Fut>(
    stat: ResourceStat,
    etag: Option<&str>,
    method: Method,
    headers: HeaderMap,
    closed: C,
    hold: H,
    read_page: R,
) -> Response
where
    H: Send + 'static,
    C: Future<Output = ()> + Send + 'static,
    R: Fn(u64, usize) -> Fut + Send + 'static,
    Fut: Future<Output = Result<ResourcePage, std::io::Error>> + Send + 'static,
{
    let (mut response, offset, length) = match prepare_response(
        stat.total,
        &stat.media_type,
        stat.attachment,
        etag,
        method,
        &headers,
    ) {
        PreparedResponse::Complete(response) => return response,
        PreparedResponse::Stream {
            response,
            offset,
            length,
        } => (response, offset, length),
    };
    let stop = CancellationToken::new();
    let guard = stop.clone().drop_guard();
    let (sender, receiver) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(1);
    tokio::spawn(async move {
        let _hold = hold;
        tokio::pin!(closed);
        let end = offset + length;
        let mut offset = offset;
        while offset < end {
            let chunk = (end - offset).min(RESOURCE_CHUNK_BYTES) as usize;
            let page = tokio::select! {
                biased;
                _ = stop.cancelled() => break,
                _ = &mut closed => break,
                page = read_page(offset, chunk) => page,
            };
            let item = match page {
                Ok(page) => match base64::engine::general_purpose::STANDARD.decode(page.data) {
                    Ok(bytes) if !bytes.is_empty() => {
                        offset += bytes.len() as u64;
                        Ok(Bytes::from(bytes))
                    }
                    Ok(_) => Err(std::io::Error::other("UI resource ended early")),
                    Err(error) => Err(std::io::Error::other(error)),
                },
                Err(error) => Err(error),
            };
            let failed = item.is_err();
            tokio::select! {
                biased;
                _ = stop.cancelled() => break,
                _ = &mut closed => break,
                sent = sender.send(item) => if sent.is_err() || failed { break; },
            }
        }
    });
    *response.body_mut() = Body::from_stream(stream::unfold(
        (receiver, guard),
        |(mut receiver, guard)| async move {
            receiver.recv().await.map(|item| (item, (receiver, guard)))
        },
    ));
    response
}

fn range(value: &str, length: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(value) = value.strip_prefix("bytes=") else {
        return Ok(None);
    };
    if value.contains(',') {
        return Ok(None);
    }
    let (start, end) = value.trim().split_once('-').ok_or(())?;
    if start.is_empty() {
        let suffix = end.parse::<u64>().map_err(|_| ())?;
        if suffix == 0 || length == 0 {
            return Err(());
        }
        let count = suffix.min(length);
        return Ok(Some((length - count, count)));
    }
    let start = start.parse::<u64>().map_err(|_| ())?;
    if start >= length {
        return Err(());
    }
    let end = if end.is_empty() {
        length - 1
    } else {
        end.parse::<u64>().map_err(|_| ())?.min(length - 1)
    };
    if end < start {
        return Err(());
    }
    Ok(Some((start, end - start + 1)))
}
