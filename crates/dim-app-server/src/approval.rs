use crate::agents::AgentIndex;
use crate::protocol::{ApprovalDecision, ApprovalGrantScope};
use crate::session_tree::lines;
use dim_agent_capabilities::{
    approval::DecideRequest,
    environment::{LOCAL_TARGET, SessionEnvironments},
    host_platform::HostPlatform,
    methods::RpcError,
    session_grants::resolve_grant_path,
    workspace_tools::{REQUEST_RESOURCE_ACCESS_TOOL, files::canonical_prefix, resource_request},
};
use dim_agent_runtime::{AgentError, LineCall, RouteError};
use dim_agent_types::{
    ApprovalRequestData,
    grant::{GrantKind, GrantMode},
};
use rutis::Ctx;
use std::path::PathBuf;

struct PendingGrantTarget {
    raw_path: String,
    kind: GrantKind,
    mode: GrantMode,
}

fn extract_grant_target(request: &ApprovalRequestData) -> Result<PendingGrantTarget, RpcError> {
    if request.call.name == REQUEST_RESOURCE_ACCESS_TOOL {
        let parsed = resource_request::parse(&request.call.input).map_err(RpcError::invalid)?;
        return Ok(PendingGrantTarget {
            raw_path: parsed.path,
            kind: parsed.kind,
            mode: parsed.mode,
        });
    }
    if matches!(
        request.call.name.as_str(),
        "read" | "write" | "edit" | "glob" | "grep"
    ) {
        if request
            .env
            .as_deref()
            .is_some_and(|env| env != LOCAL_TARGET)
        {
            return Err(RpcError::invalid(
                "Path grants apply only to local approvals",
            ));
        }
        let Some(raw_path) = request
            .call
            .input
            .get("path")
            .and_then(|value| value.as_str())
            .filter(|value| !value.trim().is_empty())
        else {
            return Err(RpcError::invalid("Approval call has no grantable path"));
        };
        let kind = if matches!(request.call.name.as_str(), "glob" | "grep") {
            GrantKind::Dir
        } else {
            GrantKind::File
        };
        let mode = if matches!(request.call.name.as_str(), "write" | "edit") {
            GrantMode::Write
        } else {
            GrantMode::Read
        };
        return Ok(PendingGrantTarget {
            raw_path: raw_path.to_owned(),
            kind,
            mode,
        });
    }
    Err(RpcError::invalid(
        "grantScope is not supported for this approval",
    ))
}

fn map_decide_error(error: RouteError) -> RpcError {
    match &error {
        RouteError::NoLine { .. } => RpcError::invalid("Approval branch does not exist"),
        RouteError::LineEnded { .. } => RpcError::invalid("Approval branch has ended"),
        RouteError::NoService { .. } => RpcError::reloading(),
        RouteError::Owner { code, message, .. } => match code.as_deref() {
            Some("unknown" | "cancelled" | "humanRequired") => RpcError::invalid(message.clone()),
            Some("closed") => RpcError::closed(),
            _ => RpcError::from(AgentError::from(error)),
        },
        _ => RpcError::from(AgentError::from(error)),
    }
}

struct GrantRollback {
    scope: ApprovalGrantScope,
    workspace_root: PathBuf,
    resolved_path: PathBuf,
    previous: Option<(GrantKind, GrantMode)>,
}

pub(crate) async fn respond(
    index: &AgentIndex,
    ctx: &Ctx,
    session_id: &str,
    branch_id: &str,
    approval_id: &str,
    decision: ApprovalDecision,
    grant_scope: Option<ApprovalGrantScope>,
) -> Result<(), RpcError> {
    let Some(routed) = index.routed_session(session_id) else {
        return Err(RpcError::closed());
    };
    let mut rollback: Option<GrantRollback> = None;
    if let Some(scope) = grant_scope {
        if decision != ApprovalDecision::Allow {
            return Err(RpcError::invalid(
                "grantScope is only valid when decision is allow",
            ));
        }
        let reply = routed
            .scope()
            .line_call(LineCall::new(branch_id, "approval", "pending", Vec::new()))
            .await
            .map_err(map_decide_error)?;
        let pending_list: Vec<ApprovalRequestData> =
            serde_json::from_value(reply.unwrap_or_default())
                .map_err(|error| RpcError::app(-32603, "approval", error.to_string()))?;
        let Some(pending_request) = pending_list
            .into_iter()
            .find(|item| item.approval_id == approval_id)
        else {
            return Err(RpcError::invalid("Approval is absent or already resolved"));
        };
        let target = extract_grant_target(&pending_request)?;
        let store = index.session_store().ok_or_else(|| {
            RpcError::app(
                -32000,
                "session_grants_failed",
                "Session grants storage is unavailable",
            )
        })?;
        let raw_cwd = index
            .session(session_id)
            .map(|(_, session)| {
                session
                    .session_service::<SessionEnvironments>()
                    .ok()
                    .and_then(|envs| {
                        envs.get()
                            .envs
                            .get(LOCAL_TARGET)
                            .map(|entry| PathBuf::from(&entry.cwd))
                    })
                    .unwrap_or_else(|| PathBuf::from(&session.config().cwd))
            })
            .ok_or_else(RpcError::closed)?;
        let raw_path = target.raw_path;
        let (workspace_root, resolved_path) = tokio::task::spawn_blocking(move || {
            let workspace_root = canonical_prefix(raw_cwd.clone()).unwrap_or(raw_cwd);
            let resolved = resolve_grant_path(&workspace_root, &raw_path)?;
            Ok::<_, String>((workspace_root, resolved))
        })
        .await
        .map_err(|error| {
            RpcError::app(
                -32000,
                "session_grants_failed",
                format!("grant path task failed: {error}"),
            )
        })?
        .map_err(RpcError::invalid)?;
        if target.mode == GrantMode::Write
            && let Some(platform) = ctx.get::<HostPlatform>()
        {
            let info = platform.info().await.map_err(|error| {
                RpcError::app(-32000, "session_grants_failed", error.to_string())
            })?;
            if dim_agent_capabilities::host_platform::is_protected_product_home_grant_write(
                &info.protected_product_homes,
                &resolved_path,
            ) {
                return Err(RpcError::invalid(
                    "Write grants cannot target Dim's product home directory",
                ));
            }
        }
        let previous = match scope {
            ApprovalGrantScope::Session => store
                .grants(session_id)
                .await
                .map_err(|error| RpcError::app(-32000, "session_grants_failed", error.to_string()))?
                .into_iter()
                .find(|grant| grant.path == resolved_path)
                .map(|grant| (grant.kind, grant.mode)),
            ApprovalGrantScope::Workspace => store
                .workspace_grants(Some(workspace_root.clone()))
                .await
                .map_err(|error| {
                    RpcError::app(-32000, "workspace_grants_failed", error.to_string())
                })?
                .into_iter()
                .find(|grant| grant.path == resolved_path)
                .map(|grant| (grant.kind, grant.mode)),
        };
        match scope {
            ApprovalGrantScope::Session => {
                store
                    .add_grant(session_id, resolved_path.clone(), target.kind, target.mode)
                    .await
                    .map_err(|error| {
                        RpcError::app(-32000, "session_grants_failed", error.to_string())
                    })?;
            }
            ApprovalGrantScope::Workspace => {
                store
                    .add_workspace_grant(
                        workspace_root.clone(),
                        resolved_path.clone(),
                        target.kind,
                        target.mode,
                    )
                    .await
                    .map_err(|error| {
                        RpcError::app(-32000, "workspace_grants_failed", error.to_string())
                    })?;
            }
        }
        rollback = Some(GrantRollback {
            scope,
            workspace_root,
            resolved_path,
            previous,
        });
    }
    let decided = routed
        .scope()
        .line_call(LineCall::new(
            branch_id,
            "approval",
            "decide",
            vec![
                serde_json::to_value(DecideRequest::new(approval_id, decision))
                    .expect("DecideRequest serializes"),
            ],
        ))
        .await;
    if let Err(error) = decided {
        if let Some(GrantRollback {
            scope,
            workspace_root,
            resolved_path,
            previous,
        }) = rollback
            && let Some(store) = index.session_store()
        {
            match (scope, previous) {
                (ApprovalGrantScope::Session, None) => {
                    let _ = store.remove_grant(session_id, resolved_path).await;
                }
                (ApprovalGrantScope::Session, Some((kind, mode))) => {
                    let _ = store.remove_grant(session_id, resolved_path.clone()).await;
                    let _ = store.add_grant(session_id, resolved_path, kind, mode).await;
                }
                (ApprovalGrantScope::Workspace, None) => {
                    let _ = store
                        .remove_workspace_grant(workspace_root, resolved_path)
                        .await;
                }
                (ApprovalGrantScope::Workspace, Some((kind, mode))) => {
                    let _ = store
                        .remove_workspace_grant(workspace_root.clone(), resolved_path.clone())
                        .await;
                    let _ = store
                        .add_workspace_grant(workspace_root, resolved_path, kind, mode)
                        .await;
                }
            }
        }
        return Err(map_decide_error(error));
    }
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
