use dim_agent_types::*;
use dim_import::{
    MAX_PORTABLE_ARCHIVE_BYTES, MAX_PORTABLE_EVENT_BYTES, PORTABLE_ARCHIVE_VERSION,
    PortableArchiveError, PortableExportMetadata, PortableSessionArchive, build_portable_archive,
    build_portable_archive_from_chain, portable_import_facts_at, sanitize_portable_events,
    validate_portable_archive,
};
use serde_json::{Map, json};
use std::sync::Arc;

fn event(id: &str, sequence: u64, kind: EventKind) -> AgentEvent {
    AgentEvent {
        id: id.into(),
        sequence,
        create_at: 1_700_000_000_000 + sequence,
        tags: None,
        parent_call_id: None,
        kind,
    }
}

fn minimal_turn_with_tool_and_approval() -> Vec<AgentEvent> {
    let call = ToolCall {
        id: "call-1".into(),
        name: "shell".into(),
        input: [("cmd".into(), json!("echo ok"))].into_iter().collect(),
    };
    let result = ToolResult {
        content: ToolContent::Text("ok".into()),
        structured_content: None,
        is_error: Some(false),
        blob_refs: None,
        background_task: None,
        context_messages: None,
        effects: None,
    };
    vec![
        event(
            "ev-1",
            1,
            EventKind::InputMessage(InputMessageData::text("run echo", Some(InputMode::Queue))),
        ),
        event(
            "ev-2",
            2,
            EventKind::InputApplied(InputAppliedData {
                input_id: "ev-1".into(),
                mode: Some(InputMode::Queue),
            }),
        ),
        event(
            "ev-3",
            3,
            EventKind::TurnStart(TurnStartData {
                turn_id: "turn-1".into(),
            }),
        ),
        event(
            "ev-4",
            4,
            EventKind::InputConsumed(InputConsumedData {
                input_id: "ev-1".into(),
            }),
        ),
        event(
            "ev-5",
            5,
            EventKind::ModelStart(ModelStartData {
                turn_id: "turn-1".into(),
                request_id: "req-1".into(),
            }),
        ),
        event(
            "ev-6",
            6,
            EventKind::ToolUseStart(ToolUseStartData {
                turn_id: "turn-1".into(),
                request_id: "req-1".into(),
                call_id: "call-1".into(),
                name: "shell".into(),
            }),
        ),
        event(
            "ev-7",
            7,
            EventKind::ToolUse(ToolUseData {
                turn_id: "turn-1".into(),
                request_id: "req-1".into(),
                call: call.clone(),
            }),
        ),
        event(
            "ev-8",
            8,
            EventKind::ModelContent(ModelContentData {
                turn_id: "turn-1".into(),
                request_id: "req-1".into(),
                content: vec![MessagePart::ToolUse {
                    provider_metadata: None,
                    id: "call-1".into(),
                    name: "shell".into(),
                    input: call.input.clone(),
                    start_time: None,
                }],
                response_output: None,
            }),
        ),
        event(
            "ev-9",
            9,
            EventKind::ModelOutputEnd(ModelOutputEndData {
                turn_id: "turn-1".into(),
                request_id: "req-1".into(),
                outcome: ModelOutputOutcome::Completed {
                    finish_reason: FinishReason::ToolUse,
                },
            }),
        ),
        event(
            "ev-10",
            10,
            EventKind::ToolCall(ToolCallData {
                turn_id: "turn-1".into(),
                request_id: "req-1".into(),
                calls: vec![call.clone()],
            }),
        ),
        event(
            "ev-11",
            11,
            EventKind::ToolStart(ToolStartData {
                turn_id: "turn-1".into(),
                request_id: "req-1".into(),
                call_event_id: "ev-10".into(),
                call_id: "call-1".into(),
            }),
        ),
        event(
            "ev-12",
            12,
            EventKind::ApprovalRequest(ApprovalRequestData {
                approval_id: "apr-1".into(),
                source: BranchSource::Tool {
                    turn_id: "turn-1".into(),
                    request_id: "req-1".into(),
                    call_id: "call-1".into(),
                },
                call: ApprovalCallData {
                    name: "shell".into(),
                    input: call.input,
                },
                reason: "run shell".into(),
                env: None,
                review: None,
                review_fallback: None,
                unsandboxed: false,
            }),
        ),
        event(
            "ev-13",
            13,
            EventKind::ApprovalRespond(ApprovalRespondData {
                approval_id: "apr-1".into(),
                decision: ApprovalDecision::Allow,
                reason: None,
            }),
        ),
        event(
            "ev-14",
            14,
            EventKind::ToolCompleted(ToolCompletedData {
                turn_id: "turn-1".into(),
                request_id: "req-1".into(),
                call_id: "call-1".into(),
                result: result.clone(),
                call_event_id: "ev-10".into(),
            }),
        ),
        event(
            "ev-15",
            15,
            EventKind::ToolResult(ToolResultData {
                turn_id: "turn-1".into(),
                request_id: "req-1".into(),
                call_event_id: Some("ev-10".into()),
                results: vec![ToolCallResult {
                    call_id: "call-1".into(),
                    result,
                }],
            }),
        ),
        event(
            "ev-16",
            16,
            EventKind::ModelStart(ModelStartData {
                turn_id: "turn-1".into(),
                request_id: "req-2".into(),
            }),
        ),
        event(
            "ev-17",
            17,
            EventKind::Text(TextData {
                turn_id: "turn-1".into(),
                request_id: "req-2".into(),
                delta: "Done.".into(),
            }),
        ),
        event(
            "ev-18",
            18,
            EventKind::ModelContent(ModelContentData {
                turn_id: "turn-1".into(),
                request_id: "req-2".into(),
                content: vec![MessagePart::Text {
                    provider_metadata: None,
                    text: "Done.".into(),
                    start_time: None,
                    end_time: None,
                }],
                response_output: None,
            }),
        ),
        event(
            "ev-19",
            19,
            EventKind::ModelOutputEnd(ModelOutputEndData {
                turn_id: "turn-1".into(),
                request_id: "req-2".into(),
                outcome: ModelOutputOutcome::Completed {
                    finish_reason: FinishReason::EndTurn,
                },
            }),
        ),
        event(
            "ev-20",
            20,
            EventKind::TurnEnd(TurnEndData {
                turn_id: "turn-1".into(),
                outcome: TurnOutcome::Completed {
                    reason: "done".into(),
                },
            }),
        ),
    ]
}

#[test]
fn round_trip_json_and_facts_preserve_canonical_events_and_append_provenance() {
    let events = minimal_turn_with_tool_and_approval();
    let archive = build_portable_archive(
        &events,
        PortableExportMetadata {
            title: Some("Sample Title".into()),
            source_session_id: Some("sess-src".into()),
            source_branch_id: Some("main".into()),
            cut_seq: Some(20),
            exported_at_ms: Some(1_700_000_001_000),
        },
    );
    assert_eq!(archive.format_version, PORTABLE_ARCHIVE_VERSION);
    assert_eq!(archive.events, events);

    let wire = archive.to_json_string().unwrap();
    let parsed = PortableSessionArchive::from_json_str(&wire).unwrap();
    assert_eq!(parsed, archive);

    let facts = portable_import_facts_at(&parsed, 1_700_000_002_000).unwrap();
    assert_eq!(facts.len(), events.len() + 1);
    for (fact, expected) in facts.iter().zip(&events) {
        assert_eq!(&fact.event, expected);
        assert_eq!(fact.batch_end, expected.sequence);
    }
    let provenance = facts.last().unwrap();
    assert_eq!(provenance.event.sequence, 21);
    assert_eq!(provenance.batch_end, 21);
    match &provenance.event.kind {
        EventKind::Extension(ext) => {
            assert_eq!(ext.key(), "import/imported");
            assert_eq!(ext.data()["formatVersion"], json!(1));
            assert_eq!(ext.data()["source"], json!("portable-archive"));
            assert_eq!(ext.data()["sourceSessionId"], json!("sess-src"));
            assert_eq!(ext.data()["sourceBranchId"], json!("main"));
            assert_eq!(ext.data()["cutSeq"], json!(20));
            assert_eq!(ext.data()["importedEventCount"], json!(20));
        }
        other => panic!("expected import/imported extension, got {other:?}"),
    }
}

#[test]
fn unknown_fields_are_rejected_on_deserialization() {
    let raw = json!({
        "formatVersion": 1,
        "workspaceId": "ws-forbidden",
        "events": []
    });
    let err = PortableSessionArchive::from_json_str(&raw.to_string()).unwrap_err();
    assert!(matches!(err, PortableArchiveError::Encoding(_)));
}

#[test]
fn bad_format_version_and_non_contiguous_sequences_are_rejected() {
    let bad_version = PortableSessionArchive {
        format_version: 2,
        title: None,
        source_session_id: None,
        source_branch_id: None,
        cut_seq: None,
        exported_at_ms: None,
        events: Vec::new(),
    };
    assert_eq!(
        validate_portable_archive(&bad_version),
        Err(PortableArchiveError::UnsupportedFormatVersion { found: 2 })
    );

    let mut events = minimal_turn_with_tool_and_approval();
    events[2].sequence = 42;
    let gap = PortableSessionArchive {
        format_version: 1,
        title: None,
        source_session_id: None,
        source_branch_id: None,
        cut_seq: None,
        exported_at_ms: None,
        events,
    };
    assert_eq!(
        validate_portable_archive(&gap),
        Err(PortableArchiveError::NonContiguousSequence {
            index: 2,
            expected: 3,
            found: 42,
        })
    );
}

#[test]
fn oversized_event_above_8_mib_is_rejected() {
    let huge = "a".repeat(MAX_PORTABLE_EVENT_BYTES + 1024);
    let archive = PortableSessionArchive {
        format_version: 1,
        title: None,
        source_session_id: None,
        source_branch_id: None,
        cut_seq: None,
        exported_at_ms: None,
        events: vec![event(
            "huge-1",
            1,
            EventKind::InputMessage(InputMessageData::text(huge, Some(InputMode::Append))),
        )],
    };
    let err = validate_portable_archive(&archive).unwrap_err();
    assert!(matches!(
        err,
        PortableArchiveError::OversizedEvent {
            index: 0,
            limit,
            ..
        } if limit == MAX_PORTABLE_EVENT_BYTES
    ));
}

#[test]
fn authority_overrides_and_runtime_handles_are_stripped_on_export_and_rejected_on_import() {
    let mut extensions = Map::new();
    extensions.insert("apiKey".into(), json!("sk-secret"));
    extensions.insert("customNote".into(), json!("ok"));

    let dirty_metadata = RequestMetadata {
        session_id: Some("sess-runtime".into()),
        run_id: Some("run-runtime".into()),
        trace_id: Some("trace-runtime".into()),
        agent_id: Some("agent-runtime".into()),
        startup: Some(ModelStartup {
            connection: Some(StartupConnectionSource {
                id: "conn-1".into(),
                api_format: ModelProtocol::OpenaiResponses,
                base_url: "https://example.invalid".into(),
                auth: StartupAuth::ApiKey,
                header_names: vec!["Authorization".into()],
            }),
            auto_compact_window: Some(128_000),
            auto_compact_window_explicit: false,
        }),
        extensions,
        ..RequestMetadata::default()
    };

    let permission_event = event(
        "perm-1",
        1,
        EventKind::PermissionChanged(PermissionChangedData {
            policy: PermissionPolicy {
                preset: PermissionPreset::FullAccess,
                allowed_tools: vec![],
                disallowed_tools: vec![],
            },
        }),
    );
    let host_cfg_event = event(
        "hc-1",
        2,
        EventKind::Extension(
            ExtensionEvent::new("host-config", "updated", json!({"tools": ["shell"]})).unwrap(),
        ),
    );
    let configured_event = event(
        "cfg-1",
        3,
        EventKind::ContextConfigured(ContextConfiguredData {
            timeline: "child-branch".into(),
            revision: "rev-1".into(),
            previous: None,
            prompt: Some(PromptReference {
                timeline: "child-branch".into(),
                revision: "p-1".into(),
            }),
            settings: Box::new(ModelConfiguration {
                provider_id: "mock".into(),
                model_id: "m1".into(),
                capability_snapshot: None,
                tools: None,
                tool_sources: vec![],
                config: None,
                metadata: Some(dirty_metadata.clone()),
            }),
            system: None,
            system_source: None,
        }),
    );

    let raw_perm_archive = PortableSessionArchive {
        format_version: 1,
        title: None,
        source_session_id: None,
        source_branch_id: None,
        cut_seq: None,
        exported_at_ms: None,
        events: vec![permission_event.clone()],
    };
    let err = validate_portable_archive(&raw_perm_archive).unwrap_err();
    assert!(err.is_authority_override());

    let raw_host_cfg = PortableSessionArchive {
        format_version: 1,
        title: None,
        source_session_id: None,
        source_branch_id: None,
        cut_seq: None,
        exported_at_ms: None,
        events: vec![event("hc-1", 1, host_cfg_event.kind.clone())],
    };
    assert!(
        validate_portable_archive(&raw_host_cfg)
            .unwrap_err()
            .is_authority_override()
    );

    let mut dirty_cfg = configured_event.clone();
    dirty_cfg.sequence = 1;
    let raw_dirty = PortableSessionArchive {
        format_version: 1,
        title: None,
        source_session_id: None,
        source_branch_id: None,
        cut_seq: None,
        exported_at_ms: None,
        events: vec![dirty_cfg],
    };
    assert!(matches!(
        validate_portable_archive(&raw_dirty),
        Err(PortableArchiveError::ForbiddenRuntimeState { .. })
    ));

    let sanitized = build_portable_archive_from_chain(
        &[
            ("main".into(), permission_event),
            ("main".into(), host_cfg_event),
            ("child-branch".into(), configured_event),
        ],
        PortableExportMetadata::default(),
    );
    assert_eq!(sanitized.events.len(), 1);
    assert_eq!(sanitized.events[0].sequence, 1);
    match &sanitized.events[0].kind {
        EventKind::ContextConfigured(cfg) => {
            assert_eq!(cfg.timeline, ROOT_BRANCH_ID);
            assert_eq!(cfg.prompt.as_ref().unwrap().timeline, ROOT_BRANCH_ID);
            let meta = cfg.settings.metadata.as_ref().unwrap();
            assert!(meta.session_id.is_none());
            assert!(meta.run_id.is_none());
            assert!(meta.trace_id.is_none());
            assert!(meta.agent_id.is_none());
            assert!(meta.startup.as_ref().unwrap().connection.is_none());
            assert_eq!(
                meta.startup.as_ref().unwrap().auto_compact_window,
                Some(128_000)
            );
            assert!(!meta.extensions.contains_key("apiKey"));
            assert_eq!(meta.extensions.get("customNote"), Some(&json!("ok")));
        }
        other => panic!("expected ContextConfigured, got {other:?}"),
    }
    validate_portable_archive(&sanitized).unwrap();
}

#[test]
fn broken_tool_integrity_and_open_execution_are_rejected() {
    let unpaired = PortableSessionArchive {
        format_version: 1,
        title: None,
        source_session_id: None,
        source_branch_id: None,
        cut_seq: None,
        exported_at_ms: None,
        events: vec![event(
            "res-1",
            1,
            EventKind::ToolResult(ToolResultData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_event_id: None,
                results: vec![ToolCallResult {
                    call_id: "ghost-call".into(),
                    result: ToolResult {
                        content: ToolContent::Text("oops".into()),
                        structured_content: None,
                        is_error: Some(false),
                        blob_refs: None,
                        background_task: None,
                        context_messages: None,
                        effects: None,
                    },
                }],
            }),
        )],
    };
    assert!(matches!(
        validate_portable_archive(&unpaired),
        Err(PortableArchiveError::BrokenToolIntegrity { .. })
    ));

    let truncated = PortableSessionArchive {
        format_version: 1,
        title: None,
        source_session_id: None,
        source_branch_id: None,
        cut_seq: None,
        exported_at_ms: None,
        events: minimal_turn_with_tool_and_approval()[..10].to_vec(),
    };
    assert!(matches!(
        validate_portable_archive(&truncated),
        Err(PortableArchiveError::BrokenToolIntegrity { .. })
    ));

    let pending = PortableSessionArchive {
        format_version: 1,
        title: None,
        source_session_id: None,
        source_branch_id: None,
        cut_seq: None,
        exported_at_ms: None,
        events: vec![event(
            "in-1",
            1,
            EventKind::InputMessage(InputMessageData::text("hello", Some(InputMode::Queue))),
        )],
    };
    assert!(matches!(
        validate_portable_archive(&pending),
        Err(PortableArchiveError::IncompleteExecution { .. })
    ));

    let unresolved_approval = PortableSessionArchive {
        format_version: 1,
        title: None,
        source_session_id: None,
        source_branch_id: None,
        cut_seq: None,
        exported_at_ms: None,
        events: vec![event(
            "apr-1",
            1,
            EventKind::ApprovalRequest(ApprovalRequestData {
                approval_id: "a1".into(),
                source: BranchSource::Host {
                    operation_id: "op-1".into(),
                },
                call: ApprovalCallData {
                    name: "shell".into(),
                    input: Map::new(),
                },
                reason: "confirm".into(),
                env: None,
                review: None,
                review_fallback: None,
                unsandboxed: false,
            }),
        )],
    };
    assert!(matches!(
        validate_portable_archive(&unresolved_approval),
        Err(PortableArchiveError::IncompleteExecution { .. })
    ));
}

#[test]
fn sanitize_remaps_context_prepare_through_when_earlier_event_is_stripped() {
    let raw = vec![
        event(
            "p-1",
            1,
            EventKind::PermissionChanged(PermissionChangedData {
                policy: PermissionPolicy::default(),
            }),
        ),
        event(
            "in-1",
            2,
            EventKind::InputMessage(InputMessageData::text("hi", Some(InputMode::Append))),
        ),
        event(
            "prep-1",
            3,
            EventKind::ContextPrepare(ContextPrepareData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                through: 2,
                request: Arc::new(ModelRequest {
                    provider_id: "mock".into(),
                    model_id: "m1".into(),
                    capability_snapshot: None,
                    messages: vec![],
                    tools: None,
                    system: None,
                    config: None,
                    metadata: None,
                }),
                configuration: None,
                prompt: None,
                recovery: None,
                failure_chain: None,
            }),
        ),
        event(
            "moe-1",
            4,
            EventKind::ModelOutputEnd(ModelOutputEndData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                outcome: ModelOutputOutcome::Cancelled {
                    reason: "stopped".into(),
                },
            }),
        ),
    ];
    let sanitized = sanitize_portable_events(&raw);
    assert_eq!(sanitized.len(), 3);
    assert_eq!(sanitized[0].sequence, 1);
    assert_eq!(sanitized[1].sequence, 2);
    assert_eq!(sanitized[2].sequence, 3);
    match &sanitized[1].kind {
        EventKind::ContextPrepare(data) => assert_eq!(data.through, 1),
        other => panic!("expected ContextPrepare, got {other:?}"),
    }
    let archive = PortableSessionArchive {
        format_version: 1,
        title: None,
        source_session_id: None,
        source_branch_id: None,
        cut_seq: None,
        exported_at_ms: None,
        events: sanitized,
    };
    validate_portable_archive(&archive).unwrap();
}

#[test]
fn runtime_recovery_extensions_are_stripped_on_export_and_rejected_on_import() {
    let prompt_recovered = event(
        "pr-1",
        1,
        EventKind::Extension(
            ExtensionEvent::new(
                "prompt-state",
                "recovered",
                json!({ "schema": "prompt-state/v2" }),
            )
            .unwrap(),
        ),
    );
    let usage_recovered = event(
        "cu-1",
        2,
        EventKind::Extension(
            ExtensionEvent::new("context-usage", "recovered", json!({ "tokens": 42 })).unwrap(),
        ),
    );
    let note = event(
        "in-1",
        3,
        EventKind::InputMessage(InputMessageData::text("kept", Some(InputMode::Append))),
    );

    for raw_event in [prompt_recovered.clone(), {
        let mut e = usage_recovered.clone();
        e.sequence = 1;
        e
    }] {
        let archive = PortableSessionArchive {
            format_version: 1,
            title: None,
            source_session_id: None,
            source_branch_id: None,
            cut_seq: None,
            exported_at_ms: None,
            events: vec![raw_event],
        };
        assert!(matches!(
            validate_portable_archive(&archive),
            Err(PortableArchiveError::ForbiddenRuntimeState { .. })
        ));
    }

    let exported = build_portable_archive(
        &[prompt_recovered, usage_recovered, note.clone()],
        PortableExportMetadata::default(),
    );
    assert_eq!(exported.events.len(), 1);
    assert_eq!(exported.events[0].id, note.id);
    assert_eq!(exported.events[0].sequence, 1);
    validate_portable_archive(&exported).unwrap();
}

#[test]
fn combined_valid_events_exceeding_archive_limit_are_rejected() {
    let chunk = "x".repeat(7 * 1024 * 1024);
    let archive = PortableSessionArchive {
        format_version: 1,
        title: None,
        source_session_id: None,
        source_branch_id: None,
        cut_seq: None,
        exported_at_ms: None,
        events: vec![
            event(
                "ev-a",
                1,
                EventKind::InputMessage(InputMessageData::text(
                    chunk.clone(),
                    Some(InputMode::Append),
                )),
            ),
            event(
                "ev-b",
                2,
                EventKind::InputMessage(InputMessageData::text(chunk, Some(InputMode::Append))),
            ),
        ],
    };
    let err = validate_portable_archive(&archive).unwrap_err();
    assert!(matches!(
        err,
        PortableArchiveError::ArchiveTooLarge { limit, .. } if limit == MAX_PORTABLE_ARCHIVE_BYTES
    ));
}

#[test]
fn source_local_file_references_are_rejected_while_inline_base64_images_pass() {
    let attachment_input = event(
        "att-1",
        1,
        EventKind::InputMessage(InputMessageData {
            submission_id: None,
            user: Some(UserInput {
                content: vec![ContentBlock::Attachment {
                    text: "[notes.txt]".into(),
                    file_id: "01950000-0000-7000-8000-000000000001".into(),
                    name: "notes.txt".into(),
                    media_type: Some("text/plain".into()),
                    bytes: 12,
                }],
            }),
            blocks: Vec::new(),
            mode: Some(InputMode::Append),
            web_search: None,
            handover: None,
            references: Vec::new(),
            origin: None,
        }),
    );
    let referenced_ext = event(
        "att-ref-1",
        1,
        EventKind::Extension(
            ExtensionEvent::new(
                "attachments",
                "referenced",
                json!({
                    "inputId": "att-1",
                    "attachments": [{
                        "blockIndex": 0,
                        "fileId": "01950000-0000-7000-8000-000000000001",
                        "name": "notes.txt",
                        "bytes": 12
                    }]
                }),
            )
            .unwrap(),
        ),
    );
    let file_image_input = event(
        "img-file-1",
        1,
        EventKind::InputMessage(InputMessageData {
            submission_id: None,
            user: Some(UserInput {
                content: vec![ContentBlock::Image {
                    source: ImageSource {
                        file_id: Some("01950000-0000-7000-8000-000000000002".into()),
                        source_type: ImageSourceType::File,
                        media_type: "image/png".into(),
                        data: None,
                        url: None,
                    },
                }],
            }),
            blocks: Vec::new(),
            mode: Some(InputMode::Append),
            web_search: None,
            handover: None,
            references: Vec::new(),
            origin: None,
        }),
    );
    let blob_ref_events = vec![
        event(
            "tc-1",
            1,
            EventKind::ToolCall(ToolCallData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                calls: vec![ToolCall {
                    id: "c1".into(),
                    name: "shell".into(),
                    input: Map::new(),
                }],
            }),
        ),
        event(
            "tr-1",
            2,
            EventKind::ToolResult(ToolResultData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_event_id: Some("tc-1".into()),
                results: vec![ToolCallResult {
                    call_id: "c1".into(),
                    result: ToolResult {
                        content: ToolContent::Text("out".into()),
                        structured_content: None,
                        is_error: Some(false),
                        blob_refs: Some(vec![BlobRef {
                            blob_id: "b1".into(),
                            session_id: "src-sess".into(),
                            kind: BlobKind::File,
                            path: "/tmp/out.txt".into(),
                            r#ref: None,
                            mime_type: None,
                            size_bytes: Some(3.0),
                        }]),
                        background_task: None,
                        context_messages: None,
                        effects: None,
                    },
                }],
            }),
        ),
    ];

    for bad_events in [
        vec![attachment_input],
        vec![referenced_ext],
        vec![file_image_input],
        blob_ref_events,
    ] {
        let archive = PortableSessionArchive {
            format_version: 1,
            title: None,
            source_session_id: None,
            source_branch_id: None,
            cut_seq: None,
            exported_at_ms: None,
            events: bad_events,
        };
        assert!(matches!(
            validate_portable_archive(&archive),
            Err(PortableArchiveError::UnsupportedFileReference { .. })
        ));
    }

    let inline_image = PortableSessionArchive {
        format_version: 1,
        title: None,
        source_session_id: None,
        source_branch_id: None,
        cut_seq: None,
        exported_at_ms: None,
        events: vec![event(
            "img-inline-1",
            1,
            EventKind::InputMessage(InputMessageData {
                submission_id: None,
                user: Some(UserInput {
                    content: vec![ContentBlock::Image {
                        source: ImageSource {
                            file_id: None,
                            source_type: ImageSourceType::Base64,
                            media_type: "image/png".into(),
                            data: Some("AA==".into()),
                            url: None,
                        },
                    }],
                }),
                blocks: Vec::new(),
                mode: Some(InputMode::Append),
                web_search: None,
                handover: None,
                references: Vec::new(),
                origin: None,
            }),
        )],
    };
    validate_portable_archive(&inline_image).unwrap();
}

#[test]
fn tool_batch_pairing_rejects_swapped_results_and_duplicate_cross_batch_calls() {
    let mk_call = |id: &str| ToolCall {
        id: id.into(),
        name: "shell".into(),
        input: Map::new(),
    };
    let mk_result = |call_id: &str| ToolCallResult {
        call_id: call_id.into(),
        result: ToolResult::text("ok"),
    };

    let swapped = PortableSessionArchive {
        format_version: 1,
        title: None,
        source_session_id: None,
        source_branch_id: None,
        cut_seq: None,
        exported_at_ms: None,
        events: vec![
            event(
                "tc-1",
                1,
                EventKind::ToolCall(ToolCallData {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    calls: vec![mk_call("call-a")],
                }),
            ),
            event(
                "tc-2",
                2,
                EventKind::ToolCall(ToolCallData {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    calls: vec![mk_call("call-b")],
                }),
            ),
            event(
                "tr-1",
                3,
                EventKind::ToolResult(ToolResultData {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    call_event_id: Some("tc-2".into()),
                    results: vec![mk_result("call-a")],
                }),
            ),
            event(
                "tr-2",
                4,
                EventKind::ToolResult(ToolResultData {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    call_event_id: Some("tc-1".into()),
                    results: vec![mk_result("call-b")],
                }),
            ),
        ],
    };
    assert!(matches!(
        validate_portable_archive(&swapped),
        Err(PortableArchiveError::BrokenToolIntegrity { index: Some(2), .. })
    ));

    let duplicate_across_batches = PortableSessionArchive {
        format_version: 1,
        title: None,
        source_session_id: None,
        source_branch_id: None,
        cut_seq: None,
        exported_at_ms: None,
        events: vec![
            event(
                "tc-1",
                1,
                EventKind::ToolCall(ToolCallData {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    calls: vec![mk_call("call-a")],
                }),
            ),
            event(
                "tc-2",
                2,
                EventKind::ToolCall(ToolCallData {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    calls: vec![mk_call("call-a")],
                }),
            ),
            event(
                "tr-1",
                3,
                EventKind::ToolResult(ToolResultData {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    call_event_id: Some("tc-1".into()),
                    results: vec![mk_result("call-a")],
                }),
            ),
        ],
    };
    assert!(matches!(
        validate_portable_archive(&duplicate_across_batches),
        Err(PortableArchiveError::BrokenToolIntegrity { index: Some(1), .. })
    ));

    let valid_two_batches = PortableSessionArchive {
        format_version: 1,
        title: None,
        source_session_id: None,
        source_branch_id: None,
        cut_seq: None,
        exported_at_ms: None,
        events: vec![
            event(
                "tc-1",
                1,
                EventKind::ToolCall(ToolCallData {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    calls: vec![mk_call("call-a")],
                }),
            ),
            event(
                "tc-2",
                2,
                EventKind::ToolCall(ToolCallData {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    calls: vec![mk_call("call-b")],
                }),
            ),
            event(
                "tr-1",
                3,
                EventKind::ToolResult(ToolResultData {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    call_event_id: Some("tc-1".into()),
                    results: vec![mk_result("call-a")],
                }),
            ),
            event(
                "tr-2",
                4,
                EventKind::ToolResult(ToolResultData {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    call_event_id: Some("tc-2".into()),
                    results: vec![mk_result("call-b")],
                }),
            ),
        ],
    };
    validate_portable_archive(&valid_two_batches).unwrap();
}

#[test]
fn compaction_lifecycle_and_withdrawal_rest_point_invariants_are_enforced() {
    let mk_archive = |events: Vec<AgentEvent>| PortableSessionArchive {
        format_version: 1,
        title: None,
        source_session_id: None,
        source_branch_id: None,
        cut_seq: None,
        exported_at_ms: None,
        events,
    };

    let dangling_compact = mk_archive(vec![event(
        "cmp-1",
        1,
        EventKind::ContextCompact(ContextCompactData {}),
    )]);
    assert!(matches!(
        validate_portable_archive(&dangling_compact),
        Err(PortableArchiveError::IncompleteExecution { index: Some(0), .. })
    ));

    let overlapping_starts = mk_archive(vec![
        event(
            "cs-1",
            1,
            EventKind::ContextCompactionStart(ContextCompactionStartData {
                turn_id: None,
                request_id: None,
                command: None,
                through: 1,
                trigger: CompactionTrigger::Threshold,
                strategy: "summary".into(),
            }),
        ),
        event(
            "cs-2",
            2,
            EventKind::ContextCompactionStart(ContextCompactionStartData {
                turn_id: None,
                request_id: None,
                command: None,
                through: 2,
                trigger: CompactionTrigger::Threshold,
                strategy: "summary".into(),
            }),
        ),
        event(
            "cr-1",
            3,
            EventKind::ContextCompaction(ContextCompactionData {
                turn_id: None,
                request_id: None,
                command: None,
                start: Some(2),
                through: 2,
                outcome: ContextCompactionResult::Cancelled {
                    reason: "cancelled".into(),
                },
            }),
        ),
    ]);
    assert!(matches!(
        validate_portable_archive(&overlapping_starts),
        Err(PortableArchiveError::IncompleteExecution { index: Some(1), .. })
    ));

    let wrong_start = mk_archive(vec![
        event(
            "in-1",
            1,
            EventKind::InputMessage(InputMessageData::text("note", Some(InputMode::Append))),
        ),
        event(
            "cs-1",
            2,
            EventKind::ContextCompactionStart(ContextCompactionStartData {
                turn_id: None,
                request_id: None,
                command: None,
                through: 1,
                trigger: CompactionTrigger::Threshold,
                strategy: "summary".into(),
            }),
        ),
        event(
            "cr-1",
            3,
            EventKind::ContextCompaction(ContextCompactionData {
                turn_id: None,
                request_id: None,
                command: None,
                start: Some(1),
                through: 1,
                outcome: ContextCompactionResult::Cancelled {
                    reason: "cancelled".into(),
                },
            }),
        ),
    ]);
    assert!(matches!(
        validate_portable_archive(&wrong_start),
        Err(PortableArchiveError::InvalidEvent { index: 2, .. })
    ));

    let pre_start_cancel = mk_archive(vec![
        event("cmp-1", 1, EventKind::ContextCompact(ContextCompactData {})),
        event(
            "cr-1",
            2,
            EventKind::ContextCompaction(ContextCompactionData {
                turn_id: None,
                request_id: None,
                command: Some(1),
                start: None,
                through: 1,
                outcome: ContextCompactionResult::Cancelled {
                    reason: "cancelled before start".into(),
                },
            }),
        ),
    ]);
    validate_portable_archive(&pre_start_cancel).unwrap();

    let manual_started_and_settled = mk_archive(vec![
        event("cmp-1", 1, EventKind::ContextCompact(ContextCompactData {})),
        event(
            "cs-1",
            2,
            EventKind::ContextCompactionStart(ContextCompactionStartData {
                turn_id: None,
                request_id: None,
                command: Some(1),
                through: 1,
                trigger: CompactionTrigger::Manual,
                strategy: "summary".into(),
            }),
        ),
        event(
            "cr-1",
            3,
            EventKind::ContextCompaction(ContextCompactionData {
                turn_id: None,
                request_id: None,
                command: Some(1),
                start: Some(2),
                through: 1,
                outcome: ContextCompactionResult::Cancelled {
                    reason: "stopped".into(),
                },
            }),
        ),
    ]);
    validate_portable_archive(&manual_started_and_settled).unwrap();

    let withdraw_without_delete = mk_archive(vec![
        event(
            "in-1",
            1,
            EventKind::InputMessage(InputMessageData::text("queued", Some(InputMode::Queue))),
        ),
        event(
            "wd-1",
            2,
            EventKind::InputWithdraw(InputWithdrawData {
                input_id: "in-1".into(),
                reason: Some("user cancelled".into()),
                steer: None,
            }),
        ),
    ]);
    assert!(matches!(
        validate_portable_archive(&withdraw_without_delete),
        Err(PortableArchiveError::IncompleteExecution { index: Some(0), .. })
    ));

    let withdraw_with_delete = mk_archive(vec![
        event(
            "in-1",
            1,
            EventKind::InputMessage(InputMessageData::text("queued", Some(InputMode::Queue))),
        ),
        event(
            "wd-1",
            2,
            EventKind::InputWithdraw(InputWithdrawData {
                input_id: "in-1".into(),
                reason: Some("user cancelled".into()),
                steer: None,
            }),
        ),
        event(
            "del-1",
            3,
            EventKind::InputDeleted(InputDeletedData {
                input_id: "in-1".into(),
            }),
        ),
    ]);
    validate_portable_archive(&withdraw_with_delete).unwrap();
}

#[test]
fn file_reference_boundary_covers_candidates_exec_results_and_compaction_baselines() {
    let mk_archive = |events: Vec<AgentEvent>| PortableSessionArchive {
        format_version: 1,
        title: None,
        source_session_id: None,
        source_branch_id: None,
        cut_seq: None,
        exported_at_ms: None,
        events,
    };
    let file_image_source = || ImageSource {
        file_id: Some("01950000-0000-7000-8000-000000000099".into()),
        source_type: ImageSourceType::File,
        media_type: "image/png".into(),
        data: None,
        url: None,
    };
    let diagnostics = || {
        Box::new(CompactionDiagnosticsRecord {
            reason: CompactionReason::Auto,
            trigger: CompactionTrigger::Threshold,
            retain_from: Some("in-1".into()),
            retain_limit: None,
            estimated_input_tokens: 100.0,
            estimated_output_tokens: Some(20.0),
            entries_replaced: 1,
            model_call_count: 1,
            duration_ms: 10,
            model_usage: None,
            insufficient_space: None,
            strategy: CompactionStrategyRecord {
                kind: "summary".into(),
                details: Map::new(),
            },
        })
    };

    let steer_candidate_ext = mk_archive(vec![
        event(
            "in-1",
            1,
            EventKind::InputMessage(InputMessageData::text("consumed", Some(InputMode::Queue))),
        ),
        event(
            "ic-1",
            2,
            EventKind::InputConsumed(InputConsumedData {
                input_id: "in-1".into(),
            }),
        ),
        event(
            "att-sc-1",
            3,
            EventKind::Extension(
                ExtensionEvent::new(
                    "attachments",
                    "steer-candidate",
                    json!({
                        "withdrawId": "wd-1",
                        "attachments": [{
                            "blockIndex": 0,
                            "fileId": "01950000-0000-7000-8000-000000000010",
                            "name": "candidate.txt",
                            "bytes": 16
                        }]
                    }),
                )
                .unwrap(),
            ),
        ),
        event(
            "wd-1",
            4,
            EventKind::InputWithdraw(InputWithdrawData {
                input_id: "in-1".into(),
                reason: None,
                steer: Some(InputMessageData::text(
                    "[candidate.txt]",
                    Some(InputMode::Steer),
                )),
            }),
        ),
    ]);

    let withdraw_steer_attachment = mk_archive(vec![
        event(
            "in-1",
            1,
            EventKind::InputMessage(InputMessageData::text("consumed", Some(InputMode::Queue))),
        ),
        event(
            "ic-1",
            2,
            EventKind::InputConsumed(InputConsumedData {
                input_id: "in-1".into(),
            }),
        ),
        event(
            "wd-1",
            3,
            EventKind::InputWithdraw(InputWithdrawData {
                input_id: "in-1".into(),
                reason: None,
                steer: Some(InputMessageData {
                    submission_id: None,
                    user: Some(UserInput {
                        content: vec![ContentBlock::Attachment {
                            text: "[candidate.txt]".into(),
                            file_id: "01950000-0000-7000-8000-000000000011".into(),
                            name: "candidate.txt".into(),
                            media_type: Some("text/plain".into()),
                            bytes: 16,
                        }],
                    }),
                    blocks: Vec::new(),
                    mode: Some(InputMode::Steer),
                    web_search: None,
                    handover: None,
                    references: Vec::new(),
                    origin: None,
                }),
            }),
        ),
    ]);

    let withdraw_steer_file_image = mk_archive(vec![
        event(
            "in-1",
            1,
            EventKind::InputMessage(InputMessageData::text("consumed", Some(InputMode::Queue))),
        ),
        event(
            "ic-1",
            2,
            EventKind::InputConsumed(InputConsumedData {
                input_id: "in-1".into(),
            }),
        ),
        event(
            "wd-1",
            3,
            EventKind::InputWithdraw(InputWithdrawData {
                input_id: "in-1".into(),
                reason: None,
                steer: Some(InputMessageData {
                    submission_id: None,
                    user: Some(UserInput {
                        content: vec![ContentBlock::Image {
                            source: file_image_source(),
                        }],
                    }),
                    blocks: Vec::new(),
                    mode: Some(InputMode::Steer),
                    web_search: None,
                    handover: None,
                    references: Vec::new(),
                    origin: None,
                }),
            }),
        ),
    ]);

    let exec_started = || {
        event(
            "ex-s-1",
            1,
            EventKind::ExecStarted(ExecStartedData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_id: "c1".into(),
                task_id: "task-1".into(),
                description: "bg".into(),
                title: None,
                output_path: String::new(),
                env: None,
            }),
        )
    };

    let exec_started_output_path = mk_archive(vec![
        event(
            "ex-s-1",
            1,
            EventKind::ExecStarted(ExecStartedData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_id: "c1".into(),
                task_id: "task-1".into(),
                description: "bg".into(),
                title: None,
                output_path: "/tmp/task-1.log".into(),
                env: None,
            }),
        ),
        event(
            "ex-e-1",
            2,
            EventKind::ExecEnded(ExecEndedData {
                task_id: "task-1".into(),
                status: ExecStatus::Cancelled,
                result: ToolResult::text("cancelled"),
            }),
        ),
    ]);

    let exec_started_remote_env = mk_archive(vec![
        event(
            "ex-s-1",
            1,
            EventKind::ExecStarted(ExecStartedData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_id: "c1".into(),
                task_id: "task-1".into(),
                description: "bg".into(),
                title: None,
                output_path: String::new(),
                env: Some("remote:box-1".into()),
            }),
        ),
        event(
            "ex-e-1",
            2,
            EventKind::ExecEnded(ExecEndedData {
                task_id: "task-1".into(),
                status: ExecStatus::Cancelled,
                result: ToolResult::text("cancelled"),
            }),
        ),
    ]);

    let tool_result_background_output_path = mk_archive(vec![
        event(
            "tc-1",
            1,
            EventKind::ToolCall(ToolCallData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                calls: vec![ToolCall {
                    id: "c1".into(),
                    name: "exec".into(),
                    input: Map::new(),
                }],
            }),
        ),
        event(
            "tr-1",
            2,
            EventKind::ToolResult(ToolResultData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_event_id: Some("tc-1".into()),
                results: vec![ToolCallResult {
                    call_id: "c1".into(),
                    result: ToolResult {
                        content: ToolContent::Text("started".into()),
                        structured_content: None,
                        is_error: Some(false),
                        blob_refs: None,
                        background_task: Some(BackgroundTaskInfo {
                            task_id: "task-1".into(),
                            wake_policy: WakePolicy::Auto,
                            output_path: Some("/tmp/task-1.log".into()),
                            description: Some("bg".into()),
                        }),
                        context_messages: None,
                        effects: None,
                    },
                }],
            }),
        ),
    ]);

    let exec_ended_blob_ref = mk_archive(vec![
        exec_started(),
        event(
            "ex-e-1",
            2,
            EventKind::ExecEnded(ExecEndedData {
                task_id: "task-1".into(),
                status: ExecStatus::Completed,
                result: ToolResult {
                    content: ToolContent::Text("done".into()),
                    structured_content: None,
                    is_error: Some(false),
                    blob_refs: Some(vec![BlobRef {
                        blob_id: "b1".into(),
                        session_id: "src-sess".into(),
                        kind: BlobKind::File,
                        path: "/tmp/out.bin".into(),
                        r#ref: None,
                        mime_type: None,
                        size_bytes: Some(8.0),
                    }]),
                    background_task: None,
                    context_messages: None,
                    effects: None,
                },
            }),
        ),
    ]);

    let exec_ended_file_image = mk_archive(vec![
        exec_started(),
        event(
            "ex-e-1",
            2,
            EventKind::ExecEnded(ExecEndedData {
                task_id: "task-1".into(),
                status: ExecStatus::Completed,
                result: ToolResult {
                    content: ToolContent::Blocks(vec![ToolContentBlock::Image {
                        source: file_image_source(),
                    }]),
                    structured_content: None,
                    is_error: Some(false),
                    blob_refs: None,
                    background_task: None,
                    context_messages: None,
                    effects: None,
                },
            }),
        ),
    ]);

    let exec_ended_context_message_file_image = mk_archive(vec![
        exec_started(),
        event(
            "ex-e-1",
            2,
            EventKind::ExecEnded(ExecEndedData {
                task_id: "task-1".into(),
                status: ExecStatus::Completed,
                result: ToolResult {
                    content: ToolContent::Text("done".into()),
                    structured_content: None,
                    is_error: Some(false),
                    blob_refs: None,
                    background_task: None,
                    context_messages: Some(vec![Message {
                        role: Role::User,
                        content: MessageContent::Parts(vec![MessagePart::Image {
                            source: file_image_source(),
                        }]),
                        response_output: None,
                    }]),
                    effects: None,
                },
            }),
        ),
    ]);

    let compaction_baseline_file_image = mk_archive(vec![
        event(
            "in-1",
            1,
            EventKind::InputMessage(InputMessageData::text("note", Some(InputMode::Append))),
        ),
        event(
            "cs-1",
            2,
            EventKind::ContextCompactionStart(ContextCompactionStartData {
                turn_id: None,
                request_id: None,
                command: None,
                through: 1,
                trigger: CompactionTrigger::Threshold,
                strategy: "summary".into(),
            }),
        ),
        event(
            "cr-1",
            3,
            EventKind::ContextCompaction(ContextCompactionData {
                turn_id: None,
                request_id: None,
                command: None,
                start: Some(2),
                through: 1,
                outcome: ContextCompactionResult::Completed {
                    retain_from: "in-1".into(),
                    replacement: Vec::new(),
                    strategy: "summary".into(),
                    diagnostics: diagnostics(),
                    context_baseline: vec![ContextBaselineEntry {
                        key: "base-1".into(),
                        source_event: "in-1".into(),
                        message: Arc::new(Message {
                            role: Role::User,
                            content: MessageContent::Parts(vec![MessagePart::Image {
                                source: file_image_source(),
                            }]),
                            response_output: None,
                        }),
                    }],
                    replacement_parts: None,
                    pinned_inputs: None,
                    digest_entries: None,
                },
            }),
        ),
    ]);

    let compaction_baseline_tool_result_file_image = mk_archive(vec![
        event(
            "in-1",
            1,
            EventKind::InputMessage(InputMessageData::text("note", Some(InputMode::Append))),
        ),
        event(
            "cs-1",
            2,
            EventKind::ContextCompactionStart(ContextCompactionStartData {
                turn_id: None,
                request_id: None,
                command: None,
                through: 1,
                trigger: CompactionTrigger::Threshold,
                strategy: "summary".into(),
            }),
        ),
        event(
            "cr-1",
            3,
            EventKind::ContextCompaction(ContextCompactionData {
                turn_id: None,
                request_id: None,
                command: None,
                start: Some(2),
                through: 1,
                outcome: ContextCompactionResult::Completed {
                    retain_from: "in-1".into(),
                    replacement: Vec::new(),
                    strategy: "summary".into(),
                    diagnostics: diagnostics(),
                    context_baseline: vec![ContextBaselineEntry {
                        key: "base-1".into(),
                        source_event: "in-1".into(),
                        message: Arc::new(Message {
                            role: Role::ToolResult,
                            content: MessageContent::Parts(vec![MessagePart::ToolResult {
                                tool_use_id: "call-1".into(),
                                content: ToolContent::Blocks(vec![ToolContentBlock::Image {
                                    source: file_image_source(),
                                }]),
                                structured_content: None,
                                is_error: Some(false),
                            }]),
                            response_output: None,
                        }),
                    }],
                    replacement_parts: None,
                    pinned_inputs: None,
                    digest_entries: None,
                },
            }),
        ),
    ]);

    for rejected in [
        steer_candidate_ext,
        withdraw_steer_attachment,
        withdraw_steer_file_image,
        exec_started_output_path,
        exec_started_remote_env,
        tool_result_background_output_path,
        exec_ended_blob_ref,
        exec_ended_file_image,
        exec_ended_context_message_file_image,
        compaction_baseline_file_image,
        compaction_baseline_tool_result_file_image,
    ] {
        assert!(matches!(
            validate_portable_archive(&rejected),
            Err(PortableArchiveError::UnsupportedFileReference { .. })
        ));
    }

    let valid_controls = [
        mk_archive(vec![
            event(
                "in-1",
                1,
                EventKind::InputMessage(InputMessageData::text("consumed", Some(InputMode::Queue))),
            ),
            event(
                "ic-1",
                2,
                EventKind::InputConsumed(InputConsumedData {
                    input_id: "in-1".into(),
                }),
            ),
            event(
                "wd-1",
                3,
                EventKind::InputWithdraw(InputWithdrawData {
                    input_id: "in-1".into(),
                    reason: None,
                    steer: Some(InputMessageData::text(
                        "plain steer",
                        Some(InputMode::Steer),
                    )),
                }),
            ),
        ]),
        mk_archive(vec![
            exec_started(),
            event(
                "ex-e-1",
                2,
                EventKind::ExecEnded(ExecEndedData {
                    task_id: "task-1".into(),
                    status: ExecStatus::Cancelled,
                    result: ToolResult::text("cancelled"),
                }),
            ),
        ]),
        mk_archive(vec![
            event(
                "in-1",
                1,
                EventKind::InputMessage(InputMessageData::text("note", Some(InputMode::Append))),
            ),
            event(
                "cs-1",
                2,
                EventKind::ContextCompactionStart(ContextCompactionStartData {
                    turn_id: None,
                    request_id: None,
                    command: None,
                    through: 1,
                    trigger: CompactionTrigger::Threshold,
                    strategy: "summary".into(),
                }),
            ),
            event(
                "cr-1",
                3,
                EventKind::ContextCompaction(ContextCompactionData {
                    turn_id: None,
                    request_id: None,
                    command: None,
                    start: Some(2),
                    through: 1,
                    outcome: ContextCompactionResult::Completed {
                        retain_from: "in-1".into(),
                        replacement: Vec::new(),
                        strategy: "summary".into(),
                        diagnostics: diagnostics(),
                        context_baseline: vec![ContextBaselineEntry {
                            key: "base-1".into(),
                            source_event: "in-1".into(),
                            message: Arc::new(Message::text(Role::User, "portable baseline")),
                        }],
                        replacement_parts: None,
                        pinned_inputs: None,
                        digest_entries: None,
                    },
                }),
            ),
        ]),
    ];

    for control in valid_controls {
        validate_portable_archive(&control).unwrap();
    }
}

#[test]
fn concurrent_compaction_matches_results_to_the_operation_they_settle() {
    let mk_archive = |events: Vec<AgentEvent>| PortableSessionArchive {
        format_version: 1,
        title: None,
        source_session_id: None,
        source_branch_id: None,
        cut_seq: None,
        exported_at_ms: None,
        events,
    };

    let auto_with_queued_manual_cancelled = vec![
        event(
            "in-1",
            1,
            EventKind::InputMessage(InputMessageData::text("hello", Some(InputMode::Queue))),
        ),
        event(
            "ic-1",
            2,
            EventKind::InputConsumed(InputConsumedData {
                input_id: "in-1".into(),
            }),
        ),
        event(
            "ts-1",
            3,
            EventKind::TurnStart(TurnStartData {
                turn_id: "turn-1".into(),
            }),
        ),
        event(
            "cs-auto",
            4,
            EventKind::ContextCompactionStart(ContextCompactionStartData {
                turn_id: Some("turn-1".into()),
                request_id: Some("req-1".into()),
                command: None,
                through: 3,
                trigger: CompactionTrigger::Threshold,
                strategy: "summary".into(),
            }),
        ),
        event(
            "cmp-manual",
            5,
            EventKind::ContextCompact(ContextCompactData {}),
        ),
        event(
            "stop-1",
            6,
            EventKind::StopInterrupt(StopInterruptData {
                reason: "user stopped".into(),
                scope: InterruptScope::Turn,
            }),
        ),
        event(
            "cr-manual",
            7,
            EventKind::ContextCompaction(ContextCompactionData {
                turn_id: Some("turn-1".into()),
                request_id: None,
                command: Some(5),
                start: None,
                through: 6,
                outcome: ContextCompactionResult::Cancelled {
                    reason: "user stopped".into(),
                },
            }),
        ),
        event(
            "cr-auto",
            8,
            EventKind::ContextCompaction(ContextCompactionData {
                turn_id: Some("turn-1".into()),
                request_id: Some("req-1".into()),
                command: None,
                start: Some(4),
                through: 3,
                outcome: ContextCompactionResult::Cancelled {
                    reason: "user stopped".into(),
                },
            }),
        ),
        event(
            "te-1",
            9,
            EventKind::TurnEnd(TurnEndData {
                turn_id: "turn-1".into(),
                outcome: TurnOutcome::Cancelled {
                    reason: "user stopped".into(),
                },
            }),
        ),
    ];
    validate_portable_archive(&mk_archive(auto_with_queued_manual_cancelled.clone())).unwrap();

    let standalone_concurrent = vec![
        event(
            "in-1",
            1,
            EventKind::InputMessage(InputMessageData::text("note", Some(InputMode::Append))),
        ),
        event(
            "cs-auto",
            2,
            EventKind::ContextCompactionStart(ContextCompactionStartData {
                turn_id: None,
                request_id: None,
                command: None,
                through: 1,
                trigger: CompactionTrigger::Threshold,
                strategy: "summary".into(),
            }),
        ),
        event(
            "cmp-manual",
            3,
            EventKind::ContextCompact(ContextCompactData {}),
        ),
        event(
            "cr-manual",
            4,
            EventKind::ContextCompaction(ContextCompactionData {
                turn_id: None,
                request_id: None,
                command: Some(3),
                start: None,
                through: 3,
                outcome: ContextCompactionResult::Cancelled {
                    reason: "user stopped".into(),
                },
            }),
        ),
        event(
            "cr-auto",
            5,
            EventKind::ContextCompaction(ContextCompactionData {
                turn_id: None,
                request_id: None,
                command: None,
                start: Some(2),
                through: 1,
                outcome: ContextCompactionResult::Cancelled {
                    reason: "user stopped".into(),
                },
            }),
        ),
    ];
    validate_portable_archive(&mk_archive(standalone_concurrent.clone())).unwrap();

    assert!(matches!(
        validate_portable_archive(&mk_archive(standalone_concurrent[..4].to_vec())),
        Err(PortableArchiveError::IncompleteExecution { index: Some(1), .. })
    ));

    let manual_running_with_second_skipped = mk_archive(vec![
        event("cmp-a", 1, EventKind::ContextCompact(ContextCompactData {})),
        event(
            "cs-a",
            2,
            EventKind::ContextCompactionStart(ContextCompactionStartData {
                turn_id: None,
                request_id: None,
                command: Some(1),
                through: 1,
                trigger: CompactionTrigger::Manual,
                strategy: "summary".into(),
            }),
        ),
        event("cmp-b", 3, EventKind::ContextCompact(ContextCompactData {})),
        event(
            "cr-b",
            4,
            EventKind::ContextCompaction(ContextCompactionData {
                turn_id: None,
                request_id: None,
                command: Some(3),
                start: None,
                through: 3,
                outcome: ContextCompactionResult::Skipped {
                    reason: "already in progress".into(),
                    diagnostics: Box::new(CompactionDiagnosticsRecord {
                        reason: CompactionReason::Manual,
                        trigger: CompactionTrigger::Manual,
                        retain_from: None,
                        retain_limit: None,
                        estimated_input_tokens: 0.0,
                        estimated_output_tokens: None,
                        entries_replaced: 0,
                        model_call_count: 0,
                        duration_ms: 0,
                        model_usage: None,
                        insufficient_space: None,
                        strategy: CompactionStrategyRecord {
                            kind: "summary".into(),
                            details: Map::new(),
                        },
                    }),
                },
            }),
        ),
        event(
            "cr-a",
            5,
            EventKind::ContextCompaction(ContextCompactionData {
                turn_id: None,
                request_id: None,
                command: Some(1),
                start: Some(2),
                through: 1,
                outcome: ContextCompactionResult::Cancelled {
                    reason: "stopped".into(),
                },
            }),
        ),
    ]);
    validate_portable_archive(&manual_running_with_second_skipped).unwrap();

    let started_command_settled_without_start = mk_archive(vec![
        event("cmp-a", 1, EventKind::ContextCompact(ContextCompactData {})),
        event(
            "cs-a",
            2,
            EventKind::ContextCompactionStart(ContextCompactionStartData {
                turn_id: None,
                request_id: None,
                command: Some(1),
                through: 1,
                trigger: CompactionTrigger::Manual,
                strategy: "summary".into(),
            }),
        ),
        event(
            "cr-a",
            3,
            EventKind::ContextCompaction(ContextCompactionData {
                turn_id: None,
                request_id: None,
                command: Some(1),
                start: None,
                through: 1,
                outcome: ContextCompactionResult::Cancelled {
                    reason: "wrongly omits start".into(),
                },
            }),
        ),
    ]);
    assert!(matches!(
        validate_portable_archive(&started_command_settled_without_start),
        Err(PortableArchiveError::InvalidEvent { index: 2, .. })
    ));

    let cross_wired_command_on_auto_start = mk_archive(vec![
        event(
            "cs-auto",
            1,
            EventKind::ContextCompactionStart(ContextCompactionStartData {
                turn_id: None,
                request_id: None,
                command: None,
                through: 1,
                trigger: CompactionTrigger::Threshold,
                strategy: "summary".into(),
            }),
        ),
        event(
            "cmp-manual",
            2,
            EventKind::ContextCompact(ContextCompactData {}),
        ),
        event(
            "cr-wrong",
            3,
            EventKind::ContextCompaction(ContextCompactionData {
                turn_id: None,
                request_id: None,
                command: Some(2),
                start: Some(1),
                through: 1,
                outcome: ContextCompactionResult::Cancelled {
                    reason: "mismatched".into(),
                },
            }),
        ),
    ]);
    assert!(matches!(
        validate_portable_archive(&cross_wired_command_on_auto_start),
        Err(PortableArchiveError::InvalidEvent { index: 2, .. })
    ));

    let missing_both_start_and_command = mk_archive(vec![
        event(
            "cs-auto",
            1,
            EventKind::ContextCompactionStart(ContextCompactionStartData {
                turn_id: None,
                request_id: None,
                command: None,
                through: 1,
                trigger: CompactionTrigger::Threshold,
                strategy: "summary".into(),
            }),
        ),
        event(
            "cr-none",
            2,
            EventKind::ContextCompaction(ContextCompactionData {
                turn_id: None,
                request_id: None,
                command: None,
                start: None,
                through: 1,
                outcome: ContextCompactionResult::Cancelled {
                    reason: "missing start".into(),
                },
            }),
        ),
    ]);
    assert!(matches!(
        validate_portable_archive(&missing_both_start_and_command),
        Err(PortableArchiveError::InvalidEvent { index: 1, .. })
    ));
}

#[test]
fn native_recovery_rest_point_invariants_reject_unsafe_histories_and_allow_controls() {
    let mk_archive = |events: Vec<AgentEvent>| PortableSessionArchive {
        format_version: 1,
        title: None,
        source_session_id: None,
        source_branch_id: None,
        cut_seq: None,
        exported_at_ms: None,
        events,
    };
    let pathless_exec_start = || {
        event(
            "ex-s-1",
            1,
            EventKind::ExecStarted(ExecStartedData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_id: "c1".into(),
                task_id: "task-1".into(),
                description: "bg".into(),
                title: None,
                output_path: String::new(),
                env: None,
            }),
        )
    };
    let req = || {
        Arc::new(ModelRequest {
            provider_id: "mock".into(),
            model_id: "m1".into(),
            capability_snapshot: None,
            messages: vec![],
            tools: None,
            system: None,
            config: None,
            metadata: None,
        })
    };

    let completed_without_wake = mk_archive(vec![
        pathless_exec_start(),
        event(
            "ex-e-1",
            2,
            EventKind::ExecEnded(ExecEndedData {
                task_id: "task-1".into(),
                status: ExecStatus::Completed,
                result: ToolResult::text("done"),
            }),
        ),
    ]);
    assert!(matches!(
        validate_portable_archive(&completed_without_wake),
        Err(PortableArchiveError::IncompleteExecution { index: Some(1), .. })
    ));

    let failed_without_wake = mk_archive(vec![
        pathless_exec_start(),
        event(
            "ex-e-1",
            2,
            EventKind::ExecEnded(ExecEndedData {
                task_id: "task-1".into(),
                status: ExecStatus::Failed,
                result: ToolResult::error("boom"),
            }),
        ),
    ]);
    assert!(matches!(
        validate_portable_archive(&failed_without_wake),
        Err(PortableArchiveError::IncompleteExecution { index: Some(1), .. })
    ));

    let mut wake_msg = event(
        "wake-1",
        3,
        EventKind::InputMessage(InputMessageData {
            blocks: vec![InputBlock::Raw {
                text: "wake".into(),
                key: None,
                retire: false,
            }],
            mode: Some(InputMode::Steer),
            ..Default::default()
        }),
    );
    wake_msg.tags = Some(vec![
        "exec-wake-task:task-1".into(),
        "exec-wake-result:ex-e-1".into(),
    ]);

    let completed_with_unconsumed_wake = mk_archive(vec![
        pathless_exec_start(),
        event(
            "ex-e-1",
            2,
            EventKind::ExecEnded(ExecEndedData {
                task_id: "task-1".into(),
                status: ExecStatus::Completed,
                result: ToolResult::text("done"),
            }),
        ),
        wake_msg.clone(),
    ]);
    assert!(matches!(
        validate_portable_archive(&completed_with_unconsumed_wake),
        Err(PortableArchiveError::IncompleteExecution { index: Some(2), .. })
    ));

    let completed_with_consumed_wake = mk_archive(vec![
        pathless_exec_start(),
        event(
            "ex-e-1",
            2,
            EventKind::ExecEnded(ExecEndedData {
                task_id: "task-1".into(),
                status: ExecStatus::Completed,
                result: ToolResult::text("done"),
            }),
        ),
        wake_msg,
        event(
            "ic-wake",
            4,
            EventKind::InputConsumed(InputConsumedData {
                input_id: "wake-1".into(),
            }),
        ),
    ]);
    validate_portable_archive(&completed_with_consumed_wake).unwrap();

    let cancelled_control = mk_archive(vec![
        pathless_exec_start(),
        event(
            "ex-e-1",
            2,
            EventKind::ExecEnded(ExecEndedData {
                task_id: "task-1".into(),
                status: ExecStatus::Cancelled,
                result: ToolResult::text("cancelled"),
            }),
        ),
    ]);
    validate_portable_archive(&cancelled_control).unwrap();

    for applied_mode in [Some(InputMode::Queue), Some(InputMode::Steer), None] {
        let append_with_driving_applied = mk_archive(vec![
            event(
                "in-1",
                1,
                EventKind::InputMessage(InputMessageData::text("note", Some(InputMode::Append))),
            ),
            event(
                "ia-1",
                2,
                EventKind::InputApplied(InputAppliedData {
                    input_id: "in-1".into(),
                    mode: applied_mode,
                }),
            ),
        ]);
        assert!(matches!(
            validate_portable_archive(&append_with_driving_applied),
            Err(PortableArchiveError::IncompleteExecution { index: Some(1), .. })
        ));
    }

    let matching_append_control = mk_archive(vec![
        event(
            "in-1",
            1,
            EventKind::InputMessage(InputMessageData::text("note", Some(InputMode::Append))),
        ),
        event(
            "ia-1",
            2,
            EventKind::InputApplied(InputAppliedData {
                input_id: "in-1".into(),
                mode: Some(InputMode::Append),
            }),
        ),
    ]);
    validate_portable_archive(&matching_append_control).unwrap();

    let unfinished_prepare = mk_archive(vec![event(
        "prep-1",
        1,
        EventKind::ContextPrepare(ContextPrepareData {
            turn_id: "t1".into(),
            request_id: "r1".into(),
            through: 1,
            request: req(),
            configuration: None,
            prompt: None,
            recovery: None,
            failure_chain: None,
        }),
    )]);
    assert!(matches!(
        validate_portable_archive(&unfinished_prepare),
        Err(PortableArchiveError::IncompleteExecution { index: Some(0), .. })
    ));

    let unfinished_model_call = mk_archive(vec![
        event(
            "prep-1",
            1,
            EventKind::ContextPrepare(ContextPrepareData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                through: 1,
                request: req(),
                configuration: None,
                prompt: None,
                recovery: None,
                failure_chain: None,
            }),
        ),
        event(
            "mc-1",
            2,
            EventKind::ModelCall(ModelCallData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                request: req(),
                configuration: None,
                prompt: None,
                failure_chain: None,
            }),
        ),
    ]);
    assert!(matches!(
        validate_portable_archive(&unfinished_model_call),
        Err(PortableArchiveError::IncompleteExecution { index: Some(1), .. })
    ));

    let settled_prepare_and_call = mk_archive(vec![
        event(
            "prep-1",
            1,
            EventKind::ContextPrepare(ContextPrepareData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                through: 1,
                request: req(),
                configuration: None,
                prompt: None,
                recovery: None,
                failure_chain: None,
            }),
        ),
        event(
            "mc-1",
            2,
            EventKind::ModelCall(ModelCallData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                request: req(),
                configuration: None,
                prompt: None,
                failure_chain: None,
            }),
        ),
        event(
            "moe-1",
            3,
            EventKind::ModelOutputEnd(ModelOutputEndData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                outcome: ModelOutputOutcome::Completed {
                    finish_reason: FinishReason::EndTurn,
                },
            }),
        ),
    ]);
    validate_portable_archive(&settled_prepare_and_call).unwrap();

    let tool_result_missing_call_event_id_for_batch = mk_archive(vec![
        event(
            "tc-1",
            1,
            EventKind::ToolCall(ToolCallData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                calls: vec![ToolCall {
                    id: "call-a".into(),
                    name: "shell".into(),
                    input: Map::new(),
                }],
            }),
        ),
        event(
            "tr-1",
            2,
            EventKind::ToolResult(ToolResultData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_event_id: None,
                results: vec![ToolCallResult {
                    call_id: "call-a".into(),
                    result: ToolResult::text("ok"),
                }],
            }),
        ),
    ]);
    assert!(matches!(
        validate_portable_archive(&tool_result_missing_call_event_id_for_batch),
        Err(PortableArchiveError::BrokenToolIntegrity { index: Some(1), .. })
    ));
}

#[test]
fn scope_rule_matches_native_recovery_and_retains_nested_tool_histories() {
    let mk_archive = |events: Vec<AgentEvent>| PortableSessionArchive {
        format_version: 1,
        title: None,
        source_session_id: None,
        source_branch_id: None,
        cut_seq: None,
        exported_at_ms: None,
        events,
    };
    let scoped = |id: &str, sequence: u64, parent: Option<&str>, kind: EventKind| AgentEvent {
        id: id.into(),
        sequence,
        create_at: 1_700_000_000_000 + sequence,
        tags: None,
        parent_call_id: parent.map(str::to_owned),
        kind,
    };

    let parent_scoped_queued_applied = mk_archive(vec![
        scoped(
            "in-1",
            1,
            None,
            EventKind::InputMessage(InputMessageData::text("note", Some(InputMode::Append))),
        ),
        scoped(
            "ia-1",
            2,
            Some("outer-1"),
            EventKind::InputApplied(InputAppliedData {
                input_id: "in-1".into(),
                mode: Some(InputMode::Queue),
            }),
        ),
    ]);
    assert!(matches!(
        validate_portable_archive(&parent_scoped_queued_applied),
        Err(PortableArchiveError::IncompleteExecution { index: Some(1), .. })
    ));

    let parent_scoped_default_applied = mk_archive(vec![
        scoped(
            "in-1",
            1,
            None,
            EventKind::InputMessage(InputMessageData::text("note", Some(InputMode::Append))),
        ),
        scoped(
            "ia-1",
            2,
            Some("outer-1"),
            EventKind::InputApplied(InputAppliedData {
                input_id: "in-1".into(),
                mode: None,
            }),
        ),
    ]);
    assert!(matches!(
        validate_portable_archive(&parent_scoped_default_applied),
        Err(PortableArchiveError::IncompleteExecution { index: Some(1), .. })
    ));

    let parent_scoped_append_applied = mk_archive(vec![
        scoped(
            "in-1",
            1,
            None,
            EventKind::InputMessage(InputMessageData::text("note", Some(InputMode::Append))),
        ),
        scoped(
            "ia-1",
            2,
            Some("outer-1"),
            EventKind::InputApplied(InputAppliedData {
                input_id: "in-1".into(),
                mode: Some(InputMode::Append),
            }),
        ),
    ]);
    validate_portable_archive(&parent_scoped_append_applied).unwrap();

    let parent_scoped_driving_input = mk_archive(vec![scoped(
        "in-q",
        1,
        Some("outer-1"),
        EventKind::InputMessage(InputMessageData::text("queued", Some(InputMode::Queue))),
    )]);
    assert!(matches!(
        validate_portable_archive(&parent_scoped_driving_input),
        Err(PortableArchiveError::IncompleteExecution { index: Some(0), .. })
    ));

    let parent_scoped_withdraw = mk_archive(vec![
        scoped(
            "in-1",
            1,
            None,
            EventKind::InputMessage(InputMessageData::text("note", Some(InputMode::Append))),
        ),
        scoped(
            "wd-1",
            2,
            Some("outer-1"),
            EventKind::InputWithdraw(InputWithdrawData {
                input_id: "in-1".into(),
                reason: Some("cancel".into()),
                steer: None,
            }),
        ),
    ]);
    assert!(matches!(
        validate_portable_archive(&parent_scoped_withdraw),
        Err(PortableArchiveError::IncompleteExecution { index: Some(1), .. })
    ));

    let parent_scoped_open_turn = mk_archive(vec![scoped(
        "ts-1",
        1,
        Some("outer-1"),
        EventKind::TurnStart(TurnStartData {
            turn_id: "t-scoped".into(),
        }),
    )]);
    assert!(matches!(
        validate_portable_archive(&parent_scoped_open_turn),
        Err(PortableArchiveError::IncompleteExecution { index: Some(0), .. })
    ));

    let blank_parent_call_id = mk_archive(vec![scoped(
        "in-blank",
        1,
        Some("   "),
        EventKind::InputMessage(InputMessageData::text("note", Some(InputMode::Append))),
    )]);
    assert!(matches!(
        validate_portable_archive(&blank_parent_call_id),
        Err(PortableArchiveError::InvalidEvent { index: 0, .. })
    ));

    let turn_ends_with_open_nested_tool = mk_archive(vec![
        scoped(
            "ts-1",
            1,
            None,
            EventKind::TurnStart(TurnStartData {
                turn_id: "t1".into(),
            }),
        ),
        scoped(
            "tc-outer",
            2,
            None,
            EventKind::ToolCall(ToolCallData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                calls: vec![ToolCall {
                    id: "outer-1".into(),
                    name: "codemode".into(),
                    input: Map::new(),
                }],
            }),
        ),
        scoped(
            "tc-inner",
            3,
            Some("outer-1"),
            EventKind::ToolCall(ToolCallData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                calls: vec![ToolCall {
                    id: "inner-1".into(),
                    name: "read".into(),
                    input: Map::new(),
                }],
            }),
        ),
        scoped(
            "tr-outer",
            4,
            None,
            EventKind::ToolResult(ToolResultData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_event_id: Some("tc-outer".into()),
                results: vec![ToolCallResult {
                    call_id: "outer-1".into(),
                    result: ToolResult::text("outer done"),
                }],
            }),
        ),
        scoped(
            "te-1",
            5,
            None,
            EventKind::TurnEnd(TurnEndData {
                turn_id: "t1".into(),
                outcome: TurnOutcome::Completed {
                    reason: "done".into(),
                },
            }),
        ),
        scoped(
            "tr-inner",
            6,
            Some("outer-1"),
            EventKind::ToolResult(ToolResultData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_event_id: Some("tc-inner".into()),
                results: vec![ToolCallResult {
                    call_id: "inner-1".into(),
                    result: ToolResult::text("too late"),
                }],
            }),
        ),
    ]);
    assert!(matches!(
        validate_portable_archive(&turn_ends_with_open_nested_tool),
        Err(PortableArchiveError::BrokenToolIntegrity { index: Some(4), .. })
    ));

    let valid_nested_events = vec![
        scoped(
            "ts-1",
            1,
            None,
            EventKind::TurnStart(TurnStartData {
                turn_id: "t1".into(),
            }),
        ),
        scoped(
            "ms-1",
            2,
            None,
            EventKind::ModelStart(ModelStartData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
            }),
        ),
        scoped(
            "tus-1",
            3,
            None,
            EventKind::ToolUseStart(ToolUseStartData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_id: "outer-1".into(),
                name: "codemode".into(),
            }),
        ),
        scoped(
            "tu-1",
            4,
            None,
            EventKind::ToolUse(ToolUseData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call: ToolCall {
                    id: "outer-1".into(),
                    name: "codemode".into(),
                    input: Map::new(),
                },
            }),
        ),
        scoped(
            "moe-1",
            5,
            None,
            EventKind::ModelOutputEnd(ModelOutputEndData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                outcome: ModelOutputOutcome::Completed {
                    finish_reason: FinishReason::ToolUse,
                },
            }),
        ),
        scoped(
            "tc-outer",
            6,
            None,
            EventKind::ToolCall(ToolCallData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                calls: vec![ToolCall {
                    id: "outer-1".into(),
                    name: "codemode".into(),
                    input: Map::new(),
                }],
            }),
        ),
        scoped(
            "tstart-outer",
            7,
            None,
            EventKind::ToolStart(ToolStartData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_event_id: "tc-outer".into(),
                call_id: "outer-1".into(),
            }),
        ),
        scoped(
            "tc-inner",
            8,
            Some("outer-1"),
            EventKind::ToolCall(ToolCallData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                calls: vec![ToolCall {
                    id: "inner-1".into(),
                    name: "read".into(),
                    input: Map::new(),
                }],
            }),
        ),
        scoped(
            "tstart-inner",
            9,
            Some("outer-1"),
            EventKind::ToolStart(ToolStartData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_event_id: "tc-inner".into(),
                call_id: "inner-1".into(),
            }),
        ),
        scoped(
            "ap-req-inner",
            10,
            Some("outer-1"),
            EventKind::ApprovalRequest(ApprovalRequestData {
                approval_id: "ap-inner-1".into(),
                source: BranchSource::Tool {
                    turn_id: "t1".into(),
                    request_id: "r1".into(),
                    call_id: "inner-1".into(),
                },
                call: ApprovalCallData {
                    name: "read".into(),
                    input: Map::new(),
                },
                reason: "confirm".into(),
                env: None,
                review: None,
                review_fallback: None,
                unsandboxed: false,
            }),
        ),
        scoped(
            "ap-res-inner",
            11,
            Some("outer-1"),
            EventKind::ApprovalRespond(ApprovalRespondData {
                approval_id: "ap-inner-1".into(),
                decision: ApprovalDecision::Allow,
                reason: None,
            }),
        ),
        scoped(
            "tcomp-inner",
            12,
            Some("outer-1"),
            EventKind::ToolCompleted(ToolCompletedData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_event_id: "tc-inner".into(),
                call_id: "inner-1".into(),
                result: ToolResult::text("inner ok"),
            }),
        ),
        scoped(
            "tr-inner",
            13,
            Some("outer-1"),
            EventKind::ToolResult(ToolResultData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_event_id: Some("tc-inner".into()),
                results: vec![ToolCallResult {
                    call_id: "inner-1".into(),
                    result: ToolResult::text("inner ok"),
                }],
            }),
        ),
        scoped(
            "tcomp-outer",
            14,
            None,
            EventKind::ToolCompleted(ToolCompletedData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_event_id: "tc-outer".into(),
                call_id: "outer-1".into(),
                result: ToolResult::text("outer ok"),
            }),
        ),
        scoped(
            "tr-outer",
            15,
            None,
            EventKind::ToolResult(ToolResultData {
                turn_id: "t1".into(),
                request_id: "r1".into(),
                call_event_id: Some("tc-outer".into()),
                results: vec![ToolCallResult {
                    call_id: "outer-1".into(),
                    result: ToolResult::text("outer ok"),
                }],
            }),
        ),
        scoped(
            "te-1",
            16,
            None,
            EventKind::TurnEnd(TurnEndData {
                turn_id: "t1".into(),
                outcome: TurnOutcome::Completed {
                    reason: "done".into(),
                },
            }),
        ),
    ];
    validate_portable_archive(&mk_archive(valid_nested_events.clone())).unwrap();

    let truncated_nested = mk_archive(valid_nested_events[..12].to_vec());
    assert!(matches!(
        validate_portable_archive(&truncated_nested),
        Err(PortableArchiveError::BrokenToolIntegrity { .. })
    ));
}
