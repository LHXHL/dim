use dim_agent_capabilities::{
    host::session_broadcast::{AttentionSource, SessionNotice, notify},
    methods::{Interruption, MethodCall, MethodDecl, RpcError, SessionMethods, params},
};
use dim_agent_types::PendingRequestSummary;
use rmcp::{
    ErrorData,
    model::{ElicitRequestParams, ElicitResult, ElicitationAction},
};
use rutis::Ctx;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

pub const ELICITATION_NAMESPACE: &str = "session.mcp_elicitation";
pub const ELICITATION_PENDING: &str = "session.mcp_elicitation.pending";
pub const ELICITATION_RESPOND: &str = "session.mcp_elicitation.respond";
pub const ELICITATION_NOTICE_SOURCE: &str = "mcpElicitation";
pub const ELICITATION_REQUESTED_KIND: &str = "elicitationRequested";
pub const ELICITATION_RESOLVED_KIND: &str = "elicitationResolved";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ElicitationMode {
    Form,
    Url,
}

impl ElicitationMode {
    pub(crate) fn feature(self) -> &'static str {
        match self {
            Self::Form => dim_agent_types::MCP_ELICITATION_FORM_FEATURE,
            Self::Url => dim_agent_types::MCP_ELICITATION_URL_FEATURE,
        }
    }
}

type ResponderCheck = dyn Fn(&str, ElicitationMode) -> bool + Send + Sync;

pub(crate) struct ElicitationResponders(Arc<ResponderCheck>);

impl ElicitationResponders {
    pub(crate) fn new(check: Arc<ResponderCheck>) -> Self {
        Self(check)
    }

    pub(crate) fn has_responder(&self, session_id: &str, mode: ElicitationMode) -> bool {
        (self.0)(session_id, mode)
    }
}

#[derive(Clone)]
pub(super) struct CallOrigin {
    pub branch_id: String,
    pub call_id: String,
    pub tool_name: String,
    pub cancel: CancellationToken,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElicitationDecision {
    Accept,
    Decline,
    Cancel,
}

impl From<ElicitationDecision> for ElicitationAction {
    fn from(decision: ElicitationDecision) -> Self {
        match decision {
            ElicitationDecision::Accept => Self::Accept,
            ElicitationDecision::Decline => Self::Decline,
            ElicitationDecision::Cancel => Self::Cancel,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum ElicitationPrompt {
    Form {
        message: String,
        #[serde(rename = "requestedSchema")]
        requested_schema: Value,
    },
    Url {
        message: String,
        url: String,
        #[serde(rename = "elicitationId", skip_serializing_if = "Option::is_none")]
        elicitation_id: Option<String>,
    },
}

impl ElicitationPrompt {
    pub(crate) fn mode(&self) -> ElicitationMode {
        match self {
            Self::Form { .. } => ElicitationMode::Form,
            Self::Url { .. } => ElicitationMode::Url,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingElicitation {
    pub request_id: String,
    pub server_id: String,
    pub branch_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    pub started_at: u64,
    #[serde(flatten)]
    pub prompt: ElicitationPrompt,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PendingReply {
    session_id: String,
    requests: Vec<PendingElicitation>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RespondReply {
    request_id: String,
    action: ElicitationDecision,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RequestedNotice {
    session_id: String,
    #[serde(flatten)]
    request: PendingElicitation,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ResolvedNotice {
    session_id: String,
    request_id: String,
    server_id: String,
    branch_id: String,
    action: ElicitationDecision,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PendingParams {
    session_id: String,
    #[serde(default, deserialize_with = "dim_agent_types::optional_non_null")]
    branch_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RespondParams {
    session_id: String,
    request_id: String,
    action: ElicitationDecision,
    #[serde(default)]
    content: Option<Value>,
}

struct Waiter {
    entry: PendingElicitation,
    validator: Option<Arc<jsonschema::Validator>>,
    sender: oneshot::Sender<ElicitResult>,
}

#[derive(Default)]
struct Waiters {
    closed: bool,
    table: HashMap<String, Waiter>,
}

pub struct McpElicitation {
    ctx: Ctx,
    session_id: String,
    attention: AttentionSource,
    enabled: bool,
    responders: Option<Arc<ElicitationResponders>>,
    waiters: Arc<Mutex<Waiters>>,
}

struct PendingGuard {
    owner: Arc<McpElicitation>,
    request_id: Option<String>,
}

impl PendingGuard {
    fn disarm(&mut self) {
        self.request_id = None;
    }

    fn cancel_now(&mut self) -> bool {
        let Some(request_id) = self.request_id.take() else {
            return false;
        };
        self.owner.remove_cancelled(&request_id)
    }
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        if let Some(request_id) = self.request_id.take() {
            self.owner.remove_cancelled(&request_id);
        }
    }
}

impl McpElicitation {
    pub(super) fn new(
        ctx: &Ctx,
        session_id: String,
        enabled: bool,
        responders: Option<Arc<ElicitationResponders>>,
    ) -> Arc<Self> {
        let attention = AttentionSource::new(ctx, &session_id);
        Arc::new(Self {
            ctx: ctx.clone(),
            session_id,
            attention,
            enabled,
            responders,
            waiters: Arc::new(Mutex::new(Waiters::default())),
        })
    }

    pub(super) fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub(super) fn has_responder(&self, mode: ElicitationMode) -> bool {
        self.responders
            .as_ref()
            .is_some_and(|responders| responders.has_responder(&self.session_id, mode))
    }

    pub(super) fn cancel_unanswered(&self) {
        let form_supported = self.has_responder(ElicitationMode::Form);
        let url_supported = self.has_responder(ElicitationMode::Url);
        if form_supported && url_supported {
            return;
        }
        let drained: Vec<PendingElicitation> = {
            let mut waiters = self.waiters.lock().unwrap();
            let remove_ids: Vec<String> = waiters
                .table
                .iter()
                .filter_map(|(id, waiter)| {
                    let supported = match waiter.entry.prompt.mode() {
                        ElicitationMode::Form => form_supported,
                        ElicitationMode::Url => url_supported,
                    };
                    (!supported).then(|| id.clone())
                })
                .collect();
            remove_ids
                .into_iter()
                .filter_map(|id| waiters.table.remove(&id).map(|waiter| waiter.entry))
                .collect()
        };
        if drained.is_empty() {
            return;
        }
        for entry in drained {
            self.emit_resolved(&entry, ElicitationDecision::Cancel);
        }
        self.attention.changed();
    }

    pub(super) fn close(&self) {
        let drained: Vec<PendingElicitation> = {
            let mut waiters = self.waiters.lock().unwrap();
            waiters.closed = true;
            waiters
                .table
                .drain()
                .map(|(_, waiter)| waiter.entry)
                .collect()
        };
        if drained.is_empty() {
            return;
        }
        for entry in drained {
            self.emit_resolved(&entry, ElicitationDecision::Cancel);
        }
        self.attention.changed();
    }

    pub(crate) fn pending_summary(&self) -> PendingRequestSummary {
        let waiters = self.waiters.lock().unwrap();
        PendingRequestSummary::from_start_times(
            waiters.table.values().map(|waiter| waiter.entry.started_at),
        )
    }

    pub(crate) fn pending_by_branch(&self) -> BTreeMap<String, PendingRequestSummary> {
        let waiters = self.waiters.lock().unwrap();
        let mut branches = BTreeMap::<String, PendingRequestSummary>::new();
        for waiter in waiters.table.values() {
            branches
                .entry(waiter.entry.branch_id.clone())
                .or_default()
                .include(waiter.entry.started_at);
        }
        branches
    }

    pub(super) fn register_methods(
        self: &Arc<Self>,
        methods: &SessionMethods,
        ctx: &Ctx,
    ) -> rutis::Result<()> {
        let owner = self.clone();
        SessionMethods::register_handler(
            methods,
            ctx,
            ELICITATION_NAMESPACE,
            vec![
                MethodDecl::new(ELICITATION_PENDING, false, Interruption::Report),
                MethodDecl::new(ELICITATION_RESPOND, true, Interruption::Report),
            ],
            Arc::new(move |call, _, _| {
                let owner = owner.clone();
                let MethodCall { method, params, .. } = call;
                Box::pin(async move {
                    match method.as_str() {
                        ELICITATION_PENDING => owner.pending(params),
                        ELICITATION_RESPOND => owner.respond(params),
                        _ => Err(RpcError::unknown_method()),
                    }
                })
            }),
        )
    }

    pub(super) async fn elicit(
        self: &Arc<Self>,
        server_id: String,
        origin: Option<CallOrigin>,
        request: ElicitRequestParams,
        request_cancel: CancellationToken,
        server_stopping: CancellationToken,
    ) -> std::result::Result<ElicitResult, ErrorData> {
        if !self.enabled {
            return Ok(ElicitResult::new(ElicitationAction::Decline));
        }
        let Some(origin) = origin else {
            return Ok(ElicitResult::new(ElicitationAction::Decline));
        };
        let ParsedRequest { prompt, validator } = match parse_request(request)? {
            Some(parsed) => parsed,
            None => return Ok(ElicitResult::new(ElicitationAction::Decline)),
        };
        let mode = prompt.mode();
        if !self.has_responder(mode) {
            return Ok(ElicitResult::new(ElicitationAction::Decline));
        }
        let origin_cancel = origin.cancel;
        if request_cancel.is_cancelled()
            || server_stopping.is_cancelled()
            || origin_cancel.is_cancelled()
        {
            return Ok(ElicitResult::new(ElicitationAction::Cancel));
        }

        let request_id = uuid::Uuid::new_v4().to_string();
        let entry = PendingElicitation {
            request_id: request_id.clone(),
            server_id,
            branch_id: origin.branch_id,
            call_id: Some(origin.call_id),
            tool_name: Some(origin.tool_name),
            started_at: dim_agent_runtime::core::unix_millis(),
            prompt,
        };
        let (sender, mut receiver) = oneshot::channel();
        {
            let mut waiters = self.waiters.lock().unwrap();
            if waiters.closed {
                return Ok(ElicitResult::new(ElicitationAction::Cancel));
            }
            waiters.table.insert(
                request_id.clone(),
                Waiter {
                    entry: entry.clone(),
                    validator,
                    sender,
                },
            );
        }
        if !self.has_responder(mode) {
            let removed = self.waiters.lock().unwrap().table.remove(&request_id);
            return Ok(ElicitResult::new(if removed.is_some() {
                ElicitationAction::Decline
            } else {
                ElicitationAction::Cancel
            }));
        }
        let mut guard = PendingGuard {
            owner: self.clone(),
            request_id: Some(request_id),
        };
        self.emit_requested(&entry);
        self.attention.changed();

        let answer = tokio::select! {
            biased;
            answer = &mut receiver => {
                guard.disarm();
                answer
            }
            _ = request_cancel.cancelled() => {
                if guard.cancel_now() {
                    return Ok(ElicitResult::new(ElicitationAction::Cancel));
                }
                receiver.await
            }
            _ = server_stopping.cancelled() => {
                if guard.cancel_now() {
                    return Ok(ElicitResult::new(ElicitationAction::Cancel));
                }
                receiver.await
            }
            _ = origin_cancel.cancelled() => {
                if guard.cancel_now() {
                    return Ok(ElicitResult::new(ElicitationAction::Cancel));
                }
                receiver.await
            }
        };
        Ok(answer.unwrap_or_else(|_| ElicitResult::new(ElicitationAction::Cancel)))
    }

    fn remove_cancelled(&self, request_id: &str) -> bool {
        let removed = self.waiters.lock().unwrap().table.remove(request_id);
        let Some(waiter) = removed else {
            return false;
        };
        self.emit_resolved(&waiter.entry, ElicitationDecision::Cancel);
        self.attention.changed();
        true
    }

    fn pending(&self, value: Value) -> Result<Value, RpcError> {
        let input: PendingParams = params(value)?;
        if input.session_id != self.session_id {
            return Err(RpcError::invalid("sessionId must match the target Session"));
        }
        let waiters = self.waiters.lock().unwrap();
        let mut requests: Vec<PendingElicitation> = waiters
            .table
            .values()
            .filter(|waiter| {
                input
                    .branch_id
                    .as_deref()
                    .is_none_or(|branch| waiter.entry.branch_id == branch)
            })
            .map(|waiter| waiter.entry.clone())
            .collect();
        requests.sort_by(|a, b| {
            a.started_at
                .cmp(&b.started_at)
                .then_with(|| a.request_id.cmp(&b.request_id))
        });
        Ok(to_value(PendingReply {
            session_id: self.session_id.clone(),
            requests,
        }))
    }

    fn respond(&self, value: Value) -> Result<Value, RpcError> {
        let input: RespondParams = params(value)?;
        if input.session_id != self.session_id {
            return Err(RpcError::invalid("sessionId must match the target Session"));
        }
        if input.action != ElicitationDecision::Accept && input.content.is_some() {
            return Err(RpcError::invalid(
                "content is only valid when action is accept",
            ));
        }
        let mut waiters = self.waiters.lock().unwrap();
        let waiter = waiters.table.get(&input.request_id).ok_or_else(|| {
            RpcError::app(
                -32000,
                "elicitation_not_pending",
                "No MCP elicitation request is waiting for this response",
            )
        })?;
        let result = match (&waiter.entry.prompt, input.action) {
            (ElicitationPrompt::Form { .. }, ElicitationDecision::Accept) => {
                let Some(content) = input.content else {
                    return Err(RpcError::invalid(
                        "accepting a form elicitation requires a JSON object content",
                    ));
                };
                if !content.is_object() {
                    return Err(RpcError::invalid(
                        "elicitation form content must be a JSON object",
                    ));
                }
                if let Some(validator) = &waiter.validator
                    && let Err(error) = validator.validate(&content)
                {
                    return Err(RpcError::invalid(format!(
                        "elicitation form content failed schema validation: {error}"
                    )));
                }
                ElicitResult::new(ElicitationAction::Accept).with_content(content)
            }
            (ElicitationPrompt::Url { .. }, ElicitationDecision::Accept) => {
                if input.content.is_some() {
                    return Err(RpcError::invalid(
                        "URL elicitation does not accept form content",
                    ));
                }
                ElicitResult::new(ElicitationAction::Accept)
            }
            (_, decision) => ElicitResult::new(decision.into()),
        };
        let waiter = waiters
            .table
            .remove(&input.request_id)
            .expect("checked elicitation waiter");
        drop(waiters);
        self.emit_resolved(&waiter.entry, input.action);
        self.attention.changed();
        let _ = waiter.sender.send(result);
        Ok(to_value(RespondReply {
            request_id: input.request_id,
            action: input.action,
        }))
    }

    fn emit_requested(&self, request: &PendingElicitation) {
        notify(
            &self.ctx,
            &self.session_id,
            SessionNotice {
                source: ELICITATION_NOTICE_SOURCE.to_owned(),
                kind: ELICITATION_REQUESTED_KIND.to_owned(),
                data: to_value(RequestedNotice {
                    session_id: self.session_id.clone(),
                    request: request.clone(),
                }),
            },
        );
    }

    fn emit_resolved(&self, request: &PendingElicitation, action: ElicitationDecision) {
        notify(
            &self.ctx,
            &self.session_id,
            SessionNotice {
                source: ELICITATION_NOTICE_SOURCE.to_owned(),
                kind: ELICITATION_RESOLVED_KIND.to_owned(),
                data: to_value(ResolvedNotice {
                    session_id: self.session_id.clone(),
                    request_id: request.request_id.clone(),
                    server_id: request.server_id.clone(),
                    branch_id: request.branch_id.clone(),
                    action,
                }),
            },
        );
    }
}

struct ParsedRequest {
    prompt: ElicitationPrompt,
    validator: Option<Arc<jsonschema::Validator>>,
}

fn parse_request(
    request: ElicitRequestParams,
) -> std::result::Result<Option<ParsedRequest>, ErrorData> {
    match request {
        ElicitRequestParams::FormElicitationParams {
            message,
            requested_schema,
            ..
        } => {
            let schema_value = serde_json::to_value(&requested_schema).map_err(|error| {
                ErrorData::invalid_params(format!("invalid elicitation schema: {error}"), None)
            })?;
            let validator = jsonschema::validator_for(&schema_value).map_err(|error| {
                ErrorData::invalid_params(format!("invalid elicitation schema: {error}"), None)
            })?;
            Ok(Some(ParsedRequest {
                prompt: ElicitationPrompt::Form {
                    message,
                    requested_schema: schema_value,
                },
                validator: Some(Arc::new(validator)),
            }))
        }
        ElicitRequestParams::UrlElicitationParams {
            message,
            url,
            elicitation_id,
            ..
        } => {
            let parsed = reqwest_mcp::Url::parse(&url)
                .map_err(|_| ErrorData::invalid_params("invalid elicitation URL", None))?;
            if !matches!(parsed.scheme(), "http" | "https") || parsed.host().is_none() {
                return Err(ErrorData::invalid_params(
                    "URL elicitation requires an http or https URL",
                    None,
                ));
            }
            Ok(Some(ParsedRequest {
                prompt: ElicitationPrompt::Url {
                    message,
                    url,
                    elicitation_id: (!elicitation_id.is_empty()).then_some(elicitation_id),
                },
                validator: None,
            }))
        }
        _ => Ok(None),
    }
}

fn to_value(payload: impl Serialize) -> Value {
    serde_json::to_value(payload).expect("MCP elicitation payload serializes")
}
