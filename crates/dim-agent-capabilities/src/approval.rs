//! Branch approval: asks the user when Permission decides a call needs
//! approval. Writes `approval/*` events and waits for this branch's dispatched
//! `approval/respond`. Interrupts arrive through the caller's cancellation
//! token; branch close and reload settle what remains.
//!
//! The face's operations are data: `admit` (the call, its source and risk),
//! `decide` (a request id and its decision) and `pending` (one read of the
//! requests no answer or cancellation ended). A caller that attached a stream
//! reads `pending` and sends those requests before it forwards later events, so
//! an end never precedes the request it ends.
//!
//! A removed request is not read again: removal happens under the same lock
//! `pending` reads.
use crate::{
    host::{CancelledFn, call_until_cancelled},
    permission::{Decision, DecisionRequest, Permission, PermissionState},
    session_broadcast::AttentionSource,
};
use dim_agent_runtime::{
    AgentError, CAPABILITY_RELOADING, Dispatcher, Names, QueryComparison, QueryFilter,
    QueryOperand, QueryOutput, QueryPage, QuerySelect, QuerySpec, QueryValue, StateCell, Timeline,
    TimelineQuery, TimelineQueryScope,
};
use dim_agent_types::{
    AgentEvent, ApprovalCallData, ApprovalCancelledData, ApprovalDecision, ApprovalRequestData,
    ApprovalRespondData, BranchSource, EventKind, PendingRequestSummary,
};
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis::{Ctx, Error};
use std::{
    collections::HashMap,
    num::NonZeroU64,
    sync::{Arc, Mutex},
};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

const CANCELLED: &str = "Tool execution cancelled";

/// One admission: the call, the source it comes from and the risk its owner
/// declares (Hooks A.6.1 asks advisors with the source).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AdmitRequest {
    pub call: ApprovalCallData,
    pub source: BranchSource,
    pub risk: Option<String>,
}

impl AdmitRequest {
    pub fn new(call: ApprovalCallData, source: BranchSource, risk: Option<&str>) -> Self {
        Self {
            call,
            source,
            risk: risk.map(str::to_owned),
        }
    }
}

/// Why an admission did not let the call start.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AdmitError {
    /// The policy or the user denied the call.
    #[error("{reason}")]
    Denied { reason: String },
    /// The call's batch was cancelled, or this branch is reloading; `reason`
    /// is the batch's own word for it.
    #[error("{reason}")]
    Cancelled { reason: String },
    /// This Approval is closed: the branch is closing or reloading.
    #[error("branch is closed")]
    Closed,
}

/// One answer to a pending request. The answer is data: `decide` accepts it
/// from every language and answers once this branch dispatched it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DecideRequest {
    pub approval_id: String,
    pub decision: ApprovalDecision,
}

impl DecideRequest {
    pub fn new(approval_id: impl Into<String>, decision: ApprovalDecision) -> Self {
        Self {
            approval_id: approval_id.into(),
            decision,
        }
    }
}

/// Why an answer did not reach the pending request.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DecideError {
    #[error("Approval is absent or already resolved")]
    Unknown,
    #[error("Approval was cancelled")]
    Cancelled,
    #[error("branch is closed")]
    Closed,
}

impl From<crate::permission::DecisionError> for AdmitError {
    /// A judgement that did not answer leaves the call unstarted: a cancelled
    /// one is the cancellation, a closed one is this branch closing.
    fn from(error: crate::permission::DecisionError) -> Self {
        match error {
            crate::permission::DecisionError::Cancelled { reason } => Self::Cancelled { reason },
            crate::permission::DecisionError::Closed => Self::Closed,
        }
    }
}

struct Pending {
    sequence: u64,
    started_at: u64,
    request: ApprovalRequestData,
    cancel: CancellationToken,
    /// `None`: a response arrived after the caller's batch was cancelled.
    /// A dropped sender means branch close or reload.
    response: oneshot::Sender<Option<ApprovalDecision>>,
}

#[derive(Default)]
struct Inner {
    closed: bool,
    /// Committed requests not yet ended, in request order.
    pending: Vec<Pending>,
    /// `respond` waiters by event id, released when the event is dispatched.
    responses: HashMap<String, oneshot::Sender<Result<(), DecideError>>>,
}

pub struct Approval {
    attention: AttentionSource,
    timeline: Arc<Timeline>,
    dispatcher: Arc<Dispatcher>,
    permission: Arc<Permission>,
    policy: Arc<StateCell<PermissionState>>,
    inner: Mutex<Inner>,
}
#[rutis::service]
impl Approval {
    /// The committed requests no answer or cancellation ended, in request
    /// order: what the `approval` face's `pending` reads.
    pub fn pending(&self) -> Vec<ApprovalRequestData> {
        self.inner
            .lock()
            .unwrap()
            .pending
            .iter()
            .map(|item| item.request.clone())
            .collect()
    }
    /// Counts published, unanswered requests on this branch, with their oldest creation time.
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
    /// Answers `request` with its decision, once this branch dispatched the
    /// answer: what the `approval` face's `decide` serves. The decision is
    /// dispatched and accepted, not the start of the tool.
    pub async fn decide(&self, request: DecideRequest) -> std::result::Result<(), DecideError> {
        self.answer(&request.approval_id, request.decision).await
    }
    /// `Ok` means the call may start. Observations of `cancelled` end the
    /// admission; the last cancellation check before the start happens here.
    /// The admission decision asks Permission's advisors with the call's
    /// source (Hooks A.6.1); subsequent rechecks are plain decisions without
    /// advisors.
    pub async fn admit(
        &self,
        request: AdmitRequest,
        cancelled: CancelledFn,
    ) -> Result<(), AdmitError> {
        let cancel = CancellationToken::new();
        let _dropped = cancel.clone().drop_guard();
        call_until_cancelled(cancelled, cancel.clone(), self.admit_call(request, &cancel)).await
    }
    /// [`Self::admit`] with the caller's own batch token, for the branch part
    /// that runs the batch (ToolExecutor).
    pub(crate) async fn admit_call(
        &self,
        request: AdmitRequest,
        cancel: &CancellationToken,
    ) -> Result<(), AdmitError> {
        let AdmitRequest { call, source, risk } = request;
        let risk = risk.as_deref();
        let mut policies = self.policy.subscribe();
        let mut dispatched = self.dispatcher.watch();
        let admission = self
            .permission
            .judge(
                &DecisionRequest {
                    call: call.clone(),
                    risk: risk.map(str::to_owned),
                    source: Some(source.clone()),
                },
                cancel,
            )
            .await?;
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
        let (response, mut received) = oneshot::channel();
        let registered = cancel.clone();
        let mut registered_id = None;
        let committed = self.timeline.append_registered(
            EventKind::ApprovalRequest(ApprovalRequestData {
                approval_id: uuid::Uuid::new_v4().to_string(),
                source,
                call,
                reason,
            })
            .into(),
            |event| {
                let EventKind::ApprovalRequest(data) = &event.kind else {
                    unreachable!("before transforms keep the event key");
                };
                let mut inner = self.inner.lock().unwrap();
                if inner.closed {
                    return Err(AgentError::Closed("Approval".into()));
                }
                inner.pending.push(Pending {
                    sequence: event.sequence,
                    started_at: event.create_at,
                    request: data.clone(),
                    cancel: registered,
                    response,
                });
                registered_id = Some(data.approval_id.clone());
                Ok(())
            },
        );
        let event = match committed {
            Ok(event) => event,
            Err(error) => {
                if let Some(id) = registered_id {
                    take(&mut self.inner.lock().unwrap(), &id);
                }
                return Err(match error {
                    AgentError::Closed(_) | AgentError::Cancelled(_) => AdmitError::Cancelled {
                        reason: error.to_string(),
                    },
                    error => AdmitError::Denied {
                        reason: error.to_string(),
                    },
                });
            }
        };
        let EventKind::ApprovalRequest(data) = &event.kind else {
            unreachable!("before transforms keep the event key");
        };
        let response = async {
            let mut publication = self.timeline.watch();
            let arrived = publication.wait_for(|&(head, closed)| head >= event.sequence || closed);
            tokio::select! {
                answer = &mut received => return answer,
                published = arrived => {
                    if published.is_ok_and(|head| head.0 >= event.sequence) {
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
                        policies.changed().await.map_err(|_| {
                            AdmitError::Cancelled { reason: CAPABILITY_RELOADING.into() }
                        })?;
                    }
                    let through = loop {
                        let state = dispatched.borrow_and_update().clone();
                        if let Some(error) = state.failure {
                            return Err(AdmitError::Denied { reason: error.to_string() });
                        }
                        if state.sequence >= self.timeline.committed() {
                            break state.sequence;
                        }
                        dispatched.changed().await.map_err(|_| {
                            AdmitError::Cancelled { reason: CAPABILITY_RELOADING.into() }
                        })?;
                    };
                    self.permission
                        .judge(
                            &DecisionRequest {
                                call: checked.clone(),
                                risk: risk.map(str::to_owned),
                                source: None,
                            },
                            cancel,
                        )
                        .await
                        .map(|reply| (through, reply.decision))
                        .map_err(AdmitError::from)
                } => {
                    recheck = false;
                    let (through, decision) = decision?;
                    let result = match decision {
                        _ if cancel.is_cancelled() => Err(AdmitError::Cancelled { reason: CANCELLED.into() }),
                        Decision::Allow if !admission.advisor_approval => Ok(()),
                        Decision::Allow | Decision::Ask { .. } => continue,
                        Decision::Deny { reason } => Err(AdmitError::Denied { reason }),
                    };
                    let reason = match &result {
                        Ok(()) => "Approval no longer required by the permission policy".into(),
                        Err(error) => error.to_string(),
                    };
                    let mut deferred = false;
                    let committed = self.timeline.append_registered(
                        EventKind::ApprovalCancelled(ApprovalCancelledData {
                            approval_id: approval_id.clone(),
                            reason,
                        }).into(),
                        |event| {
                            if let Some(error) = self.dispatcher.failure() {
                                return Err(error);
                            }
                            if through + 1 != event.sequence
                                || take(&mut self.inner.lock().unwrap(), approval_id).is_none()
                            {
                                deferred = true;
                                return Err(AgentError::Cancelled("Approval settlement deferred".into()));
                            }
                            Ok(())
                        },
                    );
                    if deferred {
                        recheck = true;
                        continue;
                    }
                    self.attention.changed();
                    let terminal = committed
                        .map_err(|error| AdmitError::Denied { reason: error.to_string() })?;
                    pending.disarm();
                    let mut published = self.timeline.watch();
                    loop {
                        if let Some(error) = self
                            .timeline
                            .failure()
                            .or_else(|| self.dispatcher.failure())
                        {
                            return Err(AdmitError::Denied { reason: error.to_string() });
                        }
                        let (sequence, closed) = *published.borrow_and_update();
                        if sequence >= terminal.sequence {
                            break;
                        }
                        if closed {
                            return Err(AdmitError::Cancelled { reason: CAPABILITY_RELOADING.into() });
                        }
                        tokio::select! {
                            _ = cancel.cancelled() =>
                                return Err(AdmitError::Cancelled { reason: CANCELLED.into() }),
                            changed = published.changed() => {
                                changed.map_err(|_| {
                                    AdmitError::Cancelled { reason: CAPABILITY_RELOADING.into() }
                                })?;
                            }
                            changed = dispatched.changed() => {
                                changed.map_err(|_| {
                                    AdmitError::Cancelled { reason: CAPABILITY_RELOADING.into() }
                                })?;
                            }
                        }
                    }
                    if result.is_ok()
                        && let Decision::Deny { reason } | Decision::Ask { reason } =
                            self.permission
                                .judge(
                                    &DecisionRequest {
                                        call: checked.clone(),
                                        risk: risk.map(str::to_owned),
                                        source: None,
                                    },
                                    cancel,
                                )
                                .await?
                                .decision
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
            Err(_) => Err(AdmitError::Cancelled {
                reason: CAPABILITY_RELOADING.into(),
            }),
            Ok(None) => Err(AdmitError::Cancelled {
                reason: CANCELLED.into(),
            }),
            Ok(Some(ApprovalDecision::Deny)) => Err(AdmitError::Denied {
                reason: "Tool execution denied by user".into(),
            }),
            Ok(Some(ApprovalDecision::Allow)) => {
                match self
                    .permission
                    .judge(
                        &DecisionRequest {
                            call: checked.clone(),
                            risk: risk.map(str::to_owned),
                            source: None,
                        },
                        cancel,
                    )
                    .await
                    .map(|reply| reply.decision)
                {
                    Ok(Decision::Deny { reason }) => {
                        self.cancelled(approval_id, &reason);
                        Err(AdmitError::Denied { reason })
                    }
                    Ok(_) if cancel.is_cancelled() => {
                        self.cancelled(approval_id, CANCELLED);
                        Err(AdmitError::Cancelled {
                            reason: CANCELLED.into(),
                        })
                    }
                    Ok(_) => Ok(()),
                    Err(error) => {
                        self.cancelled(approval_id, CANCELLED);
                        Err(error.into())
                    }
                }
            }
        }
    }
    /// Dispatches the answer for `approval_id` and answers once it is
    /// dispatched: the body of [`Self::decide`].
    async fn answer(
        &self,
        approval_id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), DecideError> {
        {
            let inner = self.inner.lock().unwrap();
            if inner.closed {
                return Err(DecideError::Closed);
            }
            if !inner
                .pending
                .iter()
                .any(|item| item.request.approval_id == approval_id)
            {
                return Err(DecideError::Unknown);
            }
        }
        let (waiter, result) = oneshot::channel();
        let mut registered_id = None;
        let committed = self.timeline.append_registered(
            EventKind::ApprovalRespond(ApprovalRespondData {
                approval_id: approval_id.to_owned(),
                decision,
            })
            .into(),
            |event| {
                let mut inner = self.inner.lock().unwrap();
                if inner.closed {
                    return Err(AgentError::Closed("Approval".into()));
                }
                inner.responses.insert(event.id.clone(), waiter);
                registered_id = Some(event.id.clone());
                Ok(())
            },
        );
        if committed.is_err() {
            if let Some(id) = registered_id {
                self.inner.lock().unwrap().responses.remove(&id);
            }
            return Err(DecideError::Closed);
        }
        result.await.unwrap_or(Err(DecideError::Closed))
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
        let mut cancelled = false;
        let result = match take(&mut inner, &data.approval_id) {
            Some(item) if item.cancel.is_cancelled() => {
                let _ = item.response.send(None);
                cancelled = true;
                Err(DecideError::Cancelled)
            }
            Some(item) => {
                let _ = item.response.send(Some(data.decision));
                Ok(())
            }
            None => Err(DecideError::Unknown),
        };
        let changed = result != Err(DecideError::Unknown);
        if let Some(waiter) = inner.responses.remove(&event.id) {
            let _ = waiter.send(result);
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
        let pending = take(&mut self.inner.lock().unwrap(), approval_id);
        if let Some(request) = pending {
            if request.sequence <= self.timeline.sequence() {
                self.attention.changed();
            }
            self.cancelled(approval_id, CANCELLED);
        }
    }
    /// Ends a request. Call without the lock: Timeline registration callbacks
    /// take it under the commit lock. A closed branch no longer records it.
    fn cancelled(&self, approval_id: &str, reason: &str) {
        let _ = self.timeline.append(
            EventKind::ApprovalCancelled(ApprovalCancelledData {
                approval_id: approval_id.to_owned(),
                reason: reason.to_owned(),
            })
            .into(),
        );
    }
    /// Settles every pending request as the branch closes or the capability
    /// reloads.
    fn close(&self) {
        let pending: Vec<_> = {
            let mut inner = self.inner.lock().unwrap();
            inner.closed = true;
            inner.responses.clear();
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

/// Removes a pending request when its admission future is dropped, so a
/// cancelled child does not leave a prompt that can authorize nothing.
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

fn take(inner: &mut Inner, approval_id: &str) -> Option<Pending> {
    let index = inner
        .pending
        .iter()
        .position(|item| item.request.approval_id == approval_id)?;
    Some(inner.pending.remove(index))
}

pub struct ApprovalPlugin {
    identity: Key<dim_agent_runtime::BranchLifecycle>,
    approval: Key<Approval>,
    timeline: Key<Timeline>,
    dispatcher: Key<Dispatcher>,
    permission: Key<Permission>,
    policy: Key<StateCell<PermissionState>>,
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
            let service = Arc::new(Approval {
                attention: AttentionSource::new(ctx, &ctx.require_at(&self.identity)?.session_id()),
                timeline,
                dispatcher: dispatcher.clone(),
                permission,
                policy,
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
            ctx.provide_at(self.approval.clone(), service)?;
            Ok(Effect::Done)
        })
    }
}
