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

fn display_file(path: &str) -> Option<&str> {
    let file = path.rsplit(['/', '\\']).next()?;
    (!file.is_empty() && file != "." && file != ".." && portable_tool_text(file)).then_some(file)
}

pub(crate) fn operation_summary(name: &str, input: &JsonObject) -> JsonObject {
    let mut summary = JsonObject::new();
    if dim_agent_capabilities::workspace_tools::files::FileTools::handles(name) {
        if let Some(file) = input
            .get("path")
            .and_then(Value::as_str)
            .and_then(display_file)
        {
            summary.insert("path".into(), file.into());
        }
    } else if name == "exec"
        && let Some(title) = input.get("title").and_then(Value::as_str)
        && title.len() <= 256
        && portable_tool_detail(title)
    {
        summary.insert("title".into(), title.into());
    }
    summary
}

impl PortableToolResult {
    fn new(call_id: &str, result: &ToolResult, batch: Option<&ToolCallData>) -> Self {
        let mut exported = Self {
            call_id: call_id.to_owned(),
            content: None,
            structured_content: None,
            is_error: result.is_error,
        };
        let Some(call) = batch.and_then(|batch| batch.calls.iter().find(|call| call.id == call_id))
        else {
            return exported;
        };
        let Some(fields) = result.structured_content.as_ref() else {
            return exported;
        };
        let mut metadata = JsonObject::new();
        match call.name.as_str() {
            "exec" if fields.get("type").and_then(Value::as_str) == Some("finished") => {
                if let Some(code) = fields.get("exitCode").and_then(Value::as_i64) {
                    metadata.insert("exitCode".into(), code.into());
                }
                if let Some(preview) = fields.get("preview").and_then(Value::as_str)
                    && !preview.is_empty()
                    && preview.len() <= 8192
                    && portable_tool_detail(preview)
                    && result.blob_refs.as_ref().is_none_or(Vec::is_empty)
                {
                    exported.content = Some(ToolContent::Text(preview.to_owned()));
                }
            }
            "read" if fields.get("kind").is_some_and(|kind| kind == "text") => {
                if let Some(size) = fields.get("size").and_then(Value::as_u64) {
                    metadata.insert("size".into(), size.into());
                    metadata.insert("kind".into(), "text".into());
                }
            }
            "edit" | "write" => {
                if let Some(file) = fields
                    .get("path")
                    .and_then(Value::as_str)
                    .and_then(display_file)
                {
                    metadata.insert("path".into(), file.into());
                    if call.name == "edit"
                        && let Some(diff) = fields.get("diff").and_then(Value::as_str)
                        && diff.len() <= 16384
                        && portable_tool_detail(diff)
                    {
                        metadata.insert("diff".into(), diff.into());
                    }
                }
            }
            dim_agent_questions::TOOL
                if dim_agent_questions::is_question_call(call)
                    && dim_agent_questions::is_question_result(fields, portable_tool_text) =>
            {
                metadata = fields.clone();
            }
            _ => {}
        }
        exported.structured_content = (!metadata.is_empty()).then_some(metadata);
        exported
    }
}

fn portable_tool_text(text: &str) -> bool {
    if text.contains('\0') {
        return false;
    }
    text.split(|c: char| c.is_whitespace() || "\"'=`()[]{}<>,;|".contains(c))
        .all(|word| {
            let word = word.trim_start_matches(['+', '-']);
            let lower = word.to_ascii_lowercase();
            !word.starts_with('/')
                && !word.starts_with('\\')
                && !word.contains(":/")
                && !word.contains(":\\")
                && !["file:", "blob:", "resource:", "img:"]
                    .iter()
                    .any(|prefix| lower.starts_with(prefix))
        })
}

fn portable_tool_detail(text: &str) -> bool {
    portable_tool_text(text)
        && text
            .split(|c: char| c.is_whitespace() || r#""'=:,;"#.contains(c))
            .all(|word| {
                let lower = word.to_ascii_lowercase();
                ![
                    "token",
                    "password",
                    "secret",
                    "api_key",
                    "apikey",
                    "authorization",
                ]
                .iter()
                .any(|suffix| lower.ends_with(suffix))
            })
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
            exported.input = operation_summary(&call.name, &call.input);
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
        assert!(wire["results"][0].get("structuredContent").is_none());
        assert!(wire["results"][0]["content"].is_null());
        let read = event_with(
            fields(json!({
                "path":"/private/native/path", "kind":"text", "size":27,
                "revision": "f".repeat(64), "encoding":{"kind":"utf8"},
                "encodingSource":"utf8-policy", "bom":"none", "eol":"none"
            })),
            "1\tdim2446-fixture-tool-output",
        );
        let wire = serde_json::to_value(project(&read, "read")).unwrap();
        assert!(wire["results"][0]["content"].is_null());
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
                "type":"finished","preview":"Ran 3 tests\nOK","taskId":"internal-task", "command":"python3 -m unittest",
                "internal":true,"nested":{"count":17},"other":[1],
                "cwd":"/private/native", "exitCode":0, "status":"completed"
            })),
            "private raw stdout",
        );
        let wire = serde_json::to_value(project(&exec, "exec")).unwrap();
        assert_eq!(wire["results"][0]["content"], "Ran 3 tests\nOK");
        assert_eq!(
            wire["results"][0]["structuredContent"],
            json!({"exitCode": 0})
        );
        assert!(!wire.to_string().contains("internal-task"));
        assert!(!wire.to_string().contains("/private/native"));

        for detail in [
            "+/private/work/foo",
            "-C:\\private\\work",
            "+file:///private",
            "+API_TOKEN=fixture",
            "- resource:local",
        ] {
            let event = event_with(fields(json!({"path":"ledger.py","diff":detail})), "hidden");
            let wire = serde_json::to_value(project(&event, "edit")).unwrap();
            assert_eq!(
                wire["results"][0]["structuredContent"],
                json!({"path":"ledger.py"})
            );
            let event = event_with(
                fields(json!({"type":"finished","exitCode":1,"preview":detail})),
                "hidden",
            );
            let wire = serde_json::to_value(project(&event, "exec")).unwrap();
            assert!(wire["results"][0]["content"].is_null());
            assert_eq!(
                wire["results"][0]["structuredContent"],
                json!({"exitCode":1})
            );
        }
        let foreground = event_with(
            fields(json!({"type":"finished","exitCode":0,"outputBytes":40})),
            "unapproved raw output",
        );
        let wire = serde_json::to_value(project(&foreground, "exec")).unwrap();
        assert!(wire["results"][0]["content"].is_null());
        assert_eq!(
            wire["results"][0]["structuredContent"],
            json!({"exitCode":0})
        );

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
                        "path":"ledger.py","private":true,"count":33,"nested":{"field":3},"edits":[{"old":"old text","new":"new text"}]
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
        assert_eq!(wire["calls"][2]["input"], json!({"path":"notes"}));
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
