use crate::{
    host::{CancelledFn, call_until_cancelled},
    host_platform::HostPlatform,
    mcp_names::LegacyAlias,
    permission::{
        AdmitDecisionRequest, Decision, DecisionError, GrantEligibility, Permission,
        PermissionState,
    },
    session_broadcast::AttentionSource,
    session_grants::{BoundGrantTarget, SessionGrantsHost},
    tool_registry::McpBindingOwner,
    workspace_tools::is_human_required_tool,
};
use dim_agent_runtime::{
    AgentError, CAPABILITY_RELOADING, Dispatcher, Names, QueryComparison, QueryFilter,
    QueryOperand, QueryOutput, QueryPage, QuerySelect, QuerySpec, QueryValue, StateCell, Timeline,
    TimelineQuery, TimelineQueryScope,
};
use dim_agent_types::{
    AgentEvent, ApprovalCallData, ApprovalCancelledData, ApprovalDecision, ApprovalRequestData,
    ApprovalRespondData, ApprovalToolMeta, BranchSource, EventDraft, EventKind, McpToolOrigin,
    McpToolOwner, McpToolSource, PendingRequestSummary, PermissionRisk,
    grant::{GrantMode, GrantScope},
};
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis::{Ctx, Error};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    num::NonZeroU64,
    sync::{Arc, Mutex},
};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

const CANCELLED: &str = "Tool execution cancelled";

const SETTLED_TOOL_META: usize = 64;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AdmitRequest {
    pub call: ApprovalCallData,
    pub source: BranchSource,
    pub risk: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PromptRequest {
    pub call: ApprovalCallData,
    pub source: BranchSource,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
}

#[derive(Clone)]
pub struct ApprovalToolIdentity {
    meta: ApprovalToolMeta,
    owner: Option<McpBindingOwner>,
}
impl ApprovalToolIdentity {
    pub fn for_reader(&self, recipient: &str) -> ApprovalToolMeta {
        let mut meta = self.meta.clone();
        if let Some(mcp) = meta.mcp.as_mut()
            && mcp.source == McpToolSource::Temporary
        {
            mcp.owner = Some(
                self.owner
                    .as_ref()
                    .map_or(McpToolOwner::Unknown, |owner| owner.resolve(recipient)),
            );
        }
        meta
    }
    pub fn meta(&self) -> &ApprovalToolMeta {
        &self.meta
    }
}

#[derive(Clone, Default)]
pub struct ApprovalToolMetas(BTreeMap<String, ApprovalToolIdentity>);
impl ApprovalToolMetas {
    pub fn get(&self, approval_id: &str) -> Option<&ApprovalToolIdentity> {
        self.0.get(approval_id)
    }
    fn insert(&mut self, approval_id: String, identity: ApprovalToolIdentity) {
        self.0.insert(approval_id, identity);
    }
    fn remove(&mut self, approval_id: &str) {
        self.0.remove(approval_id);
    }
}

impl AdmitRequest {
    pub fn new(call: ApprovalCallData, source: BranchSource, risk: Option<&str>) -> Self {
        Self {
            call,
            source,
            risk: risk.map(str::to_owned),
            env: None,
        }
    }

    pub fn with_env(mut self, env: Option<String>) -> Self {
        self.env = env;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AdmitError {
    #[error("{reason}")]
    Denied { reason: String },
    #[error("{reason}")]
    Cancelled { reason: String },
    #[error("branch is closed")]
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DecideRequest {
    pub approval_id: String,
    pub decision: ApprovalDecision,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub delegated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_scope: Option<GrantScope>,
}

impl DecideRequest {
    pub fn new(approval_id: impl Into<String>, decision: ApprovalDecision) -> Self {
        Self {
            approval_id: approval_id.into(),
            decision,
            delegated: false,
            grant_scope: None,
        }
    }

    pub fn delegated(approval_id: impl Into<String>, decision: ApprovalDecision) -> Self {
        Self {
            approval_id: approval_id.into(),
            decision,
            delegated: true,
            grant_scope: None,
        }
    }

    pub fn with_grant_scope(mut self, scope: GrantScope) -> Self {
        self.grant_scope = Some(scope);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DecideError {
    #[error("Approval is absent or already resolved")]
    Unknown,
    #[error("Approval was cancelled")]
    Cancelled,
    #[error("Approval requires a direct human decision")]
    HumanRequired,
    #[error("{reason}")]
    InvalidGrant { reason: String },
    #[error("{reason}")]
    GrantFailed { reason: String },
    #[error("branch is closed")]
    Closed,
}

impl From<crate::permission::DecisionError> for AdmitError {
    fn from(error: crate::permission::DecisionError) -> Self {
        match error {
            crate::permission::DecisionError::Cancelled { reason } => Self::Cancelled { reason },
            crate::permission::DecisionError::Closed => Self::Closed,
        }
    }
}

struct PendingGrantCommit {
    scope: GrantScope,
    target: BoundGrantTarget,
    reply: oneshot::Sender<Result<(), DecideError>>,
}

struct SettledDecision {
    decision: ApprovalDecision,
    grant: Option<PendingGrantCommit>,
}

struct PendingResponse {
    waiter: oneshot::Sender<Result<(), DecideError>>,
    grant_scope: Option<GrantScope>,
}

struct Pending {
    sequence: u64,
    started_at: u64,
    request: ApprovalRequestData,
    human_required: bool,
    grant: GrantEligibility,
    cancel: CancellationToken,
    response: oneshot::Sender<Option<SettledDecision>>,
}

#[derive(Default)]
struct Inner {
    closed: bool,
    pending: Vec<Pending>,
    responses: HashMap<String, PendingResponse>,
    settled: VecDeque<String>,
}

pub struct Approval {
    attention: AttentionSource,
    timeline: Arc<Timeline>,
    dispatcher: Arc<Dispatcher>,
    permission: Arc<Permission>,
    policy: Arc<StateCell<PermissionState>>,
    metas: Arc<StateCell<ApprovalToolMetas>>,
    ctx: Ctx,
    grants: Option<Key<SessionGrantsHost>>,
    platform: Option<Key<HostPlatform>>,
    inner: Mutex<Inner>,
}
#[rutis::service]
impl Approval {
    pub fn pending(&self) -> Vec<ApprovalRequestData> {
        self.inner
            .lock()
            .unwrap()
            .pending
            .iter()
            .map(|item| item.request.clone())
            .collect()
    }
    pub fn pending_summary(&self) -> PendingRequestSummary {
        let inner = self.inner.lock().unwrap();
        let published = self.timeline.sequence();
        PendingRequestSummary::from_start_times(
            inner
                .pending
                .iter()
                .filter(|request| request.sequence <= published)
                .map(|request| request.started_at),
        )
    }
    pub async fn decide(&self, request: DecideRequest) -> std::result::Result<(), DecideError> {
        {
            let inner = self.inner.lock().unwrap();
            if inner.closed {
                return Err(DecideError::Closed);
            }
            let Some(item) = inner
                .pending
                .iter()
                .find(|item| item.request.approval_id == request.approval_id)
            else {
                return Err(DecideError::Unknown);
            };
            if item.human_required && request.delegated {
                return Err(DecideError::HumanRequired);
            }
            if request.grant_scope.is_some() {
                if request.decision != ApprovalDecision::Allow {
                    return Err(DecideError::InvalidGrant {
                        reason: "grantScope is only valid when decision is allow".into(),
                    });
                }
                if request.delegated {
                    return Err(DecideError::HumanRequired);
                }
                if let GrantEligibility::Unsupported(reason) = &item.grant {
                    return Err(DecideError::InvalidGrant {
                        reason: (*reason).into(),
                    });
                }
                if self
                    .grants
                    .as_ref()
                    .and_then(|key| self.ctx.get_at(key))
                    .is_none()
                {
                    return Err(DecideError::GrantFailed {
                        reason: "Session grants storage is unavailable".into(),
                    });
                }
            }
        }
        let (waiter, result) = oneshot::channel();
        let id = uuid::Uuid::now_v7().to_string();
        {
            let mut inner = self.inner.lock().unwrap();
            if inner.closed {
                return Err(DecideError::Closed);
            }
            inner.responses.insert(
                id.clone(),
                PendingResponse {
                    waiter,
                    grant_scope: request.grant_scope,
                },
            );
            let committed = self.timeline.append(
                EventDraft::from(EventKind::ApprovalRespond(ApprovalRespondData {
                    approval_id: request.approval_id,
                    decision: request.decision,
                }))
                .with_id(id.clone()),
            );
            if committed.is_err() {
                inner.responses.remove(&id);
                return Err(DecideError::Closed);
            }
        }
        result.await.unwrap_or(Err(DecideError::Closed))
    }
    pub async fn admit(
        &self,
        request: AdmitRequest,
        cancelled: CancelledFn,
    ) -> Result<(), AdmitError> {
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        call_until_cancelled(
            cancelled,
            cancel.clone(),
            self.admit_inner(request, None, None, None, &cancel),
        )
        .await
    }

    pub async fn prompt(
        &self,
        request: PromptRequest,
        cancelled: CancelledFn,
    ) -> Result<(), AdmitError> {
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        call_until_cancelled(
            cancelled,
            cancel.clone(),
            self.prompt_inner(request, &cancel),
        )
        .await
    }

    async fn prompt_inner(
        &self,
        request: PromptRequest,
        cancel: &CancellationToken,
    ) -> Result<(), AdmitError> {
        if self.inner.lock().unwrap().closed {
            return Err(AdmitError::Closed);
        }
        if cancel.is_cancelled() {
            return Err(AdmitError::Cancelled {
                reason: CANCELLED.into(),
            });
        }
        let PromptRequest {
            call,
            source,
            reason,
            risk,
            env,
        } = request;
        let tool = ApprovalToolIdentity {
            meta: ApprovalToolMeta {
                name: call.name.clone(),
                risk: Some(PermissionRisk::of(risk.as_deref())),
                mcp: None,
            },
            owner: None,
        };
        let (response, mut received) = oneshot::channel();
        let committed = {
            let mut inner = self.inner.lock().unwrap();
            if inner.closed {
                return Err(AdmitError::Closed);
            }
            let approval_id = uuid::Uuid::new_v4().to_string();
            let mut metas = self.metas.get();
            metas.insert(approval_id.clone(), tool);
            self.metas.set(metas);
            let committed = self.timeline.append(
                EventKind::ApprovalRequest(ApprovalRequestData {
                    approval_id: approval_id.clone(),
                    source,
                    call,
                    reason,
                    env,
                })
                .into(),
            );
            if let Ok(event) = &committed {
                let EventKind::ApprovalRequest(data) = &event.kind else {
                    unreachable!("an approval request keeps its kind");
                };
                inner.pending.push(Pending {
                    sequence: event.sequence,
                    started_at: event.create_at,
                    request: data.clone(),
                    human_required: false,
                    grant: GrantEligibility::Unsupported(
                        "grantScope is not supported for this approval",
                    ),
                    cancel: cancel.clone(),
                    response,
                });
            } else {
                let mut metas = self.metas.get();
                metas.remove(&approval_id);
                self.metas.set(metas);
            }
            committed
        };
        let event = match committed {
            Ok(event) => event,
            Err(error) => {
                return Err(match error {
                    AgentError::Closed(_) => AdmitError::Closed,
                    AgentError::Cancelled(_) => AdmitError::Cancelled {
                        reason: error.to_string(),
                    },
                    error => AdmitError::Denied {
                        reason: error.to_string(),
                    },
                });
            }
        };
        let EventKind::ApprovalRequest(data) = &event.kind else {
            unreachable!("an approval request keeps its kind");
        };
        let response = async {
            tokio::select! {
                answer = &mut received => return answer,
                published = self.timeline.published(event.sequence) => {
                    if published.is_ok() {
                        self.attention.changed();
                    }
                }
            }
            received.await
        };
        tokio::pin!(response);
        let approval_id = &data.approval_id;
        let mut pending = PendingDrop {
            approval: self,
            approval_id: approval_id.clone(),
            armed: true,
        };
        let decision = tokio::select! {
            biased;
            decision = &mut response => decision,
            _ = cancel.cancelled() => {
                self.cancel_pending(approval_id);
                return Err(AdmitError::Cancelled {
                    reason: CANCELLED.into(),
                });
            }
        };
        pending.disarm();
        match decision {
            Err(_) => Err(AdmitError::Closed),
            Ok(None) => Err(AdmitError::Cancelled {
                reason: CANCELLED.into(),
            }),
            Ok(Some(SettledDecision {
                decision: ApprovalDecision::Deny,
                grant,
            })) => {
                if let Some(commit) = grant {
                    let _ = commit.reply.send(Err(DecideError::InvalidGrant {
                        reason: "grantScope is only valid when decision is allow".into(),
                    }));
                }
                Err(AdmitError::Denied {
                    reason: "Tool execution denied by user".into(),
                })
            }
            Ok(Some(SettledDecision {
                decision: ApprovalDecision::Allow,
                grant,
            })) => {
                if let Some(commit) = grant {
                    let _ = commit.reply.send(Err(DecideError::InvalidGrant {
                        reason: "grantScope is not supported for this approval".into(),
                    }));
                }
                if cancel.is_cancelled() {
                    self.cancelled(approval_id, CANCELLED);
                    Err(AdmitError::Cancelled {
                        reason: CANCELLED.into(),
                    })
                } else {
                    Ok(())
                }
            }
        }
    }

    pub(crate) async fn admit_pinned(
        &self,
        request: AdmitRequest,
        mcp_origin: Option<McpToolOrigin>,
        mcp_owner: Option<McpBindingOwner>,
        pinned_legacy: LegacyAlias,
        cancel: &CancellationToken,
    ) -> Result<(), AdmitError> {
        self.admit_inner(request, mcp_origin, mcp_owner, Some(pinned_legacy), cancel)
            .await
    }

    async fn admit_inner(
        &self,
        request: AdmitRequest,
        mcp_origin: Option<McpToolOrigin>,
        mcp_owner: Option<McpBindingOwner>,
        pinned: Option<LegacyAlias>,
        cancel: &CancellationToken,
    ) -> Result<(), AdmitError> {
        if self.inner.lock().unwrap().closed {
            return Err(AdmitError::Closed);
        }
        let AdmitRequest {
            call,
            source,
            risk,
            env,
        } = request;
        let risk = risk.as_deref();
        let mut policies = self.policy.subscribe();
        let evaluation = self
            .permission
            .evaluate_admission(
                &AdmitDecisionRequest {
                    call: call.clone(),
                    risk: risk.map(str::to_owned),
                    source: source.clone(),
                },
                cancel,
                pinned.as_ref(),
            )
            .await?;
        let admission = evaluation.reply;
        let bound_grant = evaluation.grant;
        let reason = match admission.decision {
            Decision::Allow if cancel.is_cancelled() => {
                return Err(AdmitError::Cancelled {
                    reason: CANCELLED.into(),
                });
            }
            Decision::Allow => return Ok(()),
            Decision::Deny { reason } => return Err(AdmitError::Denied { reason }),
            Decision::Ask { reason } => reason,
        };
        if cancel.is_cancelled() {
            return Err(AdmitError::Cancelled {
                reason: CANCELLED.into(),
            });
        }
        let checked = call.clone();
        let human_required = is_human_required_tool(&call.name);
        let tool = ApprovalToolIdentity {
            meta: ApprovalToolMeta {
                name: call.name.clone(),
                risk: Some(PermissionRisk::of(risk)),
                mcp: mcp_origin,
            },
            owner: mcp_owner,
        };
        let (response, mut received) = oneshot::channel();
        let committed = {
            // Holding the lock across the write keeps the request and its
            // pending entry together: a response or close sees both or neither.
            let mut inner = self.inner.lock().unwrap();
            if inner.closed {
                return Err(AdmitError::Closed);
            }
            // The tool identity is in place before the request can publish,
            // so a projection of the request always finds it.
            let approval_id = uuid::Uuid::new_v4().to_string();
            let mut metas = self.metas.get();
            metas.insert(approval_id.clone(), tool);
            self.metas.set(metas);
            let committed = self.timeline.append(
                EventKind::ApprovalRequest(ApprovalRequestData {
                    approval_id: approval_id.clone(),
                    source,
                    call,
                    reason,
                    env,
                })
                .into(),
            );
            if let Ok(event) = &committed {
                let EventKind::ApprovalRequest(data) = &event.kind else {
                    unreachable!("an approval request keeps its kind");
                };
                inner.pending.push(Pending {
                    sequence: event.sequence,
                    started_at: event.create_at,
                    request: data.clone(),
                    human_required,
                    grant: bound_grant,
                    cancel: cancel.clone(),
                    response,
                });
            } else {
                let mut metas = self.metas.get();
                metas.remove(&approval_id);
                self.metas.set(metas);
            }
            committed
        };
        let event = match committed {
            Ok(event) => event,
            Err(error) => {
                return Err(match error {
                    AgentError::Closed(_) => AdmitError::Closed,
                    AgentError::Cancelled(_) => AdmitError::Cancelled {
                        reason: error.to_string(),
                    },
                    error => AdmitError::Denied {
                        reason: error.to_string(),
                    },
                });
            }
        };
        let EventKind::ApprovalRequest(data) = &event.kind else {
            unreachable!("an approval request keeps its kind");
        };
        let response = async {
            tokio::select! {
                answer = &mut received => return answer,
                published = self.timeline.published(event.sequence) => {
                    if published.is_ok() {
                        self.attention.changed();
                    }
                }
            }
            received.await
        };
        tokio::pin!(response);
        let approval_id = &data.approval_id;
        let mut pending = PendingDrop {
            approval: self,
            approval_id: approval_id.clone(),
            armed: true,
        };
        let mut recheck = false;
        let decision = loop {
            tokio::select! {
                biased;
                decision = &mut response => break decision,
                _ = cancel.cancelled() => {
                    self.cancel_pending(approval_id);
                    return Err(AdmitError::Cancelled { reason: CANCELLED.into() });
                }
                decision = async {
                    if !recheck {
                        policies.changed().await.map_err(|_| AdmitError::Closed)?;
                    }
                    let through = self.timeline.committed();
                    self.dispatcher
                        .reached(through)
                        .await
                        .map_err(|fault| AdmitError::Denied {
                            reason: AgentError::from(fault).to_string(),
                        })?;
                    self.permission
                        .judge_call(&checked, risk, cancel, pinned.as_ref())
                        .await
                        .map(|decision| (through, decision))
                        .map_err(AdmitError::from)
                } => {
                    recheck = false;
                    let (through, decision) = decision?;
                    let result = match decision {
                        _ if cancel.is_cancelled() => Err(AdmitError::Cancelled {
                            reason: CANCELLED.into(),
                        }),
                        Decision::Allow if !admission.advisor_approval && !human_required => Ok(()),
                        Decision::Allow | Decision::Ask { .. } => continue,
                        Decision::Deny { reason } => Err(AdmitError::Denied { reason }),
                    };
                    let reason = match &result {
                        Ok(()) => "Approval no longer required by the permission policy".into(),
                        Err(error) => error.to_string(),
                    };
                    let mut deferred = false;
                    let committed = {
                        // Settle and write under one lock, and only at the
                        // position the decision was judged at: any event
                        // written since, published or not, defers it.
                        let mut inner = self.inner.lock().unwrap();
                        if let Some(fault) = self.dispatcher.dispatch().failure {
                            Err(fault.into())
                        } else if !inner
                            .pending
                            .iter()
                            .any(|item| &item.request.approval_id == approval_id)
                        {
                            deferred = true;
                            Ok(None)
                        } else {
                            match self.timeline.append_at(
                                through,
                                vec![EventKind::ApprovalCancelled(ApprovalCancelledData {
                                    approval_id: approval_id.clone(),
                                    reason,
                                }).into()],
                            ) {
                                Ok(Some(mut events)) => {
                                    settle(&mut inner, &self.metas, approval_id);
                                    Ok(events.pop())
                                }
                                Ok(None) => {
                                    deferred = true;
                                    Ok(None)
                                }
                                Err(error) => Err(error),
                            }
                        }
                    };
                    if deferred {
                        recheck = true;
                        continue;
                    }
                    self.attention.changed();
                    let terminal = committed
                        .map_err(|error| AdmitError::Denied { reason: error.to_string() })?
                        .expect("a written cancellation");
                    pending.disarm();
                    tokio::select! {
                        _ = cancel.cancelled() =>
                            return Err(AdmitError::Cancelled { reason: CANCELLED.into() }),
                        settled = self.timeline.published(terminal.sequence) => {
                            if let Err(fault) = settled {
                                let error = self
                                    .timeline
                                    .failure()
                                    .map(AgentError::from)
                                    .or_else(|| {
                                        self.dispatcher.dispatch().failure.map(AgentError::from)
                                    })
                                    .unwrap_or_else(|| AgentError::from(fault));
                                return Err(AdmitError::Denied {
                                    reason: error.to_string(),
                                });
                            }
                        }
                    }
                    if result.is_ok()
                        && let Decision::Deny { reason } | Decision::Ask { reason } =
                            self.permission
                                .judge_call(&checked, risk, cancel, pinned.as_ref())
                                .await?
                    {
                        return Err(AdmitError::Denied { reason });
                    }
                    if cancel.is_cancelled() {
                        return Err(AdmitError::Cancelled { reason: CANCELLED.into() });
                    }
                    return result;
                }
            }
        };
        pending.disarm();
        match decision {
            Err(_) => Err(AdmitError::Closed),
            Ok(None) => Err(AdmitError::Cancelled {
                reason: CANCELLED.into(),
            }),
            Ok(Some(SettledDecision {
                decision: ApprovalDecision::Deny,
                grant,
            })) => {
                if let Some(commit) = grant {
                    let _ = commit.reply.send(Err(DecideError::InvalidGrant {
                        reason: "grantScope is only valid when decision is allow".into(),
                    }));
                }
                Err(AdmitError::Denied {
                    reason: "Tool execution denied by user".into(),
                })
            }
            Ok(Some(SettledDecision {
                decision: ApprovalDecision::Allow,
                grant,
            })) => {
                match self
                    .permission
                    .judge_call(&checked, risk, cancel, pinned.as_ref())
                    .await
                {
                    Ok(Decision::Deny { reason }) => {
                        if let Some(commit) = grant {
                            let _ = commit.reply.send(Err(DecideError::Cancelled));
                        }
                        self.cancelled(approval_id, &reason);
                        Err(AdmitError::Denied { reason })
                    }
                    Ok(_) if cancel.is_cancelled() => {
                        if let Some(commit) = grant {
                            let _ = commit.reply.send(Err(DecideError::Cancelled));
                        }
                        self.cancelled(approval_id, CANCELLED);
                        Err(AdmitError::Cancelled {
                            reason: CANCELLED.into(),
                        })
                    }
                    Ok(_) => {
                        if let Some(commit) = grant {
                            match self.persist_bound_grant(commit.scope, commit.target).await {
                                Ok(()) => {
                                    let _ = commit.reply.send(Ok(()));
                                }
                                Err(error) => {
                                    let reason = error.to_string();
                                    let _ = commit.reply.send(Err(error));
                                    self.cancelled(approval_id, &reason);
                                    return Err(AdmitError::Denied { reason });
                                }
                            }
                        }
                        if cancel.is_cancelled() {
                            self.cancelled(approval_id, CANCELLED);
                            return Err(AdmitError::Cancelled {
                                reason: CANCELLED.into(),
                            });
                        }
                        Ok(())
                    }
                    Err(DecisionError::Closed) => {
                        if let Some(commit) = grant {
                            let _ = commit.reply.send(Err(DecideError::Closed));
                        }
                        self.cancelled(approval_id, CAPABILITY_RELOADING);
                        Err(AdmitError::Closed)
                    }
                    Err(error) => {
                        if let Some(commit) = grant {
                            let _ = commit.reply.send(Err(DecideError::Cancelled));
                        }
                        self.cancelled(approval_id, CANCELLED);
                        Err(error.into())
                    }
                }
            }
        }
    }

    async fn persist_bound_grant(
        &self,
        scope: GrantScope,
        target: BoundGrantTarget,
    ) -> Result<(), DecideError> {
        if target.mode == GrantMode::Write
            && let Some(platform) = self.platform.as_ref().and_then(|key| self.ctx.get_at(key))
            && crate::host_platform::is_platform_protected_product_home_grant_write(
                &platform,
                &target.path,
            )
        {
            return Err(DecideError::InvalidGrant {
                reason: "Write grants cannot target Dim's product home directory".into(),
            });
        }
        let Some(grants) = self.grants.as_ref().and_then(|key| self.ctx.get_at(key)) else {
            return Err(DecideError::GrantFailed {
                reason: "Session grants storage is unavailable".into(),
            });
        };
        grants
            .0
            .persist_grant(scope, target)
            .await
            .map_err(|error| DecideError::GrantFailed {
                reason: error.to_string(),
            })
    }
    async fn rebuild(&self) -> dim_agent_runtime::Result<u64> {
        let through = self.timeline.committed();
        let mut request = TimelineQuery {
            scope: TimelineQueryScope::Branch,
            from: None,
            through: Some(through),
            include_publishing: true,
            query: QuerySpec {
                filter: Some(QueryFilter::And {
                    conditions: vec![
                        QueryFilter::Compare {
                            left: QueryOperand::Field {
                                path: "kind".into(),
                            },
                            comparison: QueryComparison::Eq,
                            right: QueryOperand::Value {
                                value: "approval/request".into(),
                            },
                        },
                        QueryFilter::Not {
                            condition: Box::new(QueryFilter::Exists {
                                condition: Box::new(QueryFilter::And {
                                    conditions: vec![
                                        QueryFilter::In {
                                            value: QueryOperand::Field {
                                                path: "kind".into(),
                                            },
                                            values: vec![
                                                "approval/respond".into(),
                                                "approval/cancelled".into(),
                                            ],
                                        },
                                        QueryFilter::Compare {
                                            left: QueryOperand::Field {
                                                path: "data.approval_id".into(),
                                            },
                                            comparison: QueryComparison::Eq,
                                            right: QueryOperand::Outer {
                                                path: "data.approval_id".into(),
                                            },
                                        },
                                    ],
                                }),
                            }),
                        },
                    ],
                }),
                select: QuerySelect::Fields {
                    fields: vec!["data.approval_id".into()],
                },
                group_by: Vec::new(),
                pick: None,
                order_by: Vec::new(),
            },
            page: Some(QueryPage {
                limit: NonZeroU64::new(256).expect("a page contains identities"),
                after: None,
            }),
        };
        loop {
            let reply = self.timeline.query(request.clone()).await?;
            let QueryOutput::Rows { rows } = reply.result else {
                unreachable!("approval recovery selects identity fields")
            };
            for row in rows {
                let Some(QueryValue::Value {
                    value: serde_json::Value::String(approval_id),
                }) = row.values.into_iter().next()
                else {
                    return Err(AgentError::fault(
                        "Approval",
                        "an approval request has no approval identity",
                    ));
                };
                self.timeline.append(
                    EventKind::ApprovalCancelled(ApprovalCancelledData {
                        approval_id,
                        reason: "Approval cancelled: execution did not survive recovery".into(),
                    })
                    .into(),
                )?;
            }
            let Some(next) = reply.next else {
                break;
            };
            request
                .page
                .as_mut()
                .expect("identity queries are paged")
                .after = Some(next);
        }
        Ok(through)
    }
    fn consume(&self, event: &AgentEvent) {
        let EventKind::ApprovalRespond(data) = &event.kind else {
            return;
        };
        let mut inner = self.inner.lock().unwrap();
        let mut pending_response = inner.responses.remove(&event.id);
        let mut cancelled = false;
        let mut changed = true;
        let reply_now = match settle(&mut inner, &self.metas, &data.approval_id) {
            Some(item) if item.cancel.is_cancelled() => {
                let _ = item.response.send(None);
                cancelled = true;
                Some(Err(DecideError::Cancelled))
            }
            Some(item) => {
                let requested_scope = pending_response.as_ref().and_then(|resp| resp.grant_scope);
                match (requested_scope, data.decision, item.grant) {
                    (Some(scope), ApprovalDecision::Allow, GrantEligibility::Eligible(target)) => {
                        if let Some(resp) = pending_response.take() {
                            if let Err(Some(SettledDecision {
                                grant: Some(commit),
                                ..
                            })) = item.response.send(Some(SettledDecision {
                                decision: ApprovalDecision::Allow,
                                grant: Some(PendingGrantCommit {
                                    scope,
                                    target,
                                    reply: resp.waiter,
                                }),
                            })) {
                                let _ = commit.reply.send(Err(DecideError::Cancelled));
                                cancelled = true;
                            }
                            None
                        } else {
                            let _ = item.response.send(Some(SettledDecision {
                                decision: ApprovalDecision::Allow,
                                grant: None,
                            }));
                            Some(Ok(()))
                        }
                    }
                    (Some(_), ApprovalDecision::Deny, _) => {
                        let _ = item.response.send(Some(SettledDecision {
                            decision: ApprovalDecision::Deny,
                            grant: None,
                        }));
                        Some(Err(DecideError::InvalidGrant {
                            reason: "grantScope is only valid when decision is allow".into(),
                        }))
                    }
                    (Some(_), ApprovalDecision::Allow, GrantEligibility::Unsupported(reason)) => {
                        let _ = item.response.send(None);
                        cancelled = true;
                        Some(Err(DecideError::InvalidGrant {
                            reason: reason.into(),
                        }))
                    }
                    (None, decision, _) => {
                        let _ = item.response.send(Some(SettledDecision {
                            decision,
                            grant: None,
                        }));
                        Some(Ok(()))
                    }
                }
            }
            None => {
                changed = false;
                Some(Err(DecideError::Unknown))
            }
        };
        if let (Some(resp), Some(result)) = (pending_response, reply_now) {
            let _ = resp.waiter.send(result);
        }
        drop(inner);
        if changed {
            self.attention.changed();
        }
        if cancelled {
            self.cancelled(&data.approval_id, CANCELLED);
        }
    }
    fn cancel_pending(&self, approval_id: &str) {
        let pending = settle(&mut self.inner.lock().unwrap(), &self.metas, approval_id);
        if let Some(request) = pending {
            if request.sequence <= self.timeline.sequence() {
                self.attention.changed();
            }
            self.cancelled(approval_id, CANCELLED);
        }
    }
    fn cancelled(&self, approval_id: &str, reason: &str) {
        let _ = self.timeline.append(
            EventKind::ApprovalCancelled(ApprovalCancelledData {
                approval_id: approval_id.to_owned(),
                reason: reason.to_owned(),
            })
            .into(),
        );
    }
    fn close(&self) {
        let pending: Vec<_> = {
            let mut inner = self.inner.lock().unwrap();
            inner.closed = true;
            inner.responses.clear();
            inner.settled.clear();
            self.metas.set(ApprovalToolMetas::default());
            std::mem::take(&mut inner.pending)
        };
        let published = self.timeline.sequence();
        if pending.iter().any(|request| request.sequence <= published) {
            self.attention.changed();
        }
        for item in pending {
            self.cancelled(&item.request.approval_id, CAPABILITY_RELOADING);
        }
    }
}

struct PendingDrop<'a> {
    approval: &'a Approval,
    approval_id: String,
    armed: bool,
}
impl PendingDrop<'_> {
    fn disarm(&mut self) {
        self.armed = false;
    }
}
impl Drop for PendingDrop<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.approval.cancel_pending(&self.approval_id);
        }
    }
}

fn settle(
    inner: &mut Inner,
    identities: &StateCell<ApprovalToolMetas>,
    approval_id: &str,
) -> Option<Pending> {
    let index = inner
        .pending
        .iter()
        .position(|item| item.request.approval_id == approval_id)?;
    let pending = inner.pending.remove(index);
    inner.settled.push_back(approval_id.to_owned());
    let mut evicted = Vec::new();
    while inner.settled.len() > SETTLED_TOOL_META {
        if let Some(settled) = inner.settled.pop_front() {
            evicted.push(settled);
        }
    }
    if !evicted.is_empty() {
        let mut metas = identities.get();
        for approval_id in evicted {
            metas.remove(&approval_id);
        }
        identities.set(metas);
    }
    Some(pending)
}

pub struct ApprovalPlugin {
    identity: Key<dim_agent_runtime::BranchLifecycle>,
    approval: Key<Approval>,
    timeline: Key<Timeline>,
    dispatcher: Key<Dispatcher>,
    permission: Key<Permission>,
    policy: Key<StateCell<PermissionState>>,
    metas: Key<StateCell<ApprovalToolMetas>>,
    grants: Option<Key<SessionGrantsHost>>,
    platform: Option<Key<HostPlatform>>,
}
impl ApprovalPlugin {
    pub fn new(names: &Names<'_>) -> Result<Self, Error> {
        Ok(Self {
            approval: names.key()?,
            identity: names.key()?,
            timeline: names.key()?,
            dispatcher: names.key()?,
            permission: names.key()?,
            policy: names.state_cell()?,
            metas: names.state_cell()?,
            grants: names
                .registered::<SessionGrantsHost>()
                .then(|| names.key::<SessionGrantsHost>())
                .transpose()?,
            platform: names
                .registered::<HostPlatform>()
                .then(|| names.key::<HostPlatform>())
                .transpose()?,
        })
    }
}
impl DynPlugin for ApprovalPlugin {
    fn name(&self) -> &str {
        "Approval"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.identity.erase(),
            self.timeline.erase(),
            self.dispatcher.erase(),
            self.permission.erase(),
            self.policy.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let timeline = ctx.require_at(&self.timeline)?;
            let dispatcher = ctx.require_at(&self.dispatcher)?;
            let permission = ctx.require_at(&self.permission)?;
            let policy = ctx.require_at(&self.policy)?;
            let metas = Arc::new(StateCell::new(ApprovalToolMetas::default()));
            let service = Arc::new(Approval {
                attention: AttentionSource::new(
                    ctx,
                    &ctx.require_at(&self.identity)?.identity().session_id,
                ),
                timeline,
                dispatcher: dispatcher.clone(),
                permission,
                policy,
                metas,
                ctx: ctx.clone(),
                grants: self.grants.clone(),
                platform: self.platform.clone(),
                inner: Mutex::new(Inner::default()),
            });
            let closing = service.clone();
            ctx.effect(move || async move {
                closing.close();
                Ok(())
            })?;
            let rebuild = service.clone();
            let live = service.clone();
            dispatcher
                .consume(
                    ctx,
                    "Approval".into(),
                    ["approval/respond"].map(String::from).to_vec(),
                    Arc::new(move || {
                        let rebuild = rebuild.clone();
                        Box::pin(async move { rebuild.rebuild().await })
                    }),
                    Arc::new(move |event| {
                        live.consume(&event);
                        Box::pin(async { Ok(()) })
                    }),
                )
                .await?;
            ctx.provide_at(self.metas.clone(), service.metas.clone())?;
            ctx.provide_at(self.approval.clone(), service)?;
            Ok(Effect::Done)
        })
    }
}
