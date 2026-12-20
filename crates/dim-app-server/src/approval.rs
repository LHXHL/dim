use crate::agents::AgentIndex;
use crate::protocol::{ApprovalDecision, ApprovalGrantScope};
use crate::session_tree::lines;
use dim_agent_capabilities::{approval::DecideRequest, methods::RpcError};
use dim_agent_runtime::{AgentError, LineCall, RouteError};
use dim_agent_types::ApprovalRequestData;
use rutis::Ctx;

fn map_decide_error(error: RouteError) -> RpcError {
    match &error {
        RouteError::NoLine { .. } => RpcError::invalid("Approval branch does not exist"),
        RouteError::LineEnded { .. } => RpcError::invalid("Approval branch has ended"),
        RouteError::NoService { .. } => RpcError::reloading(),
        RouteError::Owner { code, message, .. } => match code.as_deref() {
            Some("unknown" | "cancelled" | "humanRequired" | "invalidGrant") => {
                RpcError::invalid(message.clone())
            }
            Some("grantFailed") => RpcError::app(-32000, "session_grants_failed", message.clone()),
            Some("closed") => RpcError::closed(),
            _ => RpcError::from(AgentError::from(error)),
        },
        _ => RpcError::from(AgentError::from(error)),
    }
}

pub(crate) async fn respond(
    index: &AgentIndex,
    _ctx: &Ctx,
    session_id: &str,
    branch_id: &str,
    approval_id: &str,
    decision: ApprovalDecision,
    grant_scope: Option<ApprovalGrantScope>,
) -> Result<(), RpcError> {
    let Some(routed) = index.routed_session(session_id) else {
        return Err(RpcError::closed());
    };
    let request = match grant_scope {
        Some(scope) => DecideRequest::new(approval_id, decision).with_grant_scope(scope),
        None => DecideRequest::new(approval_id, decision),
    };
    routed
        .scope()
        .line_call(LineCall::new(
            branch_id,
            "approval",
            "decide",
            vec![serde_json::to_value(request).expect("DecideRequest serializes")],
        ))
        .await
        .map_err(map_decide_error)?;
    Ok(())
}

pub(crate) async fn pending(
    index: &AgentIndex,
    session_id: &str,
) -> Vec<(String, ApprovalRequestData)> {
    let Some(routed) = index.routed_session(session_id) else {
        return Vec::new();
    };
    let Some((_, session)) = index.session(session_id) else {
        return Vec::new();
    };
    let mut pending = Vec::new();
    for entry in lines(&session).unwrap_or_default() {
        let Ok(Some(reply)) = routed
            .scope()
            .line_call(LineCall::new(
                entry.id.clone(),
                "approval",
                "pending",
                Vec::new(),
            ))
            .await
        else {
            continue;
        };
        let Ok(requests) = serde_json::from_value::<Vec<ApprovalRequestData>>(reply) else {
            continue;
        };
        pending.extend(
            requests
                .into_iter()
                .map(|request| (entry.id.clone(), request)),
        );
    }
    pending
}
