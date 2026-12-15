use dim_agent_runtime::{
    QueryComparison, QueryFilter, QueryOperand, QueryOutput, QueryPage, QuerySelect, QuerySpec,
    TimelineQuery, TimelineQueryReply, TimelineQueryScope,
};
use dim_agent_types::{
    AgentEvent, ContentBlock, EventKind, InputMessageData, InputMode, JsonObject, MessagePart,
    ToolCall, ToolCallData, ToolContent, ToolResult, TurnOutcome, markup::runtime_context,
};
use serde::Serialize;
use serde_json::Value;
use std::path::Path;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableQuestionNotice {
    session_id: String,
    branch_id: String,
    event_id: String,
    sequence: u64,
    #[serde(flatten)]
    fact: QuestionFact,
}

#[derive(Debug, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
enum QuestionFact {
    Requested {
        request_id: String,
        calls: Vec<ToolCall>,
    },
    Settled {
        request_id: String,
        call_event_id: String,
    },
}

impl PortableQuestionNotice {
    pub(crate) fn new(session_id: &str, branch_id: &str, event: &AgentEvent) -> Option<Self> {
        event.parent_call_id.as_ref()?;
        let fact = match &event.kind {
            EventKind::ToolCall(data) => {
                let calls: Vec<_> = data
                    .calls
                    .iter()
                    .filter(|call| dim_agent_questions::is_question_call(call))
                    .cloned()
                    .collect();
                if calls.is_empty() {
                    return None;
                }
                QuestionFact::Requested {
                    request_id: data.request_id.clone(),
                    calls,
                }
            }
            EventKind::ToolResult(data) => QuestionFact::Settled {
                request_id: data.request_id.clone(),
                call_event_id: data.call_event_id.clone()?,
            },
            _ => return None,
        };
        Some(Self {
            session_id: session_id.to_owned(),
            branch_id: branch_id.to_owned(),
            event_id: event.id.clone(),
            sequence: event.sequence,
            fact,
        })
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableEvent {
    pub id: String,
    pub sequence: u64,
    pub create_at: u64,
    #[serde(flatten)]
    pub fact: PortableFact,
}

#[derive(Debug, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum PortableFact {
    User {
        content: Vec<PortablePart>,
    },
    InputRemoved {
        input_id: String,
    },
    SteerInserted {
        input_id: String,
    },
    Text {
        request_id: String,
        delta: String,
    },
    Thinking {
        request_id: String,
        delta: String,
    },
    TurnStart {
        turn_id: String,
    },
    TurnEnd {
        turn_id: String,
        outcome: &'static str,
    },
    ToolCalls {
        request_id: String,
        calls: Vec<ToolCall>,
        dispatched: bool,
    },
    ToolStart {
        request_id: String,
        call_id: String,
        call_event_id: String,
    },
    ToolCompleted {
        request_id: String,
        result: PortableToolResult,
        call_event_id: String,
    },
    ToolResults {
        request_id: String,
        results: Vec<PortableToolResult>,
        #[serde(skip_serializing_if = "Option::is_none")]
        call_event_id: Option<String>,
    },
    Incomplete,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableToolResult {
    call_id: String,
    content: Option<ToolContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    structured_content: Option<JsonObject>,
    #[serde(skip_serializing_if = "Option::is_none")]
    is_error: Option<bool>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PortablePart {
    Text { text: String },
    Image,
    Attachment { name: String },
}

fn portable_fields(name: &str) -> Option<&'static [&'static str]> {
    Some(match name {
        "read" => &["path", "encoding"],
        "exec" => &["command", "title", "cwd"],
        "write" => &["path", "content"],
        "edit" => &["path"],
        "glob" | "grep" => &["pattern", "path", "glob"],
        "codemode" => &["code"],
        _ => return None,
    })
}

impl PortableToolResult {
    fn new(call_id: &str, result: &ToolResult, batch: Option<&ToolCallData>) -> Self {
        let call = batch.and_then(|batch| batch.calls.iter().find(|call| call.id == call_id));
        if !call.is_some_and(|call| {
            portable_fields(&call.name).is_some() || dim_agent_questions::is_question_call(call)
        }) {
            return Self {
                call_id: call_id.to_owned(),
                content: None,
                structured_content: None,
                is_error: result.is_error,
            };
        }
        let content_supported = match &result.content {
            ToolContent::Text(text) => portable_tool_text(text),
            ToolContent::Blocks(blocks) => blocks
                .iter()
                .all(|block| block.text().is_some_and(portable_tool_text)),
        };
        let content_supported = content_supported
            && !result
                .blob_refs
                .as_ref()
                .is_some_and(|blobs| !blobs.is_empty());
        let structured_content = match result.structured_content.as_ref() {
            Some(fields) if portable_tool_fields(fields, &[]) => Some(fields.clone()),
            Some(fields)
                if result.is_error == Some(true) && portable_tool_fields(fields, &["code"]) =>
            {
                Some(fields.clone())
            }
            Some(fields) if dim_agent_questions::is_question_result(fields, portable_tool_text) => {
                Some(fields.clone())
            }
            Some(fields) => safe_result_metadata(fields),
            None => None,
        };
        Self {
            call_id: call_id.to_owned(),
            content: content_supported.then(|| result.content.clone()),
            structured_content,
            is_error: result.is_error,
        }
    }
}

fn safe_result_metadata(fields: &JsonObject) -> Option<JsonObject> {
    if let Some(size) = fields.get("size").and_then(Value::as_u64)
        && fields.get("kind").is_none_or(|kind| kind == "text")
        && fields.get("revision").is_some()
        && fields.get("encoding").is_some()
    {
        return Some(JsonObject::from_iter([
            ("size".into(), Value::from(size)),
            ("kind".into(), Value::from("text")),
        ]));
    }
    if let Some(path) = fields.get("path").and_then(Value::as_str)
        && let Some(diff) = fields.get("diff").and_then(Value::as_str)
    {
        let file = Path::new(path).file_name()?.to_str()?;
        if !portable_tool_text(file) || file.contains('\\') {
            return None;
        }
        let mut display = JsonObject::from_iter([("path".into(), Value::from(file))]);
        if portable_tool_text(diff) {
            display.insert("diff".into(), Value::from(diff));
        }
        return Some(display);
    }
    fields
        .get("exitCode")
        .and_then(Value::as_i64)
        .map(|code| JsonObject::from_iter([("exitCode".into(), Value::from(code))]))
}

fn portable_tool_text(text: &str) -> bool {
    !text.contains('\0') && text.split(|c: char| c.is_whitespace() || "\"'=`()[]{}<>,;|".contains(c)).all(|word| {
        let bytes = word.as_bytes();
        !word.starts_with('/')
            && !word.starts_with("\\\\")
            && !["file:", "blob:", "resource:", "img:"].into_iter().any(|scheme| {
                word.get(..scheme.len()).is_some_and(|prefix| prefix.eq_ignore_ascii_case(scheme))
            })
            && !matches!(bytes, [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic())
    })
}

fn portable_tool_fields(object: &JsonObject, text_fields: &[&str]) -> bool {
    object
        .iter()
        .all(|(key, value)| portable_field(key, value, text_fields))
}

fn portable_field(key: &str, value: &Value, text_fields: &[&str]) -> bool {
    let field = key.replace('_', "").to_ascii_lowercase();
    !matches!(
        field.as_str(),
        "fileid"
            | "blobid"
            | "resourceid"
            | "resourceuri"
            | "imageid"
            | "attachmentid"
            | "absolutepath"
            | "outputpath"
    ) && !key.is_empty()
        && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && match value {
            Value::String(text) => text_fields.contains(&key) && portable_tool_text(text),
            Value::Array(values) => values.iter().all(portable_tool_value),
            Value::Object(object) => portable_tool_fields(object, &[]),
            _ => true,
        }
}

fn portable_tool_value(value: &Value) -> bool {
    match value {
        Value::String(_) => false,
        Value::Array(values) => values.iter().all(portable_tool_value),
        Value::Object(object) => portable_tool_fields(object, &[]),
        _ => true,
    }
}

fn project_tool_calls(request_id: &str, calls: &[ToolCall], dispatched: bool) -> PortableFact {
    let calls = calls
        .iter()
        .map(|call| {
            if dim_agent_questions::is_question_call(call) {
                return call.clone();
            }
            let mut exported = ToolCall {
                id: call.id.clone(),
                name: String::new(),
                input: JsonObject::new(),
            };
            if call.name == dim_agent_questions::TOOL || !portable_tool_text(&call.name) {
                return exported;
            }
            exported.name = call.name.clone();
            let Some(fields) = portable_fields(&call.name) else {
                return exported;
            };
            exported.input = if portable_tool_fields(&call.input, fields) {
                call.input.clone()
            } else {
                ["path", "title", "command"]
                    .into_iter()
                    .filter(|key| fields.contains(key))
                    .filter_map(|key| {
                        let value = call.input.get(key)?.as_str()?;
                        portable_tool_text(value).then(|| (key.into(), Value::from(value)))
                    })
                    .collect()
            };
            exported
        })
        .collect();
    PortableFact::ToolCalls {
        request_id: request_id.to_owned(),
        calls,
        dispatched,
    }
}

impl PortableEvent {
    pub async fn project<F, E>(
        event: &AgentEvent,
        read: impl FnOnce(TimelineQuery) -> F,
    ) -> Result<Option<Self>, E>
    where
        F: Future<Output = Result<TimelineQueryReply, E>>,
    {
        if event.parent_call_id.is_some() {
            return Ok(None);
        }
        let (id, request) = match &event.kind {
            EventKind::InputConsumed(data) => (&data.input_id, None),
            EventKind::ToolCompleted(data) => {
                (&data.call_event_id, Some((&data.request_id, &data.turn_id)))
            }
            EventKind::ToolResult(data) if let Some(id) = &data.call_event_id => {
                (id, Some((&data.request_id, &data.turn_id)))
            }
            _ => return Ok(Self::new(event, None)),
        };
        let original = read(TimelineQuery {
            scope: TimelineQueryScope::Chain,
            from: None,
            through: Some(event.sequence.saturating_sub(1)),
            include_publishing: false,
            query: QuerySpec {
                filter: Some(QueryFilter::Compare {
                    left: QueryOperand::Field { path: "id".into() },
                    comparison: QueryComparison::Eq,
                    right: QueryOperand::Value {
                        value: id.clone().into(),
                    },
                }),
                select: QuerySelect::Events,
                group_by: vec![],
                pick: None,
                order_by: vec![],
            },
            page: Some(QueryPage {
                limit: std::num::NonZeroU64::MIN,
                after: None,
            }),
        })
        .await?;
        let QueryOutput::Events { events } = original.result else {
            unreachable!("event lookup selects events")
        };
        if let Some((request, turn)) = request {
            let batch = events.first().and_then(|row| match &row.event.kind {
                EventKind::ToolCall(data)
                    if row.event.parent_call_id.is_none()
                        && &data.request_id == request
                        && &data.turn_id == turn =>
                {
                    Some(data)
                }
                _ => None,
            });
            return Ok(Self::new(event, batch));
        }
        let Some(input) = events.first().map(|row| &row.event) else {
            return Ok(Some(Self::incomplete(event)));
        };
        let EventKind::InputMessage(data) = &input.kind else {
            return Ok(Some(Self::incomplete(event)));
        };
        if data.effective_mode() == InputMode::Steer && data.user.is_some() {
            return Ok(Some(Self {
                id: event.id.clone(),
                sequence: event.sequence,
                create_at: event.create_at,
                fact: PortableFact::SteerInserted {
                    input_id: input.id.clone(),
                },
            }));
        }
        Ok(None)
    }

    pub fn incomplete(event: &AgentEvent) -> Self {
        Self {
            id: event.id.clone(),
            sequence: event.sequence,
            create_at: event.create_at,
            fact: PortableFact::Incomplete,
        }
    }

    fn user(input: &InputMessageData) -> Option<PortableFact> {
        let user = input
            .user
            .as_ref()
            .filter(|user| user.has_operator_content())?;
        let mut content = Vec::new();
        for (index, block) in user.content.iter().enumerate() {
            content.push(match block {
                ContentBlock::Text { text } if runtime_context(index, text) => continue,
                ContentBlock::Text { text } => PortablePart::Text { text: text.clone() },
                ContentBlock::Attachment { name, .. } => {
                    PortablePart::Attachment { name: name.clone() }
                }
                ContentBlock::Image { .. } => PortablePart::Image,
            });
        }
        Some(PortableFact::User { content })
    }

    fn new(event: &AgentEvent, batch: Option<&ToolCallData>) -> Option<Self> {
        let fact = match &event.kind {
            EventKind::InputMessage(input) => Self::user(input)?,
            EventKind::InputDeleted(input) => PortableFact::InputRemoved {
                input_id: input.input_id.clone(),
            },
            EventKind::Text(data) => PortableFact::Text {
                request_id: data.request_id.clone(),
                delta: data.delta.clone(),
            },
            EventKind::Thinking(data) => PortableFact::Thinking {
                request_id: data.request_id.clone(),
                delta: data.delta.clone(),
            },
            EventKind::TurnStart(data) => PortableFact::TurnStart {
                turn_id: data.turn_id.clone(),
            },
            EventKind::TurnEnd(data) => PortableFact::TurnEnd {
                turn_id: data.turn_id.clone(),
                outcome: match data.outcome {
                    TurnOutcome::Completed { .. } => "completed",
                    TurnOutcome::Failed { .. } => "failed",
                    TurnOutcome::Cancelled { .. } => "cancelled",
                },
            },
            EventKind::ToolUse(data) => {
                project_tool_calls(&data.request_id, std::slice::from_ref(&data.call), false)
            }
            EventKind::ToolCall(data) => project_tool_calls(&data.request_id, &data.calls, true),
            EventKind::ToolStart(data) => PortableFact::ToolStart {
                request_id: data.request_id.clone(),
                call_id: data.call_id.clone(),
                call_event_id: data.call_event_id.clone(),
            },
            EventKind::ToolCompleted(data) => PortableFact::ToolCompleted {
                request_id: data.request_id.clone(),
                result: PortableToolResult::new(&data.call_id, &data.result, batch),
                call_event_id: data.call_event_id.clone(),
            },
            EventKind::ToolResult(data) => PortableFact::ToolResults {
                request_id: data.request_id.clone(),
                results: data
                    .results
                    .iter()
                    .map(|call| PortableToolResult::new(&call.call_id, &call.result, batch))
                    .collect(),
                call_event_id: data.call_event_id.clone(),
            },
            EventKind::ModelContent(data) => {
                if data.content.iter().all(|part| {
                    matches!(
                        part,
                        MessagePart::Text { .. }
                            | MessagePart::Thinking { .. }
                            | MessagePart::ToolUse { .. }
                    )
                }) {
                    return None;
                }
                PortableFact::Incomplete
            }

            _ => return None,
        };
        Some(Self {
            id: event.id.clone(),
            sequence: event.sequence,
            create_at: event.create_at,
            fact,
        })
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableNotice {
    pub session_id: String,
    pub branch_id: String,
    pub event: PortableEvent,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableHistory {
    #[serde(flatten)]
    pub page: crate::tree_protocol::DisplayResult,
    pub history_source: HistorySource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution: Option<Execution>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Execution {
    Idle,
    Running,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HistorySource {
    LiveOwner,
    Persisted,
}

#[cfg(test)]
mod tests {
    use super::*;
    use dim_agent_types::{ToolCallResult, ToolResultData};
    use serde_json::json;

    #[test]
    fn portable_tool_result_excludes_native_payloads() {
        let event_with = |structured, text: &str| AgentEvent {
            id: "result".into(),
            sequence: 30,
            create_at: 10,
            tags: None,
            parent_call_id: None,
            kind: EventKind::ToolResult(ToolResultData {
                turn_id: "turn".into(),
                request_id: "request".into(),
                call_event_id: Some("batch".into()),
                results: vec![ToolCallResult {
                    call_id: "call".into(),
                    result: ToolResult {
                        content: ToolContent::Text(text.into()),
                        structured_content: Some(structured),
                        is_error: Some(false),
                        blob_refs: None,
                        background_task: None,
                        context_messages: None,
                        effects: None,
                    },
                }],
            }),
        };
        let fields = |value: serde_json::Value| value.as_object().unwrap().clone();
        let project = |event: &AgentEvent, name: &str| {
            PortableEvent::new(
                event,
                Some(&ToolCallData {
                    turn_id: "turn".into(),
                    request_id: "request".into(),
                    calls: vec![ToolCall {
                        id: "call".into(),
                        name: name.into(),
                        input: JsonObject::new(),
                    }],
                }),
            )
            .unwrap()
        };
        let unknown = event_with(fields(json!({"exitCode":0})), "ordinary text");
        for event in [
            project(&unknown, "custom"),
            PortableEvent::new(&unknown, None).unwrap(),
        ] {
            let wire = serde_json::to_value(event).unwrap();
            assert_eq!(
                wire["results"][0],
                json!({"callId":"call","content":null,"isError":false})
            );
        }
        let safe = project(&event_with(fields(json!({ "count": 4 })), "done"), "grep");
        let wire = serde_json::to_value(safe).unwrap();
        assert_eq!(wire["kind"], "tool_results");
        assert_eq!(wire["callEventId"], "batch");
        assert_eq!(wire["results"][0]["structuredContent"]["count"], 4);
        assert_eq!(wire["results"][0]["content"], "done");
        let read = event_with(
            fields(json!({
                "path":"/private/native/path", "kind":"text", "size":27,
                "revision": "f".repeat(64), "encoding":{"kind":"utf8"},
                "encodingSource":"utf8-policy", "bom":"none", "eol":"none"
            })),
            "1\tdim2446-fixture-tool-output",
        );
        let wire = serde_json::to_value(project(&read, "read")).unwrap();
        assert_eq!(
            wire["results"][0]["content"],
            "1\tdim2446-fixture-tool-output"
        );
        assert_eq!(
            wire["results"][0]["structuredContent"],
            json!({"kind":"text","size":27})
        );
        assert!(!wire.to_string().contains("/private/native/path"));
        for native in [
            event_with(
                fields(json!({ "nested": [{ "path": "/private/native" }] })),
                "done",
            ),
            event_with(fields(json!({ "fileId": "native-file" })), "done"),
            event_with(
                fields(json!({ "unfamiliar": { "handle": "opaque" } })),
                "done",
            ),
            event_with(fields(json!({ "nested": { "resource_id": 123 } })), "done"),
            event_with(fields(json!({})), r"Generated (`C:\private\native`)"),
            event_with(fields(json!({})), "Generated file:///private/native"),
        ] {
            let wire = serde_json::to_string(&project(&native, "read")).unwrap();
            assert!(wire.contains("tool_results"));
            assert!(!wire.contains("resource_id"));
            assert!(!wire.contains("opaque"));
            assert!(!wire.contains("private"));
            assert!(!wire.contains("fileId"));
        }

        let exec = event_with(
            fields(json!({
                "taskId":"internal-task", "command":"python3 -m unittest",
                "cwd":"/private/native", "exitCode":0, "status":"completed"
            })),
            "Ran 3 tests\nOK",
        );
        let wire = serde_json::to_value(project(&exec, "exec")).unwrap();
        assert_eq!(wire["results"][0]["content"], "Ran 3 tests\nOK");
        assert_eq!(
            wire["results"][0]["structuredContent"],
            json!({"exitCode": 0})
        );
        assert!(!wire.to_string().contains("internal-task"));
        assert!(!wire.to_string().contains("/private/native"));

        let edit = event_with(
            fields(json!({
                "path":"/private/native/ledger.py", "diff":"@@ -1 +1 @@\n- issued < through\n+ issued <= through",
                "replacementCount":1, "revision":"native-revision"
            })),
            "Edited /private/native/ledger.py",
        );
        let wire = serde_json::to_value(project(&edit, "edit")).unwrap();
        assert_eq!(wire["kind"], "tool_results");
        assert_eq!(wire["results"][0]["structuredContent"]["path"], "ledger.py");
        assert!(
            wire["results"][0]["structuredContent"]["diff"]
                .as_str()
                .unwrap()
                .contains("+ issued <= through")
        );
        assert!(!wire.to_string().contains("/private/native"));
        assert!(!wire.to_string().contains("native-revision"));

        let fact = project_tool_calls(
            "request",
            &[
                ToolCall {
                    id: "edit".into(),
                    name: "edit".into(),
                    input: fields(json!({
                        "path":"ledger.py", "edits":[{"old":"old text","new":"new text"}]
                    })),
                },
                ToolCall {
                    id: "exec".into(),
                    name: "exec".into(),
                    input: fields(json!({
                        "title":"Run tests", "command":"python3 /private/native/test.py"
                    })),
                },
                ToolCall {
                    id: "write".into(),
                    name: "write".into(),
                    input: fields(json!({"path":"/private/notes","content":"a".repeat(524288)})),
                },
                ToolCall {
                    id: "custom".into(),
                    name: "custom".into(),
                    input: fields(
                        json!({"title":"private", "count":42, "content":"ordinary text"}),
                    ),
                },
                ToolCall {
                    id: "invalid".into(),
                    name: dim_agent_questions::TOOL.into(),
                    input: fields(
                        json!({"questions":[{"header":"h".repeat(41),"question":"Pick","options":[{"label":"a"},{"label":"b"}]}]}),
                    ),
                },
            ],
            true,
        );
        let wire = serde_json::to_value(fact).unwrap();
        assert_eq!(wire["calls"][2]["input"], json!({}));
        assert_eq!(
            wire["calls"][3],
            json!({"id":"custom","name":"custom","input":{}})
        );
        assert_eq!(
            wire["calls"][4],
            json!({"id":"invalid","name":"","input":{}})
        );
        assert_eq!(wire["kind"], "tool_calls");
        assert_eq!(wire["calls"][0]["input"], json!({"path":"ledger.py"}));
        assert_eq!(wire["calls"][1]["input"], json!({"title":"Run tests"}));
    }
}
