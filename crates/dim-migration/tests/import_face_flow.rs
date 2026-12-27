use dim_agent_types::{
    ContextCompactionResult, EventKind, MessageContent, MessagePart, ToolContent,
};
use dim_migration::import::face::SessionImport;
use dim_migration::import::{
    ImportedSession, Record, Role, SessionPlan, TRANSCRIPT_VERSION, facts, facts_at,
};
use rutis::host::CtxHost;
use rutis_bridge::session::{HostDispatch, Value as BridgeValue, decode_value, host_key, settle};

fn transcript() -> ImportedSession {
    ImportedSession {
        version: TRANSCRIPT_VERSION,
        source: "openwebui".into(),
        source_id: "chat-1".into(),
        cwd: "/home/dennis/projekte/agents/openwebui-sessions".into(),
        title: Some("Imported chat".into()),
        model: None,
        provenance: None,
        records: vec![Record {
            role: Role::User,
            at: 1_700_000_000_000,
            source_id: "m1".into(),
            in_context: true,
            parts: vec![dim_agent_types::MessagePart::Text {
                provider_metadata: None,
                text: "hello".into(),
                start_time: None,
                end_time: None,
            }],
            content: None,
        }],
    }
}

#[tokio::test]
async fn the_host_dispatch_previews_a_transcript_by_name() {
    let root = rutis::Ctx::root().unwrap();
    root.plugin(SessionImport).await.unwrap();

    let face = root
        .get_at::<dyn HostDispatch>(&host_key("sessionImport"))
        .expect("sessionImport is served at its host key");
    let args = BridgeValue::List(vec![serde_json::to_value(transcript()).unwrap().into()]);
    let reply = face.invoke("preview", args).unwrap();
    let document: serde_json::Value = decode_value(settle(reply).await.unwrap()).unwrap();

    assert_eq!(document["session"]["source"], "openwebui");
    assert_eq!(document["session"]["records"].as_array().unwrap().len(), 1);
    assert!(document["refusals"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn compaction_source_is_carried_by_the_transcript_across_entry_points() {
    let root = rutis::Ctx::root().unwrap();
    root.plugin(SessionImport).await.unwrap();
    let face = root
        .get_at::<dyn HostDispatch>(&host_key("sessionImport"))
        .unwrap();
    let mut input = serde_json::to_value(transcript()).unwrap();
    input["source"] = serde_json::json!("migration");
    input["provenance"] = serde_json::json!({
        "event": "migration/imported",
        "data": {
            "version": 1,
            "source": "legacy-session",
            "sourceSessionId": "chat-1",
            "meaning": "Imported history; historical execution is not resumed"
        },
        "tag": "migration:legacy-import",
        "recordTag": "legacy-message",
        "strategy": "migration",
        "contextSource": "legacy-effective-context",
        "label": "legacy"
    });

    for expected in ["legacy-effective-context", "migration"] {
        let session: ImportedSession = serde_json::from_value(input.clone()).unwrap();
        assert_eq!(serde_json::to_value(&session).unwrap(), input);
        let args = || BridgeValue::List(vec![input.clone().into()]);
        let plan: SessionPlan = decode_value(
            settle(face.invoke("preview", args()).unwrap())
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(plan.session, session);
        assert!(plan.refusals.is_empty());
        let error = settle(face.invoke("apply", args()).unwrap())
            .await
            .unwrap_err();
        assert_eq!(error.data().unwrap()["code"], "publish_unavailable");

        let now = 1_700_000_001_000;
        let timed = facts_at(&session, now).unwrap();
        assert_eq!(timed.last().unwrap().event.create_at, now);
        for converted in [timed, facts(&plan.session).unwrap()] {
            let EventKind::ContextCompaction(compaction) = &converted.last().unwrap().event.kind
            else {
                panic!("expected context compaction");
            };
            let ContextCompactionResult::Completed { diagnostics, .. } = &compaction.outcome else {
                panic!("expected completed compaction");
            };
            assert_eq!(diagnostics.strategy.details["source"], expected);
        }
        input["provenance"]
            .as_object_mut()
            .unwrap()
            .remove("contextSource");
    }
}

#[tokio::test]
async fn apply_answers_publish_unavailable_until_the_publisher_exists() {
    let root = rutis::Ctx::root().unwrap();
    root.plugin(SessionImport).await.unwrap();

    let face = root
        .get_at::<dyn HostDispatch>(&host_key("sessionImport"))
        .expect("sessionImport is served at its host key");
    let args = BridgeValue::List(vec![serde_json::to_value(transcript()).unwrap().into()]);
    let reply = face.invoke("apply", args).unwrap();

    let error = settle(reply).await.expect_err("apply is not served yet");
    assert_eq!(error.data().unwrap()["code"], "publish_unavailable");
}

#[tokio::test]
async fn apply_and_preview_name_the_same_refused_records() {
    let root = rutis::Ctx::root().unwrap();
    root.plugin(SessionImport).await.unwrap();
    let face = root
        .get_at::<dyn HostDispatch>(&host_key("sessionImport"))
        .unwrap();
    let mut input = transcript();
    let mut different_context = input.records[0].clone();
    different_context.source_id = "m2".into();
    different_context.content = Some(dim_agent_types::MessageContent::Text(
        "different baseline".into(),
    ));
    input.records[0].role = Role::Tool;
    input.records.push(different_context);
    let args = || BridgeValue::List(vec![serde_json::to_value(&input).unwrap().into()]);
    let plan: serde_json::Value = decode_value(
        settle(face.invoke("preview", args()).unwrap())
            .await
            .unwrap(),
    )
    .unwrap();
    let error = settle(face.invoke("apply", args()).unwrap())
        .await
        .unwrap_err()
        .data()
        .unwrap();
    assert_eq!(
        plan["refusals"],
        serde_json::json!([{"record":0,"kind":"unrepresentable"},{"record":1,"kind":"unrepresentable"}])
    );
    assert_eq!(error["code"], "refused_records");
    assert_eq!(error["refusals"], plan["refusals"]);
}

#[tokio::test]
async fn tool_pairs_remain_paired_in_history_and_continuation() {
    let root = rutis::Ctx::root().unwrap();
    root.plugin(SessionImport).await.unwrap();
    let face = root
        .get_at::<dyn HostDispatch>(&host_key("sessionImport"))
        .unwrap();
    let mut input = transcript();
    for (index, (role, part)) in [
        (
            Role::Assistant,
            MessagePart::ToolUse {
                id: "call".into(),
                name: "lookup".into(),
                input: Default::default(),
                provider_metadata: None,
                start_time: None,
            },
        ),
        (
            Role::Tool,
            MessagePart::ToolResult {
                tool_use_id: "call".into(),
                content: ToolContent::Text("found".into()),
                structured_content: None,
                is_error: None,
            },
        ),
    ]
    .into_iter()
    .cycle()
    .take(4)
    .enumerate()
    {
        input.records.push(Record {
            role,
            at: 1_700_000_000_001 + index as u64,
            source_id: format!("tool-{index}"),
            in_context: false,
            parts: vec![part],
            content: None,
        });
    }
    for (call_in_context, result_in_context, expected) in [
        (
            true,
            false,
            serde_json::json!([{"record":3,"kind":"unfinished_tool_call"}]),
        ),
        (
            false,
            true,
            serde_json::json!([{"record":4,"kind":"unpaired_tool_result"}]),
        ),
        (true, true, serde_json::json!([])),
        (false, false, serde_json::json!([])),
    ] {
        input.records[3].in_context = call_in_context;
        input.records[4].in_context = result_in_context;
        let args = || BridgeValue::List(vec![serde_json::to_value(&input).unwrap().into()]);
        let plan: serde_json::Value = decode_value(
            settle(face.invoke("preview", args()).unwrap())
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(plan["refusals"], expected);
        let error = settle(face.invoke("apply", args()).unwrap())
            .await
            .unwrap_err()
            .data()
            .unwrap();
        if call_in_context != result_in_context {
            assert_eq!(error["code"], "refused_records");
            assert_eq!(error["refusals"], expected);
            continue;
        }
        assert_eq!(error["code"], "publish_unavailable");

        let facts = facts(&input).unwrap();
        let result_requests: Vec<_> = facts
            .iter()
            .filter_map(|fact| match &fact.event.kind {
                EventKind::ToolResult(result) => Some(result.request_id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(result_requests, ["import:tool-0", "import:tool-2"]);
        let EventKind::ContextCompaction(compaction) = &facts.last().unwrap().event.kind else {
            panic!("expected continuation context");
        };
        let ContextCompactionResult::Completed { replacement, .. } = &compaction.outcome else {
            panic!("expected completed compaction");
        };
        if call_in_context {
            assert_eq!(replacement.len(), 4);
            assert_eq!(
                replacement[2].content,
                MessageContent::Parts(input.records[3].parts.clone())
            );
            assert_eq!(
                replacement[3].content,
                MessageContent::Parts(input.records[4].parts.clone())
            );
        } else {
            assert_eq!(replacement.len(), 2);
        }
    }
}

#[tokio::test]
async fn an_unknown_method_is_refused() {
    let root = rutis::Ctx::root().unwrap();
    root.plugin(SessionImport).await.unwrap();

    let face = root
        .get_at::<dyn HostDispatch>(&host_key("sessionImport"))
        .expect("sessionImport is served at its host key");
    let error = face
        .invoke("delete", BridgeValue::List(Vec::new()))
        .expect_err("no such method");
    assert!(error.to_string().contains("delete"), "{error}");
}
