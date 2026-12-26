use dim_agent_types::{
    ContextCompactionResult, EventKind, ImageSourceType, MessageContent, Role, ToolContent,
    ToolContentBlock,
};
use dim_migration::import::{ImportError, RefusalKind, facts, preview};
use dim_migration::openwebui::{MessageError, ParseError, SOURCE, parse_export};
use serde_json::{Value, json};

const ORDERED: &str = include_str!("fixtures/openwebui/ordered.json");
const MEDIA: &str = include_str!("fixtures/openwebui/media.json");
const RESOLVED: &str = include_str!("fixtures/openwebui/provider-function.json");
const BATCH: &str = include_str!("fixtures/openwebui/provider-batch.json");
const WORKSPACE: &str = "/caller-supplied/workspace";

#[test]
fn two_tool_rounds_reach_facts_and_continuation_in_source_order() {
    let mut sessions = parse_export(ORDERED, WORKSPACE).unwrap();
    assert_eq!(sessions.len(), 1);
    let session = sessions.pop().unwrap();
    assert_eq!(session.source, SOURCE);
    assert_eq!(session.source_id, "chat-1");
    assert_eq!(session.title.as_deref(), Some("Reiskocher"));
    assert_eq!(session.cwd, WORKSPACE);
    let plan = preview(&session).unwrap();
    assert!(plan.refusals.is_empty());
    assert_eq!(plan.session, session);
    assert_eq!(session.records.first().unwrap().at, 1_700_000_000_000);
    assert_eq!(session.records.last().unwrap().at, 1_700_000_002_000);
    let events = facts(&session).unwrap();
    assert_eq!(events[0].event.kind.key(), "import/imported");
    let mut replay = Vec::new();
    for fact in &events {
        match &fact.event.kind {
            EventKind::Thinking(data) => replay.push(json!(["thinking", data.delta])),
            EventKind::Text(data) => replay.push(json!(["text", data.delta])),
            EventKind::ToolUse(data) => replay.push(json!([
                "call",
                data.call.id,
                data.call.name,
                data.call.input,
                data.turn_id
            ])),
            EventKind::ToolResult(data) => {
                for result in &data.results {
                    replay.push(json!([
                        "result",
                        result.call_id,
                        result.result.content,
                        result.result.is_error,
                        data.turn_id
                    ]));
                }
            }
            _ => continue,
        }
        assert_eq!(fact.event.create_at, 1_700_000_001_000);
    }
    assert_eq!(
        replay,
        [
            json!(["thinking", "Erst nachsehen."]),
            json!(["call", "lookup", "lookup", {"grain":"rice"}, "import:m2"]),
            json!(["result", "lookup", "Gefunden.", false, "import:m2"]),
            json!(["text", "Noch ein Schritt."]),
            json!(["call", "measure", "measure", {"unit":"g"}, "import:m2#2"]),
            json!(["result", "measure", "Kein Messwert.", true, "import:m2#2"]),
            json!(["text", "Kommt drauf an."]),
        ]
    );
    let EventKind::ContextCompaction(cut) = &events.last().unwrap().event.kind else {
        panic!("missing context baseline")
    };
    let ContextCompactionResult::Completed { replacement, .. } = &cut.outcome else {
        panic!("missing imported context")
    };
    let roles: Vec<_> = replacement[1..].iter().map(|m| m.role).collect();
    assert_eq!(
        roles,
        [
            Role::User,
            Role::Assistant,
            Role::ToolResult,
            Role::Assistant,
            Role::ToolResult,
            Role::Assistant,
            Role::User
        ]
    );
    for (message, record) in replacement[1..].iter().zip(&session.records) {
        assert_eq!(message.content, MessageContent::Parts(record.parts.clone()));
    }
    let serialized = serde_json::to_string(replacement).unwrap();
    for absent in [
        "Display-only aggregate",
        "display-only citation",
        "Discarded alternative",
        "Raw provider trace.",
    ] {
        assert!(!serialized.contains(absent));
    }
}

#[test]
fn typed_tool_images_errors_and_interpreter_text_reach_the_native_facts() {
    let session = parse_export(MEDIA, WORKSPACE).unwrap().remove(0);
    let events = facts(&session).unwrap();
    let result = events
        .iter()
        .find_map(|f| match &f.event.kind {
            EventKind::ToolResult(data) => Some(&data.results[0]),
            _ => None,
        })
        .unwrap();
    assert_eq!(result.call_id, "thumbnail");
    assert_eq!(result.result.is_error, Some(true));
    let ToolContent::Blocks(blocks) = &result.result.content else {
        panic!("missing tool image")
    };
    let [
        ToolContentBlock::Text { text: before },
        ToolContentBlock::Image { source },
        ToolContentBlock::Text { text: after },
    ] = &blocks[..]
    else {
        panic!("missing mixed tool content")
    };
    assert_eq!(
        (before.as_str(), after.as_str()),
        ("Sample at rejection time", "End of sample")
    );
    assert_eq!(source.source_type, ImageSourceType::Base64);
    assert_eq!(source.media_type, "image/png");
    assert_eq!(
        source.data.as_deref(),
        Some(
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNQcGgAAAFkAOHHE8n2AAAAAElFTkSuQmCC"
        )
    );
    let texts: Vec<_> = events
        .iter()
        .filter_map(|f| match &f.event.kind {
            EventKind::Text(data) => Some(data.delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        texts,
        [
            "<code_interpreter>\nprint(2 + 2)\n</code_interpreter>\n<code_interpreter_output>\n4\n</code_interpreter_output>",
            "The answer is four."
        ]
    );
}

#[test]
fn lossy_inputs_identify_the_chat_message_and_reason_before_facts_exist() {
    let unsettled = |status: &str| MessageError::UnsettledStatus {
        call: "thumbnail".into(),
        status: status.into(),
    };
    for (pointer, bad, reason) in [
        (
            "/output/0/status",
            json!("in_progress"),
            unsettled("in_progress"),
        ),
        (
            "/output/1/status",
            json!("incomplete"),
            unsettled("incomplete"),
        ),
        (
            "/output/0/arguments",
            json!("{missing"),
            MessageError::InvalidArguments("thumbnail".into()),
        ),
        (
            "/output/0/arguments",
            json!("[]"),
            MessageError::InvalidArguments("thumbnail".into()),
        ),
        (
            "/output/1/output/1/image_url",
            json!("/api/v1/files/example/content"),
            MessageError::ImageReference,
        ),
        (
            "/output/1/output/1/image_url",
            json!("data:image/png;base64,%%%"),
            MessageError::ImageData,
        ),
        (
            "/output/2/output",
            json!({"files": ["plot.png"]}),
            MessageError::InterpreterOutput,
        ),
        ("/timestamp", Value::Null, MessageError::MissingTimestamp),
        (
            "/timestamp",
            json!(u64::MAX),
            MessageError::TimestampOverflow,
        ),
        (
            "/parentId",
            json!("missing"),
            MessageError::BrokenChain("missing".into()),
        ),
        ("/parentId", json!("answer"), MessageError::Cycle),
    ] {
        let mut export: Value = serde_json::from_str(MEDIA).unwrap();
        *export[0]["chat"]["history"]["messages"]["answer"]
            .pointer_mut(pointer)
            .unwrap() = bad;
        assert_eq!(
            parse_export(&export.to_string(), WORKSPACE).unwrap_err(),
            ParseError::InvalidMessage {
                chat: "media-chat".into(),
                message: "answer".into(),
                reason
            },
            "{pointer}"
        );
    }
}

#[test]
fn a_terminal_call_with_no_recorded_result_is_refused_by_session_import() {
    let mut export: Value = serde_json::from_str(MEDIA).unwrap();
    export[0]["chat"]["history"]["messages"]["answer"]["output"]
        .as_array_mut()
        .unwrap()
        .truncate(1);
    let session = parse_export(&export.to_string(), WORKSPACE)
        .unwrap()
        .remove(0);
    let plan = preview(&session).unwrap();
    assert_eq!(plan.refusals.len(), 1);
    let refusal = &plan.refusals[0];
    assert_eq!(refusal.kind, RefusalKind::UnfinishedToolCall);
    assert_eq!(session.records[refusal.record].source_id, "answer");
    assert_eq!(
        facts(&session).unwrap_err(),
        ImportError::Refused {
            refusals: plan.refusals
        }
    );
}

#[test]
fn an_export_without_a_resolvable_active_message_is_refused() {
    let export = r#"[{"id":"c","chat":{"history":{"messages":{}}}}]"#;
    assert_eq!(
        parse_export(export, WORKSPACE).unwrap_err(),
        ParseError::NoActiveMessage("c".into())
    );
    let export = r#"[{"id":"c","chat":{"history":{"currentId":"missing","messages":{}}}}]"#;
    assert_eq!(
        parse_export(export, WORKSPACE).unwrap_err(),
        ParseError::UnknownActiveMessage {
            chat: "c".into(),
            message: "missing".into()
        }
    );
}

#[test]
fn resolved_provider_call_and_result_reach_facts_and_continuation() {
    let session = parse_export(RESOLVED, WORKSPACE).unwrap().remove(0);
    let argument = json!({"tool":"lookup_shelf", "args":{"query":"card"}});
    let events = facts(&session).unwrap();
    let replay: Vec<_> = events
        .iter()
        .filter_map(|fact| match &fact.event.kind {
            EventKind::ToolUse(data) => Some(json!([
                data.turn_id,
                data.call.id,
                data.call.name,
                data.call.input
            ])),
            EventKind::ToolResult(data) => Some(json!([
                data.turn_id,
                data.results[0].call_id,
                data.results[0].result.content
            ])),
            EventKind::Text(data) => Some(json!(data.delta)),
            _ => None,
        })
        .collect();
    assert_eq!(
        replay,
        [
            json!(["import:reply%231", "original-id", "dispatch_tool", argument]),
            json!(["import:reply%231", "original-id", "Shelf B"])
        ]
    );
    let EventKind::ContextCompaction(cut) = &events.last().unwrap().event.kind else {
        panic!("missing baseline")
    };
    let ContextCompactionResult::Completed { replacement, .. } = &cut.outcome else {
        panic!("missing continuation")
    };
    assert_eq!(
        serde_json::to_value(&replacement[2..]).unwrap(),
        json!([
            {"role":"assistant", "content":[{"type":"tool_use","id":"original-id","name":"dispatch_tool","input":argument}]},
            {"role":"tool_result", "content":[{"type":"tool_result","tool_use_id":"original-id","content":"Shelf B","is_error":false}]}
        ])
    );
}

#[test]
fn a_provider_batch_with_paired_child_results_is_refused_before_facts_or_context() {
    assert_eq!(
        parse_export(BATCH, WORKSPACE).unwrap_err(),
        ParseError::InvalidMessage {
            chat: "batch-chat".into(),
            message: "reply".into(),
            reason: MessageError::ProviderBatch("batch-id".into()),
        }
    );
}

#[test]
fn a_failed_call_with_an_explicitly_successful_result_is_refused() {
    let mut export: Value = serde_json::from_str(RESOLVED).unwrap();
    export[0]["chat"]["history"]["messages"]["reply#1"]["output"][0]["status"] = json!("failed");
    assert_eq!(
        parse_export(&export.to_string(), WORKSPACE).unwrap_err(),
        ParseError::InvalidMessage {
            chat: "provider-chat".into(),
            message: "reply#1".into(),
            reason: MessageError::ContradictoryStatus("original-id".into()),
        }
    );
}

#[test]
fn an_unknown_active_output_item_is_refused() {
    let mut export: Value = serde_json::from_str(RESOLVED).unwrap();
    export[0]["chat"]["history"]["messages"]["reply#1"]["output"][0]["type"] =
        json!("open_webui:unmapped");
    assert!(matches!(
        parse_export(&export.to_string(), WORKSPACE),
        Err(ParseError::InvalidMessage {
            reason: MessageError::InvalidFormat(_),
            ..
        })
    ));
}

#[test]
fn empty_structured_output_replays_the_plain_answer() {
    let mut export: Value = serde_json::from_str(RESOLVED).unwrap();
    let answer = &mut export[0]["chat"]["history"]["messages"]["reply#1"];
    answer["output"] = json!([{"type":"message","content":[]}]);
    answer["content"] = json!("Text-only fallback");
    let session = parse_export(&export.to_string(), WORKSPACE)
        .unwrap()
        .remove(0);
    let events = facts(&session).unwrap();
    assert!(events.iter().any(
        |f| matches!(&f.event.kind, EventKind::Text(data) if data.delta == "Text-only fallback")
    ));
}

#[test]
fn an_export_that_is_not_json_is_refused() {
    assert!(matches!(
        parse_export("nope", WORKSPACE).unwrap_err(),
        ParseError::InvalidJson(_)
    ));
}
