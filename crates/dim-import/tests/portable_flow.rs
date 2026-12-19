use dim_agent_types::*;
use dim_import::{
    MAX_PORTABLE_EVENT_BYTES, PORTABLE_ARCHIVE_VERSION, PortableArchiveError,
    PortableExportMetadata, PortableSessionArchive, build_portable_archive,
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
            }),
        ),
        event(
            "ev-13",
            13,
            EventKind::ApprovalRespond(ApprovalRespondData {
                approval_id: "apr-1".into(),
                decision: ApprovalDecision::Allow,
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

    // Direct import of forbidden authority override must fail with ForbiddenAuthorityOverride.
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

    // Direct import of dirty RequestMetadata must fail with ForbiddenRuntimeState.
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

    // Export sanitization removes forbidden events, strips runtime handles & credentials,
    // and normalizes child timeline to "main" so the exported archive passes validation!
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
    // 1. Unpaired tool result.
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

    // 2. Unfinished tool call (truncated mid-turn before ToolResult).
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

    // 3. Pending driving input (unconsumed Queue input would auto-start a turn).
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

    // 4. Unresolved approval request.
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
    ];
    let sanitized = sanitize_portable_events(&raw);
    assert_eq!(sanitized.len(), 2);
    assert_eq!(sanitized[0].sequence, 1);
    assert_eq!(sanitized[1].sequence, 2);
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
