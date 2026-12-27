use dim_agent_types::{MessagePart, ToolContent};
use dim_migration::import::{
    ImportError, ImportedSession, Record, Refusal, RefusalKind, Role, TRANSCRIPT_VERSION, preview,
};

pub fn text(value: &str) -> MessagePart {
    MessagePart::Text {
        provider_metadata: None,
        text: value.into(),
        start_time: None,
        end_time: None,
    }
}

pub fn call(id: &str, name: &str, input: serde_json::Value) -> MessagePart {
    MessagePart::ToolUse {
        provider_metadata: None,
        id: id.into(),
        name: name.into(),
        input: input.as_object().cloned().unwrap_or_default(),
        start_time: None,
    }
}

pub fn result(call_id: &str, content: &str) -> MessagePart {
    MessagePart::ToolResult {
        tool_use_id: call_id.into(),
        content: ToolContent::Text(content.into()),
        structured_content: None,
        is_error: Some(false),
    }
}

pub fn record(role: Role, source_id: &str, parts: Vec<MessagePart>) -> Record {
    Record {
        role,
        at: 1_700_000_000_000,
        source_id: source_id.into(),
        in_context: true,
        parts,
        content: None,
    }
}

pub fn session(records: Vec<Record>) -> ImportedSession {
    ImportedSession {
        version: TRANSCRIPT_VERSION,
        source: "openwebui".into(),
        source_id: "chat-1".into(),
        cwd: "/home/dennis/projekte/agents/openwebui-sessions".into(),
        title: Some("Imported chat".into()),
        model: None,
        provenance: None,
        records,
    }
}

#[test]
fn a_transcript_previews_its_records_in_order() {
    let plan = preview(&session(vec![
        record(Role::User, "m1", vec![text("hello")]),
        record(Role::Assistant, "m2", vec![text("hi")]),
    ]))
    .unwrap();

    assert_eq!(plan.records.len(), 2);
    assert_eq!(plan.records[0].source_id, "m1");
    assert_eq!(plan.records[1].source_id, "m2");
    assert_eq!(plan.title.as_deref(), Some("Imported chat"));
    assert!(plan.refusals.is_empty());
}

#[test]
fn a_tool_result_without_its_call_is_refused() {
    let plan = preview(&session(vec![
        record(
            Role::Assistant,
            "m1",
            vec![call("call-1", "read", serde_json::json!({}))],
        ),
        record(Role::Tool, "m2", vec![result("call-2", "done")]),
    ]))
    .unwrap();

    assert_eq!(
        plan.refusals,
        vec![
            Refusal {
                record: 0,
                kind: RefusalKind::UnfinishedToolCall
            },
            Refusal {
                record: 1,
                kind: RefusalKind::UnpairedToolResult,
            }
        ]
    );
}

#[test]
fn a_call_id_used_twice_is_refused() {
    let plan = preview(&session(vec![
        record(
            Role::Assistant,
            "m1",
            vec![call("call-1", "read", serde_json::json!({}))],
        ),
        record(
            Role::Assistant,
            "m2",
            vec![call("call-1", "read", serde_json::json!({}))],
        ),
    ]))
    .unwrap();

    assert_eq!(
        plan.refusals,
        vec![
            Refusal {
                record: 0,
                kind: RefusalKind::UnfinishedToolCall
            },
            Refusal {
                record: 1,
                kind: RefusalKind::DuplicateCallId,
            }
        ]
    );
}

#[test]
fn an_unsupported_transcript_version_is_refused() {
    let mut transcript = session(Vec::new());
    transcript.version = 2;

    assert_eq!(
        preview(&transcript),
        Err(ImportError::UnsupportedVersion { found: 2 })
    );
}
