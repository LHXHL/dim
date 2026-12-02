//! RPC layer of branch approvals; the capability is
//! `dim_agent_capabilities::approval`.
//!
//! Both entries reach the branch's `approval` face by line id (ADR 027 D1):
//! the App Server holds the Session, so it asks the holder's router for the
//! line instead of holding the owner's object.
use crate::agents::AgentIndex;
use crate::protocol::ApprovalDecision;
use crate::session_tree::lines;
use dim_agent_capabilities::approval::DecideRequest;
use dim_agent_capabilities::methods::RpcError;
use dim_agent_runtime::{AgentError, LineCall, RouteError};
use dim_agent_types::ApprovalRequestData;

/// `approval.respond` on the approval face of `branch_id`: one answer, as the
/// branch's `approval.decide` operation takes it.
pub(crate) async fn respond(
    index: &AgentIndex,
    session_id: &str,
    branch_id: &str,
    approval_id: &str,
    decision: ApprovalDecision,
) -> Result<(), RpcError> {
    let Some(routed) = index.routed_session(session_id) else {
        return Err(RpcError::closed());
    };
    routed
        .scope()
        .line_call(LineCall::new(
            branch_id,
            "approval",
            "decide",
            vec![serde_json::json!(DecideRequest::new(approval_id, decision))],
        ))
        .await
        .map_err(|error| match &error {
            RouteError::NoLine { .. } => RpcError::invalid("Approval branch does not exist"),
            RouteError::LineEnded { .. } => RpcError::invalid("Approval branch has ended"),
            // The owner's own kinds: a request that is gone or was cancelled is
            // a bad answer, a closed branch is the closed answer.
            RouteError::Owner { code, message, .. } => match code.as_deref() {
                Some("unknown" | "cancelled") => RpcError::invalid(message.clone()),
                Some("closed") => RpcError::closed(),
                _ => RpcError::from(AgentError::from(error)),
            },
            _ => RpcError::from(AgentError::from(error)),
        })?;
    Ok(())
}

/// The pending requests of every branch, as each branch's `approval.pending`
/// answers them. A caller sends these before it forwards later events, so an
/// end never precedes the request it ends.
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
