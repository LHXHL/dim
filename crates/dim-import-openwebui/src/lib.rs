//! Reads each OpenWebUI chat's active path into a SessionImport transcript. The caller supplies
//! `cwd` as data. The reader never opens the workspace or resolves an attachment or URL.
//! Structured assistant output is the replay source. Plain messages use `content`. Citation
//! metadata (`sources`) has no `MessagePart` representation and stays outside the transcript.

mod error;
mod output;

pub use error::{MessageError, ParseError};

use dim_agent_types::MessagePart;
use dim_import::{ImportedSession, Record, Role, TRANSCRIPT_VERSION};
use output::{Output, text_part};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

/// The source name these transcripts carry.
pub const SOURCE: &str = "openwebui";

#[derive(Deserialize)]
struct Chat {
    id: String,
    title: Option<String>,
    chat: Body,
}

#[derive(Deserialize)]
struct Body {
    history: History,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct History {
    current_id: Option<String>,
    messages: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Message {
    id: String,
    parent_id: Option<String>,
    role: String,
    content: Option<Value>,
    timestamp: Option<u64>,
    #[serde(default)]
    output: Vec<Output>,
    #[serde(default)]
    files: Vec<Value>,
}

/// Returns all active transcripts in export order, or one error. Inactive alternatives are ignored.
/// Source IDs escape `%` and `#` as `%25` and `%23`. Each record after the first from the same
/// message appends `#` and its zero-based index. Source timestamps are required Unix seconds.
/// Provider-resolved calls use the model's function, and provider batches are refused as a unit.
/// SessionImport owns call pairing, size limits and fact generation.
pub fn parse_export(export: &str, cwd: &str) -> Result<Vec<ImportedSession>, ParseError> {
    let chats: Vec<Chat> =
        serde_json::from_str(export).map_err(|e| ParseError::InvalidJson(e.to_string()))?;
    chats
        .into_iter()
        .map(|chat| transcript(chat, cwd))
        .collect()
}

fn transcript(chat: Chat, cwd: &str) -> Result<ImportedSession, ParseError> {
    let history = chat.chat.history;
    let active = history
        .current_id
        .ok_or_else(|| ParseError::NoActiveMessage(chat.id.clone()))?;
    let error = |message: &str, reason| ParseError::InvalidMessage {
        chat: chat.id.clone(),
        message: message.to_owned(),
        reason,
    };
    let Some(mut raw) = history.messages.get(&active) else {
        return Err(ParseError::UnknownActiveMessage {
            chat: chat.id,
            message: active,
        });
    };
    let mut cursor = active;
    let mut seen = HashSet::new();
    let mut path = Vec::new();
    loop {
        if !seen.insert(cursor.clone()) {
            return Err(error(&cursor, MessageError::Cycle));
        }
        let message = Message::deserialize(raw)
            .map_err(|e| error(&cursor, MessageError::InvalidFormat(e.to_string())))?;
        if message.id != cursor {
            return Err(error(&cursor, MessageError::IdMismatch));
        }
        let parent = message.parent_id.clone();
        path.push(message);
        let Some(parent) = parent else { break };
        raw = history
            .messages
            .get(&parent)
            .ok_or_else(|| error(&cursor, MessageError::BrokenChain(parent.clone())))?;
        cursor = parent;
    }
    let mut records = Vec::new();
    let mut failed_calls = HashSet::new();
    for message in path.into_iter().rev() {
        let id = message.id.clone();
        append_message(message, &mut records, &mut failed_calls)
            .map_err(|reason| error(&id, reason))?;
    }
    Ok(ImportedSession {
        version: TRANSCRIPT_VERSION,
        source: SOURCE.into(),
        source_id: chat.id,
        cwd: cwd.to_owned(),
        title: chat.title,
        model: None,
        provenance: None,
        records,
    })
}

fn append_message(
    message: Message,
    records: &mut Vec<Record>,
    failed_calls: &mut HashSet<String>,
) -> Result<(), MessageError> {
    let role = match message.role.as_str() {
        "user" => Role::User,
        "assistant" => Role::Assistant,
        _ => return Err(MessageError::UnsupportedRole(message.role)),
    };
    let at = message
        .timestamp
        .ok_or(MessageError::MissingTimestamp)?
        .checked_mul(1000)
        .ok_or(MessageError::TimestampOverflow)?;
    if !message.files.is_empty() {
        return Err(MessageError::Attachments);
    }
    let source_id = message.id.replace('%', "%25").replace('#', "%23");
    let first = records.len();
    let emit = |records: &mut Vec<Record>, role, parts| {
        let index = records.len() - first;
        let source_id = if index == 0 {
            source_id.clone()
        } else {
            format!("{source_id}#{index}")
        };
        records.push(Record {
            role,
            at,
            source_id,
            in_context: true,
            parts,
            content: None,
        });
    };
    let structured = !message.output.is_empty();
    if structured && role != Role::Assistant {
        return Err(MessageError::UserOutput);
    }
    let mut parts = Vec::new();
    for item in message.output {
        let part = item.into_part(failed_calls)?;
        if matches!(&part, MessagePart::Text { text, .. } | MessagePart::Thinking { thinking: text, .. } if text.is_empty())
        {
            continue;
        }
        if matches!(part, MessagePart::ToolResult { .. }) {
            if !parts.is_empty() {
                emit(records, Role::Assistant, std::mem::take(&mut parts));
            }
            emit(records, Role::Tool, vec![part]);
        } else {
            parts.push(part);
        }
    }
    if !parts.is_empty() {
        emit(records, Role::Assistant, parts);
    } else if records.len() == first {
        match message.content {
            Some(Value::String(text)) if !structured || !text.is_empty() => {
                emit(records, role, vec![text_part(text)])
            }
            None | Some(Value::String(_)) if structured => {}
            _ => return Err(MessageError::NonTextContent),
        }
    }
    Ok(())
}
