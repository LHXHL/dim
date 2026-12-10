use super::{sqlite::error, timeline::Row};
use dim_agent_runtime::Result;
use rusqlite::{Connection, functions::FunctionFlags};
use serde_json::Value;

const TAG_RAW: u8 = 0x00;
const TAG_UUID: u8 = 0x01;
const TAG_EVENT_SEQUENCE: u8 = 0x02;

pub(super) fn encode_event_id(id: &str) -> (i64, Vec<u8>) {
    if id.len() == 36
        && let Ok(parsed) = uuid::Uuid::parse_str(id)
        && parsed.as_hyphenated().to_string() == id
    {
        (1, parsed.as_bytes().to_vec())
    } else {
        (0, id.as_bytes().to_vec())
    }
}

pub(super) fn decode_event_id(uuid_id: i64, bytes: &[u8]) -> Result<String> {
    match uuid_id {
        1 => {
            let raw: [u8; 16] = bytes
                .try_into()
                .map_err(|_| error("binary UUID event_id must be 16 bytes"))?;
            Ok(uuid::Uuid::from_bytes(raw).as_hyphenated().to_string())
        }
        0 => {
            String::from_utf8(bytes.to_vec()).map_err(|_| error("raw event_id is not valid UTF-8"))
        }
        other => Err(error(format!("invalid uuid_id flag {other}"))),
    }
}

pub(super) fn encode_tagged_id(id: &str) -> Vec<u8> {
    if id.len() == 36
        && let Ok(parsed) = uuid::Uuid::parse_str(id)
        && parsed.as_hyphenated().to_string() == id
    {
        let mut out = Vec::with_capacity(17);
        out.push(TAG_UUID);
        out.extend_from_slice(parsed.as_bytes());
        out
    } else {
        let mut out = Vec::with_capacity(1 + id.len());
        out.push(TAG_RAW);
        out.extend_from_slice(id.as_bytes());
        out
    }
}

pub(super) fn decode_tagged_id(bytes: &[u8]) -> Result<String> {
    let Some((&tag, rest)) = bytes.split_first() else {
        return Err(error("empty tagged identifier"));
    };
    match tag {
        TAG_UUID => decode_event_id(1, rest),
        TAG_RAW => decode_event_id(0, rest),
        other => Err(error(format!("invalid tagged identifier prefix {other}"))),
    }
}

pub(super) fn encode_event_partition_key(sequence: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(9);
    out.push(TAG_EVENT_SEQUENCE);
    out.extend_from_slice(&sequence.to_be_bytes());
    out
}

pub(super) fn encode_hex(bytes: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

pub(super) fn decode_hex32(hex: &str) -> Result<[u8; 32]> {
    let bytes = hex.as_bytes();
    if bytes.len() != 64 {
        return Err(error(format!(
            "content hash must be 64 lowercase hex characters: {hex:?}"
        )));
    }
    let nibble = |byte: u8| match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        _ => Err(error(format!(
            "content hash must be lowercase hex: {hex:?}"
        ))),
    };
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = (nibble(bytes[i * 2])? << 4) | nibble(bytes[i * 2 + 1])?;
    }
    Ok(out)
}

pub(super) fn blob32_to_hex(bytes: &[u8]) -> Result<String> {
    let raw: [u8; 32] = bytes
        .try_into()
        .map_err(|_| error("binary content hash must be 32 bytes"))?;
    Ok(encode_hex(&raw))
}

pub(super) struct EventColumns {
    pub batch_end: u64,
    pub uuid_id: i64,
    pub event_id: Option<Vec<u8>>,
    pub request_id: Option<Vec<u8>>,
    pub turn_id: Option<Vec<u8>>,
    pub input_id: Option<Vec<u8>>,
    pub submission_id: Option<Vec<u8>>,
    pub scope_kind: Option<String>,
    pub scope_timeline: Option<String>,
    pub scope_id: Option<String>,
    pub scope_status: Option<String>,
    pub epoch: Option<String>,
    pub source_branch: Option<i64>,
    pub source_sequence: Option<i64>,
    pub branch_interrupt: i64,
    pub has_user: i64,
}

impl EventColumns {
    pub(super) fn from_row(kind: &str, row: &Row) -> Result<Self> {
        match row {
            Row::Event { record } => {
                let (uuid_id, event_id) = match record.event.get("id").and_then(Value::as_str) {
                    Some(id) => {
                        let (flag, bytes) = encode_event_id(id);
                        (flag, Some(bytes))
                    }
                    None => (0, None),
                };
                let data = record.event.get("data");
                let request_id = data
                    .and_then(|data| data.get("request_id"))
                    .and_then(Value::as_str)
                    .map(encode_tagged_id);
                let turn_id = data
                    .and_then(|data| data.get("turn_id"))
                    .and_then(Value::as_str)
                    .map(encode_tagged_id);
                let input_id = data
                    .and_then(|data| data.get("input_id"))
                    .and_then(Value::as_str)
                    .map(encode_tagged_id);
                let submission_id = (kind == "input/message")
                    .then(|| {
                        data.and_then(|data| data.get("submission_id"))
                            .and_then(Value::as_str)
                            .map(encode_tagged_id)
                    })
                    .flatten();
                let (scope_kind, scope_timeline, scope_id, scope_status) =
                    if kind == "context/scope" {
                        let scope = data.and_then(|data| data.get("scope"));
                        (
                            scope
                                .and_then(|scope| scope.get("kind"))
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                            scope
                                .and_then(|scope| scope.get("timeline"))
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                            scope
                                .and_then(|scope| scope.get("id"))
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                            data.and_then(|data| data.get("status"))
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                        )
                    } else {
                        (None, None, None, None)
                    };
                let (epoch, source_branch, source_sequence) = if kind == "context-usage/recovered" {
                    let at = data
                        .and_then(|data| data.get("current"))
                        .and_then(|current| current.get("at"));
                    (
                        data.and_then(|data| data.get("epoch"))
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        at.and_then(|at| at.get("branch")).and_then(Value::as_i64),
                        at.and_then(|at| at.get("sequence")).and_then(Value::as_i64),
                    )
                } else {
                    (None, None, None)
                };
                let branch_interrupt = i64::from(
                    kind == "stop/interrupt"
                        && data
                            .and_then(|data| data.get("scope"))
                            .and_then(Value::as_str)
                            == Some("branch"),
                );
                let has_user = i64::from(
                    data.and_then(Value::as_object)
                        .is_some_and(|map| map.contains_key("user")),
                );
                Ok(Self {
                    batch_end: record.batch_end,
                    uuid_id,
                    event_id,
                    request_id,
                    turn_id,
                    input_id,
                    submission_id,
                    scope_kind,
                    scope_timeline,
                    scope_id,
                    scope_status,
                    epoch,
                    source_branch,
                    source_sequence,
                    branch_interrupt,
                    has_user,
                })
            }
            Row::Output {
                turn_id,
                request_id,
                records,
                ..
            } => {
                let batch_end = records
                    .last()
                    .map(|record| record.batch_end)
                    .ok_or_else(|| error("output row has no records"))?;
                Ok(Self {
                    batch_end,
                    uuid_id: 0,
                    event_id: None,
                    request_id: Some(encode_tagged_id(request_id)),
                    turn_id: Some(encode_tagged_id(turn_id)),
                    input_id: None,
                    submission_id: None,
                    scope_kind: None,
                    scope_timeline: None,
                    scope_id: None,
                    scope_status: None,
                    epoch: None,
                    source_branch: None,
                    source_sequence: None,
                    branch_interrupt: 0,
                    has_user: 0,
                })
            }
        }
    }
}

pub(super) fn register_functions(connection: &Connection) -> Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    connection
        .create_scalar_function("compact_decode_id", 2, flags, |ctx| {
            let Some(bytes) = ctx.get::<Option<Vec<u8>>>(1)? else {
                return Ok(None::<String>);
            };
            let uuid_id: i64 = ctx.get(0)?;
            decode_event_id(uuid_id, &bytes)
                .map(Some)
                .map_err(|err| rusqlite::Error::UserFunctionError(Box::new(err)))
        })
        .map_err(error)?;
    connection
        .create_scalar_function("compact_tag_id", 2, flags, |ctx| {
            let Some(bytes) = ctx.get::<Option<Vec<u8>>>(1)? else {
                return Ok(None::<Vec<u8>>);
            };
            let uuid_id: i64 = ctx.get(0)?;
            let tag = match uuid_id {
                1 => TAG_UUID,
                0 => TAG_RAW,
                other => {
                    return Err(rusqlite::Error::UserFunctionError(
                        format!("invalid uuid_id flag {other}").into(),
                    ));
                }
            };
            let mut out = Vec::with_capacity(1 + bytes.len());
            out.push(tag);
            out.extend_from_slice(&bytes);
            Ok(Some(out))
        })
        .map_err(error)?;
    connection
        .create_scalar_function("compact_untag_flag", 1, flags, |ctx| {
            let Some(bytes) = ctx.get::<Option<Vec<u8>>>(0)? else {
                return Ok(None::<i64>);
            };
            match bytes.first().copied() {
                Some(TAG_UUID) => Ok(Some(1)),
                Some(TAG_RAW) => Ok(Some(0)),
                _ => Ok(None),
            }
        })
        .map_err(error)?;
    connection
        .create_scalar_function("compact_untag_bytes", 1, flags, |ctx| {
            let Some(bytes) = ctx.get::<Option<Vec<u8>>>(0)? else {
                return Ok(None::<Vec<u8>>);
            };
            match bytes.split_first() {
                Some((&(TAG_UUID | TAG_RAW), rest)) => Ok(Some(rest.to_vec())),
                _ => Ok(None),
            }
        })
        .map_err(error)?;
    connection
        .create_scalar_function("compact_encode_tagged", 1, flags, |ctx| {
            let Some(text) = ctx.get::<Option<String>>(0)? else {
                return Ok(None::<Vec<u8>>);
            };
            Ok(Some(encode_tagged_id(&text)))
        })
        .map_err(error)?;
    connection
        .create_scalar_function("compact_decode_tagged", 1, flags, |ctx| {
            let Some(bytes) = ctx.get::<Option<Vec<u8>>>(0)? else {
                return Ok(None::<String>);
            };
            decode_tagged_id(&bytes)
                .map(Some)
                .map_err(|err| rusqlite::Error::UserFunctionError(Box::new(err)))
        })
        .map_err(error)?;
    connection
        .create_scalar_function("compact_uuid_flag", 1, flags, |ctx| {
            let Some(text) = ctx.get::<Option<String>>(0)? else {
                return Ok(None::<i64>);
            };
            Ok(Some(encode_event_id(&text).0))
        })
        .map_err(error)?;
    connection
        .create_scalar_function("compact_uuid_bytes", 1, flags, |ctx| {
            let Some(text) = ctx.get::<Option<String>>(0)? else {
                return Ok(None::<Vec<u8>>);
            };
            Ok(Some(encode_event_id(&text).1))
        })
        .map_err(error)
}
