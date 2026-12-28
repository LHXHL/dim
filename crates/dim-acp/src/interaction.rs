use crate::outbox::ClientRequest;
use crate::projection::{approval_presentation, argument, presentation, tool_id};
use agent_client_protocol::{Client, ConnectionTo, v1::schema as acp, v2::schema as v2};
use dim_agent_types::{
    ApprovalCallView, ApprovalToolMeta, BranchSource, MEMBER_APPROVAL_ALLOW, MEMBER_APPROVAL_GET,
    MemberApprovalDetail, grant::SessionGrant,
};
use dim_client::question::{self, Answer, Call};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::path::{Component, Path, PathBuf};

const REQUEST_RESOURCE_ACCESS: &str = "request_resource_access";
const ALLOW_SESSION: &str = "allow_session";

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Approval {
    pub session_id: String,
    pub branch_id: String,
    pub request_id: String,
    pub source: Option<BranchSource>,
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
    pub(crate) fn source_tool(&self) -> Option<(&str, String)> {
        match self.source.as_ref()? {
            BranchSource::Tool {
                turn_id,
                request_id,
                call_id,
            } => Some((turn_id, tool_id(&self.branch_id, request_id, call_id))),
            BranchSource::Host { .. } | BranchSource::User { .. } => None,
        }
    }

    fn command_cwd(&self, cwd: &Path) -> Option<PathBuf> {
        let Some(value) = self.call.input.get("cwd") else {
            return cwd.is_absolute().then(|| cwd.to_owned());
        };
        let path = value.as_str()?;
        if path.starts_with('~') || (cfg!(windows) && path.starts_with('/')) {
            return None;
        }
        let mut resolved = PathBuf::new();
        for component in cwd.join(path).components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir => {
                    resolved.pop();
                }
                other => resolved.push(other),
            }
        }
        resolved.is_absolute().then_some(resolved)
    }

    fn subject(&self, cwd: &Path, local: bool) -> Option<v2::RequestPermissionSubject> {
        let id = self.source_tool().map(|(_, id)| id);
        if local
            && matches!(self.call.name.as_str(), "exec" | "execute")
            && let Some(command) = self.call.input.get("command").and_then(Value::as_str)
            && let Some(cwd) = self.command_cwd(cwd)
        {
            return Some(
                v2::CommandPermissionSubject::new(command, cwd)
                    .tool_call_id(id.map(v2::ToolCallId::new))
                    .into(),
            );
        }
        Some(
            v2::ToolCallUpdate::new(id?)
                .name(self.call.name.clone())
                .raw_input(Value::Object(self.call.input.clone()))
                .into(),
        )
    }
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
        Some("session_closed" | "service_reloading" | "operation_interrupted" | "branch_ended")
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

pub(crate) async fn approval(
    cx: ConnectionTo<Client>,
    outbox: crate::outbox::Outbox,
    pending: &ClientRequest,
    approval: Approval,
    cwd: String,
    grantable: bool,
    rpc: crate::rpc::Rpc,
) -> Option<Value> {
    let retry = approval.retry.clone();
    let args = |decision: &str, grant_scope: Option<&str>| {
        let mut params = json!({"sessionId":approval.session_id,"branchId":approval.branch_id,"requestId":approval.request_id,"decision":decision});
        if let Some(grant_scope) = grant_scope {
            params["grantScope"] = json!(grant_scope);
        }
        params
    };
    let member = approval.call.name == MEMBER_APPROVAL_ALLOW;
    let local = dim_client::is_verified_local_approval(
        approval.env.as_deref(),
        rpc.supports("session.create.envs"),
    );
    let detail_params = json!({"sessionId":approval.session_id,"branchId":approval.branch_id,"requestId":approval.request_id});
    let mut detail = if member {
        Some(
            rpc.typed::<MemberApprovalDetail>(MEMBER_APPROVAL_GET, detail_params.clone())
                .await,
        )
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
            let mut description = Vec::new();
            if let Some(env) = &approval.env {
                description.push(format!("Target environment: {env}"));
            }
            if let Some(error) = &retry {
                description.push(format!("Previous attempt failed: {error}"));
            }
            if !approval.reason.trim().is_empty() {
                description.push(approval.reason.clone());
            }
            let member_call = match &detail {
                Some(Ok(MemberApprovalDetail::Pending { descriptor, .. })) => {
                    description.push(descriptor.reason.clone());
                    Some(&descriptor.call)
                }
                _ => None,
            };
            let call = member_call.unwrap_or(&approval.call);
            description.push(format!("Tool: {}", call.name));
            for (name, value) in &call.input {
                let value = value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_owned);
                description.push(format!("{name}: {value}"));
            }
            serde_json::to_value(
                v2::RequestPermissionRequest::new(
                    approval.session_id.as_str(),
                    title,
                    options!(v2),
                )
                .description(description.join("\n"))
                .subject(approval.subject(cwd, local)),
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
        detail = Some(
            rpc.typed::<MemberApprovalDetail>(MEMBER_APPROVAL_GET, detail_params.clone())
                .await,
        );
        if matches!(detail, Some(Ok(MemberApprovalDetail::Pending { .. }))) {
            return Some(args("allow", None));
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
        ($wire:ident, $id:expr) => {{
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
                        custom =
                            custom.meta(crate::lody::elicitation_meta(Some(&format!("q{index}"))));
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
                request = request.meta(crate::lody::elicitation_meta(None));
            }
            serde_json::to_value(request).ok()?
        }};
    }
    let mut params =
        if cx.protocol_version() == Some(agent_client_protocol::schema::ProtocolVersion::V2) {
            form!(
                v2,
                v2::ToolCallId::new(tool_id(&call.branch_id, &call.request_id, &call.call_id))
            )
        } else {
            form!(acp, tool_call_id(call))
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
