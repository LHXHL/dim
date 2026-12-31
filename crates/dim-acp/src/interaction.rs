use crate::outbox::ClientRequest;
use crate::projection::{approval_presentation, argument, presentation, tool_id};
use agent_client_protocol::{Client, ConnectionTo, v1::schema as acp, v2::schema as v2};
use dim_agent_types::{
    ApprovalCallView, ApprovalSource, ApprovalToolMeta, MEMBER_APPROVAL_ALLOW, MEMBER_APPROVAL_GET,
    MemberApprovalDetail, grant::SessionGrant,
};
use dim_client::question::{self, Answer, Call};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::path::Path;

const REQUEST_RESOURCE_ACCESS: &str = "request_resource_access";
const ALLOW_SESSION: &str = "allow_session";

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Approval {
    pub session_id: String,
    pub branch_id: String,
    pub request_id: String,
    pub source: Option<ApprovalSource>,
    pub call: ApprovalCallView,
    pub reason: String,
    #[serde(default)]
    pub env: Option<String>,
    #[serde(default)]
    pub grant: Option<SessionGrant>,
    #[serde(default)]
    pub tool: Option<ApprovalToolMeta>,
    #[serde(skip)]
    pub retry: Option<String>,
}

impl Approval {
    pub(crate) fn turn_permission(&self, branch: &str, turn: &str) -> bool {
        self.branch_id == branch
            && matches!(&self.source, Some(ApprovalSource::Turn { turn_id }) if turn_id == turn)
    }

    pub(crate) fn source_tool(&self) -> Option<(&str, String)> {
        match self.source.as_ref()? {
            ApprovalSource::Tool {
                turn_id,
                request_id,
                call_id,
            } => Some((turn_id, tool_id(&self.branch_id, request_id, call_id))),
            ApprovalSource::Turn { .. }
            | ApprovalSource::Host { .. }
            | ApprovalSource::User { .. } => None,
        }
    }

    pub(crate) fn subject_tool(&self) -> Option<(&str, v2::ToolCallUpdate)> {
        let (turn, id) = self.source_tool()?;
        Some((
            turn,
            v2::ToolCallUpdate::new(id)
                .name(self.call.name.clone())
                .raw_input(Value::Object(self.call.input.clone())),
        ))
    }
}

fn permission_description(fields: Vec<(&str, String)>) -> String {
    let longest = fields
        .iter()
        .flat_map(|(_, value)| value.split(|c| c != '`'))
        .map(str::len)
        .max()
        .unwrap_or(0);
    let fence = "`".repeat(3.max(longest + 1));
    fields
        .into_iter()
        .map(|(label, value)| format!("{label}\n{fence}\n{value}\n{fence}"))
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn permission_meta(name: &str, tool: Option<&ApprovalToolMeta>) -> Map<String, Value> {
    let tool = tool.cloned().unwrap_or(ApprovalToolMeta {
        name: name.to_owned(),
        risk: None,
        mcp: None,
    });
    crate::protocol::dim(json!({"tool": tool}))
}

pub(crate) fn key(kind: &str, session: &str, branch: &str, request: &str, call: &str) -> String {
    json!([kind, session, branch, request, call]).to_string()
}

pub(crate) fn tool_call_id(call: &Call) -> acp::ToolCallId {
    acp::ToolCallId::new(tool_id(&call.branch_id, &call.request_id, &call.call_id))
}

pub(crate) fn approval_key(approval: &Approval) -> String {
    key(
        "approval",
        &approval.session_id,
        &approval.branch_id,
        &approval.request_id,
        "",
    )
}

pub(crate) fn retryable(error: &agent_client_protocol::Error) -> bool {
    let Some(data) = error
        .data
        .as_ref()
        .filter(|data| data["code"] == "native_error")
    else {
        return false;
    };
    let app = data["nativeAppError"].as_str();
    if matches!(
        app,
        Some("session_closed" | "operation_interrupted" | "branch_ended" | "question_not_pending")
    ) || (app == Some("session_grants_failed")
        && error.message != "Session grants storage is unavailable")
    {
        return false;
    }
    !matches!(
        error.message.as_str(),
        "Approval is absent or already resolved"
            | "Approval was cancelled"
            | "Approval branch does not exist"
            | "Approval branch has ended"
            | "Server is shutting down"
    )
}

pub(crate) async fn member_approval_detail(
    rpc: &crate::rpc::Rpc,
    approval: &Approval,
) -> Result<MemberApprovalDetail, agent_client_protocol::Error> {
    rpc.typed::<MemberApprovalDetail>(
        MEMBER_APPROVAL_GET,
        json!({
            "sessionId": approval.session_id,
            "branchId": approval.branch_id,
            "requestId": approval.request_id,
        }),
    )
    .await
}

pub(crate) async fn approval(
    cx: ConnectionTo<Client>,
    outbox: crate::outbox::Outbox,
    pending: &ClientRequest,
    approval: Approval,
    cwd: String,
    grantable: bool,
    rpc: crate::rpc::Rpc,
) -> Option<Value> {
    let target = approval.session_id.clone();
    approval_with_detail(
        cx, outbox, pending, &approval, target, true, None, cwd, grantable, rpc,
    )
    .await?
    .ok()
}

pub(crate) struct MemberLookupFailure {
    pub error: agent_client_protocol::Error,
    pub previous: Option<Box<dim_agent_types::MemberApprovalDescriptorView>>,
}

#[allow(
    clippy::too_many_arguments,
    reason = "shares the single v1/v2 approval loop with an explicit target session"
)]
pub(crate) async fn approval_with_detail(
    cx: ConnectionTo<Client>,
    outbox: crate::outbox::Outbox,
    pending: &ClientRequest,
    approval: &Approval,
    target_session: String,
    include_subject: bool,
    initial_detail: Option<Result<MemberApprovalDetail, agent_client_protocol::Error>>,
    cwd: String,
    grantable: bool,
    rpc: crate::rpc::Rpc,
) -> Option<Result<Value, MemberLookupFailure>> {
    let retry = approval.retry.clone();
    let args = |decision: &str, grant_scope: Option<&str>| {
        let mut params = json!({"sessionId":approval.session_id,"branchId":approval.branch_id,"requestId":approval.request_id,"decision":decision});
        if let Some(grant_scope) = grant_scope {
            params["grantScope"] = json!(grant_scope);
        }
        Ok(params)
    };
    let member = approval.call.name == MEMBER_APPROVAL_ALLOW;
    let local = dim_client::is_verified_local_approval(
        approval.env.as_deref(),
        rpc.supports("session.create.envs"),
    );
    let routed = initial_detail.is_some();
    let mut detail = if let Some(initial) = initial_detail {
        Some(initial)
    } else if member {
        Some(member_approval_detail(&rpc, approval).await)
    } else {
        None
    };
    let call_input = Value::Object(approval.call.input.clone());
    let cwd = Path::new(&cwd);
    loop {
        let (title, input, kind, locations, can_allow) = match &detail {
            Some(Ok(MemberApprovalDetail::Pending { descriptor, .. })) => {
                let action = presentation(
                    cwd,
                    &descriptor.call.name,
                    &Value::Object(descriptor.call.input.clone()),
                    descriptor.call.mcp.as_ref(),
                );
                let env_tag = approval
                    .env
                    .as_deref()
                    .map(|env| format!(" [{env}]"))
                    .unwrap_or_default();
                (
                    format!(
                        "{} / {} / {}{env_tag}: {} — {}",
                        approval.branch_id,
                        descriptor.member.agent_id,
                        descriptor.member.branch_id,
                        descriptor.call.name,
                        descriptor.reason
                    ),
                    serde_json::to_value(descriptor).ok()?,
                    action.kind,
                    action.locations,
                    true,
                )
            }
            Some(Ok(MemberApprovalDetail::Ended)) => return Some(args("deny", None)),
            Some(Err(error)) => (
                format!("Cannot review the original member action: {error}. Reject this request."),
                json!({"error":error.to_string()}),
                acp::ToolKind::Other,
                Vec::new(),
                false,
            ),
            None => {
                let action = approval_presentation(
                    cwd,
                    &approval.call.name,
                    &call_input,
                    &approval.reason,
                    approval.call.mcp.as_ref(),
                    approval.grant.as_ref(),
                );
                (
                    action.title,
                    call_input.clone(),
                    action.kind,
                    action.locations,
                    true,
                )
            }
        };
        let resource_request = can_allow && approval.call.name == REQUEST_RESOURCE_ACCESS;
        let file_session_grant = matches!(approval.call.name.as_str(), "read" | "write" | "edit")
            && argument(&call_input, "path").is_some()
            && local;
        let session_grant = can_allow
            && retry.is_none()
            && approval.grant.is_some()
            && (resource_request || (file_session_grant && grantable));
        let allow_once = can_allow && !resource_request;
        macro_rules! options {
            ($wire:ident) => {{
                let mut options = Vec::new();
                if allow_once {
                    options.push($wire::PermissionOption::new(
                        "allow_once",
                        "Allow once",
                        $wire::PermissionOptionKind::AllowOnce,
                    ));
                }
                if session_grant {
                    options.push($wire::PermissionOption::new(
                        ALLOW_SESSION,
                        "Allow for this session",
                        $wire::PermissionOptionKind::AllowAlways,
                    ));
                }
                options.push($wire::PermissionOption::new(
                    "reject_once",
                    "Reject once",
                    $wire::PermissionOptionKind::RejectOnce,
                ));

                options
            }};
        }
        let params = if cx.protocol_version()
            == Some(agent_client_protocol::schema::ProtocolVersion::V2)
        {
            let mut fields = Vec::new();
            if let Some(env) = &approval.env {
                fields.push(("Target environment", env.clone()));
            }
            if let Some(error) = &retry {
                fields.push(("Previous attempt failed", error.clone()));
            }
            if !approval.reason.trim().is_empty() {
                fields.push(("Reason", approval.reason.clone()));
            }
            let call = match &detail {
                Some(Ok(MemberApprovalDetail::Pending { descriptor, .. })) => {
                    fields.push(("Member request reason", descriptor.reason.clone()));
                    &descriptor.call
                }
                _ => &approval.call,
            };
            fields.push(("Tool", call.name.clone()));
            for (name, value) in &call.input {
                fields.push(("Parameter", name.clone()));
                fields.push((
                    "Requested value",
                    value
                        .as_str()
                        .map_or_else(|| value.to_string(), str::to_owned),
                ));
            }
            serde_json::to_value(
                v2::RequestPermissionRequest::new(target_session.as_str(), title, options!(v2))
                    .description(permission_description(fields))
                    .subject(
                        include_subject
                            .then(|| approval.subject_tool())
                            .flatten()
                            .map(|(_, call)| v2::RequestPermissionSubject::from(call)),
                    ),
            )
        } else {
            let mut fields = acp::ToolCallUpdateFields::new()
                .kind(kind)
                .status(acp::ToolCallStatus::Pending)
                .title(title);
            if !locations.is_empty() {
                fields = fields.locations(locations);
            }
            let content = if member {
                let detail = serde_json::to_string_pretty(&input).ok()?;
                Some(match approval.env.as_deref() {
                    Some(env) => format!("Target environment: {env}\n{detail}"),
                    None => detail,
                })
            } else if let Some(error) = &retry {
                Some(error.clone())
            } else if session_grant && file_session_grant && !approval.reason.trim().is_empty() {
                Some(approval.reason.clone())
            } else {
                None
            };
            if let Some(text) = content {
                fields = fields.content(vec![acp::ToolCallContent::from(acp::ContentBlock::Text(
                    acp::TextContent::new(text),
                ))]);
            }
            let call = if retry.is_some() {
                format!("retry:{}", uuid::Uuid::new_v4())
            } else if session_grant {
                format!("session:{}", uuid::Uuid::new_v4())
            } else {
                String::new()
            };
            let tool_call = acp::ToolCallUpdate::new(
                key(
                    "approval",
                    &approval.session_id,
                    &approval.branch_id,
                    &approval.request_id,
                    &call,
                ),
                fields.raw_input(input),
            )
            .meta(permission_meta(&approval.call.name, approval.tool.as_ref()));
            serde_json::to_value(acp::RequestPermissionRequest::new(
                acp::SessionId::new(approval.session_id.as_str()),
                tool_call,
                options!(acp),
            ))
        }
        .ok()?;
        let result = tokio::select! {
            () = pending.stop.cancelled() => return None,
            result = outbox.request(pending, &cx,"session/request_permission",params) => match result {
                Ok(result) => result,
                Err(_) => return member.then(|| args("deny", None)),
            },
        };
        let decision = match result
            .get("outcome")
            .filter(|outcome| outcome["outcome"] == "selected")
            .and_then(|outcome| outcome["optionId"].as_str())
        {
            Some("allow_once") if allow_once => ("allow", None),
            Some(ALLOW_SESSION) if session_grant => ("allow", Some("session")),
            Some("reject_once") => ("deny", None),
            _ => return member.then(|| args("deny", None)),
        };
        if !member || decision.0 == "deny" {
            return Some(args(decision.0, decision.1));
        }
        match (member_approval_detail(&rpc, approval).await, detail) {
            (Ok(MemberApprovalDetail::Pending { .. }), _) => return Some(args("allow", None)),
            (Ok(MemberApprovalDetail::Ended), _) => return Some(args("deny", None)),
            (Err(error), Some(Ok(MemberApprovalDetail::Pending { descriptor, .. }))) if routed => {
                return Some(Err(MemberLookupFailure {
                    error,
                    previous: Some(descriptor),
                }));
            }
            (Err(error), _) => detail = Some(Err(error)),
        }
    }
}

pub(crate) async fn question(
    cx: ConnectionTo<Client>,
    outbox: crate::outbox::Outbox,
    pending: &ClientRequest,
    session: &str,
    call: &Call,
    lody: bool,
) -> Option<Value> {
    macro_rules! form {
        ($wire:ident, $id:expr, $v2:literal) => {{
            let mut schema = $wire::ElicitationSchema::new();
            for (index, question) in call.questions.iter().enumerate() {
                let choices: Vec<_> = question
                    .options
                    .iter()
                    .map(|choice| {
                        $wire::EnumOption::new(choice.label.as_str(), choice.label.as_str())
                            .description(choice.description.clone())
                    })
                    .collect();
                let title = question.header.as_deref().unwrap_or(&question.question);
                let property = if question.multi_select {
                    $wire::ElicitationPropertySchema::Array(
                        $wire::MultiSelectPropertySchema::titled(choices)
                            .title(title)
                            .description(question.question.as_str())
                            .min_items(1)
                            .max_items(question.options.len() as u64),
                    )
                } else {
                    $wire::ElicitationPropertySchema::String(
                        $wire::StringPropertySchema::new()
                            .title(title)
                            .description(question.question.as_str())
                            .one_of(choices),
                    )
                };
                schema = schema.property(format!("q{index}"), property, !question.allow_custom);
                if question.allow_custom {
                    let mut custom = $wire::StringPropertySchema::new()
                        .title(format!("Custom answer: {}", question.question));
                    if lody {
                        custom = custom.meta(crate::lody::elicitation_meta(
                            Some(&format!("q{index}")),
                            $v2,
                        ));
                    }
                    schema = schema.property(format!("custom{index}"), custom, false);
                }
            }
            schema.required.get_or_insert_default();
            let mut request = $wire::CreateElicitationRequest::new(
                $wire::ElicitationFormMode::new(
                    $wire::ElicitationSessionScope::new($wire::SessionId::new(session))
                        .tool_call_id($id),
                    schema,
                ),
                "Answer the agent's questions",
            );
            if lody {
                request = request.meta(crate::lody::elicitation_meta(None, $v2));
            }
            serde_json::to_value(request).ok()?
        }};
    }
    let mut params =
        if cx.protocol_version() == Some(agent_client_protocol::schema::ProtocolVersion::V2) {
            form!(
                v2,
                v2::ToolCallId::new(tool_id(&call.branch_id, &call.request_id, &call.call_id)),
                true
            )
        } else {
            form!(acp, tool_call_id(call), false)
        };
    let serialized = params["requestedSchema"]["properties"]
        .as_object_mut()
        .expect("a serialized schema carries its properties as an object");
    let mut ordered = Map::new();
    for (index, question) in call.questions.iter().enumerate() {
        let name = format!("q{index}");
        let mut property = serialized
            .remove(&name)
            .expect("the schema carries every question it was built from");
        let choices = if question.multi_select {
            &mut property["items"]["anyOf"]
        } else {
            &mut property["oneOf"]
        };
        for choice in choices.as_array_mut().into_iter().flatten() {
            if let Some(choice) = choice.as_object_mut() {
                choice.entry("description").or_insert(Value::Null);
            }
        }
        ordered.insert(name, property);
        if question.allow_custom {
            let name = format!("custom{index}");
            let custom = serialized
                .remove(&name)
                .expect("the schema carries every custom answer it was built from");
            ordered.insert(name, custom);
        }
    }
    params["requestedSchema"]["properties"] = Value::Object(ordered);
    let result: Option<Value> = tokio::select! {
        () = pending.stop.cancelled() => return None,
        result = outbox.request(pending, &cx,"elicitation/create",params) => result.ok(),
    };
    let answers: Option<Vec<_>> = result
        .as_ref()
        .filter(|result| result["action"] == "accept")
        .and_then(|result| result["content"].as_object())
        .and_then(|content| {
            call.questions
                .iter()
                .enumerate()
                .map(|(index, question)| {
                    let selection = content.get(&format!("q{index}"));
                    let selected: Vec<String> = match selection {
                        None => Vec::new(),
                        Some(Value::String(value)) if !question.multi_select || lody => {
                            vec![value.clone()]
                        }
                        Some(Value::Array(values)) if question.multi_select => values
                            .iter()
                            .map(|value| value.as_str().map(str::to_owned))
                            .collect::<Option<_>>()?,
                        _ => return None,
                    };
                    let custom = content
                        .get(&format!("custom{index}"))
                        .and_then(Value::as_str)
                        .filter(|value| !value.trim().is_empty())
                        .map(str::to_owned);
                    if selected.iter().enumerate().any(|(index, value)| {
                        !question.options.iter().any(|choice| &choice.label == value)
                            || selected[..index].contains(value)
                    }) || (custom.is_some() && !question.allow_custom)
                        || (selected.is_empty() && custom.is_none())
                        || (!question.multi_select
                            && selected.len() + usize::from(custom.is_some()) > 1)
                    {
                        return None;
                    }
                    Some(Answer {
                        question_id: question.id.clone(),
                        selected,
                        custom,
                    })
                })
                .collect()
        });
    Some(question::respond(session, call, answers.as_deref()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_approval_meta_keeps_the_name_and_adds_recorded_identity() {
        assert_eq!(
            Value::Object(permission_meta("exec", None)),
            json!({"dim":{"tool":{"name":"exec"}}})
        );
        let tool = ApprovalToolMeta {
            name: "mcp_ops_disk_usage".into(),
            risk: Some(dim_agent_types::PermissionRisk::Unclassified),
            mcp: Some(dim_agent_types::McpToolOrigin {
                source: dim_agent_types::McpToolSource::Temporary,
                server: "ops".into(),
                tool: "disk_usage".into(),
                owner: Some(dim_agent_types::McpToolOwner::Own),
            }),
        };
        assert_eq!(
            Value::Object(permission_meta("ignored", Some(&tool))),
            json!({"dim":{"tool":{
                "name":"mcp_ops_disk_usage",
                "risk":"unclassified",
                "mcp":{"source":"temporary","server":"ops","tool":"disk_usage","owner":"self"}
            }}})
        );
    }

    #[test]
    fn a_member_approval_meta_names_its_tool_and_risk_for_either_detail_path() {
        let tool = ApprovalToolMeta {
            name: "member_approval_allow".into(),
            risk: Some(dim_agent_types::PermissionRisk::Unclassified),
            mcp: None,
        };
        let meta = Value::Object(permission_meta("member_approval_allow", Some(&tool)));
        assert_eq!(
            meta,
            json!({"dim":{"tool":{"name":"member_approval_allow","risk":"unclassified"}}})
        );
        assert!(meta["dim"]["tool"].get("mcp").is_none());
    }
}
