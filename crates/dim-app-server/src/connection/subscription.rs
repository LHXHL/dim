use super::*;
use crate::agents::session_tree::ended_head;
use crate::agents::session_tree::lines;
use crate::connection::outbound::Sender;
use crate::connection::tree_protocol as wire;
use crate::{mcp::identity as mcp_identity, mcp::identity::ToolIdentities};
use dim_agent_capabilities::host::session_broadcast::{
    SessionBroadcast, SessionBroadcastEvent, UsageCall, session_channel,
};
use dim_agent_capabilities::model_provider::{ModelProgress, ModelProvider};
use dim_agent_capabilities::permission::approval::ApprovalToolMetas;
use dim_agent_capabilities::prompt::state::PromptSnapshot;
use dim_agent_runtime::BranchStatus;
use dim_agent_types::{
    APPROVAL_GRANT_FEATURE, APPROVAL_TOOL_FEATURE, AgentEvent, ApprovalToolMeta, EventKind,
    ROOT_BRANCH_ID,
};
use futures_util::{StreamExt, future::BoxFuture as Pending, stream::FuturesUnordered};
use rutis::Disposer;
use rutis::host::FiberStatusChanged;
use std::{
    collections::{HashMap, VecDeque},
    sync::atomic::AtomicBool,
};
use tokio::sync::{mpsc, watch};
use tokio_util::task::TaskTracker;

pub(super) struct Attachment {
    pub generation: u64,
    pub _usage: crate::agents::SessionUse,
    pub cancel: CancellationToken,
    pub listener: Option<Disposer>,
    pub availability: Option<Disposer>,
    pub tasks: TaskTracker,
    pub delivery: Arc<Delivery>,
    replay_complete: watch::Receiver<bool>,
    pub lagged: Arc<AtomicBool>,
}
impl Attachment {
    pub(super) async fn retire(mut self) {
        self.cancel.cancel();
        for disposer in [self.listener.take(), self.availability.take()]
            .into_iter()
            .flatten()
        {
            if let Err(error) = disposer.dispose().await {
                tracing::warn!(%error, "subscription listener disposal failed");
            }
        }
        self.tasks.close();
        self.tasks.wait().await;
    }
}
impl Drop for Attachment {
    fn drop(&mut self) {
        self.cancel.cancel();
        for listener in [self.listener.take(), self.availability.take()]
            .into_iter()
            .flatten()
        {
            tokio::spawn(listener.dispose());
        }
    }
}

type ProgressChange = Pending<'static, (String, Option<watch::Receiver<ModelProgress>>)>;
fn progress_change(branch: String, mut receiver: watch::Receiver<ModelProgress>) -> ProgressChange {
    Box::pin(async move {
        if receiver.changed().await.is_err() {
            return (branch, None);
        }
        (branch, Some(receiver))
    })
}

struct FollowedProgress {
    provider: Arc<ModelProvider>,
    receiver: watch::Receiver<ModelProgress>,
    _stop: tokio_util::sync::DropGuard,
}

struct SentProgress {
    snapshot: ModelProgress,
    thinking_chars: u64,
}

enum ProgressDelta {
    Unchanged,
    Snapshot,
    Thinking { base: u64, suffix: String },
}

fn thinking_continuation(prev: &SentProgress, progress: &ModelProgress) -> bool {
    prev.snapshot.turn_id == progress.turn_id
        && prev.snapshot.request_id == progress.request_id
        && prev.snapshot.thinking_part_id == progress.thinking_part_id
        && prev.snapshot.thinking_offset == progress.thinking_offset
        && !prev.snapshot.thinking.is_empty()
        && progress.thinking.len() >= prev.snapshot.thinking.len()
        && progress.thinking.starts_with(&prev.snapshot.thinking)
}
fn advance_thinking(prev: &mut SentProgress, progress: &ModelProgress, suffix: &str) {
    prev.thinking_chars += suffix.chars().count() as u64;
    prev.snapshot.thinking.push_str(suffix);
    prev.snapshot.thinking_started_at = progress.thinking_started_at;
    prev.snapshot
        .text_part_id
        .clone_from(&progress.text_part_id);
    prev.snapshot.text.clone_from(&progress.text);
    prev.snapshot.text_offset = progress.text_offset;
    prev.snapshot.tools.clone_from(&progress.tools);
    prev.snapshot.retry.clone_from(&progress.retry);
}

fn progress_delta(
    sent: &HashMap<String, SentProgress>,
    branch: &str,
    progress: &ModelProgress,
) -> ProgressDelta {
    match sent.get(branch) {
        Some(prev) if prev.snapshot == *progress => ProgressDelta::Unchanged,
        Some(prev) if thinking_continuation(prev, progress) => {
            let suffix = progress.thinking[prev.snapshot.thinking.len()..].to_owned();
            let base = prev.snapshot.thinking_offset + prev.thinking_chars;
            ProgressDelta::Thinking { base, suffix }
        }
        _ => ProgressDelta::Snapshot,
    }
}

fn record_progress(
    sent: &mut HashMap<String, SentProgress>,
    branch: &str,
    progress: &ModelProgress,
    delta: &ProgressDelta,
    delivery: ProgressDelivery,
) {
    if delivery != ProgressDelivery::Enqueued {
        return;
    }
    match sent.get_mut(branch) {
        Some(prev) => match delta {
            ProgressDelta::Thinking { suffix, .. } => advance_thinking(prev, progress, suffix),
            ProgressDelta::Unchanged | ProgressDelta::Snapshot => {
                prev.thinking_chars = progress.thinking.chars().count() as u64;
                prev.snapshot.clone_from(progress);
            }
        },
        None => {
            sent.insert(
                branch.to_owned(),
                SentProgress {
                    thinking_chars: progress.thinking.chars().count() as u64,
                    snapshot: progress.clone(),
                },
            );
        }
    }
}

#[derive(Default)]
struct Progress {
    changes: FuturesUnordered<ProgressChange>,
    cells: HashMap<String, Option<FollowedProgress>>,
    sent: HashMap<String, SentProgress>,
}
impl Progress {
    fn follow(
        &mut self,
        connection: &Connection,
        session: &Session,
        generation: u64,
        branch: String,
    ) -> bool {
        let current = session
            .line(&branch)
            .and_then(|owner| owner.service::<ModelProvider>())
            .ok();
        let followed = self.cells.entry(branch.clone()).or_default();
        let Some(provider) = current else {
            *followed = None;
            return true;
        };
        if followed
            .as_ref()
            .is_some_and(|old| Arc::ptr_eq(&old.provider, &provider))
        {
            return true;
        }
        let snapshot = provider.progress();
        let (tx, receiver) = watch::channel(snapshot.clone());
        let stop = CancellationToken::new();
        let observed = provider.clone();
        let observe_stop = stop.clone();
        tokio::spawn(async move {
            let listener = Arc::new(move |next: ModelProgress| {
                tx.send_if_modified(|current| {
                    if *current != next {
                        *current = next;
                        true
                    } else {
                        false
                    }
                });
                Box::pin(async { Ok(()) })
                    as rutis::host::BoxFuture<'static, Result<(), rutis::Error>>
            });
            observed
                .observe(listener, dim_agent_runtime::cancelled_on(&observe_stop))
                .await;
        });
        *followed = Some(FollowedProgress {
            provider,
            receiver: receiver.clone(),
            _stop: stop.drop_guard(),
        });
        self.changes.push(progress_change(branch.clone(), receiver));
        self.report(connection, session, generation, branch, &snapshot)
    }
    fn changed(
        &mut self,
        connection: &Connection,
        session: &Session,
        generation: u64,
        branch: String,
        receiver: Option<watch::Receiver<ModelProgress>>,
    ) -> bool {
        let Some(mut receiver) = receiver else {
            return true;
        };
        let followed = matches!(
            self.cells.get(&branch),
            Some(Some(followed)) if followed.receiver.same_channel(&receiver)
        );
        if !followed {
            return true;
        }
        let delivered = {
            let snapshot = receiver.borrow_and_update();
            self.report(connection, session, generation, branch.clone(), &snapshot)
        };
        if !delivered {
            return false;
        }
        self.changes.push(progress_change(branch, receiver));
        true
    }
    fn reacquire(&mut self, connection: &Connection, session: &Session, generation: u64) -> bool {
        let branches: Vec<_> = self.cells.keys().cloned().collect();
        branches
            .into_iter()
            .all(|branch| self.follow(connection, session, generation, branch))
    }
    fn report(
        &mut self,
        connection: &Connection,
        session: &Session,
        generation: u64,
        branch: String,
        progress: &ModelProgress,
    ) -> bool {
        let delta = progress_delta(&self.sent, &branch, progress);
        if matches!(&delta, ProgressDelta::Unchanged) {
            return true;
        }
        let thinking_delta = match &delta {
            ProgressDelta::Thinking { base, suffix } => Some((*base, suffix.clone())),
            ProgressDelta::Unchanged | ProgressDelta::Snapshot => None,
        };
        let identities = (!progress.tools.is_empty()
            && connection.protocol_version() >= 3
            && connection.mcp_identity())
        .then(|| mcp_identity::live(session, &branch))
        .flatten();
        let delivery = connection.notify_progress(
            session.id(),
            generation,
            Notification::ModelProgress(wire::ModelProgressNotice::from_ref(
                session.id().to_owned(),
                branch.clone(),
                progress,
                identities.as_ref(),
                thinking_delta,
            )),
        );
        record_progress(&mut self.sent, &branch, progress, &delta, delivery);
        delivery.keeps_following()
    }
}

enum Signal {
    Branch(String),
    Closed,
}

pub(super) struct Delivery {
    ctx: Ctx,
    session_id: String,
    recipient: String,
    issued: Mutex<u64>,
    reached: watch::Sender<u64>,
    cancel: CancellationToken,
}
impl Delivery {
    pub async fn wait(&self) -> Result<(), RpcError> {
        let mut reached = self.reached.subscribe();
        let token = {
            let mut issued = self.issued.lock().expect("delivery fence");
            if *reached.borrow() == u64::MAX {
                return Ok(());
            }
            if self.cancel.is_cancelled() {
                return Err(subscription_changed());
            }
            *issued += 1;
            let _ = self.ctx.emit(SessionBroadcast::new(
                &self.session_id,
                SessionBroadcastEvent::Fence {
                    recipient: self.recipient.clone(),
                    token: *issued,
                },
            ));
            *issued
        };
        loop {
            if *reached.borrow_and_update() >= token {
                return Ok(());
            }
            tokio::select! {
                _ = self.cancel.cancelled() => {
                    return if *reached.borrow() >= token {
                        Ok(())
                    } else {
                        Err(subscription_changed())
                    };
                }
                _ = reached.changed() => {},
            }
        }
    }
}

fn subscription_changed() -> RpcError {
    RpcError::app(
        -32000,
        "subscription_changed",
        "Session subscription changed before delivery completed",
    )
}

fn is_tool_live_notice(
    notice: &dim_agent_capabilities::host::session_broadcast::SessionNotice,
) -> bool {
    notice.source == dim_agent_types::TOOL_LIVE_NOTICE_SOURCE
        && notice.kind == dim_agent_types::TOOL_LIVE_NOTICE_KIND
}

fn tool_live_notice_fields(
    notice: &dim_agent_capabilities::host::session_broadcast::SessionNotice,
) -> Option<(&str, u64)> {
    if !is_tool_live_notice(notice) {
        return None;
    }
    let branch_id = notice.data.get("branchId").and_then(Value::as_str)?;
    let revision = notice.data.get("revision").and_then(Value::as_u64)?;
    Some((branch_id, revision))
}

fn tool_live_notice_key(event: &SessionBroadcast) -> Option<(&str, u64)> {
    let SessionBroadcastEvent::Notice(notice) = &event.record else {
        return None;
    };
    tool_live_notice_fields(notice)
}

#[derive(Default)]
struct ToolLivePending {
    highest_revision: HashMap<String, u64>,
    pending: HashMap<
        String,
        (
            u64,
            Arc<dim_agent_capabilities::host::session_broadcast::SessionNotice>,
        ),
    >,
    order: VecDeque<String>,
}

#[derive(Default)]
struct ToolLiveQueue {
    state: Mutex<ToolLivePending>,
    wake: tokio::sync::Notify,
}

impl ToolLiveQueue {
    fn push(
        &self,
        branch_id: &str,
        revision: u64,
        notice: Arc<dim_agent_capabilities::host::session_broadcast::SessionNotice>,
    ) {
        let mut state = self.state.lock().expect("tool live queue");
        if state
            .highest_revision
            .get(branch_id)
            .is_some_and(|&highest| revision <= highest)
        {
            return;
        }
        state
            .highest_revision
            .insert(branch_id.to_owned(), revision);
        if let Some(existing) = state.pending.get_mut(branch_id) {
            *existing = (revision, notice);
        } else {
            state
                .pending
                .insert(branch_id.to_owned(), (revision, notice));
            state.order.push_back(branch_id.to_owned());
        }
        drop(state);
        self.wake.notify_one();
    }

    fn requeue_if_latest(
        &self,
        branch_id: String,
        revision: u64,
        notice: Arc<dim_agent_capabilities::host::session_broadcast::SessionNotice>,
    ) {
        let mut state = self.state.lock().expect("tool live queue");
        if state
            .highest_revision
            .get(&branch_id)
            .is_some_and(|&highest| revision < highest)
        {
            return;
        }
        if !state.pending.contains_key(&branch_id) {
            state.pending.insert(branch_id.clone(), (revision, notice));
            state.order.push_front(branch_id);
        }
    }

    fn pop(
        &self,
    ) -> Option<(
        String,
        u64,
        Arc<dim_agent_capabilities::host::session_broadcast::SessionNotice>,
    )> {
        let mut state = self.state.lock().expect("tool live queue");
        while let Some(branch_id) = state.order.pop_front() {
            if let Some((revision, notice)) = state.pending.remove(&branch_id) {
                return Some((branch_id, revision, notice));
            }
        }
        None
    }
}

fn buffer_event(buffered: &mut Vec<Arc<SessionBroadcast>>, event: Arc<SessionBroadcast>) {
    if let Some((branch_id, revision)) = tool_live_notice_key(&event)
        && let Some(position) = buffered.iter().position(|existing| {
            tool_live_notice_key(existing).is_some_and(|(branch, _)| branch == branch_id)
        })
    {
        let existing_revision = tool_live_notice_key(&buffered[position])
            .map(|(_, rev)| rev)
            .unwrap_or(0);
        if existing_revision >= revision {
            return;
        }
        buffered.remove(position);
    }
    buffered.push(event);
}

enum ForwardState {
    Buffering(Vec<Arc<SessionBroadcast>>),
    Live,
}

struct Forward {
    connection: Weak<Connection>,
    session: Session,
    session_id: String,
    generation: u64,
    display: bool,
    tool_live: Option<Arc<ToolLiveQueue>>,
    ended: AtomicBool,
    watched: Arc<Mutex<HashSet<String>>>,
    signals: mpsc::UnboundedSender<Signal>,
    delivery: Arc<Delivery>,
    state: tokio::sync::Mutex<ForwardState>,
}
impl Forward {
    async fn on_event(&self, event: Arc<SessionBroadcast>) -> Result<Option<()>, Error> {
        if let SessionBroadcastEvent::Notice(notice) = &event.record
            && is_tool_live_notice(notice)
            && self.tool_live.is_none()
        {
            return Ok(None);
        }
        let mut state = self.state.lock().await;
        match &mut *state {
            ForwardState::Buffering(buffered) => buffer_event(buffered, event),
            ForwardState::Live => self.deliver(&event).await,
        }
        Ok(None)
    }

    async fn release(&self, pending: Vec<Notification>, pending_ids: &HashSet<String>) {
        let mut state = self.state.lock().await;
        if let Some(connection) = self.connection.upgrade() {
            for notice in pending {
                connection.notify(&self.session_id, self.generation, notice);
            }
        }
        if let ForwardState::Buffering(buffered) =
            std::mem::replace(&mut *state, ForwardState::Live)
        {
            for event in buffered {
                if let SessionBroadcastEvent::Event { event, .. } = &event.record
                    && let EventKind::ApprovalRequest(data) = &event.kind
                    && pending_ids.contains(&data.approval_id)
                {
                    continue;
                }
                self.deliver(&event).await;
            }
        }
    }

    async fn deliver(&self, notice: &SessionBroadcast) {
        match &notice.record {
            SessionBroadcastEvent::Closed => {
                self.ended.store(true, Ordering::Relaxed);
                self.acknowledge(u64::MAX);
                let _ = self.signals.send(Signal::Closed);
            }
            SessionBroadcastEvent::Notice(notice) => {
                if is_tool_live_notice(notice) {
                    if !self.ended.load(Ordering::Relaxed)
                        && let Some(queue) = &self.tool_live
                        && let Some((branch_id, revision)) = tool_live_notice_fields(notice)
                    {
                        queue.push(branch_id, revision, notice.clone());
                    }
                    return;
                }
                if !self.ended.load(Ordering::Relaxed)
                    && let Some(connection) = self.connection.upgrade()
                    && connection.protocol_version() >= 3
                {
                    connection.notify(
                        &self.session_id,
                        self.generation,
                        Notification::Notice(wire::ForwardedNotice {
                            session_id: self.session_id.clone(),
                            notice: notice.clone(),
                        }),
                    );
                }
            }
            SessionBroadcastEvent::Fence { recipient, token } => {
                if recipient == &self.delivery.recipient {
                    self.acknowledge(*token);
                }
            }
            SessionBroadcastEvent::ApprovalResolved { branch_id, data } => {
                if !self.ended.load(Ordering::Relaxed)
                    && let Some(connection) = self.connection.upgrade()
                {
                    let version = connection.protocol_version();
                    if version >= 2 && !self.watched.lock().expect("watched").contains(branch_id) {
                        let _ = self.signals.send(Signal::Branch(branch_id.clone()));
                    }
                    if version >= 3 {
                        connection.notify(
                            &self.session_id,
                            self.generation,
                            Notification::TreeApprovalResolved(wire::ApprovalResolved {
                                session_id: self.session_id.clone(),
                                branch_id: branch_id.clone(),
                                request_id: data.approval_id.clone(),
                                decision: data.decision,
                                reason: data.reason.clone(),
                            }),
                        );
                    }
                }
            }
            SessionBroadcastEvent::Event { branch_id, event } => {
                if let Some(connection) = self.connection.upgrade() {
                    let version = connection.protocol_version();
                    if version >= 2 && !self.watched.lock().expect("watched").contains(branch_id) {
                        let _ = self.signals.send(Signal::Branch(branch_id.clone()));
                    }
                    let notice = {
                        let identities = (version >= 3
                            && connection.mcp_identity()
                            && names_identity(&event.kind))
                        .then(|| mcp_identity::live(&self.session, branch_id))
                        .flatten();
                        let approval = (version >= 3
                            && (connection.offers(APPROVAL_TOOL_FEATURE)
                                || connection.offers(APPROVAL_GRANT_FEATURE)))
                        .then(|| match &event.kind {
                            EventKind::ApprovalRequest(data) => self
                                .session
                                .line(branch_id)
                                .ok()
                                .and_then(|owner| owner.get::<ApprovalToolMetas>())
                                .and_then(|metas| metas.get(&data.approval_id).cloned()),
                            _ => None,
                        })
                        .flatten();
                        let approval_tool = (version >= 3
                            && connection.offers(APPROVAL_TOOL_FEATURE))
                        .then(|| {
                            approval
                                .as_ref()
                                .map(|identity| identity.for_reader(&connection.id))
                        })
                        .flatten();
                        let approval_grant = (version >= 3
                            && connection.offers(APPROVAL_GRANT_FEATURE))
                        .then(|| {
                            approval
                                .as_ref()
                                .and_then(|identity| identity.grant.clone())
                        })
                        .flatten();
                        project(
                            version,
                            self.display,
                            &self.session_id,
                            branch_id,
                            event.clone(),
                            Projection {
                                identities,
                                mcp_identity: connection.mcp_identity(),
                                web_search: connection.web_search_input(),
                                thread_ref: connection.thread_ref_input(),
                                replace: connection.replace_marker(),
                                replaced_by: notice.replaced_by.clone(),
                                usage_source: match (&event.kind, &notice.usage_call) {
                                    (EventKind::ModelUsage(data), Some(call))
                                        if version >= 3
                                            && connection
                                                .offers(dim_agent_types::USAGE_SOURCE_FEATURE) =>
                                    {
                                        Some(usage_source(call, &data.usage))
                                    }
                                    _ => None,
                                },
                                approval_tool,
                                approval_grant,
                            },
                        )
                    };
                    if let Some(notice) = notice {
                        connection.notify(&self.session_id, self.generation, notice);
                    }
                }
            }
        }
    }
}

impl Forward {
    fn acknowledge(&self, token: u64) {
        if let Some(connection) = self.connection.upgrade() {
            let attachments = connection.attachments.lock().expect("attachments");
            if !connection.closed.is_cancelled()
                && attachments
                    .get(&self.session_id)
                    .is_some_and(|a| a.generation == self.generation)
            {
                self.delivery.reached.send_if_modified(|reached| {
                    if token > *reached {
                        *reached = token;
                        true
                    } else {
                        false
                    }
                });
            }
        }
    }
}

fn usage_source(call: &UsageCall, usage: &dim_agent_types::Usage) -> dim_agent_types::UsageSource {
    use dim_agent_types::ModelProtocol::*;
    let checked = usage.cache_read_tokens.is_some_and(|read| {
        let cached = read + usage.cache_write_tokens.unwrap_or_default();
        match call.protocol {
            Some(Anthropic) => cached == 0.0 || cached > usage.prompt_tokens - cached,
            Some(
                OpenaiChat | OpenaiCompatible | OpenaiResponses | Xai | XaiResponses | Gemini
                | Bedrock,
            ) => {
                cached <= usage.prompt_tokens
                    && usage.reasoning_tokens.unwrap_or_default() <= usage.completion_tokens
            }
            Some(Jev) | None => false,
        }
    });
    dim_agent_types::UsageSource {
        provider_id: call.provider_id.clone(),
        model_id: call.model_id.clone(),
        checked,
    }
}

struct Projection {
    usage_source: Option<dim_agent_types::UsageSource>,
    identities: Option<Arc<ToolIdentities>>,
    mcp_identity: bool,
    web_search: bool,
    thread_ref: bool,
    replace: bool,
    replaced_by: Option<String>,
    approval_tool: Option<ApprovalToolMeta>,
    approval_grant: Option<dim_agent_types::grant::SessionGrant>,
}
fn project(
    version: u32,
    display: bool,
    session_id: &str,
    branch_id: &str,
    event: Arc<AgentEvent>,
    projection: Projection,
) -> Option<Notification> {
    let Projection {
        usage_source,
        identities,
        mcp_identity,
        web_search,
        thread_ref,
        replace,
        replaced_by,
        approval_tool,
        approval_grant,
    } = projection;
    if display && let Some(item) = wire::CompactionItem::new(&event) {
        return Some(Notification::Display(wire::DisplayNotice {
            session_id: session_id.to_owned(),
            branch_id: branch_id.to_owned(),
            item,
        }));
    }
    match &event.kind {
        EventKind::ApprovalRequest(data) => Some(approval_request(
            version,
            session_id,
            branch_id.to_owned(),
            data.clone(),
            identities.as_ref(),
            approval_tool,
            approval_grant,
        )),
        EventKind::ApprovalCancelled(data) if version == 1 => {
            Some(Notification::ApprovalCancelled(ApprovalCancelled {
                session_id: session_id.to_owned(),
                request_id: data.approval_id.clone(),
                reason: data.reason.clone(),
            }))
        }
        EventKind::ApprovalCancelled(data) => Some(Notification::TreeApprovalCancelled(
            wire::ApprovalCancelled {
                session_id: session_id.to_owned(),
                branch_id: branch_id.to_owned(),
                request_id: data.approval_id.clone(),
                reason: data.reason.clone(),
            },
        )),
        EventKind::ApprovalRespond(_) => None,
        _ if version == 1 => (branch_id == ROOT_BRANCH_ID && event.parent_call_id.is_none())
            .then(|| dim_agent_types::v1::SharedEvent::new(event))
            .flatten()
            .map(|event| {
                Notification::Event(EventNotice {
                    session_id: session_id.to_owned(),
                    event,
                })
            }),
        _ => wire::ProductEvent::with_identities(
            event,
            version,
            identities,
            mcp_identity,
            web_search,
        )
        .map(|event| event.with_thread_ref(thread_ref))
        .map(|event| {
            event
                .with_replace_offered(replace)
                .with_replacement(replaced_by)
        })
        .map(|event| {
            Notification::TreeEvent(wire::EventNotice {
                usage_source,
                session_id: session_id.to_owned(),
                branch_id: branch_id.to_owned(),
                event,
            })
        }),
    }
}

fn approval_request(
    version: u32,
    session_id: &str,
    branch_id: String,
    request: dim_agent_types::ApprovalRequestData,
    identities: Option<&Arc<ToolIdentities>>,
    approval_tool: Option<ApprovalToolMeta>,
    approval_grant: Option<dim_agent_types::grant::SessionGrant>,
) -> Notification {
    if version == 1 {
        Notification::ApprovalRequest(ApprovalRequest {
            session_id: session_id.to_owned(),
            request_id: request.approval_id,
            call: ApprovalCall {
                name: request.call.name,
                input: request.call.input,
            },
            reason: request.reason,
        })
    } else {
        let mcp = if version >= 3 {
            identities.and_then(|identities| identities.get(&request.call.name).cloned())
        } else {
            None
        };
        Notification::TreeApprovalRequest(wire::ApprovalRequest {
            session_id: session_id.to_owned(),
            branch_id,
            request_id: request.approval_id,
            source: request.source,
            call: dim_agent_types::ApprovalCallView {
                name: request.call.name,
                input: request.call.input,
                mcp,
            },
            reason: request.reason,
            env: request.env,
            tool: approval_tool,
            grant: approval_grant,
        })
    }
}

fn names_identity(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::ApprovalRequest(_)
            | EventKind::ToolUseStart(_)
            | EventKind::ToolUse(_)
            | EventKind::ToolCall(_)
    )
}

fn state_notice(
    version: u32,
    session_id: &str,
    branch_id: &str,
    status: &BranchStatus,
) -> Notification {
    if version == 1 {
        Notification::State(StateNotice {
            session_id: session_id.to_owned(),
            running: status.running,
            stopping: status.stopping,
        })
    } else {
        Notification::BranchState(wire::StateNotice {
            session_id: session_id.to_owned(),
            state: wire::BranchState {
                branch_id: branch_id.to_owned(),
                running: status.running,
                stopping: status.stopping,
                turn_id: if version >= 3 {
                    status.turn_id.clone()
                } else {
                    None
                },
            },
        })
    }
}

type StateChange = Pending<
    'static,
    Option<(
        String,
        Option<(dim_agent_runtime::Line, watch::Receiver<()>)>,
    )>,
>;
fn state_change(
    id: String,
    line: dim_agent_runtime::Line,
    mut receiver: watch::Receiver<()>,
) -> StateChange {
    Box::pin(async move {
        match receiver.changed().await {
            Err(_) => Some((id, None)),
            Ok(()) => Some((id, Some((line, receiver)))),
        }
    })
}

impl Connection {
    pub(super) async fn wait_for_replay(&self, session_id: &str) -> Result<(), RpcError> {
        let replay = self
            .attachments
            .lock()
            .expect("attachments")
            .get(session_id)
            .map(|a| a.replay_complete.clone());
        if let Some(mut replay) = replay {
            replay
                .wait_for(|complete| *complete)
                .await
                .map_err(|_| subscription_changed())?;
        }
        Ok(())
    }

    #[tracing::instrument(parent = None, target = "dim_app_server::startup_timing", level = "trace", name = "session.attach", skip_all)]
    pub(super) async fn attach(
        self: &Arc<Self>,
        rpc: &Arc<RpcService>,
        id: RequestId,
        params: Attach,
        usage: crate::agents::SessionUse,
    ) -> Result<(), RpcError> {
        let (host, session) = rpc
            .index
            .session(&params.session_id)
            .ok_or_else(RpcError::closed)?;
        let version = self.protocol_version();
        if params.display && version < 3 {
            return Err(RpcError::invalid("display requires protocol v3"));
        }
        let session_id = session.id().to_owned();
        let _transition = self.transitions.lock().await;
        if session.is_closing() {
            return Err(RpcError::closed());
        }
        let mut record = rpc
            .index
            .session_record(&host, &session, version)
            .await
            .map_err(RpcError::from_session_read)?;
        record.info.cwd = usage.effective_cwd.clone();
        if let Some(expected) = &params.expected_config {
            #[cfg(feature = "testing")]
            if let Some(hold) = self.hub.take_attach_check_hold() {
                hold.entered.notify_one();
                hold.release.notified().await;
            }
            crate::agents::check_configuration(
                &session,
                session.config(),
                &record.default_branch,
                expected,
                RpcError::from_session_read,
            )
            .await?;
        }
        let mut scoped_admission = None;
        let mut catalog_model = None;
        if let Some(provider) = rpc.ctx.get::<crate::provider::ProviderService>() {
            let root = session
                .line(ROOT_BRANCH_ID)
                .map_err(RpcError::from_session_read)?;
            let current = root
                .get::<PromptSnapshot>()
                .and_then(|snapshot| snapshot.configuration);
            let has_adopted_model = current.is_some();
            let pre_adoption = current.map_or_else(
                || session.config().model.clone(),
                |model| dim_agent_types::ModelSelection {
                    provider_id: model.provider_id,
                    model_id: model.model_id,
                    capability_snapshot: model.capability_snapshot,
                    config: model.config,
                    metadata: model.metadata,
                },
            );
            if session.is_restored()
                && pre_adoption
                    .metadata
                    .as_ref()
                    .and_then(|metadata| metadata.startup.as_ref())
                    .is_none_or(|startup| startup.connection.is_none())
                && !provider
                    .has_provider(pre_adoption.provider_id.clone(), &self.closed)
                    .await
                    .map_err(provider_error)?
            {
                // Offline imports without a selected model retain the runtime default.
                // A file profile can explicitly select the same pair, so check provenance.
                let unbound_import = !has_adopted_model
                    && pre_adoption == dim_agent_runtime::SessionConfig::default().model
                    && rpc
                        .index
                        .history_page(&session_id, ROOT_BRANCH_ID, 0, 1, root.sequence())
                        .await
                        .map_err(RpcError::from_session_read)?
                        .first()
                        .is_some_and(|event| {
                            matches!(event.kind.key(), "import/imported" | "migration/imported")
                        });
                if !unbound_import {
                    return Err(dim_agent_aimux::session_profile_mismatch(
                        &pre_adoption.provider_id,
                    )
                    .into());
                }
            }
            let model = provider
                .adopt_capabilities(pre_adoption.clone(), &self.closed)
                .await;
            catalog_model = Some(model.clone());
            provider.scoped_connection_owner(&self.id, model.metadata.as_ref(), false)?;
            if !self.is_attached(&session_id)
                && let Some(route) = provider.scoped_model(&self.id, &model)?
            {
                let admission = self.scoped_route_admission(rpc, &usage).await?;
                if rpc_line(rpc.index.as_ref(), session.id(), ROOT_BRANCH_ID)?.sequence()
                    != record.info.sequence
                {
                    return Err(RpcError::service(
                        "provider_route_conflict",
                        "Session advanced before temporary route adoption",
                    ));
                }
                let outcome = crate::agents::configure_prompt(
                    rpc.index.as_ref(),
                    session.id(),
                    ROOT_BRANCH_ID,
                    dim_agent_capabilities::prompt::PromptConfigure {
                        model: Some(route.model.clone()),
                        ..Default::default()
                    },
                )
                .await?;
                configuration_outcome(outcome)?;
                #[cfg(feature = "testing")]
                {
                    let hold = provider.route_configured_hold.lock().unwrap().take();
                    if let Some(hold) = hold {
                        hold.entered.notify_one();
                        hold.release.notified().await;
                    }
                }
                let retained = async {
                    let position = rpc
                        .index
                        .session_position(&session, version)
                        .map_err(RpcError::from_session_read)?;
                    if position.default_branch.branch_id != record.default_branch.branch_id
                        && let Some(expected) = &params.expected_config
                    {
                        crate::agents::check_configuration(
                            &session,
                            session.config(),
                            &position.default_branch,
                            expected,
                            RpcError::from_session_read,
                        )
                        .await?;
                    }
                    record.info.sequence = position.sequence;
                    record.info.running = position.running;
                    record.default_branch = position.default_branch;
                    record.turn_id = position.turn_id;
                    let face = rpc
                        .ctx
                        .get::<dim_agent_capabilities::model_provider::service::ProviderService>()
                        .ok_or_else(RpcError::reloading)?;
                    face.retain_startup(
                        dim_agent_capabilities::model_provider::service::RetainStartupRequest {
                            session_id: session.id().to_owned(),
                            generation: session.instance().ok().map(|id| id.to_string()),
                            model: route.model.clone(),
                        },
                    )
                    .await
                    .map_err(port_error)
                }
                .await;
                if let Err(error) = retained {
                    let rollback = crate::agents::configure_prompt(
                        rpc.index.as_ref(),
                        session.id(),
                        ROOT_BRANCH_ID,
                        dim_agent_capabilities::prompt::PromptConfigure {
                            model: Some(pre_adoption),
                            ..Default::default()
                        },
                    )
                    .await?;
                    configuration_outcome(rollback)?;
                    return Err(error);
                }
                scoped_admission = Some(admission);
            }
        }
        let SessionRecord {
            info: mut record_info,
            default_branch: record_default,
            turn_id,
        } = record;
        let generation = self.next_attachment.fetch_add(1, Ordering::Relaxed);
        let cancel = self.closed.child_token();
        let watched = Arc::new(Mutex::new(HashSet::new()));
        let (signals, receiver) = mpsc::unbounded_channel();
        let delivery = Arc::new(Delivery {
            ctx: host.ctx.clone(),
            session_id: session_id.clone(),
            recipient: uuid::Uuid::new_v4().to_string(),
            issued: Mutex::new(0),
            reached: watch::channel(0).0,
            cancel: cancel.clone(),
        });
        let tool_live_queue = self.tool_live().then(|| Arc::new(ToolLiveQueue::default()));
        let forward = Arc::new(Forward {
            connection: Arc::downgrade(self),
            session: session.clone(),
            session_id: session_id.clone(),
            generation,
            display: params.display,
            tool_live: tool_live_queue.clone(),
            ended: AtomicBool::new(false),
            watched: watched.clone(),
            signals,
            delivery: delivery.clone(),
            state: tokio::sync::Mutex::new(ForwardState::Buffering(Vec::new())),
        });
        #[cfg(feature = "testing")]
        if self.hub.take_attach_failure_before_registration() {
            return Err(RpcError::closed());
        }
        #[cfg(feature = "testing")]
        if let Some(hold) = self.hub.take_attach_registration_hold() {
            hold.entered.notify_one();
            hold.release.notified().await;
        }
        let listener_forward = forward.clone();
        let listener = host
            .ctx
            .listen::<SessionBroadcast>()
            .name(session_channel(&session_id))
            .on(move |event, _| {
                let forward = listener_forward.clone();
                async move { forward.on_event(event).await }
            })
            .map_err(|_| RpcError::closed())?;
        let (signal, active) = watch::channel(());
        let availability = if version >= 3 {
            let availability = Arc::new(super::mcp::Availability(signal));
            match host.ctx.on::<FiberStatusChanged>(move |event, call| {
                let availability = availability.clone();
                async move {
                    let ctx = call.ctx().clone();
                    availability.on_event(&ctx, &event, call).await
                }
            }) {
                Ok(availability) => Some((availability, active)),
                Err(_) => {
                    tokio::spawn(listener.dispose());
                    return Err(RpcError::closed());
                }
            }
        } else {
            None
        };
        let (availability, active) = availability.unzip();
        if version >= 3
            && let Some(title) = rpc.index.session_title(&session_id).await
        {
            record_info.title = Some(title);
        }
        let pending = crate::permissions::approval::pending(rpc.index.as_ref(), &session_id).await;
        let mut pending_ids = HashSet::with_capacity(pending.len());
        let mut pending_notices = Vec::with_capacity(pending.len());
        for (branch_id, request) in pending {
            pending_ids.insert(request.approval_id.clone());
            let identities = (version >= 3 && self.mcp_identity())
                .then(|| mcp_identity::live(&session, &branch_id))
                .flatten();
            let approval = (version >= 3
                && (self.offers(APPROVAL_TOOL_FEATURE) || self.offers(APPROVAL_GRANT_FEATURE)))
            .then(|| {
                session
                    .line(&branch_id)
                    .ok()
                    .and_then(|owner| owner.get::<ApprovalToolMetas>())
                    .and_then(|metas| metas.get(&request.approval_id).cloned())
            })
            .flatten();
            let approval_tool = (version >= 3 && self.offers(APPROVAL_TOOL_FEATURE))
                .then(|| {
                    approval
                        .as_ref()
                        .map(|identity| identity.for_reader(&self.id))
                })
                .flatten();
            let approval_grant = (version >= 3 && self.offers(APPROVAL_GRANT_FEATURE))
                .then(|| {
                    approval
                        .as_ref()
                        .and_then(|identity| identity.grant.clone())
                })
                .flatten();
            pending_notices.push(approval_request(
                version,
                &session_id,
                branch_id,
                request,
                identities.as_ref(),
                approval_tool,
                approval_grant,
            ));
        }
        #[cfg(feature = "testing")]
        let publish_hold = self.hub.take_attach_publish_hold();
        #[cfg(feature = "testing")]
        if let Some(hold) = publish_hold.as_ref().filter(|h| !h.after_reply) {
            hold.entered.notify_one();
            hold.release.notified().await;
        }
        let admitted = match self.hub.admit() {
            Ok(admitted) => admitted,
            Err(error) => {
                tokio::spawn(listener.dispose());
                if let Some(availability) = availability {
                    tokio::spawn(availability.dispose());
                }
                return Err(error);
            }
        };
        let ended = session.is_closing();
        let tasks = TaskTracker::new();
        let attached_clients =
            self.hub.attached_clients(&session_id) + usize::from(!self.is_attached(&session_id));
        let (replayed, replay_complete) = watch::channel(false);
        let previous = {
            let mut attachments = self.attachments.lock().expect("attachments");
            let previous = attachments.insert(
                session_id.clone(),
                Attachment {
                    _usage: usage,
                    generation,
                    cancel: cancel.clone(),
                    listener: Some(listener),
                    availability,
                    tasks: tasks.clone(),
                    delivery,
                    replay_complete,
                    lagged: Arc::new(AtomicBool::new(false)),
                },
            );
            let adopted = session
                .line(ROOT_BRANCH_ID)
                .map(|owner| owner.get::<PromptSnapshot>())
                .ok()
                .flatten()
                .and_then(|snapshot| snapshot.configuration);
            let compaction_window = match adopted
                .as_ref()
                .map(|configuration| &configuration.metadata)
            {
                Some(metadata) => metadata.as_ref(),
                None => session.config().model.metadata.as_ref(),
            }
            .and_then(|metadata| metadata.startup.as_ref())
            .map(|startup| {
                (
                    startup.auto_compact_window,
                    startup.auto_compact_window_explicit,
                )
            });
            let (model, mut model_preferences, mut capability_snapshot, catalog_provider_id) =
                match adopted {
                    Some(configuration) => (
                        dim_agent_types::ModelId {
                            provider_id: configuration.provider_id.clone(),
                            model_id: configuration.model_id.clone(),
                        },
                        crate::provider::adopted_selection_preferences(
                            configuration.config.as_ref(),
                            configuration.metadata.as_ref(),
                        ),
                        configuration.capability_snapshot,
                        crate::provider::scoped_routes::logical_provider(
                            configuration.metadata.as_ref(),
                        )
                        .map(str::to_owned),
                    ),
                    None => (
                        record_info.model.clone(),
                        crate::provider::adopted_selection_preferences(
                            session.config().model.config.as_ref(),
                            session.config().model.metadata.as_ref(),
                        ),
                        session.config().model.capability_snapshot.clone(),
                        crate::provider::scoped_routes::logical_provider(
                            session.config().model.metadata.as_ref(),
                        )
                        .map(str::to_owned),
                    ),
                };
            if capability_snapshot.is_none()
                && let Some(selection) = catalog_model.as_ref().filter(|selection| {
                    selection.provider_id == model.provider_id
                        && selection.model_id == model.model_id
                })
            {
                capability_snapshot = selection.capability_snapshot.clone();
                if model_preferences.is_none() {
                    model_preferences = crate::provider::adopted_selection_preferences(
                        selection.config.as_ref(),
                        selection.metadata.as_ref(),
                    );
                }
            }
            let record = SessionInfo {
                attached_clients,
                model,
                ..record_info
            };
            let reply = AttachResult {
                session: record,
                default_branch: record_default,
                turn_id,
                model_preferences,
                capability_snapshot: capability_snapshot.map(Box::new),
                catalog_provider_id,
                auto_compact_window: compaction_window.and_then(|(window, _)| window),
                auto_compact_window_explicit: compaction_window
                    .is_some_and(|(_, explicit)| explicit),
            };
            if self
                .sender
                .send(Outbound::result(id, Ok(Reply::Attach(reply))), false)
                .is_err()
            {
                if let Some(removed) = attachments.remove(&session_id) {
                    tokio::spawn(removed.retire());
                }
                if let Some(previous) = previous {
                    tokio::spawn(previous.retire());
                }
                return Err(RpcError::wire(-32603, "Connection closed"));
            }
            previous
        };
        drop(admitted);
        drop(scoped_admission);
        #[cfg(feature = "testing")]
        if let Some(hold) = publish_hold.filter(|h| h.after_reply) {
            hold.entered.notify_one();
            hold.release.notified().await;
        }
        forward.release(pending_notices, &pending_ids).await;
        if let Some(queue) = tool_live_queue {
            let this = self.clone();
            let session_id = session_id.clone();
            let cancel = cancel.clone();
            tasks.spawn(async move {
                this.drain_tool_live(session_id, generation, queue, cancel)
                    .await;
            });
        }
        replayed.send_replace(true);
        if let Some(previous) = previous {
            previous.retire().await;
        }
        self.hub.notify_clients(&session_id);
        if version >= 3 && rpc.mcp.is_some() {
            let this = self.clone();
            let host = host.clone();
            let session = session.clone();
            let cancel = cancel.clone();
            tasks.spawn(async move {
                this.follow_mcp(host, session, generation, cancel).await;
            });
        }
        let this = self.clone();
        let followed = session_id.clone();
        tasks.spawn(async move {
            this.follow(
                session, generation, cancel, watched, receiver, active, ended,
            )
            .await;
            let mut attachments = this.attachments.lock().expect("attachments");
            if attachments
                .get(&followed)
                .is_some_and(|a| a.generation == generation)
            {
                attachments.remove(&followed);
                this.hub.ui.detach(&this.id, &followed);
                this.hub.notify_clients(&followed);
            }
        });
        Ok(())
    }

    pub(super) fn line_ended_aware(
        &self,
        session: &Session,
        branch: &str,
    ) -> Result<dim_agent_runtime::Line, RpcError> {
        match self.line(session, branch) {
            Ok(line) => Ok(line),
            Err(_) if ended_head(session, branch).unwrap_or(None).is_some() => Err(RpcError::from(
                dim_agent_runtime::AgentError::BranchEnded(branch.to_owned()),
            )),
            Err(error) => Err(error),
        }
    }

    pub(super) fn line(
        &self,
        session: &Session,
        branch: &str,
    ) -> Result<dim_agent_runtime::Line, RpcError> {
        self.hub
            .with_rpc(|rpc| rpc.index.line(session.id(), branch))?
            .map_err(RpcError::from)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "one parameter per part of the follow loop's state"
    )]
    async fn follow(
        &self,
        session: Session,
        generation: u64,
        cancel: CancellationToken,
        watched: Arc<Mutex<HashSet<String>>>,
        mut signals: mpsc::UnboundedReceiver<Signal>,
        mut active: Option<watch::Receiver<()>>,
        mut ended: bool,
    ) {
        #[cfg(feature = "testing")]
        if let Some(hold) = self.hub.take_follow_hold() {
            hold.waiting.notify_one();
            tokio::select! {
                _ = cancel.cancelled() => {
                    hold.cancelled.notify_one();
                    hold.release.notified().await;
                }
                _ = hold.release.notified() => {}
            }
        }
        let version = self.protocol_version();
        let id = session.id().to_owned();
        let mut watches = FuturesUnordered::<StateChange>::new();
        let mut reported = HashMap::<String, BranchStatus>::new();
        let mut progress = active.is_some().then(Progress::default);
        let watch_branch = |branch: String,
                            watches: &mut FuturesUnordered<StateChange>,
                            reported: &mut HashMap<String, BranchStatus>,
                            progress: &mut Option<Progress>| {
            let Ok(line) = self.line(&session, &branch) else {
                if ended_head(&session, &branch).unwrap_or(None).is_some() {
                    let closed = BranchStatus {
                        closed: true,
                        ..Default::default()
                    };
                    if reported.get(&branch) != Some(&closed) {
                        if !self.notify(
                            &id,
                            generation,
                            state_notice(version, &id, &branch, &closed),
                        ) {
                            return false;
                        }
                        reported.insert(branch.clone(), closed);
                    }
                }
                return true;
            };
            let mut receiver = line.watch();
            watched.lock().expect("watched").insert(branch.clone());
            receiver.borrow_and_update();
            let sent = match line.context().state() {
                Ok(current) => {
                    let sent = self.notify(
                        &id,
                        generation,
                        state_notice(version, &id, &branch, &current),
                    );
                    reported.insert(branch.clone(), current);
                    sent
                }
                Err(dim_agent_runtime::AgentError::Reloading(_)) => true,
                Err(_) => return true,
            };
            watches.push(state_change(branch.clone(), line, receiver));
            match progress {
                Some(progress) if sent => progress.follow(self, &session, generation, branch),
                _ => sent,
            }
        };
        let branches: Vec<_> = if version == 1 {
            vec![ROOT_BRANCH_ID.to_owned()]
        } else {
            lines(&session)
                .unwrap_or_default()
                .into_iter()
                .map(|info| info.id)
                .collect()
        };
        for branch in branches {
            if !watch_branch(branch, &mut watches, &mut reported, &mut progress) {
                return;
            }
        }
        while !ended {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                signal = signals.recv() => match signal {
                    Some(Signal::Branch(branch)) => {
                        let known = watched.lock().expect("watched").contains(&branch);
                        if !known
                            && !watch_branch(branch, &mut watches, &mut reported, &mut progress)
                        {
                            return;
                        }
                    }
                    Some(Signal::Closed) | None => ended = true,
                },
                changed = watches.next(), if !watches.is_empty() => {
                    let Some(Some((branch, receiver))) = changed else {
                        continue;
                    };
                    let Some((line, mut receiver)) = receiver else {
                        let gone = BranchStatus {
                            closed: true,
                            ..Default::default()
                        };
                        if reported.get(&branch) != Some(&gone) {
                            let notice = state_notice(version, &id, &branch, &gone);
                            if !self.notify(&id, generation, notice) {
                                return;
                            }
                            reported.insert(branch, gone);
                        }
                        continue;
                    };
                    receiver.borrow_and_update();
                    match line.context().state() {
                        Ok(next) => {
                            if reported.get(&branch) != Some(&next) {
                                let notice = state_notice(version, &id, &branch, &next);
                                if !self.notify(&id, generation, notice) {
                                    return;
                                }
                                reported.insert(branch.clone(), next.clone());
                            }
                            if !next.closed {
                                watches.push(state_change(branch, line, receiver));
                            }
                        }
                        Err(dim_agent_runtime::AgentError::Reloading(_)) => {
                            watches.push(state_change(branch, line, receiver));
                        }
                        Err(_) => {
                            let closed = BranchStatus {
                                closed: true,
                                ..Default::default()
                            };
                            if reported.get(&branch) != Some(&closed) {
                                let notice = state_notice(version, &id, &branch, &closed);
                                if !self.notify(&id, generation, notice) {
                                    return;
                                }
                                reported.insert(branch, closed);
                            }
                        }
                    }
                }
                changed = async {
                    match &mut progress {
                        Some(progress) if !progress.changes.is_empty() => {
                            progress.changes.next().await
                        }
                        _ => std::future::pending().await,
                    }
                } => {
                    let progress = progress.as_mut().expect("progress follows v3");
                    if let Some((branch, receiver)) = changed
                        && !progress.changed(self, &session, generation, branch, receiver)
                    {
                        return;
                    }
                }
                result = async {
                    match &mut active {
                        Some(active) => active.changed().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if result.is_err() {
                        active = None;
                        continue;
                    }
                    let progress = progress.as_mut().expect("progress follows v3");
                    if !progress.reacquire(self, &session, generation) {
                        return;
                    }
                }
            }
        }
        let cleanup = tokio::select! {
            biased;
            _ = cancel.cancelled() => return,
            result = session.closed() => result,
        };
        if crate::connection::control::is_shutdown_requested(&self.hub.control)
            && self
                .hub
                .ctx
                .get::<crate::agents::AgentIndex>()
                .is_some_and(|index| index.is_stopping())
            && cleanup.is_ok()
            && session.failure().is_none()
        {
            return;
        }
        let branches: Vec<_> = if version == 1 {
            vec![ROOT_BRANCH_ID.to_owned()]
        } else {
            lines(&session)
                .unwrap_or_default()
                .into_iter()
                .map(|info| info.id)
                .collect()
        };
        for branch in branches {
            let status = self
                .line(&session, &branch)
                .and_then(|line| line.context().state().map_err(RpcError::from))
                .unwrap_or(dim_agent_runtime::BranchStatus {
                    closed: true,
                    ..Default::default()
                });
            if !self.notify(
                &id,
                generation,
                state_notice(version, &id, &branch, &status),
            ) {
                return;
            }
        }
        self.notify(
            &id,
            generation,
            Notification::Closed(ClosedNotice {
                session_id: id.clone(),
                reason: cleanup
                    .err()
                    .map(|_| "Session cleanup failed".to_owned())
                    .or_else(|| session.failure().map(|_| "Session failed".to_owned())),
            }),
        );
    }

    pub(super) fn notify(&self, id: &str, generation: u64, notice: Notification) -> bool {
        let attachments = self.attachments.lock().expect("attachments");
        let Some(attachment) = attachments.get(id) else {
            return false;
        };
        if attachment.generation != generation {
            return false;
        }
        if !self.offers(dim_agent_types::SESSION_LAGGED_FEATURE)
            || matches!(notice, Notification::Closed(_))
        {
            return self.sender.send(Outbound::notice(notice), false).is_ok();
        }
        if attachment.lagged.load(Ordering::Acquire) {
            return true;
        }
        match self.sender.offer_subscription(Outbound::notice(notice)) {
            Ok(()) => true,
            Err(Admission::Closed) => false,
            Err(_) => {
                attachment.lagged.store(true, Ordering::Release);
                let lagged = attachment.lagged.clone();
                self.sender.push_marker(
                    Outbound::notice(Notification::Lagged(crate::protocol::LaggedNotice {
                        session_id: id.to_owned(),
                    })),
                    move || lagged.store(false, Ordering::Release),
                )
            }
        }
    }
    fn notify_progress(&self, id: &str, generation: u64, notice: Notification) -> ProgressDelivery {
        let attachments = self.attachments.lock().expect("attachments");
        if !attachments
            .get(id)
            .is_some_and(|a| a.generation == generation)
        {
            return ProgressDelivery::Closed;
        }
        progress_delivery(
            self.offers(dim_agent_types::SESSION_LAGGED_FEATURE),
            &self.sender,
            notice,
        )
    }

    fn offer_tool_live(
        &self,
        id: &str,
        generation: u64,
        notice: Notification,
    ) -> Result<tokio::sync::oneshot::Receiver<()>, Admission> {
        let attachments = self.attachments.lock().expect("attachments");
        if !attachments
            .get(id)
            .is_some_and(|a| a.generation == generation)
        {
            return Err(Admission::Closed);
        }
        self.sender.offer_tool_live(Outbound::notice(notice))
    }

    async fn drain_tool_live(
        self: Arc<Self>,
        session_id: String,
        generation: u64,
        queue: Arc<ToolLiveQueue>,
        cancel: CancellationToken,
    ) {
        loop {
            let next = {
                let notified = queue.wake.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                match queue.pop() {
                    Some(item) => item,
                    None => {
                        tokio::select! {
                            biased;
                            _ = cancel.cancelled() => return,
                            _ = self.closed.cancelled() => return,
                            _ = notified => continue,
                        }
                    }
                }
            };
            let (branch_id, revision, notice) = next;
            let progress_room = self.sender.progress_freed();
            tokio::pin!(progress_room);
            progress_room.as_mut().enable();
            match self.offer_tool_live(
                &session_id,
                generation,
                Notification::Notice(wire::ForwardedNotice {
                    session_id: session_id.clone(),
                    notice: notice.clone(),
                }),
            ) {
                Ok(written) => {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return,
                        _ = self.closed.cancelled() => return,
                        _ = written => {}
                    }
                }
                Err(Admission::Full { .. }) => {
                    queue.requeue_if_latest(branch_id, revision, notice);
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return,
                        _ = self.closed.cancelled() => return,
                        _ = progress_room => {}
                    }
                }
                Err(Admission::TooLarge) => {}
                Err(Admission::Closed) => return,
            }
        }
    }
}

fn progress_delivery(lagged: bool, sender: &Sender, notice: Notification) -> ProgressDelivery {
    if lagged {
        if sender.offer(Outbound::notice(notice)) {
            ProgressDelivery::Enqueued
        } else {
            ProgressDelivery::Dropped
        }
    } else if sender.send(Outbound::notice(notice), false).is_ok() {
        ProgressDelivery::Enqueued
    } else {
        ProgressDelivery::Closed
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProgressDelivery {
    Enqueued,
    Dropped,
    Closed,
}
impl ProgressDelivery {
    fn keeps_following(self) -> bool {
        self != Self::Closed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn progress(thinking: &str) -> ModelProgress {
        ModelProgress {
            turn_id: Some("turn".into()),
            request_id: Some("request".into()),
            thinking_part_id: Some("part".into()),
            thinking: thinking.into(),
            ..ModelProgress::default()
        }
    }

    fn record_initial(sent: &mut HashMap<String, SentProgress>, thinking: &str) {
        let progress = progress(thinking);
        let delta = progress_delta(sent, "main", &progress);
        assert!(matches!(&delta, ProgressDelta::Snapshot));
        record_progress(sent, "main", &progress, &delta, ProgressDelivery::Enqueued);
    }

    #[test]
    fn a_dropped_progress_frame_is_carried_by_the_next_delta() {
        let mut sent = HashMap::new();
        record_initial(&mut sent, "aaaa");

        let dropped_at = progress("aaaabbbb");
        let dropped = progress_delta(&sent, "main", &dropped_at);
        assert!(matches!(
            &dropped,
            ProgressDelta::Thinking { base: 4, suffix } if suffix.as_str() == "bbbb"
        ));
        record_progress(
            &mut sent,
            "main",
            &dropped_at,
            &dropped,
            ProgressDelivery::Dropped,
        );
        assert_eq!(
            sent.get("main").expect("sent progress").snapshot.thinking,
            "aaaa"
        );

        let next = progress("aaaabbbbcccc");
        let delivered = progress_delta(&sent, "main", &next);
        assert!(matches!(
            &delivered,
            ProgressDelta::Thinking { base: 4, suffix } if suffix.as_str() == "bbbbcccc"
        ));
        record_progress(
            &mut sent,
            "main",
            &next,
            &delivered,
            ProgressDelivery::Enqueued,
        );
        let prev = sent.get("main").expect("sent progress");
        assert_eq!(prev.snapshot.thinking, "aaaabbbbcccc");
        assert_eq!(prev.thinking_chars, 12);

        let final_delta = progress_delta(&sent, "main", &progress("aaaabbbbccccdddd"));
        assert!(matches!(
            final_delta,
            ProgressDelta::Thinking { base: 12, suffix } if suffix.as_str() == "dddd"
        ));
    }

    #[test]
    fn a_changed_part_is_sent_as_a_snapshot() {
        let mut sent = HashMap::new();
        record_initial(&mut sent, "aaaa");
        let mut changed = progress("aaaabbbb");
        changed.thinking_part_id = Some("other".into());
        assert!(matches!(
            progress_delta(&sent, "main", &changed),
            ProgressDelta::Snapshot
        ));
    }

    #[test]
    fn an_identical_progress_report_is_not_resent() {
        let mut sent = HashMap::new();
        record_initial(&mut sent, "aaaa");
        assert!(matches!(
            progress_delta(&sent, "main", &progress("aaaa")),
            ProgressDelta::Unchanged
        ));
    }

    #[tokio::test]
    async fn a_full_progress_allowance_maps_to_dropped_and_recovers_after_a_read() {
        let (sender, mut queue) = Sender::new(
            tokio_util::sync::CancellationToken::new(),
            crate::connection::close::CloseRecorder::default(),
        );
        let notice = || {
            Notification::Lagged(crate::protocol::LaggedNotice {
                session_id: "session".into(),
            })
        };
        while sender.offer(Outbound::notice(notice())) {}
        assert_eq!(
            progress_delivery(true, &sender, notice()),
            ProgressDelivery::Dropped
        );
        assert!(queue.recv().await.is_some(), "a queued progress frame");
        assert_eq!(
            progress_delivery(true, &sender, notice()),
            ProgressDelivery::Enqueued
        );
    }
}
