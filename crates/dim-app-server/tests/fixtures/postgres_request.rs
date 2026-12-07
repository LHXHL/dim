use dim_agent_runtime::{StoredEvent, TimelineTrace, core::TraceStep};
use dim_agent_types::{
    AgentEvent, ContextPrepareData, EventDraft, EventKind, Message, ModelCallData, ModelRequest,
    Role, SystemPrompt,
};
use std::sync::Arc;

/// The prepare/call pair and growing synthetic result from the #2499 replay,
/// with wire-distinct before drafts and fixed tools/system on every request.
pub fn pair(step: u64) -> [StoredEvent; 2] {
    let first = step * 2 + 1;
    let kind = |prepare: bool, variant: bool| {
        let order = if variant {
            r#"{"z":1.0,"a":9007199254740993}"#
        } else {
            r#"{"a":9007199254740993,"z":1.0}"#
        };
        let input = format!(
            r#"{{"role":"assistant","content":[{{"type":"tool_use","id":"call","name":"fixture","input":{order}}}]}}"#
        );
        let mut request = ModelRequest::new(
            "offline",
            "fixture",
            vec![serde_json::from_str(&input).unwrap()],
        );
        for n in 0..=step {
            request.messages.push(Arc::new(Message::text(
                Role::Assistant,
                format!("{n}/Δ\0 {}", "synthetic result ".repeat(420)),
            )));
        }
        let tools = format!(
            r#"[{{"name":"fixture","description":"tool\u0000","source":"static","inputSchema":{{"type":"object","x-order":{order}}}}}]"#
        );
        request.tools = Some(Arc::new(serde_json::from_str(&tools).unwrap()));
        request.system = Some(Arc::new(SystemPrompt::Text("system\0保留".into())));
        let request = Arc::new(request);
        let turn_id = format!("turn-{step}");
        let request_id = format!("request-{step}");
        if prepare {
            EventKind::ContextPrepare(ContextPrepareData {
                turn_id,
                request_id,
                through: first - 1,
                request,
                configuration: None,
                prompt: None,
                recovery: None,
                failure_chain: None,
            })
        } else {
            EventKind::ModelCall(ModelCallData {
                turn_id,
                request_id,
                request,
                configuration: None,
                prompt: None,
                failure_chain: None,
            })
        }
    };
    let record = |sequence, kind| StoredEvent {
        event: Arc::new(AgentEvent {
            id: format!("legacy:{sequence}\0Δ"),
            sequence,
            create_at: 1_700_000_000_000 + sequence * 8,
            tags: None,
            parent_call_id: None,
            kind,
        }),
        trace: None,
        batch_end: first + 1,
    };
    let mut prepare = record(first, kind(true, false));
    let call = record(first + 1, kind(false, false));
    let mut result = call.event.kind.clone();
    let EventKind::ModelCall(call_data) = &mut result else {
        unreachable!()
    };
    let request = Arc::make_mut(&mut call_data.request);
    request.messages.push(Arc::new(Message::text(
        Role::Assistant,
        format!("trace-only {step}"),
    )));
    request.system = Some(Arc::new(SystemPrompt::Text(format!("before {step}"))));
    Arc::make_mut(request.tools.as_mut().unwrap())[0].name = format!("before-{step}");
    prepare.trace = Some(TimelineTrace {
        event_id: prepare.event.id.clone(),
        original: EventDraft::new(kind(true, true)),
        steps: vec![
            TraceStep {
                handler: "skip".into(),
                result: None,
            },
            TraceStep {
                handler: "fixture".into(),
                result: Some(EventDraft::new(result)),
            },
        ],
    });
    [prepare, call]
}

/// Restore the storage shape of the v1/v2 parent in a disposable single-branch schema.
pub async fn legacy_rows(client: &tokio_postgres::Client, version: i32, rows: &[StoredEvent]) {
    client.batch_execute("ALTER TABLE timeline_events DROP COLUMN request_refs; DROP TABLE timeline_request_content; ALTER TABLE timeline_branches DROP COLUMN title").await.unwrap();
    client
        .execute("UPDATE dim_store_format SET version=$1", &[&version])
        .await
        .unwrap();
    for row in rows {
        let n = row.event.sequence as i64;
        let trace = row.trace.as_ref().map(|v| serde_json::to_vec(v).unwrap());
        client
            .execute(
                "UPDATE timeline_events SET trace=$2 WHERE sequence=$1",
                &[&n, &trace],
            )
            .await
            .unwrap();
        client
            .execute(
                "UPDATE timeline_payloads SET body=$2 WHERE sequence=$1",
                &[&n, &serde_json::to_vec(&row.event.kind).unwrap()],
            )
            .await
            .unwrap();
    }
}
