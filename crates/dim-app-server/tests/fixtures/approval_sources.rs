use dim_agent_types::{ApprovalCallData, ApprovalRequestData, ApprovalSource, EventKind};

fn request(source: ApprovalSource, id: &str) -> EventKind {
    EventKind::ApprovalRequest(ApprovalRequestData {
        approval_id: id.into(),
        source,
        call: ApprovalCallData {
            name: "shell".into(),
            input: Default::default(),
        },
        reason: "Run command".into(),
        env: None,
    })
}

pub fn legacy() -> EventKind {
    request(
        ApprovalSource::Tool {
            turn_id: "t1".into(),
            request_id: "synthetic".into(),
            call_id: "invented".into(),
        },
        "legacy",
    )
}

pub fn turn() -> EventKind {
    request(
        ApprovalSource::Turn {
            turn_id: "t2".into(),
        },
        "external",
    )
}
