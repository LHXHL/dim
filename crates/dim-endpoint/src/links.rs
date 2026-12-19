use std::collections::{HashSet, VecDeque};
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, ErrorKind, FiberState};
use rutis::internal::CtxInternal;
use rutis_bridge::channel::PeerId;
use rutis_bridge::pipe::Processes;
use rutis_bridge::runtime::{
    GREETING, Launcher, RuntimeHandle, RuntimeState, RuntimeStates, Stdio, UndeclaredPolicy,
    ended_status,
};
use rutis_bridge::{Session, session_key};
use rutis_loader::runtime::binary::{Binaries, BinaryResolver, Spawn, Spawned};
use rutis_loader::runtime::go::Go;
use rutis_loader::{Layer, Patch, ServiceCatalog};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const LINKS_LAYER: &str = "links";
pub const RUTIS_SESSIONS_SERVICE: &str = "rutis/sessions";
pub const LINK_ROW_ID_PREFIX: &str = "link-";
const MAX_LINK_ID_LEN: usize = 64;
const MAX_STDERR_LINE_BYTES: usize = 4096;
static NEXT_TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn default_config_object() -> Value {
    Value::Object(Default::default())
}

fn default_enabled() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LinkRow {
    pub id: String,
    pub name: String,
    #[serde(default = "default_config_object")]
    pub config: Value,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

impl LinkRow {
    pub fn validate(&self) -> Result<(), String> {
        validate_link_id(&self.id)?;
        let name = self.name.trim();
        if name.is_empty() || name.chars().any(char::is_whitespace) {
            return Err(format!("invalid link plugin name {:?}", self.name));
        }
        if !self.config.is_object() {
            return Err(format!(
                "link row {:?} config must be a JSON object",
                self.id
            ));
        }
        Ok(())
    }

    pub fn loader_row_id(&self) -> String {
        loader_row_id(&self.id)
    }

    pub fn to_loader_row(&self) -> Value {
        json!({
            "id": self.loader_row_id(),
            "name": self.name,
            "config": self.config,
        })
    }
}

pub fn loader_row_id(id: &str) -> String {
    format!("{LINK_ROW_ID_PREFIX}{id}")
}

pub fn validate_link_id(id: &str) -> Result<(), String> {
    if id.is_empty() || id.len() > MAX_LINK_ID_LEN {
        return Err(format!(
            "link id must be between 1 and {MAX_LINK_ID_LEN} characters"
        ));
    }
    if id.starts_with('.') || id.contains("..") {
        return Err(format!("invalid link id {id:?}"));
    }
    if !id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(format!("invalid link id {id:?}"));
    }
    Ok(())
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LinksFile {
    #[serde(default)]
    pub rows: Vec<LinkRow>,
}

pub fn validate_link_rows(rows: &[LinkRow]) -> Result<(), String> {
    let mut seen = HashSet::with_capacity(rows.len());
    for row in rows {
        row.validate()?;
        if !seen.insert(row.id.as_str()) {
            return Err(format!("duplicate link row id {:?}", row.id));
        }
    }
    Ok(())
}

pub fn read_links_file(path: &Path) -> Result<Vec<LinkRow>, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("failed to read {}: {error}", path.display())),
    };
    let parsed: LinksFile = serde_json::from_slice(&bytes)
        .map_err(|error| format!("invalid links config {}: {error}", path.display()))?;
    validate_link_rows(&parsed.rows)?;
    Ok(parsed.rows)
}

pub fn write_links_file(path: &Path, rows: &[LinkRow]) -> Result<(), String> {
    validate_link_rows(rows)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("failed to create {}: {error}", parent.display()))?;
    }
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return Err(format!("refusing to write symlink {}", path.display()));
    }
    let payload = serde_json::to_vec_pretty(&LinksFile {
        rows: rows.to_vec(),
    })
    .map_err(|error| error.to_string())?;
    let seq = NEXT_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("links.json");
    let temp = path.with_file_name(format!(".{file_name}.tmp-{}-{seq}", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let write_result = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut file = options.open(&temp)?;
        file.write_all(&payload)?;
        file.sync_all()?;
        std::fs::rename(&temp, path)?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&temp);
        return Err(format!("failed to write {}: {error}", path.display()));
    }
    Ok(())
}

pub fn links_layer(rows: &[LinkRow]) -> Layer {
    let entries: Vec<Value> = rows
        .iter()
        .filter(|row| row.enabled)
        .map(LinkRow::to_loader_row)
        .collect();
    if entries.is_empty() {
        return Layer::new(LINKS_LAYER, Vec::new());
    }
    Layer::new(
        LINKS_LAYER,
        vec![Patch {
            insert: Some(entries),
            ..Default::default()
        }],
    )
}

pub fn go_resolver(dirs: &[PathBuf], catalog: &ServiceCatalog) -> Arc<BinaryResolver<Go>> {
    let mut binaries = Binaries::new();
    for dir in dirs {
        binaries = binaries.dir(dir);
    }
    Arc::new(
        BinaryResolver::<Go>::new(binaries)
            .with_catalog(catalog)
            .reserve(["node", "py"]),
    )
}

pub fn go_spawner() -> Spawn {
    PluginStderr::DebugOnly.spawner()
}

#[derive(Clone)]
pub(super) enum PluginStderr {
    DebugOnly,
    Endpoint(Arc<HashSet<String>>),
}

impl PluginStderr {
    pub(super) fn endpoint(rows: &[LinkRow]) -> Self {
        const MAX_HOST_PORT_BYTES: usize = 253 + ":65535".len();
        let targets = rows
            .iter()
            .filter(|row| row.enabled && row.name == "go:link-websocket-dial")
            .filter_map(|row| {
                let address = row.config.get("address")?.as_str()?;
                let (scheme, rest) = address.split_once("://")?;
                if !scheme.eq_ignore_ascii_case("ws") && !scheme.eq_ignore_ascii_case("wss") {
                    return None;
                }
                let authority = rest.split(['/', '?', '#']).next()?;
                let host = authority.rsplit('@').next()?;
                (!host.is_empty()
                    && host.len() <= MAX_HOST_PORT_BYTES
                    && host
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b)))
                .then(|| host.to_owned())
            })
            .collect();
        Self::Endpoint(Arc::new(targets))
    }

    pub(super) fn spawner(self) -> Spawn {
        Arc::new(move |name: &str, launcher: Launcher, anchor: &Path| {
            let launcher = launcher.stderr(self.clone().pipe(name.to_owned()));
            let runtime = GoBinaryRuntime::new(name, launcher, anchor);
            Spawned {
                handle: runtime.handle(),
                processes: runtime.processes(),
                plugin: Box::new(runtime),
            }
        })
    }

    fn pipe(self, name: String) -> Stdio {
        Stdio::Pipe(Arc::new(move || {
            let (reader, writer) = std::io::pipe()?;
            let label = name.clone();
            let stderr = self.clone();
            std::thread::Builder::new()
                .name(format!("{label} stderr"))
                .spawn(move || {
                    stderr.forward(&label, std::io::BufReader::new(reader), Instant::now)
                })?;
            Ok(writer.into())
        }))
    }

    fn dial_failure(&self, label: &str, line: &str) -> Option<(&str, &'static str)> {
        let (Self::Endpoint(targets), "go-link-websocket") = (self, label) else {
            return None;
        };
        let (host, error) = line
            .strip_prefix("link-websocket-dial ")?
            .split_once(": ")?;
        let destination = targets.get(host)?;
        Some((destination, dial_failure_reason(error)?))
    }

    fn forward(&self, label: &str, mut reader: impl BufRead, mut now: impl FnMut() -> Instant) {
        const WINDOW: Duration = Duration::from_secs(30);
        const MAX_WARNINGS_PER_WINDOW: usize = 64;

        let mut recent = VecDeque::<(Instant, &str, &str)>::new();
        let mut line = Vec::new();
        while let Ok(Some(truncated)) =
            read_bounded_line(&mut reader, &mut line, MAX_STDERR_LINE_BYTES)
        {
            let raw = String::from_utf8_lossy(&line);
            if tracing::enabled!(tracing::Level::DEBUG) {
                let sanitized = sanitize_stderr_line(&raw, truncated);
                if !sanitized.is_empty() {
                    tracing::debug!(runtime = %label, "{sanitized}");
                }
            }
            if !tracing::enabled!(tracing::Level::WARN) {
                continue;
            }
            let Some((destination, reason)) = self.dial_failure(label, &raw) else {
                continue;
            };
            let now = now();
            while recent
                .front()
                .is_some_and(|(at, ..)| now.duration_since(*at) >= WINDOW)
            {
                recent.pop_front();
            }
            if recent.len() == MAX_WARNINGS_PER_WINDOW
                || recent
                    .iter()
                    .any(|&(_, host, cause)| host == destination && cause == reason)
            {
                continue;
            }
            tracing::warn!(runtime = %label, %destination, reason = %reason, "link dial failed");
            recent.push_back((now, destination, reason));
        }
    }
}

fn dial_failure_reason(error: &str) -> Option<&'static str> {
    let error = error.to_ascii_lowercase();
    let message = error.trim_end();
    if message.starts_with("read tokenfile: ")
        || matches!(
            message,
            "tokenfile must contain one bearer token"
                | "bearer unavailable"
                | "tls credentials unavailable"
                | "invalid tls trust roots"
        )
    {
        return Some("credentials unavailable");
    }
    if message == "websocket: invalid compression negotiation" {
        return Some("unknown");
    }
    let mut cause = error.as_str();
    let mut confirmed = false;
    let mut network_operation = false;
    while let Some((context, rest)) = cause.split_once(": ") {
        match context {
            "remote error" if rest.starts_with("tls:") => return Some("TLS failure"),
            "remote error" | "dial failed" | "handshake failed" => confirmed = true,
            "websocket" => {}
            _ if !context.contains('=') && is_network_operation(context) => {
                network_operation = true
            }
            _ => break,
        }
        cause = rest;
    }
    if is_upgrade_parse_error(cause) {
        return Some("unknown");
    }
    if let Some((before_value, _)) = cause.split_once('=') {
        let result = before_value
            .trim_end()
            .trim_end_matches(|c: char| !c.is_whitespace());
        if !result.is_empty() && !diagnostic_fields(&cause[result.trim_end().len()..]) {
            return confirmed.then_some("unknown");
        }
        cause = result;
    }
    if network_operation && let Some(reason) = operation_failure(cause.trim()) {
        return Some(reason);
    }
    classify_dial_error(cause).or(confirmed.then_some("unknown"))
}

fn is_upgrade_parse_error(cause: &str) -> bool {
    let Some(start) = cause.find('"') else {
        return false;
    };
    let (description, mut values) = cause.split_at(start);
    let list = matches!(
        description,
        "too many transfer encodings: ["
            | "http: message cannot contain multiple content-length headers; got ["
    );
    if !list {
        let Some((problem, field)) = description
            .strip_suffix(' ')
            .and_then(|s| s.split_once(' '))
        else {
            return false;
        };
        if !matches!(problem, "malformed" | "invalid" | "bad" | "unsupported")
            || !matches!(
                field.strip_suffix(':').unwrap_or(field),
                "http response"
                    | "http status code"
                    | "http version"
                    | "http header"
                    | "mime header"
                    | "mime header: missing colon"
                    | "mime header line"
                    | "mime header initial line"
                    | "content-length"
                    | "empty content-length"
                    | "transfer encoding"
                    | "trailer key"
            )
        {
            return false;
        }
    }
    let mut count = 0;
    loop {
        let Some(len) = quoted_len(values) else {
            return false;
        };
        count += 1;
        let tail = &values[len..];
        if !list {
            return diagnostic_fields(tail);
        }
        if let Some(fields) = tail.strip_prefix(']') {
            return count >= 2 && diagnostic_fields(fields);
        }
        let Some(next) = tail.strip_prefix(' ').filter(|s| s.starts_with('"')) else {
            return false;
        };
        values = next;
    }
}

fn is_network_operation(context: &str) -> bool {
    if matches!(
        context,
        "dial tcp" | "lookup" | "connect" | "connectex" | "wsaconnect" | "read" | "write"
    ) {
        return true;
    }
    if let Some(lookup) = context.strip_prefix("lookup ") {
        let host = match lookup.split_once(" on ") {
            Some((host, server)) if server.parse::<std::net::SocketAddr>().is_ok() => host,
            _ => lookup,
        };
        return !host.is_empty() && !host.contains(char::is_whitespace);
    }
    let Some((operation, address)) = context.rsplit_once(' ') else {
        return false;
    };
    match operation {
        "dial tcp" => address
            .rsplit_once(':')
            .is_some_and(|(host, port)| !host.is_empty() && port.parse::<u16>().is_ok()),
        "read tcp" | "write tcp" | "read udp" => {
            address.split_once("->").is_some_and(|(local, peer)| {
                local.parse::<std::net::SocketAddr>().is_ok()
                    && peer.parse::<std::net::SocketAddr>().is_ok()
            })
        }
        _ => false,
    }
}

fn operation_failure(detail: &str) -> Option<&'static str> {
    if let Some((port, "invalid port")) = detail
        .strip_prefix("address ")
        .and_then(|s| s.split_once(": "))
    {
        return (!port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())).then_some("unknown");
    }
    match detail.split_once(' ')? {
        ("errno", code) if code.parse::<u32>().is_ok_and(|n| n != 0) => Some("unknown"),
        ("request" | "operation", "timed out") => Some("timeout"),
        ("permission" | "access", "denied")
        | ("operation", "not permitted" | "not supported" | "failed")
        | ("socket", "operation failed")
        | ("connection", "aborted")
        | ("resolver", "unavailable")
        | ("address", "already in use")
        | ("cannot" | "can't", "assign requested address") => Some("unknown"),
        _ => None,
    }
}

fn quoted_len(value: &str) -> Option<usize> {
    let unescaped = value.trim_start_matches('\\');
    let quote @ (b'"' | b'\'') = *unescaped.as_bytes().first()? else {
        return None;
    };
    let delimiter_width = value.len() - unescaped.len() + 1;
    let mut backslashes = 0;
    for (index, byte) in unescaped[1..].bytes().enumerate() {
        if byte == b'\\' {
            backslashes += 1;
            continue;
        }
        if byte == quote && (backslashes + 1) % (2 * delimiter_width) == delimiter_width {
            return Some(delimiter_width + index + 1);
        }
        backslashes = 0;
    }
    None
}

fn diagnostic_fields(mut fields: &str) -> bool {
    while !fields.trim().is_empty() {
        let Some((key, value)) = fields
            .strip_prefix(char::is_whitespace)
            .and_then(|s| s.split_once('='))
        else {
            return false;
        };
        let key = key.trim();
        if key.is_empty()
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
        {
            return false;
        }
        let value = value.trim_start();
        if value.starts_with(['"', '\'']) {
            let Some(len) = quoted_len(value) else {
                return false;
            };
            fields = &value[len..];
        } else {
            fields = value.trim_start_matches(|ch: char| !ch.is_whitespace());
        }
    }
    true
}

fn classify_dial_error(cause: &str) -> Option<&'static str> {
    if let Some(detail) = cause.strip_prefix("tls: ") {
        let message = detail
            .split_once(": ")
            .map_or(detail, |(message, _)| message);
        return match message.trim_end() {
            "bad certificate"
            | "failed to verify certificate"
            | "first record does not look like a tls handshake"
            | "handshake failed"
            | "handshake failure"
            | "unknown certificate authority" => Some("TLS failure"),
            _ => None,
        };
    }
    Some(match cause.trim_end() {
        "connection refused"
        | "target machine actively refused it"
        | "no connection could be made because the target machine actively refused it." => {
            "connection refused"
        }
        "timeout"
        | "i/o timeout"
        | "connection timed out"
        | "context deadline exceeded"
        | "net/http: tls handshake timeout" => "timeout",
        "no such host" => "DNS lookup failed",
        "network is unreachable" | "no route to host" => "network unreachable",
        "401 unauthorized" | "unauthorized" => "authentication failed",
        "403 forbidden" | "forbidden" => "access denied",
        "connection reset" | "connection reset by peer" => "connection reset",
        "bad handshake" | "unexpected eof" | "eof" | "broken pipe" | "dial failed"
        | "handshake failed" => "unknown",
        _ => return None,
    })
}

fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> std::io::Result<Option<bool>> {
    buf.clear();
    let mut saw_any = false;
    let mut truncated = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(saw_any.then_some(truncated));
        }
        saw_any = true;
        let newline = available.iter().position(|&byte| byte == b'\n');
        let take = newline.map(|index| index + 1).unwrap_or(available.len());
        let payload = &available[..newline.unwrap_or(take)];
        if buf.len() < max_bytes {
            let remaining = max_bytes - buf.len();
            if payload.len() <= remaining {
                buf.extend_from_slice(payload);
            } else {
                buf.extend_from_slice(&payload[..remaining]);
                truncated = true;
            }
        } else if !payload.is_empty() {
            truncated = true;
        }
        reader.consume(take);
        if newline.is_some() {
            return Ok(Some(truncated));
        }
    }
}

fn strip_control_and_ansi(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == 0x1b {
            index += 1;
            if index < bytes.len() && bytes[index] == b'[' {
                index += 1;
                while index < bytes.len() && !(0x40..=0x7e).contains(&bytes[index]) {
                    index += 1;
                }
                if index < bytes.len() {
                    index += 1;
                }
            } else if index < bytes.len() && bytes[index] == b']' {
                index += 1;
                while index < bytes.len() && bytes[index] != 0x07 {
                    if bytes[index] == 0x1b && index + 1 < bytes.len() && bytes[index + 1] == b'\\'
                    {
                        index += 2;
                        break;
                    }
                    index += 1;
                }
                if index < bytes.len() && bytes[index] == 0x07 {
                    index += 1;
                }
            }
            continue;
        }
        let ch = input[index..].chars().next().unwrap_or(' ');
        index += ch.len_utf8();
        if ch == '\t' || ch.is_control() {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out
}

fn redact_url_userinfo(text: &str, truncated: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    while let Some(rel) = text[cursor..].find("://") {
        let after_scheme = cursor + rel + 3;
        out.push_str(&text[cursor..after_scheme]);
        let rest = &text[after_scheme..];
        let authority_end = rest
            .find(|ch: char| ch.is_whitespace() || matches!(ch, '/' | '?' | '#' | '"' | '\''))
            .unwrap_or(rest.len());
        let authority = &rest[..authority_end];
        if truncated && authority_end == rest.len() {
            out.push_str("[REDACTED]");
        } else if let Some(at) = authority.rfind('@') {
            out.push_str("[REDACTED]@");
            out.push_str(&authority[at + 1..]);
        } else {
            out.push_str(authority);
        }
        cursor = after_scheme + authority_end;
    }
    out.push_str(&text[cursor..]);
    out
}

fn trim_diagnostic_whitespace(mut text: &str) -> &str {
    loop {
        text = text.trim_start();
        let Some(rest) = text
            .strip_prefix('\\')
            .and_then(|s| s.trim_start_matches('\\').strip_prefix(['t', 'n', 'r']))
        else {
            return text;
        };
        text = rest;
    }
}

fn secret_value_start(text: &str) -> Option<usize> {
    const KEYS: &[&str] = &[
        "token",
        "access_token",
        "refresh_token",
        "id_token",
        "api_key",
        "apikey",
        "password",
        "passwd",
        "secret",
        "authorization",
        "cookie",
        "private_key",
        "access-token",
        "refresh-token",
        "id-token",
        "api-key",
        "private-key",
    ];
    let after_key = KEYS.iter().find_map(|key| {
        if !text.get(..key.len())?.eq_ignore_ascii_case(key) {
            return None;
        }
        let tail = &text[key.len()..];
        let tail = tail
            .trim_start_matches('\\')
            .strip_prefix(['"', '\''])
            .unwrap_or(tail);
        let tail = trim_diagnostic_whitespace(tail);
        if tail.starts_with("://") {
            return None;
        }
        tail.strip_prefix(['=', ':'])
            .map(trim_diagnostic_whitespace)
    });
    let value = after_key.unwrap_or(text);
    for scheme in ["bearer", "basic"] {
        if value
            .get(..scheme.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(scheme))
        {
            let tail = &value[scheme.len()..];
            let credential = trim_diagnostic_whitespace(tail);
            if credential.len() < tail.len() {
                return Some(text.len() - credential.len());
            }
        }
    }
    after_key.map(|value| text.len() - value.len())
}

fn secret_value_len(value: &str) -> usize {
    if value.trim_start_matches('\\').starts_with(['"', '\'']) {
        return quoted_len(value).unwrap_or(value.len());
    }
    if !value.starts_with('[') {
        return value
            .find(|ch: char| ch.is_whitespace() || matches!(ch, ',' | ';' | '&' | ')' | ']' | '}'))
            .unwrap_or(value.len());
    }
    let mut depth = 0;
    let mut cursor = 0;
    while let Some(&byte) = value.as_bytes().get(cursor) {
        match byte {
            b'\\' | b'\'' | b'"' => {
                let Some(len) = quoted_len(&value[cursor..]) else {
                    return value.len();
                };
                cursor += len;
                continue;
            }
            b'[' => depth += 1,
            b']' => depth -= 1,
            _ => {}
        }
        cursor += 1;
        if depth == 0 {
            return cursor;
        }
    }
    value.len()
}

fn redact_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    while cursor < text.len() {
        let rest = &text[cursor..];
        let prev_is_word = text[..cursor]
            .chars()
            .next_back()
            .is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_');
        if !prev_is_word && let Some(start) = secret_value_start(rest) {
            out.push_str(&rest[..start]);
            let len = secret_value_len(&rest[start..]);
            if len > 0 {
                out.push_str("[REDACTED]");
            }
            cursor += start + len;
            continue;
        }
        let ch = rest.chars().next().unwrap_or(' ');
        out.push(ch);
        cursor += ch.len_utf8();
    }
    out
}

fn sanitize_stderr_line(raw: &str, truncated: bool) -> String {
    let cleaned = strip_control_and_ansi(raw);
    let redacted = redact_tokens(&redact_url_userinfo(&cleaned, truncated));
    let trimmed = redacted.trim();
    if truncated {
        if trimmed.is_empty() {
            "[truncated]".to_owned()
        } else {
            format!("{trimmed} ...[truncated]")
        }
    } else {
        trimmed.to_owned()
    }
}

struct GoBinaryRuntime {
    row: String,
    launcher: Launcher,
    anchor: PathBuf,
    states: RuntimeStates,
    processes: Processes,
}

impl GoBinaryRuntime {
    fn new(name: &str, launcher: Launcher, anchor: &Path) -> Self {
        let processes = Processes::default();
        let states = RuntimeStates::new(name, anchor).processes(processes.clone());
        let launcher = launcher.stdin(Stdio::Null).stdout(Stdio::Null);
        Self {
            row: name.to_owned(),
            launcher,
            anchor: anchor.to_path_buf(),
            states,
            processes,
        }
    }

    fn handle(&self) -> RuntimeHandle {
        self.states.handle()
    }

    fn processes(&self) -> Processes {
        self.processes.clone()
    }

    async fn fail_startup(&self, why: String) -> rutis::Error {
        self.processes.kill();
        self.processes.ended().await;
        self.states.failed(why.clone());
        rutis::Error::from(ErrorKind::PluginFailed(why.into()))
    }
}

impl DynPlugin for GoBinaryRuntime {
    fn platform(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        &self.row
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            ctx.mark_row(&self.row)?;
            self.states.announce(ctx);
            self.states.starting();
            let peer = match PeerId::new(&self.row) {
                Ok(peer) => peer,
                Err(error) => return Err(self.fail_startup(error.to_string()).await),
            };
            let channel = tokio::select! {
                started = async {
                    let channel = self
                        .launcher
                        .start(&peer, &self.anchor, &self.processes)
                        .await
                        .map_err(|error| error.to_string())?;
                    rutis_bridge::pipe::greeted(channel, GREETING).await
                } => match started {
                    Ok(channel) => channel,
                    Err(error) => return Err(self.fail_startup(error).await),
                },
                () = ctx.cancelled() => {
                    self.processes.kill();
                    self.processes.ended().await;
                    self.states.stopped();
                    return Ok(Effect::Done);
                }
            };
            let session = ctx.plugin(Session::new(channel).undeclared(UndeclaredPolicy::default()));
            let mut watch = session.watch();
            loop {
                let snapshot = watch.borrow_and_update().clone();
                match snapshot.state {
                    FiberState::Active => break,
                    FiberState::Failed | FiberState::Disposed => {
                        return Err(self
                            .fail_startup(
                                snapshot
                                    .error
                                    .map(|error| error.to_string())
                                    .unwrap_or_else(|| "the Go runtime ended as it started".into()),
                            )
                            .await);
                    }
                    _ => {}
                }
                tokio::select! {
                    changed = watch.changed() => {
                        if changed.is_err() {
                            return Err(self
                                .fail_startup("the Go runtime ended as it started".into())
                                .await);
                        }
                    }
                    () = ctx.cancelled() => {
                        self.processes.kill();
                        self.processes.ended().await;
                        self.states.stopped();
                        return Ok(Effect::Done);
                    }
                }
            }
            let Some(process) = ctx
                .get_at(&session_key(&self.row))
                .and_then(|handle| handle.process())
            else {
                return Err(self
                    .fail_startup(format!("{} runs no plugins", self.row))
                    .await);
            };
            self.states.ready(process.clone());
            let (states, owner, processes) =
                (self.states.clone(), ctx.clone(), self.processes.clone());
            let watcher = tokio::spawn(async move {
                let mut watch = session.watch();
                let _ = watch
                    .wait_for(|snapshot| {
                        matches!(snapshot.state, FiberState::Failed | FiberState::Disposed)
                    })
                    .await;
                if !owner.cancellation_token().is_cancelled() {
                    processes.ended().await;
                    states.failed(ended_status(&process));
                }
            });
            let states = self.states.clone();
            let processes = self.processes.clone();
            ctx.effect(move || async move {
                watcher.abort();
                processes.kill();
                processes.ended().await;
                if !matches!(states.handle().state(), RuntimeState::Down(_)) {
                    states.stopped();
                }
                Ok(())
            })?;
            Ok(Effect::Done)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_diagnostics_hide_credentials_split_at_the_line_limit() {
        for (secret, tail, redacted) in [
            (
                "https://user:private",
                "@host.test/path",
                "https://[REDACTED]",
            ),
            ("token='private value", "'", "token=[REDACTED]"),
            (r#"token="private value"#, "\"", "token=[REDACTED]"),
            (
                "Authorization:[Bearer private",
                "]",
                "Authorization:[REDACTED]",
            ),
        ] {
            let prefix = ".".repeat(MAX_STDERR_LINE_BYTES - 1 - secret.len());
            let input = format!("{prefix} {secret}{tail}\nhost-b refused\n");
            let mut reader = input.as_bytes();
            let mut line = Vec::new();
            for expected in [
                format!("{prefix} {redacted} ...[truncated]"),
                "host-b refused".to_owned(),
            ] {
                let truncated = read_bounded_line(&mut reader, &mut line, MAX_STDERR_LINE_BYTES)
                    .unwrap()
                    .unwrap();
                assert!(line.len() <= MAX_STDERR_LINE_BYTES);
                let log = sanitize_stderr_line(std::str::from_utf8(&line).unwrap(), truncated);
                assert_eq!(log, expected);
            }
        }
    }

    #[test]
    fn plugin_diagnostics_keep_context_around_credentials() {
        for raw in ["token://host", "token=, host-b refused"] {
            assert_eq!(sanitize_stderr_line(raw, false), raw);
        }
        for (raw, expected) in [
            ("X-API-Key='sample TEST_QUOTED'", "X-API-Key=[REDACTED]"),
            ("{'x-api-key': 'TEST_HEADER'}", "{'x-api-key': [REDACTED]}"),
            (
                r#"{"api-key":"sample\"TEST_ESCAPED"}"#,
                r#"{"api-key":[REDACTED]}"#,
            ),
            (r"token='sample\' TEST_SINGLE'", "token=[REDACTED]"),
            (r#"Bearer "sample TEST_BEARER""#, "Bearer [REDACTED]"),
            ("Basic 'sample TEST_BASIC'", "Basic [REDACTED]"),
            (
                "map[Authorization:[Bearer TEST_AUTH] X-Api-Key:[TEST_KEY]]",
                "map[Authorization:[REDACTED] X-Api-Key:[REDACTED]]",
            ),
            (
                "map[Authorization:[Basic TEST_BASIC]]",
                "map[Authorization:[REDACTED]]",
            ),
            (r#"token=["a]b", "TEST_LIST"]"#, "token=[REDACTED]"),
        ] {
            assert_eq!(
                sanitize_stderr_line(&format!("{raw} host-b refused"), false),
                format!("{expected} host-b refused"),
            );
        }
    }

    fn capture_plugin_logs(run: impl FnOnce()) -> String {
        struct Capture(Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Capture {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let logs = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = logs.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .with_writer(move || Capture(sink.clone()))
            .finish();
        tracing::subscriber::with_default(subscriber, run);
        String::from_utf8(logs.lock().unwrap().clone()).unwrap()
    }

    fn websocket_row(address: &str) -> LinkRow {
        LinkRow {
            id: "probe".into(),
            name: "go:link-websocket-dial".into(),
            config: json!({ "address": address }),
            enabled: true,
        }
    }

    #[test]
    fn plugin_stderr_matches_only_safe_websocket_dial_authorities() {
        let long = "a".repeat(260);
        let mut listener = websocket_row("wss://listener");
        listener.name = "go:link-websocket-listen".into();
        let endpoint = PluginStderr::endpoint(&[
            listener,
            websocket_row("https://wrong-scheme"),
            websocket_row("wss:///missing-host"),
            websocket_row("wss://unsafe=value"),
            websocket_row(&format!("wss://{long}")),
            websocket_row("WSS://edge:443/rutis"),
            websocket_row("wS://query?ticket=private"),
            websocket_row("wSs://fragment#private"),
        ]);
        let logs = capture_plugin_logs(|| {
            for host in [
                "listener",
                "wrong-scheme",
                "",
                "unsafe=value",
                &long,
                "edge:443",
                "query",
                "fragment",
            ] {
                let line = format!("link-websocket-dial {host}: connection refused\n");
                endpoint.forward("go-link-websocket", line.as_bytes(), Instant::now);
            }
        });
        let warnings: Vec<_> = logs.lines().filter(|line| line.contains("WARN")).collect();
        assert_eq!(logs.matches("DEBUG").count(), 8, "{logs}");
        assert_eq!(warnings.len(), 3, "{logs}");
        for (warning, host) in warnings.iter().zip(["edge:443", "query", "fragment"]) {
            assert!(warning.ends_with(&format!("destination={host} reason=connection refused")));
        }
    }

    #[test]
    fn plugin_stderr_warns_only_for_configured_endpoint_dials() {
        let mut disabled = websocket_row("wss://disabled.example");
        disabled.enabled = false;
        let endpoint = PluginStderr::endpoint(&[
            websocket_row("wss://user:private@edge.example:443/path?ticket=private#part"),
            websocket_row("wss://[::1]:8080/rutis"),
            disabled,
        ]);
        let unrelated = b"plugin ready\nclientSession=private\n\
            link-websocket-listen edge.example:443: connection refused\n\
            link-websocket-dial disabled.example: connection refused\n\
            link-websocket-dial unconfigured: connection refused\n\
            link-websocket-dial wss://user@edge.example:443/path?ticket=private: timeout\n";
        let refused = b"link-websocket-dial edge.example:443: dial tcp 127.0.0.1:443: \
            connect: connection refused request=private\n";
        let logs = capture_plugin_logs(|| {
            endpoint.forward("go-link-websocket", &unrelated[..], Instant::now);
            endpoint.forward("go-other", &refused[..], Instant::now);
            PluginStderr::DebugOnly.forward("go-link-websocket", &refused[..], Instant::now);
        });
        assert_eq!(logs.matches("DEBUG").count(), 8, "{logs}");
        assert!(!logs.contains("WARN"), "{logs}");

        let logs = capture_plugin_logs(|| {
            endpoint.forward("go-link-websocket", &refused[..], Instant::now);
            let unknown =
                b"link-websocket-dial [::1]:8080: websocket: bad handshake clientSession=private\n";
            endpoint.forward("go-link-websocket", &unknown[..], Instant::now);
        });
        let warnings: Vec<_> = logs.lines().filter(|line| line.contains("WARN")).collect();
        assert_eq!(warnings.len(), 2, "{logs}");
        assert!(
            warnings[0].ends_with(
                "link dial failed runtime=go-link-websocket \
                 destination=edge.example:443 reason=connection refused"
            ),
            "{logs}"
        );
        assert!(
            warnings[1].ends_with(
                "link dial failed runtime=go-link-websocket destination=[::1]:8080 reason=unknown"
            ),
            "{logs}"
        );
        assert!(warnings.iter().all(|line| !line.contains("private")));
    }

    #[test]
    fn plugin_stderr_keeps_the_timeout_warning_for_the_first_failure() {
        let endpoint = PluginStderr::endpoint(&[websocket_row("wss://edge:443")]);
        let input = b"link-websocket-dial edge:443: timeout=30s\n\
            link-websocket-dial edge:443: timeout= 30s\n\
            link-websocket-dial edge:443: timeout =30s\n\
            link-websocket-dial edge:443: timeout = 30s\n\
            link-websocket-dial edge:443: timeout \t = \t 30s\n\
            link-websocket-dial edge:443: dial tcp edge:443: i/o timeout attempt = 1\n\
            link-websocket-dial edge:443: dial tcp edge:443: i/o timeout attempt = 2\n";
        let logs = capture_plugin_logs(|| {
            endpoint.forward("go-link-websocket", &input[..], Instant::now);
        });
        let lines: Vec<_> = logs.lines().collect();
        assert_eq!(lines.len(), 8, "{logs}");
        assert_eq!(logs.matches("DEBUG").count(), 7, "{logs}");
        assert!(lines[5].contains("i/o timeout attempt = 1"), "{logs}");
        assert!(lines[6].contains("WARN"), "{logs}");
        assert!(
            lines[6].ends_with("destination=edge:443 reason=timeout"),
            "{logs}"
        );
        assert!(lines[7].contains("i/o timeout attempt = 2"), "{logs}");
    }

    #[test]
    fn plugin_stderr_distinguishes_tls_failures_from_handshake_progress() {
        let endpoint = PluginStderr::endpoint(&[websocket_row("wss://edge:443")]);
        let input = b"link-websocket-dial edge:443: tls: handshake in progress\n\
            link-websocket-dial edge:443: tls: first record received\n\
            link-websocket-dial edge:443: tls: first record does not look like a TLS handshake\n\
            link-websocket-dial edge:443: remote error: tls: handshake failure\n\
            link-websocket-dial edge:443: dial failed: private diagnostic\n";
        let logs = capture_plugin_logs(|| {
            endpoint.forward("go-link-websocket", &input[..], Instant::now);
        });
        let lines: Vec<_> = logs.lines().collect();
        assert_eq!(logs.matches("DEBUG").count(), 5, "{logs}");
        assert_eq!(logs.matches("WARN").count(), 2, "{logs}");
        assert!(
            lines[2].contains("first record does not look like a TLS handshake"),
            "{logs}"
        );
        assert!(lines[3].contains("WARN"), "{logs}");
        assert!(
            lines[3].ends_with("destination=edge:443 reason=TLS failure"),
            "{logs}"
        );
        assert!(lines[6].contains("WARN"), "{logs}");
        assert!(
            lines[6].ends_with("destination=edge:443 reason=unknown"),
            "{logs}"
        );
        assert_eq!(logs.matches("private diagnostic").count(), 1, "{logs}");
    }

    #[test]
    fn plugin_stderr_preserves_remote_failures_across_error_contexts() {
        let endpoint = PluginStderr::endpoint(&[websocket_row("wss://edge:443")]);
        let cases = [
            ("websocket: invalid compression negotiation", "unknown"),
            ("remote error: tls: certificate required", "TLS failure"),
            (
                "remote error: tls: protocol version not supported",
                "TLS failure",
            ),
            ("remote error: tls: private detail: timeout", "TLS failure"),
            ("remote error: tls: ticket=private", "TLS failure"),
            ("remote error: tls: =private", "TLS failure"),
            (
                "dial failed: remote error: tls: unrecognized name",
                "TLS failure",
            ),
            (
                "websocket: handshake failed: remote error: tls: private",
                "TLS failure",
            ),
            (
                "read tcp [::1]:10->[::1]:443: remote error: tls: private",
                "TLS failure",
            ),
            ("remote error: private: detail", "unknown"),
            ("dial failed: tls: private detail", "unknown"),
            ("remote error: connection reset by peer", "connection reset"),
            ("websocket: dial failed: private: detail", "unknown"),
            (
                "write tcp 127.0.0.1:10->127.0.0.1:443: write: broken pipe",
                "unknown",
            ),
        ];
        for (error, reason) in cases {
            let input = format!("link-websocket-dial edge:443: {error}\n");
            let logs = capture_plugin_logs(|| {
                endpoint.forward("go-link-websocket", input.as_bytes(), Instant::now);
            });
            assert_eq!(logs.matches("DEBUG").count(), 1, "{logs}");
            let expected = format!(
                "link dial failed runtime=go-link-websocket destination=edge:443 reason={reason}"
            );
            let warnings: Vec<_> = logs.lines().filter(|line| line.contains("WARN")).collect();
            assert_eq!(warnings.len(), 1, "{logs}");
            assert!(warnings[0].ends_with(&expected), "{logs}");
        }
    }

    fn check_dial_diagnostics(cases: &[(&str, Option<&str>)]) {
        let endpoint = PluginStderr::endpoint(&[websocket_row("wss://edge:443")]);
        for &(message, reason) in cases {
            let input = (1..=3)
                .map(|n| format!("link-websocket-dial edge:443: {message} attempt={n}\n"))
                .collect::<String>();
            let logs = capture_plugin_logs(|| {
                endpoint.forward("go-link-websocket", input.as_bytes(), Instant::now);
            });
            assert_eq!(logs.matches("DEBUG").count(), 3, "{logs}");
            let warnings: Vec<_> = logs.lines().filter(|line| line.contains("WARN")).collect();
            assert_eq!(warnings.len(), usize::from(reason.is_some()), "{logs}");
            if let Some(reason) = reason {
                let expected = format!(
                    "link dial failed runtime=go-link-websocket destination=edge:443 reason={reason}"
                );
                assert!(warnings[0].ends_with(&expected), "{logs}");
            }
        }
    }

    #[test]
    fn plugin_stderr_reports_credential_failures_without_plugin_details() {
        let endpoint = PluginStderr::endpoint(&[websocket_row("wss://edge:443")]);
        for error in [
            "read tokenFile: open /private file=name: access denied",
            "tokenFile must contain one bearer token",
            "bearer unavailable",
            "TLS credentials unavailable",
            "invalid TLS trust roots",
        ] {
            let input = format!("link-websocket-dial edge:443: {error}\n").repeat(2);
            let logs = capture_plugin_logs(|| {
                endpoint.forward("go-link-websocket", input.as_bytes(), Instant::now);
            });
            assert_eq!(logs.matches("DEBUG").count(), 2, "{logs}");
            let warnings: Vec<_> = logs.lines().filter(|line| line.contains("WARN")).collect();
            assert_eq!(warnings.len(), 1, "{logs}");
            assert!(
                warnings[0].ends_with(
                    "link dial failed runtime=go-link-websocket \
                     destination=edge:443 reason=credentials unavailable"
                ),
                "{logs}"
            );
        }
        let input = b"link-websocket-dial edge:443: read tokenFile:\n\
            link-websocket-dial edge:443: read tokenFile:  \t\n\
            link-websocket-dial edge:443: bearer unavailable count=0\n\
            link-websocket-dial edge:443: TLS credentials unavailable check in progress\n\
            link-websocket-dial edge:443: invalid TLS trust roots count=0\n\
            link-websocket-dial edge:443: tokenFile must contain one bearer token policy\n";
        let logs = capture_plugin_logs(|| {
            endpoint.forward("go-link-websocket", &input[..], Instant::now);
        });
        assert_eq!(logs.matches("DEBUG").count(), 6, "{logs}");
        assert!(!logs.contains("WARN"), "{logs}");
    }

    #[test]
    fn plugin_stderr_reports_upgrade_response_parse_errors() {
        check_dial_diagnostics(&[
            ("websocket: compression negotiation in progress", None),
            ("websocket: invalid compression negotiation count=0", None),
            ("websocket closed with code 1000", None),
            ("websocket closed with code 4003", None),
            ("session closed locally", None),
            ("context canceled", None),
            ("incompatible websocket protocol", None),
            (r#"malformed HTTP status code "OK""#, Some("unknown")),
            (r#"malformed HTTP response "+OK""#, Some("unknown")),
            (
                r#"malformed MIME header: missing colon: "Broken Header""#,
                Some("unknown"),
            ),
            (r#"bad Content-Length "invalid""#, Some("unknown")),
            (r#"invalid HTTP header "private""#, Some("unknown")),
            (r#"malformed MIME header line: "private""#, Some("unknown")),
            (r#"malformed HTTP version "private=1""#, Some("unknown")),
            (
                r#"malformed MIME header initial line: "x: connection refused""#,
                Some("unknown"),
            ),
            (
                r#"unsupported transfer encoding: "private""#,
                Some("unknown"),
            ),
            (
                r#"too many transfer encodings: ["one" "two"]"#,
                Some("unknown"),
            ),
            (
                r#"http: message cannot contain multiple Content-Length headers; got ["1" "2"]"#,
                Some("unknown"),
            ),
            (r#"bad trailer key "private""#, Some("unknown")),
            (r#"invalid empty Content-Length """#, Some("unknown")),
            (r#"malformed HTTP response "private" ready"#, None),
            (r#"too many transfer encodings: ["one" "two""#, None),
            ("malformed HTTP response", None),
            (r#"malformed HTTP response "unterminated"#, None),
            (r#"ready: malformed HTTP response "private""#, None),
            (r#"last=malformed HTTP status code "private""#, None),
            (r#"malformed HTTP response count="1""#, None),
            (r#"bad Content-Length setting "private""#, None),
            (r#"malformed private detail "private""#, None),
        ]);
    }

    #[test]
    fn plugin_stderr_reports_network_operation_failures() {
        check_dial_diagnostics(&[
            (
                "dial tcp 127.0.0.1:443: connect: permission denied",
                Some("unknown"),
            ),
            (
                "dial tcp 127.0.0.1:443: connect: operation not permitted",
                Some("unknown"),
            ),
            (
                "read tcp 127.0.0.1:1->127.0.0.1:443: read: operation timed out",
                Some("timeout"),
            ),
            (
                "write tcp [::1]:1->[::1]:443: write: socket operation failed",
                Some("unknown"),
            ),
            (
                "dial tcp edge:443: connectex: access denied",
                Some("unknown"),
            ),
            (
                "dial tcp edge:443: connect: cannot assign requested address",
                Some("unknown"),
            ),
            (
                "dial tcp edge:443: connect: address already in use",
                Some("unknown"),
            ),
            ("dial tcp edge:443: connect: errno 999", Some("unknown")),
            ("dial tcp edge:443: connect: errno 0", None),
            ("connect: request timed out", Some("timeout")),
            ("read: connection aborted", Some("unknown")),
            ("write: operation not supported", Some("unknown")),
            (
                "lookup edge on [::1]:53: resolver unavailable",
                Some("unknown"),
            ),
            ("dial tcp edge:443: connect: ready", None),
            ("dial tcp edge:443: connect: cannot", None),
            ("dial tcp edge:443: connect: failed count=1", None),
            (
                "dial tcp edge:443: connect: handshake in progress: operation failed",
                None,
            ),
            ("dial tcp edge:443: connect: request=operation failed", None),
            ("dial tcp edge:443: connect: private detail", None),
            ("dial tcp edge:443: connect: handshake in progress", None),
            ("dial tcp edge:443: connect: timeout = 30s", None),
            ("dial tcp edge:443: connect: last=permission denied", None),
            ("dial tcp edge:443: connect: ready: permission denied", None),
            ("dial tcp edge:443: connect: errno configured", None),
            ("ready: operation not permitted", None),
            ("private operation failed", None),
        ]);
    }

    #[test]
    fn plugin_stderr_checks_the_complete_network_result() {
        check_dial_diagnostics(&[
            (
                "dial tcp 127.0.0.1:0: connect: can't assign requested address",
                Some("unknown"),
            ),
            (
                "dial tcp [::1]:0: connect: cannot assign requested address",
                Some("unknown"),
            ),
            ("dial tcp: address 65536: invalid port", Some("unknown")),
            ("dial tcp: address 70000: invalid port", Some("unknown")),
            ("dial tcp: address : invalid port", None),
            ("dial tcp: address 70000 pending: invalid port", None),
            ("dial tcp: address 70000: invalid port count", None),
            ("dial tcp progress: connect: permission denied", None),
            ("connect: 0 attempts failed", None),
            ("read: no operations failed", None),
            (
                "dial tcp edge:443: connect: handshake in progress, 0 attempts failed",
                None,
            ),
            ("write: 0 writes timed out", None),
            ("read: cannot count attempts", None),
            ("connect: permission denied count=0 ready", None),
        ]);
    }

    #[test]
    fn plugin_stderr_reserves_the_warning_for_the_first_failed_operation() {
        let endpoint = PluginStderr::endpoint(&[websocket_row("wss://edge:443")]);
        let input = b"link-websocket-dial edge:443: connect: 0 attempts failed\n\
            link-websocket-dial edge:443: connect: permission denied\n\
            link-websocket-dial edge:443: connect: operation not permitted\n";
        let logs = capture_plugin_logs(|| {
            endpoint.forward("go-link-websocket", &input[..], Instant::now);
        });
        let lines: Vec<_> = logs.lines().collect();
        assert_eq!(lines.len(), 4, "{logs}");
        assert!(lines[0].contains("0 attempts failed"), "{logs}");
        assert!(lines[1].contains("permission denied"), "{logs}");
        assert!(lines[2].contains("WARN"), "{logs}");
        assert!(
            lines[2].ends_with("destination=edge:443 reason=unknown"),
            "{logs}"
        );
        assert!(lines[3].contains("operation not permitted"), "{logs}");
    }

    #[test]
    fn plugin_stderr_separates_rejected_values_from_protocol_fields() {
        check_dial_diagnostics(&[
            (r#"malformed HTTP response: count = "0""#, None),
            (
                r#"malformed HTTP response "private" ready detail="ok""#,
                None,
            ),
            (
                r#"malformed HTTP response "private" detail="ok" ready"#,
                None,
            ),
            (r#"malformed MIME header: count: "0""#, None),
            (
                r#"malformed HTTP response "a \"value\"" request_id="ok now""#,
                Some("unknown"),
            ),
            (
                r#"too many transfer encodings: ["one" "two"] request_id="ok""#,
                Some("unknown"),
            ),
            (
                r#"http: message cannot contain multiple Content-Length headers; got ["1" "2"] attempt="1""#,
                Some("unknown"),
            ),
            (
                r#"too many transfer encodings: ["one\"]" "two"] request_id = "a \"b\"""#,
                Some("unknown"),
            ),
            (
                r#"too many transfer encodings: ["one" ready "two"] request_id="ok""#,
                None,
            ),
            (
                r#"too many transfer encodings: ["one"] request_id="ok""#,
                None,
            ),
            (
                r#"malformed HTTP response "unterminated\" request_id="ok""#,
                None,
            ),
        ]);
    }

    #[test]
    fn plugin_stderr_reserves_the_warning_for_complete_upgrade_fields() {
        let endpoint = PluginStderr::endpoint(&[websocket_row("wss://edge:443")]);
        let input = b"link-websocket-dial edge:443: too many transfer encodings: [\"a\" \"b\"] request_id=\"unfinished\n\
            link-websocket-dial edge:443: too many transfer encodings: [\"a\" \"b\"] request_id=\"done\"\n";
        let logs = capture_plugin_logs(|| {
            endpoint.forward("go-link-websocket", &input[..], Instant::now);
        });
        let lines: Vec<_> = logs.lines().collect();
        assert_eq!(lines.len(), 3, "{logs}");
        assert!(
            lines[0].contains("DEBUG") && lines[0].contains("unfinished"),
            "{logs}"
        );
        assert!(
            lines[1].contains("DEBUG") && lines[1].contains("done"),
            "{logs}"
        );
        assert!(lines[2].contains("WARN"), "{logs}");
        assert!(
            lines[2].ends_with("destination=edge:443 reason=unknown"),
            "{logs}"
        );
    }

    #[test]
    fn plugin_stderr_redacts_secrets_inside_quoted_responses() {
        let endpoint = PluginStderr::endpoint(&[websocket_row("wss://edge:443")]);
        let check = |raw: &str| {
            let mut value = raw.to_owned();
            for _ in 0..3 {
                value = serde_json::to_string(&value).unwrap();
                let input = format!(
                    "link-websocket-dial edge:443: malformed MIME header: missing colon: {value} request=ok\nNEXT-LINE BasicInfo BearerCount\n"
                );
                for stderr in [&endpoint, &PluginStderr::DebugOnly] {
                    let logs = capture_plugin_logs(|| {
                        stderr.forward("go-link-websocket", input.as_bytes(), Instant::now);
                    });
                    assert!(!logs.contains("TEST_"), "{logs}");
                    assert!(logs.contains("[REDACTED]"), "{logs}");
                    assert!(logs.contains("request=ok"), "{logs}");
                    assert!(
                        logs.lines()
                            .last()
                            .unwrap()
                            .contains("NEXT-LINE BasicInfo BearerCount"),
                        "{logs}"
                    );
                    assert_eq!(logs.matches("DEBUG").count(), 2, "{logs}");
                    assert_eq!(
                        logs.matches("WARN").count(),
                        usize::from(matches!(stderr, PluginStderr::Endpoint(_))),
                        "{logs}"
                    );
                }
            }
        };
        for raw in [
            r#"{"token":"TEST_TOKEN","password":"TEST_PASS","access-token":"TEST_ACCESS"}"#,
            r#"{"api-key":"TEST_JSON"}"#,
            "X-API-Key=TEST_PLAIN",
            r#"X-API-Key="TEST_START \" TEST_END""#,
            r#"Authorization: Bearer "TEST_START TEST_BEARER""#,
            r#"Authorization: Basic "TEST_START TEST_BASIC""#,
            r#"token=["TEST_START] TEST_END"]"#,
        ] {
            check(raw);
        }
        for space in ["\t", "\n", "\r"] {
            for header in [
                r#"X-API-Key=\t"TEST_START TEST_QUOTED""#,
                r#"{"api-key"\t:"TEST_JSON"}"#,
                r#"{"token"\t:"TEST_TOKEN","password"\t:"TEST_PASS","access-token"\t:"TEST_ACCESS"}"#,
                r#"{"token"\t: "TEST_TOKEN", "api-key"\t: "TEST_JSON"}"#,
                r#"{"password":\t"TEST_START TEST_PASS", "access-token":\t"TEST_START TEST_ACCESS"}"#,
                r#" X-API-Key:\t"TEST_START TEST_API""#,
                r#" Authorization:\tBearer "TEST_START TEST_BEARER""#,
                r#" Authorization:\tBasic "TEST_START TEST_BASIC""#,
                r" Authorization:\tBearer TEST_BEARER",
                r" Authorization:\tBasic TEST_BASIC",
                r#"Bearer\t"TEST_START TEST_BEARER""#,
                r#"Basic\t"TEST_START TEST_BASIC""#,
                r#"token\t= \t\t"TEST_START TEST_END""#,
            ] {
                check(&header.replace(r"\t", space));
            }
        }
    }

    #[test]
    fn plugin_stderr_redacts_escaped_and_truncated_list_items() {
        let endpoint = PluginStderr::endpoint(&[websocket_row("wss://edge:443")]);
        let secret = r#" token=["TEST_PRIVATE"#;
        let prefix = ".".repeat(MAX_STDERR_LINE_BYTES - secret.len());
        for (line, expected) in [
            (r#"token=[\t\"TEST_LIST\"]"#, "token=[REDACTED]"),
            (r#"token=[\n\"TEST_LIST\"\r]"#, "token=[REDACTED]"),
            (
                &format!("{prefix}{secret}\"]"),
                "token=[REDACTED] ...[truncated]",
            ),
        ] {
            let input = format!("{line}\nNEXT-LINE\n");
            for stderr in [&endpoint, &PluginStderr::DebugOnly] {
                let logs = capture_plugin_logs(|| {
                    stderr.forward("go-link-websocket", input.as_bytes(), Instant::now);
                });
                assert!(!logs.contains("TEST_"), "{logs}");
                assert!(!logs.contains("WARN"), "{logs}");
                assert_eq!(logs.matches("DEBUG").count(), 2, "{logs}");
                assert!(logs.lines().next().unwrap().contains(expected), "{logs}");
                assert!(logs.lines().last().unwrap().contains("NEXT-LINE"), "{logs}");
            }
        }
    }

    #[test]
    fn plugin_stderr_ignores_status_and_fields_even_for_the_dial_target() {
        let endpoint = PluginStderr::endpoint(&[websocket_row("wss://edge:443")]);
        let input = b"link-websocket-dial edge:443: ready\n\
            link-websocket-dial edge:443: clientSession=private\n\
            link-websocket-dial edge:443: timeout=30s\n\
            link-websocket-dial edge:443: handshake in progress\n\
            link-websocket-dial edge:443: tls:\n\
            link-websocket-dial edge:443: tls: private detail\n\
            link-websocket-dial edge:443: ready: remote error: tls: bad certificate\n\
            link-websocket-dial edge:443: last = remote error: tls: certificate required\n\
            link-websocket-dial edge:443: dial tcp last=private: remote error: tls: private\n\
            link-websocket-dial edge:443: write tcp edge:443: write: ready\n\
            link-websocket-dial edge:443: tls: handshake in progress\n\
            link-websocket-dial edge:443: ready: connection refused\n\
            link-websocket-dial edge:443: ready last=connect: connection refused\n\
            link-websocket-dial edge:443: dial tcp timeout.example:443: ready\n\
            link-websocket-dial edge:443: dial tcp edge:443 ready: connection refused\n\
            link-websocket-dial edge:443: dial tcp edge on 127.0.0.1:53: timeout\n\
            link-websocket-dial edge:443: dial tcp : timeout\n\
            link-websocket-dial edge:443: lookup host on timeout.example: connection refused\n\
            link-websocket-dial edge:443: timeout configured\n\
            link-websocket-dial edge:443 connection refused\n\
            link-websocket-dial edge:443:connection refused\n\
            link-websocket-dial edge:443: \n";
        let logs = capture_plugin_logs(|| {
            endpoint.forward("go-link-websocket", &input[..], Instant::now);
        });
        assert_eq!(logs.matches("DEBUG").count(), 22, "{logs}");
        assert!(!logs.contains("WARN"), "{logs}");
    }

    #[test]
    fn plugin_stderr_classifies_the_failure_without_hostnames_or_retry_fields() {
        let endpoint = PluginStderr::endpoint(&[websocket_row("wss://timeout.example:443")]);
        let cases = [
            (
                "dial tcp: lookup timeout.example: no such host",
                "DNS lookup failed",
            ),
            (
                "dial tcp: lookup timeout.example on 127.0.0.1:53: \
                 read udp 127.0.0.1:10->127.0.0.1:53: i/o timeout",
                "timeout",
            ),
            (
                "dial tcp 127.0.0.1:443: connect: network is unreachable timeout=30s",
                "network unreachable",
            ),
            (
                "dial tcp timeout.example:443: i/o timeout last='connection refused'",
                "timeout",
            ),
            (
                "read tcp [::1]:10->[::1]:443: read: connection reset by peer",
                "connection reset",
            ),
            ("remote error: tls: bad certificate", "TLS failure"),
            (
                "tls: failed to verify certificate: x509: timeout.example",
                "TLS failure",
            ),
            ("net/http: TLS handshake timeout", "timeout"),
            (
                "dial failed: dial tcp: lookup timeout.example: no such host",
                "DNS lookup failed",
            ),
            ("handshake failed: private: detail", "unknown"),
            ("dial failed: clientSession = private", "unknown"),
            ("tls: handshake failed: private detail", "TLS failure"),
            ("tls: handshake failed: ticket=private", "TLS failure"),
            ("401 Unauthorized", "authentication failed"),
            ("403 Forbidden", "access denied"),
            ("websocket: bad handshake timeout=30s", "unknown"),
            (
                "dial tcp [::1]:443: connectex: target machine actively refused it",
                "connection refused",
            ),
        ];
        let logs = capture_plugin_logs(|| {
            for (error, _) in cases {
                let line = format!("link-websocket-dial timeout.example:443: {error}\n");
                endpoint.forward("go-link-websocket", line.as_bytes(), Instant::now);
            }
        });
        let reasons: Vec<_> = logs
            .lines()
            .filter(|line| line.contains("WARN"))
            .map(|line| {
                line.split_once("destination=timeout.example:443 reason=")
                    .unwrap()
                    .1
            })
            .collect();
        assert_eq!(reasons, cases.map(|(_, reason)| reason), "{logs}");
    }

    #[test]
    fn plugin_stderr_limits_each_destination_and_reason_per_process() {
        let endpoint = PluginStderr::endpoint(&[
            websocket_row("wss://host-a"),
            websocket_row("wss://host-b"),
            websocket_row("wss://host-c"),
        ]);
        let logs = capture_plugin_logs(|| {
            let start = Instant::now();
            let mut offsets = [0, 1, 2, 3, 29_999, 29_999, 30_000].into_iter();
            let attempts = b"link-websocket-dial host-a: connection refused attempt=1\n\
                link-websocket-dial host-a: connection refused attempt=2\n\
                link-websocket-dial host-a: i/o timeout\n\
                link-websocket-dial host-b: connection refused\n\
                link-websocket-dial host-a: connection refused attempt=3\n\
                link-websocket-dial host-c: connection refused\n\
                link-websocket-dial host-a: connection refused attempt=4\n";
            endpoint.forward("go-link-websocket", &attempts[..], || {
                start + Duration::from_millis(offsets.next().unwrap())
            });
            let repeated = b"link-websocket-dial host-a: connection refused token=first\n";
            endpoint.forward("go-link-websocket", &repeated[..], || start);
            PluginStderr::DebugOnly.forward("go-link-websocket", &repeated[..], || start);
        });
        let warnings: Vec<_> = logs.lines().filter(|line| line.contains("WARN")).collect();
        assert_eq!(logs.matches("DEBUG").count(), 9, "{logs}");
        assert!(!logs.contains("first"), "{logs}");
        assert_eq!(warnings.len(), 6, "{logs}");
        for (warning, expected) in warnings.iter().zip([
            "host-a reason=connection refused",
            "host-a reason=timeout",
            "host-b reason=connection refused",
            "host-c reason=connection refused",
            "host-a reason=connection refused",
            "host-a reason=connection refused",
        ]) {
            assert!(warning.ends_with(expected), "{logs}");
        }
    }

    #[test]
    fn plugin_stderr_bounds_total_dial_warnings_in_a_rolling_window() {
        use std::fmt::Write;

        let mut rows = Vec::new();
        let mut burst = String::new();
        for port in 1..=65 {
            rows.push(websocket_row(&format!("wss://host:{port}")));
            writeln!(burst, "link-websocket-dial host:{port}: timeout").unwrap();
        }
        burst.push_str(
            "link-websocket-dial host:1: timeout\n\
             link-websocket-dial host:65: timeout\n\
             link-websocket-dial host:66: timeout\n",
        );
        rows.push(websocket_row("wss://host:66"));
        let logs = capture_plugin_logs(|| {
            let start = Instant::now();
            let mut offsets = (0..64).chain([29_999, 29_999, 30_000, 30_000]);
            PluginStderr::endpoint(&rows).forward("go-link-websocket", burst.as_bytes(), || {
                start + Duration::from_millis(offsets.next().unwrap())
            });
        });
        let warnings: Vec<_> = logs.lines().filter(|line| line.contains("WARN")).collect();
        assert_eq!(logs.matches("DEBUG").count(), 68);
        assert_eq!(warnings.len(), 65);
        for (port, warning) in (1..=65).zip(warnings) {
            assert!(warning.ends_with(&format!("host:{port} reason=timeout")));
        }
    }

    #[test]
    fn plugin_diagnostics_redact_hyphenated_credentials() {
        for key in [
            "api-key",
            "X-API-Key",
            "access-token",
            "refresh-token",
            "id-token",
            "private-key",
        ] {
            for prefix in [
                format!("{key}="),
                format!("{key}: "),
                format!("\"{key}\": "),
            ] {
                let raw = format!("{prefix}\"test value\" next");
                assert_eq!(
                    sanitize_stderr_line(&raw, false),
                    format!("{prefix}[REDACTED] next")
                );
            }
        }
    }

    #[test]
    fn sanitize_stderr_strips_ansi_and_redacts_secrets() {
        let raw = "\x1b[31merror\x1b[0m Authorization: Bearer super-secret-tok https://alice:hunter2@host.example/rutis?token=abc123&api_key=\"k-99\" Basic dXNlcjpwYXNz";
        let sanitized = sanitize_stderr_line(raw, false);
        assert!(!sanitized.contains("super-secret-tok"), "{sanitized}");
        assert!(!sanitized.contains("hunter2"), "{sanitized}");
        assert!(!sanitized.contains("abc123"), "{sanitized}");
        assert!(!sanitized.contains("k-99"), "{sanitized}");
        assert!(!sanitized.contains("dXNlcjpwYXNz"), "{sanitized}");
        assert!(!sanitized.contains('\x1b'), "{sanitized}");
        assert!(sanitized.contains("Bearer [REDACTED]"), "{sanitized}");
        assert!(
            sanitized.contains("https://[REDACTED]@host.example/rutis"),
            "{sanitized}"
        );
        assert!(sanitized.contains("token=[REDACTED]"), "{sanitized}");
        assert!(sanitized.contains("Basic [REDACTED]"), "{sanitized}");
    }

    #[test]
    fn bounded_line_reader_caps_memory_and_drains_long_lines() {
        let mut input = vec![b'a'; 100];
        input.push(b'\n');
        input.extend_from_slice(b"second-line\n");
        let mut cursor = std::io::Cursor::new(input);
        let mut buf = Vec::new();
        let first = read_bounded_line(&mut cursor, &mut buf, 16).unwrap();
        assert_eq!(first, Some(true));
        assert_eq!(buf.len(), 16);
        assert_eq!(
            sanitize_stderr_line(&String::from_utf8_lossy(&buf), true),
            "aaaaaaaaaaaaaaaa ...[truncated]"
        );
        let second = read_bounded_line(&mut cursor, &mut buf, 16).unwrap();
        assert_eq!(second, Some(false));
        assert_eq!(buf, b"second-line");
        assert_eq!(read_bounded_line(&mut cursor, &mut buf, 16).unwrap(), None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn go_binary_runtime_reaps_child_process_when_greeting_fails() {
        use std::os::unix::fs::PermissionsExt;
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!(
            "dim-go-reap-{}-{}",
            std::process::id(),
            NEXT_TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("rogue.pid");
        let script_path = dir.join("rogue-plugin.sh");
        let script = format!(
            "#!/bin/sh\necho $$ > \"{}\"\nprintf 'not-a-valid-frame\\n' >&3\nexec sleep 30\n",
            pid_file.display()
        );
        std::fs::write(&script_path, script).unwrap();
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();

        let root = Ctx::root().unwrap();
        let runtime =
            GoBinaryRuntime::new("rogue-go", Launcher::new(&script_path).inherit_fd(), &dir);
        let view = root.plugin(runtime);
        let mut states = view.watch();
        let snapshot = tokio::time::timeout(
            Duration::from_secs(10),
            states.wait_for(|state| matches!(state.state, FiberState::Failed | FiberState::Active)),
        )
        .await
        .expect("runtime startup settled")
        .expect("watch open")
        .clone();
        assert_eq!(snapshot.state, FiberState::Failed, "{snapshot:?}");

        let pid: i32 = std::fs::read_to_string(&pid_file)
            .expect("rogue script wrote its pid")
            .trim()
            .parse()
            .expect("valid pid");
        let exited = std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .expect("probe pid");
        assert!(
            !exited.success(),
            "rogue child process {pid} must be killed and reaped on startup failure"
        );

        let _ = root.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
