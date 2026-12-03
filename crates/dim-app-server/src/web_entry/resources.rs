use super::*;
use crate::ui_extensions::{
    Read, ResourcePageRequest, ResourceRequest, ResourceStat, UiExtensions, UiResources,
};
use axum::extract::Path;
use futures_util::stream;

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
    let owner = match site.hub.with_rpc(|rpc| rpc.ctx.get::<UiExtensions>()) {
        Ok(Some(owner)) => owner,
        _ => return missing(),
    };
    match crate::ui_extensions::open_content(&owner, &generation, &path).await {
        Ok(read) => response(read, method, headers, ()),
        Err(_) => missing(),
    }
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
    let index = match site.hub.with_rpc(|rpc| rpc.index.clone()) {
        Ok(index) => index,
        Err(_) => return missing(),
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
    resource_response(owner, id, stat, method, headers, usage).await
}

/// One Session resource over HTTP: the same paged owner read, with HTTP
/// Range turned into one page request per 64 KiB chunk.
async fn resource_response<H: Send + 'static>(
    owner: Arc<UiResources>,
    id: String,
    stat: ResourceStat,
    method: Method,
    headers: HeaderMap,
    hold: H,
) -> Response {
    let total = stat.total;
    let mut response = Response::new(Body::empty());
    let target = response.headers_mut();
    target.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&stat.media_type)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    target.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    target.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if stat.attachment {
        target.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static("attachment"),
        );
    }
    let range = if method == Method::GET {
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
            return response;
        }
    };
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    if method == Method::HEAD || length == 0 {
        return response;
    }
    let (sender, receiver) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(1);
    tokio::spawn(async move {
        let _hold = hold;
        let end = offset + length;
        let mut offset = offset;
        while offset < end {
            let page = owner
                .read(ResourcePageRequest {
                    id: id.clone(),
                    offset: Some(offset),
                    limit: Some((end - offset).min(65536) as usize),
                })
                .await;
            let failed = page.is_err();
            let chunk = page.ok().and_then(|page| {
                base64::Engine::decode(&base64::engine::general_purpose::STANDARD, page.data).ok()
            });
            let item = chunk
                .map(Bytes::from)
                .ok_or_else(|| std::io::Error::other("UI resource read failed"));
            offset += item.as_ref().map(|bytes| bytes.len() as u64).unwrap_or(0);
            tokio::select! {
                biased;
                sent = sender.send(item) => if sent.is_err() || failed { break; },
            }
        }
    });
    *response.body_mut() = Body::from_stream(stream::unfold(
        (receiver, ()),
        |(mut receiver, hold)| async move { receiver.recv().await.map(|item| (item, (receiver, hold))) },
    ));
    response
}

fn missing() -> Response {
    error(
        StatusCode::NOT_FOUND,
        "resource_gone",
        "UI resource is unavailable",
    )
}

fn response<H: Send + 'static>(
    read: Read,
    method: Method,
    headers: HeaderMap,
    hold: H,
) -> Response {
    let total = read.total;
    let mut response = Response::new(Body::empty());
    let target = response.headers_mut();
    target.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&read.media_type).expect("fixed MIME"),
    );
    target.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if read.etag.is_some() {
            "private, no-cache"
        } else {
            "private, no-store"
        }),
    );
    target.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if read.attachment {
        target.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static("attachment"),
        );
    }
    if let Some(etag) = &read.etag {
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
            return response;
        }
    }
    let range = if method == Method::GET
        && headers.get(header::IF_RANGE).is_none_or(|value| {
            read.etag
                .as_ref()
                .is_some_and(|etag| value == etag.as_str())
        }) {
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
            return response;
        }
    };
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    if method == Method::HEAD || length == 0 {
        return response;
    }
    let stop = read.stop.child_token();
    let guard = stop.clone().drop_guard();
    let (sender, receiver) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(1);
    tokio::spawn(async move {
        let (_token, _hold) = (read.token, hold);
        let end = offset + length;
        let mut offset = offset;
        while offset < end {
            let result = read
                .files
                .read(dim_agent_capabilities::file_storage::ReadRequest {
                    path: read.path.clone(),
                    offset: Some(offset),
                    length: Some(
                        (end - offset).min(dim_agent_capabilities::file_storage::PAGE_LIMIT),
                    ),
                })
                .await;
            let failed = result.is_err();
            let result = result
                .map_err(std::io::Error::other)
                .and_then(|reply| {
                    reply
                        .data
                        .ok_or_else(|| std::io::Error::other("UI resource disappeared"))
                        .and_then(|data| data.decode().map_err(std::io::Error::other))
                })
                .map(|bytes| {
                    offset += bytes.len() as u64;
                    Bytes::from(bytes)
                });
            tokio::select! {
                biased;
                _ = stop.cancelled() => break,
                sent = sender.send(result) => if sent.is_err() || failed { break; },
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
