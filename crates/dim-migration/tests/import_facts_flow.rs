use dim_agent_types::{EventKind, InputMode, MessagePart, ToolContent};
use dim_migration::import::{
    ImportedSession, Record, Refusal, RefusalKind, Role, TRANSCRIPT_VERSION, facts,
};

fn text(value: &str) -> MessagePart {
    MessagePart::Text {
        provider_metadata: None,
        text: value.into(),
        start_time: None,
        end_time: None,
    }
}

fn thinking(value: &str) -> MessagePart {
    MessagePart::Thinking {
        provider_metadata: None,
        thinking: value.into(),
        start_time: None,
        end_time: None,
    }
}

fn call(id: &str, name: &str, input: serde_json::Value) -> MessagePart {
    MessagePart::ToolUse {
        provider_metadata: None,
        id: id.into(),
        name: name.into(),
        input: input.as_object().cloned().unwrap_or_default(),
        start_time: None,
    }
}

fn result(call_id: &str, content: &str) -> MessagePart {
    MessagePart::ToolResult {
        tool_use_id: call_id.into(),
        content: ToolContent::Text(content.into()),
        structured_content: None,
        is_error: Some(false),
    }
}

fn record(role: Role, at: u64, source_id: &str, parts: Vec<MessagePart>) -> Record {
    Record {
        role,
        at,
        source_id: source_id.into(),
        in_context: true,
        parts,
        content: None,
    }
}

fn events(session: &ImportedSession) -> Vec<dim_agent_types::AgentEvent> {
    facts(session)
        .unwrap()
        .into_iter()
        .map(|fact| fact.event)
        .collect()
}

fn transcript() -> ImportedSession {
    ImportedSession {
        version: TRANSCRIPT_VERSION,
        source: "openwebui".into(),
        source_id: "chat-1".into(),
        cwd: "/home/dennis/projekte/agents/openwebui-sessions".into(),
        title: Some("Imported chat".into()),
        model: None,
        provenance: None,
        records: vec![
            record(Role::User, 1_700_000_000_000, "m1", vec![text("hello")]),
            record(Role::Assistant, 1_700_000_001_000, "m2", vec![text("hi")]),
        ],
    }
}

#[test]
fn a_two_record_transcript_becomes_the_imported_history_sequence() {
    let events = events(&transcript());

    let kinds: Vec<&str> = events.iter().map(|event| event.kind.key()).collect();
    assert_eq!(
        kinds,
        vec![
            "import/imported",
            "input/message",
            "input/applied",
            "input/consumed",
            "step/text",
            "step/model-content",
            "step/model-output-end",
            "context/compact",
            "context/compaction-start",
            "context/compaction",
        ]
    );

    let sequences: Vec<u64> = events.iter().map(|event| event.sequence).collect();
    assert_eq!(sequences, (1..=events.len() as u64).collect::<Vec<_>>());
}

#[test]
fn each_record_keeps_its_own_timestamp_and_identity() {
    let events = events(&transcript());

    let user = &events[1];
    assert_eq!(user.create_at, 1_700_000_000_000);
    let EventKind::InputMessage(input) = &user.kind else {
        panic!("expected an input message, got {:?}", user.kind);
    };
    assert_eq!(input.mode, Some(InputMode::Append));
    let content = input.user.as_ref().unwrap().content.clone();
    assert!(matches!(&content[0], dim_agent_types::ContentBlock::Text { text } if text == "hello"));

    let assistant = &events[4];
    assert_eq!(assistant.create_at, 1_700_000_001_000);
    let EventKind::Text(text) = &assistant.kind else {
        panic!("expected text, got {:?}", assistant.kind);
    };
    assert_eq!(text.delta, "hi");

    let message = &events[5];
    let EventKind::ModelContent(content) = &message.kind else {
        panic!("expected model content, got {:?}", message.kind);
    };
    assert!(matches!(&content.content[0], MessagePart::Text { text, .. } if text == "hi"));
}

#[test]
fn provenance_names_the_source_and_the_transcript_version() {
    let events = events(&transcript());

    let EventKind::Extension(provenance) = &events[0].kind else {
        panic!("expected the provenance event, got {:?}", events[0].kind);
    };
    let document = serde_json::to_value(provenance).unwrap();
    let data = &document["data"];
    assert_eq!(data["source"], "openwebui");
    assert_eq!(data["sourceId"], "chat-1");
    assert_eq!(data["version"], 1);
}

#[test]
fn record_facts_carry_the_import_record_tag() {
    let events = events(&transcript());

    let tags = events[1].tags.as_ref().unwrap();
    assert!(tags.iter().any(|tag| tag == "import:openwebui"), "{tags:?}");
    assert!(tags.iter().any(|tag| tag == "import-record:m1"), "{tags:?}");
    let provenance = events[0].tags.as_ref().unwrap();
    assert!(
        provenance.iter().any(|tag| tag == "import:openwebui"),
        "{provenance:?}"
    );
    assert!(
        !provenance
            .iter()
            .any(|tag| tag.starts_with("import-record:")),
        "{provenance:?}"
    );
}

#[test]
fn a_record_outside_the_context_is_tagged_as_excluded() {
    let mut transcript = transcript();
    transcript.records[1].in_context = false;

    let events = events(&transcript);

    let tags = events[4].tags.as_ref().unwrap();
    assert!(
        tags.iter().any(|tag| tag == "openwebui:context-excluded"),
        "{tags:?}"
    );
}

#[test]
fn the_compaction_baseline_names_the_source() {
    let events = events(&transcript());

    let start = &events[8];
    let EventKind::ContextCompactionStart(start) = &start.kind else {
        panic!("expected a compaction start, got {:?}", start.kind);
    };
    assert_eq!(start.strategy, "openwebui");
    assert_eq!(start.through, 7);
}

#[test]
fn a_tool_call_and_its_result_pair_up_in_order() {
    let mut transcript = transcript();
    transcript.records = vec![
        record(Role::User, 1_700_000_000_000, "m1", vec![text("read a")]),
        record(
            Role::Assistant,
            1_700_000_001_000,
            "m2",
            vec![
                thinking("hmm"),
                text("let me look"),
                call("call-1", "read", serde_json::json!({"path": "a"})),
            ],
        ),
        record(
            Role::Tool,
            1_700_000_002_000,
            "m3",
            vec![result("call-1", "file a")],
        ),
    ];

    let events = events(&transcript);
    let kinds: Vec<&str> = events.iter().map(|event| event.kind.key()).collect();
    assert_eq!(
        kinds,
        vec![
            "import/imported",
            "input/message",
            "input/applied",
            "input/consumed",
            "step/thinking",
            "step/text",
            "step/tool-use-start",
            "step/tool-use",
            "step/model-content",
            "step/model-output-end",
            "step/tool-result",
            "context/compact",
            "context/compaction-start",
            "context/compaction",
        ]
    );

    let EventKind::ModelContent(content) = &events[8].kind else {
        panic!("expected model content, got {:?}", events[8].kind);
    };
    assert!(
        matches!(&content.content[0], MessagePart::Thinking { thinking, .. } if thinking == "hmm")
    );
    assert!(matches!(&content.content[2], MessagePart::ToolUse { id, .. } if id == "call-1"));

    let EventKind::ModelOutputEnd(end) = &events[9].kind else {
        panic!("expected model output end, got {:?}", events[9].kind);
    };
    assert!(matches!(
        end.outcome,
        dim_agent_types::ModelOutputOutcome::Completed {
            finish_reason: dim_agent_types::FinishReason::ToolUse
        }
    ));

    let EventKind::ToolResult(result) = &events[10].kind else {
        panic!("expected a tool result, got {:?}", events[10].kind);
    };
    assert_eq!(result.results.len(), 1);
    assert_eq!(result.results[0].call_id, "call-1");
    assert_eq!(result.turn_id, "import:m2");
}

#[test]
fn native_assistant_images_survive_in_model_content() {
    let mut transcript = transcript();
    let image = serde_json::from_value(serde_json::json!({"type":"image","source":{"type":"url","mediaType":"image/png","url":"https://example.test/image.png"}})).unwrap();
    transcript.records[1].parts.push(image);
    let facts = events(&transcript);
    let model = facts
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ModelContent(data) => Some(data),
            _ => None,
        })
        .unwrap();
    assert_eq!(model.content, transcript.records[1].parts);
}

#[test]
fn an_oversized_source_fact_names_its_record_before_publication() {
    let mut transcript = transcript();
    transcript.records[0].parts = vec![text(&"x".repeat(8 * 1024 * 1024))];
    let refusals = vec![Refusal {
        record: 0,
        kind: RefusalKind::OversizedRecord,
    }];
    assert_eq!(
        dim_migration::import::preview(&transcript)
            .unwrap()
            .refusals,
        refusals
    );
    assert_eq!(
        facts(&transcript),
        Err(dim_migration::import::ImportError::Refused { refusals })
    );
}

#[test]
fn a_tool_call_without_its_result_is_unfinished() {
    let mut transcript = transcript();
    transcript.records.push(record(
        Role::Assistant,
        1_700_000_002_000,
        "m3",
        vec![call("call-1", "read", serde_json::json!({}))],
    ));

    assert_eq!(
        facts(&transcript),
        Err(dim_migration::import::ImportError::Refused {
            refusals: vec![Refusal {
                record: 2,
                kind: RefusalKind::UnfinishedToolCall
            }]
        })
    );
}

#[test]
fn a_transcript_with_a_refused_record_produces_no_facts() {
    let mut transcript = transcript();
    transcript.records.push(record(
        Role::Tool,
        1_700_000_002_000,
        "m3",
        vec![result("missing", "x")],
    ));

    let Err(error) = facts(&transcript) else {
        panic!("expected a refusal");
    };
    assert_eq!(
        error,
        dim_migration::import::ImportError::Refused {
            refusals: vec![Refusal {
                record: 2,
                kind: RefusalKind::UnpairedToolResult
            }]
        }
    );
}

#[test]
fn a_call_id_may_be_used_again_once_its_result_settled() {
    let mut transcript = transcript();
    transcript.records = vec![
        record(
            Role::Assistant,
            1_700_000_000_000,
            "m1",
            vec![call("old-call", "read", serde_json::json!({}))],
        ),
        record(
            Role::Assistant,
            1_700_000_001_000,
            "m2",
            vec![call("other-call", "read", serde_json::json!({}))],
        ),
        record(
            Role::Tool,
            1_700_000_002_000,
            "m3",
            vec![result("other-call", "b")],
        ),
        record(
            Role::Tool,
            1_700_000_003_000,
            "m4",
            vec![result("old-call", "a")],
        ),
        record(
            Role::Assistant,
            1_700_000_004_000,
            "m5",
            vec![call("old-call", "read", serde_json::json!({}))],
        ),
        record(
            Role::Tool,
            1_700_000_005_000,
            "m6",
            vec![result("old-call", "a again")],
        ),
    ];

    let events = events(&transcript);
    let turns: Vec<&str> = events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ToolResult(data) => Some(data.turn_id.as_str()),
            _ => None,
        })
        .collect();

    assert_eq!(turns, vec!["import:m2", "import:m1", "import:m5"]);
}

#[test]
fn a_second_call_before_its_result_is_refused_by_preview_and_facts_alike() {
    let mut transcript = transcript();
    transcript.records = vec![
        record(
            Role::Assistant,
            1_700_000_000_000,
            "m1",
            vec![call("old-call", "read", serde_json::json!({}))],
        ),
        record(
            Role::Assistant,
            1_700_000_001_000,
            "m2",
            vec![call("old-call", "read", serde_json::json!({}))],
        ),
        record(
            Role::Tool,
            1_700_000_002_000,
            "m3",
            vec![result("old-call", "a")],
        ),
    ];

    let plan = dim_migration::import::preview(&transcript).unwrap();
    assert_eq!(
        plan.refusals,
        vec![dim_migration::import::Refusal {
            record: 1,
            kind: dim_migration::import::RefusalKind::DuplicateCallId,
        }]
    );
    assert_eq!(
        facts(&transcript),
        Err(dim_migration::import::ImportError::Refused {
            refusals: plan.refusals
        })
    );
}
